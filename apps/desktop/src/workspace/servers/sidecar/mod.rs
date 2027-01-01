//! Process-wide local OpenCode background service manager
//! (packages/desktop/src/main/service/background-service.ts,
//! background-service-machine.ts, sidecar-probe.ts).
//!
//! Driven by the explicit opencode_servers::sidecar state machine:
//! - On launch, probes service.json for an already-running compatible service; if found, adopts
//!   it immediately and verifies/upgrades it in the background.
//! - If none is running (or the registered service is dead/incompatible), spawns
//!   opencode serve --service detached via service::ensure and waits for it to register and
//!   answer /api/info.
//! - Every window shares the single in-flight connect/reconnect attempt and moves automatically
//!   whenever Effect::Publish reports a new origin or password.

#![deny(unsafe_code)]

mod cli;
mod probe;
mod process;
mod pty_handoff;
mod restart;
mod service;
mod shell_env;
#[cfg(windows)]
pub(crate) mod trampoline;
mod version_notice;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, mpsc};

use opencode_kit::client::Server;
use opencode_kit::servers::HttpBase;
use opencode_servers::sidecar::{self as machine, ConnectMode, Effect, Event, ReplyId};
use rune::machine::Attempt;

pub(crate) use restart::{RestartHook, RestartStatus};
pub(crate) use version_notice::{VERSION_NOTICE, RestartError, restart_error_description};

/// Current bundled-engine restart lifecycle; the Egress router gates automatic `continue` on it.
pub(crate) fn restart_status() -> RestartStatus {
    restart::status()
}

/// The bundled CLI used by the Reset usage flow to verify free usage on a fresh address.
pub(crate) fn probe_binary() -> Option<PathBuf> {
    cli::probe_binary()
}

/// How `ensure_service` enforces the bundled CLI version requirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VersionPolicy {
    /// Standard launch/reconnect policy (`cli::service_version`).
    Standard,
    /// User-triggered restart: stop the current local service first and start a fresh bundled
    /// one, so a changed engine environment and the bundled CLI version both take effect even
    /// when the running service looked healthy.
    RequireBundled,
}

struct ConnectedService {
    http: HttpBase,
    adopted: Option<version_notice::AdoptedService>,
    bundled_version: Option<String>,
}

enum DispatchMeta {
    None,
    Connected { service: ConnectedService, restart: Option<u64> },
    RestartFailed { error: version_notice::RestartError, raw: String, generation: Option<u64> },
}

type WaiterReply = Result<(HttpBase, (u64, u64)), String>;

struct Inner {
    state: machine::State,
    next_reply: ReplyId,
    waiters: HashMap<ReplyId, mpsc::Sender<WaiterReply>>,
    published: Option<HttpBase>,
    published_version: u64,
    cancel: Arc<AtomicBool>,
    active: bool,
}

struct Manager {
    inner: Mutex<Inner>,
    published_version: AtomicU64,
    disposed: AtomicBool,
}

static MANAGER: OnceLock<Manager> = OnceLock::new();
static STARTED: Once = Once::new();
static WAKERS: Mutex<Vec<rune::Waker>> = Mutex::new(Vec::new());
static STOP_LOCK: Mutex<()> = Mutex::new(());

fn wake_all() {
    let list = WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    for w in list {
        w();
    }
}

/// Whether this process manages its own local OpenCode background service (windowed runs with no
/// explicit --server, OPENCODE_SERVER_URL, --no-local-server / disabled local server, --fixture,
/// or --demo).
pub fn managed() -> bool {
    static ENV_ALLOWED: OnceLock<bool> = OnceLock::new();
    let allowed = *ENV_ALLOWED.get_or_init(|| {
        !(crate::headless()
            || super::has_explicit_server()
            || crate::arg("--fixture").is_some()
            || crate::demo::requested())
    });
    allowed && !super::local_server_disabled()
}

/// Starts (or restarts after [`disable`]) the background service machine, matching
/// startSidecarProbe + BackgroundServiceMachine.make in official Desktop.
pub fn start() {
    if !managed() {
        return;
    }
    if let Some(m) = MANAGER.get() {
        let mut connects: Vec<(Attempt, ConnectMode)> = Vec::new();
        let cancel = {
            let mut inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.active || m.disposed.load(Ordering::Acquire) {
                return;
            }
            inner.active = true;
            inner.cancel = Arc::new(AtomicBool::new(false));
            for effect in inner.state.restart() {
                if let Effect::Connect { attempt, mode } = effect {
                    connects.push((attempt, mode));
                }
            }
            inner.cancel.clone()
        };
        for (attempt, mode) in connects {
            spawn_connect(attempt, mode, VersionPolicy::Standard, cancel.clone(), None);
        }
        return;
    }
    let _ = manager();
}

/// Cancels any in-flight local service startup and stops the managed local background service
/// off the UI thread. Never stops a reused development server.
pub fn disable() {
    if let Some(m) = MANAGER.get() {
        let mut replies_err: Vec<(mpsc::Sender<WaiterReply>, String)> = Vec::new();
        let notice_changed = {
            let mut inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.active = false;
            let old = std::mem::replace(&mut inner.cancel, Arc::new(AtomicBool::new(false)));
            old.store(true, Ordering::Release);
            inner.published = None;
            let next_ver = inner.published_version.wrapping_add(1);
            inner.published_version = next_ver;
            m.published_version.store(next_ver, Ordering::Release);
            for effect in inner.state.reset("Local server is disabled") {
                if let Effect::Reject { replies, error } = effect {
                    for id in replies {
                        if let Some(tx) = inner.waiters.remove(&id) {
                            replies_err.push((tx, error.clone()));
                        }
                    }
                }
            }
            let notice_changed = version_notice::on_disabled();
            let restart_changed = restart::reset();
            notice_changed || restart_changed
        };
        for (tx, err) in replies_err {
            tx.send(Err(err)).ok();
        }
        if notice_changed {
            wake_all();
        }
    }
    let (reuse, isolated) = server_flags();
    // Never stop a reused development server (`background-service.ts:123`).
    if reuse {
        return;
    }
    let env = shell_env::cached_service_env(isolated);
    let Some(file) = registration_file(false, isolated, Some(&env)) else { return };
    let _ = std::thread::Builder::new().name("opencode-sidecar-stop".into()).spawn(move || {
        let _guard = STOP_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !super::local_server_disabled() {
            return;
        }
        if let Err(err) = service::stop(&file, service::PtyMode::Clear, service::DEFAULT_TIMING) {
            eprintln!("opencode-rune: failed to stop local background service: {err}");
        }
    });
}

/// Waits for (or starts) the local background service (BackgroundService.connection).
pub fn connection() -> Result<Server, String> {
    request(false).map(|(server, _)| server)
}

/// Restarts the bundled engine in place (see `restart_bundled`); `false` when unmanaged.
pub fn restart_service() -> bool {
    restart_service_with(None).is_some()
}

/// Restarts the bundled engine and returns the monotonic generation of the restart, or `None`
/// when unmanaged/disposed. `hook` runs after the old engine stops and before the fresh one
/// starts (the Egress router purges the saved free identity there).
pub(crate) fn restart_service_with(hook: Option<RestartHook>) -> Option<u64> {
    if !managed() {
        return None;
    }
    let generation = restart_bundled(hook)?;
    wake_all();
    Some(generation)
}

/// Reconnects to (or restarts) the local background service (BackgroundService.reconnect).
pub fn reconnect() -> Result<Server, String> {
    request(true).map(|(server, _)| server)
}

/// Reconnects to (or restarts) the local background service and returns the resolved endpoint
/// paired with `(published_version, notice_service_gen)` captured atomically from the same lock
/// acquisition that resolved the waiter.
pub fn reconnect_with_tokens() -> Result<(Server, (u64, u64)), String> {
    request(true)
}

/// Resolves the OpenCode CLI command and service environment identically to [`ensure_service`]:
/// bundled/staged `opencode-cli` first, then login-shell `PATH`, standard install locations, and
/// official Desktop's CLI (mirroring official Desktop's `ctx.cli` in
/// `packages/gui-plugins/src/pairing/main.ts:76-81`).
pub fn resolve_cli_command() -> (Option<Vec<String>>, BTreeMap<String, String>) {
    let (_, isolated) = server_flags();
    let env = shell_env::service_env(isolated);
    let command = cli::resolve(&env, isolated).ok().map(|c| c.command).filter(|c| !c.is_empty());
    (command, env)
}

/// Non-blocking CLI command resolution for `App:CliCommand()`: uses the cached resolved CLI or
/// fast path lookup without spawning `--version` on the UI thread.
pub fn cached_cli_command() -> Option<Vec<String>> {
    let (_, isolated) = server_flags();
    let env = shell_env::service_env(isolated);
    cli::resolve_fast(&env, isolated).filter(|c| !c.is_empty())
}

/// Non-blocking CLI version lookup for `Server.Version()` when the local sidecar's `/api/info`
/// probe has not settled yet: uses the cached resolved CLI version or a cached read of the
/// bundled `opencode-cli.version` without spawning `--version` on the UI thread.
pub fn cached_cli_version() -> Option<String> {
    let (reuse, isolated) = server_flags();
    if reuse {
        return None;
    }
    cli::resolve_version_fast(isolated)
}

/// Full user environment merged with the cached Unix login-shell environment, or `None` on
/// Windows or when the login shell probe is unavailable.
pub fn login_env() -> Option<BTreeMap<String, String>> {
    shell_env::login_env()
}

/// Latest published local background service, if any (non-blocking).
pub fn current() -> Option<Server> {
    let m = MANAGER.get()?;
    let inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    inner.published.as_ref().map(server_from_http)
}

/// Monotonic version bumped whenever Effect::Publish updates the active sidecar endpoint.
pub fn published_version() -> u64 {
    let Some(m) = MANAGER.get() else { return 0 };
    m.published_version.load(Ordering::Acquire)
}

/// Captures `(published_version, notice_service_gen)` atomically before a health probe runs so
/// stale probe answers are rejected both before updating `runtime` and atomically inside
/// `version_notice`'s mutex.
pub fn probe_tokens() -> (u64, u64) {
    let Some(m) = MANAGER.get() else {
        return (0, version_notice::service_gen());
    };
    let inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    (inner.published_version, version_notice::service_gen())
}

/// Reports a healthy `/api/info` observation for the local sidecar so version mismatches surface
/// promptly when another CLI replaces `service.json`.
///
/// `expected_gen` is the second token captured via [`probe_tokens`] before probing; it is checked
/// atomically inside `version_notice`'s mutex so a stale probe can never overwrite a restart or
/// publish that landed while the probe was in flight.
pub fn observe_running_service(pid: Option<u32>, version: &str, expected_gen: u64) {
    if !managed() {
        return;
    }
    let (reuse, isolated) = server_flags();
    if reuse {
        return;
    }
    let Some(m) = MANAGER.get() else { return };
    let ready = {
        let inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.active && inner.state.data().is_some()
    };
    if !ready {
        return;
    }
    let bundled = cli::resolve_version_fast(isolated);
    let adopted = version_notice::AdoptedService { pid, version: version.trim().to_owned() };
    if version_notice::observe(adopted, bundled, Some(expected_gen)).0 {
        wake_all();
    }
}

/// Handles the "Restart local server" action button on the version-mismatch toast.
pub fn restart_from_toast(s: &mut crate::App, tx: &mut rune::Tx) {
    if !managed() {
        return;
    }
    let Some(m) = MANAGER.get() else { return };
    if !m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active {
        return;
    }
    if version_notice::restart_from_toast(s, tx) {
        restart_bundled(None);
        wake_all();
    }
}

/// Records that toast `id` closed in this window so a dismissed mismatch is not re-emitted.
pub fn toast_closed(s: &mut crate::App, id: u64) {
    version_notice::toast_closed(s, id);
}

/// Surfaces any pending sidecar retry notice or version-mismatch toast transition in this window.
pub fn poll_notice(s: &mut crate::App, tx: &mut rune::Tx) {
    version_notice::poll(s, tx, managed());
}

fn report_retry_notice(notice: service::RetryNotice) {
    let Some(m) = MANAGER.get() else { return };
    if !m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active {
        return;
    }
    version_notice::set_retry_notice(notice);
    wake_all();
}

/// Stops any adopted different-version background service and starts the bundled CLI off the UI
/// thread, publishing the new endpoint to every window when ready. Returns the restart
/// generation, or `None` when the manager is not running or the machine did not schedule a
/// connect.
fn restart_bundled(hook: Option<restart::RestartHook>) -> Option<u64> {
    if !managed() {
        return None;
    }
    let m = manager();
    let mut replies_err: Vec<(mpsc::Sender<WaiterReply>, String)> = Vec::new();
    let mut connects: Vec<(Attempt, ConnectMode)> = Vec::new();
    let (cancel, request) = {
        let mut inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if m.disposed.load(Ordering::Acquire) {
            return None;
        }
        inner.active = true;
        let old = std::mem::replace(&mut inner.cancel, Arc::new(AtomicBool::new(false)));
        old.store(true, Ordering::Release);
        for effect in inner.state.reset("Restarting local background service") {
            if let Effect::Reject { replies, error } = effect {
                for id in replies {
                    if let Some(tx) = inner.waiters.remove(&id) {
                        replies_err.push((tx, error.clone()));
                    }
                }
            }
        }
        for effect in inner.state.restart() {
            if let Effect::Connect { attempt, mode } = effect {
                connects.push((attempt, mode));
            }
        }
        if connects.is_empty() {
            return None;
        }
        (inner.cancel.clone(), restart::begin(hook))
    };
    version_notice::clear_retry_notice();
    for (tx, err) in replies_err {
        tx.send(Err(err)).ok();
    }
    let generation = request.generation;
    let mut pending = Some(request);
    for (attempt, mode) in connects {
        spawn_connect(attempt, mode, VersionPolicy::RequireBundled, cancel.clone(), pending.take());
    }
    Some(generation)
}

/// Registers a window waker so background Publish events (e.g. Verify replacing an older
/// service, or re-enabling the local server at runtime) wake the window promptly.
pub fn register_wake(wake: rune::Waker) {
    let mut wakers = WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if wakers.len() >= 16 {
        wakers.remove(0);
    }
    wakers.push(wake);
}

/// Disposes waiters on app quit without stopping the detached background service daemon
/// (matching official background-service-machine.ts:346).
pub fn dispose() {
    let Some(m) = MANAGER.get() else { return };
    m.disposed.store(true, Ordering::Release);
    {
        let inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.cancel.store(true, Ordering::Release);
    }
    dispatch(m, Event::Disposed);
}

/// Disposes waiters on app quit and stops the local background service when the user
/// turned off "Keep running in the background" (`packages/desktop/src/main/service/background-service.ts:48-57`,
/// `opencode#66499`). Never stops a reused development server.
pub fn shutdown_on_quit(stop_service: bool) {
    dispose();
    if !stop_service || !managed() {
        return;
    }
    let (reuse, isolated) = server_flags();
    // A reused development server belongs to whoever started it (`background-service.ts:123`).
    if reuse {
        return;
    }
    let env = shell_env::cached_service_env(isolated);
    let Some(file) = registration_file(false, isolated, Some(&env)) else { return };
    if let Err(err) = service::stop(&file, service::PtyMode::Clear, service::QUIT_TIMING) {
        eprintln!("opencode-rune: failed to stop local background service on quit: {err}");
    }
}

fn server_from_http(http: &HttpBase) -> Server {
    http.apply_auth(Server::anonymous(&http.url))
}

fn manager() -> &'static Manager {
    let initial_connect = Mutex::new(None);
    let mgr = MANAGER.get_or_init(|| {
        let (state, initial_fx) = machine::State::new();
        for effect in initial_fx {
            if let Effect::Connect { attempt, mode } = effect {
                *initial_connect.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((attempt, mode));
            }
        }
        Manager {
            inner: Mutex::new(Inner {
                state,
                next_reply: 0,
                waiters: HashMap::new(),
                published: None,
                published_version: 0,
                cancel: Arc::new(AtomicBool::new(false)),
                active: true,
            }),
            published_version: AtomicU64::new(0),
            disposed: AtomicBool::new(false),
        }
    });
    // Start the initial connect worker only after MANAGER is initialized so the thread never
    // observes MANAGER.get() == None.
    STARTED.call_once(|| {
        let (attempt, mode) = initial_connect
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or((Attempt(1), ConnectMode::Initial));
        let cancel = mgr.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).cancel.clone();
        spawn_connect(attempt, mode, VersionPolicy::Standard, cancel, None);
    });
    mgr
}

fn request(is_reconnect: bool) -> Result<(Server, (u64, u64)), String> {
    if !managed() {
        return Err("Local server is disabled".into());
    }
    let m = manager();
    let (tx, rx) = mpsc::channel();
    let reply_id = {
        let mut inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.active = true;
        inner.next_reply = inner.next_reply.wrapping_add(1);
        let id = inner.next_reply;
        inner.waiters.insert(id, tx);
        id
    };
    let event = if is_reconnect { Event::ReconnectRequested(reply_id) } else { Event::ConnectionRequested(reply_id) };
    dispatch(m, event);
    rx.recv()
        .unwrap_or_else(|_| Err(machine::DISPOSED_ERROR.into()))
        .map(|(http, tokens)| (server_from_http(&http), tokens))
}

fn dispatch(m: &Manager, event: Event) {
    dispatch_with(m, event, DispatchMeta::None);
}

fn dispatch_with(m: &Manager, event: Event, meta: DispatchMeta) {
    let mut replies_ok: Vec<(mpsc::Sender<WaiterReply>, HttpBase)> = Vec::new();
    let mut replies_err: Vec<(mpsc::Sender<WaiterReply>, String)> = Vec::new();
    let mut connects: Vec<(Attempt, ConnectMode)> = Vec::new();
    let mut verifies: Vec<Attempt> = Vec::new();
    let mut should_wake = false;

    let (cancel, resolved_tokens) = {
        let mut inner = m.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut published_now = false;
        let fx = machine::step(&mut inner.state, event);
        for effect in fx {
            match effect {
                Effect::Connect { attempt, mode } => connects.push((attempt, mode)),
                Effect::Verify { attempt } => verifies.push(attempt),
                Effect::Publish(data) => {
                    inner.published = Some(data);
                    let next_ver = inner.published_version.wrapping_add(1);
                    inner.published_version = next_ver;
                    m.published_version.store(next_ver, Ordering::Release);
                    published_now = true;
                    should_wake = true;
                }
                Effect::Resolve { replies, data } => {
                    for id in replies {
                        if let Some(tx) = inner.waiters.remove(&id) {
                            replies_ok.push((tx, data.clone()));
                        }
                    }
                }
                Effect::Reject { replies, error } => {
                    for id in replies {
                        if let Some(tx) = inner.waiters.remove(&id) {
                            replies_err.push((tx, error.clone()));
                        }
                    }
                }
            }
        }
        let mut notice_gen = None;
        let observed = match meta {
            DispatchMeta::Connected { service, restart } => {
                if published_now && restart::publish(restart) {
                    should_wake = true;
                }
                if inner.state.data() == Some(&service.http) {
                    service.adopted.map(|adopted| (adopted, service.bundled_version))
                } else {
                    None
                }
            }
            DispatchMeta::RestartFailed { error, raw, generation } => {
                if restart::fail(generation, error.clone()) {
                    should_wake = true;
                }
                if !raw.is_empty() {
                    eprintln!("opencode-rune: local background service restart failed: {raw}");
                }
                let (changed, service_gen) = version_notice::on_restart_failed(error);
                if changed {
                    should_wake = true;
                }
                notice_gen = Some(service_gen);
                None
            }
            DispatchMeta::None => None,
        };
        if published_now {
            let (changed, service_gen) = version_notice::on_published(observed);
            if changed {
                should_wake = true;
            }
            notice_gen = Some(service_gen);
        } else if let Some((adopted, bundled)) = observed {
            let (changed, service_gen) = version_notice::observe(adopted, bundled, None);
            if changed {
                should_wake = true;
            }
            notice_gen = Some(service_gen);
        }
        let resolved_tokens = if replies_ok.is_empty() {
            (0, 0)
        } else {
            (inner.published_version, notice_gen.unwrap_or_else(version_notice::service_gen))
        };
        (inner.cancel.clone(), resolved_tokens)
    };

    for (tx, data) in replies_ok {
        tx.send(Ok((data, resolved_tokens))).ok();
    }
    for (tx, err) in replies_err {
        tx.send(Err(err)).ok();
    }
    if should_wake {
        wake_all();
    }
    for (attempt, mode) in connects {
        spawn_connect(attempt, mode, VersionPolicy::Standard, cancel.clone(), None);
    }
    for attempt in verifies {
        spawn_verify(attempt, cancel.clone());
    }
}

fn spawn_connect(
    attempt: Attempt,
    mode: ConnectMode,
    policy: VersionPolicy,
    cancel: Arc<AtomicBool>,
    restart_req: Option<restart::RestartRequest>,
) {
    let _ = std::thread::Builder::new().name("opencode-sidecar".into()).spawn(move || {
        let Some(m) = MANAGER.get() else { return };
        let mut restart_req = restart_req;
        let generation = restart_req.as_ref().map(|req| req.generation);
        // Wait for any in-flight `disable()` stop to finish before probing or spawning.
        drop(STOP_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if cancel.load(Ordering::Acquire) || m.disposed.load(Ordering::Acquire) {
            return;
        }
        // A user-triggered restart must stop a healthy same-version service too: otherwise
        // `service::ensure` adopts it and the fresh service environment is never applied. The
        // restart hook (for example the free-identity purge) runs under the same lock after the
        // old engine stopped and before the fresh one starts, so no probe or launch races it.
        if policy == VersionPolicy::RequireBundled {
            let (reuse, isolated) = server_flags();
            let failure = {
                let _guard = STOP_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if cancel.load(Ordering::Acquire) || m.disposed.load(Ordering::Acquire) {
                    return;
                }
                let stop_failure = if !reuse && !super::local_server_disabled() {
                    let env = shell_env::service_env(isolated);
                    match registration_file(false, isolated, Some(&env)) {
                        Some(file) => match service::stop(&file, service::PtyMode::Handoff, service::DEFAULT_TIMING) {
                            Ok(()) => None,
                            Err(err) => {
                                eprintln!("opencode-rune: could not stop local background service before restart: {err}");
                                Some((err, version_notice::RestartError::StopFailed))
                            }
                        },
                        None => None,
                    }
                } else {
                    None
                };
                stop_failure.or_else(|| {
                    let hook = restart_req.as_mut().and_then(|req| req.hook.take());
                    hook.and_then(|hook| match hook() {
                        Ok(()) => None,
                        Err(err) => {
                            eprintln!("opencode-rune: local background service restart hook failed: {err}");
                            Some((err.clone(), version_notice::RestartError::Detail(err)))
                        }
                    })
                })
            };
            if let Some((raw, error)) = failure {
                if !cancel.load(Ordering::Acquire) && !m.disposed.load(Ordering::Acquire) {
                    dispatch_with(
                        m,
                        Event::ConnectFailed { attempt, error: raw.clone() },
                        DispatchMeta::RestartFailed { error, raw, generation },
                    );
                }
                return;
            }
            if cancel.load(Ordering::Acquire) || m.disposed.load(Ordering::Acquire) {
                return;
            }
        }
        if mode == ConnectMode::Initial
            && policy == VersionPolicy::Standard
            && let Some(connected) = probe_initial()
        {
            if cancel.load(Ordering::Acquire) || m.disposed.load(Ordering::Acquire) {
                return;
            }
            let data = connected.http.clone();
            dispatch_with(
                m,
                Event::ProbeSucceeded { attempt, data },
                DispatchMeta::Connected { service: connected, restart: None },
            );
            return;
        }
        match ensure_service(mode, policy, &cancel) {
            Ok(connected) => {
                if !cancel.load(Ordering::Acquire) && !m.disposed.load(Ordering::Acquire) {
                    let data = connected.http.clone();
                    let restart = if policy == VersionPolicy::RequireBundled { generation } else { None };
                    dispatch_with(
                        m,
                        Event::ConnectSucceeded { attempt, data },
                        DispatchMeta::Connected { service: connected, restart },
                    );
                }
            }
            Err(error) => {
                if !cancel.load(Ordering::Acquire) && !m.disposed.load(Ordering::Acquire) {
                    eprintln!("opencode-rune: local background service failed: {error}");
                    let meta = if policy == VersionPolicy::RequireBundled {
                        DispatchMeta::RestartFailed {
                            error: version_notice::classify_restart_error(&error),
                            raw: error.clone(),
                            generation,
                        }
                    } else {
                        DispatchMeta::None
                    };
                    dispatch_with(m, Event::ConnectFailed { attempt, error }, meta);
                }
            }
        }
    });
}

fn spawn_verify(attempt: Attempt, cancel: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new().name("opencode-sidecar-verify".into()).spawn(move || {
        let Some(m) = MANAGER.get() else { return };
        if cancel.load(Ordering::Acquire) || m.disposed.load(Ordering::Acquire) {
            return;
        }
        match ensure_service(ConnectMode::Initial, VersionPolicy::Standard, &cancel) {
            Ok(connected) => {
                if !cancel.load(Ordering::Acquire) && !m.disposed.load(Ordering::Acquire) {
                    let data = connected.http.clone();
                    dispatch_with(
                        m,
                        Event::VerifySucceeded { attempt, data },
                        DispatchMeta::Connected { service: connected, restart: None },
                    );
                }
            }
            Err(error) => {
                if !cancel.load(Ordering::Acquire) && !m.disposed.load(Ordering::Acquire) {
                    eprintln!("opencode-rune: local background service verification failed: {error}");
                    dispatch(m, Event::VerifyFailed { attempt, error });
                }
            }
        }
    });
}

/// Fast non-spawning initial probe (packages/desktop/src/main/service/sidecar-probe.ts,
/// background-service.ts:44-50).
fn probe_initial() -> Option<ConnectedService> {
    let (reuse, isolated) = server_flags();
    let file = registration_file(reuse, isolated, None)?;
    let required = if reuse || isolated { None } else { cli::bundled_probe_version() };
    let found = service::discover(&file, required.as_deref())?;
    let password = found.endpoint.password.filter(|p| !p.is_empty())?;
    let origin = service::normalize_origin(&found.endpoint.url)?;
    let bundled_version = if reuse { None } else { cli::resolve_version_fast(isolated) };
    let adopted = found.version.map(|version| version_notice::AdoptedService {
        pid: Some(found.pid),
        version,
    });
    Some(ConnectedService {
        http: HttpBase::new(origin).with_password(password),
        adopted,
        bundled_version,
    })
}

fn server_flags() -> (bool, bool) {
    let packaged = !cfg!(debug_assertions);
    let flag = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
    let reuse = !packaged && flag("OPENCODE_DESKTOP_REUSE_SERVER");
    let isolated = !packaged && !reuse && flag("OPENCODE_DESKTOP_ISOLATED_SERVER");
    (reuse, isolated)
}

/// Keeps OpenCode client discovery away from the shared global `service.json` registration: the
/// desktop adopts only the service its own sidecar launched in Wazi's private engine state folder.
/// A debug launch that reuses a development server keeps upstream's public registration lookup.
pub(crate) fn configure_private_registration() {
    let (reuse, isolated) = server_flags();
    if reuse {
        return;
    }
    let Some(state) = private_state_dir(isolated) else {
        eprintln!("opencode-rune: could not resolve Wazi's private OpenCode state folder");
        return;
    };
    opencode_kit::local_service::set_private_state_dir(state);
}

fn private_state_dir(isolated: bool) -> Option<PathBuf> {
    if isolated { crate::dirs::data() } else { crate::dirs::engine_root().map(|r| r.join("state")) }
}

fn lookup_env(env: Option<&BTreeMap<String, String>>, key: &str) -> Option<std::ffi::OsString> {
    let Some(map) = env else {
        return std::env::var_os(key);
    };
    map.get(key)
        .or_else(|| {
            if cfg!(windows) {
                map.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
            } else {
                None
            }
        })
        .map(std::ffi::OsString::from)
}

fn registration_file(reuse: bool, isolated: bool, env: Option<&BTreeMap<String, String>>) -> Option<PathBuf> {
    let var = |k: &str| lookup_env(env, k);
    if reuse {
        if let Some(custom) = var("OPENCODE_DESKTOP_REUSE_SERVICE_FILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom));
        }
        return service::state_dir_with(var).map(|d| d.join("opencode").join("service.json"));
    }
    // Use the same private path even on the initial probe before service_env runs.
    let state = private_state_dir(isolated)?;
    let local = var("OPENCODE_DESKTOP_SERVER_CHANNEL").is_some_and(|v| v == "local");
    let name = if local { "service-local.json" } else { "service.json" };
    Some(state.join("opencode").join(name))
}

/// BackgroundService.ensure (packages/desktop/src/main/service/background-service.ts:52-156).
fn ensure_service(mode: ConnectMode, policy: VersionPolicy, disposed: &AtomicBool) -> Result<ConnectedService, String> {
    let (reuse, isolated) = server_flags();
    let mut env = shell_env::service_env(isolated);
    if !reuse && crate::dirs::engine_env().is_none() {
        return Err("Cannot resolve Wazi's private OpenCode folders".into());
    }
    let resolved = cli::resolve(&env, isolated)?;
    let file =
        registration_file(reuse, isolated, Some(&env)).ok_or_else(|| "Could not resolve service registration path".to_owned())?;
    if let Some(saved) = shell_env::saved_service_env(&file, &env)
        && !saved.is_empty()
    {
        let keys: Vec<&str> = saved.keys().map(String::as_str).collect();
        eprintln!(
            "opencode-rune: applying saved background service env keys: {}",
            keys.join(", ")
        );
        shell_env::apply_saved_service_env(&mut env, saved);
    }

    let bundled_version = if reuse || !resolved.bundled { None } else { resolved.version.clone() };
    let version = match policy {
        VersionPolicy::Standard => {
            bundled_version.as_deref().and_then(|v| cli::service_version(isolated, mode, v))
        }
        VersionPolicy::RequireBundled => {
            if reuse {
                None
            } else {
                let Some(v) = bundled_version.as_deref() else {
                    return Err(version_notice::ERR_NO_BUNDLED.to_owned());
                };
                Some(v.to_owned())
            }
        }
    };

    let mut command = resolved.command.clone();
    command.push("serve".into());
    command.push("--service".into());
    if isolated {
        // 0x0c0c = 3084 (background-service.ts:67): fixed port prevents two isolated servers
        // from booting against the same database.
        command.push("--hostname".into());
        command.push("0.0.0.0".into());
        command.push("--port".into());
        command.push(0x0c0c_u16.to_string());
    } else if !reuse {
        // Another OpenCode service can own the default port. Read the assigned
        // loopback address from Wazi's private service.json after startup.
        command.extend(["--hostname", "127.0.0.1", "--port", "0"].map(String::from));
    }

    let run = |req_version: Option<&str>| {
        service::ensure(
            &service::EnsureOptions {
                file: &file,
                version: req_version,
                command: &command,
                env: &env,
                timing: service::DEFAULT_TIMING,
                on_retry: &report_retry_notice,
            },
            disposed,
        )
    };

    let discovered = match run(version.as_deref()) {
        Ok(found) => found,
        Err(err)
            if resolved.bundled
                && cli::should_retry_ensure(version.as_deref(), &err)
                && resolved.version.is_some() =>
        {
            run(resolved.version.as_deref())?
        }
        Err(err) => return Err(err),
    };

    let password = discovered
        .endpoint
        .password
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "V2 CLI background service did not provide authentication".to_owned())?;
    let origin = service::normalize_origin(&discovered.endpoint.url)
        .ok_or_else(|| format!("Invalid background service URL: {}", discovered.endpoint.url))?;

    let running_version = discovered.version.or_else(|| service::read_info(&file).and_then(|i| i.version));
    if mode == ConnectMode::Initial
        && let (Some(staged), Some(bundled_ver)) = (resolved.staged_binary.clone(), resolved.version.clone())
        && let Some(running_ver) = running_version.as_deref()
    {
        let keep = cli::kept_stages(&bundled_ver, Some(running_ver));
        let _ = std::thread::Builder::new()
            .name("opencode-cli-clean".into())
            .spawn(move || cli::clean_stages(&staged, &keep));
    }

    let adopted = running_version.map(|version| version_notice::AdoptedService {
        pid: Some(discovered.pid),
        version,
    });
    Ok(ConnectedService {
        http: HttpBase::new(origin).with_password(password),
        adopted,
        bundled_version,
    })
}

use std::sync::mpsc::{self, Receiver};

use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::dialog::DialogSize;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{self, Fit};
use opencode_ui::focus::FocusExt as _;
use rune::{Color, El, Key, TextEdit, Tx, col, el, row, text};
use rune_kit::ButtonVariant;

use super::{
    auto, Backend, Job, Msg, Outcome, Prefs, Report, load_prefs, save_prefs, worker::run_job,
};
use crate::App;
use crate::pickers::PickerHost as _;

const ID: &str = "overlay.wazi_egress";
const WATCH_MS: i64 = 8_000;
const MAX_LINES: usize = 40;
const MAX_RECENT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmAction {
    Rotate,
    ResetUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeKind {
    Working,
    Success,
    Error,
}

#[derive(Clone, Debug)]
struct LiveNotice {
    kind: NoticeKind,
    title: String,
    detail: String,
    /// Recent progress lines (newest last). Kept short for the popup.
    progress: Vec<String>,
    /// Monotonic bump so a replacement is visibly "new".
    seq: u64,
    /// Auto-hide deadline for finished notices (ms). `None` means keep visible.
    hide_at_ms: Option<i64>,
}

#[derive(Clone, Debug)]
struct RecentStep {
    at_ms: i64,
    text: String,
}

enum Phase {
    Idle,
    Busy {
        rx: Receiver<Msg>,
        clears_limit: bool,
        auto_rotate: bool,
        deactivate: bool,
    },
}

impl Default for Phase {
    fn default() -> Self {
        Phase::Idle
    }
}

#[derive(Default)]
struct RouterState {
    open: bool,
    loaded: bool,
    prefs: Prefs,
    phase: Phase,
    lines: Vec<String>,
    recent: Vec<RecentStep>,
    report: Option<Report>,
    /// Automatic rotation cycle: hold detection, rotation, engine restart and `continue`.
    auto_state: auto::State,
    /// Whether the enabled route was reachable on the last watchdog check.
    /// `None` when routing is off or nothing has been checked yet.
    proxy_alive: Option<bool>,
    /// When the route watchdog last started a check.
    last_watch_ms: i64,
    /// A background liveness check in flight.
    watch_rx: Option<Receiver<bool>>,
    proxy_edit: TextEdit,
    tor_port_edit: TextEdit,
    tor_port_invalid: bool,
    wg_edit: TextEdit,
    /// Inline confirm/explain card (Electron-style).
    confirm: Option<ConfirmAction>,
    /// Last user-facing error for the hero.
    last_error: Option<String>,
    /// Persistent top-right live status popup. Replaced by new status; not auto-dismissed.
    notice: Option<LiveNotice>,
    notice_seq: u64,
    /// Last time watchdog auto-triggered a repair (ms). Prevents repair loops.
    last_auto_repair_ms: i64,
}

static STATE: Slot<RouterState> = Slot::new();

pub struct EgressFeature;

impl Feature<App> for EgressFeature {
    fn id(&self) -> &'static str {
        "feature.wazi.egress"
    }

    fn register(&self, b: &mut KernelBuilder<App>) {
        b.register_slot(&STATE);
        b.schedule(crate::tick::stage::INGEST_HYDRATE, "wazi_egress.poll", poll);
        b.register_overlay(
            OverlayRegistration::<App>::new(ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let open = s.kernel.slots.get(&STATE).open;
                    let has_notice = s.kernel.slots.get(&STATE).notice.is_some();
                    if !open && !has_notice {
                        return Vec::new();
                    }
                    let p = &crate::palette::pal(s.dark(cx));
                    let mut out = Vec::new();
                    if open {
                        let panel = card(s, p).modal_tx(true, |s: &mut App, tx: &mut Tx| {
                            close(s, tx)
                        });
                        out.extend(widgets::sized_modal(
                            "wazi-egress",
                            p,
                            DialogSize::Tall,
                            Fit::Fixed,
                            widgets::dialog_window(cx, s.effective_zoom()),
                            panel,
                        ));
                    }
                    if let Some(notice) = notice_overlay(s, p) {
                        out.push(notice);
                    }
                    out
                })
                .with_key(|s, ev, tx| {
                    if s.kernel.slots.get(&STATE).open && ev.key == Key::Escape {
                        close(s, tx);
                        return true;
                    }
                    false
                })
                .with_dismiss(|s, tx| close(s, tx)),
        );
    }
}

fn now_ms(s: &App) -> i64 {
    *s.now_ms
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    s.close_picker(false);
    s.composer.focused = false;
    {
        let state = s.kernel.slots.get_mut(&STATE);
        state.open = true;
        state.confirm = None;
        if !state.loaded {
            let prefs = load_prefs();
            state.proxy_edit = TextEdit::new(prefs.proxy.as_str());
            state.tor_port_edit = TextEdit::new(&prefs.tor_port.to_string());
            state.wg_edit = TextEdit::new(prefs.wg_config.as_str());
            state.prefs = prefs;
            state.loaded = true;
        }
    }
    AppOverlays::on_overlay_opened(s, ID, None);
    spawn_job(s, Job::Status);
    tx.instant();
}

fn close(s: &mut App, tx: &mut Tx) {
    {
        let state = s.kernel.slots.get_mut(&STATE);
        state.open = false;
        state.confirm = None;
    }
    AppOverlays::on_overlay_closed(s, ID);
    if crate::auto_focus_composer(tx) && s.has_composer() && !s.settings_open() {
        s.composer.focused = true;
    }
    tx.animated();
}

fn push_line(state: &mut RouterState, line: String) {
    if line.trim().is_empty() {
        return;
    }
    let text = line.trim().to_owned();
    state.lines.push(text.clone());
    if state.lines.len() > MAX_LINES {
        let drop = state.lines.len() - MAX_LINES;
        state.lines.drain(0..drop);
    }
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    state.recent.push(RecentStep { at_ms, text: text.clone() });
    if state.recent.len() > MAX_RECENT {
        let drop = state.recent.len() - MAX_RECENT;
        state.recent.drain(0..drop);
    }
    // Keep the live popup in sync while a job is active.
    if let Some(notice) = state.notice.as_mut() {
        if matches!(notice.kind, NoticeKind::Working) {
            notice.detail = text;
            sync_notice_progress(state);
        }
    }
}

fn sync_notice_progress(state: &mut RouterState) {
    let tail: Vec<String> = state.lines.iter().rev().take(5).cloned().collect::<Vec<_>>().into_iter().rev().collect();
    if let Some(notice) = state.notice.as_mut() {
        notice.progress = tail;
    }
}

fn set_notice(state: &mut RouterState, kind: NoticeKind, title: impl Into<String>, detail: impl Into<String>) {
    state.notice_seq = state.notice_seq.wrapping_add(1);
    let detail = detail.into();
    let detail = if detail.trim().is_empty() { "Working...".to_owned() } else { detail };
    state.notice = Some(LiveNotice {
        kind,
        title: title.into(),
        detail,
        progress: Vec::new(),
        seq: state.notice_seq,
        hide_at_ms: None,
    });
    sync_notice_progress(state);
}

fn notice_for_job(job: &Job) -> (&'static str, &'static str) {
    match job {
        Job::Status => ("Checking egress route", "Checking the current route and exit..."),
        Job::Rotate { .. } => ("Verifying stable IP and free usage", "Pass 1/3 - Checking the current connection..."),
        Job::Install => ("Installing Cloudflare WARP", "Installing and configuring the WARP local proxy..."),
        Job::Repair => ("Repairing Cloudflare WARP", "Trying a safe reconnect first (no admin prompt)..."),
        Job::Enable => ("Turning routing on", "Connecting and verifying the selected route..."),
        Job::Deactivate { .. } => ("Turning routing off", "Restoring the direct connection..."),
    }
}

fn begin_notice_for_job(state: &mut RouterState, job: &Job) {
    let (title, detail) = notice_for_job(job);
    set_notice(state, NoticeKind::Working, title, detail);
}

fn finish_notice(state: &mut RouterState, outcome: &Outcome, was_rotate: bool, auto_rotate: bool, now: i64) {
    let was_status = state
        .notice
        .as_ref()
        .is_some_and(|n| n.title == "Checking egress route");
    // Routine successful status checks shouldn't create a sticky popup out of nowhere.
    if outcome.ok && !was_rotate && !state.open && was_status {
        state.notice = None;
        return;
    }
    if outcome.ok && !was_rotate && !was_status && state.notice.is_none() {
        // Don't invent a popup for silent background completions with no prior notice.
        return;
    }

    let (kind, title) = if outcome.ok {
        (
            NoticeKind::Success,
            if was_rotate { "New IP ready" } else { "Egress router updated" },
        )
    } else {
        (
            NoticeKind::Error,
            if was_rotate { "Could not get a fresh IP" } else { "Egress router needs attention" },
        )
    };
    state.notice_seq = state.notice_seq.wrapping_add(1);
    let mut detail = outcome.summary.trim().to_owned();
    if detail.is_empty() {
        detail = if outcome.ok { "Done.".to_owned() } else { "Something went wrong.".to_owned() };
    }
    if outcome.ok && was_rotate && auto_rotate {
        detail.push_str(" Wazi is resuming automatically.");
    }
    if !outcome.ok {
        let lower = detail.to_ascii_lowercase();
        if lower.contains("warp") || lower.contains("tunnel") || lower.contains("proxy") {
            detail.push_str(" You can use Repair WARP, then try again.");
        }
    }
    state.notice = Some(LiveNotice {
        kind,
        title: title.to_owned(),
        detail,
        progress: Vec::new(),
        seq: state.notice_seq,
        hide_at_ms: (kind == NoticeKind::Success).then_some(now.saturating_add(8_000)),
    });
    sync_notice_progress(state);
}

fn status_label(state: &RouterState) -> String {
    if matches!(state.phase, Phase::Busy { .. }) {
        return "Egress · Check".to_owned();
    }
    if !state.prefs.enabled {
        "Egress · Off".to_owned()
    } else if state.proxy_alive == Some(false) {
        "Egress · Check".to_owned()
    } else {
        "Egress · On".to_owned()
    }
}

fn status_title(state: &RouterState, p: &Pal) -> (Color, &'static str) {
    if matches!(state.phase, Phase::Busy { .. }) {
        (p.warning, "Egress · Check")
    } else if !state.prefs.enabled {
        (p.faint, "Egress · Off")
    } else if state.proxy_alive == Some(false) {
        (p.warning, "Egress · Check")
    } else {
        (p.success, "Egress · On")
    }
}

fn pill_copy(state: &RouterState) -> (&'static str, &'static str) {
    if matches!(state.phase, Phase::Busy { .. }) {
        return ("Egress · Check", "Automatic routing is checking a route · click to open Egress");
    }
    if !state.prefs.enabled {
        return ("Egress · Off", "Automatic routing is off · click to open Egress");
    }
    if state.proxy_alive == Some(false) {
        return ("Egress · Check", "Automatic routing needs attention · click to open Egress");
    }
    ("Egress · On", "Automatic routing is on · click to open Egress")
}

fn spawn_job(s: &mut App, job: Job) -> bool {
    if matches!(s.kernel.slots.get(&STATE).phase, Phase::Busy { .. }) {
        return false;
    }
    let prefs = s.kernel.slots.get(&STATE).prefs.clone();
    let (tx, rx) = mpsc::channel::<Msg>();
    let clears_limit = matches!(job, Job::Rotate { .. });
    let auto_rotate = matches!(job, Job::Rotate { auto: true });
    let deactivate = matches!(job, Job::Deactivate { .. });
    let is_status = matches!(job, Job::Status);
    let (notice_title, notice_detail) = notice_for_job(&job);
    let notice_title = notice_title.to_owned();
    let notice_detail = notice_detail.to_owned();
    let spawn = std::thread::Builder::new().name("wazi-egress".into()).spawn(move || {
        let step_tx = tx.clone();
        let step = move |msg: Msg| {
            let _ = step_tx.send(msg);
        };
        let outcome = run_job(job, prefs, &step);
        step(Msg::Done(Box::new(outcome)));
    });
    match spawn {
        Ok(_) => {
            let state = s.kernel.slots.get_mut(&STATE);
            state.phase = Phase::Busy { rx, clears_limit, auto_rotate, deactivate };
            // Routine status checks shouldn't create a sticky popup; real actions do.
            let show_notice = !is_status || state.notice.is_some();
            if show_notice {
                set_notice(state, NoticeKind::Working, notice_title, notice_detail);
            }
            true
        }
        Err(err) => {
            let state = s.kernel.slots.get_mut(&STATE);
            push_line(state, format!("Could not start egress worker: {err}"));
            set_notice(
                state,
                NoticeKind::Error,
                "Egress router needs attention",
                format!("Could not start the egress worker: {err}"),
            );
            false
        }
    }
}

fn auto_eligible(s: &App) -> bool {
    let state = s.kernel.slots.get(&STATE);
    state.loaded && state.prefs.enabled && state.prefs.auto && state.prefs.rotatable()
}

fn observe_auto(s: &App, state: &auto::State) -> auto::Observation {
    let egress = s.kernel.slots.get(&STATE);
    let restart = match state {
        auto::State::Restarting { generation, .. } => observe_restart(*generation),
        _ => auto::RestartObserved::None,
    };
    auto::Observation {
        now_ms: now_ms(s),
        eligible: auto_eligible(s),
        hold: crate::free_limit::hold_reset(s).is_some(),
        busy: matches!(egress.phase, Phase::Busy { .. }),
        restart,
    }
}

fn observe_restart(generation: u64) -> auto::RestartObserved {
    use crate::servers::sidecar::RestartStatus;
    match crate::servers::sidecar::restart_status() {
        RestartStatus::Pending { generation: g } if g == generation => auto::RestartObserved::Pending,
        RestartStatus::Published { generation: g } if g == generation => {
            let consumed = !crate::servers::runtime::has_unconsumed_sidecar_publication();
            // Once the runtime has consumed the published sidecar, treat as ready to continue.
            let ready = consumed;
            auto::RestartObserved::Published { consumed, ready }
        }
        RestartStatus::Failed { generation: g, error } if g == generation => auto::RestartObserved::Failed(error),
        RestartStatus::Idle => auto::RestartObserved::Reset,
        _ => auto::RestartObserved::Superseded,
    }
}

fn restart_error_description(error: &crate::servers::sidecar::RestartError) -> String {
    crate::servers::sidecar::restart_error_description(error)
}

fn drive_auto(s: &mut App, event: Option<auto::Event>) -> bool {
    let mut state = std::mem::take(&mut s.kernel.slots.get_mut(&STATE).auto_state);
    let mut pending = event;
    let mut acted = false;
    loop {
        let ev = match pending.take() {
            Some(ev) => ev,
            None => {
                let idle_hold = auto_eligible(s) && crate::free_limit::hold_reset(s).is_some();
                if matches!(state, auto::State::Rotating { .. })
                    || (matches!(state, auto::State::Idle) && !idle_hold)
                {
                    break;
                }
                auto::Event::Tick(observe_auto(s, &state))
            }
        };
        let effects = auto::step(&mut state, ev);
        let mut follow = None;
        for effect in effects {
            acted = true;
            match effect {
                auto::Effect::Rotate => {
                    // Show live top-right progress notice (no modal forced open).
                    {
                        let state = s.kernel.slots.get_mut(&STATE);
                        set_notice(
                            state,
                            NoticeKind::Working,
                            "Getting a fresh IP",
                            "Free-limit detected. Wazi is getting a fresh WARP exit, verifying it, and will auto-continue when ready.",
                        );
                    }
                    if !spawn_job(s, Job::Rotate { auto: true }) {
                        follow = Some(auto::Event::RotateSkipped { now_ms: now_ms(s) });
                    }
                }
                auto::Effect::ArmContinue(session) => {
                    crate::usage_reset::arm_continue(s, &session, 0);
                }
                auto::Effect::DisarmContinue => {
                    crate::usage_reset::disarm_continue(s);
                }
                auto::Effect::ClearHold => {
                    crate::free_limit::clear(s);
                }
                auto::Effect::RestartStalled(stall) => {
                    let (kind, detail) = match stall {
                        auto::Stall::Failed(error) => (
                            NoticeKind::Error,
                            format!("The new route is ready, but the engine restart failed. {}", restart_error_description(&error)),
                        ),
                        auto::Stall::TimedOut => (
                            NoticeKind::Error,
                            "The new route is ready, but the engine did not come back in time. Wazi will try again when ready.".to_owned(),
                        ),
                        auto::Stall::Reset => (
                            NoticeKind::Working,
                            "The engine restart was interrupted. Wazi will retry when the limit is still active.".to_owned(),
                        ),
                    };
                    let state = s.kernel.slots.get_mut(&STATE);
                    set_notice(state, kind, "Egress router needs attention", detail);
                }
                auto::Effect::ContinueStalled => {
                    let state = s.kernel.slots.get_mut(&STATE);
                    set_notice(
                        state,
                        NoticeKind::Error,
                        "New IP is ready",
                        "The new route is ready. If the chat did not continue automatically, press Continue.",
                    );
                }
            }
            if follow.is_some() {
                break;
            }
        }
        pending = follow;
        if pending.is_none() {
            break;
        }
    }
    s.kernel.slots.get_mut(&STATE).auto_state = state;
    acted
}

fn auto_wake_ms(s: &App) -> Option<i64> {
    let state = s.kernel.slots.get(&STATE);
    let now = now_ms(s);
    let at = match &state.auto_state {
        auto::State::Quiet { until_ms, .. } => *until_ms,
        auto::State::Waiting { due_ms, .. } => (*due_ms).min(now.saturating_add(30_000)),
        auto::State::Halted { retry_at_ms } => *retry_at_ms,
        auto::State::Restarting { started_ms, .. } => {
            now.saturating_add(auto::TICK_MS).min(started_ms.saturating_add(auto::RESTART_TIMEOUT_MS))
        }
        auto::State::Idle | auto::State::Rotating { .. } => return None,
    };
    (at > now).then_some(at)
}

fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.kernel.slots.get(&STATE).loaded {
        let prefs = load_prefs();
        let now = now_ms(s);
        let state = s.kernel.slots.get_mut(&STATE);
        state.proxy_edit = TextEdit::new(prefs.proxy.as_str());
        state.tor_port_edit = TextEdit::new(&prefs.tor_port.to_string());
        state.wg_edit = TextEdit::new(prefs.wg_config.as_str());
        state.prefs = prefs;
        state.loaded = true;
        state.last_watch_ms = now - WATCH_MS;
        state.proxy_alive = None;
        changed = true;
    }
    loop {
        let step_result = {
            let state = s.kernel.slots.get(&STATE);
            match &state.phase {
                Phase::Idle => None,
                Phase::Busy { rx, .. } => Some(rx.try_recv()),
            }
        };
        let Some(result) = step_result else { break };
        match result {
            Ok(Msg::Step(line)) => {
                push_line(s.kernel.slots.get_mut(&STATE), line);
                changed = true;
            }
            Ok(Msg::Done(outcome)) => {
                let (was_rotate, auto_rotate, _deactivate, save) = {
                    let state = s.kernel.slots.get_mut(&STATE);
                    let (was_rotate, auto_rotate, deactivate) = match state.phase {
                        Phase::Busy { clears_limit, auto_rotate, deactivate, .. } => (clears_limit, auto_rotate, deactivate),
                        Phase::Idle => (false, false, false),
                    };
                    state.phase = Phase::Idle;
                    state.watch_rx = None;
                    if outcome.ok && outcome.enable_routing {
                        state.prefs.enabled = true;
                    }
                    if deactivate && outcome.ok {
                        state.prefs.enabled = false;
                        state.prefs.trusted_restore = 0;
                        state.prefs.wg_started = false;
                        state.prefs.wg_tunnel.clear();
                        state.proxy_alive = None;
                    }
                    if outcome.trusted_changed != 0 {
                        state.prefs.trusted_restore |= outcome.trusted_changed;
                    }
                    if let Some((tunnel, started)) = &outcome.wireguard {
                        state.prefs.wg_tunnel = tunnel.clone();
                        state.prefs.wg_started = *started;
                    }
                    let mut save = (outcome.ok && outcome.enable_routing)
                        || outcome.trusted_changed != 0
                        || outcome.wireguard.is_some()
                        || (deactivate && outcome.ok);
                    if state.prefs.backend == Backend::Proxy {
                        let disk = load_prefs();
                        if disk.proxy == state.prefs.proxy {
                            if state.prefs.proxy_active != disk.proxy_active {
                                state.prefs.proxy_active = disk.proxy_active;
                                save = true;
                            }
                            if state.prefs.persisted_proxy_active().is_none() {
                                let _ = state.prefs.ensure_proxy_active();
                            }
                        }
                    }
                    state.proxy_alive = if !state.prefs.enabled {
                        None
                    } else if outcome.ok && outcome.enable_routing {
                        Some(true)
                    } else if let Some(report) = &outcome.report {
                        Some(if report.backend == "warp" { report.tunnel_ok } else { report.connected })
                    } else {
                        state.proxy_alive
                    };
                    state.last_watch_ms = *s.now_ms;
                    if let Some(report) = &outcome.report {
                        state.report = Some(report.clone());
                    }
                    push_line(state, outcome.summary.clone());
                    (was_rotate, auto_rotate, deactivate, save)
                };
                if save {
                    save_prefs(&s.kernel.slots.get(&STATE).prefs);
                }
                changed = true;
                {
                    let state = s.kernel.slots.get_mut(&STATE);
                    state.last_error = if outcome.ok { None } else { Some(outcome.summary.clone()) };
                    state.confirm = None;
                }
                {
                    let now = now_ms(s);
                    let state = s.kernel.slots.get_mut(&STATE);
                    finish_notice(state, &outcome, was_rotate, auto_rotate, now);
                }
                let now = now_ms(s);
                let mut auto_event = None;
                if was_rotate && auto_rotate {
                    let session = match &*s.route { crate::Route::Session { id, .. } => Some(id.clone()), _ => None };
                    if outcome.ok {
                        if outcome.restart_engine {
                            // Rotation deferred identity purge to restart hook. Restart the engine so the
                            // fresh process picks up the clean identity, then force-continue the session.
                            let hook = Some(Box::new(|| -> Result<(), String> {
                                let _ = super::worker::purge_free_identity();
                                Ok(())
                            }) as crate::servers::sidecar::RestartHook);
                            let generation = crate::servers::sidecar::restart_service_with(hook);
                            match generation {
                                Some(generation) => {
                                    auto_event = Some(auto::Event::Rotated {
                                        now_ms: now,
                                        end: auto::RotationEnd::Restarting { generation, session: session.clone() },
                                    });
                                }
                                None => {
                                    // Restart didn't start (unmanaged/disposed). Purge inline as fallback and continue.
                                    let _ = super::worker::purge_free_identity();
                                    auto_event = Some(auto::Event::Rotated {
                                        now_ms: now,
                                        end: auto::RotationEnd::Live { session: session.clone() },
                                    });
                                }
                            }
                        } else {
                            // Live gateway/proxy swap or routing off: route is already usable. Force-continue.
                            auto_event = Some(auto::Event::Rotated {
                                now_ms: now,
                                end: auto::RotationEnd::Live { session: session.clone() },
                            });
                        }
                        // Force-arm continue immediately as a safety net in addition to the state machine.
                        // usage_reset::arm_continue is idempotent-ish (overwrites marker) and the poll will
                        // only submit when continue_ready() is true (hold cleared, session ready, etc.).
                        if let Some(id) = session.as_deref() {
                            crate::free_limit::clear(s);
                            crate::usage_reset::arm_continue(s, id, 1500);
                        }
                    } else {
                        auto_event = Some(auto::Event::Rotated { now_ms: now, end: auto::RotationEnd::Failed });
                    }
                } else if outcome.restart_engine {
                    // Non-auto routing change (Turn on/off, Repair, Connect, manual rotate): restart the
                    // engine so it picks up the current proxy/gateway env. The engine's proxy env is baked
                    // at spawn, so a recreated local gateway (new ephemeral port) leaves it ECONNREFUSED.
                    if was_rotate {
                        // Manual rotate deferred identity purge to restart hook.
                        let hook = Some(Box::new(|| -> Result<(), String> {
                            let _ = super::worker::purge_free_identity();
                            Ok(())
                        }) as crate::servers::sidecar::RestartHook);
                        if crate::servers::sidecar::restart_service_with(hook).is_none() {
                            let _ = super::worker::purge_free_identity();
                        }
                    } else {
                        let _ = crate::servers::sidecar::restart_service();
                    }
                    if was_rotate && outcome.ok {
                        if let Some(id) = match &*s.route { crate::Route::Session { id, .. } => Some(id.clone()), _ => None } {
                            crate::free_limit::clear(s);
                            crate::usage_reset::arm_continue(s, &id, 1500);
                        }
                    }
                } else if was_rotate && outcome.ok {
                    // Manual rotate with live swap (no restart needed).
                    if let Some(id) = match &*s.route { crate::Route::Session { id, .. } => Some(id.clone()), _ => None } {
                        crate::free_limit::clear(s);
                        crate::usage_reset::arm_continue(s, &id, 1500);
                    }
                }
                if drive_auto(s, auto_event) {
                    changed = true;
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let was_auto_rotate = {
                    let state = s.kernel.slots.get_mut(&STATE);
                    let was_auto_rotate = matches!(state.phase, Phase::Busy { auto_rotate: true, clears_limit: true, .. });
                    state.phase = Phase::Idle;
                    state.watch_rx = None;
                    push_line(state, "The egress worker stopped unexpectedly.".to_owned());
                    set_notice(
                        state,
                        NoticeKind::Error,
                        "Egress router needs attention",
                        "The egress worker stopped unexpectedly. Try again, or open Egress router for details.",
                    );
                    was_auto_rotate
                };
                if was_auto_rotate {
                    let _ = drive_auto(s, Some(auto::Event::WorkerLost { now_ms: now_ms(s) }));
                }
                changed = true;
            }
        }
    }

    // Watchdog: check the enabled route is still reachable.
    let should_watch = {
        let state = s.kernel.slots.get(&STATE);
        state.loaded
            && state.prefs.enabled
            && matches!(state.phase, Phase::Idle)
            && state.watch_rx.is_none()
            && now_ms(s).saturating_sub(state.last_watch_ms) >= WATCH_MS
    };
    if should_watch {
        let prefs = s.kernel.slots.get(&STATE).prefs.clone();
        let (txw, rxw) = mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("wazi-egress-watch".into())
            .spawn(move || {
                let alive = super::worker::egress_alive(&prefs);
                let _ = txw.send(alive);
            })
            .is_ok();
        if spawned {
            let now = now_ms(s);
            let state = s.kernel.slots.get_mut(&STATE);
            state.watch_rx = Some(rxw);
            state.last_watch_ms = now;
        }
    }
    if let Some(rxw) = s.kernel.slots.get(&STATE).watch_rx.as_ref() {
        match rxw.try_recv() {
            Ok(alive) => {
                let now = now_ms(s);
                let was_alive = s.kernel.slots.get(&STATE).proxy_alive;
                {
                    let state = s.kernel.slots.get_mut(&STATE);
                    state.proxy_alive = Some(alive);
                    state.watch_rx = None;
                    state.last_watch_ms = now;
                }
                // The local egress gateway is process-local and ephemeral. After a desktop restart the
                // engine can still be running (adopted) with a stale HTTP_PROXY pointing at the old
                // gateway port, which produces ECONNREFUSED. Fix a missing gateway before upstream
                // health handling so the engine always has a valid local proxy target.
                let (needs_gateway, backend, prefs, busy) = {
                    let state = s.kernel.slots.get(&STATE);
                    let needs = state.prefs.enabled && !matches!(state.prefs.backend, Backend::WireGuard);
                    (needs, state.prefs.backend, state.prefs.clone(), matches!(state.phase, Phase::Busy { .. }))
                };
                let gateway_missing = needs_gateway && super::gateway_status().is_none();
                let can_fix_gateway = gateway_missing
                    && !busy
                    && crate::servers::sidecar::current().is_some()
                    && now.saturating_sub(s.kernel.slots.get(&STATE).last_auto_repair_ms) >= 300_000;
                if can_fix_gateway {
                    let spec = match backend {
                        Backend::Warp => Some(super::warp_upstream(prefs.port)),
                        Backend::Tor => Some(super::tor_upstream(prefs.tor_port)),
                        Backend::Proxy => prefs.active_proxy().ok().and_then(|a| super::ProxySpec::parse(&a).ok()),
                        Backend::WireGuard => None,
                    };
                    if let Some(spec) = spec {
                        match super::ensure_gateway(spec) {
                            Ok(port) => {
                                // The engine's proxy env is baked at spawn, so force a real restart
                                // to pick up the new local gateway port.
                                let restarted = crate::servers::sidecar::restart_service();
                                let state = s.kernel.slots.get_mut(&STATE);
                                state.last_auto_repair_ms = now;
                                if restarted {
                                    push_line(state, format!("Egress gateway was missing; recreated on 127.0.0.1:{port} and restarted the engine."));
                                    set_notice(
                                        state,
                                        NoticeKind::Working,
                                        "Restoring egress gateway",
                                        "The local egress gateway was recreated and the engine is restarting to use it.",
                                    );
                                } else {
                                    push_line(state, format!("Egress gateway was missing; recreated on 127.0.0.1:{port} but the engine restart could not be scheduled."));
                                    set_notice(
                                        state,
                                        NoticeKind::Error,
                                        "Egress gateway restored, restart needed",
                                        "The local egress gateway was recreated, but the engine could not be restarted automatically. Restart Wazi to reconnect the engine to it.",
                                    );
                                }
                            }
                            Err(err) => {
                                let state = s.kernel.slots.get_mut(&STATE);
                                state.last_auto_repair_ms = now;
                                push_line(state, format!("Egress gateway missing and could not be recreated: {err}"));
                                set_notice(
                                    state,
                                    NoticeKind::Error,
                                    "Egress gateway is missing",
                                    format!("The local egress gateway is missing and could not be recreated: {err}"),
                                );
                            }
                        }
                    }
                } else if alive && !gateway_missing {
                    // If we were showing a dead-route warning, replace it with a healthy status.
                    let state = s.kernel.slots.get_mut(&STATE);
                    if state.notice.as_ref().is_some_and(|n| {
                        n.kind == NoticeKind::Error
                            && (n.title == "Egress route is not healthy" || n.title == "Egress gateway is missing")
                    }) {
                        set_notice(
                            state,
                            NoticeKind::Success,
                            "Egress route is healthy",
                            "The route is reachable again. Wazi can use it for supported traffic.",
                        );
                        if let Some(n) = state.notice.as_mut() {
                            n.hide_at_ms = Some(now.saturating_add(8_000));
                        }
                    }
                } else if !alive && !gateway_missing {
                    let (auto, last_err_manual) = {
                        let state = s.kernel.slots.get(&STATE);
                        let last_err_manual = state.notice.as_ref().is_some_and(|n| {
                            let t = format!("{} {}", n.title, n.detail).to_ascii_lowercase();
                            t.contains("manual restart")
                                || t.contains("administrator permission")
                                || t.contains("access is denied")
                                || t.contains("operation was canceled by the user")
                                || t.contains("cancelled by the user")
                        });
                        (state.prefs.auto, last_err_manual)
                    };
                    let should_auto_repair = auto
                        && matches!(backend, Backend::Warp)
                        && !busy
                        && !last_err_manual
                        && now.saturating_sub(s.kernel.slots.get(&STATE).last_auto_repair_ms) >= 300_000;
                    if should_auto_repair {
                        s.kernel.slots.get_mut(&STATE).last_auto_repair_ms = now;
                        set_notice(
                            s.kernel.slots.get_mut(&STATE),
                            NoticeKind::Working,
                            "Fixing the egress route",
                            "The WARP route is not healthy (for example a 502 / stuck tunnel). Wazi is trying a safe reconnect now — no admin prompt.",
                        );
                        spawn_job(s, Job::Repair);
                    } else {
                        let state = s.kernel.slots.get_mut(&STATE);
                        let already_showing = state.notice.as_ref().is_some_and(|n| {
                            n.title == "Egress route is not healthy"
                                || n.title == "Fixing the egress route"
                                || (n.kind == NoticeKind::Working && matches!(state.phase, Phase::Busy { .. }))
                        });
                        if !already_showing || was_alive != Some(false) {
                            set_notice(
                                state,
                                NoticeKind::Error,
                                "Egress route is not healthy",
                                "The selected route is not reachable (WARP tunnel/proxy may be stuck). Open details, or press Repair WARP. If Windows blocks automatic repair, restart Cloudflare WARP manually.",
                            );
                        } else if let Some(n) = state.notice.as_mut() {
                            n.detail = "The selected route is not reachable (WARP tunnel/proxy may be stuck). Open details, or press Repair WARP. If Windows blocks automatic repair, restart Cloudflare WARP manually.".to_owned();
                        }
                    }
                }
                changed = true;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let now = now_ms(s);
                let state = s.kernel.slots.get_mut(&STATE);
                state.watch_rx = None;
                state.last_watch_ms = now;
            }
        }
    }

    if drive_auto(s, None) {
        changed = true;
    }
    let mut notice_hide_at = None;
    {
        let now = now_ms(s);
        let state = s.kernel.slots.get_mut(&STATE);
        if let Some(at) = state.notice.as_ref().and_then(|n| n.hide_at_ms) {
            if now >= at {
                state.notice = None;
                changed = true;
            } else {
                notice_hide_at = Some(at);
            }
        }
    }
    let busy = matches!(s.kernel.slots.get(&STATE).phase, Phase::Busy { .. })
        || s.kernel.slots.get(&STATE).watch_rx.is_some();
    if busy {
        tx.wake_after(std::time::Duration::from_millis(250));
    } else if let Some(at) = auto_wake_ms(s) {
        let delay = (at - now_ms(s)).max(0) as u64;
        tx.wake_after(std::time::Duration::from_millis(delay));
    } else if let Some(at) = notice_hide_at {
        let delay = (at - now_ms(s)).max(0) as u64;
        tx.wake_after(std::time::Duration::from_millis(delay));
    } else if s.kernel.slots.get(&STATE).prefs.enabled {
        tx.wake_after(std::time::Duration::from_millis(WATCH_MS as u64));
    }
    changed
}

fn backend_label(b: Backend) -> &'static str {
    b.label()
}

fn fmt_recent_time(ms: i64) -> String {
    if ms <= 0 { return "--:--:--".to_owned(); }
    let secs = (ms / 1000).rem_euclid(86_400);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let sec = secs % 60;
    format!("{h:02}:{m:02}:{sec:02}")
}

fn card(s: &App, p: &Pal) -> El {
    let working = matches!(s.kernel.slots.get(&STATE).phase, Phase::Busy { .. });
    let state = s.kernel.slots.get(&STATE);
    let routing = state.prefs.enabled;
    let auto_rotate = state.prefs.auto;
    let healthy = state.proxy_alive != Some(false);
    let (dot, _) = status_title(state, p);
    let report = state.report.clone();
    let transport = {
        let raw = report.as_ref().map(|r| r.backend.as_str()).unwrap_or("");
        match raw.to_ascii_lowercase().as_str() {
            "warp" | "cloudflare warp" => "Cloudflare WARP".to_owned(),
            "masque" | "usque" | "warp built-in (masque)" => "WARP built-in (MASQUE)".to_owned(),
            "wireguard" | "warp built-in (wireguard)" => "WireGuard".to_owned(),
            "proxy" => "Proxy".to_owned(),
            "tor" => "Tor".to_owned(),
            "direct" => "Direct".to_owned(),
            _ if !raw.trim().is_empty() => raw.to_owned(),
            _ => state.prefs.backend.label().to_owned(),
        }
    };
    let ip = report.as_ref().and_then(|r| (!r.ip.trim().is_empty()).then(|| r.ip.clone()));
    let gateway_port = report.as_ref().map(|r| r.port).filter(|v| *v > 0).unwrap_or(state.prefs.port);
    let gateway = format!("http://127.0.0.1:{gateway_port}");

    let hero_status = if routing { "ROUTING ACTIVE" } else { "ROUTING OFF" };
    let hero_title = if working {
        state.lines.last().cloned().unwrap_or_else(|| "Working on a fresh route...".to_owned())
    } else if let Some(ip) = ip.clone() {
        ip
    } else if routing {
        "Waiting for a verified exit".to_owned()
    } else {
        "Direct route".to_owned()
    };
    let hero_detail = state.last_error.clone()
        .or_else(|| report.as_ref().and_then(|r| (!r.detail.trim().is_empty()).then(|| r.detail.clone())))
        .or_else(|| state.lines.last().cloned())
        .or_else(|| if routing { Some("Route free-usage requests through a local gateway you can verify.".to_owned()) } else { Some("Automatic routing is off.".to_owned()) });

    // Header (Electron: title + description) stays fixed above the scrolling body.
    let header = row()
        .w_full()
        .center_y()
        .justify_between()
        .gap(12.0)
        .px(22.0)
        .pt(20.0)
        .pb(10.0)
        .child(
            col().gap(4.0).grow(1.0).min_w(0.0)
                .child(text("Egress router").font(rune::TextStyle::new(22.0, 700.0).lh(28.0).tracking(-0.4)).color(p.text))
                .child(text("Automatic routing keeps free usage alive by promoting a verified exit without restarting your chat.").font(rune::TextStyle::new(13.0, 430.0).lh(19.0)).color(p.muted).wrap()),
        )
        .child(
            widgets::button("Close", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| close(s, tx))
                .build(&kit(p))
                .key("wazi-egress-close"),
        );

    let mut body = col().w_full().gap(14.0).px(22.0).pt(4.0).pb(8.0);

    // Hero (Electron: dot + ROUTING ACTIVE/OFF + transport pill + IP/title + detail + gateway)
    let mut hero = col()
        .w_full()
        .gap(8.0)
        .radius(10.0)
        .border(1.0, if !healthy && routing { p.danger.alpha(0.30) } else { p.accent.alpha(0.24) })
        .fill(p.layer1.alpha(0.45))
        .px(16.0)
        .py(14.0);
    let mut hero_top = row().w_full().center_y().gap(8.0)
        .child(el().size(7.0, 7.0).radius(999.0).fill(dot))
        .child(text(hero_status).font(rune::TextStyle::new(11.0, 650.0).lh(14.0).tracking(1.2)).color(p.muted));
    if routing {
        hero_top = hero_top.child(
            el().px(8.0).py(2.0).radius(999.0).fill(p.layer2.alpha(0.7))
                .child(text(transport.clone()).font(rune::TextStyle::new(11.0, 520.0).lh(14.0)).color(p.text)),
        );
    }
    if auto_rotate && routing {
        hero_top = hero_top.child(
            el().px(8.0).py(2.0).radius(999.0).fill(p.layer2.alpha(0.55))
                .child(text("Automatic").font(rune::TextStyle::new(11.0, 500.0).lh(14.0)).color(p.muted)),
        );
    }
    hero = hero.child(hero_top);
    hero = hero.child(text(hero_title).font(rune::TextStyle::new(18.0, 700.0).lh(24.0).tracking(-0.2)).color(p.text).wrap());
    if let Some(detail) = hero_detail.clone() {
        hero = hero.child(text(detail).font(rune::TextStyle::new(12.0, 420.0).lh(18.0)).color(p.muted).wrap());
    }
    if routing {
        hero = hero.child(text(format!("Local gateway: {gateway}")).font(rune::TextStyle::new(11.0, 420.0).lh(15.0)).color(p.faint));
    }
    body = body.child(hero);

    // Toggles (Electron: Egress routing / Auto-rotate on usage limit)
    let mut toggles = col().w_full().gap(12.0).radius(10.0).border(1.0, p.border.alpha(0.8)).px(14.0).py(12.0);
    let mut routing_row = row().w_full().center_y().justify_between().gap(12.0);
    routing_row = routing_row.child(
        col().gap(2.0).grow(1.0).min_w(0.0)
            .child(text("Egress routing").font(rune::TextStyle::new(13.0, 560.0).lh(18.0)).color(p.text))
            .child(text("Route the engine through one verified local gateway").font(rune::TextStyle::new(12.0, 420.0).lh(17.0)).color(p.faint).wrap()),
    );
    routing_row = routing_row.child(
        widgets::button(if routing { "On" } else { "Off" }, if routing { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
            .disabled(working)
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                let enabled = { s.kernel.slots.get(&STATE).prefs.enabled };
                if enabled {
                    let prefs = s.kernel.slots.get(&STATE).prefs.clone();
                    let tunnel = if prefs.wg_tunnel.trim().is_empty() { None } else { Some(prefs.wg_tunnel.clone()) };
                    spawn_job(s, Job::Deactivate { restore_trusted: prefs.trusted_restore, wireguard: tunnel });
                } else {
                    let st = s.kernel.slots.get_mut(&STATE);
                    st.confirm = None;
                    spawn_job(s, Job::Enable);
                }
            })
            .build(&kit(p))
            .key("wazi-egress-toggle-routing"),
    );
    toggles = toggles.child(routing_row);
    let mut auto_row = row().w_full().center_y().justify_between().gap(12.0);
    auto_row = auto_row.child(
        col().gap(2.0).grow(1.0).min_w(0.0)
            .child(text("Auto-rotate on usage limit").font(rune::TextStyle::new(13.0, 560.0).lh(18.0)).color(p.text))
            .child(text("Detect a free-limit hit and switch to a working exit automatically").font(rune::TextStyle::new(12.0, 420.0).lh(17.0)).color(p.faint).wrap()),
    );
    auto_row = auto_row.child(
        widgets::button(if auto_rotate { "On" } else { "Off" }, if auto_rotate { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
            .disabled(working)
            .on_press(|s: &mut App, _tx: &mut Tx| {
                let st = s.kernel.slots.get_mut(&STATE);
                st.prefs.auto = !st.prefs.auto;
                save_prefs(&st.prefs);
            })
            .build(&kit(p))
            .key("wazi-egress-toggle-auto"),
    );
    toggles = toggles.child(auto_row);
    body = body.child(toggles);

    // Routing ladder (Electron: Exit ladder)
    let mut ladder = col().w_full().gap(8.0);
    ladder = ladder.child(text("EXIT LADDER").font(rune::TextStyle::new(10.0, 700.0).lh(14.0).tracking(1.2)).color(p.faint));
    let active_transport = report.as_ref().map(|r| r.backend.as_str()).unwrap_or("");
    let route_rows: [(&str, &str); 4] = [
        ("Cloudflare WARP", "Installed · fastest verified route"),
        ("WARP built-in (MASQUE)", "Bundled · fresh Cloudflare identities"),
        ("WARP built-in (WireGuard)", "Bundled · fresh WireGuard identities"),
        ("Direct", "Checked first before rotating"),
    ];
    for (name, note) in route_rows {
        let active = routing && (
            (name == "Cloudflare WARP" && (active_transport.eq_ignore_ascii_case("warp") || (state.prefs.backend == Backend::Warp && state.proxy_alive == Some(true))))
            || (name == "Direct" && (active_transport.eq_ignore_ascii_case("direct")))
            || (name == "WARP built-in (WireGuard)" && active_transport.to_ascii_lowercase().contains("wireguard"))
            || (name == "WARP built-in (MASQUE)" && (active_transport.to_ascii_lowercase().contains("masque") || active_transport.to_ascii_lowercase().contains("usque")))
        );
        let is_direct_active = !routing && name == "Direct";
        let shown_active = active || is_direct_active;
        let mut row_el = row().w_full().center_y().gap(9.0).px(10.0).py(7.0).radius(8.0)
            .border(1.0, if shown_active { p.success.alpha(0.28) } else { rune::Color::srgba(0x00000000) })
            .fill(if shown_active { p.success.alpha(if p.dark { 0.10 } else { 0.08 }) } else { rune::Color::srgba(0x00000000) });
        row_el = row_el.child(el().size(6.0, 6.0).radius(999.0).fill(if shown_active { p.success } else { p.border.alpha(0.9) }));
        row_el = row_el.child(text(name).font(rune::TextStyle::new(13.0, 560.0).lh(18.0)).color(p.text));
        let right = if shown_active { "active" } else if name == "Direct" { "fallback" } else { "ready" };
        row_el = row_el.child(el().grow(1.0).min_w(0.0));
        row_el = row_el.child(text(note).font(rune::TextStyle::new(12.0, 420.0).lh(16.0)).color(p.faint));
        row_el = row_el.child(text(right).font(rune::TextStyle::new(11.0, 520.0).lh(14.0)).color(if shown_active { p.success } else { p.faint }));
        ladder = ladder.child(row_el);
    }
    body = body.child(ladder);

    // Backend selector (Rust-specific, kept functional; styled compactly)
    let mut backends = col().w_full().gap(8.0);
    backends = backends.child(text("ROUTE BACKEND").font(rune::TextStyle::new(10.0, 700.0).lh(14.0).tracking(1.2)).color(p.faint));
    let mut backend_row = row().gap(8.0).w_full();
    for b in Backend::ALL {
        let active = state.prefs.backend == b;
        let label = backend_label(b).to_owned();
        let mut chip = row()
            .key(format!("wazi-egress-backend-{}", b.key()))
            .role("button")
            .label(&label)
            .px(12.0)
            .h(34.0)
            .radius(999.0)
            .center()
            .border(1.0, if active { p.accent.alpha(0.5) } else { p.border.alpha(0.8) })
            .fill(if active { p.accent.alpha(if p.dark { 0.16 } else { 0.10 }) } else { p.layer1.alpha(0.35) })
            .hover(if active { p.accent.alpha(0.18) } else { p.hover })
            .child(text(label).font(rune::TextStyle::new(12.0, 560.0).lh(16.0)).color(if active { p.text } else { p.muted }));
        let backend = b;
        chip = chip.on_press(move |s: &mut App, tx: &mut Tx| {
            let st = s.kernel.slots.get_mut(&STATE);
            st.prefs.backend = backend;
            st.confirm = None;
            save_prefs(&st.prefs);
            tx.instant();
        });
        backend_row = backend_row.child(chip);
    }
    backends = backends.child(backend_row);
    match state.prefs.backend {
        Backend::Proxy => {
            backends = backends.child(text(if state.prefs.proxy.trim().is_empty() { "No proxy configured yet.".to_owned() } else { "Proxy configured (hidden for safety).".to_owned() }).font(rune::TextStyle::new(12.0, 420.0).lh(16.0)).color(p.faint));
        }
        Backend::Tor => {
            backends = backends.child(text(format!("Tor SOCKS port: {}", state.prefs.tor_port)).font(rune::TextStyle::new(12.0, 420.0).lh(16.0)).color(p.faint));
        }
        Backend::WireGuard => {
            let label = if state.prefs.wg_config.trim().is_empty() { "No WireGuard config selected.".to_owned() } else { "WireGuard config selected.".to_owned() };
            backends = backends.child(text(label).font(rune::TextStyle::new(12.0, 420.0).lh(16.0)).color(p.faint));
        }
        Backend::Warp => {}
    }
    body = body.child(backends);

    // Recent steps (Electron: "Recent steps")
    if !state.recent.is_empty() {
        let mut recent = col().w_full().gap(8.0);
        recent = recent.child(text("RECENT STEPS").font(rune::TextStyle::new(10.0, 700.0).lh(14.0).tracking(1.2)).color(p.faint));
        let mut log = col().w_full().radius(8.0).border(1.0, p.border.alpha(0.7)).fill(p.layer1.alpha(0.5)).px(10.0).py(8.0).gap(4.0);
        for item in state.recent.iter().rev().take(6).rev() {
            let line = row().w_full().gap(8.0)
                .child(text(fmt_recent_time(item.at_ms)).font(rune::TextStyle::new(11.0, 500.0).lh(16.0)).color(p.muted))
                .child(text(item.text.clone()).font(rune::TextStyle::new(11.0, 420.0).lh(16.0)).color(p.faint).wrap().grow(1.0).min_w(0.0));
            log = log.child(line);
        }
        recent = recent.child(log);
        body = body.child(recent);
    }

    // Confirm / explain (Electron copy)
    if let Some(action) = state.confirm {
        let (eyebrow, title, simple, detail, action_label) = match action {
            ConfirmAction::Rotate => (
                "What this does (simple)",
                "Get a new exit?",
                "We'll switch your connection to a fresh route so free usage can keep going. Your work stays here.",
                "Wazi will test a few route options and only switch when one is confirmed to work. This usually takes a few seconds.",
                "Switch exit",
            ),
            ConfirmAction::ResetUsage => (
                "What this does (simple)",
                "Reset usage and verify a new address?",
                "This is the strong fix for a stuck free-usage limit. Wazi restarts the connection path, finds a new verified address, and brings you back to the same chat.",
                "Wazi will close the running Wazi engine, recheck your connection, and try to start a fresh verified exit. Then it will reopen and come back by itself. If it can't run automatically, close Wazi completely and open it again.",
                "Reset and reopen",
            ),
        };
        let mut explain = col().key("wazi-egress-confirm").mt(4.0).gap(8.0).w_full().radius(10.0).border(1.0, p.accent.alpha(0.24)).fill(p.layer1.alpha(0.35)).px(14.0).py(14.0);
        explain = explain.child(text(eyebrow).font(rune::TextStyle::new(10.0, 700.0).lh(14.0).tracking(1.2)).color(p.accent));
        explain = explain.child(text(title).font(rune::TextStyle::new(18.0, 700.0).lh(24.0).tracking(-0.3)).color(p.text));
        explain = explain.child(text(simple).font(rune::TextStyle::new(13.0, 430.0).lh(19.0)).color(p.text).wrap());
        explain = explain.child(text(detail).font(rune::TextStyle::new(12.0, 420.0).lh(18.0)).color(p.muted).wrap());
        let mut btns = row().gap(8.0).mt(4.0).justify_end().w_full();
        btns = btns.child(
            widgets::button("Not now", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| { s.kernel.slots.get_mut(&STATE).confirm = None; tx.instant(); })
                .build(&kit(p))
                .key("wazi-egress-confirm-cancel"),
        );
        match action {
            ConfirmAction::ResetUsage => {
                btns = btns.child(
                    widgets::button(action_label, ButtonVariant::Contrast)
                        .disabled(working)
                        .on_press(|s: &mut App, tx: &mut Tx| { crate::usage_reset::start(s, tx); })
                        .build(&kit(p))
                        .key("wazi-egress-confirm-reset"),
                );
            }
            ConfirmAction::Rotate => {
                let can_rotate = state.prefs.rotatable() && !working && state.prefs.enabled;
                btns = btns.child(
                    widgets::button(action_label, ButtonVariant::Contrast)
                        .disabled(!can_rotate)
                        .on_press(|s: &mut App, _tx: &mut Tx| {
                            s.kernel.slots.get_mut(&STATE).confirm = None;
                            spawn_job(s, Job::Rotate { auto: false });
                        })
                        .build(&kit(p))
                        .key("wazi-egress-confirm-rotate"),
                );
            }
        }
        body = body.child(explain.child(btns));
    }

    // Error/info message (Electron-style)
    if let Some(err) = state.last_error.clone().filter(|e| !e.trim().is_empty()) {
        let mut msg = col().w_full().gap(4.0).radius(10.0).border(1.0, p.danger.alpha(0.28)).fill(p.danger.alpha(if p.dark { 0.10 } else { 0.08 })).px(12.0).py(10.0);
        msg = msg.child(text("Something went wrong").font(rune::TextStyle::new(12.0, 650.0).lh(16.0)).color(p.text));
        msg = msg.child(text(err).font(rune::TextStyle::new(12.0, 420.0).lh(18.0)).color(p.muted).wrap());
        body = body.child(msg);
    }

    // Footer (Electron: rotations count left, Reset usage (big fix) + Rotate exit now / Get a new exit right)
    let mut footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .px(22.0)
        .pt(12.0)
        .pb(18.0)
        .border_sides([0.5, 0.0, 0.0, 0.0], p.border_muted);
    footer = footer.child(text("Automatic routing keeps the same chat alive.").font(rune::TextStyle::new(11.0, 420.0).lh(15.0)).color(p.faint));
    footer = footer.child(el().grow(1.0).min_w(0.0));
    footer = footer.child(
        widgets::button("Reset usage (big fix)", if state.confirm == Some(ConfirmAction::ResetUsage) { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
            .disabled(working)
            .on_press(|s: &mut App, tx: &mut Tx| {
                let st = s.kernel.slots.get_mut(&STATE);
                st.confirm = if st.confirm == Some(ConfirmAction::ResetUsage) { None } else { Some(ConfirmAction::ResetUsage) };
                tx.instant();
            })
            .build(&kit(p))
            .key("wazi-egress-reset-usage"),
    );
    let rotate_label = if state.confirm == Some(ConfirmAction::Rotate) { "Get a new exit" } else { "Rotate exit now" };
    footer = footer.child(
        widgets::button(rotate_label, if state.confirm == Some(ConfirmAction::Rotate) { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
            .disabled(working || !state.prefs.enabled)
            .on_press(|s: &mut App, tx: &mut Tx| {
                let st = s.kernel.slots.get_mut(&STATE);
                st.confirm = if st.confirm == Some(ConfirmAction::Rotate) { None } else { Some(ConfirmAction::Rotate) };
                tx.instant();
            })
            .build(&kit(p))
            .key("wazi-egress-rotate-now"),
    );
    let body_scroll = opencode_ui::scroller::scroller("wazi-egress-body").build::<App>(
        p,
        col().w_full().grow(1.0).shrink().min_h(0.0),
        body,
    );

    widgets::dialog_card(p, widgets::DialogKind::Form)
        .key("wazi-egress-card")
        .label_static("Egress router")
        .w_full()
        .gap(0.0)
        .child(header)
        .child(body_scroll)
        .child(footer)
}

fn notice_overlay(s: &App, p: &Pal) -> Option<El> {
    let state = s.kernel.slots.get(&STATE);
    let notice = state.notice.as_ref()?;
    let (dot, accent) = match notice.kind {
        NoticeKind::Working => (p.warning, p.warning),
        NoticeKind::Success => (p.success, p.success),
        NoticeKind::Error => (p.danger, p.danger),
    };

    let detail_lower = notice.detail.to_ascii_lowercase();
    let warp_issue = notice.kind == NoticeKind::Error
        && (detail_lower.contains("warp")
            || detail_lower.contains("tunnel")
            || detail_lower.contains("proxy")
            || detail_lower.contains("127.0.0.1")
            || detail_lower.contains("cloudflare"));
    let rotate_issue = notice.kind == NoticeKind::Error
        && (detail_lower.contains("fresh ip")
            || detail_lower.contains("new address")
            || detail_lower.contains("rotation")
            || detail_lower.contains("exit")
            || detail_lower.contains("usage")
            || notice.title.to_ascii_lowercase().contains("fresh ip"));

    // Latest status line (most informative) - prefer progress tail.
    let mut detail = notice
        .progress
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| notice.detail.trim().to_owned());
    if detail.chars().count() > 180 {
        detail = format!("{}...", detail.chars().take(177).collect::<String>());
    }

    // Parse "Pass X/Y" if present for the progress bar.
    let (pass, pass_total) = notice
        .progress
        .iter()
        .rev()
        .find_map(|l| {
            let l = l.trim();
            // matches "Pass 1/3 - ..."
            let rest = l.strip_prefix("Pass ")?;
            let (a, b) = rest.split_once('/')?;
            let a = a.trim().parse::<u32>().ok()?;
            let bpart: String = b.chars().take_while(|c| c.is_ascii_digit()).collect();
            let b = bpart.parse::<u32>().ok()?;
            Some((a, b))
        })
        .unwrap_or((0, 0));

    let report = state.report.clone();
    let transport = report
        .as_ref()
        .map(|r| r.backend.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Cloudflare WARP".to_owned());
    let ip = report
        .as_ref()
        .and_then(|r| (!r.ip.trim().is_empty()).then(|| r.ip.clone()));

    let eyebrow = match notice.kind {
        NoticeKind::Working => "EGRESS \u{00B7} AUTO ROUTING",
        NoticeKind::Success => "EGRESS \u{00B7} READY",
        NoticeKind::Error => "EGRESS \u{00B7} NEEDS ATTENTION",
    };

    let title = notice.title.clone();

    // Route visual (Electron-like): start node -- track -- exit node
    let track_fill = if notice.kind == NoticeKind::Success { p.success } else { accent };
    let track_bg = p.border.alpha(if p.dark { 0.55 } else { 0.75 });
    // progress fill width (approx track width inside 380px card)
    let pct = if pass_total > 0 {
        ((pass as f32 / pass_total as f32) * 100.0).clamp(12.0, 100.0)
    } else if notice.kind == NoticeKind::Success {
        100.0
    } else if notice.kind == NoticeKind::Working {
        38.0
    } else {
        100.0
    };
    let fill_w = (320.0_f32 * (pct / 100.0)).max(8.0);

    let route_visual = col()
        .w_full()
        .gap(0.0)
        .pt(6.0)
        .pb(4.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(0.0)
                .child(
                    el().size(10.0, 10.0).radius(999.0)
                        .fill(p.layer2)
                        .border(1.5, p.muted.alpha(0.9))
                )
                .child(
                    el()
                        .grow(1.0)
                        .h(2.0)
                        .radius(999.0)
                        .fill(track_bg)
                        .child(
                            el()
                                .h(2.0)
                                .w(fill_w)
                                .radius(999.0)
                                .fill(track_fill.alpha(0.95)),
                        )
                )
                .child(
                    el().size(14.0, 14.0).radius(999.0)
                        .fill(p.layer2)
                        .border(1.5, if notice.kind == NoticeKind::Error { p.danger } else { p.success })
                        .center()
                        .child(el().size(4.0, 4.0).radius(999.0).fill(if notice.kind == NoticeKind::Error { p.danger } else { p.success }))
                ),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .child(text("local").font(rune::TextStyle::new(9.0, 500.0).lh(12.0)).color(p.faint))
                .child(el().grow(1.0).min_w(0.0))
                .child(text(if notice.kind == NoticeKind::Success { "verified exit" } else { "exit" }).font(rune::TextStyle::new(9.0, 500.0).lh(12.0)).color(p.faint)),
        );

    let mut card = col()
        .w(380.0)
        .max_w(380.0)
        .radius(16.0)
        .border(1.0, accent.alpha(if p.dark { 0.28 } else { 0.18 }))
        .fill(p.layer1)
        .elevate(p.overlay)
        .px(18.0)
        .pt(14.0)
        .pb(16.0)
        .gap(10.0);

    // halo-ish top accent line
    card = card.child(
        el()
            .w_full()
            .h(2.0)
            .radius(999.0)
            .fill(accent.alpha(if notice.kind == NoticeKind::Working { 0.55 } else { 0.35 })),
    );

    card = card.child(route_visual);

    // Eyebrow
    let mut eyebrow_row = row().w_full().gap(8.0).center_y();
    eyebrow_row = eyebrow_row
        .child(el().size(6.0, 6.0).radius(999.0).fill(dot))
        .child(
            text(eyebrow)
                .font(rune::TextStyle::new(10.0, 700.0).lh(13.0).tracking(1.1))
                .color(p.muted),
        )
        .child(el().grow(1.0).min_w(0.0))
        .child(
            el()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(p.layer2.alpha(0.75))
                .border(1.0, p.border.alpha(0.55))
                .child(text(transport.clone()).font(rune::TextStyle::new(10.0, 560.0).lh(13.0)).color(p.muted)),
        );
    card = card.child(eyebrow_row);

    // Title
    card = card.child(
        text(title)
            .font(rune::TextStyle::new(16.0, 700.0).lh(22.0).tracking(-0.2))
            .color(p.text)
            .wrap(),
    );

    // Detail (pass line)
    card = card.child(
        text(detail.clone())
            .font(rune::TextStyle::new(12.0, 430.0).lh(18.0))
            .color(p.muted)
            .wrap(),
    );

    // IP
    if let Some(ip) = ip.clone() {
        card = card.child(
            text(ip)
                .font(rune::TextStyle::new(11.0, 560.0).lh(15.0))
                .color(p.success),
        );
    }

    // Progress bar
    if notice.kind == NoticeKind::Working || (pass_total > 0 && notice.kind != NoticeKind::Success) {
        let bar_pct = if pass_total > 0 { pct } else { 35.0 };
        card = card.child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    el()
                        .w_full()
                        .h(3.0)
                        .radius(999.0)
                        .fill(p.border.alpha(if p.dark { 0.45 } else { 0.8 }))
                        .child(
                            el()
                                .h(3.0)
                                .w((320.0_f32 * (bar_pct / 100.0)).max(8.0))
                                .radius(999.0)
                                .fill(accent.alpha(0.95)),
                        ),
                )
                .child(
                    text(if pass_total > 0 { format!("Pass {pass}/{pass_total}") } else { "Working...".to_owned() })
                        .font(rune::TextStyle::new(10.0, 500.0).lh(13.0))
                        .color(p.faint),
                ),
        );
    }

    // Actions (compact, but keep recovery controls)
    let mut actions = row().w_full().gap(8.0).center_y();
    if notice.kind == NoticeKind::Error && warp_issue {
        actions = actions.child(
            widgets::button("Repair WARP", ButtonVariant::Contrast)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Repair);
                })
                .build(&kit(p))
                .key("wazi-egress-notice-repair"),
        );
    }
    if notice.kind == NoticeKind::Error && rotate_issue {
        actions = actions.child(
            widgets::button("Get new IP", if warp_issue { ButtonVariant::Ghost } else { ButtonVariant::Contrast })
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Rotate { auto: false });
                })
                .build(&kit(p))
                .key("wazi-egress-notice-retry"),
        );
    }
    actions = actions.child(
        widgets::button("Open details", if notice.kind == NoticeKind::Error { ButtonVariant::Ghost } else { ButtonVariant::Neutral })
            .on_press(|s: &mut App, tx: &mut Tx| {
                open(s, tx);
            })
            .build(&kit(p))
            .key("wazi-egress-notice-open"),
    );
    if notice.kind != NoticeKind::Working {
        actions = actions.child(
            widgets::button("Dismiss", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.kernel.slots.get_mut(&STATE).notice = None;
                    tx.animated();
                })
                .build(&kit(p))
                .key("wazi-egress-notice-dismiss"),
        );
    }
    card = card.child(actions);

    let footer = match notice.kind {
        NoticeKind::Working => "Live progress. This stays up until the route is ready or changes.",
        NoticeKind::Success => "All set. This will hide on its own.",
        NoticeKind::Error => "This stays visible until a new egress update replaces it.",
    };
    card = card.child(
        text(footer)
            .font(rune::TextStyle::new(10.0, 420.0).lh(14.0))
            .color(p.faint)
            .wrap(),
    );

    Some(
        row()
            .key("wazi-egress-live-notice")
            .absolute(0.0, 14.0)
            .w_full()
            .justify_end()
            .px(16.0)
            .child(card),
    )
}

pub(crate) fn button(s: &App, p: &Pal) -> El {
    let state = s.kernel.slots.get(&STATE);
    let (label, help) = pill_copy(state);
    let (dot, _) = status_title(state, p);
    row()
        .key("wazi-egress-pill")
        .role("button")
        .label_static("Egress router")
        .help(help)
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .radius(999.0)
        .center_y()
        .border(1.0, p.border.alpha(0.8))
        .fill(p.layer1.alpha(0.35))
        .hover(p.hover)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| open(s, tx))
        .child(el().size(7.0, 7.0).radius(999.0).fill(dot))
        .child(text(label).font(rune::TextStyle::new(12.0, 560.0).lh(16.0)).color(p.muted))
}

pub(crate) fn titlebar_button(s: &App, p: &Pal, compact: bool) -> El {
    let state = s.kernel.slots.get(&STATE);
    let (label, help) = pill_copy(state);
    let (dot, _) = status_title(state, p);
    let mut b = row()
        .key("wazi-egress-titlebar")
        .role("button")
        .label_static("Egress router")
        .help(help)
        .h(28.0)
        .px(if compact { 8.0 } else { 10.0 })
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .hover(p.hover)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| open(s, tx))
        .child(el().size(7.0, 7.0).radius(999.0).fill(dot));
    if !compact {
        b = b.child(text(label).font(rune::TextStyle::new(12.0, 520.0).lh(16.0)).color(p.muted));
    }
    b
}

pub(crate) fn stamp(s: &App) -> u64 {
    let st = s.kernel.slots.get(&STATE);
    let mut n: u64 = 0;
    if st.open { n |= 1; }
    if st.loaded { n |= 2; }
    if st.prefs.enabled { n |= 4; }
    if st.prefs.auto { n |= 8; }
    if matches!(st.phase, Phase::Busy { .. }) { n |= 16; }
    if st.proxy_alive == Some(true) { n |= 32; }
    if st.proxy_alive == Some(false) { n |= 64; }
    if st.confirm.is_some() { n |= 128; }
    n ^ (st.lines.len() as u64).wrapping_mul(131)
}

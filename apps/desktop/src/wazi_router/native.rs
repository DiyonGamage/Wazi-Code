use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::{
    dialog::DialogSize,
    palette::{Pal, kit},
    widgets::{self, DialogKind, Fit},
};
use rune::{El, Key, TextEdit, Tx, row, spacer, text};
use rune_kit::{ButtonVariant, TextArea, TextInput};

use super::{Backend, Job, Msg, Prefs, Report, load_prefs, save_prefs, worker::run_job};
use crate::{App, pickers::PickerHost as _, rotation_guard, wazi_version};

const ID: &str = "dialog.wazi.egress";
const TITLE: rune::TextStyle = rune::TextStyle::new(20.0, 560.0).lh(28.0).tracking(-0.4);
/// How often the Egress watchdog checks that the enabled route is still reachable.
const WATCH_MS: i64 = 8_000;
/// First wait between automatic rotation attempts after a failure; doubles up to the cap so a
/// Cloudflare registration rate-limit is not hammered while the free-tier limit stays active.
const AUTO_RETRY_MS: i64 = 60_000;
const AUTO_RETRY_MAX_MS: i64 = 600_000;
/// Minimum gap before a brand-new limit hit triggers another rotation.
const AUTO_MIN_GAP_MS: i64 = 10_000;
/// A rotated route that stays free of limit hits for this long counts as stable and resets the
/// misfire backoff, so a route that cannot escape the limit slows down instead of looping.
const AUTO_STABLE_MS: i64 = 180_000;

enum Phase {
    Idle,
    Busy {
        rx: Receiver<Msg>,
        clears_limit: bool,
        /// The in-flight rotation was started automatically because a free-tier hold was active.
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
    report: Option<Report>,
    /// When the last rotation finished (or started), for the automatic retry interval.
    last_auto_ms: i64,
    /// The free-limit hold the last rotation was for, so a new limit hit is recognised.
    last_hold: Option<Option<i64>>,
    /// The latest hold already counted as a relapse, so one hold is only counted once.
    counted_hold: Option<Option<i64>>,
    /// Whether the last rotation succeeded.
    last_ok: bool,
    /// Consecutive misfires (failed rotations and limit hits that returned right after a
    /// successful rotation), for the automatic retry backoff.
    auto_failures: u32,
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
    /// Shared IP-rotation cooldown (Cloudflare refused a new registration), refreshed by `poll`.
    /// Only Cloudflare WARP uses this cooldown; Tor and Proxy Pool rotations are not gated by it.
    cooldown: Option<rotation_guard::Cooldown>,
    last_cooldown_check_ms: i64,
}

fn refresh_cooldown_state(state: &mut RouterState, wall: i64, force: bool) -> bool {
    if state.prefs.backend != Backend::Warp {
        let changed = state.cooldown.is_some();
        state.cooldown = None;
        state.last_cooldown_check_ms = wall;
        return changed;
    }
    let expired = state.cooldown.as_ref().is_some_and(|cd| wall >= cd.until);
    if !force
        && !expired
        && state.last_cooldown_check_ms > 0
        && wall.abs_diff(state.last_cooldown_check_ms) < 1_000
    {
        return false;
    }
    state.last_cooldown_check_ms = wall;
    let next = rotation_guard::active(wall);
    let changed = next != state.cooldown;
    state.cooldown = next;
    changed
}

fn auto_retry_ms(failures: u32) -> i64 {
    let shift = failures.saturating_sub(1).min(4);
    (AUTO_RETRY_MS << shift).min(AUTO_RETRY_MAX_MS)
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
                    if !s.kernel.slots.get(&STATE).open {
                        return Vec::new();
                    }
                    let p = &crate::palette::pal(s.dark(cx));
                    let panel = card(s, p).modal_tx(true, |s: &mut App, tx: &mut Tx| {
                        close(s, tx)
                    });
                    widgets::sized_modal(
                        "wazi-egress",
                        p,
                        DialogSize::Normal,
                        Fit::Content,
                        widgets::dialog_window(cx, s.effective_zoom()),
                        panel,
                    )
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

fn open(s: &mut App, tx: &mut Tx) {
    s.close_picker(false);
    s.composer.focused = false;
    s.kernel.slots.get_mut(&STATE).open = true;
    AppOverlays::on_overlay_opened(s, ID, None);
    spawn_job(s, Job::Status);
    tx.instant();
}

fn close(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.get_mut(&STATE).open = false;
    AppOverlays::on_overlay_closed(s, ID);
    if crate::auto_focus_composer(tx) && s.has_composer() && !s.settings_open() {
        s.composer.focused = true;
    }
    tx.animated();
}

pub fn button(s: &App, p: &Pal) -> El {
    let state = s.kernel.slots.get(&STATE);
    let busy = matches!(state.phase, Phase::Busy { .. });
    let checking = state.prefs.enabled && state.proxy_alive == Some(false);
    let label = if busy {
        "Egress router · working…".to_owned()
    } else if checking {
        "Egress router · Check".to_owned()
    } else if state.prefs.enabled {
        format!("Egress router · On ({})", state.prefs.backend.label())
    } else {
        "Egress router · Off".to_owned()
    };
    let color = if checking { p.warning } else { p.muted };
    row()
        .key("wazi-egress-button")
        .role("button")
        .label("Egress router")
        .center_y()
        .w_full()
        .px(10.0)
        .h(34.0)
        .radius(8.0)
        .hover(p.hover)
        .child(text(label).font(widgets::BODY_MED).color(color).truncate())
        .child(spacer())
        .child(text("›").font(widgets::BODY).color(p.faint))
        .on_press(|s: &mut App, tx: &mut Tx| open(s, tx))
}

/// Compact Egress router entry for the titlebar (top tabs and narrow rows, where the sidebar
/// footer button is hidden). `true` for the narrow form, which drops the status word.
pub fn titlebar_button(s: &App, p: &Pal, compact: bool) -> El {
    let state = s.kernel.slots.get(&STATE);
    let busy = matches!(state.phase, Phase::Busy { .. });
    let checking = state.prefs.enabled && state.proxy_alive == Some(false);
    let (dot, label) = if busy {
        (p.warning, "Egress · working…")
    } else if checking {
        (p.warning, "Egress · Check")
    } else if state.prefs.enabled {
        (p.success, "Egress · On")
    } else {
        (p.faint, "Egress · Off")
    };
    let label = if compact {
        if busy { "Egress…" } else { "Egress" }
    } else {
        label
    };
    row()
        .key(if compact { "wazi-egress-titlebar-compact" } else { "wazi-egress-titlebar" })
        .role("button")
        .label("Egress router")
        .center_y()
        .gap(6.0)
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .hover(p.hover)
        .press_color(p.icon)
        .hover_motion(crate::shell::view::INSTANT, crate::shell::view::INSTANT)
        .help("Egress router")
        .on_press(|s: &mut App, tx: &mut Tx| open(s, tx))
        .child(rune::el().key("dot").size(7.0, 7.0).radius(3.5).fill(dot).a11y_hidden())
        .child(text(label).font(widgets::BODY_MED).color(p.muted).truncate())
}

/// Router slot version folded into the cached `"titlebar"` region inputs so the compact
/// button re-renders when routing state changes.
pub(crate) fn stamp(s: &App) -> u64 {
    s.kernel.slots.version(&STATE)
}

fn busy(s: &App) -> bool {
    matches!(s.kernel.slots.get(&STATE).phase, Phase::Busy { .. })
}

fn push_line(state: &mut RouterState, line: String) {
    state.lines.push(line);
    if state.lines.len() > 6 {
        let drop = state.lines.len() - 6;
        state.lines.drain(..drop);
    }
}

fn spawn_job(s: &mut App, job: Job) -> bool {
    if busy(s) {
        return false;
    }
    if matches!(job, Job::Rotate { .. }) {
        // Only Cloudflare WARP registrations share the 45-minute cooldown. Tor circuits and
        // Proxy Pool candidates are rotated on their own schedules.
        let backend = s.kernel.slots.get(&STATE).prefs.backend;
        if backend == Backend::Warp {
            let wall = rotation_guard::now_ms();
            if let Some(cd) = rotation_guard::active(wall) {
                let message = rotation_guard::wait_message(&cd, wall);
                {
                    let state = s.kernel.slots.get_mut(&STATE);
                    state.cooldown = Some(cd);
                    state.last_cooldown_check_ms = wall;
                    push_line(state, message.clone());
                }
                if matches!(job, Job::Rotate { auto: false }) {
                    crate::status_toast::say(s, "Egress router", &message);
                }
                return false;
            }
        }
    }
    let clears_limit = matches!(job, Job::Rotate { .. });
    let auto_rotate = matches!(job, Job::Rotate { auto: true });
    let deactivate = matches!(job, Job::Deactivate { .. });
    let prefs = s.kernel.slots.get(&STATE).prefs.clone();
    let (tx, rx) = mpsc::channel::<Msg>();
    let waker = (*s.waker).clone();
    let spawn = std::thread::Builder::new().name("wazi-egress".into()).spawn(move || {
        let step_tx = tx.clone();
        let step_waker = waker.clone();
        let step = move |msg: Msg| {
            let _ = step_tx.send(msg);
            if let Some(w) = &step_waker {
                w();
            }
        };
        let outcome = run_job(job, prefs, &step);
        step(Msg::Done(Box::new(outcome)));
    });
    match spawn {
        Ok(_) => {
            let at = now_ms(s);
            let hold = crate::free_limit::hold_reset(s);
            let state = s.kernel.slots.get_mut(&STATE);
            state.phase = Phase::Busy { rx, clears_limit, auto_rotate, deactivate };
            state.watch_rx = None;
            state.lines.clear();
            if clears_limit {
                state.last_auto_ms = at;
                state.last_hold = hold;
            }
            true
        }
        Err(err) => {
            let state = s.kernel.slots.get_mut(&STATE);
            push_line(state, format!("Could not start the worker: {err}"));
            false
        }
    }
}

/// After a successful rotation the old egress address is no longer rate-limited, so drop the
/// free-tier hold (memory and persisted state) before restarting the engine.
fn clear_free_limit(s: &mut App) {
    crate::free_limit::clear(s);
}

fn restart_engine(_s: &mut App) -> bool {
    crate::servers::sidecar::restart_service()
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
        state.cooldown = None;
        state.last_cooldown_check_ms = 0;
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
                let (was_rotate, auto_rotate, deactivate, save) = {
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
                    // Only clear deactivation state once the deactivate job actually succeeded;
                    // if the user cancelled elevation or removal failed, keep the tunnel and
                    // restore metadata so they can retry.
                    if deactivate && outcome.ok {
                        state.prefs.enabled = false;
                        state.prefs.trusted_restore = 0;
                        state.prefs.wg_started = false;
                        state.prefs.wg_tunnel.clear();
                        state.proxy_alive = None;
                    }
                    // WARP trusted-network toggles Wazi switched off so WARP stays connected on
                    // this network: remember them so Routing off restores them later.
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
                    // Workers persist a promoted Proxy Pool candidate (and a template session
                    // token) directly to disk. Mirror it back into the dialog state so later
                    // saves do not overwrite it with a stale value, and resolve/persist the
                    // initial candidate when none is stored yet.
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
                    // Refresh route health on every finished job; enabling routing already
                    // verified the route is live. WARP reports health from its tunnel check
                    // (proxy mode + connected + listening + real WARP trace), not from the
                    // service's Connected status alone; the other backends use `connected`.
                    state.proxy_alive = if !state.prefs.enabled {
                        None
                    } else if outcome.ok && outcome.enable_routing {
                        Some(true)
                    } else if let Some(report) = &outcome.report {
                        Some(if report.backend == "warp" {
                            report.tunnel_ok
                        } else {
                            report.connected
                        })
                    } else {
                        state.proxy_alive
                    };
                    state.last_watch_ms = *s.now_ms;
                    state.last_cooldown_check_ms = 0;
                    if let Some(report) = &outcome.report {
                        state.report = Some(report.clone());
                    }
                    if was_rotate {
                        state.last_auto_ms = *s.now_ms;
                        state.last_ok = outcome.ok;
                        if outcome.ok {
                            // The hold is cleared below; reset the relapse anchors so the next
                            // limit hit on the new address is counted even when the provider
                            // reports the same reset window.
                            state.last_hold = None;
                            state.counted_hold = None;
                        } else {
                            state.auto_failures = state.auto_failures.saturating_add(1);
                        }
                    }
                    push_line(state, outcome.summary.clone());
                    (was_rotate, auto_rotate, deactivate, save)
                };
                if save {
                    save_prefs(&s.kernel.slots.get(&STATE).prefs);
                }
                changed = true;
                let auto_continue = if outcome.ok && was_rotate && auto_rotate {
                    let hold = crate::free_limit::hold_reset(s).is_some();
                    let session = match &*s.route {
                        crate::Route::Session { id, .. } => Some(id.to_string()),
                        _ => None,
                    };
                    (hold, session)
                } else {
                    (false, None)
                };
                if outcome.ok {
                    crate::status_toast::succeed(s, "Egress router", &outcome.summary);
                    if was_rotate {
                        clear_free_limit(s);
                    }
                } else {
                    crate::status_toast::fail(s, "Egress router", &outcome.summary);
                }
                let routing_on = s.kernel.slots.get(&STATE).prefs.enabled;
                if outcome.restart_engine && ((deactivate && outcome.ok) || routing_on) {
                    if restart_engine(s) {
                        crate::status_toast::say(
                            s,
                            "Egress router",
                            if deactivate {
                                "Routing off. Restarting the local engine to go direct."
                            } else {
                                "Restarting the local engine so new requests use the new route."
                            },
                        );
                    } else {
                        crate::status_toast::say(
                            s,
                            "Egress router",
                            "Restart Wazi to apply the new route to the local engine.",
                        );
                    }
                }
                if let (true, Some(session)) = auto_continue {
                    // The hold was cleared in this window without a relaunch: say `continue`
                    // automatically once the restarted engine settles.
                    crate::usage_reset::arm_continue(s, &session, 5000);
                }
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                let state = s.kernel.slots.get_mut(&STATE);
                state.phase = Phase::Idle;
                state.watch_rx = None;
                push_line(state, "The egress worker stopped unexpectedly.".into());
                changed = true;
                break;
            }
        }
    }
    let wall = rotation_guard::now_ms();
    {
        let state = s.kernel.slots.get_mut(&STATE);
        if refresh_cooldown_state(state, wall, false) {
            changed = true;
        }
    }
    if let Some(until) = s.kernel.slots.get(&STATE).cooldown.as_ref().map(|cd| cd.until) {
        let wait = (until - wall).clamp(250, 30_000) as u64;
        tx.wake_after(Duration::from_millis(wait));
    }
    // Background route watchdog: every 8 s while routing is on, a worker thread checks that the
    // enabled route is still reachable. A dead route shows `Check` in the sidebar/titlebar and a
    // warning in the status text instead of a stale `On`.
    if let Some(alive) = {
        let state = s.kernel.slots.get(&STATE);
        state.watch_rx.as_ref().and_then(|rx| rx.try_recv().ok())
    } {
        let state = s.kernel.slots.get_mut(&STATE);
        state.watch_rx = None;
        if state.proxy_alive != Some(alive) {
            state.proxy_alive = Some(alive);
            changed = true;
        }
    }
    let watch_start = {
        let state = s.kernel.slots.get(&STATE);
        state.loaded
            && state.prefs.enabled
            && matches!(state.phase, Phase::Idle)
            && state.watch_rx.is_none()
            && now_ms(s).saturating_sub(state.last_watch_ms) >= WATCH_MS
    };
    if watch_start {
        let prefs = s.kernel.slots.get(&STATE).prefs.clone();
        let (watch_tx, watch_rx) = mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("wazi-egress-watch".into())
            .spawn(move || {
                let alive = super::worker::egress_alive(&prefs);
                let _ = watch_tx.send(alive);
            })
            .is_ok();
        let now = now_ms(s);
        let state = s.kernel.slots.get_mut(&STATE);
        state.last_watch_ms = now;
        if spawned {
            state.watch_rx = Some(watch_rx);
            tx.wake_after(Duration::from_millis(200));
        }
    } else if s.kernel.slots.get(&STATE).watch_rx.is_some() {
        tx.wake_after(Duration::from_millis(200));
    } else {
        let state = s.kernel.slots.get(&STATE);
        if state.loaded && state.prefs.enabled && matches!(state.phase, Phase::Idle) {
            let elapsed = now_ms(s).saturating_sub(state.last_watch_ms).max(0);
            let remaining = WATCH_MS.saturating_sub(elapsed).max(50);
            tx.wake_after(Duration::from_millis(remaining as u64));
        }
    }
    // Automatic rotation: unexpired free-tier hold, routing and auto-rotate on, and a rotatable
    // backend (Cloudflare WARP, Tor, or a Proxy Pool with several entries or a {session} template).
    // A WARP cooldown pauses its automatic attempts; Tor and Proxy Pool use the ledger instead.
    let hold = crate::free_limit::hold_reset(s);
    let now = now_ms(s);
    {
        let state = s.kernel.slots.get_mut(&STATE);
        // A successful rotation clears the hold. If a limit hit shows up again within the
        // stability window, the new route is limited too: count it as a misfire so repeated
        // relapses back off instead of rotating forever.
        if state.prefs.enabled
            && state.prefs.auto
            && state.prefs.rotatable()
            && hold.is_some()
            && state.last_hold != hold
            && state.counted_hold != hold
        {
            state.counted_hold = hold;
            if state.last_ok && now.saturating_sub(state.last_auto_ms) < AUTO_STABLE_MS {
                state.auto_failures = state.auto_failures.saturating_add(1);
            }
        }
        // No hold for a full stability window: the route is healthy again, so clear the backoff.
        if hold.is_none()
            && state.auto_failures > 0
            && now.saturating_sub(state.last_auto_ms) >= AUTO_STABLE_MS
        {
            state.auto_failures = 0;
        }
    }
    let cooldown_active = s.kernel.slots.get(&STATE).cooldown.is_some();
    let due = {
        let state = s.kernel.slots.get(&STATE);
        let elapsed = now.saturating_sub(state.last_auto_ms);
        let gap = if state.last_hold != hold {
            // A limit hit we have not rotated for yet. The first re-roll after a rotation that
            // did not escape the limit is prompt; repeated relapses back off exponentially.
            if state.last_ok && state.auto_failures > 0 && state.counted_hold == hold {
                if state.auto_failures <= 1 {
                    AUTO_MIN_GAP_MS
                } else {
                    auto_retry_ms(state.auto_failures - 1)
                }
            } else {
                AUTO_MIN_GAP_MS
            }
        } else {
            auto_retry_ms(state.auto_failures)
        };
        state.loaded
            && state.prefs.enabled
            && state.prefs.rotatable()
            && state.prefs.auto
            && matches!(state.phase, Phase::Idle)
            && hold.is_some()
            && !cooldown_active
            && elapsed >= gap
    };
    if due {
        spawn_job(s, Job::Rotate { auto: true });
        changed = true;
    }
    changed
}

fn status_text(state: &RouterState) -> String {
    let prefs = &state.prefs;
    let routing = if prefs.enabled { "On" } else { "Off" };
    let auto = if prefs.auto { "On" } else { "Off" };
    let watch = if prefs.enabled && state.proxy_alive == Some(false) {
        if prefs.backend == Backend::Warp {
            "\nThe Cloudflare WARP route is not reachable: the tunnel itself (not only the WARP service status) must pass a real WARP trace. Use Repair WARP, then turn Routing off and on again.".to_owned()
        } else {
            format!(
                "\nThe {} route is not reachable. Check it and turn Routing off and on again.",
                prefs.backend.label()
            )
        }
    } else {
        String::new()
    };
    let trusted = if prefs.trusted_restore != 0 {
        let kinds = super::trusted_mask_label(prefs.trusted_restore);
        if prefs.enabled {
            format!(
                "\nWARP trusted-network auto-off ({kinds}) is off while routing is on; it is restored when Routing is turned off."
            )
        } else {
            format!("\nRestoring WARP trusted-network auto-off ({kinds}).")
        }
    } else {
        String::new()
    };
    let cooldown = if prefs.backend == Backend::Warp {
        match &state.cooldown {
            Some(cd) => format!("\n{}", rotation_guard::wait_message(cd, rotation_guard::now_ms())),
            None => String::new(),
        }
    } else {
        String::new()
    };
    let rotate_note = if prefs.rotatable() {
        format!("\nAuto-rotate {auto} · {}", if prefs.owns_auto_rotation() { "Egress router owns it while Routing is on" } else { "Reset usage takes over while Routing is off" })
    } else if prefs.backend == Backend::Proxy && !prefs.proxy.trim().is_empty() {
        "\nSingle static proxy: add more URLs (one per line) or a {session} template to enable rotation.".to_owned()
    } else {
        String::new()
    };
    let Some(report) = &state.report else {
        return format!(
            "Backend {} · Routing {routing}\nOpen Refresh to check the route.{rotate_note}{watch}{trusted}{cooldown}",
            prefs.backend.label()
        );
    };
    let detail = if report.detail.is_empty() {
        String::new()
    } else {
        format!("\n{}", report.detail)
    };
    if report.backend == "warp" {
        let auto_line = format!("Routing {routing} · Auto-rotate {auto}");
        if report.cli.is_none() {
            return format!(
                "Cloudflare WARP is not installed yet.\n{auto_line} · 127.0.0.1:{}{watch}{trusted}{cooldown}",
                prefs.port
            );
        }
        let service = if report.connected { "Connected" } else { "Disconnected" };
        let managed = if report.managed {
            " (organization managed · rotation disabled)"
        } else {
            ""
        };
        let tunnel = if !report.tunnel.is_empty() {
            report.tunnel.clone()
        } else if report.tunnel_ok {
            "OK".to_owned()
        } else {
            "DOWN · not checked yet".to_owned()
        };
        let owner = if report.port_owner.is_empty() {
            String::new()
        } else {
            format!(" · port owner: {}", report.port_owner)
        };
        let ip = if report.ip.is_empty() { "—".to_owned() } else { report.ip.clone() };
        let warp = if report.warp.is_empty() { "—".to_owned() } else { report.warp.clone() };
        return format!(
            "WARP {} · {} · 127.0.0.1:{}\nService: {service}{managed} · Tunnel: {tunnel}{owner}\n{ip} · warp={warp}\n{auto_line}{detail}{watch}{trusted}{cooldown}",
            report.version, report.mode, report.port
        );
    }
    let conn = if report.connected { "Ready" } else { "Not ready" };
    let ip = if report.ip.is_empty() { "—".to_owned() } else { report.ip.clone() };
    let warp = if report.warp.is_empty() { "—".to_owned() } else { report.warp.clone() };
    format!(
        "{} · {} · {conn}\n{ip} · warp={warp}\nRouting {routing}{rotate_note}{detail}{watch}{trusted}{cooldown}",
        prefs.backend.label(),
        report.mode
    )
}

fn backend_hint(backend: Backend) -> &'static str {
    match backend {
        Backend::Warp => "Routes the engine through Cloudflare WARP's local proxy. WARP's service status is checked separately from tunnel health: a real WARP trace must pass through 127.0.0.1. Auto-rotate gets a fresh address when free usage is limited; every new address is verified before Wazi switches to it. If WARP is stuck, use Repair WARP.",
        Backend::Proxy => "Send the engine through your own HTTP(S) or SOCKS5 proxy. Wazi keeps one local gateway: a single URL is a static proxy; several URLs (one per line), or a URL template containing {session}, make a Proxy Pool that rotates exits automatically when free usage is limited. Credentials stay on this PC and are never shown in diagnostics.",
        Backend::Tor => "Use your system Tor's SOCKS port (default 9050) through the local gateway. Auto-rotate gets a new Tor circuit when free usage is limited; rotation needs Tor's ControlPort (9051) with cookie or password auth, and each new exit is verified for free usage before Wazi switches to it.",
        Backend::WireGuard => "Activate a full-tunnel WireGuard .conf with the system WireGuard tools (the WireGuard app on Windows, wg-quick on Linux); the engine then goes direct through that system tunnel. This backend is not rotated automatically.",
    }
}

/// Redacted, copy-pasteable diagnostics for support: version, install location check, backend
/// settings (proxy credentials hidden), WARP service vs tunnel health, cooldown and recent steps.
fn diagnostics_text(state: &RouterState) -> String {
    let prefs = &state.prefs;
    let mut out = String::new();
    out.push_str("Wazi Code diagnostics\n");
    out.push_str(&format!(
        "Wazi Code version: {} (running {})\n",
        wazi_version::WAZI_VERSION,
        wazi_version::running_version()
    ));
    match wazi_version::install_mismatch() {
        Some(note) => out.push_str(&format!("Install warning: {note}\n")),
        None => out.push_str("Install: running copy is the default install, or no default install was found.\n"),
    }
    out.push_str(&format!(
        "Backend: {}\nRouting: {} · Auto-rotate: {} · Rotatable: {}\nRoute health: {}\n",
        prefs.backend.label(),
        if prefs.enabled { "On" } else { "Off" },
        if prefs.auto { "On" } else { "Off" },
        prefs.rotatable(),
        match state.proxy_alive {
            Some(true) => "reachable",
            Some(false) => "not reachable",
            None => "not checked",
        }
    ));
    match super::gateway_status() {
        Some(gw) => out.push_str(&format!(
            "Local gateway: 127.0.0.1:{} -> {} · generation {} · {} open connection(s) · {} finishing on the previous exit\n",
            gw.port, gw.upstream_redacted, gw.generation, gw.connections, gw.old_connections
        )),
        None => out.push_str("Local gateway: not running\n"),
    }
    match prefs.backend {
        Backend::Warp => out.push_str(&format!("WARP proxy port: 127.0.0.1:{}\n", prefs.port)),
        Backend::Proxy => match prefs.pool() {
            Ok(pool) => {
                let shape = if pool.has_template() {
                    "template ({session})"
                } else if pool.len() > 1 {
                    "list"
                } else {
                    "single static"
                };
                out.push_str(&format!(
                    "Proxy pool: {shape} · {} entries · rotatable={}\n",
                    pool.len(),
                    pool.rotatable()
                ));
                match prefs.persisted_proxy_active() {
                    Some(candidate) => out.push_str(&format!(
                        "Proxy active (redacted): {}\n",
                        super::redacted_proxy(&candidate)
                    )),
                    None if pool.has_template() => {
                        out.push_str("Proxy active (redacted): new template session\n")
                    }
                    None => out.push_str(&format!(
                        "Proxy active (redacted): {} (resolved on use)\n",
                        super::proxy_mode_label(prefs)
                    )),
                }
            }
            Err(err) => out.push_str(&format!("Proxy pool: invalid ({err})\n")),
        },
        Backend::Tor => out.push_str(&format!(
            "Tor SOCKS: 127.0.0.1:{} · control port: 127.0.0.1:{} · control password: {}\n",
            prefs.tor_port,
            super::tor_control_port(prefs.tor_port),
            if prefs.tor_password.is_empty() { "not set" } else { "set (hidden)" }
        )),
        Backend::WireGuard => out.push_str(&format!(
            "WireGuard config: {} · tunnel: {}\n",
            if prefs.wg_config.trim().is_empty() { "not set" } else { "set" },
            if prefs.wg_tunnel.trim().is_empty() { "not running" } else { &prefs.wg_tunnel }
        )),
    }
    if prefs.trusted_restore != 0 {
        out.push_str(&format!(
            "WARP trusted-network toggles switched off: {}\n",
            super::trusted_mask_label(prefs.trusted_restore)
        ));
    }
    if let Some(report) = &state.report {
        if report.backend == "warp" {
            out.push_str(&format!(
                "WARP CLI: {}\nWARP version: {}\nWARP mode: {}\n",
                report.cli.as_deref().unwrap_or("not installed"),
                if report.version.is_empty() { "—" } else { &report.version },
                if report.mode.is_empty() { "—" } else { &report.mode }
            ));
            out.push_str(&format!(
                "WARP service: {}\nWARP tunnel: {} (ok={})\nWARP proxy listening: {} on 127.0.0.1:{}\n",
                if report.connected { "Connected" } else { "Disconnected" },
                if !report.tunnel.is_empty() {
                    report.tunnel.as_str()
                } else if report.tunnel_ok {
                    "OK"
                } else {
                    "unknown"
                },
                report.tunnel_ok,
                if report.listening { "yes" } else { "no" },
                report.port
            ));
            if !report.port_owner.is_empty() {
                out.push_str(&format!("WARP port owner: {}\n", report.port_owner));
            }
            out.push_str(&format!(
                "WARP managed: {}\nAddress: {} · warp={}\n",
                if report.managed { "yes" } else { "no" },
                if report.ip.is_empty() { "—" } else { &report.ip },
                if report.warp.is_empty() { "—" } else { &report.warp }
            ));
            if !report.detail.is_empty() {
                out.push_str(&format!("Detail: {}\n", report.detail));
            }
        } else {
            out.push_str(&format!(
                "Route: {} · ready={}\nAddress: {} · warp={}\n",
                report.mode,
                report.connected,
                if report.ip.is_empty() { "—" } else { &report.ip },
                if report.warp.is_empty() { "—" } else { &report.warp }
            ));
        }
    } else {
        out.push_str("Report: not checked yet\n");
    }
    if prefs.backend == Backend::Warp {
        if let Some(cd) = &state.cooldown {
            out.push_str(&format!(
                "IP rotation cooldown: active until {} ({})\n",
                rotation_guard::datetime_label(cd.until),
                cd.reason
            ));
        } else {
            out.push_str("IP rotation cooldown: none\n");
        }
    } else {
        out.push_str("IP rotation cooldown: not used by this backend (only Cloudflare WARP registrations pause)\n");
    }
    if state.lines.is_empty() {
        out.push_str("Recent steps: none\n");
    } else {
        out.push_str("Recent steps:\n");
        for line in &state.lines {
            out.push_str(&format!("  - {line}\n"));
        }
    }
    out
}

fn card(s: &App, p: &Pal) -> El {
    let k = &kit(p);
    let state = s.kernel.slots.get(&STATE);
    let working = matches!(state.phase, Phase::Busy { .. });
    let locked = working || state.prefs.enabled;
    let installed = match state.prefs.backend {
        Backend::Warp => state.report.as_ref().is_some_and(|r| r.cli.is_some()),
        _ => true,
    };
    let warp_report = state.report.as_ref().filter(|r| r.backend == "warp");
    let warp_managed = state.prefs.backend == Backend::Warp && warp_report.is_some_and(|r| r.managed);
    let rotate_allowed = state.prefs.rotatable() && installed && !warp_managed;
    let cooldown_until = if state.prefs.backend == Backend::Warp {
        state
            .cooldown
            .as_ref()
            .map(|cd| cd.until)
            .filter(|until| *until > rotation_guard::now_ms())
    } else {
        None
    };
    let repair_allowed = state.prefs.backend == Backend::Warp
        && installed
        && (state.proxy_alive == Some(false)
            || ((state.prefs.enabled || warp_report.is_some_and(|r| r.connected))
                && warp_report.is_some_and(|r| !r.tunnel_ok)));
    let status = status_text(state);
    let tail: Vec<String> = state.lines.iter().rev().take(3).cloned().collect();
    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key("wazi-egress")
        .label_static("Egress router")
        .px(22.0)
        .pt(22.0)
        .pb(18.0)
        .gap(8.0)
        .child(text("Egress router").font(TITLE).color(p.text))
        .child(
            text("Route this app's AI traffic through Cloudflare WARP, a proxy pool, Tor, or a WireGuard tunnel. \
                  Pick a working backend; Wazi verifies the route before turning it on. When free usage is limited, \
                  a rotatable backend (WARP, Tor, or a multi-entry/{session} Proxy Pool) switches to a new exit it has \
                  verified first. Nothing else on this PC changes.")
                .font(widgets::BODY)
                .color(p.muted)
                .wrap()
                .mb(4.0),
        )
        .child(text(status).font(widgets::BODY_MED).color(p.text).wrap().mb(4.0));
    for line in tail.iter().rev() {
        card = card.child(text(line.clone()).font(widgets::BODY).color(p.muted).wrap());
    }
    // Backend selector.
    let mut backend_row = row().mt(6.0).w_full().center_y().gap(6.0);
    for backend in Backend::ALL {
        let selected = state.prefs.backend == backend;
        backend_row = backend_row.child(
            widgets::button(backend.label(), if selected { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .disabled(locked)
                .on_press(move |s: &mut App, _tx: &mut Tx| {
                    if busy(s) {
                        return;
                    }
                    let state = s.kernel.slots.get_mut(&STATE);
                    if state.prefs.enabled || state.prefs.backend == backend {
                        return;
                    }
                    state.prefs.backend = backend;
                    state.report = None;
                    state.lines.clear();
                    state.proxy_alive = None;
                    state.cooldown = None;
                    state.last_cooldown_check_ms = 0;
                    save_prefs(&state.prefs);
                    spawn_job(s, Job::Status);
                })
                .build(k)
                .key(format!("wazi-egress-backend-{}", backend.key())),
        );
    }
    card = card
        .child(backend_row)
        .child(text(backend_hint(state.prefs.backend)).font(widgets::BODY).color(p.muted).wrap());
    // Backend configuration fields.
    match state.prefs.backend {
        Backend::Proxy => {
            card = card.child(
                TextArea::new(&state.proxy_edit)
                    .width(None)
                    .rows(3)
                    .max_height(120.0)
                    .placeholder("http://host:port\nsocks5://user:pass@host:1080\nhttp://user-session-{session}:pass@host:port")
                    .label("Proxy pool")
                    .return_inserts_newline(true)
                    .disabled(locked)
                    .on_edit_opt(|s: &mut App| Some(&mut s.kernel.slots.get_mut(&STATE).proxy_edit))
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        let state = s.kernel.slots.get_mut(&STATE);
                        let next = state.proxy_edit.text.trim().to_owned();
                        if state.prefs.proxy != next {
                            state.prefs.proxy = next;
                            // A changed pool invalidates the persisted active candidate; the
                            // worker resolves and persists a fresh one on the next job.
                            state.prefs.proxy_active.clear();
                            save_prefs(&state.prefs);
                        }
                    })
                    .build(k)
                    .key("wazi-egress-proxy"),
            );
        }
        Backend::Tor => {
            card = card.child(
                TextInput::new(&state.tor_port_edit)
                    .width(None)
                    .placeholder("9050")
                    .label("Tor SOCKS port")
                    .disabled(locked)
                    .on_edit_opt(|s: &mut App| Some(&mut s.kernel.slots.get_mut(&STATE).tor_port_edit))
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        let state = s.kernel.slots.get_mut(&STATE);
                        let raw = state.tor_port_edit.text.trim();
                        if let Ok(port) = raw.parse::<u16>()
                            && port != 0
                        {
                            state.tor_port_invalid = false;
                            state.prefs.tor_port = port;
                            save_prefs(&state.prefs);
                        } else {
                            state.tor_port_invalid = !raw.is_empty();
                        }
                    })
                    .build(k)
                    .key("wazi-egress-tor-port"),
            );
            if state.tor_port_invalid {
                card = card.child(
                    text("Enter a port number between 1 and 65535 (keeping previous port).")
                        .font(widgets::BODY)
                        .color(p.warning)
                        .wrap(),
                );
            }
        }
        Backend::WireGuard => {
            card = card.child(
                TextInput::new(&state.wg_edit)
                    .width(None)
                    .placeholder(r"C:\Users\you\wg-full-tunnel.conf")
                    .label("WireGuard config path")
                    .disabled(locked)
                    .on_edit_opt(|s: &mut App| Some(&mut s.kernel.slots.get_mut(&STATE).wg_edit))
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        let state = s.kernel.slots.get_mut(&STATE);
                        let next = state.wg_edit.text.trim().to_owned();
                        if state.prefs.wg_config != next {
                            state.prefs.wg_config = next;
                            if !state.prefs.enabled {
                                state.prefs.wg_tunnel.clear();
                                state.prefs.wg_started = false;
                            }
                            save_prefs(&state.prefs);
                        }
                    })
                    .build(k)
                    .key("wazi-egress-wg-config"),
            );
        }
        Backend::Warp => {}
    }
    // Action row.
    let mut actions = row()
        .mt(8.0)
        .w_full()
        .center_y()
        .gap(6.0)
        .child(
            widgets::button("Refresh", ButtonVariant::Ghost)
                .disabled(working)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Status);
                })
                .build(k)
                .key("wazi-egress-refresh"),
        );
    if rotate_allowed {
        let rotate_name = match state.prefs.backend {
            Backend::Warp => "Rotate IP",
            Backend::Tor => "New Tor exit",
            Backend::Proxy => "Rotate proxy exit",
            Backend::WireGuard => "Rotate",
        };
        let (rotate_label, cooling) = match cooldown_until {
            Some(until) => (format!("{rotate_name} · paused until {}", rotation_guard::time_label(until)), true),
            None => (rotate_name.to_owned(), false),
        };
        actions = actions.child(
            widgets::button(rotate_label, ButtonVariant::Contrast)
                .disabled(working || cooling)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Rotate { auto: false });
                })
                .build(k)
                .key("wazi-egress-rotate"),
        );
    }
    if repair_allowed {
        actions = actions.child(
            widgets::button("Repair WARP", ButtonVariant::Contrast)
                .disabled(working)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Repair);
                })
                .build(k)
                .key("wazi-egress-repair"),
        );
    }
    if state.prefs.backend == Backend::Warp && !installed {
        actions = actions.child(
            widgets::button("Install Cloudflare WARP", ButtonVariant::Contrast)
                .disabled(working)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    spawn_job(s, Job::Install);
                })
                .build(k)
                .key("wazi-egress-install"),
        );
    }
    card = card.child(
        actions
            .child(spacer())
            .child(
                widgets::button("Restart engine", ButtonVariant::Ghost)
                    .disabled(working)
                    .on_press(|s: &mut App, _tx: &mut Tx| {
                        if busy(s) {
                            return;
                        }
                        if restart_engine(s) {
                            crate::status_toast::say(s, "Egress router", "Restarting the local engine.");
                        } else {
                            crate::status_toast::say(
                                s,
                                "Egress router",
                                "No bundled engine to restart. Restart Wazi to apply routing.",
                            );
                        }
                    })
                    .build(k)
                    .key("wazi-egress-restart"),
            ),
    );
    // Bottom row: routing toggle, auto-rotate (rotatable backends), Done.
    let mut bottom = row().mt(2.0).w_full().center_y().gap(6.0).child(
        widgets::button(
            if state.prefs.enabled { "Routing · On" } else { "Routing · Off" },
            ButtonVariant::Ghost,
        )
        .disabled(working)
        .on_press(|s: &mut App, _tx: &mut Tx| {
            if busy(s) {
                return;
            }
            let enabled = s.kernel.slots.get(&STATE).prefs.enabled;
            if enabled {
                let (restore, wireguard) = {
                    let state = s.kernel.slots.get_mut(&STATE);
                    let restore = state.prefs.trusted_restore;
                    let wireguard = if state.prefs.wg_started && !state.prefs.wg_tunnel.is_empty() {
                        Some(state.prefs.wg_tunnel.clone())
                    } else {
                        None
                    };
                    state.watch_rx = None;
                    (restore, wireguard)
                };
                if spawn_job(s, Job::Deactivate { restore_trusted: restore, wireguard }) {
                    crate::status_toast::say(
                        s,
                        "Egress router",
                        "Routing off. Stopping the route and restarting the local engine…",
                    );
                }
            } else if spawn_job(s, Job::Enable) {
                let label = s.kernel.slots.get(&STATE).prefs.backend.label();
                crate::status_toast::say(
                    s,
                    "Egress router",
                    format!("Checking {label} before turning routing on."),
                );
            }
        })
        .build(k)
        .key("wazi-egress-routing"),
    );
    if state.prefs.rotatable() {
        bottom = bottom.child(
            widgets::button(
                if state.prefs.auto { "Auto-rotate · On" } else { "Auto-rotate · Off" },
                ButtonVariant::Ghost,
            )
            .disabled(working)
            .on_press(|s: &mut App, _tx: &mut Tx| {
                if busy(s) {
                    return;
                }
                let state = s.kernel.slots.get_mut(&STATE);
                state.prefs.auto = !state.prefs.auto;
                save_prefs(&state.prefs);
            })
            .build(k)
            .key("wazi-egress-auto"),
        );
    }
    let running = wazi_version::running_version();
    let mismatch = wazi_version::install_mismatch();
    let footer = row()
        .mt(4.0)
        .w_full()
        .center_y()
        .gap(6.0)
        .child(text(format!("Wazi Code {running}")).font(widgets::BODY).color(p.faint))
        .child(spacer())
        .child(
            widgets::button("Copy diagnostics", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    let text = diagnostics_text(s.kernel.slots.get(&STATE));
                    tx.copy_rich(rune::ClipboardContent::new(text));
                    crate::status_toast::say(
                        s,
                        "Diagnostics",
                        "Copied to the clipboard (no passwords or proxy credentials included).",
                    );
                })
                .build(k)
                .key("wazi-egress-copy-diagnostics"),
        )
        .child(
            widgets::button("Check updates", ButtonVariant::Ghost)
                .on_press(|_s: &mut App, tx: &mut Tx| {
                    crate::open_in::open_external(tx, wazi_version::RELEASES_URL);
                })
                .build(k)
                .key("wazi-egress-check-updates"),
        );
    let mut card = card.child(
        bottom.child(spacer()).child(
            widgets::button("Done", ButtonVariant::Contrast)
                .on_press(|s: &mut App, tx: &mut Tx| close(s, tx))
                .build(k)
                .key("wazi-egress-done")
                .autofocus(),
        ),
    );
    card = card.child(footer);
    if let Some(note) = &mismatch {
        card = card.child(
            text(format!("Version warning: {note}"))
                .font(widgets::BODY)
                .color(p.warning)
                .wrap(),
        );
    }
    card
}

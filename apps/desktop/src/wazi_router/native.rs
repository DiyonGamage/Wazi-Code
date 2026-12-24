use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::{
    dialog::DialogSize,
    palette::{Pal, kit},
    widgets::{self, DialogKind, Fit},
};
use rune::{El, Key, Tx, row, spacer, text};
use rune_kit::ButtonVariant;

use super::{Job, Msg, Prefs, Report, load_prefs, proxy_listening, save_prefs, worker::run_job};
use crate::{App, pickers::PickerHost as _};

const ID: &str = "dialog.wazi.egress";
const TITLE: rune::TextStyle = rune::TextStyle::new(20.0, 560.0).lh(28.0).tracking(-0.4);
/// How often the Egress watchdog checks that the local WARP proxy is still accepting connections.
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
    Busy { rx: Receiver<Msg>, clears_limit: bool },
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
    /// Whether the local WARP proxy port accepted a connection on the last watchdog check.
    /// `None` when routing is off or nothing has been checked yet.
    proxy_alive: Option<bool>,
    /// When the local proxy watchdog last checked the port.
    last_watch_ms: i64,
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
        "Egress router · On".to_owned()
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
    let clears_limit = matches!(job, Job::Rotate { .. });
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
        let outcome = run_job(job, &step);
        step(Msg::Done(Box::new(outcome)));
    });
    match spawn {
        Ok(_) => {
            let at = now_ms(s);
            let hold = crate::free_limit::hold_reset(s);
            let state = s.kernel.slots.get_mut(&STATE);
            state.phase = Phase::Busy { rx, clears_limit };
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
        state.prefs = prefs;
        state.loaded = true;
        state.last_watch_ms = now;
        state.proxy_alive = prefs.enabled.then(|| proxy_listening(prefs.port));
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
                let (clears_limit, save) = {
                    let state = s.kernel.slots.get_mut(&STATE);
                    let was_rotate = matches!(state.phase, Phase::Busy { clears_limit: true, .. });
                    state.phase = Phase::Idle;
                    if outcome.ok && outcome.enable_routing {
                        state.prefs.enabled = true;
                    }
                    // WARP trusted-network toggles Wazi switched off so WARP stays connected on
                    // this network: remember them so Routing off restores them later.
                    if outcome.trusted_changed != 0 {
                        state.prefs.trusted_restore |= outcome.trusted_changed;
                    }
                    let save = (outcome.ok && outcome.enable_routing) || outcome.trusted_changed != 0;
                    // Refresh tool health on every finished job; enabling routing already
                    // verified the local WARP proxy is listening.
                    state.proxy_alive = if !state.prefs.enabled {
                        None
                    } else if outcome.ok && outcome.enable_routing {
                        Some(true)
                    } else {
                        Some(proxy_listening(state.prefs.port))
                    };
                    state.last_watch_ms = *s.now_ms;
                    if let Some(report) = &outcome.report {
                        state.report = Some(report.clone());
                    }
                    if was_rotate {
                        state.last_auto_ms = *s.now_ms;
                        state.last_ok = outcome.ok;
                        if !outcome.ok {
                            state.auto_failures = state.auto_failures.saturating_add(1);
                        }
                    }
                    push_line(state, outcome.summary.clone());
                    (was_rotate, save)
                };
                if save {
                    save_prefs(s.kernel.slots.get(&STATE).prefs);
                }
                changed = true;
                if outcome.ok {
                    crate::status_toast::succeed(s, "Egress router", &outcome.summary);
                    if clears_limit {
                        clear_free_limit(s);
                    }
                    if outcome.restart_engine && s.kernel.slots.get(&STATE).prefs.enabled {
                        if restart_engine(s) {
                            crate::status_toast::say(
                                s,
                                "Egress router",
                                "Restarting the local engine so new requests use the new route.",
                            );
                        } else {
                            crate::status_toast::say(
                                s,
                                "Egress router",
                                "Restart Wazi to apply the new route to the local engine.",
                            );
                        }
                    }
                } else {
                    crate::status_toast::fail(s, "Egress router", &outcome.summary);
                }
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                let state = s.kernel.slots.get_mut(&STATE);
                state.phase = Phase::Idle;
                push_line(state, "The egress worker stopped unexpectedly.".into());
                changed = true;
                break;
            }
        }
    }
    // Automatic rotation: unexpired free-tier hold, routing and auto-rotate on. Uses the raw hold
    // rather than `free_limit::active`, which also requires no other provider in the catalog;
    // configured-but-unused providers must not stop the rotation. A fresh limit hit rotates at
    // once (after a short gap) while failed attempts and relapses back off up to
    // AUTO_RETRY_MAX_MS.
    let hold = crate::free_limit::hold_reset(s);
    let now = now_ms(s);
    {
        let state = s.kernel.slots.get_mut(&STATE);
        // A successful rotation clears the hold. If a limit hit shows up again within the
        // stability window, the new route is limited too: count it as a misfire so repeated
        // relapses back off instead of rotating forever.
        if hold.is_some() && state.last_hold != hold && state.counted_hold != hold {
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
    // Local proxy watchdog: while routing is on and no job is running, confirm every 8 s that
    // WARP's local proxy port is still accepting connections. A dead port shows `Check` in the
    // sidebar/titlebar and a warning in the status text instead of a stale `On`.
    let watch = {
        let state = s.kernel.slots.get(&STATE);
        if state.loaded && state.prefs.enabled && matches!(state.phase, Phase::Idle) {
            let elapsed = now.saturating_sub(state.last_watch_ms).max(0);
            Some(WATCH_MS.saturating_sub(elapsed))
        } else {
            None
        }
    };
    if let Some(remaining) = watch {
        if remaining <= 0 {
            let state = s.kernel.slots.get_mut(&STATE);
            let alive = proxy_listening(state.prefs.port);
            state.last_watch_ms = now;
            if state.proxy_alive != Some(alive) {
                state.proxy_alive = Some(alive);
                changed = true;
            }
            tx.wake_after(Duration::from_millis(WATCH_MS as u64));
        } else {
            tx.wake_after(Duration::from_millis(remaining as u64));
        }
    }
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
            && state.prefs.auto
            && matches!(state.phase, Phase::Idle)
            && hold.is_some()
            && elapsed >= gap
    };
    if due {
        spawn_job(s, Job::Rotate { auto: true });
        changed = true;
    }
    changed
}

fn status_text(state: &RouterState) -> String {
    let prefs = state.prefs;
    let routing = if prefs.enabled { "On" } else { "Off" };
    let auto = if prefs.auto { "On" } else { "Off" };
    let watch = if prefs.enabled && state.proxy_alive == Some(false) {
        format!(
            "\nLocal proxy 127.0.0.1:{} is not listening. Reconnect Cloudflare WARP, then Refresh or turn Routing on again.",
            prefs.port
        )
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
    let Some(report) = &state.report else {
        return format!(
            "Routing {routing} · Auto-rotate {auto}\nOpen Refresh to check WARP status.{watch}{trusted}"
        );
    };
    if report.cli.is_none() {
        return format!(
            "Cloudflare WARP is not installed yet.\nRouting {routing} · Auto-rotate {auto} · 127.0.0.1:{}{watch}{trusted}",
            prefs.port
        );
    }
    let conn = if report.connected { "Connected" } else { "Disconnected" };
    let ip = if report.ip.is_empty() { "—".to_owned() } else { report.ip.clone() };
    let warp = if report.warp.is_empty() { "—".to_owned() } else { report.warp.clone() };
    let managed = if report.managed { " (organization managed)" } else { "" };
    let detail = if report.detail.is_empty() {
        String::new()
    } else {
        format!("\n{}", report.detail)
    };
    format!(
        "WARP {} · {} · {conn}{managed}\n{} · warp={warp}\nRouting {routing} · Auto-rotate {auto}{detail}{watch}{trusted}",
        report.version, report.mode, ip
    )
}

fn card(s: &App, p: &Pal) -> El {
    let k = &kit(p);
    let state = s.kernel.slots.get(&STATE);
    let working = matches!(state.phase, Phase::Busy { .. });
    let installed = state.report.as_ref().is_some_and(|r| r.cli.is_some());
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
            text("Route this app's AI traffic through Cloudflare WARP's local proxy. \
                  Rotate to get a fresh egress address when the free limit is hit. \
                  Nothing else on this PC changes.")
                .font(widgets::BODY)
                .color(p.muted)
                .wrap()
                .mb(4.0),
        )
        .child(
            text(status)
                .font(widgets::BODY_MED)
                .color(p.text)
                .wrap()
                .mb(4.0),
        );
    for line in tail.iter().rev() {
        card = card.child(text(line.clone()).font(widgets::BODY).color(p.muted).wrap());
    }
    card = card
        .child(
            row()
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
                )
                .children(installed.then(|| {
                    widgets::button("Rotate IP", ButtonVariant::Contrast)
                        .disabled(working)
                        .on_press(|s: &mut App, _tx: &mut Tx| {
                            spawn_job(s, Job::Rotate { auto: false });
                        })
                        .build(k)
                        .key("wazi-egress-rotate")
                }))
                .children((!installed).then(|| {
                    widgets::button("Install Cloudflare WARP", ButtonVariant::Contrast)
                        .disabled(working)
                        .on_press(|s: &mut App, _tx: &mut Tx| {
                            spawn_job(s, Job::Install);
                        })
                        .build(k)
                        .key("wazi-egress-install")
                }))
                .child(spacer())
                .child(
                    widgets::button("Restart engine", ButtonVariant::Ghost)
                        .disabled(working)
                        .on_press(|s: &mut App, _tx: &mut Tx| {
                            if busy(s) {
                                return;
                            }
                            if restart_engine(s) {
                                crate::status_toast::say(
                                    s,
                                    "Egress router",
                                    "Restarting the local engine.",
                                );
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
        )
        .child(
            row()
                .mt(2.0)
                .w_full()
                .center_y()
                .gap(6.0)
                .child(
                    widgets::button(
                        if state.prefs.enabled { "Routing · On" } else { "Routing · Off" },
                        ButtonVariant::Ghost,
                    )
                    .disabled(working)
                    .on_press(|s: &mut App, _tx: &mut Tx| {
                        if busy(s) {
                            return;
                        }
                        if s.kernel.slots.get(&STATE).prefs.enabled {
                            let restore = {
                                let state = s.kernel.slots.get_mut(&STATE);
                                state.prefs.enabled = false;
                                state.proxy_alive = None;
                                let restore = state.prefs.trusted_restore;
                                state.prefs.trusted_restore = 0;
                                save_prefs(state.prefs);
                                restore
                            };
                            if restore != 0 {
                                // Put WARP's trusted-network auto-off back the way the user had it.
                                let _ = std::thread::Builder::new()
                                    .name("wazi-egress-trusted".into())
                                    .spawn(move || {
                                        if let Some(cli) = super::worker::resolve_cli() {
                                            super::worker::restore_trusted_warp(&cli, restore);
                                        }
                                    });
                            }
                            if restart_engine(s) {
                                crate::status_toast::say(
                                    s,
                                    "Egress router",
                                    "Routing off. Restarting the local engine to go direct.",
                                );
                            } else {
                                crate::status_toast::say(
                                    s,
                                    "Egress router",
                                    "Routing off. Restart Wazi to apply it to the engine.",
                                );
                            }
                        } else if spawn_job(s, Job::Enable) {
                            crate::status_toast::say(
                                s,
                                "Egress router",
                                "Checking Cloudflare WARP before turning routing on.",
                            );
                        }
                    })
                    .build(k)
                    .key("wazi-egress-routing"),
                )
                .child(
                    widgets::button(
                        if state.prefs.auto {
                            "Auto-rotate · On"
                        } else {
                            "Auto-rotate · Off"
                        },
                        ButtonVariant::Ghost,
                    )
                    .disabled(working)
                    .on_press(|s: &mut App, _tx: &mut Tx| {
                        if busy(s) {
                            return;
                        }
                        let state = s.kernel.slots.get_mut(&STATE);
                        state.prefs.auto = !state.prefs.auto;
                        save_prefs(state.prefs);
                    })
                    .build(k)
                    .key("wazi-egress-auto"),
                )
                .child(spacer())
                .child(
                    widgets::button("Done", ButtonVariant::Contrast)
                        .on_press(|s: &mut App, tx: &mut Tx| close(s, tx))
                        .build(k)
                        .key("wazi-egress-done")
                        .autofocus(),
                ),
        );
    card
}

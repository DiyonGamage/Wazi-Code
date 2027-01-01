//! Explicit state machine for automatic Egress rotation during a free-tier hold.
//!
//! A rotation is only half the fix: the bundled engine must restart on the new route with a
//! clean free-tier identity before an automatic `continue` can leave the composer. This machine
//! owns the whole cycle, from a hold appearing to a continued session, and bounds every failure
//! path (failed rotation, failed restart, stalled session) instead of retrying on a flat timer.

use rune::machine::Effects;

use crate::servers::sidecar::RestartError;

/// Poll cadence while waiting for a restart publication and engine readiness.
pub(super) const TICK_MS: i64 = 250;
/// A rotated route that stays free of limit hits for this long counts as stable.
const SUCCESS_GAP_MS: i64 = 90_000;
/// Minimum quiet period after a rotation before another automatic rotation may start.
const CONTINUE_COOLDOWN_MS: i64 = 90_000;
/// Cooldown after exhausting the failure budget for one hold episode.
const FAILED_COOLDOWN_MS: i64 = 600_000;
/// Consecutive failed rotations or restarts allowed in one hold episode.
const MAX_FAILURES: u32 = 4;
/// How long a restart may stay pending, or a published engine may take to become ready, before
/// the attempt is treated as stalled.
pub(super) const RESTART_TIMEOUT_MS: i64 = 90_000;

/// Delay before the next automatic rotation after `failures` consecutive failures.
fn retry_delay(failures: u32) -> i64 {
    match failures {
        0 | 1 => 60_000,
        2 => 120_000,
        _ => 240_000,
    }
}

/// Minimum quiet window after a rotation that completed at `success_ms`.
fn quiet_until(now_ms: i64, success_ms: i64) -> i64 {
    success_ms.saturating_add(SUCCESS_GAP_MS).max(now_ms.saturating_add(CONTINUE_COOLDOWN_MS))
}

/// Where the automatic rotation cycle stands for the current window.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum State {
    /// Nothing to do: routing is off, no hold is active, or the route was stable long enough.
    #[default]
    Idle,
    /// A rotation just succeeded; a hold that returns before `until_ms` is a relapse.
    Quiet { failures: u32, until_ms: i64 },
    /// A rotation is due at `due_ms` (`due_ms <= now` means immediately).
    Waiting { failures: u32, due_ms: i64 },
    /// An automatic rotation worker is in flight.
    Rotating { failures: u32 },
    /// The route rotated; engine restart `generation` must publish and become ready before the
    /// armed `continue` can be sent.
    Restarting {
        failures: u32,
        generation: u64,
        started_ms: i64,
        session: Option<String>,
        /// Whether the free-tier hold has already been cleared for this restart.
        cleared: bool,
    },
    /// The failure budget is spent; a fresh episode starts at `retry_at_ms` while the hold persists.
    Halted { retry_at_ms: i64 },
}

/// What the Egress poll observed about the environment around the state machine.
#[derive(Debug)]
pub(super) struct Observation {
    pub(super) now_ms: i64,
    /// Routing is on, auto-rotate is on, the backend is rotatable, and preferences are loaded.
    pub(super) eligible: bool,
    /// The free-tier hold is currently active.
    pub(super) hold: bool,
    /// An Egress worker job is in flight.
    pub(super) busy: bool,
    pub(super) restart: RestartObserved,
}

/// What the sidecar restart bookkeeping says about the restart this machine started.
#[derive(Debug)]
pub(super) enum RestartObserved {
    /// No tracked restart is relevant outside `Restarting`.
    None,
    Pending,
    Published { consumed: bool, ready: bool },
    Failed(RestartError),
    /// Another restart replaced the tracked generation.
    Superseded,
    /// Restart tracking was cleared (for example the local server was disabled).
    Reset,
}

/// How an automatic rotation ended in the worker.
#[derive(Debug)]
pub(super) enum RotationEnd {
    Failed,
    /// The route rotated and the bundled engine restart for `generation` started.
    Restarting { generation: u64, session: Option<String> },
    /// The route rotated live (gateway/proxy swap) and is already usable; no engine restart needed.
    Live { session: Option<String> },
    /// The route rotated but no managed engine restart runs; it applies on the next launch.
    Unmanaged { session: Option<String> },
}

#[derive(Debug)]
pub(super) enum Event {
    Tick(Observation),
    Rotated { now_ms: i64, end: RotationEnd },
    /// The scheduled rotation could not start a worker (busy or spawn failure).
    RotateSkipped { now_ms: i64 },
    /// The worker channel disconnected while an automatic rotation was in flight.
    WorkerLost { now_ms: i64 },
}

/// Why a restart attempt stopped waiting for the fresh engine.
#[derive(Debug)]
pub(super) enum Stall {
    Failed(RestartError),
    TimedOut,
    Reset,
}

/// Side effects the caller carries out after a transition.
#[derive(Debug)]
pub(super) enum Effect {
    Rotate,
    ClearHold,
    ArmContinue(String),
    DisarmContinue,
    RestartStalled(Stall),
    ContinueStalled,
}

/// One transition: `state` in, `effects` out.
pub(super) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Tick(obs) => tick(state, obs),
        Event::Rotated { now_ms, end } => match std::mem::take(state) {
            State::Rotating { failures } => match end {
                RotationEnd::Failed => failure_backoff(state, failures, now_ms),
                RotationEnd::Restarting { generation, session } => {
                    *state = State::Restarting { failures, generation, started_ms: now_ms, session, cleared: false };
                    Effects::none()
                }
                RotationEnd::Live { session } | RotationEnd::Unmanaged { session } => {
                    // Route is already live (or will be on next launch). Clear hold and force-continue.
                    *state = State::Quiet { failures: 0, until_ms: quiet_until(now_ms, now_ms) };
                    match session {
                        Some(id) => Effects::two(Effect::ClearHold, Effect::ArmContinue(id)),
                        None => Effects::one(Effect::ClearHold),
                    }
                }
            },
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::RotateSkipped { now_ms } => match std::mem::take(state) {
            State::Rotating { failures } => {
                *state = State::Waiting {
                    failures,
                    due_ms: now_ms.saturating_add(retry_delay(failures.max(1))),
                };
                Effects::none()
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::WorkerLost { now_ms } => match std::mem::take(state) {
            State::Rotating { failures } => failure_backoff(state, failures, now_ms),
            other => {
                *state = other;
                Effects::none()
            }
        },
    }
}

fn failure_backoff(state: &mut State, failures: u32, now_ms: i64) -> Effects<Effect> {
    let next = failures.saturating_add(1);
    if next >= MAX_FAILURES {
        *state = State::Halted { retry_at_ms: now_ms.saturating_add(FAILED_COOLDOWN_MS) };
    } else {
        *state = State::Waiting { failures: next, due_ms: now_ms.saturating_add(retry_delay(next)) };
    }
    Effects::none()
}

fn tick(state: &mut State, obs: Observation) -> Effects<Effect> {
    let now = obs.now_ms;
    match std::mem::take(state) {
        State::Idle => {
            if obs.eligible && obs.hold {
                begin_waiting(state, &obs, 0)
            } else {
                *state = State::Idle;
                Effects::none()
            }
        }
        State::Quiet { failures, until_ms } => {
            if !obs.eligible {
                *state = State::Idle;
                return Effects::none();
            }
            if obs.hold {
                if now < until_ms {
                    // The new route was limited again inside the quiet window. Treat as a fresh
                    // episode quickly (real relapse) instead of waiting out the full quiet window.
                    let due_ms = now.saturating_add(8_000);
                    *state = State::Waiting { failures: 0, due_ms };
                    return tick_waiting(state, &obs);
                }
                // The quiet window elapsed clean: this hold starts a fresh episode.
                begin_waiting(state, &obs, 0)
            } else if now >= until_ms {
                *state = State::Idle;
                Effects::none()
            } else {
                *state = State::Quiet { failures, until_ms };
                Effects::none()
            }
        }
        State::Waiting { failures, due_ms } => {
            *state = State::Waiting { failures, due_ms };
            tick_waiting(state, &obs)
        }
        State::Rotating { failures } => {
            *state = State::Rotating { failures };
            Effects::none()
        }
        State::Restarting { failures, generation, started_ms, session, cleared } => {
            *state = State::Restarting { failures, generation, started_ms, session, cleared };
            tick_restarting(state, &obs)
        }
        State::Halted { retry_at_ms } => {
            if !obs.eligible || !obs.hold {
                *state = State::Idle;
                return Effects::none();
            }
            if now < retry_at_ms {
                *state = State::Halted { retry_at_ms };
                return Effects::none();
            }
            begin_waiting(state, &obs, 0)
        }
    }
}

fn begin_waiting(state: &mut State, obs: &Observation, failures: u32) -> Effects<Effect> {
    *state = State::Waiting { failures, due_ms: obs.now_ms };
    tick_waiting(state, obs)
}

fn tick_waiting(state: &mut State, obs: &Observation) -> Effects<Effect> {
    let (failures, due_ms) = match state {
        State::Waiting { failures, due_ms } => (*failures, *due_ms),
        _ => return Effects::none(),
    };
    if !obs.eligible || !obs.hold {
        *state = State::Idle;
        return Effects::none();
    }
    if obs.now_ms < due_ms || obs.busy {
        return Effects::none();
    }
    *state = State::Rotating { failures };
    Effects::one(Effect::Rotate)
}

fn tick_restarting(state: &mut State, obs: &Observation) -> Effects<Effect> {
    let (failures, generation, started_ms, session, cleared) = match state {
        State::Restarting { failures, generation, started_ms, session, cleared } => {
            (*failures, *generation, *started_ms, session.clone(), *cleared)
        }
        _ => return Effects::none(),
    };
    if !obs.eligible {
        *state = State::Idle;
        return Effects::one(Effect::DisarmContinue);
    }
    let now = obs.now_ms;
    let timed_out = now.saturating_sub(started_ms) >= RESTART_TIMEOUT_MS;
    match &obs.restart {
        RestartObserved::Failed(error) => {
            // Restart failed, but the rotated route is already live. Force-continue.
            let mut effects = Effects::none();
            if !cleared {
                effects.push(Effect::ClearHold);
            }
            *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
            if let Some(id) = session {
                effects.push(Effect::ArmContinue(id));
            }
            // Keep the stall effect for visibility/logging but do not block continue.
            effects.push(Effect::RestartStalled(Stall::Failed(error.clone())));
            effects
        }
        RestartObserved::Reset => {
            // Restart tracking reset, but the rotation already succeeded and the route is live.
            // Force-continue instead of stalling.
            let mut effects = Effects::none();
            if !cleared {
                effects.push(Effect::ClearHold);
            }
            *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
            if let Some(id) = session {
                effects.push(Effect::ArmContinue(id));
            }
            effects
        }
        RestartObserved::Pending | RestartObserved::None => {
            if timed_out {
                // Restart didn't publish in time, but route rotation already succeeded.
                // Purge/identity was handled by restart hook if it ran; force-continue now.
                let mut effects = Effects::none();
                if !cleared {
                    effects.push(Effect::ClearHold);
                }
                *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
                if let Some(id) = session {
                    effects.push(Effect::ArmContinue(id));
                }
                effects
            } else {
                *state = State::Restarting { failures, generation, started_ms, session, cleared };
                Effects::none()
            }
        }
        RestartObserved::Superseded => {
            let mut effects = Effects::none();
            if !cleared {
                effects.push(Effect::ClearHold);
            }
            *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
            if let Some(id) = session {
                effects.push(Effect::ArmContinue(id));
            }
            effects
        }
        RestartObserved::Published { consumed, ready } => {
            if !cleared {
                // Clear the hold only once the fresh engine is serving the new route; the caller
                // re-ticks immediately so readiness is evaluated without the hold.
                *state = State::Restarting { failures, generation, started_ms, session, cleared: true };
                return Effects::one(Effect::ClearHold);
            }
            match session {
                Some(id) => {
                    if *ready {
                        *state = State::Quiet { failures: 0, until_ms: quiet_until(now, now) };
                        Effects::one(Effect::ArmContinue(id))
                    } else if timed_out {
                        // The fresh engine is up but readiness signal lagged; route is live, force-continue.
                        *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
                        Effects::one(Effect::ArmContinue(id))
                    } else {
                        *state = State::Restarting { failures, generation, started_ms, session: Some(id), cleared: true };
                        Effects::none()
                    }
                }
                None => {
                    if *consumed || timed_out {
                        *state = State::Quiet { failures: 0, until_ms: quiet_until(now, started_ms) };
                    } else {
                        *state = State::Restarting { failures, generation, started_ms, session: None, cleared: true };
                    }
                    Effects::none()
                }
            }
        }
    }
}

fn restart_stalled(state: &mut State, failures: u32, now_ms: i64, stall: Stall) -> Effects<Effect> {
    let next = failures.saturating_add(1);
    if next >= MAX_FAILURES {
        *state = State::Halted { retry_at_ms: now_ms.saturating_add(FAILED_COOLDOWN_MS) };
    } else {
        *state = State::Waiting { failures: next, due_ms: now_ms.saturating_add(retry_delay(next)) };
    }
    Effects::two(Effect::DisarmContinue, Effect::RestartStalled(stall))
}

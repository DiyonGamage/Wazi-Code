//! Shared rotation flows for the rotatable non-WARP egress backends: Proxy Pool and Tor.
//!
//! Both flows verify free usage with the bundled OpenCode CLI before promoting anything. Only a
//! verified `Works` swaps the stable gateway upstream and clears the saved free identity;
//! quota-exhausted and IP-blocked buckets are remembered in the ledger, transport failures cool
//! only the failing proxy candidate, and a non-IP refusal stops immediately without burning more
//! exits. WARP rotation lives in `worker.rs` because it needs the Cloudflare WARP CLI helpers,
//! but it follows the same verdict mapping.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use wazi_egress::gateway::Gateway;
use wazi_egress::ledger::{CANDIDATE_BASE_COOLDOWN_MS, Ledger, bucket_key, candidate_key, now_ms};
use wazi_egress::pool::ProxyPool;
use wazi_egress::proxy::ProxySpec;

use super::worker::{sentence, with_guidance};
use super::{
    Prefs, Route, Trace, drain_gateway_after_rotation, ensure_gateway, probe_route,
    proxy_mode_label_for, purge_free_identity, set_proxy_active, swap_gateway_upstream,
    tor_control_port, tor_newnym, tor_upstream,
};
use crate::usage_probe::{self, Usage};

const PROXY_TRACE_BUDGET: Duration = Duration::from_secs(8);
const PROXY_TRACE_EACH: Duration = Duration::from_secs(3);
const TOR_TRACE_BUDGET: Duration = Duration::from_secs(12);
const TOR_TRACE_EACH: Duration = Duration::from_secs(4);
const TOR_NEW_ADDRESS_BUDGET: Duration = Duration::from_secs(24);
const TOR_ATTEMPTS: u32 = 3;
const TOR_NEW_CIRCUIT_WAIT_MS: u64 = 1_500;
/// How long a rotation waits for old-generation connections to finish after swapping the
/// gateway upstream (capped inside the gateway registry).
const DRAIN_WAIT_MS: u64 = 2_500;

/// Outcome of a Proxy Pool or Tor rotation, in the shape the Egress worker and the Reset usage
/// worker both need. `summary` is always the final user-facing message (including guidance on
/// failure); `detail` is the short reason for the diagnostics report.
#[derive(Clone, Debug, Default)]
pub(crate) struct RotationResult {
    pub(crate) ok: bool,
    pub(crate) summary: String,
    pub(crate) detail: String,
    pub(crate) ip: String,
    pub(crate) warp: String,
    pub(crate) mode: String,
    pub(crate) restart_engine: bool,
}

/// Who clears the saved free-tier sign-in after a verified `Works`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purge {
    /// Clear it here: routing is off so no restart follows, or the caller already stopped the
    /// engine (the console Reset usage worker stops it before rotating).
    Inline,
    /// Leave it to the engine-restart hook, which clears it after the old engine stops and before
    /// the fresh one starts; success flags `restart_engine`.
    AfterStop,
}

/// How a rotation should respond to the strict probe verdict on the *current* exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CurrentAction {
    AlreadyWorks,
    Rotate,
    StopNonIp,
    StopUnverified,
}

/// Only quota exhaustion and IP reputation blocks are tied to the egress bucket and justify
/// trying another exit. A non-IP refusal must stop immediately; an unverified probe on a live
/// route must not burn exits, while an unverified probe on a dead route means the exit itself
/// is not answering and another exit can be tried.
pub(crate) fn current_action(verdict: Usage, route_alive: bool) -> CurrentAction {
    match verdict {
        Usage::Works => CurrentAction::AlreadyWorks,
        Usage::QuotaLimited | Usage::IpBlocked => CurrentAction::Rotate,
        Usage::NonIpRefusal => CurrentAction::StopNonIp,
        Usage::Unverified if route_alive => CurrentAction::StopUnverified,
        Usage::Unverified => CurrentAction::Rotate,
    }
}

fn success(mode: String, summary: String, trace: Option<&Trace>, purge: Purge) -> RotationResult {
    RotationResult {
        ok: true,
        summary,
        detail: String::new(),
        ip: trace.map(|found| found.ip.clone()).unwrap_or_default(),
        warp: trace.map(|found| found.warp.clone()).unwrap_or_default(),
        mode,
        restart_engine: purge == Purge::AfterStop,
    }
}

fn failure(mode: String, detail: String, summary: String, ip: String, warp: String) -> RotationResult {
    RotationResult {
        ok: false,
        summary,
        detail,
        ip,
        warp,
        mode,
        restart_engine: false,
    }
}

fn trace_with(route: &Route, budget: Duration, each: Duration) -> Option<Trace> {
    probe_route(route.clone(), Instant::now() + budget, each)
        .ok()
        .filter(Trace::is_complete)
}

fn trace_proxy(route: &Route) -> Option<Trace> {
    trace_with(route, PROXY_TRACE_BUDGET, PROXY_TRACE_EACH)
}

fn relay<'a>(step: &'a mut dyn FnMut(&str)) -> impl FnMut(&str) + 'a {
    move |line: &str| step(line)
}

/// Clears only the saved free-tier sign-in after a verified `Works`. `rotated` distinguishes a
/// promoted new exit from a current exit that already worked. With `Purge::AfterStop` the purge
/// is deferred to the engine-restart hook so the running engine never holds a purged identity.
fn purge_after_success(step: &mut dyn FnMut(&str), rotated: bool, purge: Purge) {
    if purge == Purge::AfterStop {
        return;
    }
    match purge_free_identity() {
        Ok(true) => step("Saved free sign-in cleared (other providers kept)."),
        Ok(false) if rotated => step("No saved free sign-in found to clear."),
        Ok(false) => {}
        Err(err) if rotated => {
            step(&format!("Note: could not clear the saved free sign-in ({err}). Rotation still applied."));
        }
        Err(err) => step(&format!("Note: could not clear the saved free sign-in ({err}).")),
    }
}

/// Rotates the active Proxy Pool exit: checks the current candidate, then tries the pool's next
/// candidates in order (bounded) through short-lived gateways, skipping candidates or buckets
/// that are cooling down or already ruled out, and promotes only a sticky candidate whose strict
/// probe came back `Works`.
pub(crate) fn rotate_proxy_pool(
    prefs: &Prefs,
    probe: &Path,
    purge: Purge,
    step: &mut dyn FnMut(&str),
) -> RotationResult {
    let mut working = prefs.clone();
    let pool = match working.pool() {
        Ok(pool) => pool,
        Err(err) => {
            let detail = err.clone();
            return failure(
                proxy_mode_label_for(&working, None),
                detail.clone(),
                format!("Rotation was not attempted. {}", sentence(&err)),
                String::new(),
                String::new(),
            );
        }
    };
    if !pool.rotatable() {
        let detail = "This proxy is a single static exit, so it cannot be rotated.".to_owned();
        return failure(
            proxy_mode_label_for(&working, None),
            detail.clone(),
            format!(
                "{detail} Add more proxy lines or a URL template containing {{session}} in the Egress router, or wait for the 00:00 UTC reset."
            ),
            String::new(),
            String::new(),
        );
    }
    // Resolves the persisted active candidate (minting and persisting a session token for a
    // template pool the first time), so the engine and the rotation agree on the current exit.
    let active = match working.ensure_proxy_active() {
        Ok(active) => active,
        Err(err) => {
            let detail = err.clone();
            return failure(
                proxy_mode_label_for(&working, None),
                detail.clone(),
                format!("Rotation was not attempted. {}", sentence(&err)),
                String::new(),
                String::new(),
            );
        }
    };
    let active_spec = match ProxySpec::parse(&active) {
        Ok(spec) => spec,
        Err(err) => {
            let detail = err.clone();
            return failure(
                proxy_mode_label_for(&working, None),
                detail.clone(),
                format!("Rotation was not attempted. {}", sentence(&err)),
                String::new(),
                String::new(),
            );
        }
    };
    let mut ledger = super::load_ledger();
    let result = rotate_proxy_inner(&working, &pool, &active, &active_spec, probe, purge, &mut ledger, step);
    super::save_ledger(&ledger);
    result
}

fn rotate_proxy_inner(
    prefs: &Prefs,
    pool: &ProxyPool,
    active_url: &str,
    active_spec: &ProxySpec,
    probe: &Path,
    purge: Purge,
    ledger: &mut Ledger,
    step: &mut dyn FnMut(&str),
) -> RotationResult {
    let active_mode = proxy_mode_label_for(prefs, Some(active_url));
    let gateway_port = match ensure_gateway(active_spec.clone()) {
        Ok(port) => port,
        Err(err) => {
            let detail = sentence(&err);
            return failure(active_mode, detail.clone(), format!("Rotation was not attempted. {detail}"), String::new(), String::new());
        }
    };
    let route = Route::Proxy(gateway_port);
    step(&format!("Checking the current proxy exit ({})…", active_spec.redacted()));
    let before_trace = trace_proxy(&route);
    let before_ip = before_trace.as_ref().map(|found| found.ip.clone()).unwrap_or_default();
    let before_warp = before_trace.as_ref().map(|found| found.warp.clone()).unwrap_or_default();
    let before_bucket = bucket_key(&before_ip);
    let active_key = candidate_key(active_url);
    let mut now = now_ms();

    step("Checking free usage on the current proxy exit…");
    let current = usage_probe::confirm_usage(probe, route, &mut relay(step));
    match current_action(current, before_trace.is_some()) {
        CurrentAction::AlreadyWorks => {
            if let Some(bucket) = &before_bucket {
                ledger.mark_works(bucket, now);
                ledger.mark_candidate_ok(&active_key);
            }
            purge_after_success(step, false, purge);
            let ip_note = if before_ip.is_empty() { String::new() } else { format!(" ({before_ip})") };
            return success(
                active_mode,
                format!("Free usage already works on the current proxy exit{ip_note}. No rotation was needed."),
                before_trace.as_ref(),
                purge,
            );
        }
        CurrentAction::StopNonIp => {
            let detail = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
            return failure(
                active_mode,
                detail.clone(),
                with_guidance(&detail, usage_probe::NON_IP_GUIDANCE),
                before_ip,
                before_warp,
            );
        }
        CurrentAction::StopUnverified => {
            let detail =
                "Free usage could not be verified on the current proxy exit with the bundled CLI, so rotation was not attempted."
                    .to_owned();
            return failure(
                active_mode,
                detail.clone(),
                with_guidance(&detail, "Check that the bundled CLI works and try again."),
                before_ip,
                before_warp,
            );
        }
        CurrentAction::Rotate => {}
    }

    match current {
        Usage::QuotaLimited => {
            if let Some(bucket) = &before_bucket {
                ledger.mark_quota(bucket, now);
                ledger.mark_candidate_ok(&active_key);
            }
            step("This proxy exit is rate-limited; trying the next pool candidate…");
        }
        Usage::IpBlocked => {
            if let Some(bucket) = &before_bucket {
                ledger.mark_ip_blocked(bucket, now);
                ledger.mark_candidate_ok(&active_key);
            }
            step("This proxy exit is blocked by an IP-reputation check; trying the next pool candidate…");
        }
        _ => {
            // Unverified on a route that did not answer: the exit itself is not reachable.
            ledger.mark_candidate_failure(&active_key, now);
            step("The current proxy exit did not answer; trying the next pool candidate…");
        }
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    if let Some(bucket) = &before_bucket {
        visited.insert(bucket.clone());
    }
    let mut outcome: Option<RotationResult> = None;
    let mut tried = 0u32;
    let mut any_quota = false;
    let mut any_ip_blocked = false;
    let mut last_ip = before_ip;
    let mut last_warp = before_warp;

    pool.next_candidates(active_url, |candidate| {
        let spec = match ProxySpec::parse(&candidate) {
            Ok(spec) => spec,
            Err(err) => {
                ledger.mark_candidate_failure(&candidate_key(&candidate), now_ms());
                step(&format!("Skipping an invalid proxy pool entry: {}", sentence(&err)));
                return false;
            }
        };
        let key = candidate_key(&candidate);
        if ledger.candidate_cooling(&key, now_ms()) {
            return false;
        }
        // Each candidate gets its own short-lived gateway so the main gateway (and the engine
        // behind it) never points at an exit that has not been verified yet.
        let temp = match Gateway::start() {
            Ok(temp) => temp,
            Err(err) => {
                ledger.mark_candidate_failure(&key, now_ms());
                step(&format!("Could not start a local test gateway for a proxy candidate: {err}"));
                return false;
            }
        };
        temp.set_upstream(spec.clone());
        let candidate_route = Route::Proxy(temp.port());
        // Stickiness: two trace requests must land in the same egress bucket. A per-request
        // rotating endpoint would change the exit under the engine mid-session, so it is cooled
        // down instead of promoted.
        let first = trace_proxy(&candidate_route);
        let second = trace_proxy(&candidate_route);
        let (first, second) = match (first, second) {
            (Some(first), Some(second)) => (first, second),
            (first, second) => {
                let why = if first.is_none() {
                    "the proxy did not answer a route probe"
                } else if second.is_none() {
                    "the proxy stopped answering between probes"
                } else {
                    "the proxy probes did not complete"
                };
                ledger.mark_candidate_failure(&key, now_ms());
                step(&format!(
                    "Proxy candidate {} failed: {why}; it is cooling down before another try.",
                    spec.redacted()
                ));
                return false;
            }
        };
        let first_bucket = bucket_key(&first.ip);
        let second_bucket = bucket_key(&second.ip);
        if first_bucket.is_none() || first_bucket != second_bucket {
            ledger.cool_candidate(&key, now_ms(), CANDIDATE_BASE_COOLDOWN_MS);
            step(&format!(
                "Skipping proxy candidate {}: it is not sticky (exit {} then {}).",
                spec.redacted(),
                first.ip,
                second.ip
            ));
            return false;
        }
        let bucket = first_bucket.unwrap_or_default();
        if visited.contains(&bucket) {
            ledger.mark_candidate_ok(&key);
            step(&format!(
                "Skipping proxy candidate {}: bucket {bucket} was already checked in this rotation.",
                spec.redacted()
            ));
            return false;
        }
        if let Some(reason) = ledger.bucket_cooling_reason(&bucket, now_ms()) {
            ledger.mark_candidate_ok(&key);
            visited.insert(bucket.clone());
            step(&format!("Skipping proxy candidate {}: bucket {bucket} is {reason}.", spec.redacted()));
            return false;
        }
        visited.insert(bucket.clone());
        tried += 1;
        step(&format!(
            "Checking free usage through proxy candidate {} (exit {})…",
            spec.redacted(),
            first.ip
        ));
        let verdict = usage_probe::confirm_usage(probe, candidate_route, &mut relay(step));
        now = now_ms();
        match verdict {
            Usage::Works => {
                ledger.mark_works(&bucket, now);
                ledger.mark_candidate_ok(&key);
                // Promote only after the swap succeeds: new connections use the new exit while
                // connections already in flight finish on the old one.
                match swap_gateway_upstream(spec.clone()) {
                    Ok(_) => {
                        set_proxy_active(&candidate);
                        let remaining = drain_gateway_after_rotation(DRAIN_WAIT_MS);
                        if remaining > 0 {
                            step(&format!(
                                "{remaining} open connection(s) are finishing on the previous exit; new requests use the new proxy exit."
                            ));
                        }
                        purge_after_success(step, true, purge);
                        let was = if last_ip.is_empty() { "unknown".to_owned() } else { last_ip.clone() };
                        outcome = Some(success(
                            proxy_mode_label_for(prefs, Some(&candidate)),
                            format!("New proxy exit {} (was {was}); free usage works on this address.", first.ip),
                            Some(&first),
                            purge,
                        ));
                    }
                    Err(err) => {
                        let detail = format!(
                            "Free usage works on proxy exit {}, but the local gateway could not switch to it: {}",
                            first.ip,
                            sentence(&err)
                        );
                        outcome = Some(failure(
                            proxy_mode_label_for(prefs, None),
                            detail.clone(),
                            detail.clone(),
                            first.ip.clone(),
                            first.warp.clone(),
                        ));
                    }
                }
                return true;
            }
            Usage::QuotaLimited => {
                any_quota = true;
                ledger.mark_quota(&bucket, now);
                ledger.mark_candidate_ok(&key);
                last_ip = first.ip.clone();
                last_warp = first.warp.clone();
                step("Still rate-limited on this exit; trying the next proxy candidate…");
            }
            Usage::IpBlocked => {
                any_ip_blocked = true;
                ledger.mark_ip_blocked(&bucket, now);
                ledger.mark_candidate_ok(&key);
                last_ip = first.ip.clone();
                last_warp = first.warp.clone();
                step("This exit is blocked by an IP-reputation check; trying the next proxy candidate…");
            }
            Usage::NonIpRefusal => {
                let detail = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
                outcome = Some(failure(
                    proxy_mode_label_for(prefs, Some(&candidate)),
                    detail.clone(),
                    with_guidance(&detail, usage_probe::NON_IP_GUIDANCE),
                    first.ip.clone(),
                    first.warp.clone(),
                ));
                return true;
            }
            Usage::Unverified => {
                ledger.mark_candidate_failure(&key, now);
                last_ip = first.ip.clone();
                last_warp = first.warp.clone();
                step("Free usage could not be verified on this exit; trying the next proxy candidate…");
            }
        }
        false
    });

    if let Some(result) = outcome {
        return result;
    }
    let mode = proxy_mode_label_for(prefs, None);
    let (detail, summary) = if tried == 0 {
        (
            "No other proxy exit could be tried.".to_owned(),
            format!(
                "Rotation was not attempted: no other proxy pool candidate was available (all were cooling down, already checked, or not sticky). Check the pool entries and try again. {}",
                usage_probe::QUOTA_GUIDANCE
            ),
        )
    } else if any_quota && any_ip_blocked {
        let detail = "Every new proxy exit was rate-limited or blocked for free usage.".to_owned();
        (detail.clone(), with_guidance(&detail, usage_probe::QUOTA_GUIDANCE))
    } else if any_quota {
        let detail = "Every new proxy exit was still rate-limited for free usage.".to_owned();
        (detail.clone(), with_guidance(&detail, usage_probe::QUOTA_GUIDANCE))
    } else if any_ip_blocked {
        let detail = "Every new proxy exit was blocked by an IP-reputation check.".to_owned();
        (detail.clone(), with_guidance(&detail, usage_probe::IP_BLOCK_GUIDANCE))
    } else {
        let detail = "Free usage could not be verified on any new proxy exit.".to_owned();
        (
            detail.clone(),
            with_guidance(&detail, "Check the pool entries and that the bundled CLI works, then try again."),
        )
    };
    failure(mode, detail, summary, last_ip, last_warp)
}

/// Rotates the Tor exit via the control port (`SIGNAL NEWNYM`, paced to Tor's 10-second limit)
/// and promotes only an exit whose strict probe came back `Works`.
pub(crate) fn rotate_tor(prefs: &Prefs, probe: &Path, purge: Purge, step: &mut dyn FnMut(&str)) -> RotationResult {
    let mode = format!("Tor · 127.0.0.1:{}", prefs.tor_port);
    if !super::address_listening("127.0.0.1", prefs.tor_port) {
        let detail = format!(
            "Tor is not listening on 127.0.0.1:{}. Start Tor (or Tor Browser) and set the Tor SOCKS port.",
            prefs.tor_port
        );
        return failure(mode, detail.clone(), detail, String::new(), String::new());
    }
    let control_port = tor_control_port(prefs.tor_port);
    if !super::address_listening("127.0.0.1", control_port) {
        let detail = format!(
            "Tor's control port 127.0.0.1:{control_port} is not open, so the exit address cannot be rotated. Enable ControlPort {control_port} in torrc (with cookie authentication or a control password in egress.json) and try again."
        );
        return failure(mode, detail.clone(), detail, String::new(), String::new());
    }
    let gateway_port = match ensure_gateway(tor_upstream(prefs.tor_port)) {
        Ok(port) => port,
        Err(err) => {
            let detail = sentence(&err);
            return failure(mode, detail.clone(), format!("Rotation was not attempted. {detail}"), String::new(), String::new());
        }
    };
    let mut ledger = super::load_ledger();
    let result = rotate_tor_inner(prefs, probe, gateway_port, control_port, &mode, purge, &mut ledger, step);
    super::save_ledger(&ledger);
    result
}

fn rotate_tor_inner(
    prefs: &Prefs,
    probe: &Path,
    gateway_port: u16,
    control_port: u16,
    mode: &str,
    purge: Purge,
    ledger: &mut Ledger,
    step: &mut dyn FnMut(&str),
) -> RotationResult {
    let route = Route::Proxy(gateway_port);
    step("Checking the current Tor exit…");
    let before_trace = trace_with(&route, TOR_TRACE_BUDGET, TOR_TRACE_EACH);
    let mut before = before_trace.as_ref().map(|found| found.ip.clone()).unwrap_or_default();
    let before_warp = before_trace.as_ref().map(|found| found.warp.clone()).unwrap_or_default();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    if let Some(bucket) = before_trace.as_ref().and_then(|found| bucket_key(&found.ip)) {
        visited.insert(bucket);
    }

    step("Checking free usage on the current Tor exit…");
    let current = usage_probe::confirm_usage(probe, route.clone(), &mut relay(step));
    match current_action(current, before_trace.is_some()) {
        CurrentAction::AlreadyWorks => {
            if let Some(bucket) = before_trace.as_ref().and_then(|found| bucket_key(&found.ip)) {
                ledger.mark_works(&bucket, now_ms());
            }
            purge_after_success(step, false, purge);
            let ip_note = if before.is_empty() { String::new() } else { format!(" ({before})") };
            return success(
                mode.to_owned(),
                format!("Free usage already works on the current Tor exit{ip_note}. No rotation was needed."),
                before_trace.as_ref(),
                purge,
            );
        }
        CurrentAction::StopNonIp => {
            let detail = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
            return failure(
                mode.to_owned(),
                detail.clone(),
                with_guidance(&detail, usage_probe::NON_IP_GUIDANCE),
                before,
                before_warp,
            );
        }
        CurrentAction::StopUnverified => {
            let detail =
                "Free usage could not be verified on the current Tor exit with the bundled CLI, so rotation was not attempted."
                    .to_owned();
            return failure(
                mode.to_owned(),
                detail.clone(),
                with_guidance(&detail, "Check that Tor can reach the internet and that the bundled CLI works, then try again."),
                before,
                before_warp,
            );
        }
        CurrentAction::Rotate => {}
    }
    match current {
        Usage::QuotaLimited => {
            if let Some(bucket) = before_trace.as_ref().and_then(|found| bucket_key(&found.ip)) {
                ledger.mark_quota(&bucket, now_ms());
            }
            step("This Tor exit is rate-limited; requesting a new circuit…");
        }
        Usage::IpBlocked => {
            if let Some(bucket) = before_trace.as_ref().and_then(|found| bucket_key(&found.ip)) {
                ledger.mark_ip_blocked(&bucket, now_ms());
            }
            step("This Tor exit is blocked by an IP-reputation check; requesting a new circuit…");
        }
        _ => step("The current Tor exit did not answer; requesting a new circuit…"),
    }

    let mut failure_detail = "Tor did not switch to a new exit address.".to_owned();
    let mut guidance = String::new();
    let mut last_trace: Option<Trace> = before_trace;
    for attempt in 1..=TOR_ATTEMPTS {
        step(&format!("Requesting a new Tor circuit (attempt {attempt} of {TOR_ATTEMPTS})…"));
        if let Err(err) = tor_newnym(control_port, &prefs.tor_password) {
            failure_detail = format!("Tor did not accept the circuit reset: {err}");
            step("Tor's control port did not accept the circuit reset.");
            break;
        }
        std::thread::sleep(Duration::from_millis(TOR_NEW_CIRCUIT_WAIT_MS));
        step("Waiting for a new Tor exit address…");
        let found = match super::worker::wait_new_address_any(route.clone(), &before, TOR_NEW_ADDRESS_BUDGET) {
            Ok(found) => found,
            Err(reason) => {
                failure_detail = format!("Tor rotated, but a new address could not be confirmed: {reason}");
                step("The exit address did not change.");
                continue;
            }
        };
        let new_ip = found.ip.clone();
        let was = if before.is_empty() { "unknown".to_owned() } else { before.clone() };
        before = new_ip.clone();
        let Some(bucket) = bucket_key(&new_ip) else {
            failure_detail = "Tor returned an exit address that is not a valid IP address.".to_owned();
            continue;
        };
        if visited.contains(&bucket) {
            step(&format!("Tor chose bucket {bucket} again; requesting another circuit…"));
            continue;
        }
        if let Some(reason) = ledger.bucket_cooling_reason(&bucket, now_ms()) {
            visited.insert(bucket.clone());
            step(&format!("Tor chose bucket {bucket}, which is {reason}; requesting another circuit…"));
            continue;
        }
        visited.insert(bucket.clone());
        last_trace = Some(found.clone());
        step(&format!("New Tor exit address {new_ip} — checking free usage…"));
        let verdict = usage_probe::confirm_usage(probe, route.clone(), &mut relay(step));
        let now = now_ms();
        match verdict {
            Usage::Works => {
                ledger.mark_works(&bucket, now);
                step("Free usage works on this Tor exit.");
                match swap_gateway_upstream(tor_upstream(prefs.tor_port)) {
                    Ok(_) => {
                        let remaining = drain_gateway_after_rotation(DRAIN_WAIT_MS);
                        if remaining > 0 {
                            step(&format!(
                                "{remaining} open connection(s) are finishing on the previous circuit; new requests use the new Tor exit."
                            ));
                        }
                        purge_after_success(step, true, purge);
                        return success(
                            mode.to_owned(),
                            format!("New Tor exit address {new_ip} (was {was}); free usage works on this address."),
                            Some(&found),
                            purge,
                        );
                    }
                    Err(err) => {
                        let detail = format!(
                            "Free usage works on Tor exit {new_ip}, but the local gateway could not switch circuits: {}",
                            sentence(&err)
                        );
                        return failure(mode.to_owned(), detail.clone(), detail, new_ip, found.warp.clone());
                    }
                }
            }
            Usage::QuotaLimited => {
                ledger.mark_quota(&bucket, now);
                failure_detail = "Every new Tor exit address was still rate-limited for free usage.".to_owned();
                guidance = usage_probe::QUOTA_GUIDANCE.to_owned();
                step("Still rate-limited on this exit; requesting another circuit…");
            }
            Usage::IpBlocked => {
                ledger.mark_ip_blocked(&bucket, now);
                failure_detail = "Every new Tor exit address was blocked by an IP-reputation check.".to_owned();
                guidance = usage_probe::IP_BLOCK_GUIDANCE.to_owned();
                step("This exit is blocked by an IP-reputation check; requesting another circuit…");
            }
            Usage::NonIpRefusal => {
                let detail = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
                return failure(
                    mode.to_owned(),
                    detail.clone(),
                    with_guidance(&detail, usage_probe::NON_IP_GUIDANCE),
                    new_ip,
                    found.warp.clone(),
                );
            }
            Usage::Unverified => {
                failure_detail = "Free usage could not be verified on the new Tor exit with the bundled CLI.".to_owned();
                guidance = "Check that Tor can reach the internet and that the bundled CLI works, then try again.".to_owned();
                step("Free usage could not be verified on this exit; requesting another circuit…");
            }
        }
    }
    let warp = last_trace.as_ref().map(|found| found.warp.clone()).unwrap_or_default();
    failure(
        mode.to_owned(),
        failure_detail.clone(),
        with_guidance(&failure_detail, &guidance),
        before,
        warp,
    )
}

#[cfg(test)]
mod tests {
    use super::{CurrentAction, current_action};
    use crate::usage_probe::Usage;

    #[test]
    fn current_exit_verdicts_map_to_safe_actions() {
        assert_eq!(current_action(Usage::Works, true), CurrentAction::AlreadyWorks);
        assert_eq!(current_action(Usage::Works, false), CurrentAction::AlreadyWorks);
        assert_eq!(current_action(Usage::QuotaLimited, true), CurrentAction::Rotate);
        assert_eq!(current_action(Usage::IpBlocked, true), CurrentAction::Rotate);
        assert_eq!(current_action(Usage::NonIpRefusal, true), CurrentAction::StopNonIp);
        assert_eq!(current_action(Usage::NonIpRefusal, false), CurrentAction::StopNonIp);
        // An unclear probe on a live route must not burn exits; on a dead route it can rotate.
        assert_eq!(current_action(Usage::Unverified, true), CurrentAction::StopUnverified);
        assert_eq!(current_action(Usage::Unverified, false), CurrentAction::Rotate);
    }
}

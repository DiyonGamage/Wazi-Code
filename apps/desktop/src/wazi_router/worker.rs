use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use wazi_egress::ledger::{bucket_key, candidate_key, now_ms as ledger_now_ms};
use wazi_egress::proxy::ProxySpec;

use super::{
    Backend, CurrentAction, Job, Msg, Outcome, Prefs, Purge, Report, RotationResult, current_action,
};

use crate::usage_probe::{self, Usage};

#[cfg(windows)]
const GA_URL: &str = "https://downloads.cloudflareclient.com/v1/download/windows/ga";
#[cfg(windows)]
const MSI_NAME: &str = "wazi-cloudflare-warp.msi";
const TRACE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
/// Longest single transport may take during one route probe round.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Shown when WARP is connected at the service level but its tunnel is not carrying traffic.
pub(crate) const WARP_TUNNEL_GUIDANCE: &str = "WARP can report Connected while its tunnel is stuck (HTTP 502) or its local proxy port is taken by another program. Repair WARP restarts the Cloudflare WARP service, reapplies Proxy mode, reconnects and verifies a real WARP trace. If it still fails, toggle WARP off and on, check your firewall or VPN, or switch networks (for example a phone hotspot).";

pub(super) fn run_job(job: Job, prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    match job {
        Job::Status => job_status(prefs, step),
        Job::Rotate { .. } => job_rotate(prefs, step),
        Job::Install => job_install(prefs, step),
        Job::Repair => job_repair(prefs, step),
        Job::Enable => job_enable(prefs, step),
        Job::Deactivate { restore_trusted, wireguard } => {
            job_deactivate(&prefs, step, restore_trusted, wireguard)
        }
    }
}

fn fail_outcome(summary: impl Into<String>, report: Option<Report>) -> Outcome {
    Outcome {
        ok: false,
        summary: summary.into(),
        report,
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn step_text(step: &dyn Fn(Msg), line: impl Into<String>) {
    step(Msg::Step(line.into()));
}

fn hidden_command(program: &str) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

fn run_full(program: &str, args: &[&str]) -> (Option<i32>, String, String) {
    match hidden_command(program).args(args).output() {
        Ok(out) => (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (None, String::new(), err.to_string()),
    }
}

fn run(program: &str, args: &[&str]) -> (bool, String) {
    let (code, stdout, stderr) = run_full(program, args);
    (code == Some(0), format!("{stdout}{stderr}"))
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub(crate) fn resolve_cli() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(pf).join("Cloudflare").join("Cloudflare WARP").join("warp-cli.exe"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(PathBuf::from(pf).join("Cloudflare").join("Cloudflare WARP").join("warp-cli.exe"));
        }
        if let Some(la) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(la).join("Cloudflare").join("Cloudflare WARP").join("warp-cli.exe"));
        }
    }
    #[cfg(not(windows))]
    candidates.extend([
        PathBuf::from("/Applications/Cloudflare WARP.app/Contents/Resources/warp-cli"),
        PathBuf::from("/usr/local/bin/warp-cli"),
        PathBuf::from("/opt/homebrew/bin/warp-cli"),
        PathBuf::from("/usr/bin/warp-cli"),
    ]);
    for path in &candidates {
        if path.is_file() {
            return Some(path.clone());
        }
    }
    let finder = if cfg!(windows) { "where" } else { "which" };
    let (ok, out) = run(finder, &["warp-cli"]);
    if ok {
        if let Some(line) = out.lines().map(str::trim).find(|l| !l.is_empty()) {
            let path = PathBuf::from(line);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn warp(cli: &Path, args: &[&str]) -> (bool, String) {
    let mut full: Vec<&str> = vec!["--accept-tos", "--no-ansi"];
    full.extend_from_slice(args);
    run(&cli.to_string_lossy(), &full)
}

fn warp_json(cli: &Path, args: &[&str]) -> Option<Value> {
    let mut full: Vec<&str> = vec!["--accept-tos", "--no-ansi", "-j"];
    full.extend_from_slice(args);
    let (code, stdout, _) = run_full(&cli.to_string_lossy(), &full);
    if code != Some(0) {
        return None;
    }
    let start = stdout.find('{')?;
    serde_json::from_str(&stdout[start..]).ok()
}

pub(crate) fn warp_connected(cli: &Path) -> bool {
    if let Some(status) = warp_json(cli, &["status"]) {
        return status["status"].as_str() == Some("Connected");
    }
    let (_, out) = warp(cli, &["status"]);
    out.contains("Connected") && !out.contains("Disconnected")
}

pub(crate) fn warp_managed(cli: &Path) -> Option<bool> {
    warp_json(cli, &["registration", "show"]).and_then(|v| v["managed"].as_bool())
}

fn warp_registered(cli: &Path) -> bool {
    if let Some(reg) = warp_json(cli, &["registration", "show"]) {
        return reg.get("id").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
            || reg.get("device_id").and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    }
    warp(cli, &["registration", "show"]).0
}

/// How Cloudflare WARP is currently configured to carry traffic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WarpMode {
    /// Local proxy mode, listening on the given loopback port while connected.
    Proxy(u16),
    /// System-wide or DNS-only mode name reported by `warp-cli settings`.
    Other(String),
}

pub(crate) fn warp_mode(cli: &Path) -> Option<WarpMode> {
    let settings = warp_json(cli, &["settings"])?;
    let s = &settings["settings"];
    let mode = s["operation_mode"].as_str().unwrap_or("");
    if mode == "proxy" {
        let port = s["proxy_port"]
            .as_u64()
            .filter(|port| (1..=65535).contains(port))
            .unwrap_or(40000) as u16;
        Some(WarpMode::Proxy(port))
    } else {
        Some(WarpMode::Other(mode.to_owned()))
    }
}

/// WARP "Trusted Networks" switches that auto-disconnect WARP on wired/wireless networks
/// (`warp-cli trusted ethernet|wifi`), read from the settings JSON.
fn trusted_blocked_flags(cli: &Path) -> u8 {
    let Some(settings) = warp_json(cli, &["settings"]) else { return 0 };
    let s = &settings["settings"];
    let mut flags = 0;
    if s["disable_for_ethernet"].as_bool() == Some(true) {
        flags |= super::TRUSTED_ETHERNET;
    }
    if s["disable_for_wifi"].as_bool() == Some(true) {
        flags |= super::TRUSTED_WIFI;
    }
    flags
}

/// Lets WARP stay connected on networks marked as trusted (where WARP would otherwise turn itself
/// off, which breaks wired Ethernet/household routers). Only settings currently blocking are
/// changed; returns a bitmask of what was switched off so it can be restored later.
pub(crate) fn unblock_trusted_warp(cli: &Path) -> u8 {
    let mut changed = 0;
    for (kind, flag) in [("ethernet", super::TRUSTED_ETHERNET), ("wifi", super::TRUSTED_WIFI)] {
        if trusted_blocked_flags(cli) & flag == 0 {
            continue;
        }
        let (ok, _) = warp(cli, &["trusted", kind, "disable"]);
        if ok {
            changed |= flag;
        }
    }
    changed
}

/// Restores WARP trusted-network toggles previously switched off by [`unblock_trusted_warp`].
pub(crate) fn restore_trusted_warp(cli: &Path, mask: u8) {
    for (kind, flag) in [("ethernet", super::TRUSTED_ETHERNET), ("wifi", super::TRUSTED_WIFI)] {
        if mask & flag != 0 {
            let _ = warp(cli, &["trusted", kind, "enable"]);
        }
    }
}

fn configure_proxy(cli: &Path, port: u16) -> Result<(), String> {
    let (mut mode_ok, _) = warp(cli, &["mode", "proxy"]);
    if !mode_ok {
        mode_ok = warp(cli, &["set-mode", "proxy"]).0;
    }
    let port_s = port.to_string();
    let (mut port_ok, _) = warp(cli, &["proxy", "port", &port_s]);
    if !port_ok {
        port_ok = warp(cli, &["set-proxy-port", &port_s]).0;
    }
    let settings = warp_json(cli, &["settings"])
        .ok_or_else(|| "Could not read Cloudflare WARP settings.".to_owned())?;
    let settings = &settings["settings"];
    let mode = settings["operation_mode"].as_str().unwrap_or("");
    let actual_port = settings["proxy_port"].as_u64().unwrap_or(0);
    if mode != "proxy" {
        return Err(if mode_ok {
            format!(
                "Cloudflare WARP is in '{}' mode instead of Proxy mode (it may be locked by your organization).",
                if mode.is_empty() { "unknown" } else { mode }
            )
        } else {
            "Cloudflare WARP could not be switched to Proxy mode (it may be locked by your organization).".into()
        });
    }
    if actual_port != u64::from(port) {
        return Err(if port_ok {
            format!("Cloudflare WARP is listening on port {actual_port}, not {port}.")
        } else {
            format!("Cloudflare WARP did not accept local proxy port {port}.")
        });
    }
    Ok(())
}

/// Applies local proxy mode and port, retrying once after a short pause because the WARP
/// daemon can briefly reject settings right after a fresh registration.
pub(crate) fn configure_proxy_retry(cli: &Path, port: u16) -> Result<(), String> {
    if configure_proxy(cli, port).is_err() {
        sleep_ms(1_200);
        configure_proxy(cli, port)?;
    }
    Ok(())
}

fn curl_program() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

/// A complete trace reply: the address Cloudflare saw and its WARP verdict (`on`, `off`, `plus`, …).
#[derive(Clone, Debug, Default)]
pub(crate) struct Trace {
    pub(crate) ip: String,
    pub(crate) warp: String,
}

impl Trace {
    pub(crate) fn is_warp(&self) -> bool {
        trace_ok(&self.ip, &self.warp)
    }

    /// Any complete Cloudflare trace: the probe reached the internet and Cloudflare answered.
    pub(crate) fn is_complete(&self) -> bool {
        !self.ip.is_empty() && !self.warp.is_empty()
    }
}

fn trace_ok(ip: &str, warp: &str) -> bool {
    !ip.is_empty() && !warp.is_empty() && !warp.eq_ignore_ascii_case("off")
}

fn parse_trace(body: &str) -> (String, String) {
    let mut ip = String::new();
    let mut warp = String::new();
    for line in body.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("ip=") {
            ip = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("warp=") {
            warp = value.trim().to_owned();
        }
    }
    (ip, warp)
}

fn brief(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= 180 {
        joined
    } else {
        format!("{}…", joined.chars().take(177).collect::<String>())
    }
}

pub(crate) fn sentence(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.ends_with(['.', '!', '?', ')']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

/// Turns noisy WARP/CLI output into a short, user-facing message.
pub(crate) fn clean_warp_error(detail: &str) -> String {
    let raw = detail.trim();
    if raw.is_empty() {
        return "Cloudflare WARP did not return an error message.".to_owned();
    }
    let lower = raw.to_ascii_lowercase();

    if lower.contains("proxy port") && lower.contains("already") && lower.contains("used") {
        // Extract the port if present.
        let port = raw
            .split_whitespace()
            .find_map(|tok| {
                let t = tok.trim_matches(|c: char| !c.is_ascii_digit() && c != ':');
                let p = t.rsplit(':').next().unwrap_or(t);
                p.parse::<u16>().ok().filter(|n| *n > 0)
            })
            .unwrap_or(40000);
        return format!(
            "WARP's local proxy port {port} is already in use by another tunnel. Wazi will repair WARP and retry."
        );
    }
    if lower.contains("old registration") || lower.contains("still around") || lower.contains("registration missing") {
        return "Cloudflare WARP refused the new registration because an old registration is still active. Wazi cleared it and will retry.".to_owned();
    }
    if lower.contains("api error: 409") || lower.contains("error code 1013") || (lower.contains("409") && lower.contains("registration")) {
        return "Cloudflare refused a fresh WARP registration (conflict/limit). Wazi will retry with a clean registration.".to_owned();
    }
    if lower.contains("502") || lower.contains("bad gateway") || lower.contains("proxy refused") || lower.contains("tunnel did not answer") {
        return "The WARP tunnel connected but did not answer through its local proxy (HTTP 502). Wazi will repair the tunnel and retry.".to_owned();
    }
    if lower.contains("did not reach the connected state") {
        return "Cloudflare WARP did not finish connecting. Wazi will retry.".to_owned();
    }
    if lower.contains("not listening") {
        return "WARP connected, but its local proxy did not start. Wazi will repair it and retry.".to_owned();
    }

    // Keep the most meaningful line, drop noisy timestamps/log prefixes.
    let mut best = String::new();
    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() { continue; }
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("20") && lower.contains("warn ") { continue; }
        if lower.starts_with("20") && lower.contains("error ") {
            // Keep the message tail after the log level marker.
            if let Some(pos) = l.find("error=") {
                best = l[pos + 6..].trim().to_owned();
                break;
            }
        }
        if best.is_empty() { best = l.to_owned(); }
        // Prefer a human-looking sentence.
        if !l.contains("warp::") && !l.contains("API request failed status") && l.len() < 220 {
            best = l.to_owned();
            break;
        }
    }
    if best.is_empty() { best = raw.to_owned(); }
    sentence(&brief(&best))
}

/// Which way a probe leaves this machine: through WARP's local proxy or directly (where WARP in
/// a system-wide mode still carries the traffic, confirmed by the trace's `warp=` field).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// Loopback HTTP proxy (Wazi's local egress gateway).
    Proxy(u16),
    /// Direct connection (or system-wide WireGuard tunnel).
    Direct,
}

/// First choice: probe in-process with ureq. With a proxy this works even when `curl.exe` is
/// missing or inherited proxy variables point somewhere else; `Direct` clears any proxy.
fn probe_ureq(route: &Route, timeout: Duration) -> Result<Trace, String> {
    let base = net_trust::agent_config()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0);
    let proxy_url = match route {
        Route::Proxy(port) => Some(format!("http://127.0.0.1:{port}")),
        Route::Direct => None,
    };
    let config = match proxy_url {
        Some(url) => {
            let proxy = ureq::Proxy::new(&url)
                .map_err(|err| format!("invalid proxy address: {}", brief(&err.to_string())))?;
            base.proxy(Some(proxy))
        }
        None => base.proxy(None),
    };
    let agent = net_trust::build_agent(config.build());
    let mut response = agent
        .get(TRACE_URL)
        .header("Accept", "text/plain")
        .header("User-Agent", "wazi-egress-probe")
        .call()
        .map_err(|err| brief(&err.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .map_err(|err| format!("reading reply: {}", brief(&err.to_string())))?;
    let (ip, warp) = parse_trace(&body);
    if ip.is_empty() || warp.is_empty() {
        return Err("trace reply was incomplete".into());
    }
    Ok(Trace { ip, warp })
}

fn curl_reason(code: Option<i32>) -> String {
    match code {
        Some(28) => "timed out".into(),
        Some(7) => "could not connect to the proxy".into(),
        Some(5) => "the proxy address could not be resolved".into(),
        Some(97) => "the proxy handshake failed".into(),
        Some(56) => "the connection was reset while receiving".into(),
        Some(35) => "the TLS handshake failed".into(),
        Some(60) => "the TLS certificate was rejected".into(),
        Some(code) => format!("exited with code {code}"),
        None => "could not be started or was terminated".into(),
    }
}

fn with_stderr(reason: String, stderr: &str) -> String {
    let detail = brief(stderr);
    if detail.is_empty() {
        reason
    } else {
        format!("{reason}: {detail}")
    }
}

/// Fallback probe through curl, with every inherited proxy variable removed so only `-x` is used
/// (or nothing at all for a direct probe).
fn probe_curl(route: &Route, scheme: &str, timeout: Duration) -> Result<Trace, String> {
    let secs = timeout.as_secs_f64().ceil().clamp(1.0, 30.0) as u64;
    let mut command = hidden_command(curl_program());
    for key in [
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        command.env_remove(key);
    }
    let mut args: Vec<String> = vec![
        "-sS".into(),
        "--max-time".into(),
        secs.to_string(),
        "--connect-timeout".into(),
        secs.min(4).to_string(),
        "--noproxy".into(),
        match route {
            Route::Proxy(_) => String::new(),
            Route::Direct => "*".into(),
        },
    ];
    match route {
        Route::Proxy(port) => {
            args.push("-x".into());
            args.push(format!("{scheme}://127.0.0.1:{port}"));
        }
        Route::Direct => {}
    }
    args.extend([
        "-H".into(),
        "User-Agent: wazi-egress-probe".into(),
        "-w".into(),
        "\n__wazi_http=%{http_code}__".into(),
        TRACE_URL.into(),
    ]);
    let output = command
        .args(&args)
        .output()
        .map_err(|err| format!("could not start {}: {}", curl_program(), brief(&err.to_string())))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.code() != Some(0) {
        return Err(with_stderr(curl_reason(output.status.code()), &stderr));
    }
    let marker = "__wazi_http=";
    let (body, http_code) = match stdout.rfind(marker) {
        Some(index) => {
            let code = stdout[index + marker.len()..]
                .trim()
                .trim_end_matches("__")
                .to_owned();
            (&stdout[..index], code)
        }
        None => (stdout.as_str(), String::new()),
    };
    if http_code.is_empty() {
        return Err("the reply had no HTTP status".into());
    }
    if http_code != "200" {
        return Err(format!("HTTP {http_code}"));
    }
    let (ip, warp) = parse_trace(body);
    if ip.is_empty() || warp.is_empty() {
        return Err("trace reply was incomplete".into());
    }
    Ok(Trace { ip, warp })
}

fn attempt_timeout(deadline: Instant, max_each: Duration) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining < Duration::from_millis(250) {
        return None;
    }
    Some(remaining.min(max_each))
}

/// One route probe round: the built-in HTTP client first, then curl fallbacks. Returns the first
/// complete Cloudflare trace, or a combined reason naming what each transport saw.
pub(crate) fn probe_route(route: Route, deadline: Instant, max_each: Duration) -> Result<Trace, String> {
    let mut failures: Vec<String> = Vec::new();
    if let Some(timeout) = attempt_timeout(deadline, max_each) {
        match probe_ureq(&route, timeout) {
            Ok(trace) => return Ok(trace),
            Err(err) => failures.push(format!("built-in HTTP client: {err}")),
        }
    }
    let curls: &[(&str, &str)] = match route {
        Route::Proxy(_) => &[("http", "curl over HTTP proxy"), ("socks5h", "curl over SOCKS5 proxy")],
        Route::Direct => &[("", "curl direct")],
    };
    for &(scheme, label) in curls {
        if let Some(timeout) = attempt_timeout(deadline, max_each) {
            match probe_curl(&route, scheme, timeout) {
                Ok(trace) => return Ok(trace),
                Err(err) => failures.push(format!("{label}: {err}")),
            }
        }
    }
    if failures.is_empty() {
        Err("the route probe ran out of time".into())
    } else {
        Err(failures.join("; "))
    }
}

pub(crate) struct Verdict {
    pub(crate) trace: Trace,
    pub(crate) detail: String,
}

impl Verdict {
    pub(crate) fn route_ok(&self) -> bool {
        self.trace.is_warp()
    }

    /// True when the probe reached the internet through the configured route (WARP not required).
    pub(crate) fn complete_ok(&self) -> bool {
        self.trace.is_complete()
    }
}

/// Keeps probing until the route is confirmed through WARP or the budget runs out, so a WARP
/// client that has just connected but has not finished setting up its tunnel gets time to settle.
pub(crate) fn verify_route(route: Route, budget: Duration, max_each: Duration) -> Verdict {
    verify_with(route, budget, max_each, true)
}

/// Keeps probing until any complete Cloudflare trace comes back through the route.
pub(crate) fn verify_route_any(route: Route, budget: Duration, max_each: Duration) -> Verdict {
    verify_with(route, budget, max_each, false)
}

fn verify_with(route: Route, budget: Duration, max_each: Duration, require_warp: bool) -> Verdict {
    let deadline = Instant::now() + budget;
    let mut trace = Trace::default();
    let mut detail;
    loop {
        match probe_route(route.clone(), deadline, max_each) {
            Ok(found) => {
                if found.is_complete() && (!require_warp || found.is_warp()) {
                    return Verdict { trace: found, detail: String::new() };
                }
                detail = match route {
                    Route::Proxy(port) => format!(
                        "Traffic reached 127.0.0.1:{port} but not Cloudflare WARP (warp={}).",
                        if found.warp.is_empty() { "missing" } else { &found.warp }
                    ),
                    Route::Direct => format!(
                        "Traffic reached the internet without Cloudflare WARP (warp={}).",
                        if found.warp.is_empty() { "missing" } else { &found.warp }
                    ),
                };
                trace = found;
            }
            Err(err) => detail = sentence(&err),
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let wait = (deadline - now).min(Duration::from_millis(900));
        sleep_ms(wait.as_millis() as u64);
    }
    Verdict { trace, detail }
}

/// Whether a process name belongs to Cloudflare WARP's local proxy daemon.
fn is_warp_owner(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("warp")
}

fn is_loopback_or_wildcard_local(local: &str, port: u16) -> bool {
    let suffix = format!(":{port}");
    let Some(host) = local.strip_suffix(&suffix) else { return false };
    matches!(
        host,
        "127.0.0.1" | "0.0.0.0" | "::1" | "[::1]" | "::" | "[::]" | "::ffff:127.0.0.1" | "[::ffff:127.0.0.1]" | "*"
    )
}

/// Parses `netstat -ano` output and returns the PID of the process listening on TCP `port`.
#[cfg(any(windows, test))]
fn listening_pid(netstat: &str, port: u16) -> Option<u32> {
    for line in netstat.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        let local = cols[1];
        let foreign = cols[2];
        let state = cols[3];
        if !state.eq_ignore_ascii_case("LISTENING")
            || !foreign.ends_with(":0")
            || !is_loopback_or_wildcard_local(local, port)
        {
            continue;
        }
        if let Ok(pid) = cols[cols.len() - 1].parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

#[cfg(windows)]
fn process_name(pid: u32) -> String {
    let filter = format!("PID eq {pid}");
    let (_, out, _) = run_full("tasklist", &["/FI", &filter, "/FO", "CSV", "/NH"]);
    for line in out.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('"')
            && let Some(end) = rest.find('"')
        {
            return rest[..end].to_owned();
        }
    }
    String::new()
}

#[cfg(target_os = "linux")]
fn process_name(pid: u32) -> String {
    if let Ok(name) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_owned();
        }
    }
    let (_, out, _) = run_full("ps", &["-o", "comm=", "-p", &pid.to_string()]);
    out.lines().next().unwrap_or("").trim().to_owned()
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn process_name(pid: u32) -> String {
    let (_, out, _) = run_full("ps", &["-o", "comm=", "-p", &pid.to_string()]);
    out.lines().next().unwrap_or("").trim().to_owned()
}

/// Extracts the first PID from an `ss -ltnp` process column such as
/// `users:(("warp-svc",pid=1234,fd=8))`.
#[cfg(any(test, target_os = "linux"))]
fn pid_from_ss_users(users: &str) -> Option<u32> {
    let start = users.find("pid=")? + 4;
    let digits: String = users[start..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Parses `ss -ltnp` output and returns the PID of the process listening on TCP `port`.
#[cfg(any(test, target_os = "linux"))]
fn listening_pid_ss(ss: &str, port: u16) -> Option<u32> {
    for line in ss.lines() {
        let mut cols = line.split_whitespace();
        let Some(state) = cols.next() else { continue };
        // The header row has non-numeric queue columns; only listening sockets count.
        if !state.eq_ignore_ascii_case("LISTEN") {
            continue;
        }
        let Some(_recv) = cols.next() else { continue };
        let Some(_send) = cols.next() else { continue };
        let Some(local) = cols.next() else { continue };
        if !is_loopback_or_wildcard_local(local, port) {
            continue;
        }
        if let Some(users) = cols.find(|col| col.starts_with("users:"))
            && let Some(pid) = pid_from_ss_users(users)
        {
            return Some(pid);
        }
    }
    None
}

/// Identifies the process listening on loopback TCP `port` (Windows `netstat -ano`, Linux
/// `ss -ltnp` with an `lsof` fallback).
fn port_owner(port: u16) -> String {
    #[cfg(windows)]
    {
        let (_, out, _) = run_full("netstat", &["-ano"]);
        if let Some(pid) = listening_pid(&out, port) {
            let name = process_name(pid);
            if name.is_empty() {
                return format!("PID {pid}");
            }
            return format!("{name} (PID {pid})");
        }
    }
    #[cfg(target_os = "linux")]
    {
        let (_, out, _) = run_full("ss", &["-ltnp"]);
        if let Some(pid) = listening_pid_ss(&out, port) {
            let name = process_name(pid);
            if name.is_empty() {
                return format!("PID {pid}");
            }
            return format!("{name} (PID {pid})");
        }
        let port_s = port.to_string();
        let (_, out, _) = run_full("lsof", &["-nP", &format!("-iTCP:{port_s}"), "-sTCP:LISTEN", "-t"]);
        if let Some(pid) = out.lines().find_map(|line| line.trim().parse::<u32>().ok()) {
            let name = process_name(pid);
            if name.is_empty() {
                return format!("PID {pid}");
            }
            return format!("{name} (PID {pid})");
        }
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    let _ = port;
    String::new()
}

fn base_report(cli: Option<&Path>, fallback_port: u16) -> Report {
    let mut report = Report { backend: "warp".into(), port: fallback_port, ..Report::default() };
    let Some(cli) = cli else { return report };
    report.cli = Some(cli.to_string_lossy().into_owned());
    let (_, version_out) = run(&cli.to_string_lossy(), &["--version"]);
    report.version = version_out
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("warp-cli")
        .trim()
        .to_owned();
    if let Some(settings) = warp_json(cli, &["settings"]) {
        let s = &settings["settings"];
        let mode = s["operation_mode"].as_str().unwrap_or("").to_owned();
        if let Some(port) = s["proxy_port"].as_u64()
            && (1..=65535).contains(&port)
        {
            report.port = port as u16;
        }
        report.mode = if mode == "proxy" {
            format!("Proxy · 127.0.0.1:{}", report.port)
        } else if mode.is_empty() {
            "Unknown".to_owned()
        } else {
            mode
        };
    }
    report.connected = warp_connected(cli);
    report.managed = warp_managed(cli) == Some(true);
    report.listening = super::proxy_listening(report.port);
    report.port_owner = port_owner(report.port);
    if !report.connected {
        let blocked = trusted_blocked_flags(cli);
        if blocked != 0 {
            report.detail = format!(
                "Cloudflare WARP is set to turn off on {} networks (Trusted Networks). Turn Routing on and Wazi switches that off while routing is in use.",
                super::trusted_mask_label(blocked)
            );
        }
    }
    report
}

fn probe_report(report: &mut Report) {
    if !report.mode.starts_with("Proxy") {
        report.tunnel = "DOWN · WARP is not in local proxy mode".into();
        if report.connected {
            report.detail =
                "WARP is connected but not in local proxy mode, so there is no local proxy to route through."
                    .into();
        }
        return;
    }
    if !report.listening {
        report.tunnel = format!("DOWN · nothing is listening on 127.0.0.1:{}", report.port);
        if !report.connected {
            report.detail = format!(
                "WARP is not connected, so 127.0.0.1:{} is not carrying traffic.",
                report.port
            );
            return;
        }
        if report.port_owner.is_empty() {
            report.detail = format!(
                "WARP reports Connected, but its local proxy is not listening on 127.0.0.1:{}. The tunnel is stuck; use Repair WARP.",
                report.port
            );
        } else {
            report.detail = format!(
                "WARP reports Connected, but 127.0.0.1:{} is not answering (port owner: {}). The tunnel is stuck; use Repair WARP.",
                report.port, report.port_owner
            );
        }
        return;
    }
    if !report.port_owner.is_empty() && !is_warp_owner(&report.port_owner) {
        report.tunnel = format!("DOWN · port {} is owned by {}", report.port, report.port_owner);
        report.detail = format!(
            "Port {} is taken by {} instead of Cloudflare WARP. Close that program or change the WARP proxy port, then reconnect.",
            report.port, report.port_owner
        );
        return;
    }
    if !report.connected {
        report.tunnel = format!("DOWN · WARP is not connected (something is listening on {})", report.port);
        report.detail = format!(
            "WARP is not connected, so 127.0.0.1:{} is not carrying traffic.",
            report.port
        );
        return;
    }
    match probe_route(
        Route::Proxy(report.port),
        Instant::now() + Duration::from_secs(6),
        Duration::from_secs(3),
    ) {
        Ok(trace) => {
            report.ip = trace.ip;
            report.warp = trace.warp;
            if trace_ok(&report.ip, &report.warp) {
                report.tunnel_ok = true;
                report.tunnel = "OK".into();
            } else {
                report.tunnel = format!(
                    "DOWN · proxy answers but traffic is not going through WARP (warp={})",
                    if report.warp.is_empty() { "missing" } else { &report.warp }
                );
                report.detail = format!(
                    "Traffic passed through 127.0.0.1:{} but not through Cloudflare WARP (warp={}).",
                    report.port,
                    if report.warp.is_empty() { "missing" } else { &report.warp }
                );
            }
        }
        Err(err) => {
            report.tunnel = "DOWN · proxy answers but the WARP trace fails".into();
            report.detail = sentence(&err);
        }
    }
}

fn collect_report(cli: Option<&Path>, fallback_port: u16) -> Report {
    let mut report = base_report(cli, fallback_port);
    if report.cli.is_some() {
        probe_report(&mut report);
    }
    report
}

/// The route traffic currently takes: WARP's local proxy only when WARP is in proxy mode, is
/// connected and the port is accepting connections; otherwise the direct path.
pub(crate) fn current_route(cli: Option<&Path>) -> Route {
    let Some(cli) = cli else { return Route::Direct };
    match warp_mode(cli) {
        Some(WarpMode::Proxy(port)) if warp_connected(cli) && super::proxy_listening(port) => Route::Proxy(port),
        _ => Route::Direct,
    }
}

/// Connects WARP and waits until it reports Connected. Retries the connect command once after a
/// short pause because the daemon can briefly refuse it.
pub(crate) fn connect_warp(cli: &Path) -> Result<(), String> {
    let (ok, first_out) = warp(cli, &["connect"]);
    if !ok {
        sleep_ms(3_000);
        let (retry_ok, retry_out) = warp(cli, &["connect"]);
        if !retry_ok {
            let out = if retry_out.trim().is_empty() { first_out } else { retry_out };
            return Err(format!("WARP refused to connect: {}", out.trim()));
        }
    }
    for _ in 0..40 {
        if warp_connected(cli) {
            return Ok(());
        }
        sleep_ms(700);
    }
    Err("WARP did not reach the connected state.".into())
}

pub(crate) fn ensure_proxy(cli: &Path, port: u16) -> Result<(), String> {
    if !warp_registered(cli) {
        let (ok, out) = warp(cli, &["registration", "new"]);
        if !ok {
            let detail = out.trim();
            let lower = detail.to_ascii_lowercase();
            let stuck = lower.contains("old registration")
                || lower.contains("still around")
                || lower.contains("already registered")
                || lower.contains("existing registration")
                || lower.contains("registration missing")
                || (lower.contains("409") && lower.contains("registration"));
            let port_taken = lower.contains("proxy port") && lower.contains("already") && lower.contains("used");
            if stuck || port_taken {
                let _ = warp(cli, &["disconnect"]);
                let _ = warp(cli, &["registration", "delete"]);
                sleep_ms(500);
                if port_taken {
                    let _ = restart_warp_service();
                    for _ in 0..15 {
                        if warp_json(cli, &["settings"]).is_some() {
                            break;
                        }
                        sleep_ms(800);
                    }
                    sleep_ms(1000);
                }
                let (ok2, out2) = warp(cli, &["registration", "new"]);
                if !ok2 {
                    let detail2 = out2.trim();
                    if detail2.is_empty() {
                        return Err(clean_warp_error(detail));
                    }
                    return Err(clean_warp_error(detail2));
                }
            } else {
                return Err(clean_warp_error(detail));
            }
        }
    }
    configure_proxy_retry(cli, port)?;
    if !warp_connected(cli) {
        connect_warp(cli)?;
    }
    for _ in 0..20 {
        if super::proxy_listening(port) {
            return Ok(());
        }
        sleep_ms(300);
    }
    // Port/proxy didn't come up - one repair attempt before failing.
    let _ = restart_warp_service();
    for _ in 0..15 {
        if warp_json(cli, &["settings"]).is_some() {
            break;
        }
        sleep_ms(800);
    }
    sleep_ms(1000);
    configure_proxy_retry(cli, port)?;
    let _ = connect_warp(cli);
    for _ in 0..20 {
        if super::proxy_listening(port) {
            return Ok(());
        }
        sleep_ms(300);
    }
    Err(format!("WARP connected, but its local proxy did not start on 127.0.0.1:{port}. Repair WARP and try again."))
}

/// Requests a fresh registration. If Cloudflare reports the old registration is still around,
/// delete it and retry once (this is the normal "get a new WARP identity" path).
pub(crate) fn fresh_registration(cli: &Path) -> Result<(), String> {
    let _ = warp(cli, &["disconnect"]);
    let (ok, out) = warp(cli, &["registration", "new"]);
    if ok {
        return Ok(());
    }
    let detail = out.trim();
    let lower = detail.to_ascii_lowercase();
    let stuck = lower.contains("old registration")
        || lower.contains("still around")
        || lower.contains("already registered")
        || lower.contains("existing registration")
        || lower.contains("registration missing")
        || (lower.contains("409") && lower.contains("registration"));
    let port_taken = lower.contains("proxy port") && lower.contains("already") && lower.contains("used");

    if stuck || port_taken {
        let _ = warp(cli, &["disconnect"]);
        let _ = warp(cli, &["registration", "delete"]);
        sleep_ms(500);

        // If a stale local tunnel/port is squatting, a service restart clears it.
        if port_taken {
            let _ = restart_warp_service();
            // wait for daemon to come back
            for _ in 0..15 {
                if warp_json(cli, &["settings"]).is_some() {
                    break;
                }
                sleep_ms(800);
            }
            sleep_ms(1000);
        }

        let (ok2, out2) = warp(cli, &["registration", "new"]);
        if ok2 {
            return Ok(());
        }
        let detail2 = out2.trim();
        let lower2 = detail2.to_ascii_lowercase();
        // Last resort: full service restart then one more try.
        if !port_taken && (lower2.contains("old registration") || lower2.contains("still around") || lower2.contains("proxy port")) {
            let _ = restart_warp_service();
            for _ in 0..15 {
                if warp_json(cli, &["settings"]).is_some() {
                    break;
                }
                sleep_ms(800);
            }
            sleep_ms(1000);
            let _ = warp(cli, &["registration", "delete"]);
            let (ok3, _) = warp(cli, &["registration", "new"]);
            if ok3 {
                return Ok(());
            }
        }
        return Err(clean_warp_error(if detail2.is_empty() { detail } else { detail2 }));
    }

    Err(clean_warp_error(detail))
}

/// Re-establishes WARP's local proxy and verifies a real WARP trace through it. `fallback_port`
/// is used when WARP is not already configured for proxy mode.
pub(crate) fn restore_warp_route(cli: &Path, fallback_port: u16) -> Result<u16, String> {
    let port = match warp_mode(cli) {
        Some(WarpMode::Proxy(port)) => port,
        _ => fallback_port,
    };
    ensure_proxy(cli, port)?;
    let route = Route::Proxy(port);
    let mut verdict = verify_route(route.clone(), Duration::from_secs(12), Duration::from_secs(4));
    if verdict.route_ok() {
        return Ok(port);
    }
    // A connected WARP client with a stuck tunnel often recovers after one clean reconnect.
    let _ = warp(cli, &["disconnect"]);
    sleep_ms(1_200);
    ensure_proxy(cli, port)?;
    verdict = verify_route(route, Duration::from_secs(18), Duration::from_secs(4));
    if verdict.route_ok() {
        return Ok(port);
    }
    let detail = if verdict.detail.is_empty() {
        "no WARP trace arrived through the local proxy".to_owned()
    } else {
        verdict.detail
    };
    Err(format!(
        "Cloudflare WARP's proxy is listening on 127.0.0.1:{port}, but traffic did not pass through WARP ({detail})."
    ))
}

/// Soft repair: reconnect and re-verify the WARP proxy route without restarting the service.
pub(crate) fn soft_repair_warp_route(cli: &Path, fallback_port: u16) -> Result<u16, String> {
    let _ = warp(cli, &["disconnect"]);
    sleep_ms(900);
    restore_warp_route(cli, fallback_port)
        .map_err(|err| format!("WARP route could not be restored automatically: {err}"))
}

/// Restarts the Cloudflare WARP service when possible (non-elevated on Windows; no UAC), then
/// restores and verifies the local proxy route. Falls back to a soft repair first.
pub(crate) fn repair_warp_route(cli: &Path, fallback_port: u16) -> Result<u16, String> {
    // 1) Soft repair first (no service restart, no admin prompt).
    if let Ok(port) = soft_repair_warp_route(cli, fallback_port) {
        return Ok(port);
    }

    // 2) Try service restart (non-elevated only). If not permitted, report a manual action.
    restart_warp_service()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if warp_json(cli, &["settings"]).is_some() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(
                "The Cloudflare WARP service did not respond within 30 seconds after the restart.".into(),
            );
        }
        sleep_ms(800);
    }
    sleep_ms(1_500);
    restore_warp_route(cli, fallback_port)
        .map_err(|err| format!("The Cloudflare WARP service restarted, but the tunnel still is not healthy: {err}"))
}

#[cfg(target_os = "linux")]
fn restart_warp_service() -> Result<(), String> {
    let (code, out, err) = run_elevated_output("systemctl", &["restart", "warp-svc"])?;
    if code == Some(0) {
        return Ok(());
    }
    // Only fall back to `service` when systemd is missing or does not know the unit.
    let text = format!("{out}{err}").to_ascii_lowercase();
    if code == Some(127)
        || text.contains("not found")
        || text.contains("not-found")
        || text.contains("no such file")
        || text.contains("does not exist")
    {
        let (code, out, err) = run_elevated_output("service", &["warp-svc", "restart"])?;
        if code == Some(0) {
            return Ok(());
        }
        return Err(format!("restarting warp-svc failed ({})", command_failure(&out, &err)));
    }
    Err(format!("restarting warp-svc failed ({})", command_failure(&out, &err)))
}

#[cfg(not(windows))]
fn command_failure(out: &str, err: &str) -> String {
    let detail = format!("{}{}", out.trim(), err.trim());
    if detail.is_empty() {
        "the command was cancelled or failed".to_owned()
    } else {
        brief(&detail)
    }
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn restart_warp_service() -> Result<(), String> {
    Err("Automatic WARP service restart is available on Linux and Windows only. Restart Cloudflare WARP manually and try again.".into())
}

#[cfg(windows)]
fn restart_warp_service() -> Result<(), String> {
    // Never trigger UAC. Try a non-elevated service restart; if Windows denies it, return a clear
    // manual action instead of looping on elevation prompts.
    let (code, out, err) = run_full("sc.exe", &["stop", "CloudflareWARP"]);
    let denied = |out: &str, err: &str| {
        let t = format!("{} {}", out, err).to_ascii_lowercase();
        t.contains("access is denied")
            || t.contains("access denied")
            || t.contains("elevation")
            || t.contains("administrator")
            || t.contains("0x5")
    };
    if code != Some(0) && code.is_some() {
        // "not started" / "not stoppable" is ok; access denied is not.
        let text = format!("{} {}", out, err).to_ascii_lowercase();
        let not_started = text.contains("has not been started")
            || text.contains("not started")
            || text.contains("1062")
            || text.contains("service has not been started");
        if !not_started && denied(&out, &err) {
            return Err("Cloudflare WARP needs a manual restart (administrator permission required). Restart the Cloudflare WARP app/service, then press Repair WARP again.".into());
        }
        // otherwise continue to try start anyway
    }
    sleep_ms(1200);
    let (code2, out2, err2) = run_full("sc.exe", &["start", "CloudflareWARP"]);
    if code2 == Some(0) {
        sleep_ms(1500);
        return Ok(());
    }
    let text2 = format!("{} {}", out2, err2).to_ascii_lowercase();
    let already = text2.contains("already running") || text2.contains("1056");
    if already {
        sleep_ms(800);
        return Ok(());
    }
    if denied(&out2, &err2) {
        return Err("Cloudflare WARP needs a manual restart (administrator permission required). Restart the Cloudflare WARP app/service, then press Repair WARP again.".into());
    }
    // Final non-elevated attempt via PowerShell (no -Verb RunAs / no UAC).
    let powershell = std::env::var_os("SystemRoot")
        .map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));
    let (code3, out3, err3) = run_full(
        &powershell.to_string_lossy(),
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "$ErrorActionPreference='Stop'; try { Restart-Service -Name 'CloudflareWARP' -Force -ErrorAction Stop; Start-Sleep -Seconds 2; exit 0 } catch { Write-Output $_.Exception.Message; exit 1 }",
        ],
    );
    if code3 == Some(0) {
        return Ok(());
    }
    let detail = format!("{} {}", out3.trim(), err3.trim()).trim().to_owned();
    let lower = detail.to_ascii_lowercase();
    if lower.contains("access is denied") || lower.contains("access denied") || lower.contains("administrator") || lower.contains("0x5") {
        return Err("Cloudflare WARP needs a manual restart (administrator permission required). Restart the Cloudflare WARP app/service, then press Repair WARP again.".into());
    }
    if detail.is_empty() {
        return Err("Could not restart the Cloudflare WARP service automatically. Restart the Cloudflare WARP app, then press Repair WARP again.".into());
    }
    Err(format!("Could not restart the Cloudflare WARP service automatically: {}. Restart the Cloudflare WARP app, then press Repair WARP again.", brief(&detail)))
}

/// Waits for a confirmed WARP trace whose address differs from `before`. Returns the last route
/// problem as the error text when the budget runs out, which makes failures specific.
pub(crate) fn wait_new_address(route: Route, before: &str, budget: Duration) -> Result<Trace, String> {
    let mut last_route;
    let deadline = Instant::now() + budget;
    loop {
        match probe_route(route.clone(), deadline, Duration::from_secs(4)) {
            Ok(trace) if trace.is_warp() && trace.ip != before => return Ok(trace),
            Ok(trace) if trace.is_warp() => {
                last_route = format!("the address stayed {}", trace.ip);
            }
            Ok(trace) => {
                last_route = format!(
                    "traffic reached the internet without WARP (warp={})",
                    if trace.warp.is_empty() { "missing" } else { &trace.warp }
                );
            }
            Err(err) => last_route = err,
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let wait = (deadline - now).min(Duration::from_millis(800));
        sleep_ms(wait.as_millis() as u64);
    }
    Err(last_route)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
}

/// Engine data directories to clear: the isolated engine data dir first, then the legacy
/// non-isolated OpenCode data locations used before engine isolation.
fn engine_data_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !dirs.iter().any(|known| known == &path) {
            dirs.push(path);
        }
    };
    if let Some(root) = crate::dirs::engine_root() {
        push(root.join("data").join("opencode"));
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        push(PathBuf::from(xdg).join("opencode"));
    }
    if let Some(home) = home_dir() {
        push(home.join(".local").join("share").join("opencode"));
    }
    dirs
}

fn sqlite_value(value: rusqlite::types::Value) -> serde_json::Value {
    match value {
        rusqlite::types::Value::Null => serde_json::Value::Null,
        rusqlite::types::Value::Integer(i) => serde_json::json!(i),
        rusqlite::types::Value::Real(r) => serde_json::json!(r),
        rusqlite::types::Value::Text(s) => serde_json::json!(s),
        rusqlite::types::Value::Blob(b) => serde_json::json!(String::from_utf8_lossy(&b)),
    }
}

fn dump_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    cols: &[&str],
) -> Result<Vec<serde_json::Value>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut obj = serde_json::Map::new();
        for (i, col) in cols.iter().enumerate() {
            let v: rusqlite::types::Value = row.get(i).map_err(|e| e.to_string())?;
            obj.insert((*col).to_owned(), sqlite_value(v));
        }
        out.push(serde_json::Value::Object(obj));
    }
    Ok(out)
}

fn dump_or_empty(
    conn: &rusqlite::Connection,
    sql: &str,
    cols: &[&str],
) -> Result<Vec<serde_json::Value>, String> {
    match dump_rows(conn, sql, cols) {
        Ok(rows) => Ok(rows),
        Err(err) if err.contains("no such table") => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn exec_or_zero(conn: &rusqlite::Connection, sql: &str) -> Result<usize, String> {
    match conn.execute(sql, []) {
        Ok(n) => Ok(n),
        Err(err) if err.to_string().contains("no such table") => Ok(0),
        Err(err) => Err(err.to_string()),
    }
}

/// Removes the `opencode` entry from one `auth.json`, keeping every other provider's entry and
/// writing a `.wazi-backup` copy beside it first.
fn purge_auth_file(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read the saved sign-in at {}: {e}", path.display()))?;
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(false);
    };
    let Some(obj) = value.as_object_mut() else {
        return Ok(false);
    };
    if obj.remove("opencode").is_none() {
        return Ok(false);
    }
    let backup = path.with_extension("json.wazi-backup");
    std::fs::write(&backup, &text)
        .map_err(|e| format!("could not back up the saved sign-in at {}: {e}", path.display()))?;
    std::fs::write(path, serde_json::to_string(&value).unwrap_or_default())
        .map_err(|e| format!("could not update the saved sign-in at {}: {e}", path.display()))?;
    Ok(true)
}

fn is_opencode_host(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

/// Clears the saved free-tier credential/account rows from one engine database, backing up the
/// affected rows under the app's data folder (`backups/`) first. Other providers' rows are kept.
fn purge_identity_db(db_path: &Path, index: usize) -> Result<bool, String> {
    if !db_path.is_file() {
        return Ok(false);
    }
    let mut conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(|e| format!("could not open the engine database at {}: {e}", db_path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("could not set the database timeout: {e}"))?;

    let credential = dump_or_empty(
        &conn,
        "SELECT id, integration_id, label, value, connector_id, method_id, active, time_created, time_updated \
         FROM credential WHERE integration_id = 'opencode'",
        &["id", "integration_id", "label", "value", "connector_id", "method_id", "active", "time_created", "time_updated"],
    )?;
    let account: Vec<serde_json::Value> = dump_or_empty(
        &conn,
        "SELECT id, email, url, access_token, refresh_token, token_expiry, time_created, time_updated \
         FROM account",
        &["id", "email", "url", "access_token", "refresh_token", "token_expiry", "time_created", "time_updated"],
    )?
    .into_iter()
    .filter(|row| row["url"].as_str().is_some_and(is_opencode_host))
    .collect();
    let control_account: Vec<serde_json::Value> = dump_or_empty(
        &conn,
        "SELECT email, url, access_token, refresh_token, token_expiry, active, time_created, time_updated \
         FROM control_account",
        &["email", "url", "access_token", "refresh_token", "token_expiry", "active", "time_created", "time_updated"],
    )?
    .into_iter()
    .filter(|row| row["url"].as_str().is_some_and(is_opencode_host))
    .collect();

    if credential.is_empty() && account.is_empty() && control_account.is_empty() {
        return Ok(false);
    }

    if let Some(prefs) = super::prefs_path()
        && let Some(dir) = prefs.parent()
    {
        let backups = dir.join("backups");
        std::fs::create_dir_all(&backups)
            .map_err(|e| format!("could not create the backup folder: {e}"))?;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let backup = serde_json::json!({
            "credential": credential,
            "account": account,
            "control_account": control_account,
        });
        let name = if index == 0 {
            format!("free-identity-{millis}.json")
        } else {
            format!("free-identity-{millis}-{index}.json")
        };
        std::fs::write(
            backups.join(name),
            serde_json::to_string(&backup).unwrap_or_default(),
        )
        .map_err(|e| format!("could not back up the saved free sign-in: {e}"))?;
    }

    let tx = conn
        .transaction()
        .map_err(|e| format!("could not start clearing the saved free sign-in: {e}"))?;
    exec_or_zero(&tx, "DELETE FROM credential WHERE integration_id = 'opencode'")?;
    let mut deleted_account_ids: Vec<String> = Vec::new();
    for row in &account {
        if let Some(id) = row["id"].as_str() {
            match tx.execute("DELETE FROM account WHERE id = ?1", [id]) {
                Ok(_) => deleted_account_ids.push(id.to_owned()),
                Err(err) if err.to_string().contains("no such table") => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    }
    for row in &control_account {
        if let (Some(email), Some(url)) = (row["email"].as_str(), row["url"].as_str()) {
            match tx.execute(
                "DELETE FROM control_account WHERE email = ?1 AND url = ?2",
                [email, url],
            ) {
                Ok(_) => {}
                Err(err) if err.to_string().contains("no such table") => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    }
    for id in &deleted_account_ids {
        match tx.execute(
            "UPDATE account_state SET active_account_id = NULL, active_org_id = NULL WHERE active_account_id = ?1",
            [id],
        ) {
            Ok(_) => {}
            Err(err) if err.to_string().contains("no such table") => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    tx.commit()
        .map_err(|e| format!("could not finish clearing the saved free sign-in: {e}"))?;
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(true)
}

/// Clears only the saved free-tier identity: the `opencode` entry in the engine's `auth.json`
/// (and the legacy non-isolated copy) and the matching credential/account rows in the engine
/// database. Other providers' credentials are kept. Affected rows are backed up first
/// under `%APPDATA%\wazi-code\backups\`. Returns true when anything was removed.
pub(crate) fn purge_free_identity() -> Result<bool, String> {
    let mut removed = false;
    let mut failures: Vec<String> = Vec::new();
    for (index, dir) in engine_data_dirs().into_iter().enumerate() {
        match purge_auth_file(&dir.join("auth.json")) {
            Ok(true) => removed = true,
            Ok(false) => {}
            Err(err) => failures.push(err),
        }
        match purge_identity_db(&dir.join("opencode.db"), index) {
            Ok(true) => removed = true,
            Ok(false) => {}
            Err(err) => failures.push(err),
        }
    }
    if removed {
        Ok(true)
    } else if let Some(err) = failures.into_iter().next() {
        Err(err)
    } else {
        Ok(false)
    }
}

fn job_status(prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    match prefs.backend {
        Backend::Warp => warp_status(&prefs, step),
        Backend::Proxy => proxy_status(&prefs, step),
        Backend::Tor => tor_status(&prefs, step),
        Backend::WireGuard => wireguard_status(&prefs, step),
    }
}

fn warp_status(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking WARP status…");
    let cli = resolve_cli();
    let report = collect_report(cli.as_deref(), prefs.port);
    if report.cli.is_none() {
        return Outcome {
            ok: false,
            summary: "Cloudflare WARP is not installed on this machine yet.".into(),
            report: Some(report),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
            wireguard: None,
        };
    }
    Outcome {
        ok: true,
        summary: "WARP status refreshed.".into(),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn job_rotate(prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    match prefs.backend {
        Backend::Warp => warp_rotate(&prefs, step),
        Backend::Tor => tor_rotate_job(&prefs, step),
        Backend::Proxy if prefs.rotatable() => proxy_rotate_job(&prefs, step),
        Backend::Proxy => fail_outcome(
            "Rotation is not available for a single static proxy. Add another proxy line or a URL template containing {session} to make a rotating Proxy Pool, then try again.",
            Some(proxy_report(&prefs)),
        ),
        Backend::WireGuard => fail_outcome(
            "Rotation is not available for WireGuard. Reconnect your WireGuard tunnel to change its endpoint.",
            Some(wireguard_report(&prefs)),
        ),
    }
}

/// Runs the shared Proxy Pool or Tor rotation with the bundled CLI and converts its result to
/// an Egress worker outcome (the report carries the promoted exit and mode label).
fn shared_rotation_outcome(prefs: &Prefs, result: RotationResult) -> Outcome {
    let mut report = match prefs.backend {
        Backend::Proxy => proxy_report_light(prefs),
        Backend::Tor => tor_report_light(prefs),
        _ => Report::default(),
    };
    if !result.mode.is_empty() {
        report.mode = result.mode;
    }
    report.ip = result.ip;
    report.warp = result.warp;
    report.connected = result.ok;
    if !result.ok {
        report.detail = result.detail;
    }
    Outcome {
        ok: result.ok,
        summary: result.summary,
        report: Some(report),
        restart_engine: result.restart_engine,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn proxy_rotate_job(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let Some(probe) = usage_probe::probe_binary() else {
        return fail_outcome(
            "The bundled OpenCode CLI was not found, so free usage could not be verified. Rotation was not attempted.",
            Some(proxy_report_light(prefs)),
        );
    };
    // Routing on: the engine restarts right after a verified swap, so the restart hook clears
    // the saved free identity after the old engine stopped. Routing off: no restart follows, so
    // clear it inline here.
    let purge = if prefs.enabled { Purge::AfterStop } else { Purge::Inline };
    let result = super::rotate_proxy_pool(prefs, &probe, purge, &mut |line| step_text(step, line));
    if !prefs.enabled {
        // Routing is off, so nothing uses the gateway this rotation started; release it.
        super::stop_gateway();
    }
    shared_rotation_outcome(prefs, result)
}

fn tor_rotate_job(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let Some(probe) = usage_probe::probe_binary() else {
        return fail_outcome(
            "The bundled OpenCode CLI was not found, so free usage could not be verified. Rotation was not attempted.",
            Some(tor_report_light(prefs)),
        );
    };
    let purge = if prefs.enabled { Purge::AfterStop } else { Purge::Inline };
    let result = super::rotate_tor(prefs, &probe, purge, &mut |line| step_text(step, line));
    if !prefs.enabled {
        // Routing is off, so nothing uses the gateway this rotation started; release it.
        super::stop_gateway();
    }
    shared_rotation_outcome(prefs, result)
}

fn keep_or_restore_trusted(cli: &Path, trusted: u8, enabled: bool) -> u8 {
    if enabled {
        trusted
    } else {
        restore_trusted_warp(cli, trusted);
        0
    }
}

pub(crate) fn with_guidance(failure: &str, guidance: &str) -> String {
    let head = sentence(failure);
    if guidance.is_empty() {
        head
    } else {
        format!("{head} {guidance}")
    }
}

fn warp_rotate(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let port = prefs.port;
    let Some(cli) = resolve_cli() else {
        return fail_outcome(
            "Cloudflare WARP is not installed. Use Install Cloudflare WARP first.",
            Some(collect_report(None, port)),
        );
    };
    if warp_managed(&cli) == Some(true) {
        return fail_outcome(
            "This WARP registration is managed by an organization, so Wazi will not rotate it.",
            Some(collect_report(Some(&cli), port)),
        );
    }
    let Some(probe) = usage_probe::probe_binary() else {
        return fail_outcome(
            "The bundled OpenCode CLI was not found, so free usage could not be verified. Rotation was not attempted.",
            Some(collect_report(Some(&cli), port)),
        );
    };
    // WARP's trusted-network switches turn it off on Ethernet/Wi-Fi. Switch them off for the
    // rotation; while routing stays on Wazi keeps them off and restores them when Routing is off.
    let trusted = unblock_trusted_warp(&cli);
    step_text(step, "Checking the current address…");
    if let Err(err) = ensure_proxy(&cli, port) {
        let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
        return Outcome {
            ok: false,
            summary: with_guidance(&err, WARP_TUNNEL_GUIDANCE),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed,
            wireguard: None,
        };
    }
    // The engine always points at the stable local gateway; WARP rotation swaps the exit behind
    // that gateway. With routing on, a verified swap restarts the engine so the fresh process
    // loads a clean free-tier state (the saved identity is purged in the restart hook after the
    // old engine stopped). With routing off no restart follows, so the purge happens inline.
    let gateway_port = match super::ensure_gateway(super::warp_upstream(port)) {
        Ok(gateway_port) => gateway_port,
        Err(err) => {
            let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
            return Outcome {
                ok: false,
                summary: format!("Rotation was not attempted. {}", sentence(&err)),
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: false,
                enable_routing: false,
                trusted_changed,
                wireguard: None,
            };
        }
    };
    let route = Route::Proxy(gateway_port);
    let current_trace = probe_route(route.clone(), Instant::now() + Duration::from_secs(8), Duration::from_secs(3))
        .ok()
        .filter(|trace| trace.is_complete() && trace.is_warp());
    let route_alive = current_trace.is_some();
    let mut before = current_trace.as_ref().map(|trace| trace.ip.clone()).unwrap_or_default();
    let mut ledger = super::load_ledger();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    if let Some(bucket) = bucket_key(&before) {
        visited.insert(bucket);
    }
    step_text(step, "Pass 1/3 - Checking the current connection and free usage...");
    let current = usage_probe::confirm_usage(&probe, route.clone(), &mut |line| step_text(step, line));
    match current_action(current, route_alive) {
        CurrentAction::AlreadyWorks => {
            if let Some(bucket) = bucket_key(&before) {
                ledger.mark_works(&bucket, ledger_now_ms());
                super::save_ledger(&ledger);
            }
            let restart_engine = prefs.enabled;
            if restart_engine {
                step_text(step, "Saved free sign-in will be cleared when the engine restarts.");
            } else {
                match purge_free_identity() {
                    Ok(true) => step_text(step, "Saved free sign-in cleared (other providers kept)."),
                    Ok(false) => {}
                    Err(err) => step_text(step, format!("Note: could not clear the saved free sign-in ({err}).")),
                }
            }
            let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
            return Outcome {
                ok: true,
                summary: format!(
                    "Free usage already works on the current address{}. No rotation was needed.",
                    if before.is_empty() { String::new() } else { format!(" ({before})") }
                ),
                report: Some(collect_report(Some(&cli), port)),
                restart_engine,
                enable_routing: false,
                trusted_changed,
                wireguard: None,
            };
        }
        CurrentAction::StopNonIp => {
            let detail = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
            let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
            let report = collect_report(Some(&cli), port);
            return Outcome {
                ok: false,
                summary: with_guidance(&detail, usage_probe::NON_IP_GUIDANCE),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed,
                wireguard: None,
            };
        }
        CurrentAction::StopUnverified => {
            let detail = "Free usage could not be verified on the current address with the bundled CLI, so rotation was not attempted.".to_owned();
            let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
            let report = collect_report(Some(&cli), port);
            return Outcome {
                ok: false,
                summary: with_guidance(
                    &detail,
                    "Check that the bundled CLI works and that the WARP tunnel is healthy, then try again.",
                ),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed,
                wireguard: None,
            };
        }
        CurrentAction::Rotate => {}
    }
    match current {
        Usage::QuotaLimited => {
            if let Some(bucket) = bucket_key(&before) {
                ledger.mark_quota(&bucket, ledger_now_ms());
            }
            step_text(step, "Pass 1/3 - This address hit the free-usage limit. Getting a fresh exit...");
        }
        Usage::IpBlocked => {
            if let Some(bucket) = bucket_key(&before) {
                ledger.mark_ip_blocked(&bucket, ledger_now_ms());
            }
            step_text(step, "Pass 1/3 - This address is blocked. Getting a fresh exit...");
        }
        _ => step_text(step, "Pass 1/3 - The current address did not answer. Getting a fresh exit..."),
    }
    let mut failure = "Rotation did not produce a new address.".to_owned();
    let mut extra = String::new();
    let mut probed = 0u32;
    let mut any_quota = false;
    let mut any_ip_blocked = false;
    let mut last_verdict: Option<Usage> = None;
    for attempt in 1..=3u32 {
        if attempt > 1 {
            let backoff = (4u64 << (attempt - 2)) + u64::from((attempt * 7) % 3);
            step_text(step, format!("Pass {attempt}/3 - Waiting {backoff}s before the next fresh registration..."));
            sleep_ms(backoff * 1000);
        }
        step_text(step, format!("Pass {attempt}/3 - Requesting a fresh WARP registration..."));
        if let Err(err) = fresh_registration(&cli) {
            failure = err;
            step_text(step, format!("Registration issue: {}", clean_warp_error(&failure)));
            extra = WARP_TUNNEL_GUIDANCE.to_owned();
            // Don't break on a recoverable registration/tunnel issue; try next attempt after repair.
            let _ = repair_warp_route(&cli, port);
            continue;
        }
        if let Err(err) = configure_proxy_retry(&cli, port) {
            let msg = clean_warp_error(&err);
            step_text(step, format!("Proxy settings issue: {msg} Repairing..."));
            let _ = restart_warp_service();
            for _ in 0..15 { if warp_json(&cli, &["settings"]).is_some() { break; } sleep_ms(800); }
            sleep_ms(1000);
            if let Err(err2) = configure_proxy_retry(&cli, port) {
                failure = format!("The new WARP registration was created, but proxy settings could not be applied: {}", clean_warp_error(&err2));
                extra = WARP_TUNNEL_GUIDANCE.to_owned();
                step_text(step, "Cloudflare WARP proxy settings could not be applied.");
                continue;
            }
        }
        if let Err(err) = connect_warp(&cli) {
            let msg = clean_warp_error(&err);
            step_text(step, format!("WARP connect issue: {msg} Repairing tunnel..."));
            // Port-taken / stuck tunnel: repair service and retry connect once.
            let _ = repair_warp_route(&cli, port);
            if let Err(err2) = connect_warp(&cli) {
                failure = format!("The new WARP registration was created, but WARP could not connect: {}", clean_warp_error(&err2));
                extra = WARP_TUNNEL_GUIDANCE.to_owned();
                step_text(step, "Cloudflare WARP could not connect with the new registration.");
                continue;
            }
        }
        step_text(step, format!("Pass {attempt}/3 - Waiting for the new address..."));
        let found = match wait_new_address(route.clone(), &before, Duration::from_secs(30)) {
            Ok(trace) => trace,
            Err(last_route) => {
                failure = format!("WARP connected, but a new address could not be confirmed: {}", sentence(&last_route));
                extra = WARP_TUNNEL_GUIDANCE.to_owned();
                step_text(step, "The address did not change. Repairing tunnel...");
                let _ = repair_warp_route(&cli, port);
                continue;
            }
        };
        let new_ip = found.ip.clone();
        let was = if before.is_empty() { "unknown".to_owned() } else { before.clone() };
        before = new_ip.clone();
        let Some(bucket) = bucket_key(&new_ip) else {
            failure = "WARP returned an address that is not a valid IP address.".to_owned();
            continue;
        };
        if visited.contains(&bucket) {
            step_text(step, format!("Pass {attempt}/3 - That address was already checked. Trying another fresh registration..."));
            continue;
        }
        if let Some(reason) = ledger.bucket_cooling_reason(&bucket, ledger_now_ms()) {
            visited.insert(bucket.clone());
            step_text(step, format!("Pass {attempt}/3 - New address is in a cooling bucket ({reason}). Trying another fresh registration..."));
            continue;
        }
        visited.insert(bucket.clone());
        probed += 1;
        step_text(step, format!("Pass {attempt}/3 - Verifying stable IP and free usage on {new_ip}..."));
        let mut verdict = usage_probe::confirm_usage(&probe, route.clone(), &mut |line| step_text(step, line));
        if matches!(verdict, Usage::Unverified) {
            // 502 / proxy-port-taken / stuck tunnel: repair and re-check once before burning the attempt.
            step_text(step, "Tunnel did not verify cleanly. Repairing WARP and re-checking...");
            match repair_warp_route(&cli, port) {
                Ok(repaired_port) => {
                    let route2 = Route::Proxy(repaired_port);
                    let _ = super::swap_gateway_upstream(super::warp_upstream(repaired_port));
                    let re = wait_new_address(route2.clone(), "", Duration::from_secs(15));
                    if let Ok(t) = re {
                        if !t.ip.is_empty() { before = t.ip.clone(); }
                    }
                    verdict = usage_probe::confirm_usage(&probe, route2, &mut |line| step_text(step, line));
                }
                Err(err) => {
                    step_text(step, format!("Repair did not complete: {}", clean_warp_error(&err)));
                }
            }
        }
        last_verdict = Some(verdict);
        let now = ledger_now_ms();
        match verdict {
            Usage::Works => {
                ledger.mark_works(&bucket, now);
                super::save_ledger(&ledger);
                step_text(step, "Free usage works on this WARP address.");
                match super::swap_gateway_upstream(super::warp_upstream(port)) {
                    Ok(_) => {
                        let remaining = super::drain_gateway_after_rotation(2_500);
                        if remaining > 0 {
                            step_text(
                                step,
                                format!(
                                    "{remaining} open connection(s) are finishing on the previous exit; new requests use the new WARP address."
                                ),
                            );
                        }
                        let restart_engine = prefs.enabled;
                        if restart_engine {
                            step_text(step, "Saved free sign-in will be cleared when the engine restarts.");
                        } else {
                            match purge_free_identity() {
                                Ok(true) => step_text(step, "Saved free sign-in cleared (other providers kept)."),
                                Ok(false) => step_text(step, "No saved free sign-in found to clear."),
                                Err(err) => step_text(
                                    step,
                                    format!("Note: could not clear the saved free sign-in ({err}). Rotation still applied."),
                                ),
                            }
                        }
                        return Outcome {
                            ok: true,
                            summary: format!("New egress address {new_ip} (was {was}); free usage works on this address."),
                            report: Some(collect_report(Some(&cli), port)),
                            restart_engine,
                            enable_routing: false,
                            trusted_changed: trusted,
                            wireguard: None,
                        };
                    }
                    Err(err) => {
                        failure = format!(
                            "Free usage works on {new_ip}, but the local gateway could not switch to it: {}",
                            sentence(&err)
                        );
                        extra = String::new();
                        break;
                    }
                }
            }
            Usage::QuotaLimited => {
                any_quota = true;
                ledger.mark_quota(&bucket, now);
                failure = "Every new address was still rate-limited for free usage.".to_owned();
                extra = usage_probe::QUOTA_GUIDANCE.to_owned();
                step_text(step, "Free usage is still limited on this address.");
            }
            Usage::IpBlocked => {
                any_ip_blocked = true;
                ledger.mark_ip_blocked(&bucket, now);
                failure = "Every new address was blocked by an IP-reputation check.".to_owned();
                extra = usage_probe::IP_BLOCK_GUIDANCE.to_owned();
                step_text(step, "This address is blocked by an IP-reputation check.");
            }
            Usage::NonIpRefusal => {
                failure = "The provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
                extra = usage_probe::NON_IP_GUIDANCE.to_owned();
                step_text(step, "The provider refused free usage for a non-IP reason; rotation stopped.");
                break;
            }
            Usage::Unverified => {
                failure = "Free usage could not be verified on the new address with the bundled CLI.".to_owned();
                extra = WARP_TUNNEL_GUIDANCE.to_owned();
                step_text(step, "Free usage could not be verified on this address.");
            }
        }
    }
    super::save_ledger(&ledger);
    if probed > 0
        && matches!(last_verdict, Some(Usage::QuotaLimited | Usage::IpBlocked))
    {
        if any_quota && any_ip_blocked {
            failure = "Every new address was rate-limited or blocked for free usage.".to_owned();
            extra = usage_probe::QUOTA_GUIDANCE.to_owned();
        } else if any_ip_blocked {
            failure = "Every new address was blocked by an IP-reputation check.".to_owned();
            extra = usage_probe::IP_BLOCK_GUIDANCE.to_owned();
        } else {
            failure = "Every new address was still rate-limited for free usage.".to_owned();
            extra = usage_probe::QUOTA_GUIDANCE.to_owned();
        }
    }
    // A failed rotation may have left WARP disconnected or without a healthy tunnel. Restore a
    // working proxy and bump the gateway generation so connections opened on an earlier exit are
    // reaped once idle; the next automatic attempt can rotate again.
    step_text(step, "Rotation failed — restoring the WARP proxy…");
    let restored_port = restore_warp_route(&cli, port).unwrap_or(port);
    let _ = super::swap_gateway_upstream(super::warp_upstream(restored_port));
    let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
    let report = collect_report(Some(&cli), restored_port);
    if extra.is_empty() && !report.tunnel_ok {
        extra = WARP_TUNNEL_GUIDANCE.to_owned();
    }
    Outcome {
        ok: false,
        summary: with_guidance(&failure, &extra),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed,
        wireguard: None,
    }
}

fn enable_failed(cli: &Path, port: u16, reason: &str, trusted: u8) -> Outcome {
    restore_trusted_warp(cli, trusted);
    let report = collect_report(Some(cli), port);
    Outcome {
        ok: false,
        summary: format!("Routing was not turned on. {}", with_guidance(reason, WARP_TUNNEL_GUIDANCE)),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn job_repair(prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    if prefs.backend != Backend::Warp {
        return fail_outcome(
            "Repair WARP is only for the Cloudflare WARP backend.",
            Some(match prefs.backend {
                Backend::Proxy => proxy_report(&prefs),
                Backend::Tor => tor_report(&prefs),
                Backend::WireGuard => wireguard_report(&prefs),
                Backend::Warp => Report::default(),
            }),
        );
    }
    let port = prefs.port;
    let Some(cli) = resolve_cli() else {
        return fail_outcome(
            "Cloudflare WARP is not installed. Use Install Cloudflare WARP first.",
            Some(collect_report(None, port)),
        );
    };
    let trusted = unblock_trusted_warp(&cli);
    step_text(step, "Checking the Cloudflare WARP route...");
    step_text(step, "Trying a safe reconnect (no admin prompt)...");
    match repair_warp_route(&cli, port) {
        Ok(repaired_port) => {
            let report = collect_report(Some(&cli), repaired_port);
            if report.tunnel_ok {
                let trusted_changed = keep_or_restore_trusted(&cli, trusted, prefs.enabled);
                return Outcome {
                    ok: true,
                    summary: format!(
                        "Cloudflare WARP repaired. The tunnel is healthy on 127.0.0.1:{repaired_port} ({}).",
                        report.ip
                    ),
                    report: Some(report),
                    restart_engine: prefs.enabled,
                    enable_routing: false,
                    trusted_changed,
                    wireguard: None,
                };
            }
            restore_trusted_warp(&cli, trusted);
            let why = if report.detail.is_empty() {
                format!("the tunnel on 127.0.0.1:{repaired_port} is still not healthy")
            } else {
                sentence(&report.detail)
            };
            Outcome {
                ok: false,
                summary: format!(
                    "The Cloudflare WARP service restarted, but {why} {WARP_TUNNEL_GUIDANCE}"
                ),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: None,
            }
        }
        Err(err) => {
            restore_trusted_warp(&cli, trusted);
            Outcome {
                ok: false,
                summary: with_guidance(&err, WARP_TUNNEL_GUIDANCE),
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: None,
            }
        }
    }
}

fn job_enable(prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    match prefs.backend {
        Backend::Warp => warp_enable(&prefs, step),
        Backend::Proxy => proxy_enable(&prefs, step),
        Backend::Tor => tor_enable(&prefs, step),
        Backend::WireGuard => wireguard_enable(&prefs, step),
    }
}

fn warp_enable(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let port = prefs.port;
    let Some(cli) = resolve_cli() else {
        return Outcome {
            ok: false,
            summary: "Cloudflare WARP is not installed. Install Cloudflare WARP first; routing was not turned on.".into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
            wireguard: None,
        };
    };
    // A home router on Ethernet is often a WARP "trusted network" where WARP switches itself off;
    // switch that off while routing is on so the connection attempt is not undone by WARP.
    let trusted = unblock_trusted_warp(&cli);
    step_text(step, "Preparing the Cloudflare WARP local proxy…");
    if let Err(err) = ensure_proxy(&cli, port) {
        return enable_failed(&cli, port, &err, trusted);
    }
    step_text(step, "Checking the route through Cloudflare WARP…");
    let route = Route::Proxy(port);
    let mut verdict = verify_route(route.clone(), Duration::from_secs(22), PROBE_TIMEOUT);
    if !verdict.route_ok() && warp_connected(&cli) {
        // WARP says connected but nothing answers through its local proxy. A fresh WARP session
        // usually brings the tunnel back, so reconnect once before giving up.
        step_text(step, "WARP is connected, but the route did not answer yet. Reconnecting WARP once…");
        let _ = warp(&cli, &["disconnect"]);
        sleep_ms(1_200);
        match ensure_proxy(&cli, port) {
            Ok(()) => {
                step_text(step, "Checking the route again after reconnecting…");
                verdict = verify_route(route.clone(), Duration::from_secs(30), PROBE_TIMEOUT);
            }
            Err(err) => return enable_failed(&cli, port, &err, trusted),
        }
    }
    if verdict.route_ok() {
        let report = collect_report(Some(&cli), port);
        if report.tunnel_ok {
            return Outcome {
                ok: true,
                summary: format!(
                    "Routing on. Cloudflare WARP proxy is connected on 127.0.0.1:{} ({}).",
                    report.port, report.ip
                ),
                report: Some(report),
                restart_engine: true,
                enable_routing: true,
                trusted_changed: trusted,
                wireguard: None,
            };
        }
    }
    restore_trusted_warp(&cli, trusted);
    // Leave WARP in as healthy a state as possible for the next attempt.
    let _ = restore_warp_route(&cli, port);
    let report = collect_report(Some(&cli), port);
    let head = if report.connected {
        format!(
            "Routing was not turned on. Cloudflare WARP connected, but traffic did not pass through 127.0.0.1:{port}."
        )
    } else {
        format!(
            "Routing was not turned on. Cloudflare WARP lost its connection before traffic passed through 127.0.0.1:{port}."
        )
    };
    let head = if verdict.detail.is_empty() {
        head
    } else {
        format!("{head} {}", sentence(&verdict.detail))
    };
    Outcome {
        ok: false,
        summary: format!("{head} {WARP_TUNNEL_GUIDANCE}"),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

#[cfg(windows)]
fn ps_quote_single(value: &str) -> String {
    value.replace('\'', "''")
}

/// Runs `exe` elevated with `arg_line` through PowerShell, returning its exit error text.
#[cfg(windows)]
fn run_elevated(exe: &Path, arg_line: &str) -> Result<(), String> {
    let script = format!(
        "$ErrorActionPreference='Stop'; try {{ $p=Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode }} catch {{ Write-Output $_.Exception.Message; exit 1 }}",
        ps_quote_single(&exe.to_string_lossy()),
        ps_quote_single(arg_line)
    );
    let (code, stdout, stderr) = run_full("powershell", &["-NoProfile", "-NonInteractive", "-Command", &script]);
    if code == Some(0) {
        return Ok(());
    }
    let detail = format!("{}{}", stdout.trim(), stderr.trim());
    if detail.is_empty() {
        Err("the elevation prompt was cancelled or the command failed".into())
    } else {
        Err(brief(&detail))
    }
}

/// Runs `program` as root on Unix: directly when already root, otherwise through polkit
/// (`pkexec`) or non-interactive `sudo -n`. Returns the exit code and captured output.
#[cfg(not(windows))]
fn run_elevated_output(program: &str, args: &[&str]) -> Result<(Option<i32>, String, String), String> {
    if is_root() {
        return Ok(run_full(program, args));
    }
    if let Some(pkexec) = unix_tool_path("pkexec") {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push(program);
        full.extend_from_slice(args);
        return Ok(run_full(&pkexec.to_string_lossy(), &full));
    }
    if let Some(sudo) = unix_tool_path("sudo") {
        let mut full = Vec::with_capacity(args.len() + 2);
        full.push("-n");
        full.push(program);
        full.extend_from_slice(args);
        return Ok(run_full(&sudo.to_string_lossy(), &full));
    }
    Err(format!(
        "administrator rights are needed to run `{program}`, but neither pkexec nor sudo was found"
    ))
}

/// Runs a command elevated on Unix, turning a failed or cancelled prompt into a readable error.
#[cfg(not(windows))]
fn run_elevated(program: &str, args: &[&str]) -> Result<(), String> {
    let (code, out, err) = run_elevated_output(program, args)?;
    if code == Some(0) {
        return Ok(());
    }
    Err(command_failure(&out, &err))
}

#[cfg(not(windows))]
fn is_root() -> bool {
    run_full("id", &["-u"]).1.trim() == "0"
}

/// Resolves an executable on Unix through `PATH` and the usual system directories.
#[cfg(not(windows))]
fn unix_tool_path(name: &str) -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    for dir in ["/usr/bin", "/usr/local/bin", "/usr/sbin", "/usr/local/sbin", "/bin", "/sbin"] {
        let path = PathBuf::from(dir).join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

pub(crate) fn wait_new_address_any(route: Route, before: &str, budget: Duration) -> Result<Trace, String> {
    let mut last_route;
    let deadline = Instant::now() + budget;
    loop {
        match probe_route(route.clone(), deadline, Duration::from_secs(4)) {
            Ok(trace) if trace.is_complete() && (before.is_empty() || trace.ip != before) => return Ok(trace),
            Ok(trace) if trace.is_complete() => last_route = format!("the address stayed {}", trace.ip),
            Ok(_) => last_route = "the reply was incomplete".to_owned(),
            Err(err) => last_route = err,
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        sleep_ms((deadline - now).min(Duration::from_millis(800)).as_millis() as u64);
    }
    Err(last_route)
}

fn verify_complete_changed(route: Route, before: &str, budget: Duration, max_each: Duration) -> Verdict {
    let deadline = Instant::now() + budget;
    let mut trace = Trace::default();
    let mut detail;
    loop {
        match probe_route(route.clone(), deadline, max_each) {
            Ok(found) => {
                if found.is_complete() && (before.is_empty() || found.ip != before) {
                    return Verdict { trace: found, detail: String::new() };
                }
                detail = if found.is_complete() {
                    format!(
                        "Traffic still leaves from the previous address ({}), so the new route is not carrying it.",
                        found.ip
                    )
                } else {
                    "The route probe reply was incomplete.".to_owned()
                };
                trace = found;
            }
            Err(err) => detail = sentence(&err),
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        sleep_ms((deadline - now).min(Duration::from_millis(900)).as_millis() as u64);
    }
    Verdict { trace, detail }
}

#[cfg(windows)]
fn wireguard_tool(name: &str) -> Option<PathBuf> {
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(var) {
            let path = PathBuf::from(pf).join("WireGuard").join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let (ok, out) = run("where", &[name]);
    if ok
        && let Some(line) = out.lines().map(str::trim).find(|l| !l.is_empty())
    {
        let path = PathBuf::from(line);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

#[cfg(windows)]
fn wireguard_exe() -> Option<PathBuf> {
    wireguard_tool("wireguard.exe")
}

#[cfg(windows)]
fn wg_exe() -> Option<PathBuf> {
    wireguard_tool("wg.exe")
}

#[cfg(not(windows))]
fn wireguard_exe() -> Option<PathBuf> {
    unix_tool_path("wg-quick")
}

#[cfg(not(windows))]
fn wg_exe() -> Option<PathBuf> {
    unix_tool_path("wg")
}

fn wg_tunnel_active(tunnel: &str) -> bool {
    #[cfg(target_os = "linux")]
    if Path::new("/sys/class/net").join(tunnel).exists() {
        return true;
    }
    let Some(wg) = wg_exe() else { return false };
    run(&wg.to_string_lossy(), &["show", tunnel, "latest-handshakes"]).0
}

fn handshake_fresh(out: &str) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for line in out.lines() {
        if let Some(stamp) = line.split_whitespace().last().and_then(|s| s.parse::<u64>().ok())
            && stamp > 0
            && now.saturating_sub(stamp) <= 180
        {
            return true;
        }
    }
    false
}

fn wg_handshake_recent(tunnel: &str) -> bool {
    let Some(wg) = wg_exe() else { return false };
    let (ok, out) = run(&wg.to_string_lossy(), &["show", tunnel, "latest-handshakes"]);
    ok && handshake_fresh(&out)
}

/// Non-elevated readiness for status displays: on Linux a running interface is visible in sysfs
/// even when `wg show` needs root, so a healthy tunnel is not reported as missing a handshake.
fn wg_status_verified(tunnel: &str) -> bool {
    if wg_handshake_recent(tunnel) {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/sys/class/net").join(tunnel).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Like [`wg_handshake_recent`], but on Unix reuses the still-cached elevation from `wg-quick`
/// when reading the WireGuard device directly needs `CAP_NET_ADMIN` (root).
fn wg_handshake_recent_elevated(tunnel: &str) -> bool {
    if wg_handshake_recent(tunnel) {
        return true;
    }
    #[cfg(not(windows))]
    {
        let Some(wg) = wg_exe() else { return false };
        match run_elevated_output(&wg.to_string_lossy(), &["show", tunnel, "latest-handshakes"]) {
            Ok((Some(0), out, _)) => handshake_fresh(&out),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        let _ = tunnel;
        false
    }
}

fn wg_config_summary(prefs: &Prefs) -> Result<wazi_egress::wireguard::ConfigSummary, String> {
    let path_text = prefs.wg_config.trim();
    if path_text.is_empty() {
        return Err("Enter the path to a full-tunnel WireGuard .conf file first.".into());
    }
    let path = Path::new(path_text);
    if !path.is_file() {
        return Err(format!("WireGuard config file not found at {path_text}."));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("Could not read the WireGuard config: {err}"))?;
    wazi_egress::wireguard::validate_config(path, &text)
}

#[cfg(windows)]
fn wireguard_activate(conf: &Path, tunnel: &str) -> Result<(), String> {
    let exe = wireguard_exe()
        .ok_or_else(|| "WireGuard for Windows is not installed (wireguard.exe was not found).".to_owned())?;
    let conf_text = conf.to_string_lossy().replace('"', "");
    let arg_line = format!("/installtunnelservice \"{conf_text}\"");
    let _ = tunnel;
    run_elevated(&exe, &arg_line).map_err(|err| format!("WireGuard tunnel could not be installed: {err}"))
}

#[cfg(windows)]
fn wireguard_deactivate(tunnel: &str) -> Result<(), String> {
    let exe = wireguard_exe()
        .ok_or_else(|| "WireGuard for Windows is not installed (wireguard.exe was not found).".to_owned())?;
    run_elevated(&exe, &format!("/uninstalltunnelservice \"{tunnel}\""))
        .map_err(|err| format!("WireGuard tunnel could not be removed: {err}"))
}

#[cfg(not(windows))]
fn wireguard_activate(conf: &Path, _tunnel: &str) -> Result<(), String> {
    let exe = wireguard_exe().ok_or_else(|| {
        "WireGuard tools are not installed (wg-quick was not found). Install the wireguard-tools package first."
            .to_owned()
    })?;
    let exe_s = exe.to_string_lossy().into_owned();
    let conf_s = conf.to_string_lossy().into_owned();
    run_elevated(&exe_s, &["up", &conf_s])
        .map_err(|err| format!("WireGuard tunnel could not be started: {err}"))
}

#[cfg(not(windows))]
fn wireguard_deactivate(tunnel: &str) -> Result<(), String> {
    let ip_remove = || -> Result<(), String> {
        let ip = unix_tool_path("ip")
            .ok_or_else(|| "the ip command was not found".to_owned())?;
        run_elevated(&ip.to_string_lossy(), &["link", "delete", "dev", tunnel])
    };
    let Some(exe) = wireguard_exe() else {
        return ip_remove().map_err(|err| format!("WireGuard tunnel could not be removed: {err}"));
    };
    match run_elevated(&exe.to_string_lossy(), &["down", tunnel]) {
        Ok(()) => Ok(()),
        Err(first) => ip_remove().map_err(|second| {
            format!("WireGuard tunnel could not be removed: {first}; fallback failed: {second}")
        }),
    }
}

fn wait_wg_ready(tunnel: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if wg_tunnel_active(tunnel) && wg_handshake_recent_elevated(tunnel) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep_ms(600);
    }
}

fn proxy_report_light(prefs: &Prefs) -> Report {
    Report {
        backend: "proxy".into(),
        mode: super::proxy_mode_label_for(prefs, None),
        ..Report::default()
    }
}

fn proxy_report(prefs: &Prefs) -> Report {
    let mut report = proxy_report_light(prefs);
    let active = match prefs.active_proxy() {
        Ok(active) => active,
        Err(err) => {
            report.detail = sentence(&err);
            return report;
        }
    };
    report.mode = super::proxy_mode_label_for(prefs, Some(&active));
    let spec = match ProxySpec::parse(&active) {
        Ok(spec) => spec,
        Err(err) => {
            report.detail = sentence(&err);
            return report;
        }
    };
    // A short-lived gateway handles HTTP, HTTPS and SOCKS proxies (including remote DNS) the same
    // way the engine's stable gateway does, and is shut down when this probe returns.
    let gateway = match wazi_egress::gateway::Gateway::start() {
        Ok(gateway) => gateway,
        Err(err) => {
            report.detail = sentence(&err);
            return report;
        }
    };
    gateway.set_upstream(spec);
    match probe_route(Route::Proxy(gateway.port()), Instant::now() + Duration::from_secs(6), Duration::from_secs(3)) {
        Ok(trace) => {
            report.connected = trace.is_complete();
            report.ip = trace.ip;
            report.warp = trace.warp;
            if !report.connected {
                report.detail = "The proxy replied without a complete Cloudflare trace.".into();
            }
        }
        Err(err) => report.detail = sentence(&err),
    }
    report
}

fn tor_report_light(prefs: &Prefs) -> Report {
    Report {
        backend: "tor".into(),
        mode: format!("Tor · 127.0.0.1:{}", prefs.tor_port),
        port: prefs.tor_port,
        ..Report::default()
    }
}

fn tor_report(prefs: &Prefs) -> Report {
    let mut report = tor_report_light(prefs);
    if !super::address_listening("127.0.0.1", prefs.tor_port) {
        report.detail = format!(
            "Tor is not listening on 127.0.0.1:{}. Start Tor (or Tor Browser) and set the Tor SOCKS port.",
            prefs.tor_port
        );
        return report;
    }
    let gateway = match wazi_egress::gateway::Gateway::start() {
        Ok(gateway) => gateway,
        Err(err) => {
            report.detail = sentence(&err);
            return report;
        }
    };
    gateway.set_upstream(super::tor_upstream(prefs.tor_port));
    match probe_route(Route::Proxy(gateway.port()), Instant::now() + Duration::from_secs(10), Duration::from_secs(4)) {
        Ok(trace) => {
            report.connected = trace.is_complete();
            report.ip = trace.ip;
            report.warp = trace.warp;
            if !report.connected {
                report.detail = "Tor replied without a complete Cloudflare trace.".into();
            }
        }
        Err(err) => report.detail = sentence(&err),
    }
    report
}

fn wireguard_report(prefs: &Prefs) -> Report {
    let mut report = Report { backend: "wireguard".into(), mode: "WireGuard".into(), ..Report::default() };
    let tunnel = if prefs.wg_tunnel.trim().is_empty() {
        match wg_config_summary(prefs) {
            Ok(summary) => summary.tunnel,
            Err(err) => {
                report.detail = sentence(&err);
                return report;
            }
        }
    } else {
        prefs.wg_tunnel.trim().to_owned()
    };
    report.mode = format!("WireGuard · {tunnel}");
    if wireguard_exe().is_none() || wg_exe().is_none() {
        report.detail = "WireGuard tools are not installed. Install WireGuard (wireguard-tools) first.".into();
        return report;
    }
    if !wg_tunnel_active(&tunnel) {
        report.detail = format!("WireGuard tunnel '{tunnel}' is not running. Turn Routing on to start it.");
        return report;
    }
    if !wg_status_verified(&tunnel) {
        report.detail = format!("WireGuard tunnel '{tunnel}' has no recent handshake.");
        return report;
    }
    report.connected = true;
    match probe_route(Route::Direct, Instant::now() + Duration::from_secs(6), Duration::from_secs(3)) {
        Ok(trace) => {
            report.connected = trace.is_complete();
            report.ip = trace.ip;
            report.warp = trace.warp;
            if !report.connected {
                report.detail = "The route probe reply was incomplete.".into();
            }
        }
        Err(err) => {
            report.connected = false;
            report.detail = sentence(&err);
        }
    }
    report
}

fn proxy_status(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking the proxy status…");
    // Resolve and persist the active candidate first so a template pool keeps one session token
    // between the status probe and the engine gateway.
    let mut working = prefs.clone();
    let _ = working.ensure_proxy_active();
    let report = proxy_report(&working);
    let ok = report.detail.is_empty() || report.connected;
    Outcome {
        ok,
        summary: if ok { "Proxy status refreshed.".into() } else { format!("Proxy check: {}", report.detail) },
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn tor_status(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking the Tor status…");
    let report = tor_report(prefs);
    let ok = report.detail.is_empty() || report.connected;
    Outcome {
        ok,
        summary: if ok { "Tor status refreshed.".into() } else { format!("Tor check: {}", report.detail) },
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn wireguard_status(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking the WireGuard status…");
    let report = wireguard_report(prefs);
    let ok = report.detail.is_empty() || report.connected;
    Outcome {
        ok,
        summary: if ok { "WireGuard status refreshed.".into() } else { format!("WireGuard check: {}", report.detail) },
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn proxy_enable(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let mut working = prefs.clone();
    let active = match working.ensure_proxy_active() {
        Ok(active) => active,
        Err(err) => {
            return fail_outcome(
                format!("Routing was not turned on. {}", sentence(&err)),
                Some(proxy_report_light(&working)),
            );
        }
    };
    let spec = match ProxySpec::parse(&active) {
        Ok(spec) => spec,
        Err(err) => {
            return fail_outcome(
                format!("Routing was not turned on. {}", sentence(&err)),
                Some(proxy_report_light(&working)),
            );
        }
    };
    // Verify on a short-lived test gateway first. The engine's stable gateway is only started or
    // switched to this proxy after the route is confirmed, so a failed enable leaves any
    // existing route untouched.
    step_text(step, format!("Testing the route through {}…", spec.redacted()));
    let test_gateway = match wazi_egress::gateway::Gateway::start() {
        Ok(gateway) => gateway,
        Err(err) => {
            return fail_outcome(
                format!("Routing was not turned on. {}", sentence(&err)),
                Some(proxy_report_light(&working)),
            );
        }
    };
    test_gateway.set_upstream(spec.clone());
    let verdict = verify_route_any(Route::Proxy(test_gateway.port()), Duration::from_secs(22), PROBE_TIMEOUT);
    let mut report = Report {
        backend: "proxy".into(),
        mode: super::proxy_mode_label_for(&working, Some(&active)),
        ..Report::default()
    };
    report.ip = verdict.trace.ip.clone();
    report.warp = verdict.trace.warp.clone();
    if verdict.complete_ok() {
        report.connected = true;
        // Promote: start or switch the stable gateway to the verified proxy only now.
        if let Err(err) = super::ensure_gateway(spec.clone()) {
            report.connected = false;
            report.detail = sentence(&err);
            return fail_outcome(
                format!(
                    "Routing was not turned on. The proxy passed its check, but the local gateway could not start: {}",
                    report.detail
                ),
                Some(report),
            );
        }
        drop(test_gateway);
        // Enabling checks the transport only (no CLI probe), so it marks the candidate healthy and
        // records the bucket as seen but never claims the bucket's quota was verified as working.
        let mut ledger = super::load_ledger();
        let now = ledger_now_ms();
        ledger.mark_candidate_ok(&candidate_key(&active));
        if let Some(bucket) = bucket_key(&verdict.trace.ip) {
            ledger.mark_seen(&bucket, now);
        }
        super::save_ledger(&ledger);
        return Outcome {
            ok: true,
            summary: format!("Routing on. Traffic is going through {} ({}).", spec.redacted(), verdict.trace.ip),
            report: Some(report),
            restart_engine: true,
            enable_routing: true,
            trusted_changed: 0,
            wireguard: None,
        };
    }
    drop(test_gateway);
    let mut ledger = super::load_ledger();
    ledger.mark_candidate_failure(&candidate_key(&active), ledger_now_ms());
    super::save_ledger(&ledger);
    report.detail = if verdict.detail.is_empty() {
        "The proxy did not return a complete Cloudflare trace.".into()
    } else {
        verdict.detail.clone()
    };
    fail_outcome(
        format!("Routing was not turned on. Traffic did not pass through the proxy. {}", sentence(&report.detail)),
        Some(report),
    )
}

fn tor_enable(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let port = prefs.tor_port;
    if !super::address_listening("127.0.0.1", port) {
        return fail_outcome(
            format!(
                "Routing was not turned on. Tor is not listening on 127.0.0.1:{port}. Start Tor (or Tor Browser) and make sure its SOCKS port is {port}."
            ),
            Some(tor_report_light(prefs)),
        );
    }
    // Verify on a short-lived test gateway first, so the engine's stable gateway is only started
    // or switched to Tor after the route is confirmed.
    step_text(step, format!("Testing the route to Tor on 127.0.0.1:{port}…"));
    let test_gateway = match wazi_egress::gateway::Gateway::start() {
        Ok(gateway) => gateway,
        Err(err) => {
            return fail_outcome(
                format!("Routing was not turned on. {}", sentence(&err)),
                Some(tor_report_light(prefs)),
            );
        }
    };
    test_gateway.set_upstream(super::tor_upstream(port));
    step_text(step, "Checking the route through Tor…");
    let verdict = verify_route_any(Route::Proxy(test_gateway.port()), Duration::from_secs(24), PROBE_TIMEOUT);
    let mut report = tor_report_light(prefs);
    report.ip = verdict.trace.ip.clone();
    report.warp = verdict.trace.warp.clone();
    if verdict.complete_ok() {
        report.connected = true;
        if let Err(err) = super::ensure_gateway(super::tor_upstream(port)) {
            report.connected = false;
            report.detail = sentence(&err);
            return fail_outcome(
                format!(
                    "Routing was not turned on. Tor answered, but the local gateway could not start: {}",
                    report.detail
                ),
                Some(report),
            );
        }
        drop(test_gateway);
        return Outcome {
            ok: true,
            summary: format!("Routing on. Traffic is going through Tor ({}).", verdict.trace.ip),
            report: Some(report),
            restart_engine: true,
            enable_routing: true,
            trusted_changed: 0,
            wireguard: None,
        };
    }
    drop(test_gateway);
    report.detail = if verdict.detail.is_empty() {
        "Tor did not return a complete Cloudflare trace.".into()
    } else {
        verdict.detail.clone()
    };
    fail_outcome(
        format!("Routing was not turned on. Traffic did not pass through Tor. {}", sentence(&report.detail)),
        Some(report),
    )
}

pub(crate) fn tor_control_port(socks_port: u16) -> u16 {
    match socks_port {
        9050 => 9051,
        9150 => 9151,
        other => other.saturating_add(1),
    }
}

fn wireguard_enable(prefs: &Prefs, step: &dyn Fn(Msg)) -> Outcome {
    let mut report = Report { backend: "wireguard".into(), mode: "WireGuard".into(), ..Report::default() };
    let config = match wg_config_summary(prefs) {
        Ok(config) => config,
        Err(err) => {
            report.detail = sentence(&err);
            return fail_outcome(format!("Routing was not turned on. {}", sentence(&err)), Some(report));
        }
    };
    let tunnel = if prefs.wg_tunnel.trim().is_empty() {
        config.tunnel.clone()
    } else {
        prefs.wg_tunnel.trim().to_owned()
    };
    if let Err(err) = wazi_egress::wireguard::validate_tunnel_name(&tunnel) {
        report.detail = sentence(&err);
        return fail_outcome(format!("Routing was not turned on. {}", sentence(&err)), Some(report));
    }
    report.mode = format!("WireGuard · {tunnel}");
    if wireguard_exe().is_none() || wg_exe().is_none() {
        report.detail = "WireGuard tools are not installed. Install WireGuard (wireguard-tools) first.".into();
        return fail_outcome(format!("Routing was not turned on. {}", report.detail), Some(report));
    }
    let preexisting = wg_tunnel_active(&tunnel);
    let baseline = if preexisting {
        String::new()
    } else {
        step_text(step, "Recording the current address before starting the tunnel…");
        match probe_route(Route::Direct, Instant::now() + Duration::from_secs(6), Duration::from_secs(3)) {
            Ok(trace) if trace.is_complete() => trace.ip,
            _ => String::new(),
        }
    };
    let mut started = preexisting;
    if !preexisting {
        step_text(step, format!("Starting WireGuard tunnel '{tunnel}' — approve the administrator prompt…"));
        let conf = PathBuf::from(prefs.wg_config.trim());
        if let Err(err) = wireguard_activate(&conf, &tunnel) {
            report.detail = sentence(&err);
            return Outcome {
                ok: false,
                summary: format!("Routing was not turned on. {}", sentence(&err)),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: Some((tunnel, false)),
            };
        }
        started = true;
        step_text(step, "Waiting for the WireGuard handshake…");
        if !wait_wg_ready(&tunnel, Duration::from_secs(15)) {
            step_text(step, "No handshake arrived — removing the tunnel again…");
            let _ = wireguard_deactivate(&tunnel);
            report.detail = "WireGuard was installed but did not complete a handshake within 15 seconds.".into();
            return Outcome {
                ok: false,
                summary: "Routing was not turned on. WireGuard did not complete a handshake within 15 seconds, so the tunnel was removed again.".into(),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: Some((tunnel, false)),
            };
        }
    } else {
        step_text(step, format!("WireGuard tunnel '{tunnel}' is already running — checking its handshake…"));
        if !wg_handshake_recent_elevated(&tunnel) {
            report.detail = format!("WireGuard tunnel '{tunnel}' has no recent handshake.");
            return Outcome {
                ok: false,
                summary: format!("Routing was not turned on. WireGuard tunnel '{tunnel}' is running but has no recent handshake."),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: Some((tunnel, false)),
            };
        }
    }
    step_text(step, "Checking traffic through the WireGuard tunnel…");
    let verdict = if preexisting {
        verify_route_any(Route::Direct, Duration::from_secs(18), PROBE_TIMEOUT)
    } else {
        verify_complete_changed(Route::Direct, &baseline, Duration::from_secs(18), PROBE_TIMEOUT)
    };
    if verdict.complete_ok() {
        report.connected = true;
        report.ip = verdict.trace.ip.clone();
        report.warp = verdict.trace.warp.clone();
        let summary = if preexisting {
            format!("Routing on. WireGuard tunnel '{tunnel}' was already running and is carrying traffic ({}).", verdict.trace.ip)
        } else {
            format!("Routing on. WireGuard tunnel '{tunnel}' started and is carrying traffic ({}).", verdict.trace.ip)
        };
        return Outcome {
            ok: true,
            summary,
            report: Some(report),
            restart_engine: true,
            enable_routing: true,
            trusted_changed: 0,
            wireguard: Some((tunnel, started)),
        };
    }
    report.ip = verdict.trace.ip.clone();
    report.warp = verdict.trace.warp.clone();
    report.detail = if verdict.detail.is_empty() {
        "Traffic did not pass through the WireGuard tunnel.".into()
    } else {
        verdict.detail.clone()
    };
    if started && !preexisting {
        step_text(step, "Removing the WireGuard tunnel because the route check failed…");
        let _ = wireguard_deactivate(&tunnel);
        started = false;
    }
    let summary = if preexisting {
        format!("Routing was not turned on. WireGuard tunnel '{tunnel}' is running but traffic did not pass through it. {}", sentence(&report.detail))
    } else {
        format!("Routing was not turned on. {}", sentence(&report.detail))
    };
    Outcome {
        ok: false,
        summary,
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: Some((tunnel, started)),
    }
}

/// Verifies the active WireGuard tunnel is running with a recent handshake; returns its name.
pub(crate) fn wireguard_ready(prefs: &Prefs) -> Result<String, String> {
    let tunnel = if prefs.wg_tunnel.trim().is_empty() {
        wg_config_summary(prefs)?.tunnel
    } else {
        prefs.wg_tunnel.trim().to_owned()
    };
    if wireguard_exe().is_none() || wg_exe().is_none() {
        return Err("WireGuard tools are not installed (install wireguard-tools).".into());
    }
    if !wg_tunnel_active(&tunnel) {
        return Err(format!("WireGuard tunnel '{tunnel}' is not running."));
    }
    if !wg_handshake_recent_elevated(&tunnel) {
        return Err(format!("WireGuard tunnel '{tunnel}' has no recent handshake."));
    }
    Ok(tunnel)
}

fn light_report(prefs: &Prefs, tunnel_hint: Option<&str>) -> Report {
    match prefs.backend {
        Backend::Warp => {
            let cli = resolve_cli();
            base_report(cli.as_deref(), prefs.port)
        }
        Backend::Proxy => proxy_report_light(prefs),
        Backend::Tor => tor_report_light(prefs),
        Backend::WireGuard => {
            let tunnel = tunnel_hint.unwrap_or_else(|| {
                if prefs.wg_tunnel.trim().is_empty() {
                    ""
                } else {
                    prefs.wg_tunnel.trim()
                }
            });
            Report {
                backend: "wireguard".into(),
                mode: if tunnel.is_empty() {
                    "WireGuard".into()
                } else {
                    format!("WireGuard · {tunnel}")
                },
                ..Report::default()
            }
        }
    }
}

fn job_deactivate(
    prefs: &Prefs,
    step: &dyn Fn(Msg),
    restore_trusted: u8,
    wireguard: Option<String>,
) -> Outcome {
    let mut notes: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    if restore_trusted != 0 {
        step_text(step, "Restoring Cloudflare WARP trusted-network settings…");
        match resolve_cli() {
            Some(cli) => {
                restore_trusted_warp(&cli, restore_trusted);
                notes.push("WARP trusted-network auto-off restored.".to_owned());
            }
            None => notes.push("WARP trusted-network settings could not be restored because warp-cli.exe was not found.".to_owned()),
        }
    }
    let removed_tunnel = wireguard.filter(|tunnel| !tunnel.trim().is_empty());
    if let Some(tunnel) = removed_tunnel.as_deref() {
        step_text(step, format!("Removing WireGuard tunnel '{tunnel}' — approve the administrator prompt…"));
        match wireguard_deactivate(tunnel) {
            Ok(()) => notes.push(format!("WireGuard tunnel '{tunnel}' removed.")),
            Err(err) => failures.push(err),
        }
    }
    super::stop_gateway();
    let report = light_report(prefs, removed_tunnel.as_deref());
    let mut summary = "Routing off.".to_owned();
    if failures.is_empty() {
        for note in &notes {
            summary.push(' ');
            summary.push_str(note);
        }
    } else {
        summary.push(' ');
        summary.push_str(&failures.join(" "));
    }
    Outcome {
        ok: failures.is_empty(),
        summary,
        report: Some(report),
        restart_engine: true,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

/// Live check used by the UI's background watchdog: is the enabled backend still reachable?
pub(crate) fn egress_alive(prefs: &Prefs) -> bool {
    if !prefs.enabled {
        return false;
    }
    match prefs.backend {
        Backend::Warp => {
            let Some(cli) = resolve_cli() else { return false };
            match warp_mode(&cli) {
                Some(WarpMode::Proxy(port))
                    if port == prefs.port && warp_connected(&cli) && super::proxy_listening(port) =>
                {
                    match probe_route(
                        Route::Proxy(port),
                        Instant::now() + Duration::from_secs(8),
                        Duration::from_secs(4),
                    ) {
                        Ok(trace) => trace.is_warp(),
                        Err(_) => false,
                    }
                }
                _ => false,
            }
        }
        Backend::Proxy => match prefs.active_proxy() {
            Ok(active) => match ProxySpec::parse(&active) {
                Ok(spec) => super::address_listening(&spec.host, spec.port),
                Err(_) => false,
            },
            Err(_) => false,
        },
        Backend::Tor => super::address_listening("127.0.0.1", prefs.tor_port),
        Backend::WireGuard => {
            let tunnel = if prefs.wg_tunnel.trim().is_empty() {
                match wg_config_summary(prefs) {
                    Ok(summary) => summary.tunnel,
                    Err(_) => return false,
                }
            } else {
                prefs.wg_tunnel.trim().to_owned()
            };
            wg_tunnel_active(&tunnel) && wg_status_verified(&tunnel)
        }
    }
}

/// Downloads Cloudflare's official WARP installer, verifies Cloudflare's Authenticode signature,
/// installs it after the Windows elevation prompt and resolves `warp-cli.exe`. Error text is
/// written to be shown directly to the user.
#[cfg(windows)]
pub(crate) fn install_warp(step: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    step("Downloading Cloudflare WARP (about 69 MB)…");
    let msi = std::env::temp_dir().join(format!("{}-{MSI_NAME}", std::process::id()));
    let _ = std::fs::remove_file(&msi);
    let msi_s = msi.to_string_lossy().into_owned();
    let (code, _, stderr) = run_full(
        "curl.exe",
        &["-L", "--fail", "--max-time", "900", "-o", &msi_s, GA_URL],
    );
    let size = std::fs::metadata(&msi).map(|m| m.len()).unwrap_or(0);
    if code != Some(0) || size < 1_000_000 {
        let _ = std::fs::remove_file(&msi);
        return Err(format!("The WARP download failed ({size} bytes received). {}", stderr.trim()));
    }
    step("Verifying the Cloudflare signature…");
    let quoted = ps_quote_single(&msi_s);
    let sig_script = format!(
        "$ErrorActionPreference='Stop'; \
         $s=Get-AuthenticodeSignature -LiteralPath '{quoted}'; \
         if ($s.Status -ne [System.Management.Automation.SignatureStatus]::Valid) {{ exit 2 }}; \
         $subj = if ($s.SignerCertificate) {{ $s.SignerCertificate.Subject }} else {{ '' }}; \
         if ($subj -notmatch '(?:^|,\\s*)O=(\"?)(Cloudflare,\\s*Inc\\.)\\1(?:,|$)') {{ exit 3 }}; \
         Write-Output 'VERIFIED'"
    );
    let (sig_code, sig_out, _) = run_full(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &sig_script],
    );
    if sig_code != Some(0) || sig_out.trim() != "VERIFIED" {
        let _ = std::fs::remove_file(&msi);
        return Err("The downloaded installer did not pass Cloudflare signature verification.".into());
    }
    step("Installing — approve the Windows prompt…");
    let install_script = format!(
        "$ErrorActionPreference='Stop'; $p=Start-Process msiexec -Verb RunAs -Wait -PassThru -ArgumentList '/i','\"{quoted}\"','/qn','/norestart'; exit $p.ExitCode"
    );
    let (code, _, _) = run_full(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &install_script],
    );
    let _ = std::fs::remove_file(&msi);
    if !matches!(code, Some(0) | Some(3010)) {
        return Err("Installation was cancelled or declined. Nothing was changed; WARP stays optional.".into());
    }
    sleep_ms(3_000);
    resolve_cli().ok_or_else(|| {
        "Install finished, but warp-cli.exe was not found yet. Restart Wazi and try again.".into()
    })
}

/// On Linux and macOS Cloudflare WARP is installed with the system package manager, so this
/// returns distro-specific guidance instead of downloading anything.
#[cfg(not(windows))]
pub(crate) fn install_warp(_step: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    Err(
        "Install Cloudflare WARP with your system package manager, then press Refresh or Install again. \
         Arch Linux: install `cloudflare-warp-bin` from the AUR (for example `yay -S cloudflare-warp-bin`) or Cloudflare's `cloudflare-warp` package, then run `sudo systemctl enable --now warp-svc`. \
         Debian/Ubuntu: add Cloudflare's repository from https://pkg.cloudflare.com/ and install `cloudflare-warp`. \
         Fedora: install `cloudflare-warp` from Cloudflare's repository. \
         On a fresh install, register once with `warp-cli registration new`."
            .into(),
    )
}

fn finish_install(cli: &Path, port: u16, trusted: u8, verb: &str, step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking the tunnel through Cloudflare WARP…");
    let verdict = verify_route(Route::Proxy(port), Duration::from_secs(16), PROBE_TIMEOUT);
    if !verdict.route_ok() {
        step_text(step, "The tunnel did not answer; reconnecting WARP once…");
        let _ = restore_warp_route(cli, port);
    }
    let report = collect_report(Some(cli), port);
    if report.tunnel_ok {
        return Outcome {
            ok: true,
            summary: format!(
                "Cloudflare WARP {verb} and its tunnel is healthy on 127.0.0.1:{} ({}).",
                report.port, report.ip
            ),
            report: Some(report),
            restart_engine: true,
            enable_routing: false,
            trusted_changed: trusted,
            wireguard: None,
        };
    }
    restore_trusted_warp(cli, trusted);
    let why = if report.detail.is_empty() {
        format!("the tunnel on 127.0.0.1:{} is not healthy", report.port)
    } else {
        sentence(&report.detail)
    };
    Outcome {
        ok: false,
        summary: format!("Cloudflare WARP {verb}, but {why} {WARP_TUNNEL_GUIDANCE}"),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
        wireguard: None,
    }
}

fn job_install(prefs: Prefs, step: &dyn Fn(Msg)) -> Outcome {
    if prefs.backend != Backend::Warp {
        return fail_outcome(
            "Install is only for Cloudflare WARP. WireGuard, proxies and Tor are installed by their own apps.",
            Some(match prefs.backend {
                Backend::Proxy => proxy_report(&prefs),
                Backend::Tor => tor_report(&prefs),
                Backend::WireGuard => wireguard_report(&prefs),
                Backend::Warp => Report::default(),
            }),
        );
    }
    let port = prefs.port;
    if let Some(cli) = resolve_cli() {
        // Already present: just configure it.
        step_text(step, "WARP is already installed — configuring proxy mode…");
        let trusted = unblock_trusted_warp(&cli);
        return match ensure_proxy(&cli, port) {
            Ok(()) => finish_install(&cli, port, trusted, "is connected", step),
            Err(err) => {
                restore_trusted_warp(&cli, trusted);
                let report = collect_report(Some(&cli), port);
                Outcome {
                    ok: false,
                    summary: with_guidance(&err, WARP_TUNNEL_GUIDANCE),
                    report: Some(report),
                    restart_engine: false,
                    enable_routing: false,
                    trusted_changed: 0,
                    wireguard: None,
                }
            }
        };
    }
    let installed = install_warp(&mut |line| step_text(step, line));
    let cli = match installed {
        Ok(cli) => cli,
        Err(summary) => {
            return Outcome {
                ok: false,
                summary,
                report: Some(collect_report(None, port)),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: None,
            };
        }
    };
    step_text(step, "Configuring local proxy mode…");
    let trusted = unblock_trusted_warp(&cli);
    match ensure_proxy(&cli, port) {
        Ok(()) => finish_install(&cli, port, trusted, "is installed", step),
        Err(err) => {
            restore_trusted_warp(&cli, trusted);
            let report = collect_report(Some(&cli), port);
            Outcome {
                ok: false,
                summary: with_guidance(&err, WARP_TUNNEL_GUIDANCE),
                report: Some(report),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
                wireguard: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        brief, handshake_fresh, is_opencode_host, is_warp_owner, listening_pid, listening_pid_ss,
        parse_trace, sentence, trace_ok,
    };

    #[test]
    fn matches_only_opencode_hosts() {
        assert!(is_opencode_host("https://opencode.ai/account"));
        assert!(is_opencode_host("https://api.opencode.ai/v1"));
        assert!(!is_opencode_host("https://notopencode.ai/"));
        assert!(!is_opencode_host("https://evil.example/?ref=opencode.ai"));
        assert!(!is_opencode_host("not a url"));
    }

    #[test]
    fn detects_port_owner_from_ss_output() {
        let sample = "State  Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
LISTEN 0      4096   127.0.0.1:40000    0.0.0.0:*         users:((\"warp-svc\",pid=4321,fd=8))\n\
LISTEN 0      128    127.0.0.1:40001    0.0.0.0:*         users:((\"nginx\",pid=9999,fd=6))\n\
LISTEN 0      128    192.168.1.5:40002  0.0.0.0:*         users:((\"lan\",pid=7777,fd=5))\n\
ESTAB  0      0      127.0.0.1:40000    127.0.0.1:52344   users:((\"curl\",pid=555,fd=3))\n";
        assert_eq!(listening_pid_ss(sample, 40000), Some(4321));
        assert_eq!(listening_pid_ss(sample, 40001), Some(9999));
        assert_eq!(listening_pid_ss(sample, 40002), None);
        assert_eq!(listening_pid_ss("LISTEN 0 4096 127.0.0.1:40000 0.0.0.0:*\n", 40000), None);
    }

    #[test]
    fn matches_recent_wireguard_handshakes() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let fresh = format!("pubkey\t\t{now}\n");
        let stale = format!("pubkey\t\t{}\n", now.saturating_sub(600));
        assert!(handshake_fresh(&fresh));
        assert!(!handshake_fresh(&stale));
        assert!(!handshake_fresh("pubkey\t\t0\n"));
        assert!(!handshake_fresh(""));
    }

    #[test]
    fn detects_port_owner_from_netstat() {
        let sample = "Active Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  TCP    127.0.0.1:40000        0.0.0.0:0              LISTENING       4321\r\n  TCP    127.0.0.1:40001        0.0.0.0:0              LISTENING       9999\r\n  TCP    192.168.1.5:40002      0.0.0.0:0              LISTENING       7777\r\n  TCP    127.0.0.1:52344        127.0.0.1:40000        ESTABLISHED     555\r\n";
        assert_eq!(listening_pid(sample, 40000), Some(4321));
        assert_eq!(listening_pid(sample, 40001), Some(9999));
        assert_eq!(listening_pid(sample, 40002), None);
        assert!(is_warp_owner("warp-svc.exe"));
        assert!(is_warp_owner("CloudflareWARP.exe"));
        assert!(!is_warp_owner("nginx.exe"));
        assert!(!is_warp_owner(""));
    }

    #[test]
    fn parses_cloudflare_trace_lines() {
        let (ip, warp) = parse_trace("fl=21f1\nh=www.cloudflare.com\nip=203.0.113.9\nts=1\nwarp=on\n");
        assert_eq!(ip, "203.0.113.9");
        assert_eq!(warp, "on");
        assert!(trace_ok(&ip, &warp));
    }

    #[test]
    fn rejects_missing_or_bypassed_warp() {
        let (ip, warp) = parse_trace("ip=198.51.100.2\nwarp=off\n");
        assert_eq!(ip, "198.51.100.2");
        assert_eq!(warp, "off");
        assert!(!trace_ok(&ip, &warp));
        assert!(!trace_ok("198.51.100.2", ""));
        assert!(!trace_ok("", "on"));
    }

    #[test]
    fn collapses_long_probe_details() {
        assert_eq!(brief("  a\n b\tc "), "a b c");
        assert!(brief(&"x".repeat(400)).chars().count() <= 180);
        assert_eq!(sentence("timed out"), "timed out.");
        assert_eq!(sentence("HTTP 502 (bad gateway)."), "HTTP 502 (bad gateway).");
    }
}

use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{Job, Msg, Outcome, Report, load_prefs};

const GA_URL: &str = "https://downloads.cloudflareclient.com/v1/download/windows/ga";
const MSI_NAME: &str = "wazi-cloudflare-warp.msi";
const TRACE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
/// Longest single transport may take during one route probe round.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(super) fn run_job(job: Job, step: &dyn Fn(Msg)) -> Outcome {
    match job {
        Job::Status => job_status(step),
        Job::Rotate { .. } => job_rotate(step),
        Job::Install => job_install(step),
        Job::Enable => job_enable(step),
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

fn sentence(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.ends_with(['.', '!', '?', ')']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

/// Which way a probe leaves this machine: through WARP's local proxy or directly (where WARP in
/// a system-wide mode still carries the traffic, confirmed by the trace's `warp=` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Proxy(u16),
    Direct,
}

/// First choice: probe in-process with ureq. With a proxy this works even when `curl.exe` is
/// missing or inherited proxy variables point somewhere else; `Direct` clears any proxy.
fn probe_ureq(route: Route, timeout: Duration) -> Result<Trace, String> {
    let base = net_trust::agent_config()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0);
    let config = match route {
        Route::Proxy(port) => {
            let proxy = ureq::Proxy::new(&format!("http://127.0.0.1:{port}"))
                .map_err(|err| format!("invalid local proxy address: {}", brief(&err.to_string())))?;
            base.proxy(Some(proxy))
        }
        Route::Direct => base.proxy(None),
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
fn probe_curl(route: Route, scheme: &str, timeout: Duration) -> Result<Trace, String> {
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
    if let Route::Proxy(port) = route {
        args.push("-x".into());
        args.push(format!("{scheme}://127.0.0.1:{port}"));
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
        match probe_ureq(route, timeout) {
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
            match probe_curl(route, scheme, timeout) {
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
}

/// Keeps probing until the route is confirmed through WARP or the budget runs out, so a WARP
/// client that has just connected but has not finished setting up its tunnel gets time to settle.
pub(crate) fn verify_route(route: Route, budget: Duration, max_each: Duration) -> Verdict {
    let deadline = Instant::now() + budget;
    let mut trace = Trace::default();
    let mut detail;
    loop {
        match probe_route(route, deadline, max_each) {
            Ok(found) => {
                if found.is_warp() {
                    return Verdict {
                        trace: found,
                        detail: String::new(),
                    };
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

fn base_report(cli: Option<&Path>, fallback_port: u16) -> Report {
    let mut report = Report { port: fallback_port, ..Report::default() };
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
        if report.connected {
            report.detail =
                "WARP is connected but not in local proxy mode, so there is no local proxy to route through."
                    .into();
        }
        return;
    }
    if !report.connected {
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
            if !trace_ok(&report.ip, &report.warp) {
                report.detail = format!(
                    "Traffic passed through 127.0.0.1:{} but not through Cloudflare WARP (warp={}).",
                    report.port,
                    if report.warp.is_empty() { "missing" } else { &report.warp }
                );
            }
        }
        Err(err) => report.detail = sentence(&err),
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
        let mut failure = String::new();
        let mut created = false;
        for attempt in 0..3 {
            let (ok, out) = warp(cli, &["registration", "new"]);
            if ok {
                created = true;
                break;
            }
            failure = out;
            if attempt < 2 {
                sleep_ms(1_500);
            }
        }
        if !created {
            return Err(format!("WARP registration failed: {}", failure.trim()));
        }
    }
    configure_proxy(cli, port)?;
    if !warp_connected(cli) {
        connect_warp(cli)?;
    }
    for _ in 0..20 {
        if super::proxy_listening(port) {
            return Ok(());
        }
        sleep_ms(300);
    }
    Err(format!("WARP connected, but its local proxy is not listening on 127.0.0.1:{port}."))
}

/// Deletes the current WARP registration and requests a fresh one, waiting once and retrying if
/// Cloudflare initially refuses (it rate-limits registrations after a few resets).
pub(crate) fn fresh_registration(cli: &Path) -> Result<(), String> {
    let _ = warp(cli, &["disconnect"]);
    let _ = warp(cli, &["registration", "delete"]);
    let (ok, _) = warp(cli, &["registration", "new"]);
    let ok = if ok {
        true
    } else {
        sleep_ms(4_000);
        warp(cli, &["registration", "new"]).0
    };
    if ok {
        Ok(())
    } else {
        Err("Cloudflare refused a new registration (it rate-limits these after a few resets).".into())
    }
}

/// Waits for a confirmed WARP trace whose address differs from `before`. Returns the last route
/// problem as the error text when the budget runs out, which makes failures specific.
pub(crate) fn wait_new_address(route: Route, before: &str, budget: Duration) -> Result<Trace, String> {
    let mut last_route;
    let deadline = Instant::now() + budget;
    loop {
        match probe_route(route, deadline, Duration::from_secs(4)) {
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

/// Clears the saved free-tier credential/account rows from one engine database, backing up the
/// affected rows under `%APPDATA%\wazi-code\backups\` first. Other providers' rows are kept.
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
    let account = dump_or_empty(
        &conn,
        "SELECT id, email, url, access_token, refresh_token, token_expiry, time_created, time_updated \
         FROM account WHERE url LIKE '%opencode.ai%'",
        &["id", "email", "url", "access_token", "refresh_token", "token_expiry", "time_created", "time_updated"],
    )?;
    let control_account = dump_or_empty(
        &conn,
        "SELECT email, url, access_token, refresh_token, token_expiry, active, time_created, time_updated \
         FROM control_account WHERE url LIKE '%opencode.ai%'",
        &["email", "url", "access_token", "refresh_token", "token_expiry", "active", "time_created", "time_updated"],
    )?;

    if credential.is_empty() && account.is_empty() && control_account.is_empty() {
        return Ok(false);
    }

    if let Some(prefs) = super::prefs_path()
        && let Some(dir) = prefs.parent()
    {
        let backups = dir.join("backups");
        std::fs::create_dir_all(&backups)
            .map_err(|e| format!("could not create the backup folder: {e}"))?;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup = serde_json::json!({
            "credential": credential,
            "account": account,
            "control_account": control_account,
        });
        let name = if index == 0 {
            format!("free-identity-{secs}.json")
        } else {
            format!("free-identity-{secs}-{index}.json")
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
    let accounts = exec_or_zero(&tx, "DELETE FROM account WHERE url LIKE '%opencode.ai%'")?;
    let controls = exec_or_zero(
        &tx,
        "DELETE FROM control_account WHERE url LIKE '%opencode.ai%'",
    )?;
    if accounts > 0 || controls > 0 {
        let _ = exec_or_zero(
            &tx,
            "UPDATE account_state SET active_account_id = NULL, active_org_id = NULL",
        );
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

fn job_status(step: &dyn Fn(Msg)) -> Outcome {
    step_text(step, "Checking WARP status…");
    let cli = resolve_cli();
    let report = collect_report(cli.as_deref(), load_prefs().port);
    if report.cli.is_none() {
        return Outcome {
            ok: false,
            summary: "Cloudflare WARP is not installed on this machine yet.".into(),
            report: Some(report),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
        };
    }
    Outcome {
        ok: true,
        summary: "WARP status refreshed.".into(),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
    }
}

fn job_rotate(step: &dyn Fn(Msg)) -> Outcome {
    let port = load_prefs().port;
    let Some(cli) = resolve_cli() else {
        return Outcome {
            ok: false,
            summary: "Cloudflare WARP is not installed. Use Install Cloudflare WARP first.".into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
        };
    };
    if warp_managed(&cli) == Some(true) {
        return Outcome {
            ok: false,
            summary: "This WARP registration is managed by an organization, so Wazi will not rotate it.".into(),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
        };
    }
    // WARP's trusted-network switches turn it off on Ethernet/Wi-Fi. Switch them off for the
    // rotation; while routing stays on Wazi keeps them off and restores them when Routing is off.
    let trusted = unblock_trusted_warp(&cli);
    step_text(step, "Checking the current address…");
    if let Err(err) = ensure_proxy(&cli, port) {
        let trusted_changed = if load_prefs().enabled {
            trusted
        } else {
            restore_trusted_warp(&cli, trusted);
            0
        };
        return Outcome {
            ok: false,
            summary: err,
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed,
        };
    }
    let route = Route::Proxy(port);
    let before = match probe_route(route, Instant::now() + Duration::from_secs(8), Duration::from_secs(3)) {
        Ok(trace) if trace.is_warp() => trace.ip,
        Ok(_) => String::new(),
        Err(_) => String::new(),
    };
    let mut refusals = 0u32;
    let mut same_ip = 0u32;
    let mut failure = "Every new address was still unavailable.".to_owned();
    for attempt in 1..=3u32 {
        if attempt > 1 {
            let backoff = (4u64 << (attempt - 2)) + u64::from((attempt * 7) % 3);
            step_text(step, format!("Attempt {attempt} of 3 — waiting {backoff}s…"));
            sleep_ms(backoff * 1000);
        }
        step_text(step, format!("Attempt {attempt} of 3 — requesting a fresh registration…"));
        if let Err(err) = fresh_registration(&cli) {
            refusals += 1;
            failure = err;
            step_text(step, "Cloudflare refused a new registration.");
            if refusals >= 2 {
                break;
            }
            continue;
        }
        refusals = 0;
        if let Err(err) = configure_proxy_retry(&cli, port) {
            failure = err;
            step_text(step, "Cloudflare WARP proxy settings could not be applied.");
            continue;
        }
        if let Err(err) = connect_warp(&cli) {
            failure = err;
            step_text(step, "Cloudflare WARP could not connect with the new registration.");
            continue;
        }
        step_text(step, "Waiting for the new address…");
        let new_ip = match wait_new_address(route, &before, Duration::from_secs(30)) {
            Ok(trace) => trace.ip,
            Err(last_route) => {
                same_ip += 1;
                failure = format!("WARP connected, but the new address could not be confirmed: {last_route}.");
                step_text(step, "The address did not change.");
                if same_ip >= 2 {
                    break;
                }
                continue;
            }
        };
        let was = if before.is_empty() { "unknown".to_owned() } else { before.clone() };
        match purge_free_identity() {
            Ok(true) => step_text(step, "Saved free sign-in cleared (other providers kept)."),
            Ok(false) => step_text(step, "No saved free sign-in found to clear."),
            Err(err) => {
                step_text(step, format!("Note: could not clear the saved free sign-in ({err}). Rotation still applied."));
            }
        }
        return Outcome {
            ok: true,
            summary: format!("New egress address {new_ip} (was {was})."),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: true,
            enable_routing: false,
            trusted_changed: trusted,
        };
    }
    // A failed rotation may have left WARP without a registration or disconnected. Restore a
    // working proxy so routing keeps going; the next automatic attempt can rotate again.
    step_text(step, "Rotation failed — restoring the WARP proxy…");
    let _ = ensure_proxy(&cli, port);
    let trusted_changed = if load_prefs().enabled {
        trusted
    } else {
        restore_trusted_warp(&cli, trusted);
        0
    };
    Outcome {
        ok: false,
        summary: failure,
        report: Some(collect_report(Some(&cli), port)),
        restart_engine: false,
        enable_routing: false,
        trusted_changed,
    }
}

fn enable_failed(cli: &Path, port: u16, reason: &str, verdict: Option<&Verdict>, trusted: u8) -> Outcome {
    restore_trusted_warp(cli, trusted);
    let mut report = base_report(Some(cli), port);
    match verdict {
        Some(verdict) => {
            report.ip = verdict.trace.ip.clone();
            report.warp = verdict.trace.warp.clone();
            report.detail = verdict.detail.clone();
        }
        None => report.detail = sentence(reason),
    }
    Outcome {
        ok: false,
        summary: format!("Routing was not turned on. {}", sentence(reason)),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
    }
}

fn job_enable(step: &dyn Fn(Msg)) -> Outcome {
    let port = load_prefs().port;
    let Some(cli) = resolve_cli() else {
        return Outcome {
            ok: false,
            summary: "Cloudflare WARP is not installed. Install Cloudflare WARP first; routing was not turned on.".into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
            trusted_changed: 0,
        };
    };
    // A home router on Ethernet is often a WARP "trusted network" where WARP switches itself off;
    // switch that off while routing is on so the connection attempt is not undone by WARP.
    let trusted = unblock_trusted_warp(&cli);
    step_text(step, "Preparing the Cloudflare WARP local proxy…");
    if let Err(err) = ensure_proxy(&cli, port) {
        return enable_failed(&cli, port, &err, None, trusted);
    }
    step_text(step, "Checking the route through Cloudflare WARP…");
    let route = Route::Proxy(port);
    let mut verdict = verify_route(route, Duration::from_secs(22), PROBE_TIMEOUT);
    if !verdict.route_ok() && warp_connected(&cli) {
        // WARP says connected but nothing answers through its local proxy. A fresh WARP session
        // usually brings the tunnel back, so reconnect once before giving up.
        step_text(step, "WARP is connected, but the route did not answer yet. Reconnecting WARP once…");
        let _ = warp(&cli, &["disconnect"]);
        sleep_ms(1_200);
        match ensure_proxy(&cli, port) {
            Ok(()) => {
                step_text(step, "Checking the route again after reconnecting…");
                verdict = verify_route(route, Duration::from_secs(30), PROBE_TIMEOUT);
            }
            Err(err) => return enable_failed(&cli, port, &err, Some(&verdict), trusted),
        }
    }
    if verdict.route_ok() {
        let mut report = base_report(Some(&cli), port);
        report.ip = verdict.trace.ip.clone();
        report.warp = verdict.trace.warp.clone();
        return Outcome {
            ok: true,
            summary: format!("Routing on. Cloudflare WARP proxy is connected on 127.0.0.1:{port}."),
            report: Some(report),
            restart_engine: true,
            enable_routing: true,
            trusted_changed: trusted,
        };
    }
    restore_trusted_warp(&cli, trusted);
    let head = if warp_connected(&cli) {
        format!(
            "Routing was not turned on. Cloudflare WARP connected, but traffic did not pass through 127.0.0.1:{port}."
        )
    } else {
        format!(
            "Routing was not turned on. Cloudflare WARP lost its connection before traffic passed through 127.0.0.1:{port}."
        )
    };
    let summary = if verdict.detail.is_empty() {
        head
    } else {
        format!("{head} {}", sentence(&verdict.detail))
    };
    let mut report = base_report(Some(&cli), port);
    report.ip = verdict.trace.ip.clone();
    report.warp = verdict.trace.warp.clone();
    report.detail = verdict.detail.clone();
    Outcome {
        ok: false,
        summary,
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
    }
}

#[cfg(windows)]
fn ps_quote_single(value: &str) -> String {
    value.replace('\'', "''")
}

/// Downloads Cloudflare's official WARP installer, verifies Cloudflare's Authenticode signature,
/// installs it after the Windows elevation prompt and resolves `warp-cli.exe`. Error text is
/// written to be shown directly to the user.
#[cfg(windows)]
pub(crate) fn install_warp(step: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    step("Downloading Cloudflare WARP (about 69 MB)…");
    let msi = std::env::temp_dir().join(MSI_NAME);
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
        "$ErrorActionPreference='Stop'; $s=Get-AuthenticodeSignature -LiteralPath '{quoted}'; $s.Status; $s.SignerCertificate.Subject"
    );
    let (_, sig_out) = run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &sig_script],
    );
    if !sig_out.contains("Valid") || !sig_out.contains("Cloudflare, Inc.") {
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

#[cfg(windows)]
fn job_install(step: &dyn Fn(Msg)) -> Outcome {
    let port = load_prefs().port;
    if let Some(cli) = resolve_cli() {
        // Already present: just configure it.
        step_text(step, "WARP is already installed — configuring proxy mode…");
        let trusted = unblock_trusted_warp(&cli);
        return match ensure_proxy(&cli, port) {
            Ok(()) => Outcome {
                ok: true,
                summary: format!("Cloudflare WARP is connected on 127.0.0.1:{port}."),
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: true,
                enable_routing: false,
                trusted_changed: trusted,
            },
            Err(err) => {
                restore_trusted_warp(&cli, trusted);
                Outcome {
                    ok: false,
                    summary: err,
                    report: Some(collect_report(Some(&cli), port)),
                    restart_engine: false,
                    enable_routing: false,
                    trusted_changed: 0,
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
            };
        }
    };
    step_text(step, "Configuring local proxy mode…");
    let trusted = unblock_trusted_warp(&cli);
    match ensure_proxy(&cli, port) {
        Ok(()) => Outcome {
            ok: true,
            summary: format!("Cloudflare WARP installed and connected on 127.0.0.1:{port}."),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: true,
            enable_routing: false,
            trusted_changed: trusted,
        },
        Err(err) => {
            restore_trusted_warp(&cli, trusted);
            Outcome {
                ok: false,
                summary: err,
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: false,
                enable_routing: false,
                trusted_changed: 0,
            }
        }
    }
}

#[cfg(not(windows))]
fn job_install(_step: &dyn Fn(Msg)) -> Outcome {
    Outcome {
        ok: false,
        summary: "One-click WARP install is Windows-only. Install Cloudflare WARP manually, then use Refresh."
            .into(),
        report: Some(collect_report(resolve_cli().as_deref(), load_prefs().port)),
        restart_engine: false,
        enable_routing: false,
        trusted_changed: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::{brief, parse_trace, sentence, trace_ok};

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

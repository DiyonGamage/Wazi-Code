//! Reset usage worker (`--usage-reset-worker <config>`) for Windows and Linux.
//!
//! Runs in its own console/session before the desktop runtime starts: waits for the app to close,
//! stops the bundled background engine, checks free usage with the bundled CLI on an isolated
//! profile, rotates the active egress exit (Cloudflare WARP registration, Tor circuit, or next
//! Proxy Pool candidate — using the Egress router's shared gateway/ledger helpers) when the
//! current address is still limited, clears only the saved free-tier sign-in after verified
//! success, then relaunches Wazi Code and writes `usage-reset-result.json` next to the app database.

use std::collections::BTreeSet;
use std::ffi::OsStr;
#[cfg(windows)]
use std::fs::File;
use std::io::Write;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
#[cfg(windows)]
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleOutputCP, SetConsoleTextAttribute, SetConsoleTitleW, SetStdHandle,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use crate::rotation_guard;
use crate::usage_probe::{self, Usage};
use crate::wazi_router::{self, Route, WarpMode};
use wazi_egress::ledger::{bucket_key, now_ms as ledger_now_ms};

const WORKER_FLAG: &str = "--usage-reset-worker";
const APP_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
const HOLD_CONSOLE: Duration = Duration::from_secs(20);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// The app gets its own console window, as `cmd /c start` used to give it.
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

const ATTR_NORMAL: u16 = 7;
const ATTR_DARK_GRAY: u16 = 8;
const ATTR_GREEN: u16 = 10;
const ATTR_CYAN: u16 = 11;
const ATTR_RED: u16 = 12;

/// Early hook: when this process was started with `--usage-reset-worker <config>`, run the reset
/// worker and exit without starting the desktop runtime. Returns false for normal launches.
pub(crate) fn run_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else { return false };
    if first.as_os_str() != OsStr::new(WORKER_FLAG) {
        return false;
    }
    let config = args.next().map(PathBuf::from);
    let mut con = Console::open();
    let code = match config {
        Some(path) => run(&mut con, &path),
        None => {
            con.bad("Reset usage worker: the configuration file was not given.");
            hold_console(15);
            2
        }
    };
    std::process::exit(code);
}

fn hold_console(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[cfg(windows)]
enum ConsoleOut {
    Con(File),
    Std,
}

#[cfg(windows)]
struct Console {
    out: ConsoleOut,
    colored: bool,
}

#[cfg(windows)]
impl Console {
    #[allow(unsafe_code)]
    fn open() -> Self {
        // SAFETY: only standard console APIs on this process; all failures fall back to stdio.
        let out = unsafe {
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                AllocConsole();
            }
            let title: Vec<u16> = "Wazi Code - Reset usage\0".encode_utf16().collect();
            SetConsoleTitleW(title.as_ptr());
            SetConsoleOutputCP(65001);
            match std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                Ok(file) => {
                    let handle = file.as_raw_handle() as HANDLE;
                    SetStdHandle(STD_OUTPUT_HANDLE, handle);
                    SetStdHandle(STD_ERROR_HANDLE, handle);
                    ConsoleOut::Con(file)
                }
                Err(_) => ConsoleOut::Std,
            }
        };
        let colored = matches!(out, ConsoleOut::Con(_));
        Self { out, colored }
    }

    fn write(&mut self, text: &str) {
        match &mut self.out {
            ConsoleOut::Con(file) => {
                let _ = file.write_all(text.as_bytes());
                let _ = file.flush();
            }
            ConsoleOut::Std => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
            }
        }
    }

    fn color(&self, attr: u16) {
        if !self.colored {
            return;
        }
        #[allow(unsafe_code)]
        // SAFETY: reads this process's own console output handle and sets its text attribute;
        // failures (for example a redirected console) are harmless.
        unsafe {
            SetConsoleTextAttribute(GetStdHandle(STD_OUTPUT_HANDLE), attr);
        }
    }

    fn line(&mut self, text: &str) {
        self.write(text);
        self.write("\r\n");
    }

    fn line_col(&mut self, text: &str, attr: u16) {
        self.color(attr);
        self.line(text);
        self.color(ATTR_NORMAL);
    }

    fn blank(&mut self) {
        self.write("\r\n");
    }

    fn step(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  > {}", text.as_ref()), ATTR_DARK_GRAY);
    }

    fn ok(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  + {}", text.as_ref()), ATTR_GREEN);
    }

    fn bad(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  x {}", text.as_ref()), ATTR_RED);
    }

    fn info(&mut self, text: impl AsRef<str>) {
        self.line_col(text.as_ref(), ATTR_NORMAL);
    }
}

/// Unix console output: plain stdout with ANSI colors when it is a terminal (and `NO_COLOR` is
/// unset). The worker runs from the POSIX-shell supervisor, so its output follows the redirect.
#[cfg(not(windows))]
struct Console {
    colored: bool,
}

#[cfg(not(windows))]
impl Console {
    fn open() -> Self {
        use std::io::IsTerminal;
        let colored = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self { colored }
    }

    fn ansi(attr: u16) -> &'static str {
        match attr {
            ATTR_DARK_GRAY => "\x1b[90m",
            ATTR_GREEN => "\x1b[32m",
            ATTR_CYAN => "\x1b[36m",
            ATTR_RED => "\x1b[31m",
            _ => "\x1b[0m",
        }
    }

    fn write(&mut self, text: &str) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }

    fn line(&mut self, text: &str) {
        self.write(text);
        self.write("\n");
    }

    fn line_col(&mut self, text: &str, attr: u16) {
        if self.colored && attr != ATTR_NORMAL {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(Self::ansi(attr).as_bytes());
            let _ = out.write_all(text.as_bytes());
            let _ = out.write_all(b"\x1b[0m\n");
            let _ = out.flush();
        } else {
            self.line(text);
        }
    }

    fn blank(&mut self) {
        self.write("\n");
    }

    fn step(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  > {}", text.as_ref()), ATTR_DARK_GRAY);
    }

    fn ok(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  + {}", text.as_ref()), ATTR_GREEN);
    }

    fn bad(&mut self, text: impl AsRef<str>) {
        self.line_col(&format!("  x {}", text.as_ref()), ATTR_RED);
    }

    fn info(&mut self, text: impl AsRef<str>) {
        self.line_col(text.as_ref(), ATTR_NORMAL);
    }
}

fn banner(con: &mut Console) {
    con.line_col("  W A Z I   C O D E", ATTR_CYAN);
    con.line_col("  Reset usage", ATTR_NORMAL);
    con.blank();
    con.info("  Rotating the active egress exit (Cloudflare WARP, Tor, or the Proxy Pool) and checking whether free usage is available again.");
    con.blank();
}

struct Config {
    app_pid: u32,
    probe_cli: Option<PathBuf>,
    restart_exe: PathBuf,
    restart_args: Vec<String>,
    restart_cwd: PathBuf,
    result_path: PathBuf,
    warp_cli: Option<PathBuf>,
}

fn load_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Could not read the reset configuration: {e}"))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("The reset configuration is not valid: {e}"))?;
    let app_pid = value["appPid"]
        .as_u64()
        .filter(|pid| *pid > 0 && *pid <= u64::from(u32::MAX))
        .ok_or_else(|| "The reset configuration has no app process id.".to_owned())? as u32;
    let required = |key: &str| -> Result<PathBuf, String> {
        value[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("The reset configuration is missing {key}."))
    };
    let optional = |key: &str| value[key].as_str().filter(|s| !s.is_empty()).map(PathBuf::from);
    let restart_args = value["restartArgs"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    Ok(Config {
        app_pid,
        probe_cli: optional("probeCli"),
        restart_exe: required("restartExe")?,
        restart_args,
        restart_cwd: required("restartCwd")?,
        result_path: required("resultPath")?,
        warp_cli: optional("warpCli"),
    })
}

fn resolve_probe(cfg: &Config) -> Option<PathBuf> {
    if let Some(path) = &cfg.probe_cli
        && path.is_file()
    {
        return Some(path.clone());
    }
    crate::servers::sidecar::probe_binary().filter(|path| path.is_file())
}

fn write_result(path: &Path, ok: bool, message: &str) {
    write_result_with_relaunch(path, ok, message, "");
}

fn write_result_with_relaunch(path: &Path, ok: bool, message: &str, relaunch_error: &str) {
    let finished = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let payload = if relaunch_error.is_empty() {
        serde_json::json!({ "ok": ok, "message": message, "finishedAt": finished }).to_string()
    } else {
        serde_json::json!({
            "ok": ok,
            "message": message,
            "relaunchError": relaunch_error,
            "finishedAt": finished
        })
        .to_string()
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &payload).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(path, payload);
}

struct ResetOutcome {
    result: Result<(), String>,
    /// The local WARP proxy port, when WARP is left connected in local proxy mode.
    proxy_port: Option<u16>,
    /// WARP trusted-network toggles Wazi switched off so WARP stays connected during the reset.
    trusted_changed: u8,
}

fn run(con: &mut Console, config_path: &Path) -> i32 {
    banner(con);
    let cfg = match load_config(config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = std::fs::remove_file(config_path);
            con.bad(&err);
            hold_console(15);
            return 2;
        }
    };
    let _ = std::fs::remove_file(config_path);

    con.step("closing Wazi Code...");
    if !wait_for_exit(cfg.app_pid, APP_EXIT_TIMEOUT) {
        let message = "Wazi Code did not close within 30 seconds.";
        con.bad(message);
        write_result(&cfg.result_path, false, message);
        // The app is still open; leave it alone rather than starting a second window.
        hold_console(15);
        return 1;
    }
    sleep_ms(400);

    con.step("stopping the background engine so the fresh session starts clean...");
    stop_engine();
    sleep_ms(600);

    let outcome = match resolve_probe(&cfg) {
        Some(probe) => reset(con, &cfg, &probe),
        None => ResetOutcome {
            result: Err("the bundled OpenCode CLI was not found, so free usage cannot be verified.".into()),
            proxy_port: None,
            trusted_changed: 0,
        },
    };

    let ok = outcome.result.is_ok();
    let message = outcome.result.as_ref().err().cloned().unwrap_or_default();
    con.blank();
    if ok {
        con.ok("done. Wazi Code is starting again.");
    } else {
        con.bad(&message);
        con.info("  Wazi Code reopens; the free-limit panel stays until a reset succeeds.");
        con.info("  OpenCode Zen counts free usage per network address bucket (IPv4 /32 or IPv6 /64) per UTC day; it resets at 00:00 UTC.");
        con.info("  Shared WARP, Tor, or proxy-pool exits may all be used up; wait for 00:00 UTC, add another exit to the proxy pool, or switch networks (for example a phone hotspot).");
    }
    if ok {
        match outcome.proxy_port {
            Some(port) => {
                // Keep the relaunched app's engine on the fresh WARP address even if Egress
                // routing was off before the reset.
                wazi_router::enable_routing_pref(port, outcome.trusted_changed);
                con.step(format!("engine routing is on for the new address (127.0.0.1:{port})."));
            }
            None => {
                wazi_router::remember_trusted_restore(outcome.trusted_changed);
                if outcome.trusted_changed != 0 {
                    con.step("WARP trusted-network auto-off is recorded for later restore.");
                }
            }
        }
    }
    write_result(&cfg.result_path, ok, &message);

    con.blank();
    con.step("starting Wazi Code again...");
    match relaunch(&cfg, outcome.proxy_port) {
        Ok(()) => con.ok("Wazi Code launch requested."),
        Err(err) => {
            con.bad(format!("Launch failed: {err}"));
            let relaunch_msg = format!("Wazi Code could not be reopened automatically ({err}). Open Wazi Code manually.");
            write_result_with_relaunch(&cfg.result_path, ok, &message, &relaunch_msg);
        }
    }

    con.blank();
    con.line_col("========================================", ATTR_CYAN);
    con.line_col(" Finished. This window closes in 20 seconds.", ATTR_CYAN);
    con.line_col("========================================", ATTR_CYAN);
    hold_console(HOLD_CONSOLE.as_secs());
    if ok { 0 } else { 1 }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    // SAFETY: opens a synchronize handle for the given PID (a handle that fails to open means the
    // process already exited or cannot be observed) and waits on it for at most `timeout`.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let ms = timeout.as_millis().min(u128::from(u32::MAX)) as u32;
        let wait = WaitForSingleObject(handle, ms);
        CloseHandle(handle);
        wait != WAIT_TIMEOUT
    }
}

#[cfg(not(windows))]
fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: signal 0 only probes whether the process exists; it sends nothing.
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep_ms(150);
    }
}

/// Stops only Wazi's own private bundled engine: reads the PID from Wazi's isolated engine
/// registration, confirms the process image is an engine binary, and kills that process tree.
/// Other apps' OpenCode engines (shared global registration) are never touched.
fn engine_pid() -> Option<u32> {
    let root = crate::dirs::engine_root()?;
    let service = root.join("state").join("opencode").join("service.json");
    let text = std::fs::read_to_string(&service).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    value
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0 && *pid != std::process::id())
}

fn engine_image_allowed(name: &str) -> bool {
    matches!(
        name,
        "opencode-cli" | "opencode" | "bun" | "opencode-cli.exe" | "opencode.exe" | "bun.exe"
    )
}

fn stop_engine() -> bool {
    let Some(pid) = engine_pid() else { return false };
    let Some(image) = process_image(pid) else { return false };
    let name = image.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    if !engine_image_allowed(&name) {
        return false;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill.exe");
        cmd.args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        cmd.status().is_ok_and(|status| status.success())
    }
    #[cfg(not(windows))]
    {
        // SAFETY: signals only the verified private engine process.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            // SAFETY: signal 0 only probes whether the process still exists.
            if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
                return true;
            }
            sleep_ms(100);
        }
        // SAFETY: escalates to SIGKILL for the same verified private engine process.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        sleep_ms(100);
        // SAFETY: signal 0 only probes whether the process still exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) != 0 }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn process_image(pid: u32) -> Option<String> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: opens a query handle for the given PID, asks Windows to write the image path into
    // the stack buffer with its length, and closes the handle.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(target_os = "linux")]
fn process_image(pid: u32) -> Option<String> {
    if let Ok(path) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        return Some(path.to_string_lossy().into_owned());
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let name = comm.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn process_image(pid: u32) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn reset(con: &mut Console, cfg: &Config, probe: &Path) -> ResetOutcome {
    let prefs = wazi_router::load_prefs();
    match prefs.backend {
        wazi_router::Backend::Warp => reset_warp(con, cfg, probe),
        wazi_router::Backend::Tor => reset_tor(con, probe, &prefs),
        wazi_router::Backend::Proxy if prefs.rotatable() => reset_proxy_pool(con, probe, &prefs),
        wazi_router::Backend::Proxy | wazi_router::Backend::WireGuard => {
            reset_verify_only(con, probe, &prefs)
        }
    }
}

/// Converts a shared Proxy Pool / Tor rotation result into the worker's outcome. The shared
/// rotation already cleared the saved free identity after a verified `Works`; the worker only
/// needs to report the final message and keep routing on for the verified exit (as the WARP path
/// does), even when routing was off before the reset.
fn rotation_outcome(con: &mut Console, result: wazi_router::RotationResult) -> ResetOutcome {
    if result.ok {
        con.ok(&result.summary);
        if wazi_router::enable_routing_keep_backend() {
            con.step("engine routing is on for the new exit.");
        }
        ResetOutcome {
            result: Ok(()),
            proxy_port: None,
            trusted_changed: 0,
        }
    } else {
        ResetOutcome {
            result: Err(result.summary),
            proxy_port: None,
            trusted_changed: 0,
        }
    }
}

fn reset_warp(con: &mut Console, cfg: &Config, probe: &Path) -> ResetOutcome {
    con.step("looking for the Cloudflare WARP client...");
    let mut cli = cfg.warp_cli.clone().filter(|path| path.is_file());
    if cli.is_none() {
        cli = wazi_router::resolve_cli();
    }

    let current_route = wazi_router::current_route(cli.as_deref());
    if let Route::Proxy(port) = &current_route {
        con.step(format!("WARP is in local proxy mode; using 127.0.0.1:{port} for network checks."));
    }
    let last_known_ip = match wazi_router::probe_route(
        current_route.clone(),
        Instant::now() + Duration::from_secs(8),
        Duration::from_secs(3),
    ) {
        Ok(trace) if !trace.ip.is_empty() => {
            let warp = if trace.warp.is_empty() { "missing" } else { trace.warp.as_str() };
            con.step(format!("current address: {} (warp={warp}).", trace.ip));
            trace.ip
        }
        Ok(_) => {
            con.step("could not read the current address.");
            String::new()
        }
        Err(err) => {
            con.step(format!("could not read the current address: {err}"));
            String::new()
        }
    };

    let mut ledger = wazi_router::load_ledger();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    if let Some(bucket) = bucket_key(&last_known_ip) {
        visited.insert(bucket);
    }

    con.step("checking whether free usage still works on the current address...");
    let current_usage = confirm_usage(con, probe, current_route.clone());
    if current_usage == Usage::Works {
        if let Some(bucket) = bucket_key(&last_known_ip) {
            ledger.mark_works(&bucket, ledger_now_ms());
            wazi_router::save_ledger(&ledger);
        }
        con.ok("free usage works here, so the address stays.");
        purge_identity(con);
        return ResetOutcome {
            result: Ok(()),
            proxy_port: active_proxy_port(cli.as_deref()),
            trusted_changed: 0,
        };
    }
    if current_usage == Usage::NonIpRefusal {
        con.bad("the provider refused free usage for a non-IP reason; rotation stopped.");
        return ResetOutcome {
            result: Err(format!(
                "The provider refused free usage for a non-IP reason; rotation stopped. {}",
                usage_probe::NON_IP_GUIDANCE
            )),
            proxy_port: None,
            trusted_changed: 0,
        };
    }
    match current_usage {
        Usage::QuotaLimited => {
            if let Some(bucket) = bucket_key(&last_known_ip) {
                ledger.mark_quota(&bucket, ledger_now_ms());
            }
            con.step("this address is rate-limited; looking for a fresh one...");
        }
        Usage::IpBlocked => {
            if let Some(bucket) = bucket_key(&last_known_ip) {
                ledger.mark_ip_blocked(&bucket, ledger_now_ms());
            }
            con.step("this address is blocked by an IP-reputation check; looking for a fresh one...");
        }
        _ => {
            con.step("free usage could not be verified on this address; checking the WARP route before rotating...");
        }
    }

    let now = rotation_guard::now_ms();
    if let Some(cd) = rotation_guard::active(now) {
        let message = rotation_guard::wait_message(&cd, now);
        wazi_router::save_ledger(&ledger);
        con.bad(&message);
        return ResetOutcome {
            result: Err(message),
            proxy_port: active_proxy_port(cli.as_deref()),
            trusted_changed: 0,
        };
    }

    let cli = match cli {
        Some(cli) => cli,
        None => {
            con.step("Cloudflare WARP is not installed; downloading and installing it...");
            let installed = wazi_router::install_warp(&mut |line| con.step(line));
            match installed {
                Ok(found) => {
                    con.ok(format!("WARP installed at {}", found.display()));
                    found
                }
                Err(err) => {
                    wazi_router::save_ledger(&ledger);
                    return ResetOutcome {
                        result: Err(format!(
                            "Cloudflare WARP is not available, so the address cannot be rotated. {err}"
                        )),
                        proxy_port: None,
                        trusted_changed: 0,
                    };
                }
            }
        }
    };

    if wazi_router::warp_managed(&cli) == Some(true) {
        wazi_router::save_ledger(&ledger);
        return ResetOutcome {
            result: Err("This Cloudflare WARP registration is managed by an organization, so Wazi will not rotate it.".into()),
            proxy_port: active_proxy_port(Some(&cli)),
            trusted_changed: 0,
        };
    }

    // WARP's trusted-network switches turn it off on Ethernet/Wi-Fi home networks. Switch them
    // off for the reset and put them back if the reset fails.
    let trusted = wazi_router::unblock_trusted_warp(&cli);
    if trusted != 0 {
        con.step("Cloudflare WARP was set to turn off on this network (Trusted Networks); switched that off for the reset.");
    }

    let egress_port = wazi_router::egress_port();

    // Preflight: a WARP "Connected" status can hide a dead local proxy (HTTP 502) or a missing
    // listener, and a system-wide WARP route can land on a different address than its local
    // proxy. Before asking Cloudflare for a new registration, make sure the tunnel itself is
    // healthy; repair it once if needed, and never touch the registration while it stays broken.
    let needs_preflight = current_usage == Usage::Unverified || !matches!(current_route, Route::Proxy(_));
    let route: Route;
    let mut before = last_known_ip;
    if needs_preflight {
        con.step("checking that the Cloudflare WARP tunnel is healthy before rotating...");
        let repaired = wazi_router::restore_warp_route(&cli, egress_port).or_else(|first| {
            con.step(format!("the WARP proxy did not answer ({first}); restarting the CloudflareWARP service..."));
            wazi_router::repair_warp_route(&cli, egress_port)
        });
        match repaired {
            Ok(port) => {
                con.ok(format!("Cloudflare WARP tunnel is healthy on 127.0.0.1:{port}."));
                route = Route::Proxy(port);
                let repaired_ip = match wazi_router::probe_route(
                    route.clone(),
                    Instant::now() + Duration::from_secs(8),
                    Duration::from_secs(3),
                ) {
                    Ok(trace) if !trace.ip.is_empty() => trace.ip,
                    _ => String::new(),
                };
                if let Some(bucket) = bucket_key(&repaired_ip) {
                    visited.insert(bucket);
                }
                if !repaired_ip.is_empty() {
                    before = repaired_ip.clone();
                }
                con.step("checking free usage on the WARP address...");
                let recheck = confirm_usage(con, probe, route.clone());
                match wazi_router::current_action(recheck, !repaired_ip.is_empty()) {
                    wazi_router::CurrentAction::AlreadyWorks => {
                        if let Some(bucket) = bucket_key(&repaired_ip) {
                            ledger.mark_works(&bucket, ledger_now_ms());
                        }
                        wazi_router::save_ledger(&ledger);
                        con.ok("free usage works on this address.");
                        purge_identity(con);
                        return ResetOutcome {
                            result: Ok(()),
                            proxy_port: active_proxy_port(Some(&cli)).or(Some(port)),
                            trusted_changed: trusted,
                        };
                    }
                    wazi_router::CurrentAction::StopNonIp => {
                        wazi_router::save_ledger(&ledger);
                        wazi_router::restore_trusted_warp(&cli, trusted);
                        return ResetOutcome {
                            result: Err(format!(
                                "The provider refused free usage for a non-IP reason; rotation stopped. {}",
                                usage_probe::NON_IP_GUIDANCE
                            )),
                            proxy_port: None,
                            trusted_changed: 0,
                        };
                    }
                    wazi_router::CurrentAction::StopUnverified => {
                        wazi_router::save_ledger(&ledger);
                        wazi_router::restore_trusted_warp(&cli, trusted);
                        return ResetOutcome {
                            result: Err(
                                "Could not verify free usage on the WARP address with the bundled CLI, so no new registration was requested. Check the WARP tunnel and that the bundled CLI works, then try again."
                                    .into(),
                            ),
                            proxy_port: None,
                            trusted_changed: 0,
                        };
                    }
                    wazi_router::CurrentAction::Rotate => {}
                }
                match recheck {
                    Usage::QuotaLimited => {
                        if let Some(bucket) = bucket_key(&repaired_ip) {
                            ledger.mark_quota(&bucket, ledger_now_ms());
                        }
                        con.step("this WARP address is used up too; looking for a fresh one...");
                    }
                    Usage::IpBlocked => {
                        if let Some(bucket) = bucket_key(&repaired_ip) {
                            ledger.mark_ip_blocked(&bucket, ledger_now_ms());
                        }
                        con.step("this WARP address is blocked by an IP-reputation check; looking for a fresh one...");
                    }
                    _ => con.step("this WARP address did not answer; looking for a fresh one..."),
                }
            }
            Err(err) => {
                wazi_router::save_ledger(&ledger);
                wazi_router::restore_trusted_warp(&cli, trusted);
                return ResetOutcome {
                    result: Err(format!(
                        "Cloudflare WARP's tunnel is not healthy, so no new registration was requested: {err} {}",
                        wazi_router::WARP_TUNNEL_GUIDANCE
                    )),
                    proxy_port: None,
                    trusted_changed: 0,
                };
            }
        }
    } else {
        con.step("preparing Cloudflare WARP for a fresh registration...");
        match establish_rotation_route(con, &cli, egress_port) {
            Ok(found) => route = found,
            Err(err) => {
                wazi_router::save_ledger(&ledger);
                let proxy_port = restore_warp(con, Some(&cli), egress_port);
                wazi_router::restore_trusted_warp(&cli, trusted);
                return ResetOutcome {
                    result: Err(format!("{err} {}", wazi_router::WARP_TUNNEL_GUIDANCE)),
                    proxy_port,
                    trusted_changed: 0,
                };
            }
        }
    }
    if let Route::Proxy(port) = &route {
        con.step(format!("checking the current address through 127.0.0.1:{port}..."));
    }

    let before = match wazi_router::probe_route(route.clone(), Instant::now() + Duration::from_secs(8), Duration::from_secs(3)) {
        Ok(trace) if !trace.ip.is_empty() => trace.ip,
        _ => before,
    };
    if let Some(bucket) = bucket_key(&before) {
        visited.insert(bucket);
    }
    let mut before = before;

    let mut failure = "Cloudflare WARP did not produce a new address.".to_owned();
    let mut extra = String::new();
    let mut probed = 0u32;
    let mut any_quota = false;
    let mut any_ip_blocked = false;
    let mut last_verdict: Option<Usage> = None;
    for attempt in 1..=3u32 {
        if attempt > 1 {
            let backoff = (4u64 << (attempt - 2)) + u64::from((attempt * 7) % 3);
            con.step(format!("attempt {attempt} of 3: waiting {backoff} seconds before asking Cloudflare again..."));
            sleep_ms(backoff * 1000);
        }
        con.step(format!("attempt {attempt} of 3: asking Cloudflare for a fresh registration..."));
        if let Err(err) = wazi_router::fresh_registration(&cli) {
            failure = err;
            extra = String::new();
            con.step("Cloudflare refused a new registration; rotation is paused.");
            break;
        }
        let prepared = match &route {
            Route::Proxy(port) => wazi_router::configure_proxy_retry(&cli, *port)
                .and_then(|()| wazi_router::connect_warp(&cli)),
            Route::Direct => wazi_router::connect_warp(&cli),
        };
        if let Err(err) = prepared {
            failure = format!("Cloudflare WARP connected registration could not be brought up: {err}");
            con.step(format!("the new registration could not be connected: {err}"));
            continue;
        }
        con.step("waiting for the new address...");
        let trace = match wazi_router::wait_new_address(route.clone(), &before, Duration::from_secs(30)) {
            Ok(trace) => trace,
            Err(reason) => {
                failure = format!("Cloudflare WARP connected, but the new address could not be confirmed: {reason}");
                extra = wazi_router::WARP_TUNNEL_GUIDANCE.to_owned();
                con.step("the address did not change.");
                continue;
            }
        };
        let new_ip = trace.ip.clone();
        con.blank();
        if before.is_empty() {
            con.ok(format!("new address: {new_ip}"));
        } else {
            con.ok(format!("new address: {new_ip} (was {before})"));
        }
        before = new_ip.clone();
        let Some(bucket) = bucket_key(&new_ip) else {
            failure = "Cloudflare WARP returned an address that is not a valid IP address.".to_owned();
            continue;
        };
        if visited.contains(&bucket) {
            con.step("WARP registered an address in a bucket that was already checked; rotating again...");
            continue;
        }
        if let Some(reason) = ledger.bucket_cooling_reason(&bucket, ledger_now_ms()) {
            visited.insert(bucket.clone());
            con.step(format!("WARP registered bucket {bucket}, which is {reason}; rotating again..."));
            continue;
        }
        visited.insert(bucket.clone());
        probed += 1;

        con.step("checking free usage on the new address...");
        let verdict = confirm_usage(con, probe, route.clone());
        last_verdict = Some(verdict);
        let now = ledger_now_ms();
        match verdict {
            Usage::Works => {
                ledger.mark_works(&bucket, now);
                wazi_router::save_ledger(&ledger);
                con.ok("free usage works on this address.");
                purge_identity(con);
                return ResetOutcome {
                    result: Ok(()),
                    proxy_port: active_proxy_port(Some(&cli)).or(Some(egress_port)),
                    trusted_changed: trusted,
                };
            }
            Usage::QuotaLimited => {
                any_quota = true;
                ledger.mark_quota(&bucket, now);
                failure = "every new address was still rate-limited for free usage.".to_owned();
                extra = usage_probe::QUOTA_GUIDANCE.to_owned();
                con.step("still rate-limited; rotating again...");
            }
            Usage::IpBlocked => {
                any_ip_blocked = true;
                ledger.mark_ip_blocked(&bucket, now);
                failure = "every new address was blocked by an IP-reputation check.".to_owned();
                extra = usage_probe::IP_BLOCK_GUIDANCE.to_owned();
                con.step("blocked by an IP-reputation check; rotating again...");
            }
            Usage::NonIpRefusal => {
                failure = "the provider refused free usage for a non-IP reason; rotation stopped.".to_owned();
                extra = usage_probe::NON_IP_GUIDANCE.to_owned();
                con.step("the provider refused free usage for a non-IP reason; rotation stopped.");
                break;
            }
            Usage::Unverified => {
                failure = "could not verify free usage on the new address with the bundled CLI.".to_owned();
                extra = wazi_router::WARP_TUNNEL_GUIDANCE.to_owned();
                con.step("the usage check did not return a clear answer; rotating again...");
            }
        }
    }
    wazi_router::save_ledger(&ledger);
    if probed > 0 && matches!(last_verdict, Some(Usage::QuotaLimited | Usage::IpBlocked)) {
        if any_quota && any_ip_blocked {
            failure = "every new address was rate-limited or blocked for free usage.".to_owned();
            extra = usage_probe::QUOTA_GUIDANCE.to_owned();
        } else if any_ip_blocked {
            failure = "every new address was blocked by an IP-reputation check.".to_owned();
            extra = usage_probe::IP_BLOCK_GUIDANCE.to_owned();
        } else {
            failure = "every new address was still rate-limited for free usage.".to_owned();
            extra = usage_probe::QUOTA_GUIDANCE.to_owned();
        }
    }

    con.step("reconnecting Cloudflare WARP so the machine keeps its connection...");
    let proxy_port = restore_warp(con, Some(&cli), egress_port);
    wazi_router::restore_trusted_warp(&cli, trusted);
    let summary = if extra.is_empty() {
        failure
    } else {
        format!("{failure} {extra}")
    };
    ResetOutcome {
        result: Err(summary),
        proxy_port,
        trusted_changed: 0,
    }
}

/// Resets usage when routing through Tor via the shared rotation flow (new circuits through the
/// control port, strict free-usage verification, gateway swap on success).
fn reset_tor(con: &mut Console, probe: &Path, prefs: &wazi_router::Prefs) -> ResetOutcome {
    let result = wazi_router::rotate_tor(prefs, probe, &mut |line| con.step(line));
    rotation_outcome(con, result)
}

/// Resets usage when routing through a rotating Proxy Pool via the shared rotation flow
/// (stickiness check, bucket/candidate ledger, strict free-usage verification, gateway swap).
fn reset_proxy_pool(con: &mut Console, probe: &Path, prefs: &wazi_router::Prefs) -> ResetOutcome {
    let result = wazi_router::rotate_proxy_pool(prefs, probe, &mut |line| con.step(line));
    rotation_outcome(con, result)
}

/// Resets usage when routing through a single static proxy or WireGuard tunnel: checks free usage
/// over the configured route, and if it works clears the saved free sign-in. Wazi does not rotate
/// those routes (nor touch WARP); when limited it asks the user to change the exit.
fn reset_verify_only(con: &mut Console, probe: &Path, prefs: &wazi_router::Prefs) -> ResetOutcome {
    let gateway: Option<wazi_egress::gateway::Gateway>;
    let (route, label, hint) = match prefs.backend {
        wazi_router::Backend::Proxy => {
            let active = match prefs.active_proxy() {
                Ok(active) => active,
                Err(err) => {
                    return ResetOutcome {
                        result: Err(format!("The configured proxy is not valid: {err}")),
                        proxy_port: None,
                        trusted_changed: 0,
                    };
                }
            };
            let spec = match wazi_router::ProxySpec::parse(&active) {
                Ok(spec) => spec,
                Err(err) => {
                    return ResetOutcome {
                        result: Err(format!("The configured proxy is not valid: {err}")),
                        proxy_port: None,
                        trusted_changed: 0,
                    };
                }
            };
            let gw = match wazi_egress::gateway::Gateway::start() {
                Ok(gw) => gw,
                Err(err) => {
                    return ResetOutcome {
                        result: Err(err),
                        proxy_port: None,
                        trusted_changed: 0,
                    };
                }
            };
            gw.set_upstream(spec.clone());
            let port = gw.port();
            gateway = Some(gw);
            (
                Route::Proxy(port),
                format!("proxy {}", spec.redacted()),
                "Change the proxy exit (in the Egress router dialog) and try Reset usage again.",
            )
        }
        _ => {
            if let Err(err) = wazi_router::wireguard_ready(prefs) {
                return ResetOutcome {
                    result: Err(format!("WireGuard is not ready: {err}")),
                    proxy_port: None,
                    trusted_changed: 0,
                };
            }
            gateway = None;
            (
                Route::Direct,
                "the WireGuard tunnel".to_owned(),
                "Reconnect the WireGuard tunnel (or pick another endpoint) and try Reset usage again.",
            )
        }
    };
    con.step(format!("checking free usage through {label}..."));
    let verdict = confirm_usage(con, probe, route);
    drop(gateway);
    match verdict {
        Usage::Works => {
            con.ok(format!("free usage works through {label}."));
            // The relaunched app must keep using the route that was just verified, so routing is
            // turned on for the configured static proxy. A WireGuard tunnel is already carrying
            // system traffic without Egress routing, so its settings stay untouched.
            if prefs.backend == wazi_router::Backend::Proxy && wazi_router::enable_routing_keep_backend() {
                con.step("engine routing is on through the configured proxy.");
            }
            purge_identity(con);
            ResetOutcome {
                result: Ok(()),
                proxy_port: None,
                trusted_changed: 0,
            }
        }
        Usage::QuotaLimited => ResetOutcome {
            result: Err(format!(
                "Free usage is rate-limited through {label}. Wazi does not rotate this backend automatically. {hint} {}",
                usage_probe::QUOTA_GUIDANCE
            )),
            proxy_port: None,
            trusted_changed: 0,
        },
        Usage::IpBlocked => ResetOutcome {
            result: Err(format!(
                "Free usage is blocked by an IP-reputation check through {label}. {hint} {}",
                usage_probe::IP_BLOCK_GUIDANCE
            )),
            proxy_port: None,
            trusted_changed: 0,
        },
        Usage::NonIpRefusal => ResetOutcome {
            result: Err(format!(
                "The provider refused free usage through {label} for a non-IP reason. {}",
                usage_probe::NON_IP_GUIDANCE
            )),
            proxy_port: None,
            trusted_changed: 0,
        },
        Usage::Unverified => ResetOutcome {
            result: Err(format!(
                "Could not verify free usage through {label} with the bundled CLI. Check the route in the Egress router dialog and try again."
            )),
            proxy_port: None,
            trusted_changed: 0,
        },
    }
}

/// Makes sure WARP can carry traffic for rotation: prefers WARP's local proxy mode (so route
/// checks and the isolated CLI probe use the same path), and falls back to WARP's current
/// system-wide mode only when traffic is confirmed to pass through WARP directly.
fn establish_rotation_route(con: &mut Console, cli: &Path, egress_port: u16) -> Result<Route, String> {
    let mode = wazi_router::warp_mode(cli);
    let preferred = match &mode {
        Some(WarpMode::Proxy(port)) => *port,
        _ => egress_port,
    };
    match wazi_router::ensure_proxy(cli, preferred) {
        Ok(()) => Ok(Route::Proxy(preferred)),
        Err(proxy_err) => {
            if matches!(mode, Some(WarpMode::Proxy(_))) {
                return Err(proxy_err);
            }
            con.step(format!("WARP local proxy mode is not available ({proxy_err}); trying its current mode..."));
            if !wazi_router::warp_connected(cli) {
                wazi_router::connect_warp(cli)?;
            }
            let verdict = wazi_router::verify_route(Route::Direct, Duration::from_secs(12), Duration::from_secs(4));
            if verdict.route_ok() {
                con.step("WARP is carrying traffic in its current system mode.");
                Ok(Route::Direct)
            } else {
                let detail = if verdict.detail.is_empty() {
                    "no Cloudflare trace reply arrived".to_owned()
                } else {
                    verdict.detail
                };
                Err(format!(
                    "WARP could not be switched to local proxy mode ({proxy_err}) and its current mode is not carrying traffic ({detail})."
                ))
            }
        }
    }
}

/// Puts WARP back into a verified, connected state and returns the local proxy port only when a
/// real WARP trace succeeds through it.
fn restore_warp(con: &mut Console, cli: Option<&Path>, fallback_port: u16) -> Option<u16> {
    let cli = cli?;
    match wazi_router::restore_warp_route(cli, fallback_port) {
        Ok(port) => {
            if wazi_router::current_route(Some(cli)) == Route::Proxy(port) {
                con.step(format!("Cloudflare WARP's local proxy is verified again on 127.0.0.1:{port}."));
                Some(port)
            } else {
                con.step("note: Cloudflare WARP's local proxy could not be verified after restoring it.");
                None
            }
        }
        Err(err) => {
            con.step(format!("note: Cloudflare WARP's tunnel could not be restored ({err})."));
            None
        }
    }
}

fn active_proxy_port(cli: Option<&Path>) -> Option<u16> {
    match wazi_router::current_route(cli) {
        Route::Proxy(port) => Some(port),
        Route::Direct => None,
    }
}

fn purge_identity(con: &mut Console) {
    match wazi_router::purge_free_identity() {
        Ok(true) => con.ok("saved free sign-in cleared (other providers kept; backup saved)."),
        Ok(false) => con.step("no saved free sign-in found to clear."),
        Err(err) => con.step(format!("note: could not clear the saved free sign-in ({err}).")),
    }
}

/// Runs the shared strict probe (two clean `WC_OK` replies out of three tries) and reports
/// progress to the console.
fn confirm_usage(con: &mut Console, probe: &Path, route: Route) -> Usage {
    usage_probe::confirm_usage(probe, route, &mut |line| con.step(line))
}

fn relaunch(cfg: &Config, proxy_port: Option<u16>) -> Result<(), String> {
    match relaunch_direct(cfg, proxy_port) {
        Ok(()) => Ok(()),
        Err(first) => {
            #[cfg(windows)]
            {
                relaunch_new_console(cfg, proxy_port).map_err(|second| format!("{first}; {second}"))
            }
            #[cfg(not(windows))]
            {
                Err(first)
            }
        }
    }
}

fn relaunch_direct(cfg: &Config, proxy_port: Option<u16>) -> Result<(), String> {
    let mut cmd = Command::new(&cfg.restart_exe);
    cmd.args(&cfg.restart_args)
        .current_dir(&cfg.restart_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_relaunch_proxy_env(&mut cmd, proxy_port);
    #[cfg(windows)]
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group so the relaunched app outlives this worker and its supervisor.
        cmd.process_group(0);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start Wazi Code: {e}"))
}

#[cfg(windows)]
fn relaunch_new_console(cfg: &Config, proxy_port: Option<u16>) -> Result<(), String> {
    // The fallback also gives the app its own console, but spawns it directly: routing the saved
    // arguments through `cmd.exe /c start` let `&`, `|`, `>` or `<` inside a single argument run as
    // extra commands, because cmd re-parses its command line after Rust has already quoted the
    // argument. The arguments here are the app's own, and a deep link (`wazi://…?a=b&…`) can carry
    // exactly those characters, so a link opened from a browser became a command on relaunch.
    let mut cmd = Command::new(&cfg.restart_exe);
    cmd.args(&cfg.restart_args)
        .current_dir(&cfg.restart_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_relaunch_proxy_env(&mut cmd, proxy_port);
    cmd.creation_flags(CREATE_NEW_CONSOLE);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("fallback launcher failed: {e}"))
}

/// Gives the relaunched app the local WARP proxy env when WARP is left in proxy mode, and drops
/// only keys inherited from an outer Wazi launch (`WAZI_PROXY`) when routing direct.
fn apply_relaunch_proxy_env(cmd: &mut Command, proxy_port: Option<u16>) {
    const PROXY_KEYS: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"];
    match proxy_port {
        Some(port) => {
            let proxy = format!("http://127.0.0.1:{port}");
            for key in PROXY_KEYS {
                cmd.env(key, &proxy);
            }
            cmd.env("WAZI_PROXY", &proxy);
            cmd.env_remove("ALL_PROXY").env_remove("all_proxy");
            let mut parts: Vec<String> = Vec::new();
            for key in ["NO_PROXY", "no_proxy"] {
                if let Ok(value) = std::env::var(key) {
                    for piece in value.split(',') {
                        let piece = piece.trim();
                        if !piece.is_empty()
                            && piece != "*"
                            && !parts.iter().any(|part| part.eq_ignore_ascii_case(piece))
                        {
                            parts.push(piece.to_owned());
                        }
                    }
                }
            }
            for loopback in ["127.0.0.1", "localhost", "::1"] {
                if !parts.iter().any(|part| part.eq_ignore_ascii_case(loopback)) {
                    parts.push(loopback.to_owned());
                }
            }
            let joined = parts.join(",");
            cmd.env("NO_PROXY", &joined).env("no_proxy", &joined);
        }
        None => {
            let marker = std::env::var("WAZI_PROXY").ok();
            cmd.env_remove("WAZI_PROXY");
            if let Some(marker) = marker {
                for key in PROXY_KEYS {
                    if std::env::var(key).ok().is_some_and(|value| value.eq_ignore_ascii_case(&marker)) {
                        cmd.env_remove(key);
                    }
                }
            }
        }
    }
}

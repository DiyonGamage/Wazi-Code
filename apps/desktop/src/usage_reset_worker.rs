//! Windows Reset usage worker (`--usage-reset-worker <config>`).
//!
//! Runs in its own console before the desktop runtime starts: waits for the app to close, stops
//! the bundled background engine, checks free usage with the bundled CLI on an isolated profile,
//! rotates Cloudflare WARP (reusing the Egress router's WARP/route helpers) when the current
//! address is still limited, clears only the saved free-tier sign-in after verified success, then
//! relaunches Wazi Code and writes `usage-reset-result.json` next to the app database.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleOutputCP, SetConsoleTextAttribute, SetConsoleTitleW, SetStdHandle,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use crate::wazi_router::{self, Route, WarpMode};

const WORKER_FLAG: &str = "--usage-reset-worker";
const PROBE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const PROBE_PROMPT: &str = "Reply with exactly WC_OK and nothing else.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);
const APP_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
const HOLD_CONSOLE: Duration = Duration::from_secs(20);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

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

enum ConsoleOut {
    Con(File),
    Std,
}

struct Console {
    out: ConsoleOut,
    colored: bool,
}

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

fn banner(con: &mut Console) {
    con.line_col("  W A Z I   C O D E", ATTR_CYAN);
    con.line_col("  Reset usage", ATTR_NORMAL);
    con.blank();
    con.info("  Rotating the Cloudflare WARP address and checking whether free usage is available again.");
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
    let finished = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let payload = serde_json::json!({ "ok": ok, "message": message, "finishedAt": finished }).to_string();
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
        con.info("  Try again in a few minutes - free usage moves between addresses.");
    }
    write_result(&cfg.result_path, ok, &message);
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

    con.blank();
    con.step("starting Wazi Code again...");
    match relaunch(&cfg, outcome.proxy_port) {
        Ok(()) => con.ok("Wazi Code launch requested."),
        Err(err) => {
            con.bad(format!("Launch failed: {err}"));
            write_result(
                &cfg.result_path,
                ok,
                &format!("Wazi Code could not be reopened automatically ({err}). Open Wazi Code manually."),
            );
        }
    }

    con.blank();
    con.line_col("========================================", ATTR_CYAN);
    con.line_col(" Finished. This window closes in 20 seconds.", ATTR_CYAN);
    con.line_col("========================================", ATTR_CYAN);
    hold_console(HOLD_CONSOLE.as_secs());
    if ok { 0 } else { 1 }
}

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

/// Stops only Wazi's own private bundled engine: reads the PID from Wazi's isolated engine
/// registration, confirms the process image is an engine binary, and kills that process tree.
/// Other apps' OpenCode engines (shared global registration) are never touched.
fn stop_engine() -> bool {
    let Some(root) = crate::dirs::engine_root() else { return false };
    let service = root.join("state").join("opencode").join("service.json");
    let Ok(text) = std::fs::read_to_string(&service) else { return false };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return false };
    let Some(pid) = value
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0 && *pid != std::process::id())
    else {
        return false;
    };
    let Some(image) = process_image(pid) else { return false };
    let name = image.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    if !matches!(name.as_str(), "opencode-cli.exe" | "opencode.exe" | "bun.exe") {
        return false;
    }
    let mut cmd = Command::new("taskkill.exe");
    cmd.args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|status| status.success())
}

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

fn reset(con: &mut Console, cfg: &Config, probe: &Path) -> ResetOutcome {
    let prefs = wazi_router::load_prefs();
    match prefs.backend {
        wazi_router::Backend::Warp => reset_warp(con, cfg, probe),
        wazi_router::Backend::Tor => reset_tor(con, probe, &prefs),
        wazi_router::Backend::Proxy | wazi_router::Backend::WireGuard => {
            reset_verify_only(con, probe, &prefs)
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
    let mut last_known_ip = match wazi_router::probe_route(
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

    con.step("checking whether free usage still works on the current address...");
    let current_usage = confirm_usage(con, probe, current_route.clone());
    if current_usage == Usage::Works {
        con.ok("free usage works here, so the address stays.");
        purge_identity(con);
        return ResetOutcome {
            result: Ok(()),
            proxy_port: active_proxy_port(cli.as_deref()),
            trusted_changed: 0,
        };
    }
    if current_usage == Usage::Limited {
        con.step("this address is rate-limited; looking for a fresh one...");
    } else {
        con.step("could not verify free usage on this address; looking for a fresh one...");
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
    con.step("preparing Cloudflare WARP for a fresh registration...");
    let route = match establish_rotation_route(con, &cli, egress_port) {
        Ok(route) => route,
        Err(err) => {
            let proxy_port = restore_warp(con, Some(&cli), egress_port);
            wazi_router::restore_trusted_warp(&cli, trusted);
            return ResetOutcome {
                result: Err(err),
                proxy_port,
                trusted_changed: 0,
            };
        }
    };
    if let Route::Proxy(port) = &route {
        con.step(format!("checking the current address through 127.0.0.1:{port}..."));
    }

    let before_ip = match wazi_router::probe_route(route.clone(), Instant::now() + Duration::from_secs(8), Duration::from_secs(3)) {
        Ok(trace) if !trace.ip.is_empty() => trace.ip,
        _ => last_known_ip.clone(),
    };

    // Connecting an existing registration in proxy mode can land on a different WARP address
    // than the one just checked directly. Give that address one check before rotating it away.
    if !before_ip.is_empty() && before_ip != last_known_ip {
        con.step("checking free usage on the connected WARP address...");
        if confirm_usage(con, probe, route.clone()) == Usage::Works {
            con.ok("free usage works on this address.");
            purge_identity(con);
            return ResetOutcome {
                result: Ok(()),
                proxy_port: active_proxy_port(Some(&cli)),
                trusted_changed: trusted,
            };
        }
        con.step("this WARP address is used up too; looking for a fresh one...");
    }
    last_known_ip = before_ip;
    let mut before = last_known_ip;

    let mut refusals = 0u32;
    let mut same_ip = 0u32;
    let mut unverified = 0u32;
    let mut failure = "every new address was still rate-limited.".to_owned();
    for attempt in 1..=3u32 {
        if attempt > 1 {
            let backoff = (4u64 << (attempt - 2)) + u64::from((attempt * 7) % 3);
            con.step(format!("attempt {attempt} of 3: waiting {backoff} seconds for the rate-limit window..."));
            sleep_ms(backoff * 1000);
        }
        con.step(format!("attempt {attempt} of 3: asking Cloudflare for a fresh registration..."));
        if let Err(err) = wazi_router::fresh_registration(&cli) {
            failure = err;
            refusals += 1;
            con.step("Cloudflare refused a new registration.");
            if refusals >= 2 {
                break;
            }
            continue;
        }
        refusals = 0;
        let prepared = match &route {
            Route::Proxy(port) => wazi_router::configure_proxy_retry(&cli, *port)
                .and_then(|()| wazi_router::connect_warp(&cli)),
            Route::Direct => wazi_router::connect_warp(&cli),
            Route::Url(_) => Ok(()),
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
                same_ip += 1;
                failure = format!("Cloudflare WARP connected, but the new address could not be confirmed: {reason}.");
                con.step("the address did not change.");
                if same_ip >= 2 {
                    break;
                }
                continue;
            }
        };
        con.blank();
        if before.is_empty() {
            con.ok(format!("new address: {}", trace.ip));
        } else {
            con.ok(format!("new address: {} (was {})", trace.ip, before));
        }
        before = trace.ip.clone();

        con.step("checking free usage on the new address...");
        match confirm_usage(con, probe, route.clone()) {
            Usage::Works => {
                con.ok("free usage works on this address.");
                purge_identity(con);
                return ResetOutcome {
                    result: Ok(()),
                    proxy_port: active_proxy_port(Some(&cli)),
                    trusted_changed: trusted,
                };
            }
            Usage::Limited => {
                failure = "every new address was still rate-limited.".to_owned();
                con.step("still rate-limited; rotating again...");
            }
            Usage::Unverified => {
                unverified += 1;
                failure = "could not verify free usage with the bundled CLI.".to_owned();
                if unverified >= 2 {
                    break;
                }
                con.step("the usage check did not return a clear answer; rotating again...");
            }
        }
    }

    con.step("reconnecting Cloudflare WARP so the machine keeps its connection...");
    let proxy_port = restore_warp(con, Some(&cli), egress_port);
    wazi_router::restore_trusted_warp(&cli, trusted);
    ResetOutcome {
        result: Err(failure),
        proxy_port,
        trusted_changed: 0,
    }
}

/// Resets usage when routing through Tor: if the current exit works, just clears the saved
/// free sign-in; otherwise requests new Tor circuits via the control port until free usage
/// works on a fresh exit. Never touches Cloudflare WARP.
fn reset_tor(con: &mut Console, probe: &Path, prefs: &wazi_router::Prefs) -> ResetOutcome {
    let tor_port = prefs.tor_port;
    if !wazi_router::address_listening("127.0.0.1", tor_port) {
        return ResetOutcome {
            result: Err(format!(
                "Tor is not listening on 127.0.0.1:{tor_port}. Start Tor (or Tor Browser) and try again."
            )),
            proxy_port: None,
            trusted_changed: 0,
        };
    }
    let bridge_port = match wazi_router::ensure_tor_bridge(tor_port) {
        Ok(port) => port,
        Err(err) => {
            return ResetOutcome {
                result: Err(err),
                proxy_port: None,
                trusted_changed: 0,
            };
        }
    };
    let route = Route::Proxy(bridge_port);
    let before = match wazi_router::probe_route(
        route.clone(),
        Instant::now() + Duration::from_secs(10),
        Duration::from_secs(4),
    ) {
        Ok(trace) if !trace.ip.is_empty() => {
            con.step(format!("current Tor exit address: {}.", trace.ip));
            trace.ip
        }
        Ok(_) => {
            con.step("could not read the current Tor exit address.");
            String::new()
        }
        Err(err) => {
            con.step(format!("could not read the current Tor exit address: {err}"));
            String::new()
        }
    };

    con.step("checking whether free usage works on the current Tor exit...");
    if confirm_usage(con, probe, route.clone()) == Usage::Works {
        con.ok("free usage works on this Tor exit, so it stays.");
        purge_identity(con);
        return ResetOutcome {
            result: Ok(()),
            proxy_port: None,
            trusted_changed: 0,
        };
    }

    let control_port = match tor_port {
        9050 => 9051,
        9150 => 9151,
        other => other.saturating_add(1),
    };
    if !wazi_router::address_listening("127.0.0.1", control_port) {
        return ResetOutcome {
            result: Err(format!(
                "This Tor exit is rate-limited, but Tor's control port 127.0.0.1:{control_port} is not open, so a new circuit cannot be requested. Enable ControlPort {control_port} in torrc (with cookie authentication or a control password in egress.json) and try again."
            )),
            proxy_port: None,
            trusted_changed: 0,
        };
    }
    let mut failure = "every new Tor exit was still rate-limited.".to_owned();
    for attempt in 1..=3u32 {
        if attempt > 1 {
            sleep_ms(2_000);
        }
        con.step(format!("attempt {attempt} of 3: requesting a new Tor circuit..."));
        if let Err(err) = wazi_egress::tor::newnym(control_port, &prefs.tor_password) {
            con.step(format!("Tor's control port did not accept the circuit reset: {err}"));
            failure = format!("Tor did not accept the circuit reset: {err}");
            break;
        }
        sleep_ms(1_500);
        con.step("waiting for a new Tor exit address...");
        match wazi_router::wait_new_address_any(route.clone(), &before, Duration::from_secs(24)) {
            Ok(trace) => {
                if before.is_empty() {
                    con.ok(format!("new Tor exit address: {}", trace.ip));
                } else {
                    con.ok(format!("new Tor exit address: {} (was {})", trace.ip, before));
                }
                con.step("checking free usage on the new Tor exit...");
                match confirm_usage(con, probe, route.clone()) {
                    Usage::Works => {
                        con.ok("free usage works on this Tor exit.");
                        purge_identity(con);
                        return ResetOutcome {
                            result: Ok(()),
                            proxy_port: None,
                            trusted_changed: 0,
                        };
                    }
                    Usage::Limited => {
                        failure = "every new Tor exit was still rate-limited.".to_owned();
                        con.step("still rate-limited; rotating again...");
                    }
                    Usage::Unverified => {
                        failure = "could not verify free usage with the bundled CLI.".to_owned();
                        con.step("the usage check did not return a clear answer; rotating again...");
                    }
                }
            }
            Err(reason) => {
                failure = format!("Tor rotated, but a new exit address could not be confirmed: {reason}.");
                con.step("the exit address did not change.");
            }
        }
    }
    ResetOutcome {
        result: Err(failure),
        proxy_port: None,
        trusted_changed: 0,
    }
}

/// Resets usage when routing through a user proxy or WireGuard tunnel: checks free usage over
/// the configured route, and if it works clears the saved free sign-in. Wazi does not rotate
/// those routes (nor touch WARP); when limited it asks the user to change the exit.
fn reset_verify_only(con: &mut Console, probe: &Path, prefs: &wazi_router::Prefs) -> ResetOutcome {
    let (route, label, hint) = match prefs.backend {
        wazi_router::Backend::Proxy => {
            let spec = match wazi_router::ProxySpec::parse(&prefs.proxy) {
                Ok(spec) => spec,
                Err(err) => {
                    return ResetOutcome {
                        result: Err(format!("The configured proxy is not valid: {err}")),
                        proxy_port: None,
                        trusted_changed: 0,
                    };
                }
            };
            if spec.is_socks() {
                match wazi_router::ensure_socks_proxy_bridge(&spec) {
                    Ok(port) => (
                        Route::Proxy(port),
                        format!("proxy {}", spec.redacted()),
                        "Change the proxy exit (in the Egress router dialog) and try Reset usage again.",
                    ),
                    Err(err) => {
                        return ResetOutcome {
                            result: Err(err),
                            proxy_port: None,
                            trusted_changed: 0,
                        };
                    }
                }
            } else {
                (
                    Route::Url(spec.url()),
                    format!("proxy {}", spec.redacted()),
                    "Change the proxy exit (in the Egress router dialog) and try Reset usage again.",
                )
            }
        }
        _ => {
            if let Err(err) = wazi_router::wireguard_ready(prefs) {
                return ResetOutcome {
                    result: Err(format!("WireGuard is not ready: {err}")),
                    proxy_port: None,
                    trusted_changed: 0,
                };
            }
            (
                Route::Direct,
                "the WireGuard tunnel".to_owned(),
                "Reconnect the WireGuard tunnel (or pick another endpoint) and try Reset usage again.",
            )
        }
    };
    con.step(format!("checking free usage through {label}..."));
    match confirm_usage(con, probe, route) {
        Usage::Works => {
            con.ok(format!("free usage works through {label}."));
            purge_identity(con);
            ResetOutcome {
                result: Ok(()),
                proxy_port: None,
                trusted_changed: 0,
            }
        }
        Usage::Limited => ResetOutcome {
            result: Err(format!(
                "Free usage is rate-limited through {label}. Wazi does not rotate this backend automatically. {hint}"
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

/// Puts WARP back into a connected state, preferring the configured local proxy mode, and
/// returns the local proxy port when WARP ends up connected in proxy mode.
fn restore_warp(con: &mut Console, cli: Option<&Path>, fallback_port: u16) -> Option<u16> {
    let cli = cli?;
    let port = match wazi_router::warp_mode(cli) {
        Some(WarpMode::Proxy(port)) => port,
        _ => fallback_port,
    };
    if let Err(err) = wazi_router::ensure_proxy(cli, port) {
        con.step(format!("note: WARP local proxy mode could not be restored ({err}); connecting WARP in its current mode..."));
        if let Err(connect_err) = wazi_router::connect_warp(cli) {
            con.step(format!("note: WARP could not be reconnected ({connect_err})."));
        }
    }
    active_proxy_port(Some(cli))
}

fn active_proxy_port(cli: Option<&Path>) -> Option<u16> {
    match wazi_router::current_route(cli) {
        Route::Proxy(port) => Some(port),
        Route::Direct | Route::Url(_) => None,
    }
}

fn purge_identity(con: &mut Console) {
    match wazi_router::purge_free_identity() {
        Ok(true) => con.ok("saved free sign-in cleared (other providers kept; backup saved)."),
        Ok(false) => con.step("no saved free sign-in found to clear."),
        Err(err) => con.step(format!("note: could not clear the saved free sign-in ({err}).")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Usage {
    Works,
    Limited,
    Unverified,
}

/// Runs the bundled CLI up to three times and needs two clear successes to call the address
/// usable, so a single flaky reply never declares free usage restored or limited by mistake.
fn confirm_usage(con: &mut Console, probe: &Path, route: Route) -> Usage {
    let mut successes = 0u32;
    let mut limited = false;
    let mut unverified = false;
    let mut told_limited = false;
    for _ in 0..3 {
        match test_usage(probe, route.clone()) {
            Usage::Works => {
                successes += 1;
                if successes >= 2 {
                    return Usage::Works;
                }
            }
            Usage::Limited => {
                limited = true;
                if !told_limited && successes == 0 {
                    told_limited = true;
                    con.step("free usage is still limited here...");
                }
            }
            Usage::Unverified => unverified = true,
        }
    }
    if limited {
        Usage::Limited
    } else {
        if unverified {
            con.step("could not verify free usage with the bundled CLI.");
        }
        Usage::Unverified
    }
}

fn read_pipe<R: Read + Send + 'static>(pipe: Option<R>) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    })
}

fn apply_cli_proxy_env(cmd: &mut Command, route: Route) {
    cmd.env_remove("WAZI_PROXY");
    match route {
        Route::Proxy(port) => set_cli_proxy(cmd, format!("http://127.0.0.1:{port}")),
        Route::Url(url) => set_cli_proxy(cmd, url),
        Route::Direct => {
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
                cmd.env_remove(key);
            }
        }
    }
}

fn set_cli_proxy(cmd: &mut Command, proxy: String) {
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        cmd.env(key, &proxy);
    }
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

/// Runs `opencode-cli run --standalone` on a throwaway profile so no saved sign-in, config or
/// session database can influence the answer. `WC_OK` with exit code 0 means free usage works;
/// a free-limit error means this egress address is still rate-limited.
fn test_usage(probe: &Path, route: Route) -> Usage {
    let root = std::env::temp_dir().join("wazi-usage-probe");
    let _ = std::fs::remove_dir_all(&root);
    for directory in ["data", "config", "state", "cache"] {
        if std::fs::create_dir_all(root.join(directory)).is_err() {
            return Usage::Unverified;
        }
    }
    let mut cmd = Command::new(probe);
    cmd.args(["run", "--standalone", "--model", PROBE_MODEL, PROBE_PROMPT])
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"));
    for key in [
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_DB",
    ] {
        cmd.env_remove(key);
    }
    apply_cli_proxy_env(&mut cmd, route);
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else { return Usage::Unverified };
    let out_reader = read_pipe::<ChildStdout>(child.stdout.take());
    let err_reader = read_pipe::<ChildStderr>(child.stderr.take());
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(done)) => {
                status = Some(done);
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        sleep_ms(100);
    }
    let mut text = String::new();
    if let Some(reader) = out_reader
        && let Ok(bytes) = reader.join()
    {
        text.push_str(&String::from_utf8_lossy(&bytes));
    }
    text.push('\n');
    if let Some(reader) = err_reader
        && let Ok(bytes) = reader.join()
    {
        text.push_str(&String::from_utf8_lossy(&bytes));
    }
    let lower = text.to_lowercase();
    if lower.contains("free usage limit") || lower.contains("freeusagelimiterror") {
        return Usage::Limited;
    }
    match status {
        Some(done) if done.success() && text.contains("WC_OK") => Usage::Works,
        _ => Usage::Unverified,
    }
}

fn relaunch(cfg: &Config, proxy_port: Option<u16>) -> Result<(), String> {
    match relaunch_direct(cfg, proxy_port) {
        Ok(()) => Ok(()),
        Err(first) => relaunch_cmd(cfg, proxy_port).map_err(|second| format!("{first}; {second}")),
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
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start Wazi Code: {e}"))
}

fn relaunch_cmd(cfg: &Config, proxy_port: Option<u16>) -> Result<(), String> {
    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/c")
        .arg("start")
        .arg("")
        .arg(&cfg.restart_exe)
        .args(&cfg.restart_args)
        .current_dir(&cfg.restart_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_relaunch_proxy_env(&mut cmd, proxy_port);
    cmd.creation_flags(CREATE_NO_WINDOW);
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

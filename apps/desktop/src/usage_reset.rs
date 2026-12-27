//! Reset usage: closes Wazi Code, opens a small console supervisor that runs this executable's
//! `--usage-reset-worker` mode (which rotates the active rotatable exit — Cloudflare WARP, Tor, or
//! the Proxy Pool — using the Egress router's shared helpers, verifies with the bundled CLI that
//! free usage works again, clears only the saved free-tier sign-in after verified success, and
//! relaunches Wazi Code), then sends `continue` in the session that was open.
//!
//! Markers live next to the app database (`crate::dirs::data()`):
//! - `usage-reset-pending.json`: `{ "startedAt": ms, "session": id | null }` written on press.
//! - `usage-reset-result.json`: `{ "ok": bool, "message": text, "finishedAt": ms }` from the worker.
//! - `usage-reset-continue.json`: `{ "session": id, "startedAt": ms }` armed by a successful result.

use std::path::Path;
use std::time::Duration;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_MED;
use rune::{Easing, El, Shadow, ShadowBeat, ShadowSequence, Tx, row, text};
use serde_json::{Value, json};

use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

const PENDING_FILE: &str = "usage-reset-pending.json";
const RESULT_FILE: &str = "usage-reset-result.json";
const CONTINUE_FILE: &str = "usage-reset-continue.json";
/// Consecutive automatic reset attempts tracked for the current free-tier hold.
const AUTO_FILE: &str = "usage-reset-auto.json";

/// A pending marker older than this without a result came from an interrupted reset.
const PENDING_STALE_MS: i64 = 45 * 60_000;
/// How long a restored app waits for the reset session to hydrate before giving up.
const CONTINUE_TIMEOUT_MS: i64 = 180_000;
/// How many times a withheld auto-continue submit is retried before stopping.
const CONTINUE_ATTEMPTS: u32 = 12;
/// After a successful automatic reset, wait this long before another one can start, so an
/// immediate relapse cannot restart the app in a tight loop.
const AUTO_SUCCESS_GAP_MS: i64 = 90_000;
/// Automatic reset attempts allowed for the same hold before leaving the panel to the user.
const AUTO_MAX_FAILURES: u32 = 4;
/// Backoff between failed automatic reset attempts: 1, 2, 4, then 8 minutes.
const AUTO_RETRY_BASE_MS: i64 = 60_000;
const AUTO_RETRY_MAX_MS: i64 = 8 * 60_000;
/// The automatic check reads small state files, so re-evaluate at most this often while a hold is
/// showing instead of on every frame tick.
const AUTO_CHECK_MS: i64 = 250;

pub(crate) static USAGE_RESET: Slot<UsageReset> = Slot::new();

#[derive(Clone, Debug)]
struct Continue {
    session: String,
    started_at: i64,
    /// Do not submit before this time (lets an in-app engine restart settle first).
    ready_at: i64,
    attempts: u32,
}

#[derive(Clone, Debug, Default)]
struct AutoState {
    failures: u32,
    last_attempt_at: i64,
    last_ok_at: i64,
    hold: String,
}

fn read_auto(path: &Path) -> AutoState {
    let Ok(text) = std::fs::read_to_string(path) else { return AutoState::default() };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return AutoState::default() };
    AutoState {
        failures: value["failures"].as_u64().unwrap_or(0).min(u64::from(u32::MAX)) as u32,
        last_attempt_at: value["lastAttemptAt"].as_i64().unwrap_or(0),
        last_ok_at: value["lastOkAt"].as_i64().unwrap_or(0),
        hold: value["hold"].as_str().unwrap_or("").to_owned(),
    }
}

fn write_auto(path: &Path, state: &AutoState) {
    let value = json!({
        "failures": state.failures,
        "lastAttemptAt": state.last_attempt_at,
        "lastOkAt": state.last_ok_at,
        "hold": state.hold,
    });
    let _ = std::fs::write(path, value.to_string());
}

fn hold_key(hold: Option<Option<i64>>) -> String {
    match hold {
        Some(Some(at)) => at.to_string(),
        Some(None) => "unknown".to_owned(),
        None => String::new(),
    }
}

fn auto_retry_ms(failures: u32) -> i64 {
    let shift = failures.saturating_sub(1).min(4);
    (AUTO_RETRY_BASE_MS << shift).min(AUTO_RETRY_MAX_MS)
}

/// Records that a reset attempt is starting so a crash or a failed worker is counted and backed
/// off instead of being retried in a tight loop.
fn record_attempt(data: &Path, s: &App) {
    let path = data.join(AUTO_FILE);
    let mut auto = read_auto(&path);
    let key = hold_key(crate::free_limit::hold_reset(s));
    if auto.hold != key {
        auto.failures = 0;
    }
    auto.hold = key;
    auto.failures = auto.failures.saturating_add(1);
    auto.last_attempt_at = *s.now_ms;
    write_auto(&path, &auto);
}

fn record_success(data: &Path, now: i64) {
    let path = data.join(AUTO_FILE);
    let mut auto = read_auto(&path);
    auto.failures = 0;
    auto.last_ok_at = now;
    auto.hold.clear();
    write_auto(&path, &auto);
}

#[derive(Default)]
pub struct UsageReset {
    continue_session: Option<Continue>,
    loaded: bool,
    /// When the automatic reset supervisor last evaluated the active hold.
    auto_checked_at: i64,
    /// End of the shared IP-rotation cooldown (epoch ms), or 0 when rotation is allowed.
    cooldown_until: i64,
    cooldown_reason: String,
    cooldown_checked_at: i64,
}

#[cfg(not(target_arch = "wasm32"))]
fn wall_now_ms() -> i64 {
    crate::rotation_guard::now_ms()
}

#[cfg(target_arch = "wasm32")]
fn wall_now_ms() -> i64 {
    0
}

#[cfg(not(target_arch = "wasm32"))]
fn cooldown_time_label(ms: i64) -> String {
    crate::rotation_guard::time_label(ms)
}

#[cfg(target_arch = "wasm32")]
fn cooldown_time_label(_ms: i64) -> String {
    String::new()
}

/// Refreshes the shared cooldown at most once a second; returns whether the state changed.
#[cfg(not(target_arch = "wasm32"))]
fn refresh_cooldown(slot: &mut UsageReset) -> bool {
    let now_ms = crate::rotation_guard::now_ms();
    let before = slot.cooldown_until;
    let expired = slot.cooldown_until > 0 && now_ms >= slot.cooldown_until;
    if !expired
        && slot.cooldown_checked_at > 0
        && now_ms.abs_diff(slot.cooldown_checked_at) < 1_000
    {
        return false;
    }
    slot.cooldown_checked_at = now_ms;
    // The shared cooldown is WARP's registration cooldown. Tor circuits and Proxy Pool exits are
    // not subject to it, so the Reset usage control must not show a WARP wait for them.
    if crate::wazi_router::load_prefs().backend != crate::wazi_router::Backend::Warp {
        slot.cooldown_until = 0;
        slot.cooldown_reason.clear();
        return before != 0;
    }
    match crate::rotation_guard::active(now_ms) {
        Some(cd) => {
            slot.cooldown_until = cd.until;
            slot.cooldown_reason = cd.reason;
        }
        None => {
            slot.cooldown_until = 0;
            slot.cooldown_reason.clear();
        }
    }
    slot.cooldown_until != before
}

#[cfg(target_arch = "wasm32")]
fn refresh_cooldown(_slot: &mut UsageReset) -> bool {
    false
}

/// A calm pulse for the Reset usage button's accent glow: the first pose is the resting pose
/// held under Reduce Motion.
static RESET_GLOW: &[ShadowBeat] = &[
    ShadowBeat::new(0.0).blur(10.0).spread(0.0).alpha(0.45),
    ShadowBeat::new(0.9).blur(21.0).spread(2.0).alpha(1.0).easing(Easing::EASE_IN_OUT),
    ShadowBeat::new(1.8).blur(10.0).spread(0.0).alpha(0.45).easing(Easing::EASE_IN_OUT),
];

/// The glowing Reset usage control shown beside Connect while the free-limit panel replaces
/// the composer. With Reduce Motion the accent glow stays still.
pub(crate) fn button(s: &App, p: &Pal) -> El {
    let until = s.kernel.slots.get(&USAGE_RESET).cooldown_until;
    if until > 0 {
        let label = format!("Reset usage · wait until {}", cooldown_time_label(until));
        return row()
            .key("session-free-limit-reset")
            .role("button")
            .label(label.clone())
            .h(28.0)
            .px(11.0)
            .center()
            .radius(6.0)
            .fill(p.layer1)
            .disabled(true)
            .child(text(label).font(UI_MED).color(p.faint));
    }
    let mut el = row()
        .key("session-free-limit-reset")
        .role("button")
        .label_static("Reset usage")
        .h(28.0)
        .px(11.0)
        .center()
        .radius(6.0)
        .fill(p.bg_accent)
        .hover(p.on_fill.alpha(0.16))
        .press(p.on_fill.alpha(0.26))
        .focus_inset(p)
        .box_shadow(Shadow {
            x: 0.0,
            y: 0.0,
            blur: 14.0,
            spread: 1.0,
            color: p.accent.alpha(0.55),
            inset: false,
        });
    if !s.effective_reduced_motion_now() {
        el = el.shadow_sequence(ShadowSequence::new(RESET_GLOW).repeating().fps(30.0));
    }
    el.on_press(|s: &mut App, tx: &mut Tx| start(s, tx))
        .child(text("Reset usage").font(UI_MED).color(p.on_fill))
}

/// Reset usage press: write the pending marker, open the reset console, then quit so the worker
/// can stop the engine, rotate the address and verify free usage before relaunching.
pub(crate) fn start(s: &mut App, tx: &mut Tx) {
    if let Err(message) = start_inner(s, tx) {
        crate::status_toast::fail(s, "Reset usage", message);
    }
}

fn start_inner(s: &mut App, tx: &mut Tx) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Only Cloudflare WARP registrations share the 45-minute rotation cooldown.
        if crate::wazi_router::load_prefs().backend == crate::wazi_router::Backend::Warp {
            let now = crate::rotation_guard::now_ms();
            if let Some(cd) = crate::rotation_guard::active(now) {
                return Err(crate::rotation_guard::wait_message(&cd, now));
            }
        }
    }
    let data = crate::dirs::data();
    let prev = data.as_ref().map(|d| read_auto(&d.join(AUTO_FILE)));
    if let Some(data) = &data {
        record_attempt(data, s);
    }
    match spawn(s) {
        Ok(()) => {
            let slot = s.kernel.slots.get_mut(&USAGE_RESET);
            slot.continue_session = None;
            slot.loaded = true;
            tx.quit();
            Ok(())
        }
        Err(message) => {
            if let (Some(data), Some(prev)) = (&data, prev) {
                write_auto(&data.join(AUTO_FILE), &prev);
            }
            Err(message)
        }
    }
}

/// Arms the automatic `continue` prompt for `session` after an in-app rotation cleared the
/// free-tier hold (the window was not relaunched). The same readiness gates as a restored window
/// apply; `delay_ms` lets an engine restart finish first.
pub(crate) fn arm_continue(s: &mut App, session: &str, delay_ms: i64) {
    if session.is_empty() || !s.persists() {
        return;
    }
    let Some(data) = crate::dirs::data() else { return };
    let now = *s.now_ms;
    let armed = Continue {
        session: session.to_owned(),
        started_at: now,
        ready_at: now.saturating_add(delay_ms.max(0)),
        attempts: 0,
    };
    write_marker(
        &data.join(CONTINUE_FILE),
        &json!({ "session": armed.session, "startedAt": armed.started_at }),
    );
    let slot = s.kernel.slots.get_mut(&USAGE_RESET);
    slot.continue_session = Some(armed);
    slot.loaded = true;
}

fn spawn(s: &App) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        spawn_windows(s)
    }
    #[cfg(target_os = "linux")]
    {
        spawn_linux(s)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = s;
        Err("Reset usage is available on Windows and Linux only.".to_owned())
    }
}

#[cfg(target_os = "windows")]
fn spawn_windows(s: &App) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let data = crate::dirs::data().ok_or_else(|| "The Wazi Code data folder is not available.".to_owned())?;
    std::fs::create_dir_all(&data).map_err(|e| format!("Could not prepare the reset markers: {e}"))?;
    let pending_path = data.join(PENDING_FILE);
    let result_path = data.join(RESULT_FILE);
    let continue_path = data.join(CONTINUE_FILE);

    let session = match &*s.route {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    let pending = json!({ "startedAt": *s.now_ms, "session": session });
    std::fs::write(&pending_path, pending.to_string()).map_err(|e| format!("Could not write the reset marker: {e}"))?;
    let _ = std::fs::remove_file(&result_path);
    let _ = std::fs::remove_file(&continue_path);

    let exe = std::env::current_exe().map_err(|e| format!("Could not locate Wazi Code: {e}"))?;
    let cwd = std::env::current_dir().map_err(|e| format!("Could not locate the working directory: {e}"))?;
    let restart_args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let probe = crate::servers::sidecar::probe_binary();
    let warp_cli = std::env::var("WARP_CLI").unwrap_or_default();
    let config = json!({
        "appPid": std::process::id(),
        "probeCli": probe.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        "restartExe": exe.to_string_lossy().into_owned(),
        "restartArgs": restart_args,
        "restartCwd": cwd.to_string_lossy().into_owned(),
        "resultPath": result_path.to_string_lossy().into_owned(),
        "warpCli": warp_cli,
    });
    let config_path = std::env::temp_dir().join(format!("wazi-usage-reset-{}.json", std::process::id()));
    let script_path = std::env::temp_dir().join(format!("wazi-usage-reset-{}.ps1", std::process::id()));
    if let Err(e) = std::fs::write(&config_path, config.to_string()) {
        let _ = std::fs::remove_file(&pending_path);
        return Err(format!("Could not write the reset configuration: {e}"));
    }

    let restart_line = restart_args
        .iter()
        .map(|arg| windows_argument(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let script = supervisor_script(&exe, &config_path, &result_path, &cwd, &restart_line);
    let mut bytes = Vec::with_capacity(script.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(script.as_bytes());
    if let Err(e) = std::fs::write(&script_path, bytes) {
        let _ = std::fs::remove_file(&pending_path);
        let _ = std::fs::remove_file(&config_path);
        return Err(format!("Could not write the reset supervisor: {e}"));
    }

    let mut cmd = Command::new("powershell.exe");
    cmd.arg("-NoLogo")
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script_path);
    if let Ok(cwd) = std::env::current_dir() {
        cmd.current_dir(cwd);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP);
    }
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&pending_path);
            let _ = std::fs::remove_file(&config_path);
            let _ = std::fs::remove_file(&script_path);
            Err(format!("Could not open the reset console: {e}"))
        }
    }
}

/// Linux Reset usage launch: writes the same markers and worker config as Windows, then starts
/// the POSIX-shell supervisor in its own session so it survives this app quitting.
#[cfg(target_os = "linux")]
fn spawn_linux(s: &App) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let data = crate::dirs::data().ok_or_else(|| "The Wazi Code data folder is not available.".to_owned())?;
    std::fs::create_dir_all(&data).map_err(|e| format!("Could not prepare the reset markers: {e}"))?;
    let pending_path = data.join(PENDING_FILE);
    let result_path = data.join(RESULT_FILE);
    let continue_path = data.join(CONTINUE_FILE);

    let session = match &*s.route {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    let pending = json!({ "startedAt": *s.now_ms, "session": session });
    std::fs::write(&pending_path, pending.to_string()).map_err(|e| format!("Could not write the reset marker: {e}"))?;
    let _ = std::fs::remove_file(&result_path);
    let _ = std::fs::remove_file(&continue_path);

    let exe = std::env::current_exe().map_err(|e| format!("Could not locate Wazi Code: {e}"))?;
    let cwd = std::env::current_dir().map_err(|e| format!("Could not locate the working directory: {e}"))?;
    let restart_args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let probe = crate::servers::sidecar::probe_binary();
    let warp_cli = std::env::var("WARP_CLI").unwrap_or_default();
    let config = json!({
        "appPid": std::process::id(),
        "probeCli": probe.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        "restartExe": exe.to_string_lossy().into_owned(),
        "restartArgs": restart_args,
        "restartCwd": cwd.to_string_lossy().into_owned(),
        "resultPath": result_path.to_string_lossy().into_owned(),
        "warpCli": warp_cli,
    });
    let config_path = std::env::temp_dir().join(format!("wazi-usage-reset-{}.json", std::process::id()));
    let script_path = std::env::temp_dir().join(format!("wazi-usage-reset-{}.sh", std::process::id()));
    if let Err(e) = std::fs::write(&config_path, config.to_string()) {
        let _ = std::fs::remove_file(&pending_path);
        return Err(format!("Could not write the reset configuration: {e}"));
    }

    let script = supervisor_script_linux(&exe, &config_path, &result_path, &cwd, &restart_args);
    if let Err(e) = std::fs::write(&script_path, script) {
        let _ = std::fs::remove_file(&pending_path);
        let _ = std::fs::remove_file(&config_path);
        return Err(format!("Could not write the reset supervisor: {e}"));
    }

    let mut cmd = Command::new("sh");
    cmd.arg(&script_path).current_dir(&cwd);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Own process group so the supervisor and the worker survive this app exiting.
    cmd.process_group(0);
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&pending_path);
            let _ = std::fs::remove_file(&config_path);
            let _ = std::fs::remove_file(&script_path);
            Err(format!("Could not open the reset console: {e}"))
        }
    }
}

/// POSIX-shell supervisor around the Rust worker: if the worker dies before writing a result,
/// record a failure and reopen Wazi Code so the app is never left closed.
#[cfg(target_os = "linux")]
fn supervisor_script_linux(
    exe: &Path,
    config: &Path,
    result: &Path,
    cwd: &Path,
    restart_args: &[String],
) -> String {
    let exe = sh_quote(&exe.to_string_lossy());
    let config = sh_quote(&config.to_string_lossy());
    let result = sh_quote(&result.to_string_lossy());
    let cwd = sh_quote(&cwd.to_string_lossy());
    let args: String = restart_args.iter().map(|arg| format!(" {}", sh_quote(arg))).collect();
    format!(
        r#"#!/bin/sh
EXE={exe}
CFG={config}
RESULT={result}
CWD={cwd}
"$EXE" --usage-reset-worker "$CFG"
if [ ! -f "$RESULT" ]; then
  printf '{{"ok":false,"message":"The reset worker stopped before reporting a result.","finishedAt":%s000}}' "$(date +%s)" > "$RESULT"
  (cd "$CWD" && nohup "$EXE"{args} >/dev/null 2>&1 &)
  printf '\n  x The reset worker stopped unexpectedly. Wazi Code was reopened.\n'
  sleep 15
fi
rm -f "$0"
"#
    )
}

#[cfg(target_os = "linux")]
fn sh_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// The tiny console supervisor around the Rust worker. If the worker ever dies before writing a
/// result (crash or killed process), this still records a failure and reopens Wazi Code so the
/// app is never left closed.
#[cfg(target_os = "windows")]
fn supervisor_script(exe: &Path, config: &Path, result: &Path, cwd: &Path, restart_args: &str) -> String {
    let exe = ps_quote(&exe.to_string_lossy());
    let config = ps_quote(&config.to_string_lossy());
    let result = ps_quote(&result.to_string_lossy());
    let cwd = ps_quote(&cwd.to_string_lossy());
    let restart_args = ps_quote(restart_args);
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
try {{ $Host.UI.RawUI.WindowTitle = 'Wazi Code - Reset usage' }} catch {{}}
$exe = {exe}
$cfg = {config}
$result = {result}
$restartArgs = {restart_args}
$workerArgs = '--usage-reset-worker "' + $cfg + '"'
Start-Process -FilePath $exe -ArgumentList $workerArgs -NoNewWindow -Wait
if (-not (Test-Path -LiteralPath $result)) {{
  $message = 'The reset worker stopped before reporting a result.'
  $payload = '{{"ok":false,"message":"' + $message + '","finishedAt":' + [int64]([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()) + '}}'
  [System.IO.File]::WriteAllText($result, $payload, (New-Object System.Text.UTF8Encoding($false)))
  try {{
    if ($restartArgs) {{
      Start-Process -FilePath $exe -ArgumentList $restartArgs -WorkingDirectory {cwd} | Out-Null
    }} else {{
      Start-Process -FilePath $exe -WorkingDirectory {cwd} | Out-Null
    }}
  }} catch {{}}
  Write-Host ''
  Write-Host '  x The reset worker stopped unexpectedly. Wazi Code was reopened.' -ForegroundColor Red
  Start-Sleep -Seconds 15
}}
Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force
"#
    )
}

#[cfg(target_os = "windows")]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(target_os = "windows")]
fn windows_argument(value: &str) -> String {
    if !value.chars().any(|c| c.is_whitespace() || c == '"') {
        return value.to_owned();
    }
    let mut result = String::from("\"");
    let mut backslashes = 0usize;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            result.push_str(&"\\".repeat(backslashes * 2 + 1));
            result.push('"');
            backslashes = 0;
            continue;
        }
        result.push_str(&"\\".repeat(backslashes));
        result.push(ch);
        backslashes = 0;
    }
    result.push_str(&"\\".repeat(backslashes * 2));
    result.push('"');
    result
}

fn read_marker(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn remove_marker(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn write_marker(path: &Path, value: &Value) {
    let _ = std::fs::write(path, value.to_string());
}

fn disarm(s: &mut App, continue_path: &Path, failure: Option<(&str, &str)>) {
    remove_marker(continue_path);
    {
        let slot = s.kernel.slots.get_mut(&USAGE_RESET);
        slot.continue_session = None;
        slot.loaded = true;
    }
    if let Some((title, body)) = failure {
        crate::status_toast::fail(s, title, body);
    }
}

/// Every gate the normal send path applies before a plain prompt leaves the composer, plus the
/// hydration and model-picker readiness the restored window needs before `continue` can go out.
fn continue_ready(s: &App, session: &str) -> bool {
    let Source::Live { allow_send: true, writes: Some(_), .. } = &*s.source else { return false };
    let Route::Session { id, .. } = &*s.route else { return false };
    if id.as_str() != session {
        return false;
    }
    if s.opening.is_some() {
        return false;
    }
    if s.launch.cold_transcripts.contains_key(session) {
        return false;
    }
    if !rune::Tracked::untracked(&s.pages).sync.live(session) {
        return false;
    }
    if s.busy(session) {
        return false;
    }
    if crate::free_limit::active(s) {
        return false;
    }
    if !s.composer.text.trim().is_empty() {
        return false;
    }
    if s.composer_ext.attach.any()
        || !s.composer_ext.attach.uploads.is_empty()
        || !s.composer_ext.attach.context.is_empty()
    {
        return false;
    }
    if s.kernel.slots.get(&crate::quote::QUOTE).any() {
        return false;
    }
    if s.has_pending_draft_blobs() {
        return false;
    }
    if s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
        return false;
    }
    if crate::dictation::is_active(s) {
        return false;
    }
    if let Some(q) = crate::queue::QueueHost::queue_ops(s).get(session)
        && (q.undoing() || q.editing().is_some())
    {
        return false;
    }
    let resolved = s.picked_choice().1.unwrap_or_else(|| s.selection().model);
    if resolved.id.is_empty()
        || !s.composer_ext.pickers.models_loaded()
        || !s.composer_ext.pickers.is_model_available(&resolved)
    {
        return false;
    }
    true
}

fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    if !s.persists() {
        return false;
    }
    let Some(data) = crate::dirs::data() else { return false };
    let (cooldown_until, cooldown_changed) = {
        let slot = s.kernel.slots.get_mut(&USAGE_RESET);
        let changed = refresh_cooldown(slot);
        (slot.cooldown_until, changed)
    };
    if cooldown_until > wall_now_ms() {
        let wait = (cooldown_until - wall_now_ms()).clamp(250, 30_000) as u64;
        tx.wake_after(Duration::from_millis(wait));
    }
    if cooldown_changed {
        tx.wake_after(Duration::from_millis(200));
    }
    let result_changed = poll_markers(s, tx, &data);
    result_changed || cooldown_changed
}

fn poll_markers(s: &mut App, tx: &mut Tx, data: &Path) -> bool {
    let pending_path = data.join(PENDING_FILE);
    let result_path = data.join(RESULT_FILE);
    let continue_path = data.join(CONTINUE_FILE);

    if result_path.is_file() {
        if !crate::storage::is_ready() {
            tx.wake_after(Duration::from_millis(250));
            return false;
        }
        let result = read_marker(&result_path);
        let pending = read_marker(&pending_path);
        remove_marker(&result_path);
        remove_marker(&pending_path);
        let ok = result.as_ref().and_then(|v| v["ok"].as_bool()).unwrap_or(false);
        let message = result
            .as_ref()
            .and_then(|v| v["message"].as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let relaunch_error = result
            .as_ref()
            .and_then(|v| v["relaunchError"].as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if ok {
            record_success(&data, *s.now_ms);
            crate::free_limit::clear(s);
            let session = pending
                .as_ref()
                .and_then(|v| v["session"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            if let Some(session) = session {
                let armed = Continue {
                    session,
                    started_at: *s.now_ms,
                    ready_at: *s.now_ms,
                    attempts: 0,
                };
                write_marker(&continue_path, &json!({ "session": armed.session, "startedAt": armed.started_at }));
                {
                    let slot = s.kernel.slots.get_mut(&USAGE_RESET);
                    slot.continue_session = Some(armed);
                    slot.loaded = true;
                }
                crate::status_toast::succeed(s, "Usage reset", "Free usage is ready. Continuing in this chat...");
            } else {
                crate::status_toast::succeed(s, "Usage reset", "Free usage is ready on the new connection.");
            }
            if !relaunch_error.is_empty() {
                crate::status_toast::fail(s, "Usage reset", relaunch_error);
            }
        } else {
            let detail = if message.is_empty() {
                "Free usage could not be restored. Open the Egress router dialog for details, or check the reset console window.".to_owned()
            } else {
                message
            };
            crate::status_toast::fail(s, "Usage reset", detail);
        }
        tx.wake_after(Duration::from_millis(200));
        return true;
    }

    if pending_path.is_file() {
        let pending = read_marker(&pending_path);
        let started = pending.as_ref().and_then(|v| v["startedAt"].as_i64());
        let recent = started.is_some_and(|at| s.now_ms.saturating_sub(at) <= PENDING_STALE_MS);
        if recent {
            tx.wake_after(Duration::from_millis(1000));
            return false;
        }
        remove_marker(&pending_path);
        crate::status_toast::fail(s, "Usage reset", "The reset did not finish. Try again from the free usage panel.");
        return true;
    }

    let armed = {
        let slot = s.kernel.slots.get_mut(&USAGE_RESET);
        if !slot.loaded {
            slot.loaded = true;
            if continue_path.is_file() {
                let value = read_marker(&continue_path);
                let session = value
                    .as_ref()
                    .and_then(|v| v["session"].as_str())
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                let started_at = value.as_ref().and_then(|v| v["startedAt"].as_i64());
                if let (Some(session), Some(started_at)) = (session, started_at) {
                    slot.continue_session = Some(Continue {
                        session,
                        started_at,
                        ready_at: started_at,
                        attempts: 0,
                    });
                } else {
                    remove_marker(&continue_path);
                }
            }
        }
        slot.continue_session.clone()
    };
    let Some(mut armed) = armed else {
        return auto_poll(s, tx, &data);
    };

    if *s.now_ms < armed.ready_at {
        let wait = (armed.ready_at - *s.now_ms).clamp(1, 30_000) as u64;
        tx.wake_after(Duration::from_millis(wait));
        return false;
    }

    if s.now_ms.saturating_sub(armed.started_at) > CONTINUE_TIMEOUT_MS || crate::free_limit::active(s) {
        disarm(s, &continue_path, None);
        return true;
    }
    if !continue_ready(s, &armed.session) {
        tx.wake_after(Duration::from_millis(250));
        return false;
    }

    *s.composer = rune::TextEdit::new("continue");
    s.submit_mode(crate::send::SubmitMode::Default, tx);
    if s.composer.text.is_empty() {
        disarm(s, &continue_path, None);
        return true;
    }
    // The composer still holds the prompt, so the submit was withheld. Clear our draft and try
    // again a few times, then stop rather than leaving the draft behind.
    *s.composer = rune::TextEdit::new("");
    armed.attempts += 1;
    if armed.attempts >= CONTINUE_ATTEMPTS {
        disarm(s, &continue_path, Some(("Usage reset", "Free usage is ready, but the chat could not continue automatically.")));
        return true;
    }
    s.kernel.slots.get_mut(&USAGE_RESET).continue_session = Some(armed);
    tx.wake_after(Duration::from_millis(400));
    false
}

/// Whether the configured Egress backend can be rotated automatically from the free-limit panel.
/// When the in-app Egress router owns automatic rotation (`enabled && auto` on a rotatable
/// backend), the worker must not run its own reset loop. An organization-managed WARP
/// registration is refused by the worker, so never restart for it.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn auto_backend_ok() -> bool {
    let prefs = crate::wazi_router::load_prefs();
    if prefs.owns_auto_rotation() {
        return false;
    }
    match prefs.backend {
        crate::wazi_router::Backend::Warp => warp_auto_allowed(),
        crate::wazi_router::Backend::Tor => prefs.enabled,
        crate::wazi_router::Backend::Proxy => prefs.enabled && prefs.rotatable(),
        crate::wazi_router::Backend::WireGuard => false,
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn auto_backend_ok() -> bool {
    false
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn warp_auto_allowed() -> bool {
    static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALLOWED.get_or_init(|| {
        let Some(cli) = crate::wazi_router::resolve_cli() else { return true };
        crate::wazi_router::warp_managed(&cli) != Some(true)
    })
}

/// Starts a full Reset usage automatically when the free-tier hold appears on a backend the
/// worker can rotate. Attempts are persisted per hold with exponential backoff and a hard cap so
/// a failing reset never restart-loops; after a verified success the next automatic reset waits
/// out a short success gap. Returns whether the UI changed.
fn auto_poll(s: &mut App, tx: &mut Tx, data: &Path) -> bool {
    let Some(hold) = crate::free_limit::hold_reset(s) else { return false };
    if !crate::free_limit::active(s) || !matches!(*s.route, Route::Session { .. }) {
        return false;
    }
    let now = *s.now_ms;
    {
        let slot = s.kernel.slots.get_mut(&USAGE_RESET);
        if slot.auto_checked_at > 0 && now >= slot.auto_checked_at && now - slot.auto_checked_at < AUTO_CHECK_MS {
            tx.wake_after(Duration::from_millis(AUTO_CHECK_MS as u64));
            return false;
        }
        slot.auto_checked_at = now;
    }
    if !auto_backend_ok() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // The registration cooldown only gates Cloudflare WARP rotations.
        if crate::wazi_router::load_prefs().backend == crate::wazi_router::Backend::Warp {
            let now_ms = crate::rotation_guard::now_ms();
            if let Some(cd) = crate::rotation_guard::active(now_ms) {
                let wait = (cd.until - now_ms).clamp(250, 30_000) as u64;
                tx.wake_after(Duration::from_millis(wait));
                return false;
            }
        }
    }
    let path = data.join(AUTO_FILE);
    let key = hold_key(Some(hold));
    let mut auto = read_auto(&path);
    if auto.hold != key {
        auto.failures = 0;
        auto.last_attempt_at = 0;
        auto.hold = key;
    }
    if auto.failures >= AUTO_MAX_FAILURES {
        return false;
    }
    let wait_until = if auto.failures > 0 {
        auto.last_attempt_at.saturating_add(auto_retry_ms(auto.failures))
    } else if auto.last_ok_at > 0 {
        auto.last_ok_at.saturating_add(AUTO_SUCCESS_GAP_MS)
    } else {
        0
    };
    if now < wait_until {
        let wait = (wait_until - now).clamp(50, 30_000) as u64;
        tx.wake_after(Duration::from_millis(wait));
        return false;
    }
    crate::status_toast::say(s, "Usage limit", "Free limit reached. Resetting usage automatically…");
    match start_inner(s, tx) {
        Ok(()) => true,
        Err(message) => {
            auto.failures = auto.failures.saturating_add(1);
            auto.last_attempt_at = now;
            write_auto(&path, &auto);
            crate::status_toast::fail(s, "Reset usage", message);
            true
        }
    }
}

/// Kernel feature registration for Reset usage: its button state plus the marker poll that
/// clears the hold, reports failures and auto-continues the reset session.
pub struct UsageResetFeature;

impl Feature<App> for UsageResetFeature {
    fn id(&self) -> &'static str {
        "feature.usage_reset"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&USAGE_RESET);
        builder
            .schedule(crate::tick::stage::INGEST_HYDRATE, "usage_reset.poll", poll)
            .after("free_limit.poll");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::sh_quote;

    #[test]
    fn quotes_shell_words() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("with space"), "'with space'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
    }
}

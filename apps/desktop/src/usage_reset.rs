//! Reset usage: closes Wazi Code, opens a small console supervisor that runs this executable's
//! `--usage-reset-worker` mode (which rotates the Cloudflare WARP address using the Egress
//! router's shared helpers, verifies with the bundled CLI that free usage works again, clears
//! only the saved free-tier sign-in after verified success, and relaunches Wazi Code), then sends
//! `continue` in the session that was open.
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

/// A pending marker older than this without a result came from an interrupted reset.
const PENDING_STALE_MS: i64 = 45 * 60_000;
/// How long a restored app waits for the reset session to hydrate before giving up.
const CONTINUE_TIMEOUT_MS: i64 = 180_000;
/// How many times a withheld auto-continue submit is retried before stopping.
const CONTINUE_ATTEMPTS: u32 = 12;

pub(crate) static USAGE_RESET: Slot<UsageReset> = Slot::new();

#[derive(Clone, Debug)]
struct Continue {
    session: String,
    started_at: i64,
    attempts: u32,
}

#[derive(Default)]
pub struct UsageReset {
    continue_session: Option<Continue>,
    loaded: bool,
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
    match spawn(s) {
        Ok(()) => {
            let slot = s.kernel.slots.get_mut(&USAGE_RESET);
            slot.continue_session = None;
            slot.loaded = true;
            tx.quit();
        }
        Err(message) => crate::status_toast::fail(s, "Reset usage", message),
    }
}

fn spawn(s: &App) -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = s;
        Err("Reset usage is available on Windows only.".to_owned())
    }
    #[cfg(target_os = "windows")]
    {
        spawn_windows(s)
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

    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/c")
        .arg("start")
        .arg("")
        .arg("powershell.exe")
        .arg("-NoLogo")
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
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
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
        if ok {
            crate::free_limit::clear(s);
            let session = pending
                .as_ref()
                .and_then(|v| v["session"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            if let Some(session) = session {
                let armed = Continue { session, started_at: *s.now_ms, attempts: 0 };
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
        } else {
            let detail = if message.is_empty() {
                "Free usage could not be restored. Try again in a few minutes.".to_owned()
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
                    slot.continue_session = Some(Continue { session, started_at, attempts: 0 });
                } else {
                    remove_marker(&continue_path);
                }
            }
        }
        slot.continue_session.clone()
    };
    let Some(mut armed) = armed else {
        return false;
    };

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

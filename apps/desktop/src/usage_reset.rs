//! Reset usage: closes Wazi Code, opens a console that rotates the Cloudflare WARP address,
//! clears stored auth and verifies with the bundled CLI that free usage works again, then
//! relaunches Wazi Code and sends `continue` in the session that was open.
//!
//! Markers live next to the app database (`crate::dirs::data()`):
//! - `usage-reset-pending.json`: `{ "startedAt": ms, "session": id | null }` written on press.
//! - `usage-reset-result.json`: `{ "ok": bool, "message": text, "finishedAt": ms }` from the console.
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
const PENDING_STALE_MS: i64 = 30 * 60_000;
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

/// Reset usage press: write the pending marker, open the reset console, then quit so the console
/// can stop the engine, clear auth and rotate the address before relaunching.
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

    let probe = crate::servers::sidecar::probe_binary();
    let engine_auth = crate::dirs::engine_root().map(|root| root.join("data").join("opencode").join("auth.json"));
    let script = build_script(probe.as_deref(), engine_auth.as_deref(), &result_path)?;
    let script_path = std::env::temp_dir().join(format!("wazi-usage-reset-{}.ps1", std::process::id()));
    let mut bytes = Vec::with_capacity(script.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(script.as_bytes());
    if let Err(e) = std::fs::write(&script_path, bytes) {
        let _ = std::fs::remove_file(&pending_path);
        return Err(format!("Could not write the reset console script: {e}"));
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
            let _ = std::fs::remove_file(&script_path);
            Err(format!("Could not open the reset console: {e}"))
        }
    }
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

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

fn build_script(probe: Option<&Path>, engine_auth: Option<&Path>, result_path: &Path) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate Wazi Code: {e}"))?;
    let cwd = std::env::current_dir().map_err(|e| format!("Could not locate the working directory: {e}"))?;
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let restart_args = args.iter().map(|a| windows_argument(a)).collect::<Vec<_>>().join(" ");
    let warp_override = std::env::var("WARP_CLI").unwrap_or_default();
    let probe = ps_quote(&probe.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    let exe = ps_quote(&exe.to_string_lossy());
    let restart_args = ps_quote(&restart_args);
    let cwd = ps_quote(&cwd.to_string_lossy());
    let engine_auth = ps_quote(&engine_auth.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    let result_path = ps_quote(&result_path.to_string_lossy());
    let warp_override = ps_quote(&warp_override);
    Ok(SCRIPT
        .replace("__PROBE_CLI__", &probe)
        .replace("__APP_PID__", &std::process::id().to_string())
        .replace("__RESTART_EXE__", &exe)
        .replace("__RESTART_ARGS__", &restart_args)
        .replace("__RESTART_CWD__", &cwd)
        .replace("__ENGINE_AUTH__", &engine_auth)
        .replace("__RESULT_PATH__", &result_path)
        .replace("__WARP_CLI_OVERRIDE__", &warp_override))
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

const SCRIPT: &str = r##"$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}
try { $Host.UI.RawUI.WindowTitle = 'Wazi Code - Reset usage' } catch {}
Clear-Host

Write-Host '  W A Z I   C O D E' -ForegroundColor Cyan
Write-Host '  Reset usage' -ForegroundColor White
Write-Host ''
Write-Host '  Rotating the Cloudflare WARP address and checking whether free usage is available again.' -ForegroundColor White
Write-Host ''

$probeCli = __PROBE_CLI__
$appPid = __APP_PID__
$restartExe = __RESTART_EXE__
$restartArgs = __RESTART_ARGS__
$restartCwd = __RESTART_CWD__
$engineAuth = __ENGINE_AUTH__
$resultPath = __RESULT_PATH__
$warpOverride = __WARP_CLI_OVERRIDE__
$cli = ''
$proxyMode = $false
$proxy = $null

function Step($text) { Write-Host "  > $text" -ForegroundColor DarkGray }
function Ok($text) { Write-Host "  + $text" -ForegroundColor Green }
function Bad($text) { Write-Host "  x $text" -ForegroundColor Red }

function Write-Result([bool]$ok, [string]$message) {
  try {
    $directory = Split-Path -Parent $resultPath
    if ($directory -and -not (Test-Path -LiteralPath $directory)) {
      New-Item -ItemType Directory -Force -Path $directory | Out-Null
    }
    $payload = [ordered]@{
      ok = $ok
      message = $message
      finishedAt = [int64]((Get-Date).ToUniversalTime() - [datetime]'1970-01-01T00:00:00Z').TotalMilliseconds
    } | ConvertTo-Json -Compress
    [System.IO.File]::WriteAllText($resultPath, $payload, (New-Object System.Text.UTF8Encoding($false)))
  } catch {}
}

function WarpCli {
  if ($warpOverride -and (Test-Path -LiteralPath $warpOverride -PathType Leaf)) {
    return $warpOverride
  }
  $candidates = @()
  foreach ($base in @($env:ProgramFiles, [Environment]::GetEnvironmentVariable('ProgramFiles(x86)'), $env:LOCALAPPDATA)) {
    if ($base) {
      $candidates += (Join-Path $base 'Cloudflare\Cloudflare WARP\warp-cli.exe')
    }
  }
  foreach ($path in $candidates) {
    if ($path -and (Test-Path -LiteralPath $path -PathType Leaf)) {
      return $path
    }
  }
  return $null
}

function InstallWarp {
  $msi = Join-Path $env:TEMP 'Cloudflare_WARP_installer.msi'

  Step 'downloading the Cloudflare WARP client...'
  Invoke-WebRequest 'https://downloads.cloudflareclient.com/v1/download/windows/ga' -OutFile $msi -UseBasicParsing

  if (-not (Test-Path -LiteralPath $msi -PathType Leaf)) {
    throw 'the WARP installer did not finish downloading.'
  }

  Step 'installing Cloudflare WARP - accept the Windows prompt if one appears...'
  $install = Start-Process msiexec -ArgumentList @('/i', ('"' + $msi + '"'), '/qn', '/norestart') -Verb RunAs -Wait -PassThru -ErrorAction Stop

  Remove-Item $msi -Force -ErrorAction SilentlyContinue

  if (@(0, 3010) -notcontains $install.ExitCode) {
    throw ('the WARP installer exited with code ' + $install.ExitCode)
  }
  Start-Sleep -Seconds 3

  $found = WarpCli

  if (-not $found) {
    throw 'the install finished but warp-cli.exe is still missing.'
  }

  return $found
}

function Update-WarpMode {
  $script:proxyMode = $false
  $script:proxy = $null

  if (-not $cli) { return }

  try {
    $raw = (& $cli --accept-tos --no-ansi -j settings 2>$null | Out-String)
    $json = $raw | ConvertFrom-Json
    if ($json.settings.operation_mode -eq 'proxy') {
      $port = 40000
      if ($json.settings.proxy_port) { $port = [int]$json.settings.proxy_port }
      $script:proxyMode = $true
      $script:proxy = ('http://127.0.0.1:' + $port)
    }
  } catch {}
}

function Set-ProxyEnv {
  if ($proxyMode -and $proxy) {
    $env:HTTP_PROXY = $proxy
    $env:HTTPS_PROXY = $proxy
    $parts = @()
    foreach ($entry in @($env:NO_PROXY)) {
      if ($entry) {
        foreach ($piece in ($entry -split ',')) {
          $trimmed = $piece.Trim()
          if ($trimmed) { $parts += $trimmed }
        }
      }
    }
    foreach ($loop in @('127.0.0.1', 'localhost', '::1')) {
      if ($parts -notcontains $loop) { $parts += $loop }
    }
    $joined = ($parts | Select-Object -Unique) -join ','
    $env:NO_PROXY = $joined
  } else {
    Remove-Item Env:HTTP_PROXY -ErrorAction SilentlyContinue
    Remove-Item Env:HTTPS_PROXY -ErrorAction SilentlyContinue
  }
}

function TraceIp {
  $request = @{
    UseBasicParsing = $true
    Uri = 'https://www.cloudflare.com/cdn-cgi/trace'
    TimeoutSec = 8
  }

  try {
    if ($proxyMode) {
      if (-not $proxy) { return $null }
      $content = (Invoke-WebRequest @request -Proxy $proxy).Content
    } else {
      $content = (Invoke-WebRequest @request).Content
    }
  } catch {
    return $null
  }

  $content -split '\r?\n' |
    Where-Object { $_ -match '^ip=' } |
    ForEach-Object { $_.Substring(3).Trim() } |
    Select-Object -First 1
}

function TestUsage {
  if (-not $probeCli -or -not (Test-Path -LiteralPath $probeCli -PathType Leaf)) {
    return $null
  }

  $root = Join-Path $env:TEMP 'wazi-usage-probe'

  foreach ($directory in @('data', 'config', 'state', 'cache')) {
    New-Item -ItemType Directory -Force -Path (Join-Path $root $directory) | Out-Null
  }

  $saved = @{}
  foreach ($name in @('XDG_DATA_HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_CACHE_HOME', 'OPENCODE_CONFIG', 'OPENCODE_CONFIG_DIR', 'OPENCODE_CONFIG_CONTENT', 'OPENCODE_DB')) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
  }

  $env:XDG_DATA_HOME = Join-Path $root 'data'
  $env:XDG_CONFIG_HOME = Join-Path $root 'config'
  $env:XDG_STATE_HOME = Join-Path $root 'state'
  $env:XDG_CACHE_HOME = Join-Path $root 'cache'
  foreach ($name in @('OPENCODE_CONFIG', 'OPENCODE_CONFIG_DIR', 'OPENCODE_CONFIG_CONTENT', 'OPENCODE_DB')) {
    Remove-Item -Path ('Env:' + $name) -ErrorAction SilentlyContinue
  }

  try {
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $probeCli
    $start.Arguments = 'run --standalone --model opencode/deepseek-v4.1-flash-free "Reply with exactly WC_OK and nothing else."'
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true

    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $start
    $null = $process.Start()

    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()

    if (-not $process.WaitForExit(45000)) {
      try { $process.Kill() } catch {}
      return $null
    }

    $code = $process.ExitCode
    $text = $stdout.Result + [Environment]::NewLine + $stderr.Result
  } catch {
    return $null
  } finally {
    foreach ($name in $saved.Keys) {
      if ($saved[$name]) {
        Set-Item -Path ('Env:' + $name) -Value $saved[$name]
      } else {
        Remove-Item -Path ('Env:' + $name) -ErrorAction SilentlyContinue
      }
    }
  }

  if ($text -match 'Free usage limit|FreeUsageLimitError|free usage limit') {
    return $false
  }

  if ($code -eq 0 -and $text -match 'WC_OK') {
    return $true
  }

  return $null
}

function ConfirmUsage {
  $successes = 0
  $unverified = $false

  for ($attempt = 1; $attempt -le 3; $attempt++) {
    $result = TestUsage

    if ($result -eq $null) {
      $unverified = $true
      continue
    }

    if ($result) {
      $successes = $successes + 1
      if ($successes -ge 2) { return $true }
      continue
    }

    if ($successes -eq 0) { Step 'free usage is still limited here...' }
  }

  if ($unverified -and $successes -eq 0) {
    Bad 'could not verify free usage with the bundled CLI.'
  }

  return $false
}

function StopEngine {
  foreach ($name in @('bun', 'opencode*')) {
    try { Stop-Process -Name $name -Force -ErrorAction SilentlyContinue } catch {}
  }

  Start-Sleep -Milliseconds 600
}

function ClearAuth {
  $authFiles = @()
  if ($engineAuth) { $authFiles += $engineAuth }
  if ($env:USERPROFILE) { $authFiles += (Join-Path $env:USERPROFILE '.local\share\opencode\auth.json') }
  if ($env:XDG_DATA_HOME) { $authFiles += (Join-Path $env:XDG_DATA_HOME 'opencode\auth.json') }

  foreach ($auth in ($authFiles | Select-Object -Unique)) {
    if (Test-Path -LiteralPath $auth -PathType Leaf) {
      Remove-Item -LiteralPath $auth -Force -ErrorAction SilentlyContinue
      if (-not (Test-Path -LiteralPath $auth)) {
        Ok ('removed ' + $auth)
      }
    }
  }
}

$failure = $null
$success = $false
$verified = $false
$refusals = 0
$sameIp = 0

try {
  if (-not $probeCli -or -not (Test-Path -LiteralPath $probeCli -PathType Leaf)) {
    throw 'the bundled OpenCode CLI was not found, so free usage cannot be verified.'
  }

  Step 'closing Wazi Code...'

  $exitDeadline = (Get-Date).AddSeconds(30)

  while ((Get-Process -Id $appPid -ErrorAction SilentlyContinue) -and (Get-Date) -lt $exitDeadline) {
    Start-Sleep -Milliseconds 250
  }

  if (Get-Process -Id $appPid -ErrorAction SilentlyContinue) {
    throw 'Wazi Code did not close within 30 seconds.'
  }

  Start-Sleep -Milliseconds 400

  Step 'stopping the background engine so the fresh session starts clean...'
  StopEngine

  Step 'clearing the stored sign-in so the next start connects fresh...'
  ClearAuth

  Step 'looking for the Cloudflare WARP client...'

  if ($warpOverride) { $cli = $warpOverride }
  if (-not $cli) { $cli = WarpCli }
  if ($cli -and -not (Test-Path -LiteralPath $cli -PathType Leaf)) { $cli = $null }
  Update-WarpMode
  Set-ProxyEnv

  if ($proxyMode) {
    Step ('WARP is in local proxy mode; using ' + $proxy + ' for network checks.')
  }

  $before = TraceIp

  if (-not $before) {
    if ($proxyMode) {
      Step 'could not read the current address through the WARP proxy yet.'
    } else {
      Step 'could not read the current address.'
    }
  }

  Step 'checking whether free usage still works on the current address...'
  $current = ConfirmUsage

  if ($current -eq $true) {
    $success = $true
    $verified = $true
    Ok 'free usage works here, so the address stays.'
  } else {
    Step 'this address is rate-limited; looking for a fresh one...'
  }

  if (-not $verified) {
    if (-not $cli) {
      try {
        $cli = InstallWarp
        Ok ('WARP installed at ' + $cli)
        Update-WarpMode
        Set-ProxyEnv
      } catch {
        $cli = $null
        Bad ('WARP install failed: ' + $_.Exception.Message)
      }
    }

    if (-not $cli) {
      throw 'Cloudflare WARP is not available, so the address cannot be rotated.'
    }

    Step 'asking Cloudflare for a fresh registration...'

    for ($attempt = 1; $attempt -le 4; $attempt++) {
      if ($attempt -gt 1) {
        $backoff = [int](4 * [Math]::Pow(2, $attempt - 2) + (Get-Random -Minimum 0 -Maximum 4))
        Step "attempt $attempt of 4: waiting $backoff seconds for the rate-limit window..."

        Start-Sleep -Seconds $backoff
      }

      & $cli --accept-tos --no-ansi disconnect | Out-Null
      if ($LASTEXITCODE -ne 0) { Step 'already disconnected.' }

      & $cli --accept-tos --no-ansi registration delete | Out-Null
      if ($LASTEXITCODE -ne 0) { Step 'no old registration to delete; continuing.' }

      & $cli --accept-tos --no-ansi registration new | Out-Null

      if ($LASTEXITCODE -ne 0) {
        Start-Sleep -Seconds 8
        & $cli --accept-tos --no-ansi registration new | Out-Null
      }

      if ($LASTEXITCODE -ne 0) {
        $failure = 'Cloudflare WARP refused the new registration (the service often rate-limits this after a few resets).'
        $refusals = $refusals + 1
        if ($refusals -ge 2) { break }

        continue
      }

      $refusals = 0

      & $cli --accept-tos --no-ansi connect | Out-Null
      if ($LASTEXITCODE -ne 0) {
        Start-Sleep -Seconds 3
        & $cli --accept-tos --no-ansi connect | Out-Null
      }

      if ($LASTEXITCODE -ne 0) { throw 'Cloudflare WARP refused to connect.' }

      Step 'waiting for the new address...'

      $after = $null
      $deadline = (Get-Date).AddSeconds(25)

      while ((Get-Date) -lt $deadline) {
        $ip = $null
        try { $ip = TraceIp } catch {}
        if ($ip -and $ip -ne $before) {
          $after = $ip
          break
        }

        Start-Sleep -Milliseconds 500
      }

      if (-not $after) {
        $failure = 'Cloudflare WARP connected, but the address did not change in time.'
        $sameIp = $sameIp + 1
        if ($sameIp -ge 2) { break }
        continue
      }

      $failure = $null

      Write-Host ''

      if ($before) {
        Ok "new address: $after (was $before)"
      } else {
        Ok "new address: $after"
      }

      $before = $after

      Step 'checking free usage on the new address...'
      $result = ConfirmUsage

      if ($result -eq $true) {
        $success = $true
        $verified = $true
        Ok 'free usage works on this address.'
        break
      }

      $failure = 'every new address was still rate-limited.'
      Step 'still rate-limited; rotating again...'
    }
  }
} catch {
  $failure = $_.Exception.Message
}

if (-not $success) {
  if (-not $failure) { $failure = 'free usage could not be restored on any available address.' }

  if ($cli) {
    Step 'reconnecting WARP so the machine keeps its connection...'
    & $cli --accept-tos --no-ansi connect | Out-Null
    if ($LASTEXITCODE -ne 0) {
      & $cli --accept-tos --no-ansi registration new | Out-Null
      & $cli --accept-tos --no-ansi connect | Out-Null
    }
  }
}

Write-Host ''

if ($success) {
  Ok 'done. Wazi Code is starting again.'
  Write-Result $true ''
} else {
  Bad $failure
  Write-Host ' Wazi Code reopens; the free-limit panel stays until a reset succeeds.' -ForegroundColor DarkGray
  Write-Host ' Try again in a few minutes - free usage moves between addresses.' -ForegroundColor DarkGray
  Write-Result $false $failure
}

Set-ProxyEnv

Step 'starting Wazi Code again...'

try {
  if (-not (Test-Path -LiteralPath $restartExe -PathType Leaf)) {
    throw "Executable not found: $restartExe"
  }

  if (-not (Test-Path -LiteralPath $restartCwd -PathType Container)) {
    throw "Working directory not found: $restartCwd"
  }

  $commandLine = '"' + $restartExe + '"'

  if ($restartArgs) {
    $commandLine = $commandLine + ' ' + $restartArgs
  }

  Start-Process -FilePath $env:ComSpec -ArgumentList ('/c start "" ' + $commandLine) -WorkingDirectory $restartCwd -WindowStyle Hidden -ErrorAction Stop

  Ok 'Wazi Code launch requested.'
} catch {
  Bad "Launch failed: $($_.Exception.Message)"
}

Write-Host ''
Write-Host '========================================' -ForegroundColor Cyan
Write-Host ' Finished. Check the messages above.' -ForegroundColor Cyan
Write-Host '========================================' -ForegroundColor Cyan

Start-Sleep -Seconds 30

if ($success) { exit 0 }
exit 1
"##;

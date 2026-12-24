use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{Job, Msg, Outcome, Report, load_prefs};

const GA_URL: &str = "https://downloads.cloudflareclient.com/v1/download/windows/ga";
const MSI_NAME: &str = "wazi-cloudflare-warp.msi";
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

fn resolve_cli() -> Option<PathBuf> {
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

fn warp_connected(cli: &Path) -> bool {
    if let Some(status) = warp_json(cli, &["status"]) {
        return status["status"].as_str() == Some("Connected");
    }
    let (_, out) = warp(cli, &["status"]);
    out.contains("Connected") && !out.contains("Disconnected")
}

fn warp_managed(cli: &Path) -> Option<bool> {
    warp_json(cli, &["registration", "show"]).and_then(|v| v["managed"].as_bool())
}

fn warp_registered(cli: &Path) -> bool {
    if let Some(reg) = warp_json(cli, &["registration", "show"]) {
        return reg.get("id").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
            || reg.get("device_id").and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    }
    warp(cli, &["registration", "show"]).0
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

fn curl_program() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

fn egress(port: u16) -> (String, String) {
    let proxy = format!("socks5h://127.0.0.1:{port}");
    let (code, stdout, _) = run_full(
        curl_program(),
        &["-sS", "--max-time", "12", "-x", &proxy, "https://www.cloudflare.com/cdn-cgi/trace"],
    );
    if code != Some(0) {
        return (String::new(), String::new());
    }
    let mut ip = String::new();
    let mut warp = String::new();
    for line in stdout.lines() {
        if let Some(v) = line.strip_prefix("ip=") {
            ip = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("warp=") {
            warp = v.trim().to_owned();
        }
    }
    (ip, warp)
}

fn collect_report(cli: Option<&Path>, fallback_port: u16) -> Report {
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
    if report.mode.starts_with("Proxy") {
        let (ip, warp) = egress(report.port);
        report.ip = ip;
        report.warp = warp;
    }
    report
}

fn ensure_proxy(cli: &Path, port: u16) -> Result<(), String> {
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
        let (ok, _) = warp(cli, &["connect"]);
        if !ok {
            sleep_ms(3_000);
            let (ok, out) = warp(cli, &["connect"]);
            if !ok {
                return Err(format!("WARP refused to connect: {}", out.trim()));
            }
        }
    }
    let mut connected = false;
    for _ in 0..28 {
        if warp_connected(cli) {
            connected = true;
            break;
        }
        sleep_ms(700);
    }
    if !connected {
        return Err("WARP did not reach the connected state.".into());
    }
    for _ in 0..20 {
        if super::proxy_listening(port) {
            return Ok(());
        }
        sleep_ms(300);
    }
    Err(format!("WARP connected, but its local proxy is not listening on 127.0.0.1:{port}."))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
}

fn engine_data_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("opencode"));
        }
    }
    home_dir().map(|h| h.join(".local").join("share").join("opencode"))
}

fn engine_db_path() -> Option<PathBuf> {
    let data = engine_data_dir()?;
    if let Ok(db) = std::env::var("OPENCODE_DB") {
        if db.is_empty() || db == ":memory:" {
            return None;
        }
        let path = PathBuf::from(&db);
        return Some(if path.is_absolute() { path } else { data.join(path) });
    }
    Some(data.join("opencode.db"))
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

/// Clears only the saved free-tier identity: the `opencode` entry in the legacy
/// auth file and the matching credential/account rows in the engine database.
/// Other providers' credentials are kept. Affected rows are backed up first
/// under `%APPDATA%\wazi-code\backups\`. Returns true when anything was removed.
fn purge_free_identity() -> Result<bool, String> {
    let mut removed = false;

    if let Some(path) = engine_data_dir().map(|d| d.join("auth.json"))
        && path.is_file()
    {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("could not read the legacy auth file: {e}"))?;
        if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text)
            && let Some(obj) = value.as_object_mut()
            && obj.remove("opencode").is_some()
        {
            let backup = path.with_extension("json.wazi-backup");
            std::fs::write(&backup, &text)
                .map_err(|e| format!("could not back up the legacy auth file: {e}"))?;
            std::fs::write(&path, serde_json::to_string(&value).unwrap_or_default())
                .map_err(|e| format!("could not update the legacy auth file: {e}"))?;
            removed = true;
        }
    }

    if let Some(db_path) = engine_db_path()
        && db_path.is_file()
    {
        let mut conn = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .map_err(|e| format!("could not open the engine database: {e}"))?;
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

        if !credential.is_empty() || !account.is_empty() || !control_account.is_empty() {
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
                std::fs::write(
                    backups.join(format!("free-identity-{secs}.json")),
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
            removed = true;
        }
    }

    Ok(removed)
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
        };
    }
    Outcome {
        ok: true,
        summary: "WARP status refreshed.".into(),
        report: Some(report),
        restart_engine: false,
        enable_routing: false,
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
        };
    };
    if warp_managed(&cli) == Some(true) {
        return Outcome {
            ok: false,
            summary: "This WARP registration is managed by an organization, so Wazi will not rotate it.".into(),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    step_text(step, "Checking the current address…");
    if let Err(err) = ensure_proxy(&cli, port) {
        return Outcome {
            ok: false,
            summary: err,
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    let before = egress(port).0;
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
        let _ = warp(&cli, &["disconnect"]);
        let _ = warp(&cli, &["registration", "delete"]);
        let (ok, _) = warp(&cli, &["registration", "new"]);
        let ok = if ok {
            true
        } else {
            sleep_ms(4_000);
            warp(&cli, &["registration", "new"]).0
        };
        if !ok {
            refusals += 1;
            failure = "Cloudflare refused a new registration (it rate-limits these after a few resets)."
                .into();
            step_text(step, "Cloudflare refused a new registration.");
            if refusals >= 2 {
                break;
            }
            continue;
        }
        refusals = 0;
        if let Err(err) = configure_proxy(&cli, port) {
            // The daemon can briefly reject settings right after a new registration; give it one
            // short retry before abandoning this attempt.
            sleep_ms(1_200);
            if let Err(retry_err) = configure_proxy(&cli, port) {
                failure = retry_err;
                step_text(step, "Cloudflare WARP proxy settings could not be applied.");
                continue;
            }
        }
        let (ok, _) = warp(&cli, &["connect"]);
        if !ok {
            sleep_ms(3_000);
            let (ok, _) = warp(&cli, &["connect"]);
            if !ok {
                failure = "WARP refused to connect with the new registration.".into();
                continue;
            }
        }
        step_text(step, "Waiting for the new address…");
        let mut new_ip = String::new();
        for _ in 0..36 {
            let (ip, warp_on) = egress(port);
            if !ip.is_empty() && !warp_on.is_empty() && warp_on != "off" && ip != before {
                new_ip = ip;
                break;
            }
            sleep_ms(700);
        }
        if new_ip.is_empty() {
            same_ip += 1;
            failure = "WARP connected, but the address did not change.".into();
            step_text(step, "The address did not change.");
            if same_ip >= 2 {
                break;
            }
            continue;
        }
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
        };
    }
    // A failed rotation may have left WARP without a registration or disconnected. Restore a
    // working proxy so routing keeps going; the next automatic attempt can rotate again.
    step_text(step, "Rotation failed — restoring the WARP proxy…");
    let _ = ensure_proxy(&cli, port);
    Outcome {
        ok: false,
        summary: failure,
        report: Some(collect_report(Some(&cli), port)),
        restart_engine: false,
        enable_routing: false,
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
        };
    };
    step_text(step, "Preparing the Cloudflare WARP local proxy…");
    if let Err(err) = ensure_proxy(&cli, port) {
        return Outcome {
            ok: false,
            summary: format!("Routing was not turned on. {err}"),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    step_text(step, "Checking the route through Cloudflare WARP…");
    let mut verified = false;
    for _ in 0..8 {
        let (ip, warp) = egress(port);
        if !ip.is_empty() && !warp.is_empty() && warp != "off" {
            verified = true;
            break;
        }
        sleep_ms(500);
    }
    if !verified {
        return Outcome {
            ok: false,
            summary: format!(
                "Routing was not turned on. Cloudflare WARP connected, but traffic did not pass through 127.0.0.1:{port}."
            ),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    Outcome {
        ok: true,
        summary: format!("Routing on. Cloudflare WARP proxy is connected on 127.0.0.1:{port}."),
        report: Some(collect_report(Some(&cli), port)),
        restart_engine: true,
        enable_routing: true,
    }
}

#[cfg(windows)]
fn ps_quote_single(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(windows)]
fn job_install(step: &dyn Fn(Msg)) -> Outcome {
    let port = load_prefs().port;
    if let Some(cli) = resolve_cli() {
        // Already present: just configure it.
        step_text(step, "WARP is already installed — configuring proxy mode…");
        return match ensure_proxy(&cli, port) {
            Ok(()) => Outcome {
                ok: true,
                summary: format!("Cloudflare WARP is connected on 127.0.0.1:{port}."),
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: true,
                enable_routing: false,
            },
            Err(err) => Outcome {
                ok: false,
                summary: err,
                report: Some(collect_report(Some(&cli), port)),
                restart_engine: false,
                enable_routing: false,
            },
        };
    }
    step_text(step, "Downloading Cloudflare WARP (about 69 MB)…");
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
        return Outcome {
            ok: false,
            summary: format!("The WARP download failed ({size} bytes received). {}", stderr.trim()),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    step_text(step, "Verifying the Cloudflare signature…");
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
        return Outcome {
            ok: false,
            summary: "The downloaded installer did not pass Cloudflare signature verification.".into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    step_text(step, "Installing — approve the Windows prompt…");
    let install_script = format!(
        "$ErrorActionPreference='Stop'; $p=Start-Process msiexec -Verb RunAs -Wait -PassThru -ArgumentList '/i','\"{quoted}\"','/qn','/norestart'; exit $p.ExitCode"
    );
    let (code, _, _) = run_full(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &install_script],
    );
    let _ = std::fs::remove_file(&msi);
    if !matches!(code, Some(0) | Some(3010)) {
        return Outcome {
            ok: false,
            summary: "Installation was cancelled or declined. Nothing was changed; WARP stays optional."
                .into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
        };
    }
    sleep_ms(3_000);
    let Some(cli) = resolve_cli() else {
        return Outcome {
            ok: false,
            summary: "Install finished, but warp-cli.exe was not found yet. Restart Wazi and try again."
                .into(),
            report: Some(collect_report(None, port)),
            restart_engine: false,
            enable_routing: false,
        };
    };
    step_text(step, "Configuring local proxy mode…");
    match ensure_proxy(&cli, port) {
        Ok(()) => Outcome {
            ok: true,
            summary: format!("Cloudflare WARP installed and connected on 127.0.0.1:{port}."),
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: true,
            enable_routing: false,
        },
        Err(err) => Outcome {
            ok: false,
            summary: err,
            report: Some(collect_report(Some(&cli), port)),
            restart_engine: false,
            enable_routing: false,
        },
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
    }
}

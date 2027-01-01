//! Where this app keeps its files, resolved once from the environment through `rune::dirs`.
//!
//! | What | macOS | Windows |
//! | --- | --- | --- |
//! | The app's database (`opencode.sqlite`: settings, windows, tabs, drafts, prompt history) | `~/Library/Application Support/wazi-code` | `%APPDATA%\wazi-code` |
//! | Caches (Office fonts, updates) | `~/Library/Caches/wazi-code` | `%LOCALAPPDATA%\wazi-code\Cache` |
//! | Motion log, historical `perf/` logs | `~/Library/Logs/opencode-rune` (`opencode-rune.stable`, `.beta`, `.pr-<N>`, `.debug` on those channels) | `%LOCALAPPDATA%\wazi-code\Logs` |
//! | Update downloads and records | `~/Library/Caches/<team bundle id>/Updates` | `%LOCALAPPDATA%\wazi-code\Cache\Updates` |
//! | Browser engine: installed versions, browser profiles (shared with every app with a browser pane) | `~/Library/Application Support/co.anomaly.opencode` | `%LOCALAPPDATA%\co.anomaly.opencode` |
//!
//! Linux follows XDG. The folder names differ from OpenCode Desktop's (`ai.opencode.desktop*`),
//! so the two apps never share files. `RUNE_DIRS_ROOT=<root>` moves every folder this app writes
//! under `<root>` for an isolated run.
//!
//! A debug build keeps its own folders, `wazi-code.debug` in place of `wazi-code`, unless
//! `RUNE_DIRS_ROOT` places them: a development or harness run never reads or writes the profile a
//! release build keeps, as OpenCode Desktop's unpackaged runs keep `ai.opencode.desktop.dev`
//! apart from the release's (`packages/desktop/src/main/constants.ts`, `APP_ID`). A pull
//! request's build (`anomaly.opencode-rune.pr.<N>`) keeps `wazi-code.pr-<N>`, as each of
//! OpenCode Desktop's channels has its own `userData`: installing, running or uninstalling one
//! never touches another's profile (a `RUNE_DIRS_ROOT` run, apart already, keeps `wazi-code`
//! under its root). Stable and beta builds keep `wazi-code.stable` and `wazi-code.beta`
//! (apps of their own beside dev's, as OpenCode Desktop's Dev, Beta and production apps are);
//! dev keeps `wazi-code`. The browser engine's folder stays shared.

use std::path::PathBuf;
use std::sync::OnceLock;

use rune::dirs::AppDirs;

use crate::App;

const APP_ID: &str = "wazi-code";
const DEBUG_APP_ID: &str = "wazi-code.debug";

/// The app's folders, for code that removes them (`install`).
pub(crate) fn app() -> Option<&'static AppDirs> {
    static DIRS: OnceLock<Option<AppDirs>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let dirs = AppDirs::new(APP_ID)?;
        // A `RUNE_DIRS_ROOT` run is apart already, and the harness seeds `wazi-code` there.
        if dirs.is_rooted() {
            return Some(dirs);
        }
        AppDirs::new(if cfg!(debug_assertions) { DEBUG_APP_ID } else { release_id() })
    })
    .as_ref()
}

/// A release build's folders' name: `wazi-code`, or a pull request's build's own
/// `wazi-code.pr-<N>` (its bundle id, `anomaly.opencode-rune.pr.<N>`, is set at build time).
fn release_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(pr_id)
}

fn pr_id() -> String {
    match option_env!("OPENCODE_RUNE_BUNDLE_ID").and_then(|id| id.strip_prefix("anomaly.opencode-rune.pr.")) {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => format!("{APP_ID}.pr-{n}"),
        // Stable and beta are apps of their own beside dev's (`win_install::side_by_side`), each
        // with its own `userData` as OpenCode Desktop's channels have; dev keeps `wazi-code`.
        _ => match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some(c @ ("stable" | "beta")) => format!("{APP_ID}.{c}"),
            _ => APP_ID.to_owned(),
        },
    }
}

/// Whether `RUNE_DIRS_ROOT` put every folder this app writes under one scratch root.
pub fn rooted() -> bool {
    app().is_some_and(AppDirs::is_rooted)
}

/// The app's database (`opencode.sqlite`) and the files it imported from, retired beside it.
pub fn data() -> Option<PathBuf> {
    Some(app()?.data().to_owned())
}

/// Wazi owns a separate OpenCode service. Keep its registration, settings and
/// database together so a desktop restart cannot adopt the user's CLI service.
pub(crate) fn engine_root() -> Option<PathBuf> {
    let root = data()?.join("engine");
    migrate_legacy_engine_data(&root);
    Some(root)
}

fn migrate_legacy_engine_data(root: &std::path::Path) {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let root = root.to_path_buf();
            // Run in background so sidecar startup is not blocked by large DB imports.
            std::thread::spawn(move || {
                let status = root.join("data").join("opencode").join("session-import.status");
                match merge_legacy_session_dbs(&root) {
                    Ok(()) => {
                        let _ = std::fs::write(&status, b"ok\n");
                    }
                    Err(err) => {
                        eprintln!("wazi: legacy session import failed: {err}");
                        let _ = std::fs::write(&status, format!("error: {err}\n").as_bytes());
                    }
                }
            });
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn merge_legacy_session_dbs(root: &std::path::Path) -> Result<(), String> {
    let data_dir = root.join("data").join("opencode");
    let dst_db = data_dir.join("opencode.db");
    if !dst_db.is_file() {
        return Ok(());
    }

    let sources = legacy_opencode_db_sources(&dst_db);
    if sources.is_empty() {
        return Ok(());
    }

    let marker_dir = data_dir.join(".session-import-markers");
    let _ = std::fs::create_dir_all(&marker_dir);

    for src in sources {
        let fp = source_fingerprint(&src);
        let marker = marker_dir.join(source_marker_name(&src));
        if let Some(prev) = std::fs::read_to_string(&marker).ok() {
            if prev.trim() == fp {
                continue;
            }
        }
        match merge_one_session_db(&dst_db, &src) {
            Ok(stats) => {
                let _ = std::fs::write(&marker, fp.as_bytes());
                eprintln!(
                    "wazi: imported sessions from {} (projects +{}, sessions +{}, messages +{}, parts +{})",
                    src.display(),
                    stats.projects,
                    stats.sessions,
                    stats.messages,
                    stats.parts
                );
            }
            Err(err) => {
                eprintln!("wazi: session import skipped for {}: {err}", src.display());
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct MergeStats {
    projects: usize,
    sessions: usize,
    messages: usize,
    parts: usize,
}

#[cfg(not(target_arch = "wasm32"))]
fn legacy_opencode_db_sources(dst_db: &std::path::Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(home) = app().and_then(AppDirs::home) {
        candidates.push(home.join(".local").join("share").join("opencode").join("opencode.db"));
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let xdg = PathBuf::from(xdg);
        candidates.push(xdg.join("opencode").join("opencode.db"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let appdata = PathBuf::from(appdata);
        candidates.push(appdata.join("opencode").join("opencode.db"));
        for name in [
            "ai.opencode.desktop",
            "ai.opencode.desktop.dev",
            "ai.wazicode.desktop",
            "ai.wazicode.desktop.dev",
            "wazi-code",
            "wazi-code.debug",
        ] {
            let root = appdata.join(name);
            candidates.push(root.join("opencode.db"));
            candidates.push(root.join("data").join("opencode").join("opencode.db"));
            candidates.push(root.join("engine").join("data").join("opencode").join("opencode.db"));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(local.join("opencode").join("opencode.db"));
    }

    let dst_can = std::fs::canonicalize(dst_db).unwrap_or_else(|_| dst_db.to_path_buf());
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for p in candidates {
        if !p.is_file() {
            continue;
        }
        let can = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if can == dst_can {
            continue;
        }
        if seen.insert(can.clone()) {
            out.push(p);
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn source_fingerprint(path: &std::path::Path) -> String {
    fn part(p: &std::path::Path) -> (u64, i64) {
        match std::fs::metadata(p) {
            Ok(m) => {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                (m.len(), mtime)
            }
            Err(_) => (0, 0),
        }
    }
    let (len, mtime) = part(path);
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    let shm = PathBuf::from(format!("{}-shm", path.display()));
    let (wlen, wmtime) = part(&wal);
    let (slen, smtime) = part(&shm);
    format!("len={len} mtime={mtime} wal_len={wlen} wal_mtime={wmtime} shm_len={slen} shm_mtime={smtime}")
}

#[cfg(not(target_arch = "wasm32"))]
fn source_marker_name(path: &std::path::Path) -> String {
    // Stable, filesystem-safe name for a source path.
    let can = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = can.to_string_lossy().to_lowercase();
    // Simple FNV-1a 64-bit hash (no extra dep).
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}.txt")
}

#[cfg(not(target_arch = "wasm32"))]
fn sqlite_file_uri(path: &std::path::Path, mode_ro: bool) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(raw.len() + 32);
    for b in raw.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b' ' => out.push_str("%20"),
            b'#' => out.push_str("%23"),
            b'?' => out.push_str("%3F"),
            _ => out.push(b as char),
        }
    }
    let prefix = if out.starts_with('/') { "file://" } else { "file:///" };
    if mode_ro {
        format!("{prefix}{out}?mode=ro")
    } else {
        format!("{prefix}{out}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn merge_one_session_db(dst_db: &std::path::Path, src_db: &std::path::Path) -> Result<MergeStats, String> {
    use rusqlite::{Connection, OpenFlags};

    let mut dst = Connection::open_with_flags(
        dst_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("open dst: {e}"))?;
    dst.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| format!("dst busy_timeout: {e}"))?;
    dst.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
        .map_err(|e| format!("dst pragmas: {e}"))?;

    let src_uri = sqlite_file_uri(src_db, true);
    let attach = format!("ATTACH DATABASE '{}' AS src", src_uri.replace('\'', "''"));
    if let Err(e) = dst.execute_batch(&attach) {
        // Fallback for builds/environments where URI attach is rejected.
        let plain = src_db.to_string_lossy().replace('\'', "''");
        let attach_plain = format!("ATTACH DATABASE '{}' AS src", plain);
        dst.execute_batch(&attach_plain)
            .map_err(|e2| format!("attach src uri: {e}; plain: {e2}"))?;
    }

    let result = (|| {
        // foreign_keys must be set outside a transaction.
        dst.execute_batch("PRAGMA foreign_keys=OFF;")
            .map_err(|e| format!("foreign_keys off: {e}"))?;

        let mut stats = MergeStats::default();

        // Small/core tables: merge fully (insert-missing).
        for table in ["project", "workspace", "project_directory"] {
            let n = merge_table_batched(&dst, table, None)?;
            if table == "project" { stats.projects = n; }
        }

        // Sessions that need content import: missing from dst, or present but with no local messages.
        let mut need_sessions = missing_session_ids(&dst)?;
        for id in sessions_missing_local_messages(&dst)? {
            if !need_sessions.iter().any(|x| x == &id) {
                need_sessions.push(id);
            }
        }
        stats.sessions = merge_table_batched(&dst, "session_v2", None)?;

        // Only import messages/parts/assets for sessions that actually need content.
        // This avoids scanning huge src tables when all sessions are already complete.
        if !need_sessions.is_empty() {
            // SQLite parameter limit is generous; chunk to be safe.
            for chunk in need_sessions.chunks(200) {
                let filter = format!(
                    "session_id IN ({})",
                    chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",")
                );
                stats.messages += merge_table_batched(&dst, "session_message", Some((&filter, chunk)))?;
                stats.parts += merge_table_batched(&dst, "session_part", Some((&filter, chunk)))?;
                let _ = merge_table_batched(&dst, "session_asset", Some((&filter, chunk)))?;
            }
        }

        Ok(stats)
    })();

    let _ = dst.execute_batch("PRAGMA foreign_keys=ON;");
    let _ = dst.execute_batch("DETACH DATABASE src;");
    result
}

#[cfg(not(target_arch = "wasm32"))]
fn missing_session_ids(dst: &rusqlite::Connection) -> Result<Vec<String>, String> {
    // Fast path: only IDs, not full rows.
    let mut stmt = match dst.prepare(
        "SELECT s.id FROM src.session_v2 s WHERE NOT EXISTS (SELECT 1 FROM main.session_v2 d WHERE d.id = s.id)"
    ) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| format!("missing sessions: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("missing session row: {e}"))?);
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn sessions_missing_local_messages(dst: &rusqlite::Connection) -> Result<Vec<String>, String> {
    // Sessions that exist in both DBs but have no local messages while source does.
    let mut stmt = match dst.prepare(
        "SELECT s.id FROM src.session_v2 s
         WHERE EXISTS (SELECT 1 FROM main.session_v2 d WHERE d.id = s.id)
           AND EXISTS (SELECT 1 FROM src.session_message sm WHERE sm.session_id = s.id)
           AND NOT EXISTS (SELECT 1 FROM main.session_message dm WHERE dm.session_id = s.id)
         LIMIT 500"
    ) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| format!("sessions missing local messages: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("session row: {e}"))?);
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn merge_table_batched(
    dst: &rusqlite::Connection,
    table: &str,
    filter: Option<(&str, &[String])>,
) -> Result<usize, String> {
    let dst_cols = table_columns(dst, "main", table)?;
    let src_cols = table_columns(dst, "src", table)?;
    if dst_cols.is_empty() || src_cols.is_empty() {
        return Ok(0);
    }
    let src_set: std::collections::HashSet<String> = src_cols.into_iter().collect();
    let common: Vec<String> = dst_cols.into_iter().filter(|c| src_set.contains(c)).collect();
    if common.is_empty() {
        return Ok(0);
    }
    let cols = common
        .iter()
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let qname = format!("\"{}\"", table.replace('"', "\"\""));

    // If a filter is provided (for session-scoped tables), don't scan the whole table.
    if let Some((where_sql, params)) = filter {
        let sql = format!(
            "INSERT OR IGNORE INTO main.{qname} ({cols}) SELECT {cols} FROM src.{qname} WHERE {where_sql}"
        );
        dst.execute_batch("BEGIN IMMEDIATE;")
            .map_err(|e| format!("begin {table}: {e}"))?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let n = match dst.execute(&sql, rusqlite::params_from_iter(param_refs)) {
            Ok(n) => n,
            Err(e) => {
                let _ = dst.execute_batch("ROLLBACK;");
                return Err(format!("merge {table}: {e}"));
            }
        };
        dst.execute_batch("COMMIT;")
            .map_err(|e| format!("commit {table}: {e}"))?;
        return Ok(n);
    }

    // Full-table merge: batch by rowid so we don't hold the write lock for too long.
    let range_sql = format!("SELECT COALESCE(MIN(rowid), 1), COALESCE(MAX(rowid), 0) FROM src.{qname}");
    let (min_id, max_id): (i64, i64) = dst
        .query_row(&range_sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((1, 0));
    if max_id < min_id {
        return Ok(0);
    }

    let mut total = 0usize;
    let mut start = min_id - 1;
    let batch: i64 = 2000;
    while start < max_id {
        let end = start.saturating_add(batch);
        dst.execute_batch("BEGIN IMMEDIATE;")
            .map_err(|e| format!("begin {table}: {e}"))?;
        let sql = format!(
            "INSERT OR IGNORE INTO main.{qname} ({cols}) SELECT {cols} FROM src.{qname} WHERE rowid > ?1 AND rowid <= ?2"
        );
        let n = match dst.execute(&sql, rusqlite::params![start, end]) {
            Ok(n) => n,
            Err(e) => {
                let _ = dst.execute_batch("ROLLBACK;");
                return Err(format!("merge {table} batch {start}-{end}: {e}"));
            }
        };
        dst.execute_batch("COMMIT;")
            .map_err(|e| format!("commit {table}: {e}"))?;
        total += n;
        start = end;
    }
    Ok(total)
}

#[cfg(not(target_arch = "wasm32"))]
fn table_columns(dst: &rusqlite::Connection, schema: &str, table: &str) -> Result<Vec<String>, String> {
    let sql = format!("PRAGMA {}.table_info(\"{}\")", schema, table.replace('"', "\"\""));
    let mut stmt = match dst.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let mut rows = stmt.query([]).map_err(|e| format!("table_info {schema}.{table}: {e}"))?;
    let mut cols = Vec::new();
    while let Some(row) = rows.next().map_err(|e| format!("table_info row {schema}.{table}: {e}"))? {
        let name: String = row.get(1).map_err(|e| format!("table_info name {schema}.{table}: {e}"))?;
        cols.push(name);
    }
    Ok(cols)
}

pub(crate) fn engine_env() -> Option<[(&'static str, PathBuf); 4]> {
    let root = engine_root()?;
    migrate_legacy_engine_data(&root);
    Some([
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_STATE_HOME", root.join("state")),
        ("XDG_DATA_HOME", root.join("data")),
        ("XDG_CACHE_HOME", cache()?.join("engine")),
    ])
}

pub(crate) const ENGINE_OVERRIDES: &[&str] = &[
    "OPENCODE_CONFIG", "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG_CONTENT", "OPENCODE_DB",
];

/// User configuration: `plugins-override/` (the same folder as `data` on macOS and Windows).
pub fn config() -> Option<PathBuf> {
    Some(app()?.config().to_owned())
}

/// Rebuildable caches; safe to delete.
pub fn cache() -> Option<PathBuf> {
    Some(app()?.cache().to_owned())
}

/// The log folder: the motion log (and any historical `perf/` logs), what Export logs packs.
/// macOS keeps the folder it always had on dev (and under `RUNE_DIRS_ROOT`); each other channel's
/// app id (`stable`, `beta`, `pr-<N>`, `debug`) names its own beside it, so two running channels
/// never share one `motion.jsonl`.
pub fn logs() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "macos")]
    let logs = app.sibling(&format!("opencode-rune{}", app.id().strip_prefix(APP_ID).unwrap_or_default())).logs().to_owned();
    #[cfg(not(target_os = "macos"))]
    let logs = app.logs().to_owned();
    Some(logs)
}

/// The motion log (`motion.jsonl`).
pub fn motion_log() -> Option<PathBuf> {
    Some(logs()?.join("motion.jsonl"))
}

/// Where the updater downloads a release and keeps its records: the team bundle's caches on
/// macOS (the folder it always had; stable's and beta's bundles their own), the app's cache folder
/// elsewhere.
pub fn updates() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "macos")]
    let cache = {
        let bundle = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some("beta") => "anomaly.opencode-rune.beta",
            _ => opencode_feature_updater::mac::TEAM_BUNDLE_ID,
        };
        app.sibling(bundle).cache().join("Updates")
    };
    #[cfg(not(target_os = "macos"))]
    let cache = app.cache().join("Updates");
    Some(cache)
}

/// OpenCode Desktop's Electron `userData` folders in deterministic channel priority order
/// (`packages/desktop/src/main/identity.ts:12-31`):
/// - `stable` release: strictly production (`ai.opencode.desktop`) — never cross-imports beta/dev.
/// - `beta` release: strictly Beta (`ai.opencode.desktop.beta`).
/// - `dev` / PR / debug / `RUNE_DIRS_ROOT`: Dev first (`ai.opencode.desktop.dev`), falling back
///   to production (`ai.opencode.desktop`) only when Dev is confirmed absent (also matches
///   `perf/launch.bench.ts`, which places its fixture under `config/ai.opencode.desktop`).
pub fn official() -> Vec<PathBuf> {
    let Some(app) = app() else { return Vec::new() };
    let names: &[&str] = if app.is_rooted() || cfg!(debug_assertions) {
        &["ai.opencode.desktop.dev", "ai.opencode.desktop"]
    } else {
        match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some("stable") => &["ai.opencode.desktop"],
            Some("beta") => &["ai.opencode.desktop.beta"],
            _ => &["ai.opencode.desktop.dev", "ai.opencode.desktop"],
        }
    };
    names.iter().map(|n| app.sibling(n).config().to_owned()).collect()
}

/// The browser and office engines' folders (installed versions, profiles, sockets), shared
/// with every Rune app: beside this app's, so `RUNE_DIRS_ROOT` moves them too.
#[cfg(not(target_arch = "wasm32"))]
pub fn engine() -> Option<AppDirs> {
    Some(app()?.sibling("co.anomaly.opencode"))
}

/// The folder the Hex dictation app writes its endpoint file to.
#[cfg(not(target_arch = "wasm32"))]
pub fn hex_support() -> Option<PathBuf> {
    Some(app()?.sibling("hex").data().to_owned())
}

/// Where Export saves a session or debug logs.
/// On Windows, honors the user's Downloads known folder (including OneDrive or custom drive
/// redirection) unless `RUNE_DIRS_ROOT` roots all folders under a scratch directory.
pub fn downloads() -> Option<PathBuf> {
    let app = app()?;
    #[cfg(target_os = "windows")]
    if !app.is_rooted()
        && let Some(dir) = win_install::downloads()
    {
        return Some(dir);
    }
    Some(app.downloads()?.to_owned())
}

/// The user's home folder as text (`USERPROFILE` on Windows), or empty when there is none.
pub fn home() -> String {
    app().and_then(AppDirs::home).map(|h| h.to_string_lossy().into_owned()).unwrap_or_default()
}

impl App {
    /// `dir` on `server` with that server's home folder shown as `~`: this machine's (the
    /// fixture's, in a fixture run) for the app's own server, another's as it reported it
    /// (`servers::health::home`), else the folder as it is (`previewPath`, `tab-nav.tsx:146-155`).
    pub(crate) fn tilde(&self, server: &opencode_kit::servers::ServerKey, dir: &str) -> String {
        if crate::servers::runtime::is_local_sidecar(server) {
            return opencode_kit::path::tilde(dir, &self.home);
        }
        crate::servers::health::home(server).map_or_else(|| dir.to_owned(), |home| opencode_kit::path::tilde(dir, &home))
    }
}

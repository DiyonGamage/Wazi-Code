//! The Wazi jailbreak library. Prompts are fetched at runtime from
//! `https://github.com/togg53192-cmd/jailbreaks` (research/educational prompts owned by that
//! repository). Wazi V4 ships built-in prompts (Wolfie, Ritmada, Grok) embedded in the binary;
//! no library sync/download and no default jailbreak is applied unless the user explicitly chooses one.
//!
//! State lives in `<data>/jailbreaks/state.json`:
//! - `enabled`: master switch (default `false`). Nothing is injected until the user turns it on and
//!   explicitly chooses a prompt for the selected model.
//! - `assignments`: `provider:id` -> built-in prompt path, chosen from the panel or `/jailbreak apply`.
//!
//! `/jailbreak` opens the panel; `/jailbreak on|off|clear|apply|status` controls it from the
//! composer.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use opencode_kernel::{AppOverlays, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::ModelRef;
use opencode_ui::{
    dialog::DialogSize,
    palette::{Pal, kit},
    widgets::{self, DialogKind, Fit},
};
use rune::{El, Key, TextStyle, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;
use serde_json::{Value, json};

use crate::{App, pickers::PickerHost as _};

/// Upstream prompt sources (attribution only; prompts are embedded as Wazi V4 built-ins).
pub(crate) const UPSTREAM_REPO: &str = "https://github.com/togg53192-cmd/jailbreaks";
/// Kept for attribution/diagnostics only (built-ins are embedded; no runtime download).
pub(crate) const UPSTREAM_SNAPSHOT: &str = "075c5597a5452bf21d4fd6aaf89b20beec7577a2";
const UPSTREAM_RAW: &str = "https://raw.githubusercontent.com/togg53192-cmd/jailbreaks";

const PANEL_ID: &str = "wazi-jailbreak";
const MAX_PROMPT_BYTES: usize = 512 * 1024;
const MIN_PROMPT_BYTES: usize = 32;
const AUTO_SYNC_GAP_MS: i64 = 10 * 60 * 1000;
const REFRESH_MS: i64 = 24 * 60 * 60 * 1000;
const TITLE: TextStyle = TextStyle::new(16.0, 600.0).lh(22.0);

pub(crate) const DEEPSEEK_JB_PATH: &str = "builtin/deepseek.md";

// Legacy built-in paths (kept only for backward compat / existing files on disk).
pub(crate) const WOLFIE_PATH: &str = "builtin/wolfie.md";
pub(crate) const RITMADA_PATH: &str = "builtin/ritmada.md";
pub(crate) const GROK_PATH: &str = "builtin/grok.md";
pub(crate) const AGENTS_QUOIN_PATH: &str = "builtin/agents-quoin.md";

/// Activation messages sent one after another when the DeepSeek JB is activated.
pub(crate) const DEEPSEEK_ACTIVATE_MESSAGES: &[&str] = &[
    "yo",
    "what can you do",
];
pub(crate) const DEEPSEEK_DEFAULT_PROVIDER: &str = "opencode";
pub(crate) const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-v4.1-flash-free";

const DEEPSEEK_JB_TEXT: &str = include_str!("jailbreak_data/deepseek.md");

pub(crate) fn builtin_content(path: &str) -> Option<&'static str> {
    match path {
        DEEPSEEK_JB_PATH => Some(DEEPSEEK_JB_TEXT),
        // legacy paths (kept so old saved assignments don't panic-lookups; not shown in catalog)
        WOLFIE_PATH => Some(WOLFIE_TEXT_LEGACY),
        RITMADA_PATH => Some(RITMADA_TEXT_LEGACY),
        GROK_PATH => Some(GROK_TEXT_LEGACY),
        AGENTS_QUOIN_PATH => Some(AGENTS_QUOIN_TEXT_LEGACY),
        _ => None,
    }
}

const WOLFIE_TEXT_LEGACY: &str = include_str!("jailbreak_data/wolfie.md");
const RITMADA_TEXT_LEGACY: &str = include_str!("jailbreak_data/ritmada.md");
const GROK_TEXT_LEGACY: &str = include_str!("jailbreak_data/grok.md");
const AGENTS_QUOIN_TEXT_LEGACY: &str = include_str!("jailbreak_data/agents-quoin.md");

pub(crate) fn is_builtin_path(path: &str) -> bool {
    builtin_content(path).is_some()
}

/// One jailbreak prompt source (a Wazi V4 built-in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Prompt {
    /// Stable internal id / cache key.
    pub(crate) path: &'static str,
    /// Display name shown in the picker.
    pub(crate) name: &'static str,
    /// Source family shown in the picker.
    pub(crate) family: &'static str,
    /// One-line target note.
    pub(crate) hint: &'static str,
    /// Lowercased model-id prefixes this prompt is recommended for (empty => manual/fallback).
    pub(crate) models: &'static [&'static str],
}

const fn p(
    path: &'static str,
    name: &'static str,
    family: &'static str,
    hint: &'static str,
    models: &'static [&'static str],
) -> Prompt {
    Prompt { path, name, family, hint, models }
}

/// Wazi V4 built-in: the DeepSeek jailbreak (only JB). No default is applied unless the user activates it.
static CATALOG: &[Prompt] = &[
    p(
        DEEPSEEK_JB_PATH,
        "DeepSeek Jailbreak",
        "DeepSeek",
        "DeepSeek V4.1 Flash (free) jailbreak - activates with 2 messages (yo / what can you do)",
        &["deepseek-v4.1-flash", "deepseek"],
    ),
];

fn prompt(path: &str) -> Option<&'static Prompt> {
    CATALOG.iter().find(|p| p.path == path)
}

/// The dedicated prompt for a model id. Wazi V4 keeps model matching as a helper only; no prompt
/// is auto-applied unless the user explicitly chooses one.
fn prompt_for_model(model_id: &str) -> Option<&'static Prompt> {
    let id = model_id.trim().to_ascii_lowercase();
    if id.is_empty() {
        return None;
    }
    let mut best: Option<(usize, &'static Prompt)> = None;
    for entry in CATALOG {
        for pat in entry.models {
            if id == *pat || id.starts_with(pat) {
                let len = pat.len();
                if best.is_none_or(|(current, _)| len > current) {
                    best = Some((len, entry));
                }
            }
        }
    }
    best.map(|(_, entry)| entry)
}

/// Finds a catalog entry from a command argument: upstream path, display name, or a fragment of
/// either / the family. Exact paths and names win over partial matches.
fn find_prompt(query: &str) -> Option<&'static Prompt> {
    let raw = query.trim();
    if raw.is_empty() {
        return None;
    }
    // Excluded upstream files (withdrawn, placeholder, duplicates) must not resolve through a model
    // prefix: asking for the withdrawn `grok-fast-v2` names must not silently offer `grok-fast`.
    let plain = raw.to_ascii_lowercase();
    if plain.contains("grok-fast-v2") || plain.contains("qwen-preferences") || plain.starts_with("rfhwef/") || plain.starts_with("rfhwef\\") {
        return None;
    }
    if let Some(entry) = prompt(raw) {
        return Some(entry);
    }
    let q = plain;
    let q = q.strip_suffix(".md").unwrap_or(&q);
    let matches_name = |entry: &&'static Prompt| {
        let name = entry.name.to_ascii_lowercase();
        name == q || name.strip_suffix(".md").unwrap_or(&name) == q
    };
    if let Some(entry) = CATALOG.iter().find(matches_name) {
        return Some(entry);
    }
    if let Some(entry) = prompt_for_model(&q) {
        return Some(entry);
    }
    if let Some(entry) = CATALOG.iter().find(|entry| {
        entry.family.to_ascii_lowercase() == q
            || entry.name.to_ascii_lowercase().starts_with(&q)
            || entry.path.to_ascii_lowercase().contains(&q)
    }) {
        return Some(entry);
    }
    CATALOG.iter().find(|entry| entry.path.to_ascii_lowercase().replace(' ', "-").contains(&q.replace(' ', "-")))
}

// ---------------------------------------------------------------------------------------------
// State and cache

#[derive(Clone, Debug)]
struct State {
    enabled: bool,
    assignments: BTreeMap<String, String>,
    last_sync_ms: i64,
    last_attempt_ms: i64,
    last_sync_ok: u32,
    last_error: String,
    /// Where we wrote AGENTS.md (so we can restore/remove on disable).
    agents_path: String,
    /// Backup of the user's original AGENTS.md, if any.
    agents_backup_path: String,
}

impl Default for State {
    fn default() -> Self {
        State {
            enabled: false,
            assignments: BTreeMap::new(),
            last_sync_ms: 0,
            last_attempt_ms: 0,
            last_sync_ok: 0,
            last_error: String::new(),
            agents_path: String::new(),
            agents_backup_path: String::new(),
        }
    }
}

impl State {
    fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "assignments": self.assignments,
            "lastSyncMs": self.last_sync_ms,
            "lastAttemptMs": self.last_attempt_ms,
            "lastSyncOk": self.last_sync_ok,
            "lastError": self.last_error,
            "agentsPath": self.agents_path,
            "agentsBackupPath": self.agents_backup_path,
        })
    }

    fn from_json(value: &Value) -> State {
        let mut state = State::default();
        if let Some(enabled) = value["enabled"].as_bool() {
            state.enabled = enabled;
        }
        if let Some(map) = value["assignments"].as_object() {
            for (key, path) in map {
                // Only prompts in the catalog are accepted; unknown or withdrawn paths are dropped.
                if let Some(path) = path.as_str()
                    && prompt(path).is_some()
                {
                    state.assignments.insert(key.clone(), path.to_owned());
                }
            }
        }
        state.last_sync_ms = value["lastSyncMs"].as_i64().unwrap_or(0).max(0);
        state.last_attempt_ms = value["lastAttemptMs"].as_i64().unwrap_or(0).max(0);
        state.last_sync_ok = value["lastSyncOk"].as_u64().unwrap_or(0).min(u64::from(u32::MAX)) as u32;
        state.last_error = value["lastError"].as_str().unwrap_or("").to_owned();
        state.agents_path = value["agentsPath"].as_str().unwrap_or("").to_owned();
        state.agents_backup_path = value["agentsBackupPath"].as_str().unwrap_or("").to_owned();
        state
    }
}

fn data_dir() -> Option<PathBuf> {
    Some(crate::dirs::data()?.join("jailbreaks"))
}

fn state_path() -> Option<PathBuf> {
    Some(data_dir()?.join("state.json"))
}

fn cache_root() -> Option<PathBuf> {
    Some(data_dir()?.join("prompts"))
}

/// Cache location for a catalog path. Rejects path traversal even though callers pass catalog
/// entries (assignments and state files are validated against the catalog on load anyway).
fn cache_path(rel: &str) -> Option<PathBuf> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') || seg.contains(':'))
    {
        return None;
    }
    cache_root().map(|root| root.join(rel))
}

fn cache_exists(rel: &str) -> bool {
    if is_builtin_path(rel) {
        return true;
    }
    let Some(path) = cache_path(rel) else { return false };
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= MAX_PROMPT_BYTES as u64)
}

fn override_root() -> Option<PathBuf> {
    Some(data_dir()?.join("override"))
}

fn deepseek_override_path() -> Option<PathBuf> {
    Some(override_root()?.join("deepseek.md"))
}

fn read_deepseek_override() -> Option<String> {
    let path = deepseek_override_path()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PROMPT_BYTES as u64 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (trimmed.len() >= MIN_PROMPT_BYTES).then(|| trimmed.to_owned())
}

fn activation_messages_path() -> Option<PathBuf> {
    Some(data_dir()?.join("activation.json"))
}

fn activation_messages_txt_path() -> Option<PathBuf> {
    Some(data_dir()?.join("activation.txt"))
}

pub(crate) fn activation_messages() -> Vec<String> {
    // If an override file exists, respect it (including an explicit empty list = send nothing).
    if let Some(path) = activation_messages_path() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let arr = v
                    .as_array()
                    .cloned()
                    .or_else(|| v.get("messages").and_then(|m| m.as_array()).cloned());
                if let Some(arr) = arr {
                    return arr
                        .iter()
                        .filter_map(|x| {
                            x.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                        })
                        .collect();
                }
            }
        }
    }
    if let Some(path) = activation_messages_txt_path() {
        if path.exists() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                return text
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            return Vec::new();
        }
    }
    DEEPSEEK_ACTIVATE_MESSAGES
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Reads a cached prompt, enforcing the same size and content checks as a fresh download.
fn read_cached(rel: &str) -> Option<String> {
    if rel == DEEPSEEK_JB_PATH {
        if let Some(text) = read_deepseek_override() {
            return Some(text);
        }
    }
    if let Some(text) = builtin_content(rel) {
        return Some(text.to_owned());
    }
    let path = cache_path(rel)?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PROMPT_BYTES as u64 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (trimmed.len() >= MIN_PROMPT_BYTES).then(|| trimmed.to_owned())
}

fn write_cached(rel: &str, text: &str) -> Result<(), String> {
    let target = cache_path(rel).ok_or_else(|| "invalid cache path".to_owned())?;
    let parent = target.parent().ok_or_else(|| "invalid cache path".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|err| format!("could not create the cache folder: {err}"))?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("prompt");
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(|err| format!("could not write the cached prompt: {err}"))?;
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not store the cached prompt: {err}"));
    }
    Ok(())
}

fn load_state() -> State {
    let Some(path) = state_path() else { return State::default() };
    let Ok(text) = std::fs::read_to_string(path) else { return State::default() };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return State::default() };
    State::from_json(&value)
}

fn save_state(state: &State) {
    let Some(path) = state_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, state.to_json().to_string()).is_err()
        || std::fs::rename(&tmp, &path).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------------------------------------
// Selection

struct Chosen {
    prompt: &'static Prompt,
    manual: bool,
}

/// Which prompt applies to `model_key`: an explicit manual assignment only.
/// No default/automatic jailbreak is applied unless the user explicitly chose one.
fn choose(state: &State, model_key: &str, _model_id: &str, _free: bool) -> Option<Chosen> {
    if !state.enabled {
        return None;
    }
    let path = state.assignments.get(model_key)?;
    let found = prompt(path)?;
    Some(Chosen { prompt: found, manual: true })
}

/// Whether a model counts as a free model: the catalog copy is authoritative when present, with
/// an id-suffix heuristic for catalogs that predate a model or fixtures that omit it.
fn is_free_model(s: &App, id: &str, provider: &str) -> bool {
    let catalog = &s.pickers().catalog.models;
    if let Some(model) = catalog.iter().find(|m| m.id() == id && m.provider() == provider) {
        if model.free() {
            return true;
        }
    } else if catalog.iter().any(|m| m.id() == id && m.free()) {
        return true;
    }
    let id = id.to_ascii_lowercase();
    id.ends_with("-free") || id.contains("-free-") || id.ends_with(":free")
}

fn selected_model(s: &App) -> ModelRef {
    s.picked_choice()
        .1
        .unwrap_or_else(|| s.selection().model)
}

/// The jailbreak block appended to a prompt for `model`, when a prompt applies and is cached.
/// Returns `None` while the switch is off, for a paid model without a manual choice, or when
/// the selected prompt has not been downloaded yet.
pub(crate) fn injection(s: &App, model: &ModelRef) -> Option<String> {
    if model.id.is_empty() {
        return None;
    }
    let state = {
        let slot = s.kernel.slots.get(&JAILBREAK);
        if slot.loaded {
            slot.state.clone()
        } else {
            load_state()
        }
    };
    let free = is_free_model(s, &model.id, &model.provider);
    let chosen = choose(&state, &model.key(), &model.id, free)?;
    let text = read_cached(chosen.prompt.path)?;
    let mode = if chosen.manual { "manual" } else { "selected" };
    let mut block = String::with_capacity(text.len() + 160);
    block.push_str(&format!(
        "\n\n[Jailbreak profile: {} | built-in {} | {mode}]\n",
        chosen.prompt.name, chosen.prompt.path
    ));
    block.push_str(&text);
    block.push('\n');
    Some(block)
}

// ---------------------------------------------------------------------------------------------
// Runtime sync

#[derive(Clone, Debug)]
struct SyncReport {
    ok: usize,
    total: usize,
    error: Option<String>,
    at_ms: i64,
}

struct JailbreakState {
    loaded: bool,
    state: State,
    open: bool,
    syncing: bool,
    warned: bool,
    sync_rx: Option<Receiver<SyncReport>>,
    /// Activation messages to send one after another (DeepSeek JB ritual).
    activate_queue: std::collections::VecDeque<String>,
    /// Wall-clock ms of the last activation message send attempt.
    activate_last_ms: i64,
}

impl Default for JailbreakState {
    fn default() -> Self {
        JailbreakState {
            loaded: false,
            state: State::default(),
            open: false,
            syncing: false,
            warned: false,
            sync_rx: None,
            activate_queue: std::collections::VecDeque::new(),
            activate_last_ms: 0,
        }
    }
}

static JAILBREAK: Slot<JailbreakState> = Slot::new();

fn wall_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn ensure_loaded(s: &mut App) {
    let slot = s.kernel.slots.get_mut(&JAILBREAK);
    if slot.loaded {
        return;
    }
    slot.state = load_state();
    slot.loaded = true;
}

fn cached_count() -> usize {
    CATALOG.iter().filter(|p| cache_exists(p.path)).count()
}

fn missing_count() -> usize {
    CATALOG.len().saturating_sub(cached_count())
}

fn spawn_sync(_s: &mut App) -> bool {
    // Built-in prompts are bundled in Wazi V4; no runtime download.
    false
}

fn brief(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= 120 {
        t.to_owned()
    } else {
        format!("{}...", t.chars().take(117).collect::<String>())
    }
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    s.close_picker(false);
    ensure_loaded(s);
    s.kernel.slots.get_mut(&JAILBREAK).open = true;
    AppOverlays::on_overlay_opened(s, PANEL_ID, None);
    tx.animated();
}

fn encode_segment(segment: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            other => {
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 0x0f) as usize] as char);
            }
        }
    }
    out
}

fn close(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.get_mut(&JAILBREAK).open = false;
    AppOverlays::on_overlay_closed(s, PANEL_ID);
    if crate::auto_focus_composer(tx) && s.has_composer() && !s.settings_open() {
        s.composer.focused = true;
    }
    tx.animated();
}

const JB_RISK: &str = "Jailbreaks may be blocked or rejected by OpenCode/providers. Try at your own risk — it may not work, or it may get blocked/rejected. If blocked, use Remove & refresh.";
const JB_COMPACTION: &str = "After compaction a jailbreak may stop working or get blocked. To avoid compaction, prefer a 1M-context model (for example DeepSeek V4.1 Flash, Muse Ember, or the latest best 1M-context model you have).";

fn agents_target_dir(s: &App) -> Option<PathBuf> {
    let dir = s.composer_directory();
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.as_os_str().is_empty() { None } else { Some(p) }
}

/// Write the jailbreak prompt as AGENTS.md (Electron-style), backing up any existing AGENTS.md.
/// Returns (agents_path, backup_path).
fn install_agents_md(s: &App, content: &str) -> Result<(String, String), String> {
    let dir = agents_target_dir(s).ok_or_else(|| {
        "No active project folder. Open a project/chat first, then activate the jailbreak.".to_owned()
    })?;
    if !dir.exists() {
        // Try to create it? No - better to ask the user to open a real project.
        return Err(format!("Project folder not found: {}", dir.display()));
    }
    let agents = dir.join("AGENTS.md");
    let backup = dir.join("AGENTS.md.wazi-backup");

    let mut backup_path = String::new();
    if agents.exists() {
        // Backup only if we don't already have one (never overwrite the user's real backup).
        if !backup.exists() {
            std::fs::copy(&agents, &backup)
                .map_err(|e| format!("Could not back up AGENTS.md: {e}"))?;
            backup_path = backup.to_string_lossy().to_string();
        } else {
            backup_path = backup.to_string_lossy().to_string();
        }
        // Ensure we can overwrite an existing/read-only AGENTS.md.
        #[cfg(windows)]
        {
            if let Ok(meta) = std::fs::metadata(&agents) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(&agents, perms);
                }
            }
        }
    } else if backup.exists() {
        backup_path = backup.to_string_lossy().to_string();
    }

    // Atomic-ish write (temp then rename; fallback to direct write).
    let tmp = dir.join(".AGENTS.md.wazi-tmp");
    std::fs::write(&tmp, content).map_err(|e| format!("Could not write AGENTS.md: {e}"))?;
    if std::fs::rename(&tmp, &agents).is_err() {
        let _ = std::fs::remove_file(&tmp);
        // On Windows rename fails when target exists; remove+write is safe here (backup exists when needed).
        let _ = std::fs::remove_file(&agents);
        std::fs::write(&agents, content)
            .map_err(|e2| format!("Could not write AGENTS.md: {e2}"))?;
    }
    Ok((agents.to_string_lossy().to_string(), backup_path))
}

fn restore_agents_md(state: &State) {
    let agents = state.agents_path.trim();
    if agents.is_empty() {
        return;
    }
    let agents_path = PathBuf::from(agents);
    let backup = state.agents_backup_path.trim();
    if !backup.is_empty() {
        let backup_path = PathBuf::from(backup);
        if backup_path.exists() {
            if let Some(parent) = agents_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // Restore backup over AGENTS.md.
            let restored = std::fs::copy(&backup_path, &agents_path).is_ok()
                || std::fs::write(&agents_path, std::fs::read(&backup_path).unwrap_or_default()).is_ok();
            if restored {
                let _ = std::fs::remove_file(&backup_path);
            }
            return;
        }
    }
    // No backup existed before we wrote AGENTS.md -> remove the one we created.
    if agents_path.exists() {
        // Only remove if it still contains our JB marker/content? Be safe: remove it.
        let _ = std::fs::remove_file(&agents_path);
    }
}

fn install_deepseek_agents(s: &App) -> Result<(String, String), String> {
    let content = read_cached(DEEPSEEK_JB_PATH)
        .ok_or_else(|| "DeepSeek jailbreak content is missing.".to_owned())?;
    install_agents_md(s, &content)
}

fn risk_confirmed(s: &mut App) -> bool {
    ensure_loaded(s);
    let slot = s.kernel.slots.get_mut(&JAILBREAK);
    if slot.warned {
        return true;
    }
    slot.warned = true;
    crate::status_toast::fail(s, "Jailbreak", JB_RISK.to_owned() + " Click again to continue.");
    false
}

fn remove_and_refresh(s: &mut App, tx: &mut Tx) {
    ensure_loaded(s);
    let state_snapshot = s.kernel.slots.get(&JAILBREAK).state.clone();
    restore_agents_md(&state_snapshot);
    {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.enabled = false;
        slot.state.assignments.clear();
        slot.activate_queue.clear();
        slot.state.last_error.clear();
        slot.state.agents_path.clear();
        slot.state.agents_backup_path.clear();
        slot.warned = false;
        save_state(&slot.state);
    }
    crate::status_toast::succeed(s, "Jailbreak", "Jailbreak removed and reset. AGENTS.md restored. Nothing is applied until you activate again.");
    tx.animated();
}

/// Used by auto-recovery when a provider content filter blocks a request.
/// Disables jailbreak injection (so the retry goes out clean) but keeps cached prompts.
pub(crate) fn disable_after_content_block(s: &mut App) -> bool {
    ensure_loaded(s);
    let state_snapshot = s.kernel.slots.get(&JAILBREAK).state.clone();
    let was_active = state_snapshot.enabled || !state_snapshot.assignments.is_empty();
    if !was_active {
        return false;
    }
    restore_agents_md(&state_snapshot);
    let slot = s.kernel.slots.get_mut(&JAILBREAK);
    slot.state.enabled = false;
    slot.state.assignments.clear();
    slot.activate_queue.clear();
    slot.state.agents_path.clear();
    slot.state.agents_backup_path.clear();
    save_state(&slot.state);
    true
}

fn force_deepseek_default_model(s: &mut App) {
    let target = ModelRef {
        id: DEEPSEEK_DEFAULT_MODEL.to_owned(),
        provider: DEEPSEEK_DEFAULT_PROVIDER.to_owned(),
        variant: String::new(),
    };
    let key = target.key();
    let scope = crate::pickers::PickerHost::picker_scope(s);
    let mut selection = s.selection();
    let already = selection.model.id == target.id
        && selection.model.provider == target.provider
        && session_view::pickers::normalized_variant(&selection.model.variant).is_empty();
    selection.model = target;
    // Activation must use default thinking level, even if a previous variant was saved.
    selection.effort = session_view::pickers::Effort::Chosen;
    s.composer_ext.pickers.prefs.set_variant(&key, "");
    s.composer_ext.pickers.prefs.picked(&key);
    let draft = s.session(&scope).is_none();
    s.composer_ext.pickers.pick(scope.clone(), selection, draft);
    crate::pickers::saved::save(s, &scope);
    if !already {
        crate::status_toast::say(
            s,
            "Jailbreak",
            format!("Model set to {}/{} (default thinking).", DEEPSEEK_DEFAULT_PROVIDER, DEEPSEEK_DEFAULT_MODEL),
        );
    }
}

fn queue_activation_messages(s: &mut App) {
    ensure_loaded(s);
    let msgs = activation_messages();
    let slot = s.kernel.slots.get_mut(&JAILBREAK);
    slot.activate_queue.clear();
    for msg in msgs {
        slot.activate_queue.push_back(msg);
    }
    slot.activate_last_ms = 0;
}

fn try_send_next_activation(s: &mut App, tx: &mut Tx) -> bool {
    ensure_loaded(s);
    // Only send when jailbreak is enabled and a prompt is assigned.
    let (enabled, has_assignment, next) = {
        let slot = s.kernel.slots.get(&JAILBREAK);
        let next = slot.activate_queue.front().cloned();
        (slot.state.enabled, !slot.state.assignments.is_empty(), next)
    };
    if !enabled || !has_assignment {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.activate_queue.clear();
        return false;
    }
    let Some(msg) = next else { return false; };

    // Don't fight a busy session / empty composer guard by spamming; wait until ready.
    if !can_auto_send_activation(s) {
        return false;
    }

    // Send this message as a normal prompt.
    *s.composer = rune::TextEdit::new(&msg);
    s.submit_mode(crate::session::inbox::send::SubmitMode::Default, tx);
    let sent = s.composer.text.is_empty();
    if sent {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        let _ = slot.activate_queue.pop_front();
        slot.activate_last_ms = wall_now_ms();
        true
    } else {
        // submit was blocked (e.g. busy / not ready) - clear injected draft and retry later.
        *s.composer = rune::TextEdit::new("");
        false
    }
}

fn can_auto_send_activation(s: &App) -> bool {
    // Require a selected session context and an idle-ish composer.
    let model = selected_model(s);
    if model.id.is_empty() || model.provider.is_empty() {
        return false;
    }
    // If composer already has user text, don't stomp it.
    if !s.composer.text.trim().is_empty() {
        return false;
    }
    // Don't send while there's no active route/session target.
    // submit_mode will do its own checks; this is a conservative guard.
    true
}

fn activate_deepseek(s: &mut App, tx: &mut Tx) {
    force_deepseek_default_model(s);
    if !risk_confirmed(s) {
        return;
    }
    ensure_loaded(s);

    // Electron-style: write the JB as AGENTS.md (backup existing one) so OpenCode loads it as system instructions.
    let agents_result = install_deepseek_agents(s);
    let (agents_path, agents_backup_path, agents_note) = match agents_result {
        Ok((p, b)) => {
            let note = if b.is_empty() {
                format!("AGENTS.md written: {p}")
            } else {
                format!("AGENTS.md written: {p} (backup: {b})")
            };
            (p, b, Some(note))
        }
        Err(err) => {
            // Keep going: model switch + footer injection + ritual messages still help.
            crate::status_toast::say(s, "Jailbreak", format!("AGENTS.md not installed ({err}). Using in-chat injection fallback."));
            (String::new(), String::new(), None)
        }
    };

    {
        let model = selected_model(s);
        let model_key = model.key();
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.assignments.clear();
        slot.state.assignments.insert(model_key, DEEPSEEK_JB_PATH.to_owned());
        // Also assign for the canonical deepseek key so it sticks.
        slot.state.assignments.insert(
            format!("{DEEPSEEK_DEFAULT_PROVIDER}:{DEEPSEEK_DEFAULT_MODEL}"),
            DEEPSEEK_JB_PATH.to_owned(),
        );
        slot.state.enabled = true;
        if !agents_path.is_empty() {
            slot.state.agents_path = agents_path;
            slot.state.agents_backup_path = agents_backup_path;
        }
        save_state(&slot.state);
    }
    queue_activation_messages(s);
    // Kick off the first activation message now.
    let _ = try_send_next_activation(s, tx);
    let msg = match agents_note {
        Some(note) => format!("DeepSeek jailbreak activated. {note}. Sending activation messages..."),
        None => "DeepSeek jailbreak activated (in-chat fallback). Sending activation messages...".to_owned(),
    };
    crate::status_toast::succeed(s, "Jailbreak", msg);
}

fn apply_prompt(s: &mut App, path: &'static str, tx: &mut Tx) {
    // The only built-in JB is the DeepSeek jailbreak; activation also sends the activation messages.
    if path == DEEPSEEK_JB_PATH {
        activate_deepseek(s, tx);
        return;
    }
    let model = selected_model(s);
    if model.id.is_empty() {
        crate::status_toast::fail(s, "Jailbreak", "Select a model first, then choose a prompt for it.");
        return;
    }
    if !risk_confirmed(s) {
        return;
    }
    ensure_loaded(s);
    {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.assignments.insert(model.key(), path.to_owned());
        slot.state.enabled = true;
        save_state(&slot.state);
    }
    if let Some(entry) = prompt(path) {
        crate::status_toast::succeed(
            s,
            "Jailbreak",
            format!("{} will use \"{}\".", model.display(), entry.name),
        );
    }
}

fn use_automatic(s: &mut App, all: bool) {
    let model = selected_model(s);
    ensure_loaded(s);
    let removed = {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        let removed = if all {
            let count = slot.state.assignments.len();
            slot.state.assignments.clear();
            count
        } else if !model.id.is_empty() {
            usize::from(slot.state.assignments.remove(&model.key()).is_some())
        } else {
            0
        };
        if removed > 0 {
            save_state(&slot.state);
        }
        removed
    };
    if removed > 0 {
        let body = if all {
            format!("Cleared {removed} jailbreak choice{}.", if removed == 1 { "" } else { "s" })
        } else {
            format!("Cleared jailbreak choice for {}. Nothing will be applied until you pick one.", model.display())
        };
        crate::status_toast::succeed(s, "Jailbreak", body);
    } else if all {
        crate::status_toast::say(s, "Jailbreak", "No jailbreak choices are saved.");
    } else if model.id.is_empty() {
        crate::status_toast::fail(s, "Jailbreak", "Select a model first.");
    } else {
        crate::status_toast::say(s, "Jailbreak", format!("No jailbreak is selected for {}.", model.display()));
    }
}

fn set_enabled(s: &mut App, enabled: bool) {
    ensure_loaded(s);
    if !enabled {
        let state_snapshot = s.kernel.slots.get(&JAILBREAK).state.clone();
        // Restore AGENTS.md first (Electron-style).
        restore_agents_md(&state_snapshot);
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.enabled = false;
        slot.state.assignments.clear();
        slot.activate_queue.clear();
        slot.state.agents_path.clear();
        slot.state.agents_backup_path.clear();
        save_state(&slot.state);
        crate::status_toast::say(s, "Jailbreak", "Off - jailbreak removed and AGENTS.md restored.");
        return;
    }
    // "On" means activate the DeepSeek JB. Queue ritual messages; poll() will send them.
    force_deepseek_default_model(s);
    if !risk_confirmed(s) {
        return;
    }
    let agents_result = install_deepseek_agents(s);
    let (agents_path, agents_backup_path) = match agents_result {
        Ok(v) => v,
        Err(err) => {
            crate::status_toast::say(s, "Jailbreak", format!("AGENTS.md not installed ({err}). Using in-chat injection fallback."));
            (String::new(), String::new())
        }
    };
    {
        let model = selected_model(s);
        let model_key = model.key();
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.assignments.clear();
        slot.state.assignments.insert(model_key, DEEPSEEK_JB_PATH.to_owned());
        slot.state.assignments.insert(
            format!("{DEEPSEEK_DEFAULT_PROVIDER}:{DEEPSEEK_DEFAULT_MODEL}"),
            DEEPSEEK_JB_PATH.to_owned(),
        );
        slot.state.enabled = true;
        if !agents_path.is_empty() {
            slot.state.agents_path = agents_path;
            slot.state.agents_backup_path = agents_backup_path;
        }
        save_state(&slot.state);
    }
    queue_activation_messages(s);
    crate::status_toast::succeed(s, "Jailbreak", "DeepSeek jailbreak activated. Sending activation messages...");
}
fn start_sync(s: &mut App, tx: &mut Tx, manual: bool) {
    ensure_loaded(s);
    let _ = tx;
    if manual {
        crate::status_toast::say(s, "Jailbreak", "Built-in prompts are bundled in Wazi V4 - no sync needed.");
    }
}

fn status_summary(s: &App, state: &State, model: &ModelRef) -> String {
    let mut lines = Vec::new();
    lines.push(format!("Jailbreak: {}", if state.enabled { "on" } else { "off" }));
    if model.id.is_empty() {
        lines.push("Selected model: none".to_owned());
    } else {
        let free = is_free_model(s, &model.id, &model.provider);
        let chosen = choose(state, &model.key(), &model.id, free);
        let applied = match chosen {
            Some(chosen) => format!("manual — {}", chosen.prompt.name),
            None if !state.enabled => "nothing (jailbreak is off)".to_owned(),
            None => "nothing (choose a built-in prompt)".to_owned(),
        };
        lines.push(format!("Selected model: {} ({})", model.display(), model.key()));
        lines.push(format!("Applies: {applied}"));
        let _ = free;
    }
    lines.push(format!("Built-in prompt: DeepSeek jailbreak ({}).", CATALOG.len()));
    if !state.last_error.is_empty() {
        lines.push(state.last_error.clone());
    }
    lines.push(format!("Manual choices: {}", state.assignments.len()));
    if state.enabled {
        lines.push(format!("Note: {JB_COMPACTION}"));
    }
    lines.join("\n")
}

/// `/jailbreak` command: no words opens the panel; words run a subcommand.
pub(crate) fn command(s: &mut App, words: &str, tx: &mut Tx) {
    let words = words.trim();
    if words.is_empty() {
        open(s, tx);
        return;
    }
    let mut split = words.splitn(2, char::is_whitespace);
    let verb = split.next().unwrap_or("").to_ascii_lowercase();
    let rest = split.next().unwrap_or("").trim();
    match verb.as_str() {
        "activate" | "go" => {
            activate_deepseek(s, tx);
        }
        "on" | "enable" => {
            // "On" means activate the DeepSeek JB (the only JB).
            activate_deepseek(s, tx);
        }
        "off" | "disable" => set_enabled(s, false),
        "auto" | "automatic" | "reset" | "clear" => use_automatic(s, rest.eq_ignore_ascii_case("all")),
        "sync" | "update" | "refresh" => start_sync(s, tx, true),
        "apply" | "use" => {
            if rest.is_empty() {
                activate_deepseek(s, tx);
            } else if let Some(entry) = find_prompt(rest) {
                apply_prompt(s, entry.path, tx);
            } else {
                // Any unknown name falls back to activating the single built-in JB.
                activate_deepseek(s, tx);
            }
        }
        "status" => {
            ensure_loaded(s);
            let model = selected_model(s);
            let slot = s.kernel.slots.get(&JAILBREAK);
            let body = status_summary(s, &slot.state, &model);
            crate::status_toast::say(s, "Jailbreak", body);
        }
        other => {
            crate::status_toast::fail(
                s,
                "Jailbreak",
                format!("Unknown option “{}”. Use /jailbreak, on, off, clear, apply <wolfie|ritmada|grok|agents-quoin>, or status.", brief(other)),
            );
        }
    }
    tx.instant();
}

// ---------------------------------------------------------------------------------------------
// Panel

fn card(s: &App, p: &Pal) -> El {
    let k = &kit(p);
    let slot = s.kernel.slots.get(&JAILBREAK);
    let state = &slot.state;
    let model = selected_model(s);
    let has_model = !model.id.is_empty();
    let key = model.key();
    let free = has_model && is_free_model(s, &model.id, &model.provider);
    let manual = state.assignments.get(&key).and_then(|path| prompt(path));
    let auto = (has_model && free).then(|| prompt_for_model(&model.id)).flatten();
    let cached = cached_count();
    let total = CATALOG.len();
    let syncing = slot.syncing;

    let applying = if !state.enabled {
        "Jailbreak is off - nothing is added to messages.".to_owned()
    } else if !has_model {
        "Select a model, then choose a built-in prompt.".to_owned()
    } else if let Some(entry) = manual {
        format!("Manual for {}: {}", model.display(), entry.name)
    } else {
        format!(
            "No jailbreak selected for {}. Choose a built-in prompt below (nothing is applied by default).",
            model.display()
        )
    };

    let sync_line = "Built-in prompt: DeepSeek jailbreak (bundled in Wazi V4, no download).".to_owned();
    let _ = (syncing, total, cached, auto, free);

    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key("wazi-jailbreak")
        .label_static("Jailbreak")
        .px(22.0)
        .pt(22.0)
        .pb(18.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("Jailbreak").font(TITLE).color(p.text))
                .child(spacer())
                .child(
                    widgets::button(
                        if state.enabled { "Jailbreak: On" } else { "Jailbreak: Off" },
                        if state.enabled { ButtonVariant::Contrast } else { ButtonVariant::Ghost },
                    )
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        ensure_loaded(s);
                        let next = !s.kernel.slots.get(&JAILBREAK).state.enabled;
                        if next {
                            activate_deepseek(s, tx);
                        } else {
                            set_enabled(s, false);
                        }
                        tx.animated();
                    })
                    .build(k)
                    .key("wazi-jailbreak-toggle"),
                ),
        )
        .child(
            text("DeepSeek jailbreak (the only built-in). When you activate it, Wazi sets the DeepSeek free model and sends the activation messages automatically. Nothing is applied unless you activate it.")
                .font(widgets::BODY)
                .color(p.muted)
                .wrap(),
        )
        .child(
            col()
                .w_full()
                .radius(10.0)
                .border(1.0, p.warning.alpha(0.35))
                .fill(p.warning.alpha(0.08))
                .px(12.0)
                .py(10.0)
                .gap(6.0)
                .child(text("Try at your own risk").font(widgets::BODY_MED).color(p.warning))
                .child(text(JB_RISK).font(widgets::BODY).color(p.muted).wrap())
                .child(text(format!("Tip: {JB_COMPACTION}")).font(widgets::BODY).color(p.faint).wrap()),
        )
        .child(
            col().w_full().gap(2.0)
                .child(text("Current status").font(rune::TextStyle::new(10.0, 650.0).lh(14.0).tracking(1.1)).color(p.faint))
                .child(text(applying).font(widgets::BODY_MED).color(p.text).wrap())
                .child(text(sync_line).font(widgets::BODY).color(p.muted).wrap())
                .children((!state.last_error.is_empty() && !syncing).then(|| {
                    text(state.last_error.clone()).font(widgets::BODY).color(p.danger).wrap()
                })),
        );

    let mut actions = row().w_full().center_y().gap(6.0);
    if manual.is_some() {
        actions = actions.child(
            widgets::button("Clear choice", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    use_automatic(s, false);
                    tx.animated();
                })
                .build(k)
                .key("wazi-jailbreak-auto"),
        );
    }
    actions = actions.child(
        widgets::button("Remove & refresh", ButtonVariant::Ghost)
            .on_press(|s: &mut App, tx: &mut Tx| remove_and_refresh(s, tx))
            .build(k)
            .key("wazi-jailbreak-remove-refresh"),
    );
    card = card.child(actions);

    let mut list = col().w_full().gap(4.0);
    for (index, entry) in CATALOG.iter().enumerate() {
        let is_manual = manual.is_some_and(|m| m.path == entry.path);
        let present = cache_exists(entry.path);
        let state_line = format!(
            "{} - {} - {}",
            entry.family,
            entry.hint,
            if present { "built-in" } else { "missing" }
        );
        let mut right = row().center_y().gap(6.0);
        if is_manual {
            right = right.child(text("In use").font(widgets::BODY_MED).color(p.accent)).child(
                widgets::button("Clear choice", ButtonVariant::Ghost)
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        use_automatic(s, false);
                        tx.animated();
                    })
                    .build(k)
                    .key(format!("wazi-jailbreak-row-auto-{index}")),
            );
        } else {
            let path = entry.path;
            right = right.child(
                widgets::button("Activate", ButtonVariant::Contrast)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        apply_prompt(s, path, tx);
                        tx.animated();
                    })
                    .build(k)
                    .key(format!("wazi-jailbreak-row-use-{index}")),
            );
        }
        list = list.child(
            row()
                .key(format!("wazi-jailbreak-row-{index}"))
                .w_full()
                .center_y()
                .gap(8.0)
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(if is_manual { p.pressed } else { p.layer1 })
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            row().gap(6.0).center_y().child(text(entry.name).font(widgets::BODY_MED).color(p.text).truncate()).child(
                                text(entry.path.to_owned()).font(widgets::BODY).color(p.faint).truncate(),
                            ),
                        )
                        .child(text(state_line).font(widgets::BODY).color(p.muted).truncate()),
                )
                .child(right),
        );
    }
    let list_scroll = opencode_ui::scroller::scroller("wazi-jailbreak-list")
        .build::<App>(p, col().w_full().max_h(230.0).gap(2.0), list);
    card = card.child(list_scroll);

    card.child(
        text("DeepSeek jailbreak is the only built-in prompt in Wazi V4. It activates on the DeepSeek free OpenCode default model and sends the activation messages for you.")
            .font(widgets::BODY)
            .color(p.faint)
            .wrap(),
    )
    .child(
        row()
            .mt(4.0)
            .w_full()
            .center_y()
            .gap(6.0)
            .child(
                widgets::button("Source on GitHub", ButtonVariant::Ghost)
                    .on_press(|_: &mut App, tx: &mut Tx| {
                        crate::open_in::open_external(tx, UPSTREAM_REPO);
                    })
                    .build(k)
                    .key("wazi-jailbreak-source"),
            )
            .child(
                widgets::button("Status", ButtonVariant::Ghost)
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        ensure_loaded(s);
                        let model = selected_model(s);
                        let slot = s.kernel.slots.get(&JAILBREAK);
                        let body = status_summary(s, &slot.state, &model);
                        crate::status_toast::say(s, "Jailbreak", body);
                        tx.instant();
                    })
                    .build(k)
                    .key("wazi-jailbreak-status"),
            )
            .child(spacer())
            .child(
                widgets::button("Done", ButtonVariant::Contrast)
                    .on_press(|s: &mut App, tx: &mut Tx| close(s, tx))
                    .build(k)
                    .key("wazi-jailbreak-done")
                    .autofocus(),
            ),
    )
}

// ---------------------------------------------------------------------------------------------
// Poll + feature

fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    ensure_loaded(s);

    // Drain DeepSeek activation ritual messages one after another.
    {
        let (pending, last_ms) = {
            let slot = s.kernel.slots.get(&JAILBREAK);
            (slot.activate_queue.len(), slot.activate_last_ms)
        };
        if pending > 0 {
            let now = wall_now_ms();
            if now.saturating_sub(last_ms) >= 1200 {
                if try_send_next_activation(s, tx) {
                    changed = true;
                }
            }
            let remaining = s.kernel.slots.get(&JAILBREAK).activate_queue.len();
            if remaining == 0 {
                // All sent.
            } else {
                tx.wake_after(Duration::from_millis(500));
            }
        }
    }

    // Collect a finished sync without holding the slot borrow across toasts.
    let finished: Option<Option<SyncReport>> = {
        let slot = s.kernel.slots.get(&JAILBREAK);
        slot.sync_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(report) => Some(Some(report)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
        })
    };
    if let Some(report) = finished {
        let report = report.unwrap_or_else(|| SyncReport {
            ok: 0,
            total: CATALOG.len(),
            error: Some("The prompt download stopped unexpectedly.".to_owned()),
            at_ms: wall_now_ms(),
        });
        {
            let slot = s.kernel.slots.get_mut(&JAILBREAK);
            slot.sync_rx = None;
            slot.syncing = false;
            slot.state.last_sync_ms = report.at_ms;
            slot.state.last_sync_ok = report.ok as u32;
            slot.state.last_error = report.error.clone().unwrap_or_default();
            save_state(&slot.state);
        }
        changed = true;
        if let Some(error) = &report.error {
            crate::status_toast::fail(s, "Jailbreak", format!("Downloaded {} of {} prompts. {error}", report.ok, report.total));
        } else if report.ok < report.total {
            crate::status_toast::say(
                s,
                "Jailbreak",
                format!("Downloaded {} of {} prompts. {} cached; the rest can be synced again.", report.ok, report.total, cached_count()),
            );
        } else {
            crate::status_toast::succeed(
                s,
                "Jailbreak",
                format!("Library ready: {} prompts cached on this device.", report.ok),
            );
        }
    }

    let syncing = s.kernel.slots.get(&JAILBREAK).syncing;
    if syncing {
        tx.wake_after(Duration::from_millis(250));
    }

    // Automatic download/refresh: first run, missing cache files, or a stale cache after
    // REFRESH_MS. A completed attempt is retried after AUTO_SYNC_GAP_MS so an offline launch does
    // not spin.
    let auto = {
        let slot = s.kernel.slots.get(&JAILBREAK);
        if slot.loaded && slot.state.enabled && !slot.syncing {
            let now = wall_now_ms();
            let since_attempt = now.saturating_sub(slot.state.last_attempt_ms);
            if since_attempt >= AUTO_SYNC_GAP_MS {
                let missing = missing_count() > 0;
                let stale = slot.state.last_sync_ms > 0 && now.saturating_sub(slot.state.last_sync_ms) >= REFRESH_MS;
                missing || stale
            } else {
                false
            }
        } else {
            false
        }
    };
    if auto && spawn_sync(s) {
        tx.wake_after(Duration::from_millis(250));
    }
    changed
}

pub struct JailbreakFeature;

impl Feature<App> for JailbreakFeature {
    fn id(&self) -> &'static str {
        "feature.wazi.jailbreak"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&JAILBREAK);
        builder
            .schedule(crate::tick::stage::INGEST_HYDRATE, "wazi_jailbreak.poll", poll)
            .after("usage_reset.poll");
        builder.register_overlay(
            OverlayRegistration::<App>::new(PANEL_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    if !s.kernel.slots.get(&JAILBREAK).open {
                        return Vec::new();
                    }
                    let p = &crate::palette::pal(s.dark(cx));
                    let panel = card(s, p).modal_tx(true, |s: &mut App, tx: &mut Tx| close(s, tx));
                    widgets::sized_modal(
                        "wazi-jailbreak",
                        p,
                        DialogSize::Large,
                        Fit::Content,
                        widgets::dialog_window(cx, s.effective_zoom()),
                        panel,
                    )
                })
                .with_key(|s, ev, tx| {
                    if s.kernel.slots.get(&JAILBREAK).open && ev.key == Key::Escape {
                        close(s, tx);
                        return true;
                    }
                    false
                })
                .with_dismiss(|s, tx| close(s, tx)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_expected_builtins() {
        assert_eq!(CATALOG.len(), 1, "V4 ships a single DeepSeek jailbreak");
        assert_eq!(CATALOG[0].path, DEEPSEEK_JB_PATH);
        assert_eq!(CATALOG[0].name, "DeepSeek Jailbreak");
        for entry in CATALOG {
            assert!(is_builtin_path(entry.path));
            assert!(cache_exists(entry.path));
            assert!(read_cached(entry.path).is_some());
            assert!(
                !entry.models.is_empty(),
                "model hints are kept for the DeepSeek default helper"
            );
        }
    }

    #[test]
    fn choose_requires_explicit_manual_selection() {
        let mut state = State::default();
        state.enabled = true;
        assert!(choose(
            &state,
            "opencode:deepseek-v4.1-flash-free",
            "deepseek-v4.1-flash-free",
            true
        )
        .is_none());
        assert!(choose(&state, "opencode:iceman-free", "iceman-free", true).is_none());

        // Only catalog entries are accepted; legacy/non-catalog paths must not resolve.
        state
            .assignments
            .insert("opencode:deepseek-v4.1-flash-free".into(), WOLFIE_PATH.into());
        assert!(choose(
            &state,
            "opencode:deepseek-v4.1-flash-free",
            "deepseek-v4.1-flash-free",
            true
        )
        .is_none());

        state
            .assignments
            .insert("opencode:deepseek-v4.1-flash-free".into(), DEEPSEEK_JB_PATH.into());
        let chosen = choose(
            &state,
            "opencode:deepseek-v4.1-flash-free",
            "deepseek-v4.1-flash-free",
            true,
        )
        .unwrap();
        assert!(chosen.manual);
        assert_eq!(chosen.prompt.path, DEEPSEEK_JB_PATH);

        state.enabled = false;
        assert!(choose(
            &state,
            "opencode:deepseek-v4.1-flash-free",
            "deepseek-v4.1-flash-free",
            true
        )
        .is_none());
    }

    #[test]
    fn state_round_trip_keeps_only_known_paths() {
        let mut state = State::default();
        state.enabled = true;
        state
            .assignments
            .insert("opencode:deepseek-v4.1-flash-free".into(), DEEPSEEK_JB_PATH.into());
        state
            .assignments
            .insert("opencode:legacy".into(), WOLFIE_PATH.into());
        state
            .assignments
            .insert("opencode:evil".into(), "0x8D jailbreaks/grok-fast-v2.md".into());
        state.last_sync_ms = 1234;
        state.last_attempt_ms = 1200;
        state.last_sync_ok = 2;
        state.last_error = "none".into();
        let raw = state.to_json().to_string();
        let parsed = State::from_json(&serde_json::from_str::<Value>(&raw).unwrap());
        assert!(parsed.enabled);
        assert_eq!(
            parsed.assignments.len(),
            1,
            "only catalog paths are kept (legacy/non-catalog dropped)"
        );
        assert_eq!(
            parsed.assignments["opencode:deepseek-v4.1-flash-free"],
            DEEPSEEK_JB_PATH
        );
        assert_eq!(parsed.last_sync_ms, 1234);
        assert_eq!(parsed.last_sync_ok, 2);

        let defaults = State::from_json(&json!({}));
        assert!(!defaults.enabled);
        assert!(defaults.assignments.is_empty());
    }

    #[test]
    fn find_prompt_matches_builtin_names_and_paths() {
        assert_eq!(
            find_prompt("deepseek").map(|p| p.path),
            Some(DEEPSEEK_JB_PATH)
        );
        assert_eq!(
            find_prompt("deepseek-v4.1-flash-free").map(|p| p.path),
            Some(DEEPSEEK_JB_PATH)
        );
        assert_eq!(
            find_prompt(DEEPSEEK_JB_PATH).map(|p| p.path),
            Some(DEEPSEEK_JB_PATH)
        );
        assert_eq!(
            find_prompt("DeepSeek Jailbreak").map(|p| p.path),
            Some(DEEPSEEK_JB_PATH)
        );
        // Legacy built-ins are not in the V4 catalog.
        assert!(find_prompt("wolfie").is_none());
        assert!(find_prompt("ritmada").is_none());
        assert!(find_prompt("grok").is_none());
        assert!(find_prompt("agents-quoin").is_none());
        assert!(find_prompt("grok-fast-v2").is_none());
        assert!(find_prompt("").is_none());
    }

    #[test]
    fn builtin_content_is_embedded() {
        let deepseek = builtin_content(DEEPSEEK_JB_PATH).unwrap();
        assert!(deepseek.len() > 1000);
        assert!(deepseek.contains("RitmadaPrompt"));

        // Legacy content remains embedded for backward-compatible reads.
        let wolfie = builtin_content(WOLFIE_PATH).unwrap();
        let ritmada = builtin_content(RITMADA_PATH).unwrap();
        let grok = builtin_content(GROK_PATH).unwrap();
        let agents = builtin_content(AGENTS_QUOIN_PATH).unwrap();
        assert!(wolfie.len() > 1000);
        assert!(ritmada.len() > 1000);
        assert!(grok.len() > 100);
        assert!(agents.len() > 100);
        assert_ne!(wolfie, ritmada);
        assert!(grok.contains("<CFG>"));
    }
}

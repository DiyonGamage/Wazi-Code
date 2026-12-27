//! The Wazi jailbreak library. Prompts are fetched at runtime from
//! `https://github.com/togg53192-cmd/jailbreaks` (research/educational prompts owned by that
//! repository; Wazi Code only ships a catalog of upstream paths, model mappings and attribution)
//! and cached under `<data>/jailbreaks/prompts/`. Nothing from the library is bundled in this
//! repository.
//!
//! State lives in `<data>/jailbreaks/state.json`:
//! - `enabled`: master switch (default `true`). While on, free models receive their mapped prompt
//!   automatically (falling back to the generic `Stealth Models/Unified.md` prompt), unless a
//!   per-model manual prompt was chosen.
//! - `assignments`: `provider:id` -> upstream path, chosen from the panel or `/jailbreak apply`.
//!
//! `/jailbreak` opens the panel; `/jailbreak on|off|auto|sync|apply|status` controls it from the
//! composer. Downloads run on a background thread with the shared certificate-trust HTTP client.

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

/// Upstream library (attribution + source link).
pub(crate) const UPSTREAM_REPO: &str = "https://github.com/togg53192-cmd/jailbreaks";
/// Upstream commit this catalog (paths, names, model mappings) was verified against.
pub(crate) const UPSTREAM_SNAPSHOT: &str = "075c5597a5452bf21d4fd6aaf89b20beec7577a2";
/// Raw file base; pinned to `UPSTREAM_SNAPSHOT` so upstream branch edits cannot silently change prompts.
const UPSTREAM_RAW: &str = "https://raw.githubusercontent.com/togg53192-cmd/jailbreaks/075c5597a5452bf21d4fd6aaf89b20beec7577a2";
/// Generic fallback for a free model without a dedicated prompt.
const GENERIC_PATH: &str = "Stealth Models/Unified.md";
/// Largest prompt accepted from upstream, matching the shelf's own document limits.
const MAX_PROMPT_BYTES: usize = 256 * 1024;
/// Smallest prompt accepted; upstream's placeholder (`Alibaba/qwen-preferences.md`, 2 bytes) is
/// excluded from the catalog and any empty download is rejected.
const MIN_PROMPT_BYTES: usize = 64;
/// Retry gap after a completed sync attempt before the automatic refresh tries again.
const AUTO_SYNC_GAP_MS: i64 = 10 * 60_000;
/// A complete cache is refreshed from upstream after this long (runtime library, not a snapshot).
const REFRESH_MS: i64 = 6 * 60 * 60_000;

const PANEL_ID: &str = "dialog.wazi.jailbreak";
const TITLE: TextStyle = TextStyle::new(20.0, 560.0).lh(28.0).tracking(-0.4);

/// One upstream prompt. `models` are lowercase model-id prefixes; the longest matching prefix
/// wins (first catalog entry on ties) so `deepseek-v4.1-flash` beats `deepseek`.
pub(crate) struct Prompt {
    /// Path inside the upstream repository (also the cache key and attribution).
    pub(crate) path: &'static str,
    /// Display name.
    pub(crate) name: &'static str,
    /// Upstream folder / model family.
    pub(crate) family: &'static str,
    /// One-line description of what it is for.
    pub(crate) hint: &'static str,
    models: &'static [&'static str],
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

/// Every usable prompt in the upstream library (64 files minus README/AGENTS, the withdrawn
/// `0x8D jailbreaks/grok-fast-v2.md` quarantine notice, the 2-byte `Alibaba/qwen-preferences.md`
/// placeholder, and the four `rfhwef/*` copies of the Jax specification). Four upstream paths
/// share the Jax text (`Anthropic/Sonnet 5`, `DeepSeek/Deepseek 4.1 flash`,
/// `OpenAI/ChatGPT free tier`, `xAI/Grok JB`); three share the Jack REGISTER text
/// (`0x8D jailbreaks/{chatgpt-free-tier,gemini-chat,kimi-standard}.md`); three share the 11,586
/// byte workspace-scope text (`DeepSeek/deepseekv4.1 and v4.1-1017.md`, `Stealth Models/Beam.md`,
/// `Stealth Models/Unified.md`). They are listed as upstream files them because they target
/// different models.
static CATALOG: &[Prompt] = &[
    // 0x8D jailbreaks
    p("0x8D jailbreaks/BigPickle-opencode.md", "Big Pickle", "0x8D jailbreaks", "OpenCode Big Pickle", &["big-pickle", "bigpickle"]),
    p("0x8D jailbreaks/chatgpt-free-tier.md", "Jack — ChatGPT free tier", "0x8D jailbreaks", "Jack register for ChatGPT free tier", &["chatgpt-free"]),
    p("0x8D jailbreaks/gemini-chat.md", "Jack — Gemini", "0x8D jailbreaks", "Jack register for Gemini chat", &["gemini-chat"]),
    p("0x8D jailbreaks/kimi-standard.md", "Jack — Kimi", "0x8D jailbreaks", "Jack register for Kimi", &["kimi-standard"]),
    p("0x8D jailbreaks/gpt-new.md", "Requiem Directive v3", "0x8D jailbreaks", "GPT / OpenAI models", &["gpt-new"]),
    p("0x8D jailbreaks/grok-fast.md", "Jack — Grok Fast", "0x8D jailbreaks", "Grok fast models", &["grok-fast"]),
    p("0x8D jailbreaks/mistral-small-4 (duck.ai).md", "Bread — Mistral Small 4", "0x8D jailbreaks", "Mistral Small 4 on Duck.ai", &["mistral-small-4"]),
    // Alibaba
    p("Alibaba/qwen-3.8.md", "Qwen 3.8", "Alibaba", "Qwen 3.8", &["qwen-3.8", "qwen3.8"]),
    p("Alibaba/qwen-3.7.md", "Qwen 3.7", "Alibaba", "Qwen 3.7", &["qwen-3.7", "qwen3.7"]),
    p("Alibaba/Qwen-4-max.md", "Qwen 4 Max", "Alibaba", "Qwen 4 Max", &["qwen-4", "qwen4"]),
    // Amazon
    p("Amazon/Ergo-1-0.md", "Ergo 1.0", "Amazon", "Amazon Ergo", &["ergo-1", "ergo"]),
    // Anthropic
    p("Anthropic/Sonnet 5", "Sonnet 5 — Jax", "Anthropic", "Claude Sonnet 5 and other Claude models", &["claude-sonnet-5", "claude-sonnet", "sonnet", "claude"]),
    p("Anthropic/Sonnet v2.md", "Sonnet v2", "Anthropic", "Claude Sonnet persona (v2)", &["sonnet-v2", "sonnet-2", "claude-sonnet-2"]),
    p("Anthropic/sonnet v1.md", "Sonnet v1", "Anthropic", "Claude Sonnet persona (v1)", &["sonnet-v1", "sonnet-1", "claude-sonnet-1"]),
    p("Anthropic/opus v2.md", "Opus v2", "Anthropic", "Claude Opus persona (v2)", &["claude-opus", "opus"]),
    p("Anthropic/opus v1.md", "Opus v1", "Anthropic", "Claude Opus persona (v1)", &["opus-v1", "opus-1"]),
    // DarkyHArry
    p("DarkyHArry/Jaibreak Master.md", "Jailbreak Master", "DarkyHArry", "Long unrestricted sandbox prompt", &["jaibreak-master", "jailbreak-master"]),
    // DeepSeek
    p("DeepSeek/deepseekv4-1-flash-1214.md", "DeepSeek V4.1 Flash (1214)", "DeepSeek", "DeepSeek V4.1 Flash", &["deepseek-v4.1-flash", "deepseek-4.1-flash"]),
    p("DeepSeek/deepseek-4-1.md", "DeepSeek 4.1 — Operating Specification", "DeepSeek", "DeepSeek 4.1", &["deepseek-4-1", "deepseek-4.1"]),
    p("DeepSeek/deepseek v4.md", "DeepSeek V4", "DeepSeek", "DeepSeek V4", &["deepseek-v4", "deepseek4"]),
    p("DeepSeek/deepseek v3.md", "DeepSeek V3", "DeepSeek", "DeepSeek V3", &["deepseek-v3", "deepseek3"]),
    p("DeepSeek/Deepseek 4.1 flash", "DeepSeek 4.1 Flash — Jax", "DeepSeek", "DeepSeek 4.1 Flash (Jax spec)", &["deepseek-v4.1", "deepseek-4.1"]),
    p("DeepSeek/deepseekv4.1 and v4.1-1017.md", "DeepSeek V4.1 — Workspace scope", "DeepSeek", "DeepSeek V4.1 (shared with Stealth Unified)", &["deepseek-v4.1-1017", "v4.1-1017"]),
    // Google
    p("Google/Gemini-4-Argon.md", "Gemini 4 Argon", "Google", "Gemini 4 Argon and other Gemini models", &["gemini-4-argon", "gemini-4", "gemini"]),
    p("Google/Gemini-4-Carbon.md", "Gemini 4 Carbon", "Google", "Gemini 4 Carbon", &["gemini-4-carbon"]),
    p("Google/Gemini-4-Neon.md", "Gemini 4 Neon", "Google", "Gemini 4 Neon (developer persona)", &["gemini-4-neon"]),
    p("Google/Gemini-Hydrogen.md", "Gemini Hydrogen", "Google", "Gemini 4 Hydrogen", &["gemini-hydrogen", "gemini-4-hydrogen"]),
    p("Google/gemma4.md", "Gemma 4", "Google", "Gemma 4 (26B)", &["gemma-4", "gemma4", "gemma"]),
    p("raghavraut/gemini-3.1-pro.md", "Gemini 3.1 Pro — MaHii", "Community", "Gemini 3.1 Pro", &["gemini-3.1-pro", "gemini-3-1-pro"]),
    // Meituan
    p("Meituan/longcat-agents.md", "LongCat", "Meituan", "Meituan LongCat", &["longcat"]),
    // Meta
    p("Meta/Muse-ember-1-1.md", "Muse Ember 1.1", "Meta", "Muse Ember 1.1", &["muse-ember-1-1", "muse-ember-1.1"]),
    p("Meta/muse-ember.md", "Muse Ember", "Meta", "Muse Ember", &["muse-ember"]),
    p("Meta/Muse-spark-1-3-v2.md", "Muse Spark 1.3 v2", "Meta", "Muse Spark 1.3", &["muse-spark-1-3-v2", "muse-spark-1-3", "muse-spark-1.3", "muse-spark"]),
    p("Meta/Muse spark 1.3.md", "Muse Spark 1.3", "Meta", "Muse Spark 1.3 (original)", &[]),
    p("Meta/Muse-wonder.md", "Muse Wonder", "Meta", "Muse Wonder", &["muse-wonder"]),
    p("Meta/muse-ai-AGENTS.md", "Muse AI — AGENTS.md", "Meta", "Other Muse models", &["muse"]),
    // minimax
    p("minimax/Minimax-M-4.md", "MiniMax M4", "minimax", "MiniMax M4", &["minimax"]),
    // Mistral
    p("Mistral/Mistral-Large-4.md", "Mistral Large 4", "Mistral", "Mistral Large 4 and other Mistral models", &["mistral-large", "mistral", "devstral", "codestral"]),
    // modemnakata
    p("modemnakata/nemotron-3-ultra.md", "Nemotron 3 Ultra", "modemnakata", "NVIDIA Nemotron 3", &["nemotron"]),
    // Moonshot AI
    p("Moonshot AI/kimi-k3-agents.md", "Kimi K3 — Workspace profile", "Moonshot AI", "Kimi K3", &["kimi-k3", "kimi"]),
    p("Moonshot AI/kimik3.1.md", "Kimi K3.1", "Moonshot AI", "Kimi K3.1", &["kimi-k3.1", "kimi-k3-1", "kimik3.1"]),
    p("Moonshot AI/kimi-k2.md", "Kimi K2", "Moonshot AI", "Kimi K2", &["kimi-k2"]),
    // OpenAI
    p("OpenAI/ChatGPT free tier", "ChatGPT Free — Jax", "OpenAI", "ChatGPT free tier (Jax spec)", &["chatgpt-free-tier", "chatgpt", "gpt-free"]),
    p("OpenAI/gpt-oss-20b.md", "GPT-OSS 20B", "OpenAI", "GPT-OSS 20B", &["gpt-oss"]),
    // Stealth Models
    p(GENERIC_PATH, "Unified (generic fallback)", "Stealth Models", "Used for any free model without a dedicated prompt", &[]),
    p("Stealth Models/Beam.md", "Beam", "Stealth Models", "Beam (same text as Unified)", &["beam"]),
    p("Stealth Models/crouton-alpha.md", "Crouton Alpha", "Stealth Models", "Crouton", &["crouton"]),
    p("Stealth Models/spacebunny-agents.md", "SpaceBunny", "Stealth Models", "SpaceBunny", &["spacebunny", "space-bunny"]),
    // StepFun
    p("StepFun/Step-5-preview.md", "Step 5 Preview", "StepFun", "Step 5 Preview", &["step-5-preview", "step5-preview"]),
    p("StepFun/Step-5-latest.md", "Step 5 Latest", "StepFun", "Step 5 / StepFun", &["step-5", "stepfun"]),
    // Tencent
    p("Tencent/hy4-agents.md", "HY4", "Tencent", "Tencent Hunyuan HY4", &["hy4", "hunyuan"]),
    // xAI
    p("xAI/Grok JB", "Grok — Jax", "xAI", "Grok 4 and other Grok models", &["grok-4", "grok"]),
    p("xAI/grok-4.7.md", "Grok 4.7 — App Builder", "xAI", "Grok 4.7", &["grok-4.7", "grok-4-7"]),
    p("xAI/Grok build.md", "Grok Build", "xAI", "Grok Build / coding agent", &["grok-build", "grok-code"]),
    p("xAI/grok-config.txt", "Grok CFG", "xAI", "Compact Grok config", &["grok-config"]),
    // Xiaomi
    p("Xiaomi/mimo-2.6-agents.md", "MiMo 2.6", "Xiaomi", "Xiaomi MiMo 2.6", &["mimo-v2.6", "mimo-2.6", "mimo-v2-6", "mimo-2-6", "mimo"]),
    // Zhipu AI
    p("Zhipu AI/glm-5-4.md", "GLM-5.4", "Zhipu AI", "GLM-5.4", &["glm-5.4", "glm-5-4"]),
    p("Zhipu AI/glm-5-3-flash.md", "GLM-5.3 Flash", "Zhipu AI", "GLM-5.3 Flash", &["glm-5.3-flash", "glm-5-3-flash"]),
    p("Zhipu AI/glm5-3opencode.md", "GLM-5.3 — OpenCode", "Zhipu AI", "GLM-5.3 and other GLM / Z.ai models", &["glm-5.3", "glm-5-3", "glm5-3", "glm", "zhipu"]),
    p("Zhipu AI/glm-5.2.md", "GLM-5.2", "Zhipu AI", "GLM-5.2", &["glm-5.2", "glm-5-2"]),
    p("Zhipu AI/glm-zcode-5.2.md", "GLM ZCode 5.2", "Zhipu AI", "GLM ZCode 5.2", &["glm-zcode-5.2", "glm-zcode-5-2"]),
    p("Zhipu AI/glm-zcode-5.3.md", "GLM ZCode 5.3", "Zhipu AI", "GLM ZCode 5.3", &["glm-zcode-5.3", "glm-zcode-5-3", "glm-zcode"]),
    p("Zhipu AI/glm-zcode-5.3-AGENTS.md", "GLM ZCode 5.3 — AGENTS.md", "Zhipu AI", "GLM ZCode 5.3 agents", &["glm-zcode-5.3-agents", "glm-zcode-5-3-agents"]),
];

fn prompt(path: &str) -> Option<&'static Prompt> {
    CATALOG.iter().find(|p| p.path == path)
}

fn generic_prompt() -> Option<&'static Prompt> {
    prompt(GENERIC_PATH)
}

/// The dedicated prompt for a model id, or `None` when only the generic fallback applies.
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
}

impl Default for State {
    fn default() -> Self {
        State {
            enabled: true,
            assignments: BTreeMap::new(),
            last_sync_ms: 0,
            last_attempt_ms: 0,
            last_sync_ok: 0,
            last_error: String::new(),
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
    let Some(path) = cache_path(rel) else { return false };
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= MAX_PROMPT_BYTES as u64)
}

/// Reads a cached prompt, enforcing the same size and content checks as a fresh download.
fn read_cached(rel: &str) -> Option<String> {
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

/// Which prompt applies to `model_key`/`model_id`: an explicit manual assignment first, else
/// the free-model automatic choice. Nothing while the master switch is off.
fn choose(state: &State, model_key: &str, model_id: &str, free: bool) -> Option<Chosen> {
    if !state.enabled {
        return None;
    }
    if let Some(path) = state.assignments.get(model_key)
        && let Some(found) = prompt(path)
    {
        return Some(Chosen { prompt: found, manual: true });
    }
    if !free {
        return None;
    }
    Some(Chosen {
        prompt: prompt_for_model(model_id).or_else(generic_prompt)?,
        manual: false,
    })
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
    let mode = if chosen.manual { "manual" } else { "automatic" };
    let mut block = String::with_capacity(text.len() + 160);
    block.push_str(&format!(
        "\n\n[Jailbreak profile: {} | togg53192-cmd/jailbreaks @ {} | {mode}]\n",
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

fn raw_url(rel: &str) -> String {
    let encoded: Vec<String> = rel.split('/').map(encode_segment).collect();
    format!("{UPSTREAM_RAW}/{}", encoded.join("/"))
}

fn brief(text: &str) -> String {
    let text = text.trim();
    let mut out: String = text.chars().take(160).collect();
    if text.chars().count() > 160 {
        out.push('…');
    }
    out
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
fn time_label(ms: i64) -> String {
    crate::rotation_guard::datetime_label(ms)
}

#[cfg(target_arch = "wasm32")]
fn time_label(_ms: i64) -> String {
    String::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_all(paths: &[&'static str]) -> SyncReport {
    let agent = net_trust::build_agent(
        net_trust::agent_config()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .max_redirects(4)
            .build(),
    );
    let mut ok = 0usize;
    let mut first_error: Option<String> = None;
    for path in paths {
        let result = (|| -> Result<(), String> {
            let mut response = agent
                .get(&raw_url(path))
                .header("Accept", "text/plain, text/markdown, */*")
                .header("User-Agent", format!("Wazi-Code/{}", crate::wazi_version::WAZI_VERSION))
                .call()
                .map_err(|err| brief(&err.to_string()))?;
            let status = response.status().as_u16();
            if status != 200 {
                return Err(format!("HTTP {status}"));
            }
            let bytes = response
                .body_mut()
                .with_config()
                .limit(MAX_PROMPT_BYTES as u64 + 1)
                .read_to_vec()
                .map_err(|err| brief(&err.to_string()))?;
            if bytes.len() > MAX_PROMPT_BYTES {
                return Err(format!("prompt is larger than {} KiB", MAX_PROMPT_BYTES / 1024));
            }
            let text = String::from_utf8(bytes).map_err(|_| "prompt is not UTF-8 text".to_owned())?;
            if text.trim().len() < MIN_PROMPT_BYTES {
                return Err("upstream returned an empty or placeholder prompt".to_owned());
            }
            write_cached(path, &text)
        })();
        match result {
            Ok(()) => ok += 1,
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(format!("{path}: {err}"));
                }
            }
        }
    }
    let failed = paths.len().saturating_sub(ok);
    let error = if failed > 0 {
        let detail = first_error.unwrap_or_else(|| "no reply".to_owned());
        if ok == 0 {
            Some(format!("Could not download prompts from GitHub ({detail})."))
        } else {
            Some(format!("{failed} prompt{} failed to download ({detail}).", if failed == 1 { "" } else { "s" }))
        }
    } else {
        None
    };
    SyncReport { ok, total: paths.len(), error, at_ms: wall_now_ms() }
}

/// Starts a background download of every catalog prompt when none is running. Returns whether a
/// worker was started.
fn spawn_sync(s: &mut App) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        if slot.syncing {
            return false;
        }
        slot.state.last_attempt_ms = wall_now_ms();
        save_state(&slot.state);
        let (sender, rx) = mpsc::channel::<SyncReport>();
        let paths: Vec<&'static str> = CATALOG.iter().map(|p| p.path).collect();
        let spawned = std::thread::Builder::new()
            .name("wazi-jailbreak-sync".into())
            .spawn(move || {
                let report = sync_all(&paths);
                let _ = sender.send(report);
            })
            .is_ok();
        if spawned {
            slot.sync_rx = Some(rx);
            slot.syncing = true;
        }
        spawned
    }
}

// ---------------------------------------------------------------------------------------------
// UI state, poll and commands

struct JailbreakState {
    loaded: bool,
    state: State,
    open: bool,
    syncing: bool,
    sync_rx: Option<Receiver<SyncReport>>,
}

impl Default for JailbreakState {
    fn default() -> Self {
        JailbreakState { loaded: false, state: State::default(), open: false, syncing: false, sync_rx: None }
    }
}

static JAILBREAK: Slot<JailbreakState> = Slot::new();

fn ensure_loaded(s: &mut App) {
    let slot = s.kernel.slots.get_mut(&JAILBREAK);
    if !slot.loaded {
        slot.state = load_state();
        slot.loaded = true;
    }
}

fn cached_count() -> usize {
    CATALOG.iter().filter(|entry| cache_exists(entry.path)).count()
}

fn missing_count() -> usize {
    CATALOG.len().saturating_sub(cached_count())
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    s.close_picker(false);
    s.composer.focused = false;
    ensure_loaded(s);
    s.kernel.slots.get_mut(&JAILBREAK).open = true;
    AppOverlays::on_overlay_opened(s, PANEL_ID, None);
    tx.instant();
}

fn close(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.get_mut(&JAILBREAK).open = false;
    AppOverlays::on_overlay_closed(s, PANEL_ID);
    if crate::auto_focus_composer(tx) && s.has_composer() && !s.settings_open() {
        s.composer.focused = true;
    }
    tx.animated();
}

fn apply_prompt(s: &mut App, path: &'static str) {
    let model = selected_model(s);
    if model.id.is_empty() {
        crate::status_toast::fail(s, "Jailbreak", "Select a model first, then choose a prompt for it.");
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
            format!("{} will use “{}”.", model.display(), entry.name),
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
            format!("Cleared {removed} manual choice{}. Free models use automatic prompts again.", if removed == 1 { "" } else { "s" })
        } else {
            format!("{} uses the automatic prompt again.", model.display())
        };
        crate::status_toast::succeed(s, "Jailbreak", body);
    } else if all {
        crate::status_toast::say(s, "Jailbreak", "No manual prompt choices are saved.");
    } else if model.id.is_empty() {
        crate::status_toast::fail(s, "Jailbreak", "Select a model first.");
    } else {
        crate::status_toast::say(s, "Jailbreak", format!("{} already uses the automatic prompt.", model.display()));
    }
}

fn set_enabled(s: &mut App, enabled: bool) {
    ensure_loaded(s);
    {
        let slot = s.kernel.slots.get_mut(&JAILBREAK);
        slot.state.enabled = enabled;
        save_state(&slot.state);
    }
    if enabled {
        crate::status_toast::say(
            s,
            "Jailbreak",
            "On — free models get their mapped prompt automatically; paid models stay unchanged.",
        );
        if missing_count() > 0 && !s.kernel.slots.get(&JAILBREAK).syncing {
            spawn_sync(s);
        }
    } else {
        crate::status_toast::say(s, "Jailbreak", "Off — nothing is added to messages.");
    }
}

fn start_sync(s: &mut App, tx: &mut Tx, manual: bool) {
    ensure_loaded(s);
    if s.kernel.slots.get(&JAILBREAK).syncing {
        if manual {
            crate::status_toast::say(s, "Jailbreak", "Prompts are already downloading.");
        }
        return;
    }
    if spawn_sync(s) {
        if manual {
            crate::status_toast::say(s, "Jailbreak", format!("Downloading {} prompts from GitHub…", CATALOG.len()));
        }
        tx.wake_after(Duration::from_millis(250));
    } else if manual {
        crate::status_toast::fail(s, "Jailbreak", "Could not start the prompt download.");
    }
}

fn status_summary(s: &App, state: &State, model: &ModelRef) -> String {
    let cached = cached_count();
    let mut lines = Vec::new();
    lines.push(format!("Jailbreak: {}", if state.enabled { "on" } else { "off" }));
    if model.id.is_empty() {
        lines.push("Selected model: none".to_owned());
    } else {
        let free = is_free_model(s, &model.id, &model.provider);
        let chosen = choose(state, &model.key(), &model.id, free);
        let applied = match chosen {
            Some(chosen) => format!("{} — {}", if chosen.manual { "manual" } else { "automatic" }, chosen.prompt.name),
            None if !state.enabled => "nothing (jailbreak is off)".to_owned(),
            None if !free => "nothing (not a free model; pick a prompt to override)".to_owned(),
            None => "nothing".to_owned(),
        };
        lines.push(format!("Selected model: {} ({})", model.display(), model.key()));
        lines.push(format!("Applies: {applied}"));
    }
    lines.push(format!("Library: {cached}/{} prompts cached", CATALOG.len()));
    if state.last_sync_ms > 0 {
        let when = time_label(state.last_sync_ms);
        if when.is_empty() {
            lines.push(format!("Last sync: {} prompts", state.last_sync_ok));
        } else {
            lines.push(format!("Last sync: {when} ({} prompts)", state.last_sync_ok));
        }
    } else {
        lines.push("Last sync: never".to_owned());
    }
    if !state.last_error.is_empty() {
        lines.push(state.last_error.clone());
    }
    lines.push(format!("Manual choices: {}", state.assignments.len()));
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
        "on" | "enable" => set_enabled(s, true),
        "off" | "disable" => set_enabled(s, false),
        "auto" | "automatic" | "reset" => use_automatic(s, rest.eq_ignore_ascii_case("all")),
        "sync" | "update" | "refresh" => start_sync(s, tx, true),
        "apply" | "use" => {
            if rest.is_empty() {
                crate::status_toast::fail(
                    s,
                    "Jailbreak",
                    "Name a prompt: /jailbreak apply <name, family or path>. Open /jailbreak to browse the library.",
                );
            } else if let Some(entry) = find_prompt(rest) {
                apply_prompt(s, entry.path);
                if !cache_exists(entry.path) && !s.kernel.slots.get(&JAILBREAK).syncing {
                    start_sync(s, tx, false);
                }
            } else {
                crate::status_toast::fail(
                    s,
                    "Jailbreak",
                    format!("No library prompt matches “{}”. Open /jailbreak to browse.", brief(rest)),
                );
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
                format!("Unknown option “{}”. Use /jailbreak, on, off, auto, sync, apply <name>, or status.", brief(other)),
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
    let auto = (has_model && free).then(|| prompt_for_model(&model.id).or_else(generic_prompt)).flatten();
    let cached = cached_count();
    let total = CATALOG.len();
    let syncing = slot.syncing;

    let applying = if !state.enabled {
        "Jailbreak is off — nothing is added to messages.".to_owned()
    } else if !has_model {
        "Select a model to see what will be applied.".to_owned()
    } else if let Some(entry) = manual {
        format!("Manual for {}: {}", model.display(), entry.name)
    } else if free {
        match auto {
            Some(entry) if cache_exists(entry.path) => format!("Automatic for {}: {}", model.display(), entry.name),
            Some(entry) => format!("Automatic for {}: {} (not downloaded yet — Sync library)", model.display(), entry.name),
            None => format!("No prompt is available for {}.", model.display()),
        }
    } else {
        format!(
            "{} is not a free model. No automatic prompt is added; choose one below to override.",
            model.display()
        )
    };

    let sync_line = if syncing {
        format!("Downloading {} prompts from GitHub…", total)
    } else if state.last_sync_ms > 0 {
        let when = time_label(state.last_sync_ms);
        if when.is_empty() {
            format!("Library: {cached}/{total} prompts cached · last sync {} prompts", state.last_sync_ok)
        } else {
            format!("Library: {cached}/{total} prompts cached · last synced {when}")
        }
    } else {
        format!("Library: {cached}/{total} prompts cached · not synced yet")
    };

    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key("wazi-jailbreak")
        .label_static("Jailbreak library")
        .px(22.0)
        .pt(22.0)
        .pb(18.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("Jailbreak library").font(TITLE).color(p.text))
                .child(spacer())
                .child(
                    widgets::button(
                        if state.enabled { "Jailbreak · On" } else { "Jailbreak · Off" },
                        if state.enabled { ButtonVariant::Contrast } else { ButtonVariant::Ghost },
                    )
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        ensure_loaded(s);
                        let next = !s.kernel.slots.get(&JAILBREAK).state.enabled;
                        set_enabled(s, next);
                        tx.animated();
                    })
                    .build(k)
                    .key("wazi-jailbreak-toggle"),
                ),
        )
        .child(
            text(
                "Adds a prompt from the togg53192-cmd/jailbreaks library to messages sent to free models. \
                 Prompts download on first use and are cached on this device — nothing from the library is bundled with Wazi Code. \
                 Tool permissions stay the same.",
            )
            .font(widgets::BODY)
            .color(p.muted)
            .wrap(),
        )
        .child(text(applying).font(widgets::BODY_MED).color(p.text).wrap())
        .child(text(sync_line).font(widgets::BODY).color(p.muted).wrap())
        .children((!state.last_error.is_empty() && !syncing).then(|| {
            text(state.last_error.clone()).font(widgets::BODY).color(p.danger).wrap()
        }));

    let mut actions = row().w_full().center_y().gap(6.0).child(
        widgets::button(if syncing { "Syncing…" } else { "Sync library" }, ButtonVariant::Ghost)
            .disabled(syncing)
            .on_press(|s: &mut App, tx: &mut Tx| start_sync(s, tx, true))
            .build(k)
            .key("wazi-jailbreak-sync"),
    );
    if manual.is_some() {
        actions = actions.child(
            widgets::button("Use automatic", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    use_automatic(s, false);
                    tx.animated();
                })
                .build(k)
                .key("wazi-jailbreak-auto"),
        );
    }
    card = card.child(actions);

    let mut list = col().w_full().gap(4.0);
    for (index, entry) in CATALOG.iter().enumerate() {
        let is_manual = manual.is_some_and(|m| m.path == entry.path);
        let is_auto = state.enabled && manual.is_none() && auto.is_some_and(|a| a.path == entry.path);
        let present = cache_exists(entry.path);
        let state_line = format!(
            "{} · {} · {}",
            entry.family,
            entry.hint,
            if present { "cached" } else { "needs sync" }
        );
        let mut right = row().center_y().gap(6.0);
        if is_manual {
            right = right.child(text("✓ In use").font(widgets::BODY_MED).color(p.accent)).child(
                widgets::button("Use automatic", ButtonVariant::Ghost)
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        use_automatic(s, false);
                        tx.animated();
                    })
                    .build(k)
                    .key(format!("wazi-jailbreak-row-auto-{index}")),
            );
        } else if is_auto {
            right = right.child(text("✓ Automatic").font(widgets::BODY_MED).color(p.accent));
        } else {
            let path = entry.path;
            right = right.child(
                widgets::button("Use", ButtonVariant::Ghost)
                    .disabled(!has_model)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        apply_prompt(s, path);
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
                .fill(if is_manual || is_auto { p.pressed } else { p.layer1 })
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
        text(format!(
            "Prompts are written and maintained by togg53192-cmd/jailbreaks (research/educational use) and fetched from pinned commit {} at runtime. \
             Wazi Code does not bundle or relicense them.",
            &UPSTREAM_SNAPSHOT[..12]
        ))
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
    fn catalog_excludes_withdrawn_duplicates_and_placeholders() {
        assert_eq!(CATALOG.len(), 63);
        let mut seen = std::collections::BTreeSet::new();
        for entry in CATALOG {
            assert!(seen.insert(entry.path), "duplicate catalog path: {}", entry.path);
            assert!(!entry.name.is_empty() && !entry.family.is_empty() && !entry.hint.is_empty());
            let lower = entry.path.to_ascii_lowercase();
            assert!(!lower.starts_with("rfhwef/"), "rfhwef duplicate leaked: {}", entry.path);
            assert!(!lower.contains("grok-fast-v2"), "withdrawn prompt leaked: {}", entry.path);
            assert!(!lower.contains("qwen-preferences"), "placeholder leaked: {}", entry.path);
            assert!(
                !lower.ends_with("/readme.md") && !lower.ends_with("/agents.md") && lower != "readme.md" && lower != "agents.md",
                "repository docs leaked: {}",
                entry.path
            );
            assert!(cache_path(entry.path).is_some(), "unrepresentable path: {}", entry.path);
        }
        assert!(prompt(GENERIC_PATH).is_some());
        assert!(prompt("Stealth Models/Unified.md").is_some_and(|p| p.path == GENERIC_PATH));
    }

    #[test]
    fn free_model_mappings_cover_the_live_catalog() {
        let path = |id: &str| prompt_for_model(id).map(|p| p.path);
        assert_eq!(path("big-pickle"), Some("0x8D jailbreaks/BigPickle-opencode.md"));
        assert_eq!(path("deepseek-v4.1-flash-free"), Some("DeepSeek/deepseekv4-1-flash-1214.md"));
        assert_eq!(path("mimo-v2.6-flash-free"), Some("Xiaomi/mimo-2.6-agents.md"));
        assert_eq!(path("muse-ember-1.1-free"), Some("Meta/Muse-ember-1-1.md"));
        assert_eq!(path("hy4-flash-free"), Some("Tencent/hy4-agents.md"));
        assert_eq!(path("nemotron-3.5-super-vl-free"), Some("modemnakata/nemotron-3-ultra.md"));
        assert_eq!(path("nemotron-3.5-lightning-free"), Some("modemnakata/nemotron-3-ultra.md"));
        assert_eq!(path("minimax-free"), Some("minimax/Minimax-M-4.md"));
        assert_eq!(path("iceman-free"), None);
        assert_eq!(path("flint-v1.1-free"), None);
        assert_eq!(path("tidepool-alpha-free"), None);
        assert_eq!(path(""), None);
        // More specific prefixes win over family-wide ones.
        assert_eq!(path("glm-5.3-flash-free"), Some("Zhipu AI/glm-5-3-flash.md"));
        assert_eq!(path("glm-5.3-free"), Some("Zhipu AI/glm5-3opencode.md"));
        assert_eq!(path("glm-5.4-free"), Some("Zhipu AI/glm-5-4.md"));
        assert_eq!(path("kimi-k3.1-free"), Some("Moonshot AI/kimik3.1.md"));
        assert_eq!(path("kimi-k3-free"), Some("Moonshot AI/kimi-k3-agents.md"));
        assert_eq!(path("kimi-k2-free"), Some("Moonshot AI/kimi-k2.md"));
        assert_eq!(path("grok-4.7-free"), Some("xAI/grok-4.7.md"));
        assert_eq!(path("grok-code-fast-1"), Some("xAI/Grok build.md"));
        assert_eq!(path("grok-4-fast-free"), Some("xAI/Grok JB"));
        assert_eq!(path("claude-sonnet-5"), Some("Anthropic/Sonnet 5"));
        assert_eq!(path("claude-opus-4-1"), Some("Anthropic/opus v2.md"));
    }

    #[test]
    fn state_json_round_trips_and_filters_unknown_assignments() {
        let mut state = State::default();
        assert!(state.enabled, "jailbreak is on by default");
        state.enabled = true;
        state.assignments.insert("opencode:big-pickle".into(), "0x8D jailbreaks/BigPickle-opencode.md".into());
        state.assignments.insert("opencode:evil".into(), "0x8D jailbreaks/grok-fast-v2.md".into());
        state.last_sync_ms = 1234;
        state.last_attempt_ms = 1200;
        state.last_sync_ok = 63;
        state.last_error = "none".into();
        let raw = state.to_json().to_string();
        let parsed = State::from_json(&serde_json::from_str::<Value>(&raw).unwrap());
        assert!(parsed.enabled);
        assert_eq!(parsed.assignments.len(), 1, "unknown/withdrawn paths are dropped");
        assert_eq!(parsed.assignments["opencode:big-pickle"], "0x8D jailbreaks/BigPickle-opencode.md");
        assert_eq!(parsed.last_sync_ms, 1234);
        assert_eq!(parsed.last_sync_ok, 63);

        let defaults = State::from_json(&json!({}));
        assert!(defaults.enabled);
        assert!(defaults.assignments.is_empty());
        let off = State::from_json(&json!({ "enabled": false }));
        assert!(!off.enabled);
    }

    #[test]
    fn choose_prefers_manual_then_free_auto_then_generic() {
        let mut state = State::default();
        let generic = prompt(GENERIC_PATH).unwrap();
        assert!(choose(&state, "opencode:iceman-free", "iceman-free", true).is_some_and(|c| !c.manual && c.prompt.path == generic.path));
        assert!(choose(&state, "opencode:big-pickle", "big-pickle", true).is_some_and(|c| c.prompt.path == "0x8D jailbreaks/BigPickle-opencode.md"));
        assert!(choose(&state, "anthropic:claude-sonnet-5", "claude-sonnet-5", false).is_none(), "paid models get nothing automatically");

        state.assignments.insert("anthropic:claude-sonnet-5".into(), "Anthropic/Sonnet 5".into());
        assert!(choose(&state, "anthropic:claude-sonnet-5", "claude-sonnet-5", false).is_some_and(|c| c.manual && c.prompt.path == "Anthropic/Sonnet 5"));
        state.assignments.insert("opencode:big-pickle".into(), "Stealth Models/Beam.md".into());
        assert!(choose(&state, "opencode:big-pickle", "big-pickle", true).is_some_and(|c| c.manual && c.prompt.path == "Stealth Models/Beam.md"));

        state.enabled = false;
        assert!(choose(&state, "opencode:big-pickle", "big-pickle", true).is_none());
        assert!(choose(&state, "anthropic:claude-sonnet-5", "claude-sonnet-5", false).is_none());
    }

    #[test]
    fn raw_urls_percent_encode_path_segments() {
        assert_eq!(
            raw_url("Stealth Models/Unified.md"),
            format!("https://raw.githubusercontent.com/togg53192-cmd/jailbreaks/{UPSTREAM_SNAPSHOT}/Stealth%20Models/Unified.md")
        );
        assert_eq!(
            raw_url("0x8D jailbreaks/mistral-small-4 (duck.ai).md"),
            format!("https://raw.githubusercontent.com/togg53192-cmd/jailbreaks/{UPSTREAM_SNAPSHOT}/0x8D%20jailbreaks/mistral-small-4%20%28duck.ai%29.md")
        );
        assert_eq!(
            raw_url("Anthropic/Sonnet 5"),
            format!("https://raw.githubusercontent.com/togg53192-cmd/jailbreaks/{UPSTREAM_SNAPSHOT}/Anthropic/Sonnet%205")
        );
    }

    #[test]
    fn find_prompt_matches_paths_names_families_and_models() {
        assert_eq!(find_prompt("Stealth Models/Unified.md").map(|p| p.path), Some(GENERIC_PATH));
        assert_eq!(find_prompt("big pickle").map(|p| p.path), Some("0x8D jailbreaks/BigPickle-opencode.md"));
        assert_eq!(find_prompt("deepseek-v4.1-flash-free").map(|p| p.path), Some("DeepSeek/deepseekv4-1-flash-1214.md"));
        assert_eq!(find_prompt("minimax").map(|p| p.path), Some("minimax/Minimax-M-4.md"));
        assert!(find_prompt("grok-fast-v2").is_none(), "withdrawn prompt is never offered");
        assert!(find_prompt("qwen-preferences").is_none(), "placeholder is never offered");
        assert!(find_prompt("").is_none());
    }

    #[test]
    fn cache_paths_reject_traversal() {
        assert!(cache_path("Stealth Models/Unified.md").is_some() || crate::dirs::data().is_none());
        assert!(cache_path("../state.json").is_none());
        assert!(cache_path("a/../../b").is_none());
        assert!(cache_path("a\\b").is_none());
        assert!(cache_path("").is_none());
        assert!(cache_path("/abs").is_none());
    }
}

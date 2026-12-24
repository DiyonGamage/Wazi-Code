//! Wazi egress router: optional Cloudflare WARP local-proxy routing for the
//! bundled engine. One-click WARP install, manual IP rotation, and automatic
//! rotation when the free-tier limit is hit (`free_limit::hold_reset`). Windows
//! first; other platforms report status only.

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

/// WARP "Trusted Networks" toggle bits Wazi switched off so WARP could stay connected; remembered
/// in `egress.json` and restored when routing is turned off.
#[cfg(not(target_arch = "wasm32"))]
const TRUSTED_ETHERNET: u8 = 1;
#[cfg(not(target_arch = "wasm32"))]
const TRUSTED_WIFI: u8 = 2;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct Prefs {
    enabled: bool,
    auto: bool,
    port: u16,
    trusted_restore: u8,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Prefs {
    fn default() -> Self {
        Self { enabled: false, auto: true, port: 40000, trusted_restore: 0 }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn prefs_path() -> Option<PathBuf> {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return Some(PathBuf::from(appdata).join("wazi-code").join("egress.json"));
    }
    crate::dirs::data().map(|d| d.join("wazi-code").join("egress.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_prefs() -> Prefs {
    let mut prefs = Prefs::default();
    let Some(path) = prefs_path() else { return prefs };
    let Ok(text) = std::fs::read_to_string(path) else { return prefs };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return prefs };
    prefs.enabled = value["enabled"].as_bool().unwrap_or(false);
    prefs.auto = value["auto"].as_bool().unwrap_or(true);
    if let Some(port) = value["port"].as_u64()
        && (1..=65535).contains(&port)
    {
        prefs.port = port as u16;
    }
    if let Some(kinds) = value["trustedRestore"].as_array() {
        for kind in kinds.iter().filter_map(Value::as_str) {
            match kind {
                "ethernet" => prefs.trusted_restore |= TRUSTED_ETHERNET,
                "wifi" => prefs.trusted_restore |= TRUSTED_WIFI,
                _ => {}
            }
        }
    }
    prefs
}

#[cfg(not(target_arch = "wasm32"))]
fn trusted_restore_json(mask: u8) -> Value {
    let mut kinds = Vec::new();
    if mask & TRUSTED_ETHERNET != 0 {
        kinds.push("ethernet");
    }
    if mask & TRUSTED_WIFI != 0 {
        kinds.push("wifi");
    }
    Value::Array(kinds.into_iter().map(Value::from).collect())
}

#[cfg(not(target_arch = "wasm32"))]
fn save_prefs(prefs: Prefs) {
    let Some(path) = prefs_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = json!({
        "enabled": prefs.enabled,
        "auto": prefs.auto,
        "port": prefs.port,
        "trustedRestore": trusted_restore_json(prefs.trusted_restore),
    });
    let _ = std::fs::write(path, body.to_string());
}

/// Turns Egress routing on and records the WARP proxy port plus any trusted-network toggles Wazi
/// switched off for WARP. Used after a verified Reset usage in proxy mode so the relaunched app's
/// engine keeps using the rotated WARP address.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enable_routing_pref(port: u16, trusted_mask: u8) {
    let mut prefs = load_prefs();
    prefs.enabled = true;
    prefs.port = port;
    prefs.trusted_restore |= trusted_mask;
    save_prefs(prefs);
}

/// Remembers trusted-network toggles Wazi switched off so they can still be restored when routing
/// is turned off later (used when WARP carries traffic in its system-wide mode).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remember_trusted_restore(trusted_mask: u8) {
    if trusted_mask == 0 {
        return;
    }
    let mut prefs = load_prefs();
    prefs.trusted_restore |= trusted_mask;
    save_prefs(prefs);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn trusted_mask_label(mask: u8) -> String {
    match (mask & TRUSTED_ETHERNET != 0, mask & TRUSTED_WIFI != 0) {
        (true, true) => "Ethernet and Wi-Fi".into(),
        (true, false) => "Ethernet".into(),
        (false, true) => "Wi-Fi".into(),
        (false, false) => String::new(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn proxy_listening(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn egress_port() -> u16 {
    load_prefs().port
}

/// Shared WARP / route / identity helpers used by the Windows Reset usage worker.
#[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
pub(crate) use worker::{
    Route, WarpMode, configure_proxy_retry, connect_warp, current_route, ensure_proxy, fresh_registration,
    install_warp, probe_route, purge_free_identity, resolve_cli, restore_trusted_warp, unblock_trusted_warp,
    verify_route, wait_new_address, warp_connected, warp_managed, warp_mode,
};

#[cfg(not(target_arch = "wasm32"))]
/// `NO_PROXY`/`no_proxy` entries that keep loopback direct while dropping any `*` wildcard, which
/// would otherwise make the bundled engine bypass the WARP proxy entirely.
fn routed_no_proxy(env: &BTreeMap<String, String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in ["NO_PROXY", "no_proxy"] {
        if let Some(value) = env.get(key) {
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
    parts.join(",")
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_router_env(env: &mut BTreeMap<String, String>) {
    // A nested launch can inherit `WAZI_PROXY` and the proxy keys from an outer Wazi engine.
    // When routing is off (or the proxy is not listening), drop only keys that still match that
    // marker so the inner engine goes direct without touching an unrelated user-set proxy.
    let Some(proxy) = env.get("WAZI_PROXY").cloned() else { return };
    env.remove("WAZI_PROXY");
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        if env.get(key).is_some_and(|value| value.eq_ignore_ascii_case(&proxy)) {
            env.remove(key);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Applies routing env vars to the engine service environment when enabled and the local WARP
/// proxy is actually listening. Called from `sidecar::shell_env::apply_service_overrides` at
/// engine spawn.
pub fn apply_env(env: &mut BTreeMap<String, String>) {
    let prefs = load_prefs();
    if prefs.enabled && proxy_listening(prefs.port) {
        let proxy = format!("http://127.0.0.1:{}", prefs.port);
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            env.insert(key.into(), proxy.clone());
        }
        env.insert("WAZI_PROXY".into(), proxy);
        // An inherited ALL_PROXY (or NO_PROXY=*) from another tool would route engine traffic
        // around WARP. The router owns the proxy keys while routing is on.
        env.remove("ALL_PROXY");
        env.remove("all_proxy");
        let no_proxy = routed_no_proxy(env);
        env.insert("NO_PROXY".into(), no_proxy.clone());
        env.insert("no_proxy".into(), no_proxy);
        return;
    }
    clear_router_env(env);
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct Report {
    cli: Option<String>,
    version: String,
    mode: String,
    port: u16,
    connected: bool,
    managed: bool,
    ip: String,
    warp: String,
    /// Why the route check failed or what it saw, shown under the status in the Egress dialog.
    detail: String,
}

#[cfg(not(target_arch = "wasm32"))]
enum Msg {
    Step(String),
    Done(Box<Outcome>),
}

#[cfg(not(target_arch = "wasm32"))]
struct Outcome {
    ok: bool,
    summary: String,
    report: Option<Report>,
    restart_engine: bool,
    enable_routing: bool,
    /// WARP trusted-network toggles Wazi switched off so WARP could connect; the UI records
    /// them in `egress.json` and restores them when routing is turned off.
    trusted_changed: u8,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Status,
    Rotate { auto: bool },
    Install,
    Enable,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{EgressFeature, button, stamp, titlebar_button};

#[cfg(target_arch = "wasm32")]
mod stub {
    use std::collections::BTreeMap;

    use opencode_kernel::{Feature, KernelBuilder};
    use opencode_ui::palette::Pal;
    use rune::El;

    use crate::App;

    pub fn apply_env(_env: &mut BTreeMap<String, String>) {}

    pub fn button(_s: &App, _p: &Pal) -> El {
        rune::el().key("wazi-egress-button")
    }

    pub fn titlebar_button(_s: &App, _p: &Pal, _compact: bool) -> El {
        rune::el().key("wazi-egress-titlebar")
    }

    pub fn stamp(_s: &App) -> u64 {
        0
    }

    pub struct EgressFeature;

    impl Feature<App> for EgressFeature {
        fn id(&self) -> &'static str {
            "feature.wazi.egress"
        }

        fn register(&self, _b: &mut KernelBuilder<App>) {}
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use stub::{EgressFeature, apply_env, button, stamp, titlebar_button};

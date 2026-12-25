//! Wazi egress router: routes the bundled engine through Cloudflare WARP, a user-supplied
//! HTTP(S)/SOCKS proxy, Tor (system SOCKS + control port), or a system WireGuard tunnel.
//! One backend is active at a time; routing is verified with a real Cloudflare trace probe
//! before it is turned on.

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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use wazi_egress::proxy::ProxySpec;

/// WARP "Trusted Networks" toggle bits Wazi switched off so WARP could stay connected; remembered
/// in `egress.json` and restored when routing is turned off.
#[cfg(not(target_arch = "wasm32"))]
const TRUSTED_ETHERNET: u8 = 1;
#[cfg(not(target_arch = "wasm32"))]
const TRUSTED_WIFI: u8 = 2;

/// Which route the bundled engine's traffic takes when routing is on.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Warp,
    WireGuard,
    Proxy,
    Tor,
}

#[cfg(not(target_arch = "wasm32"))]
impl Backend {
    pub(crate) const ALL: [Backend; 4] = [Backend::Warp, Backend::WireGuard, Backend::Proxy, Backend::Tor];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Backend::Warp => "warp",
            Backend::WireGuard => "wireguard",
            Backend::Proxy => "proxy",
            Backend::Tor => "tor",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "warp" => Some(Backend::Warp),
            "wireguard" => Some(Backend::WireGuard),
            "proxy" => Some(Backend::Proxy),
            "tor" => Some(Backend::Tor),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Backend::Warp => "Cloudflare WARP",
            Backend::WireGuard => "WireGuard",
            Backend::Proxy => "Proxy",
            Backend::Tor => "Tor",
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct Prefs {
    pub(crate) enabled: bool,
    pub(crate) auto: bool,
    /// WARP local proxy port.
    pub(crate) port: u16,
    pub(crate) trusted_restore: u8,
    pub(crate) backend: Backend,
    /// User-supplied HTTP(S)/SOCKS proxy URL (may contain credentials; never print it raw).
    pub(crate) proxy: String,
    /// System Tor SOCKS port (default 9050).
    pub(crate) tor_port: u16,
    /// Tor control port password, if any (never print it).
    pub(crate) tor_password: String,
    pub(crate) wg_config: String,
    pub(crate) wg_tunnel: String,
    pub(crate) wg_started: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: false,
            auto: true,
            port: 40000,
            trusted_restore: 0,
            backend: Backend::Warp,
            proxy: String::new(),
            tor_port: 9050,
            tor_password: String::new(),
            wg_config: String::new(),
            wg_tunnel: String::new(),
            wg_started: false,
        }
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
pub(crate) fn load_prefs() -> Prefs {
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
    if let Some(backend) = value["backend"].as_str().and_then(Backend::from_key) {
        prefs.backend = backend;
    }
    if let Some(proxy) = value["proxy"].as_str() {
        prefs.proxy = proxy.to_owned();
    }
    if let Some(port) = value["torPort"].as_u64()
        && (1..=65535).contains(&port)
    {
        prefs.tor_port = port as u16;
    }
    if let Some(password) = value["torPassword"].as_str() {
        prefs.tor_password = password.to_owned();
    }
    if let Some(config) = value["wireguardConfig"].as_str() {
        prefs.wg_config = config.to_owned();
    }
    if let Some(tunnel) = value["wireguardTunnel"].as_str() {
        prefs.wg_tunnel = tunnel.to_owned();
    }
    prefs.wg_started = value["wireguardStarted"].as_bool().unwrap_or(false);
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
fn save_prefs(prefs: &Prefs) {
    let Some(path) = prefs_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = json!({
        "enabled": prefs.enabled,
        "auto": prefs.auto,
        "port": prefs.port,
        "trustedRestore": trusted_restore_json(prefs.trusted_restore),
        "backend": prefs.backend.key(),
        "proxy": prefs.proxy,
        "torPort": prefs.tor_port,
        "torPassword": prefs.tor_password,
        "wireguardConfig": prefs.wg_config,
        "wireguardTunnel": prefs.wg_tunnel,
        "wireguardStarted": prefs.wg_started,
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
    prefs.backend = Backend::Warp;
    prefs.port = port;
    prefs.trusted_restore |= trusted_mask;
    save_prefs(&prefs);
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
    save_prefs(&prefs);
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

/// Whether `host:port` accepts a TCP connection (resolves hostnames; use from worker threads).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn address_listening(host: &str, port: u16) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    let host = host.trim();
    if host.is_empty() {
        return false;
    }
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok() {
            return true;
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn egress_port() -> u16 {
    load_prefs().port
}

/// Loopback bridge registry: at most one HTTP->SOCKS5 bridge for the active SOCKS/Tor backend.
#[cfg(not(target_arch = "wasm32"))]
struct BridgeEntry {
    key: String,
    bridge: wazi_egress::bridge::SocksBridge,
}

#[cfg(not(target_arch = "wasm32"))]
static SOCKS_BRIDGE: std::sync::Mutex<Option<BridgeEntry>> = std::sync::Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn ensure_bridge(
    key: &str,
    host: &str,
    port: u16,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<u16, String> {
    let mut guard = SOCKS_BRIDGE
        .lock()
        .map_err(|_| "The local egress bridge is unavailable.".to_owned())?;
    if let Some(entry) = guard.as_ref()
        && entry.key == key
        && entry.bridge.is_running()
    {
        return Ok(entry.bridge.port());
    }
    *guard = None;
    let bridge = wazi_egress::bridge::SocksBridge::start(host, port, username, password)?;
    let bridge_port = bridge.port();
    *guard = Some(BridgeEntry { key: key.to_owned(), bridge });
    Ok(bridge_port)
}

/// Ensures the loopback bridge forwarding plain HTTP and CONNECT through a SOCKS5 proxy.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn ensure_socks_proxy_bridge(spec: &ProxySpec) -> Result<u16, String> {
    // The key is compared in memory only and never logged or persisted.
    let key = format!(
        "socks|{}|{}|{}|{}",
        spec.host,
        spec.port,
        spec.username.as_deref().unwrap_or(""),
        spec.password.as_deref().unwrap_or("")
    );
    ensure_bridge(&key, &spec.host, spec.port, spec.username.as_deref(), spec.password.as_deref())
}

/// Ensures the loopback bridge forwarding to a system Tor SOCKS listener on `127.0.0.1:port`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn ensure_tor_bridge(port: u16) -> Result<u16, String> {
    ensure_bridge(&format!("tor|127.0.0.1|{port}"), "127.0.0.1", port, None, None)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stop_bridges() {
    if let Ok(mut guard) = SOCKS_BRIDGE.lock() {
        *guard = None;
    }
}

/// Shared WARP / route / identity helpers used by the Windows Reset usage worker and the UI.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use worker::{
    Route, Trace, Verdict, WARP_TUNNEL_GUIDANCE, WarpMode, configure_proxy_retry, connect_warp,
    current_route, ensure_proxy, fresh_registration, probe_route, purge_free_identity, repair_warp_route,
    resolve_cli, restore_trusted_warp, restore_warp_route, unblock_trusted_warp, verify_route,
    wait_new_address, wait_new_address_any, warp_connected, warp_managed, warp_mode, wireguard_ready,
};
#[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
pub(crate) use worker::install_warp;

#[cfg(not(target_arch = "wasm32"))]
/// `NO_PROXY`/`no_proxy` entries that keep loopback direct while dropping any `*` wildcard, which
/// would otherwise make the bundled engine bypass the proxy entirely.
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
fn set_proxy_env(env: &mut BTreeMap<String, String>, proxy: String) {
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        env.insert(key.into(), proxy.clone());
    }
    env.insert("WAZI_PROXY".into(), proxy);
    // An inherited ALL_PROXY (or NO_PROXY=*) from another tool would route engine traffic
    // around the configured proxy. The router owns the proxy keys while routing is on.
    env.remove("ALL_PROXY");
    env.remove("all_proxy");
    let no_proxy = routed_no_proxy(env);
    env.insert("NO_PROXY".into(), no_proxy.clone());
    env.insert("no_proxy".into(), no_proxy);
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
fn clear_all_proxy_env(env: &mut BTreeMap<String, String>) {
    env.remove("WAZI_PROXY");
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "http_proxy",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        env.remove(key);
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Applies routing env vars to the engine service environment for the enabled backend. Called
/// from `sidecar::shell_env::apply_service_overrides` at engine spawn.
pub fn apply_env(env: &mut BTreeMap<String, String>) {
    let prefs = load_prefs();
    if !prefs.enabled {
        clear_router_env(env);
        return;
    }
    match prefs.backend {
        Backend::Warp => {
            if proxy_listening(prefs.port) {
                set_proxy_env(env, format!("http://127.0.0.1:{}", prefs.port));
            } else {
                clear_router_env(env);
            }
        }
        Backend::Proxy => match ProxySpec::parse(&prefs.proxy) {
            Ok(spec) if spec.is_http() => {
                if address_listening(&spec.host, spec.port) {
                    set_proxy_env(env, spec.url());
                } else {
                    clear_router_env(env);
                }
            }
            Ok(spec) if spec.is_socks() => match ensure_socks_proxy_bridge(&spec) {
                Ok(port) => set_proxy_env(env, format!("http://127.0.0.1:{port}")),
                Err(_) => clear_router_env(env),
            },
            _ => clear_router_env(env),
        },
        Backend::Tor => {
            if address_listening("127.0.0.1", prefs.tor_port) {
                match ensure_tor_bridge(prefs.tor_port) {
                    Ok(port) => set_proxy_env(env, format!("http://127.0.0.1:{port}")),
                    Err(_) => clear_router_env(env),
                }
            } else {
                clear_router_env(env);
            }
        }
        Backend::WireGuard => {
            // The system WireGuard tunnel carries all traffic; the engine goes direct with every
            // proxy variable removed so nothing bypasses the tunnel.
            if prefs.wg_tunnel.trim().is_empty() {
                clear_router_env(env);
            } else {
                clear_all_proxy_env(env);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct Report {
    backend: String,
    cli: Option<String>,
    version: String,
    mode: String,
    port: u16,
    connected: bool,
    managed: bool,
    /// WARP only: the local proxy port is accepting TCP connections.
    listening: bool,
    /// WARP only: proxy mode + connected + listening + a real trace through the proxy says warp=on.
    tunnel_ok: bool,
    /// WARP only: short tunnel health line (`OK` or `DOWN · reason`).
    tunnel: String,
    /// WARP only: the process listening on the proxy port, when it can be identified.
    port_owner: String,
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
    /// WireGuard tunnel ownership after the job: `(tunnel, started_by_wazi)`.
    wireguard: Option<(String, bool)>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, PartialEq, Eq)]
enum Job {
    Status,
    Rotate { auto: bool },
    Install,
    Repair,
    Enable,
    Deactivate { restore_trusted: u8, wireguard: Option<String> },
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

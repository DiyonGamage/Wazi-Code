//! Wazi egress router: routes the bundled engine through Cloudflare WARP, a user-supplied
//! HTTP(S)/SOCKS proxy, Tor (system SOCKS + control port), or a system WireGuard tunnel.
//! One backend is active at a time; routing is verified with a real Cloudflare trace probe
//! before it is turned on.

#[cfg(not(target_arch = "wasm32"))]
mod auto;
#[cfg(not(target_arch = "wasm32"))]
mod gateway_registry;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
mod rotate;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use gateway_registry::{
    drain_gateway_after_rotation, ensure_gateway, gateway_status, stop_gateway,
    swap_gateway_upstream, tor_upstream, warp_upstream,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rotate::{CurrentAction, Purge, RotationResult, current_action, rotate_proxy_pool, rotate_tor};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use wazi_egress::ledger::Ledger;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use wazi_egress::pool::{ProxyPool, new_session_token};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use wazi_egress::proxy::ProxySpec;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_dialog(s: &mut crate::App, tx: &mut rune::Tx) { native::open(s, tx); }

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
    /// Proxy Pool text: one HTTP(S)/SOCKS proxy URL (a static proxy), one URL per line, or a URL
    /// template containing `{session}` for sticky rotating exits. May contain credentials;
    /// never print it raw.
    pub(crate) proxy: String,
    /// Resolved active candidate for the Proxy backend (the selected list entry, or a template
    /// rendered with its generated session token). Persisted so the engine and the Reset usage
    /// worker keep using the same exit across relaunches. May contain credentials; never log it.
    pub(crate) proxy_active: String,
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
            proxy_active: String::new(),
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
    crate::dirs::data().map(|d| d.join("egress.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn legacy_v3_egress_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(base) = std::env::var_os("APPDATA").map(PathBuf::from) else { return out; };
    for name in ["ai.wazicode.desktop", "ai.wazicode.desktop.dev"] {
        let p = base.join(name).join("egress").join("egress.json");
        if p.is_file() { out.push(p); }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn load_legacy_v3_prefs() -> Option<Prefs> {
    for path in legacy_v3_egress_paths() {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        // v3 Electron schema: routing/autoRotate/active.transport/proxyUrl
        let mut prefs = Prefs::default();
        let mut mapped = false;
        if let Some(v) = value.get("routing").and_then(Value::as_bool) { prefs.enabled = v; mapped = true; }
        if let Some(v) = value.get("autoRotate").and_then(Value::as_bool) { prefs.auto = v; mapped = true; }
        if let Some(v) = value.get("backend").and_then(Value::as_str).and_then(Backend::from_key) { prefs.backend = v; mapped = true; }
        if let Some(v) = value.get("torPort").and_then(Value::as_u64) { if (1..=65535).contains(&v) { prefs.tor_port = v as u16; mapped = true; } }
        if let Some(v) = value.get("wireguardConfig").and_then(Value::as_str) { prefs.wg_config = v.to_owned(); mapped = true; }
        if let Some(active) = value.get("active").and_then(Value::as_object) {
            if let Some(t) = active.get("transport").and_then(Value::as_str) {
                prefs.backend = match t.to_ascii_lowercase().as_str() {
                    "cloudflare warp" | "warp" => Backend::Warp,
                    "wireguard" => Backend::WireGuard,
                    "tor" => Backend::Tor,
                    "proxy" => Backend::Proxy,
                    _ => prefs.backend,
                };
                mapped = true;
            }
            if let Some(proxy) = active.get("proxyUrl").and_then(Value::as_str) {
                // WARP uses local proxy url; keep as hint only when backend is proxy.
                if prefs.backend == Backend::Proxy { prefs.proxy = proxy.to_owned(); prefs.proxy_active = proxy.to_owned(); }
            }
        }
        if mapped { return Some(prefs); }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_prefs() -> Prefs {
    let mut prefs = Prefs::default();
    let Some(path) = prefs_path() else { return load_legacy_v3_prefs().unwrap_or(prefs); };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return load_legacy_v3_prefs().unwrap_or(prefs);
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return load_legacy_v3_prefs().unwrap_or(prefs);
    };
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
    if let Some(active) = value["proxyActive"].as_str() {
        prefs.proxy_active = active.to_owned();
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
        "proxyActive": prefs.proxy_active,
        "torPort": prefs.tor_port,
        "torPassword": prefs.tor_password,
        "wireguardConfig": prefs.wg_config,
        "wireguardTunnel": prefs.wg_tunnel,
        "wireguardStarted": prefs.wg_started,
    });
    let body = body.to_string();
    // Write a sibling temp file and rename it into place so a concurrent reader (the engine
    // environment builder, the Reset usage worker or the watchdog) never sees a partial file.
    static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(&path, body);
}

/// Path of the persistent egress-bucket/candidate ledger, beside `egress.json`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn ledger_path() -> Option<PathBuf> {
    prefs_path().map(|path| path.with_file_name("egress-ledger.json"))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_ledger() -> Ledger {
    ledger_path().map(|path| Ledger::load(&path)).unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn save_ledger(ledger: &Ledger) {
    if let Some(path) = ledger_path() {
        let _ = ledger.save(&path);
    }
}

/// Persists the promoted Proxy Pool candidate without touching any other pref.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_proxy_active(active: &str) {
    let mut prefs = load_prefs();
    if prefs.proxy_active != active {
        prefs.proxy_active = active.to_owned();
        save_prefs(&prefs);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Prefs {
    /// The Proxy Pool configured by the user (a single static proxy is a one-entry pool).
    pub(crate) fn pool(&self) -> Result<ProxyPool, String> {
        ProxyPool::parse(&self.proxy)
    }

    /// Whether this backend supports exit rotation: the Proxy Pool (several entries or a
    /// `{session}` template), Tor, and optionally Cloudflare WARP. A single static proxy and
    /// WireGuard are not rotated by Wazi.
    pub(crate) fn rotatable(&self) -> bool {
        match self.backend {
            Backend::Warp | Backend::Tor => true,
            Backend::Proxy => self.pool().map(|pool| pool.rotatable()).unwrap_or(false),
            Backend::WireGuard => false,
        }
    }

    /// Whether the in-app Egress router owns automatic rotation for this configuration. The
    /// Reset usage worker must not run its own automatic reset loop in that case.
    pub(crate) fn owns_auto_rotation(&self) -> bool {
        self.enabled && self.auto && self.rotatable()
    }

    /// The persisted active candidate when it still belongs to this pool.
    pub(crate) fn persisted_proxy_active(&self) -> Option<String> {
        let pool = self.pool().ok()?;
        let active = self.proxy_active.trim();
        pool.accepts(active).then(|| active.to_owned())
    }

    /// The active pool candidate: the persisted one when it still belongs to the pool, otherwise
    /// the first entry (templates get a fresh `{session}` token).
    pub(crate) fn active_proxy(&self) -> Result<String, String> {
        let pool = self.pool()?;
        let active = pool.initial(Some(self.proxy_active.as_str()), &new_session_token());
        if active.is_empty() {
            Err(
                "Enter a proxy URL, or one proxy per line / a URL template containing {session} for a rotating pool."
                    .into(),
            )
        } else {
            Ok(active)
        }
    }

    /// Like [`Self::active_proxy`], and persists the resolved candidate when it was missing or
    /// stale so a template's session token stays stable across engine spawns and relaunches.
    pub(crate) fn ensure_proxy_active(&mut self) -> Result<String, String> {
        let active = self.active_proxy()?;
        if self.proxy_active != active {
            self.proxy_active = active.clone();
            save_prefs(self);
        }
        Ok(active)
    }

}

#[cfg(not(target_arch = "wasm32"))]
fn redacted_proxy(url: &str) -> String {
    ProxySpec::parse(url)
        .map(|spec| spec.redacted())
        .unwrap_or_else(|_| "(invalid proxy URL)".to_owned())
}

/// Credential-safe label for the Proxy backend, describing the pool shape and the active
/// candidate when one is known.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn proxy_mode_label_for(prefs: &Prefs, active: Option<&str>) -> String {
    let Ok(pool) = prefs.pool() else { return "Proxy".into() };
    let shape = if pool.has_template() {
        "Proxy pool (sticky template)"
    } else if pool.len() > 1 {
        "Proxy pool"
    } else {
        "Proxy"
    };
    let chosen = active
        .map(str::trim)
        .filter(|candidate| pool.accepts(candidate))
        .map(str::to_owned)
        .or_else(|| prefs.persisted_proxy_active());
    match chosen {
        Some(candidate) => format!("{shape} · {}", redacted_proxy(&candidate)),
        None if pool.has_template() => format!("{shape} · new session"),
        None => format!("{shape} · {}", redacted_proxy(&pool.initial(None, ""))),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn proxy_mode_label(prefs: &Prefs) -> String {
    proxy_mode_label_for(prefs, None)
}

/// Tor's control protocol allows one NEWNYM every 10 seconds; quicker requests are ignored, so
/// requests are spaced out here instead of burning rotation attempts on a circuit that never
/// changed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tor_newnym(control_port: u16, password: &str) -> Result<(), String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    const MIN_INTERVAL: Duration = Duration::from_secs(10);
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if let Ok(mut guard) = LAST.lock() {
        if let Some(last) = *guard {
            let elapsed = last.elapsed();
            if elapsed < MIN_INTERVAL {
                std::thread::sleep(MIN_INTERVAL - elapsed);
            }
        }
        // Record the attempt before sending: Tor rate-limits requests, not successes.
        *guard = Some(Instant::now());
    }
    wazi_egress::tor::newnym(control_port, password)
}

/// Turns Egress routing on and records the WARP proxy port plus any trusted-network toggles Wazi
/// switched off for WARP. Used after a verified Reset usage in proxy mode so the relaunched app's
/// engine keeps using the rotated WARP address. Only the WARP backend is enabled here.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enable_routing_pref(port: u16, trusted_mask: u8) {
    let mut prefs = load_prefs();
    prefs.enabled = true;
    prefs.backend = Backend::Warp;
    prefs.port = port;
    prefs.trusted_restore |= trusted_mask;
    save_prefs(&prefs);
}

/// Turns Egress routing on for the backend already stored in `egress.json` after a verified
/// Reset usage on Tor or a Proxy Pool, without changing its configuration or active candidate.
/// Returns `true` when routing was off and is now on.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enable_routing_keep_backend() -> bool {
    let mut prefs = load_prefs();
    if prefs.enabled {
        return false;
    }
    prefs.enabled = true;
    save_prefs(&prefs);
    true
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

/// Shared WARP / route / identity helpers used by the Reset usage worker and the UI.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use worker::{
    Route, Trace, WARP_TUNNEL_GUIDANCE, WarpMode, configure_proxy_retry, connect_warp,
    current_route, ensure_proxy, fresh_registration, install_warp, probe_route, purge_free_identity,
    repair_warp_route, resolve_cli, restore_trusted_warp, restore_warp_route, tor_control_port,
    unblock_trusted_warp, verify_route, wait_new_address, warp_connected, warp_managed, warp_mode,
    wireguard_ready,
};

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
/// from `sidecar::shell_env::apply_service_overrides` at engine spawn. Every routed backend points
/// at the stable loopback gateway, so a later rotation only swaps the gateway's upstream and the
/// engine keeps one local proxy address.
pub fn apply_env(env: &mut BTreeMap<String, String>) {
    let mut prefs = load_prefs();
    if !prefs.enabled {
        clear_router_env(env);
        return;
    }
    match prefs.backend {
        Backend::Warp => {
            if proxy_listening(prefs.port) {
                match ensure_gateway(warp_upstream(prefs.port)) {
                    Ok(port) => set_proxy_env(env, format!("http://127.0.0.1:{port}")),
                    Err(_) => clear_router_env(env),
                }
            } else {
                clear_router_env(env);
            }
        }
        Backend::Proxy => {
            // Resolve and persist the active candidate before pointing the engine's gateway at it,
            // so a template pool's session token is the same in the engine and on disk.
            match prefs.ensure_proxy_active().and_then(|active| ProxySpec::parse(&active)) {
                Ok(spec) if address_listening(&spec.host, spec.port) => match ensure_gateway(spec) {
                    Ok(port) => set_proxy_env(env, format!("http://127.0.0.1:{port}")),
                    Err(_) => clear_router_env(env),
                },
                _ => clear_router_env(env),
            }
        }
        Backend::Tor => {
            if address_listening("127.0.0.1", prefs.tor_port) {
                match ensure_gateway(tor_upstream(prefs.tor_port)) {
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

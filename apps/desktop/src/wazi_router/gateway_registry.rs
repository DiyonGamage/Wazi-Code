//! Process-wide registry for the stable loopback egress gateway.
//!
//! The bundled engine is always pointed at one local gateway port (`HTTP_PROXY=http://127.0.0.1:
//! <port>`), so switching exits — a new WARP registration, a Tor circuit, or the next Proxy Pool
//! candidate — only swaps the gateway's upstream. The engine keeps its environment and is never
//! restarted for a rotation. Upstreams are always expressed as a [`ProxySpec`]: the WARP local
//! proxy and Tor are just loopback upstreams among others.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wazi_egress::gateway::Gateway;
use wazi_egress::proxy::{ProxyScheme, ProxySpec};

/// An old-generation connection idle for at least this long is closed after a rotation swap.
const DRAIN_IDLE_MS: u64 = 500;
/// How long a rotation waits for idle old-generation connections to close before reporting the
/// remaining active streams (which are allowed to finish on the previous exit).
const DRAIN_WAIT_MS: u64 = 2_500;
const DRAIN_POLL_MS: u64 = 40;

/// Upstream spec for Cloudflare WARP's local proxy listener on `127.0.0.1:port`.
pub(crate) fn warp_upstream(port: u16) -> ProxySpec {
    ProxySpec {
        scheme: ProxyScheme::Http,
        host: "127.0.0.1".into(),
        port,
        username: None,
        password: None,
    }
}

/// Upstream spec for the system Tor SOCKS listener on `127.0.0.1:port` (remote DNS resolution).
pub(crate) fn tor_upstream(port: u16) -> ProxySpec {
    ProxySpec {
        scheme: ProxyScheme::Socks5h,
        host: "127.0.0.1".into(),
        port,
        username: None,
        password: None,
    }
}

struct Entry {
    gateway: Arc<Gateway>,
    upstream: ProxySpec,
}

static GATEWAY: Mutex<Option<Entry>> = Mutex::new(None);

fn lock_registry() -> Result<std::sync::MutexGuard<'static, Option<Entry>>, String> {
    GATEWAY
        .lock()
        .map_err(|_| "The local egress gateway is unavailable.".to_owned())
}

fn start_entry(spec: ProxySpec) -> Result<Entry, String> {
    let gateway = Gateway::start()?;
    gateway.set_upstream(spec.clone());
    Ok(Entry { gateway: Arc::new(gateway), upstream: spec })
}

/// Ensures a running gateway exists with `spec` as its upstream and returns its stable port.
/// When the gateway is already running with the same upstream its port and generation are kept;
/// when the upstream differs it is swapped (new connections use the new upstream, existing ones
/// finish on the old one).
pub(crate) fn ensure_gateway(spec: ProxySpec) -> Result<u16, String> {
    let mut guard = lock_registry()?;
    if let Some(entry) = guard.as_mut()
        && entry.gateway.is_running()
    {
        if entry.upstream != spec {
            entry.gateway.set_upstream(spec.clone());
            entry.upstream = spec;
        }
        return Ok(entry.gateway.port());
    }
    *guard = None;
    let entry = start_entry(spec)?;
    let port = entry.gateway.port();
    *guard = Some(entry);
    Ok(port)
}

/// Sets `spec` as the gateway upstream and always bumps the route generation, even when the
/// upstream URL is unchanged. This is what a WARP re-registration and a Tor `NEWNYM` need: the
/// local upstream address stays `127.0.0.1:<port>` while the exit behind it changed, so existing
/// keep-alive connections must be treated as belonging to the old exit.
pub(crate) fn swap_gateway_upstream(spec: ProxySpec) -> Result<u16, String> {
    let mut guard = lock_registry()?;
    if let Some(entry) = guard.as_mut()
        && entry.gateway.is_running()
    {
        entry.gateway.set_upstream(spec.clone());
        entry.upstream = spec;
        return Ok(entry.gateway.port());
    }
    *guard = None;
    let entry = start_entry(spec)?;
    let port = entry.gateway.port();
    *guard = Some(entry);
    Ok(port)
}

/// After a rotation swap, closes idle old-generation connections and waits up to `wait_ms` for
/// busy ones to finish. Returns the number of old-generation connections still active when the
/// wait ran out (`0` when every old tunnel closed).
pub(crate) fn drain_gateway_after_rotation(wait_ms: u64) -> usize {
    let gateway = GATEWAY.lock().ok().and_then(|guard| guard.as_ref().map(|entry| Arc::clone(&entry.gateway)));
    let Some(gateway) = gateway else { return 0 };
    let wait = wait_ms.min(DRAIN_WAIT_MS);
    let deadline = Instant::now() + Duration::from_millis(wait);
    loop {
        gateway.drain_old(DRAIN_IDLE_MS);
        let remaining = gateway.old_connection_count();
        if remaining == 0 || Instant::now() >= deadline {
            return remaining;
        }
        std::thread::sleep(Duration::from_millis(DRAIN_POLL_MS));
    }
}

/// Stops the gateway listener and closes every tracked connection (routing turned off).
pub(crate) fn stop_gateway() {
    if let Ok(mut guard) = GATEWAY.lock()
        && let Some(entry) = guard.take()
    {
        entry.gateway.shutdown();
    }
}

/// Redacted snapshot of the gateway for diagnostics and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GatewayStatus {
    pub(crate) port: u16,
    pub(crate) upstream_redacted: String,
    pub(crate) generation: u64,
    pub(crate) connections: usize,
    pub(crate) old_connections: usize,
}

pub(crate) fn gateway_status() -> Option<GatewayStatus> {
    let guard = GATEWAY.lock().ok()?;
    let entry = guard.as_ref()?;
    if !entry.gateway.is_running() {
        return None;
    }
    Some(GatewayStatus {
        port: entry.gateway.port(),
        upstream_redacted: entry.gateway.upstream_redacted().unwrap_or_default(),
        generation: entry.gateway.generation(),
        connections: entry.gateway.connection_count(),
        old_connections: entry.gateway.old_connection_count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_reuses_one_port_and_bumps_generation_on_swap() {
        stop_gateway();
        let first = ensure_gateway(warp_upstream(40000)).unwrap();
        let again = ensure_gateway(warp_upstream(40000)).unwrap();
        assert_eq!(first, again);
        let status = gateway_status().unwrap();
        assert_eq!(status.generation, 1);
        assert_eq!(status.upstream_redacted, "http://127.0.0.1:40000");

        // Same local upstream URL after a WARP re-registration: a swap still bumps the generation.
        let swapped = swap_gateway_upstream(warp_upstream(40000)).unwrap();
        assert_eq!(swapped, first);
        assert_eq!(gateway_status().unwrap().generation, 2);

        // A different spec through ensure swaps once, not on every call.
        let tor_port = ensure_gateway(tor_upstream(9050)).unwrap();
        assert_eq!(tor_port, first);
        let status = gateway_status().unwrap();
        assert_eq!(status.generation, 3);
        assert_eq!(status.upstream_redacted, "socks5h://127.0.0.1:9050");
        assert_eq!(ensure_gateway(tor_upstream(9050)).unwrap(), first);
        assert_eq!(gateway_status().unwrap().generation, 3);

        assert_eq!(drain_gateway_after_rotation(50), 0);
        stop_gateway();
        assert!(gateway_status().is_none());
    }
}

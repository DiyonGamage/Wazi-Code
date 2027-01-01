//! A stable loopback HTTP proxy gateway whose upstream can be swapped without restarting the
//! bundled engine.
//!
//! The engine always points at one local gateway port (`HTTP_PROXY=http://127.0.0.1:<port>`).
//! Every upstream scheme the app supports is spoken here: plain `http`, TLS `https`, and
//! `socks5`/`socks5h` proxies. Rotating an exit swaps the gateway's upstream under a lock; new
//! connections pick up the new upstream while connections already open keep using the old one.
//! Old-generation connections that go idle are shut down by a reaper so a stale route is not
//! left carrying traffic. Credentials are only held in memory (in the active [`ProxySpec`]) and
//! are never logged: error replies are scrubbed of proxy URLs and passwords.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::proxy::{ProxyScheme, ProxySpec};

const MAX_HEAD: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// How long an old-generation connection must be idle before it is closed after an upstream swap.
const DRAIN_IDLE_MS: u64 = 100;
/// How often the reaper looks for idle old-generation connections.
const REAPER_INTERVAL_MS: u64 = 100;
const TLS_PUMP_IDLE_MS: u64 = 1;
const PUMP_BUFFER: usize = 64 * 1024;
/// Per-direction relay buffer for plain tunnels. 64 KiB (matching `PUMP_BUFFER`) keeps long
/// streams to a fraction of the syscalls a 16 KiB loop makes on Windows.
const COPY_BUFFER: usize = 64 * 1024;

struct RouteState {
    generation: u64,
    upstream: Option<ProxySpec>,
}

struct ConnHandle {
    generation: u64,
    last_activity: Arc<AtomicU64>,
    client: TcpStream,
    remote: Mutex<Option<TcpStream>>,
}

impl ConnHandle {
    fn shutdown(&self) {
        let _ = self.client.shutdown(Shutdown::Both);
        if let Ok(remote) = self.remote.lock()
            && let Some(remote) = remote.as_ref()
        {
            let _ = remote.shutdown(Shutdown::Both);
        }
    }
}

struct State {
    route: Mutex<RouteState>,
    conns: Mutex<HashMap<u64, ConnHandle>>,
    next_id: AtomicU64,
}

impl State {
    fn lock_route(&self) -> std::sync::MutexGuard<'_, RouteState> {
        self.route.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_conns(&self) -> std::sync::MutexGuard<'_, HashMap<u64, ConnHandle>> {
        self.conns.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn current_generation(&self) -> u64 {
        self.lock_route().generation
    }

    /// Attaches a shutdown handle for the remote socket of a connection. Returns `false` when the
    /// connection was already reaped (for example while it was still connecting), in which case
    /// the caller must abort and drop the remote socket.
    fn attach_remote(&self, id: u64, remote: TcpStream) -> bool {
        let conns = self.lock_conns();
        let Some(handle) = conns.get(&id) else { return false };
        *handle.remote.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(remote);
        true
    }
}

/// Handle to a running loopback gateway. Dropping it stops the listener and closes every tunnel.
pub struct Gateway {
    port: u16,
    local: SocketAddr,
    state: Arc<State>,
    stop: Arc<AtomicBool>,
}

impl Gateway {
    /// Starts a gateway on an ephemeral `127.0.0.1` port with no upstream selected yet.
    pub fn start() -> Result<Self, String> {
        Self::start_with(DRAIN_IDLE_MS, REAPER_INTERVAL_MS)
    }

    fn start_with(idle_ms: u64, reaper_ms: u64) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|err| format!("could not open the local egress gateway port: {err}"))?;
        let local = listener
            .local_addr()
            .map_err(|err| format!("could not read the local egress gateway address: {err}"))?;
        // The accept thread blocks in `accept` (no idle polling): new tunnels are picked up the
        // moment they arrive, and `shutdown` wakes the thread with one loopback connection.
        let state = Arc::new(State {
            route: Mutex::new(RouteState { generation: 0, upstream: None }),
            conns: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let accept_stop = Arc::clone(&stop);
        let accept_state = Arc::clone(&state);
        thread::Builder::new()
            .name("wazi-egress-gateway".into())
            .spawn(move || {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if accept_stop.load(Ordering::Acquire) {
                                break;
                            }
                            // On Windows an accepted socket can inherit the listener's non-blocking
                            // mode; switch the connection back to blocking I/O.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let (generation, upstream) = {
                                let route = accept_state.lock_route();
                                (route.generation, route.upstream.clone())
                            };
                            let state = Arc::clone(&accept_state);
                            let _ = thread::Builder::new()
                                .name("wazi-egress-gateway-conn".into())
                                .spawn(move || {
                                    let _ = handle_client(stream, state, generation, upstream);
                                });
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            if accept_stop.load(Ordering::Acquire) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            })
            .map_err(|err| format!("could not start the local egress gateway thread: {err}"))?;

        let reaper_stop = Arc::clone(&stop);
        let reaper_state = Arc::clone(&state);
        thread::Builder::new()
            .name("wazi-egress-gateway-reaper".into())
            .spawn(move || {
                while !reaper_stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(reaper_ms));
                    reap_old(&reaper_state, idle_ms);
                }
            })
            .map_err(|err| format!("could not start the local egress gateway reaper: {err}"))?;

        Ok(Self { port: local.port(), local, state, stop })
    }

    /// The loopback port the gateway listens on. The engine env points here and never changes
    /// when the upstream is swapped.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }

    /// The current route generation. Starts at 0; each upstream swap increments it.
    pub fn generation(&self) -> u64 {
        self.state.current_generation()
    }

    /// The active upstream with credentials redacted, if one is set.
    pub fn upstream_redacted(&self) -> Option<String> {
        self.state.lock_route().upstream.as_ref().map(ProxySpec::redacted)
    }

    /// Makes `spec` the upstream for new connections and returns the new generation. Existing
    /// connections keep their previous upstream and generation until they go idle.
    pub fn set_upstream(&self, spec: ProxySpec) -> u64 {
        let generation = {
            let mut route = self.state.lock_route();
            route.generation = route.generation.saturating_add(1);
            route.upstream = Some(spec);
            route.generation
        };
        reap_old(&self.state, DRAIN_IDLE_MS);
        generation
    }

    /// Clears the upstream so new connections are refused with 503. Old connections stay until
    /// they go idle or the gateway is shut down.
    pub fn clear_upstream(&self) -> u64 {
        let mut route = self.state.lock_route();
        route.generation = route.generation.saturating_add(1);
        route.upstream = None;
        route.generation
    }

    /// Closes idle connections that belong to an older generation and returns how many were
    /// closed.
    pub fn drain_old(&self, idle_ms: u64) -> usize {
        reap_old(&self.state, idle_ms)
    }

    /// Number of connections that were opened on a generation other than the current one.
    pub fn old_connection_count(&self) -> usize {
        let current = self.state.current_generation();
        let conns = self.state.lock_conns();
        conns.values().filter(|handle| handle.generation != current).count()
    }

    /// Total number of live tracked connections.
    pub fn connection_count(&self) -> usize {
        self.state.lock_conns().len()
    }

    /// Stops the listener and immediately closes all connections (used when routing is turned
    /// off).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        // Wake the accept thread blocked in `accept`: it sees the stop flag on the next loop
        // check, drops this connection unread and exits (closing the listener).
        let _ = TcpStream::connect_timeout(&self.local, Duration::from_millis(250));
        {
            let mut route = self.state.lock_route();
            route.generation = route.generation.saturating_add(1);
            route.upstream = None;
        }
        let handles: Vec<ConnHandle> = {
            let mut conns = self.state.lock_conns();
            conns.drain().map(|(_, handle)| handle).collect()
        };
        for handle in handles {
            handle.shutdown();
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reap_old(state: &State, idle_ms: u64) -> usize {
    let current = state.current_generation();
    let now = now_ms();
    let removed: Vec<ConnHandle> = {
        let mut conns = state.lock_conns();
        let ids: Vec<u64> = conns
            .iter()
            .filter(|(_, handle)| {
                handle.generation != current
                    && now.saturating_sub(handle.last_activity.load(Ordering::Relaxed)) >= idle_ms
            })
            .map(|(id, _)| *id)
            .collect();
        ids.into_iter().filter_map(|id| conns.remove(&id)).collect()
    };
    let count = removed.len();
    for handle in removed {
        handle.shutdown();
    }
    count
}

/// Removes the connection from the registry when the handler returns for any reason.
struct ConnGuard<'a> {
    state: &'a State,
    id: u64,
}

impl Drop for ConnGuard<'_> {
    fn drop(&mut self) {
        self.state.lock_conns().remove(&self.id);
    }
}

fn touch(activity: &AtomicU64) {
    activity.store(now_ms(), Ordering::Relaxed);
}

#[allow(clippy::disallowed_methods)] // zero-dep helper crate; uses std wall clock without depending on opencode-platform/kernel
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

type HeadResult = Result<Option<(Vec<u8>, Vec<u8>)>, String>;

/// An upstream socket, optionally wrapped in TLS (for `https://` HTTP proxies).
enum Remote {
    Plain(TcpStream),
    Tls { conn: Box<rustls::ClientConnection>, tcp: TcpStream },
}

impl Remote {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Remote::Plain(tcp) => tcp.write_all(data),
            Remote::Tls { conn, tcp } => tls_write_all(conn, tcp, data),
        }
    }

    fn shutdown_clone(&self) -> Option<TcpStream> {
        match self {
            Remote::Plain(tcp) => tcp.try_clone().ok(),
            Remote::Tls { tcp, .. } => tcp.try_clone().ok(),
        }
    }

    fn read_head(&mut self) -> HeadResult {
        match self {
            Remote::Plain(tcp) => read_head(tcp)
                .map_err(|err| format!("the upstream proxy connection failed while reading its reply: {err}")),
            Remote::Tls { conn, tcp } => tls_read_head(conn, tcp),
        }
    }
}

/// An open path to the destination: either a plain remote socket or a TLS tunnel to the upstream
/// proxy, plus any remote bytes that arrived right after the response head.
struct Tunnel {
    remote: Remote,
    preloaded: Vec<u8>,
}

fn handle_client(
    mut client: TcpStream,
    state: Arc<State>,
    generation: u64,
    upstream: Option<ProxySpec>,
) -> io::Result<()> {
    let _ = client.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = client.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
    let conn_id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let activity = Arc::new(AtomicU64::new(now_ms()));
    let Ok(client_shutdown) = client.try_clone() else { return Ok(()) };
    state.lock_conns().insert(
        conn_id,
        ConnHandle {
            generation,
            last_activity: Arc::clone(&activity),
            client: client_shutdown,
            remote: Mutex::new(None),
        },
    );
    let _guard = ConnGuard { state: &state, id: conn_id };

    let Some((head, rest)) = read_head(&mut client)? else { return Ok(()) };
    let Some(upstream) = upstream else {
        // Read the request head before replying so Windows does not send TCP RST over unread
        // request bytes and drop the 503 before the client can read it.
        let _ = write_error(&mut client, 503, "Service Unavailable", "no egress route is active");
        let _ = client.shutdown(Shutdown::Write);
        return Ok(());
    };
    let head_text = String::from_utf8_lossy(&head);
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("HTTP/1.1");
    if method.is_empty() || target.is_empty() {
        return write_error(&mut client, 400, "Bad Request", "malformed proxy request");
    }
    let mut filtered = String::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let name = line.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "proxy-connection" | "proxy-authorization" | "proxy-authenticate" | "connection" | "keep-alive"
        ) {
            continue;
        }
        filtered.push_str(line);
        filtered.push_str("\r\n");
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_host_port(target, 443) else {
            return write_error(&mut client, 400, "Bad Request", "CONNECT target must be host:port");
        };
        let tunnel = match open_connect_tunnel(&upstream, &host, port) {
            Ok(tunnel) => tunnel,
            Err(reason) => return write_error(&mut client, 502, "Bad Gateway", &reason),
        };
        let Some(clone) = tunnel.remote.shutdown_clone() else {
            return write_error(&mut client, 502, "Bad Gateway", "the upstream connection could not be tracked");
        };
        if !state.attach_remote(conn_id, clone) {
            return Ok(());
        }
        let _ = client.set_read_timeout(None);
        let _ = client.set_write_timeout(None);
        client.write_all(b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: wazi-egress-gateway\r\n\r\n")?;
        relay(client, tunnel, rest, &activity);
        return Ok(());
    }

    let Some((host, port, origin)) = parse_absolute_uri(target) else {
        return write_error(
            &mut client,
            400,
            "Bad Request",
            "plain HTTP proxy requests must use an absolute http:// URL",
        );
    };
    let mut tunnel = match open_http_request(&upstream, &host, port) {
        Ok(tunnel) => tunnel,
        Err(reason) => return write_error(&mut client, 502, "Bad Gateway", &reason),
    };
    let request = if upstream.is_socks() {
        format!("{method} {origin} {version}\r\n{filtered}Connection: close\r\n\r\n")
    } else {
        let absolute = absolute_http_url(&host, port, &origin);
        let auth = proxy_auth_header(&upstream)
            .map(|value| format!("Proxy-Authorization: {value}\r\n"))
            .unwrap_or_default();
        format!("{method} {absolute} {version}\r\n{filtered}{auth}Connection: close\r\n\r\n")
    };
    if let Err(err) = tunnel.remote.write_all(request.as_bytes()).and_then(|()| tunnel.remote.write_all(&rest)) {
        return write_error(&mut client, 502, "Bad Gateway", &format!("could not send the request upstream: {err}"));
    }
    let Some(clone) = tunnel.remote.shutdown_clone() else {
        return write_error(&mut client, 502, "Bad Gateway", "the upstream connection could not be tracked");
    };
    if !state.attach_remote(conn_id, clone) {
        return Ok(());
    }
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    relay(client, tunnel, Vec::new(), &activity);
    Ok(())
}

fn open_connect_tunnel(upstream: &ProxySpec, host: &str, port: u16) -> Result<Tunnel, String> {
    if upstream.is_socks() {
        return Ok(Tunnel { remote: Remote::Plain(socks_connect(upstream, host, port)?), preloaded: Vec::new() });
    }
    let mut remote = open_proxy_transport(upstream)?;
    let authority = format_authority(host, port);
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(value) = proxy_auth_header(upstream) {
        request.push_str(&format!("Proxy-Authorization: {value}\r\n"));
    }
    request.push_str("Proxy-Connection: keep-alive\r\n\r\n");
    remote
        .write_all(request.as_bytes())
        .map_err(|err| format!("the upstream HTTP proxy connection failed while sending CONNECT: {err}"))?;
    let Some((head, rest)) = remote.read_head()? else {
        return Err("the upstream HTTP proxy closed the connection before answering CONNECT".into());
    };
    let status_line = String::from_utf8_lossy(&head);
    let status_line = status_line.lines().next().unwrap_or("");
    let code = parse_status_code(status_line)
        .ok_or_else(|| "the upstream HTTP proxy sent a malformed reply to CONNECT".to_owned())?;
    if code != 200 {
        return Err(format!(
            "the upstream HTTP proxy refused CONNECT (HTTP {code}{})",
            canonical_status_reason(code)
        ));
    }
    Ok(Tunnel { remote, preloaded: rest })
}

fn open_http_request(upstream: &ProxySpec, host: &str, port: u16) -> Result<Tunnel, String> {
    if upstream.is_socks() {
        return Ok(Tunnel { remote: Remote::Plain(socks_connect(upstream, host, port)?), preloaded: Vec::new() });
    }
    Ok(Tunnel { remote: open_proxy_transport(upstream)?, preloaded: Vec::new() })
}

fn open_proxy_transport(spec: &ProxySpec) -> Result<Remote, String> {
    let tcp = connect_tcp(&spec.host, spec.port)?;
    let _ = tcp.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = tcp.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
    match spec.scheme {
        ProxyScheme::Http => Ok(Remote::Plain(tcp)),
        ProxyScheme::Https => {
            let (conn, tcp) = tls_handshake(tcp, &spec.host)?;
            Ok(Remote::Tls { conn: Box::new(conn), tcp })
        }
        ProxyScheme::Socks5 | ProxyScheme::Socks5h => {
            Err("internal error: a SOCKS proxy is not an HTTP transport".into())
        }
    }
}

fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("could not resolve proxy host '{host}': {err}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("proxy host '{host}' did not resolve to an address"));
    }
    let mut last_error = String::new();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => last_error = format!("{addr}: {err}"),
        }
    }
    Err(format!("could not connect to the proxy at {host}:{port} ({last_error})"))
}

fn format_authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn absolute_http_url(host: &str, port: u16, origin: &str) -> String {
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };
    if port == 80 {
        format!("http://{host}{origin}")
    } else {
        format!("http://{host}:{port}{origin}")
    }
}

fn proxy_auth_header(spec: &ProxySpec) -> Option<String> {
    let username = spec.username.as_deref()?;
    let raw = format!("{username}:{}", spec.password.as_deref().unwrap_or(""));
    Some(format!("Basic {}", base64_encode(raw.as_bytes())))
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = u32::from(chunk[0]);
        let b = u32::from(*chunk.get(1).unwrap_or(&0));
        let c = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (a << 16) | (b << 8) | c;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

fn parse_status_code(status_line: &str) -> Option<u16> {
    let mut parts = status_line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    let code: u16 = parts.next()?.parse().ok()?;
    (100..=599).contains(&code).then_some(code)
}

fn canonical_status_reason(code: u16) -> &'static str {
    match code {
        400 => " Bad Request",
        403 => " Forbidden",
        404 => " Not Found",
        405 => " Method Not Allowed",
        407 => " Proxy Authentication Required",
        429 => " Too Many Requests",
        500 => " Internal Server Error",
        502 => " Bad Gateway",
        503 => " Service Unavailable",
        504 => " Gateway Timeout",
        _ => "",
    }
}

fn tls_handshake(mut tcp: TcpStream, host: &str) -> Result<(rustls::ClientConnection, TcpStream), String> {
    let config = net_trust::rustls_client_config()
        .ok_or_else(|| "TLS support is not available in this build".to_owned())?;
    let server_name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| format!("'{host}' is not a valid TLS server name for the HTTPS proxy"))?;
    let mut conn = rustls::ClientConnection::new(config, server_name)
        .map_err(|err| format!("could not start TLS for the HTTPS proxy at {host}: {err}"))?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    while conn.is_handshaking() {
        if Instant::now() >= deadline {
            return Err(format!("the TLS handshake with the HTTPS proxy at {host} timed out"));
        }
        conn.complete_io(&mut tcp)
            .map_err(|err| format!("the TLS handshake with the HTTPS proxy at {host} failed: {err}"))?;
    }
    Ok((conn, tcp))
}

/// Blocking read from a TLS connection. Returns `Ok(0)` only for a clean close (or truncated
/// stream surfaced as an error by rustls).
fn tls_read(conn: &mut rustls::ClientConnection, tcp: &mut TcpStream, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match conn.reader().read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => return Err(err),
        }
        if !conn.wants_read() {
            return Ok(0);
        }
        let n = conn.read_tls(tcp)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTPS proxy closed the TLS connection unexpectedly",
            ));
        }
        conn.process_new_packets()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    }
}

fn tls_write_all(
    conn: &mut rustls::ClientConnection,
    tcp: &mut TcpStream,
    mut data: &[u8],
) -> io::Result<()> {
    while !data.is_empty() {
        let written = conn.writer().write(data)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "the TLS writer accepted no data"));
        }
        data = &data[written..];
        tls_flush_blocking(conn, tcp)?;
    }
    tls_flush_blocking(conn, tcp)
}

fn tls_flush_blocking(conn: &mut rustls::ClientConnection, tcp: &mut TcpStream) -> io::Result<()> {
    while conn.wants_write() {
        let written = conn.write_tls(tcp)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "the TLS socket accepted no data"));
        }
    }
    tcp.flush()
}

fn tls_read_head(
    conn: &mut rustls::ClientConnection,
    tcp: &mut TcpStream,
) -> HeadResult {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Ok(Some((buf, rest)));
        }
        if buf.len() > MAX_HEAD {
            return Err("the upstream proxy response head is too large".into());
        }
        match tls_read(conn, tcp, &mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) => {
                return Err(format!("the HTTPS proxy connection failed while reading its reply: {err}"));
            }
        }
    }
}

fn relay(client: TcpStream, tunnel: Tunnel, client_preloaded: Vec<u8>, activity: &Arc<AtomicU64>) {
    match tunnel.remote {
        Remote::Plain(remote) => relay_plain(client, remote, tunnel.preloaded, client_preloaded, activity),
        Remote::Tls { conn, tcp } => relay_tls(client, *conn, tcp, tunnel.preloaded, client_preloaded, activity),
    }
}

fn relay_plain(
    client: TcpStream,
    remote: TcpStream,
    remote_preloaded: Vec<u8>,
    client_preloaded: Vec<u8>,
    activity: &Arc<AtomicU64>,
) {
    let _ = client.set_nodelay(true);
    let _ = remote.set_nodelay(true);
    let _ = client.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = client.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = remote.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = remote.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    if !remote_preloaded.is_empty() {
        let Ok(mut client_write) = client.try_clone() else { return };
        if client_write.write_all(&remote_preloaded).is_err() {
            return;
        }
        touch(activity);
    }
    if !client_preloaded.is_empty() {
        let Ok(mut remote_write) = remote.try_clone() else { return };
        if remote_write.write_all(&client_preloaded).is_err() {
            return;
        }
        touch(activity);
    }
    let (Ok(mut client_read), Ok(mut remote_write), Ok(mut client_write), Ok(mut remote_read)) =
        (client.try_clone(), remote.try_clone(), client.try_clone(), remote.try_clone())
    else {
        return;
    };
    let up_activity = Arc::clone(activity);
    let up = thread::Builder::new()
        .name("wazi-egress-gateway-up".into())
        .spawn(move || {
            copy_loop(&mut client_read, &mut remote_write, &up_activity);
            let _ = remote_write.shutdown(Shutdown::Write);
        });
    copy_loop(&mut remote_read, &mut client_write, activity);
    let _ = client_write.shutdown(Shutdown::Write);
    // Unblock the other direction so the tunnel thread can always finish.
    let _ = client.shutdown(Shutdown::Both);
    let _ = remote.shutdown(Shutdown::Both);
    if let Ok(handle) = up {
        let _ = handle.join();
    }
}

fn copy_loop(reader: &mut TcpStream, writer: &mut TcpStream, activity: &AtomicU64) {
    let mut buf = [0u8; COPY_BUFFER];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if writer.write_all(&buf[..n]).is_err() {
                    break;
                }
                touch(activity);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

enum Pump {
    Progress,
    Blocked,
    Broken,
}

fn flush_tls_nonblocking(conn: &mut rustls::ClientConnection, tcp: &mut TcpStream) -> Pump {
    let mut progress = false;
    while conn.wants_write() {
        match conn.write_tls(tcp) {
            Ok(0) => return Pump::Broken,
            Ok(_) => progress = true,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                return if progress { Pump::Progress } else { Pump::Blocked };
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Pump::Broken,
        }
    }
    if progress { Pump::Progress } else { Pump::Blocked }
}

/// Relays a connection whose remote side is a TLS stream to an HTTPS proxy. Both sockets are
/// driven from one non-blocking pump loop so reads and writes never deadlock on the TLS state,
/// and every successful read or write refreshes the connection's activity timestamp.
fn relay_tls(
    mut client: TcpStream,
    mut conn: rustls::ClientConnection,
    mut tcp: TcpStream,
    remote_preloaded: Vec<u8>,
    client_preloaded: Vec<u8>,
    activity: &Arc<AtomicU64>,
) {
    let _ = client.set_nodelay(true);
    let _ = tcp.set_nodelay(true);
    let _ = client.set_nonblocking(true);
    let _ = tcp.set_nonblocking(true);
    let mut to_client: VecDeque<u8> = VecDeque::from(remote_preloaded);
    let mut client_buf: Vec<u8> = client_preloaded;
    if !client_buf.is_empty() {
        touch(activity);
    }
    let mut client_eof = false;
    let mut client_broken = false;
    let mut remote_eof = false;
    let mut remote_closed = false;
    let mut close_sent = false;
    let mut tls_broken = false;
    let mut chunk = vec![0u8; 32 * 1024];
    let started = Instant::now();
    let mut last_activity = started;

    while !client_broken && !tls_broken {
        let mut progressed = false;

        // Client -> plaintext buffer.
        while !client_eof && client_buf.len() < PUMP_BUFFER {
            match client.read(&mut chunk) {
                Ok(0) => {
                    client_eof = true;
                    break;
                }
                Ok(n) => {
                    client_buf.extend_from_slice(&chunk[..n]);
                    touch(activity);
                    last_activity = Instant::now();
                    progressed = true;
                    if client_buf.len() >= PUMP_BUFFER {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    client_broken = true;
                    break;
                }
            }
        }

        // Flush pending TLS records before accepting more plaintext.
        if conn.wants_write() {
            match flush_tls_nonblocking(&mut conn, &mut tcp) {
                Pump::Progress => {
                    touch(activity);
                    last_activity = Instant::now();
                    progressed = true;
                }
                Pump::Blocked => {}
                Pump::Broken => tls_broken = true,
            }
        }

        // Feed plaintext into the TLS writer when it is not backed up.
        if !tls_broken && !remote_closed && !client_buf.is_empty() && !conn.wants_write() {
            match conn.writer().write(&client_buf) {
                Ok(0) => tls_broken = true,
                Ok(n) => {
                    client_buf.drain(..n);
                    touch(activity);
                    last_activity = Instant::now();
                    progressed = true;
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => tls_broken = true,
            }
        }

        // Half-close: once the client's plaintext has been handed to TLS, send close_notify.
        if client_eof && client_buf.is_empty() && !close_sent && !tls_broken && !remote_closed {
            conn.send_close_notify();
            close_sent = true;
        }
        if !tls_broken && conn.wants_write() {
            match flush_tls_nonblocking(&mut conn, &mut tcp) {
                Pump::Progress => {
                    touch(activity);
                    last_activity = Instant::now();
                    progressed = true;
                }
                Pump::Blocked => {}
                Pump::Broken => tls_broken = true,
            }
        }

        // TLS ciphertext -> plaintext -> buffer for the client.
        if !tls_broken && !remote_closed {
            loop {
                if to_client.len() >= PUMP_BUFFER {
                    break;
                }
                match conn.reader().read(&mut chunk) {
                    Ok(0) => {
                        remote_closed = true;
                        break;
                    }
                    Ok(n) => {
                        to_client.extend(&chunk[..n]);
                        touch(activity);
                        last_activity = Instant::now();
                        progressed = true;
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        tls_broken = true;
                        break;
                    }
                }
            }
            if !tls_broken && !remote_closed && !remote_eof && conn.wants_read() && to_client.len() < PUMP_BUFFER {
                match conn.read_tls(&mut tcp) {
                    Ok(0) => remote_eof = true,
                    Ok(_) => {
                        touch(activity);
                        last_activity = Instant::now();
                        progressed = true;
                        if conn.process_new_packets().is_err() {
                            tls_broken = true;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => tls_broken = true,
                }
            }
        }

        // Plaintext buffer -> client.
        while !to_client.is_empty() && !client_broken {
            to_client.make_contiguous();
            let front = to_client.as_slices().0;
            match client.write(front) {
                Ok(0) => {
                    client_broken = true;
                    break;
                }
                Ok(n) => {
                    to_client.drain(..n);
                    touch(activity);
                    last_activity = Instant::now();
                    progressed = true;
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    client_broken = true;
                    break;
                }
            }
        }

        if (remote_closed || remote_eof) && to_client.is_empty() {
            break;
        }
        if !progressed {
            if last_activity.elapsed() >= RELAY_IDLE_TIMEOUT {
                break;
            }
            thread::sleep(Duration::from_millis(TLS_PUMP_IDLE_MS));
        }
    }
    let _ = client.shutdown(Shutdown::Both);
    let _ = tcp.shutdown(Shutdown::Both);
}

/// Reads the request/response head (up to and excluding `\r\n\r\n`) plus any bytes already
/// buffered after it. Returns `None` when the peer closed before sending a complete head.
fn read_head(stream: &mut TcpStream) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Ok(Some((buf, rest)));
        }
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "message head too large"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

fn write_error(client: &mut TcpStream, code: u16, reason: &str, message: &str) -> io::Result<()> {
    let clean: String = message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim();
    // Never let a proxy URL or a password reach the client through an error message.
    if clean.contains("://") || clean.contains('@') {
        let generic = "the upstream proxy could not carry this request";
        return write_plain_error(client, code, reason, generic);
    }
    write_plain_error(client, code, reason, clean)
}

fn write_plain_error(client: &mut TcpStream, code: u16, reason: &str, clean: &str) -> io::Result<()> {
    let _ = client.set_write_timeout(Some(Duration::from_secs(5)));
    write!(
        client,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{clean}",
        clean.len()
    )?;
    client.flush()
}

// ---- SOCKS5 upstream (RFC 1928 + RFC 1929) ----

fn read_exact(stream: &mut TcpStream, want: usize, what: &str) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; want];
    stream
        .read_exact(&mut buf)
        .map_err(|err| format!("the SOCKS5 proxy failed while {what}: {err}"))?;
    Ok(buf)
}

/// Opens a TCP connection to `host:port` through a SOCKS5 upstream proxy. Hostnames are sent to
/// the proxy so DNS resolution happens on the proxy side.
fn socks_connect(upstream: &ProxySpec, host: &str, port: u16) -> Result<TcpStream, String> {
    let mut stream = connect_tcp(&upstream.host, upstream.port)?;
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let offer_userpass = upstream.username.is_some();
    let mut greeting = vec![0x05u8];
    if offer_userpass {
        greeting.extend_from_slice(&[0x02, 0x00, 0x02]);
    } else {
        greeting.extend_from_slice(&[0x01, 0x00]);
    }
    stream
        .write_all(&greeting)
        .map_err(|err| format!("the SOCKS5 proxy failed during greeting: {err}"))?;
    let choice = read_exact(&mut stream, 2, "reading the authentication choice")?;
    if choice[0] != 0x05 {
        return Err(format!("the upstream proxy at {}:{} did not answer as SOCKS5", upstream.host, upstream.port));
    }
    match choice[1] {
        0x00 => {}
        0x02 if offer_userpass => {
            let username = upstream.username.clone().unwrap_or_default();
            let password = upstream.password.clone().unwrap_or_default();
            if username.len() > 255 || password.len() > 255 {
                return Err("the SOCKS5 username or password is longer than 255 bytes".into());
            }
            let mut auth = Vec::with_capacity(3 + username.len() + password.len());
            auth.push(0x01);
            auth.push(username.len() as u8);
            auth.extend_from_slice(username.as_bytes());
            auth.push(password.len() as u8);
            auth.extend_from_slice(password.as_bytes());
            stream
                .write_all(&auth)
                .map_err(|err| format!("the SOCKS5 proxy failed during authentication: {err}"))?;
            let reply = read_exact(&mut stream, 2, "reading the authentication result")?;
            if reply[1] != 0x00 {
                return Err("the SOCKS5 proxy rejected the username or password".into());
            }
        }
        0xff => return Err("the SOCKS5 proxy rejected all offered authentication methods".into()),
        other => return Err(format!("the SOCKS5 proxy chose unsupported authentication method {other:#x}")),
    }

    let mut request = vec![0x05u8, 0x01, 0x00];
    if let Ok(ipv4) = host.parse::<Ipv4Addr>() {
        request.push(0x01);
        request.extend_from_slice(&ipv4.octets());
    } else if let Ok(ipv6) = host.parse::<Ipv6Addr>() {
        request.push(0x04);
        request.extend_from_slice(&ipv6.octets());
    } else {
        if host.len() > 255 {
            return Err("the destination hostname is longer than 255 bytes".into());
        }
        request.push(0x03);
        request.push(host.len() as u8);
        request.extend_from_slice(host.as_bytes());
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream
        .write_all(&request)
        .map_err(|err| format!("the SOCKS5 proxy failed while requesting the connection: {err}"))?;
    let reply = read_exact(&mut stream, 4, "reading the connection reply")?;
    if reply[0] != 0x05 {
        return Err(format!("the SOCKS5 proxy sent an unexpected reply version {:#x}", reply[0]));
    }
    if reply[1] != 0x00 {
        return Err(format!(
            "the SOCKS5 proxy could not connect to {host}:{port} ({})",
            socks_reply_reason(reply[1])
        ));
    }
    let skip = match reply[3] {
        0x01 => 4 + 2,
        0x04 => 16 + 2,
        0x03 => {
            let len = read_exact(&mut stream, 1, "reading the bound address length")?[0] as usize;
            len + 2
        }
        other => return Err(format!("the SOCKS5 proxy replied with unknown address type {other:#x}")),
    };
    let _ = read_exact(&mut stream, skip, "reading the bound address")?;
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn socks_reply_reason(code: u8) -> &'static str {
    match code {
        0x01 => "general failure",
        0x02 => "connection not allowed by ruleset",
        0x03 => "network unreachable",
        0x04 => "host unreachable",
        0x05 => "connection refused",
        0x06 => "TTL expired",
        0x07 => "command not supported",
        0x08 => "address type not supported",
        _ => "unknown error",
    }
}

fn parse_host_port(text: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = text.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        if host.is_empty() {
            return None;
        }
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else {
            after.strip_prefix(':')?.parse().ok().filter(|p: &u16| *p != 0)?
        };
        return Some((host.to_owned(), port));
    }
    match text.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') => {
            let port = port.parse().ok().filter(|p: &u16| *p != 0)?;
            Some((host.to_owned(), port))
        }
        Some(_) => None,
        None if !text.is_empty() => Some((text.to_owned(), default_port)),
        None => None,
    }
}

/// Splits an absolute `http://host[:port]/path?query` request target into host, port and the
/// origin-form path (`/path?query`).
fn parse_absolute_uri(target: &str) -> Option<(String, u16, String)> {
    let rest = target.strip_prefix("http://").or_else(|| target.strip_prefix("HTTP://"))?;
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..split];
    let tail = &rest[split..];
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = parse_host_port(authority, 80)?;
    let origin = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    Some((host, port, origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    // ---- Mock SOCKS5 upstream ----

    #[derive(Clone, Copy)]
    enum SocksAuth {
        None,
        UserPass,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct SocksRecord {
        target: String,
        auth: String,
        echo: Vec<u8>,
    }

    struct MockSocks {
        port: u16,
        records: Arc<StdMutex<Vec<SocksRecord>>>,
        stop: Arc<AtomicBool>,
    }

    impl MockSocks {
        fn start(mode: SocksAuth, required: Option<(&'static str, &'static str)>) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let records = Arc::new(StdMutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let records_thread = Arc::clone(&records);
            let stop_thread = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let records = Arc::clone(&records_thread);
                            thread::spawn(move || {
                                let _ = handle_socks_mock(stream, mode, required, records);
                            });
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self { port, records, stop }
        }

        fn records(&self) -> Vec<SocksRecord> {
            self.records.lock().unwrap().clone()
        }
    }

    impl Drop for MockSocks {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn handle_socks_mock(
        mut stream: TcpStream,
        mode: SocksAuth,
        required: Option<(&'static str, &'static str)>,
        records: Arc<StdMutex<Vec<SocksRecord>>>,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut header = [0u8; 2];
        stream.read_exact(&mut header)?;
        if header[0] != 5 {
            return Ok(());
        }
        let mut methods = vec![0u8; header[1] as usize];
        stream.read_exact(&mut methods)?;
        let allow_userpass = methods.contains(&0x02) && matches!(mode, SocksAuth::UserPass);
        match mode {
            SocksAuth::UserPass if allow_userpass => {
                stream.write_all(&[0x05, 0x02])?;
                let mut auth_head = [0u8; 2];
                stream.read_exact(&mut auth_head)?;
                let mut user = vec![0u8; auth_head[1] as usize];
                stream.read_exact(&mut user)?;
                let mut plen = [0u8; 1];
                stream.read_exact(&mut plen)?;
                let mut pass = vec![0u8; plen[0] as usize];
                stream.read_exact(&mut pass)?;
                let got = (
                    String::from_utf8_lossy(&user).into_owned(),
                    String::from_utf8_lossy(&pass).into_owned(),
                );
                let expected = required.unwrap_or(("user", "pass"));
                if got != (expected.0.to_owned(), expected.1.to_owned()) {
                    stream.write_all(&[0x01, 0x01])?;
                    return Ok(());
                }
                stream.write_all(&[0x01, 0x00])?;
            }
            _ => {
                if !methods.contains(&0x00) {
                    return Ok(());
                }
                stream.write_all(&[0x05, 0x00])?;
            }
        }
        let mut req = [0u8; 4];
        stream.read_exact(&mut req)?;
        if req[0] != 5 || req[1] != 1 {
            return Ok(());
        }
        let host = match req[3] {
            1 => {
                let mut octets = [0u8; 4];
                stream.read_exact(&mut octets)?;
                Ipv4Addr::from(octets).to_string()
            }
            4 => {
                let mut octets = [0u8; 16];
                stream.read_exact(&mut octets)?;
                Ipv6Addr::from(octets).to_string()
            }
            3 => {
                let mut len = [0u8; 1];
                stream.read_exact(&mut len)?;
                let mut name = vec![0u8; len[0] as usize];
                stream.read_exact(&mut name)?;
                String::from_utf8_lossy(&name).into_owned()
            }
            _ => return Ok(()),
        };
        let mut port = [0u8; 2];
        stream.read_exact(&mut port)?;
        let port = u16::from_be_bytes(port);
        stream.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
        let mut echo = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    echo.extend_from_slice(&buf[..n]);
                    if stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let auth = match mode {
            SocksAuth::None => "none".to_owned(),
            SocksAuth::UserPass => "userpass".to_owned(),
        };
        records.lock().unwrap().push(SocksRecord { target: format!("{host}:{port}"), auth, echo });
        Ok(())
    }

    // ---- Mock HTTP/HTTPS-request upstream proxy ----

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct HttpRecord {
        request_line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    struct MockHttpProxy {
        port: u16,
        records: Arc<StdMutex<Vec<HttpRecord>>>,
        stop: Arc<AtomicBool>,
    }

    impl MockHttpProxy {
        /// `expected_auth` is the exact `Proxy-Authorization` header value accepted for CONNECT
        /// and plain requests; anything else answers 407.
        fn start(expected_auth: Option<&'static str>, welcome: &'static [u8]) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let records = Arc::new(StdMutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let records_thread = Arc::clone(&records);
            let stop_thread = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let records = Arc::clone(&records_thread);
                            thread::spawn(move || {
                                let _ = handle_http_mock(stream, expected_auth, welcome, records);
                            });
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self { port, records, stop }
        }

        fn records(&self) -> Vec<HttpRecord> {
            self.records.lock().unwrap().clone()
        }
    }

    impl Drop for MockHttpProxy {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn handle_http_mock(
        mut stream: TcpStream,
        expected_auth: Option<&'static str>,
        welcome: &'static [u8],
        records: Arc<StdMutex<Vec<HttpRecord>>>,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        while !buf.windows(4).any(|window| window == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => return Ok(()),
            }
        }
        let pos = buf.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
        let rest = buf[pos + 4..].to_vec();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or("").to_owned();
        let mut headers = Vec::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        let auth = headers.iter().find(|(name, _)| name == "proxy-authorization").map(|(_, value)| value.clone());
        if auth.as_deref() != expected_auth {
            stream.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n")?;
            records.lock().unwrap().push(HttpRecord { request_line, headers, body: Vec::new() });
            return Ok(());
        }
        if request_line.starts_with("CONNECT ") {
            let mut response = b"HTTP/1.1 200 Connection Established\r\n\r\n".to_vec();
            response.extend_from_slice(welcome);
            stream.write_all(&response)?;
            let mut body = rest;
            if !body.is_empty() {
                stream.write_all(&body)?;
            }
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        body.extend_from_slice(&chunk[..n]);
                        if stream.write_all(&chunk[..n]).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            records.lock().unwrap().push(HttpRecord { request_line, headers, body });
            return Ok(());
        }
        // Plain HTTP proxy request: answer with the request line plus whatever body follows.
        let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", request_line.len(), request_line);
        stream.write_all(reply.as_bytes())?;
        let mut body = rest;
        let _ = stream.read_to_end(&mut body);
        records.lock().unwrap().push(HttpRecord { request_line, headers, body });
        Ok(())
    }

    fn read_response_head(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            buf.push(byte[0]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn connect_client(gateway: &Gateway) -> TcpStream {
        let client = TcpStream::connect(gateway.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        client
    }

    fn open_tunnel(client: &mut TcpStream, target: &str) -> String {
        client
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .unwrap();
        read_response_head(client)
    }

    fn wait_closed(client: &mut TcpStream, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut byte = [0u8; 1];
        loop {
            match client.read(&mut byte) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock || err.kind() == io::ErrorKind::TimedOut => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                }
                Err(_) => return true,
            }
        }
    }

    #[test]
    fn connect_and_plain_http_work_through_authenticated_socks5() {
        let mock = MockSocks::start(SocksAuth::UserPass, Some(("alice", "s3cret")));
        let gateway = Gateway::start().unwrap();
        assert!(gateway.is_running());
        let spec = ProxySpec::parse(&format!("socks5://alice:s3cret@127.0.0.1:{}", mock.port)).unwrap();
        assert_eq!(gateway.set_upstream(spec), 1);
        let url = format!("http://127.0.0.1:{}", gateway.port());

        let mut client = connect_client(&gateway);
        let head = open_tunnel(&mut client, "example.test:443");
        assert!(head.starts_with("HTTP/1.1 200 Connection Established"), "{head}");
        client.write_all(b"ping-through-gateway").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"ping-through-gateway");

        let mut plain = connect_client(&gateway);
        plain
            .write_all(
                b"GET http://example.test/path?q=1 HTTP/1.1\r\nHost: example.test\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: Basic leaked\r\nUser-Agent: probe\r\n\r\n",
            )
            .unwrap();
        plain.shutdown(Shutdown::Write).unwrap();
        let mut reply = Vec::new();
        plain.read_to_end(&mut reply).unwrap();
        let reply = String::from_utf8_lossy(&reply);
        assert!(reply.starts_with("GET /path?q=1 HTTP/1.1\r\n"), "{reply}");
        assert!(reply.contains("User-Agent: probe\r\n"), "{reply}");
        assert!(reply.contains("Connection: close\r\n"), "{reply}");
        assert!(!reply.to_ascii_lowercase().contains("proxy-connection"), "{reply}");
        assert!(!reply.to_ascii_lowercase().contains("proxy-authorization"), "{reply}");

        let records = mock.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].target, "example.test:443");
        assert_eq!(records[0].auth, "userpass");
        assert_eq!(records[0].echo, b"ping-through-gateway");
        assert_eq!(records[1].target, "example.test:80");
        let _ = url;
    }

    #[test]
    fn http_upstream_handles_connect_auth_preload_and_plain_requests() {
        let basic = format!("Basic {}", base64_encode(b"alice:s3cret"));
        let basic: &'static str = Box::leak(basic.into_boxed_str());
        let mock = MockHttpProxy::start(Some(basic), b"welcome");
        let gateway = Gateway::start().unwrap();
        let spec = ProxySpec::parse(&format!("http://alice:s3cret@127.0.0.1:{}", mock.port)).unwrap();
        gateway.set_upstream(spec);

        let mut client = connect_client(&gateway);
        let head = open_tunnel(&mut client, "example.test:443");
        assert!(head.starts_with("HTTP/1.1 200 Connection Established"), "{head}");
        let mut welcome = [0u8; 7];
        client.read_exact(&mut welcome).unwrap();
        assert_eq!(&welcome, b"welcome");
        client.write_all(b"ping-http-proxy").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"ping-http-proxy");

        let mut plain = connect_client(&gateway);
        plain
            .write_all(
                b"GET http://example.test:8080/hello?x=1 HTTP/1.1\r\nHost: example.test:8080\r\nProxy-Authorization: Basic leaked\r\nProxy-Connection: keep-alive\r\nUser-Agent: probe\r\n\r\n",
            )
            .unwrap();
        plain.shutdown(Shutdown::Write).unwrap();
        let mut reply = String::new();
        plain.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
        assert!(reply.ends_with("GET http://example.test:8080/hello?x=1 HTTP/1.1"), "{reply}");

        let records = mock.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].request_line, "CONNECT example.test:443 HTTP/1.1");
        assert_eq!(records[0].body, b"ping-http-proxy");
        assert!(!records[0].headers.iter().any(|(name, value)| name == "proxy-authorization" && value == "Basic leaked"));
        assert_eq!(records[1].request_line, "GET http://example.test:8080/hello?x=1 HTTP/1.1");
        assert!(
            records[1].headers.iter().any(|(name, value)| name == "proxy-authorization" && value == basic),
            "{:?}",
            records[1].headers
        );
        assert!(!records[1].headers.iter().any(|(name, value)| name == "proxy-authorization" && value == "Basic leaked"));
        assert!(!records[1].headers.iter().any(|(name, _)| name == "proxy-connection"));
    }

    #[test]
    fn swap_moves_new_connections_and_reaps_only_idle_old_ones() {
        let first = MockSocks::start(SocksAuth::None, None);
        let second = MockSocks::start(SocksAuth::None, None);
        // Short drain timing keeps the test quick while using the production code path.
        let gateway = Gateway::start_with(80, 40).unwrap();
        gateway.set_upstream(ProxySpec::parse(&format!("socks5://127.0.0.1:{}", first.port)).unwrap());

        let mut idle_old = connect_client(&gateway);
        assert!(open_tunnel(&mut idle_old, "idle.test:443").starts_with("HTTP/1.1 200"));
        idle_old.write_all(b"before-swap").unwrap();
        let mut echo = [0u8; 11];
        idle_old.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"before-swap");

        let mut active_old = connect_client(&gateway);
        assert!(open_tunnel(&mut active_old, "active.test:443").starts_with("HTTP/1.1 200"));
        active_old.write_all(b"active-1").unwrap();
        let mut echo = [0u8; 8];
        active_old.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"active-1");

        let generation = gateway.set_upstream(ProxySpec::parse(&format!("socks5://127.0.0.1:{}", second.port)).unwrap());
        assert_eq!(generation, 2);

        // New connections immediately use the new upstream.
        let mut fresh = connect_client(&gateway);
        assert!(open_tunnel(&mut fresh, "fresh.test:443").starts_with("HTTP/1.1 200"));
        fresh.write_all(b"fresh-1").unwrap();
        let mut echo = [0u8; 7];
        fresh.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"fresh-1");

        // The idle old tunnel is closed by the reaper; the active one survives while it carries data.
        idle_old.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut idle_closed = false;
        while Instant::now() < deadline {
            active_old.write_all(b"keep").unwrap();
            let mut keep = [0u8; 4];
            active_old.read_exact(&mut keep).expect("active old tunnel echo");
            let mut byte = [0u8; 1];
            match idle_old.read(&mut byte) {
                Ok(0) => {
                    idle_closed = true;
                    break;
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock || err.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => {
                    idle_closed = true;
                    break;
                }
            }
        }
        assert!(idle_closed, "idle old-generation tunnel was not closed");
        for index in 0..8u8 {
            thread::sleep(Duration::from_millis(45));
            let payload = [b'x', b'-', index];
            if active_old.write_all(&payload).is_err() {
                panic!("active old-generation tunnel closed while busy");
            }
            let mut back = [0u8; 3];
            active_old.read_exact(&mut back).expect("active old tunnel echo");
            assert_eq!(back, payload);
        }
        // The new-generation tunnel is never reaped for being old.
        thread::sleep(Duration::from_millis(250));
        fresh.write_all(b"fresh-2").unwrap();
        let mut echo = [0u8; 7];
        fresh.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"fresh-2");

        // Once the old tunnel goes quiet it is closed as well.
        assert!(wait_closed(&mut active_old, Duration::from_secs(3)), "old-generation tunnel was not closed after going idle");
        // Give the reaper thread a moment to drop the handle from the registry.
        let deadline = Instant::now() + Duration::from_secs(2);
        while gateway.old_connection_count() != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(gateway.old_connection_count(), 0);

        // Traffic split: the idle tunnel and the first active bytes went through the first proxy,
        // the fresh tunnel through the second. Mocks record a tunnel when it closes, so close the
        // remaining live tunnel (or shut the gateway down) first.
        let _ = fresh.shutdown(Shutdown::Both);
        let deadline = Instant::now() + Duration::from_secs(3);
        while (first.records().len() < 2 || second.records().is_empty()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let first_targets: Vec<String> = first.records().into_iter().map(|record| record.target).collect();
        let second_targets: Vec<String> = second.records().into_iter().map(|record| record.target).collect();
        assert!(first_targets.contains(&"idle.test:443".to_owned()), "{first_targets:?}");
        assert!(first_targets.contains(&"active.test:443".to_owned()), "{first_targets:?}");
        assert!(!first_targets.contains(&"fresh.test:443".to_owned()), "{first_targets:?}");
        assert!(second_targets.contains(&"fresh.test:443".to_owned()), "{second_targets:?}");
        assert!(!second_targets.contains(&"active.test:443".to_owned()), "{second_targets:?}");
    }

    #[test]
    fn drain_old_closes_idle_old_generation_and_clear_upstream_refuses_new() {
        let mock = MockSocks::start(SocksAuth::None, None);
        let gateway = Gateway::start().unwrap();
        gateway.set_upstream(ProxySpec::parse(&format!("socks5://127.0.0.1:{}", mock.port)).unwrap());

        let mut old = connect_client(&gateway);
        assert!(open_tunnel(&mut old, "old.test:443").starts_with("HTTP/1.1 200"));
        old.write_all(b"hi").unwrap();
        let mut echo = [0u8; 2];
        old.read_exact(&mut echo).unwrap();

        assert_eq!(gateway.clear_upstream(), 2);
        // With zero idle grace, a swap/drain closes the connection right away.
        assert_eq!(gateway.drain_old(0), 1);
        assert!(wait_closed(&mut old, Duration::from_secs(2)));

        let mut refused = connect_client(&gateway);
        let head = open_tunnel(&mut refused, "new.test:443");
        assert!(head.starts_with("HTTP/1.1 503"), "{head}");
    }

    #[test]
    fn upstream_errors_and_bad_credentials_never_leak_secrets() {
        let socks = MockSocks::start(SocksAuth::UserPass, Some(("alice", "right-secret")));
        let gateway = Gateway::start().unwrap();
        gateway.set_upstream(ProxySpec::parse(&format!("socks5://alice:wrong-secret@127.0.0.1:{}", socks.port)).unwrap());
        let mut client = connect_client(&gateway);
        let head = open_tunnel(&mut client, "example.test:443");
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        let mut body = String::new();
        client.read_to_string(&mut body).unwrap();
        assert!(!body.contains("wrong-secret") && !body.contains("right-secret"), "{body}");
        assert!(!head.contains("wrong-secret"), "{head}");

        let http = MockHttpProxy::start(Some("Basic b3RoZXI6cmlnaHQ="), b"");
        gateway.set_upstream(ProxySpec::parse(&format!("http://alice:top-secret@127.0.0.1:{}", http.port)).unwrap());
        let mut client = connect_client(&gateway);
        let head = open_tunnel(&mut client, "example.test:443");
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        let mut body = String::new();
        client.read_to_string(&mut body).unwrap();
        assert!(body.contains("407"), "{body}");
        assert!(!body.contains("top-secret"), "{body}");
        assert!(!body.to_ascii_lowercase().contains("proxy-authorization"), "{body}");

        // An unreachable upstream reports a short 502 without echoing any URL.
        gateway.set_upstream(ProxySpec::parse("http://127.0.0.1:1").unwrap());
        let mut client = connect_client(&gateway);
        let head = open_tunnel(&mut client, "example.test:443");
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        let mut body = String::new();
        client.read_to_string(&mut body).unwrap();
        assert!(!body.contains("://"), "{body}");
    }

    #[test]
    fn base64_matches_standard_vectors() {
        assert_eq!(base64_encode(b"alice:s3cret"), "YWxpY2U6czNjcmV0");
        assert_eq!(base64_encode(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
        assert_eq!(base64_encode(b"abc"), "YWJj");
        assert_eq!(base64_encode(b""), "");
    }

    #[test]
    fn shutdown_closes_listener_and_tunnels() {
        let mock = MockSocks::start(SocksAuth::None, None);
        let gateway = Gateway::start().unwrap();
        gateway.set_upstream(ProxySpec::parse(&format!("socks5://127.0.0.1:{}", mock.port)).unwrap());
        let mut old = connect_client(&gateway);
        assert!(open_tunnel(&mut old, "old.test:443").starts_with("HTTP/1.1 200"));
        old.write_all(b"hi").unwrap();
        let mut echo = [0u8; 2];
        old.read_exact(&mut echo).unwrap();
        gateway.shutdown();
        assert!(!gateway.is_running());
        assert!(wait_closed(&mut old, Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while TcpStream::connect_timeout(&gateway.local_addr(), Duration::from_millis(100)).is_ok() {
            assert!(Instant::now() < deadline, "gateway listener did not stop");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

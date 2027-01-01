//! A loopback HTTP proxy that forwards traffic through an upstream SOCKS5 proxy.
//!
//! The bundled engine understands `HTTP_PROXY`/`HTTPS_PROXY` (HTTP `CONNECT` and plain HTTP
//! proxy requests) but not every runtime speaks SOCKS5; this bridge listens on an ephemeral
//! `127.0.0.1` port and relays each client request over a fresh SOCKS5 connection (RFC 1928,
//! with optional RFC 1929 username/password authentication). `socks5` and `socks5h` both send
//! the hostname to the SOCKS proxy so DNS resolution happens upstream.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

struct Upstream {
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
}

/// A running loopback HTTP-to-SOCKS5 bridge. Dropping it stops its accept loop.
pub struct SocksBridge {
    port: u16,
    local: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl SocksBridge {
    /// Starts a bridge on `127.0.0.1:0`. `host`/`port` address the upstream SOCKS5 proxy;
    /// `username`/`password` are offered with RFC 1929 when present.
    pub fn start(
        host: &str,
        port: u16,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Self, String> {
        let host = host.trim();
        if host.is_empty() {
            return Err("The SOCKS5 proxy host is empty.".into());
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|err| format!("could not open a local bridge port: {err}"))?;
        let local = listener
            .local_addr()
            .map_err(|err| format!("could not read the local bridge address: {err}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("could not configure the local bridge listener: {err}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let upstream = Arc::new(Upstream {
            host: host.to_owned(),
            port,
            username: username.filter(|u| !u.is_empty()).map(str::to_owned),
            password: password.map(str::to_owned),
        });
        thread::Builder::new()
            .name("wazi-egress-bridge".into())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // On Windows an accepted socket can inherit the listener's non-blocking
                            // mode; switch the connection back to blocking I/O.
                            let _ = stream.set_nonblocking(false);
                            let upstream = Arc::clone(&upstream);
                            let _ = thread::Builder::new()
                                .name("wazi-egress-bridge-conn".into())
                                .spawn(move || {
                                    let _ = handle_client(stream, &upstream);
                                });
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(8));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(25)),
                    }
                }
            })
            .map_err(|err| format!("could not start the local bridge thread: {err}"))?;
        Ok(Self { port: local.port(), local, stop })
    }

    /// The loopback port the bridge listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The loopback address the bridge listens on.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Whether the accept loop is still running.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for SocksBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn handle_client(mut client: TcpStream, upstream: &Upstream) -> io::Result<()> {
    let _ = client.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = client.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
    let Some((head, rest)) = read_head(&mut client)? else {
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

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_host_port(target, 443) else {
            return write_error(&mut client, 400, "Bad Request", "CONNECT target must be host:port");
        };
        let mut remote = match socks_connect(upstream, &host, port) {
            Ok(stream) => stream,
            Err(reason) => return write_error(&mut client, 502, "Bad Gateway", &reason),
        };
        let _ = client.set_read_timeout(None);
        let _ = client.set_write_timeout(None);
        client.write_all(b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: wazi-egress-bridge\r\n\r\n")?;
        if !rest.is_empty() {
            remote.write_all(&rest)?;
        }
        relay(client, remote);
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
    let mut remote = match socks_connect(upstream, &host, port) {
        Ok(stream) => stream,
        Err(reason) => return write_error(&mut client, 502, "Bad Gateway", &reason),
    };
    let mut rebuilt = String::with_capacity(head.len() + 32);
    rebuilt.push_str(method);
    rebuilt.push(' ');
    rebuilt.push_str(&origin);
    rebuilt.push(' ');
    rebuilt.push_str(version);
    rebuilt.push_str("\r\n");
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
        rebuilt.push_str(line);
        rebuilt.push_str("\r\n");
    }
    rebuilt.push_str("Connection: close\r\n\r\n");
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    remote.write_all(rebuilt.as_bytes())?;
    if !rest.is_empty() {
        remote.write_all(&rest)?;
    }
    relay(client, remote);
    Ok(())
}

fn relay(client: TcpStream, remote: TcpStream) {
    let _ = client.set_nodelay(true);
    let _ = remote.set_nodelay(true);
    let _ = client.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = client.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = remote.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = remote.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
    let (Ok(mut client_read), Ok(mut remote_read), Ok(mut client_write), Ok(mut remote_write)) =
        (client.try_clone(), remote.try_clone(), client.try_clone(), remote.try_clone())
    else {
        return;
    };
    let up = thread::Builder::new()
        .name("wazi-egress-bridge-up".into())
        .spawn(move || {
            let _ = io::copy(&mut client_read, &mut remote_write);
            let _ = remote_write.shutdown(Shutdown::Write);
        });
    let _ = io::copy(&mut remote_read, &mut client_write);
    let _ = client_write.shutdown(Shutdown::Write);
    // Unblock the other direction so half-closed or stalled peers cannot hang the thread.
    let _ = client.shutdown(Shutdown::Both);
    let _ = remote.shutdown(Shutdown::Both);
    if let Ok(handle) = up {
        let _ = handle.join();
    }
}

/// Reads the request head (up to and excluding `\r\n\r\n`) plus any bytes already buffered
/// after it. Returns `None` when the client closed before sending a complete head.
fn read_head(client: &mut TcpStream) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Ok(Some((buf, rest)));
        }
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "request head too large"));
        }
        match client.read(&mut chunk) {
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
    let _ = client.set_write_timeout(Some(Duration::from_secs(5)));
    write!(
        client,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{clean}",
        clean.len()
    )?;
    client.flush()
}

/// Reads bytes from a stream until `want` bytes are collected; returns a user-facing error.
fn read_exact(stream: &mut TcpStream, want: usize, what: &str) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; want];
    stream
        .read_exact(&mut buf)
        .map_err(|err| format!("SOCKS5 proxy failed while {what}: {err}"))?;
    Ok(buf)
}

fn connect_upstream(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("could not resolve SOCKS5 proxy host '{host}': {err}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("SOCKS5 proxy host '{host}' did not resolve to an address"));
    }
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut last_error = String::new();
    for (idx, addr) in addrs.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let left = (addrs.len() - idx) as u32;
        let per_attempt = (remaining / left).max(Duration::from_millis(1500)).min(remaining);
        match TcpStream::connect_timeout(addr, per_attempt) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = format!("{addr}: {err}"),
        }
    }
    Err(format!("could not connect to the SOCKS5 proxy at {host}:{port} ({last_error})"))
}

/// Opens a TCP tunnel to `host:port` through the upstream SOCKS5 proxy.
fn socks_connect(upstream: &Upstream, host: &str, port: u16) -> Result<TcpStream, String> {
    let mut stream = connect_upstream(&upstream.host, upstream.port)?;
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    // Greeting: offer no-auth, plus username/password when credentials are configured.
    let offer_userpass = upstream.username.is_some();
    let mut greeting = vec![0x05u8];
    if offer_userpass {
        greeting.extend_from_slice(&[0x02, 0x00, 0x02]);
    } else {
        greeting.extend_from_slice(&[0x01, 0x00]);
    }
    stream
        .write_all(&greeting)
        .map_err(|err| format!("SOCKS5 proxy failed during greeting: {err}"))?;
    let choice = read_exact(&mut stream, 2, "reading the authentication choice")?;
    if choice[0] != 0x05 {
        return Err(format!("the upstream proxy did not answer as SOCKS5 (version {:#x})", choice[0]));
    }
    match choice[1] {
        0x00 => {}
        0x02 if offer_userpass => {
            let username = upstream.username.clone().unwrap_or_default();
            let password = upstream.password.clone().unwrap_or_default();
            if username.len() > 255 || password.len() > 255 {
                return Err("SOCKS5 username or password is longer than 255 bytes".into());
            }
            let mut auth = Vec::with_capacity(3 + username.len() + password.len());
            auth.push(0x01);
            auth.push(username.len() as u8);
            auth.extend_from_slice(username.as_bytes());
            auth.push(password.len() as u8);
            auth.extend_from_slice(password.as_bytes());
            stream
                .write_all(&auth)
                .map_err(|err| format!("SOCKS5 proxy failed during authentication: {err}"))?;
            let reply = read_exact(&mut stream, 2, "reading the authentication result")?;
            if reply[1] != 0x00 {
                return Err(format!(
                    "the SOCKS5 proxy rejected the username/password (status {:#x})",
                    reply[1]
                ));
            }
        }
        0xff => return Err("the SOCKS5 proxy rejected all offered authentication methods".into()),
        other => return Err(format!("the SOCKS5 proxy chose unsupported auth method {other:#x}")),
    }

    // CONNECT request with the hostname left for the proxy to resolve where possible.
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
        .map_err(|err| format!("SOCKS5 proxy failed while requesting the connection: {err}"))?;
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
/// origin-form path (`/path?query`). Only plain `http://` is forwarded without `CONNECT`.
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
    use std::sync::Mutex;

    #[derive(Clone, Copy)]
    enum AuthMode {
        None,
        UserPass,
        RejectAll,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Record {
        target: String,
        auth: String,
        echo: Vec<u8>,
    }

    struct MockSocks {
        port: u16,
        records: Arc<Mutex<Vec<Record>>>,
        stop: Arc<AtomicBool>,
    }

    impl MockSocks {
        fn start(mode: AuthMode, required: Option<(&'static str, &'static str)>) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let records = Arc::new(Mutex::new(Vec::new()));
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
                                let _ = handle_mock(stream, mode, required, records);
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

        fn records(&self) -> Vec<Record> {
            self.records.lock().unwrap().clone()
        }
    }

    impl Drop for MockSocks {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn handle_mock(
        mut stream: TcpStream,
        mode: AuthMode,
        required: Option<(&'static str, &'static str)>,
        records: Arc<Mutex<Vec<Record>>>,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut header = [0u8; 2];
        stream.read_exact(&mut header)?;
        if header[0] != 5 {
            return Ok(());
        }
        let mut methods = vec![0u8; header[1] as usize];
        stream.read_exact(&mut methods)?;
        let allow_userpass = methods.contains(&0x02) && !matches!(mode, AuthMode::None | AuthMode::RejectAll);
        match mode {
            AuthMode::RejectAll => {
                stream.write_all(&[0x05, 0xff])?;
                return Ok(());
            }
            AuthMode::UserPass if allow_userpass => {
                stream.write_all(&[0x05, 0x02])?;
                let mut auth_head = [0u8; 2];
                stream.read_exact(&mut auth_head)?;
                let mut user = vec![0u8; auth_head[1] as usize];
                stream.read_exact(&mut user)?;
                let mut plen = [0u8; 1];
                stream.read_exact(&mut plen)?;
                let mut pass = vec![0u8; plen[0] as usize];
                stream.read_exact(&mut pass)?;
                let got = (String::from_utf8_lossy(&user).into_owned(), String::from_utf8_lossy(&pass).into_owned());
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
        // Echo everything the client sends back until EOF.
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
            AuthMode::None => "none".to_owned(),
            AuthMode::RejectAll => "rejected".to_owned(),
            AuthMode::UserPass => "userpass".to_owned(),
        };
        records.lock().unwrap().push(Record { target: format!("{host}:{port}"), auth, echo });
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

    #[test]
    fn connect_tunnels_through_authenticated_socks5() {
        let mock = MockSocks::start(AuthMode::UserPass, Some(("alice", "s3cret")));
        let bridge = SocksBridge::start("127.0.0.1", mock.port, Some("alice"), Some("s3cret")).unwrap();
        assert!(bridge.is_running());
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client
            .write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n")
            .unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with("HTTP/1.1 200 Connection Established"), "{head}");
        client.write_all(b"ping-through-bridge").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"ping-through-bridge");
        let records = mock.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].target, "example.test:443");
        assert_eq!(records[0].auth, "userpass");
        assert_eq!(records[0].echo, b"ping-through-bridge");
    }

    #[test]
    fn forwards_plain_http_requests_as_origin_form() {
        let mock = MockSocks::start(AuthMode::None, None);
        let bridge = SocksBridge::start("127.0.0.1", mock.port, None, None).unwrap();
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client
            .write_all(
                b"GET http://example.test/path?q=1 HTTP/1.1\r\nHost: example.test\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: Basic abc\r\nUser-Agent: probe\r\n\r\n",
            )
            .unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut written_back = Vec::new();
        client.read_to_end(&mut written_back).unwrap();
        let records = mock.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].target, "example.test:80");
        let forwarded = String::from_utf8_lossy(&records[0].echo).into_owned();
        assert!(forwarded.starts_with("GET /path?q=1 HTTP/1.1\r\n"), "{forwarded}");
        assert!(forwarded.contains("User-Agent: probe\r\n"), "{forwarded}");
        assert!(forwarded.contains("Connection: close\r\n"), "{forwarded}");
        assert!(!forwarded.to_ascii_lowercase().contains("proxy-connection"), "{forwarded}");
        assert!(!forwarded.to_ascii_lowercase().contains("proxy-authorization"), "{forwarded}");
        assert_eq!(String::from_utf8_lossy(&written_back), forwarded);
    }

    #[test]
    fn bad_credentials_return_502() {
        let mock = MockSocks::start(AuthMode::UserPass, Some(("alice", "right")));
        let bridge = SocksBridge::start("127.0.0.1", mock.port, Some("alice"), Some("wrong")).unwrap();
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n").unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
    }

    #[test]
    fn reject_all_auth_returns_502() {
        let mock = MockSocks::start(AuthMode::RejectAll, None);
        let bridge = SocksBridge::start("127.0.0.1", mock.port, None, None).unwrap();
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n").unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        let mut body = String::new();
        client.read_to_string(&mut body).unwrap();
        assert!(body.contains("rejected all offered authentication methods"), "{body}");
    }

    #[test]
    fn socks_failure_maps_to_502_with_reason() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_nonblocking(false);
                let mut hello = [0u8; 3];
                let _ = stream.read_exact(&mut hello);
                let _ = stream.write_all(&[0x05, 0x00]);
                let mut head = [0u8; 5];
                if stream.read_exact(&mut head).is_ok() && head[3] == 0x03 {
                    let mut name = vec![0u8; head[4] as usize];
                    let mut port = [0u8; 2];
                    let _ = stream.read_exact(&mut name);
                    let _ = stream.read_exact(&mut port);
                }
                let _ = stream.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                thread::sleep(Duration::from_millis(100));
            }
        });
        let bridge = SocksBridge::start("127.0.0.1", port, None, None).unwrap();
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n").unwrap();
        let head = read_response_head(&mut client);
        assert!(head.starts_with("HTTP/1.1 502"), "{head}");
        let mut body = String::new();
        client.read_to_string(&mut body).unwrap();
        assert!(body.contains("connection refused"), "{body}");
    }

    #[test]
    fn routes_plain_http_directly_when_socks_accepts_no_auth() {
        let mock = MockSocks::start(AuthMode::None, None);
        let bridge = SocksBridge::start("127.0.0.1", mock.port, Some("ignored"), Some("ignored")).unwrap();
        let mut client = TcpStream::connect(bridge.local_addr()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client
            .write_all(b"GET http://127.0.0.1:9/x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).unwrap();
        let records = mock.records();
        assert_eq!(records[0].target, "127.0.0.1:9");
        assert_eq!(records[0].auth, "none");
        assert!(String::from_utf8_lossy(&echoed).starts_with("GET /x HTTP/1.1"));
    }
}

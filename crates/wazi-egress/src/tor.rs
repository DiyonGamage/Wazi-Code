//! Minimal Tor control-port client: authenticates and sends `SIGNAL NEWNYM`.
//!
//! Authentication is attempted in order: the configured password (`AUTHENTICATE "<password>"`),
//! empty authentication (`AUTHENTICATE`), then cookie authentication using the cookie path
//! advertised by `PROTOCOLINFO 1` (with common fallback locations). Cookie auth sends the hex
//! cookie bytes, which Tor accepts under the `COOKIE` method.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_REPLY_LINES: usize = 200;
/// Tor's control cookie is 32 bytes; anything bigger is not a cookie and must not be read into
/// memory and hex-dumped back over the socket.
const MAX_COOKIE_BYTES: u64 = 128;

struct Session {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Session {
    fn connect(port: u16) -> Result<Self, String> {
        if port == 0 {
            return Err("The Tor control port is not set.".into());
        }
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|err| format!("control port 127.0.0.1:{port} is not reachable ({err})"))?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let reader_stream = stream
            .try_clone()
            .map_err(|err| format!("could not set up the control connection: {err}"))?;
        Ok(Self { writer: stream, reader: BufReader::new(reader_stream) })
    }

    fn command(&mut self, line: &str) -> Result<Vec<String>, String> {
        self.writer
            .write_all(line.as_bytes())
            .and_then(|()| self.writer.write_all(b"\r\n"))
            .and_then(|()| self.writer.flush())
            .map_err(|err| format!("could not send a command to Tor: {err}"))?;
        let mut lines: Vec<String> = Vec::new();
        loop {
            let mut raw = String::new();
            let read = self
                .reader
                .read_line(&mut raw)
                .map_err(|err| format!("could not read Tor's reply: {err}"))?;
            if read == 0 {
                return Err("Tor closed the control connection before replying".into());
            }
            let line = raw.trim_end_matches(['\r', '\n']).to_owned();
            // A final status line is `NNN text`; a mid-line is `NNN-...`; a `250+` data block
            // ends with a lone `.`.
            let done = line == "."
                || line.len() == 3
                || (line.len() > 3 && line.as_bytes()[3] == b' ');
            lines.push(line);
            if done {
                return Ok(lines);
            }
            if lines.len() >= MAX_REPLY_LINES {
                return Err("Tor's reply never ended (too many lines)".into());
            }
        }
    }
}

/// True only for a final status line. `starts_with("250")` also accepted a truncated multiline
/// reply (`250-AUTH …`) - and a `2500`-prefixed data line - as success.
fn reply_ok(lines: &[String]) -> bool {
    let Some(last) = lines.last() else {
        return false;
    };
    // A `NNN+` data block is terminated by a lone `.`; its status is on the opening line.
    if last == "." {
        return lines.first().map(String::as_str).and_then(line_status) == Some(250);
    }
    line_status(last) == Some(250) && (last.len() == 3 || last.as_bytes()[3] == b' ')
}

/// The `NNN` of a status line, whatever its continuation marker (`-`, `+` or a space).
fn line_status(line: &str) -> Option<u16> {
    let bytes = line.as_bytes();
    if bytes.len() < 3 || !bytes[..3].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let marker = if bytes.len() == 3 { b' ' } else { bytes[3] };
    matches!(marker, b' ' | b'-' | b'+').then(|| line[..3].parse::<u16>().ok()).flatten()
}

fn reply_summary(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| line.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-' || c == '+' || c == ' '))
        .collect::<Vec<_>>()
        .join("; ")
}

fn escape_password(password: &str) -> String {
    let mut out = String::with_capacity(password.len());
    for ch in password.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            // Tor's quoted strings understand these escapes; dropping them silently sent a
            // different password than the one configured, so the control port reported a
            // rejected credential with no clue why.
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {}
            other => out.push(other),
        }
    }
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Sends `SIGNAL NEWNYM` on Tor's control port `port`.
///
/// `password` may be empty; authentication falls back to empty auth and then cookie files.
pub fn newnym(port: u16, password: &str) -> Result<(), String> {
    // Probe the port once first. Otherwise every authentication method times out on its own and
    // a control port that is simply closed is reported as "refused authentication", which sends
    // the user off to look for a wrong torPassword.
    Session::connect(port).map_err(|err| format!("Tor control port 127.0.0.1:{port}: {err}"))?;
    let mut session: Option<Session> = None;
    let mut failures: Vec<String> = Vec::new();

    if !password.is_empty() {
        match Session::connect(port).and_then(|mut s| {
            let lines = s.command(&format!("AUTHENTICATE \"{}\"", escape_password(password)))?;
            if reply_ok(&lines) {
                session = Some(s);
                Ok(())
            } else {
                Err(format!("password rejected: {}", reply_summary(&lines)))
            }
        }) {
            Ok(()) => {}
            Err(err) => failures.push(format!("password auth failed ({err})")),
        }
    }

    if session.is_none() {
        match Session::connect(port).and_then(|mut s| {
            let lines = s.command("AUTHENTICATE")?;
            if reply_ok(&lines) {
                session = Some(s);
                Ok(())
            } else {
                Err(format!("empty auth rejected: {}", reply_summary(&lines)))
            }
        }) {
            Ok(()) => {}
            Err(err) => failures.push(format!("empty auth failed ({err})")),
        }
    }

    if session.is_none() {
        match auth_with_cookie(port) {
            Ok(s) => session = Some(s),
            Err(err) => failures.push(format!("cookie auth failed ({err})")),
        }
    }

    let Some(mut session) = session else {
        let detail = if failures.is_empty() {
            "no authentication method was available".to_owned()
        } else {
            failures.join("; ")
        };
        return Err(format!(
            "Tor control port 127.0.0.1:{port} refused authentication ({detail}). Enable the control port and set torPassword if it requires a password."
        ));
    };
    let lines = session.command("SIGNAL NEWNYM")?;
    if reply_ok(&lines) {
        Ok(())
    } else {
        Err(format!("Tor refused the new-circuit signal: {}", reply_summary(&lines)))
    }
}

fn auth_with_cookie(port: u16) -> Result<Session, String> {
    let mut session = Session::connect(port)?;
    let info = match session.command("PROTOCOLINFO 1") {
        Ok(lines) => lines,
        Err(err) => {
            // The handshake failed on the transport, not on the cookie: reconnect so the fallback
            // cookie locations still get tried, and say what happened instead of swallowing it.
            let mut problems = vec![format!("PROTOCOLINFO: {err}")];
            session = Session::connect(port).map_err(|retry_err| {
                format!("{err}; reconnecting for the cookie fallback failed ({retry_err})")
            })?;
            return try_cookie_paths(session, port, default_cookie_paths(), &mut problems);
        }
    };
    let mut problems: Vec<String> = Vec::new();
    try_cookie_paths(session, port, cookie_candidates(&info), &mut problems)
}

/// The advertised `COOKIE_FILE` first, then the well-known locations.
fn cookie_candidates(info: &[String]) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = parse_cookie_file(info) {
        candidates.push(PathBuf::from(path));
    }
    for path in default_cookie_paths() {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    candidates
}

/// Tries each cookie path in order on `session`, returning the session once one authenticates.
fn try_cookie_paths(
    mut session: Session,
    port: u16,
    candidates: Vec<PathBuf>,
    problems: &mut Vec<String>,
) -> Result<Session, String> {
    for (index, path) in candidates.iter().enumerate() {
        let bytes = match read_cookie(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                problems.push(format!("{}: {err}", path.display()));
                continue;
            }
        };
        let reply = session.command(&format!("AUTHENTICATE {}", hex_encode(&bytes)));
        let more = index + 1 < candidates.len();
        match reply {
            Ok(lines) if reply_ok(&lines) => return Ok(session),
            Ok(lines) => {
                problems.push(format!("{}: {}", path.display(), reply_summary(&lines)));
            }
            Err(err) => {
                problems.push(format!("{}: {err}", path.display()));
            }
        }
        // Tor closes the control connection once it rejects `AUTHENTICATE`, so the next candidate
        // has to be sent on a fresh one; otherwise it is written to a dead socket and skipped.
        if more {
            drop(session);
            session = Session::connect(port)?;
        }
    }
    Err(if problems.is_empty() {
        "no control cookie file was found".to_owned()
    } else {
        problems.join("; ")
    })
}

/// Reads a control cookie, bounded: a cookie is 32 bytes, so a huge or non-regular file at an
/// advertised path must not be read whole and hex-dumped onto the control connection.
fn read_cookie(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() {
        return Err("the control cookie is not a regular file".into());
    }
    if meta.len() > MAX_COOKIE_BYTES {
        return Err(format!(
            "control cookie file is {} bytes, too large to be a Tor cookie",
            meta.len()
        ));
    }
    let raw = std::fs::read(path).map_err(|err| err.to_string())?;
    let bytes: Vec<u8> = raw
        .iter()
        .copied()
        .take_while(|b| !matches!(b, b'\r' | b'\n'))
        .collect();
    if bytes.is_empty() {
        return Err("the control cookie file is empty".into());
    }
    if bytes.iter().any(|b| b.is_ascii_control()) {
        return Err("control cookie contains control characters".into());
    }
    Ok(bytes)
}

/// Parses `COOKIE_FILE="..."` from a `PROTOCOLINFO` reply (quoted with backslash escapes).
fn parse_cookie_file(lines: &[String]) -> Option<String> {
    for line in lines {
        let Some(start) = line.find("COOKIE_FILE=\"") else { continue };
        let rest = &line[start + "COOKIE_FILE=\"".len()..];
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => return Some(out),
                other => out.push(other),
            }
        }
    }
    None
}

fn default_cookie_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            paths.push(local.join("Tor Browser").join("Browser").join("TorBrowser").join("Data").join("Tor").join("control_auth_cookie"));
            paths.push(local.join("Tor Browser").join("Browser").join("TorBrowser").join("Tor").join("control_auth_cookie"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let appdata = PathBuf::from(appdata);
            paths.push(appdata.join("tor").join("data").join("control_auth_cookie"));
            paths.push(appdata.join("tor").join("control_auth_cookie"));
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            paths.push(home.join(".tor").join("control_auth_cookie"));
            paths.push(home.join("Library").join("Application Support").join("TorBrowser").join("Data").join("Tor").join("control_auth_cookie"));
        }
        for fixed in [
            "/var/run/tor/control.authcookie",
            "/run/tor/control.authcookie",
            "/var/lib/tor/control_auth_cookie",
            "/usr/local/var/lib/tor/control_auth_cookie",
            "/opt/homebrew/var/lib/tor/control_auth_cookie",
        ] {
            paths.push(PathBuf::from(fixed));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[derive(Clone)]
    enum Mode {
        Password(String),
        Empty,
        /// Answers `SIGNAL NEWNYM` with a `250+` data block terminated by a lone `.`, as Tor does
        /// for multiline replies.
        EmptyDataBlock,
        /// Never finishes the reply, so the client's line cap has to stop it.
        Runaway,
        Cookie { bytes: Vec<u8>, path: String },
        RefuseAll,
    }

    struct MockTor {
        port: u16,
        signals: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
    }

    impl MockTor {
        fn start(mode: Mode) -> Self {
            let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let signals = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let signals_thread = Arc::clone(&signals);
            let stop_thread = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mode = mode.clone();
                            let signals = Arc::clone(&signals_thread);
                            thread::spawn(move || {
                                let _ = handle_conn(stream, mode, signals);
                            });
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self { port, signals, stop }
        }

        fn signals(&self) -> Vec<String> {
            self.signals.lock().unwrap().clone()
        }
    }

    impl Drop for MockTor {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn handle_conn(
        stream: std::net::TcpStream,
        mode: Mode,
        signals: Arc<Mutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut authed = false;
        loop {
            let mut raw = String::new();
            if reader.read_line(&mut raw)? == 0 {
                return Ok(());
            }
            let line = raw.trim_end_matches(['\r', '\n']).to_owned();
            // Tor drops the control connection when it rejects `AUTHENTICATE`.
            let mut close_after_reply = false;
            let reply = if line == "PROTOCOLINFO 1" {
                match &mode {
                    Mode::Cookie { path, .. } => format!(
                        "250-PROTOCOLINFO 1\r\n250-AUTH METHODS=COOKIE COOKIE_FILE=\"{}\"\r\n250-VERSION Tor=\"0.4.8.0\"\r\n250 OK\r\n",
                        path.replace('\\', "\\\\")
                    ),
                    _ => "250-PROTOCOLINFO 1\r\n250-AUTH METHODS=NULL\r\n250-VERSION Tor=\"0.4.8.0\"\r\n250 OK\r\n".to_owned(),
                }
            } else if let Some(rest) = line.strip_prefix("AUTHENTICATE") {
                let arg = rest.trim();
                let ok = match &mode {
                    Mode::Password(expected) => arg == format!("\"{expected}\""),
                    Mode::Empty | Mode::EmptyDataBlock | Mode::Runaway => arg.is_empty(),
                    Mode::Cookie { bytes, .. } => arg == hex_encode(bytes),
                    Mode::RefuseAll => false,
                };
                authed = ok;
                close_after_reply = !ok;
                if ok { "250 OK\r\n".to_owned() } else { "515 Authentication failed\r\n".to_owned() }
            } else if line == "SIGNAL NEWNYM" && authed {
                signals.lock().unwrap().push(line.clone());
                match &mode {
                    Mode::EmptyDataBlock => "250+cached-circuit\r\n.\r\n".to_owned(),
                    Mode::Runaway => "250-line\r\n".repeat(MAX_REPLY_LINES + 40),
                    _ => "250 OK\r\n".to_owned(),
                }
            } else if line == "SIGNAL NEWNYM" {
                "515 Authentication required\r\n".to_owned()
            } else {
                "510 Unrecognized command\r\n".to_owned()
            };
            writer.write_all(reply.as_bytes())?;
            writer.flush()?;
            if close_after_reply {
                return Ok(());
            }
        }
    }

    fn cookie_test_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("wazi-tor-test-{}.cookie", std::process::id()))
    }

    fn cookie_mode(bytes: &[u8]) -> (Mode, std::path::PathBuf) {
        let path = cookie_test_path();
        std::fs::write(&path, bytes).unwrap();
        (
            Mode::Cookie { bytes: bytes.to_vec(), path: path.to_string_lossy().into_owned() },
            path,
        )
    }

    #[test]
    fn authenticates_with_password_and_sends_newnym() {
        let mock = MockTor::start(Mode::Password("s3cret".into()));
        newnym(mock.port, "s3cret").unwrap();
        assert_eq!(mock.signals(), vec!["SIGNAL NEWNYM"]);
    }

    #[test]
    fn falls_back_to_empty_authentication() {
        let mock = MockTor::start(Mode::Empty);
        newnym(mock.port, "").unwrap();
        assert_eq!(mock.signals(), vec!["SIGNAL NEWNYM"]);
        // A wrong password still falls through to empty auth when Tor allows it.
        let mock2 = MockTor::start(Mode::Empty);
        newnym(mock2.port, "wrong").unwrap();
        assert_eq!(mock2.signals(), vec!["SIGNAL NEWNYM"]);
    }

    #[test]
    fn authenticates_with_cookie_file_from_protocolinfo() {
        let (mode, path) = cookie_mode(b"0123456789abcdef0123456789abcdef");
        let mock = MockTor::start(mode);
        newnym(mock.port, "").unwrap();
        assert_eq!(mock.signals(), vec!["SIGNAL NEWNYM"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reports_authentication_failure_and_unreachable_port() {
        let mock = MockTor::start(Mode::RefuseAll);
        let err = newnym(mock.port, "wrong").unwrap_err();
        assert!(err.contains("refused authentication"), "{err}");
        assert!(mock.signals().is_empty());
        // Find a port with nothing listening.
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let closed = listener.local_addr().unwrap().port();
        drop(listener);
        let err = newnym(closed, "").unwrap_err();
        assert!(err.contains("refused authentication") || err.contains("not reachable"), "{err}");
    }

    #[test]
    fn parses_quoted_cookie_paths() {
        let lines = vec![
            "250-PROTOCOLINFO 1".to_owned(),
            "250-AUTH METHODS=COOKIE,SAFECOOKIE COOKIE_FILE=\"C:\\\\Users\\\\me\\\\t\\\\control_auth_cookie\"".to_owned(),
            "250 OK".to_owned(),
        ];
        assert_eq!(
            parse_cookie_file(&lines).as_deref(),
            Some(r"C:\Users\me\t\control_auth_cookie")
        );
    }

    #[test]
    fn accepts_a_multiline_data_block_reply() {
        let mock = MockTor::start(Mode::EmptyDataBlock);
        newnym(mock.port, "").unwrap();
        assert_eq!(mock.signals(), vec!["SIGNAL NEWNYM"]);
    }

    #[test]
    fn a_reply_that_never_ends_is_an_error() {
        let mock = MockTor::start(Mode::Runaway);
        let err = newnym(mock.port, "").unwrap_err();
        assert!(err.contains("never ended"), "{err}");
    }

    #[test]
    fn rejects_a_truncated_or_oversized_status_line_as_failure() {
        // `250-AUTH …` is a mid-line, not a success, and `2500` is not a status Tor sends.
        assert!(!reply_ok(&["250-AUTH METHODS=NULL".to_owned()]));
        assert!(!reply_ok(&["2500".to_owned()]));
        assert!(reply_ok(&["250 OK".to_owned()]));
        assert!(reply_ok(&["250-PROTOCOLINFO 1".to_owned(), "250 OK".to_owned()]));
        // A `250+` data block terminated by a lone `.` carries its status on the opener.
        assert!(reply_ok(&["250+cached-circuit".to_owned(), ".".to_owned()]));
        assert!(!reply_ok(&["510-Sorry".to_owned(), ".".to_owned()]));
    }

    #[test]
    fn reports_an_unreachable_port_instead_of_refused_authentication() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let closed = listener.local_addr().unwrap().port();
        drop(listener);
        let err = newnym(closed, "some-password").unwrap_err();
        assert!(err.contains("is not reachable"), "{err}");
        assert!(!err.contains("refused authentication"), "{err}");
    }

    #[test]
    fn escapes_newlines_in_the_password_instead_of_dropping_them() {
        assert_eq!(escape_password("a\r\nb"), "a\\r\\nb");
        assert_eq!(escape_password("a\"b\\c"), "a\\\"b\\\\c");
        assert_eq!(escape_password("plain"), "plain");
    }

    #[test]
    fn refuses_an_oversized_control_cookie_file() {
        let path = std::env::temp_dir().join(format!("wazi-tor-huge-{}.cookie", std::process::id()));
        std::fs::write(&path, vec![b'a'; 4096]).unwrap();
        let err = read_cookie(&path).unwrap_err();
        assert!(err.contains("too large"), "{err}");
        let _ = std::fs::remove_file(&path);

        std::fs::write(&path, "\n").unwrap();
        assert!(read_cookie(&path).unwrap_err().contains("empty"));
        let _ = std::fs::remove_file(&path);
    }
}

//! Proxy URL parsing, redaction and formatting.
//!
//! Accepted forms: `http://host:port`, `https://host:port`, `socks5://host:port`,
//! `socks5h://host:port`, with optional `user:password@` (percent-encoded) and an optional
//! scheme-less `host:port` treated as `http`. IPv6 hosts must be bracketed.

/// Proxy protocol spoken to the upstream proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyScheme {
    Http,
    Https,
    Socks5,
    Socks5h,
}

impl ProxyScheme {
    pub fn default_port(self) -> u16 {
        match self {
            ProxyScheme::Http => 80,
            ProxyScheme::Https => 443,
            ProxyScheme::Socks5 | ProxyScheme::Socks5h => 1080,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ProxyScheme::Http => "http",
            ProxyScheme::Https => "https",
            ProxyScheme::Socks5 => "socks5",
            ProxyScheme::Socks5h => "socks5h",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "http" => Some(ProxyScheme::Http),
            "https" => Some(ProxyScheme::Https),
            "socks5" => Some(ProxyScheme::Socks5),
            "socks5h" => Some(ProxyScheme::Socks5h),
            _ => None,
        }
    }
}

/// A parsed proxy URL. `PartialEq` includes credentials; use [`ProxySpec::redacted`] for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxySpec {
    pub scheme: ProxyScheme,
    /// Host without IPv6 brackets.
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl ProxySpec {
    /// Parses a proxy URL. Error text is meant to be shown to the user.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("No proxy URL is set.".into());
        }
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("The proxy URL contains spaces or control characters.".into());
        }
        let (scheme, rest) = match trimmed.find("://") {
            Some(index) => {
                let raw = &trimmed[..index];
                let scheme = ProxyScheme::parse(raw).ok_or_else(|| {
                    format!("Unsupported proxy scheme '{raw}' (use http, https, socks5 or socks5h).")
                })?;
                (scheme, &trimmed[index + 3..])
            }
            None => (ProxyScheme::Http, trimmed),
        };
        let authority = rest.trim_end_matches('/');
        if authority.is_empty() {
            return Err("The proxy URL has no host.".into());
        }
        if authority.contains(['/', '?', '#']) {
            return Err("The proxy URL should only contain scheme://[user:pass@]host:port.".into());
        }
        let (userinfo, hostport) = match authority.rfind('@') {
            Some(index) => (Some(&authority[..index]), &authority[index + 1..]),
            None => (None, authority),
        };
        let (username, password) = match userinfo {
            Some(info) => {
                let (user, pass) = match info.split_once(':') {
                    Some((user, pass)) => (user, Some(pass)),
                    None => (info, None),
                };
                if user.is_empty() && pass.is_none() {
                    (None, None)
                } else {
                    (
                        (!user.is_empty()).then(|| percent_decode(user)),
                        pass.map(percent_decode),
                    )
                }
            }
            None => (None, None),
        };
        let (host, port) = split_host_port(hostport, scheme.default_port())?;
        if host.is_empty() {
            return Err("The proxy URL has no host.".into());
        }
        if host.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '@' | '/' | '?' | '#' | '[' | ']')) {
            return Err("The proxy host contains characters that are not allowed.".into());
        }
        if username.as_deref().is_some_and(|u| u.len() > 255)
            || password.as_deref().is_some_and(|p| p.len() > 255)
        {
            return Err("The proxy username or password is too long.".into());
        }
        Ok(Self { scheme, host, port, username, password })
    }

    pub fn is_http(&self) -> bool {
        matches!(self.scheme, ProxyScheme::Http | ProxyScheme::Https)
    }

    pub fn is_socks(&self) -> bool {
        matches!(self.scheme, ProxyScheme::Socks5 | ProxyScheme::Socks5h)
    }

    /// `host:port` with IPv6 hosts bracketed.
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Canonical proxy URL including credentials (percent-encoded), for env vars and clients.
    pub fn url(&self) -> String {
        format!("{}://{}{}", self.scheme.as_str(), self.userinfo(true), self.authority())
    }

    /// Canonical proxy URL with any password masked as `***`, safe for UI and logs.
    pub fn redacted(&self) -> String {
        format!("{}://{}{}", self.scheme.as_str(), self.userinfo(false), self.authority())
    }

    fn userinfo(&self, include_password: bool) -> String {
        match (&self.username, &self.password) {
            (None, None) => String::new(),
            (Some(user), None) => format!("{}@", percent_encode(user)),
            (Some(user), Some(pass)) => {
                let pass = if include_password { percent_encode(pass) } else { "***".to_owned() };
                format!("{}:{}@", percent_encode(user), pass)
            }
            (None, Some(pass)) => {
                let pass = if include_password { percent_encode(pass) } else { "***".to_owned() };
                format!(":{pass}@")
            }
        }
    }
}

fn split_host_port(hostport: &str, default_port: u16) -> Result<(String, u16), String> {
    if let Some(rest) = hostport.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err("The proxy URL has an unclosed IPv6 bracket.".into());
        };
        let host = &rest[..end];
        if host.is_empty() {
            return Err("The proxy URL has no host.".into());
        }
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else if let Some(port_text) = after.strip_prefix(':') {
            parse_port(port_text)?
        } else {
            return Err("The proxy URL has text after the IPv6 bracket.".into());
        };
        return Ok((host.to_owned(), port));
    }
    match hostport.rsplit_once(':') {
        Some((host, port_text)) if !host.contains(':') => {
            let port = parse_port(port_text)?;
            Ok((host.to_owned(), port))
        }
        Some(_) => Err("IPv6 proxy hosts must be written in brackets, like [::1]:1080.".into()),
        None => Ok((hostport.to_owned(), default_port)),
    }
}

fn parse_port(text: &str) -> Result<u16, String> {
    let port: u16 = text
        .parse()
        .map_err(|_| "The proxy port is not a number between 1 and 65535.".to_owned())?;
    if port == 0 {
        return Err("The proxy port is not a number between 1 and 65535.".into());
    }
    Ok(port)
}

/// Decodes `%XX` escapes in credentials; malformed escapes are kept literally.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hi = hex_value(bytes[index + 1]);
            let lo = hex_value(bytes[index + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(hi << 4 | lo);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-encodes everything except RFC 3986 unreserved characters so credentials survive
/// being embedded in a URL.
pub fn percent_encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_and_defaults() {
        let spec = ProxySpec::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!(spec.scheme, ProxyScheme::Http);
        assert_eq!(spec.host, "127.0.0.1");
        assert_eq!(spec.port, 8080);
        assert!(spec.username.is_none() && spec.password.is_none());
        assert_eq!(spec.url(), "http://127.0.0.1:8080");

        let bare = ProxySpec::parse("proxy.example:3128").unwrap();
        assert_eq!(bare.scheme, ProxyScheme::Http);
        assert_eq!(bare.host, "proxy.example");
        assert_eq!(bare.port, 3128);

        let https = ProxySpec::parse("https://proxy.example/").unwrap();
        assert_eq!(https.port, 443);
    }

    #[test]
    fn parses_socks_and_credentials_with_redaction() {
        let spec = ProxySpec::parse("socks5://alice:p%40ss%3A1@127.0.0.1:1080").unwrap();
        assert_eq!(spec.scheme, ProxyScheme::Socks5);
        assert!(spec.is_socks());
        assert_eq!(spec.username.as_deref(), Some("alice"));
        assert_eq!(spec.password.as_deref(), Some("p@ss:1"));
        assert_eq!(spec.url(), "socks5://alice:p%40ss%3A1@127.0.0.1:1080");
        let redacted = spec.redacted();
        assert_eq!(redacted, "socks5://alice:***@127.0.0.1:1080");
        assert!(!redacted.contains("p%40ss"));
        assert!(!redacted.contains("p@ss"));
    }

    #[test]
    fn parses_ipv6_and_default_ports() {
        let spec = ProxySpec::parse("socks5h://[::1]:9050").unwrap();
        assert_eq!(spec.host, "::1");
        assert_eq!(spec.port, 9050);
        assert_eq!(spec.authority(), "[::1]:9050");
        assert_eq!(spec.url(), "socks5h://[::1]:9050");
        assert_eq!(ProxySpec::parse("socks5://host").unwrap().port, 1080);
        assert_eq!(ProxySpec::parse("http://host").unwrap().port, 80);
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(ProxySpec::parse("").is_err());
        assert!(ProxySpec::parse("   ").is_err());
        assert!(ProxySpec::parse("ftp://host:21").is_err());
        assert!(ProxySpec::parse("http://host:99999").is_err());
        assert!(ProxySpec::parse("http://host:0").is_err());
        assert!(ProxySpec::parse("http://host:abc").is_err());
        assert!(ProxySpec::parse("http://::1:1080").is_err());
        assert!(ProxySpec::parse("http://[::1:1080").is_err());
        assert!(ProxySpec::parse("http://host/path").is_err());
        assert!(ProxySpec::parse("http://user:pw@host:1/extra").is_err());
        assert!(ProxySpec::parse("http://ho st:1").is_err());
    }

    #[test]
    fn decodes_malformed_escapes_literally() {
        assert_eq!(percent_decode("a%40b%zz%2"), "a@b%zz%2");
        assert_eq!(percent_encode("a b@c:d"), "a%20b%40c%3Ad");
    }
}

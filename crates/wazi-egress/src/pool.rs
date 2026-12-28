//! Proxy pools: a single static proxy, a list of proxies (one per line), or a URL template
//! containing `{session}` that providers use for per-session sticky exits.
//!
//! Parsing never logs or returns credentials in error messages. The resolved active candidate is
//! persisted by the desktop app in `egress.json` so a template's generated session token and a
//! list's selected entry survive relaunches and the Reset usage worker.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::proxy::ProxySpec;

/// Placeholder replaced with a generated session token in template pool entries.
pub const SESSION_PLACEHOLDER: &str = "{session}";
/// Bounded candidate count so a pool rotation can never loop forever.
pub const MAX_CANDIDATES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyPool {
    entries: Vec<String>,
    has_template: bool,
}

impl ProxyPool {
    /// Parses a proxy field: one URL per line, blank lines and `#` comments skipped. A single
    /// entry without `{session}` is a static proxy (not rotatable); multiple entries and/or a
    /// `{session}` template are a rotatable pool.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut entries: Vec<String> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            entries.push(line.to_owned());
        }
        if entries.is_empty() {
            return Err(
                "Enter a proxy URL, or one proxy per line / a URL template containing {session} for a rotating pool."
                    .into(),
            );
        }
        for (index, entry) in entries.iter().enumerate() {
            let probe = entry.replace(SESSION_PLACEHOLDER, "wazi-session-probe");
            if let Err(err) = ProxySpec::parse(&probe) {
                return Err(format!("Proxy pool line {}: {err}", index + 1));
            }
        }
        let has_template = entries.iter().any(|entry| entry.contains(SESSION_PLACEHOLDER));
        Ok(Self { entries, has_template })
    }

    /// Whether this pool can rotate between candidates (more than one entry or a `{session}`
    /// template).
    pub fn rotatable(&self) -> bool {
        self.entries.len() > 1 || self.has_template
    }

    /// Number of configured entries (a template is one entry but has unlimited sessions).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn has_template(&self) -> bool {
        self.has_template
    }

    /// Whether a persisted active URL still belongs to this pool (so an edited pool cannot keep
    /// using a stale candidate).
    pub fn accepts(&self, active: &str) -> bool {
        let active = active.trim();
        if active.is_empty() {
            return false;
        }
        self.entries.iter().any(|entry| {
            if !entry.contains(SESSION_PLACEHOLDER) {
                return entry == active;
            }
            if ProxySpec::parse(active).is_err() {
                return false;
            }
            let parts: Vec<&str> = entry.split(SESSION_PLACEHOLDER).collect();
            let (Some(prefix), Some(suffix)) = (parts.first(), parts.last()) else {
                return false;
            };
            if !active.starts_with(prefix) || !active.ends_with(suffix) {
                return false;
            }
            let Some(rest) = active
                .get(prefix.len()..active.len().saturating_sub(suffix.len()))
            else {
                return false;
            };
            if parts.len() == 2 {
                return !rest.is_empty() && !rest.contains(['/', '@', ' ', '\r', '\n']);
            }
            let middle = parts[1];
            let mut search_from = 0usize;
            while let Some(pos) = rest[search_from..].find(middle) {
                let end = search_from + pos;
                let token = &rest[..end];
                if !token.is_empty()
                    && !token.contains(['/', '@', ' ', '\r', '\n'])
                    && entry.replace(SESSION_PLACEHOLDER, token) == active
                {
                    return true;
                }
                if middle.is_empty() {
                    break;
                }
                let step = rest[end..].chars().next().map(char::len_utf8).unwrap_or(1);
                search_from = end + step;
            }
            false
        })
    }

    /// The entry used before any rotation: the persisted active candidate when it still belongs
    /// to this pool, otherwise the first entry rendered with `token` for templates.
    pub fn initial(&self, active: Option<&str>, token: &str) -> String {
        if let Some(active) = active
            && self.accepts(active)
        {
            return active.trim().to_owned();
        }
        self.render(0, token).unwrap_or_default()
    }

    fn render(&self, index: usize, token: &str) -> Option<String> {
        let entry = self.entries.get(index)?;
        Some(entry.replace(SESSION_PLACEHOLDER, token))
    }

    /// The next candidate after `active` for a list pool, or a fresh session for a template.
    /// `visit` is called for each potential entry in rotation order; returning `Some` stops the
    /// search. Bounded to [`MAX_CANDIDATES`] candidates so a rotation never loops tightly.
    pub fn next_candidates(&self, active: &str, mut visit: impl FnMut(String) -> bool) -> bool {
        let active = active.trim();
        let start = if self.entries.len() > 1 && !self.has_template {
            self.entries
                .iter()
                .position(|entry| entry == active)
                .map(|index| index + 1)
                .unwrap_or(0)
        } else {
            0
        };
        // A template entry can mint a fresh session every time, so a template pool gets the full
        // bounded candidate budget; a plain list walks its entries once.
        let limit = if self.has_template {
            MAX_CANDIDATES
        } else {
            self.entries.len().min(MAX_CANDIDATES)
        };
        for step in 0..limit {
            let index = (start + step) % self.entries.len();
            let candidate = if self.entries[index].contains(SESSION_PLACEHOLDER) {
                self.render(index, &new_session_token())
            } else {
                Some(self.entries[index].clone())
            };
            let Some(candidate) = candidate else { continue };
            if candidate == active {
                continue;
            }
            if visit(candidate) {
                return true;
            }
        }
        false
    }
}

/// Generates an unpredictable-enough per-session token without extra dependencies: wall clock
/// nanoseconds, process id, a process-wide counter, and a mixer. Only printable URL-safe hex is
/// returned so it can be substituted anywhere in a provider's template.
#[allow(clippy::disallowed_methods)] // zero-dep helper crate; uses std wall clock without depending on opencode-platform/kernel
pub fn new_session_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let mut x = nanos ^ (pid.rotate_left(17) << 7) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // splitmix64 finalizer
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    format!("{x:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_single_proxy_is_not_rotatable() {
        let pool = ProxyPool::parse("http://user:pass@127.0.0.1:8080").unwrap();
        assert!(!pool.rotatable());
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.initial(None, "tok"), "http://user:pass@127.0.0.1:8080");
        assert!(pool.accepts("http://user:pass@127.0.0.1:8080"));
        assert!(!pool.accepts("http://127.0.0.1:8080"));
    }

    #[test]
    fn multiline_pool_rotates_in_order_and_skips_active() {
        let pool = ProxyPool::parse(
            "# providers\nhttp://a.example:8080\n\nsocks5://b.example:1080\nhttp://c.example:3128\n",
        )
        .unwrap();
        assert!(pool.rotatable());
        assert!(pool.accepts("socks5://b.example:1080"));
        assert_eq!(pool.initial(Some("socks5://b.example:1080"), "tok"), "socks5://b.example:1080");
        assert_eq!(pool.initial(Some("gone"), "tok"), "http://a.example:8080");
        let mut seen = Vec::new();
        pool.next_candidates("http://a.example:8080", |candidate| {
            seen.push(candidate);
            seen.len() >= 2
        });
        assert_eq!(seen, vec!["socks5://b.example:1080", "http://c.example:3128"]);
    }

    #[test]
    fn template_pool_renders_fresh_sessions_and_accepts_persisted_session() {
        let pool =
            ProxyPool::parse("http://user-session-{session}:secret@gw.example:8080").unwrap();
        assert!(pool.rotatable());
        assert!(pool.has_template());
        let first = pool.initial(None, "abc123");
        assert_eq!(first, "http://user-session-abc123:secret@gw.example:8080");
        assert!(pool.accepts(&first));
        assert!(!pool.accepts("http://user-session-:secret@gw.example:8080"));
        assert!(!pool.accepts("http://other:secret@gw.example:8080"));
        assert_eq!(pool.initial(Some(&first), "unused"), first);
        let mut next = String::new();
        pool.next_candidates(&first, |candidate| {
            next = candidate;
            true
        });
        assert_ne!(next, first);
        assert!(pool.accepts(&next));
    }

    #[test]
    fn template_pool_yields_more_than_one_candidate_per_call() {
        let pool = ProxyPool::parse("http://user-{session}:pass@gw.example:8080").unwrap();
        let first = pool.initial(None, "seed");
        let mut seen = Vec::new();
        pool.next_candidates(&first, |candidate| {
            seen.push(candidate);
            seen.len() >= 3
        });
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|candidate| candidate != &first && pool.accepts(candidate)));
    }

    #[test]
    fn rejects_empty_and_malformed_pools_without_echoing_credentials() {
        assert!(ProxyPool::parse("  \n# only comments\n").is_err());
        let err = ProxyPool::parse("ftp://user:topsecret@host:21").unwrap_err();
        assert!(err.contains("line 1"), "{err}");
        assert!(!err.contains("topsecret"), "{err}");
    }

    #[test]
    fn multi_placeholder_template_round_trips_accepts() {
        let pool =
            ProxyPool::parse("http://user-{session}:pass-{session}@gw.example:8080").unwrap();
        let rendered = pool.initial(None, "tok42");
        assert_eq!(rendered, "http://user-tok42:pass-tok42@gw.example:8080");
        assert!(pool.accepts(&rendered));
        assert!(!pool.accepts("http://user-tok42:pass-other@gw.example:8080"));
        assert!(!pool.accepts("http://user-:pass-@gw.example:8080"));
    }

    #[test]
    fn tokens_are_distinct_url_safe_hex() {
        let a = new_session_token();
        let b = new_session_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}

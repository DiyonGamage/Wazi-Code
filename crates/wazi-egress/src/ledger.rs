//! Persistent egress-bucket and candidate health ledger.
//!
//! OpenCode Zen counts free usage per public egress bucket (IPv4 `/32`, IPv6 `/64`) per UTC
//! day; the exact cap is unpublished. The ledger remembers buckets that answered with a quota
//! exhaustion or an IP reputation block so rotation neither reuses a spent bucket in a tight
//! loop nor forgets what it learned across restarts. Bucket exhaustion is kept until the next
//! UTC midnight plus a conservative grace period and still needs a fresh verified `Works`
//! before promotion. IP-blocked buckets are quarantined longer. Transport failures cool down only
//! the failing candidate (keyed by a non-reversible hash, never with raw credentials), not the
//! bucket.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Conservative grace added after 00:00 UTC before a quota-exhausted bucket is considered again.
pub const QUOTA_GRACE_MS: i64 = 15 * 60_000;
/// IP reputation blocks are quarantined for a full day.
pub const IP_BLOCK_QUARANTINE_MS: i64 = 24 * 60 * 60_000;
/// First candidate cooldown after a transport failure; doubles with consecutive failures.
pub const CANDIDATE_BASE_COOLDOWN_MS: i64 = 60_000;
pub const CANDIDATE_MAX_COOLDOWN_MS: i64 = 10 * 60_000;
const MAX_BUCKETS: usize = 512;
const MAX_CANDIDATES: usize = 256;

#[allow(clippy::disallowed_methods)] // zero-dep helper crate; uses std wall clock without depending on opencode-platform/kernel
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Egress bucket key for a public IP: IPv4 `/32` or IPv6 `/64`. Returns `None` for anything that
/// is not a valid IP address (for example a Cloudflare trace error page).
pub fn bucket_key(ip: &str) -> Option<String> {
    match ip.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => Some(v4.to_string()),
        Ok(std::net::IpAddr::V6(v6)) => {
            let segments = v6.segments();
            Some(format!("{:x}:{:x}:{:x}:{:x}::/64", segments[0], segments[1], segments[2], segments[3]))
        }
        Err(_) => None,
    }
}

/// End of the current UTC day plus [`QUOTA_GRACE_MS`]: the earliest time a quota-exhausted bucket
/// may be retried. The provider's published reset is midnight UTC; the extra grace keeps clocks
/// and server-side timing drift from causing an early tight loop.
pub fn quota_reset_at(now_ms: i64) -> i64 {
    let secs = now_ms.div_euclid(1000);
    let day_start = secs.div_euclid(86_400) * 86_400;
    day_start.saturating_add(86_400).saturating_mul(1000).saturating_add(QUOTA_GRACE_MS)
}

/// Non-reversible candidate key for cooldown tracking: FNV-1a 64-bit over the resolved URL so
/// credentials are never persisted in the ledger.
pub fn candidate_key(url: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in url.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketState {
    /// Quota exhaustion is not retried before this time (next UTC midnight + grace).
    pub quota_until_ms: i64,
    /// IP reputation block is not retried before this time (longer quarantine).
    pub blocked_until_ms: i64,
    pub last_works_ms: i64,
    pub last_limited_ms: i64,
    pub last_blocked_ms: i64,
    pub last_seen_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateState {
    pub cooldown_until_ms: i64,
    pub failures: u32,
    pub last_failure_ms: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Ledger {
    pub buckets: BTreeMap<String, BucketState>,
    pub candidates: BTreeMap<String, CandidateState>,
}

impl Ledger {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { return Self::default() };
        let mut ledger = Self::default();
        if let Some(buckets) = value.get("buckets").and_then(Value::as_object) {
            for (key, item) in buckets {
                if key.is_empty() {
                    continue;
                }
                let state = BucketState {
                    quota_until_ms: item["quotaUntil"].as_i64().unwrap_or(0),
                    blocked_until_ms: item["blockedUntil"].as_i64().unwrap_or(0),
                    last_works_ms: item["lastWorks"].as_i64().unwrap_or(0),
                    last_limited_ms: item["lastLimited"].as_i64().unwrap_or(0),
                    last_blocked_ms: item["lastBlocked"].as_i64().unwrap_or(0),
                    last_seen_ms: item["lastSeen"].as_i64().unwrap_or(0),
                };
                if state.last_seen_ms > 0 || state.last_works_ms > 0 {
                    ledger.buckets.insert(key.clone(), state);
                }
            }
        }
        if let Some(candidates) = value.get("candidates").and_then(Value::as_object) {
            for (key, item) in candidates {
                if key.is_empty() {
                    continue;
                }
                query_candidate_limit(key, item, &mut ledger);
            }
        }
        ledger
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.save_at(path, now_ms())
    }

    pub fn save_at(&self, path: &Path, now: i64) -> Result<(), String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
        let mut copy = self.clone();
        copy.prune(now);
        let mut buckets = serde_json::Map::new();
        for (key, state) in &copy.buckets {
            buckets.insert(
                key.clone(),
                json!({
                    "quotaUntil": state.quota_until_ms,
                    "blockedUntil": state.blocked_until_ms,
                    "lastWorks": state.last_works_ms,
                    "lastLimited": state.last_limited_ms,
                    "lastBlocked": state.last_blocked_ms,
                    "lastSeen": state.last_seen_ms,
                }),
            );
        }
        let mut candidates = serde_json::Map::new();
        for (key, state) in &copy.candidates {
            candidates.insert(
                key.clone(),
                json!({
                    "cooldownUntil": state.cooldown_until_ms,
                    "failures": state.failures,
                    "lastFailure": state.last_failure_ms,
                }),
            );
        }
        let body = json!({ "version": 1, "buckets": buckets, "candidates": candidates }).to_string();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("could not create the ledger folder: {e}"))?;
        }
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
        if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, path).is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, body).map_err(|e| format!("could not save the egress ledger: {e}"))
    }

    fn prune(&mut self, now: i64) {
        let keep_bucket = |state: &BucketState| -> bool {
            state.quota_until_ms > now
                || state.blocked_until_ms > now
                || state.last_works_ms.saturating_add(7 * 86_400_000) > now
        };
        self.buckets.retain(|_, state| keep_bucket(state));
        if self.buckets.len() > MAX_BUCKETS {
            let mut entries: Vec<(String, i64)> = self
                .buckets
                .iter()
                .map(|(key, state)| (key.clone(), state.last_seen_ms))
                .collect();
            entries.sort_by_key(|a| std::cmp::Reverse(a.1));
            let keep: std::collections::BTreeSet<String> =
                entries.into_iter().take(MAX_BUCKETS).map(|(key, _)| key).collect();
            self.buckets.retain(|key, _| keep.contains(key));
        }
        self.candidates.retain(|_, state| state.cooldown_until_ms > now);
        if self.candidates.len() > MAX_CANDIDATES {
            let mut entries: Vec<(String, i64)> = self
                .candidates
                .iter()
                .map(|(key, state)| (key.clone(), state.last_failure_ms))
                .collect();
            entries.sort_by_key(|a| std::cmp::Reverse(a.1));
            let keep: std::collections::BTreeSet<String> =
                entries.into_iter().take(MAX_CANDIDATES).map(|(key, _)| key).collect();
            self.candidates.retain(|key, _| keep.contains(key));
        }
    }

    pub fn bucket(&self, key: &str) -> Option<&BucketState> {
        self.buckets.get(key)
    }

    /// Why a bucket must not be probed right now, if it is still cooling down.
    pub fn bucket_cooling_reason(&self, key: &str, now: i64) -> Option<String> {
        let state = self.buckets.get(key)?;
        if state.blocked_until_ms > now {
            return Some(format!("IP-reputation quarantine until {}", crate_label(state.blocked_until_ms)));
        }
        if state.quota_until_ms > now {
            return Some(format!("quota-exhausted until {}", crate_label(state.quota_until_ms)));
        }
        None
    }

    pub fn mark_works(&mut self, key: &str, now: i64) {
        let state = self.buckets.entry(key.to_owned()).or_default();
        state.quota_until_ms = 0;
        state.blocked_until_ms = 0;
        state.last_works_ms = now;
        state.last_seen_ms = now;
        self.candidates.retain(|_, item| item.cooldown_until_ms > now);
    }

    pub fn mark_quota(&mut self, key: &str, now: i64) {
        let until = quota_reset_at(now);
        let state = self.buckets.entry(key.to_owned()).or_default();
        state.quota_until_ms = state.quota_until_ms.max(until);
        state.last_limited_ms = now;
        state.last_seen_ms = now;
    }

    pub fn mark_ip_blocked(&mut self, key: &str, now: i64) {
        let until = now.saturating_add(IP_BLOCK_QUARANTINE_MS);
        let state = self.buckets.entry(key.to_owned()).or_default();
        state.blocked_until_ms = state.blocked_until_ms.max(until);
        state.last_blocked_ms = now;
        state.last_seen_ms = now;
    }

    pub fn mark_seen(&mut self, key: &str, now: i64) {
        self.buckets.entry(key.to_owned()).or_default().last_seen_ms = now;
    }

    pub fn candidate_cooling(&self, key: &str, now: i64) -> bool {
        self.candidates.get(key).is_some_and(|state| state.cooldown_until_ms > now)
    }

    /// Records a transport failure for one candidate and returns its cooldown deadline.
    pub fn mark_candidate_failure(&mut self, key: &str, now: i64) -> i64 {
        let state = self.candidates.entry(key.to_owned()).or_default();
        state.failures = state.failures.saturating_add(1);
        state.last_failure_ms = now;
        let shift = state.failures.saturating_sub(1).min(4);
        let cooldown = (CANDIDATE_BASE_COOLDOWN_MS << shift).min(CANDIDATE_MAX_COOLDOWN_MS);
        state.cooldown_until_ms = now.saturating_add(cooldown);
        state.cooldown_until_ms
    }

    /// Puts one candidate on a short cooldown (for example, a non-sticky session template)
    /// without touching its bucket.
    pub fn cool_candidate(&mut self, key: &str, now: i64, cooldown_ms: i64) {
        let state = self.candidates.entry(key.to_owned()).or_default();
        state.last_failure_ms = now;
        state.cooldown_until_ms = state.cooldown_until_ms.max(now.saturating_add(cooldown_ms));
    }

    pub fn mark_candidate_ok(&mut self, key: &str) {
        self.candidates.remove(key);
    }
}

fn query_candidate_limit(key: &str, item: &Value, ledger: &mut Ledger) {
    let state = CandidateState {
        cooldown_until_ms: item["cooldownUntil"].as_i64().unwrap_or(0),
        failures: item["failures"].as_u64().unwrap_or(0).min(u64::from(u32::MAX)) as u32,
        last_failure_ms: item["lastFailure"].as_i64().unwrap_or(0),
    };
    if state.cooldown_until_ms > 0 || state.failures > 0 || state.last_failure_ms > 0 {
        ledger.candidates.insert(key.to_owned(), state);
    }
}

fn crate_label(ms: i64) -> String {
    rune_time(ms)
}

/// Renders `YYYY-MM-DD HH:MM UTC` without extra dependencies so 24-hour quarantines remain
/// unambiguous across midnight. The caller's UI has the richer local formatter.
fn rune_time(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    // Howard Hinnant's civil_from_days algorithm (proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_keys_group_ipv4_and_ipv6_prefixes() {
        assert_eq!(bucket_key("203.0.113.9").as_deref(), Some("203.0.113.9"));
        assert_eq!(
            bucket_key("2001:db8:1:2:aaaa:bbbb:cccc:dddd").as_deref(),
            Some("2001:db8:1:2::/64")
        );
        assert_eq!(
            bucket_key("2001:db8:1:2:1111:2222:3333:4444").as_deref(),
            Some("2001:db8:1:2::/64")
        );
        assert_ne!(
            bucket_key("2001:db8:1:2::1"),
            bucket_key("2001:db8:1:3::1")
        );
        assert!(bucket_key("not an ip").is_none());
    }

    #[test]
    fn quota_window_is_next_utc_midnight_plus_grace() {
        // 2026-12-25 23:50:00 UTC
        let now = 1_798_236_600_000;
        let until = quota_reset_at(now);
        assert_eq!(until, (now.div_euclid(86_400_000) + 1) * 86_400_000 + QUOTA_GRACE_MS);
        assert_eq!((until - now) % 60_000, 0);
    }

    #[test]
    fn ledger_marks_buckets_and_candidates_and_persists() {
        let path = std::env::temp_dir().join(format!("wazi-ledger-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let now = 1_798_236_600_000;
        let mut ledger = Ledger::load(&path);
        ledger.mark_quota("203.0.113.9", now);
        ledger.mark_ip_blocked("198.51.100.7", now);
        let first = ledger.mark_candidate_failure(&candidate_key("http://a:8080"), now);
        let second = ledger.mark_candidate_failure(&candidate_key("http://a:8080"), now);
        assert!(second > first);
        assert!(ledger.bucket_cooling_reason("203.0.113.9", now + 1000).is_some());
        assert!(ledger.bucket_cooling_reason("198.51.100.7", now + 23 * 3_600_000).is_some());
        assert!(ledger.bucket_cooling_reason("198.51.100.7", now + 25 * 3_600_000).is_none());
        assert!(ledger.candidate_cooling(&candidate_key("http://a:8080"), now + 1000));
        ledger.save_at(&path, now).unwrap();
        let loaded = Ledger::load(&path);
        assert_eq!(loaded.buckets["203.0.113.9"], ledger.buckets["203.0.113.9"]);
        assert_eq!(loaded.buckets["198.51.100.7"], ledger.buckets["198.51.100.7"]);
        assert!(loaded.candidate_cooling(&candidate_key("http://a:8080"), now + 1000));
        // A fresh verified Works clears the bucket exhaustions.
        ledger.mark_works("203.0.113.9", now + 1000);
        assert!(ledger.bucket_cooling_reason("203.0.113.9", now + 1000).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn expired_quota_bucket_becomes_available_again_without_works_flag() {
        let now = 1_798_236_600_000;
        let mut ledger = Ledger::default();
        ledger.mark_quota("203.0.113.9", now);
        let until = quota_reset_at(now);
        assert!(ledger.bucket_cooling_reason("203.0.113.9", until - 1).is_some());
        assert!(ledger.bucket_cooling_reason("203.0.113.9", until).is_none());
        // Transport failures are scoped to a candidate only.
        let before = ledger.buckets.clone();
        ledger.mark_candidate_failure(&candidate_key("http://b:8080"), now);
        assert_eq!(ledger.buckets, before);
    }
}

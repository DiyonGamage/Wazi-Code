//! Shared registration cooldown for IP rotation.
//!
//! Cloudflare rate-limits `warp-cli registration new` after a handful of resets. When a new
//! registration is refused, every rotation path (in-app WARP/Tor Rotate, automatic rotation,
//! Reset usage and the Windows reset worker) stops immediately and waits for the same deadline
//! instead of hammering Cloudflare. The deadline is persisted under the Wazi data folder so it
//! survives the reset worker closing and reopening the app.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// How long new registrations are paused after Cloudflare refuses one.
pub(crate) const REGISTRATION_COOLDOWN_MS: i64 = 45 * 60_000;
/// Marker text stored as the cooldown reason for a Cloudflare registration refusal.
pub(crate) const REGISTRATION_REFUSED: &str = "Cloudflare refused a new registration";

const FILE: &str = "rotation-cooldown.json";
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cooldown {
    pub(crate) until: i64,
    pub(crate) reason: String,
    pub(crate) set_at: i64,
}

impl Cooldown {
    fn to_json(&self) -> String {
        serde_json::json!({
            "until": self.until,
            "reason": self.reason,
            "setAt": self.set_at,
        })
        .to_string()
    }

    fn from_json(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let until = value["until"].as_i64()?;
        if until <= 0 {
            return None;
        }
        let reason = value["reason"].as_str().unwrap_or("").trim().to_owned();
        let set_at = value["setAt"].as_i64().unwrap_or(0);
        Some(Self { until, reason, set_at })
    }
}

/// Milliseconds since the Unix epoch (wall clock).
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn file_path() -> Option<PathBuf> {
    crate::dirs::data().map(|dir| dir.join(FILE))
}

fn memory() -> &'static Mutex<Option<Cooldown>> {
    static MEMORY: std::sync::OnceLock<Mutex<Option<Cooldown>>> = std::sync::OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(None))
}

fn read_file(path: &Path) -> Option<Cooldown> {
    let text = std::fs::read_to_string(path).ok()?;
    Cooldown::from_json(&text)
}

fn write_file(path: &Path, cooldown: &Cooldown) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, cooldown.to_json()).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(path, cooldown.to_json());
}

/// The unexpired cooldown at `now`, or `None`. An expired cooldown is cleaned up on the way out.
pub(crate) fn active(now: i64) -> Option<Cooldown> {
    let from_file = file_path().and_then(|path| read_file(&path));
    let from_memory = memory().lock().ok().and_then(|guard| guard.clone());
    let found = match (from_file, from_memory) {
        (Some(a), Some(b)) => Some(if a.until >= b.until { a } else { b }),
        (a, b) => a.or(b),
    };
    match found {
        Some(cd) if cd.until > now => Some(cd),
        Some(_) => {
            clear();
            None
        }
        None => None,
    }
}

/// Pauses rotation for [`REGISTRATION_COOLDOWN_MS`] from `now` and persists the deadline.
pub(crate) fn pause(reason: &str, now: i64) -> Cooldown {
    let cooldown = Cooldown {
        until: now.saturating_add(REGISTRATION_COOLDOWN_MS),
        reason: reason.trim().to_owned(),
        set_at: now,
    };
    if let Ok(mut guard) = memory().lock() {
        *guard = Some(cooldown.clone());
    }
    if let Some(path) = file_path() {
        write_file(&path, &cooldown);
    }
    cooldown
}

/// Clears the cooldown (used after a registration succeeded).
pub(crate) fn clear() {
    if let Ok(mut guard) = memory().lock() {
        *guard = None;
    }
    if let Some(path) = file_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// Whole minutes left before rotation is allowed again (at least 1 while still active).
pub(crate) fn minutes_left(now: i64, cooldown: &Cooldown) -> i64 {
    let remaining = cooldown.until.saturating_sub(now);
    if remaining <= 0 {
        return 0;
    }
    ((remaining + 59_999) / 60_000).max(1)
}

/// Local `HH:MM` for a timestamp, e.g. the next time rotation is allowed.
pub(crate) fn time_label(ms: i64) -> String {
    let t = rune::LocalTime::at(ms);
    format!("{:02}:{:02}", t.hour, t.minute)
}

/// Local `Mon D, HH:MM` for diagnostics.
pub(crate) fn datetime_label(ms: i64) -> String {
    let t = rune::LocalTime::at(ms);
    let month = MONTHS.get(t.month.saturating_sub(1) as usize).copied().unwrap_or("");
    format!("{month} {}, {:02}:{:02}", t.day, t.hour, t.minute)
}

fn minutes_text(mins: i64) -> String {
    if mins >= 60 {
        let hours = mins / 60;
        let rest = mins % 60;
        if rest == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {rest} min")
        }
    } else {
        format!("{mins} min")
    }
}

/// Message for a cooldown that is already in effect at `now`.
pub(crate) fn wait_message(cooldown: &Cooldown, now: i64) -> String {
    let reason = if cooldown.reason.is_empty() { REGISTRATION_REFUSED } else { cooldown.reason.as_str() };
    format!(
        "IP rotation is paused until {} ({} left) because {}.",
        time_label(cooldown.until),
        minutes_text(minutes_left(now, cooldown)),
        reason
    )
}

/// Message right after Cloudflare refused a new registration at `now`.
#[allow(dead_code)] // exercised by tests; kept for callers that report a fresh pause
pub(crate) fn pause_message(reason: &str, now: i64) -> String {
    let until = now.saturating_add(REGISTRATION_COOLDOWN_MS);
    let reason = if reason.trim().is_empty() { REGISTRATION_REFUSED } else { reason.trim() };
    format!(
        "IP rotation is paused until {} ({}) because {}.",
        time_label(until),
        minutes_text(REGISTRATION_COOLDOWN_MS / 60_000),
        reason
    )
}

#[cfg(test)]
mod tests {
    use super::{Cooldown, REGISTRATION_COOLDOWN_MS, minutes_left, pause_message, wait_message};

    #[test]
    fn cooldown_round_trips_through_json() {
        let cd = Cooldown { until: 1_700_000_000_000, reason: "Cloudflare refused a new registration".into(), set_at: 1_699_997_300_000 };
        let parsed = Cooldown::from_json(&cd.to_json()).expect("cooldown should parse");
        assert_eq!(parsed, cd);
        assert!(Cooldown::from_json("{}").is_none());
        assert!(Cooldown::from_json("not json").is_none());
    }

    #[test]
    fn counts_remaining_minutes_rounded_up() {
        let cd = Cooldown { until: 100 * 60_000, reason: String::new(), set_at: 0 };
        assert_eq!(minutes_left(0, &cd), 100);
        assert_eq!(minutes_left(99 * 60_000, &cd), 1);
        assert_eq!(minutes_left(100 * 60_000, &cd), 0);
        assert_eq!(minutes_left(200 * 60_000, &cd), 0);
        assert_eq!(REGISTRATION_COOLDOWN_MS, 45 * 60_000);
    }

    #[test]
    fn messages_name_the_next_allowed_time() {
        let now = 1_700_000_000_000;
        let cd = Cooldown { until: now + REGISTRATION_COOLDOWN_MS, reason: "Cloudflare refused a new registration".into(), set_at: now };
        let wait = wait_message(&cd, now);
        assert!(wait.contains("paused until"));
        assert!(wait.contains("45 min left"));
        let msg = pause_message("Cloudflare refused a new registration", now);
        assert!(msg.contains("Cloudflare refused a new registration"));
        assert!(msg.contains("paused until"));
    }
}

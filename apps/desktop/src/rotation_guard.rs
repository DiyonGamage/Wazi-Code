use std::time::{SystemTime, UNIX_EPOCH};

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Milliseconds since the Unix epoch (wall clock).
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Local `HH:MM` for a timestamp.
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

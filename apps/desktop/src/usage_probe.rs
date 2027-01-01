//! Shared OpenCode Zen free-usage probe.
//!
//! Both the in-app Egress router rotation and the Windows Reset usage worker must decide whether
//! a network address can actually use free usage again before they clear a free-limit hold or
//! the saved free-tier sign-in. The probe runs the bundled OpenCode CLI with `run --standalone`
//! against a throwaway profile, so no saved sign-in, config or session database can influence the
//! answer. Each call asks for a random per-call token so the prompt echo can never look like a
//! reply, stops early on a decisive provider error, and requires two clear successes out of three
//! tries.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crate::wazi_router::Route;

const PROBE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const PROBE_TIMEOUT: Duration = Duration::from_secs(25);
const PROBE_OUTPUT_CAP: usize = 32_768;
/// A probe that "works" but takes too long is usually a throttled/bad exit. Reject it so
/// auto-rotation doesn't promote a slow route (speed drops to ~30-50 tok/s). Matches v4 Electron.
const SLOW_PROBE_MS: u64 = 12_000;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Shown whenever a rotation could not find an address with free usage left.
pub(crate) const QUOTA_GUIDANCE: &str = "OpenCode Zen counts free usage per network address (IP bucket, IPv4 /32 or IPv6 /64) per UTC day, shared across all free models; it resets at 00:00 UTC (the exact cap is unpublished). Shared Cloudflare WARP addresses are often already used up, so another WARP rotation may not help today. Wait for the 00:00 UTC reset, switch to another network such as a phone hotspot, add another exit to a proxy pool, or connect a paid provider.";
/// Shown when the provider's edge refused this exit address for IP reputation reasons.
pub(crate) const IP_BLOCK_GUIDANCE: &str = "The provider refused this exit address with an IP-reputation/abuse block. Rotating to a different exit (another proxy-pool entry or Tor) can clear it; the blocked bucket is quarantined for 24 hours so it is not picked again in a tight loop.";
/// Shown when the provider refused free usage for a reason a new IP cannot fix.
pub(crate) const NON_IP_GUIDANCE: &str = "The provider refused free usage for a reason that is not tied to the exit address (free-tier eligibility such as client/fingerprint, region, app version or settings). Rotating IPs cannot fix this, so Wazi stopped instead of burning exits. Update Wazi/OpenCode or connect a paid provider.";

/// What the strict free-usage probe learned about one exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Usage {
    /// Two clean `WC_OK` replies out of three tries: free usage works on this route.
    Works,
    /// `429` / `FreeUsageLimitError`: this egress bucket has spent its free allowance for today.
    QuotaLimited,
    /// `403` IP-reputation/abuse refusal from the provider edge: a different IP can fix it.
    IpBlocked,
    /// `403` / `FreeTierError` or a region/version refusal unrelated to the exit IP: rotation
    /// cannot fix it and must stop.
    NonIpRefusal,
    /// No clear answer (CLI failed, timed out, or the replies did not agree).
    Unverified,
}

#[allow(dead_code)] // shared probe vocabulary; some helpers are exercised by tests and worker summaries
impl Usage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Usage::Works => "free usage works",
            Usage::QuotaLimited => "free-usage quota exhausted",
            Usage::IpBlocked => "IP reputation block",
            Usage::NonIpRefusal => "non-IP free-tier refusal",
            Usage::Unverified => "unverified",
        }
    }

    /// Whether another exit address could change this answer. Only quota exhaustion and IP
    /// reputation blocks are tied to the egress bucket; everything else must never trigger a
    /// rotation.
    pub(crate) fn wants_rotation(self) -> bool {
        matches!(self, Usage::QuotaLimited | Usage::IpBlocked)
    }

    pub(crate) fn guidance(self) -> &'static str {
        match self {
            Usage::QuotaLimited => QUOTA_GUIDANCE,
            Usage::IpBlocked => IP_BLOCK_GUIDANCE,
            Usage::NonIpRefusal => NON_IP_GUIDANCE,
            Usage::Works | Usage::Unverified => "",
        }
    }
}

/// The bundled OpenCode CLI used to check free usage.
pub(crate) fn probe_binary() -> Option<PathBuf> {
    crate::servers::sidecar::probe_binary().filter(|path| path.is_file())
}

/// Two matching decisive replies decide the verdict; one flaky reply never declares free usage
/// restored, limited, blocked or refused by mistake. Stops as soon as two replies agree.
fn verdict(works: u32, quota: u32, ip: u32, non_ip: u32) -> Usage {
    if works >= 2 {
        Usage::Works
    } else if quota >= 2 {
        Usage::QuotaLimited
    } else if ip >= 2 {
        Usage::IpBlocked
    } else if non_ip >= 2 {
        Usage::NonIpRefusal
    } else {
        Usage::Unverified
    }
}

/// Runs the bundled CLI up to three times and needs two matching clear answers to call the route
/// usable, quota-limited, IP-blocked or refused for a non-IP reason.
pub(crate) fn confirm_usage(probe: &Path, route: Route, on_step: &mut dyn FnMut(&str)) -> Usage {
    let mut works = 0u32;
    let mut quota = 0u32;
    let mut ip = 0u32;
    let mut non_ip = 0u32;
    let mut unverified = 0u32;
    for _ in 0..3 {
        let result = test_usage(probe, route.clone());
        match result {
            Usage::Works => works += 1,
            Usage::QuotaLimited => {
                quota += 1;
                if quota == 1 {
                    on_step("free usage is still limited here...");
                }
            }
            Usage::IpBlocked => {
                ip += 1;
                if ip == 1 {
                    on_step("this exit is blocked by an IP-reputation check...");
                }
            }
            Usage::NonIpRefusal => {
                non_ip += 1;
                if non_ip == 1 {
                    on_step("the provider refused free usage for a non-IP reason...");
                }
            }
            Usage::Unverified => unverified += 1,
        }
        let decided = verdict(works, quota, ip, non_ip);
        if decided != Usage::Unverified {
            return decided;
        }
    }
    if unverified > 0 {
        on_step("could not verify free usage with the bundled CLI.");
    }
    verdict(works, quota, ip, non_ip)
}

/// A random per-call answer token. The prompt names it, so the echoed prompt can never be
/// mistaken for an actual model reply. Uses only std so the probe stays dependency-free.
fn probe_token() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos ^ ((u64::from(std::process::id())) << 32) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    format!("WC_{:012x}", x & 0xFFFF_FFFF_FFFF)
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(current) = chars.next() {
        if current == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            while let Some(next) = chars.next() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(current);
    }
    out
}

/// Exact output-line match: the prompt echo contains the token plus surrounding words, so it
/// never satisfies this.
fn has_probe_token(text: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    text.split(['\n', '\r']).any(|raw| {
        strip_ansi(raw)
            .trim()
            .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '*' | '.' | ' '))
            == token
    })
}

fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>, tx: Sender<Vec<u8>>) {
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
}

fn push_output(text: &mut String, chunk: &[u8]) {
    text.push_str(&String::from_utf8_lossy(chunk));
    if text.len() > PROBE_OUTPUT_CAP {
        let mut cut = text.len() - PROBE_OUTPUT_CAP;
        while cut < text.len() && !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
}

fn kill_probe_tree(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    #[cfg(windows)]
    {
        let mut killer = Command::new("taskkill");
        killer
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = killer.status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

const CONTENT_FILTER_MARKERS: &[&str] = &[
    "provider.content-filter",
    "contentpolicy",
    "content filter",
    "content-filter",
    "content_filter",
    "content policy",
    "blocked by content",
    "blocked by safety",
    "safety filter",
    "safety policy",
    "moderation",
];

fn is_content_filter(lower: &str) -> bool {
    CONTENT_FILTER_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// First decisive signal in provider output. Content-filter and safety blocks are never quota,
/// rate-limit, or rotation signals, so they short-circuit to `Unverified` before any other check.
fn early_verdict(text: &str) -> Option<Usage> {
    let lower = text.to_lowercase();
    if is_content_filter(&lower) {
        return Some(Usage::Unverified);
    }
    if is_quota_limited(&lower) {
        return Some(Usage::QuotaLimited);
    }
    if is_non_ip_refusal(&lower) {
        return Some(Usage::NonIpRefusal);
    }
    if is_ip_blocked(&lower) {
        return Some(Usage::IpBlocked);
    }
    None
}

fn apply_cli_proxy_env(cmd: &mut Command, route: Route) {
    cmd.env_remove("WAZI_PROXY");
    match route {
        Route::Proxy(port) => set_cli_proxy(cmd, format!("http://127.0.0.1:{port}")),
        Route::Direct => {
            for key in [
                "ALL_PROXY",
                "all_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "NO_PROXY",
                "no_proxy",
            ] {
                cmd.env_remove(key);
            }
        }
    }
}

fn set_cli_proxy(cmd: &mut Command, proxy: String) {
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        cmd.env(key, &proxy);
    }
    cmd.env_remove("ALL_PROXY").env_remove("all_proxy");
    // Loopback-only bypass: inherited NO_PROXY entries could route provider traffic around the
    // candidate tunnel and make a bad exit look healthy.
    cmd.env("NO_PROXY", "127.0.0.1,localhost,::1")
        .env("no_proxy", "127.0.0.1,localhost,::1");
}

/// Checks whether `word` appears in lowercase `haystack` bounded by non-alphanumeric characters
/// (so `"ip"` does not match `"script"`, `"zip"`, or `"pipeline"`, and `"429"` does not match `"4290"`).
fn contains_word(haystack: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(word) {
        let start = from + rel;
        let end = start + word.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[start..].chars().next().map(char::len_utf8).unwrap_or(1);
        from = start + step;
    }
    false
}

/// The exit bucket's daily free allowance is spent (or the provider is rate-limiting free
/// requests). `429` alone is deliberately not enough: OpenCode also returns plain rate limits.
fn is_quota_limited(lower: &str) -> bool {
    const MARKERS: [&str; 10] = [
        "freeusagelimiterror",
        "free usage limit",
        "free-usage limit",
        "free_usage_limit",
        "freeusagelimit",
        "free usage reached",
        "usage limit reached",
        "daily free limit",
        "free limit reached",
        "quota exhausted",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
        || (contains_word(lower, "429")
            && (contains_word(lower, "free")
                || contains_word(lower, "quota")
                || lower.contains("usage limit")))
}

/// A refusal that a new exit IP cannot fix: free-tier eligibility (client shape/fingerprint,
/// region, app version, config) or similar account/plan refusals.
fn is_non_ip_refusal(lower: &str) -> bool {
    const MARKERS: [&str; 21] = [
        "freetiererror",
        "free tier error",
        "free-tier error",
        "free tier is not available",
        "free tier not available",
        "free_tier_not_available",
        "not available in your region",
        "not available in your country",
        "region not supported",
        "country not supported",
        "unsupported region",
        "unsupported country",
        "unsupported client",
        "client version",
        "update opencode",
        "upgrade opencode",
        "upgrade to a paid",
        "paid plan required",
        "subscription required",
        "fingerprint",
        "invalid client",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// The provider edge refused this exit address for IP-reputation/abuse reasons. A plain `403`
/// without an address-specific marker stays `Unverified` so auth/config errors never rotate.
fn is_ip_blocked(lower: &str) -> bool {
    const MARKERS: [&str; 14] = [
        "ipblocked",
        "ip_blocked",
        "ip blocked",
        "ip address is blocked",
        "ip address has been blocked",
        "ip reputation",
        "address reputation",
        "reputation block",
        "abuse block",
        "abuse detected",
        "error 1020",
        "error code: 1020",
        "access denied |",
        "banned ip",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
        || (contains_word(lower, "ip")
            && (contains_word(lower, "blocked")
                || contains_word(lower, "banned")
                || contains_word(lower, "abuse")))
}

fn classify_with_token(status_ok: bool, text: &str, token: &str) -> Usage {
    if let Some(verdict) = early_verdict(text) {
        return verdict;
    }
    if status_ok && has_probe_token(text, token) {
        Usage::Works
    } else {
        Usage::Unverified
    }
}

#[cfg(test)]
fn classify(status_ok: bool, text: &str) -> Usage {
    classify_with_token(status_ok, text, "WC_OK")
}

/// A per-call throwaway profile directory, so concurrent probes (for example the Egress router's
/// automatic rotation and a Reset usage worker) never share configuration or session state.
fn probe_root() -> PathBuf {
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("wazi-usage-probe-{}-{seq}", std::process::id()))
}

/// Runs `opencode-cli run --standalone` on a throwaway profile so no saved sign-in, config or
/// session database can influence the answer. A random per-call token with exit code 0 means
/// free usage works; a free-limit error means this egress address is still rate-limited. Output
/// is consumed incrementally and a decisive error aborts the probe immediately.
fn test_usage(probe: &Path, route: Route) -> Usage {
    let root = probe_root();
    let _ = std::fs::remove_dir_all(&root);
    for directory in ["data", "config", "state", "cache"] {
        if std::fs::create_dir_all(root.join(directory)).is_err() {
            let _ = std::fs::remove_dir_all(&root);
            return Usage::Unverified;
        }
    }
    let token = probe_token();
    let prompt = format!("Reply with exactly {token} and nothing else.");
    let mut cmd = Command::new(probe);
    cmd.args(["run", "--standalone", "--model", PROBE_MODEL, &prompt])
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"));
    for key in [
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_DB",
        "OPENCODE_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    apply_cli_proxy_env(&mut cmd, route);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        let _ = std::fs::remove_dir_all(&root);
        return Usage::Unverified;
    };
    let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = std::sync::mpsc::channel();
    spawn_reader::<ChildStdout>(child.stdout.take(), tx.clone());
    spawn_reader::<ChildStderr>(child.stderr.take(), tx);

    let started = Instant::now();
    let deadline = started + PROBE_TIMEOUT;
    let mut text = String::new();
    let mut status_ok = false;
    let mut exited = false;
    let mut decided: Option<Usage> = None;
    let mut first_ok_ms: Option<u64> = None;
    while !exited {
        while let Ok(bytes) = rx.try_recv() {
            push_output(&mut text, &bytes);
            if decided.is_none() {
                decided = early_verdict(&text);
            }
            if first_ok_ms.is_none() && has_probe_token(&text, &token) {
                first_ok_ms = Some(started.elapsed().as_millis() as u64);
            }
        }
        if decided.is_some() {
            break;
        }
        match child.try_wait() {
            Ok(Some(done)) => {
                status_ok = done.success();
                exited = true;
            }
            Ok(None) => {}
            Err(_) => exited = true,
        }
        if exited {
            break;
        }
        if Instant::now() >= deadline {
            push_output(
                &mut text,
                format!("\nUsage probe timed out after {} seconds.", PROBE_TIMEOUT.as_secs()).as_bytes(),
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    if exited && decided.is_none() {
        // Readers close the channel after the pipes drain; give them a short bounded window so a
        // fast successful reply is not lost to process-exit scheduling.
        let drain_until = Instant::now() + Duration::from_millis(800);
        loop {
            let left = drain_until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match rx.recv_timeout(left) {
                Ok(bytes) => push_output(&mut text, &bytes),
                Err(_) => break,
            }
        }
    }

    let verdict = decided.unwrap_or_else(|| classify_with_token(status_ok, &text, &token));
    let verdict = if verdict == Usage::Works {
        let elapsed = first_ok_ms.unwrap_or_else(|| started.elapsed().as_millis() as u64);
        if elapsed > SLOW_PROBE_MS {
            // Slow "works" = throttled/bad exit. Don't promote it.
            Usage::Unverified
        } else {
            Usage::Works
        }
    } else {
        verdict
    };
    if decided.is_some() || !exited {
        kill_probe_tree(&mut child);
    }
    let _ = std::fs::remove_dir_all(&root);
    verdict
}

#[cfg(test)]
mod tests {
    use super::{Usage, classify, verdict};

    #[test]
    fn classifies_probe_output() {
        assert_eq!(classify(true, "WC_OK\n"), Usage::Works);
        assert_eq!(classify(false, "WC_OK\n"), Usage::Unverified);
        assert_eq!(classify(true, "something else"), Usage::Unverified);
        assert_eq!(classify(true, "WC_OK\nFreeTierError"), Usage::NonIpRefusal);
    }

    #[test]
    fn classifies_quota_exhaustion() {
        assert_eq!(classify(false, "Error: FreeUsageLimitError: free usage limit reached"), Usage::QuotaLimited);
        assert_eq!(classify(false, "Free usage limit"), Usage::QuotaLimited);
        assert_eq!(classify(false, "HTTP 429: daily free limit reached"), Usage::QuotaLimited);
        // A bare 429 or a transient network error is not proof that the bucket is spent.
        assert_eq!(classify(false, "HTTP 429 Too Many Requests"), Usage::Unverified);
        assert_eq!(classify(false, "connection reset by peer"), Usage::Unverified);
    }

    #[test]
    fn never_treats_content_filter_or_safety_blocks_as_quota() {
        let blocked = "Upstream request failed: [invalid_request_error] Request blocked by content filter: Request blocked by safety: Blocked";
        assert_eq!(classify(false, blocked), Usage::Unverified);
        assert_eq!(classify(false, "Request blocked by content filter"), Usage::Unverified);
        assert_eq!(classify(false, "request blocked by safety: Blocked"), Usage::Unverified);
        assert_eq!(classify(false, "content_filter: ResponsibleAIPolicyViolation"), Usage::Unverified);
    }

    #[test]
    fn classifies_non_ip_refusals_before_ip_blocks() {
        assert_eq!(
            classify(false, "403 Forbidden: FreeTierError: free tier is not available for this client"),
            Usage::NonIpRefusal
        );
        assert_eq!(
            classify(false, "FreeTierError: free usage is not available in your region"),
            Usage::NonIpRefusal
        );
        assert_eq!(classify(false, "client version is no longer supported"), Usage::NonIpRefusal);
        // Even if the edge text mentions an IP, an explicit FreeTierError must not rotate.
        assert_eq!(
            classify(false, "403 FreeTierError from edge (client ip shape rejected)"),
            Usage::NonIpRefusal
        );
    }

    #[test]
    fn classifies_ip_reputation_blocks() {
        assert_eq!(
            classify(false, "403 Forbidden: IP address is blocked by provider reputation rules"),
            Usage::IpBlocked
        );
        assert_eq!(classify(false, "Cloudflare error 1020: Access denied"), Usage::IpBlocked);
        assert_eq!(classify(false, "abuse detected from this ip address"), Usage::IpBlocked);
        // A plain 403 without an address-specific marker must not burn exits.
        assert_eq!(classify(false, "403 Forbidden"), Usage::Unverified);
        assert_eq!(classify(false, "403: invalid api key"), Usage::Unverified);
        // Substrings containing "ip" or "429" inside unrelated words/numbers must not misclassify.
        assert_eq!(classify(false, "the script is blocked by local policy"), Usage::Unverified);
        assert_eq!(classify(false, "pipeline description: abuse check"), Usage::Unverified);
        assert_eq!(classify(false, "free memory: 4290 MB"), Usage::Unverified);
    }

    #[test]
    fn two_matching_replies_decide_and_disagreement_is_unverified() {
        assert_eq!(verdict(2, 0, 0, 0), Usage::Works);
        assert_eq!(verdict(1, 2, 0, 0), Usage::QuotaLimited);
        assert_eq!(verdict(1, 1, 2, 0), Usage::IpBlocked);
        assert_eq!(verdict(0, 1, 0, 2), Usage::NonIpRefusal);
        assert_eq!(verdict(1, 0, 0, 0), Usage::Unverified);
        assert_eq!(verdict(1, 1, 0, 0), Usage::Unverified);
        assert_eq!(verdict(0, 0, 0, 0), Usage::Unverified);
    }

    #[test]
    fn only_bucket_refusals_want_rotation() {
        assert!(!Usage::Works.wants_rotation());
        assert!(Usage::QuotaLimited.wants_rotation());
        assert!(Usage::IpBlocked.wants_rotation());
        assert!(!Usage::NonIpRefusal.wants_rotation());
        assert!(!Usage::Unverified.wants_rotation());
        assert!(Usage::QuotaLimited.guidance().contains("00:00 UTC"));
        assert!(Usage::IpBlocked.guidance().contains("24 hours"));
        assert!(Usage::NonIpRefusal.guidance().contains("not tied to the exit address"));
    }
}

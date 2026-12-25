//! Shared OpenCode Zen free-usage probe.
//!
//! Both the in-app Egress router rotation and the Windows Reset usage worker must decide whether
//! a network address can actually use free usage again before they clear a free-limit hold or
//! the saved free-tier sign-in. The probe runs the bundled OpenCode CLI with `run --standalone`
//! against a throwaway profile, so no saved sign-in, config or session database can influence the
//! answer. Two clear `WC_OK` successes out of three tries are required.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{ChildStderr, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use crate::wazi_router::Route;

const PROBE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const PROBE_PROMPT: &str = "Reply with exactly WC_OK and nothing else.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Shown whenever a rotation could not find an address with free usage left.
pub(crate) const QUOTA_GUIDANCE: &str = "OpenCode Zen counts free usage per network address (IP) per UTC day, shared across all free models; it resets at 00:00 UTC. Shared Cloudflare WARP addresses are often already used up, so another rotation may not help today. Wait for the 00:00 UTC reset, switch to another network such as a phone hotspot, or connect a paid provider.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Usage {
    /// Two clean `WC_OK` replies out of three tries: free usage works on this route.
    Works,
    /// The provider answered with a free-usage-limit refusal on this route.
    Limited,
    /// No clear answer (CLI failed, timed out, or only one success).
    Unverified,
}

/// The bundled OpenCode CLI used to check free usage.
pub(crate) fn probe_binary() -> Option<PathBuf> {
    crate::servers::sidecar::probe_binary().filter(|path| path.is_file())
}

/// Runs the bundled CLI up to three times and needs two clear successes to call the route usable,
/// so a single flaky reply never declares free usage restored or limited by mistake.
pub(crate) fn confirm_usage(probe: &Path, route: Route, on_step: &mut dyn FnMut(&str)) -> Usage {
    let mut successes = 0u32;
    let mut limited = false;
    let mut unverified = false;
    let mut told_limited = false;
    for _ in 0..3 {
        match test_usage(probe, route.clone()) {
            Usage::Works => {
                successes += 1;
                if successes >= 2 {
                    return Usage::Works;
                }
            }
            Usage::Limited => {
                limited = true;
                if !told_limited && successes == 0 {
                    told_limited = true;
                    on_step("free usage is still limited here...");
                }
            }
            Usage::Unverified => unverified = true,
        }
    }
    if limited {
        Usage::Limited
    } else {
        if unverified {
            on_step("could not verify free usage with the bundled CLI.");
        }
        Usage::Unverified
    }
}

fn read_pipe<R: Read + Send + 'static>(pipe: Option<R>) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    })
}

fn apply_cli_proxy_env(cmd: &mut Command, route: Route) {
    cmd.env_remove("WAZI_PROXY");
    match route {
        Route::Proxy(port) => set_cli_proxy(cmd, format!("http://127.0.0.1:{port}")),
        Route::Url(url) => set_cli_proxy(cmd, url),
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
    let mut parts: Vec<String> = Vec::new();
    for key in ["NO_PROXY", "no_proxy"] {
        if let Ok(value) = std::env::var(key) {
            for piece in value.split(',') {
                let piece = piece.trim();
                if !piece.is_empty()
                    && piece != "*"
                    && !parts.iter().any(|part| part.eq_ignore_ascii_case(piece))
                {
                    parts.push(piece.to_owned());
                }
            }
        }
    }
    for loopback in ["127.0.0.1", "localhost", "::1"] {
        if !parts.iter().any(|part| part.eq_ignore_ascii_case(loopback)) {
            parts.push(loopback.to_owned());
        }
    }
    let joined = parts.join(",");
    cmd.env("NO_PROXY", &joined).env("no_proxy", &joined);
}

fn classify(status_ok: bool, text: &str) -> Usage {
    let lower = text.to_lowercase();
    if lower.contains("free usage limit") || lower.contains("freeusagelimiterror") {
        return Usage::Limited;
    }
    if status_ok && text.contains("WC_OK") {
        Usage::Works
    } else {
        Usage::Unverified
    }
}

/// Runs `opencode-cli run --standalone` on a throwaway profile so no saved sign-in, config or
/// session database can influence the answer. `WC_OK` with exit code 0 means free usage works;
/// a free-limit error means this egress address is still rate-limited.
fn test_usage(probe: &Path, route: Route) -> Usage {
    let root = std::env::temp_dir().join("wazi-usage-probe");
    let _ = std::fs::remove_dir_all(&root);
    for directory in ["data", "config", "state", "cache"] {
        if std::fs::create_dir_all(root.join(directory)).is_err() {
            return Usage::Unverified;
        }
    }
    let mut cmd = Command::new(probe);
    cmd.args(["run", "--standalone", "--model", PROBE_MODEL, PROBE_PROMPT])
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
    ] {
        cmd.env_remove(key);
    }
    apply_cli_proxy_env(&mut cmd, route);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else { return Usage::Unverified };
    let out_reader = read_pipe::<ChildStdout>(child.stdout.take());
    let err_reader = read_pipe::<ChildStderr>(child.stderr.take());
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(done)) => {
                status = Some(done);
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut text = String::new();
    if let Some(reader) = out_reader
        && let Ok(bytes) = reader.join()
    {
        text.push_str(&String::from_utf8_lossy(&bytes));
    }
    text.push('\n');
    if let Some(reader) = err_reader
        && let Ok(bytes) = reader.join()
    {
        text.push_str(&String::from_utf8_lossy(&bytes));
    }
    classify(status.is_some_and(|done| done.success()), &text)
}

#[cfg(test)]
mod tests {
    use super::{Usage, classify};

    #[test]
    fn classifies_probe_output() {
        assert_eq!(classify(true, "WC_OK\n"), Usage::Works);
        assert_eq!(classify(false, "WC_OK\n"), Usage::Unverified);
        assert_eq!(classify(true, "Error: FreeUsageLimitError: free usage limit reached"), Usage::Limited);
        assert_eq!(classify(false, "Free usage limit"), Usage::Limited);
        assert_eq!(classify(true, "something else"), Usage::Unverified);
    }
}

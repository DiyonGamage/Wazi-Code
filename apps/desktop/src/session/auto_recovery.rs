use std::time::Duration;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::Tx;

use crate::{App, Route};

pub(crate) static AUTO_RECOVERY: Slot<AutoRecovery> = Slot::new();

const RETRY_DELAY_MS: i64 = 2_500;
const MAX_OVERLOAD_ATTEMPTS: u32 = 4;

#[derive(Clone, Debug, Default)]
pub(crate) struct AutoRecovery {
    overload: Attempt,
    content: Attempt,
}

#[derive(Clone, Debug, Default)]
struct Attempt {
    error_id: String,
    attempts: u32,
    due_ms: i64,
    warned: bool,
    stripped_jb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Overload,
    ContentFilter,
}

fn is_content_filter(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "provider.content-filter",
        "content_filter",
        "content-filter",
        "content filter",
        "contentpolicy",
        "content policy",
        "blocked by content",
        "blocked by safety",
        "safety filter",
        "safety policy",
        "moderation",
        "responsibleaipolicyviolation",
        "request blocked by content",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn is_quota(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "freeusagelimiterror",
        "free usage limit",
        "usage limit reached",
        "usage limit exceeded",
        "insufficient_quota",
        "quota exceeded",
        "provider.free-limit",
        "provider.go-limit",
        "provider.budget-limit",
        "provider.chatgpt-limit",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn is_context_overflow(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "context length",
        "prompt is too long",
        "too many tokens",
        "maximum context",
        "max context",
        "token limit",
        "reduce the length",
        "request too large",
        "payload too large",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn is_transient_overload(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    if is_content_filter(&m) || is_quota(&m) || is_context_overflow(&m) {
        return false;
    }
    [
        "overload",
        "overloaded",
        "at capacity",
        "high demand",
        "service unavailable",
        "temporarily unavailable",
        "internal server error",
        "bad gateway",
        "gateway timeout",
        "upstream timeout",
        "upstream connect",
        "connection reset",
        "connection closed",
        "fetch failed",
        "network error",
        "econnreset",
        "etimedout",
        "server busy",
        "server is busy",
        "too many requests",
        "rate limit",
        "throttl",
        " 503",
        " 529",
        "503 ",
        "529 ",
        "http 503",
        "http 529",
        "status 503",
        "status 529",
        "status: 503",
        "status: 529",
        "try again",
        "retry later",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn classify(msg: &str) -> Option<Kind> {
    if is_content_filter(msg) {
        return Some(Kind::ContentFilter);
    }
    if is_transient_overload(msg) {
        return Some(Kind::Overload);
    }
    None
}

fn active_session(s: &App) -> Option<String> {
    match &*s.route {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Assistant,
    Compaction,
}

fn last_assistant_error(s: &App, session: &str) -> Option<(String, String, Source)> {
    let t = s.transcripts.get(session)?;
    for m in t.messages.iter().rev() {
        match m {
            opencode_kit::model::Message::Assistant(a) => {
                if let Some(err) = a.error().filter(|e| !e.trim().is_empty()) {
                    return Some((a.id.clone(), err.to_owned(), Source::Assistant));
                }
                return None;
            }
            opencode_kit::model::Message::User { .. } => return None,
            opencode_kit::model::Message::Compaction(c) => {
                if c.status == opencode_kit::model::CompactionStatus::Failed {
                    let err = c
                        .error
                        .as_ref()
                        .map(|(k, m)| if m.is_empty() { k.clone() } else { format!("{k}: {m}") })
                        .unwrap_or_else(|| "compaction failed".to_owned());
                    return Some((c.id.clone(), err, Source::Compaction));
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

fn can_auto_send(s: &App, session: &str) -> bool {
    if s.busy(session) {
        return false;
    }
    if !s.composer.text.is_empty() {
        return false;
    }
    if s.composer_ext.attach.any() || s.kernel.slots.get(&crate::quote::QUOTE).any() {
        return false;
    }
    if s.has_pending_draft_blobs() {
        return false;
    }
    if s.settings_open() {
        return false;
    }
    true
}

fn clear(slot: &mut AutoRecovery) {
    slot.overload = Attempt::default();
    slot.content = Attempt::default();
}

fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let Some(session) = active_session(s) else {
        let slot = s.kernel.slots.get_mut(&AUTO_RECOVERY);
        clear(slot);
        return false;
    };

    let tail = last_assistant_error(s, &session);
    let Some((err_id, err_msg, source)) = tail else {
        let has_state = {
            let slot = s.kernel.slots.get(&AUTO_RECOVERY);
            !slot.overload.error_id.is_empty() || !slot.content.error_id.is_empty()
        };
        if has_state {
            clear(s.kernel.slots.get_mut(&AUTO_RECOVERY));
            return true;
        }
        return false;
    };

    let Some(kind) = classify(&err_msg) else {
        return false;
    };

    let now = *s.now_ms;

    match kind {
        Kind::Overload => {
            let (same, attempts, warned, due_ms) = {
                let a = &s.kernel.slots.get(&AUTO_RECOVERY).overload;
                (a.error_id == err_id, a.attempts, a.warned, a.due_ms)
            };

            if !same {
                let slot = s.kernel.slots.get_mut(&AUTO_RECOVERY);
                slot.overload = Attempt { error_id: err_id.clone(), attempts: 0, due_ms: 0, warned: false, stripped_jb: false };
                slot.content = Attempt::default();
            }

            if attempts >= MAX_OVERLOAD_ATTEMPTS {
                return false;
            }

            if !warned {
                let msg = if source == Source::Compaction {
                    "Compaction hit a temporary provider overload. Wazi will retry automatically."
                } else {
                    "Provider is overloaded or temporarily unavailable (503/529). Wazi will retry automatically."
                };
                crate::status_toast::say(s, "Server busy", msg);
                s.kernel.slots.get_mut(&AUTO_RECOVERY).overload.warned = true;
            }

            if source == Source::Compaction {
                // Don't auto-spam compaction commands; show guidance only.
                return false;
            }

            if due_ms == 0 {
                let next = now + RETRY_DELAY_MS + (i64::from(attempts) * 1500);
                s.kernel.slots.get_mut(&AUTO_RECOVERY).overload.due_ms = next;
                tx.wake_after(Duration::from_millis(RETRY_DELAY_MS as u64));
                return false;
            }
            if now < due_ms {
                let wait = (due_ms - now).clamp(100, 30_000) as u64;
                tx.wake_after(Duration::from_millis(wait));
                return false;
            }
            if !can_auto_send(s, &session) {
                tx.wake_after(Duration::from_millis(500));
                return false;
            }

            // Auto-continue: same as usage reset continue pattern.
            *s.composer = rune::TextEdit::new("continue");
            s.submit_mode(crate::session::inbox::send::SubmitMode::Default, tx);
            if s.composer.text.is_empty() {
                let a = &mut s.kernel.slots.get_mut(&AUTO_RECOVERY).overload;
                a.attempts += 1;
                a.due_ms = 0;
            } else {
                // submit was blocked; clear injected draft and retry later
                *s.composer = rune::TextEdit::new("");
                s.kernel.slots.get_mut(&AUTO_RECOVERY).overload.due_ms = now + 1000;
                tx.wake_after(Duration::from_millis(1000));
            }
            true
        }
        Kind::ContentFilter => {
            let (same, warned, stripped) = {
                let a = &s.kernel.slots.get(&AUTO_RECOVERY).content;
                (a.error_id == err_id, a.warned, a.stripped_jb)
            };

            if !same {
                let slot = s.kernel.slots.get_mut(&AUTO_RECOVERY);
                slot.content = Attempt { error_id: err_id.clone(), attempts: 0, due_ms: 0, warned: false, stripped_jb: false };
                slot.overload = Attempt::default();
            }

            if !warned {
                let msg = if source == Source::Compaction {
                    "Compaction was blocked by the provider safety filter. Wazi removed the jailbreak. Rephrase if needed, then run /compact again."
                } else {
                    "Provider blocked this request. Wazi removed the jailbreak for this model. Edit/rephrase the blocked message and retry (or use Remove & refresh)."
                };
                crate::status_toast::say(s, "Blocked by safety filter", msg);
                s.kernel.slots.get_mut(&AUTO_RECOVERY).content.warned = true;
            }

            if !stripped {
                let removed = crate::jailbreak::disable_after_content_block(s);
                let slot = s.kernel.slots.get_mut(&AUTO_RECOVERY);
                slot.content.stripped_jb = true;
                if removed {
                    crate::status_toast::say(s, "Jailbreak", "Jailbreak removed. Retry without it.");
                }
                tx.wake_after(Duration::from_millis(1000));
                return true;
            }

            false
        }
    }
}

pub struct AutoRecoveryFeature;

impl Feature<App> for AutoRecoveryFeature {
    fn id(&self) -> &'static str {
        "feature.auto_recovery"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&AUTO_RECOVERY);
        builder
            .schedule(crate::tick::stage::INGEST_HYDRATE, "auto_recovery.poll", poll)
            .after("usage_reset.poll");
    }
}

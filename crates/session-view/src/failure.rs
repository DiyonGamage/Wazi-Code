//! Provider failure classification and user-facing copy.
//!
//! The cascade mirrors Wazi Code 3.0's `classifyProviderFailure` and `providerCodes`
//! (`packages/ai/src/provider-error.ts`, `packages/ai/src/utils/provider-codes.ts`) so every
//! provider envelope the server relays classifies the same way Electron does, then Wazi's wire
//! kinds take precedence where the server already knows the failure's shape. The patterns that
//! need structure are small scanners over a lowercased copy, no regex dependency.

use serde_json::Value;
/// How a provider step failure is shown in the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    ContentFilter,
    ContextOverflow,
    PayloadTooLarge,
    Quota,
    Auth,
    RateLimit,
    Network,
    Provider,
    InvalidRequest,
    NoRoute,
    Unsupported,
    InvalidOutput,
    Unknown,
}

// OpenCode Zen reports account caps as typed 429/402 errors that are not throttles.
const QUOTA_CODES: &[&str] = &[
    "insufficient_quota",
    "usage_not_included",
    "billing_error",
    "gousagelimiterror",
    "budgetlimiterror",
    "freeusagelimiterror",
    "creditlimitexceeded",
];

// Google reports an invalid API key as HTTP 400 INVALID_ARGUMENT with this `details[].reason`.
// Z.ai's Responses API reports account and plan rejections mid-stream as `permission_denied`.
const AUTH_CODES: &[&str] = &["authentication_error", "permission_error", "permission_denied", "api_key_invalid"];

const SERVER_CODES: &[&str] = &[
    "api_error",
    "internal_error",
    "internalserverexception",
    "modelstreamerrorexception",
    "overloaded_error",
    "server_error",
    "server_is_overloaded",
    "slow_down",
    "serviceunavailableexception",
];

// `invalid_request` is the Vercel AI Gateway's code for an upstream request rejection.
const INVALID_REQUEST_CODES: &[&str] = &[
    "model_not_found",
    "invalid_prompt",
    "invalid_request",
    "invalid_request_error",
    "validationexception",
];

// Azure OpenAI reports `content_filter` with `innererror.code` ResponsibleAIPolicyViolation.
// OpenRouter tags provider failures with a typed `error_type`; its Responses skin also emits
// `image_content_policy_violation` as the native code. Alibaba Model Studio reports moderation
// rejections as `DataInspectionFailed`. OpenAI Images reports `moderation_blocked`.
const CONTENT_POLICY_CODES: &[&str] = &[
    "content_filter",
    "content_moderation",
    "responsibleaipolicyviolation",
    "content_policy_violation",
    "image_content_policy_violation",
    "refusal",
    "datainspectionfailed",
    "moderation_blocked",
];

// Strong content-policy wording on the provider's own explanation, checked regardless of HTTP
// status so a safety block mislabelled as a 5xx, quota or throttle still reads as a block.
// Phrase-only on purpose: structured tokens such as `content_filter` or `moderation_blocked`
// are matched as envelope codes (`CONTENT_POLICY_CODES`) or a gateway `[code]` label, so an
// ordinary "Unknown parameter: content_filter" rejection is not misread as a safety block.
const WALL_TEXT: &[&str] = &[
    "violating our usage policy",
    "blocked by content filtering policy",
    "blocked by content filter",
    "rejected as a result of our safety system",
    "rejected by the safety system",
    "detected potentially unsafe or sensitive content",
    "blocked by safety",
    "flagged as potentially violating",
];

const NETWORK_TEXT: &[&str] = &[
    "cert_not_yet_valid",
    "certificate",
    "self-signed",
    "self signed",
    "unknown issuer",
    "x509",
    "tls handshake",
    "tls error",
    "tls:",
    "tls ",
    "ssl error",
    "ssl:",
    "ssl ",
    "dns error",
    "dns:",
    "dns ",
    "failed to lookup address",
    "name or service not known",
    "no such host",
    "enotfound",
    "connection refused",
    "connection reset",
    "connection closed",
    "connection aborted",
    "connection timed out",
    "connection failed",
    "connect timeout",
    "connect error",
    "connect failed",
    "failed to connect",
    "unable to connect",
    "could not connect",
    "timed out",
    "timeout",
    "etimedout",
    "network is unreachable",
    "network unreachable",
    "host is unreachable",
    "no route to host",
    "econnrefused",
    "econnreset",
    "ehostunreach",
    "enetunreach",
    "broken pipe",
    "unexpected eof",
    "socket hang up",
    "error sending request",
    "send request failed",
];

/// Classifies a failed step from its wire `kind`, HTTP `status`, message and response `body`.
///
/// Direct wire kinds (limits, auth, rate limits, transport, routing, unsupported operations and
/// invalid output) are trusted unless the provider's message carries content-policy evidence.
/// Every ambiguous kind runs Electron's full cascade so a mislabelled refusal still lands in the
/// right class.
pub fn classify_failure(kind: &str, status: Option<u16>, message: &str, body: Option<&str>) -> FailureClass {
    let body = body.unwrap_or("");
    let codes = collect_codes(message, body);
    let text = if body.is_empty() { message.to_lowercase() } else { format!("{message}\n{body}").to_lowercase() };
    let msg = message.to_lowercase();
    let content = content_evidence(&codes, &msg);

    match kind {
        "provider.content-filter" => return FailureClass::ContentFilter,
        "provider.free-limit" | "provider.go-limit" | "provider.budget-limit" | "provider.model-budget-limit"
        | "provider.chatgpt-limit" | "provider.go-access" | "provider.quota" => {
            return if content { FailureClass::ContentFilter } else { FailureClass::Quota };
        }
        "provider.auth" => return if content { FailureClass::ContentFilter } else { FailureClass::Auth },
        "provider.rate-limit" => return if content { FailureClass::ContentFilter } else { FailureClass::RateLimit },
        "provider.transport" | "provider.timeout" => {
            return if content { FailureClass::ContentFilter } else { FailureClass::Network };
        }
        "provider.no-route" => return if content { FailureClass::ContentFilter } else { FailureClass::NoRoute },
        "provider.unsupported-operation" => {
            return if content { FailureClass::ContentFilter } else { FailureClass::Unsupported };
        }
        "provider.invalid-output" => {
            return if content { FailureClass::ContentFilter } else { FailureClass::InvalidOutput };
        }
        _ => {}
    }

    let client_scoped = status.is_none_or(|s| (400..500).contains(&s));
    let has_code = |set: &[&str]| codes.iter().any(|c| set.contains(&c.as_str()));
    let context_code = has_code(&["context_length_exceeded", "model_context_window_exceeded", "request_too_large"]);
    let throttling_code = codes.iter().any(|c| c == "throttlingexception");

    if client_scoped
        && (context_code || (status != Some(429) && !throttling_code && is_context_overflow(&text)))
    {
        return FailureClass::ContextOverflow;
    }
    if status == Some(413) || is_payload_too_large(&text) {
        return FailureClass::PayloadTooLarge;
    }
    if content {
        return FailureClass::ContentFilter;
    }
    if status == Some(402) || has_code(QUOTA_CODES) || (status == Some(429) && quota_text(&text)) {
        return FailureClass::Quota;
    }
    if matches!(status, Some(401 | 403)) || has_code(AUTH_CODES) || (status == Some(400) && text.contains("incorrect api key provided")) {
        return FailureClass::Auth;
    }
    if status == Some(429)
        || codes.iter().any(|c| c.contains("rate_limit") || c == "too_many_requests" || c == "throttlingexception")
        || rate_limit_text(&text)
    {
        return FailureClass::RateLimit;
    }
    let has_invalid_code = has_code(INVALID_REQUEST_CODES);
    let has_server_code = has_code(SERVER_CODES) || codes.iter().any(|c| c.contains("exhausted") || c.contains("unavailable"));
    if matches!(status, Some(408 | 409))
        || status.is_some_and(|s| s >= 500)
        // Server codes and phrasing only decide when no HTTP status contradicts them: gateways
        // such as OpenCode Zen substitute `server_error` for codes they do not forward.
        || (status.is_none_or(|s| s < 400) && ((!has_invalid_code && server_error_text(&text)) || has_server_code))
    {
        return FailureClass::Provider;
    }
    if has_invalid_code {
        return FailureClass::InvalidRequest;
    }
    if let Some(s) = status && (400..500).contains(&s) {
        return FailureClass::InvalidRequest;
    }
    if NETWORK_TEXT.iter().any(|p| text.contains(p)) {
        return FailureClass::Network;
    }
    if kind == "provider.invalid-request" {
        return FailureClass::InvalidRequest;
    }
    if kind.starts_with("provider.") {
        return FailureClass::Provider;
    }
    FailureClass::Unknown
}

fn content_evidence(codes: &[String], msg: &str) -> bool {
    codes.iter().any(|c| CONTENT_POLICY_CODES.contains(&c.as_str())) || wall_content_text(msg)
}

fn wall_content_text(msg: &str) -> bool {
    WALL_TEXT.iter().any(|p| msg.contains(p)) || content_policy_phrase(msg)
}

fn content_policy_phrase(s: &str) -> bool {
    any_after(s, "content", |after| {
        after.starts_with("policy") || strip_dash_underscore_space(after).starts_with("policy")
    })
}

mod matchers;

use matchers::{
    any_after, collect_codes, is_context_overflow, is_payload_too_large, quota_text, rate_limit_text, server_error_text,
    strip_dash_underscore_space,
};

// ---------------------------------------------------------------------------------------------
// Message cleaning and copy

/// Parses `text` as a JSON error envelope: a JSON object, a JSON string holding one, or the
/// first `{` through the last `}` around one. Returns `None` for anything that is not an object.
fn envelope_json(text: &str) -> Option<Value> {
    fn read(v: &str) -> Option<Value> {
        let first: Value = serde_json::from_str(v).ok()?;
        match first.as_str() {
            Some(inner) => serde_json::from_str(inner.trim()).ok(),
            None => Some(first),
        }
    }
    let json = read(text).or_else(|| {
        let (a, b) = (text.find('{')?, text.rfind('}')?);
        (b > a).then(|| read(&text[a..=b])).flatten()
    });
    json.filter(Value::is_object)
}

/// The provider's own explanation from `message`, or `None` when `message` is a JSON envelope
/// that carries no usable message string. Plain (non-envelope) messages come back as-is.
fn extract_message(message: &str) -> Option<String> {
    let text = message.strip_prefix("Error:").unwrap_or(message).trim();
    let Some(env) = envelope_json(text) else { return Some(message.to_owned()) };
    let non_blank = |v: Option<&Value>| {
        v.and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_owned)
    };
    let first_error = || -> Option<String> {
        let list = env.get("errors")?.as_array()?;
        non_blank(list.first()?.get("message"))
    };
    let e = env.get("error");
    if let Some(obj) = e.filter(|v| v.is_object()) {
        let field = |k: &str| non_blank(obj.get(k));
        return match (field("type"), field("message")) {
            (Some(t), Some(m)) => Some(format!("{t}: {m}")),
            (None, Some(m)) => Some(m),
            (Some(t), None) => Some(t),
            (None, None) => field("code")
                .or_else(|| non_blank(env.get("message")))
                .or_else(|| field("detail"))
                .or_else(first_error),
        };
    }
    if let Some(m) = non_blank(e) {
        return Some(m);
    }
    non_blank(env.get("message"))
        .or_else(|| non_blank(env.get("Message")))
        .or_else(|| non_blank(env.get("detail")))
        .or_else(first_error)
}

/// A provider's JSON error envelope as `type: message`, with the common body message layouts
/// Electron reads (`error.message`, `error`, `message`, `Message`, `detail`, `errors[0].message`).
/// Falls back to the original text when no envelope or no usable message is present.
pub fn unwrap_error(message: &str) -> String {
    extract_message(message).unwrap_or_else(|| message.to_owned())
}

/// The cleaned provider explanation for an unknown failure; empty when the envelope has no
/// usable message, so callers can fall back to the generic unknown copy instead of raw JSON.
pub fn failure_detail(raw: &str) -> String {
    extract_message(raw).map(|m| clean_error_message(&m)).unwrap_or_default()
}

/// Removes transport wrappers a gateway adds around the provider's own message, collapses
/// whitespace and bounds the result to one short line.
pub fn clean_error_message(message: &str) -> String {
    let mut text = message.trim();
    if let Some(rest) = text.strip_prefix("Error:") {
        text = rest.trim_start();
    }
    if let Some(rest) = text.strip_prefix("Upstream request failed:") {
        text = rest.trim_start();
    }
    if let Some(rest) = text.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let tag = &rest[..end];
        if !tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            text = rest[end + 1..].trim_start();
        }
    }
    if let Some(rest) = text.strip_prefix("invalid_request_error:") {
        text = rest.trim_start();
    }
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        let space = ch.is_whitespace();
        if space && last_space {
            continue;
        }
        out.push(if space { ' ' } else { ch });
        last_space = space;
    }
    let out = out.trim();
    if out.chars().count() > 220 {
        let mut short: String = out.chars().take(219).collect();
        short.push('\u{2026}');
        short
    } else {
        out.to_owned()
    }
}

/// Short title for a failure class, used in error cards and the retry lane.
pub fn failure_title(class: FailureClass) -> Option<&'static str> {
    use opencode_i18n::t;
    Some(match class {
        FailureClass::ContentFilter => t!("rune.wazi.error.blocked.title"),
        FailureClass::ContextOverflow => t!("rune.wazi.error.context.title"),
        FailureClass::PayloadTooLarge => t!("rune.wazi.error.payloadTooLarge.title"),
        FailureClass::Quota => t!("rune.wazi.error.quota.title"),
        FailureClass::Auth => t!("rune.wazi.error.auth.title"),
        FailureClass::RateLimit => t!("rune.wazi.error.rateLimit.title"),
        FailureClass::Network => t!("rune.wazi.error.network.title"),
        FailureClass::Provider => t!("rune.wazi.error.provider.title"),
        FailureClass::InvalidRequest => t!("rune.wazi.error.invalidRequest.title"),
        FailureClass::NoRoute => t!("rune.wazi.error.noRoute.title"),
        FailureClass::Unsupported => t!("rune.wazi.error.unsupported.title"),
        FailureClass::InvalidOutput => t!("rune.wazi.error.invalidOutput.title"),
        FailureClass::Unknown => return None,
    })
}

fn failure_body(class: FailureClass) -> Option<&'static str> {
    use opencode_i18n::t;
    Some(match class {
        FailureClass::ContentFilter => t!("rune.wazi.error.blocked.body"),
        FailureClass::ContextOverflow => t!("rune.wazi.error.context.body"),
        FailureClass::PayloadTooLarge => t!("rune.wazi.error.payloadTooLarge.body"),
        FailureClass::Quota => t!("rune.wazi.error.quota.body"),
        FailureClass::Auth => t!("rune.wazi.error.auth.body"),
        FailureClass::RateLimit => t!("rune.wazi.error.rateLimit.body"),
        FailureClass::Network => t!("rune.wazi.error.network.body"),
        FailureClass::Provider => t!("rune.wazi.error.provider.body"),
        FailureClass::InvalidRequest => t!("rune.wazi.error.invalidRequest.body"),
        FailureClass::NoRoute => t!("rune.wazi.error.noRoute.body"),
        FailureClass::Unsupported => t!("rune.wazi.error.unsupported.body"),
        FailureClass::InvalidOutput => t!("rune.wazi.error.invalidOutput.body"),
        FailureClass::Unknown => return None,
    })
}

/// User-facing copy for a failed step. Known classes become a concise title and explanation;
/// unknown failures keep a cleaned, bounded message instead of the raw upstream envelope.
pub fn failure_copy(class: FailureClass, raw: &str) -> String {
    if let (Some(title), Some(body)) = (failure_title(class), failure_body(class)) {
        return format!("{title}: {body}");
    }
    let detail = failure_detail(raw);
    if detail.is_empty() {
        format!(
            "{}: {}",
            opencode_i18n::t!("rune.wazi.error.unknown.title"),
            opencode_i18n::t!("rune.wazi.error.unknown.body")
        )
    } else {
        format!("{}: {detail}", opencode_i18n::t!("rune.wazi.error.unknown.title"))
    }
}

/// User-facing copy for a failed compaction, classified from its `(type, message)` pair.
pub fn compaction_copy(kind: &str, raw: &str) -> String {
    use opencode_i18n::t;
    let class = classify_failure(kind, None, raw, None);
    match class {
        FailureClass::ContextOverflow => {
            format!("{}: {}", t!("rune.wazi.error.context.title"), t!("rune.wazi.error.compaction.contextBody"))
        }
        FailureClass::Unsupported => {
            format!("{}: {}", t!("rune.wazi.error.unsupported.title"), t!("rune.wazi.error.compaction.unsupportedBody"))
        }
        FailureClass::ContentFilter
        | FailureClass::Quota
        | FailureClass::Auth
        | FailureClass::RateLimit
        | FailureClass::Network
        | FailureClass::NoRoute
        | FailureClass::InvalidOutput => failure_copy(class, raw),
        FailureClass::PayloadTooLarge | FailureClass::InvalidRequest | FailureClass::Provider | FailureClass::Unknown => {
            format!("{}: {}", t!("rune.wazi.error.compaction.title"), t!("rune.wazi.error.compaction.body"))
        }
    }
}

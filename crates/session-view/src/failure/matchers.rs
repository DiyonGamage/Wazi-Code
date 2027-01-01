//! Error-code scanners and text matchers for the provider failure cascade.
//!
//! Split from `failure.rs` to keep each file under the repo line cap; every function is a
//! structural scanner over the lowercased provider message/body built without regex.

use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// Envelope codes (`providerCodes`)

pub(super) fn collect_codes(message: &str, body: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(v) = parse_codes_json(body) {
        collect_provider_codes(&v, &mut out);
    }
    if let Some(v) = parse_codes_json(message) {
        collect_provider_codes(&v, &mut out);
    }
    if let Some(label) = gateway_code_label(message) {
        out.push(label.to_lowercase());
    }
    out
}

fn parse_codes_json(raw: &str) -> Option<Value> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return v.is_object().then_some(v);
    }
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    if b <= a {
        return None;
    }
    let v: Value = serde_json::from_str(&text[a..=b]).ok()?;
    v.is_object().then_some(v)
}

fn push_str(out: &mut Vec<String>, v: Option<&Value>) {
    if let Some(s) = v.and_then(Value::as_str) {
        let s = s.trim();
        if !s.is_empty() {
            out.push(s.to_lowercase());
        }
    }
}

/// AWS restJson1 reports the modeled error as `ns#Name` or `Name:uri`; keep the shape name.
fn push_aws(out: &mut Vec<String>, v: Option<&Value>) {
    let Some(s) = v.and_then(Value::as_str) else { return };
    let s = s.find(':').map_or(s, |i| &s[..i]);
    let s = s.find('#').map_or(s, |i| &s[i + 1..]);
    let s = s.trim();
    if !s.is_empty() {
        out.push(s.to_lowercase());
    }
}

fn collect_provider_codes(v: &Value, out: &mut Vec<String>) {
    let Some(obj) = v.as_object() else { return };
    push_str(out, obj.get("code"));
    push_aws(out, obj.get("__type"));
    push_aws(out, obj.get("code"));
    push_str(out, obj.get("error_type"));
    if let Some(err) = obj.get("error").and_then(Value::as_object) {
        push_str(out, err.get("code"));
        push_str(out, err.get("type"));
        push_str(out, err.get("status"));
        push_str(out, err.get("error_type"));
        if let Some(details) = err.get("details").and_then(Value::as_array) {
            for detail in details {
                push_str(out, detail.get("reason"));
            }
        }
        if let Some(inner) = err.get("innererror").and_then(Value::as_object) {
            push_str(out, inner.get("code"));
        }
        if let Some(meta) = err.get("metadata").and_then(Value::as_object) {
            push_str(out, meta.get("error_type"));
        }
    }
    if let Some(resp) = obj.get("response").and_then(Value::as_object) {
        if let Some(err) = resp.get("error").and_then(Value::as_object) {
            push_str(out, err.get("code"));
        }
        push_str(out, resp.get("error_type"));
    }
    if let Some(ex) = obj.get("exception").and_then(Value::as_object) {
        push_str(out, ex.get("type"));
    }
}

/// OpenCode Zen replaces upstream codes outside its allow-list but keeps the original as a
/// `[code]` label at the start of the rewritten message (`^[^:\n]+: \[([A-Za-z0-9_.-]+)\]`).
fn gateway_code_label(message: &str) -> Option<&str> {
    let colon = message.find(':')?;
    if colon == 0 || message[..colon].contains('\n') {
        return None;
    }
    let rest = message[colon + 1..].strip_prefix(" [")?;
    let end = rest.find(']')?;
    let label = &rest[..end];
    let valid = !label.is_empty()
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    valid.then_some(label)
}

// ---------------------------------------------------------------------------------------------
// Text matchers

pub(super) fn any_after(hay: &str, needle: &str, mut pred: impl FnMut(&str) -> bool) -> bool {
    let mut rest = hay;
    while let Some(at) = rest.find(needle) {
        let after = &rest[at + needle.len()..];
        if pred(after) {
            return true;
        }
        rest = after;
    }
    false
}

fn strip_underscore_or_space(s: &str) -> &str {
    let mut it = s.chars();
    match it.next() {
        Some(c) if c == '_' || c.is_whitespace() => it.as_str(),
        _ => s,
    }
}

pub(super) fn strip_dash_underscore_space(s: &str) -> &str {
    let mut it = s.chars();
    match it.next() {
        Some(c) if c == '-' || c == '_' || c.is_whitespace() => it.as_str(),
        _ => s,
    }
}

fn strip_word_with_optional_sep<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    s.strip_prefix(word).or_else(|| strip_underscore_or_space(s).strip_prefix(word))
}

fn digits_end(s: &str) -> Option<&str> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then(|| &s[n..])
}

fn digit_list_end(s: &str) -> Option<&str> {
    let n = s.bytes().take_while(|b| b.is_ascii_digit() || *b == b',').count();
    s[..n].bytes().any(|b| b.is_ascii_digit()).then(|| &s[n..])
}

fn token_count_end(s: &str) -> Option<&str> {
    let rest = digit_list_end(s)?;
    let rest = rest.strip_prefix(" token")?;
    Some(rest.strip_prefix('s').unwrap_or(rest))
}

fn paren_number_end(s: &str) -> Option<&str> {
    let rest = s.trim_start().strip_prefix('(')?;
    digit_list_end(rest)?.strip_prefix(')')
}

pub(super) fn is_context_overflow(text: &str) -> bool {
    if text.starts_with("throttling error:")
        || text.starts_with("service unavailable:")
        || text.contains("rate limit")
        || text.contains("too many requests")
        || has_max_tokens_output_limit(text)
        || any_after(text, "too many tokens", |after| {
            after.starts_with(", please wait") || after.starts_with(" per day, please wait")
        })
    {
        return false;
    }
    context_overflow_pattern(text) || no_body_status(text)
}

fn has_max_tokens_output_limit(text: &str) -> bool {
    any_after(text, "max", |after| {
        let mut it = after.chars();
        matches!(it.next(), Some('_' | ' ')) && it.as_str().starts_with("tokens must be less than")
    })
}

fn no_body_status(text: &str) -> bool {
    let rest = match text.strip_prefix("400").or_else(|| text.strip_prefix("413")) {
        Some(r) => r.trim_start(),
        None => return false,
    };
    rest.strip_prefix("status code").unwrap_or(rest).trim_start().starts_with("(no body)")
}

fn context_overflow_pattern(text: &str) -> bool {
    const SIMPLE: &[&str] = &[
        "prompt is too long",
        "exceeded this model context window limit",
        "exceeds the context window",
        "number of input tokens exceeds maximum length",
        "tokens in request more than max tokens allowed",
        "reduce the length of the messages",
        "exceeds the available context size",
        "greater than the context length",
        "context window exceeds limit",
        "context window exceeded",
        "exceeded model token limit",
        "prompt too long",
        "prompt exceeds max length",
        "prompt 超长",
        "model_context_window_exceeded",
        "range of input length should be",
        "too many tokens",
        "token limit exceeded",
        "request_too_large",
    ];
    if SIMPLE.iter().any(|p| text.contains(p)) {
        return true;
    }
    if text.contains("too large for the model's configured input limit")
        || text.contains("too large for the models configured input limit")
    {
        return true;
    }
    if has_input_too_long(text)
        || has_exceeds_max_context_length(text)
        || has_exceeds_allowed_input_length(text)
        || has_input_longer_than_context(text)
        || has_prompt_configured_context(text)
        || has_prompt_max_length(text)
        || has_too_large_for_model(text)
        || has_exceeds_limit_of(text)
        || has_input_token_count(text)
        || has_validation_token_budget(text)
        || has_context_length_exceeded(text)
        || has_context_length_only(text)
        || has_input_length_exceeds_context(text)
    {
        return true;
    }
    false
}

/// `input is too long for (the )?(requested|selected) model`
fn has_input_too_long(text: &str) -> bool {
    any_after(text, "input is too long for ", |after| {
        let after = after.strip_prefix("the ").unwrap_or(after);
        after.starts_with("requested model") || after.starts_with("selected model")
    })
}

/// `exceeds (the )?(model'?s )?maximum context length( of N tokens | (N))`
fn has_exceeds_max_context_length(text: &str) -> bool {
    any_after(text, "exceeds ", |after| {
        let after = after.strip_prefix("the ").unwrap_or(after);
        let after = after.strip_prefix("model's ").or_else(|| after.strip_prefix("models ")).unwrap_or(after);
        let Some(rest) = after.strip_prefix("maximum context length") else { return false };
        if let Some(rest) = rest.strip_prefix(" of ") {
            return token_count_end(rest).is_some();
        }
        paren_number_end(rest).is_some()
    })
}

/// `exceeds (the )?maximum allowed input length of [\d,]+ tokens?`
fn has_exceeds_allowed_input_length(text: &str) -> bool {
    any_after(text, "exceeds ", |after| {
        let after = after.strip_prefix("the ").unwrap_or(after);
        after.strip_prefix("maximum allowed input length of ").is_some_and(|rest| token_count_end(rest).is_some())
    })
}

/// `input( \(\d+ tokens\))? is longer than the model'?s context length`
fn has_input_longer_than_context(text: &str) -> bool {
    if text.contains("input is longer than the model's context length")
        || text.contains("input is longer than the models context length")
    {
        return true;
    }
    any_after(text, "input (", |after| {
        let Some(rest) = digits_end(after) else { return false };
        let Some(rest) = rest.strip_prefix(" tokens) is longer than the model") else { return false };
        rest.strip_prefix('\'').unwrap_or(rest).starts_with("s context length")
    })
}

/// `prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?`
fn has_prompt_configured_context(text: &str) -> bool {
    any_after(text, "prompt has ", |after| {
        let Some(rest) = token_count_end(after) else { return false };
        rest.strip_prefix(", but the configured context size is ").is_some_and(|r| token_count_end(r).is_some())
    })
}

/// `maximum prompt length is N`, `requested input length N exceeds...`, `maximum context length is N tokens`
fn has_prompt_max_length(text: &str) -> bool {
    any_after(text, "maximum prompt length is ", |after| digits_end(after).is_some())
        || any_after(text, "requested input length ", |after| {
            digits_end(after).is_some_and(|rest| rest.starts_with(" exceeds maximum input length"))
        })
        || any_after(text, "maximum context length is ", |after| {
            digits_end(after).is_some_and(|rest| rest.starts_with(" tokens"))
        })
}

/// `too large for model with N maximum context length`
fn has_too_large_for_model(text: &str) -> bool {
    any_after(text, "too large for model with ", |after| {
        digits_end(after).is_some_and(|rest| rest.starts_with(" maximum context length"))
    })
}

/// `exceeds the limit of N`
fn has_exceeds_limit_of(text: &str) -> bool {
    any_after(text, "exceeds the limit of ", |after| digits_end(after).is_some())
}

/// ``input token count.*exceeds the maximum`` and ``input length.*exceeds.*context length``
fn has_input_token_count(text: &str) -> bool {
    text.lines().any(|line| {
        line.find("input token count").is_some_and(|at| line[at..].contains("exceeds the maximum"))
    })
}

fn has_input_length_exceeds_context(text: &str) -> bool {
    text.lines().any(|line| {
        let Some(at) = line.find("input length") else { return false };
        let rest = &line[at + "input length".len()..];
        rest.find("exceeds").is_some_and(|j| rest[j + "exceeds".len()..].contains("context length"))
    })
}

/// `` `inputs` tokens + `max_new_tokens` must be <= N ``
fn has_validation_token_budget(text: &str) -> bool {
    any_after(text, "`inputs` tokens + `max_new_tokens` must be <= ", |after| digits_end(after).is_some())
}

/// `context[_ ]length[_ ]exceeded`
fn has_context_length_exceeded(text: &str) -> bool {
    any_after(text, "context", |after| {
        let mut it = after.chars();
        if !matches!(it.next(), Some('_' | ' ')) {
            return false;
        }
        let Some(rest) = it.as_str().strip_prefix("length") else { return false };
        let mut it = rest.chars();
        matches!(it.next(), Some('_' | ' ')) && it.as_str().starts_with("exceeded")
    })
}

/// `context length is only N tokens`
fn has_context_length_only(text: &str) -> bool {
    any_after(text, "context length is only ", |after| {
        digits_end(after).is_some_and(|rest| rest.starts_with(" tokens"))
    })
}

pub(super) fn is_payload_too_large(text: &str) -> bool {
    text.contains("request entity too large") || text.contains("payload too large") || text.contains("request too large")
}

pub(super) fn quota_text(text: &str) -> bool {
    if text.contains("budget exceeded")
        || text.contains("usage limit")
        || text.contains("limit exhausted")
        || text.contains("package has expired")
        || text.contains("plan does not yet include")
    {
        return true;
    }
    any_after(text, "insufficient", |after| {
        after.starts_with("quota")
            || after.starts_with("balance")
            || strip_dash_underscore_space(after).starts_with("quota")
            || strip_dash_underscore_space(after).starts_with("balance")
    }) || quota_exceeded(text)
}

/// `(?<!token_)quota[-_\s]?exceeded` — Cerebras's `token_quota_exceeded` is a throttle.
fn quota_exceeded(text: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = text[from..].find("quota") {
        let at = from + rel;
        if !text[..at].ends_with("token_") {
            let after = &text[at + "quota".len()..];
            if after.starts_with("exceeded") || strip_dash_underscore_space(after).starts_with("exceeded") {
                return true;
            }
        }
        from = at + "quota".len();
    }
    false
}

pub(super) fn rate_limit_text(text: &str) -> bool {
    text.contains("rate increased too quickly")
        || any_after(text, "rate", |after| {
            after.starts_with("limit") || strip_dash_underscore_space(after).starts_with("limit")
        })
        || any_after(text, "too", |after| {
            strip_word_with_optional_sep(after, "many")
                .is_some_and(|rest| strip_word_with_optional_sep(rest, "requests").is_some())
        })
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Regex `\bphrase\b` over a lowercased haystack.
fn has_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = hay.as_bytes();
    let mut from = 0;
    while let Some(rel) = hay[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before = start == 0 || !is_word_byte(bytes[start - 1]);
        let after = end == bytes.len() || !is_word_byte(bytes[end]);
        if before && after {
            return true;
        }
        from = end;
    }
    false
}

pub(super) fn server_error_text(text: &str) -> bool {
    const PHRASES: &[&str] = &[
        "try again",
        "overloaded",
        "temporarily unavailable",
        "at capacity",
        "server busy",
        "server is busy",
        "provider returned error",
        "provider returned an error",
        "request buffer limit while retrying upstream",
        "service unavailable",
        "service_unavailable",
        "service-unavailable",
        "serviceunavailable",
        "server error",
        "servererror",
        "server_error",
        "server-error",
        "internal error",
        "internalerror",
        "internal_error",
        "internal-error",
        "resource exhausted",
        "resource_exhausted",
        "resource-exhausted",
        "resourceexhausted",
        "upstream connect",
        "upstream connection",
        "upstream request",
    ];
    if PHRASES.iter().any(|p| has_word(text, p)) {
        return true;
    }
    for prefix in ["", "please ", "you can "] {
        for mid in ["", "the ", "this ", "your "] {
            if has_word(text, &format!("{prefix}retry {mid}request")) {
                return true;
            }
        }
    }
    ["", "the ", "this ", "your "].iter().any(|mid| has_word(text, &format!("try {mid}request again")))
}

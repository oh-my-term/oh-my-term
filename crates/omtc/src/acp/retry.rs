use super::*;

const ACP_AUTO_RETRY_MAX_BACKOFF_SECS: u64 = 300;
pub(super) const ACP_AUTO_RETRY_CONTINUE_PROMPT: &str =
    "Continue from where you left off (the previous turn was interrupted by a transient error).";

pub(super) struct AutoRetryPlan {
    pub(super) child_gen: u64,
    pub(super) token: u64,
    pub(super) delay: Duration,
    pub(super) attempt: u32,
    pub(super) text: String,
    pub(super) attachments: Vec<AcpPromptAttachment>,
}

fn configured_backoff_ms(base_ms: u64, attempt: u32) -> u64 {
    let multiplier = match attempt {
        0 | 1 => 1,
        2 => 2,
        3 => 4,
        _ => 8,
    };
    base_ms.saturating_mul(multiplier).min(ACP_AUTO_RETRY_MAX_BACKOFF_SECS * 1000)
}

pub(super) fn acp_auto_retry_delay(attempt: u32) -> Duration {
    if let Ok(raw) = std::env::var("OMTC_ACP_RETRY_BASE_MS")
        && let Ok(base_ms) = raw.trim().parse::<u64>()
        && base_ms > 0
    {
        return Duration::from_millis(configured_backoff_ms(base_ms, attempt));
    }
    let secs = match attempt {
        0 | 1 => 2,
        2 => 5,
        3 => 10,
        4 => 20,
        5 => 40,
        6 => 80,
        7 => 150,
        _ => ACP_AUTO_RETRY_MAX_BACKOFF_SECS,
    };
    Duration::from_secs(secs)
}

pub(super) fn format_retry_delay(delay: Duration) -> String {
    let ms = delay.as_millis();
    if ms >= 60_000 && ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms >= 60_000 {
        let secs = ms / 1000;
        format!("{}m{}s", secs / 60, secs % 60)
    } else if ms >= 1000 && ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else if ms >= 1000 {
        format!("{:.1}s", (ms as f64) / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

pub(super) fn summarize_transient_error(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches('⚠')
        .trim_start_matches('\u{fe0f}')
        .trim();
    let first_line = cleaned.lines().next().unwrap_or(cleaned).trim();
    truncate_str(first_line, 180).to_string()
}

// Match a status in an error envelope, not an arbitrary number such as
// a token count, a port, or part of a request ID.
pub(super) fn turn_error_http_status(lower: &str) -> Option<u16> {
    let mut expect_status = true;
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '/' | '.'))
        .filter(|word| !word.is_empty())
    {
        let word = word.trim_end_matches('.');
        // Some adapters report auth failures and rate limits as a bare number.
        if (expect_status || matches!(word, "401" | "403" | "429")) && word.len() == 3
            && let Ok(code @ 400..=599) = word.parse::<u16>()
        {
            return Some(code);
        }
        expect_status = matches!(word, "http" | "http/1.1" | "http/2" | "http/3"
            | "status" | "status_code" | "statuscode" | "code" | "error");
    }
    None
}

pub(super) fn classify_transient_turn_error(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Never retry user cancellations, auth/permission failures, billing/quota hard stops,
    // invalid request/context limits, or local OMT policy guards.
    const NON_RETRYABLE: &[&str] = &[
        "__omt_turn_cancelled__",
        "cancelled",
        "canceled",
        "aborted by user",
        "unauthenticated",
        "permission_denied",
        "permission denied",
        "unauthorized",
        "forbidden",
        "invalid api key",
        "invalid_api_key",
        "there's an issue with the selected model",
        "model_not_found",
        "model not found",
        "invalid_model",
        "isn't included in",
        "is not included in",
        "authentication failed",
        "failed to authenticate",
        "authentication_error",
        "authentication required",
        "not authenticated",
        "oauth session expired",
        "oauth token expired",
        "re-authenticate",
        "login required",
        "not logged in",
        "not signed in",
        "please login",
        "please log in",
        "please sign in",
        "sign in required",
        "invalid_argument",
        "context_length_exceeded",
        "context window exceeded",
        "request too large",
        "payload too large",
        "invalid certificate",
        "certificate verify failed",
        "maximum context length",
        "prompt is too long",
        "token limit",
        "bad request",
        "insufficient_quota",
        "quota_exceeded",
        "quota exceeded",
        "quota exhausted",
        "exceeded your current quota",
        "out of quota",
        "no remaining quota",
        "quota limit",
        "daily quota",
        "hourly quota",
        "weekly quota",
        "monthly quota",
        "model quota",
        "free tier quota",
        "quota will reset",
        "exhausted your capacity",
        "capacity exhausted",
        "5-hour limit",
        "5 hour limit",
        "daily limit",
        "weekly limit",
        "monthly limit",
        "session limit",
        "spending limit",
        "subscription limit",
        "usage cap",
        "out of extra usage",
        "out of credits",
        "insufficient credits",
        "credits exhausted",
        "credit limit",
        "credit balance",
        "insufficient balance",
        "account balance",
        "budget exceeded",
        "billing",
        "plan limit",
        "usage limit",
        "额度已用完",
        "配额已用完",
        "额度不足",
        "余额不足",
        "达到限额",
        "超出限额",
        "超出配额",
        "已达上限",
        "agent selected model ",
        "agent model could not be confirmed",
        "agent settings are awaiting confirmation",
        "agent session has exited",
        "prompt queue is full",
        "provider switch in progress",
        "permission mode is awaiting confirmation",
    ];
    if NON_RETRYABLE.iter().any(|needle| lower.contains(needle)) {
        return None;
    }
    // Explicit account / window quota limits with a reset time (e.g. Claude
    // "You've hit your 5-hour limit · resets 1:50pm", Codex/Gemini "reached
    // your ... limit / resets at ..."). Short-burst RPM/429 errors without an
    // account/window limit phrase still classify as transient below.
    if ((lower.contains("hit your") || lower.contains("reached your")) && lower.contains("limit"))
        || ((lower.contains("resets ") || lower.contains("resets at") || lower.contains("reset in "))
            && (lower.contains("limit") || lower.contains("quota") || lower.contains("capacity")))
    {
        return None;
    }
    if (lower.contains("session expired") || lower.contains("token expired"))
        && lower.contains("refresh")
    {
        return None;
    }
    let status = turn_error_http_status(&lower);
    match status {
        Some(408) => return Some("transport_transient"),
        Some(429) => return Some("rate_limit_or_overloaded"),
        Some(500 | 502..=504 | 520..=524 | 529) => return Some("upstream_5xx"),
        // Keep the existing narrow 404 handling below. Do not let a generic
        // "timeout" or "server_error" override a permanent HTTP failure.
        Some(404) | None => {}
        Some(_) => return None,
    }

    if lower.contains("requested entity was not found")
        || (lower.contains("not_found") && lower.contains("404"))
        || (lower.contains("transport error") && lower.contains("404"))
    {
        return Some("not_found_404");
    }
    if lower.contains("resource_exhausted")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("overloaded")
        || lower.contains("overloaded_error")
    {
        return Some("rate_limit_or_overloaded");
    }
    if lower.contains("unavailable")
        || lower.contains("deadline_exceeded")
        || lower.contains("bad gateway")
        || lower.contains("service unavailable")
        || lower.contains("gateway timeout")
        || lower.contains("server_error")
        || lower.contains("api_error")
        || lower.contains("upstream connect error")
        || lower.contains("500 internal")
        || lower.contains("502 bad")
        || lower.contains("503 service")
        || lower.contains("504 gateway")
        || lower.contains("internal_error")
        || (lower.contains("internal") && lower.contains("error"))
    {
        return Some("upstream_5xx");
    }
    if lower.contains("transport error")
        || lower.contains("connection reset")
        || lower.contains("connection closed")
        || lower.contains("broken pipe")
        || lower.contains("unexpected eof")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnreset")
        || lower.contains("econnrefused")
        || lower.contains("etimedout")
        || lower.contains("epipe")
        || lower.contains("eai_again")
        || lower.contains("enotfound")
        || lower.contains("fetch failed")
        || lower.contains("network error")
        || lower.contains("socket hang up")
        || lower.contains("stream closed")
        || lower.contains("stream disconnected")
        || lower.contains("temporarily unavailable")
    {
        return Some("transport_transient");
    }
    None
}

pub(super) fn codex_prompt_failure(reply: &Value) -> Option<String> {
    let air = &reply["_meta"]["jetbrains"]["air"];
    let failure = &air["sessionFailure"];
    if air["version"] != 1 || failure["severity"] != "error" {
        return None;
    }
    let title = failure["title"].as_str().unwrap_or("").trim();
    Some(if title.is_empty() {
        "Codex turn failed".into()
    } else {
        truncate_str(title, 4096)
    })
}

#[test]
fn configured_backoff_never_wraps_or_exceeds_five_minutes() {
    for (attempt, multiplier) in [(0, 1u128), (1, 1), (2, 2), (3, 4), (4, 8), (u32::MAX, 8)] {
        let cap = 300_000 / multiplier as u64;
        let limit = u64::MAX / multiplier as u64;
        for base in [0, 1, cap - 1, cap, cap + 1, limit, limit.saturating_add(1), u64::MAX] {
            let expected = (u128::from(base) * multiplier).min(300_000);
            assert_eq!(u128::from(configured_backoff_ms(base, attempt)), expected);
        }
    }
}

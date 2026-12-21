//! User-facing error codes — mirror of omta's
//! `web/src/js/error_codes.js` registry (the JS side owns the bilingual
//! summary/advice; this module owns the producer side).
//!
//! Rules (2026-09-17 design, codex-reviewed):
//! - a code identifies a stable ERROR SCENARIO, not an internal cause —
//!   login failure intentionally merges wrong-password / unknown-account /
//!   locked into ONE code, matching the merged server response; never split
//!   a scenario without coordinating the JS registry
//! - published codes are never recycled or redefined
//! - every code emitted anywhere in omts MUST be listed in [`ALL`] and MUST
//!   have an entry in the omta registry (the release repo's contract test
//!   asserts producers ⊆ registry across both checkouts)

/// Sign-in failed: wrong credentials or the account is unavailable.
pub const AUTH_LOGIN_FAILED: &str = "OMT-A101";
/// Session expired / not authenticated.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const AUTH_SESSION_EXPIRED: &str = "OMT-A102";
/// Too many sign-in attempts — rate limited (IP/username buckets; the
/// per-IP response carries retry-after).
pub const AUTH_LOGIN_RATE_LIMITED: &str = "OMT-A103";
/// Device registration token missing, invalid, or expired.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const DEVICE_REG_TOKEN_INVALID: &str = "OMT-D101";
/// The account is not allowed to manage this device.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const DEVICE_NOT_ALLOWED: &str = "OMT-D102";
/// Terminal session creation failed on the device.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const CONNECT_SESSION_CREATE_FAILED: &str = "OMT-C101";
/// Checking for omta updates failed.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const UPDATE_CHECK_FAILED: &str = "OMT-U101";
/// A file operation on the device failed.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const FILES_OP_FAILED: &str = "OMT-F101";
/// Unexpected server-side error.
// Batch 2 wires the matching handler; until then the constant is
// registry-only (allow keeps the -D warnings gate green).
#[allow(dead_code)]
pub const INTERNAL: &str = "OMT-X101";
/// Server temporarily overloaded / busy (e.g. the password-verification
/// semaphore is saturated) — retry shortly; distinct from rate limiting.
pub const SERVER_BUSY: &str = "OMT-X102";

/// Every code omts can emit — the single list tests and tooling scan.
// Consumed TEXTUALLY by the release-repo contract test (producers ⊆
// registry) and by the unit tests below; no runtime caller, so the
// -D warnings gate needs the allow.
#[allow(dead_code)]
pub const ALL: &[&str] = &[
    AUTH_LOGIN_FAILED,
    AUTH_SESSION_EXPIRED,
    AUTH_LOGIN_RATE_LIMITED,
    DEVICE_REG_TOKEN_INVALID,
    DEVICE_NOT_ALLOWED,
    CONNECT_SESSION_CREATE_FAILED,
    UPDATE_CHECK_FAILED,
    FILES_OP_FAILED,
    INTERNAL,
    SERVER_BUSY,
];

/// Uniform JSON error body: the legacy `error` message UNCHANGED (frontend
/// and oauth flows string-compare some messages) plus the additive `code`.
/// Headers like `retry-after` stay the caller's business.
pub fn error_body(code: &str, msg: &str) -> serde_json::Value {
    serde_json::json!({ "error": msg, "code": code })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_well_formed_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for code in ALL {
            let bytes = code.as_bytes();
            assert!(code.starts_with("OMT-") && bytes.len() == 8, "{code}");
            assert!(bytes[4].is_ascii_uppercase(), "{code}");
            assert!(bytes[5..].iter().all(u8::is_ascii_digit), "{code}");
            assert!(seen.insert(code.to_string()), "duplicate code {code}");
        }
    }

    #[test]
    fn error_body_keeps_message_and_adds_code() {
        let body = error_body(AUTH_LOGIN_FAILED, "invalid credentials");
        assert_eq!(body["error"], "invalid credentials");
        assert_eq!(body["code"], "OMT-A101");
    }
}

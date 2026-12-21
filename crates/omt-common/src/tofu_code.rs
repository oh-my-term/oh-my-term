//! 8-digit challenge-response TOFU confirmation code (§6.8, revision 2).
//!
//! Derivation:
//!   k    = HKDF-Expand-SHA256(old_priv_seed, info="omt-tofu-code", L=32)
//!   code = HMAC-SHA256(k, challenge || new_fp || u64BE(floor(unix_sec / 60))) mod 1_0000_0000
//!
//! Display: `{:08}` split at position 4, e.g. `4291-5378`.
//!
//! Verification tries the current minute-bucket plus the 4 preceding buckets,
//! giving a 5-minute TTL. Challenge is a fresh 16-byte OsRng value issued by
//! the browser, binding the code to THIS ceremony (anti-replay).
//!
//! NEVER store the code; it is derived on demand from the HKDF-derived key.
//! The HKDF info string `omt-tofu-code` keeps this use isolated from other
//! seed-derived secrets (fingerprint, session keys, etc.).
//!
//! Single-use enforcement is layered:
//! - `omtc` refuses to re-issue a code for the same (challenge, new_fp) pair
//!   inside the 5-minute TTL (per-ceremony idempotency).
//! - The browser gates on IndexedDB (per-device 24 h lock + rolling-24 h cap).

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Derive the 32-byte HMAC key from the Ed25519 seed. Fails only if HKDF's
/// OKM length is out of range; with L=32 this is infallible.
fn derive_key(seed: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, seed);
    let mut okm = [0u8; 32];
    hk.expand(b"omt-tofu-code", &mut okm)
        .expect("HKDF expand with L=32 never errors");
    okm
}

/// Compute the 8-digit code for the given bucket.
///
/// `bucket` = `unix_sec / 60` (integer division). `challenge` is a 16-byte
/// browser-issued value (anti-replay); `new_fp` is the new public-key
/// fingerprint as rendered for display (identical bytes on signer and
/// verifier); `seed` is the 32-byte Ed25519 private-key seed of the
/// **old** identity (possession proves legitimate rotation).
pub fn compute_tofu_code(seed: &[u8], challenge: &[u8], new_fp: &str, bucket: u64) -> u32 {
    let k = derive_key(seed);
    let mut mac = HmacSha256::new_from_slice(&k).expect("HMAC accepts any key length");
    mac.update(challenge);
    mac.update(new_fp.as_bytes());
    mac.update(&bucket.to_be_bytes());
    let out = mac.finalize().into_bytes();
    // Take the first 4 bytes as big-endian u32, modulo 1_0000_0000.
    let n = u32::from_be_bytes([out[0], out[1], out[2], out[3]]);
    n % 100_000_000
}

/// Format an 8-digit code as `NNNN-NNNN` with zero padding.
pub fn format_tofu_code(code: u32) -> String {
    let s = format!("{code:08}");
    format!("{}-{}", &s[..4], &s[4..])
}

/// Parse a user-entered code. Accepts `NNNN-NNNN`, `NNNNNNNN`, or `NNNN NNNN`.
/// Returns `None` for any length other than exactly 8 digits.
pub fn parse_tofu_code(s: &str) -> Option<u32> {
    let cleaned: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if cleaned.len() != 8 {
        return None;
    }
    cleaned.parse::<u32>().ok()
}

/// Verify a submitted code against the current minute-bucket and the 4
/// preceding buckets (5-minute TTL). Returns `true` on a match.
///
/// Non-short-circuit comparison across all 5 buckets avoids a "which bucket"
/// timing oracle. Codespace is ~27 bits (10^8), so a blind-guess attacker
/// needs >1.5M tries to brute-force any single bucket within TTL — rate
/// limiting on the browser side (at most a few submissions per ceremony)
/// keeps this safe.
pub fn verify_tofu_code(
    seed: &[u8],
    challenge: &[u8],
    new_fp: &str,
    submitted: u32,
    now_sec: i64,
) -> bool {
    let now_bucket = (now_sec / 60) as u64;
    let mut matched = false;
    for back in 0..5u64 {
        let bucket = now_bucket.saturating_sub(back);
        let expect = compute_tofu_code(seed, challenge, new_fp, bucket);
        // non-short-circuit: avoid per-bucket timing leak
        matched |= expect == submitted;
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SEED: &[u8; 32] = b"test-seed-32bytes-aaaaaaaaaaaaaa";
    const TEST_CH: &[u8; 16] = b"0123456789abcdef";

    #[test]
    fn code_is_8_digits() {
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "fp123", 100);
        assert!(code < 100_000_000);
    }

    #[test]
    fn code_is_deterministic() {
        let a = compute_tofu_code(TEST_SEED, TEST_CH, "fp", 7);
        let b = compute_tofu_code(TEST_SEED, TEST_CH, "fp", 7);
        assert_eq!(a, b);
    }

    #[test]
    fn code_differs_by_bucket() {
        let a = compute_tofu_code(TEST_SEED, TEST_CH, "fp", 1);
        let b = compute_tofu_code(TEST_SEED, TEST_CH, "fp", 2);
        assert_ne!(a, b, "distinct bucket must yield different code");
    }

    #[test]
    fn code_differs_by_challenge() {
        let ch_a = b"challenge_a_16bt";
        let ch_b = b"challenge_b_16bt";
        let a = compute_tofu_code(TEST_SEED, ch_a, "fp", 1);
        let b = compute_tofu_code(TEST_SEED, ch_b, "fp", 1);
        assert_ne!(a, b, "challenge must bind the ceremony");
    }

    #[test]
    fn code_differs_by_fp() {
        let a = compute_tofu_code(TEST_SEED, TEST_CH, "fp_A", 1);
        let b = compute_tofu_code(TEST_SEED, TEST_CH, "fp_B", 1);
        assert_ne!(a, b);
    }

    #[test]
    fn code_differs_by_seed() {
        let s1 = b"seed-1-32bytes-aaaaaaaaaaaaaaaaa";
        let s2 = b"seed-2-32bytes-aaaaaaaaaaaaaaaaa";
        let a = compute_tofu_code(s1, TEST_CH, "fp", 1);
        let b = compute_tofu_code(s2, TEST_CH, "fp", 1);
        assert_ne!(a, b);
    }

    #[test]
    fn format_code_produces_nnnn_dash_nnnn() {
        assert_eq!(format_tofu_code(42_915_378), "4291-5378");
        assert_eq!(format_tofu_code(1), "0000-0001");
        assert_eq!(format_tofu_code(99_999_999), "9999-9999");
    }

    #[test]
    fn parse_code_accepts_multiple_formats() {
        assert_eq!(parse_tofu_code("4291-5378"), Some(42_915_378));
        assert_eq!(parse_tofu_code("42915378"), Some(42_915_378));
        assert_eq!(parse_tofu_code("4291 5378"), Some(42_915_378));
        assert_eq!(parse_tofu_code("0000-0001"), Some(1));
    }

    #[test]
    fn parse_code_rejects_bad_input() {
        assert_eq!(parse_tofu_code("abcd-efgh"), None);
        assert_eq!(parse_tofu_code("1234567"), None);
        assert_eq!(parse_tofu_code("123456789"), None);
        assert_eq!(parse_tofu_code(""), None);
    }

    #[test]
    fn verify_accepts_current_bucket() {
        let now = 1_700_000_000i64;
        let bucket = (now / 60) as u64;
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "myfp", bucket);
        assert!(verify_tofu_code(TEST_SEED, TEST_CH, "myfp", code, now));
    }

    #[test]
    fn verify_accepts_4_buckets_back() {
        let now = 1_700_000_000i64;
        let past = (now / 60 - 4) as u64;
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "myfp", past);
        assert!(
            verify_tofu_code(TEST_SEED, TEST_CH, "myfp", code, now),
            "4-buckets-back must verify (5-min TTL)"
        );
    }

    #[test]
    fn verify_rejects_5_buckets_back() {
        let now = 1_700_000_000i64;
        let past = (now / 60 - 5) as u64;
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "myfp", past);
        assert!(
            !verify_tofu_code(TEST_SEED, TEST_CH, "myfp", code, now),
            "5-buckets-back is past TTL"
        );
    }

    #[test]
    fn verify_rejects_wrong_challenge() {
        let now = 1_700_000_000i64;
        let bucket = (now / 60) as u64;
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "myfp", bucket);
        let wrong_ch = b"wrong-challenge!";
        assert!(!verify_tofu_code(TEST_SEED, wrong_ch, "myfp", code, now));
    }

    #[test]
    fn verify_rejects_wrong_fp() {
        let now = 1_700_000_000i64;
        let bucket = (now / 60) as u64;
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "fpA", bucket);
        assert!(!verify_tofu_code(TEST_SEED, TEST_CH, "fpB", code, now));
    }

    #[test]
    fn verify_rejects_random_code() {
        let now = 1_700_000_000i64;
        let mut valid: Vec<u32> = Vec::new();
        for back in 0..5u64 {
            let b = (now / 60) as u64 - back;
            valid.push(compute_tofu_code(TEST_SEED, TEST_CH, "myfp", b));
        }
        let mut wrong = 0u32;
        while valid.contains(&wrong) {
            wrong += 1;
        }
        assert!(!verify_tofu_code(TEST_SEED, TEST_CH, "myfp", wrong, now));
    }

    #[test]
    fn known_test_vector_for_cross_stack() {
        // Cross-stack vector. Consumer stacks (browser WebCrypto, Python admin
        // tooling) MUST produce the same digits.
        //   seed      = "test-seed-32bytes-aaaaaaaaaaaaaa"  (32 ASCII bytes)
        //   challenge = "0123456789abcdef"                  (16 ASCII bytes)
        //   new_fp    = "ed25519:AB12CD34"
        //   bucket    = 28333333                            (= 1_700_000_000 / 60)
        let code = compute_tofu_code(TEST_SEED, TEST_CH, "ed25519:AB12CD34", 28_333_333u64);
        assert_eq!(code % 100_000_000, code, "must be 8-digit");
        // Committed cross-stack vector — calibrated on first green run
        // (2026-04-17). Cross-stack consumers (browser WebCrypto, Python
        // admin tooling) MUST produce this value; update here + downstream
        // if HKDF/HMAC/encoding ever changes.
        const EXPECTED: u32 = 79_970_561;
        assert_eq!(
            code, EXPECTED,
            "committed cross-stack vector must match: got {code}"
        );
    }

    #[test]
    fn full_roundtrip_signer_to_verifier_challenge_response() {
        // Signer-side (omtc) produces a code; verifier-side (admin tooling or
        // omtc dry-run) recomputes at a later bucket within the 5-minute
        // window and must still accept.
        let seed = [7u8; 32];
        let challenge = b"0123456789abcdef"; // 16 bytes
        let new_fp = "ed25519:XYZ";
        let now = 1_700_000_000i64;

        let bucket = (now / 60) as u64;
        let code = compute_tofu_code(&seed, challenge, new_fp, bucket);

        // Verify at t+60 (one bucket later) — within window.
        assert!(verify_tofu_code(&seed, challenge, new_fp, code, now + 60));

        // Verify at t+3*60 (three buckets later) — still within 5-bucket window.
        assert!(verify_tofu_code(
            &seed,
            challenge,
            new_fp,
            code,
            now + 3 * 60
        ));

        // At t+5*60+60 (more than 5 buckets past) — rejected.
        assert!(!verify_tofu_code(
            &seed,
            challenge,
            new_fp,
            code,
            now + 6 * 60
        ));

        // Changing the challenge breaks the code.
        let other_chal = b"fedcba9876543210";
        assert!(!verify_tofu_code(&seed, other_chal, new_fp, code, now));

        // Changing the new_fp breaks it (replay-on-different-fp attack vector).
        assert!(!verify_tofu_code(
            &seed,
            challenge,
            "ed25519:EVIL",
            code,
            now
        ));
    }
}

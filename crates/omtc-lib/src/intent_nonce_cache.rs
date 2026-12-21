//! Process-wide replay cache for signed-intent nonces (issue #184 N5).
//!
//! `check_issued_at` bounds an intent to a ±300 s freshness window, but
//! inside that window a captured intent frame could be replayed verbatim —
//! the signature still verifies. The stores omtc writes are rev-monotonic
//! and renames are idempotent, so a replay's damage is bounded, but the
//! window should not exist at all: every nonce is recorded on first sight
//! and any later intent reusing it is rejected outright.
//!
//! Scope: process lifetime, same as the trusted-users registry. Entries
//! expire with the issued_at window (nothing older than the window can pass
//! `check_issued_at`, so keeping entries longer is pure waste).
//!
//! ACCEPTED RESIDUAL (4.2.32 audit F-1 slow batch, decided 2026-10): the
//! cache is process memory, so a restart inside the issued_at window
//! (±300 s — up to ~600 s of validity from first acceptance) reopens
//! verbatim replay for nonces consumed before it. Honest bounds:
//!
//! - WHO can exploit: a party that OBSERVED a valid intent frame and can
//!   re-inject it. The intent rides the TLS transport (not the omta↔omtc
//!   E2E channel), so this is not only "a compromised omts": it includes
//!   any trusted TLS termination point, and loopback-HTTP /
//!   OMT_ALLOW_INSECURE_TRANSPORT / disabled certificate verification
//!   widen it to the network path.
//! - renames: the local apply path has NO version check — a replayed
//!   rename rolls the locally displayed session/device name back to the
//!   replayed value (omts's later stale_rev check does not undo the local
//!   write, and a compromised server does not perform it at all).
//! - authorize-pubkey: a removed target key can be re-appended. The
//!   SIGNATURE initiator must still be present in authorized_keys (the
//!   authorization check is part of the intent, not the nonce cache),
//!   but no new trusted audit event is guaranteed — the device-side write
//!   carries no initiator/nonce metadata, and the server-side audit
//!   (which dedups on nonce) is bypassed by the same re-injection.
//!
//! Closing it fully requires persisting consumed nonces BEFORE the state
//! change they gate (fsync ordering, a new corruption surface on the
//! device); if a deployment needs that, add an append-only ledger under
//! ~/.omt loaded at boot — the `check_and_record` contract above is the
//! seam to keep.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Ed25519-signed intent nonce length. Mirrors
/// `omt_common::rename_intent::NONCE_LEN`.
pub const NONCE_LEN: usize = 16;

#[derive(Default)]
pub struct IntentNonceCache {
    /// nonce -> expiry (seconds since epoch); pruned opportunistically.
    inner: Mutex<BTreeMap<[u8; NONCE_LEN], i64>>,
}

impl IntentNonceCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `nonce` and return whether it is fresh. Returns false when the
    /// nonce was already recorded and has not expired (a replay), or when
    /// the nonce has the wrong length.
    pub fn check_and_record(&self, nonce: &[u8], now_secs: i64, window_secs: i64) -> bool {
        let Ok(nonce): Result<[u8; NONCE_LEN], _> = nonce.try_into() else {
            return false;
        };
        let mut guard = self.inner.lock().unwrap();
        // Opportunistic prune. Expiry is record + 2×window: an intent may
        // carry an issued_at up to `window` in the future at record time,
        // and check_issued_at then still accepts a replay until issued_at +
        // window — i.e. up to record + 2×window, INCLUSIVE: the expiry
        // second itself is the last instant the worst-case replay is still
        // inside the skew window, so the entry must stay live at now ==
        // expiry (4.2.32 audit F-1 boundary: pruning at `> now` let that
        // exact second through). Anything older can never pass the
        // issued_at gate, so the entry is pure waste.
        guard.retain(|_, expiry| *expiry >= now_secs);
        if guard.contains_key(&nonce) {
            return false;
        }
        guard.insert(nonce, now_secs + 2 * window_secs);
        true
    }

    /// Number of cached nonces (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sight_passes_replay_rejected() {
        let cache = IntentNonceCache::new();
        let nonce = [0x11u8; NONCE_LEN];
        assert!(cache.check_and_record(&nonce, 1_000, 300));
        // Verbatim replay inside the window: rejected.
        assert!(!cache.check_and_record(&nonce, 1_100, 300));
        assert!(!cache.check_and_record(&nonce, 1_299, 300));
    }

    #[test]
    fn entries_expire_with_the_window() {
        let cache = IntentNonceCache::new();
        let nonce = [0x22u8; NONCE_LEN];
        assert!(cache.check_and_record(&nonce, 1_000, 300));
        // Expiry is record + 2×window (worst case: issued_at up to one
        // window in the future, replay accepted until issued_at + window).
        assert!(!cache.check_and_record(&nonce, 1_599, 300), "still live");
        assert!(cache.check_and_record(&nonce, 1_601, 300), "pruned");
    }

    #[test]
    fn expiry_second_stays_live() {
        // 4.2.32 audit F-1 boundary: recorded at 1_000 with issued_at at
        // most one window ahead (1_300), the LAST instant check_issued_at
        // still accepts a replay is 1_300 + 300 = 1_600 — exactly the
        // recorded expiry second. Pruning at `> now` let that replay
        // through; the entry must still reject at now == expiry.
        let cache = IntentNonceCache::new();
        let nonce = [0x33u8; NONCE_LEN];
        assert!(cache.check_and_record(&nonce, 1_000, 300));
        assert!(
            !cache.check_and_record(&nonce, 1_600, 300),
            "expiry second must stay live"
        );
    }

    #[test]
    fn distinct_nonces_are_independent() {
        let cache = IntentNonceCache::new();
        assert!(cache.check_and_record(&[0x01u8; NONCE_LEN], 1_000, 300));
        assert!(cache.check_and_record(&[0x02u8; NONCE_LEN], 1_000, 300));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn bad_nonce_length_fails_closed() {
        let cache = IntentNonceCache::new();
        assert!(!cache.check_and_record(&[0u8; NONCE_LEN - 1], 1_000, 300));
        assert!(!cache.check_and_record(&[0u8; NONCE_LEN + 1], 1_000, 300));
        assert!(cache.is_empty());
    }
}

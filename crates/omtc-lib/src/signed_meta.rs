//! omtc-side signed-meta: sign entries, sign scope digests, re-sign sweep on key rotation.
//! Spec: (archived specs, see git history) §6.2.

use ed25519_dalek::{Signer, SigningKey};
use omt_common::proto::v3::{SignedMetaDigestBody, SignedMetaEntry};
use omt_common::signed_meta::{
    SignedMetaError, canonical_payload, compute_scope_digest, nfc_value, sign_entry,
};

pub trait MetadataSigner {
    fn sign_metadata(&self, message: &[u8]) -> Result<Vec<u8>, SignedMetaError>;
}

impl MetadataSigner for SigningKey {
    fn sign_metadata(&self, message: &[u8]) -> Result<Vec<u8>, SignedMetaError> {
        Ok(self.sign(message).to_bytes().to_vec())
    }
}

impl MetadataSigner for crate::auth::AuthHandler {
    fn sign_metadata(&self, message: &[u8]) -> Result<Vec<u8>, SignedMetaError> {
        self.sign_device_identity(message)
            .map_err(|_| SignedMetaError::BadSignature)
    }
}

/// Produce a wire-ready `SignedMetaEntry`. Caller supplies rev + issued_at.
///
/// `value` is NFC-normalized before being stored in the entry, so `entry.value`
/// always matches the canonical bytes that went into the signature. Without
/// this an NFC and an NFD form of the same name could coexist as distinct
/// entries that both verify (verify_entry re-normalizes the input), defeating
/// signed_meta's role as a canonical name anchor.
#[allow(clippy::too_many_arguments)]
pub fn make_entry(
    sk: &impl MetadataSigner,
    signer_fp: &str,
    scope: &str,
    scope_id: &str,
    field: &str,
    value: &[u8],
    rev: u64,
    issued_at: i64,
) -> Result<SignedMetaEntry, SignedMetaError> {
    let canonical = nfc_value(value);
    let message = canonical_payload(scope, scope_id, field, &canonical, rev, issued_at)?;
    let sig = sk.sign_metadata(&message)?;
    Ok(SignedMetaEntry {
        scope: scope.to_string(),
        scope_id: scope_id.to_string(),
        field: field.to_string(),
        value: canonical,
        rev,
        issued_at,
        signer_fp: signer_fp.to_string(),
        sig,
    })
}

/// Re-sign all entries in `existing` with `new_sk`. Each entry's `rev` is
/// bumped by 1 so browsers that saw the old signature treat the new one as
/// fresh (rev-monotonic). `issued_at` is updated to `now_ms`.
///
/// Used on omtc identity-key rotation. Returns the updated entries.
pub fn re_sign_sweep(
    new_sk: &SigningKey,
    new_signer_fp: &str,
    existing: &[SignedMetaEntry],
    now_ms: i64,
) -> Result<Vec<SignedMetaEntry>, SignedMetaError> {
    existing
        .iter()
        .map(|e| {
            make_entry(
                new_sk,
                new_signer_fp,
                &e.scope,
                &e.scope_id,
                &e.field,
                &e.value,
                e.rev + 1,
                now_ms,
            )
        })
        .collect()
}

/// Compute and sign the scope digest.
/// The digest is signed with canonical_payload using a pseudo-scope
/// `"__digest__"`, the real scope as `scope_id`, field `"digest"`, and the
/// 32-byte SHA-256 digest as value. rev = rev_watermark, issued_at = 0.
pub fn sign_digest(
    sk: &SigningKey,
    signer_fp: &str,
    scope: &str,
    entries: &[SignedMetaEntry],
    rev_watermark: u64,
) -> Result<SignedMetaDigestBody, SignedMetaError> {
    let sigs: Vec<[u8; 64]> = entries
        .iter()
        .filter_map(|e| e.sig.as_slice().try_into().ok())
        .collect();
    let digest = compute_scope_digest(&sigs);
    let sig = sign_entry(sk, "__digest__", scope, "digest", &digest, rev_watermark, 0)?;
    Ok(SignedMetaDigestBody {
        scope: scope.to_string(),
        digest: digest.to_vec(),
        rev_watermark,
        signer_fp: signer_fp.to_string(),
        sig: sig.to_vec(),
    })
}

/// Sweep-sign legacy rows. Given a list of `(scope, scope_id, field, value)`
/// tuples discovered as sentinel (rev=0 / signer_fp=""), produce a batch of
/// freshly-signed entries at rev=1 suitable for a single Put.
/// Called once at the first post-upgrade omtc auth handshake.
pub fn sweep_sign_legacy(
    sk: &SigningKey,
    signer_fp: &str,
    legacy: &[(String, String, String, Vec<u8>)],
    now_ms: i64,
) -> Result<Vec<SignedMetaEntry>, SignedMetaError> {
    legacy
        .iter()
        .map(|(scope, scope_id, field, value)| {
            make_entry(sk, signer_fp, scope, scope_id, field, value, 1, now_ms)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use omt_common::signed_meta::verify_entry;

    fn sk_from(seed: u8) -> (SigningKey, String) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let fp = format!("SHA256:{:02x}", seed);
        (sk, fp)
    }

    #[test]
    fn make_entry_produces_verifiable_signature() {
        let (sk, fp) = sk_from(0x42);
        let vk = sk.verifying_key();
        let e = make_entry(&sk, &fp, "session", "s1", "name", b"prod-db", 1, 42).unwrap();
        assert!(
            verify_entry(
                &vk,
                &e.scope,
                &e.scope_id,
                &e.field,
                &e.value,
                e.rev,
                e.issued_at,
                &e.sig
            )
            .is_ok()
        );
    }

    /// Regression gate: `entry.value` MUST equal the NFC-normalized input
    /// bytes, not the raw input. Otherwise an NFD form of the same name
    /// could produce a distinct entry that still verifies — breaking
    /// signed_meta's role as a canonical name anchor.
    #[test]
    fn make_entry_stores_nfc_normalized_value() {
        let (sk, fp) = sk_from(0x77);
        // "é" in NFD (decomposed: "e" + combining acute accent).
        let nfd = "e\u{0301}";
        assert_ne!(nfd.as_bytes(), "é".as_bytes(), "precondition: NFD != NFC");

        let e = make_entry(&sk, &fp, "session", "s1", "name", nfd.as_bytes(), 1, 0).unwrap();
        assert_eq!(
            e.value,
            "é".as_bytes(),
            "entry.value must be the NFC form even when input is NFD"
        );

        // Both NFC and NFD inputs MUST produce identical entries (same value
        // bytes, same signature) — otherwise attackers could store two
        // indistinguishable names side-by-side at the same rev.
        let e2 = make_entry(&sk, &fp, "session", "s1", "name", "é".as_bytes(), 1, 0).unwrap();
        assert_eq!(e.value, e2.value);
        assert_eq!(e.sig, e2.sig);
    }

    #[test]
    fn re_sign_sweep_bumps_rev_and_uses_new_key() {
        let (old_sk, old_fp) = sk_from(0x11);
        let (new_sk, new_fp) = sk_from(0x22);
        let new_vk = new_sk.verifying_key();

        let entries = vec![
            make_entry(&old_sk, &old_fp, "session", "s1", "name", b"a", 3, 100).unwrap(),
            make_entry(&old_sk, &old_fp, "device", "d1", "name", b"b", 7, 100).unwrap(),
        ];
        let now = 200;
        let resigned = re_sign_sweep(&new_sk, &new_fp, &entries, now).unwrap();

        assert_eq!(resigned.len(), 2);
        assert_eq!(resigned[0].rev, 4);
        assert_eq!(resigned[0].signer_fp, new_fp);
        assert_eq!(resigned[0].issued_at, now);
        // Signatures must verify against the new key
        for e in &resigned {
            assert!(
                verify_entry(
                    &new_vk,
                    &e.scope,
                    &e.scope_id,
                    &e.field,
                    &e.value,
                    e.rev,
                    e.issued_at,
                    &e.sig
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn sign_digest_covers_sorted_signatures() {
        let (sk, fp) = sk_from(0x33);
        let vk = sk.verifying_key();
        let entries = vec![
            make_entry(&sk, &fp, "session", "s1", "name", b"a", 1, 0).unwrap(),
            make_entry(&sk, &fp, "session", "s2", "name", b"b", 1, 0).unwrap(),
        ];
        let d = sign_digest(&sk, &fp, "session", &entries, 5).unwrap();
        assert_eq!(d.digest.len(), 32);
        assert_eq!(d.rev_watermark, 5);
        assert!(
            verify_entry(
                &vk,
                "__digest__",
                "session",
                "digest",
                &d.digest,
                5,
                0,
                &d.sig
            )
            .is_ok()
        );
    }

    #[test]
    fn sweep_sign_produces_rev_1_entries() {
        let (sk, fp) = sk_from(0x55);
        let legacy = vec![
            (
                "session".into(),
                "s-old".into(),
                "name".into(),
                b"legacy".to_vec(),
            ),
            (
                "device".into(),
                "d-old".into(),
                "name".into(),
                b"laptop".to_vec(),
            ),
        ];
        let entries = sweep_sign_legacy(&sk, &fp, &legacy, 999).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|e| e.rev == 1));
        assert!(entries.iter().all(|e| e.signer_fp == fp));
    }
}

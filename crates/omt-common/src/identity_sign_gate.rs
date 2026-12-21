//! Sensitive-identity-signature gate (issue #182 follow-up).
//!
//! `sign_with_identity` is the native Ed25519 signing primitive the bundled
//! omta invokes. Most of its traffic is the automatic E2E protocol
//! (AUTH challenge and rekey signatures — silent by design), plus rename
//! intents, which sign directly since 2026-09-04: the native confirmation
//! window cost more than it protected (every rename popped a dialog, and a
//! stale nonce retry popped a second one). omta is trusted instead — it is
//! delivered as a signature-verified OTA bundle — and the omta-level
//! gesture red line (#178) still pins which page paths may submit renames.
//!
//! What keeps its native confirmation is the authorize-pubkey intent: it
//! re-roots a trust anchor (a device public key becomes trusted), which is
//! the #178 red-line class. The server verifies signatures only over the
//! canonical layouts, so a byte-exact prefix match here still separates
//! "the signer can produce a server-accepted authorize-pubkey intent" from
//! "any other bytes". Stray formats stay signable (protocol compatibility)
//! but can never be replayed as that intent.

use crate::authorize_pubkey_intent;

/// True when `data` is a canonical authorize-pubkey intent signing payload
/// that must route through the native sensitive-confirm gate before
/// `sign_with_identity` signs it. Rename intents deliberately do NOT match:
/// they auto-sign (see the module docs).
pub fn is_authorize_pubkey_intent_message(data: &[u8]) -> bool {
    data.starts_with(authorize_pubkey_intent::DOMAIN_TAG)
}

fn take_u16be(data: &mut &[u8]) -> Option<u16> {
    let (len_bytes, rest) = data.split_first_chunk::<2>()?;
    *data = rest;
    Some(u16::from_be_bytes(*len_bytes))
}

fn take_len_prefixed<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = take_u16be(data)? as usize;
    let (value, rest) = data.split_at_checked(len)?;
    *data = rest;
    Some(value)
}

/// Human-readable one-liner of a gated intent for the native confirm
/// screen. Layout mirrors the JS `canonicalAuthorizePubkeyMessage` builder
/// (which in turn mirrors the canonical Rust builder in the module).
/// Returns `None` for a gated prefix with a malformed body — the caller
/// should still gate, showing an "unrecognized content" warning instead of
/// a summary.
pub fn describe_authorize_pubkey_intent(data: &[u8]) -> Option<String> {
    let rest = data.strip_prefix(authorize_pubkey_intent::DOMAIN_TAG)?;
    let owned = rest.to_vec();
    let mut cursor: &[u8] = &owned;
    let device_id = take_len_prefixed(&mut cursor)?;
    let target_pubkey = take_len_prefixed(&mut cursor)?;
    let device_id = String::from_utf8_lossy(device_id);
    let target_pubkey = String::from_utf8_lossy(target_pubkey);
    Some(format!(
        "Authorize public key for device \"{device_id}\": {target_pubkey}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_pubkey_prefix_is_gated() {
        let mut data = Vec::new();
        data.extend_from_slice(authorize_pubkey_intent::DOMAIN_TAG);
        data.extend_from_slice(b"payload bytes");
        assert!(is_authorize_pubkey_intent_message(&data));
    }

    #[test]
    fn rename_intents_are_no_longer_gated() {
        // Product decision 2026-09-04: renames auto-sign (omta is
        // OTA-trusted; the omta-level gesture red line still applies).
        let rename = crate::rename_intent::canonical_intent_message(
            "session",
            "f3a17931-33bf-459e-be75-522e4b79baa5",
            "name",
            b"fpilot-authz",
            7u64,
            &[9u8; 16],
            12345i64,
        )
        .expect("canonical rename payload");
        assert!(!is_authorize_pubkey_intent_message(&rename));
    }

    #[test]
    fn protocol_handshake_and_rekey_payloads_stay_ungated() {
        // AUTH challenge: b"ed25519" || pubkey || sid || user_pk
        assert!(!is_authorize_pubkey_intent_message(b"ed25519rest"));
        // Rekey: reconnectToken || nonce || sid — arbitrary leading bytes.
        assert!(!is_authorize_pubkey_intent_message(&[0u8; 48]));
        // Truncated domain tags must not partially match.
        let short =
            &authorize_pubkey_intent::DOMAIN_TAG[..authorize_pubkey_intent::DOMAIN_TAG.len() - 1];
        let mut data = Vec::new();
        data.extend_from_slice(short);
        data.extend_from_slice(b"x");
        assert!(!is_authorize_pubkey_intent_message(&data));
        assert!(!is_authorize_pubkey_intent_message(b""));
    }

    fn authorize_payload(device: &str, key: &str) -> Vec<u8> {
        authorize_pubkey_intent::canonical_authorize_pubkey_message(
            device, key, &[3u8; 16], 4242i64,
        )
        .expect("canonical authorize payload")
    }

    #[test]
    fn describe_authorizations() {
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let authorize = authorize_payload("dev-1", key);
        let expected = format!("Authorize public key for device \"dev-1\": {key}");
        assert_eq!(
            describe_authorize_pubkey_intent(&authorize).as_deref(),
            Some(expected.as_str())
        );
        // Non-gated payloads have nothing to describe.
        assert_eq!(describe_authorize_pubkey_intent(b"ed25519rest"), None);
    }

    #[test]
    fn describe_returns_none_for_malformed_intent_body() {
        // Gated prefix but truncated body: still gated (prefix match), but no
        // summary — the confirm screen must fall back to a warning.
        let mut truncated = Vec::new();
        truncated.extend_from_slice(authorize_pubkey_intent::DOMAIN_TAG);
        truncated.extend_from_slice(&[0u8, 99]); // length 99 but no bytes follow
        assert!(is_authorize_pubkey_intent_message(&truncated));
        assert_eq!(describe_authorize_pubkey_intent(&truncated), None);
    }
}

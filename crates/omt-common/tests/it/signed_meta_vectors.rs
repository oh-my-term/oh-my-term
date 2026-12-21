//! Deterministic test vectors for cross-stack verification.
//!
//! Default (`cargo test -p omt-common --test signed_meta_vectors`): verify
//! the committed fixture `tests/fixtures/signed_meta_vectors.json` against a
//! fresh in-memory generation — read-only, writes nothing (repo split v2:
//! tests must not create files outside the crate).
//!
//! Regenerate (only when canonical_payload encoding changes — any such
//! change is a wire break):
//!   OMT_WRITE_SIGNED_META_VECTORS=<output.json> \
//!     cargo test -p omt-common --test signed_meta_vectors
//!
//! Pinned: seed [0x42; 32], fixed revs + issued_at.

use ed25519_dalek::SigningKey;
use omt_common::signed_meta::sign_entry;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

#[test]
fn print_test_vectors() {
    let sk = SigningKey::from_bytes(&[0x42u8; 32]);
    let vk = sk.verifying_key();

    type Case<'a> = (&'a str, &'a str, &'a str, &'a str, &'a [u8], u64, i64);
    let cases: Vec<Case> = vec![
        (
            "ascii",
            "session",
            "s1",
            "name",
            b"prod-db".as_ref(),
            1,
            1_700_000_000_000,
        ),
        (
            "nfc_precomposed",
            "session",
            "s1",
            "name",
            "caf\u{00E9}".as_bytes(),
            2,
            1_700_000_001_000,
        ),
        (
            "nfd_decomposed",
            "session",
            "s1",
            "name",
            "cafe\u{0301}".as_bytes(),
            3,
            1_700_000_002_000,
        ),
        ("empty_value", "session", "s2", "name", b"".as_ref(), 1, 0),
    ];

    let mut out = String::from("{\n  \"pubkey_hex\": \"");
    out.push_str(&hex(vk.as_bytes()));
    out.push_str("\",\n  \"cases\": [\n");
    for (i, (label, scope, scope_id, field, value, rev, issued)) in cases.iter().enumerate() {
        let sig = sign_entry(
            &SigningKey::from_bytes(&[0x42u8; 32]),
            scope,
            scope_id,
            field,
            value,
            *rev,
            *issued,
        )
        .unwrap();
        out.push_str(&format!(
            "    {{\"label\":\"{label}\",\"scope\":\"{scope}\",\"scope_id\":\"{scope_id}\",\"field\":\"{field}\",\"value_hex\":\"{vh}\",\"rev\":{rev},\"issued_at\":{issued},\"sig_hex\":\"{sh}\"}}{comma}\n",
            vh = hex(value),
            sh = hex(&sig),
            comma = if i + 1 < cases.len() { "," } else { "" },
        ));
    }
    out.push_str("  ]\n}\n");

    // Explicit regeneration (opt-in): write the vectors where the caller
    // points. The default path is the committed crate fixture; anything else
    // is a caller decision.
    if let Ok(dest) = std::env::var("OMT_WRITE_SIGNED_META_VECTORS") {
        let dest = std::path::PathBuf::from(dest);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&dest, &out).unwrap();
        eprintln!("wrote {}", dest.display());
        return;
    }

    // Default: verify the committed fixture (shared with the JS-side
    // signed_meta test) byte-for-byte against the fresh generation.
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/signed_meta_vectors.json");
    let committed = std::fs::read_to_string(&fixture)
        .unwrap_or_else(|e| panic!("read committed vectors {fixture:?}: {e}"));
    assert_eq!(
        committed, out,
        "committed signed_meta_vectors.json drifted — regenerate via \
         OMT_WRITE_SIGNED_META_VECTORS=<fixture> cargo test -p omt-common --test signed_meta_vectors"
    );
}

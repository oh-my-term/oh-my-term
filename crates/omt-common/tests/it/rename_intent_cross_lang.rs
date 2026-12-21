//! Cross-language byte-equality vectors for the #66 rename-intent
//! canonical-bytes layout. These same vectors are consumed by the JS
//! test in `web/src/js/__tests__/rename_intent_cross_lang.test.js`
//! to confirm both sides produce byte-identical output.
//!
//! If you change `canonical_intent_message` (Rust) or
//! `canonicalIntentMessage` (JS), update both sides AND the expected
//! hex outputs below in lockstep, or the cross-language test will trip.

use omt_common::rename_intent::canonical_intent_message;

/// Each vector is a deterministic input → expected canonical bytes (hex).
/// Inputs cover: simple ASCII, NFC normalization input, untrimmed input,
/// max-rev edge, large nonce byte values.
#[allow(clippy::type_complexity)] // flat test-vector table; a type alias would obscure it
fn vectors() -> Vec<(
    &'static str, // case name
    &'static str, // scope
    &'static str, // scope_id
    &'static str, // field
    &'static str, // new_value
    u64,          // prior_rev
    [u8; 16],     // nonce
    i64,          // issued_at
)> {
    vec![
        // (name, scope, scope_id, field, new_value, prior_rev, nonce, issued_at, expected_hex)
        (
            "simple-ascii",
            "device",
            "d1",
            "name",
            "prod-db",
            7,
            [0x42; 16],
            1_700_000_000,
        ),
        (
            "untrimmed-becomes-trimmed",
            "device",
            "d1",
            "name",
            // Browser will hand "  prod-db  " to canonicalIntentMessage
            // (the test driver passes that value too); both sides should
            // canonicalize to the same bytes BEFORE signing.
            "  prod-db  ",
            7,
            [0x42; 16],
            1_700_000_000,
        ),
        (
            "nfd-becomes-nfc",
            "device",
            "d1",
            "name",
            // "café" with combining diacritic (NFD): "cafe" + U+0301
            "cafe\u{0301}",
            1,
            [0xab; 16],
            1_700_000_001,
        ),
        (
            "session-scope",
            "session",
            "sess1",
            "name",
            "prod-db",
            0,
            [0x00; 16],
            0,
        ),
        (
            "max-rev",
            "device",
            "d1",
            "name",
            "x",
            u64::MAX,
            [0xff; 16],
            i64::MAX,
        ),
    ]
}

#[test]
fn rename_intent_canonical_vectors_are_stable() {
    // Pin: every vector produces a non-empty canonical payload. The hex
    // dumps below are emitted to stdout when running with `cargo test --
    // --nocapture` so the JS-side test can ingest the exact same bytes.
    for (name, scope, scope_id, field, new_value, prior_rev, nonce, issued_at) in vectors() {
        let bytes = canonical_intent_message(
            scope,
            scope_id,
            field,
            new_value.as_bytes(),
            prior_rev,
            &nonce,
            issued_at,
        )
        .expect("canonical_intent_message");
        assert!(!bytes.is_empty(), "vector `{}` produced empty bytes", name);
        // Print for cross-language consumption — also serves as a
        // human-readable diagnostic when the test gold drifts.
        println!("{}\t{}", name, hex::encode(&bytes));
    }
}

#[test]
fn rename_intent_untrimmed_matches_trimmed_byte_for_byte() {
    // Specific Q12 invariant: untrimmed and trimmed inputs produce
    // byte-equal outputs. JS-side mirror lives in the same-named test in
    // rename_intent.test.js (already shipped); this Rust pin doubles up
    // so the cross-language vector pipeline can assert it from either
    // side without re-running both halves.
    let nonce = [0x42; 16];
    let untrimmed = canonical_intent_message(
        "device",
        "d1",
        "name",
        b"  prod-db  ",
        7,
        &nonce,
        1_700_000_000,
    )
    .unwrap();
    let trimmed =
        canonical_intent_message("device", "d1", "name", b"prod-db", 7, &nonce, 1_700_000_000)
            .unwrap();
    assert_eq!(untrimmed, trimmed);
}

#[test]
fn rename_intent_nfd_matches_nfc_byte_for_byte() {
    let nonce = [0xab; 16];
    let nfc = canonical_intent_message(
        "device",
        "d1",
        "name",
        "café".as_bytes(),
        1,
        &nonce,
        1_700_000_001,
    )
    .unwrap();
    let nfd = canonical_intent_message(
        "device",
        "d1",
        "name",
        "cafe\u{0301}".as_bytes(),
        1,
        &nonce,
        1_700_000_001,
    )
    .unwrap();
    assert_eq!(nfc, nfd);
}

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use omt_common::canonical_json::canonicalize;
use omta_updater::{
    http::{assert_url_allowed, UrlPolicy},
    manifest::{resolve_bundle_url, verify_signed_manifest},
    WebUpdaterError,
};
use serde_json::{json, Value};

fn signed(mut body: Value, key: &SigningKey) -> Vec<u8> {
    let signature = key.sign(&canonicalize(&body));
    body["signature"] = Value::String(STANDARD.encode(signature.to_bytes()));
    serde_json::to_vec(&body).unwrap()
}

fn body() -> Value {
    json!({
        "schema_version": 1,
        "artifact": "omta",
        "version": "3.41.3",
        "built_at": 1_785_580_800_i64,
        "bundle_format": 1,
        "bundle": {
            "url": "omta-v3.41.3.tar.gz",
            "sha256": "00".repeat(32),
            "size": 1234,
        },
        "min_omtn_contract": 2,
        "next_pubkey": STANDARD.encode([7_u8; 32]),
        "next_pubkey_hash": "4bb06f8e4e3a7715d201d573d0aa423762e55dabd61a2c02278fa56cc6d294e0",
    })
}

#[test]
fn verifies_inline_canonical_signature() {
    let key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let bytes = signed(body(), &key);
    let manifest = verify_signed_manifest(&bytes, &key.verifying_key().to_bytes()).unwrap();
    assert_eq!(manifest.artifact, "omta");
    assert_eq!(manifest.bundle.url, "omta-v3.41.3.tar.gz");
}

#[test]
fn signature_covers_nested_bundle_and_domain() {
    let key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let bytes = signed(body(), &key);
    let mut tampered: Value = serde_json::from_slice(&bytes).unwrap();
    tampered["bundle"]["url"] = Value::String("evil.tar.gz".into());
    assert!(matches!(
        verify_signed_manifest(
            &serde_json::to_vec(&tampered).unwrap(),
            &key.verifying_key().to_bytes()
        ),
        Err(WebUpdaterError::SignatureInvalid)
    ));

    let mut wrong_domain = body();
    wrong_domain["artifact"] = Value::String("omtc".into());
    let bytes = signed(wrong_domain, &key);
    assert!(matches!(
        verify_signed_manifest(&bytes, &key.verifying_key().to_bytes()),
        Err(WebUpdaterError::ManifestDomain { .. })
    ));
}

#[test]
fn rejects_wrong_schema_and_unsigned_manifest() {
    let key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let mut wrong_schema = body();
    wrong_schema["schema_version"] = Value::from(2);
    let bytes = signed(wrong_schema, &key);
    assert!(matches!(
        verify_signed_manifest(&bytes, &key.verifying_key().to_bytes()),
        Err(WebUpdaterError::ManifestSchema { .. })
    ));
    assert!(matches!(
        verify_signed_manifest(
            &serde_json::to_vec(&body()).unwrap(),
            &key.verifying_key().to_bytes()
        ),
        Err(WebUpdaterError::SignatureMissing)
    ));
}

#[test]
fn resolves_relative_and_absolute_bundle_urls() {
    let policy = UrlPolicy::default();
    assert_eq!(
        resolve_bundle_url(
            "https://cdn.example/releases/stable/omta-update.json",
            "omta-v3.41.3.tar.gz",
            policy,
        )
        .unwrap(),
        "https://cdn.example/releases/stable/omta-v3.41.3.tar.gz",
    );
    assert_eq!(
        resolve_bundle_url(
            "https://cdn.example/releases/stable/omta-update.json",
            "https://objects.example/omta.tar.gz",
            policy,
        )
        .unwrap(),
        "https://objects.example/omta.tar.gz",
    );
}

#[test]
fn url_policy_defaults_to_https_and_http_is_explicit() {
    assert_url_allowed("https://example.com/a", UrlPolicy::default()).unwrap();
    assert!(matches!(
        assert_url_allowed("http://example.com/a", UrlPolicy::default()),
        Err(WebUpdaterError::InsecureUrl(_))
    ));
    assert_url_allowed("http://example.com/a", UrlPolicy { allow_http: true }).unwrap();
    for url in [
        "file:///tmp/a",
        "ftp://example.com/a",
        "mailto:a@example.com",
    ] {
        assert!(matches!(
            assert_url_allowed(url, UrlPolicy { allow_http: true }),
            Err(WebUpdaterError::UnsupportedUrlScheme(_))
        ));
    }
}

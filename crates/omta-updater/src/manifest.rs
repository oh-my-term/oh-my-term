use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use omt_common::canonical_json::canonicalize_without;
use omt_common::crypto::hex_lower;
use omt_common::metainfo::BilingualChangelog;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::{Result, WebUpdaterError};
use crate::http::{assert_url_allowed, UrlPolicy};

pub const MANIFEST_SCHEMA: u32 = 1;
pub const MANIFEST_ARTIFACT: &str = "omta";
pub const BUNDLE_FORMAT: u32 = 1;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebManifest {
    pub schema_version: u32,
    pub artifact: String,
    pub version: String,
    pub built_at: i64,
    pub bundle_format: u32,
    pub bundle: Bundle,
    pub min_omtn_contract: u32,
    pub next_pubkey: String,
    pub next_pubkey_hash: String,
    #[serde(default)]
    pub changelog: Option<BilingualChangelog>,
    pub signature: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SignedOmtaChangelog {
    schema_version: u32,
    artifact: String,
    version: String,
    changelog: BilingualChangelog,
    signature: String,
}

/// Verify an inline-signed sibling `omta-v<ver>.changelog.json` /
/// `omta-changelog.json` payload against the pinned release pubkey.
/// Kept separate from `omta-update.json` so legacy `omtn` shells with
/// `deny_unknown_fields` on `WebManifest` continue parsing manifests cleanly.
pub fn verify_signed_changelog(
    bytes: &[u8],
    pubkey: &[u8; 32],
    expected_version: &str,
) -> Option<BilingualChangelog> {
    if bytes.len() > MANIFEST_BYTES_CAP {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let signature_b64 = value.get("signature")?.as_str()?;
    let signature_bytes = STANDARD.decode(signature_b64).ok()?;
    let signature_array: [u8; 64] = signature_bytes.try_into().ok()?;
    let verifying_key = VerifyingKey::from_bytes(pubkey).ok()?;
    verifying_key
        .verify_strict(
            &canonicalize_without(&value, "signature"),
            &Signature::from_bytes(&signature_array),
        )
        .ok()?;
    let parsed: SignedOmtaChangelog = serde_json::from_slice(bytes).ok()?;
    if parsed.schema_version != 1
        || parsed.artifact != "omta-changelog"
        || parsed.version != expected_version
    {
        return None;
    }
    parsed.changelog.into_non_empty()
}

/// Candidate sibling changelog URLs next to `manifest_url` (exact version first,
/// then stable alias). Returns empty when `manifest_url` cannot be resolved.
pub fn resolve_sibling_changelog_urls(
    manifest_url: &str,
    version: &str,
    policy: UrlPolicy,
) -> Vec<String> {
    let Ok(base) = Url::parse(manifest_url) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in [
        format!("omta-v{version}.changelog.json"),
        "omta-changelog.json".to_string(),
    ] {
        if let Ok(resolved) = base.join(&name) {
            let url = resolved.to_string();
            if assert_url_allowed(&url, policy).is_ok() && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleVariant {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub brotli: Option<BundleVariant>,
}

impl WebManifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| WebUpdaterError::ManifestParse(e.to_string()))
    }

    pub fn decoded_next_pubkey(&self) -> Result<[u8; 32]> {
        let raw = STANDARD
            .decode(self.next_pubkey.as_bytes())
            .map_err(|_| WebUpdaterError::NextPubkeyInvalid)?;
        raw.try_into()
            .map_err(|_| WebUpdaterError::NextPubkeyInvalid)
    }

    pub fn verify_next_pubkey_hash(&self) -> Result<()> {
        let key = self.decoded_next_pubkey()?;
        let expected = hex_lower(&Sha256::digest(key));
        if expected != self.next_pubkey_hash.to_ascii_lowercase() {
            return Err(WebUpdaterError::NextPubkeyHashInconsistent);
        }
        Ok(())
    }

    /// Check the native contract when supplied.
    pub fn verify_contract(&self, omtn_contract: Option<u32>) -> Result<()> {
        if let Some(current) = omtn_contract {
            if self.min_omtn_contract > current {
                return Err(WebUpdaterError::OmtnContractTooOld {
                    required: self.min_omtn_contract,
                    current,
                });
            }
        }
        Ok(())
    }
}

/// Verify the inline Ed25519 signature before deserializing trusted fields.
/// The signature covers canonical JSON with the top-level `signature` removed.
pub fn verify_signed_manifest(bytes: &[u8], pubkey: &[u8; 32]) -> Result<WebManifest> {
    if bytes.len() > MANIFEST_BYTES_CAP {
        return Err(WebUpdaterError::ManifestOversize {
            got: bytes.len(),
            cap: MANIFEST_BYTES_CAP,
        });
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| WebUpdaterError::ManifestParse(e.to_string()))?;
    let signature_b64 = value
        .get("signature")
        .and_then(serde_json::Value::as_str)
        .ok_or(WebUpdaterError::SignatureMissing)?;
    let signature_bytes = STANDARD
        .decode(signature_b64)
        .map_err(|_| WebUpdaterError::SignatureBase64)?;
    let signature_len = signature_bytes.len();
    let signature_array: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| WebUpdaterError::SignatureSize(signature_len))?;
    let verifying_key =
        VerifyingKey::from_bytes(pubkey).map_err(|_| WebUpdaterError::SignatureInvalid)?;
    verifying_key
        .verify_strict(
            &canonicalize_without(&value, "signature"),
            &Signature::from_bytes(&signature_array),
        )
        .map_err(|_| WebUpdaterError::SignatureInvalid)?;

    let manifest = WebManifest::parse(bytes)?;
    if manifest.schema_version != MANIFEST_SCHEMA {
        return Err(WebUpdaterError::ManifestSchema {
            expected: MANIFEST_SCHEMA,
            got: manifest.schema_version,
        });
    }
    if manifest.artifact != MANIFEST_ARTIFACT {
        return Err(WebUpdaterError::ManifestDomain {
            expected: MANIFEST_ARTIFACT.to_string(),
            got: manifest.artifact,
        });
    }
    if manifest.bundle_format != BUNDLE_FORMAT {
        return Err(WebUpdaterError::BundleFormat {
            expected: BUNDLE_FORMAT,
            got: manifest.bundle_format,
        });
    }
    manifest.validate_structure()?;
    manifest.verify_next_pubkey_hash()?;
    Ok(manifest)
}

impl WebManifest {
    fn validate_structure(&self) -> Result<()> {
        if omt_common::metainfo::release_version(&self.version).is_none() {
            return Err(WebUpdaterError::ManifestParse(
                "expected a release or pre-release version".into(),
            ));
        }
        if self.built_at <= 0 {
            return Err(WebUpdaterError::ManifestParse(
                "built_at must be positive".into(),
            ));
        }
        if self.min_omtn_contract == 0 {
            return Err(WebUpdaterError::ManifestParse(
                "min_omtn_contract must be positive".into(),
            ));
        }
        if self.bundle.url.is_empty() {
            return Err(WebUpdaterError::ManifestParse(
                "bundle.url must not be empty".into(),
            ));
        }
        if self.bundle.size == 0 {
            return Err(WebUpdaterError::ManifestParse(
                "bundle.size must be positive".into(),
            ));
        }
        if !is_lower_sha256(&self.bundle.sha256) {
            return Err(WebUpdaterError::ManifestParse(
                "bundle.sha256 must be 64 lowercase hex characters".into(),
            ));
        }
        if let Some(br) = &self.bundle.brotli {
            if br.url.is_empty() {
                return Err(WebUpdaterError::ManifestParse(
                    "bundle.brotli.url must not be empty".into(),
                ));
            }
            if br.size == 0 {
                return Err(WebUpdaterError::ManifestParse(
                    "bundle.brotli.size must be positive".into(),
                ));
            }
            if !is_lower_sha256(&br.sha256) {
                return Err(WebUpdaterError::ManifestParse(
                    "bundle.brotli.sha256 must be 64 lowercase hex characters".into(),
                ));
            }
        }
        if !is_lower_sha256(&self.next_pubkey_hash) {
            return Err(WebUpdaterError::ManifestParse(
                "next_pubkey_hash must be 64 lowercase hex characters".into(),
            ));
        }
        Ok(())
    }
}

fn is_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn resolve_bundle_url(
    manifest_url: &str,
    bundle_url: &str,
    policy: UrlPolicy,
) -> Result<String> {
    let base = assert_url_allowed(manifest_url, policy)?;
    let resolved = Url::parse(bundle_url)
        .or_else(|_| base.join(bundle_url))
        .map_err(|_| WebUpdaterError::InvalidUrl(bundle_url.to_string()))?;
    assert_url_allowed(resolved.as_str(), policy)?;
    Ok(resolved.into())
}

pub fn parse_semver(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.split('.');
    let parsed = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    if parts.next().is_some() {
        return None;
    }
    Some(parsed)
}

pub fn assert_newer(current: &str, manifest: &str) -> Result<()> {
    let current_version = omt_common::metainfo::release_version(current)
        .ok_or_else(|| WebUpdaterError::ManifestParse(format!("bad current: {current}")))?;
    let manifest_version = omt_common::metainfo::release_version(manifest).ok_or_else(|| {
        WebUpdaterError::ManifestParse(format!("bad manifest version: {manifest}"))
    })?;
    if manifest_version <= current_version {
        return Err(WebUpdaterError::Downgrade {
            manifest: manifest.to_string(),
            current: current.to_string(),
        });
    }
    Ok(())
}

pub fn assert_monotonic(last_seen: i64, manifest_built_at: i64) -> Result<()> {
    if manifest_built_at <= last_seen {
        return Err(WebUpdaterError::Replay {
            manifest: manifest_built_at,
            last_seen,
        });
    }
    Ok(())
}

pub const MANIFEST_BYTES_CAP: usize = 64 * 1024;
// Coarse safety guardrail for compressed omta bundles (raised from 2 MiB to
// 8 MiB; actual downloaded byte length is still strictly bounded by the
// signed manifest's declared `size` + sha256 verification).
pub const BUNDLE_BYTES_CAP: u64 = 8 * 1024 * 1024;
// v5.3.0: raised from 5 MiB to 10 MiB to give assembled single-file HTML pages
// headroom beyond the legacy 5 MiB ceiling while keeping v5.3.0 terminal.html < 5 MiB
// for backward OTA compatibility with omtn <= 5.2.0.
pub const ENTRY_BYTES_CAP: u64 = 10 * 1024 * 1024;

pub fn assert_bundle_size(declared: u64) -> Result<()> {
    if declared > BUNDLE_BYTES_CAP {
        return Err(WebUpdaterError::BundleOversize {
            declared,
            cap: BUNDLE_BYTES_CAP,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_is_strict() {
        assert_eq!(parse_semver("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(parse_semver("1.2.3-alpha"), None);
    }

    #[test]
    fn newer_is_strictly_greater() {
        assert!(assert_newer("1.0.0", "1.0.1").is_ok());
        assert!(matches!(
            assert_newer("1.0.0", "1.0.0"),
            Err(WebUpdaterError::Downgrade { .. })
        ));
    }

    #[test]
    fn contract_is_checked() {
        let manifest = WebManifest {
            schema_version: 1,
            artifact: "omta".into(),
            version: "1.0.0".into(),
            built_at: 1,
            bundle_format: 1,
            bundle: Bundle {
                url: "a".into(),
                sha256: "0".repeat(64),
                size: 1,
                brotli: None,
            },
            min_omtn_contract: 3,
            next_pubkey: STANDARD.encode([0_u8; 32]),
            next_pubkey_hash: hex_lower(&Sha256::digest([0_u8; 32])),
            changelog: None,
            signature: String::new(),
        };
        assert!(matches!(
            manifest.verify_contract(Some(2)),
            Err(WebUpdaterError::OmtnContractTooOld { .. })
        ));
    }

    #[test]
    fn contract_floor_is_skipped_for_none() {
        // The mirror has no native contract; the floor must not gate it.
        let manifest = WebManifest {
            schema_version: 1,
            artifact: "omta".into(),
            version: "1.0.0".into(),
            built_at: 1,
            bundle_format: 1,
            bundle: Bundle {
                url: "a".into(),
                sha256: "0".repeat(64),
                size: 1,
                brotli: None,
            },
            min_omtn_contract: 99,
            next_pubkey: STANDARD.encode([0_u8; 32]),
            next_pubkey_hash: hex_lower(&Sha256::digest([0_u8; 32])),
            changelog: None,
            signature: String::new(),
        };
        manifest.verify_contract(None).unwrap();
        manifest.verify_contract(Some(99)).unwrap();
    }

    #[test]
    fn next_pubkey_hash_is_checked() {
        let key = [42_u8; 32];
        let mut manifest = WebManifest {
            schema_version: 1,
            artifact: "omta".into(),
            version: "1.0.0".into(),
            built_at: 1,
            bundle_format: 1,
            bundle: Bundle {
                url: "a".into(),
                sha256: "0".repeat(64),
                size: 1,
                brotli: None,
            },
            min_omtn_contract: 2,
            next_pubkey: STANDARD.encode(key),
            next_pubkey_hash: hex_lower(&Sha256::digest(key)),
            changelog: None,
            signature: String::new(),
        };
        manifest.verify_next_pubkey_hash().unwrap();
        manifest.next_pubkey_hash = "00".into();
        assert!(matches!(
            manifest.verify_next_pubkey_hash(),
            Err(WebUpdaterError::NextPubkeyHashInconsistent)
        ));
    }

    #[test]
    fn timestamp_must_be_monotonic() {
        assert!(assert_monotonic(100, 101).is_ok());
        assert!(matches!(
            assert_monotonic(100, 100),
            Err(WebUpdaterError::Replay { .. })
        ));
    }

    #[test]
    fn bundle_size_cap_is_8_mib_and_brotli_variant_validates() {
        assert_eq!(BUNDLE_BYTES_CAP, 8 * 1024 * 1024);
        assert!(assert_bundle_size(3 * 1024 * 1024).is_ok());
        assert!(assert_bundle_size(BUNDLE_BYTES_CAP).is_ok());
        assert!(matches!(
            assert_bundle_size(BUNDLE_BYTES_CAP + 1),
            Err(WebUpdaterError::BundleOversize { .. })
        ));

        let key = [7_u8; 32];
        let mut manifest = WebManifest {
            schema_version: 1,
            artifact: "omta".into(),
            version: "5.12.2".into(),
            built_at: 1,
            bundle_format: 1,
            bundle: Bundle {
                url: "omta-v5.12.2.tar.gz".into(),
                sha256: "a".repeat(64),
                size: 2_200_000,
                brotli: Some(BundleVariant {
                    url: "omta-v5.12.2.tar.br".into(),
                    sha256: "b".repeat(64),
                    size: 1_550_000,
                }),
            },
            min_omtn_contract: 2,
            next_pubkey: STANDARD.encode(key),
            next_pubkey_hash: hex_lower(&Sha256::digest(key)),
            changelog: None,
            signature: STANDARD.encode([1_u8; 64]),
        };
        manifest.validate_structure().unwrap();

        manifest.bundle.brotli.as_mut().unwrap().size = 0;
        assert!(matches!(
            manifest.validate_structure(),
            Err(WebUpdaterError::ManifestParse(_))
        ));
        manifest.bundle.brotli.as_mut().unwrap().size = BUNDLE_BYTES_CAP + 1;
        assert!(matches!(
            assert_bundle_size(manifest.bundle.brotli.as_ref().unwrap().size),
            Err(WebUpdaterError::BundleOversize { .. })
        ));
    }

    #[test]
    fn live_legacy_manifest_without_brotli_parses_in_new_and_old_shells() {
        // Exact schema of live omta-update.json (v5.12.1) without bundle.brotli.
        let legacy_json = br#"{"artifact":"omta","built_at":1798221147,"bundle":{"sha256":"3b52af2db9a13196672c61033130fca73abd629278d4f18c83f6fdee8dd70829","size":2034916,"url":"omta-v5.12.1.tar.gz"},"bundle_format":1,"min_omtn_contract":7,"next_pubkey":"Z0pHwGXRB7T/UQq/taVuyKn88e4o8J3hCUPc1tpikb0=","next_pubkey_hash":"460d3c533667fddd8c7f99e33146eeaeac373b645df8db4551254409c70f4b57","schema_version":1,"signature":"9XpRO1d5PRteNYgR6iCrReVDdh1mjMDg/uym4pQ1o06t0D30AzP3G2JnwerjVxfyw+Y8PIPmHzV67mj6IRXFDg==","version":"5.12.1"}"#;

        // 1) New shell parses & verifies signature of live omta-update.json with brotli: None.
        let pubkey_vec = STANDARD
            .decode("Z0pHwGXRB7T/UQq/taVuyKn88e4o8J3hCUPc1tpikb0=")
            .unwrap();
        let pubkey: [u8; 32] = pubkey_vec.try_into().unwrap();
        let verified = verify_signed_manifest(legacy_json, &pubkey).unwrap();
        assert_eq!(verified.version, "5.12.1");
        assert_eq!(verified.bundle.size, 2_034_916);
        assert!(verified.bundle.brotli.is_none());

        // 2) Old shell (deny_unknown_fields without brotli) accepts legacy/transition manifests
        //    and rejects manifests carrying bundle.brotli.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OldShellBundle {
            #[allow(dead_code)]
            url: String,
            #[allow(dead_code)]
            sha256: String,
            #[allow(dead_code)]
            size: u64,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OldShellManifest {
            #[allow(dead_code)]
            schema_version: u32,
            #[allow(dead_code)]
            artifact: String,
            #[allow(dead_code)]
            version: String,
            #[allow(dead_code)]
            built_at: i64,
            #[allow(dead_code)]
            bundle_format: u32,
            #[allow(dead_code)]
            bundle: OldShellBundle,
            #[allow(dead_code)]
            min_omtn_contract: u32,
            #[allow(dead_code)]
            next_pubkey: String,
            #[allow(dead_code)]
            next_pubkey_hash: String,
            #[allow(dead_code)]
            signature: String,
        }
        serde_json::from_slice::<OldShellManifest>(legacy_json).unwrap();

        let with_brotli = br#"{"artifact":"omta","built_at":1798221147,"bundle":{"brotli":{"sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","size":1549257,"url":"omta-v5.13.0.tar.br"},"sha256":"3b52af2db9a13196672c61033130fca73abd629278d4f18c83f6fdee8dd70829","size":2034916,"url":"omta-v5.13.0.tar.gz"},"bundle_format":1,"min_omtn_contract":7,"next_pubkey":"Z0pHwGXRB7T/UQq/taVuyKn88e4o8J3hCUPc1tpikb0=","next_pubkey_hash":"460d3c533667fddd8c7f99e33146eeaeac373b645df8db4551254409c70f4b57","schema_version":1,"signature":"AAAA","version":"5.13.0"}"#;
        assert!(serde_json::from_slice::<OldShellManifest>(with_brotli).is_err());
    }
}

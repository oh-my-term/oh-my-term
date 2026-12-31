//! Server-hosted release metainfo — schema v2.
//!
//! `omtc upgrade` queries `{server_url}/metainfo.json` to discover what
//! versions the operator currently considers "current" for this deployment.
//! This is the **operator-controlled** upgrade channel — distinct from the
//! GitHub-Releases manifest path in `updater.rs`, which is the canonical
//! signed-binary channel and remains the trust root.
//!
//! Trust model: metainfo carries an inline Ed25519 signature verified against
//! the runtime-pinned release pubkey. The signature covers the canonical JSON
//! of the metainfo document (excluding the `signature` field itself), using the
//! same scheme as per-binary manifests.
//!
//! Schema v2 (2026-04-23, deployment refactor PR 5) introduces:
//! - Top-level `schema_version: 2`.
//! - Versioned binary keys (`omtc-linux-amd64-v3.26.0`, …) + per-entry
//!   `manifest` + `platform` fields, so clients resolve artifacts by a
//!   structured platform key rather than by guessing filenames.
//! - `ui.entry` (content-hashed HTML file names per route) + `ui.sha256`
//!   (integrity map for each UI asset).
//! - Top-level `install_sh` pointing at the versioned installer.
//! - Top-level optional `git_commit` carrying the exact source revision that
//!   produced the signed release metadata.
//!
//! There is no backwards-compat shim: v1 metainfo is considered retired.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MetainfoError {
    #[error("metainfo parse error: {0}")]
    ParseError(String),
    #[error("metainfo missing binary entry for platform {0}")]
    UnknownPlatform(String),
    #[error("metainfo entry for {platform} has invalid sha256: {value}")]
    InvalidSha256 { platform: String, value: String },
}

/// One published binary asset in metainfo v2.
///
/// `platform` is the structured key clients use for lookup
/// (`linux/amd64`, `linux/arm64`, `windows/amd64`, `macos/arm64`).
/// `manifest` is the
/// file name of the sibling inline-signed manifest hosted next to the
/// binary on the release host. `generated_at` is the file timestamp
/// captured into metainfo so the web download UI can show when this
/// specific artifact was produced; older metainfo documents may omit it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryEntry {
    pub sha256: String,
    pub size: u64,
    pub manifest: String,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<String>,
}

/// UI entry route map: route name → content-hashed HTML file path
/// (served relative to the metainfo host). Fields are mandatory because
/// every deployment ships all three routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiEntry {
    pub terminal: String,
    pub admin: String,
    pub trusted_devices: String,
}

/// Top-level `ui` section.
///
/// `sha256` is a by-path integrity map (path-as-in-`entry` → hex digest)
/// — clients can refuse to load a page if the served content does not
/// match. It is optional for forward compatibility; an empty map is
/// equivalent to "integrity not published".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ui {
    pub entry: UiEntry,
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
}

/// Bilingual user-facing release notes (`zh` / `en`) embedded inside signed
/// release metadata so upgrade prompts can show what changed in the user's
/// language with an optional manual language toggle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BilingualChangelog {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zh: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub en: String,
}

impl BilingualChangelog {
    pub fn is_empty(&self) -> bool {
        self.zh.trim().is_empty() && self.en.trim().is_empty()
    }

    pub fn into_non_empty(self) -> Option<Self> {
        if self.is_empty() {
            None
        } else {
            Some(self)
        }
    }
}

/// Top-level metainfo document — schema v2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metainfo {
    pub schema_version: u32,
    pub project_version: String,
    pub client_version: String,
    pub generated_at: String,
    /// Exact git revision that produced this metainfo document, when the
    /// build environment can resolve one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    /// Optional bilingual release changelog shown to users before upgrading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog: Option<BilingualChangelog>,
    pub ui: Ui,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_sh: Option<String>,
    pub binaries: BTreeMap<String, BinaryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Metainfo {
    pub fn parse(bytes: &[u8]) -> Result<Self, MetainfoError> {
        serde_json::from_slice(bytes).map_err(|e| MetainfoError::ParseError(e.to_string()))
    }

    pub fn to_pretty_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("metainfo serializes")
    }

    /// Find the binary entry whose `platform` matches AND whose key ends
    /// with `-v{client_version}` (or `.exe` variant).
    ///
    /// The version-suffix predicate guards against metainfos that list
    /// multiple historical artifacts for the same platform: without it,
    /// `BTreeMap` iteration order returns the lexicographically-first
    /// key — typically the oldest version — and silently downgrades the
    /// caller. The matching client-side filter in
    /// `omtc_lib::metainfo_upgrade::pick_binary_for_platform` and
    /// the server-side filter in `scripts/release/build-metainfo.py`
    /// form a defense-in-depth chain; this method is the shared
    /// trust-anchor primitive that future callers should reach for.
    pub fn find_binary_for_platform(&self, platform: &str) -> Option<(&str, &BinaryEntry)> {
        let suffix = format!("-v{}", self.client_version);
        let suffix_exe = format!("-v{}.exe", self.client_version);
        for (k, v) in &self.binaries {
            if v.platform == platform && (k.ends_with(&suffix) || k.ends_with(&suffix_exe)) {
                return Some((k.as_str(), v));
            }
        }
        None
    }

    /// Compute the canonical platform key for the current target, in
    /// the `os/arch` form used by schema-v2 metainfo
    /// (`linux/amd64`, `linux/arm64`, `windows/amd64`, `macos/arm64`).
    pub fn current_platform() -> String {
        let os = std::env::consts::OS;
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            // 32-bit ARM (armv7-unknown-linux-musleabihf reports "arm") —
            // the only 32-bit ARM target we ship, named to match the
            // `omtc-linux-armv7-v*` artifact / `linux/armv7` metainfo key.
            "arm" => "armv7",
            other => other,
        };
        format!("{os}/{arch}")
    }
}

/// Result of comparing on-disk client version to a metainfo document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionCompare {
    /// Metainfo declares a newer client_version than current.
    Upgrade { from: String, to: String },
    /// Versions are byte-equal.
    UpToDate(String),
    /// Current is ahead of metainfo (e.g. local dev build vs prod). Caller
    /// should warn but never auto-downgrade.
    Ahead { current: String, metainfo: String },
    /// Either side is unparseable — treat as "nothing to do" but surface
    /// the raw values so the caller can log them.
    Unknown { current: String, metainfo: String },
}

/// Compare two semver-ish version strings (`MAJOR.MINOR.PATCH`). Anything
/// that fails to parse falls back to `VersionCompare::Unknown` so we never
/// accidentally trigger an upgrade on garbage input.
pub fn compare_versions(current: &str, metainfo: &str) -> VersionCompare {
    if current == metainfo {
        return VersionCompare::UpToDate(current.to_string());
    }
    let parse = release_version;
    match (parse(current), parse(metainfo)) {
        (Some(c), Some(m)) if m > c => VersionCompare::Upgrade {
            from: current.to_string(),
            to: metainfo.to_string(),
        },
        (Some(c), Some(m)) if c > m => VersionCompare::Ahead {
            current: current.to_string(),
            metainfo: metainfo.to_string(),
        },
        (Some(_), Some(_)) => VersionCompare::UpToDate(current.to_string()),
        _ => VersionCompare::Unknown {
            current: current.to_string(),
            metainfo: metainfo.to_string(),
        },
    }
}

/// Release tags are version identifiers, never URL fragments or file paths.
pub fn release_version(raw: &str) -> Option<semver::Version> {
    if raw.len() > 80 { return None; }
    let v = semver::Version::parse(raw).ok()?;
    (v.build.is_empty() && v.major <= u32::MAX.into() && v.minor <= u32::MAX.into()
        && v.patch <= u32::MAX.into()).then_some(v)
}

pub fn requested_version(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    release_version(raw.strip_prefix('v').unwrap_or(raw))
        .map(|v| v.to_string())
        .ok_or_else(|| "expected X.Y.Z or X.Y.Z-beta.N".to_string())
}

/// GitHub, Gitee and their mirrored URLs use tag-specific directories.
/// A self-hosted flat channel can serve its own manifest at the configured URL.
pub fn release_channel_for_version(channel: &str, version: &str) -> Result<String, String> {
    let target = requested_version(version)?;
    let channel = channel.trim_end_matches('/');
    if let Some(prefix) = channel.strip_suffix("/releases/latest/download") {
        return Ok(format!("{prefix}/releases/download/v{target}"));
    }
    if let Some((base, tag)) = channel.rsplit_once("/releases/download/")
        && (tag == "latest" || requested_version(tag).is_ok())
    {
        return Ok(format!("{base}/releases/download/v{target}"));
    }
    Ok(channel.to_string())
}

#[cfg(test)]
mod version_targets {
    use super::*;
    #[test]
    fn tag_paths_and_version_order() {
        for suffix in ["latest/download", "download/latest", "download/v5.8.1"] {
            assert_eq!(release_channel_for_version(&format!("https://host/repo/releases/{suffix}"), "v5.9.0-beta.2").unwrap(),
                "https://host/repo/releases/download/v5.9.0-beta.2");
        }
        assert_eq!(release_channel_for_version("https://host/dist", "5.9.0").unwrap(), "https://host/dist");
        for invalid in ["", "5.9", "../5.9.0", "5.9.0?x", "5.9.0+build"] {
            assert!(requested_version(invalid).is_err());
        }
        assert!(release_version("5.9.0-beta.10") > release_version("5.9.0-beta.2"));
        assert!(release_version("5.9.0") > release_version("5.9.0-rc.1"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v2() -> Metainfo {
        let mut binaries = BTreeMap::new();
        binaries.insert(
            "omtc-linux-amd64-v3.26.0".to_string(),
            BinaryEntry {
                sha256: "a".repeat(64),
                size: 5_489_552,
                manifest: "omtc-linux-amd64-v3.26.0.manifest.json".to_string(),
                platform: "linux/amd64".to_string(),
                generated_at: Some("2026-04-23T09:00:00Z".to_string()),
            },
        );
        binaries.insert(
            "omtc-linux-arm64-v3.26.0".to_string(),
            BinaryEntry {
                sha256: "b".repeat(64),
                size: 4_661_608,
                manifest: "omtc-linux-arm64-v3.26.0.manifest.json".to_string(),
                platform: "linux/arm64".to_string(),
                generated_at: Some("2026-04-23T09:00:00Z".to_string()),
            },
        );
        binaries.insert(
            "omtc-windows-amd64-v3.26.0.exe".to_string(),
            BinaryEntry {
                sha256: "c".repeat(64),
                size: 4_560_384,
                manifest: "omtc-windows-amd64-v3.26.0.exe.manifest.json".to_string(),
                platform: "windows/amd64".to_string(),
                generated_at: Some("2026-04-23T09:00:00Z".to_string()),
            },
        );
        let mut sha = BTreeMap::new();
        sha.insert("ui/terminal.a1b2c3d4.html".to_string(), "aaaa".to_string());
        Metainfo {
            schema_version: 2,
            project_version: "3.26.0".to_string(),
            client_version: "3.26.0".to_string(),
            generated_at: "2026-04-23T09:00:00Z".to_string(),
            git_commit: None,
            changelog: None,
            ui: Ui {
                entry: UiEntry {
                    terminal: "ui/terminal.a1b2c3d4.html".to_string(),
                    admin: "ui/admin.e5f6a7b8.html".to_string(),
                    trusted_devices: "ui/trusted-devices.90112233.html".to_string(),
                },
                sha256: sha,
            },
            install_sh: Some("install-v3.26.0.sh".to_string()),
            binaries,
            signature: None,
        }
    }

    #[test]
    fn roundtrip_pretty_json_v2() {
        let m = sample_v2();
        let s = m.to_pretty_json();
        let parsed = Metainfo::parse(s.as_bytes()).unwrap();
        assert_eq!(m, parsed);
    }

    #[test]
    fn parse_minimal_required_fields_v2() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.26.0",
          "client_version": "3.26.0",
          "generated_at": "2026-04-23T09:00:00Z",
          "ui": {
            "entry": {
              "terminal": "ui/terminal.html",
              "admin": "ui/admin.html",
              "trusted_devices": "ui/trusted-devices.html"
            }
          },
          "binaries": {
            "omtc-linux-amd64-v3.26.0": {
              "sha256": "deadbeef",
              "size": 1234,
              "manifest": "omtc-linux-amd64-v3.26.0.manifest.json",
              "platform": "linux/amd64"
            }
          }
        }"#;
        let m = Metainfo::parse(json).unwrap();
        assert_eq!(m.schema_version, 2);
        assert_eq!(m.client_version, "3.26.0");
        assert!(m.install_sh.is_none());
        assert!(m.ui.sha256.is_empty());
        let (k, v) = m.find_binary_for_platform("linux/amd64").unwrap();
        assert_eq!(k, "omtc-linux-amd64-v3.26.0");
        assert_eq!(v.size, 1234);
        assert!(v.generated_at.is_none());
    }

    #[test]
    fn parse_rejects_garbage() {
        let err = Metainfo::parse(b"not json at all").unwrap_err();
        assert!(matches!(err, MetainfoError::ParseError(_)));
    }

    #[test]
    fn parse_rejects_missing_required_field() {
        let json = br#"{"client_version": "3.9.0"}"#;
        let err = Metainfo::parse(json).unwrap_err();
        assert!(matches!(err, MetainfoError::ParseError(_)));
    }

    #[test]
    fn parse_rejects_missing_ui_section() {
        // v2 requires `ui.entry` — a v1-style doc (no `ui`) must be rejected.
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.26.0",
          "client_version": "3.26.0",
          "generated_at": "2026-04-23T09:00:00Z",
          "binaries": {}
        }"#;
        let err = Metainfo::parse(json).unwrap_err();
        assert!(matches!(err, MetainfoError::ParseError(_)));
    }

    #[test]
    fn find_binary_for_platform_returns_none_on_unknown() {
        let m = sample_v2();
        assert!(m.find_binary_for_platform("windows/arm64").is_none());
        assert!(m.find_binary_for_platform("macos/arm64").is_none());
    }

    #[test]
    fn find_binary_for_platform_finds_by_structured_key() {
        let m = sample_v2();
        let (k, v) = m.find_binary_for_platform("linux/arm64").unwrap();
        assert_eq!(k, "omtc-linux-arm64-v3.26.0");
        assert_eq!(v.platform, "linux/arm64");
    }

    /// Regression: when `binaries` lists multiple historical versions
    /// for the same platform, the lookup must resolve to the entry
    /// matching `client_version`, not the BTreeMap-first key. Mirrors
    /// the prod-incident scenario reproduced in
    /// `omtc_lib::metainfo_upgrade::tests::plan_picks_current_version_when_multiple_versions_present`.
    #[test]
    fn find_binary_for_platform_picks_current_version() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.31.0",
          "client_version": "3.34.0",
          "generated_at": "2026-04-25T07:00:00Z",
          "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"},"sha256":{}},
          "install_sh": "install-v3.34.0.sh",
          "binaries": {
            "omtc-linux-amd64-v3.26.2": {"sha256":"old","size":1,"manifest":"omtc-linux-amd64-v3.26.2.manifest.json","platform":"linux/amd64"},
            "omtc-linux-amd64-v3.34.0": {"sha256":"new","size":3,"manifest":"omtc-linux-amd64-v3.34.0.manifest.json","platform":"linux/amd64"},
            "omtc-windows-amd64-v3.34.0.exe": {"sha256":"win","size":4,"manifest":"omtc-windows-amd64-v3.34.0.exe.manifest.json","platform":"windows/amd64"}
          }
        }"#;
        let m = Metainfo::parse(json).unwrap();
        let (k, _) = m.find_binary_for_platform("linux/amd64").unwrap();
        assert_eq!(k, "omtc-linux-amd64-v3.34.0");
        let (k, _) = m.find_binary_for_platform("windows/amd64").unwrap();
        assert_eq!(k, "omtc-windows-amd64-v3.34.0.exe");
    }

    /// Defense-in-depth: a metainfo that lists ONLY a stale version for
    /// the requested platform (no entry matching `client_version`) must
    /// fail the lookup rather than fall back to the stale entry.
    #[test]
    fn find_binary_for_platform_rejects_when_only_stale_present() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.31.0",
          "client_version": "3.34.0",
          "generated_at": "2026-04-25T07:00:00Z",
          "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"},"sha256":{}},
          "install_sh": "install-v3.34.0.sh",
          "binaries": {
            "omtc-linux-amd64-v3.26.2": {"sha256":"old","size":1,"manifest":"omtc-linux-amd64-v3.26.2.manifest.json","platform":"linux/amd64"}
          }
        }"#;
        let m = Metainfo::parse(json).unwrap();
        assert!(m.find_binary_for_platform("linux/amd64").is_none());
    }

    #[test]
    fn compare_versions_equal_is_uptodate() {
        let v = compare_versions("3.8.2", "3.8.2");
        assert_eq!(v, VersionCompare::UpToDate("3.8.2".into()));
    }

    #[test]
    fn compare_versions_metainfo_higher_is_upgrade() {
        let v = compare_versions("3.8.2", "3.9.0");
        assert_eq!(
            v,
            VersionCompare::Upgrade {
                from: "3.8.2".into(),
                to: "3.9.0".into()
            }
        );
    }

    #[test]
    fn compare_versions_current_higher_is_ahead() {
        let v = compare_versions("3.9.0", "3.8.2");
        assert_eq!(
            v,
            VersionCompare::Ahead {
                current: "3.9.0".into(),
                metainfo: "3.8.2".into()
            }
        );
    }

    #[test]
    fn compare_versions_garbage_is_unknown() {
        let v = compare_versions("3.8.2", "not-a-version");
        assert!(matches!(v, VersionCompare::Unknown { .. }));
    }

    #[test]
    fn compare_versions_handles_patch_bump() {
        let v = compare_versions("3.8.2", "3.8.10");
        assert_eq!(
            v,
            VersionCompare::Upgrade {
                from: "3.8.2".into(),
                to: "3.8.10".into()
            }
        );
    }

    #[test]
    fn parse_accepts_signature_field() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.26.0",
          "client_version": "3.26.0",
          "generated_at": "2026-04-23T09:00:00Z",
          "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
          "binaries": {},
          "signature": "dGVzdHNpZw=="
        }"#;
        let m = Metainfo::parse(json).unwrap();
        assert_eq!(m.signature.as_deref(), Some("dGVzdHNpZw=="));
    }

    #[test]
    fn parse_accepts_git_commit_field() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.26.0",
          "client_version": "3.26.0",
          "generated_at": "2026-04-23T09:00:00Z",
          "git_commit": "0123456789abcdef0123456789abcdef01234567",
          "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
          "binaries": {}
        }"#;
        let m = Metainfo::parse(json).unwrap();
        assert_eq!(
            m.git_commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
    }

    #[test]
    fn parse_accepts_missing_signature() {
        let json = br#"{
          "schema_version": 2,
          "project_version": "3.26.0",
          "client_version": "3.26.0",
          "generated_at": "2026-04-23T09:00:00Z",
          "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
          "binaries": {}
        }"#;
        let m = Metainfo::parse(json).unwrap();
        assert!(m.signature.is_none());
    }

    #[test]
    fn roundtrip_excludes_none_signature() {
        let m = sample_v2();
        let json = m.to_pretty_json();
        assert!(!json.contains("signature"));
    }

    #[test]
    fn current_platform_is_slash_separated_lower() {
        let p = Metainfo::current_platform();
        assert!(p.contains('/'), "expected os/arch, got: {p}");
        assert_eq!(p, p.to_lowercase());
    }
}

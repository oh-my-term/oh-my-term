//! Interop parity: the fixture produced by
//! `scripts/release/test_build_metainfo.py` must parse into the Rust
//! `Metainfo` struct cleanly, with every field populated as expected.
//!
//! This is a Python↔Rust handshake test. If the emitter in
//! `scripts/release/build-metainfo.py` drifts from the Rust schema
//! defined in `crates/omt-common/src/metainfo.rs`, one of the two will
//! break — and the failure surfaces HERE, not in production when
//! `omtc upgrade` can't parse the metainfo anymore.

use omt_common::metainfo::Metainfo;

const FIXTURE: &str = include_str!("../fixtures/metainfo_v2_sample.json");

#[test]
fn python_fixture_parses_via_serde() {
    let m =
        Metainfo::parse(FIXTURE.as_bytes()).expect("python-generated metainfo parses via serde");

    assert_eq!(m.schema_version, 2);
    assert_eq!(m.client_version, "3.26.0");
    assert_eq!(m.project_version, "3.26.0");
    assert_eq!(
        m.git_commit.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(m.install_sh.as_deref(), Some("install-v3.26.0.sh"));
    assert_eq!(
        m.binaries.len(),
        13,
        "expected runtime+gz twins and app binaries (launcher retired, gitea#29)"
    );
    assert!(m.ui.entry.terminal.is_empty());
    assert!(m.ui.entry.admin.is_empty());
    assert!(m.ui.entry.trusted_devices.is_empty());
    assert!(m.ui.sha256.is_empty());

    // Platform-match resolution on a realistic shape. The standalone
    // launcher was retired (gitea#29), so the catalog carries the bare
    // runtime entry and its gz twin per platform — nothing else.
    let linux_amd64: Vec<_> = m
        .binaries
        .iter()
        .filter(|(_, v)| v.platform == "linux/amd64")
        .collect();
    assert_eq!(
        linux_amd64.len(),
        2,
        "omtc + gz twin on linux/amd64 (no launcher, gitea#29)"
    );
    let (omtc_key, omtc_entry) = linux_amd64
        .iter()
        .find(|(k, _)| k.starts_with("omtc-") && !k.ends_with(".gz"))
        .expect("bare omtc entry present");
    assert_eq!(*omtc_key, "omtc-linux-amd64-v3.26.0");
    assert_eq!(
        omtc_entry.manifest,
        "omtc-linux-amd64-v3.26.0.manifest.json"
    );
    assert_eq!(omtc_entry.sha256.len(), 64, "sha256 must be 64 hex chars");

    // The gz twin is its own signed artifact: same platform, own manifest,
    // sha over the compressed bytes.
    let (gz_key, gz_entry) = linux_amd64
        .iter()
        .find(|(k, _)| k.starts_with("omtc-") && k.ends_with(".gz"))
        .expect("gz twin entry present");
    assert_eq!(*gz_key, "omtc-linux-amd64-v3.26.0.gz");
    assert_eq!(gz_entry.platform, "linux/amd64");
    assert_eq!(gz_entry.manifest, "omtc-linux-amd64-v3.26.0.gz.manifest.json");
    assert_eq!(gz_entry.sha256.len(), 64, "sha256 must be 64 hex chars");

    let macos_arm64: Vec<_> = m
        .binaries
        .iter()
        .filter(|(_, v)| v.platform == "macos/arm64")
        .collect();
    assert_eq!(
        macos_arm64.len(),
        3,
        "omtc + gz twin + desktop app on macos/arm64"
    );
    assert!(
        macos_arm64
            .iter()
            .any(|(k, _)| k.as_str() == "omtc-darwin-arm64-v3.26.0"),
        "darwin artifact filename must advertise Rust runtime platform macos/arm64"
    );
    let desktop_windows = m
        .binaries
        .get("omtn-desktop-windows-amd64-v3.26.0.zip")
        .expect("desktop windows app entry present");
    assert_eq!(desktop_windows.platform, "windows/amd64");
    assert!(
        desktop_windows.manifest.is_empty(),
        "desktop app entries should not point at omtc-style manifests"
    );
    assert_eq!(
        desktop_windows.generated_at.as_deref(),
        Some("2026-04-23T09:00:00Z")
    );
    let desktop_macos = m
        .binaries
        .get("omtn-desktop-macos-arm64-v3.26.0.app.tar.gz")
        .expect("desktop macOS app entry present");
    assert_eq!(desktop_macos.platform, "macos/arm64");
    assert!(desktop_macos.manifest.is_empty());
    let mobile_android = m
        .binaries
        .get("omtn-android-v3.26.0.apk")
        .expect("mobile android app entry present");
    assert_eq!(mobile_android.platform, "android/arm64");
    assert!(mobile_android.manifest.is_empty());
    assert_eq!(
        mobile_android.generated_at.as_deref(),
        Some("2026-04-23T09:00:00Z")
    );
    assert!(
        m.binaries
            .values()
            .all(|v| !v.platform.starts_with("darwin/")),
        "metainfo platform keys must match std::env::consts::OS, not artifact filename tokens"
    );
}

#[test]
fn python_fixture_is_compact_canonical_form() {
    // `json.dumps(..., separators=(',',':'), sort_keys=True)` output has
    // no whitespace between tokens. If somebody flips `--pretty`
    // accidentally this check catches it.
    let body = FIXTURE.trim_end_matches('\n');
    assert!(
        !body.contains("\n  "),
        "fixture should be compact, not pretty-printed"
    );
    // Sanity: first char is `{` and last is `}` — no BOM or junk.
    assert!(body.starts_with('{'));
    assert!(body.ends_with('}'));
}

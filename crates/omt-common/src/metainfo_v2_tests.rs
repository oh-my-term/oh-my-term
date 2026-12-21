//! Schema-v2 parse fixture tests.
//!
//! The unit tests alongside `metainfo.rs` cover round-trip + field
//! validation. This module uses one canonical v2 sample (matching the
//! spec §4.5 shape byte-for-byte) so any future drift between the
//! serializer and the on-disk schema surfaces here immediately.

use crate::metainfo::Metainfo;

const SAMPLE: &str = r#"{
  "schema_version": 2,
  "project_version": "3.26.0",
  "client_version": "3.26.0",
  "generated_at": "2026-04-23T09:00:00Z",
  "ui": {
    "entry": {
      "terminal": "ui/terminal.a1b2c3d4.html",
      "admin": "ui/admin.e5f6a7b8.html",
      "trusted_devices": "ui/trusted-devices.90112233.html"
    },
    "sha256": {
      "ui/terminal.a1b2c3d4.html": "aaaa",
      "ui/admin.e5f6a7b8.html": "bbbb",
      "ui/trusted-devices.90112233.html": "cccc"
    }
  },
  "install_sh": "install-v3.26.0.sh",
  "binaries": {
    "omtc-linux-amd64-v3.26.0": {"sha256":"dd","size":1234,"manifest":"omtc-linux-amd64-v3.26.0.manifest.json","platform":"linux/amd64"}
  }
}"#;

#[test]
fn parse_v2() {
    let m: Metainfo = serde_json::from_str(SAMPLE).unwrap();
    assert_eq!(m.schema_version, 2);
    assert_eq!(m.ui.entry.terminal, "ui/terminal.a1b2c3d4.html");
    assert_eq!(m.ui.entry.admin, "ui/admin.e5f6a7b8.html");
    assert_eq!(
        m.ui.entry.trusted_devices,
        "ui/trusted-devices.90112233.html"
    );
    assert_eq!(
        m.ui.sha256.get("ui/terminal.a1b2c3d4.html").unwrap(),
        "aaaa"
    );
    assert_eq!(m.install_sh.as_deref(), Some("install-v3.26.0.sh"));
    let bin = m.binaries.get("omtc-linux-amd64-v3.26.0").unwrap();
    assert_eq!(bin.platform, "linux/amd64");
    assert_eq!(bin.manifest, "omtc-linux-amd64-v3.26.0.manifest.json");
    assert_eq!(bin.size, 1234);
    assert_eq!(bin.sha256, "dd");
}

#[test]
fn resolve_by_platform() {
    let m: Metainfo = serde_json::from_str(SAMPLE).unwrap();
    let (k, v) = m.find_binary_for_platform("linux/amd64").unwrap();
    assert_eq!(k, "omtc-linux-amd64-v3.26.0");
    assert_eq!(v.size, 1234);
    assert!(m.find_binary_for_platform("windows/arm64").is_none());
}

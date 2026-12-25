//! First-launch seeding: extract the APK-bundled `bundle.tar.gz` into
//! `<app-data>/web/active/` so the WebView has assets to serve immediately.
//!
//! On Android the bundle bytes come from the APK `assets/` directory via
//! `storage::read_asset`. On the host (tests, `cargo check`) we read from
//! `target/web-bundle/bundle.tar.gz` produced by `build.rs`.
//!
//! The actual extraction is delegated to `omta_updater::seed_from_bundle_if_needed`
//! — we do NOT re-implement it here.

use crate::error::{MobileError, Result};
use crate::shell_config::bundled_omta_version;
use omta_updater::{seed_from_bundle_if_needed, State, StateMachine, Store};
use std::path::Path;

/// Load the APK-bundled `web-bundle/bundle.tar.gz` bytes.
///
/// - **Android**: reads from the APK `assets/` directory via `AssetManager`.
/// - **Host** (non-Android): reads `target/web-bundle/bundle.tar.gz` written by
///   `build.rs` at compile time. Used for `cargo test` and `cargo check`.
pub fn load_bundle_from_apk() -> Result<Vec<u8>> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        crate::storage::read_asset("web-bundle/bundle.bin").map_err(MobileError::from)
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        // build.rs writes the bundle here for every non-Android build.
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // Walk up from the crate manifest to find the `target/` directory.
        // Typical layout: <workspace>/target/web-bundle/bundle.tar.gz
        // CARGO_MANIFEST_DIR is <workspace>/crates/omtn-android, so go up two levels.
        let bundle_path = manifest_dir
            .ancestors()
            .find(|p| p.join("target").is_dir())
            .map(|root| root.join("target/web-bundle/bundle.tar.gz"))
            .ok_or_else(|| {
                MobileError::Storage(
                    "host: could not locate target/web-bundle/bundle.tar.gz — \
                     run `cargo build -p omtn-android` first"
                        .into(),
                )
            })?;
        std::fs::read(&bundle_path).map_err(|e| {
            MobileError::Storage(format!("host: read {} failed: {e}", bundle_path.display()))
        })
    }
}

/// Populate `<root>/web/active/` from the APK bundle if needed.
///
/// Constructs a `Store` rooted at `root/web/`, loads (or creates) the
/// `state.json`, calls `seed_from_bundle_if_needed`, and returns `true` if
/// assets were actually extracted.
pub fn seed_active(root: &Path, bundle_bytes: &[u8]) -> Result<bool> {
    let web_root = root.join("web");
    let store = Store::new(&web_root);
    store.ensure_layout()?;
    let mut state = load_or_new_state(&store)?;
    let seeded = seed_from_bundle_if_needed(&store, &mut state, bundled_omta_version(), bundle_bytes)?;
    Ok(seeded)
}

fn load_or_new_state(store: &Store) -> Result<State> {
    let p = store.state_path();
    if p.exists() {
        State::load(&p).map_err(MobileError::from)
    } else {
        Ok(State {
            current_version: "0.0.0".into(),
            previous_version: None,
            previous_built_at: None,
            state: StateMachine::Active,
            last_seen_built_at: 0,
            pending_next_pubkey: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use tar::{Builder, Header};
    use tempfile::TempDir;

    /// Build a minimal valid bundle (terminal.html + FILES.sha256).
    fn make_bundle(html: &[u8]) -> Vec<u8> {
        let mut hash = String::new();
        for b in Sha256::digest(html).iter() {
            hash.push_str(&format!("{b:02x}"));
        }
        let manifest = format!("{hash}  terminal.html\n");

        let gz = GzEncoder::new(Vec::new(), Compression::fast());
        let mut builder = Builder::new(gz);

        let mut h = Header::new_gnu();
        h.set_size(html.len() as u64);
        h.set_mode(0o644);
        h.set_path("terminal.html").unwrap();
        h.set_cksum();
        builder.append(&h, Cursor::new(html)).unwrap();

        let mut h2 = Header::new_gnu();
        h2.set_size(manifest.len() as u64);
        h2.set_mode(0o644);
        h2.set_path("FILES.sha256").unwrap();
        h2.set_cksum();
        builder
            .append(&h2, Cursor::new(manifest.as_bytes()))
            .unwrap();

        let mut finished = builder.into_inner().unwrap().finish().unwrap();
        finished.flush().unwrap();
        finished
    }

    #[test]
    fn seed_active_populates_active_dir() {
        let td = TempDir::new().unwrap();
        let bundle = make_bundle(b"<html>hello</html>");
        let seeded = seed_active(td.path(), &bundle).unwrap();
        assert!(seeded, "expected seed on first launch");
        let active = td.path().join("web/active");
        assert!(
            active.join("terminal.html").exists(),
            "terminal.html must exist in active/"
        );
        assert!(
            active.join("FILES.sha256").exists(),
            "FILES.sha256 must exist in active/"
        );
    }

    #[test]
    fn seed_active_noop_when_already_present() {
        let td = TempDir::new().unwrap();
        let bundle = make_bundle(b"<html>hello</html>");
        // First call seeds.
        let first = seed_active(td.path(), &bundle).unwrap();
        assert!(first);
        // Second call with the same bundle should be a no-op.
        let second = seed_active(td.path(), &bundle).unwrap();
        assert!(!second, "expected no-op on second launch");
    }
}

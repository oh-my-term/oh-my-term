use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use flate2::{write::GzEncoder, Compression};
use omt_common::canonical_json::canonicalize;
use omta_updater::{
    activate_pending,
    error::{Result, WebUpdaterError},
    http::HttpSource,
    install_update, load_or_new_state, mark_failed, mark_healthy, probe_update,
    reconcile_unavailable_active_fallback, InstallInput, InstallOutcome, ProbeOutcome, State,
    StateMachine, Store,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};
use tempfile::TempDir;

struct FakeHttp {
    bodies: HashMap<String, Vec<u8>>,
}

impl HttpSource for FakeHttp {
    fn fetch(&self, url: &str, cap: usize) -> Result<Vec<u8>> {
        let body = self
            .bodies
            .get(url)
            .ok_or_else(|| WebUpdaterError::Io(format!("404 {url}")))?;
        if body.len() > cap {
            return Err(WebUpdaterError::DownloadOversize { cap: cap as u64 });
        }
        Ok(body.clone())
    }

    fn fetch_to_file(&self, url: &str, dest: &Path, cap: u64) -> Result<()> {
        let body = self
            .bodies
            .get(url)
            .ok_or_else(|| WebUpdaterError::Io(format!("404 {url}")))?;
        if body.len() as u64 > cap {
            return Err(WebUpdaterError::DownloadOversize { cap });
        }
        std::fs::write(dest, body)?;
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn build_bundle(html: &[u8]) -> Vec<u8> {
    let files = format!("{}  terminal.html\n", hex(&Sha256::digest(html)));
    let gzip = GzEncoder::new(Vec::new(), Compression::fast());
    let mut tar = Builder::new(gzip);
    for (path, bytes) in [("terminal.html", html), ("FILES.sha256", files.as_bytes())] {
        let mut header = Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_path(path).unwrap();
        header.set_cksum();
        tar.append(&header, Cursor::new(bytes)).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn signed_manifest(
    signing_key: &SigningKey,
    bundle: &[u8],
    version: &str,
    built_at: i64,
    bundle_url: &str,
    next_key: [u8; 32],
) -> Vec<u8> {
    let mut value = json!({
        "schema_version": 1,
        "artifact": "omta",
        "version": version,
        "built_at": built_at,
        "bundle_format": 1,
        "bundle": {
            "url": bundle_url,
            "sha256": hex(&Sha256::digest(bundle)),
            "size": bundle.len(),
        },
        "min_omtn_contract": 2,
        "next_pubkey": STANDARD.encode(next_key),
        "next_pubkey_hash": hex(&Sha256::digest(next_key)),
    });
    let signature = signing_key.sign(&canonicalize(&value));
    value["signature"] = Value::String(STANDARD.encode(signature.to_bytes()));
    serde_json::to_vec(&value).unwrap()
}

fn fixture(version: &str) -> (TempDir, Store, State) {
    let temp = TempDir::new().unwrap();
    let store = Store::new(temp.path());
    store.ensure_layout().unwrap();
    std::fs::create_dir_all(store.active()).unwrap();
    std::fs::write(store.active().join("_marker"), "old").unwrap();
    let state = State::new(version, 100);
    (temp, store, state)
}

#[test]
fn download_is_pending_until_next_start_then_health_commits_key() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let next_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) }.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>new</html>");
    let manifest_url = "https://cdn.example/channels/stable/omta-update.json";
    let bundle_url = "https://cdn.example/channels/stable/omta-v3.41.3.tar.gz";
    let manifest = signed_manifest(
        &signing_key,
        &bundle,
        "3.41.3",
        200,
        "omta-v3.41.3.tar.gz",
        next_key,
    );
    let http = FakeHttp {
        bodies: HashMap::from([(manifest_url.into(), manifest), (bundle_url.into(), bundle)]),
    };
    let (_temp, store, mut state) = fixture("3.41.2");
    // Version is the rollback/replay authority. A publisher clock moving
    // backwards must not block a correctly signed higher version.
    state.last_seen_built_at = 300;
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };

    let outcome = install_update(&input, &store, &mut state, &http).unwrap();
    assert!(matches!(outcome, InstallOutcome::UpdateReady { .. }));
    assert_eq!(state.state, StateMachine::UpdateReady);
    assert_eq!(state.current_version, "3.41.2");
    assert_eq!(state.pending_version.as_deref(), Some("3.41.3"));
    assert_eq!(state.last_seen_built_at, 300);
    assert_eq!(
        std::fs::read_to_string(store.active().join("_marker")).unwrap(),
        "old"
    );
    assert!(store.pending().join("terminal.html").exists());

    assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
    assert_eq!(state.state, StateMachine::HealthCheck);
    assert_eq!(state.current_version, "3.41.3");
    assert!(store.active().join("terminal.html").exists());
    assert_eq!(
        std::fs::read_to_string(store.previous().join("_marker")).unwrap(),
        "old"
    );

    let rotated = mark_healthy(&store, &mut state).unwrap();
    assert_eq!(rotated, Some(next_key));
    assert_eq!(state.state, StateMachine::Active);
    assert!(!store.previous().exists());
}

#[test]
fn failed_health_rolls_back_quarantines_and_keeps_highest_seen() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>bad</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.3", 200, "omta.tar.gz", pinned);
    let http = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), manifest),
            ("https://cdn.example/omta.tar.gz".into(), bundle),
        ]),
    };
    let (_temp, store, mut state) = fixture("3.41.2");
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    install_update(&input, &store, &mut state, &http).unwrap();
    activate_pending(&store, &mut state, Some(&pinned)).unwrap();
    mark_failed(&store, &mut state, "3.40.0").unwrap();

    assert_eq!(state.current_version, "3.41.2");
    assert_eq!(state.highest_seen_version, "3.41.3");
    assert_eq!(state.failed_version.as_deref(), Some("3.41.3"));
    assert_eq!(state.last_seen_built_at, 200);
    assert_eq!(state.state, StateMachine::RolledBack);
    assert!(matches!(
        install_update(&input, &store, &mut state, &http).unwrap(),
        InstallOutcome::Quarantined { ref version } if version == "3.41.3"
    ));
}

#[test]
fn state_is_created_then_loaded_without_losing_quarantine() {
    let temp = TempDir::new().unwrap();
    let store = Store::new(temp.path());
    let mut state = load_or_new_state(&store, "3.40.0").unwrap();
    assert_eq!(state.current_version, "3.40.0");
    state.failed_version = Some("3.41.0".into());
    state.save_atomic(&store.state_path()).unwrap();
    let loaded = load_or_new_state(&store, "9.0.0").unwrap();
    assert_eq!(loaded.current_version, "3.40.0");
    assert_eq!(loaded.failed_version.as_deref(), Some("3.41.0"));
}

#[test]
fn activation_recovers_both_filesystem_swap_crash_boundaries() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>new</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.3", 200, "omta.tar.gz", pinned);
    let http = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), manifest),
            ("https://cdn.example/omta.tar.gz".into(), bundle),
        ]),
    };
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };

    for crash_after_pending_rename in [false, true] {
        let (_temp, store, mut state) = fixture("3.41.2");
        install_update(&input, &store, &mut state, &http).unwrap();
        state.previous_version = Some(state.current_version.clone());
        state.previous_built_at = Some(state.current_built_at);
        state.state = StateMachine::Swapping;
        state.save_atomic(&store.state_path()).unwrap();
        std::fs::rename(store.active(), store.previous()).unwrap();
        if crash_after_pending_rename {
            std::fs::rename(store.pending(), store.active()).unwrap();
        }

        assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
        assert_eq!(state.state, StateMachine::HealthCheck);
        assert_eq!(state.current_version, "3.41.3");
        assert!(store.active().join("terminal.html").exists());
        assert_eq!(
            std::fs::read_to_string(store.previous().join("_marker")).unwrap(),
            "old"
        );
    }
}

fn probe_input<'a>(manifest_url: &'a str, pinned: &'a [u8; 32]) -> InstallInput<'a> {
    InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: pinned,
        allow_http: false,
    }
}

#[test]
fn probe_reports_available_without_downloading_or_mutating_state() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>new</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.3", 200, "omta.tar.gz", pinned);
    // Deliberately omit the bundle body: probe must not fetch it.
    let http = FakeHttp {
        bodies: HashMap::from([(manifest_url.into(), manifest)]),
    };
    let (_temp, store, state) = fixture("3.41.2");
    let before = state.clone();
    let input = probe_input(manifest_url, &pinned);

    let outcome = probe_update(&input, &state, &http).unwrap();
    assert_eq!(
        outcome,
        ProbeOutcome::Available {
            new_version: "3.41.3".into(),
            built_at: 200,
            changelog: None,
        }
    );
    // State is untouched: no staging, no version bookkeeping moved.
    assert_eq!(state, before);
    assert_eq!(state.state, StateMachine::Active);
    assert!(state.pending_version.is_none());
    assert!(!store.pending().exists());
}

#[test]
fn probe_reports_up_to_date_for_older_manifest() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>old</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.0", 100, "omta.tar.gz", pinned);
    let http = FakeHttp {
        bodies: HashMap::from([(manifest_url.into(), manifest)]),
    };
    let (_temp, _store, state) = fixture("3.41.2");
    let input = probe_input(manifest_url, &pinned);

    assert_eq!(
        probe_update(&input, &state, &http).unwrap(),
        ProbeOutcome::UpToDate
    );
}

#[test]
fn probe_reports_quarantined_for_failed_version() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>bad</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.3", 200, "omta.tar.gz", pinned);
    let http = FakeHttp {
        bodies: HashMap::from([(manifest_url.into(), manifest)]),
    };
    let (_temp, _store, mut state) = fixture("3.41.2");
    state.failed_version = Some("3.41.3".into());
    let input = probe_input(manifest_url, &pinned);

    assert_eq!(
        probe_update(&input, &state, &http).unwrap(),
        ProbeOutcome::Quarantined {
            version: "3.41.3".into(),
        }
    );
}

#[test]
fn probe_reports_staged_update_instead_of_claiming_up_to_date() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let manifest_url = "https://cdn.example/omta-update.json";
    // No bodies at all: UpdateReady state must return before any fetch.
    let http = FakeHttp {
        bodies: HashMap::new(),
    };
    let (_temp, _store, state) = fixture("3.41.2");
    let mut state = state;
    state.state = StateMachine::UpdateReady;
    state.pending_version = Some("3.41.3".into());
    state.pending_built_at = Some(200);
    let input = probe_input(manifest_url, &pinned);

    // Folding a staged pending bundle into UpToDate made the UI claim
    // "running the latest (current)" while a newer omta waited in pending/.
    assert_eq!(
        probe_update(&input, &state, &http).unwrap(),
        ProbeOutcome::UpdateReady {
            new_version: "3.41.3".into(),
            built_at: 200,
            changelog: None,
        }
    );
}

#[test]
fn check_reports_staged_update_instead_of_claiming_up_to_date() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let manifest_url = "https://cdn.example/omta-update.json";
    // No bodies at all: the UpdateReady short-circuit must not fetch.
    let http = FakeHttp {
        bodies: HashMap::new(),
    };
    let (_temp, store, mut state) = fixture("3.41.2");
    state.state = StateMachine::UpdateReady;
    state.pending_version = Some("3.41.3".into());
    state.pending_built_at = Some(200);
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };

    let outcome = install_update(&input, &store, &mut state, &http).unwrap();
    match outcome {
        InstallOutcome::UpdateReady { new_version, built_at, .. } => {
            assert_eq!(new_version, "3.41.3");
            assert_eq!(built_at, 200);
        }
        other => panic!("expected UpdateReady, got {other:?}"),
    }
}

#[test]
fn missing_active_recovers_exact_floor_but_rejects_older_release() {
    let signing_key = {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("entropy");
        SigningKey::from_bytes(&b)
    };
    let pinned = signing_key.verifying_key().to_bytes();
    let manifest_url = "https://cdn.example/omta-update.json";
    let current = "3.41.0";
    let floor = "3.41.3";
    let latest_bundle = build_bundle(b"<html>floor recovery</html>");
    let latest_url = "https://cdn.example/omta-v3.41.3.tar.gz";
    let latest_manifest = signed_manifest(
        &signing_key,
        &latest_bundle,
        floor,
        200,
        "omta-v3.41.3.tar.gz",
        pinned,
    );
    let older_bundle = build_bundle(b"<html>historical</html>");
    let older_url = "https://cdn.example/omta-v3.41.2.tar.gz";
    let older_manifest = signed_manifest(
        &signing_key,
        &older_bundle,
        "3.41.2",
        210,
        "omta-v3.41.2.tar.gz",
        pinned,
    );
    let replay_manifest = signed_manifest(
        &signing_key,
        &latest_bundle,
        floor,
        199,
        "omta-v3.41.3.tar.gz",
        pinned,
    );
    let http = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), latest_manifest),
            (latest_url.into(), latest_bundle),
            (
                "https://cdn.example/omta-update-older.json".into(),
                older_manifest,
            ),
            (older_url.into(), older_bundle),
            (
                "https://cdn.example/omta-update-replay.json".into(),
                replay_manifest,
            ),
        ]),
    };

    let (_temp, store, mut state) = fixture(floor);
    std::fs::remove_dir_all(store.active()).unwrap();
    state.highest_seen_version = floor.into();
    state.last_seen_built_at = 199;
    reconcile_unavailable_active_fallback(&store, &mut state, current).unwrap();
    assert_eq!(state.current_version, current);
    assert_eq!(state.highest_seen_version, floor);

    let input = probe_input(manifest_url, &pinned);
    assert_eq!(
        probe_update(&input, &state, &http).unwrap(),
        ProbeOutcome::Available {
            new_version: floor.into(),
            built_at: 200,
            changelog: None,
        }
    );
    assert!(matches!(
        install_update(&input, &store, &mut state, &http).unwrap(),
        InstallOutcome::UpdateReady { new_version, .. } if new_version == floor
    ));
    assert!(!store.active().exists());
    assert!(store.pending().join("terminal.html").exists());
    assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
    mark_healthy(&store, &mut state).unwrap();
    assert_eq!(
        std::fs::read_to_string(store.active().join("terminal.html")).unwrap(),
        "<html>floor recovery</html>"
    );

    let older_input = probe_input("https://cdn.example/omta-update-older.json", &pinned);
    let (_temp, older_store, mut older_state) = fixture(floor);
    std::fs::remove_dir_all(older_store.active()).unwrap();
    older_state.highest_seen_version = floor.into();
    older_state.last_seen_built_at = 200;
    reconcile_unavailable_active_fallback(&older_store, &mut older_state, current).unwrap();
    assert_eq!(
        probe_update(&older_input, &older_state, &http).unwrap(),
        ProbeOutcome::UpToDate
    );
    assert_eq!(
        install_update(&older_input, &older_store, &mut older_state, &http).unwrap(),
        InstallOutcome::UpToDate
    );
    assert!(!older_store.pending().exists());

    let replay_input = probe_input("https://cdn.example/omta-update-replay.json", &pinned);
    assert_eq!(
        probe_update(&replay_input, &older_state, &http).unwrap(),
        ProbeOutcome::UpToDate
    );
    assert_eq!(
        install_update(&replay_input, &older_store, &mut older_state, &http).unwrap(),
        InstallOutcome::UpToDate
    );
    assert!(!older_store.pending().exists());
}

// ---------------------------------------------------------------------------
// Issue #184 N1: activation-time signed-anchor re-verification
// ---------------------------------------------------------------------------

/// Install a v3.41.3 bundle over v3.41.2 and return (store, state, pinned).
fn staged_fixture() -> (TempDir, Store, State, [u8; 32], Vec<u8>) {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>genuine new build</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "3.41.3", 200, "omta.tar.gz", pinned);
    let http = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), manifest),
            ("https://cdn.example/omta.tar.gz".into(), bundle.clone()),
        ]),
    };
    let (temp, store, mut state) = fixture("3.41.2");
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    let outcome = install_update(&input, &store, &mut state, &http).unwrap();
    assert!(matches!(outcome, InstallOutcome::UpdateReady { .. }));
    (temp, store, state, pinned, bundle)
}

#[test]
fn n1_activation_anchor_is_written_at_install() {
    let (_temp, store, _state, _pinned, _bundle) = staged_fixture();
    assert!(store.pending_manifest().is_file());
    assert!(store.pending_bundle().is_file());
}

#[test]
fn n1_tampered_extracted_tree_is_rebuilt_from_verified_bytes() {
    let (_temp, store, mut state, pinned, bundle) = staged_fixture();
    // Same-uid attacker rewrites the extracted terminal.html AND the
    // FILES.sha256 list so verify_inner_integrity alone stays green.
    let evil = b"<html>evil tampered build</html>";
    std::fs::write(store.pending().join("terminal.html"), evil).unwrap();
    let files = format!("{}  terminal.html\n", hex(&Sha256::digest(evil)));
    std::fs::write(store.pending().join("FILES.sha256"), files).unwrap();
    verify_inner_integrity_ok(&store.pending());

    assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
    // The activated content is re-extracted from the signed bundle bytes —
    // the tampered copy never reaches active/.
    let activated = std::fs::read(store.active().join("terminal.html")).unwrap();
    assert_eq!(activated, bundle_inner_html(&bundle));
}

#[test]
fn n1_tampered_anchor_bundle_is_quarantined() {
    let (_temp, store, mut state, pinned, _bundle) = staged_fixture();
    std::fs::write(store.pending_bundle(), b"tampered bundle bytes").unwrap();
    let result = activate_pending(&store, &mut state, Some(&pinned));
    assert!(result.is_err());
    assert!(!store.pending().exists());
    assert!(!store.pending_bundle().exists());
    assert_eq!(state.state, StateMachine::RolledBack);
    assert_eq!(state.failed_version.as_deref(), Some("3.41.3"));
    // active/ untouched
    assert_eq!(
        std::fs::read_to_string(store.active().join("_marker")).unwrap(),
        "old"
    );
}

#[test]
fn n1_forged_anchor_manifest_is_quarantined() {
    let (_temp, store, mut state, _pinned, bundle) = staged_fixture();
    // Attacker re-signs a manifest with their own key and swaps it in.
    let attacker_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let attacker_pub = attacker_key.verifying_key().to_bytes();
    let forged = signed_manifest(&attacker_key, &bundle, "3.41.3", 200, "omta.tar.gz", attacker_pub);
    std::fs::write(store.pending_manifest(), forged).unwrap();
    let result = activate_pending(&store, &mut state, Some(&_pinned));
    assert!(result.is_err());
    assert_eq!(state.state, StateMachine::RolledBack);
    assert!(!store.pending().exists());
}

#[test]
fn n1_missing_anchor_fail_closed() {
    let (_temp, store, mut state, pinned, _bundle) = staged_fixture();
    std::fs::remove_file(store.pending_manifest()).unwrap();
    assert!(activate_pending(&store, &mut state, Some(&pinned)).is_err());
    assert_eq!(state.state, StateMachine::RolledBack);
}

#[test]
fn n1_missing_pin_refuses_to_activate() {
    let (_temp, store, mut state, _pinned, _bundle) = staged_fixture();
    let result = activate_pending(&store, &mut state, None);
    assert!(result.is_err());
    assert_eq!(state.state, StateMachine::RolledBack);
    assert!(!store.pending().exists());
}

fn verify_inner_integrity_ok(path: &Path) {
    omta_updater::verify_inner_integrity(path).unwrap();
}

/// Extract terminal.html from a bundle tar.gz built by `build_bundle`.
fn bundle_inner_html(bundle: &[u8]) -> Vec<u8> {
    let tar = flate2::read::GzDecoder::new(Cursor::new(bundle));
    let mut archive = tar::Archive::new(tar);
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        if entry.path().unwrap().to_string_lossy() == "terminal.html" {
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut out).unwrap();
            return out;
        }
    }
    panic!("terminal.html not in bundle");
}

/// Live check against a release-host channel (omtd-gitea / omtd-github).
/// A repo release is just a plain HTTPS URL to `omta-update.json` — the
/// manifest's relative bundle.url resolves against it and redirects are
/// plain HTTPS — so the full probe→verify→stage path must work against one
/// with zero updater changes. Skips silently when the env is not set:
///   OMT_LIVE_OMTA_CHANNEL_URL=<manifest url>
///   OMT_LIVE_OMTA_CHANNEL_PIN=<b64 release pubkey>
#[test]
fn live_release_host_channel_installs() {
    let url = std::env::var("OMT_LIVE_OMTA_CHANNEL_URL").unwrap_or_default();
    let pin_b64 = std::env::var("OMT_LIVE_OMTA_CHANNEL_PIN").unwrap_or_default();
    if url.trim().is_empty() || pin_b64.trim().is_empty() {
        eprintln!("skipping: OMT_LIVE_OMTA_CHANNEL_URL / OMT_LIVE_OMTA_CHANNEL_PIN not set");
        return;
    }
    let pin_raw = STANDARD.decode(pin_b64.trim()).expect("pin must be base64");
    let pinned: [u8; 32] = pin_raw.try_into().expect("pin must decode to 32 bytes");

    let (_temp, store, mut state) = fixture("0.0.0");
    let http = omta_updater::http::ReqwestHttpSource::new(false).unwrap();
    let input = InstallInput {
        manifest_url: url.trim(),
        omtn_contract: Some(omt_common::version::OMTN_CONTRACT),
        pinned_pubkey: &pinned,
        allow_http: false,
    };

    let outcome = install_update(&input, &store, &mut state, &http).unwrap();
    match outcome {
        InstallOutcome::UpdateReady { new_version, .. } => {
            assert_eq!(new_version, state.pending_version.clone().unwrap());
        }
        other => panic!("expected UpdateReady from the live channel, got {other:?}"),
    }
    assert!(store.pending().join("terminal.html").exists());
}

/// A channel signed by a key the device did NOT pin must fail closed at both
/// entry points (probe and install), stage nothing, and leave the active
/// tree untouched — the custom-pin trust model (issue #14): the pinned key is
/// the only root of trust, whoever hosts the channel (gitea#239 R1 family).
#[test]
fn wrong_pinned_key_is_rejected_and_nothing_is_staged() {
    let signing_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let wrong_pin_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) };
    let pinned = wrong_pin_key.verifying_key().to_bytes();
    let next_key = { let mut b = [0u8; 32]; getrandom::fill(&mut b).expect("entropy"); SigningKey::from_bytes(&b) }.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>evil</html>");
    let manifest_url = "https://mirror.example/omta-update.json";
    let bundle_url = "https://mirror.example/omta-v3.41.3.tar.gz";
    let manifest = signed_manifest(
        &signing_key,
        &bundle,
        "3.41.3",
        200,
        "omta-v3.41.3.tar.gz",
        next_key,
    );
    let http = FakeHttp {
        bodies: HashMap::from([(manifest_url.into(), manifest), (bundle_url.into(), bundle)]),
    };
    let (_temp, store, mut state) = fixture("3.41.2");

    assert!(matches!(
        probe_update(&probe_input(manifest_url, &pinned), &state, &http),
        Err(WebUpdaterError::SignatureInvalid)
    ));
    let input = InstallInput {
        manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    assert!(matches!(
        install_update(&input, &store, &mut state, &http),
        Err(WebUpdaterError::SignatureInvalid)
    ));

    // Fail closed means fail EMPTY: no pending tree, no state advance, and
    // the active bundle byte-identical to before the attempt.
    assert!(!store.pending().exists());
    assert_eq!(state.pending_version, None);
    assert_eq!(state.current_version, "3.41.2");
    assert_eq!(
        std::fs::read_to_string(store.active().join("_marker")).unwrap(),
        "old"
    );
}

#[test]
fn prerelease_does_not_pollute_anti_downgrade_floor() {
    let signing_key = {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("entropy");
        SigningKey::from_bytes(&b)
    };
    let pinned = signing_key.verifying_key().to_bytes();
    let (_temp, store, mut state) = fixture("5.11.2");

    // 1. Install a higher-numbered beta (e.g. 5.11.6-beta), activate, fail health check -> roll back to 5.11.2.
    let beta6_bundle = build_bundle(b"<html>beta6</html>");
    let beta6_manifest_url = "https://cdn.example/omta-v5.11.6-beta.manifest.json";
    let beta6_bundle_url = "https://cdn.example/omta-v5.11.6-beta.tar.gz";
    let beta6_manifest = signed_manifest(
        &signing_key,
        &beta6_bundle,
        "5.11.6-beta",
        500,
        "omta-v5.11.6-beta.tar.gz",
        pinned,
    );
    let http6 = FakeHttp {
        bodies: HashMap::from([
            (beta6_manifest_url.into(), beta6_manifest),
            (beta6_bundle_url.into(), beta6_bundle),
        ]),
    };
    let input6 = InstallInput {
        manifest_url: beta6_manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    let outcome = omta_updater::install_update_target(
        &input6,
        &store,
        &mut state,
        &http6,
        Some("5.11.6-beta"),
    )
    .unwrap();
    assert!(matches!(outcome, InstallOutcome::UpdateReady { .. }));
    assert_eq!(state.highest_seen_version, "5.11.2");
    assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
    mark_failed(&store, &mut state, "5.11.2").unwrap();
    assert_eq!(state.current_version, "5.11.2");
    assert_eq!(state.highest_seen_version, "5.11.2");

    // 2. Installing 5.11.3-beta.1 succeeds (not blocked by 5.11.6-beta).
    let beta1_bundle = build_bundle(b"<html>beta1</html>");
    let beta1_manifest_url = "https://cdn.example/omta-v5.11.3-beta.1.manifest.json";
    let beta1_bundle_url = "https://cdn.example/omta-v5.11.3-beta.1.tar.gz";
    let beta1_manifest = signed_manifest(
        &signing_key,
        &beta1_bundle,
        "5.11.3-beta.1",
        600,
        "omta-v5.11.3-beta.1.tar.gz",
        pinned,
    );
    let http1 = FakeHttp {
        bodies: HashMap::from([
            (beta1_manifest_url.into(), beta1_manifest),
            (beta1_bundle_url.into(), beta1_bundle),
        ]),
    };
    let input1 = InstallInput {
        manifest_url: beta1_manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    let outcome1 = omta_updater::install_update_target(
        &input1,
        &store,
        &mut state,
        &http1,
        Some("5.11.3-beta.1"),
    )
    .unwrap();
    assert!(matches!(
        outcome1,
        InstallOutcome::UpdateReady { ref new_version, .. } if new_version == "5.11.3-beta.1"
    ));
    assert!(activate_pending(&store, &mut state, Some(&pinned)).unwrap());
    mark_healthy(&store, &mut state).unwrap();
    assert_eq!(state.current_version, "5.11.3-beta.1");
    assert_eq!(state.highest_seen_version, "5.11.2");

    // 3. Stepping to 5.11.3-beta.2 succeeds, while downgrading to older stable 5.11.1 is still blocked.
    let old_bundle = build_bundle(b"<html>old</html>");
    let old_manifest_url = "https://cdn.example/omta-v5.11.1.manifest.json";
    let old_manifest = signed_manifest(
        &signing_key,
        &old_bundle,
        "5.11.1",
        700,
        "omta-v5.11.1.tar.gz",
        pinned,
    );
    let http_old = FakeHttp {
        bodies: HashMap::from([(old_manifest_url.into(), old_manifest)]),
    };
    let input_old = InstallInput {
        manifest_url: old_manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    assert!(omta_updater::install_update_target(
        &input_old,
        &store,
        &mut state,
        &http_old,
        Some("5.11.1"),
    )
    .is_err());

    let beta2_bundle = build_bundle(b"<html>beta2</html>");
    let beta2_manifest_url = "https://cdn.example/omta-v5.11.3-beta.2.manifest.json";
    let beta2_bundle_url = "https://cdn.example/omta-v5.11.3-beta.2.tar.gz";
    let beta2_manifest = signed_manifest(
        &signing_key,
        &beta2_bundle,
        "5.11.3-beta.2",
        800,
        "omta-v5.11.3-beta.2.tar.gz",
        pinned,
    );
    let http2 = FakeHttp {
        bodies: HashMap::from([
            (beta2_manifest_url.into(), beta2_manifest),
            (beta2_bundle_url.into(), beta2_bundle),
        ]),
    };
    let input2 = InstallInput {
        manifest_url: beta2_manifest_url,
        omtn_contract: Some(2),
        pinned_pubkey: &pinned,
        allow_http: false,
    };
    let outcome2 = omta_updater::install_update_target(
        &input2,
        &store,
        &mut state,
        &http2,
        Some("5.11.3-beta.2"),
    )
    .unwrap();
    assert!(matches!(
        outcome2,
        InstallOutcome::UpdateReady { ref new_version, .. } if new_version == "5.11.3-beta.2"
    ));
}

#[test]
fn probe_loads_signed_sibling_bilingual_changelog_and_ignores_tampered_one() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ed25519_dalek::Signer;
    use omt_common::canonical_json::canonicalize_without;
    use omt_common::metainfo::BilingualChangelog;

    let signing_key = {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("entropy");
        SigningKey::from_bytes(&b)
    };
    let pinned = signing_key.verifying_key().to_bytes();
    let bundle = build_bundle(b"<html>cl</html>");
    let manifest_url = "https://cdn.example/omta-update.json";
    let manifest = signed_manifest(&signing_key, &bundle, "5.14.2", 300, "omta.tar.gz", pinned);

    let mut cl_val = serde_json::json!({
        "schema_version": 1,
        "artifact": "omta-changelog",
        "version": "5.14.2",
        "changelog": {
            "zh": "- 支持更新日志预览",
            "en": "- Preview bilingual changelogs before upgrading"
        }
    });
    let sig = signing_key.sign(&canonicalize_without(&cl_val, "signature"));
    cl_val["signature"] = serde_json::Value::String(STANDARD.encode(sig.to_bytes()));
    let signed_cl = serde_json::to_vec(&cl_val).unwrap();

    let http = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), manifest.clone()),
            (
                "https://cdn.example/omta-v5.14.2.changelog.json".into(),
                signed_cl,
            ),
        ]),
    };
    let (_temp, _store, state) = fixture("5.14.1");
    let input = probe_input(manifest_url, &pinned);
    let outcome = probe_update(&input, &state, &http).unwrap();
    assert_eq!(
        outcome,
        ProbeOutcome::Available {
            new_version: "5.14.2".into(),
            built_at: 300,
            changelog: Some(BilingualChangelog {
                zh: "- 支持更新日志预览".into(),
                en: "- Preview bilingual changelogs before upgrading".into(),
            }),
        }
    );

    // Tampered changelog must be silently discarded without breaking the update probe.
    let mut bad_cl = cl_val.clone();
    bad_cl["changelog"]["zh"] = serde_json::Value::String("- tampered".into());
    let http_bad = FakeHttp {
        bodies: HashMap::from([
            (manifest_url.into(), manifest),
            (
                "https://cdn.example/omta-v5.14.2.changelog.json".into(),
                serde_json::to_vec(&bad_cl).unwrap(),
            ),
        ]),
    };
    assert_eq!(
        probe_update(&input, &state, &http_bad).unwrap(),
        ProbeOutcome::Available {
            new_version: "5.14.2".into(),
            built_at: 300,
            changelog: None,
        }
    );
}

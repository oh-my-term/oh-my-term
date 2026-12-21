//! Smoke test that `cmd_upgrade` uses the new updater module. Because
//! `cmd_upgrade` performs a live network fetch, this test only asserts
//! that the binary with a broken release_host prints a fail-loud error
//! and exits non-zero — NOT that a real update succeeds.

use std::process::{Command, Stdio};
use tempfile::TempDir;

const TEST_RELEASE_PUBKEY_B64: &str = "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=";

/// OMT_FORCE_VERSION (debug-only escape hatch) must make `omtc version`
/// report the override, not the compiled-in CLIENT constant. Exercised by
/// Amendment D (`tests/omtc_upgrade_through_prefix.sh`) — this unit test
/// gives us a faster pre-check without spinning up a real e2e deploy.
///
/// Release builds IGNORE the env var (guarded by `#[cfg(debug_assertions)]`
/// in `current_client_version`). This test runs against the debug build
/// produced by `cargo test`, which DOES honour the env var.
#[test]
fn omt_force_version_overrides_reported_client_version() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let out = Command::new(bin)
        .arg("version")
        .env("OMT_FORCE_VERSION", "3.25.0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc version");
    assert!(
        out.status.success(),
        "omtc version should succeed; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reported = String::from_utf8_lossy(&out.stdout);
    let reported = reported.trim();
    assert_eq!(
        reported, "3.25.0",
        "OMT_FORCE_VERSION must override compiled CLIENT (got {reported:?}); \
         build must be debug (cargo test default)"
    );
}

/// Without the env var, the reported version matches the compiled-in
/// `CLIENT` constant — sanity check that the override only fires when
/// explicitly set.
#[test]
fn omtc_version_without_override_matches_client_const() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let out = Command::new(bin)
        .arg("version")
        .env_remove("OMT_FORCE_VERSION")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc version");
    assert!(out.status.success());
    let reported = String::from_utf8_lossy(&out.stdout);
    let reported = reported.trim();
    assert_eq!(reported, omt_common::version::CLIENT);
}

#[test]
fn internal_holder_version_reports_holder_contract() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let out = Command::new(bin)
        .args(["internal", "holder-version"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc internal holder-version");
    assert!(
        out.status.success(),
        "internal holder-version should succeed; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reported = String::from_utf8_lossy(&out.stdout);
    assert_eq!(reported.trim(), omt_common::version::HOLDER);
}

#[test]
fn upgrade_without_pinned_release_pubkey_fails_without_install_sh_fetch() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let out = Command::new(bin)
        .args([
            "upgrade",
            "--from-manifest",
            "--release-host",
            "http://127.0.0.1:9",
            "--no-release-fallback",
            "--yes-i-know-release-host",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");

    assert!(
        !out.status.success(),
        "upgrade must fail closed without a pinned release pubkey"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("release_pubkey_b64 missing"),
        "stderr must explain the missing pinned pubkey, got: {err}"
    );
    assert!(
        !err.contains("install.sh") && !err.contains("grace-period"),
        "upgrade must not fetch install.sh or advertise a grace period, got: {err}"
    );
}

/// A config with NO release_host falls back to the server channel, and the
/// decision says so by name: the channel-source line must carry
/// "release_host unset" so a hand-edited config (the 2026-09-21 confusion:
/// hand-editing server_url_cache to steer upgrades) can always tell WHY the
/// server URL is being used as the upgrade base.
#[test]
fn metainfo_upgrade_names_the_server_fallback_when_release_host_unset() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let cfg_dir = home.path().join(".omt");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("client.conf"),
        format!(
            "device_id=dev-1\ndevice_token=tok-1\nserver_url_cache=http://127.0.0.1:9\nrelease_pubkey_b64={TEST_RELEASE_PUBKEY_B64}\n"
        ),
    )
    .unwrap();

    let out = Command::new(bin)
        .args(["upgrade", "--yes"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        // Disable built-in public mirrors so the test exercises the offline
        // server-channel fallback without touching the public internet.
        .env("OMT_UPGRADE_MIRRORS", "off")
        // A stray SC_SERVER_URL would become the fallback base through the
        // env config and the loopback assertion below would test nothing.
        .env_remove("SC_SERVER_URL")
        .env_remove("SC_RELEASE_HOST")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "an unreachable server channel must fail, got: {err}"
    );
    assert!(
        err.contains("server channel (release_host unset)"),
        "the fallback must be named on the channel line, got: {err}"
    );
    // The fallback base IS the config's server URL — pin it so a stray env
    // override cannot satisfy the label assertion from a different channel.
    assert!(
        err.contains("http://127.0.0.1:9/metainfo.json"),
        "the failed fetch must name the loopback metainfo URL, got: {err}"
    );
}

/// The persistent `release_host` preference in client.conf feeds the
/// manifest upgrade path without a confirmation prompt (it is durable user
/// intent, not a one-shot flag), and an explicit --release-host flag that
/// disagrees with it prints a sync note.
#[test]
fn manifest_upgrade_uses_client_conf_release_host_preference() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let cfg_dir = home.path().join(".omt");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("client.conf"),
        format!(
            "device_id=dev-1\ndevice_token=tok-1\nserver_url_cache=https://omts.example\nrelease_pubkey_b64={TEST_RELEASE_PUBKEY_B64}\nrelease_host=http://127.0.0.1:9/pref/\n"
        ),
    )
    .unwrap();

    // No --release-host flag: the client.conf preference is used directly.
    let out = Command::new(bin)
        .args(["upgrade", "--from-manifest", "--no-release-fallback"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("using release_host from client.conf: http://127.0.0.1:9/pref/"),
        "client.conf preference must be reported, got: {err}"
    );
    assert!(!out.status.success(), "unreachable preferred host must fail");

    // An explicit flag that disagrees with the preference prints the note.
    let out2 = Command::new(bin)
        .args([
            "upgrade",
            "--from-manifest",
            "--release-host",
            "http://127.0.0.1:9/flag/",
            "--no-release-fallback",
            "--yes-i-know-release-host",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        err2.contains("overrides the recorded release_host preference"),
        "flag-over-preference sync note must be printed, got: {err2}"
    );
}

#[test]
fn manifest_upgrade_accepts_yes_flag_for_post_update_runtime_confirmation() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let out = Command::new(bin)
        .args([
            "upgrade",
            "--from-manifest",
            "--yes",
            "--release-host",
            "http://127.0.0.1:9",
            "--no-release-fallback",
            "--yes-i-know-release-host",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade --from-manifest --yes");

    assert!(
        !out.status.success(),
        "manifest upgrade without a pinned pubkey must still fail closed"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("unknown flag: --yes"),
        "--yes must be accepted by the manifest path, got: {err}"
    );
    assert!(
        err.contains("release_pubkey_b64 missing"),
        "expected the normal missing-pubkey failure after parsing flags, got: {err}"
    );
}

#[test]
fn metainfo_upgrade_ignores_stale_release_key_pin_and_reaches_network() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let omt_dir = home.path().join(".omt");
    std::fs::create_dir(&omt_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&omt_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(
        omt_dir.join("client.conf"),
        format!(
            "device_id=dev\n\
             device_token=tok\n\
             server_url_cache=http://127.0.0.1:9\n\
             release_pubkey_b64={TEST_RELEASE_PUBKEY_B64}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        omt_dir.join("release-key.pin"),
        "0000000000000000000000000000000000000000000000000000000000000000\n",
    )
    .unwrap();

    let out = Command::new(bin)
        .args(["upgrade", "--yes"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("OMT_UPGRADE_MIRRORS", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");

    assert!(
        !out.status.success(),
        "upgrade must fail on unreachable metainfo"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("metainfo.json") || err.contains("network error"),
        "stale release-key.pin must be ignored, got: {err}"
    );
    assert!(
        !err.contains("pin mismatch") && !err.contains("release key pin mismatch"),
        "upgrade must not consult retired pin file, got: {err}"
    );
}

#[test]
fn upgrade_mirror_race_falls_back_cleanly_when_all_custom_mirrors_fail() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let home = TempDir::new().unwrap();
    let omt_dir = home.path().join(".omt");
    std::fs::create_dir(&omt_dir).unwrap();
    std::fs::write(
        omt_dir.join("client.conf"),
        format!(
            "device_id=dev\n\
             device_token=tok\n\
             server_url_cache=http://127.0.0.1:9\n\
             release_pubkey_b64={TEST_RELEASE_PUBKEY_B64}\n"
        ),
    )
    .unwrap();

    let out = Command::new(bin)
        .args(["upgrade", "--yes"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(
            "OMT_UPGRADE_MIRRORS",
            "m1=http://127.0.0.1:9,m2=http://127.0.0.1:9",
        )
        .env_remove("SC_SERVER_URL")
        .env_remove("SC_RELEASE_HOST")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run omtc upgrade");

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("racing built-in mirrors concurrently (m1, m2)"),
        "expected concurrent mirror race announcement, got: {err}"
    );
    assert!(
        err.contains("falling back to server channel (release_host unset): http://127.0.0.1:9"),
        "expected fallback to server channel, got: {err}"
    );
}


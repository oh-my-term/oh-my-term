//! CLI tests for the persistent first-install Bootstrap Commit.

use std::process::Command;
use tempfile::TempDir;

const TEST_RELEASE_PUBKEY_B64: &str = "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=";

fn run_init(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_omtc"))
        .arg("init")
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .expect("failed to execute omtc init")
}

fn generate_ssh_identity(home: &std::path::Path) {
    let ssh_dir = home.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    let output = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(ssh_dir.join("id_ed25519"))
        .output()
        .expect("ssh-keygen is required for bootstrap CLI tests");
    assert!(
        output.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn trust_code(stdout: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("Identity trust code: "))
        .expect("stdout missing Identity trust code line")
        .to_string()
}

fn bootstrap_commit(stdout: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("Device Fingerprint: "))
        .expect("stdout missing Bootstrap Commit line")
        .to_string()
}

fn assert_commit_shape(commit: &str) {
    assert_eq!(commit.len(), 16);
    assert!(commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

/// Raw Ed25519 public key of the home's generated SSH identity (via omtc-lib's
/// discovery, the same code path the transport uses).
fn ssh_pubkey_raw(home: &std::path::Path) -> [u8; 32] {
    let key = omtc_lib::ssh_keys::discover_identity_key(Some(&home.join(".ssh/id_ed25519")))
        .expect("read generated ssh identity");
    omtc_lib::ssh_keys::ed25519_pubkey_raw(&key).expect("identity is ed25519")
}

fn assert_trust_code_shape(code: &str) {
    assert_eq!(
        code.len(),
        30,
        "formatted code must be 26 chars + 4 separators"
    );
    let normalized = code.replace('-', "");
    assert_eq!(normalized.len(), 26);
    assert!(
        normalized
            .bytes()
            .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte))
    );
}

#[test]
fn init_prints_and_persists_bootstrap_commit() {
    let dir = TempDir::new().unwrap();
    generate_ssh_identity(dir.path());
    let out = run_init(dir.path(), &["--release-pubkey", TEST_RELEASE_PUBKEY_B64]);
    assert!(
        out.status.success(),
        "omtc init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let code = trust_code(&out.stdout);
    assert_trust_code_shape(&code);
    let commit = bootstrap_commit(&out.stdout);
    assert_commit_shape(&commit);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("\x1b["));
    assert!(dir.path().join(".ssh/id_ed25519").exists());
    // Adoption semantics: the existing SSH identity is copied into the
    // app-owned seed file — the same key, not a second one. The printed trust
    // code must describe that key (it is what AUTH_REPLY.pubkey_raw carries).
    assert!(
        dir.path().join(".omt/identity.ed25519").exists(),
        "init must adopt the SSH identity into the app-owned seed file"
    );
    let ssh_pubkey_raw = ssh_pubkey_raw(dir.path());
    let expected_code = omtc_lib::bootstrap_trust::format_bootstrap_trust_code(
        &omtc_lib::bootstrap_trust::compute_bootstrap_trust_code(&ssh_pubkey_raw),
    );
    assert_eq!(code, expected_code, "trust code must cover the adopted key");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".omt/bootstrap-commit"))
            .unwrap()
            .trim(),
        commit
    );
}

#[test]
fn repeated_init_preserves_existing_commit() {
    let dir = TempDir::new().unwrap();
    generate_ssh_identity(dir.path());
    let first = run_init(dir.path(), &["--bootstrap-only"]);
    let second = run_init(dir.path(), &["--bootstrap-only"]);
    assert!(first.status.success());
    assert!(second.status.success());
    assert_eq!(trust_code(&first.stdout), trust_code(&second.stdout));
    assert_eq!(
        bootstrap_commit(&first.stdout),
        bootstrap_commit(&second.stdout)
    );
}

#[test]
fn force_rotates_bootstrap_commit() {
    let dir = TempDir::new().unwrap();
    generate_ssh_identity(dir.path());
    let first = run_init(dir.path(), &["--bootstrap-only"]);
    let second = run_init(dir.path(), &["--bootstrap-only", "--force"]);
    assert!(first.status.success());
    assert!(second.status.success());
    assert_ne!(
        bootstrap_commit(&first.stdout),
        bootstrap_commit(&second.stdout)
    );
}

#[test]
fn different_identity_keys_print_different_codes() {
    let first_home = TempDir::new().unwrap();
    let second_home = TempDir::new().unwrap();
    generate_ssh_identity(first_home.path());
    generate_ssh_identity(second_home.path());
    let first = run_init(first_home.path(), &["--bootstrap-only"]);
    let second = run_init(second_home.path(), &["--bootstrap-only"]);
    assert!(first.status.success());
    assert!(second.status.success());
    assert_ne!(trust_code(&first.stdout), trust_code(&second.stdout));
    assert_ne!(
        bootstrap_commit(&first.stdout),
        bootstrap_commit(&second.stdout)
    );
}

#[test]
fn init_without_release_pubkey_fails_before_identity_creation() {
    let dir = TempDir::new().unwrap();
    let out = run_init(dir.path(), &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--release-pubkey"));
    assert!(!dir.path().join(".omt/identity.ed25519").exists());
    assert!(!dir.path().join(".omt/identity.p384").exists());
}

#[test]
fn init_persists_release_pubkey_to_client_conf() {
    let dir = TempDir::new().unwrap();
    generate_ssh_identity(dir.path());
    let out = run_init(dir.path(), &["--release-pubkey", TEST_RELEASE_PUBKEY_B64]);
    assert!(out.status.success());
    let conf = std::fs::read_to_string(dir.path().join(".omt/client.conf")).unwrap();
    assert!(conf.contains(&format!("release_pubkey_b64={TEST_RELEASE_PUBKEY_B64}")));
}

#[test]
fn bootstrap_only_skips_release_pubkey_requirement_and_config_write() {
    let dir = TempDir::new().unwrap();
    generate_ssh_identity(dir.path());
    let out = run_init(dir.path(), &["--bootstrap-only"]);
    assert!(out.status.success());
    assert_trust_code_shape(&trust_code(&out.stdout));
    assert_commit_shape(&bootstrap_commit(&out.stdout));
    let conf_path = dir.path().join(".omt/client.conf");
    assert!(!conf_path.exists());
}

#[test]
fn bootstrap_only_defaults_to_p384_for_a_new_identity() {
    let dir = TempDir::new().unwrap();
    let out = run_init(dir.path(), &["--bootstrap-only"]);
    assert!(
        out.status.success(),
        "omtc init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let commit = bootstrap_commit(&out.stdout);
    assert_commit_shape(&commit);
    assert!(dir.path().join(".omt/identity.p384").exists());
    assert!(!dir.path().join(".omt/identity.ed25519").exists());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Identity trust code:"));
    let repeated = run_init(dir.path(), &["--bootstrap-only"]);
    assert!(repeated.status.success());
    assert_eq!(bootstrap_commit(&repeated.stdout), commit);
    assert!(dir.path().join(".omt/bootstrap-commit.p384").exists());
}

#[test]
fn bootstrap_only_can_create_an_ed25519_identity_for_older_peers() {
    let dir = TempDir::new().unwrap();
    let out = run_init(
        dir.path(),
        &["--bootstrap-only", "--identity-algorithm", "ed25519"],
    );
    assert!(
        out.status.success(),
        "omtc init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_trust_code_shape(&trust_code(&out.stdout));
    assert_commit_shape(&bootstrap_commit(&out.stdout));
    assert!(dir.path().join(".omt/identity.ed25519").exists());
    assert!(dir.path().join(".omt/bootstrap-commit").exists());
}

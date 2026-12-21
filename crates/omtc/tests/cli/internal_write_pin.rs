//! The legacy `omtc internal write-pin` helper is retired: release trust is
//! stored only in `client.conf::release_pubkey_b64`.

use std::path::PathBuf;
use std::process::Command;

fn omtc_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_omtc"))
}

fn prep_home() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    tmp
}

#[test]
fn internal_write_pin_is_not_registered() {
    let tmp = prep_home();
    let home = tmp.path();

    let fake_pubkey_hex = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    let out = Command::new(omtc_bin())
        .env("HOME", home)
        .args(["internal", "write-pin", fake_pubkey_hex])
        .output()
        .expect("spawn omtc");
    assert!(
        !out.status.success(),
        "omtc internal write-pin must be retired; stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unknown internal subcommand"),
        "stderr should report unknown internal subcommand, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !home.join(".omt").join("release-key.pin").exists(),
        "retired helper must not create release-key.pin"
    );
}

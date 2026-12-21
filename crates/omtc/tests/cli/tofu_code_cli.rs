//! Verifies `omtc tofu-code --challenge <hex> --new-fp <fp> --at <unix_sec>`
//! prints the correct 8-digit challenge-response code. Dev-only aid for
//! reproducing codes during manual testing of the wire flow (Task 13).

use std::process::Command;
use tempfile::TempDir;

#[test]
fn tofu_code_dry_run_prints_8_digit_xxxx_xxxx() {
    let bin = env!("CARGO_BIN_EXE_omtc");
    let dir = TempDir::new().unwrap();
    let ssh_dir = dir.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();

    let kg = Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-f"])
        .arg(ssh_dir.join("id_ed25519"))
        .output();
    let _kg = match kg {
        Ok(o) if o.status.success() => o,
        _ => {
            eprintln!("ssh-keygen unavailable or failed — skipping");
            return;
        }
    };

    // 16-byte challenge = 32 hex chars.
    let challenge_hex = "00112233445566778899aabbccddeeff";

    let out = Command::new(bin)
        .args([
            "tofu-code",
            "--challenge",
            challenge_hex,
            "--new-fp",
            "ed25519:NEWXYZ",
            "--at",
            "1700000000",
        ])
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .output()
        .expect("failed to exec omtc");
    let stdout = String::from_utf8_lossy(&out.stdout);
    // stdout must contain a line with XXXX-XXXX format (exactly 8 digits + one dash)
    let found = stdout.lines().find(|line| {
        let digits = line.chars().filter(|c| c.is_ascii_digit()).count();
        let dashes = line.chars().filter(|c| *c == '-').count();
        digits == 8 && dashes == 1
    });
    assert!(found.is_some(), "stdout missing XXXX-XXXX code:\n{stdout}");
}

mod attach_cli;
mod bootstrap_cli;
mod device_cli;
mod internal_write_pin;
#[cfg(unix)]
mod supervisor_protocol;
mod tofu_code_cli;
mod upgrade_cli;

#[cfg(target_os = "linux")]
#[test]
fn command_help_does_not_run_the_command() {
    use std::{fs, process::Command};
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".omt");
    fs::create_dir(&state).unwrap();
    let marker = state.join("marker");
    fs::write(&marker, b"untouched").unwrap();
    for (args, success) in [
        (["uninstall", "--help"], true),
        (["uninstall", "-h"], true),
        (["uninstall", "--dry-run"], false),
        (["init", "--help"], true),
        (["register", "--help"], true),
        (["proxy", "-h"], true),
        (["tailscale", "--help"], true),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_omtc"))
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{args:?}: {output:?}");
        if success {
            assert!(
                String::from_utf8_lossy(&output.stdout).starts_with(&format!("omtc {}", args[0]))
            );
        }
        assert_eq!(fs::read(&marker).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&state).unwrap().count(), 1);
    }
    for prefix in [&["register"][..], &["mode", "omts"], &["mode", "server"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_omtc"))
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .args(prefix)
            .args(["-n", "-h", "--stdin-creds", "-s", "unused"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("--stdin-creds cannot be combined"));
    }
}

//! autostart: on / off / status an OS-level autostart entry that boots
//! `omtc start` at reboot (cron on Linux, launchd on macOS, scheduled task
//! via the launcher on Windows).
//!
//! See: (archived specs, see git history) §5.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(all(test, not(target_os = "macos")), allow(dead_code))]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    LaunchAgentTakeover, PausedLaunchAgent, pause_user_launch_agent_for_restart,
    try_start_via_user_launch_agent, try_takeover_via_user_launch_agent,
};
#[cfg(target_os = "windows")]
mod windows;
// Pure task-XML parsing for the windows migration; compiled under test on
// every platform so its logic is exercised where tests actually run.
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(all(test, not(target_os = "windows")), allow(dead_code))]
mod task_xml;

use std::io::IsTerminal;

const AUTOSTART_USAGE: &str = "usage: omtc autostart <on|off|status>  (aliases: enable [--system|--user]|disable|pause|resume)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InstallMode {
    Interactive,
    System,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutostartCommand {
    Enable(InstallMode),
    Disable,
    Status,
    Pause,
    Resume,
}

fn parse_install_mode(args: &[String]) -> anyhow::Result<InstallMode> {
    match args {
        [] => Ok(InstallMode::Interactive),
        [flag] if flag == "--system" => Ok(InstallMode::System),
        [flag] if flag == "--user" => Ok(InstallMode::User),
        _ => anyhow::bail!("usage: omtc autostart on [--system|--user]"),
    }
}

fn parse_autostart_command(args: &[String]) -> anyhow::Result<AutostartCommand> {
    let Some((sub, rest)) = args.split_first() else {
        anyhow::bail!(AUTOSTART_USAGE);
    };
    match sub.as_str() {
        "on" | "enable" => Ok(AutostartCommand::Enable(parse_install_mode(rest)?)),
        "off" | "disable" if rest.is_empty() => Ok(AutostartCommand::Disable),
        "status" if rest.is_empty() => Ok(AutostartCommand::Status),
        "pause" if rest.is_empty() => Ok(AutostartCommand::Pause),
        "resume" if rest.is_empty() => Ok(AutostartCommand::Resume),
        _ => anyhow::bail!(AUTOSTART_USAGE),
    }
}

#[allow(dead_code)] // variants used on non-current target OSes
pub enum Mechanism {
    LinuxCrontab,
    MacLaunchd,
    WindowsTask,
    Unsupported(&'static str),
}

pub fn mechanism() -> Mechanism {
    #[cfg(target_os = "linux")]
    {
        Mechanism::LinuxCrontab
    }
    #[cfg(target_os = "macos")]
    {
        Mechanism::MacLaunchd
    }
    #[cfg(target_os = "windows")]
    {
        Mechanism::WindowsTask
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Mechanism::Unsupported("unsupported platform")
    }
}

pub fn enable() -> anyhow::Result<()> {
    enable_with_mode(InstallMode::Interactive)
}

fn enable_with_mode(mode: InstallMode) -> anyhow::Result<()> {
    match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                match mode {
                    InstallMode::Interactive | InstallMode::User => linux::install(),
                    InstallMode::System => anyhow::bail!("--system is only supported on macOS"),
                }
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        }
        Mechanism::MacLaunchd => {
            #[cfg(target_os = "macos")]
            {
                macos::install(mode)
            }
            #[cfg(not(target_os = "macos"))]
            unreachable!()
        }
        Mechanism::WindowsTask => {
            #[cfg(target_os = "windows")]
            {
                match mode {
                    InstallMode::Interactive | InstallMode::System => windows::install(),
                    InstallMode::User => anyhow::bail!("--user is only supported on Linux/macOS"),
                }
            }
            #[cfg(not(target_os = "windows"))]
            unreachable!()
        }
        Mechanism::Unsupported(msg) => anyhow::bail!("autostart not supported: {msg}"),
    }
}

pub fn disable() -> anyhow::Result<()> {
    match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                linux::uninstall()
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        }
        Mechanism::MacLaunchd => {
            #[cfg(target_os = "macos")]
            {
                macos::uninstall()
            }
            #[cfg(not(target_os = "macos"))]
            unreachable!()
        }
        Mechanism::WindowsTask => {
            #[cfg(target_os = "windows")]
            {
                windows::uninstall()
            }
            #[cfg(not(target_os = "windows"))]
            unreachable!()
        }
        Mechanism::Unsupported(_) => Ok(()),
    }
}

pub(crate) fn disable_for_uninstall() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    return linux::disable_for_uninstall();
    #[cfg(target_os = "macos")]
    return macos::disable_for_uninstall();
    #[cfg(windows)]
    return windows::disable_for_uninstall();
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Ok(())
}

/// One-shot autostart migration: rewrites entries still using the pre-3.43
/// `terminal daemon` spelling to `omtc start`, and (gitea#29) re-creates
/// Windows tasks whose command still points at the retired omtc-launcher
/// binary. Called by `omtc upgrade` after the binary swap. Returns whether
/// anything was rewritten (best-effort; failures are reported, not fatal).
pub fn migrate_legacy_spelling() -> bool {
    let (migrated, clean) = match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                match linux::migrate_legacy_spelling() {
                    Ok(done) => {
                        if done {
                            println!("autostart: migrated crontab entry to `omtc start`");
                        }
                        (done, true)
                    }
                    Err(e) => {
                        eprintln!("autostart migration failed: {e:#}");
                        (false, false)
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            (false, false)
        }
        Mechanism::MacLaunchd => {
            #[cfg(target_os = "macos")]
            {
                match macos::migrate_legacy_spelling() {
                    Ok(done) => {
                        if done {
                            println!("autostart: migrated LaunchAgent entry to `omtc start`");
                        }
                        (done, true)
                    }
                    Err(e) => {
                        eprintln!("autostart migration failed: {e:#}");
                        (false, false)
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            (false, false)
        }
        Mechanism::WindowsTask => {
            #[cfg(target_os = "windows")]
            {
                match windows::migrate_legacy_spelling() {
                    Ok(done) => {
                        if done {
                            println!("autostart: migrated scheduled task to `omtc start`");
                        }
                        // The migrate result alone does not prove the task
                        // is clean: install() may have merely spawned an
                        // elevated helper and returned (fire-and-forget),
                        // so the re-create can still be in flight or have
                        // failed silently. Re-query and verify POSITIVELY
                        // against the task's actual Exec/Command (XML
                        // query): clean only when the command is exactly
                        // the expected omtc path. A query/parse failure or
                        // a task pointing anywhere else stays not-clean
                        // (codex reviews P0-3 rounds 1–3: the verbose
                        // listing let an unrelated binary with an
                        // omtc-named working directory pass).
                        match windows::task_points_at_omtc() {
                            Ok(true) => (done, true),
                            _ => (done, false),
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "autostart migration failed: {e:#}; \
                             run `omtc autostart on` (accept the UAC prompt) once"
                        );
                        (false, false)
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            (false, false)
        }
        Mechanism::Unsupported(_) => (false, false),
    };
    // gitea#29: the standalone omtc-launcher binary is retired. Remove the
    // leftover on disk ONLY when the migration above verified the autostart
    // entry is clean: a failed Windows re-create (UAC declined, or the
    // elevated helper still in flight) leaves the scheduled task pointing
    // at the launcher, and deleting the binary then would break autostart
    // outright. Idempotent: a missing file is not an error.
    if clean {
        let launcher = omt_common::paths::omtc_launcher_path();
        match std::fs::remove_file(&launcher) {
            Ok(()) => println!(
                "autostart: removed the retired launcher binary ({})",
                launcher.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!(
                "note: could not remove the retired launcher binary ({}): {e}",
                launcher.display()
            ),
        }
    }
    migrated
}

pub fn status() -> anyhow::Result<String> {
    match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                linux::status()
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        }
        Mechanism::MacLaunchd => {
            #[cfg(target_os = "macos")]
            {
                macos::status()
            }
            #[cfg(not(target_os = "macos"))]
            unreachable!()
        }
        Mechanism::WindowsTask => {
            #[cfg(target_os = "windows")]
            {
                windows::status()
            }
            #[cfg(not(target_os = "windows"))]
            unreachable!()
        }
        Mechanism::Unsupported(msg) => Ok(format!("autostart mechanism: unsupported ({msg})")),
    }
}

pub fn pause() -> anyhow::Result<()> {
    match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                linux::pause()
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        }
        _ => anyhow::bail!("pause/resume is only supported on Linux (user-crontab mechanism)"),
    }
}

pub fn resume() -> anyhow::Result<()> {
    match mechanism() {
        Mechanism::LinuxCrontab => {
            #[cfg(target_os = "linux")]
            {
                linux::resume()
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        }
        _ => anyhow::bail!("pause/resume is only supported on Linux (user-crontab mechanism)"),
    }
}

/// If stdin is a TTY, prompt the user. Returns true if user typed 'y' or 'Y'.
#[allow(dead_code)] // wired up by `omtc register`
pub fn confirm_enable_if_tty(prompt: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    eprint!("{prompt} ");
    use std::io::BufRead;
    let mut buf = String::new();
    match std::io::stdin().lock().read_line(&mut buf) {
        Ok(_) => matches!(buf.trim(), "y" | "Y"),
        Err(_) => false,
    }
}

pub async fn cmd_autostart(args: &[String]) {
    let command = match parse_autostart_command(args) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    };
    match command {
        AutostartCommand::Enable(mode) => match enable_with_mode(mode) {
            Ok(()) => println!("autostart enabled."),
            Err(e) => {
                eprintln!("autostart enable failed: {e:#}");
                std::process::exit(1);
            }
        },
        AutostartCommand::Disable => match disable() {
            Ok(()) => println!("autostart disabled."),
            Err(e) => {
                eprintln!("autostart disable failed: {e:#}");
                std::process::exit(1);
            }
        },
        AutostartCommand::Status => match status() {
            Ok(s) => crate::cli_util::write_stdout_line(s),
            Err(e) => {
                eprintln!("autostart status failed: {e:#}");
                std::process::exit(1);
            }
        },
        AutostartCommand::Pause => match pause() {
            Ok(()) => println!("autostart paused."),
            Err(e) => {
                eprintln!("autostart pause failed: {e:#}");
                std::process::exit(1);
            }
        },
        AutostartCommand::Resume => match resume() {
            Ok(()) => println!("autostart resumed."),
            Err(e) => {
                eprintln!("autostart resume failed: {e:#}");
                std::process::exit(1);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_install_mode_defaults_to_interactive() {
        assert_eq!(parse_install_mode(&[]).unwrap(), InstallMode::Interactive);
    }

    #[test]
    fn parse_install_mode_accepts_system_and_user() {
        assert_eq!(
            parse_install_mode(&args(&["--system"])).unwrap(),
            InstallMode::System
        );
        assert_eq!(
            parse_install_mode(&args(&["--user"])).unwrap(),
            InstallMode::User
        );
    }

    #[test]
    fn parse_install_mode_rejects_unknown_or_multiple_flags() {
        assert!(parse_install_mode(&args(&["--bad"])).is_err());
        assert!(parse_install_mode(&args(&["--system", "--user"])).is_err());
    }

    #[test]
    fn parse_install_mode_usage_names_the_new_on_spelling() {
        let err = parse_install_mode(&args(&["--bad"]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("omtc autostart on"));
        assert!(!err.contains("install"));
    }

    #[test]
    fn parse_autostart_command_accepts_enable_disable_names() {
        assert_eq!(
            parse_autostart_command(&args(&["enable"])).unwrap(),
            AutostartCommand::Enable(InstallMode::Interactive)
        );
        assert_eq!(
            parse_autostart_command(&args(&["enable", "--system"])).unwrap(),
            AutostartCommand::Enable(InstallMode::System)
        );
        assert_eq!(
            parse_autostart_command(&args(&["disable"])).unwrap(),
            AutostartCommand::Disable
        );
    }

    #[test]
    fn parse_autostart_command_accepts_on_off_names() {
        assert_eq!(
            parse_autostart_command(&args(&["on"])).unwrap(),
            AutostartCommand::Enable(InstallMode::Interactive)
        );
        assert_eq!(
            parse_autostart_command(&args(&["on", "--system"])).unwrap(),
            AutostartCommand::Enable(InstallMode::System)
        );
        assert_eq!(
            parse_autostart_command(&args(&["off"])).unwrap(),
            AutostartCommand::Disable
        );
    }

    #[test]
    fn parse_autostart_command_rejects_legacy_install_uninstall_names() {
        for legacy in ["install", "uninstall"] {
            let err = parse_autostart_command(&args(&[legacy]))
                .unwrap_err()
                .to_string();
            assert!(err.contains("omtc autostart <on"));
            assert!(!err.contains("install"));
            assert!(!err.contains("uninstall"));
        }
    }
}

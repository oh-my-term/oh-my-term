use anyhow::{Context, Result, anyhow};
use omt_common::paths;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::InstallMode;

const USER_LABEL: &str = "com.ohmyterm.omtc";
const SYSTEM_LABEL_PREFIX: &str = "com.ohmyterm.omtc";

pub(super) fn install(mode: InstallMode) -> Result<()> {
    match mode {
        InstallMode::Interactive => match prompt_install_mode()? {
            InstallMode::System => install_system(),
            InstallMode::User => install_user(),
            InstallMode::Interactive => unreachable!(),
        },
        InstallMode::System => install_system(),
        InstallMode::User => install_user(),
    }
}

fn install_user() -> Result<()> {
    clear_quarantine(&paths::omtc_path());
    let home = home_dir()?;
    let user = user_name()?;
    let plist_path = user_plist_path()?;
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent).context("create LaunchAgents dir")?;
    }
    let rendered = render_user_plist(
        &paths::omtc_path(),
        &paths::autostart_log_path(),
        &home,
        &user,
    );
    std::fs::write(&plist_path, rendered).context("write plist")?;
    run_ok(Command::new("launchctl").args(["load", "-w", plist_path.to_string_lossy().as_ref()]))
        .context("launchctl load")?;
    Ok(())
}

fn install_system() -> Result<()> {
    clear_quarantine(&paths::omtc_path());
    let home = home_dir()?;
    let user = user_name()?;
    let label = system_label(&user);
    let plist_path = system_plist_path(&user);
    let rendered = render_system_plist(
        &paths::omtc_path(),
        &paths::autostart_log_path(),
        &home,
        &user,
        &label,
    );

    let tmp = std::env::temp_dir().join(format!("{label}.plist"));
    std::fs::write(&tmp, rendered).context("write temporary LaunchDaemon plist")?;
    let service = format!("system/{label}");
    let result = (|| {
        run_ok(Command::new("sudo").args([
            "install",
            "-m",
            "0644",
            "-o",
            "root",
            "-g",
            "wheel",
            tmp.to_string_lossy().as_ref(),
            plist_path.to_string_lossy().as_ref(),
        ]))
        .context("install LaunchDaemon plist with sudo")?;

        run_sudo_launchctl_quiet_best_effort(&["bootout", service.as_str()]);
        let plist_arg = plist_path.to_string_lossy().into_owned();
        run_sudo_launchctl_quiet_best_effort(&["bootout", "system", plist_arg.as_str()]);
        run_sudo_launchctl_quiet_best_effort(&["enable", service.as_str()]);
        if let Err(err) = run_ok(Command::new("sudo").args([
            "launchctl",
            "bootstrap",
            "system",
            plist_path.to_string_lossy().as_ref(),
        ]))
        .context("sudo launchctl bootstrap system")
        {
            cleanup_installed_system_plist(&plist_path).with_context(|| {
                format!("cleanup LaunchDaemon plist after bootstrap failure ({err:#})")
            })?;
            return Err(err);
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(tmp);
    result
}

/// One-shot migration for the 3.43.0 CLI rename and macOS LaunchAgent
/// `AbandonProcessGroup`: rewrites the old `terminal daemon` ProgramArguments
/// inside existing plists to `start`, and ensures `<key>AbandonProcessGroup</key><true/>`
/// is set on the user LaunchAgent so `launchctl kickstart -k` / `bootout`
/// never terminates `omtc-holder` and live sessions.
/// The user LaunchAgent is rewritten directly (and reloaded immediately when
/// idle / `active count = 0`); the system LaunchDaemon needs sudo, so when
/// found stale we print the one-line fix instead.
pub fn migrate_legacy_spelling() -> Result<bool> {
    let mut migrated = false;
    if let Ok(path) = user_plist_path()
        && let Ok(content) = std::fs::read_to_string(&path)
    {
        let mut updated = content.clone();
        if updated.contains("<string>terminal</string>") {
            updated = updated
                .replace("<string>terminal</string>\n", "")
                .replace("<string>daemon</string>", "<string>start</string>");
        }
        if let Some(with_abandon) = ensure_abandon_process_group(&updated) {
            updated = with_abandon;
        }
        if updated != content {
            std::fs::write(&path, &updated).context("rewrite user LaunchAgent")?;
            migrated = true;
        }
        // If the loaded job does not yet have `AbandonProcessGroup` in launchd
        // AND is currently idle (`active count = 0`), safely reload the plist
        // now so future upgrades stay inside LaunchAgent without risking any
        // running process or pty-holder.
        #[cfg(target_os = "macos")]
        if let Some(agent) = inspect_user_launch_agent(&paths::omtc_path())
            && !agent.info.abandon_process_group
            && agent.info.active_count == 0
        {
            let _ = reload_user_launch_agent(&agent.domain, &agent.service, &agent.plist_path);
        }
    }
    if let Ok(user) = user_name() {
        let path = system_plist_path(&user);
        if let Ok(content) = std::fs::read_to_string(&path)
            && content.contains("<string>terminal</string>")
        {
            eprintln!(
                "system LaunchDaemon still uses the pre-3.43 command spelling; \
                 run: omtc autostart on --system   (no leading sudo — it elevates internally)"
            );
        }
    }
    Ok(migrated)
}

pub fn uninstall() -> Result<()> {
    let plist_path = user_plist_path()?;
    if let Ok(uid) = user_uid() {
        let service = format!("gui/{uid}/{USER_LABEL}");
        let domain = format!("gui/{uid}");
        run_best_effort_quiet(Command::new("launchctl").args(["disable", service.as_str()]));
        run_best_effort_quiet(Command::new("launchctl").args(["bootout", service.as_str()]));
        run_best_effort_quiet(Command::new("launchctl").args([
            "bootout",
            domain.as_str(),
            plist_path.to_string_lossy().as_ref(),
        ]));
    }
    run_best_effort_quiet(Command::new("launchctl").args([
        "unload",
        "-w",
        plist_path.to_string_lossy().as_ref(),
    ]));
    let _ = std::fs::remove_file(plist_path);
    if let Ok(user) = user_name() {
        let label = system_label(&user);
        let plist_path = system_plist_path(&user);
        if plist_path.exists() {
            let service = format!("system/{label}");
            run_sudo_launchctl_quiet_best_effort(&["disable", service.as_str()]);
            run_sudo_launchctl_quiet_best_effort(&["bootout", service.as_str()]);
            let plist_arg = plist_path.to_string_lossy().into_owned();
            run_sudo_launchctl_quiet_best_effort(&["bootout", "system", plist_arg.as_str()]);
            let _ = Command::new("sudo")
                .args(["rm", "-f", plist_path.to_string_lossy().as_ref()])
                .status();
        }
    }
    Ok(())
}

pub fn disable_for_uninstall() -> Result<()> {
    let user = Command::new("id").arg("-un").output().context("id -un")?;
    anyhow::ensure!(user.status.success(), "无法确认当前系统用户");
    let user = std::str::from_utf8(&user.stdout)?.trim();
    anyhow::ensure!(!user.is_empty(), "无法确认当前系统用户");
    let home = home_dir()?;
    let plans = [
        (
            user_plist_path()?,
            format!("gui/{}", user_uid()?),
            USER_LABEL.to_string(),
        ),
        (
            system_plist_path(user),
            "system".to_string(),
            system_label(user),
        ),
    ];
    let mut verified = Vec::new();
    for (path, domain, label) in plans {
        let service = format!("{domain}/{label}");
        let print = Command::new("launchctl")
            .env("LC_ALL", "C")
            .args(["print", &service])
            .output()
            .with_context(|| format!("launchctl print {service}"))?;
        let loaded = print.status.success();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !loaded => {
                let diagnostic = String::from_utf8_lossy(&print.stderr);
                if diagnostic.contains("Could not find service")
                    || diagnostic.contains("Could not find domain")
                {
                    continue;
                }
                return Err(anyhow!(
                    "无法读取 launchd 中的 {service}：{}",
                    diagnostic.trim()
                ));
            }
            _ => return Err(anyhow!("无法确认 {service} 的启动文件 {}", path.display())),
        };
        anyhow::ensure!(
            !metadata.file_type().is_symlink(),
            "无法核对链接 {}",
            path.display()
        );
        let plist =
            plist::Value::from_file(&path).with_context(|| format!("读取 {}", path.display()))?;
        let job = plist
            .as_dictionary()
            .context("launchd 启动文件未包含任务配置")?;
        let args = job
            .get("ProgramArguments")
            .and_then(plist::Value::as_array)
            .and_then(|args| {
                args.iter()
                    .map(plist::Value::as_string)
                    .collect::<Option<Vec<_>>>()
            })
            .context("launchd 启动文件未包含可验证的程序")?;
        let env = job
            .get("EnvironmentVariables")
            .and_then(plist::Value::as_dictionary);
        let known_args = matches!(args.as_slice(), [_, "start"] | [_, "terminal", "daemon"]);
        let program = args
            .first()
            .map(Path::new)
            .context("launchd 启动程序为空")?;
        let expected_program = [
            omt_common::paths::omtc_path(),
            omt_common::paths::omtc_launcher_path(),
        ];
        anyhow::ensure!(
            known_args
                && expected_program.iter().any(|path| path == program)
                && job.get("Label").and_then(plist::Value::as_string) == Some(label.as_str())
                && job
                    .get("Program")
                    .is_none_or(|value| value.as_string().map(Path::new) == Some(program))
                && (domain != "system"
                    || job.get("UserName").and_then(plist::Value::as_string) == Some(user))
                && env
                    .and_then(|env| env.get("HOME"))
                    .is_none_or(|value| value.as_string().map(Path::new) == Some(home.as_path()))
                && env
                    .and_then(|env| env.get("OMT_DIR"))
                    .is_none_or(|value| value.as_string().map(Path::new)
                        == Some(omt_common::paths::omt_dir().as_path())),
            "launchd 启动文件 {} 的程序或用户目录与当前安装不一致，请核对后重试",
            path.display()
        );
        if loaded {
            let active = std::str::from_utf8(&print.stdout)?;
            let active_program = active
                .lines()
                .find_map(|line| line.trim().strip_prefix("program = "));
            let active_path = active
                .lines()
                .find_map(|line| line.trim().strip_prefix("path = "));
            anyhow::ensure!(
                active_program.map(Path::new) == Some(program)
                    && active_path.map(Path::new) == Some(path.as_path()),
                "launchd 已载入的 {service} 与 {} 不一致，请运行 `launchctl print {service}` 核对",
                path.display()
            );
        } else {
            let diagnostic = String::from_utf8_lossy(&print.stderr);
            anyhow::ensure!(
                diagnostic.contains("Could not find service")
                    || diagnostic.contains("Could not find domain"),
                "无法读取 launchd 中的 {service}：{}",
                diagnostic.trim()
            );
        }
        verified.push((path, domain, service, loaded));
    }
    for (path, domain, service, loaded) in verified {
        if domain == "system" {
            if loaded {
                run_ok(Command::new("sudo").args(["launchctl", "bootout", &service]))?;
            }
            run_ok(Command::new("sudo").args(["rm", "-f"]).arg(&path))?;
        } else {
            if loaded {
                run_ok(Command::new("launchctl").args(["bootout", &service]))?;
            }
            std::fs::remove_file(&path).with_context(|| format!("移除 {}", path.display()))?;
        }
    }
    Ok(())
}

pub fn status() -> Result<String> {
    let out = Command::new("launchctl")
        .args(["list"])
        .output()
        .context("launchctl list")?;
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(USER_LABEL))
        .map(|s| s.to_string())
        .collect();
    let system = user_name()
        .map(|user| {
            let path = system_plist_path(&user);
            if path.exists() {
                format!("system LaunchDaemon: installed ({})", path.display())
            } else {
                "system LaunchDaemon: not installed".to_string()
            }
        })
        .unwrap_or_else(|_| "system LaunchDaemon: unknown (USER not set)".to_string());
    if lines.is_empty() {
        Ok(format!(
            "mechanism: LaunchAgent/LaunchDaemon\nuser LaunchAgent: not installed\n{system}"
        ))
    } else {
        Ok(format!(
            "mechanism: LaunchAgent/LaunchDaemon\nuser LaunchAgent: installed\n{}\n{system}",
            lines.join("\n")
        ))
    }
}

fn user_plist_path() -> Result<PathBuf> {
    Ok(home_dir()?.join(format!("Library/LaunchAgents/{USER_LABEL}.plist")))
}

fn system_plist_path(user: &str) -> PathBuf {
    PathBuf::from(format!(
        "/Library/LaunchDaemons/{}.plist",
        system_label(user)
    ))
}

fn system_label(user: &str) -> String {
    let safe_user: String = user
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("{SYSTEM_LABEL_PREFIX}.{safe_user}")
}

fn home_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME not set"))?;
    Ok(PathBuf::from(home))
}

fn user_name() -> Result<String> {
    // Under `sudo omtc ...` USER/LOGNAME are reset to root, which installs
    // the LaunchDaemon under the ROOT label (com.ohmyterm.omtc.root) instead
    // of the invoking user's (observed live on mbp during the 3.43.1 fleet
    // upgrade). SUDO_USER names the real user — prefer it under sudo.
    if let Ok(sudo_user) = std::env::var("SUDO_USER")
        && !sudo_user.is_empty()
    {
        return Ok(sudo_user);
    }
    if let Ok(user) = std::env::var("USER")
        && !user.is_empty()
    {
        return Ok(user);
    }
    if let Ok(user) = std::env::var("LOGNAME")
        && !user.is_empty()
    {
        return Ok(user);
    }
    let out = Command::new("id").arg("-un").output().context("id -un")?;
    if !out.status.success() {
        anyhow::bail!("id -un failed with {}", out.status);
    }
    let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if user.is_empty() {
        anyhow::bail!("id -un returned empty user");
    }
    Ok(user)
}

fn user_uid() -> Result<String> {
    let out = Command::new("id").arg("-u").output().context("id -u")?;
    if !out.status.success() {
        anyhow::bail!("id -u failed with {}", out.status);
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uid.is_empty() {
        anyhow::bail!("id -u returned empty uid");
    }
    Ok(uid)
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn prompt_install_mode() -> Result<InstallMode> {
    if !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "macOS autostart enable needs an explicit mode in non-interactive use: pass --system or --user"
        );
    }
    eprintln!();
    eprintln!("============================================================");
    eprintln!(" macOS autostart mode");
    eprintln!("============================================================");
    eprintln!("  1) --system  RECOMMENDED: starts at OS boot before login.");
    eprintln!("                Requires sudo and macOS administrator authorization.");
    eprintln!("  2) --user    Starts only after this user logs in. No sudo.");
    eprintln!("============================================================");
    eprint!("Choose autostart mode [1=--system, 2=--user, q=cancel]: ");
    use std::io::BufRead;
    let mut buf = String::new();
    std::io::stdin().lock().read_line(&mut buf)?;
    match buf.trim() {
        "1" | "system" | "--system" => Ok(InstallMode::System),
        "2" | "user" | "--user" => Ok(InstallMode::User),
        _ => anyhow::bail!("autostart enable cancelled"),
    }
}

fn render_user_plist(
    omtc: &std::path::Path,
    log: &std::path::Path,
    home: &std::path::Path,
    user: &str,
) -> String {
    let omtc = xml_escape(&omtc.display().to_string());
    let log = xml_escape(&log.display().to_string());
    let home = xml_escape(&home.display().to_string());
    let user = xml_escape(user);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n  \
<key>Label</key><string>{USER_LABEL}</string>\n  \
<key>ProgramArguments</key>\n  <array>\n    <string>{omtc}</string>\n    <string>start</string>\n  </array>\n  \
<key>RunAtLoad</key><true/>\n  \
<key>KeepAlive</key>\n<true/>\n  \
<key>AbandonProcessGroup</key><true/>\n  \
<key>ThrottleInterval</key><integer>30</integer>\n  \
<key>WorkingDirectory</key><string>{home}</string>\n  \
<key>EnvironmentVariables</key>\n  <dict>\n    <key>HOME</key><string>{home}</string>\n    <key>USER</key><string>{user}</string>\n    <key>LOGNAME</key><string>{user}</string>\n    <key>PATH</key><string>/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>\n  </dict>\n  \
<key>StandardOutPath</key><string>{log}</string>\n  \
<key>StandardErrorPath</key><string>{log}</string>\n\
</dict>\n</plist>\n",
        omtc = omtc,
        log = log,
        home = home,
        user = user,
    )
}

fn render_system_plist(
    omtc: &std::path::Path,
    log: &std::path::Path,
    home: &std::path::Path,
    user: &str,
    label: &str,
) -> String {
    let label = xml_escape(label);
    let user = xml_escape(user);
    let omtc = xml_escape(&omtc.display().to_string());
    let log = xml_escape(&log.display().to_string());
    let home = xml_escape(&home.display().to_string());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n  \
<key>Label</key><string>{label}</string>\n  \
<key>UserName</key><string>{user}</string>\n  \
<key>ProgramArguments</key>\n  <array>\n    <string>{omtc}</string>\n    <string>start</string>\n  </array>\n  \
<key>RunAtLoad</key><true/>\n  \
<key>KeepAlive</key>\n<true/>\n  \
<key>AbandonProcessGroup</key><true/>\n  \
<key>ThrottleInterval</key><integer>30</integer>\n  \
<key>WorkingDirectory</key><string>{home}</string>\n  \
<key>EnvironmentVariables</key>\n  <dict>\n    <key>HOME</key><string>{home}</string>\n    <key>USER</key><string>{user}</string>\n    <key>LOGNAME</key><string>{user}</string>\n    <key>PATH</key><string>/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>\n  </dict>\n  \
<key>StandardOutPath</key><string>{log}</string>\n  \
<key>StandardErrorPath</key><string>{log}</string>\n\
</dict>\n</plist>\n",
        label = label,
        user = user,
        omtc = omtc,
        log = log,
        home = home,
    )
}

fn ensure_abandon_process_group(content: &str) -> Option<String> {
    if content.contains("<key>AbandonProcessGroup</key>") {
        return None;
    }
    let (head, tail) = content.rsplit_once("</dict>")?;
    let sep = if head.ends_with('\n') { "" } else { "\n" };
    Some(format!(
        "{head}{sep}  <key>AbandonProcessGroup</key><true/>\n</dict>{tail}"
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct LaunchctlJobInfo {
    program: Option<String>,
    path: Option<String>,
    active_count: u32,
    pid: Option<u32>,
    abandon_process_group: bool,
}

/// Parse top-level fields from `launchctl print gui/<uid>/com.ohmyterm.omtc`.
/// Only single-tab indented lines belong to the job itself; nested coalition
/// blocks use two tabs and have their own `active count = ...` lines.
fn parse_launchctl_print(stdout: &str) -> LaunchctlJobInfo {
    let mut info = LaunchctlJobInfo::default();
    let mut saw_active_count = false;
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix('\t') else {
            continue;
        };
        if rest.starts_with('\t') {
            continue;
        }
        let trimmed = rest.trim();
        if let Some(val) = trimmed.strip_prefix("program = ") {
            info.program = Some(val.to_string());
        } else if let Some(val) = trimmed.strip_prefix("path = ") {
            info.path = Some(val.to_string());
        } else if !saw_active_count && let Some(val) = trimmed.strip_prefix("active count = ") {
            if let Ok(n) = val.parse::<u32>() {
                info.active_count = n;
                saw_active_count = true;
            }
        } else if let Some(val) = trimmed.strip_prefix("pid = ") {
            if let Ok(n) = val.parse::<u32>() {
                info.pid = Some(n);
            }
        } else if let Some(val) = trimmed.strip_prefix("properties = ") {
            info.abandon_process_group = val
                .split('|')
                .any(|part| part.trim() == "abandon process group");
        }
    }
    info
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Verify that a user LaunchAgent plist targets this exact `omtc` installation
/// and is not being invoked under a custom/isolated `OMT_DIR` override.
fn plist_matches_user_omtc(
    plist_bytes: &[u8],
    expected_exe: &Path,
    expected_home: &Path,
    expected_omt_dir: &Path,
    env_omt_dir: Option<&Path>,
) -> bool {
    let Ok(plist) = plist::from_bytes::<plist::Value>(plist_bytes) else {
        return false;
    };
    let Some(job) = plist.as_dictionary() else {
        return false;
    };
    if job.get("Label").and_then(plist::Value::as_string) != Some(USER_LABEL) {
        return false;
    }
    let Some(args) = job
        .get("ProgramArguments")
        .and_then(plist::Value::as_array)
        .and_then(|arr| arr.iter().map(plist::Value::as_string).collect::<Option<Vec<_>>>())
    else {
        return false;
    };
    let [program, "start"] = args.as_slice() else {
        return false;
    };
    let program_path = Path::new(program);
    if !paths_match(program_path, expected_exe) {
        return false;
    }
    if let Some(explicit_program) = job.get("Program").and_then(plist::Value::as_string)
        && !paths_match(Path::new(explicit_program), program_path)
    {
        return false;
    }
    let env = job
        .get("EnvironmentVariables")
        .and_then(plist::Value::as_dictionary);
    if let Some(plist_home) = env
        .and_then(|e| e.get("HOME"))
        .and_then(plist::Value::as_string)
        && !paths_match(Path::new(plist_home), expected_home)
    {
        return false;
    }
    if let Some(plist_omt_dir) = env
        .and_then(|e| e.get("OMT_DIR"))
        .and_then(plist::Value::as_string)
    {
        if !paths_match(Path::new(plist_omt_dir), expected_omt_dir) {
            return false;
        }
    } else if let Some(custom_dir) = env_omt_dir {
        let default_dir = expected_home.join(".omt");
        if !paths_match(custom_dir, &default_dir) {
            return false;
        }
    }
    true
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
struct VerifiedUserLaunchAgent {
    domain: String,
    service: String,
    plist_path: PathBuf,
    info: LaunchctlJobInfo,
}

#[cfg(target_os = "macos")]
fn inspect_user_launch_agent(exe: &Path) -> Option<VerifiedUserLaunchAgent> {
    let expected_exe = paths::omtc_path();
    if !paths_match(exe, &expected_exe) {
        return None;
    }
    let home = home_dir().ok()?;
    let plist_path = user_plist_path().ok()?;
    let metadata = std::fs::symlink_metadata(&plist_path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let plist_bytes = std::fs::read(&plist_path).ok()?;
    let env_omt_dir = std::env::var_os("OMT_DIR").map(PathBuf::from);
    if !plist_matches_user_omtc(
        &plist_bytes,
        exe,
        &home,
        &paths::omt_dir(),
        env_omt_dir.as_deref(),
    ) {
        return None;
    }
    let uid = user_uid().ok()?;
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/{USER_LABEL}");
    let output = Command::new("launchctl")
        .env("LC_ALL", "C")
        .args(["print", &service])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let info = parse_launchctl_print(&stdout);
    let loaded_path = info.path.as_deref().map(Path::new)?;
    let loaded_program = info.program.as_deref().map(Path::new)?;
    if !paths_match(loaded_path, &plist_path) || !paths_match(loaded_program, exe) {
        return None;
    }
    Some(VerifiedUserLaunchAgent {
        domain,
        service,
        plist_path,
        info,
    })
}

#[cfg(target_os = "macos")]
fn ensure_user_plist_abandon_process_group_on_disk(plist_path: &Path) {
    if let Ok(content) = std::fs::read_to_string(plist_path)
        && let Some(updated) = ensure_abandon_process_group(&content)
    {
        let _ = std::fs::write(plist_path, updated);
    }
}

#[cfg(target_os = "macos")]
fn reload_user_launch_agent(domain: &str, service: &str, plist_path: &Path) -> bool {
    run_best_effort_quiet(Command::new("launchctl").args(["bootout", service]));
    let plist_arg = plist_path.to_string_lossy().into_owned();
    for _ in 0..10 {
        let ok = Command::new("launchctl")
            .args(["bootstrap", domain, &plist_arg])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Guard that temporarily boots out the user LaunchAgent across a full
/// `omtc restart` / `omtc upgrade --restart-holder` so `KeepAlive: true`
/// cannot race the holder teardown, and re-bootstraps it (with
/// `AbandonProcessGroup: true`) before the fresh transport starts or on any
/// early return.
#[cfg(target_os = "macos")]
pub(crate) struct PausedLaunchAgent {
    domain: String,
    plist_path: PathBuf,
    restored: bool,
}

#[cfg(target_os = "macos")]
impl PausedLaunchAgent {
    pub(crate) fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let plist_arg = self.plist_path.to_string_lossy().into_owned();
        for _ in 0..10 {
            let ok = Command::new("launchctl")
                .args(["bootstrap", &self.domain, &plist_arg])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for PausedLaunchAgent {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn pause_user_launch_agent_for_restart(exe: &Path) -> Option<PausedLaunchAgent> {
    let agent = inspect_user_launch_agent(exe)?;
    ensure_user_plist_abandon_process_group_on_disk(&agent.plist_path);
    run_best_effort_quiet(Command::new("launchctl").args(["bootout", &agent.service]));
    // Wait briefly for launchd to unregister the service so KeepAlive will not
    // spawn a competing `omtc start` while the caller stops the holder.
    for _ in 0..20 {
        let still_loaded = Command::new("launchctl")
            .env("LC_ALL", "C")
            .args(["print", &agent.service])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !still_loaded {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Some(PausedLaunchAgent {
        domain: agent.domain,
        plist_path: agent.plist_path,
        restored: false,
    })
}

/// Prefer starting `omtc` through the loaded user LaunchAgent so the daemon
/// (and any `omtc-holder` it spawns) runs in the user's Aqua GUI session
/// instead of an isolated SSH security audit session.
#[cfg(target_os = "macos")]
pub(crate) fn try_start_via_user_launch_agent(exe: &Path) -> bool {
    let Some(agent) = inspect_user_launch_agent(exe) else {
        return false;
    };
    Command::new("launchctl")
        .args(["kickstart", &agent.service])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
pub(crate) enum LaunchAgentTakeover {
    Completed(u32),
    Failed(String),
    NotApplicable,
}

/// Restart only the transport under the user LaunchAgent (keeping `omtc-holder`
/// and all sessions alive) so `omtc upgrade` / `omtc takeover` never detaches
/// the daemon from LaunchAgent / Aqua GUI session.
#[cfg(target_os = "macos")]
pub(crate) fn try_takeover_via_user_launch_agent(
    exe: &Path,
    timeout: std::time::Duration,
) -> LaunchAgentTakeover {
    let Some(agent) = inspect_user_launch_agent(exe) else {
        return LaunchAgentTakeover::NotApplicable;
    };
    // Never kickstart ourselves if invoked in-process from `omtc start` running
    // as the LaunchAgent job itself.
    if agent.info.pid == Some(std::process::id()) {
        return LaunchAgentTakeover::NotApplicable;
    }

    ensure_user_plist_abandon_process_group_on_disk(&agent.plist_path);

    let tracked_pid = crate::runtime::read_pid_file(&crate::runtime::pid_file_path());
    let launchd_owns_transport = agent.info.active_count > 0
        && agent.info.pid.is_some()
        && (tracked_pid.is_none() || agent.info.pid == tracked_pid);

    if !agent.info.abandon_process_group && agent.info.active_count > 0 {
        // The running job was loaded before AbandonProcessGroup existed:
        // kicking or booting it out now could kill pty-holder. Leave the
        // updated plist on disk and fall back to classic takeover this once.
        eprintln!(
            "note: LaunchAgent plist updated with AbandonProcessGroup; \
             falling back to direct takeover this time to keep pty-holder safe"
        );
        return LaunchAgentTakeover::NotApplicable;
    }

    let mut paused_for_reload = None;
    let old_pid = if launchd_owns_transport {
        agent.info.pid.or(tracked_pid)
    } else {
        // Pause LaunchAgent first when it is idle without AbandonProcessGroup
        // (or to prevent its 30s KeepAlive timer from racing while we stop the
        // detached transport). Because active_count == 0 (or we already verified
        // abandon_process_group), bootout cannot touch pty-holder.
        if !agent.info.abandon_process_group || agent.info.active_count == 0 {
            paused_for_reload = pause_user_launch_agent_for_restart(exe);
        }
        // The running transport had escaped LaunchAgent: stop ONLY the old
        // detached transport (leaving pty-holder and all sessions untouched),
        // then let LaunchAgent spawn the replacement inside the Aqua GUI session.
        match crate::daemon_ctl::look_and_end_tracked_transport(
            crate::runtime::end_transport_pinned,
        ) {
            Ok(ended) => {
                crate::runtime::remove_runtime_version_file();
                ended.map(|s| s.pid)
            }
            Err(reason) => return LaunchAgentTakeover::Failed(reason),
        }
    };

    if let Some(ref mut guard) = paused_for_reload {
        guard.restore();
    }

    let kickstart_args: &[&str] = if launchd_owns_transport {
        &["kickstart", "-k", &agent.service]
    } else {
        &["kickstart", &agent.service]
    };
    let status = Command::new("launchctl")
        .args(kickstart_args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output();
    match status {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return LaunchAgentTakeover::Failed(format!(
                "launchctl {} failed ({}): {}",
                kickstart_args.join(" "),
                out.status,
                err
            ));
        }
        Err(e) => {
            return LaunchAgentTakeover::Failed(format!(
                "launchctl {} failed: {e}",
                kickstart_args.join(" ")
            ));
        }
    }

    let expected_version = crate::current_client_version();
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = crate::runtime::is_daemon_running()
            && Some(pid) != old_pid
            && crate::runtime::daemon_holder_runtime_ready()
            && crate::runtime::daemon_runtime_version_matches(&expected_version)
        {
            return LaunchAgentTakeover::Completed(pid);
        }
        if std::time::Instant::now() >= deadline {
            return LaunchAgentTakeover::Failed(format!(
                "LaunchAgent restarted transport, but it did not become ready within {}s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn clear_quarantine(path: &std::path::Path) {
    run_best_effort_quiet(Command::new("xattr").args([
        "-d",
        "com.apple.quarantine",
        path.to_string_lossy().as_ref(),
    ]));
}

fn cleanup_installed_system_plist(plist_path: &std::path::Path) -> Result<()> {
    let plist_arg = plist_path.to_string_lossy().into_owned();
    run_sudo_launchctl_quiet_best_effort(&["bootout", "system", plist_arg.as_str()]);
    run_ok(Command::new("sudo").args(["rm", "-f", plist_arg.as_str()]))
        .context("remove installed LaunchDaemon plist")
}

fn run_ok(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().context("spawn")?;
    if !status.success() {
        return Err(anyhow!("{:?} failed with {status}", cmd));
    }
    Ok(())
}

fn run_best_effort_quiet(cmd: &mut Command) {
    let _ = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn run_sudo_launchctl_quiet_best_effort(args: &[&str]) {
    let _ = Command::new("sudo")
        .arg("sh")
        .arg("-c")
        .arg("launchctl \"$@\" >/dev/null 2>&1 || true")
        .arg("launchctl")
        .args(args)
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_name_prefers_sudo_user_under_sudo() {
        // Regression (mbp fleet upgrade): `sudo omtc autostart on --system`
        // resets USER to root and used to install com.ohmyterm.omtc.root.
        temp_env::with_vars(
            [
                ("SUDO_USER", Some("realuser")),
                ("USER", Some("root")),
                ("LOGNAME", Some("root")),
            ],
            || {
                assert_eq!(user_name().unwrap(), "realuser");
                assert_eq!(
                    system_label(&user_name().unwrap()),
                    "com.ohmyterm.omtc.realuser"
                );
            },
        );
    }

    #[test]
    fn user_name_ignores_sudo_user_when_not_set() {
        temp_env::with_vars([("SUDO_USER", None), ("USER", Some("plain"))], || {
            assert_eq!(user_name().unwrap(), "plain");
        });
    }

    #[test]
    fn plist_has_keepalive_true() {
        let p = render_user_plist(
            std::path::Path::new("/U/x/.omt/omtc"),
            std::path::Path::new("/U/x/.omt/autostart.log"),
            std::path::Path::new("/U/x"),
            "x",
        );
        assert!(p.contains("<key>KeepAlive</key>\n<true/>"));
    }

    #[test]
    fn plist_has_throttle_30() {
        let p = render_user_plist(
            std::path::Path::new("/p/omtc"),
            std::path::Path::new("/p/log"),
            std::path::Path::new("/p"),
            "u",
        );
        assert!(p.contains("<key>ThrottleInterval</key><integer>30</integer>"));
    }

    #[test]
    fn plist_has_path_env() {
        let p = render_user_plist(
            std::path::Path::new("/p/omtc"),
            std::path::Path::new("/p/log"),
            std::path::Path::new("/p"),
            "u",
        );
        assert!(
            p.contains("/opt/homebrew/bin"),
            "plist missing apple-silicon homebrew"
        );
        assert!(p.contains("/usr/local/bin"), "plist missing intel homebrew");
    }

    #[test]
    fn plist_sets_working_directory_to_home() {
        let p = render_user_plist(
            std::path::Path::new("/U/x/.omt/omtc"),
            std::path::Path::new("/U/x/.omt/autostart.log"),
            std::path::Path::new("/U/x"),
            "x",
        );
        assert!(p.contains("<key>WorkingDirectory</key><string>/U/x</string>"));
    }

    #[test]
    fn user_plist_sets_home_user_and_logname() {
        let p = render_user_plist(
            std::path::Path::new("/Users/alice/.omt/omtc"),
            std::path::Path::new("/Users/alice/.omt/autostart.log"),
            std::path::Path::new("/Users/alice"),
            "alice",
        );

        assert!(p.contains("<key>HOME</key><string>/Users/alice</string>"));
        assert!(p.contains("<key>USER</key><string>alice</string>"));
        assert!(p.contains("<key>LOGNAME</key><string>alice</string>"));
    }

    #[test]
    fn system_plist_runs_as_user_and_sets_home() {
        let p = render_system_plist(
            std::path::Path::new("/Users/alice/.omt/omtc"),
            std::path::Path::new("/Users/alice/.omt/autostart.log"),
            std::path::Path::new("/Users/alice"),
            "alice",
            "com.ohmyterm.omtc.alice",
        );
        assert!(p.contains("<key>UserName</key><string>alice</string>"));
        assert!(p.contains("<key>HOME</key><string>/Users/alice</string>"));
        assert!(p.contains("<key>WorkingDirectory</key><string>/Users/alice</string>"));
    }

    #[test]
    fn user_plist_parses_as_xml() {
        let p = render_user_plist(
            std::path::Path::new("/p/l"),
            std::path::Path::new("/p/log"),
            std::path::Path::new("/p"),
            "u",
        );
        let doc: plist::Value = plist::from_bytes(p.as_bytes()).expect("valid plist xml");
        let dict = doc.as_dictionary().expect("root is dict");
        assert_eq!(
            dict.get("Label").and_then(|v| v.as_string()),
            Some(USER_LABEL)
        );
    }

    #[test]
    fn system_plist_parses_as_xml_and_escapes_strings() {
        let p = render_system_plist(
            std::path::Path::new("/Users/a&b/.omt/omtc"),
            std::path::Path::new("/Users/a&b/.omt/autostart.log"),
            std::path::Path::new("/Users/a&b"),
            "a&b",
            "com.ohmyterm.omtc.a_b",
        );
        let doc: plist::Value = plist::from_bytes(p.as_bytes()).expect("valid plist xml");
        let dict = doc.as_dictionary().expect("root is dict");
        assert_eq!(
            dict.get("UserName").and_then(|v| v.as_string()),
            Some("a&b")
        );
        assert_eq!(
            dict.get("WorkingDirectory").and_then(|v| v.as_string()),
            Some("/Users/a&b")
        );
    }

    #[test]
    fn plists_enable_abandon_process_group() {
        let user_plist = render_user_plist(
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice/.omt/autostart.log"),
            Path::new("/Users/alice"),
            "alice",
        );
        let sys_plist = render_system_plist(
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice/.omt/autostart.log"),
            Path::new("/Users/alice"),
            "alice",
            "com.ohmyterm.omtc.alice",
        );
        for raw in [&user_plist, &sys_plist] {
            let doc: plist::Value = plist::from_bytes(raw.as_bytes()).expect("valid plist");
            let dict = doc.as_dictionary().expect("root dict");
            assert_eq!(
                dict.get("AbandonProcessGroup").and_then(plist::Value::as_boolean),
                Some(true)
            );
        }
    }

    #[test]
    fn ensure_abandon_process_group_migrates_legacy_plist_idempotently() {
        let legacy = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\">\n<dict>\n  \
<key>Label</key><string>com.ohmyterm.omtc</string>\n  \
<key>EnvironmentVariables</key>\n  <dict>\n    <key>HOME</key><string>/Users/alice</string>\n  </dict>\n\
</dict>\n</plist>\n";
        let migrated = ensure_abandon_process_group(legacy).expect("should add key");
        let doc: plist::Value = plist::from_bytes(migrated.as_bytes()).expect("valid plist xml");
        let dict = doc.as_dictionary().expect("root dict");
        assert_eq!(
            dict.get("AbandonProcessGroup").and_then(plist::Value::as_boolean),
            Some(true)
        );
        assert!(
            ensure_abandon_process_group(&migrated).is_none(),
            "second migration pass must be a no-op"
        );
    }

    #[test]
    fn parse_launchctl_print_reads_top_level_and_ignores_coalition_active_count() {
        let sample = "\
gui/501/com.ohmyterm.omtc = {\n\
\tactive count = 0\n\
\tpath = /Users/alice/Library/LaunchAgents/com.ohmyterm.omtc.plist\n\
\tprogram = /Users/alice/.omt/omtc\n\
\tresource coalition = {\n\
\t\tactive count = 1\n\
\t}\n\
\tproperties = keepalive | runatload | inferred program\n\
}\n";
        let info = parse_launchctl_print(sample);
        assert_eq!(info.active_count, 0);
        assert_eq!(info.pid, None);
        assert!(!info.abandon_process_group);
        assert_eq!(info.program.as_deref(), Some("/Users/alice/.omt/omtc"));
        assert_eq!(
            info.path.as_deref(),
            Some("/Users/alice/Library/LaunchAgents/com.ohmyterm.omtc.plist")
        );

        let running = "\
gui/501/com.ohmyterm.omtc = {\n\
\tactive count = 1\n\
\tpath = /Users/alice/Library/LaunchAgents/com.ohmyterm.omtc.plist\n\
\tprogram = /Users/alice/.omt/omtc\n\
\tpid = 4242\n\
\tproperties = keepalive | runatload | abandon process group | inferred program\n\
}\n";
        let info2 = parse_launchctl_print(running);
        assert_eq!(info2.active_count, 1);
        assert_eq!(info2.pid, Some(4242));
        assert!(info2.abandon_process_group);
    }

    #[test]
    fn plist_matches_user_omtc_rejects_custom_omt_dir_and_mismatched_exe() {
        let plist = render_user_plist(
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice/.omt/autostart.log"),
            Path::new("/Users/alice"),
            "alice",
        );
        assert!(plist_matches_user_omtc(
            plist.as_bytes(),
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice"),
            Path::new("/Users/alice/.omt"),
            None,
        ));
        assert!(plist_matches_user_omtc(
            plist.as_bytes(),
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice"),
            Path::new("/Users/alice/.omt"),
            Some(Path::new("/Users/alice/.omt")),
        ));
        assert!(!plist_matches_user_omtc(
            plist.as_bytes(),
            Path::new("/Users/alice/.omt/omtc"),
            Path::new("/Users/alice"),
            Path::new("/tmp/custom-omt"),
            Some(Path::new("/tmp/custom-omt")),
        ));
        assert!(!plist_matches_user_omtc(
            plist.as_bytes(),
            Path::new("/tmp/other/omtc"),
            Path::new("/Users/alice"),
            Path::new("/Users/alice/.omt"),
            None,
        ));
    }
}

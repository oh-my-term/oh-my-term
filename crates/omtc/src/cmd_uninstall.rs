use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use omtc_lib::config::ClientConfig;

use crate::runtime::{
    self, EndResult, HolderProbe, PinnedExit, ProcessSnapshot, RestartTarget, Role, SnapshotLook,
};

pub(crate) async fn cmd_uninstall() {
    if let Err(error) = uninstall().await {
        eprintln!("卸载未完成。{error:#}");
        std::process::exit(1);
    }
}

async fn uninstall() -> Result<()> {
    let config_location = ClientConfig::default_config_path();
    let state_dir = config_location.parent().context("无法确定设备配置目录")?;
    let launcher_dir = omt_common::paths::omt_dir();
    let (install_dir, install_link) = install_scope(state_dir, &launcher_dir)?;
    let directory_identity =
        runtime::local_directory_identity(&install_dir).map_err(anyhow::Error::msg)?;
    let verify_install = || -> Result<()> {
        let (current_dir, current_link) = install_scope(state_dir, &launcher_dir)?;
        if current_dir != install_dir
            || current_link != install_link
            || runtime::local_directory_identity(&current_dir).map_err(anyhow::Error::msg)?
                != directory_identity
        {
            bail!("安装目录在卸载过程中发生变动，请检查路径后重试");
        }
        Ok(())
    };
    let config_path = install_dir.join("client.conf");
    if let Ok(metadata) = fs::symlink_metadata(&config_path)
        && !metadata.is_file()
    {
        bail!(
            "无法确认 {} 属于此安装，请核对配置文件后重试",
            config_path.display()
        );
    }
    let cfg = ClientConfig::load_or_absent(&config_path)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("无法读取 {}。请检查配置文件后重试", config_path.display()))?;
    let targets = runtime_targets()?;
    crate::autostart::disable_for_uninstall()
        .context("无法确认已移除此安装的自启项。请检查当前用户的自启配置后重试")?;
    verify_install()?;

    println!("==> Stopping local runtime processes...");
    for (role, snapshot, target) in targets {
        match target.exit_state() {
            PinnedExit::Exited => continue,
            PinnedExit::Running if role_look(role)? == Some(snapshot) => {}
            PinnedExit::Running => bail!("{} 的进程记录已变动，请检查当前实例后重试", role.name()),
            PinnedExit::Unknown(reason) => bail!("无法确认 {} 的退出状态：{reason}", role.name()),
        }
        if target.end(role.name()) == EndResult::StillThere {
            bail!(
                "无法确认 {}（PID {}）已退出，请检查该进程后重试",
                role.name(),
                snapshot.pid
            );
        }
    }
    ensure_runtime_stopped()?;

    remove_claude_hooks(&install_dir, state_dir);

    if !cfg.server_url_cache.is_empty() && !cfg.device_token.is_empty() {
        let api = omtc_lib::api::ApiClient::new(&cfg.server_url_cache, &cfg.device_token);
        match api.self_delete().await {
            Ok(()) => println!("==> Device unregistered from server"),
            Err(e) => eprintln!("Warning: failed to unregister: {}", e),
        }
    }
    crate::cmd_mode::flush_pending_deregisters_best_effort().await;

    ensure_runtime_stopped()?;
    verify_install()?;
    println!("==> Removing local files...");
    remove_install_dir_recursive(&install_dir).with_context(|| {
        format!(
            "无法删除 {}。请核对目录权限及文件是否仍被占用后重试",
            install_dir.display()
        )
    })?;
    println!("Done! Oh My Term client uninstalled.");
    Ok(())
}

fn install_scope(state: &Path, launcher: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    if !state.is_absolute()
        || !launcher.is_absolute()
        || std::env::var_os("OMT_DIR").is_some_and(|value| value.to_str().is_none())
    {
        bail!(
            "安装路径无法确认。请为 HOME（Windows 可用 USERPROFILE）和 OMT_DIR 使用有效的绝对路径"
        );
    }
    let home = state.parent().context("无法确定用户目录")?;
    let home =
        fs::canonicalize(home).with_context(|| format!("无法解析用户目录 {}", home.display()))?;
    let state = home.join(".omt");
    let link = match fs::symlink_metadata(&state) {
        Ok(metadata) if metadata.file_type().is_symlink() => Some(fs::read_link(&state)?),
        Ok(metadata) if metadata.is_dir() => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    bail!(
                        "无法确认 {} 的重解析点指向，请核对路径后重试",
                        state.display()
                    );
                }
            }
            None
        }
        Ok(_) => bail!("{} 不是安装目录，请核对路径后重试", state.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("无法检查 {}", state.display())),
    };
    let exists = match fs::metadata(&state) {
        Ok(metadata) if metadata.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.uid() != unsafe { libc::geteuid() } {
                    bail!("{} 属于其他用户，请由安装所属用户运行卸载", state.display());
                }
            }
            true
        }
        Ok(_) => bail!(
            "{} 不是可直接删除的安装目录，请核对路径后手动清理",
            state.display()
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error).with_context(|| format!("无法检查 {}", state.display())),
    };
    let same = if exists {
        let resolved = fs::canonicalize(&state)
            .with_context(|| format!("无法解析安装目录 {}", state.display()))?;
        fs::canonicalize(launcher).is_ok_and(|path| path == resolved)
    } else {
        launcher.file_name().is_some_and(|name| name == ".omt")
            && launcher
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
                .as_ref()
                == Some(&home)
    };
    if !same {
        bail!(
            "用户状态目录 {} 与启动器目录 {} 不一致。请核对 HOME、USERPROFILE 和 OMT_DIR；遇到分开存放的安装时，请分别核对和清理",
            state.display(),
            launcher.display()
        );
    }
    Ok((state, link))
}

const RUNTIME_ROLES: [Role; 3] = [Role::Transport, Role::SlotWorker, Role::Holder];

fn role_look(role: Role) -> Result<Option<ProcessSnapshot>> {
    let path = role.record_path();
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() || metadata.len() > 64 => {
            bail!("无法安全读取 {}。请核对该 PID 记录后重试", path.display())
        }
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("无法检查 {}", path.display()));
        }
        _ => {}
    }
    let look = match role {
        Role::Transport => runtime::daemon_termination_look(),
        Role::SlotWorker => runtime::slot_worker_look(),
        Role::Holder => runtime::holder_look(),
    };
    match look {
        SnapshotLook::Absent => Ok(None),
        SnapshotLook::Running(snapshot) => Ok(Some(snapshot)),
        SnapshotLook::Unknown(reason) => bail!(
            "无法确认 {}（{}）：{reason}。请用 `omtc status` 核对进程和 PID 记录后重试",
            role.name(),
            path.display()
        ),
    }
}

fn runtime_targets() -> Result<Vec<(Role, ProcessSnapshot, RestartTarget)>> {
    let mut targets = Vec::new();
    for role in RUNTIME_ROLES {
        if let Some(snapshot) = role_look(role)? {
            let target = pin_role(role, &snapshot)?;
            targets.push((role, snapshot, target));
        }
    }
    Ok(targets)
}

fn pin_role(role: Role, snapshot: &ProcessSnapshot) -> Result<RestartTarget> {
    RestartTarget::pinned(snapshot, role)
        .map_err(anyhow::Error::msg)
        .with_context(|| {
            format!(
                "无法安全停止 {}（PID {}），请核对运行实例后重试",
                role.name(),
                snapshot.pid
            )
        })
}

fn ensure_runtime_stopped() -> Result<()> {
    for role in RUNTIME_ROLES {
        if let Some(snapshot) = role_look(role)? {
            bail!(
                "{}（PID {}）仍在运行，请先处理该进程再重试",
                role.name(),
                snapshot.pid
            );
        }
    }
    if runtime::probe_holder_endpoint() != HolderProbe::ListenerGone
        || !runtime::orphan_holder_snapshots().is_empty()
        || !runtime::orphan_transport_snapshots().is_empty()
    {
        bail!("仍有会话监听器或未登记的进程，请运行 `omtc status` 和 `omtc stop` 后重试");
    }
    Ok(())
}

fn remove_claude_hooks(install_dir: &Path, state_dir: &Path) {
    println!("==> Removing Claude Code hooks...");
    let home = install_dir
        .parent()
        .expect("the installation is under the home directory");
    let mut directories = vec![home.join(".claude")];
    if let Ok(entries) = fs::read_dir(home) {
        directories.extend(entries.flatten().filter_map(|entry| {
            (entry.file_name().to_string_lossy().starts_with(".claude-")
                && entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .then(|| entry.path())
        }));
    }
    let mut executables = Vec::new();
    for dir in [install_dir, state_dir] {
        for name in [
            "omtc",
            "omtc.sh",
            "omtc-bin",
            "omtc.exe",
            "session-client",
            "session-client.sh",
            "session-client.exe",
        ] {
            executables.push(dir.join(name));
        }
    }
    for home in [Some(home), state_dir.parent()].into_iter().flatten() {
        for legacy in [".claude-session-center", ".session-center"] {
            for name in ["session-client", "session-client.sh", "session-client.exe"] {
                let candidate = home.join(legacy).join(name);
                if fs::symlink_metadata(&candidate)
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
                {
                    executables.push(candidate);
                }
            }
        }
    }
    let mut removed = 0;
    for dir in directories {
        if !fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_dir()) {
            continue;
        }
        let settings = dir.join("settings.json");
        match remove_hooks_from_settings(&settings, &executables) {
            Ok(true) => {
                println!("  Hooks removed from {}", settings.display());
                removed += 1;
            }
            Ok(false) => {}
            Err(error) => eprintln!("  无法清理 {} 中的钩子：{error:#}", settings.display()),
        }
    }
    println!("  {} instance(s) cleaned", removed);
}

fn remove_hooks_from_settings(path: &Path, executables: &[PathBuf]) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let original = fs::read(path)?;
    let mut json: serde_json::Value = serde_json::from_slice(&original)?;
    let Some(hooks) = json
        .get_mut("hooks")
        .and_then(|value| value.as_object_mut())
    else {
        return Ok(false);
    };

    let mut changed = false;
    hooks.retain(|event, entries| {
        let args = match event.as_str() {
            "SessionStart" => "session-start",
            "UserPromptSubmit" => "update --auto",
            "Stop" => "stop",
            _ => return true,
        };
        let Some(entries) = entries.as_array_mut() else {
            return true;
        };
        let mut event_changed = false;
        entries.retain_mut(|entry| {
            let Some(subs) = entry
                .get_mut("hooks")
                .and_then(|hooks| hooks.as_array_mut())
            else {
                return true;
            };
            let before = subs.len();
            subs.retain(|hook| !is_install_hook(hook, args, executables));
            let group_changed = subs.len() != before;
            event_changed |= group_changed;
            !group_changed || !subs.is_empty()
        });
        changed |= event_changed;
        !event_changed || !entries.is_empty()
    });
    if !changed {
        return Ok(false);
    }
    if hooks.is_empty() {
        json.as_object_mut().unwrap().remove("hooks");
    }

    let parent = path.parent().context("无法确定设置文件目录")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), &json)?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())?;
    temporary.as_file().sync_all()?;
    if !fs::symlink_metadata(path)?.is_file() || fs::read(path)? != original {
        bail!("设置文件已变更，请核对后重试");
    }
    temporary.persist(path)?;
    Ok(true)
}

fn is_install_hook(hook: &serde_json::Value, args: &str, executables: &[PathBuf]) -> bool {
    if hook.get("type").and_then(|kind| kind.as_str()) != Some("command") {
        return false;
    }
    let Some(command) = hook.get("command").and_then(|command| command.as_str()) else {
        return false;
    };
    let Some(program) = command.trim().strip_suffix(args) else {
        return false;
    };
    if !program.ends_with([' ', '\t']) {
        return false;
    }
    let program = program.trim_end();
    if executables
        .iter()
        .any(|path| path.to_str() == Some(unquote_path(program)))
    {
        return true;
    }
    #[cfg(windows)]
    for (base, suffix) in [
        ("ProgramFiles", r"Git\bin\bash.exe"),
        ("ProgramFiles(x86)", r"Git\bin\bash.exe"),
        ("LOCALAPPDATA", r"Programs\Git\bin\bash.exe"),
    ] {
        let Some(base) = std::env::var_os(base) else {
            continue;
        };
        let bash = PathBuf::from(base).join(suffix);
        let Some(bash) = bash.to_str() else { continue };
        for prefix in [bash, &format!("\"{bash}\"")] {
            if let Some(script) = program.strip_prefix(prefix)
                && script.starts_with([' ', '\t'])
                && executables.iter().any(|path| {
                    path.extension().is_some_and(|extension| extension == "sh")
                        && path.to_str() == Some(unquote_path(script.trim_start()))
                })
            {
                return true;
            }
        }
    }
    false
}

fn unquote_path(path: &str) -> &str {
    path.strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            path.strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(path)
}

fn remove_install_dir_recursive(install_dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(install_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod uninstall_cleanup_tests {
    #[test]
    fn remove_install_dir_recursive_deletes_current_artifacts() {
        let temp = tempfile::TempDir::new().unwrap();
        let install_dir = temp.path().join(".omt");
        std::fs::create_dir_all(&install_dir).unwrap();
        for name in [
            "autostart.log",
            "bootstrap-commit",
            "client.conf",
            "diagnose.md",
            "identity.ed25519",
            "launcher.lock",
            "omtc",
            "omtc-launcher",
            "omtc-run",
            "terminal-crash.json",
            "terminal.log",
            "pty-holder.pid",
            "pty-holder.version",
            "pty.sock",
            "terminal.pid",
            "worker.pid",
        ] {
            std::fs::write(install_dir.join(name), b"x").unwrap();
        }
        std::fs::create_dir_all(install_dir.join("nested")).unwrap();
        std::fs::write(install_dir.join("nested/state"), b"x").unwrap();

        super::remove_install_dir_recursive(&install_dir).unwrap();

        assert!(!install_dir.exists());
    }
}

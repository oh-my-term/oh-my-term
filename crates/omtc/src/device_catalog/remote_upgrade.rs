use super::*;

pub(super) const REMOTE_UPGRADE_COOLDOWN: Duration = Duration::from_secs(30);
pub(super) static LAST_REMOTE_UPGRADE_AT: OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
    OnceLock::new();

pub(super) fn try_begin_remote_upgrade(
    slot: &std::sync::Mutex<Option<std::time::Instant>>,
    now: std::time::Instant,
    cooldown: Duration,
) -> bool {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some_and(|prev| now.saturating_duration_since(prev) < cooldown) {
        return false;
    }
    *guard = Some(now);
    true
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct RemoteUpgradeOptions {
    pub(super) release_host: Option<String>,
    pub(super) version: Option<String>,
}

pub(super) fn parse_remote_upgrade_options(
    release_host: Option<&str>,
    version: Option<&str>,
) -> Result<RemoteUpgradeOptions, String> {
    let release_host = match release_host.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(crate::cli_util::normalize_release_host_value(raw)?),
        None => None,
    };
    let version = match version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            omt_common::metainfo::requested_version(raw)
                .map_err(|err| format!("invalid target version: {err}"))?,
        ),
        None => None,
    };
    Ok(RemoteUpgradeOptions {
        release_host,
        version,
    })
}

pub(super) fn spawn_detached_omtc_upgrade(
    data_dir: &std::path::Path,
    options: &RemoteUpgradeOptions,
) -> Result<CatalogUpgradeResult, String> {
    let _guard = maintenance_lock()?;
    let current_version = crate::current_client_version();
    let previous = read_report(data_dir);
    let slot = LAST_REMOTE_UPGRADE_AT.get_or_init(|| std::sync::Mutex::new(None));
    let mut cmd = maintenance_command(data_dir)?;
    if active(&previous)
        || !try_begin_remote_upgrade(slot, std::time::Instant::now(), REMOTE_UPGRADE_COOLDOWN)
    {
        return Ok(CatalogUpgradeResult {
            started: false,
            job: previous["job"].as_str().unwrap_or_default().into(),
            current_version,
            message: Some("upgrade already in progress".into()),
        });
    }
    let job = format!("{}-{}", std::process::id(), now_ms());
    cmd.args(["upgrade", "-y"]);
    if let Some(host) = options.release_host.as_deref() {
        cmd.args(["--release-host", host]);
    }
    if let Some(ver) = options.version.as_deref() {
        cmd.args(["--version", ver]);
    }
    cmd.env(JOB_ENV, &job);
    let mut report_body = serde_json::json!({"job":job,"state":"starting","at":now_ms(),"previous":current_version});
    if let Some(host) = options.release_host.as_deref() {
        report_body["release_host"] = host.into();
    }
    if let Some(ver) = options.version.as_deref() {
        report_body["target_version"] = ver.into();
    }
    if let Err(e) = write_report(data_dir, &report_body)
    .and_then(|_| spawn_and_reap(&mut cmd, false))
    {
        *slot.lock().unwrap_or_else(|err| err.into_inner()) = None;
        let _ = write_report(data_dir, &serde_json::json!({"job":job,"state":"failed"}));
        return Err(format!("failed to start omtc upgrade: {e}"));
    }
    Ok(CatalogUpgradeResult {
        started: true,
        job,
        current_version,
        message: None,
    })
}

const JOB_ENV: &str = "OMT_REMOTE_UPGRADE_JOB";
static MAINTENANCE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static RESTARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn maintenance_lock() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    let guard = MAINTENANCE.lock().unwrap_or_else(|e| e.into_inner());
    if RESTARTING.load(std::sync::atomic::Ordering::Acquire) {
        return Err("restart_in_progress".into());
    }
    Ok(guard)
}

fn spawn_and_reap(cmd: &mut std::process::Command, restart: bool) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;
    let mut child = cmd.spawn()?;
    if restart {
        RESTARTING.store(true, Ordering::Release);
    }
    std::thread::spawn(move || {
        let _ = child.wait();
        if restart {
            RESTARTING.store(false, Ordering::Release);
        }
    });
    Ok(())
}

fn maintenance_command(data_dir: &std::path::Path) -> Result<std::process::Command, String> {
    let exe = maintenance_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.stdin(std::process::Stdio::null()).env_remove(JOB_ENV);
    let log_path = data_dir.join("upgrade.log");
    let _ = std::fs::create_dir_all(data_dir);
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        Ok(file) => {
            if let Ok(err_file) = file.try_clone() {
                cmd.stdout(std::process::Stdio::from(file))
                    .stderr(std::process::Stdio::from(err_file));
            } else {
                cmd.stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
            }
        }
        Err(_) => {
            cmd.stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
        }
    }
    // Detach the upgrader into its own process group so `omtc takeover` stopping
    // the current transport daemon never terminates the upgrade child mid-flight.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        // The transport may auto-reap children. The upgrader must wait for its own helpers.
        unsafe {
            cmd.pre_exec(|| {
                if libc::signal(libc::SIGCHLD, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    Ok(cmd)
}

fn maintenance_exe() -> Result<PathBuf, String> {
    #[cfg(windows)]
    if crate::launcher_gate::validate_launched().is_ok() {
        return Ok(omt_common::paths::omtc_path());
    }
    #[cfg(target_os = "linux")]
    {
        let installed = omt_common::paths::omtc_path();
        let mut deleted = installed.as_os_str().to_owned();
        deleted.push(" (deleted)");
        if std::env::current_exe().ok().as_deref() == Some(std::path::Path::new(&deleted))
            && installed.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Ok(installed);
        }
    }
    crate::cli_util::original_exe_path()
}

fn report_dir() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path()
        .parent()
        .unwrap()
        .to_owned()
}

fn read_report(dir: &std::path::Path) -> serde_json::Value {
    std::fs::read(dir.join("upgrade-status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_report(dir: &std::path::Path, report: &serde_json::Value) -> std::io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, report)?;
    tmp.persist(dir.join("upgrade-status.json"))?;
    Ok(())
}

fn active(report: &serde_json::Value) -> bool {
    match report["state"].as_str() {
        Some("starting") => {
            now_ms().saturating_sub(report["at"].as_u64().unwrap_or_default()) < 10_000
        }
        Some("checking" | "downloading" | "installing" | "activating") => report["pid"]
            .as_u64()
            .is_some_and(|p| crate::runtime::is_process_running(p as u32)),
        _ => false,
    }
}

pub(crate) fn report(state: &str, installed: Option<&str>) {
    let Ok(job) = std::env::var(JOB_ENV) else {
        return;
    };
    let dir = report_dir();
    let mut value = read_report(&dir);
    if value["job"] != job || (value["state"] != "starting" && value["pid"] != std::process::id()) {
        return;
    }
    value["state"] = state.into();
    value["pid"] = std::process::id().into();
    if let Some(version) = installed {
        value["installed"] = version.into();
    } else if state == "current" && value["previous"] != crate::current_client_version() {
        value["installed"] = crate::current_client_version().into();
    }
    if let Err(e) = write_report(&dir, &value) {
        tracing::warn!(%e, "cannot save upgrade status");
    }
}

fn instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| format!("{}-{}", std::process::id(), now_ms()))
}

pub(crate) fn maintenance_request(
    request: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use std::sync::atomic::Ordering;
    let dir = report_dir();
    if request["op"] == "upgrade_omtc" {
        let options = parse_remote_upgrade_options(
            request["release_host"].as_str(),
            request["version"].as_str(),
        )?;
        let result = spawn_detached_omtc_upgrade(&dir, &options)?;
        return Ok(
            serde_json::json!({"sessions":[], "client_version":crate::current_client_version(), "upgrade_result":result}),
        );
    }
    let (report, busy) = status(read_report(&dir));
    if request["op"] == "restart_omtc" {
        let _guard = maintenance_lock()?;
        if request["confirm_end_sessions"] != true
            || request["instance"] != instance()
            || request["holder_pid"]
                .as_u64()
                .is_none_or(|pid| Some(pid) != crate::runtime::is_holder_running().map(u64::from))
        {
            return Err("restart_confirmation_required".into());
        }
        if active(&read_report(&dir)) {
            return Err("upgrade_in_progress".into());
        }
        spawn_and_reap(maintenance_command(&dir)?.args(["restart", "-y"]), true)
            .map_err(|e| format!("failed to restart omtc: {e}"))?;
    }
    let holder = crate::runtime::recorded_holder_version();
    let activation = holder.as_deref().and_then(|v| {
        use omt_common::version::{HOLDER, HolderVersionClass, can_retire_holder, holder_hosts_acp, holder_version_class};
        if can_retire_holder(v, HOLDER) {
            Some(if omt_common::version::holder_can_hibernate_for_upgrade(v) { "hibernate" } else { "idle" })
        } else if holder_hosts_acp(v) && holder_version_class(v) == HolderVersionClass::Proves {
            Some("disconnected")
        } else {
            None
        }
    });
    Ok(serde_json::json!({
        "sessions": [], "client_version": crate::current_client_version(),
        "maintenance": {
            "instance":instance(), "holder_pid":crate::runtime::is_holder_running(),
            "holder":holder, "holder_activation":activation,
            "expected_holder":omt_common::version::HOLDER,
            "restarting": RESTARTING.load(Ordering::Acquire), "busy":busy, "report":report
        }
    }))
}

fn status(mut report: serde_json::Value) -> (serde_json::Value, bool) {
    let busy = active(&report);
    if !busy
        && matches!(
            report["state"].as_str(),
            Some("starting" | "checking" | "downloading" | "installing" | "activating")
        )
    {
        report["failed_stage"] = report["state"].take();
        report["state"] = "failed".into();
    }
    (report, busy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_remote_upgrade_options_validates_host_and_version() {
        assert_eq!(
            parse_remote_upgrade_options(None, None).unwrap(),
            RemoteUpgradeOptions::default()
        );
        let parsed = parse_remote_upgrade_options(
            Some("  https://mirror.example.com/share/omtd/dist/  "),
            Some("v5.13.3-beta.1"),
        )
        .unwrap();
        assert_eq!(
            parsed.release_host.as_deref(),
            Some("https://mirror.example.com/share/omtd/dist")
        );
        assert_eq!(parsed.version.as_deref(), Some("5.13.3-beta.1"));
        assert!(parse_remote_upgrade_options(Some("http://mirror.example.com/dist"), None).is_err());
        assert!(parse_remote_upgrade_options(None, Some("../5.13.3")).is_err());
    }

    #[test]
    fn maintenance_status_distinguishes_failed_and_installed_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let report = json!({"job":"one","state":"downloading","pid":std::process::id()});
        write_report(dir.path(), &report).unwrap();
        assert_eq!(status(read_report(dir.path())), (report, true));
        let (failed, busy) = status(json!({"job":"one","state":"downloading"}));
        assert!(!busy);
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["failed_stage"], "downloading");
        let installed = json!({"job":"two","state":"installed","installed":"5.9.4"});
        write_report(dir.path(), &installed).unwrap();
        assert_eq!(status(read_report(dir.path())), (installed, false));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deleted_transport_uses_replaced_install_for_maintenance() {
        let key = "OMT_TEST_REPLACED_TRANSPORT";
        if let Some(dir) = std::env::var_os(key) {
            let path = PathBuf::from(dir).join("omtc");
            assert_eq!(std::env::current_exe().unwrap(), path);
            let replacement = path.with_file_name("new");
            std::fs::write(&replacement, b"new version").unwrap();
            std::fs::rename(replacement, &path).unwrap();
            assert_ne!(std::env::current_exe().unwrap(), path);
            assert_eq!(maintenance_exe().unwrap(), path);
            std::fs::remove_file(&path).unwrap();
            assert!(maintenance_exe().is_err());
            return;
        }
        let binary = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(binary.parent().unwrap()).unwrap();
        let path = dir.path().join("omtc");
        std::fs::hard_link(binary, &path).unwrap();
        let result = std::process::Command::new(path)
            .env("OMT_DIR", dir.path()).env(key, dir.path())
            .args(["--exact","device_catalog::remote_upgrade::tests::deleted_transport_uses_replaced_install_for_maintenance"])
            .status().unwrap();
        assert!(result.success());
    }

    #[test]
    fn restart_requires_current_instance_and_explicit_confirmation() {
        for request in [
            json!({"op":"restart_omtc","instance":instance()}),
            json!({"op":"restart_omtc","instance":instance(),"confirm_end_sessions":true,"holder_pid":0}),
            json!({"op":"restart_omtc","instance":"old","confirm_end_sessions":true}),
            json!({"op":"restart_omtc","instance":instance(),"confirm_end_sessions":"true"}),
        ] {
            assert_eq!(
                maintenance_request(&request).unwrap_err(),
                "restart_confirmation_required"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn maintenance_child_can_wait_when_transport_ignores_sigchld() {
        let name = "device_catalog::remote_upgrade::tests::maintenance_child_can_wait_when_transport_ignores_sigchld";
        let key = "OMT_TEST_CHILD_SIGNAL";
        match std::env::var(key).as_deref() {
            Ok("transport") => {
                let dir = tempfile::tempdir().unwrap();
                let mut cmd = maintenance_command(dir.path()).unwrap();
                unsafe {
                    libc::signal(libc::SIGCHLD, libc::SIG_IGN);
                }
                cmd.env(key, "upgrader")
                    .env("OMT_TEST_SIGNAL_RESULT", dir.path().join("ok"))
                    .args(["--exact", name])
                    .spawn()
                    .unwrap();
                for _ in 0..200 {
                    if dir.path().join("ok").is_file() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                panic!("upgrader failed to wait for its helper");
            }
            Ok("upgrader") => {
                let helper = std::process::Command::new("/bin/sh")
                    .args(["-c", "exit 19"])
                    .status()
                    .unwrap();
                assert_eq!(helper.code(), Some(19));
                std::fs::write(std::env::var_os("OMT_TEST_SIGNAL_RESULT").unwrap(), b"ok").unwrap();
            }
            _ => {
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .env(key, "transport")
                    .args(["--exact", name])
                    .status()
                    .unwrap();
                assert!(result.success());
            }
        }
    }
}

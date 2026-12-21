use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tauri::Manager;
use tokio::io::{AsyncBufReadExt, BufReader};

static SETUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Managed {
    pid: u32,
    endpoint: crate::omtn_profiles::DirectDevice,
    stop: tokio::sync::oneshot::Sender<()>,
}
static MANAGED: std::sync::Mutex<Option<Managed>> = std::sync::Mutex::new(None);

fn rollback_start(dir: &Path, started: Option<u32>) {
    let Some(pid) = started else { return };
    let mut managed = MANAGED.lock().unwrap();
    if managed.as_ref().is_some_and(|process| process.pid == pid) {
        if let Some(process) = managed.take() {
            let _ = process.stop.send(());
        }
    }
    let _ = std::fs::remove_file(dir.join("endpoint.json"));
    let _ = std::fs::remove_file(dir.join("viewers.pub"));
}

fn state_dir() -> Result<PathBuf, String> {
    Ok(crate::config_root_dir()
        .ok_or("no application config directory")?
        .join("local-omtc"))
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "omtc.exe"
    } else {
        "omtc"
    }
}

fn find_omtc(dir: &Path) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let mut candidates = vec![
        dir.join(executable_name()),
        home.join(".omt").join(executable_name()),
        home.join(".local").join("bin").join(executable_name()),
    ];
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(executable_name())),
        );
    }
    candidates
        .into_iter()
        .find(|path| path.is_absolute() && path.is_file())
}

fn local_omtc_window_allowed(label: &str) -> bool {
    label == "profile-switcher" || label == "main" || label.starts_with("terminal-")
}

#[tauri::command]
pub fn local_omtc_installed(window: tauri::WebviewWindow) -> Result<bool, String> {
    if !local_omtc_window_allowed(window.label()) {
        return Err("local omtc detection is unavailable in this window".into());
    }
    Ok(find_omtc(&state_dir()?).is_some())
}

fn start_fingerprint(line: &str) -> Option<&str> {
    if !line.contains("accepting direct omtn connections") {
        return None;
    }
    let (start, _) = line.match_indices("SHA256:").next()?;
    let end = line[start + 7..]
        .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '+' && ch != '/')
        .unwrap_or(line.len() - start - 7);
    (end == 43).then(|| &line[start..start + 7 + end])
}

fn parse_tofu_identity_sha256(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("identity_sha256:") else {
            continue;
        };
        let value = rest.trim().trim_matches('"').trim_matches('\'');
        if let Some(b64) = value.strip_prefix("SHA256:") {
            if b64.len() == 43
                && b64
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '+' || ch == '/')
            {
                return Some(value.to_string());
            }
        }
    }
    None
}

async fn probe_local_omtc_identity(binary: &Path) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(binary)
            .arg("tofu")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_tofu_identity_sha256(&String::from_utf8_lossy(&output.stdout))
}

fn ensure_authorized_key_in_file(path: &Path, pubkey: &str) -> Result<(), String> {
    let trimmed = pubkey.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == trimmed) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(trimmed);
    updated.push('\n');
    crate::agent::write_bytes_0600(path, updated.as_bytes())
}

fn ensure_authorized_key_in_ssh_authorized_keys(pubkey: &str) -> Result<(), String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    ensure_authorized_key_in_file(&home.join(".ssh").join("authorized_keys"), pubkey)
}

fn find_free_local_port() -> Result<SocketAddr, String> {
    for port in omt_common::models::DEFAULT_DIRECT_PORT..=omt_common::models::DEFAULT_DIRECT_PORT_MAX
    {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        if std::net::TcpListener::bind(addr).is_ok() {
            return Ok(addr);
        }
    }
    Err(format!(
        "no free local port in {}-{} for omtc direct mode",
        omt_common::models::DEFAULT_DIRECT_PORT,
        omt_common::models::DEFAULT_DIRECT_PORT_MAX
    ))
}

fn is_local_direct_addr(addr: &SocketAddr) -> bool {
    addr.ip().is_loopback()
        && (omt_common::models::DEFAULT_DIRECT_PORT..=omt_common::models::DEFAULT_DIRECT_PORT_MAX)
            .contains(&addr.port())
}

async fn start_direct(
    binary: &Path,
    dir: &Path,
    pubkey: &str,
) -> Result<(crate::omtn_profiles::DirectDevice, Option<u32>), String> {
    let key_file = dir.join("viewers.pub");
    let record = dir.join("endpoint.json");
    if let Some(process) = MANAGED.lock().unwrap().as_ref() {
        crate::agent::write_bytes_0600(&key_file, format!("{pubkey}\n").as_bytes())?;
        return Ok((process.endpoint.clone(), None));
    }
    // If an omtc direct listener is already running on localhost (4222..=4242),
    // reuse it directly instead of failing with "port already in use".
    if let Ok(Some(probed_addr)) = crate::omtn_direct::probe_direct_device_port("127.0.0.1").await {
        if let Err(error) = ensure_authorized_key_in_ssh_authorized_keys(pubkey) {
            tracing::warn!(%error, "could not add app key to ~/.ssh/authorized_keys for existing local omtc");
        }
        let fingerprint = probe_local_omtc_identity(binary).await.unwrap_or_default();
        let endpoint = crate::omtn_profiles::DirectDevice {
            address: probed_addr,
            fingerprint,
            tailscale: None,
        };
        endpoint.validate()?;
        return Ok((endpoint, None));
    }
    let address = find_free_local_port()?;
    let address_str = address.to_string();
    crate::agent::write_bytes_0600(&key_file, format!("{pubkey}\n").as_bytes())?;
    let help = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(binary)
            .args(["help", "start"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "omtc version check timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if !help.status.success()
        || !String::from_utf8_lossy(&help.stdout).contains("--authorized-keys")
    {
        return Err("this omtc version needs an upgrade before it can add this computer".into());
    }
    let mut command = tokio::process::Command::new(binary);
    command
        .args([
            "start",
            "--direct",
            "--listen",
            &address_str,
            "--authorized-keys",
        ])
        .arg(&key_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "info");
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let pid = child
        .id()
        .ok_or("omtc exited before opening its listener")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("could not read omtc startup output")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("could not read omtc startup errors")?;
    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stderr_lines = BufReader::new(stderr).lines();
    let fingerprint = tokio::time::timeout(Duration::from_secs(12), async {
        let mut reason = String::from("omtc did not open its direct listener");
        let (mut stdout_open, mut stderr_open) = (true, true);
        while stdout_open || stderr_open {
            let line = tokio::select! {
                line = stdout_lines.next_line(), if stdout_open => {
                    match line.map_err(|error| error.to_string())? {
                        Some(line) => line,
                        None => { stdout_open = false; continue; }
                    }
                }
                line = stderr_lines.next_line(), if stderr_open => {
                    match line.map_err(|error| error.to_string())? {
                        Some(line) => line,
                        None => { stderr_open = false; continue; }
                    }
                }
            };
            if let Some(value) = start_fingerprint(&line) {
                return Ok(value.to_string());
            }
            if line.contains("omtc start:") || line.contains("Transport already") {
                reason = line;
            }
        }
        Err(reason)
    })
    .await
    .map_err(|_| "omtc startup timed out".to_string())??;

    let endpoint = crate::omtn_profiles::DirectDevice {
        address,
        fingerprint,
        tailscale: None,
    };
    endpoint.validate()?;
    let record_bytes = serde_json::to_vec(&endpoint).map_err(|error| error.to_string())?;
    crate::agent::write_bytes_0600(&record, &record_bytes)?;
    let (stop, cancelled) = tokio::sync::oneshot::channel();
    *MANAGED.lock().unwrap() = Some(Managed {
        pid,
        endpoint: endpoint.clone(),
        stop,
    });
    tauri::async_runtime::spawn(async move {
        let process = async {
            tokio::select! {
                status = child.wait() => status,
                result = cancelled => {
                    if result.is_ok() {
                        child.kill().await?;
                    }
                    child.wait().await
                }
            }
        };
        let drain_stdout = async { while let Ok(Some(_)) = stdout_lines.next_line().await {} };
        let drain_stderr = async { while let Ok(Some(_)) = stderr_lines.next_line().await {} };
        let (status, _, _) = tokio::join!(process, drain_stdout, drain_stderr);
        let mut managed = MANAGED.lock().unwrap();
        if managed.as_ref().is_some_and(|process| process.pid == pid) {
            managed.take();
        }
        tracing::info!(?status, "local omtc stopped");
    });
    Ok((endpoint, Some(pid)))
}

#[tauri::command]
pub async fn local_omtc_add(
    window: tauri::WebviewWindow,
    install: bool,
) -> Result<crate::ProfileView, String> {
    if !local_omtc_window_allowed(window.label()) || cfg!(feature = "app-store") {
        return Err("local omtc setup is unavailable in this window or build".into());
    }
    let app = window.app_handle();
    let dir = state_dir()?;
    let binary = find_omtc(&dir);
    if binary.is_none() && !install {
        return Err("omtc is not installed".into());
    }
    let confirmation = crate::confirm_store().prepare_forced(
        crate::omtn_confirm::ConfirmRequest {
            kind: "local-omtc-setup".into(),
            title: if binary.is_none() {
                "nc_local_omtc_install"
            } else {
                "nc_local_omtc_add"
            }
            .into(),
            message: "nc_local_omtc_message".into(),
            fields: vec![],
        },
        serde_json::Value::Null,
    )?;
    let receiver = crate::confirm_store().attach_waiter(&confirmation)?;
    crate::set_active_confirm_token(Some(confirmation.clone()));
    crate::open_sensitive_confirm_window(app, &confirmation)?;
    crate::wait_for_confirm_decision(app, receiver, "local device setup declined").await?;

    let _setup = SETUP.lock().await;
    let binary = match find_omtc(&dir) {
        Some(binary) => binary,
        None if install => {
            let destination = dir.join(executable_name());
            tokio::task::spawn_blocking(move || install_omtc(&destination))
                .await
                .map_err(|error| error.to_string())??
        }
        None => return Err("omtc is not installed".into()),
    };
    let state = app.state::<crate::ProfilesState>();
    let registry = state.snapshot();
    if state.pending_account.lock().unwrap().is_some() {
        return Err("finish or close the current profile sign-in first".into());
    }
    let existing = crate::omtn_profiles::active_profiles(&registry)
        .into_iter()
        .find(|p| {
            p.direct_device
                .as_ref()
                .is_some_and(|device| is_local_direct_addr(&device.address))
        });
    let (id, storage_mode) = existing
        .map(|profile| {
            (
                profile.id.clone(),
                if profile.storage_mode.is_legacy() {
                    "default_legacy"
                } else {
                    "webview_partition"
                },
            )
        })
        .unwrap_or_else(|| crate::allocate_profile_id(&registry));
    let key = crate::identity::local_device_key(&app.state(), &id)?;
    let (endpoint, started) = start_direct(&binary, &dir, &key).await?;
    if let Some(existing) = existing {
        let same_or_tofu = existing.direct_device.as_ref().is_some_and(|cur| {
            cur.address == endpoint.address
                && (cur.fingerprint.is_empty()
                    || endpoint.fingerprint.is_empty()
                    || cur.fingerprint == endpoint.fingerprint)
        });
        if !same_or_tofu {
            rollback_start(&dir, started);
            return Err(
                "the local omtc identity changed; add it again after verifying its fingerprint"
                    .into(),
            );
        }
        return Ok(crate::profile_view(existing, &registry));
    }
    let name =
        crate::omtn_device_name::device_display_name().unwrap_or_else(|| "Local computer".into());
    if let Err(error) = crate::apply_confirmed_profile_create(
        app,
        &serde_json::json!({
            "profile_id": id, "name": name, "storage_mode": storage_mode, "direct_device": endpoint
        }),
    ) {
        rollback_start(&dir, started);
        return Err(error);
    }
    let registry = state.snapshot();
    let profile = crate::omtn_profiles::find_profile(&registry, &id)
        .ok_or("local profile was not created")?;
    Ok(crate::profile_view(profile, &registry))
}

pub(crate) fn resume(app: &tauri::AppHandle) {
    if cfg!(feature = "app-store") {
        return;
    }
    let Ok(dir) = state_dir() else { return };
    if !dir.join("endpoint.json").is_file() {
        return;
    }
    let Some(binary) = find_omtc(&dir) else {
        return;
    };
    let registry = app.state::<crate::ProfilesState>().snapshot();
    let profile = crate::omtn_profiles::active_profiles(&registry)
        .into_iter()
        .find(|p| {
            p.direct_device
                .as_ref()
                .is_some_and(|endpoint| is_local_direct_addr(&endpoint.address))
        });
    let Some(profile) = profile else { return };
    let Ok(key) = crate::identity::local_device_key(&app.state(), &profile.id) else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let _setup = SETUP.lock().await;
        if let Err(error) = start_direct(&binary, &dir, &key).await {
            tracing::warn!(%error, "could not resume local omtc");
        }
    });
}

fn install_omtc(destination: &Path) -> Result<PathBuf, String> {
    use std::io::{Read, Write};
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-amd64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-amd64",
        ("windows", "aarch64") => "windows-arm64",
        ("windows", "x86_64") => "windows-amd64",
        _ => return Err("no omtc release for this platform".into()),
    };
    let catalog =
        crate::shell_config::omtn_update_catalog_url_from_value(&crate::read_config()).to_owned();
    let bytes = crate::installer::fetch_verified_omtc(&catalog, platform)?;
    const MAX_BINARY: u64 = 128 * 1024 * 1024;
    let dir = destination
        .parent()
        .ok_or("no omtc installation directory")?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|error| error.to_string())?;
    let count = std::io::copy(
        &mut flate2::read::GzDecoder::new(bytes.as_slice()).take(MAX_BINARY + 1),
        &mut tmp,
    )
    .map_err(|error| error.to_string())?;
    if count == 0 || count > MAX_BINARY {
        return Err("invalid omtc executable size".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
    }
    tmp.flush().map_err(|error| error.to_string())?;
    tmp.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    tmp.persist_noclobber(destination)
        .map_err(|error| error.to_string())?;
    Ok(destination.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_identity_sha256_from_omtc_tofu_yaml() {
        let yaml = "\
# listening on [::]:4222
omt_direct:
  name: demo-desktop
  addresses:
    - 127.0.0.1:4222
  tofu_fingerprint: 0011223344556677
  identity_sha256: SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8
";
        assert_eq!(
            parse_tofu_identity_sha256(yaml).as_deref(),
            Some("SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8")
        );
        assert_eq!(parse_tofu_identity_sha256("identity_sha256: bad"), None);
    }

    #[test]
    fn ensure_authorized_key_in_file_appends_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let ak = dir.path().join(".ssh").join("authorized_keys");
        let k1 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA first";
        let k2 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB second";
        ensure_authorized_key_in_file(&ak, k1).unwrap();
        ensure_authorized_key_in_file(&ak, k1).unwrap();
        ensure_authorized_key_in_file(&ak, k2).unwrap();
        let content = std::fs::read_to_string(&ak).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines, vec![k1, k2]);
    }
}

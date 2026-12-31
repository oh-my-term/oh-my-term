use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroize;

type Viewer = mpsc::Sender<TerminalMessage>;

const CLAUDE_MACOS_KEYCHAIN_CONFLICT: &str = "claude_macos_keychain_conflict";
const CLAUDE_MACOS_KEYCHAIN_LOCKED: &str = "claude_macos_keychain_locked";

enum ClearKeychainError {
    Locked,
    Failed,
}

enum UnlockKeychainError {
    WrongPassword,
    Failed,
}

enum LoginRunError {
    Failed,
    KeychainLocked,
    KeychainFailed,
    KeychainWrongPassword,
    KeychainUnlockFailed,
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use std::ffi::{CString, c_char, c_void};
    use zeroize::Zeroize;

    const ERR_SEC_SUCCESS: i32 = 0;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainOpen(path_name: *const c_char, keychain: *mut *mut c_void) -> i32;
        fn SecKeychainUnlock(
            keychain: *mut c_void,
            password_length: u32,
            password: *const c_void,
            use_password: u8,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub(super) fn unlock(
        keychain_path: Option<&str>,
        mut password: String,
    ) -> Result<(), super::UnlockKeychainError> {
        let result = (|| {
            let pass_len = u32::try_from(password.len())
                .map_err(|_| super::UnlockKeychainError::Failed)?;
            let mut kc: *mut c_void = std::ptr::null_mut();
            if let Some(path) = keychain_path
                && let Ok(c_path) = CString::new(path)
            {
                let open_status = unsafe { SecKeychainOpen(c_path.as_ptr(), &mut kc) };
                if open_status != ERR_SEC_SUCCESS {
                    kc = std::ptr::null_mut();
                }
            }
            let status = unsafe {
                SecKeychainUnlock(kc, pass_len, password.as_ptr().cast::<c_void>(), 1)
            };
            if !kc.is_null() {
                unsafe { CFRelease(kc.cast::<c_void>()) };
            }
            match status {
                ERR_SEC_SUCCESS => Ok(()),
                ERR_SEC_AUTH_FAILED => {
                    tracing::warn!(
                        status,
                        keychain_path = ?keychain_path,
                        "macOS SecKeychainUnlock rejected password (errSecAuthFailed)"
                    );
                    Err(super::UnlockKeychainError::WrongPassword)
                }
                _ => {
                    tracing::warn!(
                        status,
                        keychain_path = ?keychain_path,
                        "macOS SecKeychainUnlock failed with OSStatus"
                    );
                    Err(super::UnlockKeychainError::Failed)
                }
            }
        })();
        password.zeroize();
        result
    }
}

fn parse_security_keychain_path(output: &str) -> Option<String> {
    let line = output
        .lines()
        .find(|line| line.trim_start().starts_with("keychain:"))?;
    let first_quote = line.find('"')?;
    let rest = &line[first_quote + 1..];
    let second_quote = rest.find('"')?;
    let path = rest[..second_quote].trim();
    (!path.is_empty()).then(|| path.to_string())
}

fn default_login_keychain_path(extra_env: &HashMap<String, String>) -> Option<String> {
    let home = extra_env
        .get("HOME")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Keychains")
            .join("login.keychain-db")
            .to_string_lossy()
            .into_owned(),
    )
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_security_mdat_unix_secs(output: &str) -> Option<i64> {
    let line = output
        .lines()
        .find(|line| line.contains("\"mdat\"") && line.contains("<timedate>"))?;
    let bytes = line.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != b'"' || start + 16 > bytes.len() {
            continue;
        }
        let stamp = &bytes[start + 1..start + 15];
        if bytes[start + 15] != b'Z' || !stamp.iter().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let text = std::str::from_utf8(stamp).ok()?;
        let year: i64 = text[0..4].parse().ok()?;
        let month: u32 = text[4..6].parse().ok()?;
        let day: u32 = text[6..8].parse().ok()?;
        let hour: i64 = text[8..10].parse().ok()?;
        let min: i64 = text[10..12].parse().ok()?;
        let sec: i64 = text[12..14].parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour >= 24 || min >= 60 || sec > 60 {
            continue;
        }
        return Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec);
    }
    None
}

fn claude_credentials_location(extra_env: &HashMap<String, String>) -> Option<(PathBuf, String)> {
    let custom_dir = extra_env
        .get("CLAUDE_CONFIG_DIR")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("CLAUDE_CONFIG_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    if let Some(dir) = custom_dir {
        let digest = omt_common::crypto::sha256_hex(dir.as_bytes());
        let service = format!("Claude Code-credentials-{}", &digest[..8]);
        return Some((PathBuf::from(dir).join(".credentials.json"), service));
    }
    let home = extra_env
        .get("HOME")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
    Some((
        PathBuf::from(home).join(".claude").join(".credentials.json"),
        "Claude Code-credentials".to_string(),
    ))
}

fn credentials_file_status(path: &Path, now_ms: i64) -> Option<(i64, bool)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_secs = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let oauth = parsed.get("claudeAiOauth")?.as_object()?;
    let has_access = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_refresh = oauth
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let unexpired = has_access
        && oauth
            .get("expiresAt")
            .and_then(Value::as_i64)
            .is_some_and(|exp| exp > now_ms);
    if !unexpired && !has_refresh {
        return None;
    }
    Some((mtime_secs, unexpired))
}

pub(super) struct Request {
    viewer: Viewer,
    resume_key: String,
    action: String,
    reply: String,
}

pub(super) fn login_command(agent: &str) -> Option<(&'static str, &'static [&'static str])> {
    match agent {
        "codex" => Some(("codex", &["login", "--device-auth"])),
        "claude" => Some(("claude", &["auth", "login"])),
        "antigravity" => Some(("agy", &["acp", "--login"])),
        "pi" => Some(("pi-acp", &["--terminal-login"])),
        "opencode" => Some(("opencode", &["auth", "login"])),
        "qoder" => Some(("qodercli", &["login"])),
        _ => None,
    }
}

fn configure_login_path(command: &mut Command, bin: &str, cwd: &Path, path: &std::ffi::OsStr) {
    let program = command.as_std().get_program().to_owned();
    let effective = crate::acp_registry::effective_agent_path_for_program(Path::new(&program), path);
    command.env("PATH", effective);
    if bin == "pi-acp" {
        // OpenMA resolves project dependencies relative to the process directory.
        command.current_dir(cwd);
        crate::acp_registry::configure_pi_sdk(command.as_std_mut(), cwd);
    }
}

#[cfg(all(test, unix))]
#[test]
fn pi_login_uses_global_sdk_unless_project_has_one() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let package = "node_modules/@earendil-works/pi-coding-agent";
    let sdk = root.path().join("lib").join(package);
    let cli = sdk.join("dist/bundle/cli.js");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(sdk.join("package.json"), "{}").unwrap();
    std::fs::write(&cli, "").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&cli, root.path().join("pi")).unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let login = || {
        let mut command = Command::new("openma-pi-acp");
        configure_login_path(&mut command, login_command("pi").unwrap().0, &cwd, root.path().as_os_str());
        assert_eq!(command.as_std().get_current_dir(), Some(cwd.as_path()));
        command.as_std().get_envs()
            .find(|(k, _)| *k == "PI_ACP_PI_PACKAGE_DIR")
            .and_then(|(_, v)| v.map(PathBuf::from))
    };
    if std::env::var_os("PI_ACP_PI_PACKAGE_DIR").is_none() {
        assert_eq!(login(), Some(sdk.canonicalize().unwrap()));
    }
    let local = cwd.join(package);
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("package.json"), "{}").unwrap();
    assert_eq!(login(), None);
}

// Login messages must never reach the session transcript, snapshots or other viewers.
async fn send(viewer: &Viewer, sid: &str, state: &str, text: &str) -> Result<(), ()> {
    let wire = AcpWireEvent::new(0, json!({"type":"agent_login","state":state,"text":text}));
    viewer
        .send(TerminalMessage {
            msg_type: "output".into(),
            session_id: sid.into(),
            data: BASE64.encode(wire.encode()),
            ..Default::default()
        })
        .await
        .map_err(|_| ())
}

async fn interact(
    mut child: Child,
    opencode: bool,
    sid: &str,
    viewer: &mut Viewer,
    resume_key: &str,
    rx: &mut mpsc::Receiver<Request>,
) -> Result<bool, ()> {
    let mut out = child.stdout.take().ok_or(())?;
    let mut err = child.stderr.take().ok_or(())?;
    let mut input = child.stdin.take().ok_or(())?;
    let (mut a, mut b) = ([0; 2048], [0; 2048]);
    let (mut stdout, mut stderr) = (true, true);
    let mut total = 0;
    let resumable = resume_key.len() == 64 && resume_key.bytes().all(|c| c.is_ascii_hexdigit());
    let mut output = String::new();
    loop {
        let bytes = tokio::select! {
            _ = viewer.closed(), if !resumable => return Ok(false),
            req = rx.recv() => {
                let Some(req) = req else { return Ok(false) };
                if req.action == "resume" && resumable && req.resume_key == resume_key {
                    *viewer = req.viewer;
                    let _ = send(viewer, sid, "resumed", &output).await;
                    continue;
                }
                if !viewer.same_channel(&req.viewer)
                    || matches!(
                        req.action.as_str(),
                        "start" | "resume" | "retry" | "clear_keychain" | "unlock_keychain"
                    )
                {
                    let _ = send(&req.viewer,sid,"busy","").await;
                    continue;
                }
                if req.action == "cancel" {return Ok(false)}
                if opencode && req.action == "choose" {
                    if let Ok(index @ 0..=32) = req.reply.parse::<usize>() {
                        output.clear();
                        for _ in 0..index {
                            input.write_all(b"\x1b[B").await.map_err(|_| ())?;
                        }
                        input.write_all(b"\r").await.map_err(|_| ())?;
                    }
                    continue;
                }
                if req.action=="reply" && req.reply.len() <= 4096 && !req.reply.contains(['\r','\n','\0']) {
                    output.clear();
                    input.write_all(req.reply.as_bytes()).await.map_err(|_| ())?;
                    input.write_all(if opencode { b"\r" } else { b"\n" }).await.map_err(|_| ())?;
                }
                continue;
            }
            n = out.read(&mut a), if stdout => {
                let n=n.map_err(|_| ())?;
                stdout=n>0;
                &a[..n]
            }
            n = err.read(&mut b), if stderr => {
                let n=n.map_err(|_| ())?;
                stderr=n>0;
                &b[..n]
            }
            status = child.wait(), if !stdout && !stderr => return status.map_err(|_| ())?.success().then_some(true).ok_or(()),
        };
        if bytes.is_empty() {
            continue;
        }
        total += bytes.len();
        if total > 65536 {
            return Err(());
        }
        let text = String::from_utf8_lossy(bytes);
        if resumable {
            output.push_str(&text);
        }
        if send(viewer, sid, "output", &text).await.is_err() && !resumable {
            return Err(());
        }
    }
}

impl AcpSession {
    fn keychain_security_bin(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(path) = self
            .test_descriptor
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.env.get("TEST_KEYCHAIN_CLI"))
        {
            return Some(PathBuf::from(path));
        }
        #[cfg(target_os = "macos")]
        {
            return Some(PathBuf::from("/usr/bin/security"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    async fn detect_claude_macos_keychain_conflict(&self) -> bool {
        if self.agent_id != "claude" {
            return false;
        }
        let Some(security_bin) = self.keychain_security_bin() else {
            return false;
        };
        let Some((cred_path, service)) = claude_credentials_location(&self.extra_env) else {
            return false;
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let Some((cred_mtime_secs, file_unexpired)) = credentials_file_status(&cred_path, now_ms)
        else {
            return false;
        };
        // Metadata-only lookup (never pass `-w`): never reads secrets or prompts macOS ACL.
        let mut cmd = Command::new(security_bin);
        cmd.args(["find-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(5), cmd.output()).await
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let keychain_mdat = parse_security_mdat_unix_secs(&stdout);
        file_unexpired || keychain_mdat.is_none_or(|mdat| cred_mtime_secs > mdat)
    }

    async fn clear_claude_macos_keychain(&self) -> Result<(), ClearKeychainError> {
        let Some(security_bin) = self.keychain_security_bin() else {
            return Err(ClearKeychainError::Failed);
        };
        let Some((_, service)) = claude_credentials_location(&self.extra_env) else {
            return Err(ClearKeychainError::Failed);
        };
        let mut deleted_any = false;
        for _ in 0..5 {
            let mut cmd = Command::new(&security_bin);
            cmd.args(["delete-generic-password", "-s", &service])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
                .await
                .map_err(|_| ClearKeychainError::Failed)?
                .map_err(|_| ClearKeychainError::Failed)?;
            if output.status.success() {
                deleted_any = true;
                continue;
            }
            match output.status.code() {
                // errSecItemNotFound: already cleared.
                Some(44) => return Ok(()),
                // errSecInteractionNotAllowed: Keychain is locked.
                Some(36) => return Err(ClearKeychainError::Locked),
                _ if deleted_any => return Ok(()),
                _ => return Err(ClearKeychainError::Failed),
            }
        }
        Ok(())
    }

    async fn detect_claude_macos_keychain_locked(&self) -> bool {
        if self.agent_id != "claude" {
            return false;
        }
        let Some(security_bin) = self.keychain_security_bin() else {
            return false;
        };
        let Some((_, service)) = claude_credentials_location(&self.extra_env) else {
            return false;
        };
        // Metadata-only lookup (never pass `-w`): confirms a Claude Code login
        // entry actually exists in macOS Keychain before checking lock state.
        let mut find_cmd = Command::new(&security_bin);
        find_cmd
            .args(["find-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(Ok(find_out)) =
            tokio::time::timeout(Duration::from_secs(5), find_cmd.output()).await
        else {
            return false;
        };
        if !find_out.status.success() {
            return false;
        }
        let find_stdout = String::from_utf8_lossy(&find_out.stdout);
        let Some(kc_path) = parse_security_keychain_path(&find_stdout)
            .or_else(|| default_login_keychain_path(&self.extra_env))
        else {
            return false;
        };
        let mut info_cmd = Command::new(&security_bin);
        info_cmd
            .args(["show-keychain-info", &kc_path])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let Ok(Ok(info_out)) =
            tokio::time::timeout(Duration::from_secs(5), info_cmd.output()).await
        else {
            return false;
        };
        if info_out.status.success() {
            return false;
        }
        if info_out.status.code() == Some(36) {
            return true;
        }
        let stderr = String::from_utf8_lossy(&info_out.stderr);
        stderr
            .to_ascii_lowercase()
            .contains("user interaction is not allowed")
    }

    async fn unlock_claude_macos_keychain(
        &self,
        mut password: String,
    ) -> Result<(), UnlockKeychainError> {
        if password.is_empty() || password.len() > 4096 || password.contains('\0') {
            password.zeroize();
            return Err(UnlockKeychainError::Failed);
        }
        let kc_path = {
            let mut resolved = None;
            if let Some(security_bin) = self.keychain_security_bin()
                && let Some((_, service)) = claude_credentials_location(&self.extra_env)
            {
                let mut find_cmd = Command::new(&security_bin);
                find_cmd
                    .args(["find-generic-password", "-s", &service])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                if let Ok(Ok(out)) =
                    tokio::time::timeout(Duration::from_secs(5), find_cmd.output()).await
                    && out.status.success()
                {
                    resolved =
                        parse_security_keychain_path(&String::from_utf8_lossy(&out.stdout));
                }
            }
            resolved.or_else(|| default_login_keychain_path(&self.extra_env))
        };

        #[cfg(test)]
        let test_keychain_cli = self
            .test_descriptor
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.env.get("TEST_KEYCHAIN_CLI"))
            .cloned();
        #[cfg(test)]
        if let Some(path) = test_keychain_cli {
            let mut cmd = Command::new(path);
            cmd.arg("unlock-keychain-stdin");
            if let Some(kc) = kc_path.as_deref() {
                cmd.arg(kc);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(_) => {
                    password.zeroize();
                    return Err(UnlockKeychainError::Failed);
                }
            };
            if let Some(mut stdin) = child.stdin.take() {
                let write_res = stdin.write_all(password.as_bytes()).await;
                let _ = stdin.shutdown().await;
                password.zeroize();
                if write_res.is_err() {
                    return Err(UnlockKeychainError::Failed);
                }
            } else {
                password.zeroize();
                return Err(UnlockKeychainError::Failed);
            }
            let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .map_err(|_| UnlockKeychainError::Failed)?
                .map_err(|_| UnlockKeychainError::Failed)?;
            return if status.success() {
                Ok(())
            } else if status.code() == Some(51) {
                Err(UnlockKeychainError::WrongPassword)
            } else {
                Err(UnlockKeychainError::Failed)
            };
        }

        #[cfg(target_os = "macos")]
        {
            return tokio::task::spawn_blocking(move || {
                macos_keychain::unlock(kc_path.as_deref(), password)
            })
            .await
            .map_err(|_| UnlockKeychainError::Failed)?;
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = kc_path;
            password.zeroize();
            Err(UnlockKeychainError::Failed)
        }
    }

    pub(super) async fn login_request(
        self: &Arc<Self>,
        viewer: &Viewer,
        action: String,
        reply: String,
        resume_key: String,
    ) {
        let req = Request {
            viewer: viewer.clone(),
            resume_key,
            action,
            reply,
        };
        let pending = self.login.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(tx) = pending {
            if tx.try_send(req).is_ok() {
                return;
            }
        } else if login_command(&self.agent_id).is_some()
            && (req.action == "start"
                || (self.agent_id == "claude"
                    && matches!(
                        req.action.as_str(),
                        "retry" | "clear_keychain" | "unlock_keychain"
                    )))
        {
            let target = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let provider_ok = st.provider_id.is_none() || self.agent_id == "qoder";
                let idle_ok = matches!(st.agent_state.as_str(), "idle" | "sleeping")
                    && !st.provider_switching
                    && !st.turn_active
                    && !st.resuming
                    && provider_ok
                    && st.queued_prompts.is_empty();
                if idle_ok {
                    match st.acp_session_id.clone() {
                        Some(id) if st.supports_load_session => {
                            // Pi and Qoder announce a session ID before any turn is
                            // persisted. Only a complete, turn-free history is safe
                            // to reopen with session/new.
                            let fresh_turn_free = matches!(self.agent_id.as_str(), "pi" | "qoder")
                                && st.history.front().is_some_and(|(ev, _)| ev.seq == 1)
                                && !st.history.iter().any(|(ev, _)| {
                                    ev.event["type"] == "user_message"
                                        || ev.event["type"] == "turn_done"
                                        || ev.event["turn_id"]
                                            .as_str()
                                            .is_some_and(|id| !id.is_empty())
                                });
                            Some((st.child_gen, (!fresh_turn_free).then_some((id, false))))
                        }
                        None => Some((st.child_gen, None)),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            if let Some((generation, resume)) = target {
                if self
                    .login_flow("", generation, resume, Some(req))
                    .await
                {
                    self.set_agent_state("idle");
                    self.drain_next_queued_prompt();
                }
                return;
            }
        }
        let _ = send(viewer, &self.id, "unavailable", "").await;
    }

    pub(super) async fn await_login(
        self: &Arc<Self>,
        issue: &str,
        expected_gen: u64,
        resume: Option<(String, bool)>,
    ) -> bool {
        self.login_flow(issue, expected_gen, resume, None).await
    }

    async fn login_flow(
        self: &Arc<Self>,
        issue: &str,
        mut expected_gen: u64,
        resume: Option<(String, bool)>,
        initial: Option<Request>,
    ) -> bool {
        let manual = initial.is_some();
        let Some((bin, args)) = login_command(&self.agent_id) else {
            return false;
        };
        let loading_history = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .acp_session_id
            .is_none()
            && resume.is_some();
        let (tx, mut rx) = mpsc::channel::<Request>(8);
        let cwd = self.current_cwd();
        let effective_issue = if !manual && self.detect_claude_macos_keychain_conflict().await {
            CLAUDE_MACOS_KEYCHAIN_CONFLICT
        } else if !manual && self.detect_claude_macos_keychain_locked().await {
            CLAUDE_MACOS_KEYCHAIN_LOCKED
        } else {
            issue
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != expected_gen || st.explicit_kill || !st.running || st.turn_active {
                return false;
            }
            let mut login = self.login.lock().unwrap_or_else(|e| e.into_inner());
            if login.is_some() {
                return false;
            }
            if initial.is_some_and(|request| tx.try_send(request).is_err()) {
                return false;
            }
            *login = Some(tx);
            if manual {
                st.agent_state = "starting".into();
                st.emit_event(json!({"type":"agent_status","state":"starting"}));
            } else {
                let prev_state = st.agent_state.clone();
                st.agent_state = "error".into();
                if prev_state != "error" {
                    st.emit_event(json!({"type":"agent_status","state":"error"}));
                }
                st.emit_event(json!({"type":"turn_error","auth_issue":effective_issue,"inline_login":true,"login_resume":true,"message":"Sign-in required"}));
            }
        }
        if !manual {
            let _ = self.persist_to_disk();
            self.notify_catalog();
        }
        // No login process until the user explicitly asks for it.
        while let Some(req) = rx.recv().await {
            let external = matches!(self.agent_id.as_str(), "claude" | "qoder") && req.action == "retry";
            let clear_keychain = self.agent_id == "claude" && req.action == "clear_keychain";
            let unlock_keychain = self.agent_id == "claude" && req.action == "unlock_keychain";
            if !external && !clear_keychain && !unlock_keychain && req.action != "start" {
                if req.action == "resume" {
                    let _ = send(&req.viewer, &self.id, "unavailable", "").await;
                }
                continue;
            }
            if !manual {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.child_gen == expected_gen && !st.explicit_kill && st.running {
                    st.agent_state = "starting".into();
                    st.emit_event(json!({"type":"agent_status","state":"starting"}));
                }
                drop(st);
                self.notify_catalog();
            }
            let mut viewer = req.viewer;
            let mut reply = req.reply;
            let run = async {
                // Explicit retry after signing in outside OMT. Reopen the
                // adapter to reload credentials; never request the token.
                if external {
                    reply.zeroize();
                    return Ok::<bool, LoginRunError>(true);
                }
                if clear_keychain {
                    reply.zeroize();
                    send(&viewer, &self.id, "restarting", "")
                        .await
                        .map_err(|_| LoginRunError::Failed)?;
                    self.clear_claude_macos_keychain().await.map_err(|err| match err {
                        ClearKeychainError::Locked => LoginRunError::KeychainLocked,
                        ClearKeychainError::Failed => LoginRunError::KeychainFailed,
                    })?;
                    return Ok(true);
                }
                if unlock_keychain {
                    send(&viewer, &self.id, "restarting", "")
                        .await
                        .map_err(|_| LoginRunError::Failed)?;
                    let secret = std::mem::take(&mut reply);
                    self.unlock_claude_macos_keychain(secret)
                        .await
                        .map_err(|err| match err {
                            UnlockKeychainError::WrongPassword => {
                                LoginRunError::KeychainWrongPassword
                            }
                            UnlockKeychainError::Failed => LoginRunError::KeychainUnlockFailed,
                        })?;
                    return Ok(true);
                }
                send(&viewer, &self.id, "starting", "")
                    .await
                    .map_err(|_| LoginRunError::Failed)?;
                #[cfg(test)]
                let test_cli = self
                    .test_descriptor
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|d| d.env.get("TEST_LOGIN_CLI").map(PathBuf::from));
                #[cfg(not(test))]
                let test_cli: Option<PathBuf> = None;
                let mut command = if let Some(path) = test_cli {
                    Command::new(path)
                } else if bin == "pi-acp" {
                    // Mirror built-in Pi discovery (preferring openma-pi-acp), including npx-only installs.
                    if let Some(path) = crate::acp_registry::find_executable("openma-pi-acp")
                        .or_else(|| crate::acp_registry::find_executable(bin))
                    {
                        Command::new(path)
                    } else {
                        let mut cmd = Command::new(
                            crate::acp_registry::find_executable("npx")
                                .ok_or(LoginRunError::Failed)?,
                        );
                        cmd.args(["-y", "@openma/pi-acp"]);
                        cmd
                    }
                } else {
                    let path = crate::acp_registry::find_executable(bin)
                        .or_else(|| {
                            (bin == "qodercli")
                                .then(|| crate::acp_registry::find_executable("qoder"))
                                .flatten()
                        })
                        .ok_or(LoginRunError::Failed)?;
                    Command::new(path)
                };
                command.args(args);
                if bin == "opencode" {
                    let id = reply.trim();
                    if id.is_empty()
                        || id.len() > 100
                        || !id.starts_with(|c: char| c.is_ascii_alphanumeric())
                        || !id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                    {
                        return Err(LoginRunError::Failed);
                    }
                    command.args(["--provider", id]);
                }
                crate::agent_proxy::apply(command.as_std_mut(), &self.agent_id);
                configure_login_path(&mut command, bin, Path::new(&cwd), &crate::acp_registry::effective_agent_path());
                // qodercli ignores BROWSER=false when deciding whether to auto-open a
                // local browser on macOS, but respects BROWSER=www-browser.
                let browser_env = if bin == "qodercli" { "www-browser" } else { "false" };
                let child = command
                    .env("NO_COLOR", "1")
                    .env("BROWSER", browser_env)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|_| LoginRunError::Failed)?;
                interact(child, bin == "opencode", &self.id, &mut viewer, &req.resume_key, &mut rx)
                    .await
                    .map_err(|_| LoginRunError::Failed)
            };
            match tokio::time::timeout(Duration::from_secs(600), run).await {
                Ok(Ok(true)) => (),
                result => {
                    let status = match result {
                        Ok(Ok(false)) => "cancelled",
                        Ok(Err(LoginRunError::KeychainLocked)) => "keychain_locked",
                        Ok(Err(LoginRunError::KeychainFailed)) => "keychain_failed",
                        Ok(Err(LoginRunError::KeychainWrongPassword)) => "keychain_wrong_password",
                        Ok(Err(LoginRunError::KeychainUnlockFailed)) => "keychain_unlock_failed",
                        Err(_) => "timeout",
                        _ => "failed",
                    };
                    let _ = send(&viewer, &self.id, status, "").await;
                    if manual {
                        break;
                    }
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen == expected_gen && !st.explicit_kill && st.running {
                            st.agent_state = "error".into();
                            st.emit_event(json!({"type":"agent_status","state":"error"}));
                        }
                    }
                    self.notify_catalog();
                    continue;
                }
            }
            let _guard = self.resume_lock.lock().await;
            let (generation, lease) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.explicit_kill || !st.running || st.child_gen != expected_gen || st.turn_active
                {
                    break;
                }
                let lease = st.begin_respawn_child();
                (st.child_gen, lease)
            };
            // begin_respawn_child retires the old process. respawn_child_and_open
            // increments the generation again when it installs the replacement.
            expected_gen = generation.saturating_add(1);
            self.terminate_child_process(Some(generation)).await;
            if let Some((proxy, token)) = lease {
                proxy.revoke_token(&token)
            }
            let has_fork_parent = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fork_parent
                .is_some();
            let mode = match resume.clone() {
                Some((session_id, fork)) => RespawnOpenMode::ExternalSession {
                    session_id,
                    fork,
                    skip_post_fork_replay: has_fork_parent,
                },
                None => RespawnOpenMode::SwitchCwd {
                    prev_session_id: None,
                },
            };
            let _ = send(&viewer, &self.id, "restarting", "").await;
            match self.respawn_child_and_open(PathBuf::from(&cwd), mode).await {
                Ok((sid, _, events, ready)) => {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen != expected_gen || st.explicit_kill || !st.running {
                        break;
                    }
                    st.commit_cwd_live(cwd, sid, ready.clone());
                    st.emit_event(ready);
                    for event in events.into_iter().filter(|_| loading_history) {
                        st.emit_event(event);
                    }
                    st.emit_event(json!({
                        "type": "agent_status",
                        "state": "idle",
                    }));
                    drop(st);
                    self.login.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let _ = self.persist_to_disk();
                    self.notify_catalog();
                    return true;
                }
                Err(err) => {
                    if classify_startup_auth_issue(&self.agent_id, false, &err).is_none() {
                        let _ = send(&viewer, &self.id, "reopen_failed", "").await;
                        self.emit_event(json!({"type":"turn_error","message":err}));
                        self.finalize_exited(-1);
                        break;
                    }
                    let _ = send(&viewer, &self.id, "failed", "").await;
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen != expected_gen || st.explicit_kill {
                            break;
                        }
                        st.sleeping = false;
                        st.agent_state = "error".into();
                        st.emit_event(json!({"type":"agent_status","state":"error"}));
                    }
                    self.notify_catalog();
                }
            }
        }
        self.login.lock().unwrap_or_else(|e| e.into_inner()).take();
        if manual {
            let restored = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.running
                    && st.child_gen == expected_gen
                    && !st.explicit_kill
                    && st.agent_state == "starting"
                {
                    let next = if st.sleeping { "sleeping" } else { "idle" };
                    st.agent_state = next.into();
                    st.emit_event(json!({"type":"agent_status","state":next}));
                    !st.sleeping
                } else {
                    false
                }
            };
            if restored {
                self.drain_next_queued_prompt();
            }
        }
        false
    }
}

#[cfg(test)]
mod keychain_tests {
    use super::*;

    #[test]
    fn parse_security_keychain_path_extracts_quoted_path() {
        let sample = "keychain: \"/Users/demo/Library/Keychains/login.keychain-db\"\nversion: 512\n";
        assert_eq!(
            parse_security_keychain_path(sample).as_deref(),
            Some("/Users/demo/Library/Keychains/login.keychain-db")
        );
        assert_eq!(parse_security_keychain_path("no keychain line"), None);
    }

    #[test]
    fn parse_security_mdat_extracts_utc_seconds() {
        let sample = r#"keychain: "/Users/test/Library/Keychains/login.keychain-db"
attributes:
    "mdat"<timedate>=0x32303236313231303232313735355A00  "20261210221755Z\000"
    "svce"<blob>="Claude Code-credentials"
"#;
        // 2026-12-10T22:17:55Z
        assert_eq!(parse_security_mdat_unix_secs(sample), Some(1_796_941_075));
        assert_eq!(parse_security_mdat_unix_secs("no timestamp"), None);
    }

    #[test]
    fn claude_credentials_location_handles_default_and_custom_config_dir() {
        let mut env = HashMap::new();
        env.insert("HOME".into(), "/Users/tester".into());
        let (path, service) = claude_credentials_location(&env).unwrap();
        assert_eq!(path, PathBuf::from("/Users/tester/.claude/.credentials.json"));
        assert_eq!(service, "Claude Code-credentials");

        env.insert("CLAUDE_CONFIG_DIR".into(), "/tmp/custom-claude".into());
        let (custom_path, custom_service) = claude_credentials_location(&env).unwrap();
        assert_eq!(custom_path, PathBuf::from("/tmp/custom-claude/.credentials.json"));
        let expected_suffix = &omt_common::crypto::sha256_hex(b"/tmp/custom-claude")[..8];
        assert_eq!(custom_service, format!("Claude Code-credentials-{expected_suffix}"));
    }

    #[test]
    fn credentials_file_status_requires_usable_oauth_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"tok","refreshToken":"ref","expiresAt":2000000000000}}"#,
        )
        .unwrap();
        let (_, unexpired) = credentials_file_status(&path, 1_700_000_000_000).unwrap();
        assert!(unexpired);
        let (_, expired_but_refreshable) =
            credentials_file_status(&path, 2_100_000_000_000).unwrap();
        assert!(!expired_but_refreshable);

        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"tok","expiresAt":1000}}"#,
        )
        .unwrap();
        assert!(credentials_file_status(&path, 2_000).is_none());
    }
}

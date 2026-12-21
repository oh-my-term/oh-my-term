use super::*;

pub(super) fn safe_acp_attachment_sid(session_id: &str) -> String {
    let clean: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if clean.is_empty() {
        "session".to_string()
    } else {
        clean
    }
}

pub(super) fn read_uploaded_paste_image_b64(session_id: &str, path_str: &str) -> Option<String> {
    let paste_dir = omtc_lib::file_ops::verify_paste_drop_dir().ok()?;
    let canon_dir = std::fs::canonicalize(&paste_dir).ok()?;
    let candidate = Path::new(path_str);
    let file_name = candidate.file_name()?.to_str()?;
    let expected_prefix = format!("acp-{}-", safe_acp_attachment_sid(session_id));
    if !file_name.starts_with(&expected_prefix)
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name == "."
        || file_name == ".."
    {
        return None;
    }
    let canon_path = std::fs::canonicalize(candidate).ok()?;
    // Confine device-side image encoding strictly to direct child attachments
    // whose upload completed for THIS session inside the verified paste drop directory.
    if canon_path.parent() != Some(canon_dir.as_path()) {
        return None;
    }
    if !omtc_lib::file_ops::is_completed_paste_upload_for_session(session_id, &canon_path) {
        return None;
    }
    #[cfg(unix)]
    let file = {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{FromRawFd, OwnedFd};
        let dir_c = CString::new(paste_dir.as_os_str().as_bytes()).ok()?;
        let dir_raw = unsafe {
            libc::open(
                dir_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if dir_raw < 0 {
            return None;
        }
        let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_raw) };
        let name_c = CString::new(file_name.as_bytes()).ok()?;
        let file_raw = unsafe {
            libc::openat(
                std::os::unix::io::AsRawFd::as_raw_fd(&dir_fd),
                name_c.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if file_raw < 0 {
            return None;
        }
        unsafe { std::fs::File::from_raw_fd(file_raw) }
    };
    #[cfg(not(unix))]
    let file = std::fs::OpenOptions::new()
        .read(true)
        .open(canon_dir.join(file_name))
        .ok()?;
    let meta = file.metadata().ok()?;
    const MAX_RAW_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
    if !meta.is_file() || meta.len() > MAX_RAW_IMAGE_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    file.take(MAX_RAW_IMAGE_BYTES + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > MAX_RAW_IMAGE_BYTES {
        return None;
    }
    let encoded = BASE64.encode(&raw);
    (encoded.len() <= MAX_IMAGE_ATTACHMENT_B64_BYTES).then_some(encoded)
}

pub(super) fn persisted_session_path(store_dir: &Path, sid: &str) -> PathBuf {
    let safe: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    store_dir.join(format!("{safe}.json"))
}

#[cfg(unix)]
pub(super) fn open_cwd_dir_fd(resolved_cwd: &Path) -> Result<Arc<std::os::unix::io::OwnedFd>, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{FromRawFd, OwnedFd};
    let root_c = CString::new(resolved_cwd.as_os_str().as_bytes())
        .map_err(|_| "invalid working directory path".to_string())?;
    let fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!(
            "failed to pin working directory {}: {}",
            resolved_cwd.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

pub(super) fn build_acp_prompt_blocks(
    session_id: &str,
    text: &str,
    attachments: &[AcpPromptAttachment],
    prompt_caps: Option<&Value>,
) -> Vec<Value> {
    let supports_image = prompt_caps
        .and_then(|c| c.get("image"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut blocks = Vec::new();
    let mut text_parts = Vec::new();
    if !text.trim().is_empty() {
        text_parts.push(text.to_string());
    }
    for att in attachments {
        if att.kind == "image"
            && supports_image
            && let Some(mime) = att.mime_type.as_deref()
            && mime.starts_with("image/")
        {
            let b64_owned: Option<String> = match att.data_b64.as_deref() {
                Some(b64) if !b64.is_empty() && b64.len() <= MAX_IMAGE_ATTACHMENT_B64_BYTES => {
                    Some(b64.to_string())
                }
                _ => {
                    // Large mobile photos are uploaded via chunked file transfer
                    // (to stay under the 2 MiB WS frame limit) and encoded locally
                    // on the device for ACP image blocks, strictly confined to
                    // the current user's trusted paste upload directory.
                    att.path
                        .as_deref()
                        .and_then(|p| read_uploaded_paste_image_b64(session_id, p))
                }
            };
            if let Some(b64) = b64_owned {
                blocks.push(json!({
                    "type": "image",
                    "mimeType": mime,
                    "data": b64,
                }));
                if let Some(path) = att.path.as_deref().filter(|p| !p.trim().is_empty()) {
                    text_parts.push(format!("[Attached image: {path}]"));
                }
                continue;
            }
        }
        if let Some(path) = att.path.as_deref().filter(|p| !p.trim().is_empty()) {
            text_parts.push(format!("[Attached {}: {path}]", att.kind));
        } else if !att.name.trim().is_empty() {
            text_parts.push(format!("[Attached {}: {}]", att.kind, att.name));
        }
    }
    let combined = text_parts.join("\n");
    blocks.insert(0, json!({ "type": "text", "text": combined }));
    blocks
}

pub(super) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

pub(super) fn resolve_cwd(cwd: &str) -> Result<PathBuf, String> {
    let trimmed = cwd.trim();
    let raw = if trimmed.is_empty() {
        home_dir()
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| "cannot determine default working directory".to_string())?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else if trimmed == "~" {
        home_dir().unwrap_or_else(|| PathBuf::from(trimmed))
    } else {
        PathBuf::from(trimmed)
    };
    if !raw.is_dir() {
        return Err(format!("working directory does not exist: {}", raw.display()));
    }
    std::fs::canonicalize(&raw)
        .map_err(|e| format!("cannot canonicalize working directory {}: {e}", raw.display()))
}

#[cfg(unix)]
pub(super) fn open_confined_file_from_fd_unix(
    cwd_fd: &std::os::unix::io::OwnedFd,
    cwd_root: &Path,
    raw_path: &str,
    for_write: bool,
) -> Result<std::fs::File, (i64, String)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err((-32602, "invalid path".into()));
    }
    let req = Path::new(raw_path);
    let rel: PathBuf = if req.is_absolute() {
        req.strip_prefix(cwd_root)
            .map_err(|_| {
                (
                    -32000,
                    "access denied: path is outside session working directory".to_string(),
                )
            })?
            .to_path_buf()
    } else {
        req.to_path_buf()
    };

    let mut segments: Vec<CString> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let cs = CString::new(seg.as_bytes()).map_err(|_| (-32602, "invalid path".into()))?;
                segments.push(cs);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err((
                    -32000,
                    "access denied: path is outside session working directory".into(),
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err((-32602, "path points to directory root".into()));
    }

    let dup_fd = unsafe { libc::fcntl(cwd_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err((-32000, format!("dup cwd fd failed: {}", std::io::Error::last_os_error())));
    }
    let mut dir_fd = unsafe { OwnedFd::from_raw_fd(dup_fd) };

    let last_idx = segments.len() - 1;
    for seg in &segments[..last_idx] {
        let mut next = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 && for_write {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOENT) {
                let mk = unsafe { libc::mkdirat(dir_fd.as_raw_fd(), seg.as_ptr(), 0o755) };
                if mk < 0 {
                    let mk_err = std::io::Error::last_os_error();
                    if mk_err.raw_os_error() != Some(libc::EEXIST) {
                        return Err((-32000, format!("mkdirat failed: {mk_err}")));
                    }
                }
                next = unsafe {
                    libc::openat(
                        dir_fd.as_raw_fd(),
                        seg.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
            }
        }
        if next < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err((
                    -32000,
                    "access denied: symlink outside session working directory".into(),
                ));
            }
            return Err((-32000, format!("open directory failed: {err}")));
        }
        dir_fd = unsafe { OwnedFd::from_raw_fd(next) };
    }

    let leaf = &segments[last_idx];
    // Include O_NONBLOCK so opening a FIFO without a peer can never hang a worker thread.
    let flags = if for_write {
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK
    } else {
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK
    };
    let file_fd = unsafe { libc::openat(dir_fd.as_raw_fd(), leaf.as_ptr(), flags, 0o644) };
    if file_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err((
                -32000,
                "access denied: symlink refused inside session working directory".into(),
            ));
        }
        if err.raw_os_error() == Some(libc::ENXIO) {
            return Err((-32000, "path is not a regular file".into()));
        }
        return Err((-32000, format!("open failed: {err}")));
    }
    let file = unsafe { std::fs::File::from_raw_fd(file_fd) };
    let meta = file
        .metadata()
        .map_err(|e| (-32000, format!("stat failed: {e}")))?;
    if !meta.is_file() {
        return Err((-32000, "path is not a regular file".into()));
    }
    // Clear O_NONBLOCK once verified as a regular file.
    let cur_flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if cur_flags >= 0 {
        let _ = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, cur_flags & !libc::O_NONBLOCK) };
    }
    Ok(file)
}

#[cfg(unix)]
pub(super) fn handle_fs_read_confined_unix(
    cwd_fd: &std::os::unix::io::OwnedFd,
    cwd_root: &Path,
    params: &Value,
) -> Result<String, (i64, String)> {
    let path_str = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing path".to_string()))?;
    let file = open_confined_file_from_fd_unix(cwd_fd, cwd_root, path_str, false)?;
    read_bounded_text_file(file, params)
}

#[cfg(unix)]
pub(super) fn handle_fs_write_confined_unix(
    cwd_fd: &std::os::unix::io::OwnedFd,
    cwd_root: &Path,
    params: &Value,
) -> Result<(), (i64, String)> {
    use std::io::Write as _;
    let path_str = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing path".to_string()))?;
    let content = params
        .get("content")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing content".to_string()))?;
    if content.len() > MAX_FS_FILE_BYTES {
        return Err((-32000, "content exceeds 4 MiB ACP write limit".into()));
    }
    let mut file = open_confined_file_from_fd_unix(cwd_fd, cwd_root, path_str, true)?;
    file.write_all(content.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|e| (-32000, format!("write failed: {e}")))?;
    Ok(())
}

pub(super) fn read_bounded_text_file(file: std::fs::File, params: &Value) -> Result<String, (i64, String)> {
    let mut buf = Vec::new();
    file.take((MAX_FS_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| (-32000, format!("read failed: {e}")))?;
    if buf.len() > MAX_FS_FILE_BYTES {
        return Err((-32000, "file exceeds 4 MiB ACP read limit".into()));
    }
    let raw = String::from_utf8(buf).map_err(|_| (-32000, "file is not valid UTF-8".into()))?;
    let start_line = params.get("line").and_then(Value::as_u64);
    let limit = params.get("limit").and_then(Value::as_u64);
    if start_line.is_none() && limit.is_none() {
        return Ok(raw);
    }
    let skip = start_line.unwrap_or(1).saturating_sub(1) as usize;
    let lines: Vec<&str> = raw.lines().collect();
    let slice = if skip >= lines.len() {
        &[][..]
    } else if let Some(lim) = limit {
        let end = skip.saturating_add(lim as usize).min(lines.len());
        &lines[skip..end]
    } else {
        &lines[skip..]
    };
    Ok(slice.join("\n"))
}

#[cfg(not(unix))]
pub(super) fn resolve_confined_path(
    cwd_root: &Path,
    raw_path: &str,
    for_write: bool,
) -> Result<PathBuf, (i64, String)> {
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err((-32602, "invalid path".into()));
    }
    let req = Path::new(raw_path);
    let rel: PathBuf = if req.is_absolute() {
        req.strip_prefix(cwd_root)
            .map_err(|_| {
                (
                    -32000,
                    "access denied: path is outside session working directory".to_string(),
                )
            })?
            .to_path_buf()
    } else {
        req.to_path_buf()
    };
    let mut cur = cwd_root.to_path_buf();
    let mut has_segment = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                has_segment = true;
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err((
                                -32000,
                                "access denied: symlink refused inside session working directory"
                                    .into(),
                            ));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && for_write => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err((-32000, format!("path not found: {}", cur.display())));
                    }
                    Err(e) => return Err((-32000, format!("stat failed: {e}"))),
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err((
                    -32000,
                    "access denied: path is outside session working directory".into(),
                ));
            }
        }
    }
    if !has_segment {
        return Err((-32602, "path points to directory root".into()));
    }
    if !for_write {
        let canon = std::fs::canonicalize(&cur)
            .map_err(|e| (-32000, format!("canonicalize failed: {e}")))?;
        if !canon.starts_with(cwd_root) {
            return Err((
                -32000,
                "access denied: path is outside session working directory".into(),
            ));
        }
        return Ok(canon);
    }
    Ok(cur)
}

#[cfg(any(not(unix), test))]
#[allow(dead_code)]
pub(super) fn handle_fs_read_confined(cwd_root: &Path, params: &Value) -> Result<String, (i64, String)> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{FromRawFd, OwnedFd};
        let root_c = CString::new(cwd_root.as_os_str().as_bytes())
            .map_err(|_| (-32602, "invalid cwd".into()))?;
        let fd = unsafe {
            libc::open(
                root_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err((-32000, format!("open cwd failed: {}", std::io::Error::last_os_error())));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        handle_fs_read_confined_unix(&owned, cwd_root, params)
    }
    #[cfg(not(unix))]
    {
        let path_str = params
            .get("path")
            .and_then(Value::as_str)
            .ok_or((-32602, "missing path".to_string()))?;
        let full = resolve_confined_path(cwd_root, path_str, false)?;
        let f = std::fs::File::open(&full).map_err(|e| (-32000, format!("open failed: {e}")))?;
        let meta = f
            .metadata()
            .map_err(|e| (-32000, format!("stat failed: {e}")))?;
        if !meta.is_file() {
            return Err((-32000, "path is not a regular file".into()));
        }
        read_bounded_text_file(f, params)
    }
}

#[cfg(any(not(unix), test))]
#[allow(dead_code)]
pub(super) fn handle_fs_write_confined(cwd_root: &Path, params: &Value) -> Result<(), (i64, String)> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{FromRawFd, OwnedFd};
        let root_c = CString::new(cwd_root.as_os_str().as_bytes())
            .map_err(|_| (-32602, "invalid cwd".into()))?;
        let fd = unsafe {
            libc::open(
                root_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err((-32000, format!("open cwd failed: {}", std::io::Error::last_os_error())));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        handle_fs_write_confined_unix(&owned, cwd_root, params)
    }
    #[cfg(not(unix))]
    {
        let path_str = params
            .get("path")
            .and_then(Value::as_str)
            .ok_or((-32602, "missing path".to_string()))?;
        let content = params
            .get("content")
            .and_then(Value::as_str)
            .ok_or((-32602, "missing content".to_string()))?;
        if content.len() > MAX_FS_FILE_BYTES {
            return Err((-32000, "content exceeds 4 MiB ACP write limit".into()));
        }
        let full = resolve_confined_path(cwd_root, path_str, true)?;
        if let Ok(meta) = std::fs::symlink_metadata(&full)
            && !meta.is_file()
        {
            return Err((-32000, "refusing to overwrite non-regular file".into()));
        }
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| (-32000, format!("create_dir_all failed: {e}")))?;
        }
        std::fs::write(&full, content.as_bytes())
            .map_err(|e| (-32000, format!("write failed: {e}")))?;
        Ok(())
    }
}

//! File operation handlers for the terminal client.
//!
//! Called when the server sends file-related messages over WebSocket.
//!
//! # Design: no path jail (issue #178, 2026-08-28)
//!
//! File operations are deliberately granted the SAME authority as a
//! terminal session: a browser that can open a terminal session on this
//! omtc is already equivalent to holding the omtc user's privileges (it can
//! spawn any shell and run any command), so restricting file paths to a
//! sandbox would add no security — the terminal path bypasses it trivially.
//! Absolute paths, `~` expansion, and arbitrary user-writable targets are
//! therefore allowed here; the security boundary is the terminal-session
//! authorization itself, not a per-operation path filter.

use crate::ws::TerminalMessage;
use base64::{engine::general_purpose::STANDARD, Engine};
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use serde::Serialize;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
const MAX_RANGE_READ_BYTES: u64 = omt_common::media_stream::MEDIA_BLOCK_SIZE;

#[derive(Serialize)]
struct FileEntry {
    name: String,
    size: i64,
    mode: String,
    mod_time: String,
    is_dir: bool,
    is_symlink: bool,
    symlink_target: Option<String>,
    symlink_target_is_dir: bool,
    symlink_broken: bool,
}

fn send(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    if let Err(error) = tx.try_send(msg) {
        tracing::warn!(%error, "file response queue full or closed");
    }
}

fn err_resp(resp_type: &str, msg: &TerminalMessage, error: String) -> TerminalMessage {
    TerminalMessage {
        msg_type: resp_type.into(),
        session_id: msg.session_id.clone(),
        req_id: msg.req_id.clone(),
        status: "error".into(),
        data: error,
        ..Default::default()
    }
}

fn ok_resp(resp_type: &str, msg: &TerminalMessage) -> TerminalMessage {
    TerminalMessage {
        msg_type: resp_type.into(),
        session_id: msg.session_id.clone(),
        req_id: msg.req_id.clone(),
        status: "ok".into(),
        ..Default::default()
    }
}

pub(crate) fn resolve_user_path(path: &str) -> PathBuf {
    let home = omt_common::paths::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    if path.trim().is_empty() || path == "~" {
        return home;
    }
    if let Some(stripped) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return home.join(stripped);
    }
    PathBuf::from(path)
}

/// One bounded, ordered filesystem lane per omtc transport. The WebSocket
/// dispatcher only enqueues; slow mounts cannot block terminal messages.
/// Already-authorized legacy operations finish in order across reconnects;
/// their request IDs bind replies to the original caller.
pub struct FileOperationQueue(mpsc::Sender<TerminalMessage>);
impl FileOperationQueue {
    pub fn new(responses: mpsc::Sender<TerminalMessage>) -> Self {
        // 64-slot queue prevents concurrent 8 MiB video Range reads (16 blocks)
        // + concurrent seek/audio/list operations from overflowing into "busy" (HTTP 502).
        let (tx, mut rx) = mpsc::channel::<TerminalMessage>(64);
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let handler = match msg.msg_type.as_str() {
                    "file_list" => handle_file_list,
                    "file_list_drives" => handle_file_list_drives,
                    "file_probe" => handle_file_probe,
                    "file_read" => handle_file_read,
                    "file_read_range" => handle_file_read_range,
                    "file_write" => handle_file_write,
                    "file_mkdir" => handle_file_mkdir,
                    "file_delete" => handle_file_delete,
                    "file_rename" => handle_file_rename,
                    "file_move" => handle_file_move,
                    "file_copy" => handle_file_copy,
                    "file_paste_dir" => handle_file_paste_dir,
                    _ => continue,
                };
                let responses = responses.clone();
                let worker = tokio::task::spawn_blocking(move || {
                    // Keep responses ordered without silently dropping on a
                    // full network queue. Only this blocking worker waits.
                    let (reply_tx, mut reply_rx) = mpsc::channel(256);
                    handler(&reply_tx, msg);
                    drop(reply_tx);
                    while let Some(reply) = reply_rx.blocking_recv() {
                        if responses.blocking_send(reply).is_err() {
                            return false;
                        }
                    }
                    true
                });
                match worker.await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(error) => {
                        tracing::error!(%error, "filesystem worker stopped");
                        return;
                    }
                }
            }
        });
        Self(tx)
    }

    pub fn enqueue(&self, responses: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
        if let Err(error) = self.0.try_send(msg) {
            let msg = error.into_inner();
            let response_type = format!("{}_resp", msg.msg_type);
            if let Err(error) = responses.try_send(err_resp(
                &response_type,
                &msg,
                "filesystem queue busy".into(),
            )) {
                tracing::warn!(%error, session_id = %msg.session_id, "filesystem busy response failed");
            }
        }
    }
}

pub fn handle_file_list(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let cwd = resolve_user_path(&msg.cwd);

    let entries = match std::fs::read_dir(&cwd) {
        Ok(e) => e,
        Err(e) => {
            send(tx, err_resp("file_list_resp", &msg, e.to_string()));
            return;
        }
    };

    let mut files: Vec<FileEntry> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };

        let mut size = meta.len() as i64;
        let mut mod_time = format_time(meta.modified().ok());
        let mut is_dir = meta.is_dir();
        let is_symlink = meta.file_type().is_symlink();
        let mut symlink_target = None;
        let mut symlink_target_is_dir = false;
        let mut symlink_broken = false;

        if is_symlink {
            symlink_target = std::fs::read_link(&path)
                .ok()
                .map(|target| target.to_string_lossy().to_string());
            match std::fs::metadata(&path) {
                Ok(target_meta) => {
                    is_dir = target_meta.is_dir();
                    symlink_target_is_dir = target_meta.is_dir();
                    size = target_meta.len() as i64;
                    mod_time = format_time(target_meta.modified().ok());
                }
                Err(_) => {
                    is_dir = false;
                    symlink_broken = true;
                }
            }
        }

        files.push(FileEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            size,
            mode: format_mode(&meta),
            mod_time,
            is_dir,
            is_symlink,
            symlink_target,
            symlink_target_is_dir,
            symlink_broken,
        });
    }

    files.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let data = serde_json::to_string(&files).unwrap_or_default();
    send(
        tx,
        TerminalMessage {
            msg_type: "file_list_resp".into(),
            session_id: msg.session_id,
            req_id: msg.req_id,
            cwd: cwd.to_string_lossy().to_string(),
            status: "ok".into(),
            data,
            ..Default::default()
        },
    );
}

fn available_drive_roots() -> Vec<String> {
    if cfg!(windows) {
        let mut drives = Vec::new();
        for letter in b'A'..=b'Z' {
            let drive = format!("{}:\\", letter as char);
            if std::path::Path::new(&drive).exists() {
                drives.push(drive);
            }
        }
        drives
    } else {
        vec!["/".to_string()]
    }
}

pub fn handle_file_list_drives(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let data = serde_json::to_string(&available_drive_roots()).unwrap_or_else(|_| "[]".to_string());
    send(
        tx,
        TerminalMessage {
            msg_type: "file_list_drives_resp".into(),
            session_id: msg.session_id,
            req_id: msg.req_id,
            status: "ok".into(),
            data,
            ..Default::default()
        },
    );
}

/// Detect the encoding of raw bytes using chardetng.
/// Returns the encoding name (e.g., "UTF-8", "GBK", "Shift_JIS").
fn detect_encoding(data: &[u8]) -> &'static encoding_rs::Encoding {
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    let sample = &data[..data.len().min(4096)];
    detector.feed(sample, true);
    detector.guess(None, Utf8Detection::Allow)
}

/// Convert raw bytes to UTF-8 string, detecting encoding automatically.
/// Returns (utf8_string, encoding_name).
fn to_utf8(data: &[u8]) -> (String, &'static str) {
    // Fast path: valid UTF-8
    if std::str::from_utf8(data).is_ok() {
        return (
            // SAFETY: UTF-8 validity was just verified by `from_utf8` above.
            unsafe { String::from_utf8_unchecked(data.to_vec()) },
            "UTF-8",
        );
    }
    let encoding = detect_encoding(data);
    let (cow, _actual_encoding, _had_errors) = encoding.decode(data);
    (cow.into_owned(), encoding.name())
}

fn has_binary_controls(sample: &[u8]) -> bool {
    if sample.is_empty() {
        return false;
    }
    if sample.contains(&0) {
        return true;
    }
    let suspicious = sample
        .iter()
        .filter(|&&b| matches!(b, 0x01..=0x08 | 0x0b | 0x0e..=0x1a | 0x1c..=0x1f | 0x7f))
        .count();
    suspicious * 10 >= sample.len()
}

fn looks_like_high_byte_binary(sample: &[u8]) -> bool {
    if sample.is_empty() {
        return false;
    }
    let high_bytes = sample.iter().filter(|&&b| b >= 0x80).count();
    let ascii_text = sample
        .iter()
        .filter(|&&b| matches!(b, b'\t' | b'\n' | b'\r' | 0x20..=0x7e))
        .count();
    high_bytes * 4 >= sample.len() * 3 && ascii_text * 5 < sample.len() * 2
}

/// Head sample read for classification (probe). The probe only answers
/// "what kind of file is this", and that answer lives in the first bytes
/// (zip containers' PK magic; chardetng's progressive encoding detection
/// consumes a 4 KiB window). The old probe fs::read the WHOLE file under
/// MAX_FILE_SIZE just to feed a detector that only looked at the head —
/// so an oversized file (a >10MB pptx) could not even be CLASSIFIED: the
/// gate rejected the probe and the front end surfaced that rejection as
/// an operation failure (OMT-F101) instead of taking its
/// unsupported-preview → offer-download branch. Classification carries
/// no size ceiling; the read itself is bounded.
const PROBE_HEAD_BYTES: usize = 8 * 1024;

fn read_head_sample(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; PROBE_HEAD_BYTES];
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

pub fn handle_file_probe(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_probe_resp";
    let path = resolve_user_path(&msg.cwd);
    // Regular-file gate stays (issue #128: probing a character device or
    // FIFO would hang the handler) — and the read below is bounded, so a
    // lying metadata cannot turn it unbounded either.
    match std::fs::metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            send(tx, err_resp(resp_type, &msg, "not a regular file".into()));
            return;
        }
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
        _ => {}
    }
    let sample = match read_head_sample(&path) {
        Ok(s) => s,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
    };
    let ct = if has_binary_controls(&sample) {
        "application/octet-stream".to_string()
    } else if std::str::from_utf8(&sample).is_ok() {
        "text/plain; charset=utf-8".to_string()
    } else {
        let encoding = detect_encoding(&sample);
        if encoding == encoding_rs::UTF_8
            || (looks_like_high_byte_binary(&sample) && encoding == encoding_rs::WINDOWS_1252)
        {
            "application/octet-stream".to_string()
        } else {
            format!("text/plain; charset={}", encoding.name())
        }
    };
    send(
        tx,
        TerminalMessage {
            data: ct,
            ..ok_resp(resp_type, &msg)
        },
    );
}

pub fn handle_file_read(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_read_resp";
    let path = resolve_user_path(&msg.cwd);
    match std::fs::metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            // Special files (devices, FIFOs) report st_size 0 and would slip
            // past the length gate into an unbounded fs::read (issue #128).
            send(tx, err_resp(resp_type, &msg, "not a regular file".into()));
            return;
        }
        Ok(meta) if meta.len() > MAX_FILE_SIZE => {
            send(
                tx,
                err_resp(resp_type, &msg, "file exceeds 10MB limit".into()),
            );
            return;
        }
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
        _ => {}
    }
    let read = (|| -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut content = Vec::new();
        std::fs::File::open(&path)?
            .take(MAX_FILE_SIZE + 1)
            .read_to_end(&mut content)?;
        if content.len() as u64 > MAX_FILE_SIZE {
            return Err(std::io::Error::other("file exceeds 10MB limit"));
        }
        Ok(content)
    })();
    match read {
        Ok(content) => {
            let name = Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let sample = &content[..content.len().min(4096)];
            // Detect encoding and convert to UTF-8 for text files.
            // Send original encoding in the `env` field so the browser knows.
            let (data_to_encode, encoding_name) = if has_binary_controls(sample) {
                (content, "binary")
            } else if std::str::from_utf8(&content).is_ok() {
                (content, "UTF-8")
            } else {
                let encoding = detect_encoding(&content);
                if encoding == encoding_rs::UTF_8
                    || (looks_like_high_byte_binary(sample)
                        && encoding == encoding_rs::WINDOWS_1252)
                {
                    // Binary file — send raw bytes
                    (content, "binary")
                } else {
                    let (utf8_str, enc_name) = to_utf8(&content);
                    (utf8_str.into_bytes(), enc_name)
                }
            };
            if msg.data == "chunked-v1" {
                // Opt-in: old omta still receives its single response. The
                // converted UTF-8 stream preserves legacy encoding detection.
                const CHUNK: usize = 128 * 1024;
                let count = data_to_encode.len().max(1).div_ceil(CHUNK);
                for index in 0..count {
                    let start = index * CHUNK;
                    let end = (start + CHUNK).min(data_to_encode.len());
                    send(
                        tx,
                        TerminalMessage {
                            data: STANDARD.encode(&data_to_encode[start..end]),
                            name: name.clone(),
                            env: encoding_name.to_string(),
                            status: if index + 1 == count { "ok" } else { "more" }.into(),
                            ..ok_resp(resp_type, &msg)
                        },
                    );
                }
            } else {
                send(
                    tx,
                    TerminalMessage {
                        data: STANDARD.encode(&data_to_encode),
                        name,
                        env: encoding_name.to_string(),
                        ..ok_resp(resp_type, &msg)
                    },
                );
            }
        }
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

#[derive(serde::Deserialize)]
struct FileReadRangeRequest {
    offset: u64,
    length: u64,
}

/// Stateless bounded byte-range read for streaming media preview (`omt-media://`).
/// Runs over existing `TYPE_FILE_OP` without grabbing the single-download lock.
pub fn handle_file_read_range(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_read_range_resp";
    let req: FileReadRangeRequest = match serde_json::from_str(&msg.data) {
        Ok(r) => r,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, format!("invalid range request: {e}")));
            return;
        }
    };
    if req.length == 0 {
        send(tx, err_resp(resp_type, &msg, "range length must be > 0".into()));
        return;
    }
    let path = resolve_user_path(&msg.cwd);
    let total_size = match std::fs::metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            send(tx, err_resp(resp_type, &msg, "not a regular file".into()));
            return;
        }
        Ok(meta) => meta.len(),
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
    };
    if req.offset >= total_size {
        send(
            tx,
            TerminalMessage {
                data: String::new(),
                env: serde_json::json!({
                    "offset": req.offset,
                    "length": 0u64,
                    "total_size": total_size,
                })
                .to_string(),
                ..ok_resp(resp_type, &msg)
            },
        );
        return;
    }
    let want = req.length.min(MAX_RANGE_READ_BYTES).min(total_size - req.offset) as usize;
    let read = (|| -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&path)?;
        f.seek(SeekFrom::Start(req.offset))?;
        let mut buf = vec![0u8; want];
        let mut filled = 0usize;
        while filled < want {
            let n = f.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    })();
    match read {
        Ok(bytes) => {
            send(
                tx,
                TerminalMessage {
                    data: STANDARD.encode(&bytes),
                    env: serde_json::json!({
                        "offset": req.offset,
                        "length": bytes.len(),
                        "total_size": total_size,
                    })
                    .to_string(),
                    ..ok_resp(resp_type, &msg)
                },
            );
        }
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

pub fn handle_file_write(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_write_resp";
    let path = resolve_user_path(&msg.cwd);
    let content = match STANDARD.decode(&msg.data) {
        Ok(c) => c,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
    };
    if content.len() as u64 > MAX_FILE_SIZE {
        send(
            tx,
            err_resp(resp_type, &msg, "file exceeds 10MB limit".into()),
        );
        return;
    }
    match std::fs::write(&path, &content) {
        Ok(()) => send(tx, ok_resp(resp_type, &msg)),
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

pub fn handle_file_mkdir(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let path = resolve_user_path(&msg.cwd);
    match std::fs::create_dir_all(&path) {
        Ok(()) => send(tx, ok_resp("file_mkdir_resp", &msg)),
        Err(e) => send(tx, err_resp("file_mkdir_resp", &msg, e.to_string())),
    }
}

pub fn handle_file_delete(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_delete_resp";
    let path = resolve_user_path(&msg.cwd);
    let result = match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
        Ok(_) => std::fs::remove_file(&path),
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => send(tx, ok_resp(resp_type, &msg)),
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

pub fn handle_file_rename(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_rename_resp";
    if msg.cwd.is_empty() || msg.name.is_empty() {
        send(
            tx,
            err_resp(resp_type, &msg, "old path and new name are required".into()),
        );
        return;
    }
    if msg.name.contains('/') || msg.name.contains('\\') {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                "new name must not contain path separators".into(),
            ),
        );
        return;
    }
    let old_path = resolve_user_path(&msg.cwd);
    let new_path = Path::new(&old_path)
        .parent()
        .unwrap_or(Path::new("/"))
        .join(&msg.name);
    match std::fs::rename(&old_path, &new_path) {
        Ok(()) => send(tx, ok_resp(resp_type, &msg)),
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

pub fn handle_file_move(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_move_resp";
    if msg.cwd.is_empty() || msg.name.is_empty() {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                "source path and destination path are required".into(),
            ),
        );
        return;
    }
    let src = resolve_user_path(&msg.cwd);
    let dest = resolve_user_path(&msg.name);
    // Ensure destination parent directory exists
    if let Some(parent) = dest.parent()
        && !parent.exists()
    {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                format!("destination directory does not exist: {}", parent.display()),
            ),
        );
        return;
    }
    if std::fs::symlink_metadata(&dest).is_ok() {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                format!("destination already exists: {}", dest.display()),
            ),
        );
        return;
    }
    match std::fs::rename(&src, &dest) {
        Ok(()) => send(tx, ok_resp(resp_type, &msg)),
        Err(e) => send(tx, err_resp(resp_type, &msg, e.to_string())),
    }
}

mod copy;
pub use copy::handle_file_copy;

/// Directory where omta-pasted clipboard images land: `<tmp>/omtc/<user>`.
/// On Linux that is `/tmp/omtc/<user>` — tmpfs, so paste images never
/// accumulate on disk and reboot clears them; the per-user level keeps
/// multi-user devices isolated (`ensure_paste_dir` enforces 0700/0711 and
/// refuses untrusted pre-existing dirs, gitea#33).
/// Multi-user hosts need the shared parent pre-created by an admin as
/// `install -d -m 1777 <tmp>/omtc` (a normal user's 0711 creation lets
/// only the FIRST user create their subdir) — that pre-created dir is
/// deliberately left untouched.
/// Returns `Err` when the user name is not
/// usable as a single path component.
pub(crate) fn paste_drop_dir(user: &str) -> Result<PathBuf, String> {
    if user.is_empty() || user == "." || user == ".." || user.contains('/') || user.contains('\\') {
        return Err(format!("unusable user name for paste dir: {user:?}"));
    }
    Ok(std::env::temp_dir().join("omtc").join(user))
}

/// Return the current user's trusted clipboard/attachment drop directory
/// (`<tmp>/omtc/<user>`). Used by ACP image attachment encoding to confine
/// device-side file reads to uploaded paste attachments only.
pub fn current_paste_drop_dir() -> Result<PathBuf, String> {
    paste_drop_dir(&current_user())
}

fn current_user() -> String {
    let candidate = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    if !candidate.is_empty() {
        return candidate;
    }
    // Fall back to the basename of $HOME — /home/<user> on the overwhelming
    // majority of Linux/macOS hosts.
    std::env::var("HOME")
        .map(|h| {
            Path::new(&h)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// gitea#33 (codex F1 follow-up): establish a TRUSTED drop dir for pasted
/// clipboard images — they are private to the user who pasted them.
///
/// * The shared `<tmp>/omtc` parent is created 0711 (traversable, not
///   listable) ONLY when it does not exist yet; an existing one (possibly
///   an admin's 1777 shared-creation dir, or another user's) is left alone —
///   chmod'ing it from a normal account either fails or would strip other
///   users' access.
/// * `<tmp>/omtc/<user>` is 0700. For an already-existing dir the chmod
///   doubles as the ownership check: EPERM on a foreign-owned pre-created
///   decoy surfaces as an error instead of the silent success
///   `create_dir_all` gave (create_dir_all succeeds on an existing dir no
///   matter who owns it).
/// * Symlinks on the two path components are refused — they would let
///   another user steer where pasted images land and point the stale-file
///   sweep at foreign files.
///
/// The remaining race (path swapped between the checks and the create) is
/// out of scope for the tmp-dir threat model; the marker permissions above
/// bound its payoff.
/// Bounded in-process registry of completed chunked uploads into the paste drop
/// directory, keyed by `(session_id, canonical_path)`. Used by ACP attachment
/// readers to ensure only files uploaded and finalized for THAT exact session
/// can be encoded as image blocks.
const MAX_COMPLETED_PASTE_UPLOADS: usize = 512;

fn completed_paste_uploads() -> &'static std::sync::Mutex<std::collections::VecDeque<(String, PathBuf)>> {
    static UPLOADS: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<(String, PathBuf)>>> =
        std::sync::OnceLock::new();
    UPLOADS.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

pub fn record_completed_paste_upload(session_id: &str, dest: &Path) {
    if session_id.is_empty() {
        return;
    }
    let Ok(paste_dir) = current_paste_drop_dir() else {
        return;
    };
    let Ok(canon_dir) = std::fs::canonicalize(&paste_dir) else {
        return;
    };
    let Ok(canon_dest) = std::fs::canonicalize(dest) else {
        return;
    };
    if canon_dest.parent() != Some(canon_dir.as_path()) {
        return;
    }
    let mut guard = completed_paste_uploads()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Overwriting a path replaces any prior session's ownership claim so a stale
    // registration can never authorize reading a newer file written by another session.
    guard.retain(|(_, existing_path)| existing_path != &canon_dest);
    let key = (session_id.to_string(), canon_dest);
    if guard.len() >= MAX_COMPLETED_PASTE_UPLOADS {
        guard.pop_front();
    }
    guard.push_back(key);
}

pub fn is_completed_paste_upload_for_session(session_id: &str, canon_path: &Path) -> bool {
    if session_id.is_empty() {
        return false;
    }
    let guard = completed_paste_uploads()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .iter()
        .any(|(sid, path)| sid == session_id && path == canon_path)
}

/// Verify (and secure on Unix) the current user's paste drop directory,
/// refusing symlinked parent/leaf components and foreign ownership.
pub fn verify_paste_drop_dir() -> Result<PathBuf, String> {
    let dir = current_paste_drop_dir()?;
    ensure_paste_dir(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn ensure_paste_dir(dir: &Path) -> Result<(), String> {
    use std::fs::DirBuilder;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = dir
        .parent()
        .ok_or_else(|| format!("paste dir has no parent: {}", dir.display()))?;
    for p in [parent, dir] {
        if let Ok(md) = std::fs::symlink_metadata(p)
            && md.file_type().is_symlink()
        {
            return Err(format!("refusing symlink paste path: {}", p.display()));
        }
    }
    if !parent.exists() {
        DirBuilder::new()
            .mode(0o711)
            .recursive(true)
            .create(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    if dir.exists() {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "cannot secure {}: {e} (foreign-owned paste dir?)",
                dir.display()
            )
        })?;
    } else {
        DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_paste_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())
}

/// Delete paste files older than 24h. `<tmp>/omtc/<user>` survives reboots on
/// Windows/macOS (their temp dirs are not wiped per-boot), and long-uptime
/// Linux hosts would otherwise accumulate screenshots forever.
fn sweep_stale_paste_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff =
        match std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(24 * 3600)) {
            Some(t) => t,
            None => return,
        };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            continue;
        }
        if meta.modified().map(|m| m < cutoff).unwrap_or(false) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Report the clipboard-paste drop directory (creating it if needed) so the
/// browser can upload pasted images there and inject the absolute path into
/// the PTY. Response `data` is JSON `{"dir": "<absolute path>"}`.
pub fn handle_file_paste_dir(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_paste_dir_resp";
    let dir = match paste_drop_dir(&current_user()) {
        Ok(d) => d,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e));
            return;
        }
    };
    // gitea#33 (codex F1): establish a trusted dir BEFORE sweeping it —
    // sweeping an untrusted pre-created dir would delete or stat foreign
    // files, and uploads must not land in a dir another user controls.
    if let Err(e) = ensure_paste_dir(&dir) {
        send(tx, err_resp(resp_type, &msg, e));
        return;
    }
    sweep_stale_paste_files(&dir);
    let data = serde_json::json!({ "dir": dir.to_string_lossy() }).to_string();
    send(
        tx,
        TerminalMessage {
            data,
            ..ok_resp(resp_type, &msg)
        },
    );
}

#[cfg(unix)]
fn format_mode(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    let ft = if meta.is_dir() {
        'd'
    } else if meta.file_type().is_symlink() {
        'l'
    } else {
        '-'
    };
    let mut s = String::with_capacity(10);
    s.push(ft);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

#[cfg(not(unix))]
fn format_mode(_meta: &std::fs::Metadata) -> String {
    "----------".to_string()
}

fn format_time(time: Option<std::time::SystemTime>) -> String {
    match time {
        Some(t) => {
            let dur = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            chrono::DateTime::from_timestamp(dur.as_secs() as i64, 0)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_default()
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use tempfile::TempDir;
    const PLATFORM_HOME_ENV: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

    #[test]
    fn issue11_home_expansion_uses_the_platform_home_not_the_omt_state_dir() {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = TempDir::new().unwrap();
        temp_env::with_vars(
            [
                (variable, Some(home.path().to_str().unwrap())),
                ("OMT_DIR", Some("unrelated-state-directory")),
            ],
            || {
                assert_eq!(resolve_user_path("~"), home.path());
                assert_eq!(
                    resolve_user_path("~/Documents"),
                    home.path().join("Documents")
                );
            },
        );
    }

    fn setup() -> (
        mpsc::Sender<TerminalMessage>,
        mpsc::Receiver<TerminalMessage>,
    ) {
        mpsc::channel(8)
    }

    fn make_msg(msg_type: &str, cwd: &str) -> TerminalMessage {
        TerminalMessage {
            msg_type: msg_type.into(),
            session_id: "test-sess".into(),
            req_id: "req-1".into(),
            cwd: cwd.into(),
            ..Default::default()
        }
    }

    /// Serializes the two paste-dir tests: they temporarily override $USER
    /// (process-global), so concurrent runs would read each other's value.
    /// They deliberately do NOT touch TMPDIR — see the tests for why.
    #[cfg(unix)]
    static PASTE_TESTS_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // ── file_list ────────────────────────────────────────────────────────────

    #[test]
    fn file_list_valid_dir() {
        let dir = TempDir::new().unwrap();
        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", dir.path().to_str().unwrap());
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_list_resp");
        assert_eq!(resp.status, "ok");
        // data should be a JSON array
        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        assert!(parsed.is_array());
    }

    #[test]
    fn file_list_nonexistent_dir() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", "/nonexistent/path/xyz");
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_list_resp");
        assert_eq!(resp.status, "error");
    }

    #[test]
    fn file_list_home_tilde() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", "~");
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_list_resp");
        assert_eq!(resp.status, "ok");
        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        assert!(parsed.is_array());
    }

    #[test]
    fn file_list_empty_cwd_resolves_home() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", "");
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_list_resp");
        assert_eq!(resp.status, "ok");
    }

    #[test]
    fn file_list_tilde_path_prefix_resolves_home() {
        let home = TempDir::new().unwrap();
        std::fs::create_dir(home.path().join("share")).unwrap();

        temp_env::with_var(
            PLATFORM_HOME_ENV,
            Some(home.path().to_str().unwrap()),
            || {
                let (tx, mut rx) = setup();
                let msg = make_msg("file_list", "~/share");
                handle_file_list(&tx, msg);
                let resp = rx.try_recv().expect("expected response");
                assert_eq!(resp.msg_type, "file_list_resp");
                assert_eq!(resp.status, "ok");
                assert_eq!(resp.cwd, home.path().join("share").to_string_lossy());
            },
        );
    }

    #[test]
    fn file_list_drives_returns_a_json_array_of_drive_roots() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_list_drives", "");
        handle_file_list_drives(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_list_drives_resp");
        assert_eq!(resp.status, "ok");
        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        assert!(parsed.is_array());
        for drive in parsed.as_array().unwrap() {
            let s = drive.as_str().expect("drive root string");
            assert!(s.ends_with('\\') || s == "/");
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_list_directory_symlink_reports_symlink_metadata() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target_dir");
        let link = dir.path().join("linked_dir");
        std::fs::create_dir(&target).unwrap();
        symlink(&target, &link).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", dir.path().to_str().unwrap());
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "ok");

        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        let entry = parsed
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("name").and_then(|v| v.as_str()) == Some("linked_dir"))
            .expect("linked_dir entry");
        assert_eq!(
            entry.get("is_symlink").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(entry.get("is_dir").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            entry.get("symlink_target_is_dir").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            entry.get("symlink_broken").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(
            entry.get("symlink_target").and_then(|v| v.as_str()),
            Some(target.to_str().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_list_file_symlink_reports_symlink_metadata() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("linked.txt");
        std::fs::write(&target, b"hello").unwrap();
        symlink(&target, &link).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", dir.path().to_str().unwrap());
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "ok");

        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        let entry = parsed
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("name").and_then(|v| v.as_str()) == Some("linked.txt"))
            .expect("linked.txt entry");
        assert_eq!(
            entry.get("is_symlink").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(entry.get("is_dir").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(
            entry.get("symlink_target_is_dir").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(
            entry.get("symlink_broken").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(
            entry.get("symlink_target").and_then(|v| v.as_str()),
            Some(target.to_str().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_list_broken_symlink_reports_broken_state() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("missing-target");
        let link = dir.path().join("broken-link");
        symlink(&target, &link).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_list", dir.path().to_str().unwrap());
        handle_file_list(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "ok");

        let parsed: serde_json::Value = serde_json::from_str(&resp.data).expect("JSON array");
        let entry = parsed
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("name").and_then(|v| v.as_str()) == Some("broken-link"))
            .expect("broken-link entry");
        assert_eq!(
            entry.get("is_symlink").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            entry.get("symlink_broken").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            entry.get("symlink_target").and_then(|v| v.as_str()),
            Some(target.to_str().unwrap())
        );
    }

    // ── file_write / file_read / file_delete ─────────────────────────────────

    #[test]
    fn file_write_creates_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("write_test.txt");
        let content = b"hello world";
        let encoded = STANDARD.encode(content);

        let (tx, mut rx) = setup();
        let mut msg = make_msg("file_write", path.to_str().unwrap());
        msg.data = encoded;
        handle_file_write(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "ok");
        assert!(path.exists());
        assert_eq!(std::fs::read(&path).unwrap(), content);
    }

    #[test]
    fn file_read_small_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("read_test.txt");
        let content = b"read me back";
        std::fs::write(&path, content).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_read", path.to_str().unwrap());
        handle_file_read(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_read_resp");
        assert_eq!(resp.status, "ok");
        let decoded = STANDARD.decode(&resp.data).expect("valid base64");
        assert_eq!(decoded, content);
        assert_eq!(resp.env, "UTF-8");
    }

    #[test]
    fn file_read_png_returns_raw_binary_bytes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("read_test.png");
        let content = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52,
        ];
        std::fs::write(&path, content).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_read", path.to_str().unwrap());
        handle_file_read(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_read_resp");
        assert_eq!(resp.status, "ok");
        let decoded = STANDARD.decode(&resp.data).expect("valid base64");
        assert_eq!(decoded, content);
        assert_eq!(resp.env, "binary");
    }

    #[test]
    fn file_read_tilde_path_prefix_resolves_home() {
        let home = TempDir::new().unwrap();
        let content = b"through home";
        std::fs::write(home.path().join("note.txt"), content).unwrap();

        temp_env::with_var(
            PLATFORM_HOME_ENV,
            Some(home.path().to_str().unwrap()),
            || {
                let (tx, mut rx) = setup();
                let msg = make_msg("file_read", "~/note.txt");
                handle_file_read(&tx, msg);

                let resp = rx.try_recv().expect("expected response");
                assert_eq!(resp.msg_type, "file_read_resp");
                assert_eq!(resp.status, "ok");
                let decoded = STANDARD.decode(&resp.data).expect("valid base64");
                assert_eq!(decoded, content);
                assert_eq!(resp.name, "note.txt");
            },
        );
    }

    #[test]
    fn file_read_nonexistent() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_read", "/nonexistent/path/no_such_file.txt");
        handle_file_read(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_read_resp");
        assert_eq!(resp.status, "error");
    }

    // Issue #128: special files (char/block devices, FIFOs) report st_size 0
    // and must be rejected before any read — otherwise the length gate is
    // bypassed by an unbounded fs::read.
    #[cfg(unix)]
    #[test]
    fn file_read_rejects_special_file() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_read", "/dev/null");
        handle_file_read(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_read_resp");
        assert_eq!(resp.status, "error");
        assert!(
            resp.data.contains("not a regular file"),
            "got: {}",
            resp.data
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_probe_rejects_special_file() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", "/dev/null");
        handle_file_probe(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "error");
        assert!(
            resp.data.contains("not a regular file"),
            "got: {}",
            resp.data
        );
    }

    #[test]
    fn file_probe_classifies_oversized_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("huge.bin");
        // Sparse file: st_size above the single-frame limit without
        // materializing bytes. Classification must still succeed — the
        // probe answers "what is this", which never needed the whole file
        // (user report: opening a >10MB pptx failed with OMT-F101 because
        // the probe itself was size-gated).
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_SIZE + 1).unwrap();
        drop(file);

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        // A sparse file reads back zeroes — NUL is a binary control.
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_probe_zip_container_returns_octet_stream() {
        // pptx/docx/xlsx are zip containers: the PK magic plus packed
        // NUL-heavy content must classify as binary so the front end takes
        // its unsupported-preview → offer-download branch, regardless of
        // the file's size.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("deck.pptx");
        let mut bytes = vec![b'P', b'K', 3, 4];
        bytes.extend(std::iter::repeat_n(0u8, 4096));
        std::fs::write(&path, &bytes).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_delete_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("to_delete.txt");
        std::fs::write(&path, b"bye").unwrap();
        assert!(path.exists());

        let (tx, mut rx) = setup();
        let msg = make_msg("file_delete", path.to_str().unwrap());
        handle_file_delete(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_delete_resp");
        assert_eq!(resp.status, "ok");
        assert!(!path.exists());
    }

    #[test]
    fn file_delete_directory() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub_dir");

        // Create dir via mkdir handler
        let (tx, mut rx) = setup();
        let msg = make_msg("file_mkdir", sub.to_str().unwrap());
        handle_file_mkdir(&tx, msg);
        let resp = rx.try_recv().expect("mkdir response");
        assert_eq!(resp.status, "ok");
        assert!(sub.is_dir());

        // Delete it
        let (tx2, mut rx2) = setup();
        let msg2 = make_msg("file_delete", sub.to_str().unwrap());
        handle_file_delete(&tx2, msg2);
        let resp2 = rx2.try_recv().expect("delete response");
        assert_eq!(resp2.status, "ok");
        assert!(!sub.exists());
    }

    // ── file_mkdir ────────────────────────────────────────────────────────────

    #[test]
    fn file_mkdir_creates_dir() {
        let dir = TempDir::new().unwrap();
        let new_dir = dir.path().join("brand_new_dir");

        let (tx, mut rx) = setup();
        let msg = make_msg("file_mkdir", new_dir.to_str().unwrap());
        handle_file_mkdir(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_mkdir_resp");
        assert_eq!(resp.status, "ok");
        assert!(new_dir.is_dir());
    }

    // ── file_rename ───────────────────────────────────────────────────────────

    #[test]
    fn file_rename_works() {
        let dir = TempDir::new().unwrap();
        let old_path = dir.path().join("old_name.txt");
        let new_path = dir.path().join("new_name.txt");
        std::fs::write(&old_path, b"rename me").unwrap();

        let (tx, mut rx) = setup();
        let mut msg = make_msg("file_rename", old_path.to_str().unwrap());
        msg.name = "new_name.txt".into();
        handle_file_rename(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_rename_resp");
        assert_eq!(resp.status, "ok");
        assert!(!old_path.exists());
        assert!(new_path.exists());
    }

    #[test]
    fn file_rename_tilde_path_prefix_resolves_home() {
        let home = TempDir::new().unwrap();
        let old_path = home.path().join("old_name.txt");
        let new_path = home.path().join("new_name.txt");
        std::fs::write(&old_path, b"rename me").unwrap();

        temp_env::with_var(
            PLATFORM_HOME_ENV,
            Some(home.path().to_str().unwrap()),
            || {
                let (tx, mut rx) = setup();
                let mut msg = make_msg("file_rename", "~/old_name.txt");
                msg.name = "new_name.txt".into();
                handle_file_rename(&tx, msg);

                let resp = rx.try_recv().expect("expected response");
                assert_eq!(resp.msg_type, "file_rename_resp");
                assert_eq!(resp.status, "ok");
            },
        );

        assert!(!old_path.exists());
        assert!(new_path.exists());
    }

    // ── file_move ─────────────────────────────────────────────────────────────

    #[test]
    fn file_move_works() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("source.txt");
        let dest = dir.path().join("dest.txt");
        std::fs::write(&src, b"move me").unwrap();

        let (tx, mut rx) = setup();
        let mut msg = make_msg("file_move", src.to_str().unwrap());
        msg.name = dest.to_str().unwrap().into();
        handle_file_move(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_move_resp");
        assert_eq!(resp.status, "ok");
        assert!(!src.exists());
        assert!(dest.exists());
    }

    #[test]
    fn file_move_tilde_path_prefix_resolves_home_for_source_and_dest() {
        let home = TempDir::new().unwrap();
        let src = home.path().join("source.txt");
        let dest_dir = home.path().join("nested");
        let dest = dest_dir.join("dest.txt");
        std::fs::create_dir(&dest_dir).unwrap();
        std::fs::write(&src, b"move me").unwrap();

        temp_env::with_var(
            PLATFORM_HOME_ENV,
            Some(home.path().to_str().unwrap()),
            || {
                let (tx, mut rx) = setup();
                let mut msg = make_msg("file_move", "~/source.txt");
                msg.name = "~/nested/dest.txt".into();
                handle_file_move(&tx, msg);

                let resp = rx.try_recv().expect("expected response");
                assert_eq!(resp.msg_type, "file_move_resp");
                assert_eq!(resp.status, "ok");
            },
        );

        assert!(!src.exists());
        assert!(dest.exists());
    }

    // ── file_copy ─────────────────────────────────────────────────────────────

    #[test]
    fn file_copy_file_and_directory_and_rejects_self_cycles() {
        let dir = TempDir::new().unwrap();
        let src_file = dir.path().join("src.txt");
        let dst_file = dir.path().join("dst.txt");
        std::fs::write(&src_file, b"copy payload").unwrap();

        let (tx, mut rx) = setup();
        let mut msg = make_msg("file_copy", src_file.to_str().unwrap());
        msg.name = dst_file.to_str().unwrap().into();
        handle_file_copy(&tx, msg);
        let resp = rx.try_recv().expect("copy file resp");
        assert_eq!(resp.msg_type, "file_copy_resp");
        assert_eq!(resp.status, "ok");
        assert!(src_file.exists());
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"copy payload");

        // Directory recursive copy
        let src_dir = dir.path().join("folder");
        let nested = src_dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("a.txt"), b"nested").unwrap();
        let dst_dir = dir.path().join("folder_copy");

        let (tx2, mut rx2) = setup();
        let mut msg2 = make_msg("file_copy", src_dir.to_str().unwrap());
        msg2.name = dst_dir.to_str().unwrap().into();
        handle_file_copy(&tx2, msg2);
        let resp2 = rx2.try_recv().expect("copy dir resp");
        assert_eq!(resp2.status, "ok");
        assert_eq!(std::fs::read(dst_dir.join("sub/a.txt")).unwrap(), b"nested");

        // Reject copying a file onto itself
        let (tx3, mut rx3) = setup();
        let mut msg3 = make_msg("file_copy", src_file.to_str().unwrap());
        msg3.name = src_file.to_str().unwrap().into();
        handle_file_copy(&tx3, msg3);
        let resp3 = rx3.try_recv().expect("copy self resp");
        assert_eq!(resp3.status, "error");

        // Reject copying a directory into itself
        let (tx4, mut rx4) = setup();
        let mut msg4 = make_msg("file_copy", src_dir.to_str().unwrap());
        msg4.name = src_dir.join("inner_copy").to_str().unwrap().into();
        handle_file_copy(&tx4, msg4);
        let resp4 = rx4.try_recv().expect("copy cycle resp");
        assert_eq!(resp4.status, "error");

        // Reject overwriting an existing destination file
        let (tx5, mut rx5) = setup();
        let mut msg5 = make_msg("file_copy", src_file.to_str().unwrap());
        msg5.name = dst_file.to_str().unwrap().into();
        handle_file_copy(&tx5, msg5);
        let resp5 = rx5.try_recv().expect("copy existing resp");
        assert_eq!(resp5.status, "error");
        assert!(resp5.data.contains("already exists"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Read-only (0555) directory copies children before restoring 0555 mode
            let ro_dir = dir.path().join("readonly_dir");
            std::fs::create_dir(&ro_dir).unwrap();
            std::fs::write(ro_dir.join("child.txt"), b"inside ro").unwrap();
            std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let ro_dst = dir.path().join("readonly_copy");
            let (tx6, mut rx6) = setup();
            let mut msg6 = make_msg("file_copy", ro_dir.to_str().unwrap());
            msg6.name = ro_dst.to_str().unwrap().into();
            handle_file_copy(&tx6, msg6);
            let resp6 = rx6.try_recv().expect("copy ro dir resp");
            assert_eq!(resp6.status, "ok", "ro dir copy failed: {}", resp6.data);
            assert_eq!(std::fs::read(ro_dst.join("child.txt")).unwrap(), b"inside ro");
            // Restore writable perms so TempDir cleanup succeeds
            let _ = std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(&ro_dst, std::fs::Permissions::from_mode(0o755));

            // Dangling top-level symlink copies cleanly without dereferencing
            let dangling_src = dir.path().join("dangling_src");
            let dangling_dst = dir.path().join("dangling_dst");
            std::os::unix::fs::symlink("/nonexistent/target/omt", &dangling_src).unwrap();
            let (tx7, mut rx7) = setup();
            let mut msg7 = make_msg("file_copy", dangling_src.to_str().unwrap());
            msg7.name = dangling_dst.to_str().unwrap().into();
            handle_file_copy(&tx7, msg7);
            let resp7 = rx7.try_recv().expect("copy dangling symlink resp");
            assert_eq!(resp7.status, "ok", "dangling symlink copy failed: {}", resp7.data);
            assert_eq!(
                std::fs::read_link(&dangling_dst).unwrap(),
                std::path::PathBuf::from("/nonexistent/target/omt")
            );
        }
    }

    // ── file_probe ────────────────────────────────────────────────────────────

    #[test]
    fn file_probe_text_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_me.txt");
        std::fs::write(&path, b"plain text content").unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert!(resp.data.starts_with("text/plain"));
    }

    #[test]
    fn file_probe_nonexistent() {
        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", "/nonexistent/path/no_file.txt");
        handle_file_probe(&tx, msg);
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "error");
    }

    #[test]
    fn file_probe_binary_with_nul_returns_octet_stream() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_me.bin");
        std::fs::write(&path, [0x00, 0xff, 0x81, 0x10, 0x00, 0x7f]).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_probe_utf8_with_nul_returns_octet_stream() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_utf8_nul.bin");
        std::fs::write(&path, b"hello\0world").unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_probe_non_ascii_utf8_text_stays_text() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_zh.txt");
        std::fs::write(&path, "你好，世界\n这是文本。").unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "text/plain; charset=utf-8");
    }

    #[test]
    fn file_probe_gbk_text_stays_text() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_gbk.txt");
        std::fs::write(&path, [0xc4, 0xe3, 0xba, 0xc3, 0xca, 0xc0, 0xbd, 0xe7]).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "text/plain; charset=GBK");
    }

    #[test]
    fn file_probe_high_entropy_binary_returns_octet_stream() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_entropy.bin");
        let bytes = STANDARD
            .decode("ggqnYa6hqvKrE8G6btqzlxpTFBDbhMneLd6jDYdFwh061rtwxZt4aE+Sil2pP6HH3qZg0fQh9pk4k0lODBTM2Gqr22hcqzJ85ls5n+dzlv0NPIUIBw+D8Efeg3NI5Aov78wU8uxiCGDsEReA1VZUSBBkLa9FMct3mesi61b0Ik0=")
            .unwrap();
        std::fs::write(&path, bytes).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_probe_high_byte_binary_returns_octet_stream() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("probe_high_bytes.bin");
        let bytes: Vec<u8> = (0..=255).map(|i| 0x80 | (i as u8 & 0x7f)).collect();
        std::fs::write(&path, bytes).unwrap();

        let (tx, mut rx) = setup();
        let msg = make_msg("file_probe", path.to_str().unwrap());
        handle_file_probe(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_probe_resp");
        assert_eq!(resp.status, "ok");
        assert_eq!(resp.data, "application/octet-stream");
    }

    #[test]
    fn file_probe_tilde_path_prefix_resolves_home() {
        let home = TempDir::new().unwrap();
        std::fs::write(home.path().join("note.txt"), b"hello").unwrap();

        temp_env::with_var(
            PLATFORM_HOME_ENV,
            Some(home.path().to_str().unwrap()),
            || {
                let (tx, mut rx) = setup();
                let msg = make_msg("file_probe", "~/note.txt");
                handle_file_probe(&tx, msg);
                let resp = rx.try_recv().expect("expected response");
                assert_eq!(resp.msg_type, "file_probe_resp");
                assert_eq!(resp.status, "ok");
                assert_eq!(resp.data, "text/plain; charset=utf-8");
            },
        );
    }

    // ── req_id echo ───────────────────────────────────────────────────────────

    #[test]
    fn file_read_preserves_req_id() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("req_id_test.txt");
        std::fs::write(&path, b"content").unwrap();

        let (tx, mut rx) = setup();
        let mut msg = make_msg("file_read", path.to_str().unwrap());
        msg.req_id = "unique-req-42".into();
        handle_file_read(&tx, msg);

        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.req_id, "unique-req-42");
    }

    // ── clipboard paste dir ──────────────────────────────────────────────────

    #[test]
    fn paste_drop_dir_rejects_path_traversal_users() {
        for bad in ["", ".", "..", "a/b", "a\\b", "/etc"] {
            assert!(
                paste_drop_dir(bad).is_err(),
                "user name {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn paste_drop_dir_is_tmp_omtc_user() {
        let dir = paste_drop_dir("alice").expect("valid user");
        let rendered = dir.to_string_lossy().into_owned();
        assert!(
            dir.ends_with(Path::new("omtc").join("alice")),
            "paste dir must end with omtc/<user>, got: {rendered}"
        );
        assert!(
            Path::new(&rendered).is_absolute(),
            "paste dir must be absolute, got: {rendered}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_paste_dir_creates_dir_and_echoes_absolute_path() {
        // The paste-dir handler derives its target from process-global state
        // (std::env::temp_dir() + $USER). Overriding TMPDIR here would poison
        // EVERY parallel TempDir::new() in this binary for the duration of
        // the override window (cargo test runs multi-threaded; a window that
        // outlives our TempDir made other tests' TempDir::new() fail), so the
        // test runs against the real temp dir under a unique USER instead.
        let _serial = PASTE_TESTS_SERIAL.lock().unwrap();
        let expected_dir = std::env::temp_dir().join("omtc").join("paste-tester");
        let _ = std::fs::remove_dir_all(&expected_dir);
        let (tx, mut rx) = setup();
        temp_env::with_vars([("USER", Some("paste-tester")), ("USERNAME", None)], || {
            handle_file_paste_dir(&tx, make_msg("file_paste_dir", ""));
        });
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.msg_type, "file_paste_dir_resp");
        assert_eq!(resp.status, "ok");
        let parsed: serde_json::Value = serde_json::from_str(&resp.data).unwrap();
        let reported = parsed["dir"].as_str().expect("dir field");
        assert_eq!(reported, expected_dir.to_str().unwrap());
        assert!(expected_dir.is_dir());
        // gitea#33: drop dir is private (0700), shared parent traversable but
        // not listable (0711).
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&expected_dir)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(dir_mode & 0o777, 0o700, "paste dir must be 0700");
            // The shared parent may legitimately exist already (an admin's
            // 1777 dir is deliberately left untouched), so only assert the
            // property we actually rely on: any user can traverse INTO
            // their own subdir.
            let parent_mode = std::fs::metadata(expected_dir.parent().unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                parent_mode & 0o111,
                0o111,
                "omtc parent must stay traversable"
            );
        }
        let _ = std::fs::remove_dir_all(&expected_dir);
    }

    #[cfg(unix)]
    #[test]
    fn file_paste_dir_tightens_preexisting_0755_dir() {
        // gitea#33 (codex F1): a dir left 0755 by older builds (or planted
        // by another user — same uid in tests, the chmod still proves the
        // path) must be tightened, not silently accepted.
        let _serial = PASTE_TESTS_SERIAL.lock().unwrap();
        let dir = std::env::temp_dir().join("omtc").join("legacy-tester");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, mut rx) = setup();
        temp_env::with_vars(
            [("USER", Some("legacy-tester")), ("USERNAME", None)],
            || {
                handle_file_paste_dir(&tx, make_msg("file_paste_dir", ""));
            },
        );
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "ok", "same-uid 0755 dir must be tightened");
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn file_paste_dir_refuses_symlinked_drop_dir() {
        // gitea#33 (codex F1): a symlink at the drop path would steer the
        // upload (and the stale sweep) at another user's tree.
        let _serial = PASTE_TESTS_SERIAL.lock().unwrap();
        let victim = tempfile::TempDir::new().unwrap();
        let omtc_root = std::env::temp_dir().join("omtc");
        std::fs::create_dir_all(&omtc_root).unwrap();
        let link = omtc_root.join("link-tester");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(victim.path(), &link).unwrap();

        let (tx, mut rx) = setup();
        temp_env::with_vars([("USER", Some("link-tester")), ("USERNAME", None)], || {
            handle_file_paste_dir(&tx, make_msg("file_paste_dir", ""));
        });
        let resp = rx.try_recv().expect("expected response");
        assert_eq!(resp.status, "error", "symlinked paste dir must be refused");
        assert!(
            resp.data.contains("symlink"),
            "error should name the symlink refusal, got: {}",
            resp.data
        );
        let _ = std::fs::remove_file(&link);
    }

    #[cfg(unix)]
    #[test]
    fn file_paste_dir_sweeps_files_older_than_24h() {
        // Same TMPDIR/USER reasoning as file_paste_dir_creates_dir_… above.
        let _serial = PASTE_TESTS_SERIAL.lock().unwrap();
        let paste_dir = std::env::temp_dir().join("omtc").join("sweep-tester");
        let _ = std::fs::remove_dir_all(&paste_dir);
        std::fs::create_dir_all(&paste_dir).unwrap();
        let old_path = paste_dir.join("omt-paste-old.png");
        std::fs::write(&old_path, b"old").unwrap();
        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
        let f = std::fs::File::options()
            .append(true)
            .open(&old_path)
            .unwrap();
        f.set_modified(stale).unwrap();
        drop(f);
        std::fs::write(paste_dir.join("omt-paste-fresh.png"), b"fresh").unwrap();

        let (tx, mut rx) = setup();
        temp_env::with_vars([("USER", Some("sweep-tester")), ("USERNAME", None)], || {
            handle_file_paste_dir(&tx, make_msg("file_paste_dir", ""));
        });
        rx.try_recv().expect("expected response");
        assert!(
            !old_path.exists(),
            "48h-old paste file must be swept on paste-dir request"
        );
        assert!(
            paste_dir.join("omt-paste-fresh.png").exists(),
            "fresh paste file must survive the sweep"
        );
        let _ = std::fs::remove_dir_all(&paste_dir);
    }
    #[test]
    fn issue11_large_encoded_text_is_chunked_after_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        let text = "你好世界".repeat(180_000);
        let (encoded, _, _) = encoding_rs::GBK.encode(&text);
        std::fs::write(&path, &encoded).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let mut request = make_msg("file_read", path.to_str().unwrap());
        request.req_id = "read-large".into();
        request.data = "chunked-v1".into();
        handle_file_read(&tx, request);
        drop(tx);
        let mut result = Vec::new();
        let mut count = 0;
        let mut final_seen = false;
        while let Ok(reply) = rx.try_recv() {
            assert!(!final_seen);
            assert_eq!(reply.req_id, "read-large");
            assert_eq!(reply.env, "GBK");
            assert!(reply.data.len() < 180_000);
            result.extend(STANDARD.decode(reply.data).unwrap());
            final_seen = reply.status == "ok";
            count += 1;
        }
        assert!(count > 10 && final_seen);
        assert_eq!(String::from_utf8(result).unwrap(), text);
    }

    #[tokio::test]
    async fn issue11_filesystem_lane_is_bounded_and_does_not_block_executor() {
        let dir = tempfile::tempdir().unwrap();
        let (responses, mut replies) = tokio::sync::mpsc::channel(1);
        responses.send(TerminalMessage::default()).await.unwrap();
        let queue = FileOperationQueue::new(responses);
        let (busy_tx, mut busy_rx) = tokio::sync::mpsc::channel(32);
        let path = dir.path().join("first");
        queue.enqueue(&busy_tx, make_msg("file_mkdir", path.to_str().unwrap()));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !path.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        for _ in 0..65 {
            queue.enqueue(
                &busy_tx,
                make_msg("file_list", dir.path().to_str().unwrap()),
            );
        }
        assert_eq!(busy_rx.recv().await.unwrap().status, "error");
        assert!(replies.recv().await.is_some());
        assert_eq!(replies.recv().await.unwrap().msg_type, "file_mkdir_resp");
        drop(queue);
        while replies.recv().await.is_some() {}
    }

    #[test]
    fn file_read_range_reads_exact_slice_caps_length_and_handles_eof() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let (tx, mut rx) = mpsc::channel(8);
        let mut msg = make_msg("file_read_range", path.to_str().unwrap());
        msg.data = r#"{"offset":100,"length":256}"#.into();
        handle_file_read_range(&tx, msg);
        let resp = rx.try_recv().unwrap();
        assert_eq!(resp.msg_type, "file_read_range_resp");
        assert_eq!(resp.status, "ok");
        let decoded = STANDARD.decode(&resp.data).unwrap();
        assert_eq!(decoded, payload[100..356]);
        let meta: serde_json::Value = serde_json::from_str(&resp.env).unwrap();
        assert_eq!(meta["offset"], 100);
        assert_eq!(meta["length"], 256);
        assert_eq!(meta["total_size"], 4096);

        // Past EOF returns ok with empty payload and total_size.
        let mut eof_msg = make_msg("file_read_range", path.to_str().unwrap());
        eof_msg.data = r#"{"offset":5000,"length":64}"#.into();
        handle_file_read_range(&tx, eof_msg);
        let eof_resp = rx.try_recv().unwrap();
        assert_eq!(eof_resp.status, "ok");
        assert!(eof_resp.data.is_empty());
        let eof_meta: serde_json::Value = serde_json::from_str(&eof_resp.env).unwrap();
        assert_eq!(eof_meta["total_size"], 4096);
        assert_eq!(eof_meta["length"], 0);

        // Zero length is rejected.
        let mut bad_msg = make_msg("file_read_range", path.to_str().unwrap());
        bad_msg.data = r#"{"offset":0,"length":0}"#.into();
        handle_file_read_range(&tx, bad_msg);
        assert_eq!(rx.try_recv().unwrap().status, "error");
    }
}

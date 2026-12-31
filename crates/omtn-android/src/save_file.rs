//! `save_file_*` — the Files tab download bridge (oh-my-term#30). omta hands
//! the shell bytes it already fetched over the WS and the shell places them:
//! Android commits straight into the system Downloads collection through
//! `DownloadsSink` (MediaStore, API 29+, IS_PENDING semantics). Handle
//! lifecycle mirrors ws_proxy's open/send/close dialect:
//! begin → write* → commit/abort, then open/reveal on the committed entry.
//!
//! Trust model is share_text-grade: the bytes arrived over the authenticated
//! WS channel; this bridge adds placement, not verification (the signed
//! pipeline is installer's job). Every command MUST be listed in
//! permissions/omta.toml — the acl_permissions_cover_all_registered_commands
//! test pins permissions ⊇ generate_handler.
//!
//! Android-gated like downloads_sink itself: iOS builds of this crate get
//! no save_file commands, which is what keeps ShellInfo.files_save false
//! there. The display-name sanitizer is duplicated in the omtn-desktop arm;
//! its host test runs in the desktop crate, this one runs on Android
//! targets.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const MAX_PERSISTED_DOWNLOADS: usize = 200;
const HISTORY_FILENAME: &str = "save-file-history.json";

/// A registry entry. While Writing it maps 1:1 onto a live DownloadsSink
/// pending row; after commit the sink handle is gone (MediaStore published
/// the row) and the retained row URI + FINAL display name drive
/// `open_saved` (MediaStore renames on display-name collisions — identity
/// is the URI, never the requested name).
enum Entry {
    Writing {
        sink_handle: String,
        row_uri: String,
        name: String,
        mime: String,
    },
    Committed {
        row_uri: String,
        name: String,
        mime: String,
        committed_at_ms: u64,
    },
}

#[derive(Default)]
pub struct SaveFileState {
    entries: Mutex<HashMap<String, Entry>>,
    loaded: AtomicBool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PersistedEntry {
    handle: String,
    row_uri: String,
    name: String,
    mime: String,
    committed_at_ms: u64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct SaveFileStatus {
    pub exists: bool,
    pub can_open: bool,
    pub can_reveal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_save_handle() -> String {
    let seq = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    format!("sf-{:x}-{:x}-{seq}", now_epoch_ms(), std::process::id())
}

#[allow(dead_code)]
fn history_file_path(app: &tauri::AppHandle) -> Option<PathBuf> {
    use tauri::Manager;
    app.path().app_data_dir().ok().map(|d| d.join(HISTORY_FILENAME))
}

#[allow(dead_code)]
fn load_persisted_into(state: &SaveFileState, history_path: &std::path::Path) {
    let Ok(bytes) = std::fs::read(history_path) else {
        return;
    };
    let Ok(items) = serde_json::from_slice::<Vec<PersistedEntry>>(&bytes) else {
        return;
    };
    let mut entries = state.entries.lock().unwrap();
    for item in items.into_iter().take(MAX_PERSISTED_DOWNLOADS) {
        if item.handle.is_empty() || item.row_uri.is_empty() {
            continue;
        }
        entries.entry(item.handle).or_insert_with(|| Entry::Committed {
            row_uri: item.row_uri,
            name: item.name,
            mime: item.mime,
            committed_at_ms: item.committed_at_ms,
        });
    }
}

#[allow(dead_code)]
fn ensure_loaded(state: &SaveFileState, app: &tauri::AppHandle) {
    if state.loaded.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(path) = history_file_path(app) {
        load_persisted_into(state, &path);
    }
}

#[allow(dead_code)]
fn persist_entries_to(state: &SaveFileState, history_path: &std::path::Path) {
    let mut items: Vec<PersistedEntry> = {
        let entries = state.entries.lock().unwrap();
        entries
            .iter()
            .filter_map(|(handle, entry)| match entry {
                Entry::Committed {
                    row_uri,
                    name,
                    mime,
                    committed_at_ms,
                } => Some(PersistedEntry {
                    handle: handle.clone(),
                    row_uri: row_uri.clone(),
                    name: name.clone(),
                    mime: mime.clone(),
                    committed_at_ms: *committed_at_ms,
                }),
                Entry::Writing { .. } => None,
            })
            .collect()
    };
    items.sort_by(|a, b| b.committed_at_ms.cmp(&a.committed_at_ms));
    items.truncate(MAX_PERSISTED_DOWNLOADS);
    let Ok(json) = serde_json::to_vec(&items) else {
        return;
    };
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = history_path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(mut f) = opts.open(&tmp) {
        use std::io::Write;
        if f.write_all(&json).is_ok() && f.sync_all().is_ok() {
            let _ = std::fs::rename(&tmp, history_path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[allow(dead_code)]
fn persist_entries(state: &SaveFileState, app: &tauri::AppHandle) {
    if let Some(path) = history_file_path(app) {
        persist_entries_to(state, &path);
    }
}

/// Display-name hygiene: omta sends the file's basename, but the page is
/// attacker-adjacent (remote device content) — never let a path component,
/// `..`, or control characters through. MediaStore re-derives its own
/// display name on collision, so dedupe is not this layer's job.
fn sanitize_display_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("file name must not be empty".to_string());
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if base.is_empty() || base == "." || base == ".." {
        return Err(format!("invalid file name: {raw}"));
    }
    if base.len() > 255 {
        return Err("file name too long".to_string());
    }
    if base.chars().any(|c| c.is_control()) {
        return Err("file name contains control characters".to_string());
    }
    Ok(base.to_string())
}

/// #[tauri::command] — start a staged save. Returns the handle for
/// write/commit/abort. The MIME type flows into MediaStore (drives the
/// ACTION_VIEW app choice for "open file"); unknown types are
/// application/octet-stream on the JS side.
#[tauri::command]
pub async fn save_file_begin(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    name: String,
    mime: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let name = sanitize_display_name(&name)?;
    let mime = if mime.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        mime.trim().to_string()
    };
    let handle = next_save_handle();
    let row_uri = crate::downloads_sink::begin(&handle, &name, &mime)?;
    state.entries.lock().unwrap().insert(
        handle.clone(),
        Entry::Writing {
            sink_handle: handle.clone(),
            row_uri,
            name,
            mime,
        },
    );
    Ok(handle)
}

enum DecodedWrite<'a> {
    Borrowed { handle: String, bytes: &'a [u8] },
    Owned { handle: String, bytes: Vec<u8> },
}

impl<'a> DecodedWrite<'a> {
    fn handle(&self) -> &str {
        match self {
            Self::Borrowed { handle, .. } | Self::Owned { handle, .. } => handle,
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Borrowed { bytes, .. } => bytes,
            Self::Owned { bytes, .. } => bytes,
        }
    }
}

fn decode_raw_save_frame(buf: &[u8]) -> Result<(String, &[u8]), String> {
    if buf.len() < 2 {
        return Err("malformed raw save chunk: missing handle length".to_string());
    }
    let handle_len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    if handle_len == 0 || buf.len() < 2 + handle_len {
        return Err("malformed raw save chunk: invalid handle framing".to_string());
    }
    let handle = std::str::from_utf8(&buf[2..2 + handle_len])
        .map_err(|_| "malformed raw save chunk: invalid handle utf-8".to_string())?
        .to_string();
    Ok((handle, &buf[2 + handle_len..]))
}

fn decode_json_byte_array_frame(arr: &[serde_json::Value]) -> Result<(String, Vec<u8>), String> {
    let mut raw = Vec::with_capacity(arr.len());
    for v in arr {
        let b = v
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(|| "malformed json byte array save chunk".to_string())?;
        raw.push(b);
    }
    let (handle, payload) = decode_raw_save_frame(&raw)?;
    Ok((handle, payload.to_vec()))
}

fn decode_write_request<'a>(
    request: &'a tauri::ipc::Request<'a>,
) -> Result<DecodedWrite<'a>, String> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(buf) => {
            if let Some(hdr) = request
                .headers()
                .get("x-save-handle")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
            {
                return Ok(DecodedWrite::Borrowed {
                    handle: hdr.to_string(),
                    bytes: buf.as_slice(),
                });
            }
            let (handle, bytes) = decode_raw_save_frame(buf.as_slice())?;
            Ok(DecodedWrite::Borrowed { handle, bytes })
        }
        tauri::ipc::InvokeBody::Json(serde_json::Value::Array(arr)) => {
            let (handle, bytes) = decode_json_byte_array_frame(arr)?;
            Ok(DecodedWrite::Owned { handle, bytes })
        }
        tauri::ipc::InvokeBody::Json(val) => {
            let handle = val
                .get("handle")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing handle".to_string())?
                .to_string();
            let chunk_b64 = val
                .get("chunkB64")
                .or_else(|| val.get("chunk_b64"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing chunkB64".to_string())?;
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(chunk_b64.as_bytes())
                .map_err(|e| format!("bad base64 chunk: {e}"))?;
            Ok(DecodedWrite::Owned { handle, bytes })
        }
    }
}

/// #[tauri::command] — append one chunk to the pending Downloads row.
/// Supports both Tauri v2 raw binary IPC (zero Base64) and legacy Base64 JSON.
#[tauri::command]
pub async fn save_file_write(
    state: tauri::State<'_, SaveFileState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let payload = decode_write_request(&request)?;
    let handle = payload.handle();
    let sink_handle = {
        let entries = state.entries.lock().unwrap();
        match entries.get(handle) {
            Some(Entry::Writing { sink_handle, .. }) => sink_handle.clone(),
            Some(Entry::Committed { .. }) => return Err("save already committed".to_string()),
            None => return Err("unknown save handle".to_string()),
        }
    };
    let bytes = payload.bytes();
    if bytes.is_empty() {
        return Ok(());
    }
    crate::downloads_sink::write_chunk(&sink_handle, bytes)
}

/// #[tauri::command] — publish the pending Downloads row. Returns the
/// user-visible location ("Download/<final name>" — MediaStore may have
/// renamed the row on a collision). The handle stays usable for open/reveal.
#[tauri::command]
pub async fn save_file_commit(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    handle: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let (sink_handle, row_uri, name, mime) = {
        // PEEK, not remove: if the MediaStore publish below fails, the
        // entry must stay registered as Writing so a follow-up abort can
        // still roll the pending row back (the Kotlin side keeps the row
        // registered on a failed close for exactly that reason).
        let entries = state.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(Entry::Writing {
                sink_handle,
                row_uri,
                name,
                mime,
            }) => (
                sink_handle.clone(),
                row_uri.clone(),
                name.clone(),
                mime.clone(),
            ),
            Some(Entry::Committed { .. }) => return Err("save already committed".to_string()),
            None => return Err("unknown save handle".to_string()),
        }
    };
    let final_name = crate::downloads_sink::finish(&sink_handle, true)?;
    let final_name = if final_name.is_empty() {
        name
    } else {
        final_name
    };
    state.entries.lock().unwrap().insert(
        handle,
        Entry::Committed {
            row_uri,
            name: final_name.clone(),
            mime,
            committed_at_ms: now_epoch_ms(),
        },
    );
    persist_entries(&state, &app);
    Ok(format!("Download/{final_name}"))
}

/// #[tauri::command] — roll the pending row back (user cancel / JS error).
/// Best-effort by contract: an already-committed or unknown handle is Ok —
/// the page calls this from failure paths that must not mask the real error.
#[tauri::command]
pub async fn save_file_abort(
    state: tauri::State<'_, SaveFileState>,
    handle: String,
) -> Result<(), String> {
    let entry = state.entries.lock().unwrap().remove(&handle);
    match entry {
        Some(Entry::Writing { sink_handle, .. }) => {
            let _ = crate::downloads_sink::finish(&sink_handle, false);
            Ok(())
        }
        Some(Entry::Committed { .. }) | None => Ok(()),
    }
}

/// #[tauri::command] — open the committed file with the system viewer
/// (ACTION_VIEW on the retained row URI: identity survives MediaStore
/// collision renames, a display-name lookup would not).
#[tauri::command]
pub async fn save_file_open(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    handle: String,
) -> Result<(), String> {
    ensure_loaded(&state, &app);
    let (row_uri, mime) = {
        let entries = state.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(Entry::Committed { row_uri, mime, .. }) => (row_uri.clone(), mime.clone()),
            Some(Entry::Writing { .. }) => return Err("save not committed yet".to_string()),
            None => return Err("unknown save handle".to_string()),
        }
    };
    if row_uri.is_empty() {
        return Err("saved row uri unavailable".to_string());
    }
    if !crate::downloads_sink::saved_exists(&row_uri) {
        state.entries.lock().unwrap().remove(&handle);
        persist_entries(&state, &app);
        return Err("save_file_not_found: saved file no longer exists".to_string());
    }
    crate::downloads_sink::open_saved(&row_uri, &mime)
}

/// #[tauri::command] — jump to the system Downloads collection (there is no
/// per-path folder to reveal into on Android). Returns the collection label
/// for the page's feedback toast.
#[tauri::command]
pub async fn save_file_reveal(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    handle: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let entries = state.entries.lock().unwrap();
    match entries.get(&handle) {
        Some(Entry::Committed { .. }) => {
            drop(entries);
            crate::downloads_sink::open_downloads()?;
            Ok("Download".to_string())
        }
        Some(Entry::Writing { .. }) => Err("save not committed yet".to_string()),
        None => Err("unknown save handle".to_string()),
    }
}

/// #[tauri::command] — check whether a persisted MediaStore download handle
/// still exists on device so repeat downloads can offer Open / Downloads /
/// Redownload cleanly across app restarts.
#[tauri::command]
pub async fn save_file_exists(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    handle: String,
) -> Result<SaveFileStatus, String> {
    ensure_loaded(&state, &app);
    let committed = {
        let entries = state.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(Entry::Committed { row_uri, name, .. }) => Some((row_uri.clone(), name.clone())),
            _ => None,
        }
    };
    let Some((row_uri, name)) = committed else {
        return Ok(SaveFileStatus {
            exists: false,
            can_open: false,
            can_reveal: false,
            path: None,
        });
    };
    if !crate::downloads_sink::saved_exists(&row_uri) {
        state.entries.lock().unwrap().remove(&handle);
        persist_entries(&state, &app);
        return Ok(SaveFileStatus {
            exists: false,
            can_open: false,
            can_reveal: false,
            path: None,
        });
    }
    Ok(SaveFileStatus {
        exists: true,
        can_open: true,
        can_reveal: true,
        path: Some(format!("Download/{name}")),
    })
}

#[cfg(test)]
mod tests {
    use super::sanitize_display_name;

    #[test]
    fn display_name_strips_paths_and_rejects_traversal() {
        assert_eq!(sanitize_display_name("shot.png").unwrap(), "shot.png");
        assert_eq!(
            sanitize_display_name("/tmp/evil/shot.png").unwrap(),
            "shot.png"
        );
        assert_eq!(
            sanitize_display_name("C:\\tmp\\shot.png").unwrap(),
            "shot.png"
        );
        assert_eq!(sanitize_display_name("  shot.png  ").unwrap(), "shot.png");
        assert!(sanitize_display_name("").is_err());
        assert!(sanitize_display_name("..").is_err());
        assert_eq!(sanitize_display_name("../shot.png").unwrap(), "shot.png");
        assert!(sanitize_display_name("bad\nname").is_err());
    }

    #[test]
    fn persisted_handles_roundtrip_across_restart() {
        use super::{Entry, SaveFileState};
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("save-file-history.json");
        let state1 = SaveFileState::default();
        let handle = super::next_save_handle();
        state1.entries.lock().unwrap().insert(
            handle.clone(),
            Entry::Committed {
                row_uri: "content://media/external/downloads/123".to_string(),
                name: "video.mp4".to_string(),
                mime: "video/mp4".to_string(),
                committed_at_ms: 1_700_000_000_000,
            },
        );
        super::persist_entries_to(&state1, &history);

        let state2 = SaveFileState::default();
        super::load_persisted_into(&state2, &history);
        let entries = state2.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(Entry::Committed {
                row_uri,
                name,
                mime,
                ..
            }) => {
                assert_eq!(row_uri, "content://media/external/downloads/123");
                assert_eq!(name, "video.mp4");
                assert_eq!(mime, "video/mp4");
            }
            _ => panic!("expected persisted Committed entry after reload"),
        }
    }
}

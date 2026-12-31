//! `save_file_*` — the Files tab download bridge (oh-my-term#30), desktop
//! arm. omta hands the shell bytes it already fetched over the WS; this
//! module stages them in the app cache dir and commits into the user's
//! Downloads directory (`dirs::download_dir`, " (n)" dedupe). Handle
//! lifecycle mirrors ws_proxy's open/send/close dialect:
//! begin → write* → commit/abort, then open/reveal on the committed entry.
//!
//! No save dialog: Files downloads land directly (the completion modal with
//! open/reveal/close is the confirmation), same as the Android arm. The
//! APK installer pipeline keeps its dialog — that's a release-channel
//! convention, not this one. Trust model is share_text-grade; every command
//! MUST be listed in permissions/omta.toml (pinned by the
//! acl_permissions_cover_all_commands test in main.rs). One exception to
//! "mechanism only": `save_file_open` refuses file types the system would
//! run as code (issue #16 W5-07, `check_openable`) — the bytes are the
//! page's, and "Open file" is one click.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MAX_PERSISTED_DOWNLOADS: usize = 200;
const HISTORY_FILENAME: &str = "save-file-history.json";

#[derive(Default)]
pub struct SaveFileState {
    entries: Mutex<HashMap<String, Entry>>,
    loaded: AtomicBool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PersistedEntry {
    handle: String,
    profile_id: String,
    path: String,
    name: String,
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

struct Entry {
    /// Issue #18: handles are process-monotonic ("sf-1"), so ownership —
    /// never the guessable id — decides who may write/commit/abort/reveal.
    profile_id: String,
    /// Window that owns the handle; a destroyed window aborts its own
    /// staged writes without touching another window's transfer.
    owner_label: String,
    staging_path: PathBuf,
    /// Open write handle for the staging file while in Writing state: avoids
    /// `open(append) + close` on every `save_file_write` chunk, and on Unix
    /// same-FS commits becomes `committed_handle` directly after `rename`.
    staging_file: Option<Arc<Mutex<std::fs::File>>>,
    name: String,
    /// Carried for shell-shape parity with the Android arm (MediaStore needs
    /// it there); a filesystem placement needs no mime on desktop.
    #[allow(dead_code)]
    mime: String,
    committed_path: Option<PathBuf>,
    /// issue #16 W5-07 (r2/r3): the open file handle the bytes were written
    /// to, KEPT ALIVE after the commit. `save_file_open` re-checks — right
    /// before spawning the system handler — that the committed path still
    /// points at the same file by comparing `fstat(handle)` against
    /// `stat(path)`. This survives ext4's inode reuse (r3, review
    /// omtn-p3d): while OUR handle stays open the old inode cannot be
    /// freed, so a delete-and-recreate at the same path must land on a
    /// different inode and the comparison fails — a (dev,ino) PAIR recorded
    /// at commit time could not tell that apart (the lane's own test went
    /// red on ext4, green only on tmpfs). r3-f (review omtn-p3d-r3 [P2]):
    /// the handle is the identity anchor AND a bounded resource — the
    /// bounded-history reaper ([`release_surplus_handles`]) releases it by
    /// count or age, whichever first; a released entry keeps its PATH for
    /// locating but only opens the containing folder.
    committed_handle: Option<std::fs::File>,
    /// r3-f: when the commit happened — the reaper's clock.
    committed_at: std::time::Instant,
    /// Wall-clock milliseconds when committed (for persisted LRU ordering).
    committed_at_ms: u64,
    /// r3-f: the content SHAPE at commit (size + mtime). An in-place
    /// rewrite keeps the file identity — the handle's metadata still
    /// matches the path — but it changes size or mtime, so a same-identity
    /// content swap cannot ride the identity check into the system handler.
    /// A rewrite that restores BOTH is accepted as undetectable (mtime has
    /// nanosecond resolution; documented residual). Captured on every
    /// platform (r3-g).
    committed_stat: Option<CommittedStat>,
}

/// Size + mtime at commit time — the content SHAPE that an in-place rewrite
/// changes. Compiled on EVERY platform (r3-g, review omtn-p3d-r4 [P1]): the
/// field and its commit-time capture are part of the shared `Entry`, so
/// gating only the type on unix left the Windows build with two E0425s.
/// The identity COMPARISON still differs per platform (Unix: dev+ino from
/// the pinned handle; Windows: the 128-bit volume+file identity from
/// `GetFileInformationByHandleEx(FileIdInfo)`, see [`windows_file_id`]);
/// platforms with neither refuse the direct open.
#[derive(Clone, Copy)]
struct CommittedStat {
    size: u64,
    mtime: Option<std::time::SystemTime>,
}

fn committed_stat_of(file: &std::fs::File) -> Option<CommittedStat> {
    file.metadata().ok().map(|m| CommittedStat {
        size: m.len(),
        mtime: m.modified().ok(),
    })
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

fn history_file_path(app: &tauri::AppHandle) -> Option<PathBuf> {
    use tauri::Manager;
    app.path().app_data_dir().ok().map(|d| d.join(HISTORY_FILENAME))
}

fn load_persisted_into(state: &SaveFileState, history_path: &std::path::Path) {
    let Ok(bytes) = std::fs::read(history_path) else {
        return;
    };
    let Ok(items) = serde_json::from_slice::<Vec<PersistedEntry>>(&bytes) else {
        return;
    };
    let mut entries = state.entries.lock().unwrap();
    let now = std::time::Instant::now();
    for item in items.into_iter().take(MAX_PERSISTED_DOWNLOADS) {
        if item.handle.is_empty() || item.profile_id.is_empty() || item.path.is_empty() {
            continue;
        }
        entries.entry(item.handle).or_insert_with(|| Entry {
            profile_id: item.profile_id,
            owner_label: String::new(),
            staging_path: PathBuf::new(),
            staging_file: None,
            name: item.name,
            mime: String::new(),
            committed_path: Some(PathBuf::from(item.path)),
            committed_handle: None,
            committed_at: now,
            committed_at_ms: item.committed_at_ms,
            committed_stat: None,
        });
    }
}

fn ensure_loaded(state: &SaveFileState, app: &tauri::AppHandle) {
    if state.loaded.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(path) = history_file_path(app) {
        load_persisted_into(state, &path);
    }
}

fn persist_entries_to(state: &SaveFileState, history_path: &std::path::Path) {
    let mut items: Vec<PersistedEntry> = {
        let entries = state.entries.lock().unwrap();
        entries
            .iter()
            .filter_map(|(handle, entry)| {
                let path = entry.committed_path.as_ref()?;
                Some(PersistedEntry {
                    handle: handle.clone(),
                    profile_id: entry.profile_id.clone(),
                    path: path.to_string_lossy().to_string(),
                    name: entry.name.clone(),
                    committed_at_ms: entry.committed_at_ms,
                })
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

fn persist_entries(state: &SaveFileState, app: &tauri::AppHandle) {
    if let Some(path) = history_file_path(app) {
        persist_entries_to(state, &path);
    }
}

/// Register a file published by the native peer receiver. The renderer gets
/// the same profile-bound handle as a Files download, never an opener for
/// an arbitrary path. The receiver supplies the handle it wrote through.
pub(crate) fn remember_peer_download(
    state: &SaveFileState,
    profile_id: &str,
    owner_label: &str,
    path: PathBuf,
    file: Option<std::fs::File>,
) -> String {
    let handle = next_save_handle();
    let now = std::time::Instant::now();
    let committed_stat = file.as_ref().and_then(committed_stat_of);
    state.entries.lock().unwrap().insert(
        handle.clone(),
        Entry {
            profile_id: profile_id.to_string(),
            owner_label: owner_label.to_string(),
            staging_path: PathBuf::new(),
            staging_file: None,
            name: String::new(),
            mime: String::new(),
            committed_path: Some(path),
            committed_handle: file,
            committed_at: now,
            committed_at_ms: now_epoch_ms(),
            committed_stat,
        },
    );
    release_surplus_handles(state, now);
    handle
}

/// r3-f (review omtn-p3d-r3 [P2], resource regression): every commit kept
/// its identity handle open FOREVER — each one an fd in the process table,
/// and on Unix a deleted download's disk space stayed allocated until the
/// process exited. The direct-openable history is now BOUNDED: at most
/// [`MAX_OPEN_COMMITTED_HANDLES`] recent commits keep their handle, and
/// every handle dies at [`COMMITTED_HANDLE_TTL`] age — whichever comes
/// first. A released entry keeps its PATH (locating still works); its
/// click then falls back to the containing folder (identity unverifiable).
const MAX_OPEN_COMMITTED_HANDLES: usize = 16;
const COMMITTED_HANDLE_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

/// Release surplus identity handles: the newest [`MAX_OPEN_COMMITTED_HANDLES`]
/// commits within [`COMMITTED_HANDLE_TTL`] keep theirs; everything older —
/// by count or by age, whichever first — loses the handle (fd closed, disk
/// space reclaimable) and keeps the path. Parameterized over `now` so tests
/// can age entries deterministically.
fn release_surplus_handles(state: &SaveFileState, now: std::time::Instant) {
    let mut entries = state.entries.lock().unwrap();
    // Newest commit first; entries without a live handle are irrelevant.
    let mut committed: Vec<(String, std::time::Instant)> = entries
        .iter()
        .filter_map(|(key, entry)| {
            entry
                .committed_handle
                .as_ref()
                .map(|_| (key.clone(), entry.committed_at))
        })
        .collect();
    committed.sort_by(|a, b| b.1.cmp(&a.1));
    let mut kept = 0usize;
    for (key, at) in committed {
        let expired = now.duration_since(at) >= COMMITTED_HANDLE_TTL;
        let surplus = kept >= MAX_OPEN_COMMITTED_HANDLES;
        if expired || surplus {
            if let Some(entry) = entries.get_mut(&key) {
                entry.committed_handle = None;
            }
        } else {
            kept += 1;
        }
    }
}

/// Two omtn instances share one app_cache_dir; a bare counter would let
/// instance B open-truncate instance A's staging file. The pid scopes the
/// name; the sweep only reclaims files of dead-or-foreign age.
fn staging_prefix() -> String {
    format!("sf-{}-", std::process::id())
}

/// Display-name hygiene shared with the Android arm: the page is
/// attacker-adjacent (remote device content) — never let a path component,
/// `..`, or control characters through. Dedupe against existing files is
/// this platform's job (MediaStore does its own on Android).
///
/// Windows hardening: a single ':' turns the name into a drive-relative
/// path (`C:foo.txt` escapes the Downloads base via PathBuf::join) or an
/// NTFS alternate data stream (`f.txt:ads`); trailing dots/spaces are
/// stripped by Win32 and reserved device names resolve to hardware. All
/// rejected outright — remote-provided names never need those forms.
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
    if base.chars().any(|c| c.is_control() || c == ':') {
        return Err("file name contains control characters or a colon".to_string());
    }
    if base.ends_with('.') || base.ends_with(' ') {
        return Err("file name must not end with a dot or space".to_string());
    }
    let stem = base.split('.').next().unwrap_or(base).to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Err(format!("file name uses a reserved device name: {base}"));
    }
    Ok(base.to_string())
}

/// `shot.png` → `shot (1).png` → `shot (2).png` … (pure, host-tested; the
/// installer pipeline doesn't dedupe because the save dialog owns naming).
fn dedupe_candidate(dir: &std::path::Path, name: &str, counter: u32) -> PathBuf {
    if counter == 0 {
        return dir.join(name);
    }
    let stem = std::path::Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str());
    match ext {
        Some(e) => dir.join(format!("{stem} ({counter}).{e}")),
        None => dir.join(format!("{stem} ({counter})")),
    }
}

/// Atomically CLAIM a Downloads path: create_new is the FS-level
/// compare-and-swap, so two concurrent commits can never both win the same
/// name (the registry mutex cannot help — it is released across the disk
/// I/O). On a lost race the counter increments and the claim retries. The
/// returned File is the claimed target itself: the staged bytes stream
/// into it, and a failed stream leaves a partial file the caller removes.
fn claim_target(dir: &std::path::Path, name: &str) -> Result<(PathBuf, std::fs::File), String> {
    for counter in 0..1000u32 {
        let candidate = dedupe_candidate(dir, name, counter);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // issue #16 W5-07: a file the page filled in is user-only in
        // Downloads too, whatever the umask says (a umask of 0 would
        // otherwise leave it world-writable).
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot create {}: {e}", candidate.display())),
        }
    }
    Err("too many name collisions in Downloads".to_string())
}

fn staging_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("app cache dir unavailable: {e}"))?
        .join("save-file");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

/// issue #16 W5-07 (r2): the staged bytes are page-supplied and in transit,
/// so the staging directory must be a real, current-user-owned 0700
/// directory. A directory left wide by an older shell is tightened; a
/// symlink (or any non-directory) and a foreign-owned directory are REFUSED
/// — the page's transfer fails with a clear error instead of writing
/// page-supplied bytes into a place other users can read.
/// Split out (pure) so the host tests can cover pre-existing directories.
fn ensure_private_dir(dir: &std::path::Path) -> Result<(), String> {
    use std::io::ErrorKind;
    for _ in 0..3 {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    if meta.uid() != current_uid() {
                        return Err(format!(
                            "refusing to use staging dir {}: owned by uid {} (current uid {})",
                            dir.display(),
                            meta.uid(),
                            current_uid()
                        ));
                    }
                    if meta.permissions().mode() & 0o777 != 0o700 {
                        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                            .map_err(|e| format!("cannot tighten staging dir {}: {e}", dir.display()))?;
                    }
                }
                return Ok(());
            }
            // A symlink to a directory does not count as a directory here
            // (symlink_metadata does not follow it).
            Ok(_) => {
                return Err(format!(
                    "refusing to use staging dir {}: not a real directory (symlink or other)",
                    dir.display()
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    // r3 (review omtn-p3d): create_dir_all would make every
                    // newly created intermediate with the DEFAULT mode
                    // (0777 & ~umask). These components hold user data
                    // under them — create the chain 0700 instead (std
                    // applies the mode to each component it mkdirs).
                    let mut builder = std::fs::DirBuilder::new();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        builder.mode(0o700);
                    }
                    builder
                        .recursive(true)
                        .create(parent)
                        .map_err(|e| format!("cannot create staging parent {}: {e}", parent.display()))?;
                }
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(dir) {
                    Ok(()) => return Ok(()),
                    // Lost a create race (another instance made it first):
                    // re-stat and tighten-or-refuse above.
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        return Err(format!("cannot create staging dir {}: {e}", dir.display()))
                    }
                }
            }
            Err(e) => return Err(format!("cannot inspect staging dir {}: {e}", dir.display())),
        }
    }
    Err(format!("staging dir {} kept appearing and disappearing", dir.display()))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::getuid() as u32 }
}

/// Create a NEW staging file, user-only on unix (issue #16 W5-07 r2):
/// `create_new` is the FS-level claim, so an existing file — a leftover
/// from a previous run of the same pid whose counter wrapped, or anything
/// someone else planted — is never adopted (its inode, and with it whatever
/// permissions it carries, would ride into the commit). On a name collision
/// the next candidate is tried. Returns the path actually created, so the
/// registry entry matches the file on disk even after a fallback.
fn create_staging_file(base: &std::path::Path) -> Result<(PathBuf, std::fs::File), String> {
    use std::io::ErrorKind;
    for counter in 0..1000u32 {
        let candidate = match counter {
            0 => base.to_path_buf(),
            n => base.with_extension(format!("part.{n}")),
        };
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!("cannot create staging file {}: {e}", candidate.display()))
            }
        }
    }
    Err("too many staging file name collisions".to_string())
}

/// Is this directory entry one of OUR staging files (including the
/// `.part.N` fallback names [`create_staging_file`] picks on collision)?
fn is_staging_file_name(name: &str) -> bool {
    if !name.starts_with("sf-") {
        return false;
    }
    if name.ends_with(".part") {
        return true;
    }
    match name.rsplit_once(".part.") {
        Some((_, suffix)) => !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// Crash leftovers: a Writing entry's staging file only dies with the
/// process map, so each begin sweeps staging files that (a) belong to THIS
/// pid and are not actively registered (this run crashed earlier or the
/// handle leaked), or (b) are older than a day regardless of owner (a live
/// download never idles that long — omta's transfer watchdog is 30 s; a
/// foreign instance's ACTIVE file is always young, so it survives).
fn sweep_stale_staging(
    dir: &std::path::Path,
    active: &std::collections::HashSet<std::path::PathBuf>,
) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cutoff = now.saturating_sub(24 * 3600);
    let mine = staging_prefix();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if !is_staging_file_name(&name) {
            continue;
        }
        if active.contains(&item.path()) {
            continue;
        }
        let owned_by_this_process = name.starts_with(&mine);
        let age = item
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        // Remove: any staging file of THIS pid with no live registry entry
        // (actives were filtered above — the rest are crash leftovers), or
        // any owner's file older than a day (never a live download).
        let stale = age.is_some_and(|modified| modified < cutoff);
        if owned_by_this_process || stale {
            let _ = std::fs::remove_file(item.path());
        }
    }
}

/// #[tauri::command] — start a staged save. Returns the handle for
/// write/commit/abort.
#[tauri::command]
pub async fn save_file_begin(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    name: String,
    mime: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let profile_id = crate::require_window_profile(&window)?.id;
    let name = sanitize_display_name(&name)?;
    // Carried for shell-shape parity with the Android arm; a filesystem
    // placement needs no mime on desktop.
    let mime = mime.trim().to_string();
    let handle = next_save_handle();
    let dir = staging_dir(&app)?;
    release_surplus_handles(&state, std::time::Instant::now());
    // Sweep + create + register under ONE lock: a snapshot taken before the
    // unlock let a concurrent begin's sweep delete the file this call had
    // just created but not yet registered (issue #18 review P2-12).
    let mut entries = state.entries.lock().unwrap();
    let active: std::collections::HashSet<std::path::PathBuf> =
        entries.values().map(|e| e.staging_path.clone()).collect();
    sweep_stale_staging(&dir, &active);
    let staging_base = dir.join(format!("{}{handle}.part", staging_prefix()));
    // Exclusive create: the path actually created is registered (a collision
    // falls back to `.part.N`, see create_staging_file).
    let (staging_path, staging_file) = create_staging_file(&staging_base)?;
    entries.insert(
        handle.clone(),
        Entry {
            profile_id,
            owner_label: window.label().to_string(),
            staging_path,
            staging_file: Some(Arc::new(Mutex::new(staging_file))),
            name,
            mime,
            committed_path: None,
            committed_handle: None,
            committed_at: std::time::Instant::now(),
            committed_at_ms: 0,
            committed_stat: None,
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

/// Decode a self-contained `[u16 BE handle_len][handle utf-8][payload]` raw frame.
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

/// Defensive decoder for when Tauri falls back from the `ipc://` custom protocol
/// to `window.ipc.postMessage`, which JSON-serializes a `Uint8Array` into an
/// array of byte integers `[0, 5, ...]`.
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

/// Decode a `save_file_write` IPC payload.
/// - Raw binary path (zero Base64 / zero JSON): either `x-save-handle` header
///   with raw body bytes, OR self-contained `[u16 BE handle_len][handle][bytes]`.
/// - Fallback JSON byte-array path: if Tauri's `postMessage` fallback serialized
///   a raw `Uint8Array` frame into `[u8, ...]`.
/// - Legacy JSON path (older omta / mobile): `{ handle, chunkB64 }` (or `chunk_b64`).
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

/// #[tauri::command] — append one chunk to the staged file.
/// Supports both Tauri v2 raw binary IPC (zero Base64) and legacy Base64 JSON.
#[tauri::command]
pub async fn save_file_write(
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let payload = decode_write_request(&request)?;
    let handle = payload.handle();
    let (staging_path, staging_file) = {
        let entries = state.entries.lock().unwrap();
        match entries.get(handle) {
            Some(Entry {
                staging_path,
                staging_file,
                profile_id: owner,
                committed_path: None,
                ..
            }) if *owner == profile_id => (staging_path.clone(), staging_file.clone()),
            Some(_)
                if entries
                    .get(handle)
                    .is_none_or(|e| e.profile_id != profile_id) =>
            {
                return Err("unknown save handle".to_string());
            }
            Some(Entry {
                committed_path: Some(_),
                ..
            }) => return Err("save already committed".to_string()),
            _ => return Err("unknown save handle".to_string()),
        }
    };
    let bytes = payload.bytes();
    if bytes.is_empty() {
        return Ok(());
    }
    use std::io::Write;
    if let Some(file_arc) = staging_file {
        let mut f = file_arc.lock().unwrap();
        f.write_all(bytes)
            .map_err(|e| format!("staging write failed: {e}"))
    } else {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&staging_path)
            .and_then(|mut f| f.write_all(bytes))
            .map_err(|e| format!("staging write failed: {e}"))
    }
}

/// #[tauri::command] — place the staged bytes into Downloads (dedupe " (n)")
/// and drop the staging file. Prefers atomic same-filesystem `rename` on Unix
/// (zero-copy) and falls back to streaming copy across mounts / on Windows.
/// Returns the absolute saved path.
#[tauri::command]
pub async fn save_file_commit(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let profile_id = crate::require_window_profile(&window)?.id;
    let (staging_path, staging_file, name) = {
        let mut entries = state.entries.lock().unwrap();
        match entries.get_mut(&handle) {
            Some(entry) if entry.profile_id == profile_id && entry.committed_path.is_none() => {
                // On Windows, close the staging handle before copy/remove so
                // remove_file cannot fail with sharing violation. On Unix,
                // keep it cloned so a same-FS rename reuses the exact fd.
                #[cfg(not(unix))]
                let sf = entry.staging_file.take();
                #[cfg(unix)]
                let sf = entry.staging_file.clone();
                (entry.staging_path.clone(), sf, entry.name.clone())
            }
            Some(entry) if entry.profile_id != profile_id => {
                return Err("unknown save handle".to_string());
            }
            Some(Entry {
                committed_path: Some(_),
                ..
            }) => return Err("save already committed".to_string()),
            _ => return Err("unknown save handle".to_string()),
        }
    };
    if let Some(ref file_arc) = staging_file {
        file_arc
            .lock()
            .unwrap()
            .sync_all()
            .map_err(|e| format!("cannot flush staging file: {e}"))?;
    }
    let downloads = dirs::download_dir()
        .or_else(dirs::home_dir)
        .ok_or("cannot resolve the Downloads directory")?;
    let (target, mut target_file) = claim_target(&downloads, &name)?;

    #[cfg(unix)]
    let renamed_handle: Option<std::fs::File> = if let Some(ref file_arc) = staging_file {
        match std::fs::rename(&staging_path, &target) {
            Ok(()) => {
                let cloned = file_arc
                    .lock()
                    .unwrap()
                    .try_clone()
                    .map_err(|e| format!("cannot clone committed handle: {e}"))?;
                Some(cloned)
            }
            Err(_) => None,
        }
    } else {
        None
    };
    #[cfg(not(unix))]
    let renamed_handle: Option<std::fs::File> = None;

    let final_handle = if let Some(renamed) = renamed_handle {
        // Same-FS rename replaced our 0-byte placeholder atomically; drop the
        // placeholder fd and pin the renamed staging fd (same inode, 0o600).
        drop(target_file);
        renamed
    } else {
        drop(staging_file);
        let copy_result = (|| -> Result<(), String> {
            let mut staged = std::fs::File::open(&staging_path)
                .map_err(|e| format!("cannot reopen staging file: {e}"))?;
            std::io::copy(&mut staged, &mut target_file)
                .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
            target_file
                .sync_all()
                .map_err(|e| format!("cannot flush {}: {e}", target.display()))?;
            Ok(())
        })();
        if let Err(e) = copy_result {
            // Never leave a claimed-but-partial target behind: drop OUR file,
            // keep the staging bytes (the handle is still Writing, so the page
            // can retry the commit).
            let _ = std::fs::remove_file(&target);
            return Err(e);
        }
        let _ = std::fs::remove_file(&staging_path);
        target_file
    };
    // r3 (issue #16 W5-07): KEEP the handle we wrote through — while it
    // stays open the committed inode cannot be freed and reused, so the
    // pre-open re-check (`fstat(handle)` vs `stat(path)`) cannot be fooled
    // by a delete-and-recreate at the same path, even on ext4 (r2 recorded
    // a bare (dev,ino) pair, which ext4's reuse turned into a false match).
    // r3-f: also pin the content SHAPE (size + mtime) at commit time — the
    // identity check alone cannot see a same-inode in-place rewrite — and
    // stamp the commit time for the bounded-history reaper, which runs now
    // (this commit may itself push older handles out of the window).
    let committed_stat = committed_stat_of(&final_handle);
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&handle) {
        entry.staging_file = None;
        entry.committed_path = Some(target.clone());
        entry.committed_handle = Some(final_handle);
        entry.committed_at = std::time::Instant::now();
        entry.committed_at_ms = now_epoch_ms();
        entry.committed_stat = committed_stat;
    }
    release_surplus_handles(&state, std::time::Instant::now());
    persist_entries(&state, &app);
    Ok(target.to_string_lossy().to_string())
}

/// #[tauri::command] — open the OS native Save File dialog so the user chooses
/// the destination path, write the staged bytes there, and clean up staging.
/// Returns `Ok(None)` when the user cancels the dialog.
#[tauri::command]
pub async fn save_file_commit_as(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<Option<String>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let (staging_path, name) = {
        let entries = state.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(Entry {
                staging_path,
                name,
                profile_id: owner,
                committed_path: None,
                ..
            }) if *owner == profile_id => (staging_path.clone(), name.clone()),
            Some(_)
                if entries
                    .get(&handle)
                    .is_none_or(|e| e.profile_id != profile_id) =>
            {
                return Err("unknown save handle".to_string());
            }
            Some(Entry {
                committed_path: Some(_),
                ..
            }) => return Err("save already committed".to_string()),
            _ => return Err("unknown save handle".to_string()),
        }
    };
    let suggested = name.clone();
    let app_for_dialog = app.clone();
    ensure_loaded(&state, &app);
    let picked = tokio::task::spawn_blocking(move || -> Result<Option<std::path::PathBuf>, String> {
        let mut builder = tauri_plugin_dialog::DialogExt::dialog(&app_for_dialog)
            .file()
            .set_file_name(&suggested);
        if let Some(dl) = dirs::download_dir().or_else(dirs::home_dir) {
            builder = builder.set_directory(dl);
        }
        let Some(file_path) = builder.blocking_save_file() else {
            return Ok(None);
        };
        let path = file_path
            .as_path()
            .ok_or("unsupported save destination")?
            .to_path_buf();
        Ok(Some(path))
    })
    .await
    .map_err(|e| format!("save dialog task failed: {e}"))??;

    let Some(target) = picked else {
        let removed = state.entries.lock().unwrap().remove(&handle);
        drop(removed);
        let _ = std::fs::remove_file(&staging_path);
        return Ok(None);
    };

    if let Some(entry) = state.entries.lock().unwrap().get_mut(&handle) {
        if let Some(sf) = entry.staging_file.take() {
            let _ = sf.lock().unwrap().sync_all();
        }
    }
    let mut target_file = std::fs::File::create(&target)
        .map_err(|e| format!("cannot create {}: {e}", target.display()))?;
    let copy_result = (|| -> Result<(), String> {
        let mut staged = std::fs::File::open(&staging_path)
            .map_err(|e| format!("cannot reopen staging file: {e}"))?;
        std::io::copy(&mut staged, &mut target_file)
            .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
        target_file
            .sync_all()
            .map_err(|e| format!("cannot flush {}: {e}", target.display()))?;
        Ok(())
    })();
    if let Err(e) = copy_result {
        let _ = std::fs::remove_file(&target);
        return Err(e);
    }
    let _ = std::fs::remove_file(&staging_path);
    let committed_stat = committed_stat_of(&target_file);
    if let Some(entry) = state.entries.lock().unwrap().get_mut(&handle) {
        entry.committed_path = Some(target.clone());
        entry.committed_handle = Some(target_file);
        entry.committed_at = std::time::Instant::now();
        entry.committed_at_ms = now_epoch_ms();
        entry.committed_stat = committed_stat;
    }
    release_surplus_handles(&state, std::time::Instant::now());
    persist_entries(&state, &app);
    Ok(Some(target.to_string_lossy().to_string()))
}

/// #[tauri::command] — discard the staged bytes. Best-effort by contract:
/// an already-committed or unknown handle is Ok — the page calls this from
/// failure paths that must not mask the real error. (A committed file is
/// the user's; abort never deletes it.)
#[tauri::command]
pub async fn save_file_abort(
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let entry = {
        let mut entries = state.entries.lock().unwrap();
        match entries.get(&handle) {
            Some(entry) if entry.profile_id == profile_id => entries.remove(&handle),
            // Unknown and foreign handles are the same answer to the page
            // (best-effort contract): never touch another profile's entry.
            _ => None,
        }
    };
    if let Some(mut entry) = entry {
        entry.staging_file = None;
        if entry.committed_path.is_none() {
            let _ = std::fs::remove_file(&entry.staging_path);
        }
    }
    Ok(())
}

/// Stable prefix of the `save_file_open` refusal. The page maps it to a
/// translated message (web/src/js/files.js, `files_saved_open_blocked`);
/// anything else keeps the generic "action failed" toast. (Since the r2
/// rework the command converts a refusal into opening the CONTAINING
/// FOLDER itself, so a new shell rarely surfaces the prefix to the page —
/// the mapping stays for older shells paired with the current page.)
pub const OPEN_BLOCKED_PREFIX: &str = "save_file_open_blocked";

/// issue #16 W5-07 (r2): the DIRECT-OPEN allow-list — the types the product
/// actually needs to hand to the system handler, and nothing else. The
/// first revision used a run-as-code BLOCKLIST, which left two holes the
/// review measured: an extension-less file passes any blocklist, and the
/// OS content-sniffs it anyway (GIO identified a plain extension-less file
/// as text/html — `xdg-open` would have opened it as a web page, where it
/// runs script under file://). With a allow-list, an unknown or missing
/// extension opens the CONTAINING FOLDER instead. Text files are NOT on
/// the list (nothing in the product needs them direct-opened; the folder
/// path covers them) — revisit if the owner asks. svg is deliberately off
/// (script-capable), as is everything the list does not name.
const OPENABLE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "pdf",
];

/// The saved file's extension, lowercased, and NO whitespace trimming
/// (r3, review omtn-p3d): `readme. pdf` carries the extension `" pdf"`,
/// which is not on the allow-list — trimming it away turned a text file
/// into a "PDF" for the opener. `Path::extension` gives the raw tail after
/// the final dot; the case rule stays as r2 left it (ASCII lowercase).
fn committed_extension(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// The gate in front of the opener: `Ok` only for a type on the allow-list.
/// `Err` (prefixed [`OPEN_BLOCKED_PREFIX`]) for everything else. Pure —
/// host-tested without a tauri app.
pub(crate) fn check_openable(path: &std::path::Path) -> Result<(), String> {
    let ext = committed_extension(path);
    if OPENABLE_EXTENSIONS.contains(&ext.as_str()) {
        Ok(())
    } else {
        Err(format!("{OPEN_BLOCKED_PREFIX}: {ext}"))
    }
}

/// r3 (review omtn-p3d): the bytes must match the extension before the
/// system handler gets the file — a page-supplied `t.pdf` full of text
/// must open the folder, never a PDF viewer (the review's GIO verdict for
/// `readme. pdf` was `text/x-readme`). r3-f: reads through the VERIFIED
/// read handle the caller provides (never opens the path itself — the old
/// path-open ran BEFORE the identity checks and would follow a symlink or
/// block on a FIFO swapped into the path). Anything uncertain (empty file,
/// truncated header) counts as NOT matching, and the caller falls back to
/// the folder.
fn content_matches_extension(
    file: &mut std::fs::File,
    ext: &str,
) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 12];
    let read = file
        .take(12)
        .read(&mut buf)
        .unwrap_or(0);
    let b = &buf[..read];
    match ext {
        // PNG's fixed 8-byte signature.
        "png" => read >= 8 && b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        // JPEG starts every variant of its marker structure the same way.
        "jpg" | "jpeg" => read >= 3 && b.starts_with(&[0xFF, 0xD8, 0xFF]),
        "gif" => read >= 6 && (b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")),
        // RIFF container with the WEBP form id at bytes 8..12.
        "webp" => read >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP",
        "bmp" => read >= 2 && b.starts_with(b"BM"),
        "pdf" => read >= 5 && b.starts_with(b"%PDF-"),
        _ => false,
    }
}

/// The whole direct-open decision in one place (r3-f order, review
/// omtn-p3d-r3 [P2]): the extension is on the allow-list
/// ([`check_openable`], pure — no file access), THEN identity and file type
/// are verified from METADATA ([`committed_file_is_intact`] — a symlink or
/// FIFO swapped into the path is refused before anything opens it), and
/// only then are the leading bytes read — through a freshly reopened,
/// identity-verified, no-follow read handle ([`verified_header_matches`]).
/// Anything else opens the CONTAINING FOLDER — one click must not turn
/// page-supplied bytes into code, a local web page, or a mislabeled
/// document, and must not hang on a named pipe either. Host-tested.
fn fit_for_system_handler(
    path: &std::path::Path,
    handle: Option<&std::fs::File>,
    committed_stat: Option<CommittedStat>,
) -> bool {
    check_openable(path).is_ok()
        && verified_header_matches(path, handle, committed_stat).is_ok()
}

/// r3-f order: verify FIRST (metadata only — no path open), then read the
/// header from a verified handle. Wherever the handle is missing or the
/// platform cannot compare file identities, this is Err — folder-only.
/// r3-g (review omtn-p3d-r4 [P1]): Windows performs the file-ID comparison,
/// so it reaches the header check instead of refusing every direct open.
/// r3-h (review omtn-p3d-r5 [P2]): that comparison is the full 128-bit
/// `FileIdInfo` identity, and the content shape comes from the reopened
/// path handle.
fn verified_header_matches(
    path: &std::path::Path,
    handle: Option<&std::fs::File>,
    committed_stat: Option<CommittedStat>,
) -> Result<(), String> {
    // 1. Identity and type, from metadata alone: regular file, not a
    //    symlink, same file as the pinned handle, same size+mtime as at
    //    commit. A missing or unverifiable handle is a refusal — never a
    //    skipped check.
    committed_file_is_intact(path, handle, committed_stat)?;
    // 2. Read the header through a reopen whose identity is re-verified
    //    against the pinned handle before the read (Unix: no-follow,
    //    non-blocking; Windows: read-only reopen + file-ID comparison).
    //    Unverifiable means no read (and no direct open).
    let pinned = handle.ok_or_else(|| {
        format!("{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified")
    })?;
    let mut verified = reopen_verified(path, pinned)?;
    if !content_matches_extension(&mut verified, &committed_extension(path)) {
        return Err(format!(
            "{OPEN_BLOCKED_PREFIX}: the bytes do not match the file name"
        ));
    }
    Ok(())
}

/// Reopen the committed path READ-ONLY with `O_NOFOLLOW` (a symlink swapped
/// in fails the open instead of being followed) and `O_NONBLOCK` (a FIFO
/// swapped in cannot block the open), then prove — via fstat against the
/// pinned handle — that the reopened fd still points at the inode this
/// shell wrote. The window between the metadata check and this reopen is
/// closed by exactly these two flags plus the comparison: a swap to any
/// other regular file lands on a different inode and fails here.
#[cfg(unix)]
fn reopen_verified(path: &std::path::Path, pinned: &std::fs::File) -> Result<std::fs::File, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let reopened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{OPEN_BLOCKED_PREFIX}: cannot re-open the saved file: {e}"))?;
    let written = pinned
        .metadata()
        .map_err(|e| format!("cannot inspect the saved file handle: {e}"))?;
    let now = reopened
        .metadata()
        .map_err(|e| format!("cannot inspect the saved file: {e}"))?;
    if (now.dev(), now.ino()) != (written.dev(), written.ino()) {
        return Err(format!(
            "{OPEN_BLOCKED_PREFIX}: the saved file was replaced after the download"
        ));
    }
    Ok(reopened)
}

/// Windows file identity, the equivalent of (dev, ino).
///
/// r3-h (review omtn-p3d-r5 [P2]): `GetFileInformationByHandle` returns a
/// 64-bit file index. Its documented contract does not guarantee uniqueness
/// on every filesystem — ReFS' unique file ID is 128 bits (FILE_ID_INFO).
/// Comparing two weak 64-bit values cannot strengthen the proof, so the
/// direct open would have been allowed on a volume whose identity is not
/// actually comparable. The stable 128-bit API is
/// `GetFileInformationByHandleEx(FileIdInfo)`; on a volume where it fails
/// (or an old OS) there is no trustworthy identity and the commit stays
/// folder-only — exactly the previous behavior for such volumes.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowsFileId {
    /// ULONGLONG in FILE_ID_INFO (the 32-bit serial of the legacy struct
    /// was the bug's smaller cousin).
    volume: u64,
    /// FILE_ID_128 — the filesystem's own unique file identifier.
    id: [u8; 16],
}

/// Windows file identity through `GetFileInformationByHandleEx(FileIdInfo)`.
/// `None` when the call fails or the volume does not provide a 128-bit
/// identity — unverifiable, never a skipped check.
#[cfg(windows)]
fn windows_file_id(file: &std::fs::File) -> Option<WindowsFileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the handle is owned by `file` and stays open for the call;
    // the out-pointer is a valid, writable struct of the declared type and
    // the size is exactly that struct.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileIdInfo,
            &mut info as *mut FILE_ID_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(WindowsFileId {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
    })
}

/// Windows twin of the Unix reopen: the path open cannot carry
/// `O_NOFOLLOW` here, so the identity check itself is the guard — the
/// reopened handle must resolve to the very file the commit pinned, and
/// only then does the header read happen. A symlink or replaced file fails
/// the comparison; a directory or device fails the earlier metadata check.
#[cfg(windows)]
fn reopen_verified(path: &std::path::Path, pinned: &std::fs::File) -> Result<std::fs::File, String> {
    let reopened = std::fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| format!("{OPEN_BLOCKED_PREFIX}: cannot re-open the saved file: {e}"))?;
    let written = windows_file_id(pinned).ok_or_else(|| {
        format!("{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified")
    })?;
    let now = windows_file_id(&reopened).ok_or_else(|| {
        format!("{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified")
    })?;
    if now != written {
        return Err(format!(
            "{OPEN_BLOCKED_PREFIX}: the saved file was replaced after the download"
        ));
    }
    Ok(reopened)
}

/// Neither Unix nor Windows: no file-identity comparison exists, so the
/// direct open stays OFF. The type must exist here for the cross-platform
/// call sites to compile (r3-g).
#[cfg(all(not(unix), not(windows)))]
fn reopen_verified(
    _path: &std::path::Path,
    _pinned: &std::fs::File,
) -> Result<std::fs::File, String> {
    Err(format!(
        "{OPEN_BLOCKED_PREFIX}: this platform cannot verify the saved file's identity"
    ))
}

/// issue #16 W5-07 (r2): re-check the committed file right before the
/// system handler gets it — still a regular file (a symlink in its place is
/// refused; `symlink_metadata` does not follow links), and on Unix the same
/// inode AND the same content shape the commit left. r3-f: identity is
/// required — a missing or unverifiable handle is a refusal (folder-only),
/// never a skipped check; Windows has no std file-ID API and stays
/// folder-only until one lands. Anything else is NOT opened: the caller
/// falls back to the containing folder or reports the error.
fn committed_file_is_intact(
    path: &std::path::Path,
    handle: Option<&std::fs::File>,
    committed_stat: Option<CommittedStat>,
) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect the saved file: {e}"))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "{OPEN_BLOCKED_PREFIX}: the saved file was replaced by a symlink"
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "{OPEN_BLOCKED_PREFIX}: the saved file is no longer a regular file"
        ));
    }
    // r3 (review omtn-p3d): identity is anchored in the OPEN HANDLE the
    // commit wrote through, not in a (dev,ino) pair recorded at commit
    // time. `fstat(handle)` describes the pinned inode — which cannot be
    // freed while our handle is open — so ext4 handing a delete-and-
    // recreate the SAME (dev,ino) no longer produces a false match: the
    // recreated file is necessarily a different inode.
    //
    // r3-f (review omtn-p3d-r3 [P2]): the handle is REQUIRED — a clone
    // failure or a released (bounded-history) entry means identity cannot
    // be verified, and unverifiable means folder-only. And because an
    // in-place rewrite keeps the inode, the commit-time content shape
    // (size + mtime) must still match too; fstat shows an in-place
    // rewrite's NEW values on BOTH sides of the comparison, so the shape
    // is compared against the COMMIT-TIME snapshot.
    #[cfg(unix)]
    {
        let Some(handle) = handle else {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified"
            ));
        };
        use std::os::unix::fs::MetadataExt;
        let written = handle
            .metadata()
            .map_err(|e| format!("cannot inspect the saved file handle: {e}"))?;
        if (metadata.dev(), metadata.ino()) != (written.dev(), written.ino()) {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file was replaced after the download"
            ));
        }
        let Some(stat) = committed_stat else {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified"
            ));
        };
        if written.len() != stat.size || written.modified().ok() != stat.mtime {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file was modified after the download"
            ));
        }
        Ok(())
    }
    // r3-g (review omtn-p3d-r4 [P1]): Windows compares the file identity
    // through the handle the commit wrote through — the anchor, exactly
    // like the Unix (dev, ino) comparison. r3-h (review omtn-p3d-r5 [P2]):
    // the identity is the filesystem's full 128-bit FileIdInfo (see
    // [`windows_file_id`]), and the content shape is read from the REOPENED
    // path handle — the retained handle proves the target inode, not what
    // the re-resolved path currently contains. A missing handle, a failed
    // query, a mismatched volume/id or a changed size/mtime is a refusal
    // (folder-only), never a skipped check.
    #[cfg(windows)]
    {
        let Some(handle) = handle else {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified"
            ));
        };
        let written = windows_file_id(handle).ok_or_else(|| {
            format!("{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified")
        })?;
        let reopened = std::fs::File::open(path).map_err(|e| {
            format!("{OPEN_BLOCKED_PREFIX}: cannot inspect the saved file: {e}")
        })?;
        let now = windows_file_id(&reopened).ok_or_else(|| {
            format!("{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified")
        })?;
        if now != written {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file was replaced after the download"
            ));
        }
        let Some(stat) = committed_stat else {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file's identity cannot be verified"
            ));
        };
        let reopened_meta = reopened
            .metadata()
            .map_err(|e| format!("cannot inspect the saved file: {e}"))?;
        if reopened_meta.len() != stat.size || reopened_meta.modified().ok() != stat.mtime {
            return Err(format!(
                "{OPEN_BLOCKED_PREFIX}: the saved file was modified after the download"
            ));
        }
        Ok(())
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = (path, handle, committed_stat, metadata);
        Err(format!(
            "{OPEN_BLOCKED_PREFIX}: this platform cannot verify the saved file's identity"
        ))
    }
}

/// The reveal action shared by `save_file_reveal` and the folder fallback of
/// `save_file_open`.
fn spawn_reveal(path: &std::path::Path) -> Result<(), String> {
    let spawned = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
    } else {
        let dir = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
    spawned
        .map(|_| ())
        .map_err(|e| format!("cannot open file manager: {e}"))
}

/// #[tauri::command] — open the committed file with the platform's default
/// handler (`open` / `xdg-open` / `explorer`). Only files that are fit for
/// it ([`fit_for_system_handler`]: allow-listed extension, matching magic
/// bytes, still the file this shell wrote) are handed over; everything
/// else — unknown or missing extension, content that does not match the
/// name, a replaced or linked file — opens the CONTAINING FOLDER instead
/// (issue #16 W5-07: one click must not turn page-supplied bytes into code
/// or a local web page).
#[tauri::command]
pub async fn save_file_open(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<(), String> {
    ensure_loaded(&state, &app);
    let profile_id = crate::require_window_profile(&window)?.id;
    // r3-f: the bounded-history reaper runs here too — a click on an old
    // entry whose handle has aged out falls through to the folder, and the
    // click itself is the natural moment to retire the surplus.
    release_surplus_handles(&state, std::time::Instant::now());
    let (path, committed_handle, committed_stat) = committed_path(&state, &handle, &profile_id)?;
    let still_regular = std::fs::symlink_metadata(&path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false);
    if !still_regular {
        state.entries.lock().unwrap().remove(&handle);
        persist_entries(&state, &app);
        return Err("save_file_not_found: saved file no longer exists".to_string());
    }
    if !fit_for_system_handler(&path, committed_handle.as_ref(), committed_stat) {
        // Not fit for the system handler: the folder is. Reveal it the same
        // way "open folder" does — the file was saved successfully either
        // way, so this stays Ok.
        return spawn_reveal(&path);
    }
    // r3-f (review omtn-p3d-r3 [P2]): one more identity check right before
    // the hand-off — the external handler re-resolves BY PATH, so whatever
    // we hand over must still be the file we wrote at spawn time. Doubt at
    // this last gate means locate-only.
    if committed_file_is_intact(&path, committed_handle.as_ref(), committed_stat).is_err() {
        return spawn_reveal(&path);
    }
    let spawned = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(&path).spawn()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("explorer").arg(&path).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(&path).spawn()
    };
    spawned
        .map(|_| ())
        .map_err(|e| format!("cannot open file: {e}"))
}

/// #[tauri::command] — reveal the committed file in the platform file
/// manager (selecting it where the OS supports it). Returns the containing
/// directory. Same semantics as installer_download_reveal.
#[tauri::command]
pub async fn save_file_reveal(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<String, String> {
    ensure_loaded(&state, &app);
    let profile_id = crate::require_window_profile(&window)?.id;
    let path = committed_path(&state, &handle, &profile_id)?.0;
    let still_regular = std::fs::symlink_metadata(&path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false);
    if !still_regular {
        state.entries.lock().unwrap().remove(&handle);
        persist_entries(&state, &app);
        return Err("save_file_not_found: saved file no longer exists".to_string());
    }
    spawn_reveal(&path)?;
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or(path);
    Ok(dir.to_string_lossy().to_string())
}

fn check_saved_status(
    state: &SaveFileState,
    handle: &str,
    profile_id: &str,
) -> (SaveFileStatus, bool) {
    release_surplus_handles(state, std::time::Instant::now());
    let Ok((path, committed_handle, committed_stat)) = committed_path(state, handle, profile_id)
    else {
        return (
            SaveFileStatus {
                exists: false,
                can_open: false,
                can_reveal: false,
                path: None,
            },
            false,
        );
    };
    let still_regular = std::fs::symlink_metadata(&path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false);
    if !still_regular {
        state.entries.lock().unwrap().remove(handle);
        return (
            SaveFileStatus {
                exists: false,
                can_open: false,
                can_reveal: false,
                path: None,
            },
            true,
        );
    }
    let can_open = fit_for_system_handler(&path, committed_handle.as_ref(), committed_stat);
    (
        SaveFileStatus {
            exists: true,
            can_open,
            can_reveal: true,
            path: Some(path.to_string_lossy().to_string()),
        },
        false,
    )
}

/// #[tauri::command] — inspect whether a shell-issued save handle still exists
/// on disk and what system actions are permitted (`can_open` vs `can_reveal`).
/// Never accepts an arbitrary path from the page.
#[tauri::command]
pub async fn save_file_exists(
    app: tauri::AppHandle,
    state: tauri::State<'_, SaveFileState>,
    window: tauri::WebviewWindow,
    handle: String,
) -> Result<SaveFileStatus, String> {
    ensure_loaded(&state, &app);
    let profile_id = crate::require_window_profile(&window)?.id;
    let (status, pruned) = check_saved_status(&state, &handle, &profile_id);
    if pruned {
        persist_entries(&state, &app);
    }
    Ok(status)
}

fn committed_path(
    state: &SaveFileState,
    handle: &str,
    profile_id: &str,
) -> Result<(PathBuf, Option<std::fs::File>, Option<CommittedStat>), String> {
    let entries = state.entries.lock().unwrap();
    match entries.get(handle) {
        Some(Entry {
            profile_id: owner,
            committed_path: Some(path),
            committed_handle,
            committed_stat,
            ..
        }) if owner == profile_id => {
            // A duplicated fd shares the open file description — the SAME
            // pinned inode — so the caller can verify identity while the
            // entry stays locked behind its own handle. A CLONE FAILURE
            // yields None, which the identity check treats as "cannot
            // verify → folder only" (r3-f: never a skipped check).
            let cloned = committed_handle.as_ref().and_then(|f| f.try_clone().ok());
            Ok((path.clone(), cloned, *committed_stat))
        }
        Some(Entry {
            profile_id: owner,
            committed_path: None,
            ..
        }) if owner == profile_id => Err("save not committed yet".to_string()),
        _ => Err("unknown save handle".to_string()),
    }
}

/// Abort every staged save handle owned by `label` and remove its part file.
/// Called from the window Destroyed handler; another window of the same
/// profile keeps its own transfers.
pub(crate) fn abort_window_handles(state: &SaveFileState, label: &str) {
    let removed: Vec<Entry> = {
        let mut entries = state.entries.lock().unwrap();
        let handles: Vec<String> = entries
            .iter()
            .filter(|(_, entry)| entry.owner_label == label)
            .map(|(handle, _)| handle.clone())
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| entries.remove(&handle))
            .collect()
    };
    for mut entry in removed {
        entry.staging_file = None;
        let _ = std::fs::remove_file(&entry.staging_path);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OPEN_BLOCKED_PREFIX, OPENABLE_EXTENSIONS, check_openable, claim_target,
        committed_file_is_intact, create_staging_file, dedupe_candidate, ensure_private_dir,
        is_staging_file_name, sanitize_display_name,
    };

    fn blocked(path: &std::path::Path) -> bool {
        matches!(check_openable(path), Err(ref e) if e.starts_with(OPEN_BLOCKED_PREFIX))
    }

    #[cfg(unix)]
    #[test]
    fn peer_download_receipt_is_profile_bound_and_preserves_file_identity() {
        use super::{SaveFileState, committed_path, fit_for_system_handler, remember_peer_download};

        let state = SaveFileState::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.pdf");
        std::fs::write(&path, b"%PDF-1.7\n").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let handle =
            remember_peer_download(&state, "profile-1", "terminal-1", path.clone(), Some(file));

        assert!(committed_path(&state, &handle, "profile-2").is_err());
        let (committed, file, stat) = committed_path(&state, &handle, "profile-1").unwrap();
        assert_eq!(committed, path);
        assert!(fit_for_system_handler(&committed, file.as_ref(), stat));
    }

    /// issue #16 W5-07 (r2): the direct-open gate is an ALLOW-LIST — the
    /// product's real list is bitmap images plus pdf, and everything else
    /// (programs and scripts, web pages incl. svg, text, archives, and any
    /// file WITHOUT an extension) is refused so the command opens the
    /// containing folder instead. The old blocklist let extension-less
    /// files through, and the OS content-sniffs those anyway (the review's
    /// GIO sample: text/html → opened as a local web page).
    #[test]
    fn open_is_an_allow_list_and_extension_less_files_never_open() {
        for name in [
            "shot.png", "photo.JPG", "scan.jpeg", "anim.gif", "pic.webp", "shot.bmp",
            "doc.PDF", "report.pdf",
        ] {
            assert!(
                check_openable(std::path::Path::new(name)).is_ok(),
                "{name} must stay direct-openable"
            );
        }
        // Programs / scripts / installers on every platform …
        for name in [
            "evil.bat", "evil.exe", "evil.ps1", "evil.msi", "evil.lnk", "tool.scpt",
            "run.command", "setup.pkg", "app.desktop", "run.sh", "pkg.deb", "tool.py",
        ] {
            assert!(blocked(std::path::Path::new(name)), "{name} must be refused");
        }
        // Web pages — including svg (script-capable) …
        for name in [
            "report.html", "page.mht", "logo.svg", "page.xhtml",
        ] {
            assert!(blocked(std::path::Path::new(name)), "{name} must be refused");
        }
        // Text and everything not on the product's list …
        for name in [
            "notes.txt", "data.csv", "archive.zip", "video.mp4", "song.mp3", "book.epub",
            "app.js.bak",
        ] {
            assert!(blocked(std::path::Path::new(name)), "{name} must be refused");
        }
        // … and above all: NO extension → never handed to the system
        // handler (this is the hole the review measured).
        for name in ["README", "no-extension", ".hidden", "download"] {
            assert!(
                blocked(std::path::Path::new(name)),
                "{name}: an extension-less file must never be direct-opened"
            );
        }
        // The refusal names the extension the page saved the file under.
        let err = check_openable(std::path::Path::new("evil.bat"))
            .expect_err("bat must be refused");
        assert!(err.ends_with("bat"), "unexpected: {err}");
        // The allow-list itself stays small and executable-free.
        assert!(OPENABLE_EXTENSIONS.iter().all(|e| e.len() <= 4));
    }

    /// r3-h (review omtn-p3d-r5 [P2]): Windows file identity must be the
    /// filesystem's full 128-bit `FileIdInfo` — the legacy 64-bit file
    /// index is not documented as unique (ReFS' id does not fit in 64
    /// bits), and comparing two weak values cannot strengthen the proof.
    /// The content shape must come from the REOPENED path handle, not the
    /// retained one. The Windows code cannot execute on this host; the
    /// target type-check covers compilation, this pin keeps the capability
    /// from silently regressing to the smaller API or the wrong handle.
    #[test]
    fn windows_identity_uses_the_full_file_id_and_the_reopened_shape() {
        let source = include_str!("save_file.rs");
        let id_body = source
            .split("fn windows_file_id(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("windows_file_id should be defined");
        assert!(
            id_body.contains("GetFileInformationByHandleEx") && id_body.contains("FileIdInfo"),
            "the 128-bit FileIdInfo API is required:\n{id_body}"
        );
        assert!(
            !id_body.contains("BY_HANDLE_FILE_INFORMATION"),
            "the legacy 64-bit index must not come back:\n{id_body}"
        );
        assert!(
            source.contains("id: [u8; 16]"),
            "the identity must carry the full 128-bit file id"
        );
        let intact = source
            .split("fn committed_file_is_intact(")
            .nth(1)
            .and_then(|tail| tail.split("/// The reveal action shared").next())
            .expect("committed_file_is_intact should be defined");
        let windows_branch = intact
            .split("#[cfg(windows)]")
            .nth(1)
            .expect("the Windows identity branch should be present");
        assert!(
            windows_branch.contains("let reopened = std::fs::File::open(path)"),
            "Windows must reopen the path for the identity check:\n{windows_branch}"
        );
        assert!(
            windows_branch.contains("windows_file_id(&reopened)"),
            "the reopened handle must be what is compared:\n{windows_branch}"
        );
        assert!(
            windows_branch.contains("reopened_meta.len() != stat.size"),
            "the content shape must come from the reopened handle, not the retained one:\n{windows_branch}"
        );
    }

    /// The pin of the wiring — the fit decision (allow-listed extension +
    /// matching magic bytes + intact-file re-check) runs inside
    /// `save_file_open` BEFORE the opener is spawned, and a refusal
    /// converts into the folder reveal (same source-level technique as the
    /// CSP pin test in main.rs). r3: the three checks moved into
    /// `fit_for_system_handler`; the pin follows them there.
    #[test]
    fn save_file_open_gates_before_spawning_the_opener() {
        let source = include_str!("save_file.rs");
        let body = source
            .split("pub async fn save_file_open(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("save_file_open should be defined");
        let code: Vec<&str> = body
            .lines()
            .take_while(|line| !line.contains("/// #[tauri::command]"))
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        let fit = code
            .iter()
            .position(|line| line.contains("fit_for_system_handler("))
            .expect("save_file_open must consult the fit decision");
        let spawn = code
            .iter()
            .position(|line| line.contains(".spawn()"))
            .expect("save_file_open spawns the opener");
        let folder = code
            .iter()
            .position(|line| line.contains("spawn_reveal(&path)"))
            .expect("a refusal must convert into opening the folder");
        assert!(
            fit < spawn && fit < folder,
            "the fit decision must run before both the opener and the folder fallback:\n{}",
            code.join("\n")
        );
        // The decision itself and its r3-f order: allow-list (pure) →
        // identity/type from METADATA → bytes read from a VERIFIED
        // handle. The pre-r3-f order opened the PATH for the header check
        // before identity ran, so a FIFO swapped into the path could hang
        // the click and a symlink was followed first.
        let fit_body = source
            .split("fn fit_for_system_handler(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("fit_for_system_handler should be defined");
        let allow = fit_body
            .find("check_openable(path)")
            .expect("the allow-list must be checked");
        let verified = fit_body
            .find("verified_header_matches(path")
            .expect("the identity-then-read gate must stay in the decision");
        assert!(
            allow < verified,
            "the decision order must be allow-list → verified identity/header:\n{fit_body}"
        );
        let gate_body = source
            .split("fn verified_header_matches(")
            .nth(1)
            .and_then(|tail| tail.split("\n#[cfg(unix)]").next())
            .and_then(|head| head.split("\nfn reopen_verified").next())
            .expect("verified_header_matches should be defined");
        let intact = gate_body
            .find("committed_file_is_intact(path")
            .expect("identity must be verified from metadata");
        let magic = gate_body
            .find("content_matches_extension(&mut verified")
            .expect("the header must be read from the verified handle");
        assert!(
            intact < magic,
            "identity/type MUST be verified before anything reads the file:\n{gate_body}"
        );
        // And the command re-verifies right before the hand-off: the
        // external handler resolves BY PATH.
        let final_gate = source
            .split("pub async fn save_file_open(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("save_file_open should be defined");
        assert!(
            final_gate.contains("committed_file_is_intact(&path, committed_handle.as_ref(), committed_stat)"),
            "the identity check must run again right before the system hand-off"
        );
    }

    /// r3 (review omtn-p3d): the FULL extension decides — whitespace INSIDE
    /// the extension is not trimmed away. `readme. pdf` keeps its space
    /// after sanitize (only the name's ends are trimmed), so its extension
    /// is `" pdf"` — not on the allow-list, folder instead of a PDF viewer.
    /// (Whitespace in the STEM is irrelevant: `thing .png` is a png.)
    #[test]
    fn the_full_extension_decides_without_internal_trimming() {
        use super::committed_extension;
        assert_eq!(committed_extension(std::path::Path::new("readme. pdf")), " pdf");
        assert!(blocked(std::path::Path::new("readme. pdf")), "\" pdf\" is not pdf");
        assert!(blocked(std::path::Path::new("notes.p df")));
        // Whitespace in the STEM is irrelevant to the allow-list:
        assert!(check_openable(std::path::Path::new("thing .png")).is_ok());
        // Case handling stays as before (ASCII lowercase only)…
        assert!(check_openable(std::path::Path::new("a.PnG")).is_ok());
        // …and a multi-dot name still lands on its LAST extension.
        assert!(check_openable(std::path::Path::new("archive.tar.png")).is_ok());
    }

    /// r3 (review omtn-p3d): newly created PARENT components of the staging
    /// dir are 0700 too — create_dir_all would have used the default mode
    /// (0777 & ~umask) for every intermediate it mkdirs, leaving the chain
    /// world-readable until something tightened the leaf. (Pre-existing
    /// intermediates are NOT tightened here — they sit under $HOME and are
    /// documented in the lane summary's 顺手发现.)
    #[cfg(unix)]
    #[test]
    fn staging_parents_are_created_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("omt-staging-parents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let deep = base.join("a/b/c/save-file");
        ensure_private_dir(&deep).unwrap();
        for rel in ["a", "a/b", "a/b/c", "a/b/c/save-file"] {
            let mode = std::fs::symlink_metadata(base.join(rel))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "component {rel} must be 0700, got {mode:o}");
        }
        // And the leaf stays private across the tighten path when it
        // pre-exists wide.
        std::fs::set_permissions(base.join("a/b/c/save-file"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        ensure_private_dir(&deep).unwrap();
        let mode = std::fs::symlink_metadata(&deep).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "a pre-existing wide leaf is tightened");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// r3 (review omtn-p3d): the leading bytes must match the extension
    /// before a direct open — text named `t.pdf` opens the FOLDER, never a
    /// PDF viewer; the real types still direct-open; uncertain (empty,
    /// truncated header) never opens. r3-f: every positive case goes
    /// through a real commit-shaped fixture (open handle + commit-time
    /// shape) — the review caught the old test passing `None` and still
    /// expecting direct-open, which the new unverifiable-identity rule
    /// refuses.
    #[cfg(unix)]
    #[test]
    fn the_bytes_must_match_the_extension_before_a_direct_open() {
        use super::{committed_stat_of, fit_for_system_handler};
        let dir = std::env::temp_dir().join(format!("omt-save-magic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let commit = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            let mut file = std::fs::File::create(&path).unwrap();
            std::io::Write::write_all(&mut file, bytes).unwrap();
            file.sync_all().unwrap();
            let stat = committed_stat_of(&file);
            (path, file, stat)
        };
        // Allow-listed extension, wrong bytes → folder fallback.
        let (p, h, s) = commit("t.pdf", b"plain text");
        assert!(!fit_for_system_handler(&p, Some(&h), s));
        let (p, h, s) = commit("x.png", b"\x89PNG-rubbish!");
        assert!(!fit_for_system_handler(&p, Some(&h), s));
        let (p, h, s) = commit("y.gif", b"GIF89x nope");
        assert!(!fit_for_system_handler(&p, Some(&h), s));
        // The real types still match.
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        for (name, bytes) in [
            ("ok.png", &png[..]),
            ("ok.jpg", &[0xFF, 0xD8, 0xFF, 0xE0]),
            ("ok.jpeg", &[0xFF, 0xD8, 0xFF, 0x00]),
            ("ok.gif", b"GIF89a\x01\x00"),
            ("old.gif", b"GIF87a\x01\x00"),
            ("ok.webp", b"RIFF\x24\x00\x00\x00WEBP"),
            ("ok.bmp", b"BM\x36\x00\x00"),
            ("ok.pdf", b"%PDF-1.7\nreal"),
        ] {
            let (p, h, s) = commit(name, bytes);
            assert!(
                fit_for_system_handler(&p, Some(&h), s),
                "{name} with its real magic must direct-open"
            );
        }
        // Uncertain = no match: empty file, truncated magic.
        for (name, bytes) in [
            ("empty.pdf", &b""[..]),
            ("short.pdf", b"%PD"),
            ("short.webp", b"RIFF\x00\x00"),
        ] {
            let (p, h, s) = commit(name, bytes);
            assert!(!fit_for_system_handler(&p, Some(&h), s), "{name}");
        }
        // Not on the allow-list at all — folder, magic or not.
        let (p, h, s) = commit("run.sh", b"#!/bin/sh\n");
        assert!(!fit_for_system_handler(&p, Some(&h), s));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): a missing handle — a clone failure in
    /// [`super::committed_path`], or an entry whose identity handle the
    /// bounded-history reaper released — cannot verify identity, and
    /// unverifiable means FOLDER ONLY. On the non-unix hosts (no std
    /// file-ID API yet) the verdict is the same even WITH a handle: direct
    /// open stays off until a file-ID comparison lands.
    #[test]
    fn an_unverifiable_identity_opens_the_folder_only() {
        use super::fit_for_system_handler;
        let dir = std::env::temp_dir().join(format!("omt-save-unverif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        let path = dir.join("shot.png");
        std::fs::write(&path, png).unwrap();
        // No handle, no shape: folder only, whatever the bytes look like.
        assert!(!fit_for_system_handler(&path, None, None));
        #[cfg(unix)]
        {
            // Even a REAL handle cannot vouch for a commit it did not make:
            // no commit-time shape is on record.
            let file = std::fs::File::open(&path).unwrap();
            assert!(!fit_for_system_handler(&path, Some(&file), None));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): an IN-PLACE rewrite keeps the inode —
    /// the handle's fstat still matches the path — so identity alone cannot
    /// see it. The commit-time content shape (size + mtime) does: the
    /// appended junk changes both while the PNG header stays intact, and
    /// the file is locate-only.
    #[cfg(unix)]
    #[test]
    fn an_in_place_rewrite_opens_the_folder_only() {
        use super::{committed_stat_of, fit_for_system_handler};
        let dir = std::env::temp_dir().join(format!("omt-save-inplace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        let mut file = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut file, &png).unwrap();
        file.sync_all().unwrap();
        let stat = committed_stat_of(&file);
        assert!(fit_for_system_handler(&path, Some(&file), stat));
        // Same inode, same header, more bytes: still NOT opened.
        {
            use std::io::Write;
            let mut appender = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            appender.write_all(b"trailing junk").unwrap();
            appender.sync_all().unwrap();
        }
        assert!(
            !fit_for_system_handler(&path, Some(&file), stat),
            "an in-place rewrite must not ride the identity check into the handler"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2], resource regression): the
    /// direct-openable history is bounded by COUNT and AGE, whichever
    /// first — surplus entries keep their PATH for locating but lose the
    /// identity handle (fd closed, disk space reclaimable on delete).
    #[test]
    fn the_direct_openable_history_is_bounded_by_count_and_age() {
        use super::{
            Entry, SaveFileState, committed_stat_of, release_surplus_handles,
            COMMITTED_HANDLE_TTL, MAX_OPEN_COMMITTED_HANDLES,
        };
        let dir = std::env::temp_dir().join(format!("omt-save-handles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = SaveFileState::default();
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        let mut now = std::time::Instant::now();
        for i in 0..MAX_OPEN_COMMITTED_HANDLES + 2 {
            let path = dir.join(format!("shot{i}.png"));
            let mut file = std::fs::File::create(&path).unwrap();
            std::io::Write::write_all(&mut file, &png).unwrap();
            file.sync_all().unwrap();
            #[cfg(unix)]
            let stat = committed_stat_of(&file);
            #[cfg(not(unix))]
            let stat = None;
            state.entries.lock().unwrap().insert(
                format!("h{i}"),
                Entry {
                    profile_id: crate::omtn_profiles::DEFAULT_PROFILE_ID.to_string(),
                    owner_label: "test-window".to_string(),
                    staging_path: path.clone(),
                    staging_file: None,
                    name: format!("shot{i}.png"),
                    mime: String::new(),
                    committed_path: Some(path),
                    committed_handle: Some(file),
                    committed_at: now,
                    committed_at_ms: i as u64,
                    committed_stat: stat,
                },
            );
            now = std::time::Instant::now();
        }
        release_surplus_handles(&state, now);
        let entries = state.entries.lock().unwrap();
        // The OLDEST two (beyond the count cap) lost their handles…
        for i in 0..2 {
            let entry = entries.get(&format!("h{i}")).unwrap();
            assert!(
                entry.committed_handle.is_none(),
                "h{i} is beyond the count cap: its handle must be released"
            );
            // …but keep the path: locating still works.
            assert!(
                entry.committed_path.is_some(),
                "h{i} must keep its path for locating"
            );
        }
        // The newest cap-worth keep theirs.
        for i in 2..MAX_OPEN_COMMITTED_HANDLES + 2 {
            let entry = entries.get(&format!("h{i}")).unwrap();
            assert!(entry.committed_handle.is_some(), "h{i} is within the cap");
        }
        drop(entries);
        // And the AGE cap retires an entry even inside the count window.
        let aged = now
            .checked_sub(COMMITTED_HANDLE_TTL)
            .expect("the test clock must reach back past the TTL");
        let newest = format!("h{}", MAX_OPEN_COMMITTED_HANDLES + 1);
        state
            .entries
            .lock()
            .unwrap()
            .get_mut(&newest)
            .unwrap()
            .committed_at = aged;
        release_surplus_handles(&state, now);
        assert!(
            state
                .entries
                .lock()
                .unwrap()
                .get(&newest)
                .unwrap()
                .committed_handle
                .is_none(),
            "a commit older than the TTL must lose its handle even within the count cap"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): a FIFO swapped into the committed
    /// path must neither hang the click nor get opened — the identity and
    /// type checks run on METADATA before anything opens the path. The
    /// assertion is completion-within-a-bound: the pre-r3-f order opened
    /// the path FIRST and blocked here.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_file_cannot_block_or_trap_the_click() {
        use super::{committed_stat_of, fit_for_system_handler};
        let dir = std::env::temp_dir().join(format!("omt-save-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.pdf");
        let mut file = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut file, b"%PDF-1.7\nreal").unwrap();
        file.sync_all().unwrap();
        let stat = committed_stat_of(&file);
        // Swap in a FIFO under the same name.
        std::fs::remove_file(&path).unwrap();
        // No nix crate here: spawn `mkfifo` (a coreutils one-liner). A
        // platform without it has nothing to test.
        let fifo_ok = matches!(
            std::process::Command::new("mkfifo").arg(&path).status(),
            Ok(s) if s.success()
        );
        if fifo_ok {
            let verdict = std::sync::mpsc::channel();
            let path2 = path.clone();
            std::thread::spawn(move || {
                let _ = verdict.0.send(fit_for_system_handler(&path2, Some(&file), stat));
            });
            let verdict = verdict.1;
            assert!(
                matches!(
                    verdict.recv_timeout(std::time::Duration::from_secs(5)),
                    Ok(false)
                ),
                "a FIFO in place of the file must be refused promptly, not block the click"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The re-check refuses the ways a committed path can stop being the
    /// file we wrote: replaced (inode differs), relinked to a symlink, or
    /// turned into a directory. r3 (review omtn-p3d): identity is anchored
    /// in the OPEN HANDLE, so a delete-and-recreate at the same path is
    /// caught even where ext4 hands the recreated file the SAME (dev,ino) —
    /// the old inode cannot be freed while the commit's handle is open, and
    /// the comparison is `fstat(handle)` vs `stat(path)`. (r2 recorded the
    /// pair at commit time and this exact scenario went red on ext4, green
    /// on tmpfs; this test must stay green on BOTH — the final matrix runs
    /// it on each.)
    #[cfg(unix)]
    #[test]
    fn a_replaced_committed_file_is_not_opened() {
        use super::{committed_stat_of, fit_for_system_handler};
        let dir = std::env::temp_dir().join(format!("omt-save-intact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut committed = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut committed, &png).unwrap();
        committed.sync_all().unwrap();
        let stat = committed_stat_of(&committed);
        let committed = committed; // immutable from here — the pinned inode
        assert_eq!(committed_file_is_intact(&path, Some(&committed), stat), Ok(()));
        assert!(fit_for_system_handler(&path, Some(&committed), stat));

        // Replaced by a DIFFERENT file at the same path: even if the FS
        // reuses the inode (ext4 does after a real delete), the pinned
        // inode differs — refuse.
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, b"attacker bytes").unwrap();
        assert!(committed_file_is_intact(&path, Some(&committed), stat).is_err());
        assert!(!fit_for_system_handler(&path, Some(&committed), stat));

        // Replaced by a symlink to something that would open fine — the
        // link itself is the refusal, no matter where it points. (r3-f: the
        // symlink is refused BEFORE any open — the header read goes through
        // a no-follow reopen, never the path.)
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink("/etc/hostname", &path).unwrap();
        assert!(committed_file_is_intact(&path, Some(&committed), stat).is_err());

        // A directory in its place: not a regular file.
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir(&path).unwrap();
        assert!(committed_file_is_intact(&path, Some(&committed), stat).is_err());

        // The file gone entirely: nothing to open, folder instead.
        let _ = std::fs::remove_dir_all(&dir);
        assert!(committed_file_is_intact(&path, Some(&committed), stat).is_err());
    }

    /// issue #16 W5-07 (r2): a staging directory an OLDER shell left wide
    /// (or the umask diluted) is tightened to 0700 before anything lands in
    /// it; a symlink in its place and a foreign-owned directory are refused
    /// outright — the page's transfer fails instead of writing bytes where
    /// other users can read them.
    #[cfg(unix)]
    #[test]
    fn staging_dir_is_tightened_or_refused() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let base = std::env::temp_dir().join(format!("omt-save-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // Pre-existing wide dir → tightened, and usable afterwards.
        let wide = base.join("wide");
        std::fs::create_dir(&wide).unwrap();
        std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&wide).unwrap();
        let mode = std::fs::metadata(&wide).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "a pre-existing staging dir must end up 0700");

        // A symlink where the dir should be → refused, target untouched.
        let real = base.join("elsewhere");
        std::fs::create_dir(&real).unwrap();
        let link = base.join("linked");
        symlink(&real, &link).unwrap();
        let err = ensure_private_dir(&link).unwrap_err();
        assert!(err.contains("refusing"), "{err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// issue #16 W5-07 (r2): the staging file is claimed EXCLUSIVELY — an
    /// existing file at the base name (old leftover, planted, wide-mode) is
    /// never adopted; the next name is created instead, user-only, and
    /// reported back so the registry entry matches the file on disk.
    #[cfg(unix)]
    #[test]
    fn staging_file_claims_a_fresh_inode_on_collision() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("omt-save-collide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("sf-1-1.part");
        // A wide-mode leftover exactly where the next staging file would go.
        std::fs::write(&base, b"stale bytes").unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o666)).unwrap();

        let (created, file) = create_staging_file(&base).unwrap();
        drop(file);
        assert_ne!(created, base, "the leftover file must not be adopted");
        assert!(is_staging_file_name(created.file_name().unwrap().to_str().unwrap()));
        let mode = std::fs::metadata(&created).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the fresh staging file must be user-only");
        // The stale file kept its bytes and its (still wide) mode — it was
        // never opened for writing.
        assert_eq!(std::fs::read(&base).unwrap(), b"stale bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// issue #16 W5-07: files the page filled in are user-only on disk —
    /// the staging copy (app cache) and the committed copy in Downloads.
    #[cfg(unix)]
    #[test]
    fn staged_and_committed_files_are_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("omt-save-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (path, staging) = create_staging_file(&dir.join("sf-1.part")).unwrap();
        drop(staging);
        let mode = |p: &std::path::Path| {
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777
        };
        assert_eq!(path, dir.join("sf-1.part"));
        assert_eq!(mode(&dir.join("sf-1.part")), 0o600, "staging file");

        let (target, file) = claim_target(&dir, "shot.png").unwrap();
        drop(file);
        assert_eq!(mode(&target), 0o600, "committed Downloads file");
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        assert!(sanitize_display_name("").is_err());
        assert!(sanitize_display_name("..").is_err());
        assert_eq!(sanitize_display_name("../shot.png").unwrap(), "shot.png");
        assert!(sanitize_display_name("bad\nname").is_err());
    }

    #[test]
    fn dedupe_appends_counter_before_extension() {
        let dir = std::env::temp_dir().join(format!("omt-dedupe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(dedupe_candidate(&dir, "shot.png", 0), dir.join("shot.png"));
        assert_eq!(
            dedupe_candidate(&dir, "shot.png", 1),
            dir.join("shot (1).png")
        );
        assert_eq!(
            dedupe_candidate(&dir, "shot.png", 2),
            dir.join("shot (2).png")
        );
        // No extension: counter goes on the stem.
        assert_eq!(dedupe_candidate(&dir, "README", 1), dir.join("README (1)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizer_rejects_windows_special_forms() {
        assert!(sanitize_display_name("C:download.txt").is_err());
        assert!(sanitize_display_name("report.txt:payload").is_err());
        // A trailing DOT survives the leading trim and is rejected; a
        // trailing space never gets here (trim strips it first).
        assert!(sanitize_display_name("name.").is_err());
        assert!(sanitize_display_name("name . ").is_err());
        assert!(sanitize_display_name("CON").is_err());
        assert!(sanitize_display_name("com1.zip").is_err());
        assert!(sanitize_display_name("shot.png").is_ok());
    }

    #[test]
    fn decode_raw_save_frame_parses_valid_and_rejects_malformed() {
        use super::decode_raw_save_frame;
        let handle = b"sf-42";
        let payload = b"hello binary world";
        let mut frame = Vec::new();
        frame.extend_from_slice(&(handle.len() as u16).to_be_bytes());
        frame.extend_from_slice(handle);
        frame.extend_from_slice(payload);

        let (parsed_handle, parsed_bytes) = decode_raw_save_frame(&frame).unwrap();
        assert_eq!(parsed_handle, "sf-42");
        assert_eq!(parsed_bytes, payload);

        // Empty payload is allowed.
        let mut empty_frame = Vec::new();
        empty_frame.extend_from_slice(&(handle.len() as u16).to_be_bytes());
        empty_frame.extend_from_slice(handle);
        let (h2, b2) = decode_raw_save_frame(&empty_frame).unwrap();
        assert_eq!(h2, "sf-42");
        assert!(b2.is_empty());

        // Malformed inputs rejected cleanly.
        assert!(decode_raw_save_frame(&[]).is_err());
        assert!(decode_raw_save_frame(&[0, 0]).is_err());
        assert!(decode_raw_save_frame(&[0, 10, b'a', b'b']).is_err());
        assert!(decode_raw_save_frame(&[0, 2, 0xff, 0xfe]).is_err());

        // Defensive JSON byte-array fallback (Tauri postMessage serialization of Uint8Array).
        let arr: Vec<serde_json::Value> = frame.iter().map(|&b| serde_json::json!(b)).collect();
        let (jh, jb) = super::decode_json_byte_array_frame(&arr).unwrap();
        assert_eq!(jh, "sf-42");
        assert_eq!(jb, payload);
    }

    #[test]
    fn persisted_handles_survive_restart_for_reveal_only_and_prune_when_deleted() {
        use super::{Entry, SaveFileState};
        use std::path::PathBuf;
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("save-file-history.json");
        let file_path = dir.path().join("report.pdf");
        std::fs::write(&file_path, b"%PDF-1.7\nhello").unwrap();

        let state1 = SaveFileState::default();
        let handle = super::next_save_handle();
        state1.entries.lock().unwrap().insert(
            handle.clone(),
            Entry {
                profile_id: "prof-a".to_string(),
                owner_label: "main".to_string(),
                staging_path: PathBuf::new(),
                staging_file: None,
                name: "report.pdf".to_string(),
                mime: "application/pdf".to_string(),
                committed_path: Some(file_path.clone()),
                committed_handle: None,
                committed_at: std::time::Instant::now(),
                committed_at_ms: 1_700_000_000_000,
                committed_stat: None,
            },
        );
        super::persist_entries_to(&state1, &history);

        // Simulate app restart with a fresh SaveFileState.
        let state2 = SaveFileState::default();
        super::load_persisted_into(&state2, &history);

        // Same profile: file exists, reveal allowed, direct open stays OFF (W5-07).
        let (st, pruned) = super::check_saved_status(&state2, &handle, "prof-a");
        assert!(st.exists);
        assert!(!st.can_open);
        assert!(st.can_reveal);
        assert_eq!(st.path.as_deref(), Some(file_path.to_str().unwrap()));
        assert!(!pruned);

        // Foreign profile cannot observe handle existence.
        let (other, other_pruned) = super::check_saved_status(&state2, &handle, "prof-b");
        assert!(!other.exists);
        assert!(!other.can_reveal);
        assert!(!other_pruned);

        // Deleting the file causes check_saved_status to report missing and prune.
        std::fs::remove_file(&file_path).unwrap();
        let (gone, gone_pruned) = super::check_saved_status(&state2, &handle, "prof-a");
        assert!(!gone.exists);
        assert!(gone_pruned);
        assert!(!state2.entries.lock().unwrap().contains_key(&handle));
    }
}

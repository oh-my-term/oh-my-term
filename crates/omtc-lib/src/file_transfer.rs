//! Chunked file-transfer state + handlers.
//!
//! Replaces the legacy single-frame `file_upload` / `file_download` code path
//! (deleted in this change). Chunks travel as raw `bytes` via dedicated
//! MsgTypes that bypass the `TerminalMessage` / `from_utf8_lossy` boundary.

use crate::file_ops::resolve_user_path;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use omt_common::proto::v3::{
    FileDownloadChunkBody, FileDownloadStartBody, FileDownloadStartRespBody,
    FileTransferCancelBody, FileUploadChunkBody, FileUploadChunkRespBody,
};
use std::io::Write;
use tokio::sync::mpsc;

pub const CHUNK_SIZE: usize = 256 * 1024;
pub const TRANSFER_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(300);
pub const MIN_DOWNLOAD_WINDOW_BYTES: u64 = 1024 * 1024;
pub const MAX_DOWNLOAD_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
const DOWNLOAD_WINDOW_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Sliding-window backpressure state shared between `DownloadState` and the
/// blocking download sender thread.
pub struct DownloadFlowControl {
    window_bytes: u64,
    state: Mutex<(u64, bool)>,
    cv: std::sync::Condvar,
}

impl DownloadFlowControl {
    fn new(window_bytes: u64, initial_acked: u64) -> Self {
        Self {
            window_bytes,
            state: Mutex::new((initial_acked, false)),
            cv: std::sync::Condvar::new(),
        }
    }

    fn ack(&self, acked_bytes: u64) {
        let mut guard = self.state.lock().unwrap();
        if acked_bytes > guard.0 {
            guard.0 = acked_bytes;
            self.cv.notify_all();
        }
    }

    fn cancel(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.1 = true;
        self.cv.notify_all();
    }

    /// Block until sending up to `next_end` stays within `acked + window_bytes`,
    /// or return `false` if cancelled or timed out waiting for receiver acks.
    fn wait_for_window(&self, next_end: u64, cancelled: &AtomicBool) -> bool {
        if self.window_bytes == 0 {
            return !cancelled.load(Ordering::SeqCst);
        }
        let mut guard = self.state.lock().unwrap();
        let deadline = Instant::now() + DOWNLOAD_WINDOW_WAIT_TIMEOUT;
        while !guard.1
            && !cancelled.load(Ordering::SeqCst)
            && next_end > guard.0.saturating_add(self.window_bytes)
        {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next_guard, wait_res) = self
                .cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap();
            guard = next_guard;
            if wait_res.timed_out()
                && !guard.1
                && !cancelled.load(Ordering::SeqCst)
                && next_end > guard.0.saturating_add(self.window_bytes)
            {
                return false;
            }
        }
        !guard.1 && !cancelled.load(Ordering::SeqCst)
    }
}

/// Per-upload state held in `TransferStore`.
pub struct UploadState {
    control: Option<Arc<TransferControl>>,
    pub write_in_place: bool,
    pub session_id: String,
    pub dest: PathBuf,
    pub partial: PathBuf,
    pub file: std::fs::File,
    pub total_size: u64,
    pub bytes_written: u64,
    pub next_idx: u32,
    pub last_activity: Instant,
}

/// Per-download state held in `TransferStore`.
pub struct DownloadState {
    control: Option<Arc<TransferControl>>,
    pub session_id: String,
    pub cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub flow: Option<Arc<DownloadFlowControl>>,
    pub last_activity: Instant,
}

impl DownloadState {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(ref flow) = self.flow {
            flow.cancel();
        }
    }
}

/// Per-omtc-process container for in-flight uploads/downloads keyed by transfer_id.
pub struct TransferStore {
    controls: Mutex<TransferControls>,
    cleanup_requested: AtomicBool,
    download_workers: Arc<tokio::sync::Semaphore>,
    work: std::sync::OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>>,
    uploads: Mutex<HashMap<String, UploadState>>,
    downloads: Mutex<HashMap<String, DownloadState>>,
    /// File size caps in bytes, from client.conf via `TerminalClient`.
    /// 0 = unlimited.
    upload_limit: AtomicU64,
    download_limit: AtomicU64,
}

impl Default for TransferStore {
    fn default() -> Self {
        Self {
            controls: Mutex::new(TransferControls::default()),
            cleanup_requested: AtomicBool::new(false),
            download_workers: Arc::new(tokio::sync::Semaphore::new(4)),
            work: std::sync::OnceLock::new(),
            uploads: Mutex::new(HashMap::new()),
            downloads: Mutex::new(HashMap::new()),
            upload_limit: AtomicU64::new(0),
            download_limit: AtomicU64::new(0),
        }
    }
}

#[derive(Debug)]
pub struct FileQueueBusy;

// This metadata lock never covers filesystem I/O. Only admitted requests or
// live transfers own a control, so unknown/repeated cancels cannot grow it.
struct TransferControl {
    transfer_id: String,
    session_id: String,
    connection: tokio_util::sync::CancellationToken,
    cancelled: AtomicBool,
}

#[derive(Default)]
struct TransferControls {
    by_id: HashMap<String, Weak<TransferControl>>,
    pending: Vec<Arc<TransferControl>>,
    pending_sessions: Vec<String>,
}

/// A transport owns queued file requests only for its own lifetime. Drop
/// cancels them on every exit path and requests ordered, nonblocking cleanup.
pub struct FileConnection {
    store: Arc<TransferStore>,
    cancel: tokio_util::sync::CancellationToken,
}
impl FileConnection {
    pub fn token(&self) -> &tokio_util::sync::CancellationToken {
        &self.cancel
    }
}
impl Drop for FileConnection {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.store.request_cleanup();
    }
}

impl TransferStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serialize admitted filesystem work on a bounded blocking lane. No
    /// read-loop await; at most one blocking job runs per lane.
    pub fn enqueue_work(
        self: &Arc<Self>,
        job: Box<dyn FnOnce() + Send>,
    ) -> Result<(), FileQueueBusy> {
        let sender = self.work.get_or_init(|| {
            let (sender, mut receiver) = mpsc::channel::<Box<dyn FnOnce() + Send>>(16);
            tokio::spawn(async move {
                while let Some(job) = receiver.recv().await {
                    // Await each job before dequeuing another: one active
                    // blocking operation, no blocking thread held while idle.
                    if let Err(error) = tokio::task::spawn_blocking(job).await {
                        tracing::error!(%error, "file transfer worker stopped");
                        return;
                    }
                }
            });
            sender
        });
        let store = self.clone();
        sender
            .try_send(Box::new(move || {
                // Coalesced cleanup is a lane barrier: even if its wake-up job
                // could not fit, the next admitted job performs cleanup first.
                if store.cleanup_requested.swap(false, Ordering::AcqRel) {
                    store.drop_all();
                }
                store.run_pending_cancellations();
                job();
            }))
            .map_err(|_| FileQueueBusy)
    }

    pub fn connection_scope(
        self: &Arc<Self>,
        parent: &tokio_util::sync::CancellationToken,
    ) -> FileConnection {
        FileConnection {
            store: self.clone(),
            cancel: parent.child_token(),
        }
    }

    pub fn enqueue_for_connection(
        self: &Arc<Self>,
        cancel: &tokio_util::sync::CancellationToken,
        job: Box<dyn FnOnce() + Send>,
    ) -> Result<(), FileQueueBusy> {
        let cancel = cancel.clone();
        self.enqueue_work(Box::new(move || {
            if !cancel.is_cancelled() {
                job();
            }
        }))
    }

    /// Register cancellation before admission so even a queued first chunk can
    /// be cancelled. The marker then lives as long as queued work or file state.
    pub fn enqueue_transfer(
        self: &Arc<Self>,
        cancel: &tokio_util::sync::CancellationToken,
        session_id: &str,
        transfer_id: &str,
        job: Box<dyn FnOnce() + Send>,
    ) -> Result<(), FileQueueBusy> {
        let control = {
            let mut controls = self.controls.lock().unwrap();
            match controls.by_id.get(transfer_id).and_then(Weak::upgrade)
                .filter(|control| !control.connection.is_cancelled())
            {
                Some(control) => control,
                None => {
                    // Expired weak entries own no transfer state. Prune on
                    // new IDs; subsequent chunks use the constant-time lookup.
                    controls.by_id.retain(|_, control| control.strong_count() != 0);
                    let control = Arc::new(TransferControl {
                        transfer_id: transfer_id.into(),
                        session_id: session_id.into(),
                        connection: cancel.clone(),
                        cancelled: AtomicBool::new(false),
                    });
                    controls.by_id.insert(transfer_id.into(), Arc::downgrade(&control));
                    control
                }
            }
        };
        let store = self.clone();
        self.enqueue_for_connection(cancel, Box::new(move || {
            if control.cancelled.load(Ordering::Acquire) {
                return;
            }
            job();
            // Keep the marker alive between chunks and for streaming downloads.
            // This runs on the blocking lane, never on the transport read loop.
            if let Some(upload) = store.uploads.lock().unwrap().get_mut(&control.transfer_id) {
                upload.control = Some(control.clone());
            }
            if let Some(download) = store.downloads.lock().unwrap().get_mut(&control.transfer_id) {
                download.control = Some(control);
            }
        }))
    }

    /// Record cancellation without waiting for a filesystem lock or queue slot.
    pub fn request_cancel(self: &Arc<Self>, transfer_id: &str) {
        {
            let mut controls = self.controls.lock().unwrap();
            let Some(control) = controls.by_id.get(transfer_id).and_then(Weak::upgrade) else {
                return;
            };
            if control.cancelled.swap(true, Ordering::AcqRel) {
                return;
            }
            controls.pending.push(control);
        }
        // As with disconnect cleanup, a full lane already has a wake-up:
        // every admitted wrapper drains the coalesced cancellation intents.
        if self.enqueue_work(Box::new(|| {})).is_err()
            && self.work.get().is_some_and(|sender| sender.is_closed())
        {
            tracing::error!("file cancellation could not run: blocking lane closed");
        }
    }

    /// Cancel every queued or in-flight upload and download belonging to
    /// `session_id` without touching filesystem mutexes (`uploads`/`downloads`)
    /// on the caller's WebSocket read loop. Actual `.partial` removal runs on
    /// the blocking worker lane inside `run_pending_cancellations`.
    pub fn request_cancel_session(self: &Arc<Self>, session_id: &str) {
        {
            let mut controls = self.controls.lock().unwrap();
            let mut matched = Vec::new();
            for weak in controls.by_id.values() {
                if let Some(control) = weak.upgrade()
                    && control.session_id == session_id
                    && !control.cancelled.swap(true, Ordering::AcqRel)
                {
                    matched.push(control);
                }
            }
            controls.pending.extend(matched);
            if !controls.pending_sessions.iter().any(|s| s == session_id) {
                controls.pending_sessions.push(session_id.to_string());
            }
        }
        if self.enqueue_work(Box::new(|| {})).is_err()
            && self.work.get().is_some_and(|sender| sender.is_closed())
        {
            tracing::error!("session file cancellation could not run: blocking lane closed");
        }
    }

    fn run_pending_cancellations(&self) {
        let (pending, pending_sessions) = {
            let mut controls = self.controls.lock().unwrap();
            (
                std::mem::take(&mut controls.pending),
                std::mem::take(&mut controls.pending_sessions),
            )
        };
        for control in pending {
            // A later connection may already have admitted the same ID. Remove
            // only state owned by this marker; queued jobs check it themselves.
            let mut uploads = self.uploads.lock().unwrap();
            if uploads.get(&control.transfer_id).and_then(|state| state.control.as_ref())
                .is_some_and(|current| Arc::ptr_eq(current, &control))
            {
                let state = uploads.remove(&control.transfer_id).unwrap();
                let _ = std::fs::remove_file(state.partial);
            }
            drop(uploads);
            let mut downloads = self.downloads.lock().unwrap();
            if downloads.get(&control.transfer_id).and_then(|state| state.control.as_ref())
                .is_some_and(|current| Arc::ptr_eq(current, &control))
            {
                let state = downloads.remove(&control.transfer_id).unwrap();
                state.cancel();
            }
        }
        if !pending_sessions.is_empty() {
            let mut uploads = self.uploads.lock().unwrap();
            uploads.retain(|_, state| {
                let drop_it = pending_sessions.iter().any(|sid| sid == &state.session_id)
                    && state.control.as_ref().is_none_or(|c| c.cancelled.load(Ordering::Acquire));
                if drop_it {
                    let _ = std::fs::remove_file(&state.partial);
                    false
                } else {
                    true
                }
            });
            drop(uploads);
            let mut downloads = self.downloads.lock().unwrap();
            downloads.retain(|_, state| {
                let drop_it = pending_sessions.iter().any(|sid| sid == &state.session_id)
                    && state.control.as_ref().is_none_or(|c| c.cancelled.load(Ordering::Acquire));
                if drop_it {
                    state.cancel();
                    false
                } else {
                    true
                }
            });
        }
    }

    /// Advance the sliding-window credit for an active download transfer.
    /// Runs directly on the WS ingress path (O(1) lock + Condvar notify) so
    /// backpressured downloads resume immediately without queueing behind disk I/O.
    pub fn ack_download(&self, transfer_id: &str, acked_bytes: u64) {
        if acked_bytes == 0 {
            return;
        }
        let mut downloads = self.downloads.lock().unwrap();
        if let Some(st) = downloads.get_mut(transfer_id) {
            st.last_activity = Instant::now();
            if let Some(ref flow) = st.flow {
                flow.ack(acked_bytes);
            }
        }
    }

    pub fn request_cleanup(self: &Arc<Self>) {
        self.cleanup_requested.store(true, Ordering::Release);
        // Empty lane: wake it. Full lane: every queued wrapper will check
        // the flag, so cleanup cannot be dropped by admission backpressure.
        if self.enqueue_work(Box::new(|| {})).is_err()
            && self.work.get().is_some_and(|sender| sender.is_closed())
        {
            tracing::error!("file cleanup could not run: blocking lane closed");
        }
    }

    /// Set the file size caps (bytes; 0 = unlimited). Read from client.conf
    /// at transport start.
    pub fn set_limits(&self, upload_limit: u64, download_limit: u64) {
        self.upload_limit.store(upload_limit, Ordering::Relaxed);
        self.download_limit.store(download_limit, Ordering::Relaxed);
    }

    fn upload_limit(&self) -> u64 {
        self.upload_limit.load(Ordering::Relaxed)
    }

    fn download_limit(&self) -> u64 {
        self.download_limit.load(Ordering::Relaxed)
    }

    pub fn upload_count(&self) -> usize {
        self.uploads.lock().unwrap().len()
    }

    pub fn download_count(&self) -> usize {
        self.downloads.lock().unwrap().len()
    }

    /// Drop all transfers belonging to `session_id`. Called from WS-disconnect path.
    /// Deletes any `.partial` files for in-flight uploads.
    pub fn drop_session(&self, session_id: &str) {
        let mut up = self.uploads.lock().unwrap();
        up.retain(|_, st| {
            if st.session_id == session_id {
                let _ = std::fs::remove_file(&st.partial);
                false
            } else {
                true
            }
        });
        drop(up);
        let mut dn = self.downloads.lock().unwrap();
        dn.retain(|_, st| {
            if st.session_id == session_id {
                st.cancel();
                false
            } else {
                true
            }
        });
    }

    /// Drop all in-flight transfers. Called from the WS-disconnect path
    /// (`connect_once` exit) to clean up state without needing to enumerate
    /// every per-session id. Cancels download sender tasks and removes any
    /// `.partial` upload files.
    pub fn drop_all(&self) {
        let mut up = self.uploads.lock().unwrap();
        for (_, st) in up.drain() {
            let _ = std::fs::remove_file(&st.partial);
        }
        drop(up);
        let mut dn = self.downloads.lock().unwrap();
        for (_, st) in dn.drain() {
            st.cancel();
        }
    }

    /// Sweep entries with `last_activity` older than `TRANSFER_STALE_AFTER`.
    pub fn sweep_stale(&self) {
        let cutoff = match Instant::now().checked_sub(TRANSFER_STALE_AFTER) {
            Some(t) => t,
            None => return, // monotonic clock too young; nothing can possibly be stale yet
        };
        let mut up = self.uploads.lock().unwrap();
        up.retain(|_, st| {
            if st.last_activity < cutoff {
                let _ = std::fs::remove_file(&st.partial);
                false
            } else {
                true
            }
        });
        drop(up);
        let mut dn = self.downloads.lock().unwrap();
        dn.retain(|_, st| {
            if st.last_activity < cutoff {
                st.cancel();
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
impl TransferStore {
    /// Test-only: sweep using a caller-provided cutoff instead of `Instant::now() - TRANSFER_STALE_AFTER`.
    fn sweep_stale_at(&self, cutoff: Instant) {
        let mut up = self.uploads.lock().unwrap();
        up.retain(|_, st| {
            if st.last_activity < cutoff {
                let _ = std::fs::remove_file(&st.partial);
                false
            } else {
                true
            }
        });
        drop(up);
        let mut dn = self.downloads.lock().unwrap();
        dn.retain(|_, st| {
            if st.last_activity < cutoff {
                st.cancel();
                false
            } else {
                true
            }
        });
    }
}

/// Handle one upload chunk. Returns the response body to send back.
///
/// On chunk 0: validates path/name/size, opens `<dest>.partial.<transfer_id>`,
/// stores state. On subsequent chunks: appends to the partial file, validates
/// `chunk_idx` matches the expected next index. On `is_final`: verifies
/// `bytes_written == total_size`, fsyncs, renames `.partial` → final.
// Note: the uploads mutex is held across blocking I/O (File::create,
// write_all, sync_all, rename). Acceptable here because the spec says one
// transfer per session, so no concurrent uploads contend for it; the only
// sharer is sweep_stale (1/min, tolerates brief stalls).
pub fn handle_upload_chunk(
    store: &Arc<TransferStore>,
    session_id: &str,
    body: FileUploadChunkBody,
) -> FileUploadChunkRespBody {
    let transfer_id = body.transfer_id.clone();
    let chunk_idx = body.chunk_idx;

    let mut uploads = store.uploads.lock().unwrap();

    // transfer_id is interpolated into the .partial filename and used as a map
    // key; reject anything that could escape the dest dir or smuggle whitespace
    // into logs. Browsers send crypto.randomUUID() (36 ASCII chars, hyphens
    // only); be conservative and limit the alphabet.
    if transfer_id.is_empty()
        || transfer_id.len() > 64
        || !transfer_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return err_resp(&transfer_id, chunk_idx, "invalid transfer_id");
    }

    if chunk_idx == 0 {
        // Reject duplicate chunk-0 (state already exists).
        if uploads.contains_key(&transfer_id) {
            return err_resp(
                &transfer_id,
                chunk_idx,
                "duplicate chunk 0 for active transfer",
            );
        }
        if body.write_in_place && body.total_size > 10 * 1024 * 1024 {
            return err_resp(&transfer_id, chunk_idx, "file exceeds 10MB limit");
        }
        // Validate destination directory.
        let dest_dir = resolve_user_path(&body.path);
        if !dest_dir.exists() {
            return err_resp(
                &transfer_id,
                chunk_idx,
                &format!(
                    "destination directory does not exist: {}",
                    dest_dir.display()
                ),
            );
        }
        if !dest_dir.is_dir() {
            return err_resp(
                &transfer_id,
                chunk_idx,
                &format!("destination is not a directory: {}", dest_dir.display()),
            );
        }
        // Validate name.
        if body.name.is_empty() {
            return err_resp(&transfer_id, chunk_idx, "invalid filename: empty");
        }
        if body.name.contains('/')
            || body.name.contains('\\')
            || body.name == "."
            || body.name == ".."
        {
            return err_resp(
                &transfer_id,
                chunk_idx,
                "invalid filename: contains path separator",
            );
        }
        // Control characters are never legitimate in a filename (terminal
        // injection, display corruption) — refuse them on every platform.
        // A colon is legal on unix but is the NTFS alternate-data-stream
        // separator, so a Windows device must refuse it before the partial
        // file is created (2026-09-18 audit A2: the paste flow sanitizes
        // this set client-side, the direct upload path did not — the device
        // is the authoritative gate for any client).
        if body.name.chars().any(|c| c.is_control()) {
            return err_resp(
                &transfer_id,
                chunk_idx,
                "invalid filename: control character",
            );
        }
        if std::env::consts::OS == "windows" && body.name.contains(':') {
            return err_resp(
                &transfer_id,
                chunk_idx,
                "invalid filename: colon (NTFS alternate data stream)",
            );
        }
        // Validate size (0 = unlimited, per client.conf).
        let upload_limit = store.upload_limit();
        if upload_limit != 0 && body.total_size > upload_limit {
            return err_resp(
                &transfer_id,
                chunk_idx,
                &format!("file exceeds {}-byte upload limit", upload_limit),
            );
        }
        // Open .partial file. gitea#33: created 0600 on unix (the mode
        // applies at creation; a umask can only tighten it further) — the
        // finalized file keeps the mode through the rename. Uploads can
        // land in shared temp dirs where a umask-default 0644 would expose
        // clipboard images to every local user.
        // codex F6: create_new, not create+truncate — mode() only applies
        // to files this call creates, so a pre-existing 0644 file (or a
        // symlink) at the partial path would otherwise keep its old mode
        // and be followed silently. transfer_id is a fresh random id per
        // transfer; a collision means a leftover or a planted file, which
        // must fail loudly instead of being reused.
        let dest = dest_dir.join(&body.name);
        let partial = if body.write_in_place {
            // Editing an existing writable file does not require its parent
            // directory to be writable. Stage text outside that directory;
            // create_new + 0600 below prevents reuse or disclosure.
            use rand_core::RngCore;
            let mut random = [0u8; 16];
            if let Err(error) = rand_core::OsRng.try_fill_bytes(&mut random) {
                return err_resp(
                    &transfer_id,
                    chunk_idx,
                    &format!("temporary file randomness: {error}"),
                );
            }
            std::env::temp_dir().join(format!("omt-editor-{}.partial", hex::encode(random)))
        } else {
            dest_dir.join(format!("{}.partial.{}", body.name, transfer_id))
        };
        #[cfg(unix)]
        let create_partial = || {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&partial)
        };
        #[cfg(not(unix))]
        let create_partial = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
        };
        let mut file = match create_partial() {
            Ok(f) => f,
            Err(e) => {
                return err_resp(
                    &transfer_id,
                    chunk_idx,
                    &format!("cannot create partial file: {e}"),
                );
            }
        };
        // Write chunk 0 data immediately.
        let bytes_written = body.data.len() as u64;
        if let Err(e) = file.write_all(&body.data) {
            let _ = std::fs::remove_file(&partial);
            return err_resp(&transfer_id, chunk_idx, &format!("write error: {e}"));
        }
        // Check for chunk-0 overshoot before inserting state.
        if bytes_written > body.total_size {
            let _ = std::fs::remove_file(&partial);
            return err_resp(
                &transfer_id,
                chunk_idx,
                &format!(
                    "exceeds declared total_size: wrote {} of {} bytes",
                    bytes_written, body.total_size,
                ),
            );
        }
        let total_size = body.total_size;
        let is_final = body.is_final;
        // Insert state.
        uploads.insert(
            transfer_id.clone(),
            UploadState {
                control: None,
                write_in_place: body.write_in_place,
                session_id: session_id.into(),
                dest: dest.clone(),
                partial: partial.clone(),
                file,
                total_size,
                bytes_written,
                next_idx: 1,
                last_activity: Instant::now(),
            },
        );
        // If single-chunk upload, finalize now.
        if is_final {
            return finalize(&mut uploads, &transfer_id);
        }
        return ok_resp(&transfer_id, chunk_idx, false);
    }

    // chunk_idx > 0: state must exist and chunk_idx must match next_idx.
    let state = match uploads.get_mut(&transfer_id) {
        Some(s) => s,
        None => return err_resp(&transfer_id, chunk_idx, "unknown transfer_id"),
    };
    if chunk_idx != state.next_idx {
        let expected = state.next_idx;
        let partial = state.partial.clone();
        uploads.remove(&transfer_id);
        let _ = std::fs::remove_file(&partial);
        return err_resp(
            &transfer_id,
            chunk_idx,
            &format!("out-of-order chunk: expected {expected}, got {chunk_idx}"),
        );
    }
    if let Err(e) = state.file.write_all(&body.data) {
        let partial = state.partial.clone();
        uploads.remove(&transfer_id);
        let _ = std::fs::remove_file(&partial);
        return err_resp(&transfer_id, chunk_idx, &format!("write error: {e}"));
    }
    state.bytes_written += body.data.len() as u64;
    state.next_idx += 1;
    state.last_activity = Instant::now();

    if state.bytes_written > state.total_size {
        let partial = state.partial.clone();
        let bw = state.bytes_written;
        let ts = state.total_size;
        uploads.remove(&transfer_id);
        let _ = std::fs::remove_file(&partial);
        return err_resp(
            &transfer_id,
            chunk_idx,
            &format!("exceeds declared total_size: wrote {} of {} bytes", bw, ts,),
        );
    }

    if body.is_final {
        finalize(&mut uploads, &transfer_id)
    } else {
        ok_resp(&transfer_id, chunk_idx, false)
    }
}

fn finalize(
    uploads: &mut std::sync::MutexGuard<'_, HashMap<String, UploadState>>,
    transfer_id: &str,
) -> FileUploadChunkRespBody {
    let state = uploads.remove(transfer_id).expect("state present");
    let chunk_idx = state.next_idx.saturating_sub(1);
    if state.bytes_written != state.total_size {
        let _ = std::fs::remove_file(&state.partial);
        return err_resp(
            transfer_id,
            chunk_idx,
            &format!(
                "size mismatch: declared {} bytes, received {}",
                state.total_size, state.bytes_written
            ),
        );
    }
    // fsync + rename
    if let Err(e) = state.file.sync_all() {
        let _ = std::fs::remove_file(&state.partial);
        return err_resp(transfer_id, chunk_idx, &format!("fsync error: {e}"));
    }
    drop(state.file);
    // Re-check cancellation right before committing to destination so a detach
    // or explicit cancel that landed while writing/fsyncing the final chunk
    // cannot overwrite or publish the target file.
    if state
        .control
        .as_ref()
        .is_some_and(|c| c.cancelled.load(Ordering::Acquire))
    {
        let _ = std::fs::remove_file(&state.partial);
        return err_resp(transfer_id, chunk_idx, "transfer cancelled");
    }
    if state.write_in_place {
        let result = (|| -> std::io::Result<()> {
            let mut source = std::fs::File::open(&state.partial)?;
            let mut target = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&state.dest)?;
            std::io::copy(&mut source, &mut target)?;
            target.sync_all()
        })();
        let _ = std::fs::remove_file(&state.partial);
        return match result {
            Ok(()) => {
                crate::file_ops::record_completed_paste_upload(&state.session_id, &state.dest);
                ok_resp(transfer_id, chunk_idx, true)
            }
            Err(error) => err_resp(transfer_id, chunk_idx, &format!("write error: {error}")),
        };
    }
    if let Err(e) = std::fs::rename(&state.partial, &state.dest) {
        let _ = std::fs::remove_file(&state.partial);
        return err_resp(transfer_id, chunk_idx, &format!("rename error: {e}"));
    }
    crate::file_ops::record_completed_paste_upload(&state.session_id, &state.dest);
    ok_resp(transfer_id, chunk_idx, true)
}

fn ok_resp(transfer_id: &str, chunk_idx: u32, done: bool) -> FileUploadChunkRespBody {
    FileUploadChunkRespBody {
        transfer_id: transfer_id.into(),
        chunk_idx,
        error: String::new(),
        done,
    }
}

fn err_resp(transfer_id: &str, chunk_idx: u32, error: &str) -> FileUploadChunkRespBody {
    FileUploadChunkRespBody {
        transfer_id: transfer_id.into(),
        chunk_idx,
        error: error.into(),
        done: false,
    }
}

/// One outbound download chunk frame, ready to be encoded and sent.
/// `session_id` lets the WS write path know which session this belongs to.
pub struct DownloadFrame {
    pub session_id: String,
    pub body: FileDownloadChunkBody,
}

/// Open the file, validate it, register state, and spawn the sender task.
/// Returns the response body to send back. If `error` is non-empty, no chunks
/// will follow on `tx`.
///
/// The sender task removes its own state entry on completion (success, error,
/// or sender error). Cancellation removes the entry synchronously via
/// `handle_cancel`. There is no separate polling cleanup task.
pub fn handle_download_start(
    store: Arc<TransferStore>,
    session_id: &str,
    body: FileDownloadStartBody,
    tx: mpsc::Sender<DownloadFrame>,
) -> FileDownloadStartRespBody {
    let transfer_id = body.transfer_id.clone();
    // Same validation as handle_upload_chunk — transfer_id is a map key + log
    // field; no whitespace, no path-separator characters, bounded length.
    if transfer_id.is_empty()
        || transfer_id.len() > 64
        || !transfer_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return start_err(&transfer_id, "invalid transfer_id");
    }
    let path = resolve_user_path(&body.path);

    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return start_err(&transfer_id, &format!("cannot stat: {e}")),
    };
    if !meta.is_file() {
        return start_err(&transfer_id, "not a regular file");
    }
    let total_size = meta.len();
    let download_limit = store.download_limit();
    if download_limit != 0 && total_size > download_limit {
        return start_err(
            &transfer_id,
            &format!("file exceeds {}-byte download limit", download_limit),
        );
    }
    let total_chunks = if total_size == 0 {
        1
    } else {
        total_size.div_ceil(CHUNK_SIZE as u64) as u32
    };
    let resume_offset = if body.offset > 0
        && body.offset < total_size
        && body.offset.is_multiple_of(CHUNK_SIZE as u64)
        && (body.expected_size == 0 || body.expected_size == total_size)
    {
        body.offset
    } else {
        0
    };
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let download_permit = match store.download_workers.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return start_err(&transfer_id, "too many active downloads"),
    };
    let effective_window = if body.window_bytes > 0 {
        body.window_bytes
            .clamp(MIN_DOWNLOAD_WINDOW_BYTES, MAX_DOWNLOAD_WINDOW_BYTES)
    } else {
        0
    };
    let flow = if effective_window > 0 {
        Some(Arc::new(DownloadFlowControl::new(
            effective_window,
            resume_offset,
        )))
    } else {
        None
    };

    let cancelled = Arc::new(AtomicBool::new(false));
    let mut downloads = store.downloads.lock().unwrap();
    if downloads.len() >= 4 {
        return start_err(&transfer_id, "too many active downloads");
    }
    if downloads.contains_key(&transfer_id) {
        return start_err(&transfer_id, "duplicate transfer_id");
    }
    downloads.insert(
        transfer_id.clone(),
        DownloadState {
            control: None,
            session_id: session_id.into(),
            cancelled: cancelled.clone(),
            flow: flow.clone(),
            last_activity: Instant::now(),
        },
    );

    drop(downloads);
    // Sender task: streams chunks and removes its own state entry on exit.
    let path_cl = path.clone();
    let session_cl = session_id.to_string();
    let xfer_cl = transfer_id.clone();
    let store_cl = store.clone();
    let cancel_cl = cancelled.clone();
    let flow_cl = flow;
    let total_size_cl = total_size;
    let sender_task = tokio::task::spawn_blocking(move || {
        let _download_permit = download_permit;
        // Inline closure so we can run cleanup on every exit path.
        let result = || {
            let mut file = match std::fs::File::open(&path_cl) {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!(
                        "download: cannot open {} mid-transfer: {}",
                        path_cl.display(),
                        e
                    );
                    return;
                }
            };
            if resume_offset > 0 {
                if let Err(e) = file.seek(SeekFrom::Start(resume_offset)) {
                    tracing::warn!(
                        "download {}: seek to {} failed: {}",
                        xfer_cl,
                        resume_offset,
                        e
                    );
                    return;
                }
            }
            let mut idx: u32 = (resume_offset / CHUNK_SIZE as u64) as u32;
            let mut bytes_streamed: u64 = resume_offset;
            let mut buf = vec![0u8; CHUNK_SIZE];
            loop {
                if cancel_cl.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(ref flow) = flow_cl {
                    let next_end = bytes_streamed
                        .saturating_add(CHUNK_SIZE as u64)
                        .min(total_size_cl);
                    if !flow.wait_for_window(next_end, &cancel_cl) {
                        tracing::info!(
                            "download {}: stopped while waiting for window credit at {} bytes",
                            xfer_cl,
                            bytes_streamed
                        );
                        return;
                    }
                }
                let n = match file.read(&mut buf) {
                    Ok(0) => {
                        // EOF. Verify expectation against the size snapshot from start.
                        if bytes_streamed != total_size_cl {
                            tracing::warn!(
                                "download {}: file truncated mid-stream (streamed {} of declared {} bytes); abandoning without final chunk",
                                xfer_cl,
                                bytes_streamed,
                                total_size_cl,
                            );
                            return;
                        }
                        break;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        tracing::warn!(
                            "download {}: read error after {} bytes: {}",
                            xfer_cl,
                            bytes_streamed,
                            e
                        );
                        return;
                    }
                };
                bytes_streamed += n as u64;
                // is_final iff this read landed us exactly at total_size. For tiny
                // (single-chunk) files where the first read returns the whole file in
                // one go, this also fires correctly.
                let is_final = bytes_streamed == total_size_cl;
                let frame = DownloadFrame {
                    session_id: session_cl.clone(),
                    body: FileDownloadChunkBody {
                        transfer_id: xfer_cl.clone(),
                        chunk_idx: idx,
                        is_final,
                        data: buf[..n].to_vec(),
                    },
                };
                if tx.blocking_send(frame).is_err() {
                    return;
                }
                idx += 1;
                if is_final {
                    return;
                }
            }
            // Empty file (total_size == 0): emit one final empty chunk so browser sees `is_final`.
            if idx == 0 && total_size_cl == 0 {
                let _ = tx.blocking_send(DownloadFrame {
                    session_id: session_cl.clone(),
                    body: FileDownloadChunkBody {
                        transfer_id: xfer_cl.clone(),
                        chunk_idx: 0,
                        is_final: true,
                        data: Vec::new(),
                    },
                });
            }
        };
        result();
        // Always clean up state when sender exits, regardless of how.
        let mut downloads = store_cl.downloads.lock().unwrap();
        if downloads
            .get(&xfer_cl)
            .is_some_and(|state| Arc::ptr_eq(&state.cancelled, &cancel_cl))
        {
            downloads.remove(&xfer_cl);
        }
    });
    tokio::spawn(async move {
        if let Err(error) = sender_task.await {
            tracing::error!(%error, "file download worker stopped");
        }
    });

    FileDownloadStartRespBody {
        transfer_id,
        total_size,
        total_chunks,
        name,
        error: String::new(),
        resume_offset,
        window_bytes: effective_window,
    }
}

/// Cancel a transfer by id, or advance download window credit when
/// `body.acked_bytes > 0` (sliding-window flow control).
pub fn handle_cancel(store: &Arc<TransferStore>, body: FileTransferCancelBody) {
    if body.acked_bytes > 0 {
        store.ack_download(&body.transfer_id, body.acked_bytes);
        return;
    }
    if let Some(st) = store.downloads.lock().unwrap().remove(&body.transfer_id) {
        st.cancel();
    }
    if let Some(st) = store.uploads.lock().unwrap().remove(&body.transfer_id) {
        let _ = std::fs::remove_file(&st.partial);
    }
}

fn start_err(transfer_id: &str, error: &str) -> FileDownloadStartRespBody {
    FileDownloadStartRespBody {
        transfer_id: transfer_id.into(),
        total_size: 0,
        total_chunks: 0,
        name: String::new(),
        error: error.into(),
        resume_offset: 0,
        window_bytes: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_upload(dir: &std::path::Path, name: &str, sid: &str) -> UploadState {
        let dest = dir.join(name);
        let partial = dir.join(format!("{name}.partial.test"));
        let file = std::fs::File::create(&partial).unwrap();
        UploadState {
            control: None,
            write_in_place: false,
            session_id: sid.into(),
            dest,
            partial,
            file,
            total_size: 0,
            bytes_written: 0,
            next_idx: 0,
            last_activity: Instant::now(),
        }
    }

    #[test]
    fn drop_session_removes_uploads_and_partial_files() {
        let dir = TempDir::new().unwrap();
        let store = TransferStore::new();
        let st = make_upload(dir.path(), "a.bin", "sess-1");
        assert!(st.partial.exists());
        let partial_path = st.partial.clone();
        store.uploads.lock().unwrap().insert("xfer-1".into(), st);

        let st2 = make_upload(dir.path(), "b.bin", "sess-2");
        let other_partial = st2.partial.clone();
        store.uploads.lock().unwrap().insert("xfer-2".into(), st2);

        store.drop_session("sess-1");

        assert!(
            !partial_path.exists(),
            ".partial for dropped session should be deleted"
        );
        assert!(
            other_partial.exists(),
            ".partial for other session must remain"
        );
        assert_eq!(store.upload_count(), 1);
    }

    #[test]
    fn sweep_stale_evicts_old_entries_and_keeps_fresh() {
        let dir = TempDir::new().unwrap();
        let store = TransferStore::new();
        let now = Instant::now();
        // "Old" entry: last_activity well before the cutoff.
        let mut old = make_upload(dir.path(), "old.bin", "sess-1");
        old.last_activity = now;
        let old_partial = old.partial.clone();
        store.uploads.lock().unwrap().insert("xfer-old".into(), old);

        // "Fresh" entry: last_activity at the cutoff itself (boundary — should be kept).
        let mut fresh = make_upload(dir.path(), "fresh.bin", "sess-1");
        fresh.last_activity = now + std::time::Duration::from_secs(60);
        let fresh_partial = fresh.partial.clone();
        store
            .uploads
            .lock()
            .unwrap()
            .insert("xfer-fresh".into(), fresh);

        // Cutoff: 30 s after `now`. Old (`now`) is before; fresh (`now + 60s`) is after.
        store.sweep_stale_at(now + std::time::Duration::from_secs(30));

        assert!(!old_partial.exists(), "stale .partial deleted");
        assert!(fresh_partial.exists(), "fresh .partial preserved");
        assert_eq!(store.upload_count(), 1);
    }

    #[test]
    fn drop_session_cancels_downloads_for_matching_session() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let store = TransferStore::new();

        let cancel_a = std::sync::Arc::new(AtomicBool::new(false));
        store.downloads.lock().unwrap().insert(
            "xfer-a".into(),
            DownloadState {
                control: None,
                session_id: "sess-1".into(),
                cancelled: cancel_a.clone(),
                flow: None,
                last_activity: Instant::now(),
            },
        );
        let cancel_b = std::sync::Arc::new(AtomicBool::new(false));
        store.downloads.lock().unwrap().insert(
            "xfer-b".into(),
            DownloadState {
                control: None,
                session_id: "sess-2".into(),
                cancelled: cancel_b.clone(),
                flow: None,
                last_activity: Instant::now(),
            },
        );

        store.drop_session("sess-1");

        assert!(
            cancel_a.load(Ordering::SeqCst),
            "matching session's download must be flagged cancelled"
        );
        assert!(
            !cancel_b.load(Ordering::SeqCst),
            "other session's download must NOT be flagged"
        );
        assert_eq!(store.download_count(), 1, "only matching download removed");
    }

    fn body(
        transfer_id: &str,
        chunk_idx: u32,
        is_final: bool,
        data: Vec<u8>,
    ) -> FileUploadChunkBody {
        FileUploadChunkBody {
            write_in_place: false,
            transfer_id: transfer_id.into(),
            chunk_idx,
            is_final,
            total_size: 0,
            name: String::new(),
            path: String::new(),
            data,
        }
    }

    fn body_chunk0(
        transfer_id: &str,
        is_final: bool,
        total_size: u64,
        name: &str,
        path: &std::path::Path,
        data: Vec<u8>,
    ) -> FileUploadChunkBody {
        FileUploadChunkBody {
            write_in_place: false,
            transfer_id: transfer_id.into(),
            chunk_idx: 0,
            is_final,
            total_size,
            name: name.into(),
            path: path.to_str().unwrap().into(),
            data,
        }
    }

    #[test]
    fn upload_single_chunk_writes_file() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let payload = b"hello world".to_vec();
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-A",
                true,
                payload.len() as u64,
                "out.txt",
                dir.path(),
                payload.clone(),
            ),
        );
        assert_eq!(resp.error, "");
        assert!(resp.done);
        let written = std::fs::read(dir.path().join("out.txt")).unwrap();
        assert_eq!(written, payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("out.txt"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "uploaded file must be private (gitea#33)"
            );
        }
        assert_eq!(
            store.upload_count(),
            0,
            "completed upload removed from store"
        );
    }

    #[test]
    fn upload_refuses_preexisting_partial_file() {
        // gitea#33 (codex F6): a file already sitting at the .partial path
        // (leftover, or planted) must fail loudly — create+truncate would
        // silently reuse it and keep its old (possibly 0644) mode.
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let planted = dir.path().join("out.txt.partial.xfer-A");
        std::fs::write(&planted, b"planted").unwrap();

        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-A", true, 3, "out.txt", dir.path(), b"new".to_vec()),
        );
        assert!(
            !resp.error.is_empty(),
            "a pre-existing partial must be rejected, got done={}",
            resp.done
        );
        assert_eq!(
            std::fs::read(&planted).unwrap(),
            b"planted",
            "planted file must not be touched"
        );
        assert_eq!(store.upload_count(), 0);
    }

    #[test]
    fn upload_empty_file_writes_zero_bytes() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-B", true, 0, "empty.txt", dir.path(), Vec::new()),
        );
        assert_eq!(resp.error, "");
        assert!(resp.done);
        assert_eq!(
            std::fs::metadata(dir.path().join("empty.txt"))
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn upload_multi_chunk_concatenates_in_order() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let payload: Vec<u8> = (0..(CHUNK_SIZE + 100) as u32)
            .map(|i| (i % 256) as u8)
            .collect();

        let r0 = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-C",
                false,
                payload.len() as u64,
                "big.bin",
                dir.path(),
                payload[..CHUNK_SIZE].to_vec(),
            ),
        );
        assert_eq!(r0.error, "");
        assert!(!r0.done);

        let r1 = handle_upload_chunk(
            &store,
            "sess-1",
            body("xfer-C", 1, true, payload[CHUNK_SIZE..].to_vec()),
        );
        assert_eq!(r1.error, "");
        assert!(r1.done);

        let written = std::fs::read(dir.path().join("big.bin")).unwrap();
        assert_eq!(written, payload);
    }

    #[test]
    fn upload_size_mismatch_rejects_and_cleans_partial() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        // Declare 100 bytes but send only 50 in the final chunk.
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-D", true, 100, "bad.bin", dir.path(), vec![0u8; 50]),
        );
        assert!(resp.error.contains("size mismatch"), "got: {}", resp.error);
        assert!(!dir.path().join("bad.bin").exists());
        // No leftover .partial files in dir.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".partial."))
            .collect();
        assert!(leftovers.is_empty(), "leftover partials: {:?}", leftovers);
    }

    #[test]
    fn upload_out_of_order_rejects_and_drops_state() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let r0 = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-E", false, 1024, "x.bin", dir.path(), vec![0u8; 100]),
        );
        assert_eq!(r0.error, "");
        // Send chunk_idx=2 instead of expected 1.
        let r2 = handle_upload_chunk(&store, "sess-1", body("xfer-E", 2, false, vec![0u8; 100]));
        assert!(r2.error.contains("out-of-order"), "got: {}", r2.error);
        assert_eq!(
            store.upload_count(),
            0,
            "state must be dropped on out-of-order"
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".partial."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn upload_unknown_transfer_id_rejects() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        // Send chunk 1 with no chunk 0 first.
        let r = handle_upload_chunk(&store, "sess-1", body("xfer-Z", 1, false, vec![0u8; 100]));
        assert!(r.error.contains("unknown transfer"), "got: {}", r.error);
        let _ = dir; // suppress unused
    }

    #[test]
    fn upload_chunk0_with_missing_dir_rejects() {
        let store = Arc::new(TransferStore::new());
        let bad = std::path::Path::new("/nonexistent/path/that/does/not/exist");
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-F", true, 0, "x.txt", bad, Vec::new()),
        );
        assert!(
            r.error.contains("does not exist") || r.error.contains("not a directory"),
            "got: {}",
            r.error
        );
    }

    #[test]
    fn upload_chunk0_with_path_separator_in_name_rejects() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-G", true, 0, "../etc/passwd", dir.path(), Vec::new()),
        );
        assert!(r.error.contains("invalid filename"), "got: {}", r.error);
    }

    #[test]
    fn upload_rejects_transfer_id_with_path_separators() {
        // Defends against transfer_id being interpolated into the .partial filename.
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let bad = body_chunk0("../../etc", true, 0, "x.txt", dir.path(), Vec::new());
        let r = handle_upload_chunk(&store, "sess-1", bad);
        assert!(r.error.contains("invalid transfer_id"), "got: {}", r.error);
        assert_eq!(store.upload_count(), 0);
    }

    #[test]
    fn upload_rejects_empty_transfer_id() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("", true, 0, "x.txt", dir.path(), Vec::new()),
        );
        assert!(r.error.contains("invalid transfer_id"), "got: {}", r.error);
    }

    #[test]
    fn download_rejects_transfer_id_with_path_separators() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let path = dir.path().join("ok.bin");
        std::fs::write(&path, b"x").unwrap();
        let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
        let resp = handle_download_start(
            store.clone(),
            "sess-1",
            FileDownloadStartBody {
                transfer_id: "../etc/passwd".into(),
                path: path.to_str().unwrap().into(),
                ..Default::default()
            },
            tx,
        );
        assert!(
            resp.error.contains("invalid transfer_id"),
            "got: {}",
            resp.error
        );
        assert_eq!(store.download_count(), 0);
    }

    #[test]
    fn upload_chunk0_oversize_rejects() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        store.set_limits(1024, 0);
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-H", false, 1025, "big.bin", dir.path(), vec![0u8; 10]),
        );
        assert!(
            r.error.contains("exceeds 1024-byte upload limit"),
            "got: {}",
            r.error
        );
    }

    #[test]
    fn upload_chunk0_unlimited_when_limit_is_zero() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        // 0 = unlimited: the former hardcoded 50 MiB cap must not fire.
        store.set_limits(0, 0);
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-HU",
                false,
                50 * 1024 * 1024 + 1,
                "big.bin",
                dir.path(),
                vec![0u8; 10],
            ),
        );
        assert_eq!(r.error, "", "got: {}", r.error);
        assert_eq!(store.upload_count(), 1);
    }

    #[test]
    fn upload_rejects_control_character_filename() {
        // 2026-09-18 audit A2: the direct-upload path passed the raw
        // client-supplied name through — control characters in a filename
        // are never legitimate (terminal injection / display corruption).
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-CTRL",
                true,
                4,
                "bad\u{07}name.txt",
                dir.path(),
                b"data".to_vec(),
            ),
        );
        assert!(
            resp.error.contains("control character"),
            "got: {}",
            resp.error
        );
        assert!(!dir.path().join("bad\u{07}name.txt").exists());
        assert_eq!(store.upload_count(), 0);
    }

    #[test]
    fn upload_colon_filename_matches_platform_rule() {
        // A colon is legal on unix, the NTFS ADS separator on Windows — the
        // device refuses it only where it is dangerous, so the SAME transfer
        // must succeed or fail per the running OS.
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-COLON",
                true,
                4,
                "ads:name.txt",
                dir.path(),
                b"data".to_vec(),
            ),
        );
        if std::env::consts::OS == "windows" {
            assert!(
                resp.error.contains("alternate data stream"),
                "got: {}",
                resp.error
            );
            assert!(!dir.path().join("ads:name.txt").exists());
        } else {
            assert_eq!(resp.error, "");
            assert!(dir.path().join("ads:name.txt").exists());
        }
    }

    #[test]
    fn upload_chunk0_overshoot_rejects_and_cleans_partial() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        // Declare 10 bytes but send 100 in chunk 0 (single chunk, is_final=true).
        let resp = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-OS0",
                true,
                10,
                "overshoot.bin",
                dir.path(),
                vec![0u8; 100],
            ),
        );
        assert!(
            resp.error.contains("exceeds declared total_size"),
            "got: {}",
            resp.error
        );
        assert!(!dir.path().join("overshoot.bin").exists());
        assert_eq!(store.upload_count(), 0);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".partial."))
            .collect();
        assert!(leftovers.is_empty(), "leftover partials: {:?}", leftovers);
    }

    #[test]
    fn upload_multi_chunk_overshoot_rejects_at_overflow_chunk() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(TransferStore::new());
        // Declare total_size = 100, but send chunk 0 with 60 bytes (OK, 60 ≤ 100),
        // then chunk 1 with 60 bytes (now 120 > 100 — must reject).
        let r0 = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0("xfer-OS1", false, 100, "ovr.bin", dir.path(), vec![0u8; 60]),
        );
        assert_eq!(r0.error, "");
        assert_eq!(store.upload_count(), 1);

        let r1 = handle_upload_chunk(&store, "sess-1", body("xfer-OS1", 1, false, vec![0u8; 60]));
        assert!(
            r1.error.contains("exceeds declared total_size"),
            "got: {}",
            r1.error
        );
        assert_eq!(store.upload_count(), 0, "state must be dropped");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".partial."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn upload_chunk0_with_regular_file_as_path_rejects() {
        let dir = TempDir::new().unwrap();
        let regular_file = dir.path().join("notadir");
        std::fs::write(&regular_file, b"x").unwrap();
        let store = Arc::new(TransferStore::new());
        let r = handle_upload_chunk(
            &store,
            "sess-1",
            body_chunk0(
                "xfer-NF",
                true,
                0,
                "anything.txt",
                &regular_file,
                Vec::new(),
            ),
        );
        assert!(r.error.contains("not a directory"), "got: {}", r.error);
    }

    use tokio::runtime::Runtime;

    fn rt() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn store_arc() -> Arc<TransferStore> {
        Arc::new(TransferStore::new())
    }

    #[test]
    fn download_start_validates_missing_file() {
        let store = store_arc();
        let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
        let resp = handle_download_start(
            store.clone(),
            "sess-1",
            FileDownloadStartBody {
                transfer_id: "xfer-D1".into(),
                path: "/nonexistent/file.bin".into(),
                ..Default::default()
            },
            tx,
        );
        assert!(!resp.error.is_empty(), "expected error for missing file");
        assert_eq!(store.download_count(), 0);
    }

    #[test]
    fn download_start_validates_directory_path() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
        let resp = handle_download_start(
            store.clone(),
            "sess-1",
            FileDownloadStartBody {
                transfer_id: "xfer-D2".into(),
                path: dir.path().to_str().unwrap().into(),
                ..Default::default()
            },
            tx,
        );
        assert!(
            resp.error.contains("not a regular file"),
            "got: {}",
            resp.error
        );
    }

    #[test]
    fn download_start_tilde_path_prefix_resolves_home() {
        let home = TempDir::new().unwrap();
        let target = home.path().join("note.txt");
        std::fs::write(&target, b"hello").unwrap();
        let store = store_arc();
        let runtime = rt();

        let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        temp_env::with_var(home_var, Some(home.path().to_str().unwrap()), || {
            let resp = runtime.block_on(async {
                let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
                handle_download_start(
                    store.clone(),
                    "sess-1",
                    FileDownloadStartBody {
                        transfer_id: "xfer-Dtilde".into(),
                        path: "~/note.txt".into(),
                        ..Default::default()
                    },
                    tx,
                )
            });
            assert!(resp.error.is_empty(), "got: {}", resp.error);
            assert_eq!(resp.name, "note.txt");
        });
    }

    #[test]
    fn download_start_validates_oversize() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        store.set_limits(0, 1024);
        let big = dir.path().join("big.bin");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(1025).unwrap();
        let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
        let resp = handle_download_start(
            store.clone(),
            "sess-1",
            FileDownloadStartBody {
                transfer_id: "xfer-D3".into(),
                path: big.to_str().unwrap().into(),
                ..Default::default()
            },
            tx,
        );
        assert!(
            resp.error.contains("exceeds 1024-byte download limit"),
            "got: {}",
            resp.error
        );
    }

    #[test]
    fn download_start_unlimited_when_limit_is_zero() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        // 0 = unlimited: the former hardcoded 10 MiB cap must not fire.
        store.set_limits(0, 0);
        let big = dir.path().join("big.bin");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(10 * 1024 * 1024 + 1).unwrap();
        let runtime = rt();
        let resp = runtime.block_on(async {
            let (tx, _rx) = mpsc::channel::<DownloadFrame>(8);
            handle_download_start(
                store.clone(),
                "sess-1",
                FileDownloadStartBody {
                    transfer_id: "xfer-DU".into(),
                    path: big.to_str().unwrap().into(),
                    ..Default::default()
                },
                tx,
            )
        });
        assert!(resp.error.is_empty(), "got: {}", resp.error);
        assert_eq!(resp.total_size, 10 * 1024 * 1024 + 1);
    }

    #[test]
    fn download_streams_file_in_chunks_and_marks_final() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        let payload: Vec<u8> = (0..((CHUNK_SIZE * 2) + 500))
            .map(|i| (i % 256) as u8)
            .collect();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &payload).unwrap();

        // `handle_download_start` calls `tokio::spawn`, which requires a
        // runtime context. Build one runtime and drive everything through it.
        let runtime = rt();
        let store_for_async = store.clone();
        let path_str: String = path.to_str().unwrap().into();
        let (got, last_seen_final, total_size, total_chunks, name, err) =
            runtime.block_on(async move {
                let (tx, mut rx) = mpsc::channel::<DownloadFrame>(8);
                let resp = handle_download_start(
                    store_for_async,
                    "sess-1",
                    FileDownloadStartBody {
                        transfer_id: "xfer-D4".into(),
                        path: path_str,
                        ..Default::default()
                    },
                    tx,
                );
                let mut got: Vec<u8> = Vec::new();
                let mut last_seen_final = false;
                // CRITICAL: break on is_final, do NOT wait for channel close. The
                // sender task removes its own state entry after sending the final
                // chunk; the channel may stay open briefly while the sender returns.
                while let Some(frame) = rx.recv().await {
                    last_seen_final = frame.body.is_final;
                    got.extend_from_slice(&frame.body.data);
                    if frame.body.is_final {
                        break;
                    }
                }
                // Allow the sender task a moment to remove its state entry.
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                (
                    got,
                    last_seen_final,
                    resp.total_size,
                    resp.total_chunks,
                    resp.name,
                    resp.error,
                )
            });
        assert_eq!(err, "");
        assert_eq!(total_size, payload.len() as u64);
        assert_eq!(total_chunks, 3);
        assert_eq!(name, "data.bin");
        assert!(last_seen_final);
        assert_eq!(got, payload);
        assert_eq!(store.download_count(), 0, "state cleaned after final chunk");
    }

    #[test]
    fn cancel_drops_state_immediately() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        let payload = vec![0u8; CHUNK_SIZE * 4];
        let path = dir.path().join("cancel.bin");
        std::fs::write(&path, &payload).unwrap();

        // `handle_download_start` calls `tokio::spawn`, so it must run inside
        // a runtime context. Drive the whole test through one runtime.
        let runtime = rt();
        let store_for_async = store.clone();
        let path_str: String = path.to_str().unwrap().into();
        let (resp_err, count_after_start, count_after_cancel) = runtime.block_on(async move {
            let (tx, mut rx) = mpsc::channel::<DownloadFrame>(1);
            let resp = handle_download_start(
                store_for_async.clone(),
                "sess-1",
                FileDownloadStartBody {
                    transfer_id: "xfer-CX".into(),
                    path: path_str,
                    ..Default::default()
                },
                tx,
            );
            let count_after_start = store_for_async.download_count();
            // Cancel removes state immediately (synchronous).
            handle_cancel(
                &store_for_async,
                FileTransferCancelBody {
                    transfer_id: "xfer-CX".into(),
                    reason: "test".into(),
                    acked_bytes: 0,
                },
            );
            let count_after_cancel = store_for_async.download_count();
            // Drain at most a couple of chunks the sender already produced before
            // observing the cancel flag, then drop rx — bounded, no hang.
            for _ in 0..4 {
                tokio::select! {
                    _ = rx.recv() => {},
                    _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => break,
                }
            }
            (resp.error, count_after_start, count_after_cancel)
        });
        assert_eq!(resp_err, "");
        assert_eq!(count_after_start, 1, "state present after start");
        assert_eq!(count_after_cancel, 0, "cancel removes state synchronously");
    }

    #[test]
    fn download_truncation_after_metadata_omits_final_chunk() {
        // Simulates: metadata snapshot says N bytes, but file shrinks before read.
        // Expected: sender abandons without emitting `is_final`, browser-side
        // stall watchdog handles it.
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        let path = dir.path().join("shrinking.bin");

        let runtime = rt();
        let store_for_async = store.clone();
        let path_clone = path.clone();
        runtime.block_on(async move {
            // Write a CHUNK_SIZE * 2 + 100 file so handle_download_start sees N=3 chunks.
            let initial: Vec<u8> = (0..((CHUNK_SIZE * 2) + 100))
                .map(|i| (i % 256) as u8)
                .collect();
            std::fs::write(&path_clone, &initial).unwrap();

            let (tx, mut rx) = mpsc::channel::<DownloadFrame>(8);
            let resp = handle_download_start(
                store_for_async.clone(),
                "sess-1",
                FileDownloadStartBody {
                    transfer_id: "xfer-TR".into(),
                    path: path_clone.to_str().unwrap().into(),
                    ..Default::default()
                },
                tx,
            );
            assert_eq!(resp.error, "");
            assert_eq!(resp.total_chunks, 3);

            // Race: truncate the file before sender reads everything. Sleep a tiny
            // bit to ensure the spawn ran and may have started reading; then
            // truncate to a single byte.
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            std::fs::write(&path_clone, b"x").unwrap();

            // Drain whatever the sender produced before noticing the EOF mismatch.
            let mut last_seen_final = false;
            let mut frame_count = 0;
            loop {
                tokio::select! {
                    Some(frame) = rx.recv() => {
                        frame_count += 1;
                        last_seen_final = frame.body.is_final;
                        if frame.body.is_final { break; }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => break,
                }
            }
            // Either:
            // (a) The sender read the whole original file before we truncated — last frame is_final=true. OK, fine.
            // (b) The sender saw early EOF — last frame had is_final=false (or no frames at all).
            // We accept (a) as a benign race; we want to verify (b) is the expected behavior when truncation wins.
            // Assert: if we did NOT see is_final, state must still be cleaned up by sender's exit path.
            if !last_seen_final {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                assert_eq!(
                    store_for_async.download_count(),
                    0,
                    "sender must clean up state on truncation exit"
                );
            }
            let _ = frame_count;
        });
        let _ = path;
    }
    #[test]
    #[cfg(unix)]
    fn issue11_text_save_preserves_mode_and_symlink_target() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("note.txt");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &link).unwrap();
        let store = Arc::new(TransferStore::new());
        let content = vec![b'x'; 2 * 1024 * 1024];
        for (index, part) in content.chunks(128 * 1024).enumerate() {
            let mut request = body("editor-save", index as u32, index == 15, part.to_vec());
            if index == 0 {
                request.name = "note.txt".into();
                request.path = dir.path().to_string_lossy().into();
                request.total_size = content.len() as u64;
                request.write_in_place = true;
            }
            assert!(handle_upload_chunk(&store, "s", request).error.is_empty());
        }
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), content);
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[tokio::test]
    async fn issue11_cancel_metadata_stays_responsive_while_upload_io_holds_lock() {
        use tokio_util::sync::CancellationToken;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download");
        std::fs::write(&path, vec![b'x'; CHUNK_SIZE * 4]).unwrap();
        let store = Arc::new(TransferStore::new());
        let connection = store.connection_scope(&CancellationToken::new());
        let (tx, rx) = mpsc::channel(1);
        let (started, start_rx) = tokio::sync::oneshot::channel();
        let download_store = store.clone();
        store.enqueue_transfer(connection.token(), "s", "download", Box::new(move || {
            let result = handle_download_start(download_store, "s", FileDownloadStartBody {
                transfer_id: "download".into(), path: path.to_string_lossy().into(), ..Default::default()
            }, tx);
            started.send(result).unwrap();
        })).unwrap();
        assert!(start_rx.await.unwrap().error.is_empty());

        let (release, release_rx) = std::sync::mpsc::channel();
        let (unlock, wait) = std::sync::mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            let timed_out = release_rx.recv_timeout(std::time::Duration::from_secs(5)).is_err();
            unlock.send(()).ok();
            timed_out
        });
        let (locked, lock_rx) = tokio::sync::oneshot::channel();
        let busy = store.clone();
        store.enqueue_work(Box::new(move || {
            let _held = busy.uploads.lock().unwrap();
            locked.send(()).unwrap();
            wait.recv().unwrap();
        })).unwrap();
        lock_rx.await.unwrap();
        for _ in 0..16 {
            store.enqueue_work(Box::new(|| {})).unwrap();
        }
        // Neither metadata admission nor cancellation may touch the I/O lock.
        for _ in 0..64 {
            store.request_cancel("download");
        }
        for index in 0..1000 {
            store.request_cancel(&format!("unknown-{index}"));
        }
        {
            let controls = store.controls.lock().unwrap();
            assert_eq!(controls.by_id.len(), 1, "unknown cancels must not allocate markers");
            assert_eq!(controls.pending.len(), 1, "repeated cancels must coalesce");
        }
        release.send(()).ok();
        assert!(!watchdog.join().unwrap(), "cancel waited for a filesystem mutex");
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let (done, finished) = tokio::sync::oneshot::channel();
                if store.enqueue_work(Box::new(move || { done.send(()).ok(); })).is_ok() {
                    finished.await.unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(store.download_count(), 0);
        // The real blocking worker retains its permit until its pending send ends.
        drop(rx);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while store.download_workers.available_permits() != 4 {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn issue11_old_cancel_does_not_cancel_same_id_on_a_new_connection() {
        use tokio_util::sync::CancellationToken;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TransferStore::new());
        let parent = CancellationToken::new();
        let old = store.connection_scope(&parent);
        let (release, wait) = std::sync::mpsc::channel();
        let (started, start_rx) = tokio::sync::oneshot::channel();
        store.enqueue_work(Box::new(move || {
            started.send(()).unwrap();
            wait.recv_timeout(std::time::Duration::from_secs(5)).ok();
        })).unwrap();
        start_rx.await.unwrap();
        store.enqueue_transfer(old.token(), "old", "reused", Box::new(|| panic!("old job ran"))).unwrap();
        store.request_cancel("reused");
        drop(old);
        let new = store.connection_scope(&parent);
        let work_store = store.clone();
        let path = dir.path().to_path_buf();
        let (done, result) = tokio::sync::oneshot::channel();
        store.enqueue_transfer(new.token(), "new", "reused", Box::new(move || {
            done.send(handle_upload_chunk(&work_store, "new", body_chunk0(
                "reused", true, 3, "fresh", &path, b"new".to_vec(),
            ))).unwrap();
        })).unwrap();
        release.send(()).unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(3), result).await.unwrap().unwrap();
        assert!(reply.error.is_empty(), "{}", reply.error);
        assert_eq!(std::fs::read(dir.path().join("fresh")).unwrap(), b"new");
    }

    #[tokio::test]
    async fn issue11_transfer_lane_rejects_overflow_and_preserves_admitted_order() {
        let store = Arc::new(TransferStore::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        let (release, wait) = std::sync::mpsc::channel();
        let (started, start_rx) = tokio::sync::oneshot::channel();
        let output = order.clone();
        store
            .enqueue_work(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                output.lock().unwrap().push(0);
            }))
            .unwrap();
        start_rx.await.unwrap();
        for index in 1..=16 {
            let output = order.clone();
            store
                .enqueue_work(Box::new(move || output.lock().unwrap().push(index)))
                .unwrap();
        }
        assert!(store
            .enqueue_work(Box::new(|| panic!("overflow job ran")))
            .is_err());
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while order.lock().unwrap().len() < 17 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(*order.lock().unwrap(), (0..17).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn issue11_cancel_does_not_release_a_still_blocked_download_worker_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stream");
        std::fs::write(&path, vec![b'x'; CHUNK_SIZE * 4]).unwrap();
        let store = Arc::new(TransferStore::new());
        let mut receivers = Vec::new();
        for index in 0..4 {
            let (tx, rx) = mpsc::channel(1);
            receivers.push(rx);
            let reply = handle_download_start(
                store.clone(),
                "s",
                FileDownloadStartBody {
                    transfer_id: format!("worker-{index}"),
                    path: path.to_string_lossy().into(),
                    ..Default::default()
                },
                tx,
            );
            assert!(reply.error.is_empty());
        }
        handle_cancel(
            &store,
            FileTransferCancelBody {
                transfer_id: "worker-0".into(),
                reason: "test".into(),
                acked_bytes: 0,
            },
        );
        let (tx, _rx) = mpsc::channel(1);
        let reply = handle_download_start(
            store.clone(),
            "s",
            FileDownloadStartBody {
                transfer_id: "worker-new".into(),
                path: path.to_string_lossy().into(),
                ..Default::default()
            },
            tx,
        );
        assert!(!reply.error.is_empty());
        drop(receivers);
    }
    #[test]
    #[cfg(unix)]
    fn issue11_text_save_can_edit_a_file_inside_a_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note");
        std::fs::write(&path, b"before").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let store = Arc::new(TransferStore::new());
        let mut request = body_chunk0(
            "editor-readonly-dir",
            true,
            5,
            "note",
            dir.path(),
            b"after".to_vec(),
        );
        request.write_in_place = true;
        let result = handle_upload_chunk(&store, "s", request);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.error.is_empty(), "{}", result.error);
        assert_eq!(std::fs::read(path).unwrap(), b"after");
    }
    #[tokio::test]
    async fn issue11_disconnect_cleanup_survives_a_full_lane_and_fences_old_requests() {
        use tokio_util::sync::CancellationToken;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TransferStore::new());
        let parent = CancellationToken::new();
        let old = store.connection_scope(&parent);
        let old_token = old.token().clone();
        let (release_request, release_rx) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let timeout_fired = Arc::new(AtomicBool::new(false));
        let timed_out = timeout_fired.clone();
        // Bound a regressed synchronous cleanup's deadlock, without relying
        // on a timer running on the executor it would have blocked.
        let unlock = std::thread::spawn(move || {
            if release_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_err()
            {
                timed_out.store(true, Ordering::SeqCst);
            }
            release.send(()).unwrap();
        });
        let (started, start_rx) = tokio::sync::oneshot::channel();
        let busy = store.clone();
        let path = dir.path().to_path_buf();
        store
            .enqueue_for_connection(
                old.token(),
                Box::new(move || {
                    let reply = handle_upload_chunk(
                        &busy,
                        "old",
                        body_chunk0("started", false, 6, "started", &path, b"old".to_vec()),
                    );
                    assert!(reply.error.is_empty());
                    let held = busy.uploads.lock().unwrap();
                    let partial = held.get("started").unwrap().partial.clone();
                    started.send(partial).unwrap();
                    wait.recv().unwrap();
                    drop(held);
                }),
            )
            .unwrap();
        let partial = start_rx.await.unwrap();
        for index in 0..16 {
            let queued = store.clone();
            let path = dir.path().to_path_buf();
            store
                .enqueue_for_connection(
                    old.token(),
                    Box::new(move || {
                        let id = format!("stale-{index}");
                        let reply = handle_upload_chunk(
                            &queued,
                            "old",
                            body_chunk0(&id, true, 5, &id, &path, b"stale".to_vec()),
                        );
                        assert!(reply.error.is_empty());
                    }),
                )
                .unwrap();
        }
        drop(old); // Must not wait for the mutex; cleanup wake-up cannot fit.
        assert!(old_token.is_cancelled());
        assert!(!parent.is_cancelled());
        release_request.send(()).ok();
        unlock.join().unwrap();
        assert!(
            !timeout_fired.load(Ordering::SeqCst),
            "disconnect blocked the runtime waiting for file I/O"
        );
        let current = store.connection_scope(&parent);
        assert!(!current.token().is_cancelled());
        while store.work.get().unwrap().capacity() == 0 {
            tokio::task::yield_now().await;
        }
        let fresh = store.clone();
        let path = dir.path().to_path_buf();
        let (done, done_rx) = tokio::sync::oneshot::channel();
        store
            .enqueue_for_connection(
                current.token(),
                Box::new(move || {
                    // The coalesced cleanup barrier runs before this new operation.
                    assert_eq!(fresh.upload_count(), 0);
                    done.send(handle_upload_chunk(
                        &fresh,
                        "new",
                        body_chunk0("fresh", true, 3, "fresh", &path, b"new".to_vec()),
                    ))
                    .unwrap();
                }),
            )
            .unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(3), done_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(reply.error.is_empty());
        assert!(!partial.exists());
        assert_eq!(std::fs::read(dir.path().join("fresh")).unwrap(), b"new");
        for index in 0..16 {
            assert!(!dir.path().join(format!("stale-{index}")).exists());
        }
    }
    #[tokio::test(start_paused = true)]
    async fn issue11_idle_file_lanes_release_blocking_workers() {
        let dir = tempfile::tempdir().unwrap();
        let (responses, mut replies) = mpsc::channel(2);
        let legacy = crate::file_ops::FileOperationQueue::new(responses.clone());
        legacy.enqueue(
            &responses,
            crate::ws::TerminalMessage {
                msg_type: "file_list".into(),
                cwd: dir.path().to_string_lossy().into(),
                ..Default::default()
            },
        );
        assert_eq!(replies.recv().await.unwrap().status, "ok");
        let store = Arc::new(TransferStore::new());
        let (done, finished) = tokio::sync::oneshot::channel();
        store
            .enqueue_work(Box::new(move || {
                done.send(()).unwrap();
            }))
            .unwrap();
        finished.await.unwrap();
        let (stop, stopped) = std::sync::mpsc::channel();
        let (real_timeout, timeout_rx) = tokio::sync::oneshot::channel();
        // A real-time guard bounds the failure if a persistent blocking_recv
        // prevents Tokio's paused clock from advancing while both lanes idle.
        let guard = std::thread::spawn(move || {
            if stopped
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_err()
            {
                real_timeout.send(()).ok();
            }
        });
        let advanced = tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => true,
            _ = timeout_rx => false,
        };
        stop.send(()).ok();
        guard.join().unwrap();
        assert!(advanced, "idle filesystem lanes retained blocking workers");
    }

    #[test]
    fn download_resumes_from_aligned_offset_and_resets_when_size_changes() {
        let dir = TempDir::new().unwrap();
        let store = store_arc();
        let payload: Vec<u8> = (0..((CHUNK_SIZE * 2) + 500))
            .map(|i| ((i * 31) % 251) as u8)
            .collect();
        let path = dir.path().join("resumable.bin");
        std::fs::write(&path, &payload).unwrap();

        let runtime = rt();
        // 1. Resume from CHUNK_SIZE with matching expected_size -> streams chunks 1 and 2 only.
        let store_cl = store.clone();
        let path_str = path.to_str().unwrap().to_string();
        let expected_len = payload.len() as u64;
        let (resp, frames) = runtime.block_on(async move {
            let (tx, mut rx) = mpsc::channel::<DownloadFrame>(8);
            let resp = handle_download_start(
                store_cl,
                "sess-1",
                FileDownloadStartBody {
                    transfer_id: "xfer-resume-ok".into(),
                    path: path_str,
                    offset: CHUNK_SIZE as u64,
                    expected_size: expected_len,
                    window_bytes: 0,
                },
                tx,
            );
            let mut frames = Vec::new();
            while let Some(frame) = rx.recv().await {
                let done = frame.body.is_final;
                frames.push(frame.body);
                if done {
                    break;
                }
            }
            (resp, frames)
        });
        assert!(resp.error.is_empty());
        assert_eq!(resp.total_size, payload.len() as u64);
        assert_eq!(resp.total_chunks, 3);
        assert_eq!(resp.resume_offset, CHUNK_SIZE as u64);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].chunk_idx, 1);
        assert!(!frames[0].is_final);
        assert_eq!(frames[1].chunk_idx, 2);
        assert!(frames[1].is_final);
        let mut assembled = payload[..CHUNK_SIZE].to_vec();
        for f in &frames {
            assembled.extend_from_slice(&f.data);
        }
        assert_eq!(assembled, payload);

        // 2. If expected_size mismatches (file changed on disk), reset resume_offset to 0.
        let store_cl2 = store.clone();
        let path_str2 = path.to_str().unwrap().to_string();
        let (resp2, first_idx) = runtime.block_on(async move {
            let (tx, mut rx) = mpsc::channel::<DownloadFrame>(8);
            let resp = handle_download_start(
                store_cl2,
                "sess-1",
                FileDownloadStartBody {
                    transfer_id: "xfer-resume-mismatch".into(),
                    path: path_str2,
                    offset: CHUNK_SIZE as u64,
                    expected_size: expected_len + 1,
                    window_bytes: 0,
                },
                tx,
            );
            let first = rx.recv().await.unwrap();
            let first_idx = first.body.chunk_idx;
            while let Some(f) = rx.recv().await {
                if f.body.is_final {
                    break;
                }
            }
            (resp, first_idx)
        });
        assert!(resp2.error.is_empty());
        assert_eq!(resp2.resume_offset, 0);
        assert_eq!(first_idx, 0);
    }

    #[test]
    fn download_sliding_window_pauses_until_acked_and_completes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("windowed.bin");
        // 2 MiB = 8 chunks of 256 KiB; window = 1 MiB = 4 chunks.
        let total = 2 * 1024 * 1024;
        let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let store = Arc::new(TransferStore::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let store_cl = store.clone();
        let path_str = path.to_str().unwrap().to_string();
        let (resp, received) = runtime.block_on(async move {
            let (tx, mut rx) = mpsc::channel::<DownloadFrame>(16);
            let resp = handle_download_start(
                store_cl.clone(),
                "sess-win",
                FileDownloadStartBody {
                    transfer_id: "xfer-win-1".into(),
                    path: path_str,
                    offset: 0,
                    expected_size: 0,
                    window_bytes: MIN_DOWNLOAD_WINDOW_BYTES,
                },
                tx,
            );
            assert_eq!(resp.window_bytes, MIN_DOWNLOAD_WINDOW_BYTES);
            let mut got = Vec::new();
            for expected_idx in 0..4u32 {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                    .expect("first window chunks must arrive")
                    .unwrap();
                assert_eq!(frame.body.chunk_idx, expected_idx);
                got.extend_from_slice(&frame.body.data);
            }
            // Chunk 4 must NOT arrive before ack advances the window.
            let stalled =
                tokio::time::timeout(std::time::Duration::from_millis(120), rx.recv()).await;
            assert!(
                stalled.is_err(),
                "sender must pause once window_bytes is full"
            );

            // Ack the first 1 MiB via FileTransferCancelBody.acked_bytes (same path as wire).
            handle_cancel(
                &store_cl,
                FileTransferCancelBody {
                    transfer_id: "xfer-win-1".into(),
                    reason: String::new(),
                    acked_bytes: MIN_DOWNLOAD_WINDOW_BYTES,
                },
            );
            for expected_idx in 4..8u32 {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                    .expect("remaining chunks must arrive after ack")
                    .unwrap();
                assert_eq!(frame.body.chunk_idx, expected_idx);
                assert_eq!(frame.body.is_final, expected_idx == 7);
                got.extend_from_slice(&frame.body.data);
            }
            (resp, got)
        });
        assert!(resp.error.is_empty());
        assert_eq!(received, payload);
    }
}

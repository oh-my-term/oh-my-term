//! Streaming file transfer: strict filename validation, credit-based
//! backpressure and receive-side invariants (design §5.3).
//!
//! The state machines here are transport-free: the caller feeds them chunks
//! after decrypting a `FILE_CHUNK` and writes the bytes to its own sink.

use crate::wire::{FileOffer, FileWindow};
use crate::{PeerError, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const MIN_CHUNK_SIZE: u32 = 16 * 1024;
pub const MAX_CHUNK_SIZE: u32 = 256 * 1024;
pub const WINDOW_BYTES: u64 = 2 * 1024 * 1024;
pub const WINDOW_ADVANCE_BYTES: u64 = 512 * 1024;

/// Reject anything that could escape the target directory or produce an
/// ambiguous name. This is intentionally stricter than `save_file.rs` (which
/// takes a basename); names that need sanitising are refused, not rewritten.
pub fn validate_filename(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(PeerError::Protocol("empty filename"));
    }
    if name.len() > crate::wire::FILENAME_MAX_BYTES {
        return Err(PeerError::Protocol("filename is too long"));
    }
    if name.trim() != name {
        return Err(PeerError::Protocol("filename has leading or trailing whitespace"));
    }
    if name == "." || name == ".." || name.ends_with('.') {
        return Err(PeerError::Protocol("filename is a reserved path segment"));
    }
    for ch in name.chars() {
        if ch == '/' || ch == '\\' || ch == ':' || ch == '\0' || ch.is_control() {
            return Err(PeerError::Protocol("filename contains a forbidden character"));
        }
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Err(PeerError::Protocol("filename is a reserved Windows device name"));
    }
    Ok(())
}

/// Sender-side credit accounting.
pub struct SenderFlow {
    total: u64,
    chunk_size: u32,
    sent: u64,
    allowed: u64,
}

impl SenderFlow {
    pub fn new(offer: &FileOffer) -> Result<Self> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&offer.chunk_size) {
            return Err(PeerError::Protocol("chunk size out of range"));
        }
        Ok(Self {
            total: offer.total_bytes,
            chunk_size: offer.chunk_size,
            sent: 0,
            allowed: 0,
        })
    }

    /// Apply a `FILE_ACCEPT`. `resume_offset` must be zero in this protocol
    /// version.
    pub fn accept(&mut self, initial_granted_limit: u64, resume_offset: u64) -> Result<()> {
        if resume_offset != 0 {
            return Err(PeerError::Protocol("resume is not supported"));
        }
        if initial_granted_limit > self.total {
            return Err(PeerError::Protocol("granted limit exceeds the declared total"));
        }
        self.allowed = initial_granted_limit;
        Ok(())
    }

    /// Apply a monotonic `FILE_WINDOW`; a duplicate or regressing window is
    /// ignored rather than trusted.
    pub fn on_window(&mut self, window: &FileWindow) -> Result<()> {
        if window.acked_offset > self.sent {
            return Err(PeerError::Protocol("window acknowledges unsent bytes"));
        }
        if window.granted_limit > self.total {
            return Err(PeerError::Protocol("window grants beyond the declared total"));
        }
        if window.granted_limit < self.allowed {
            return Ok(());
        }
        self.allowed = window.granted_limit;
        Ok(())
    }

    /// Bytes the sender may put into the next chunk, or `None` when the
    /// window is closed or the file is complete.
    pub fn next_chunk_len(&self) -> Option<usize> {
        if self.sent >= self.total || self.allowed <= self.sent {
            return None;
        }
        let remaining = self.total - self.sent;
        let credit = self.allowed - self.sent;
        Some(remaining.min(credit).min(self.chunk_size as u64) as usize)
    }

    pub fn advance(&mut self, len: usize) -> Result<()> {
        let len = len as u64;
        if len == 0 {
            return Err(PeerError::Protocol("empty file chunk"));
        }
        let end = self
            .sent
            .checked_add(len)
            .ok_or(PeerError::Protocol("sent offset overflow"))?;
        if end > self.total || end > self.allowed {
            return Err(PeerError::Protocol("chunk exceeds the credit or total"));
        }
        self.sent = end;
        Ok(())
    }

    pub fn sent(&self) -> u64 {
        self.sent
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn is_sent_out(&self) -> bool {
        self.sent == self.total
    }
}

/// Receiver-side state machine. The caller owns the actual sink and passes
/// each decrypted chunk through [`IncomingTransfer::push_chunk`].
pub struct IncomingTransfer {
    pub offer: FileOffer,
    expected_offset: u64,
    granted_limit: u64,
    hasher: Sha256,
}

impl IncomingTransfer {
    pub fn new(offer: FileOffer) -> Result<Self> {
        validate_filename(&offer.filename)?;
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&offer.chunk_size) {
            return Err(PeerError::Protocol("chunk size out of range"));
        }
        let granted_limit = WINDOW_BYTES.min(offer.total_bytes);
        Ok(Self {
            offer,
            expected_offset: 0,
            granted_limit,
            hasher: Sha256::new(),
        })
    }

    pub fn expected_offset(&self) -> u64 {
        self.expected_offset
    }

    pub fn granted_limit(&self) -> u64 {
        self.granted_limit
    }

    pub fn total(&self) -> u64 {
        self.offer.total_bytes
    }

    /// Validate one chunk before it is written. Returns the number of bytes
    /// acknowledged since the last window; the caller should send a
    /// `FILE_WINDOW` when it is non-zero.
    pub fn push_chunk(&mut self, offset: u64, data: &[u8]) -> Result<u64> {
        if data.is_empty() {
            return Err(PeerError::Protocol("empty file chunk"));
        }
        if data.len() > self.offer.chunk_size as usize {
            return Err(PeerError::Protocol("chunk exceeds the negotiated size"));
        }
        if offset != self.expected_offset {
            return Err(PeerError::Protocol("file chunk is not contiguous"));
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(PeerError::Protocol("file offset overflow"))?;
        if end > self.granted_limit {
            return Err(PeerError::Protocol("file chunk exceeds the granted credit"));
        }
        if end > self.offer.total_bytes {
            return Err(PeerError::Protocol("file chunk exceeds the declared total"));
        }
        self.hasher.update(data);
        self.expected_offset = end;
        let mut advanced = 0;
        while self.granted_limit < self.offer.total_bytes
            && self.expected_offset >= self.granted_limit.saturating_sub(WINDOW_BYTES)
                + WINDOW_ADVANCE_BYTES
        {
            let next = self
                .granted_limit
                .saturating_add(WINDOW_ADVANCE_BYTES)
                .min(self.offer.total_bytes);
            advanced += next - self.granted_limit;
            self.granted_limit = next;
        }
        Ok(advanced)
    }

    /// Validate `FILE_FINISH` and return the computed digest.
    pub fn finish(&self, total_bytes: u64, sha256: &[u8; 32]) -> Result<()> {
        if total_bytes != self.offer.total_bytes {
            return Err(PeerError::Protocol("finish total does not match the offer"));
        }
        if self.expected_offset != self.offer.total_bytes {
            return Err(PeerError::Protocol("finish arrived before all bytes"));
        }
        let digest: [u8; 32] = self.hasher.clone().finalize().into();
        if &digest != sha256 {
            return Err(PeerError::Protocol("file digest mismatch"));
        }
        Ok(())
    }

    /// Digest of the bytes received so far (used by zero-byte files).
    pub fn digest(&self) -> [u8; 32] {
        self.hasher.clone().finalize().into()
    }
}

/// Staging directory (same volume as the receive directory) so publication is
/// an atomic hard link instead of a cross-device copy.
pub const STAGING_DIR: &str = ".omt-peer-staging";

/// Receive-side sink: every byte lands in a staging `.part` file and is only
/// published after the digest check, with no overwrite.
pub struct IncomingSink {
    staging: PathBuf,
    lock: PathBuf,
    file: std::fs::File,
    bytes_written: u64,
}

impl IncomingSink {
    pub fn create(receive_dir: &Path, transfer_id: &[u8; 16]) -> Result<Self> {
        let staging_dir = receive_dir.join(STAGING_DIR);
        std::fs::create_dir_all(&staging_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&staging_dir)?.permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(&staging_dir, perms)?;
        }
        let name = format!(".omt-peer-{}-{}.part", crate::domains::hex_encode(transfer_id), std::process::id());
        let path = staging_dir.join(&name);
        let lock = staging_dir.join(format!(".omt-peer-{}-{}.lock", crate::domains::hex_encode(transfer_id), std::process::id()));
        // The lock file is created with `create_new`: a second sink for the
        // same transfer id (two concurrent streams, or a stale lock after a
        // crash) must not truncate the first one's bytes. Sweeping removes
        // locks older than the staleness window.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    PeerError::Other("duplicate transfer id".into())
                } else {
                    PeerError::Io(e)
                }
            })?;
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) => {
                let _ = std::fs::remove_file(&lock);
                return Err(PeerError::Io(e));
            }
        };
        Ok(Self {
            staging: path,
            lock,
            file,
            bytes_written: 0,
        })
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.file.write_all(data)?;
        self.bytes_written += data.len() as u64;
        Ok(())
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    #[cfg(test)]
    pub(super) fn reopen_read_only(&mut self) -> std::io::Result<()> {
        self.file = std::fs::File::open(&self.staging)?;
        Ok(())
    }

    /// Flush and publish into `receive_dir` under a non-colliding name.
    pub fn publish(self, receive_dir: &Path, filename: &str) -> Result<PathBuf> {
        self.publish_with_handle(receive_dir, filename).map(|(path, _)| path)
    }

    pub(crate) fn publish_with_handle(
        self,
        receive_dir: &Path,
        filename: &str,
    ) -> Result<(PathBuf, Option<std::fs::File>)> {
        self.file.sync_all()?;
        // The file handle stays open (and is flushed) while the hard link is
        // created; `Drop` then sees the staging path already gone.
        let (path, copied_file) = publish_no_overwrite_inner(&self.staging, receive_dir, filename)?;
        Ok((path, copied_file.or_else(|| self.file.try_clone().ok())))
    }
}

impl Drop for IncomingSink {
    fn drop(&mut self) {
        // A failed/cancelled transfer leaves no partial data behind. After a
        // successful `publish` both paths are already gone.
        if self.staging.exists() {
            let _ = std::fs::remove_file(&self.staging);
        }
        if self.lock.exists() {
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

/// Atomically link `staging` into `receive_dir` under the first free name.
/// `hard_link` fails with `AlreadyExists` instead of replacing, which is
/// exactly the no-overwrite guarantee we need; on filesystems without hard
/// links, fall back to an exclusive `create_new` copy.
pub fn publish_no_overwrite(staging: &Path, receive_dir: &Path, filename: &str) -> Result<PathBuf> {
    publish_no_overwrite_inner(staging, receive_dir, filename).map(|(path, _)| path)
}

fn publish_no_overwrite_inner(
    staging: &Path,
    receive_dir: &Path,
    filename: &str,
) -> Result<(PathBuf, Option<std::fs::File>)> {
    validate_filename(filename)?;
    std::fs::create_dir_all(receive_dir)?;
    for attempt in 0..10_000u32 {
        let candidate = receive_dir.join(unique_name(filename, attempt));
        match std::fs::hard_link(staging, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(staging);
                return Ok((candidate, None));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Cross-device or no hard-link support: exclusive copy.
                match copy_exclusive(staging, &candidate) {
                    Ok(file) => {
                        let _ = std::fs::remove_file(staging);
                        return Ok((candidate, Some(file)));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(PeerError::Io(e)),
                }
            }
        }
    }
    Err(PeerError::Other("no free filename after 10000 attempts".into()))
}

fn copy_exclusive(from: &Path, to: &Path) -> std::io::Result<std::fs::File> {
    let mut source = std::fs::File::open(from)?;
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    let result = (|| {
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = source.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            target.write_all(&buffer[..read])?;
        }
        target.sync_all()
    })();
    if let Err(error) = result {
        // Never leave a truncated file under the final, user-visible name.
        drop(target);
        let _ = std::fs::remove_file(to);
        return Err(error);
    }
    Ok(target)
}

/// `report.pdf`, then `report (1).pdf`, `report (2).pdf`, ...
fn unique_name(filename: &str, attempt: u32) -> String {
    if attempt == 0 {
        return filename.to_string();
    }
    let path = Path::new(filename);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => format!(
            "{} ({attempt}).{}",
            stem.to_string_lossy(),
            ext.to_string_lossy()
        ),
        _ => format!("{filename} ({attempt})"),
    }
}

/// Remove abandoned `.part` files left by a crashed process. Files newer than
/// `max_age` are kept: another live process may still own them.
pub fn sweep_staging(receive_dir: &Path, max_age: Duration) -> Result<usize> {
    let staging_dir = receive_dir.join(STAGING_DIR);
    let entries = match std::fs::read_dir(&staging_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(PeerError::Io(e)),
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_part = name.ends_with(".part");
        let is_lock = name.ends_with(".lock");
        if !name.starts_with(".omt-peer-") || !(is_part || is_lock) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|modified| {
                now.duration_since(modified)
                    .map(|age| age > max_age)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if stale && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::FileOffer;

    fn offer(total: u64) -> FileOffer {
        FileOffer {
            transfer_id: [1u8; 16],
            total_bytes: total,
            chunk_size: 16 * 1024,
            filename: "notes.txt".into(),
            mime: "text/plain".into(),
        }
    }

    #[test]
    fn filename_validation_is_strict() {
        for good in ["notes.txt", "a b.pdf", "报告.md", "COM10.txt", "auxiliary.txt"] {
            assert!(validate_filename(good).is_ok(), "{good}");
        }
        for bad in [
            "", " a", "a ", ".", "..", "a.", "a/b", "a\\b", "a:b", "a\0b", "a\nb",
            &"x".repeat(256), "CON", "con.txt", "NUL", "com1", "LPT9.log", "aux.txt.bak",
        ] {
            assert!(validate_filename(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sender_respects_monotonic_credit_and_total() {
        let offer = offer(100_000);
        let mut flow = SenderFlow::new(&offer).unwrap();
        assert_eq!(flow.next_chunk_len(), None);
        flow.accept(32_768, 0).unwrap();
        assert_eq!(flow.next_chunk_len(), Some(16 * 1024));
        flow.advance(16 * 1024).unwrap();
        assert_eq!(flow.next_chunk_len(), Some(16 * 1024));
        flow.advance(16 * 1024).unwrap();
        assert_eq!(flow.next_chunk_len(), None);
        let window = FileWindow {
            transfer_id: [1u8; 16],
            acked_offset: 32_768,
            granted_limit: 65_536,
        };
        flow.on_window(&window).unwrap();
        assert_eq!(flow.next_chunk_len(), Some(16 * 1024));
        // A regressing window is ignored, not applied.
        flow.on_window(&FileWindow {
            transfer_id: [1u8; 16],
            acked_offset: 0,
            granted_limit: 100,
        })
        .unwrap();
        assert!(flow.next_chunk_len().is_some());
        // A window beyond the total is a protocol violation.
        assert!(flow
            .on_window(&FileWindow {
                transfer_id: [1u8; 16],
                acked_offset: 0,
                granted_limit: 200_000,
            })
            .is_err());
        // Resuming is refused in v1.
        assert!(flow.accept(10, 5).is_err());
    }

    #[test]
    fn receiver_enforces_contiguity_credit_and_digest() {
        let mut incoming = IncomingTransfer::new(offer(64 * 1024)).unwrap();
        let data = vec![9u8; 16 * 1024];
        assert!(incoming.push_chunk(1, &data).is_err());
        incoming.push_chunk(0, &data).unwrap();
        assert!(incoming.push_chunk(0, &data).is_err());
        // Exceeding the granted limit (the initial window is min(2 MiB, total)
        // = total here, so an oversize chunk is caught by the total).
        let too_big = vec![0u8; 16 * 1024 + 1];
        assert!(incoming.push_chunk(16 * 1024, &too_big).is_err());
        incoming.push_chunk(16 * 1024, &data).unwrap();
        incoming.push_chunk(32 * 1024, &data).unwrap();
        incoming.push_chunk(48 * 1024, &data).unwrap();
        let digest = incoming.digest();
        assert!(incoming.finish(64 * 1024, &[0u8; 32]).is_err());
        incoming.finish(64 * 1024, &digest).unwrap();
    }

    #[test]
    fn zero_byte_files_finish_with_the_empty_digest() {
        let incoming = IncomingTransfer::new(offer(0)).unwrap();
        let empty = Sha256::new().finalize().into();
        incoming.finish(0, &empty).unwrap();
    }

    #[test]
    fn window_advances_in_bounded_steps() {
        let mut incoming = IncomingTransfer::new(offer(8 * 1024 * 1024)).unwrap();
        let initial = incoming.granted_limit();
        assert_eq!(initial, WINDOW_BYTES);
        let chunk = vec![1u8; 16 * 1024];
        let mut total_advanced = 0u64;
        while incoming.expected_offset() < 8 * 1024 * 1024 {
            let advanced = incoming
                .push_chunk(incoming.expected_offset(), &chunk)
                .unwrap();
            total_advanced += advanced;
        }
        assert!(total_advanced > 0);
        assert_eq!(incoming.granted_limit(), 8 * 1024 * 1024);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("omt-peer-file-{tag}-{nanos}"))
    }

    #[test]
    fn publish_never_overwrites_and_stages_are_cleaned() {
        let dir = temp_dir("publish");
        let incoming = IncomingTransfer::new(offer(0)).unwrap();
        let _ = &incoming;
        let mut sink = IncomingSink::create(&dir, &[4u8; 16]).unwrap();
        sink.write(b"hello").unwrap();
        let first = sink.publish(&dir, "notes.txt").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"hello");
        assert!(!first.with_extension("part").exists());

        let mut sink = IncomingSink::create(&dir, &[5u8; 16]).unwrap();
        sink.write(b"second").unwrap();
        let second = sink.publish(&dir, "notes.txt").unwrap();
        assert_eq!(second.file_name().unwrap(), "notes (1).txt");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        // The original is untouched.
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"hello");

        let staging = dir.join(STAGING_DIR);
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_sink_for_the_same_transfer_id_is_rejected() {
        let dir = temp_dir("dup");
        let first = IncomingSink::create(&dir, &[7u8; 16]).unwrap();
        let second = IncomingSink::create(&dir, &[7u8; 16]);
        assert!(second.is_err(), "duplicate transfer id must not share staging");
        drop(first);
        // After the owner is gone the id is reusable (no stale lock).
        IncomingSink::create(&dir, &[7u8; 16]).expect("lock released on drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_sink_leaves_no_partial_file() {
        let dir = temp_dir("cancel");
        {
            let mut sink = IncomingSink::create(&dir, &[6u8; 16]).unwrap();
            sink.write(b"partial").unwrap();
        }
        assert_eq!(
            std::fs::read_dir(dir.join(STAGING_DIR)).unwrap().count(),
            0
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1); // staging dir only
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_only_removes_stale_staging_files() {
        let dir = temp_dir("sweep");
        let staging = dir.join(STAGING_DIR);
        std::fs::create_dir_all(&staging).unwrap();
        let part = staging.join(".omt-peer-aa-bb.part");
        std::fs::write(&part, b"x").unwrap();
        let keep = staging.join("unrelated.txt");
        std::fs::write(&keep, b"x").unwrap();
        // Fresh staged files belong to a live transfer.
        assert_eq!(sweep_staging(&dir, Duration::from_secs(3600)).unwrap(), 0);
        assert!(part.exists());
        assert_eq!(sweep_staging(&dir, Duration::ZERO).unwrap(), 1);
        assert!(!part.exists());
        assert!(keep.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

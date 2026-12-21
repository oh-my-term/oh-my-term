//! Session last-page cache: device-side persistence of a session's final
//! rendered page (design: docs on the feature train; codex design review
//! 2026-10-13 adopted in full).
//!
//! WHY ON DEVICE: snapshot content is E2E-encrypted browser⇄device, so
//! omts can never serve or store it — the device is the only endpoint
//! that holds the plaintext picture, which makes it the only place the
//! last page can outlive the session.
//!
//! NEW DISK EXPOSURE (documented deliberately): before this feature, PTY
//! output never reached the device disk. The cache stores a
//! truncation-bounded ANSI snapshot of the final page under
//! `~/.omt/session-cache/` (0700 dir, 0600 files, owner-only) for a
//! configurable TTL (default 30 days). `last_page_enabled = false` in
//! client.conf turns the feature off entirely (no writes, no serving).
//!
//! Write policy (the lost-session core): every picture mutation bumps a
//! per-session generation; a flush worker samples under the session
//! commit lock together with that generation and writes OUTSIDE the lock
//! — a write confirms only the generation it sampled, so mutations that
//! land mid-write keep the session dirty (no lost tail). Graceful exits
//! (user close, PTY exit, holder stop) all converge on the wait thread,
//! which takes one FINAL, fsynced capture before publishing the exit
//! verdict. Hard death (kill -9, power loss) is covered by the periodic
//! flush alone: at most `max_staleness` of tail is lost, which is the
//! documented bound.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// File-name guard: session ids are server-minted UUIDs in practice, but
/// the cache layer refuses anything outside `[A-Za-z0-9-]{1,64}` before it
/// ever touches a path — an inbound sid is attacker-controlled surface
/// otherwise (path traversal, `..`, absolute paths).
pub fn valid_sid(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= 64
        && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub const SCHEMA: u32 = 1;

/// Serialized form of one cached page. `captured_at_unix` (seconds) is the
/// TTL authority — NOT the file mtime (rename churn would blur it); reads
/// ALWAYS check it, the periodic sweep is only an optimization.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LastPageRecord {
    pub schema: u32,
    pub sid: String,
    pub captured_at_unix: u64,
    pub cols: u16,
    pub rows: u16,
    /// Present on the FINAL capture (wait thread); absent on periodic
    /// flushes of a still-live session.
    pub exit_code: Option<i32>,
    /// Normalized ANSI snapshot bytes (same shape the legacy refresh
    /// pipeline emits), standard-base64.
    pub data_b64: String,
}

/// Policy knobs — all sourced from client.conf (`last_page_*` keys),
/// every one of them user-settable per the feature contract.
#[derive(Debug, Clone, PartialEq)]
pub struct LastPagePolicy {
    pub enabled: bool,
    /// Flush a dirty session once output has been quiet this long.
    pub debounce: Duration,
    /// Force a flush when a mutation has stayed unwritten this long
    /// (bounds both disk pressure and the hard-death tail loss).
    pub max_staleness: Duration,
    /// Serve-and-keep window, measured from `captured_at_unix`.
    pub ttl: Duration,
    /// Sampling byte budget for one cached page (truncation-bounded, same
    /// rule as a live refresh).
    pub max_bytes: usize,
}

pub const DEFAULT_ENABLED: bool = true;
pub const DEFAULT_DEBOUNCE_SECS: u64 = 5;
pub const DEFAULT_MAX_STALENESS_SECS: u64 = 60;
pub const DEFAULT_TTL_DAYS: u64 = 30;
pub const DEFAULT_MAX_BYTES: usize = 128 * 1024;
/// Read-side guard: a cache file larger than this is treated as corrupt
/// rather than read into memory (writes are bounded by `max_bytes`; only
/// external tampering gets here).
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

impl Default for LastPagePolicy {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_ENABLED,
            debounce: Duration::from_secs(DEFAULT_DEBOUNCE_SECS),
            max_staleness: Duration::from_secs(DEFAULT_MAX_STALENESS_SECS),
            ttl: Duration::from_secs(DEFAULT_TTL_DAYS * 24 * 3600),
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

pub fn cache_dir(omt_dir: &Path) -> PathBuf {
    omt_dir.join("session-cache")
}

pub fn page_path(omt_dir: &Path, sid: &str) -> Option<PathBuf> {
    if !valid_sid(sid) {
        return None;
    }
    Some(cache_dir(omt_dir).join(format!("{}.page", sid)))
}

/// The flush decision, PURE so the dual-threshold policy is unit-testable:
/// a session is written when its content changed (`gen != flushed_gen`)
/// AND either output has been quiet for `debounce` or the oldest unwritten
/// mutation has aged past `max_staleness`. A quiet session whose picture
/// did not change never re-writes (the long-silent case costs nothing).
pub fn should_flush(
    mutation_gen: u64,
    flushed_gen: u64,
    first_dirty_since: Option<std::time::Instant>,
    last_mutation_at: Option<std::time::Instant>,
    now: std::time::Instant,
    policy: &LastPagePolicy,
) -> bool {
    if mutation_gen == flushed_gen {
        return false;
    }
    let last = match last_mutation_at {
        Some(t) => t,
        // Dirty without a recorded mutation time (e.g. policy toggled
        // mid-flight): fall back to the staleness arm only.
        None => match first_dirty_since {
            Some(t) => t,
            None => return false,
        },
    };
    if now.duration_since(last) >= policy.debounce {
        return true;
    }
    match first_dirty_since {
        Some(first) => now.duration_since(first) >= policy.max_staleness,
        None => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReadOutcome {
    Hit(Box<LastPageRecord>),
    /// No cache file for this sid.
    Absent,
    /// File exists but `captured_at_unix` is past the TTL.
    Expired,
    /// Unreadable/unparseable/oversized — treated as missing by serving,
    /// swept by the TTL sweep.
    Corrupt(String),
}

pub fn read_page(omt_dir: &Path, sid: &str, ttl: Duration) -> ReadOutcome {
    let Some(path) = page_path(omt_dir, sid) else {
        return ReadOutcome::Corrupt("invalid sid".into());
    };
    let bytes = match read_file_no_follow(&path) {
        Ok(b) => b,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ReadOutcome::Absent,
        Err(err) => return ReadOutcome::Corrupt(err.to_string()),
    };
    let record: LastPageRecord = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(err) => return ReadOutcome::Corrupt(err.to_string()),
    };
    if record.schema != SCHEMA {
        return ReadOutcome::Corrupt(format!("schema {}", record.schema));
    }
    let now = unix_now();
    if now.saturating_sub(record.captured_at_unix) >= ttl.as_secs() {
        return ReadOutcome::Expired;
    }
    ReadOutcome::Hit(Box::new(record))
}

/// Atomic replace: unique 0600 tmp sibling + rename (same discipline as
/// `ClientConfig::save`). `sync` additionally fsyncs the file AND the
/// cache dir — reserved for the FINAL capture, where the promise is
/// "survives power loss", not merely "survives process death" (periodic
/// flushes skip it: the page cache already covers a process crash, and
/// the power-loss window is bounded by `max_staleness` by contract).
pub fn write_page(
    omt_dir: &Path,
    sid: &str,
    record: &LastPageRecord,
    sync: bool,
) -> io::Result<()> {
    let Some(path) = page_path(omt_dir, sid) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid sid"));
    };
    let dir = cache_dir(omt_dir);
    ensure_cache_dir(&dir)?;
    let body =
        serde_json::to_vec(record).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = dir.join(format!(
        ".{}.tmp.{}.{}",
        sid,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    write_tmp_exclusive(&tmp, &body)?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if sync {
        // Propagate: the FINAL capture's promise is durability, so a failed
        // fsync must be reported (the caller logs it) — not swallowed into a
        // silent "probably fine".
        sync_file_and_dir(&path, &dir)?;
    }
    Ok(())
}

pub fn delete_page(omt_dir: &Path, sid: &str) -> io::Result<()> {
    let Some(path) = page_path(omt_dir, sid) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid sid"));
    };
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Tmp leftovers younger than this are left for the next sweep (codex
/// P2-15): an in-flight write's tmp lives for milliseconds, crashed
/// leftovers are by definition older.
const SWEEP_TMP_MIN_AGE: Duration = Duration::from_secs(60);

/// Best-effort TTL sweep (holder startup + periodic): removes files that
/// are expired, corrupt, or carry a foreign schema. Returns how many.
/// A corrupt-but-fresh file is swept too — a cache entry nobody can serve
/// has no value (the live session re-writes it on its next mutation).
pub fn sweep_expired(omt_dir: &Path, ttl: Duration) -> usize {
    let dir = cache_dir(omt_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(sid) = name_str.strip_suffix(".page") else {
            // Not ours: stale tmp leftovers from crashed writes go; other
            // files are left alone (never delete names we did not create).
            // Only OLD ones — a young tmp belongs to a write in flight.
            if name_str.starts_with('.') && name_str.contains(".tmp.") {
                let fresh = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age < SWEEP_TMP_MIN_AGE);
                if !fresh {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            continue;
        };
        if !valid_sid(sid) {
            continue;
        };
        // Capture the file identity BEFORE reading: if a writer's rename
        // replaces the record between the read and the delete, the path's
        // identity changes and the NEW record must survive (codex P2-15).
        #[cfg(unix)]
        let seen_inode = entry
            .metadata()
            .ok()
            .map(|m| std::os::unix::fs::MetadataExt::ino(&m));
        let outcome = read_page(omt_dir, sid, ttl);
        let drop = match outcome {
            ReadOutcome::Hit(_) => false,
            ReadOutcome::Absent => true,
            ReadOutcome::Expired | ReadOutcome::Corrupt(_) => true,
        };
        if !drop {
            continue;
        }
        #[cfg(unix)]
        {
            let same = std::fs::metadata(entry.path())
                .ok()
                .map(|m| std::os::unix::fs::MetadataExt::ino(&m))
                .is_some_and(|ino| Some(ino) == seen_inode);
            if !same {
                continue;
            }
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Per-session dirty/generation bookkeeping, embedded in BOTH platform
/// `PtySession`s (the holder's wait thread and flush worker are shared
/// code). Mutation marks happen UNDER the session commit lock (the pty
/// append/resize paths already hold it); `write_lock` serializes the
/// file write itself between the flush worker and the wait thread's
/// final capture so an older sample can never rename over a newer one,
/// and latches `purged`/`finalized` against in-flight writers (codex
/// review P1-2/P2-7).
#[derive(Default)]
struct DirtyTimes {
    first: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
}

pub struct SessionTrack {
    mutation_gen: std::sync::atomic::AtomicU64,
    flushed_gen: std::sync::atomic::AtomicU64,
    /// One lock covering BOTH stamps so the flush confirm (generation
    /// compare + stamp reset) is atomic against mutations (codex P2-6).
    dirty_times: std::sync::Mutex<DirtyTimes>,
    purged: std::sync::atomic::AtomicBool,
    finalized: std::sync::atomic::AtomicBool,
    pub(crate) write_lock: std::sync::Mutex<()>,
}

impl Default for SessionTrack {
    fn default() -> Self {
        Self {
            mutation_gen: std::sync::atomic::AtomicU64::new(0),
            flushed_gen: std::sync::atomic::AtomicU64::new(0),
            dirty_times: std::sync::Mutex::new(DirtyTimes::default()),
            purged: std::sync::atomic::AtomicBool::new(false),
            finalized: std::sync::atomic::AtomicBool::new(false),
            write_lock: std::sync::Mutex::new(()),
        }
    }
}

impl SessionTrack {
    /// Caller holds the session commit lock (output append / applied
    /// resize). Every picture mutation converges here — on unix that is
    /// `commit_bytes_tracker_skipped` (normal output, mode escapes, the
    /// released V2 tail) plus `resize_under_commit`.
    pub fn note_mutation_under_commit(&self) {
        self.mutation_gen
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        let now = std::time::Instant::now();
        let mut times = self.dirty_times.lock().unwrap();
        if times.first.is_none() {
            times.first = Some(now);
        }
        times.last = Some(now);
    }

    pub fn generation(&self) -> u64 {
        self.mutation_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn flushed_generation(&self) -> u64 {
        self.flushed_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Confirm a write up to the GENERATION THE WRITE SAMPLED — atomic
    /// with the stamp bookkeeping (codex P2-6). Fully confirmed (no
    /// mutation landed mid-write): the session is clean. Partially
    /// confirmed: the tail's unwritten mutations started ~now, so the
    /// staleness clock restarts from this flush instead of staying pinned
    /// to the FIRST dirty mark — under sustained output that bounds the
    /// forced flush to one per `max_staleness` instead of one per tick.
    pub fn note_flushed(&self, sampled_gen: u64) {
        let now = std::time::Instant::now();
        let mut times = self.dirty_times.lock().unwrap();
        self.flushed_gen
            .store(sampled_gen, std::sync::atomic::Ordering::Release);
        if sampled_gen == self.generation() {
            times.first = None;
        } else {
            times.first = Some(now);
        }
    }

    pub fn dirty_snapshot(
        &self,
    ) -> (
        u64,
        u64,
        Option<std::time::Instant>,
        Option<std::time::Instant>,
    ) {
        let times = self.dirty_times.lock().unwrap();
        (
            self.generation(),
            self.flushed_generation(),
            times.first,
            times.last,
        )
    }

    /// Latch the purge intent. From here on the flush worker and the wait
    /// thread's final capture both refuse to write this sid instance —
    /// a delete must never be resurrected by an in-flight or final write.
    /// Callers that race a writer must set this UNDER `write_lock` and
    /// re-check it there (see `last_page_capture`/`last_page_purge`).
    /// Returns true when this call transitioned it (first setter).
    pub fn mark_purged(&self) -> bool {
        !self.purged.swap(true, std::sync::atomic::Ordering::AcqRel)
    }

    pub fn purged(&self) -> bool {
        self.purged.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Latch the FINAL capture (wait thread, exit_code present). Set and
    /// checked under `write_lock`: a later periodic flush can never
    /// replace the final record with a `sync=false`, `exit_code=None`
    /// file (codex P2-7).
    pub fn mark_finalized(&self) {
        self.finalized
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn finalized(&self) -> bool {
        self.finalized.load(std::sync::atomic::Ordering::Acquire)
    }
}

fn ensure_cache_dir(dir: &Path) -> io::Result<()> {
    match std::fs::create_dir_all(dir) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

fn write_tmp_exclusive(tmp: &Path, body: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp)?;
        f.write_all(body)?;
        f.flush()
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tmp)?;
        f.write_all(body)?;
        f.flush()
    }
}

fn read_file_no_follow(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let meta = f.metadata()?;
        if meta.len() > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cache file oversized",
            ));
        }
        let mut buf = Vec::with_capacity(meta.len() as usize);
        std::io::Read::read_to_end(&mut f, &mut buf)?;
        Ok(buf)
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "symlink refused",
            ));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cache file oversized",
            ));
        }
        std::fs::read(path)
    }
}

fn sync_file_and_dir(path: &Path, dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // Hold the File for the whole fsync: a temporary `File::open(path)?
        // .as_raw_fd()` drops the handle at the semicolon and fsyncs a
        // closed fd (EBADF) — the sync silently never happened (codex
        // code review P1-4).
        // SAFETY: fsync(2) on a regular fd owned by the binding above.
        unsafe {
            let file = std::fs::File::open(path)?;
            if libc::fsync(file.as_raw_fd()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let dir_file = std::fs::File::open(dir)?;
            if libc::fsync(dir_file.as_raw_fd()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (path, dir);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omt-lastpage-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(sid: &str, captured_at_unix: u64, data: &[u8]) -> LastPageRecord {
        use base64::Engine as _;
        LastPageRecord {
            schema: SCHEMA,
            sid: sid.into(),
            captured_at_unix,
            cols: 80,
            rows: 24,
            exit_code: Some(0),
            data_b64: base64::engine::general_purpose::STANDARD.encode(data),
        }
    }

    #[test]
    fn write_read_roundtrip() {
        let dir = tmpdir("roundtrip");
        let rec = record("abc123", unix_now(), b"\x1b[2Jhello");
        write_page(&dir, "abc123", &rec, false).unwrap();
        match read_page(&dir, "abc123", Duration::from_secs(3600)) {
            ReadOutcome::Hit(r) => assert_eq!(*r, rec),
            other => panic!("expected hit, got {:?}", other),
        }
        // File must be 0600 and the dir 0700 on unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cache_dir(&dir))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
            let fmode = std::fs::metadata(page_path(&dir, "abc123").unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(fmode & 0o777, 0o600);
        }
    }

    #[test]
    fn ttl_expiry_reads_as_expired_and_sweep_removes() {
        let dir = tmpdir("ttl");
        let old = record("old", unix_now().saturating_sub(31 * 24 * 3600), b"x");
        write_page(&dir, "old", &old, false).unwrap();
        assert_eq!(
            read_page(&dir, "old", Duration::from_secs(30 * 24 * 3600)),
            ReadOutcome::Expired
        );
        assert_eq!(sweep_expired(&dir, Duration::from_secs(30 * 24 * 3600)), 1);
        assert_eq!(
            read_page(&dir, "old", Duration::from_secs(30 * 24 * 3600)),
            ReadOutcome::Absent
        );
    }

    #[test]
    fn corrupt_file_is_reported_and_swept() {
        let dir = tmpdir("corrupt");
        let path = cache_dir(&dir).join("bad.page");
        std::fs::create_dir_all(cache_dir(&dir)).unwrap();
        std::fs::write(&path, b"not json").unwrap();
        assert!(matches!(
            read_page(&dir, "bad", Duration::from_secs(3600)),
            ReadOutcome::Corrupt(_)
        ));
        sweep_expired(&dir, Duration::from_secs(3600));
        assert!(!path.exists());
    }

    #[test]
    fn invalid_sids_never_reach_the_filesystem() {
        let dir = tmpdir("sidguard");
        assert!(!valid_sid(""));
        assert!(!valid_sid("../etc/passwd"));
        assert!(!valid_sid("a/b"));
        assert!(!valid_sid("sid\x00"));
        assert!(valid_sid("0f9b1c2d-aaaa-bbbb-cccc-ddddeeeeffff"));
        assert!(page_path(&dir, "../escape").is_none());
        assert!(matches!(
            read_page(&dir, "../escape", Duration::from_secs(60)),
            ReadOutcome::Corrupt(_)
        ));
    }

    #[test]
    fn purge_deletes_and_is_idempotent() {
        let dir = tmpdir("purge");
        let rec = record("gone", unix_now(), b"x");
        write_page(&dir, "gone", &rec, false).unwrap();
        delete_page(&dir, "gone").unwrap();
        delete_page(&dir, "gone").unwrap(); // NotFound is fine
        assert_eq!(
            read_page(&dir, "gone", Duration::from_secs(60)),
            ReadOutcome::Absent
        );
    }

    #[test]
    fn flush_policy_dual_threshold_and_quiet_skip() {
        let policy = LastPagePolicy {
            debounce: Duration::from_secs(5),
            max_staleness: Duration::from_secs(60),
            ..Default::default()
        };
        let now = std::time::Instant::now();
        // Clean session: never written.
        assert!(!should_flush(3, 3, None, None, now, &policy));
        // Freshly dirty, still chatty: wait.
        let first = now - Duration::from_secs(1);
        let last = now - Duration::from_secs(1);
        assert!(!should_flush(4, 3, Some(first), Some(last), now, &policy));
        // Output quiet for the debounce window: flush.
        let last_quiet = now - Duration::from_secs(6);
        assert!(should_flush(
            4,
            3,
            Some(first),
            Some(last_quiet),
            now,
            &policy
        ));
        // Still chatty but the oldest unwritten mutation aged past
        // max_staleness: forced flush (hard-death tail bound).
        let old_first = now - Duration::from_secs(61);
        assert!(should_flush(
            4,
            3,
            Some(old_first),
            Some(last),
            now,
            &policy
        ));
        // Quiet session whose picture did not change: no rewrite even
        // after hours (gen == flushed).
        assert!(!should_flush(
            4,
            4,
            None,
            Some(now - Duration::from_secs(3600)),
            now,
            &policy
        ));
    }

    #[test]
    fn foreign_schema_is_corrupt() {
        let dir = tmpdir("schema");
        let mut rec = record("s1", unix_now(), b"x");
        rec.schema = 99;
        write_page(&dir, "s1", &rec, false).unwrap();
        assert!(matches!(
            read_page(&dir, "s1", Duration::from_secs(60)),
            ReadOutcome::Corrupt(_)
        ));
    }

    #[test]
    fn partial_confirm_keeps_dirty_full_confirm_clears() {
        // codex P2-6: the generation compare and the stamp bookkeeping
        // share one lock. A flush that sampled generation 4 while the
        // session is already at 5 keeps the session dirty (first=Some,
        // freshly restarted — bounding sustained output to one forced
        // write per max_staleness); a full confirm clears it.
        let track = SessionTrack::default();
        for _ in 0..5 {
            track.note_mutation_under_commit();
        }
        track.note_flushed(4);
        let (mutation_gen, flushed, first, _) = track.dirty_snapshot();
        assert_eq!((mutation_gen, flushed), (5, 4));
        assert!(
            first.is_some(),
            "partial confirm must keep the session dirty"
        );
        // New mutations while dirty must not clear the stamp either.
        track.note_mutation_under_commit();
        assert!(track.dirty_snapshot().2.is_some());
        // Full confirm clears it.
        track.note_flushed(track.generation());
        assert_eq!(track.dirty_snapshot().2, None);
    }

    #[test]
    fn finalized_latch_roundtrip() {
        let track = SessionTrack::default();
        assert!(!track.finalized());
        track.mark_finalized();
        assert!(track.finalized());
    }

    #[test]
    fn synced_write_lands_durable() {
        // codex P1-4: the sync arm must actually fsync a real fd (the old
        // form closed the File before fsync → EBADF swallowed by the
        // caller). A successful sync write is the regression proof.
        let dir = tmpdir("sync");
        let rec = record("sync1", unix_now(), b"final-page");
        write_page(&dir, "sync1", &rec, true).unwrap();
        assert!(matches!(
            read_page(&dir, "sync1", Duration::from_secs(60)),
            ReadOutcome::Hit(_)
        ));
    }
}

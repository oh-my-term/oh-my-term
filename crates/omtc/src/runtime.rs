use std::path::{Path, PathBuf};

use omt_common::version::HolderVersionClass;
use omtc_lib::holder;
use omtc_lib::uds_client::HolderTrust;

use crate::cli_util::original_exe_path;
use crate::current_client_version;
use crate::detached_spawn::spawn_detached;
use crate::holder_seat::{SeatError, SeatLock};

// Process management

/// The transport's own record, in the directory its writer keeps records in
/// (`$HOME/.omt` on Unix, `%USERPROFILE%\.omt` on Windows).
const TRANSPORT_PID_FILE: &str = "terminal.pid";

/// Only the foreground transport publishes readiness after ensuring the holder. A slot
/// claim or survivor re-registration can write the pid file earlier. Verify the boot
/// id and start time from one stable record before reporting the process.
#[cfg(target_os = "linux")]
const TRANSPORT_READY_FILE: &str = "terminal.ready";
#[cfg(target_os = "linux")]
const TRANSPORT_READY_HEADER: &str = "omt-transport-ready";
#[cfg(target_os = "linux")]
const TRANSPORT_READY_VERSION: u32 = 1;
/// The readiness record is a few dozen bytes; anything larger is not one.
#[cfg(target_os = "linux")]
const TRANSPORT_READY_LIMIT: u64 = 512;

pub(crate) fn pid_file_path() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path()
        .parent()
        .unwrap_or(std::path::Path::new("/tmp"))
        .join(TRANSPORT_PID_FILE)
}

fn runtime_version_file_path() -> PathBuf {
    pid_file_path().with_file_name("terminal.version")
}

pub(crate) fn direct_listen_file_path() -> PathBuf {
    pid_file_path().with_file_name("direct.listen")
}

pub(crate) fn write_direct_listen_record(addr: std::net::SocketAddr) {
    let pid = std::process::id();
    let _ = std::fs::write(direct_listen_file_path(), format!("{pid} {addr}\n"));
}

pub(crate) fn remove_direct_listen_record() {
    let path = direct_listen_file_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    if let Some(pid_str) = text.split_whitespace().next()
        && pid_str.parse::<u32>().ok() == Some(std::process::id())
    {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn read_active_direct_listen() -> Option<std::net::SocketAddr> {
    if let Ok(text) = std::fs::read_to_string(direct_listen_file_path()) {
        let mut parts = text.split_whitespace();
        if let (Some(pid_str), Some(addr_str)) = (parts.next(), parts.next())
            && let (Ok(pid), Ok(addr)) = (pid_str.parse::<u32>(), addr_str.parse::<std::net::SocketAddr>())
            && process_liveness(pid) == ProcessLiveness::Alive
        {
            return Some(addr);
        }
    }
    // Fallback for already-running omtc daemons started before `direct.listen`
    // existed: inspect the live transport pid's `--direct` / `--listen` flags.
    let pid = read_pid_file(&pid_file_path())?;
    if process_liveness(pid) != ProcessLiveness::Alive {
        return None;
    }
    let args = running_process_args(pid)?;
    parse_direct_listen_from_args(&args)
}

fn parse_direct_listen_from_args(args: &[String]) -> Option<std::net::SocketAddr> {
    let mut direct = false;
    let mut listen: Option<std::net::SocketAddr> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--direct" => direct = true,
            "--listen" => {
                if let Some(val) = args.get(i + 1) {
                    listen = val.parse().ok();
                    i += 1;
                }
            }
            arg if arg.starts_with("--listen=") => {
                listen = arg["--listen=".len()..].parse().ok();
            }
            _ => {}
        }
        i += 1;
    }
    if direct {
        Some(listen.unwrap_or_else(|| {
            std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, omt_common::models::DEFAULT_DIRECT_PORT))
        }))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn running_process_args(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::RestartTarget;
#[cfg(target_os = "macos")]
use macos::{
    command_line_of, command_line_of as running_process_args, endpoint_is_held_by,
    holder_is_this_installations, slot_worker_role_reading,
};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn running_process_args(_pid: u32) -> Option<Vec<String>> {
    None
}

pub(crate) fn write_pid_file() {
    let pid = std::process::id();
    let _ = std::fs::write(pid_file_path(), pid.to_string());
    // Published only here: this function is called by the foreground
    // transport after its holder is ensured, never by the slot claim or
    // by `reregister_lost_pid_file` (issue #16, r23 review, finding 1).
    #[cfg(target_os = "linux")]
    let _ = write_transport_ready_record(pid);
}

#[cfg(target_os = "linux")]
fn transport_ready_file_path() -> PathBuf {
    pid_file_path().with_file_name(TRANSPORT_READY_FILE)
}

/// Publish the readiness record naming `pid` and ITS current instance.
/// The record is one file containing both the ready marker and the
/// instance, written to an exclusively created private file in the SAME
/// directory and renamed into place, so a reader sees either the whole
/// record or none and a pre-existing entry cannot be truncated, written
/// through, or waited on (issue #16, r23 review, finding 2; r24 review,
/// finding 4).
#[cfg(target_os = "linux")]
fn write_transport_ready_record(pid: u32) -> std::io::Result<()> {
    let instance = omtc_lib::uds_client::process_instance(pid).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the process instance cannot be read",
        )
    })?;
    let boot_id = current_boot_id().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the boot id cannot be read",
        )
    })?;
    let text = format!(
        "{TRANSPORT_READY_HEADER} {TRANSPORT_READY_VERSION} {pid} {instance} {boot_id}\n"
    );
    let path = transport_ready_file_path();
    let directory = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the readiness record path has no directory",
        )
    })?;
    // An EXCLUSIVELY created file in the target directory (O_EXCL through
    // `tempfile`), written and then renamed over the final name. A
    // pid-derived fixed temporary name could already exist: a plain file
    // would be truncated, a symlink written through to its target, and a
    // FIFO would wait for a reader — and a failed write skipped the
    // cleanup. The guard unlinks the temporary on every failure path
    // (issue #16, r24 review, finding 4).
    use std::io::Write;
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{TRANSPORT_READY_FILE}."))
        .suffix(".tmp")
        .tempfile_in(directory)?;
    temporary.write_all(text.as_bytes())?;
    temporary.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

/// The boot id of the running kernel, one half of the process identity a
/// readiness record carries (the start time alone repeats across boots).
#[cfg(target_os = "linux")]
fn current_boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// A parsed readiness record: the file format of [`write_transport_ready_record`].
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct TransportReadyRecord {
    pid: u32,
    instance: u64,
    boot_id: String,
}

/// Parse a readiness record. Anything that is not exactly this version's
/// five fields is not recognised — an absent, old, partial or foreign file
/// is no evidence (issue #16, r23 review, findings 1 and 2).
#[cfg(target_os = "linux")]
fn parse_transport_ready_record(text: &str) -> Option<TransportReadyRecord> {
    let mut words = text.split_whitespace();
    if words.next()? != TRANSPORT_READY_HEADER {
        return None;
    }
    if words.next()?.parse::<u32>().ok()? != TRANSPORT_READY_VERSION {
        return None;
    }
    let pid = words.next()?.parse().ok()?;
    let instance = words.next()?.parse().ok()?;
    let boot_id = words.next()?.to_string();
    if words.next().is_some() {
        return None;
    }
    Some(TransportReadyRecord {
        pid,
        instance,
        boot_id,
    })
}

pub(crate) fn write_runtime_version_file() {
    let _ = std::fs::write(runtime_version_file_path(), current_client_version());
    if let (Some(pid), Some(version)) = (is_holder_running(), recorded_holder_version())
        && omt_common::version::holder_hosts_acp(&version)
        && omt_common::version::holder_version_class(&version) == HolderVersionClass::Proves
    {
        tokio::spawn(activate_holder_when_idle(pid, version));
    }
}

async fn activate_holder_when_idle(pid: u32, version: String) {
    use omtc_lib::uds_client::{HolderEndpoint, send_messages_with_trust};
    use std::time::Duration;

    let target = omt_common::version::HOLDER;
    let cooperative = omt_common::version::can_retire_holder(&version, target);
    let socket = holder::holder_socket_path();
    let socket = socket.to_string_lossy();
    let request = holder::HolderMessage {
        msg_type: "retire_if_idle".into(),
        attempt: pid.into(),
        data: target.into(),
        ..Default::default()
    };
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if read_pid_file(&pid_file_path()) != Some(std::process::id()) {
            return;
        }
        match read_pid_file(&holder::holder_pid_path()) {
            Some(current) if current != pid => return,
            Some(_) if is_process_running(pid) => {
                // Earlier holders only release the seat after their built-in idle timeout.
                if cooperative && let Ok(endpoint) = HolderEndpoint::read(&socket) {
                    let trust = holder_trust_at(&endpoint);
                    let send = send_messages_with_trust(&socket, &endpoint, std::slice::from_ref(&request), &trust);
                    let _ = tokio::time::timeout(Duration::from_secs(3), send).await;
                }
            }
            _ => {
                let started = tokio::task::spawn_blocking(ensure_holder_running_protected).await;
                match started {
                    Ok(Ok(())) if recorded_holder_version().as_deref() == Some(target) => {
                        tracing::info!(target_version = target, "activated holder after drain");
                        return;
                    }
                    Ok(Ok(())) => return,
                    Ok(Err(err)) => tracing::warn!(%err, "waiting for holder activation"),
                    Err(err) => tracing::warn!(%err, "holder activation task failed"),
                }
            }
        }
    }
}

pub(crate) fn remove_pid_file() {
    // Only remove the PID file if it still belongs to this process.
    // During takeover, the new transport writes its PID before the old one exits,
    // so the old transport must not delete the new transport's PID file.
    //
    // The readiness record is NOT removed here (issue #16, r24 review,
    // finding 3). Removing the registration releases the start slot; a
    // successor may then publish its pid AND its readiness record before
    // this function's next step. A second unlink would delete the
    // successor's record while its pid and process stay fine, and the
    // report would answer UNKNOWN about a transport that is ready. The
    // record is the instance's mark, overwritten atomically by the next
    // publisher; a stale one is no evidence for a different process
    // because the report matches pid, instance and boot id.
    let path = pid_file_path();
    if let Some(pid) = read_pid_file(&path)
        && pid == std::process::id()
    {
        let _ = std::fs::remove_file(path);
    }
    remove_direct_listen_record();
}

/// Control commands run under a different pid, so remove the registration
/// unconditionally only after confirming its owner died. Leave readiness intact in
/// case a successor published it during cleanup.
pub(crate) fn remove_pid_file_forced() {
    let _ = std::fs::remove_file(pid_file_path());
    let _ = std::fs::remove_file(direct_listen_file_path());
}

/// O_EXCL chooses one foreground starter even when concurrent starts both see a free
/// slot. Reclaim only a dead or definitively unrelated pid.
pub(crate) fn try_claim_transport_slot() -> Result<(), u32> {
    let path = pid_file_path();
    // What the record says, with "could not be told" kept apart (issue
    // #16, codex round 10, finding 5): a live process whose role cannot be
    // read is NOT a stale record. It may be the transport, and its record
    // is what a starting transport would overwrite.
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            // A record that is there but names no process is left for the
            // create below (AlreadyExists says "someone is mid-start").
            if let Ok(pid) = text.trim().parse::<u32>() {
                let standing = transport_record_standing(
                    pid,
                    process_liveness(pid),
                    transport_role_reading(pid),
                );
                match standing {
                    TransportRecordStanding::Running => return Err(pid),
                    TransportRecordStanding::Unknown(reason) => {
                        tracing::warn!(
                            "the transport record was kept: pid {pid} may be a transport but \
                             {reason}; not starting another one"
                        );
                        return Err(pid);
                    }
                    TransportRecordStanding::Stale => {}
                }
                // Dead pid or a verifiably non-transport process squatting
                // on the file — stale.
                let _ = std::fs::remove_file(&path);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            // Whether the file is a record at all cannot be told; nothing
            // is removed.
            tracing::warn!("the transport record cannot be read ({error}); not starting");
            return Err(0);
        }
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            use std::io::Write;
            let _ = write!(file, "{}", std::process::id());
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Lost the create race — the winner is mid-start.
            Err(read_pid_file(&path).unwrap_or(0))
        }
        Err(_) => Err(0),
    }
}

/// Remove the runtime-version marker so a freshly spawned daemon re-stamps
/// it (avoids a stale version triggering an immediate takeover loop).
pub(crate) fn remove_runtime_version_file() {
    let _ = std::fs::remove_file(runtime_version_file_path());
}

// Stale slot worker (launcher worker.pid) sweep

/// The launcher refuses a live worker record. Windows lacks an orphan sweep, so this
/// record is essential. Verify the slot image, exact role, directory and registration
/// through [`slot_worker_look`]. Signal through a process pin where available. Unknown
/// evidence or a refused pin stops the restart with the record intact.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn sweep_stale_slot_worker(
    first_worker: Option<ProcessSnapshot>,
    tracked_daemon: Option<ProcessSnapshot>,
) -> Result<(), String> {
    let pid_path = omt_common::paths::worker_pid_path();
    let snapshot = match (first_worker, slot_worker_look()) {
        // The restart set out to end ONE worker: the one its first look saw.
        // A worker that appeared while the transport was being ended is
        // somebody else's (another start got there first) and is not ended
        // as a predecessor (issue #16, r15 review, finding 3).
        (None, SnapshotLook::Running(now)) => {
            return Err(format!(
                "a launcher's worker (pid {}) appeared while the restart waited; it is not \
                 the worker the restart set out to end, so its record was kept and nothing \
                 further was done",
                now.pid
            ))
        }
        (Some(first), SnapshotLook::Running(now))
            if !snapshots_are_one_process(&first, &now) =>
        {
            return Err(format!(
                "the launcher's worker changed while the restart waited (pid {} was the first \
                 look's, pid {} is there now); its record was kept and nothing further was \
                 done",
                first.pid, now.pid
            ))
        }
        (Some(_), SnapshotLook::Running(now)) => now,
        (_, SnapshotLook::Absent) => return Ok(()),
        (_, SnapshotLook::Unknown(why)) => {
            return Err(format!(
                "the previous launcher's worker (worker.pid) cannot be judged ({why}); its \
                 record was kept and nothing further was done. Run `omtc status` and decide \
                 from there"
            ))
        }
    };
    if tracked_daemon
        .is_some_and(|tracked| snapshots_are_one_process(&tracked, &snapshot))
    {
        // The tracked transport's own end has already dealt with this
        // process (the slot worker IS the transport); there is no second
        // record to clear. The comparison is by instance, not by number: a
        // worker that reused the ended transport's pid is a different
        // process and still has to be ended (issue #16, r15 review,
        // finding 3).
        return Ok(());
    }
    let target = RestartTarget::pinned(&snapshot, Role::SlotWorker).map_err(|why| {
        format!(
            "the launcher's worker (pid {}) could not be verified before it was ended \
             ({why}); its record was kept and nothing further was done",
            snapshot.pid
        )
    })?;
    match target.end("launcher's worker") {
        EndResult::StillThere => {
            return Err(format!(
                "the launcher's worker (pid {}) did not end; its record was kept and nothing \
                 further was done",
                snapshot.pid
            ))
        }
        // Ended by this restart, or already gone: both are a confirmed state
        // for the process the record named.
        EndResult::Ended | EndResult::AlreadyGone => {}
    }
    match remove_record_if_it_names(&pid_path, snapshot.pid) {
        RecordRemoval::Removed | RecordRemoval::AlreadyGone => Ok(()),
        RecordRemoval::NotNamed | RecordRemoval::ChangedHands(_) => Err(format!(
            "the launcher's worker's record changed hands while the worker (pid {}) was being \
             cleared — another start got there first; nothing further was done",
            snapshot.pid
        )),
        RecordRemoval::Unreadable(why) => Err(format!(
            "{why}; the worker's record was left where it is and nothing further was done"
        )),
        RecordRemoval::ClaimFailed(error) => Err(format!(
            "the launcher's worker's record could not be claimed for removal ({error}); it was \
             left where it is and nothing further was done"
        )),
        RecordRemoval::StillBeingWritten(why) => Err(format!(
            "{why}; the worker's record was left where it is and nothing further was done"
        )),
    }
}

/// No process evidence can be read here: the sweep cannot show
/// that a `worker.pid` entry is a worker this command may end, so it ends
/// nothing and says the record was kept — the same fail-safe the old
/// path's `process_runs_from` false gave, now visibly.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn sweep_stale_slot_worker(
    _first_worker: Option<ProcessSnapshot>,
    _tracked_daemon: Option<ProcessSnapshot>,
) -> Result<(), String> {
    Ok(())
}

/// Image path of a live process, or `None` when it cannot be queried
/// (gone, or access denied).
#[cfg(windows)]
fn process_image_path(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Threading::*;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        // PROCESS_NAME_WIN32 = 0 — the plain, non-\\?\-prefixed image path.
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..size as usize],
        )))
    }
}

/// Poll until the daemon is fully ready and stamps `expected_version`;
/// returns its PID.
pub(crate) fn wait_daemon_ready_for_version(
    timeout: std::time::Duration,
    expected_version: &str,
) -> Option<u32> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = is_daemon_running()
            && daemon_holder_runtime_ready()
            && daemon_runtime_version_matches(expected_version)
        {
            return Some(pid);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub(crate) fn read_pid_file(path: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

/// One look at a pid record, with every way of failing kept apart (issue
/// #16, codex round 12, finding 5): a read error is not "no file", and a
/// file that was read but does not parse is not "a file that cannot be
/// read". The re-registration used to fold all of them into `None` and
/// then remove an old-enough one BY PATH — deleting a record it never
/// read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PidRecordRead {
    /// No record at the path.
    Missing,
    /// A record naming a process.
    Pid(u32),
    /// Read, but not a pid (an empty or torn residue).
    Unparseable,
    /// The file is there and could not be read.
    Unreadable(String),
}

pub(crate) fn read_pid_record(path: &std::path::Path) -> PidRecordRead {
    match std::fs::read_to_string(path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(pid) => PidRecordRead::Pid(pid),
            Err(_) => PidRecordRead::Unparseable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PidRecordRead::Missing,
        Err(error) => PidRecordRead::Unreadable(format!(
            "the record {} cannot be read ({error})",
            path.display()
        )),
    }
}

mod process;
pub(crate) use process::*;
mod supervision;
pub(crate) use supervision::*;
mod sweep;
pub(crate) use sweep::*;
mod records;
pub(crate) use records::*;
mod recovery;
pub(crate) use recovery::*;

#[cfg(test)]
pub(crate) const RUNTIME_SOURCE: &str = concat!(
    include_str!("runtime.rs"),
    include_str!("runtime/process.rs"),
    include_str!("runtime/supervision.rs"),
    include_str!("runtime/sweep.rs"),
    include_str!("runtime/process/liveness.rs"),
    include_str!("runtime/process/status.rs"),
    include_str!("runtime/supervision/probe.rs"),
    include_str!("runtime/supervision/policy.rs"),
    include_str!("runtime/process/identity.rs"),
    include_str!("runtime/supervision/replacement.rs"),
    include_str!("runtime/process/roles.rs"),
    include_str!("runtime/process/observation.rs"),
    include_str!("runtime/process/target.rs"),
    include_str!("runtime/records.rs"),
    include_str!("runtime/supervision/startup.rs"),
    include_str!("runtime/sweep/holder_sweep.rs"),
    include_str!("runtime/sweep/candidates.rs"),
    include_str!("runtime/process/scope.rs"),
    include_str!("runtime/sweep/transport_sweep.rs"),
    include_str!("runtime/recovery.rs"),
    include_str!("runtime/sweep/termination.rs"),
);

#[cfg(test)]
#[path = "runtime/tests/holder_ipc_ready_tests.rs"]
mod holder_ipc_ready_tests;

#[cfg(test)]
#[path = "runtime/tests/stale_holder_tests.rs"]
pub(crate) mod stale_holder_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "runtime/tests/holder_pid_validation_tests.rs"]
mod holder_pid_validation_tests;

/// Serializes tests that mutate the process-global env with tests that READ
/// those vars. Every env-mutating test family must take this lock, not a
/// module-private one: the transport-slot claim tests and the holder-pid
/// validation test repoint HOME (`temp_env::with_var`), and detached_spawn's
/// detachment test repoints OMT_DIR (which `instance_scope_from` ranks ABOVE
/// HOME). The orphan-sweep tests derive their own instance scope from the
/// ambient env, so a transient repoint by ANY of them makes the sweep's
/// own_scope disagree with its same-scope probe (observed flake on a real
/// merge-gate run), and `instance_scope_of_self...` samples `std::env::var`
/// which races a repoint against the immutable /proc/<pid>/environ snapshot.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A test child that is reaped even when an assertion panics (issue #16,
/// r14 review, finding 7): `Child`'s own destructor does NOT kill, so a
/// failing assertion between spawn and the explicit kill left a `while :`
/// stand-in running for the rest of the test run (and, with a piped stdout,
/// a blocked writer). `Drop` closes stdin, kills and reaps; the explicit
/// kill/wait in the test is harmless afterwards.
#[cfg(all(test, target_os = "linux"))]
pub(crate) struct ChildGuard(std::process::Child);

#[cfg(all(test, target_os = "linux"))]
impl ChildGuard {
    pub(crate) fn new(child: std::process::Child) -> Self {
        Self(child)
    }
}

#[cfg(all(test, target_os = "linux"))]
impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(all(test, target_os = "linux"))]
impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(all(test, target_os = "linux"))]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Point `HOME` at `home` for `f` and take `OMT_DIR` out of the picture
/// (issue #16, codex round 5). The path helpers answer under `OMT_DIR`
/// whenever the shell passes one: a test that builds its installation under
/// `HOME` then looks for it somewhere else, or tries to write through a
/// helper to a path outside its own temp directory — which the
/// `*_shell_at` helpers refuse. Under `TEST_ENV_LOCK`, like every change
/// to these vars.
#[cfg(all(test, target_os = "linux"))]
fn with_test_home<R>(home: &str, f: impl FnOnce() -> R) -> R {
    temp_env::with_vars([("HOME", Some(home.to_string())), ("OMT_DIR", None::<String>)], f)
}

#[cfg(test)]
#[path = "runtime/tests/transport_slot_claim_tests.rs"]
mod transport_slot_claim_tests;

#[cfg(test)]
#[path = "runtime/tests/transport_heal_tests.rs"]
mod transport_heal_tests;

#[cfg(test)]
#[path = "runtime/tests/process_match_tests.rs"]
mod process_match_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "runtime/tests/orphan_sweep_home_scope_tests.rs"]
mod orphan_sweep_home_scope_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "runtime/tests/restart_target_tests.rs"]
mod restart_target_tests;

/// issue #16, codex round 12 (finding 5): the explicit restart's cleanup
/// claims and verifies what it removes. A transport or holder that
/// registered while the restart waited keeps its record.
#[cfg(all(test, unix))]
#[path = "runtime/tests/restart_record_tests.rs"]
mod restart_record_tests;

/// issue #16, codex round 8 (P1): the records of what the restart ended
/// go only while they name it.
#[cfg(test)]
#[path = "runtime/tests/record_removal_tests.rs"]
mod record_removal_tests;

/// issue #16, codex round 10 (finding 2): the holder-only rebuild after
/// `--restart-holder` asks the same "is the old holder certainly gone?"
/// questions the preserving start asks, BEFORE anything is spawned. The
/// rebuild used to go from the snapshot straight into the start, so an old
/// holder that had lost its record (or did not answer) was started over.
#[cfg(all(test, target_os = "linux"))]
#[path = "runtime/tests/holder_rebuild_tests.rs"]
mod holder_rebuild_tests;

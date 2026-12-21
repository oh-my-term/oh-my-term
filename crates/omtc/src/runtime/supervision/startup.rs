use super::*;

pub(in crate::runtime) fn holder_left_alone_message(pid: u32, probe: HolderProbe, identity: HolderIdentity) -> String {
    match (probe, identity) {
        (HolderProbe::ListenerGone, HolderIdentity::Unknown) => format!(
            "holder pid file names pid {pid}, which cannot be verified to be the pty-holder \
             and whose IPC endpoint is gone — not touching it. If no pty-holder is running, \
             remove {} and retry",
            holder::holder_pid_path().display()
        ),
        (HolderProbe::ListenerGone, HolderIdentity::Foreign) => format!(
            "holder pid file names pid {pid}, which is not this installation's pty-holder, and \
             the holder IPC endpoint is gone — the process was left alone and the record kept \
             (a pty-holder registering right now must not lose it). If no pty-holder is \
             running, remove {} and retry",
            holder::holder_pid_path().display()
        ),
        (HolderProbe::NoAnswer, HolderIdentity::Foreign) => format!(
            "holder pid file names pid {pid}, which is not an omtc binary of this installation, \
             and the holder IPC endpoint did not answer — not touching the process and keeping \
             the record (it may be a pty-holder started from another omtc copy; retry). If it \
             is not, remove {} and retry",
            holder::holder_pid_path().display()
        ),
        _ => format!(
            "holder (pid {pid}) is alive but its IPC is not answering — it may still own live \
             sessions, so it was left alone. Retry later, or run `omtc restart` to rebuild it \
             (live sessions are lost). This also happens when a pty-holder from before an \
             omtc upgrade is still running: it cannot prove its identity to this build"
        ),
    }
}

pub(crate) fn ensure_holder_running() -> Result<(), String> {
    ensure_according_to(HolderPolicy::Ensure, production_holder_hooks())
}

/// Start a holder from `exe` with `args` ([`HolderHooks::spawn`]).
pub(in crate::runtime) type SpawnHolder = Box<dyn FnOnce(&str, &[&str]) -> Result<u32, String>>;

/// End the holder pinned as having been `pid`, and say whether its
/// replacement may start: `Ok` only once it is confirmed gone
/// ([`HolderHooks::terminate`]).
#[cfg(target_os = "linux")]
pub(in crate::runtime) type EndHolder = Box<dyn FnOnce(&PinnedHolder, u32) -> Result<(), String>>;

/// The effects of [`ensure_holder_running_with`] a test has to observe or
/// stand in for; production passes [`spawn_detached`], the real orphan
/// sweep, the real termination and the real process listing.
pub(in crate::runtime) struct HolderHooks {
    /// Start a holder from `exe` with `args`.
    pub(in crate::runtime) spawn: SpawnHolder,
    /// Kill the orphan holders of this instance — the holder-shaped
    /// processes of this instance that no record names. An EFFECT of the
    /// ordinary ensure only ([`ensure_holder_running_with`]): the preserving
    /// start never reaches it.
    pub(in crate::runtime) sweep: Box<dyn FnOnce()>,
    /// The holder-shaped processes of this instance that are alive right
    /// now, recorded or not — read-only, for the preserving start to tell
    /// "the previous holder is certainly gone" from "one may still be
    /// running without its record", and from "that could not be looked"
    /// ([`UnrecordedHolders`]).
    pub(in crate::runtime) candidates: Box<dyn FnOnce() -> UnrecordedHolders>,
    /// End the pinned holder that lost its listener, and say whether the
    /// replacement may start: `Ok` only once it is confirmed gone.
    #[cfg(target_os = "linux")]
    pub(in crate::runtime) terminate: EndHolder,
}

/// [`ensure_holder_running`] with its effects supplied by the caller: a test
/// counts the calls and starts nothing.
pub(in crate::runtime) fn ensure_holder_running_with(hooks: HolderHooks) -> Result<(), String> {
    // Every effect is `FnOnce`: taken out here, each used at most once
    // (the termination exists on Linux only).
    #[cfg(target_os = "linux")]
    let HolderHooks { spawn, sweep, candidates: _, terminate } = hooks;
    #[cfg(not(target_os = "linux"))]
    let HolderHooks { spawn, sweep, candidates: _ } = hooks;
    // Kill any orphan holder processes that aren't tracked by the PID file.
    // This can happen when a previous transport died without cleaning up its holder.
    sweep();

    // What sends the record's pid into the
    // judgement below is whether the process it names is ALIVE — whether it
    // passes for a holder is what that judgement finds out. The entry used
    // to ask `is_holder_running`, which folds in the role check: a record
    // naming an unrelated live process got "no holder" for an answer, fell
    // straight through to the spawn further down, and the new holder
    // overwrote the record. "Certainly gone" (or no record at all) is the
    // only state that starts a holder; a process whose state cannot be read
    // is judged like a live one.
    let judged = read_pid_file(&holder::holder_pid_path())
        .filter(|pid| record_needs_judgement(process_liveness(*pid)));
    if let Some(pid) = judged {
        // Verify the holder is actually usable, and only ever recycle it on
        // evidence that it is gone (see `decide_stale_holder`).
        let sock_path = holder::holder_socket_path();
        let starting = holder_record_is_starting(record_age(&holder::holder_pid_path()));
        // The process INSTANCE behind the pid, taken together with the
        // identity right below — both BEFORE the probe, which can take
        // retries and the whole startup grace. Nothing decided on that
        // snapshot may act on the bare number later (see the arms below).
        #[cfg(target_os = "linux")]
        let instance = process_start_ticks(pid);
        let mut identity = holder_pid_identity(pid);
        let mut probe = probe_holder_with_retry(&sock_path);
        if decide_stale_holder(identity, probe, starting) == HolderAction::WaitForStartup {
            // A record younger than the grace with no endpoint yet: the
            // holder is still binding. Wait it out, then judge the process
            // as it is AFTER the wait, never on the pre-wait snapshot.
            tracing::info!(
                "holder (pid {pid}) published its pid less than {:?} ago and its IPC \
                 endpoint is not up yet — waiting for it to finish starting",
                HOLDER_START_GRACE
            );
            probe = wait_out_startup_grace(&sock_path);
            identity = holder_pid_identity(pid);
        }
        match decide_stale_holder(identity, probe, false) {
            HolderAction::Keep => return Ok(()),
            // `WaitForStartup` needs a record inside the grace; the grace
            // was just waited out, so this arm is the plain refusal.
            HolderAction::Refuse | HolderAction::WaitForStartup => {
                tracing::warn!(
                    "holder (pid {pid}) left alone: probe={probe:?} identity={identity:?}"
                );
                return Err(holder_left_alone_message(pid, probe, identity));
            }
            HolderAction::KillAndRespawn => {
                // The identity and the process instance were established
                // BEFORE the probe, which takes retries and may take the
                // whole startup grace. So nothing acts on the bare number:
                // the holder is pinned again (a pidfd names the process
                // itself) and everything the decision needs is re-checked
                // on the pinned process. Anything short of that is a
                // refusal — a retry then sees the current state.
                #[cfg(target_os = "linux")]
                {
                    let Some(pinned) = PinnedHolder::pin(pid, instance) else {
                        tracing::warn!(
                            "holder pid {pid} is no longer the pty-holder of this instance that \
                             was verified — not killing it"
                        );
                        return Err(format!(
                            "holder pid {pid} changed while it was being checked, or cannot be \
                             pinned to the verified pty-holder (no pidfd, or the holder \
                             record directory is not an absolute path) — not touching it; \
                             retry"
                        ));
                    };
                    tracing::warn!(
                        "holder (pid {pid}) is alive but its IPC endpoint is gone, restarting holder"
                    );
                    // Only a holder that is CONFIRMED gone is replaced
                    //: one that could not be
                    // signalled, or whose exit is not certain, keeps its
                    // record and nothing is started next to it.
                    terminate(&pinned, pid)?;
                }
                #[cfg(not(target_os = "linux"))]
                {
                    // Not reachable on Windows (`holder_identity_from_image`
                    // never answers `Ours`), and on other Unix the argv
                    // cannot be queried so the identity is never `Ours`
                    // either. Kept as a refusal on purpose: a termination
                    // would need a handle on the verified process itself
                    // (like `PinnedHolder` on Linux) — never the number.
                    return Err(holder_left_alone_message(pid, probe, identity));
                }
            }
        }
    }

    let exe = original_exe_path()?;
    start_holder_with(&exe, spawn, HOLDER_START_TIMEOUT).map(|_| ())
}

/// How long a started holder gets to open its IPC endpoint.
pub(in crate::runtime) const HOLDER_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// An upgrader may already be running from an unlinked image, so launch from the
/// installed binary. Recheck the endpoint, registration and candidate list before
/// claiming the seat, even after stopping the original holder. Return the pid that
/// registers and answers IPC.
pub(crate) fn start_holder_from(exec_path: &std::path::Path) -> Result<HolderStart, String> {
    let HolderHooks { spawn, candidates, .. } = production_holder_hooks();
    start_holder_from_with(exec_path, spawn, candidates)
}

/// [`start_holder_from`] with the start and the process listing supplied by
/// the caller (tests observe that NO start is made next to a holder that
/// may still be there).
pub(in crate::runtime) fn start_holder_from_with(
    exec_path: &std::path::Path,
    spawn: SpawnHolder,
    candidates: Box<dyn FnOnce() -> UnrecordedHolders>,
) -> Result<HolderStart, String> {
    start_holder_with_checked(exec_path, spawn, HOLDER_START_TIMEOUT, Some(candidates))
}

/// Who a holder start started and who answered when the endpoint came up:
/// the restart verifies its replacement against this (issue #16, codex
/// rounds 7, 8 and 9). `answering` is what the endpoint and the record said
/// TOGETHER — a record that names no pid is said so ([`EndpointHolder`]),
/// never replaced by the pid this call started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderStart {
    /// This call started `pid`; `answering` is who was behind the endpoint
    /// when it came up — not necessarily `pid` (another got there first).
    Started {
        pid: u32,
        answering: EndpointHolder,
    },
    /// This call started nothing: a holder was serving the endpoint when
    /// the seat was asked for ([`take_the_seat`]). What the endpoint and
    /// the record said of it is passed on as it is.
    Answering(EndpointHolder),
}

/// Who holds the holder's endpoint, as the endpoint and its record say
/// together ([`endpoint_holder`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndpointHolder {
    /// The endpoint answered, the record named `pid`, and the endpoint
    /// answered again: the record was read while that holder was there.
    Named(u32),
    /// The endpoint answered, but the record names no pid — it is missing,
    /// or not a number.
    Unrecorded,
    /// The endpoint does not answer.
    Silent,
}

/// The holder behind the endpoint, by its endpoint and record together.
/// The two are read in the only order that says something: the endpoint
/// answers, THEN the record is read, THEN the endpoint answers again. A
/// record read after one answer alone may already be the next holder's
/// (issue #16, codex round 8, P2: the holder writes its records without
/// checking for errors, and the probe and the read used to be two looks).
pub(crate) fn endpoint_holder() -> EndpointHolder {
    let sock_path = holder::holder_socket_path();
    if !holder_ipc_ready(&sock_path) {
        return EndpointHolder::Silent;
    }
    match read_pid_file(&holder::holder_pid_path()) {
        Some(pid) if holder_ipc_ready(&sock_path) => EndpointHolder::Named(pid),
        // Gone again before the second look: not there to stay.
        Some(_) => EndpointHolder::Silent,
        None => EndpointHolder::Unrecorded,
    }
}

/// Verify the registration before and after checking liveness, role, installation
/// image and endpoint. Linux verifies socket ownership via the kernel table. Windows
/// can only probe the recorded port. Unreadable evidence fails verification.
pub(crate) fn endpoint_holder_is(pid: u32) -> Result<(), String> {
    if holder_record_pid() != Some(pid) {
        return Err(format!(
            "the holder record does not name pid {pid} (it names {:?})",
            holder_record_pid()
        ));
    }
    if !holder_role_holds(pid) {
        return Err(format!(
            "pid {pid}, which the holder record names, is not a live pty-holder"
        ));
    }
    if !holder_is_this_installations(pid) {
        return Err(format!(
            "pid {pid} cannot be verified to be a pty-holder of this installation"
        ));
    }
    if let Err(why) = endpoint_is_held_by(pid) {
        return Err(format!("the holder's endpoint is not verifiably held by pid {pid}: {why}"));
    }
    match endpoint_holder() {
        EndpointHolder::Named(now) if now == pid => Ok(()),
        EndpointHolder::Named(now) => Err(format!(
            "the record changed hands while it was being verified (it names pid {now} now)"
        )),
        EndpointHolder::Unrecorded => {
            Err("the record names no pid any more while it was being verified".to_string())
        }
        EndpointHolder::Silent => {
            Err("the endpoint stopped answering while it was being verified".to_string())
        }
    }
}

/// Whether `pid` passes the identity checks that decide a TERMINATION —
/// the same evidence, required here before a process is reported as this
/// installation's holder.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_is_this_installations(pid: u32) -> bool {
    holder_pid_identity(pid) == HolderIdentity::Ours
}

#[cfg(windows)]
pub(in crate::runtime) fn holder_is_this_installations(pid: u32) -> bool {
    recorded_process_is_our_holder(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(in crate::runtime) fn holder_is_this_installations(_pid: u32) -> bool {
    false
}

/// What two process-instance readings say about each other (issue #16,
/// codex round 10, finding 9). Only two KNOWN and equal values are proof:
/// `None` on either side is no identity, never a match.
#[cfg(any(target_os = "linux", windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum InstanceComparison {
    Same,
    Different,
    Unknown,
}

#[cfg(any(target_os = "linux", windows))]
pub(in crate::runtime) fn compare_instances(one: Option<u64>, other: Option<u64>) -> InstanceComparison {
    match (one, other) {
        (Some(one), Some(other)) if one == other => InstanceComparison::Same,
        (Some(_), Some(_)) => InstanceComparison::Different,
        _ => InstanceComparison::Unknown,
    }
}

/// Who answers the holder's endpoint and what it answered, read off the
/// ANSWERING CONNECTION itself. The kernel's record of that connection's peer (`SO_PEERCRED`: the
/// pid), the peer's start time, and the protocol's answer over the SAME
/// connection: identity and answer are one connection's facts — a later
/// connection used to be asked for the identity while the answer came
/// from an earlier one. `Ok(None)`: nothing answers (the ordinary case of
/// a fresh installation and of a holder that just stopped). A peer whose
/// start time cannot be read is an `Err`: an unknown instance is no
/// identity.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn answerer_of(
    sock_path: &std::path::Path,
) -> Result<Option<(u32, u64, HolderProbe)>, String> {
    use std::os::unix::net::UnixStream;
    let stream = match UnixStream::connect(sock_path) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::WouldBlock
            ) =>
        {
            return Ok(None)
        }
        Err(error) => {
            return Err(format!(
                "the endpoint could not be connected to: {error}"
            ))
        }
    };
    let pid = peer_pid_of(&stream)?;
    let instance = process_start_ticks(pid).ok_or_else(|| {
        format!("the start time of pid {pid}, which answers the endpoint, cannot be read")
    })?;
    let probe = probe_unix_stream(stream);
    Ok(Some((pid, instance, probe)))
}

/// The pid at the other end of `stream`, from the kernel (`SO_PEERCRED`) —
/// the identity of the process the connection really reaches, not of one a
/// table names.
#[cfg(target_os = "linux")]
fn peer_pid_of(stream: &std::os::unix::net::UnixStream) -> Result<u32, String> {
    use std::os::unix::io::AsRawFd;
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is the stream's own; the out-buffer is a
    // `ucred` and `length` says as much.
    let asked = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut credentials as *mut libc::ucred as *mut libc::c_void,
            &mut length,
        )
    };
    if asked != 0 {
        return Err(format!(
            "the answering connection's peer cannot be read ({})",
            std::io::Error::last_os_error()
        ));
    }
    u32::try_from(credentials.pid)
        .ok()
        .filter(|pid| *pid != 0)
        .ok_or_else(|| {
            "the kernel reports no pid for the answering connection's peer".to_string()
        })
}

/// Whether `pid` holds the holder's endpoint ([`endpoint_holder_is`]) —
/// the answerer of the very connection, the kernel's listening-state
/// table, and `pid`'s own sockets, all read for THIS check.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn endpoint_is_held_by(pid: u32) -> Result<(), String> {
    let Some((answerer, instance, probe)) = answerer_of(&holder::holder_socket_path())? else {
        return Err("the endpoint does not answer".to_string());
    };
    // The identity below is the answering connection's peer — and the
    // protocol must have been answered on that very connection (issue #16,
    // codex round 10, finding 9): "something answered another connection
    // that led here" is not an answer.
    if probe != HolderProbe::Ready {
        return Err(
            "the endpoint was connected to, but the answering connection did not answer the \
             holder's protocol"
                .to_string(),
        );
    }
    if answerer != pid {
        return Err(format!(
            "another process (pid {answerer}) answers the endpoint, not pid {pid}"
        ));
    }
    match compare_instances(process_start_ticks(pid), Some(instance)) {
        InstanceComparison::Same => {}
        InstanceComparison::Different => {
            return Err(format!(
                "pid {pid} changed instances while it was being verified"
            ))
        }
        InstanceComparison::Unknown => {
            return Err(format!(
                "the start time of pid {pid} cannot be read, so its instance is unknown"
            ))
        }
    }
    let inodes = listening_socket_inodes(&holder::holder_socket_path())
        .ok_or_else(|| "the kernel's socket table could not be read".to_string())?;
    if inodes.is_empty() {
        return Err("no socket is LISTENING at the endpoint path".to_string());
    }
    match process_holds_a_socket(pid, &inodes) {
        Some(true) => Ok(()),
        Some(false) => Err("another process holds the listening socket".to_string()),
        None => Err(format!("the open sockets of pid {pid} could not be read")),
    }
}

/// Windows: who answers the endpoint is read the same way the transport
/// reads its peer: connect to the
/// port the port file records, and take from the system's table the owner
/// of the ESTABLISHED connection between the two ends (and the owner's
/// creation time). The parameter used to be ignored — whether the port
/// answered was all this said.
#[cfg(windows)]
pub(in crate::runtime) fn endpoint_is_held_by(pid: u32) -> Result<(), String> {
    use omtc_lib::uds_client::{peer_facts_of_blocking, ConnectionOwner};
    let port_path = holder::holder_socket_path().with_extension("port");
    let content = std::fs::read_to_string(&port_path)
        .map_err(|error| format!("the port file cannot be read ({error})"))?;
    let record = omtc_lib::uds_client::parse_holder_port_record(&content)
        .map_err(|error| format!("the port file cannot be read ({error})"))?;
    let stream = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], record.port)),
        std::time::Duration::from_secs(2),
    )
    .map_err(|error| format!("the port file's port does not answer ({error})"))?;
    let facts = peer_facts_of_blocking(&stream).ok_or_else(|| {
        "the answering connection's owner cannot be read from the system's table".to_string()
    })?;
    // The protocol runs on the SAME connection whose owner the table just
    // named: an answer over some
    // other connection says nothing about who owns this one.
    if probe_port_stream_with(stream, &record, |_| Some(facts)) != HolderProbe::Ready {
        return Err(
            "the endpoint was connected to, but the answering connection did not answer the \
             holder's protocol"
                .to_string(),
        );
    }
    match facts.owner {
        ConnectionOwner::One(owner) if owner == pid => {}
        ConnectionOwner::One(owner) => {
            return Err(format!(
                "another process (pid {owner}) answers the endpoint, not pid {pid}"
            ))
        }
        ConnectionOwner::Missing => {
            return Err(
                "the answering connection is not in the system's table".to_string()
            )
        }
        ConnectionOwner::Ambiguous => {
            return Err("more than one connection matches the answering one".to_string())
        }
    }
    // Both sides must be KNOWN and equal: `None == None` used to pass as "the same instance".
    match compare_instances(
        facts.instance_now,
        omtc_lib::uds_client::process_instance(pid),
    ) {
        InstanceComparison::Same => Ok(()),
        InstanceComparison::Different => Err(format!(
            "pid {pid} changed instances while it was being verified"
        )),
        InstanceComparison::Unknown => Err(format!(
            "the creation time of pid {pid} or of the process that answered the endpoint \
             cannot be read, so the two cannot be shown to be the same process"
        )),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(in crate::runtime) fn endpoint_is_held_by(_pid: u32) -> Result<(), String> {
    Err("this platform cannot tell which process holds the endpoint".to_string())
}

/// The inodes of the stream sockets LISTENING at `path`, from the kernel's
/// own table (`/proc/net/unix`) — `None` when the table cannot be read.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn listening_socket_inodes(path: &Path) -> Option<Vec<u64>> {
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    Some(socket_inodes_from_table(
        &table,
        &path.to_string_lossy(),
    ))
}

/// [`listening_socket_inodes`] on a table as it is written. A socket that
/// is bound at the path but no longer LISTENING — the stale file an old
/// holder leaves behind — used to count too: the flag in `Flags` (0x10000) is what tells the two apart.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn socket_inodes_from_table(table: &str, path: &str) -> Vec<u64> {
    const LISTENING: u32 = 0x0001_0000;
    let mut inodes = Vec::new();
    // Num RefCount Protocol Flags Type St Inode Path — the path is the rest
    // of the line (it may contain spaces).
    for line in table.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 || fields[4] != "0001" || fields[7..].join(" ") != path {
            continue;
        }
        let listening = u32::from_str_radix(fields[3], 16).is_ok_and(|flags| flags & LISTENING != 0);
        if !listening {
            continue;
        }
        if let Ok(inode) = fields[6].parse::<u64>()
            && inode != 0
        {
            inodes.push(inode);
        }
    }
    inodes
}

/// Whether one of `pid`'s open sockets is one of `inodes` — `None` when its
/// sockets cannot be read.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn process_holds_a_socket(pid: u32, inodes: &[u64]) -> Option<bool> {
    let held = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    for entry in held.flatten() {
        let Ok(link) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let text = link.to_string_lossy();
        let Some(number) = text.strip_prefix("socket:[") else {
            continue;
        };
        if number
            .strip_suffix(']')
            .and_then(|number| number.parse::<u64>().ok())
            .is_some_and(|inode| inodes.contains(&inode))
        {
            return Some(true);
        }
    }
    Some(false)
}

/// The start-and-wait tail of [`ensure_holder_running_with`] on its own —
/// and the ONE place a holder is started from (issue #16, codex round 9,
/// P1): the ordinary ensure, the preserving start and the upgrade's restart
/// all come through here. The seat is asked for first ([`take_the_seat`]): a
/// holder that is serving already is used and nothing is started next to
/// it, and a holder of this build that holds the seat without answering
/// blocks the start. The holder writes its pid and version records BEFORE
/// it binds, so once the endpoint answers the records are the new holder's.
pub(in crate::runtime) fn start_holder_with(
    exec_path: &std::path::Path,
    spawn: SpawnHolder,
    timeout: std::time::Duration,
) -> Result<HolderStart, String> {
    start_holder_with_checked(exec_path, spawn, timeout, None)
}

/// [`start_holder_with`] with the old-holder check of a preserving start
///: when the seat is FREE — no
/// holder of this build runs or is starting — the record and the process
/// listing decide whether a holder of a previous build may still own
/// sessions ([`preserved_replacement_allowed`]), asked while the lease is
/// held so no holder of this build can slip in between. A seat that is
/// HELD is waited for instead: a holder of this build that is starting has
/// written its record before it binds, and its endpoint coming up is the
/// answer — that is not "an old holder that lost its listener".
pub(in crate::runtime) fn start_holder_with_checked(
    exec_path: &std::path::Path,
    spawn: SpawnHolder,
    timeout: std::time::Duration,
    candidates: Option<Box<dyn FnOnce() -> UnrecordedHolders>>,
) -> Result<HolderStart, String> {
    // Explicit start paths create the seat directory on first use.
    // Read-only probes keep treating a missing directory as missing.
    SeatLock::prepare()?;
    let lease = match take_the_seat(timeout)? {
        Seat::Answering(answering) => return Ok(HolderStart::Answering(answering)),
        Seat::Free(lease) => lease,
    };
    if let Some(candidates) = candidates {
        // The lease is still held: nothing of this build can be between its
        // record and this check.
        match preserved_replacement_allowed(candidates) {
            Ok(()) => {}
            Err(ReplacementRefusal::Certain(why)) => return Err(why),
            Err(ReplacementRefusal::MaybeStarting(why)) => {
                // A holder of THIS build may have just exec'd and not reached
                // the seat yet: give it the seat and let its endpoint answer.
                // An OLD holder never takes it, and after the grace the
                // answer is the same as before.
                drop(lease);
                std::thread::sleep(CANDIDATE_SEAT_GRACE);
                return match take_the_seat(timeout)? {
                    Seat::Answering(answering) => Ok(HolderStart::Answering(answering)),
                    Seat::Free(lease) => {
                        drop(lease);
                        Err(why)
                    }
                };
            }
        }
    }
    let child_pid = spawn(&exec_path.to_string_lossy(), &["omtc-holder"])
        .map_err(|e| format!("cannot start pty-holder: {}", e))?;
    // The hand-over: the lease is given up the moment the child exists, and
    // the child takes the seat itself before it publishes anything. (A
    // spawn that failed took the lease down with it.)
    drop(lease);
    tracing::info!("Started pty-holder (pid {})", child_pid);

    // Wait for the endpoint to answer TO STAY: who is behind it is read
    // by `endpoint_holder`, and verified by the caller.
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match endpoint_holder() {
            EndpointHolder::Silent => {}
            answering => {
                if answering != EndpointHolder::Named(child_pid) {
                    // Not (or not only) the one started here: said, and the
                    // caller decides what that is worth.
                    tracing::info!(
                        "pty-holder endpoint answers with {answering:?}, started {child_pid}"
                    );
                }
                return Ok(HolderStart::Started {
                    pid: child_pid,
                    answering,
                });
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "pty-holder socket did not appear within {}s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// What asking for the holder's seat said (issue #16, codex round 9; see
/// `holder_seat`).
enum Seat {
    /// Nothing is listening and nobody holds the seat: a holder may be
    /// started. This process holds the lease, and while it does no holder
    /// of this build can take the seat.
    Free(SeatLock),
    /// A holder is serving the endpoint: it is used, nothing is started.
    /// What the endpoint and its record said of it, together.
    Answering(EndpointHolder),
}

/// Recheck the endpoint under the seat lease. Older holders may still answer without
/// owning the seat, so the caller also checks records and candidates. Reuse Ready,
/// refuse NoAnswer and proceed only on ListenerGone. If another start holds the seat,
/// wait for readiness. An unreadable seat or timeout blocks a second start.
fn take_the_seat(wait: std::time::Duration) -> Result<Seat, String> {
    let sock_path = holder::holder_socket_path();
    let deadline = std::time::Instant::now() + wait;
    loop {
        match SeatLock::try_take() {
            Ok(lease) => {
                // Under the lease no holder of this build is between the seat
                // and its endpoint. What the endpoint says is kept apart: a
                // holder of a previous build that ANSWERS is used, one that
                // does not answer refuses the start, and only "nothing
                // listens" goes on to the record and candidate checks.
                return match probe_holder_with_retry(&sock_path) {
                    HolderProbe::Ready => match endpoint_holder() {
                        EndpointHolder::Silent => Err(SEAT_ANSWERED_THEN_SILENT.to_string()),
                        answering => Ok(Seat::Answering(answering)),
                    },
                    HolderProbe::NoAnswer => Err(SEAT_NO_ANSWER.to_string()),
                    HolderProbe::ListenerGone => Ok(Seat::Free(lease)),
                };
            }
            Err(SeatError::Unavailable(why)) => {
                return Err(format!(
                    "the pty-holder's seat cannot be asked about ({why}), so whether a holder \
                     of this installation is running cannot be told — nothing was started, \
                     and nothing published a record or an endpoint. A filesystem without \
                     working locks cannot keep two holders apart"
                ));
            }
            Err(SeatError::Held) => {}
        }
        // Somebody holds the seat: a holder of this build that is starting,
        // one that runs and does not answer, or another start about to
        // spawn one. Its endpoint gets the wait.
        match probe_holder_with_retry(&sock_path) {
            HolderProbe::Ready => match endpoint_holder() {
                EndpointHolder::Silent => {}
                answering => return Ok(Seat::Answering(answering)),
            },
            HolderProbe::NoAnswer | HolderProbe::ListenerGone => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err(seat_held_message(wait));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// How long a holder that has just `exec`ed gets to take the seat before a
/// start treats a holder-shaped process with no record as one of a previous
/// build ([`ReplacementRefusal::MaybeStarting`]).
const CANDIDATE_SEAT_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// What a start says when the seat stays held and the endpoint never
/// answers ([`take_the_seat`]) — with what the record says about the
/// holder behind it, so the user is told which process was left alone.
fn seat_held_message(wait: std::time::Duration) -> String {
    let record = match preserved_holder_record_state() {
        PreservedHolderRecord::Names(pid, reason) => {
            format!(" The holder record names pid {pid}, which {reason}.")
        }
        PreservedHolderRecord::Unreadable(reason) => {
            format!(" The holder record {reason}.")
        }
        PreservedHolderRecord::CertainlyGone => {
            " No record names a live process.".to_string()
        }
    };
    format!(
        "the pty-holder's seat is held — a pty-holder of this installation is running or \
         starting — and its IPC endpoint does not answer (waited {}s).{record} It was left \
         running, with its sessions and its record, and nothing was started next to it. Run \
         `omtc status`; retry later, or run `omtc restart` to rebuild the holder (live \
         sessions are lost)",
        wait.as_secs()
    )
}

/// What a start says when something accepted the connection under the seat
/// but gave no valid holder reply ([`take_the_seat`]).
const SEAT_NO_ANSWER: &str = "the pty-holder's endpoint accepted a connection but did not \
                              answer as a pty-holder, and the seat could not be taken. A \
                              holder may still own live sessions behind it; nothing was \
                              started. Retry later, or run `omtc restart` to rebuild it \
                              (live sessions are lost)";

/// What a start says when the endpoint answered before the seat was taken
/// and stopped answering right after ([`take_the_seat`]).
const SEAT_ANSWERED_THEN_SILENT: &str = "the pty-holder's endpoint answered and then went \
                                         silent while the seat was being taken; nothing was \
                                         started. Retry later, or run `omtc restart` to rebuild \
                                         it (live sessions are lost)";

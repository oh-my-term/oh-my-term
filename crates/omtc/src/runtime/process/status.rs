use super::*;

pub(crate) fn is_daemon_running() -> Option<u32> {
    let pid = read_pid_file(&pid_file_path())?;
    transport_role_holds(pid).then_some(pid)
}

/// Whether `pid` is a live transport — the role test of
/// [`is_daemon_running`], on its own so that a snapshot can make it
/// BETWEEN two reads of the instance ([`daemon_snapshot`]).
pub(crate) fn transport_role_holds(pid: u32) -> bool {
    is_process_running(pid) && transport_role_reading(pid) == RoleReading::IsRole
}

/// Whether `pid` is a live pty-holder — the role test of
/// [`is_holder_running`] ([`holder_snapshot`]). A command line that cannot
/// be read is NOT a holder here (the bool cannot say "unknown"); callers
/// that must not read it as absence use [`snapshot_look`] instead.
pub(crate) fn holder_role_holds(pid: u32) -> bool {
    is_process_running(pid) && holder_role_reading(pid) == RoleReading::IsRole
}

pub(crate) fn daemon_runtime_version_matches(expected: &str) -> bool {
    std::fs::read_to_string(runtime_version_file_path())
        .map(|version| version.trim() == expected)
        .unwrap_or(false)
}

pub(crate) fn daemon_runtime_version_matches_current() -> bool {
    daemon_runtime_version_matches(&current_client_version())
}

/// Whether a runtime-version stamp exists at all (used by `omtc status` to
/// distinguish "stale" from "never stamped").
pub(crate) fn runtime_version_file_exists() -> bool {
    runtime_version_file_path().exists()
}

pub(crate) fn is_holder_running() -> Option<u32> {
    let pid = read_pid_file(&holder::holder_pid_path())?;
    holder_role_holds(pid).then_some(pid)
}

// ---------------------------------------------------------------------------
// Old-holder compatibility (issue #16, owner's decision): a pty-holder that
// predates the token-proof round keeps running across an upgrade (its
// sessions are the user's), and the clients of THIS build keep working with
// it. What they may assume about it is decided HERE, from the installation's
// records plus the identity of the process they name — never by the client,
// and never by anything the PEER says.
// ---------------------------------------------------------------------------

/// What the installation's records say about the holder in use.
pub(in crate::runtime) struct HolderRecords {
    /// `pty-holder.pid`: the process that is the holder.
    pub(in crate::runtime) pid: Option<u32>,
    /// `pty-holder.version`: the HOLDER it recorded at startup. `None` when
    /// there is no readable record — which vouches for nothing.
    pub(in crate::runtime) version: Option<String>,
}

pub(in crate::runtime) fn holder_records() -> HolderRecords {
    HolderRecords {
        pid: read_pid_file(&holder::holder_pid_path()),
        version: recorded_holder_version(),
    }
}

/// The HOLDER the running holder wrote when it started
/// ([`holder::holder_version_path`]), trimmed; `None` when it cannot be
/// read or says nothing.
pub(crate) fn recorded_holder_version() -> Option<String> {
    let version = std::fs::read_to_string(holder::holder_version_path())
        .ok()?
        .trim()
        .to_string();
    (!version.is_empty()).then_some(version)
}

/// Where the pty-holder that is RUNNING right now stands relative to THIS
/// binary — what the autostart recovery (`omtc start`, every minute) owes
/// it. An upgrade keeps an older holder and its
/// sessions and only says so; that decision used to live in the upgrade
/// process alone, and the next `omtc start` took the transport over with the
/// ORDINARY takeover, whose ensure recycles a holder that lost its listener.
/// The decision is re-derived here from the records, every time, so that it
/// does not depend on anything the upgrade left behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderStanding {
    /// No holder is running: there is no record, or the process it names
    /// is certainly gone ([`HolderPresence::None`]).
    Absent,
    /// Running, and its record says it is this build's HOLDER or newer
    /// (`HolderVersionClass::Current`; the upgrade's plan for it is
    /// `Nothing` — it promises nothing). The recovery keeps it all the
    /// same: "current" is no licence to end it.
    Current,
    /// Running, older, and usable by this build's clients
    /// (`omt_common::version::HolderVersionClass::Legacy`/`Proves`): kept
    /// with its sessions; a transport may move over, and must keep it.
    Kept,
    /// Running and not known to be usable (`TooOld`, or a version this
    /// build cannot read): kept together with its transport — nothing
    /// changes until the user restarts.
    LeftAlone,
    /// There may be a holder, and the records cannot tell (issue #16,
    /// codex round 8, P1): the pid record cannot be read as a pid, or
    /// names a live process that is not verifiably the holder, or one
    /// whose state cannot be read. The upgrade that kept a holder
    /// promised ITS sessions would stay; a record that went unreadable
    /// afterwards is no evidence that they ended — so this is treated
    /// like [`HolderStanding::LeftAlone`] (a transport is not taken over
    /// for it) rather than like [`HolderStanding::Absent`], which it used
    /// to collapse into.
    Unverified,
}

/// Whether a pty-holder is running, as far as the installation's records
/// and the process they name can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderPresence {
    /// No holder: no record, or one whose process is certainly gone.
    None,
    /// The record names a live process that is verifiably this
    /// installation's holder.
    Running(u32),
    /// There may be one and the evidence is missing — see
    /// [`HolderStanding::Unverified`].
    Unverifiable,
}

/// [`HolderStanding`] of the holder in use, from the records (see there).
pub(crate) fn running_holder_standing() -> HolderStanding {
    running_holder_standing_from(holder_presence(), recorded_holder_version().as_deref())
}

/// Whether a holder is running, from the pid record and the process it
/// names — the honest form of `is_holder_running()`, which answers the same
/// "no holder" for "certainly none" and for "could not tell". A running
/// holder is what `is_holder_running` accepts as one, on the platform's own
/// terms (its command line where that can be read): the image checks that
/// decide a TERMINATION ([`holder_pid_identity`]) have no business here —
/// on Windows and macOS nothing ever passes them, and judged by them every
/// live holder would read as "cannot tell", and the recovery would never
/// take a transport over again.
pub(crate) fn holder_presence() -> HolderPresence {
    let path = holder::holder_pid_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return HolderPresence::None;
        }
        // A record that IS there and cannot be read says nothing.
        Err(_) => return HolderPresence::Unverifiable,
    };
    let Some(pid) = text.trim().parse::<u32>().ok() else {
        return HolderPresence::Unverifiable;
    };
    match process_liveness(pid) {
        ProcessLiveness::Dead => HolderPresence::None,
        ProcessLiveness::Unknown => HolderPresence::Unverifiable,
        ProcessLiveness::Alive => match holder_role_of(pid) {
            RoleVerdict::Holder => HolderPresence::Running(pid),
            // Verifiably another program: a stale record's recycled
            // number. No holder behind it.
            RoleVerdict::OtherProgram => HolderPresence::None,
            // Alive, and its command line cannot be read: not ruled out.
            RoleVerdict::Unreadable => HolderPresence::Unverifiable,
        },
    }
}

/// What the command line of a live process says about the holder ROLE —
/// the same test `is_holder_running` makes, with "could not read" kept
/// apart from "is not".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Off Linux the role is taken on trust (`holder_role_of`): only `Holder`
// is ever made there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(in crate::runtime) enum RoleVerdict {
    Holder,
    OtherProgram,
    Unreadable,
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_role_of(pid: u32) -> RoleVerdict {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return RoleVerdict::Unreadable;
    };
    let mut args = cmdline.split(|byte| *byte == 0);
    let (Some(program), Some(role)) = (args.next(), args.next()) else {
        // A process that already exited leaves an empty command line
        // behind: nothing to judge.
        return RoleVerdict::Unreadable;
    };
    if !program.is_empty() && matches!(role, b"omtc-holder" | b"pty-holder") {
        RoleVerdict::Holder
    } else {
        RoleVerdict::OtherProgram
    }
}

/// 参数无法读取时保留记录，避免把暂时读不到的进程当作已退出。
#[cfg(any(windows, target_os = "macos"))]
pub(in crate::runtime) fn holder_role_of(pid: u32) -> RoleVerdict {
    match command_line_of(pid) {
        Some(args) if role_args_match(&args, Role::Holder, true) => RoleVerdict::Holder,
        Some(_) => RoleVerdict::OtherProgram,
        None => RoleVerdict::Unreadable,
    }
}

/// No command line can be read of another process here (the same reason
/// `is_holder_running` takes the role on trust): a live process the record
/// names is taken for the holder, as it always was.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(in crate::runtime) fn holder_role_of(_pid: u32) -> RoleVerdict {
    RoleVerdict::Holder
}

/// Pure half of [`running_holder_standing`]: what the records say.
pub(crate) fn running_holder_standing_from(
    presence: HolderPresence,
    recorded: Option<&str>,
) -> HolderStanding {
    match presence {
        HolderPresence::None => return HolderStanding::Absent,
        HolderPresence::Unverifiable => return HolderStanding::Unverified,
        HolderPresence::Running(_) => {}
    }
    match recorded.map_or(
        omt_common::version::HolderVersionClass::Unknown,
        omt_common::version::holder_version_class,
    ) {
        omt_common::version::HolderVersionClass::Current => HolderStanding::Current,
        omt_common::version::HolderVersionClass::Legacy
        | omt_common::version::HolderVersionClass::Proves => HolderStanding::Kept,
        omt_common::version::HolderVersionClass::TooOld
        | omt_common::version::HolderVersionClass::Unknown => HolderStanding::LeftAlone,
    }
}

/// What a client of this build may assume about the holder whose endpoint
/// `endpoint` is (see `omtc_lib::uds_client::HolderTrust`) — the endpoint
/// as the caller read it ONCE, so that the trust and the connection that
/// carries the token are about the same record.
/// Decided afresh for every connection: the holder may have been replaced
/// since the last. The trust names the endpoint and the process instance;
/// whether the connection a client is about to write on really leads there
/// is the client's to check (`uds_client::legacy_greeting_allowed`).
pub(crate) fn holder_trust_at(endpoint: &omtc_lib::uds_client::HolderEndpoint) -> HolderTrust {
    let records = holder_records();
    holder_trust_for(records.pid, records.version, endpoint.loopback_endpoint())
}

/// [`holder_trust_at`] on records already read; `endpoint` is the loopback
/// address a client would connect to, where there is one (the Windows port
/// record). No endpoint, nothing to bind the greeting to: prove first.
pub(in crate::runtime) fn holder_trust_for(
    pid: Option<u32>,
    version: Option<String>,
    endpoint: Option<std::net::SocketAddr>,
) -> HolderTrust {
    let (Some(pid), Some(version), Some(endpoint)) = (pid, version, endpoint) else {
        // No holder named, one that recorded no version, or no endpoint
        // (Unix: the socket itself is the boundary): nothing to go by.
        return HolderTrust::ProveFirst;
    };
    // The process instance behind the pid — a pid alone is recycled.
    let Some(instance) = omtc_lib::uds_client::process_instance(pid) else {
        return HolderTrust::ProveFirst;
    };
    let class = omt_common::version::holder_version_class(&version);
    let verified = recorded_process_is_our_holder(pid);
    holder_trust_from(class, verified, pid, &version, endpoint, instance)
}

/// Pure half of [`holder_trust_for`]. The old, token-first greeting needs
/// BOTH: the record says the holder predates the proof round, AND the
/// process the record names is verifiably this installation's holder —
/// captured here as a process INSTANCE on an endpoint, which the client
/// then matches against the process at the other end of its connection. A
/// record that says old without the process is a claim anybody could write;
/// a verified holder whose record says current must prove like any other.
pub(in crate::runtime) fn holder_trust_from(
    class: HolderVersionClass,
    verified: bool,
    pid: u32,
    version: &str,
    endpoint: std::net::SocketAddr,
    instance: u64,
) -> HolderTrust {
    match (class, verified) {
        (HolderVersionClass::Legacy, true) => HolderTrust::VerifiedLegacyHolder {
            pid,
            version: version.trim().to_string(),
            endpoint,
            instance,
        },
        _ => HolderTrust::ProveFirst,
    }
}

/// Whether the process the pid record names is verifiably THIS
/// installation's holder — alive, and everything the platform can read of
/// its identity (see `holder_pid_identity`).
/// Linux: the role AND the image, both from `/proc` — the same `Ours` a
/// termination needs. (Token mode — the only thing the old greeting gives
/// up — exists on Windows; this is what guards it should it ever exist
/// here.)
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn recorded_process_is_our_holder(pid: u32) -> bool {
    process_liveness(pid) == ProcessLiveness::Alive && holder_pid_identity(pid) == HolderIdentity::Ours
}

/// Windows, where the greeting matters: no argv can be read, so the image
/// alone is not the role (`holder_identity_from_image`). Alive and running
/// this installation's `omtc.exe` is what can be had BEFORE a connection;
/// that this process is the one at the other end of the connection the
/// token is about to go out on is what the client checks on that
/// connection (`omtc_lib::uds_client::legacy_greeting_allowed`: the
/// ESTABLISHED row between the two ends is owned by this pid, same process
/// instance). The LISTEN table used to be asked here instead — rows that
/// only say who has a socket on the port, not whose connection this is
///.
#[cfg(windows)]
pub(in crate::runtime) fn recorded_process_is_our_holder(pid: u32) -> bool {
    process_liveness(pid) == ProcessLiveness::Alive
        && image_is_this_installations(pid) == Some(true)
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(in crate::runtime) fn recorded_process_is_our_holder(_pid: u32) -> bool {
    // Nothing can be read of another process here: never verified.
    false
}

/// `list_sessions` as `omtc` issues it: with what the installation's
/// records establish about the holder ([`holder_trust`]) — an old holder
/// that was verified is greeted the old way, anything else proves first.
pub(crate) async fn list_holder_sessions(
    sock: &str,
    detail: bool,
) -> Result<
    (
        Vec<omtc_lib::holder::SessionInfo>,
        Vec<omt_common::reconcile::ExitRecord>,
    ),
    String,
> {
    // The endpoint is read once: the trust is decided on that same read.
    let endpoint = omtc_lib::uds_client::HolderEndpoint::read(sock)?;
    let trust = holder_trust_at(&endpoint);
    omtc_lib::uds_client::list_sessions_with_trust(sock, &endpoint, detail, &trust).await
}

#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn transport_process_args_match(args: &[String]) -> bool {
    // New top-level spellings (`omtc start`, `omtc takeover`) plus the
    // legacy `terminal daemon|takeover` shapes. The legacy shapes matter for
    // exactly one window: right after a binary upgrade, the still-running
    // transport is the OLD build with the OLD argv — stop/takeover/status
    // from the new binary must still see it to replace it.
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    transport_may_be_running_args(&args)
}

/// Linux: [`is_transport_candidate`] on the kernel's record of a command
/// line.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn is_transport_candidate(pid: u32) -> bool {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) => transport_command_line_may_be_running(&cmdline),
        Err(_) => false,
    }
}

#[cfg(windows)]
pub(in crate::runtime) fn is_transport_candidate(pid: u32) -> bool {
    command_line_of(pid).is_some_and(|args| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        transport_may_be_running_args(&args)
    })
}

/// No command line can be read of another process here (the role is taken
/// on trust, as `holder_role_of` says).
#[cfg(all(unix, not(target_os = "linux")))]
pub(in crate::runtime) fn is_transport_candidate(_pid: u32) -> bool {
    true
}

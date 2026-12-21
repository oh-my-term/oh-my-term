use super::*;

/// 角色检查前后必须读到同一个进程实例。进程号可能被复用，单靠它不能授权停止。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcessSnapshot {
    pub(crate) pid: u32,
    pub(crate) instance: Option<u64>,
}

impl ProcessSnapshot {
    /// `pid` and its instance right now, whatever process it is — for
    /// tests that judge the process themselves (a stand-in they
    /// spawned). The production snapshots come from
    /// [`daemon_snapshot`] / [`holder_snapshot`], where the instance
    /// is tied to the role test. (Only the Linux tests stand processes
    /// up as restart targets.)
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn of(pid: u32) -> Self {
        Self {
            pid,
            instance: omtc_lib::uds_client::process_instance(pid),
        }
    }
}

/// What a record naming `pid` says about the transport: a live transport (keep the record), a stale one
/// (reclaim), or UNKNOWN — the process is alive (or its state cannot be
/// read) and the role cannot be verified. The last one is never "stale":
/// the record is kept and the caller stops its side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TransportRecordStanding {
    Running,
    Stale,
    Unknown(String),
}

pub(in crate::runtime) fn transport_record_standing(
    pid: u32,
    liveness: ProcessLiveness,
    reading: RoleReading,
) -> TransportRecordStanding {
    match liveness {
        ProcessLiveness::Dead => TransportRecordStanding::Stale,
        ProcessLiveness::Unknown => TransportRecordStanding::Unknown(format!(
            "the record names pid {pid}, and whether it is alive could not be told"
        )),
        ProcessLiveness::Alive => match reading {
            RoleReading::IsRole => TransportRecordStanding::Running,
            RoleReading::NotRole => TransportRecordStanding::Stale,
            RoleReading::Unknown(reason) => TransportRecordStanding::Unknown(reason),
        },
    }
}

/// Linux: what `/proc/<pid>/cmdline` says about the transport role — the
/// LIBERAL spelling: this answer
/// only decides whether a live process's record may be reclaimed or
/// swept, never whether a signal may be sent. `start --resumed --resumed`
/// really runs a transport, so its record is not stale.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_role_reading(pid: u32) -> RoleReading {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) if transport_command_line_may_be_running(&cmdline) => RoleReading::IsRole,
        Ok(_) => RoleReading::NotRole,
        Err(error) => RoleReading::Unknown(format!(
            "the command line of pid {pid} cannot be read ({error})"
        )),
    }
}

/// Mirror main's dispatch even for empty argv[0]. Legacy terminal daemon with
/// arguments dispatches to management or usage, while takeover and start ignore extra
/// arguments. A matching entry may still exit or supervise a child. Reporting a
/// running transport also requires a pinned image and its own readiness record.
#[cfg(target_os = "linux")]
fn transport_report_args(args: &[&str]) -> bool {
    matches!(
        args,
        [_, "start", ..]
            | [_, "takeover", ..]
            | [_, "terminal", "daemon"]
            | [_, "terminal", "takeover", ..]
    )
}

/// Inspect with O_PATH and no final symlink before reading. A FIFO can block on open
/// and devices can have side effects. Reopen only a bounded regular file via
/// /proc/self/fd, then require a complete read and unchanged metadata on that same
/// inode.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn read_regular_file_in_root_handle(
    root: &std::fs::File,
    path: &Path,
    limit: u64,
) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let pinned = open_path_in_root_handle(root, path)
        .map_err(|error| format!("{} cannot be opened ({error})", path.display()))?;
    let before = pinned
        .metadata()
        .map_err(|error| format!("{} cannot be inspected ({error})", path.display()))?;
    if !before.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if before.len() > limit {
        return Err(format!(
            "{} is larger than a record can be ({} bytes)",
            path.display(),
            before.len()
        ));
    }
    let file = reopen_pinned_file(&pinned).map_err(|error| {
        format!(
            "{} cannot be opened for reading ({error})",
            path.display()
        )
    })?;
    let reopened = file
        .metadata()
        .map_err(|error| format!("{} cannot be inspected ({error})", path.display()))?;
    if reopened.dev() != before.dev() || reopened.ino() != before.ino() {
        return Err(format!(
            "{} could not be re-opened as the inspected file, so the record is not one object",
            path.display()
        ));
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{} cannot be read ({error})", path.display()))?;
    let after = file
        .metadata()
        .map_err(|error| format!("{} cannot be inspected ({error})", path.display()))?;
    let unchanged = before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec();
    if !unchanged || bytes.len() as u64 != before.len() {
        return Err(format!(
            "{} changed while it was being read, so the record is not one observation",
            path.display()
        ));
    }
    Ok(bytes)
}

/// TEST ONLY: pids whose record directory this report has opened (or
/// tried to). Used by [`worker_recorded_transport`]'s regression test to
/// show that a candidate excluded by scope or record directory is skipped
/// BEFORE any record is touched.
#[cfg(all(test, target_os = "linux"))]
pub(crate) static RECORD_READ_PIDS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// [`read_regular_file_in_root_handle`] through the file system view of
/// `pid` (`/proc/<pid>/root`), which follows its mount namespace and any
/// chroot. The record directory was named by the candidate's environment;
/// only the candidate's own view can say what the absolute path points at.
#[cfg(target_os = "linux")]
fn read_record_as_seen_by(pid: u32, path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    // TEST ONLY: which candidates' records this report actually tried to
    // read. A candidate excluded by ownership must not appear here; the
    // list (not a count) keeps concurrent tests on their own pids apart.
    #[cfg(test)]
    RECORD_READ_PIDS.lock().unwrap().push(pid);
    let root_path = PathBuf::from(format!("/proc/{pid}/root"));
    let Some(root) = open_directory_handle(&root_path) else {
        return Err(format!(
            "the file system view of pid {pid} cannot be opened, so {} cannot be read",
            path.display()
        ));
    };
    read_regular_file_in_root_handle(&root, path, limit)
}

/// Only the foreground transport writes readiness after ensuring the holder. Read one
/// stable regular file through the candidate's root and record directory, after
/// checking ownership. Match boot id and all three start times (entry snapshot,
/// readiness record and post-read process) to reject pid reuse. Arguments, pid
/// registration and file timestamps alone cannot prove readiness. Missing or ambiguous
/// evidence leaves stop unfinished.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_record_names_this_process(
    pid: u32,
    entry_instance: Option<u64>,
    instance_of: &impl Fn(u32) -> Option<u64>,
) -> Result<u64, String> {
    let Some(entry_instance) = entry_instance else {
        return Err(format!(
            "the transport entry of pid {pid} could not be tied to one process instance, so \
             whether a readiness record belongs to it cannot be told"
        ));
    };
    let Some(directory) = role_record_directory_of(pid, Role::Transport) else {
        return Err(format!(
            "the transport record directory of pid {pid} cannot be read, so whether that \
             process has taken the transport role cannot be told"
        ));
    };
    // OWNERSHIP FIRST: a candidate that
    // keeps its records in another installation's directory is not judged
    // from a file this process happens to find at the same name. The
    // caller's ownership step still answers `NotOurs` for that case.
    match record_directory_verdict(pid, Role::Transport, Some(directory.clone())) {
        Ok(()) => {}
        Err(EvidenceError::NotThisRole(why)) => {
            return Err(format!(
                "pid {pid} keeps its transport records in another installation's directory \
                 ({why}), so whether it is this installation's transport cannot be told"
            ))
        }
        Err(EvidenceError::Unknown(why)) => return Err(why),
    }

    let slot = directory.join(TRANSPORT_PID_FILE);
    let slot_text = read_record_as_seen_by(pid, &slot, TRANSPORT_READY_LIMIT)?;
    let slot_text = String::from_utf8(slot_text).map_err(|_| {
        format!(
            "the transport record {} is not UTF-8 text, so whether it names pid {pid} cannot \
             be told",
            slot.display()
        )
    })?;
    match slot_text.trim().parse::<u32>() {
        Ok(recorded) if recorded == pid => {}
        Ok(recorded) => {
            return Err(format!(
                "the transport record names pid {recorded}, not pid {pid}: an invocation that \
                 has not taken the slot (or a registration another start wrote for a survivor) \
                 is not a running transport"
            ))
        }
        Err(_) => {
            return Err(format!(
                "the transport record names no process, so whether pid {pid} has taken the \
                 transport role cannot be told"
            ))
        }
    }

    let ready = directory.join(TRANSPORT_READY_FILE);
    let ready_text = read_record_as_seen_by(pid, &ready, TRANSPORT_READY_LIMIT).map_err(|why| {
        format!(
            "the transport readiness record of pid {pid} cannot be read as one stable regular \
             file ({why}), so whether it has reached the foreground transport cannot be told"
        )
    })?;
    let ready_text = String::from_utf8(ready_text).map_err(|_| {
        format!(
            "the transport readiness record {} is not UTF-8 text, so whether pid {pid} has \
             taken the transport role cannot be told",
            ready.display()
        )
    })?;
    let Some(record) = parse_transport_ready_record(&ready_text) else {
        return Err(format!(
            "the transport readiness record {} is missing or in a form this omtc does not \
             recognise, so whether pid {pid} has reached the foreground transport cannot be \
             told: the slot claim and a registration another start wrote leave only \
             `terminal.pid`",
            ready.display()
        ));
    };
    if record.pid != pid {
        return Err(format!(
            "the transport readiness record names pid {}, not pid {pid}, so whether this \
             process has taken the transport role cannot be told",
            record.pid
        ));
    }
    if record.instance != entry_instance {
        return Err(format!(
            "the transport readiness record of pid {pid} names a different process instance \
             (a reused number) than the transport entry did, so whether this process has taken \
             the transport role cannot be told"
        ));
    }
    // Read AFTER both records: the pid must still name the instance the
    // entry snapshot pinned, or the record just read may belong to a
    // process that took the number in between.
    let Some(after) = instance_of(pid) else {
        return Err(format!(
            "the process instance of pid {pid} cannot be read after its transport records were \
             read, so whether the readiness record belongs to the transport entry cannot be told"
        ));
    };
    if after != entry_instance {
        return Err(format!(
            "the process instance of pid {pid} changed while its transport records were read, \
             so the readiness record and the transport entry cannot be tied to one process"
        ));
    }
    let Some(boot_id) = current_boot_id() else {
        return Err(
            "the boot id cannot be read, so whether the readiness record belongs to this \
             boot cannot be told"
                .to_string(),
        );
    };
    if record.boot_id != boot_id {
        return Err(format!(
            "the transport readiness record of pid {pid} was written in another boot, so it \
             cannot vouch for this process"
        ));
    }
    Ok(entry_instance)
}

/// Bracket the complete NUL-terminated UTF-8 argv with pinned executable reads to
/// detect exec. Only a stable image permits a negative dispatch verdict. A positive
/// report also requires the installation's image and this instance's readiness record.
/// Missing, changed or incomplete evidence stays Unknown, so stop cannot silently
/// report success.
#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn transport_report_reading(pid: u32) -> RoleReading {
    match transport_report_entry_reading(pid) {
        RoleReading::IsRole => {
            let entry_instance = omtc_lib::uds_client::process_instance(pid);
            match transport_record_names_this_process(
                pid,
                entry_instance,
                &omtc_lib::uds_client::process_instance,
            ) {
                Ok(_) => RoleReading::IsRole,
                Err(why) => RoleReading::Unknown(why),
            }
        }
        other => other,
    }
}

/// The ENTRY half of [`worker_recorded_transport`]: dispatch and program
/// identity, WITHOUT opening either record file. The `stop` report asks
/// this first so that a candidate already excluded by scope or record
/// directory is skipped before an external record can be opened at all
///. Nothing here can block on a record
/// file: the reads are `/proc/<pid>/cmdline` and the pinned image.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_report_entry_reading(pid: u32) -> RoleReading {
    // The image is pinned on BOTH sides of the argument read (issue #16,
    // r22 review, finding 2): an `exec` in place keeps the pid and the
    // process instance (the start time), so argv from one program could
    // otherwise be paired with the image of another. Both observations
    // must name the same file.
    let before = PinnedImage::of_process(Some(pid)).and_then(|image| image.evidence());
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"));
    let after = PinnedImage::of_process(Some(pid)).and_then(|image| image.evidence());
    transport_entry_reading_observed(
        pid,
        before,
        cmdline,
        after,
        &installation_binaries(),
    )
}

/// [`transport_report_reading`] with its reads supplied, so the
/// change-mid-observation cases are testable without racing a real
/// process. Only the DISPATCH half is read from `cmdline`; the image is
/// `before` and `after` that read, and the installation is what
/// [`exe_identity_from_evidence`] compares against. A different image on
/// the two sides is `Unknown` before the dispatch is consulted, so a
/// management command observed across an image change is not "positively
/// not a transport". The record
/// evidence is then read through [`transport_record_names_this_process`].
#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn transport_report_reading_observed(
    pid: u32,
    before: Option<ExeEvidence>,
    cmdline: std::io::Result<Vec<u8>>,
    after: Option<ExeEvidence>,
    installation: &[InstallationBinary],
) -> RoleReading {
    match transport_entry_reading_observed(pid, before, cmdline, after, installation) {
        RoleReading::IsRole => {
            let entry_instance = omtc_lib::uds_client::process_instance(pid);
            match transport_record_names_this_process(
                pid,
                entry_instance,
                &omtc_lib::uds_client::process_instance,
            ) {
                Ok(_) => RoleReading::IsRole,
                Err(why) => RoleReading::Unknown(why),
            }
        }
        other => other,
    }
}

/// The pure ENTRY reading used by [`transport_report_entry_reading`]:
/// everything up to (and including) the program identity, no record file.
#[cfg(target_os = "linux")]
fn transport_entry_reading_observed(
    pid: u32,
    before: Option<ExeEvidence>,
    cmdline: std::io::Result<Vec<u8>>,
    after: Option<ExeEvidence>,
    installation: &[InstallationBinary],
) -> RoleReading {
    let cmdline = match cmdline {
        Ok(cmdline) => cmdline,
        Err(error) => {
            return RoleReading::Unknown(format!(
                "the command line of pid {pid} cannot be read ({error})"
            ))
        }
    };
    // The image is compared BEFORE the dispatch answer is trusted (issue
    // #16, r23 review, finding 4). The dispatcher's reading is an answer
    // about the program whose arguments were read; if the image changed
    // between the two pinned reads, neither "it is a transport" nor "it is
    // a management command" belongs to one process. This used to check the
    // image only for `IsRole`, so an argv read after the program had been
    // replaced by (or from) another image still returned `NotRole` — and
    // `stop` treats that as "nothing left running".
    let same_image = match (&before, &after) {
        (Some(before), Some(after)) => before.file == after.file,
        _ => false,
    };
    if !same_image {
        return RoleReading::Unknown(format!(
            "the executable of pid {pid} was replaced (or could not be read on both sides) \
             while its arguments were read, so the arguments and the program cannot be tied \
             to one process; whether it is a running transport cannot be told"
        ));
    }
    let dispatch = transport_report_reading_of(pid, &cmdline);
    if dispatch != RoleReading::IsRole {
        return dispatch;
    }
    let Some(after) = after else {
        // `same_image` is false when either side is missing; kept explicit
        // so a later change to that comparison cannot panic here.
        return RoleReading::Unknown(format!(
            "the executable of pid {pid} cannot be read on both sides of its arguments, so \
             whether it is a running transport cannot be told"
        ));
    };
    match exe_identity_from_evidence(Some(after), installation) {
        ExeIdentity::Installation => RoleReading::IsRole,
        ExeIdentity::Other => RoleReading::Unknown(format!(
            "the command line of pid {pid} runs a transport, but its executable is not one \
             of this installation's binaries, so whether it is this installation's \
             transport or another omtc copy's cannot be told"
        )),
        ExeIdentity::Unreadable => RoleReading::Unknown(format!(
            "the command line of pid {pid} runs a transport, but its executable cannot be \
             read, so whether it is this installation's cannot be told"
        )),
    }
}

/// The dispatch half of [`transport_report_entry_reading`] on the bytes of a command line, so the
/// byte-level cases (a missing final NUL, an empty record, non-UTF-8
/// arguments) are testable. Only the DISPATCH half: the executable is
/// read by the caller.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_report_reading_of(pid: u32, cmdline: &[u8]) -> RoleReading {
    let Some(words) = command_line_words_utf8(cmdline) else {
        return RoleReading::Unknown(format!(
            "the command line of pid {pid} is not a complete NUL-terminated record of UTF-8 \
             arguments, so whether it runs a transport cannot be told"
        ));
    };
    let args: Vec<&str> = words.iter().map(String::as_str).collect();
    if transport_report_args(&args) {
        RoleReading::IsRole
    } else {
        RoleReading::NotRole
    }
}

/// Linux: the TERMINATION reading of the transport role — the whole line
/// must be a spelling this build really runs AND may end
/// ([`transport_command_line_is_exact`]). The liberal reading above keeps a
/// record; it never authorizes a signal.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_role_reading_exact(pid: u32) -> RoleReading {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) if transport_command_line_is_exact(&cmdline) => RoleReading::IsRole,
        Ok(_) => RoleReading::NotRole,
        Err(error) => RoleReading::Unknown(format!(
            "the command line of pid {pid} cannot be read ({error})"
        )),
    }
}

/// Linux: what `/proc/<pid>/cmdline` says about the holder role.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_role_reading(pid: u32) -> RoleReading {
    match argv_verdict_of(pid) {
        ArgvVerdict::HolderRole => RoleReading::IsRole,
        ArgvVerdict::OtherCommand => RoleReading::NotRole,
        // An empty command line (the process is going) or an unreadable
        // one: nothing to judge.
        ArgvVerdict::Unreadable => RoleReading::Unknown(format!(
            "the command line of pid {pid} cannot be read, so whether it is a pty-holder is \
             not known"
        )),
    }
}

/// 读取命令行失败时不推断进程角色。
#[cfg(any(windows, target_os = "macos"))]
fn role_reading(pid: u32, role: Role) -> RoleReading {
    role_reading_judged(pid, role, false)
}

/// [`role_reading`] with the TERMINATION spelling: a transport is only one
/// when its whole line is a shape the dispatcher really runs AND this
/// build may end (`transport_args_are_exact`). The liberal reading keeps a
/// record; it never authorizes a signal.
#[cfg(any(windows, target_os = "macos"))]
fn role_reading_exact(pid: u32, role: Role) -> RoleReading {
    role_reading_judged(pid, role, true)
}

#[cfg(any(windows, target_os = "macos"))]
fn role_reading_judged(pid: u32, role: Role, exact: bool) -> RoleReading {
    let Some(args) = command_line_of(pid) else {
        return RoleReading::Unknown(format!(
            "the command line of pid {pid} cannot be read, so whether it is a {} is not known",
            role.name()
        ));
    };
    if role_args_match(&args, role, exact) {
        RoleReading::IsRole
    } else {
        RoleReading::NotRole
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(in crate::runtime) fn role_args_match(args: &[String], role: Role, exact: bool) -> bool {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match role {
        Role::Holder => matches!(&args[..], [program, "omtc-holder" | "pty-holder"] if !program.is_empty()),
        Role::Transport if !exact => transport_may_be_running_args(&args),
        Role::Transport | Role::SlotWorker => transport_args_are_exact(&args),
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(in crate::runtime) fn transport_role_reading(pid: u32) -> RoleReading {
    role_reading(pid, Role::Transport)
}

#[cfg(any(windows, target_os = "macos"))]
pub(in crate::runtime) fn transport_role_reading_exact(pid: u32) -> RoleReading {
    role_reading_exact(pid, Role::Transport)
}

#[cfg(any(windows, target_os = "macos"))]
pub(in crate::runtime) fn holder_role_reading(pid: u32) -> RoleReading {
    role_reading(pid, Role::Holder)
}

/// Other Unix: no command line can be read of another process, and the
/// role is taken on trust.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(in crate::runtime) fn transport_role_reading(_pid: u32) -> RoleReading {
    RoleReading::IsRole
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(in crate::runtime) fn holder_role_reading(_pid: u32) -> RoleReading {
    RoleReading::IsRole
}

#[cfg(not(any(unix, windows)))]
pub(in crate::runtime) fn transport_role_reading(_pid: u32) -> RoleReading {
    RoleReading::Unknown("this platform cannot read another process's command line".to_string())
}

#[cfg(not(any(unix, windows)))]
pub(in crate::runtime) fn holder_role_reading(_pid: u32) -> RoleReading {
    RoleReading::Unknown("this platform cannot read another process's command line".to_string())
}

/// [`command_line_words`] for the stop REPORT: every argument must be
/// valid UTF-8. `main` collects `std::env::args()`, which panics on an
/// argument that is not Unicode, so a process whose recorded line has such
/// bytes never reached dispatch and cannot be shown to be a transport.
/// The lossy decoder would replace those bytes and then judge the
/// replacement — turning an uninterpretable record into a verdict,
/// possibly `IsRole`.
#[cfg(target_os = "linux")]
fn command_line_words_utf8(cmdline: &[u8]) -> Option<Vec<String>> {
    let args = cmdline.strip_suffix(b"\0")?;
    args.split(|byte| *byte == 0)
        .map(|part| std::str::from_utf8(part).ok().map(str::to_owned))
        .collect()
}

#[cfg(any(target_os = "linux", windows))]
use super::*;

// Each platform can establish only a subset of these verdicts.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum HolderIdentity {
    /// Both installation image and exact role match. Still pin before terminating.
    Ours,
    /// The PID has been reused by an unrelated program.
    Foreign,
    /// An image match alone cannot distinguish subcommands of the same executable.
    Unknown,
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_pid_identity(pid: u32) -> HolderIdentity {
    holder_identity_from_evidence(argv_verdict_of(pid), exe_identity_of(pid))
}

/// Linux requires an installation image (including a verified replaced binary), the
/// complete role-specific command line and the writer's record directory by identity.
/// A launcher worker also needs the slot file itself. Missing evidence is Unknown and
/// cannot establish NotThisRole.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn evidence_against(pid: u32, role: Role) -> Result<(), EvidenceError> {
    match exe_identity_of(pid) {
        ExeIdentity::Installation => {}
        ExeIdentity::Unreadable => {
            return Err(EvidenceError::Unknown(format!(
                "the image of pid {pid} cannot be read, so it is not known whether it runs one \
                 of this installation's binaries"
            )))
        }
        ExeIdentity::Other => {
            return Err(EvidenceError::NotThisRole(format!(
                "pid {pid} runs another program's binary, not one of this installation's"
            )))
        }
    }
    if role == Role::SlotWorker {
        slot_file_verdict(pid)?;
    }
    let command_line = std::fs::read(format!("/proc/{pid}/cmdline")).map_err(|error| {
        EvidenceError::Unknown(format!(
            "the command line of pid {pid} cannot be read ({error})"
        ))
    })?;
    let is_the_role = match role {
        Role::Holder => argv_verdict_from(&command_line) == ArgvVerdict::HolderRole,
        Role::Transport | Role::SlotWorker => transport_command_line_is_exact(&command_line),
    };
    if !is_the_role {
        return Err(EvidenceError::NotThisRole(format!(
            "the command line of pid {pid} is not exactly a {}'s",
            role.name()
        )));
    }
    record_directory_verdict(pid, role, role_record_directory_of(pid, role))
}

/// Is a launcher publishing a worker into this instance's `worker.pid`
/// right now? The launcher lock is the fact: every writer of `worker.pid` other than the slot worker
/// itself writes it INSIDE the sequence that holds this lock — the
/// pre-write with its own pid and the rewrite with the child's. On Unix the
/// slot worker inherits the lock across `exec`, so "held" also covers a
/// live worker; that is still "a launcher may be mid-handoff" for the
/// purpose of NOT ending anything on a guess.
#[cfg(any(target_os = "linux", windows))]
fn launcher_is_publishing() -> Result<bool, String> {
    omtc_launcher::lock::lock_is_held(&omt_common::paths::launcher_lock_path())
}

/// Another copy of omtc may launch a worker into the same OMT_DIR. While the launcher
/// lock is held, worker.pid may name that launcher, so an unexpected executable is
/// inconclusive. With the lock free the mismatch rules out this role.
#[cfg(any(target_os = "linux", windows))]
pub(in crate::runtime) fn foreign_image_handoff_verdict(
    image_is_ours: Option<bool>,
    exact_line: bool,
    publishing: impl FnOnce() -> Result<bool, String>,
) -> Result<(), EvidenceError> {
    match image_is_ours {
        // One of this installation's binaries: the launcher the record can
        // name. Only an exact line is the role itself; a liberal one may be
        // the publisher.
        Some(true) if exact_line => Ok(()),
        Some(true) => Err(EvidenceError::Unknown(
            "the process runs a start this dispatcher really does, but not one a transport may \
             be ended by — it may be the launcher publishing the worker; a handoff that cannot \
             be excluded is not \"absent\""
                .to_string(),
        )),
        None => Err(EvidenceError::Unknown(
            "the image of the process cannot be read, so whether it is a launcher cannot be told"
                .to_string(),
        )),
        // Not one of our installation paths. It can still be ANOTHER COPY of
        // omtc running the sequence: bind the judgment to whether a launcher
        // is publishing right now.
        Some(false) => match publishing() {
            Ok(true) => Err(EvidenceError::Unknown(
                "the process does not run one of this installation's binaries, but a launcher \
                 holds the launcher lock: it may be another copy of omtc publishing this \
                 worker, and a handoff that cannot be excluded is not \"absent\""
                    .to_string(),
            )),
            Ok(false) => Err(EvidenceError::NotThisRole(
                "the process runs another program's binary (not a launcher of this \
                 installation), and no launcher is publishing a worker now"
                    .to_string(),
            )),
            Err(why) => Err(EvidenceError::Unknown(format!(
                "the process does not run one of this installation's binaries, and whether a \
                 launcher is publishing a worker cannot be told ({why})"
            ))),
        },
    }
}

/// Windows writes the launcher pid before CreateProcessW then publishes the child pid.
/// Unix exec preserves the pid. Check handoff against the worker's OMT_DIR because
/// launchers in different profiles can share a slot. Inconclusive evidence remains
/// Unknown.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn handoff_evidence(pid: u32) -> Result<(), EvidenceError> {
    let image_is_ours = match exe_identity_of(pid) {
        ExeIdentity::Installation => Some(true),
        ExeIdentity::Other => Some(false),
        ExeIdentity::Unreadable => None,
    };
    let command_line = std::fs::read(format!("/proc/{pid}/cmdline")).map_err(|error| {
        EvidenceError::Unknown(format!(
            "the command line of pid {pid} cannot be read ({error}), so whether it is a \
             launcher cannot be told"
        ))
    })?;
    // The launcher publishes worker.pid BEFORE it spawns (or execs into) the
    // worker, so the pid it records really is the process the user started.
    // `cmd_start` and `cmd_terminal_takeover` accept trailing arguments, so
    // a parent whose line is a liberal transport spelling can enter the
    // bootstrap even though it is not one of the exact spellings that
    // authorize ending a transport.
    // Such a parent must be UNKNOWN — a handoff that cannot be excluded is
    // not "absent" — never positively "not the role".
    let exact = transport_command_line_is_exact(&command_line);
    if !exact && !transport_command_line_may_be_running(&command_line) {
        return Err(EvidenceError::NotThisRole(format!(
            "the command line of pid {pid} is not a transport start the launcher hands off"
        )));
    }
    // The writer's directory is part of the handoff evidence: a process of
    // another instance's worker record is not this one's launcher.
    record_directory_verdict(
        pid,
        Role::SlotWorker,
        role_record_directory_of(pid, Role::SlotWorker),
    )?;
    // An image outside this installation is NOT positive evidence while a
    // launcher is publishing: the sequence runs in-process, so another copy
    // of omtc started against the same OMT_DIR writes this record too
    //.
    foreign_image_handoff_verdict(image_is_ours, exact, launcher_is_publishing)
}

/// Whether `pid` runs the very file that is at the launcher slot now — by
/// what the file is (device and inode, read through the pinned handle on
/// its image), not by the slot's name: a slot replaced underneath a worker
/// is not what that worker runs. An image or slot that cannot be read is
/// `Unknown`, never "another program".
#[cfg(target_os = "linux")]
fn slot_file_verdict(pid: u32) -> Result<(), EvidenceError> {
    use std::os::unix::fs::MetadataExt;
    let image = PinnedImage::of_process(Some(pid)).ok_or_else(|| {
        EvidenceError::Unknown(format!(
            "the image of pid {pid} cannot be opened, so it cannot be compared with the \
             launcher slot"
        ))
    })?;
    let slot = std::fs::metadata(omt_common::paths::omtc_run_path()).map_err(|error| {
        EvidenceError::Unknown(format!(
            "the launcher slot ({}) cannot be looked at ({error})",
            omt_common::paths::omtc_run_path().display()
        ))
    })?;
    let slot_id = FileId {
        device: slot.dev(),
        inode: slot.ino(),
    };
    if image.file == slot_id {
        Ok(())
    } else {
        Err(EvidenceError::NotThisRole(format!(
            "pid {pid} does not run the launcher slot's own file ({})",
            omt_common::paths::omtc_run_path().display()
        )))
    }
}

/// What the LAUNCHER would make of a live process behind `worker.pid`
///: the launcher only compares the
/// image with the slot's own file — `launcher::sequence::worker_state`
/// answers `Alive` on `ImageRelation::Same` alone. The restart's sweep uses
/// stronger role evidence; where the two disagree, a process the launcher
/// will treat as its live worker must stop the restart (it would not start
/// a replacement), rather than be read as an absent worker.
#[cfg(any(target_os = "linux", windows))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) enum SlotImageRelation {
    Same,
    Different,
    Unknown(String),
}

/// Whether `omtc start` on this platform passes through the launcher, whose
/// `worker_state` treats a process running the slot's own file as its live
/// worker and refuses to start another. Linux spawns the transport directly
/// (`daemon_ctl::start_daemon_background`), so the launcher's view cannot
/// keep it from starting there. Passed
/// explicitly rather than read from `cfg!` at the call site so both
/// platforms' decisions can be exercised on one test host.
#[cfg(any(target_os = "linux", windows))]
pub(in crate::runtime) const LAUNCHER_GATES_START: bool = cfg!(windows);

/// What the launcher's weaker slot-file test means for a process the strong
/// worker evidence positively rejected (issue #16, r16 review, findings 2
/// and 5). Where the launcher gates the start, a process running the slot's
/// own file is taken for its live worker and no replacement is started:
/// `Same` is a start conflict. Only a PROVEN `Different` image may be
/// released by this reason; an image or slot that cannot be compared is
/// `Unknown`, never "the role is absent". Where the launcher does not gate
/// the start, its view decides nothing here: the strong evidence already
/// proved this is not the worker.
#[cfg(any(target_os = "linux", windows))]
pub(in crate::runtime) fn slot_file_process_reading(
    pid: u32,
    reason: &str,
    relation: SlotImageRelation,
    launcher_gates_start: bool,
) -> RoleReading {
    if !launcher_gates_start {
        return RoleReading::NotRole;
    }
    match relation {
        SlotImageRelation::Same => RoleReading::Unknown(format!(
            "worker.pid names pid {pid}, which runs the launcher slot's own file but is not a \
             transport this build may end ({reason}); the launcher takes such a process for \
             its live worker and will not start another, so a restart would wait for a \
             transport it cannot get"
        )),
        SlotImageRelation::Different => RoleReading::NotRole,
        SlotImageRelation::Unknown(why) => RoleReading::Unknown(format!(
            "worker.pid names pid {pid}, which is not a transport this build may end \
             ({reason}), and whether the launcher takes it for its live worker cannot be told \
             ({why}); the launcher refuses to start when it cannot compare the slot, so the \
             restart does not read the worker as absent"
        )),
    }
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn slot_image_relation(pid: u32) -> SlotImageRelation {
    match slot_file_verdict(pid) {
        Ok(()) => SlotImageRelation::Same,
        Err(EvidenceError::NotThisRole(_)) => SlotImageRelation::Different,
        Err(EvidenceError::Unknown(why)) => SlotImageRelation::Unknown(why),
    }
}

/// Windows: the same comparison the launcher makes (`canonicalize` of the
/// image and of the slot), on the image read through the process handle.
#[cfg(windows)]
pub(in crate::runtime) fn slot_image_relation(pid: u32) -> SlotImageRelation {
    let Some(image) = process_image_path(pid) else {
        return SlotImageRelation::Unknown(format!(
            "the image of pid {pid} cannot be read, so it cannot be compared with the \
             launcher slot"
        ));
    };
    match (
        std::fs::canonicalize(&image),
        std::fs::canonicalize(omt_common::paths::omtc_run_path()),
    ) {
        (Ok(image), Ok(slot)) if image == slot => SlotImageRelation::Same,
        (Ok(_), Ok(_)) => SlotImageRelation::Different,
        (Err(error), _) => SlotImageRelation::Unknown(format!(
            "the image path of pid {pid} cannot be resolved ({error})"
        )),
        (_, Err(error)) => SlotImageRelation::Unknown(format!(
            "the launcher slot ({}) cannot be resolved ({error})",
            omt_common::paths::omtc_run_path().display()
        )),
    }
}

/// 自动恢复不能据此结束会话。macOS 只在显式停止时核对进程和套接字。
#[cfg(all(unix, not(target_os = "linux")))]
pub(in crate::runtime) fn holder_pid_identity(_pid: u32) -> HolderIdentity {
    HolderIdentity::Unknown
}

/// What the kernel says about the COMMAND LINE of a process.
#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum ArgvVerdict {
    /// Exactly one argument, and it is `pty-holder` — what the transport
    /// starts holders with. More arguments, or any other command, do not
    /// count.
    HolderRole,
    /// Some other command line.
    OtherCommand,
    /// Cannot be read: the process is gone, has already exited (an empty
    /// command line), or `/proc` is not there.
    Unreadable,
}

/// Whether the executable of a process is one of THIS installation's.
#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum ExeIdentity {
    /// Started from one of this installation's binaries (see
    /// [`installation_binaries`]).
    Installation,
    /// Verifiably some other program's binary.
    Other,
    /// `/proc/<pid>/exe` could not be read.
    Unreadable,
}

/// `/proc/<pid>/cmdline` of the pid, judged on its raw bytes.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn argv_verdict_of(pid: u32) -> ArgvVerdict {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) => argv_verdict_from(&cmdline),
        Err(_) => ArgvVerdict::Unreadable,
    }
}

/// What a command line says about the ROLE. The kernel records the
/// arguments NUL-separated, each ending in that NUL; exactly the last one
/// is removed here. Every other empty field is an argument like any other
///: `omtc` dispatches on `args[1]`, so an empty
/// one is no holder, and the transport starts a holder as `<exe> pty-holder`
/// and nothing else. `omtc\0pty-holder\0\0` (an empty argument after the
/// role), `omtc\0\0pty-holder\0` (an empty `args[1]`) and
/// `omtc\0pty-holder\0extra\0` are all other commands.
#[cfg(any(test, target_os = "linux"))]
pub(in crate::runtime) fn argv_verdict_from(cmdline: &[u8]) -> ArgvVerdict {
    if cmdline.is_empty() {
        // A process that has exited leaves an empty command line behind:
        // nothing to judge.
        return ArgvVerdict::Unreadable;
    }
    // Not the kernel's record of a plain exec: some other command line.
    let Some(args) = cmdline.strip_suffix(b"\0") else {
        return ArgvVerdict::OtherCommand;
    };
    let args: Vec<&[u8]> = args.split(|b| *b == 0).collect();
    if args.len() == 2 && !args[0].is_empty() && matches!(args[1], b"omtc-holder" | b"pty-holder") {
        ArgvVerdict::HolderRole
    } else {
        ArgvVerdict::OtherCommand
    }
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn exe_identity_of(pid: u32) -> ExeIdentity {
    // The image is pinned FIRST (one open handle), and everything known
    // about it is read from that — issue #16, codex round 5: a `read_link`
    // followed by a `metadata` on `/proc/<pid>/exe` is two looks at a file
    // that may be unlinked in between (the path says one thing, the link
    // count another).
    let evidence = PinnedImage::of_process(Some(pid)).and_then(|image| image.evidence());
    exe_identity_from_evidence(evidence, &installation_binaries())
}

/// What the kernel says a process runs, read through ONE open handle on
/// its executable ([`PinnedImage`]; issue #16, codex rounds 4 and 5). The
/// link's text alone cannot be trusted: the kernel appends " (deleted)" to
/// the path of an image whose file was unlinked or moved — and a real file
/// may be NAMED just so. So the text is read together with the file's link
/// count and identity, all from the same handle.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) struct ExeEvidence {
    /// The file the process runs, by what it IS: device and inode. These
    /// name it in every state below for as long as the process runs it —
    /// an unlinked file's inode is not given to anything else until its
    /// last user is gone.
    pub(in crate::runtime) file: FileId,
    /// Where the file is, as the kernel reports it.
    pub(in crate::runtime) name: ImageName,
}

/// The name the kernel reports for a process's image, and what that name is
/// worth.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) enum ImageName {
    /// The file exists under the reported path: a name it still has.
    At(std::path::PathBuf),
    /// The reported path carries the kernel's " (deleted)" marker while the
    /// file still exists: kept alive under ANOTHER name, which is not
    /// reported (a hard link made, then the old name removed). A real file
    /// may as well be NAMED just so. Either way the reported name is not
    /// where the file lives — only what the file IS decides.
    UnderAnotherName,
    /// The file was unlinked while the process keeps running it (what
    /// replacing or deleting the file does). The path is the one the kernel
    /// says it HAD, its marker removed.
    Unlinked(std::path::PathBuf),
}

/// A process's executable, pinned as ONE open handle. What is known about the image is read from this handle, never
/// from the path it is reported under: `read_link` then `metadata` on
/// `/proc/<pid>/exe` are two looks, and the file may be unlinked between
/// them — the path then naming something else entirely, like a file created
/// under the very name the kernel reports (marker and all).
#[cfg(target_os = "linux")]
pub(in crate::runtime) struct PinnedImage {
    /// The path as the kernel reports it — marker and all. Kept for the
    /// evidence only; never `stat`ed by name.
    pub(in crate::runtime) reported: std::path::PathBuf,
    pub(in crate::runtime) file: FileId,
    pub(in crate::runtime) links: u64,
}

#[cfg(target_os = "linux")]
impl PinnedImage {
    /// The executable of THIS process (`None`), or of process `pid`. `None`
    /// when there is nothing to open: the process is gone, or its image
    /// cannot be looked at.
    pub(in crate::runtime) fn of_process(pid: Option<u32>) -> Option<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let link = match pid {
            None => "/proc/self/exe".to_owned(),
            Some(pid) => format!("/proc/{pid}/exe"),
        };
        // `O_PATH` asks for no permission on the file itself (the same
        // look-but-don't-read rule as `read_link` on the link) and pins
        // it: what is read below is the file that was open then, whatever
        // happens to its name — or to the process — afterwards.
        let image = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(&link)
            .ok()?;
        let meta = image.metadata().ok()?;
        let reported = std::fs::read_link(format!("/proc/self/fd/{}", image.as_raw_fd())).ok()?;
        Some(Self {
            reported,
            file: FileId {
                device: meta.dev(),
                inode: meta.ino(),
            },
            links: meta.nlink(),
        })
    }

    /// What this image says about itself (the pure half is
    /// [`exe_evidence_of`]).
    pub(in crate::runtime) fn evidence(&self) -> Option<ExeEvidence> {
        exe_evidence_of(self.reported.as_os_str(), self.links, self.file)
    }

    /// This image as a member of the installation it belongs to — by what
    /// it IS, and by nothing else. The caller's own image is the file the
    /// holder it started runs too, whether or not the file still has the
    /// name it was started under.
    /// Its PATH is deliberately not contributed:
    /// the caller may run from anywhere, and once its file was replaced,
    /// whatever sits at that path now — and whatever was started from it —
    /// is another file. A path vouches for an image only where the
    /// installation configured one ([`installation_binary_paths`]).
    fn as_installation_binary(&self) -> InstallationBinary {
        InstallationBinary {
            path: None,
            file: SlotFile::There(self.file),
        }
    }
}

/// Whether — and what — something is at a path of this installation (issue
/// #16, codex round 5). A path that cannot be looked at is not "nothing
/// there": it has not been ruled out.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) enum SlotFile {
    /// The file that is at the path.
    There(FileId),
    /// Nothing is at the path.
    Absent,
    /// Whether anything is at the path could not be told, and why.
    Unverifiable(std::io::ErrorKind),
}

/// One of this installation's binaries as it is RIGHT NOW.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) struct InstallationBinary {
    /// A path the installation CONFIGURED for this binary (one of
    /// [`installation_binary_paths`]). `None` for the caller's own image,
    /// which is known by what it is alone — the path it was started from
    /// vouches for nothing.
    pub(in crate::runtime) path: Option<std::path::PathBuf>,
    /// What is at `path`, if anything ([`SlotFile`]).
    pub(in crate::runtime) file: SlotFile,
}

/// Pure half of [`PinnedImage::evidence`]: what the path the kernel reports
/// and the file's link count say. `None` when they say nothing trustworthy.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn exe_evidence_of(
    reported: &std::ffi::OsStr,
    links: u64,
    file: FileId,
) -> Option<ExeEvidence> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = reported.as_bytes();
    let name = if links == 0 {
        // Unlinked: the marker is the kernel's, and what is left of the
        // text is the path the file had. No marker, nothing to go by.
        let had = bytes.strip_suffix(b" (deleted)")?;
        ImageName::Unlinked(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(had)))
    } else if bytes.ends_with(b" (deleted)") {
        // The file exists, but not under this name (see `ImageName`).
        ImageName::UnderAnotherName
    } else {
        ImageName::At(std::path::PathBuf::from(reported))
    };
    Some(ExeEvidence { file, name })
}

/// Compare images by device and inode. For an unlinked binary only, also accept its
/// former configured installation path, as after a slot upgrade. An incidental
/// invocation path is insufficient. A concurrent unlink between link-count and path
/// reads may yield UnderAnotherName, where only identity counts. Return Other only
/// after accounting for every installation path. An unreadable path may conceal a
/// match.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn exe_identity_from_evidence(
    evidence: Option<ExeEvidence>,
    installation: &[InstallationBinary],
) -> ExeIdentity {
    let Some(evidence) = evidence else {
        return ExeIdentity::Unreadable;
    };
    let is_one_of_its_files = installation
        .iter()
        .any(|ours| matches!(ours.file, SlotFile::There(file) if file == evidence.file));
    let ran_from_an_installation_path = match &evidence.name {
        // The kernel's marker is on it and the link count is zero: a path
        // the file HAD, not one it has.
        ImageName::Unlinked(ran_from) => {
            installation.iter().any(|ours| ours.path.as_ref() == Some(ran_from))
        }
        ImageName::At(_) | ImageName::UnderAnotherName => false,
    };
    if is_one_of_its_files || ran_from_an_installation_path {
        return ExeIdentity::Installation;
    }
    if installation
        .iter()
        .any(|ours| matches!(ours.file, SlotFile::Unverifiable(_)))
    {
        ExeIdentity::Unreadable
    } else {
        ExeIdentity::Other
    }
}

/// The binaries of THIS installation, each with what it is RIGHT NOW:
/// [`installation_binary_paths`] plus the caller's own image.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn installation_binaries() -> Vec<InstallationBinary> {
    installation_from(PinnedImage::of_process(None))
}

/// [`installation_binaries`] with the caller's own image supplied by the
/// caller (tests pass the image of a process standing in for the caller).
/// Issue #16, codex round 5: the caller's own image is read from the pinned
/// handle on `/proc/self/exe` ([`PinnedImage`]) and never looked up again
/// by the path that link reports. After an upgrade replaced the binary
/// under a running omtc the path reads `…/omtc (deleted)`, and a lookup by
/// that NAME finds whatever file is so called — not the caller; a holder
/// started from such a file then passed for this installation's. Round 6:
/// for the same reason the caller's image contributes no PATH either —
/// only the three configured paths above carry one.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn installation_from(own: Option<PinnedImage>) -> Vec<InstallationBinary> {
    use std::os::unix::fs::MetadataExt;
    let mut installation: Vec<InstallationBinary> = installation_binary_paths()
        .into_iter()
        .map(|path| {
            // Only "nothing there" is a missing file. Anything else — a
            // directory this user may not search, a dangling symlink loop —
            // is a path that could not be looked at (issue #16, codex
            // round 5: it used to fold into "nothing there", and a holder
            // was then reported as verifiably not this installation's).
            let file = match std::fs::metadata(&path) {
                Ok(file) => SlotFile::There(FileId {
                    device: file.dev(),
                    inode: file.ino(),
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => SlotFile::Absent,
                Err(e) => SlotFile::Unverifiable(e.kind()),
            };
            InstallationBinary {
                path: Some(path),
                file,
            }
        })
        .collect();
    installation.extend(own.map(|image| image.as_installation_binary()));
    installation
}

/// OMT_DIR moves the installed omtc and the Windows launcher's omtc-run and
/// omtc-run.stale slots. Compare the files currently there. The executable that
/// spawned the holder is covered independently by [`PinnedImage`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::runtime) fn installation_binary_paths() -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    // The path helpers panic without a home: then none of them is ours.
    // `OMT_DIR` is read as `omt_dir()` reads it (`std::env::var`: a value
    // that is not UTF-8 is no override) — issue #16, codex round 4.
    if std::env::var("OMT_DIR").is_ok() || omt_common::paths::home_dir().is_some() {
        paths.extend([
            omt_common::paths::omtc_run_path(),
            omt_common::paths::omtc_run_stale_path(),
            omt_common::paths::omtc_path(),
        ]);
    }
    paths
        .into_iter()
        // The kernel reports fully resolved paths; resolve ours the same way.
        .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
        .collect()
}

/// Pure half of the Linux identity check: what the two pieces of evidence
/// say about the holder ROLE. `Ours` needs both; anything that merely
/// CLAIMS the role (`pty-holder` on the command line of another program's
/// binary) is `Foreign`, and whatever could not be read is `Unknown`.
#[cfg(any(test, target_os = "linux"))]
pub(in crate::runtime) fn holder_identity_from_evidence(argv: ArgvVerdict, exe: ExeIdentity) -> HolderIdentity {
    match (argv, exe) {
        (ArgvVerdict::HolderRole, ExeIdentity::Installation) => HolderIdentity::Ours,
        (ArgvVerdict::HolderRole, ExeIdentity::Other) => HolderIdentity::Foreign,
        (ArgvVerdict::HolderRole, ExeIdentity::Unreadable) => HolderIdentity::Unknown,
        (ArgvVerdict::OtherCommand, _) => HolderIdentity::Foreign,
        (ArgvVerdict::Unreadable, _) => HolderIdentity::Unknown,
    }
}

/// Pure half of the Windows identity check (kept testable off Windows):
/// what the image of the pid says about the holder ROLE.
/// `Some(true)`: the image is an omtc binary of this installation;
/// `Some(false)`: verifiably another program; `None`: not queryable.
/// A matching image is necessary for a holder (the transport spawns it from
/// its own image) but NOT sufficient: every subcommand of the same
/// `omtc.exe` has it, and there is no argv query here to tell a holder
/// from a transport that inherited a recycled pid. So the answer is never
/// `Ours` — on Windows nothing is ever terminated on this identity (see
/// the `KillAndRespawn` arm of `ensure_holder_running`).
#[cfg(any(test, windows))]
pub(in crate::runtime) fn holder_identity_from_image(image_is_one_of_ours: Option<bool>) -> HolderIdentity {
    match image_is_one_of_ours {
        Some(false) => HolderIdentity::Foreign,
        Some(true) | None => HolderIdentity::Unknown,
    }
}

#[cfg(windows)]
pub(in crate::runtime) fn holder_pid_identity(pid: u32) -> HolderIdentity {
    holder_identity_from_image(image_is_this_installations(pid))
}

/// Windows: whether the image of `pid` is one of THIS installation's
/// binaries — `Some(true)`, `Some(false)` (verifiably another program's), or
/// `None` when the image cannot be queried. Necessary for a holder, not
/// sufficient for the role (see `holder_identity_from_image`).
#[cfg(windows)]
pub(in crate::runtime) fn image_is_this_installations(pid: u32) -> Option<bool> {
    image_path_is_this_installations(&process_image_path(pid)?)
}

/// Windows: [`image_is_this_installations`] of an image by its path.
#[cfg(windows)]
fn image_path_is_this_installations(image: &Path) -> Option<bool> {
    let image = std::fs::canonicalize(image).ok()?;
    Some(installation_image_paths().any(|candidate| candidate == image))
}

/// Windows: whether the image is the launcher slot's own file, by its
/// resolved path — an image or slot that cannot be resolved is `Unknown`,
/// not "another program".
#[cfg(windows)]
fn slot_file_verdict_on_path(pid: u32, image: &Path) -> Result<(), EvidenceError> {
    let image = std::fs::canonicalize(image).map_err(|error| {
        EvidenceError::Unknown(format!(
            "the image path of pid {pid} cannot be resolved ({error})"
        ))
    })?;
    let slot = std::fs::canonicalize(omt_common::paths::omtc_run_path()).map_err(|error| {
        EvidenceError::Unknown(format!(
            "the launcher slot ({}) cannot be resolved ({error})",
            omt_common::paths::omtc_run_path().display()
        ))
    })?;
    if image == slot {
        Ok(())
    } else {
        Err(EvidenceError::NotThisRole(format!(
            "pid {pid} does not run the launcher slot's own file ({})",
            omt_common::paths::omtc_run_path().display()
        )))
    }
}

/// Windows: this installation's binaries, resolved — the launcher slot
/// (`omtc-run.exe`), that slot after a rename-aside (`omtc-run.stale.exe`),
/// or the install's `omtc.exe` (re-exec path). An in-use installed image
/// can be renamed to `.old.exe` while its process is still running.
#[cfg(windows)]
fn installation_image_paths() -> impl Iterator<Item = PathBuf> {
    let installed = omt_common::paths::omt_dir().join("omtc.exe");
    let caller = original_exe_path().ok();
    let previous_caller = caller.as_ref().map(|path| path.with_extension("old.exe"));
    [
        omt_common::paths::omtc_run_path(),
        omt_common::paths::omtc_run_stale_path(),
        installed.with_extension("old.exe"),
        installed,
    ]
    .into_iter()
    .chain(previous_caller)
    .chain(caller)
    .filter_map(|candidate| std::fs::canonicalize(candidate).ok())
}

/// Windows: the image path of the process behind an OPEN handle (the
/// handle stays open — it is the caller's).
#[cfg(windows)]
fn image_path_on_handle(process: windows_sys::Win32::Foundation::HANDLE) -> Option<PathBuf> {
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    // PROCESS_NAME_WIN32 = 0 — the plain, non-\\?\-prefixed image path.
    // SAFETY: out-pointers to live locals; the handle is open with
    // PROCESS_QUERY_LIMITED_INFORMATION.
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut size) };
    if ok == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..size as usize],
    )))
}

/// On Windows, verify image, exact command line and the writer's record directory
/// through the same handle used to end the process. The parameter offsets require a
/// 64-bit target. Any missing or disproven evidence blocks termination.
#[cfg(windows)]
pub(in crate::runtime) fn evidence_against_on_handle(
    process: windows_sys::Win32::Foundation::HANDLE,
    pid: u32,
    role: Role,
) -> Result<(), EvidenceError> {
    let image = image_path_on_handle(process).ok_or_else(|| {
        EvidenceError::Unknown(format!(
            "the image of pid {pid} cannot be read, so it is not known whether it runs one of \
             this installation's binaries"
        ))
    })?;
    match image_path_is_this_installations(&image) {
        Some(true) => {}
        Some(false) => {
            return Err(EvidenceError::NotThisRole(format!(
                "pid {pid} runs another program's binary, not one of this installation's"
            )))
        }
        None => {
            return Err(EvidenceError::Unknown(format!(
                "the image of pid {pid} cannot be compared with this installation's binaries"
            )))
        }
    }
    if role == Role::SlotWorker {
        slot_file_verdict_on_path(pid, &image)?;
    }
    let line = command_line_on_handle(process).ok_or_else(|| {
        EvidenceError::Unknown(format!(
            "the command line of pid {pid} cannot be read, so its role cannot be verified"
        ))
    })?;
    let args = split_command_line(&line);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let is_the_role = match role {
        Role::Holder => matches!(&args[..], [program, "omtc-holder" | "pty-holder"] if !program.is_empty()),
        Role::Transport | Role::SlotWorker => transport_args_are_exact(&args),
    };
    if !is_the_role {
        return Err(EvidenceError::NotThisRole(format!(
            "the command line of pid {pid} is not exactly a {}'s",
            role.name()
        )));
    }
    let environment = environment_on_handle(process).ok_or_else(|| {
        EvidenceError::Unknown(format!(
            "the environment of pid {pid} cannot be read, so its record directory is unknown"
        ))
    })?;
    record_directory_verdict(
        pid,
        role,
        role_record_directory_of_environment(&environment, role),
    )
}

/// Windows: the command line of `pid`, opened for the one look (issue #16,
/// codex round 9, finding 3): the role predicates ask this instead of
/// answering "yes" of every pid.
#[cfg(windows)]
pub(in crate::runtime) fn command_line_of(pid: u32) -> Option<Vec<String>> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };
    // SAFETY: plain Win32 call; the handle, if any, is closed right after
    // the one reading.
    let process = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid)
    };
    if process.is_null() {
        return None;
    }
    let line = command_line_on_handle(process);
    // SAFETY: the handle was opened here and is not used again.
    unsafe { CloseHandle(process) };
    let args = split_command_line(&line?);
    (!args.is_empty()).then_some(args)
}

/// [`evidence_against`] on Windows, for a caller that has no handle yet:
/// one is opened for the look and closed again — a pin opens its own and
/// checks on that ([`RestartTarget::pinned`]).
#[cfg(windows)]
pub(in crate::runtime) fn evidence_against(pid: u32, role: Role) -> Result<(), EvidenceError> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };
    // SAFETY: plain Win32 call; the handle, if any, is closed below.
    let process = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid)
    };
    if process.is_null() {
        return Err(EvidenceError::Unknown(format!(
            "pid {pid} could not be opened with the rights the check needs ({})",
            std::io::Error::last_os_error()
        )));
    }
    let verdict = evidence_against_on_handle(process, pid, role);
    // SAFETY: the handle was opened here and is not used again.
    unsafe { CloseHandle(process) };
    verdict
}

/// Windows half of [`handoff_evidence`]: the launcher's own pid can stand
/// in `worker.pid` between its pre-spawn write and the rewrite with the
/// worker's pid, and its record directory is the WORKER's rule (`OMT_DIR`)
/// — the transport's rule would compare a different profile's `.omt` when
/// two starts share an absolute `OMT_DIR`. Anything that cannot be read is `Unknown`: a handoff that
/// cannot be excluded must not be read as "absent".
#[cfg(windows)]
pub(in crate::runtime) fn handoff_evidence(pid: u32) -> Result<(), EvidenceError> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };
    // SAFETY: plain Win32 call; the handle, if any, is closed below.
    let process = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid)
    };
    if process.is_null() {
        return Err(EvidenceError::Unknown(format!(
            "pid {pid} could not be opened with the rights the check needs ({})",
            std::io::Error::last_os_error()
        )));
    }
    let verdict = (|| {
        // The image is NOT the first gate: the launcher sequence runs in-process, so another copy of
        // `omtc.exe` outside the installation — started against the same
        // OMT_DIR — writes this `worker.pid` too. Read what can be read,
        // bind the writer directory and the launcher lock, and only then
        // judge the image.
        let image_is_ours = match image_path_on_handle(process) {
            Some(image) => image_path_is_this_installations(&image),
            None => None,
        };
        let line = command_line_on_handle(process).ok_or_else(|| {
            EvidenceError::Unknown(format!(
                "the command line of pid {pid} cannot be read, so whether it is a launcher \
                 cannot be told"
            ))
        })?;
        let args = split_command_line(&line);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        // `cmd_start` accepts ANY trailing arguments, and a Windows launcher
        // is `omtc start …` itself: a repeated `--resumed` still enters the
        // bootstrap, writes its own pid to worker.pid and spawns the worker,
        // yet is not one of the exact spellings that authorize ending a
        // transport. It must be
        // UNKNOWN — a handoff that cannot be excluded — never "not the
        // role".
        let exact = transport_args_are_exact(&args);
        if !exact && !transport_may_be_running_args(&args) {
            return Err(EvidenceError::NotThisRole(format!(
                "the command line of pid {pid} is not a transport start the launcher hands off"
            )));
        }
        let environment = environment_on_handle(process).ok_or_else(|| {
            EvidenceError::Unknown(format!(
                "the environment of pid {pid} cannot be read, so where it writes worker.pid is \
                 unknown"
            ))
        })?;
        // The writer's directory is part of the evidence: another
        // instance's worker record is not this one's launcher.
        record_directory_verdict(
            pid,
            Role::SlotWorker,
            role_record_directory_of_environment(&environment, Role::SlotWorker),
        )?;
        foreign_image_handoff_verdict(image_is_ours, exact, launcher_is_publishing)
    })();
    // SAFETY: the handle was opened here and is not used again.
    unsafe { CloseHandle(process) };
    verdict
}

/// Windows: the process parameters of the process behind `process` — where
/// its command line and its environment are recorded (the `ProcessParameters`
/// pointer in its PEB). `None` when they cannot be read, or when this is
/// not a 64-bit target: what is read off the block below is laid out as
/// the 64-bit build has it.
#[cfg(windows)]
fn process_parameters_of(process: windows_sys::Win32::Foundation::HANDLE) -> Option<usize> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{PEB, PROCESS_BASIC_INFORMATION};
    use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    if std::mem::size_of::<usize>() != 8 {
        return None;
    }
    let mut basic: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: out-pointer to a live local of the size passed; the handle is
    // open with PROCESS_QUERY_LIMITED_INFORMATION.
    let status = unsafe {
        NtQueryInformationProcess(
            HANDLE(process),
            ProcessBasicInformation,
            &mut basic as *mut PROCESS_BASIC_INFORMATION as *mut core::ffi::c_void,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status.0 < 0 {
        return None;
    }
    let peb = basic.PebBaseAddress as usize;
    read_memory(
        process,
        peb + std::mem::offset_of!(PEB, ProcessParameters),
        std::mem::size_of::<usize>(),
    )
    .and_then(|bytes| bytes.try_into().ok())
    .map(usize::from_le_bytes)
}

/// Windows: `bytes` of the process behind `process` at `address`, whole or
/// nothing.
#[cfg(windows)]
fn read_memory(
    process: windows_sys::Win32::Foundation::HANDLE,
    address: usize,
    bytes: usize,
) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    if bytes == 0 {
        return Some(Vec::new());
    }
    let mut buffer = vec![0u8; bytes];
    let mut read = 0usize;
    // SAFETY: out-pointers to live locals sized as passed; the handle is
    // open with PROCESS_VM_READ.
    unsafe {
        ReadProcessMemory(
            HANDLE(process),
            address as *const core::ffi::c_void,
            buffer.as_mut_ptr() as *mut core::ffi::c_void,
            bytes,
            Some(&mut read),
        )
    }
    .ok()?;
    (read == bytes).then_some(buffer)
}

/// Windows: the command line of the process behind `process`, as its
/// parameters record it (UTF-16).
#[cfg(windows)]
fn command_line_on_handle(process: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows::Win32::Foundation::UNICODE_STRING;
    use windows::Win32::System::Threading::RTL_USER_PROCESS_PARAMETERS;
    let parameters = process_parameters_of(process)?;
    let unit = std::mem::size_of::<u16>();
    let raw = read_memory(
        process,
        parameters + std::mem::offset_of!(RTL_USER_PROCESS_PARAMETERS, CommandLine),
        std::mem::size_of::<UNICODE_STRING>(),
    )?;
    // SAFETY: `raw` holds as many bytes as a `UNICODE_STRING`, read whole.
    let line = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const UNICODE_STRING) };
    // The length counts bytes, the NUL at the end not included; an odd one
    // loses its last byte.
    let length = usize::from(line.Length) / unit * unit;
    if length > 1 << 16 {
        return None;
    }
    let raw = read_memory(process, line.Buffer.as_ptr() as usize, length)?;
    let units: Vec<u16> = raw
        .chunks_exact(unit)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Windows: the environment of the process behind `process`, as its
/// parameters record it — `NAME=VALUE` entries, NUL-separated, the block
/// ending in a second NUL. `Environment` follows `CommandLine` in the
/// parameter block; the bindings stop at `CommandLine`, so its place is
/// taken from there.
#[cfg(windows)]
fn environment_on_handle(
    process: windows_sys::Win32::Foundation::HANDLE,
) -> Option<Vec<(String, String)>> {
    use windows::Win32::Foundation::UNICODE_STRING;
    use windows::Win32::System::Threading::RTL_USER_PROCESS_PARAMETERS;
    let parameters = process_parameters_of(process)?;
    let environment = read_memory(
        process,
        parameters
            + std::mem::offset_of!(RTL_USER_PROCESS_PARAMETERS, CommandLine)
            + std::mem::size_of::<UNICODE_STRING>(),
        std::mem::size_of::<usize>(),
    )?
    .try_into()
    .ok()
    .map(usize::from_le_bytes)?;
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    let mut info = SYSTEM_INFO::default();
    // SAFETY: the out-pointer is to a live SYSTEM_INFO.
    unsafe { GetSystemInfo(&mut info) };
    let page_size = info.dwPageSize as usize;
    if page_size == 0 || !environment.is_multiple_of(2) {
        return None;
    }
    // Read at most 256 KiB without extending a read into the next page.
    // The double NUL can be near the end of the last readable page.
    const LIMIT: usize = 256 * 1024;
    let mut units: Vec<u16> = Vec::new();
    'reading: while units.len() * 2 < LIMIT {
        let offset = units.len() * 2;
        let address = environment.checked_add(offset)?;
        let page_left = page_size - address % page_size;
        let chunk = 1024.min(page_left).min(LIMIT - offset);
        let raw = read_memory(process, address, chunk)?;
        for pair in raw.chunks_exact(2) {
            units.push(u16::from_le_bytes([pair[0], pair[1]]));
            if units.len() >= 2 && units[units.len() - 2..] == [0, 0] {
                break 'reading;
            }
        }
    }
    if !(units.len() >= 2 && units[units.len() - 2..] == [0, 0]) {
        return None;
    }
    let text = String::from_utf16_lossy(&units);
    Some(
        text.split('\0')
            .filter_map(|entry| entry.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    )
}

/// A Windows command line as the arguments the program receives
/// (`CommandLineToArgvW`'s rule): blanks separate, a quoted span keeps its
/// blanks, two backslashes before a quote are one backslash, an odd number
/// before a quote is a literal quote. An unterminated quote runs to the end.
#[cfg(any(all(test, target_os = "linux"), windows))]
pub(in crate::runtime) fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut backslashes = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    current.push_str(&"\\".repeat(backslashes / 2));
                    if backslashes % 2 == 1 {
                        current.push('"');
                    } else {
                        chars.next();
                        quoted = !quoted;
                    }
                } else {
                    current.push_str(&"\\".repeat(backslashes));
                }
                started = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ' ' | '\t' if !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

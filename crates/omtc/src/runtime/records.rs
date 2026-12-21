use super::*;

/// What came of [`remove_record_if_it_names`] (issue #16, codex round 11,
/// finding 6: a plain bool lost the reason a record that changed hands was
/// not removed — re-reading the path afterwards found it gone and read
/// that as a successful clean).
#[derive(Debug)]
pub(crate) enum RecordRemoval {
    /// It named the ended process and is gone.
    Removed,
    /// It did not name the ended process: nothing was touched.
    NotNamed,
    /// It named the ended process a moment ago, but there is nothing at the
    /// path any more — it removed itself as its process exited (issue #16,
    /// codex round 12, finding 6). This is a clean outcome, NOT a failed
    /// claim: the old code reported a put-back failure for a file it never
    /// claimed, and stopped rebuilding a worker whose record had simply
    /// gone.
    AlreadyGone,
    /// The record is there and could not be READ: nothing was claimed or
    /// removed, and what it holds cannot be told.
    Unreadable(String),
    /// The CLAIM itself failed (a rename error other than `NotFound`):
    /// nothing was claimed, and the record is still at its path.
    ClaimFailed(std::io::Error),
    /// It named the ended process when claimed, but the claimed file was
    /// somebody else's by then. `PutBack` says whether it is back at its
    /// path, the path was taken again, or it could not be put back (the
    /// claim stays under its own name — the record it holds is not lost).
    ChangedHands(PutBack),
    /// The claimed record was created moments ago: a concurrent writer's
    /// half-finished registration, not an old residue. It was put back (the
    /// string says how) and nothing was removed.
    StillBeingWritten(String),
}

/// Two removals are alike when their errors are of the same kind (the
/// variant carries an `io::Error`, which has no `PartialEq`).
impl PartialEq for RecordRemoval {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Removed, Self::Removed)
            | (Self::NotNamed, Self::NotNamed)
            | (Self::AlreadyGone, Self::AlreadyGone) => true,
            (Self::Unreadable(one), Self::Unreadable(two)) => one == two,
            (Self::ClaimFailed(one), Self::ClaimFailed(two)) => one.kind() == two.kind(),
            (Self::ChangedHands(one), Self::ChangedHands(two)) => one == two,
            (Self::StillBeingWritten(one), Self::StillBeingWritten(two)) => one == two,
            _ => false,
        }
    }
}

/// A private name for a record being claimed. A claim name that a LATER claim may pick again is a hazard:
/// the put-back path deliberately KEEPS some claimed objects under their
/// private name (a link or another object whose public name was taken),
/// and `rename(2)` overwrites the destination — so a later claim (even one
/// from a reused pid) would silently drop the retained object. The pid, a
/// per-process sequence and the clock make every claim name distinct, so a
/// later claim never picks an earlier one, whether it was removed or kept.
fn private_claim_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".replaced-by-{}-{nanos:x}-{sequence}",
        std::process::id()
    ));
    path.with_file_name(name)
}

/// A process pin cannot protect a path from replacement. Claim by atomic rename,
/// recheck the private record, and delete only if it still names the ended instance.
/// Restore any other record without overwriting a successor.
pub(crate) fn remove_record_if_it_names(path: &Path, ended: u32) -> RecordRemoval {
    let names_ended = |file: &Path| {
        std::fs::read_to_string(file)
            .ok()
            .is_some_and(|text| text.trim().parse::<u32>().ok() == Some(ended))
    };
    match read_pid_record(path) {
        PidRecordRead::Missing => return RecordRemoval::AlreadyGone,
        PidRecordRead::Unreadable(why) => return RecordRemoval::Unreadable(why),
        PidRecordRead::Pid(pid) if pid != ended => return RecordRemoval::NotNamed,
        PidRecordRead::Pid(_) => {}
        PidRecordRead::Unparseable => return RecordRemoval::NotNamed,
    }
    let claim = private_claim_path(path);
    if let Err(error) = std::fs::rename(path, &claim) {
        if error.kind() == std::io::ErrorKind::NotFound {
            // It named the ended process a moment ago and is gone now —
            // removed by its own writer as the process exited. Nothing was
            // claimed, so nothing can have failed to be put back (issue
            // #16, codex round 12, finding 6).
            return RecordRemoval::AlreadyGone;
        }
        tracing::warn!(
            "could not claim the record {} to remove it: {error}",
            path.display()
        );
        // Nothing was claimed: the record is still at its path.
        return RecordRemoval::ClaimFailed(error);
    }
    // Read AGAIN: a writer that had the record open before the rename
    // finished its write into the claimed file.
    if names_ended(&claim) {
        let _ = std::fs::remove_file(&claim);
        return RecordRemoval::Removed;
    }
    // Somebody else's record — a process that registered while the restart
    // waited. Back where it was, replacing nothing that is at the path by
    // now.
    let put_back = put_back_without_replacing(&claim, path);
    match &put_back {
        PutBack::Restored => {}
        PutBack::TheirsAgain => {
            // The path is theirs again; the claimed copy is out of date.
            tracing::warn!(
                "the record {} changed hands while it was being removed; what is there now \
                 was left alone",
                path.display()
            );
        }
        PutBack::Failed(error) => {
            // The claim stays where it is, under its own name: the record it
            // holds is not lost, and whoever looks finds out why it is there.
            tracing::warn!(
                "the record {} changed hands while it was being removed, and the claimed copy \
                 {} could not be put back ({error}); whatever is at the record's path was \
                 left alone",
                path.display(),
                claim.display()
            );
        }
    }
    RecordRemoval::ChangedHands(put_back)
}

/// What a record file was when it was judged — enough to recognize the SAME
/// file after it has been claimed under another name (issue #16, r14
/// review, finding 5). On Unix the device and inode identify the file; on
/// Windows the size and write time stand in (there is no inode). The age
/// is the write time, which is what "a fresh, half-written registration"
/// means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) struct RecordFileSnapshot {
    #[cfg(unix)]
    pub(in crate::runtime) device: u64,
    #[cfg(unix)]
    pub(in crate::runtime) inode: u64,
    pub(in crate::runtime) len: u64,
    pub(in crate::runtime) modified: Option<std::time::SystemTime>,
    /// The DIRECTORY ENTRY's own type, read without following a link
    ///: `metadata` followed a symbolic
    /// link, so a link to a missing target answered `NotFound` and the
    /// caller read that as "the claimed entry disappeared" while the link
    /// itself was still under the claim's name. Only a regular file may be
    /// deleted as a residue.
    is_regular_file: bool,
    pub(in crate::runtime) is_symlink: bool,
}

impl RecordFileSnapshot {
    /// The entry's identity, with the ERROR kind kept (issue #16, r15
    /// review, finding 6): `None` used to fold "there is no such file" into
    /// "permission/I/O error", and the caller read both as "the claimed
    /// file is gone" — a clean outcome that let a registration continue
    /// over a record that may still be at its private name. `symlink_metadata`
    /// answers about the entry itself, so `NotFound` now really means the
    /// directory entry is gone and a dangling link is still an entry.
    pub(in crate::runtime) fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::symlink_metadata(path)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let file_type = metadata.file_type();
        Ok(Self {
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            is_regular_file: file_type.is_file(),
            is_symlink: file_type.is_symlink(),
        })
    }

    fn is_the_same_file(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.device == other.device && self.inode == other.inode
        }
        #[cfg(not(unix))]
        {
            self.len == other.len && self.modified == other.modified
        }
    }

    pub(in crate::runtime) fn is_old_enough(&self, min_age: std::time::Duration) -> bool {
        self.modified
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= min_age)
    }
}

/// Remove an unparseable record RESIDUE (a crashed create-then-write) only
/// after claiming it AND re-proving that the claimed file is the one that
/// was judged old and unparseable.
/// The age was checked on the path before the rename; a writer that
/// removed/replaced the name in between could leave a FRESH, half-written
/// file that the rename then claimed, and the old code deleted whatever it
/// had claimed (the writer's subsequent write went into a file that no
/// longer had the record's name). Here the claimed file's identity is
/// compared with `before`, and the age is read again on the claim; a fresh
/// or different file is put back and the registration is refused.
pub(in crate::runtime) fn remove_unparseable_residue(
    path: &Path,
    before: &RecordFileSnapshot,
    min_age: std::time::Duration,
) -> RecordRemoval {
    remove_unparseable_residue_with(path, before, min_age, RecordFileSnapshot::of)
}

/// [`remove_unparseable_residue`] over a metadata reader, so the error
/// kinds of the claimed file can be exercised.
pub(in crate::runtime) fn remove_unparseable_residue_with(
    path: &Path,
    before: &RecordFileSnapshot,
    min_age: std::time::Duration,
    metadata_of: impl Fn(&Path) -> std::io::Result<RecordFileSnapshot>,
) -> RecordRemoval {
    let claim = private_claim_path(path);
    if let Err(error) = std::fs::rename(path, &claim) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return RecordRemoval::AlreadyGone;
        }
        tracing::warn!("could not claim the residue {}: {error}", path.display());
        return RecordRemoval::ClaimFailed(error);
    }
    let claimed_now = match metadata_of(&claim) {
        Ok(snapshot) => snapshot,
        // ONLY "no such file" proves the claim is gone. A permission or I/O
        // error says nothing about the object: it may still be under the
        // private name. Put it back without overwriting; if even that
        // fails, end the registration rather than hand the public path to
        // `create_new` over a record nobody could see.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return RecordRemoval::AlreadyGone;
        }
        Err(error) => {
            let put_back = put_back_keeping_unverified_claim(&claim, path);
            return RecordRemoval::Unreadable(format!(
                "the claimed pid file {} could not be inspected ({error}; {}); no pid file was \
                 registered",
                claim.display(),
                residue_put_back_note(&put_back, &claim)
            ));
        }
    };
    if !before.is_the_same_file(&claimed_now) {
        let put_back = put_back_keeping_unverified_claim(&claim, path);
        tracing::warn!(
            "the residue {} was replaced while it was claimed (the claimed file is not the \
             one judged old); {}",
            path.display(),
            residue_put_back_note(&put_back, &claim)
        );
        return RecordRemoval::ChangedHands(put_back);
    }
    // Only a regular file may be deleted as a residue (issue #16, r16
    // review, finding 4). A symbolic link (a dangling one included) or any
    // other object is put back without overwriting and the registration
    // ends: `read_to_string` followed the link to reach this branch, and
    // deleting the entry would act on something never judged as a record.
    if !claimed_now.is_regular_file {
        let put_back = put_back_keeping_unverified_claim(&claim, path);
        return RecordRemoval::Unreadable(format!(
            "the pid file residue is {} — not a regular file; {} and no pid file was \
             registered",
            if claimed_now.is_symlink {
                "a symbolic link"
            } else {
                "not a regular file"
            },
            residue_put_back_note(&put_back, &claim)
        ));
    }
    if !claimed_now.is_old_enough(min_age) {
        let put_back = put_back_without_replacing(&claim, path);
        return RecordRemoval::StillBeingWritten(format!(
            "the pid file is still being written (its claimed copy was created moments ago; \
             put back: {put_back:?}); no pid file was registered"
        ));
    }
    match read_pid_record(&claim) {
        PidRecordRead::Unparseable | PidRecordRead::Missing => {
            if let Err(error) = std::fs::remove_file(&claim) {
                tracing::warn!(
                    "the claimed residue {} could not be removed ({error}); its path is free",
                    claim.display()
                );
            }
            RecordRemoval::Removed
        }
        PidRecordRead::Unreadable(why) => {
            let put_back = put_back_without_replacing(&claim, path);
            if !matches!(put_back, PutBack::Restored) {
                tracing::warn!(
                    "the residue {} changed into an unreadable record and could not be put \
                     back ({put_back:?})",
                    path.display()
                );
            }
            RecordRemoval::Unreadable(why)
        }
        PidRecordRead::Pid(_) => {
            let put_back = put_back_without_replacing(&claim, path);
            RecordRemoval::ChangedHands(put_back)
        }
    }
}

/// Settle the transport's record after the upgrade restart ended it
///. A record that is gone, or that
/// names another process that is NOT a live transport, is fine — what is
/// at the path is not this restart's to remove, and it does not look like
/// a running role. Everything else stops the start: a record that could
/// not be read, could not be claimed, or could not be put back may leave
/// THE PATH EMPTY while the successor's record sits under the claim's
/// name, and a later look at the path then reads "nothing runs".
pub(crate) fn settle_the_transport_record(ended: u32) -> Result<(), String> {
    settle_record(&pid_file_path(), ended, Role::Transport)
}

/// [`settle_the_transport_record`] for the holder's record.
pub(crate) fn settle_the_holder_record(ended: u32) -> Result<(), String> {
    settle_record(&holder::holder_pid_path(), ended, Role::Holder)
}

/// Settle the holder's record after the upgrade ended it, KEEPING a
/// successor that registered in the meantime (issue #16, r13 review,
/// `holder 接任与退出码`). The holder-only rebuild can be completed by that
/// successor, but only once it passes the same endpoint verification as
/// the "a holder is answering already" path: `Ok(Some(pid))` says a LIVE
/// holder's record is there, not that it answers or that it is this
/// installation's. Unreadable records, and records that could not be
/// claimed or put back, stay errors — their path may be empty while the
/// record sits under the claim, which a later look would read as "nothing
/// runs".
pub(crate) fn settle_the_holder_record_keeping_a_successor(
    ended: u32,
) -> Result<Option<u32>, String> {
    match settle_record_verdict(&holder::holder_pid_path(), ended, Role::Holder)? {
        RecordSettlement::Settled => Ok(None),
        RecordSettlement::LiveSuccessor { pid, .. } => Ok(Some(pid)),
    }
}

/// What settling a record found: nothing in the way, or a live process
/// that is not the one which was ended and whose record was LEFT at its
/// path. The second is not an error by itself — only the holder-only
/// rebuild may go on with it, through [`endpoint_holder_is`] — so the
/// strict callers map it back to their "another start got there first"
/// refusals in [`settle_record`].
enum RecordSettlement {
    Settled,
    LiveSuccessor { pid: u32, changed_hands: bool },
}

fn settle_record(path: &Path, ended: u32, role: Role) -> Result<(), String> {
    match settle_record_verdict(path, ended, role)? {
        RecordSettlement::Settled => Ok(()),
        RecordSettlement::LiveSuccessor {
            pid,
            changed_hands: false,
        } => Err(format!(
            "the {}'s record names pid {pid} now — another start got there first, so nothing was started next to it",
            role.name()
        )),
        RecordSettlement::LiveSuccessor {
            pid,
            changed_hands: true,
        } => Err(format!(
            "the {}'s record changed hands while it was being removed (it names pid {pid} now) — another start got there first, so nothing was started",
            role.name()
        )),
    }
}

fn settle_record_verdict(
    path: &Path,
    ended: u32,
    role: Role,
) -> Result<RecordSettlement, String> {
    use RecordRemoval::*;
    let not_ours_but_live = || match role {
        Role::Holder => holder_look(),
        Role::Transport => daemon_look(),
        // Never used with this role; the branch keeps the match total.
        Role::SlotWorker => slot_worker_look(),
    };
    match remove_record_if_it_names(path, ended) {
        Removed | AlreadyGone => Ok(RecordSettlement::Settled),
        NotNamed => match not_ours_but_live() {
            SnapshotLook::Running(snapshot) => Ok(RecordSettlement::LiveSuccessor {
                pid: snapshot.pid,
                changed_hands: false,
            }),
            SnapshotLook::Unknown(why) => Err(format!(
                "the {}'s record names another process, and whether it is one cannot be told ({why}) — nothing was started",
                role.name()
            )),
            // A stale record (a dead pid or a verifiably different process)
            // is not a running role: leave it where it is and carry on.
            SnapshotLook::Absent => Ok(RecordSettlement::Settled),
        },
        ChangedHands(PutBack::Restored | PutBack::TheirsAgain) => {
            match not_ours_but_live() {
                SnapshotLook::Running(snapshot) => Ok(RecordSettlement::LiveSuccessor {
                    pid: snapshot.pid,
                    changed_hands: true,
                }),
                SnapshotLook::Unknown(why) => Err(format!(
                    "the {}'s record changed hands while it was being removed, and what it names now cannot be told ({why}) — nothing was started",
                    role.name()
                )),
                SnapshotLook::Absent => Ok(RecordSettlement::Settled),
            }
        }
        ChangedHands(PutBack::Failed(error)) => Err(format!(
            "the {}'s record changed hands while it was being removed, and the claimed copy could not be put back ({error}); the record is not at its path, so nothing was started",
            role.name()
        )),
        ClaimFailed(error) => Err(format!(
            "the {}'s record could not be claimed for removal ({error}); nothing was started",
            role.name()
        )),
        Unreadable(why) => Err(format!(
            "{why}, so nothing was started over it"
        )),
        StillBeingWritten(why) => Err(why),
    }
}

/// Clear the transport's record after an explicit `omtc restart` refused to
/// act during the restart: with a pid
/// it is settled only while it still names the ended process; without one,
/// only a record that is certainly NOT a live transport is removed. A
/// record that cannot be read, or that names a transport that appeared
/// during the restart, stops the restart before a second one is started
/// next to it.
pub(crate) fn clear_transport_record_after_restart(ended: Option<u32>) -> Result<(), String> {
    let path = pid_file_path();
    let Some(ended) = ended else {
        return match read_pid_record(&path) {
            PidRecordRead::Missing => Ok(()),
            // A record that is there but does not parse may be a concurrent
            // writer's half-written file: an explicit restart was told to
            // end what it could verify, and this is not verifiable. Nothing
            // is removed by path on it.
            PidRecordRead::Unparseable => Err(
                "the transport record does not name a process (it may be mid-write); nothing \
                 was removed or started"
                    .to_string(),
            ),
            PidRecordRead::Unreadable(why) => Err(why),
            PidRecordRead::Pid(pid) => match transport_record_standing(
                pid,
                process_liveness(pid),
                transport_role_reading(pid),
            ) {
                // Another transport registered while the restart looked —
                // starting one over it is exactly what must not happen.
                TransportRecordStanding::Running => Err(format!(
                    "pid {pid} is a transport now — another start got there first, so nothing was removed or started"
                )),
                TransportRecordStanding::Unknown(why) => Err(format!(
                    "the transport record names pid {pid}, and whether it is a transport \
                     cannot be told ({why}); nothing was removed or started"
                )),
                // The record was judged stale from a read, but a writer may
                // have replaced it since: claim it and re-read the claim
                // before deleting (remove_file by path would delete the
                // successor's registration).
                TransportRecordStanding::Stale => settle_record(&path, pid, Role::Transport),
            },
        };
    };
    settle_record(&path, ended, Role::Transport)
}

/// Hold the seat through endpoint removal. Ready and NoAnswer can both mean a holder
/// still owns sessions. Only ListenerGone, an absent holder and a missing or provably
/// stale registration allow cleanup. Claim and recheck the record to preserve
/// concurrent registration by older builds.
#[cfg(any(unix, windows))]
pub(crate) fn clear_stale_holder_records_after_restart(
    seat: &SeatLock,
) -> Result<(), String> {
    // The seat is the caller's proof that no holder of this build is
    // starting; it is not consulted again here.
    let _ = seat;
    match probe_holder_with_retry(&holder::holder_socket_path()) {
        HolderProbe::Ready => {
            return Err(
                "a pty-holder answers its endpoint — another start got there first, so nothing \
                 further was removed or started"
                    .to_string(),
            )
        }
        HolderProbe::NoAnswer => {
            return Err(
                "the pty-holder endpoint did not answer as a pty-holder; a holder may still \
                 own sessions behind it, so nothing further was removed or started"
                    .to_string(),
            )
        }
        HolderProbe::ListenerGone => {}
    }
    // The record is judged ONCE, here, and the removal is bound to THAT
    // judgment. The old code re-read the
    // file after the probes and passed the newly read number to
    // `settle_record` as "the pid this restart ended" — the comparison
    // then matched by construction, so a holder that registered in that
    // window could have its fresh record claimed and deleted.
    clear_holder_record_after_absence(holder_record())
}

/// The record half of [`clear_stale_holder_records_after_restart`], on the
/// ONE judgment the cleanup made: only a record whose process is certainly
/// gone is removed, and only while it still names that pid. A record
/// naming a live process — the holder itself, or anything whose ownership
/// is not confirmed — stops the cleanup; a changed hand stops it too.
pub(in crate::runtime) fn clear_holder_record_after_absence(record: HolderRecord) -> Result<(), String> {
    let path = holder::holder_pid_path();
    match record {
        HolderRecord::Gone(None) => Ok(()),
        HolderRecord::Gone(Some(pid)) => match remove_record_if_it_names(&path, pid) {
            RecordRemoval::Removed | RecordRemoval::AlreadyGone => Ok(()),
            RecordRemoval::NotNamed | RecordRemoval::ChangedHands(_) => Err(format!(
                "the pty-holder's record changed hands while the restart was clearing it (it \
                 no longer names the ended pid {pid}); nothing further was removed or started"
            )),
            RecordRemoval::Unreadable(why) => Err(format!(
                "{why}, so the record was left where it is and nothing further was removed or \
                 started"
            )),
            RecordRemoval::ClaimFailed(error) => Err(format!(
                "the pty-holder's record could not be claimed for removal ({error}); it was \
                 left where it is and nothing further was removed or started"
            )),
            RecordRemoval::StillBeingWritten(why) => Err(format!(
                "{why}; nothing further was removed or started"
            )),
        },
        HolderRecord::Holder(pid) => Err(format!(
            "a pty-holder (pid {pid}) is named by its record while its endpoint reports no \
             listener; it may be starting, so nothing was removed or started"
        )),
        HolderRecord::Other(pid, reason) => Err(format!(
            "the pty-holder record names pid {pid}, which {reason}; its ownership cannot be \
             confirmed, so the record and the endpoint were left alone and nothing was removed \
             or started"
        )),
        HolderRecord::Unreadable(reason) => Err(format!(
            "the pty-holder's record {reason}, so the record was left alone and nothing \
             further was removed or started"
        )),
    }
}

/// What came of putting a claimed record back to its path.
#[derive(Debug)]
pub(crate) enum PutBack {
    /// The claim is the record at its path again; nothing of the claim is
    /// left.
    Restored,
    /// The path was taken again meanwhile by a record written there: that
    /// one is left exactly as it is, and the out-of-date claim is gone.
    TheirsAgain,
    /// Neither: the claim could not be moved back, and the error says why.
    /// The claim stays where it is, under its own unique name
    /// (`<record>.replaced-by-<pid>-<clock>-<sequence>`), so the record it
    /// holds is not lost, whoever looks finds it, and no later claim can
    /// overwrite it.
    Failed(std::io::Error),
}

/// Two failures are alike when their errors are of the same kind.
impl PartialEq for PutBack {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Restored, Self::Restored) | (Self::TheirsAgain, Self::TheirsAgain) => true,
            (Self::Failed(one), Self::Failed(two)) => one.kind() == two.kind(),
            _ => false,
        }
    }
}

/// Put the claimed record `claim` back to `path` — replacing NOTHING that
/// is at `path` by then, whatever it is: a file, a symbolic link (a dangling
/// one too — `Path::exists()` says no to those, and the round-8 code's
/// "is the path free? then rename" wrote over them), a directory.
/// One step, by the kernel: `renameat2(RENAME_NOREPLACE)` on Linux. Where
/// that is not had, a hard link lands only on a free name, and the claim's
/// name goes after it.
pub(crate) fn put_back_without_replacing(claim: &Path, path: &Path) -> PutBack {
    match PutBack::judged(rename_without_replacing(claim, path)) {
        PutBack::TheirsAgain => {
            // The path is theirs again; the claimed copy is out of date.
            let _ = std::fs::remove_file(claim);
            PutBack::TheirsAgain
        }
        other => other,
    }
}

/// Put a claimed RESIDUE back while keeping the claim under its private name
/// when the public path has been taken again. The residue may be a symbolic link or another object that was never
/// verified as a record; the generic put-back removes "the out-of-date
/// claim" without looking at what it is, which dropped a claimed link's
/// directory entry. For such objects the claim stays where it is and the
/// caller says the public name was taken by a successor.
fn put_back_keeping_unverified_claim(claim: &Path, path: &Path) -> PutBack {
    PutBack::judged(rename_without_replacing(claim, path))
}

/// How a residue put-back ended, for the message the registration returns:
/// the generic put-back deletes its out-of-date claim, while the unverified
/// one keeps it.
fn residue_put_back_note(put_back: &PutBack, claim: &Path) -> String {
    match put_back {
        PutBack::Restored => "put back: Restored".to_string(),
        PutBack::TheirsAgain => format!(
            "the public name was taken again by a successor, so the claimed entry was kept at \
             {}",
            claim.display()
        ),
        PutBack::Failed(error) => format!(
            "put back failed ({error}); the claimed entry is kept at {}",
            claim.display()
        ),
    }
}

impl PutBack {
    /// The pure half of [`put_back_without_replacing`]: what the result of
    /// the move says.
    pub(in crate::runtime) fn judged(result: std::io::Result<()>) -> PutBack {
        match result {
            Ok(()) => PutBack::Restored,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => PutBack::TheirsAgain,
            Err(error) => PutBack::Failed(error),
        }
    }
}

#[cfg(target_os = "linux")]
fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    match rename_noreplace(from, to) {
        // A kernel, a filesystem or a syscall filter without the flag:
        // the two-step form.
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EPERM)
            ) =>
        {
            link_then_unlink(from, to)
        }
        other => other,
    }
}

/// `rename(2)` that leaves whatever is at `to` alone (`EEXIST` then).
#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "the claim's path has a NUL")
    })?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "the record's path has a NUL")
    })?;
    // SAFETY: two NUL-terminated paths and the flags `renameat2(2)` takes,
    // each as wide as the kernel reads it.
    let code = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD as libc::c_long,
            from.as_ptr(),
            libc::AT_FDCWD as libc::c_long,
            to.as_ptr(),
            libc::RENAME_NOREPLACE as libc::c_long,
        )
    };
    if code == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    link_then_unlink(from, to)
}

/// A hard link lands only on a free name (a dangling symbolic link is a
/// taken name too); the claim's own name goes once the record is back.
fn link_then_unlink(claim: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::hard_link(claim, path)?;
    match std::fs::remove_file(claim) {
        Ok(()) => Ok(()),
        // The record is back where it belongs; only a second name of it is
        // left over, which says what it is.
        Err(error) => {
            tracing::warn!(
                "the record {} is back in place; its claim name {} could not be removed \
                 ({error})",
                path.display(),
                claim.display()
            );
            Ok(())
        }
    }
}

#[cfg(unix)]
use super::*;

/// Linux scans /proc for holder commands, including unrecorded ones. Compare the
/// holder's HOME-derived record directory by device and inode, regardless of OMT_DIR.
/// The separate orphan sweep also scopes by OMT_DIR to protect other installations. A
/// failed listing, unknown process owner or unreadable candidate evidence yields
/// Unknown and blocks a preserving start.
#[cfg(target_os = "linux")]
pub(crate) fn holder_candidates() -> UnrecordedHolders {
    holder_candidates_with(&ProcReads::live())
}

/// What the listing reads of a process — the real `/proc` in production,
/// whatever a test has to make unreadable.
#[cfg(target_os = "linux")]
pub(in crate::runtime) struct ProcReads<'a> {
    /// Every process there is; `Err`: `/proc` cannot be listed.
    pub(in crate::runtime) list: &'a dyn Fn() -> Result<Vec<u32>, String>,
    /// The effective uid of `pid`; `None`: it cannot be read.
    pub(in crate::runtime) owner_of: &'a dyn Fn(u32) -> Option<libc::uid_t>,
    /// What the command line of `pid` says about the holder role.
    pub(in crate::runtime) role_of: &'a dyn Fn(u32) -> RoleVerdict,
    /// The holder record directory `pid` keeps, by its own environment;
    /// `None`: it cannot be read.
    pub(in crate::runtime) record_dir_of: &'a dyn Fn(u32) -> Option<PathBuf>,
    /// What a directory NAME is in `pid`'s own file system view (issue
    /// #16, r19 review, P1). Production resolves through `/proc/<pid>/root`;
    /// tests whose "processes" are fake pids share this process's view and
    /// supply [`look_at_directory`].
    pub(in crate::runtime) directory_identity_of: &'a dyn Fn(u32, &Path) -> Looked,
    /// Whether `pid` is alive, gone, or could not be asked.
    pub(in crate::runtime) liveness_of: &'a dyn Fn(u32) -> ProcessLiveness,
    /// Whether the kernel marks `pid` as a kernel thread (`/proc/<pid>/status`
    /// `Kthread: 1`); `None`: it cannot be read.
    pub(in crate::runtime) kernel_thread_of: &'a dyn Fn(u32) -> Option<bool>,
}

#[cfg(target_os = "linux")]
impl ProcReads<'static> {
    pub(in crate::runtime) fn live() -> Self {
        Self {
            list: &|| {
                std::fs::read_dir("/proc")
                    .map_err(|error| format!("/proc cannot be listed: {error}"))
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter_map(|entry| {
                                entry
                                    .file_name()
                                    .to_str()
                                    .and_then(|name| name.parse::<u32>().ok())
                            })
                            .collect()
                    })
            },
            owner_of: &effective_uid_of,
            role_of: &holder_role_of,
            record_dir_of: &|pid| holder_record_dir_of(pid),
            directory_identity_of: &look_at_directory_as_seen_by,
            liveness_of: &process_liveness,
            kernel_thread_of: &is_kernel_thread,
        }
    }
}

/// [`holder_candidates`] on what `reads` says of every process.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_candidates_with(reads: &ProcReads<'_>) -> UnrecordedHolders {
    let Some(own_dir) = holder_record_dir() else {
        return UnrecordedHolders::Unknown(
            "this omtc's holder record directory is not an absolute path, so its own holders \
             cannot be recognized"
                .to_string(),
        );
    };
    let pids = match (reads.list)() {
        Ok(pids) => pids,
        Err(reason) => return UnrecordedHolders::Unknown(reason),
    };
    let own_euid = unsafe { libc::geteuid() };
    // "Alive" or "could not be asked": a process that is gone by now is
    // nothing to judge either way.
    let may_be_alive = |pid: u32| (reads.liveness_of)(pid) != ProcessLiveness::Dead;
    let mut found = Vec::new();
    let mut unknown = Vec::new();
    for pid in pids {
        if pid == std::process::id() {
            continue;
        }
        let Some(owner) = (reads.owner_of)(pid) else {
            if may_be_alive(pid) {
                unknown.push(format!("pid {pid}: its owner cannot be read"));
            }
            continue;
        };
        if owner != own_euid {
            // Another user's process: its holder, if it is one, keeps its
            // records under ITS home — never this record directory.
            continue;
        }
        // A kernel thread has no user-space command line at all, and can
        // never be a pty-holder. Excluding KNOWN kernel threads first is
        // what keeps a root first start from reading `kthreadd` and its
        // kin as unreadable candidates — five re-reads each, then Unknown,
        // which refused every start on an ordinary machine (issue #16,
        // codex round 10, finding 3). A user-space process whose command
        // line cannot be read is still kept as unknown below; so is one
        // whose kernel-thread flag cannot be read.
        if (reads.kernel_thread_of)(pid) == Some(true) {
            continue;
        }
        // A command line that cannot be read RIGHT NOW may belong to a
        // process caught while it is starting — its arguments are not in
        // place yet — or while it is going: asked again a few times over a
        // short while, it answers, and a process gone by then is nothing to
        // judge. One that stays unreadable while it lives is kept as
        // unknown below.
        let mut role = (reads.role_of)(pid);
        if role == RoleVerdict::Unreadable {
            for _ in 0..5 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                if !may_be_alive(pid) {
                    role = RoleVerdict::OtherProgram;
                    break;
                }
                role = (reads.role_of)(pid);
                if role != RoleVerdict::Unreadable {
                    break;
                }
            }
        }
        match role {
            RoleVerdict::OtherProgram => continue,
            RoleVerdict::Unreadable => {
                if may_be_alive(pid) {
                    unknown.push(format!(
                        "pid {pid}: whether it is a pty-holder cannot be read (its command line \
                         is not readable)"
                    ));
                }
                continue;
            }
            RoleVerdict::Holder => {}
        }
        let Some(dir) = (reads.record_dir_of)(pid) else {
            if may_be_alive(pid) {
                unknown.push(format!(
                    "the holder-shaped process (pid {pid}) of this user is alive, but the holder \
                     record directory it keeps cannot be read"
                ));
            }
            continue;
        };
        // The candidate's view decides which directory its name means
        //; `directory_identity_of` is the
        // production `/proc/<pid>/root` lookup or the test's shared view.
        match compare_directory_looks(
            look_at_directory(&own_dir),
            (reads.directory_identity_of)(pid, &dir),
            &own_dir,
            &dir,
        ) {
            DirectoryCompare::Same => found.push(pid),
            // Another directory: another installation's holder, not an
            // unrecorded one of this instance.
            DirectoryCompare::Different => {}
            DirectoryCompare::Untellable(why) => {
                unknown.push(format!(
                    "the holder-shaped process (pid {pid}) of this user: {why}"
                ))
            }
        }
    }
    if !unknown.is_empty() {
        return UnrecordedHolders::Unknown(format!(
            "{} process(es) of this user could not be judged ({})",
            unknown.len(),
            unknown.join("; ")
        ));
    }
    if found.is_empty() {
        UnrecordedHolders::None
    } else {
        UnrecordedHolders::Found(found)
    }
}

/// Whether the kernel marks `pid` as a kernel thread (`/proc/<pid>/status`
/// `Kthread: 1`); `None` when the status cannot be read (or predates the
/// field). A kernel thread has no user-space argv, so it can never be this
/// installation's pty-holder — see [`holder_candidates_with`].
#[cfg(target_os = "linux")]
fn is_kernel_thread(pid: u32) -> Option<bool> {
    kernel_thread_from_status(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

/// Pure half of [`is_kernel_thread`]: what a `/proc/<pid>/status` says.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn kernel_thread_from_status(status: &str) -> Option<bool> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Kthread:"))
        .and_then(|value| value.trim().parse::<u8>().ok())
        .map(|value| value == 1)
}

/// The effective uid of `pid` (`/proc/<pid>/status`), `None` when it
/// cannot be read.
#[cfg(target_os = "linux")]
fn effective_uid_of(pid: u32) -> Option<libc::uid_t> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let uid = status.lines().find(|line| line.starts_with("Uid:"))?;
    // "Uid:\treal\teffective\tsaved\tfs"
    uid.split_whitespace().nth(2)?.parse().ok()
}

/// No process listing on this platform (the sweep is a no-op here for the
/// same reason): nothing can be said about unrecorded holders. The
/// preserving start then starts a replacement on the record alone — the
/// residual window of this build on Windows and macOS, said out loud where
/// it is relied on.
#[cfg(not(target_os = "linux"))]
pub(in crate::runtime) fn holder_candidates() -> UnrecordedHolders {
    UnrecordedHolders::NotListable
}

#[cfg(unix)]
pub(in crate::runtime) fn kill_orphan_processes(pattern: &str, tracked_pid: Option<u32>, label: &str) {
    for pid in scoped_orphan_candidates(pattern, tracked_pid, label) {
        tracing::warn!("killing orphan {label} (pid {pid})");
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
}

/// Collect live same-euid, same-instance-scope processes matching `pattern`,
/// excluding the tracked pid and this process — the shared candidate set
/// behind the kill sweeps and the issue-#12 read-only untracked-transport
/// scan. Same fail-safe rules as the sweep itself: a mismatched or
/// unreadable instance dir means "not ours" (a leftover orphan is cheaper
/// than a killed live instance).
#[cfg(unix)]
pub(in crate::runtime) fn scoped_orphan_candidates(pattern: &str, tracked_pid: Option<u32>, label: &str) -> Vec<u32> {
    let Some(own_scope) = own_instance_scope() else {
        // Without an instance dir to scope the sweep by we cannot tell our
        // own instances from another instance's live processes — find
        // nothing.
        tracing::warn!("orphan {label} sweep skipped: no instance dir to scope by");
        return Vec::new();
    };
    let output = match std::process::Command::new("pgrep")
        // Numeric euid, not `$USER`: `$USER` is absent under cron/systemd,
        // which silently disabled the whole sweep (`pgrep -u ""` matches
        // nothing); and bare pgrep is NOT uid-restricted (it lists root
        // processes too), which would let a root/sudo-run omtc cross the uid
        // boundary once the scope check below decides to kill.
        .args(["-u", &unsafe { libc::geteuid() }.to_string(), "-f", pattern])
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(), // pgrep not available, skip
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut found = Vec::new();
    for line in stdout.lines() {
        if let Ok(pid) = line.trim().parse::<u32>()
            && Some(pid) != tracked_pid
            && pid != std::process::id()
        {
            // pgrep matches by argv, not by instance: a sandboxed run (HOME
            // under /tmp, or OMT_DIR set) must not kill the real instance's
            // holder/transport (three incidents in 24h on 2026-09-02). An
            // "orphan" only exists within this instance dir; skip mismatches
            // and unreadable candidates (fail-safe: a leftover orphan is
            // cheaper than a killed live instance).
            if instance_scope_of(pid).as_deref() != Some(own_scope.as_str()) {
                tracing::info!(
                    "skipping {label} (pid {pid}): its instance dir is not ours; not an orphan here"
                );
                continue;
            }
            found.push(pid);
        }
    }
    found
}

/// What a look for holder-shaped processes of THIS instance that no record
/// names came back with ([`HolderHooks::candidates`]). Three answers, not
/// two: "looked, and there are none", "these are", and "could not look"
/// (issue #16, codex round 8, P1 — the last two used to be the same
/// "none").
#[derive(Debug, Clone, PartialEq, Eq)]
// Off Linux nothing can be listed: only `NotListable` is ever made there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum UnrecordedHolders {
    /// Looked: no holder-shaped process of this instance is running.
    None,
    /// Looked: these are (pids).
    Found(Vec<u32>),
    /// This platform can look, but this time it could not be told — the
    /// string says why. Nothing may be started on it.
    Unknown(String),
    /// This platform has no process listing at all. Reads as "none": the
    /// record is all a build on that platform has to go by.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    NotListable,
}

#[cfg(unix)]
pub(in crate::runtime) fn holder_orphan_process_pattern() -> &'static str {
    "omtc(-run)? (omtc-holder|pty-holder)"
}

#[cfg(unix)]
pub(in crate::runtime) fn daemon_orphan_process_pattern() -> &'static str {
    // New top-level spellings plus the legacy `terminal daemon|takeover`
    // shapes (a transport from a pre-3.43.0 build may still be running in
    // the upgrade window). The `( |$)` tail admits arguments after the verb
    // — `omtc start --resumed` is a real transport argv (#28 resume path)
    // — while still rejecting `omtc startfoo`. Matches the liberal
    // argv-matcher (`is_transport_candidate`) which accepts trailing args;
    // the kill sites re-check with the supported spelling.
    "omtc(-launcher|-run)? (terminal (daemon|takeover)|(start|takeover))( |$)"
}

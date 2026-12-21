use super::*;

/// The instance dir (OMT_DIR, else HOME/.omt — same precedence as
/// `omt_common::paths::omt_dir`) of the CURRENT process.
#[cfg(unix)]
pub(in crate::runtime) fn own_instance_scope() -> Option<String> {
    instance_scope_from(
        std::env::var("OMT_DIR").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

/// The candidate process's instance dir, read from /proc. None = cannot tell.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn instance_scope_of(pid: u32) -> Option<String> {
    let data = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let mut omt_dir = None;
    let mut home = None;
    for entry in data.split(|b| *b == 0) {
        if let Some(value) = entry.strip_prefix(b"OMT_DIR=") {
            omt_dir = Some(String::from_utf8_lossy(value).into_owned());
        } else if let Some(value) = entry.strip_prefix(b"HOME=") {
            home = Some(String::from_utf8_lossy(value).into_owned());
        }
    }
    instance_scope_from(omt_dir.as_deref(), home.as_deref())
}

/// Resolve an instance dir from OMT_DIR/HOME values. Scope string is
/// canonicalized enough for equality only (no filesystem access).
#[cfg(any(unix, windows))]
#[cfg_attr(windows, allow(dead_code))] // used by the Unix sweep; Windows has no listing
pub(in crate::runtime) fn instance_scope_from(omt_dir: Option<&str>, home: Option<&str>) -> Option<String> {
    if let Some(dir) = omt_dir.filter(|d| !d.is_empty()) {
        return Some(normalize_scope(dir));
    }
    home.filter(|h| !h.is_empty())
        .map(|h| normalize_scope(&format!("{}/.omt", h.trim_end_matches('/'))))
}

/// Trim trailing slashes so `/tmp/x` and `/tmp/x/` compare equal; paths are
/// used as opaque scope identities (symlink aliasing may under-kill, never
/// over-kill).
#[cfg(any(unix, windows))]
pub(in crate::runtime) fn normalize_scope(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        // The root is a directory like any other; trimming its only slash
        // used to turn "/" into the empty name.
        return "/".to_string();
    }
    trimmed.to_string()
}

/// Whether two directory names lead to the same directory (issue #16,
/// codex round 9, P1). A holder's record directory used to be compared as
/// text, so one directory reached under two spellings of `HOME` — a
/// symlink, a trailing slash — read as two, and the holder behind the
/// other spelling was judged another installation's.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(in crate::runtime) enum DirectoryCompare {
    Same,
    Different,
    /// One of the two can be looked at and the other cannot: which it is
    /// cannot be told. The string says what.
    Untellable(String),
}

/// [`same_directory`]: what one directory's look says.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) enum Looked {
    There(FileId),
    /// Nothing is at the name.
    Missing,
    /// Something is at the name, but it is not a directory (a regular
    /// file, a socket, …). A record directory cannot be that, so the name
    /// is neither the same directory nor one that is absent (issue #16,
    /// r21 review, finding 2). The local look used to report any
    /// successful `metadata` as `There`, and the candidate look folded
    /// `ENOTDIR` into `Missing`; two looks at one regular file then read
    /// as "one present, one absent" and proved the directories different.
    NotADirectory,
    /// The question could not be answered.
    Unreadable,
}

/// What `stat` says about the directory at `path` — by what it IS.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn look_at_directory(path: &Path) -> Looked {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => Looked::There(FileId {
                device: meta.dev(),
                inode: meta.ino(),
            }),
            Ok(_) => Looked::NotADirectory,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Looked::Missing,
            Err(_) => Looked::Unreadable,
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
            GetFileInformationByHandle,
        };
        // Opening a DIRECTORY needs FILE_FLAG_BACKUP_SEMANTICS. The
        // handle's file information names the directory the way `stat`'s
        // device and inode do — its volume serial number and file index.
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Looked::Missing
            }
            Err(_) => return Looked::Unreadable,
        };
        let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open, and the out-buffer is the struct the
        // call fills.
        let asked = unsafe {
            GetFileInformationByHandle(file.as_raw_handle() as _, &mut information)
        };
        if asked == 0 {
            return Looked::Unreadable;
        }
        if information.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Looked::NotADirectory;
        }
        Looked::There(FileId {
            device: u64::from(information.dwVolumeSerialNumber),
            inode: (u64::from(information.nFileIndexHigh) << 32)
                | u64::from(information.nFileIndexLow),
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn local_directory_identity(path: &Path) -> Result<Option<FileId>, String> {
    match look_at_directory(path) {
        Looked::There(identity) => Ok(Some(identity)),
        Looked::Missing => Ok(None),
        Looked::NotADirectory | Looked::Unreadable => Err(format!(
            "无法确认安装目录 {} 的身份，请核对路径后重试",
            path.display()
        )),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn local_directory_identity(_path: &Path) -> Result<Option<()>, String> {
    Err("当前系统无法验证安装目录的身份，请核对安装后手动清理".to_string())
}

/// [`DirectoryCompare`] of the directories `own` and `candidate` name, by
/// what they ARE — device and inode on Unix, volume serial and file index
/// on Windows. Two names are never
/// taken for two directories, nor one directory under two names for two:
/// the identity is what the file system reports. A directory that is not
/// there is never the same as one that is; one that cannot be LOOKED AT is
/// [`DirectoryCompare::Untellable`], never a pass.
/// Both paths are resolved in THIS process's view. Production on Linux
/// never uses it for a candidate (the candidate's own `/proc/<pid>/root`
/// view decides, [`same_directory_as_seen_by`]); it stays for Windows and
/// for the tests that exercise the identity rules directly.
#[cfg(any(windows, target_os = "macos", all(target_os = "linux", test)))]
pub(in crate::runtime) fn same_directory(own: &Path, candidate: &Path) -> DirectoryCompare {
    compare_directory_looks(
        look_at_directory(own),
        look_at_directory(candidate),
        own,
        candidate,
    )
}

/// What two directory looks say, with `own` and `candidate` named in the
/// reason.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn compare_directory_looks(
    ours: Looked,
    theirs: Looked,
    own: &Path,
    candidate: &Path,
) -> DirectoryCompare {
    match (ours, theirs) {
        (Looked::There(ours), Looked::There(theirs)) => {
            if ours == theirs {
                DirectoryCompare::Same
            } else {
                DirectoryCompare::Different
            }
        }
        (Looked::There(_), Looked::Missing) | (Looked::Missing, Looked::There(_)) => {
            DirectoryCompare::Different
        }
        // A regular file (or anything else that cannot be used as a
        // directory) is not a record directory at all: the name is neither
        // the directory nor absent, so whether the two processes are
        // looking at one place cannot be told. One side a real directory and the other side truly
        // nothing stays `Different` above.
        (Looked::NotADirectory, _) => DirectoryCompare::Untellable(format!(
            "this instance's record directory {} is not a directory",
            own.display()
        )),
        (_, Looked::NotADirectory) => DirectoryCompare::Untellable(format!(
            "its record directory {} is not a directory",
            candidate.display()
        )),
        // Two names at which nothing is there are NOT a different
        // directory: both directories may have been moved away, or the
        // candidate's view may simply not contain the name (issue #16, r20
        // review, finding 2). Only one present and the other absent, or two
        // different identities, proves the directories differ.
        (Looked::Missing, Looked::Missing) => DirectoryCompare::Untellable(
            "neither directory is there, so whether they are the same cannot be told".to_string(),
        ),
        (Looked::There(_), Looked::Unreadable) | (Looked::Missing, Looked::Unreadable) => {
            DirectoryCompare::Untellable(format!(
                "its record directory {} cannot be looked at",
                candidate.display()
            ))
        }
        (Looked::Unreadable, _) => DirectoryCompare::Untellable(format!(
            "this instance's record directory {} cannot be looked at",
            own.display()
        )),
    }
}

/// The `openat2(2)` argument block (Linux 5.6+): flags, mode, resolve.
#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Default)]
struct OpenHow {
    pub(in crate::runtime) flags: u64,
    pub(in crate::runtime) mode: u64,
    pub(in crate::runtime) resolve: u64,
}

/// The directory `path` names, opened as a handle to be used as a root.
/// `O_PATH` is enough: only `fstat(2)` on the handle is needed, not its
/// contents. `None` when it cannot be opened at all.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn open_directory_handle(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `name` is a NUL-terminated string owned for the call.
    let fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        None
    } else {
        // SAFETY: `fd` is a freshly opened descriptor this function owns.
        Some(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}

/// Open the object `path` (absolute) names, resolved in the file system
/// view `root` stands for, as an `O_PATH` handle (issue #16, r23 review,
/// finding 3; r24 review, finding 1). The final component is not followed:
/// a record is a regular file its writer publishes, never a link. `O_PATH`
/// only pins the object — it runs no device-specific `open(2)` and does
/// not wait for a FIFO peer — so the caller can `fstat(2)` it and refuse
/// anything that is not a regular record BEFORE a reading open could block
/// or act on it. Magic links are refused as well, so a `/proc`-style link
/// cannot leave the root this lookup is confined to.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn open_path_in_root_handle(
    root: &std::fs::File,
    path: &Path,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the record path contains a NUL byte",
        )
    })?;
    let how = OpenHow {
        flags: u64::try_from(libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .expect("open flags fit in the u64 argument block"),
        mode: 0,
        resolve: libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS,
    };
    // SAFETY: the root handle is open, `name` is a NUL-terminated string,
    // and `how` is the struct `openat2` expects with its own size.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened descriptor this function owns.
    Ok(unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) })
}

/// Re-open the object a pinned `O_PATH` handle names, for READING. Opening
/// `/proc/self/fd/<fd>` refers to the object the handle pins instead of
/// resolving the record's NAME again, so a rename or unlink between the
/// type check and the read cannot redirect it to another file (issue #16,
/// r24 review, finding 1). Only called after the handle was found to be a
/// regular file, so this open neither waits on a FIFO nor acts on a device.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn reopen_pinned_file(pinned: &std::fs::File) -> std::io::Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    std::fs::File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
}

/// Resolve the entire absolute path with openat2 RESOLVE_IN_ROOT so absolute symlinks
/// and .. stay within the candidate's filesystem. Preserve the leading slash because /
/// itself is a valid record directory.
#[cfg(target_os = "linux")]
fn look_at_directory_in_root_handle(root: &std::fs::File, path: &Path) -> Looked {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Looked::Unreadable;
    };
    let how = OpenHow {
        flags: u64::try_from(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .expect("open flags fit in the u64 argument block"),
        mode: 0,
        resolve: libc::RESOLVE_IN_ROOT,
    };
    // SAFETY: the root handle is open, `name` is a NUL-terminated string,
    // and `how` is the struct `openat2` expects with its own size.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        // SAFETY: reading the thread's errno is always safe.
        let error = unsafe { *libc::__errno_location() };
        return match error {
            // Nothing is at the name: what a plain lookup would call
            // Missing.
            libc::ENOENT => Looked::Missing,
            // Something is in the way and it is not a directory — the final
            // component, or an intermediate one. A record directory cannot
            // be that, so this is neither "the same" nor "absent" (issue
            // #16, r21 review, finding 2). It used to fold into Missing,
            // which made two looks at ONE regular file read as one present
            // and one absent.
            libc::ENOTDIR => Looked::NotADirectory,
            // ENOSYS (kernel before 5.6), EINVAL, ELOOP, EACCES, ...: the
            // kernel or the file system will not give the evidence this
            // check needs. That is UNKNOWN, never "the same" and never
            // "different".
            _ => Looked::Unreadable,
        };
    }
    // SAFETY: `fd` is a freshly opened descriptor this function owns.
    let file = unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) };
    // SAFETY: the handle is open; the out-buffer is the struct `fstat`
    // fills.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } != 0 {
        return Looked::Unreadable;
    }
    Looked::There(FileId {
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
    })
}

/// Open the candidate's /proc/<pid>/root before resolving an absolute path in its
/// mount namespace. A missing process root or unknown working directory for a relative
/// path leaves directory identity undecidable.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn look_at_directory_under_root(root: &Path, path: &Path) -> Looked {
    if !path.is_absolute() {
        return Looked::Unreadable;
    }
    let Some(root) = open_directory_handle(root) else {
        return Looked::Unreadable;
    };
    look_at_directory_in_root_handle(&root, path)
}

/// [`look_at_directory`] of a path AS THE PROCESS `pid` SEES IT — resolved
/// through that process's root (`/proc/<pid>/root`), which also follows its
/// mount namespace and any chroot. The
/// candidate's own environment gave the name; only the candidate's view can
/// say which directory the name points at when two processes do not share
/// one.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn look_at_directory_as_seen_by(pid: u32, path: &Path) -> Looked {
    let root = std::path::PathBuf::from(format!("/proc/{pid}/root"));
    look_at_directory_under_root(&root, path)
}

/// [`same_directory`] with the candidate's path resolved in ITS OWN view
///. The caller's own directory is looked at
/// here; the candidate's is looked at through `/proc/<pid>/root`. A host
/// that cannot read the candidate's root gets `Untellable`, never a
/// verdict from this process's unrelated look.
#[cfg(target_os = "linux")]
fn same_directory_as_seen_by(pid: u32, own: &Path, candidate: &Path) -> DirectoryCompare {
    compare_directory_looks(
        look_at_directory(own),
        look_at_directory_as_seen_by(pid, candidate),
        own,
        candidate,
    )
}

/// One of the roles' record directories as an instance identity: `None`
/// unless it is an absolute path. With no home
/// (or an empty one) the rule yields the relative `.omt`, which names a
/// different directory for every working directory — two processes can
/// agree on the text and still keep separate records. A relative directory
/// anchors nothing, so nothing may be terminated on it.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn anchored_record_directory(dir: std::path::PathBuf) -> Option<std::path::PathBuf> {
    // The PathBuf itself, never its string round trip: `normalize_scope` trims trailing `/`, and on
    // Windows the drive root `C:/` became `C:` — a DRIVE-RELATIVE path,
    // whose notion of "current directory" is the drive's, not this
    // process's. The directory identity check below must be handed the
    // path that was named; whether it is the same directory is asked of
    // the file system, not of the spelling.
    dir.is_absolute().then_some(dir)
}

/// The profile `omt_common::paths::home_dir` uses for the launcher's
/// directory — `$HOME` on Unix, `%USERPROFILE%` on Windows — with the
/// platform spelled out (testable on either).
#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn launcher_profile_for<'a>(
    home: Option<&'a str>,
    userprofile: Option<&'a str>,
    windows: bool,
) -> Option<&'a str> {
    if windows { userprofile } else { home }
}

impl Role {
    /// Follow the role's writer. Holder and transport use HOME or USERPROFILE plus
    /// .omt. Slot workers honor OMT_DIR, even when empty, then fall back to the
    /// platform's profile. Relative paths cannot establish ownership.
    #[cfg(any(test, target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn record_directory_from(
        self,
        omt_dir: Option<&str>,
        home: Option<&str>,
        userprofile: Option<&str>,
    ) -> PathBuf {
        match self {
            Role::Holder | Role::Transport => {
                omtc_lib::config::ClientConfig::state_dir_from(home, userprofile)
            }
            Role::SlotWorker => omt_common::paths::omt_dir_from(
                omt_dir.map(std::ffi::OsStr::new),
                home.map(std::ffi::OsStr::new),
                userprofile.map(std::ffi::OsStr::new),
            ),
        }
    }
}

/// The record directory of the CURRENT process in `role`'s rule — the
/// directory its writer would use — anchored to an absolute path.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn own_role_record_directory(role: Role) -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    let omt_dir = std::env::var("OMT_DIR").ok();
    anchored_record_directory(role.record_directory_from(
        omt_dir.as_deref(),
        home.as_deref(),
        userprofile.as_deref(),
    ))
}

/// The holder record directory of the current process (the holder's rule).
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_record_dir() -> Option<std::path::PathBuf> {
    own_role_record_directory(Role::Holder)
}

/// The record directory of ANOTHER Linux process in `role`'s rule, from its
/// own environment — the rule its writer applies. `OMT_DIR` is read only
/// for the launcher's worker, which is the one role it moves.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn role_record_directory_of(pid: u32, role: Role) -> Option<std::path::PathBuf> {
    let data = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    role_record_directory_from_env(&data, role).and_then(anchored_record_directory)
}

/// Pure half of [`role_record_directory_of`]: the record directory named by
/// a NUL-separated environment block, by `role`'s rule.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::runtime) fn role_record_directory_from_env(
    environ: &[u8],
    role: Role,
) -> Option<std::path::PathBuf> {
    // Read as `std::env::var` reads the environment (issue #16, codex round
    // 4): the first entry of a name wins, and a value that is not UTF-8
    // counts as absent — the rule then falls back as the process itself
    // would. A lossy replacement character would have named a directory
    // nobody keeps a record in.
    let lookup = |key: &[u8]| {
        environ
            .split(|b| *b == 0)
            .find_map(|entry| entry.strip_prefix(key))
            .and_then(|value| std::str::from_utf8(value).ok())
    };
    Some(role.record_directory_from(
        lookup(b"OMT_DIR="),
        lookup(b"HOME="),
        lookup(b"USERPROFILE="),
    ))
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn holder_record_dir_of(pid: u32) -> Option<std::path::PathBuf> {
    role_record_directory_of(pid, Role::Holder)
}

/// Whether `pid` keeps its holder records in this process's holder
/// directory — the holder-case spelling of [`record_directory_verdict`],
/// kept for the listing and its tests.
#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn keeps_records_in_this_directory(pid: u32) -> bool {
    record_directory_verdict(pid, Role::Holder, role_record_directory_of(pid, Role::Holder))
    .is_ok()
}

/// Pure half of [`holder_record_dir_of`], kept for the holder tests.
#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn holder_record_dir_from_env(environ: &[u8]) -> Option<std::path::PathBuf> {
    role_record_directory_from_env(environ, Role::Holder)
}

#[cfg(all(test, target_os = "linux"))]
pub(in crate::runtime) fn anchored_holder_record_dir(dir: std::path::PathBuf) -> Option<std::path::PathBuf> {
    anchored_record_directory(dir)
}

/// The record directory of a Windows process in `role`'s rule, from the
/// environment block read through its handle: key lookup is case-insensitive, the first entry wins.
#[cfg(any(all(test, target_os = "linux"), windows))]
pub(in crate::runtime) fn role_record_directory_of_environment(
    environment: &[(String, String)],
    role: Role,
) -> Option<std::path::PathBuf> {
    let get = |key: &str| {
        environment
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    };
    Some(role.record_directory_from(get("OMT_DIR"), get("HOME"), get("USERPROFILE")))
}

/// Whether `pid` keeps its records in this instance's directory for
/// `role` — by `role`'s OWN writer rule and by what the directory IS
/// ([`same_directory`]; issue #16, codex rounds 3, 9 and 10). Anything
/// that cannot be read is [`EvidenceError::Unknown`], not a pass.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn record_directory_verdict(
    pid: u32,
    role: Role,
    candidate: Option<std::path::PathBuf>,
) -> Result<(), EvidenceError> {
    let Some(own) = own_role_record_directory(role) else {
        return Err(EvidenceError::Unknown(format!(
            "this omtc's {} record directory is not an absolute path, so it cannot be \
             compared with pid {pid}'s",
            role.name()
        )));
    };
    let Some(candidate) = candidate else {
        return Err(EvidenceError::Unknown(format!(
            "the {} record directory of pid {pid} cannot be read",
            role.name()
        )));
    };
    // The candidate is resolved from the OTHER process's environment; a
    // relative name there anchors to that process's working directory,
    // which this one does not know. Opening it here would anchor it to
    // THIS process's directory instead — the very mistake the check exists
    // to exclude. It is not the same
    // directory then, and not a different one either: it is unknown.
    if !candidate.is_absolute() {
        return Err(EvidenceError::Unknown(format!(
            "the {} record directory of pid {pid} ({}) is not an absolute path, so where it \
             points cannot be told from this process",
            role.name(),
            candidate.display()
        )));
    }
    // On Linux the candidate's path is resolved in the CANDIDATE's file
    // system view (its root and mount namespace), never in this process's:
    // two processes of one account may see different directories under the
    // same absolute name. Windows has no
    // per-process root: drive mappings belong to the logon session, so both
    // processes resolve an absolute drive path in the same view.
    #[cfg(target_os = "linux")]
    let comparison = same_directory_as_seen_by(pid, &own, &candidate);
    #[cfg(not(target_os = "linux"))]
    let comparison = same_directory(&own, &candidate);
    match comparison {
        DirectoryCompare::Same => Ok(()),
        DirectoryCompare::Different => Err(EvidenceError::NotThisRole(format!(
            "pid {pid} keeps its records in another directory than this instance's ({})",
            own.display()
        ))),
        DirectoryCompare::Untellable(why) => Err(EvidenceError::Unknown(why)),
    }
}

/// Whether `pid` keeps `role`'s records in THIS process's directory for that
/// role's own writer rule. The sweep's
/// scope string is not enough: it gives `OMT_DIR` precedence for everyone,
/// while the holder's and the transport's records live under `HOME`
/// (`%USERPROFILE%` on Windows). Two installations may share a launcher
/// directory through `OMT_DIR` and still keep their records in different
/// profiles — equal scope strings, different record directories.
/// macOS 只核实记录指向的进程，不扫描和结束未登记的进程。
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn record_directory_is_ours(pid: u32, role: Role) -> Result<(), EvidenceError> {
    record_directory_verdict(pid, role, role_record_directory_of(pid, role))
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(in crate::runtime) fn record_directory_is_ours(_pid: u32, _role: Role) -> Result<(), EvidenceError> {
    Ok(())
}

/// [`record_directory_is_ours`] for candidate COLLECTION: a mismatch and an
/// unreadable directory both leave the process out (a leftover orphan is
/// cheaper than ending another installation's role).
#[cfg(unix)]
pub(in crate::runtime) fn keeps_role_records_here(pid: u32, role: Role) -> bool {
    match record_directory_is_ours(pid, role) {
        Ok(()) => true,
        Err(EvidenceError::NotThisRole(why)) => {
            tracing::info!("skipping {} (pid {pid}): {why}", role.name());
            false
        }
        Err(EvidenceError::Unknown(why)) => {
            tracing::info!(
                "skipping {} (pid {pid}): its record directory cannot be told ({why})",
                role.name()
            );
            false
        }
    }
}

/// 缺少 /proc 时禁用未登记进程的批量清理。
#[cfg(all(unix, not(target_os = "linux")))]
pub(in crate::runtime) fn instance_scope_of(_pid: u32) -> Option<String> {
    None
}

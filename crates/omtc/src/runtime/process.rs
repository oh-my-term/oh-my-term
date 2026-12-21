use super::*;

mod status;
pub(crate) use status::*;

mod liveness;
pub(crate) use liveness::*;
mod identity;
pub(super) use identity::*;
mod roles;
pub(crate) use roles::*;
mod observation;
pub(crate) use observation::*;
mod target;
pub(crate) use target::*;
mod scope;
pub(crate) use scope::*;

/// For record retention, accept every spelling that could run a transport. Dispatch
/// tolerates extra flags on start and takeover, including repeated --resumed. Legacy
/// terminal daemon requires an empty tail, terminal takeover ignores it. Only
/// [`transport_args_are_exact`] can authorize termination.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn transport_may_be_running_args(args: &[&str]) -> bool {
    match args {
        [program, "start", ..] if !program.is_empty() => true,
        [program, "takeover", ..] if !program.is_empty() => true,
        [program, "terminal", "daemon" | "takeover", ..] if !program.is_empty() => true,
        _ => false,
    }
}

/// What a process is to be ENDED as — and so what must be proven of it
/// before anything may be done to it.
/// One authorization for every path that ends a process: the upgrade's
/// `--restart-holder`, the ordinary ensure, the slot worker sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// `<exe> pty-holder`, keeping its records in this instance's holder
    /// directory (`~/.omt`).
    Holder,
    /// The transport — `omtc start …`, `omtc takeover …`, or the legacy
    /// `terminal daemon|takeover` — keeping its records in the user's `~/.omt`.
    Transport,
    /// The transport the launcher started from the slot (`omtc-run`), which
    /// `worker.pid` names: a transport whose image is the slot's own file.
    SlotWorker,
}

impl Role {
    /// How the role is named to the user.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Role::Holder => "pty-holder",
            Role::Transport => "transport",
            Role::SlotWorker => "launcher's worker",
        }
    }

    /// The record, in this instance's directory, that names a process of
    /// this role.
    pub(crate) fn record_path(self) -> PathBuf {
        match self {
            Role::Holder => holder::holder_pid_path(),
            Role::Transport => pid_file_path(),
            Role::SlotWorker => omt_common::paths::worker_pid_path(),
        }
    }
}

/// What a live process's command line says about a role — with "could not
/// be read" kept apart from "is not". A role check that cannot read the evidence is no evidence of
/// absence: the caller that would delete a record or start a second
/// process on "not this role" must treat [`RoleReading::Unknown`] as a
/// stop, not as a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoleReading {
    IsRole,
    NotRole,
    Unknown(String),
}

/// Termination requires a full supported spelling. The dispatch readers consume the
/// first identity only, so reject duplicates. Legacy terminal daemon accepted no tail,
/// while terminal takeover allowed an identity. Use [`transport_may_be_running_args`]
/// for the broader record-retention check.
#[cfg(any(test, target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn transport_args_are_exact(args: &[&str]) -> bool {
    let (flag, tail, legacy_daemon, allow_device_flags) = match args {
        [program, rest @ ..] if !program.is_empty() => match rest {
            ["start", tail @ ..] => (Some("--resumed"), tail, false, true),
            ["takeover", tail @ ..] => (Some("--keep-holder"), tail, false, true),
            ["terminal", "daemon", tail @ ..] => (None, tail, true, false),
            ["terminal", "takeover", tail @ ..] => (None, tail, false, false),
            _ => return false,
        },
        _ => return false,
    };
    // The pre-3.43 daemon ran the transport only with an EMPTY tail; every
    // other tail was usage and exit 1 — never a transport.
    if legacy_daemon && !tail.is_empty() {
        return false;
    }
    let mut index = 0;
    let mut flag_seen = false;
    let mut identity_seen = false;
    let mut direct_seen = false;
    let mut relay_seen = false;
    let mut listen_seen = false;
    let mut auth_keys_seen = false;
    let mut net_server_seen = false;
    let mut net_name_seen = false;
    let mut net_dev_name_seen = false;
    while index < tail.len() {
        match tail[index] {
            "--identity" if !identity_seen && index + 1 < tail.len() => {
                identity_seen = true;
                index += 2;
            }
            "--identity" if !identity_seen => {
                // The transport's reader ignores a dangling `--identity`;
                // the process still runs.
                identity_seen = true;
                index += 1;
            }
            "--direct" if allow_device_flags && !direct_seen => {
                direct_seen = true;
                index += 1;
            }
            "--device-relay" if allow_device_flags && !relay_seen => {
                relay_seen = true;
                index += 1;
            }
            "--listen" if allow_device_flags && !listen_seen && index + 1 < tail.len() => {
                listen_seen = true;
                index += 2;
            }
            "--authorized-keys" if allow_device_flags && !auth_keys_seen && index + 1 < tail.len() => {
                auth_keys_seen = true;
                index += 2;
            }
            "--network-server" if allow_device_flags && !net_server_seen && index + 1 < tail.len() => {
                net_server_seen = true;
                index += 2;
            }
            "--network-name" if allow_device_flags && !net_name_seen && index + 1 < tail.len() => {
                net_name_seen = true;
                index += 2;
            }
            "--network-device-name" if allow_device_flags && !net_dev_name_seen && index + 1 < tail.len() => {
                net_dev_name_seen = true;
                index += 2;
            }
            word if Some(word) == flag && !flag_seen => {
                flag_seen = true;
                index += 1;
            }
            _ => return false,
        }
    }
    true
}

/// [`transport_args_are_exact`] on the kernel's record of a command line
/// (`/proc/<pid>/cmdline`: arguments NUL-separated, the last one ending in
/// that NUL).
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_command_line_is_exact(cmdline: &[u8]) -> bool {
    command_line_words(cmdline).is_some_and(|args| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        transport_args_are_exact(&args)
    })
}

/// [`transport_may_be_running_args`] on the kernel's record of a command
/// line.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn transport_command_line_may_be_running(cmdline: &[u8]) -> bool {
    command_line_words(cmdline).is_some_and(|args| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        transport_may_be_running_args(&args)
    })
}

/// `/proc/<pid>/cmdline` as the arguments the program received: NUL
/// separated, with the final NUL required (no NUL: not the kernel's record
/// of a plain exec).
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn command_line_words(cmdline: &[u8]) -> Option<Vec<String>> {
    let args = cmdline.strip_suffix(b"\0")?;
    Some(
        args.split(|byte| *byte == 0)
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect(),
    )
}

/// What a role-evidence check learned: the process is not the role, or
/// that could not be told. Only the
/// first may be treated as "the role is absent".
#[cfg(any(unix, windows))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EvidenceError {
    /// Positive evidence that the process is something else.
    NotThisRole(String),
    /// The evidence is missing or unreadable — nothing is known.
    Unknown(String),
}

#[cfg(any(unix, windows))]
impl EvidenceError {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn into_reason(self) -> String {
        match self {
            EvidenceError::NotThisRole(reason) | EvidenceError::Unknown(reason) => reason,
        }
    }
}

/// A file's identity on its filesystem: what `stat` reports for it
/// (`volume serial` and `file index` on Windows).
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    pub(in crate::runtime) device: u64,
    pub(in crate::runtime) inode: u64,
}

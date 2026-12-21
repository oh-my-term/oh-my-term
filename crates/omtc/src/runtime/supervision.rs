use super::*;

mod probe;
pub(crate) use probe::*;
mod policy;
pub(crate) use policy::*;
mod replacement;
pub(super) use replacement::*;
mod startup;
pub(crate) use startup::*;

/// Applies to startup and every reconnect of this transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderPolicy {
    /// An explicit command may recycle a verified holder that lost its listener.
    Ensure,
    /// Resume, autostart and keep-holder takeover must preserve live sessions.
    Preserve,
}

impl HolderPolicy {
    pub(crate) fn for_start(resumed: bool, keep_holder: bool) -> Self {
        if resumed || keep_holder {
            Self::Preserve
        } else {
            Self::Ensure
        }
    }
}

pub(crate) fn ensure_holder_with(policy: HolderPolicy) -> Result<(), String> {
    ensure_according_to(policy, production_holder_hooks())
}

pub(in crate::runtime) fn production_holder_hooks() -> HolderHooks {
    HolderHooks {
        spawn: Box::new(spawn_detached),
        sweep: Box::new(kill_orphan_holders),
        candidates: Box::new(holder_candidates),
        #[cfg(target_os = "linux")]
        terminate: Box::new(|pinned, pid| {
            holder_is_replaced_only_once_gone(
                pid,
                pinned.terminate(std::time::Duration::from_secs(5)),
            )
        }),
    }
}

pub(in crate::runtime) fn ensure_according_to(policy: HolderPolicy, hooks: HolderHooks) -> Result<(), String> {
    match policy {
        HolderPolicy::Ensure => ensure_holder_running_with(hooks),
        HolderPolicy::Preserve => ensure_holder_protected_with(hooks),
    }
}

pub(crate) fn ensure_holder_running_protected() -> Result<(), String> {
    ensure_according_to(HolderPolicy::Preserve, production_holder_hooks())
}

fn ensure_holder_protected_with(hooks: HolderHooks) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let HolderHooks { spawn, terminate: _, sweep: _, candidates } = hooks;
    #[cfg(not(target_os = "linux"))]
    let HolderHooks { spawn, sweep: _, candidates } = hooks;
    let exe = original_exe_path()?;
    start_holder_with_checked(&exe, spawn, HOLDER_START_TIMEOUT, Some(candidates)).map(|_| ())
}

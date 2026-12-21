//! omtc-launcher: the slot-bootstrap sequence `omtc start` runs on Windows.
//! It copies `omtc` to a single runnable slot (`omtc-run`), gates on a
//! live-worker PID file, and hands off to the worker binary. Library-only
//! since gitea#29 — there is no standalone omtc-launcher binary anymore; the
//! entry point is `omtc start` (see omtc/src/launcher_gate.rs).
//!
//! See: (archived specs, see git history)

pub mod lock;
pub mod log;
pub mod paths;
pub mod pidfile;
pub mod probe;
#[cfg(windows)]
pub mod scoped_spawn;
pub mod sequence;
pub mod slot;
pub mod spawn;

pub fn run(args: Vec<String>) -> i32 {
    sequence::run(args)
}

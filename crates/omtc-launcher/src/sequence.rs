use crate::{lock, log as launcher_log, pidfile, probe, slot, spawn};
use omt_common::paths;
use probe::{Liveness, ProcessProbe};
use std::io::Write;
use std::time::Duration;

pub const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Exit codes (stable — external tooling may key off these):
/// 0  : worker handed off (or already alive).
/// 1  : lock acquisition timed out.
/// 2  : ~/.omt/omtc missing.
/// 3  : copy failed.
/// 4  : spawn failed.
/// 5  : worker.pid names a live process whose image cannot be read — the
///      worker cannot be told from a stranger, so nothing was copied or
///      written (issue #16, codex round 11, finding 5).
/// Test seam: run the sequence against an explicit OMT_DIR. Since gitea#29
/// retired the standalone binary, the integration tests drive this library
/// in-process — callers must serialize tests that touch the process-wide
/// OMT_DIR env (same pattern as the paths.rs tests).
pub fn run_with_omt_dir(args: Vec<String>, omt_dir: &std::path::Path) -> i32 {
    std::env::set_var("OMT_DIR", omt_dir);
    run(args)
}

pub fn run(args: Vec<String>) -> i32 {
    let log_path = paths::autostart_log_path();
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut log = match launcher_log::open_truncate_if_large(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("launcher: open log failed: {e}");
            return 1;
        }
    };
    let _ = writeln!(log, "[launcher start] args={:?}", args);

    let pid_path = paths::worker_pid_path();
    let run_path = paths::omtc_run_path();
    match worker_state(&pid_path, &run_path, &probe::RealProbe) {
        WorkerState::Alive(pid) => {
            let _ = writeln!(log, "[launcher] worker already running pid={pid}; exiting");
            return 0;
        }
        WorkerState::Unknown(pid, why) => {
            let named = pid.map(|pid| format!("pid={pid}")).unwrap_or_else(|| "no pid".to_string());
            let _ = writeln!(
                log,
                "[launcher] worker state unknown {named}: {why}; nothing was copied or written"
            );
            return 5;
        }
        WorkerState::Absent => {}
    }

    let lock_path = paths::launcher_lock_path();
    let _lock = match lock::LauncherLock::try_acquire_with_timeout(&lock_path, LOCK_TIMEOUT) {
        Ok(l) => l,
        Err(e) => {
            match worker_state(&pid_path, &run_path, &probe::RealProbe) {
                WorkerState::Alive(pid) => {
                    let _ =
                        writeln!(log, "[launcher] worker already running pid={pid}; exiting");
                    return 0;
                }
                WorkerState::Unknown(pid, why) => {
                    let named = pid
                        .map(|pid| format!("pid={pid}"))
                        .unwrap_or_else(|| "no pid".to_string());
                    let _ = writeln!(
                        log,
                        "[launcher] worker state unknown {named}: {why}; nothing was copied \
                         or written"
                    );
                    return 5;
                }
                WorkerState::Absent => {}
            }
            let _ = writeln!(log, "[launcher] lock timeout: {e}");
            return 1;
        }
    };

    // Worker-alive gate (D11), re-read under the lock: a worker that came up
    // while this launcher waited is handed off to. An image that cannot be
    // read is no evidence of a stale record — nothing is copied over it
    // (issue #16, codex round 11, finding 5).
    match worker_state(&pid_path, &run_path, &probe::RealProbe) {
        WorkerState::Alive(pid) => {
            let _ = writeln!(log, "[launcher] worker already running pid={pid}; exiting");
            return 0;
        }
        WorkerState::Unknown(pid, why) => {
            let named = pid.map(|pid| format!("pid={pid}")).unwrap_or_else(|| "no pid".to_string());
            let _ = writeln!(
                log,
                "[launcher] worker state unknown {named}: {why}; nothing was copied or written"
            );
            return 5;
        }
        WorkerState::Absent => {}
    }

    let src = paths::omtc_path();
    if !src.exists() {
        let _ = writeln!(log, "[launcher] missing {}: exit 2", src.display());
        return 2;
    }

    let stale_path = paths::omtc_run_stale_path();
    let recovered = match slot::copy_with_recovery(&src, &run_path, &stale_path) {
        Ok(recovered) => recovered,
        Err(e) => {
            let _ = writeln!(log, "[launcher] copy failed: {e:?}");
            return 3;
        }
    };
    if recovered {
        let _ = writeln!(
            log,
            "[launcher] slot was locked by a live worker; moved aside to {}",
            stale_path.display()
        );
    }

    let launcher_pid = std::process::id();

    // Pre-write PID file with the launcher pid; on Unix exec() keeps the pid.
    // On Windows we overwrite with the child pid after CreateProcessW.
    if let Err(e) = pidfile::write_atomic(&pid_path, launcher_pid) {
        let _ = writeln!(log, "[launcher] pidfile write failed: {e:?}");
        return 4;
    }

    // Forward the argv we received (e.g. "start") verbatim to the slot binary.
    let forwarded_args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();

    match spawn::spawn_worker(&run_path, &forwarded_args, launcher_pid, &log_path) {
        Ok(spawn::SpawnOutcome::Replaced) => {
            // unreachable on unix — exec would have returned only on error.
            0
        }
        Ok(spawn::SpawnOutcome::SpawnedPid(pid)) => {
            if let Err(e) = pidfile::write_atomic(&pid_path, pid) {
                let _ = writeln!(log, "[launcher] post-spawn pidfile rewrite failed: {e:?}");
            }
            0
        }
        Err(e) => {
            let _ = writeln!(log, "[launcher] spawn failed: {e:?}");
            pidfile::delete_best_effort(&pid_path);
            let _ = std::fs::remove_file(&run_path);
            4
        }
    }
}

/// What `worker.pid` says about a worker of THIS slot (issue #16, codex
/// round 11, finding 5): the pid is alive and runs the slot's file, there
/// is no such worker (no record, a dead pid, or verifiably another
/// program's image), or that cannot be told — an alive pid whose image
/// cannot be read. The last one is not "absent": copying the slot and
/// overwriting its record would race whatever that process is.
#[derive(Debug)]
enum WorkerState {
    Alive(u32),
    Absent,
    /// The recorded pid, when one could be read; the reason nothing was
    /// copied or written.
    Unknown(Option<u32>, String),
}

/// What the image behind the recorded pid is, compared with the slot: the
/// two resolved names, or "cannot be told" (issue #16, codex round 12,
/// finding 5) — a path that cannot be resolved is no evidence of another
/// program.
#[derive(Debug, PartialEq, Eq)]
enum ImageRelation {
    Same,
    Different,
    Unknown(String),
}

fn image_relation(exe: &std::path::Path, run_path: &std::path::Path) -> ImageRelation {
    match (std::fs::canonicalize(exe), std::fs::canonicalize(run_path)) {
        (Ok(image), Ok(slot)) if image == slot => ImageRelation::Same,
        (Ok(_), Ok(_)) => ImageRelation::Different,
        (Err(error), _) => ImageRelation::Unknown(format!(
            "the image path behind the recorded pid cannot be resolved ({error})"
        )),
        (_, Err(error)) => ImageRelation::Unknown(format!(
            "the launcher slot {} cannot be resolved ({error})",
            run_path.display()
        )),
    }
}

/// What `worker.pid` says about a worker of THIS slot (issue #16, codex
/// round 11, finding 5; round 12, finding 5): the pid is alive and runs the
/// slot's file, there is no such worker (no record, a dead pid, or a
/// recorded pid that verifiably runs another program's image), or that
/// cannot be told — an unreadable or unparseable record, a liveness answer
/// that cannot be had, an image that cannot be read or resolved. The last
/// group is not "absent": copying the slot and overwriting its record would
/// race whatever that process is. Every step keeps its three states to the
/// end; the final judgment (under the lock, in `run`) consumes this same
/// classification.
fn worker_state<P: ProcessProbe>(
    pid_path: &std::path::Path,
    run_path: &std::path::Path,
    probe: &P,
) -> WorkerState {
    let pid = match pidfile::read_record(pid_path) {
        pidfile::PidFileReading::Missing => return WorkerState::Absent,
        pidfile::PidFileReading::Pid(pid) => pid,
        pidfile::PidFileReading::Unparseable => {
            return WorkerState::Unknown(
                None,
                format!("the worker record {} is there but names no process", pid_path.display()),
            )
        }
        pidfile::PidFileReading::Unreadable(why) => return WorkerState::Unknown(None, why),
    };
    match probe.liveness(pid) {
        Liveness::Dead => WorkerState::Absent,
        Liveness::Unknown(why) => WorkerState::Unknown(Some(pid), why),
        Liveness::Alive => match probe.exe_path(pid) {
            None => WorkerState::Unknown(
                Some(pid),
                "the image behind the recorded pid cannot be read".to_string(),
            ),
            Some(exe) => match image_relation(&exe, run_path) {
                ImageRelation::Same => WorkerState::Alive(pid),
                ImageRelation::Different => WorkerState::Absent,
                ImageRelation::Unknown(why) => WorkerState::Unknown(Some(pid), why),
            },
        },
    }
}

#[cfg(test)]
mod worker_state_tests {
    use super::{image_relation, worker_state, ImageRelation, WorkerState};
    use crate::probe::mock::MockProbe;
    use crate::probe::Liveness;

    fn world() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("worker.pid");
        let run_path = dir.path().join("omtc-run");
        std::fs::write(&run_path, b"slot").unwrap();
        std::fs::write(&pid_path, "4242\n").unwrap();
        (dir, pid_path, run_path)
    }

    #[test]
    fn every_step_keeps_its_unknown_apart_from_absent() {
        let (dir, pid_path, run_path) = world();

        // An alive pid whose image cannot be read.
        let probe = MockProbe {
            liveness: Liveness::Alive,
            exe: None,
        };
        match worker_state(&pid_path, &run_path, &probe) {
            WorkerState::Unknown(pid, why) => {
                assert_eq!(pid, Some(4242));
                assert!(why.contains("cannot be read"), "{why}");
            }
            other => panic!("a live pid with an unreadable image is unknown: {other:?}"),
        }

        // An alive pid whose image path cannot be resolved.
        let probe = MockProbe {
            liveness: Liveness::Alive,
            exe: Some(dir.path().join("gone")),
        };
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Unknown(Some(4242), _)
        ));

        // The liveness question itself cannot be answered.
        let probe = MockProbe {
            liveness: Liveness::Unknown("the process cannot be opened".into()),
            exe: None,
        };
        match worker_state(&pid_path, &run_path, &probe) {
            WorkerState::Unknown(pid, why) => {
                assert_eq!(pid, Some(4242));
                assert!(why.contains("cannot be opened"), "{why}");
            }
            other => panic!("an unknown liveness is not absent: {other:?}"),
        }

        // The record is there but cannot be read / does not parse.
        std::fs::remove_file(&pid_path).unwrap();
        std::fs::create_dir(&pid_path).unwrap();
        let probe = MockProbe {
            liveness: Liveness::Dead,
            exe: None,
        };
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Unknown(None, _)
        ));
        std::fs::remove_dir(&pid_path).unwrap();
        std::fs::write(&pid_path, "not a pid\n").unwrap();
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Unknown(None, _)
        ));

        // The record names the slot's live image.
        std::fs::write(&pid_path, "4242\n").unwrap();
        let probe = MockProbe {
            liveness: Liveness::Alive,
            exe: Some(run_path.clone()),
        };
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Alive(4242)
        ));

        // Alive, but verifiably another program.
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, b"other").unwrap();
        let probe = MockProbe {
            liveness: Liveness::Alive,
            exe: Some(elsewhere),
        };
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Absent
        ));

        // Dead, and no record at all.
        let probe = MockProbe {
            liveness: Liveness::Dead,
            exe: None,
        };
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Absent
        ));
        std::fs::remove_file(&pid_path).unwrap();
        assert!(matches!(
            worker_state(&pid_path, &run_path, &probe),
            WorkerState::Absent
        ));
    }

    #[test]
    fn an_image_that_cannot_be_resolved_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let slot = dir.path().join("omtc-run");
        std::fs::write(&slot, b"slot").unwrap();
        assert_eq!(
            image_relation(&slot, &slot),
            ImageRelation::Same,
            "the same resolved file"
        );
        let other = dir.path().join("other");
        std::fs::write(&other, b"other").unwrap();
        assert_eq!(image_relation(&other, &slot), ImageRelation::Different);
        assert!(matches!(
            image_relation(&dir.path().join("missing"), &slot),
            ImageRelation::Unknown(_)
        ));

        // The image resolves, but the SLOT does not (the Windows case where
        // `omtc-run.exe` is missing): the launcher cannot tell whether a
        // live recorded pid is its worker, so it must answer Unknown — the
        // run returns 5 and nothing is copied or written (issue #16, r16
        // review, finding 2). The same answer the restart's sweep now has
        // for that slot.
        let pid_path = dir.path().join("worker.pid");
        std::fs::write(&pid_path, "4242\n").unwrap();
        let probe = MockProbe {
            liveness: Liveness::Alive,
            exe: Some(other.clone()),
        };
        match worker_state(&pid_path, &dir.path().join("missing-slot"), &probe) {
            WorkerState::Unknown(Some(4242), why) => assert!(
                why.contains("launcher slot") && why.contains("cannot be resolved"),
                "{why}"
            ),
            other => panic!("an unresolvable slot is not an absent worker: {other:?}"),
        }
    }
}

// Regression: the orphan sweeps pgrepped by user and SIGKILLed every match
// regardless of $HOME, so a sandboxed `HOME=/tmp/... omtc start|stop` killed
// the real instance's pty-holder / transport (three incidents, 2026-09-02).
// The sweep must only reap processes from the current instance dir
// (OMT_DIR, else HOME/.omt), and must stay uid-restricted even when
// $USER is absent (cron).

/// Unique-per-run probe argv (`sleep 180.<pid>` — GNU sleep accepts float
/// durations), so the pattern can never match a probe left over from
/// another test process (or anything else).
fn probe_arg() -> String {
    format!("180.{}", std::process::id())
}

fn spawn_probe(envs: &[(&str, &str)]) -> std::process::Child {
    let mut cmd = std::process::Command::new("sleep");
    cmd.arg(probe_arg())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.spawn().expect("spawn sleep probe")
}

#[test]
#[cfg(target_os = "linux")]
fn instance_scope_of_self_matches_own_instance_dir() {
    // The expectation below is derived from the (process-global) env, and
    // the transport-slot claim tests transiently repoint HOME via
    // temp_env::with_var — hold the shared env lock so a parallel
    // mutation cannot make this sample disagree with the immutable
    // /proc/<pid>/environ snapshot the function under test reads.
    let _guard = super::TEST_ENV_LOCK.lock().unwrap();
    // Do NOT touch the process env (parallel tests read it); just derive
    // the expectation from whatever is set.
    match std::env::var("OMT_DIR") {
        Ok(dir) => assert_eq!(
            super::instance_scope_of(std::process::id()).as_deref(),
            Some(super::normalize_scope(&dir).as_str())
        ),
        Err(_) => {
            let home = std::env::var("HOME").unwrap();
            assert_eq!(
                super::instance_scope_of(std::process::id()).as_deref(),
                Some(format!("{home}/.omt").as_str())
            );
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn instance_scope_prefers_omt_dir_and_normalizes_trailing_slash() {
    assert_eq!(
        super::instance_scope_from(Some("/tmp/x/"), Some("/home/u")),
        Some("/tmp/x".to_string())
    );
    assert_eq!(
        super::instance_scope_from(None, Some("/home/u/")),
        Some("/home/u/.omt".to_string())
    );
    assert_eq!(super::instance_scope_from(None, None), None);
}

#[test]
#[cfg(target_os = "linux")]
fn sweep_spares_other_scope_and_reaps_same_scope() {
    // Same shared env lock as instance_scope_of_self_matches_own_instance_dir:
    // "own scope" here is derived from the global HOME, and the claim tests
    // transiently repoint it — hold the lock so the probe's HOME and the
    // sweep's own_scope are computed from the same (unmutated) value.
    let _guard = super::TEST_ENV_LOCK.lock().unwrap();
    // `OMT_DIR` outranks `HOME` when a scope is derived, and the probes
    // inherit it from this process: with one passed in by the shell
    // the "foreign by HOME" probe shares the
    // sweep's own scope and IS reaped. The scopes under test are the
    // HOME ones — so no `OMT_DIR` is in play here.
    temp_env::with_var("OMT_DIR", None::<&str>, || {
        let home = std::env::var("HOME").unwrap();
        // Foreign by HOME (the original incident: sandboxed HOME under /tmp).
        let mut foreign_home = spawn_probe(&[("HOME", "/tmp/omtc-home-scope-sandbox")]);
        // Foreign by OMT_DIR even though HOME matches (codex review finding).
        let mut foreign_omt =
            spawn_probe(&[("HOME", &home), ("OMT_DIR", "/tmp/omtc-omt-scope")]);
        // Same scope: must be reaped.
        let mut own = spawn_probe(&[("HOME", &home)]);
        std::thread::sleep(std::time::Duration::from_millis(400));

        let pattern = format!(r"sleep {}$", probe_arg().replace('.', r"\."));
        super::kill_orphan_processes(&pattern, None, "test-probe");

        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            foreign_home.try_wait().unwrap().is_none(),
            "a process from another $HOME must survive the orphan sweep"
        );
        assert!(
            foreign_omt.try_wait().unwrap().is_none(),
            "a process from another OMT_DIR must survive the orphan sweep"
        );
        assert!(
            own.try_wait().unwrap().is_some(),
            "an untracked process from our own instance dir must be reaped"
        );
        foreign_home.kill().ok();
        foreign_omt.kill().ok();
    });
}

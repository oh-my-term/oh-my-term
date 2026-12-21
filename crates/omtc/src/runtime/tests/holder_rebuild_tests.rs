use super::{
    HolderProbe, PreservedHolderRecord, SpawnHolder, TEST_ENV_LOCK, UnrecordedHolders,
    preserved_holder_record_state, probe_holder_with_retry, start_holder_from_with,
};
use omtc_lib::holder::holder_socket_path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn in_a_home<T>(run: impl FnOnce() -> T) -> T {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        run,
    )
}

#[test]
fn a_rebuild_starts_nothing_next_to_an_endpoint_that_does_not_answer() {
    in_a_home(|| {
        let _listener = std::os::unix::net::UnixListener::bind(holder_socket_path())
            .expect("an endpoint that never answers");
        let called = Arc::new(AtomicBool::new(false));
        let observed = called.clone();
        let spawn: SpawnHolder = Box::new(move |_, _| {
            observed.store(true, Ordering::Relaxed);
            Ok(4242)
        });
        let candidates = Box::new(|| UnrecordedHolders::None);
        let error = start_holder_from_with(
            std::path::Path::new("/nonexistent"),
            spawn,
            candidates,
        )
        .unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(!called.load(Ordering::Relaxed), "nothing was spawned next to it");
    });
}

#[test]
fn a_rebuild_starts_nothing_over_an_unrecorded_holder() {
    in_a_home(|| {
        let called = Arc::new(AtomicBool::new(false));
        let observed = called.clone();
        let spawn: SpawnHolder = Box::new(move |_, _| {
            observed.store(true, Ordering::Relaxed);
            Ok(4242)
        });
        let candidates = Box::new(|| UnrecordedHolders::Found(vec![4242]));
        let error = start_holder_from_with(
            std::path::Path::new("/nonexistent"),
            spawn,
            candidates,
        )
        .unwrap_err();
        assert!(
            error.contains("without a record"),
            "a holder without a record refuses the rebuild: {error}"
        );
        assert!(!called.load(Ordering::Relaxed), "nothing was spawned over it");

        // A record that names a live process which is not verifiably
        // this installation's holder is the same: left alone.
        std::fs::write(
            omtc_lib::holder::holder_pid_path(),
            std::process::id().to_string(),
        )
        .unwrap();
        assert!(matches!(
            preserved_holder_record_state(),
            PreservedHolderRecord::Names(pid, _) if pid == std::process::id()
        ));
        let called = Arc::new(AtomicBool::new(false));
        let observed = called.clone();
        let spawn: SpawnHolder = Box::new(move |_, _| {
            observed.store(true, Ordering::Relaxed);
            Ok(4242)
        });
        let candidates = Box::new(|| UnrecordedHolders::None);
        let error = start_holder_from_with(
            std::path::Path::new("/nonexistent"),
            spawn,
            candidates,
        )
        .unwrap_err();
        assert!(error.contains("cannot be verified"), "{error}");
        assert!(!called.load(Ordering::Relaxed), "nothing was spawned next to the record");
    });
}

/// The probe still answers "nothing listens" here — the checks above
/// are about what happens after it (guards the fixture itself).
#[test]
fn a_missing_endpoint_is_listener_gone() {
    in_a_home(|| {
        assert_eq!(
            probe_holder_with_retry(&holder_socket_path()),
            HolderProbe::ListenerGone
        );
    });
}

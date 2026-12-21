use std::sync::mpsc;
use std::thread;

#[test]
fn is_holder_running_rejects_thread_id_from_non_holder_process() {
    // Repoints HOME transiently — share the env lock so the orphan-sweep
    // readers (which derive their own instance scope from the ambient env)
    // cannot race this mutation.
    let _guard = super::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let omt_dir = temp.path().join(".omt");
    std::fs::create_dir_all(&omt_dir).unwrap();

    let (tx, rx) = mpsc::channel();
    let parked = thread::spawn(move || {
        let tid = unsafe { libc::syscall(libc::SYS_gettid) as u32 };
        tx.send(tid).unwrap();
        thread::park();
    });
    let tid = rx.recv().unwrap();

    temp_env::with_var("HOME", Some(temp.path()), || {
        std::fs::write(omt_dir.join("pty-holder.pid"), tid.to_string()).unwrap();
        assert_eq!(
            super::is_holder_running(),
            None,
            "a recycled thread id from another omtc subcommand must not count as a live holder"
        );
    });

    parked.thread().unpark();
    parked.join().unwrap();
}

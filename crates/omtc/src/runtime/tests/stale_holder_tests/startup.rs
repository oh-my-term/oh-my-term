#[cfg(target_os = "linux")]
use super::*;

#[cfg(target_os = "linux")]
#[test]
fn a_record_naming_a_live_foreign_process_is_kept_and_nothing_is_started() {
    // The entry reads HOME (the record's directory) and runs the orphan
    // sweep, which scopes by it — take the shared env lock.
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    // A live process that is no pty-holder: this one.
    std::fs::write(&record, std::process::id().to_string()).unwrap();
    age_record(&record);
    let before = std::fs::read_to_string(&record).unwrap();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let spawns = spawns::zero();
            let result = crate::runtime::ensure_holder_running_with(test_hooks(
                spawns::counting(spawns.clone()),
                Box::new(|_, _| {
                    panic!("a live foreign pid is not the installation's holder to end")
                })
            ));
            let err = result.expect_err("a live foreign pid is refused");
            assert_eq!(spawns.get(), 0, "no holder may be started over a live process");
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                before,
                "the record is untouched"
            );
            assert!(err.contains(&record.display().to_string()), "{err}");
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_record_naming_a_dead_process_still_starts_a_holder() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    // A process that existed and was reaped: its pid is certainly free.
    let mut gone = ParkedChild::spawn({
        let mut command = std::process::Command::new("sleep");
        command.arg("0");
        command
    });
    let gone_pid = gone.pid();
    gone.reap();
    assert_eq!(crate::runtime::process_liveness(gone_pid), crate::runtime::ProcessLiveness::Dead);
    std::fs::write(&record, gone_pid.to_string()).unwrap();
    age_record(&record);

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let result = crate::runtime::ensure_holder_running_with(test_hooks(
                Box::new(|exe, args| {
                    assert_eq!(
                        args,
                        ["omtc-holder"],
                        "the holder is started with its role as the only argument"
                    );
                    assert!(!exe.is_empty());
                    Err("started (not really)".to_string())
                }),
                Box::new(|_, _| {
                    panic!("a record naming a process that is gone ends nothing")
                })
            ));
            assert_eq!(result.unwrap_err(), "cannot start pty-holder: started (not really)");
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_listener_of_an_endpoint_is_read_from_the_kernel() {
    use crate::runtime::EndpointHolder::{Named, Silent, Unrecorded};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let sock = crate::runtime::holder::holder_socket_path();
            let record = crate::runtime::holder::holder_pid_path();
            assert_eq!(crate::runtime::endpoint_holder(), Silent, "nothing listens");
            assert!(crate::runtime::listening_socket_inodes(&sock).unwrap().is_empty());
            assert_eq!(
                crate::runtime::endpoint_holder_is(std::process::id()).unwrap_err(),
                format!(
                    "the holder record does not name pid {} (it names None)",
                    std::process::id()
                )
            );

            serve_lists_forever(std::os::unix::net::UnixListener::bind(&sock).unwrap());
            let inodes = crate::runtime::listening_socket_inodes(&sock).unwrap();
            assert_eq!(inodes.len(), 1, "exactly one socket is bound at the endpoint: {inodes:?}");
            assert_eq!(
                crate::runtime::process_holds_a_socket(std::process::id(), &inodes),
                Some(true),
                "THIS process holds the listening socket"
            );
            let mut plain = std::process::Command::new("sleep").arg("60").spawn().unwrap();
            assert_eq!(
                crate::runtime::process_holds_a_socket(plain.id(), &inodes),
                Some(false),
                "another process does not"
            );
            assert_eq!(crate::runtime::endpoint_is_held_by(std::process::id()), Ok(()));
            let other = crate::runtime::endpoint_is_held_by(plain.id()).unwrap_err();
            assert!(
                other.contains("answers the endpoint, not pid"),
                "the ANSWERING connection's peer is judged: {other}"
            );
            plain.kill().unwrap();
            let _ = plain.wait();
            assert!(
                crate::runtime::process_holds_a_socket(plain.id(), &inodes).is_none(),
                "a process whose sockets cannot be read is no answer either way"
            );

            // …and the record is read as it is, whatever it names.
            assert_eq!(crate::runtime::endpoint_holder(), Unrecorded, "answers, but no record");
            std::fs::write(&record, "not a pid").unwrap();
            assert_eq!(crate::runtime::endpoint_holder(), Unrecorded);
            std::fs::write(&record, std::process::id().to_string()).unwrap();
            assert_eq!(crate::runtime::endpoint_holder(), Named(std::process::id()));
            // Named is not "verified": this process is no pty-holder.
            let refused = crate::runtime::endpoint_holder_is(std::process::id()).unwrap_err();
            assert!(refused.contains("is not a live pty-holder"), "{refused}");

            std::fs::write(&record, format!("{}\n", 424242)).unwrap();
            assert_eq!(crate::runtime::endpoint_holder(), Named(424242), "a record naming anything is reported as naming it");
            let refused = crate::runtime::endpoint_holder_is(std::process::id()).unwrap_err();
            assert!(refused.contains("does not name pid"), "the record is read again on both sides: {refused}");

            let _ = std::fs::remove_file(&sock);
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert_eq!(crate::runtime::endpoint_holder(), Silent, "the endpoint gone is Silent, whatever the record says");
            let _ = std::fs::remove_file(&record);
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_started_from_a_given_binary_records_itself_before_it_answers() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            use crate::runtime::EndpointHolder::{Named, Unrecorded};
            use crate::runtime::HolderStart::{Answering, Started};

            let installed = temp.path().join("installed-omtc");
            let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let log = started.clone();
            // The stand-in for `omtc pty-holder`: writes its records
            // first, then binds and answers one `list` — the order the
            // real holder has.
            let spawn = move |exe: &str, args: &[&str]| {
                log.borrow_mut()
                    .push((exe.to_string(), args.iter().map(|a| a.to_string()).collect()));
                let pid = 4242u32;
                std::fs::write(crate::runtime::holder::holder_pid_path(), pid.to_string()).unwrap();
                std::fs::write(
                    crate::runtime::holder::holder_version_path(),
                    omt_common::version::HOLDER,
                )
                .unwrap();
                serve_lists_forever(std::os::unix::net::UnixListener::bind(
                    crate::runtime::holder::holder_socket_path(),
                )
                .unwrap());
                Ok(pid)
            };
            let spawn = Box::new(spawn) as crate::runtime::SpawnHolder;
            let start = crate::runtime::start_holder_with(
                &installed,
                spawn,
                std::time::Duration::from_secs(5),
            )
            .expect("the stand-in answers");
            assert_eq!(
                start,
                Started {
                    pid: 4242,
                    answering: Named(4242)
                },
                "a fresh installation: the pid this start started, answering, and the record naming it"
            );
            assert_eq!(
                crate::runtime::read_pid_file(&crate::runtime::holder::holder_pid_path()),
                Some(4242),
                "the record is the new holder's"
            );
            assert_eq!(
                started.borrow().as_slice(),
                [(
                    installed.to_string_lossy().to_string(),
                    vec!["omtc-holder".to_string()]
                )],
                "started from the binary that was given, as `omtc omtc-holder`"
            );
            let _ = std::fs::remove_file(crate::runtime::holder::holder_socket_path());

            // An endpoint that ANSWERS
            // is a holder already — nothing is started next to it,
            // whoever the record names (here: another pid, and this
            // process holds no seat, as a holder of a previous build
            // would not).
            std::fs::write(crate::runtime::holder::holder_pid_path(), "4242").unwrap();
            let listener = std::os::unix::net::UnixListener::bind(
                crate::runtime::holder::holder_socket_path(),
            )
            .unwrap();
            serve_lists_forever(listener);
            let spawns = std::rc::Rc::new(std::cell::Cell::new(0));
            let counted = spawns.clone();
            let start = crate::runtime::start_holder_with(
                std::path::Path::new("/nowhere/omtc"),
                Box::new(move |_, _| {
                    counted.set(counted.get() + 1);
                    Ok(555)
                }),
                std::time::Duration::from_secs(5),
            )
            .expect("the endpoint answers");
            assert_eq!(
                start,
                Answering(Named(4242)),
                "the holder that answers is passed on as what the endpoint and the record say together"
            );
            assert_eq!(spawns.get(), 0, "nothing was started next to it");
            let _ = std::fs::remove_file(crate::runtime::holder::holder_socket_path());

            // …with a record that names no pid (missing, or not a
            // number): said as what it is, and still nothing started.
            for record in [None, Some("not a pid"), Some("")] {
                match record {
                    Some(text) => {
                        std::fs::write(crate::runtime::holder::holder_pid_path(), text).unwrap()
                    }
                    None => {
                        let _ = std::fs::remove_file(crate::runtime::holder::holder_pid_path());
                    }
                }
                serve_lists_forever(std::os::unix::net::UnixListener::bind(
                    crate::runtime::holder::holder_socket_path(),
                )
                .unwrap());
                let start = crate::runtime::start_holder_with(
                    std::path::Path::new("/nowhere/omtc"),
                    Box::new(|_, _| panic!("nothing is started next to a holder that answers")),
                    std::time::Duration::from_secs(5),
                )
                .expect("the endpoint answers");
                assert_eq!(
                    start,
                    Answering(Unrecorded),
                    "record {record:?}: no pid is invented for who answers, and nothing is started"
                );
                let _ = std::fs::remove_file(crate::runtime::holder::holder_socket_path());
            }
            let _ = std::fs::remove_file(crate::runtime::holder::holder_pid_path());

            // Nothing answers and nobody holds the seat: a failure
            // after the wait, naming the child that was started.
            std::fs::write(crate::runtime::holder::holder_pid_path(), "77").unwrap();
            let err = crate::runtime::start_holder_with(
                std::path::Path::new("/nowhere/omtc"),
                Box::new(|_, _| Ok(77)),
                std::time::Duration::from_millis(300),
            )
            .expect_err("nothing listens");
            for part in ["did not appear", "0s", "pty-holder"] {
                assert!(err.contains(part), "{part:?} is missing from: {err}");
            }
            let _ = std::fs::remove_file(crate::runtime::holder::holder_pid_path());

            // A holder of this build
            // holds the seat and does not answer — starting, or wedged.
            // Nothing is started next to it, and the wait is bounded.
            let seat = crate::holder_seat::SeatLock::try_take().expect("the seat is free");
            let began = std::time::Instant::now();
            let err = crate::runtime::start_holder_with(
                std::path::Path::new("/nowhere/omtc"),
                Box::new(|_, _| panic!("nothing is started next to the seat's holder")),
                std::time::Duration::from_millis(300),
            )
            .expect_err("the seat is held and nothing answers");
            let waited = began.elapsed();
            assert!(
                waited >= std::time::Duration::from_millis(250)
                    && waited < std::time::Duration::from_secs(5),
                "bounded: {waited:?}"
            );
            for part in ["seat is held", "does not answer", "nothing was started"] {
                assert!(err.contains(part), "{part:?} is missing from: {err}");
            }
            drop(seat);
            let _ = std::fs::remove_file(crate::holder_seat::SeatLock::path());
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_start_that_keeps_the_holder_never_ends_it() {
    use std::cell::Cell;
    use std::rc::Rc;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let mut holder = fake_holder(temp.path());
    let pid = holder.pid();
    std::fs::write(&record, pid.to_string()).unwrap();
    age_record(&record);

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                temp.path(),
                &binary_of(pid),
            );
            assert_eq!(crate::runtime::holder_pid_identity(pid), Ours);
            assert_eq!(
                crate::runtime::probe_holder_with_retry(&crate::runtime::holder::holder_socket_path()),
                ListenerGone,
                "no endpoint under this HOME"
            );

            // The promise, with a holder that cannot be used: probed,
            // reported, left alone.
            let spawns = spawns::zero();
            let (sweeps, endings) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (counted_sweeps, counted_endings) = (sweeps.clone(), endings.clone());
            let result = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                counted_hooks(
                    spawns::counting(spawns.clone()),
                    Box::new(move |_, _| {
                        counted_endings.set(counted_endings.get() + 1);
                        panic!("a start that keeps the holder ends nothing")
                    }),
                    counted_sweeps,
                    Rc::default(),
                    Box::new(Vec::new),
                ),
            );
            let err = result.expect_err("the endpoint cannot be reused");
            for part in [
                format!("pid {pid}"),
                "left running".to_string(),
                "nothing was started".to_string(),
                "omtc restart".to_string(),
            ] {
                assert!(err.contains(&part), "{part:?} is missing from: {err}");
            }
            // The sweep is an effect like the
            // other two, and the promise keeps it at zero as well.
            assert_eq!(spawns.get(), 0, "nothing is started next to it");
            assert_eq!(endings.get(), 0, "nothing is ended");
            assert_eq!(sweeps.get(), 0, "no orphan sweep under a promise to keep the holder");
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                pid.to_string(),
                "the record is kept"
            );
            assert_eq!(
                holder.child.try_wait().unwrap(),
                None,
                "the holder was not touched"
            );

            // The same hooks through the ordinary start: that one DOES go
            // through the termination (stood in for here) — keeping the
            // promise is what the policy above is for. It sweeps first,
            // as it always did.
            let endings = Rc::new(Cell::new(0));
            let sweeps = Rc::new(Cell::new(0));
            let (counted, counted_sweeps) = (endings.clone(), sweeps.clone());
            let result = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Ensure,
                counted_hooks(
                    Box::new(|_, _| Err("started (not really)".to_string())),
                    Box::new(move |_pinned, ended| {
                        counted.set(counted.get() + 1);
                        assert_eq!(ended, pid);
                        Err("stood in for: did not end".to_string())
                    }),
                    counted_sweeps,
                    Rc::default(),
                    Box::new(Vec::new),
                ),
            );
            assert!(result.is_err());
            assert_eq!(
                endings.get(),
                1,
                "the ordinary start recycles this holder; the preserving one never does"
            );
            assert_eq!(sweeps.get(), 1, "the ordinary start sweeps orphans; the preserving one never does");

            // …and with a holder that answers, the promise is simply
            // kept: reused, nothing started.
            // A holder answers EVERY probe, as a real one does (the
            // endpoint's record is read between two of them).
            serve_lists_forever(
                std::os::unix::net::UnixListener::bind(crate::runtime::holder::holder_socket_path())
                    .unwrap(),
            );
            let spawns = spawns::zero();
            let result = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                test_hooks(
                    spawns::counting(spawns.clone()),
                    Box::new(|_, _| {
                        panic!("an answering holder is reused, never ended")
                    })
                ),
            );
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(spawns.get(), 0, "the answering holder is reused");
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                pid.to_string()
            );
        },
    );
}

/// The promise does not depend on the
/// record. The upgrade saw a live old holder and promised to keep it;
/// before the takeover's worker gets to it (or on a reconnect) the pid
/// record is gone, unreadable, or names something else —
/// `is_holder_running` then answers "no holder", and the preserving
/// start used to fall through to the ORDINARY ensure, whose first step
/// is the orphan sweep: every holder-shaped process of this instance
/// without a record was SIGKILLed, the kept holder and its sessions
/// with it, bypassing the counted termination. Under the promise there
/// is now no path to either: 0 sweeps, 0 terminations, 0 starts, the
/// stand-in alive, whatever the record looks like.
#[cfg(target_os = "linux")]
#[test]
fn a_start_that_keeps_the_holder_never_sweeps_when_the_record_is_gone() {
    use std::cell::Cell;
    use std::rc::Rc;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let mut holder = fake_holder(temp.path());
    let pid = holder.pid();
    std::fs::write(&record, pid.to_string()).unwrap();
    age_record(&record);

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                temp.path(),
                &binary_of(pid),
            );
            assert_eq!(crate::runtime::holder_pid_identity(pid), Ours, "the stand-in is verifiably ours");

            // The effects of one start, counted: nothing may happen but
            // the listing, and whatever starts/ends/sweeps panics.
            let effects = |label: &'static str| {
                let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
                let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
                let hooks = counted_hooks(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        panic!("{label}: a start under the promise started a holder")
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("{label}: a start under the promise ended a holder")
                    }),
                    w,
                    Rc::default(),
                    Box::new(move || vec![pid]),
                );
                (hooks, spawns, endings, sweeps)
            };

            // 1. The record is gone, the holder is alive without it.
            std::fs::remove_file(&record).unwrap();
            assert_eq!(crate::runtime::is_holder_running(), None, "no record: no holder, to the record test");
            let (hooks, spawns, endings, sweeps) = effects("record gone");
            let err = crate::runtime::ensure_according_to(crate::runtime::HolderPolicy::Preserve, hooks)
                .expect_err("a holder may still be running without its record");
            for part in ["holder-shaped process(es)", "without a record", "nothing was started", "omtc restart"] {
                assert!(err.contains(part), "{part:?} is missing from: {err}");
            }
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0), "record gone");

            // 2. The record is there and cannot be read as a pid.
            std::fs::write(&record, "not a pid\n").unwrap();
            assert_eq!(crate::runtime::is_holder_running(), None);
            let (hooks, spawns, endings, sweeps) = effects("record unreadable");
            let err = crate::runtime::ensure_according_to(crate::runtime::HolderPolicy::Preserve, hooks)
                .expect_err("an unreadable record names nothing that could be judged gone");
            for part in ["holder record", "names no process", "Nothing was started", "omtc restart"] {
                assert!(err.contains(part), "{part:?} is missing from: {err}");
            }
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0), "record unreadable");
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                "not a pid\n",
                "the unreadable record is kept, not cleared"
            );

            // 3. The record names a LIVE process that is not the holder
            // (recycled pid, or somebody else's program): kept as it is.
            std::fs::write(&record, std::process::id().to_string()).unwrap();
            let (hooks, spawns, endings, sweeps) = effects("record names a live foreign process");
            let err = crate::runtime::ensure_according_to(crate::runtime::HolderPolicy::Preserve, hooks)
                .expect_err("a live process the record names may still own sessions");
            for part in ["cannot be verified to be the pty-holder", "nothing was started"] {
                assert!(err.contains(part), "{part:?} is missing from: {err}");
            }
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0), "live foreign");

            // 4. The record names the holder itself (restored), alive,
            // endpoint gone — the round-6 case, same count.
            std::fs::write(&record, pid.to_string()).unwrap();
            age_record(&record);
            let (hooks, spawns, endings, sweeps) = effects("record names the holder");
            let err = crate::runtime::ensure_according_to(crate::runtime::HolderPolicy::Preserve, hooks)
                .expect_err("the holder is alive without an endpoint");
            assert!(err.contains(&format!("pid {pid}")) && err.contains("left running"), "{err}");
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0), "record names the holder");

            // …while the ordinary start, same state, sweeps AND ends.
            let endings = Rc::new(Cell::new(0));
            let sweeps = Rc::new(Cell::new(0));
            let (counted, counted_sweeps) = (endings.clone(), sweeps.clone());
            crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Ensure,
                counted_hooks(
                    Box::new(|_, _| Err("started (not really)".to_string())),
                    Box::new(move |_, _| {
                        counted.set(counted.get() + 1);
                        Err("stood in for".to_string())
                    }),
                    counted_sweeps,
                    Rc::default(),
                    Box::new(move || vec![pid]),
                ),
            )
            .expect_err("the ordinary start refuses here too (stood-in ending)");
            assert_eq!((endings.get(), sweeps.get()), (1, 1), "the ordinary start sweeps and ends");

            // The stand-in survived all of it.
            assert_eq!(holder.child.try_wait().unwrap(), None, "the holder was not touched");
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                pid.to_string(),
                "the record is kept"
            );

            // 5. The retry after a disconnect: the transport's reconnect
            // goes through the same entry again; the holder answers
            // now — reused, still nothing swept, ended or started.
            // A holder answers EVERY probe, as a real one does (the
            // endpoint's record is read between two of them).
            serve_lists_forever(
                std::os::unix::net::UnixListener::bind(crate::runtime::holder::holder_socket_path())
                    .unwrap(),
            );
            let (hooks, spawns, endings, sweeps) = effects("reconnect");
            let result = crate::runtime::ensure_according_to(crate::runtime::HolderPolicy::Preserve, hooks);
            assert!(result.is_ok(), "the answering holder is reused: {result:?}");
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0), "reconnect");
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_start_that_keeps_the_holder_reuses_one_that_answers_without_a_record() {
    use std::cell::Cell;
    use std::rc::Rc;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let mut holder = fake_holder(temp.path());
    let pid = holder.pid();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // No record at all, and an endpoint that answers.
            assert!(!record.exists());
            assert_eq!(crate::runtime::is_holder_running(), None);
            // A holder answers EVERY probe, as a real one does (the
            // endpoint's record is read between two of them).
            serve_lists_forever(
                std::os::unix::net::UnixListener::bind(crate::runtime::holder::holder_socket_path())
                    .unwrap(),
            );
            let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
            let result = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                counted_hooks(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        panic!("an answering holder is reused, never replaced")
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("an answering holder is reused, never ended")
                    }),
                    w.clone(),
                    Rc::default(),
                    Box::new(move || vec![pid]),
                ),
            );
            assert!(result.is_ok(), "{result:?}");
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0));

            // The ordinary start on the same state does not even ask the
            // endpoint: no record, so it sweeps (the sweep would kill the
            // unrecorded stand-in in production) and starts a holder.
            let spawns = spawns::zero();
            let endings = Rc::new(Cell::new(0));
            let sweeps = Rc::new(Cell::new(0));
            let (counted, counted_sweeps) = (endings.clone(), sweeps.clone());
            let result = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Ensure,
                counted_hooks(
                    spawns::counting(spawns.clone()),
                    Box::new(move |_, _| {
                        counted.set(counted.get() + 1);
                        Err("stood in for".to_string())
                    }),
                    counted_sweeps,
                    Rc::default(),
                    Box::new(move || vec![pid]),
                ),
            );
            assert!(result.is_ok(), "the endpoint that answers is used: {result:?}");
            assert_eq!(
                (spawns.get(), endings.get(), sweeps.get()),
                (0, 0, 1),
                "the ordinary start sweeps first, and then uses the holder the endpoint \
                 answers with — the seat's answer is the endpoint, not the record"
            );
            assert_eq!(holder.child.try_wait().unwrap(), None);
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_start_that_keeps_the_holder_replaces_one_that_is_certainly_gone() {
    use std::cell::Cell;
    use std::rc::Rc;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // No record, no holder-shaped process: the replacement starts.
            let (spawns, endings, sweeps, listings) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (s, e, w, l) = (spawns.clone(), endings.clone(), sweeps.clone(), listings.clone());
            let err = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                counted_hooks(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        Err("started (not really)".to_string())
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("nothing was ended")
                    }),
                    w,
                    l,
                    Box::new(Vec::new),
                ),
            )
            .expect_err("the start is stood in for");
            assert_eq!(err, "cannot start pty-holder: started (not really)");
            assert_eq!((spawns.get(), endings.get(), sweeps.get(), listings.get()), (1, 0, 0, 1), "no record, no candidates");

            // A record naming a process that is certainly gone: same.
            std::fs::write(&record, "2147483646").unwrap();
            assert_eq!(crate::runtime::process_liveness(2147483646), crate::runtime::ProcessLiveness::Dead);
            let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
            let err = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                counted_hooks(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        Err("started (not really)".to_string())
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("nothing was ended")
                    }),
                    w,
                    Rc::default(),
                    Box::new(Vec::new),
                ),
            )
            .expect_err("the start is stood in for");
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (1, 0, 0), "a record naming a process that is gone is no holder");
            drop(err);

            // …but with a holder-shaped process still around, one that
            // the record does not name: nothing is started over it.
            let mut leftover = fake_holder(temp.path());
            let leftover_pid = leftover.pid();
            let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
            let err = crate::runtime::ensure_according_to(
                crate::runtime::HolderPolicy::Preserve,
                counted_hooks(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        Err("started (not really)".to_string())
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("nothing was ended")
                    }),
                    w,
                    Rc::default(),
                    Box::new(move || vec![leftover_pid]),
                ),
            )
            .expect_err("a holder-shaped process is still running");
            assert!(err.contains(&format!("(pid {leftover_pid})")) && err.contains("nothing was started"), "{err}");
            assert_eq!((spawns.get(), endings.get(), sweeps.get()), (0, 0, 0));
            assert_eq!(leftover.child.try_wait().unwrap(), None);

            // The listing is the real one: it names the stand-in of
            // THIS instance (HOME = the test's), and nobody else's.
            match crate::runtime::holder_candidates() {
                crate::runtime::UnrecordedHolders::Found(listed) => assert!(
                    listed.contains(&leftover_pid),
                    "this instance's holder-shaped process is listed: {listed:?}"
                ),
                other => panic!("the real listing found this instance's unrecorded stand-in, got {other:?}"),
            }
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_recovery_keeps_every_live_holder_whatever_the_records_say() {
    use crate::cmd_lifecycle::StartDecision::{
        AlreadyRunning, LeftAlone, RunForeground, TakeoverRunning,
    };
    use crate::cmd_lifecycle::start_decision;
    use crate::runtime::HolderPolicy::{Ensure, Preserve};
    use crate::runtime::HolderStanding::{Absent, Current, Kept, Unverified};
    use crate::runtime::HolderRecord::{Gone, Holder, Other, Unreadable};
    use crate::runtime::UnrecordedHolders::{Found, None as ListedNone, NotListable, Unknown};
    use std::cell::Cell;
    use std::rc::Rc;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    let version = temp.path().join(".omt").join("pty-holder.version");
    let transport_record = temp.path().join(".omt").join("terminal.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // This installation's pty-holder, verifiably ours, with no
            // endpoint — the holder an upgrade kept.
            let mut holder = fake_holder(temp.path());
            let pid = holder.pid();
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                temp.path(),
                &binary_of(pid),
            );
            assert_eq!(crate::runtime::holder_pid_identity(pid), Ours);
            assert_eq!(
                crate::runtime::probe_holder_with_retry(&crate::runtime::holder::holder_socket_path()),
                ListenerGone,
                "no endpoint under this HOME"
            );
            assert!(
                !transport_record.exists(),
                "no transport runs in this HOME (its record is not there)"
            );
            // One start's effects, counted; whatever starts or ends panics.
            let keeping = |label: &'static str, may_start: bool, listing: Box<dyn FnOnce() -> crate::runtime::UnrecordedHolders>| {
                let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
                let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
                let hooks = counted_hooks_with_listing(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        if may_start {
                            Err(format!("{label}: started (not really)"))
                        } else {
                            panic!("{label}: a start that keeps the holder started one")
                        }
                    }),
                    Box::new(move |_, _| {
                        e.set(e.get() + 1);
                        panic!("{label}: a start that keeps the holder ended one")
                    }),
                    w,
                    Rc::default(),
                    listing,
                );
                (hooks, [spawns, endings, sweeps])
            };
            // (spawns, endings, sweeps) once the hooks were consumed.
            let got = |counts: &[Rc<Cell<usize>>; 3]| {
                let [spawns, endings, sweeps] = counts.each_ref().map(|count| count.get());
                (spawns, endings, sweeps)
            };
            let ordinary = |label: &'static str| {
                // The ordinary start, stood in for: it sweeps, and it
                // goes through the termination when the record names
                // the holder — what the recovery used to do.
                let (spawns, endings, sweeps) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
                let (s, e, w) = (spawns.clone(), endings.clone(), sweeps.clone());
                let hooks = counted_hooks_with_listing(
                    Box::new(move |_, _| {
                        s.set(s.get() + 1);
                        Err(format!("{label}: started (not really)"))
                    }),
                    Box::new(move |_, ended| {
                        e.set(e.get() + 1);
                        assert_eq!(ended, pid, "{label}: the ordinary start ends the holder the record names");
                        Err(format!("{label}: stood in for, did not end"))
                    }),
                    w,
                    Rc::default(),
                    Box::new(move || Found(vec![pid])),
                );
                let _ = crate::runtime::ensure_according_to(Ensure, hooks);
                got(&[spawns, endings, sweeps])
            };

            // 1. The record is intact and names the holder: this
            //    build's own (Current) or the previous line it keeps
            //    (Kept). Its endpoint is gone. One minute after the
            //    upgrade the transport's stamp is still the previous
            //    omtc's, or the holder does not answer: the recovery
            //    takes the transport over — and keeps the holder.
            for (label, recorded, standing) in [
                ("Current", omt_common::version::HOLDER, Current),
                ("Kept", "1.9.11", Kept),
            ] {
                std::fs::write(&record, pid.to_string()).unwrap();
                age_record(&record);
                std::fs::write(&version, recorded).unwrap();
                assert_eq!(crate::runtime::holder_record(), Holder(pid), "{label}");
                assert_eq!(crate::runtime::running_holder_standing(), standing, "{label}: from the records");
                // …the decision, with no transport and with one that is
                // not healthy in either way. All keep the holder.
                assert_eq!(start_decision(None, false, false, standing), RunForeground, "{label}: nothing runs");
                assert_eq!(start_decision(Some(7), true, true, standing), AlreadyRunning(7), "{label}: healthy");
                assert_eq!(start_decision(Some(7), true, false, standing), TakeoverRunning(7), "{label}: stale stamp");
                assert_eq!(start_decision(Some(7), false, true, standing), TakeoverRunning(7), "{label}: endpoint gone");
                assert_eq!(start_decision(Some(7), false, false, standing), TakeoverRunning(7), "{label}: both");
                // …and what the transport those start does: nothing.
                let (hooks, counts) = keeping(label, false, Box::new(|| ListedNone));
                let err = crate::runtime::ensure_according_to(Preserve, hooks)
                    .expect_err("the endpoint cannot be reused");
                for part in [format!("pid {pid}"), "left running".to_string(), "nothing was started".to_string(), "omtc restart".to_string()] {
                    assert!(err.contains(&part), "{label}: {part:?} is missing from: {err}");
                }
                assert_eq!(got(&counts), (0, 0, 0), "{label}: a start that keeps the holder");
                // The ordinary start on the very same state — the one
                // the Current holder used to get on the next minute:
                // it sweeps, and it ends the holder that lost its
                // listener, sessions and all.
                assert_eq!(ordinary(label), (0, 1, 1), "{label}: the ordinary start sweeps and ends");
                assert_eq!(holder.child.try_wait().unwrap(), None, "{label}: the stand-in survived (the ending was stood in for)");
            }

            // 2. The kept holder's record is GONE (the Keep worker
            //    failed, the record was lost): the records now say
            //    `Absent` — honestly, they name no holder — and the
            //    start is the keeping one all the same. The REAL
            //    listing finds the stand-in: nothing is started over it.
            std::fs::remove_file(&record).unwrap();
            assert_eq!(crate::runtime::holder_record(), Gone(None));
            assert_eq!(crate::runtime::running_holder_standing(), Absent, "no record names a holder");
            assert_eq!(start_decision(None, false, false, Absent), RunForeground);
            assert_eq!(start_decision(Some(7), false, false, Absent), TakeoverRunning(7));
            let (hooks, counts) = keeping("record gone", false, Box::new(crate::runtime::holder_candidates));
            let err = crate::runtime::ensure_according_to(Preserve, hooks)
                .expect_err("a holder is still running without its record");
            for part in ["holder-shaped process(es)", "without a record", "nothing was started", "omtc restart"] {
                assert!(err.contains(part), "record gone: {part:?} is missing from: {err}");
            }
            assert!(err.contains(&format!("pid {pid}")), "the real listing names the stand-in: {err}");
            assert_eq!(got(&counts), (0, 0, 0), "record gone");
            // The ordinary start, same state: sweeps (the sweep kills
            // every unrecorded holder-shaped process of the instance in
            // production), then starts a holder next to it.
            assert_eq!(ordinary("record gone"), (1, 0, 1), "record gone: the ordinary start sweeps and starts over it");

            // 3. The record is there and is not a pid: evidence
            //    missing — not "no holder", and not a transport taken
            //    over for a holder this build cannot tell about.
            std::fs::write(&record, "not a pid\n").unwrap();
            assert_eq!(crate::runtime::holder_record(), Unreadable("names no process"));
            assert_eq!(crate::runtime::running_holder_standing(), Unverified);
            assert_eq!(start_decision(Some(7), true, false, Unverified), LeftAlone(7), "the transport is left alone");
            assert_eq!(start_decision(None, false, false, Unverified), RunForeground);
            let (hooks, counts) = keeping("record unreadable", false, Box::new(|| ListedNone));
            let err = crate::runtime::ensure_according_to(Preserve, hooks)
                .expect_err("an unreadable record names nothing that could be judged gone");
            for part in ["holder record", "names no process", "Nothing was started", "omtc restart"] {
                assert!(err.contains(part), "record unreadable: {part:?} is missing from: {err}");
            }
            assert_eq!(got(&counts), (0, 0, 0), "record unreadable");
            assert_eq!(std::fs::read_to_string(&record).unwrap(), "not a pid\n", "the unreadable record is kept, not cleared");
            // …and one that is there and cannot be read at all (running
            // as root this cannot be arranged — then it reads).
            std::fs::write(&record, pid.to_string()).unwrap();
            let mode = |mode| {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = std::fs::metadata(&record).unwrap().permissions();
                permissions.set_mode(mode);
                std::fs::set_permissions(&record, permissions).unwrap();
            };
            mode(0o000);
            if std::fs::read_to_string(&record).is_err() {
                assert_eq!(crate::runtime::holder_record(), Unreadable("cannot be read"));
                assert_eq!(crate::runtime::running_holder_standing(), Unverified, "a record that cannot be read is no evidence of no holder");
                let (hooks, counts) = keeping("record unreadable (permissions)", false, Box::new(|| ListedNone));
                let err = crate::runtime::ensure_according_to(Preserve, hooks)
                    .expect_err("a record that cannot be read names nothing");
                assert!(err.contains("cannot be read") && err.contains("Nothing was started"), "{err}");
                assert_eq!(got(&counts), (0, 0, 0), "record unreadable (permissions)");
            }
            mode(0o644);

            // 4. The record names a LIVE process that is verifiably not
            //    the holder — this test's own process (a recycled
            //    number). No holder is behind such a record… and the
            //    start that keeps the holder still sweeps nothing and
            //    starts nothing over a live process the record names.
            std::fs::write(&record, std::process::id().to_string()).unwrap();
            age_record(&record);
            assert_eq!(crate::runtime::holder_record(), Other(std::process::id(), "is alive but cannot be verified to be the pty-holder"));
            assert_eq!(crate::runtime::running_holder_standing(), Absent, "a stale record's recycled number names no holder");
            let (hooks, counts) = keeping("record names a live foreign process", false, Box::new(|| ListedNone));
            let err = crate::runtime::ensure_according_to(Preserve, hooks)
                .expect_err("a live process the record names may still own sessions");
            for part in ["cannot be verified to be the pty-holder", "nothing was started"] {
                assert!(err.contains(part), "live foreign: {part:?} is missing from: {err}");
            }
            assert_eq!(got(&counts), (0, 0, 0), "live foreign");

            // 5. The record names a process that is certainly gone:
            //    what may be started now depends on the LISTING.
            std::fs::write(&record, "2147483646").unwrap();
            assert_eq!(crate::runtime::holder_record(), Gone(Some(2147483646)), "certainly gone");
            // …a listing that could not be made is evidence missing:
            // nothing is started on it (codex round 8, P1 — it used to
            // read as "none", and a replacement went in next to a
            // holder that may still own sessions).
            let (hooks, counts) = keeping("listing failed", false, Box::new(|| Unknown("pgrep is not installed".to_string())));
            let err = crate::runtime::ensure_according_to(Preserve, hooks)
                .expect_err("a listing that could not be made is not a listing that found none");
            for part in ["could not be told (pgrep is not installed)", "Nothing was swept, ended or started", "omtc status", "omtc restart"] {
                assert!(err.contains(part), "listing failed: {part:?} is missing from: {err}");
            }
            assert_eq!(got(&counts), (0, 0, 0), "listing failed");
            // …a listing that FOUND an unrecorded one: nothing either.
            let (hooks, counts) = keeping("listing found one", false, Box::new(move || Found(vec![pid])));
            assert!(crate::runtime::ensure_according_to(Preserve, hooks).is_err());
            assert_eq!(got(&counts), (0, 0, 0), "listing found one");
            // …looked, and none: the replacement starts, nothing is swept.
            let (hooks, counts) = keeping("certainly gone", true, Box::new(|| ListedNone));
            let err = crate::runtime::ensure_according_to(Preserve, hooks).expect_err("the start is stood in for");
            assert_eq!(err, "cannot start pty-holder: certainly gone: started (not really)");
            assert_eq!(got(&counts), (1, 0, 0), "certainly gone: started, nothing swept");
            // …a platform with no listing at all goes by the record
            // alone (the documented remainder of this build there).
            let (hooks, counts) = keeping("not listable", true, Box::new(|| NotListable));
            assert!(crate::runtime::ensure_according_to(Preserve, hooks).is_err());
            assert_eq!(got(&counts), (1, 0, 0), "not listable: the record alone");

            // The stand-in survived all of it.
            assert_eq!(holder.child.try_wait().unwrap(), None, "the holder was not touched");
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn unrecorded_holders_are_recognized_by_their_record_directory() {
    use crate::runtime::UnrecordedHolders::{Found, None as ListedNone};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // Nobody's holder runs here yet.
            assert_eq!(crate::runtime::holder_candidates(), ListedNone, "no holder-shaped process of this HOME");

            // 1. This HOME's holder, started by an omtc that ran with
            //    an OMT_DIR of its own: this instance's.
            let mine = fake_holder_in(temp.path(), &[("OMT_DIR", "/nonexistent/omt-dir-of-the-starter")]);
            let mine_pid = mine.pid();
            match crate::runtime::holder_candidates() {
                Found(listed) => assert_eq!(listed, vec![mine_pid], "this instance's holder, whatever OMT_DIR it was started with"),
                other => panic!("this instance's unrecorded holder is listed, got {other:?}"),
            }
            // …seen from an omtc that runs with ANOTHER OMT_DIR: the
            // same instance (same HOME), the same answer.
            temp_env::with_var("OMT_DIR", Some("/nonexistent/omt-dir-of-this-omtc"), || {
                match crate::runtime::holder_candidates() {
                    Found(listed) => assert!(listed.contains(&mine_pid), "still this instance's: {listed:?}"),
                    other => panic!("got {other:?}"),
                }
            });

            // 2. A holder under ANOTHER HOME, started with the very
            //    OMT_DIR this process runs with: another
            //    installation's — not listed here.
            let other_home = temp.path().join("another-home");
            std::fs::create_dir_all(&other_home).unwrap();
            let theirs = fake_holder_in(
                &other_home,
                &[("OMT_DIR", "/nonexistent/omt-dir-shared")],
            );
            let _theirs_pid = theirs.pid();
            temp_env::with_var("OMT_DIR", Some("/nonexistent/omt-dir-shared"), || {
                match crate::runtime::holder_candidates() {
                    Found(listed) => assert!(!listed.contains(&_theirs_pid), "another HOME's holder is not this instance's unrecorded holder: {listed:?}"),
                    other => panic!("got {other:?}"),
                }
            });
            // …and from this process's own OMT_DIR-less view, exactly
            // this instance's holder and nobody else's.
            assert_eq!(crate::runtime::holder_candidates(), Found(vec![mine_pid]));
        },
    );
}

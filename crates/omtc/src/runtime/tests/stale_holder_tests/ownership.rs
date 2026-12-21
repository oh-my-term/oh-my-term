#[cfg(target_os = "linux")]
use super::*;

#[cfg(target_os = "linux")]
#[test]
fn a_relative_candidate_directory_is_unknown_not_a_verdict() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let why = crate::runtime::record_directory_verdict(
                std::process::id(),
                crate::runtime::Role::Holder,
                Some(std::path::PathBuf::from(".omt")),
            )
            .expect_err("a relative name anchors nothing");
            assert!(
                matches!(&why, crate::runtime::EvidenceError::Unknown(reason) if reason.contains("not an absolute path")),
                "{why:?}"
            );
        },
    );
}

#[test]
fn the_root_directory_is_not_normalized_away() {
    assert_eq!(crate::runtime::normalize_scope("/"), "/");
    assert_eq!(crate::runtime::normalize_scope("///"), "/");
    assert_eq!(crate::runtime::normalize_scope("/tmp/x/"), "/tmp/x");
    assert_eq!(crate::runtime::normalize_scope("/tmp/x"), "/tmp/x");
    assert_eq!(crate::runtime::normalize_scope(""), "");
}

#[cfg(target_os = "linux")]
#[test]
fn the_root_directory_is_a_legitimate_record_directory() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    temp_env::with_var("OMT_DIR", Some("/"), || {
        let verdict = crate::runtime::record_directory_verdict(
            std::process::id(),
            crate::runtime::Role::SlotWorker,
            Some(std::path::PathBuf::from("/")),
        );
        assert!(verdict.is_ok(), "the root is a directory like any other: {verdict:?}");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn the_same_directory_under_another_name_is_one_directory() {
    use crate::runtime::DirectoryCompare::{Different, Same};
    let temp = tempfile::TempDir::new().unwrap();
    let real = temp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let alias = temp.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let other = temp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let trailing = std::path::PathBuf::from(format!("{}/", real.display()));
    assert_eq!(crate::runtime::same_directory(&real, &alias), Same, "through a symlink to it");
    assert_eq!(crate::runtime::same_directory(&alias, &real), Same, "either way round");
    assert_eq!(crate::runtime::same_directory(&real, &trailing), Same, "with a trailing slash");
    assert_eq!(crate::runtime::same_directory(&real, &other), Different, "another directory");
    // Nothing at either name: neither is a directory that is there, and
    // two absent names prove nothing (issue #16, codex round 10: the
    // identity is what the file system reports, never the text). Two
    // MISSING directories are UNKNOWN, not "different" (r20 review,
    // finding 2): a directory moved away is not another installation.
    let gone = temp.path().join("gone");
    assert!(matches!(
        crate::runtime::same_directory(&gone, &gone),
        crate::runtime::DirectoryCompare::Untellable(_)
    ));
    assert_eq!(crate::runtime::same_directory(&gone, &other), Different);
    // One exists and the other does not: two directories.
    assert_eq!(crate::runtime::same_directory(&real, &gone), Different);
    assert_eq!(crate::runtime::same_directory(&gone, &real), Different);
}

#[cfg(target_os = "linux")]
#[test]
fn a_candidates_record_directory_is_looked_at_in_the_candidates_view() {
    use crate::runtime::DirectoryCompare::{Different, Same};
    use std::path::Path;
    let temp = tempfile::TempDir::new().unwrap();
    let ours = temp.path().join("ours/records");
    std::fs::create_dir_all(&ours).unwrap();
    let view = temp.path().join("view");
    std::fs::create_dir_all(&view).unwrap();
    // The candidate's root contains a DIFFERENT directory under the
    // same absolute name this process uses.
    std::fs::create_dir_all(view.join(ours.strip_prefix("/").unwrap())).unwrap();

    // Locally the two names are one directory ...
    assert_eq!(crate::runtime::same_directory(&ours, &ours), Same);
    // ... resolved in the candidate's view, they are not.
    assert_eq!(
        crate::runtime::compare_directory_looks(
            crate::runtime::look_at_directory(&ours),
            crate::runtime::look_at_directory_under_root(&view, &ours),
            &ours,
            &ours,
        ),
        Different,
        "the candidate's own view decides which directory the name means"
    );
    // Resolved through the REAL root, the same name is the same
    // directory: the comparison is not "always different".
    assert_eq!(
        crate::runtime::compare_directory_looks(
            crate::runtime::look_at_directory(&ours),
            crate::runtime::look_at_directory_under_root(Path::new("/"), &ours),
            &ours,
            &ours,
        ),
        Same
    );
    // An ABSOLUTE symlink in the candidate's view must be resolved from
    // the candidate's root too. A
    // lookup that merely joins the name onto the root and calls `stat`
    // follows the link from THIS process's root and can land on the very
    // directory this process uses.
    let candidate = Path::new("/home/user/.omt");
    let candidate_parent = view.join("home/user");
    std::fs::create_dir_all(&candidate_parent).unwrap();
    let view_target = view.join(ours.strip_prefix("/").unwrap());
    std::fs::create_dir_all(&view_target).unwrap();
    std::os::unix::fs::symlink(&ours, candidate_parent.join(".omt")).unwrap();
    // The unconfined spelling is fooled by the absolute link ...
    assert_eq!(
        crate::runtime::compare_directory_looks(
            crate::runtime::look_at_directory(&ours),
            crate::runtime::look_at_directory(&candidate_parent.join(".omt")),
            &ours,
            candidate,
        ),
        Same,
        "the unconfined lookup follows the absolute link out of the view"
    );
    // ... while `RESOLVE_IN_ROOT` resolves its target inside the view,
    // where a DIFFERENT directory of that name exists.
    assert_eq!(
        crate::runtime::compare_directory_looks(
            crate::runtime::look_at_directory(&ours),
            crate::runtime::look_at_directory_under_root(&view, candidate),
            &ours,
            candidate,
        ),
        Different,
        "an absolute symlink target is resolved under the candidate's root"
    );
    // A relative symlink inside the view is still an ordinary HOME
    // alias: ordinary aliases must keep working.
    std::fs::create_dir_all(view.join("real-records")).unwrap();
    std::os::unix::fs::symlink("real-records", view.join("alias")).unwrap();
    assert!(matches!(
        (
            crate::runtime::look_at_directory_under_root(&view, Path::new("/alias")),
            crate::runtime::look_at_directory(&view.join("real-records"))
        ),
        (crate::runtime::Looked::There(one), crate::runtime::Looked::There(two)) if one == two
    ));
    // A relative name has no meaning under another root, and a root that
    // is not there says nothing — neither is read as "different".
    assert!(matches!(
        crate::runtime::look_at_directory_under_root(&view, Path::new("records")),
        crate::runtime::Looked::Unreadable
    ));
    assert!(matches!(
        crate::runtime::look_at_directory_under_root(
            &temp.path().join("no-such-root"),
            &ours
        ),
        crate::runtime::Looked::Unreadable
    ));
    // The production reader for a live process (this one) agrees with a
    // local look when the view really is shared.
    assert!(matches!(
        (
            crate::runtime::look_at_directory_as_seen_by(std::process::id(), &ours),
            crate::runtime::look_at_directory(&ours)
        ),
        (crate::runtime::Looked::There(one), crate::runtime::Looked::There(two)) if one == two
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn a_listing_that_cannot_read_a_candidate_keeps_it_as_unknown() {
    use crate::runtime::ProcessLiveness::{Alive, Dead};
    use crate::runtime::RoleVerdict::{Holder, OtherProgram, Unreadable};
    use crate::runtime::UnrecordedHolders::{Found, None as ListedNone, Unknown};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let own_dir = crate::runtime::holder_record_dir().unwrap();
            let own = unsafe { libc::geteuid() };
            let elsewhere = temp.path().join("elsewhere");
            // 7: its owner cannot be read; 8: its command line cannot;
            // 9: its record directory cannot; 11: this directory's;
            // 12: holder-shaped, this user, another directory.
            let owner_unknown = [7u32];
            let role_unknown = [8u32];
            let dir_unknown = [9u32];
            let list = || Ok(vec![7u32, 8, 9, 11, 12]);
            let owner_of = |pid: u32| (!owner_unknown.contains(&pid)).then_some(own);
            let role_of = |pid: u32| {
                if role_unknown.contains(&pid) {
                    Unreadable
                } else if [9u32, 11, 12].contains(&pid) {
                    Holder
                } else {
                    OtherProgram
                }
            };
            let record_dir_of = |pid: u32| {
                if dir_unknown.contains(&pid) {
                    None
                } else if pid == 12 {
                    Some(elsewhere.clone())
                } else {
                    Some(own_dir.clone())
                }
            };
            let alive = |_: u32| Alive;
            let unknown = crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                list: &list,
                owner_of: &owner_of,
                role_of: &role_of,
                record_dir_of: &record_dir_of,
                directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                liveness_of: &alive,
                    kernel_thread_of: &|_| Some(false),
            });
            let Unknown(reason) = &unknown else {
                panic!("three candidates cannot be judged: {unknown:?}")
            };
            for part in [
                "3 process(es) of this user could not be judged",
                "pid 7: its owner cannot be read",
                "pid 8: whether it is a pty-holder cannot be read",
                "pid 9",
                "record directory it keeps cannot be read",
            ] {
                assert!(reason.contains(part), "{part:?} is missing from: {reason}");
            }
            // The same listing with the unreadable ones gone by now:
            // nothing to judge, and the one of this directory is listed
            // alone (the other directory's holder is not this instance's).
            let gone_by_now = |pid: u32| if [7u32, 8, 9].contains(&pid) { Dead } else { Alive };
            assert_eq!(
                crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                    list: &list,
                    owner_of: &owner_of,
                    role_of: &role_of,
                    record_dir_of: &record_dir_of,
                    directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                    liveness_of: &gone_by_now,
                    kernel_thread_of: &|_| Some(false),
                }),
                Found(vec![11])
            );
            // …and with nothing holder-shaped left, a clean "none".
            let list_none = || Ok(vec![7u32, 8, 9, 12]);
            assert_eq!(
                crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                    list: &list_none,
                    owner_of: &owner_of,
                    role_of: &role_of,
                    record_dir_of: &record_dir_of,
                    directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                    liveness_of: &gone_by_now,
                    kernel_thread_of: &|_| Some(false),
                }),
                ListedNone
            );
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_line_that_answers_later_is_judged_by_that_answer() {
    use crate::runtime::ProcessLiveness::{Alive, Dead};
    use crate::runtime::RoleVerdict::{Holder, OtherProgram, Unreadable};
    use crate::runtime::UnrecordedHolders::{Found, Unknown};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let own_dir = crate::runtime::holder_record_dir().unwrap();
            let own = unsafe { libc::geteuid() };
            // 8: not readable twice, then another program. 9: not
            // readable for as long as it lives. 10: not readable once,
            // then a holder.
            let list = || Ok(vec![8u32, 9, 10]);
            let owner_of = |_: u32| Some(own);
            let asked = std::cell::Cell::new([0usize; 3]);
            let role_of = |pid: u32| {
                let slot = pid as usize - 8;
                let times = asked.get()[slot];
                let mut counts = asked.get();
                counts[slot] += 1;
                asked.set(counts);
                match (pid, times) {
                    (8, 0..=1) | (10, 0) | (9, _) => Unreadable,
                    (8, _) => OtherProgram,
                    (10, _) => Holder,
                    _ => unreachable!(),
                }
            };
            let record_dir_of = |_: u32| Some(own_dir.clone());
            let alive = |_: u32| Alive;
            let listing = crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                list: &list,
                owner_of: &owner_of,
                role_of: &role_of,
                record_dir_of: &record_dir_of,
                directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                liveness_of: &alive,
                    kernel_thread_of: &|_| Some(false),
            });
            let Unknown(reason) = &listing else {
                panic!("one candidate stays unknown: {listing:?}")
            };
            assert_eq!(
                reason,
                "1 process(es) of this user could not be judged (pid 9: whether it is a \
                 pty-holder cannot be read (its command line is not readable))"
            );
            assert_eq!(asked.get(), [3, 6, 2], "asked until it answered, or five more times");

            // …and with 9 gone by its first re-check, nothing is unknown:
            // the holder (10) is listed alone.
            let gone_by_then = |pid: u32| if pid == 9 { Dead } else { Alive };
            assert_eq!(
                crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                    list: &list,
                    owner_of: &owner_of,
                    role_of: &role_of,
                    record_dir_of: &record_dir_of,
                    directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                    liveness_of: &gone_by_then,
                    kernel_thread_of: &|_| Some(false),
                }),
                Found(vec![10])
            );
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_known_kernel_thread_is_no_unknown_candidate() {
    use crate::runtime::ProcessLiveness::Alive;
    use crate::runtime::RoleVerdict::Unreadable;
    use crate::runtime::UnrecordedHolders::{Found, Unknown};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let own_dir = crate::runtime::holder_record_dir().unwrap();
            let own = unsafe { libc::geteuid() };
            // 2: a kernel thread; 8: a user-space process whose argv
            // cannot be read; 11: this instance's holder.
            let list = || Ok(vec![2u32, 8, 11]);
            let owner_of = |_: u32| Some(own);
            let role_of = |pid: u32| match pid {
                2 | 8 => Unreadable,
                _ => crate::runtime::RoleVerdict::Holder,
            };
            let record_dir_of = |_: u32| Some(own_dir.clone());
            let alive = |_: u32| Alive;
            let kernel_thread_of = |pid: u32| match pid {
                2 => Some(true),
                8 => Some(false),
                _ => None,
            };
            let listing = crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                list: &list,
                owner_of: &owner_of,
                role_of: &role_of,
                record_dir_of: &record_dir_of,
                directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                liveness_of: &alive,
                kernel_thread_of: &kernel_thread_of,
            });
            let Unknown(reason) = &listing else {
                panic!("the user-space candidate cannot be judged: {listing:?}")
            };
            assert!(reason.contains("pid 8"), "the user-space candidate is kept: {reason}");
            assert!(!reason.contains("pid 2"), "the kernel thread is not a candidate: {reason}");

            // With the user-space one gone, only the holder is left.
            let gone = |pid: u32| if pid == 8 { crate::runtime::ProcessLiveness::Dead } else { Alive };
            assert_eq!(
                crate::runtime::holder_candidates_with(&crate::runtime::ProcReads {
                    list: &list,
                    owner_of: &owner_of,
                    role_of: &role_of,
                    record_dir_of: &record_dir_of,
                    directory_identity_of: &|_, path| crate::runtime::look_at_directory(path),
                    liveness_of: &gone,
                    kernel_thread_of: &kernel_thread_of,
                }),
                Found(vec![11])
            );
        },
    );
    assert_eq!(
        crate::runtime::kernel_thread_from_status("Name:\tkthreadd\nKthread:\t1\n"),
        Some(true)
    );
    assert_eq!(
        crate::runtime::kernel_thread_from_status("Name:\tinit\nKthread:\t0\n"),
        Some(false)
    );
    assert_eq!(crate::runtime::kernel_thread_from_status("Name:\tinit\n"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_under_a_symlinked_home_is_this_instances_unrecorded_holder() {
    use crate::runtime::UnrecordedHolders::Found;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let real = temp.path().join("home");
    std::fs::create_dir_all(real.join(".omt")).unwrap();
    let alias = temp.path().join("home-under-another-name");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    // This process runs under the symlink; the holder was started
    // under the real name (whichever way round, it is one directory).
    temp_env::with_vars(
        [
            ("HOME", Some(alias.to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let holder = fake_holder(&real);
            match crate::runtime::holder_candidates() {
                Found(listed) => assert_eq!(listed, vec![holder.pid()]),
                other => panic!("one directory is one directory: {other:?}"),
            }
            // …and it is verifiably a holder keeping its records HERE.
            assert!(crate::runtime::keeps_records_in_this_directory(holder.pid()));
        },
    );
}

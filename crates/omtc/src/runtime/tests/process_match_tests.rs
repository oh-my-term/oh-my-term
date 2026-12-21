#[test]
#[cfg(target_os = "linux")]
fn transport_process_args_accept_daemon_and_takeover() {
    let daemon = vec![
        "/tmp/omtc".to_string(),
        "terminal".to_string(),
        "daemon".to_string(),
    ];
    let takeover = vec![
        "/tmp/omtc".to_string(),
        "terminal".to_string(),
        "takeover".to_string(),
    ];
    let holder = vec!["/tmp/omtc".to_string(), "pty-holder".to_string()];

    assert!(super::transport_process_args_match(&daemon));
    assert!(super::transport_process_args_match(&takeover));
    assert!(!super::transport_process_args_match(&holder));
}

#[test]
#[cfg(unix)]
fn holder_orphan_scan_matches_omtc_and_omtc_run() {
    let pattern = super::holder_orphan_process_pattern();

    assert!(pattern.contains("omtc"));
    assert!(pattern.contains("(-run)?"));
    assert!(pattern.contains("pty-holder"));
}

#[test]
#[cfg(unix)]
fn daemon_orphan_scan_matches_new_and_legacy_transport_shapes() {
    let pattern = super::daemon_orphan_process_pattern();

    assert!(pattern.contains("omtc(-launcher|-run)?"));
    // New top-level spellings.
    assert!(pattern.contains("(start|takeover)"));
    // Legacy shapes kept for the upgrade window (old binary still running).
    assert!(pattern.contains("terminal (daemon|takeover)"));
    // The tail admits arguments after the verb (`omtc start --resumed`
    // is a real transport argv) while still rejecting `omtc startfoo`.
    assert!(pattern.contains("(start|takeover))( |$)"));
}

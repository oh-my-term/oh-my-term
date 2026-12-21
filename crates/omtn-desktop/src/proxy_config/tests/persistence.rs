use super::*;

#[test]
fn profiles_keep_separate_credentials_for_the_same_proxy() {
    let left = proxy_credentials_for("test-left-profile");
    let right = proxy_credentials_for("test-right-profile");
    let endpoint = "http://proxy.invalid:80";
    left.remember(endpoint, "left:sample");
    right.remember(endpoint, "right:sample");
    assert_eq!(effective_proxy_url(endpoint, &left), "http://left:sample@proxy.invalid:80");
    assert_eq!(effective_proxy_url(endpoint, &right), "http://right:sample@proxy.invalid:80");

    forget_profile_proxy_credentials("test-left-profile");
    assert_eq!(effective_proxy_url(endpoint, &left), endpoint);
    assert_eq!(effective_proxy_url(endpoint, &right), "http://right:sample@proxy.invalid:80");
    forget_profile_proxy_credentials("test-right-profile");
}

#[test]
fn custom_requires_valid_url() {
    with_temp_store(|store| {
        let err = proxy_config_set_at(Some(&store), "custom", "not a url").unwrap_err();
        assert!(err.contains("valid"));
        let err = proxy_config_set_at(Some(&store), "custom", "").unwrap_err();
        assert!(err.contains("valid"));
        assert!(proxy_config_set_at(Some(&store), "custom", "ftp://h:1").is_err());
        let ok = proxy_config_set_at(Some(&store), "custom", "socks5://h:1080").unwrap();
        assert_eq!(ok.mode, "custom");
        // round-trip: the persisted file carries the real URL
        let saved = std::fs::read_to_string(&store).unwrap();
        assert!(saved.contains("socks5://h:1080"));
        assert!(saved.contains("\"proxy_mode\": \"custom\""));
    });
}

#[test]
fn other_modes_reject_url() {
    with_temp_store(|store| {
        assert!(proxy_config_set_at(Some(&store), "none", "http://h").is_err());
        assert!(proxy_config_set_at(Some(&store), "bogus", "").is_err());
        assert!(proxy_config_set_at(Some(&store), "system", "").is_ok());
    });
}

#[test]
fn webview_args_shape() {
    // On non-windows targets the WebView leg follows the OS: no args.
    // The windows branches are pinned by shape (endpoint() drops the
    // credentials) so the P2 window-builder wiring consumes a known
    // contract.
    if !cfg!(target_os = "windows") {
        assert_eq!(
            webview_browser_args_for("custom", "socks5://u:p@h:1080"),
            ""
        );
    } else {
        assert_eq!(webview_browser_args_for("none", ""), "--no-proxy-server");
        assert_eq!(
            webview_browser_args_for("custom", "http://u:p@proxy.lan:3128"),
            "--proxy-server=http://proxy.lan:3128"
        );
        assert_eq!(webview_browser_args_for("system", ""), ""); // WebView2 default
    }
    // r3 (review omtn-p3d): an unparseable Custom URL must never come
    // out as "no pinning at all" (WebView2 would silently use the
    // system default egress). r3-f (review omtn-p3d-r3 [P1]): not as
    // `--no-proxy-server` either — that is the DIRECT switch (mode
    // none), and traffic verifiably flows as a direct connection under
    // it. The unusable config pins the unreachable egress instead.
    // Parameterized so this is exercised on every host, not only
    // Windows; see an_unusable_custom_url_blocks_every_egress_leg for
    // the full matrix.
    assert_eq!(
        webview_args_for_platform("custom", "garbage", true),
        format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}"),
        "unusable proxy config must block remote egress, not fall back to direct/system"
    );
    assert_eq!(
        webview_args_for_platform("custom", "http://[::1]:80", true),
        "--proxy-server=http://[::1]:80",
        "a saved endpoint must reach the WebView leg unchanged"
    );
    assert_eq!(webview_args_for_platform("custom", "http://[::1]:80", false), "");
}

/// r3-f (review omtn-p3d-r3 [P1]): a custom config the shell cannot vet
/// (unparseable junk, or a host the save policy refuses — non-ASCII /
/// percent-encoded IDN) makes EVERY egress leg fail closed: the WebView
/// leg pins the unreachable proxy (remote loads stop; direct/system
/// fallback impossible), the ws tunnel errors, and the updater dials the
/// same unreachable proxy (its fetch errors instead of bypassing the
/// user's egress intent). Mode `none` keeps its direct switch — that is
/// the user's explicit choice.
#[test]
fn an_unusable_custom_url_blocks_every_egress_leg() {
    let unreachable = format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}");
    for url in [
        "garbage",
        "ftp://proxy.lan:3128",
        "socks5://bücher.example:1080",
        "socks5://b%C3%BCcher.example:1080",
        // r3-h: HTTP IDN is NOT refused by the save policy — WHATWG
        // punycodes special-scheme hosts, so the raw form normalizes to
        // an ASCII endpoint (checked below in the usable block). The
        // old runtime-only string comparison refused it while the save
        // path accepted it.
        // r3-g: ASCII hosts the SAVE path refuses are unusable at
        // runtime too — a space makes WHATWG reject the host, and a
        // backslash/path is not authority-only. Before this fix the
        // runtime gate accepted them (ASCII, no '%') and emitted a
        // proxy candidate.
        "http://bad host:80",
        "http://proxy.lan:3128/connect",
        "http://first.invalid\\path@second.invalid:80",
    ] {
        assert_eq!(
            webview_args_for_platform("custom", url, true),
            unreachable,
            "{url}: webview leg must pin the unreachable egress"
        );
        assert!(
            parse_custom_proxy_url(url).is_none(),
            "{url}: must not parse as a usable custom proxy"
        );
        assert!(
            matches!(
                egress_for_updater_with("custom", url),
                omta_updater::http::EgressProxy::Unavailable
            ),
            "{url}: updater leg must refuse the request, not dial a proxy"
        );
    }
    // A usable custom URL passes through on every leg, unchanged.
    assert_eq!(
        webview_args_for_platform("custom", "http://proxy.lan:3128", true),
        "--proxy-server=http://proxy.lan:3128"
    );
    assert!(parse_custom_proxy_url("socks5://xn--bcher-kva.example:1080").is_some());
    // The save policy punycodes HTTP IDN; the runtime takes the same
    // canonical form (r3-h).
    assert_eq!(
        webview_args_for_platform("custom", "http://bücher.example:3128", true),
        "--proxy-server=http://xn--bcher-kva.example:3128"
    );
    assert!(parse_custom_proxy_url("http://bücher.example:3128").is_some());
    assert!(
        matches!(
            egress_for_updater_with("custom", "http://proxy.lan:3128"),
            omta_updater::http::EgressProxy::Custom(u) if u == "http://proxy.lan:3128"
        ),
        "a usable custom URL reaches the updater verbatim"
    );
    // The user's explicit direct choice is untouched.
    assert_eq!(webview_args_for_platform("none", "", true), "--no-proxy-server");
    assert!(
        matches!(
            egress_for_updater_with("none", ""),
            omta_updater::http::EgressProxy::Direct
        ),
        "mode none stays a direct egress decision"
    );
}

#[test]
fn restart_required_follows_webview_args_delta() {
    with_temp_store(|store| {
        // system → system: args unchanged, no restart
        let v = proxy_config_set_at(Some(&store), "system", "").unwrap();
        let same_again = proxy_config_set_at(Some(&store), "system", "").unwrap();
        assert_eq!(v.restart_required, same_again.restart_required);
        if cfg!(not(any(target_os = "windows", target_os = "linux"))) {
            assert!(!v.restart_required); // mac: WebView leg follows the OS
        }
        // The windows none/custom transitions flip the args — pinned via
        // the pure core so the assertion holds on every build host.
        let none_args = webview_browser_args_for("none", "");
        let custom_args = webview_browser_args_for("custom", "http://p:1");
        let flips_args = none_args != custom_args;
        assert_eq!(
            flips_args,
            cfg!(target_os = "windows"),
            "arg delta exists exactly on the platform where args exist"
        );
    });
}

// ─── credentials stay out of the file (issue #16 W9-04) ──────────────────

#[test]
fn credentials_never_reach_the_file_and_the_page_only_sees_a_placeholder() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let view = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        assert_eq!(view.mode, "custom");
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(!on_disk.contains("s3cret"), "password persisted: {on_disk}");
        assert!(on_disk.contains("http://proxy.lan:3128"), "{on_disk}");
        // A plain read (proxy_config_get) shows the same keep marker.
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
        // …while the legs that dial the proxy get the real URL back.
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials),
            ("custom".to_string(), "http://alice:s3cret@proxy.lan:3128".to_string())
        );
    });
}

/// The settings page echoes what proxy_config_get showed it. The
/// placeholder keeps the held credentials — for the very same endpoint
/// only, so a password never travels to a different host.
#[test]
fn echoed_placeholder_keeps_credentials_only_for_the_same_endpoint() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let shown = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "socks5://alice:s3cret@proxy.lan:1080",
        )
        .unwrap();
        assert_eq!(
            shown.url,
            format!("socks5://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:1080")
        );

        // Round trip: save the displayed URL unchanged.
        let again = proxy_config_set_with(Some(&store), &credentials, "custom", &shown.url)
            .unwrap();
        assert_eq!(again.url, shown.url);
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "socks5://alice:s3cret@proxy.lan:1080"
        );

        // Same keep marker, another host: refused, nothing changes.
        let err = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            &format!("socks5://{CREDENTIALS_KEEP_TOKEN}@evil.lan:1080"),
        )
        .unwrap_err();
        // r3-q: a different endpoint is an UNVERIFIED echo, not a missing
        // password — the page must re-read/re-enter, not blame the store.
        assert!(err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX), "{err}");
        assert_eq!(
            read_proxy_config_at(Some(&store)),
            ("custom".to_string(), "socks5://proxy.lan:1080".to_string())
        );
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "socks5://alice:s3cret@proxy.lan:1080"
        );

        // New real credentials for the same endpoint replace the old ones.
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "socks5://bob:other@proxy.lan:1080",
        )
        .unwrap();
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "socks5://bob:other@proxy.lan:1080"
        );
    });
}

#[test]
fn after_a_restart_the_credentials_are_gone_until_entered_again() {
    with_temp_store(|store| {
        let first_run = ProxyCredentials::default();
        proxy_config_set_with(
            Some(&store),
            &first_run,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        // The next process: empty credential store, same config file.
        let next_run = ProxyCredentials::default();
        assert_eq!(
            read_proxy_config_with(Some(&store), &next_run),
            ("custom".to_string(), "http://proxy.lan:3128".to_string())
        );
        assert_eq!(
            displayed_proxy_url("http://proxy.lan:3128", &next_run),
            "http://proxy.lan:3128"
        );
        // A page still holding the old keep marker gets a clear refusal.
        let err = proxy_config_set_with(
            Some(&store),
            &next_run,
            "custom",
            &format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128"),
        )
        .unwrap_err();
        assert!(err.starts_with(CREDENTIALS_UNAVAILABLE_PREFIX), "{err}");
        // Entering them again works.
        let view = proxy_config_set_with(
            Some(&store),
            &next_run,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
    });
}

#[test]
fn saving_without_credentials_or_leaving_custom_mode_drops_them() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        // The user removed the userinfo and saved: no credentials.
        let view = proxy_config_set_with(Some(&store), &credentials, "custom", "http://proxy.lan:3128")
            .unwrap();
        assert_eq!(view.url, "http://proxy.lan:3128");
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "http://proxy.lan:3128"
        );

        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        proxy_config_set_with(Some(&store), &credentials, "none", "").unwrap();
        assert_eq!(displayed_proxy_url("http://proxy.lan:3128", &credentials), "http://proxy.lan:3128");
    });
}

/// A file written by an older shell (before the startup rewrite ran):
/// the page still never sees the password, the dial legs still use it.
#[test]
fn a_still_plaintext_file_is_not_shown_to_the_page() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://alice:s3cret@proxy.lan:3128"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "http://alice:s3cret@proxy.lan:3128"
        );
    });
}

#[test]
fn credential_split_and_placeholder_round_trip() {
    assert_eq!(
        split_proxy_credentials("http://u:p@h:1"),
        Some(("http://h:1".to_string(), "u:p".to_string()))
    );
    // The LAST `@` splits; a path/query tail is kept; no userinfo → None.
    assert_eq!(
        split_proxy_credentials("socks5://a@b:p@h"),
        Some(("socks5://h".to_string(), "a@b:p".to_string()))
    );
    assert_eq!(
        split_proxy_credentials("http://u:p@h:1/x?y=1"),
        Some(("http://h:1/x?y=1".to_string(), "u:p".to_string()))
    );
    assert_eq!(split_proxy_credentials("http://h:1"), None);
    assert_eq!(split_proxy_credentials("garbage"), None);
}

// ─── r2 (issue #16 W9-04): save consistency + endpoint shape ─────────────

/// A store path whose parent is a regular FILE: `create_dir_all` fails
/// before any disk state changes, so the save reports an error. The
/// contract: a FAILED save leaves the in-memory credentials exactly as
/// they were — the previous proxy authentication keeps working. (The
/// first revision mutated the credential store before the write: the
/// page saw "save failed" while the password had already been replaced
/// or dropped.)
#[test]
fn failed_save_keeps_the_previous_credential() {
    let credentials = ProxyCredentials::default();
    let blocker = std::env::temp_dir().join(format!("omt-proxy-blocker-{}", std::process::id()));
    let _ = std::fs::remove_file(&blocker);
    std::fs::write(&blocker, b"not a directory").unwrap();
    let unwritable = blocker.join("desktop.json");

    // A fresh custom save that fails remembers NOTHING.
    let err = proxy_config_set_with(
        Some(&unwritable),
        &credentials,
        "custom",
        "http://alice:s3cret@proxy.lan:3128",
    )
    .unwrap_err();
    assert!(!err.is_empty());
    assert!(
        credentials.userinfo_for("http://proxy.lan:3128").is_none(),
        "a failed save must not remember the new password"
    );

    // A successful save first, then a failing switch to direct mode:
    // the held credentials must survive.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://alice:s3cret@proxy.lan:3128",
        )
        .unwrap();
        let err = proxy_config_set_with(Some(&unwritable), &credentials, "none", "")
            .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(
            credentials.userinfo_for("http://proxy.lan:3128").map(|s| s.to_string()),
            Some("alice:s3cret".to_string()),
            "a failed mode switch must not drop the held password"
        );

        // …and a failing SAME-ENDPOINT password change keeps the old one.
        proxy_config_set_with(
            Some(&unwritable),
            &credentials,
            "custom",
            "http://bob:other@proxy.lan:3128",
        )
        .unwrap_err();
        assert_eq!(
            credentials.userinfo_for("http://proxy.lan:3128").map(|s| s.to_string()),
            Some("alice:s3cret".to_string()),
            "a failed save must not replace the held password"
        );
    });
    let _ = std::fs::remove_file(&blocker);
}

/// Two concurrent saves must not splice one save's in-memory change with
/// the other's on-disk state: after both settle, the file and the
/// credential store always describe the SAME save. (The first revision
/// mutated memory outside the config write lock — with one thread saving
/// credentials and the other switching to direct mode, the file could
/// end up saying "custom" while the memory said "forgotten".)
///
/// r3-e note: this proves the NO-SPLICE invariant only (final state
/// consistent after a barrier start and 30 rounds). It is NOT a proof
/// of ordering or of the half-step visibility — see
/// [`a_save_paused_mid_step_hides_its_credential_until_resumed`] and
/// the two siblings, which hold one save at a controlled sync point
/// between the disk write and the credential publish.
#[test]
fn concurrent_saves_never_splice_memory_with_disk() {
    use std::sync::Barrier;
    for _ in 0..30 {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let barrier = std::sync::Arc::new(Barrier::new(2));
            std::thread::scope(|scope| {
                for (mode, url) in [
                    ("custom", "http://alice:s3cret@proxy.lan:3128"),
                    ("none", ""),
                ] {
                    let store = &store;
                    let credentials = &credentials;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        proxy_config_set_with(Some(store), credentials, mode, url)
                    });
                }
            });
            let (mode, url) = read_proxy_config_at(Some(&store));
            if mode == "custom" {
                assert_eq!(url, "http://proxy.lan:3128", "{mode} {url}");
                assert!(
                    credentials.userinfo_for("http://proxy.lan:3128").is_some(),
                    "disk says custom but the memory credential is gone"
                );
            } else {
                assert_eq!(mode, "none");
                assert_eq!(url, "");
            }
        });
    }
}

/// r3-e (review omtn-p3d 合并前清单 3): the ordering proof the 30-round
/// barrier test cannot give. One save is held at the controlled sync
/// point — disk write durable, in-memory credential NOT yet published —
/// while a second save is queued behind the config write lock. At that
/// moment the queued save must not have returned, the disk says the
/// paused save's content, and the credential memory is still the value
/// from BEFORE (the new password not published). After resuming, the
/// paused save publishes and returns ITS view; the queued save then
/// completes with disk, memory and its own view all describing the same
/// save. This is combo 1 of 3 — and the missing none-branch assertion:
/// after `custom → none` the in-memory credential must be GONE.
#[test]
fn a_save_paused_mid_step_hides_its_credential_until_resumed_custom_to_none() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let _series = test_sync::series_lock();
        let endpoint = "http://proxy.lan:3128";
        let credentials = &credentials;
        std::thread::scope(|scope| {
            // arm 放在 scope 帧内：断言一旦 panic，resume 的 sender 先于
            // scope 的 join 析构，暂停中的保存线程立刻醒来——失败路径
            // 不会被拖成死锁。
            let store_tag = store.display().to_string();
            let (notify, resume) = test_sync::arm_before_credential_publish((
                "custom",
                "http://proxy.lan:3128",
                store_tag,
            ));
            let (tx_a, rx_a) = channel();
            let saver_a = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(
                        Some(&store),
                        credentials,
                        "custom",
                        "http://alice:p1@proxy.lan:3128",
                    )
                    .unwrap();
                    tx_a.send(view).unwrap();
                }
            });
            // The paused save is between its disk write and its
            // credential publish.
            notify
                .recv_timeout(Duration::from_secs(10))
                .expect("the first save must reach the sync point");
            // Queue a second save behind the config write lock.
            let (tx_b, rx_b) = channel();
            let saver_b = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(Some(&store), credentials, "none", "")
                        .unwrap();
                    tx_b.send(view).unwrap();
                }
            });
            // A fair chance to (wrongly) finish, then assert it hasn't.
            for _ in 0..40 {
                assert!(
                    rx_b.try_recv().is_err(),
                    "the queued save returned while the first was half-done"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            // Half-step observations: disk = the paused save's content;
            // memory = the PRE value (nothing armed the new password).
            let (mode, url) = read_proxy_config_at(Some(&store));
            assert_eq!(
                (mode.as_str(), url.as_str()),
                ("custom", "http://proxy.lan:3128")
            );
            assert_eq!(
                credentials.userinfo_for(endpoint).map(|s| s.to_string()),
                None,
                "the password must not be published before the disk write is durable"
            );
            // Resume: the paused save publishes and returns its own view.
            resume.send(()).unwrap();
            let view_a = rx_a.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(view_a.mode, "custom");
            assert_eq!(
                view_a.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
            );
            // The queued save then completes; disk, memory and ITS view
            // describe the same save — and the none branch must have
            // CLEARED the in-memory credential (the assertion the old
            // concurrency test never made).
            let view_b = rx_b.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(view_b.mode, "none");
            assert_eq!(view_b.url, "");
            let (mode, url) = read_proxy_config_at(Some(&store));
            assert_eq!((mode.as_str(), url.as_str()), ("none", ""));
            assert_eq!(
                credentials.userinfo_for(endpoint).map(|s| s.to_string()),
                None,
                "custom → none must leave the in-memory credentials EMPTY"
            );
            saver_a.join().unwrap();
            saver_b.join().unwrap();
        });
    });
}

/// Combo 2 of 3 (`none → custom`): the none save pauses BEFORE it
/// clears the previous password (the disk already says none, the
/// memory still holds the old endpoint's credential); the queued
/// custom save must not have returned, and afterwards the memory holds
/// the NEW endpoint's password (old endpoint gone) while the view
/// echoes the masked address.
#[test]
fn a_none_save_pauses_before_clearing_the_previous_password_then_custom_lands() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let _series = test_sync::series_lock();
        let old_endpoint = "http://old.lan:3128";
        let new_endpoint = "http://proxy.lan:3128";
        // Pre-state: a custom save with another password (p0).
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://carol:p0@old.lan:3128",
        )
        .unwrap();
        assert_eq!(
            credentials.userinfo_for(old_endpoint).map(|s| s.to_string()),
            Some("carol:p0".to_string())
        );
        let credentials = &credentials;
        std::thread::scope(|scope| {
            // arm 放在 scope 帧内：断言一旦 panic，resume 的 sender 先于
            // scope 的 join 析构，暂停中的保存线程立刻醒来——失败路径
            // 不会被拖成死锁。
            let store_tag = store.display().to_string();
            let (notify, resume) = test_sync::arm_before_credential_publish((
                "none",
                "",
                store_tag,
            ));
            let (tx_a, rx_a) = channel();
            let saver_a = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(Some(&store), credentials, "none", "")
                        .unwrap();
                    tx_a.send(view).unwrap();
                }
            });
            notify
                .recv_timeout(Duration::from_secs(10))
                .expect("the none save must reach the sync point");
            let (tx_b, rx_b) = channel();
            let saver_b = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(
                        Some(&store),
                        credentials,
                        "custom",
                        "http://bob:p2@proxy.lan:3128",
                    )
                    .unwrap();
                    tx_b.send(view).unwrap();
                }
            });
            for _ in 0..40 {
                assert!(
                    rx_b.try_recv().is_err(),
                    "the queued custom save returned while the none save was half-done"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            // Disk already says none, but the OLD password is still in
            // memory — the clear happens after the disk write.
            let (mode, url) = read_proxy_config_at(Some(&store));
            assert_eq!((mode.as_str(), url.as_str()), ("none", ""));
            assert_eq!(
                credentials.userinfo_for(old_endpoint).map(|s| s.to_string()),
                Some("carol:p0".to_string()),
                "the old password must not be cleared before the disk write is durable"
            );
            resume.send(()).unwrap();
            let view_a = rx_a.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(view_a.mode, "none");
            assert_eq!(view_a.url, "");
            let view_b = rx_b.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(view_b.mode, "custom");
            assert_eq!(
                view_b.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
            );
            let (mode, url) = read_proxy_config_at(Some(&store));
            assert_eq!(
                (mode.as_str(), url.as_str()),
                ("custom", "http://proxy.lan:3128")
            );
            assert_eq!(
                credentials.userinfo_for(new_endpoint).map(|s| s.to_string()),
                Some("bob:p2".to_string()),
                "the final memory must hold the new endpoint's password"
            );
            assert_eq!(
                credentials.userinfo_for(old_endpoint).map(|s| s.to_string()),
                None,
                "the old endpoint's credential is gone"
            );
            saver_a.join().unwrap();
            saver_b.join().unwrap();
        });
    });
}

/// Combo 3 of 3 (same endpoint, password swap): while the p2 save is
/// paused between disk and publish, the memory still answers p1 (the
/// new password not published); after resuming, the endpoint's memory
/// is p2 and p1 is unreachable — a second queued p2 save never returns
/// mid-pause and both views echo the same masked endpoint.
#[test]
fn same_endpoint_password_swap_publishes_only_the_new_one() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let _series = test_sync::series_lock();
        let endpoint = "http://proxy.lan:3128";
        // Pre-state: p1.
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://alice:p1@proxy.lan:3128",
        )
        .unwrap();
        assert_eq!(
            credentials.userinfo_for(endpoint).map(|s| s.to_string()),
            Some("alice:p1".to_string())
        );
        let credentials = &credentials;
        std::thread::scope(|scope| {
            // arm 放在 scope 帧内：断言一旦 panic，resume 的 sender 先于
            // scope 的 join 析构，暂停中的保存线程立刻醒来——失败路径
            // 不会被拖成死锁。
            let store_tag = store.display().to_string();
            let (notify, resume) = test_sync::arm_before_credential_publish((
                "custom",
                "http://proxy.lan:3128",
                store_tag,
            ));
            let (tx_a, rx_a) = channel();
            let saver_a = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(
                        Some(&store),
                        credentials,
                        "custom",
                        "http://alice:p2@proxy.lan:3128",
                    )
                    .unwrap();
                    tx_a.send(view).unwrap();
                }
            });
            notify
                .recv_timeout(Duration::from_secs(10))
                .expect("the p2 save must reach the sync point");
            let (tx_b, rx_b) = channel();
            let saver_b = scope.spawn({
                let store = store.clone();
                move || {
                    let view = proxy_config_set_with(
                        Some(&store),
                        credentials,
                        "custom",
                        "http://alice:p2@proxy.lan:3128",
                    )
                    .unwrap();
                    tx_b.send(view).unwrap();
                }
            });
            for _ in 0..40 {
                assert!(
                    rx_b.try_recv().is_err(),
                    "the queued p2 save returned while the first p2 save was half-done"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            // Disk already says p2's content; memory still answers p1.
            let (mode, url) = read_proxy_config_at(Some(&store));
            assert_eq!(
                (mode.as_str(), url.as_str()),
                ("custom", "http://proxy.lan:3128")
            );
            assert_eq!(
                credentials.userinfo_for(endpoint).map(|s| s.to_string()),
                Some("alice:p1".to_string()),
                "the NEW password must not be published before the disk write is durable"
            );
            resume.send(()).unwrap();
            let view_a = rx_a.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(view_a.mode, "custom");
            assert_eq!(
                view_a.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
            );
            let view_b = rx_b.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(
                view_b.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
            );
            // Final: memory answers p2 only — p1 unreachable.
            assert_eq!(
                credentials.userinfo_for(endpoint).map(|s| s.to_string()),
                Some("alice:p2".to_string())
            );
            let on_disk = std::fs::read_to_string(&store).unwrap();
            assert!(on_disk.contains("http://proxy.lan:3128"), "{on_disk}");
            assert!(!on_disk.contains("p1") && !on_disk.contains("p2"), "{on_disk}");
            saver_a.join().unwrap();
            saver_b.join().unwrap();
        });
    });
}

use super::*;

/// The runtime's own account for a stored config: the value the ws leg
/// would hand to the SOCKS handshake (host, port, credential lengths).
/// No proxy connection is made.
fn runtime_socks_account(
    store: &std::path::Path,
    credentials: &ProxyCredentials,
) -> (String, u16, Option<(usize, usize)>) {
    let effective = read_proxy_config_with(Some(store), credentials).1;
    let proxy = parse_custom_proxy_url(&effective)
        .unwrap_or_else(|| panic!("runtime gate must accept {effective:?}"));
    (
        proxy.host().to_string(),
        proxy.port(),
        proxy
            .socks_credentials()
            .map(|(user, pass)| (user.len(), pass.len())),
    )
}

/// r3-p (review omtn-p3d-r13 [P2]): the page's Keep marker means "keep
/// the account the current config uses". The OLD save decision only
/// asked the in-memory store, which is not where that account lives
/// after an old shell (or another writer) leaves `user:pass@` in the
/// file. Saving the page's echo then switched the runtime to a stale
/// memory account — or failed although the page had promised Keep.
/// The write-locked decision now reads the file's own userinfo first.
#[test]
fn socks_keep_after_an_old_writer_preserves_the_current_file_account() {
    for scheme in ["socks5", "socks5h"] {
        // Both the empty-port old value and the explicit-port twin (the
        // storage location differs; the credential question is the same).
        for suffix in [":", ":1080"] {
            // cached=true: this process remembers `previous` (the old
            // display's account). The file now says `current` — the
            // runtime uses `current` and Keep must not revert it.
            with_temp_store(|store| {
                let credentials = ProxyCredentials::default();
                proxy_config_set_with(
                    Some(&store),
                    &credentials,
                    "custom",
                    &format!("{scheme}://previous:held@proxy.invalid:1080"),
                )
                .unwrap();
                credentials.remember(&format!("{scheme}://other.invalid:1080"), "other:held");
                std::fs::write(
                    &store,
                    format!(
                        r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://current:disk@proxy.invalid{suffix}"}}"#
                    ),
                )
                .unwrap();
                assert_eq!(
                    runtime_socks_account(&store, &credentials),
                    ("proxy.invalid".into(), 1080, Some(("current".len(), "disk".len())))
                );
                let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
                assert_eq!(
                    view.url,
                    format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080"),
                    "{scheme}{suffix}: the page was promised Keep"
                );
                assert!(!view.needs_reentry);
                proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                    .unwrap_or_else(|e| panic!("{scheme}{suffix}: Keep must save: {e}"));
                assert_eq!(
                    read_proxy_config_at(Some(&store)).1,
                    format!("{scheme}://proxy.invalid:1080")
                );
                assert_eq!(
                    runtime_socks_account(&store, &credentials),
                    ("proxy.invalid".into(), 1080, Some(("current".len(), "disk".len()))),
                    "{scheme}{suffix}: the saved account must be the file's current one, \
                     not the stale memory entry"
                );
                assert_eq!(
                    credentials
                        .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some("other:held"),
                    "{scheme}{suffix}: Keep must not clear other endpoints"
                );
            });
            // cached=false: no memory entry for this endpoint. The file
            // account is still the one in use; saving the page's echo
            // must succeed and preserve it.
            with_temp_store(|store| {
                let credentials = ProxyCredentials::default();
                credentials.remember(&format!("{scheme}://other.invalid:1080"), "other:held");
                std::fs::write(
                    &store,
                    format!(
                        r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://current:disk@proxy.invalid{suffix}"}}"#
                    ),
                )
                .unwrap();
                let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
                assert_eq!(
                    view.url,
                    format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
                );
                proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                    .unwrap_or_else(|e| {
                        panic!("{scheme}{suffix}: the file account must satisfy Keep: {e}")
                    });
                assert_eq!(
                    runtime_socks_account(&store, &credentials),
                    ("proxy.invalid".into(), 1080, Some(("current".len(), "disk".len()))),
                    "{scheme}{suffix}: memory-empty Keep must keep the file account"
                );
                assert_eq!(
                    credentials
                        .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some("other:held")
                );
            });
        }
        // A concurrent writer moved the endpoint after the page was
        // rendered: the stale echo cannot be tied to the current file,
        // so it is refused and nothing changes.
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://ceil:held@proxy.invalid:1080"),
            )
            .unwrap();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            std::fs::write(
                &store,
                format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://current:disk@other.invalid:1080"}}"#
                ),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let err =
                proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                    .unwrap_err();
            assert!(err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX), "{err}");
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before, "disk untouched");
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("other.invalid".into(), 1080, Some(("current".len(), "disk".len()))),
                "{scheme}: the concurrent file account must keep running"
            );
        });
    }
}

/// r3-p (review omtn-p3d-r13 [P2]): TAB/CR/LF-only credentials are REAL
/// authentication for the tunnel (tokio-socks receives one-byte
/// username/password) but the URL library deletes the bytes and reports
/// none. The page must ask for re-entry and an unedited echo of the
/// credential-free prefill must NOT be treated as a deliberate clear:
/// neither the file nor any other endpoint's memory credential changes.
/// Explicit clears (`:@`) and re-entering real credentials stay legal.
#[test]
fn socks_tab_only_auth_requires_reentry_and_is_never_cleared() {
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember(&format!("{scheme}://other.invalid:1080"), "other:held");
            let original = format!(
                r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://\t:\t@proxy.invalid:1080"}}"#
            );
            std::fs::write(&store, &original).unwrap();
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: the tunnel authenticates with the TAB bytes"
            );
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, format!("{scheme}://proxy.invalid:1080"));
            assert!(view.needs_reentry, "{scheme}: the page must ask for re-entry");
            // The unedited echo (what the field now contains) is refused
            // and changes nothing.
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_err();
            assert!(
                err.contains("cannot be read back"),
                "{scheme}: the echo must be refused, got {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: runtime authentication must survive the refused save"
            );
            assert_eq!(
                credentials
                    .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("other:held"),
                "{scheme}: the refused save must not clear other endpoints"
            );
            // The startup migration must also leave it alone: rewriting
            // from the parser's "no auth" view would be the same clear.
            assert!(
                !migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap()
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), original);
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1)))
            );
            // Re-entering real credentials is the requested repair.
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://fresh:pass@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some(("fresh".len(), "pass".len())))
            );
        });
        // An explicit empty userinfo is a deliberate clear and keeps its
        // old semantics (no re-entry, save clears this endpoint).
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            std::fs::write(
                &store,
                format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://:@proxy.invalid:1080"}}"#
                ),
            )
            .unwrap();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, format!("{scheme}://proxy.invalid:1080"));
            assert!(!view.needs_reentry, "{scheme}: `:@` is a genuine empty auth");
            proxy_config_set_with(Some(&store), &credentials, "custom", &view.url).unwrap();
            assert_eq!(
                read_proxy_config_at(Some(&store)).1,
                format!("{scheme}://proxy.invalid:1080")
            );
        });
    }
}

/// r3-q (review omtn-p3d-r14 [P2]): a page rendered while a custom proxy
/// with credentials was configured can be saved AFTER another writer
/// replaced the file. The old Keep echo only consulted the in-memory
/// store in that state, switched the mode back to custom and resurrected
/// a proxy the user had already replaced — and a corrupt file was even
/// overwritten by the new config. Keep now requires a READABLE stored
/// config that still names this same custom endpoint.
#[test]
fn socks_keep_echo_is_refused_when_the_current_file_has_no_matching_proxy() {
    for scheme in ["socks5", "socks5h"] {
        let endpoint = format!("{scheme}://proxy.invalid:1080");
        for (label, disk, expected_mode) in [
            ("direct", r#"{"proxy_mode":"none","proxy_url":""}"#, "none"),
            ("system", r#"{"proxy_mode":"system","proxy_url":""}"#, "system"),
            ("empty custom", r#"{"proxy_mode":"custom","proxy_url":""}"#, "custom"),
            ("corrupt", "{not json", "system"),
        ] {
            with_temp_store(|store| {
                let credentials = ProxyCredentials::default();
                let first = proxy_config_set_with(
                    Some(&store),
                    &credentials,
                    "custom",
                    &format!("{scheme}://held:pass@proxy.invalid:1080"),
                )
                .unwrap();
                assert_eq!(
                    first.url,
                    format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
                );
                // Another writer replaces the file after the page loaded.
                std::fs::write(&store, disk).unwrap();
                let before = std::fs::read_to_string(&store).unwrap();
                let err =
                    proxy_config_set_with(Some(&store), &credentials, "custom", &first.url)
                        .unwrap_err();
                assert!(
                    err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
                    "{scheme}/{label}: the stale Keep echo must be refused, got {err}"
                );
                assert_eq!(
                    std::fs::read_to_string(&store).unwrap(),
                    before,
                    "{scheme}/{label}: the current file must be preserved byte for byte"
                );
                assert_eq!(
                    credentials
                        .userinfo_for(&endpoint)
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some("held:pass"),
                    "{scheme}/{label}: a refused Keep must not touch memory"
                );
                let (mode, effective) = read_proxy_config_with(Some(&store), &credentials);
                assert_eq!(mode, expected_mode, "{scheme}/{label}");
                assert_eq!(
                    effective, "",
                    "{scheme}/{label}: the runtime must follow the writer's file, \
                     not the old proxy"
                );
                assert_eq!(read_proxy_config_at(Some(&store)).0, expected_mode);
                // Real newly-typed credentials still use the normal entry.
                let saved = proxy_config_set_with(
                    Some(&store),
                    &credentials,
                    "custom",
                    &format!("{scheme}://fresh:pass@proxy.invalid:1080"),
                )
                .unwrap_or_else(|e| panic!("{scheme}/{label}: re-entry must save: {e}"));
                assert_eq!(
                    saved.url,
                    format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
                );
                assert_eq!(
                    runtime_socks_account(&store, &credentials),
                    ("proxy.invalid".into(), 1080, Some(("fresh".len(), "pass".len())))
                );
            });
        }
    }
}

/// r3-q (review omtn-p3d-r14 [P2]): a legacy TAB-only auth value that
/// ALSO carries a path/query/fragment is still marked "cannot be read
/// back". The old guard re-ran the endpoint gate over the whole old
/// value, the suffix made it fail, and the page's unedited echo then
/// saved — rewriting the file and clearing the OTHER endpoint's held
/// credentials. The "unchanged echo" question is now answered from the
/// same display the page was given, so no runtime-gate success is needed.
#[test]
fn socks_tab_auth_with_a_legacy_suffix_is_never_cleared_by_an_unchanged_echo() {
    for scheme in ["socks5", "socks5h"] {
        for suffix in ["/path", "?marker=sample", "#frag"] {
            with_temp_store(|store| {
                let credentials = ProxyCredentials::default();
                credentials.remember(
                    &format!("{scheme}://other.invalid:1080"),
                    "other:held",
                );
                // JSON must carry the two-character escapes, while the
                // runtime value below must carry the real TAB bytes.
                let json_value = format!("{scheme}://\\t:\\t@proxy.invalid:1080{suffix}");
                let old_value = format!("{scheme}://\t:\t@proxy.invalid:1080{suffix}");
                let original = format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{json_value}"}}"#
                );
                std::fs::write(&store, &original).unwrap();
                let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
                assert_eq!(
                    view.url,
                    format!("{scheme}://proxy.invalid:1080"),
                    "{scheme}{suffix}: the prefill drops the unreadable auth and suffix"
                );
                assert!(view.needs_reentry, "{scheme}{suffix}");
                let err =
                    proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                        .unwrap_err();
                assert!(
                    err.contains("cannot be read back"),
                    "{scheme}{suffix}: the unchanged echo must be refused, got {err}"
                );
                assert_eq!(
                    std::fs::read_to_string(&store).unwrap(),
                    original,
                    "{scheme}{suffix}: file untouched"
                );
                assert_eq!(
                    credentials
                        .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some("other:held"),
                    "{scheme}{suffix}: the refused echo must not clear another endpoint"
                );
                // The old file's literal runtime bytes still authenticate
                // (the desktop gate refuses the suffix itself; that was
                // already the pre-existing state for this stored value).
                let effective = effective_proxy_url(&old_value, &credentials);
                let parsed = ProxyUrl::parse(&effective).unwrap();
                assert_eq!(
                    parsed
                        .socks_credentials()
                        .map(|(user, pass)| (user.len(), pass.len())),
                    Some((1, 1)),
                    "{scheme}{suffix}: the TAB credentials must survive"
                );
                assert!(parse_custom_proxy_url(&effective).is_none());
                // Startup migration must also leave the decorated value.
                assert!(
                    !migrate_plaintext_proxy_credentials_with(Some(&store), &credentials)
                        .unwrap()
                );
                assert_eq!(std::fs::read_to_string(&store).unwrap(), original);
            });
        }
    }
}

/// r3-r (review omtn-p3d-r15 [P2]): the page can be rendered while the
/// file holds a plain endpoint and the other writer then installs
/// TAB-only auth — with a TAB inside the HOST as well, so the safe
/// display is EMPTY. The runtime entry still resolves the same endpoint
/// and authenticates with the TAB bytes. Saving the old panel's echo
/// (which is not empty: the page still holds the endpoint it was shown)
/// must not be treated as a deliberate clear: `f533d0f` skipped the
/// guard because the PREFILL was empty, accepted the save and ran
/// `Forget` (this account + every other held endpoint).
#[test]
fn socks_blank_prefill_echo_never_clears_a_runtime_authenticated_endpoint() {
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember(&format!("{scheme}://other.invalid:1080"), "other:held");
            let endpoint = format!("{scheme}://proxy.invalid:1080");
            // Panel opened while the file carried a plain endpoint.
            std::fs::write(
                &store,
                format!(r#"{{"proxy_mode":"custom","proxy_url":"{endpoint}"}}"#),
            )
            .unwrap();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, endpoint);
            assert!(!view.needs_reentry, "{scheme}: a plain endpoint needs no re-entry");
            // Another writer: TAB-only auth, TAB in the host too.
            let original = format!(
                r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://\t:\t@pro\txy.invalid:1080"}}"#
            );
            std::fs::write(&store, &original).unwrap();
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: the literal runtime entry authenticates with the TAB bytes"
            );
            // A page opened NOW gets an empty address (the host cannot
            // be displayed) and the re-entry prompt.
            let reopened = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(reopened.url, "", "{scheme}: display cannot name that host");
            assert!(reopened.needs_reentry);
            // The ORIGINAL panel still holds the credential-free echo.
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_err();
            assert!(
                err.contains("cannot be read back"),
                "{scheme}: the unchanged echo must be refused, got {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap(),
                original,
                "{scheme}: the current file must be preserved byte for byte"
            );
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: the refused save must not clear the running account"
            );
            assert_eq!(
                credentials
                    .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("other:held"),
                "{scheme}: the refused save must not clear another endpoint"
            );
            // Explicitly re-entering the account is the requested repair.
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://fresh:pass@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some(("fresh".len(), "pass".len())))
            );
        });
    }
}

/// r3-r (review omtn-p3d-r15 [P2]): a page that got the Keep marker for
/// a normal account can outlive another writer replacing the file with
/// TAB-only auth. Reopening asks for re-entry, but saving the OLD marker
/// used to succeed: the readable file named the same endpoint, so
/// `verified_keep_credentials` returned the TAB account and the save
/// rewrote the file WITHOUT it. The live process kept authenticating,
/// but the only persistent copy was lost — the next start dialled
/// unauthenticated. Keep now refuses a stored value whose auth cannot be
/// safely prefilled; typed credentials and an explicit clear remain
/// legal, and an ordinary old file still supports Keep.
#[test]
fn socks_keep_is_refused_when_the_current_file_requires_reentry() {
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember(&format!("{scheme}://other.invalid:1080"), "other:held");
            // Page rendered while a normal account was stored.
            let view = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://current:disk@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                view.url,
                format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
            );
            // Another writer replaces it with TAB-only auth (no suffix).
            let original = format!(
                r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://\t:\t@proxy.invalid:1080"}}"#
            );
            std::fs::write(&store, &original).unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let reopened =
                proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert!(reopened.needs_reentry, "{scheme}: the file must ask for re-entry");
            // Saving the marker issued BEFORE the rewrite is refused.
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_err();
            assert!(
                err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
                "{scheme}: the old Keep marker must be refused, got {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap(),
                before,
                "{scheme}: the current file must be preserved byte for byte"
            );
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: the running process keeps its TAB authentication"
            );
            // The next start has empty memory: the file is the only copy
            // of that account, and it must still be there.
            let next_start = ProxyCredentials::default();
            assert_eq!(
                runtime_socks_account(&store, &next_start),
                ("proxy.invalid".into(), 1080, Some((1, 1))),
                "{scheme}: the refused Keep must leave the only persistent copy"
            );
            assert_eq!(
                credentials
                    .userinfo_for(&format!("{scheme}://other.invalid:1080"))
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("other:held"),
                "{scheme}: the refused Keep must not clear another endpoint"
            );
            // An explicit clear is still the user's decision.
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://:@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, None),
                "{scheme}: an explicit `:@` clear still saves"
            );
        });
        // Positive control: an ordinary (displayable) old account keeps
        // supporting Keep.
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            std::fs::write(
                &store,
                format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://current:disk@proxy.invalid:1080"}}"#
                ),
            )
            .unwrap();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_or_else(|e| panic!("{scheme}: an ordinary old file must Keep: {e}"));
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, Some(("current".len(), "disk".len())))
            );
        });
    }
}

/// r3-r (review omtn-p3d-r15 [P2]): the file drops an explicit `:1080`
/// and the account, while this process still remembers the canonical
/// endpoint's account. Keep must stay refused (the current CONFIG has no
/// usable credentials), but the hint must not claim "none are saved":
/// the account IS held, it is simply not enabled by the current file.
/// The stale memory entry must not be attached back to the config.
#[test]
fn socks_keep_reports_no_usable_credentials_instead_of_blaming_the_account() {
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let first = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://held:pass@proxy.invalid:1080"),
            )
            .unwrap();
            assert!(credentials
                .userinfo_for(&format!("{scheme}://proxy.invalid:1080"))
                .is_some());
            // Another writer: same endpoint, default-port spelling, no account.
            std::fs::write(
                &store,
                format!(r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://proxy.invalid"}}"#),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &first.url)
                .unwrap_err();
            assert!(
                err.starts_with(CREDENTIALS_UNAVAILABLE_PREFIX),
                "{scheme}: the definitely missing file account is a distinct class: {err}"
            );
            assert!(
                err.contains("no usable credentials"),
                "{scheme}: the hint must describe the current CONFIG: {err}"
            );
            assert!(
                !err.contains("none are saved"),
                "{scheme}: the account may still be held: {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
            assert!(
                credentials
                    .userinfo_for(&format!("{scheme}://proxy.invalid:1080"))
                    .is_some(),
                "{scheme}: a refused Keep must not touch memory"
            );
            assert_eq!(
                runtime_socks_account(&store, &credentials),
                ("proxy.invalid".into(), 1080, None),
                "{scheme}: the stale memory account must not be attached to the new spelling"
            );
        });
    }
}

/// r3-r (review omtn-p3d-r15 [P2]): an over-4096 rebuilt value was
/// diagnosed BEFORE the endpoint comparison, so a long credential on a
/// DIFFERENT endpoint told the user to shorten the short address they
/// had just submitted. The conflict is with the current file; only a
/// stored value that really names the echoed endpoint may ask for
/// shortening.
#[test]
fn socks_keep_overflow_is_only_blamed_on_the_echoed_endpoint() {
    for scheme in ["socks5", "socks5h"] {
        let long_userinfo = format!("user:{}", "a".repeat(5000));
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let first = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://held:pass@proxy.invalid:1080"),
            )
            .unwrap();
            std::fs::write(
                &store,
                format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://{long_userinfo}@other.invalid:1080"}}"#
                ),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &first.url)
                .unwrap_err();
            assert!(
                err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
                "{scheme}: another endpoint's long account is a Keep conflict: {err}"
            );
            assert!(
                !err.contains("shorten the host or the credentials"),
                "{scheme}: the page's short endpoint is not the problem: {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
        });
        // Same endpoint, ORIGINAL bytes at the cap and the rebuilt
        // endpoint+account over it (the file omits the default port):
        // the shortening guidance stays. r3-s: keep the raw input at 4096
        // so the failure really is the REBUILT layer — an over-cap
        // original now gets its own message.
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let first = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://held:pass@proxy.invalid:1080"),
            )
            .unwrap();
            // `scheme://` + userinfo + `@proxy.invalid` = 4096 bytes;
            // the canonical value adds `:1080` (and the echo's account).
            let userinfo = format!(
                "user:{}",
                "a".repeat(4096 - format!("{scheme}://").len() - "@proxy.invalid".len() - 5)
            );
            let stored = format!("{scheme}://{userinfo}@proxy.invalid");
            assert_eq!(stored.len(), proxy_tunnels::MAX_INPUT_BYTES);
            std::fs::write(
                &store,
                format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{stored}"}}"#
                ),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &first.url)
                .unwrap_err();
            assert!(
                err.contains("shorten the host or the credentials"),
                "{scheme}: this rebuilt endpoint+account really is over the cap: {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
        });
    }
}

/// r3-s (review omtn-p3d-r16 [P2]): a Keep echo of a file the page can
/// still display must name the limit that actually rejected the value.
/// Three measured shapes, all on the SAME canonical endpoint:
///   * legacy HTTP shorthand, original 4096, canonical endpoint+account
///     4101 → the rebuilt value is over the tunnel cap: ask to shorten;
///   * standard spelling with `:080`, original 4097, rebuilt 4096 → the
///     ORIGINAL bytes are over the shared cap even though the rebuilt
///     value fits: do not blame the account;
///   * the same original overflow with a SHORT account (4103 → 33):
///     the wording still names the original cap, which proves the
///     classification follows the raw bytes rather than the rebuilt
///     length.
///
/// Every case still refuses before writing: file bytes and the (empty)
/// in-memory store stay untouched.
#[test]
fn keep_length_guidance_names_the_limit_that_rejected_the_value() {
    // Case 1: legacy HTTP shorthand, no port in the file.
    // raw = "http:" + 4077-byte userinfo + "@proxy.invalid" = 4096;
    // canonical endpoint http://proxy.invalid:80 (23) + account = 4101.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let stored = format!("http:user:{}@proxy.invalid", "a".repeat(4072));
        assert_eq!(stored.len(), 4096);
        std::fs::write(
            &store,
            format!(r#"{{"proxy_mode":"custom","proxy_url":"{stored}"}}"#),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let err =
            proxy_config_set_with(Some(&store), &credentials, "custom", &view.url).unwrap_err();
        assert!(
            err.contains("shorten the host or the credentials"),
            "4096 raw → 4101 rebuilt is a rebuilt-overflow refusal: {err}"
        );
        assert!(
            !err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
            "the endpoint is determinable from the shorthand: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
        assert!(credentials
            .userinfo_for("http://proxy.invalid:80")
            .is_none());
    });

    // Case 2: full-length endpoint, port written `:080`. The original
    // is 4097, the canonical endpoint + account is exactly 4096.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let host = "a".repeat(4076);
        let stored = format!("http://user:pass@{host}:080");
        let canonical_with_auth = format!("http://user:pass@{host}:80");
        assert_eq!(stored.len(), 4097);
        assert_eq!(canonical_with_auth.len(), 4096);
        std::fs::write(
            &store,
            format!(r#"{{"proxy_mode":"custom","proxy_url":"{stored}"}}"#),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        let err =
            proxy_config_set_with(Some(&store), &credentials, "custom", &view.url).unwrap_err();
        assert!(
            err.contains("proxy URL exceeds the proxy parser's 4096-byte input limit"),
            "the ORIGINAL 4097 bytes are the layer over the cap: {err}"
        );
        assert!(
            !err.contains("endpoint with its credentials"),
            "the rebuilt value is 4096 and must not be blamed: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });

    // Case 3 (contrast): the same original overflow with a SHORT
    // account — raw 4103, rebuilt 33. The message still names the
    // original cap, so the raw byte count (not the rebuilt length)
    // decides the layer.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let stored = format!(
            "http://user:pass@proxy.invalid{}:080",
            "\t".repeat(4069)
        );
        assert_eq!(stored.len(), 4103);
        assert_eq!("http://user:pass@proxy.invalid:80".len(), 33);
        // JSON escapes the TAB bytes; the parsed value is the raw string.
        let json_url = stored.replace('\t', "\\t");
        std::fs::write(
            &store,
            format!(r#"{{"proxy_mode":"custom","proxy_url":"{json_url}"}}"#),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let err =
            proxy_config_set_with(Some(&store), &credentials, "custom", &view.url).unwrap_err();
        assert!(
            err.contains("proxy URL exceeds the proxy parser's 4096-byte input limit"),
            "a short rebuilt value must not hide the original overflow: {err}"
        );
        assert!(
            !err.contains("endpoint with its credentials"),
            "the rebuilt value here is 33 bytes: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });
}

/// r3-t (review omtn-p3d-r17 [P2]): the endpoint check must not add a
/// THIRD length limit on the transient spelling it builds. An HTTP
/// value with an explicitly empty userinfo at the original 4096-byte
/// cap still names `http://proxy.invalid:80` (23 bytes; 24 with the
/// `@`); the page's Keep names that same endpoint and the ordinary gate
/// accepts the stored bytes. The shorthand split spells the stored value
/// as `http://proxy.invalid:00…:80` (4097); the old
/// `analyze_custom_proxy_input(...).ok()` lost the endpoint at the raw
/// cap and reported `proxy credentials unverified` for a value both the
/// ordinary entry and the previous shell accepted.
///
/// Positive boundary: the Keep saves and keeps the file's explicit empty
/// HTTP account. Negative boundary: one byte over the original cap still
/// names the ORIGINAL limit and the address to shorten.
#[test]
fn keep_accepts_a_valid_value_at_the_original_cap_without_a_third_limit() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let endpoint = "http://proxy.invalid:80";
        let previous = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://previous@proxy.invalid:80",
        )
        .unwrap();
        assert_eq!(
            previous.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let zeros =
            "0".repeat(proxy_tunnels::MAX_INPUT_BYTES - "http:@proxy.invalid:80".len());
        let stored = format!("http:@proxy.invalid:{zeros}80");
        assert_eq!(stored.len(), proxy_tunnels::MAX_INPUT_BYTES);
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        // The ordinary entry accepts the stored bytes: canonical endpoint
        // plus the explicit empty account is 24 bytes.
        let inspected = inspect_custom_proxy_input(&stored).unwrap();
        assert_eq!(inspected.endpoint, endpoint);
        assert_eq!(inspected.userinfo.as_deref(), Some(""));
        let saved =
            proxy_config_set_with(Some(&store), &credentials, "custom", &previous.url)
                .expect("the Keep names a current, runnable HTTP endpoint and must save");
        assert_eq!(saved.mode, "custom");
        assert_eq!(read_proxy_config_at(Some(&store)).1, endpoint);
        assert_eq!(
            credentials
                .userinfo_for(endpoint)
                .map(|value| value.to_string())
                .as_deref(),
            Some("")
        );
    });

    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let previous = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://previous@proxy.invalid:80",
        )
        .unwrap();
        let zeros = "0"
            .repeat(proxy_tunnels::MAX_INPUT_BYTES + 1 - "http:@proxy.invalid:80".len());
        let stored = format!("http:@proxy.invalid:{zeros}80");
        assert_eq!(stored.len(), proxy_tunnels::MAX_INPUT_BYTES + 1);
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let err =
            proxy_config_set_with(Some(&store), &credentials, "custom", &previous.url)
                .unwrap_err();
        assert!(
            err.contains("proxy URL exceeds the proxy parser's 4096-byte input limit"),
            "the ORIGINAL bytes are the layer over the cap: {err}"
        );
        assert!(
            !err.contains("endpoint with its credentials"),
            "the endpoint is 23 bytes; the stored value is the layer: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });
}

/// r3-t (review omtn-p3d-r17 [P2]): endpoint extraction trims exactly
/// like the ordinary gate, while the two byte caps keep counting the
/// bytes the file carries (trim included). Same total length (4096) and
/// the same page Keep as the r3-s shorthand case — only the leading
/// space and one byte of the account differ. The trimmed locator names
/// `http://proxy.invalid:80`, so the refusal is the rebuilt-value
/// overflow ("shorten the host or the credentials"), not "check the
/// address".
///
/// The second block pins the trim ITSELF: the ordinary gate trims with
/// Rust's Unicode whitespace (`str::trim`), while the URL parser strips
/// only U+0000..=U+0020. A leading NBSP is therefore whitespace to the
/// gate but not to the parser, so the locator must apply the gate's own
/// trim before asking it.
///
/// The third block is item 1's second variant: the short-account value
/// plus four TABs (raw 4107, endpoint 23, rebuilt 33). Trimming must not
/// turn into a length exemption — the original byte count still names
/// the ORIGINAL limit.
#[test]
fn keep_endpoint_locator_trims_and_the_byte_attribution_does_not() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let stored = format!(" http:user:{}@proxy.invalid", "a".repeat(4071));
        assert_eq!(stored.len(), proxy_tunnels::MAX_INPUT_BYTES);
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
            .unwrap_err();
        assert!(
            err.contains("shorten the host or the credentials"),
            "the same endpoint, same length, one leading space: the rebuilt value is the layer: {err}"
        );
        assert!(
            !err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
            "the trimmed locator names the page's endpoint: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });

    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        // NBSP: Rust `trim` removes it, the URL parser does not. Same
        // endpoint, same Keep and same 4096 total — only the first
        // character differs from the block above.
        let stored = format!("\u{a0}http:user:{}@proxy.invalid", "a".repeat(4070));
        assert_eq!(stored.len(), proxy_tunnels::MAX_INPUT_BYTES);
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
            .unwrap_err();
        assert!(
            err.contains("shorten the host or the credentials"),
            "the ordinary gate trims Unicode whitespace; the locator must too: {err}"
        );
        assert!(
            !err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
            "the gate's trim names the page's endpoint: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });

    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let stored = format!(
            "http://user:pass@proxy.invalid{}:080",
            "\t".repeat(4073)
        );
        assert_eq!(stored.len(), 4107);
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
            .unwrap_err();
        assert!(
            err.contains("proxy URL exceeds the proxy parser's 4096-byte input limit"),
            "the original 4107 bytes are the layer over the cap: {err}"
        );
        assert!(
            !err.contains("endpoint with its credentials"),
            "the canonical endpoint+account is 33 bytes: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
    });
}

/// r3-t (review omtn-p3d-r17 [P2]): a stored shorthand whose authority
/// has no host (`@` immediately followed by `/`) must stay "unverified".
/// The URL parser rejects the original with "empty host"; rebuilding it
/// as `http:///proxy.invalid` must not let the path text become the host
/// and match the page's Keep. Shortening the account cannot repair a
/// missing host, so the original-limit wording would send the user the
/// wrong way. File and both memory accounts stay untouched.
#[test]
fn keep_refuses_a_shorthand_whose_authority_has_no_host() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let endpoint = "http://proxy.invalid:80";
        credentials.remember(endpoint, "held-in-process");
        credentials.remember("http://secondary.invalid:80", "other-held");
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": endpoint}).to_string(),
        )
        .unwrap();
        let previous = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            previous.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        let stored = format!("http:{}@/proxy.invalid", "a".repeat(4096));
        assert_eq!(stored.len(), 4116);
        assert!(
            url::Url::parse(&stored).is_err(),
            "the credential-bearing original names no host"
        );
        std::fs::write(
            &store,
            serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
        )
        .unwrap();
        let before = std::fs::read_to_string(&store).unwrap();
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &previous.url)
            .unwrap_err();
        assert!(
            err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
            "the stored value cannot be tied to the page endpoint: {err}"
        );
        assert!(
            !err.contains("4096-byte input limit"),
            "this is a missing host, not a length problem: {err}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
        assert_eq!(
            credentials
                .userinfo_for(endpoint)
                .map(|value| value.to_string())
                .as_deref(),
            Some("held-in-process")
        );
        assert_eq!(
            credentials
                .userinfo_for("http://secondary.invalid:80")
                .map(|value| value.to_string())
                .as_deref(),
            Some("other-held")
        );
    });
}

/// r3-u (review omtn-p3d-r18 [P2]): a stored HTTP shorthand whose TAB
/// the URL parser deletes, `http:/\t/demo:sample=@proxy.invalid:0…80`.
/// The parser reads a host and an account, but neither byte locator can
/// point at the account bytes, so the value can never be kept. The
/// 4096-byte row must ask for re-entry; the 4097-byte row differs only
/// by one leading zero in the port and must give the SAME prompt —
/// `029b8fe` handed the credential-bearing string to the endpoint rule,
/// which only reads host/port, succeeded, and then blamed the original
/// 4096-byte limit. Shortening the address cannot recover the account,
/// so both refusals keep the file and both endpoints' memory accounts.
#[test]
fn keep_refuses_a_stored_account_the_original_bytes_cannot_locate() {
    let endpoint = "http://proxy.invalid:80";
    let other = "http://secondary.invalid:80";
    for length in [
        proxy_tunnels::MAX_INPUT_BYTES,
        proxy_tunnels::MAX_INPUT_BYTES + 1,
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember(endpoint, "held");
            credentials.remember(other, "other");
            let prefix = "http:/\t/demo:sample=@proxy.invalid:";
            let stored = format!("{prefix}{}80", "0".repeat(length - prefix.len() - 2));
            assert_eq!(stored.len(), length);
            let parsed = url::Url::parse(&stored).unwrap();
            assert_eq!(parsed.host_str(), Some("proxy.invalid"));
            assert!(protocol_userinfo(&parsed).is_some());
            assert!(split_stored_userinfo(&stored).is_none());
            std::fs::write(
                &store,
                serde_json::json!({"proxy_mode": "custom", "proxy_url": stored}).to_string(),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert!(view.needs_reentry, "raw {length}: the account cannot be kept");
            assert_eq!(
                view.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80"),
                "raw {length}: the same endpoint is displayed with the Keep marker"
            );
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_err();
            assert!(
                err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX),
                "raw {length}: an unreadable account must ask for re-entry: {err}"
            );
            assert!(
                !err.contains("4096-byte input limit"),
                "raw {length}: the account, not the length, is the problem: {err}"
            );
            assert!(
                !err.contains("shorten the host or the credentials"),
                "raw {length}: shortening cannot recover the account: {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
            assert_eq!(
                credentials
                    .userinfo_for(endpoint)
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("held")
            );
            assert_eq!(
                credentials
                    .userinfo_for(other)
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("other")
            );
        });
    }
}

/// r3-r (review omtn-p3d-r15 [P2]): when the file is readable and
/// unchanged but the PAGE's own edit (a different host with the Keep
/// marker) is refused, the shell must not claim the saved setting
/// changed or could not be re-read — that sends the user to reopen a
/// panel that is already showing the truth. The hint asks them to check
/// the current address instead.
#[test]
fn socks_keep_rejection_for_the_pages_edit_does_not_claim_the_file_changed() {
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://held:pass@proxy.invalid:1080"),
            )
            .unwrap();
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@other.invalid:1080"),
            )
            .unwrap_err();
            assert!(err.starts_with(CREDENTIALS_UNVERIFIED_PREFIX), "{scheme}: {err}");
            assert!(
                err.contains("check the address"),
                "{scheme}: the hint must point at the current setting: {err}"
            );
            assert!(
                !err.contains("changed"),
                "{scheme}: the file did not change — do not say it did: {err}"
            );
            assert_eq!(std::fs::read_to_string(&store).unwrap(), before);
            assert_eq!(
                credentials
                    .userinfo_for(&format!("{scheme}://proxy.invalid:1080"))
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("held:pass")
            );
        });
    }
}

/// r3-q (review omtn-p3d-r14 [P2]): the documented repair for TAB-only
/// auth is typing an explicit empty userinfo (`:@`, or a bare `@`) at the
/// same endpoint. It must mean CLEAR authentication: the persisted value
/// loses the userinfo and the WS entrance gets `socks_credentials() ==
/// None`. The old generic branch remembered `":"`, which put tokio-socks
/// on its password path with empty strings (always refused by its
/// 1..=255-byte requirement). A literal `***` and an explicit empty
/// PASSWORD (`user:`) keep their separate, older behaviour.
#[test]
fn typed_explicit_empty_socks_auth_clears_tab_only_credentials() {
    for scheme in ["socks5", "socks5h"] {
        for typed in [":@", "@"] {
            with_temp_store(|store| {
                let credentials = ProxyCredentials::default();
                let original = format!(
                    r#"{{"proxy_mode":"custom","proxy_url":"{scheme}://\t:\t@proxy.invalid:1080"}}"#
                );
                std::fs::write(&store, &original).unwrap();
                let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
                assert!(view.needs_reentry, "{scheme}{typed}");
                assert_eq!(view.url, format!("{scheme}://proxy.invalid:1080"));
                let saved = proxy_config_set_with(
                    Some(&store),
                    &credentials,
                    "custom",
                    &format!("{scheme}://{typed}proxy.invalid:1080"),
                )
                .unwrap_or_else(|e| {
                    panic!("{scheme}{typed}: the documented clear must save: {e}")
                });
                let endpoint = format!("{scheme}://proxy.invalid:1080");
                assert_eq!(read_proxy_config_at(Some(&store)).1, endpoint, "{scheme}{typed}");
                assert_eq!(
                    runtime_socks_account(&store, &credentials),
                    ("proxy.invalid".into(), 1080, None),
                    "{scheme}{typed}: the WS entrance must NOT enter password auth"
                );
                assert_eq!(saved.url, endpoint, "{scheme}{typed}: no Keep marker");
                assert!(
                    !saved.url.contains(CREDENTIALS_KEEP_TOKEN) && !saved.url.contains("***"),
                    "{scheme}{typed}: {}",
                    saved.url
                );
                assert!(credentials.userinfo_for(&endpoint).is_none());
            });
        }
    }
}

/// r3-o (review omtn-p3d-r12 [P2]): a SOCKS old value with an EXPLICIT
/// EMPTY userinfo (`:@`) has no account the URL parser can read. The
/// new SOCKS display used to turn it into `***@`, and feeding that page
/// value back to the save entry recorded `***` as the username — a
/// literal account the user never typed. The page must get the
/// credential-free address (saving it means "no credentials"). This
/// test also pins the two neighbours that must NOT change: a true Keep
/// echo keeps the held credentials, and a hand-typed literal `***` is an
/// ordinary account (the `271c01e` complete-userinfo equality is
/// covered by `a_real_account_starting_with_the_keep_token_saves_in_full`).
#[test]
fn socks_explicit_empty_auth_prefill_is_not_saved_as_an_account() {
    // Read the old value, then hand the page's own prefill back to save.
    for (stored, endpoint) in [
        ("socks5://:@proxy.invalid:1080", "socks5://proxy.invalid:1080"),
        ("socks5h://:@proxy.invalid:1080", "socks5h://proxy.invalid:1080"),
        ("socks5://:@proxy.invalid:", "socks5://proxy.invalid:1080"),
    ] {
        with_temp_store(|store| {
            std::fs::write(
                &store,
                format!(r#"{{"proxy_mode":"custom","proxy_url":"{stored}"}}"#),
            )
            .unwrap();
            let credentials = ProxyCredentials::default();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, endpoint, "{stored}: no invented account");
            assert!(!view.url.contains("***"), "{stored}: {}", view.url);
            let saved = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
                .unwrap_or_else(|e| panic!("{stored}: the prefill must save: {e}"));
            assert_eq!(saved.url, endpoint, "{stored}");
            assert_eq!(read_proxy_config_at(Some(&store)).1, endpoint, "{stored}");
            assert!(
                credentials.userinfo_for(endpoint).is_none(),
                "{stored}: the display must not become a literal `***` account"
            );
        });
    }
    // A true Keep echo still keeps what this process holds.
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let endpoint = format!("{scheme}://proxy.invalid:1080");
            let first = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://held:pass@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                first.url,
                format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
            );
            let second =
                proxy_config_set_with(Some(&store), &credentials, "custom", &first.url).unwrap();
            assert_eq!(second.url, first.url, "{scheme}: a Keep echo is stable");
            assert_eq!(
                credentials
                    .userinfo_for(&endpoint)
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("held:pass"),
                "{scheme}: Keep must not replace the held credentials"
            );
        });
    }
    // A literal `***` typed by the user replaces the held account.
    for scheme in ["socks5", "socks5h"] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            let endpoint = format!("{scheme}://proxy.invalid:1080");
            credentials.remember(&endpoint, "previous:held");
            let view = proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                &format!("{scheme}://***@proxy.invalid:1080"),
            )
            .unwrap();
            assert_eq!(
                view.url,
                format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:1080")
            );
            assert_eq!(
                credentials
                    .userinfo_for(&endpoint)
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("***"),
                "{scheme}: a literal `***` username must be remembered as typed"
            );
        });
    }
}

use super::*;

// ─── r3-j (review omtn-p3d-r7 [P2]) ────────────────────────────────────

/// The save and device-override entries must consume the SAME credential
/// attribution. Each shorthand below validates under the URL parser and
/// parses under the tunnel once canonicalized, but has no
/// splitter-visible leading `://userinfo@`; the old save re-split the
/// raw string, took the `None` arm, reported success and FORGOT the
/// credentials — even clearing ones already held.
#[test]
fn shorthand_credentials_survive_the_save_and_override_entries_alike() {
    let keep = |host: &str| format!("http://{CREDENTIALS_KEEP_TOKEN}@{host}");
    let variants = [
        (
            "http:/demo:sample@proxy.invalid",
            "http://proxy.invalid:80",
            keep("proxy.invalid:80"),
            "http://***@proxy.invalid:80",
        ),
        (
            "http:\\demo:sample@proxy.invalid",
            "http://proxy.invalid:80",
            keep("proxy.invalid:80"),
            "http://***@proxy.invalid:80",
        ),
        (
            "http:////demo:sample@proxy.invalid",
            "http://proxy.invalid:80",
            keep("proxy.invalid:80"),
            "http://***@proxy.invalid:80",
        ),
        (
            "http:demo:sample@[::1]",
            "http://[::1]:80",
            // Page display keeps the URL parser's bracketed host; the
            // tunnel's own `display` field (used in WS errors) prints
            // the bare IPv6 host.
            keep("[::1]:80"),
            "http://***@::1:80",
        ),
    ];
    for (raw, stored, shown, tunnel_display) in variants {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember("http://elsewhere.invalid:80", "old:secret");
            let view = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_or_else(|e| panic!("{raw}: the save entry must accept it: {e}"));
            assert_eq!(view.url, shown, "{raw}: page display");
            assert_eq!(
                read_proxy_config_at(Some(&store)),
                ("custom".to_string(), stored.to_string()),
                "{raw}: disk keeps the credential-free canonical endpoint"
            );
            let on_disk = std::fs::read_to_string(&store).unwrap();
            assert!(
                !on_disk.contains("demo") && !on_disk.contains("sample"),
                "{raw}: credentials reached the file: {on_disk}"
            );
            let expected_effective = stored.replacen("http://", "http://demo:sample@", 1);
            assert_eq!(
                effective_proxy_url(stored, &credentials),
                expected_effective,
                "{raw}: the saved endpoint must dial WITH its credentials"
            );
            assert!(
                parse_custom_proxy_url(&expected_effective).is_some(),
                "{raw}: the effective URL must pass the runtime gate"
            );
            assert_eq!(
                credentials
                    .userinfo_for(stored)
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("demo:sample"),
                "{raw}: the save must remember what it accepted"
            );
            assert!(
                credentials.userinfo_for("http://elsewhere.invalid:80").is_some(),
                "{raw}: a successful save must not clear other credentials"
            );
            // The device-override entry consumes the same attribution:
            // the RAW value parses to the tunnel view WITH auth.
            let overridden = parse_custom_proxy_url(raw).unwrap_or_else(|| {
                panic!("{raw}: the device-override entry must accept it")
            });
            assert_eq!(overridden.display, tunnel_display, "{raw}");
        });
    }
}

/// r3-k (review omtn-p3d-r8 [P2]): a password ending in `=` must keep
/// its ORIGINAL byte. The old shorthand fallback took the URL parser's
/// serialization (`sample%3D`), so the proxy received a different
/// password than the standard spelling of the same URL.
#[test]
fn shorthand_credential_bytes_keep_a_trailing_equals() {
    for raw in [
        "http:/demo:sample=@proxy.invalid",
        "http:\\demo:sample=@proxy.invalid",
        "http:////demo:sample=@proxy.invalid",
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_or_else(|e| panic!("{raw}: the save entry must accept it: {e}"));
            assert_eq!(
                read_proxy_config_at(Some(&store)).1,
                "http://proxy.invalid:80"
            );
            assert_eq!(
                credentials
                    .userinfo_for("http://proxy.invalid:80")
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("demo:sample="),
                "{raw}: the trailing `=` must survive as typed"
            );
            let effective = effective_proxy_url("http://proxy.invalid:80", &credentials);
            assert_eq!(effective, "http://demo:sample=@proxy.invalid:80", "{raw}");
            // The standard spelling is the control: the complete tunnel
            // authentication value (ProxyUrl equality covers the Basic
            // bytes and the socks pair) must be identical.
            let standard = ProxyUrl::parse("http://demo:sample=@proxy.invalid:80").unwrap();
            assert_eq!(
                ProxyUrl::parse(&effective).unwrap(),
                standard,
                "{raw}: saved effective value differs from the standard spelling"
            );
            assert_eq!(
                parse_custom_proxy_url(raw).unwrap(),
                standard,
                "{raw}: the device-override entry must see the same auth bytes"
            );
        });
    }
}

/// r3-l (review omtn-p3d-r9 [P2]): WHATWG deletes ASCII TAB/newline
/// before walking the authority. With a TAB between the shorthand
/// separators (`http://` + `\` + TAB + `/demo:sample=@proxy.invalid`)
/// the parser sees credentials, but the byte locator stops at the TAB
/// and cannot point at the original bytes. The old fallback used the
/// parser's serialization, so the proxy received `demo:sample%3D` (and
/// `***` without the explicit empty-password colon). Both entries must
/// REFUSE the shape; nothing on disk or in memory may change.
#[test]
fn tab_separated_shorthand_credentials_are_refused_not_rewritten() {
    for raw in [
        "http://\\\t/demo:sample=@proxy.invalid",
        "http://\\\t/***:@proxy.invalid",
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember("http://proxy.invalid:80", "previous:held");
            let before = std::fs::read_to_string(&store).unwrap_or_default();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "{raw}: unexpected error: {err}"
            );
            assert!(
                !err.contains("sample") && !err.contains("***"),
                "{raw}: the refusal must not echo the input: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap_or_default(),
                before,
                "{raw}: a refused save must not rewrite the file"
            );
            assert_eq!(
                credentials
                    .userinfo_for("http://proxy.invalid:80")
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("previous:held"),
                "{raw}: a refused save must not touch held credentials"
            );
            assert!(
                parse_custom_proxy_url(raw).is_none(),
                "{raw}: the device-override entry must refuse the same value"
            );
        });
    }
}

/// r3-m (review omtn-p3d-r10 [P2]): the r3-l TAB refusal relied on the
/// URL parser's reconstructed userinfo, but an explicit EMPTY user and
/// EMPTY password (`:`) is folded away there. WHATWG deletes the TAB
/// before walking the authority, so `http://\<TAB>/:@proxy.invalid`
/// had parser-visible authentication the byte locator could not point
/// at; the old save reported success with no marker and `Forget`
/// erased the credentials of BOTH remembered endpoints, and the device
/// override produced an unauthenticated proxy. The refusal now also
/// checks whether the parser's authority contains a userinfo
/// terminator; removing the whole userinfo still allows a clear.
#[test]
fn tab_separated_empty_auth_is_refused_and_keeps_other_credentials() {
    for raw in [
        "http://\\\t/:@proxy.invalid",
        "http://\t/:@proxy.invalid",
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            // A baseline save gives the comparison a real disk value.
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                "http://previous:held@proxy.invalid:80",
            )
            .expect("baseline save");
            credentials.remember("http://other.invalid:81", "other:held");
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "{raw}: unexpected error: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap(),
                before,
                "{raw}: a refused save must not rewrite the file"
            );
            // The defect forgot EVERY held endpoint, not just this one.
            for (endpoint, expected) in [
                ("http://proxy.invalid:80", "previous:held"),
                ("http://other.invalid:81", "other:held"),
            ] {
                assert_eq!(
                    credentials
                        .userinfo_for(endpoint)
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some(expected),
                    "{raw}: a refused save must not clear {endpoint}"
                );
            }
            // Device override: same gate, no unauthenticated proxy.
            assert!(
                parse_custom_proxy_url(raw).is_none(),
                "{raw}: the device-override entry must refuse the same value"
            );
        });
    }
    // The standard spelling still records the single-byte `:` userinfo.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://:@proxy.invalid",
        )
        .expect("the standard spelling is a real explicit-empty credential");
        assert_eq!(
            credentials
                .userinfo_for("http://proxy.invalid:80")
                .map(|value| value.to_string())
                .as_deref(),
            Some(":")
        );
    });
    // Removing the whole userinfo is still a valid clear.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        credentials.remember("http://proxy.invalid:80", "previous:held");
        credentials.remember("http://other.invalid:81", "other:held");
        let view = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://\\\t/proxy.invalid:80",
        )
        .expect("a value with no userinfo must still save");
        assert_eq!(view.url, "http://proxy.invalid:80");
        assert!(
            credentials.userinfo_for("http://proxy.invalid:80").is_none(),
            "an explicit credential-free URL clears the held credentials"
        );
    });
}

/// r3-n (review omtn-p3d-r11 [P2]): the URL library trims leading and
/// trailing U+0000..=U+0020 before parsing, but `protocol_authority_has_userinfo`
/// only dropped TAB/newline. A leading U+0001 therefore hid the scheme
/// from the outer walk while `Url::parse` saw the real URL; an explicit
/// empty userinfo (`:`) was folded away by `username()/password()`, the
/// input passed as "no credentials", and the successful save forgot
/// EVERY held endpoint. The outer check now preprocesses the input
/// exactly like the library. The refusal must leave the file and both
/// endpoints' credentials untouched, and the device-override entry must
/// refuse the same string.
#[test]
fn a_leading_c0_control_cannot_hide_an_explicit_empty_auth() {
    for raw in [
        "\u{1}http://\\\t/:@proxy.invalid",
        "\u{1}http://\t/:@proxy.invalid",
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                "http://previous:held@proxy.invalid:80",
            )
            .expect("baseline save");
            credentials.remember("http://other.invalid:81", "other:held");
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "{raw:?}: unexpected error: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap(),
                before,
                "{raw:?}: a refused save must not rewrite the file"
            );
            for (endpoint, expected) in [
                ("http://proxy.invalid:80", "previous:held"),
                ("http://other.invalid:81", "other:held"),
            ] {
                assert_eq!(
                    credentials
                        .userinfo_for(endpoint)
                        .map(|value| value.to_string())
                        .as_deref(),
                    Some(expected),
                    "{raw:?}: a refused save must not clear {endpoint}"
                );
            }
            assert!(
                parse_custom_proxy_url(raw).is_none(),
                "{raw:?}: the device-override entry must refuse the same value"
            );
        });
    }
}

/// r3-k: `***:` is a REAL account with an explicit empty password, not
/// a keep request. The old shorthand dropped the empty-password colon
/// (`url::Url::password()` is None), producing `***` and silently
/// KEEPING the previously held account. Both shapes must now replace it
/// with the literal `***` username.
#[test]
fn an_explicit_empty_password_is_not_the_keep_marker() {
    for raw in [
        "http://***:@proxy.invalid",
        "http:\\***:@proxy.invalid",
        "http:/***:@proxy.invalid",
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember("http://proxy.invalid:80", "previous:held");
            let view = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
                .unwrap_or_else(|e| panic!("{raw}: explicit empty password must save: {e}"));
            assert_eq!(
                view.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80"),
                "{raw}: the shell still hides whatever it now holds"
            );
            assert_eq!(
                credentials
                    .userinfo_for("http://proxy.invalid:80")
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("***:"),
                "{raw}: the explicit empty password must replace the old account"
            );
            let effective = effective_proxy_url("http://proxy.invalid:80", &credentials);
            assert_eq!(effective, "http://***:@proxy.invalid:80", "{raw}");
            assert_eq!(
                ProxyUrl::parse(&effective).unwrap(),
                ProxyUrl::parse("http://***:@proxy.invalid:80").unwrap(),
                "{raw}: the tunnel must see username `***` with an empty password"
            );
            assert_eq!(
                parse_custom_proxy_url(raw).unwrap(),
                ProxyUrl::parse("http://***:@proxy.invalid:80").unwrap(),
                "{raw}: the device override must agree"
            );
        });
    }
}

/// r3-k: the page's Keep marker is the reserved token, not `***`. A
/// literal `***` is an ordinary username (and `***:` an ordinary empty
/// password) and must replace the held account; only the reserved token
/// — including through a shorthand shape — reuses it.
#[test]
fn the_reserved_keep_token_is_the_only_page_marker() {
    // A plain `***` replaces the held account instead of reusing it.
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        credentials.remember("http://proxy.invalid:80", "previous:held");
        proxy_config_set_with(Some(&store), &credentials, "custom", "http://***@proxy.invalid")
            .unwrap();
        assert_eq!(
            credentials
                .userinfo_for("http://proxy.invalid:80")
                .map(|value| value.to_string())
                .as_deref(),
            Some("***"),
            "a literal `***` username must be remembered as typed"
        );
        assert_eq!(
            effective_proxy_url("http://proxy.invalid:80", &credentials),
            "http://***@proxy.invalid:80"
        );
    });
    // …while the reserved page token is the ONE Keep marker, through the
    // same shorthand shape, decided under the write lock.
    for raw in [
        format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid"),
        format!("http:/{CREDENTIALS_KEEP_TOKEN}@proxy.invalid"),
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            credentials.remember("http://proxy.invalid:80", "held:pass");
            // r3-q: Keep is only accepted against a readable stored
            // custom config for this endpoint — seed it exactly like the
            // shell's own save-then-echo flow.
            std::fs::write(
                &store,
                r#"{"proxy_mode":"custom","proxy_url":"http://proxy.invalid:80"}"#,
            )
            .unwrap();
            let view = proxy_config_set_with(Some(&store), &credentials, "custom", &raw)
                .unwrap();
            assert_eq!(
                view.url,
                format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
            );
            assert_eq!(
                read_proxy_config_at(Some(&store)).1,
                "http://proxy.invalid:80"
            );
            assert_eq!(
                effective_proxy_url("http://proxy.invalid:80", &credentials),
                "http://held:pass@proxy.invalid:80",
                "the keep marker must not replace the held credentials"
            );
        });
    }
}

/// r3-l (review omtn-p3d-r9 [P2]): every value a successful save hands
/// the page must be saveable again. The Keep echo is an OPERATION on
/// the endpoint it names, so its fixed token is stripped before the raw
/// cap — while both length rules stay: the endpoint inside the echo is
/// capped at 4 KiB raw, and the rebuilt endpoint+held credentials by
/// the tunnel cap. The review's shape: a 4090-byte authenticated
/// address whose echo is 4112 bytes.
#[test]
fn the_keep_echo_of_an_accepted_address_can_be_saved_again() {
    let fill = 4090 - "http://".len() - "a:b@".len() - ".invalid:80".len();
    let raw = format!("http://a:b@{}.invalid:80", "a".repeat(fill));
    assert_eq!(raw.len(), 4090);
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let first = proxy_config_set_with(Some(&store), &credentials, "custom", &raw)
            .unwrap_or_else(|e| panic!("the 4090-byte address must save: {e}"));
        let endpoint = read_proxy_config_at(Some(&store)).1;
        assert_eq!(endpoint.len(), raw.len() - "a:b@".len());
        let echo = first.url.clone();
        assert_eq!(
            echo,
            format!(
                "http://{CREDENTIALS_KEEP_TOKEN}@{}",
                &endpoint["http://".len()..]
            )
        );
        assert_eq!(
            echo.len(),
            endpoint.len() + CREDENTIALS_KEEP_TOKEN.len() + 1
        );
        assert!(
            echo.len() > proxy_tunnels::MAX_INPUT_BYTES,
            "the echo is the over-cap case the review measured"
        );
        let second = proxy_config_set_with(Some(&store), &credentials, "custom", &echo)
            .unwrap_or_else(|e| panic!("the shell's own echo must be accepted: {e}"));
        assert_eq!(second.url, echo, "a second save must not change the echo");
        assert_eq!(read_proxy_config_at(Some(&store)).1, endpoint);
        assert_eq!(
            credentials
                .userinfo_for(&endpoint)
                .map(|value| value.to_string())
                .as_deref(),
            Some("a:b"),
            "the credentials must survive the round trip"
        );
        assert_eq!(
            effective_proxy_url(&endpoint, &credentials),
            raw,
            "the dialed value must be byte-identical to the accepted address"
        );
    });
    // Rule 1: the endpoint inside the echo keeps the raw 4 KiB bound.
    let over_host = "h".repeat(proxy_tunnels::MAX_INPUT_BYTES);
    let over_echo = format!("http://{CREDENTIALS_KEEP_TOKEN}@{over_host}:80");
    with_temp_store(|store| {
        let err = proxy_config_set_with(
            Some(&store),
            &ProxyCredentials::default(),
            "custom",
            &over_echo,
        )
        .unwrap_err();
        assert!(
            err.contains("4096-byte"),
            "the raw cap must still apply to the endpoint: {err}"
        );
    });
    // Rule 2: the rebuilt endpoint + held credentials keeps the
    // tunnel's own 4 KiB cap (an endpoint at the cap cannot also carry
    // these credentials).
    let fill = proxy_tunnels::MAX_INPUT_BYTES - "http://".len() - ".invalid:80".len();
    let endpoint = format!("http://{}.invalid:80", "a".repeat(fill));
    assert_eq!(endpoint.len(), proxy_tunnels::MAX_INPUT_BYTES);
    let echo = format!(
        "http://{CREDENTIALS_KEEP_TOKEN}@{}",
        &endpoint["http://".len()..]
    );
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        credentials.remember(&endpoint, "a:b");
        // r3-q: Keep needs the readable current file to name the same
        // endpoint. This endpoint is AT the cap, so it cannot be produced
        // by a save that carries credentials — write the stored state
        // directly.
        std::fs::write(
            &store,
            format!(r#"{{"proxy_mode":"custom","proxy_url":"{endpoint}"}}"#),
        )
        .unwrap();
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &echo)
            .unwrap_err();
        assert!(
            err.contains("with its credentials"),
            "the rebuilt-value cap must still apply: {err}"
        );
    });
}

/// r3-m (review omtn-p3d-r10 [P2]): the reserved token is a Keep
/// OPERATION only when it is the COMPLETE outer userinfo. A real account
/// that merely starts with the token (`TOKEN@example:pass`) must take
/// the ordinary save path with its original bytes — the r3-l prefix
/// match read it as an echo and refused the global save, while the
/// device override and the parent version kept the full credentials.
#[test]
fn a_real_account_starting_with_the_keep_token_saves_in_full() {
    let raw = format!("http://{CREDENTIALS_KEEP_TOKEN}@example:pass@proxy.invalid");
    let account = format!("{CREDENTIALS_KEEP_TOKEN}@example:pass");
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        credentials.remember("http://proxy.invalid:80", "prior:held");
        let view = proxy_config_set_with(Some(&store), &credentials, "custom", &raw)
            .unwrap_or_else(|e| panic!("the real account must save: {e}"));
        let endpoint = read_proxy_config_at(Some(&store)).1;
        assert_eq!(endpoint, "http://proxy.invalid:80");
        assert_eq!(
            credentials
                .userinfo_for(&endpoint)
                .map(|value| value.to_string())
                .as_deref(),
            Some(account.as_str()),
            "the complete account replaces the held password"
        );
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80"),
            "authentication is confirmed, so the page still sees the marker"
        );
        // Device override: the same original bytes, never a Keep echo.
        assert_eq!(
            parse_custom_proxy_url(&raw),
            Some(
                ProxyUrl::parse(&format!(
                    "http://{CREDENTIALS_KEEP_TOKEN}@example:pass@proxy.invalid:80"
                ))
                .unwrap()
            ),
            "the override entry must carry the full account"
        );
        // The true Keep echo (token as the ONLY userinfo) still keeps
        // exactly what the save above published.
        let kept = proxy_config_set_with(Some(&store), &credentials, "custom", &view.url)
            .unwrap_or_else(|e| panic!("the shell's own echo must still save: {e}"));
        assert_eq!(kept.url, view.url);
        assert_eq!(
            credentials
                .userinfo_for(&endpoint)
                .map(|value| value.to_string())
                .as_deref(),
            Some(account.as_str())
        );
    });
}

/// r3-m (review omtn-p3d-r10 [P2]): the r3-l strip accepted a token
/// followed by a separator, producing `http:///proxy.invalid` that the
/// URL parser repairs into a valid host — so a broken edit saved
/// successfully with the held credentials. The parent refused `empty
/// host`. The raw authority must name a host before the token is
/// subtracted; a refusal changes nothing on disk or in memory.
#[test]
fn a_keep_echo_without_a_host_is_refused_and_changes_nothing() {
    // r3-n (review omtn-p3d-r11 [P2]): a TAB (or CR/LF) in the
    // "host" position is deleted by the URL parser before it walks the
    // authority. The raw non-empty check accepted it, and subtracting
    // the token first produced `http:///proxy.invalid` — a host the
    // parser repairs into a valid address. The TAGGED original now has
    // to parse with a host, so the same `empty host` refusal applies.
    for raw in [
        format!("http://{CREDENTIALS_KEEP_TOKEN}@/proxy.invalid:80"),
        format!("http://{CREDENTIALS_KEEP_TOKEN}@\\proxy.invalid:80"),
        format!("http://{CREDENTIALS_KEEP_TOKEN}@\t/proxy.invalid:80"),
        format!("http://{CREDENTIALS_KEEP_TOKEN}@\t\\proxy.invalid:80"),
    ] {
        with_temp_store(|store| {
            let credentials = ProxyCredentials::default();
            proxy_config_set_with(
                Some(&store),
                &credentials,
                "custom",
                "http://u:p@proxy.invalid:80",
            )
            .expect("baseline save");
            let before = std::fs::read_to_string(&store).unwrap();
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", &raw)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX) && err.contains("empty host"),
                "{raw}: the parent's empty-host refusal: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&store).unwrap(),
                before,
                "{raw}: a refused save must not rewrite the file"
            );
            assert_eq!(
                credentials
                    .userinfo_for("http://proxy.invalid:80")
                    .map(|value| value.to_string())
                    .as_deref(),
                Some("u:p"),
                "{raw}: a refused save must not touch held credentials"
            );
            assert!(
                parse_custom_proxy_url(&raw).is_none(),
                "{raw}: the device-override entry must refuse the same value"
            );
        });
    }
}

/// r3-l (review omtn-p3d-r9 [P2]): the expanded IPv6 spelling with an
/// explicit port is a normal input, not a value to drop. A save
/// normalizes it to the URL parser's compressed form; the credentials
/// stay attached to the same address and the tunnel view the
/// device-override entry produces matches what the saved endpoint will
/// dial.
#[test]
fn an_expanded_ipv6_endpoint_saves_compressed_and_dials_the_same_address() {
    let raw = "http://u:p@[2001:0DB8:0:0:0:0:0:1]:8080";
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let view = proxy_config_set_with(Some(&store), &credentials, "custom", raw)
            .unwrap_or_else(|e| panic!("expanded IPv6 must save: {e}"));
        let stored = read_proxy_config_at(Some(&store)).1;
        assert_eq!(stored, "http://[2001:db8::1]:8080");
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@[2001:db8::1]:8080")
        );
        let effective = effective_proxy_url(&stored, &credentials);
        assert_eq!(effective, "http://u:p@[2001:db8::1]:8080");
        let saved_view = ProxyUrl::parse(&effective).unwrap();
        assert_eq!(saved_view.host(), "2001:db8::1");
        assert_eq!(saved_view.port(), 8080);
        assert_eq!(
            parse_custom_proxy_url(raw).unwrap(),
            saved_view,
            "the device-override entry must name the same address and auth"
        );
    });
}

/// `demo:sample@proxy.invalid` parses with scheme `demo`; the old error
/// interpolated that parsed scheme, so the account reached the settings
/// page's verbatim error text. An unknown scheme may list only the
/// supported protocols.
#[test]
fn unsupported_scheme_errors_never_echo_input_fragments() {
    with_temp_store(|store| {
        for raw in ["demo:sample@proxy.invalid", "alice:s3cret@proxy.invalid"] {
            let err = proxy_config_set_at(Some(&store), "custom", raw).unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "{raw}: {err}"
            );
            assert!(
                !err.contains("demo") && !err.contains("alice"),
                "{raw}: the account leaked: {err}"
            );
            assert!(
                !err.contains("sample") && !err.contains("s3cret"),
                "{raw}: the password leaked: {err}"
            );
            assert!(
                err.contains("http") && err.contains("socks5"),
                "{raw}: the supported list is missing: {err}"
            );
        }
    });
}

/// The common entry bounds the RAW bytes before any trim: 4096 raw
/// bytes are accepted, 4097 and "4096 spaces + a short address" are
/// refused by BOTH entries, and the refusal names no address. Only a
/// value that really is over the cap may claim the length limit (the
/// port-zero diagnostic regression the review measured).
#[test]
fn the_raw_byte_cap_precedes_trimming_and_both_entries_agree() {
    let fill = proxy_tunnels::MAX_INPUT_BYTES - "http://".len() - ".invalid:80".len();
    let at_cap = format!("http://{}.invalid:80", "a".repeat(fill));
    assert_eq!(at_cap.len(), proxy_tunnels::MAX_INPUT_BYTES);
    let over = format!("http://{}a.invalid:80", "a".repeat(fill));
    assert_eq!(over.len(), proxy_tunnels::MAX_INPUT_BYTES + 1);
    let padded = format!(
        "{}http://proxy.invalid",
        " ".repeat(proxy_tunnels::MAX_INPUT_BYTES)
    );
    assert!(padded.len() > proxy_tunnels::MAX_INPUT_BYTES);
    assert_eq!(padded.trim(), "http://proxy.invalid");

    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        // 4096 raw bytes: accepted by both entries, stored unchanged
        // (the port is already explicit, so the rebuilt form fits).
        let view =
            proxy_config_set_with(Some(&store), &credentials, "custom", &at_cap).unwrap();
        assert_eq!(read_proxy_config_at(Some(&store)).1, at_cap);
        assert_eq!(view.url, at_cap);
        assert!(parse_custom_proxy_url(&at_cap).is_some());

        for refused in [&over, &padded] {
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", refused)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "unexpected error: {err}"
            );
            assert!(
                err.contains("4096-byte"),
                "the refusal must name the raw byte limit: {err}"
            );
            assert!(
                !err.contains("proxy.invalid") && !err.contains(&"a".repeat(64)),
                "the length refusal must not echo an address: {err}"
            );
            assert!(
                parse_custom_proxy_url(refused).is_none(),
                "the device-override entry must refuse the same value"
            );
        }
        // The refused saves left the accepted one in place.
        assert_eq!(read_proxy_config_at(Some(&store)).1, at_cap);

        // Not a length problem: a 22-byte port-zero value must get the
        // GENERIC invalid-URL reason — the positive wording (r3-k,
        // review omtn-p3d-r8 [P2]) is what fails when the 4c fix is
        // reverted to "every parse failure means over the cap".
        let err = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "http://proxy.invalid:0",
        )
        .unwrap_err();
        assert!(err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX), "{err}");
        assert!(
            err.contains("not a valid proxy URL"),
            "port zero must get the generic invalid-URL reason: {err}"
        );
        assert!(
            !err.contains("4096"),
            "only over-cap values may claim the length limit: {err}"
        );
    });
}

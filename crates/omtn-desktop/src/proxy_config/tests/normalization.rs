use super::*;

/// The endpoint saved and echoed back is authority-only and normalized
/// (`scheme://host[:port]`, lowercased): no path, query or fragment ever
/// reaches the file or the page, whatever the old string-split kept.
#[test]
fn saved_endpoint_is_authority_only_and_normalized() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let view = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "HTTP://alice:s3cret@PROXY.Lan:3128",
        )
        .unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(on_disk.contains("http://proxy.lan:3128"), "{on_disk}");
        assert!(!on_disk.contains("PROXY.Lan"), "{on_disk}");
        // Held under the normalized endpoint — the keep echo
        // round-trips.
        let again = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            &format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128"),
        )
        .unwrap();
        assert_eq!(
            again.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
    });
}

/// A path / query / fragment beyond the authority is REFUSED on a new
/// save — with the stable prefix the page translates — instead of being
/// persisted and echoed back (the old behavior: a mistyped paste with
/// `?token=…` landed on disk verbatim).
#[test]
fn decorated_endpoints_are_refused_with_a_reason() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        for bad in [
            "http://u:p@proxy.lan:3128/connect",
            "http://u:p@proxy.lan:3128?token=x",
            "http://u:p@proxy.lan:3128#frag",
            "socks5://proxy.lan:1080/path",
        ] {
            let err = proxy_config_set_with(Some(&store), &credentials, "custom", bad)
                .unwrap_err();
            assert!(
                err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
                "{bad}: {err}"
            );
        }
        // Nothing was written.
        assert_eq!(read_proxy_config_at(Some(&store)), ("system".to_string(), String::new()));
        // A bare endpoint still saves.
        proxy_config_set_with(Some(&store), &credentials, "custom", "http://proxy.lan:3128")
            .unwrap();
    });
}

/// r3 (review omtn-p3d): the saved endpoint representation is
/// CANONICAL — always an explicit port. WHATWG URL drops a default
/// port, and the tunnel's reader refuses a bracketed IPv6 literal
/// without one, so r2 turned `http://[::1]:80` into an unusable
/// `http://[::1]`. Save → read-back → tunnel → re-edit all stay on one
/// string now.
#[test]
fn the_saved_endpoint_always_carries_an_explicit_port() {
    // Bracketed IPv6 with an explicit default port: kept verbatim, and
    // the tunnel parses what the shell saved.
    let stored = validate_proxy_endpoint("http://[::1]:80").unwrap();
    assert_eq!(stored, "http://[::1]:80");
    let parsed = ProxyUrl::parse(&stored).expect("the tunnel must parse what the shell saved");
    assert_eq!(parsed.endpoint(), "http://[::1]:80");
    // An omitted port is written out: http defaults to 80, socks to
    // 1080 — for plain hosts…
    assert_eq!(validate_proxy_endpoint("http://proxy.lan").unwrap(), "http://proxy.lan:80");
    assert_eq!(
        validate_proxy_endpoint("socks5://socks.lan").unwrap(),
        "socks5://socks.lan:1080"
    );
    // …and for bracketed IPv6 literals (the case that used to break).
    assert_eq!(validate_proxy_endpoint("socks5://[::1]").unwrap(), "socks5://[::1]:1080");
    // WHATWG already dropped this explicit default port — the shell
    // writes it back so the stored form stays canonical.
    assert_eq!(validate_proxy_endpoint("http://host:80").unwrap(), "http://host:80");
    // A non-default explicit port is untouched.
    assert_eq!(
        validate_proxy_endpoint("socks5h://socks.lan:1080").unwrap(),
        "socks5h://socks.lan:1080"
    );
}

/// r3 (review omtn-p3d): IDN hostnames go to disk uniform-ASCII or are
/// refused. The WHATWG parser punycodes them for special schemes
/// (http), but percent-encodes non-ASCII for non-special schemes
/// (socks5/socks5h) — and the tunnel would dial that percent-encoding
/// as a literal DNS name.
#[test]
fn idn_hosts_are_uniform_ascii_or_refused() {
    // HTTP 对照：special-scheme IDNA → punycode, canonical port added.
    assert_eq!(
        validate_proxy_endpoint("http://bücher.example:3128").unwrap(),
        "http://xn--bcher-kva.example:3128"
    );
    assert_eq!(
        validate_proxy_endpoint("http://bücher.example").unwrap(),
        "http://xn--bcher-kva.example:80"
    );
    // SOCKS 对照：percent-encoding would be dialed as a DNS name —
    // refused with the stable prefix, page translates.
    for raw in ["socks5://bücher.example:1080", "socks5h://bücher.example"] {
        let err = validate_proxy_endpoint(raw).unwrap_err();
        assert!(
            err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
            "{raw}: {err}"
        );
        assert!(err.contains("non-ASCII"), "{raw}: {err}");
    }
    // Percent-encoded junk in a host is never legitimate DNS — refused
    // the same way (a '%' cannot appear in a resolvable name).
    let err = validate_proxy_endpoint("socks5://b%C3%BCcher.example:1080")
        .unwrap_err();
    assert!(err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX), "{err}");
    // Already-punycode socks works.
    assert_eq!(
        validate_proxy_endpoint("socks5://xn--bcher-kva.example:1080").unwrap(),
        "socks5://xn--bcher-kva.example:1080"
    );
}

/// The full r3 chain for the IPv6 shape the review flagged: save →
/// read-back → tunnel-parse → placeholder echo → re-save, all on the
/// same canonical endpoint string.
#[test]
fn an_ipv6_endpoint_survives_save_read_tunnel_and_re_edit() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        // Save WITH credentials (the realistic terminal case): the file
        // keeps the bare endpoint, memory holds the userinfo.
        let view =
            proxy_config_set_with(Some(&store), &credentials, "custom", "http://alice:s3cret@[::1]:80")
                .unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@[::1]:80")
        );
        let (mode, url) = read_proxy_config_at(Some(&store));
        assert_eq!((mode.as_str(), url.as_str()), ("custom", "http://[::1]:80"));
        assert!(
            ProxyUrl::parse(&url).is_some(),
            "the tunnel must accept what was saved: {url}"
        );
        assert_eq!(
            effective_proxy_url(&url, &credentials),
            "http://alice:s3cret@[::1]:80".to_string()
        );
        // Keep-marker echo round-trip: re-saving what the page shows
        // keeps the same endpoint and the stored credentials.
        let again = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            &format!("http://{CREDENTIALS_KEEP_TOKEN}@[::1]:80"),
        )
        .unwrap();
        assert_eq!(
            again.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@[::1]:80")
        );
        let (_, reread) = read_proxy_config_at(Some(&store));
        assert_eq!(reread, "http://[::1]:80");
        assert!(ProxyUrl::parse(&reread).is_some(), "{reread}");
        assert_eq!(
            effective_proxy_url(&reread, &credentials),
            "http://alice:s3cret@[::1]:80".to_string()
        );
    });
}

/// The startup migration follows the same rule: a legacy decorated
/// value on a bracketed IPv6 literal with an explicit default port —
/// the exact shape the review flagged (38ce66b) — lands on disk and in
/// the credential memory in the CANONICAL form, and the tunnel parses
/// it. ("迁移后再保存再连接" chain.)
#[test]
fn migration_lands_on_the_canonical_endpoint_form() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://alice:s3cret@[::1]:80/console?x=1"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(on_disk.contains("http://[::1]:80\""), "{on_disk}");
        assert!(!on_disk.contains("s3cret") && !on_disk.contains("console"), "{on_disk}");
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://[::1]:80");
        assert!(
            ProxyUrl::parse(&url).is_some(),
            "the tunnel must accept the migrated endpoint: {url}"
        );
        assert_eq!(
            effective_proxy_url(&url, &credentials),
            "http://alice:s3cret@[::1]:80".to_string()
        );
    });
    // A credential-free legacy endpoint with an omitted port is
    // normalized on startup too (no credentials to split — the
    // migration proper has nothing else to do).
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://proxy.lan"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://proxy.lan:80");
        assert!(ProxyUrl::parse(&url).is_some(), "{url}");
    });
}

/// Startup migration of a decorated legacy value: the credentials move
/// to memory under the CLEAN endpoint, the file keeps
/// `scheme://host:port`, and the clean placeholder round-trips. A
/// credential-free decorated value is normalized too.
#[test]
fn migration_normalizes_decorated_legacy_values() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://alice:s3cret@proxy.lan:3128/connect?x=1"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(on_disk.contains("http://proxy.lan:3128\""), "{on_disk}");
        assert!(!on_disk.contains("s3cret") && !on_disk.contains("connect"), "{on_disk}");
        assert_eq!(
            credentials.userinfo_for("http://proxy.lan:3128").map(|s| s.to_string()),
            Some("alice:s3cret".to_string())
        );
        assert_eq!(
            read_proxy_config_with(Some(&store), &credentials).1,
            "http://alice:s3cret@proxy.lan:3128".to_string()
        );
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:3128")
        );
        // A later migration run finds nothing left to do.
        assert!(!migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
    });
    with_temp_store(|store| {
        // No userinfo, but a decorated endpoint: normalized, logged.
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://proxy.lan:3128/connect#frag"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(on_disk.contains("http://proxy.lan:3128\""), "{on_disk}");
        assert!(!on_disk.contains("connect") && !on_disk.contains("frag"), "{on_disk}");
    });
}

/// The view reports WHERE this shell keeps the credentials; the desktop
/// shell's answer is "memory" (this run only). The page shows its
/// "kept in memory" promise only for this value.
#[test]
fn the_view_reports_memory_credential_storage() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let view = proxy_config_set_with(Some(&store), &credentials, "system", "").unwrap();
        assert_eq!(view.credential_storage, Some("memory"));
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(shown.credential_storage, Some("memory"));
    });
}

// ─── r3-f (review omtn-p3d-r3 [P2]): legacy SOCKS IDN migration ─────────

/// The exact shape the review flagged: a legacy non-ASCII socks host with
/// credentials AND a suffix (the suffix can carry pasted credentials).
/// The migration strips BOTH independently of the URL parser: the disk
/// value and the page view carry only the bare host, nothing is
/// remembered for a proxy nothing may dial, and every egress leg reports
/// the shared unavailable state (WebView pins the unreachable proxy, the
/// tunnel and the updater refuse the URL). Re-entering the value as-is
/// is refused with the save path's punycode hint, so the user is steered
/// to a usable form.
#[test]
fn legacy_socks_idn_with_credentials_and_suffix_is_stripped_and_blocks_egress() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"socks5://alice:s3cret@bücher.example:1080/old?view=demo"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "socks5://bücher.example:1080", "disk keeps the bare host only");
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(!on_disk.contains("s3cret"), "credentials re-persisted: {on_disk}");
        assert!(
            !on_disk.contains("/old") && !on_disk.contains("view=demo"),
            "suffix re-persisted: {on_disk}"
        );
        // The page view carries no credentials either (none remembered).
        // The display boundary renders the URL parser's own host form:
        // for a non-special scheme that is percent-encoded, and it is
        // still refused by the save policy for the literal/IDN form.
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(shown.url, "socks5://b%C3%BCcher.example:1080");
        assert!(!shown.url.contains("alice") && !shown.url.contains("s3cret"));
        // The egress is unavailable on every leg.
        assert!(
            parse_custom_proxy_url(&url).is_none(),
            "the legs must refuse the non-ASCII host"
        );
        assert_eq!(
            webview_args_for_platform("custom", &url, true),
            format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
        );
        assert!(
            matches!(
                egress_for_updater_with("custom", &url),
                omta_updater::http::EgressProxy::Unavailable
            ),
            "the updater must refuse the request before dialing anything"
        );
        // Re-saving the bare value is refused with the save policy's
        // reason (needs reconfiguration, punycode hint) — nothing is
        // written behind the user's back.
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &url)
            .unwrap_err();
        assert!(
            err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX) && err.contains("non-ASCII"),
            "{err}"
        );
        assert_eq!(read_proxy_config_at(Some(&store)).1, url, "failed save left disk alone");
    });
}

/// The credential-free twin: the suffix still gets stripped (a path or
/// query on an unusable host is decoration the disk must not keep), the
/// bare host stays visible for repair, egress unavailable.
#[test]
fn legacy_socks_idn_without_credentials_is_stripped_too() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"socks5://bücher.example:1080/connect#frag"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "socks5://bücher.example:1080");
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(!on_disk.contains("connect") && !on_disk.contains("frag"), "{on_disk}");
        assert!(parse_custom_proxy_url(&url).is_none());
        assert_eq!(
            webview_args_for_platform("custom", &url, true),
            format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
        );
    });
}

/// A bare legacy non-ASCII socks value (no credentials, no suffix) has
/// nothing to strip: no rewrite — but the egress legs still refuse it,
/// so the "unavailable" state does not depend on the migration writing.
#[test]
fn a_bare_legacy_socks_idn_needs_no_rewrite_but_still_blocks_egress() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"socks5://bücher.example:1080"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(!migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "socks5://bücher.example:1080");
        assert!(parse_custom_proxy_url(&url).is_none());
        assert_eq!(
            webview_args_for_platform("custom", &url, true),
            format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
        );
        // The HTTP twin converts instead: punycode on disk, usable everywhere.
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://alice:s3cret@bücher.example:3128/legacy"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://xn--bcher-kva.example:3128");
        assert!(
            parse_custom_proxy_url(&url).is_some(),
            "punycode http host is usable on every leg: {url}"
        );
        assert_eq!(
            webview_args_for_platform("custom", &url, true),
            "--proxy-server=http://xn--bcher-kva.example:3128"
        );
        assert_eq!(
            effective_proxy_url(&url, &credentials),
            "http://alice:s3cret@xn--bcher-kva.example:3128".to_string(),
            "credentials remembered under the punycode endpoint"
        );
    });
}

/// r3-f (review omtn-p3d-r3 [P2]): the tunnel parser caps its input at
/// 4 KiB, and the REBUILT authenticated address (explicit port, punycode
/// host) can be LONGER than the input the save validated. The save must
/// refuse — and leave disk and memory untouched — when the final
/// effective URL no longer parses; just under the cap it must still
/// succeed.
#[test]
fn a_save_refuses_when_the_rebuilt_address_exceeds_the_tunnel_input_cap() {
    // "http://u:" + N×"p" + "@proxy.lan" is the ORIGINAL input;
    // re-attaching the credentials to the canonical endpoint (explicit
    // :80) makes the effective URL exactly 3 bytes longer. So an
    // original of 4096 bytes (the parser cap) rebuilds to 4099 — over
    // the cap — while an original of 4090 rebuilds to 4093, under it.
    let padding_for = |original_len: usize| original_len - "http://u:@proxy.lan".len();
    let at_cap = format!("http://u:{}@proxy.lan", "p".repeat(padding_for(4096)));
    assert_eq!(at_cap.len(), 4096, "test setup: right at the parser cap");
    let below = format!("http://u:{}@proxy.lan", "p".repeat(padding_for(4090)));
    assert_eq!(below.len(), 4090, "test setup: below the cap");

    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        // The ORIGINAL input parses (4096 ≤ cap); the rebuilt address
        // (4099) does not — the save is refused as an invalid endpoint,
        // nothing lands anywhere.
        let err = proxy_config_set_with(Some(&store), &credentials, "custom", &at_cap)
            .unwrap_err();
        assert!(
            err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX),
            "rebuilt address over the cap must be refused: {err}"
        );
        assert!(
            credentials.userinfo_for("http://proxy.lan:80").is_none(),
            "a refused save must not remember the credentials"
        );
        assert_eq!(
            read_proxy_config_at(Some(&store)),
            ("system".to_string(), String::new()),
            "a refused save must not touch the file"
        );
        // The same shape just under the cap saves fine (control).
        let below_effective = format!("http://u:{}@proxy.lan:80", "p".repeat(padding_for(4090)));
        assert_eq!(below_effective.len(), 4093);
        let view =
            proxy_config_set_with(Some(&store), &credentials, "custom", &below).unwrap();
        assert_eq!(
            view.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:80")
        );
        assert_eq!(read_proxy_config_at(Some(&store)).1, "http://proxy.lan:80");
        assert_eq!(
            effective_proxy_url("http://proxy.lan:80", &credentials),
            below_effective,
            "the effective URL the tunnel parses is what was saved"
        );
        assert!(parse_custom_proxy_url(&below_effective).is_some());
    });
}

// ─── r3-g (review omtn-p3d-r4 [P1/P2]): migration authority and gates ───

/// The exact cross-version disagreement the review measured: the HTTP
/// URL parser ends the authority at `\` (a path separator for special
/// schemes), so this value names host `first.invalid` and has NO
/// userinfo. The previous migration split strings on `/ ? #` only,
/// treated the path tail after the last `@` as `second.invalid`, and
/// remembered the leading half as credentials for it. The migrated
/// host must equal the old parser's answer, and nothing may be
/// remembered for the host the path merely mentions.
#[test]
fn migration_keeps_the_old_parser_host_when_a_backslash_ends_the_authority() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://first.invalid\\path@second.invalid:80"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        // `url::Url::parse` (and the old `strip_to_endpoint`) says
        // first.invalid; the string splitter must not move it.
        assert_eq!(url, "http://first.invalid:80");
        assert!(
            credentials.userinfo_for("http://second.invalid:80").is_none(),
            "the path tail after '@' is not credentials for another host"
        );
        assert_eq!(
            effective_proxy_url(&url, &credentials),
            "http://first.invalid:80",
            "no unproven credentials may be attached to the migrated host"
        );
        assert_eq!(
            webview_args_for_platform("custom", &url, true),
            "--proxy-server=http://first.invalid:80",
            "all egress legs see the same host the old parser saw"
        );
    });
    // A REAL userinfo before the backslash is still attributed to the
    // same host by the protocol parser and survives as credentials.
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http://alice:s3cret@first.invalid\\path@second.invalid:80"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://first.invalid:80");
        assert_eq!(
            credentials.userinfo_for("http://first.invalid:80").map(|v| v.to_string()),
            Some("alice:s3cret".to_string())
        );
        assert!(credentials.userinfo_for("http://second.invalid:80").is_none());
    });
}

/// The legacy HTTP shorthand the old parser understood: no literal
/// `://`, a path and a query. The migration must land on the same host
/// and port the old URL parser produced, and the query (where pasted
/// secrets tend to sit) must not survive on disk or in the page view.
#[test]
fn migration_rewrites_legacy_http_shorthand_without_its_query() {
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http:sample.invalid/path?marker=secret"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        // The host assertion comes first on purpose: the defect this
        // test was written for is "the shorthand is left untouched",
        // and a red run must name the wrong endpoint, not just a
        // `false` return.
        let _migrated = migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap();
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://sample.invalid:80");
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(
            !on_disk.contains("marker") && !on_disk.contains("secret"),
            "the shorthand's query must not survive migration: {on_disk}"
        );
        assert!(parse_custom_proxy_url(&url).is_some(), "{url}");
    });
    // Shorthand WITH userinfo: the parser inserts the authority, so
    // these credentials are attributable and move into memory.
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"http:alice:s3cret@proxy.lan/path"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        assert_eq!(url, "http://proxy.lan:80");
        assert_eq!(
            credentials.userinfo_for("http://proxy.lan:80").map(|v| v.to_string()),
            Some("alice:s3cret".to_string())
        );
    });
}

/// A rebuilt address the legs would refuse must NOT be migrated: the
/// file and the credential store stay byte-for-byte untouched, and the
/// warning explains the repair path. Covers both ways the 4 KiB cap can
/// be crossed — a long host and long credentials (the original may even
/// be under the cap while the rebuilt form is over it).
#[test]
fn startup_migration_refuses_a_rebuilt_address_over_the_parser_cap() {
    with_temp_store(|store| {
        let long_host = format!("http://{}.invalid", "a".repeat(4100));
        let original = format!(
            r#"{{"proxy_mode":"custom","proxy_url":"{long_host}"}}"#
        );
        std::fs::write(&store, &original).unwrap();
        let credentials = ProxyCredentials::default();
        assert!(
            !migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap(),
            "an endpoint the tunnel cannot parse must not be normalized"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
    });
    with_temp_store(|store| {
        // Original 4096 bytes (the parser cap), rebuilt with the
        // explicit `:80` it becomes 4099 — over the cap.
        let padding = 4096 - "http://u:@proxy.lan".len();
        let raw = format!("http://u:{}@proxy.lan", "p".repeat(padding));
        assert_eq!(raw.len(), 4096, "test setup");
        let original = format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#);
        std::fs::write(&store, &original).unwrap();
        let credentials = ProxyCredentials::default();
        assert!(
            !migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap(),
            "a rebuilt address over the tunnel input cap must be refused"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
        assert!(
            credentials.userinfo_for("http://proxy.lan:80").is_none(),
            "a refused migration must not remember the credentials"
        );
    });
}

/// r3-g (review omtn-p3d-r4 [P2]): the runtime gate must agree with the
/// save gate for ASCII hosts. These values pass a naive "ASCII, no %"
/// check but the save path refuses them; they must be unusable on every
/// leg (no proxy candidate, no direct fallback).
#[test]
fn the_runtime_gate_matches_the_save_gate() {
    for refused in [
        "http://bad host:80",
        "http://proxy.lan:3128/connect",
        "http://proxy.lan:3128?token=x",
        "http://proxy.lan:3128#frag",
        "http://first.invalid\\path@second.invalid:80",
    ] {
        assert!(
            validate_proxy_endpoint(refused).is_err(),
            "{refused}: the save path must refuse it"
        );
        assert!(
            parse_custom_proxy_url(refused).is_none(),
            "{refused}: the runtime must refuse what the save path refuses"
        );
        assert_eq!(
            egress_for_updater_with("custom", refused),
            omta_updater::http::EgressProxy::Unavailable,
            "{refused}: the updater must refuse before any dial"
        );
    }
    // Control: a canonical stored endpoint passes both gates.
    let good = "http://proxy.lan:3128";
    assert!(validate_proxy_endpoint(good).is_ok());
    assert!(parse_custom_proxy_url(good).is_some());
    assert_eq!(
        egress_for_updater_with("custom", good),
        omta_updater::http::EgressProxy::Custom(good.to_string())
    );
}

// ─── r3-h (review omtn-p3d-r5 [P1/P2]) — proxy round-trips ─────────────

/// The legal `socks5h` alias and a mixed-case HTTP host must survive the
/// save/read/run round trip. The old runtime gate compared the tunnel's
/// `endpoint()` (SOCKS aliases merged, host spelling kept) with the save
/// canonical (alias kept, host lowercased) as strings, so it refused
/// both. The updater keeps the stored scheme (it dials the raw URL).
#[test]
fn the_legacy_socks_alias_and_a_mixed_case_host_survive_every_gate() {
    with_temp_store(|store| {
        let credentials = ProxyCredentials::default();
        let saved = proxy_config_set_with(
            Some(&store),
            &credentials,
            "custom",
            "socks5h://proxy.invalid:1080",
        )
        .unwrap();
        assert_eq!(saved.mode, "custom");
        assert!(!saved.needs_reentry);
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(
            on_disk.contains("socks5h://proxy.invalid:1080"),
            "the alias is kept for the updater: {on_disk}"
        );
        let (_, stored) = read_proxy_config_at(Some(&store));
        let parsed = parse_custom_proxy_url(&stored)
            .expect("a saved socks5h endpoint must be usable at runtime");
        assert!(parsed.is_socks5());
        assert_eq!(parsed.host(), "proxy.invalid");
        assert_eq!(parsed.port(), 1080);
        assert_eq!(
            webview_args_for_platform("custom", &stored, true),
            "--proxy-server=socks5://proxy.invalid:1080"
        );
        assert_eq!(
            egress_for_updater_with("custom", &stored),
            omta_updater::http::EgressProxy::Custom(
                "socks5h://proxy.invalid:1080".to_string()
            ),
            "the updater receives the stored alias, not the tunnel's merged spelling"
        );
    });
    // Mixed-case special-scheme host: the URL parser lowercases it, the
    // tunnel parser keeps the input spelling. Both must name the same
    // endpoint, and the dialed value is the canonical one.
    let parsed = parse_custom_proxy_url("HTTP://Proxy.INVALID:8080")
        .expect("a legal host with uppercase letters must be usable");
    assert!(!parsed.is_socks5());
    assert_eq!(parsed.host(), "proxy.invalid");
    assert_eq!(parsed.endpoint(), "http://proxy.invalid:8080");
    // ipv6 in brackets: the tunnel strips them for the host accessor, the
    // URL parser serializes them in host_str — one endpoint either way.
    let parsed = parse_custom_proxy_url("socks5h://[::1]:1080").expect("ipv6 literal");
    assert_eq!(parsed.host(), "::1");
    assert_eq!(parsed.endpoint(), "socks5://[::1]:1080");
    // Old (pre-W9-04) desktop.json: the startup migration must carry the
    // alias and its credentials through, and the result must run.
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"socks5h://alice:s3cret@Proxy.INVALID:1080"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, stored) = read_proxy_config_at(Some(&store));
        assert_eq!(stored, "socks5h://Proxy.INVALID:1080");
        assert_eq!(
            credentials.userinfo_for(&stored).map(|v| v.to_string()),
            Some("alice:s3cret".to_string())
        );
        let effective = effective_proxy_url(&stored, &credentials);
        assert_eq!(effective, "socks5h://alice:s3cret@Proxy.INVALID:1080");
        assert!(
            parse_custom_proxy_url(&effective).is_some(),
            "an old socks5h config must keep running after migration"
        );
        assert_eq!(
            egress_for_updater_with("custom", &effective),
            omta_updater::http::EgressProxy::Custom(effective.clone())
        );
    });
    // Old mixed-case HTTP host: migration canonicalizes it and the
    // stored endpoint keeps working on every leg.
    with_temp_store(|store| {
        std::fs::write(
            &store,
            r#"{"proxy_mode":"custom","proxy_url":"HTTP://Proxy.INVALID:8080"}"#,
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, stored) = read_proxy_config_at(Some(&store));
        assert_eq!(stored, "http://proxy.invalid:8080");
        assert!(parse_custom_proxy_url(&stored).is_some());
    });
}

/// The migration may attribute credentials only to the authority the
/// protocol parser itself sees. A legacy shorthand whose PATH contains
/// another URL must not turn the inner URL's userinfo into the outer
/// proxy's credentials (the old `split_once("://")` searched the whole
/// string; the check was "this parses", not "the userinfo belongs to
/// the outer authority").
#[test]
fn migration_never_takes_credentials_from_an_inner_url() {
    with_temp_store(|store| {
        let raw = "http:proxy.invalid/?next=http://alice:s3cret@evil.invalid/path";
        std::fs::write(
            &store,
            format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#),
        )
        .unwrap();
        let credentials = ProxyCredentials::default();
        assert!(migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        let (_, url) = read_proxy_config_at(Some(&store));
        // Host from the outer parse, suffix gone.
        assert_eq!(url, "http://proxy.invalid:80");
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(
            !on_disk.contains("alice") && !on_disk.contains("s3cret") && !on_disk.contains("next"),
            "the inner URL must not survive migration: {on_disk}"
        );
        // NO credential remembered — for either host.
        assert!(credentials.userinfo_for("http://proxy.invalid:80").is_none());
        assert!(credentials.userinfo_for("http://evil.invalid:80").is_none());
        assert_eq!(
            effective_proxy_url(&url, &credentials),
            "http://proxy.invalid:80",
            "no inner-URL userinfo may be attached to the outer proxy"
        );
        // The page sees the bare endpoint, not the query.
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(shown.url, "http://proxy.invalid:80");
        assert!(!shown.needs_reentry, "the canonical endpoint is usable");
    });
}

/// r3-i (review omtn-p3d-r6 [P2]): `custom` with a MISSING or non-string
/// `proxy_url` is unusable — the updater returns `Unavailable` and the
/// tunnel errors — so the page must be told to re-enter. The old
/// `&& !url.is_empty()` skipped the check for exactly those legacy
/// configs and the settings page hid the guidance.
#[test]
fn a_custom_config_without_an_address_needs_reentry() {
    for contents in [
        r#"{"proxy_mode":"custom"}"#,
        r#"{"proxy_mode":"custom","proxy_url":""}"#,
        r#"{"proxy_mode":"custom","proxy_url":null}"#,
    ] {
        with_temp_store(|store| {
            std::fs::write(&store, contents).unwrap();
            let credentials = ProxyCredentials::default();
            assert_eq!(
                read_proxy_config_at(Some(&store)),
                ("custom".to_string(), String::new()),
                "{contents}"
            );
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert!(view.needs_reentry, "{contents}: the page must offer re-entry");
            assert_eq!(view.url, "", "{contents}");
            // The wire shape the settings page reads (proxy_config_get).
            let wire = serde_json::to_value(&view).unwrap();
            assert_eq!(wire["needs_reentry"], true, "{contents}");
            // The leg that used to disagree: the updater refuses.
            assert_eq!(
                egress_for_updater_with("custom", ""),
                omta_updater::http::EgressProxy::Unavailable,
                "{contents}"
            );
        });
    }
    // Non-custom modes never need re-entry.
    for contents in [
        r#"{"proxy_mode":"system"}"#,
        r#"{"proxy_mode":"none"}"#,
    ] {
        with_temp_store(|store| {
            std::fs::write(&store, contents).unwrap();
            let credentials = ProxyCredentials::default();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert!(!view.needs_reentry, "{contents}");
        });
    }
}

/// A refused migration (the rebuilt canonical form exceeds the tunnel's
/// 4 KiB cap) must make the OLD value unusable on every leg and safe on
/// the page — the old code let it keep dialing and echoed a shorthand's
/// raw bytes (plaintext credentials) back to the page. Disk stays
/// untouched by design (a refused migration must not rewrite), so the
/// runtime gate, the updater, the ws gate and the display are checked
/// together.
#[test]
fn a_refused_migration_leaves_no_runnable_egress_and_a_safe_page_value() {
    // (a) 4096-byte old value, rebuilt with `:80` becomes 4099.
    with_temp_store(|store| {
        let padding = 4096 - "http://u:@proxy.lan".len();
        let raw = format!("http://u:{}@proxy.lan", "p".repeat(padding));
        assert_eq!(raw.len(), 4096, "test setup");
        let original = format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#);
        std::fs::write(&store, &original).unwrap();
        let credentials = ProxyCredentials::default();
        assert!(!migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
        // Memory: the refused migration remembered nothing.
        assert!(credentials.userinfo_for("http://proxy.lan:80").is_none());
        // Runtime/ws/updater: the SAME gate the legs call rejects it
        // because the rebuilt value (canonical + re-attached
        // credentials) is over the tunnel's input cap.
        let effective = read_proxy_config_with(Some(&store), &credentials).1;
        assert!(
            parse_custom_proxy_url(&effective).is_none(),
            "the old value must not keep dialing: {effective}"
        );
        assert_eq!(
            egress_for_updater_with("custom", &effective),
            omta_updater::http::EgressProxy::Unavailable,
            "the updater must fail closed, not dial the old value"
        );
        assert_eq!(
            webview_args_for_platform("custom", &effective, true),
            format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
        );
        // Display: page gets the credential-free endpoint plus the
        // re-entry flag; no credential byte reaches it.
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:80")
        );
        assert!(!shown.url.contains(&"p".repeat(16)), "raw password echoed: {}", shown.url);
        assert!(shown.needs_reentry);
    });
    // (b) legacy shorthand WITH credentials, over the cap and without a
    // literal `://`: the display layer cannot rely on the splitter, so
    // it must rebuild a safe authority of its own.
    with_temp_store(|store| {
        // Long credentials: the rebuilt canonical form (port added,
        // path/query dropped) is still over the tunnel's input cap.
        let raw = format!("http:u:{}@proxy.lan/path?marker=x", "p".repeat(4080));
        assert!(raw.len() > 4096, "test setup");
        let original = format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#);
        std::fs::write(&store, &original).unwrap();
        let credentials = ProxyCredentials::default();
        assert!(!migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
        assert!(credentials.userinfo_for("http://proxy.lan:80").is_none());
        let effective = read_proxy_config_with(Some(&store), &credentials).1;
        assert!(parse_custom_proxy_url(&effective).is_none());
        assert_eq!(
            egress_for_updater_with("custom", &effective),
            omta_updater::http::EgressProxy::Unavailable
        );
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        // The shorthand's credentials are parser-visible, so the
        // placeholder is shown; the suffix still must not survive.
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.lan:80"),
            "safe prefill, no suffix"
        );
        assert!(!shown.url.contains("marker"), "query echoed: {}", shown.url);
        assert!(!shown.url.contains(&"p".repeat(16)), "password echoed: {}", shown.url);
        assert!(shown.needs_reentry);
    });
}

// ─── r3-i (review omtn-p3d-r6 [P2]) ────────────────────────────────────

/// A refused migration whose old value is a STANDARD url with
/// credentials AND a path/query, and whose rebuilt form (explicit port,
/// credentials re-attached) is over the 4 KiB cap. Every display path —
/// settings page, WS error, WebView warning — must show only
/// `scheme://***@host:port`: the suffix can carry a pasted token and the
/// old splitter re-attached it verbatim.
#[test]
fn a_refused_decorated_migration_never_shows_suffix_or_credentials() {
    with_temp_store(|store| {
        // Rebuilt (canonical + credentials) = 4097 bytes: over the cap.
        // The raw value also has a 19-byte suffix.
        let padding = 4071;
        let raw = format!(
            "http://u:{}@proxy.invalid/path?marker=sample",
            "p".repeat(padding)
        );
        let rebuilt_len = "http://u:@proxy.invalid:80".len() + padding;
        assert_eq!(rebuilt_len, 4097, "test setup: rebuilt form over the cap");
        let original = format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#);
        std::fs::write(&store, &original).unwrap();
        let credentials = ProxyCredentials::default();
        assert!(!migrate_plaintext_proxy_credentials_with(Some(&store), &credentials).unwrap());
        assert_eq!(std::fs::read_to_string(&store).unwrap(), original, "disk untouched");
        assert!(credentials.userinfo_for("http://proxy.invalid:80").is_none());
        let effective = read_proxy_config_with(Some(&store), &credentials).1;
        assert!(parse_custom_proxy_url(&effective).is_none());
        assert_eq!(
            egress_for_updater_with("custom", &effective),
            omta_updater::http::EgressProxy::Unavailable
        );
        assert_eq!(
            webview_args_for_platform("custom", &effective, true),
            format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
        );
        // Display: authority only, the reserved keep marker for the
        // confirmed authentication, nothing from the suffix or the
        // password.
        let shown = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
        assert_eq!(
            shown.url,
            format!("http://{CREDENTIALS_KEEP_TOKEN}@proxy.invalid:80")
        );
        assert!(!shown.url.contains("marker"), "query echoed: {}", shown.url);
        assert!(!shown.url.contains("path"), "path echoed: {}", shown.url);
        assert!(!shown.url.contains(&"p".repeat(16)), "password echoed: {}", shown.url);
        assert!(shown.needs_reentry);
        // The WS error and the Windows-args warning share this boundary.
        assert_eq!(
            ProxyUrl::redact(&raw),
            "http://***@proxy.invalid:80",
            "the WS/WebView display must drop the suffix too"
        );
    });
    // A literal authority the URL parser cannot read is NOT echoed:
    // invalid IPv6 (brackets missing) and its decorated twin.
    let credentials = ProxyCredentials::default();
    for raw in ["http://::1:3128", "http://u:sekrit@::1:3128/path?x=1"] {
        assert_eq!(displayed_proxy_url(raw, &credentials), "", "{raw}");
    }
    // r3-j (review omtn-p3d-r7 [P2]): with a backslash the two parsers
    // disagree about where the authority is. The URL parser names
    // `first.invalid`, while the tunnel puts `first.invalid\path` in
    // the USERINFO and dials `second.invalid`. Neither interpretation
    // may be presented as the host: the page gets no address. The
    // migration/refusal outer-host rule is separate and unchanged (see
    // migration_keeps_the_old_parser_host_when_a_backslash_ends_the_authority).
    let ambiguous = "http://first.invalid\\path@second.invalid:80";
    assert_eq!(
        ProxyUrl::parse(ambiguous).unwrap().display,
        "http://***@second.invalid:80",
        "the tunnel dials second.invalid with the leading half as userinfo"
    );
    assert_eq!(displayed_proxy_url(ambiguous, &credentials), "");
    // r3-k (review omtn-p3d-r8 [P2]): the URL parser percent-decodes an
    // ASCII host while the tunnel dials the literal bytes. Neither the
    // page nor an error may name a host the transport never connects to.
    for raw in ["http://u:p@pro%78y.invalid:80", "http://pro%78y.invalid:80"] {
        assert_eq!(displayed_proxy_url(raw, &credentials), "", "{raw}");
    }
    // r3-m (review omtn-p3d-r10 [P2]): the same name under the SOCKS
    // family is an OPAQUE host — the URL parser keeps the literal `%78`
    // and the tunnel dials those bytes, so the page may show it. The
    // Keep token appears only for confirmed authentication.
    for raw in [
        "socks5://bücher.pro%78y.invalid:1080",
        "socks5h://bücher.pro%78y.invalid:1080",
    ] {
        let shown_scheme = raw.split_once("://").unwrap().0;
        assert_eq!(
            displayed_proxy_url(raw, &credentials),
            format!("{shown_scheme}://b%C3%BCcher.pro%78y.invalid:1080"),
            "{raw}"
        );
    }
    let socks_auth = "socks5://u:p@bücher.pro%78y.invalid:1080";
    assert_eq!(
        displayed_proxy_url(socks_auth, &credentials),
        format!(
            "socks5://{CREDENTIALS_KEEP_TOKEN}@b%C3%BCcher.pro%78y.invalid:1080"
        )
    );
    // r3-n (review omtn-p3d-r11 [P2]): a TAB inside the SOCKS host is
    // part of the dialed bytes, but a whole-URL parse deletes it — the
    // page used to show the TAB-free name, i.e. a host the tunnel never
    // dials. Both spellings must display NOTHING (parent behavior),
    // while the tunnel's own host keeps the TAB.
    for scheme in ["socks5", "socks5h"] {
        let raw = format!("{scheme}://bücher.pro%78\ty.invalid:1080");
        let tunnel = ProxyUrl::parse(&raw).unwrap();
        assert!(
            tunnel.host().contains('\t'),
            "{raw}: the tunnel dials the literal TAB, got {}",
            tunnel.host()
        );
        assert_eq!(displayed_proxy_url(&raw, &credentials), "", "{raw}");
    }
}

/// r3-o (review omtn-p3d-r12 [P2]): an old value still on disk may omit
/// the port. The runtime keeps dialing the protocol default (1080), so
/// the Settings view must show that same address instead of an empty
/// box, and must not claim re-entry. Both SOCKS spellings and a
/// bracketed IPv6 host are covered. `:+1080` is the reverse case: a
/// Rust integer parser used to print it as a legal `:1080` although the
/// runtime (URL parser) refuses the original string — it must stay
/// empty and need re-entry.
#[test]
fn socks_old_values_keep_the_default_port_the_runtime_dials() {
    for (raw, shown, host) in [
        ("socks5://proxy.invalid:", "socks5://proxy.invalid:1080", "proxy.invalid"),
        ("socks5h://proxy.invalid:", "socks5h://proxy.invalid:1080", "proxy.invalid"),
        ("socks5://[::1]:", "socks5://[::1]:1080", "::1"),
        ("socks5h://[::1]:", "socks5h://[::1]:1080", "::1"),
    ] {
        with_temp_store(|store| {
            std::fs::write(
                &store,
                format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#),
            )
            .unwrap();
            let credentials = ProxyCredentials::default();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, shown, "{raw}");
            assert!(
                !view.needs_reentry,
                "{raw}: the runtime dials the protocol default, the page must not ask for re-entry"
            );
            let effective = read_proxy_config_with(Some(&store), &credentials).1;
            let proxy = parse_custom_proxy_url(&effective)
                .unwrap_or_else(|| panic!("{raw}: the runtime must accept the old value"));
            assert_eq!(proxy.host(), host, "{raw}");
            assert_eq!(proxy.port(), 1080, "{raw}");
        });
    }
    // `:+1080`: a Rust integer parser accepts it, the URL parser does
    // not. Printing `:1080` would name a port the runtime never dials.
    for raw in ["socks5://proxy.invalid:+1080", "socks5h://[::1]:+1080"] {
        with_temp_store(|store| {
            std::fs::write(
                &store,
                format!(r#"{{"proxy_mode":"custom","proxy_url":"{raw}"}}"#),
            )
            .unwrap();
            let credentials = ProxyCredentials::default();
            let view = proxy_config_view_with(Some(&store), &credentials, false).unwrap();
            assert_eq!(view.url, "", "{raw}: the refused port must not print as legal");
            assert!(view.needs_reentry, "{raw}: the runtime refuses the original value");
        });
    }
}

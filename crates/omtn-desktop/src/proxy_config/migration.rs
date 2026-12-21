use super::*;

/// Strip userinfo and URL decorations from older profiles. Keep credentials in
/// memory only when the runtime can dial the same validated endpoint.
pub fn migrate_plaintext_proxy_credentials_with(
    store: Option<&std::path::Path>,
    credentials: &ProxyCredentials,
) -> Result<bool, String> {
    let _guard = crate::omta_config_write_lock();
    let mut cfg = crate::read_config_at(store);
    let Some(url) = cfg
        .get("proxy_url")
        .and_then(|value| value.as_str())
        .map(str::to_string)
    else {
        return Ok(false);
    };
    let trimmed = url.trim();
    // r3-p (review omtn-p3d-r13 [P2]): `protocol_userinfo` cannot see a
    // userinfo the URL library deleted (TAB/CR/LF-only credentials), while
    // the tunnel really authenticates with those bytes. Rewriting the file
    // from the parser's "no auth" view would silently drop the credential —
    // the exact clear this batch must never perform. Leave the file (the
    // legs keep using its literal userinfo) and let the page ask for
    // re-entry.
    if raw_userinfo_erased_by_url_preprocessing(trimmed) {
        tracing::warn!(
            "legacy proxy endpoint carries credentials the URL library cannot read back; \
             leaving the file untouched — re-enter the endpoint in Settings → Network"
        );
        return Ok(false);
    }
    // r3-g (review omtn-p3d-r4 [P1]): ONE protocol parse decides the
    // authority. The old code chopped the string at `/ ? #` on its own and
    // then re-parsed the piece; for `http` the URL parser ALSO treats `\`
    // as a separator, so a path `@` could be mistaken for a second host —
    // and the tail after it recorded as credentials for that host. Host and
    // userinfo now both come from the same parser view, so a migrated value
    // lands on the host the previous parser saw.
    let parsed = url::Url::parse(trimmed).ok().filter(|parsed| {
        matches!(
            parsed.scheme().to_ascii_lowercase().as_str(),
            "http" | "socks5" | "socks5h"
        )
    });
    let decoration = parsed.as_ref().and_then(|parsed| {
        let kinds = describe_decoration(parsed);
        (!kinds.is_empty()).then_some(kinds)
    });
    // The raw string splitter now uses the SAME separator rules and only
    // accepts a LEADING-scheme `://`, so its userinfo bytes are the ones
    // the parser attributes to this authority. r3-h (review omtn-p3d-r5
    // [P1]): the membership test is the protocol parser's own userinfo —
    // when it sees none, the string layer must not invent credentials from
    // a path/query that merely contains another URL (the old code trusted
    // any parseable string, so the inner authority became the outer
    // proxy's credentials). A value with no literal `://` (legacy HTTP
    // shorthand like `http:host/path?x`) has only the parser's
    // reconstructed authority — take its (percent-encoded) userinfo from
    // there.
    let string_split = split_proxy_credentials(trimmed);
    // No protocol parse (or no protocol-attributed userinfo): attribution
    // cannot be proven — never remember anything from the string layer.
    let userinfo = parsed.as_ref().and_then(|parsed| {
        protocol_userinfo(parsed).map(|from_parser| match &string_split {
            Some((_, raw)) => raw.clone(),
            None => from_parser,
        })
    });
    // The repairable, credential-free tail for an endpoint the save policy
    // refuses (typically a legacy SOCKS IDN the parser percent-encodes).
    let authority_only = repairable_authority(trimmed);
    let canonical = parsed
        .as_ref()
        .and_then(|p| endpoint_authority(p, p.scheme()));
    let endpoint = match canonical {
        Some(canonical) => {
            // r3-g (review omtn-p3d-r4 [P1]): the startup migration gets the
            // SAME rebuilt-address revalidation as a new save. The legs
            // re-attach the credentials and re-parse the result under
            // `ProxyUrl::parse` (4 KiB cap, ASCII host policy); an address
            // that fails must not be remembered or written — the file and
            // the credential store stay untouched, and the legs report the
            // shared "unavailable" state (the page still shows the value
            // redacted, so the user can re-enter it).
            let effective = match &userinfo {
                Some(userinfo) => insert_proxy_userinfo(&canonical, userinfo),
                None => canonical.clone(),
            };
            if parse_custom_proxy_url(&effective).is_none() {
                tracing::warn!(
                    dropped = decoration.as_deref().unwrap_or("unknown"),
                    "legacy proxy endpoint cannot be migrated: the rebuilt address \
                     is invalid or exceeds the proxy parser's input limit; the file \
                     and the credential store were left untouched — re-enter the \
                     endpoint in Settings → Network"
                );
                return Ok(false);
            }
            if let Some(userinfo) = &userinfo {
                // Usable endpoint: the credentials move to memory under the
                // endpoint the file now carries.
                credentials.remember(&canonical, userinfo);
            }
            if canonical != url {
                tracing::info!(
                    dropped = decoration.as_deref().unwrap_or("unknown"),
                    "legacy proxy endpoint normalized on startup migration: \
                     kept only scheme://host:port"
                );
            }
            canonical
        }
        None => {
            // Save-consistent policy: a supported scheme without a
            // uniform-ASCII host is NEEDS-RECONFIGURATION. Credentials and
            // suffix are stripped independently (they must never survive to
            // disk), nothing is remembered for a proxy nothing may dial, and
            // the bare host stays visible for repair (the page's save then
            // refuses with the punycode hint).
            let Some(authority_only) = authority_only else {
                // Not recognizably a URL: the migration must not break on
                // junk it cannot understand. The legs treat it as unusable
                // egress anyway.
                return Ok(false);
            };
            if userinfo.is_some() || decoration.is_some() {
                tracing::warn!(
                    dropped = decoration.as_deref().unwrap_or("unknown"),
                    "legacy proxy endpoint needs reconfiguration: credentials and \
                     suffix stripped from disk, egress unavailable until the \
                     endpoint is re-entered in Settings → Network"
                );
            }
            authority_only
        }
    };
    if endpoint == url {
        // Already canonical (or a bare value with nothing to strip).
        return Ok(false);
    }
    cfg["proxy_url"] = serde_json::Value::String(endpoint);
    crate::write_config_at(store, &cfg)?;
    Ok(true)
}

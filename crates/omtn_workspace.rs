//! Allowed routes for the native workspace's profile-scoped account requests.
use serde_json::Value;

pub(crate) fn allowed_request(method: &str, path: &str) -> bool {
    if path.len() > 512 || path.contains('#') {
        return false;
    }
    let relay_path = path
        .strip_prefix("/n")
        .and_then(|tail| tail.split_once('/'))
        .filter(|(node, _)| node.parse::<u16>().is_ok())
        .map(|(_, target)| target);
    let debug_path = relay_path
        .or_else(|| path.strip_prefix('/'))
        .is_some_and(|target| {
            matches!(
                target,
                "api/v1/terminal/remote-debug"
                    | "api/v1/terminal/remote-debug/extend"
                    | "api/v1/terminal/remote-debug/release"
            )
        });
    let (endpoint, _) = path.split_once('?').unwrap_or((path, ""));
    let session_tail = endpoint.strip_prefix("/api/v1/terminal/sessions/");
    let direct_entry = endpoint.strip_prefix("/api/v1/devices/direct/");
    let account_device = endpoint.strip_prefix("/api/v1/user/devices/");
    let oauth_link_id = endpoint.strip_prefix("/api/v1/user/oauth-links/");
    let trusted_device_id = endpoint.strip_prefix("/api/v1/user/trusted-devices/");
    let setup_id = endpoint
        .strip_prefix("/api/v1/devices/setup-token/")
        .and_then(|tail| tail.strip_suffix("/status"));
    let is_sid = |id: &str| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    let allowed = (method == "POST" && debug_path)
        || match (method, endpoint) {
            ("GET", "/auth/status" | "/auth/providers") => true,
            (
                "GET",
                "/api/v1/version"
                | "/api/v1/devices"
                | "/api/v1/terminal/clients"
                | "/api/v1/terminal/sessions"
                | "/api/v1/p2p/derp-config"
                | "/api/v1/user/profile"
                | "/api/v1/user/oauth-links"
                | "/api/v1/user/trusted-devices",
            ) => true,
            (
                "PUT",
                "/api/v1/user/profile" | "/api/v1/user/password",
            ) => true,
            (
                "POST",
                "/api/v1/terminal/sessions"
                | "/api/v1/devices/self/trust-event"
                | "/api/v1/devices/setup-token"
                | "/api/v1/devices/direct"
                | "/api/v1/user/password"
                | "/api/v1/user/totp/setup"
                | "/api/v1/user/totp/enable"
                | "/api/v1/user/logout-all",
            ) => true,
            ("DELETE", "/api/v1/user/totp" | "/api/v1/user/account") => true,
            ("GET", _) if setup_id.is_some_and(is_sid) => true,
            ("DELETE", _)
                if direct_entry.is_some_and(is_sid)
                    || account_device.is_some_and(is_sid)
                    || oauth_link_id.is_some_and(is_sid)
                    || trusted_device_id.is_some_and(is_sid) =>
            {
                true
            }
            ("PATCH", _) if trusted_device_id.is_some_and(is_sid) => true,
            ("PUT", _) if direct_entry.is_some_and(is_sid) => true,
            ("PUT", _) => account_device
                .and_then(|tail| {
                    tail.strip_suffix("/revoke")
                        .or_else(|| tail.strip_suffix("/resume"))
                })
                .is_some_and(is_sid),
            ("GET" | "DELETE" | "PATCH", _) => session_tail
                .map(|tail| {
                    if method == "GET" {
                        tail.strip_suffix("/node").unwrap_or(tail)
                    } else {
                        tail
                    }
                })
                .is_some_and(is_sid),
            ("POST", _) => {
                session_tail
                    .and_then(|tail| {
                        ["/rename", "/activity-read", "/close"]
                            .iter()
                            .find_map(|suffix| tail.strip_suffix(suffix))
                    })
                    .is_some_and(is_sid)
                    || account_device
                        .and_then(|tail| tail.strip_suffix("/rename").or_else(|| tail.strip_suffix("/authorize-pubkey")))
                        .is_some_and(is_sid)
            }
            _ => false,
        };
    allowed
}

/// Distinguish an expired/revoked session JWT `401` (from auth middleware) from
/// a step-up confirmation failure `401` (wrong current password or TOTP code on
/// password/TOTP/account-deletion routes), so mistyping a confirmation password
/// never wipes a valid account JWT or disconnects the profile.
pub(crate) fn is_auth_session_invalid(
    method: &str,
    path: &str,
    status: reqwest::StatusCode,
    data: &Value,
) -> bool {
    if status != reqwest::StatusCode::UNAUTHORIZED {
        return false;
    }
    let (endpoint, _) = path.split_once('?').unwrap_or((path, ""));
    let is_confirmation_route = matches!(
        (method, endpoint),
        ("PUT", "/api/v1/user/password")
            | ("POST", "/api/v1/user/totp/setup" | "/api/v1/user/totp/enable")
            | ("DELETE", "/api/v1/user/totp" | "/api/v1/user/account")
    );
    if is_confirmation_route {
        if let Some(err) = data
            .as_object()
            .and_then(|o| o.get("error"))
            .and_then(Value::as_str)
        {
            let lower = err.trim().to_ascii_lowercase();
            if !lower.is_empty()
                && lower != "unauthorized"
                && !lower.contains("token")
                && !lower.contains("session")
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn account_client(
    proxy: &omta_updater::http::EgressProxy,
) -> Result<reqwest::Client, String> {
    use omta_updater::http::EgressProxy;
    use std::sync::OnceLock;
    // A system route can change with the network. Custom routes may contain credentials.
    static DIRECT: OnceLock<reqwest::Client> = OnceLock::new();
    let direct = matches!(proxy, EgressProxy::Direct);
    if let Some(client) = DIRECT.get().filter(|_| direct) {
        return Ok(client.clone());
    }
    let builder = reqwest::Client::builder()
        .pool_idle_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(4)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(8));
    #[cfg(debug_assertions)]
    let builder = builder.danger_accept_invalid_certs(true);
    let client = omta_updater::http::apply_egress_async(builder, proxy)
        .map_err(|error| error.to_string())?
        .build()
        .map_err(|error| error.to_string())?;
    Ok(if direct {
        DIRECT.get_or_init(|| client).clone()
    } else {
        client
    })
}

pub(crate) async fn account_request(
    root: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
    proxy: &omta_updater::http::EgressProxy,
) -> Result<(reqwest::StatusCode, Value), String> {
    account_request_with(&account_client(proxy)?, root, token, method, path, body).await
}

async fn account_request_with(
    client: &reqwest::Client,
    root: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(reqwest::StatusCode, Value), String> {
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut request = client
        .request(method, format!("{}{}", root.trim_end_matches('/'), path))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let mut response = request
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error.without_url().to_string())?
    {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err("workspace response is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let data = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        if status.is_success() || bytes.is_empty() {
            Value::Null
        } else {
            Value::String(String::from_utf8_lossy(&bytes).into_owned())
        }
    });
    Ok((status, data))
}

/// Validate that a DERP registration `candidate_base` stays strictly on the same
/// origin (scheme, host, port) as the configured account `root`, never downgrades
/// to non-loopback cleartext HTTP, and only appends an optional `/n<digits>` node prefix.
pub(crate) fn validate_same_origin_node_base(
    configured_root: &str,
    candidate_base: &str,
) -> Result<String, String> {
    let base = url::Url::parse(configured_root).map_err(|e| format!("invalid account root: {e}"))?;
    let cand = url::Url::parse(candidate_base).map_err(|e| format!("invalid node base: {e}"))?;
    let scheme_ok = match cand.scheme() {
        "https" => true,
        "http" => matches!(
            cand.host(),
            Some(url::Host::Domain(h)) if h.eq_ignore_ascii_case("localhost")
        ) || matches!(cand.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(cand.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback()),
        _ => false,
    };
    if !scheme_ok {
        return Err("refusing to send bearer token over non-loopback cleartext HTTP".into());
    }
    if !cand.username().is_empty()
        || cand.password().is_some()
        || cand.query().is_some()
        || cand.fragment().is_some()
    {
        return Err("invalid node base URL components".into());
    }
    let same_scheme = base.scheme() == cand.scheme();
    let same_host = base
        .host_str()
        .zip(cand.host_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    let same_port = base.port_or_known_default() == cand.port_or_known_default();
    if !same_scheme || !same_host || !same_port {
        return Err("refusing to send bearer token to cross-origin DERP node URL".into());
    }
    let base_path = base.path().trim_end_matches('/');
    let cand_path = cand.path().trim_end_matches('/');
    let path_ok = if cand_path == base_path {
        true
    } else if let Some(rest) = cand_path.strip_prefix(base_path) {
        rest.strip_prefix("/n")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    } else {
        false
    };
    if !path_ok {
        return Err("refusing to send bearer token to unexpected node path".into());
    }
    Ok(cand.as_str().trim_end_matches('/').to_string())
}

pub(crate) fn derp_node_base(root: &str, url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url.trim()).ok()?;
    let path = parsed.path().trim_end_matches('/').to_owned();
    parsed.set_path(path.strip_suffix("/derp").unwrap_or(&path));
    parsed.set_query(None);
    parsed.set_fragment(None);
    validate_same_origin_node_base(root, parsed.as_str()).ok()
}

/// Discover built-in `omts` DERP servers (`GET /api/v1/p2p/derp-config`) and
/// optional cluster-pinned `node_base_url`.
pub(crate) async fn fetch_derp_config(
    root: &str,
    token: &str,
    proxy: &omta_updater::http::EgressProxy,
) -> Result<(Vec<omt_common::models::DerpServerSpec>, Option<String>), String> {
    let validated_root = validate_same_origin_node_base(root, root)?;
    let (status, data) = account_request(
        &validated_root,
        token,
        "GET",
        "/api/v1/p2p/derp-config",
        None,
        proxy,
    )
    .await?;
    if !status.is_success() {
        return Ok((Vec::new(), None));
    }
    if !data.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Ok((Vec::new(), None));
    }
    let node_base = data
        .get("node_base_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| validate_same_origin_node_base(&validated_root, s).ok());
    let servers: Vec<omt_common::models::DerpServerSpec> = data
        .get("servers")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    Ok((
        servers.into_iter().filter(|s| s.validate().is_ok()).collect(),
        node_base,
    ))
}

/// Register a client Curve25519 DERP public key with `omts` (`POST /api/v1/p2p/derp-register`)
/// before dialing a built-in `--derp-policy=account` DERP server.
pub(crate) async fn register_derp_node(
    account_root: &str,
    target_base: &str,
    token: &str,
    node_key: &[u8; 32],
    client: &reqwest::Client,
) -> Result<(), String> {
    use base64::Engine as _;
    let validated_target = validate_same_origin_node_base(account_root, target_base)?;
    let body = serde_json::json!({
        "node_key_b64": base64::engine::general_purpose::STANDARD.encode(node_key),
        "ttl_secs": 86400,
    });
    let (status, _) = account_request_with(
        client,
        &validated_target,
        token,
        "POST",
        "/api/v1/p2p/derp-register",
        Some(body),
    )
    .await?;
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("derp-register returned HTTP {}", status.as_u16()))
    }
}

/// Read per-origin shared DERP secrets for `--derp-policy=token` from a
/// protected local JSON map (`~/.config/oh-my-term/derp-tokens.json`, keyed by
/// `https://host:port`). Never broadcasts a single global token to arbitrary relays.
pub(crate) fn read_local_derp_tokens_by_origin() -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return out;
    };
    let path = std::path::PathBuf::from(home)
        .join(".config")
        .join("oh-my-term")
        .join("derp-tokens.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    let Ok(map) = serde_json::from_str::<std::collections::HashMap<String, String>>(&raw) else {
        return out;
    };
    for (k, v) in map {
        let tok = v.trim();
        if tok.is_empty() || tok.contains('\r') || tok.contains('\n') {
            continue;
        }
        if let Some(origin) = omt_p2p::derp::canonical_derp_origin(&k) {
            out.insert(origin, tok.to_string());
        }
    }
    out
}

pub(crate) fn socket_protocols(
    root: &str,
    target: &str,
    requested: &[String],
    token: &str,
) -> Result<Vec<String>, String> {
    let base = url::Url::parse(root).map_err(|error| error.to_string())?;
    let target = url::Url::parse(target).map_err(|error| error.to_string())?;
    if target.scheme() != "wss"
        || base.host() != target.host()
        || base.port_or_known_default() != target.port_or_known_default()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.query().is_some()
        || target.fragment().is_some()
    {
        return Err("WebSocket outside the profile origin".into());
    }
    let path = target
        .path()
        .strip_prefix(base.path().trim_end_matches('/'))
        .and_then(|path| path.strip_prefix('/'))
        .ok_or("WebSocket outside the profile mount")?;
    let path = match path.split_once('/') {
        Some((node, tail))
            if node
                .strip_prefix('n')
                .is_some_and(|n| n.parse::<u16>().is_ok()) =>
        {
            tail
        }
        _ => path,
    };
    if path == "ws/remote-debug/page" {
        let is_page_token = requested
            .get(1)
            .and_then(|value| value.strip_prefix("omt-rd-page."))
            .and_then(|value| value.split_once('.'))
            .is_some_and(|(code, token)| {
                code.len() == 16
                    && code.bytes().all(|b| b.is_ascii_alphanumeric())
                    && valid_identifier(token)
            });
        return if requested.len() == 2 && requested[0] == "omt" && is_page_token {
            Ok(requested.to_vec())
        } else {
            Err("invalid remote debug WebSocket credentials".into())
        };
    }
    let id = path
        .strip_prefix("ws/device/")
        .or_else(|| path.strip_prefix("ws/terminal/"))
        .ok_or("unsupported workspace WebSocket endpoint")?;
    if !requested.is_empty() || !valid_identifier(id) {
        return Err("invalid workspace WebSocket endpoint".into());
    }
    Ok(vec!["omt".into(), format!("jwt-bearer.{token}")])
}

pub(crate) fn valid_identifier(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_requests_reuse_tcp_but_send_only_the_current_account_token() {
        use omta_updater::http::EgressProxy;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(stream);
            for token in ["first", "second"] {
                let mut auth = Vec::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" { break; }
                    if line.to_ascii_lowercase().starts_with("authorization:") {
                        auth.push(line.split_once(':').unwrap().1.trim().to_owned());
                    }
                }
                assert_eq!(auth, [format!("Bearer {token}")]);
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
            }
        };
        let requests = async {
            for token in ["first", "second"] {
                let (status, _) = account_request(&root, token, "GET", "/api/v1", None, &EgressProxy::Direct)
                    .await.unwrap();
                assert!(status.is_success());
            }
            let blocked = crate::omtn_direct::fetch_account_direct_endpoint(
                &root,
                "third",
                &format!("d_{}", "a".repeat(32)),
                &EgressProxy::Unavailable,
            ).await.unwrap_err();
            assert!(blocked.contains("proxy egress unavailable"), "{blocked}");
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, requests);
        }).await.unwrap();
    }

    #[test]
    fn registration_uses_only_the_configured_origin_and_its_node_paths() {
        let root = "https://example.test/omt";
        for suffix in ["", "/derp", "/n2", "/n2/derp/"] {
            let base = if suffix.starts_with("/n2") { "/n2" } else { "" };
            assert_eq!(derp_node_base(root, &format!("{root}{suffix}")), Some(format!("{root}{base}")));
        }
        for url in ["https://example.test:444/omt/derp", "https://example.test/other/derp"] {
            assert_eq!(derp_node_base(root, url), None);
        }
    }

    #[test]
    fn profile_socket_keeps_credentials_within_the_configured_mount() {
        let base = "https://example.test/workspace/";
        let token = "account-token";
        assert_eq!(
            socket_protocols(
                base,
                "wss://example.test/workspace/n2/ws/terminal/session",
                &[],
                token
            )
            .unwrap(),
            ["omt", "jwt-bearer.account-token"]
        );
        for target in [
            "wss://example.test/sibling/ws/terminal/session",
            "wss://example.test/workspace/../ws/terminal/session",
            "wss://example.test/workspace/ws/terminal/session?jwt=wrong",
            "wss://other.test/workspace/ws/terminal/session",
        ] {
            assert!(
                socket_protocols(base, target, &[], token).is_err(),
                "{target}"
            );
        }
    }

    #[test]
    fn step_up_confirmation_401_does_not_invalidate_profile_session() {
        assert!(!is_auth_session_invalid(
            "POST",
            "/api/v1/user/totp/setup",
            reqwest::StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "error": "incorrect password" }),
        ));
        assert!(!is_auth_session_invalid(
            "PUT",
            "/api/v1/user/password",
            reqwest::StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "error": "current password is incorrect" }),
        ));
        assert!(!is_auth_session_invalid(
            "DELETE",
            "/api/v1/user/account",
            reqwest::StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "error": "confirmation failed" }),
        ));
        // Auth middleware plain-text "unauthorized" or non-confirmation routes MUST invalidate!
        assert!(is_auth_session_invalid(
            "POST",
            "/api/v1/user/totp/setup",
            reqwest::StatusCode::UNAUTHORIZED,
            &Value::String("unauthorized".into()),
        ));
        assert!(is_auth_session_invalid(
            "GET",
            "/api/v1/user/profile",
            reqwest::StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "error": "unauthorized" }),
        ));
    }

    #[test]
    fn allowed_request_permits_per_profile_settings_and_rejects_traversal() {
        assert!(!allowed_request("POST", "/api/v1/user/devices/a/b/authorize-pubkey"));
        assert!(!allowed_request("GET", "/api/v1/user/devices/a/authorize-pubkey"));
        for (method, path) in [
            ("GET", "/auth/providers"),
            ("GET", "/api/v1/version"),
            ("GET", "/api/v1/user/profile"),
            ("PUT", "/api/v1/user/profile"),
            ("PUT", "/api/v1/user/password"),
            ("POST", "/api/v1/user/password"),
            ("POST", "/api/v1/user/devices/dev-1/authorize-pubkey"),
            ("POST", "/api/v1/user/totp/setup"),
            ("POST", "/api/v1/user/totp/enable"),
            ("DELETE", "/api/v1/user/totp"),
            ("POST", "/api/v1/user/logout-all"),
            ("DELETE", "/api/v1/user/account"),
            ("GET", "/api/v1/user/oauth-links"),
            ("DELETE", "/api/v1/user/oauth-links/link-123"),
            ("GET", "/api/v1/user/trusted-devices"),
            ("PUT", "/api/v1/devices/direct/d_0123456789abcdef0123456789abcdef"),
            ("PATCH", "/api/v1/user/trusted-devices/td_99"),
            ("DELETE", "/api/v1/user/trusted-devices/td_99"),
        ] {
            assert!(allowed_request(method, path), "{method} {path} should be allowed");
        }
        for (method, path) in [
            ("DELETE", "/api/v1/user/oauth-links/../admin"),
            ("PUT", "/api/v1/devices/direct/a/b"),
            ("PATCH", "/api/v1/user/trusted-devices/a/b"),
            ("GET", "/api/v1/admin/users"),
            ("POST", "/api/v1/version"),
            ("POST", "/api/v1/user/profile"),
        ] {
            assert!(!allowed_request(method, path), "{method} {path} should be rejected");
        }
    }
}

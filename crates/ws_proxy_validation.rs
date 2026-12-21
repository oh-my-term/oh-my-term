//! Renderer-facing WebSocket request fields and the configured-server
//! boundary common to both shells. Direct devices match their exact endpoint
//! in the platform command before reaching the shared dialer.

use std::borrow::Cow;
use tokio_tungstenite::tungstenite::http::Uri;

use super::OpenReq;

#[derive(serde::Deserialize)]
pub struct ProxyOverride {
    pub mode: String,
    #[serde(default)]
    pub url: String,
}

#[derive(serde::Deserialize)]
pub struct SendReq {
    pub id: String,
    #[serde(rename = "dataB64")]
    pub data_b64: String,
    #[serde(default)]
    pub binary: bool,
}

#[derive(serde::Deserialize)]
pub struct CloseReq {
    pub id: String,
    #[serde(default = "default_close_code")]
    pub code: u16,
    #[serde(default)]
    pub reason: String,
}

fn default_close_code() -> u16 {
    1000
}

pub(super) fn validate_open_req(req: &OpenReq, allowed_origin: Option<&str>) -> Result<(), String> {
    let uri: Uri = req
        .url
        .parse()
        .map_err(|e| format!("bad websocket url: {e}"))?;
    if uri.scheme_str() != Some("wss") {
        return Err("ws_proxy only accepts wss:// URLs".to_string());
    }
    if uri.host().is_none() {
        return Err("ws_proxy URL must include a host".to_string());
    }

    let allowed_origin = allowed_origin.ok_or_else(|| {
        "ws_proxy: no server origin configured (complete onboarding first)".to_string()
    })?;
    if !wss_origin_allowed(&uri, allowed_origin) {
        return Err("ws_proxy URL origin must match the configured server origin".to_string());
    }
    if let Some(name) = req.headers.keys().next() {
        return Err(format!("header not allowed from renderer: {name}"));
    }
    Ok(())
}

fn wss_origin_allowed(uri: &Uri, allowed_origin: &str) -> bool {
    let Ok(base) = allowed_origin.parse::<Uri>() else {
        return false;
    };
    let Some(host) = base.host() else {
        return false;
    };
    let default_port = if matches!(base.scheme_str(), Some("https" | "wss")) {
        443
    } else {
        80
    };
    if host.is_empty()
        || Some(host) != uri.host()
        || base.port_u16().unwrap_or(default_port) != uri.port_u16().unwrap_or(443)
    {
        return false;
    }

    // The handshake sends the raw path. Require the exact mount including
    // its slash, then verify that decoding cannot change segment boundaries
    // or introduce traversal. The mount is already a literal prefix, so
    // decoding the target checks both paths in one pass.
    let root = base.path();
    let Some(rest) = uri.path().strip_prefix(root) else {
        return false;
    };
    (root.ends_with('/') || rest.starts_with('/')) && decode_routing_path(uri.path()).is_some()
}

/// Use the same single decode for routing, session ownership and quota.
/// Normal ASCII paths stay borrowed. A decoded slash changes the number
/// of segments, a residual '%' could be decoded again by a downstream hop.
pub(super) fn decode_routing_path(path: &str) -> Option<Cow<'_, str>> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    if decoded.contains(['%', '\\'])
        || decoded.contains("//")
        || decoded
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
        || (matches!(decoded, Cow::Owned(_))
            && decoded.matches('/').count() != path.matches('/').count())
    {
        return None;
    }
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn open_req(url: &str) -> OpenReq {
        serde_json::from_value(json!({"id": "test-ws", "url": url})).unwrap()
    }

    #[test]
    fn renderer_requests_keep_auth_subprotocols_but_refuse_custom_headers() {
        let mut req = open_req("wss://example.test/api/v1/ws");
        let origin = Some("https://example.test/");
        validate_open_req(&req, origin).unwrap();
        req.protocols = vec!["omt".into(), "jwt-bearer.token".into()];
        validate_open_req(&req, origin).unwrap();
        req.headers
            .insert("x-forwarded-for".into(), "127.0.0.1".into());
        assert!(validate_open_req(&req, origin)
            .unwrap_err()
            .contains("header not allowed"));
    }

    #[test]
    fn legacy_send_and_close_requests_keep_their_defaults() {
        let send: SendReq = serde_json::from_value(json!({"id":"s", "dataB64":"YQ=="})).unwrap();
        assert_eq!(send.data_b64, "YQ==");
        assert!(!send.binary);
        let close: CloseReq = serde_json::from_value(json!({"id":"s"})).unwrap();
        assert_eq!(close.code, 1000);
        assert!(close.reason.is_empty());
    }

    #[test]
    fn validate_open_req_requires_wss_and_a_configured_origin() {
        let req = open_req("ws://example.test/socket");
        assert!(validate_open_req(&req, Some("https://example.test/"))
            .unwrap_err()
            .contains("wss://"));
        let req = open_req("wss://example.test/socket");
        assert!(validate_open_req(&req, None)
            .unwrap_err()
            .contains("no server origin"));
        for origin in [
            "https://other.test/",
            "https://example.test:7443/",
            "not a URL",
            "https://other.test/private/?token=hidden",
        ] {
            let error = validate_open_req(&req, Some(origin)).unwrap_err();
            assert!(!error.contains("hidden"));
            assert!(
                error.contains("must match the configured server origin"),
                "{error}"
            );
        }
    }

    #[test]
    fn validate_open_req_allows_matching_origin_with_port_and_prefix() {
        for (root, path) in [
            ("https://example.test", "wss://example.test:443/ws"),
            ("https://example.test/", "wss://example.test/other/ws"),
            (
                "https://example.test:7443/omt",
                "wss://example.test:7443/omt/ws/terminal/id",
            ),
            (
                "https://example.test:7443/omt/",
                "wss://example.test:7443/omt/n12/ws/device/id",
            ),
            (
                "https://example.test/team%20space/",
                "wss://example.test/team%20space/ws",
            ),
            (
                "https://example.test/%E9%83%A8%E9%97%A8/",
                "wss://example.test/%E9%83%A8%E9%97%A8/ws",
            ),
        ] {
            validate_open_req(&open_req(path), Some(root))
                .unwrap_or_else(|e| panic!("{path}: {e}"));
        }
        assert_eq!(
            decode_routing_path("/team%20space/ws").as_deref(),
            Some("/team space/ws")
        );
        assert!(matches!(
            decode_routing_path("/omt/ws/terminal/id"),
            Some(Cow::Borrowed(_))
        ));
    }

    #[test]
    fn validate_open_req_rejects_sibling_mounts_and_reencoded_aliases() {
        for path in ["/omt-b/ws", "/OMT/ws", "/%6fmt/ws", "/omt", "/omt-b%2fws"] {
            let req = open_req(&format!("wss://example.test{path}"));
            assert!(
                validate_open_req(&req, Some("https://example.test/omt/")).is_err(),
                "{path}"
            );
        }
        let req = open_req("wss://example.test/team%20space-b/ws");
        assert!(validate_open_req(&req, Some("https://example.test/team%20space/")).is_err());
    }

    #[test]
    fn validate_open_req_rejects_routing_ambiguous_paths() {
        for path in [
            "/omt/./ws",
            "/omt/%2e%2e/omt-b/ws",
            "/omt//ws",
            "/omt/a%2Fb/ws",
            "/omt/..%5comt-b/ws",
            "/omt/%2520/ws",
            "/omt/%ff/ws",
        ] {
            let req = open_req(&format!("wss://example.test{path}"));
            assert!(
                validate_open_req(&req, Some("https://example.test/omt/")).is_err(),
                "{path}"
            );
        }
        assert_eq!(decode_routing_path("/omt/%2520/ws"), None);
    }
}

use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Extension, Json, Router,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
pub use crate::state::{AppState, ServerConfig, LoginBudgetConfig};
// CORS is handled by the fronting nginx — no tower-http CorsLayer needed.

use crate::auth;
use crate::auth::{authenticate_jwt, jwt_db_verdict};
#[cfg(test)]
use crate::auth::JwtAuth;
use crate::handler_account;
use crate::handler_admin;
use crate::handler_admin_settings;
use crate::handler_admin_users;
use crate::handler_auth;
use crate::handler_devices;
use crate::handler_diagnostics;
use crate::handler_nodes;
use crate::handler_peers;
use crate::handler_terminal;
use crate::handler_user;
use crate::metrics;

#[derive(serde::Deserialize)]
struct RemoteDebugExtendRequest {
    page_token: String,
}

#[derive(serde::Deserialize)]
struct RemoteDebugReleaseRequest {
    page_token: String,
}

/// issue #16 W2-03: extend and release take both credentials in the body —
/// the relay code no longer sits in the request line.
#[derive(serde::Deserialize)]
struct RemoteDebugCredentialsRequest {
    code: String,
    page_token: String,
}

#[derive(serde::Serialize)]
struct RemoteDebugExtendResponse {
    ttl_seconds: u64,
}

// JWT auth middleware

/// Find the caller's JWT, in order of precedence: `Authorization: Bearer`,
/// the session cookie, then the WebSocket subprotocol.
///
/// `session_cookie` is the name the session cookie has on this deployment
/// ([`AppState::session_cookie_name`]). A request that carries that name
/// more than once — on any `Cookie` field — gets no token from the cookie at
/// all (issue #16 B1-05): two cookies of one name can only come from
/// different paths or — without the `__Host-` prefix — different subdomains,
/// and "first one wins" used to let whoever planted the other decide, or
/// lock out, the identity.
fn extract_jwt_from_request(req: &Request, session_cookie: &str) -> Option<String> {
    // Try Authorization: Bearer <token> header first
    if let Some(auth_header) = req.headers().get("authorization") {
        if let Ok(val) = auth_header.to_str() {
            if let Some(token) = val.strip_prefix("Bearer ") {
                return Some(token.to_string());
            }
        }
    }
    // Fall back to the session cookie
    let from_cookie = match crate::cookie::session_cookie_from_headers(req.headers(), session_cookie) {
        Ok(value) => value.map(|value| value.to_string()),
        Err(_) => {
            tracing::debug!(
                "session cookie named more than once or unreadable; the request is treated as unauthenticated"
            );
            None
        }
    };
    if from_cookie.is_some() {
        return from_cookie;
    }
    // Fall back to Sec-WebSocket-Protocol: jwt-bearer.<token>
    // Desktop Tauri WebView2 cannot set Authorization headers on native
    // WebSocket, so JWT travels as a subprotocol instead of a query param
    // (query params leak into server logs and Referrer headers).
    extract_ws_jwt(req.headers())
}

fn extract_ws_jwt(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(',')
                .map(|s| s.trim())
                .find_map(|s| s.strip_prefix("jwt-bearer.").map(|t| t.to_string()))
        })
        .filter(|token| !token.is_empty())
}

/// Issue #182: credential-free sentinel subprotocol. Clients offer it
/// alongside `device-token.<token>` / `jwt-bearer.<jwt>` so the 101 response
/// can settle on "omt" instead of echoing the long-lived credential back in
/// `Sec-WebSocket-Protocol` for every response-logging middlebox to see.
const WS_PROTOCOL_SENTINEL: &str = "omt";

/// issue #16 W2-03: the remote-debug credentials — the relay code and the
/// page token — ride `Sec-WebSocket-Protocol`, never the request line. The
/// request line lands in every access log, and code + token are all it takes
/// to attach as the page, extend or release the session. The page offers
/// `omt` plus `omt-rd-page.<code>.<page_token>`, the operator `omt` plus
/// `omt-rd-operator.<code>`. The code is alphanumeric and the page token a
/// UUID, both legal inside a subprotocol token. The 101 settles on the
/// sentinel only: echoing the entry would put the credentials into the
/// response headers. The request-line forms (code in the path, token in the
/// query) stay for one release, for pages cached from the previous one.
const RD_PAGE_PROTO: &str = "omt-rd-page.";
const RD_OPERATOR_PROTO: &str = "omt-rd-operator.";

/// Every entry of `Sec-WebSocket-Protocol`, trimmed. A header line that is
/// not valid text is an error, never skipped: a skipped line could hide a
/// duplicate or a conflicting credential from the checks below (codex
/// relay-p4).
fn ws_subprotocol_entries(headers: &axum::http::HeaderMap) -> Result<Vec<String>, &'static str> {
    let mut entries = Vec::new();
    for value in headers.get_all("sec-websocket-protocol") {
        let text = value
            .to_str()
            .map_err(|_| "unreadable subprotocol header")?;
        entries.extend(
            text.split(',')
                .map(|entry| entry.trim().to_string())
                .filter(|entry| !entry.is_empty()),
        );
    }
    Ok(entries)
}

/// The one entry starting with `prefix`, without it. No entry, or more than
/// one, is an error: two different values are never merged or picked between.
fn rd_subprotocol_value(
    headers: &axum::http::HeaderMap,
    prefix: &str,
) -> Result<String, &'static str> {
    let mut found: Option<String> = None;
    for entry in ws_subprotocol_entries(headers)? {
        if let Some(value) = entry.strip_prefix(prefix) {
            if found.is_some() {
                return Err("ambiguous remote debug subprotocol");
            }
            found = Some(value.to_string());
        }
    }
    found.ok_or("missing remote debug subprotocol")
}

/// The relay codes the hub hands out: uppercase alphanumeric, fixed length.
fn rd_code_shape_ok(code: &str) -> bool {
    code.len() == crate::remote_debug::REMOTE_DEBUG_CODE_LEN
        && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// `omt-rd-page.<code>.<page_token>`: the code carries no dot, so the first
/// one separates it from the page token. Shapes are checked here so that
/// nothing odd reaches the hub or the logs.
fn rd_page_credentials(
    headers: &axum::http::HeaderMap,
) -> Result<(String, String), &'static str> {
    let value = rd_subprotocol_value(headers, RD_PAGE_PROTO)?;
    match value.split_once('.') {
        Some((code, page_token))
            if rd_code_shape_ok(code) && uuid::Uuid::parse_str(page_token).is_ok() =>
        {
            Ok((code.to_string(), page_token.to_string()))
        }
        _ => Err("malformed remote debug subprotocol"),
    }
}

fn rd_operator_credentials(headers: &axum::http::HeaderMap) -> Result<String, &'static str> {
    let code = rd_subprotocol_value(headers, RD_OPERATOR_PROTO)?;
    if rd_code_shape_ok(&code) {
        Ok(code)
    } else {
        Err("malformed remote debug subprotocol")
    }
}

/// The credentials are wrong or missing: the upgrade is refused before it
/// starts. The reason names the defect, never a value.
fn rd_credentials_response(error: &'static str) -> Response {
    (StatusCode::UNAUTHORIZED, error).into_response()
}

/// The upgrade of a remote-debug route. The response settles on the
/// sentinel when the client offered it, and on nothing else: the entry that
/// carries the credentials is never echoed. `Err` for a header line that is
/// not valid text (the request is refused); `Ok(None)` when the client
/// offered no sentinel and the route requires one (see
/// `rd_no_sentinel_response`); the request-line routes take it as optional.
fn remote_debug_upgrade(
    ws: axum::extract::WebSocketUpgrade,
    headers: &axum::http::HeaderMap,
    sentinel_required: bool,
) -> Result<Option<axum::extract::WebSocketUpgrade>, &'static str> {
    let sentinel_offered = ws_subprotocol_entries(headers)?
        .iter()
        .any(|entry| entry == WS_PROTOCOL_SENTINEL);
    if sentinel_offered {
        return Ok(Some(ws.protocols([WS_PROTOCOL_SENTINEL])));
    }
    if sentinel_required {
        return Ok(None);
    }
    Ok(Some(ws))
}

fn rd_no_sentinel_response() -> Response {
    (StatusCode::BAD_REQUEST, "missing omt subprotocol").into_response()
}

fn extract_ws_device_token(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            // Clients offer "device-token.<actual_token>" plus the "omt"
            // sentinel (issue #182); legacy clients send the bare
            // "device-token.<actual_token>". Find the prefixed entry wherever
            // it sits instead of guessing by position; the position-based
            // fallback only serves the old "token, <actual>" shape.
            v.split(',')
                .map(|s| s.trim())
                .find_map(|s| s.strip_prefix("device-token.").map(|t| t.to_string()))
                .or_else(|| {
                    v.split(',')
                        .nth(1)
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.contains("device-token."))
                })
        })
        .filter(|token| !token.is_empty())
}

// WebSocket Origin gate (issue #184 N12)

/// Origins used by native WebViews.
/// Must stay in sync with the CORS origin allowlist the nginx drop-in
/// renders (deploy/nginx render inputs) — same trust decision, applied at
/// the WS layer because browsers do not enforce CORS on WebSocket upgrades
/// (that is exactly what CSWSH abuses).
const WS_OMTN_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
    "http://omt-web.localhost",
    "https://omt-web.localhost",
];

/// Native clients can omit Origin and sandboxed shells may send `null`.
/// Cookie writes require a concrete origin before using this same allowlist.
fn ws_origin_allowed_with(server_url: &str, origin: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    if origin.is_empty() || origin == "null" {
        return true;
    }
    let url = match url::Url::parse(origin) {
        Ok(u) => u,
        Err(_) => return false,
    };
    // Loopback origins (any port) are local development pages.
    let host = url.host_str().unwrap_or("");
    if matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
        && matches!(url.scheme(), "http" | "https")
    {
        return true;
    }
    if WS_OMTN_ORIGINS.contains(&origin) {
        return true;
    }
    if let Ok(server) = url::Url::parse(server_url) {
        if server.scheme() == url.scheme()
            && server.host_str() == url.host_str()
            && server.port() == url.port()
        {
            return true;
        }
    }
    false
}

async fn ws_origin_rejected(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    let origin = headers.get("origin").and_then(|value| value.to_str().ok());
    let server_url = &state.config.server_url;
    !ws_origin_allowed_with(server_url, origin)
}

// HTTP Origin gate for cookie-authenticated writes (issue #16 B1-04)

/// Methods that change state. GET and HEAD never trip a write gate.
const WRITE_METHODS: [axum::http::Method; 4] = [
    axum::http::Method::POST,
    axum::http::Method::PUT,
    axum::http::Method::PATCH,
    axum::http::Method::DELETE,
];

fn is_write_method(method: &axum::http::Method) -> bool {
    WRITE_METHODS.contains(method)
}

/// Whether the request's JWT is the one the browser attached on its own —
/// the session cookie — rather than a header the page's scripts were given.
/// A `Bearer` header always wins over the cookie, as in
/// [`extract_jwt_from_request`]; a cookie name that appears twice yields no
/// credential at all — the count spans every `Cookie` field, as in
/// [`extract_jwt_from_request`].
fn jwt_comes_from_cookie(req: &Request, session_cookie: &str) -> bool {
    let headers = req.headers();
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.strip_prefix("Bearer ").is_some());
    !bearer
        && matches!(
            crate::cookie::session_cookie_from_headers(headers, session_cookie),
            Ok(Some(_))
        )
}

/// SameSite cookies can accompany a sibling subdomain's requests. A browser
/// write must identify an allowed origin, including on body-less logout.
async fn cookie_write_origin_rejected(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    match headers.get("origin").and_then(|value| value.to_str().ok()) {
        None | Some("" | "null") => true,
        Some(_) => ws_origin_rejected(state, headers).await,
    }
}

fn ws_origin_forbidden_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({"error": "origin not allowed"})),
    )
        .into_response()
}

#[cfg(test)]
mod ws_origin_gate_tests {
    use super::ws_origin_allowed_with;

    const SERVER: &str = "https://deploy.example.com/omt";

    #[test]
    fn websocket_origins() {
        assert!(ws_origin_allowed_with(SERVER, None));
        for origin in [
            "",
            "null",
            "https://deploy.example.com",
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://omt-web.localhost",
            "https://omt-web.localhost",
            "http://localhost:8080",
            "http://127.0.0.1:3000",
            "http://[::1]:8080",
        ] {
            assert!(ws_origin_allowed_with(SERVER, Some(origin)), "{origin}");
        }
        for origin in [
            "https://evil.com",
            "http://deploy.example.com",
            "https://deploy.example.com.evil.com",
            "https://mirror.example.com",
            "https://mirror.example.com.evil.com",
            "not a url",
        ] {
            assert!(
                !ws_origin_allowed_with(SERVER, Some(origin)),
                "{origin}"
            );
        }
    }
}

#[cfg(test)]
mod token_extraction_tests {
    use super::{extract_jwt_from_request, extract_ws_device_token, extract_ws_jwt};
    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, Request};

    #[test]
    fn jwt_extraction_ignores_url_query_tokens() {
        let req = Request::builder()
            .uri("/ws/terminal/s1?jwt=leaked-jwt&token=leaked-token")
            .body(Body::empty())
            .unwrap();

        assert_eq!(
            extract_jwt_from_request(&req, crate::cookie::SESSION_COOKIE),
            None
        );
    }

    #[test]
    fn jwt_extraction_reads_subprotocol() {
        let req = Request::builder()
            .uri("/ws/terminal/s1")
            .header("sec-websocket-protocol", "jwt-bearer.my-jwt-token")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            extract_jwt_from_request(&req, crate::cookie::SESSION_COOKIE).as_deref(),
            Some("my-jwt-token")
        );
    }

    #[test]
    fn jwt_extraction_reads_the_cookie_under_the_deployment_name_only() {
        let req = |cookie: &str| {
            Request::builder()
                .uri("/api/v1/user/prefs/x")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap()
        };
        let host = "__Host-jwt_token=a; theme=dark";
        assert_eq!(
            extract_jwt_from_request(&req(host), crate::cookie::HOST_SESSION_COOKIE).as_deref(),
            Some("a")
        );
        // The legacy name is a different cookie as far as an https deployment
        // is concerned.
        assert_eq!(
            extract_jwt_from_request(&req("jwt_token=a"), crate::cookie::HOST_SESSION_COOKIE),
            None
        );
        // Twice the deployment's name, in either order: no token, rather
        // than the first one (issue #16 B1-05).
        for cookie in [
            "__Host-jwt_token=planted; __Host-jwt_token=a",
            "__Host-jwt_token=a; __Host-jwt_token=planted",
            "jwt_token=a; other=1; jwt_token=planted",
        ] {
            let name = if cookie.starts_with("__Host-") {
                crate::cookie::HOST_SESSION_COOKIE
            } else {
                crate::cookie::SESSION_COOKIE
            };
            assert_eq!(extract_jwt_from_request(&req(cookie), name), None, "{cookie}");
        }
        // The Bearer header still comes first, whatever the cookies say.
        let req = Request::builder()
            .uri("/api/v1/user/prefs/x")
            .header("authorization", "Bearer from-header")
            .header("cookie", "jwt_token=a; jwt_token=b")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            extract_jwt_from_request(&req, crate::cookie::SESSION_COOKIE).as_deref(),
            Some("from-header")
        );
    }

    #[test]
    fn jwt_subprotocol_ignores_empty_token() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("jwt-bearer."),
        );
        assert_eq!(extract_ws_jwt(&headers), None);
    }

    #[test]
    fn jwt_subprotocol_works_with_multiple_protocols() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("other-proto, jwt-bearer.abc123"),
        );
        assert_eq!(extract_ws_jwt(&headers).as_deref(), Some("abc123"));
    }

    #[test]
    fn ws_device_token_extraction_requires_subprotocol_header() {
        let headers = HeaderMap::new();
        assert_eq!(extract_ws_device_token(&headers), None);
    }

    #[test]
    fn ws_device_token_extraction_accepts_existing_protocol_formats() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("device-token.omtc-token"),
        );
        assert_eq!(
            extract_ws_device_token(&headers).as_deref(),
            Some("omtc-token")
        );

        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("token, legacy-token"),
        );
        assert_eq!(
            extract_ws_device_token(&headers).as_deref(),
            Some("legacy-token")
        );

        // Issue #182: sentinel-first offer from new clients.
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("device-token.omtc-token, omt"),
        );
        assert_eq!(
            extract_ws_device_token(&headers).as_deref(),
            Some("omtc-token")
        );
    }
}

async fn jwt_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());

    // issue #16 W1-04: the old #239 R9 short-circuit probed one per-IP
    // bucket before even looking at the token, so credential-less requests
    // from anyone on the exit IP locked logged-in users into 429. Garbage
    // and revoked-but-signed tokens are now metered separately — see
    // `authenticate_request`.
    let token = extract_jwt_from_request(&req, state.session_cookie_name());
    let auth_user = match authenticate_request(&state, &remote, token).await {
        Ok(user) => user,
        Err(response) => return response,
    };

    // issue #16 B1-04: once the caller is known to have come in through
    // the session cookie, a state-changing request must also originate from
    // a page this deployment serves — see `cookie_write_origin_rejected`.
    if is_write_method(req.method())
        && jwt_comes_from_cookie(&req, state.session_cookie_name())
        && cookie_write_origin_rejected(&state, req.headers()).await
    {
        tracing::warn!(
            user_id = %auth_user.user_id,
            path = %req.uri().path(),
            "refused a cookie-authenticated write from an origin this deployment does not serve"
        );
        return ws_origin_forbidden_response();
    }

    req.extensions_mut().insert(auth_user);
    next.run(req).await
}

/// Authenticate the caller of a JWT-protected request from its (optional)
/// token, classifying failures so they hit the right limiter (issue #16
/// W1-04, shared by the middleware and `/auth/status`):
///
/// - no token, or a token that fails the local signature/expiry check →
///   the per-IP garbage bucket: 401 until it is drained, then 429. This is
///   the only path an IP can be locked out through, and it needs no
///   credential to trigger, so it is kept away from every other outcome.
/// - a correctly signed token → never an IP-level decision. The DB re-check
///   decides; a definitive "revoked" answer is cached per token for
///   [`crate::auth_reject_cache::REJECT_TTL`], so replaying a revoked token
///   costs no further lookups.
async fn authenticate_request(
    state: &AppState,
    remote: &str,
    token: Option<String>,
) -> Result<auth::AuthUser, Response> {
    authenticate_request_with_claims(state, remote, token)
        .await
        .map(|(user, _)| user)
}

async fn authenticate_request_with_claims(
    state: &AppState,
    remote: &str,
    token: Option<String>,
) -> Result<(auth::AuthUser, crate::jwt::JwtClaims), Response> {
    let token = match token {
        Some(t) if !t.is_empty() => t,
        _ => return Err(auth_garbage_response(state, remote)),
    };
    let claims = match state.jwt.validate(&token) {
        Ok(claims) => claims,
        Err(_) => return Err(auth_garbage_response(state, remote)),
    };
    // One DB check at a time per token (codex r3): requests arriving while
    // it is in flight share its verdict, and a definitive rejection is then
    // answered from the cache for the TTL. The verified claims are reused —
    // the token is not verified a second time.
    let fingerprint = crate::auth_reject_cache::AuthRejectCache::fingerprint(&token);
    let verdict = state
        .auth_reject_cache
        .resolve(fingerprint, || async {
            jwt_db_verdict(state, &claims).await.into_token_verdict()
        })
        .await;
    match verdict {
        Ok(user) => Ok((user, claims)),
        // Revoked and lookup-failed alike answer 401 (fail closed, as
        // before); only the former is cached.
        Err(_) => Err(unauthorized_response(&state.config.url_prefix)),
    }
}

/// A request with no usable credential: charged to the per-IP garbage
/// bucket; 429 once that is drained, otherwise the normal 401.
fn auth_garbage_response(state: &AppState, remote: &str) -> Response {
    if !state.auth_garbage_limit.allow(remote) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }
    unauthorized_response(&state.config.url_prefix)
}

fn unauthorized_response(url_prefix: &str) -> Response {
    // login_url MUST respect url_prefix so browsers served from {prefix}/
    // redirect to {prefix}/login, not the nginx root. Otherwise on shared
    // nginx (prod) users land on an unrelated site at example.com/login.
    let login_url = format!("{url_prefix}/login");
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "unauthorized", "login_url": login_url})),
    )
        .into_response()
}

// Admin guard middleware

async fn admin_guard_middleware(req: Request, next: Next) -> Response {
    if let Some(auth_user) = req.extensions().get::<auth::AuthUser>() {
        if auth_user.role == "admin" {
            return next.run(req).await;
        }
    }
    StatusCode::FORBIDDEN.into_response()
}

// Read rate limit middleware

async fn read_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());

    if !state.read_limit.allow(&remote) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }

    next.run(req).await
}

// Per-user write rate limit (gitea#24 S6)

/// Cap WRITE requests (POST/PUT/PATCH/DELETE) per authenticated user across
/// the whole jwt_routes group (gitea#24 S6). Until now only one endpoint
/// carried a per-user write bucket, so a single account could linearly
/// amplify DB writes (session/device/reg-token create + delete loops) with
/// no ceiling. GET traffic — the browser's polling — is untouched, so the
/// bucket cannot 429 a passive session view. Mounted INSIDE
/// `jwt_auth_middleware` (outermost) so the identity is already resolved.
async fn user_write_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if is_write_method(req.method()) {
        if let Some(auth) = req.extensions().get::<crate::auth::AuthUser>() {
            let key = format!("user-write:{}", auth.user_id);
            if !state.write_limit.allow(&key) {
                tracing::warn!(user_id = %auth.user_id, "per-user write rate limit exceeded");
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "rate limit exceeded"})),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

// Public OAuth rate limit middleware

/// Per-IP limiter for the unauthenticated JSON OAuth init/exchange endpoints
/// (#80 F-07 / issue #128). Tighter than the generic read bucket: init mints
/// link-state entries and exchange can drive upstream provider token
/// attempts, both reachable without any credentials.
async fn oauth_public_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());

    if !state.oauth_public_limit.allow(&remote) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }

    next.run(req).await
}

/// Per-IP limiter for POST /api/v1/auth/oauth/poll (system-browser flow).
/// Sized for the shell's ~1.5 s polling cadence plus several concurrent
/// shells behind one NAT — the init/exchange bucket is an order of
/// magnitude tighter and must not be drained by background polling
/// (codex r1 P1-2).
async fn oauth_poll_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());

    if !state.oauth_poll_limit.allow(&remote) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }

    next.run(req).await
}

/// Per-IP limiter for the public bootstrap-token endpoints (R12c). Distinct
/// from the generic read bucket on purpose: those routes must still reach
/// token validation when a browser peer has drained the read bucket, or
/// install-v3.sh fails with a misleading 429 before consuming its token.
async fn bootstrap_token_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());

    if !state.bootstrap_token_limit.allow(&remote) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }

    next.run(req).await
}

// Security headers middleware

async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert("x-frame-options", "DENY".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert(
        "referrer-policy",
        "strict-origin-when-cross-origin".parse().unwrap(),
    );
    // issue #16 W9-02: nothing omts serves is a static asset, and several
    // responses carry a login token or user info — browser and shared caches
    // must not keep them.
    headers.insert("cache-control", "no-store".parse().unwrap());
    resp
}

// Auth handlers (login, callback, logout, status, test)

async fn password_login_policy(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if !handler_auth::password_login_enabled(&state).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "password login is disabled"})),
        )
            .into_response();
    }
    next.run(request).await
}

async fn handle_login(State(state): State<Arc<AppState>>) -> Response {
    let state_token = {
        use rand::Rng;
        let mut buf = [0u8; 32];
        rand::rng().fill_bytes(&mut buf);
        hex::encode(buf)
    };

    let authorize_url = state.feishu.authorize_url(&state_token);

    let cookie = crate::cookie::CookieBuilder {
        name: "oauth_state",
        value: &state_token,
        http_only: true,
        secure: state.config.https_frontend,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(300),
    }
    .build(&state.config.url_prefix);

    Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", cookie)
        .header("location", authorize_url)
        .body(axum::body::Body::empty())
        .unwrap()
}

async fn handle_auth_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    // Extract oauth_state cookie
    let cookie_state = headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|c| {
                let c = c.trim();
                c.strip_prefix("oauth_state=").map(|val| val.to_string())
            })
        })
        .unwrap_or_default();

    if cookie_state.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain")],
            "missing state cookie".to_string(),
        )
            .into_response();
    }

    let query_state = params.get("state").cloned().unwrap_or_default();
    if query_state.is_empty() || !auth::secure_compare(&query_state, &cookie_state) {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain")],
            "state mismatch".to_string(),
        )
            .into_response();
    }

    let code = params.get("code").cloned().unwrap_or_default();
    if code.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain")],
            "missing code parameter".to_string(),
        )
            .into_response();
    }

    let user = match state.feishu.exchange_code(&code).await {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("feishu exchange code: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "authentication failed".to_string(),
            )
                .into_response();
        }
    };

    let clear_state_cookie_owned = crate::cookie::CookieBuilder {
        name: "oauth_state",
        value: "",
        http_only: false,
        secure: false,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(0),
    }
    .build(&state.config.url_prefix);
    let clear_link_mode_cookie_owned = crate::cookie::CookieBuilder {
        name: "oauth_link_mode",
        value: "",
        http_only: false,
        secure: false,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(0),
    }
    .build(&state.config.url_prefix);
    let clear_state_cookie = clear_state_cookie_owned.as_str();
    let clear_link_mode_cookie = clear_link_mode_cookie_owned.as_str();

    // Link mode: /settings/oauth/link/feishu sets oauth_link_mode=1 before
    // redirecting to the provider. If that cookie is present, this callback
    // is for attaching Feishu to an already-authenticated user rather than
    // logging in. Without this branch, a user who unlinks and re-links sees
    // "account not linked" because the legacy login lookup runs instead.
    let link_mode = headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .map(|cookies| cookies.split(';').any(|c| c.trim() == "oauth_link_mode=1"))
        .unwrap_or(false);

    if link_mode {
        let (link_user_id, expected_auth_version) = match state
            .oauth_link_state
            .take_with_provider(&cookie_state)
            .await
        {
            Some((uid, bound_provider, auth_version)) => {
                // This legacy callback only ever creates a "feishu" link. If the
                // flow was initiated for a different provider, reject rather than
                // silently binding the wrong provider to the account.
                if let Some(bound) = bound_provider {
                    if bound != "feishu" {
                        tracing::warn!(
                            bound_provider = %bound,
                            "feishu legacy callback: provider mismatch during link, rejecting"
                        );
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .header("content-type", "text/plain")
                            .header("set-cookie", clear_state_cookie)
                            .header("set-cookie", clear_link_mode_cookie)
                            .body(axum::body::Body::from("provider mismatch".to_string()))
                            .unwrap()
                            .into_response();
                    }
                }
                let auth_version = match auth_version {
                    Some(version) => version,
                    None => {
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .header("content-type", "text/plain")
                            .header("set-cookie", clear_state_cookie)
                            .header("set-cookie", clear_link_mode_cookie)
                            .body(axum::body::Body::from("link session revoked".to_string()))
                            .unwrap()
                            .into_response();
                    }
                };
                (uid, auth_version)
            }
            None => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "text/plain")
                    .header("set-cookie", clear_state_cookie)
                    .header("set-cookie", clear_link_mode_cookie)
                    .body(axum::body::Body::from(
                        "link session expired or not found, please retry".to_string(),
                    ))
                    .unwrap()
                    .into_response();
            }
        };

        match state.store.get_user_access(&link_user_id).await {
            Ok(u) if u.status == "active" && u.auth_version == expected_auth_version => {}
            _ => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "text/plain")
                    .header("set-cookie", clear_state_cookie)
                    .header("set-cookie", clear_link_mode_cookie)
                    .body(axum::body::Body::from(
                        "user not found or inactive".to_string(),
                    ))
                    .unwrap()
                    .into_response();
            }
        }

        let link = omt_common::models::UserOAuthLink {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: link_user_id,
            provider_id: "feishu".to_string(),
            external_user_id: user.open_id.clone(),
            external_username: user.name.clone(),
            created_at: chrono::Utc::now(),
        };

        match state
            .store
            .create_user_oauth_link_if_auth_current(&link, expected_auth_version)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "text/plain")
                    .header("set-cookie", clear_state_cookie)
                    .header("set-cookie", clear_link_mode_cookie)
                    .body(axum::body::Body::from("link session revoked".to_string()))
                    .unwrap()
                    .into_response();
            }
            Err(e) => {
                let body = if e.is_unique_violation() {
                    "this OAuth account is already linked"
                } else {
                    tracing::error!("auth callback: create link: {}", e);
                    "failed to link account"
                };
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "text/plain")
                    .header("set-cookie", clear_state_cookie)
                    .header("set-cookie", clear_link_mode_cookie)
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap()
                    .into_response();
            }
        }

        let redirect_target = crate::cookie::post_auth_redirect(&state.config.url_prefix);
        return Response::builder()
            .status(StatusCode::FOUND)
            .header("set-cookie", clear_state_cookie)
            .header("set-cookie", clear_link_mode_cookie)
            .header("location", redirect_target)
            .body(axum::body::Body::empty())
            .unwrap()
            .into_response();
    }

    // Look up user by Feishu open_id via user_oauth_links
    let db_user = match state.store.get_user_by_oauth("feishu", &user.open_id).await {
        Ok(u) => u,
        Err(_) => {
            tracing::warn!(
                "auth callback: no linked user for feishu open_id={} name={}",
                user.open_id,
                user.name,
            );
            return (
                StatusCode::FORBIDDEN,
                [("content-type", "text/plain")],
                "account not linked".to_string(),
            )
                .into_response();
        }
    };

    // #28: disabled_inactive may finish signing in (recovery happens in
    // the login-finish transaction below); admin-disabled stays rejected.
    if !matches!(db_user.status.as_str(), "active" | "disabled_inactive") {
        return (
            StatusCode::FORBIDDEN,
            [("content-type", "text/plain")],
            "account disabled".to_string(),
        )
            .into_response();
    }

    let db_user = match state
        .store
        .complete_login(&db_user.id, db_user.auth_version)
        .await
    {
        Ok(omts_storage::CompleteLoginOutcome::Allowed {
            user,
            recovered,
            recovered_disabled_at,
        }) => {
            if recovered {
                tracing::info!(user_id = %user.id, "inactivity: account recovered by legacy oauth login");
                crate::inactivity::park_recovery_hint(&state, &user.id, recovered_disabled_at)
                    .await;
            }
            user
        }
        Ok(omts_storage::CompleteLoginOutcome::Rejected) => {
            return (
                StatusCode::FORBIDDEN,
                [("content-type", "text/plain")],
                "account disabled".to_string(),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("legacy oauth login finish: complete_login: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error".to_string(),
            )
                .into_response();
        }
    };

    let token_str = match state.jwt.issue(
        &db_user.id,
        &db_user.username,
        &db_user.role,
        db_user.auth_version,
    ) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("issue jwt: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error".to_string(),
            )
                .into_response();
        }
    };

    build_legacy_oauth_success_response(
        &state,
        &token_str,
        &cookie_state,
        &[clear_state_cookie, clear_link_mode_cookie],
    )
    .await
}

async fn build_legacy_oauth_success_response(
    state: &AppState,
    token_str: &str,
    cookie_state: &str,
    clear_cookies: &[&str],
) -> Response {
    // Native-app shells (desktop Tauri, mobile Tauri) carry the JWT in the URL
    // fragment, not the query string. Fragments are not sent to
    // servers/intermediaries and are not logged as request URLs, so the token
    // cannot leak via Referer / proxy logs / browser history the way a query
    // param would. The shell reader parses the fragment (desktop:
    // `omtn-desktop::main::oauth_navigation_action`; mobile: `terminal.html`
    // bootstrap reads `#token=`). The WS path already avoids query-param
    // tokens for the same reason.
    match state
        .oauth_native_app_state
        .take(cookie_state)
        .await
        .as_deref()
    {
        Some("desktop") => {
            let mut builder = Response::builder().status(StatusCode::FOUND).header(
                "location",
                format!("https://tauri.localhost/__auth_done#token={token_str}"),
            );
            for cookie in clear_cookies {
                builder = builder.header("set-cookie", *cookie);
            }
            return builder.body(axum::body::Body::empty()).unwrap();
        }
        Some("mobile") => {
            // Android Tauri serves bundled assets from tauri.localhost. Return
            // directly to that trusted local terminal; remote omts remains the
            // API/WS endpoint only.
            let mut builder = Response::builder().status(StatusCode::FOUND).header(
                "location",
                format!("http://tauri.localhost/terminal.html#token={token_str}"),
            );
            for cookie in clear_cookies {
                builder = builder.header("set-cookie", *cookie);
            }
            return builder.body(axum::body::Body::empty()).unwrap();
        }
        _ => {}
    }

    let jwt_cookie = crate::cookie::session_cookie(
        token_str,
        state.config.https_frontend,
        &state.config.url_prefix,
        state.jwt.ttl.as_secs() as i64,
    );
    let redirect_target = crate::cookie::post_auth_redirect(&state.config.url_prefix);
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", jwt_cookie)
        .header("location", redirect_target);
    for cookie in clear_cookies {
        builder = builder.header("set-cookie", *cookie);
    }
    builder.body(axum::body::Body::empty()).unwrap()
}

async fn handle_test_auth(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let token = params.get("token").cloned().unwrap_or_default();
    if token.is_empty() || !auth::secure_compare(&token, &state.config.test_token) {
        return (StatusCode::FORBIDDEN, "invalid test token").into_response();
    }

    // Find the first admin user to use as test auth identity
    let (test_user_id, test_username, test_auth_version) =
        match state.store.admin_list_users().await {
            Ok(users) => {
                if let Some(admin) = users.iter().find(|u| u.role == "admin") {
                    (admin.id.clone(), admin.username.clone(), admin.auth_version)
                } else {
                    ("test".to_string(), "e2e-test".to_string(), 0)
                }
            }
            Err(_) => ("test".to_string(), "e2e-test".to_string(), 0),
        };
    let token_str = match state
        .jwt
        .issue(&test_user_id, &test_username, "admin", test_auth_version)
    {
        Ok(t) => t,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
        }
    };

    let jwt_cookie = crate::cookie::session_cookie(
        &token_str,
        state.config.https_frontend,
        &state.config.url_prefix,
        state.jwt.ttl.as_secs() as i64,
    );

    let redirect_target = crate::cookie::post_auth_redirect(&state.config.url_prefix);
    Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", jwt_cookie)
        .header("location", redirect_target)
        .body(axum::body::Body::empty())
        .unwrap()
}

/// The remote identity for auth-fail accounting (same extraction as
/// `jwt_auth_middleware`).
fn auth_gate_remote(state: &AppState, req: &Request) -> String {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string())
}

/// A fully authenticated logout bumps auth_version and revokes the account's
/// live browser, DERP and debug sessions. Check Origin before any cookie-based
/// write, including clearing expired cookies, to prevent cross-site logout.
async fn handle_auth_logout(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if jwt_comes_from_cookie(&req, state.session_cookie_name())
        && cookie_write_origin_rejected(&state, req.headers()).await
    {
        return ws_origin_forbidden_response();
    }
    // Exhausting the failure budget skips the DB lookup, never cookie clearing.
    let remote = auth_gate_remote(&state, &req);
    let over_budget = !state.auth_fail_limit.check(&remote);
    let token = extract_jwt_from_request(&req, state.session_cookie_name()).unwrap_or_default();
    let mut auth_failed = false;
    if !token.is_empty() {
        if over_budget {
            // A signed but stale token may only disconnect its own generation.
            // Debug sessions and DERP nodes have no such generation check.
            match state.jwt.validate(&token) {
                Ok(claims) => {
                    let n = state.hub.disconnect_browsers_for_user_auth_version(
                        &claims.user_id,
                        claims.auth_version,
                    );
                    if n > 0 {
                        tracing::info!(
                            user_id = %claims.user_id,
                            auth_version = claims.auth_version,
                            browsers_kicked = n,
                            "logout under auth-fail budget: same-generation channels revoked from claims"
                        );
                    }
                }
                Err(_) => auth_failed = true,
            }
        } else if let Some(auth_user) = authenticate_jwt(&state, &token).await {
            // Bump auth_version on logout so any in-flight `/auth/status` or
            // `/api/v1/auth/renew` response carrying a renewed Set-Cookie or
            // Bearer JWT from the previous generation is dead on arrival.
            if let Err(e) = state.store.revoke_user_sessions(&auth_user.user_id).await {
                tracing::warn!(user_id = %auth_user.user_id, error = %e, "logout: auth_version bump failed");
            }
            let n = state.hub.disconnect_browsers_for_user(&auth_user.user_id);
            state.derp_hub.revoke_user_nodes(&auth_user.user_id);
            let debug_n = state
                .remote_debug
                .remove_sessions_for_user(&auth_user.user_id);
            if n > 0 {
                tracing::info!(
                    user_id = %auth_user.user_id,
                    browsers_kicked = n,
                    "logout: browser WS revoked"
                );
            }
            if debug_n > 0 {
                tracing::info!(
                    user_id = %auth_user.user_id,
                    remote_debug_sessions_removed = debug_n,
                    "logout: remote-debug sessions revoked"
                );
            }
        } else {
            auth_failed = true;
        }
    }

    if auth_failed {
        state.auth_fail_limit.allow(&remote);
    }

    // HTTPS upgrades can leave the former unprefixed cookie in the browser.
    let clear_jwt = crate::cookie::clear_session_cookies(
        state.config.https_frontend,
        &state.config.url_prefix,
    );
    let clear_trust = crate::cookie::CookieBuilder {
        name: "trust_token",
        value: "",
        http_only: true,
        secure: false,
        same_site: crate::cookie::SameSite::Strict,
        max_age_secs: Some(0),
    }
    .build(&state.config.url_prefix);
    let mut response = Response::builder().status(StatusCode::OK);
    for cookie in clear_jwt {
        response = response.header("set-cookie", cookie);
    }
    response
        .header("set-cookie", clear_trust)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"ok":true}"#))
        .unwrap()
}

async fn handle_auth_status(State(state): State<Arc<AppState>>, req: Request) -> Response {
    // #239 R9 (review round 2): status polls hit the DB user lookup like
    // every other authenticated route — so they authenticate through the
    // very same `authenticate_request` (issue #16 W1-04), which keeps a
    // revoked token from paying per-request DB work here without letting
    // credential-less polls lock the IP.
    let remote = auth_gate_remote(&state, &req);
    let from_cookie = jwt_comes_from_cookie(&req, state.session_cookie_name());
    let token = extract_jwt_from_request(&req, state.session_cookie_name());
    match authenticate_request_with_claims(&state, &remote, token).await {
        Ok((u, claims)) => {
            // Sliding JWT renewal for HttpOnly cookie sessions is safe across
            // all client versions because Set-Cookie never enters JSON bodies.
            // Bearer JWT renewal uses dedicated `POST /api/v1/auth/renew` so
            // older omtn <= 5.3.0 (which forwards `/auth/status` JSON verbatim
            // to WebView JS) can never leak secondary-profile bearer tokens.
            let body = serde_json::json!({
                "user_id": u.user_id,
                "username": u.username,
                "role": u.role,
            });
            let mut resp = (StatusCode::OK, Json(body)).into_response();
            if from_cookie {
                let now = chrono::Utc::now().timestamp().max(0) as usize;
                let remaining = claims.exp.saturating_sub(now);
                let half_ttl = (state.jwt.ttl.as_secs() / 2) as usize;
                if remaining < half_ttl {
                    if let Ok(fresh) = state
                        .jwt
                        .issue(&u.user_id, &u.username, &u.role, claims.auth_version)
                    {
                        let cookie = crate::cookie::session_cookie(
                            &fresh,
                            state.config.https_frontend,
                            &state.config.url_prefix,
                            state.jwt.ttl.as_secs() as i64,
                        );
                        if let Ok(val) = axum::http::HeaderValue::from_str(&cookie) {
                            resp.headers_mut().append(axum::http::header::SET_COOKIE, val);
                        }
                    }
                }
            }
            resp
        }
        Err(response) => response,
    }
}

/// Dedicated sliding JWT renewal endpoint (`POST /api/v1/auth/renew`, v5.4.0).
/// Kept outside legacy `omtn <= 5.3.0`'s workspace proxy allowlist so upgrading
/// `omts` before `omtn` can never expose renewed secondary-profile JWTs to
/// WebView JavaScript. Cookie clients receive `Set-Cookie` only (no JSON token).
async fn handle_auth_renew(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let remote = auth_gate_remote(&state, &req);
    let from_cookie = jwt_comes_from_cookie(&req, state.session_cookie_name());
    let token = extract_jwt_from_request(&req, state.session_cookie_name());
    match authenticate_request_with_claims(&state, &remote, token).await {
        Ok((u, claims)) => {
            let now = chrono::Utc::now().timestamp().max(0) as usize;
            let remaining = claims.exp.saturating_sub(now);
            let half_ttl = (state.jwt.ttl.as_secs() / 2) as usize;
            let refreshed = if remaining < half_ttl {
                state
                    .jwt
                    .issue(&u.user_id, &u.username, &u.role, claims.auth_version)
                    .ok()
            } else {
                None
            };
            let mut body = serde_json::json!({
                "renewed": refreshed.is_some(),
                "user_id": u.user_id,
            });
            if !from_cookie {
                if let Some(ref fresh) = refreshed {
                    body["token"] = serde_json::json!(fresh);
                }
            }
            let mut resp = (StatusCode::OK, Json(body)).into_response();
            if from_cookie {
                if let Some(fresh) = refreshed {
                    let cookie = crate::cookie::session_cookie(
                        &fresh,
                        state.config.https_frontend,
                        &state.config.url_prefix,
                        state.jwt.ttl.as_secs() as i64,
                    );
                    if let Ok(val) = axum::http::HeaderValue::from_str(&cookie) {
                        resp.headers_mut().append(axum::http::header::SET_COOKIE, val);
                    }
                }
            }
            resp
        }
        Err(response) => response,
    }
}

// Router

pub fn create_router(state: Arc<AppState>) -> Router {
    // Public routes (no auth).
    //
    // Code-serving routes (`/dl/*`, `/terminal`, `/admin`,
    // `/settings/trusted-devices`, `/install.sh` and friends) were removed
    // in the deployment refactor; nginx serves those now (see
    // `docs/deploy/build-and-deploy.md`). omts is a pure API + WebSocket server.
    let public_routes = Router::new()
        .route("/api/v1/version", get(handler_admin::handle_version))
        .route("/health/live", get(handle_health_live))
        // Multi-node (#197 §6): zero-dependency liveness — no DB check; a
        // dead DB is the deployment's failure, not one node's.
        .route("/healthz", get(handler_nodes::handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route("/derp", get(crate::handler_derp::handle_derp_upgrade))
        .route("/derp/probe", get(crate::handler_derp::handle_derp_probe));

    // New JSON OAuth routes (always-on, no legacy flag dependency). Public
    // (no auth) but rate-limited per IP — see oauth_public_rate_limit_middleware.
    let oauth_json_routes = Router::new()
        .route(
            "/api/v1/auth/oauth/init",
            post(crate::handler_oauth_json::handle_oauth_init),
        )
        .route(
            "/api/v1/auth/oauth/exchange",
            post(crate::handler_oauth_json::handle_oauth_exchange),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            oauth_public_rate_limit_middleware,
        ));

    // Poll has its own, much larger bucket: a waiting shell hits it every
    // ~1.5 s for up to minutes, so sharing the init/exchange bucket would
    // 429 the flow (and every other OAuth login from the same IP) mid-signin.
    let oauth_poll_routes = Router::new()
        .route(
            "/api/v1/auth/oauth/poll",
            post(crate::handler_oauth_json::handle_oauth_poll),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            oauth_poll_rate_limit_middleware,
        ));

    // Password auth routes. Login/TOTP/provider discovery must stay reachable
    // even when the generic read bucket is drained because they already have
    // tighter auth-specific controls (credential validation, login_limit, and
    // ip_login_limit). Returning a generic 429 here breaks both password and
    // OAuth login on shared/public exit IPs.
    let password_auth_rate_limited = Router::new()
        .route("/auth/register", post(handler_auth::handle_register))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            read_rate_limit_middleware,
        ));

    let password_auth_routes = Router::new()
        .route("/auth/login", post(handler_auth::handle_login))
        .route("/auth/totp-verify", post(handler_auth::handle_totp_verify))
        .merge(password_auth_rate_limited)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            password_login_policy,
        ));

    // The legacy HTML OAuth redirect flow (still used by older omta builds)
    // shares the same per-IP public-OAuth bucket as the JSON init/exchange
    // endpoints: every route here is reachable without credentials and drives
    // provider redirects / link-state writes.
    let legacy_oauth_routes = Router::new()
        .route("/login", get(handle_login))
        .route("/auth/callback", get(handle_auth_callback))
        .route(
            "/login/oauth/{provider_id}",
            get(handler_auth::handle_oauth_login),
        )
        .route(
            "/auth/oauth/callback/{provider_id}",
            get(handler_auth::handle_oauth_callback),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            oauth_public_rate_limit_middleware,
        ));

    // Auth status, sliding renewal, and logout (no middleware - they check cookies/tokens themselves)
    let auth_routes = Router::new()
        .route("/auth/status", get(handle_auth_status))
        .route("/api/v1/auth/renew", post(handle_auth_renew))
        .route("/auth/logout", post(handle_auth_logout));

    // Bootstrap token routes are public, but every path validates a
    // high-entropy one-shot bearer token inside the handler. They must reach
    // token validation even when a browser/proxy peer has exhausted the
    // generic read bucket; otherwise install-v3.sh can fail before consuming
    // the token with a misleading 429. They do get their own generous
    // dedicated limiter (60/min/IP) — see bootstrap_token_limit.
    let bootstrap_token_routes = Router::new()
        .route(
            "/api/v1/devices/register",
            post(handler_devices::handle_register),
        )
        .route(
            "/api/v1/devices/setup-token/{token}",
            get(handler_devices::handle_get_setup_token),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            bootstrap_token_rate_limit_middleware,
        ));

    // Device token auth routes
    let device_routes = Router::new()
        .route(
            "/api/v1/devices/self",
            delete(handler_devices::handle_self_delete_device),
        )
        .route(
            "/api/v1/devices/self/apply-fp",
            post(handler_devices::handle_apply_fp_change),
        )
        .route("/api/v1/devices/self/catalog-handoff", post(handler_devices::handle_catalog_handoff))
        .route("/api/v1/devices/self/derp-config", get(crate::handler_derp::handle_get_derp_config))
        .route(
            "/api/v1/devices/self/derp-register",
            post(crate::handler_derp::handle_device_register_derp_node),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::auth::device_token_middleware,
        ));

    // JWT auth routes (browser)
    let jwt_routes = Router::new()
        // omtn peer transfer (issue #19): deployment root, cert issuance,
        // device unregistration. Data never transits these routes.
        .route(
            "/api/v1/peers/attestation-key",
            get(handler_peers::handle_attestation_key),
        )
        .route(
            "/api/v1/peers/challenge",
            post(handler_peers::handle_challenge),
        )
        .route("/api/v1/peers/cert", post(handler_peers::handle_cert))
        .route(
            "/api/v1/peers/{peer_id}/addresses",
            get(handler_peers::handle_get_address_lease)
                .put(handler_peers::handle_publish_address_lease)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/v1/peers/{peer_id}",
            delete(handler_peers::handle_unregister),
        )
        .route("/api/v1/devices", get(handler_devices::handle_list_devices))
        .route("/api/v1/devices/direct", post(handler_devices::handle_add_direct_device))
        .route("/api/v1/devices/direct/{id}",
            get(handler_devices::handle_get_direct_device)
                .put(handler_devices::handle_update_direct_device)
                .delete(handler_devices::handle_delete_direct_device))
        .route(
            "/api/v1/devices/create",
            post(handler_devices::handle_create_pending_device),
        )
        .route(
            "/api/v1/devices/reg-token",
            post(handler_devices::handle_create_reg_token),
        )
        .route(
            "/api/v1/devices/setup-token",
            post(handler_devices::handle_create_setup_token),
        )
        .route(
            "/api/v1/devices/setup-token/{setup_id}/status",
            get(handler_devices::handle_get_setup_status),
        )
        .route(
            "/api/v1/user/devices/{id}/revoke",
            put(handler_devices::handle_user_revoke_device),
        )
        .route(
            // Sprint 2 B4: user-scoped signed device rename. Relays a
            // TypeDeviceRenameRequest over the device WS, waits for a
            // TypeDeviceRenameAck, and persists the signed entry via the
            // signed_meta pipeline. B6 removed the old unsigned admin PUT.
            "/api/v1/user/devices/{id}/rename",
            post(handler_devices::handle_device_rename_signed),
        )
        .route(
            "/api/v1/user/devices/{id}/authorize-pubkey",
            post(handler_devices::handle_authorize_pubkey_signed),
        )
        .route(
            "/api/v1/user/devices/{id}/resume",
            put(handler_devices::handle_user_resume_device),
        )
        .route(
            "/api/v1/user/devices/{id}",
            delete(handler_devices::handle_user_delete_device),
        )
        .route(
            "/api/v1/devices/self/trust-event",
            post(handler_devices::handle_trust_event),
        )
        .route(
            "/api/v1/p2p/derp-config",
            get(crate::handler_derp::handle_get_derp_config),
        )
        .route(
            "/api/v1/p2p/derp-register",
            post(crate::handler_derp::handle_register_derp_node),
        )
        .route(
            "/api/v1/terminal/sessions",
            post(handler_terminal::handle_create_terminal_session)
                .get(handler_terminal::handle_list_terminal_sessions),
        )
        .route(
            "/api/v1/terminal/sessions/{id}",
            get(handler_terminal::handle_get_terminal_session)
                .patch(handler_terminal::handle_patch_terminal_session)
                .delete(handler_terminal::handle_delete_terminal_session),
        )
        // Signed rename path — mirrors POST /api/v1/user/devices/{id}/rename.
        // Legacy PATCH of the `name` field is rejected with 410; callers must
        // POST here so the omtc produces an Ed25519-signed SignedMetaEntry.
        .route(
            "/api/v1/terminal/sessions/{id}/rename",
            post(handler_terminal::handle_session_rename_signed),
        )
        .route(
            "/api/v1/terminal/sessions/{id}/activity-read",
            post(handler_terminal::handle_mark_terminal_session_activity_read),
        )
        .route(
            // Close-without-delete (feature train 2026-10): kill the PTY,
            // keep the row as `exited` so the last page stays loadable.
            "/api/v1/terminal/sessions/{id}/close",
            post(handler_terminal::handle_close_terminal_session),
        )
        // Multi-node (#197 §3.3): the browser's offline re-query endpoint —
        // any node answers from the shared registry.
        .route(
            "/api/v1/terminal/sessions/{id}/node",
            get(handler_nodes::handle_session_node),
        )
        .route(
            "/api/v1/terminal/clients",
            get(handler_terminal::handle_list_terminal_clients),
        )
        .route(
            "/api/v1/terminal/remote-debug",
            post(handle_create_remote_debug_session),
        )
        .route(
            "/api/v1/terminal/remote-debug/extend",
            post(handle_extend_remote_debug_session),
        )
        .route(
            "/api/v1/terminal/remote-debug/release",
            post(handle_release_remote_debug_session),
        )
        // issue #16 W2-03: the previous release's forms (relay code in the
        // path), served for one release more.
        .route(
            "/api/v1/terminal/remote-debug/{code}/extend",
            post(handle_extend_remote_debug_session_legacy),
        )
        .route(
            "/api/v1/terminal/remote-debug/{code}",
            delete(handle_release_remote_debug_session_legacy),
        )
        // User settings
        .route(
            "/api/v1/user/profile",
            get(handler_user::handle_get_profile).put(handler_user::handle_update_profile),
        )
        // #28: one-shot recovery hint claim (devices that may need
        // `omtc resume` after an inactivity recovery).
        .route(
            "/api/v1/user/recovery-hint",
            get(handler_user::handle_take_recovery_hint),
        )
        .route("/api/v1/user/prefs", get(handler_user::handle_list_prefs))
        .route(
            "/api/v1/user/prefs/{key}",
            put(handler_user::handle_put_pref),
        )
        .route(
            "/api/v1/user/password",
            put(handler_user::handle_change_password)
                // OAuth-first account sets its first password; the confirm
                // leg is a purpose-bound OAuth reauth grant (#215-3).
                .post(handler_account::handle_set_password),
        )
        .route(
            "/api/v1/user/account",
            delete(handler_account::handle_delete_account),
        )
        .route(
            "/api/v1/user/oauth/reauth-init",
            post(handler_account::handle_oauth_reauth_init),
        )
        .route(
            "/api/v1/user/logout-all",
            post(handler_user::handle_logout_all_devices),
        )
        .route(
            "/api/v1/user/totp/setup",
            post(handler_user::handle_totp_setup),
        )
        .route(
            "/api/v1/user/totp/enable",
            post(handler_user::handle_totp_enable),
        )
        .route(
            "/api/v1/user/totp",
            delete(handler_user::handle_totp_disable),
        )
        .route(
            "/api/v1/user/oauth-links",
            get(handler_user::handle_list_oauth_links),
        )
        .route(
            "/api/v1/user/oauth-links/init",
            post(crate::handler_oauth_json::handle_oauth_link_init),
        )
        .route(
            "/api/v1/user/oauth-links/claim",
            post(crate::handler_oauth_json::handle_oauth_link_claim),
        )
        .route(
            "/api/v1/user/oauth-links/{link_id}",
            delete(handler_user::handle_delete_oauth_link),
        )
        .route(
            "/api/v1/user/trusted-devices",
            get(handler_user::handle_list_trusted_devices),
        )
        .route(
            // Spec §4 Phase 2: alias for the Sprint 1 UI rename
            // ("Trusted Devices" → "Trusted User Devices"). Original path
            // stays live for at least one release cycle.
            "/api/v1/user/trusted-user-devices",
            get(handler_user::handle_list_trusted_devices),
        )
        .route(
            "/api/v1/user/trusted-devices/{id}",
            patch(handler_user::handle_rename_trusted_device)
                .delete(handler_user::handle_revoke_trusted_device),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            user_write_rate_limit_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            jwt_auth_middleware,
        ));

    // Legacy OAuth link route (JWT-authenticated, HTML-flow redirect)
    let oauth_link_route = Router::new()
        .route(
            "/settings/oauth/link/{provider_id}",
            get(handler_user::handle_initiate_oauth_link),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            jwt_auth_middleware,
        ));

    // Admin-only routes (JWT + admin guard)
    let admin_api_routes = Router::new()
        .route(
            "/api/v1/admin/users",
            get(handler_admin_users::handle_list_users)
                .post(handler_admin_users::handle_create_user),
        )
        .route(
            "/api/v1/admin/users/{id}/status",
            put(handler_admin_users::handle_update_user_status),
        )
        .route(
            "/api/v1/admin/users/{id}/role",
            put(handler_admin_users::handle_update_user_role),
        )
        .route(
            "/api/v1/admin/users/{id}/file-transfer",
            put(handler_admin_users::handle_update_user_file_relay),
        )
        .route(
            "/api/v1/admin/users/{id}/p2p-relay",
            put(handler_admin_users::handle_update_user_p2p_relay),
        )
        .route(
            "/api/v1/admin/users/{id}/inactivity-exempt",
            put(handler_admin_users::handle_update_user_inactivity_exempt),
        )
        .route(
            "/api/v1/admin/users/{id}/reset-password",
            post(handler_admin_users::handle_reset_password),
        )
        .route(
            "/api/v1/admin/users/{id}/totp",
            delete(handler_admin_users::handle_disable_user_totp),
        )
        .route(
            "/api/v1/admin/oauth-providers",
            get(handler_admin_settings::handle_list_providers)
                .post(handler_admin_settings::handle_create_provider),
        )
        .route(
            "/api/v1/admin/oauth-providers/{id}",
            put(handler_admin_settings::handle_update_provider)
                .delete(handler_admin_settings::handle_delete_provider),
        )
        .route(
            "/api/v1/admin/settings",
            get(handler_admin_settings::handle_get_settings)
                .put(handler_admin_settings::handle_update_settings),
        )
        .route(
            "/api/v1/admin/audit-log",
            get(handler_admin_settings::handle_get_audit_log),
        )
        .route(
            "/api/v1/diagnostics",
            get(handler_diagnostics::handle_diagnostics),
        )
        .route(
            "/api/v1/admin/e2e/lease",
            get(crate::handler_e2e::handle_get_e2e_lease),
        )
        .route(
            "/api/v1/admin/e2e/lease/acquire",
            post(crate::handler_e2e::handle_acquire_e2e_lease),
        )
        .route(
            "/api/v1/admin/e2e/lease/renew",
            post(crate::handler_e2e::handle_renew_e2e_lease),
        )
        .route(
            "/api/v1/admin/e2e/lease/release",
            post(crate::handler_e2e::handle_release_e2e_lease),
        )
        .route(
            "/api/v1/admin/config/{key}",
            put(handler_admin::handle_set_config),
        )
        .route(
            "/api/v1/admin/devices/{id}/revoke",
            put(handler_devices::handle_admin_revoke_device),
        )
        .route(
            "/api/v1/admin/devices/{id}/resume",
            put(handler_devices::handle_admin_resume_device),
        )
        .route(
            "/api/v1/admin/devices/{id}",
            delete(handler_devices::handle_admin_delete_device),
        )
        // Multi-node (#197 §5): registry visibility, self-drain, and the
        // two-phase single-device migrate.
        .route("/api/v1/admin/nodes", get(handler_nodes::handle_list_nodes))
        .route(
            "/api/v1/admin/nodes/self/drain",
            post(handler_nodes::handle_drain_self),
        )
        .route(
            "/api/v1/admin/devices/{id}/migrate",
            post(handler_nodes::handle_migrate_device),
        )
        .layer(middleware::from_fn(admin_guard_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            jwt_auth_middleware,
        ));

    // WebSocket routes (custom auth inside handler)
    // /ws/client is NOT rate-limited — clients reconnect with device token auth
    // and rate-limiting causes permanent 429 loops after server restarts.
    // /ws/terminal is rate-limited (browser connections).
    // /ws/remote-debug/* is an explicit, short-lived, page-authorized debug
    // channel. It must stay reachable even when normal browser reconnects
    // have exhausted the shared read bucket; otherwise the debug path cannot
    // diagnose those reconnect/render problems.
    let ws_client_routes = Router::new()
        .route("/ws/client", get(handle_ws_client))
        .route("/ws/device-relay", get(handle_ws_client));
    let ws_browser_routes = Router::new()
        .route("/ws/terminal/{session_id}", get(handle_ws_terminal))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            read_rate_limit_middleware,
        ));
    // /ws/device/{device_id} authenticates JWT first (charging garbage tokens
    // to auth_garbage_limit) and enforces its own per-user `device_ws_limit`
    // inside `handle_ws_device` so multi-client catalog polling behind one NAT
    // IP cannot exhaust the 30/min per-IP `read_limit` and block session create.
    let ws_device_routes = Router::new().route("/ws/device/{device_id}", get(handle_ws_device));
    // issue #16 W2-03: the credentials ride the subprotocol; the request-line
    // routes are the previous release's form and stay for one release.
    let ws_remote_debug_routes = Router::new()
        .route("/ws/remote-debug/page", get(handle_ws_remote_debug_page))
        .route(
            "/ws/remote-debug/operator",
            get(handle_ws_remote_debug_operator),
        )
        .route(
            "/ws/remote-debug/page/{code}",
            get(handle_ws_remote_debug_page_legacy),
        )
        .route(
            "/ws/remote-debug/operator/{code}",
            get(handle_ws_remote_debug_operator_legacy),
        );

    // Always-on routes: API, new JSON OAuth, WS
    let mut router = Router::new()
        .merge(public_routes)
        .merge(password_auth_routes)
        .route("/auth/providers", get(handler_auth::handle_list_providers))
        .merge(auth_routes)
        .merge(bootstrap_token_routes)
        .merge(device_routes)
        .merge(jwt_routes)
        .merge(admin_api_routes)
        .merge(ws_client_routes)
        .merge(ws_browser_routes)
        .merge(ws_device_routes)
        .merge(ws_remote_debug_routes)
        .merge(oauth_json_routes)
        .merge(oauth_poll_routes);

    if !state.config.test_token.is_empty() {
        router = router.route("/auth/test", get(handle_test_auth));
    }

    // Legacy HTML OAuth redirect + link routes: gated on `config.legacy_web_ui`.
    // Static HTML pages (/terminal, /admin, /settings/trusted-devices, /)
    // and binary / install-script routes were ripped in the deployment
    // refactor (PR 2) — nginx serves those now.
    if state.config.legacy_web_ui {
        // Legacy OAuth login redirect routes (HTML flow)
        router = router.merge(legacy_oauth_routes);

        // Legacy OAuth link redirect route (JWT-authenticated)
        router = router.merge(oauth_link_route);
    }

    // CORS is handled by the fronting nginx (same-origin policy per env).
    // omts does NOT emit any Access-Control-* headers — if it did, they would
    // stack with nginx's origin-bound headers and browsers could see a
    // duplicate/wildcard `*`, undoing the same-origin guarantee.
    // See (archived specs, see git history) §11.2H.

    router
        // Explicit 404 fallback. Without this, unknown paths fall into the
        // merged sub-router layers (notably JWT middleware) and return 401
        // — misleading for ops and bad for the nginx reverse-proxy contract.
        // After the PR 2 code-serving rip, every unmatched path MUST be a
        // clean 404 so nginx can serve static content for them.
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

fn apply_ws_limits(
    ws: axum::extract::WebSocketUpgrade,
    config: &ServerConfig,
) -> axum::extract::WebSocketUpgrade {
    ws.max_frame_size(config.ws_max_frame_size)
        .max_message_size(config.ws_max_message_size)
}

// Health check

async fn handle_health_live() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status": "ok"})))
}

async fn handle_metrics(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if !crate::net::ip_in_allowlist(
        &headers,
        &peer,
        state.trust_proxy,
        &state.metrics_allow_cidrs,
    ) {
        return (
            StatusCode::FORBIDDEN,
            [(
                axum::http::header::CONTENT_TYPE,
                "application/json; charset=utf-8",
            )],
            serde_json::json!({"error": "metrics_forbidden"}).to_string(),
        );
    }
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        metrics::render(),
    )
}

// WebSocket route handlers

/// `/ws/client` 握手 query 里 pid 的长度上限（issue #16 W2-04）。
const WS_CLIENT_PID_MAX_LEN: usize = 64;
/// version / os / protocol 的长度上限。它们只用于展示和入库（库里两列是
/// VARCHAR(128)，真实值如 `4.1.54`、`linux`），64 字符留足余量。
const WS_CLIENT_FIELD_MAX_LEN: usize = 64;

/// 校验 `/ws/client` 握手的 query，返回 `(pid, version, os, protocol)`；`Err`
/// 是 400 响应的简短文案。
///
/// 这四个值以前不验长度和字符就进日志（`omtc connected: …`）、数据库
/// （devices.client_version / client_os）和 hub 路由表的键
/// （`clients[device_id][pid]`），带换行的 pid 能伪造日志行。真实 omtc 发的是
/// `pid=<进程号>&version=<版本>&os=<windows|darwin|linux>&protocol=<协议版本>`
/// （omtc-lib 构造 WS URL 的地方）。
///
/// - `pid`：不传时沿用 `default`；传了就必须匹配 `^[A-Za-z0-9_.-]{1,64}$`，
///   否则回 400。它是路由键，不做改写——改写会让两条连接撞成一个键。
/// - `version` / `os` / `protocol`：去掉控制字符（含换行、制表、ESC），截到
///   64 字符。
fn parse_ws_client_handshake_params(
    params: &HashMap<String, String>,
) -> Result<(String, String, String, String), &'static str> {
    let client_key = match params.get("pid") {
        None => "default".to_string(),
        Some(pid) => {
            let well_formed = !pid.is_empty()
                && pid.len() <= WS_CLIENT_PID_MAX_LEN
                && pid
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
            if !well_formed {
                return Err("invalid pid");
            }
            pid.clone()
        }
    };
    let display = |key: &str| {
        params
            .get(key)
            .map(|v| ws_client_display_field(v))
            .unwrap_or_default()
    };
    Ok((client_key, display("version"), display("os"), display("protocol")))
}

fn ws_client_display_field(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(WS_CLIENT_FIELD_MAX_LEN)
        .collect()
}

async fn handle_ws_client(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
    req: Request,
) -> Response {
    // Origin gate (issue #184 N12): missing Origin (omtc, tooling) passes;
    // a present but unrecognized Origin is a CSWSH probe — reject it before
    // any credential check.
    if ws_origin_rejected(&state, &headers).await {
        return ws_origin_forbidden_response();
    }

    // Device tokens must travel in Sec-WebSocket-Protocol, not URL query logs.
    let token = extract_ws_device_token(&headers).unwrap_or_default();

    if token.is_empty() {
        return (StatusCode::UNAUTHORIZED, "missing device token").into_response();
    }

    let device = match auth::authenticate_device(&state, &token, auth::DeviceRequest::WebSocket).await {
        Ok(device) => device,
        Err(response) => return response,
    };

    let device_id = device.id.clone();
    // issue #16 W2-04: pid / version / os / protocol 会进日志、数据库和 hub 路由表，
    // 先校验（规则见 parse_ws_client_handshake_params）。
    let (client_key, client_version, client_os, protocol_version) =
        match parse_ws_client_handshake_params(&params) {
            Ok(v) => v,
            Err(reason) => return (StatusCode::BAD_REQUEST, reason).into_response(),
        };
    let takeover = params.get("takeover").is_some_and(|v| v == "true");
    // Display-only field (used for logging + hub.remote_addr shown in UI).
    // Switch from "IP:port" to bare IP, and honor X-Real-IP when omts runs
    // behind a trusted reverse proxy. Rate-limit sites still use the raw TCP
    // peer — see `net::display_ip` docs.
    let peer_opt = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0);
    let remote_addr = match peer_opt {
        Some(peer) => crate::net::display_ip(&headers, &peer, state.trust_proxy),
        None => "unknown".to_string(),
    };

    // Subprotocol negotiation (issue #182): clients offer a sentinel "omt"
    // alongside their credential so the 101 response can settle on the
    // sentinel instead of echoing the long-lived device token / JWT back in
    // `Sec-WebSocket-Protocol` (where any response-logging middlebox would
    // capture it). axum picks the FIRST server-listed protocol the client
    // also offered, so listing the sentinel first keeps legacy clients —
    // which never offer it — on the exact previous echo behavior.
    let info = crate::ws_relay::ClientInfo {
        device_id,
        client_key,
        remote_addr,
        client_version,
        client_os,
        protocol_version,
    };
    if req.uri().path().ends_with("/ws/device-relay") {
        let protocol = crate::device_relay::PROTOCOL;
        if !offers_ws_protocol(&headers, protocol) {
            return (StatusCode::BAD_REQUEST, "missing device relay protocol").into_response();
        }
        let ws = apply_ws_limits(ws.protocols([protocol]), &state.config);
        return match params.get("ticket") {
            None => ws.on_upgrade(move |socket| async move {
                let registration = crate::device_relay::Registration {
                    node_id: state.node_id,
                    remote_addr: &info.remote_addr,
                    client_version: &info.client_version,
                    client_os: &info.client_os,
                };
                state.hub.device_relay.register(&state.store, device, registration, socket).await;
            }),
            Some(ticket) => {
                let Ok(ticket) = uuid::Uuid::parse_str(ticket) else {
                    return (StatusCode::BAD_REQUEST, "invalid relay ticket").into_response();
                };
                let Some(control) = state.hub.device_relay.control(&info.device_id)
                    .filter(|control| control.has_ticket(ticket))
                else {
                    return (StatusCode::NOT_FOUND, "relay ticket not found").into_response();
                };
                ws.on_upgrade(move |socket| async move { control.attach(ticket, socket) })
            }
        };
    }

    match state.store.device_catalog_on_device(&device.user_id, &device.id).await {
        Ok(false) => {}
        Ok(true) => return (StatusCode::CONFLICT, "device_catalog_migrated").into_response(),
        Err(omts_storage::StorageError::NotFound) => {
            return (StatusCode::UNAUTHORIZED, "invalid device token").into_response();
        }
        Err(error) => {
            tracing::error!(%error, "device ws handshake: catalog lookup failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "storage unavailable").into_response();
        }
    }

    let ws = if let Some(proto) = headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
    {
        let mut offered = proto
            .split(',')
            .map(|s| s.trim().to_string())
            .collect::<Vec<_>>();
        offered.insert(0, WS_PROTOCOL_SENTINEL.to_string());
        ws.protocols(offered)
    } else {
        ws
    };

    apply_ws_limits(ws, &state.config)
        .on_upgrade(move |socket| crate::ws_relay::handle_client_ws(state.relay_context(), socket, info, takeover))
}

fn offers_ws_protocol(headers: &axum::http::HeaderMap, protocol: &str) -> bool {
    headers.get_all("sec-websocket-protocol").iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim() == protocol)
}

async fn handle_ws_device(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    axum::extract::Path(device_id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    if ws_origin_rejected(&state, req.headers()).await {
        return ws_origin_forbidden_response();
    }
    let remote = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| crate::net::rate_limit_ip(req.headers(), &ci.0, state.trust_proxy))
        .unwrap_or_else(|| "unknown".to_string());
    let token = extract_jwt_from_request(&req, state.session_cookie_name()).unwrap_or_default();
    let user = match authenticate_request(
        &state,
        &remote,
        (!token.is_empty()).then_some(token.clone()),
    )
    .await
    {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let rate_key = format!("device-ws:{}", user.user_id);
    if !state.device_ws_limit.allow(&rate_key) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }
    if !state.store.get_device_by_id(&user.user_id, &device_id).await
        .is_ok_and(|device| device.status == "active")
    {
        return (StatusCode::NOT_FOUND, "device not found").into_response();
    }
    let Some(control) = state.hub.device_relay.control(&device_id) else {
        if let Some(resp) = state.wrong_node_response(&device_id).await {
            return resp.into_response();
        }
        return (StatusCode::NOT_FOUND, "device relay offline").into_response();
    };
    let ws = if offers_ws_protocol(req.headers(), WS_PROTOCOL_SENTINEL) {
        ws.protocols([WS_PROTOCOL_SENTINEL])
    } else if extract_ws_jwt(req.headers()).is_some() {
        return (StatusCode::BAD_REQUEST, "missing WebSocket protocol").into_response();
    } else {
        ws
    };
    apply_ws_limits(ws, &state.config).on_upgrade(move |viewer| async move {
        let revoked = async {
            while authenticate_jwt(&state, &token).await.is_some() {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            }
        };
        control.forward(viewer, revoked).await;
    })
}

#[cfg(test)]
mod ws_client_handshake_tests {
    use super::{parse_ws_client_handshake_params, WS_CLIENT_FIELD_MAX_LEN};
    use crate::test_utils::{create_user_and_cookie, test_server, TestServer};
    use omt_common::models::Device;
    use std::collections::HashMap;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::handshake::client::generate_key;
    use tokio_tungstenite::tungstenite::http::Request;

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn ok(pairs: &[(&str, &str)]) -> (String, String, String, String) {
        parse_ws_client_handshake_params(&params(pairs)).expect("params should pass")
    }

    #[test]
    fn real_omtc_handshake_passes_through_unchanged() {
        assert_eq!(
            ok(&[
                ("pid", "4194303"),
                ("version", "4.1.54"),
                ("os", "linux"),
                ("protocol", "3.31.0"),
                ("takeover", "true"),
            ]),
            (
                "4194303".to_string(),
                "4.1.54".to_string(),
                "linux".to_string(),
                "3.31.0".to_string()
            )
        );
        // 规则不要求纯数字：下划线 / 点 / 横线也放行，测试工具自报的 pid 不受影响。
        assert_eq!(ok(&[("pid", "a_B.c-d")]).0, "a_B.c-d");
    }

    #[test]
    fn missing_pid_keeps_the_default_route_key() {
        assert_eq!(ok(&[]).0, "default");
        assert_eq!(ok(&[("pid", "1"), ("version", "1.0.0")]).1, "1.0.0");
        assert_eq!(ok(&[("pid", "1")]).2, "");
        assert_eq!(ok(&[("pid", "1")]).3, "");
    }

    #[test]
    fn pid_with_control_or_foreign_characters_is_rejected() {
        for pid in [
            "b2x\nFAKE-LOG-LINE\tx",
            "",
            "a b",
            "a/b",
            "a?b",
            "a#b",
            "a%20b\u{0}c",
            "中文",
            "x\u{7f}y",
        ] {
            assert_eq!(
                parse_ws_client_handshake_params(&params(&[("pid", pid)])).unwrap_err(),
                "invalid pid",
                "{pid:?}"
            );
        }
    }

    #[test]
    fn overlong_pid_is_rejected() {
        assert!(parse_ws_client_handshake_params(&params(&[("pid", &"a".repeat(64))])).is_ok());
        assert_eq!(
            parse_ws_client_handshake_params(&params(&[("pid", &"a".repeat(65))])).unwrap_err(),
            "invalid pid"
        );
    }

    #[test]
    fn display_fields_lose_control_characters_and_are_truncated() {
        let (_, version, os, protocol) = ok(&[
            ("pid", "1"),
            ("version", "4.1.54\nFAKE-LOG-LINE"),
            ("os", "lin\tux\u{1b}[31m"),
            ("protocol", &"3".repeat(200)),
        ]);
        assert_eq!(version, "4.1.54FAKE-LOG-LINE");
        assert_eq!(os, "linux[31m");
        assert_eq!(protocol.chars().count(), WS_CLIENT_FIELD_MAX_LEN);
    }

    async fn seed_active_device(srv: &TestServer, device_id: &str, user_id: &str, token: &str) {
        let now = chrono::Utc::now();
        srv.state
            .store
            .create_device(&Device {
                registration_token_hash: format!("rh-{device_id}"),
                device_token_hash: crate::auth::hash_token(token),
                ..omts_storage::test_support::device(device_id, user_id, now)
            })
            .await
            .expect("create device");
    }

    type WsStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// 发起一次 `/ws/client` 握手。升级成功返回socket（调用方决定何时断开）；
    /// 被拒时返回 HTTP 状态码。
    async fn handshake(srv: &TestServer, token: &str, query: &str) -> Result<WsStream, u16> {
        match connect_async(build_handshake_request(srv, token, query)).await {
            Ok((socket, response)) => {
                assert_eq!(response.status().as_u16(), 101);
                Ok(socket)
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Err(response.status().as_u16())
            }
            Err(e) => panic!("unexpected handshake error for {query}: {e}"),
        }
    }

    /// 握手并立刻断开，返回 HTTP 状态码（升级成功是 101）。
    async fn handshake_status(srv: &TestServer, token: &str, query: &str) -> u16 {
        match handshake(srv, token, query).await {
            Ok(socket) => {
                drop(socket);
                101
            }
            Err(status) => status,
        }
    }

    fn build_handshake_request(
        srv: &TestServer,
        token: &str,
        query: &str,
    ) -> Request<()> {
        let uri = format!("ws://{}/ws/client?{query}", srv.addr);
        let request = Request::builder()
            .uri(&uri)
            .header("Host", srv.addr.to_string())
            .header(
                "Sec-WebSocket-Protocol",
                format!("omt, device-token.{token}"),
            )
            // 自带 Request 时 tungstenite 不再补这些握手头（omtc-lib 同样自己设）。
            .header("Sec-WebSocket-Key", generate_key())
            .header("Sec-WebSocket-Version", "13")
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .body(())
            .expect("build handshake request");
        request
    }

    async fn registered_client(
        srv: &TestServer,
        device_id: &str,
    ) -> crate::ws_relay::ClientInfo {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(info) = srv.state.hub.clients_for_device(device_id).pop() {
                return info;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "device {device_id} was not registered after the handshake"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn device_token_verdicts_distinguish_missing_disabled_and_unavailable() {
        use crate::inactivity::{ERR_ACCOUNT_INACTIVE, ERR_DEVICE_INACTIVE, ERROR_HEADER};
        let srv = test_server().await;
        let store = &srv.state.store;
        create_user_and_cookie(&srv, "owner", "owner", "user").await;
        seed_active_device(&srv, "active", "owner", "valid").await;
        seed_active_device(&srv, "orphan", "missing", "no-owner").await;
        seed_active_device(&srv, "revoked", "owner", "disabled-device").await;
        store.revoke_device("owner", "revoked").await.unwrap();
        let get = |token: &str| {
            srv.no_redirect_client()
                .get(format!("{}/api/v1/devices/self/derp-config", srv.url()))
                .header("X-Device-Token", token)
                .send()
        };

        assert_eq!(get("valid").await.unwrap().status().as_u16(), 200);
        store.update_user_status("owner", "disabled").await.unwrap();
        for (token, http, ws, code) in [
            ("unknown", 401, 401, None),
            ("no-owner", 403, 401, Some(ERR_ACCOUNT_INACTIVE)),
            ("disabled-device", 403, 403, Some(ERR_DEVICE_INACTIVE)),
            ("valid", 403, 403, Some(ERR_ACCOUNT_INACTIVE)),
            ("unavailable", 500, 500, None),
        ] {
            if token == "unavailable" {
                store.pool().close().await;
            }
            let response = get(token).await.unwrap();
            assert_eq!(response.status().as_u16(), http, "{token}");
            assert_eq!(
                response
                    .headers()
                    .get(ERROR_HEADER)
                    .map(|h| h.to_str().unwrap()),
                code
            );
            if let Some(code) = code {
                let body: serde_json::Value = response.json().await.unwrap();
                assert_eq!(body["error"], code);
            }
            let request = build_handshake_request(&srv, token, "pid=1");
            let Err(tokio_tungstenite::tungstenite::Error::Http(response)) =
                connect_async(request).await
            else {
                panic!("invalid credential was not rejected during handshake");
            };
            assert_eq!(response.status().as_u16(), ws, "{token}");
            let header = response
                .headers()
                .get(ERROR_HEADER)
                .map(|h| h.to_str().unwrap());
            assert_eq!(header, code.filter(|_| ws == 403));
        }
    }

    #[tokio::test]
    async fn websocket_rejects_retired_origin_grants_before_authentication() {
        let srv = test_server().await;
        let mirror = "https://mirror.example.com";
        for (grants, status) in [("", 403), (mirror, 403), ("", 403)] {
            srv.state
                .store
                .set_config("oauth_allowed_origins", grants)
                .await
                .unwrap();
            let mut request = build_handshake_request(&srv, "unknown", "pid=1");
            request
                .headers_mut()
                .insert("origin", mirror.parse().unwrap());
            let Err(tokio_tungstenite::tungstenite::Error::Http(response)) =
                connect_async(request).await
            else {
                panic!("an unknown credential must not upgrade");
            };
            assert_eq!(response.status().as_u16(), status);
        }
    }

    #[tokio::test]
    async fn handshake_with_log_forging_pid_is_refused() {
        let srv = test_server().await;
        create_user_and_cookie(&srv, "u-ws-client", "ws-client-user", "user").await;
        let token = "ws-client-handshake-token";
        seed_active_device(&srv, "dev-handshake", "u-ws-client", token).await;

        // 对照：真实 omtc 形状的握手能升级。
        assert_eq!(
            handshake_status(
                &srv,
                token,
                "pid=4194303&version=4.1.54&os=linux&protocol=3.31.0"
            )
            .await,
            101
        );
        // B2-03 的黑盒请求：pid 带换行和制表符。空 pid 同样拒绝。
        assert_eq!(
            handshake_status(&srv, token, "pid=b2x%0AFAKE-LOG-LINE%09x").await,
            400
        );
        assert_eq!(handshake_status(&srv, token, "pid=").await, 400);
    }

    #[tokio::test]
    async fn handshake_sanitize_display_fields_before_they_are_recorded() {
        let srv = test_server().await;
        create_user_and_cookie(&srv, "u-ws-sanitize", "ws-sanitize-user", "user").await;
        let token = "ws-client-sanitize-token";
        seed_active_device(&srv, "dev-sanitize", "u-ws-sanitize", token).await;

        // 握手成功后保持连接，等服务端完成注册再读 hub 里记下的元数据。
        let socket = handshake(
            &srv,
            token,
            "pid=4194303&version=4.1.54%0AFAKE-LOG-LINE&os=lin%09ux&protocol=3.31.0",
        )
        .await
        .expect("a well-formed pid must upgrade");
        let info = registered_client(&srv, "dev-sanitize").await;
        drop(socket);
        assert_eq!(info.client_key, "4194303");
        assert_eq!(info.client_version, "4.1.54FAKE-LOG-LINE");
        assert_eq!(info.client_os, "linux");
        assert_eq!(info.protocol_version, "3.31.0");
    }
}

async fn handle_ws_terminal(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    axum::extract::Path(session_id): axum::extract::Path<String>,
    req: Request,
) -> Response {
    // Origin gate (issue #184 N12): same policy as /ws/client — browser
    // upgrades carry an Origin we must serve a page from.
    if ws_origin_rejected(&state, req.headers()).await {
        return ws_origin_forbidden_response();
    }

    // JWT auth: Authorization header, cookie, or Sec-WebSocket-Protocol subprotocol.
    let token = extract_jwt_from_request(&req, state.session_cookie_name()).unwrap_or_default();

    if token.is_empty() {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let auth_user = match authenticate_jwt(&state, &token).await {
        Some(u) => u,
        None => return (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    };

    // Verify the session belongs to the authenticated user
    match state
        .store
        .get_terminal_session(&auth_user.user_id, &session_id)
        .await
    {
        Ok(ts) if ts.status != "pending_close" => {}
        Ok(_) => return (StatusCode::NOT_FOUND, "session not found").into_response(),
        Err(_) => return (StatusCode::NOT_FOUND, "session not found").into_response(),
    }

    // Subprotocol negotiation (issue #182): same sentinel-first scheme as the
    // device endpoint — see the comment there. Only negotiated when the JWT
    // actually traveled via subprotocol.
    let ws = if extract_ws_jwt(req.headers()).is_some() {
        if let Some(proto) = req
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
        {
            let mut offered = proto
                .split(',')
                .map(|s| s.trim().to_string())
                .collect::<Vec<_>>();
            offered.insert(0, WS_PROTOCOL_SENTINEL.to_string());
            ws.protocols(offered)
        } else {
            ws
        }
    } else {
        ws
    };

    let user_id = auth_user.user_id.clone();
    let role = auth_user.role.clone();
    let auth_version = auth_user.auth_version;
    apply_ws_limits(ws, &state.config).on_upgrade(move |socket| {
        crate::ws_relay::handle_browser_ws(state.relay_context(), socket, session_id, user_id, role, auth_version)
    })
}

fn remote_debug_relay_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"))
}

#[cfg(test)]
#[test]
fn remote_debug_relay_respects_explicit_disable() {
    assert!(remote_debug_relay_enabled(None));
    assert!(remote_debug_relay_enabled(Some("true")));
    for disabled in ["0", "false", " OFF "] {
        assert!(!remote_debug_relay_enabled(Some(disabled)));
    }
}

async fn handle_create_remote_debug_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<auth::AuthUser>,
) -> Response {
    if !remote_debug_relay_enabled(std::env::var("OMT_REMOTE_DEBUG_RELAY_ENABLED").ok().as_deref()) {
        return (StatusCode::FORBIDDEN, "remote debug relay disabled").into_response();
    }
    let created = match state
        .remote_debug
        .create_session_for_user(&auth_user.user_id)
    {
        Ok(created) => created,
        Err(crate::remote_debug::RemoteDebugCreateError::CapacityExceeded) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                "remote debug session limit reached",
            )
                .into_response();
        }
    };

    let auth_is_current = state
        .store
        .get_user_access(&auth_user.user_id)
        .await
        .is_ok_and(|user| user.matches_session(&auth_user.role, auth_user.auth_version));
    if !auth_is_current {
        state.remote_debug.remove_session(&created.code);
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    // Multi-node (#197 §7): the response carries the node id; the DISPLAYED
    // code gets the `@n<id>` tag (omta composes it) — the raw code stays
    // the credential for every API/WS route.
    let mut created = created;
    created.node_id = state.node_id;
    (StatusCode::CREATED, axum::Json(created)).into_response()
}

/// Extended (or released) with the credentials in the body — the request
/// line never carries them (issue #16 W2-03).
fn remote_debug_extend_response(state: &AppState, code: &str, page_token: &str) -> Response {
    match state
        .remote_debug
        .extend_session(code, page_token, Duration::from_secs(600))
    {
        Ok(ttl) => (
            StatusCode::OK,
            axum::Json(RemoteDebugExtendResponse {
                ttl_seconds: ttl.as_secs(),
            }),
        )
            .into_response(),
        Err(crate::remote_debug::RemoteDebugAttachError::InvalidPageToken) => {
            (StatusCode::FORBIDDEN, "invalid page token").into_response()
        }
        Err(crate::remote_debug::RemoteDebugAttachError::NotFound)
        | Err(crate::remote_debug::RemoteDebugAttachError::Expired) => {
            (StatusCode::NOT_FOUND, "remote debug session not found").into_response()
        }
        Err(crate::remote_debug::RemoteDebugAttachError::AlreadyAttached) => {
            (StatusCode::CONFLICT, "remote debug session conflict").into_response()
        }
        Err(crate::remote_debug::RemoteDebugAttachError::RateLimited) => {
            // extend_session does not consult the per-IP rate limiter, so this
            // arm is unreachable today. Keep an explicit branch so adding the
            // gate to extend_session in the future cannot regress to a 500.
            (StatusCode::TOO_MANY_REQUESTS, "remote debug rate limited").into_response()
        }
    }
}

/// Page-side stop/failure path: free the relay session (and its per-user
/// quota slot) immediately instead of waiting out the TTL. Idempotent —
/// releasing an already-gone code succeeds so the page never has to care
/// whether the session expired first.
fn remote_debug_release_response(state: &AppState, code: &str, page_token: &str) -> Response {
    match state.remote_debug.release_session(code, page_token) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(crate::remote_debug::RemoteDebugAttachError::InvalidPageToken) => {
            (StatusCode::FORBIDDEN, "invalid page token").into_response()
        }
        Err(_) => {
            // release_session only returns InvalidPageToken today; keep an
            // explicit non-500 fallback so a future error variant cannot
            // regress to an unhandled rejection.
            (StatusCode::NOT_FOUND, "remote debug session not found").into_response()
        }
    }
}

async fn handle_extend_remote_debug_session(
    State(state): State<Arc<AppState>>,
    Extension(_auth_user): Extension<auth::AuthUser>,
    Json(req): Json<RemoteDebugCredentialsRequest>,
) -> Response {
    remote_debug_extend_response(&state, &req.code, &req.page_token)
}

async fn handle_release_remote_debug_session(
    State(state): State<Arc<AppState>>,
    Extension(_auth_user): Extension<auth::AuthUser>,
    Json(req): Json<RemoteDebugCredentialsRequest>,
) -> Response {
    remote_debug_release_response(&state, &req.code, &req.page_token)
}

/// The previous release's form: the relay code in the path. Served for one
/// release more (pages cached from it), then removed together with the
/// request-line WebSocket routes below.
async fn handle_extend_remote_debug_session_legacy(
    State(state): State<Arc<AppState>>,
    Extension(_auth_user): Extension<auth::AuthUser>,
    axum::extract::Path(code): axum::extract::Path<String>,
    Json(req): Json<RemoteDebugExtendRequest>,
) -> Response {
    tracing::warn!(
        "remote debug extend took the relay code from the request line (the previous release's form, removed in the next one)"
    );
    remote_debug_extend_response(&state, &code, &req.page_token)
}

async fn handle_release_remote_debug_session_legacy(
    State(state): State<Arc<AppState>>,
    Extension(_auth_user): Extension<auth::AuthUser>,
    axum::extract::Path(code): axum::extract::Path<String>,
    Json(req): Json<RemoteDebugReleaseRequest>,
) -> Response {
    tracing::warn!(
        "remote debug release took the relay code from the request line (the previous release's form, removed in the next one)"
    );
    remote_debug_release_response(&state, &code, &req.page_token)
}

/// The page's WebSocket: code and page token from the subprotocol (issue
/// #16 W2-03 — they used to be in the request line, where access logs keep
/// them).
async fn handle_ws_remote_debug_page(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    headers: axum::http::HeaderMap,
) -> Response {
    // Origin gate (issue #184 N12): debug pages run in the operator's
    // browser on an origin we serve — anything else is a hijack probe.
    if ws_origin_rejected(&state, &headers).await {
        return ws_origin_forbidden_response();
    }
    let (code, page_token) = match rd_page_credentials(&headers) {
        Ok(credentials) => credentials,
        Err(reason) => return rd_credentials_response(reason),
    };
    remote_debug_page_upgrade(state, ws, &headers, code, page_token, true)
}

fn remote_debug_page_upgrade(
    state: Arc<AppState>,
    ws: axum::extract::WebSocketUpgrade,
    headers: &axum::http::HeaderMap,
    code: String,
    page_token: String,
    sentinel_required: bool,
) -> Response {
    let ws = match remote_debug_upgrade(ws, headers, sentinel_required) {
        Ok(Some(ws)) => ws,
        Ok(None) => return rd_no_sentinel_response(),
        Err(reason) => return rd_credentials_response(reason),
    };
    apply_ws_limits(ws, &state.config).on_upgrade(move |socket| {
        crate::remote_debug::handle_debug_page_ws(
            state.remote_debug.clone(),
            socket,
            code,
            page_token,
        )
    })
}

/// The previous release's form: code in the path, page token in the query.
async fn handle_ws_remote_debug_page_legacy(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    axum::extract::Path(code): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> Response {
    // Origin gate (issue #184 N12): debug pages run in the operator's
    // browser on an origin we serve — anything else is a hijack probe.
    if ws_origin_rejected(&state, &headers).await {
        return ws_origin_forbidden_response();
    }
    let page_token = params.get("page_token").cloned().unwrap_or_default();
    if page_token.is_empty() {
        return (StatusCode::UNAUTHORIZED, "missing page token").into_response();
    }
    tracing::warn!(
        "remote debug page credentials arrived in the request line (the previous release's form, removed in the next one)"
    );
    // A subprotocol entry beside them, when offered, must say the same
    // thing: the two forms never get to disagree.
    let entries = match ws_subprotocol_entries(&headers) {
        Ok(entries) => entries,
        Err(reason) => return rd_credentials_response(reason),
    };
    if entries.iter().any(|entry| entry.starts_with(RD_PAGE_PROTO)) {
        match rd_page_credentials(&headers) {
            Ok((sub_code, sub_token)) if sub_code == code && sub_token == page_token => {}
            _ => return rd_credentials_response("remote debug credentials disagree"),
        }
    }
    remote_debug_page_upgrade(state, ws, &headers, code, page_token, false)
}

/// The operator's WebSocket: the relay code from the subprotocol.
async fn handle_ws_remote_debug_operator(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Response {
    let peer_ip = crate::net::rate_limit_ip(&headers, &peer, state.trust_proxy);
    // Origin gate (issue #184 N12): the operator console is served from the
    // deployment origin; reject foreign browser origins.
    if ws_origin_rejected(&state, &headers).await {
        return ws_origin_forbidden_response();
    }
    let code = match rd_operator_credentials(&headers) {
        Ok(code) => code,
        Err(reason) => return rd_credentials_response(reason),
    };
    let ws = match remote_debug_upgrade(ws, &headers, true) {
        Ok(Some(ws)) => ws,
        Ok(None) => return rd_no_sentinel_response(),
        Err(reason) => return rd_credentials_response(reason),
    };
    apply_ws_limits(ws, &state.config).on_upgrade(move |socket| {
        crate::remote_debug::handle_debug_operator_ws(
            state.remote_debug.clone(),
            socket,
            code,
            peer_ip,
        )
    })
}

/// The previous release's form: the relay code in the path.
async fn handle_ws_remote_debug_operator_legacy(
    State(state): State<Arc<AppState>>,
    ws: axum::extract::WebSocketUpgrade,
    axum::extract::Path(code): axum::extract::Path<String>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Response {
    let peer_ip = crate::net::rate_limit_ip(&headers, &peer, state.trust_proxy);
    // Origin gate (issue #184 N12): the operator console is served from the
    // deployment origin; reject foreign browser origins.
    if ws_origin_rejected(&state, &headers).await {
        return ws_origin_forbidden_response();
    }
    tracing::warn!(
        "remote debug operator credentials arrived in the request line (the previous release's form, removed in the next one)"
    );
    let entries = match ws_subprotocol_entries(&headers) {
        Ok(entries) => entries,
        Err(reason) => return rd_credentials_response(reason),
    };
    if entries.iter().any(|entry| entry.starts_with(RD_OPERATOR_PROTO)) {
        match rd_operator_credentials(&headers) {
            Ok(sub_code) if sub_code == code => {}
            _ => return rd_credentials_response("remote debug credentials disagree"),
        }
    }
    let ws = match remote_debug_upgrade(ws, &headers, false) {
        Ok(Some(ws)) => ws,
        Ok(None) => return rd_no_sentinel_response(),
        Err(reason) => return rd_credentials_response(reason),
    };
    apply_ws_limits(ws, &state.config).on_upgrade(move |socket| {
        crate::remote_debug::handle_debug_operator_ws(
            state.remote_debug.clone(),
            socket,
            code,
            peer_ip,
        )
    })
}

#[cfg(test)]
mod b3_logout_kick_tests {
    use crate::test_utils::{
        test_cookie, test_server, test_server_with_flags, TestServer, TestServerFlags,
    };
    use reqwest::StatusCode;
    use tokio::sync::mpsc::error::TryRecvError::{Disconnected, Empty};

    const PEER: &str = "127.0.0.1";

    async fn admin_version(srv: &TestServer) -> u64 {
        srv.state
            .store
            .get_user_by_id("test-admin")
            .await
            .unwrap()
            .auth_version
    }

    async fn logout(srv: &TestServer, cookie: Option<&str>) {
        let mut req = srv
            .no_redirect_client()
            .post(format!("{}/auth/logout", srv.url()));
        if let Some(cookie) = cookie {
            req = req.header("cookie", cookie).header("origin", srv.url());
        }
        let resp = req.send().await.expect("logout POST");
        assert_eq!(resp.status(), StatusCode::OK);
        let cookies = resp.headers().get_all("set-cookie");
        for name in ["jwt_token=;", "trust_token=;"] {
            assert!(
                cookies.iter().any(|v| {
                    let c = v.to_str().unwrap();
                    c.starts_with(name) && c.split("; ").any(|part| part == "Max-Age=0")
                }),
                "{name} must be cleared"
            );
        }
        assert_eq!(resp.json::<serde_json::Value>().await.unwrap()["ok"], true);
    }

    async fn garbage_request(srv: &TestServer, token: &str, expected: StatusCode) {
        let resp = srv
            .no_redirect_client()
            .get(format!("{}/api/v1/user/trusted-devices", srv.url()))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), expected, "{token}");
    }

    #[tokio::test]
    async fn logout_closes_registered_browser_ws_for_that_user() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let version = admin_version(&srv).await;
        let (_, mut admin) = srv
            .state
            .hub
            .register_browser_as_user("sess-admin", "test-admin");
        let (_, mut other) = srv
            .state
            .hub
            .register_browser_as_user("sess-other", "some-other-user");
        assert_eq!(admin.try_recv(), Err(Empty));
        assert_eq!(other.try_recv(), Err(Empty));

        logout(&srv, Some(&cookie)).await;
        // The handler removes senders synchronously before returning the response.
        assert_eq!(admin.try_recv(), Err(Disconnected));
        assert_eq!(other.try_recv(), Err(Empty));
        assert_eq!(admin_version(&srv).await, version + 1);
    }

    #[tokio::test]
    async fn logout_over_fail_budget_still_clears_cookies_and_revokes_channels() {
        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(2),
            auth_garbage_limit_allow: Some(2),
            ..Default::default()
        })
        .await;
        let cookie = test_cookie(&srv).await;
        let version = admin_version(&srv).await;
        let (_, mut admin) =
            srv.state
                .hub
                .register_browser_verified("sess-admin", "test-admin", "admin", version);

        for token in ["garbage-0", "garbage-1"] {
            garbage_request(&srv, token, StatusCode::UNAUTHORIZED).await;
        }
        assert!(!srv.state.auth_garbage_limit.check(PEER));
        for _ in 0..2 {
            assert!(srv.state.auth_fail_limit.allow(PEER));
        }
        assert!(!srv.state.auth_fail_limit.check(PEER));
        garbage_request(&srv, "garbage-final", StatusCode::TOO_MANY_REQUESTS).await;

        assert_eq!(admin.try_recv(), Err(Empty));
        logout(&srv, Some(&cookie)).await;
        assert_eq!(admin.try_recv(), Err(Disconnected));
        assert_eq!(admin_version(&srv).await, version);
    }

    #[tokio::test]
    async fn stale_jwt_over_budget_cannot_close_newer_generation_channels() {
        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        let stale = test_cookie(&srv).await;
        let old_version = admin_version(&srv).await;
        let (_, mut old) =
            srv.state
                .hub
                .register_browser_verified("sess-old", "test-admin", "admin", old_version);
        assert!(srv
            .state
            .store
            .revoke_user_sessions("test-admin")
            .await
            .unwrap());
        let current = admin_version(&srv).await;
        assert_eq!(current, old_version + 1);
        let (_, mut new) =
            srv.state
                .hub
                .register_browser_verified("sess-new", "test-admin", "admin", current);

        assert!(srv.state.auth_fail_limit.check(PEER));
        logout(&srv, Some(&stale)).await;
        assert_eq!(old.try_recv(), Err(Empty));
        assert_eq!(new.try_recv(), Err(Empty));

        // Middleware rejects garbage separately. The stale logout used one of three failures.
        for token in ["garbage-0", "garbage-1"] {
            garbage_request(&srv, token, StatusCode::UNAUTHORIZED).await;
            assert!(srv.state.auth_fail_limit.allow(PEER));
        }
        assert!(!srv.state.auth_fail_limit.check(PEER));
        logout(&srv, Some(&stale)).await;
        assert_eq!(old.try_recv(), Err(Disconnected));
        assert_eq!(new.try_recv(), Err(Empty));
        assert_eq!(admin_version(&srv).await, current);
    }

    #[tokio::test]
    async fn logout_over_fail_budget_with_invalid_token_still_clears_cookies() {
        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(1),
            ..Default::default()
        })
        .await;
        garbage_request(&srv, "garbage", StatusCode::UNAUTHORIZED).await;
        assert!(srv.state.auth_fail_limit.check(PEER));
        logout(&srv, Some("jwt_token=not-a-real-jwt")).await;
        assert!(!srv.state.auth_fail_limit.check(PEER));
        logout(&srv, Some("jwt_token=not-a-real-jwt")).await;
    }

    #[tokio::test]
    async fn logout_without_jwt_is_noop_on_hub() {
        let srv = test_server().await;
        let (_, mut rx) = srv.state.hub.register_browser_as_user("sess1", "alice");
        logout(&srv, None).await;
        assert_eq!(rx.try_recv(), Err(Empty));
    }
}

#[cfg(test)]
mod remote_debug_route_tests {
    use super::remote_debug_credentials_tests::create_session;
    use crate::test_utils::{
        api_request, test_cookie, test_server, test_server_with_flags, TestServer, TestServerFlags,
    };
    use axum::extract::{Extension, State};
    use futures_util::{SinkExt, StreamExt};
    use reqwest::{Method, StatusCode};
    use serde_json::json;
    use tokio_tungstenite::connect_async;

    const DEBUG_PATH: &str = "/api/v1/terminal/remote-debug";

    fn drain_browser_reads(srv: &TestServer) {
        srv.state
            .read_limit
            .set_bucket_for_test("127.0.0.1", i32::MIN / 2);
    }

    #[tokio::test]
    async fn creating_and_releasing_remote_debug_sessions_requires_jwt() {
        let srv = test_server().await;
        let resp = api_request(&srv, Method::POST, DEBUG_PATH, "", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = api_request(
            &srv,
            Method::DELETE,
            &format!("{DEBUG_PATH}/ABCD1234"),
            "",
            Some(&json!({ "page_token": "any" })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn pending_remote_debug_create_rechecks_auth_after_registration() {
        let srv = test_server().await;
        let stale_auth = crate::auth::AuthUser {
            user_id: "test-admin".to_string(),
            username: "admin".to_string(),
            role: "admin".to_string(),
            auth_version: 0,
        };
        srv.state
            .store
            .update_user_password("test-admin", "replacement-hash")
            .await
            .expect("bump auth version");

        let response = super::handle_create_remote_debug_session(
            State(srv.state.clone()),
            Extension(stale_auth),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        for _ in 0..crate::remote_debug::REMOTE_DEBUG_MAX_SESSIONS_PER_USER {
            srv.state
                .remote_debug
                .create_session_for_user("test-admin")
                .expect("stale create must not consume capacity");
        }
    }

    #[tokio::test]
    async fn remote_debug_session_quota_is_freed_only_with_the_page_token() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let create = || api_request(&srv, Method::POST, DEBUG_PATH, &cookie, None);
        let mut last = None;
        for _ in 0..crate::remote_debug::REMOTE_DEBUG_MAX_SESSIONS_PER_USER {
            let resp = create().await;
            assert_eq!(resp.status(), StatusCode::CREATED);
            last = Some(resp.json::<serde_json::Value>().await.unwrap());
        }
        assert_eq!(create().await.status(), StatusCode::TOO_MANY_REQUESTS);

        let created = last.unwrap();
        let code = created["code"].as_str().unwrap();
        let token = created["page_token"].as_str().unwrap();
        for (id, page_token, status, frees_slot) in [
            (code, "wrong-token", StatusCode::FORBIDDEN, false),
            (code, token, StatusCode::NO_CONTENT, true),
            (code, token, StatusCode::NO_CONTENT, false),
            ("NO-SUCH-CODE", "any", StatusCode::NO_CONTENT, false),
        ] {
            let resp = api_request(
                &srv,
                Method::DELETE,
                &format!("{DEBUG_PATH}/{id}"),
                &cookie,
                Some(&json!({ "page_token": page_token })),
            )
            .await;
            assert_eq!(resp.status(), status, "{id}");
            // The first valid release frees exactly one slot. Replays cannot free another.
            if frees_slot {
                assert_eq!(create().await.status(), StatusCode::CREATED);
            }
            assert_eq!(create().await.status(), StatusCode::TOO_MANY_REQUESTS);
        }
    }

    #[tokio::test]
    async fn remote_debug_ws_relay_forwards_only_opaque_ciphertext() {
        let srv = test_server().await;
        let (_, code, page_token) = create_session(&srv).await;
        let page_url = format!(
            "ws://{}/ws/remote-debug/page/{}?page_token={}",
            srv.addr, code, page_token
        );
        let operator_url = format!("ws://{}/ws/remote-debug/operator/{}", srv.addr, code);
        let (mut page_ws, _) = connect_async(page_url).await.unwrap();
        let (mut operator_ws, _) = connect_async(operator_url).await.unwrap();

        let from_operator = vec![0, 1, 2, 3, 255];
        operator_ws
            .send(tokio_tungstenite::tungstenite::Message::Binary(
                from_operator.clone().into(),
            ))
            .await
            .unwrap();
        match page_ws.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Binary(got) => {
                assert_eq!(got.as_ref(), from_operator.as_slice());
            }
            other => panic!("unexpected ws message: {other:?}"),
        }

        let from_page = br#"{"ciphertext":"opaque-to-omts"}"#.to_vec();
        page_ws
            .send(tokio_tungstenite::tungstenite::Message::Binary(
                from_page.clone().into(),
            ))
            .await
            .unwrap();
        match operator_ws.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Binary(got) => {
                assert_eq!(got.as_ref(), from_page.as_slice());
            }
            other => panic!("unexpected ws message: {other:?}"),
        }

        assert_eq!(
            srv.state
                .remote_debug
                .remove_sessions_for_user("test-admin"),
            1
        );
        let page_closed = tokio::time::timeout(std::time::Duration::from_secs(2), page_ws.next())
            .await
            .expect("revoked remote-debug page WebSocket stayed open");
        assert!(matches!(
            page_closed,
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ));
        let operator_closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), operator_ws.next())
                .await
                .expect("revoked remote-debug operator WebSocket stayed open");
        assert!(matches!(
            operator_closed,
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ));
    }

    #[tokio::test]
    async fn remote_debug_operator_ws_bypasses_browser_read_rate_limit() {
        let srv = test_server().await;
        drain_browser_reads(&srv);
        let (_, code, _) = create_session(&srv).await;
        let operator_url = format!("ws://{}/ws/remote-debug/operator/{}", srv.addr, code);
        connect_async(operator_url)
            .await
            .expect("remote debug operator WS must not be blocked by browser read limit");
    }

    #[tokio::test]
    async fn provider_discovery_and_login_bypass_browser_read_rate_limit() {
        let srv = test_server().await;
        drain_browser_reads(&srv);
        let client = srv.no_redirect_client();
        let resp = client
            .get(format!("{}/auth/providers", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = client
            .post(format!("{}/auth/login", srv.url()))
            .json(&json!({"username": "admin", "password": "wrong-password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn legacy_oauth_uses_its_public_limit_and_bypasses_browser_reads() {
        let srv = test_server_with_flags(TestServerFlags {
            legacy_web_ui: Some(true),
            ..Default::default()
        })
        .await;
        let client = srv.no_redirect_client();
        drain_browser_reads(&srv);
        let resp = client
            .get(format!("{}/login", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        let resp = client
            .get(format!("{}/auth/callback?state=test-state", srv.url()))
            .header("cookie", "oauth_state=test-state")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        srv.state.read_limit.set_bucket_for_test("127.0.0.1", 1000);
        srv.state
            .oauth_public_limit
            .set_bucket_for_test("127.0.0.1", i32::MIN / 2);
        for path in ["/login", "/auth/callback"] {
            let resp = client
                .get(format!("{}{path}", srv.url()))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS, "{path}");
        }
    }

    #[tokio::test]
    async fn legacy_oauth_redirect_bypasses_browser_read_rate_limit() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some("test-crypto-secret-for-read-limit-bypass".to_string()),
            legacy_web_ui: Some(true),
            ..Default::default()
        })
        .await;
        let callback = format!("{}/auth/oauth/callback/feishu", srv.url());
        let mut provider =
            omts_storage::test_support::provider("feishu", "feishu", &callback, chrono::Utc::now());
        provider.display_name = "Test Feishu".into();
        provider.app_id = "cli_test_app_id".into();
        provider.app_secret_encrypted = srv
            .state
            .crypto
            .as_ref()
            .unwrap()
            .encrypt("cli_test_app_secret")
            .unwrap();
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .unwrap();
        drain_browser_reads(&srv);
        let resp = srv
            .no_redirect_client()
            .get(format!("{}/login/oauth/feishu", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
    }

    #[tokio::test]
    async fn bootstrap_token_routes_hit_dedicated_rate_limit_on_61st_request() {
        let srv = test_server_with_flags(TestServerFlags {
            bootstrap_token_limit_allow: Some(60),
            ..Default::default()
        })
        .await;
        drain_browser_reads(&srv);

        let url = format!("{}/api/v1/devices/setup-token/not-a-real-token", srv.url());
        let client = srv.no_redirect_client();
        for i in 1..=61 {
            let resp = client.get(&url).send().await.unwrap();
            let expected = if i <= 60 {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            assert_eq!(resp.status(), expected, "request {i}");
            resp.bytes().await.unwrap();
        }
    }

    #[tokio::test]
    async fn setup_status_requires_jwt_and_registration_checks_the_device_token() {
        let srv = test_server().await;
        let client = srv.no_redirect_client();
        let resp = client
            .get(format!(
                "{}/api/v1/devices/setup-token/test-setup-id/status",
                srv.url()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        drain_browser_reads(&srv);
        let resp = client
            .post(format!("{}/api/v1/devices/register", srv.url()))
            .header("X-Reg-Token", "not-a-real-token")
            .json(&json!({"name": "bogon"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn proxy_trust_controls_client_ip_for_metrics_and_read_limits() {
        for (trust_proxy, metrics, register) in [
            (Some(true), StatusCode::OK, StatusCode::FORBIDDEN),
            (None, StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS),
        ] {
            let srv = test_server_with_flags(TestServerFlags {
                trust_proxy,
                metrics_allow_cidrs: Some(vec!["203.0.113.0/24".into()]),
                ..Default::default()
            })
            .await;
            let client = srv.no_redirect_client();
            let resp = client
                .get(format!("{}/metrics", srv.url()))
                .header("X-Real-IP", "203.0.113.10")
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                metrics,
                "metrics, trust_proxy={trust_proxy:?}"
            );

            drain_browser_reads(&srv);
            let resp = client
                .post(format!("{}/auth/register", srv.url()))
                .header("X-Real-IP", "203.0.113.10")
                .json(&json!({
                    "username": "probe-user",
                    "password": "probe-password",
                    "display_name": "Probe User"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                register,
                "register, trust_proxy={trust_proxy:?}"
            );
        }
    }

    #[tokio::test]
    async fn metrics_route_denies_non_allowlisted_peer_ip() {
        let srv = test_server_with_flags(TestServerFlags {
            metrics_allow_cidrs: Some(vec!["10.0.0.0/8".into()]),
            ..Default::default()
        })
        .await;
        let resp = srv
            .no_redirect_client()
            .get(format!("{}/metrics", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn remote_debug_operator_ws_can_reconnect_before_code_expires() {
        let srv = test_server().await;
        let (_, code, page_token) = create_session(&srv).await;
        let page_url = format!(
            "ws://{}/ws/remote-debug/page/{}?page_token={}",
            srv.addr, code, page_token
        );
        let operator_url = format!("ws://{}/ws/remote-debug/operator/{}", srv.addr, code);
        let (mut page_ws, _) = connect_async(page_url).await.unwrap();
        let (_first_operator_ws, _) = connect_async(operator_url.clone()).await.unwrap();
        let (mut second_operator_ws, _) = connect_async(operator_url).await.unwrap();

        let from_page = br#"{"ciphertext":"after-reconnect"}"#.to_vec();
        page_ws
            .send(tokio_tungstenite::tungstenite::Message::Binary(
                from_page.clone().into(),
            ))
            .await
            .unwrap();
        match second_operator_ws.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Binary(got) => {
                assert_eq!(got.as_ref(), from_page.as_slice());
            }
            other => panic!("unexpected ws message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn remote_debug_extend_requires_jwt_and_page_token() {
        let srv = test_server().await;
        let (cookie, code, page_token) = create_session(&srv).await;
        let path = format!("/api/v1/terminal/remote-debug/{code}/extend");
        let body = json!({ "page_token": page_token });
        let unauthorized = api_request(&srv, Method::POST, &path, "", Some(&body)).await;
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let bad_body = json!({ "page_token": "wrong-token" });
        let forbidden = api_request(&srv, Method::POST, &path, &cookie, Some(&bad_body)).await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let ok = api_request(&srv, Method::POST, &path, &cookie, Some(&body)).await;
        assert_eq!(ok.status(), StatusCode::OK);
        let extended: serde_json::Value = ok.json().await.unwrap();
        assert!(extended["ttl_seconds"].as_u64().unwrap() >= 600);
    }
}

/// issue #16 W2-03: the remote-debug credentials — the relay code and the
/// page token — used to sit in the request line (the code in the path, the
/// token in the query), where every access log keeps them, and code + token
/// are all it takes to attach as the page, extend or release the session.
/// They now ride `Sec-WebSocket-Protocol` and request bodies. The
/// request-line forms stay for one release, so pages cached from the
/// previous one keep working; they must not disagree with the subprotocol.
#[cfg(test)]
mod remote_debug_credentials_tests {
    use crate::test_utils::{api_request, test_cookie, test_server, TestServer};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::handshake::client::generate_key;
    use tokio_tungstenite::tungstenite::http::Request;
    use tokio_tungstenite::tungstenite::Message;

    type RdSocket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// Create one session through the API: (cookie, code, page_token).
    pub(super) async fn create_session(srv: &TestServer) -> (String, String, String) {
        let cookie = test_cookie(srv).await;
        let resp = api_request(
            srv,
            reqwest::Method::POST,
            "/api/v1/terminal/remote-debug",
            &cookie,
            None,
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
        let created: serde_json::Value = resp.json().await.unwrap();
        // The raw code is the credential; the "@n<id>" tag is display-only.
        let code = created["code"].as_str().unwrap();
        assert_eq!(created["node_id"], 1, "create response must carry the node id");
        assert!(!code.contains('@'), "raw code must stay untagged: {code}");
        (
            cookie,
            code.to_string(),
            created["page_token"].as_str().unwrap().to_string(),
        )
    }

    /// One handshake with the subprotocol offers a client really sends:
    /// the upgraded socket with the protocol the 101 settled on, or the
    /// status of the refusal.
    async fn rd_connect(
        srv: &TestServer,
        path: &str,
        protocols: Option<&str>,
    ) -> Result<(RdSocket, String), u16> {
        let mut request = Request::builder()
            .uri(format!("ws://{}{}", srv.addr, path))
            .header("Host", srv.addr.to_string())
            .header("Sec-WebSocket-Key", generate_key())
            .header("Sec-WebSocket-Version", "13")
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket");
        if let Some(offers) = protocols {
            request = request.header("Sec-WebSocket-Protocol", offers);
        }
        rd_handshake(request.body(()).unwrap()).await
    }

    /// The same with every `Sec-WebSocket-Protocol` line given as raw bytes
    /// — several lines, or one that is not text.
    async fn rd_connect_lines(
        srv: &TestServer,
        path: &str,
        lines: &[&[u8]],
    ) -> Result<(RdSocket, String), u16> {
        let mut request = Request::builder()
            .uri(format!("ws://{}{}", srv.addr, path))
            .header("Host", srv.addr.to_string())
            .header("Sec-WebSocket-Key", generate_key())
            .header("Sec-WebSocket-Version", "13")
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket");
        for line in lines {
            request = request.header(
                "Sec-WebSocket-Protocol",
                tokio_tungstenite::tungstenite::http::HeaderValue::from_bytes(line).unwrap(),
            );
        }
        rd_handshake(request.body(()).unwrap()).await
    }

    async fn rd_handshake(
        request: Request<()>,
    ) -> Result<(RdSocket, String), u16> {
        let path = request.uri().to_string();
        match connect_async(request).await {
            Ok((socket, response)) => {
                assert_eq!(response.status().as_u16(), 101);
                let selected = response
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                Ok((socket, selected))
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Err(response.status().as_u16())
            }
            Err(e) => panic!("unexpected handshake error for {path}: {e}"),
        }
    }

    fn page_protocols(code: &str, page_token: &str) -> String {
        format!("omt, omt-rd-page.{code}.{page_token}")
    }

    fn operator_protocols(code: &str) -> String {
        format!("omt, omt-rd-operator.{code}")
    }

    /// A well-formed credential that does not match the session is refused
    /// after the upgrade: the server closes the socket at once.
    async fn closed_right_after_the_upgrade(socket: RdSocket) -> bool {
        let (mut sink, mut stream) = socket.split();
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next()).await;
        match first {
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => true,
            other => {
                let _ = sink.close().await;
                panic!("expected the server to close the socket, got {other:?}")
            }
        }
    }

    #[tokio::test]
    async fn remote_debug_credentials_ride_the_subprotocol() {
        let srv = test_server().await;
        let (_cookie, code, page_token) = create_session(&srv).await;

        let (mut page_ws, selected) = rd_connect(
            &srv,
            "/ws/remote-debug/page",
            Some(&page_protocols(&code, &page_token)),
        )
        .await
        .unwrap();
        assert_eq!(
            selected, "omt",
            "the 101 settles on the sentinel and echoes no credential"
        );
        let (mut operator_ws, selected) = rd_connect(
            &srv,
            "/ws/remote-debug/operator",
            Some(&operator_protocols(&code)),
        )
        .await
        .unwrap();
        assert_eq!(selected, "omt");

        // The relay itself works as before: opaque bytes both ways.
        let from_operator = vec![0, 1, 2, 3, 255];
        operator_ws
            .send(Message::Binary(from_operator.clone().into()))
            .await
            .unwrap();
        match page_ws.next().await.unwrap().unwrap() {
            Message::Binary(got) => assert_eq!(got.as_ref(), from_operator.as_slice()),
            other => panic!("unexpected ws message: {other:?}"),
        }
        let from_page = br#"{"ciphertext":"opaque-to-omts"}"#.to_vec();
        page_ws
            .send(Message::Binary(from_page.clone().into()))
            .await
            .unwrap();
        match operator_ws.next().await.unwrap().unwrap() {
            Message::Binary(got) => assert_eq!(got.as_ref(), from_page.as_slice()),
            other => panic!("unexpected ws message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn remote_debug_subprotocol_credentials_are_checked() {
        let srv = test_server().await;
        let (_cookie, code, page_token) = create_session(&srv).await;
        let page_path = "/ws/remote-debug/page";
        let operator_path = "/ws/remote-debug/operator";

        // Only the sentinel: no credential at all.
        assert_eq!(rd_connect(&srv, page_path, Some("omt")).await.unwrap_err(), 401);
        assert_eq!(rd_connect(&srv, operator_path, Some("omt")).await.unwrap_err(), 401);
        // An entry without its second half.
        assert_eq!(
            rd_connect(&srv, page_path, Some(&format!("omt, omt-rd-page.{code}")))
                .await
                .unwrap_err(),
            401
        );
        // A value of the wrong shape.
        assert_eq!(
            rd_connect(&srv, operator_path, Some("omt, omt-rd-operator.not a code"))
                .await
                .unwrap_err(),
            401
        );
        // Two entries: never merged, never picked between.
        assert_eq!(
            rd_connect(
                &srv,
                page_path,
                Some(&format!(
                    "omt, omt-rd-page.{code}.{page_token}, omt-rd-page.{code}.{}",
                    uuid::Uuid::new_v4()
                ))
            )
            .await
            .unwrap_err(),
            401
        );
        // The credential without the sentinel: nothing is echoed, no upgrade.
        assert_eq!(
            rd_connect(&srv, page_path, Some(&format!("omt-rd-page.{code}.{page_token}")))
                .await
                .unwrap_err(),
            400
        );

        // Well-formed, but the page token belongs to no session: the
        // upgrade happens and the server closes the socket right away.
        let (socket, selected) = rd_connect(
            &srv,
            page_path,
            Some(&format!("omt, omt-rd-page.{code}.{}", uuid::Uuid::new_v4())),
        )
        .await
        .unwrap();
        assert_eq!(selected, "omt");
        assert!(closed_right_after_the_upgrade(socket).await);

        // A second header line that is not text hides nothing — the request
        // is refused, although the first line carries a full credential
        // (codex relay-p4: such a line used to be skipped).
        let good_page = format!("omt, omt-rd-page.{code}.{page_token}").into_bytes();
        let good_operator = format!("omt, omt-rd-operator.{code}").into_bytes();
        let not_text = [0xFF, 0xFE, 0x41];
        assert_eq!(
            rd_connect_lines(&srv, page_path, &[&good_page, &not_text])
                .await
                .unwrap_err(),
            401
        );
        assert_eq!(
            rd_connect_lines(&srv, operator_path, &[&good_operator, &not_text])
                .await
                .unwrap_err(),
            401
        );
        // Two lines, both text: one credential on the second is still found.
        let (socket, selected) = rd_connect_lines(
            &srv,
            operator_path,
            &[b"omt", good_operator.as_slice()],
        )
        .await
        .unwrap();
        assert_eq!(selected, "omt");
        drop(socket);
    }

    #[tokio::test]
    async fn remote_debug_request_line_form_lasts_one_release_and_cannot_disagree() {
        let srv = test_server().await;
        let (_cookie, code, page_token) = create_session(&srv).await;

        // The previous release's URLs still attach (pages cached from it).
        let (page_socket, selected) = rd_connect(
            &srv,
            &format!("/ws/remote-debug/page/{code}?page_token={page_token}"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(selected, "", "the legacy upgrade echoes no subprotocol");
        let (operator_socket, _) = rd_connect(
            &srv,
            &format!("/ws/remote-debug/operator/{code}"),
            None,
        )
        .await
        .unwrap();
        drop((page_socket, operator_socket));

        // ... but a subprotocol naming something else is a refusal, not a
        // choice between the two.
        assert_eq!(
            rd_connect(
                &srv,
                &format!("/ws/remote-debug/page/{code}?page_token={page_token}"),
                Some(&format!("omt, omt-rd-page.{code}.{}", uuid::Uuid::new_v4()))
            )
            .await
            .unwrap_err(),
            401
        );
        assert_eq!(
            rd_connect(
                &srv,
                &format!("/ws/remote-debug/page/{code}?page_token={page_token}"),
                Some(&format!("omt, omt-rd-page.NOSUCHCODE012345.{page_token}"))
            )
            .await
            .unwrap_err(),
            401
        );
        // The operator's legacy path too: another code in the subprotocol,
        // or a header line that is not text beside the URL credential.
        let legacy_operator = format!("/ws/remote-debug/operator/{code}");
        // A well-formed code of the same length, different from the URL's:
        // the refusal must come from the comparison, not from a shape check.
        let mut other_code = code.clone();
        other_code.replace_range(..1, if code.starts_with('A') { "B" } else { "A" });
        assert_eq!(
            rd_connect(
                &srv,
                &legacy_operator,
                Some(&format!("omt, omt-rd-operator.{other_code}"))
            )
            .await
            .unwrap_err(),
            401
        );
        let legacy_page = format!("/ws/remote-debug/page/{code}?page_token={page_token}");
        let not_text = [0xFF, 0xFE, 0x41];
        assert_eq!(
            rd_connect_lines(&srv, &legacy_page, &[b"omt", &not_text])
                .await
                .unwrap_err(),
            401
        );
        assert_eq!(
            rd_connect_lines(&srv, &legacy_operator, &[b"omt", &not_text])
                .await
                .unwrap_err(),
            401
        );
    }

    #[tokio::test]
    async fn remote_debug_extend_and_release_take_the_credentials_in_the_body() {
        let srv = test_server().await;
        let (cookie, code, page_token) = create_session(&srv).await;
        let credentials = serde_json::json!({ "code": code, "page_token": page_token });
        let extend = "/api/v1/terminal/remote-debug/extend";
        let release = "/api/v1/terminal/remote-debug/release";

        let unauthorized = api_request(&srv, reqwest::Method::POST, extend, "", Some(&credentials)).await;
        assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);
        let unauthorized = api_request(&srv, reqwest::Method::POST, release, "", Some(&credentials)).await;
        assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

        let wrong_token = serde_json::json!({ "code": code, "page_token": "wrong-token" });
        let forbidden = api_request(&srv, reqwest::Method::POST, extend, &cookie, Some(&wrong_token)).await;
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);
        let forbidden = api_request(&srv, reqwest::Method::POST, release, &cookie, Some(&wrong_token)).await;
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

        let unknown = serde_json::json!({ "code": "NOSUCHCODE0123456", "page_token": page_token });
        let not_found = api_request(&srv, reqwest::Method::POST, extend, &cookie, Some(&unknown)).await;
        assert_eq!(not_found.status(), reqwest::StatusCode::NOT_FOUND);

        let ok = api_request(&srv, reqwest::Method::POST, extend, &cookie, Some(&credentials)).await;
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let extended: serde_json::Value = ok.json().await.unwrap();
        assert!(extended["ttl_seconds"].as_u64().unwrap() >= 600);

        let released = api_request(&srv, reqwest::Method::POST, release, &cookie, Some(&credentials)).await;
        assert_eq!(released.status(), reqwest::StatusCode::NO_CONTENT);
        // Idempotent, like the request-line form was.
        let released = api_request(&srv, reqwest::Method::POST, release, &cookie, Some(&credentials)).await;
        assert_eq!(released.status(), reqwest::StatusCode::NO_CONTENT);
        let released = api_request(&srv, reqwest::Method::POST, release, &cookie, Some(&unknown)).await;
        assert_eq!(released.status(), reqwest::StatusCode::NO_CONTENT);

        // The request-line forms are still served for one release.
        let (_cookie, code, page_token) = create_session(&srv).await;
        let extended = api_request(
            &srv,
            reqwest::Method::POST,
            &format!("/api/v1/terminal/remote-debug/{code}/extend"),
            &cookie,
            Some(&serde_json::json!({ "page_token": page_token })),
        )
        .await;
        assert_eq!(extended.status(), reqwest::StatusCode::OK);
        let released = api_request(
            &srv,
            reqwest::Method::DELETE,
            &format!("/api/v1/terminal/remote-debug/{code}"),
            &cookie,
            Some(&serde_json::json!({ "page_token": page_token })),
        )
        .await;
        assert_eq!(released.status(), reqwest::StatusCode::NO_CONTENT);
    }
}

#[cfg(test)]
mod oauth_browser_flow_tests {
    use crate::oauth::mock_http;
    use crate::test_utils::{test_cookie, test_server_with_crypto};
    use omt_common::models::OAuthProvider;

    fn extract_cookie(resp: &reqwest::Response, name: &str) -> String {
        resp.headers()
            .get_all("set-cookie")
            .iter()
            .find_map(|value| {
                let raw = value.to_str().ok()?;
                raw.strip_prefix(&format!("{name}="))
                    .map(|_| raw.split(';').next().unwrap().to_string())
            })
            .unwrap_or_else(|| panic!("missing set-cookie for {name}"))
    }

    fn query_param(url: &str, key: &str) -> String {
        let parsed = url::Url::parse(url).expect("parse url");
        parsed
            .query_pairs()
            .find_map(|(k, v)| (k == key).then(|| v.into_owned()))
            .unwrap_or_else(|| panic!("missing query param {key} in {url}"))
    }

    #[tokio::test]
    async fn github_login_and_link_run_through_entrypoint_and_callback() {
        let srv = test_server_with_crypto("test-crypto-secret-for-oauth-browser-flow").await;
        let mock = mock_http::serve(|path| match path {
            "/authorize" => (200, "ok"),
            "/access_token" => (200, r#"{"access_token":"mock-access-token"}"#),
            "/user" => (200, r#"{"id":4242,"login":"octocat"}"#),
            _ => (404, "{}"),
        })
        .await;
        let base = &mock.base;
        let provider = OAuthProvider {
            display_name: "GitHub".into(),
            app_id: "gh-client".into(),
            app_secret_encrypted: srv
                .state
                .crypto
                .as_ref()
                .unwrap()
                .encrypt("gh-secret")
                .unwrap(),
            config_json: serde_json::json!({
                "authorize_url": format!("{base}/authorize"),
                "access_token_url": format!("{base}/access_token"),
                "user_api_url": format!("{base}/user"),
            })
            .to_string(),
            ..omts_storage::test_support::provider(
                "github-main",
                "github",
                &format!("{}/auth/oauth/callback/github-main", srv.url()),
                chrono::Utc::now(),
            )
        };
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .unwrap();
        let client = srv.no_redirect_client();
        for (entry, notice, link) in [
            ("/login/oauth/github-main", "github_not_linked", false),
            ("/settings/oauth/link/github-main", "github_linked", true),
        ] {
            let mut request = client.get(format!("{}{entry}", srv.url()));
            if link {
                request = request.header("cookie", test_cookie(&srv).await);
            }
            let init = request.send().await.unwrap();
            assert_eq!(init.status(), reqwest::StatusCode::FOUND);
            let authorize = init.headers()["location"].to_str().unwrap();
            assert!(
                authorize.starts_with(&format!("{base}/authorize")),
                "{authorize}"
            );
            let state = query_param(authorize, "state");
            let mut cookies = extract_cookie(&init, "oauth_state");
            if link {
                cookies.push_str("; ");
                cookies.push_str(&extract_cookie(&init, "oauth_link_mode"));
            }
            let callback = client
                .get(&provider.redirect_uri)
                .query(&[("code", "mock-code"), ("state", &state)])
                .header("cookie", cookies)
                .send()
                .await
                .unwrap();
            assert_eq!(callback.status(), reqwest::StatusCode::FOUND);
            let location = callback.headers()["location"].to_str().unwrap();
            assert!(
                location.contains(&format!("oauth_notice={notice}")),
                "{location}"
            );
            if link {
                assert!(location.contains("settings=linked"), "{location}");
            }
        }
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        for pair in requests.chunks_exact(2) {
            assert_eq!(pair[0].method, "POST");
            assert_eq!(pair[0].uri, "/access_token");
            assert_eq!(pair[0].headers["accept"], "application/json");
            assert!(pair[0].body.contains("code=mock-code"));
            assert_eq!(pair[1].method, "GET");
            assert_eq!(pair[1].uri, "/user");
            assert_eq!(pair[1].headers["authorization"], "Bearer mock-access-token");
        }
    }
}

#[cfg(test)]
#[path = "server_oauth_desktop_tests.rs"]
mod server_oauth_desktop_tests;

#[cfg(test)]
mod auth_fail_rate_limit_tests {
    //! Issue #184 G3: failed JWT authentications are counted per IP; past
    //! the threshold the caller gets 429 instead of 401 so forged-token
    //! floods cannot drive DB-backed user lookups forever.
    use crate::test_utils::{api_get, test_server_with_flags, TestServerFlags};

    /// A cookie with a correctly signed token for a user that does not
    /// exist. The DB's answer ("no such user") is a definitive rejection —
    /// a revoked token without having to create and revoke a user.
    fn revoked_cookie(srv: &crate::test_utils::TestServer, id: &str) -> String {
        let jwt = srv.state.jwt.issue(id, "ghost", "user", 0).expect("issue jwt");
        format!("jwt_token={jwt}")
    }

    /// DB user lookups behind signature-valid JWTs so far — the work the
    /// reject cache exists to bound.
    fn db_user_lookups(srv: &crate::test_utils::TestServer) -> u64 {
        srv.state
            .jwt_user_lookups
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn forged_jwt_flood_gets_429_after_threshold() {
        let srv = test_server_with_flags(TestServerFlags {
            auth_garbage_limit_allow: Some(2),
            ..Default::default()
        })
        .await;

        let bad = "jwt_token=forgered.token.value";
        let first = api_get(&srv, "/api/v1/devices", bad).await;
        assert_eq!(first.status(), reqwest::StatusCode::UNAUTHORIZED);
        let second = api_get(&srv, "/api/v1/devices", bad).await;
        assert_eq!(second.status(), reqwest::StatusCode::UNAUTHORIZED);
        let third = api_get(&srv, "/api/v1/devices", bad).await;
        assert_eq!(
            third.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "auth failures past the bucket threshold must surface 429"
        );
    }

    #[tokio::test]
    async fn valid_session_is_never_counted() {
        // A tight bucket plus a valid login must still work: only FAILED
        // authentications consume the bucket.
        let srv = test_server_with_flags(TestServerFlags {
            auth_garbage_limit_allow: Some(1),
            ..Default::default()
        })
        .await;
        let cookie = crate::test_utils::test_cookie(&srv).await;
        for _ in 0..4 {
            let resp = api_get(&srv, "/api/v1/devices", &cookie).await;
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn valid_session_survives_garbage_flood_from_the_same_ip() {
        let srv = test_server_with_flags(TestServerFlags {
            auth_garbage_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        let cookie = crate::test_utils::test_cookie(&srv).await;
        for i in 0..10 {
            let resp = api_get(&srv, "/api/v1/devices", "").await;
            let expected = if i < 3 {
                reqwest::StatusCode::UNAUTHORIZED
            } else {
                reqwest::StatusCode::TOO_MANY_REQUESTS
            };
            assert_eq!(resp.status(), expected, "credential-less request #{i}");
        }
        // …while the same IP's logged-in session is untouched, on the
        // middleware routes and on /auth/status alike.
        let resp = api_get(&srv, "/api/v1/devices", &cookie).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let resp = api_get(&srv, "/auth/status", &cookie).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    /// issue #16 W1-04: a signed-but-revoked token is answered from a
    /// per-token cache — every replay is a 401 (never a 429 for the whole
    /// IP), the DB re-check happens once per token, and a fresh session from
    /// the same IP keeps working throughout.
    #[tokio::test]
    async fn revoked_token_flood_never_locks_the_ip_and_is_cached_per_token() {
        use crate::auth_reject_cache::AuthRejectCache;

        // Tight OLD failure bucket: before the split, the fourth replay
        // below would have drained it and 429'd everything from this IP.
        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        let stale = crate::test_utils::test_cookie(&srv).await;
        let admin = srv
            .state
            .store
            .get_user_by_username("admin")
            .await
            .expect("admin user");
        srv.state
            .store
            .revoke_user_sessions(&admin.id)
            .await
            .expect("bump auth_version");

        for _ in 0..20 {
            let resp = api_get(&srv, "/auth/status", &stale).await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "a revoked token is 401 on every replay, never 429"
            );
            let resp = api_get(&srv, "/api/v1/devices", &stale).await;
            assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
        }
        assert_eq!(
            db_user_lookups(&srv),
            1,
            "20 replays on two routes cost one DB check"
        );
        let stale_jwt = stale.strip_prefix("jwt_token=").unwrap_or(&stale);
        assert!(
            srv.state
                .auth_reject_cache
                .is_rejected(&AuthRejectCache::fingerprint(stale_jwt)),
            "the revoked token is answered from the cache"
        );

        let fresh = crate::test_utils::test_cookie(&srv).await;
        let fresh_jwt = fresh.strip_prefix("jwt_token=").unwrap_or(&fresh);
        assert!(!srv
            .state
            .auth_reject_cache
            .is_rejected(&AuthRejectCache::fingerprint(fresh_jwt)));
        let resp = api_get(&srv, "/auth/status", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let resp = api_get(&srv, "/api/v1/devices", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn concurrent_first_requests_with_one_revoked_token_share_the_db_check() {
        use crate::auth_reject_cache::AuthRejectCache;

        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        let fresh = crate::test_utils::test_cookie(&srv).await;
        let stale = revoked_cookie(&srv, "ghost-concurrent");
        let client = test_client();

        // Half of the wave goes through the JWT middleware, half through
        // /auth/status — both share `authenticate_request`.
        let before = db_user_lookups(&srv);
        let requests = (0..32).map(|i| {
            let client = client.clone();
            let url = if i % 2 == 0 {
                format!("{}/auth/status", srv.url())
            } else {
                format!("{}/api/v1/devices", srv.url())
            };
            let stale = &stale;
            async move {
                client
                    .get(url)
                    .header("cookie", stale)
                    .send()
                    .await
                    .expect("request")
            }
        });
        let responses = futures_util::future::join_all(requests).await;
        for resp in &responses {
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "a revoked token is 401 on every request, never 429"
            );
        }
        assert_eq!(
            db_user_lookups(&srv) - before,
            1,
            "one DB check for the whole wave"
        );
        let stale_jwt = stale.strip_prefix("jwt_token=").unwrap_or(&stale);
        assert!(
            srv.state
                .auth_reject_cache
                .is_rejected(&AuthRejectCache::fingerprint(stale_jwt)),
            "the rejection is cached"
        );

        // …while a logged-in session from the same IP is untouched.
        let resp = api_get(&srv, "/auth/status", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let resp = api_get(&srv, "/api/v1/devices", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn replays_of_an_uncached_revoked_token_cost_one_check_even_when_the_cache_is_full() {
        use crate::auth_reject_cache::AuthRejectCache;

        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        // Saturate the cache with fresh rejections of other tokens.
        let full: Vec<[u8; 32]> = (0..crate::auth_reject_cache::CAPACITY)
            .map(|i| AuthRejectCache::fingerprint(&format!("saturate-{i}")))
            .collect();
        for fp in &full {
            srv.state.auth_reject_cache.insert(*fp);
        }
        assert_eq!(srv.state.auth_reject_cache.len(), crate::auth_reject_cache::CAPACITY);

        let stale = revoked_cookie(&srv, "ghost-saturated");
        let client = test_client();
        let url = format!("{}/auth/status", srv.url());
        let before = db_user_lookups(&srv);
        for _ in 0..50 {
            let resp = client.get(&url).header("cookie", &stale).send().await.expect("request");
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "never 429"
            );
        }
        assert_eq!(
            db_user_lookups(&srv) - before,
            1,
            "one DB check for 50 replays although the cache was full"
        );
        let stale_jwt = stale.strip_prefix("jwt_token=").unwrap_or(&stale);
        assert!(
            srv.state
                .auth_reject_cache
                .is_rejected(&AuthRejectCache::fingerprint(stale_jwt)),
            "the newcomer is kept"
        );
        assert!(
            !srv.state.auth_reject_cache.is_rejected(&full[0]),
            "the oldest entry made room"
        );
        assert!(
            srv.state.auth_reject_cache.is_rejected(&full[1]),
            "and only that one"
        );
        assert_eq!(
            srv.state.auth_reject_cache.len(),
            crate::auth_reject_cache::CAPACITY,
            "the cache stays bounded"
        );

        // …and a logged-in session from the same IP still works.
        let fresh = crate::test_utils::test_cookie(&srv).await;
        let resp = api_get(&srv, "/auth/status", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn revoked_replays_under_a_full_cache_are_bounded_by_distinct_tokens() {
        use crate::auth_reject_cache::AuthRejectCache;

        const DISTINCT: usize = 32;
        const ROUNDS: usize = 5;
        let srv = test_server_with_flags(TestServerFlags {
            auth_fail_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        // Saturate the cache first: every token under test has to make room.
        // (A cache with room to spare would admit them even when it refuses
        // inserts once full — that is exactly the old behaviour.)
        for i in 0..crate::auth_reject_cache::CAPACITY {
            srv.state
                .auth_reject_cache
                .insert(AuthRejectCache::fingerprint(&format!("filler-{i}")));
        }
        assert_eq!(
            srv.state.auth_reject_cache.len(),
            crate::auth_reject_cache::CAPACITY
        );
        let cookies: Vec<String> = (0..DISTINCT)
            .map(|i| revoked_cookie(&srv, &format!("ghost-many-{i}")))
            .collect();
        let client = test_client();
        let url = format!("{}/api/v1/devices", srv.url());

        let before = db_user_lookups(&srv);
        for round in 0..ROUNDS {
            // 7 is coprime to 32: each round visits the tokens in an order
            // no request can predict from the previous one.
            for i in 0..DISTINCT {
                let stale = &cookies[(i + round * 7) % DISTINCT];
                let resp = client.get(&url).header("cookie", stale).send().await.expect("request");
                assert_eq!(
                    resp.status(),
                    reqwest::StatusCode::UNAUTHORIZED,
                    "round {round}, token {i}: never 429"
                );
            }
        }
        assert_eq!(
            db_user_lookups(&srv) - before,
            DISTINCT as u64,
            "{ROUNDS} rounds of {DISTINCT} replays cost one check per token"
        );
        assert_eq!(
            srv.state.auth_reject_cache.len(),
            crate::auth_reject_cache::CAPACITY,
            "the cache stays bounded"
        );

        // …and a logged-in session from the same IP still works.
        let fresh = crate::test_utils::test_cookie(&srv).await;
        let resp = api_get(&srv, "/api/v1/devices", &fresh).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }
}

#[cfg(test)]
mod jwt_middleware_tests {
    use crate::test_utils::{api_get, test_cookie, test_server};

    /// The final-admin guard (#215-3) refuses to disable/demote the last
    /// active admin — seed a second one so the middleware under test can be
    /// exercised.
    async fn seed_second_admin(srv: &crate::test_utils::TestServer) {
        let now = chrono::Utc::now();
        srv.state
            .store
            .create_user(&omt_common::models::User {
                display_name: "Admin 2".into(),
                password_hash: crate::auth::hash_password("admin2").unwrap(),
                role: "admin".into(),
                ..omts_storage::test_support::user("test-admin-2", "admin2", now)
            })
            .await
            .expect("seed second admin");
    }

    #[test]
    fn lookup_failures_are_told_apart_from_rejections_for_the_reject_cache() {
        use super::{JwtAuth, auth};
        use crate::auth_reject_cache::TokenReject;

        let user = auth::AuthUser {
            user_id: "u".into(),
            username: "u".into(),
            role: "user".into(),
            auth_version: 0,
        };
        assert!(matches!(
            JwtAuth::User(user).into_token_verdict(),
            Ok(user) if user.user_id == "u"
        ));
        assert!(matches!(
            JwtAuth::Revoked.into_token_verdict(),
            Err(TokenReject::Revoked)
        ));
        assert!(matches!(
            JwtAuth::LookupFailed.into_token_verdict(),
            Err(TokenReject::LookupFailed)
        ));
    }

    #[tokio::test]
    async fn rejects_disabled_user() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        seed_second_admin(&srv).await;

        // Disable the admin user directly in storage
        srv.state
            .store
            .update_user_status("test-admin", "disabled")
            .await
            .expect("update_user_status");

        let resp = api_get(&srv, "/api/v1/user/profile", &cookie).await;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "disabled user with still-valid JWT must be rejected"
        );
    }

    #[tokio::test]
    async fn rejects_role_mismatch() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        seed_second_admin(&srv).await;

        // Demote admin to regular user
        srv.state
            .store
            .update_user_role("test-admin", "user")
            .await
            .expect("update_user_role");

        // Admin-only endpoint must now reject, even though JWT still says role=admin
        let resp = api_get(&srv, "/api/v1/admin/users", &cookie).await;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "demoted admin with stale role=admin claim must be rejected"
        );
    }

    #[tokio::test]
    async fn accepts_active_matching_user() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let resp = api_get(&srv, "/api/v1/user/profile", &cookie).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_stale_auth_version_even_when_role_and_status_match() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        srv.state
            .store
            .update_user_password("test-admin", "replacement-hash")
            .await
            .expect("update_user_password");

        let resp = api_get(&srv, "/api/v1/user/profile", &cookie).await;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "JWT issued for an older auth_version must be rejected"
        );
    }

    #[tokio::test]
    async fn auth_status_rejects_disabled_user() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        seed_second_admin(&srv).await;

        srv.state
            .store
            .update_user_status("test-admin", "disabled")
            .await
            .expect("update_user_status");

        let resp = api_get(&srv, "/auth/status", &cookie).await;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "/auth/status must reject disabled user"
        );
    }

    #[tokio::test]
    async fn ws_terminal_rejects_disabled_user() {
        // A disabled user's JWT must be rejected before the WebSocket
        // upgrade completes. We send a well-formed upgrade request so
        // axum's WebSocketUpgrade extractor succeeds, then the handler
        // body runs authenticate_jwt() and must return 401.
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        seed_second_admin(&srv).await;

        srv.state
            .store
            .update_user_status("test-admin", "disabled")
            .await
            .expect("update_user_status");

        // Use a dummy session_id — we expect 401 before the session
        // lookup runs, so the session doesn't need to exist.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let url = format!("{}/ws/terminal/does-not-matter", srv.url());
        let resp = client
            .get(&url)
            .header("cookie", &cookie)
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .expect("request failed");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "/ws/terminal/:id must reject disabled user's JWT before upgrade"
        );
    }
}

#[cfg(test)]
mod health_tests {
    use crate::test_utils::test_server;

    #[tokio::test]
    async fn health_live_reports_only_status_without_auth() {
        let srv = test_server().await;
        let resp = srv
            .no_redirect_client()
            .get(format!("{}/health/live", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body, serde_json::json!({"status":"ok"}));
    }
}

#[cfg(test)]
mod cache_control_tests {
    use crate::test_utils::{test_cookie, test_server};
    use reqwest::StatusCode;

    // Check the status as well as the header so a 404 cannot mask a missing route.
    #[tokio::test]
    async fn every_response_is_not_cacheable() {
        let srv = test_server().await;
        let client = srv.no_redirect_client();
        let cookie = test_cookie(&srv).await;
        for (path, status, logged_in) in [
            ("/health/live", StatusCode::OK, false),
            ("/auth/status", StatusCode::UNAUTHORIZED, false),
            ("/api/v1/terminal/sessions", StatusCode::UNAUTHORIZED, false),
            ("/no/such/path", StatusCode::NOT_FOUND, false),
            ("/auth/status", StatusCode::OK, true),
            ("/api/v1/terminal/sessions", StatusCode::OK, true),
        ] {
            let mut req = client.get(format!("{}{}", srv.url(), path));
            if logged_in {
                req = req.header(reqwest::header::COOKIE, &cookie);
            }
            let resp = req.send().await.unwrap();
            assert_eq!(resp.status(), status, "{path} (logged in: {logged_in})");
            assert_eq!(
                resp.headers().get("cache-control").and_then(|v| v.to_str().ok()),
                Some("no-store"),
                "{path} (logged in: {logged_in}) must not be cacheable"
            );
        }
    }
}

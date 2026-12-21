//! OAuth login, linking and reauthentication for the web UI and native shells.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::{auth::AuthUser, server::AppState};

// POST /api/v1/auth/oauth/init

/// With shell exchange, the callback page hands the code back to the initiating shell.
pub(crate) const EXCHANGE_MODE_SHELL: &str = "shell";
const ANDROID_DEV_HANDOFF_REQUIRED: &str = "android dev handoff required";

#[derive(Deserialize)]
pub struct InitRequest {
    pub provider_id: String,
    #[serde(default)]
    pub callback_target: String,
    #[serde(default)]
    pub state: String,
    /// Login outside the system browser requires this per-tab nonce.
    /// Its digest binds the later exchange to the initiating tab.
    #[serde(default)]
    pub flow_nonce: String,
    /// Empty for legacy clients, or "shell" to require the poll token at exchange.
    #[serde(default)]
    pub exchange_mode: String,
    /// Select the separate callback registered by Android dev APKs.
    #[serde(default)]
    pub android_dev: bool,
}

#[derive(Serialize)]
pub struct InitResponse {
    pub state: String,
    pub authorize_url: String,
    pub callback_target: String,
    pub callback_url: String,
    /// AEAD seal of the state nonce, only meaningful to the deployment that
    /// issued it. The shell presents it to POST /auth/oauth/poll to claim the
    /// sign-in result after the system-browser consent page completes.
    pub poll_token: String,
    /// The exchange mode the server recorded for this state: `"shell"` when
    /// the request asked for it, empty otherwise. The page only counts on
    /// the shell handoff when this says `shell` — a server that predates the
    /// field omits it, and the page keeps polling.
    pub exchange_mode: String,
    pub android_dev: bool,
}

#[derive(Serialize, Deserialize)]
struct OAuthInitState {
    provider_id: String,
    redirect_uri: String,
    #[serde(default = "default_callback_target")]
    callback_target: String,
    #[serde(default = "default_login_purpose")]
    purpose: String,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    auth_version: Option<u64>,
    /// Only a nonempty digest proves which tab started the flow.
    #[serde(default)]
    flow_nonce_hash: String,
    /// Older rows are redeemed by the callback page.
    #[serde(default)]
    exchange_mode: String,
    #[serde(default)]
    android_dev: bool,
}

pub async fn handle_oauth_init(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<InitRequest>,
) -> Response {
    oauth_init(state, req, "login", None, request_origin(&headers)).await
}

pub async fn handle_oauth_link_init(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(req): Json<InitRequest>,
) -> Response {
    oauth_init(
        state,
        req,
        "link",
        Some((auth_user.user_id, auth_user.auth_version)),
        request_origin(&headers),
    )
    .await
}

/// Sandboxed frames send "null", which cannot select a callback.
pub(crate) fn request_origin(headers: &axum::http::HeaderMap) -> Option<String> {
    let origin = headers
        .get(axum::http::header::ORIGIN)?
        .to_str()
        .ok()?
        .trim();
    (!origin.is_empty() && origin != "null").then(|| origin.to_owned())
}

fn default_login_purpose() -> String {
    "login".to_string()
}

fn default_callback_target() -> String {
    "browser".to_string()
}

fn callback_matches_origin(uri: &str, origin: &str) -> bool {
    url::Url::parse(uri).is_ok_and(|url| url.origin().ascii_serialization() == origin)
}

/// Mirrors prefer their own registered callback. The first candidate is the default.
fn select_redirect_uri(candidates: &[String], origin: Option<&str>) -> Option<String> {
    origin
        .and_then(|origin| {
            candidates
                .iter()
                .find(|uri| callback_matches_origin(uri, origin))
        })
        .or_else(|| candidates.first())
        .cloned()
}

pub(crate) async fn oauth_init(
    state: Arc<AppState>,
    req: InitRequest,
    purpose: &str,
    user_identity: Option<(String, u64)>,
    origin: Option<String>,
) -> Response {
    if req.provider_id.trim().is_empty() {
        return oauth_error(StatusCode::BAD_REQUEST, "provider_id required");
    }

    let provider = match state.store.get_oauth_provider(&req.provider_id).await {
        Ok(p) if p.enabled => p,
        Ok(_) => {
            return oauth_error(StatusCode::FORBIDDEN, "provider disabled");
        }
        Err(_) => {
            return oauth_error(StatusCode::NOT_FOUND, "provider not found");
        }
    };

    let callback_target = if req.callback_target.is_empty() {
        "browser"
    } else {
        req.callback_target.as_str()
    };
    // Reauth must finish inside the confirmation dialog, without a parked grant.
    if callback_target == "system-browser" && !matches!(purpose, "login" | "link") {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "system-browser supports login and link only",
        );
    }
    // Never downgrade a request for a more restrictive exchange mode.
    let exchange_mode = match req.exchange_mode.as_str() {
        "" => "",
        EXCHANGE_MODE_SHELL if callback_target == "system-browser" => EXCHANGE_MODE_SHELL,
        EXCHANGE_MODE_SHELL => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "exchange_mode applies to system-browser only",
            );
        }
        _ => {
            return oauth_error(StatusCode::BAD_REQUEST, "exchange_mode must be shell");
        }
    };
    if req.android_dev && exchange_mode != EXCHANGE_MODE_SHELL {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "android_dev requires shell exchange",
        );
    }
    if !state.oauth_allow_legacy_system_browser
        && callback_target == "system-browser"
        && exchange_mode.is_empty()
    {
        return legacy_system_browser_disabled();
    }
    // Unsealed login states let another tab claim a ticket. System-browser
    // login has a poll credential, while link and reauth carry an account.
    if purpose == "login" && callback_target != "system-browser" && req.flow_nonce.trim().is_empty()
    {
        return oauth_error(StatusCode::BAD_REQUEST, "flow_nonce required for login");
    }
    let callbacks = &provider.redirect_uris.browser;
    let redirect_uri = match callback_target {
        "browser" => select_redirect_uri(callbacks, origin.as_deref()),
        "system-browser" => {
            // The callback page must reach this API, even when a mirror is listed first.
            let server_origin = url::Url::parse(state.config.server_url.trim_end_matches('/'))
                .ok()
                .map(|u| u.origin().ascii_serialization());
            select_redirect_uri(callbacks, server_origin.as_deref())
        }
        _ => provider.callback_url_for_target(callback_target),
    };
    let redirect_uri = match redirect_uri {
        Some(uri) => uri,
        None if callback_target == "system-browser" => {
            return oauth_error(StatusCode::BAD_REQUEST, "no registered browser callback");
        }
        None if matches!(callback_target, "browser" | "desktop" | "android" | "ios")
            && !provider.redirect_uri.is_empty() =>
        {
            provider.redirect_uri.clone()
        }
        None => return oauth_error(StatusCode::BAD_REQUEST, "invalid callback target"),
    };

    // A caller choosing a system-browser state could reissue its poll token.
    let state_nonce = if req.state.is_empty() {
        generate_state_nonce()
    } else if callback_target == "system-browser" {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "state must be empty for system-browser",
        );
    } else if is_valid_state_nonce(&req.state) {
        req.state
    } else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "state must be 64 hexadecimal characters",
        );
    };

    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            tracing::error!("oauth init: crypto not configured");
            return internal_error_response();
        }
    };

    // Resolve first so failed provider setup cannot leave an orphaned state.
    let registration_allowed = purpose == "login"
        && provider.provider_type == "github"
        && provider_registration_allowed(&state, &provider).await;
    let provider_impl =
        match crate::oauth::resolve_with_registration(&provider, crypto, registration_allowed) {
            Ok(provider) => provider,
            Err(error) => return resolve_error(error),
        };

    let (user_id, auth_version) = user_identity.unzip();
    let flow_nonce = req.flow_nonce.trim();
    if !flow_nonce.is_empty() && !is_valid_state_nonce(flow_nonce) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "flow_nonce must be 64 hexadecimal characters",
        );
    }
    let init_state = OAuthInitState {
        provider_id: provider.id,
        redirect_uri,
        callback_target: callback_target.to_string(),
        purpose: purpose.to_string(),
        user_id,
        auth_version,
        flow_nonce_hash: flow_nonce_digest(flow_nonce),
        exchange_mode: exchange_mode.to_string(),
        android_dev: req.android_dev,
    };
    let init_state_json =
        serde_json::to_string(&init_state).expect("OAuthInitState serialization cannot fail");
    if let Err(error) = state
        .oauth_init_state_store
        .try_put(&state_nonce, &init_state_json)
        .await
    {
        tracing::error!(%error, "oauth init: store state");
        return internal_error_response();
    }

    let authorize_url = provider_impl.authorize_url(&state_nonce, &init_state.redirect_uri);
    // The shell keeps the sealed credential. Only the state travels through the browser.
    let poll_token = if callback_target == "system-browser" {
        match crypto.encrypt(&format!("omt-oauth-poll-v1:{state_nonce}")) {
            Ok(token) => token,
            Err(e) => {
                tracing::error!("oauth init: seal poll token: {e}");
                return internal_error_response();
            }
        }
    } else {
        String::new()
    };

    Json(InitResponse {
        state: state_nonce,
        authorize_url,
        callback_target: init_state.callback_target,
        callback_url: init_state.redirect_uri,
        poll_token,
        exchange_mode: init_state.exchange_mode,
        android_dev: req.android_dev,
    })
    .into_response()
}

fn oauth_error(status: StatusCode, error: &str) -> Response {
    #[derive(Serialize)]
    struct ErrorBody<'a> {
        error: &'a str,
    }
    (status, Json(ErrorBody { error })).into_response()
}

fn resolve_error(error: crate::oauth::ResolveError) -> Response {
    if let crate::oauth::ResolveError::Unsupported(kind) = error {
        tracing::warn!("oauth: unsupported provider type: {kind}");
        return oauth_error(StatusCode::BAD_REQUEST, "unsupported provider type");
    }
    tracing::error!("oauth: resolve provider: {error}");
    internal_error_response()
}

fn legacy_system_browser_disabled() -> Response {
    oauth_error(
        StatusCode::FORBIDDEN,
        "legacy system-browser OAuth disabled; update the client",
    )
}

fn internal_error_response() -> Response {
    oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

pub(crate) fn generate_state_nonce() -> String {
    let mut buf = [0u8; 32];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn is_valid_state_nonce(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn flow_nonce_digest(nonce: &str) -> String {
    use sha2::{Digest, Sha256};
    if nonce.is_empty() {
        return String::new();
    }
    omt_common::crypto::hex_lower(&Sha256::digest(nonce.as_bytes()))
}

/// True when the exchange failed on the way TO the provider (connect/timeout
/// transport errors — reqwest surfaces these as "error sending request for
/// url …"). All provider modules wrap their send() with the same
/// "token exchange request: {e}" prefix, so one precise prefix covers them.
fn is_transport_failure(e: &str) -> bool {
    e.starts_with("token exchange request: error sending request")
}

/// Map a provider-side exchange failure to its HTTP response. The `error`
/// field is a stable coarse code the SPA can branch on; for the classified
/// DingTalk prefixes a `detail` field additionally carries the provider error
/// string (already URL/secret-sanitized upstream, capped here) so the SPA can
/// show actionable copy — e.g. the missing-permission guidance.
fn provider_error_response(e: &str) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (status, message) =
        if e.starts_with("dingtalk:permission:") || e.starts_with("google:permission:") {
            (StatusCode::FORBIDDEN, "provider misconfigured")
        } else if e.starts_with("dingtalk:upstream:") || e.starts_with("google:upstream:") {
            (StatusCode::BAD_GATEWAY, "upstream unavailable")
        } else if is_transport_failure(e) {
            // Providers without prefix classification (feishu, and any future
            // ones): a transport failure never reached the provider — nobody
            // judged the code. Reporting it as "code invalid" sends the user
            // chasing a stale-code theory when a retry would fix it (omtn#3
            // field report: proxy blip surfaced as "already used" copy).
            (StatusCode::BAD_GATEWAY, "upstream unavailable")
        } else {
            // dingtalk/google:code:* and every other provider's error
            (StatusCode::FORBIDDEN, "code invalid")
        };
    let mut body = serde_json::json!({ "error": message });
    if e.starts_with("dingtalk:") || e.starts_with("google:") {
        body["detail"] = serde_json::Value::String(e.chars().take(300).collect());
    }
    (status, Json(body)).into_response()
}

// POST /api/v1/auth/oauth/exchange

#[derive(Deserialize)]
pub struct ExchangeRequest {
    pub provider_id: String,
    pub code: String,
    pub state: String,
    /// Per-flow browser nonce minted by the SPA before the OAuth redirect
    /// (gitea#24 S1). Recorded into any link ticket this exchange issues;
    /// the claim must present the same value. Absent = pre-S1 page.
    #[serde(default)]
    pub flow_nonce: Option<String>,
    /// issue #16 W1-01 step 2: the claim credential of a shell-exchange
    /// state (the `poll_token` of its init). Required for those states — the
    /// callback page deliberately sends none and is answered `handoff
    /// required`; every other state ignores the field.
    #[serde(default)]
    pub poll_token: String,
}

/// The omta page origins inside the omtn shells (Android / iOS / desktop).
/// The same set POST /auth/oauth/poll accepts: a shell-exchange state may
/// only be redeemed from one of them, never from the callback page's origin.
fn origin_is_shell(origin: &str) -> bool {
    matches!(
        origin,
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    )
}

/// True when `poll_token` is the deployment's seal of exactly `state` — the
/// credential the shell-exchange mode demands (the callback page holds a
/// state at most, never this).
fn poll_token_matches(
    crypto: &omt_common::crypto::CryptoService,
    poll_token: &str,
    state: &str,
) -> bool {
    crypto
        .decrypt(poll_token)
        .is_ok_and(|plain| crate::auth::secure_compare(&plain, &format!("omt-oauth-poll-v1:{state}")))
}

/// Caller context for the login exchange (gitea#24 S1): whether the
/// exchanging browser already holds a valid session, and the per-flow
/// nonce the SPA bound into the request. A ticket must never be issued to
/// an authenticated browser (the claim auto-fires on the main page and
/// "the authenticated caller decides the target account"), and a ticket
/// must only be claimable from the tab that started the flow.
#[derive(Clone, Copy, Default)]
pub struct LoginExchangeCtx<'a> {
    pub caller: Option<&'a crate::auth::AuthUser>,
    pub flow_nonce: Option<&'a str>,
}

fn origin_matches_callback_target(origin: &str, target: &str, redirect_uri: &str) -> bool {
    match target {
        "browser" | "system-browser" => callback_matches_origin(redirect_uri, origin),
        "desktop" => origin_is_shell(origin),
        "android" => origin == "http://tauri.localhost",
        // iOS WKWebView page origin (custom scheme, no http(s) host).
        "ios" => origin == "tauri://localhost",
        _ => false,
    }
}

fn registered_exchange_origin(origin: &str, callbacks: &[String]) -> bool {
    origin_is_shell(origin)
        || callbacks
            .iter()
            .any(|uri| callback_matches_origin(uri, origin))
}


#[derive(Serialize)]
pub struct ExchangeUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
}

#[derive(Serialize)]
pub struct ExchangeResponse {
    pub jwt_token: String,
    pub user: ExchangeUser,
}

/// Test-compat wrapper: no poll grant (browser/in-WebView flows deliver the
/// JWT through their own response).
#[cfg(test)]
async fn complete_oauth_exchange_login(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: crate::oauth::OAuthUser,
    set_browser_cookie: bool,
) -> Response {
    complete_oauth_exchange_login_inner(
        state,
        provider,
        remote_user,
        set_browser_cookie,
        Delivery::Response,
        LoginExchangeCtx::default(),
    )
    .await
}

/// `Delivery::Park` parks the JWT for one-shot pickup via POST
/// /auth/oauth/poll (system-browser flow redeemed by the callback page,
/// where the shell cannot see the exchange response); `Delivery::Shell` is
/// the shell's own redemption and answers like `Response`.
async fn complete_oauth_exchange_login_inner(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: crate::oauth::OAuthUser,
    set_browser_cookie: bool,
    delivery: Delivery<'_>,
    ctx: LoginExchangeCtx<'_>,
) -> Response {
    match crate::oauth::oauth_user_allowed(provider, &remote_user) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                provider_id = %provider.id,
                external_username = %remote_user.external_username,
                "oauth exchange: identity rejected by provider allow-list"
            );
            return oauth_error(StatusCode::FORBIDDEN, "account not allowed");
        }
        Err(e) => {
            tracing::warn!(
                provider_id = %provider.id,
                error = %e,
                "oauth exchange: invalid provider config_json, rejecting login"
            );
            return oauth_error(StatusCode::FORBIDDEN, "account not allowed");
        }
    }

    let db_user = match state
        .store
        .get_user_by_oauth(&provider.id, &remote_user.external_user_id)
        .await
    {
        Ok(u) => u,
        Err(omts_storage::StorageError::NotFound) => {
            if provider_registration_allowed(state, provider).await {
                return complete_oauth_auto_create_inner(
                    state,
                    provider,
                    remote_user,
                    set_browser_cookie,
                    delivery,
                    ctx,
                )
                .await;
            }
            return oauth_not_linked_response(state, provider, &remote_user, ctx, delivery).await;
        }
        // A storage failure is NOT the same as "not linked": auto-create must
        // only fire on a genuine NotFound, otherwise a DB hiccup would create
        // accounts against unknown identity state.
        Err(e) => {
            tracing::error!("oauth exchange: get_user_by_oauth: {}", e);
            return internal_error_response();
        }
    };
    // #28: disabled_inactive may finish signing in — the login-finish
    // transaction inside finish_oauth_login decides recovery. Admin
    //-disabled stays rejected.
    if !matches!(db_user.status.as_str(), "active" | "disabled_inactive") {
        return disabled_oauth_login(state, delivery).await;
    }

    finish_oauth_login(state, &db_user, set_browser_cookie, delivery).await
}

async fn provider_registration_allowed(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
) -> bool {
    crate::oauth::provider_auto_create_user(provider)
        && crate::handler_auth::self_registration_allowed(
            state,
            crate::handler_auth::PROVIDER_REGISTRATION_ENABLED,
        ).await
}

async fn disabled_oauth_login(state: &AppState, delivery: Delivery<'_>) -> Response {
    if let Delivery::Park(target) = delivery {
        if let Err(error) = park_poll_outcome(
            state,
            target,
            serde_json::json!({"kind": "account_disabled"}),
        )
        .await {
            tracing::warn!(%error, "oauth exchange: could not park disabled-account result");
        }
    }
    crate::handler_auth::account_disabled_response()
}

/// Sign the post-login snapshot. Account recovery can bump auth_version.
async fn finish_oauth_login(
    state: &AppState,
    db_user: &omt_common::models::User,
    set_browser_cookie: bool,
    delivery: Delivery<'_>,
) -> Response {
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
                tracing::info!(user_id = %user.id, "inactivity: account recovered by oauth login");
                crate::inactivity::park_recovery_hint(state, &user.id, recovered_disabled_at).await;
            }
            user
        }
        Ok(omts_storage::CompleteLoginOutcome::Rejected) => {
            return disabled_oauth_login(state, delivery).await;
        }
        Err(e) => {
            tracing::error!("oauth login finish: complete_login: {e}");
            return internal_error_response();
        }
    };
    let jwt_token = match state.jwt.issue(
        &db_user.id,
        &db_user.username,
        &db_user.role,
        db_user.auth_version,
    ) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("oauth exchange: issue jwt: {}", e);
            return internal_error_response();
        }
    };

    if let Delivery::Park(park) = delivery {
        // Only the shell receives the grant. Report completion after it is durable.
        let outcome = serde_json::json!({"kind": "login", "jwt_token": jwt_token});
        if let Err(e) = park_poll_outcome(state, park, outcome).await {
            tracing::error!("oauth exchange: park poll grant: {e}");
            return internal_error_response();
        }
        return Json(serde_json::json!({"status": "ok", "delivered_via": "poll"})).into_response();
    }

    let cookie = (set_browser_cookie && matches!(delivery, Delivery::Response)).then(|| {
        crate::cookie::session_cookie(
            &jwt_token,
            state.config.https_frontend,
            &state.config.url_prefix,
            state.jwt.ttl.as_secs() as i64,
        )
    });
    let mut response = Json(ExchangeResponse {
        jwt_token,
        user: ExchangeUser {
            id: db_user.id,
            username: db_user.username,
            display_name: db_user.display_name,
            role: db_user.role,
        },
    })
    .into_response();
    if let Some(cookie) = cookie {
        response.headers_mut().insert(
            axum::http::header::SET_COOKIE,
            cookie.parse().expect("valid session cookie"),
        );
    }
    response
}

/// Where a system-browser exchange parks its outcome (issue #16 W1-01).
/// `state_nonce` is the storage key the shell's poll token is sealed
/// against; `source_net` is the coarse network (`net::source_net`) the
/// exchange request came from, sealed into the envelope so that only a poll
/// from the same network may claim the grant. Without the pin, whoever
/// called init holds a valid state + poll_token pair and can collect a JWT
/// that a victim's browser parked there.
#[derive(Clone, Copy)]
struct ParkTarget<'a> {
    state_nonce: &'a str,
    source_net: &'a str,
}

/// How the result of an exchange reaches its recipient; the handler picks
/// one per state.
#[derive(Clone, Copy)]
enum Delivery<'a> {
    /// Not a callback-page system-browser flow: the result rides this
    /// response (browser: cookie + body; shells: body).
    Response,
    /// The callback page redeemed a system-browser state (every page that
    /// predates issue #16 W1-01 step 2): the result is sealed and parked for
    /// one-shot pickup through POST /auth/oauth/poll, pinned to this
    /// exchange's network.
    Park(ParkTarget<'a>),
    /// issue #16 W1-01 step 2: the initiating shell's own page redeemed the
    /// state — it presented the poll token, which the callback page can
    /// never hold — so the result rides this response like `Response` and
    /// nothing is parked for anybody to claim.
    Shell,
}

/// `kind` of the envelope left under a state the shell redeemed itself: the
/// state is spent, nothing was parked, and a poll must say so instead of
/// answering "not finished" until the poller gives up (issue #16 W1-01
/// step 2).
const SHELL_CLOSED_KIND: &str = "shell_closed";

/// Seal a poll outcome (login JWT or link completion) and park it for
/// one-shot pickup through POST /auth/oauth/poll. The state nonce is the
/// storage key and the poll token (an AEAD seal of that same nonce) is the
/// claim credential, so a redemption requires knowledge that only the
/// initiating shell holds. The payload is a JSON envelope with a `kind`
/// discriminator ("login" carries the jwt_token, "link" the linked marker,
/// "shell_closed" is the spent-state marker) so the poll handler can answer
/// in the shape each flow's continuation expects, plus the exchange's `net`
/// pin. Storage failures fail closed: the shell's poll simply never
/// succeeds.
async fn park_poll_outcome(
    state: &AppState,
    park: ParkTarget<'_>,
    mut outcome: serde_json::Value,
) -> Result<(), String> {
    let Some(crypto) = state.crypto.as_ref() else {
        return Err("crypto not configured".to_string());
    };
    outcome["net"] = serde_json::Value::String(park.source_net.to_string());
    let sealed = crypto
        .encrypt(&outcome.to_string())
        .map_err(|e| format!("seal outcome: {e}"))?;
    state
        .oauth_poll_grant
        .try_put(park.state_nonce, &sealed)
        .await
        .map_err(|e| format!("persist parked grant: {e}"))
}

// POST /api/v1/auth/oauth/poll — system-browser result claim

#[derive(Deserialize)]
pub struct PollRequest {
    pub state: String,
    pub poll_token: String,
}

pub use crate::state::PollNetPin;

/// First 8 hex chars of a state nonce — enough to correlate the exchange
/// audit row with the poll-side log lines without logging a full credential.
fn state_prefix(state_nonce: &str) -> &str {
    &state_nonce[..state_nonce.len().min(8)]
}

/// Verdict of comparing the network pinned in a parked envelope with the
/// poller's own network.
#[derive(Debug, PartialEq, Eq)]
enum PollNetVerdict {
    Deliver,
    Refuse,
}

/// The envelope is AEAD-sealed by this deployment, so a caller can neither
/// forge nor strip its `net` field: only a pre-pin omts node (rolling
/// upgrade) produces an envelope without one, and those are accepted with a
/// warning rather than stranding in-flight sign-ins. A mismatch burns the
/// grant either way — the poll already consumed it — so under `enforce` the
/// legitimate shell sees "not finished" and the user simply signs in again.
fn check_poll_net(
    mode: PollNetPin,
    pinned: Option<&str>,
    poll_net: &str,
    state_nonce: &str,
) -> PollNetVerdict {
    if mode == PollNetPin::Off {
        return PollNetVerdict::Deliver;
    }
    match pinned {
        None => {
            tracing::warn!(
                state_prefix = %state_prefix(state_nonce),
                poll_net,
                "oauth poll: parked grant carries no network pin (parked by a pre-pin node) — accepted"
            );
            PollNetVerdict::Deliver
        }
        Some(pinned) if pinned == poll_net => PollNetVerdict::Deliver,
        Some(pinned) => {
            tracing::warn!(
                state_prefix = %state_prefix(state_nonce),
                exchange_net = pinned,
                poll_net,
                mode = ?mode,
                "oauth poll: source network differs from the exchange"
            );
            if mode == PollNetPin::Enforce {
                PollNetVerdict::Refuse
            } else {
                PollNetVerdict::Deliver
            }
        }
    }
}

/// The initiating shell claims the OAuth sign-in result after the consent
/// page completed in the system browser. Responses mirror the exchange
/// response so the shell reuses its normal sign-in continuation:
/// 204 = not finished yet (or already expired — the shell stops polling on
/// its own deadline either way), 200 = JWT (one-shot, removed on read),
/// 403 = bad state/token pairing, or (W1-01) a poll from another network
/// than the exchange that parked the grant, 410 = the shell redeemed this
/// state itself (issue #16 W1-01 step 2) — nothing was ever parked for it.
pub async fn handle_oauth_poll(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PollRequest>,
) -> Response {
    // Shell origins only: the poll token is worthless to everyone else, but
    // there is no reason to serve this endpoint to arbitrary web origins.
    let origin = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !origin_is_shell(origin) {
        return oauth_error(StatusCode::FORBIDDEN, "origin not allowed");
    }

    if !is_valid_state_nonce(&req.state) {
        return oauth_error(StatusCode::BAD_REQUEST, "state must be 64 hexadecimal characters");
    }

    let Some(crypto) = state.crypto.as_ref() else {
        return internal_error_response();
    };

    // The poll token must decrypt to this exact state nonce. A wrong token
    // fails closed WITHOUT touching the parked grant: guessing is useless
    // and a failed attempt never burns a legitimately completed sign-in.
    // One check for both poll and exchange: the same seal comparison,
    // constant-time (issue #16, independent review).
    if !poll_token_matches(crypto, &req.poll_token, &req.state) {
        return oauth_error(StatusCode::FORBIDDEN, "poll token invalid");
    }

    match state.oauth_poll_grant.take(&req.state).await {
        Some(sealed) => {
            let plain = match crypto.decrypt(&sealed) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("oauth poll: unseal outcome: {e}");
                    return internal_error_response();
                }
            };
            // The parked payload is a kind-discriminated envelope: "login"
            // carries a JWT minted moments ago (decoded to rebuild the user
            // block without a DB round trip), "link" carries the settings
            // link completion the initiating shell refreshes its UI with.
            // A non-JSON payload is a LEGACY bare JWT — parked by a
            // pre-envelope omts (the grant store is DB-backed, so a rolling
            // upgrade can have an old node park while a new one serves this
            // poll). Re-interpret it as a login outcome instead of failing
            // closed on a grant this take() already consumed (codex review
            // 2026-11-14).
            let outcome: serde_json::Value = match serde_json::from_str(&plain) {
                Ok(v) => v,
                Err(_) => serde_json::json!({"kind": "login", "jwt_token": plain}),
            };
            // issue #16 W1-01 step 2: a state the shell redeemed itself has
            // nothing to claim — say so for good instead of "not finished".
            // The take above spent the marker, so it is parked again: a
            // state is redeemed once, and every later poll must keep hearing
            // the same answer.
            if outcome.get("kind").and_then(serde_json::Value::as_str) == Some(SHELL_CLOSED_KIND)
            {
                let pinned_net = outcome
                    .get("net")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Err(e) = park_poll_outcome(
                    state.as_ref(),
                    ParkTarget {
                        state_nonce: &req.state,
                        source_net: &pinned_net,
                    },
                    outcome.clone(),
                )
                .await
                {
                    tracing::warn!("oauth poll: restore shell-closed marker: {e}");
                }
                return oauth_error(StatusCode::GONE, "state redeemed directly");
            }
            if !state.oauth_allow_legacy_system_browser {
                return legacy_system_browser_disabled();
            }
            // issue #16 W1-01: the state + poll_token pair is all an
            // attacker needs to mint at init, so it cannot by itself prove
            // the poller is the device whose browser parked this grant. The
            // envelope's `net` pin ties the claim to the exchange's network.
            let poll_net = crate::net::source_net(&headers, &addr, state.trust_proxy);
            if check_poll_net(
                state.oauth_poll_net_pin,
                outcome.get("net").and_then(serde_json::Value::as_str),
                &poll_net,
                &req.state,
            ) == PollNetVerdict::Refuse
            {
                return oauth_error(StatusCode::FORBIDDEN, "poll origin mismatch");
            }
            match outcome.get("kind").and_then(serde_json::Value::as_str) {
                Some("account_disabled") => crate::handler_auth::account_disabled_response(),
                // system-browser link (issue #16 W1-01, codex r1): the
                // binding is only committed here, after the network pin.
                Some("link_pending") => claim_parked_link(state.as_ref(), &outcome).await,
                Some("link") => (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "status": "ok",
                        "purpose": "link",
                        "linked": true,
                        "provider_id": outcome.get("provider_id")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default(),
                    })),
                )
                    .into_response(),
                // Not-linked sign-in (system-browser): the shell stores the
                // claimable ticket and walks the sign-in-and-claim flow.
                // The ticket + nonce travel ONLY through this poll (the
                // poll token is the delivery credential), so the shell's
                // claim is as flow-bound as the SPA popup's.
                Some("login_not_linked") => {
                    let field = |k: &str| {
                        outcome
                            .get(k)
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                    };
                    if field("link_ticket").is_empty() || field("flow_nonce").is_empty() {
                        tracing::error!("oauth poll: malformed login_not_linked envelope");
                        return internal_error_response();
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "status": "ok",
                            "purpose": "login_not_linked",
                            "link_ticket": field("link_ticket"),
                            "flow_nonce": field("flow_nonce"),
                            "provider_id": field("provider_id"),
                            "external_username": field("external_username"),
                        })),
                    )
                        .into_response()
                }
                _ => {
                    let jwt_token = outcome
                        .get("jwt_token")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let claims = match state.jwt.validate(&jwt_token) {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::error!("oauth poll: parked jwt failed verification: {e}");
                            return internal_error_response();
                        }
                    };
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "jwt_token": jwt_token,
                            "user": {
                                "id": claims.user_id,
                                "username": claims.username,
                                "role": claims.role,
                            },
                        })),
                    )
                        .into_response()
                }
            }
        }
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

/// The one-shot link-ticket response for a verified-but-unlinked identity:
/// the visitor signs in (or signs up) on the SPA and claims the link without
/// a second provider round trip (the provider code is already spent).
///
/// gitea#24 S1: an AUTHENTICATED caller never receives a ticket. The ticket's
/// only consumer is the SPA's auto-claim, and the claim endpoint binds the
/// OAuth identity to whichever account holds the session — handing a ticket
/// to an already-logged-in browser is exactly the phished-callback account
/// takeover chain. Those callers are told to link via the settings flow
/// (purpose="link" states are user-bound server-side and stay safe).
async fn oauth_not_linked_response(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: &crate::oauth::OAuthUser,
    ctx: LoginExchangeCtx<'_>,
    delivery: Delivery<'_>,
) -> Response {
    tracing::warn!(
        "oauth exchange: no linked user for provider={} external_user_id={}",
        provider.id,
        remote_user.external_user_id
    );
    if ctx.caller.is_some() {
        tracing::warn!(
            "oauth exchange: authenticated caller got an unlinked identity — withholding link ticket"
        );
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "account not linked",
                "provider_id": provider.id,
                "link_hint": "authenticated_use_settings_link",
            })),
        )
            .into_response();
    }
    // gitea#24 S1 (claude review, superseded 2026-11-15): the old rationale
    // — "the callback page has no flow nonce, so a ticket minted here can
    // never be claimed" — predates the poll envelope. The shell now claims
    // not-linked outcomes through the poll credential, so the ticket (and
    // the nonce that gates its claim) can travel the SAME secret channel:
    // the poll token is the only claim credential, making the delivery as
    // flow-bound as the SPA popup's sessionStorage nonce. The browser the
    // callback page runs in still sees no ticket — it gets the manual_link
    // hint and hops back to the shell, which stores the ticket and walks
    // the sign-in-and-claim flow (2026-11-15 sg field report).
    //
    // issue #16 W1-01 step 2: a shell exchange is handed the ticket (with
    // the same server-minted nonce) right here. Its caller proved the poll
    // token, so this response is exactly as flow-bound as the parked
    // envelope would have been — and the browser that finished the consent
    // never saw any of it.
    if !matches!(delivery, Delivery::Response) {
        use rand::Rng;
        let mut buf = [0u8; 32];
        rand::rng().fill_bytes(&mut buf);
        let nonce: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
        let ticket_ctx = LoginExchangeCtx {
            caller: None,
            flow_nonce: Some(&nonce),
        };
        let ticket = match issue_link_ticket(state, provider, remote_user, ticket_ctx).await {
            Ok(ticket) => ticket,
            Err(e) => {
                // An unpersisted ticket is unredeemable: fail the exchange
                // (audited as `error`) instead of parking a not-linked
                // outcome whose ticket could never be claimed (issue #16
                // codex r2).
                tracing::error!("oauth exchange: put not-linked link ticket: {e}");
                return internal_error_response();
            }
        };
        if let Delivery::Park(park) = delivery {
            let outcome = serde_json::json!({
                "kind": "login_not_linked",
                "link_ticket": ticket,
                "flow_nonce": nonce,
                "provider_id": provider.id,
                "external_username": remote_user.external_username,
            });
            // Park BEFORE responding: a failed persist must surface as a
            // 5xx, not as a hop that strands the shell polling an empty slot.
            if let Err(e) = park_poll_outcome(state, park, outcome).await {
                tracing::error!("oauth exchange: park not-linked outcome: {e}");
                return internal_error_response();
            }
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "account not linked",
                    "provider_id": provider.id,
                    "link_hint": "manual_link",
                })),
            )
                .into_response();
        }
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "account not linked",
                "link_ticket": ticket,
                // The nonce recorded on the ticket: the shell's claim must
                // present it back (the same gate the parked envelope rides).
                "flow_nonce": nonce,
                "provider_id": provider.id,
                "external_username": remote_user.external_username,
            })),
        )
            .into_response();
    }
    let ticket = match issue_link_ticket(state, provider, remote_user, ctx).await {
        Ok(ticket) => ticket,
        Err(e) => {
            // Never hand out a ticket whose row was not stored — the
            // sign-in page's claim would fail with a generic error after
            // the user signed up (issue #16 codex r2).
            tracing::error!("oauth exchange: put link ticket: {e}");
            return internal_error_response();
        }
    };
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "account not linked",
            "link_ticket": ticket,
            "provider_id": provider.id,
            // Provider display name so the SPA's claim confirmation can show
            // WHICH identity would be linked before the user approves it
            // (gitea#24 S1). Same value the ticket itself stores.
            "external_username": remote_user.external_username,
        })),
    )
        .into_response()
}

/// Validate an org email for use as a local username. Accepts a trimmed,
/// single-`@` address with non-empty local and domain, no whitespace or
/// control characters, and within the `users.username VARCHAR(190)` limit.
/// This is a FORMAT check only — whether every member visible to the app
/// may auto-sign-up is an operator decision (docs/guides/oauth-dingtalk.md).
fn valid_org_email(raw: Option<String>) -> Option<String> {
    let email = raw?.trim().to_lowercase();
    if email.is_empty() || email.len() > 190 {
        return None;
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let mut parts = email.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    if local.is_empty() || domain.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(email)
}

/// DingTalk/Google: create the local account (username = org email) and bind
/// the OAuth identity in a single transaction, then hand control back to
/// `complete_oauth_exchange_login` for the shared JWT/cookie tail.
///
/// Security invariants (codex review):
/// - An org email already taken by ANY user is NOT auto-adopted: public
///   registration lets anyone squat a username without proving email
///   ownership, and silently binding would hand that account — possibly an
///   admin — to the OAuth holder. Conflicts fall back to the standard
///   link-ticket flow so the visitor binds through authenticated sign-in.
/// - On a unique-violation race (concurrent first sign-in / manual bind), we
///   re-read the authoritative link BY IDENTITY KEY (unionId) and take the
///   normal login path — never proceed on the username alone.
/// - Invalid/missing org email → 403 with a distinct message (usually the
///   DingTalk app lacks the "企业员工手机号信息和邮箱等个人信息" permission).
#[cfg(test)]
async fn complete_oauth_auto_create(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: crate::oauth::OAuthUser,
    set_browser_cookie: bool,
) -> Response {
    complete_oauth_auto_create_inner(
        state,
        provider,
        remote_user,
        set_browser_cookie,
        Delivery::Response,
        LoginExchangeCtx::default(),
    )
    .await
}

// Both the email pre-check and the insert can observe a competing login.
// Only the provider identity link proves ownership, regardless of email.
async fn resolve_oauth_creation_conflict(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: &crate::oauth::OAuthUser,
    set_browser_cookie: bool,
    delivery: Delivery<'_>,
    ctx: LoginExchangeCtx<'_>,
) -> Response {
    match state
        .store
        .get_user_by_oauth(&provider.id, &remote_user.external_user_id)
        .await
    {
        Ok(u) if u.status == "active" => {
            finish_oauth_login(state, &u, set_browser_cookie, delivery).await
        }
        Ok(_) => disabled_oauth_login(state, delivery).await,
        Err(omts_storage::StorageError::NotFound) => {
            oauth_not_linked_response(state, provider, remote_user, ctx, delivery).await
        }
        Err(e) => {
            tracing::error!("oauth auto-create: re-read link: {}", e);
            internal_error_response()
        }
    }
}

async fn complete_oauth_auto_create_inner(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: crate::oauth::OAuthUser,
    set_browser_cookie: bool,
    delivery: Delivery<'_>,
    ctx: LoginExchangeCtx<'_>,
) -> Response {
    let org_email = match valid_org_email(remote_user.org_email.clone()) {
        Some(email) => email,
        None => {
            tracing::warn!(
                provider_id = %provider.id,
                "oauth auto-create: {} identity has no usable email",
                provider.provider_type
            );
            let message = if provider.provider_type == "github" {
                "GitHub account has no verified primary email".to_string()
            } else {
                format!("{} account has no usable org email", provider.provider_type)
            };
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": message,
                })),
            )
                .into_response();
        }
    };

    match state.store.get_user_by_username(&org_email).await {
        Ok(_) => {
            return resolve_oauth_creation_conflict(
                state, provider, &remote_user, set_browser_cookie, delivery, ctx,
            ).await;
        }
        Err(omts_storage::StorageError::NotFound) => {}
        Err(e) => {
            tracing::error!("oauth auto-create: get_user_by_username: {}", e);
            return internal_error_response();
        }
    }

    let now = chrono::Utc::now();
    let user_id = uuid::Uuid::new_v4().to_string();
    let random_password = crate::auth::generate_random_password(24);
    let password_hash = match crate::auth::hash_password_bounded(state, &random_password).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            tracing::error!("oauth auto-create: hash password: {}", e);
            return internal_error_response();
        }
        Err(_) => {
            return oauth_error(StatusCode::TOO_MANY_REQUESTS, "server busy, please try again shortly");
        }
    };
    let display_name = remote_user
        .display_name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| org_email.clone());
    let approval_required = crate::handler_auth::registration_approval_required(state).await;
    let user = omt_common::models::User {
        id: user_id.clone(),
        username: org_email.clone(),
        display_name,
        email: org_email.clone(),
        password_hash,
        role: "user".to_string(),
        totp_secret_encrypted: String::new(),
        totp_enabled: false,
        status: if approval_required { crate::handler_auth::PENDING_APPROVAL } else { "active" }.to_string(),
        auth_version: 0,
        created_at: now,
        updated_at: now,
        file_relay_policy: None,
        file_relay_bps: None,
        p2p_relay_deny: false,
        last_login_at: None,
        disabled_at: None,
        inactivity_exempt: false,
        pending_recovery_hint: None,
    };
    let link = omt_common::models::UserOAuthLink {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: user_id.clone(),
        provider_id: provider.id.clone(),
        external_user_id: remote_user.external_user_id.clone(),
        external_username: remote_user.external_username.clone(),
        created_at: now,
    };
    if let Err(e) = state.store.create_user_and_oauth_link(&user, &link).await {
        if e.is_unique_violation() {
            return resolve_oauth_creation_conflict(
                state, provider, &remote_user, set_browser_cookie, delivery, ctx,
            ).await;
        }
        tracing::error!("oauth auto-create: create user + link: {}", e);
        return internal_error_response();
    }

    let _ = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: user_id.clone(),
            device_id: String::new(),
            action: "oauth_user_auto_created".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: serde_json::json!({
                "provider_id": &provider.id,
                "external_user_id": &remote_user.external_user_id,
                "approval_required": approval_required,
            })
            .to_string(),
            created_at: chrono::Utc::now(),
        })
        .await;

    if approval_required {
        return disabled_oauth_login(state, delivery).await;
    }
    finish_oauth_login(state, &user, set_browser_cookie, delivery).await
}

async fn complete_oauth_exchange_link(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    user_id: Option<String>,
    expected_auth_version: Option<u64>,
    remote_user: crate::oauth::OAuthUser,
    delivery: Delivery<'_>,
) -> Response {
    let user_id = match user_id {
        Some(id) => id,
        None => {
            return oauth_error(StatusCode::FORBIDDEN, "link state invalid");
        }
    };
    let expected_auth_version = match expected_auth_version {
        Some(version) => version,
        None => {
            return oauth_error(StatusCode::FORBIDDEN, "link session revoked");
        }
    };
    if !matches!(
        state.store.get_user_access(&user_id).await,
        Ok(user)
            if user.status == "active"
                && user.auth_version == expected_auth_version
    ) {
        return oauth_error(StatusCode::FORBIDDEN, "link session revoked");
    }
    match crate::oauth::oauth_user_allowed(provider, &remote_user) {
        Ok(true) => {}
        _ => {
            return oauth_error(StatusCode::FORBIDDEN, "account not allowed");
        }
    }

    let link = omt_common::models::UserOAuthLink {
        id: uuid::Uuid::new_v4().to_string(),
        user_id,
        provider_id: provider.id.clone(),
        external_user_id: remote_user.external_user_id,
        external_username: remote_user.external_username,
        created_at: chrono::Utc::now(),
    };

    // System-browser link flow (issue #16 W1-01, codex r1): the exchange ran
    // in the real browser — which, in the attack, is the VICTIM's, holding a
    // provider identity nobody has linked yet. Writing the row here would
    // bind it to the initiating account no matter what the poll decides, so
    // nothing is written: the verified identity and the initiating account
    // are parked instead, and only the poll that passes the network pin
    // commits the binding (`claim_parked_link`). Same completion marker as
    // the login flow's delivered_via:"poll" — nothing user-identifying
    // stays in that browser.
    //
    // `Delivery::Shell` (issue #16 W1-01 step 2) skips the parking: that
    // browser never redeemed anything — the code came back to the shell
    // that started the flow, which proved the poll token — so the binding
    // is written here for the initiating account like any in-page link.
    if let Delivery::Park(park) = delivery {
        let outcome = serde_json::json!({
            "kind": "link_pending",
            "provider_id": &link.provider_id,
            "external_user_id": &link.external_user_id,
            "external_username": &link.external_username,
            "user_id": &link.user_id,
            "auth_version": expected_auth_version,
        });
        if let Err(e) = park_poll_outcome(state, park, outcome).await {
            tracing::error!("oauth exchange: park pending link: {e}");
            return internal_error_response();
        }
        return (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "delivered_via": "poll"})),
        )
            .into_response();
    }

    match write_link_row(state, link, expected_auth_version).await {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "linked": true,
                "provider_id": provider.id,
            })),
        )
            .into_response(),
        Err(LinkWriteError::SessionRevoked) => oauth_error(StatusCode::FORBIDDEN, "link session revoked"),
        Err(LinkWriteError::ProviderUnavailable) => oauth_error(StatusCode::FORBIDDEN, "provider unavailable"),
        Err(LinkWriteError::AlreadyLinked) => oauth_error(StatusCode::CONFLICT, "OAuth account already linked"),
        Err(LinkWriteError::Storage(error)) => {
            tracing::error!("oauth exchange: create link: {error}");
            internal_error_response()
        }
    }
}

/// Why a link row was not written.
enum LinkWriteError {
    /// The initiating account is no longer active at `auth_version`.
    SessionRevoked,
    /// The provider no longer exists or is disabled (decided inside the
    /// binding's transaction, issue #16 codex r3).
    ProviderUnavailable,
    /// The provider identity is already linked to an account.
    AlreadyLinked,
    Storage(omts_storage::StorageError),
}

/// Insert the user ↔ provider identity binding, conditional on the provider
/// still existing and being enabled AND the initiating account still being
/// active at `auth_version` — both decided inside the storage transaction,
/// with the provider row locked (issue #16 codex r3: a separate provider
/// read left a window in which an admin's disable/delete committed between
/// the read and the write still produced a live binding). Shared by the
/// in-page link exchange and the system-browser poll claim. The ordinary
/// ticket claim still reads the provider on its own and writes with
/// `create_user_oauth_link_if_auth_current`: the same window is open there
/// (known, not closed yet — codex r4).
async fn write_link_row(
    state: &AppState,
    link: omt_common::models::UserOAuthLink,
    auth_version: u64,
) -> Result<(), LinkWriteError> {
    use omts_storage::LinkWriteOutcome;
    match state
        .store
        .create_user_oauth_link_if_provider_and_auth_current(&link, auth_version)
        .await
    {
        Ok(LinkWriteOutcome::Linked) => Ok(()),
        Ok(LinkWriteOutcome::ProviderUnavailable) => Err(LinkWriteError::ProviderUnavailable),
        Ok(LinkWriteOutcome::SessionRevoked) => Err(LinkWriteError::SessionRevoked),
        Err(error) if error.is_unique_violation() => Err(LinkWriteError::AlreadyLinked),
        Err(error) => Err(LinkWriteError::Storage(error)),
    }
}

/// Second half of a system-browser link (issue #16 W1-01, codex r1): the
/// poll passed the network pin, so the binding the browser consented to may
/// now be written for the account that started the flow. That account is
/// re-checked first — between exchange and claim it may have been disabled,
/// changed its password (`auth_version`) or been deleted — and the identity
/// may meanwhile have been linked elsewhere. The outcome is reported in the
/// link continuation's shape (`linked` plus a `reason` when it is false):
/// the exchange response in the other browser already said "return to the
/// app", so this poll is the only place the user can learn the outcome.
async fn claim_parked_link(state: &AppState, outcome: &serde_json::Value) -> Response {
    let field = |k: &str| {
        outcome
            .get(k)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    };
    let provider_id = field("provider_id");
    let Some(user_id) = outcome.get("user_id").and_then(serde_json::Value::as_str) else {
        tracing::error!("oauth poll: malformed link_pending envelope (user_id)");
        return internal_error_response();
    };
    let Some(auth_version) = outcome.get("auth_version").and_then(serde_json::Value::as_u64) else {
        tracing::error!("oauth poll: malformed link_pending envelope (auth_version)");
        return internal_error_response();
    };
    let external_user_id = field("external_user_id");
    let refuse = |reason: &'static str| ClaimedLink::Refused {
        user_id,
        provider_id,
        external_user_id,
        reason,
    };
    // A storage error means the claim could not be DECIDED (neither linked
    // nor refused). The envelope is consumed either way, so the 500 must
    // still leave an audit row with a fixed result (issue #16 codex r2).
    let fail = |result: &'static str| ClaimedLink::Failed {
        user_id,
        provider_id,
        external_user_id,
        result,
    };

    // The provider is NOT read here: whether it still exists and is enabled
    // is decided inside the binding's own transaction, with its row locked
    // (codex r2 asked for the re-check, codex r3 for closing the window
    // between an unlocked read and the write — see write_link_row).

    match state.store.get_user_access(user_id).await {
        Ok(user) if user.status == "active" && user.auth_version == auth_version => user,
        Ok(user) => {
            tracing::warn!(
                user_id,
                status = %user.status,
                "oauth poll: pending link refused — initiating account no longer active"
            );
            return answer_link_claim(state, refuse("session_revoked")).await;
        }
        Err(omts_storage::StorageError::NotFound) => {
            tracing::warn!(user_id, "oauth poll: pending link refused — initiating account gone");
            return answer_link_claim(state, refuse("session_revoked")).await;
        }
        Err(e) => {
            tracing::error!("oauth poll: pending link: re-read initiating account: {e}");
            return answer_link_claim(state, fail("storage_error")).await;
        }
    };

    let link = omt_common::models::UserOAuthLink {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        provider_id: provider_id.to_string(),
        external_user_id: external_user_id.to_string(),
        external_username: field("external_username").to_string(),
        created_at: chrono::Utc::now(),
    };
    match write_link_row(state, link, auth_version).await {
        Ok(()) => answer_link_claim(
            state,
            ClaimedLink::Linked {
                user_id,
                provider_id,
                external_user_id,
            },
        )
        .await,
        Err(LinkWriteError::ProviderUnavailable) => {
            tracing::warn!(provider_id, "oauth poll: pending link refused — provider gone or disabled");
            answer_link_claim(state, refuse("provider_unavailable")).await
        }
        Err(LinkWriteError::SessionRevoked) => {
            answer_link_claim(state, refuse("session_revoked")).await
        }
        Err(LinkWriteError::AlreadyLinked) => {
            answer_link_claim(state, refuse("already_linked")).await
        }
        Err(LinkWriteError::Storage(error)) => {
            tracing::error!("oauth poll: pending link: create link: {error}");
            answer_link_claim(state, fail("storage_error")).await
        }
    }
}

/// Outcome of a system-browser link claim, for the audit row and the poll
/// response.
enum ClaimedLink<'a> {
    Linked {
        user_id: &'a str,
        provider_id: &'a str,
        external_user_id: &'a str,
    },
    Refused {
        user_id: &'a str,
        provider_id: &'a str,
        external_user_id: &'a str,
        reason: &'static str,
    },
    /// Not decided: a storage error. Audited with its fixed `result`, then
    /// answered as a 500 (no `linked` answer either way).
    Failed {
        user_id: &'a str,
        provider_id: &'a str,
        external_user_id: &'a str,
        result: &'static str,
    },
}

/// Audit the claim and build its poll response: the link continuation's
/// shape, `linked` plus a `reason` when false.
async fn answer_link_claim(state: &AppState, claim: ClaimedLink<'_>) -> Response {
    let (user_id, provider_id, external_user_id, linked, result) = match &claim {
        ClaimedLink::Linked {
            user_id,
            provider_id,
            external_user_id,
        } => (*user_id, *provider_id, *external_user_id, true, "linked"),
        ClaimedLink::Refused {
            user_id,
            provider_id,
            external_user_id,
            reason,
        } => (*user_id, *provider_id, *external_user_id, false, *reason),
        ClaimedLink::Failed {
            user_id,
            provider_id,
            external_user_id,
            result,
        } => (*user_id, *provider_id, *external_user_id, false, *result),
    };
    let entry = omt_common::models::AuditEntry {
        id: 0,
        user_id: user_id.to_string(),
        device_id: String::new(),
        action: "oauth_system_browser_link_claim".to_string(),
        source_ip: String::new(),
        token_prefix: String::new(),
        details: serde_json::json!({
            "provider_id": provider_id,
            "external_user_id": external_user_id,
            "linked": linked,
            "result": result,
        })
        .to_string(),
        created_at: chrono::Utc::now(),
    };
    if let Err(e) = state.store.insert_audit(&entry).await {
        tracing::warn!("oauth poll: write link claim audit: {e}");
    }
    if let ClaimedLink::Failed { .. } = claim {
        return internal_error_response();
    }
    let mut body = serde_json::json!({
        "status": "ok",
        "purpose": "link",
        "linked": linked,
        "provider_id": provider_id,
    });
    if !linked {
        body["reason"] = serde_json::Value::String(result.to_string());
    }
    (StatusCode::OK, Json(body)).into_response()
}

/// Mint a one-shot `link_ticket` for a verified-but-unlinked OAuth identity.
/// Errors when the ticket row could not be stored — the ticket number is
/// then worthless and must not be handed out.
async fn issue_link_ticket(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    remote_user: &crate::oauth::OAuthUser,
    ctx: LoginExchangeCtx<'_>,
) -> Result<String, omts_storage::StorageError> {
    use rand::Rng;
    let mut buf = [0u8; 32];
    rand::rng().fill_bytes(&mut buf);
    let ticket: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    state
        .oauth_link_ticket_state
        .put_link_ticket(
            &ticket,
            &provider.id,
            &remote_user.external_user_id,
            &remote_user.external_username,
            ctx.flow_nonce,
        )
        .await?;
    Ok(ticket)
}

#[derive(Deserialize)]
pub struct OAuthLinkClaimRequest {
    pub link_ticket: String,
    /// Per-flow browser nonce the SPA stored before the OAuth redirect
    /// (gitea#24 S1). Must equal the value recorded on the ticket at
    /// exchange time — binds "who may claim" to "which tab started the
    /// flow", so a ticket phished into another tab cannot be claimed.
    #[serde(default)]
    pub flow_nonce: Option<String>,
    /// Username the confirmation modal showed (gitea#24 S1, codex review).
    /// Compared against the session's account: if the browser switched
    /// accounts between the confirmation and the click, refuse rather than
    /// bind to an account the user never confirmed. Empty = pre-S1 page.
    #[serde(default)]
    pub expected_account: String,
}

/// Trade a one-shot `link_ticket` (issued by a not-linked login exchange)
/// for an actual user-OAuth link. The caller must be authenticated — the
/// ticket binds the OAuth identity, the JWT decides whose account it lands
/// on. Same Origin allow-list as the exchange endpoint: a compromised
/// mirror must not be able to spend tickets it phished from visitors.
pub async fn handle_oauth_link_claim(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    headers: HeaderMap,
    Json(req): Json<OAuthLinkClaimRequest>,
) -> Response {
    let origin = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if origin.is_empty() {
        return oauth_error(StatusCode::FORBIDDEN, "origin required");
    }
    if req.link_ticket.trim().is_empty() {
        return oauth_error(StatusCode::BAD_REQUEST, "link_ticket required");
    }
    // Consume the ticket first (one-shot regardless of outcome below).
    let payload = match state
        .oauth_link_ticket_state
        .take_full(&req.link_ticket)
        .await
    {
        Some(p) => p,
        None => {
            return oauth_error(StatusCode::NOT_FOUND, "link ticket expired");
        }
    };
    let provider_id = payload.provider_id.clone().unwrap_or_default();
    if provider_id.is_empty() {
        return oauth_error(StatusCode::NOT_FOUND, "link ticket expired");
    }
    // gitea#24 S1: the claimer must be the browser tab that STARTED the
    // flow. The nonce was minted in that tab's sessionStorage, sent with
    // the exchange and recorded on the ticket; a tab that merely received
    // (or phished) the ticket holds a different (or no) nonce. Tickets
    // without a nonce were minted by pre-S1 pages and are refused outright.
    // Generic message — no oracle about which part mismatched.
    let claim_nonce = req.flow_nonce.as_deref().map(str::trim).unwrap_or("");
    let ticket_nonce = payload.flow_nonce.as_deref().unwrap_or("");
    if ticket_nonce.is_empty()
        || claim_nonce.is_empty()
        || !crate::auth::secure_compare(claim_nonce, ticket_nonce)
    {
        tracing::warn!(
            "oauth link claim: flow nonce mismatch — claim refused (ticket not from this browser context)"
        );
        return oauth_error(StatusCode::FORBIDDEN, "link ticket origin mismatch");
    }
    // Provider must still exist and be enabled — a ticket can outlive a
    // provider that was deleted or disabled after it was issued.
    let provider = match state.store.get_oauth_provider(&provider_id).await {
        Ok(p) if p.enabled => p,
        _ => {
            tracing::warn!(
                "oauth link claim: provider {} gone or disabled",
                provider_id
            );
            return oauth_error(StatusCode::NOT_FOUND, "provider unavailable");
        }
    };
    // Same origin gate as the exchange that issued the ticket.
    if !registered_exchange_origin(origin, &provider.redirect_uris.browser) {
        tracing::warn!("oauth link claim: origin {} not trusted", origin);
        return oauth_error(StatusCode::FORBIDDEN, "origin not allowed");
    }
    // The authenticated caller decides the target account — but if the SPA
    // pinned the account it showed in the confirmation modal, it must still
    // be the same one now (gitea#24 S1, codex review): a shared-cookie
    // account switch in another tab between modal and click must not
    // silently redirect the bind.
    if !req.expected_account.trim().is_empty()
        && !crate::auth::secure_compare(req.expected_account.trim(), &auth.username)
    {
        tracing::warn!(
            "oauth link claim: session account changed after confirmation — claim refused"
        );
        return oauth_error(StatusCode::FORBIDDEN, "account changed; confirm the link again");
    }
    let user = match state.store.get_user_access(&auth.user_id).await {
        Ok(u) if u.status == "active" => u,
        _ => {
            return oauth_error(StatusCode::FORBIDDEN, "account disabled");
        }
    };
    let link = omt_common::models::UserOAuthLink {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: user.id.clone(),
        provider_id: provider.id.clone(),
        external_user_id: payload.user_id.clone(),
        external_username: payload.external_username.clone().unwrap_or_default(),
        created_at: chrono::Utc::now(),
    };
    match state
        .store
        // Issue #210 S5: pass the JWT snapshot's auth_version, NOT the fresh
        // row's. Re-reading user.auth_version above would let a token that
        // was revoked AFTER middleware validation still bind a new OAuth
        // identity — the atomic check must compare against the version the
        // caller actually authenticated with. The fresh read stays for the
        // status check only (current account state gates the action).
        .create_user_oauth_link_if_auth_current(&link, auth.auth_version)
        .await
    {
        Ok(true) => {
            tracing::info!(
                user_id = %user.id,
                provider_id = %provider.id,
                "oauth link ticket claimed"
            );
            let _ = state
                .store
                .insert_audit(&omt_common::models::AuditEntry {
                    id: 0,
                    user_id: user.id.clone(),
                    device_id: String::new(),
                    action: "oauth_link_ticket_claimed".to_string(),
                    source_ip: String::new(),
                    token_prefix: String::new(),
                    details: serde_json::json!({
                        "provider_id": &provider.id,
                        "external_user_id": &payload.user_id,
                    })
                    .to_string(),
                    created_at: chrono::Utc::now(),
                })
                .await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "linked": true,
                    "provider_id": provider.id,
                })),
            )
                .into_response()
        }
        Ok(false) => oauth_error(StatusCode::FORBIDDEN, "link session revoked"),
        Err(error) => {
            if error.is_unique_violation() {
                return oauth_error(StatusCode::CONFLICT, "OAuth account already linked");
            }
            tracing::error!("oauth link claim: create link: {}", error);
            internal_error_response()
        }
    }
}

pub async fn handle_oauth_exchange(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ExchangeRequest>,
) -> Response {
    let origin = match headers.get("origin").and_then(|v| v.to_str().ok()) {
        Some(o) if !o.is_empty() => o,
        _ => return oauth_error(StatusCode::FORBIDDEN, "origin required"),
    };

    if req.provider_id.trim().is_empty()
        || req.code.trim().is_empty()
        || req.state.trim().is_empty()
    {
        return oauth_error(StatusCode::BAD_REQUEST, "provider_id, code, state required");
    }

    // Keep the state retryable until provider setup and shell checks pass.
    let provider = match state.store.get_oauth_provider(&req.provider_id).await {
        Ok(p) if p.enabled => p,
        _ => return oauth_error(StatusCode::FORBIDDEN, "provider unavailable"),
    };
    if !registered_exchange_origin(origin, &provider.redirect_uris.browser) {
        tracing::warn!("oauth exchange: origin {} not trusted for provider", origin);
        return oauth_error(StatusCode::FORBIDDEN, "origin not allowed");
    }
    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            tracing::error!("oauth exchange: crypto not configured");
            return internal_error_response();
        }
    };
    // Read before spending: a callback page without the shell's poll token
    // must leave the state available for the initiating shell.
    let source_net = crate::net::source_net(&headers, &addr, state.trust_proxy);
    let source_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let mut shell_token_verified = false;
    let peeked = if is_valid_state_nonce(&req.state) {
        match state.oauth_init_state_store.try_peek(&req.state).await {
            Ok(payload) => payload,
            Err(e) => {
                // Falling back to legacy exchange would spend a state we cannot classify.
                tracing::error!("oauth exchange: state peek failed: {e}");
                return internal_error_response();
            }
        }
    } else {
        None
    };
    let peeked = peeked
        .as_ref()
        .and_then(|payload| serde_json::from_str::<OAuthInitState>(&payload.user_id).ok());
    let registration_allowed = provider.provider_type == "github"
        && peeked.as_ref().is_some_and(|init| init.purpose == "login")
        && provider_registration_allowed(&state, &provider).await;
    let provider_impl =
        match crate::oauth::resolve_with_registration(&provider, crypto, registration_allowed) {
            Ok(provider) => provider,
            Err(error) => return resolve_error(error),
        };

    if let Some(init) = peeked.as_ref().filter(|init| {
        init.callback_target == "system-browser" && init.exchange_mode == EXCHANGE_MODE_SHELL
    }) {
        shell_token_verified = poll_token_matches(crypto, &req.poll_token, &req.state);
        // No token at all = the callback page's probe (or anyone without
        // it); a wrong one is a guess. Neither spends the state.
        if !shell_token_verified {
            let error = if req.poll_token.is_empty() && init.android_dev {
                ANDROID_DEV_HANDOFF_REQUIRED
            } else if req.poll_token.is_empty() {
                "handoff required"
            } else {
                "poll token invalid"
            };
            tracing::warn!("oauth exchange: shell-exchange state presented without a valid poll token — refusing");
            return refuse_shell_probe(
                state.as_ref(),
                &provider,
                init,
                &source_ip,
                &source_net,
                &req.state,
                error,
            )
            .await;
        }
        // The token proves the caller is the page that ran init — the
        // omta page inside an omtn shell. Redeem from nowhere else: not
        // even from the registered callback origin a browser page has.
        if !origin_is_shell(origin) {
            tracing::warn!(
                "oauth exchange: shell-exchange state presented from origin {origin} — refusing"
            );
            return refuse_shell_probe(
                state.as_ref(),
                &provider,
                init,
                &source_ip,
                &source_net,
                &req.state,
                "origin does not match callback target",
            )
            .await;
        }
    }

    let stored_init = match state.oauth_init_state_store.take(&req.state).await {
        Some(p) => p,
        None => return oauth_error(StatusCode::FORBIDDEN, "state invalid or expired"),
    };
    let (
        stored_provider,
        redirect_uri,
        callback_target,
        purpose,
        link_user_id,
        link_auth_version,
        expected_nonce_hash,
        exchange_mode,
    ) = match serde_json::from_str::<OAuthInitState>(&stored_init) {
        Ok(init) => (
            init.provider_id,
            init.redirect_uri,
            init.callback_target,
            init.purpose,
            init.user_id,
            init.auth_version,
            init.flow_nonce_hash,
            init.exchange_mode,
        ),
        // Compatibility with states created immediately before an omts
        // rolling upgrade, when only provider_id was stored.
        Err(_) => (
            stored_init,
            provider.redirect_uri.clone(),
            "browser".to_string(),
            "login".to_string(),
            None,
            None,
            String::new(),
            String::new(),
        ),
    };
    // The SPENT state is the authority on how it is redeemed; the read
    // above only decided whether a poll token was required first.
    let shell_exchange = exchange_mode == EXCHANGE_MODE_SHELL;
    // Audit every system-browser outcome after the spend, including refusals.
    let audit = callback_target == "system-browser";
    let audit_user_id = if audit { link_user_id.clone() } else { None };
    let finish = |response: Response| {
        let state = state.as_ref();
        let exchange = SystemBrowserExchange {
            provider: &provider,
            source_net: &source_net,
            state_nonce: &req.state,
            purpose: &purpose,
            user_id: audit_user_id.as_deref(),
            exchange_mode: if shell_exchange {
                EXCHANGE_MODE_SHELL
            } else {
                ""
            },
            source_ip: &source_ip,
        };
        async move {
            if audit {
                audit_system_browser_exchange(state, exchange, response).await
            } else {
                response
            }
        }
    };
    // Also reject legacy flows initiated before strict mode was enabled.
    if !state.oauth_allow_legacy_system_browser
        && callback_target == "system-browser"
        && !shell_exchange
    {
        return finish(legacy_system_browser_disabled()).await;
    }
    // Fail closed: a shell-exchange state reached the spend without its
    // poll token verified above. Not reachable through init (the read and
    // the spend see the same row); kept so the token can never be skipped
    // by a later change to the read.
    if shell_exchange && !shell_token_verified {
        return finish(oauth_error(StatusCode::FORBIDDEN, "poll token invalid")).await;
    }
    let delivery = match (callback_target.as_str(), shell_exchange) {
        ("system-browser", false) => Delivery::Park(ParkTarget {
            state_nonce: req.state.as_str(),
            source_net: &source_net,
        }),
        ("system-browser", true) => Delivery::Shell,
        _ => Delivery::Response,
    };
    if matches!(delivery, Delivery::Shell) {
        // The state is spent from here on, whatever happens below. Leave
        // the marker that makes a poll for it answer 410 instead of "not
        // finished" until the poller gives up. Advisory: a failed write
        // only costs that answer, never the exchange.
        if let Err(e) = park_poll_outcome(
            state.as_ref(),
            ParkTarget {
                state_nonce: req.state.as_str(),
                source_net: &source_net,
            },
            serde_json::json!({"kind": SHELL_CLOSED_KIND}),
        )
        .await
        {
            tracing::warn!("oauth exchange: mark shell-exchange state closed: {e}");
        }
    }
    if stored_provider != req.provider_id {
        return finish(oauth_error(
            StatusCode::FORBIDDEN,
            "state/provider mismatch",
        ))
        .await;
    }
    // Verify the initiating tab before spending the provider code or issuing a ticket.
    if !expected_nonce_hash.is_empty() {
        let provided = req.flow_nonce.as_deref().map(str::trim).unwrap_or("");
        let provided_hash = flow_nonce_digest(provided);
        if !crate::auth::secure_compare(&provided_hash, &expected_nonce_hash) {
            tracing::warn!("oauth exchange: flow nonce does not match the state seal — refusing");
            return finish(oauth_error(StatusCode::FORBIDDEN, "state/flow mismatch")).await;
        }
    } else if purpose == "login" && callback_target != "system-browser" {
        // Retired unsealed login states cannot safely issue a cross-tab link ticket.
        tracing::warn!(
            "oauth exchange: unsealed login state refused (pre-upgrade leftover, target {})",
            callback_target
        );
        return finish(oauth_error(StatusCode::FORBIDDEN, "state/flow mismatch")).await;
    }
    // A shell-exchange state already passed its own, stricter origin rule
    // before the spend (shell origins only — see above).
    if !shell_exchange && !origin_matches_callback_target(origin, &callback_target, &redirect_uri) {
        tracing::warn!(
            "oauth exchange: origin {} does not match callback target {}",
            origin,
            callback_target
        );
        return finish(oauth_error(
            StatusCode::FORBIDDEN,
            "origin does not match callback target",
        ))
        .await;
    }

    let remote_user = match provider_impl.exchange_code(&req.code, &redirect_uri).await {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("oauth exchange: provider rejected code: {}", e);
            return finish(provider_error_response(&e)).await;
        }
    };

    let response = if purpose == "link" {
        // An unsealed in-page link has neither a tab nonce nor a shell
        // credential. Require the initiating session, including its version.
        if matches!(delivery, Delivery::Response) && expected_nonce_hash.is_empty() {
            match authenticated_caller(state.as_ref(), &headers).await {
                Some(caller)
                    if Some(&caller.user_id) == link_user_id.as_ref()
                        && Some(caller.auth_version) == link_auth_version => {}
                _ => {
                    tracing::warn!(
                        "oauth exchange: unsealed link state redeemed without the initiating session — refusing"
                    );
                    return oauth_error(
                        StatusCode::FORBIDDEN,
                        "link flow not bound to this session",
                    );
                }
            }
        }
        complete_oauth_exchange_link(
            state.as_ref(),
            &provider,
            link_user_id,
            link_auth_version,
            remote_user,
            delivery,
        )
        .await
    } else if let Some(reauth_purpose) = purpose.strip_prefix("reauth:") {
        // Sensitive-operation reauth (#215-3): issue a purpose-bound one-shot
        // grant when the exchanged identity maps to a link of the user the
        // challenge was minted for. Identity-to-account verification and
        // grant minting live in handler_account.
        complete_oauth_exchange_reauth(
            state.as_ref(),
            &provider,
            link_user_id,
            reauth_purpose,
            remote_user,
        )
        .await
    } else {
        // Authenticated browsers cannot claim a ticket. A direct shell
        // exchange has no browser session to check.
        let caller = if matches!(delivery, Delivery::Shell) {
            None
        } else {
            optional_browser_auth_user(state.as_ref(), &headers).await
        };
        if caller.is_some() {
            tracing::info!("oauth exchange: caller holds a valid session cookie (identity withheld from ticket path)");
        }
        let ctx = LoginExchangeCtx {
            caller: caller.as_ref(),
            flow_nonce: req.flow_nonce.as_deref(),
        };
        complete_oauth_exchange_login_inner(
            state.as_ref(),
            &provider,
            remote_user,
            callback_target == "browser",
            delivery,
            ctx,
        )
        .await
    };
    finish(response).await
}

/// What a system-browser exchange audit row describes.
struct SystemBrowserExchange<'a> {
    provider: &'a omt_common::models::OAuthProvider,
    /// Proxy-aware caller address (same derivation as the rate-limit keys).
    source_ip: &'a str,
    /// The network pinned into the parked envelope.
    source_net: &'a str,
    state_nonce: &'a str,
    purpose: &'a str,
    /// Only known for link states; a login's account lives inside the
    /// parked envelope.
    user_id: Option<&'a str>,
    /// `EXCHANGE_MODE_SHELL` when the shell redeemed the state itself, empty
    /// for the callback-page exchange (issue #16 W1-01 step 2).
    exchange_mode: &'a str,
}

/// Bounded outcome of a system-browser exchange, for its audit row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExchangeOutcome {
    /// The state was minted for another provider.
    ProviderMismatch,
    /// The exchange Origin is not the state's callback target.
    OriginRejected,
    /// Nonce seal mismatch / pre-upgrade unsealed state.
    StateRejected,
    /// The provider rejected the code, was unreachable or misconfigured.
    ProviderExchangeFailed,
    /// A login JWT or a pending link was parked for the poll.
    Parked,
    /// Verified identity without an account: the link ticket was parked.
    TicketParked,
    /// Allow-list, account status or link-session refusal.
    AccountRefused,
    /// The identity is already linked to an account.
    AlreadyLinked,
    /// issue #16 W1-01 step 2: a shell-exchange state was presented without
    /// its poll token — the callback page is told to hand code + state to
    /// the shell. The state is NOT spent.
    HandoffRequired,
    /// issue #16 W1-01 step 2: a wrong poll token for a shell-exchange
    /// state. The state is NOT spent.
    PollTokenRejected,
    /// issue #16 W1-01 step 2: the shell redeemed the state itself and the
    /// login JWT went out in the response.
    Delivered,
    /// issue #16 W1-01 step 2: the shell redeemed a link; the binding was
    /// written right here.
    Linked,
    /// issue #16 W1-01 step 2: the shell redeemed a not-linked sign-in; the
    /// ticket went out in the response.
    TicketDelivered,
    /// Anything else (5xx, unexpected shape).
    Error,
}

impl ExchangeOutcome {
    fn name(self) -> &'static str {
        match self {
            Self::ProviderMismatch => "provider_mismatch",
            Self::OriginRejected => "origin_rejected",
            Self::StateRejected => "state_rejected",
            Self::ProviderExchangeFailed => "provider_exchange_failed",
            Self::Parked => "parked",
            Self::TicketParked => "ticket_parked",
            Self::AccountRefused => "account_refused",
            Self::AlreadyLinked => "already_linked",
            Self::HandoffRequired => "handoff_required",
            Self::PollTokenRejected => "poll_token_rejected",
            Self::Delivered => "delivered",
            Self::Linked => "linked",
            Self::TicketDelivered => "ticket_delivered",
            Self::Error => "error",
        }
    }
}

/// Classify an exchange by its response. Every handler on this path answers
/// with small JSON bodies whose `error` / `link_hint` / `delivered_via`
/// strings are stable contracts with the callback page, so the status plus
/// those fields identify the outcome.
fn classify_exchange_outcome(
    status: StatusCode,
    body: Option<&serde_json::Value>,
) -> ExchangeOutcome {
    let Some(body) = body else {
        return ExchangeOutcome::Error;
    };
    let text = |key: &str| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    };
    match status {
        StatusCode::OK if body.get("delivered_via").is_some() => ExchangeOutcome::Parked,
        StatusCode::OK if body.get("jwt_token").is_some() => ExchangeOutcome::Delivered,
        StatusCode::OK if body.get("linked") == Some(&serde_json::Value::Bool(true)) => {
            ExchangeOutcome::Linked
        }
        StatusCode::CONFLICT => ExchangeOutcome::AlreadyLinked,
        StatusCode::BAD_GATEWAY => ExchangeOutcome::ProviderExchangeFailed,
        StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST => match text("error") {
            "state/provider mismatch" => ExchangeOutcome::ProviderMismatch,
            "state/flow mismatch" | "state invalid or expired" => ExchangeOutcome::StateRejected,
            "origin does not match callback target" => ExchangeOutcome::OriginRejected,
            "handoff required" | ANDROID_DEV_HANDOFF_REQUIRED => ExchangeOutcome::HandoffRequired,
            "poll token invalid" => ExchangeOutcome::PollTokenRejected,
            "provider misconfigured" | "code invalid" | "upstream unavailable" => {
                ExchangeOutcome::ProviderExchangeFailed
            }
            // A ticket in the body went to the caller (the shell); the
            // bare manual_link hint means it was parked for the poll.
            "account not linked" if body.get("link_ticket").is_some() => {
                ExchangeOutcome::TicketDelivered
            }
            _ if text("link_hint") == "manual_link" => ExchangeOutcome::TicketParked,
            _ => ExchangeOutcome::AccountRefused,
        },
        _ => ExchangeOutcome::Error,
    }
}

/// Audit row for a system-browser exchange: provider, purpose, the address
/// and network it came from, the state prefix (the key the poll-side
/// "poll origin mismatch" warning carries, so a refused claim can be tied
/// back to the exchange that parked the grant) and the classified outcome.
/// Written for EVERY exit past the state parse. The response is buffered
/// to classify it and returned byte-for-byte.
async fn audit_system_browser_exchange(
    state: &AppState,
    ex: SystemBrowserExchange<'_>,
    response: Response,
) -> Response {
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(e) => {
            // Unreachable for the in-memory JSON bodies this handler
            // builds; fail loudly rather than hand back a truncated body.
            tracing::error!("oauth exchange: read response for audit: {e}");
            return internal_error_response();
        }
    };
    let outcome = classify_exchange_outcome(
        parts.status,
        serde_json::from_slice::<serde_json::Value>(&bytes).ok().as_ref(),
    );
    let entry = omt_common::models::AuditEntry {
        id: 0,
        user_id: ex.user_id.unwrap_or_default().to_string(),
        device_id: String::new(),
        action: "oauth_system_browser_exchange".to_string(),
        source_ip: ex.source_ip.to_string(),
        token_prefix: String::new(),
        details: serde_json::json!({
            "provider_id": ex.provider.id,
            "provider_type": ex.provider.provider_type,
            "purpose": ex.purpose,
            "exchange_mode": ex.exchange_mode,
            "source_net": ex.source_net,
            "state_prefix": state_prefix(ex.state_nonce),
            "status": parts.status.as_u16(),
            "result": outcome.name(),
        })
        .to_string(),
        created_at: chrono::Utc::now(),
    };
    if let Err(e) = state.store.insert_audit(&entry).await {
        tracing::warn!("oauth exchange: write system-browser exchange audit: {e}");
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

/// Audit a refusal of a shell-exchange state that was decided BEFORE the
/// state was spent (issue #16 W1-01 step 2): the caller had no valid poll
/// token, or was not an omtn shell page. `init` is what the read of the
/// state said; `error` is the stable code the callback page branches on.
async fn refuse_shell_probe(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    init: &OAuthInitState,
    source_ip: &str,
    source_net: &str,
    state_nonce: &str,
    error: &str,
) -> Response {
    audit_system_browser_exchange(
        state,
        SystemBrowserExchange {
            provider,
            source_ip,
            source_net,
            state_nonce,
            purpose: &init.purpose,
            user_id: init.user_id.as_deref(),
            exchange_mode: EXCHANGE_MODE_SHELL,
        },
        oauth_error(StatusCode::FORBIDDEN, error),
    )
    .await
}

/// Best-effort identity of the exchanging browser from the same-site
/// session cookie (the deployment's name, see `cookie::session_cookie_name`).
/// The exchange endpoint is intentionally anonymous, so this never fails the
/// request — it only feeds the S1 gate that withholds link tickets from
/// authenticated callers. A missing, malformed, expired or revoked cookie
/// resolves to `None`, and so does a name that appears twice on any
/// `Cookie` field (issue #16 B1-05), as in the request middleware.
async fn optional_browser_auth_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<crate::auth::AuthUser> {
    let token = crate::cookie::session_cookie_from_headers(headers, state.session_cookie_name())
        .ok()?
        .filter(|token| !token.is_empty())?
        .to_string();
    crate::auth::authenticate_jwt(state, &token).await
}

/// Identity of the caller from an `Authorization: Bearer` header (how the
/// omta shell calls omts) or, failing that, the same-site session cookie —
/// same order as the JWT middleware. `None` when neither carries a valid
/// token.
async fn authenticated_caller(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<crate::auth::AuthUser> {
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return crate::auth::authenticate_jwt(state, token).await;
    }
    optional_browser_auth_user(state, headers).await
}

#[cfg(test)]
mod tests {
    use super::post_exchange_tests::response_json;
    use super::*;

    #[test]
    fn state_nonce_is_64_hex_chars() {
        let n = generate_state_nonce();
        assert_eq!(n.len(), 64);
        assert!(n.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[tokio::test]
    async fn provider_error_response_classifies_dingtalk_prefixes_with_detail() {
        // permission → 403 + detail (the SPA's actionable-copy source).
        let detail = "dingtalk:permission: users/me: status 403 Forbidden: code=Forbidden.AccessDenied message=no permission";
        let resp = provider_error_response(detail);
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let v = response_json(resp).await;
        assert_eq!(v["error"], "provider misconfigured");
        assert_eq!(v["detail"], detail);

        // upstream → 502; code → 403; both classified.
        assert_eq!(
            provider_error_response("dingtalk:upstream: x: status 502").status(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            provider_error_response("dingtalk:code: user token exchange: status 400").status(),
            StatusCode::FORBIDDEN
        );

        // Detail is capped at 300 chars.
        let long = format!("dingtalk:permission: {}", "x".repeat(1000));
        let v = response_json(provider_error_response(&long)).await;
        assert_eq!(v["detail"].as_str().unwrap().chars().count(), 300);

        // Non-dingtalk providers stay detail-free (generic string, not leaked).
        let v = response_json(provider_error_response("github: some legacy failure text")).await;
        assert_eq!(v["error"], "code invalid");
        assert!(v.get("detail").is_none());
    }

    #[tokio::test]
    async fn transport_failures_map_to_upstream_unavailable_for_all_providers() {
        // omtn#3: a feishu exchange died on the way to the provider (proxy
        // blip) and surfaced as "code invalid" — the copy told the user the
        // code was already used when a retry would have fixed it.
        let v = response_json(provider_error_response(
            "token exchange request: error sending request for url (https://open.feishu.cn/open-apis/authen/v2/oauth/token)",
        )).await;
        assert_eq!(v["error"], "upstream unavailable");
        assert!(v.get("detail").is_none());
        // Provider-answered failures (the code WAS judged) stay "code invalid".
        let v = response_json(provider_error_response(
            "token exchange: status 400, body: {\"error\":\"invalid_code\"}",
        ))
        .await;
        assert_eq!(v["error"], "code invalid");
        // The classified dingtalk/google prefixes keep their own mapping.
        let v = response_json(provider_error_response("dingtalk:upstream:timeout")).await;
        assert_eq!(v["error"], "upstream unavailable");
    }

    #[test]
    fn state_nonces_are_unique() {
        let a = generate_state_nonce();
        let b = generate_state_nonce();
        assert_ne!(a, b, "two nonces must differ");
    }

    #[test]
    fn exchange_origin_is_bound_to_callback_target() {
        assert!(origin_matches_callback_target(
            "https://static.example",
            "browser",
            "https://static.example/oauth-callback/github"
        ));
        assert!(!origin_matches_callback_target(
            "https://tauri.localhost",
            "browser",
            "https://static.example/oauth-callback/github"
        ));
        assert!(origin_matches_callback_target(
            "tauri://localhost",
            "desktop",
            "https://static.example/oauth-callback/github"
        ));
        assert!(!origin_matches_callback_target(
            "https://static.example",
            "desktop",
            "https://static.example/oauth-callback/github"
        ));
        assert!(origin_matches_callback_target(
            "http://tauri.localhost",
            "android",
            "https://static.example/oauth-callback/github"
        ));
    }

    #[test]
    fn only_shell_and_registered_candidates_bypass_the_extra_origin_list() {
        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
        ] {
            assert!(registered_exchange_origin(origin, &[]), "{origin}");
        }
        assert!(!registered_exchange_origin("https://evil.example", &[]));
        let single = ["https://static.example/omt/oauth-callback/github".to_string()];
        assert!(registered_exchange_origin(
            "https://static.example",
            &single
        ));
        assert!(!registered_exchange_origin("https://evil.example", &single));

        let candidates = [
            "https://main.example/omt/oauth-callback/github".to_string(),
            "https://mirror-b.example/omt/oauth-callback/github".to_string(),
            "https://mirror-c.example:8443/omt/oauth-callback/github".to_string(),
        ];
        for origin in [
            "https://main.example",
            "https://mirror-b.example",
            "https://mirror-c.example:8443",
        ] {
            assert!(registered_exchange_origin(origin, &candidates), "{origin}");
        }
        for origin in [
            "https://unregistered.example",
            "https://mirror-c.example",
            "http://main.example",
        ] {
            assert!(!registered_exchange_origin(origin, &candidates), "{origin}");
        }
    }

    #[test]
    fn select_redirect_uri_matches_origin_else_first() {
        let candidates = [
            "https://main.example/omt/oauth-callback/feishu".to_string(),
            "https://mirror.example/omt/oauth-callback/feishu".to_string(),
        ];
        assert_eq!(
            select_redirect_uri(&candidates, Some("https://mirror.example")),
            Some("https://mirror.example/omt/oauth-callback/feishu".to_string())
        );
        for origin in [None, Some("https://other.example"), Some("null"), Some("")] {
            assert_eq!(
                select_redirect_uri(&candidates, origin).as_deref(),
                Some("https://main.example/omt/oauth-callback/feishu"),
                "{origin:?}"
            );
        }
        // unparseable candidate is skipped, not fatal
        let with_bad = [
            "::not a url::".to_string(),
            "https://mirror.example/omt/oauth-callback/feishu".to_string(),
        ];
        assert_eq!(
            select_redirect_uri(&with_bad, Some("https://mirror.example")),
            Some("https://mirror.example/omt/oauth-callback/feishu".to_string())
        );
        assert_eq!(select_redirect_uri(&[], None), None);
    }

    #[test]
    fn request_origin_filters_null_and_empty() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(request_origin(&headers), None);
        headers.insert(
            axum::http::header::ORIGIN,
            axum::http::HeaderValue::from_static("null"),
        );
        assert_eq!(request_origin(&headers), None);
        headers.insert(
            axum::http::header::ORIGIN,
            axum::http::HeaderValue::from_static("https://mirror.example"),
        );
        assert_eq!(
            request_origin(&headers),
            Some("https://mirror.example".to_string())
        );
    }
}

#[cfg(test)]
mod post_exchange_tests {
    use super::*;
    use axum::body::to_bytes;

    use crate::oauth::OAuthUser;
    use crate::test_utils::{test_server, test_server_with_flags, TestServer, TestServerFlags};
    use omt_common::models::{OAuthProvider, User, UserOAuthLink};
    use omts_storage::StorageError;

    fn provider(display_name: &str, config_json: &str) -> OAuthProvider {
        let kind = display_name.to_ascii_lowercase();
        OAuthProvider {
            display_name: display_name.into(),
            app_id: "client-id".into(),
            app_secret_encrypted: "unused".into(),
            config_json: config_json.into(),
            ..omts_storage::test_support::provider(
                &format!("{kind}-main"),
                &kind,
                "https://app.example.com/oauth/callback",
                chrono::Utc::now(),
            )
        }
    }

    pub(super) fn remote_user(external_user_id: &str, external_username: &str) -> OAuthUser {
        OAuthUser {
            external_user_id: external_user_id.to_string(),
            external_username: external_username.to_string(),
            display_name: None,
            org_email: None,
        }
    }

    pub(super) async fn seed_user(
        store: &omts_storage::Store,
        user_id: &str,
        username: &str,
    ) -> User {
        static HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            crate::auth::hash_password("password").expect("hash password")
        });
        let now = chrono::Utc::now();
        let user = User {
            password_hash: HASH.clone(),
            ..omts_storage::test_support::user(user_id, username, now)
        };
        store.create_user(&user).await.expect("create user");
        user
    }

    pub(super) async fn seed_link(
        store: &omts_storage::Store,
        provider_id: &str,
        user_id: &str,
        external_user_id: &str,
        external_username: &str,
    ) {
        let link = UserOAuthLink {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            provider_id: provider_id.to_string(),
            external_user_id: external_user_id.to_string(),
            external_username: external_username.to_string(),
            created_at: chrono::Utc::now(),
        };
        store
            .create_user_oauth_link(&link)
            .await
            .expect("create oauth link");
    }

    pub(super) async fn response_json(resp: Response) -> serde_json::Value {
        let body = to_bytes(resp.into_body(), 65536).await.expect("read body");
        serde_json::from_slice(&body).expect("json body")
    }

    #[tokio::test]
    async fn unlinked_github_login_is_account_not_linked_even_with_open_registration_enabled() {
        let srv = test_server().await;
        srv.state
            .store
            .set_config("open_registration", "1")
            .await
            .expect("set open registration");

        let resp = complete_oauth_exchange_login(
            srv.state.as_ref(),
            &provider("GitHub", "{}"),
            remote_user("gh-unlinked", "octocat"),
            false,
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not linked");
    }

    #[tokio::test]
    async fn disallowed_github_login_is_rejected_before_account_lookup() {
        let srv = test_server().await;
        let provider = provider(
            "GitHub",
            r#"{"allowed_users":[{"type":"login","value":"allowed-user"}]}"#,
        );
        let user = seed_user(&srv.state.store, "user-github-linked", "linked-user").await;
        seed_link(
            &srv.state.store,
            &provider.id,
            &user.id,
            "gh-linked",
            "blocked-user",
        )
        .await;

        let resp = complete_oauth_exchange_login_with_nonce(
            srv.state.as_ref(),
            &provider,
            remote_user("gh-linked", "blocked-user"),
            false,
            TEST_FLOW_NONCE,
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not allowed");
    }

    #[tokio::test]
    async fn browser_oauth_uses_one_unambiguous_session_cookie_for_the_deployment() {
        for (https, name, other) in [
            (false, "jwt_token", "__Host-jwt_token"),
            (true, "__Host-jwt_token", "jwt_token"),
        ] {
            let srv = test_server_with_flags(TestServerFlags {
                https_frontend: Some(https),
                ..Default::default()
            })
            .await;
            let provider = provider("GitHub", "{}");
            let user = seed_user(&srv.state.store, "user-browser-oauth", "browser-user").await;
            seed_link(
                &srv.state.store,
                &provider.id,
                &user.id,
                "gh-browser",
                &user.username,
            )
            .await;
            let response = complete_oauth_exchange_login(
                &srv.state,
                &provider,
                remote_user("gh-browser", &user.username),
                true,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let mut cookies = response
                .headers()
                .get_all(axum::http::header::SET_COOKIE)
                .iter();
            let cookie = cookies.next().expect("OAuth cookie").to_str().unwrap();
            assert!(cookies.next().is_none(), "expected a single session cookie");
            let mut parts = cookie.split("; ");
            let named = parts.next().unwrap();
            let (actual, jwt) = named.split_once('=').unwrap();
            assert_eq!(actual, name);
            let attributes: Vec<_> = parts.collect();
            for required in ["Path=/", "SameSite=Strict", "HttpOnly", "Max-Age=3600"] {
                assert!(
                    attributes.contains(&required),
                    "missing {required} in {attributes:?}"
                );
            }
            assert_eq!(attributes.contains(&"Secure"), https);
            assert!(!attributes.iter().any(|s| s.starts_with("Domain=")));

            // Use the issued cookie in one field, a later field, and duplicate fields.
            let other_cookie = format!("{other}={jwt}");
            let duplicate = format!("{named}; {named}");
            let expected = Some(user.id.as_str());
            for (fields, account) in [
                (vec![named], expected),
                (vec![&other_cookie], None),
                (vec![&duplicate], None),
                (vec!["theme=dark", "lang=zh", named], expected),
                (vec![named, "theme=dark", named], None),
                (
                    vec!["jwt_token=legacy", named],
                    if https { expected } else { None },
                ),
            ] {
                let mut headers = HeaderMap::new();
                for field in fields {
                    headers.append(axum::http::header::COOKIE, field.parse().unwrap());
                }
                let auth = optional_browser_auth_user(&srv.state, &headers).await;
                assert_eq!(
                    auth.as_ref().map(|a| a.user_id.as_str()),
                    account,
                    "https={https}"
                );
            }
        }
    }

    #[tokio::test]
    async fn native_oauth_login_keeps_bearer_response_without_cookie() {
        let srv = test_server().await;
        let provider = provider("GitHub", "{}");
        let user = seed_user(&srv.state.store, "user-native-oauth", "native-user").await;
        seed_link(
            &srv.state.store,
            &provider.id,
            &user.id,
            "gh-native",
            "native-user",
        )
        .await;

        let response = complete_oauth_exchange_login_with_nonce(
            srv.state.as_ref(),
            &provider,
            remote_user("gh-native", "native-user"),
            false,
            TEST_FLOW_NONCE,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .is_none());
        let body = response_json(response).await;
        assert!(body["jwt_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty()));
    }

    async fn github_server() -> (TestServer, OAuthProvider) {
        let srv = test_server().await;
        let provider = provider("GitHub", "{}");
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .unwrap();
        (srv, provider)
    }

    #[tokio::test]
    async fn json_link_exchange_binds_remote_identity_to_initiating_user() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-link-json", "link-user").await;

        let response = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("gh-json-link", "octocat"),
            Delivery::Response,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["linked"], true);
        let linked_user = srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "gh-json-link")
            .await
            .expect("linked user");
        assert_eq!(linked_user.id, user.id);
    }

    #[tokio::test]
    async fn json_link_exchange_rejects_revoked_auth_version() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-revoked-link", "revoked-link").await;
        srv.state
            .store
            .update_user_password(&user.id, "replacement-hash")
            .await
            .expect("bump auth version");

        let response = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id),
            Some(user.auth_version),
            remote_user("gh-revoked-link", "octocat"),
            Delivery::Response,
        )
        .await;

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "gh-revoked-link")
            .await
            .is_err());
    }

    const SHELL: &str = "tauri://localhost";
    pub(super) const TEST_FLOW_NONCE: &str =
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

    async fn complete_oauth_exchange_login_with_nonce(
        state: &AppState,
        provider: &omt_common::models::OAuthProvider,
        remote_user: OAuthUser,
        set_browser_cookie: bool,
        flow_nonce: &str,
    ) -> Response {
        complete_oauth_exchange_login_inner(
            state,
            provider,
            remote_user,
            set_browser_cookie,
            Delivery::Response,
            LoginExchangeCtx {
                caller: None,
                flow_nonce: Some(flow_nonce),
            },
        )
        .await
    }

    pub(super) async fn claim_ticket(
        srv: &TestServer,
        ticket: &str,
        user: &User,
        origin: &str,
        flow_nonce: &str,
    ) -> (StatusCode, serde_json::Value) {
        let resp = handle_oauth_link_claim(
            axum::extract::State(std::sync::Arc::clone(&srv.state)),
            axum::Extension(crate::auth::AuthUser {
                user_id: user.id.clone(),
                username: user.username.clone(),
                role: user.role.clone(),
                auth_version: user.auth_version,
            }),
            [(
                axum::http::header::ORIGIN,
                axum::http::header::HeaderValue::from_str(origin).unwrap(),
            )]
            .into_iter()
            .collect(),
            Json(OAuthLinkClaimRequest {
                link_ticket: ticket.to_string(),
                flow_nonce: Some(flow_nonce.to_string()),
                expected_account: String::new(),
            }),
        )
        .await;
        let status = resp.status();
        (status, response_json(resp).await)
    }

    async fn unlinked_ticket(
        srv: &TestServer,
        provider: &OAuthProvider,
        external_id: &str,
        username: &str,
        nonce: Option<&str>,
    ) -> String {
        let resp = complete_oauth_exchange_login_inner(
            &srv.state,
            provider,
            remote_user(external_id, username),
            false,
            Delivery::Response,
            LoginExchangeCtx {
                caller: None,
                flow_nonce: nonce,
            },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not linked");
        let ticket = body["link_ticket"].as_str().expect("ticket");
        assert_eq!(ticket.len(), 64);
        ticket.to_owned()
    }

    #[tokio::test]
    async fn unlinked_login_issues_a_one_shot_ticket() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-claim", "claimant").await;
        let ticket = unlinked_ticket(
            &srv,
            &provider,
            "gh-ticket",
            "octocat",
            Some(TEST_FLOW_NONCE),
        )
        .await;

        let (status, body) = claim_ticket(&srv, &ticket, &user, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["linked"], true);
        let linked = srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "gh-ticket")
            .await
            .unwrap();
        assert_eq!(linked.id, user.id);

        let (status, body) = claim_ticket(&srv, &ticket, &user, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"], "link ticket expired");
    }

    #[tokio::test]
    async fn link_ticket_claim_rejected_after_session_revocation() {
        let (srv, provider) = github_server().await;
        let store = &srv.state.store;
        let user = seed_user(store, "user-revoked", "revoked").await;
        let issue = || {
            unlinked_ticket(
                &srv,
                &provider,
                "gh-revoked",
                "revoked",
                Some(TEST_FLOW_NONCE),
            )
        };
        let ticket = issue().await;

        // Revoke between JWT validation and the final write. Only a fresh session can bind.
        store.revoke_user_sessions(&user.id).await.unwrap();
        let (status, body) = claim_ticket(&srv, &ticket, &user, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"], "link session revoked");
        assert!(matches!(
            store.get_user_by_oauth(&provider.id, "gh-revoked").await,
            Err(StorageError::NotFound)
        ));

        let fresh = store.get_user_by_id(&user.id).await.unwrap();
        assert_ne!(fresh.auth_version, user.auth_version);
        let (status, body) =
            claim_ticket(&srv, &issue().await, &fresh, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["linked"], true);
    }

    #[tokio::test]
    async fn claim_consumes_tickets_with_missing_or_mismatched_flow_nonce() {
        let (srv, provider) = github_server().await;
        let other = "a".repeat(64);
        for (id, username, issued, presented) in [
            ("gh-nonce0", "nonce0", None, TEST_FLOW_NONCE),
            ("gh-nonceX", "nonceX", Some(TEST_FLOW_NONCE), other.as_str()),
        ] {
            let user = seed_user(&srv.state.store, &format!("user-{username}"), username).await;
            let ticket = unlinked_ticket(&srv, &provider, id, username, issued).await;
            let (status, body) = claim_ticket(&srv, &ticket, &user, SHELL, presented).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{id}: {body}");
            assert_eq!(body["error"], "link ticket origin mismatch");

            let (status, body) = claim_ticket(&srv, &ticket, &user, SHELL, TEST_FLOW_NONCE).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {body}");
            assert!(matches!(
                srv.state.store.get_user_by_oauth(&provider.id, id).await,
                Err(StorageError::NotFound)
            ));
        }
    }

    // The main page would auto-claim a ticket for the signed-in account.
    #[tokio::test]
    async fn authenticated_caller_gets_no_link_ticket() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-authed", "authed").await;

        let resp = oauth_not_linked_response(
            srv.state.as_ref(),
            &provider,
            &remote_user("gh-authed", "authed"),
            LoginExchangeCtx {
                caller: Some(&crate::auth::AuthUser {
                    user_id: user.id.clone(),
                    username: "authed".to_string(),
                    role: "user".to_string(),
                    auth_version: user.auth_version,
                }),
                flow_nonce: Some(TEST_FLOW_NONCE),
            },
            Delivery::Response,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not linked");
        assert_eq!(body["link_hint"], "authenticated_use_settings_link");
        assert!(
            body.get("link_ticket").is_none(),
            "no ticket may be issued to an authenticated caller"
        );
    }

    #[tokio::test]
    async fn link_ticket_cannot_be_spent_across_kinds() {
        let srv = test_server().await;
        let user = seed_user(&srv.state.store, "user-kind", "kind").await;
        // A state nonce stored in the INIT bucket must not be claimable as a
        // link ticket (kind namespaces are isolated in oauth_states).
        let state = generate_state_nonce();
        srv.state.oauth_init_state_store.put(&state, &user.id).await;
        let (status, _) = claim_ticket(&srv, &state, &user, SHELL, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn link_ticket_conflict_when_identity_already_linked() {
        let (srv, provider) = github_server().await;
        let owner = seed_user(&srv.state.store, "user-owner", "owner").await;
        let other = seed_user(&srv.state.store, "user-other", "other").await;
        seed_link(
            &srv.state.store,
            &provider.id,
            &owner.id,
            "gh-taken",
            "taken",
        )
        .await;

        let resp = complete_oauth_exchange_login_with_nonce(
            srv.state.as_ref(),
            &provider,
            remote_user("gh-taken", "taken"),
            false,
            TEST_FLOW_NONCE,
        )
        .await;
        // Already linked → straight login, no ticket path.
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert!(body["jwt_token"].is_string());
        assert!(body.get("link_ticket").is_none());

        // But a genuinely unlinked identity claimed onto an account while the
        // identity got linked to someone else in between → 409.
        let ticket =
            unlinked_ticket(&srv, &provider, "gh-race", "race", Some(TEST_FLOW_NONCE)).await;
        seed_link(&srv.state.store, &provider.id, &other.id, "gh-race", "race").await;
        let (status, conflict) = claim_ticket(&srv, &ticket, &owner, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(conflict["error"], "OAuth account already linked");
    }

    #[tokio::test]
    async fn link_ticket_claim_rejects_off_allowlist_origin() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-orig", "origin").await;

        let ticket =
            unlinked_ticket(&srv, &provider, "gh-orig", "orig", Some(TEST_FLOW_NONCE)).await;

        let (status, err) = claim_ticket(
            &srv,
            &ticket,
            &user,
            "https://evil.example",
            TEST_FLOW_NONCE,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
        assert_eq!(err["error"], "origin not allowed");
    }

    #[tokio::test]
    async fn link_ticket_claim_rejects_provider_deleted_after_issue() {
        let (srv, provider) = github_server().await;
        let user = seed_user(&srv.state.store, "user-gone", "gone").await;

        let ticket =
            unlinked_ticket(&srv, &provider, "gh-gone", "gone", Some(TEST_FLOW_NONCE)).await;

        // Provider removed after the ticket was issued.
        srv.state
            .store
            .delete_oauth_provider(&provider.id)
            .await
            .expect("delete provider");

        let (status, err) = claim_ticket(&srv, &ticket, &user, SHELL, TEST_FLOW_NONCE).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
        assert_eq!(err["error"], "provider unavailable");
    }

    fn dt_remote_user(external_user_id: &str, org_email: &str) -> OAuthUser {
        OAuthUser {
            external_user_id: external_user_id.to_string(),
            external_username: external_user_id.to_string(),
            display_name: Some("张三".to_string()),
            org_email: Some(org_email.to_string()),
        }
    }

    async fn test_server_with_provider_registration() -> TestServer {
        let srv = test_server().await;
        srv.state
            .store
            .set_configs(&[
                (crate::handler_auth::OPEN_REGISTRATION, "1".to_string()),
                (
                    crate::handler_auth::PROVIDER_REGISTRATION_ENABLED,
                    "1".to_string(),
                ),
            ])
            .await
            .unwrap();
        srv
    }

    const AUTO_CREATE: &str = r#"{"auto_create_user":true}"#;

    #[tokio::test]
    async fn auto_create_uses_org_email_and_binds_the_provider_identity() {
        let srv = test_server_with_provider_registration().await;
        let store = &srv.state.store;
        for (provider, remote, email, display) in [
            (
                provider("DingTalk", AUTO_CREATE),
                dt_remote_user("union-1", "Alice@Corp.Test"),
                "alice@corp.test",
                "张三",
            ),
            (
                provider("Google", AUTO_CREATE),
                google_remote_user("sub-1", "User@Example.com"),
                "user@example.com",
                "Google User",
            ),
        ] {
            let id = remote.external_user_id.clone();
            let resp = complete_oauth_exchange_login(&srv.state, &provider, remote, false).await;
            assert_eq!(resp.status(), StatusCode::OK, "{}", provider.id);
            let body = response_json(resp).await;
            assert!(body["jwt_token"].as_str().is_some_and(|t| !t.is_empty()));
            assert_eq!(body["user"]["username"], email);
            let user = store.get_user_by_username(email).await.unwrap();
            assert_eq!(user.email, email);
            assert_eq!(user.display_name, display);
            assert_eq!(user.status, "active");
            assert!(!user.password_hash.is_empty());
            let linked = store.get_user_by_oauth(&provider.id, &id).await.unwrap();
            assert_eq!(linked.id, user.id);
            let audit = store.list_audit(&user.id, 10).await.unwrap();
            assert!(
                audit.iter().any(|e| e.action == "oauth_user_auto_created"),
                "{audit:?}"
            );
        }
    }

    async fn expect_ticket_without_link(
        srv: &TestServer,
        provider: &OAuthProvider,
        remote: OAuthUser,
    ) {
        let id = remote.external_user_id.clone();
        let resp = complete_oauth_exchange_login(&srv.state, provider, remote, false).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{id}");
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not linked");
        assert_eq!(body["link_ticket"].as_str().unwrap().len(), 64);
        assert!(matches!(
            srv.state.store.get_user_by_oauth(&provider.id, &id).await,
            Err(StorageError::NotFound)
        ));
    }

    #[tokio::test]
    async fn disabled_auto_create_and_occupied_usernames_require_a_link_ticket() {
        let srv = test_server_with_provider_registration().await;
        let store = &srv.state.store;
        for (name, disabled, occupied) in [
            (
                "DingTalk",
                dt_remote_user("union-3", "alice@corp.test"),
                dt_remote_user("union-2", "alice@corp.test"),
            ),
            (
                "Google",
                google_remote_user("sub-3", "user@example.com"),
                google_remote_user("sub-2", "user@example.com"),
            ),
        ] {
            let email = occupied.org_email.as_deref().unwrap();
            expect_ticket_without_link(&srv, &provider(name, "{}"), disabled).await;
            assert!(matches!(
                store.get_user_by_username(email).await,
                Err(StorageError::NotFound)
            ));

            seed_user(store, &format!("owner-{name}"), email).await;
            expect_ticket_without_link(&srv, &provider(name, AUTO_CREATE), occupied).await;
        }
    }

    #[tokio::test]
    async fn auto_create_rejects_invalid_org_email() {
        let srv = test_server_with_provider_registration().await;
        for provider in [
            provider("DingTalk", AUTO_CREATE),
            provider("Google", AUTO_CREATE),
        ] {
            for bad in [
                None,
                Some("not-an-email"),
                Some("has space@corp.test"),
                Some("two@@corp.test"),
            ] {
                let mut remote = match provider.provider_type.as_str() {
                    "google" => remote_user("sub-4", "sub-4"),
                    _ => OAuthUser {
                        display_name: Some("X".into()),
                        ..remote_user(&format!("union-{}", bad.unwrap_or("none")), "x")
                    },
                };
                remote.org_email = bad.map(str::to_owned);
                let resp =
                    complete_oauth_exchange_login(&srv.state, &provider, remote, false).await;
                assert_eq!(
                    resp.status(),
                    StatusCode::FORBIDDEN,
                    "{} {bad:?}",
                    provider.id
                );
                let body = response_json(resp).await;
                assert_eq!(
                    body["error"],
                    format!("{} account has no usable org email", provider.provider_type),
                    "org_email={bad:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn dingtalk_auto_create_existing_link_to_disabled_user_is_forbidden() {
        let srv = test_server_with_provider_registration().await;
        let provider = provider("DingTalk", AUTO_CREATE);
        let user = seed_user(&srv.state.store, "user-disabled", "disabled-dt").await;
        srv.state
            .store
            .update_user_status(&user.id, "disabled")
            .await
            .expect("disable");
        seed_link(
            &srv.state.store,
            &provider.id,
            &user.id,
            "union-dead",
            "dead",
        )
        .await;

        let resp = complete_oauth_exchange_login(
            srv.state.as_ref(),
            &provider,
            dt_remote_user("union-dead", "alice@corp.test"),
            false,
        )
        .await;

        // Already-linked identity is looked up before auto-create fires.
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account disabled");
    }

    #[tokio::test]
    async fn auto_create_rechecks_identity_when_another_login_committed_before_email_lookup() {
        let srv = test_server_with_provider_registration().await;
        let provider = provider("DingTalk", AUTO_CREATE);
        let identity = || dt_remote_user("union-first", "same@corp.test");
        let first = complete_oauth_exchange_login(&srv.state, &provider, identity(), false).await;
        assert_eq!(first.status(), StatusCode::OK);
        let owner = response_json(first).await;

        // The second request already missed the link before the first committed.
        let second = complete_oauth_auto_create(&srv.state, &provider, identity(), false).await;
        assert_eq!(second.status(), StatusCode::OK);
        assert_eq!(response_json(second).await["user"]["id"], owner["user"]["id"]);
        expect_ticket_without_link(
            &srv, &provider, dt_remote_user("other-union", "same@corp.test"),
        ).await;
    }

    #[tokio::test]
    async fn dingtalk_auto_create_concurrent_sign_ins_produce_single_account() {
        let srv = test_server_with_provider_registration().await;
        let provider = provider("DingTalk", AUTO_CREATE);

        // Both contenders must find the account bound to this unionId.
        let users_before = srv.state.store.count_users().await.unwrap();
        let login = || {
            complete_oauth_exchange_login(
                &srv.state,
                &provider,
                dt_remote_user("union-race", "alice@corp.test"),
                false,
            )
        };
        let (a, b) = tokio::join!(login(), login());

        let (status_a, body_a) = (a.status(), response_json(a).await);
        let (status_b, body_b) = (b.status(), response_json(b).await);
        assert_eq!(status_a, StatusCode::OK, "{body_a}");
        assert_eq!(status_b, StatusCode::OK, "{body_b}");
        assert_eq!(
            body_a["user"]["id"], body_b["user"]["id"],
            "both sign-ins must converge on one account: {body_a} {body_b}"
        );

        assert_eq!(
            srv.state.store.count_users().await.unwrap(),
            users_before + 1
        );
        let user = srv
            .state
            .store
            .get_user_by_username("alice@corp.test")
            .await
            .expect("auto-created user");
        let linked = srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "union-race")
            .await
            .expect("link row");
        assert_eq!(linked.id, user.id);
        assert_eq!(body_a["user"]["id"], user.id);
        assert_eq!(user.status, "active");
    }

    fn google_remote_user(sub: &str, email: &str) -> OAuthUser {
        OAuthUser {
            external_user_id: sub.to_string(),
            external_username: email.to_string(),
            display_name: Some("Google User".to_string()),
            org_email: Some(email.to_string()),
        }
    }

    #[tokio::test]
    async fn google_auto_create_blocked_by_allowed_domains() {
        let srv = test_server_with_provider_registration().await;
        let provider = provider(
            "Google",
            r#"{"auto_create_user":true,"allowed_domains":["corp.test"]}"#,
        );

        let resp = complete_oauth_exchange_login(
            srv.state.as_ref(),
            &provider,
            google_remote_user("sub-5", "alice@gmail.com"),
            false,
        )
        .await;

        // Domain allow-list rejects the identity before any account work.
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not allowed");
        assert!(srv
            .state
            .store
            .get_user_by_username("alice@gmail.com")
            .await
            .is_err());
        assert!(srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "sub-5")
            .await
            .is_err());
    }
}

#[cfg(test)]
mod http_tests {
    use crate::test_utils::{
        test_server, test_server_with_crypto, test_server_with_flags, TestServer, TestServerFlags,
    };

    use serde_json::{json, Value};

    const TEST_CRYPTO_SECRET: &str = "test-crypto-secret-for-oauth-tests";
    const TEST_ORIGIN: &str = "https://app.example.com";

    async fn proxy_server() -> TestServer {
        test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_owned()),
            trust_proxy: Some(true),
            ..Default::default()
        })
        .await
    }

    async fn provider_server(id: &str) -> TestServer {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_provider(&srv, id, true).await;
        srv
    }

    async fn seed_provider(srv: &TestServer, id: &str, enabled: bool) {
        let store = &srv.state.store;
        let crypto = srv.state.crypto.as_ref().expect("server crypto");
        let now = chrono::Utc::now();
        let app_secret_encrypted = crypto.encrypt("test-app-secret").expect("encrypt");
        let provider = omt_common::models::OAuthProvider {
            display_name: "Test Feishu".to_string(),
            app_id: "test-app-id".to_string(),
            app_secret_encrypted,
            enabled,
            ..omts_storage::test_support::provider(
                id,
                "feishu",
                "https://app.example.com/callback",
                now,
            )
        };
        store
            .create_oauth_provider(&provider)
            .await
            .expect("create_oauth_provider");
    }

    /// Seed the oauth_allowed_origins config key.
    async fn seed_allowed_origins(store: &omts_storage::Store, origins_csv: &str) {
        store
            .set_config("oauth_allowed_origins", origins_csv)
            .await
            .expect("set_config");
    }

    async fn oauth_post(
        srv: &TestServer,
        operation: &str,
        origin: Option<&str>,
        body: Value,
    ) -> reqwest::Response {
        let mut req = srv
            .no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/{operation}", srv.url()))
            .json(&body);
        if let Some(origin) = origin {
            req = req.header("origin", origin);
        }
        req.send().await.expect("OAuth request")
    }

    async fn init_ok(srv: &TestServer, origin: Option<&str>, body: Value) -> Value {
        let resp = oauth_post(srv, "init", origin, body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        json(resp).await
    }

    async fn rejected(resp: reqwest::Response, status: StatusCode, reason: &str) {
        assert_eq!(resp.status(), status, "{reason}");
        assert!(!resp.headers().contains_key("set-cookie"), "{reason}");
        let body = json(resp).await;
        assert_eq!(body["error"], reason);
        assert!(body.get("jwt_token").is_none());
    }

    #[tokio::test]
    async fn init_issues_a_state_until_the_public_bucket_is_drained() {
        let srv = provider_server("feishu").await;
        let request = json!({"provider_id": "feishu", "flow_nonce": "e".repeat(64)});
        let body = init_ok(&srv, None, request.clone()).await;
        let state = body["state"].as_str().unwrap();
        assert_eq!(state.len(), 64);
        assert!(state.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(body["authorize_url"]
            .as_str()
            .unwrap()
            .starts_with("https://"));

        srv.state
            .oauth_public_limit
            .set_bucket_for_test("127.0.0.1", i32::MIN / 2);
        let resp = oauth_post(&srv, "init", None, request).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn init_picks_browser_candidate_matching_request_origin() {
        let srv = provider_server("feishu").await;
        let store = &srv.state.store;
        let mut provider = store.get_oauth_provider("feishu").await.unwrap();
        let main = "https://main.example.test/omt/oauth-callback/feishu";
        let mirror = "https://mirror.example.test/omt/oauth-callback/feishu";
        provider.redirect_uris.browser = vec![main.into(), mirror.into()];
        provider.redirect_uri = main.into();
        store.update_oauth_provider(&provider).await.unwrap();
        for (origin, expected) in [
            (Some("https://mirror.example.test"), mirror),
            (None, main),
            (Some("https://unregistered.example.test"), main),
        ] {
            let body = init_ok(
                &srv,
                origin,
                json!({
                    "provider_id": "feishu",
                    "flow_nonce": "e".repeat(64),
                }),
            )
            .await;
            assert_eq!(body["callback_url"], expected, "{origin:?}");
            let url = url::Url::parse(body["authorize_url"].as_str().unwrap()).unwrap();
            assert!(
                url.query_pairs()
                    .any(|(key, value)| key == "redirect_uri" && value == expected),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn init_uses_shared_callback_until_native_callback_is_registered() {
        let srv = provider_server("feishu").await;
        let store = &srv.state.store;
        let mut provider = store.get_oauth_provider("feishu").await.unwrap();
        let shared = "https://static.example.test/oauth-callback/feishu";
        let native = "https://tauri.localhost/oauth-callback/feishu";
        provider.redirect_uris.browser = vec![shared.into()];

        for (target, supported, registered, supplied, expected) in [
            ("desktop", false, false, "a", shared),
            ("android", true, false, "c", shared),
            ("android", false, true, "d", shared),
            ("android", true, true, "b", native),
            ("ios", true, true, "f", native),
        ] {
            provider.native_callback_supported = supported;
            provider.native_callback_registered = registered;
            store.update_oauth_provider(&provider).await.unwrap();
            let state = supplied.repeat(64);
            let body = init_ok(
                &srv,
                None,
                json!({
                    "provider_id": "feishu",
                    "callback_target": target,
                    "state": state,
                    "flow_nonce": "e".repeat(64),
                }),
            )
            .await;
            assert_eq!(body["state"], state);
            assert_eq!(body["callback_target"], target);
            assert_eq!(body["callback_url"], expected);
            let url = url::Url::parse(body["authorize_url"].as_str().unwrap()).unwrap();
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(query["state"], state);
            assert_eq!(query["redirect_uri"], expected);
        }
    }

    #[tokio::test]
    async fn init_rejects_invalid_inputs_and_unavailable_providers() {
        let srv = provider_server("feishu").await;
        seed_provider(&srv, "google", true).await;
        seed_provider(&srv, "feishu-disabled", false).await;
        for (mut body, status, error) in [
            (
                json!({"provider_id":"feishu", "state":"attacker-controlled"}),
                StatusCode::BAD_REQUEST,
                "state must be 64 hexadecimal characters",
            ),
            (
                json!({"provider_id":"feishu", "callback_target":"smoke-signal"}),
                StatusCode::BAD_REQUEST,
                "invalid callback target",
            ),
            (
                json!({"provider_id":"google", "callback_target":"system-browser", "state":"a".repeat(64)}),
                StatusCode::BAD_REQUEST,
                "state must be empty for system-browser",
            ),
            (
                json!({"provider_id":"feishu-disabled"}),
                StatusCode::FORBIDDEN,
                "provider disabled",
            ),
        ] {
            body["flow_nonce"] = json!("e".repeat(64));
            rejected(oauth_post(&srv, "init", None, body).await, status, error).await;
        }
    }

    #[tokio::test]
    async fn init_poll_token_is_system_browser_only() {
        let srv = provider_server("feishu").await;
        for target in ["desktop", "android", "ios", "browser"] {
            let body = init_ok(
                &srv,
                None,
                json!({
                    "provider_id": "feishu",
                    "callback_target": target,
                    "flow_nonce": "e".repeat(64),
                }),
            )
            .await;
            assert_eq!(body["poll_token"], "", "{target}");
        }
    }

    #[tokio::test]
    async fn missing_provider_and_origin_are_rejected_even_without_crypto() {
        let srv = test_server().await;
        let missing = json!({"provider_id":"does-not-exist","flow_nonce":"e".repeat(64)});
        let resp = oauth_post(&srv, "init", None, missing).await;
        rejected(resp, StatusCode::NOT_FOUND, "provider not found").await;
        let request = json!({"provider_id":"feishu", "code":"code", "state":"state"});
        let resp = oauth_post(&srv, "exchange", None, request).await;
        rejected(resp, StatusCode::FORBIDDEN, "origin required").await;
    }

    #[tokio::test]
    async fn exchange_rejects_an_untrusted_origin_before_state_lookup() {
        let request = json!({"provider_id":"feishu", "code":"code", "state":"state"});
        let srv = provider_server("feishu").await;
        seed_allowed_origins(&srv.state.store, "https://other.example.com").await;
        let allowed = oauth_post(
            &srv,
            "exchange",
            Some("https://other.example.com"),
            request.clone(),
        )
        .await;
        rejected(allowed, StatusCode::FORBIDDEN, "origin not allowed").await;
        let resp = oauth_post(
            &srv,
            "exchange",
            Some("https://attacker.example.com"),
            request,
        )
        .await;
        rejected(resp, StatusCode::FORBIDDEN, "origin not allowed").await;
    }

    #[tokio::test]
    async fn exchange_rejects_unknown_spent_and_cross_provider_states() {
        let srv = provider_server("feishu").await;
        seed_provider(&srv, "other-provider", true).await;
        seed_allowed_origins(&srv.state.store, "https://other.example.com").await;
        let exchange = |body| oauth_post(&srv, "exchange", Some(TEST_ORIGIN), body);
        let bad =
            exchange(json!({"provider_id":"feishu", "code":"code", "state":"bogus-state"})).await;
        rejected(bad, StatusCode::FORBIDDEN, "state invalid or expired").await;

        let init = init_ok(
            &srv,
            None,
            json!({"provider_id":"feishu", "flow_nonce":"e".repeat(64)}),
        )
        .await;
        let request = json!({"provider_id":"feishu", "code":"dummy-code", "state":init["state"]});
        for reason in ["state/flow mismatch", "state invalid or expired"] {
            rejected(
                exchange(request.clone()).await,
                StatusCode::FORBIDDEN,
                reason,
            )
            .await;
        }

        // Before the JSON format, a state stored only the provider ID.
        let state = generate_state_nonce();
        srv.state
            .oauth_init_state_store
            .try_put(&state, "feishu")
            .await
            .unwrap();
        let resp =
            exchange(json!({"provider_id":"other-provider", "code":"code", "state":state})).await;
        rejected(resp, StatusCode::FORBIDDEN, "state/provider mismatch").await;
    }

    #[tokio::test]
    async fn legacy_login_obeys_web_ui_flag() {
        for (enabled, expected) in [(false, StatusCode::NOT_FOUND), (true, StatusCode::FOUND)] {
            let srv = test_server_with_flags(TestServerFlags {
                legacy_web_ui: Some(enabled),
                ..Default::default()
            })
            .await;
            let resp = crate::test_utils::api_get(&srv, "/login", "").await;
            assert_eq!(resp.status(), expected, "legacy_web_ui={enabled}");
        }
    }

    // system-browser poll flow

    use axum::extract::ConnectInfo as ExtractConnectInfo;
    use axum::extract::State as ExtractState;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::Response;
    use axum::Json;
    use std::net::{IpAddr, SocketAddr};

    use super::{
        check_poll_net, classify_exchange_outcome, complete_oauth_exchange_link,
        complete_oauth_exchange_login_inner, generate_state_nonce, handle_oauth_poll, oauth_init,
        park_poll_outcome, Delivery, ExchangeOutcome, InitRequest, LoginExchangeCtx, ParkTarget,
        PollNetPin, PollNetVerdict, PollRequest,
    };
    use crate::server::AppState;

    use super::post_exchange_tests::{
        claim_ticket, remote_user, response_json, seed_link, seed_user, TEST_FLOW_NONCE,
    };

    /// Network key of the test server's loopback peer: what a poll sent
    /// through `poll_request` (and an exchange through the real stack
    /// without `X-Real-IP`) is keyed as.
    fn local_net() -> String {
        crate::net::net_key("127.0.0.1".parse().unwrap())
    }

    fn net_of(ip: &str) -> String {
        crate::net::net_key(ip.parse::<IpAddr>().unwrap())
    }

    /// Poll as the shell would (tauri origin), from `ip` — `None` = the
    /// loopback peer.
    async fn poll_request_from(
        state: &std::sync::Arc<AppState>,
        state_nonce: &str,
        poll_token: &str,
        ip: Option<IpAddr>,
    ) -> Response {
        let body = json!({"state": state_nonce, "poll_token": poll_token});
        let json: Json<PollRequest> = Json(serde_json::from_value(body).unwrap());
        let mut headers = HeaderMap::new();
        headers.insert("origin", "http://tauri.localhost".parse().unwrap());
        let peer = SocketAddr::new(ip.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)), 0);
        handle_oauth_poll(ExtractState(state.clone()), ExtractConnectInfo(peer), headers, json).await
    }

    async fn poll_request(
        state: &std::sync::Arc<AppState>,
        state_nonce: &str,
        poll_token: &str,
    ) -> Response {
        poll_request_from(state, state_nonce, poll_token, None).await
    }

    #[tokio::test]
    async fn poll_delivers_parked_jwt_once_and_rejects_wrong_tokens() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        let state_nonce = generate_state_nonce();
        let crypto = srv.state.crypto.as_ref().expect("server crypto");
        let poll_token = crypto
            .encrypt(&format!("omt-oauth-poll-v1:{state_nonce}"))
            .expect("seal");

        // Nothing parked yet: keep polling.
        let resp = poll_request(&srv.state, &state_nonce, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Park as the system-browser login tail would: a real, freshly
        // minted JWT (the handler verifies it before delivery), pinned to
        // the network the poll below comes from.
        let parked_jwt = srv
            .state
            .jwt
            .issue("user-1", "alice", "user", 0)
            .expect("issue");
        park_poll_outcome(
            &srv.state,
            ParkTarget {
                state_nonce: &state_nonce,
                source_net: &local_net(),
            },
            json!({"kind": "login", "jwt_token": parked_jwt}),
        )
        .await
        .expect("park grant");

        // Link outcomes park the same one-shot slot with their own envelope
        // kind; the poll answers in the link continuation's shape.
        let link_state = generate_state_nonce();
        let link_token = crypto
            .encrypt(&format!("omt-oauth-poll-v1:{link_state}"))
            .expect("seal");
        park_poll_outcome(
            &srv.state,
            ParkTarget {
                state_nonce: &link_state,
                source_net: &local_net(),
            },
            json!({"kind": "link", "linked": true, "provider_id": "google"}),
        )
        .await
        .expect("park link outcome");
        let resp = poll_request(&srv.state, &link_state, &link_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["purpose"], "link");
        assert_eq!(body["linked"], true);
        assert_eq!(body["provider_id"], "google");
        // One-shot: the second poll finds the slot empty.
        let resp = poll_request(&srv.state, &link_state, &link_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Wrong token: rejected WITHOUT burning the parked grant.
        let other_state = generate_state_nonce();
        let wrong_token = crypto
            .encrypt(&format!("omt-oauth-poll-v1:{other_state}"))
            .expect("seal");
        let resp = poll_request(&srv.state, &state_nonce, &wrong_token).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let resp = poll_request(&srv.state, &state_nonce, "garbage").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Correct token: 200 + the exact parked JWT…
        let resp = poll_request(&srv.state, &state_nonce, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = response_json(resp).await;
        assert_eq!(v["jwt_token"], parked_jwt);
        assert_eq!(v["user"]["id"], "user-1");
        assert_eq!(v["user"]["username"], "alice");

        // …and one-shot: the second claim finds nothing.
        let resp = poll_request(&srv.state, &state_nonce, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    /// The system-browser not-linked lifecycle (2026-11-15 sg field
    /// report): the callback page still gets the bare manual_link hint
    /// (no ticket lands in that browser), the initiating shell's poll
    /// delivers a claimable ticket with its server-minted flow nonce, and
    /// that nonce is exactly what the claim gate accepts — sign-in-and-
    /// claim works end to end without the SPA's flow nonce.
    #[tokio::test]
    async fn system_browser_not_linked_login_parks_ticket_and_claim_binds() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        // Feishu-shaped provider (no auto-create): exactly the sg field
        // scenario. seed_provider encrypts the secret so init can resolve.
        seed_provider(&srv, "feishu-main", true).await;

        let resp = oauth_init(
            srv.state.clone(),
            InitRequest {
                provider_id: "feishu-main".to_string(),
                callback_target: "system-browser".to_string(),
                state: String::new(),
                flow_nonce: String::new(),
                exchange_mode: String::new(),
                android_dev: false,
            },
            "login",
            None,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = response_json(resp).await;
        let state_nonce = v["state"].as_str().unwrap().to_string();
        let poll_token = v["poll_token"].as_str().unwrap().to_string();

        // The callback page's exchange: unauthenticated, no flow nonce
        // (the shell holds it — here it is simply absent).
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");
        let resp = complete_oauth_exchange_login_inner(
            srv.state.as_ref(),
            &provider,
            remote_user("sb-unlinked", "octocat"),
            false,
            Delivery::Park(ParkTarget {
                state_nonce: &state_nonce,
                source_net: &local_net(),
            }),
            LoginExchangeCtx {
                caller: None,
                flow_nonce: None,
            },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "account not linked");
        assert_eq!(body["link_hint"], "manual_link");
        assert!(
            body.get("link_ticket").is_none(),
            "the browser response must not carry the ticket"
        );

        // The shell's poll delivers ticket + nonce (one-shot).
        let resp = poll_request(&srv.state, &state_nonce, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["purpose"], "login_not_linked");
        assert_eq!(body["provider_id"], "feishu-main");
        let ticket = body["link_ticket"].as_str().expect("ticket").to_string();
        let envelope_nonce = body["flow_nonce"].as_str().expect("nonce").to_string();
        assert_eq!(ticket.len(), 64);
        assert_eq!(envelope_nonce.len(), 64);
        let resp = poll_request(&srv.state, &state_nonce, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Sign-in-and-claim: the envelope's nonce is what the gate takes.
        let user = seed_user(&srv.state.store, "user-sb-claim", "sb-claimant").await;
        let (status, body) = claim_ticket(
            &srv,
            &ticket,
            &user,
            "tauri://localhost",
            &envelope_nonce,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["linked"], true);
        let linked = srv
            .state
            .store
            .get_user_by_oauth("feishu-main", "sb-unlinked")
            .await
            .expect("link row");
        assert_eq!(linked.id, user.id);
    }

    /// Poll is shell-only: arbitrary web origins must not be able to sweep
    /// parked grants even if they obtain both the state and the token.
    #[tokio::test]
    async fn poll_rejects_non_shell_origins() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        let crypto = srv.state.crypto.as_ref().expect("server crypto");
        let state_nonce = generate_state_nonce();
        let poll_token = crypto
            .encrypt(&format!("omt-oauth-poll-v1:{state_nonce}"))
            .expect("seal");
        let body = json!({"state": state_nonce, "poll_token": poll_token});
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://evil.example".parse().unwrap());
        let resp = handle_oauth_poll(
            ExtractState(srv.state.clone()),
            ExtractConnectInfo(SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                0,
            )),
            headers,
            Json(serde_json::from_value(body).unwrap()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // issue #16 W1-01: a parked grant is pinned to the exchange's network

    fn poll_token_for(state_nonce: &str) -> String {
        omt_common::crypto::CryptoService::for_tests(TEST_CRYPTO_SECRET)
            .encrypt(&format!("omt-oauth-poll-v1:{state_nonce}"))
            .expect("seal poll token")
    }

    /// Complete a system-browser LOGIN exchange for a linked identity, the
    /// way `handle_oauth_exchange` does once the provider returned the
    /// identity: the JWT is parked under a fresh state, pinned to `from`.
    async fn park_login_grant(
        srv: &TestServer,
        provider: &omt_common::models::OAuthProvider,
        external_user_id: &str,
        from: &str,
    ) -> String {
        let state_nonce = generate_state_nonce();
        let resp = complete_oauth_exchange_login_inner(
            srv.state.as_ref(),
            provider,
            remote_user(external_user_id, external_user_id),
            false,
            Delivery::Park(ParkTarget {
                state_nonce: &state_nonce,
                source_net: &net_of(from),
            }),
            LoginExchangeCtx {
                caller: None,
                flow_nonce: None,
            },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(response_json(resp).await["delivered_via"], "poll");
        state_nonce
    }

    /// The W1-01 attack: the attacker ran init and holds a valid state +
    /// poll_token pair; the victim's browser parked the victim's JWT. Before
    /// the pin the attacker's poll collected that JWT from anywhere.
    #[tokio::test]
    async fn poll_from_another_network_cannot_claim_a_parked_login_grant() {
        let srv = provider_server("feishu-main").await;
        let victim = seed_user(&srv.state.store, "user-w101-victim", "victim").await;
        seed_link(&srv.state.store, "feishu-main", &victim.id, "victim-ext", "victim").await;
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");
        let attacker_net: IpAddr = "198.51.100.9".parse().unwrap();

        // The victim's browser completed the exchange from 203.0.113.7.
        let state_nonce = park_login_grant(&srv, &provider, "victim-ext", "203.0.113.7").await;
        let poll_token = poll_token_for(&state_nonce);

        // Attacker: right state, right token, wrong network.
        let resp = poll_request_from(&srv.state, &state_nonce, &poll_token, Some(attacker_net)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "poll origin mismatch");
        assert!(body.get("jwt_token").is_none(), "{body}");

        // The refused poll consumed the grant: nothing is left to sweep.
        let same_net: IpAddr = "203.0.113.7".parse().unwrap();
        let resp = poll_request_from(&srv.state, &state_nonce, &poll_token, Some(same_net)).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // The legitimate shell polls from the exchange's network — another
        // address in the same /24 — and gets exactly the victim's JWT.
        let state_nonce = park_login_grant(&srv, &provider, "victim-ext", "203.0.113.7").await;
        let poll_token = poll_token_for(&state_nonce);
        let sibling: IpAddr = "203.0.113.20".parse().unwrap();
        let resp = poll_request_from(&srv.state, &state_nonce, &poll_token, Some(sibling)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["user"]["id"], victim.id);
        let claims = srv
            .state
            .jwt
            .validate(body["jwt_token"].as_str().expect("jwt"))
            .expect("parked jwt validates");
        assert_eq!(claims.user_id, victim.id);
    }

    #[tokio::test]
    async fn poll_from_another_network_cannot_claim_link_or_not_linked_grants() {
        let srv = provider_server("feishu-main").await;
        let user = seed_user(&srv.state.store, "user-w101-linker", "linker").await;
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");
        let attacker_net: IpAddr = "198.51.100.9".parse().unwrap();
        let victim_net: IpAddr = "203.0.113.7".parse().unwrap();

        // Link parked from the victim's network. The exchange writes NO
        // binding (codex r1): the row is committed by the poll that passes
        // the network pin.
        let link_state = generate_state_nonce();
        let resp = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("linker-ext", "linker"),
            Delivery::Park(ParkTarget {
                state_nonce: &link_state,
                source_net: &net_of("203.0.113.7"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "link parks its outcome");
        assert_eq!(
            linked_user_id_for(&srv, "feishu-main", "linker-ext").await,
            None,
            "the exchange itself binds nothing"
        );
        let link_token = poll_token_for(&link_state);
        let resp = poll_request_from(&srv.state, &link_state, &link_token, Some(attacker_net)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(resp).await["error"], "poll origin mismatch");
        assert_eq!(
            linked_user_id_for(&srv, "feishu-main", "linker-ext").await,
            None,
            "the attacker's refused poll committed no binding"
        );
        let resp = poll_request_from(&srv.state, &link_state, &link_token, Some(victim_net)).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT, "refused poll burned it");
        assert_eq!(linked_user_id_for(&srv, "feishu-main", "linker-ext").await, None);

        // The initiating shell's own poll (same /24) commits the binding.
        let link_state = generate_state_nonce();
        let resp = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("linker-ext", "linker"),
            Delivery::Park(ParkTarget {
                state_nonce: &link_state,
                source_net: &net_of("203.0.113.7"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let link_token = poll_token_for(&link_state);
        let resp = poll_request_from(&srv.state, &link_state, &link_token, Some(victim_net)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["purpose"], "link");
        assert_eq!(body["linked"], true);
        assert_eq!(
            linked_user_id_for(&srv, "feishu-main", "linker-ext").await.as_deref(),
            Some(user.id.as_str()),
            "exactly the initiating account ends up bound"
        );

        // Not-linked ticket parked from the victim's network.
        let unlinked_state = generate_state_nonce();
        let resp = complete_oauth_exchange_login_inner(
            srv.state.as_ref(),
            &provider,
            remote_user("w101-unlinked", "nobody"),
            false,
            Delivery::Park(ParkTarget {
                state_nonce: &unlinked_state,
                source_net: &net_of("203.0.113.7"),
            }),
            LoginExchangeCtx {
                caller: None,
                flow_nonce: None,
            },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "not-linked parks the ticket");
        let unlinked_token = poll_token_for(&unlinked_state);
        let resp =
            poll_request_from(&srv.state, &unlinked_state, &unlinked_token, Some(attacker_net)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response_json(resp).await["error"],
            "poll origin mismatch"
        );
        let resp = poll_request_from(&srv.state, &unlinked_state, &unlinked_token, Some(victim_net))
            .await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT, "refused poll burned it");

        // Same network still delivers the ticket.
        let unlinked_state = generate_state_nonce();
        let resp = complete_oauth_exchange_login_inner(
            srv.state.as_ref(),
            &provider,
            remote_user("w101-unlinked", "nobody"),
            false,
            Delivery::Park(ParkTarget {
                state_nonce: &unlinked_state,
                source_net: &net_of("203.0.113.7"),
            }),
            LoginExchangeCtx {
                caller: None,
                flow_nonce: None,
            },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let unlinked_token = poll_token_for(&unlinked_state);
        let sibling: IpAddr = "203.0.113.20".parse().unwrap();
        let resp = poll_request_from(&srv.state, &unlinked_state, &unlinked_token, Some(sibling)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(response_json(resp).await["purpose"], "login_not_linked");
    }

    #[tokio::test]
    async fn parked_link_is_committed_only_if_the_initiating_account_is_unchanged() {
        let srv = provider_server("feishu-main").await;
        let user = seed_user(&srv.state.store, "user-w101-claim", "claimant").await;
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");
        let same_net: IpAddr = "203.0.113.20".parse().unwrap();

        // The account changed its password (auth_version bumped) between the
        // victim's consent and the shell's poll.
        let state_nonce = generate_state_nonce();
        let resp = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("claim-ext", "claimant"),
            Delivery::Park(ParkTarget {
                state_nonce: &state_nonce,
                source_net: &net_of("203.0.113.7"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        srv.state
            .store
            .revoke_user_sessions(&user.id)
            .await
            .expect("bump auth_version");
        let resp = poll_request_from(
            &srv.state,
            &state_nonce,
            &poll_token_for(&state_nonce),
            Some(same_net),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["purpose"], "link");
        assert_eq!(body["linked"], false);
        assert_eq!(body["reason"], "session_revoked");
        assert_eq!(linked_user_id_for(&srv, "feishu-main", "claim-ext").await, None);

        // The identity got linked to someone else in the meantime.
        let user = srv
            .state
            .store
            .get_user_by_id(&user.id)
            .await
            .expect("re-read the account at its new auth_version");
        let state_nonce = generate_state_nonce();
        let resp = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("taken-ext", "taken"),
            Delivery::Park(ParkTarget {
                state_nonce: &state_nonce,
                source_net: &net_of("203.0.113.7"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let other = seed_user(&srv.state.store, "user-w101-other", "other").await;
        seed_link(&srv.state.store, "feishu-main", &other.id, "taken-ext", "taken").await;
        let resp = poll_request_from(
            &srv.state,
            &state_nonce,
            &poll_token_for(&state_nonce),
            Some(same_net),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = response_json(resp).await;
        assert_eq!(body["linked"], false);
        assert_eq!(body["reason"], "already_linked");
        assert_eq!(
            linked_user_id_for(&srv, "feishu-main", "taken-ext").await.as_deref(),
            Some(other.id.as_str()),
            "the earlier binding is left alone"
        );

        // Both claims left an audit row naming the initiating account.
        let audits = srv
            .state
            .store
            .admin_list_audit(50)
            .await
            .expect("audit list");
        let results: Vec<String> = audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_link_claim")
            .map(|a| {
                serde_json::from_str::<Value>(&a.details).expect("details json")["result"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        let mut results = results;
        results.sort();
        assert_eq!(results, ["already_linked", "session_revoked"]);
        assert!(audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_link_claim")
            .all(|a| a.user_id == user.id));
    }

    #[tokio::test]
    async fn parked_link_is_refused_when_the_provider_is_gone() {
        let srv = provider_server("feishu-main").await;
        seed_provider(&srv, "feishu-doomed", true).await;
        let user = seed_user(&srv.state.store, "user-w101-gone", "gone").await;
        let same_net: IpAddr = "203.0.113.20".parse().unwrap();

        for (provider_id, external_id) in [("feishu-main", "gone-disabled"), ("feishu-doomed", "gone-removed")] {
            let provider = srv
                .state
                .store
                .get_oauth_provider(provider_id)
                .await
                .expect("provider");
            let state_nonce = generate_state_nonce();
            let resp = complete_oauth_exchange_link(
                srv.state.as_ref(),
                &provider,
                Some(user.id.clone()),
                Some(user.auth_version),
                remote_user(external_id, external_id),
                Delivery::Park(ParkTarget {
                    state_nonce: &state_nonce,
                    source_net: &net_of("203.0.113.7"),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "pending link parked for {provider_id}");

            if provider_id == "feishu-main" {
                srv.state
                    .store
                    .update_oauth_provider_enabled(provider_id, false)
                    .await
                    .expect("disable provider");
            } else {
                srv.state
                    .store
                    .delete_oauth_provider(provider_id)
                    .await
                    .expect("delete provider");
            }

            let resp = poll_request_from(
                &srv.state,
                &state_nonce,
                &poll_token_for(&state_nonce),
                Some(same_net),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{provider_id}");
            let body = response_json(resp).await;
            assert_eq!(body["purpose"], "link", "{provider_id}");
            assert_eq!(body["linked"], false, "{provider_id}");
            assert_eq!(body["reason"], "provider_unavailable", "{provider_id}");
            let rows = link_claim_audits(&srv, provider_id, external_id).await;
            assert_eq!(rows[0]["result"], "provider_unavailable", "refusal audited ({provider_id})");
            assert_eq!(
                linked_user_id_for(&srv, provider_id, external_id).await,
                None,
                "no binding for {provider_id}"
            );
        }
        let audits = srv
            .state
            .store
            .admin_list_audit(50)
            .await
            .expect("audit list");
        let results: Vec<String> = audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_link_claim")
            .map(|a| {
                serde_json::from_str::<Value>(&a.details).expect("details json")["result"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(results, ["provider_unavailable", "provider_unavailable"]);
    }

    /// issue #16 codex r2: a `link_ticket` row that fails to persist must
    /// not come back as a ticket. Browser path (the sign-in page's claim
    /// reads the ticket): the exchange fails instead of answering "account
    /// not linked" with a number that can never be redeemed.
    #[tokio::test]
    async fn unlinked_exchange_fails_closed_when_the_link_ticket_cannot_be_stored() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            fail_link_ticket_writes: true,
            ..Default::default()
        })
        .await;
        seed_provider(&srv, "feishu-main", true).await;
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");

        let resp = complete_oauth_exchange_login_inner(
            srv.state.as_ref(),
            &provider,
            remote_user("sb-unstored-ticket", "octocat"),
            false,
            Delivery::Response,
            LoginExchangeCtx {
                caller: None,
                flow_nonce: None,
            },
        )
        .await;

        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "internal error");
        assert!(
            body.get("link_ticket").is_none(),
            "an unpersisted ticket must not be handed out: {body}"
        );
    }

    #[tokio::test]
    async fn system_browser_not_linked_exchange_fails_when_the_ticket_cannot_be_stored() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            trust_proxy: Some(true),
            fail_link_ticket_writes: true,
            ..Default::default()
        })
        .await;
        seed_mock_github(&srv).await;
        let ip = "203.0.113.7";
        let init = legacy_init(&srv, ip).await;
        let (state, token) = state_pair(&init);
        let exchange =
            legacy_exchange(&srv, &srv.url(), ip, "github-main", "9101-newcomer", state).await;
        assert_eq!(exchange.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = json(exchange).await;
        assert_eq!(body["error"], "internal error");
        assert!(body.get("link_hint").is_none(), "{body}");

        let rows = exchange_audits(&srv).await;
        assert_eq!(rows.len(), 1, "exactly one exchange audit row");
        assert_eq!(rows[0].0, "error");
        assert_eq!(rows[0].1, 500);
        assert_eq!(
            poll_as(&srv, ip, state, token).await.status(),
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn parked_link_honours_a_provider_change_committed_before_the_final_write() {
        let srv = provider_server("feishu-main").await;
        seed_provider(&srv, "feishu-doomed", true).await;
        let user = seed_user(&srv.state.store, "user-w101-race", "race").await;
        let same_net: IpAddr = "203.0.113.20".parse().unwrap();

        let rounds: [(&str, &str); 2] = [
            (
                "feishu-main",
                "UPDATE oauth_providers SET enabled = 0 WHERE id = 'feishu-main'",
            ),
            (
                "feishu-doomed",
                "DELETE FROM oauth_providers WHERE id = 'feishu-doomed'",
            ),
        ];
        for (provider_id, admin_sql) in rounds {
            let provider = srv
                .state
                .store
                .get_oauth_provider(provider_id)
                .await
                .expect("provider enabled before the claim");
            let state_nonce = generate_state_nonce();
            let resp = complete_oauth_exchange_link(
                srv.state.as_ref(),
                &provider,
                Some(user.id.clone()),
                Some(user.auth_version),
                remote_user("race-ext", "race"),
                Delivery::Park(ParkTarget {
                    state_nonce: &state_nonce,
                    source_net: &net_of("203.0.113.7"),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "pending link parked for {provider_id}");

            // The admin's transaction takes the provider row first…
            let mut admin = omts_storage::test_support::AdminTx::lock_oauth_provider(
                &srv.state.store,
                provider_id,
            )
            .await
            .expect("admin locks the provider row");

            // …the user's poll runs while it is held…
            let task_state = srv.state.clone();
            let task_nonce = state_nonce.clone();
            let mut poll = tokio::spawn(async move {
                poll_request_from(
                    &task_state,
                    &task_nonce,
                    &poll_token_for(&task_nonce),
                    Some(same_net),
                )
                .await
            });
            // …and must not finish behind the admin's back.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(300), &mut poll)
                    .await
                    .is_err(),
                "{provider_id}: the claim waits for the provider row"
            );

            // The admin's change commits BEFORE the claim's write.
            admin.execute(admin_sql).await.expect("admin change");
            admin.commit().await.expect("admin commit");

            let resp = poll.await.expect("poll task");
            assert_eq!(resp.status(), StatusCode::OK, "{provider_id}");
            let body = response_json(resp).await;
            assert_eq!(body["linked"], false, "{provider_id}: {body}");
            assert_eq!(body["reason"], "provider_unavailable", "{provider_id}");
            assert_eq!(
                linked_user_id_for(&srv, provider_id, "race-ext").await,
                None,
                "no binding for {provider_id}"
            );
            let rows = link_claim_audits(&srv, provider_id, "race-ext").await;
            assert_eq!(rows.len(), 1, "one claim audit row for {provider_id}");
            assert_eq!(rows[0]["linked"], false, "{provider_id}");
            assert_eq!(rows[0]["result"], "provider_unavailable", "{provider_id}");
        }
    }

    #[tokio::test]
    async fn parked_link_storage_error_is_audited_with_a_fixed_result() {
        let srv = provider_server("feishu-main").await;
        let user = seed_user(&srv.state.store, "user-w101-store", "store").await;
        let provider = srv
            .state
            .store
            .get_oauth_provider("feishu-main")
            .await
            .expect("provider");
        let state_nonce = generate_state_nonce();
        let resp = complete_oauth_exchange_link(
            srv.state.as_ref(),
            &provider,
            Some(user.id.clone()),
            Some(user.auth_version),
            remote_user("w101-store", &"x".repeat(70_000)),
            Delivery::Park(ParkTarget {
                state_nonce: &state_nonce,
                source_net: &net_of("203.0.113.7"),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "pending link parked");

        let resp = poll_request_from(
            &srv.state,
            &state_nonce,
            &poll_token_for(&state_nonce),
            Some("203.0.113.7".parse().unwrap()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = response_json(resp).await;
        assert_eq!(body["error"], "internal error");
        assert!(body.get("linked").is_none(), "no claim either way: {body}");
        assert_eq!(
            linked_user_id_for(&srv, "feishu-main", "w101-store").await,
            None,
            "no binding"
        );

        let rows = link_claim_audits(&srv, "feishu-main", "w101-store").await;
        assert_eq!(rows.len(), 1, "the failed claim leaves exactly one audit row");
        assert_eq!(rows[0]["linked"], false);
        assert_eq!(rows[0]["result"], "storage_error");
    }

    #[tokio::test]
    async fn parked_envelope_without_net_is_accepted_for_rolling_upgrade() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        let crypto = srv.state.crypto.as_ref().expect("server crypto");
        let attacker_net: IpAddr = "198.51.100.9".parse().unwrap();

        // Pre-pin node: kind envelope without `net`.
        let legacy_state = generate_state_nonce();
        let legacy_jwt = srv
            .state
            .jwt
            .issue("user-1", "alice", "user", 0)
            .expect("issue");
        let legacy = crypto
            .encrypt(
                &json!({"kind": "login", "jwt_token": legacy_jwt}).to_string(),
            )
            .expect("seal legacy envelope");
        srv.state
            .oauth_poll_grant
            .try_put(&legacy_state, &legacy)
            .await
            .expect("park legacy envelope");
        let resp = poll_request_from(
            &srv.state,
            &legacy_state,
            &poll_token_for(&legacy_state),
            Some(attacker_net),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(response_json(resp).await["jwt_token"], legacy_jwt);

        // Pre-envelope node: a bare JWT.
        let bare_state = generate_state_nonce();
        let bare_jwt = srv
            .state
            .jwt
            .issue("user-1", "alice", "user", 0)
            .expect("issue");
        srv.state
            .oauth_poll_grant
            .try_put(&bare_state, &crypto.encrypt(&bare_jwt).expect("seal bare jwt"))
            .await
            .expect("park bare jwt");
        let resp = poll_request_from(
            &srv.state,
            &bare_state,
            &poll_token_for(&bare_state),
            Some(attacker_net),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(response_json(resp).await["jwt_token"], bare_jwt);

        // Forged "no net" envelope sealed with a foreign key: never delivered.
        let forged_state = generate_state_nonce();
        let forged = omt_common::crypto::CryptoService::for_tests("attacker-secret")
            .encrypt(
                &json!({"kind": "login", "jwt_token": "forged"}).to_string(),
            )
            .expect("seal forged envelope");
        srv.state
            .oauth_poll_grant
            .try_put(&forged_state, &forged)
            .await
            .expect("park forged envelope");
        let resp = poll_request_from(
            &srv.state,
            &forged_state,
            &poll_token_for(&forged_state),
            Some(attacker_net),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn poll_net_pin_log_and_off_modes_deliver_on_mismatch() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        assert_eq!(srv.state.oauth_poll_net_pin, PollNetPin::Enforce);

        for mode in [PollNetPin::Log, PollNetPin::Off] {
            let srv = test_server_with_flags(TestServerFlags {
                crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
                oauth_poll_net_pin: Some(mode),
                ..Default::default()
            })
            .await;
            seed_provider(&srv, "feishu-main", true).await;
            let user = seed_user(&srv.state.store, "user-w101-logmode", "logmode").await;
            seed_link(&srv.state.store, "feishu-main", &user.id, "logmode-ext", "logmode").await;
            let provider = srv
                .state
                .store
                .get_oauth_provider("feishu-main")
                .await
                .expect("provider");
            let state_nonce = park_login_grant(&srv, &provider, "logmode-ext", "203.0.113.7").await;
            let poll_token = poll_token_for(&state_nonce);
            let attacker_net: IpAddr = "198.51.100.9".parse().unwrap();
            let resp =
                poll_request_from(&srv.state, &state_nonce, &poll_token, Some(attacker_net)).await;
            assert_eq!(resp.status(), StatusCode::OK, "mode {mode:?}");
            assert_eq!(response_json(resp).await["user"]["id"], user.id);
        }
    }

    #[test]
    fn check_poll_net_refuses_only_on_enforce_mismatch() {
        let pinned = Some("v4/203.0.113.0/24");
        let (verdict, _) = crate::test_tracing::capture_warns(|_| {
            check_poll_net(
                PollNetPin::Enforce,
                pinned,
                "v4/203.0.113.0/24",
                "abcdef0123ffff",
            )
        });
        assert_eq!(verdict, PollNetVerdict::Deliver, "same network: silent");

        let (verdict, logs) = crate::test_tracing::capture_warns(|_| {
            check_poll_net(
                PollNetPin::Enforce,
                pinned,
                "v4/198.51.100.0/24",
                "abcdef0123ffff",
            )
        });
        assert_eq!(verdict, PollNetVerdict::Refuse);
        let line = logs
            .iter()
            .find(|l| l.contains("poll_net=v4/198.51.100.0/24"))
            .expect("mismatch is logged");
        assert!(line.contains("state_prefix=abcdef01"), "{line}");
        assert!(line.contains("exchange_net=v4/203.0.113.0/24"), "{line}");
        assert!(!line.contains("abcdef0123ffff"), "full state stays out of the log: {line}");

        let (verdict, logs) = crate::test_tracing::capture_warns(|_| {
            check_poll_net(
                PollNetPin::Log,
                pinned,
                "v4/198.51.100.0/24",
                "abcdef0123ffff",
            )
        });
        assert_eq!(verdict, PollNetVerdict::Deliver, "log mode only logs");
        assert_eq!(logs.len(), 1, "{logs:#?}");

        let (verdict, logs) = crate::test_tracing::capture_warns(|_| {
            check_poll_net(PollNetPin::Enforce, None, "v4/198.51.100.0/24", "abcdef0123ffff")
        });
        assert_eq!(verdict, PollNetVerdict::Deliver, "no pin (pre-pin node)");
        assert_eq!(logs.len(), 1, "…but it is logged: {logs:#?}");

        let (verdict, logs) = crate::test_tracing::capture_warns(|_| {
            check_poll_net(
                PollNetPin::Off,
                Some("v4/10.0.0.0/24"),
                "v4/198.51.100.0/24",
                "abcdef0123ffff",
            )
        });
        assert_eq!(verdict, PollNetVerdict::Deliver);
        assert!(logs.is_empty(), "off mode is silent: {logs:#?}");
    }

    /// Minimal GitHub for the end-to-end test: token, user, and email endpoints on a
    /// loopback listener, reached through the provider's per-provider
    /// endpoint overrides (no process-global test state involved).
    async fn spawn_mock_github() -> String {
        // The access token echoes the authorization code, and /user turns it
        // back into an identity: code "<id>-<login>" (e.g. "5151-other")
        // signs in as that provider user; any other code is 4242 / "victim".
        // A code starting with "fail" is rejected the way a provider rejects
        // a bad authorization code (HTTP 400).
        let app = axum::Router::new()
            .route(
                "/access_token",
                axum::routing::post(
                    |axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| async move {
                        let code = form.get("code").cloned().unwrap_or_default();
                        use axum::response::IntoResponse;
                        if code.starts_with("fail") {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({"error": "invalid_request"})),
                            )
                                .into_response();
                        }
                        axum::Json(json!({"access_token": format!("mock:{code}")}))
                            .into_response()
                    },
                ),
            )
            .route(
                "/user",
                axum::routing::get(|headers: HeaderMap| async move {
                    let token = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let code = token.strip_prefix("Bearer mock:").expect("missing mock token");
                    let (id, login) = code.split_once('-')
                        .and_then(|(id, login)| Some((id.parse::<u64>().ok()?, login)))
                        .unwrap_or((4242, "victim"));
                    axum::Json(json!({"id": id, "login": login}))
                }),
            )
            .route(
                "/user/emails",
                axum::routing::get(|headers: HeaderMap| async move {
                    use axum::response::IntoResponse;
                    let token = headers["authorization"].to_str().expect("mock token");
                    if token.ends_with("-email-denied") {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    let primary = if token.ends_with("-review") {
                        "waiting@example.com"
                    } else {
                        "primary@example.com"
                    };
                    Json(json!([
                        {"email": "secondary@example.com", "primary": false, "verified": true},
                        {"email": primary, "primary": true,
                         "verified": !token.ends_with("-unverified"), "visibility": "private"}
                    ]))
                    .into_response()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock github");
        let addr = listener.local_addr().expect("mock github addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock github server");
        });
        format!("http://{addr}")
    }

    /// A GitHub provider `github-main` whose token/user endpoints are a
    /// loopback mock (see `spawn_mock_github`), with the deployment's own
    /// origin as its registered browser callback — so a system-browser init
    /// and an in-page exchange from `srv.url()` are both accepted. Returns
    /// the mock's base URL.
    async fn seed_mock_github(srv: &TestServer) -> String {
        seed_mock_github_as(srv, "github-main", &[]).await
    }

    /// [`seed_mock_github`] for an arbitrary provider id, optionally with
    /// extra registered browser callbacks (mirror origins).
    async fn seed_mock_github_as(
        srv: &TestServer,
        id: &str,
        extra_browser_callbacks: &[&str],
    ) -> String {
        let crypto = srv.state.crypto.as_ref().expect("server crypto");
        let mock = spawn_mock_github().await;
        let callback = format!("{}/oauth-callback", srv.url());
        let now = chrono::Utc::now();
        srv.state
            .store
            .create_oauth_provider(&omt_common::models::OAuthProvider {
                display_name: "GitHub".to_string(),
                app_id: "gh-client".to_string(),
                app_secret_encrypted: crypto.encrypt("gh-secret").expect("encrypt secret"),
                redirect_uris: omt_common::models::OAuthRedirectUris {
                    browser: std::iter::once(callback.clone())
                        .chain(extra_browser_callbacks.iter().map(|c| c.to_string()))
                        .collect(),
                    ..omt_common::models::OAuthRedirectUris::from_legacy(&callback)
                },
                config_json: json!({
                    "authorize_url": format!("{mock}/authorize"),
                    "access_token_url": format!("{mock}/access_token"),
                    "user_api_url": format!("{mock}/user"),
                })
                .to_string(),
                ..omts_storage::test_support::provider(id, "github", &callback, now)
            })
            .await
            .expect("create github provider");
        mock
    }

    #[tokio::test]
    async fn github_auto_registration_requests_email_and_links_only_the_new_account() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let store = &srv.state.store;
        store
            .set_config(crate::handler_auth::PASSWORD_LOGIN_ENABLED, "0")
            .await
            .unwrap();
        let client = srv.no_redirect_client();
        let login = |code: &str| {
            let code = code.to_string();
            let base = srv.url();
            async move {
                let init: Value = client
                    .post(format!("{base}/api/v1/auth/oauth/init"))
                    .json(&json!({
                        "provider_id": "github-main", "callback_target": "system-browser"
                    }))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                let authorize = url::Url::parse(init["authorize_url"].as_str().unwrap()).unwrap();
                let scope = authorize
                    .query_pairs()
                    .find(|(key, _)| key == "scope")
                    .unwrap()
                    .1
                    .into_owned();
                let exchange = client
                    .post(format!("{base}/api/v1/auth/oauth/exchange"))
                    .header("origin", &base)
                    .json(&json!({
                        "provider_id": "github-main", "code": code, "state": init["state"]
                    }))
                    .send()
                    .await
                    .unwrap();
                let status = exchange.status();
                let body: Value = exchange.json().await.unwrap();
                (scope, status, body, init)
            }
        };

        let (scope, _, body, _) = login("5191-first").await;
        assert_eq!(scope, "read:user");
        assert_eq!(body["error"], "account not linked");

        let mut provider = store.get_oauth_provider("github-main").await.unwrap();
        let mut config: Value = serde_json::from_str(&provider.config_json).unwrap();
        config["auto_create_user"] = Value::Bool(true);
        provider.config_json = config.to_string();
        store.update_oauth_provider(&provider).await.unwrap();

        store
            .set_config(crate::handler_auth::PROVIDER_REGISTRATION_ENABLED, "1")
            .await
            .unwrap();
        let (scope, _, body, _) = login("5191-first").await;
        assert_eq!(scope, "read:user");
        assert_eq!(body["error"], "account not linked");
        store
            .set_configs(&[
                (crate::handler_auth::OPEN_REGISTRATION, "1".to_string()),
                (crate::handler_auth::PROVIDER_REGISTRATION_ENABLED, "0".to_string()),
            ])
            .await
            .unwrap();
        let (scope, _, body, _) = login("5191-first").await;
        assert_eq!(scope, "read:user");
        assert_eq!(body["error"], "account not linked");
        store
            .set_config(crate::handler_auth::PROVIDER_REGISTRATION_ENABLED, "1")
            .await
            .unwrap();

        let (scope, status, body, _) = login("5191-unverified").await;
        assert_eq!(scope, "read:user user:email");
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "GitHub account has no verified primary email"
        );
        assert!(matches!(
            store.get_user_by_username("primary@example.com").await,
            Err(omts_storage::StorageError::NotFound)
        ));

        let (_, status, body, _) = login("5191-first").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let user = store
            .get_user_by_oauth("github-main", "5191")
            .await
            .unwrap();
        assert_eq!(user.username, "primary@example.com");
        assert_eq!(user.email, "primary@example.com");
        assert_eq!(user.role, "user");

        let (_, status, body, _) = login("5191-email-denied").await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (_, _, body, _) = login("5192-other").await;
        assert_eq!(body["error"], "account not linked");
        assert!(matches!(
            store.get_user_by_oauth("github-main", "5192").await,
            Err(omts_storage::StorageError::NotFound)
        ));

        store
            .set_config(crate::handler_auth::REGISTRATION_APPROVAL_REQUIRED, "1")
            .await
            .unwrap();
        let (_, status, body, init) = login("5193-review").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "account disabled");
        let pending = store.get_user_by_oauth("github-main", "5193").await.unwrap();
        assert_eq!(pending.status, crate::handler_auth::PENDING_APPROVAL);
        assert!(pending.last_login_at.is_none());

        let poll = client
            .post(format!("{}/api/v1/auth/oauth/poll", srv.url()))
            .header("origin", "https://tauri.localhost")
            .json(&json!({"state": init["state"], "poll_token": init["poll_token"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(poll.status(), StatusCode::FORBIDDEN);
        let body: Value = poll.json().await.unwrap();
        assert_eq!(body["error"], "account disabled");

        let (_, repeated, body, _) = login("5193-review").await;
        assert_eq!(repeated, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "account disabled");
        store.update_user_status(&pending.id, "active").await.unwrap();
        let (_, approved, body, _) = login("5193-review").await;
        assert_eq!(approved, StatusCode::OK, "{body}");
    }

    // Legacy clients omit both exchange_mode and poll_token on the browser side.
    async fn legacy_init(srv: &TestServer, ip: &str) -> Value {
        let init = srv
            .no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/init", srv.url()))
            .header("x-real-ip", ip)
            .json(&json!({"provider_id": "github-main", "callback_target": "system-browser"}))
            .send()
            .await
            .expect("init");
        assert_eq!(init.status(), StatusCode::OK);
        let body = json(init).await;
        assert_eq!(body["exchange_mode"], "");
        body
    }

    async fn legacy_exchange(
        srv: &TestServer,
        origin: &str,
        ip: &str,
        provider_id: &str,
        code: &str,
        state: &str,
    ) -> reqwest::Response {
        srv.no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/exchange", srv.url()))
            .header("origin", origin)
            .header("x-real-ip", ip)
            .json(&json!({"provider_id": provider_id, "code": code, "state": state}))
            .send()
            .await
            .expect("exchange")
    }

    fn state_pair(init: &Value) -> (&str, &str) {
        (
            init["state"].as_str().expect("state"),
            init["poll_token"].as_str().expect("poll token"),
        )
    }

    #[tokio::test]
    async fn system_browser_exchange_pins_the_grant_to_the_exchange_network() {
        let srv = proxy_server().await;
        let mock = seed_mock_github(&srv).await;
        let victim = seed_user(&srv.state.store, "user-w101-e2e", "e2e-victim").await;
        seed_link(
            &srv.state.store,
            "github-main",
            &victim.id,
            "4242",
            "victim",
        )
        .await;

        let attacker = "198.51.100.9";
        let browser = "203.0.113.7";
        let shell = "203.0.113.20";

        let init = legacy_init(&srv, attacker).await;
        let (state, token) = state_pair(&init);
        assert!(init["authorize_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{mock}/authorize")));
        let exchange = legacy_exchange(
            &srv,
            &srv.url(),
            browser,
            "github-main",
            "victim-code",
            state,
        )
        .await;
        assert_eq!(exchange.status(), StatusCode::OK);
        let body = json(exchange).await;
        assert_eq!(
            body["delivered_via"], "poll",
            "nothing for the browser: {body}"
        );
        assert!(body.get("jwt_token").is_none(), "{body}");

        let audits = srv
            .state
            .store
            .admin_list_audit(50)
            .await
            .expect("audit list");
        let rows: Vec<_> = audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_exchange")
            .collect();
        assert_eq!(rows.len(), 1, "exactly one row per exchange");
        let details: Value = serde_json::from_str(&rows[0].details).expect("audit details json");
        assert_eq!(rows[0].source_ip, "203.0.113.7");
        assert_eq!(details["provider_id"], "github-main");
        assert_eq!(details["provider_type"], "github");
        assert_eq!(details["purpose"], "login");
        assert_eq!(details["source_net"], "v4/203.0.113.0/24");
        assert_eq!(details["state_prefix"], &state[..8]);
        assert_eq!(details["status"], 200);
        assert_eq!(details["result"], "parked");
        assert!(
            !rows[0].details.contains(state),
            "the full state stays out of the audit row"
        );

        // Even a rejected poll burns the grant. A fresh login works within the same /24.
        let poll = poll_as(&srv, attacker, state, token).await;
        rejected(poll, StatusCode::FORBIDDEN, "poll origin mismatch").await;
        let retry = poll_as(&srv, shell, state, token).await;
        assert_eq!(retry.status(), StatusCode::NO_CONTENT);

        let init = legacy_init(&srv, shell).await;
        let (state, token) = state_pair(&init);
        let exchange = legacy_exchange(
            &srv,
            &srv.url(),
            browser,
            "github-main",
            "victim-code",
            state,
        )
        .await;
        assert_eq!(exchange.status(), StatusCode::OK);
        let poll = poll_as(&srv, shell, state, token).await;
        assert_eq!(poll.status(), StatusCode::OK);
        let body = json(poll).await;
        assert_eq!(body["user"]["id"], victim.id);
        let claims = srv
            .state
            .jwt
            .validate(body["jwt_token"].as_str().expect("jwt"))
            .expect("delivered jwt validates");
        assert_eq!(claims.user_id, victim.id);
    }

    #[tokio::test]
    async fn system_browser_exchange_audits_every_outcome_past_the_state_parse() {
        let srv = proxy_server().await;
        seed_mock_github_as(
            &srv,
            "github-main",
            &["https://mirror.example/oauth-callback"],
        )
        .await;
        seed_mock_github_as(&srv, "github-other", &[]).await;
        let ip = "203.0.113.7";
        let origin = srv.url();

        for (provider, code, origin, error) in [
            (
                "github-other",
                "victim-code",
                origin.as_str(),
                "state/provider mismatch",
            ),
            (
                "github-main",
                "victim-code",
                "https://mirror.example",
                "origin does not match callback target",
            ),
            (
                "github-main",
                "fail-bad-code",
                origin.as_str(),
                "code invalid",
            ),
        ] {
            let init = legacy_init(&srv, ip).await;
            let (state, _) = state_pair(&init);
            let resp = legacy_exchange(&srv, origin, ip, provider, code, state).await;
            rejected(resp, StatusCode::FORBIDDEN, error).await;
        }

        let init = legacy_init(&srv, ip).await;
        let (state, _) = state_pair(&init);
        let resp = legacy_exchange(&srv, &origin, ip, "github-main", "9999-nobody", state).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "account not linked");
        assert_eq!(body["link_hint"], "manual_link");

        // account refused: the identity belongs to a disabled account.
        let disabled = seed_user(&srv.state.store, "user-w101-disabled", "disabled").await;
        seed_link(
            &srv.state.store,
            "github-main",
            &disabled.id,
            "7777",
            "disabled",
        )
        .await;
        srv.state
            .store
            .update_user_status(&disabled.id, "disabled")
            .await
            .expect("disable user");
        let init = legacy_init(&srv, ip).await;
        let (state, _) = state_pair(&init);
        let resp = legacy_exchange(&srv, &origin, ip, "github-main", "7777-disabled", state).await;
        rejected(resp, StatusCode::FORBIDDEN, "account disabled").await;

        // parked (pending link): a logged-in account links an unlinked identity.
        let initiator = seed_user(&srv.state.store, "user-w101-initiator", "initiator").await;
        let body: Value = srv
            .no_redirect_client()
            .post(format!("{}/api/v1/user/oauth-links/init", srv.url()))
            .header(
                "authorization",
                format!("Bearer {}", jwt_for(&srv, &initiator)),
            )
            .json(&json!({"provider_id": "github-main", "callback_target": "system-browser"}))
            .send()
            .await
            .expect("link init")
            .json()
            .await
            .expect("link init json");
        let (state, _) = state_pair(&body);
        let resp = legacy_exchange(&srv, &origin, ip, "github-main", "5151-other", state).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let rows = exchange_audits(&srv).await;
        assert!(rows.iter().all(|r| r.4.is_empty()));
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(
            results,
            [
                "account_refused",
                "origin_rejected",
                "parked",
                "provider_exchange_failed",
                "provider_mismatch",
                "ticket_parked",
            ],
            "{rows:#?}"
        );
        let parked_link = rows.iter().find(|r| r.0 == "parked").expect("parked row");
        assert_eq!(parked_link.1, 200);
        assert_eq!(parked_link.2, "link");
        assert_eq!(
            parked_link.3, initiator.id,
            "link rows name the initiating account"
        );
        assert!(rows.iter().filter(|r| r.0 != "parked").all(|r| r.1 == 403));
    }

    // issue #16 W1-02: an unsealed link state needs the initiating session

    fn jwt_for(srv: &TestServer, user: &omt_common::models::User) -> String {
        srv.state
            .jwt
            .issue(&user.id, &user.username, &user.role, user.auth_version)
            .expect("issue jwt")
    }

    /// Start a link flow on behalf of `bearer`'s account — the in-page
    /// browser target, and no flow_nonce unless given: what a pre-fix omta
    /// page sends.
    async fn init_link(
        srv: &TestServer,
        bearer: &str,
        nonce: Option<&str>,
    ) -> String {
        let resp = srv.no_redirect_client()
            .post(format!("{}/api/v1/user/oauth-links/init", srv.url()))
            .header("authorization", format!("Bearer {bearer}"))
            .json(&json!({
                "provider_id": "github-main",
                "callback_target": "browser",
                "flow_nonce": nonce.unwrap_or(""),
            }))
            .send()
            .await
            .expect("link init");
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("link init json");
        body["state"].as_str().expect("state").to_string()
    }

    /// The callback page's exchange for `code`: Origin = the registered
    /// callback origin, plus an optional flow_nonce and optional caller
    /// credentials (Bearer header and/or the site cookie).
    async fn post_link_exchange(
        srv: &TestServer,
        state: &str,
        code: &str,
        nonce: Option<&str>,
        bearer: Option<&str>,
        cookie: Option<&str>,
    ) -> reqwest::Response {
        let mut req = srv.no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/exchange", srv.url()))
            .header("origin", srv.url())
            .json(&json!({
                "provider_id": "github-main",
                "code": code,
                "state": state,
                "flow_nonce": nonce.unwrap_or(""),
            }));
        if let Some(jwt) = bearer {
            req = req.header("authorization", format!("Bearer {jwt}"));
        }
        if let Some(jwt) = cookie {
            req = req.header("cookie", format!("jwt_token={jwt}"));
        }
        req.send().await.expect("exchange")
    }

    /// The local account the mock identity `external_user_id` is linked to.
    async fn linked_user_id(
        srv: &TestServer,
        external_user_id: &str,
    ) -> Option<String> {
        linked_user_id_for(srv, "github-main", external_user_id).await
    }

    /// `oauth_system_browser_link_claim` audit rows for one provider
    /// identity, details parsed (newest first).
    async fn link_claim_audits(
        srv: &TestServer,
        provider_id: &str,
        external_user_id: &str,
    ) -> Vec<Value> {
        let audits = srv
            .state
            .store
            .admin_list_audit(200)
            .await
            .expect("audit list");
        audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_link_claim")
            .filter_map(|a| serde_json::from_str::<Value>(&a.details).ok())
            .filter(|d| d["provider_id"] == provider_id && d["external_user_id"] == external_user_id)
            .collect()
    }

    /// The local account a provider identity is linked to (`None` = no row
    /// in user_oauth_links).
    async fn linked_user_id_for(
        srv: &TestServer,
        provider_id: &str,
        external_user_id: &str,
    ) -> Option<String> {
        match srv
            .state
            .store
            .get_user_by_oauth(provider_id, external_user_id)
            .await
        {
            Ok(user) => Some(user.id),
            Err(omts_storage::StorageError::NotFound) => None,
            Err(e) => panic!("link lookup: {e}"),
        }
    }

    /// The W1-02 attack: the attacker starts a link flow; the victim's
    /// browser — holding a provider identity nobody has linked — opens the
    /// authorize URL and its callback page exchanges the code. Before the fix
    /// that bound the victim's identity to the attacker's account.
    #[tokio::test]
    async fn unsealed_link_exchange_without_the_initiating_session_is_refused() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let attacker = seed_user(&srv.state.store, "user-w102-attacker", "attacker").await;
        let attacker_jwt = jwt_for(&srv, &attacker);
        let state = init_link(&srv, &attacker_jwt, None).await;

        // The victim's browser: no session of the attacker's.
        let resp = post_link_exchange(&srv, &state, "victim-code", None, None, None).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body: Value = resp.json().await.expect("json");
        assert_eq!(body["error"], "link flow not bound to this session");
        assert_eq!(linked_user_id(&srv, "4242").await, None, "nothing bound");

        // The state was consumed by that attempt: the attacker cannot finish
        // it afterwards with their own session.
        let resp = post_link_exchange(&srv, &state, "victim-code", None, Some(&attacker_jwt), None).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(linked_user_id(&srv, "4242").await, None);
    }

    #[tokio::test]
    async fn unsealed_link_exchange_with_another_users_session_is_refused() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let attacker = seed_user(&srv.state.store, "user-w102-attacker", "attacker").await;
        let other = seed_user(&srv.state.store, "user-w102-other", "other").await;
        let state = init_link(&srv, &jwt_for(&srv, &attacker), None).await;

        let resp = post_link_exchange(&srv,
            &state,
            "victim-code",
            None,
            Some(&jwt_for(&srv, &other)),
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            resp.json::<Value>().await.expect("json")["error"],
            "link flow not bound to this session"
        );
        assert_eq!(linked_user_id(&srv, "4242").await, None);
    }

    #[tokio::test]
    async fn unsealed_link_exchange_with_the_initiating_session_succeeds() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let attacker = seed_user(&srv.state.store, "user-w102-attacker", "attacker").await;
        let jwt = jwt_for(&srv, &attacker);

        let state = init_link(&srv, &jwt, None).await;
        let resp = post_link_exchange(&srv, &state, "victim-code", None, Some(&jwt), None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.json::<Value>().await.expect("json")["linked"], true);
        assert_eq!(linked_user_id(&srv, "4242").await.as_deref(), Some(attacker.id.as_str()));

        // Second identity through the site cookie instead of the Bearer.
        let state = init_link(&srv, &jwt, None).await;
        let resp =
            post_link_exchange(&srv, &state, "5151-other", None, None, Some(&jwt)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.json::<Value>().await.expect("json")["linked"], true);
        assert_eq!(linked_user_id(&srv, "5151").await.as_deref(), Some(attacker.id.as_str()));
    }

    #[tokio::test]
    async fn sealed_link_state_redeems_with_matching_nonce_and_no_session() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let attacker = seed_user(&srv.state.store, "user-w102-attacker", "attacker").await;
        let nonce = "a".repeat(64);
        let state = init_link(&srv, &jwt_for(&srv, &attacker), Some(&nonce)).await;

        let resp = post_link_exchange(&srv, &state, "victim-code", Some(&nonce), None, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.json::<Value>().await.expect("json")["linked"], true);
        assert_eq!(linked_user_id(&srv, "4242").await.as_deref(), Some(attacker.id.as_str()));

        // The seal is still enforced: another sealed state with the wrong
        // nonce is refused by the existing check, session or not.
        let state = init_link(&srv, &jwt_for(&srv, &attacker), Some(&nonce)).await;
        let resp = post_link_exchange(&srv,
            &state,
            "victim-code",
            Some(&"b".repeat(64)),
            Some(&jwt_for(&srv, &attacker)),
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(resp.json::<Value>().await.expect("json")["error"], "state/flow mismatch");
    }

    #[tokio::test]
    async fn init_enforces_nonce_and_system_browser_rules_for_each_purpose() {
        let srv = provider_server("google").await;
        for (purpose, target, error) in [
            ("login", "system-browser", None),
            ("link", "system-browser", None),
            ("link", "browser", None),
            (
                "reauth:delete",
                "system-browser",
                Some("system-browser supports login and link only"),
            ),
            ("login", "browser", Some("flow_nonce required for login")),
            ("login", "desktop", Some("flow_nonce required for login")),
            ("login", "android", Some("flow_nonce required for login")),
            ("login", "ios", Some("flow_nonce required for login")),
        ] {
            let req = InitRequest {
                provider_id: "google".into(),
                callback_target: target.into(),
                state: String::new(),
                flow_nonce: String::new(),
                exchange_mode: String::new(),
                android_dev: false,
            };
            let user = (purpose != "login").then(|| ("user-1".into(), 1));
            let resp = oauth_init(srv.state.clone(), req, purpose, user, None).await;
            if let Some(error) = error {
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{purpose} {target}");
                assert_eq!(response_json(resp).await["error"], error);
                continue;
            }
            assert_eq!(resp.status(), StatusCode::OK, "{purpose} {target}");
            if target == "system-browser" {
                let body = response_json(resp).await;
                let state = body["state"].as_str().unwrap();
                let token = body["poll_token"].as_str().unwrap();
                assert!(!token.is_empty());
                let sealed = omt_common::crypto::CryptoService::for_tests(TEST_CRYPTO_SECRET)
                    .decrypt(token)
                    .unwrap();
                assert_eq!(sealed, format!("omt-oauth-poll-v1:{state}"));
                assert!(body["callback_url"]
                    .as_str()
                    .unwrap()
                    .starts_with("https://app.example.com/"));
            }
        }
    }

    #[tokio::test]
    async fn nonce_sealed_state_requires_matching_nonce_and_can_only_be_spent_once() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github_as(&srv, "github", &["https://app.example.com/callback"]).await;
        let user = seed_user(&srv.state.store, "user-sealed", "sealed").await;
        seed_link(&srv.state.store, "github", &user.id, "4242", "victim").await;
        let init = || {
            init_ok(
                &srv,
                Some(TEST_ORIGIN),
                json!({
                    "provider_id":"github", "callback_target":"browser", "flow_nonce":TEST_FLOW_NONCE,
                }),
            )
        };
        let exchange = |state: &Value, nonce: &str| {
            oauth_post(
                &srv,
                "exchange",
                Some(TEST_ORIGIN),
                json!({
                    "provider_id":"github", "code":"code", "state":state, "flow_nonce":nonce,
                }),
            )
        };

        let first = init().await;
        let wrong = exchange(&first["state"], &"a".repeat(64)).await;
        rejected(wrong, StatusCode::FORBIDDEN, "state/flow mismatch").await;
        let replay = exchange(&first["state"], TEST_FLOW_NONCE).await;
        rejected(replay, StatusCode::FORBIDDEN, "state invalid or expired").await;

        let fresh = init().await;
        assert_ne!(fresh["state"], first["state"]);
        let resp = exchange(&fresh["state"], TEST_FLOW_NONCE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().contains_key("set-cookie"));
        let body = json(resp).await;
        assert_eq!(body["user"]["id"], user.id);
        let claims = srv
            .state
            .jwt
            .validate(body["jwt_token"].as_str().unwrap())
            .unwrap();
        assert_eq!(claims.user_id, user.id);
    }

    // issue #16 W1-01 step 2: the shell redeems the state itself

    /// The omta page origin inside the Android shell; iOS uses
    /// `tauri://localhost`. The only origins a shell exchange may come from.
    const SHELL_ORIGIN: &str = "http://tauri.localhost";

    /// A system-browser init asking for `exchange_mode`: the anonymous
    /// login route, or the link route on `bearer`'s behalf.
    async fn system_browser_init(
        srv: &TestServer,
        bearer: Option<&str>,
        exchange_mode: &str,
        ip: &str,
    ) -> reqwest::Response {
        let url = if bearer.is_some() {
            format!("{}/api/v1/user/oauth-links/init", srv.url())
        } else {
            format!("{}/api/v1/auth/oauth/init", srv.url())
        };
        let mut req = srv.no_redirect_client().post(url).header("x-real-ip", ip).json(
            &json!({
                "provider_id": "github-main",
                "callback_target": "system-browser",
                "exchange_mode": exchange_mode,
            }),
        );
        if let Some(jwt) = bearer {
            req = req.header("authorization", format!("Bearer {jwt}"));
        }
        req.send().await.expect("init")
    }

    async fn json(response: reqwest::Response) -> Value {
        response.json().await.expect("json body")
    }

    /// POST /exchange as a page on `origin` would, from `ip`. `poll_token`
    /// may be empty (the callback page sends none).
    async fn exchange_as(
        srv: &TestServer,
        origin: &str,
        ip: &str,
        code: &str,
        state: &str,
        poll_token: &str,
    ) -> reqwest::Response {
        srv.no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/exchange", srv.url()))
            .header("origin", origin)
            .header("x-real-ip", ip)
            .json(&json!({
                "provider_id": "github-main",
                "code": code,
                "state": state,
                "poll_token": poll_token,
            }))
            .send()
            .await
            .expect("exchange")
    }

    /// POST /poll as the shell would (tauri origin), from `ip`.
    async fn poll_as(
        srv: &TestServer,
        ip: &str,
        state: &str,
        poll_token: &str,
    ) -> reqwest::Response {
        srv.no_redirect_client()
            .post(format!("{}/api/v1/auth/oauth/poll", srv.url()))
            .header("origin", SHELL_ORIGIN)
            .header("x-real-ip", ip)
            .json(&json!({"state": state, "poll_token": poll_token}))
            .send()
            .await
            .expect("poll")
    }

    /// `oauth_system_browser_exchange` audit rows, newest first, as
    /// (result, status, purpose, user_id, exchange_mode).
    async fn exchange_audits(srv: &TestServer) -> Vec<(String, u64, String, String, String)> {
        let audits = srv
            .state
            .store
            .admin_list_audit(100)
            .await
            .expect("audit list");
        audits
            .iter()
            .filter(|a| a.action == "oauth_system_browser_exchange")
            .map(|a| {
                let d: Value = serde_json::from_str(&a.details).expect("details json");
                (
                    d["result"].as_str().unwrap().to_string(),
                    d["status"].as_u64().unwrap(),
                    d["purpose"].as_str().unwrap().to_string(),
                    a.user_id.clone(),
                    d["exchange_mode"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    /// (state, poll_token) of a system-browser init that must succeed.
    async fn init_pair(response: reqwest::Response) -> (String, String) {
        assert_eq!(response.status(), StatusCode::OK);
        let body = json(response).await;
        let (state, token) = state_pair(&body);
        (state.to_owned(), token.to_owned())
    }

    #[tokio::test]
    async fn strict_system_browser_mode_refuses_legacy_init_exchange_and_poll() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            oauth_allow_legacy_system_browser: Some(false),
            ..Default::default()
        })
        .await;
        seed_mock_github(&srv).await;
        let ip = "192.0.2.10";
        let error = "legacy system-browser OAuth disabled; update the client";

        let response = system_browser_init(&srv, None, "", ip).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(response).await["error"], error);
        let (state, poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", ip).await).await;

        // Represent a state created under compatibility mode before the switch.
        srv.state
            .oauth_init_state_store
            .try_put(
                &state,
                &json!({
                    "provider_id": "github-main",
                    "redirect_uri": format!("{}/oauth-callback.html", srv.url()),
                    "callback_target": "system-browser"
                })
                .to_string(),
            )
            .await
            .unwrap();
        let response = exchange_as(&srv, &srv.url(), ip, "unused", &state, "").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(response).await["error"], error);

        park_poll_outcome(
            &srv.state,
            ParkTarget { state_nonce: &state, source_net: "" },
            json!({"kind": "login", "jwt_token": "unused"}),
        )
        .await
        .unwrap();
        let response = poll_as(&srv, ip, &state, &poll_token).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(response).await["error"], error);
    }

    #[tokio::test]
    async fn shell_exchange_without_the_poll_token_is_refused_and_parks_nothing() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let victim = seed_user(&srv.state.store, "user-w101s-victim", "s-victim").await;
        seed_link(&srv.state.store, "github-main", &victim.id, "4242", "victim").await;
        let attacker = "198.51.100.9";
        let victim_browser = "203.0.113.7";

        let (state, poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", attacker).await).await;

        // The callback page: code in hand, no poll token.
        let resp = exchange_as(&srv, &srv.url(), victim_browser, "victim-code", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "handoff required");
        assert!(body.get("jwt_token").is_none(), "{body}");
        assert!(body.get("delivered_via").is_none(), "{body}");
        assert!(body.get("link_ticket").is_none(), "{body}");

        // Nothing parked, whoever polls with the attacker's valid pair.
        for ip in [attacker, victim_browser, "127.0.0.1"] {
            let resp = poll_as(&srv, ip, &state, &poll_token).await;
            assert_eq!(resp.status(), StatusCode::NO_CONTENT, "poll from {ip}");
        }

        // A guess with a wrong token is refused the same way — and still
        // spends nothing.
        let resp = exchange_as(&srv, &srv.url(), victim_browser, "victim-code", &state, "not-a-poll-token").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(resp).await["error"], "poll token invalid");
        let resp = poll_as(&srv, attacker, &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Both refusals are audited, as shell-exchange refusals.
        let rows = exchange_audits(&srv).await;
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(results, ["handoff_required", "poll_token_rejected"], "{rows:#?}");
        assert!(
            rows.iter().all(|r| r.1 == 403 && r.2 == "login" && r.4 == "shell"),
            "{rows:#?}"
        );

        // The state survived both refusals: the shell redeems it.
        let resp = exchange_as(&srv, SHELL_ORIGIN, "203.0.113.20", "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(json(resp).await["user"]["id"], victim.id);
    }

    #[tokio::test]
    async fn shell_exchange_from_the_shell_origin_still_needs_the_poll_token() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let victim = seed_user(&srv.state.store, "user-w101s-shellorigin", "s-shellorigin").await;
        seed_link(&srv.state.store, "github-main", &victim.id, "4242", "victim").await;
        let attacker = "198.51.100.9";

        let (state, poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", attacker).await).await;

        // The shell's origin; the token missing, then wrong.
        let resp = exchange_as(&srv, SHELL_ORIGIN, "203.0.113.20", "victim-code", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "handoff required");
        assert!(body.get("jwt_token").is_none(), "{body}");
        let resp = exchange_as(&srv, SHELL_ORIGIN, "203.0.113.20", "victim-code", &state, "not-a-poll-token").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(resp).await["error"], "poll token invalid");

        // Nothing parked, whoever polls with the attacker's valid pair.
        for ip in [attacker, "203.0.113.20", "127.0.0.1"] {
            let resp = poll_as(&srv, ip, &state, &poll_token).await;
            assert_eq!(resp.status(), StatusCode::NO_CONTENT, "poll from {ip}");
        }

        // The state survived both refusals: the shell redeems it.
        let resp = exchange_as(&srv, SHELL_ORIGIN, "203.0.113.20", "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(json(resp).await["user"]["id"], victim.id);
    }

    #[tokio::test]
    async fn an_unreadable_state_is_reported_not_read_as_absent() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let (state, _poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", "198.51.100.9").await).await;

        srv.state.store.pool().close().await;
        let seen = srv.state.oauth_init_state_store.try_peek(&state).await;
        assert!(
            seen.is_err(),
            "an unreadable state must be reported, not read as absent: {seen:?}"
        );
    }

    #[tokio::test]
    async fn exchange_handler_stops_at_an_unreadable_state_before_spending_it() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let ip = "198.51.100.9";
        let (state, token) = init_pair(system_browser_init(&srv, None, "shell", ip).await).await;
        // An attempted take would delete this row before decoding it.
        let mut admin = omts_storage::test_support::AdminTx::lock_oauth_provider(
            &srv.state.store,
            "github-main",
        )
        .await
        .unwrap();
        admin
            .execute("UPDATE oauth_states SET payload = '{' WHERE kind = 'init'")
            .await
            .unwrap();
        admin.commit().await.unwrap();
        let unreadable = || async {
            assert!(matches!(
                srv.state.oauth_init_state_store.try_peek(&state).await,
                Err(omts_storage::StorageError::QueryFailed(_))
            ));
        };
        unreadable().await;
        let resp = exchange_as(&srv, SHELL_ORIGIN, ip, "unused", &state, &token).await;
        rejected(resp, StatusCode::INTERNAL_SERVER_ERROR, "internal error").await;
        unreadable().await;
    }

    #[tokio::test]
    async fn init_with_a_failed_state_write_does_not_start_an_unredeemable_login() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.into()),
            fail_init_writes: true,
            ..Default::default()
        })
        .await;
        seed_mock_github(&srv).await;
        let resp = system_browser_init(&srv, None, "shell", "198.51.100.9").await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!resp.headers().contains_key("set-cookie"));
        assert_eq!(json(resp).await, json!({"error":"internal error"}));
    }

    #[test]
    fn poll_token_check_is_the_exchange_token_check() {
        let src = include_str!("handler_oauth_json.rs");
        let poll = src
            .find("pub async fn handle_oauth_poll")
            .expect("the poll handler");
        let end = src[poll..]
            .find("\npub async fn ")
            .map(|offset| poll + offset)
            .unwrap_or(src.len());
        let body = &src[poll..end];
        assert!(
            body.contains("if !poll_token_matches(crypto, &req.poll_token, &req.state)"),
            "the poll must go through poll_token_matches"
        );
        assert!(
            !body.contains("plain == format!("),
            "no plain string comparison of the unsealed token"
        );
    }

    /// The W1-01 attack against a shell-exchange flow, over the real HTTP
    /// stack: the attacker ran init and holds state + poll_token, and the
    /// victim's browser finished the consent. The callback page cannot
    /// redeem anything, and every poll the attacker can make finds nothing
    /// — from their own network, from the victim's own /24 (the step-1
    /// residual), and from loopback.
    #[tokio::test]
    async fn attacker_initiated_shell_flow_leaves_nothing_for_the_attacker_to_claim() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let victim = seed_user(&srv.state.store, "user-w101s-attack", "s-attack").await;
        seed_link(&srv.state.store, "github-main", &victim.id, "4242", "victim").await;
        let attacker = "198.51.100.9";
        let victim_browser = "203.0.113.7";

        let (state, poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", attacker).await).await;

        // The victim's browser reaches the callback page with the victim's
        // code and the attacker's state.
        let resp = exchange_as(&srv, &srv.url(), victim_browser, "victim-code", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "handoff required");
        assert!(body.get("jwt_token").is_none(), "{body}");

        // The attacker's valid pair finds no grant, from anywhere.
        for ip in [attacker, "203.0.113.8", "127.0.0.1"] {
            let resp = poll_as(&srv, ip, &state, &poll_token).await;
            assert_eq!(resp.status(), StatusCode::NO_CONTENT, "poll from {ip}");
            assert!(
                resp.json::<Value>().await.is_err(),
                "a 204 carries no body"
            );
        }
        // The grant store holds nothing under the state.
        assert!(srv
            .state
            .oauth_poll_grant
            .try_peek(&state)
            .await
            .expect("the grant store is readable")
            .is_none(), "nothing parked");
        // And no exchange was recorded as delivering anything.
        let rows = exchange_audits(&srv).await;
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0].0, "handoff_required");
    }

    #[tokio::test]
    async fn shell_exchange_with_the_poll_token_delivers_the_jwt_to_the_shell() {
        let srv = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            trust_proxy: Some(true),
            oauth_allow_legacy_system_browser: Some(false),
            ..Default::default()
        })
        .await;
        seed_mock_github(&srv).await;
        let victim = seed_user(&srv.state.store, "user-w101s-deliver", "s-deliver").await;
        seed_link(&srv.state.store, "github-main", &victim.id, "4242", "victim").await;
        let phone = "203.0.113.20";

        let (state, poll_token) = init_pair(system_browser_init(&srv, None, "shell", phone).await).await;
        // Before anything is redeemed the poll has nothing (not an error).
        let resp = poll_as(&srv, phone, &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // The browser's callback page.
        let resp = exchange_as(&srv, &srv.url(), "203.0.113.7", "victim-code", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // The shell's page, with the code handed back and its poll token.
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers().get(axum::http::header::SET_COOKIE).is_none(),
            "a shell exchange sets no cookie"
        );
        let body = json(resp).await;
        assert!(body.get("delivered_via").is_none(), "{body}");
        let jwt = body["jwt_token"].as_str().expect("jwt in the response");
        let claims = srv.state.jwt.validate(jwt).expect("delivered jwt validates");
        assert_eq!(claims.user_id, victim.id);
        assert_eq!(body["user"]["id"], victim.id);
        assert_eq!(body["user"]["username"], "s-deliver");

        // One-shot: the state is spent.
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(resp).await["error"], "state invalid or expired");

        // The poll can never deliver anything for it: a definite answer.
        for ip in [phone, "198.51.100.9"] {
            let resp = poll_as(&srv, ip, &state, &poll_token).await;
            assert_eq!(resp.status(), StatusCode::GONE, "poll from {ip}");
            let body = json(resp).await;
            assert_eq!(body["error"], "state redeemed directly");
            assert!(body.get("jwt_token").is_none(), "{body}");
        }

        // One audit row per request: the page's refusal, then the shell's
        // redemption — both marked as the shell exchange, from their own
        // networks.
        let rows = exchange_audits(&srv).await;
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(results, ["delivered", "handoff_required"], "{rows:#?}");
        assert!(rows.iter().all(|r| r.4 == "shell" && r.2 == "login"), "{rows:#?}");
        assert!(rows.iter().any(|r| r.0 == "delivered" && r.1 == 200), "{rows:#?}");
    }

    #[tokio::test]
    async fn shell_exchange_with_a_valid_token_from_a_browser_origin_is_refused() {
        let srv = proxy_server().await;
        seed_mock_github_as(&srv, "github-main", &["https://mirror.example/oauth-callback"]).await;
        let victim = seed_user(&srv.state.store, "user-w101s-origin", "s-origin").await;
        seed_link(&srv.state.store, "github-main", &victim.id, "4242", "victim").await;

        let (state, poll_token) =
            init_pair(system_browser_init(&srv, None, "shell", "203.0.113.20").await).await;

        // The registered callback origin, token in hand: still a browser.
        let resp = exchange_as(&srv, &srv.url(), "203.0.113.20", "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "origin does not match callback target");
        assert!(body.get("jwt_token").is_none(), "{body}");
        // A registered mirror origin passes the allow-list, not this rule.
        let resp = exchange_as(&srv,
            "https://mirror.example",
            "203.0.113.20",
            "victim-code",
            &state,
            &poll_token,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json(resp).await["error"],
            "origin does not match callback target"
        );

        // Nothing spent: the shell page goes through.
        let resp = exchange_as(&srv, SHELL_ORIGIN, "203.0.113.20", "victim-code", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK, "the state survived");
        let rows = exchange_audits(&srv).await;
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(results, ["delivered", "origin_rejected", "origin_rejected"], "{rows:#?}");
    }

    #[tokio::test]
    async fn shell_link_exchange_binds_for_the_initiating_account_without_a_poll() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let initiator = seed_user(&srv.state.store, "user-w101s-linker", "s-linker").await;
        let jwt = jwt_for(&srv, &initiator);
        let phone = "203.0.113.20";

        let (state, poll_token) =
            init_pair(system_browser_init(&srv, Some(&jwt), "shell", phone).await).await;

        // The other browser's callback page.
        let resp = exchange_as(&srv, &srv.url(), "203.0.113.7", "5151-other", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(resp).await["error"], "handoff required");
        assert_eq!(linked_user_id(&srv, "5151").await, None, "nothing bound");

        // The shell: token, no session cookie or Bearer.
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "5151-other", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = json(resp).await;
        assert_eq!(body["linked"], true);
        assert_eq!(body["provider_id"], "github-main");
        assert!(body.get("delivered_via").is_none(), "{body}");
        assert_eq!(
            linked_user_id(&srv, "5151").await.as_deref(),
            Some(initiator.id.as_str()),
            "exactly the initiating account ends up bound"
        );
        // No poll step exists for it.
        let resp = poll_as(&srv, phone, &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::GONE);

        // The identity is taken now: a second account cannot bind it.
        let other = seed_user(&srv.state.store, "user-w101s-other", "s-other").await;
        let (state, poll_token) = init_pair(
            system_browser_init(&srv, Some(&jwt_for(&srv, &other)), "shell", phone).await,
        )
        .await;
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "5151-other", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json(resp).await["error"], "OAuth account already linked");

        // The initiating account is re-checked: it changed its password
        // between init and redemption.
        let (state, poll_token) =
            init_pair(system_browser_init(&srv, Some(&jwt), "shell", phone).await).await;
        srv.state
            .store
            .update_user_password(&initiator.id, "replacement-hash")
            .await
            .expect("bump auth version");
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "7777-later", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json(resp).await["error"], "link session revoked");
        assert_eq!(linked_user_id(&srv, "7777").await, None);

        // Audit: the page's refusal and the shell's binding, both naming the
        // initiating account; then the conflict and the revocation.
        let rows = exchange_audits(&srv).await;
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(
            results,
            ["account_refused", "already_linked", "handoff_required", "linked"],
            "{rows:#?}"
        );
        assert!(rows.iter().all(|r| r.2 == "link" && r.4 == "shell"), "{rows:#?}");
        let linked = rows.iter().find(|r| r.0 == "linked").expect("linked row");
        assert_eq!(linked.1, 200);
        assert_eq!(linked.3, initiator.id);
    }

    /// A not-linked sign-in in shell mode: the ticket (with the nonce its
    /// claim must present) is handed to the shell in the exchange response —
    /// the same ticket the poll used to deliver — and the browser that
    /// finished the consent never sees it.
    #[tokio::test]
    async fn shell_not_linked_login_hands_the_ticket_to_the_shell() {
        let srv = proxy_server().await;
        seed_mock_github(&srv).await;
        let phone = "203.0.113.20";

        let (state, poll_token) = init_pair(system_browser_init(&srv, None, "shell", phone).await).await;

        // The callback page gets the bare hint: no ticket in that browser.
        let resp = exchange_as(&srv, &srv.url(), "203.0.113.7", "9999-nobody", &state, "").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "handoff required");
        assert!(body.get("link_ticket").is_none(), "{body}");

        // The shell gets the ticket.
        let resp = exchange_as(&srv, SHELL_ORIGIN, phone, "9999-nobody", &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json(resp).await;
        assert_eq!(body["error"], "account not linked");
        assert_eq!(body["provider_id"], "github-main");
        assert!(body.get("link_hint").is_none(), "not the parked shape: {body}");
        assert!(body.get("jwt_token").is_none(), "{body}");
        let ticket = body["link_ticket"].as_str().expect("ticket for the shell").to_string();
        let nonce = body["flow_nonce"].as_str().expect("ticket nonce").to_string();
        assert_eq!(ticket.len(), 64);
        assert_eq!(nonce.len(), 64);
        assert_eq!(linked_user_id(&srv, "9999").await, None, "the ticket binds nothing by itself");

        // No parked outcome exists for it.
        let resp = poll_as(&srv, phone, &state, &poll_token).await;
        assert_eq!(resp.status(), StatusCode::GONE);

        // Sign-in-and-claim with the nonce the ticket arrived with.
        let user = seed_user(&srv.state.store, "user-w101s-claimant", "s-claimant").await;
        let (status, body) = claim_ticket(
            &srv,
            &ticket,
            &user,
            SHELL_ORIGIN,
            &nonce,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["linked"], true);
        assert_eq!(
            linked_user_id(&srv, "9999").await.as_deref(),
            Some(user.id.as_str())
        );

        let rows = exchange_audits(&srv).await;
        let mut results: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        results.sort();
        assert_eq!(results, ["handoff_required", "ticket_delivered"], "{rows:#?}");
    }

    #[tokio::test]
    async fn android_dev_handoff_is_bound_to_oauth_init() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let client = srv.no_redirect_client();
        let url = srv.url();
        for android_dev in [false, true] {
            let init = client
                .post(format!("{url}/api/v1/auth/oauth/init"))
                .json(&json!({
                    "provider_id": "github-main",
                    "callback_target": "system-browser",
                    "exchange_mode": "shell",
                    "android_dev": android_dev,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(init.status(), StatusCode::OK);
            let init = json(init).await;
            assert_eq!(init["android_dev"], android_dev);
            let state = init["state"].as_str().unwrap();

            let response = client
                .post(format!("{url}/api/v1/auth/oauth/exchange"))
                .header("origin", &url)
                .json(&json!({
                    "provider_id": "github-main",
                    "code": "probe",
                    "state": state,
                    "android_dev": !android_dev,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let expected = if android_dev {
                super::ANDROID_DEV_HANDOFF_REQUIRED
            } else {
                "handoff required"
            };
            assert_eq!(json(response).await["error"], expected);
            assert!(srv.state.oauth_init_state_store.try_peek(state).await.unwrap().is_some());
        }
    }

    /// The init side: the server records the requested mode on the state and
    /// says so in the response (the page's go signal); an omitted field is
    /// the callback-page exchange as before; a mode it cannot honour is
    /// refused rather than silently downgraded.
    #[tokio::test]
    async fn init_echoes_the_exchange_mode_and_refuses_what_it_cannot_honour() {
        let srv = test_server_with_crypto(TEST_CRYPTO_SECRET).await;
        seed_mock_github(&srv).await;
        let client = srv.no_redirect_client();
        let ip = "203.0.113.20";

        // "shell": echoed, and recorded on the state.
        let body = json(system_browser_init(&srv, None, "shell", ip).await).await;
        assert_eq!(body["exchange_mode"], "shell");
        let stored = srv
            .state
            .oauth_init_state_store
            .try_peek(body["state"].as_str().expect("state"))
            .await
            .expect("the state is readable")
            .expect("the state is stored");
        assert!(stored.user_id.contains(r#""exchange_mode":"shell""#), "{stored:?}");
        assert!(!body["poll_token"].as_str().unwrap().is_empty());

        // Omitted: the callback-page exchange, exactly as before.
        let body = json(system_browser_init(&srv, None, "", ip).await).await;
        assert_eq!(body["exchange_mode"], "");
        let stored = srv
            .state
            .oauth_init_state_store
            .try_peek(body["state"].as_str().expect("state"))
            .await
            .expect("the state is readable")
            .expect("the state is stored");
        assert!(stored.user_id.contains(r#""exchange_mode":""#), "{stored:?}");

        // Anything else is refused — never downgraded to the exchange the
        // caller was explicitly trying not to use.
        for mode in ["browser", "SHELL", "shell "] {
            let resp = system_browser_init(&srv, None, mode, ip).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "mode {mode:?}");
            assert_eq!(json(resp).await["error"], "exchange_mode must be shell");
        }

        // Outside the system-browser target it means nothing.
        let resp = client
            .post(format!("{}/api/v1/auth/oauth/init", srv.url()))
            .json(&json!({
                "provider_id": "github-main",
                "callback_target": "browser",
                "flow_nonce": TEST_FLOW_NONCE,
                "exchange_mode": "shell",
            }))
            .send()
            .await
            .expect("init");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json(resp).await["error"],
            "exchange_mode applies to system-browser only"
        );
    }

    #[test]
    fn exchange_outcome_classification_covers_the_shell_exchange() {
        use serde_json::json;
        let classify = |status, body| classify_exchange_outcome(status, Some(&body));

        assert_eq!(
            classify(StatusCode::OK, json!({"jwt_token": "x", "user": {}})),
            ExchangeOutcome::Delivered
        );
        assert_eq!(
            classify(StatusCode::OK, json!({"linked": true, "provider_id": "p"})),
            ExchangeOutcome::Linked
        );
        assert_eq!(
            classify(StatusCode::OK, json!({"linked": false})),
            ExchangeOutcome::Error,
            "a bare linked:false is not the exchange's shape"
        );
        assert_eq!(
            classify(StatusCode::FORBIDDEN, json!({"error": "handoff required"})),
            ExchangeOutcome::HandoffRequired
        );
        assert_eq!(
            classify(StatusCode::FORBIDDEN, json!({"error": "poll token invalid"})),
            ExchangeOutcome::PollTokenRejected
        );
        assert_eq!(
            classify(
                StatusCode::FORBIDDEN,
                json!({"error": "account not linked", "link_ticket": "t", "flow_nonce": "n"})
            ),
            ExchangeOutcome::TicketDelivered
        );
        assert_eq!(
            classify(
                StatusCode::FORBIDDEN,
                json!({"error": "account not linked", "link_hint": "manual_link"})
            ),
            ExchangeOutcome::TicketParked
        );
        assert_eq!(
            classify(StatusCode::OK, json!({"status": "ok", "delivered_via": "poll"})),
            ExchangeOutcome::Parked
        );
        assert_eq!(
            classify(StatusCode::CONFLICT, json!({"error": "OAuth account already linked"})),
            ExchangeOutcome::AlreadyLinked
        );
    }
}

/// Only the identity linked to the challenged account may redeem a one-shot grant.
async fn complete_oauth_exchange_reauth(
    state: &AppState,
    provider: &omt_common::models::OAuthProvider,
    link_user_id: Option<String>,
    grant_purpose: &str,
    remote_user: crate::oauth::OAuthUser,
) -> Response {
    let Some(link_user_id) = link_user_id else {
        tracing::warn!("reauth exchange: challenge not minted under a JWT session");
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "state invalid"})),
        )
            .into_response();
    };

    let owner = match state
        .store
        .get_user_by_oauth(&provider.id, &remote_user.external_user_id)
        .await
    {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "identity is not linked to this account"})),
            )
                .into_response();
        }
    };
    if owner.id != link_user_id {
        tracing::warn!(
            challenger = %link_user_id,
            identity_owner = %owner.id,
            "reauth exchange: provider identity belongs to a different account"
        );
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "identity is not linked to this account"})),
        )
            .into_response();
    }

    let grant = generate_state_nonce();
    state
        .oauth_reauth_grant_store(grant_purpose)
        .put(&grant, &link_user_id)
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "purpose": grant_purpose,
            "reauth_grant": grant,
        })),
    )
        .into_response()
}

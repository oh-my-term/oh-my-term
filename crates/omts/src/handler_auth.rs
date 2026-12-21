use axum::{
    extract::{ConnectInfo, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::auth;
use crate::oauth;
use crate::server::AppState;

pub(crate) const PASSWORD_LOGIN_ENABLED: &str = "password_login_enabled";
pub(crate) const OPEN_REGISTRATION: &str = "open_registration";
pub(crate) const PASSWORD_REGISTRATION_ENABLED: &str = "password_registration_enabled";
pub(crate) const PROVIDER_REGISTRATION_ENABLED: &str = "provider_registration_enabled";
pub(crate) const REGISTRATION_APPROVAL_REQUIRED: &str = "registration_approval_required";
pub(crate) const PENDING_APPROVAL: &str = "pending_approval";

pub(crate) async fn password_login_enabled(state: &AppState) -> bool {
    match state.store.get_config(PASSWORD_LOGIN_ENABLED).await {
        Ok(value) => value != "0",
        Err(error) => {
            tracing::warn!(%error, "could not read password login setting");
            false
        }
    }
}

pub(crate) async fn registration_approval_required(state: &AppState) -> bool {
    match state.store.get_config(REGISTRATION_APPROVAL_REQUIRED).await {
        Ok(value) => value == "1",
        Err(error) => {
            tracing::warn!(%error, "could not read registration approval setting");
            true
        }
    }
}

/// Display one consistent set of flags. On a read error, mirror the login and
/// signup handlers' restrictive defaults. An absent key on a healthy DB is different.
pub(crate) async fn settings_for_display(
    state: &AppState,
    keys: &[&str],
) -> HashMap<String, String> {
    state.store.get_configs(keys).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read settings");
        HashMap::from([
            (PASSWORD_LOGIN_ENABLED.into(), "0".into()),
            (REGISTRATION_APPROVAL_REQUIRED.into(), "1".into()),
        ])
    })
}

pub(crate) async fn self_registration_allowed(state: &AppState, method_switch: &str) -> bool {
    match state
        .store
        .config_pair_enabled(OPEN_REGISTRATION, method_switch)
        .await
    {
        Ok(enabled) => enabled,
        Err(error) => {
            tracing::warn!(%error, method_switch, "could not read registration policy");
            false
        }
    }
}

pub(crate) fn account_disabled_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "account disabled",
            "message": "This account is disabled. Contact an administrator to enable it.",
        })),
    )
        .into_response()
}

// Helper: extract a named cookie from the Cookie header

fn extract_cookie(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|c| {
                let c = c.trim();
                c.strip_prefix(&format!("{}=", name))
                    .map(|val| val.to_string())
            })
        })
}

/// Build the Set-Cookie header value for the session cookie. `tls` is the
/// deployment's `https_frontend`: behind https it also changes the cookie's
/// name to `__Host-jwt_token` (issue #16 B1-05, see `cookie::session_cookie`).
fn jwt_cookie(token: &str, tls: bool, max_age_secs: u64, url_prefix: &str) -> String {
    crate::cookie::session_cookie(token, tls, url_prefix, max_age_secs as i64)
}

/// Summarize a User-Agent string to a short label (browser + OS).
fn summarize_user_agent(ua: &str) -> String {
    // Keep it simple: truncate to 128 chars
    if ua.len() > 128 {
        ua[..128].to_string()
    } else {
        ua.to_string()
    }
}

// POST /auth/login

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Rate-bucket identity for a login username. MySQL's utf8mb4_bin is a
/// PAD SPACE collation — trailing ASCII spaces compare equal, so
/// "admin", "admin " and "admin   " are the same DB row and MUST share one
/// failure budget or each variant buys a fresh one (#239 R6). Over-merging
/// (a distinct account whose name differs only by trailing spaces) is
/// accepted: it only couples their rate budgets, never their auth.
pub(crate) fn canonical_login_username(username: &str) -> &str {
    username.trim_end_matches(' ')
}

/// users.username is VARCHAR(190) (utf8mb4): a longer login username used
/// to reach MySQL as the login-budget key and die with error 1406 — an
/// unauthenticated 500 plus the full attacker-controlled string in the
/// error log (codex budget review P2). Refuse it as a plain failed login
/// BEFORE the budget row is touched; the log-side truncation keeps the
/// same input out of tracing.
fn login_username_key(username: &str) -> Result<&str, &'static str> {
    let key = canonical_login_username(username);
    if key.chars().count() > 190 {
        return Err("invalid credentials");
    }
    Ok(key)
}

fn trunc_for_log(key: &str) -> String {
    const MAX: usize = 64;
    if key.chars().count() <= MAX {
        key.to_string()
    } else {
        let cut: String = key.chars().take(MAX).collect();
        format!("{cut}…(+{} chars)", key.chars().count() - MAX)
    }
}

/// Return one token to the shared per-account budget. The attempt this
/// reservation belonged to did NOT count as a failure (password verified,
/// or the Argon2 queue was busy), so the token must not stay consumed. A
/// refund failure only logs: the login itself already succeeded / is
/// being rejected as busy, and failing here would turn a healthy login
/// into a 500 for a bookkeeping write.
pub(crate) async fn refund_login_budget(
    state: &Arc<crate::server::AppState>,
    username_key: &str,
    acquired_at: chrono::DateTime<chrono::Utc>,
) {
    if let Err(e) = state
        .store
        .login_budget_refund(
            username_key,
            state.login_budget.capacity,
            state.login_budget.window,
            acquired_at,
        )
        .await
    {
        tracing::warn!(username = %username_key, error = %e, "login budget refund failed (token stays consumed)");
    }
}

/// Take one token from the shared per-account login budget for a
/// self-service endpoint that re-confirms the password of an already
/// authenticated caller (change password, TOTP setup / enable / disable —
/// issue #16 W1-07).
///
/// It is the same bucket a wrong password at login spends, so guessing
/// through either door costs the same: 5 per 15 minutes per account, kept in
/// MySQL and shared by every node. `Ok(None)` = budget exhausted (answer
/// 429; nothing was taken). `Err` is the fail-closed response when the
/// bucket itself cannot be read, as at login. The caller hands the token
/// back with [`refund_login_budget`] once the password is proven or the
/// Argon2 work budget turned out busy; a wrong password leaves it spent.
pub(crate) async fn acquire_confirmation_budget(
    state: &Arc<crate::server::AppState>,
    username: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, Response> {
    let key = canonical_login_username(username);
    match state
        .store
        .login_budget_acquire(
            key,
            state.login_budget.capacity,
            state.login_budget.window,
        )
        .await
    {
        Ok(budget) if budget.allowed => Ok(Some(budget.acquired_at)),
        Ok(_) => {
            tracing::debug!(user = %trunc_for_log(key), "login_limit blocked a self-service password confirmation");
            Ok(None)
        }
        Err(e) => {
            tracing::error!(user = %trunc_for_log(key), error = %e, "login budget acquire failed (self-service confirmation)");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response())
        }
    }
}

pub async fn handle_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Response {
    let ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);

    // issue #16 W1-03: attempts per IP regardless of outcome. The failure
    // bucket below hands its token back on success, so a caller holding any
    // valid password could keep both global Argon2 permits busy forever at
    // ~1 attempt per 28 ms. Checked first so a blocked attempt consumes
    // nothing from the failure bucket.
    if !state.ip_login_attempt_limit.allow(&ip) {
        tracing::debug!(ip = %ip, "ip_login_attempt_limit blocked login attempt");
        let mut body = crate::error_codes::error_body(
            crate::error_codes::AUTH_LOGIN_RATE_LIMITED,
            "too many sign-in attempts from this network, please try again in ~5 minutes",
        );
        // Stable marker for the sign-in page's localized copy (issue #16
        // codex r2): the code is shared with the 15-minute failure limit.
        body["reason"] = serde_json::Value::String("ip_login_attempts".to_string());
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "300")],
            Json(body),
        )
            .into_response();
    }
    // IP-based rate limit keys by the trusted proxy's X-Real-IP only when
    // `trust_proxy` is enabled; otherwise it falls back to the TCP peer.
    // Checked before the username limit so rotating-username bots still
    // get blocked.
    //
    // #239 R6 (review round 2): the IP budget is ATOMICALLY acquired, same
    // as the account budget — a non-consuming check let N concurrent
    // requests with different usernames from one IP all pass and each start
    // an expensive verification. The acquired token is refunded on success
    // / budget-busy and stays consumed on failure (the consumption IS the
    // failure; no second record_failure). Cheap rejections at the username
    // gate also keep the token: retry storms are exactly what the IP
    // budget exists to bound.
    if !state.ip_login_limit.try_acquire(&ip) {
        // Per-attempt blocks log at DEBUG — the aggregate per-sweep line from
        // RateLimiter::cleanup is the bounded signal (issue #210 S7).
        tracing::debug!(ip = %ip, "ip_login_limit blocked login attempt");
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "900")],
            Json(crate::error_codes::error_body(
                crate::error_codes::AUTH_LOGIN_RATE_LIMITED,
                "too many login attempts from this network, please try again in ~15 minutes",
            )),
        )
            .into_response();
    }
    let ip_acquired_at = std::time::Instant::now();

    // Per-username rate limiting: 5 failed attempts per 15 minutes.
    // Atomic acquire-and-consume (#239 R6): concurrent requests for the
    // same account can no longer all pass a non-consuming check and start
    // the expensive password verification. The token is refunded on
    // success / budget-busy and stays consumed on failure.
    let username_key = match login_username_key(&req.username) {
        Ok(k) => k,
        Err(msg) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(crate::error_codes::error_body(
                    crate::error_codes::AUTH_LOGIN_FAILED,
                    msg,
                )),
            )
                .into_response();
        }
    };
    // Per-account budget (4.2.32 audit F-3 slow batch): a MySQL token
    // bucket shared by every omts node; a restart does not restore drained
    // budget. A DB failure fails CLOSED — no local fallback, because a
    // node that cannot see the shared budget must not hand out its own.
    let username_budget = match state
        .store
        .login_budget_acquire(
            username_key,
            state.login_budget.capacity,
            state.login_budget.window,
        )
        .await
    {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(username = %trunc_for_log(username_key), error = %e, "login budget acquire failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(crate::error_codes::error_body(
                    crate::error_codes::AUTH_LOGIN_RATE_LIMITED,
                    "login temporarily unavailable, please try again later",
                )),
            )
                .into_response();
        }
    };
    if !username_budget.allowed {
        tracing::debug!(username = %username_key, "login_limit blocked login attempt");
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(crate::error_codes::error_body(
                crate::error_codes::AUTH_LOGIN_RATE_LIMITED,
                "too many login attempts, please try again later",
            )),
        )
            .into_response();
    }

    // Issue #210 S7: the verification below runs under the process-wide
    // Argon2 work budget (bounded concurrency, spawn_blocking, fail-closed
    // after the queue wait) — per-IP/per-username rate limits cap attempts
    // per key, but only the budget caps GLOBAL concurrent cost.

    // Dummy hash for timing-attack prevention
    let dummy_hash = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    let user = state.store.get_user_by_username(&req.username).await.ok();

    let hash = user
        .as_ref()
        .map(|u| u.password_hash.as_str())
        .unwrap_or(dummy_hash);

    let password_ok = match auth::verify_password_bounded(&state, &req.password, hash).await {
        Ok(ok) => ok,
        // Budget ran dry between the probe and the verify: this must NOT
        // look like "invalid credentials" (the user would retry-storm a
        // saturated server); surface the busy state instead.
        Err(_) => {
            // The attempt did not complete — return the username and IP
            // tokens to their buckets, bound to their acquisition windows
            // (#239 R6, refund binding per review round 2).
            refund_login_budget(&state, username_key, username_budget.acquired_at).await;
            state.ip_login_limit.refund(&ip, ip_acquired_at);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "5")],
                // SERVER_BUSY, not AUTH_LOGIN_RATE_LIMITED: this is transient
                // load (Argon2 semaphore saturated), not the user exceeding a
                // budget — the buckets were refunded above (codex diff round
                // 2, item 3).
                Json(crate::error_codes::error_body(
                    crate::error_codes::SERVER_BUSY,
                    "server busy, please try again shortly",
                )),
            )
                .into_response();
        }
    };

    let user = match user {
        // #28: disabled_inactive may CONTINUE authenticating — the
        // login-finish transaction decides recovery (an admin-disabled
        // account never reaches here).
        Some(u) if password_ok && matches!(u.status.as_str(), "active" | "disabled_inactive" | PENDING_APPROVAL) => u,
        _ => {
            // Both budget tokens were already consumed atomically by
            // try_acquire and stay consumed — the consumption IS the failed
            // attempt; no second record_failure (#239 R6).
            return (
                StatusCode::UNAUTHORIZED,
                Json(crate::error_codes::error_body(
                    crate::error_codes::AUTH_LOGIN_FAILED,
                    "invalid credentials",
                )),
            )
                .into_response();
        }
    };

    // Password verified — return the rate-budget tokens to their buckets
    // (bound to their acquisition windows; #239 R6). Everything below
    // (TOTP ticket / trusted-device / JWT issue) is cheap bookkeeping.
    refund_login_budget(&state, username_key, username_budget.acquired_at).await;
    state.ip_login_limit.refund(&ip, ip_acquired_at);

    if user.status == PENDING_APPROVAL {
        return account_disabled_response();
    }

    // TOTP check
    if user.totp_enabled {
        // Check for trusted device via trust_token cookie
        if let Some(trust_token) = extract_cookie(&headers, "trust_token") {
            let hash = auth::hash_token(&trust_token);
            if let Ok(td) = state.store.get_trusted_device_by_hash(&hash).await {
                if td.user_id == user.id && td.expires_at > chrono::Utc::now() {
                    // Trusted device — skip TOTP; authentication is
                    // complete, so the finisher decides recovery (#28).
                    return finish_login_and_issue(&state, &user).await;
                }
            }
        }

        // Need TOTP verification — create login ticket
        let ticket = state
            .login_tickets
            .create(&user.id, user.auth_version)
            .await;
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "requires_totp": true,
                "login_ticket": ticket,
            })),
        )
            .into_response();
    }

    // No TOTP — authentication is complete.
    finish_login_and_issue(&state, &user).await
}

/// #28 login-finish: authentication FULLY succeeded — run the
/// complete_login transaction (recovery for disabled_inactive /
/// last_login_at refresh) and sign the JWT from the snapshot it returns
/// (recovery bumps auth_version; the pre-auth snapshot would mint an
/// instantly-invalid token). Rejected means the row changed under us
/// (admin disabled mid-login) — same surface as bad credentials.
async fn finish_login_and_issue(state: &AppState, user: &omt_common::models::User) -> Response {
    match state
        .store
        .complete_login(&user.id, user.auth_version)
        .await
    {
        Ok(omts_storage::CompleteLoginOutcome::Allowed {
            user,
            recovered,
            recovered_disabled_at,
        }) => {
            if recovered {
                tracing::info!(user_id = %user.id, "inactivity: account recovered by login");
                crate::inactivity::park_recovery_hint(state, &user.id, recovered_disabled_at).await;
            }
            issue_jwt_response(state, &user)
        }
        Ok(omts_storage::CompleteLoginOutcome::Rejected) => (
            StatusCode::UNAUTHORIZED,
            Json(crate::error_codes::error_body(
                crate::error_codes::AUTH_LOGIN_FAILED,
                "invalid credentials",
            )),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("complete_login: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response()
        }
    }
}

fn issue_jwt_response(state: &AppState, user: &omt_common::models::User) -> Response {
    match state
        .jwt
        .issue(&user.id, &user.username, &user.role, user.auth_version)
    {
        Ok(token_str) => {
            let cookie = jwt_cookie(
                &token_str,
                state.config.https_frontend,
                state.jwt.ttl.as_secs(),
                &state.config.url_prefix,
            );
            Response::builder()
                .status(StatusCode::OK)
                .header("set-cookie", cookie)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"ok": true, "token": token_str}).to_string(),
                ))
                .unwrap()
        }
        Err(e) => {
            tracing::error!("issue jwt: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response()
        }
    }
}

// POST /auth/totp-verify

#[derive(Deserialize)]
pub struct TotpVerifyRequest {
    pub login_ticket: String,
    pub code: String,
    #[serde(default)]
    pub remember_device: bool,
    pub remember_days: Option<u32>,
}

pub async fn handle_totp_verify(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<TotpVerifyRequest>,
) -> Response {
    let ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);

    // Consume login ticket
    let ticket_identity = match state.login_tickets.consume(&req.login_ticket).await {
        Some(identity) => identity,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid or expired login ticket"})),
            )
                .into_response();
        }
    };

    // Get user
    let user = match state.store.get_user_by_id(&ticket_identity.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    // #28: disabled_inactive may finish authenticating (recovery happens
    // in the login-finish transaction after the TOTP code verifies).
    if user.auth_version != ticket_identity.auth_version
        || !matches!(user.status.as_str(), "active" | "disabled_inactive")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "login ticket was revoked"})),
        )
            .into_response();
    }

    // Rate limit BEFORE TOTP verification — prevents stockpiled tickets
    // from bypassing the budget. `allow` CONSUMES per attempt (success and
    // failure alike, 4.2.32 audit F-3): a holder of the password plus an
    // intercepted code must not be able to exchange tickets indefinitely
    // just because their attempts never "fail".
    // Same shared per-account budget as the password stage (F-3 slow
    // batch): every TOTP submission consumes — success and failure alike —
    // so stockpiled tickets cannot outwait the budget. Fail CLOSED on DB
    // errors: no local fallback.
    let budget = match state
        .store
        .login_budget_acquire(
            &user.username,
            state.login_budget.capacity,
            state.login_budget.window,
        )
        .await
    {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(username = %user.username, error = %e, "login budget acquire failed (totp)");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };
    if !budget.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "too many login attempts, please try again later"})),
        )
            .into_response();
    }
    if !state.ip_login_limit.check(&ip) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "900")],
            Json(serde_json::json!({
                "error": "too many login attempts from this network, please try again in ~15 minutes"
            })),
        )
            .into_response();
    }

    // Decrypt TOTP secret
    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            tracing::error!("TOTP verify: crypto service not configured");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    let secret = match crypto.decrypt(&user.totp_secret_encrypted) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("TOTP secret decrypt failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    // Verify TOTP code, then consume its timestep: one code, one use
    // (F-3). The username budget has already been consumed by `allow`
    // above; the ip-side failure counter keeps its failure-only semantics.
    let matched_step = match auth::verify_totp_step(&secret, &user.username, &req.code) {
        Ok(step) => step,
        Err(e) => {
            tracing::error!("TOTP verify failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };
    let Some(matched_step) = matched_step else {
        state.ip_login_limit.record_failure(&ip);
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "invalid TOTP code"})),
        )
            .into_response();
    };
    match state
        .store
        .record_totp_step(&user.id, matched_step, &user.totp_secret_encrypted)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            state.ip_login_limit.record_failure(&ip);
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "TOTP code already used"})),
            )
                .into_response();
        }
        Err(e) => {
            // Fail closed: never mint the JWT when the consumption record
            // cannot be written (F-3); report a server error, not a
            // misleading "already used".
            tracing::error!(user_id = %user.id, error = %e, "totp step consume failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    // Authentication is complete — run the #28 login-finish transaction
    // first (recovery bumps auth_version; the JWT MUST be signed from
    // the post-transaction snapshot).
    let user = match state
        .store
        .complete_login(&user.id, user.auth_version)
        .await
    {
        Ok(omts_storage::CompleteLoginOutcome::Allowed {
            user,
            recovered,
            recovered_disabled_at,
        }) => {
            if recovered {
                tracing::info!(user_id = %user.id, "inactivity: account recovered by totp login");
                crate::inactivity::park_recovery_hint(&state, &user.id, recovered_disabled_at)
                    .await;
            }
            user
        }
        Ok(omts_storage::CompleteLoginOutcome::Rejected) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "login ticket was revoked"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("complete_login: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    // Issue JWT
    let token_str = match state
        .jwt
        .issue(&user.id, &user.username, &user.role, user.auth_version)
    {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("issue jwt: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    let jwt_cookie_val = jwt_cookie(
        &token_str,
        state.config.https_frontend,
        state.jwt.ttl.as_secs(),
        &state.config.url_prefix,
    );

    // Handle remember_device
    if req.remember_device {
        let remember_days = req.remember_days.unwrap_or(30).min(365);
        let trust_token = auth::generate_token();
        let trust_token_hash = auth::hash_token(&trust_token);

        let ua = headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("unknown");

        let ip = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .unwrap_or("unknown")
            .to_string();

        let now = chrono::Utc::now();
        let expires_at = now + chrono::Duration::days(remember_days as i64);

        let td = omt_common::models::TrustedDevice {
            id: 0,
            user_id: user.id.clone(),
            display_name: summarize_user_agent(ua),
            trust_token_hash,
            user_agent_summary: summarize_user_agent(ua),
            ip,
            expires_at,
            created_at: now,
            last_used_at: now,
        };

        if let Err(e) = state.store.create_trusted_device(&td).await {
            tracing::error!("create trusted device: {}", e);
            // Non-fatal — still return the JWT
        }

        let trust_cookie = crate::cookie::CookieBuilder {
            name: "trust_token",
            value: &trust_token,
            http_only: true,
            secure: state.config.https_frontend,
            same_site: crate::cookie::SameSite::Strict,
            max_age_secs: Some(remember_days as i64 * 86400),
        }
        .build(&state.config.url_prefix);

        return Response::builder()
            .status(StatusCode::OK)
            .header("set-cookie", jwt_cookie_val)
            .header("set-cookie", trust_cookie)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({"ok": true, "token": token_str}).to_string(),
            ))
            .unwrap();
    }

    Response::builder()
        .status(StatusCode::OK)
        .header("set-cookie", jwt_cookie_val)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({"ok": true, "token": token_str}).to_string(),
        ))
        .unwrap()
}

#[cfg(test)]
mod register_duplicate_tests {
    // MySQL reports UNIQUE violations as "Duplicate entry ..." (not
    // "...UNIQUE constraint failed..." like SQLite) — the handler must map
    // them via StorageError::is_unique_violation(), never error-text
    // matching. Regression for review P0-1 (#197).
    use crate::test_utils::test_server;
    use reqwest::StatusCode;
    use serde_json::json;

    #[tokio::test]
    async fn duplicate_username_is_409_not_500() {
        let server = test_server().await;
        server
            .state
            .store
            .set_config("open_registration", "1")
            .await
            .expect("open registration");
        server.state.store
            .set_config(super::PASSWORD_REGISTRATION_ENABLED, "1")
            .await
            .expect("password registration");
        let client = reqwest::Client::new();

        let first = client
            .post(format!("{}/auth/register", server.url()))
            .json(&json!({
                "username": "dup-user",
                "password": "hunter2-but-longer",
                "display_name": "Dup User",
            }))
            .send()
            .await
            .expect("first register response");
        assert_eq!(first.status(), StatusCode::OK);

        let second = client
            .post(format!("{}/auth/register", server.url()))
            .json(&json!({
                "username": "dup-user",
                "password": "hunter2-but-longer",
                "display_name": "Dup User",
            }))
            .send()
            .await
            .expect("second register response");
        assert_eq!(
            second.status(),
            StatusCode::CONFLICT,
            "duplicate username must be 409, not 500"
        );
        let body: serde_json::Value = second.json().await.expect("body");
        assert_eq!(body["error"], "username already taken");
    }

    #[tokio::test]
    async fn register_rejects_whitespace_control_and_lookalike_usernames() {
        // issue #16 W1-09: a chosen username is limited to ASCII letters,
        // digits, `_ . -`. " admin" (leading space), a zero-width character
        // and a Cyrillic-а "аdmin" each used to become a separate account
        // that reads exactly like an existing one.
        let server = test_server().await;
        server
            .state
            .store
            .set_config("open_registration", "1")
            .await
            .expect("open registration");
        server.state.store
            .set_config(super::PASSWORD_REGISTRATION_ENABLED, "1")
            .await
            .expect("password registration");
        let client = reqwest::Client::new();
        let url = format!("{}/auth/register", server.url());
        let stem = format!("lookalike-{}", std::process::id());
        let register = |username: &str| {
            let url = url.clone();
            let client = client.clone();
            let username = username.to_string();
            async move {
                client
                    .post(url)
                    .json(&json!({
                        "username": username,
                        "password": "hunter2-but-longer",
                        "display_name": "Lookalike",
                    }))
                    .send()
                    .await
                    .expect("register response")
            }
        };

        for bad in [
            format!(" {stem}"),
            format!("{stem} "),
            format!("a b-{stem}"),
            format!("{stem}\t"),
            format!("а{stem}"),
            format!("{stem}\u{200b}"),
            format!("ad\u{0000}min-{stem}"),
            format!("{stem}@example.com"),
            format!("{stem}/x"),
            format!("中文-{stem}"),
        ] {
            let resp = register(&bad).await;
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "username={bad:?} must be refused"
            );
            let body: serde_json::Value = resp.json().await.expect("body");
            assert_eq!(
                body["error"],
                "username may only contain letters, digits, '_', '.' and '-'",
                "username={bad:?}"
            );
            assert!(
                server.state.store.get_user_by_username(&bad).await.is_err(),
                "username={bad:?} must not have been stored"
            );
        }

        // Length is still checked on its own, in characters.
        for (bad, error) in [
            ("ab".to_string(), "username must be 3-32 characters"),
            ("a".repeat(33), "username must be 3-32 characters"),
        ] {
            let resp = register(&bad).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "username={bad:?}");
            let body: serde_json::Value = resp.json().await.expect("body");
            assert_eq!(body["error"], error, "username={bad:?}");
        }

        // Every admitted character class, at both length bounds.
        for good in [
            format!("ab-._{stem}"),
            format!("A{stem}"),
            format!("{}{}", stem, "x".repeat(32 - stem.len())),
        ] {
            let resp = register(&good).await;
            assert_eq!(resp.status(), StatusCode::OK, "username={good:?}");
        }
    }
}

#[cfg(test)]
mod login_ticket_revocation_tests {
    use crate::test_utils::test_server;
    use reqwest::StatusCode;
    use serde_json::json;

    #[tokio::test]
    async fn password_change_revokes_previously_issued_totp_ticket() {
        let server = test_server().await;
        let ticket = server.state.login_tickets.create("test-admin", 0).await;
        server
            .state
            .store
            .update_user_password("test-admin", "replacement-hash")
            .await
            .expect("bump auth version");

        let response = reqwest::Client::new()
            .post(format!("{}/auth/totp-verify", server.url()))
            .json(&json!({
                "login_ticket": ticket,
                "code": "000000"
            }))
            .send()
            .await
            .expect("totp verify response");

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["error"],
            "login ticket was revoked"
        );
    }
}

// POST /auth/register

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: String,
}

pub async fn handle_register(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Response {
    if !self_registration_allowed(&state, PASSWORD_REGISTRATION_ENABLED).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "registration is not open"})),
        )
            .into_response();
    }

    // Validate input
    if let Some(msg) = auth::username_rejection(&req.username) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }

    if req.password.len() < auth::MIN_PASSWORD_LEN {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "password must be at least 8 characters"})),
        )
            .into_response();
    }

    // Hash password
    let password_hash = match auth::hash_password_bounded(&state, &req.password).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            tracing::error!("hash password: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({"error": "server busy, please try again shortly"})),
            )
                .into_response();
        }
    };

    let now = chrono::Utc::now();
    let user_id = uuid::Uuid::new_v4().to_string();
    let approval_required = registration_approval_required(&state).await;
    let display_name = if req.display_name.trim().is_empty() {
        req.username.clone()
    } else {
        req.display_name
    };

    let user = omt_common::models::User {
        id: user_id.clone(),
        username: req.username,
        display_name,
        email: String::new(),
        password_hash,
        role: "user".to_string(),
        totp_secret_encrypted: String::new(),
        totp_enabled: false,
        status: if approval_required { PENDING_APPROVAL } else { "active" }.to_string(),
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

    if let Err(e) = state.store.create_user(&user).await {
        // Check for duplicate username
        if e.is_unique_violation() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": "username already taken"})),
            )
                .into_response();
        }
        tracing::error!("create user: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    if let Err(error) = state.store.insert_audit(&omt_common::models::AuditEntry {
        id: 0,
        user_id: user_id.clone(),
        device_id: String::new(),
        action: "self_register_user".to_string(),
        source_ip: crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy),
        token_prefix: String::new(),
        details: serde_json::json!({"approval_required": approval_required}).to_string(),
        created_at: now,
    }).await {
        tracing::warn!(%error, %user_id, "could not audit user registration");
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "user_id": user_id, "approval_required": approval_required})),
    )
        .into_response()
}

/// Public provider discovery exposes only enabled providers and effective login policy.
pub async fn handle_list_providers(State(state): State<Arc<AppState>>) -> Response {
    let providers = state
        .store
        .list_public_oauth_providers()
        .await
        .unwrap_or_default();
    let settings = settings_for_display(
        &state,
        &[
            PASSWORD_LOGIN_ENABLED,
            OPEN_REGISTRATION,
            PASSWORD_REGISTRATION_ENABLED,
        ],
    )
    .await;
    let value = |key: &str| settings.get(key).map_or("", String::as_str);
    let password_login = value(PASSWORD_LOGIN_ENABLED) != "0";
    let password_registration = password_login
        && value(OPEN_REGISTRATION) == "1"
        && value(PASSWORD_REGISTRATION_ENABLED) == "1";

    Json(serde_json::json!({
        "providers": providers,
        "open_registration": password_registration,
        "password_login_enabled": password_login,
    }))
    .into_response()
}

// GET /login/oauth/{provider_id}

pub async fn handle_oauth_login(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(provider_id): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    // Look up provider from DB
    let provider = match state.store.get_oauth_provider(&provider_id).await {
        Ok(p) if p.enabled => p,
        Ok(_) => {
            return (
                StatusCode::NOT_FOUND,
                [("content-type", "text/plain")],
                "provider not found or disabled",
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                [("content-type", "text/plain")],
                "provider not found",
            )
                .into_response();
        }
    };

    // Decrypt app_secret
    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            tracing::error!("OAuth login: crypto service not configured");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error",
            )
                .into_response();
        }
    };

    let provider_impl = match oauth::resolve(&provider, crypto) {
        Ok(p) => p,
        Err(oauth::ResolveError::Unsupported(t)) => {
            tracing::error!("OAuth login: unsupported provider type: {}", t);
            return (
                StatusCode::BAD_REQUEST,
                [("content-type", "text/plain")],
                "unsupported provider type",
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("OAuth login: resolve provider: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error",
            )
                .into_response();
        }
    };

    // Generate state token
    let state_token = auth::generate_token();

    // Set oauth_state cookie
    let state_cookie = crate::cookie::CookieBuilder {
        name: "oauth_state",
        value: &state_token,
        http_only: true,
        secure: state.config.https_frontend,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(300),
    }
    .build(&state.config.url_prefix);

    // Native-app mode: a Tauri shell appends ?desktop=1 (desktop) or
    // ?platform=tauri (mobile). We record the platform in a server-side map
    // keyed by state_token so the callback can return the JWT via redirect to
    // the shell's origin instead of setting a cookie. A cookie-based finish
    // fails because the cross-site redirect chain through the OAuth provider
    // drops SameSite=Lax cookies and the shell reads the JWT from
    // localStorage, not cookies.
    if params.get("desktop").is_some_and(|v| v == "1") {
        state
            .oauth_native_app_state
            .put(&state_token, "desktop")
            .await;
    } else if params.get("platform").is_some_and(|v| v == "tauri") {
        state
            .oauth_native_app_state
            .put(&state_token, "mobile")
            .await;
    }

    let authorize_url = provider_impl.authorize_url(&state_token, &provider.redirect_uri);

    Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", state_cookie)
        .header("location", authorize_url)
        .body(axum::body::Body::empty())
        .unwrap()
}

// GET /auth/oauth/callback/{provider_id}

enum OAuthCallbackMode<'a> {
    Link {
        state_token: &'a str,
        clear_link_mode_cookie: &'a str,
    },
    Login {
        native_platform: Option<String>,
    },
}

async fn complete_oauth_callback_after_exchange(
    state: &AppState,
    provider_id: &str,
    provider: &omt_common::models::OAuthProvider,
    oauth_user: crate::oauth::OAuthUser,
    mode: OAuthCallbackMode<'_>,
    clear_state_cookie: &str,
) -> Response {
    match mode {
        OAuthCallbackMode::Link {
            state_token,
            clear_link_mode_cookie,
        } => {
            let (link_user_id, expected_auth_version) =
                match state.oauth_link_state.take_with_provider(state_token).await {
                    Some((uid, bound_provider, auth_version)) => {
                        // Reject if the provider that completed the callback differs
                        // from the one chosen when the link flow was initiated. The
                        // callback provider comes from the URL path and is otherwise
                        // unchecked, so without this an attacker could complete a
                        // link against a different provider than intended.
                        if let Some(bound) = bound_provider {
                            if bound != provider_id {
                                tracing::warn!(
                                    bound_provider = %bound,
                                    callback_provider = %provider_id,
                                    "oauth callback: provider mismatch during link, rejecting"
                                );
                                return build_callback_error_response(
                                    "provider mismatch",
                                    &[clear_state_cookie, clear_link_mode_cookie],
                                );
                            }
                        }
                        let auth_version = match auth_version {
                            Some(version) => version,
                            None => {
                                return build_callback_error_response(
                                    "link session revoked",
                                    &[clear_state_cookie, clear_link_mode_cookie],
                                );
                            }
                        };
                        (uid, auth_version)
                    }
                    None => {
                        return build_callback_error_response(
                            "link session expired or not found, please retry",
                            &[clear_state_cookie, clear_link_mode_cookie],
                        );
                    }
                };

            match state.store.get_user_access(&link_user_id).await {
                Ok(u) if u.status == "active" && u.auth_version == expected_auth_version => {}
                _ => {
                    return build_callback_error_response(
                        "link session revoked or user inactive",
                        &[clear_state_cookie, clear_link_mode_cookie],
                    );
                }
            }

            match crate::oauth::oauth_user_allowed(provider, &oauth_user) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!(
                        provider_id = %provider.id,
                        external_username = %oauth_user.external_username,
                        "oauth callback: github identity rejected by allow-list during link"
                    );
                    return build_callback_error_response(
                        "account not allowed",
                        &[clear_state_cookie, clear_link_mode_cookie],
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        provider_id = %provider.id,
                        error = %e,
                        "oauth callback: invalid github config_json, rejecting link"
                    );
                    return build_callback_error_response(
                        "account not allowed",
                        &[clear_state_cookie, clear_link_mode_cookie],
                    );
                }
            }

            let link = omt_common::models::UserOAuthLink {
                id: uuid::Uuid::new_v4().to_string(),
                user_id: link_user_id,
                provider_id: provider_id.to_string(),
                external_user_id: oauth_user.external_user_id,
                external_username: oauth_user.external_username,
                created_at: chrono::Utc::now(),
            };

            match state
                .store
                .create_user_oauth_link_if_auth_current(&link, expected_auth_version)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return build_callback_error_response(
                        "link session revoked",
                        &[clear_state_cookie, clear_link_mode_cookie],
                    );
                }
                Err(e) => {
                    if e.is_unique_violation() {
                        return build_callback_error_response(
                            "this OAuth account is already linked",
                            &[clear_state_cookie, clear_link_mode_cookie],
                        );
                    }
                    tracing::error!("OAuth callback: create link: {}", e);
                    return build_callback_error_response(
                        "failed to link account",
                        &[clear_state_cookie, clear_link_mode_cookie],
                    );
                }
            }

            let location = if provider.provider_type == "github" {
                oauth_redirect_with_notice(
                    &state.config.url_prefix,
                    "github_linked",
                    Some("linked"),
                )
            } else {
                crate::cookie::post_auth_redirect(&state.config.url_prefix)
            };

            Response::builder()
                .status(StatusCode::FOUND)
                .header("set-cookie", clear_state_cookie)
                .header("set-cookie", clear_link_mode_cookie)
                .header("location", location)
                .body(axum::body::Body::empty())
                .unwrap()
        }
        OAuthCallbackMode::Login { native_platform } => {
            match crate::oauth::oauth_user_allowed(provider, &oauth_user) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!(
                        provider_id = %provider.id,
                        external_username = %oauth_user.external_username,
                        "oauth callback: github identity rejected by allow-list during login"
                    );
                    return build_callback_error_response(
                        "account not allowed",
                        &[clear_state_cookie],
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        provider_id = %provider.id,
                        error = %e,
                        "oauth callback: invalid github config_json, rejecting login"
                    );
                    return build_callback_error_response(
                        "account not allowed",
                        &[clear_state_cookie],
                    );
                }
            }

            match state
                .store
                .get_user_by_oauth(provider_id, &oauth_user.external_user_id)
                .await
            {
                // #28: disabled_inactive may finish signing in — the
                // login-finish transaction decides recovery; the JWT is
                // signed from its post-transaction snapshot.
                Ok(user) if matches!(user.status.as_str(), "active" | "disabled_inactive") => {
                    match state
                        .store
                        .complete_login(&user.id, user.auth_version)
                        .await
                    {
                        Ok(omts_storage::CompleteLoginOutcome::Allowed {
                            user,
                            recovered,
                            recovered_disabled_at,
                        }) => {
                            if recovered {
                                tracing::info!(user_id = %user.id, "inactivity: account recovered by legacy oauth login");
                                crate::inactivity::park_recovery_hint(
                                    state,
                                    &user.id,
                                    recovered_disabled_at,
                                )
                                .await;
                            }
                            match state.jwt.issue(
                                &user.id,
                                &user.username,
                                &user.role,
                                user.auth_version,
                            ) {
                                Ok(token_str) => build_oauth_success_response(
                                    &token_str,
                                    state,
                                    native_platform.as_deref(),
                                    &[clear_state_cookie],
                                ),
                                Err(e) => {
                                    tracing::error!("OAuth callback: issue jwt: {}", e);
                                    build_callback_error_response(
                                        "internal error",
                                        &[clear_state_cookie],
                                    )
                                }
                            }
                        }
                        Ok(_) => build_callback_error_response(
                            "account is disabled",
                            &[clear_state_cookie],
                        ),
                        Err(e) => {
                            tracing::error!("OAuth callback: complete_login: {}", e);
                            build_callback_error_response("internal error", &[clear_state_cookie])
                        }
                    }
                }
                Ok(_user) => {
                    build_callback_error_response("account is disabled", &[clear_state_cookie])
                }
                Err(_) => {
                    if provider.provider_type == "github" {
                        if let Some(platform) = native_platform.as_deref() {
                            let mut resp = build_oauth_native_error_response(
                                &state.config.url_prefix,
                                platform,
                                "github_not_linked",
                                "GitHub account not linked",
                            );
                            resp.headers_mut().append(
                                axum::http::header::SET_COOKIE,
                                axum::http::HeaderValue::from_str(clear_state_cookie)
                                    .expect("valid clear_state_cookie"),
                            );
                            return resp;
                        }
                        return Response::builder()
                            .status(StatusCode::FOUND)
                            .header("set-cookie", clear_state_cookie)
                            .header(
                                "location",
                                oauth_redirect_with_notice(
                                    &state.config.url_prefix,
                                    "github_not_linked",
                                    None,
                                ),
                            )
                            .body(axum::body::Body::empty())
                            .unwrap();
                    }

                    build_callback_error_response(
                        "no account linked to this OAuth identity",
                        &[clear_state_cookie],
                    )
                }
            }
        }
    }
}

fn callback_uses_link_mode(
    headers: &axum::http::HeaderMap,
    _params: &HashMap<String, String>,
) -> bool {
    extract_cookie(headers, "oauth_link_mode").is_some()
}

pub async fn handle_oauth_callback(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(provider_id): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> Response {
    // Validate state param against oauth_state cookie
    let cookie_state = extract_cookie(&headers, "oauth_state").unwrap_or_default();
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

    let code = params
        .get("code")
        .or_else(|| params.get("authCode"))
        .cloned()
        .unwrap_or_default();
    if code.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain")],
            "missing code parameter".to_string(),
        )
            .into_response();
    }

    // Look up provider
    let provider = match state.store.get_oauth_provider(&provider_id).await {
        Ok(p) if p.enabled => p,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                [("content-type", "text/plain")],
                "provider not found".to_string(),
            )
                .into_response();
        }
    };

    // DingTalk/Google sign-in goes through the SPA callback page
    // (oauth-callback.html) only: the legacy HTML handler is deprecated and
    // does not carry the provider's state/link ceremony — and for the
    // auto-create types its registration semantics (open_registration gate,
    // non-transactional link) diverge from the JSON path. Reject them
    // explicitly so a code is never spent against the old page (codex
    // review P0-4; google per the 2026-09 google-provider review P2-3).
    if provider.provider_type == "dingtalk" || provider.provider_type == "google" {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain")],
            format!(
                "{} sign-in requires the new callback page",
                provider.provider_type
            ),
        )
            .into_response();
    }

    // Decrypt app_secret
    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            tracing::error!("OAuth callback: crypto service not configured");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error".to_string(),
            )
                .into_response();
        }
    };

    let provider_impl = match oauth::resolve(&provider, crypto) {
        Ok(p) => p,
        Err(oauth::ResolveError::Unsupported(_)) => {
            return (
                StatusCode::BAD_REQUEST,
                [("content-type", "text/plain")],
                "unsupported provider type".to_string(),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("OAuth callback: resolve provider: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error".to_string(),
            )
                .into_response();
        }
    };

    // Exchange code for user info
    let oauth_user = match provider_impl
        .exchange_code(&code, &provider.redirect_uri)
        .await
    {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("OAuth callback: exchange code: {}", e);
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

    // Link mode is authoritative iff the oauth_link_mode cookie is present.
    // We deliberately do NOT fall back to ?mode=link query param: the param
    // path lets any URL alone switch the callback into link mode without a
    // matching server-side state entry.
    let link_mode = callback_uses_link_mode(&headers, &params);

    if link_mode {
        return complete_oauth_callback_after_exchange(
            state.as_ref(),
            &provider_id,
            &provider,
            oauth_user,
            OAuthCallbackMode::Link {
                state_token: &cookie_state,
                clear_link_mode_cookie,
            },
            clear_state_cookie,
        )
        .await;
    }

    // Native-app mode: the Tauri shell stored the state token with a platform
    // tag ("desktop" / "mobile") when initiating the flow with ?desktop=1 or
    // ?platform=tauri. take() is one-shot and expires after 5 min.
    let native_platform = state.oauth_native_app_state.take(&cookie_state).await;

    complete_oauth_callback_after_exchange(
        state.as_ref(),
        &provider_id,
        &provider,
        oauth_user,
        OAuthCallbackMode::Login { native_platform },
        clear_state_cookie,
    )
    .await
}

/// Build a success response for the OAuth callback. In desktop mode, redirects
/// to the Tauri app origin with the JWT in the query string so the on_navigation
/// handler can intercept it. In normal mode, sets a JWT cookie and redirects.
fn build_oauth_success_response(
    token_str: &str,
    state: &AppState,
    native_platform: Option<&str>,
    clear_cookies: &[&str],
) -> Response {
    // JWT in the fragment, not the query string — see
    // `build_legacy_oauth_success_response` for the rationale (fragments are
    // not logged / sent to intermediaries, so no Referer / history leak). The
    // shell reader parses the fragment (desktop on_navigation, or mobile
    // terminal.html hash bootstrap).
    let redirect = match native_platform {
        Some("desktop") => format!("https://tauri.localhost/__auth_done#token={token_str}"),
        Some("mobile") => {
            format!("http://tauri.localhost/terminal.html#token={token_str}")
        }
        // Unknown / absent tags use the cookie finish (browser) flow rather
        // than risk a redirect to an origin no shell serves.
        _ => String::new(),
    };
    if !redirect.is_empty() {
        let mut builder = Response::builder()
            .status(StatusCode::FOUND)
            .header("location", redirect);
        for cookie in clear_cookies {
            builder = builder.header("set-cookie", *cookie);
        }
        return builder.body(axum::body::Body::empty()).unwrap();
    }

    let jwt_cookie_val = jwt_cookie(
        token_str,
        state.config.https_frontend,
        state.jwt.ttl.as_secs(),
        &state.config.url_prefix,
    );
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", jwt_cookie_val)
        .header(
            "location",
            crate::cookie::post_auth_redirect(&state.config.url_prefix),
        );
    for cookie in clear_cookies {
        builder = builder.header("set-cookie", *cookie);
    }
    builder.body(axum::body::Body::empty()).unwrap()
}

fn oauth_redirect_with_notice(
    url_prefix: &str,
    notice: &str,
    settings_tab: Option<&str>,
) -> String {
    let mut location = crate::cookie::post_auth_redirect(url_prefix);
    let separator = if location.contains('?') { '&' } else { '?' };
    location.push(separator);
    location.push_str("oauth_notice=");
    location.push_str(notice);
    if let Some(settings_tab) = settings_tab {
        location.push_str("&settings=");
        location.push_str(settings_tab);
    }
    location
}

fn build_oauth_native_error_response(
    _url_prefix: &str,
    platform: &str,
    code: &str,
    message: &str,
) -> Response {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", code)
        .append_pair("message", message)
        .finish();
    // Mobile returns directly to the bundled terminal, matching the success
    // path. The fragment is consumed and removed by shell_bridge.js.
    let location = match platform {
        "mobile" => format!("http://tauri.localhost/terminal.html#{body}"),
        _ => format!("https://tauri.localhost/__auth_error?{body}"),
    };
    Response::builder()
        .status(StatusCode::FOUND)
        .header("location", location)
        .body(axum::body::Body::empty())
        .unwrap()
}

/// Build a plain-text error response for the OAuth callback, clearing specified cookies.
fn build_callback_error_response(msg: &str, clear_cookies: &[&str]) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .header("content-type", "text/plain");
    for cookie in clear_cookies {
        builder = builder.header("set-cookie", *cookie);
    }
    builder
        .body(axum::body::Body::from(msg.to_string()))
        .unwrap()
}

#[cfg(test)]
mod ip_login_limit_tests {
    use crate::ratelimit::RateLimiter;
    use std::time::Duration;


    #[test]
    fn ip_bucket_blocks_after_threshold_regardless_of_username() {
        let rl = RateLimiter::new("test", 3, Duration::from_secs(900));
        let ip = "203.0.113.42";
        rl.record_failure(ip); // attempt with username "a@x"
        rl.record_failure(ip); // attempt with username "b@x"
        rl.record_failure(ip); // attempt with username "c@x"
        assert!(
            !rl.check(ip),
            "4th attempt from same IP must be blocked regardless of username variance"
        );
    }

    #[test]
    fn different_ips_are_isolated() {
        let rl = RateLimiter::new("test", 3, Duration::from_secs(900));
        rl.record_failure("10.0.0.1");
        rl.record_failure("10.0.0.1");
        rl.record_failure("10.0.0.1");
        assert!(!rl.check("10.0.0.1"));
        assert!(rl.check("10.0.0.2"), "second IP must have its own bucket");
    }

    #[tokio::test]
    async fn http_login_returns_busy_when_password_budget_is_saturated() {
        use crate::auth::PASSWORD_WORK_QUEUE_WAIT;
        use crate::test_utils::test_server;

        // Issue #210 S7: with every password-work permit held, a login must
        // answer with the busy status QUICKLY — proving the expensive Argon2
        // work is bounded away, not merely answered with a rate-limit code
        // after doing the work anyway.
        let srv = test_server().await;
        let sem = srv.state.password_budget.clone();
        let permit_a = sem.clone().acquire_owned().await.unwrap();
        let permit_b = sem.acquire_owned().await.unwrap();

        let client = reqwest::Client::new();
        let started = std::time::Instant::now();
        let resp = client
            .post(format!("{}/auth/login", srv.url()))
            .json(&serde_json::json!({
                "username": "user@example.com",
                "password": "whatever-password"
            }))
            .send()
            .await
            .expect("POST /auth/login");
        let elapsed = started.elapsed();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "saturated password budget must surface as busy, not as invalid credentials"
        );
        // The caller queued for the full wait window and then failed closed:
        // the 429 proves the Argon2 work NEVER ran (the only 429 path in the
        // handler is the budget-exhausted branch), so the expensive work is
        // bounded — just not skipped instantly.
        assert!(
            elapsed >= PASSWORD_WORK_QUEUE_WAIT,
            "must wait the full queue window before failing closed (took {elapsed:?})"
        );
        drop(permit_a);
        drop(permit_b);
    }

    #[tokio::test]
    async fn http_login_blocks_after_ip_limit_exhausted_via_rotating_usernames() {
        use crate::test_utils::test_server_with_ip_login_limit;

        let srv = test_server_with_ip_login_limit(20).await;

        // Seed an admin row is not required — we want all 20 + 1 attempts to
        // fail credentials and drive the IP bucket, not the username bucket.
        // Rotating username per request means the 5-per-username cap is
        // irrelevant (each username is used at most once).
        let client = reqwest::Client::new();
        let url = format!("{}/auth/login", srv.url());

        for i in 0..20 {
            let resp = client
                .post(&url)
                .json(&serde_json::json!({
                    "username": format!("rotated-user-{}@example.com", i),
                    "password": "wrong-password"
                }))
                .send()
                .await
                .expect("POST /auth/login");
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "attempt #{i} should return 401 (invalid credentials)"
            );
        }

        // 21st attempt: IP bucket now empty, expect 429.
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "username": "rotated-user-21@example.com",
                "password": "wrong-password"
            }))
            .send()
            .await
            .expect("POST /auth/login");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "21st attempt from same IP must be rate-limited regardless of rotating usernames"
        );
    }

    #[tokio::test]
    async fn successful_logins_from_one_ip_are_bounded() {
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_attempt_limit_allow: Some(3),
            ..Default::default()
        })
        .await;
        let client = reqwest::Client::new();
        let url = format!("{}/auth/login", srv.url());
        let good = || serde_json::json!({"username": "admin", "password": "admin"});

        for i in 0..3 {
            let resp = client
                .post(&url)
                .json(&good())
                .send()
                .await
                .expect("POST /auth/login");
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::OK,
                "sign-in #{i} with the right password goes through"
            );
        }
        let resp = client
            .post(&url)
            .json(&good())
            .send()
            .await
            .expect("POST /auth/login");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "the 4th sign-in from this IP inside the window is refused"
        );
        assert_eq!(
            resp.headers().get("retry-after").and_then(|v| v.to_str().ok()),
            Some("300")
        );
        // The sign-in page keys its localized copy on this marker.
        let body: serde_json::Value = resp.json().await.expect("429 body");
        assert_eq!(body["code"], "OMT-A103");
        assert_eq!(body["reason"], "ip_login_attempts");
        assert!(
            body["error"].as_str().unwrap().contains("~5 minutes"),
            "the server text states the real wait: {body}"
        );
    }

    #[tokio::test]
    async fn login_attempt_bucket_is_never_refunded() {
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_attempt_limit_allow: Some(3),
            ip_login_limit_allow: Some(1),
            ..Default::default()
        })
        .await;
        assert!(
            srv.state.ip_login_limit.check("127.0.0.1"),
            "precondition: the failure bucket starts with its single token"
        );
        let client = reqwest::Client::new();
        let url = format!("{}/auth/login", srv.url());

        for _ in 0..3 {
            let resp = client
                .post(&url)
                .json(&serde_json::json!({"username": "admin", "password": "admin"}))
                .send()
                .await
                .expect("POST /auth/login");
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
        }
        let resp = client
            .post(&url)
            .json(&serde_json::json!({"username": "admin", "password": "wrong-password"}))
            .send()
            .await
            .expect("POST /auth/login");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "the successes above refunded no attempt token"
        );
        assert!(
            srv.state.ip_login_limit.check("127.0.0.1"),
            "the refusal came from the attempt bucket; the failure bucket was not consumed"
        );
    }

    #[tokio::test]
    async fn concurrent_logins_from_one_ip_cannot_exceed_the_ip_budget() {
        use crate::test_utils::test_server_with_ip_login_limit;

        let srv = test_server_with_ip_login_limit(5).await;
        let client = reqwest::Client::new();
        let url = format!("{}/auth/login", srv.url());

        let mut handles = Vec::new();
        for i in 0..32 {
            let client = client.clone();
            let url = url.clone();
            handles.push(tokio::spawn(async move {
                let resp = client
                    .post(&url)
                    .json(&serde_json::json!({
                        "username": format!("concurrent-user-{}@example.com", i),
                        "password": "wrong-password"
                    }))
                    .send()
                    .await
                    .expect("POST /auth/login");
                (resp.status(), resp.text().await.unwrap_or_default())
            }));
        }
        let mut unauthorized = 0;
        let mut too_many = 0;
        for handle in handles {
            let (status, _body) = handle.await.expect("login task");
            match status {
                reqwest::StatusCode::UNAUTHORIZED => unauthorized += 1,
                reqwest::StatusCode::TOO_MANY_REQUESTS => too_many += 1,
                other => panic!("unexpected status {other}"),
            }
        }
        assert_eq!(
            unauthorized, 5,
            "exactly the IP budget may start an expensive verification"
        );
        assert_eq!(too_many, 27, "the rest must bounce at the IP gate");
    }

    #[tokio::test]
    async fn login_ip_limit_uses_x_real_ip_when_trust_proxy_enabled() {
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_limit_allow: Some(1),
            trust_proxy: Some(true),
            ..Default::default()
        })
        .await;
        srv.state.ip_login_limit.record_failure("127.0.0.1");

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/auth/login", srv.url()))
            .header("X-Real-IP", "203.0.113.10")
            .json(&serde_json::json!({
                "username": "someone@example.com",
                "password": "wrong-password"
            }))
            .send()
            .await
            .expect("POST /auth/login");

        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "trusted proxy deployments must key password-login IP limits by X-Real-IP, not the shared peer"
        );
    }

    #[tokio::test]
    async fn bad_totp_attempts_consume_login_failure_budget() {
        use crate::auth;
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_limit_allow: Some(2),
            crypto_secret: Some("test-crypto-secret".to_string()),
            ..Default::default()
        })
        .await;

        let secret = auth::generate_totp_secret();
        let encrypted = srv
            .state
            .crypto
            .as_ref()
            .expect("crypto enabled")
            .encrypt(&secret)
            .expect("encrypt TOTP secret");
        srv.state
            .store
            .update_user_totp("test-admin", &encrypted, true)
            .await
            .expect("enable TOTP");

        let client = reqwest::Client::new();
        let login_url = format!("{}/auth/login", srv.url());
        let totp_url = format!("{}/auth/totp-verify", srv.url());

        for attempt in 0..2 {
            let login = client
                .post(&login_url)
                .json(&serde_json::json!({
                    "username": "admin",
                    "password": "admin",
                }))
                .send()
                .await
                .expect("POST /auth/login");
            assert_eq!(login.status(), reqwest::StatusCode::OK);
            let body: serde_json::Value = login.json().await.expect("login json");
            let ticket = body
                .get("login_ticket")
                .and_then(|v| v.as_str())
                .expect("login ticket");

            let verify = client
                .post(&totp_url)
                .json(&serde_json::json!({
                    "login_ticket": ticket,
                    "code": "not-a-code",
                }))
                .send()
                .await
                .expect("POST /auth/totp-verify");
            assert_eq!(
                verify.status(),
                reqwest::StatusCode::UNAUTHORIZED,
                "bad TOTP attempt #{attempt} should fail auth"
            );
        }

        let blocked = client
            .post(&login_url)
            .json(&serde_json::json!({
                "username": "admin",
                "password": "admin",
            }))
            .send()
            .await
            .expect("POST /auth/login");
        assert_eq!(
            blocked.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "bad TOTP attempts must consume the same IP failure budget as bad passwords"
        );
    }

    #[tokio::test]
    async fn bad_totp_attempts_only_poison_their_own_real_ip_when_trust_proxy_enabled() {
        use crate::auth;
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_limit_allow: Some(1),
            crypto_secret: Some("test-crypto-secret".to_string()),
            trust_proxy: Some(true),
            ..Default::default()
        })
        .await;

        let secret = auth::generate_totp_secret();
        let encrypted = srv
            .state
            .crypto
            .as_ref()
            .expect("crypto enabled")
            .encrypt(&secret)
            .expect("encrypt TOTP secret");
        srv.state
            .store
            .update_user_totp("test-admin", &encrypted, true)
            .await
            .expect("enable TOTP");

        let client = reqwest::Client::new();
        let login_url = format!("{}/auth/login", srv.url());
        let totp_url = format!("{}/auth/totp-verify", srv.url());

        let login = client
            .post(&login_url)
            .header("X-Real-IP", "203.0.113.10")
            .json(&serde_json::json!({
                "username": "admin",
                "password": "admin",
            }))
            .send()
            .await
            .expect("POST /auth/login");
        assert_eq!(login.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = login.json().await.expect("login json");
        let ticket = body
            .get("login_ticket")
            .and_then(|v| v.as_str())
            .expect("login ticket");

        let verify = client
            .post(&totp_url)
            .header("X-Real-IP", "203.0.113.10")
            .json(&serde_json::json!({
                "login_ticket": ticket,
                "code": "not-a-code",
            }))
            .send()
            .await
            .expect("POST /auth/totp-verify");
        assert_eq!(verify.status(), reqwest::StatusCode::UNAUTHORIZED);

        let other_ip = client
            .post(&login_url)
            .header("X-Real-IP", "198.51.100.20")
            .json(&serde_json::json!({
                "username": "admin",
                "password": "admin",
            }))
            .send()
            .await
            .expect("POST /auth/login from second IP");
        assert_eq!(
            other_ip.status(),
            reqwest::StatusCode::OK,
            "bad TOTP on one real IP must not exhaust the IP budget for a different real IP behind the same proxy peer"
        );
    }

    #[tokio::test]
    async fn stockpiled_totp_tickets_rejected_after_budget_exhausted() {
        use crate::auth;
        use crate::test_utils::{test_server_with_flags, TestServerFlags};

        let srv = test_server_with_flags(TestServerFlags {
            ip_login_limit_allow: Some(20),
            login_budget_capacity: Some(3),
            crypto_secret: Some("test-crypto-secret".to_string()),
            ..Default::default()
        })
        .await;

        let secret = auth::generate_totp_secret();
        let encrypted = srv
            .state
            .crypto
            .as_ref()
            .expect("crypto enabled")
            .encrypt(&secret)
            .expect("encrypt TOTP secret");
        srv.state
            .store
            .update_user_totp("test-admin", &encrypted, true)
            .await
            .expect("enable TOTP");

        let client = reqwest::Client::new();
        let login_url = format!("{}/auth/login", srv.url());
        let totp_url = format!("{}/auth/totp-verify", srv.url());

        let mut tickets = Vec::new();
        for _ in 0..5 {
            let login = client
                .post(&login_url)
                .json(&serde_json::json!({
                    "username": "admin",
                    "password": "admin",
                }))
                .send()
                .await
                .expect("POST /auth/login");
            assert_eq!(login.status(), reqwest::StatusCode::OK);
            let body: serde_json::Value = login.json().await.expect("login json");
            let ticket = body["login_ticket"].as_str().expect("ticket").to_string();
            tickets.push(ticket);
        }

        // Step 2: Exhaust login failure budget via bad password attempts
        for _ in 0..3 {
            let bad = client
                .post(&login_url)
                .json(&serde_json::json!({
                    "username": "admin",
                    "password": "wrong-password",
                }))
                .send()
                .await
                .expect("POST /auth/login bad password");
            assert_eq!(bad.status(), reqwest::StatusCode::UNAUTHORIZED);
        }

        let blocked = client
            .post(&login_url)
            .json(&serde_json::json!({
                "username": "admin",
                "password": "admin",
            }))
            .send()
            .await
            .expect("POST /auth/login after budget");
        assert_eq!(
            blocked.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "login budget must be exhausted"
        );

        // Step 3: Try stockpiled ticket — must be rejected with 429
        let verify = client
            .post(&totp_url)
            .json(&serde_json::json!({
                "login_ticket": &tickets[0],
                "code": "123456",
            }))
            .send()
            .await
            .expect("POST /auth/totp-verify with stockpiled ticket");
        assert_eq!(
            verify.status(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "stockpiled tickets must be rejected when login budget is exhausted"
        );
    }
}

#[cfg(test)]
mod oauth_link_callback_tests {
    // We cannot drive the full Feishu code exchange in a unit test (the
    // exchange step would need network). We instead assert the invariant
    // we changed: the link-mode branch now depends on the state map
    // entry, not a client cookie.
    // The two store-semantics unit tests that lived here (missing state,
    // matching state) moved to the DB-backed contract suite in
    // omts-storage `multi_node_tests` (single-use, kind scoping, expiry)
    // when the bucket moved to MySQL (#197 §1.3).
}

#[cfg(test)]
mod login_username_canonicalization {
    use super::*;

    /// #239 R6: MySQL utf8mb4_bin is PAD SPACE — trailing ASCII spaces are
    /// the same DB row, so the rate bucket must merge those variants.
    #[test]
    fn trailing_space_variants_share_one_bucket() {
        assert_eq!(canonical_login_username("admin"), "admin");
        assert_eq!(canonical_login_username("admin "), "admin");
        assert_eq!(canonical_login_username("admin   "), "admin");
        // Case and leading spaces stay DISTINCT (binary collation): buckets
        // for "Admin" and " admin" are legitimately separate accounts.
        assert_eq!(canonical_login_username("Admin"), "Admin");
        assert_eq!(canonical_login_username(" admin"), " admin");
    }
}

#[cfg(test)]
mod oauth_callback_post_exchange_tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::HeaderMap;

    use crate::test_utils::test_server;

    fn github_provider(config_json: &str) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "GitHub".to_string(),
            app_id: "client-id".to_string(),
            app_secret_encrypted: "unused".to_string(),
            config_json: config_json.to_string(),
            ..omts_storage::test_support::provider(
                "github-main",
                "github",
                "https://app.example.com/oauth/callback",
                now,
            )
        }
    }

    fn generic_provider(
        provider_id: &str,
        provider_type: &str,
    ) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "Generic OAuth".to_string(),
            app_id: "client-id".to_string(),
            app_secret_encrypted: "unused".to_string(),
            ..omts_storage::test_support::provider(
                provider_id,
                provider_type,
                "https://app.example.com/oauth/callback",
                now,
            )
        }
    }

    fn oauth_user(external_user_id: &str, external_username: &str) -> crate::oauth::OAuthUser {
        crate::oauth::OAuthUser {
            external_user_id: external_user_id.to_string(),
            external_username: external_username.to_string(),
            display_name: None,
            org_email: None,
        }
    }

    async fn response_text(resp: Response) -> String {
        let body = to_bytes(resp.into_body(), 65536).await.expect("read body");
        String::from_utf8(body.to_vec()).expect("utf8 body")
    }

    #[test]
    fn callback_link_mode_is_not_selected_by_query_param_without_cookie() {
        let headers = HeaderMap::new();
        let params = HashMap::from([("mode".to_string(), "link".to_string())]);

        assert!(
            !callback_uses_link_mode(&headers, &params),
            "link mode must be selected only by oauth_link_mode cookie"
        );
    }

    #[tokio::test]
    async fn desktop_login_success_passes_jwt_in_fragment_not_query() {
        let srv = test_server().await;
        let token = srv
            .state
            .jwt
            .issue("test-admin", "admin", "admin", 0)
            .expect("issue jwt");

        let resp = build_oauth_success_response(
            &token,
            &srv.state,
            Some("desktop"),
            &["oauth_state=; Max-Age=0"],
        );

        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            location.starts_with("https://tauri.localhost/__auth_done#token="),
            "desktop success must pass JWT via the URL fragment, got {location}"
        );
        assert!(
            !location.contains('?'),
            "desktop success must not place the JWT in the query string, got {location}"
        );
    }

    #[tokio::test]
    async fn mobile_login_success_returns_directly_to_bundled_terminal() {
        let srv = test_server().await;
        let token = srv
            .state
            .jwt
            .issue("test-admin", "admin", "admin", 0)
            .expect("issue jwt");

        let resp = build_oauth_success_response(
            &token,
            &srv.state,
            Some("mobile"),
            &["oauth_state=; Max-Age=0"],
        );

        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(
            location,
            format!("http://tauri.localhost/terminal.html#token={token}")
        );
        assert!(
            !location.contains('?'),
            "mobile success must not place the JWT in the query string, got {location}"
        );
    }

    #[test]
    fn mobile_login_error_returns_directly_to_bundled_terminal() {
        let resp = build_oauth_native_error_response(
            "/omt",
            "mobile",
            "github_not_linked",
            "GitHub account not linked",
        );
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(
            location,
            "http://tauri.localhost/terminal.html#code=github_not_linked&message=GitHub+account+not+linked"
        );
    }

    #[tokio::test]
    async fn link_mode_rejects_disallowed_github_identity_before_creating_link() {
        let srv = test_server().await;
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "github-main", 0)
            .await;

        let provider =
            github_provider(r#"{"allowed_users":[{"type":"login","value":"allowed-user"}]}"#);
        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("gh-blocked", "blocked-user"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_text(resp).await, "account not allowed");
        assert!(
            srv.state
                .store
                .get_user_by_oauth(&provider.id, "gh-blocked")
                .await
                .is_err(),
            "disallowed GitHub identities must not create links"
        );
    }

    #[tokio::test]
    async fn link_mode_still_requires_server_side_state() {
        let srv = test_server().await;
        let provider =
            github_provider(r#"{"allowed_users":[{"type":"login","value":"allowed-user"}]}"#);

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("gh-allowed", "allowed-user"),
            OAuthCallbackMode::Link {
                state_token: "missing-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_text(resp).await,
            "link session expired or not found, please retry"
        );
    }

    #[tokio::test]
    async fn github_login_mode_skips_open_registration_auto_create() {
        let srv = test_server().await;
        srv.state
            .store
            .set_config("open_registration", "1")
            .await
            .expect("set open registration");
        let user_count_before = srv
            .state
            .store
            .count_users()
            .await
            .expect("count users before");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            "github-main",
            &github_provider("{}"),
            oauth_user("gh-unlinked", "octocat"),
            OAuthCallbackMode::Login {
                native_platform: None,
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("location header");
        assert!(
            location.contains("oauth_notice=github_not_linked"),
            "GitHub login should redirect with the not-linked notice, got {location}"
        );
        assert_eq!(
            srv.state
                .store
                .count_users()
                .await
                .expect("count users after"),
            user_count_before,
            "GitHub callback login must not auto-create a local user"
        );
    }

    #[tokio::test]
    async fn github_unlinked_login_browser_redirects_with_notice() {
        let srv = test_server().await;

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            "github-main",
            &github_provider("{}"),
            oauth_user("gh-unlinked-browser", "octocat"),
            OAuthCallbackMode::Login {
                native_platform: None,
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("location header");
        assert!(
            location.contains("oauth_notice=github_not_linked"),
            "browser mode should redirect with oauth_notice marker, got {location}"
        );
    }

    #[tokio::test]
    async fn github_unlinked_login_desktop_redirects_to_tauri_error() {
        let srv = test_server().await;

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            "github-main",
            &github_provider("{}"),
            oauth_user("gh-unlinked-desktop", "octocat"),
            OAuthCallbackMode::Login {
                native_platform: Some("desktop".to_string()),
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("location header");
        assert!(
            location.starts_with("https://tauri.localhost/__auth_error?"),
            "desktop mode should redirect to tauri auth error endpoint, got {location}"
        );
        assert!(location.contains("code=github_not_linked"));
    }

    #[tokio::test]
    async fn github_link_success_redirects_to_linked_settings_with_notice() {
        let srv = test_server().await;
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "github-main", 0)
            .await;
        let provider = github_provider("{}");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("gh-linked", "octocat"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("location header");
        assert!(
            location.contains("oauth_notice=github_linked"),
            "link success should include oauth_notice marker, got {location}"
        );
        assert!(
            location.contains("settings=linked"),
            "link success should redirect to linked settings tab, got {location}"
        );
    }

    #[tokio::test]
    async fn link_mode_rejects_provider_mismatch() {
        let srv = test_server().await;
        // Flow initiated for "github" but the callback completes for a
        // different provider (path provider = "google-main").
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "github", 0)
            .await;
        let provider = generic_provider("google-main", "google");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("google-linked", "octocat"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        // build_callback_error_response renders an error page, not a redirect.
        assert_ne!(resp.status(), StatusCode::FOUND);
        // The one-shot entry must have been consumed even on rejection.
        assert!(srv
            .state
            .oauth_link_state
            .take("link-state")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn link_mode_accepts_provider_match() {
        let srv = test_server().await;
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "github-main", 0)
            .await;
        let provider = github_provider("{}");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("gh-linked", "octocat"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
    }

    #[tokio::test]
    async fn link_mode_rejects_state_from_before_password_change() {
        let srv = test_server().await;
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "github-main", 0)
            .await;
        srv.state
            .store
            .update_user_password("test-admin", "replacement-hash")
            .await
            .expect("bump auth version");
        let provider = github_provider("{}");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("gh-revoked-link", "octocat"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(srv
            .state
            .store
            .get_user_by_oauth(&provider.id, "gh-revoked-link")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn non_github_link_success_keeps_generic_redirect() {
        let srv = test_server().await;
        srv.state
            .oauth_link_state
            .put_with_provider("link-state", "test-admin", "google-main", 0)
            .await;
        let provider = generic_provider("google-main", "google");

        let resp = complete_oauth_callback_after_exchange(
            srv.state.as_ref(),
            &provider.id,
            &provider,
            oauth_user("google-linked", "octocat"),
            OAuthCallbackMode::Link {
                state_token: "link-state",
                clear_link_mode_cookie: "oauth_link_mode=; Max-Age=0",
            },
            "oauth_state=; Max-Age=0",
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("location header");
        assert_eq!(
            location,
            crate::cookie::post_auth_redirect(&srv.state.config.url_prefix)
        );
        assert!(
            !location.contains("oauth_notice=github_linked"),
            "non-GitHub link success must not include GitHub marker, got {location}"
        );
        assert!(
            !location.contains("settings=linked"),
            "non-GitHub link success must not force linked settings tab, got {location}"
        );
    }

    // -----------------------------------------------------------------------
    // legacy HTML callback (`/oauth/callback/{provider_id}`): authCode
    // compatibility + DingTalk is rejected here (must use the SPA page)
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn legacy_callback_reads_auth_code_and_rejects_dingtalk() {
        let srv = test_server().await;
        let provider = generic_provider("dt-legacy", "dingtalk");
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .expect("provider");

        // DingTalk redirects with `authCode`, not `code` — the legacy handler
        // must read it so the request reaches the rejection point below (a
        // DingTalk code must never be spent against the old page, review P0-4).
        let state = "state-token-1234567890".to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("oauth_state={state}"))
                .expect("cookie value"),
        );
        let resp = handle_oauth_callback(
            axum::extract::State(std::sync::Arc::clone(&srv.state)),
            axum::extract::Path("dt-legacy".to_string()),
            axum::extract::Query(HashMap::from([
                ("state".to_string(), state),
                ("authCode".to_string(), "dingtalk-auth-code".to_string()),
            ])),
            headers,
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_text(resp).await,
            "dingtalk sign-in requires the new callback page"
        );
    }

    #[tokio::test]
    async fn legacy_callback_rejects_google_before_spending_the_code() {
        let srv = test_server().await;
        let provider = generic_provider("g-legacy", "google");
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .expect("provider");

        // Google's auto-create/allow-list semantics live in the JSON path —
        // the legacy handler's registration semantics diverge, so a Google
        // code must never be spent against the old page (review P2-3).
        let state = "state-token-1234567890".to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("oauth_state={state}"))
                .expect("cookie value"),
        );
        let resp = handle_oauth_callback(
            axum::extract::State(std::sync::Arc::clone(&srv.state)),
            axum::extract::Path("g-legacy".to_string()),
            axum::extract::Query(HashMap::from([
                ("state".to_string(), state),
                ("code".to_string(), "google-auth-code".to_string()),
            ])),
            headers,
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_text(resp).await,
            "google sign-in requires the new callback page"
        );
    }

    #[tokio::test]
    async fn legacy_callback_still_requires_a_code_parameter() {
        let srv = test_server().await;
        let provider = generic_provider("dt-legacy-nocode", "dingtalk");
        srv.state
            .store
            .create_oauth_provider(&provider)
            .await
            .expect("provider");

        let state = "state-token".to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("oauth_state={state}"))
                .expect("cookie value"),
        );
        let resp = handle_oauth_callback(
            axum::extract::State(std::sync::Arc::clone(&srv.state)),
            axum::extract::Path("dt-legacy-nocode".to_string()),
            axum::extract::Query(HashMap::from([("state".to_string(), state)])),
            headers,
        )
        .await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_text(resp).await, "missing code parameter");
    }
}

#[cfg(test)]
mod totp_step_tests {
    use crate::test_utils::test_server;

    // 4.2.32 audit F-3: a TOTP step is single-use at the storage layer. The
    // CAS is monotonic, so the same code (same step) is refused on replay
    // and an OLDER step is refused after a newer consumption; adjacent-step
    // codes (the ±skew neighbors of a fresh code) remain usable.
    #[tokio::test]
    async fn totp_step_is_single_use_cas() {
        let srv = test_server().await;
        let store = &srv.state.store;
        // The admin is created with an empty TOTP secret; the consumption
        // is bound to that blob (4.2.32 audit F-3 slow batch).
        let secret = "";

        assert!(store
            .record_totp_step("test-admin", 1_000, secret)
            .await
            .unwrap());
        // Same step again = the replay the login handler must reject.
        assert!(!store
            .record_totp_step("test-admin", 1_000, secret)
            .await
            .unwrap());
        // Newer step consumes fine.
        assert!(store
            .record_totp_step("test-admin", 1_001, secret)
            .await
            .unwrap());
        // Older step after a newer consumption is also refused (monotonic).
        assert!(!store
            .record_totp_step("test-admin", 999, secret)
            .await
            .unwrap());
        // A different secret blob (rotation raced this flow) never spends
        // the ledger — the whole flow belonged to the old secret.
        assert!(!store
            .record_totp_step("test-admin", 1_002, "rotated-secret-blob")
            .await
            .unwrap());
        // Unknown user: no rows affected, reported as "not fresh".
        assert!(!store
            .record_totp_step("no-such-user", 1_000, secret)
            .await
            .unwrap());
    }

    // 4.2.32 audit F-3 slow batch: the watermark follows the SECRET's
    // lifecycle. Rotating the secret starts a fresh ledger (the new
    // authenticator's codes are all acceptable); re-enabling the SAME
    // staged secret keeps the step the enabling code consumed, so that
    // code cannot be replayed for the first login.
    #[tokio::test]
    async fn totp_watermark_follows_secret_lifecycle() {
        let srv = test_server().await;
        let store = &srv.state.store;

        // Stage secret A and consume a step against it.
        store
            .update_user_totp("test-admin", "secret-A", false)
            .await
            .unwrap();
        assert!(store
            .record_totp_step("test-admin", 1_000, "secret-A")
            .await
            .unwrap());

        // Enabling the SAME secret preserves the watermark: the enabling
        // code (step 1_000) is spent, a later step works.
        store
            .update_user_totp("test-admin", "secret-A", true)
            .await
            .unwrap();
        assert!(!store
            .record_totp_step("test-admin", 1_000, "secret-A")
            .await
            .unwrap());
        assert!(store
            .record_totp_step("test-admin", 1_001, "secret-A")
            .await
            .unwrap());

        // Rotating to secret B starts a FRESH ledger: step 1_000 is
        // acceptable again for the new authenticator, while the old
        // secret's flow can no longer consume anything.
        store
            .update_user_totp("test-admin", "secret-B", true)
            .await
            .unwrap();
        assert!(store
            .record_totp_step("test-admin", 1_000, "secret-B")
            .await
            .unwrap());
        assert!(!store
            .record_totp_step("test-admin", 2_000, "secret-A")
            .await
            .unwrap());
    }

    // codex r5 P2: enable + consume must be ONE statement. The two-step
    // version raced a concurrent setup/disable: the enable wrote the STALE
    // secret back with a nulled watermark, re-allowing the code that was
    // just consumed. The atomic call never rewrites the secret and refuses
    // when the row moved on.
    #[tokio::test]
    async fn totp_enable_consumes_atomically() {
        let srv = test_server().await;
        let store = &srv.state.store;

        // Stage secret A (disabled). Enabling with a code for A consumes
        // its step and flips the flag in one statement.
        store
            .update_user_totp("test-admin", "secret-A", false)
            .await
            .unwrap();
        assert!(store
            .enable_user_totp_consuming("test-admin", 3_000, "secret-A")
            .await
            .unwrap());
        assert!(!store
            .record_totp_step("test-admin", 3_000, "secret-A")
            .await
            .unwrap());

        // A concurrent rotation between verify and enable must make the
        // enable LOSE (0 rows) instead of resurrecting the old secret —
        // and the new secret's ledger stays untouched.
        store
            .update_user_totp("test-admin", "secret-B", false)
            .await
            .unwrap();
        assert!(
            !store
                .enable_user_totp_consuming("test-admin", 3_001, "secret-A")
                .await
                .unwrap(),
            "enable of a rotated-away secret must fail"
        );
        assert!(
            store
                .record_totp_step("test-admin", 3_001, "secret-B")
                .await
                .unwrap(),
            "the new secret's fresh ledger must be spendable by its own flow"
        );
    }
}

use axum::{
    extract::{Path, State},
    http::{header::SET_COOKIE, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use omts_storage::StorageError;
use serde::Deserialize;
use std::sync::Arc;

use crate::auth::{self, AuthUser};
use crate::server::AppState;

// =========================================================================
// GET /api/v1/user/profile
// =========================================================================

pub async fn handle_get_profile(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "id": user.id,
            "username": user.username,
            "display_name": user.display_name,
            "email": user.email,
            "role": user.role,
            "totp_enabled": user.totp_enabled,
        })),
    )
        .into_response()
}

// =========================================================================
// PUT /api/v1/user/profile
// =========================================================================

#[derive(Deserialize)]
pub struct UpdateProfileRequest {
    pub display_name: Option<String>,
    pub email: Option<String>,
}

pub async fn handle_update_profile(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<UpdateProfileRequest>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    let display_name = req.display_name.unwrap_or(user.display_name);
    let email = req.email.unwrap_or(user.email);

    if let Err(e) = state
        .store
        .update_user_profile(&auth_user.user_id, &display_name, &email)
        .await
    {
        tracing::error!("update user profile: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// Shared confirmation budget for the self-service endpoints below
// (issue #16 W1-07)
// =========================================================================

/// 429 for a self-service password confirmation once the account's shared
/// budget is spent.
fn confirmation_budget_exhausted() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({"error": "too many failed attempts, please try again later"})),
    )
        .into_response()
}

/// Hand a confirmation token back to the account's login budget.
async fn refund_confirmation_budget(
    state: &Arc<AppState>,
    username: &str,
    acquired_at: chrono::DateTime<chrono::Utc>,
) {
    crate::handler_auth::refund_login_budget(
        state,
        crate::handler_auth::canonical_login_username(username),
        acquired_at,
    )
    .await;
}

// =========================================================================
// PUT /api/v1/user/password
// =========================================================================

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

pub async fn handle_change_password(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<ChangePasswordRequest>,
) -> Response {
    if req.new_password.len() < auth::MIN_PASSWORD_LEN {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "new password must be at least 8 characters"})),
        )
            .into_response();
    }

    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    // issue #16 W1-07: a wrong current password spends the same per-account
    // budget token as a wrong password at login. The token is handed back
    // once the password is proven (or the work budget turned out busy).
    let confirm_acquired_at =
        match crate::handler_auth::acquire_confirmation_budget(&state, &user.username).await {
            Ok(Some(acquired_at)) => acquired_at,
            Ok(None) => return confirmation_budget_exhausted(),
            Err(response) => return response,
        };
    let password_ok =
        match auth::verify_password_bounded(&state, &req.current_password, &user.password_hash)
            .await
        {
            Ok(ok) => ok,
            // Issue #210 S7: budget exhaustion must surface as busy — a
            // 401 here would read as a wrong password with the work merely
            // deferred.
            Err(_) => {
                refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "server busy, please try again shortly"})),
                )
                    .into_response();
            }
        };
    if !password_ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "current password is incorrect"})),
        )
            .into_response();
    }
    refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;

    let new_hash = match auth::hash_password_bounded(&state, &req.new_password).await {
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

    if let Err(e) = state
        .store
        .update_user_password(&auth_user.user_id, &new_hash)
        .await
    {
        tracing::error!("update user password: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    let disconnected = state.hub.disconnect_browsers_for_user(&auth_user.user_id);
    state.derp_hub.revoke_user_nodes(&auth_user.user_id);
    let debug_sessions_removed = state
        .remote_debug
        .remove_sessions_for_user(&auth_user.user_id);
    tracing::info!(
        user_id = %auth_user.user_id,
        browsers_kicked = disconnected,
        remote_debug_sessions_removed = debug_sessions_removed,
        "password changed: revoked existing JWTs and browser connections"
    );

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// POST /api/v1/user/logout-all
// =========================================================================

pub async fn handle_logout_all_devices(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> Response {
    match state.store.revoke_user_sessions(&auth_user.user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!(user_id = %auth_user.user_id, error = %e, "revoke all user sessions");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    let disconnected = state.hub.disconnect_browsers_for_user(&auth_user.user_id);
    state.derp_hub.revoke_user_nodes(&auth_user.user_id);
    let debug_sessions_removed = state
        .remote_debug
        .remove_sessions_for_user(&auth_user.user_id);

    let audit = omt_common::models::AuditEntry {
        id: 0,
        user_id: auth_user.user_id.clone(),
        device_id: String::new(),
        action: "user_logout_all_devices".to_string(),
        source_ip: String::new(),
        token_prefix: String::new(),
        details: serde_json::json!({
            "browsers_kicked": disconnected,
            "remote_debug_sessions_removed": debug_sessions_removed,
        })
        .to_string(),
        created_at: chrono::Utc::now(),
    };
    if let Err(e) = state.store.insert_audit(&audit).await {
        tracing::warn!(user_id = %auth_user.user_id, error = %e, "failed to record logout-all audit");
    }

    tracing::info!(
        user_id = %auth_user.user_id,
        browsers_kicked = disconnected,
        remote_debug_sessions_removed = debug_sessions_removed,
        "user requested logout from all devices"
    );

    // Every name the browser may hold the session under (issue #16 B1-05).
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

    let mut response = (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response();
    for cookie in clear_jwt.into_iter().chain([clear_trust]) {
        let value = HeaderValue::from_str(&cookie).expect("cookie builder must emit ASCII headers");
        response.headers_mut().append(SET_COOKIE, value);
    }
    response
}

#[cfg(test)]
mod logout_all_devices_tests {
    use crate::test_utils::{api_get, api_request, test_cookie, test_server};
    use reqwest::{Method, StatusCode};

    #[tokio::test]
    async fn logout_all_revokes_jwts_browser_ws_and_remote_debug() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("logout-all-session", "test-admin");
        let debug_session = server
            .state
            .remote_debug
            .create_session_for_user("test-admin")
            .expect("remote-debug session");

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/logout-all",
            &cookie,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let set_cookies = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>();
        assert!(set_cookies
            .iter()
            .any(|value| value.starts_with("jwt_token=") && value.contains("Max-Age=0")));
        assert!(set_cookies
            .iter()
            .any(|value| value.starts_with("trust_token=") && value.contains("Max-Age=0")));

        let user = server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .expect("admin user");
        assert_eq!(user.auth_version, 1);

        let old_cookie_resp = api_get(&server, "/api/v1/user/profile", &cookie).await;
        assert_eq!(old_cookie_resp.status(), StatusCode::UNAUTHORIZED);

        let browser_closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv())
                .await
                .expect("browser websocket did not close after logout-all");
        assert!(browser_closed.is_none());

        let (debug_tx, _debug_rx) = tokio::sync::mpsc::channel(1);
        assert_eq!(
            server.state.remote_debug.attach_page(
                &debug_session.code,
                &debug_session.page_token,
                debug_tx,
            ),
            Err(crate::remote_debug::RemoteDebugAttachError::NotFound)
        );

        let audit = server
            .state
            .store
            .list_audit("test-admin", 10)
            .await
            .expect("audit log");
        assert!(audit
            .iter()
            .any(|entry| entry.action == "user_logout_all_devices"));
    }
}

#[cfg(test)]
mod password_revocation_tests {
    use crate::test_utils::{api_get, api_request, test_cookie, test_server};
    use reqwest::{Method, StatusCode};
    use serde_json::json;

    #[tokio::test]
    async fn password_change_revokes_old_jwt_and_browser_websocket() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("password-change-session", "test-admin");
        let debug_session = server
            .state
            .remote_debug
            .create_session_for_user("test-admin")
            .expect("remote-debug session");

        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/password",
            &cookie,
            Some(&json!({
                "current_password": "admin",
                "new_password": "new-password-123"
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let user = server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .expect("admin user");
        assert_eq!(user.auth_version, 1);

        let old_cookie_resp = api_get(&server, "/api/v1/user/profile", &cookie).await;
        assert_eq!(old_cookie_resp.status(), StatusCode::UNAUTHORIZED);

        let browser_closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv())
                .await
                .expect("browser websocket did not close after password change");
        assert!(browser_closed.is_none());

        let (debug_tx, _debug_rx) = tokio::sync::mpsc::channel(1);
        assert_eq!(
            server.state.remote_debug.attach_page(
                &debug_session.code,
                &debug_session.page_token,
                debug_tx,
            ),
            Err(crate::remote_debug::RemoteDebugAttachError::NotFound)
        );

        let login = reqwest::Client::new()
            .post(format!("{}/auth/login", server.url()))
            .json(&json!({
                "username": "admin",
                "password": "new-password-123"
            }))
            .send()
            .await
            .expect("login with new password");
        assert_eq!(login.status(), StatusCode::OK);
    }
}

// =========================================================================
// POST /api/v1/user/totp/setup
// =========================================================================

#[derive(Deserialize)]
pub struct TotpSetupRequest {
    pub password: String,
}

fn totp_already_enabled() -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "TOTP is already enabled; disable it before setting it up again"
        })),
    )
        .into_response()
}

pub async fn handle_totp_setup(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<TotpSetupRequest>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    // issue #16 W1-07: setup stores a fresh secret and clears the enabled
    // flag, so on an account that already has 2FA on it would silently turn
    // the second factor off (and leave it off if the caller never finished).
    // Turning 2FA off is a separate, explicit step: disable first.
    if user.totp_enabled {
        return totp_already_enabled();
    }

    // issue #16 W1-07: a wrong password spends the same per-account budget
    // token as a wrong password at login. The token is handed back once the
    // password is proven (or the work budget turned out busy).
    let confirm_acquired_at =
        match crate::handler_auth::acquire_confirmation_budget(&state, &user.username).await {
            Ok(Some(acquired_at)) => acquired_at,
            Ok(None) => return confirmation_budget_exhausted(),
            Err(response) => return response,
        };
    let password_ok =
        match auth::verify_password_bounded(&state, &req.password, &user.password_hash).await {
            Ok(ok) => ok,
            // Issue #210 S7: budget exhaustion must surface as busy — a
            // 401 here would read as a wrong password with the work merely
            // deferred.
            Err(_) => {
                refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "server busy, please try again shortly"})),
                )
                    .into_response();
            }
        };
    if !password_ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "incorrect password"})),
        )
            .into_response();
    }
    refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;

    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "encryption not configured"})),
            )
                .into_response();
        }
    };

    let secret = auth::generate_totp_secret();

    let qr_code = match auth::totp_qr_code_data_uri(&secret, &user.username) {
        Ok(uri) => uri,
        Err(e) => {
            tracing::error!("generate TOTP QR code: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    let secret_encrypted = match crypto.encrypt(&secret) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("encrypt TOTP secret: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    // Store secret (not yet enabled). The write is conditional on 2FA
    // still being off (issue #16 W1-07, codex p3): `enable` may have turned
    // it on since the check at the top, and the new secret must not land on
    // top of the enrolled one with the flag cleared. The caller then gets
    // the same 409 as a plain setup on an enabled account — and no secret.
    match state
        .store
        .stage_user_totp_secret(&auth_user.user_id, &secret_encrypted)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                user_id = %auth_user.user_id,
                "TOTP setup: 2FA was enabled by another request; nothing written"
            );
            return totp_already_enabled();
        }
        Err(e) => {
            tracing::error!("store TOTP secret: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "secret": secret,
            "qr_code": qr_code,
        })),
    )
        .into_response()
}

// =========================================================================
// POST /api/v1/user/totp/enable
// =========================================================================

#[derive(Deserialize)]
pub struct TotpEnableRequest {
    pub code: String,
    pub password: String,
}

pub async fn handle_totp_enable(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<TotpEnableRequest>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    if user.totp_secret_encrypted.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "TOTP not set up yet"})),
        )
            .into_response();
    }

    // issue #16 W1-07: a wrong password spends the same per-account budget
    // token as a wrong password at login. Enabling uses both factors, so
    // refund after both are accepted (or if the work budget is busy).
    let confirm_acquired_at =
        match crate::handler_auth::acquire_confirmation_budget(&state, &user.username).await {
            Ok(Some(acquired_at)) => acquired_at,
            Ok(None) => return confirmation_budget_exhausted(),
            Err(response) => return response,
        };
    let password_ok =
        match auth::verify_password_bounded(&state, &req.password, &user.password_hash).await {
            Ok(ok) => ok,
            // Issue #210 S7: budget exhaustion must surface as busy — a
            // 401 here would read as a wrong password with the work merely
            // deferred.
            Err(_) => {
                refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "server busy, please try again shortly"})),
                )
                    .into_response();
            }
        };
    if !password_ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "incorrect password"})),
        )
            .into_response();
    }

    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "encryption not configured"})),
            )
                .into_response();
        }
    };

    let secret = match crypto.decrypt(&user.totp_secret_encrypted) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("decrypt TOTP secret: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    let matched_step = match auth::verify_totp_step(&secret, &user.username, &req.code) {
        Ok(Some(step)) => step,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid TOTP code"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("verify TOTP: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };
    // Consume the enabling code AND flip the enabled flag in ONE atomic
    // statement (4.2.32 audit F-3 slow batch + codex r5): the previous
    // two-step raced a concurrent setup/disable — the enable wrote the
    // stale secret back with a nulled watermark, re-allowing the code
    // that was just consumed.
    match state
        .store
        .enable_user_totp_consuming(
            &auth_user.user_id,
            matched_step,
            &user.totp_secret_encrypted,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "TOTP code already used"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("enable TOTP (atomic consume): {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }
    refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;
    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// DELETE /api/v1/user/totp
// =========================================================================

#[derive(Deserialize)]
pub struct TotpDisableRequest {
    pub password: String,
}

pub async fn handle_totp_disable(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<TotpDisableRequest>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
    };

    // issue #16 W1-07: a wrong password spends the same per-account budget
    // token as a wrong password at login. The token is handed back once the
    // password is proven (or the work budget turned out busy).
    let confirm_acquired_at =
        match crate::handler_auth::acquire_confirmation_budget(&state, &user.username).await {
            Ok(Some(acquired_at)) => acquired_at,
            Ok(None) => return confirmation_budget_exhausted(),
            Err(response) => return response,
        };
    let password_ok =
        match auth::verify_password_bounded(&state, &req.password, &user.password_hash).await {
            Ok(ok) => ok,
            // Issue #210 S7: budget exhaustion must surface as busy — a
            // 401 here would read as a wrong password with the work merely
            // deferred.
            Err(_) => {
                refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({"error": "server busy, please try again shortly"})),
                )
                    .into_response();
            }
        };
    if !password_ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "incorrect password"})),
        )
            .into_response();
    }
    refund_confirmation_budget(&state, &user.username, confirm_acquired_at).await;

    if let Err(e) = state
        .store
        .update_user_totp(&auth_user.user_id, "", false)
        .await
    {
        tracing::error!("disable TOTP: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// GET /settings/oauth/link/{provider_id}
// =========================================================================

pub async fn handle_initiate_oauth_link(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(provider_id): Path<String>,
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

    let crypto = match state.crypto.as_ref() {
        Some(c) => c,
        None => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error",
            )
                .into_response();
        }
    };

    let provider_impl = match crate::oauth::resolve(&provider, crypto) {
        Ok(p) => p,
        Err(crate::oauth::ResolveError::Unsupported(t)) => {
            tracing::warn!("OAuth link: unsupported provider type: {}", t);
            return (
                StatusCode::BAD_REQUEST,
                [("content-type", "text/plain")],
                "unsupported provider type",
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("OAuth link: resolve provider: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [("content-type", "text/plain")],
                "internal error",
            )
                .into_response();
        }
    };

    let state_token = auth::generate_token();

    let state_cookie = crate::cookie::CookieBuilder {
        name: "oauth_state",
        value: &state_token,
        http_only: true,
        secure: state.config.https_frontend,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(300),
    }
    .build(&state.config.url_prefix);

    let link_mode_cookie = crate::cookie::CookieBuilder {
        name: "oauth_link_mode",
        value: "1",
        http_only: true,
        secure: state.config.https_frontend,
        same_site: crate::cookie::SameSite::Lax,
        max_age_secs: Some(300),
    }
    .build(&state.config.url_prefix);

    // Bind the link target to the state token server-side. We deliberately
    // do not use a client cookie for the user_id because a user can edit
    // their own cookies via DevTools, so a cookie is not a trustworthy
    // identity binding.
    state
        .oauth_link_state
        .put_with_provider(
            &state_token,
            &auth_user.user_id,
            &provider.id,
            auth_user.auth_version,
        )
        .await;

    let authorize_url = provider_impl.authorize_url(&state_token, &provider.redirect_uri);

    Response::builder()
        .status(StatusCode::FOUND)
        .header("set-cookie", state_cookie)
        .header("set-cookie", link_mode_cookie)
        .header("location", authorize_url)
        .body(axum::body::Body::empty())
        .unwrap()
}

// =========================================================================
// GET /api/v1/user/oauth-links
// =========================================================================

pub async fn handle_list_oauth_links(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> Response {
    let links = state
        .store
        .list_user_oauth_links(&auth_user.user_id)
        .await
        .unwrap_or_default();

    (StatusCode::OK, Json(links)).into_response()
}

// =========================================================================
// DELETE /api/v1/user/oauth-links/{link_id}
// =========================================================================

pub async fn handle_delete_oauth_link(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(link_id): Path<String>,
) -> Response {
    if let Err(e) = state
        .store
        .delete_user_oauth_link(&auth_user.user_id, &link_id)
        .await
    {
        tracing::error!("delete oauth link: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// GET /api/v1/user/trusted-devices
// =========================================================================

pub async fn handle_list_trusted_devices(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> Response {
    let devices = state
        .store
        .list_trusted_devices(&auth_user.user_id)
        .await
        .unwrap_or_default();

    (StatusCode::OK, Json(devices)).into_response()
}

#[derive(Deserialize)]
pub struct RenameTrustedDeviceRequest {
    pub display_name: String,
}

// =========================================================================
// PATCH /api/v1/user/trusted-devices/{id}
// =========================================================================

pub async fn handle_rename_trusted_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<i64>,
    Json(req): Json<RenameTrustedDeviceRequest>,
) -> Response {
    let display_name = req.display_name.trim();
    if display_name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "display_name required"})),
        )
            .into_response();
    }
    if display_name.chars().count() > 128 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "display_name too long"})),
        )
            .into_response();
    }

    let names = match state
        .store
        .rename_trusted_device(&auth_user.user_id, id, display_name)
        .await
    {
        Ok(Some(names)) => names,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "trusted device not found"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("rename trusted device: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    let (old_display_name, new_display_name) = names;
    let details = serde_json::json!({
        "old_display_name": old_display_name,
        "new_display_name": new_display_name,
    })
    .to_string();
    let _ = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: auth_user.user_id,
            device_id: format!("trusted:{id}"),
            action: "trusted_device_renamed".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details,
            created_at: chrono::Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// DELETE /api/v1/user/trusted-devices/{id}
// =========================================================================

pub async fn handle_revoke_trusted_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(e) = state
        .store
        .delete_trusted_device(&auth_user.user_id, id)
        .await
    {
        tracing::error!("revoke trusted device: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

#[cfg(test)]
mod totp_password_tests {
    use crate::auth;
    use crate::test_utils::{
        api_request, create_user_and_cookie, test_cookie, test_server_with_flags, TestServerFlags,
        TestServer,
    };
    use reqwest::{Method, StatusCode as ReqStatus};
    use serde_json::json;

    const TEST_CRYPTO_SECRET: &str = "test-crypto-secret-for-totp-tests";
    /// The password `create_user_and_cookie` hashes for every user it makes.
    const USER_PASSWORD: &str = "test-password";

    /// A fresh non-admin account with a session cookie. Tests that submit a
    /// WRONG password use one of these: the wrong guess spends the account's
    /// shared login budget (issue #16 W1-07), which must not be the
    /// `test-admin` bucket the other tests here draw on.
    async fn dedicated_user(server: &TestServer, label: &str) -> (String, String) {
        let name = format!("totp-{label}-{}", std::process::id());
        let user_id = format!("user-{name}");
        let cookie = create_user_and_cookie(server, &user_id, &name, "user").await;
        (name, cookie)
    }

    async fn crypto_server() -> (crate::test_utils::TestServer, String) {
        let server = test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            ..Default::default()
        })
        .await;
        let cookie = test_cookie(&server).await;
        (server, cookie)
    }

    #[tokio::test]
    async fn totp_setup_rejects_missing_password() {
        let (server, cookie) = crypto_server().await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({})),
        )
        .await;

        assert_ne!(
            resp.status(),
            ReqStatus::OK,
            "TOTP setup must not start without current password"
        );
    }

    #[tokio::test]
    async fn totp_setup_rejects_wrong_password() {
        let (server, _admin_cookie) = crypto_server().await;
        let (_name, cookie) = dedicated_user(&server, "wrong-setup").await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": "wrong-password" })),
        )
        .await;

        assert_eq!(resp.status(), ReqStatus::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn totp_setup_accepts_current_password() {
        let (server, cookie) = crypto_server().await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": "admin" })),
        )
        .await;

        assert_eq!(resp.status(), ReqStatus::OK);
        let body: serde_json::Value = resp.json().await.expect("setup response JSON");
        assert!(
            body.get("secret")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "setup response must include a TOTP secret, got: {body}"
        );
    }

    #[tokio::test]
    async fn totp_enable_rejects_missing_password() {
        let (server, cookie) = crypto_server().await;
        let setup_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": "admin" })),
        )
        .await;
        let setup_body: serde_json::Value = setup_resp.json().await.expect("setup response JSON");
        let secret = setup_body["secret"].as_str().expect("setup secret");
        let code = auth::create_totp(secret, "admin")
            .expect("TOTP")
            .generate_current()
            .to_string();

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/enable",
            &cookie,
            Some(&json!({ "code": code })),
        )
        .await;

        assert_ne!(
            resp.status(),
            ReqStatus::OK,
            "TOTP enable must not succeed without current password"
        );
    }

    #[tokio::test]
    async fn totp_enable_rejects_wrong_password() {
        let (server, _admin_cookie) = crypto_server().await;
        let (name, cookie) = dedicated_user(&server, "wrong-enable").await;
        let setup_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": USER_PASSWORD })),
        )
        .await;
        let setup_body: serde_json::Value = setup_resp.json().await.expect("setup response JSON");
        let secret = setup_body["secret"].as_str().expect("setup secret");
        let code = auth::create_totp(secret, &name)
            .expect("TOTP")
            .generate_current()
            .to_string();

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/enable",
            &cookie,
            Some(&json!({ "code": code, "password": "wrong-password" })),
        )
        .await;

        assert_eq!(resp.status(), ReqStatus::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn totp_enable_accepts_current_password_and_valid_code() {
        let (server, cookie) = crypto_server().await;
        let setup_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": "admin" })),
        )
        .await;
        let setup_body: serde_json::Value = setup_resp.json().await.expect("setup response JSON");
        let secret = setup_body["secret"].as_str().expect("setup secret");
        let code = auth::create_totp(secret, "admin")
            .expect("TOTP")
            .generate_current()
            .to_string();

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/enable",
            &cookie,
            Some(&json!({ "code": code, "password": "admin" })),
        )
        .await;

        assert_eq!(resp.status(), ReqStatus::OK);
        let user = server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .expect("admin user");
        assert!(user.totp_enabled);
    }
}

/// issue #16 W1-07: the self-service endpoints that re-confirm the password
/// of an already-authenticated caller spend the same per-account budget as a
/// wrong password at login, and `totp/setup` no longer turns an enabled
/// second factor off.
#[cfg(test)]
mod password_confirmation_budget_tests {
    use crate::auth;
    use crate::test_utils::{
        api_request, create_user_and_cookie, test_server_with_flags, TestServer, TestServerFlags,
    };
    use reqwest::{Method, StatusCode as ReqStatus};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TEST_CRYPTO_SECRET: &str = "test-crypto-secret-for-budget-tests";
    /// The password `create_user_and_cookie` hashes for every user it makes.
    const PASSWORD: &str = "test-password";
    /// `login_budget_capacity` of the server below.
    const CAPACITY: usize = 2;

    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

    /// The budget lives in the shared test database keyed by username, so
    /// every account here gets a name no other run can pick up.
    fn unique(label: &str) -> String {
        format!(
            "budget-{label}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        )
    }

    async fn budget_server() -> TestServer {
        test_server_with_flags(TestServerFlags {
            crypto_secret: Some(TEST_CRYPTO_SECRET.to_string()),
            login_budget_capacity: Some(CAPACITY as i32),
            ..Default::default()
        })
        .await
    }

    /// A fresh account with a session cookie. Returns `(username, cookie)`;
    /// its user id is `user-{username}`.
    async fn new_user(server: &TestServer, label: &str) -> (String, String) {
        let name = unique(label);
        let user_id = format!("user-{name}");
        let cookie = create_user_and_cookie(server, &user_id, &name, "user").await;
        (name, cookie)
    }

    async fn login_status(server: &TestServer, username: &str, password: &str) -> ReqStatus {
        reqwest::Client::new()
            .post(format!("{}/auth/login", server.url()))
            .json(&json!({ "username": username, "password": password }))
            .send()
            .await
            .expect("login response")
            .status()
    }

    /// Leaves the account with a pending (not yet enabled) TOTP secret and
    /// returns the secret.
    async fn setup_totp(server: &TestServer, cookie: &str) -> String {
        let resp = api_request(
            server,
            Method::POST,
            "/api/v1/user/totp/setup",
            cookie,
            Some(&json!({ "password": PASSWORD })),
        )
        .await;
        assert_eq!(resp.status(), ReqStatus::OK, "totp setup");
        let body: serde_json::Value = resp.json().await.expect("setup body");
        body["secret"].as_str().expect("secret").to_string()
    }

    async fn assert_wrong_guesses_are_budgeted(
        label: &str,
        method: Method,
        path: &str,
        needs_setup: bool,
        body: fn(&str) -> serde_json::Value,
    ) {
        let server = budget_server().await;
        let (username, cookie) = new_user(&server, label).await;
        if needs_setup {
            setup_totp(&server, &cookie).await;
        }

        // CAPACITY wrong guesses are each answered as a wrong password...
        for _ in 0..CAPACITY {
            let resp = api_request(
                &server,
                method.clone(),
                path,
                &cookie,
                Some(&body("wrong-password")),
            )
            .await;
            assert_eq!(resp.status(), ReqStatus::UNAUTHORIZED, "{label}: wrong password");
        }
        // ...and the next one is refused before any hashing, right password
        // or not.
        let resp = api_request(
            &server,
            method.clone(),
            path,
            &cookie,
            Some(&body(PASSWORD)),
        )
        .await;
        assert_eq!(
            resp.status(),
            ReqStatus::TOO_MANY_REQUESTS,
            "{label}: budget exhausted"
        );
        // It is the login bucket: the account cannot sign in either until it
        // refills.
        assert_eq!(
            login_status(&server, &username, PASSWORD).await,
            ReqStatus::TOO_MANY_REQUESTS,
            "{label}: the budget must be shared with login"
        );
    }

    fn totp_body(password: &str) -> serde_json::Value {
        json!({ "password": password, "code": "000000" })
    }

    fn change_password_body(password: &str) -> serde_json::Value {
        json!({ "current_password": password, "new_password": "a-different-long-password" })
    }

    #[tokio::test]
    async fn change_password_wrong_guesses_hit_confirm_budget() {
        assert_wrong_guesses_are_budgeted(
            "pw",
            Method::PUT,
            "/api/v1/user/password",
            false,
            change_password_body,
        )
        .await;
    }

    #[tokio::test]
    async fn totp_setup_wrong_guesses_hit_confirm_budget() {
        assert_wrong_guesses_are_budgeted(
            "setup",
            Method::POST,
            "/api/v1/user/totp/setup",
            false,
            totp_body,
        )
        .await;
    }

    #[tokio::test]
    async fn totp_enable_wrong_guesses_hit_confirm_budget() {
        assert_wrong_guesses_are_budgeted(
            "enable",
            Method::POST,
            "/api/v1/user/totp/enable",
            true,
            totp_body,
        )
        .await;
    }

    #[tokio::test]
    async fn totp_disable_wrong_guesses_hit_confirm_budget() {
        assert_wrong_guesses_are_budgeted(
            "disable",
            Method::DELETE,
            "/api/v1/user/totp",
            true,
            totp_body,
        )
        .await;
    }

    #[tokio::test]
    async fn totp_setup_rejects_when_already_enabled() {
        // issue #16 W1-07: setup stores a fresh secret and clears the
        // enabled flag. On an account that already has 2FA on, the old
        // handler took the password and left the account with no second
        // factor; it must refuse and point at a disable first.
        let server = budget_server().await;
        let (username, cookie) = new_user(&server, "enabled").await;
        let secret = setup_totp(&server, &cookie).await;
        let code = auth::create_totp(&secret, &username)
            .expect("totp")
            .generate_current()
            .to_string();
        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/enable",
            &cookie,
            Some(&json!({ "code": code, "password": PASSWORD })),
        )
        .await;
        assert_eq!(resp.status(), ReqStatus::OK, "enable");
        let user_id = format!("user-{username}");
        let before = server
            .state
            .store
            .get_user_by_id(&user_id)
            .await
            .expect("user");
        assert!(before.totp_enabled);

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/totp/setup",
            &cookie,
            Some(&json!({ "password": PASSWORD })),
        )
        .await;
        assert_eq!(
            resp.status(),
            ReqStatus::CONFLICT,
            "setup on an account with 2FA on must be refused"
        );
        let body: serde_json::Value = resp.json().await.expect("body");
        assert_eq!(
            body["error"],
            "TOTP is already enabled; disable it before setting it up again"
        );
        let after = server
            .state
            .store
            .get_user_by_id(&user_id)
            .await
            .expect("user");
        assert!(after.totp_enabled, "2FA must stay on");
        assert_eq!(
            after.totp_secret_encrypted, before.totp_secret_encrypted,
            "the enrolled secret must not be replaced"
        );
    }
}

#[cfg(test)]
mod trusted_device_rename_tests {
    use crate::test_utils::{api_request, test_cookie, test_server};
    use chrono::{Duration, Utc};
    use omt_common::models::TrustedDevice;
    use reqwest::{Method, StatusCode as ReqStatus};
    use serde_json::json;

    fn trusted_device(user_id: &str, hash: &str, display_name: &str) -> TrustedDevice {
        let now = Utc::now();
        TrustedDevice {
            id: 0,
            user_id: user_id.to_string(),
            display_name: display_name.to_string(),
            trust_token_hash: hash.to_string(),
            user_agent_summary: format!("ua-{hash}"),
            ip: "127.0.0.1".to_string(),
            expires_at: now + Duration::days(30),
            created_at: now,
            last_used_at: now,
        }
    }

    #[tokio::test]
    async fn rename_trusted_device_updates_only_own_row_and_audits() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let own_id = server
            .state
            .store
            .create_trusted_device(&trusted_device(
                "test-admin",
                "hash-own",
                "Old admin browser",
            ))
            .await
            .expect("create own trusted device");
        let other_id = server
            .state
            .store
            .create_trusted_device(&trusted_device("other-user", "hash-other", "Other browser"))
            .await
            .expect("create other trusted device");

        let resp = api_request(
            &server,
            Method::PATCH,
            &format!("/api/v1/user/trusted-devices/{own_id}"),
            &cookie,
            Some(&json!({ "display_name": "  Office iPad  " })),
        )
        .await;

        assert_eq!(resp.status(), ReqStatus::OK);
        let body: serde_json::Value = resp.json().await.expect("rename response JSON");
        assert_eq!(body["ok"], true);

        let own = server
            .state
            .store
            .list_trusted_devices("test-admin")
            .await
            .expect("own trusted devices")
            .into_iter()
            .find(|td| td.id == own_id)
            .expect("own trusted device after rename");
        assert_eq!(own.display_name, "Office iPad");

        let other = server
            .state
            .store
            .list_trusted_devices("other-user")
            .await
            .expect("other trusted devices")
            .into_iter()
            .find(|td| td.id == other_id)
            .expect("other trusted device after rename");
        assert_eq!(other.display_name, "Other browser");

        let audits = server
            .state
            .store
            .list_audit_by_device(&format!("trusted:{own_id}"), 10)
            .await
            .expect("trusted-device audit");
        let audit = audits
            .iter()
            .find(|row| row.action == "trusted_device_renamed")
            .expect("rename audit row");
        assert_eq!(audit.user_id, "test-admin");
        assert_eq!(audit.token_prefix, "");
        assert!(audit
            .details
            .contains("\"old_display_name\":\"Old admin browser\""));
        assert!(audit
            .details
            .contains("\"new_display_name\":\"Office iPad\""));
    }

    #[tokio::test]
    async fn rename_trusted_device_rejects_empty_and_too_long_names() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let own_id = server
            .state
            .store
            .create_trusted_device(&trusted_device(
                "test-admin",
                "hash-own",
                "Old admin browser",
            ))
            .await
            .expect("create own trusted device");

        let empty_resp = api_request(
            &server,
            Method::PATCH,
            &format!("/api/v1/user/trusted-devices/{own_id}"),
            &cookie,
            Some(&json!({ "display_name": "   " })),
        )
        .await;
        assert_eq!(empty_resp.status(), ReqStatus::BAD_REQUEST);

        let too_long = "a".repeat(129);
        let long_resp = api_request(
            &server,
            Method::PATCH,
            &format!("/api/v1/user/trusted-devices/{own_id}"),
            &cookie,
            Some(&json!({ "display_name": too_long })),
        )
        .await;
        assert_eq!(long_resp.status(), ReqStatus::BAD_REQUEST);
    }
}

// =========================================================================
// User UI preferences (GET /api/v1/user/prefs, PUT /api/v1/user/prefs/{key})
// =========================================================================
// Client-owned sync surface: values are opaque JSON documents (session sort
// order, group order, ...) that every omta build reads back verbatim, so all
// shells on all devices converge on one order. Keys are a conservative
// charset because they ride the URL path.

const PREF_VALUE_MAX_BYTES: usize = 64 * 1024;

fn valid_pref_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub async fn handle_list_prefs(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> Response {
    let prefs = match state.store.list_user_prefs(&auth_user.user_id).await {
        Ok(prefs) => prefs,
        Err(e) => return storage_error(e),
    };
    let map = serde_json::Map::from_iter(
        prefs
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v))),
    );
    (StatusCode::OK, Json(serde_json::json!({ "prefs": map }))).into_response()
}

#[derive(Deserialize)]
pub struct PutPrefBody {
    pub value: String,
}

pub async fn handle_put_pref(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(key): Path<String>,
    Json(body): Json<PutPrefBody>,
) -> Response {
    if !valid_pref_key(&key) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid pref key"})),
        )
            .into_response();
    }
    if body.value.len() > PREF_VALUE_MAX_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({"error": "pref value too large"})),
        )
            .into_response();
    }
    if let Err(e) = state
        .store
        .set_user_pref(&auth_user.user_id, &key, &body.value)
        .await
    {
        return storage_error(e);
    }
    // Header-only invalidation so other open omta instances refetch the
    // durable doc instead of trusting a race-prone pushed value (the
    // pending_changed precedent). Without this, a long-lived page keeps its
    // stale doc and rolls the change back on its next pref write.
    // Node-local like every hub broadcast; the client's periodic re-seed
    // covers browsers on other nodes.
    let frame = omt_common::proto::terminal_msg_to_frame(&omt_common::message::TerminalMessage {
        msg_type: "status".to_string(),
        status: "prefs_changed".to_string(),
        ..Default::default()
    });
    match frame {
        Ok(frame) => state
            .hub
            .broadcast_to_browsers_for_user(&auth_user.user_id, frame),
        Err(error) => tracing::warn!(
            pref_key = %key,
            error = %error,
            "failed to encode prefs-changed broadcast"
        ),
    }
    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

fn storage_error(e: StorageError) -> Response {
    tracing::error!("user_prefs storage error: {e}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": "storage error"})),
    )
        .into_response()
}

#[cfg(test)]
mod user_prefs_tests {
    use crate::test_utils::{api_get, api_request, test_cookie, test_server};
    use reqwest::{Method, StatusCode};

    // api_request takes a serde Value body; the wire "value" field is a JSON
    // string holding the client-owned order array.
    fn pref_body(order_json: &str) -> serde_json::Value {
        serde_json::json!({ "value": order_json })
    }

    #[tokio::test]
    async fn prefs_roundtrip_auth_and_validation() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        // Unauthenticated reads/writes are rejected.
        let resp = api_request(&server, Method::GET, "/api/v1/user/prefs", "", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/prefs/session_order",
            "",
            Some(&pref_body("[]")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // PUT then GET roundtrips the opaque JSON document.
        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/prefs/session_order",
            &cookie,
            Some(&pref_body(r#"["sess-b","sess-a"]"#)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/prefs/group_order",
            &cookie,
            Some(&pref_body(r#"["g2","g1"]"#)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = api_get(&server, "/api/v1/user/prefs", &cookie).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.expect("json body");
        let prefs = body.get("prefs").expect("prefs map");
        assert_eq!(
            prefs.get("session_order").and_then(|v| v.as_str()),
            Some(r#"["sess-b","sess-a"]"#)
        );
        assert_eq!(
            prefs.get("group_order").and_then(|v| v.as_str()),
            Some(r#"["g2","g1"]"#)
        );

        // Upsert overwrites the previous value.
        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/prefs/session_order",
            &cookie,
            Some(&pref_body(r#"["sess-a"]"#)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = api_get(&server, "/api/v1/user/prefs", &cookie)
            .await
            .json()
            .await
            .expect("json");
        assert_eq!(
            body["prefs"]["session_order"].as_str(),
            Some(r#"["sess-a"]"#)
        );

        // Hostile keys are refused before touching storage.
        for bad in ["Bad-Key", "a%20b", &"x".repeat(65)] {
            let resp = api_request(
                &server,
                Method::PUT,
                &format!("/api/v1/user/prefs/{bad}"),
                &cookie,
                Some(&pref_body("1")),
            )
            .await;
            assert_ne!(resp.status(), StatusCode::OK, "key {bad:?} must be refused");
        }

        // Oversized values are refused (clients cap order lists well below).
        let resp = api_request(
            &server,
            Method::PUT,
            "/api/v1/user/prefs/session_order",
            &cookie,
            Some(&pref_body(&"x".repeat(65 * 1024))),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}

/// GET /api/v1/user/recovery-hint (#28): claim the one-shot hint parked
/// when a login recovered an auto-disabled account — which of the user's
/// devices were offline at disable time and may need `omtc resume`.
/// Claim semantics: returned once, then cleared; an absent/empty hint is
/// a plain empty object (idempotent, safe to call after every login).
pub async fn handle_take_recovery_hint(
    axum::Extension(auth_user): axum::Extension<crate::auth::AuthUser>,
    State(state): State<Arc<crate::server::AppState>>,
) -> axum::response::Response {
    match state.store.take_recovery_hint(&auth_user.user_id).await {
        Ok(Some(hint_json)) => match serde_json::from_str::<serde_json::Value>(&hint_json) {
            Ok(v) => {
                // #28: expire stale hints (24h) instead of surfacing them
                // on a much later session.
                let stale = v
                    .get("generated_at")
                    .and_then(|g| g.as_str())
                    .and_then(|g| chrono::DateTime::parse_from_rfc3339(g).ok())
                    .map(|g| {
                        chrono::Utc::now() - g.with_timezone(&chrono::Utc)
                            > chrono::Duration::hours(24)
                    })
                    .unwrap_or(false);
                if stale {
                    return (
                        axum::http::StatusCode::OK,
                        axum::Json(serde_json::json!({"devices": []})),
                    )
                        .into_response();
                }
                (axum::http::StatusCode::OK, axum::Json(v)).into_response()
            }
            Err(_) => (
                axum::http::StatusCode::OK,
                axum::Json(serde_json::json!({"devices": []})),
            )
                .into_response(),
        },
        Ok(None) => (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({"devices": []})),
        )
            .into_response(),
        Err(e) => {
            tracing::error!("take_recovery_hint: {e}");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response()
        }
    }
}

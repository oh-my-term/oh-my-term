use axum::{
    extract::{ConnectInfo, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use chrono::Utc;
use omt_common::models::AuditEntry;
use serde::Deserialize;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::auth::{self, AuthUser};
use crate::server::AppState;

// =========================================================================
// GET /api/v1/admin/users
// =========================================================================

pub async fn handle_list_users(State(state): State<Arc<AppState>>) -> Response {
    let users = state.store.admin_list_users().await.unwrap_or_default();
    (StatusCode::OK, Json(users)).into_response()
}

// =========================================================================
// POST /api/v1/admin/users
// =========================================================================

#[derive(Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub display_name: String,
    pub password: String,
    pub role: String,
}

pub async fn handle_create_user(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<CreateUserRequest>,
) -> Response {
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

    if req.role != "admin" && req.role != "user" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "role must be 'admin' or 'user'"})),
        )
            .into_response();
    }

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

    let user = omt_common::models::User {
        id: user_id.clone(),
        username: req.username,
        display_name: req.display_name,
        email: String::new(),
        password_hash,
        role: req.role,
        totp_secret_encrypted: String::new(),
        totp_enabled: false,
        status: "active".to_string(),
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

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_create_user".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({"target_user_id": &user_id, "username": &user.username})
                .to_string(),
            created_at: Utc::now(),
        })
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "user_id": user_id})),
    )
        .into_response()
}

// =========================================================================
// PUT /api/v1/admin/users/{id}/status
// =========================================================================

#[derive(Deserialize)]
pub struct UpdateUserStatusRequest {
    pub status: String,
}

pub async fn handle_update_user_status(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateUserStatusRequest>,
) -> Response {
    if req.status != "active" && req.status != "disabled" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "status must be 'active' or 'disabled'"})),
        )
            .into_response();
    }

    let changed = match state.store.update_user_status(&id, &req.status).await {
        Ok(changed) => changed,
        Err(e) => {
            tracing::error!("update user status: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    if changed {
        let n = state.hub.disconnect_browsers_for_user(&id);
        state.derp_hub.revoke_user_nodes(&id);
        let debug_n = state.remote_debug.remove_sessions_for_user(&id);
        if n > 0 {
            tracing::info!(
                "updated status for user {}: disconnected {} browser(s)",
                id,
                n
            );
        }
        if debug_n > 0 {
            tracing::info!(
                "updated status for user {}: removed {} remote-debug session(s)",
                id,
                debug_n
            );
        }
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_user_status".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({"target_user_id": &id, "status": &req.status}).to_string(),
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// PUT /api/v1/admin/users/{id}/role
// =========================================================================

#[derive(Deserialize)]
pub struct UpdateUserRoleRequest {
    pub role: String,
}

pub async fn handle_update_user_role(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateUserRoleRequest>,
) -> Response {
    if req.role != "admin" && req.role != "user" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "role must be 'admin' or 'user'"})),
        )
            .into_response();
    }

    let changed = match state.store.update_user_role(&id, &req.role).await {
        Ok(changed) => changed,
        Err(e) => {
            tracing::error!("update user role: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    };

    if changed {
        let n = state.hub.disconnect_browsers_for_user(&id);
        state.derp_hub.revoke_user_nodes(&id);
        let debug_n = state.remote_debug.remove_sessions_for_user(&id);
        if n > 0 {
            tracing::info!(
                "updated role for user {}: disconnected {} browser(s)",
                id,
                n
            );
        }
        if debug_n > 0 {
            tracing::info!(
                "updated role for user {}: removed {} remote-debug session(s)",
                id,
                debug_n
            );
        }
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_user_role".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({"target_user_id": &id, "role": &req.role}).to_string(),
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// PUT /api/v1/admin/users/{id}/file-transfer
// =========================================================================

#[derive(Deserialize)]
pub struct UpdateUserFileRelayRequest {
    /// One of global | unlimited | custom | deny (see omts::file_relay).
    pub policy: String,
    /// Bytes/sec; required (1..=MAX_POLICY_BPS) for `custom`, ignored
    /// otherwise.
    pub bps: Option<u64>,
}

pub async fn handle_update_user_file_relay(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateUserFileRelayRequest>,
) -> Response {
    let (policy, bps): (Option<&str>, Option<u64>) = match req.policy.as_str() {
        crate::file_relay::USER_POLICY_GLOBAL => {
            (Some(crate::file_relay::USER_POLICY_GLOBAL), None)
        }
        crate::file_relay::USER_POLICY_UNLIMITED => {
            (Some(crate::file_relay::USER_POLICY_UNLIMITED), None)
        }
        crate::file_relay::USER_POLICY_DENY => (Some(crate::file_relay::USER_POLICY_DENY), None),
        crate::file_relay::USER_POLICY_CUSTOM => match req.bps {
            Some(bps) if bps > 0 && bps <= crate::file_relay::MAX_POLICY_BPS => {
                (Some(crate::file_relay::USER_POLICY_CUSTOM), Some(bps))
            }
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!(
                            "custom policy requires bps in 1..={}",
                            crate::file_relay::MAX_POLICY_BPS
                        )
                    })),
                )
                    .into_response();
            }
        },
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "policy must be one of global|unlimited|custom|deny, got '{other}'"
                    )
                })),
            )
                .into_response();
        }
    };

    match state.store.update_user_file_relay(&id, policy, bps).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("update user file relay: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_user_file_relay".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({
                "target_user_id": &id,
                "policy": policy,
                "bps": bps,
            })
            .to_string(),
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// PUT /api/v1/admin/users/{id}/inactivity-exempt
// =========================================================================

/// #28: whitelist an account out of the inactivity sweep (never
/// auto-disabled, never auto-deleted) — e.g. the public-us reviewer
/// accounts. Admins are exempt by role regardless of this flag.
#[derive(Deserialize)]
pub struct UpdateUserInactivityExemptRequest {
    pub exempt: bool,
}

pub async fn handle_update_user_inactivity_exempt(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateUserInactivityExemptRequest>,
) -> Response {
    match state
        .store
        .update_user_inactivity_exempt(&id, req.exempt)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("update user inactivity exempt: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    if let Err(e) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_inactivity_exempt".into(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: format!("target={} exempt={}", id, req.exempt),
            created_at: chrono::Utc::now(),
        })
        .await
    {
        tracing::error!("admin inactivity-exempt audit insert failed: {e}");
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// PUT /api/v1/admin/users/{id}/p2p-relay
// =========================================================================

#[derive(Deserialize)]
pub struct UpdateUserP2pRelayRequest {
    /// Whether this user's viewer may fall back to the relayed input path
    /// when the direct channel is down (the global `p2p_relay_enabled`
    /// master switch still applies; see omts::p2p_policy).
    pub enabled: bool,
}

pub async fn handle_update_user_p2p_relay(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateUserP2pRelayRequest>,
) -> Response {
    match state.store.update_user_p2p_relay(&id, !req.enabled).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "user not found"})),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("update user p2p relay: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            )
                .into_response();
        }
    }

    // Audit AFTER the business write: an audit failure must not roll the
    // policy flip back, but it must also not vanish — log it loudly (a
    // silent `let _ =` here is a review blocker, see release docs/
    // mistakes.md).
    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    if let Err(e) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_user_p2p_relay".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({
                "target_user_id": &id,
                "enabled": req.enabled,
            })
            .to_string(),
            created_at: Utc::now(),
        })
        .await
    {
        tracing::warn!(
            "audit write failed for admin_update_user_p2p_relay (operator={}, target={}): {}",
            auth_user.user_id,
            id,
            e
        );
    }

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// =========================================================================
// POST /api/v1/admin/users/{id}/reset-password
// =========================================================================

#[derive(Deserialize, Default)]
pub struct ResetPasswordRequest {
    pub new_password: Option<String>,
}

pub async fn handle_reset_password(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<ResetPasswordRequest>>,
) -> Response {
    let req = body.map(|b| b.0).unwrap_or_default();
    // An explicit new_password clears the same floor as self-service
    // change-password (issue #16 W1-08); absent or empty still means
    // "generate a temporary one".
    let temp_password = match req.new_password.filter(|p| !p.is_empty()) {
        Some(new_password) if new_password.len() < auth::MIN_PASSWORD_LEN => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "password must be at least 8 characters"})),
            )
                .into_response();
        }
        Some(new_password) => new_password,
        None => auth::generate_random_password(16),
    };

    let password_hash = match auth::hash_password_bounded(&state, &temp_password).await {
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

    if let Err(e) = state.store.update_user_password(&id, &password_hash).await {
        tracing::error!("reset password: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    let n = state.hub.disconnect_browsers_for_user(&id);
    state.derp_hub.revoke_user_nodes(&id);
    let debug_n = state.remote_debug.remove_sessions_for_user(&id);
    if n > 0 {
        tracing::info!(
            "reset password for user {}: disconnected {} browser(s)",
            id,
            n
        );
    }
    if debug_n > 0 {
        tracing::info!(
            "reset password for user {}: removed {} remote-debug session(s)",
            id,
            debug_n
        );
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_reset_password".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({"target_user_id": &id}).to_string(),
            created_at: Utc::now(),
        })
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "temporary_password": temp_password,
        })),
    )
        .into_response()
}

// =========================================================================
// DELETE /api/v1/admin/users/{id}/totp
// =========================================================================

pub async fn handle_disable_user_totp(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = state.store.update_user_totp(&id, "", false).await {
        tracing::error!("disable user TOTP: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        )
            .into_response();
    }

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_disable_user_totp".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details: serde_json::json!({"target_user_id": &id}).to_string(),
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

#[cfg(test)]
mod disable_user_tests {
    use crate::test_utils::{
        api_get, api_request, create_user_and_cookie, test_cookie, test_server,
    };
    use reqwest::Method;
    use serde_json::json;

    #[tokio::test]
    async fn test_disable_user_disconnects_browser_websockets() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        // Create a regular user to disable
        let user_id = "user-to-disable";
        let password_hash = crate::auth::hash_password("testpass1").expect("hash");
        let now = chrono::Utc::now();
        server
            .state
            .store
            .create_user(&omt_common::models::User {
                display_name: "Disable Test".to_string(),
                password_hash,
                ..omts_storage::test_support::user(user_id, "disabletest", now)
            })
            .await
            .expect("create user");

        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("disable-user-session", user_id);

        // Disable the user via the admin endpoint
        let resp = api_request(
            &server,
            Method::PUT,
            &format!("/api/v1/admin/users/{user_id}/status"),
            &cookie,
            Some(&json!({"status": "disabled"})),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);

        // Verify user is actually disabled in the DB
        let user = server
            .state
            .store
            .get_user_by_id(user_id)
            .await
            .expect("get user");
        assert_eq!(user.status, "disabled");
        assert_eq!(user.auth_version, 1);

        let browser_closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv())
                .await
                .expect("browser websocket did not close after user disable");
        assert!(browser_closed.is_none());
    }

    #[tokio::test]
    async fn admin_password_reset_revokes_target_jwt_and_browser_websocket() {
        let server = test_server().await;
        let admin_cookie = test_cookie(&server).await;
        let user_id = "password-reset-target";
        let target_cookie =
            create_user_and_cookie(&server, user_id, "password-reset-user", "user").await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("password-reset-session", user_id);

        let resp = api_request(
            &server,
            Method::POST,
            &format!("/api/v1/admin/users/{user_id}/reset-password"),
            &admin_cookie,
            Some(&json!({"new_password": "replacement-password-123"})),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let user = server
            .state
            .store
            .get_user_by_id(user_id)
            .await
            .expect("get reset user");
        assert_eq!(user.auth_version, 1);

        let old_cookie_resp = api_get(&server, "/api/v1/user/profile", &target_cookie).await;
        assert_eq!(old_cookie_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

        let browser_closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv())
                .await
                .expect("browser websocket did not close after admin password reset");
        assert!(browser_closed.is_none());
    }
}

#[cfg(test)]
mod audit_tests {
    use crate::test_utils::{api_request, test_cookie, test_server};

    #[tokio::test]
    async fn create_user_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": "newuser1",
                "display_name": "New User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits.iter().any(|a| a.action == "admin_create_user"),
            "audit entry for admin_create_user must exist"
        );
    }

    #[tokio::test]
    async fn update_user_status_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        // Create a user first
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": "statususer",
                "display_name": "Status User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        let body: serde_json::Value = resp.json().await.unwrap();
        let user_id = body["user_id"].as_str().unwrap().to_string();

        let resp = api_request(
            &srv,
            reqwest::Method::PUT,
            &format!("/api/v1/admin/users/{}/status", user_id),
            &cookie,
            Some(&serde_json::json!({"status": "disabled"})),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits
                .iter()
                .any(|a| a.action == "admin_update_user_status"),
            "audit entry for admin_update_user_status must exist"
        );
    }

    #[tokio::test]
    async fn update_user_role_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        // Create a user first
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": "roleuser",
                "display_name": "Role User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        let body: serde_json::Value = resp.json().await.unwrap();
        let user_id = body["user_id"].as_str().unwrap().to_string();

        let resp = api_request(
            &srv,
            reqwest::Method::PUT,
            &format!("/api/v1/admin/users/{}/role", user_id),
            &cookie,
            Some(&serde_json::json!({"role": "admin"})),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits.iter().any(|a| a.action == "admin_update_user_role"),
            "audit entry for admin_update_user_role must exist"
        );
    }

    #[tokio::test]
    async fn reset_password_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        // Create a user first
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": "resetuser",
                "display_name": "Reset User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        let body: serde_json::Value = resp.json().await.unwrap();
        let user_id = body["user_id"].as_str().unwrap().to_string();

        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            &format!("/api/v1/admin/users/{}/reset-password", user_id),
            &cookie,
            Some(&serde_json::json!({})),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits.iter().any(|a| a.action == "admin_reset_password"),
            "audit entry for admin_reset_password must exist"
        );
    }

    #[tokio::test]
    async fn admin_reset_password_rejects_short_new_password() {
        // issue #16 W1-08: an admin-chosen new_password must clear the same
        // floor as self-service change-password (auth::MIN_PASSWORD_LEN). The
        // old handler accepted any non-empty string, down to one character.
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let username = format!("shortpw-user-{}", std::process::id());

        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": username,
                "display_name": "Short Pw User",
                "password": "original-password-1",
                "role": "user"
            })),
        )
        .await;
        let body: serde_json::Value = resp.json().await.expect("create user body");
        let user_id = body["user_id"].as_str().expect("user_id").to_string();
        let reset_path = format!("/api/v1/admin/users/{user_id}/reset-password");

        let login = |password: &str| {
            let url = format!("{}/auth/login", srv.url());
            let username = username.clone();
            let password = password.to_string();
            async move {
                reqwest::Client::new()
                    .post(url)
                    .json(&serde_json::json!({ "username": username, "password": password }))
                    .send()
                    .await
                    .expect("login response")
                    .status()
            }
        };

        for short in ["a", "1234567"] {
            let resp = api_request(
                &srv,
                reqwest::Method::POST,
                &reset_path,
                &cookie,
                Some(&serde_json::json!({ "new_password": short })),
            )
            .await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "new_password={short:?} must be refused"
            );
            let body: serde_json::Value = resp.json().await.expect("reset body");
            assert!(
                body["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("at least 8 characters"),
                "{body}"
            );
        }
        // A refused reset must leave the stored hash alone.
        assert_eq!(
            login("original-password-1").await,
            reqwest::StatusCode::OK
        );
        assert_eq!(login("a").await, reqwest::StatusCode::UNAUTHORIZED);

        // Exactly MIN_PASSWORD_LEN bytes is the floor itself, not past it.
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            &reset_path,
            &cookie,
            Some(&serde_json::json!({ "new_password": "12345678" })),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(login("12345678").await, reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn admin_create_user_rejects_usernames_outside_the_whitelist() {
        // issue #16 W1-09: the admin door applies the same username rule as
        // self-service register (auth::username_rejection).
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let stem = format!("lookalike-{}", std::process::id());

        for bad in [
            format!(" {stem}"),
            format!("{stem}\u{200b}"),
            format!("а{stem}"),
            format!("{stem}@example.com"),
        ] {
            let resp = api_request(
                &srv,
                reqwest::Method::POST,
                "/api/v1/admin/users",
                &cookie,
                Some(&serde_json::json!({
                    "username": bad,
                    "display_name": "Lookalike",
                    "password": "password123",
                    "role": "user"
                })),
            )
            .await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "username={bad:?} must be refused"
            );
            let body: serde_json::Value = resp.json().await.expect("body");
            assert_eq!(
                body["error"],
                "username may only contain letters, digits, '_', '.' and '-'",
                "username={bad:?}"
            );
            assert!(
                srv.state.store.get_user_by_username(&bad).await.is_err(),
                "username={bad:?} must not have been stored"
            );
        }

        // Every admitted character class still goes through.
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": format!("A-._{stem}"),
                "display_name": "Plain User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn disable_user_totp_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        // Create a user first
        let resp = api_request(
            &srv,
            reqwest::Method::POST,
            "/api/v1/admin/users",
            &cookie,
            Some(&serde_json::json!({
                "username": "totpuser",
                "display_name": "Totp User",
                "password": "password123",
                "role": "user"
            })),
        )
        .await;
        let body: serde_json::Value = resp.json().await.unwrap();
        let user_id = body["user_id"].as_str().unwrap().to_string();

        let resp = api_request(
            &srv,
            reqwest::Method::DELETE,
            &format!("/api/v1/admin/users/{}/totp", user_id),
            &cookie,
            None,
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits.iter().any(|a| a.action == "admin_disable_user_totp"),
            "audit entry for admin_disable_user_totp must exist"
        );
    }
}

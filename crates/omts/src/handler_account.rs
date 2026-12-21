//! Self-service account deletion and OAuth reauth grants (#215-3).
//!
//! Google Play's account-deletion policy requires a working in-app path; the
//! web request path (deploy/nginx/omtd-account-deletion.html, #226) is the
//! complement, not a substitute.
//!
//! Design invariants (codex-reviewed, see the #215 design record):
//! - Deletion is a single-transaction hard cascade in
//!   `Store::delete_user_cascade`; the final-admin guard lives inside that
//!   transaction, shared with demotion/deactivation.
//! - Confirmation is password (+TOTP when enabled) OR a purpose-bound
//!   one-shot OAuth reauth grant (+TOTP when enabled). A bare JWT session is
//!   never sufficient: OAuth-first accounts have a random undelivered
//!   password, and letting any valid JWT set a new password would convert a
//!   short-lived stolen session into durable account control.
//! - Confirmation failures burn a per-user, per-process budget BEFORE any
//!   expensive verification runs (bounded hashing stays the concurrency
//!   guard); success releases exactly the window slot it acquired.

use crate::auth::AuthUser;
use crate::cookie::CookieBuilder;
use crate::server::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omt_common::models::AuditEntry;
use omts_storage::StorageError;
use serde::Deserialize;
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;
pub use crate::confirmation::{ConfirmationBudget, REAUTH_PURPOSE_ACCOUNT_DELETE, REAUTH_PURPOSE_SET_PASSWORD};

// ===========================================================================
// DELETE /api/v1/user/account
// ===========================================================================

#[derive(Deserialize)]
pub struct DeleteAccountRequest {
    pub password: Option<String>,
    pub totp_code: Option<String>,
    pub reauth_grant: Option<String>,
}

pub async fn handle_delete_account(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<DeleteAccountRequest>,
) -> Response {
    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return not_found_user();
        }
    };

    let budget = &state.account_confirm_budget;
    let Some(slot) = budget.try_acquire(&auth_user.user_id) else {
        return too_many_attempts();
    };

    match confirm_user_identity(
        &state,
        &user,
        req.password.as_ref(),
        req.reauth_grant.as_ref(),
        REAUTH_PURPOSE_ACCOUNT_DELETE,
        &req.totp_code,
    )
    .await
    {
        ConfirmOutcome::Ok => budget.release(&auth_user.user_id, slot),
        ConfirmOutcome::Fail => {
            // Slot stays occupied — this IS the budget's purpose.
            return confirmation_failed();
        }
        ConfirmOutcome::Busy => {
            budget.release(&auth_user.user_id, slot);
            return server_busy();
        }
        ConfirmOutcome::BadRequest(msg) => {
            budget.release(&auth_user.user_id, slot);
            return bad_request(msg);
        }
    }

    // Device ids are needed for connection teardown after the commit; the
    // cascade removes the rows themselves.
    let device_ids = match state.store.device_ids_for_user(&auth_user.user_id).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!("device_ids_for_user: {e}");
            return internal_error();
        }
    };

    let stats = match state.store.delete_user_cascade(&auth_user.user_id).await {
        Ok(stats) => stats,
        Err(StorageError::LastActiveAdmin) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "cannot delete the last active admin account; transfer admin first"
                })),
            )
                .into_response();
        }
        Err(e) => {
            tracing::error!("delete_user_cascade: {e}");
            return internal_error();
        }
    };

    // Same teardown as logout-all (#119), plus the user's device connections
    // (their tokens are gone; live sockets must not linger on orphaned
    // device ids). Other nodes' connections are not kicked — documented
    // session-revocation latency shared with logout-all.
    let browsers = state.hub.disconnect_browsers_for_user(&auth_user.user_id);
    state.derp_hub.revoke_user_nodes(&auth_user.user_id);
    let debug_sessions = state
        .remote_debug
        .remove_sessions_for_user(&auth_user.user_id);
    for device_id in &device_ids {
        state.hub.disconnect_client(device_id);
    }
    tracing::info!(
        user_id = %auth_user.user_id,
        devices = stats.devices,
        terminal_sessions = stats.terminal_sessions,
        browsers_kicked = browsers,
        remote_debug_sessions_removed = debug_sessions,
        "account deleted by owner"
    );

    let mut response = (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "deleted_devices": stats.devices,
            "deleted_sessions": stats.terminal_sessions,
        })),
    )
        .into_response();
    // The session cookie under every name the browser may hold (issue #16
    // B1-05), then the trusted-device cookie.
    let trust = CookieBuilder {
        name: "trust_token",
        value: "",
        http_only: true,
        secure: false,
        same_site: crate::cookie::SameSite::Strict,
        max_age_secs: Some(0),
    }
    .build(&state.config.url_prefix);
    for cookie in crate::cookie::clear_session_cookies(
        state.config.https_frontend,
        &state.config.url_prefix,
    )
    .into_iter()
    .chain([trust])
    {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response
                .headers_mut()
                .append(axum::http::header::SET_COOKIE, value);
        }
    }
    response
}

// ===========================================================================
// POST /api/v1/user/password — first password for an OAuth-first account
// ===========================================================================

#[derive(Deserialize)]
pub struct SetPasswordRequest {
    pub password: String,
    pub reauth_grant: String,
    pub totp_code: Option<String>,
}

pub async fn handle_set_password(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<SetPasswordRequest>,
) -> Response {
    if req.password.len() < crate::auth::MIN_PASSWORD_LEN {
        return bad_request("password must be at least 8 characters");
    }

    let user = match state.store.get_user_by_id(&auth_user.user_id).await {
        Ok(u) => u,
        Err(_) => {
            return not_found_user();
        }
    };

    let budget = &state.account_confirm_budget;
    let Some(slot) = budget.try_acquire(&auth_user.user_id) else {
        return too_many_attempts();
    };

    // No password leg here by design: this endpoint exists precisely for
    // accounts whose password is a random undelivered string. The OAuth
    // reauth grant IS the confirmation (purpose-bound, one-shot).
    match confirm_user_identity(
        &state,
        &user,
        None,
        Some(&req.reauth_grant),
        REAUTH_PURPOSE_SET_PASSWORD,
        &req.totp_code,
    )
    .await
    {
        ConfirmOutcome::Ok => budget.release(&auth_user.user_id, slot),
        ConfirmOutcome::Fail => return confirmation_failed(),
        ConfirmOutcome::Busy => {
            budget.release(&auth_user.user_id, slot);
            return server_busy();
        }
        ConfirmOutcome::BadRequest(msg) => {
            budget.release(&auth_user.user_id, slot);
            return bad_request(msg);
        }
    }

    let new_hash = match crate::auth::hash_password_bounded(&state, &req.password).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            tracing::error!("hash password: {e}");
            return internal_error();
        }
        Err(_) => return server_busy(),
    };

    if let Err(e) = state
        .store
        .update_user_password(&auth_user.user_id, &new_hash)
        .await
    {
        tracing::error!("set password: {e}");
        return internal_error();
    }

    // update_user_password bumps auth_version: every existing JWT (including
    // this session's) is now dead — same semantics as change_password.
    let browsers = state.hub.disconnect_browsers_for_user(&auth_user.user_id);
    state.derp_hub.revoke_user_nodes(&auth_user.user_id);
    let debug_sessions = state
        .remote_debug
        .remove_sessions_for_user(&auth_user.user_id);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "password_set_via_reauth".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: serde_json::json!({"browsers_kicked": browsers}).to_string(),
            created_at: chrono::Utc::now(),
        })
        .await;
    tracing::info!(
        user_id = %auth_user.user_id,
        browsers_kicked = browsers,
        remote_debug_sessions_removed = debug_sessions,
        "password set via OAuth reauth grant"
    );

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// ===========================================================================
// POST /api/v1/user/oauth/reauth-init — mint an OAuth reauth challenge
// ===========================================================================

#[derive(Deserialize)]
pub struct ReauthInitRequest {
    pub provider_id: String,
    /// Which sensitive operation the grant may confirm: `set-password` or
    /// `account-delete`.
    pub purpose: String,
    #[serde(default)]
    pub callback_target: String,
    #[serde(default)]
    pub state: String,
}

/// Leg 1 of the reauth flow: bind an OAuth challenge to the current account
/// and purpose, return the provider authorize URL. Leg 2 is the OAuth
/// exchange endpoint with the `reauth:` purpose prefix, which issues the
/// one-shot grant only when the provider identity maps to a link of THIS
/// user (see the OAuth exchange handler).
pub async fn handle_oauth_reauth_init(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    headers: HeaderMap,
    Json(req): Json<ReauthInitRequest>,
) -> Response {
    let grant_purpose = match req.purpose.as_str() {
        REAUTH_PURPOSE_SET_PASSWORD => REAUTH_PURPOSE_SET_PASSWORD,
        REAUTH_PURPOSE_ACCOUNT_DELETE => REAUTH_PURPOSE_ACCOUNT_DELETE,
        other => {
            return bad_request_dynamic(format!(
                "unknown purpose '{other}': expected set-password or account-delete"
            ));
        }
    };

    // Dead-end guard: the flow can only succeed for an identity this user
    // has already linked.
    match state.store.list_user_oauth_links(&auth_user.user_id).await {
        Ok(links) if !links.is_empty() => {}
        Ok(_) => {
            return bad_request("no linked oauth identity for this account");
        }
        Err(e) => {
            tracing::error!("list_user_oauth_links: {e}");
            return internal_error();
        }
    }

    crate::handler_oauth_json::oauth_init(
        state,
        crate::handler_oauth_json::InitRequest {
            provider_id: req.provider_id,
            callback_target: req.callback_target,
            state: req.state,
            // reauth flows are user-bound server-side and never mint claim
            // tickets — no flow seal is needed (gitea#24 S1).
            flow_nonce: String::new(),
            // The shell handoff is a sign-in/link thing only; reauth stays
            // with the callback page (system-browser rejects reauth anyway).
            exchange_mode: String::new(),
            android_dev: false,
        },
        &format!("reauth:{grant_purpose}"),
        Some((auth_user.user_id, auth_user.auth_version)),
        crate::handler_oauth_json::request_origin(&headers),
    )
    .await
}

// ===========================================================================
// Confirmation
// ===========================================================================

enum ConfirmOutcome {
    Ok,
    Fail,
    Busy,
    BadRequest(&'static str),
}

/// Verify the deletion/password confirmation: a purpose-bound one-shot OAuth
/// reauth grant or the account password, plus TOTP when the account has it
/// enabled. Deliberately stricter than change_password (which skips TOTP):
/// these operations are irreversible or credential-granting (#215-3).
async fn confirm_user_identity(
    state: &AppState,
    user: &omt_common::models::User,
    password: Option<&String>,
    reauth_grant: Option<&String>,
    grant_purpose: &str,
    totp_code: &Option<String>,
) -> ConfirmOutcome {
    match (password, reauth_grant) {
        (Some(_), Some(_)) => {
            return ConfirmOutcome::BadRequest("provide either password or reauth_grant, not both");
        }
        (None, None) => {
            return ConfirmOutcome::BadRequest("confirmation required: password or reauth_grant");
        }
        _ => {}
    }

    let confirmed = if let Some(grant) = reauth_grant {
        // Purpose split via separate kinds; user binding via the stored
        // payload. One-shot take — replays read as missing (fail-closed).
        let owner = state
            .oauth_reauth_grant_store(grant_purpose)
            .take(grant)
            .await;
        match owner {
            Some(uid) => uid == user.id,
            None => false,
        }
    } else if let Some(password) = password {
        match crate::auth::verify_password_bounded(state, password, &user.password_hash).await {
            // Budget exhaustion must read as busy, not as a wrong password
            // with the work deferred (#210 S7 semantics).
            Err(_) => return ConfirmOutcome::Busy,
            Ok(ok) => ok,
        }
    } else {
        unreachable!("either password or grant is present (matched above)")
    };

    if !confirmed {
        return ConfirmOutcome::Fail;
    }

    if user.totp_enabled {
        let Some(code) = totp_code.as_deref() else {
            return ConfirmOutcome::BadRequest("totp_code required");
        };
        let Some(crypto) = state.crypto.as_ref() else {
            tracing::error!("confirm identity: crypto not configured");
            return ConfirmOutcome::Busy;
        };
        let secret = match crypto.decrypt(&user.totp_secret_encrypted) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("decrypt TOTP secret: {e}");
                return ConfirmOutcome::Busy;
            }
        };
        let matched_step = match crate::auth::verify_totp_step(&secret, &user.username, code) {
            Ok(Some(step)) => step,
            Ok(None) => return ConfirmOutcome::Fail,
            Err(e) => {
                tracing::error!("verify TOTP: {e}");
                return ConfirmOutcome::Busy;
            }
        };
        // The confirmation code is CONSUMED like a login code (4.2.32
        // audit F-3 slow batch): without this, a code used to confirm a
        // sensitive action stayed replayable within its validity window.
        // Bound to the secret blob so a concurrent secret rotation cannot
        // spend the new secret's fresh ledger on this old-secret flow.
        match state
            .store
            .record_totp_step(&user.id, matched_step, &user.totp_secret_encrypted)
            .await
        {
            Ok(true) => {}
            Ok(false) => return ConfirmOutcome::Fail,
            Err(e) => {
                tracing::error!("consume TOTP step: {e}");
                return ConfirmOutcome::Busy;
            }
        }
    }

    ConfirmOutcome::Ok
}

fn not_found_user() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error": "user not found"})),
    )
        .into_response()
}

fn bad_request(msg: &'static str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

fn bad_request_dynamic(msg: String) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

fn confirmation_failed() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "confirmation failed" })),
    )
        .into_response()
}

fn too_many_attempts() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({
            "error": "too many confirmation attempts, try again later"
        })),
    )
        .into_response()
}

fn server_busy() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({
            "error": "server busy, please try again shortly"
        })),
    )
        .into_response()
}

fn internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "internal error" })),
    )
        .into_response()
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn exhausted_budget_refuses_before_any_work() {
        let budget = ConfirmationBudget::with_config(2, Duration::from_secs(900));
        assert!(budget.try_acquire("u1").is_some());
        assert!(budget.try_acquire("u1").is_some());
        assert!(
            budget.try_acquire("u1").is_none(),
            "third attempt must be refused"
        );
        // Other users are unaffected.
        assert!(budget.try_acquire("u2").is_some());
    }

    #[test]
    fn release_refunds_only_the_acquired_window() {
        let budget = ConfirmationBudget::with_config(1, Duration::from_millis(20));
        let slot = budget.try_acquire("u1").unwrap();
        assert!(budget.try_acquire("u1").is_none());

        // Window rolls over; the budget refills…
        std::thread::sleep(Duration::from_millis(40));
        assert!(budget.try_acquire("u1").is_some());

        // …and releasing the OLD window's slot must not refund the new one.
        budget.release("u1", slot);
        assert!(
            budget.try_acquire("u1").is_none(),
            "stale-window release must not count down the new window"
        );
    }

    #[test]
    fn release_on_same_window_refunds_the_slot() {
        let budget = ConfirmationBudget::with_config(1, Duration::from_secs(900));
        let slot = budget.try_acquire("u1").unwrap();
        assert!(budget.try_acquire("u1").is_none());
        budget.release("u1", slot);
        assert!(
            budget.try_acquire("u1").is_some(),
            "same-window release refunds"
        );
    }
}

#[cfg(test)]
mod delete_account_tests {
    use crate::test_utils::{api_request, test_cookie, test_server, test_server_with_flags};
    use omt_common::models::{Device, TerminalSession};
    use reqwest::{Method, StatusCode};

    async fn seed_device_and_session(server: &crate::test_utils::TestServer) {
        let n = chrono::Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "device".into(),
                registration_token_hash: "rh".into(),
                device_token_hash: "dh".into(),
                ..omts_storage::test_support::device("del-dev", "test-admin", n)
            })
            .await
            .unwrap();
        server
            .state
            .store
            .create_terminal_session(&TerminalSession {
                name: "session".into(),
                ..omts_storage::test_support::session("del-sess", "test-admin", "del-dev", n)
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_requires_a_confirmation_leg() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn wrong_password_burns_budget_then_429s() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        for attempt in 0..5 {
            let resp = api_request(
                &server,
                Method::DELETE,
                "/api/v1/user/account",
                &cookie,
                Some(&serde_json::json!({"password": "wrong"})),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "attempt {attempt}");
        }
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            // Even the CORRECT password is refused now: the budget gates
            // before any verification work.
            Some(&serde_json::json!({"password": "admin"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        // And the account is intact.
        assert!(server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .is_ok());
    }

    /// The stock server has exactly one admin ("test-admin"), so any
    /// self-deletion test must first mint a second admin or the final-admin
    /// guard (correctly) refuses the operation.
    async fn seed_second_admin(server: &crate::test_utils::TestServer) {
        let now = chrono::Utc::now();
        server
            .state
            .store
            .create_user(&omt_common::models::User {
                display_name: "Admin 2".into(),
                password_hash: crate::auth::hash_password("admin2").unwrap(),
                role: "admin".into(),
                ..omts_storage::test_support::user("test-admin-2", "admin2", now)
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_with_password_cascades_kicks_and_invalidates_jwt() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_second_admin(&server).await;
        seed_device_and_session(&server).await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("del-browser", "test-admin");

        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"password": "admin"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["deleted_devices"], 1);
        assert_eq!(body["deleted_sessions"], 1);

        // The user row is gone: the old JWT now reads as unauthorized.
        assert!(server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .is_err());
        let old = crate::test_utils::api_get(&server, "/api/v1/user/profile", &cookie).await;
        assert_eq!(old.status(), StatusCode::UNAUTHORIZED);

        // Device rows and sessions are gone (no orphaned live routes).
        assert!(server
            .state
            .store
            .device_ids_for_user("test-admin")
            .await
            .unwrap()
            .is_empty());

        // The live browser socket was closed.
        let closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv()).await;
        assert!(
            matches!(closed, Ok(None) | Err(_)),
            "browser must be kicked"
        );
    }

    #[tokio::test]
    async fn delete_refuses_the_last_admin_with_409() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"password": "admin"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert!(server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_accepts_a_purpose_bound_reauth_grant() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_second_admin(&server).await;

        // A set-password grant must NOT confirm a deletion…
        server
            .state
            .oauth_reauth_grant_set_password
            .put("grant-cross", "test-admin")
            .await;
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"reauth_grant": "grant-cross"})),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "cross-purpose grant"
        );

        // …while the account-delete grant does.
        server
            .state
            .oauth_reauth_grant_account_delete
            .put("grant-del", "test-admin")
            .await;
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"reauth_grant": "grant-del"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .is_err());

        // One-shot: the grant was consumed by the successful deletion —
        // a replay (even with a live session for some other user) finds
        // nothing. Verify the store state directly.
        assert!(server
            .state
            .oauth_reauth_grant_account_delete
            .take("grant-del")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn set_password_requires_grant_then_kicks_sessions() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        // Wrong-purpose grant.
        server
            .state
            .oauth_reauth_grant_account_delete
            .put("grant-ad", "test-admin")
            .await;
        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/password",
            &cookie,
            Some(&serde_json::json!({"password": "new-password-1", "reauth_grant": "grant-ad"})),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "cross-purpose grant"
        );

        // Right-purpose grant: password is set, auth_version bumped.
        server
            .state
            .oauth_reauth_grant_set_password
            .put("grant-sp", "test-admin")
            .await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("sp-browser", "test-admin");
        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/user/password",
            &cookie,
            Some(&serde_json::json!({"password": "new-password-1", "reauth_grant": "grant-sp"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let user = server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .unwrap();
        assert!(user.auth_version >= 1, "auth_version must bump");
        let closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), browser_rx.recv()).await;
        assert!(
            matches!(closed, Ok(None) | Err(_)),
            "browsers must be kicked"
        );

        // The new password actually logs in.
        let client = reqwest::Client::new();
        let login = client
            .post(format!("{}/auth/login", server.url()))
            .json(&serde_json::json!({"username": "admin", "password": "new-password-1"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn totp_enabled_requires_the_code() {
        let server = test_server_with_flags(crate::test_utils::TestServerFlags {
            crypto_secret: Some("test-crypto-secret".to_string()),
            ..Default::default()
        })
        .await;
        let cookie = test_cookie(&server).await;

        let secret = crate::auth::generate_totp_secret();
        let encrypted = server
            .state
            .crypto
            .as_ref()
            .expect("crypto enabled")
            .encrypt(&secret)
            .expect("encrypt TOTP secret");
        server
            .state
            .store
            .update_user_totp("test-admin", &encrypted, true)
            .await
            .unwrap();

        // Second admin so the deletion is legal once confirmed.
        let admin2 = omt_common::models::User {
            display_name: "Admin 2".into(),
            password_hash: crate::auth::hash_password("admin2").unwrap(),
            role: "admin".into(),
            ..omts_storage::test_support::user("test-admin-2", "admin2", chrono::Utc::now())
        };
        server.state.store.create_user(&admin2).await.unwrap();

        // Missing code → 400, before burning the confirmation.
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"password": "admin"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Wrong code → 401.
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"password": "admin", "totp_code": "000000"})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Valid code → deletion goes through.
        let code = crate::auth::create_totp(&secret, "admin")
            .unwrap()
            .generate_current()
            .to_string();
        let resp = api_request(
            &server,
            Method::DELETE,
            "/api/v1/user/account",
            &cookie,
            Some(&serde_json::json!({"password": "admin", "totp_code": code})),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(server
            .state
            .store
            .get_user_by_id("test-admin")
            .await
            .is_err());
    }
}

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Extension, Json,
};
use chrono::Utc;
use omt_common::models::{AccountDirectDevice, AuditEntry, Device, DirectDevice};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::auth::{self, AuthDevice, AuthUser};
use crate::server::AppState;

fn generate_token() -> String {
    use rand::Rng;
    let mut buf = [0u8; 32];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn generate_setup_id() -> String {
    use rand::Rng;
    let mut buf = [0u8; 8];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

#[cfg(test)]
fn exchange_setup_failures_for_test() -> &'static Mutex<HashSet<String>> {
    static FAILURES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    FAILURES.get_or_init(|| Mutex::new(HashSet::new()))
}

#[cfg(test)]
fn register_setup_failures_for_test() -> &'static Mutex<HashSet<String>> {
    static FAILURES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    FAILURES.get_or_init(|| Mutex::new(HashSet::new()))
}

#[cfg(test)]
fn inject_exchange_setup_bookkeeping_failure_for_test(setup_token: &str) {
    exchange_setup_failures_for_test()
        .lock()
        .unwrap()
        .insert(auth::hash_token(setup_token));
}

#[cfg(test)]
fn inject_register_setup_bookkeeping_failure_for_test(reg_token: &str) {
    register_setup_failures_for_test()
        .lock()
        .unwrap()
        .insert(auth::hash_token(reg_token));
}

#[cfg(test)]
fn maybe_fail_exchange_setup_bookkeeping_for_test(
    setup_token_hash: &str,
) -> Result<(), omts_storage::StorageError> {
    if exchange_setup_failures_for_test()
        .lock()
        .unwrap()
        .remove(setup_token_hash)
    {
        return Err(omts_storage::StorageError::QueryFailed(
            "injected exchange bookkeeping failure".into(),
        ));
    }
    Ok(())
}

#[cfg(not(test))]
fn maybe_fail_exchange_setup_bookkeeping_for_test(
    _setup_token_hash: &str,
) -> Result<(), omts_storage::StorageError> {
    Ok(())
}

#[cfg(test)]
fn maybe_fail_register_setup_bookkeeping_for_test(
    registration_token_hash: &str,
) -> Result<(), omts_storage::StorageError> {
    if register_setup_failures_for_test()
        .lock()
        .unwrap()
        .remove(registration_token_hash)
    {
        return Err(omts_storage::StorageError::QueryFailed(
            "injected register bookkeeping failure".into(),
        ));
    }
    Ok(())
}

#[cfg(not(test))]
fn maybe_fail_register_setup_bookkeeping_for_test(
    _registration_token_hash: &str,
) -> Result<(), omts_storage::StorageError> {
    Ok(())
}

async fn restore_setup_token_after_exchange_failure(
    state: &AppState,
    setup_token_hash: &str,
    user_id: &str,
    expires_at: &chrono::DateTime<Utc>,
) {
    if let Err(e) = state
        .store
        .create_setup_token(setup_token_hash, user_id, expires_at)
        .await
    {
        tracing::warn!(
            "handle_get_setup_token: failed to restore setup token after bookkeeping error: {}",
            e
        );
    }
}

async fn rollback_setup_backed_registration_failure(
    state: &AppState,
    user_id: &str,
    device_id: &str,
    registration_token_hash: &str,
    registration_expires_at: &chrono::DateTime<Utc>,
) {
    if let Err(e) = state
        .store
        .rollback_setup_backed_registration(
            user_id,
            device_id,
            registration_token_hash,
            registration_expires_at,
        )
        .await
    {
        tracing::warn!(
            "handle_register: failed to atomically roll back setup-backed registration for device {}: {}",
            device_id,
            e
        );
    }
}

#[derive(Deserialize)]
pub struct RegisterRequest {
    name: Option<String>,
}

/// POST /api/v1/devices/reg-token (JWT auth)
/// Creates a registration token bound to the authenticated user, stored in DB.
pub async fn handle_create_reg_token(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> impl IntoResponse {
    let token = generate_token();
    let token_hash = auth::hash_token(&token);
    let now = chrono::Utc::now();
    let expires_at = now + chrono::Duration::hours(1);

    if let Err(e) = state
        .store
        .create_registration_token(&token_hash, &auth_user.user_id, &expires_at)
        .await
    {
        tracing::warn!("handle_create_reg_token: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to create registration token"})),
        );
    }

    if let Err(e) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "registration_token_created".into(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: format!("expires_at={expires_at}"),
            created_at: now,
        })
        .await
    {
        tracing::warn!(user_id = %auth_user.user_id, error = %e, "registration token audit failed");
    }
    let reg_code = format!("{}/{}", state.base_url(), token);

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "reg_token": token,
            "reg_code": reg_code,
        })),
    )
}

pub async fn handle_register(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> impl IntoResponse {
    // Display-only field (stored in device.registered_ip + audit.source_ip).
    // NOT for rate-limiting — see crate::net::display_ip docs.
    let remote_ip = crate::net::display_ip(&headers, &addr, state.trust_proxy);
    let now = Utc::now();

    // Extract X-Reg-Token header
    let reg_token = headers
        .get("X-Reg-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if reg_token.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "missing registration token"})),
        );
    }

    let reg_token_hash = auth::hash_token(&reg_token);

    // Path 1: pending device (pre-created via POST /api/v1/devices/create)
    match state
        .store
        .get_device_by_reg_token_hash(&reg_token_hash)
        .await
    {
        Ok(pending_device) => {
            let name = req
                .name
                .clone()
                .unwrap_or_else(|| pending_device.name.clone());
            let effective_name = if name.is_empty() {
                pending_device.name.clone()
            } else {
                name
            };

            let device_token = generate_token();
            let device_token_hash = auth::hash_token(&device_token);

            if let Err(_e) = state
                .store
                .activate_pending_device(
                    &pending_device.id,
                    &device_token_hash,
                    &remote_ip,
                    &effective_name,
                )
                .await
            {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to activate device"})),
                );
            }

            let _ = state
                .store
                .insert_audit(&AuditEntry {
                    id: 0,
                    user_id: pending_device.user_id.clone(),
                    device_id: pending_device.id.clone(),
                    action: "device_registered".to_string(),
                    source_ip: remote_ip,
                    token_prefix: auth::token_prefix(&device_token),
                    details: format!("name={}", effective_name),
                    created_at: now,
                })
                .await;

            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "device_id": pending_device.id,
                    "device_token": device_token,
                })),
            );
        }
        Err(omts_storage::StorageError::NotFound) => {
            // Not a pending device — try registration_tokens table
        }
        Err(_e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal error"})),
            );
        }
    }

    let name = req.name.unwrap_or_default();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name is required"})),
        );
    }

    // Path 2: registration_tokens table (created via POST /api/v1/devices/reg-token)
    let (user_id, reg_token_expires_at) = match state
        .store
        .consume_registration_token(&reg_token_hash)
        .await
    {
        Ok((uid, expires_at)) => {
            if expires_at < now {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": "registration token expired"})),
                );
            }
            (uid, expires_at)
        }
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "invalid registration token"})),
            );
        }
    };

    let device_token = generate_token();
    let device_id = generate_token()[..16].to_string();

    let device = Device {
        id: device_id.clone(),
        user_id: user_id.clone(),
        name: name.clone(),
        registration_token_hash: reg_token_hash.clone(),
        device_token_hash: auth::hash_token(&device_token),
        registered_ip: remote_ip.clone(),
        status: "active".to_string(),
        created_at: now,
        last_seen_at: now,
        client_version: String::new(),
        client_os: String::new(),
    };

    if let Err(_e) = state.store.create_device(&device).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to create device"})),
        );
    }

    let mark_setup_session_registered =
        match maybe_fail_register_setup_bookkeeping_for_test(&reg_token_hash) {
            Ok(()) => {
                state
                    .store
                    .mark_setup_session_registered(&reg_token_hash, &device_id, &name, &now)
                    .await
            }
            Err(e) => Err(e),
        };

    match mark_setup_session_registered {
        Ok(()) | Err(omts_storage::StorageError::NotFound) => {}
        Err(e) => {
            rollback_setup_backed_registration_failure(
                state.as_ref(),
                &user_id,
                &device_id,
                &reg_token_hash,
                &reg_token_expires_at,
            )
            .await;
            tracing::warn!(
                "handle_register: failed to finalize setup-backed registration for device {}: {}",
                device_id,
                e
            );
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to finalize device registration"})),
            );
        }
    }

    if let Err(e) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: user_id.clone(),
            device_id: device_id.clone(),
            action: "device_registered".to_string(),
            source_ip: remote_ip,
            token_prefix: auth::token_prefix(&device_token),
            details: format!("name={}", name),
            created_at: now,
        })
        .await
    {
        tracing::warn!(device_id = %device_id, error = %e, "device registration audit failed");
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "device_id": device_id,
            "device_token": device_token,
        })),
    )
}

// New endpoint: POST /api/v1/devices/create (JWT auth)
// Creates a pending device pre-authorized for a user.

#[derive(Deserialize)]
pub struct CreatePendingDeviceRequest {
    name: Option<String>,
}

pub async fn handle_create_pending_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<CreatePendingDeviceRequest>,
) -> impl IntoResponse {
    let name = req.name.unwrap_or_default();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name is required"})),
        );
    }

    let reg_token = auth::generate_token();
    let reg_token_hash = auth::hash_token(&reg_token);
    let device_id = auth::generate_token()[..16].to_string();
    let now = Utc::now();

    let device = Device {
        id: device_id.clone(),
        user_id: auth_user.user_id.clone(),
        name: name.clone(),
        registration_token_hash: reg_token_hash,
        device_token_hash: String::new(),
        registered_ip: String::new(),
        status: "pending".to_string(),
        created_at: now,
        last_seen_at: now,
        client_version: String::new(),
        client_os: String::new(),
    };

    if let Err(_e) = state.store.create_device(&device).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to create pending device"})),
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "device_id": device_id,
            "registration_token": reg_token,
        })),
    )
}

#[derive(Serialize)]
struct DeviceList {
    devices: Vec<DeviceWithStatus>,
    direct_devices: Vec<AccountDirectDevice>,
}

#[derive(Serialize)]
struct DeviceWithStatus {
    #[serde(flatten)]
    device: omts_storage::ListedDevice,
    connected: bool,
    /// Bare IP, null offline. The UI falls back to `registered_ip`.
    remote_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_node_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_stun: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_policy_flags: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signed_name: Option<SignedNameMeta>,
}

#[derive(Serialize)]
struct SignedNameMeta {
    value: String,
    rev: u64,
    issued_at: i64,
    signer_fp: String,
    sig_b64: String,
}

fn signed_name_meta_from_row(
    row: omts_storage::signed_meta::SignedMetaRow,
) -> Option<SignedNameMeta> {
    let value = String::from_utf8(row.value).ok()?;
    let sig_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(row.sig)
    };
    Some(SignedNameMeta {
        value,
        rev: row.rev,
        issued_at: row.issued_at,
        signer_fp: row.signer_fp,
        sig_b64,
    })
}

pub async fn handle_list_devices(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let devices = match state.store.list_device_summaries(&auth_user.user_id).await {
        Ok(devices) => devices,
        Err(error) => {
            tracing::warn!(%error, "listing devices");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to list devices"})),
            )
                .into_response();
        }
    };
    let device_ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
    let mut names = state
        .store
        .signed_meta_get_many("device", &device_ids, "name")
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("device list signed metadata lookup failed: {e}");
            Default::default()
        });
    let routes = state
        .store
        .online_devices(&device_ids)
        .await
        .unwrap_or_default();
    let filter_connected = params.get("connected").is_some_and(|v| v == "1");
    let relay_policy_flags = if routes.values().any(|route| route.device_relay) {
        let allowed = state
            .store
            .get_user_access(&auth_user.user_id)
            .await
            .is_ok_and(|user| !user.p2p_relay_deny);
        let policy = crate::p2p_policy::P2pPolicy::load(&state.store).await;
        Some(crate::p2p_policy::policy_flags_word(
            policy.relay_allowed(!allowed),
        ))
    } else {
        None
    };
    let mut result = Vec::with_capacity(devices.len());
    for mut device in devices {
        let route = routes.get(&device.id);
        // The shared registry takes precedence. Only unclaimed connections
        // and routes without an address need local transport metadata.
        let local = if route.is_none_or(|route| route.remote_addr.is_empty()) {
            state.hub.clients_for_device(&device.id)
        } else {
            Vec::new()
        };
        let connected = route.is_some() || !local.is_empty();
        if filter_connected && !connected {
            continue;
        }
        let live_os = route
            .map(|route| &route.client_os)
            .or_else(|| local.first().map(|client| &client.client_os));
        if let Some(os) = live_os.filter(|os| !os.is_empty()) {
            device.client_os.clone_from(os);
        }
        let live_version = route
            .map(|route| &route.client_version)
            .filter(|ver| !ver.is_empty())
            .or_else(|| {
                local
                    .iter()
                    .map(|client| &client.client_version)
                    .find(|ver| !ver.is_empty())
            });
        if let Some(ver) = live_version {
            device.client_version.clone_from(ver);
        }
        let remote_addr = route
            .map(|route| &route.remote_addr)
            .filter(|addr| !addr.is_empty())
            .or_else(|| {
                local
                    .iter()
                    .map(|client| &client.remote_addr)
                    .find(|addr| !addr.is_empty())
            })
            .cloned();
        let relay = route.filter(|route| route.device_relay);
        result.push(DeviceWithStatus {
            connected,
            remote_addr,
            relay_node_id: relay.map(|route| route.node_id),
            relay_policy_flags: relay.and(relay_policy_flags),
            relay_stun: relay.and_then(|_| state.hub.stun_public_addr.get().cloned()),
            signed_name: names.remove(&device.id).and_then(signed_name_meta_from_row),
            device,
        });
    }

    let direct_devices = match state
        .store
        .list_account_direct_devices(&auth_user.user_id)
        .await
    {
        Ok(devices) => devices,
        Err(error) => {
            tracing::warn!(%error, "listing account direct devices");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to list direct devices"})),
            )
                .into_response();
        }
    };
    Json(DeviceList {
        devices: result,
        direct_devices,
    })
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct AddDirectDevice {
    name: String,
    direct_endpoint: DirectDevice,
}

pub(crate) async fn handle_catalog_handoff(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthDevice>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let after = params.get("after").map(String::as_str).unwrap_or_default();
    if after.len() > 128 || after.contains(char::is_control) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "invalid catalog cursor" })));
    }
    match state.store.handoff_device_catalog(&auth.user_id, &auth.device_id, after).await {
        Ok(rows) => {
            state.hub.disconnect_legacy_client(&auth.device_id);
            let next = rows.last().filter(|_| rows.len() == 128).map(|row| row.id.clone());
            (StatusCode::OK, Json(serde_json::json!({ "sessions": rows, "next": next })))
        }
        Err(omts_storage::StorageError::NotFound) => (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": "device not found",
        }))),
        Err(omts_storage::StorageError::ClusterUpgradeInProgress) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "cluster_upgrade_in_progress",
            })),
        ),
        Err(error) => {
            tracing::warn!(%error, "handing off legacy catalog");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"catalog handoff failed"})))
        }
    }
}

pub(crate) async fn handle_add_direct_device(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<AddDirectDevice>,
) -> impl IntoResponse {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "invalid device name"})));
    }
    if let Err(error) = body.direct_endpoint.validate() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": error})));
    }
    let entry = AccountDirectDevice {
        id: format!("d_{}", uuid::Uuid::new_v4().simple()),
        name: name.into(),
        direct_endpoint: body.direct_endpoint,
    };
    match state.store.create_account_direct_device(&user.user_id, &entry).await {
        Ok(true) => (StatusCode::CREATED, Json(serde_json::json!(entry))),
        Ok(false) => (StatusCode::CONFLICT, Json(serde_json::json!({"error": "account direct device limit reached"}))),
        Err(error) => {
            tracing::warn!(%error, "adding account direct device");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "failed to add direct device"})))
        }
    }
}

pub(crate) async fn handle_get_direct_device(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.store.list_account_direct_devices(&user.user_id).await {
        Ok(devices) => match devices.into_iter().find(|device| device.id == id) {
            Some(device) => (StatusCode::OK, Json(serde_json::json!(device))),
            None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "unknown direct device"}))),
        },
        Err(error) => {
            tracing::warn!(%error, "reading account direct device");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "failed to read direct device"})))
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct UpdateDirectDevice {
    expected: DirectDevice,
    endpoint: DirectDevice,
}

pub(crate) async fn handle_update_direct_device(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDirectDevice>,
) -> impl IntoResponse {
    if let Err(error) = body.endpoint.validate() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": error})));
    }
    if body.endpoint.fingerprint != body.expected.fingerprint {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "cannot change direct device fingerprint"})));
    }
    if body.endpoint.device_id() != body.expected.device_id() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "cannot change direct device identity"})));
    }
    match state
        .store
        .update_account_direct_device(&user.user_id, &id, &body.expected, &body.endpoint)
        .await
    {
        Ok(omts_storage::AccountDirectDeviceUpdate::Updated(device)) => {
            (StatusCode::OK, Json(serde_json::json!(device)))
        }
        Ok(omts_storage::AccountDirectDeviceUpdate::NotFound) => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "unknown direct device"})))
        }
        Ok(omts_storage::AccountDirectDeviceUpdate::Conflict) => {
            (StatusCode::CONFLICT, Json(serde_json::json!({"error": "direct device endpoint changed"})))
        }
        Err(error) => {
            tracing::warn!(%error, "updating account direct device");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "failed to update direct device"})))
        }
    }
}

pub(crate) async fn handle_delete_direct_device(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.store.delete_account_direct_device(&user.user_id, &id).await {
        Ok(true) => (StatusCode::OK, Json(serde_json::json!({}))),
        Ok(false) => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "unknown direct device"}))),
        Err(error) => {
            tracing::warn!(%error, "deleting account direct device");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": "failed to delete direct device"})))
        }
    }
}

#[cfg(test)]
mod list_devices_metadata_tests {
    use crate::test_utils::{api_get, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;

    #[tokio::test]
    async fn direct_device_update_compares_expected_and_preserves_identity() {
        use crate::test_utils::{api_request, create_user_and_cookie};
        let server = test_server().await;
        let owner = create_user_and_cookie(&server, "direct-update-owner", "direct-update-owner", "user").await;
        let other = create_user_and_cookie(&server, "direct-update-other", "direct-update-other", "user").await;
        let original = serde_json::json!({
            "address": "127.0.0.1:42042",
            "fingerprint": "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        });
        let created = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/devices/direct",
            &owner,
            Some(&serde_json::json!({
                "name": "Direct update",
                "direct_endpoint": original.clone()
            })),
        )
        .await;
        assert_eq!(created.status(), reqwest::StatusCode::CREATED);
        let device: serde_json::Value = created.json().await.unwrap();
        let path = format!("/api/v1/devices/direct/{}", device["id"].as_str().unwrap());
        let updated_endpoint = serde_json::json!({
            "address": "127.0.0.1:42043",
            "fingerprint": original["fingerprint"].clone(),
            "tailscale": {
                "node_key": "a".repeat(64),
                "derp_servers": [{"url": "https://relay.example", "ip_derp": false, "stun_port": 3479}]
            }
        });
        let update_body = serde_json::json!({
            "expected": original.clone(),
            "endpoint": updated_endpoint.clone()
        });

        assert_eq!(
            api_request(&server, reqwest::Method::PUT, &path, &other, Some(&update_body)).await.status(),
            reqwest::StatusCode::NOT_FOUND,
        );
        let fingerprint_body = serde_json::json!({
            "expected": original.clone(),
            "endpoint": {
                "address": "127.0.0.1:42043",
                "fingerprint": "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"
            }
        });
        assert_eq!(
            api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&fingerprint_body)).await.status(),
            reqwest::StatusCode::BAD_REQUEST,
        );
        let invalid_body = serde_json::json!({
            "expected": original.clone(),
            "endpoint": {
                "address": "127.0.0.1:0",
                "fingerprint": original["fingerprint"].clone()
            }
        });
        assert_eq!(
            api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&invalid_body)).await.status(),
            reqwest::StatusCode::BAD_REQUEST,
        );

        let updated = api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&update_body)).await;
        assert_eq!(updated.status(), reqwest::StatusCode::OK);
        let updated_device: serde_json::Value = updated.json().await.unwrap();
        assert_eq!(updated_device["id"], device["id"]);
        assert_eq!(updated_device["name"], device["name"]);
        assert_eq!(updated_device["direct_endpoint"], updated_endpoint);
        let fetched: serde_json::Value = api_get(&server, &path, &owner).await.json().await.unwrap();
        assert_eq!(fetched, updated_device);

        let stale = api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&update_body)).await;
        assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);

        // A second update must compare against the persisted relay settings.
        let mut next = updated_endpoint.clone();
        next["tailscale"]["derp_servers"][0]["stun_port"] = serde_json::json!(3480);
        let change_port = serde_json::json!({"expected": updated_endpoint, "endpoint": next});
        let changed = api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&change_port)).await;
        assert_eq!(changed.status(), reqwest::StatusCode::OK);
        let stale = api_request(&server, reqwest::Method::PUT, &path, &owner, Some(&change_port)).await;
        assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);

        let tofu_created = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/devices/direct",
            &owner,
            Some(&serde_json::json!({
                "name": "Direct tofu",
                "direct_endpoint": {
                    "address": "127.0.0.1:42044",
                    "fingerprint": ""
                }
            })),
        )
        .await;
        assert_eq!(tofu_created.status(), reqwest::StatusCode::CREATED);
        let tofu: serde_json::Value = tofu_created.json().await.unwrap();
        let tofu_path = format!("/api/v1/devices/direct/{}", tofu["id"].as_str().unwrap());
        let identity_body = serde_json::json!({
            "expected": {
                "address": "127.0.0.1:42044",
                "fingerprint": ""
            },
            "endpoint": {
                "address": "127.0.0.1:42045",
                "fingerprint": ""
            }
        });
        assert_eq!(
            api_request(&server, reqwest::Method::PUT, &tofu_path, &owner, Some(&identity_body)).await.status(),
            reqwest::StatusCode::BAD_REQUEST,
        );
    }

    #[tokio::test]
    async fn direct_device_directory_is_shared_within_the_account() {
        use crate::test_utils::{api_request, create_user_and_cookie};
        let server = test_server().await;
        let owner = create_user_and_cookie(&server, "direct-owner", "direct-owner", "user").await;
        let other = create_user_and_cookie(&server, "direct-other", "direct-other", "user").await;
        let payload = serde_json::json!({
            "name": "Direct example",
            "direct_endpoint": {
                "address": "127.0.0.1:42042",
                "fingerprint": "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
            }
        });
        let created = api_request(&server, reqwest::Method::POST, "/api/v1/devices/direct", &owner, Some(&payload)).await;
        assert_eq!(created.status(), reqwest::StatusCode::CREATED);
        let device: serde_json::Value = created.json().await.unwrap();
        let path = format!("/api/v1/devices/direct/{}", device["id"].as_str().unwrap());
        let second_login = format!("jwt_token={}", server.state.jwt
            .issue("direct-owner", "direct-owner", "user", 0).unwrap());
        let list: serde_json::Value = api_get(&server, "/api/v1/devices", &second_login).await.json().await.unwrap();
        assert_eq!(list["direct_devices"][0], device);
        assert_eq!(api_get(&server, &path, &other).await.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(
            api_request(&server, reqwest::Method::DELETE, &path, &other, None).await.status(),
            reqwest::StatusCode::NOT_FOUND,
        );
        assert_eq!(api_get(&server, &path, &second_login).await.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn list_devices_exposes_live_remote_addr_while_connected() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let store = &server.state.store;
        let now = Utc::now();
        let cases = [
            (
                "remote",
                "Remote host",
                "10.2.3.7",
                "linux",
                Some(("203.0.113.10", "linux")),
            ),
            (
                "os",
                "Windows host",
                "10.2.3.4",
                "",
                Some(("203.0.113.9:4321", "windows")),
            ),
            ("stored-os", "WSL host", "10.2.3.5", "linux", None),
            (
                "blank-os",
                "WSL host",
                "10.2.3.6",
                "linux",
                Some(("203.0.113.9:4321", "")),
            ),
        ];
        for (index, (suffix, name, ip, stored_os, live)) in cases.into_iter().enumerate() {
            let id = format!("dev-list-devices-{suffix}");
            store
                .create_device(&Device {
                    name: name.into(),
                    registration_token_hash: format!("reg-list-devices-{suffix}"),
                    device_token_hash: format!("tok-list-devices-{suffix}"),
                    registered_ip: ip.into(),
                    client_version: "3.39.0".into(),
                    client_os: stored_os.into(),
                    ..omts_storage::test_support::device(&id, "test-admin", now)
                })
                .await
                .unwrap();
            let _rx = live.map(|(addr, os)| {
                server
                    .state
                    .hub
                    .register_client(&id, "browser-key", addr, "3.39.0", os)
            });
            let response = api_get(&server, "/api/v1/devices", &cookie).await;
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            let body: serde_json::Value = response.json().await.unwrap();
            let devices = body["devices"].as_array().unwrap();
            assert_eq!(devices.len(), index + 1);
            let item = devices.iter().find(|item| item["id"] == id).unwrap();
            assert_eq!(item["name"], name);
            assert_eq!(item["registered_ip"], ip);
            assert_eq!(
                item["client_os"],
                if suffix == "os" { "windows" } else { "linux" }
            );
            assert_eq!(item["connected"], live.is_some());
            assert_eq!(
                item.get("remote_addr"),
                Some(&serde_json::json!(live.map(|(addr, _)| addr)))
            );
            assert_eq!(item["catalog_on_device"], false);
            assert!(item.get("device_token_hash").is_none());
            assert!(item.get("registration_token_hash").is_none());
        }

        store
            .handoff_device_catalog("test-admin", "dev-list-devices-remote", "")
            .await
            .unwrap();
        store
            .register_node(2, "peer", ":7445", omt_common::version::PROJECT)
            .await
            .unwrap();
        store
            .claim_device_connection_with_relay(
                "dev-list-devices-remote",
                2,
                "203.0.113.20",
                "3.40.0",
                "macos",
                true,
            )
            .await
            .unwrap();
        store
            .claim_device_connection("dev-list-devices-os", 2, "", "3.40.0", "")
            .await
            .unwrap();
        let response = api_get(&server, "/api/v1/devices?connected=1", &cookie).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        let devices = body["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 3);
        let find = |id: &str| devices.iter().find(|item| item["id"] == id).unwrap();
        let relay = find("dev-list-devices-remote");
        assert_eq!(relay["catalog_on_device"], true);
        assert_eq!(relay["client_os"], "macos");
        assert_eq!(relay["client_version"], "3.40.0");
        assert_eq!(relay["remote_addr"], "203.0.113.20");
        assert_eq!(relay["relay_node_id"], 2);
        assert!(relay["relay_policy_flags"].is_number());
        let legacy = find("dev-list-devices-os");
        assert_eq!(legacy["client_os"], "");
        assert_eq!(legacy["client_version"], "3.40.0");
        assert_eq!(legacy["remote_addr"], "203.0.113.9:4321");
        assert!(legacy.get("relay_node_id").is_none());
        assert!(legacy.get("relay_policy_flags").is_none());
        assert_eq!(find("dev-list-devices-blank-os")["client_os"], "linux");
    }
}

async fn revoke_device_impl(
    state: &Arc<AppState>,
    auth_user: &AuthUser,
    id: &str,
    admin: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device id required"})),
        );
    }

    let result = if admin {
        state.store.admin_revoke_device(id).await
    } else {
        state.store.revoke_device(&auth_user.user_id, id).await
    };
    if result.is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to revoke device"})),
        );
    }

    state.hub.disconnect_client(id);
    state.derp_hub.revoke_device_nodes(id);

    if let Ok(n) = state.store.mark_device_sessions_exited(id).await {
        if n > 0 {
            tracing::info!("revoke device {}: marked {} sessions as exited", id, n);
        }
    }

    if let Err(e) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: id.to_string(),
            action: "device_revoked".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: String::new(),
            created_at: Utc::now(),
        })
        .await
    {
        tracing::warn!(device_id = %id, error = %e, "device revocation audit failed");
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "revoked"})),
    )
}

/// `PUT /api/v1/user/devices/{id}/revoke` — owner-scoped (JWT-only route).
/// The caller's `user_id` is enforced at the storage layer; a foreign device
/// id silently matches no row. Whether the caller may reach this handler is
/// decided by the route's middleware, not by re-reading `auth_user.role`.
pub async fn handle_user_revoke_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    revoke_device_impl(&state, &auth_user, &id, false).await
}

/// `PUT /api/v1/admin/devices/{id}/revoke` — admin-scoped (any device),
/// gated by `admin_guard_middleware`.
pub async fn handle_admin_revoke_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    revoke_device_impl(&state, &auth_user, &id, true).await
}

async fn resume_device_impl(
    state: &Arc<AppState>,
    auth_user: &AuthUser,
    id: &str,
    admin: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device id required"})),
        );
    }
    let result = if admin {
        state.store.admin_resume_device(id).await
    } else {
        state.store.resume_device(&auth_user.user_id, id).await
    };
    if result.is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to resume device"})),
        );
    }
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: id.to_string(),
            action: "device_resumed".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: String::new(),
            created_at: Utc::now(),
        })
        .await;
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "resumed"})),
    )
}

/// `PUT /api/v1/user/devices/{id}/resume` — owner-scoped (JWT-only route).
pub async fn handle_user_resume_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    resume_device_impl(&state, &auth_user, &id, false).await
}

/// `PUT /api/v1/admin/devices/{id}/resume` — admin-scoped, admin-guarded.
pub async fn handle_admin_resume_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    resume_device_impl(&state, &auth_user, &id, true).await
}

async fn delete_device_impl(
    state: &Arc<AppState>,
    auth_user: &AuthUser,
    id: &str,
    admin: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device id required"})),
        );
    }

    let result = if admin {
        state.store.admin_delete_device(id).await
    } else {
        state.store.delete_device(&auth_user.user_id, id).await
    };
    if result.is_err() {
        // Scoped `delete_device` returns NotFound for a foreign device id.
        // Return before any side effect so a non-owner cannot kick another
        // user's device offline or mark its sessions exited. Mirrors
        // `revoke_device_impl`, which already gates teardown on success.
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to delete device"})),
        );
    }

    state.hub.disconnect_client(id);
    state.derp_hub.revoke_device_nodes(id);
    if let Ok(n) = state.store.mark_device_sessions_exited(id).await {
        if n > 0 {
            tracing::info!("delete device {}: marked {} sessions as exited", id, n);
        }
    }

    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: id.to_string(),
            action: "device_deleted".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: String::new(),
            created_at: Utc::now(),
        })
        .await;
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "deleted"})),
    )
}

/// `DELETE /api/v1/user/devices/{id}` — owner-scoped (JWT-only route).
pub async fn handle_user_delete_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    delete_device_impl(&state, &auth_user, &id, false).await
}

/// `DELETE /api/v1/admin/devices/{id}` — admin-scoped (any device),
/// gated by `admin_guard_middleware`.
pub async fn handle_admin_delete_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    delete_device_impl(&state, &auth_user, &id, true).await
}

#[derive(Deserialize)]
pub struct CreateSetupTokenRequest {}

#[derive(Serialize)]
struct SetupTokenResponse {
    setup_token: String,
    setup_id: String,
    expires_at: chrono::DateTime<Utc>,
}

#[derive(Serialize)]
struct SetupStatusResponse {
    state: String,
    device_id: Option<String>,
    device_name: Option<String>,
    expires_at: chrono::DateTime<Utc>,
}

/// POST /api/v1/devices/setup-token (JWT auth)
///
/// Creates a short-lived setup token. Browser authorization material must stay
/// in the static webui-generated install command, not in omts storage or
/// exchange responses.
pub async fn handle_create_setup_token(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(_req): Json<CreateSetupTokenRequest>,
) -> impl IntoResponse {
    let token = generate_token();
    let setup_id = generate_setup_id();
    let token_hash = auth::hash_token(&token);
    let now = Utc::now();
    let expires_at = now + chrono::Duration::hours(1);

    if let Err(e) = state
        .store
        .create_setup_token(&token_hash, &auth_user.user_id, &expires_at)
        .await
    {
        tracing::warn!("handle_create_setup_token: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to create setup token"})),
        );
    }

    if let Err(e) = state
        .store
        .create_setup_session(&setup_id, &token_hash, &auth_user.user_id, &expires_at)
        .await
    {
        let _ = state.store.delete_setup_token(&token_hash).await;
        tracing::warn!(
            "handle_create_setup_token: failed to create setup session: {}",
            e
        );
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to create setup token"})),
        );
    }

    (
        StatusCode::OK,
        Json(
            serde_json::to_value(SetupTokenResponse {
                setup_token: token,
                setup_id,
                expires_at,
            })
            .expect("serialize setup token response"),
        ),
    )
}

/// GET /api/v1/devices/setup-token/{token} (public, no auth)
/// Returns a one-time reg_token for device registration.
pub async fn handle_get_setup_token(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> impl IntoResponse {
    let token_hash = auth::hash_token(&token);
    match state.store.consume_setup_token(&token_hash).await {
        Ok((user_id, expires_at)) => {
            if expires_at < Utc::now() {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": "setup token expired"})),
                );
            }

            // Create a one-time registration token so the install script can auto-register
            let reg_token = generate_token();
            let reg_token_hash = auth::hash_token(&reg_token);
            if let Err(e) = state
                .store
                .create_registration_token(&reg_token_hash, &user_id, &expires_at)
                .await
            {
                restore_setup_token_after_exchange_failure(
                    state.as_ref(),
                    &token_hash,
                    &user_id,
                    &expires_at,
                )
                .await;
                tracing::warn!("handle_get_setup_token: failed to create reg token: {}", e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to create registration token"})),
                );
            }

            let mark_setup_session_consumed =
                match maybe_fail_exchange_setup_bookkeeping_for_test(&token_hash) {
                    Ok(()) => {
                        state
                            .store
                            .mark_setup_session_consumed(&token_hash, &reg_token_hash, &Utc::now())
                            .await
                    }
                    Err(e) => Err(e),
                };

            if let Err(e) = mark_setup_session_consumed {
                let _ = state.store.delete_registration_token(&reg_token_hash).await;
                restore_setup_token_after_exchange_failure(
                    state.as_ref(),
                    &token_hash,
                    &user_id,
                    &expires_at,
                )
                .await;
                tracing::warn!(
                    "handle_get_setup_token: failed to mark setup session consumed: {}",
                    e
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to create registration token"})),
                );
            }

            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "reg_token": reg_token,
                })),
            )
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "invalid or expired setup token"})),
        ),
    }
}

pub async fn handle_get_setup_status(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(setup_id): Path<String>,
) -> impl IntoResponse {
    let now = Utc::now();
    // This GET intentionally advances setup-session bookkeeping: expiring stale
    // rows and lazily promoting owner-scoped sessions to online are both
    // idempotent state transitions, so polling stays safe.
    match state
        .store
        .expire_setup_session_if_pending(&setup_id, &auth_user.user_id, &now)
        .await
    {
        Ok(_) => {}
        Err(omts_storage::StorageError::NotFound) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "setup session not found"})),
            );
        }
        Err(e) => {
            tracing::warn!("handle_get_setup_status: failed to expire session: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to load setup status"})),
            );
        }
    }

    let mut session = match state
        .store
        .get_setup_session(&setup_id, &auth_user.user_id)
        .await
    {
        Ok(session) => session,
        Err(omts_storage::StorageError::NotFound) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "setup session not found"})),
            );
        }
        Err(e) => {
            tracing::warn!("handle_get_setup_status: failed to load session: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to load setup status"})),
            );
        }
    };

    if session.state == "registered"
        && !session.device_id.is_empty()
        && state.device_online(&session.device_id).await
    {
        match state
            .store
            .mark_setup_session_online(&setup_id, &auth_user.user_id, &now)
            .await
        {
            Ok(_) => {}
            Err(omts_storage::StorageError::NotFound) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "setup session not found"})),
                );
            }
            Err(e) => {
                tracing::warn!(
                    "handle_get_setup_status: failed to mark session online: {}",
                    e
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to load setup status"})),
                );
            }
        }

        session = match state
            .store
            .get_setup_session(&setup_id, &auth_user.user_id)
            .await
        {
            Ok(session) => session,
            Err(omts_storage::StorageError::NotFound) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "setup session not found"})),
                );
            }
            Err(e) => {
                tracing::warn!(
                    "handle_get_setup_status: failed to reload promoted session: {}",
                    e
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to load setup status"})),
                );
            }
        };
    }

    (
        StatusCode::OK,
        Json(
            serde_json::to_value(SetupStatusResponse {
                state: session.state,
                device_id: if session.device_id.is_empty() {
                    None
                } else {
                    Some(session.device_id)
                },
                device_name: if session.device_name.is_empty() {
                    None
                } else {
                    Some(session.device_name)
                },
                expires_at: session.expires_at,
            })
            .expect("serialize setup status response"),
        ),
    )
}

/// Apply a verified fingerprint change for an existing device. Spec item
/// #11 (2026-04-23) removed the rotation-bypass branch; TOFU is now strict.
/// The caller guarantees rate limits + user consent were satisfied.
pub async fn apply_fp_change_strict(
    state: Arc<AppState>,
    user_id: &str,
    device_id: &str,
    new_fp: &str,
) -> Result<(), omts_storage::StorageError> {
    state
        .store
        .update_device_pubkey_fp(user_id, device_id, new_fp)
        .await
}

/// POST /api/v1/devices/self/apply-fp
///
/// Device-authenticated fingerprint rotation (§6.8 rev-2, challenge-response
/// completion). The device submits its new pubkey fingerprint after the
/// browser-driven TOFU ceremony succeeds; the SQLite rate-limit trigger is
/// the authoritative gate, and the in-memory bypass cache guarantees one
/// admin-issued bypass ⇒ exactly one successful rotation.
///
/// Body: `{ "new_fp": "sha256:BASE64_32B" }`
#[derive(Deserialize)]
pub struct ApplyFpRequest {
    pub new_fp: String,
}

pub async fn handle_apply_fp_change(
    State(state): State<Arc<AppState>>,
    Extension(auth_device): Extension<AuthDevice>,
    Json(req): Json<ApplyFpRequest>,
) -> impl IntoResponse {
    let new_fp = req.new_fp.trim();
    if new_fp.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "new_fp is required"})),
        );
    }

    match apply_fp_change_strict(
        state.clone(),
        &auth_device.user_id,
        &auth_device.device_id,
        new_fp,
    )
    .await
    {
        Ok(()) => {
            let _ = state
                .store
                .insert_audit(&AuditEntry {
                    id: 0,
                    user_id: auth_device.user_id.clone(),
                    device_id: auth_device.device_id.clone(),
                    action: "device_fp_rotated".to_string(),
                    source_ip: String::new(),
                    token_prefix: String::new(),
                    details: format!("new_fp_prefix={}", &new_fp[..new_fp.len().min(16)]),
                    created_at: Utc::now(),
                })
                .await;
            (StatusCode::OK, Json(serde_json::json!({"status": "ok"})))
        }
        Err(e) => {
            let msg = e.to_string();
            tracing::warn!(
                "apply_fp_change_strict rejected: user={} device={} err={}",
                auth_device.user_id,
                auth_device.device_id,
                msg
            );
            // Rate-limit rejections map to 429 so clients can distinguish them
            // from generic 500s and surface the right recovery hint to the
            // user (reinstall as a new device if rotation is blocked).
            let lower = msg.to_lowercase();
            let is_rate_limited = lower.contains("ratelimited")
                || lower.contains("rate_limit")
                || lower.contains("rate limited");
            let code = if is_rate_limited {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (
                code,
                Json(serde_json::json!({"error": crate::output_safety::safe_json_text(&msg)})),
            )
        }
    }
}

/// POST /api/v1/devices/self/trust-event
///
/// Browser-initiated audit breadcrumb for TOFU trust decisions
/// (bootstrap / skip / rotation / upgrade_to_verified). JWT-auth, self-service:
/// the authenticated user reports an event against one of their own known
/// devices. Client-side known_hosts remains the source of truth; this endpoint
/// is a best-effort audit channel so server-side operators can detect e.g.
/// mass skip-verification events.
///
/// Body: `{ device_id, event, fingerprint, client_ts }`
///   - `event`: one of "bootstrap" | "skipped" | "rotation" | "upgrade_to_verified"
///   - `fingerprint`: `ed25519:` + 64-hex (fail-closed on any other shape)
///   - `client_ts`: ISO-8601; stored verbatim in metadata (the audit row's own
///     `created_at` is always server-authoritative).
///
/// Rate limit: consumes one token from the shared `write_limit` bucket keyed
/// `trust-event:<user_id>` — 60/min/user at default settings (see main.rs).
/// Response: 200 `{"ok":true}` — we deliberately do NOT leak the internal
/// audit_log id or any server-side timing metadata.
#[derive(Deserialize)]
pub struct TrustEventRequest {
    pub device_id: String,
    pub event: String,
    pub fingerprint: String,
    #[serde(default)]
    pub client_ts: String,
}

/// Validate the trust-event fingerprint shape: `ed25519:` prefix + exactly 64
/// hex chars (lowercase or uppercase). Returns `true` when well-formed.
fn is_valid_trust_fingerprint(fp: &str) -> bool {
    fp.split_once(':').is_some_and(|(algorithm, digest)| {
        matches!(algorithm, "ed25519" | "ecdsa-p384-sha384")
            && digest.len() == 64
            && digest.bytes().all(|c| c.is_ascii_hexdigit())
    })
}

pub async fn handle_trust_event(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<TrustEventRequest>,
) -> impl IntoResponse {
    // Rate limit per user (10/min target; write_limit is 60/min by default
    // but the bucket is per-key so this limits trust-event volume in
    // isolation from other write endpoints).
    let rl_key = format!("trust-event:{}", auth_user.user_id);
    if !state.write_limit.allow(&rl_key) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate limit exceeded"})),
        );
    }

    // Schema validation — fail closed.
    let device_id = req.device_id.trim();
    if device_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device_id is required"})),
        );
    }

    let event = req.event.trim();
    let allowed = matches!(
        event,
        "bootstrap" | "skipped" | "rotation" | "upgrade_to_verified"
    );
    if !allowed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid event",
                "allowed": ["bootstrap", "skipped", "rotation", "upgrade_to_verified"],
            })),
        );
    }

    if !is_valid_trust_fingerprint(req.fingerprint.trim()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid terminal identity fingerprint"
            })),
        );
    }

    // Ownership check: the device must exist AND belong to the caller. Admins
    // can report on any device (same pattern as list_devices). Missing device
    // → 404 so a caller who cleared their browser cache cannot silently log
    // events against a deleted device id.
    let owns = if auth_user.role == "admin" {
        state
            .store
            .get_device_by_id_unscoped(device_id)
            .await
            .is_ok()
    } else {
        state
            .store
            .get_device_by_id(&auth_user.user_id, device_id)
            .await
            .is_ok()
    };
    if !owns {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "device not found"})),
        );
    }

    // Build the metadata JSON verbatim from the (already-validated) body so
    // an admin dashboard can replay the decision without a secondary lookup.
    let metadata = serde_json::json!({
        "event": event,
        "fingerprint": req.fingerprint.trim(),
        "client_ts": req.client_ts,
    });

    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: device_id.to_string(),
            action: "trust_event".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: metadata.to_string(),
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true})))
}

pub async fn handle_self_delete_device(
    State(state): State<Arc<AppState>>,
    Extension(auth_device): Extension<AuthDevice>,
) -> impl IntoResponse {
    state.hub.disconnect_client(&auth_device.device_id);
    state.derp_hub.revoke_device_nodes(&auth_device.device_id);
    if let Ok(n) = state
        .store
        .mark_device_sessions_exited(&auth_device.device_id)
        .await
    {
        if n > 0 {
            tracing::info!(
                "self-delete device {}: marked {} sessions as exited",
                auth_device.device_id,
                n
            );
        }
    }

    if state
        .store
        .delete_device(&auth_device.user_id, &auth_device.device_id)
        .await
        .is_err()
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to delete device"})),
        );
    }
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_device.user_id.clone(),
            device_id: auth_device.device_id.clone(),
            action: "device_self_deleted".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: String::new(),
            created_at: Utc::now(),
        })
        .await;
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "deleted"})),
    )
}

// Sprint 2 B4: signed device rename (POST /api/v1/user/devices/{id}/rename)

#[derive(Deserialize)]
pub struct SignedRenameRequest {
    pub name: Option<String>,
    /// #66 phase 6: base64-encoded `RenameIntentBody` produced by the
    /// browser via `_buildSignedRenameIntent` in e2e.js. omts decodes
    /// the bytes and embeds them in `DeviceRenameRequestBody.intent`
    /// without modification — omtc is the verifier. Absent or invalid
    /// b64 ⇒ omts forwards a legacy unsigned request, which omtc
    /// accepts during the grace window (with `deprecated_unsigned:
    /// true` in the ack so this very endpoint can audit it).
    #[serde(default)]
    pub intent_b64: Option<String>,
}

#[derive(Deserialize)]
pub struct AuthorizePubkeyHttpRequest {
    pub intent_b64: String,
}

const AUTHORIZE_PUBKEY_REQUIRED_PROTOCOL: &str = "3.25.0";
const AUTHORIZE_PUBKEY_REPLAY_TTL: Duration = Duration::from_secs(300);
const AUTHORIZE_PUBKEY_REPLAY_MAX: usize = 512;
#[cfg(not(test))]
const AUTHORIZE_PUBKEY_ACK_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const AUTHORIZE_PUBKEY_ACK_TIMEOUT: Duration = Duration::from_millis(100);

fn authorize_pubkey_rate_key(user_id: &str, device_id: &str) -> String {
    format!("{user_id}\0{device_id}")
}

fn authorize_pubkey_minute_limit() -> &'static crate::ratelimit::RateLimiter {
    static LIMIT: OnceLock<crate::ratelimit::RateLimiter> = OnceLock::new();
    LIMIT.get_or_init(|| {
        crate::ratelimit::RateLimiter::new("pubkey-authorize-min", 5, Duration::from_secs(60))
    })
}

fn authorize_pubkey_hour_limit() -> &'static crate::ratelimit::RateLimiter {
    static LIMIT: OnceLock<crate::ratelimit::RateLimiter> = OnceLock::new();
    LIMIT.get_or_init(|| {
        crate::ratelimit::RateLimiter::new("pubkey-authorize-hour", 20, Duration::from_secs(3600))
    })
}

fn authorize_pubkey_rate_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn authorize_pubkey_rate_allow(user_id: &str, device_id: &str) -> bool {
    let key = authorize_pubkey_rate_key(user_id, device_id);
    let _guard = authorize_pubkey_rate_lock().lock().unwrap();
    let minute = authorize_pubkey_minute_limit();
    let hour = authorize_pubkey_hour_limit();
    if !minute.check(&key) || !hour.check(&key) {
        return false;
    }
    minute.allow(&key) && hour.allow(&key)
}

#[cfg(test)]
fn set_authorize_pubkey_rate_for_test(user_id: &str, device_id: &str, tokens: i32) {
    let key = authorize_pubkey_rate_key(user_id, device_id);
    let _guard = authorize_pubkey_rate_lock().lock().unwrap();
    authorize_pubkey_minute_limit().set_bucket_for_test(&key, tokens);
    authorize_pubkey_hour_limit().set_bucket_for_test(&key, tokens);
}

fn authorize_pubkey_replay_map() -> &'static Mutex<std::collections::HashMap<String, Instant>> {
    static NONCES: OnceLock<Mutex<std::collections::HashMap<String, Instant>>> = OnceLock::new();
    NONCES.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn authorize_pubkey_signer_fingerprint(raw: &[u8]) -> String {
    use base64::Engine as _;
    use omt_common::identity_signature::IdentityPublicKey;
    use sha2::{Digest, Sha256};
    let Some(key) = IdentityPublicKey::from_intent_bytes(raw) else {
        return String::new();
    };
    let digest = Sha256::digest(key.openssh_blob());
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

fn authorize_pubkey_nonce_prefix(nonce: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(&nonce[..nonce.len().min(8)])
}

fn authorize_pubkey_mark_nonce_for_audit(initiator_fp: &str, nonce: &[u8]) -> bool {
    use base64::Engine as _;
    let nonce_key = base64::engine::general_purpose::STANDARD_NO_PAD.encode(nonce);
    let key = format!("{initiator_fp}\0{nonce_key}");
    let now = Instant::now();
    let mut seen = authorize_pubkey_replay_map().lock().unwrap();
    seen.retain(|_, marked_at| now.duration_since(*marked_at) <= AUTHORIZE_PUBKEY_REPLAY_TTL);
    if seen.contains_key(&key) {
        return false;
    }
    if seen.len() >= AUTHORIZE_PUBKEY_REPLAY_MAX {
        if let Some(oldest_key) = seen
            .iter()
            .min_by_key(|(_, marked_at)| **marked_at)
            .map(|(key, _)| key.clone())
        {
            seen.remove(&oldest_key);
        }
    }
    seen.insert(key, now);
    true
}

fn authorize_pubkey_target_fingerprint(target_pubkey: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};

    let canonical =
        match omt_common::authorize_pubkey_intent::canonicalize_authorize_pubkey(target_pubkey) {
            Ok(canonical) => canonical,
            Err(_) => return String::new(),
        };
    let Some(key_blob_b64) = canonical.split_whitespace().nth(1) else {
        return String::new();
    };
    let key_blob = match base64::engine::general_purpose::STANDARD.decode(key_blob_b64) {
        Ok(blob) => blob,
        Err(_) => return String::new(),
    };
    let digest = Sha256::digest(&key_blob);
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

fn is_authorize_pubkey_openssh_sha256_fingerprint(fp: &str) -> bool {
    let Some(body) = fp.strip_prefix("SHA256:") else {
        return false;
    };
    body.len() == 43
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

struct AuthorizePubkeyAudit<'a> {
    user_id: &'a str,
    device_id: &'a str,
    initiator_fp: &'a str,
    nonce: &'a [u8],
    target_fp: &'a str,
    already_present: bool,
    result: &'a str,
    error: &'a str,
    warning: &'a str,
    nonce_prefix: &'a str,
}

async fn insert_authorize_pubkey_audit(state: &AppState, audit: AuthorizePubkeyAudit<'_>) {
    if !authorize_pubkey_mark_nonce_for_audit(audit.initiator_fp, audit.nonce) {
        return;
    }

    let action = match audit.result {
        "authorized" | "already_present" => "device_pubkey_authorized",
        _ => "device_pubkey_authorize_rejected",
    };
    let entry = AuditEntry {
        id: 0,
        user_id: audit.user_id.to_string(),
        device_id: audit.device_id.to_string(),
        action: action.to_string(),
        source_ip: String::new(),
        token_prefix: String::new(),
        details: serde_json::json!({
            "target_fp": audit.target_fp,
            "initiator_fp": audit.initiator_fp,
            "already_present": audit.already_present,
            "result": audit.result,
            "error": audit.error,
            "warning": audit.warning,
            "nonce_prefix": audit.nonce_prefix,
        })
        .to_string(),
        created_at: Utc::now(),
    };
    if let Err(e) = state.store.insert_audit(&entry).await {
        tracing::warn!(
            user_id = %audit.user_id,
            device_id = %audit.device_id,
            result = %audit.result,
            error = %e,
            "failed to insert authorize-pubkey audit row"
        );
    }
}

fn authorize_pubkey_protocol_is_new_enough(device_protocol: &str) -> bool {
    use omt_common::metainfo::{compare_versions, VersionCompare};
    matches!(
        compare_versions(device_protocol, AUTHORIZE_PUBKEY_REQUIRED_PROTOCOL),
        VersionCompare::UpToDate(_) | VersionCompare::Ahead { .. }
    )
}

/// POST /api/v1/user/devices/{id}/authorize-pubkey
pub async fn handle_authorize_pubkey_signed(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(device_id): Path<String>,
    Json(req): Json<AuthorizePubkeyHttpRequest>,
) -> impl IntoResponse {
    use base64::Engine as _;
    use omt_common::proto::v3::{AuthorizePubkeyIntentBody, AuthorizePubkeyRequestBody};
    use prost::Message;

    if device_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device id required"})),
        )
            .into_response();
    }

    let device = if auth_user.role == "admin" {
        state.store.get_device_by_id_unscoped(&device_id).await
    } else {
        state
            .store
            .get_device_by_id(&auth_user.user_id, &device_id)
            .await
    };
    let device = match device {
        Ok(d) => d,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "device not found"})),
            )
                .into_response();
        }
    };

    if device.status != "active" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device not active"})),
        )
            .into_response();
    }

    if !authorize_pubkey_rate_allow(&auth_user.user_id, &device_id) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "rate_limited"})),
        )
            .into_response();
    }

    // Multi-node (#197 §2): the authorize round-trip needs the OWNING
    // node's transport — wrong node answers 421 (the local offline gate
    // below would otherwise read a peer-owned device as offline).
    if let Some(resp) = state.wrong_node_response(&device_id).await {
        return resp.into_response();
    }

    let Some(client_key) = state.hub.client_key_for_device(&device_id) else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device offline"})),
        )
            .into_response();
    };

    let device_protocol = state
        .hub
        .protocol_for_device(&device_id)
        .unwrap_or_default();
    if !authorize_pubkey_protocol_is_new_enough(&device_protocol) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "device_too_old",
                "required_protocol": AUTHORIZE_PUBKEY_REQUIRED_PROTOCOL,
                "device_protocol": device_protocol,
            })),
        )
            .into_response();
    }

    let intent_bytes = match base64::engine::general_purpose::STANDARD.decode(&req.intent_b64) {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "invalid intent_b64"})),
            )
                .into_response();
        }
    };
    let intent = match AuthorizePubkeyIntentBody::decode(intent_bytes.as_slice()) {
        Ok(intent) => intent,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "invalid intent"})),
            )
                .into_response();
        }
    };
    if intent.device_id != device_id {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "intent device mismatch"})),
        )
            .into_response();
    }

    let initiator_fp = authorize_pubkey_signer_fingerprint(&intent.user_pubkey);
    let nonce_prefix = authorize_pubkey_nonce_prefix(&intent.nonce);
    let target_fp = authorize_pubkey_target_fingerprint(&intent.target_pubkey);

    let request_id = state.hub.next_authorize_pubkey_request_id();
    let rx = state
        .hub
        .register_pending_authorize_pubkey(request_id, &device_id, &client_key);
    let body_pb = AuthorizePubkeyRequestBody {
        request_id,
        intent: Some(intent.clone()),
    };
    let body_bytes = body_pb.encode_to_vec();
    let hdr = omt_common::proto::Header {
        r#type: omt_common::proto::MsgType::TypeAuthorizePubkeyRequest as i32,
        ..Default::default()
    };
    let frame = match omt_common::proto::encode_frame(&hdr, &body_bytes) {
        Ok(frame) => frame,
        Err(e) => {
            state.hub.drop_pending_authorize_pubkey(request_id);
            let error = e.to_string();
            insert_authorize_pubkey_audit(
                &state,
                AuthorizePubkeyAudit {
                    user_id: &auth_user.user_id,
                    device_id: &device.id,
                    initiator_fp: &initiator_fp,
                    nonce: &intent.nonce,
                    target_fp: &target_fp,
                    already_present: false,
                    result: "encode_failed",
                    error: &error,
                    warning: "",
                    nonce_prefix: &nonce_prefix,
                },
            )
            .await;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": crate::output_safety::safe_json_text(&format!("encode failed: {}", e))
                })),
            )
                .into_response();
        }
    };
    if let Err(e) = state
        .hub
        .send_to_client_exact(&device_id, &client_key, frame)
    {
        state.hub.drop_pending_authorize_pubkey(request_id);
        insert_authorize_pubkey_audit(
            &state,
            AuthorizePubkeyAudit {
                user_id: &auth_user.user_id,
                device_id: &device.id,
                initiator_fp: &initiator_fp,
                nonce: &intent.nonce,
                target_fp: &target_fp,
                already_present: false,
                result: "relay_failed",
                error: &e,
                warning: "",
                nonce_prefix: &nonce_prefix,
            },
        )
        .await;
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device offline"})),
        )
            .into_response();
    }

    let ack = match tokio::time::timeout(AUTHORIZE_PUBKEY_ACK_TIMEOUT, rx).await {
        Ok(Ok(ack)) => ack,
        Ok(Err(_)) => {
            insert_authorize_pubkey_audit(
                &state,
                AuthorizePubkeyAudit {
                    user_id: &auth_user.user_id,
                    device_id: &device.id,
                    initiator_fp: &initiator_fp,
                    nonce: &intent.nonce,
                    target_fp: &target_fp,
                    already_present: false,
                    result: "ack_channel_closed",
                    error: "ack channel closed",
                    warning: "",
                    nonce_prefix: &nonce_prefix,
                },
            )
            .await;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "ack channel closed"})),
            )
                .into_response();
        }
        Err(_) => {
            state.hub.drop_pending_authorize_pubkey(request_id);
            insert_authorize_pubkey_audit(
                &state,
                AuthorizePubkeyAudit {
                    user_id: &auth_user.user_id,
                    device_id: &device.id,
                    initiator_fp: &initiator_fp,
                    nonce: &intent.nonce,
                    target_fp: &target_fp,
                    already_present: false,
                    result: "timeout",
                    error: "",
                    warning: "",
                    nonce_prefix: &nonce_prefix,
                },
            )
            .await;
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({"error": "omtc did not ack within 5s"})),
            )
                .into_response();
        }
    };

    let result = if ack.status == 0 && ack.already_present {
        "already_present"
    } else if ack.status == 0 {
        "authorized"
    } else {
        "rejected"
    };
    let ack_target_fp = if !target_fp.is_empty() {
        target_fp.as_str()
    } else if is_authorize_pubkey_openssh_sha256_fingerprint(&ack.fingerprint) {
        ack.fingerprint.as_str()
    } else {
        ""
    };
    insert_authorize_pubkey_audit(
        &state,
        AuthorizePubkeyAudit {
            user_id: &auth_user.user_id,
            device_id: &device.id,
            initiator_fp: &initiator_fp,
            nonce: &intent.nonce,
            target_fp: ack_target_fp,
            already_present: ack.already_present,
            result,
            error: &ack.error,
            warning: &ack.warning,
            nonce_prefix: &nonce_prefix,
        },
    )
    .await;

    if ack.status != 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": crate::output_safety::safe_json_text(&ack.error)})),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": if ack.already_present { "already_authorized" } else { "authorized" },
            "fingerprint": crate::output_safety::safe_json_text(&ack.fingerprint),
            "already_present": ack.already_present,
            "warning": crate::output_safety::safe_json_text(&ack.warning),
        })),
    )
        .into_response()
}

/// POST /api/v1/user/devices/{id}/rename
///
/// Triggers an omtc-signed rename: omts relays a `TypeDeviceRenameRequest`
/// over the device's WS, waits up to 5 s for a `TypeDeviceRenameAck`,
/// persists the signed entry via `handler_signed_meta::handle_put`, and
/// returns 200. Sprint 2 B4 / spec item #10.
///
/// Notes:
/// - The signer_fp match is a defensive filter, not cryptographic verification
///   (Ed25519 verification is delegated to browsers — see
///   `handler_signed_meta.rs:1-4`).
/// - Server is authoritative for `rev`: we look up the current rev and compute
///   `prior_rev` from it, so omtc can sign at `prior_rev + 1`.
pub async fn handle_device_rename_signed(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(device_id): Path<String>,
    Json(req): Json<SignedRenameRequest>,
) -> impl IntoResponse {
    use omt_common::proto::v3::{DeviceRenameRequestBody, MsgType};

    if device_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device id required"})),
        )
            .into_response();
    }
    let name = req.name.unwrap_or_default();
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name is required"})),
        )
            .into_response();
    }

    // Ownership check: user-scoped lookup fails closed (NotFound) when the
    // device isn't owned by auth_user. Admin bypass uses unscoped lookup.
    let device = if auth_user.role == "admin" {
        state.store.get_device_by_id_unscoped(&device_id).await
    } else {
        state
            .store
            .get_device_by_id(&auth_user.user_id, &device_id)
            .await
    };
    let device = match device {
        Ok(d) => d,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "device not found"})),
            )
                .into_response();
        }
    };

    // Fetch the device's registered pubkey fingerprint for the defensive
    // signer_fp check below. An empty string means the device never attested
    // — we still allow the rename (omtc will provide the fp in the ack), but
    // skip the defensive comparison in that case.
    let device_fp = state
        .store
        .get_device_pubkey_fp(&device_id)
        .await
        .unwrap_or_default();

    // Multi-node (#197 §2): the rename round-trip needs the OWNING node's
    // transport — wrong node answers 421 (the local offline gate below
    // would otherwise read a peer-owned device as offline).
    if let Some(resp) = state.wrong_node_response(&device_id).await {
        return resp.into_response();
    }

    // Look up online omtc client_key. 409 if offline.
    let Some(client_key) = state.hub.client_key_for_device(&device_id) else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device offline — bring it online to rename"})),
        )
            .into_response();
    };

    // Server is authoritative for `rev`. Look up the current (device, <id>, name)
    // entry — absent means rev=0, so omtc will sign at rev=1.
    let prior_rev = state
        .store
        .signed_meta_get("device", &device_id, "name")
        .await
        .ok()
        .flatten()
        .map(|row| row.rev)
        .unwrap_or(0);

    // Register waiter BEFORE sending the frame to avoid a race where the ack
    // comes back before we manage to park the sender.
    let request_id = state.hub.next_rename_request_id();
    let rx = state
        .hub
        .register_pending_rename(request_id, &device_id, &client_key);

    // #66 phase 6: decode the browser-supplied RenameIntentBody, if any.
    // Decode failures fall through to the legacy unsigned path with a
    // warn log — omts is just the relay; omtc is the verifier.
    let intent: Option<omt_common::proto::v3::RenameIntentBody> = if let Some(b64) =
        req.intent_b64.as_deref()
    {
        use base64::Engine;
        match base64::engine::general_purpose::STANDARD.decode(b64) {
            Ok(bytes) => {
                use prost::Message;
                match omt_common::proto::v3::RenameIntentBody::decode(&*bytes) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        tracing::warn!(
                            "rename: client supplied intent_b64 that failed to decode: {} — falling back to unsigned",
                            e
                        );
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    "rename: client supplied intent_b64 that failed base64 decode: {} — falling back to unsigned",
                    e
                );
                None
            }
        }
    } else {
        None
    };

    // Encode + send request.
    let body_pb = DeviceRenameRequestBody {
        request_id,
        new_name: trimmed_name.clone(),
        prior_rev,
        intent,
    };
    let body_bytes = prost::Message::encode_to_vec(&body_pb);
    let hdr = omt_common::proto::Header {
        r#type: MsgType::TypeDeviceRenameRequest as i32,
        ..Default::default()
    };
    let frame = match omt_common::proto::encode_frame(&hdr, &body_bytes) {
        Ok(f) => f,
        Err(e) => {
            state.hub.drop_pending_rename(request_id);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": crate::output_safety::safe_json_text(&format!("encode failed: {}", e))
                })),
            )
                .into_response();
        }
    };
    if state
        .hub
        .send_to_client(&device_id, &client_key, frame)
        .is_err()
    {
        state.hub.drop_pending_rename(request_id);
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device offline"})),
        )
            .into_response();
    }

    let ack = match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
        Ok(Ok(a)) => a,
        Ok(Err(_)) => {
            // Channel closed unexpectedly (sender dropped before sending).
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "ack channel closed"})),
            )
                .into_response();
        }
        Err(_) => {
            // Timeout — drop any residual waiter.
            state.hub.drop_pending_rename(request_id);
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({"error": "omtc did not ack within 5s"})),
            )
                .into_response();
        }
    };

    if ack.status != 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": crate::output_safety::safe_json_text(&ack.error)})),
        )
            .into_response();
    }

    let Some(entry) = ack.entry else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "ack missing entry"})),
        )
            .into_response();
    };

    // Defensive sanity check: signer_fp must match the device's registered
    // pubkey. Not cryptographic — Ed25519 verification is a browser
    // responsibility per handler_signed_meta.rs:1-4. Skip the check when the
    // device has no registered fp yet (pre-attestation window).
    if !device_fp.is_empty() && entry.signer_fp != device_fp {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "signer_fp mismatch"})),
        )
            .into_response();
    }

    if entry.scope != "device" || entry.scope_id != device_id || entry.field != "name" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "ack entry target mismatch",
            })),
        )
            .into_response();
    }

    let value_str = match std::str::from_utf8(&entry.value) {
        Ok(v) if v == trimmed_name => v.to_string(),
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "ack entry value mismatch"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "ack entry value is not utf-8"})),
            )
                .into_response();
        }
    };

    // Persist via existing signed_meta pipeline (rev monotonicity enforced).
    let put_body = omt_common::proto::v3::SignedMetaPutBody {
        entries: vec![entry.clone()],
    };
    let put_ack = crate::handler_signed_meta::handle_put(&state.store, &put_body).await;
    if !put_ack.rejected.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": crate::output_safety::safe_json_text(&format!(
                    "signed_meta rejected: {:?}",
                    put_ack.rejected
                )),
            })),
        )
            .into_response();
    }

    if let Err(e) = state
        .store
        .update_device_name(&device.user_id, &device_id, &value_str)
        .await
    {
        tracing::warn!(
            "handle_device_rename_signed: device name projection failed: {}",
            e
        );
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to update device name"})),
        )
            .into_response();
    }

    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: device.user_id.clone(),
            device_id: device_id.clone(),
            action: "device_renamed_signed".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: serde_json::json!({
                "old_name": &device.name,
                "new_name": &value_str,
                "rev": entry.rev,
                "signer_fp": &entry.signer_fp,
            })
            .to_string(),
            created_at: Utc::now(),
        })
        .await;

    if !put_ack.stored.is_empty() {
        let bcast = omt_common::proto::v3::SignedMetaPutBody {
            entries: put_ack.stored.clone(),
        };
        let bcast_body = prost::Message::encode_to_vec(&bcast);
        let bcast_hdr = omt_common::proto::Header {
            r#type: MsgType::TypeSignedMetaPut as i32,
            ..Default::default()
        };
        if let Ok(bcast_frame) = omt_common::proto::encode_frame(&bcast_hdr, &bcast_body) {
            state
                .hub
                .broadcast_to_browsers_for_user(&device.user_id, bcast_frame);
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "renamed",
            "entry": {
                "rev": entry.rev,
                "value": value_str,
            }
        })),
    )
        .into_response()
}

#[cfg(test)]
mod signed_rename_projection_tests {
    use super::*;
    use crate::test_utils::{test_cookie, test_server};
    use crate::ws_relay::OutFrame;
    use ed25519_dalek::SigningKey;
    use omt_common::proto::{decode_frame, v3::DeviceRenameRequestBody};
    use prost::Message;

    async fn seed_device(state: &AppState, device_id: &str) {
        let now = Utc::now();
        let device = omt_common::models::Device {
            name: "old-name".to_string(),
            device_token_hash: format!("hash-{device_id}"),
            registered_ip: "127.0.0.1".to_string(),
            client_version: "test".to_string(),
            ..omts_storage::test_support::device(device_id, "test-admin", now)
        };
        state
            .store
            .create_device(&device)
            .await
            .expect("create device");
    }

    #[tokio::test]
    async fn signed_device_rename_updates_visible_device_name_from_omtc_ack() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-rename-projection";
        seed_device(&server.state, device_id).await;
        let mut client_rx =
            server
                .state
                .hub
                .register_client(device_id, "key-1", "127.0.0.1", "test", "linux");

        let url = format!("{}/api/v1/user/devices/{device_id}/rename", server.url());
        let body = serde_json::json!({"name": " signed-name "});
        let post = tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("cookie", cookie)
                .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                .json(&body)
                .send()
                .await
                .expect("POST rename")
        });

        let request_frame = match client_rx.recv().await.expect("rename request frame") {
            OutFrame::Binary(frame) => frame,
            other => panic!("expected binary rename request, got {other:?}"),
        };
        let (_header, body) = decode_frame(&request_frame).expect("decode rename request frame");
        let req = DeviceRenameRequestBody::decode(body).expect("decode rename request body");
        assert_eq!(req.new_name, "signed-name");

        let sk = SigningKey::from_bytes(&[7; 32]);
        // Phase 3 (#66): empty trusted_users + grace mode mirrors the omtc
        // runtime path — this test predates intent and exercises the legacy
        // unsigned flow which still works during the grace window.
        let trusted = omtc_lib::trusted_users::TrustedUserPubkeys::new();
        let ack = omtc_lib::device_rename::handle_device_rename_request(
            &req,
            device_id,
            &sk,
            "SHA256:test",
            Utc::now().timestamp_millis(),
            &trusted,
            &omtc_lib::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert!(server
            .state
            .hub
            .resolve_pending_rename(device_id, "key-1", req.request_id, ack));

        let resp = post.await.expect("post task");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let visible = server
            .state
            .store
            .get_device_by_id_unscoped(device_id)
            .await
            .expect("device after rename");
        assert_eq!(visible.name, "signed-name");

        let signed = server
            .state
            .store
            .signed_meta_get("device", device_id, "name")
            .await
            .expect("signed meta query")
            .expect("signed meta row");
        assert_eq!(signed.value, b"signed-name");

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let rename_audit = audits
            .iter()
            .find(|row| row.action == "device_renamed_signed")
            .expect("signed rename audit row");
        assert_eq!(rename_audit.user_id, "test-admin");
        assert!(rename_audit
            .details
            .contains("\"new_name\":\"signed-name\""));
    }
}

#[cfg(test)]
mod authorize_pubkey_handler_tests {
    use super::*;
    use crate::test_utils::{test_cookie, test_server};
    use crate::ws_relay::OutFrame;
    use chrono::Utc;
    use omt_common::models::Device;
    use omt_common::proto::{
        decode_frame,
        v3::{AuthorizePubkeyAckBody, AuthorizePubkeyIntentBody, AuthorizePubkeyRequestBody},
    };
    use prost::Message;

    const TARGET_PUBKEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    async fn seed_authorize_pubkey_device(state: &AppState, device_id: &str) {
        let now = Utc::now();
        state
            .store
            .create_device(&Device {
                name: "authorize-pubkey-test".to_string(),
                device_token_hash: format!("hash-{device_id}"),
                registered_ip: "127.0.0.1".to_string(),
                client_version: "test".to_string(),
                ..omts_storage::test_support::device(device_id, "test-admin", now)
            })
            .await
            .expect("create device");
    }

    fn intent_b64(device_id: &str, nonce_byte: u8) -> String {
        intent_b64_with_user_pubkey(device_id, nonce_byte, vec![2; 32])
    }

    fn intent_b64_with_user_pubkey(
        device_id: &str,
        nonce_byte: u8,
        user_pubkey: Vec<u8>,
    ) -> String {
        use base64::Engine as _;
        let intent = AuthorizePubkeyIntentBody {
            device_id: device_id.to_string(),
            target_pubkey: TARGET_PUBKEY.to_string(),
            nonce: vec![nonce_byte; 16],
            issued_at: 1_778_140_633,
            user_pubkey,
            signature: vec![3; 64],
        };
        base64::engine::general_purpose::STANDARD.encode(intent.encode_to_vec())
    }

    #[test]
    fn authorize_pubkey_raw_ed25519_fingerprint_uses_openssh_wire_blob() {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};

        let raw = ed25519_dalek::SigningKey::from_bytes(&[2; 32])
            .verifying_key()
            .to_bytes();
        let mut wire = Vec::new();
        wire.extend_from_slice(&11_u32.to_be_bytes());
        wire.extend_from_slice(b"ssh-ed25519");
        wire.extend_from_slice(&32_u32.to_be_bytes());
        wire.extend_from_slice(&raw);

        let wire_fp = format!(
            "SHA256:{}",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&wire))
        );
        let raw_fp = format!(
            "SHA256:{}",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(raw))
        );

        let actual = authorize_pubkey_signer_fingerprint(&raw);
        assert_eq!(actual, wire_fp);
        assert_ne!(actual, raw_fp);
    }

    #[tokio::test]
    async fn authorize_pubkey_relays_to_online_new_enough_omtc_and_audits() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 1) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let post = tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("cookie", cookie)
                .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                .json(&body)
                .send()
                .await
                .expect("POST authorize-pubkey")
        });

        let frame = match omtc_rx
            .recv()
            .await
            .expect("authorize-pubkey request frame")
        {
            OutFrame::Binary(frame) => frame,
            other => panic!("expected binary authorize request, got {other:?}"),
        };
        let (hdr, body) = decode_frame(&frame).expect("decode authorize-pubkey request frame");
        assert_eq!(
            hdr.r#type,
            omt_common::proto::MsgType::TypeAuthorizePubkeyRequest as i32
        );
        let req = AuthorizePubkeyRequestBody::decode(body).expect("decode request body");
        assert_eq!(req.request_id, 1);
        assert_eq!(req.intent.as_ref().unwrap().device_id, device_id);

        let ack = AuthorizePubkeyAckBody {
            request_id: req.request_id,
            status: 0,
            error: String::new(),
            already_present: false,
            fingerprint: "SHA256:target".to_string(),
            warning: String::new(),
        };
        assert!(server.state.hub.resolve_pending_authorize_pubkey(
            device_id,
            "key-1",
            req.request_id,
            ack
        ));

        let resp = post.await.expect("post task");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.expect("response json");
        assert_eq!(body["status"], "authorized");
        assert_eq!(body["fingerprint"], "SHA256:target");

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let audit = audits
            .iter()
            .find(|row| row.action == "device_pubkey_authorized")
            .expect("authorize-pubkey audit row");
        let details: serde_json::Value =
            serde_json::from_str(&audit.details).expect("audit details json");
        assert_eq!(
            details["target_fp"],
            authorize_pubkey_target_fingerprint(TARGET_PUBKEY)
        );
        assert!(audit.details.contains("\"already_present\":false"));
    }

    #[tokio::test]
    async fn authorize_pubkey_audit_ignores_malicious_ack_fingerprint_when_target_fp_exists() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-malicious-ack-fp";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 8) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let post = tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("cookie", cookie)
                .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                .json(&body)
                .send()
                .await
                .expect("POST authorize-pubkey")
        });

        let frame = match omtc_rx
            .recv()
            .await
            .expect("authorize-pubkey request frame")
        {
            OutFrame::Binary(frame) => frame,
            other => panic!("expected binary authorize request, got {other:?}"),
        };
        let (_hdr, body) = decode_frame(&frame).expect("decode authorize-pubkey request frame");
        let req = AuthorizePubkeyRequestBody::decode(body).expect("decode request body");
        let malicious_fp = TARGET_PUBKEY.to_string();
        let ack = AuthorizePubkeyAckBody {
            request_id: req.request_id,
            status: 0,
            error: String::new(),
            already_present: false,
            fingerprint: malicious_fp.clone(),
            warning: String::new(),
        };
        assert!(server.state.hub.resolve_pending_authorize_pubkey(
            device_id,
            "key-1",
            req.request_id,
            ack
        ));

        let resp = post.await.expect("post task");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.expect("response json");
        assert_eq!(body["fingerprint"], malicious_fp);

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let audit = audits
            .iter()
            .find(|row| row.action == "device_pubkey_authorized")
            .expect("authorize-pubkey audit row");
        let details: serde_json::Value =
            serde_json::from_str(&audit.details).expect("audit details json");
        assert_eq!(
            details["target_fp"],
            authorize_pubkey_target_fingerprint(TARGET_PUBKEY)
        );
        assert!(!audit.details.contains(&malicious_fp));
        assert!(!audit.details.contains(TARGET_PUBKEY));
    }

    #[tokio::test]
    async fn authorize_pubkey_rejects_old_omtc_protocol_without_timeout() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-old-protocol";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.24.0",
        );

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 2) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let resp = reqwest::Client::new()
            .post(url)
            .header("cookie", cookie)
            .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
            .json(&body)
            .send()
            .await
            .expect("POST authorize-pubkey");

        assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = resp.json().await.expect("response json");
        assert_eq!(body["error"], "device_too_old");
        assert_eq!(
            body["required_protocol"],
            AUTHORIZE_PUBKEY_REQUIRED_PROTOCOL
        );
        assert_eq!(body["device_protocol"], "3.24.0");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), omtc_rx.recv())
                .await
                .is_err(),
            "old protocol must not receive authorize-pubkey frame"
        );
    }

    #[tokio::test]
    async fn authorize_pubkey_rate_limits_per_user_device() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-rate";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        set_authorize_pubkey_rate_for_test("test-admin", device_id, i32::MIN / 2);

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 3) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let resp = reqwest::Client::new()
            .post(url)
            .header("cookie", cookie)
            .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
            .json(&body)
            .send()
            .await
            .expect("POST authorize-pubkey");

        assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
        let body: serde_json::Value = resp.json().await.expect("response json");
        assert_eq!(body["error"], "rate_limited");
    }

    #[tokio::test]
    async fn authorize_pubkey_replayed_nonce_writes_one_audit_row() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-replay";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );

        for _ in 0..2 {
            let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 4) });
            let url = format!(
                "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
                server.url()
            );
            let cookie = cookie.clone();
            let post = tokio::spawn(async move {
                reqwest::Client::new()
                    .post(url)
                    .header("cookie", cookie)
                    .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                    .json(&body)
                    .send()
                    .await
                    .expect("POST authorize-pubkey")
            });

            let frame = match omtc_rx
                .recv()
                .await
                .expect("authorize-pubkey request frame")
            {
                OutFrame::Binary(frame) => frame,
                other => panic!("expected binary authorize request, got {other:?}"),
            };
            let (_hdr, body) = decode_frame(&frame).expect("decode authorize-pubkey request frame");
            let req = AuthorizePubkeyRequestBody::decode(body).expect("decode request body");
            let ack = AuthorizePubkeyAckBody {
                request_id: req.request_id,
                status: 0,
                error: String::new(),
                already_present: false,
                fingerprint: "SHA256:target".to_string(),
                warning: String::new(),
            };
            assert!(server.state.hub.resolve_pending_authorize_pubkey(
                device_id,
                "key-1",
                req.request_id,
                ack
            ));

            let resp = post.await.expect("post task");
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
        }

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let count = audits
            .iter()
            .filter(|row| row.action == "device_pubkey_authorized")
            .count();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn authorize_pubkey_timeout_writes_rejected_audit_row() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-timeout-audit";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 6) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let post = tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("cookie", cookie)
                .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                .json(&body)
                .send()
                .await
                .expect("POST authorize-pubkey")
        });

        let _frame = omtc_rx
            .recv()
            .await
            .expect("authorize-pubkey request frame");
        let resp = post.await.expect("post task");
        assert_eq!(resp.status(), reqwest::StatusCode::GATEWAY_TIMEOUT);

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let rows: Vec<_> = audits
            .iter()
            .filter(|row| row.action == "device_pubkey_authorize_rejected")
            .collect();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].details.contains("\"result\":\"timeout\""));
    }

    #[tokio::test]
    async fn authorize_pubkey_relay_failure_writes_rejected_audit_row() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-relay-failed-audit";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (_omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );
        for _ in 0..64 {
            server
                .state
                .hub
                .send_to_client_exact(device_id, "key-1", vec![0])
                .expect("fill omtc channel");
        }

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 7) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let resp = reqwest::Client::new()
            .post(url)
            .header("cookie", cookie)
            .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
            .json(&body)
            .send()
            .await
            .expect("POST authorize-pubkey");

        assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let rows: Vec<_> = audits
            .iter()
            .filter(|row| row.action == "device_pubkey_authorize_rejected")
            .collect();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].details.contains("\"result\":\"relay_failed\""));
    }

    #[test]
    fn authorize_pubkey_replay_dedupes_by_initiator_fingerprint_and_nonce() {
        let nonce = [91; 16];
        assert!(authorize_pubkey_mark_nonce_for_audit(
            "SHA256:initiator-a",
            &nonce
        ));
        assert!(!authorize_pubkey_mark_nonce_for_audit(
            "SHA256:initiator-a",
            &nonce
        ));
        assert!(authorize_pubkey_mark_nonce_for_audit(
            "SHA256:initiator-b",
            &nonce
        ));
    }

    #[tokio::test]
    async fn authorize_pubkey_timeout_then_retry_same_nonce_writes_audit_row() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-authorize-pubkey-timeout-retry";
        seed_authorize_pubkey_device(&server.state, device_id).await;
        let (mut omtc_rx, _) = server.state.hub.register_client_with_protocol(
            device_id,
            "key-1",
            "127.0.0.1",
            "3.40.0",
            "linux",
            "3.25.0",
        );

        let body = serde_json::json!({ "intent_b64": intent_b64(device_id, 5) });
        let url = format!(
            "{}/api/v1/user/devices/{device_id}/authorize-pubkey",
            server.url()
        );
        let first_post = tokio::spawn({
            let cookie = cookie.clone();
            let body = body.clone();
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .post(url)
                    .header("cookie", cookie)
                    .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                    .json(&body)
                    .send()
                    .await
                    .expect("first POST authorize-pubkey")
            }
        });

        let _first_frame = omtc_rx
            .recv()
            .await
            .expect("first authorize-pubkey request frame");
        let first_resp = first_post.await.expect("first post task");
        assert_eq!(first_resp.status(), reqwest::StatusCode::GATEWAY_TIMEOUT);

        let second_post = tokio::spawn({
            let cookie = cookie.clone();
            let body = body.clone();
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .post(url)
                    .header("cookie", cookie)
                    .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                    .json(&body)
                    .send()
                    .await
                    .expect("second POST authorize-pubkey")
            }
        });

        let frame = match omtc_rx
            .recv()
            .await
            .expect("second authorize-pubkey request frame")
        {
            OutFrame::Binary(frame) => frame,
            other => panic!("expected binary authorize request, got {other:?}"),
        };
        let (_hdr, body) = decode_frame(&frame).expect("decode authorize-pubkey request frame");
        let req = AuthorizePubkeyRequestBody::decode(body).expect("decode request body");
        let ack = AuthorizePubkeyAckBody {
            request_id: req.request_id,
            status: 0,
            error: String::new(),
            already_present: false,
            fingerprint: "SHA256:target".to_string(),
            warning: String::new(),
        };
        assert!(server.state.hub.resolve_pending_authorize_pubkey(
            device_id,
            "key-1",
            req.request_id,
            ack
        ));

        let second_resp = second_post.await.expect("second post task");
        assert_eq!(second_resp.status(), reqwest::StatusCode::OK);

        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let count = audits
            .iter()
            .filter(|row| row.details.contains("\"nonce_prefix\":\"BQUFBQUFBQU\""))
            .count();
        assert_eq!(count, 1);
    }
}

#[cfg(test)]
mod signed_name_payload_tests {
    use super::*;
    use base64::Engine;
    use omts_storage::signed_meta::SignedMetaRow;

    #[tokio::test]
    async fn issue11_registration_token_and_session_creation_are_audited_without_credentials() {
        use crate::test_utils::{api_request, test_cookie, test_server};
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let response = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/devices/reg-token",
            &cookie,
            None,
        )
        .await;
        assert!(response.status().is_success());
        let token: serde_json::Value = response.json().await.unwrap();
        let now = Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "device".into(),
                registration_token_hash: "reg".into(),
                device_token_hash: "token".into(),
                ..omts_storage::test_support::device("audit-device", "test-admin", now)
            })
            .await
            .unwrap();
        let _rx = server
            .state
            .hub
            .register_client("audit-device", "key", "", "", "");
        let response = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions",
            &cookie,
            Some(&serde_json::json!({"device_id": "audit-device", "client_key": "key"})),
        )
        .await;
        assert!(response.status().is_success());
        let session: serde_json::Value = response.json().await.unwrap();
        let audit = server
            .state
            .store
            .list_audit("test-admin", 20)
            .await
            .unwrap();
        assert!(audit
            .iter()
            .any(|e| e.action == "registration_token_created"));
        assert!(audit.iter().any(|e| e.action == "terminal_session_created"
            && e.details.contains(session["id"].as_str().unwrap())));
        assert!(audit
            .iter()
            .all(|e| !e.details.contains(token["reg_token"].as_str().unwrap())));
    }

    #[tokio::test]
    async fn signed_name_meta_for_device_exposes_current_rev_for_browser_intents() {
        let (store, _db) = omts_storage::test_support::test_store().await;
        let row = SignedMetaRow {
            scope: "device".to_string(),
            scope_id: "dev-1".to_string(),
            field: "name".to_string(),
            value: b"trusted name".to_vec(),
            rev: 7,
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:device".to_string(),
            sig: vec![3; 64],
        };
        store
            .signed_meta_upsert_if_newer(&row)
            .await
            .expect("insert signed meta");

        let got = store
            .signed_meta_get_many("device", &["dev-1".into()], "name")
            .await
            .unwrap()
            .remove("dev-1")
            .and_then(signed_name_meta_from_row)
            .expect("signed name");

        assert_eq!(got.value, "trusted name");
        assert_eq!(got.rev, 7);
        assert_eq!(got.signer_fp, "SHA256:device");
        assert_eq!(
            got.sig_b64,
            base64::engine::general_purpose::STANDARD.encode(vec![3; 64])
        );
    }
}

#[cfg(test)]
mod b1_setup_token_tests {
    //! Setup-token is a registration-only exchange. It must not accept or
    //! return browser authorization material because a compromised omts must
    //! not be able to choose what installer writes to omtc authorized_keys.
    use crate::auth;
    use crate::test_utils::{api_request, create_user_and_cookie, test_cookie, test_server};
    use reqwest::{Method, StatusCode as RS};
    use serde_json::json;

    const VALID_ED25519_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFuxD6b+m9YM7LRfoAZmQUxbQkMBJWaD4GQlCdEPvemp";

    #[tokio::test]
    async fn create_setup_token_accepts_empty_body() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;

        assert_eq!(
            resp.status(),
            RS::OK,
            "setup-token creation must not require browser public_key"
        );
    }

    #[tokio::test]
    async fn create_setup_token_returns_setup_id_and_expiry() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;

        assert_eq!(resp.status(), RS::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        let setup_token = body["setup_token"].as_str().expect("setup_token");
        let setup_id = body["setup_id"].as_str().expect("setup_id");
        let expires_at = body["expires_at"].as_str().expect("expires_at");

        assert!(!setup_token.is_empty(), "setup_token must be present");
        assert!(!setup_id.is_empty(), "setup_id must be present");
        assert_eq!(setup_id.len(), 16, "setup_id must stay short and opaque");
        assert!(
            setup_id
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()),
            "setup_id must use lowercase hex characters: {setup_id}"
        );
        assert!(
            chrono::DateTime::parse_from_rfc3339(expires_at).is_ok(),
            "expires_at must be RFC3339: {expires_at}"
        );

        let session = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("setup session");
        assert_eq!(session.state, "issued");
        assert_eq!(session.setup_id, setup_id);
        assert_eq!(session.user_id, "test-admin");
        assert_eq!(session.setup_token_hash, auth::hash_token(setup_token));
    }

    #[tokio::test]
    async fn setup_token_exchange_does_not_return_public_key_or_server_url() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({
                "public_key": format!("{VALID_ED25519_KEY} attacker-comment"),
                "server_url": "https://attacker.example"
            })),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_token = create_body
            .get("setup_token")
            .and_then(|v| v.as_str())
            .expect("setup token");

        let exchange_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(exchange_resp.status(), RS::OK);
        let body: serde_json::Value = exchange_resp.json().await.unwrap();

        assert!(
            body.get("reg_token")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "exchange response must include reg_token, got: {body}"
        );
        assert!(
            body.get("public_key").is_none(),
            "omts must not return browser pubkey: {body}"
        );
        assert!(
            body.get("server_url").is_none(),
            "omts must not return registration URL override: {body}"
        );
    }

    #[tokio::test]
    async fn setup_token_exchange_reuses_setup_expiry_for_registration_token() {
        let server = test_server().await;
        let setup_token = "setup-expiry-contract-token";
        let setup_token_hash = auth::hash_token(setup_token);
        let requested_setup_expires_at = chrono::Utc::now() + chrono::Duration::minutes(7);

        server
            .state
            .store
            .create_setup_token(&setup_token_hash, "test-admin", &requested_setup_expires_at)
            .await
            .expect("create setup token");
        server
            .state
            .store
            .create_setup_session(
                "setup-expiry-contract",
                &setup_token_hash,
                "test-admin",
                &requested_setup_expires_at,
            )
            .await
            .expect("create setup session");
        let setup_expires_at = server
            .state
            .store
            .get_setup_session("setup-expiry-contract", "test-admin")
            .await
            .expect("setup session")
            .expires_at;

        let exchange_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(exchange_resp.status(), RS::OK);
        let exchange_body: serde_json::Value = exchange_resp.json().await.unwrap();
        let reg_token = exchange_body["reg_token"].as_str().expect("reg_token");
        let reg_token_hash = auth::hash_token(reg_token);

        let (_, reg_expires_at) = server
            .state
            .store
            .get_registration_token(&reg_token_hash)
            .await
            .expect("registration token must be stored");
        assert_eq!(
            reg_expires_at, setup_expires_at,
            "derived registration token must not outlive the setup session window"
        );
    }

    #[tokio::test]
    async fn setup_status_404s_for_other_users() {
        let server = test_server().await;
        let owner_cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &owner_cookie,
            Some(&json!({})),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_id = create_body["setup_id"].as_str().expect("setup_id");

        let other_cookie =
            create_user_and_cookie(&server, "other-user", "other-user", "user").await;
        let status_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_id}/status"),
            &other_cookie,
            None,
        )
        .await;

        assert_eq!(status_resp.status(), RS::NOT_FOUND);
    }

    #[tokio::test]
    async fn setup_status_pre_registration_normalizes_empty_device_fields() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_id = create_body["setup_id"].as_str().expect("setup_id");

        let status_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_id}/status"),
            &cookie,
            None,
        )
        .await;

        assert_eq!(status_resp.status(), RS::OK);
        let body: serde_json::Value = status_resp.json().await.unwrap();
        assert_eq!(body["state"], "issued");
        assert!(
            body["device_id"].is_null(),
            "device_id must be null before registration: {body}"
        );
        assert!(
            body["device_name"].is_null(),
            "device_name must be null before registration: {body}"
        );
    }

    #[tokio::test]
    async fn setup_status_promotes_registered_session_to_online() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(1);
        let consumed_at = chrono::Utc::now();
        let registered_at = consumed_at + chrono::Duration::seconds(5);
        let setup_id = "setup-online-status";
        let setup_token_hash = "setup-online-status-hash";
        let registration_token_hash = "setup-online-status-reg-hash";

        server
            .state
            .store
            .create_setup_session(setup_id, setup_token_hash, "test-admin", &expires_at)
            .await
            .expect("create setup session");
        server
            .state
            .store
            .mark_setup_session_consumed(setup_token_hash, registration_token_hash, &consumed_at)
            .await
            .expect("mark consumed");
        server
            .state
            .store
            .mark_setup_session_registered(
                registration_token_hash,
                "device-online-status",
                "Office NUC",
                &registered_at,
            )
            .await
            .expect("mark registered");
        let _rx = server.state.hub.register_client(
            "device-online-status",
            "client-key-1",
            "127.0.0.1:3456",
            "3.39.0",
            "linux",
        );

        let status_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_id}/status"),
            &cookie,
            None,
        )
        .await;

        assert_eq!(status_resp.status(), RS::OK);
        let body: serde_json::Value = status_resp.json().await.unwrap();
        assert_eq!(body["state"], "online");
        assert_eq!(body["device_id"], "device-online-status");
        assert_eq!(body["device_name"], "Office NUC");
        assert_eq!(body.as_object().map(|o| o.len()), Some(4));

        let session = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("updated setup session");
        assert_eq!(session.state, "online");
    }

    #[tokio::test]
    async fn registering_a_device_through_the_setup_token_flow_updates_the_setup_session_to_registered(
    ) {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_id = create_body["setup_id"].as_str().expect("setup_id");
        let setup_token = create_body["setup_token"].as_str().expect("setup_token");

        let exchange_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(exchange_resp.status(), RS::OK);
        let exchange_body: serde_json::Value = exchange_resp.json().await.unwrap();
        let reg_token = exchange_body["reg_token"].as_str().expect("reg_token");

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let register_resp = client
            .post(format!("{}/api/v1/devices/register", server.url()))
            .header("X-Reg-Token", reg_token)
            .json(&json!({"name": "Office NUC"}))
            .send()
            .await
            .expect("register request");

        assert_eq!(register_resp.status(), RS::OK);
        let register_body: serde_json::Value = register_resp.json().await.unwrap();
        let device_id = register_body["device_id"].as_str().expect("device_id");

        let session = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("registered setup session");
        assert_eq!(session.state, "registered");
        assert_eq!(session.device_id, device_id);
        assert_eq!(session.device_name, "Office NUC");
        assert_eq!(
            session.registration_token_hash,
            auth::hash_token(reg_token),
            "setup session must retain the hashed registration token"
        );
    }

    #[tokio::test]
    async fn setup_token_exchange_bookkeeping_failure_does_not_wedge_the_setup_attempt() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_id = create_body["setup_id"].as_str().expect("setup_id");
        let setup_token = create_body["setup_token"].as_str().expect("setup_token");

        super::inject_exchange_setup_bookkeeping_failure_for_test(setup_token);

        let failed_exchange = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(failed_exchange.status(), RS::INTERNAL_SERVER_ERROR);

        server
            .state
            .store
            .get_setup_token(&auth::hash_token(setup_token))
            .await
            .expect("setup token must be restored after bookkeeping failure");
        let session = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("setup session");
        assert_eq!(session.state, "issued");
        assert_eq!(session.registration_token_hash, "");

        let retry_exchange = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(retry_exchange.status(), RS::OK);
        let retry_body: serde_json::Value = retry_exchange.json().await.unwrap();
        assert!(
            retry_body["reg_token"]
                .as_str()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "retry exchange must succeed after compensation: {retry_body}"
        );
    }

    #[tokio::test]
    async fn registration_setup_bookkeeping_failure_does_not_silently_succeed() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let create_resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/setup-token",
            &cookie,
            Some(&json!({})),
        )
        .await;
        assert_eq!(create_resp.status(), RS::OK);
        let create_body: serde_json::Value = create_resp.json().await.unwrap();
        let setup_id = create_body["setup_id"].as_str().expect("setup_id");
        let setup_token = create_body["setup_token"].as_str().expect("setup_token");

        let exchange_resp = api_request(
            &server,
            Method::GET,
            &format!("/api/v1/devices/setup-token/{setup_token}"),
            "",
            None,
        )
        .await;
        assert_eq!(exchange_resp.status(), RS::OK);
        let exchange_body: serde_json::Value = exchange_resp.json().await.unwrap();
        let reg_token = exchange_body["reg_token"].as_str().expect("reg_token");

        super::inject_register_setup_bookkeeping_failure_for_test(reg_token);

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let failed_register = client
            .post(format!("{}/api/v1/devices/register", server.url()))
            .header("X-Reg-Token", reg_token)
            .json(&json!({"name": "Office NUC"}))
            .send()
            .await
            .expect("register request");
        assert_eq!(failed_register.status(), RS::INTERNAL_SERVER_ERROR);
        assert!(
            server
                .state
                .store
                .list_devices("test-admin")
                .await
                .unwrap()
                .is_empty(),
            "device create must be rolled back when setup-session advancement fails"
        );
        let consumed = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("setup session");
        assert_eq!(consumed.state, "consumed");
        let (restored_user_id, restored_expires_at) = server
            .state
            .store
            .get_registration_token(&auth::hash_token(reg_token))
            .await
            .expect("registration token must be restored after rollback");
        assert_eq!(restored_user_id, "test-admin");
        assert_eq!(restored_expires_at, consumed.expires_at);

        let retry_register = client
            .post(format!("{}/api/v1/devices/register", server.url()))
            .header("X-Reg-Token", reg_token)
            .json(&json!({"name": "Office NUC"}))
            .send()
            .await
            .expect("retry register request");
        assert_eq!(retry_register.status(), RS::OK);

        let session = server
            .state
            .store
            .get_setup_session(setup_id, "test-admin")
            .await
            .expect("registered setup session");
        assert_eq!(session.state, "registered");
    }
}

#[cfg(test)]
mod trust_event_tests {
    //! `POST /api/v1/devices/self/trust-event` — browser-initiated audit
    //! breadcrumb for TOFU decisions. Contract:
    //!   * JWT required (unauthenticated → 401; covered by the router-level
    //!     middleware test — any handler behind `jwt_routes` inherits it, we
    //!     pin the endpoint-level behaviour below).
    //!   * Body validated: event ∈ {bootstrap, skipped, rotation,
    //!     upgrade_to_verified}; fingerprint = `ed25519:` + 64 hex.
    //!   * device_id must exist AND belong to caller (admin bypasses ownership).
    //!   * Success writes ONE audit row with action=`trust_event` and
    //!     JSON-encoded metadata in `details`.
    //!   * Rate-limited per user via the shared `write_limit` bucket.
    use super::is_valid_trust_fingerprint;
    use crate::test_utils::{api_request, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;
    use reqwest::{Method, StatusCode as RS};
    use serde_json::json;
    use std::sync::Arc;

    const VALID_FP: &str =
        "ed25519:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    async fn seed_device_for_admin(server: &crate::test_utils::TestServer, id: &str) {
        // test_server() pre-creates user `test-admin`. Attach a device to them
        // so ownership passes (admin also bypasses the scoped check, but we
        // prefer the non-admin path to shake out any surprises).
        let now = Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "trust-event-test-dev".into(),
                ..omts_storage::test_support::device(id, "test-admin", now)
            })
            .await
            .expect("create_device");
    }

    #[test]
    fn fingerprint_validator_accepts_valid_and_rejects_variants() {
        assert!(is_valid_trust_fingerprint(VALID_FP));
        // Upper-case hex still accepted.
        assert!(is_valid_trust_fingerprint(
            "ed25519:0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF"
        ));
        // Wrong prefix.
        assert!(!is_valid_trust_fingerprint(
            "rsa:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        // Wrong length (63 hex).
        assert!(!is_valid_trust_fingerprint(
            "ed25519:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde"
        ));
        // Non-hex char.
        assert!(!is_valid_trust_fingerprint(
            "ed25519:g123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        // Empty.
        assert!(!is_valid_trust_fingerprint(""));
    }

    #[tokio::test]
    async fn rejects_missing_jwt() {
        let server = test_server().await;
        // Empty cookie → jwt_auth_middleware returns 401 before reaching handler.
        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            "",
            Some(&json!({
                "device_id": "doesnt-matter",
                "event": "bootstrap",
                "fingerprint": VALID_FP,
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn valid_body_writes_audit_row_and_returns_ok() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_device_for_admin(&server, "dev-trust-1").await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            &cookie,
            Some(&json!({
                "device_id": "dev-trust-1",
                "event": "skipped",
                "fingerprint": VALID_FP,
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body, json!({"ok": true}));

        // Exactly one audit row with action='trust_event'.
        let entries = server
            .state
            .store
            .list_audit_by_device("dev-trust-1", 10)
            .await
            .expect("list_audit_by_device");
        let trust_rows: Vec<_> = entries
            .iter()
            .filter(|e| e.action == "trust_event")
            .collect();
        assert_eq!(
            trust_rows.len(),
            1,
            "expected one trust_event row, got {trust_rows:?}"
        );
        let row = trust_rows[0];
        assert_eq!(row.user_id, "test-admin");
        // Metadata is JSON-encoded and carries the event + fingerprint.
        let meta: serde_json::Value =
            serde_json::from_str(&row.details).expect("details must be valid JSON");
        assert_eq!(meta["event"], "skipped");
        assert_eq!(meta["fingerprint"], VALID_FP);
        assert_eq!(meta["client_ts"], "2026-04-18T10:00:00Z");
    }

    #[tokio::test]
    async fn rejects_invalid_event_enum() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_device_for_admin(&server, "dev-trust-2").await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            &cookie,
            Some(&json!({
                "device_id": "dev-trust-2",
                "event": "shenanigans",
                "fingerprint": VALID_FP,
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_invalid_fingerprint() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_device_for_admin(&server, "dev-trust-3").await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            &cookie,
            Some(&json!({
                "device_id": "dev-trust-3",
                "event": "bootstrap",
                "fingerprint": "not-a-valid-fp",
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_unknown_device() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        // No seeding — device doesn't exist.

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            &cookie,
            Some(&json!({
                "device_id": "ghost-device",
                "event": "bootstrap",
                "fingerprint": VALID_FP,
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::NOT_FOUND);
    }

    #[tokio::test]
    async fn rate_limit_returns_429_after_bucket_drained() {
        // Force the write_limit bucket for the user-scoped key to a deeply
        // negative token count, then ensure the next request gets 429.
        //
        // Why not `while state.write_limit.allow(...) {}`? That leaves the
        // bucket at exactly 0 with `last_check = now`; under any scheduler
        // delay between drain and the subsequent handler call, the
        // proportional refill (1000 per 60 s ≈ 16.67 per second) restores
        // a token and the handler returns 200 instead of 429 — the original
        // root cause of this test's flake under parallel `cargo test`.
        // `set_bucket_for_test` pins tokens at `i32::MIN / 2`, so no amount
        // of wall-clock slippage can lift the bucket above zero during the
        // test's lifetime.
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_device_for_admin(&server, "dev-trust-4").await;

        let state = Arc::clone(&server.state);
        state
            .write_limit
            .set_bucket_for_test("trust-event:test-admin", i32::MIN / 2);

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/devices/self/trust-event",
            &cookie,
            Some(&json!({
                "device_id": "dev-trust-4",
                "event": "bootstrap",
                "fingerprint": VALID_FP,
                "client_ts": "2026-04-18T10:00:00Z",
            })),
        )
        .await;
        assert_eq!(resp.status(), RS::TOO_MANY_REQUESTS);
    }
}

#[cfg(test)]
mod delete_device_cleanup_tests {
    use crate::test_utils::{api_request, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;
    use reqwest::Method;

    async fn seed_device(state: &crate::server::AppState, device_id: &str) {
        let now = Utc::now();
        state
            .store
            .create_device(&Device {
                name: "delete-test-dev".to_string(),
                device_token_hash: format!("hash-{device_id}"),
                registered_ip: "127.0.0.1".to_string(),
                client_version: "test".to_string(),
                ..omts_storage::test_support::device(device_id, "test-admin", now)
            })
            .await
            .expect("create device");
    }

    #[tokio::test]
    async fn test_delete_device_cleans_up_connections() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-delete-cleanup";
        seed_device(&server.state, device_id).await;

        let _rx =
            server
                .state
                .hub
                .register_client(device_id, "key-1", "127.0.0.1", "test", "linux");
        assert!(server.state.hub.is_client_connected(device_id));

        // Delete the device via the admin endpoint
        let resp = api_request(
            &server,
            Method::DELETE,
            &format!("/api/v1/admin/devices/{device_id}"),
            &cookie,
            None,
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], "deleted");

        // The client connection should have been disconnected
        assert!(!server.state.hub.is_client_connected(device_id));
    }
}

/// Security audit L1: `/api/v1/admin/devices/{id}/*` must be gated by
/// `admin_guard_middleware` (not merely by URL prefix), and owner-scoped
/// equivalents must live under `/api/v1/user/devices/{id}/*` (JWT-only).
/// URL naming is not access control — the route layer decides who can reach
/// the handler, and the handler then trusts that decision rather than
/// re-branching on `auth_user.role`.
#[cfg(test)]
mod device_admin_route_guard_tests {
    use crate::test_utils::{api_request, create_user_and_cookie, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;

    async fn seed_device_for(state: &crate::server::AppState, user_id: &str, device_id: &str) {
        let now = Utc::now();
        state
            .store
            .create_device(&Device {
                name: "guard-test-dev".to_string(),
                device_token_hash: format!("hash-{device_id}"),
                registered_ip: "127.0.0.1".to_string(),
                client_version: "test".to_string(),
                ..omts_storage::test_support::device(device_id, user_id, now)
            })
            .await
            .expect("create device");
    }

    /// A non-admin user must be blocked from every `/admin/devices/*` route
    /// by `admin_guard_middleware` → 403. This is the regression that L1 pins:
    /// these routes used to live in `jwt_routes` and relied on an in-handler
    /// `role == "admin"` branch, which a future refactor could drop silently.
    #[tokio::test]
    async fn admin_device_routes_reject_non_admin() {
        let server = test_server().await;
        let user_cookie =
            create_user_and_cookie(&server, "regular-owner", "regular-owner", "user").await;
        seed_device_for(&server.state, "regular-owner", "dev-guard-1").await;

        let revoke = api_request(
            &server,
            reqwest::Method::PUT,
            "/api/v1/admin/devices/dev-guard-1/revoke",
            &user_cookie,
            None,
        )
        .await;
        assert_eq!(revoke.status(), reqwest::StatusCode::FORBIDDEN);

        let resume = api_request(
            &server,
            reqwest::Method::PUT,
            "/api/v1/admin/devices/dev-guard-1/resume",
            &user_cookie,
            None,
        )
        .await;
        assert_eq!(resume.status(), reqwest::StatusCode::FORBIDDEN);

        let delete = api_request(
            &server,
            reqwest::Method::DELETE,
            "/api/v1/admin/devices/dev-guard-1",
            &user_cookie,
            None,
        )
        .await;
        assert_eq!(delete.status(), reqwest::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn user_device_routes_allow_owner_and_admin_route_allows_admin() {
        let server = test_server().await;
        let user_cookie =
            create_user_and_cookie(&server, "regular-owner-2", "regular-owner-2", "user").await;
        seed_device_for(&server.state, "regular-owner-2", "dev-guard-2").await;

        let revoke = api_request(
            &server,
            reqwest::Method::PUT,
            "/api/v1/user/devices/dev-guard-2/revoke",
            &user_cookie,
            None,
        )
        .await;
        assert_eq!(revoke.status(), reqwest::StatusCode::OK);

        let resume = api_request(
            &server,
            reqwest::Method::PUT,
            "/api/v1/user/devices/dev-guard-2/resume",
            &user_cookie,
            None,
        )
        .await;
        assert_eq!(resume.status(), reqwest::StatusCode::OK);

        // Admin can still delete any device through the admin-scoped route.
        let admin_cookie = test_cookie(&server).await;
        let delete = api_request(
            &server,
            reqwest::Method::DELETE,
            "/api/v1/admin/devices/dev-guard-2",
            &admin_cookie,
            None,
        )
        .await;
        assert_eq!(delete.status(), reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn user_delete_route_inflicts_no_side_effects_on_foreign_device() {
        let server = test_server().await;
        seed_device_for(&server.state, "real-owner", "dev-foreign-3").await;
        let _rx = server.state.hub.register_client(
            "dev-foreign-3",
            "key-foreign",
            "127.0.0.1",
            "test",
            "linux",
        );
        assert!(server.state.hub.is_client_connected("dev-foreign-3"));

        let attacker_cookie = create_user_and_cookie(&server, "attacker", "attacker", "user").await;

        let resp = api_request(
            &server,
            reqwest::Method::DELETE,
            "/api/v1/user/devices/dev-foreign-3",
            &attacker_cookie,
            None,
        )
        .await;
        // Scoped delete -> NotFound -> error response (not 200 OK).
        assert_ne!(
            resp.status(),
            reqwest::StatusCode::OK,
            "non-owner must not delete a foreign device"
        );
        assert!(
            server.state.hub.is_client_connected("dev-foreign-3"),
            "non-owner delete must not disconnect the foreign device"
        );
        assert!(
            server
                .state
                .store
                .get_device_by_id("real-owner", "dev-foreign-3")
                .await
                .is_ok(),
            "foreign device must still exist and belong to its owner"
        );
    }
}

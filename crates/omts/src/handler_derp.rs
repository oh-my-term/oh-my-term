use std::{sync::Arc, time::Duration};
use axum::{extract::{Request, State}, http::StatusCode, response::{IntoResponse, Response}, Json};
use base64::Engine as _;
use serde::Deserialize;
use crate::{state::AppState, derp_server::{handle_derp_probe_for_hub, handle_derp_upgrade_for_hub}};

const DEFAULT_CLIENT_NODE_TTL_SECS: u64 = 24 * 3600;
const MAX_CLIENT_NODE_TTL_SECS: u64 = 7 * 24 * 3600;

/// Axum handler for `GET /derp` (`Upgrade: DERP`) on the main `omts` router.
pub async fn handle_derp_upgrade(State(state): State<Arc<AppState>>, req: Request) -> Response {
    handle_derp_upgrade_for_hub(Arc::clone(&state.derp_hub), state.trust_proxy, req).await
}

pub async fn handle_derp_probe(State(state): State<Arc<AppState>>) -> Response {
    handle_derp_probe_for_hub(&state.derp_hub)
}

/// Authenticated `GET /api/v1/p2p/derp-config`: returns the `omts` server's built-in
/// DERP/IP-DERP + STUN descriptor so `omtn` and `omtc` auto-discover it without manual setup.
pub async fn handle_get_derp_config(State(state): State<Arc<AppState>>) -> Response {
    if !state.derp_hub.is_enabled() {
        return Json(serde_json::json!({
            "enabled": false,
            "policy": state.derp_hub.config.policy.as_str(),
            "servers": [],
        }))
        .into_response();
    }
    let mut fallback_base = state.base_url();
    // In multi-node cluster deployments, pin DERP discovery & registration to
    // THIS specific node (`/n<node_id>`) so registration and both peers always
    // land on the same in-process DerpHub.
    let cluster_nodes = state.store.list_nodes().await.unwrap_or_default();
    let pinned_node = cluster_nodes.len() > 1 && state.node_id > 0;
    if pinned_node {
        fallback_base = format!("{}/n{}", fallback_base.trim_end_matches('/'), state.node_id);
    }
    let servers = state
        .derp_hub
        .advertised_server_specs(Some(&fallback_base));
    Json(serde_json::json!({
        "enabled": true,
        "policy": state.derp_hub.config.policy.as_str(),
        "node_id": state.node_id,
        "node_base_url": fallback_base,
        "servers": servers,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct DerpRegisterReq {
    pub node_key_b64: String,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

async fn register_derp_node_for_user(
    state: &AppState,
    user_id: &str,
    device_id: Option<&str>,
    expected_auth_version: Option<u64>,
    req: DerpRegisterReq,
) -> Response {
    if !state.derp_hub.is_enabled() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "built-in DERP server is not enabled"})),
        )
            .into_response();
    }
    let decoded = match base64::engine::general_purpose::STANDARD
        .decode(req.node_key_b64.trim())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(req.node_key_b64.trim()))
    {
        Ok(b) if b.len() == 32 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&b);
            arr
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "node_key_b64 must decode to 32 bytes"})),
            )
                .into_response();
        }
    };
    let user = match state.store.get_user_access(user_id).await {
        Ok(u) if u.status == "active" => u,
        Ok(_) | Err(omts_storage::StorageError::NotFound) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "account is inactive or revoked"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "account lookup failed"})),
            )
                .into_response();
        }
    };
    if let Some(expected_ver) = expected_auth_version {
        if user.auth_version != expected_ver {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "session revoked"})),
            )
                .into_response();
        }
    }
    if let Some(did) = device_id {
        match state.store.get_device_by_id(user_id, did).await {
            Ok(dev) if dev.status == "active" => {}
            Ok(_) | Err(omts_storage::StorageError::NotFound) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error": "device is inactive or revoked"})),
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": "device lookup failed"})),
                )
                    .into_response();
            }
        }
    }
    let ttl_secs = req
        .ttl_secs
        .unwrap_or(DEFAULT_CLIENT_NODE_TTL_SECS)
        .clamp(60, MAX_CLIENT_NODE_TTL_SECS);
    if let Err(err) = state.derp_hub.register_node(
        user_id,
        user.auth_version,
        device_id,
        decoded,
        Some(Duration::from_secs(ttl_secs)),
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": err})),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "ok": true,
        "policy": state.derp_hub.config.policy.as_str(),
        "ttl_secs": ttl_secs,
    }))
    .into_response()
}

/// Authenticated `POST /api/v1/p2p/derp-register`: binds the caller's Curve25519
/// DERP node public key to their `user_id` for `account` policy admission & isolation.
pub async fn handle_register_derp_node(
    State(state): State<Arc<AppState>>,
    axum::Extension(user): axum::Extension<crate::auth::AuthUser>,
    Json(req): Json<DerpRegisterReq>,
) -> Response {
    register_derp_node_for_user(&state, &user.user_id, None, Some(user.auth_version), req).await
}

/// Device-token authenticated `POST /api/v1/devices/self/derp-register`: lets
/// `omtc` register and renew its Curve25519 DERP node key under its owner's account.
pub async fn handle_device_register_derp_node(
    State(state): State<Arc<AppState>>,
    axum::Extension(device): axum::Extension<crate::auth::AuthDevice>,
    Json(req): Json<DerpRegisterReq>,
) -> Response {
    register_derp_node_for_user(
        &state,
        &device.user_id,
        Some(&device.device_id),
        None,
        req,
    )
    .await
}

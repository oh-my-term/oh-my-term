use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::Serialize;
use std::sync::Arc;

use crate::server::AppState;

#[derive(Serialize)]
struct DeviceInfo {
    id: String,
    name: String,
    status: String,
    connected: bool,
}

#[derive(Serialize)]
struct SessionInfo {
    id: String,
    device_id: String,
    name: String,
    status: String,
}

pub async fn handle_diagnostics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let devices = match state.store.admin_list_all_devices().await {
        Ok(d) => d,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to list devices"})),
            );
        }
    };

    let sessions = match state.store.admin_list_all_sessions().await {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to list terminal sessions"})),
            );
        }
    };

    // Multi-node (#197 §2): admin diagnostics answer from the shared
    // registry (cluster-wide view, any node can serve); local hub entries
    // only add in-process test fakes without a claim.
    let device_ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
    let mut connected_set: std::collections::HashSet<String> = state
        .store
        .online_devices(&device_ids)
        .await
        .unwrap_or_default()
        .into_keys()
        .collect();
    connected_set.extend(state.hub.connected_device_ids());

    let device_list: Vec<DeviceInfo> = devices
        .iter()
        .map(|d| DeviceInfo {
            id: d.id.clone(),
            name: d.name.clone(),
            status: d.status.clone(),
            connected: connected_set.contains(&d.id),
        })
        .collect();

    let session_list: Vec<SessionInfo> = sessions
        .iter()
        .map(|ts| SessionInfo {
            id: ts.id.clone(),
            device_id: ts.device_id.clone(),
            name: ts.name.clone(),
            status: ts.status.clone(),
        })
        .collect();

    let uptime_seconds = state.start_time.elapsed().as_secs();
    let recent_logs = state.recent_logs.lines();
    let timestamp = chrono::Utc::now().to_rfc3339();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "server": {
                "protocol_version": omt_common::version::PROTOCOL,
                "client_version": omt_common::version::CLIENT,
                "project_version": omt_common::version::PROJECT,
                "rust_version": env!("CARGO_PKG_VERSION"),
                "uptime_seconds": uptime_seconds,
            },
            "devices": device_list,
            "sessions": session_list,
            "recent_logs": recent_logs,
            "timestamp": timestamp,
        })),
    )
}

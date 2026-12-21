//! Session routing, node status and operator-initiated handoff.

use crate::auth::AuthUser;
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Extension;
use axum::Json;
use omts_storage::multi_node::NODE_TTL_SECS;
use std::sync::Arc;

pub async fn handle_session_node(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(session_id): Path<String>,
) -> impl IntoResponse {
    let ts = match lookup_session(&state, &auth_user, &session_id).await {
        Ok(ts) => ts,
        Err(resp) => return resp,
    };
    let route = state
        .store
        .live_device_route(&ts.device_id)
        .await
        .ok()
        .flatten();
    let node_id = route.map(|route| route.node_id);
    let device_online = route.is_some_and(|route| route.online);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "node_id": node_id,
            "device_online": device_online,
        })),
    )
}

async fn lookup_session(
    state: &AppState,
    auth_user: &AuthUser,
    session_id: &str,
) -> Result<omt_common::models::TerminalSession, (StatusCode, Json<serde_json::Value>)> {
    let session = if auth_user.role == "admin" {
        state.store.get_terminal_session_unscoped(session_id).await
    } else {
        state
            .store
            .get_terminal_session(&auth_user.user_id, session_id)
            .await
    };
    session.map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found"})),
        )
    })
}

pub async fn handle_list_nodes(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match state.store.list_nodes().await {
        Ok(nodes) => {
            let now = chrono::Utc::now();
            let items: Vec<serde_json::Value> = nodes
                .iter()
                .map(|n| {
                    let hb_age = (now - n.last_heartbeat).num_seconds();
                    serde_json::json!({
                        "node_id": n.node_id,
                        "hostname": n.hostname,
                        "listen_addr": n.listen_addr,
                        "state": n.state,
                        "boot_epoch": n.boot_epoch,
                        "version": n.version,
                        "started_at": n.started_at.to_rfc3339(),
                        "last_heartbeat": n.last_heartbeat.to_rfc3339(),
                        "alive": hb_age < NODE_TTL_SECS,
                        "heartbeat_age_seconds": hb_age,
                    })
                })
                .collect();
            (StatusCode::OK, Json(serde_json::json!({"nodes": items})))
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "db_error"})),
        ),
    }
}

/// Drain always targets the receiving node itself — no 421 hop.
pub async fn handle_drain_self(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // Run the choreography on a task so the HTTP response is immediate
    // (drain waits up to 60s for transports to vacate). exit_when_done:
    // nobody else will stop this process on the admin path (review P1-2).
    let drain_state = state.clone();
    tokio::spawn(async move {
        crate::node_tick::drain_node(&drain_state, true).await;
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"status": "draining", "node_id": state.node_id})),
    )
}

#[derive(serde::Deserialize)]
pub struct MigrateRequest {
    pub target_node: u16,
}

pub async fn handle_migrate_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(req): Json<MigrateRequest>,
) -> impl IntoResponse {
    // Two-phase (design §5): the ownership question answers on any node.
    if let Some(resp) = state.wrong_node_response(&device_id).await {
        return resp;
    }

    // Owner path: validate the target, then send the frames.
    let target_alive = state
        .store
        .node_is_alive(req.target_node)
        .await
        .unwrap_or(false);
    if !target_alive {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "target_node_unavailable",
                "target_node": req.target_node,
            })),
        );
    }

    let from_node = state.node_id;
    let hinted = crate::node_tick::hint_reconnect(&state, &device_id, "", req.target_node);
    let moved_sessions = if hinted {
        crate::node_tick::move_browsers_after_claim(&state, &device_id, req.target_node)
            .await
            .unwrap_or(0)
    } else {
        0
    };

    let _ = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: String::new(),
            device_id: device_id.clone(),
            action: "device_migrate".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: format!(
                "from_node={} to_node={} hinted={} moved_sessions={}",
                from_node, req.target_node, hinted, moved_sessions
            ),
            created_at: chrono::Utc::now(),
        })
        .await;

    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "status": "migrating",
            "device_id": device_id,
            "from_node": from_node,
            "to_node": req.target_node,
            "hinted": hinted,
            "moved_sessions": moved_sessions,
        })),
    )
}

/// Zero-dependency liveness (design §6): 200 + node identity + uptime.
pub async fn handle_healthz(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "node_id": state.node_id,
            "boot_epoch": state.boot_epoch,
            "version": omt_common::version::PROJECT,
            "uptime_seconds": state.start_time.elapsed().as_secs(),
            "draining": state.draining.load(std::sync::atomic::Ordering::Relaxed),
        })),
    )
}

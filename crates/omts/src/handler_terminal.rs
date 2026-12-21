use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Extension, Json,
};
use chrono::{DateTime, Utc};
use omt_common::models::TerminalSession;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::auth::AuthUser;
use crate::server::AppState;
use crate::ws_relay::TerminalMessage;
use omt_common::proto::terminal_msg_to_frame;

#[derive(Deserialize)]
pub struct CreateTerminalSessionRequest {
    pub device_id: String,
    #[serde(default)]
    pub client_key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub group_name: String,
    // cmd/args/cwd/env are accepted for backwards compatibility with older
    // browsers, but new omta no longer sends them: executable spawn
    // parameters ride the encrypted Class A TYPE_CREATE from the creating
    // browser's LOCAL create intent, never a plaintext HTTP copy omts could
    // read or (as the 2026-09-11 codex audit showed) rewrite into the E2E
    // spawn path. Empty/absent is the expected shape going forward.
    //
    // issue #16 W2-07: cmd / cwd are still stored (bounded — omta reads them
    // back as a display fallback and as the file manager's initial
    // directory); args / env have no reader anywhere and are no longer
    // stored.
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub args: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub env: String,
    // cols/rows are accepted for backwards compatibility with older browsers
    // that include them in the create body. Post-P0-B the authoritative size
    // ships in the browser-emitted encrypted TYPE_CREATE frame, so the server
    // no longer forwards them.
    #[serde(default)]
    #[allow(dead_code)]
    pub cols: i32,
    #[serde(default)]
    #[allow(dead_code)]
    pub rows: i32,
}

/// 建会话请求里 name / group_name 的长度上限（issue #16 W2-07），按字符计。
/// omta 的输入框没有 maxlength，常见名字在几十个字符以内，256 留足余量。
const SESSION_NAME_MAX_CHARS: usize = 256;
const SESSION_GROUP_NAME_MAX_CHARS: usize = 256;
/// 与 `/ws/client` 握手的 pid 一致：client_key 就是 omta 下拉值
/// `device_id:client_key` 里那个 omtc 连接的 pid。
const SESSION_CLIENT_KEY_MAX_LEN: usize = 64;
/// 旧浏览器才带的 cmd / cwd 的上限（PATH_MAX 量级）。
const SESSION_LEGACY_FIELD_MAX_CHARS: usize = 4096;

/// 分组名的长度上限，建会话与改分组（PATCH）共用：omta 的快捷新建会把来源
/// 会话的 group_name 原样放进建会话请求，改分组时存下一个超限的名字，会让
/// 同一设备上的快捷新建之后一律 400（codex relay-p3）。
fn check_session_group_name(group_name: &str) -> Result<(), &'static str> {
    if group_name.chars().count() > SESSION_GROUP_NAME_MAX_CHARS {
        return Err("group_name too long (max 256 characters)");
    }
    Ok(())
}

/// 校验建会话请求里用户可直接控制的三个字段。它们以前不限长：name /
/// group_name 原样入库，并出现在该用户所有浏览器的会话列表里；client_key 进
/// hub 路由表当键。`Err` 是 400 响应的简短文案。
fn validate_create_session_fields(req: &CreateTerminalSessionRequest) -> Result<(), &'static str> {
    if req.name.chars().count() > SESSION_NAME_MAX_CHARS {
        return Err("name too long (max 256 characters)");
    }
    check_session_group_name(&req.group_name)?;
    // 允许为空：设备没有在线连接的下拉项时 omta 不带它。
    if req.client_key.len() > SESSION_CLIENT_KEY_MAX_LEN
        || !req
            .client_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err("invalid client_key");
    }
    Ok(())
}

/// 旧浏览器才带的 cmd / cwd。omta 还在读它们（cmd 做名称回退，cwd 做文件
/// 管理器的初始目录），所以照旧入库；超限的值只可能是滥用，按空处理，不让
/// 它弄挂这次创建。
fn legacy_session_field(value: &str) -> String {
    if value.chars().count() > SESSION_LEGACY_FIELD_MAX_CHARS {
        String::new()
    } else {
        value.to_string()
    }
}

pub async fn handle_create_terminal_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Json(req): Json<CreateTerminalSessionRequest>,
) -> impl IntoResponse {
    if req.device_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "device_id required"})),
        );
    }

    // issue #16 W2-07: 字段限长与字符校验（规则见 validate_create_session_fields）。
    if let Err(reason) = validate_create_session_fields(&req) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": reason})),
        );
    }

    match state
        .store
        .device_catalog_on_device(&auth_user.user_id, &req.device_id)
        .await
    {
        Ok(false) => {}
        Ok(true) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": "device_catalog_migrated"})),
            );
        }
        Err(omts_storage::StorageError::NotFound) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "device not found"})),
            );
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "db_error"})),
            );
        }
    }

    // Multi-node (#197 §2): the shared registry answers "is the device
    // online" from any node — a browser may create the session through a
    // node that does not own the device.
    if !state.device_online(&req.device_id).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "device_not_connected"})),
        );
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    let ts = TerminalSession {
        id: id.clone(),
        user_id: auth_user.user_id.clone(),
        device_id: req.device_id.clone(),
        name: req.name.clone(),
        group_name: req.group_name.clone(),
        cmd: legacy_session_field(&req.cmd),
        // args / env：只有旧浏览器会发的明文启动参数，全仓没有读取方，不再入库。
        args: String::new(),
        cwd: legacy_session_field(&req.cwd),
        env: String::new(),
        pid: 0,
        status: "starting".to_string(),
        exit_code: 0,
        activity_active: false,
        activity_updated_at: None,
        activity_acknowledged_at: None,
        pending: false,
        created_at: now,
        updated_at: now,
    };

    match state.store.create_terminal_session(&ts).await {
        Ok(()) => {}
        Err(omts_storage::StorageError::NotFound) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": "device_catalog_migrated"})),
            );
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "db_error"})),
            );
        }
    }

    // Bind the session to its client route; the browser emits the actual
    // TypeCreate frame over the ws_relay path after E2E auth completes
    // (spec §6.1 Class A — MUST be kv>0 encrypted; synthesizing it here
    // would be rejected by every compliant client).
    let client_key = req.client_key.clone();
    state
        .hub
        .set_session_route(&id, &req.device_id, &client_key);

    if let Err(e) = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: req.device_id.clone(),
            action: "terminal_session_created".into(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: serde_json::json!({"session_id": id}).to_string(),
            created_at: now,
        })
        .await
    {
        tracing::warn!(session_id = %id, device_id = %req.device_id, error = %e, "session creation audit failed");
    }

    (
        StatusCode::CREATED,
        Json(serde_json::to_value(&ts).unwrap()),
    )
}

pub async fn handle_list_terminal_sessions(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> impl IntoResponse {
    let sessions = match state
        .store
        .list_sessions_with_devices(&auth_user.user_id)
        .await
    {
        Ok(sessions) => sessions,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "db_error"})),
            )
                .into_response();
        }
    };
    let ids: Vec<String> = sessions.iter().map(|row| row.session.id.clone()).collect();
    let mut names = state
        .store
        .signed_meta_get_many("session", &ids, "name")
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("session list signed metadata lookup failed: {e}");
            Default::default()
        });
    let mut result = Vec::with_capacity(sessions.len());
    for row in sessions {
        let session = row.session;
        let (client_version, live_os) = row
            .device_name
            .as_ref()
            .and_then(|_| {
                state
                    .hub
                    .session_client_metadata(&session.id, &session.device_id)
            })
            .unwrap_or_default();
        result.push(TerminalSessionWithSignedName {
            device_name: row.device_name.unwrap_or_default(),
            client_version,
            client_os: if live_os.is_empty() {
                row.client_os
            } else {
                live_os
            },
            signed_name: names
                .remove(&session.id)
                .and_then(signed_name_meta_from_row),
            activity_completed_unread: activity_completed_unread(&session),
            session,
        });
    }
    Json(result).into_response()
}

#[derive(Serialize)]
struct TerminalSessionWithSignedName {
    #[serde(flatten)]
    session: TerminalSession,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    client_version: String,
    #[serde(default)]
    client_os: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    signed_name: Option<SignedNameMeta>,
    activity_completed_unread: bool,
}

#[derive(Serialize)]
struct TerminalSessionResponse {
    #[serde(flatten)]
    session: TerminalSession,
    activity_completed_unread: bool,
}

fn activity_completed_unread(session: &TerminalSession) -> bool {
    !session.activity_active
        && session.activity_updated_at.is_some()
        && session.activity_updated_at != session.activity_acknowledged_at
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

pub async fn handle_get_terminal_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state
        .store
        .get_terminal_session(&auth_user.user_id, &id)
        .await
    {
        Ok(ts) if ts.status != "pending_close" => {
            let activity_completed_unread = activity_completed_unread(&ts);
            (
                StatusCode::OK,
                Json(
                    serde_json::to_value(TerminalSessionResponse {
                        session: ts,
                        activity_completed_unread,
                    })
                    .unwrap(),
                ),
            )
        }
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found"})),
        ),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found"})),
        ),
    }
}

/// Mark the latest completed activity transition as read across all browser
/// sessions for this user. The storage UPDATE is owner-scoped and copies the
/// current activity timestamp atomically, so repeated clicks are harmless and
/// a browser cannot acknowledge another user's session.
pub async fn handle_mark_terminal_session_activity_read(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let session = match state
        .store
        .get_terminal_session(&auth_user.user_id, &id)
        .await
    {
        Ok(session) if session.status != "pending_close" => session,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found"})),
            )
                .into_response();
        }
    };

    // The acknowledgement broadcast must originate from the node that owns
    // the omtc transport so every observer receives it. As with DELETE and
    // signed rename, redirect a live peer owner and let the URL-prefix retry
    // path submit the same request there.
    if let Some(response) = state.wrong_node_response(&session.device_id).await {
        return response.into_response();
    }

    match state
        .store
        .acknowledge_terminal_session_activity(&auth_user.user_id, &id)
        .await
    {
        Ok(()) => {
            let frame = terminal_msg_to_frame(&TerminalMessage {
                msg_type: "status".to_string(),
                session_id: id.clone(),
                status: "activity_acknowledged".to_string(),
                ..Default::default()
            });
            match frame {
                Ok(frame) => state
                    .hub
                    .broadcast_to_browsers_for_user(&auth_user.user_id, frame),
                Err(error) => tracing::warn!(
                    session_id = %id,
                    error = %error,
                    "failed to encode activity acknowledgement broadcast"
                ),
            }

            (
                StatusCode::OK,
                Json(serde_json::json!({"activity_completed_unread": false})),
            )
                .into_response()
        }
        Err(omts_storage::StorageError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found"})),
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(
                session_id = %id,
                error = %error,
                "failed to acknowledge terminal session activity"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "db_error"})),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct PatchTerminalSessionRequest {
    pub name: Option<String>,
    pub group_name: Option<String>,
    pub pending: Option<bool>,
}

pub async fn handle_patch_terminal_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(req): Json<PatchTerminalSessionRequest>,
) -> impl IntoResponse {
    // Session name is now signed-metadata — unsigned PATCH mutations are
    // rejected so offline sessions can't be renamed and so every name change
    // carries an omtc-signed SignedMetaEntry. Callers must POST to
    // `/api/v1/terminal/sessions/{id}/rename` instead.
    if req.name.is_some() {
        return (
            StatusCode::GONE,
            Json(serde_json::json!({
                "error": "name PATCH is disabled — POST /api/v1/terminal/sessions/{id}/rename for signed renames",
            })),
        );
    }

    if req.group_name.is_none() && req.pending.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "group_name or pending required"})),
        );
    }
    // issue #16 W2-07: the same bound on the group name as on create, checked
    // before anything is written — a request that also toggles `pending`
    // leaves that flag untouched.
    if let Some(Err(reason)) = req.group_name.as_deref().map(check_session_group_name) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": reason})),
        );
    }

    // The pending flag is user state shared by every omta instance, so a
    // change made on a peer must be applied by (and broadcast from) the node
    // that owns the session's transport — same rule as DELETE and the
    // activity acknowledgement.
    if let Some(pending) = req.pending {
        let session = match state
            .store
            .get_terminal_session(&auth_user.user_id, &id)
            .await
        {
            Ok(session) if session.status != "pending_close" => session,
            _ => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "not_found"})),
                );
            }
        };
        if let Some(response) = state.wrong_node_response(&session.device_id).await {
            return response;
        }
        // A no-op toggle must not fan a broadcast out to every open omta.
        if session.pending != pending
            && state
                .store
                .update_terminal_session_pending(&auth_user.user_id, &id, pending)
                .await
                .is_err()
        {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found"})),
            );
        }
        if session.pending != pending {
            // Header-only invalidation so other omta instances refetch the
            // durable flag instead of trusting a race-prone pushed value.
            let frame = terminal_msg_to_frame(&TerminalMessage {
                msg_type: "status".to_string(),
                session_id: id.clone(),
                status: "pending_changed".to_string(),
                ..Default::default()
            });
            match frame {
                Ok(frame) => state
                    .hub
                    .broadcast_to_browsers_for_user(&auth_user.user_id, frame),
                Err(error) => tracing::warn!(
                    session_id = %id,
                    error = %error,
                    "failed to encode pending-flag broadcast"
                ),
            }
        }
    }

    if let Some(ref group_name) = req.group_name {
        if state
            .store
            .update_terminal_session_group(&auth_user.user_id, &id, group_name)
            .await
            .is_err()
        {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found"})),
            );
        }
    }

    match state
        .store
        .get_terminal_session(&auth_user.user_id, &id)
        .await
    {
        Ok(ts) => (StatusCode::OK, Json(serde_json::to_value(&ts).unwrap())),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found"})),
        ),
    }
}

pub async fn handle_delete_terminal_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let ts = match state
        .store
        .get_terminal_session(&auth_user.user_id, &id)
        .await
    {
        Ok(ts) => ts,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found"})),
            );
        }
    };

    // Multi-node (#197 §2, P1-1): the kill frame must reach the OWNING
    // node's transport — otherwise the DB row goes while the PTY lives on
    // as an orphan on the peer. 421 tells the caller to retry via the
    // owner's sub-path.
    if let Some(resp) = state.wrong_node_response(&ts.device_id).await {
        return resp;
    }

    // DELETE is retryable: a client-side retry (or the agent tool's old
    // double DELETE) lands on a row that is already `pending_close`. That is
    // a DELIVERY retry, not a second confirmation — re-deliver the kill and
    // keep the row hidden until omtc confirms the exit. Only a row already in
    // a terminal state may be hard-deleted.
    let mut session_status = ts.status.clone();
    if matches!(session_status.as_str(), "running" | "starting" | "offline") {
        match state
            .store
            .mark_terminal_session_pending_close(&auth_user.user_id, &id)
            .await
        {
            Ok(true) => session_status = "pending_close".to_string(),
            Ok(false) => {
                // Zero rows: a concurrent DELETE moved the row past those
                // states after our snapshot. Re-read before deciding — acting
                // on `ts.status` here hard-deleted rows a retry had just
                // marked pending.
                if let Ok(fresh) = state
                    .store
                    .get_terminal_session(&auth_user.user_id, &id)
                    .await
                {
                    session_status = fresh.status;
                }
            }
            Err(err) => {
                // Never fall through to the hard-delete on a write error: the
                // PTY may still be alive.
                tracing::warn!(
                    session_id = %id,
                    device_id = %ts.device_id,
                    error = %err,
                    "delete: failed to persist pending_close intent"
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "storage_error"})),
                );
            }
        }
    }
    let pending_close = session_status == "pending_close";

    if pending_close {
        let (_, client_key) = state.hub.get_session_route(&id);
        let kill_msg = TerminalMessage {
            msg_type: "kill".to_string(),
            session_id: id.clone(),
            data: String::new(),
            cmd: String::new(),
            args: String::new(),
            cwd: String::new(),
            env: String::new(),
            name: String::new(),
            cols: 0,
            rows: 0,
            attempt: 0,
            sender_id: 0,
            ack_seq: 0,
            ack_abandoned: Vec::new(),
            ack_reset: false,
            // DELETE also purges the device-side last-page cache (feature
            // train 2026-10): the holder latches the purge before the kill
            // signal so the final capture cannot resurrect the page.
            status: "purge_last_page".to_string(),
            exit_code: 0,
            device_id: String::new(),
            req_id: String::new(),
            max_bytes: 0,
            node_id: 0,
            snapshot_modes: None,
        };
        match terminal_msg_to_frame(&kill_msg) {
            Ok(frame) => {
                // B7: previously `let _ = send_to_client(...)` silently dropped
                // delivery errors. When the hub has no live client for the
                // device (AWOL agent, stale route, offline host) the kill
                // never reaches the PTY holder but the session row still gets
                // deleted below. Surface that gap so operators can trace it.
                if let Err(err) = state.hub.send_to_client(&ts.device_id, &client_key, frame) {
                    tracing::warn!(
                        session_id = %id,
                        device_id = %ts.device_id,
                        client_key = %client_key,
                        error = %err,
                        "kill message delivery to omtc failed; session row remains pending_close"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    session_id = %id,
                    device_id = %ts.device_id,
                    error = %err,
                    "failed to encode kill message; client will not be notified"
                );
            }
        }
    }

    // B2: record an audit row BEFORE removing the session so operators
    // can tell the difference between "never existed" and "was alive but
    // got torn down". Previously the hard-delete left zero trace, which
    // made stuck-starting sessions look indistinguishable from ghosts.
    let _ = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: ts.device_id.clone(),
            action: "terminal_session_deleted".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: format!("session_id={} status={} name={}", id, ts.status, ts.name),
            created_at: Utc::now(),
        })
        .await;

    if pending_close {
        state.hub.remove_session_route(&id);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"status": "pending_close"})),
        );
    }

    // Only a row that reached a terminal state may be removed physically.
    // Anything else means we could not establish that the PTY is gone (stale
    // snapshot plus a failed re-read, or a status this handler does not know)
    // — never turn that into a hard delete.
    if !matches!(session_status.as_str(), "exited" | "lost" | "error") {
        tracing::warn!(
            session_id = %id,
            device_id = %ts.device_id,
            status = %session_status,
            "delete: row is not in a terminal state; refusing hard delete"
        );
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "session_not_terminal",
                "status": session_status,
            })),
        );
    }

    // Dead row (exited/lost/error): the row goes now; ask the device to
    // drop its last-page cache too — best-effort, keyed on the purge
    // marker of a kill frame for the dead sid (the relay's kill arm
    // forwards it; the holder deletes the file without a live session).
    // Device offline → the cache outlives the row until its TTL (the
    // documented v1 bound; no durable server-side intent by design).
    {
        let purge = TerminalMessage {
            msg_type: "kill".to_string(),
            session_id: id.clone(),
            status: "purge_last_page".to_string(),
            ..Default::default()
        };
        if let Ok(frame) = terminal_msg_to_frame(&purge) {
            if let Err(err) = state.hub.send_to_client(&ts.device_id, "", frame) {
                tracing::debug!(
                    session_id = %id,
                    device_id = %ts.device_id,
                    error = %err,
                    "last-page purge for dead row not delivered (device offline); TTL bounds the cache"
                );
            }
        }
    }

    let _ = state
        .store
        .delete_terminal_session(&auth_user.user_id, &id)
        .await;

    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "deleted"})),
    )
}

// Close (not delete): POST /api/v1/terminal/sessions/{id}/close

/// User-facing close WITHOUT row deletion (feature train 2026-10): sends
/// the kill so the PTY ends and the row settles as `exited` — it STAYS in
/// the list so the last page stays loadable; DELETE is the action that
/// removes the row (and purges the device cache). Deliberately does NOT
/// mark `pending_close`: that flag doubles as the hard-delete-on-exit
/// intent, which is exactly what close must not request.
///
/// Device offline → 503 (retryable; nothing was mutated). Closing an
/// already-dead row is an idempotent no-op success.
pub async fn handle_close_terminal_session(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let ts = match state
        .store
        .get_terminal_session(&auth_user.user_id, &id)
        .await
    {
        Ok(ts) => ts,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found"})),
            );
        }
    };

    // Multi-node: same owner-node rule as DELETE — the kill must leave
    // from the node that owns the device transport.
    if let Some(resp) = state.wrong_node_response(&ts.device_id).await {
        return resp;
    }

    let live = matches!(ts.status.as_str(), "running" | "starting" | "offline");
    if live {
        // device_id from the DB row (codex review P2-13): the route's
        // device half is empty whenever no route is pinned — sending to
        // "" fails and would wrongly report the device offline. The route
        // only contributes the client_key (which transport to prefer).
        let (_, client_key) = state.hub.get_session_route(&id);
        let kill_msg = TerminalMessage {
            msg_type: "kill".to_string(),
            session_id: id.clone(),
            ..Default::default()
        };
        match terminal_msg_to_frame(&kill_msg) {
            Ok(frame) => {
                if let Err(err) = state.hub.send_to_client(&ts.device_id, &client_key, frame) {
                    tracing::warn!(
                        session_id = %id,
                        device_id = %ts.device_id,
                        error = %err,
                        "close: kill delivery failed (device offline); nothing mutated"
                    );
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(serde_json::json!({
                            "error": "device_offline",
                            "hint": "retry when the device reconnects",
                        })),
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    session_id = %id,
                    error = %err,
                    "close: failed to encode kill message"
                );
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "encode_failed"})),
                );
            }
        }
    }

    // The kill is already out, so an audit failure cannot abort the close —
    // but it must leave a trace (codex review P2-16): `let _ =` here made
    // "closed a live session" indistinguishable from "never happened".
    if let Err(err) = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: ts.device_id.clone(),
            action: "terminal_session_closed".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: format!("session_id={} status={} name={}", id, ts.status, ts.name),
            created_at: Utc::now(),
        })
        .await
    {
        tracing::warn!(
            session_id = %id,
            device_id = %ts.device_id,
            error = %err,
            "close: audit insert failed (kill already delivered)"
        );
    }

    let status_word = if live { "closing" } else { ts.status.as_str() };
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": status_word})),
    )
}

#[cfg(test)]
mod close_endpoint_tests {
    //! Close-without-delete (feature train 2026-10): POST .../close kills
    //! the PTY but must NOT mark pending_close (that flag doubles as the
    //! hard-delete-on-exit intent); the row settles as `exited` and stays
    //! listed so the last page remains loadable. Offline device → 503
    //! retryable, nothing mutated. Dead rows are idempotent success.
    use crate::server::create_router;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use chrono::Utc;
    use omt_common::models::{Device, TerminalSession};
    use tower::ServiceExt;

    async fn seed_device(
        state: &std::sync::Arc<crate::server::AppState>,
        user_id: &str,
        device_id: &str,
    ) {
        let now = Utc::now();
        state
            .store
            .create_device(&Device {
                name: "close-dev".to_string(),
                ..omts_storage::test_support::device(device_id, user_id, now)
            })
            .await
            .expect("seed device");
    }

    async fn seed_session(
        state: &std::sync::Arc<crate::server::AppState>,
        device_id: &str,
        session_id: &str,
        status: &str,
    ) {
        let now = Utc::now();
        state
            .store
            .create_terminal_session(&TerminalSession {
                name: "close-sess".to_string(),
                cmd: "/bin/sh".to_string(),
                args: String::new(),
                env: String::new(),
                status: status.to_string(),
                ..omts_storage::test_support::session(session_id, "test-admin", device_id, now)
            })
            .await
            .expect("seed session");
    }

    async fn close_session(
        state: std::sync::Arc<crate::server::AppState>,
        session_id: &str,
    ) -> (StatusCode, Vec<u8>) {
        let jwt = state.jwt.issue("test-admin", "admin", "admin", 0).unwrap();
        let app = create_router(state);
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/terminal/sessions/{}/close", session_id))
            .header("cookie", format!("jwt_token={}", jwt))
            .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
            .body(Body::empty())
            .unwrap();
        let resp = ServiceExt::<Request<Body>>::oneshot(app, req)
            .await
            .unwrap();
        let status = resp.status();
        let body = to_bytes(resp.into_body(), 65536).await.unwrap().to_vec();
        (status, body)
    }

    #[tokio::test]
    async fn closing_a_live_session_sends_kill_and_keeps_the_row() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "close-dev-live").await;
        seed_session(&state, "close-dev-live", "close-sess-live", "running").await;

        // A registered device connection so the kill frame can be delivered
        // (and observed on the receiver).
        let mut rx =
            state
                .hub
                .register_client("close-dev-live", "12345", "127.0.0.1:1", "test", "test");
        state
            .hub
            .set_session_route("close-sess-live", "close-dev-live", "12345");

        let (status, body) = close_session(state.clone(), "close-sess-live").await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("closing"));

        // The kill frame left for the device.
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("kill frame delivered")
            .expect("channel open");
        match frame {
            crate::ws_relay::OutFrame::Binary(bytes) => {
                // Decode enough to assert it is a kill WITHOUT the purge
                // marker (close keeps the last page; only DELETE purges).
                let (header, _body, _mac) =
                    omt_common::proto::decode_frame_parts(&bytes).expect("frame parts");
                assert_eq!(
                    header.r#type,
                    omt_common::proto::v3::MsgType::TypeKill as i32
                );
                assert_ne!(header.status, "purge_last_page");
            }
            other => panic!("expected binary frame, got {:?}", other),
        }

        // Close must NOT leave pending_close — that flag is the DELETE
        // intent (hard-delete-on-exit); close keeps the row as exited.
        let row = state
            .store
            .get_terminal_session_unscoped("close-sess-live")
            .await
            .unwrap();
        assert_ne!(
            row.status, "pending_close",
            "close must not request the hard-delete-on-exit intent"
        );

        let audit = state.store.list_audit("test-admin", 100).await.unwrap();
        assert!(
            audit.iter().any(|e| e.action == "terminal_session_closed"),
            "close must write its own audit action"
        );
    }

    #[tokio::test]
    async fn closing_with_device_offline_returns_retryable_503_and_mutates_nothing() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "close-dev-off").await;
        seed_session(&state, "close-dev-off", "close-sess-off", "running").await;
        // No registered client connection: the kill cannot be delivered.

        let (status, body) = close_session(state.clone(), "close-sess-off").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(String::from_utf8_lossy(&body).contains("device_offline"));

        // Nothing was mutated: still running, no pending_close, no audit.
        let row = state
            .store
            .get_terminal_session_unscoped("close-sess-off")
            .await
            .unwrap();
        assert_eq!(row.status, "running");
        assert!(!state
            .store
            .list_audit("test-admin", 100)
            .await
            .unwrap()
            .iter()
            .any(|e| e.action == "terminal_session_closed"));
    }

    #[tokio::test]
    async fn closing_an_already_dead_row_is_an_idempotent_success() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "close-dev-dead").await;
        seed_session(&state, "close-dev-dead", "close-sess-dead", "exited").await;

        let (status, body) = close_session(state.clone(), "close-sess-dead").await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("exited"));
        // Row untouched.
        assert_eq!(
            state
                .store
                .get_terminal_session_unscoped("close-sess-dead")
                .await
                .unwrap()
                .status,
            "exited"
        );
    }
}

// Signed terminal-session rename: POST /api/v1/terminal/sessions/{id}/rename
//
// Parallel to `handler_devices::handle_device_rename_signed`, but scoped per
// terminal session. Flow:
//   1. browser POSTs {name}
//   2. omts verifies ownership + that the session's owning omtc is online
//      (409 if offline — the PTY holder is the only party authorized to sign
//      the session's display name)
//   3. omts looks up current signed_meta rev for (session, id, name) and
//      relays a TypeSessionRenameRequest carrying prior_rev
//   4. omtc signs + replies with TypeSessionRenameAck (signed entry at
//      prior_rev + 1)
//   5. omts persists via handler_signed_meta::handle_put (rev monotonicity)
//      and mirrors the new name into terminal_sessions.name for legacy
//      renderers that haven't migrated to the signed_meta cache yet. The
//      signed entry is authoritative; the SQL projection is a convenience.

#[derive(Deserialize)]
pub struct SignedSessionRenameRequest {
    pub name: Option<String>,
    /// #66 phase 6 — see `SignedRenameRequest::intent_b64` in
    /// `handler_devices.rs` for the wire contract. Same shape, scope is
    /// "session" instead of "device".
    #[serde(default)]
    pub intent_b64: Option<String>,
}

pub async fn handle_session_rename_signed(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(session_id): Path<String>,
    Json(req): Json<SignedSessionRenameRequest>,
) -> impl IntoResponse {
    use omt_common::proto::v3::{MsgType, SessionRenameRequestBody};

    if session_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "session id required"})),
        )
            .into_response();
    }
    let name = req.name.unwrap_or_default();
    if name.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name is required"})),
        )
            .into_response();
    }

    // Ownership check via user-scoped lookup. Admin bypass uses the unscoped
    // variant so support can rename on behalf of the owner when needed.
    let session = if auth_user.role == "admin" {
        state.store.get_terminal_session_unscoped(&session_id).await
    } else {
        state
            .store
            .get_terminal_session(&auth_user.user_id, &session_id)
            .await
    };
    let session = match session {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "session not found"})),
            )
                .into_response();
        }
    };

    // Multi-node (#197 §2): the rename round-trip needs the OWNING node's
    // transport — wrong node answers 421 so the caller retries via the
    // owner's sub-path (the local offline gate below would otherwise read
    // a peer-owned device as offline).
    if let Some(resp) = state.wrong_node_response(&session.device_id).await {
        return resp.into_response();
    }

    // Exited sessions: the owning PTY is gone, so no signer exists. A rename
    // would produce an unverifiable entry — surface as 409 like offline.
    //
    // Known TOCTOU window: the session may transition `running → exited`
    // between this check and the relay at `send_to_client` below. Impact is
    // cosmetic (the entry lands anyway, name is a display label) and accepted
    // as-is rather than layered with extra cross-checks. `starting` is not
    // gated here on purpose — a starting session has a live omtc signer, and
    // renaming a not-yet-ready PTY is harmless.
    if session.status == "exited" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "session has exited — cannot rename"})),
        )
            .into_response();
    }

    // Offline session = owning device is not currently attached. Mirrors the
    // device-rename gate: signatures must come from the live omtc.
    let Some(client_key) = state.hub.client_key_for_device(&session.device_id) else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "device offline — bring it online to rename",
            })),
        )
            .into_response();
    };

    // Defensive signer_fp filter (matches device-rename's approach). Skip when
    // the device has no registered fp yet.
    let device_fp = state
        .store
        .get_device_pubkey_fp(&session.device_id)
        .await
        .unwrap_or_default();

    // Server is authoritative for rev.
    let prior_rev = state
        .store
        .signed_meta_get("session", &session_id, "name")
        .await
        .ok()
        .flatten()
        .map(|row| row.rev)
        .unwrap_or(0);

    let request_id = state.hub.next_session_rename_request_id();
    let rx = state
        .hub
        .register_pending_session_rename(request_id, &session.device_id, &client_key);

    // #66 phase 6: decode browser-supplied RenameIntentBody (best-effort).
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
                            "session_rename: intent_b64 failed to decode: {} — falling back to unsigned",
                            e
                        );
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    "session_rename: intent_b64 failed base64 decode: {} — falling back to unsigned",
                    e
                );
                None
            }
        }
    } else {
        None
    };

    let body_pb = SessionRenameRequestBody {
        request_id,
        session_id: session_id.clone(),
        new_name: name.clone(),
        prior_rev,
        intent,
    };
    let body_bytes = prost::Message::encode_to_vec(&body_pb);
    let hdr = omt_common::proto::Header {
        r#type: MsgType::TypeSessionRenameRequest as i32,
        ..Default::default()
    };
    let frame = match omt_common::proto::encode_frame(&hdr, &body_bytes) {
        Ok(f) => f,
        Err(e) => {
            state.hub.drop_pending_session_rename(request_id);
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
        .send_to_client(&session.device_id, &client_key, frame)
        .is_err()
    {
        state.hub.drop_pending_session_rename(request_id);
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "device offline"})),
        )
            .into_response();
    }

    let ack = match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
        Ok(Ok(a)) => a,
        Ok(Err(_)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "ack channel closed"})),
            )
                .into_response();
        }
        Err(_) => {
            state.hub.drop_pending_session_rename(request_id);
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

    if !device_fp.is_empty() && entry.signer_fp != device_fp {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "signer_fp mismatch"})),
        )
            .into_response();
    }

    // Sanity: the entry MUST target this session. The omtc-side handler sets
    // scope_id from the request body, but we defensively re-check so a buggy
    // or malicious omtc can't inject renames for other sessions under this
    // auth context.
    if entry.scope != "session" || entry.scope_id != session_id || entry.field != "name" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "ack entry target mismatch",
            })),
        )
            .into_response();
    }

    let value_str = match std::str::from_utf8(&entry.value) {
        Ok(v) if v == name => v.to_string(),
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

    // Legacy projection: mirror the signed name into terminal_sessions.name so
    // renderers that still read from SQL see the updated value. signed_meta
    // remains the source of truth — if the mirror write fails (e.g. SQL lock)
    // the signed entry is already durable and we surface nothing to the caller.
    //
    // Use `session.user_id` (the actual owner) rather than `auth_user.user_id`
    // so the admin-bypass path still targets the row that was looked up
    // unscoped. For non-admin callers the two ids are equal by construction
    // (ownership enforced at the earlier user-scoped lookup).
    let _ = state
        .store
        .update_terminal_session_name(&session.user_id, &session_id, &value_str)
        .await;

    // Audit the mutation (repo rule: every mutating endpoint pairs with
    // insert_audit). Owner ids come from `session`, not `auth_user` — the
    // admin-bypass path looks the row up unscoped and must still attribute
    // the rename to the owning user/device.
    let _ = state
        .store
        .insert_audit(&omt_common::models::AuditEntry {
            id: 0,
            user_id: session.user_id.clone(),
            device_id: session.device_id.clone(),
            action: "session_renamed_signed".to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details: serde_json::json!({
                "session_id": &session_id,
                "old_name": &session.name,
                "new_name": &value_str,
                "rev": entry.rev,
                "signer_fp": &entry.signer_fp,
            })
            .to_string(),
            created_at: chrono::Utc::now(),
        })
        .await;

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

#[derive(Serialize)]
struct ClientWithName {
    device_id: String,
    device_name: String,
    client_key: String,
    remote_addr: String,
    client_version: String,
    client_os: String,
    registered_ip: String,
    created_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
}

pub async fn handle_list_terminal_clients(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
) -> impl IntoResponse {
    let devices = state
        .store
        .list_device_summaries(&auth_user.user_id)
        .await
        .unwrap_or_default();
    let device_ids: Vec<_> = devices.iter().map(|device| device.id.clone()).collect();
    let mut routes = state
        .store
        .online_devices(&device_ids)
        .await
        .unwrap_or_default();
    // Keep every local client key. Only synthesize a remote client if this
    // node has no transport for the device.
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for device in devices {
        let client = |client_key, remote_addr, client_version, client_os: String, last_seen_at| {
            ClientWithName {
                device_id: device.id.clone(),
                device_name: device.name.clone(),
                registered_ip: device.registered_ip.clone(),
                created_at: device.created_at,
                last_seen_at,
                client_key,
                remote_addr,
                client_version,
                client_os: if client_os.is_empty() {
                    device.client_os.clone()
                } else {
                    client_os
                },
            }
        };
        let clients = state.hub.clients_for_device(&device.id);
        if clients.is_empty() {
            if let Some(route) = routes.remove(&device.id) {
                remote.push(client(
                    String::new(),
                    route.remote_addr,
                    route.client_version,
                    route.client_os,
                    route.last_seen_at,
                ));
            }
        } else {
            local.extend(clients.into_iter().map(|c| {
                client(
                    c.client_key,
                    c.remote_addr,
                    c.client_version,
                    c.client_os,
                    device.last_seen_at,
                )
            }));
        }
    }
    local.extend(remote);
    Json(local)
}

#[cfg(test)]
mod terminal_clients_metadata_tests {
    use crate::test_utils::{api_get, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;

    #[tokio::test]
    async fn terminal_clients_include_registered_device_metadata() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let now = Utc::now();
        let store = &server.state.store;
        let hub = &server.state.hub;
        let cases = [
            (
                "metadata",
                "Metadata host",
                "10.1.2.3",
                "3.37.0",
                "",
                "linux",
            ),
            ("stored-os", "WSL host", "10.1.2.4", "3.39.0", "linux", ""),
        ];
        for (index, (suffix, name, ip, version, stored_os, live_os)) in
            cases.into_iter().enumerate()
        {
            let id = format!("dev-terminal-{suffix}");
            store
                .create_device(&Device {
                    name: name.into(),
                    registration_token_hash: format!("reg-terminal-{suffix}"),
                    device_token_hash: format!("tok-terminal-{suffix}"),
                    registered_ip: ip.into(),
                    client_version: version.into(),
                    client_os: stored_os.into(),
                    ..omts_storage::test_support::device(&id, "test-admin", now)
                })
                .await
                .unwrap();
            let _rx = hub.register_client(&id, "browser-key", "203.0.113.9:4321", version, live_os);
            let response = api_get(&server, "/api/v1/terminal/clients", &cookie).await;
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            let clients: Vec<serde_json::Value> = response.json().await.unwrap();
            assert_eq!(clients.len(), index + 1);
            let item = clients.iter().find(|item| item["device_id"] == id).unwrap();
            assert_eq!(item["device_name"], name);
            assert_eq!(item["client_key"], "browser-key");
            assert_eq!(item["client_version"], version);
            assert_eq!(item["client_os"], "linux");
            assert_eq!(item["registered_ip"], ip);
            assert!(item["created_at"].is_string());
            assert!(item["last_seen_at"].is_string());
        }
        let _other = hub.register_client("unowned", "other-user", "", "", "");
        let _second = hub.register_client("dev-terminal-metadata", "second", "", "3.40.0", "macos");
        hub.disconnect_client("dev-terminal-stored-os");
        store
            .register_node(2, "peer", ":7445", "test")
            .await
            .unwrap();
        for id in ["dev-terminal-metadata", "dev-terminal-stored-os"] {
            store
                .claim_device_connection(id, 2, "203.0.113.20", "3.40.1", "")
                .await
                .unwrap();
        }
        let response = api_get(&server, "/api/v1/terminal/clients", &cookie).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let clients: Vec<serde_json::Value> = response.json().await.unwrap();
        assert_eq!(clients.len(), 3);
        for key in ["browser-key", "second"] {
            let item = clients
                .iter()
                .find(|item| item["client_key"] == key)
                .unwrap();
            assert_eq!(item["device_id"], "dev-terminal-metadata");
        }
        let remote = &clients[2];
        assert_eq!(remote["device_id"], "dev-terminal-stored-os");
        assert_eq!(remote["client_key"], "");
        assert_eq!(remote["client_version"], "3.40.1");
        assert_eq!(remote["client_os"], "linux");
        assert_eq!(remote["remote_addr"], "203.0.113.20");
    }

    #[tokio::test]
    async fn terminal_sessions_include_the_routed_omtc_version() {
        use omt_common::models::TerminalSession;

        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let now = Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "Versioned host".to_string(),
                registration_token_hash: "reg-session-version".to_string(),
                device_token_hash: "tok-session-version".to_string(),
                client_version: "3.39.35".to_string(),
                client_os: "linux".to_string(),
                ..omts_storage::test_support::device("dev-session-version", "test-admin", now)
            })
            .await
            .expect("create device");
        server
            .state
            .store
            .create_terminal_session(&TerminalSession {
                name: String::new(),
                cmd: "/bin/sh".to_string(),
                args: String::new(),
                env: String::new(),
                activity_active: true,
                activity_updated_at: Some(now),
                ..omts_storage::test_support::session(
                    "sid-session-version",
                    "test-admin",
                    "dev-session-version",
                    now,
                )
            })
            .await
            .expect("create terminal session");
        let _rx = server.state.hub.register_client(
            "dev-session-version",
            "route-key",
            "203.0.113.10:4321",
            "3.39.36",
            "linux",
        );
        server.state.hub.set_session_route(
            "sid-session-version",
            "dev-session-version",
            "route-key",
        );

        let resp = api_get(&server, "/api/v1/terminal/sessions", &cookie).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.expect("terminal sessions JSON");
        let session = body
            .as_array()
            .expect("sessions array")
            .iter()
            .find(|item| item["id"] == "sid-session-version")
            .expect("seeded session");

        assert_eq!(session["device_name"], "Versioned host");
        assert_eq!(session["client_version"], "3.39.36");
        assert_eq!(session["client_os"], "linux");
        assert_eq!(session["activity_active"], true);
        assert!(session["activity_updated_at"].is_string());

        let store = &server.state.store;
        store
            .handoff_device_catalog("test-admin", "dev-session-version", "")
            .await
            .unwrap();
        store
            .create_device(&Device {
                client_os: "private-os".into(),
                ..omts_storage::test_support::device("other-device", "other-user", now)
            })
            .await
            .unwrap();
        let _other = server.state.hub.register_client(
            "other-device",
            "route-key",
            "203.0.113.11:4321",
            "3.39.38",
            "private-os",
        );
        let row = omts_storage::test_support::session("stale", "test-admin", "other-device", now);
        store.create_terminal_session(&row).await.unwrap();
        server
            .state
            .hub
            .set_session_route(&row.id, &row.device_id, "route-key");
        let response = api_get(&server, "/api/v1/terminal/sessions", &cookie).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let sessions: Vec<serde_json::Value> = response.json().await.unwrap();
        assert_eq!(sessions.len(), 1, "device-owned sessions must stay hidden");
        assert_eq!(sessions[0]["id"], "stale");
        for key in ["device_name", "client_os", "client_version"] {
            assert_eq!(
                sessions[0][key], "",
                "must not expose another account's {key}"
            );
        }
    }
}

#[cfg(test)]
mod terminal_session_activity_read_tests {
    use crate::test_utils::{api_get, api_request, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::{Device, TerminalSession};
    use omt_common::proto::frame_to_terminal_msg;
    use std::time::Duration;

    async fn seed_unread_session(server: &crate::test_utils::TestServer) {
        let now = Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "Activity read device".to_string(),
                ..omts_storage::test_support::device("activity-read-device", "test-admin", now)
            })
            .await
            .expect("create device");
        server
            .state
            .store
            .create_terminal_session(&TerminalSession {
                name: "bash".to_string(),
                args: String::new(),
                env: String::new(),
                pid: 1,
                activity_updated_at: Some(now),
                ..omts_storage::test_support::session(
                    "activity-read-session",
                    "test-admin",
                    "activity-read-device",
                    now,
                )
            })
            .await
            .expect("create terminal session");
    }

    #[tokio::test]
    async fn list_and_get_expose_derived_activity_completed_unread() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_unread_session(&server).await;

        let list = api_get(&server, "/api/v1/terminal/sessions", &cookie).await;
        assert_eq!(list.status(), reqwest::StatusCode::OK);
        let sessions: serde_json::Value = list.json().await.unwrap();
        let session = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == "activity-read-session")
            .expect("seeded session");
        assert_eq!(session["activity_completed_unread"], true);
        assert!(
            session.get("activity_acknowledged_at").is_none(),
            "the durable acknowledgement cursor must not be exposed"
        );

        let get = api_get(
            &server,
            "/api/v1/terminal/sessions/activity-read-session",
            &cookie,
        )
        .await;
        assert_eq!(get.status(), reqwest::StatusCode::OK);
        let session: serde_json::Value = get.json().await.unwrap();
        assert_eq!(session["activity_completed_unread"], true);
    }

    #[tokio::test]
    async fn patch_pending_toggles_owner_scoped_flag_and_broadcasts() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_unread_session(&server).await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("another-session", "test-admin");

        // Empty PATCH without group_name or pending stays a bad request.
        let empty = api_request(
            &server,
            reqwest::Method::PATCH,
            "/api/v1/terminal/sessions/activity-read-session",
            &cookie,
            Some(&serde_json::json!({})),
        )
        .await;
        assert_eq!(empty.status(), reqwest::StatusCode::BAD_REQUEST);

        let mark = api_request(
            &server,
            reqwest::Method::PATCH,
            "/api/v1/terminal/sessions/activity-read-session",
            &cookie,
            Some(&serde_json::json!({"pending": true})),
        )
        .await;
        assert_eq!(mark.status(), reqwest::StatusCode::OK);
        assert_eq!(
            mark.json::<serde_json::Value>().await.unwrap()["pending"],
            true
        );

        let frame = tokio::time::timeout(Duration::from_secs(1), browser_rx.recv())
            .await
            .expect("pending broadcast timeout")
            .expect("browser channel closed");
        let message = frame_to_terminal_msg(&frame).expect("decode pending frame");
        assert_eq!(message.msg_type, "status");
        assert_eq!(message.session_id, "activity-read-session");
        assert_eq!(message.status, "pending_changed");

        let session = server
            .state
            .store
            .get_terminal_session("test-admin", "activity-read-session")
            .await
            .unwrap();
        assert!(session.pending);

        // Untoggle clears it; a foreign user cannot touch the flag.
        let unmark = api_request(
            &server,
            reqwest::Method::PATCH,
            "/api/v1/terminal/sessions/activity-read-session",
            &cookie,
            Some(&serde_json::json!({"pending": false})),
        )
        .await;
        assert_eq!(unmark.status(), reqwest::StatusCode::OK);
        assert!(
            !server
                .state
                .store
                .get_terminal_session("test-admin", "activity-read-session")
                .await
                .unwrap()
                .pending
        );

        let missing = api_request(
            &server,
            reqwest::Method::PATCH,
            "/api/v1/terminal/sessions/does-not-exist",
            &cookie,
            Some(&serde_json::json!({"pending": true})),
        )
        .await;
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn activity_read_acknowledges_and_broadcasts_to_all_user_browsers() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_unread_session(&server).await;
        let (_conn, mut browser_rx) = server
            .state
            .hub
            .register_browser_as_user("another-session", "test-admin");

        let response = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions/activity-read-session/activity-read",
            &cookie,
            None,
        )
        .await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["activity_completed_unread"], false);

        let frame = tokio::time::timeout(Duration::from_secs(1), browser_rx.recv())
            .await
            .expect("activity acknowledgement broadcast timeout")
            .expect("browser channel closed");
        let message = frame_to_terminal_msg(&frame).expect("decode acknowledgement frame");
        assert_eq!(message.msg_type, "status");
        assert_eq!(message.session_id, "activity-read-session");
        assert_eq!(message.status, "activity_acknowledged");

        let list = api_get(&server, "/api/v1/terminal/sessions", &cookie).await;
        let sessions: serde_json::Value = list.json().await.unwrap();
        let session = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == "activity-read-session")
            .unwrap();
        assert_eq!(session["activity_completed_unread"], false);

        // Idempotent retry still succeeds and keeps the same read cursor.
        let retry = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions/activity-read-session/activity-read",
            &cookie,
            None,
        )
        .await;
        assert_eq!(retry.status(), reqwest::StatusCode::OK);
        assert_eq!(
            retry.json::<serde_json::Value>().await.unwrap()["activity_completed_unread"],
            false
        );
    }

    #[tokio::test]
    async fn activity_read_redirects_to_live_owner_node() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_unread_session(&server).await;

        server
            .state
            .store
            .register_node(2, "peer", ":7445", "test")
            .await
            .unwrap();
        server
            .state
            .store
            .claim_device_connection("activity-read-device", 2, "10.0.0.9", "3.59.0", "linux")
            .await
            .unwrap();

        let response = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions/activity-read-session/activity-read",
            &cookie,
            None,
        )
        .await;
        assert_eq!(response.status(), reqwest::StatusCode::MISDIRECTED_REQUEST);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["error"], "wrong_node");
        assert_eq!(body["node_id"], 2);
        assert_eq!(
            server
                .state
                .store
                .get_terminal_session("test-admin", "activity-read-session")
                .await
                .unwrap()
                .activity_acknowledged_at,
            None,
            "the non-owner node must not acknowledge the session"
        );
    }
}

#[cfg(test)]
mod b2_audit_on_delete_tests {
    //! B2 — deleting a terminal session (in any non-terminal state, but
    //! most importantly the stuck-`starting` case) must leave an audit
    //! row. Before B2 the `DELETE` handler hard-removed the row with no
    //! trace, so a stuck session simply vanished and no operator could
    //! tell whether it had crashed, been killed, or never existed.
    use crate::server::create_router;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use chrono::Utc;
    use omt_common::models::{Device, TerminalSession};
    use tower::ServiceExt;

    async fn seed_device(
        state: &std::sync::Arc<crate::server::AppState>,
        user_id: &str,
        device_id: &str,
    ) {
        let now = Utc::now();
        state
            .store
            .create_device(&Device {
                name: "b2-dev".to_string(),
                ..omts_storage::test_support::device(device_id, user_id, now)
            })
            .await
            .expect("seed device");
    }

    async fn seed_session(
        state: &std::sync::Arc<crate::server::AppState>,
        user_id: &str,
        device_id: &str,
        session_id: &str,
        status: &str,
    ) {
        let now = Utc::now();
        state
            .store
            .create_terminal_session(&TerminalSession {
                name: "b2-sess".to_string(),
                cmd: "/bin/sh".to_string(),
                args: String::new(),
                env: String::new(),
                status: status.to_string(),
                ..omts_storage::test_support::session(session_id, user_id, device_id, now)
            })
            .await
            .expect("seed session");
    }

    async fn delete_session(
        state: std::sync::Arc<crate::server::AppState>,
        session_id: &str,
    ) -> (StatusCode, Vec<u8>) {
        let jwt = state.jwt.issue("test-admin", "admin", "admin", 0).unwrap();
        let app = create_router(state);
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/terminal/sessions/{}", session_id))
            .header("cookie", format!("jwt_token={}", jwt))
            .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
            .body(Body::empty())
            .unwrap();
        let resp = ServiceExt::<Request<Body>>::oneshot(app, req)
            .await
            .unwrap();
        let status = resp.status();
        let body = to_bytes(resp.into_body(), 65536).await.unwrap().to_vec();
        (status, body)
    }

    #[tokio::test]
    async fn deleting_stuck_starting_session_writes_audit_row() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "b2-dev-starting").await;
        seed_session(
            &state,
            "test-admin",
            "b2-dev-starting",
            "b2-sess-starting",
            "starting",
        )
        .await;

        // Baseline: no prior audit rows for test-admin.
        let before = state
            .store
            .list_audit("test-admin", 100)
            .await
            .unwrap()
            .len();

        let (status, _body) = delete_session(state.clone(), "b2-sess-starting").await;
        assert_eq!(status, StatusCode::OK);

        assert_eq!(
            state
                .store
                .get_terminal_session_unscoped("b2-sess-starting")
                .await
                .unwrap()
                .status,
            "pending_close",
            "starting session close intent must persist until omtc confirms exit"
        );

        // Audit row exists with the stuck-starting marker.
        let after = state.store.list_audit("test-admin", 100).await.unwrap();
        assert!(
            after.len() > before,
            "audit log must grow on DELETE of a starting session"
        );
        let row = after
            .iter()
            .find(|e| e.device_id == "b2-dev-starting")
            .expect("audit row for deleted starting session must exist");
        assert!(
            row.action.contains("terminal_session") && row.action.contains("deleted"),
            "audit.action must describe a terminal_session deletion, got: {}",
            row.action
        );
        assert!(
            row.details.contains("starting"),
            "audit.details must record the status at delete time, got: {}",
            row.details
        );
        assert!(
            row.details.contains("b2-sess-starting"),
            "audit.details must record the session_id, got: {}",
            row.details
        );
    }

    #[tokio::test]
    async fn repeated_delete_on_pending_close_session_keeps_the_row() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "p3-dev").await;
        seed_session(&state, "test-admin", "p3-dev", "p3-sess", "running").await;

        let (status, _body) = delete_session(state.clone(), "p3-sess").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            state
                .store
                .get_terminal_session_unscoped("p3-sess")
                .await
                .unwrap()
                .status,
            "pending_close"
        );

        let (status, body) = delete_session(state.clone(), "p3-sess").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v["status"], "pending_close",
            "a retry must stay pending, not report a hard delete"
        );
        assert_eq!(
            state
                .store
                .get_terminal_session_unscoped("p3-sess")
                .await
                .unwrap()
                .status,
            "pending_close",
            "the retry must not physically delete the row before exit confirmation"
        );
    }

    #[tokio::test]
    async fn deleting_exited_session_also_writes_audit_row() {
        // Operators still want to know WHO deleted an already-exited session.
        // Previously there was no record whatsoever.
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "b2-dev-exited").await;
        seed_session(
            &state,
            "test-admin",
            "b2-dev-exited",
            "b2-sess-exited",
            "exited",
        )
        .await;

        let (status, _body) = delete_session(state.clone(), "b2-sess-exited").await;
        assert_eq!(status, StatusCode::OK);

        let after = state.store.list_audit("test-admin", 100).await.unwrap();
        assert!(
            after.iter().any(|e| e.device_id == "b2-dev-exited"
                && e.action.contains("terminal_session")
                && e.details.contains("b2-sess-exited")),
            "expected an audit row for the deleted exited session, got: {:?}",
            after
        );
    }

    #[tokio::test]
    async fn delete_on_nonexistent_session_writes_no_audit() {
        // A 404 path must NOT write audit noise.
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        let before = state
            .store
            .list_audit("test-admin", 100)
            .await
            .unwrap()
            .len();

        let (status, _body) = delete_session(state.clone(), "does-not-exist").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let after = state
            .store
            .list_audit("test-admin", 100)
            .await
            .unwrap()
            .len();
        assert_eq!(before, after, "404 delete must not write audit rows");
    }

    #[tokio::test]
    async fn kill_on_wrong_node_answers_421_with_owner() {
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "wn-dev").await;
        seed_session(&state, "test-admin", "wn-dev", "wn-sess", "running").await;

        // Simulate the device being owned by a LIVE peer node 2.
        state
            .store
            .register_node(2, "n2", ":7445", "test")
            .await
            .unwrap();
        state
            .store
            .claim_device_connection("wn-dev", 2, "10.0.0.9", "3.58.0", "linux")
            .await
            .unwrap();

        let (status, body) = delete_session(state.clone(), "wn-sess").await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"], "wrong_node");
        assert_eq!(v["node_id"], 2);
        // The session row must be untouched — the owner node executes the kill.
        assert!(state
            .store
            .get_terminal_session_unscoped("wn-sess")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn kill_on_this_node_proceeds_when_peer_owner_is_dead() {
        // The ownership row points at node 2, but node 2's heartbeat is
        // stale — the 421 redirect would bounce the caller to a corpse.
        // The local path proceeds (send fails, B7 warns, pending_close
        // semantics hold).
        let srv = crate::test_utils::test_server().await;
        let state = srv.state.clone();
        seed_device(&state, "test-admin", "dead-peer-dev").await;
        seed_session(
            &state,
            "test-admin",
            "dead-peer-dev",
            "dead-peer-sess",
            "running",
        )
        .await;

        state
            .store
            .register_node(2, "n2", ":7445", "test")
            .await
            .unwrap();
        state
            .store
            .claim_device_connection("dead-peer-dev", 2, "10.0.0.9", "3.58.0", "linux")
            .await
            .unwrap();
        // Age node 2 past the TTL. Raw pool access — a test-only aging
        // statement the Store API deliberately does not expose.
        omts_storage::test_support::age_node_heartbeat(&state.store, 2, 60).await;

        let (status, body) = delete_session(state.clone(), "dead-peer-sess").await;
        assert_eq!(
            status,
            StatusCode::OK,
            "body: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

#[cfg(test)]
mod b7_tests {
    //! B7 — `handle_delete_terminal_session` used `let _ = state.hub.send_to_client(...)`
    //! which silently swallowed delivery errors. For a user-visible DELETE that
    //! also means asking the client to tear down the PTY, a failed dispatch must
    //! leave an operator-grade trace. These tests pin that contract by capturing
    //! `tracing::warn!` events and asserting the session_id shows up there when
    //! the hub has no client for the device.
    //!
    //! Tracing capture goes through `crate::test_tracing::capture_warns` — see
    //! that module for the rationale (global dispatcher + serialization mutex)
    //! and `docs/mistakes.md` §2026-04-18 for the postmortem.
    use crate::server::create_router;
    use crate::test_tracing::capture_warns;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use chrono::Utc;
    use omt_common::models::{Device, TerminalSession};
    use tower::ServiceExt;

    #[test]
    fn delete_running_session_without_hub_client_logs_warn() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let ((status, body_bytes, session_deleted), logs) = capture_warns(|_buf| {
            rt.block_on(async {
                let server = crate::test_utils::test_server().await;
                let state = server.state.clone();

                let session_id = "b7-sess-running-001".to_string();
                let device_id = "b7-dev-001".to_string();
                let now = Utc::now();

                // terminal_sessions has a FK to devices(id); seed a device
                // row that the session can legitimately reference. The
                // device is NOT registered with the hub, so send_to_client
                // below is guaranteed to return Err — which is exactly the
                // scenario B7 cares about.
                state
                    .store
                    .create_device(&Device {
                        name: "b7-dev".to_string(),
                        ..omts_storage::test_support::device(&device_id, "test-admin", now)
                    })
                    .await
                    .expect("seed device");

                let ts = TerminalSession {
                    name: "b7-test".to_string(),
                    cmd: "/bin/sh".to_string(),
                    args: String::new(),
                    env: String::new(),
                    pid: 9999,
                    ..omts_storage::test_support::session(
                        &session_id,
                        "test-admin",
                        &device_id,
                        now,
                    )
                };
                state.store.create_terminal_session(&ts).await.unwrap();

                // Pre-condition: hub must have no client for this device
                assert!(
                    state.hub.send_to_client(&device_id, "", vec![]).is_err(),
                    "pre-condition: hub must have no client for device_id"
                );

                let jwt = state.jwt.issue("test-admin", "admin", "admin", 0).unwrap();
                let app = create_router(state.clone());
                let req = Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/terminal/sessions/{}", session_id))
                    .header("cookie", format!("jwt_token={}", jwt))
                    .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                    .body(Body::empty())
                    .unwrap();

                let resp = ServiceExt::<Request<Body>>::oneshot(app, req)
                    .await
                    .unwrap();
                let status = resp.status();
                let body_bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
                let status_after_delete = state
                    .store
                    .get_terminal_session_unscoped(&session_id)
                    .await
                    .map(|s| s.status)
                    .unwrap_or_else(|_| "missing".to_string());
                (status, body_bytes, status_after_delete)
            })
        });

        assert_eq!(status, StatusCode::OK, "expected HTTP 200 OK");
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body["status"], "pending_close");
        assert_eq!(
            session_deleted, "pending_close",
            "session close intent must persist when kill dispatch fails"
        );

        // Contract: warn log must surface the session id AND the device id so
        // operators can trace WHY a kill couldn't be delivered (which client
        // was AWOL). The exact wording is intentionally not pinned — we only
        // require the two identifying fields to appear.
        let has_warn = logs
            .iter()
            .any(|m| m.contains("b7-sess-running-001") && m.contains("b7-dev-001"));
        assert!(
            has_warn,
            "expected warn log carrying session_id + device_id when kill dispatch fails, got:\n{:#?}",
            &logs
        );
    }
}

#[cfg(test)]
mod session_rename_audit_tests {
    //! `handle_session_rename_signed` is a mutating endpoint and must pair
    //! with `insert_audit` (repo rule). Mirrors the device-side contract
    //! pinned by `handler_devices::signed_rename_projection_tests`.
    use crate::test_utils::{test_cookie, test_server};
    use crate::ws_relay::OutFrame;
    use ed25519_dalek::SigningKey;
    use omt_common::proto::{decode_frame, v3::SessionRenameRequestBody};
    use prost::Message;

    #[tokio::test]
    async fn signed_session_rename_writes_audit_row_with_owner_ids() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let device_id = "dev-sess-rename-audit";
        let session_id = "sess-rename-audit-001";

        let now = chrono::Utc::now();
        server
            .state
            .store
            .create_device(&omt_common::models::Device {
                name: "audit-dev".to_string(),
                registered_ip: "127.0.0.1".to_string(),
                client_version: "test".to_string(),
                ..omts_storage::test_support::device(device_id, "test-admin", now)
            })
            .await
            .expect("seed device");
        server
            .state
            .store
            .create_terminal_session(&omt_common::models::TerminalSession {
                name: "old-name".to_string(),
                cmd: "/bin/sh".to_string(),
                args: String::new(),
                env: String::new(),
                ..omts_storage::test_support::session(session_id, "test-admin", device_id, now)
            })
            .await
            .expect("seed session");

        let mut client_rx =
            server
                .state
                .hub
                .register_client(device_id, "key-1", "127.0.0.1", "test", "linux");

        let cookie_clone = cookie.clone();
        let url = format!(
            "{}/api/v1/terminal/sessions/{session_id}/rename",
            server.url()
        );
        let post = tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("cookie", cookie_clone)
                .header("origin", crate::test_utils::LOOPBACK_ORIGIN)
                .json(&serde_json::json!({"name": "new-name"}))
                .send()
                .await
                .expect("POST rename")
        });

        // The relayed TypeSessionRenameRequest reaches the registered client;
        // answer it the way omtc would (legacy unsigned grace path).
        let request_frame = match client_rx.recv().await.expect("rename request frame") {
            OutFrame::Binary(frame) => frame,
            other => panic!("expected binary rename request, got {other:?}"),
        };
        let (_header, body) = decode_frame(&request_frame).expect("decode rename request frame");
        let req = SessionRenameRequestBody::decode(body).expect("decode rename request body");
        assert_eq!(req.new_name, "new-name");
        assert_eq!(req.session_id, session_id);

        let sk = SigningKey::from_bytes(&[7; 32]);
        let trusted = omtc_lib::trusted_users::TrustedUserPubkeys::new();
        let ack = omtc_lib::session_rename::handle_session_rename_request(
            &req,
            &sk,
            "SHA256:test",
            chrono::Utc::now().timestamp_millis(),
            &trusted,
            &omtc_lib::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, 0, "ack must succeed: {:?}", ack.error);
        assert!(server.state.hub.resolve_pending_session_rename(
            device_id,
            "key-1",
            req.request_id,
            ack
        ));

        let resp = post.await.expect("post task");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        // Audit row: owner user/device ids (NOT the caller's — the admin
        // bypass path resolves the row unscoped), plus rename detail.
        let audits = server
            .state
            .store
            .list_audit_by_device(device_id, 10)
            .await
            .expect("audit query");
        let row = audits
            .iter()
            .find(|row| row.action == "session_renamed_signed")
            .expect("signed session rename audit row");
        assert_eq!(row.user_id, "test-admin");
        assert!(row.details.contains("\"new_name\":\"new-name\""));
        assert!(row.details.contains(session_id));
        assert!(row.details.contains("\"old_name\":\"old-name\""));
    }
}

#[cfg(test)]
mod create_exec_params_tests {
    // Executable spawn parameters (cmd/args/cwd) ride the encrypted Class A
    // TYPE_CREATE from the creating browser's LOCAL intent — the HTTP create
    // must not require them (new omta omits them) while still accepting them
    // from older browsers for backwards compatibility (codex audit 2026-09-11
    // #1/#2: a plaintext HTTP copy is both a leak and a rewrite vector).
    use crate::test_utils::{api_request, test_cookie, test_server};
    use chrono::Utc;
    use omt_common::models::Device;

    async fn seed_online_device(server: &crate::test_utils::TestServer, device_id: &str) {
        let now = Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "create-target".to_string(),
                client_version: "3.54.1".to_string(),
                client_os: "linux".to_string(),
                ..omts_storage::test_support::device(device_id, "test-admin", now)
            })
            .await
            .expect("create device");
        let _rx = server.state.hub.register_client(
            device_id,
            "route-key",
            "203.0.113.10:4321",
            "3.54.1",
            "linux",
        );
    }

    async fn list_sessions(
        server: &crate::test_utils::TestServer,
        cookie: &str,
    ) -> Vec<serde_json::Value> {
        let resp = api_request(
            server,
            reqwest::Method::GET,
            "/api/v1/terminal/sessions",
            cookie,
            None,
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        resp.json::<serde_json::Value>()
            .await
            .expect("sessions JSON")
            .as_array()
            .expect("sessions array")
            .clone()
    }

    async fn create(
        server: &crate::test_utils::TestServer,
        cookie: &str,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        api_request(
            server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions",
            cookie,
            Some(body),
        )
        .await
    }

    /// 建会话成功后，从列表接口读回那一行（看实际落库的值）。
    async fn created_row(
        server: &crate::test_utils::TestServer,
        cookie: &str,
        resp: reqwest::Response,
    ) -> serde_json::Value {
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
        let created: serde_json::Value = resp.json().await.expect("created session");
        let id = created["id"].as_str().expect("session id").to_string();
        list_sessions(server, cookie)
            .await
            .into_iter()
            .find(|s| s["id"] == id.as_str())
            .expect("created row in list")
    }

    #[tokio::test]
    async fn create_without_exec_params_is_accepted_and_stores_empty() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-nocmd").await;

        // New-omta shape: device routing + display fields only.
        let body = serde_json::json!({
            "device_id": "dev-create-nocmd",
            "client_key": "route-key",
        });
        let resp = api_request(
            &server,
            reqwest::Method::POST,
            "/api/v1/terminal/sessions",
            &cookie,
            Some(&body),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
        let created: serde_json::Value = resp.json().await.expect("created session");
        let id = created["id"].as_str().expect("session id").to_string();

        let row = list_sessions(&server, &cookie)
            .await
            .into_iter()
            .find(|s| s["id"] == id.as_str())
            .expect("created row in list");
        assert_eq!(row["cmd"], "");
        assert_eq!(row["args"], "");
        assert_eq!(row["cwd"], "");
        assert_eq!(row["status"], "starting");
    }

    /// Old-browser shape: cmd / cwd present. They are stored (omta still reads
    /// them as a display fallback and as the file manager's initial directory),
    /// never used to synthesize a spawn server-side.
    #[tokio::test]
    async fn create_still_accepts_legacy_exec_params() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-legacy").await;

        let body = serde_json::json!({
            "device_id": "dev-create-legacy",
            "client_key": "route-key",
            "cmd": "bash",
            "args": "-l",
            "cwd": "/tmp",
        });
        let row = created_row(&server, &cookie, create(&server, &cookie, &body).await).await;
        assert_eq!(row["cmd"], "bash");
        assert_eq!(row["cwd"], "/tmp");
        // issue #16 W2-07: args has no reader anywhere in the repos.
        assert_eq!(row["args"], "");
    }

    #[tokio::test]
    async fn create_rejects_overlong_name_and_group_name() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-long").await;
        let base = serde_json::json!({"device_id": "dev-create-long", "client_key": "route-key"});

        // At the limit (256 characters, counted per character not per byte).
        for (field, value) in [("name", "名".repeat(256)), ("group_name", "g".repeat(256))] {
            let mut body = base.clone();
            body[field] = serde_json::json!(value);
            let resp = create(&server, &cookie, &body).await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::CREATED,
                "{field} at exactly 256 characters must be accepted"
            );
        }

        let before = list_sessions(&server, &cookie).await.len();
        for (field, value) in [
            ("name", "n".repeat(257)),
            ("name", "名".repeat(257)),
            ("group_name", "g".repeat(257)),
        ] {
            let mut body = base.clone();
            body[field] = serde_json::json!(value);
            let resp = create(&server, &cookie, &body).await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{field} over the limit must be rejected"
            );
        }
        assert_eq!(
            list_sessions(&server, &cookie).await.len(),
            before,
            "a rejected create must not leave a session row behind"
        );
    }

    #[tokio::test]
    async fn patch_rejects_overlong_group_name_before_touching_pending() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-patch-group-long").await;
        let base = serde_json::json!({"device_id": "dev-patch-group-long", "client_key": "route-key"});
        let resp = create(&server, &cookie, &base).await;
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
        let id = created_row(&server, &cookie, resp).await["id"]
            .as_str()
            .expect("session id")
            .to_string();
        async fn row_of(
            server: &crate::test_utils::TestServer,
            cookie: &str,
            id: &str,
        ) -> serde_json::Value {
            list_sessions(server, cookie)
                .await
                .into_iter()
                .find(|s| s["id"] == id)
                .expect("row in list")
        }
        async fn patch(
            server: &crate::test_utils::TestServer,
            cookie: &str,
            id: &str,
            body: serde_json::Value,
        ) -> reqwest::Response {
            let path = format!("/api/v1/terminal/sessions/{id}");
            api_request(server, reqwest::Method::PATCH, &path, cookie, Some(&body)).await
        }
        let before = row_of(&server, &cookie, &id).await;

        // Over the limit, together with a pending toggle: 400, and neither
        // the toggle nor the group name is written.
        let resp = patch(&server, &cookie, &id, serde_json::json!({"group_name": "g".repeat(257), "pending": true})).await;
        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let after = row_of(&server, &cookie, &id).await;
        assert_eq!(after["group_name"], before["group_name"]);
        assert_eq!(after["pending"], before["pending"]);

        // At the limit: accepted together with the toggle — a group can be
        // renamed to a legal name, and quick-create from it works again.
        let resp = patch(&server, &cookie, &id, serde_json::json!({"group_name": "g".repeat(256), "pending": true})).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let after = row_of(&server, &cookie, &id).await;
        assert_eq!(after["group_name"], "g".repeat(256));
        assert_eq!(after["pending"], true);
    }

    #[tokio::test]
    async fn create_rejects_malformed_client_key() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-key").await;

        for key in ["".to_string(), "a".repeat(64), "a_B.c-d".to_string()] {
            let body = serde_json::json!({"device_id": "dev-create-key", "client_key": key});
            let resp = create(&server, &cookie, &body).await;
            assert_eq!(resp.status(), reqwest::StatusCode::CREATED, "{key:?}");
        }
        for key in [
            "a".repeat(65),
            "x\ny".to_string(),
            "a b".to_string(),
            "a:b".to_string(),
            "中文".to_string(),
        ] {
            let body = serde_json::json!({"device_id": "dev-create-key", "client_key": key});
            let resp = create(&server, &cookie, &body).await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{key:?} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn create_no_longer_stores_args_and_env() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-env").await;

        let body = serde_json::json!({
            "device_id": "dev-create-env",
            "client_key": "route-key",
            "cmd": "bash",
            "args": "-i --token hunter2",
            "cwd": "/tmp",
            "env": "{\"API_TOKEN\":\"secret\"}",
        });
        let row = created_row(&server, &cookie, create(&server, &cookie, &body).await).await;
        assert_eq!(row["cmd"], "bash");
        assert_eq!(row["cwd"], "/tmp");
        assert_eq!(row["args"], "");
        assert_eq!(row["env"], "");
    }

    #[tokio::test]
    async fn create_drops_oversized_legacy_cmd_and_cwd() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        seed_online_device(&server, "dev-create-oversize").await;

        let at_limit = serde_json::json!({
            "device_id": "dev-create-oversize",
            "client_key": "route-key",
            "cmd": "c".repeat(4096),
            "cwd": "d".repeat(4096),
        });
        let row = created_row(&server, &cookie, create(&server, &cookie, &at_limit).await).await;
        assert_eq!(row["cmd"], "c".repeat(4096));
        assert_eq!(row["cwd"], "d".repeat(4096));

        let over = serde_json::json!({
            "device_id": "dev-create-oversize",
            "client_key": "route-key",
            "name": "oversized-legacy",
            "cmd": "c".repeat(4097),
            "cwd": "d".repeat(5000),
        });
        let row = created_row(&server, &cookie, create(&server, &cookie, &over).await).await;
        assert_eq!(row["name"], "oversized-legacy");
        assert_eq!(row["cmd"], "");
        assert_eq!(row["cwd"], "");
    }
}

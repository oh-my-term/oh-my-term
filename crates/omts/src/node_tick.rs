//! Multi-node heartbeat tick + drain (Phase 2, #197 design §1.2/§5).
//!
//! A dedicated 5s heartbeat stays independent of database-backed maintenance.
//! A separate tick owns cross-node reconciliation through the shared DB:
//! - node heartbeat (epoch-guarded — a miss means this process was replaced
//!   under the same node_id and must exit);
//! - device epoch self-check: local transports whose claimed
//!   `device_connections.conn_epoch` no longer matches the DB (or whose row
//!   is gone) are zombies from a takeover that happened on ANOTHER node —
//!   evict with handoff-first ordering (P1-2);
//! - browser credential re-check: browsers were authenticated once at
//!   connect; a revocation performed on any node must close them here
//!   within one tick (P0-2);
//! - TTL sweep rotation (one ephemeral table per tick, amortized);
//! - config_version watch (Phase-3 reconciliation anchor; v1 just logs).

use crate::server::AppState;
use futures_util::{stream, StreamExt};
use omt_common::message::TerminalMessage;
use omt_common::proto::terminal_msg_to_frame;
use std::sync::Arc;
use std::time::Duration;

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Shared deadline for publishing drain status, handing off and waiting for disconnects.
const DRAIN_WAIT: Duration = Duration::from_secs(60);
/// How long drain/migrate waits for a device's ownership row to flip to the
/// target node before falling back to the browser re-query path (P1-3).
const OWNERSHIP_FLIP_WAIT: Duration = Duration::from_secs(8);

/// Publish liveness independently of potentially slow maintenance queries.
pub async fn run_heartbeat_tick(state: &Arc<AppState>) {
    let draining = state.draining.load(std::sync::atomic::Ordering::Relaxed);
    match state
        .store
        .heartbeat_node(
            state.node_id,
            state.boot_epoch,
            draining,
            omt_common::version::PROJECT,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            // Rows are never deleted, so the only cause is another process
            // registering the same node_id — a real config error. Exit
            // loudly instead of split-braining.
            tracing::error!(
                "node heartbeat epoch mismatch: node_id={} boot_epoch={} was replaced \
                 (another process registered the same node_id?) — exiting",
                state.node_id,
                state.boot_epoch
            );
            std::process::exit(1);
        }
        Err(e) => {
            // Transient DB trouble: retry next tick. Do NOT exit — a DB blip
            // must not take nodes down (and must not be distinguishable
            // from the epoch case above, which is why the miss is fatal).
            tracing::warn!("node heartbeat failed (transient?): {e}");
        }
    }
}

pub async fn run_maintenance_tick(
    state: &Arc<AppState>,
    sweep_slot: &mut u32,
    last_config_version: &mut u64,
) {
    // ---- device epoch self-check ----
    let locals = state.hub.client_epoch_snapshot();
    if !locals.is_empty() {
        let ids: Vec<String> = locals.iter().map(|(d, _, _, _)| d.clone()).collect();
        if let Ok(epochs) = state.store.device_epochs(&ids).await {
            for (device_id, client_key, epoch, snapshot_tx) in locals {
                // A missing row is as much a mismatch as an overwritten one.
                if epochs.get(&device_id) != Some(&epoch) {
                    tracing::warn!(
                        "evicting stale transport for device {} (local epoch {}, db {:?}) — \
                         taken over elsewhere",
                        device_id,
                        epoch,
                        epochs.get(&device_id)
                    );
                    // The snapshot's weak handle upgrades only while that
                    // registration's channel still has a strong ref (the hub
                    // entry holds one) — the eviction then re-verifies the
                    // identity under the lock, so a replacement that landed
                    // during the DB `.await` is never the one evicted.
                    let snapshot_tx = snapshot_tx.upgrade();
                    state
                        .hub
                        .evict_stale_client(&device_id, &client_key, snapshot_tx.as_ref());
                }
            }
        }
    }

    // ---- browser credential re-check (P0-2) ----
    let browsers = state.hub.verified_browser_snapshot();
    let mut credential_ok_conns: Vec<(String, String)> = Vec::new();
    if !browsers.is_empty() {
        let mut user_ids: Vec<String> = browsers.iter().map(|b| b.2.clone()).collect();
        user_ids.sort_unstable();
        user_ids.dedup();
        let users = match state.store.user_auth_states(&user_ids).await {
            Ok(users) => Some(users),
            Err(e) => {
                tracing::warn!("browser credential re-check failed: {e}");
                None
            }
        };
        for (session_id, conn_id, user_id, expected_role, expected_auth_version) in browsers {
            let Some(users) = users.as_ref() else {
                continue;
            };
            let ok = matches!(users.get(&user_id),
                Some(u) if u.status == "active"
                    && u.role == expected_role
                    && u.auth_version == expected_auth_version);
            if !ok {
                tracing::info!(
                    "closing browser conn {} on session {}: auth no longer current \
                     (revoked/changed on another node)",
                    conn_id,
                    session_id
                );
                state.hub.unregister_browser(&session_id, &conn_id);
            } else {
                // §5.6 (#210): this conn's credentials just re-verified —
                // renew its P2P grant lease so the SIGNAL gate and the
                // omtc-local expiry stay anchored to live credentials.
                credential_ok_conns.push((session_id, conn_id));
            }
        }
        state.hub.renew_p2p_grants(&credential_ok_conns);
    }

    // A revoke can land on ANY node. Inspect both device and owner status,
    // and retain the registration identity across the asynchronous lookup.
    let devices = state.hub.client_registration_snapshot();
    let mut ids: Vec<String> = devices.iter().map(|d| d.0.clone()).collect();
    ids.sort_unstable();
    ids.dedup();
    match state.store.device_auth_states(&ids).await {
        Ok(verdicts) => {
            for (device_id, client_key, _, snapshot_tx) in devices {
                if verdicts.get(&device_id) != Some(&true) {
                    if let Some(tx) = snapshot_tx.upgrade() {
                        tracing::info!(
                            "closing device transport {device_id}: device or owner no longer active"
                        );
                        state
                            .hub
                            .disconnect_client_if_current(&device_id, &client_key, &tx);
                    }
                }
            }
        }
        Err(e) => tracing::warn!("device authorization re-check failed: {e}"),
    }

    // ---- terminal output activity debounce ----
    // A 5s node tick gives the 15s quiet threshold at most 5s of scheduling
    // slack while avoiding one timer task per terminal session.
    state.hub.sweep_session_activity(&state.store).await;

    // ---- #208 P2P STATE reconciliation ----
    // omtc re-asserts active viewers every 30s; silence past the stale
    // window means the reporting path died — demote to relay delivery
    // instead of keep filtering broadcasts into a black hole.
    state.hub.sweep_stale_p2p_states();

    // ---- TTL sweep rotation: one table per tick ----
    match *sweep_slot % 2 {
        0 => {
            if let Err(e) = state.store.sweep_expired_oauth_states().await {
                tracing::debug!("oauth_states sweep: {e}");
            }
        }
        _ => {
            if let Err(e) = state.store.sweep_expired_login_tickets().await {
                tracing::debug!("login_tickets sweep: {e}");
            }
        }
    }
    *sweep_slot = sweep_slot.wrapping_add(1);

    // ---- config version watch ----
    if let Ok(v) = state.store.get_config_version().await {
        if v != *last_config_version {
            tracing::info!("config version changed: {} -> {}", last_config_version, v);
            *last_config_version = v;
        }
    }
}

pub(crate) fn hint_reconnect(state: &AppState, device_id: &str, key: &str, target: u16) -> bool {
    terminal_msg_to_frame(&TerminalMessage {
        msg_type: "reconnect_hint".to_string(),
        device_id: device_id.to_owned(),
        node_id: target as i32,
        ..Default::default()
    })
    .is_ok_and(|frame| state.hub.send_to_client(device_id, key, frame).is_ok())
}

/// Sending moved before the target claims ownership bounces the browser back.
pub(crate) async fn move_browsers_after_claim(
    state: &AppState,
    device_id: &str,
    target: u16,
) -> Option<usize> {
    tokio::time::timeout(OWNERSHIP_FLIP_WAIT, async {
        while !matches!(state.store.live_device_route(device_id).await, Ok(Some(route)) if route.node_id == target && route.online) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .ok()?;

    let mut moved = 0;
    if let Ok(sessions) = state
        .store
        .list_terminal_sessions_by_device(device_id)
        .await
    {
        for ts in sessions {
            let frame = terminal_msg_to_frame(&TerminalMessage {
                msg_type: "moved".to_string(),
                session_id: ts.id.clone(),
                node_id: target as i32,
                ..Default::default()
            });
            if frame.is_ok_and(|frame| state.hub.send_to_browser(&ts.id, frame).is_ok()) {
                moved += 1;
            }
        }
    }
    Some(moved)
}

pub(super) async fn handoff_connected_clients(state: &AppState, target: u16) {
    // Notify everyone before a slow claim can occupy a database worker.
    let mut clients = state.hub.connected_client_keys();
    clients.retain(|(device, key)| hint_reconnect(state, device, key, target));
    stream::iter(clients)
        .for_each_concurrent(4, |(device_id, _)| async move {
            if move_browsers_after_claim(state, &device_id, target)
                .await
                .is_none()
            {
                tracing::warn!(
                    "drain: {device_id} did not move to node {target} within {OWNERSHIP_FLIP_WAIT:?}; browsers will re-query",
                );
            }
        })
        .await;
}

/// Admin-triggered drain exits the process. SIGTERM lets graceful shutdown finish.
pub async fn drain_node(state: &Arc<AppState>, exit_when_done: bool) {
    if tokio::time::timeout(DRAIN_WAIT, drain_transports(state))
        .await
        .is_err()
    {
        tracing::warn!(
            "drain: deadline {DRAIN_WAIT:?} reached with {} transport(s) still connected",
            state.hub.connected_client_count()
        );
    }
    if exit_when_done {
        std::process::exit(0);
    }
}

async fn drain_transports(state: &AppState) {
    state
        .draining
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = state
        .store
        .heartbeat_node(
            state.node_id,
            state.boot_epoch,
            true,
            omt_common::version::PROJECT,
        )
        .await;

    let target = state
        .store
        .pick_reconnect_target(state.node_id)
        .await
        .unwrap_or(None);
    let Some(target) = target else {
        tracing::info!("drain: no candidate target node — skipping handoff (single-node stop)");
        return;
    };
    tracing::info!("drain: directing devices to node {}", target);

    handoff_connected_clients(state, target).await;

    while state.hub.connected_client_count() != 0 {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    tracing::info!("drain: all transports vacated");
}

#[cfg(test)]
mod authorization_tests {
    use super::*;

    #[tokio::test]
    async fn issue11_revocation_from_another_store_disconnects_existing_transport() {
        let node_b = crate::test_utils::test_server().await;
        let now = chrono::Utc::now();
        let device = omt_common::models::Device {
            name: "device".into(),
            registration_token_hash: "reg".into(),
            device_token_hash: "token".into(),
            ..omts_storage::test_support::device("revoked-on-another-node", "test-admin", now)
        };
        node_b.state.store.create_device(&device).await.unwrap();
        let mut rx = node_b
            .state
            .hub
            .register_client(&device.id, "key", "", "", "");
        let mut sweep = 0;
        let mut version = 0;
        run_maintenance_tick(&node_b.state, &mut sweep, &mut version).await;
        assert!(node_b.state.hub.has_client_connected(&device.id));

        // Separate pool, as on a peer node: no access to B's in-memory hub.
        let node_a = omts_storage::Store::connect(&node_b.db.dsn())
            .await
            .unwrap();
        node_a
            .revoke_device("test-admin", &device.id)
            .await
            .unwrap();
        run_maintenance_tick(&node_b.state, &mut sweep, &mut version).await;
        assert!(!node_b.state.hub.has_client_connected(&device.id));
        assert!(rx.recv().await.is_none(), "existing write pump must close");
    }

    #[test]
    fn issue11_authorization_snapshot_does_not_disconnect_replacement() {
        let hub = crate::ws_relay::RelayHub::new();
        let _old_rx = hub.register_client("device", "key", "", "", "");
        let old = hub
            .client_registration_snapshot()
            .pop()
            .unwrap()
            .3
            .upgrade()
            .unwrap();
        let mut new_rx = hub.register_client("device", "key", "", "", "");
        hub.disconnect_client_if_current("device", "key", &old);
        assert!(hub.has_client_connected("device"));
        assert!(matches!(
            new_rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

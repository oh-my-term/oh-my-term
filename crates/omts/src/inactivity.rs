//! Inactivity account cleanup (#28): auto-disable accounts that have not
//! completed a login in N days, delete them (with all associated data) M
//! days after the disable if they never came back. Built for
//! open-registration instances (public-us); private deployments leave it
//! off. Whitelisted users (`users.inactivity_exempt`) and admins are
//! exempt from both passes.
//!
//! The lifecycle state lives in `users`: `status='disabled_inactive'` +
//! `disabled_at` (see `omts-storage` for the transactions — recovery rides
//! `complete_login` on the login path, deletion re-verifies eligibility
//! under the row lock in the same transaction as the cascade).

use std::sync::Arc;

use crate::server::AppState;

pub use crate::state::InactivityConfig;

/// The machine-readable denial code carried on the device-facing HTTP
/// surfaces (#28): `X-OMT-Error` on the WS handshake 403 and the JSON
/// body of the device-API middleware 403. omtc matches these exact
/// header values — never a human-readable phrase — to decide between
/// the inactive backoff ladder and ordinary reconnect backoff.
pub const ERR_ACCOUNT_INACTIVE: &str = "account_inactive";
pub const ERR_DEVICE_INACTIVE: &str = "device_inactive";

/// Response header carrying the denial code. Headers (unlike bodies)
/// survive into tungstenite's handshake `Error::Http` intact even when
/// the response arrives in several TCP segments.
pub const ERROR_HEADER: &str = "X-OMT-Error";

/// Periodic sweep: disable pass, then delete pass. Safe to run on every
/// node of a multi-node deployment — both passes decide under row locks,
/// and the conditional UPDATE means a concurrent twin does nothing.
pub fn spawn_sweep(state: Arc<AppState>) {
    let cfg = state.config.inactivity.clone();
    if !cfg.enabled {
        tracing::info!("inactivity sweep disabled (OMT_INACTIVITY_ENABLED unset)");
        return;
    }
    tracing::info!(
        "inactivity sweep enabled: disable after {}d without a login, delete {}d after that, every {}s",
        cfg.disable_days,
        cfg.delete_days,
        cfg.sweep_interval_secs
    );
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            cfg.sweep_interval_secs.max(1),
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await; // the first tick fires immediately; skip it
        loop {
            interval.tick().await;
            if let Err(e) = run_pass(&state).await {
                tracing::error!("inactivity sweep pass failed: {e}");
            }
        }
    });
}

async fn run_pass(state: &Arc<AppState>) -> Result<(), omts_storage::StorageError> {
    let cfg = &state.config.inactivity;
    let disable_cutoff = chrono::Utc::now() - chrono::Duration::days(cfg.disable_days as i64);
    let disabled = state.store.sweep_disable_inactive(disable_cutoff).await?;
    if !disabled.is_empty() {
        for user_id in &disabled {
            tracing::info!(user_id = %user_id, "inactivity: auto-disabled account");
            state.derp_hub.revoke_user_nodes(user_id);
        }
        crate::metrics::inc_inactivity_disables(disabled.len());
    }

    let delete_cutoff = chrono::Utc::now() - chrono::Duration::days(cfg.delete_days as i64);
    // Candidates under the disable threshold only; the per-user
    // transaction re-verifies eligibility under the row lock.
    let candidates = state.store.sweep_delete_candidates(delete_cutoff).await?;
    for user_id in candidates {
        // Device ids before the cascade removes the rows (teardown wants
        // them; after deletion they are unrecoverable from the DB).
        let device_ids = state.store.device_ids_for_user(&user_id).await?;
        let stats = state
            .store
            .sweep_delete_inactive(&user_id, delete_cutoff)
            .await?;
        if let Some(stats) = stats {
            tracing::info!(
                user_id = %user_id,
                devices = stats.devices,
                sessions = stats.terminal_sessions,
                "inactivity: deleted unrecovered account"
            );
            crate::metrics::inc_inactivity_deletes();
            // Runtime cleanup on THIS node mirrors the self-service
            // deletion path (browsers, remote-debug sessions, device
            // connections); other nodes converge via the periodic
            // device-owner status re-check (their connections fail it
            // once the user row is gone).
            state.hub.disconnect_browsers_for_user(&user_id);
            state.derp_hub.revoke_user_nodes(&user_id);
            state.remote_debug.remove_sessions_for_user(&user_id);
            for device_id in &device_ids {
                state.hub.disconnect_client(device_id);
            }
        }
    }
    Ok(())
}

/// Park a one-shot recovery hint right after `complete_login` reports a
/// recovered account (#28): which of the user's devices were offline at
/// disable time, so omta can tell the user which machines need
/// `omtc resume`. Deliberately advisory — "possibly offline", not "the
/// agent exited": never-connected devices and old omtc builds without
/// the exit marker also show up here.
pub async fn park_recovery_hint(
    state: &AppState,
    user_id: &str,
    disabled_at: Option<chrono::DateTime<chrono::Utc>>,
) {
    let devices = match state.store.list_devices(user_id).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(user_id = %user_id, "recovery hint: device lookup failed: {e}");
            return;
        }
    };
    let hint = serde_json::json!({
        "disabled_at": disabled_at.map(|t| t.to_rfc3339()),
        "generated_at": chrono::Utc::now().to_rfc3339(),
        // Advisory list: devices that were offline BEFORE the account was
        // disabled (last_seen_at predates it) and are not connected to
        // this hub right now. Multi-node deployments may see a device
        // connected elsewhere — the copy explicitly says "possibly", so
        // we do not pay a cross-node probe for a hint.
        "devices": devices
            .iter()
            .filter(|d| match disabled_at {
                Some(cut) => d.last_seen_at < cut,
                None => true,
            })
            .filter(|d| !state.hub.is_client_connected(&d.id))
            .map(|d| serde_json::json!({
                "device_id": d.id,
                "device_name": d.name,
                "last_seen_at": d.last_seen_at,
            }))
            .collect::<Vec<_>>(),
    });
    if hint["devices"]
        .as_array()
        .map(|a| a.is_empty())
        .unwrap_or(true)
    {
        return;
    }
    if let Err(e) = state
        .store
        .set_pending_recovery_hint(user_id, &hint.to_string())
        .await
    {
        tracing::warn!(user_id = %user_id, "recovery hint: park failed: {e}");
    }
}

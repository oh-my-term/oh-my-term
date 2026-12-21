//! Multi-node ownership + shared-state contract tests (Phase 2, issue #197).
//!
//! These pin the invariants the design doc calls out by name:
//! - `two_nodes_boot_concurrently` — ODKU registration + both heartbeats live
//! - `stale_epoch_cannot_overwrite` — a replaced connection's writes
//!   (disconnect/release/refresh) must not roll back the new ownership
//! - `idle_device_stays_online` — no dedicated device heartbeat exists;
//!   liveness rides on any inbound frame, and the 75s window must not
//!   misjudge a device whose last refresh is recent
//! - one-shot semantics for oauth states / login tickets, lease exclusivity

use super::multi_node::*;
use super::*;

use crate::test_support::test_store as new_test_store;

#[tokio::test]
async fn config_pair_never_combines_two_distinct_revisions() {
    let (reader, db) = new_test_store().await;
    let writer = Store::connect(&db.dsn()).await.unwrap();
    let policy_a = [("master", "1".into()), ("method", "0".into())];
    let policy_b = [("master", "0".into()), ("method", "1".into())];
    writer.set_configs(&policy_a).await.unwrap();
    let ((), ()) = tokio::join!(
        async {
            for _ in 0..20 {
                writer.set_configs(&policy_b).await.unwrap();
                writer.set_configs(&policy_a).await.unwrap();
            }
        },
        async {
            for _ in 0..40 {
                assert!(!reader.config_pair_enabled("master", "method").await.unwrap());
            }
        },
    );
    writer.set_config("method", "1").await.unwrap();
    assert!(reader.config_pair_enabled("master", "method").await.unwrap());
    assert!(!reader.config_pair_enabled("master", "missing").await.unwrap());
}

#[tokio::test]
async fn issue11_disconnected_device_never_reuses_a_transport_epoch() {
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "device", "owner").await;
    let old = store
        .claim_device_connection("device", 1, "", "", "")
        .await
        .unwrap();
    assert!(store
        .release_device_connection("device", old)
        .await
        .unwrap());
    let new = store
        .claim_device_connection("device", 2, "", "", "")
        .await
        .unwrap();
    assert_eq!(new, old + 1);
    assert!(!store
        .release_device_connection("device", old)
        .await
        .unwrap());
    assert!(!store.refresh_device_last_seen("device", old).await.unwrap());
    assert_eq!(
        store
            .get_device_route("device")
            .await
            .unwrap()
            .unwrap()
            .conn_epoch,
        new
    );
}

#[tokio::test]
async fn issue11_status_write_checks_shared_ownership_even_if_old_node_still_thinks_it_owns_it() {
    let (old_node, db) = new_test_store().await;
    crate::test_support::create_device_for_test(&old_node, "device", "owner").await;
    let now = Utc::now();
    old_node
        .create_terminal_session(&TerminalSession {
            name: String::new(),
            cmd: String::new(),
            args: String::new(),
            env: String::new(),
            ..crate::test_support::session("session", "owner", "device", now)
        })
        .await
        .unwrap();
    let old = old_node
        .claim_device_connection("device", 1, "", "", "")
        .await
        .unwrap();
    let new_node = Store::connect(&db.dsn()).await.unwrap();
    let new = new_node
        .claim_device_connection("device", 2, "", "", "")
        .await
        .unwrap();
    assert!(new_node
        .update_terminal_status_for_connection("session", "device", new, "exited", 0)
        .await
        .unwrap());
    // The old handler may already have passed its in-memory check, then
    // resumed from an await only after the peer committed the new state.
    assert!(!old_node
        .update_terminal_status_for_connection("session", "device", old, "running", 0)
        .await
        .unwrap());
    assert_eq!(
        old_node
            .get_terminal_session_unscoped("session")
            .await
            .unwrap()
            .status,
        "exited"
    );
    assert!(!old_node
        .update_terminal_status_for_connection("session", "foreign", new, "running", 0)
        .await
        .unwrap());
    old_node.revoke_device("owner", "device").await.unwrap();
    assert!(!new_node
        .update_terminal_status_for_connection("session", "device", new, "running", 0)
        .await
        .unwrap());
}

// ---------------------------------------------------------------------------
// nodes registry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_nodes_boot_concurrently() {
    let (store, _db) = new_test_store().await;
    // Concurrent registration (spawned so the ODKU races actually overlap).
    let a = {
        let store = store.clone();
        tokio::spawn(async move { store.register_node(1, "n1", ":7444", "3.58.0").await })
    };
    let b = {
        let store = store.clone();
        tokio::spawn(async move { store.register_node(2, "n2", ":7444", "3.58.0").await })
    };
    let (ea, eb) = (a.await.unwrap(), b.await.unwrap());
    assert_eq!(ea.unwrap(), 0, "fresh node registers at epoch 0");
    assert_eq!(eb.unwrap(), 0);

    // Both heartbeats stay alive after the other registered.
    assert!(store.heartbeat_node(1, 0, false, "3.58.0").await.unwrap());
    assert!(store.heartbeat_node(2, 0, false, "3.58.0").await.unwrap());
    let nodes = store.list_nodes().await.unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|n| n.state == "active"));

    // Re-registration of the same node_id bumps the epoch — the old
    // process's epoch-guarded heartbeat starts missing.
    let new_epoch = store
        .register_node(1, "n1-restarted", ":7444", "3.58.1")
        .await
        .unwrap();
    assert_eq!(new_epoch, 1);
    assert!(
        !store.heartbeat_node(1, 0, false, "3.58.0").await.unwrap(),
        "old epoch heartbeat must miss after re-registration"
    );
    assert!(store.heartbeat_node(1, 1, false, "3.58.1").await.unwrap());
}

#[tokio::test]
async fn nodes_rows_are_never_swept_and_dead_nodes_lose_their_devices() {
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "dev-1", "owner").await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();
    store
        .claim_device_connection("dev-1", 1, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();
    assert!(store.device_is_online("dev-1").await.unwrap());

    // Simulate the owner dying: age the heartbeat past the TTL. The row is
    // NOT deleted (design: rows linger) — the liveness join excludes it.
    sqlx::query("UPDATE nodes SET last_heartbeat = NOW(3) - INTERVAL 60 SECOND")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        !store.device_is_online("dev-1").await.unwrap(),
        "device on a dead node is offline (row still present)"
    );
    assert_eq!(store.live_device_route("dev-1").await.unwrap(), None);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nodes")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(n, 1, "nodes rows are never deleted");
}

#[tokio::test]
async fn reconnect_target_skips_self_and_dead_nodes() {
    let (store, _db) = new_test_store().await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();
    assert_eq!(store.pick_reconnect_target(1).await.unwrap(), None);
    store.register_node(2, "n2", ":7444", "v").await.unwrap();
    assert_eq!(store.pick_reconnect_target(1).await.unwrap(), Some(2));
    // n2 goes stale → no target left.
    sqlx::query("UPDATE nodes SET last_heartbeat = NOW(3) - INTERVAL 60 SECOND WHERE node_id = 2")
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(store.pick_reconnect_target(1).await.unwrap(), None);
}

// ---------------------------------------------------------------------------
// device_connections ownership
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stale_epoch_cannot_overwrite() {
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "dev-1", "owner").await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();
    store.register_node(2, "n2", ":7444", "v").await.unwrap();

    let e1 = store
        .claim_device_connection("dev-1", 1, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();
    assert_eq!(e1, 1);
    // The device reconnects on node 2 — epoch bumps, ownership moves.
    let e2 = store
        .claim_device_connection("dev-1", 2, "10.0.0.9", "3.58.0", "linux")
        .await
        .unwrap();
    assert_eq!(e2, 2);

    // Old connection's epoch-guarded writes must all miss.
    assert!(
        !store.release_device_connection("dev-1", e1).await.unwrap(),
        "stale disconnect must not delete the new ownership row"
    );
    assert!(
        !store.refresh_device_last_seen("dev-1", e1).await.unwrap(),
        "stale refresh must not bump last_seen"
    );
    // The new connection's writes land.
    assert!(store.refresh_device_last_seen("dev-1", e2).await.unwrap());
    assert!(store.device_is_online("dev-1").await.unwrap());

    // Epoch self-check input: map carries the new epoch; a missing row is
    // expressed by absence (caller treats absence as mismatch).
    let epochs = store
        .device_epochs(&["dev-1".to_string(), "dev-gone".to_string()])
        .await
        .unwrap();
    assert_eq!(epochs.get("dev-1"), Some(&2i64));
    assert!(!epochs.contains_key("dev-gone"));

    // New connection disconnects → row gone → device offline.
    assert!(store.release_device_connection("dev-1", e2).await.unwrap());
    assert!(!store.device_is_online("dev-1").await.unwrap());
    assert!(store.get_device_route("dev-1").await.unwrap().is_none());
}

#[tokio::test]
async fn concurrent_claims_of_one_device_yield_unique_epochs() {
    // Issue #197 review P1: the epoch read-back used to happen OUTSIDE the
    // upsert transaction, so two racing claims could both read the same
    // epoch and both pass every epoch guard afterwards. Inside the
    // transaction the ODKU's row lock serializes the bumps, so every racing
    // claimer must come back with its OWN epoch.
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "dev-race", "owner").await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();

    let mut handles = Vec::new();
    for i in 0..12 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .claim_device_connection("dev-race", 1, &format!("10.0.0.{i}"), "3.58.0", "linux")
                .await
        }));
    }
    let mut epochs = Vec::new();
    for handle in handles {
        epochs.push(handle.await.unwrap().unwrap());
    }
    epochs.sort_unstable();
    let unique: std::collections::HashSet<i64> = epochs.iter().copied().collect();
    assert_eq!(
        unique.len(),
        epochs.len(),
        "duplicate epochs among racing claims: {epochs:?}"
    );
    // First claim inserts at 1, each serialized bump adds one — the full
    // contiguous range proves no claim ever observed another's epoch.
    assert_eq!(epochs, (1..=12).collect::<Vec<i64>>(), "epochs: {epochs:?}");
}

#[tokio::test]
async fn concurrent_registrations_of_one_node_yield_unique_epochs() {
    // Same contract for the nodes registry (issue #197 review P1): racing
    // registrations of the SAME node_id must each learn their own
    // boot_epoch, or two processes would both believe they own the node.
    let (store, _db) = new_test_store().await;

    let mut handles = Vec::new();
    for i in 0..8 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .register_node(1, &format!("n1-{i}"), ":7444", "v")
                .await
        }));
    }
    let mut epochs = Vec::new();
    for handle in handles {
        epochs.push(handle.await.unwrap().unwrap());
    }
    epochs.sort_unstable();
    let unique: std::collections::HashSet<i64> = epochs.iter().copied().collect();
    assert_eq!(
        unique.len(),
        epochs.len(),
        "duplicate boot_epochs among racing registrations: {epochs:?}"
    );
    assert_eq!(epochs, (0..=7).collect::<Vec<i64>>(), "epochs: {epochs:?}");
}

#[tokio::test]
async fn idle_device_stays_online() {
    // P0-1 pin: there is no device-level heartbeat — liveness rides on
    // any inbound frame (in production the Pong of the 30s ping). A device
    // that refreshed "one ping ago" (30s) is online; one that missed two
    // pings (75s+) is offline.
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "dev-idle", "owner").await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();
    store
        .claim_device_connection("dev-idle", 1, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();

    // One ping interval since last refresh → still online.
    crate::test_support::age_device_connection(&store, "dev-idle", 30).await;
    assert!(
        store.device_is_online("dev-idle").await.unwrap(),
        "30s-old refresh (one ping period) must still count as online"
    );

    // Past the window (two lost pings + change) → offline.
    crate::test_support::age_device_connection(&store, "dev-idle", 76).await;
    assert!(
        !store.device_is_online("dev-idle").await.unwrap(),
        "76s-old refresh must count as offline"
    );

    assert_eq!(
        store.live_device_route("dev-idle").await.unwrap(),
        Some(LiveDeviceRoute {
            node_id: 1,
            online: false
        })
    );

    // The bulk path used by the list handlers agrees with the single path.
    let online = store
        .online_devices(&["dev-idle".to_string()])
        .await
        .unwrap();
    assert!(online.is_empty());

    // Only node 2 ever has a fresh connection. A split read could report
    // node 1 with the freshness sampled after the takeover.
    store.register_node(2, "peer", ":7445", "v").await.unwrap();
    tokio::join!(
        async {
            for _ in 0..10 {
                for (node, age) in [(2, 0), (1, 76)] {
                    sqlx::query(
                        "UPDATE device_connections SET node_id = ?, last_seen_at = NOW(3) - INTERVAL ? SECOND \
                         WHERE device_id = 'dev-idle'",
                    )
                    .bind(node)
                    .bind(age)
                    .execute(store.pool())
                    .await
                    .unwrap();
                }
            }
        },
        async {
            for _ in 0..20 {
                let route = store.live_device_route("dev-idle").await.unwrap().unwrap();
                assert_eq!(route.online, route.node_id == 2, "{route:?}");
            }
        }
    );
}

#[tokio::test]
async fn online_devices_joins_owner_liveness() {
    let (store, _db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "dev-a", "owner").await;
    crate::test_support::create_device_for_test(&store, "dev-b", "owner").await;
    store.register_node(1, "n1", ":7444", "v").await.unwrap();
    store.register_node(2, "n2", ":7444", "v").await.unwrap();
    store
        .claim_device_connection("dev-a", 1, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();
    store
        .claim_device_connection("dev-b", 2, "127.0.0.1", "3.58.0", "macos")
        .await
        .unwrap();
    let online = store
        .online_devices(&[
            "dev-a".to_string(),
            "dev-b".to_string(),
            "dev-c".to_string(),
        ])
        .await
        .unwrap();
    assert_eq!(online.len(), 2);
    assert_eq!(online["dev-a"].node_id, 1);
    assert_eq!(online["dev-a"].client_os, "linux");
    assert_eq!(online["dev-b"].node_id, 2);
    assert!(!online.contains_key("dev-c"));
}

// ---------------------------------------------------------------------------
// oauth_states / login_tickets (one-shot)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oauth_state_is_single_use_and_kind_scoped() {
    let (store, _db) = new_test_store().await;
    let payload = OAuthStatePayload {
        user_id: "user-1".into(),
        provider_id: Some("github".into()),
        auth_version: Some(7),
        external_username: None,
        flow_nonce: None,
    };
    store
        .put_oauth_state("link", "state-abc", &payload, Duration::from_secs(600))
        .await
        .unwrap();
    let taken = store.take_oauth_state("link", "state-abc").await.unwrap();
    assert_eq!(taken.as_ref().unwrap().user_id, "user-1");
    assert_eq!(
        taken.as_ref().unwrap().provider_id.as_deref(),
        Some("github")
    );
    // Single use.
    assert!(store
        .take_oauth_state("link", "state-abc")
        .await
        .unwrap()
        .is_none());
    // Kind scoping: same key in another bucket is a different entry.
    store
        .put_oauth_state(
            "init",
            "state-abc",
            &OAuthStatePayload {
                user_id: "user-2".into(),
                provider_id: None,
                auth_version: None,
                external_username: None,
                flow_nonce: None,
            },
            Duration::from_secs(300),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .take_oauth_state("init", "state-abc")
            .await
            .unwrap()
            .unwrap()
            .user_id,
        "user-2"
    );
    // Unknown key.
    assert!(store
        .take_oauth_state("link", "state-nope")
        .await
        .unwrap()
        .is_none());
    // Expired entry consumes to None and is swept.
    store
        .put_oauth_state("link", "state-old", &payload, Duration::from_secs(0))
        .await
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(store
        .take_oauth_state("link", "state-old")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        store.sweep_expired_oauth_states().await.unwrap(),
        0,
        "take already removed the row"
    );
}

/// issue #16 W1-01 step 2: the exchange handler reads a state's exchange
/// mode before deciding who may spend it. That read must never spend.
#[tokio::test]
async fn oauth_state_peek_reads_without_consuming() {
    let (store, _db) = new_test_store().await;
    let payload = OAuthStatePayload {
        user_id: r#"{"provider_id":"github","exchange_mode":"shell"}"#.into(),
        provider_id: None,
        auth_version: None,
        external_username: None,
        flow_nonce: None,
    };
    // Unknown: nothing to read.
    assert!(store
        .peek_oauth_state("init", "state-none")
        .await
        .unwrap()
        .is_none());

    store
        .put_oauth_state("init", "state-peek", &payload, Duration::from_secs(600))
        .await
        .unwrap();
    // Repeated peeks keep answering, and the row is still takeable after.
    for _ in 0..2 {
        let seen = store
            .peek_oauth_state("init", "state-peek")
            .await
            .unwrap();
        assert!(seen.is_some(), "peek must not consume: the row is there to be read");
        assert_eq!(seen.unwrap().user_id, payload.user_id);
    }
    // Kind scoping applies to reads as well.
    assert!(store
        .peek_oauth_state("link", "state-peek")
        .await
        .unwrap()
        .is_none());
    let taken = store
        .take_oauth_state("init", "state-peek")
        .await
        .unwrap()
        .expect("a peek must not consume the row");
    assert_eq!(taken.user_id, payload.user_id);
    assert!(store
        .peek_oauth_state("init", "state-peek")
        .await
        .unwrap()
        .is_none());

    // An expired row reads as absent and is left to the sweep.
    store
        .put_oauth_state("init", "state-old", &payload, Duration::from_secs(0))
        .await
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(store
        .peek_oauth_state("init", "state-old")
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.sweep_expired_oauth_states().await.unwrap(), 1);
}

#[tokio::test]
async fn login_ticket_single_use_and_expired() {
    let (store, _db) = new_test_store().await;
    store
        .create_login_ticket(
            "ticket-raw-1",
            "user-1",
            "admin",
            3,
            Duration::from_secs(300),
        )
        .await
        .unwrap();
    let id = store
        .consume_login_ticket("ticket-raw-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(id.user_id, "user-1");
    assert_eq!(id.role, "admin");
    assert_eq!(id.auth_version, 3);
    // Single use; wrong ticket unknown.
    assert!(store
        .consume_login_ticket("ticket-raw-1")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .consume_login_ticket("ticket-raw-2")
        .await
        .unwrap()
        .is_none());
    // Expired.
    store
        .create_login_ticket("ticket-old", "user-1", "admin", 0, Duration::from_secs(0))
        .await
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(store
        .consume_login_ticket("ticket-old")
        .await
        .unwrap()
        .is_none());
    assert!(store.sweep_expired_login_tickets().await.unwrap() >= 1);
}

// ---------------------------------------------------------------------------
// e2e leases

#[tokio::test]
async fn e2e_renewal_does_not_follow_reacquisition_by_same_holder() {
    let (store, db) = new_test_store().await;
    let other_node = Store::connect(&db.dsn()).await.unwrap();
    let ttl = Duration::from_secs(60);
    let first = store.e2e_acquire("lane", ttl).await.unwrap();
    // MySQL stores DATETIME(3), rounding sub-millisecond values on insert.
    let stored_first = store.e2e_current_lease().await.unwrap().unwrap();
    let renewed = other_node
        .e2e_renew("lane", &first.lease_id, ttl)
        .await
        .unwrap();
    store.e2e_release("lane", &first.lease_id).await.unwrap();
    let replacement = store.e2e_acquire("lane", ttl).await.unwrap();
    assert_eq!(renewed.lease_id, first.lease_id);
    assert_eq!(renewed.issued_at, stored_first.issued_at);
    assert_ne!(renewed.lease_id, replacement.lease_id);

    let stale = other_node.e2e_renew("lane", &first.lease_id, ttl).await;
    assert!(
        matches!(stale, Err(RenewLeaseError::Held(lease)) if lease.lease_id == replacement.lease_id)
    );
    assert_eq!(
        store.e2e_current_lease().await.unwrap().unwrap().lease_id,
        replacement.lease_id
    );
}
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_lease_exclusivity_across_stores() {
    let (store, _db) = new_test_store().await;
    // A second Store on the SAME database = another node's view.
    let store2 = Store::connect_with(_db.connect_options()).await.unwrap();

    let lease = store
        .e2e_acquire("alice", Duration::from_secs(1800))
        .await
        .unwrap();
    match store2
        .e2e_acquire("bob", Duration::from_secs(1800))
        .await
        .unwrap_err()
    {
        AcquireLeaseError::Held(h) => {
            assert_eq!(h.lease_id, lease.lease_id);
            assert_eq!(h.holder, "alice");
        }
        other => panic!("expected Held, got {other:?}"),
    }

    // Renew from the other node (same holder) extends; a stale id is Held.
    let renewed = store2
        .e2e_renew("alice", &lease.lease_id, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(renewed.lease_id, lease.lease_id);
    match store
        .e2e_renew("alice", "wrong-lease-id", Duration::from_secs(60))
        .await
        .unwrap_err()
    {
        RenewLeaseError::Held(_) => {}
        other => panic!("expected Held, got {other:?}"),
    }

    // Release from either node clears.
    store2.e2e_release("alice", &lease.lease_id).await.unwrap();
    assert!(store.e2e_current_lease().await.unwrap().is_none());
    match store
        .e2e_release("alice", &lease.lease_id)
        .await
        .unwrap_err()
    {
        ReleaseLeaseError::Missing => {}
        other => panic!("expected Missing, got {other:?}"),
    }
}

#[tokio::test]
async fn e2e_expired_lease_frees_slot_without_sweep() {
    let (store, _db) = new_test_store().await;
    store
        .e2e_acquire("alice", Duration::from_millis(10))
        .await
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    assert!(store.e2e_current_lease().await.unwrap().is_none());
    let lease = store
        .e2e_acquire("bob", Duration::from_secs(1800))
        .await
        .unwrap();
    assert_eq!(lease.holder, "bob");
}

#[tokio::test]
async fn e2e_huge_ttl_is_an_error_not_a_panic() {
    let (store, _db) = new_test_store().await;
    match store
        .e2e_acquire("alice", Duration::from_secs(u64::MAX))
        .await
        .unwrap_err()
    {
        AcquireLeaseError::InvalidTtl => {}
        other => panic!("expected InvalidTtl, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// config version
// ---------------------------------------------------------------------------

#[tokio::test]
async fn config_version_bumps() {
    let (store, _db) = new_test_store().await;
    assert_eq!(store.get_config_version().await.unwrap(), 0);
    assert_eq!(store.bump_config_version().await.unwrap(), 1);
    assert_eq!(store.bump_config_version().await.unwrap(), 2);
    assert_eq!(store.get_config_version().await.unwrap(), 2);
}

// ---------------------------------------------------------------------------
// login_budgets (per-account token bucket, 4.2.32 audit F-3 slow batch)
// ---------------------------------------------------------------------------

const BUDGET_WINDOW: std::time::Duration = std::time::Duration::from_secs(900);

#[tokio::test]
async fn login_budget_drains_and_is_shared_across_stores() {
    // Two Store handles over ONE database model two omts nodes behind a
    // shared MySQL: the 5/900 account budget must be global, not per node.
    let (store_a, db) = new_test_store().await;
    let store_b = Store::connect_with(db.connect_options()).await.unwrap();

    for i in 0..5 {
        // Alternate nodes: whichever handle asks, the SAME bucket answers.
        let store = if i % 2 == 0 { &store_a } else { &store_b };
        assert!(
            store
                .login_budget_acquire("robin", 5, BUDGET_WINDOW)
                .await
                .unwrap()
                .allowed,
            "attempt {i}"
        );
    }
    // 5 consumed, 5 refused — regardless of which node asks.
    assert!(
        !store_a
            .login_budget_acquire("robin", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        !store_b
            .login_budget_acquire("robin", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    // Independent account, independent bucket.
    assert!(
        store_a
            .login_budget_acquire("other", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
}

#[tokio::test]
async fn login_budget_survives_a_restart() {
    // Drop the handle entirely and reconnect: the drained budget must not
    // come back (the old in-memory limiter restored it on every boot).
    let (store, db) = new_test_store().await;
    for _ in 0..5 {
        assert!(
            store
                .login_budget_acquire("robin", 5, BUDGET_WINDOW)
                .await
                .unwrap()
                .allowed
        );
    }
    drop(store);
    let store2 = Store::connect_with(db.connect_options()).await.unwrap();
    assert!(
        !store2
            .login_budget_acquire("robin", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed,
        "restart must not restore drained budget"
    );
}

#[tokio::test]
async fn login_budget_refund_restores_one_token_capped() {
    let (store, _db) = new_test_store().await;
    // Refund a SUCCESSFUL acquisition (the handler only ever refunds
    // those), then verify the cap: repeated refunds of the same
    // reservation must never push the bucket past capacity.
    let acquired = store
        .login_budget_acquire("robin", 2, BUDGET_WINDOW)
        .await
        .unwrap();
    assert!(acquired.allowed);
    // Drain the remainder.
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        !store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );

    // One refund re-opens exactly one slot.
    assert!(store
        .login_budget_refund("robin", 2, BUDGET_WINDOW, acquired.acquired_at)
        .await
        .unwrap());
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        !store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );

    // Over-refunding the same reservation cannot exceed capacity: the
    // bucket has refilled (rewound anchor, drained again), and a refund
    // whose reservation is a full window old is DROPPED — crediting it
    // would mint one attempt over capacity. The staleness compares the
    // acquisition timestamp against the DB clock, so the past reservation
    // is constructed directly (the rewind only refills the bucket).
    sqlx::query("UPDATE login_budgets SET refill_at = NOW(3) - INTERVAL 1000 SECOND WHERE username = 'robin'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    let stale_at = acquired.acquired_at - chrono::Duration::seconds(1000);
    assert!(
        !store
            .login_budget_refund("robin", 2, BUDGET_WINDOW, stale_at)
            .await
            .unwrap(),
        "stale refund must not mint an extra attempt"
    );
    assert!(
        !store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    // Unknown username is a no-op.
    assert!(!store
        .login_budget_refund("ghost", 5, BUDGET_WINDOW, acquired.acquired_at)
        .await
        .unwrap());
}

#[tokio::test]
async fn login_budget_stale_refund_is_dropped() {
    // Mirror of ratelimit.rs `stale_refund_past_the_window_is_dropped`:
    // once a full window has passed since the acquisition, refill has
    // already restored the borrowed budget — the refund must not mint an
    // extra attempt on top of it. Time is rewound with SQL (the DB clock
    // is the bucket's clock; the app clock never touches it).
    let (store, _db) = new_test_store().await;
    let acquired = store
        .login_budget_acquire("robin", 2, BUDGET_WINDOW)
        .await
        .unwrap();
    assert!(acquired.allowed);

    sqlx::query("UPDATE login_budgets SET refill_at = NOW(3) - INTERVAL 1000 SECOND WHERE username = 'robin'")
        .execute(store.pool())
        .await
        .unwrap();
    // The rewind refilled the bucket back to capacity: drain it fully.
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    assert!(
        !store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    // A refund whose reservation is a full window old is DROPPED — the
    // refill has meanwhile restored the budget it borrowed, so crediting
    // it would mint one attempt over capacity.
    let stale_acquired_at = acquired.acquired_at - chrono::Duration::seconds(1000);
    assert!(
        !store
            .login_budget_refund("robin", 2, BUDGET_WINDOW, stale_acquired_at)
            .await
            .unwrap(),
        "stale refund must not mint an extra attempt"
    );
    assert!(
        !store
            .login_budget_acquire("robin", 2, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
}

#[tokio::test]
async fn login_budget_concurrent_acquire_admits_exactly_capacity() {
    // 32 racing acquisitions against a 5-token bucket admit exactly 5 —
    // the row lock serializes the read-modify-write, so the MySQL bucket
    // keeps the in-memory limiter's #239 R6 guarantee.
    let (store, _db) = new_test_store().await;
    let store = std::sync::Arc::new(store);
    let mut handles = Vec::new();
    for _ in 0..32 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            s.login_budget_acquire("acct", 5, BUDGET_WINDOW)
                .await
                .unwrap()
                .allowed
        }));
    }
    let mut admitted = 0;
    for h in handles {
        if h.await.unwrap() {
            admitted += 1;
        }
    }
    assert_eq!(admitted, 5, "atomic acquire must cap admitted requests");
}

#[tokio::test]
async fn login_budget_refills_over_time() {
    let (store, _db) = new_test_store().await;
    for _ in 0..5 {
        assert!(
            store
                .login_budget_acquire("robin", 5, BUDGET_WINDOW)
                .await
                .unwrap()
                .allowed
        );
    }
    assert!(
        !store
            .login_budget_acquire("robin", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    // Rewind the anchor by 200s: at 5/900s that is one full token.
    sqlx::query("UPDATE login_budgets SET refill_at = NOW(3) - INTERVAL 200 SECOND WHERE username = 'robin'")
        .execute(store.pool())
        .await
        .unwrap();
    let back = store
        .login_budget_acquire("robin", 5, BUDGET_WINDOW)
        .await
        .unwrap();
    assert!(back.allowed, "one token refilled after ~one refill period");
    assert!(
        !store
            .login_budget_acquire("robin", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
}

#[tokio::test]
async fn login_budget_sweep_drops_idle_rows() {
    let (store, _db) = new_test_store().await;
    assert!(
        store
            .login_budget_acquire("idle", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
    // A quiet row survives the sweep...
    assert_eq!(store.sweep_stale_login_budgets().await.unwrap(), 0);
    // ...one idle for over the sweep horizon does not (it is at capacity
    // anyway — a fresh row also starts full).
    sqlx::query("UPDATE login_budgets SET refill_at = NOW(3) - INTERVAL 1000 SECOND WHERE username = 'idle'")
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(store.sweep_stale_login_budgets().await.unwrap(), 1);
    // And the bucket still works after re-creation.
    assert!(
        store
            .login_budget_acquire("idle", 5, BUDGET_WINDOW)
            .await
            .unwrap()
            .allowed
    );
}

#[tokio::test]
async fn login_budget_concurrent_distinct_usernames_all_succeed() {
    // Password-spray shape: 32 DIFFERENT usernames first-seen at once.
    // Gap locks on absent rows + concurrent INSERTs used to deadlock into
    // a fail-closed 500 on the login path; the retry wrapper must absorb
    // it. Every acquire must resolve Ok (allowed) — no errors.
    let (store, _db) = new_test_store().await;
    let store = std::sync::Arc::new(store);
    let mut handles = Vec::new();
    for i in 0..32 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            s.login_budget_acquire(&format!("spray-{i}"), 1000, BUDGET_WINDOW)
                .await
        }));
    }
    for (i, h) in handles.into_iter().enumerate() {
        let r = h.await.unwrap();
        assert!(r.is_ok(), "spray-{i} failed: {:?}", r.err());
        assert!(r.unwrap().allowed);
    }
}


#[tokio::test]
async fn issue11_epoch_backfill_recovers_after_committed_ddl_and_never_lowers_counter() {
    let (store, db) = new_test_store().await;
    crate::test_support::create_device_for_test(&store, "device", "owner").await;
    let epoch = store.claim_device_connection("device", 1, "", "", "").await.unwrap();
    // Simulate ADD COLUMN committed, process exited before its backfill.
    sqlx::query("UPDATE devices SET connection_epoch = 0 WHERE id = 'device'").execute(store.pool()).await.unwrap();
    let reopened = Store::connect_with(db.connect_options()).await.unwrap();
    let restored: i64 = sqlx::query_scalar("SELECT connection_epoch FROM devices WHERE id = 'device'").fetch_one(reopened.pool()).await.unwrap();
    assert_eq!(restored, epoch);
    sqlx::query("UPDATE devices SET connection_epoch = 99 WHERE id = 'device'").execute(store.pool()).await.unwrap();
    let reopened = Store::connect_with(db.connect_options()).await.unwrap();
    let retained: i64 = sqlx::query_scalar("SELECT connection_epoch FROM devices WHERE id = 'device'").fetch_one(reopened.pool()).await.unwrap();
    assert_eq!(retained, 99);
    assert_eq!(reopened.claim_device_connection("device", 2, "", "", "").await.unwrap(), 100);
}

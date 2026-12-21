//! Design §9 contract tests for the heartbeat tick — the two mechanisms
//! the multi-node P0s ride on (zombie eviction, cross-node browser
//! revocation). These drive `run_maintenance_tick` directly against a real
//! test server + store.

use crate::node_tick::run_maintenance_tick;
use crate::test_utils::test_server;

#[tokio::test]
async fn zombie_transport_evicted_by_tick() {
    let srv = test_server().await;
    let state = srv.state.clone();
    let device_id = "zombie-dev";
    omts_storage::test_support::create_device_for_test(&state.store, device_id, "test-admin").await;
    let _rx = state.hub.register_client_with_protocol(
        device_id,
        "111",
        "127.0.0.1",
        "3.58.0",
        "linux",
        "3.28.0",
    );
    // The transport claimed epoch 1 on this node…
    let e1 = state
        .store
        .claim_device_connection(device_id, state.node_id, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();
    state.hub.set_client_conn_epoch(device_id, "111", e1);
    assert!(state.wrong_node_response(device_id).await.is_none());
    state
        .store
        .register_node(2, "peer", ":7445", "v")
        .await
        .unwrap();
    let e2 = state
        .store
        .claim_device_connection(device_id, 2, "10.0.0.9", "3.58.0", "linux")
        .await
        .unwrap();
    assert_eq!(e2, e1 + 1);
    let (status, body) = state.wrong_node_response(device_id).await.unwrap();
    assert_eq!(status, axum::http::StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(
        body.0,
        serde_json::json!({"error": "wrong_node", "node_id": 2})
    );

    let session = omts_storage::test_support::session("handoff", "test-admin", device_id, chrono::Utc::now());
    state.store.create_terminal_session(&session).await.unwrap();
    let cookie = crate::test_utils::test_cookie(&srv).await;
    for online in [true, false] {
        if !online {
            omts_storage::test_support::age_device_connection(&state.store, device_id, 90).await;
        }
        assert!(state.hub.is_client_connected(device_id));
        let route = crate::test_utils::api_get(&srv, "/api/v1/terminal/sessions/handoff/node", &cookie)
            .await
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(route, serde_json::json!({"node_id": 2, "device_online": online}));
    }

    let mut slot = 0u32;
    let mut cv = 0u64;
    run_maintenance_tick(&state, &mut slot, &mut cv).await;
    assert!(
        !state.hub.has_client_connected(device_id),
        "zombie transport must be evicted by the tick"
    );
}

#[tokio::test]
async fn zombie_transport_with_missing_row_is_also_evicted() {
    // P2-1 pin: a missing device_connections row is as much a mismatch as
    // an overwritten one — "not found therefore skip" is the gap zombies
    // leak through.
    let srv = test_server().await;
    let state = srv.state.clone();
    let device_id = "rowless-dev";
    omts_storage::test_support::create_device_for_test(&state.store, device_id, "test-admin").await;
    let _rx = state.hub.register_client_with_protocol(
        device_id,
        "222",
        "127.0.0.1",
        "3.58.0",
        "linux",
        "3.28.0",
    );
    let e1 = state
        .store
        .claim_device_connection(device_id, state.node_id, "127.0.0.1", "3.58.0", "linux")
        .await
        .unwrap();
    state.hub.set_client_conn_epoch(device_id, "222", e1);
    // The row vanishes (a replacement transport on another node already
    // came and went).
    assert!(
        state
            .store
            .release_device_connection(device_id, e1)
            .await
            .unwrap(),
        "release our own row to simulate the vanished ownership"
    );
    assert!(state
        .store
        .get_device_route(device_id)
        .await
        .unwrap()
        .is_none());

    let mut slot = 0u32;
    let mut cv = 0u64;
    run_maintenance_tick(&state, &mut slot, &mut cv).await;
    assert!(
        !state.hub.has_client_connected(device_id),
        "a transport whose ownership row is gone must be evicted, not skipped"
    );
}

#[tokio::test]
async fn browser_revoked_on_any_node() {
    let srv = test_server().await;
    let state = srv.state.clone();
    // A verified browser admitted under (role=admin, auth_version=0).
    let (_conn_id, mut rx) =
        state
            .hub
            .register_browser_verified("rev-sess", "test-admin", "admin", 0);
    // The revocation happens "on another node": auth_version bumps in the DB.
    srv.state
        .store
        .update_user_password("test-admin", "new-hash-bumps-auth-version")
        .await
        .expect("bump auth version");

    let mut slot = 0u32;
    let mut cv = 0u64;
    run_maintenance_tick(&state, &mut slot, &mut cv).await;

    // unregister_browser drops the sender → the receiver sees the
    // channel-ended sentinel (None) immediately.
    let closed = matches!(
        tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await,
        Ok(None)
    );
    assert!(
        closed,
        "revoked browser (auth_version bumped on another node) must be closed within one tick"
    );
}

#[tokio::test]
async fn browser_survives_when_auth_still_current() {
    // Guard against an over-eager tick kicking healthy browsers.
    let srv = test_server().await;
    let state = srv.state.clone();
    let (_conn_id, mut rx) =
        state
            .hub
            .register_browser_verified("ok-sess", "test-admin", "admin", 0);
    let mut slot = 0u32;
    let mut cv = 0u64;
    run_maintenance_tick(&state, &mut slot, &mut cv).await;
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn drain_hints_devices_in_parallel_but_moves_browsers_only_after_claim() {
    use crate::ws_relay::OutFrame;
    use omt_common::proto::frame_to_terminal_msg;
    use omts_storage::test_support::{create_device_for_test, session};
    let srv = test_server().await;
    let state = &srv.state;
    state
        .store
        .register_node(2, "peer", ":7445", "v")
        .await
        .unwrap();
    let mut clients = Vec::new();
    for id in ["a", "b", "c", "d", "e"] {
        create_device_for_test(&state.store, id, "test-admin").await;
        state
            .store
            .create_terminal_session(&session(id, "test-admin", id, chrono::Utc::now()))
            .await
            .unwrap();
        state
            .store
            .claim_device_connection(id, 1, "", "", "")
            .await
            .unwrap();
        let device = state.hub.register_client(id, "key", "", "", "");
        state.hub.set_session_route(id, id, "key");
        let (_, browser) = state.hub.register_browser(id);
        clients.push((id, device, browser));
    }
    let peers = async {
        for (id, device, _) in &mut clients {
            let Some(OutFrame::Binary(frame)) = device.recv().await else {
                panic!("missing hint for {id}")
            };
            let hint = frame_to_terminal_msg(&frame).unwrap();
            assert_eq!(hint.msg_type, "reconnect_hint");
            assert_eq!(hint.node_id, 2);
            assert_eq!(hint.device_id, *id);
        }
        // Device a loses its old socket while every other device finishes migrating.
        let route = state.store.get_device_route("a").await.unwrap().unwrap();
        assert!(state
            .store
            .release_device_connection("a", route.conn_epoch)
            .await
            .unwrap());
        let (delayed, ready) = clients.split_at_mut(1);
        for batch in [ready, delayed] {
            for (id, _, browser) in batch.iter_mut() {
                assert!(matches!(
                    browser.try_recv(),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                ));
                state
                    .store
                    .claim_device_connection(id, 2, "", "", "")
                    .await
                    .unwrap();
            }
            for (id, _, browser) in batch {
                let moved = frame_to_terminal_msg(&browser.recv().await.unwrap()).unwrap();
                assert_eq!(moved.msg_type, "moved");
                assert_eq!(moved.node_id, 2);
                assert_eq!(moved.session_id, *id);
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(crate::node_tick::handoff_connected_clients(state, 2), peers);
    })
    .await
    .expect("one device must not block another handoff");
}

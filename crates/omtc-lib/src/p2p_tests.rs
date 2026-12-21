//! Tests for the omtc-side P2P runtime (#208): full negotiation against a
//! fake viewer (a controlling `omt_p2p::Endpoint`), fan-out, inject, revoke.

use crate::p2p::P2pRuntime;
use omt_common::message::TerminalMessage;
use omt_p2p::{EndpointConfig, PathEvent, Role};
use std::sync::Arc;
use std::time::Duration;

/// SIGNAL reply echoes req_id, channel opens, STATE(active) is authored,
/// fan-out bytes arrive at the viewer, viewer frames surface on the inject
/// path, and revoke stops the fan-out.
#[tokio::test]
async fn negotiation_fanout_inject_and_revoke() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(256);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, mut inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    // Fake viewer: controlling endpoint, no STUN on loopback.
    let (viewer_ep, mut viewer_h) =
        omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer endpoint");
    let mut viewer_blob = viewer_ep.local_blob.clone();
    viewer_blob.stun_hint = None;

    let generation = runtime.reserve_attempt("sess-1", 7).expect("reserve");
    runtime
        .handle_signal(
            "sess-1".into(),
            7,
            42,
            "attempt-req-id-1".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;

    // 1. SIGNAL reply with echoed req_id and a decodable omtc blob.
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reply within 5s")
        .expect("outgoing channel open");
    assert_eq!(reply.msg_type, "p2p_signal");
    assert_eq!(reply.req_id, "attempt-req-id-1");
    assert_eq!(reply.attempt, 42);
    use base64::Engine;
    let omtc_blob_bytes = base64::engine::general_purpose::STANDARD
        .decode(&reply.data)
        .expect("base64 blob");
    let omtc_blob = omt_p2p::signal::decode(&omtc_blob_bytes).expect("valid blob");
    assert!(omtc_blob.stun_hint.is_none(), "answerer never hints");

    // 2. Viewer completes the handshake → channel open + STATE(active).
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer event within 10s")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {:?}", other),
        None => panic!("viewer driver exited"),
    }

    let state = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("state within 5s")
        .expect("outgoing channel open");
    assert_eq!(state.msg_type, "p2p_state");
    assert_eq!(state.sender_id, 7);
    assert_eq!(state.status, "active");
    assert_eq!(state.session_id, "sess-1");

    // 3. Fan-out: identical bytes surface at the viewer.
    let frame: Vec<u8> = vec![9, 8, 7, 6];
    runtime.fan_out("sess-1", &frame);
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer frame within 10s")
    {
        Some(PathEvent::Frame(f)) => assert_eq!(f, frame),
        Some(other) => panic!("viewer expected Frame, got {:?}", other),
        None => panic!("viewer driver exited"),
    }

    // 4. Viewer→omtc frames surface on the inject path with their channel
    //    provenance attached (#210 S3) — raw ciphertext bytes; decryption
    //    belongs to the read loop.
    viewer_ep
        .send_frame(vec![1, 2, 3])
        .await
        .expect("viewer send");
    let injected = tokio::time::timeout(Duration::from_secs(10), inject_rx.recv())
        .await
        .expect("injected within 10s")
        .expect("inject channel open");
    assert_eq!(injected.bytes, vec![1, 2, 3]);
    assert_eq!(injected.session_id, "sess-1");
    assert_eq!(injected.viewer, 7);

    // 5. Revoke (review B2): REAL teardown — fan-out stops, the inbound
    //    inject path stops, STATE(fallback) is authored, and the attempt's
    //    tasks leave the live registry (so no 30 s re-assert can follow).
    runtime.revoke_viewer("sess-1", 7);
    // STATE(fallback) for the revoked viewer.
    let fallback = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("fallback state within 5s")
        .expect("outgoing channel open");
    assert_eq!(fallback.msg_type, "p2p_state");
    assert_eq!(fallback.status, "fallback");
    assert_eq!(fallback.sender_id, 7);
    runtime.fan_out("sess-1", &frame);
    if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), viewer_h.next()).await {
        assert!(
            !matches!(ev, PathEvent::Frame(_)),
            "no data frame after revoke"
        );
    }
    // Inbound: a viewer frame after revoke must NOT reach the inject path.
    let _ = viewer_ep.send_frame(vec![4, 4, 4]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(500), inject_rx.recv())
            .await
            .is_err(),
        "no injected frame after revoke"
    );
    assert!(
        !runtime.live_attempts("sess-1", 7),
        "revoked attempt leaves the live registry"
    );

    viewer_ep.close().await;
}

/// Review B2: revoke during the NEGOTIATING window (SIGNAL answered,
/// channel not yet Open) kills the attempt too — the spawn-time live
/// registry is what makes a pre-Open viewer reachable by teardown.
#[tokio::test]
async fn revoke_during_negotiation_kills_attempt() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    // Fake viewer starts negotiating but never applies the answer.
    let (viewer_ep, _viewer_h) =
        omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer endpoint");
    let mut viewer_blob = viewer_ep.local_blob.clone();
    viewer_blob.stun_hint = None;
    let generation = runtime.reserve_attempt("sess-n", 9).expect("reserve");
    runtime
        .handle_signal(
            "sess-n".into(),
            9,
            1,
            "req-1".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    // The SIGNAL reply itself.
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reply within 5s")
        .expect("outgoing open");
    assert_eq!(reply.msg_type, "p2p_signal");
    assert!(
        runtime.live_attempts("sess-n", 9),
        "negotiating attempt is live"
    );

    runtime.revoke_viewer("sess-n", 9);
    assert!(
        !runtime.live_attempts("sess-n", 9),
        "negotiating attempt is dead after revoke"
    );
    // Teardown of a never-open channel may defensively author a fallback
    // STATE (harmless — omts had no active record), but never an active
    // re-assert.
    if let Ok(Some(m)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
        assert_eq!(m.status, "fallback");
    }
    viewer_ep.close().await;
}

/// Undecodable blobs are dropped without touching the outgoing channel.
#[tokio::test]
async fn malformed_signal_blob_is_dropped() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    let generation = runtime.reserve_attempt("s", 7).expect("reserve");
    runtime
        .handle_signal(
            "s".into(),
            7,
            1,
            "r".into(),
            b"not-json{}".to_vec(),
            generation,
        )
        .await;

    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "no reply for a malformed blob"
    );
}

/// Config opt-out (#208 §5): a disabled runtime refuses every SIGNAL with
/// the echoed attempt identity and an EMPTY blob — the viewer's
/// `p2p_signal_in` then fails to decode and it falls back to the relay at
/// once, instead of omtc answering and punching into a black hole.
#[tokio::test]
async fn disabled_runtime_refuses_signal_with_empty_blob() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(256);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, mut inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);
    assert!(runtime.enabled(), "default is enabled");
    runtime.set_enabled(false);

    // A well-formed viewer blob: the refusal must not depend on it.
    let (viewer_ep, _viewer_h) =
        omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer endpoint");
    let viewer_blob = viewer_ep.local_blob.clone();

    let generation = runtime.reserve_attempt("sess-1", 7).expect("reserve");
    runtime
        .handle_signal(
            "sess-1".into(),
            7,
            42,
            "attempt-req-id-1".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;

    // Exactly one reply, echoing the attempt identity, with an empty blob.
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("refusal within 5s")
        .expect("outgoing channel open");
    assert_eq!(reply.msg_type, "p2p_signal");
    assert_eq!(reply.session_id, "sess-1");
    assert_eq!(reply.sender_id, 7);
    assert_eq!(reply.attempt, 42);
    assert_eq!(reply.req_id, "attempt-req-id-1");
    assert!(reply.data.is_empty(), "refusal blob must be empty");
    // No further traffic: no STATE, no inject path activity.
    let extra = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
    assert!(
        extra.is_err(),
        "refused attempt must stay silent, got {:?}",
        extra
    );
    let injected = tokio::time::timeout(Duration::from_millis(100), inject_rx.recv()).await;
    assert!(injected.is_err(), "nothing may reach the inject path");

    // Re-enabling answers normally again (flag flips on live transports).
    runtime.set_enabled(true);
    let generation = runtime.reserve_attempt("sess-2", 8).expect("reserve");
    runtime
        .handle_signal(
            "sess-2".into(),
            8,
            43,
            "attempt-req-id-2".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("answer within 5s")
        .expect("outgoing channel open");
    assert!(
        !reply.data.is_empty(),
        "re-enabled runtime answers with a blob"
    );
}

/// #210 S3: the source gate must pass exactly the channel's own encrypted
/// business frames and reject the whole omts-only control plane — including
/// the audit's concrete vectors (reconnect_hint killing the transport,
/// forged p2p revocation) and kv>0 attempts to smuggle Class B types past
/// the codec.
#[test]
fn p2p_source_gate_allowlist_and_provenance() {
    use crate::p2p_inbound_gate_allows;
    use omt_common::proto::{Header, MsgType, encode_frame};

    fn frame(t: MsgType, sid: &str, sender: u32, kv: u32) -> Vec<u8> {
        let header = Header {
            sid: sid.to_string(),
            r#type: t as i32,
            kv,
            sender_id: sender,
            ..Default::default()
        };
        encode_frame(&header, b"payload").expect("encode")
    }

    // Legit business frames from the channel's own viewer: pass.
    assert!(p2p_inbound_gate_allows(
        &frame(MsgType::TypeInput, "sess-1", 7, 1),
        "sess-1",
        7
    ));
    assert!(p2p_inbound_gate_allows(
        &frame(MsgType::TypeResize, "sess-1", 7, 1),
        "sess-1",
        7
    ));
    assert!(p2p_inbound_gate_allows(
        &frame(MsgType::TypeFileUploadChunk, "sess-1", 7, 1),
        "sess-1",
        7
    ));
    // r3 #12: CREATE is a legit P2P-channel frame — omta sends it after the
    // negotiation can already have completed (starting session not yet in
    // the page's session list), and it is namespaced by its own sid, so the
    // provenance gate still scopes it.
    assert!(p2p_inbound_gate_allows(
        &frame(MsgType::TypeCreate, "sess-1", 7, 1),
        "sess-1",
        7
    ));

    // Plaintext Class B control types — the audit's S3 vector: a viewer
    // (holding the shared session key) must not reach the transport-level
    // reconnect/handoff/revoke handling even as plaintext.
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeReconnectHint, "sess-1", 7, 0),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeStatus, "sess-1", 7, 0),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeP2pState, "sess-1", 7, 0),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeHandoff, "sess-1", 7, 0),
        "sess-1",
        7
    ));

    // kv>0 does NOT smuggle control types past the allowlist: the codec's
    // Class B checks are body-shape only, so the gate filters by type.
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeP2pState, "sess-1", 7, 1),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeAuth, "sess-1", 7, 1),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeRekey, "sess-1", 7, 1),
        "sess-1",
        7
    ));

    // Provenance: foreign session, forged sender id, zero sender.
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeInput, "sess-2", 7, 1),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeInput, "sess-1", 8, 1),
        "sess-1",
        7
    ));
    assert!(!p2p_inbound_gate_allows(
        &frame(MsgType::TypeInput, "sess-1", 0, 1),
        "sess-1",
        7
    ));

    // Undecodable bytes: rejected.
    assert!(!p2p_inbound_gate_allows(&[9u8; 12], "sess-1", 7));
}

/// #210 S4: the session endpoint cap is enforced by the atomic slot
/// reservation at SIGNAL intake — N concurrent SIGNALs for one session
/// leave at most MAX_ENDPOINTS_PER_SESSION slots, and a same-viewer race
/// leaves exactly one slot (the winner), with the loser's cleanup unable
/// to delete the winner.
#[tokio::test]
async fn concurrent_signals_never_exceed_the_session_cap() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(4096);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    // 12 distinct viewers of one session negotiate simultaneously.
    let mut handles = Vec::new();
    for viewer in 1..=12u32 {
        let runtime = runtime.clone();
        handles.push(tokio::spawn(async move {
            runtime
                .handle_signal(
                    "sess-cap".into(),
                    viewer,
                    viewer,
                    format!("req-{viewer}"),
                    Vec::new(), // undecodable blob: dropped before the slot
                    0,          // never reserved — the blob is dropped before the gate
                )
                .await;
            // Real endpoints: exercise the actual reservation pipeline.
            // Some viewers legitimately lose the cap race here — skip them.
            let Some(generation) = runtime.reserve_attempt("sess-cap", viewer) else {
                return;
            };
            runtime
                .handle_signal(
                    "sess-cap".into(),
                    viewer,
                    100 + viewer,
                    format!("req-real-{viewer}"),
                    {
                        let (ep, _h) =
                            omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
                                .await
                                .expect("viewer endpoint");
                        let mut blob = ep.local_blob.clone();
                        blob.stun_hint = None;
                        omt_p2p::signal::encode(&blob)
                    },
                    generation,
                )
                .await;
        }));
    }
    for h in handles {
        h.await.expect("negotiation task");
    }
    // Drain reply noise; slots outlive the replies.
    while rx.try_recv().is_ok() {}

    let live = runtime.live_slot_count();
    assert!(
        live <= 4, // MAX_ENDPOINTS_PER_SESSION (private const)
        "session cap exceeded by concurrent SIGNALs: {live} slots"
    );
}

#[tokio::test]
async fn same_viewer_signal_race_leaves_one_slot() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(4096);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    let mut handles = Vec::new();
    for n in 0..6u32 {
        let runtime = runtime.clone();
        handles.push(tokio::spawn(async move {
            let generation = runtime.reserve_attempt("sess-race", 7);
            let Some(generation) = generation else {
                return; // lost the one-prep race — exactly what we are testing
            };
            runtime
                .handle_signal(
                    "sess-race".into(),
                    7,
                    n,
                    format!("req-{n}"),
                    {
                        let (ep, _h) =
                            omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
                                .await
                                .expect("viewer endpoint");
                        let mut blob = ep.local_blob.clone();
                        blob.stun_hint = None;
                        omt_p2p::signal::encode(&blob)
                    },
                    generation,
                )
                .await;
        }));
    }
    for h in handles {
        h.await.expect("negotiation task");
    }
    while rx.try_recv().is_ok() {}

    let live = runtime.live_slot_count();
    assert_eq!(live, 1, "same-viewer race must collapse to one slot");
}

/// #210 §5.6: the omtc-local grant lease — armed by omts's lease notice,
/// revalidated by lease_check beats, and torn down the moment it lapses
/// even when every other omts→omtc control frame is lost.
#[test]
fn grant_lease_armed_checked_and_enforced() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    // Legacy omts (no notice): no lease, tick is a no-op.
    runtime.lease_tick("sess-l", 7);
    assert!(rx.try_recv().is_err(), "unleased viewer sends nothing");

    // The notice arms the lease; the first beat sends the revalidation.
    runtime.arm_lease("sess-l", 7);
    runtime.arm_lease("sess-l", 7); // idempotent
    assert!(runtime.lease_armed("sess-l", 7));
    assert!(
        !runtime.lease_tick("sess-l", 7),
        "fresh lease is not expired"
    );
    let check = rx.try_recv().expect("lease_check beat");
    assert_eq!(check.msg_type, "p2p_state");
    assert_eq!(check.status, "lease_check");
    assert_eq!(check.sender_id, 7);
    // In-flight: a second beat before the timeout stays silent.
    assert!(!runtime.lease_tick("sess-l", 7));
    assert!(rx.try_recv().is_err(), "no duplicate in-flight request");

    // The reply renews (anchored to the request); an expired lease still
    // tears the viewer down even with no revoke ever delivered.
    runtime.renew_lease("sess-l", 7);
    assert!(runtime.lease_armed("sess-l", 7));
    runtime.backdate_lease("sess-l", 7, 121); // LEASE_TTL + 1s
    assert!(
        runtime.lease_tick("sess-l", 7),
        "lapsed lease tears the viewer down"
    );
    // No attempt was ever spawned, so there is no channel to tear down —
    // and the teardown answer (final round) only fires for a live channel.
    assert!(
        rx.try_recv().is_err(),
        "no fallback for a channel that never was"
    );
    assert!(
        !runtime.lease_armed("sess-l", 7),
        "teardown clears the lease"
    );
    assert!(!runtime.live_attempts("sess-l", 7));
}

/// r3 #7 (fix round): a stale in-flight request is retried WITHOUT
/// re-anchoring — the anchor stays at the original request time, so a late
/// reply can only renew to original+TTL, never to the retry's clock. And a
/// reply can never resurrect a lapsed lease.
#[test]
fn lease_retry_keeps_anchor_and_lapsed_lease_stays_dead() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    runtime.arm_lease("sess-r", 7);
    runtime.lease_tick("sess-r", 7); // first beat: anchor = now, check sent
    let _ = rx.try_recv();

    // The anchor goes stale (beyond LEASE_CHECK_TIMEOUT = 10 s) — as if
    // request A was lost — and the next beat retries (request B).
    runtime.backdate_in_flight("sess-r", 7, 11);
    assert!(!runtime.lease_tick("sess-r", 7), "stale in-flight retries");
    let retry = rx.try_recv().expect("retry lease_check sent");
    assert_eq!(retry.status, "lease_check");

    // THE point: the retry did not overwrite the anchor.
    let age = runtime
        .lease_in_flight_age_secs("sess-r", 7)
        .expect("still in flight after retry");
    assert!(
        age >= 11,
        "anchor must keep the ORIGINAL request time, got age={age}s"
    );

    // A lapsed lease (deadline passed) is never resurrected by a reply.
    runtime.backdate_lease("sess-r", 7, 121);
    runtime.renew_lease("sess-r", 7);
    assert!(
        runtime.lease_tick("sess-r", 7),
        "lapsed lease tears down even after a lease_ok arrived"
    );
    assert!(!runtime.lease_armed("sess-r", 7));
}

/// r3 #2/#6 (fix round): the capability marker outlives the lease record —
/// once an epoch has been armed, a swept (or expired-unswept) lease keeps
/// the gates closed; only a fresh notice re-arms.
#[test]
fn swept_lease_keeps_epoch_capable_and_gate_closed() {
    let (tx, _rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);

    // Never armed: legacy omts — gate open.
    assert!(
        runtime.lease_gate_allows("sess-c", 7),
        "legacy epoch admits"
    );

    runtime.arm_lease("sess-c", 7);
    assert!(runtime.lease_gate_allows("sess-c", 7), "fresh lease admits");

    // Expired but not yet swept: the gate is already closed.
    runtime.backdate_lease("sess-c", 7, 121);
    assert!(
        !runtime.lease_gate_allows("sess-c", 7),
        "expired-unswept lease closes the gate"
    );

    // After the sweep the entry is GONE — the capability marker must keep
    // the gate closed anyway (the reviewer's resurrection window).
    runtime.sweep_leases();
    assert!(
        !runtime.lease_armed("sess-c", 7),
        "sweep removed the record"
    );
    assert!(
        !runtime.lease_gate_allows("sess-c", 7),
        "swept lease on a capable epoch must NOT fall back to legacy-allow"
    );

    // A fresh notice (the next legitimate SIGNAL) re-arms.
    runtime.arm_lease("sess-c", 7);
    assert!(
        runtime.lease_gate_allows("sess-c", 7),
        "re-armed lease admits"
    );

    // Transport death (reset) drops the capability marker wholesale.
    runtime.reset();
    assert!(
        runtime.lease_gate_allows("sess-c", 7),
        "a new epoch starts legacy until a notice arrives"
    );
}

// ── batch 3b: downlink unacked log (§5.1) ─────────────────────────────────────────────────────────────────────────

/// Common setup: negotiate + open a channel for one viewer, returning the
/// viewer endpoint + handle after the STATE(active) round-trip. A fresh
/// open answers with the session key store's negotiated base (3); a
/// re-offer over a residual backlog answers with the viewer's confirmed
/// frontier instead (use `open_viewer_with_base` for that case).
async fn open_viewer(
    runtime: &Arc<P2pRuntime>,
    rx: &mut tokio::sync::mpsc::Receiver<TerminalMessage>,
    sid: &str,
    viewer: u32,
    downlink_acked: Option<u64>,
) -> (omt_p2p::Endpoint, omt_p2p::PathHandle) {
    open_viewer_with_base(runtime, rx, sid, viewer, downlink_acked, Some(3)).await
}

async fn open_viewer_with_base(
    runtime: &Arc<P2pRuntime>,
    rx: &mut tokio::sync::mpsc::Receiver<TerminalMessage>,
    sid: &str,
    viewer: u32,
    downlink_acked: Option<u64>,
    expected_base: Option<u64>,
) -> (omt_p2p::Endpoint, omt_p2p::PathHandle) {
    let (viewer_ep, mut viewer_h) =
        omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer endpoint");
    let mut viewer_blob = viewer_ep.local_blob.clone();
    viewer_blob.stun_hint = None;
    viewer_blob.downlink_acked = downlink_acked;

    // A session key entry gives the answer a real negotiated base (the
    // session's current send_seq) for the viewer to seed its watermark at.
    runtime.seed_session_key_for_tests(sid, 3);
    let generation = runtime.reserve_attempt(sid, viewer).expect("reserve");
    runtime
        .handle_signal(
            sid.into(),
            viewer,
            42,
            format!("req-{sid}-{viewer}"),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reply")
        .expect("outgoing open");
    assert_eq!(reply.msg_type, "p2p_signal");
    use base64::Engine;
    let omtc_blob = omt_p2p::signal::decode(
        &base64::engine::general_purpose::STANDARD
            .decode(&reply.data)
            .expect("base64"),
    )
    .expect("valid blob");
    // Capability answer mirrors the offer exactly.
    assert_eq!(
        omtc_blob.downlink_3b,
        downlink_acked.map(|_| true),
        "3b capability answer must mirror the viewer's offer"
    );
    if downlink_acked.is_some() {
        assert_eq!(
            omtc_blob.downlink_base, expected_base,
            "3b answer must carry the negotiated base (key-store base on a \
             fresh open, confirmed frontier on a re-offer with backlog)"
        );
    } else {
        assert_eq!(
            omtc_blob.downlink_base, None,
            "legacy answer must not carry a base"
        );
    }
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer open")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {other:?}"),
        None => panic!("viewer driver exited"),
    }
    // The STATE(active) publication — walking the write pump's protocol
    // exactly: synthesized pending barrier STATEs first, then the FIFO —
    // swallow + arm the `__barrier` marker, drain (and decline) per
    // BarrierKind, then record the filter position.
    let state = loop {
        if let Some((psid, pviewer)) = runtime.take_next_pending_barrier_state() {
            // The pump processes a synthesized STATE(fallback): drain after
            // the STATE, then note the filter position.
            runtime.take_replays_for(&psid, pviewer, crate::p2p::BarrierKind::Fallback);
            runtime.note_state_forwarded(&psid, pviewer, false);
            continue;
        }
        let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("state")
            .expect("outgoing open");
        if msg.msg_type == "__barrier" {
            runtime.arm_barrier(&msg.session_id, msg.sender_id);
            continue;
        }
        if msg.msg_type == "p2p_state"
            && msg.status == "active"
            && !runtime.viewer_is_registered(&msg.session_id, msg.sender_id)
        {
            continue; // a demoted channel's active is dead — the pump drops it
        }
        if msg.msg_type == "p2p_state" && (msg.status == "active" || msg.status == "fallback") {
            let active = msg.status == "active";
            let kind = if active {
                crate::p2p::BarrierKind::Active
            } else {
                crate::p2p::BarrierKind::Fallback
            };
            runtime.take_replays_for(&msg.session_id, msg.sender_id, kind);
            runtime.note_state_forwarded(&msg.session_id, msg.sender_id, active);
            if active {
                break msg;
            }
            continue;
        }
        break msg;
    };
    assert_eq!(state.msg_type, "p2p_state");
    assert_eq!(state.status, "active");
    (viewer_ep, viewer_h)
}

fn test_runtime_3b() -> (
    Arc<P2pRuntime>,
    tokio::sync::mpsc::Receiver<TerminalMessage>,
    tokio::sync::mpsc::Receiver<crate::p2p::P2pInbound>,
) {
    let (tx, rx) = tokio::sync::mpsc::channel::<TerminalMessage>(4096);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, inject_rx) = P2pRuntime::new(tx, key_store);
    (Arc::new(runtime), rx, inject_rx)
}

#[tokio::test]
async fn downlink_log_admits_and_drains_for_3b_viewer_only() {
    let (runtime, mut rx, _inject) = test_runtime_3b();

    // 3b viewer: the offer carries a watermark → a log exists at Open.
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-dl", 7, Some(0)).await;
    let frame: Vec<u8> = vec![1, 2, 3, 4];
    runtime.fan_out("sess-dl", &frame);
    let (_acked, sent_high, unacked, log_len) = runtime
        .downlink_probe("sess-dl", 7)
        .expect("3b viewer must have a log");
    assert_eq!(log_len, 1);
    assert_eq!(unacked, frame.len());
    assert_eq!(sent_high, 0);

    // A legacy viewer on the SAME runtime never gets a log.
    let (_ep2, _h2) = open_viewer(&runtime, &mut rx, "sess-dl", 8, None).await;
    assert!(runtime.downlink_probe("sess-dl", 8).is_none());

    // Ack validation: beyond sent_high is rejected, stale duplicates too.
    assert!(
        !runtime.advance_downlink_acked("sess-dl", 7, 5),
        "ack beyond sent_high must be rejected"
    );
    // The raw fixture frame has no parseable header, so seq = 0 = base; an
    // ack of 0 would not dominate the (already-satisfied) base check on a
    // fresh log — it IS accepted as the first ack (>= base) and drains.
    assert!(
        runtime.advance_downlink_acked("sess-dl", 7, 0),
        "first ack at the offered base must be accepted"
    );
    assert!(
        !runtime.advance_downlink_acked("sess-dl", 7, 0),
        "duplicate ack must be rejected"
    );
    let (acked, _high, unacked, log_len) = runtime
        .downlink_probe("sess-dl", 7)
        .expect("log survives acks");
    assert_eq!((acked, unacked, log_len), (Some(0), 0, 0));
    assert!(runtime.has_downlink_ack_sample_for_test("sess-dl", 7));
}

#[tokio::test]
async fn ack_after_demote_drains_replay_without_sampling_direct_latency() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (ep, h) = open_viewer(&runtime, &mut rx, "sess-ack", 7, Some(0)).await;
    runtime.fan_out("sess-ack", &[1u8; 8]);
    let generation = runtime.live_generation("sess-ack", 7).expect("live slot");
    runtime.simulate_event_exit("sess-ack", 7, generation, true);
    drop(h);
    drop(ep);
    runtime.rewind_downlink_progress_for_test("sess-ack", 7, Duration::from_secs(9));

    assert!(runtime.advance_downlink_acked("sess-ack", 7, 0));
    assert_eq!(runtime.downlink_probe("sess-ack", 7).unwrap().2, 0);
    assert!(!runtime.has_downlink_ack_sample_for_test("sess-ack", 7));
}

/// F5/impl-review R4 (issue #15): a barrier replay whose WS send failed
/// partway hands the unsent frames back — the log re-arms and the next
/// barrier drain re-delivers in admission order, with frames admitted
/// after the take staying BEHIND the restored tail.
#[tokio::test]
async fn downlink_restore_replays_rearms_and_keeps_order_after_send_failure() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-r4", 7, Some(0)).await;
    use crate::p2p::BarrierKind;

    // Three admitted frames (distinct first bytes) land in the log; a
    // stall demote (the F6 sweep) marks them replay_pending the real way.
    let mut a = vec![0x11u8; 1024];
    runtime.fan_out("sess-r4", &a);
    a[0] = 0x22;
    runtime.fan_out("sess-r4", &a);
    let late = vec![0x33u8; 512];
    runtime.fan_out("sess-r4", &late);
    runtime.force_downlink_stall_for_test("sess-r4", 7);
    runtime.sweep_leases();
    while let Ok(_m) = rx.try_recv() { /* drain the fallback STATE */ }
    let replays = runtime.take_replays_for("sess-r4", 7, BarrierKind::Fallback);
    assert_eq!(replays.len(), 3, "all frames drained for the send");

    // The WS send delivered the FIRST frame, then failed on the second:
    // frames 2..3 go back (restore inserts at the front, in order).
    runtime.restore_replays_for("sess-r4", 7, replays[1..].to_vec());
    let (_acked, _high, unacked, log_len) = runtime
        .downlink_probe("sess-r4", 7)
        .expect("restore re-created/kept the entry");
    assert_eq!(log_len, 2, "the unsent tail came back");
    assert_eq!(unacked, 1024 + 512);

    // The next barrier drain re-delivers ascending by admission order.
    let redrain = runtime.take_replays_for("sess-r4", 7, BarrierKind::Fallback);
    assert_eq!(redrain.len(), 2, "replay_pending re-armed the drain");
    assert_eq!(redrain[0][0], 0x22);
    assert_eq!(redrain[1][0], 0x33);
}

#[tokio::test]
async fn downlink_cap_trips_lossfree_fallback_and_retains_log_for_barrier_replay() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-cap", 7, Some(0)).await;

    // Stuff the log past the 2 MiB cap with 64 KiB frames: the overshooting
    // frame must be RETAINED (never dropped) and the viewer demoted.
    let chunk = vec![0xABu8; 64 * 1024];
    let expected = crate::p2p::DL_CAP_BYTES / (64 * 1024) + 1;
    for _ in 0..expected {
        runtime.fan_out("sess-cap", &chunk);
    }
    // Codex round 7: the demote enqueues ONLY the STATE(fallback); the log
    // stays whole as the replay source and drains at the pump when that
    // STATE pops — no partial backlog flush can interleave with the
    // barrier any more.
    let mut fallback_seen = false;
    let mut extra = 0;
    while let Ok(msg) = rx.try_recv() {
        if msg.msg_type == "p2p_state" && msg.status == "fallback" {
            fallback_seen = true;
        } else {
            extra += 1;
        }
    }
    assert!(fallback_seen, "cap trip must fall the viewer back");
    assert_eq!(extra, 0, "the barrier rides the FIFO alone (round 7)");
    assert_eq!(
        runtime
            .downlink_probe("sess-cap", 7)
            .expect("log retained")
            .3,
        expected,
        "every admitted frame incl. the tripping one stays logged"
    );

    // The pump pops the barrier STATE and drains the log: whole, ascending,
    // original bytes.
    use crate::p2p::BarrierKind;
    let replays = runtime.take_replays_for("sess-cap", 7, BarrierKind::Fallback);
    assert_eq!(
        replays.len(),
        expected,
        "every admitted frame incl. the tripping one must replay"
    );
    for bytes in &replays {
        assert_eq!(bytes.len(), chunk.len());
        assert_eq!(bytes[0], 0xAB);
    }
    // Fully-drained log for a demoted viewer: entry removed; the next
    // fan-out has nothing left to replay (and the new frame is not fanned
    // to the demoted viewer at all).
    assert!(runtime.downlink_probe("sess-cap", 7).is_none());
    assert!(
        runtime
            .take_replays_for("sess-cap", 7, BarrierKind::Fallback)
            .is_empty()
    );
    runtime.fan_out("sess-cap", &chunk);
}

#[tokio::test]
async fn downlink_stall_sweep_demotes_only_viewers_with_outstanding_bytes() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-stall", 7, Some(0)).await;

    // Idle log (nothing outstanding): even a rewound clock must NOT demote
    // — an idle session owes no acks.
    runtime.force_downlink_stall_for_test("sess-stall", 7);
    runtime.sweep_leases();
    assert_eq!(
        runtime
            .downlink_probe("sess-stall", 7)
            .expect("log present")
            .3,
        0,
        "idle log stays empty"
    );
    runtime.fan_out("sess-stall", &[7u8; 16]);
    assert_eq!(
        runtime.downlink_probe("sess-stall", 7).expect("log").3,
        1,
        "idle+stalled viewer must NOT be demoted"
    );
    // F6 (issue #15): the idle→first-frame transition restarts the
    // progress clock, so a sweep immediately after fan-out must not
    // condemn the fresh frame on the strength of the stale pre-idle
    // clock (the rewind above left `progress` 60 s in the past).
    runtime.sweep_leases();
    while let Ok(msg) = rx.try_recv() {
        assert!(
            !(msg.msg_type == "p2p_state" && msg.status == "fallback"),
            "a fresh frame must not be stall-swept off a stale idle clock (F6)"
        );
    }

    // Outstanding bytes + stalled clock → sweep demotes; the log stays as
    // the replay source and drains at the barrier STATE (round 7).
    runtime.force_downlink_stall_for_test("sess-stall", 7);
    runtime.sweep_leases();
    let mut fallback_seen = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.msg_type == "p2p_state" && msg.status == "fallback" {
            fallback_seen = true;
        }
    }
    assert!(fallback_seen, "stall sweep must fall the viewer back");
    use crate::p2p::BarrierKind;
    let replayed = runtime.take_replays_for("sess-stall", 7, BarrierKind::Fallback);
    assert_eq!(replayed.len(), 1, "the one outstanding frame must replay");
    assert!(
        runtime.downlink_probe("sess-stall", 7).is_none(),
        "fully-drained log for a demoted viewer is removed"
    );

    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-stall", 7, Some(0)).await;
    runtime.fan_out("sess-stall", &[7u8; 16]);
    runtime.rewind_downlink_progress_for_test("sess-stall", 7, std::time::Duration::from_secs(4));
    assert_eq!(runtime.sweep_leases(), 0, "the renewed path gets a longer window");
    runtime.rewind_downlink_progress_for_test("sess-stall", 7, std::time::Duration::from_secs(7));
    assert_eq!(runtime.sweep_leases(), 1, "a stalled path still falls back");
}

#[tokio::test]
async fn downlink_log_cleared_when_identity_ends() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-life", 7, Some(0)).await;
    runtime.fan_out("sess-life", &[1u8; 8]);
    assert_eq!(runtime.downlink_probe("sess-life", 7).expect("log").3, 1);

    // Revocation (teardown) ENDS the identity → the log goes with it.
    runtime.revoke_viewer("sess-life", 7);
    assert!(runtime.downlink_probe("sess-life", 7).is_none());
}

/// §9 timeline: the (VIEWER_QUEUE_FRAMES + 1)-th small frame finds a Full
/// per-viewer queue (the viewer stopped reading) and demotes to relay —
/// queue backpressure demotes even when the 2 MiB byte cap is nowhere near
/// (4000 × 64 B ≪ DL_CAP_BYTES). Batch 3b: like every other demote path,
/// the log stays as the replay source behind the fallback barrier.
#[tokio::test]
async fn viewer_queue_full_demotes_to_relay() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-q", 7, Some(0)).await;

    // The viewer handle is never polled → the channel stops draining →
    // the per-viewer queue fills. Flood until the tripping frame.
    let frame = [7u8; 64];
    let mut demoted = false;
    for _ in 0..4000 {
        runtime.fan_out("sess-q", &frame);
        if let Ok(msg) = rx.try_recv() {
            assert_eq!(msg.msg_type, "p2p_state");
            assert_eq!(msg.status, "fallback");
            demoted = true;
            break;
        }
    }
    assert!(demoted, "queue-full must demote within the flood");

    // The log stays as the replay source (round 7: only the barrier STATE
    // rode the FIFO); the pump-side drain replays every logged frame in
    // admission order and drops the emptied entry.
    while let Ok(msg) = rx.try_recv() {
        assert_ne!(msg.msg_type, "__raw_frame", "no backlog rides the FIFO");
    }
    use crate::p2p::BarrierKind;
    let replayed = runtime.take_replays_for("sess-q", 7, BarrierKind::Fallback);
    assert!(!replayed.is_empty(), "the outstanding backlog must replay");
    for bytes in &replayed {
        assert_eq!(bytes, &[7u8; 64]);
    }
    assert!(
        runtime.downlink_probe("sess-q", 7).is_none(),
        "fully-drained log for a demoted viewer is removed"
    );
}

/// Batch 3b (§5.6 closure 1): the recv-watermark commit re-validates the
/// P2P clearance. A frame that already passed the dispatch gate can no
/// longer commit its seq once its lease lapsed or its generation was
/// superseded — clearance and watermark insert are one critical section.
#[tokio::test]
async fn inbound_watermark_commit_revalidates_generation_and_lease() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(64);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject_rx) = P2pRuntime::new(tx, key_store.clone());
    let runtime = Arc::new(runtime);

    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-ib", 7, Some(0)).await;
    runtime.arm_lease("sess-ib", 7);
    let generation = runtime
        .generation_probe("sess-ib", 7)
        .expect("open channel has a generation");

    // A decryptable viewer frame: shared session key, arbitrary AAD — the
    // watermark semantics are under test, not the wire codec.
    let key = [0x33u8; 32];
    key_store.lock().unwrap().insert("sess-ib", key, 1);
    let hdr: &[u8] = b"aad-sess-ib-viewer7";
    let mut ctr = 5u64;
    let sealed5 =
        crate::e2e_crypto::FrameCrypto::encrypt(&key, 7, &mut ctr, hdr, b"payload-5").unwrap();
    let sealed6 =
        crate::e2e_crypto::FrameCrypto::encrypt(&key, 7, &mut ctr, hdr, b"payload-6").unwrap();
    let sealed7 =
        crate::e2e_crypto::FrameCrypto::encrypt(&key, 7, &mut ctr, hdr, b"payload-7").unwrap();
    // Current generation + live lease → the frame decrypts. R2/F3
    // (issue #15): the watermark now advances in the recv gate screen
    // (before dispatch); this path is the clearance + pure decrypt — a
    // refused frame yields NO plaintext, which is the security property
    // (the seq it consumed is inert: a resend would be refused the same
    // way).
    let plain = runtime
        .decrypt_inbound_checked("sess-ib", 7, generation, &key_store, 1, 7, 5, hdr, &sealed5)
        .expect("cleared frame decrypts");
    assert_eq!(plain, b"payload-5");
    assert!(
        runtime
            .decrypt_inbound_checked("sess-ib", 7, generation, &key_store, 1, 7, 6, hdr, &sealed5)
            .unwrap_err()
            .contains("frame nonce does not match header")
    );

    // Lapsed lease → refused, no plaintext ever materializes.
    runtime.backdate_lease("sess-ib", 7, 121);
    assert!(
        runtime
            .decrypt_inbound_checked("sess-ib", 7, generation, &key_store, 1, 7, 6, hdr, &sealed6,)
            .is_err(),
        "lapsed lease must refuse the decrypt"
    );

    // Fresh lease admits again.
    runtime.arm_lease("sess-ib", 7);
    runtime
        .decrypt_inbound_checked("sess-ib", 7, generation, &key_store, 1, 7, 6, hdr, &sealed6)
        .expect("re-armed lease admits");

    // Revocation ends the identity → clearance lost even though the key
    // and lease state are fine.
    runtime.revoke_viewer("sess-ib", 7);
    assert!(
        runtime
            .decrypt_inbound_checked("sess-ib", 7, generation, &key_store, 1, 7, 7, hdr, &sealed7,)
            .is_err(),
        "superseded generation must refuse the decrypt"
    );
}

/// Codex round 3 P1: a path failure (event task exiting via driver end or
/// PathEvent::Failed) is a PATH failure, not an identity end — the
/// retained unacked log must replay onto the relay behind the
/// STATE(fallback) barrier, exactly like a demote. Before the fix,
/// attempt_exit only authored fallback and left the unacked frames stuck
/// in the log forever.
#[tokio::test]
async fn path_exit_replays_unacked_log_behind_fallback_barrier() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (ep, h) = open_viewer(&runtime, &mut rx, "sess-exit", 7, Some(0)).await;

    // One outstanding frame the channel never acked.
    runtime.fan_out("sess-exit", &[1u8; 8]);
    assert_eq!(
        runtime.downlink_probe("sess-exit", 7).expect("log").3,
        1,
        "one unacked frame before the path dies"
    );

    // Kill the path: the event loop exits through attempt_exit (real ICE
    // failure detection takes seconds — run the identical generation-gated
    // exit the event loop calls, see simulate_event_exit).
    let generation = runtime
        .live_generation("sess-exit", 7)
        .expect("live slot at spawn");
    drop(h);
    drop(ep);
    runtime.simulate_event_exit("sess-exit", 7, generation, true);
    // Codex round 7: the exit authors ONLY the STATE(fallback); the log
    // stays whole and the pump drains it when that STATE pops — after the
    // relay un-filters the viewer. A viewer that re-opens later cannot
    // re-arm the filter ahead of the replay either: queued actives of the
    // demoted channel are DROPPED at the pump (unregistered viewer), and a
    // re-open's own active is marker-bound.
    let fb = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("fallback state")
        .expect("outgoing open");
    assert_eq!(fb.msg_type, "p2p_state");
    assert_eq!(fb.status, "fallback");
    assert!(rx.try_recv().is_err(), "no backlog rides the FIFO");
    assert_eq!(
        runtime
            .downlink_probe("sess-exit", 7)
            .expect("log retained")
            .3,
        1,
        "the unacked frame stays logged for the barrier replay"
    );
    use crate::p2p::BarrierKind;
    let replays = runtime.take_replays_for("sess-exit", 7, BarrierKind::Fallback);
    assert_eq!(
        replays,
        vec![vec![1u8; 8]],
        "the unacked frame replays on the barrier"
    );
    // Fully-drained log: entry removed; the next fan-out replays nothing.
    assert!(runtime.downlink_probe("sess-exit", 7).is_none());
    runtime.fan_out("sess-exit", &[2u8; 8]);
    assert!(
        runtime
            .take_replays_for("sess-exit", 7, BarrierKind::Fallback)
            .is_empty()
    );
}

/// Codex round 7 finding 1: a viewer mid-barrier must retain new business
/// frames in its log even while OTHER viewers of the session stay active —
/// the pump's direct relay copy races the barrier and omts drops it while
/// the viewer is filtered — and likewise once the demote has emptied the
/// fan-target list entirely.
#[tokio::test]
async fn fan_out_retains_frames_for_mid_barrier_viewers_of_any_session_state() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-mid", 7, Some(0)).await;
    let (_ep2, _h2) = open_viewer(&runtime, &mut rx, "sess-mid", 8, Some(0)).await;
    runtime.fan_out("sess-mid", &[1u8; 8]);
    assert_eq!(runtime.downlink_probe("sess-mid", 7).expect("log 7").3, 1);
    assert_eq!(runtime.downlink_probe("sess-mid", 8).expect("log 8").3, 1);

    // Stall-demote viewer 7: mid-barrier (replay_pending), viewer 8 stays
    // active. Consume its barrier STATE so the FIFO is quiet.
    runtime.force_downlink_stall_for_test("sess-mid", 7);
    runtime.sweep_leases();
    while let Ok(msg) = rx.try_recv() {
        assert_ne!(msg.msg_type, "__raw_frame");
    }
    let before = runtime.downlink_probe("sess-mid", 7).expect("log 7").3;

    // New frames: viewer 8 gets channel + log copies; the mid-barrier
    // viewer 7 must ALSO retain them (round-7 finding 1).
    runtime.fan_out("sess-mid", &[2u8; 8]);
    assert_eq!(
        runtime.downlink_probe("sess-mid", 7).expect("log 7").3,
        before + 1,
        "mid-barrier viewer retains frames while an active viewer exists"
    );
    assert_eq!(runtime.downlink_probe("sess-mid", 8).expect("log 8").3, 2);

    // Same retention with NO active viewer left (round-6 no-targets case,
    // now the same code path).
    runtime.force_downlink_stall_for_test("sess-mid", 8);
    runtime.sweep_leases();
    while let Ok(msg) = rx.try_recv() {
        assert_ne!(msg.msg_type, "__raw_frame");
    }
    runtime.fan_out("sess-mid", &[3u8; 8]);
    assert_eq!(runtime.downlink_probe("sess-mid", 8).expect("log 8").3, 3);
    // viewer 7 is mid-barrier too now, so this frame retained there as well.
    assert_eq!(
        runtime.downlink_probe("sess-mid", 7).expect("log 7").3,
        before + 2
    );
}

/// Codex round 9 finding 3: a barrier STATE(fallback) that hit a full FIFO
/// is synthesized and processed BY THE WRITE PUMP at its loop top — no FIFO
/// slot is needed, so saturation cannot starve it, and the drain empties
/// the log whole.
#[tokio::test]
async fn fallback_state_lost_to_full_fifo_is_synthesized_by_the_write_pump() {
    // Capacity-1 FIFO so a single message can block the barrier STATE.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(1);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject) = crate::p2p::P2pRuntime::new(tx.clone(), key_store);
    let runtime = Arc::new(runtime);
    let (ep, h) = open_viewer(&runtime, &mut rx, "sess-full", 7, Some(0)).await;
    runtime.fan_out("sess-full", &[1u8; 8]);

    // Occupy the single slot; the exit's fallback try_send cannot enqueue.
    tx.send(TerminalMessage {
        msg_type: "__raw_frame".into(),
        data: "occupy".into(),
        ..Default::default()
    })
    .await
    .expect("occupy");
    let generation = runtime.live_generation("sess-full", 7).expect("live slot");
    drop(h);
    drop(ep);
    runtime.simulate_event_exit("sess-full", 7, generation, true);
    assert_eq!(
        runtime
            .downlink_probe("sess-full", 7)
            .expect("log retained")
            .3,
        1,
        "the residual survives the failed STATE enqueue"
    );

    // The FIFO never got the fallback — only the occupier is there.
    let occupy = rx.recv().await.expect("occupy");
    assert_eq!(occupy.msg_type, "__raw_frame");
    assert!(rx.try_recv().is_err(), "no fallback ever rode the FIFO");

    // The pump synthesizes the barrier STATE at its loop top and drains the
    // log whole — no slot required.
    use crate::p2p::BarrierKind;
    assert!(
        runtime.take_next_pending_barrier_state().is_some(),
        "the pump must synthesize the pending barrier STATE"
    );
    let replays = runtime.take_replays_for("sess-full", 7, BarrierKind::Fallback);
    runtime.note_state_forwarded("sess-full", 7, false);
    assert_eq!(replays, vec![vec![1u8; 8]]);
    assert!(runtime.downlink_probe("sess-full", 7).is_none());
    // Flag self-heals once nothing pends.
    assert!(runtime.take_next_pending_barrier_state().is_none());
}

/// Codex round 7 finding 4: a periodic STATE(active) re-assert already in
/// flight when the demote lands must NOT drain the residual — it pops
/// before the barrier crosses and would strand the replay. The demote
/// clears the arming and the fallback (FIFO fast path here) drains the
/// residual whole.
#[tokio::test]
async fn stale_active_reassert_does_not_steal_residual() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-stale", 7, Some(0)).await;
    runtime.fan_out("sess-stale", &[1u8; 8]);

    // A periodic re-assert enqueued BEFORE the demote (authored the way
    // send_state_gated does; its ownership gating is covered elsewhere).
    runtime.publish_state_for_tests("sess-stale", 7, "active");

    // Demote while the stale active is still queued: the fallback rides the
    // FIFO behind it (fast path — the FIFO has room).
    runtime.force_downlink_stall_for_test("sess-stale", 7);
    runtime.sweep_leases();

    // The pump walks the FIFO in order: the stale active finds nothing
    // armed and drains nothing; the fallback drains the whole log.
    let first = rx.recv().await.expect("fifo");
    assert_eq!(
        (first.msg_type.as_str(), first.status.as_str()),
        ("p2p_state", "active"),
        "the stale re-assert precedes the barrier"
    );
    use crate::p2p::BarrierKind;
    assert!(
        runtime
            .take_replays_for(&first.session_id, first.sender_id, BarrierKind::Active)
            .is_empty(),
        "a stale re-assert must not steal the residual"
    );
    runtime.note_state_forwarded(&first.session_id, first.sender_id, true);
    let second = rx.recv().await.expect("fifo");
    assert_eq!(
        (second.msg_type.as_str(), second.status.as_str()),
        ("p2p_state", "fallback")
    );
    let drained =
        runtime.take_replays_for(&second.session_id, second.sender_id, BarrierKind::Fallback);
    runtime.note_state_forwarded(&second.session_id, second.sender_id, false);
    assert_eq!(drained, vec![vec![1u8; 8]]);
    assert!(runtime.downlink_probe("sess-stale", 7).is_none());
    assert!(runtime.take_next_pending_barrier_state().is_none());
}

/// Codex round 10 finding 1: the synthesized fallback crosses the wire and
/// THEN the FIFO's queued periodic active pops — forwarding it would
/// re-arm omts's filter with no live channel left to flip it off, and
/// every later relay copy of the demoted viewer would be dropped. The pump
/// must drop an active whose viewer is no longer registered.
#[tokio::test]
async fn stale_active_after_synthesized_fallback_cannot_rearm_the_filter() {
    // Capacity-2 FIFO: fill it so the demote's fallback defers to the pump.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(2);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject) = crate::p2p::P2pRuntime::new(tx.clone(), key_store);
    let runtime = Arc::new(runtime);
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-rearm", 7, Some(0)).await;
    runtime.fan_out("sess-rearm", &[1u8; 8]);

    // Queue the periodic re-assert and fill the FIFO to capacity.
    runtime.publish_state_for_tests("sess-rearm", 7, "active");
    tx.send(TerminalMessage {
        msg_type: "__raw_frame".into(),
        data: "occupy".into(),
        ..Default::default()
    })
    .await
    .expect("occupy");

    // Demote: fallback try_send hits the full FIFO -> pending.
    runtime.force_downlink_stall_for_test("sess-rearm", 7);
    runtime.sweep_leases();
    assert_eq!(
        runtime.downlink_probe("sess-rearm", 7).expect("log").3,
        1,
        "the residual waits for the synthesized barrier"
    );

    // Pump: synthesize the fallback first (residual drains, filter off),
    // then the queued stale active pops — the viewer is unregistered, so
    // the pump DROPS it instead of re-arming the filter.
    use crate::p2p::BarrierKind;
    assert!(runtime.take_next_pending_barrier_state().is_some());
    let drained = runtime.take_replays_for("sess-rearm", 7, BarrierKind::Fallback);
    runtime.note_state_forwarded("sess-rearm", 7, false);
    assert_eq!(drained, vec![vec![1u8; 8]]);
    let stale = rx.recv().await.expect("queued stale active");
    assert_eq!(stale.status, "active");
    assert!(
        !runtime.viewer_is_registered(&stale.session_id, stale.sender_id),
        "a demoted channel's active must be recognized as dead"
    );
    // (The pump drops it: no take_replays_for, no note_state_forwarded.)
    let _occupy = rx.recv().await.expect("occupy");

    // Business frame D after the barrier: the relay copy is NOT filtered
    // (the stale active never crossed) and the viewer stays off the log
    // (entry removed at drain) — lossless only because the drop above held.
    runtime.fan_out("sess-rearm", &[4u8; 8]);
    assert!(runtime.downlink_probe("sess-rearm", 7).is_none());

    // Second counterexample from the review: re-open (registered again),
    // then demote again — the re-open's active that is still queued must
    // ALSO be dropped, while its fallback (FIFO fast path now) drains the
    // new residual.
    let (_ep2, _h2) = open_viewer(&runtime, &mut rx, "sess-rearm", 7, Some(0)).await;
    runtime.fan_out("sess-rearm", &[5u8; 8]);
    runtime.publish_state_for_tests("sess-rearm", 7, "active");
    runtime.force_downlink_stall_for_test("sess-rearm", 7);
    runtime.sweep_leases(); // demote #2: fallback₂ rides the FIFO (room now)
    // The queued active₂ pops AFTER the demote — dead, dropped.
    let stale2 = rx.recv().await.expect("re-open active");
    assert_eq!(stale2.status, "active");
    assert!(!runtime.viewer_is_registered(&stale2.session_id, stale2.sender_id));
    // fallback₂ pops: drains the re-open window's residual.
    let fb2 = rx.recv().await.expect("fallback 2");
    assert_eq!(fb2.status, "fallback");
    let drained = runtime.take_replays_for("sess-rearm", 7, BarrierKind::Fallback);
    runtime.note_state_forwarded("sess-rearm", 7, false);
    assert_eq!(drained, vec![vec![5u8; 8]]);
    assert!(runtime.downlink_probe("sess-rearm", 7).is_none());
}

/// Codex round 7 finding 4: a periodic STATE(active) re-assert already in/// Codex round 9 finding 3, re-open interplay: the exit's fallback hit a
/// full FIFO and the viewer re-opens before the pump runs. The synthesized
/// barrier STATE is processed FIRST (loop top, ahead of the FIFO), so the
/// residual replays while omts is provably un-filtered, and the re-open's
/// marker-armed active afterwards finds nothing left to drain.
#[tokio::test]
async fn synthesized_fallback_drains_before_the_reopen_active() {
    // Capacity-2 FIFO: occupy both slots so the exit's fallback try_send
    // cannot enqueue, while the re-open's reply + marker + active still fit
    // once the test drains the blockers.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(2);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject) = crate::p2p::P2pRuntime::new(tx.clone(), key_store);
    let runtime = Arc::new(runtime);
    let (ep, h) = open_viewer(&runtime, &mut rx, "sess-mark", 7, Some(0)).await;
    runtime.fan_out("sess-mark", &[1u8; 8]);

    for i in 0..2 {
        tx.send(TerminalMessage {
            msg_type: "__raw_frame".into(),
            data: format!("occupy-{i}"),
            ..Default::default()
        })
        .await
        .expect("occupy");
    }
    let generation = runtime.live_generation("sess-mark", 7).expect("live slot");
    drop(h);
    drop(ep);
    runtime.simulate_event_exit("sess-mark", 7, generation, true);
    assert_eq!(
        runtime
            .downlink_probe("sess-mark", 7)
            .expect("log retained")
            .3,
        1,
        "fallback STATE lost to the full FIFO — residual survives"
    );
    for _ in 0..2 {
        let occupy = rx.recv().await.expect("occupy");
        assert_eq!(occupy.msg_type, "__raw_frame");
    }

    // Re-offer: open_viewer's walk follows the real pump protocol — the
    // synthesized fallback is processed BEFORE any FIFO message, draining
    // the residual while the viewer is provably un-filtered (its
    // STATE(fallback) is forwarded first); then the re-open's marker arms
    // and its active finds nothing left. The re-offer answers with the
    // confirmed frontier (round 6), not the key-store base.
    let (_ep2, _h2) =
        open_viewer_with_base(&runtime, &mut rx, "sess-mark", 7, Some(0), Some(0)).await;
    use crate::p2p::BarrierKind;
    assert!(runtime.take_next_pending_barrier_state().is_none());
    // The viewer is live again with an emptied running log.
    assert_eq!(
        runtime.downlink_probe("sess-mark", 7).expect("live log").3,
        0
    );
    assert!(
        runtime
            .take_replays_for("sess-mark", 7, BarrierKind::Active)
            .is_empty()
    );
    assert!(
        runtime
            .take_replays_for("sess-mark", 7, BarrierKind::Fallback)
            .is_empty()
    );
}

/// Codex round 8 finding 1: arming must not survive into the NEXT barrier.
/// A marker armed for one re-open, left unconsumed, must not let a later
/// periodic re-assert steal the residual of a subsequent demote — every
/// demote invalidates stale arming.
#[tokio::test]
async fn stale_arming_does_not_survive_a_new_barrier() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-conv", 7, Some(0)).await;
    // open_viewer walked the FIFO pump-style: active₁ forwarded →
    // unfiltered=false.

    // Barrier #1: demote → fallback₁ rides the FIFO (fast path); the pump
    // drains the log whole at its pop and forwards it (unfiltered=true).
    runtime.fan_out("sess-conv", &[1u8; 8]);
    runtime.force_downlink_stall_for_test("sess-conv", 7);
    runtime.sweep_leases();
    let fb1 = rx.recv().await.expect("fallback 1");
    assert_eq!(fb1.status, "fallback");
    use crate::p2p::BarrierKind;
    let drained = runtime.take_replays_for("sess-conv", 7, BarrierKind::Fallback);
    runtime.note_state_forwarded("sess-conv", 7, false);
    assert_eq!(drained, vec![vec![1u8; 8]]);

    // Re-open: the drain removed the emptied entry (viewer was off the fan
    // list), so this is a FRESH open — key-store base again. Force the
    // round-8 shape: a stale arming exists (as if the pump had consumed a
    // re-open marker) when barrier #2 starts below.
    let (_ep2, _h2) = open_viewer(&runtime, &mut rx, "sess-conv", 7, Some(0)).await;
    runtime.arm_barrier("sess-conv", 7);

    // Barrier #2 with a periodic re-assert already queued ahead of
    // fallback₂: the demote cleared the stale arming, so the re-assert
    // drains nothing.
    runtime.fan_out("sess-conv", &[2u8; 8]);
    runtime.publish_state_for_tests("sess-conv", 7, "active");
    runtime.force_downlink_stall_for_test("sess-conv", 7);
    runtime.sweep_leases();
    assert_eq!(
        runtime.downlink_probe("sess-conv", 7).expect("log 2").3,
        1,
        "barrier #2 retains its residual"
    );
    let stale = rx.recv().await.expect("re-assert");
    assert_eq!(stale.status, "active");
    assert!(
        runtime
            .take_replays_for(&stale.session_id, stale.sender_id, BarrierKind::Active)
            .is_empty(),
        "stale arming must not survive a new barrier"
    );
    runtime.note_state_forwarded("sess-conv", 7, true);
    let fb2 = rx.recv().await.expect("fallback 2");
    assert_eq!(fb2.status, "fallback");
    let drained = runtime.take_replays_for("sess-conv", 7, BarrierKind::Fallback);
    runtime.note_state_forwarded("sess-conv", 7, false);
    assert_eq!(drained, vec![vec![2u8; 8]]);
    assert!(runtime.downlink_probe("sess-conv", 7).is_none());
}

/// Codex round 5: a viewer re-offering with a stranded backlog (FIFO was
/// full at demote time, so the residual log is still pending replay) must
/// be answered with its CONFIRMED frontier as the negotiated base — the
/// key-store send counter would seed its watermark past frames it never
/// received and the backlog would be skipped forever.
#[tokio::test]
async fn reoffer_with_backlog_answers_with_confirmed_frontier() {
    // Capacity-1 FIFO: the demote's backlog flush cannot fit behind the
    // STATE(fallback), leaving a residual log — exactly the stranded case.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TerminalMessage>(1);
    let key_store = Arc::new(std::sync::Mutex::new(
        crate::e2e_crypto::SessionKeyStore::new(Duration::from_secs(60)),
    ));
    let (runtime, _inject) = crate::p2p::P2pRuntime::new(tx, key_store);
    let runtime = Arc::new(runtime);
    let (ep, h) = open_viewer(&runtime, &mut rx, "sess-re", 7, Some(0)).await;

    // One logged frame, then the path dies: fallback occupies the FIFO and
    // the backlog flush fails, so the residual log survives with
    // replay_pending set.
    runtime.fan_out("sess-re", &[1u8; 8]);
    let generation = runtime.live_generation("sess-re", 7).expect("live slot");
    drop(h);
    drop(ep);
    runtime.simulate_event_exit("sess-re", 7, generation, true);
    let (acked, _high, unacked, log_len) = runtime
        .downlink_probe("sess-re", 7)
        .expect("residual log retained on FIFO-full");
    assert_eq!((acked, unacked, log_len), (None, 8, 1));

    // Free the FIFO slot (consume the fallback), then re-offer.
    let fb = rx.recv().await.expect("outgoing open");
    assert_eq!(
        (fb.msg_type.as_str(), fb.status.as_str()),
        ("p2p_state", "fallback")
    );

    // A real endpoint blob: apply_remote must succeed for the offer to be
    // answered (empty candidates would fail it and no reply would come).
    let (viewer_ep2, _h2) = omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
        .await
        .expect("viewer endpoint");
    let mut viewer_blob = viewer_ep2.local_blob.clone();
    viewer_blob.stun_hint = None;
    viewer_blob.downlink_acked = Some(0);
    let generation = runtime.reserve_attempt("sess-re", 7).expect("reserve");
    runtime
        .handle_signal(
            "sess-re".into(),
            7,
            43,
            "req-2".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    let reply = rx.recv().await.expect("outgoing open");
    assert_eq!(reply.msg_type, "p2p_signal");
    use base64::Engine;
    let blob = omt_p2p::signal::decode(
        &base64::engine::general_purpose::STANDARD
            .decode(&reply.data)
            .expect("base64"),
    )
    .expect("valid blob");
    assert_eq!(blob.downlink_3b, Some(true));
    assert_eq!(
        blob.downlink_base,
        Some(0),
        "the confirmed frontier (log base), not the send counter (3)"
    );
}

/// Codex round 3: the negotiated-3b marker must survive a demote (the
/// fallback path still emits boundary/attestation records and a
/// re-negotiation can follow) and die only with the viewer's identity.
#[tokio::test]
async fn negotiated_3b_survives_demote_dies_with_identity() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let (_ep, _h) = open_viewer(&runtime, &mut rx, "sess-neg", 7, Some(0)).await;
    assert!(runtime.session_has_3b_viewers("sess-neg"));

    // Demote via queue-full: the marker must stay.
    let frame = [7u8; 64];
    let mut demoted = false;
    for _ in 0..4000 {
        runtime.fan_out("sess-neg", &frame);
        if let Ok(msg) = rx.try_recv() {
            assert_eq!(msg.msg_type, "p2p_state");
            assert_eq!(msg.status, "fallback");
            demoted = true;
            break;
        }
    }
    assert!(demoted, "queue-full must demote within the flood");
    assert!(
        runtime.session_has_3b_viewers("sess-neg"),
        "demote must KEEP the negotiated marker"
    );

    // Identity end (revoke) clears it.
    runtime.revoke_viewer("sess-neg", 7);
    assert!(
        !runtime.session_has_3b_viewers("sess-neg"),
        "identity end clears the marker"
    );
}

/// Codex round 3 P2: a failed/superseded negotiation must not leave 3b
/// capability markers behind — the insert happens only after the
/// generation check (and release_slot_if_current drops them with the slot).
#[tokio::test]
async fn failed_negotiation_leaves_no_3b_marker() {
    let (runtime, mut rx, _inject) = test_runtime_3b();

    let viewer_blob = omt_p2p::signal::SignalBlob {
        ufrag: "uf".into(),
        pwd: "pw".into(),
        fingerprint: "sha-256 00:11".into(),
        candidates: vec!["candidate:1 1 udp 1 127.0.0.1 5000 typ host".into()],
        stun_hint: None,
        downlink_acked: Some(0),
        downlink_3b: None,
        downlink_base: None,
        switch_dwell_ms: None,
        switch_dwell_ack_ms: None,
        tcp_candidates: Vec::new(),
        tcp_proto: None,
        net_kind: None,
    };
    let generation = runtime.reserve_attempt("sess-fail", 7).expect("reserve");
    // The slot dies BEFORE the offer is answered.
    runtime.revoke_viewer("sess-fail", 7);
    runtime
        .handle_signal(
            "sess-fail".into(),
            7,
            42,
            "req-x".into(),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    assert!(
        !runtime.session_has_3b_viewers("sess-fail"),
        "a failed negotiation must not leave a 3b marker"
    );
    // Teardown's defensive fallback STATE may arrive, but the superseded
    // offer itself must never be answered.
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok(msg) = rx.try_recv() {
        assert_ne!(
            msg.msg_type, "p2p_signal",
            "a superseded offer must not be answered"
        );
    }
}

/// Codex round 10/11: the write pump's drop branch and the synthesized
/// barrier arm are load-bearing for the wire-order contract — pin their
/// existence and their ordering in lib.rs, the way the JS wiring tests do.
/// If the drop branch moves BELOW the FIFO hook's drain/forward logic (or
/// disappears), a demoted channel's queued active can re-arm omts's filter
/// after the barrier crossed and silently drop later relay copies.
#[test]
fn write_pump_pin_drop_branch_and_synthesized_barrier() {
    let src = include_str!("lib.rs");
    let synthesize_pos = src
        .find("take_next_pending_barrier_state(")
        .expect("the pump must synthesize deferred barrier STATEs at its loop top");
    let recv_pos = src
        .find("msg = rx.recv()")
        .expect("the pump loop must exist");
    assert!(
        synthesize_pos < recv_pos,
        "synthesized barrier processing must be checked BEFORE recv (loop top)"
    );

    // Within the FIFO STATE hook, the dead-channel active drop must sit
    // before the hook's drain/forward logic.
    let hook_pos = src
        .find("if msg.msg_type == \"p2p_state\"")
        .expect("the FIFO STATE hook must exist");
    let drain_in_hook = src[hook_pos..]
        .find("take_replays_for(")
        .expect("the FIFO STATE hook must drain residuals")
        + hook_pos;
    assert!(
        src[hook_pos..drain_in_hook].contains("viewer_is_registered("),
        "the dead-channel active drop must happen before the hook's drain/forward logic"
    );
}

// ── relay-first switch dwell (2026-11-22) ────────────────────────────────

/// Opens a view with an arbitrary `switch_dwell_ms` offer and returns the
/// viewer endpoint/handle plus the decoded omtc answer (before Open is
/// consumed by the caller). Shared by the dwell tests below.
async fn dwell_offer(
    runtime: &Arc<P2pRuntime>,
    rx: &mut tokio::sync::mpsc::Receiver<TerminalMessage>,
    sid: &str,
    viewer: u32,
    dwell_ms: u32,
) -> (
    omt_p2p::Endpoint,
    omt_p2p::PathHandle,
    omt_p2p::signal::SignalBlob,
) {
    let (viewer_ep, viewer_h) =
        omt_p2p::Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer endpoint");
    let mut viewer_blob = viewer_ep.local_blob.clone();
    viewer_blob.stun_hint = None;
    viewer_blob.switch_dwell_ms = Some(dwell_ms);

    let generation = runtime.reserve_attempt(sid, viewer).expect("reserve");
    runtime
        .handle_signal(
            sid.into(),
            viewer,
            42,
            format!("req-{sid}-{viewer}"),
            omt_p2p::signal::encode(&viewer_blob),
            generation,
        )
        .await;
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reply")
        .expect("outgoing open");
    assert_eq!(reply.msg_type, "p2p_signal");
    use base64::Engine;
    let omtc_blob = omt_p2p::signal::decode(
        &base64::engine::general_purpose::STANDARD
            .decode(&reply.data)
            .expect("base64"),
    )
    .expect("valid blob");
    (viewer_ep, viewer_h, omtc_blob)
}

/// An acked dwell keeps the relay flowing: the channel is not registered
/// for fan-out until Open + dwell + margin, and STATE(active) — the signal
/// that lets omts start filtering relay copies — waits a further overlap.
/// A frame fanned out inside the dwell must not reach the channel at all.
#[tokio::test]
async fn acked_dwell_defers_register_and_active_until_after_overlap() {
    let (runtime, mut rx, _inject_rx) = test_runtime_3b();
    let (viewer_ep, mut viewer_h, omtc_blob) =
        dwell_offer(&runtime, &mut rx, "sess-dwell", 7, 1).await;
    assert_eq!(
        omtc_blob.switch_dwell_ack_ms,
        Some(1),
        "the answerer must echo the honored dwell"
    );
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer open")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {other:?}"),
        None => panic!("viewer driver exited"),
    }

    // Straight after Open: no STATE(active) and no fan-out registration.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "dwell must not publish active at Open"
    );
    runtime.fan_out("sess-dwell", &[1, 2, 3]);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), viewer_h.next())
            .await
            .is_err(),
        "fan-out inside the dwell must not reach the channel"
    );

    // Past Open + dwell + margin the fan-out is registered…
    tokio::time::sleep(Duration::from_millis(700)).await;
    let frame = vec![4, 5, 6];
    runtime.fan_out("sess-dwell", &frame);
    match tokio::time::timeout(Duration::from_secs(2), viewer_h.next())
        .await
        .expect("registered fan-out within 2s")
    {
        Some(PathEvent::Frame(f)) => assert_eq!(f, frame),
        Some(other) => panic!("viewer expected Frame, got {other:?}"),
        None => panic!("viewer driver exited"),
    }
    // …but the overlap has not elapsed yet, so omts still gets no active.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "STATE(active) must wait for the overlap window"
    );

    let state = tokio::time::timeout(Duration::from_secs(4), rx.recv())
        .await
        .expect("active within 4s")
        .expect("outgoing open");
    assert_eq!(state.msg_type, "p2p_state");
    assert_eq!(state.status, "active");

    runtime.revoke_viewer("sess-dwell", 7);
}

/// A channel that dies inside the dwell never registers: no fan-out and no
/// STATE(active); the exit authors only the fallback.
#[tokio::test]
async fn failed_dwell_attempt_never_registers_or_publishes_active() {
    let (runtime, mut rx, _inject_rx) = test_runtime_3b();
    let (viewer_ep, mut viewer_h, omtc_blob) =
        dwell_offer(&runtime, &mut rx, "sess-dwell-fail", 7, 1).await;
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer open")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {other:?}"),
        None => panic!("viewer driver exited"),
    }

    // Kill the viewer channel while the dwell timer is still pending.
    runtime.revoke_viewer("sess-dwell-fail", 7);
    let state = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fallback within 2s")
        .expect("outgoing open");
    assert_eq!(state.msg_type, "p2p_state");
    assert_eq!(state.status, "fallback", "a dead dwell must never go active");

    // Even past the register deadline nothing was registered or published.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !runtime.viewer_is_registered("sess-dwell-fail", 7),
        "a failed dwell attempt must never register viewer fan-out"
    );
    runtime.fan_out("sess-dwell-fail", &[7, 8]);
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), viewer_h.next()).await
    {
        assert!(
            !matches!(ev, PathEvent::Frame(_)),
            "a failed dwell attempt must not register fan-out (got {ev:?})"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "a failed dwell attempt must not publish active later"
    );
}

/// The REAL path-death exit (PathEvent::Failed / driver end), not the
/// revoke authority path: an event task that breaks inside the dwell
/// (before the register deadline) goes through attempt_exit's
/// generation-gated teardown. Nothing was registered or announced yet, so
/// the server gets no STATE at all (there is nothing to demote) — and the
/// register/active deadlines must die with the attempt.
#[tokio::test]
async fn event_exit_inside_dwell_never_registers_or_publishes_active() {
    let (runtime, mut rx, _inject_rx) = test_runtime_3b();
    let (viewer_ep, mut viewer_h, omtc_blob) =
        dwell_offer(&runtime, &mut rx, "sess-dwell-exit", 7, 5000).await;
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer open")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {other:?}"),
        None => panic!("viewer driver exited"),
    }
    let generation = runtime
        .live_generation("sess-dwell-exit", 7)
        .expect("live slot at spawn");
    runtime.simulate_event_exit("sess-dwell-exit", 7, generation, false);

    // Pre-register death authors no STATE: omts was never told this path
    // existed; the viewer learns from its own channel failure.
    assert!(
        tokio::time::timeout(Duration::from_millis(400), rx.recv())
            .await
            .is_err(),
        "a pre-register path death has nothing to announce"
    );

    // Past dwell + margin: the register deadline changed nothing.
    tokio::time::sleep(Duration::from_millis(6000)).await;
    assert!(
        !runtime.viewer_is_registered("sess-dwell-exit", 7),
        "an exited dwell attempt must never register viewer fan-out"
    );
    runtime.fan_out("sess-dwell-exit", &[7, 8]);
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), viewer_h.next()).await
    {
        assert!(
            !matches!(ev, PathEvent::Frame(_)),
            "an exited dwell attempt must not register fan-out later (got {ev:?})"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "an exited dwell attempt must not publish active later"
    );
}

/// Path death INSIDE the overlap window (registered, not yet active): the
/// fan-out registration is removed and ONLY the fallback is authored — the
/// STATE(active) timer must die with the attempt.
#[tokio::test]
async fn event_exit_during_overlap_never_publishes_active() {
    let (runtime, mut rx, _inject_rx) = test_runtime_3b();
    let (viewer_ep, mut viewer_h, omtc_blob) =
        dwell_offer(&runtime, &mut rx, "sess-overlap-exit", 7, 1).await;
    viewer_ep
        .apply_remote(omtc_blob)
        .await
        .expect("viewer applies omtc blob");
    match tokio::time::timeout(Duration::from_secs(10), viewer_h.next())
        .await
        .expect("viewer open")
    {
        Some(PathEvent::Open) => {}
        Some(other) => panic!("viewer expected Open, got {other:?}"),
        None => panic!("viewer driver exited"),
    }
    // Dwell 1 ms + register margin (750 ms): wait until fan-out is
    // registered, then prove it with a real frame.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    runtime.fan_out("sess-overlap-exit", &[4, 5, 6]);
    match tokio::time::timeout(Duration::from_secs(2), viewer_h.next())
        .await
        .expect("registered fan-out within 2s")
    {
        Some(PathEvent::Frame(f)) => assert_eq!(f, vec![4, 5, 6]),
        Some(other) => panic!("viewer expected Frame, got {other:?}"),
        None => panic!("viewer driver exited"),
    }
    let generation = runtime
        .live_generation("sess-overlap-exit", 7)
        .expect("live slot at spawn");
    runtime.simulate_event_exit("sess-overlap-exit", 7, generation, true);

    let state = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fallback within 2s")
        .expect("outgoing open");
    assert_eq!(state.msg_type, "p2p_state");
    assert_eq!(state.status, "fallback");

    // Past the overlap deadline: no active, and fan-out is unregistered.
    tokio::time::sleep(Duration::from_millis(3200)).await;
    assert!(
        !runtime.viewer_is_registered("sess-overlap-exit", 7),
        "a dead overlap attempt must unregister viewer fan-out"
    );
    runtime.fan_out("sess-overlap-exit", &[9]);
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), viewer_h.next()).await
    {
        assert!(
            !matches!(ev, PathEvent::Frame(_)),
            "a dead overlap attempt must unregister fan-out (got {ev:?})"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "a dead overlap attempt must never publish active"
    );
}

/// The ack is clamped to the 5s ceiling regardless of what the viewer asks.
#[tokio::test]
async fn dwell_request_is_clamped_to_max_in_the_ack() {
    let (runtime, mut rx, _inject_rx) = test_runtime_3b();
    let (_viewer_ep, _viewer_h, omtc_blob) =
        dwell_offer(&runtime, &mut rx, "sess-dwell-clamp", 7, 60_000).await;
    assert_eq!(
        omtc_blob.switch_dwell_ack_ms,
        Some(5000),
        "a request above the ceiling must be clamped in the ack"
    );
    runtime.revoke_viewer("sess-dwell-clamp", 7);
}

/// Bulk file downloads must pace to P2P downlink headroom and resume as soon as
/// ACKs drain the unacked log, rather than overflowing DL_CAP_BYTES to relay.
#[tokio::test]
async fn wait_downlink_headroom_paces_and_wakes_on_ack() {
    let (runtime, mut rx, _inject) = test_runtime_3b();
    let sid = "sess-dl-pace";
    let (_ep, _h) = open_viewer(&runtime, &mut rx, sid, 9, Some(0)).await;

    // Push ~1.5 MiB of unacked frames (strictly above 5/8 * 2 MiB pacing watermark, below 2 MiB fallback cap).
    let chunk = vec![0xABu8; 256 * 1024];
    for _ in 0..6 {
        runtime.fan_out(sid, &chunk);
    }
    let (_, sent_high, unacked, _) = runtime.downlink_probe(sid, 9).expect("downlink tracked");
    assert!(unacked > (crate::p2p::DL_CAP_BYTES * 5) / 8);
    assert!(unacked <= crate::p2p::DL_CAP_BYTES);

    let cancel = tokio_util::sync::CancellationToken::new();
    let rt_clone = runtime.clone();
    let cancel_clone = cancel.clone();
    let waiter = tokio::spawn(async move {
        rt_clone.wait_downlink_headroom(sid, 256 * 1024, &cancel_clone).await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!waiter.is_finished(), "must pause when unacked bytes exceed pacing watermark");

    // Advance ACK watermark to free headroom; waiter must wake promptly without fallback.
    assert!(runtime.advance_downlink_acked(sid, 9, sent_high));
    let ok = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("waiter must wake after ACK")
        .unwrap();
    assert!(ok);
    while let Ok(msg) = rx.try_recv() {
        assert!(
            !(msg.msg_type == "p2p_state" && msg.status == "fallback"),
            "paced download must never trigger fallback"
        );
    }
    runtime.revoke_viewer(sid, 9);
}

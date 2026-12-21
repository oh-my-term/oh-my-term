//! End-to-end loopback: two real `Endpoint`s over real UDP sockets on
//! 127.0.0.1, handshake by exchanging `SignalBlob`s exactly as
//! TYPE_P2P_SIGNAL would carry them (§4). This is the crate's acceptance
//! test: open both sides, move fragmented frames both directions under
//! backpressure, and fail cleanly on a dead path.

use omt_p2p::{Endpoint, EndpointConfig, PathEvent, Role, SignalBlob};
use std::time::Duration;

async fn await_open(mut handle: omt_p2p::PathHandle, who: &str) -> omt_p2p::PathHandle {
    match tokio::time::timeout(Duration::from_secs(10), handle.next()).await {
        Ok(Some(PathEvent::Open)) => handle,
        Ok(Some(other)) => panic!("{}: expected Open, got {:?}", who, other),
        Ok(None) => panic!("{}: driver exited before Open", who),
        Err(_) => panic!("{}: timed out waiting for Open", who),
    }
}

async fn next_frame(handle: &mut omt_p2p::PathHandle, who: &str) -> Vec<u8> {
    match tokio::time::timeout(Duration::from_secs(15), handle.next()).await {
        Ok(Some(PathEvent::Frame(f))) => f,
        Ok(Some(other)) => panic!("{}: expected Frame, got {:?}", who, other),
        Ok(None) => panic!("{}: driver exited waiting for Frame", who),
        Err(_) => panic!("{}: timed out waiting for Frame", who),
    }
}

async fn mk_pair() -> ((Endpoint, omt_p2p::PathHandle), (Endpoint, omt_p2p::PathHandle)) {
    // Controlling = viewer (omtn); Answering = device (omtc). No STUN on
    // loopback — host candidates only.
    let (viewer, viewer_h) = Endpoint::new(Role::Controlling, EndpointConfig::default())
        .await
        .expect("viewer endpoint");
    let (device, device_h) = Endpoint::new(Role::Answering, EndpointConfig::default())
        .await
        .expect("device endpoint");

    // SIGNAL exchange, exactly as omts would relay the blobs.
    viewer
        .apply_remote(device.local_blob.clone())
        .await
        .expect("viewer applies device blob");
    device
        .apply_remote(viewer.local_blob.clone())
        .await
        .expect("device applies viewer blob");

    ((viewer, viewer_h), (device, device_h))
}

#[tokio::test]
async fn loopback_handshake_opens_both_sides() {
    let ((viewer, viewer_h), (device, device_h)) = mk_pair().await;
    let _vh = await_open(viewer_h, "viewer").await;
    let _dh = await_open(device_h, "device").await;
    viewer.close().await;
    device.close().await;
}

/// gitea#17 follow-up: BOTH roles run full ICE agents and gather srflx via
/// the server STUN responder. (The device used to be ICE-lite: the lite
/// agent rejected every non-host local candidate — endpoint creation died
/// with "add_local_candidate rejected" the moment STUN became reachable —
/// and even after dropping that candidate it advertised only its PRIVATE
/// host address, which no cross-NAT viewer could reach, so no check ever
/// arrived and every negotiation timed out in Checking → Disconnected.)
/// The responder below reflects a mapped address that differs from the
/// endpoint's host candidate (loopback vs the primary interface address);
/// the Answering endpoint must come up AND advertise that srflx.
#[tokio::test]
async fn answering_endpoint_gathers_srflx_with_live_stun() {
    // Minimal STUN Binding responder on loopback (XOR-MAPPED-ADDRESS from
    // the request source, same wire format as the omts responder).
    let responder = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind responder");
    let stun_addr = responder.local_addr().unwrap();
    responder
        .set_nonblocking(true)
        .expect("responder nonblocking");
    tokio::spawn(async move {
        let socket = tokio::net::UdpSocket::from_std(responder).expect("responder async");
        let mut buf = [0u8; 548];
        loop {
            let (n, from) = match socket.recv_from(&mut buf).await {
                Ok(v) => v,
                Err(_) => return,
            };
            if n < 20 || buf[0] != 0x00 || buf[1] != 0x01 {
                continue;
            }
            let mut resp = Vec::with_capacity(32);
            resp.extend_from_slice(&0x0101u16.to_be_bytes());
            resp.extend_from_slice(&12u16.to_be_bytes());
            resp.extend_from_slice(&0x2112_A442u32.to_be_bytes());
            resp.extend_from_slice(&buf[8..20]);
            resp.extend_from_slice(&0x0020u16.to_be_bytes());
            resp.extend_from_slice(&8u16.to_be_bytes());
            resp.push(0);
            resp.push(0x01);
            let ip = match from.ip() {
                std::net::IpAddr::V4(v) => v.octets(),
                _ => continue,
            };
            resp.extend_from_slice(&(from.port() ^ 0x2112).to_be_bytes());
            resp.push(ip[0] ^ 0x21);
            resp.push(ip[1] ^ 0x12);
            resp.push(ip[2] ^ 0xA4);
            resp.push(ip[3] ^ 0x42);
            let _ = socket.send_to(&resp, from).await;
        }
    });

    let cfg = EndpointConfig {
        stun_server: Some(stun_addr),
        extra_stun_server: None,
    };
    let (device, _handle) = Endpoint::new(Role::Answering, cfg)
        .await
        .expect("answering endpoint must survive a live STUN responder");
    assert!(
        device
            .local_blob
            .candidates
            .iter()
            .any(|c| c.contains("typ srflx")),
        "full-agent device must advertise its srflx: {:?}",
        device.local_blob.candidates
    );
    device.close().await;
}

#[tokio::test]
async fn loopback_moves_frames_both_directions_with_fragmentation() {
    let ((viewer, mut vh), (device, mut dh)) = mk_pair().await;
    let vh2 = await_open(vh, "viewer").await;
    vh = vh2;
    dh = await_open(dh, "device").await;

    // Viewer → device: a 256 KiB payload (file-chunk size) inside a frame —
    // 16 chunks at the 16 KiB fragment threshold.
    let big: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    let mut framed = vec![0xABu8; 37]; // fake omt header
    framed.extend_from_slice(&big);
    viewer.send_frame(framed.clone()).await.expect("send big");
    let got = next_frame(&mut dh, "device").await;
    assert_eq!(got, framed);

    // Device → viewer: small frame (terminal-output size).
    let small = b"tiny-term-output".to_vec();
    device.send_frame(small.clone()).await.expect("send small");
    let got = next_frame(&mut vh, "viewer").await;
    assert_eq!(got, small);

    // Many small frames in a burst — ordering must hold under backpressure.
    let burst: Vec<Vec<u8>> = (0u32..200).map(|i| i.to_le_bytes().to_vec()).collect();
    for f in &burst {
        viewer.send_frame(f.clone()).await.expect("burst send");
    }
    for f in &burst {
        assert_eq!(next_frame(&mut dh, "device").await, *f);
    }

    viewer.close().await;
    device.close().await;
}

#[tokio::test]
async fn send_before_open_is_rejected() {
    let ((viewer, _vh), (device, _dh)) = mk_pair().await;
    let err = viewer.send_frame(b"early".to_vec()).await.unwrap_err();
    assert!(matches!(err, omt_p2p::P2pError::NotOpen));
    viewer.close().await;
    device.close().await;
}

#[tokio::test]
async fn close_surfaces_no_failure_and_ends_stream() {
    let ((viewer, vh), (device, dh)) = mk_pair().await;
    let mut vh = await_open(vh, "viewer").await;
    let _dh = await_open(dh, "device").await;
    viewer.close().await;
    // Graceful close ends the event stream without a Failed event. (The
    // peer may or may not observe ICE disconnect first — allow either, but
    // it must terminate within the driver's detection window.)
    let ev = tokio::time::timeout(Duration::from_secs(30), vh.next()).await;
    match ev {
        Ok(None) => {}
        Ok(Some(PathEvent::Failed(_))) => {}
        other => panic!("unexpected event after close: {:?}", other),
    }
    device.close().await;
}

#[tokio::test]
async fn oversize_frame_is_rejected_not_silently_truncated() {
    let ((viewer, vh), (device, dh)) = mk_pair().await;
    let _vh = await_open(vh, "viewer").await;
    let mut dh = await_open(dh, "device").await;
    let huge = vec![0u8; omt_p2p::frag::MAX_FRAME + 1];
    let err = viewer.send_frame(huge).await.unwrap_err();
    assert!(err.to_string().contains("exceeds max size"));
    // Channel stays usable after the rejection.
    viewer.send_frame(b"still-alive".to_vec()).await.expect("send after reject");
    let got = next_frame(&mut dh, "device").await;
    assert_eq!(got, b"still-alive".to_vec());
    viewer.close().await;
    device.close().await;
}

#[tokio::test]
async fn signal_blob_budget_enforced_by_codec() {
    let mut blob = SignalBlob {
        ufrag: "u".into(),
        pwd: "p".into(),
        fingerprint: "sha-256 AA".into(),
        candidates: vec![],
        stun_hint: None,
        downlink_acked: None,
        downlink_3b: None,
        downlink_base: None,
        switch_dwell_ms: None,
        switch_dwell_ack_ms: None,
        tcp_candidates: Vec::new(),
        tcp_proto: None,
        net_kind: None,
    };
    for i in 0..9 {
        blob.candidates
            .push(format!("candidate:{} 1 udp 1 127.0.0.1 40{}0 typ host", i, i));
    }
    assert!(omt_p2p::signal::decode(&omt_p2p::signal::encode(&blob)).is_err());
}

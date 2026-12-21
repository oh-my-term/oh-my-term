//! End-to-end frame decode + Class A/B enforcement integration test.
//!
//! Ensures the decode guard behaves correctly when driven by real
//! `encode_frame` / `decode_frame_parts` output — not just synthetic Headers.

use omt_common::proto::*;

fn make_frame(msg_type: MsgType, kv: u32, body: &[u8]) -> Vec<u8> {
    let hdr = Header {
        sid: "sess-x".into(),
        r#type: msg_type as i32,
        kv,
        ..Default::default()
    };
    encode_frame(&hdr, body).unwrap()
}

#[test]
fn full_round_trip_class_a_rejected_when_unencrypted() {
    let frame = make_frame(MsgType::TypeCreate, 0, b"does-not-matter");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    let err = decode_server_control(&header, body, Direction::ServerToClient)
        .expect_err("kv=0 TypeCreate must be rejected");
    assert!(matches!(
        err,
        FrameError::UnencryptedClassA {
            msg_type: MsgType::TypeCreate
        }
    ));
}

#[test]
fn full_round_trip_class_a_passes_when_encrypted() {
    let frame = make_frame(MsgType::TypeClaim, 1, b"opaque-ciphertext");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    assert!(decode_server_control(&header, body, Direction::ServerToClient).is_ok());
}

#[test]
fn full_round_trip_class_b_status_rejected_when_body_present() {
    // Spec §6.1: TypeStatus as Class B must be header-only. A body here is
    // exactly the exit_code-smuggling attack vector the split closes.
    use prost::Message;
    let bogus_body = StatusBody {
        status: "exited".into(),
        exit_code: 137,
    }
    .encode_to_vec();
    let frame = make_frame(MsgType::TypeStatus, 0, &bogus_body);
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    let err = decode_server_control(&header, body, Direction::ServerToClient)
        .expect_err("TypeStatus with body must be rejected");
    assert!(matches!(
        err,
        FrameError::ClassBWithBody {
            msg_type: MsgType::TypeStatus,
            ..
        }
    ));
}

#[test]
fn full_round_trip_class_b_status_accepted_when_header_only() {
    let frame = make_frame(MsgType::TypeStatus, 0, b"");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    assert!(decode_server_control(&header, body, Direction::ServerToClient).is_ok());
}

#[test]
fn full_round_trip_reconcile_rejected_server_to_client() {
    let frame = make_frame(MsgType::TypeReconcile, 0, b"");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    let err = decode_server_control(&header, body, Direction::ServerToClient)
        .expect_err("server→client TypeReconcile must be rejected");
    assert!(matches!(err, FrameError::WrongDirectionReconcile));
}

#[test]
fn full_round_trip_reconcile_accepted_client_to_server() {
    let frame = make_frame(MsgType::TypeReconcile, 0, b"");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    assert!(decode_server_control(&header, body, Direction::ClientToServer).is_ok());
}

#[test]
fn data_plane_handshake_types_bypass_guard_at_kv_zero() {
    // Handshake types must fly before a session key exists. Their integrity is
    // enforced inside their own handlers (signature / DH), not by AEAD.
    for t in [
        MsgType::TypeAuth,
        MsgType::TypeRekey,
        MsgType::TypeSessionKey,
    ] {
        let frame = make_frame(t, 0, b"handshake-bytes");
        let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
        assert!(
            decode_server_control(&header, body, Direction::ServerToClient).is_ok(),
            "{:?} must bypass the guard at kv=0 (handshake carve-out)",
            t
        );
    }
}

#[test]
fn data_plane_opaque_types_rejected_at_kv_zero() {
    // Post-handshake opaque types — TypeInput, TypeOutput, TypeFileOp, file
    // chunks — MUST travel kv > 0. A compromised relay forging plaintext
    // here is the keystroke-injection / arbitrary-file-write vector. The
    // gate fires before the body is interpreted, so file_ops::handle_*
    // never runs against forged input.
    //
    // Note: TypeKill is intentionally NOT in this list. omts legitimately
    // emits plaintext TypeKill frames itself (HTTP delete + reconcile
    // orphan cleanup — see handler_terminal.rs and ws_relay/client_message.rs). It carries
    // no secret content — only a session_id — and a compromised omts can
    // already DoS the WebSocket entirely, so allowlisting plaintext
    // TypeKill does not expand the realistic attacker surface. The
    // positive coverage lives in `data_plane_plaintext_session_close_accepted`.
    for t in [
        MsgType::TypeInput,
        MsgType::TypeOutput,
        MsgType::TypeFileOp,
        MsgType::TypeResize,
        MsgType::TypeRefresh,
        MsgType::TypeSnapshot,
        MsgType::TypeFileUploadChunk,
        MsgType::TypeFileDownloadStart,
        MsgType::TypeFileTransferCancel,
    ] {
        let frame = make_frame(t, 0, b"forged-by-compromised-relay");
        let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
        let err = decode_server_control(&header, body, Direction::ServerToClient)
            .expect_err(&format!("{:?} with kv=0 must be rejected", t));
        assert!(
            matches!(err, FrameError::UnencryptedDataPlane { msg_type } if msg_type == t),
            "{:?}: expected UnencryptedDataPlane, got {:?}",
            t,
            err
        );
    }
}

#[test]
fn data_plane_plaintext_session_close_accepted() {
    // Regression for codex review of fd21fcc (issue #65): omts emits
    // plaintext TypeKill frames at handler_terminal.rs:216 (HTTP delete)
    // and ws_relay/client_message.rs (reconcile orphan cleanup). Both go through
    // `terminal_msg_to_frame(&TerminalMessage{msg_type:"kill"})`, which
    // produces a default Header (kv=0). Locking TypeKill out broke
    // legitimate session cleanup — this positive test pins the carve-out
    // and would have caught the regression before merge.
    use omt_common::message::TerminalMessage;
    use omt_common::proto::terminal_msg_to_frame;
    let kill_msg = TerminalMessage {
        msg_type: "kill".to_string(),
        session_id: "sess-x".to_string(),
        ..Default::default()
    };
    let frame = terminal_msg_to_frame(&kill_msg).expect("kill frame must encode");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    assert_eq!(
        header.kv, 0,
        "omts emits kill at kv=0; if that changes, retire this carve-out"
    );
    decode_server_control(&header, body, Direction::ServerToClient)
        .expect("plaintext TypeKill from omts must be accepted by omtc");
}

#[test]
fn data_plane_signed_envelope_types_bypass_guard_at_kv_zero() {
    // SignedMeta + rename request/ack ride plaintext: integrity comes from
    // the Ed25519 signature inside the body. omts emits these itself
    // (handler_devices.rs / handler_terminal.rs / ws_relay/); a positive
    // assertion here prevents an over-eager future tightening from
    // breaking device/session rename or signed-meta broadcast.
    for t in [
        MsgType::TypeSignedMetaPut,
        MsgType::TypeSignedMetaPutAck,
        MsgType::TypeSignedMetaQuery,
        MsgType::TypeSignedMetaQueryReply,
        MsgType::TypeSignedMetaDigest,
        MsgType::TypeDeviceRenameRequest,
        MsgType::TypeDeviceRenameAck,
        MsgType::TypeSessionRenameRequest,
        MsgType::TypeSessionRenameAck,
    ] {
        let frame = make_frame(t, 0, b"signed-envelope");
        let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
        assert!(
            decode_server_control(&header, body, Direction::ServerToClient).is_ok(),
            "{:?} must bypass the guard at kv=0 (Ed25519-signed envelope)",
            t
        );
    }
}

// ── P2P data plane (#208 §4) ──────────────────────────────

#[test]
fn p2p_signal_rejected_at_kv_zero_like_other_data_plane() {
    // SIGNAL is an encrypted data-plane frame (SDP/ICE blobs); a plaintext
    // one from a compromised relay must be refused exactly like INPUT.
    let frame = make_frame(MsgType::TypeP2pSignal, 0, b"fake-sdp");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    let err = decode_server_control(&header, body, Direction::ServerToClient)
        .expect_err("kv=0 TypeP2pSignal must be rejected");
    assert!(matches!(
        err,
        FrameError::UnencryptedDataPlane {
            msg_type: MsgType::TypeP2pSignal
        }
    ));
}

#[test]
fn p2p_signal_accepted_when_encrypted() {
    let frame = make_frame(MsgType::TypeP2pSignal, 3, b"opaque-negotiation-blob");
    let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
    assert!(decode_server_control(&header, body, Direction::ServerToClient).is_ok());
}

#[test]
fn p2p_class_b_types_rejected_with_body() {
    for t in [MsgType::TypeP2pAck, MsgType::TypeP2pState, MsgType::TypeP2pGrant] {
        let frame = make_frame(t, 0, b"smuggled");
        let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
        let err = decode_server_control(&header, body, Direction::ServerToClient)
            .expect_err("Class B p2p frame with body must be rejected");
        assert!(matches!(
            err,
            FrameError::ClassBWithBody { msg_type, .. } if msg_type == t
        ));
    }
}

#[test]
fn p2p_class_b_types_accepted_header_only_both_directions() {
    // ACK is bidirectional (browser→omtc relayed, omtc→browser relayed);
    // STATE is omtc→omts; GRANT is omts→browser plus the browser re-query.
    // All are kv=0 header-only and legal in either decode direction.
    for t in [MsgType::TypeP2pAck, MsgType::TypeP2pState, MsgType::TypeP2pGrant] {
        let frame = make_frame(t, 0, b"");
        let (header, _hdr_bytes, body) = decode_frame_parts(&frame).unwrap();
        assert!(decode_server_control(&header, body, Direction::ServerToClient).is_ok());
        assert!(decode_server_control(&header, body, Direction::ClientToServer).is_ok());
    }
}

#[test]
fn p2p_signal_terminal_message_round_trip() {
    // attempt + blob must survive the TerminalMessage ↔ frame round trip in
    // the shared converter — the duplicate-converter incident class.
    use base64::Engine;
    let blob = vec![7u8; 300];
    let msg = omt_common::message::TerminalMessage {
        msg_type: "p2p_signal".into(),
        session_id: "sess-p2p".into(),
        attempt: 9,
        data: base64::engine::general_purpose::STANDARD.encode(&blob),
        ..Default::default()
    };
    let frame = terminal_msg_to_frame(&msg).unwrap();
    let back = frame_to_terminal_msg(&frame).unwrap();
    assert_eq!(back.msg_type, "p2p_signal");
    assert_eq!(back.attempt, 9);
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&back.data)
            .unwrap(),
        blob
    );
}

#[test]
fn p2p_ack_header_coordinates_round_trip() {
    // The acked watermark rides in header.seq (not the encrypted stamping
    // path); the viewer id for p2p_state rides in header.sender_id.
    let msg = omt_common::message::TerminalMessage {
        msg_type: "p2p_ack".into(),
        session_id: "sess-p2p".into(),
        ack_seq: 4242,
        ..Default::default()
    };
    let frame = terminal_msg_to_frame(&msg).unwrap();
    let (header, body) = decode_frame(&frame).unwrap();
    assert_eq!(header.seq, 4242);
    assert!(body.is_empty());
    let back = frame_to_terminal_msg(&frame).unwrap();
    assert_eq!(back.msg_type, "p2p_ack");
    assert_eq!(back.ack_seq, 4242);

    let msg = omt_common::message::TerminalMessage {
        msg_type: "p2p_state".into(),
        session_id: "sess-p2p".into(),
        status: "active".into(),
        sender_id: 5,
        ..Default::default()
    };
    let frame = terminal_msg_to_frame(&msg).unwrap();
    let (header, body) = decode_frame(&frame).unwrap();
    assert_eq!(header.sender_id, 5);
    assert_eq!(header.status, "active");
    assert!(body.is_empty());
    let back = frame_to_terminal_msg(&frame).unwrap();
    assert_eq!(back.msg_type, "p2p_state");
    assert_eq!(back.sender_id, 5);
    assert_eq!(back.status, "active");
}

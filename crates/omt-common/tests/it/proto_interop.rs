//! Cross-language proto interop test vectors.
//! Run: cargo test -p omt-common --test proto_interop -- --nocapture

use omt_common::proto::*;
use std::fs;
use std::path::PathBuf;

// Repo split v2: the committed vectors live in this crate's fixtures —
// shared with the private JS interop harness, and the public crate carries
// no dependency on files outside its own tree.
fn test_vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/proto_vectors")
}

#[test]
fn generate_rust_encoded_vectors() {
    let dir = test_vectors_dir();

    // Repo split v2: the committed vectors are the public artifact. Default
    // run is read-only — regenerate in memory and verify the committed
    // files still match. OMT_WRITE_PROTO_VECTORS=1 rewrites them (after an
    // intentional wire change; then commit and refresh the JS-side copies).
    let write = std::env::var("OMT_WRITE_PROTO_VECTORS").is_ok();

    // Vector 1: TYPE_OUTPUT with body
    let hdr = Header {
        sid: "session-abc".into(),
        r#type: MsgType::TypeOutput as i32,
        kv: 1,
        seq: 100,
        sender_id: 0,
        ..Default::default()
    };
    let body = b"Hello from Rust!";
    let frame = encode_frame(&hdr, body).unwrap();
    store(&dir, "rust_output.bin", &frame, write);

    // Vector 2: TYPE_CREATE with structured body
    let hdr = Header {
        sid: "session-xyz".into(),
        r#type: MsgType::TypeCreate as i32,
        name: "my-shell".into(),
        device_id: "dev-001".into(),
        ..Default::default()
    };
    let create_body = CreateBody {
        cmd: "/bin/bash".into(),
        args: "-l".into(),
        cwd: "/home/user".into(),
        cols: 120,
        rows: 40,
        env: r#"{"TERM":"xterm-256color"}"#.into(),
        // #211: the agent creation nonce must survive the JS codec byte-exact
        // (legacy layout with an ABSENT field is pinned by the
        // terminal_msg_create_nonce_roundtrip unit test in proto.rs).
        create_nonce: vec![0x77; 32],
    };
    use prost::Message;
    let body_bytes = create_body.encode_to_vec();
    let frame = encode_frame(&hdr, &body_bytes).unwrap();
    store(&dir, "rust_create.bin", &frame, write);

    // Vector 3: TYPE_REFRESH
    let hdr = Header {
        sid: "session-refresh".into(),
        r#type: MsgType::TypeRefresh as i32,
        kv: 5,
        seq: 999,
        sender_id: 42,
        ..Default::default()
    };
    let refresh_body = RefreshBody { max_bytes: 65536, snapshot_v2: None };
    let body_bytes = refresh_body.encode_to_vec();
    let frame = encode_frame(&hdr, &body_bytes).unwrap();
    store(&dir, "rust_refresh.bin", &frame, write);

    // Vector 4: TYPE_CLAIM with req_id + ClaimBody.
    // Exercises MsgType values added in phase 2b (TYPE_CLAIM=12) and the
    // req_id Header field (14), catching JS/Rust codec drift on the new fields.
    let hdr = Header {
        sid: "session-claim".into(),
        r#type: MsgType::TypeClaim as i32,
        kv: 7,
        seq: 1,
        sender_id: 99,
        req_id: "req-42".into(),
        ..Default::default()
    };
    let claim_body = ClaimBody {
        session_ids: vec!["sess-a".into(), "sess-b".into(), "sess-c".into()],
    };
    let body_bytes = claim_body.encode_to_vec();
    let frame = encode_frame(&hdr, &body_bytes).unwrap();
    store(&dir, "rust_claim.bin", &frame, write);
}

/// Write `frame` when explicitly regenerating; otherwise verify the
/// committed fixture matches the fresh encoding byte-for-byte.
fn store(dir: &std::path::Path, name: &str, frame: &[u8], write: bool) {
    let path = dir.join(name);
    if write {
        fs::write(&path, frame).unwrap();
        println!("wrote {}", path.display());
        return;
    }
    let committed = fs::read(&path)
        .unwrap_or_else(|e| panic!("read committed vector {:?}: {e}", path));
    assert_eq!(
        committed, frame,
        "committed {name} drifted — regenerate via \
         OMT_WRITE_PROTO_VECTORS=1 cargo test -p omt-common --test proto_interop"
    );
}

#[test]
fn decode_js_encoded_vectors() {
    let dir = test_vectors_dir();

    let output_path = dir.join("js_output.bin");
    if !output_path.exists() {
        println!("Skipping JS vector decode — run JS test first to generate vectors");
        return;
    }

    // Vector 1: TYPE_OUTPUT
    let frame = fs::read(&output_path).unwrap();
    let (hdr, body) = decode_frame(&frame).unwrap();
    assert_eq!(hdr.sid, "session-abc");
    assert_eq!(hdr.r#type, MsgType::TypeOutput as i32);
    assert_eq!(hdr.kv, 1);
    assert_eq!(hdr.seq, 100);
    assert_eq!(hdr.sender_id, 0);
    assert_eq!(body, b"Hello from JS!");

    // Vector 2: TYPE_CREATE
    let frame = fs::read(dir.join("js_create.bin")).unwrap();
    let (hdr, body) = decode_frame(&frame).unwrap();
    assert_eq!(hdr.sid, "session-xyz");
    assert_eq!(hdr.r#type, MsgType::TypeCreate as i32);
    assert_eq!(hdr.name, "my-shell");
    assert_eq!(hdr.device_id, "dev-001");
    use prost::Message;
    let create = CreateBody::decode(body).unwrap();
    assert_eq!(create.cmd, "/bin/bash");
    assert_eq!(create.args, "-l");
    assert_eq!(create.cols, 120);
    assert_eq!(create.rows, 40);
    // #211: the JS-encoded creation nonce must decode byte-exact.
    assert_eq!(create.create_nonce, vec![0x88; 32]);

    // Vector 3: TYPE_REFRESH
    let frame = fs::read(dir.join("js_refresh.bin")).unwrap();
    let (hdr, body) = decode_frame(&frame).unwrap();
    assert_eq!(hdr.sid, "session-refresh");
    assert_eq!(hdr.r#type, MsgType::TypeRefresh as i32);
    assert_eq!(hdr.kv, 5);
    assert_eq!(hdr.seq, 999);
    assert_eq!(hdr.sender_id, 42);
    let refresh = RefreshBody::decode(body).unwrap();
    assert_eq!(refresh.max_bytes, 65536);

    // Vector 4: TYPE_CLAIM (new in phase 2b) with req_id
    let frame = fs::read(dir.join("js_claim.bin")).unwrap();
    let (hdr, body) = decode_frame(&frame).unwrap();
    assert_eq!(hdr.sid, "session-claim");
    assert_eq!(hdr.r#type, MsgType::TypeClaim as i32);
    assert_eq!(hdr.kv, 7);
    assert_eq!(hdr.sender_id, 99);
    assert_eq!(hdr.req_id, "req-42");
    let claim = ClaimBody::decode(body).unwrap();
    assert_eq!(claim.session_ids, vec!["sess-a", "sess-b", "sess-c"]);

    println!("All JS vectors decoded successfully by Rust");
}

#[test]
fn auth_body_new_fields_round_trip() {
    use prost::Message;

    // AuthBody with new ecdh_signature (field 7) and key_confirm (field 8)
    let body = AuthBody {
        pubkey: "ssh-ed25519 AAAA test-key".into(),
        ecdh_pub: vec![0x04, 0x01, 0x02, 0x03], // P-256 ephemeral pub (truncated for test)
        challenge: vec![0xAA; 32],
        signature: vec![0xBB; 64], // field 4: Ed25519 sig of challenge
        reconnect_token: vec![],
        sender_id: 1,
        ecdh_signature: vec![0xCC; 64], // field 7: anti-MITM binding sig
        key_confirm: vec![0xDD; 32],    // field 8: HMAC key confirmation
        ecdh_pub_echo: vec![0xEE; 32],  // field 9: initiator echo disambiguator
        pubkey_raw: vec![0xFF; 32],     // field 10: raw Ed25519 verifying key
        user_pubkey_raw: vec![0x11; 32], // field 11: browser→omtc user pubkey for #66
        bootstrap_fingerprint: vec![0x22; 32], // field 12: identity + local commit
        // field 13 retired (#25): the HMAC password_proof is reserved on
        // the wire; the OPAQUE fields below replaced it.
        register_key: false,             // field 14: registration vs re-auth intent
        auth_issued_at: 1_700_000_000,   // field 15: registration issue time (be-u64)
        pake_request: vec![0x33; 16],    // field 16: OPAQUE KE1
        pake_response: vec![0x44; 32],   // field 17: OPAQUE KE2
        pake_finish: vec![0x55; 48],     // field 18: OPAQUE KE3
        identity_handshake: Some(omt_common::proto::v3::TerminalIdentityHandshake {
            version: 2,
            flight: 1,
            browser_signature: 2,
            device_signature: 1,
            key_exchange: 1,
            aead: 1,
            device_id: "test-device".into(),
            authorization: 1,
        }),
    };
    let encoded = body.encode_to_vec();
    let decoded = AuthBody::decode(encoded.as_slice()).unwrap();
    assert_eq!(decoded.identity_handshake, body.identity_handshake);

    assert_eq!(decoded.pubkey, "ssh-ed25519 AAAA test-key");
    assert_eq!(decoded.ecdh_pub, vec![0x04, 0x01, 0x02, 0x03]);
    assert_eq!(decoded.challenge, vec![0xAA; 32]);
    assert_eq!(decoded.signature, vec![0xBB; 64]);
    assert_eq!(decoded.sender_id, 1);
    assert_eq!(decoded.ecdh_signature, vec![0xCC; 64]);
    assert_eq!(decoded.key_confirm, vec![0xDD; 32]);
    assert_eq!(decoded.ecdh_pub_echo, vec![0xEE; 32]);
    assert_eq!(decoded.pubkey_raw, vec![0xFF; 32]);
    assert_eq!(decoded.bootstrap_fingerprint, vec![0x22; 32]);
    assert!(!decoded.register_key);
    assert_eq!(decoded.auth_issued_at, 1_700_000_000);
    assert_eq!(decoded.pake_request, vec![0x33; 16]);
    assert_eq!(decoded.pake_response, vec![0x44; 32]);
    assert_eq!(decoded.pake_finish, vec![0x55; 48]);
}

#[test]
fn rekey_body_new_fields_round_trip() {
    use prost::Message;

    // RekeyBody with new signature (field 5) and key_confirm (field 6)
    let body = RekeyBody {
        reconnect_token: vec![0x11; 32],
        ecdh_pub: vec![0x04, 0xAA, 0xBB, 0xCC], // P-256 ephemeral pub (truncated for test)
        new_reconnect_token: vec![0x22; 32],
        sender_id: 2,
        signature: vec![0x33; 64],     // field 5: anti-MITM binding sig
        key_confirm: vec![0x44; 32],   // field 6: HMAC key confirmation from omtc
        ecdh_pub_echo: vec![0x55; 32], // field 7: initiator echo disambiguator
    };
    let encoded = body.encode_to_vec();
    let decoded = RekeyBody::decode(encoded.as_slice()).unwrap();

    assert_eq!(decoded.reconnect_token, vec![0x11; 32]);
    assert_eq!(decoded.ecdh_pub, vec![0x04, 0xAA, 0xBB, 0xCC]);
    assert_eq!(decoded.new_reconnect_token, vec![0x22; 32]);
    assert_eq!(decoded.sender_id, 2);
    assert_eq!(decoded.signature, vec![0x33; 64]);
    assert_eq!(decoded.key_confirm, vec![0x44; 32]);
    assert_eq!(decoded.ecdh_pub_echo, vec![0x55; 32]);
}

#[test]
fn observer_channel_bodies_round_trip() {
    use prost::Message;

    let hello = ObserverHelloBody {
        channel_id: "chan-1".into(),
        resume_token: vec![0x01, 0x02, 0x03],
        last_acked_seq: 41,
        session_epoch_hint: 7,
        keep_active_p2p: true,
        resume_active_p2p: true,
    };
    let hello_decoded = ObserverHelloBody::decode(hello.encode_to_vec().as_slice()).unwrap();
    assert_eq!(hello_decoded.channel_id, "chan-1");
    assert_eq!(hello_decoded.resume_token, vec![0x01, 0x02, 0x03]);
    assert_eq!(hello_decoded.last_acked_seq, 41);
    assert_eq!(hello_decoded.session_epoch_hint, 7);
    assert!(hello_decoded.keep_active_p2p);
    assert!(hello_decoded.resume_active_p2p);

    let ack = ObserverHelloAckBody {
        channel_id: "chan-1".into(),
        resume_token: vec![0x09, 0x08, 0x07],
        connection_epoch: 3,
        result: ObserverResumeResult::Replay as i32,
        replay_from_seq: 42,
        replay_to_seq: 45,
        p2p_decision: "grant".into(),
        p2p_stun_addr: "stun.example.test:3478".into(),
        p2p_policy_flags: 0,
        relay_probe: true,
        active_p2p_preserved: true,
        relay_node_id: 2,
    };
    let ack_decoded = ObserverHelloAckBody::decode(ack.encode_to_vec().as_slice()).unwrap();
    assert_eq!(ack_decoded.channel_id, "chan-1");
    assert_eq!(ack_decoded.resume_token, vec![0x09, 0x08, 0x07]);
    assert_eq!(ack_decoded.connection_epoch, 3);
    assert_eq!(ack_decoded.result, ObserverResumeResult::Replay as i32);
    assert_eq!(ack_decoded.replay_from_seq, 42);
    assert_eq!(ack_decoded.replay_to_seq, 45);
    // P2P data plane (#208 §4): grant decision + advertised STUN endpoint.
    assert_eq!(ack_decoded.p2p_decision, "grant");
    assert_eq!(ack_decoded.p2p_stun_addr, "stun.example.test:3478");
    assert!(ack_decoded.relay_probe);
    assert!(ack_decoded.active_p2p_preserved);
    assert_eq!(ack_decoded.relay_node_id, 2);
}

#[test]
fn header_no_comp_field() {
    use prost::Message;

    // Verify comp field no longer exists in Header; field 6 is reserved/unused
    let hdr = Header {
        sid: "test-no-comp".into(),
        r#type: MsgType::TypeOutput as i32,
        kv: 2,
        seq: 10,
        sender_id: 1,
        ..Default::default()
    };
    let encoded = hdr.encode_to_vec();
    let decoded = Header::decode(encoded.as_slice()).unwrap();
    assert_eq!(decoded.sid, "test-no-comp");
    assert_eq!(decoded.kv, 2);
    assert_eq!(decoded.seq, 10);
    assert_eq!(decoded.sender_id, 1);
    // field 6 is reserved — no comp field accessible
}

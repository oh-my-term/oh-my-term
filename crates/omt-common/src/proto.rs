//! v3 protobuf types and binary frame codec.
//!
//! Wire format: [hdr_len: 2B u16BE][header: protobuf][body: bytes]

pub mod v3 {
    include!(concat!(env!("OUT_DIR"), "/omt.v3.rs"));
}

pub use v3::*;

/// Session-key namespace for device-level operations, separate from PTYs.
pub const DEVICE_CONTROL_SID: &str = "@device";

pub fn is_device_control_sid(sid: &str) -> bool {
    sid == DEVICE_CONTROL_SID || sid.strip_prefix("@device/").is_some_and(|id| {
        !id.is_empty() && id.len() <= 128
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}


/// Wire-protocol classification per spec §6.1 (P0-B message plane split).
///
/// - **A**: must travel E2E encrypted (`header.kv > 0`). Body is interpreted on the
///   client side; any server-synthesized instance is rejected at decode.
/// - **B**: server-control, header-only metadata. Body MUST be empty; the UI treats
///   it as a hint to cross-reference against the E2E-authenticated stream.
/// - **Data**: opaque hot path (terminal I/O, auth handshake, resize, etc.).
///   Classification does not apply — these always carry a body and are
///   subject to their own AEAD / handshake rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgClass {
    A,
    B,
    Data,
}

/// P2P relay-policy flags carried on `Header.policy_flags` (TYPE_P2P_GRANT)
/// and `ObserverHelloAckBody.p2p_policy_flags` (relay allowlist §5).
///
/// bit0 = the viewer may fall back to the relayed input path; bit1 = the
/// sender expresses a policy at all. An all-zero value means "no policy" —
/// pre-allowlist servers keep the fallback allowed, and viewers must treat
/// unknown-flag words the same way (defaults keep old pairs working).
pub const P2P_POLICY_FLAG_RELAY_ALLOWED: u32 = 1 << 0;
pub const P2P_POLICY_FLAG_PRESENT: u32 = 1 << 1;

/// Classify a message type per spec §6.1.
///
/// New `MsgType` variants MUST be added here before they are allowed on the wire,
/// otherwise `decode_server_control` will silently treat them as data-plane.
pub fn msg_class(t: MsgType) -> MsgClass {
    match t {
        // Class A — session-behavioral, free-text, or ownership reassignment.
        MsgType::TypeCreate
        | MsgType::TypeCreateAck
        | MsgType::TypeListSessions
        | MsgType::TypeListSessionsReply
        | MsgType::TypeViewerStatus
        | MsgType::TypeViewerSnapshotBegin
        | MsgType::TypeViewerP2pAck
        | MsgType::TypeError
        | MsgType::TypeFilesCwd
        | MsgType::TypeClaim
        | MsgType::TypeClaimPrompt
        | MsgType::TypeClaimAck
        | MsgType::TypeHeartbeat
        | MsgType::TypeTofuChallenge
        | MsgType::TypeTofuCode => MsgClass::A,

        // Class B — narrow connectivity / routing hints, header-only.
        // TypeTakeoverComplete and TypeHandoff are transport-level signals
        // emitted at device WS takeover time, BEFORE any session has completed
        // E2E auth, so they cannot carry kv > 0. They have no body and no
        // secret content — a forged takeover_complete only flips the client's
        // output-forwarding gate, and a forged handoff only asks the evicted
        // transport to exit cleanly; all payloads remain AEAD-protected by the
        // per-session keys.
        MsgType::TypeStatus
        | MsgType::TypeReconcile
        | MsgType::TypeClientDisconnected
        | MsgType::TypeDeviceReconnected
        | MsgType::TypeSnapshotBegin
        | MsgType::TypeHandoff
        | MsgType::TypeTakeoverComplete
        // Multi-node §4 routing coordinates: header-only, no user content
        // (a ≤5-digit node number). Encrypted node_id is unroutable.
        | MsgType::TypeMoved
        | MsgType::TypeReconnectHint
        // P2P data plane (p2p-data-plane §4): flow-control / path-state /
        // grant coordinates. Header-only by the same argument as the multi-node
        // routing coordinates — omts needs them to gate relay behavior (ring
        // degradation, broadcast filtering, attempt routing). ACK's seq value
        // describes the counterparty's seq space itself and cannot be
        // AEAD-wrapped (chicken-and-egg with the nonce); the value is
        // availability-only. STATE is authored by omtc, not the browser, so a
        // lying viewer cannot forge it. GRANT decisions are omts-generated.
        | MsgType::TypeP2pAck
        | MsgType::TypeP2pState
        | MsgType::TypeP2pGrant
        // omts echoes a connection-local request ID and never forwards it to omtc.
        | MsgType::TypeRelayProbe => MsgClass::B,

        // Data plane — opaque, AEAD-protected (terminal I/O, auth) or
        // endpoint-signed (signed-meta: server-visible, Ed25519-verified at browser/omtc).
        MsgType::TypeOutput
        | MsgType::TypeInput
        | MsgType::TypeResize
        | MsgType::TypeRefresh
        | MsgType::TypeFileOp
        | MsgType::TypeAuth
        | MsgType::TypeKeyReq
        | MsgType::TypeSessionKey
        | MsgType::TypeRekey
        | MsgType::TypeSnapshot
        // Snapshot V2 (gitea#8): encrypted data-plane frames (kv>0, seq>0).
        // The relay never reads the body — the wire subtype lives inside it,
        // riding the same AEAD/seq machinery as any data frame.
        | MsgType::TypeSnapshotV2
        | MsgType::TypeKill
        | MsgType::TypeSignedMetaPut
        | MsgType::TypeSignedMetaPutAck
        | MsgType::TypeSignedMetaQuery
        | MsgType::TypeSignedMetaQueryReply
        | MsgType::TypeSignedMetaDigest
        // Device rename request/ack (Sprint 2 B1). Data class — integrity comes
        // from the Ed25519-signed SignedMetaEntry returned in the ack; omts only
        // forwards the envelope.
        | MsgType::TypeDeviceRenameRequest
        | MsgType::TypeDeviceRenameAck
        // Session rename request/ack. Same shape as device rename: omts relays
        // the envelope; integrity comes from the omtc-signed SignedMetaEntry
        // (scope=session, field=name) inside the ack.
        | MsgType::TypeSessionRenameRequest
        | MsgType::TypeSessionRenameAck
        // Browser pubkey authorization request/ack. omts relays a
        // browser-signed intent to omtc; omtc verifies it before touching
        // authorized_keys and returns a server-visible result ack.
        | MsgType::TypeAuthorizePubkeyRequest
        | MsgType::TypeAuthorizePubkeyAck
        // Browser↔omts observer-channel recovery control. These bodies must
        // remain server-visible and are never forwarded to omtc.
        | MsgType::TypeObserverHello
        | MsgType::TypeObserverHelloAck
        | MsgType::TypeObserverAck
        | MsgType::TypeObserverReplayDone
        // Chunked file transfer (Sprint: file-transfer-chunking). Same Data
        // class as TypeFileOp — opaque payloads (chunked file bytes) carried
        // E2E-encrypted between browser and omtc; omts only relays.
        | MsgType::TypeFileUploadChunk
        | MsgType::TypeFileUploadChunkResp
        | MsgType::TypeFileDownloadStart
        | MsgType::TypeFileDownloadStartResp
        | MsgType::TypeFileDownloadChunk
        | MsgType::TypeFileTransferCancel
        // P2P negotiation signaling: opaque blobs (SDP / ICE creds /
        // candidates) E2E-encrypted between browser and omtc like any other
        // data-plane frame; omts relays point-to-point without reading.
        | MsgType::TypeP2pSignal => MsgClass::Data,
    }
}

/// Convenience predicate: is this type Class A?
pub fn is_class_a(t: MsgType) -> bool {
    msg_class(t) == MsgClass::A
}

/// Convenience predicate: is this type Class B?
pub fn is_class_b(t: MsgType) -> bool {
    msg_class(t) == MsgClass::B
}

/// Data-plane subclass: may this type legitimately arrive with `kv == 0`?
///
/// Two reasons a Data-plane frame is allowed plaintext:
///
/// 1. **Handshake** — fired before a session key exists; integrity comes from
///    an internal signature/MAC layer rather than the AEAD envelope.
/// 2. **Ed25519-signed envelope** — body carries a `SignedMetaEntry` whose
///    Ed25519 signature is the integrity anchor. Server-visible by design;
///    transport encryption adds nothing.
///
/// Every other Data-plane type carries either secret content (PTY I/O, file
/// bytes) or omtc-side side-effects (file write, kill). Those MUST travel
/// `kv > 0` post-handshake — accepting them in plaintext lets a compromised
/// `omts` inject keystrokes or write files on every connected `omtc`.
///
/// Keep this allowlist tight. If you add a new MsgType and it shouldn't be
/// here, the existing test gates (`decode_server_control_rejects_data_plane_*`)
/// will keep it out. If it SHOULD be here, add it explicitly with a comment
/// explaining why plaintext is safe for that type.
pub fn data_plane_plaintext_allowed(t: MsgType) -> bool {
    matches!(
        t,
        // Handshake — no session key yet, integrity by other means.
        MsgType::TypeAuth
            | MsgType::TypeRekey
            | MsgType::TypeSessionKey
            // Ed25519-signed envelopes — server-visible by design, integrity
            // anchored in the SignedMetaEntry signature (verified at the peer).
            | MsgType::TypeSignedMetaPut
            | MsgType::TypeSignedMetaPutAck
            | MsgType::TypeSignedMetaQuery
            | MsgType::TypeSignedMetaQueryReply
            | MsgType::TypeSignedMetaDigest
            // Server-initiated rename request/ack pair. Request body has no
            // secret (admin asks omtc to rename itself); ack returns a
            // freshly-Ed25519-signed SignedMetaEntry whose signature is the
            // integrity anchor. Both flow at kv=0 — see omts handler_devices.rs
            // and handler_terminal.rs.
            //
            // Known residual: a compromised omts can request arbitrary names;
            // the ack signature only attests to omtc's compliance, not user
            // intent. Closing this requires a browser-signed rename intent and
            // is tracked separately. The codec does not enforce that here.
            | MsgType::TypeDeviceRenameRequest
            | MsgType::TypeDeviceRenameAck
            | MsgType::TypeSessionRenameRequest
            | MsgType::TypeSessionRenameAck
            // Browser pubkey authorization. The request body carries the
            // browser-signed intent verified by omtc; the ack is a
            // server-visible operation result.
            | MsgType::TypeAuthorizePubkeyRequest
            | MsgType::TypeAuthorizePubkeyAck
            // Browser↔omts observer-channel recovery control. These messages
            // are plaintext with bodies because omts must read channel_id,
            // resume_token, and ack watermarks. They never traverse the omtc
            // path, so this allowlist does not weaken browser↔omtc secrecy.
            | MsgType::TypeObserverHello
            | MsgType::TypeObserverHelloAck
            | MsgType::TypeObserverAck
            | MsgType::TypeObserverReplayDone
            // Server-originated session close. omts emits plaintext TypeKill
            // for HTTP DELETE (`handler_terminal.rs`) and reconcile
            // orphan cleanup (`ws_relay/client_message.rs`). The body carries only a
            // session_id — no secret content, no path argument, no input.
            // A compromised omts can already DoS the WebSocket entirely, so
            // accepting plaintext TypeKill does not widen the realistic
            // attacker surface. Pinned by the
            // `data_plane_plaintext_session_close_accepted` integration test.
            | MsgType::TypeKill
    )
}

/// Direction of a frame relative to the decoding endpoint, used by
/// `decode_server_control` to enforce spec §6.1 direction constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Server originated, client is decoding — e.g., a frame arriving in `omtc-lib`.
    ServerToClient,
    /// Client originated, server is decoding — e.g., a frame arriving in `omts::ws_relay`.
    ClientToServer,
}

/// Codec-level enforcement of spec §6.1 (P0-B).
///
/// Call this exactly once per incoming control frame (NOT per data frame) before
/// any body interpretation. `header.r#type` must already have been converted to
/// a valid `MsgType`; the caller handles unknown-int cases via the existing
/// `MsgType::try_from` fallout.
///
/// The four branches mirror the pseudocode in spec §6.1, plus the
/// post-revision Data-plane plaintext closure:
/// 1. Class A with `kv == 0` → `UnencryptedClassA`
/// 2. Class B with non-empty body → `ClassBWithBody`
/// 3. `TypeReconcile` in server→client direction → `WrongDirectionReconcile`
/// 4. Data-plane with `kv == 0`, not in the handshake/signed-envelope
///    allowlist → `UnencryptedDataPlane`. Closes the gap that let a
///    compromised relay inject `TypeInput` / `TypeFileOp` plaintext.
pub fn decode_server_control(
    header: &Header,
    body: &[u8],
    direction: Direction,
) -> Result<(), FrameError> {
    let msg_type = MsgType::try_from(header.r#type)
        .map_err(|_| FrameError::UnknownMsgType(format!("int:{}", header.r#type)))?;

    // Branch 1: Class A must carry an encryption key version.
    if is_class_a(msg_type) && header.kv == 0 {
        return Err(FrameError::UnencryptedClassA { msg_type });
    }

    // Branch 2: Class B bodies MUST be empty.
    if is_class_b(msg_type) && !body.is_empty() {
        return Err(FrameError::ClassBWithBody {
            msg_type,
            body_len: body.len(),
        });
    }

    // Branch 3: TypeReconcile is client→server only.
    if msg_type == MsgType::TypeReconcile && direction == Direction::ServerToClient {
        return Err(FrameError::WrongDirectionReconcile);
    }

    // Branch 4: Data-plane plaintext is only legal for the handshake +
    // Ed25519-signed allowlist. Any other Data-plane type at kv=0 is a
    // forged frame from a compromised relay (the legitimate omtc/browser
    // encoders refuse to send those plaintext, see
    // `omtc-lib/src/lib.rs::encode_msg_with_encryption` and
    // `web/src/js/proto.js::_sendFrame`).
    if msg_class(msg_type) == MsgClass::Data
        && header.kv == 0
        && !data_plane_plaintext_allowed(msg_type)
    {
        return Err(FrameError::UnencryptedDataPlane { msg_type });
    }

    Ok(())
}

use prost::Message;

use crate::message::TerminalMessage;

/// Maximum body size: 1 MB.
pub const MAX_BODY_SIZE: usize = 1024 * 1024;

/// Frame codec error.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame too short: need at least 2 bytes, got {0}")]
    TooShort(usize),
    #[error("header length {hdr_len} exceeds available data {available}")]
    HeaderOverflow { hdr_len: usize, available: usize },
    #[error("body size {0} exceeds maximum {MAX_BODY_SIZE}")]
    BodyTooLarge(usize),
    #[error("header too large: {0} bytes exceeds u16 maximum")]
    HeaderTooLarge(usize),
    #[error("protobuf decode error: {0}")]
    ProtoDecode(#[from] prost::DecodeError),
    #[error("unknown msg_type string: {0}")]
    UnknownMsgType(String),
    #[error("TYPE_SNAPSHOT_V2 frame must carry status=\"snapshot\" (wire-spec gitea#8)")]
    SnapshotStatusRequired,
    #[error("invalid SnapshotRequestV2 on refresh: {0}")]
    InvalidSnapshotRequest(String),
    #[error("Class A message {msg_type:?} arrived with kv=0 (unencrypted); spec §6.1 requires E2E")]
    UnencryptedClassA { msg_type: MsgType },
    #[error(
        "Class B message {msg_type:?} carried non-empty body ({body_len} bytes); spec §6.1 forbids"
    )]
    ClassBWithBody { msg_type: MsgType, body_len: usize },
    #[error(
        "TypeReconcile received in server→client direction; spec §6.1 enforces client→server only"
    )]
    WrongDirectionReconcile,
    #[error(
        "Data-plane message {msg_type:?} arrived with kv=0 (unencrypted); only handshake and Ed25519-signed envelopes may carry kv=0"
    )]
    UnencryptedDataPlane { msg_type: MsgType },
}

/// Encode a header + body into the v3 binary frame format.
///
/// Wire format: `[hdr_len: 2B u16BE][header: protobuf][body: bytes]`
pub fn encode_frame(header: &Header, body: &[u8]) -> Result<Vec<u8>, FrameError> {
    let hdr_bytes = header.encode_to_vec();
    if hdr_bytes.len() > u16::MAX as usize {
        return Err(FrameError::HeaderTooLarge(hdr_bytes.len()));
    }
    if body.len() > MAX_BODY_SIZE {
        return Err(FrameError::BodyTooLarge(body.len()));
    }
    let hdr_len = hdr_bytes.len() as u16;
    let mut frame = Vec::with_capacity(2 + hdr_bytes.len() + body.len());
    frame.extend_from_slice(&hdr_len.to_be_bytes());
    frame.extend_from_slice(&hdr_bytes);
    frame.extend_from_slice(body);
    Ok(frame)
}

/// Decode a v3 binary frame into header, raw header bytes (for AAD), and body.
pub fn decode_frame_parts(frame: &[u8]) -> Result<(Header, &[u8], &[u8]), FrameError> {
    if frame.len() < 2 {
        return Err(FrameError::TooShort(frame.len()));
    }
    let hdr_len = u16::from_be_bytes([frame[0], frame[1]]) as usize;
    let available = frame.len() - 2;
    if hdr_len > available {
        return Err(FrameError::HeaderOverflow { hdr_len, available });
    }
    let hdr_bytes = &frame[2..2 + hdr_len];
    let body = &frame[2 + hdr_len..];
    if body.len() > MAX_BODY_SIZE {
        return Err(FrameError::BodyTooLarge(body.len()));
    }
    let header = Header::decode(hdr_bytes)?;
    Ok((header, hdr_bytes, body))
}

/// Decode a v3 binary frame into header + body.
///
/// Returns `(Header, &[u8])` where the body slice borrows from `frame`.
pub fn decode_frame(frame: &[u8]) -> Result<(Header, &[u8]), FrameError> {
    let (header, _, body) = decode_frame_parts(frame)?;
    Ok((header, body))
}

/// Map string msg_type to MsgType enum. Returns `None` for unknown strings
/// (caller should surface this as `FrameError::UnknownMsgType` rather than
/// silently routing unknown data to `TypeOutput`).
pub fn msg_type_from_str(s: &str) -> Option<MsgType> {
    Some(match s {
        "output" => MsgType::TypeOutput,
        "input" => MsgType::TypeInput,
        "status" => MsgType::TypeStatus,
        "create" => MsgType::TypeCreate,
        "create_ack" => MsgType::TypeCreateAck,
        "resize" => MsgType::TypeResize,
        "refresh" => MsgType::TypeRefresh,
        "snapshot" => MsgType::TypeSnapshot,
        "snapshot_v2" => MsgType::TypeSnapshotV2,
        "claim" => MsgType::TypeClaim,
        "reconcile" => MsgType::TypeReconcile,
        "handoff" => MsgType::TypeHandoff,
        "takeover_complete" => MsgType::TypeTakeoverComplete,
        "client_disconnected" => MsgType::TypeClientDisconnected,
        "device_reconnected" => MsgType::TypeDeviceReconnected,
        "snapshot_begin" => MsgType::TypeSnapshotBegin,
        "files_cwd" => MsgType::TypeFilesCwd,
        "kill" => MsgType::TypeKill,
        "error" => MsgType::TypeError,
        "claim_prompt" => MsgType::TypeClaimPrompt,
        "claim_ack" => MsgType::TypeClaimAck,
        "heartbeat" => MsgType::TypeHeartbeat,
        "tofu_challenge" => MsgType::TypeTofuChallenge,
        "tofu_code" => MsgType::TypeTofuCode,
        "device_rename_request" => MsgType::TypeDeviceRenameRequest,
        "device_rename_ack" => MsgType::TypeDeviceRenameAck,
        "session_rename_request" => MsgType::TypeSessionRenameRequest,
        "session_rename_ack" => MsgType::TypeSessionRenameAck,
        "authorize_pubkey_request" => MsgType::TypeAuthorizePubkeyRequest,
        "authorize_pubkey_ack" => MsgType::TypeAuthorizePubkeyAck,
        "observer_hello" => MsgType::TypeObserverHello,
        "observer_hello_ack" => MsgType::TypeObserverHelloAck,
        "observer_ack" => MsgType::TypeObserverAck,
        "observer_replay_done" => MsgType::TypeObserverReplayDone,
        "moved" => MsgType::TypeMoved,
        "reconnect_hint" => MsgType::TypeReconnectHint,
        "auth" => MsgType::TypeAuth,
        "key_req" => MsgType::TypeKeyReq,
        "session_key" => MsgType::TypeSessionKey,
        "rekey" => MsgType::TypeRekey,
        "file_op" => MsgType::TypeFileOp,
        "signed_meta_put" => MsgType::TypeSignedMetaPut,
        "signed_meta_put_ack" => MsgType::TypeSignedMetaPutAck,
        "signed_meta_query" => MsgType::TypeSignedMetaQuery,
        "signed_meta_query_reply" => MsgType::TypeSignedMetaQueryReply,
        "signed_meta_digest" => MsgType::TypeSignedMetaDigest,
        // Chunked file transfer types — explicit arms MUST come before the
        // legacy `file_*` catch-all below, otherwise these strings silently
        // route back to TypeFileOp instead of the new variants.
        "file_upload_chunk" => MsgType::TypeFileUploadChunk,
        "file_upload_chunk_resp" => MsgType::TypeFileUploadChunkResp,
        "file_download_start" => MsgType::TypeFileDownloadStart,
        "file_download_start_resp" => MsgType::TypeFileDownloadStartResp,
        "file_download_chunk" => MsgType::TypeFileDownloadChunk,
        "file_transfer_cancel" => MsgType::TypeFileTransferCancel,
        "p2p_signal" => MsgType::TypeP2pSignal,
        "p2p_ack" => MsgType::TypeP2pAck,
        "p2p_state" => MsgType::TypeP2pState,
        "p2p_grant" => MsgType::TypeP2pGrant,
        "relay_probe" => MsgType::TypeRelayProbe,
        "list_sessions" => MsgType::TypeListSessions,
        "list_sessions_reply" => MsgType::TypeListSessionsReply,
        "viewer_status" => MsgType::TypeViewerStatus,
        "viewer_snapshot_begin" => MsgType::TypeViewerSnapshotBegin,
        "viewer_p2p_ack" => MsgType::TypeViewerP2pAck,
        s if s.starts_with("file_") => MsgType::TypeFileOp,
        _ => return None,
    })
}

/// Map MsgType enum to string.
pub fn msg_type_to_str(t: MsgType) -> &'static str {
    match t {
        MsgType::TypeOutput => "output",
        MsgType::TypeInput => "input",
        MsgType::TypeStatus => "status",
        MsgType::TypeCreate => "create",
        MsgType::TypeCreateAck => "create_ack",
        MsgType::TypeResize => "resize",
        MsgType::TypeRefresh => "refresh",
        MsgType::TypeFileOp => "file_op",
        MsgType::TypeAuth => "auth",
        MsgType::TypeKeyReq => "key_req",
        MsgType::TypeSessionKey => "session_key",
        MsgType::TypeRekey => "rekey",
        MsgType::TypeSnapshot => "snapshot",
        MsgType::TypeSnapshotV2 => "snapshot_v2",
        MsgType::TypeClaim => "claim",
        MsgType::TypeReconcile => "reconcile",
        MsgType::TypeHandoff => "handoff",
        MsgType::TypeTakeoverComplete => "takeover_complete",
        MsgType::TypeClientDisconnected => "client_disconnected",
        MsgType::TypeDeviceReconnected => "device_reconnected",
        MsgType::TypeSnapshotBegin => "snapshot_begin",
        MsgType::TypeFilesCwd => "files_cwd",
        MsgType::TypeKill => "kill",
        MsgType::TypeError => "error",
        MsgType::TypeClaimPrompt => "claim_prompt",
        MsgType::TypeClaimAck => "claim_ack",
        MsgType::TypeSignedMetaPut => "signed_meta_put",
        MsgType::TypeSignedMetaPutAck => "signed_meta_put_ack",
        MsgType::TypeSignedMetaQuery => "signed_meta_query",
        MsgType::TypeSignedMetaQueryReply => "signed_meta_query_reply",
        MsgType::TypeSignedMetaDigest => "signed_meta_digest",
        MsgType::TypeHeartbeat => "heartbeat",
        MsgType::TypeTofuChallenge => "tofu_challenge",
        MsgType::TypeTofuCode => "tofu_code",
        MsgType::TypeDeviceRenameRequest => "device_rename_request",
        MsgType::TypeDeviceRenameAck => "device_rename_ack",
        MsgType::TypeSessionRenameRequest => "session_rename_request",
        MsgType::TypeSessionRenameAck => "session_rename_ack",
        MsgType::TypeAuthorizePubkeyRequest => "authorize_pubkey_request",
        MsgType::TypeAuthorizePubkeyAck => "authorize_pubkey_ack",
        MsgType::TypeObserverHello => "observer_hello",
        MsgType::TypeObserverHelloAck => "observer_hello_ack",
        MsgType::TypeObserverAck => "observer_ack",
        MsgType::TypeObserverReplayDone => "observer_replay_done",
        MsgType::TypeMoved => "moved",
        MsgType::TypeReconnectHint => "reconnect_hint",
        MsgType::TypeFileUploadChunk => "file_upload_chunk",
        MsgType::TypeFileUploadChunkResp => "file_upload_chunk_resp",
        MsgType::TypeFileDownloadStart => "file_download_start",
        MsgType::TypeFileDownloadStartResp => "file_download_start_resp",
        MsgType::TypeFileDownloadChunk => "file_download_chunk",
        MsgType::TypeFileTransferCancel => "file_transfer_cancel",
        MsgType::TypeP2pSignal => "p2p_signal",
        MsgType::TypeP2pAck => "p2p_ack",
        MsgType::TypeP2pState => "p2p_state",
        MsgType::TypeP2pGrant => "p2p_grant",
        MsgType::TypeRelayProbe => "relay_probe",
        MsgType::TypeListSessions => "list_sessions",
        MsgType::TypeListSessionsReply => "list_sessions_reply",
        MsgType::TypeViewerStatus => "viewer_status",
        MsgType::TypeViewerSnapshotBegin => "viewer_snapshot_begin",
        MsgType::TypeViewerP2pAck => "viewer_p2p_ack",
    }
}

/// Decode the optional base64 SnapshotRequestV2 carried in
/// TerminalMessage.data on refresh requests (gitea#8 first-request
/// negotiation). Empty string → None (legacy request, byte-identical body).
/// A non-empty string that is not valid base64 of a SnapshotRequestV2 is a
/// protocol error — never silently downgraded to a legacy request, or a
/// V2-declaring viewer would unknowingly lose the negotiation.
fn decode_snapshot_request_v2(data: &str) -> Result<Option<v3::SnapshotRequestV2>, FrameError> {
    if data.is_empty() {
        return Ok(None);
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| FrameError::InvalidSnapshotRequest(format!("base64: {e}")))?;
    v3::SnapshotRequestV2::decode(bytes.as_slice())
        .map(Some)
        .map_err(|e| FrameError::InvalidSnapshotRequest(format!("proto: {e}")))
}

/// Build a Header and body from a TerminalMessage, without encoding to frame.
/// Used by encryption layer to encrypt body before frame assembly.
///
/// For output: body = raw bytes (base64-decoded from msg.data)
/// For input: body = raw UTF-8 bytes from msg.data
/// For structured types: body = protobuf-encoded body message
/// For simple control messages: body = msg.data as UTF-8 bytes
pub fn terminal_msg_to_parts(msg: &TerminalMessage) -> Result<(Header, Vec<u8>), FrameError> {
    let msg_type = msg_type_from_str(&msg.msg_type)
        .ok_or_else(|| FrameError::UnknownMsgType(msg.msg_type.clone()))?;
    let mut header = Header {
        sid: msg.session_id.clone(),
        r#type: msg_type as i32,
        status: msg.status.clone(),
        exit_code: msg.exit_code,
        name: msg.name.clone(),
        device_id: msg.device_id.clone(),
        req_id: msg.req_id.clone(),
        node_id: msg.node_id as u32,
        // P2P data plane Class B coordinates: STATE's viewer sender_id and
        // ACK's watermark. Zero for every other type; the encryption layer
        // stamps its own seq/sender_id on kv>0 frames regardless.
        sender_id: msg.sender_id,
        seq: msg.ack_seq,
        // issue #15: the ack's abandoned list (empty on every other type —
        // proto3 repeated skips empty, so the field is ACK-only on the wire).
        ack_abandoned: msg.ack_abandoned.clone(),
        ack_reset: msg.ack_reset,
        ..Default::default()
    };
    // wire-spec (gitea#8): every TYPE_SNAPSHOT_V2 frame carries the data-plane
    // marker status="snapshot" — it keeps old relays from promoting snapshot
    // traffic to session activity and must not be smuggled with any other
    // status. Enforced at the conversion boundary so no sender path can emit
    // an unmarked V2 frame.
    if msg_type == MsgType::TypeSnapshotV2 && msg.status != "snapshot" {
        return Err(FrameError::SnapshotStatusRequired);
    }

    let body: Vec<u8> = match msg_type {
        MsgType::TypeViewerStatus => {
            header.status.clear();
            header.exit_code = 0;
            v3::StatusBody { status: msg.status.clone(), exit_code: msg.exit_code }.encode_to_vec()
        }
        MsgType::TypeOutput => {
            // Output data is base64-encoded terminal bytes
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_else(|_| msg.data.as_bytes().to_vec())
        }
        MsgType::TypeInput => msg.data.as_bytes().to_vec(),
        MsgType::TypeCreate => {
            use base64::Engine;
            CreateBody {
                cmd: msg.cmd.clone(),
                args: msg.args.clone(),
                cwd: msg.cwd.clone(),
                cols: msg.cols as u32,
                rows: msg.rows as u32,
                env: msg.env.clone(),
                // #211: agent creation nonce — msg.data carries the raw 32
                // bytes base64-encoded (same convention as AUTH / P2P blobs).
                create_nonce: base64::engine::general_purpose::STANDARD
                    .decode(&msg.data)
                    .unwrap_or_default(),
            }
            .encode_to_vec()
        }
        MsgType::TypeCreateAck => {
            // #211: per-request create receipt. data = base64(instance nonce),
            // status = "spawned" | "exists".
            use base64::Engine;
            CreateAckBody {
                create_nonce: base64::engine::general_purpose::STANDARD
                    .decode(&msg.data)
                    .unwrap_or_default(),
                spawned: msg.status == "spawned",
            }
            .encode_to_vec()
        }
        MsgType::TypeResize => ResizeBody {
            cols: msg.cols as u32,
            rows: msg.rows as u32,
            // Issue #8 fix: the snapshot trailing confirmation carries the
            // holder's mode end-state; every ordinary resize leaves it None
            // (identical bytes to before the field existed).
            snapshot_modes: msg.snapshot_modes.as_ref().map(|m| {
                crate::proto::v3::SnapshotModesV2 {
                    active_buffer: m.active_buffer,
                    mouse_protocol: m.mouse_protocol,
                    mouse_encoding: m.mouse_encoding,
                    ..Default::default()
                }
            }),
        }
        .encode_to_vec(),
        MsgType::TypeRefresh => RefreshBody {
            max_bytes: msg.max_bytes,
            // gitea#8 first-request negotiation: msg.data carries the base64
            // SnapshotRequestV2 (viewer capability declaration + request
            // identity). Empty data = legacy request; snapshot_v2 stays None
            // and old holders see a byte-identical body.
            snapshot_v2: decode_snapshot_request_v2(&msg.data)?,
        }
        .encode_to_vec(),
        MsgType::TypeStatus => {
            // Class B per spec §6.1: header-only. Do NOT encode a StatusBody
            // into the body; the relay would reject it under the new guard.
            Vec::new()
        }
        MsgType::TypeFileOp => {
            FileOpBody {
                encoding: msg.env.clone(),
                op: msg.msg_type.clone(), // "file_list", "file_read", etc.
                path: msg.cwd.clone(),
                data: msg.data.as_bytes().to_vec(),
                error: String::new(),
            }
            .encode_to_vec()
        }
        MsgType::TypeFilesCwd => msg.cwd.as_bytes().to_vec(),
        MsgType::TypeSnapshot => {
            // Snapshot request: max_bytes in RefreshBody. The V2 negotiation
            // submessage rides TYPE_REFRESH only (wire-spec §2); the legacy
            // TYPE_SNAPSHOT request body stays byte-identical.
            RefreshBody {
                max_bytes: msg.max_bytes,
                snapshot_v2: None,
            }
            .encode_to_vec()
        }
        MsgType::TypeSnapshotV2 => {
            // gitea#8: body is the binary SnapshotFrameV2 protobuf — base64
            // round-trip in TerminalMessage.data (AUTH / file-chunk pattern).
            // Never UTF-8 routed through the legacy text default: lossy
            // conversion corrupts every frame (the fixed-vector BEGIN would
            // grow 231 → 253 bytes). Malformed base64 yields an empty body,
            // which receiver-side snapshot_v2 validation rejects (version 0).
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_default()
        }
        MsgType::TypeAuth | MsgType::TypeSessionKey | MsgType::TypeRekey => {
            // E2E control messages: body was base64-encoded to survive TerminalMessage round-trip
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_else(|_| msg.data.as_bytes().to_vec())
        }
        MsgType::TypeHeartbeat => {
            // Heartbeat: binary HeartbeatBody protobuf, base64 in TerminalMessage.data.
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_default()
        }
        MsgType::TypeTofuChallenge
        | MsgType::TypeTofuCode
        | MsgType::TypeDeviceRenameRequest
        | MsgType::TypeDeviceRenameAck
        | MsgType::TypeSessionRenameRequest
        | MsgType::TypeSessionRenameAck
        | MsgType::TypeAuthorizePubkeyRequest
        | MsgType::TypeAuthorizePubkeyAck
        | MsgType::TypeObserverHello
        | MsgType::TypeObserverHelloAck
        | MsgType::TypeObserverAck
        | MsgType::TypeObserverReplayDone => {
            // §6.8 — body is binary TofuChallengeBody / TofuCodeBody.
            // Sprint 2 B1 — DeviceRenameRequestBody / DeviceRenameAckBody.
            // Session rename — SessionRenameRequestBody / SessionRenameAckBody.
            // Authorize pubkey — AuthorizePubkeyRequestBody /
            // AuthorizePubkeyAckBody.
            // Observer channel control — ObserverHelloBody / Ack / ReplayDone.
            // Preserve via base64 round-trip in TerminalMessage.data.
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_default()
        }
        MsgType::TypeFileUploadChunk
        | MsgType::TypeFileUploadChunkResp
        | MsgType::TypeFileDownloadStart
        | MsgType::TypeFileDownloadStartResp
        | MsgType::TypeFileDownloadChunk
        | MsgType::TypeFileTransferCancel => {
            // Chunked file transfer (sprint: file-transfer-chunking). Body is
            // a binary protobuf (FileUploadChunkBody, FileDownloadChunkBody,
            // etc.) carrying raw `bytes`. Preserve via base64 round-trip in
            // TerminalMessage.data — UTF-8 routing through the legacy text
            // path would corrupt the payload.
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_default()
        }
        MsgType::TypeP2pSignal => {
            // P2P negotiation blob: binary P2pSignalBody, base64 round-trip in
            // TerminalMessage.data (same pattern as AUTH / file chunks).
            use base64::Engine;
            let blob = base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .unwrap_or_default();
            P2pSignalBody {
                attempt: msg.attempt,
                blob,
            }
            .encode_to_vec()
        }
        MsgType::TypeViewerP2pAck => v3::ViewerP2pAckBody {
            watermark: msg.ack_seq,
            abandoned: msg.ack_abandoned.clone(),
            reset: msg.ack_reset,
        }.encode_to_vec(),
        MsgType::TypeP2pAck | MsgType::TypeP2pState | MsgType::TypeP2pGrant | MsgType::TypeRelayProbe => {
            // Class B header-only (p2p-data-plane §4): the watermark / viewer
            // id / decision ride in header.seq / header.sender_id /
            // header.status. Body MUST stay empty or the relay rejects it.
            Vec::new()
        }
        _ => {
            // Control messages (claim, reconcile, handoff, etc.): data as raw bytes
            msg.data.as_bytes().to_vec()
        }
    };

    Ok((header, body))
}

/// Convert TerminalMessage to binary frame bytes.
pub fn terminal_msg_to_frame(msg: &TerminalMessage) -> Result<Vec<u8>, FrameError> {
    let (header, body) = terminal_msg_to_parts(msg)?;
    encode_frame(&header, &body)
}

/// Convert binary frame bytes to TerminalMessage.
///
// Note: chunked file-transfer types (TypeFileUploadChunk, TypeFileUploadChunkResp,
// TypeFileDownloadStart, TypeFileDownloadStartResp, TypeFileDownloadChunk,
// TypeFileTransferCancel) are intentionally absent from the match below.
// They are intercepted in `omtc-lib::lib::handle_incoming_frame`
// BEFORE this conversion is reached (the dispatch tap), so any arm here
// would be dead code on the omtc read path. omts side similarly routes
// those types through dedicated handlers.
pub fn frame_to_terminal_msg(frame: &[u8]) -> Result<TerminalMessage, FrameError> {
    let (header, body) = decode_frame(frame)?;
    let msg_type_enum = MsgType::try_from(header.r#type)
        .map_err(|_| FrameError::UnknownMsgType(format!("int:{}", header.r#type)))?;
    let msg_type_str = msg_type_to_str(msg_type_enum);

    let mut msg = TerminalMessage {
        session_id: header.sid,
        status: header.status,
        exit_code: header.exit_code,
        name: header.name,
        device_id: header.device_id,
        req_id: header.req_id,
        node_id: header.node_id as i32,
        // P2P data plane Class B coordinate (viewer id; only meaningful on
        // p2p_state). ack_seq is filled in the p2p_ack arm below — copying
        // header.seq unconditionally would leak every sender's stream seq
        // into a field that re-encodes into header.seq.
        sender_id: header.sender_id,
        ..Default::default()
    };

    match msg_type_enum {
        MsgType::TypeOutput => {
            msg.msg_type = "output".to_string();
            // Encode raw bytes as base64 for TerminalMessage.data compatibility
            use base64::Engine;
            msg.data = base64::engine::general_purpose::STANDARD.encode(body);
        }
        MsgType::TypeInput => {
            // Input body is UTF-8 keyboard text from xterm.js — any non-UTF-8
            // bytes here would be a sender-side bug. `from_utf8_lossy` preserves
            // liveness by substituting U+FFFD rather than dropping the frame.
            msg.msg_type = "input".to_string();
            msg.data = String::from_utf8_lossy(body).to_string();
        }
        MsgType::TypeCreate => {
            use base64::Engine;
            msg.msg_type = "create".to_string();
            if let Ok(b) = CreateBody::decode(body) {
                msg.cmd = b.cmd;
                msg.args = b.args;
                msg.cwd = b.cwd;
                msg.cols = b.cols as i32;
                msg.rows = b.rows as i32;
                msg.env = b.env;
                // #211: agent creation nonce rides base64 in data (empty when
                // absent — human-created sessions and pre-#211 browsers).
                if !b.create_nonce.is_empty() {
                    msg.data = base64::engine::general_purpose::STANDARD.encode(&b.create_nonce);
                }
            }
        }
        MsgType::TypeCreateAck => {
            // #211: create receipt — data = base64(instance nonce), status =
            // "spawned" | "exists".
            use base64::Engine;
            msg.msg_type = "create_ack".to_string();
            if let Ok(b) = CreateAckBody::decode(body) {
                if !b.create_nonce.is_empty() {
                    msg.data = base64::engine::general_purpose::STANDARD.encode(&b.create_nonce);
                }
                msg.status = if b.spawned { "spawned" } else { "exists" }.to_string();
            }
        }
        MsgType::TypeResize => {
            msg.msg_type = "resize".to_string();
            if let Ok(b) = ResizeBody::decode(body) {
                msg.cols = b.cols as i32;
                msg.rows = b.rows as i32;
                if let Some(m) = b.snapshot_modes {
                    msg.snapshot_modes = Some(crate::message::SnapshotModesInfo {
                        active_buffer: m.active_buffer,
                        mouse_protocol: m.mouse_protocol,
                        mouse_encoding: m.mouse_encoding,
                    });
                }
            }
        }
        MsgType::TypeRefresh => {
            msg.msg_type = "refresh".to_string();
            if let Ok(b) = RefreshBody::decode(body) {
                msg.max_bytes = b.max_bytes;
                // gitea#8: surface the negotiation submessage back out as
                // base64 so TerminalMessage round-trips losslessly. Absent
                // field (legacy holder) leaves msg.data empty.
                if let Some(req) = b.snapshot_v2 {
                    use base64::Engine;
                    msg.data =
                        base64::engine::general_purpose::STANDARD.encode(req.encode_to_vec());
                }
            }
        }
        MsgType::TypeStatus => {
            // Class B per spec §6.1: body MUST be empty. Do not read countersign
            // status/exit_code from the body — that was the smuggling vector the
            // split closes. Status and exit_code come from `header.status` and
            // `header.exit_code` only.
            msg.msg_type = "status".to_string();
        }
        MsgType::TypeFileOp => {
            if let Ok(b) = FileOpBody::decode(body) {
                msg.env = b.encoding;
                msg.msg_type = b.op; // "file_list", "file_read_result", etc.
                msg.cwd = b.path;
                msg.data = String::from_utf8_lossy(&b.data).to_string();
                if !b.error.is_empty() {
                    msg.status = b.error;
                }
            } else {
                msg.msg_type = "file_op".to_string();
            }
        }
        MsgType::TypeFilesCwd => {
            msg.msg_type = "files_cwd".to_string();
            msg.cwd = String::from_utf8_lossy(body).to_string();
        }
        MsgType::TypeSnapshot => {
            msg.msg_type = "snapshot".to_string();
            if let Ok(b) = RefreshBody::decode(body) {
                msg.max_bytes = b.max_bytes;
            }
        }
        MsgType::TypeSnapshotV2 => {
            // gitea#8: binary SnapshotFrameV2 — preserve via base64
            // round-trip in TerminalMessage.data (AUTH / file-chunk pattern).
            // Structural validation (phase/payload correspondence, identity,
            // caps, overflow-free lengths) lives in the dedicated snapshot_v2
            // validator, not this generic converter.
            msg.msg_type = "snapshot_v2".to_string();
            use base64::Engine;
            msg.data = base64::engine::general_purpose::STANDARD.encode(body);
        }
        MsgType::TypeAuth | MsgType::TypeSessionKey | MsgType::TypeRekey => {
            // E2E control messages: preserve binary protobuf body via base64
            msg.msg_type = msg_type_str.to_string();
            use base64::Engine;
            msg.data = base64::engine::general_purpose::STANDARD.encode(body);
        }
        MsgType::TypeHeartbeat => {
            // Heartbeat: binary HeartbeatBody — preserve via base64.
            msg.msg_type = "heartbeat".to_string();
            use base64::Engine;
            msg.data = base64::engine::general_purpose::STANDARD.encode(body);
        }
        MsgType::TypeTofuChallenge
        | MsgType::TypeTofuCode
        | MsgType::TypeDeviceRenameRequest
        | MsgType::TypeDeviceRenameAck
        | MsgType::TypeSessionRenameRequest
        | MsgType::TypeSessionRenameAck
        | MsgType::TypeAuthorizePubkeyRequest
        | MsgType::TypeAuthorizePubkeyAck
        | MsgType::TypeObserverHello
        | MsgType::TypeObserverHelloAck
        | MsgType::TypeObserverAck
        | MsgType::TypeObserverReplayDone => {
            // §6.8 — binary protobuf body; preserve via base64.
            // Sprint 2 B1 — DeviceRenameRequestBody / DeviceRenameAckBody.
            // Session rename — SessionRenameRequestBody / SessionRenameAckBody.
            // Observer channel control — ObserverHelloBody / Ack / ReplayDone.
            msg.msg_type = msg_type_str.to_string();
            use base64::Engine;
            msg.data = base64::engine::general_purpose::STANDARD.encode(body);
        }
        MsgType::TypeP2pSignal => {
            // P2P negotiation blob: decode P2pSignalBody, base64-preserve the
            // blob in TerminalMessage.data (same pattern as AUTH).
            msg.msg_type = "p2p_signal".to_string();
            use base64::Engine;
            if let Ok(b) = P2pSignalBody::decode(body) {
                msg.attempt = b.attempt;
                msg.data = base64::engine::general_purpose::STANDARD.encode(b.blob);
            }
        }
        MsgType::TypeP2pAck => {
            // Class B header-only: the acked watermark rode in header.seq,
            // the abandoned list in header.ack_abandoned (issue #15).
            msg.msg_type = "p2p_ack".to_string();
            msg.ack_seq = header.seq;
            msg.ack_abandoned = header.ack_abandoned;
            msg.ack_reset = header.ack_reset;
        }
        MsgType::TypeP2pState | MsgType::TypeP2pGrant | MsgType::TypeRelayProbe => {
            // Class B header-only: viewer id in header.sender_id (already
            // copied), decision/state string in header.status (already copied).
            msg.msg_type = msg_type_str.to_string();
        }
        _ => {
            msg.msg_type = msg_type_str.to_string();
            msg.data = String::from_utf8_lossy(body).to_string();
        }
    }

    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        use prost::Message;
        let hdr = Header {
            sid: "test-session".into(),
            r#type: MsgType::TypeCreate as i32,
            kv: 1,
            seq: 42,
            sender_id: 3,
            name: "my shell".into(),
            device_id: "dev-123".into(),
            ..Default::default()
        };
        let bytes = hdr.encode_to_vec();
        let decoded = Header::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded.sid, "test-session");
        assert_eq!(decoded.r#type, MsgType::TypeCreate as i32);
        assert_eq!(decoded.seq, 42);
        assert_eq!(decoded.sender_id, 3);
        assert_eq!(decoded.name, "my shell");
        assert_eq!(decoded.device_id, "dev-123");
    }

    #[test]
    fn encode_decode_frame_output() {
        let hdr = Header {
            sid: "s1".into(),
            r#type: MsgType::TypeOutput as i32,
            seq: 1,
            sender_id: 0,
            ..Default::default()
        };
        let body = b"hello terminal";
        let frame = encode_frame(&hdr, body).unwrap();

        let (decoded_hdr, decoded_body) = decode_frame(&frame).unwrap();
        assert_eq!(decoded_hdr.sid, "s1");
        assert_eq!(decoded_hdr.r#type, MsgType::TypeOutput as i32);
        assert_eq!(decoded_hdr.seq, 1);
        assert_eq!(decoded_body, b"hello terminal");
    }

    #[test]
    fn activity_marker_is_a_compatible_empty_output_frame() {
        let frame = terminal_msg_to_frame(&TerminalMessage {
            msg_type: "output".into(),
            session_id: "sess-activity".into(),
            status: "activity_active".into(),
            ..Default::default()
        })
        .unwrap();
        let (header, body) = decode_frame(&frame).unwrap();
        assert_eq!(header.r#type, MsgType::TypeOutput as i32);
        assert_eq!(header.sid, "sess-activity");
        assert_eq!(header.status, "activity_active");
        assert!(body.is_empty());
    }

    #[test]
    fn encode_decode_frame_empty_body() {
        let hdr = Header {
            sid: "s2".into(),
            r#type: MsgType::TypeRefresh as i32,
            ..Default::default()
        };
        let frame = encode_frame(&hdr, &[]).unwrap();

        let (decoded_hdr, decoded_body) = decode_frame(&frame).unwrap();
        assert_eq!(decoded_hdr.sid, "s2");
        assert_eq!(decoded_hdr.r#type, MsgType::TypeRefresh as i32);
        assert!(decoded_body.is_empty());
    }

    #[test]
    fn decode_frame_too_short() {
        assert!(decode_frame(&[]).is_err());
        assert!(decode_frame(&[0]).is_err());
    }

    #[test]
    fn decode_frame_hdr_len_exceeds_data() {
        let frame = [0x00, 0xFF, 0x01, 0x02];
        assert!(decode_frame(&frame).is_err());
    }

    #[test]
    fn frame_max_body_size() {
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeOutput as i32,
            ..Default::default()
        };
        let body = vec![0u8; MAX_BODY_SIZE];
        let frame = encode_frame(&hdr, &body).unwrap();
        let (_, decoded_body) = decode_frame(&frame).unwrap();
        assert_eq!(decoded_body.len(), MAX_BODY_SIZE);
    }

    #[test]
    fn decode_frame_body_exceeds_max() {
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeOutput as i32,
            ..Default::default()
        };
        let hdr_bytes = {
            use prost::Message;
            hdr.encode_to_vec()
        };
        let hdr_len = hdr_bytes.len() as u16;
        let mut frame = Vec::new();
        frame.extend_from_slice(&hdr_len.to_be_bytes());
        frame.extend_from_slice(&hdr_bytes);
        frame.extend_from_slice(&vec![0u8; MAX_BODY_SIZE + 1]);
        assert!(decode_frame(&frame).is_err());
    }

    #[test]
    fn msg_type_str_roundtrip() {
        // Cover all 25 MsgType variants. "file_op" is special: from_str also
        // matches the `file_*` prefix, so any sub-type maps back to TypeFileOp.
        let types = [
            ("output", MsgType::TypeOutput),
            ("input", MsgType::TypeInput),
            ("status", MsgType::TypeStatus),
            ("create", MsgType::TypeCreate),
            ("resize", MsgType::TypeResize),
            ("refresh", MsgType::TypeRefresh),
            ("file_op", MsgType::TypeFileOp),
            ("auth", MsgType::TypeAuth),
            ("key_req", MsgType::TypeKeyReq),
            ("session_key", MsgType::TypeSessionKey),
            ("rekey", MsgType::TypeRekey),
            ("snapshot", MsgType::TypeSnapshot),
            ("snapshot_v2", MsgType::TypeSnapshotV2),
            ("claim", MsgType::TypeClaim),
            ("reconcile", MsgType::TypeReconcile),
            ("handoff", MsgType::TypeHandoff),
            ("takeover_complete", MsgType::TypeTakeoverComplete),
            ("client_disconnected", MsgType::TypeClientDisconnected),
            ("device_reconnected", MsgType::TypeDeviceReconnected),
            ("snapshot_begin", MsgType::TypeSnapshotBegin),
            ("files_cwd", MsgType::TypeFilesCwd),
            ("kill", MsgType::TypeKill),
            ("error", MsgType::TypeError),
            ("claim_prompt", MsgType::TypeClaimPrompt),
            ("claim_ack", MsgType::TypeClaimAck),
            ("heartbeat", MsgType::TypeHeartbeat),
        ];
        for (s, t) in &types {
            assert_eq!(msg_type_from_str(s), Some(*t), "from_str failed for {}", s);
            assert_eq!(msg_type_to_str(*t), *s, "to_str failed for {:?}", t);
        }
    }

    #[test]
    fn file_op_from_str() {
        assert_eq!(msg_type_from_str("file_list"), Some(MsgType::TypeFileOp));
        assert_eq!(
            msg_type_from_str("file_read_result"),
            Some(MsgType::TypeFileOp)
        );
    }

    #[test]
    fn signed_meta_msg_types_roundtrip_strings() {
        let pairs = [
            ("signed_meta_put", MsgType::TypeSignedMetaPut),
            ("signed_meta_put_ack", MsgType::TypeSignedMetaPutAck),
            ("signed_meta_query", MsgType::TypeSignedMetaQuery),
            ("signed_meta_query_reply", MsgType::TypeSignedMetaQueryReply),
            ("signed_meta_digest", MsgType::TypeSignedMetaDigest),
        ];
        for (s, t) in &pairs {
            assert_eq!(msg_type_from_str(s), Some(*t));
            assert_eq!(msg_type_to_str(*t), *s);
        }
    }

    #[test]
    fn device_rename_msg_types_roundtrip_strings() {
        let pairs = [
            ("device_rename_request", MsgType::TypeDeviceRenameRequest),
            ("device_rename_ack", MsgType::TypeDeviceRenameAck),
        ];
        for (s, t) in &pairs {
            assert_eq!(msg_type_from_str(s), Some(*t));
            assert_eq!(msg_type_to_str(*t), *s);
        }
    }

    #[test]
    fn chunked_file_msg_types_roundtrip_strings() {
        // Regression: each of these strings starts with "file_", so the
        // legacy `s.starts_with("file_") => TypeFileOp` catch-all in
        // msg_type_from_str would silently misroute them back to TypeFileOp
        // unless explicit arms appear first. Pin the round-trip here.
        let pairs = [
            ("file_upload_chunk", MsgType::TypeFileUploadChunk),
            ("file_upload_chunk_resp", MsgType::TypeFileUploadChunkResp),
            ("file_download_start", MsgType::TypeFileDownloadStart),
            (
                "file_download_start_resp",
                MsgType::TypeFileDownloadStartResp,
            ),
            ("file_download_chunk", MsgType::TypeFileDownloadChunk),
            ("file_transfer_cancel", MsgType::TypeFileTransferCancel),
        ];
        for (s, t) in &pairs {
            assert_eq!(msg_type_from_str(s), Some(*t), "from_str failed for {}", s);
            assert_eq!(msg_type_to_str(*t), *s, "to_str failed for {:?}", t);
        }
    }

    #[test]
    fn authorize_pubkey_msg_types_roundtrip_strings() {
        assert_eq!(
            msg_type_from_str("authorize_pubkey_request"),
            Some(MsgType::TypeAuthorizePubkeyRequest)
        );
        assert_eq!(
            msg_type_from_str("authorize_pubkey_ack"),
            Some(MsgType::TypeAuthorizePubkeyAck)
        );
        assert_eq!(
            msg_type_to_str(MsgType::TypeAuthorizePubkeyRequest),
            "authorize_pubkey_request"
        );
        assert_eq!(
            msg_type_to_str(MsgType::TypeAuthorizePubkeyAck),
            "authorize_pubkey_ack"
        );
    }

    #[test]
    fn authorize_pubkey_msg_types_are_data_plaintext_allowed() {
        assert_eq!(
            msg_class(MsgType::TypeAuthorizePubkeyRequest),
            MsgClass::Data
        );
        assert_eq!(msg_class(MsgType::TypeAuthorizePubkeyAck), MsgClass::Data);
        assert!(data_plane_plaintext_allowed(
            MsgType::TypeAuthorizePubkeyRequest
        ));
        assert!(data_plane_plaintext_allowed(
            MsgType::TypeAuthorizePubkeyAck
        ));
    }

    #[test]
    fn authorize_pubkey_bodies_encode() {
        use prost::Message;
        let intent = v3::AuthorizePubkeyIntentBody {
            device_id: "dev-1".to_string(),
            target_pubkey:
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                    .to_string(),
            nonce: vec![7; 16],
            issued_at: 1_778_140_633,
            user_pubkey: vec![9; 32],
            signature: vec![3; 64],
        };
        let req = v3::AuthorizePubkeyRequestBody {
            request_id: 42,
            intent: Some(intent),
        };
        let encoded = req.encode_to_vec();
        let decoded = v3::AuthorizePubkeyRequestBody::decode(encoded.as_slice()).unwrap();
        assert_eq!(decoded.request_id, 42);
        let decoded_intent = decoded.intent.unwrap();
        assert_eq!(decoded_intent.device_id, "dev-1");
        assert_eq!(
            decoded_intent.target_pubkey,
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        );
        assert_eq!(decoded_intent.nonce, vec![7; 16]);
        assert_eq!(decoded_intent.issued_at, 1_778_140_633);
        assert_eq!(decoded_intent.user_pubkey, vec![9; 32]);
        assert_eq!(decoded_intent.signature, vec![3; 64]);

        let ack = v3::AuthorizePubkeyAckBody {
            request_id: 42,
            status: 3,
            error: "append_failed".to_string(),
            already_present: true,
            fingerprint: "SHA256:abc".to_string(),
            warning: "loose permissions".to_string(),
        };
        let encoded = ack.encode_to_vec();
        let decoded = v3::AuthorizePubkeyAckBody::decode(encoded.as_slice()).unwrap();
        assert_eq!(decoded.request_id, 42);
        assert_eq!(decoded.status, 3);
        assert_eq!(decoded.error, "append_failed");
        assert!(decoded.already_present);
        assert_eq!(decoded.fingerprint, "SHA256:abc");
        assert_eq!(decoded.warning, "loose permissions");
    }

    #[test]
    fn device_rename_msg_types_are_data_class() {
        // Sprint 2 B1: rename request/ack are Data class (integrity via the
        // Ed25519-signed SignedMetaEntry in the ack, not via AEAD envelope).
        assert_eq!(msg_class(MsgType::TypeDeviceRenameRequest), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeDeviceRenameAck), MsgClass::Data);
    }

    #[test]
    fn device_rename_request_body_encodes() {
        use prost::Message;
        let b = v3::DeviceRenameRequestBody {
            request_id: 42,
            new_name: "laptop-work".into(),
            prior_rev: 5,
            intent: None, // legacy unsigned path, #66 grace window
        };
        let bytes = b.encode_to_vec();
        let decoded = v3::DeviceRenameRequestBody::decode(&*bytes).unwrap();
        assert_eq!(decoded.request_id, 42);
        assert_eq!(decoded.new_name, "laptop-work");
        assert_eq!(decoded.prior_rev, 5);
        assert!(decoded.intent.is_none());
    }

    #[test]
    fn device_rename_ack_body_encodes_with_entry() {
        use prost::Message;
        let entry = v3::SignedMetaEntry {
            scope: "device".into(),
            scope_id: "d1".into(),
            field: "name".into(),
            value: b"new".to_vec(),
            rev: 2,
            issued_at: 0,
            signer_fp: "SHA256:aa".into(),
            sig: vec![0u8; 64],
        };
        let a = v3::DeviceRenameAckBody {
            request_id: 42,
            status: 0,
            error: String::new(),
            entry: Some(entry.clone()),
            deprecated_unsigned: false,
        };
        let bytes = a.encode_to_vec();
        let decoded = v3::DeviceRenameAckBody::decode(&*bytes).unwrap();
        assert_eq!(decoded.request_id, 42);
        assert_eq!(decoded.status, 0);
        let decoded_entry = decoded.entry.unwrap();
        assert_eq!(decoded_entry.rev, 2);
        assert_eq!(decoded_entry.scope, "device");
        assert_eq!(decoded_entry.scope_id, "d1");
        assert_eq!(decoded_entry.field, "name");
        assert_eq!(decoded_entry.sig, entry.sig);
    }

    #[test]
    fn device_rename_ack_body_error_path_omits_entry() {
        use prost::Message;
        let a = v3::DeviceRenameAckBody {
            request_id: 7,
            status: 1,
            error: "rev_conflict".into(),
            entry: None,
            deprecated_unsigned: false,
        };
        let bytes = a.encode_to_vec();
        let decoded = v3::DeviceRenameAckBody::decode(&*bytes).unwrap();
        assert_eq!(decoded.request_id, 7);
        assert_eq!(decoded.status, 1);
        assert_eq!(decoded.error, "rev_conflict");
        assert!(decoded.entry.is_none());
    }

    #[test]
    fn signed_meta_entry_roundtrip() {
        use prost::Message;
        let e = SignedMetaEntry {
            scope: "session".into(),
            scope_id: "s1".into(),
            field: "name".into(),
            value: b"prod-db".to_vec(),
            rev: 3,
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:abc".into(),
            sig: vec![0xAA; 64],
        };
        let bytes = e.encode_to_vec();
        let decoded = SignedMetaEntry::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded.scope, "session");
        assert_eq!(decoded.rev, 3);
        assert_eq!(decoded.sig.len(), 64);
    }

    #[test]
    fn heartbeat_msg_type_roundtrip() {
        let t = msg_type_from_str("heartbeat").expect("heartbeat string must map");
        assert_eq!(t, MsgType::TypeHeartbeat);
        assert_eq!(msg_type_to_str(t), "heartbeat");
    }

    /// Batch 3b (#210 §5.1): the downlink bookkeeping record rides inside the
    /// encrypted HeartbeatBody. The body passes through the converters as
    /// opaque base64, so the record must survive the TerminalMessage codec
    /// path byte-for-byte, and an aux-less heartbeat must decode with the
    /// record absent (legacy peers).
    #[test]
    fn heartbeat_downlink_aux_survives_body_codec() {
        use base64::Engine;
        use prost::Message;
        let body = HeartbeatBody {
            seq: 9,
            sent_at_ms: 1_700_000_000_000,
            downlink_aux: Some(DownlinkAuxRecord {
                viewer: 7,
                skipped_seqs: vec![12, 13],
                snapshot_begin: false,
            }),
        };
        let raw = body.encode_to_vec();

        // Through the TerminalMessage codec: msg.data carries the body
        // base64'd in both directions; the body itself is opaque.
        let msg = TerminalMessage {
            msg_type: "heartbeat".to_string(),
            session_id: "sess-aux".to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(&raw),
            ..Default::default()
        };
        let (header, body_out) = terminal_msg_to_parts(&msg).unwrap();
        assert_eq!(header.r#type, MsgType::TypeHeartbeat as i32);
        let frame = encode_frame(&header, &body_out).unwrap();
        let back = frame_to_terminal_msg(&frame).unwrap();
        let body_bytes = base64::engine::general_purpose::STANDARD
            .decode(&back.data)
            .unwrap();
        let decoded = HeartbeatBody::decode(body_bytes.as_slice()).unwrap();
        let aux = decoded.downlink_aux.expect("aux must survive the codec");
        assert_eq!(aux.viewer, 7);
        assert_eq!(aux.skipped_seqs, vec![12, 13]);
        assert!(!aux.snapshot_begin);

        // Legacy heartbeat (no aux) still decodes with the record absent.
        let legacy = HeartbeatBody {
            seq: 1,
            sent_at_ms: 5,
            downlink_aux: None,
        };
        let legacy_decoded = HeartbeatBody::decode(legacy.encode_to_vec().as_slice()).unwrap();
        assert!(legacy_decoded.downlink_aux.is_none());
    }

    #[test]
    fn observer_msg_types_roundtrip() {
        for (name, msg_type) in [
            ("observer_hello", MsgType::TypeObserverHello),
            ("observer_hello_ack", MsgType::TypeObserverHelloAck),
            ("observer_ack", MsgType::TypeObserverAck),
            ("observer_replay_done", MsgType::TypeObserverReplayDone),
        ] {
            let parsed = msg_type_from_str(name).expect("observer string must map");
            assert_eq!(parsed, msg_type);
            assert_eq!(msg_type_to_str(parsed), name);
        }
    }

    #[test]
    fn observer_control_is_plaintext_data_allowlist() {
        for msg_type in [
            MsgType::TypeObserverHello,
            MsgType::TypeObserverHelloAck,
            MsgType::TypeObserverAck,
            MsgType::TypeObserverReplayDone,
        ] {
            assert_eq!(msg_class(msg_type), MsgClass::Data);
            assert!(
                data_plane_plaintext_allowed(msg_type),
                "{msg_type:?} should be accepted as browser<->omts plaintext control"
            );
        }
    }

    #[test]
    fn msg_type_from_str_unknown_returns_none() {
        // Fail-loud: unknown strings must NOT silently fall back to TypeOutput.
        assert_eq!(msg_type_from_str("bogus"), None);
        assert_eq!(msg_type_from_str(""), None);
        assert_eq!(msg_type_from_str("Output"), None); // case-sensitive
    }

    #[test]
    fn terminal_msg_to_parts_unknown_type_errors() {
        let msg = TerminalMessage {
            msg_type: "not_a_real_type".into(),
            session_id: "s1".into(),
            ..Default::default()
        };
        match terminal_msg_to_parts(&msg) {
            Err(FrameError::UnknownMsgType(s)) => assert_eq!(s, "not_a_real_type"),
            other => panic!("expected UnknownMsgType, got {:?}", other),
        }
    }

    #[test]
    fn terminal_msg_output_roundtrip() {
        use base64::Engine;
        let raw_bytes = b"hello\x1b[31mred\x1b[0m";
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw_bytes);
        let msg = TerminalMessage {
            msg_type: "output".into(),
            session_id: "s1".into(),
            data: b64,
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "output");
        assert_eq!(decoded.session_id, "s1");
        // Verify data round-trips through base64
        let decoded_bytes = base64::engine::general_purpose::STANDARD
            .decode(&decoded.data)
            .unwrap();
        assert_eq!(decoded_bytes, raw_bytes);
    }

    #[test]
    fn terminal_msg_input_roundtrip() {
        let msg = TerminalMessage {
            msg_type: "input".into(),
            session_id: "s1".into(),
            data: "ls -la\n".into(),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "input");
        assert_eq!(decoded.data, "ls -la\n");
    }

    #[test]
    fn terminal_msg_create_roundtrip() {
        let msg = TerminalMessage {
            msg_type: "create".into(),
            session_id: "s2".into(),
            cmd: "/bin/bash".into(),
            args: "-l".into(),
            cwd: "/home/user".into(),
            cols: 120,
            rows: 40,
            env: r#"{"TERM":"xterm"}"#.into(),
            name: "my shell".into(),
            device_id: "dev1".into(),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "create");
        assert_eq!(decoded.cmd, "/bin/bash");
        assert_eq!(decoded.args, "-l");
        assert_eq!(decoded.cwd, "/home/user");
        assert_eq!(decoded.cols, 120);
        assert_eq!(decoded.rows, 40);
        assert_eq!(decoded.name, "my shell");
        assert_eq!(decoded.device_id, "dev1");
    }

    #[test]
    fn terminal_msg_create_nonce_roundtrip() {
        use base64::Engine;
        // #211: the agent creation nonce rides base64 in data on the
        // TerminalMessage layer and in CreateBody.create_nonce on the wire.
        let msg = TerminalMessage {
            msg_type: "create".into(),
            session_id: "s3".into(),
            cmd: "/bin/bash".into(),
            data: base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.data, msg.data, "nonce must survive the wire");
        // And a create WITHOUT a nonce stays legacy-clean (no data set).
        let legacy = TerminalMessage {
            msg_type: "create".into(),
            session_id: "s3".into(),
            cmd: "/bin/bash".into(),
            ..Default::default()
        };
        let decoded = frame_to_terminal_msg(&terminal_msg_to_frame(&legacy).unwrap()).unwrap();
        assert_eq!(decoded.data, "", "absent nonce must not fabricate data");
    }

    #[test]
    fn terminal_msg_create_ack_roundtrip() {
        use base64::Engine;
        // #211: per-request create receipt — data = base64(instance nonce),
        // status "spawned" | "exists" maps to CreateAckBody.spawned.
        for (status, expect_spawned) in [("spawned", true), ("exists", false)] {
            let msg = TerminalMessage {
                msg_type: "create_ack".into(),
                session_id: "s3".into(),
                data: base64::engine::general_purpose::STANDARD.encode([0x22u8; 32]),
                status: status.into(),
                ..Default::default()
            };
            let frame = terminal_msg_to_frame(&msg).unwrap();
            let decoded = frame_to_terminal_msg(&frame).unwrap();
            assert_eq!(decoded.msg_type, "create_ack");
            assert_eq!(decoded.status, status);
            assert_eq!(
                base64::engine::general_purpose::STANDARD
                    .decode(&decoded.data)
                    .unwrap(),
                vec![0x22u8; 32]
            );
            let (_, body) = terminal_msg_to_parts(&msg).unwrap();
            use prost::Message;
            let ack = CreateAckBody::decode(body.as_slice()).unwrap();
            assert_eq!(ack.spawned, expect_spawned);
        }
        // An empty nonce decodes back to empty (no proof) — never garbage.
        let empty = TerminalMessage {
            msg_type: "create_ack".into(),
            session_id: "s3".into(),
            status: "exists".into(),
            ..Default::default()
        };
        let decoded = frame_to_terminal_msg(&terminal_msg_to_frame(&empty).unwrap()).unwrap();
        assert_eq!(decoded.data, "");
    }

    #[test]
    fn terminal_msg_resize_roundtrip() {
        let msg = TerminalMessage {
            msg_type: "resize".into(),
            session_id: "s1".into(),
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "resize");
        assert_eq!(decoded.cols, 80);
        assert_eq!(decoded.rows, 24);
        // An ordinary resize carries no mode payload — bytes are identical
        // to the pre-field shape for old receivers.
        assert!(decoded.snapshot_modes.is_none());
    }

    #[test]
    fn terminal_msg_resize_snapshot_modes_roundtrip() {
        // Issue #8 fix: the snapshot trailing confirmation carries the
        // holder's terminal-mode end-state.
        let msg = TerminalMessage {
            msg_type: "resize".into(),
            session_id: "s1".into(),
            cols: 100,
            rows: 30,
            status: "snapshot".into(),
            snapshot_modes: Some(crate::message::SnapshotModesInfo {
                active_buffer: 2,
                mouse_protocol: 3,
                mouse_encoding: 1,
            }),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.status, "snapshot");
        let modes = decoded.snapshot_modes.expect("modes survive the wire");
        assert_eq!(modes.active_buffer, 2);
        assert_eq!(modes.mouse_protocol, 3);
        assert_eq!(modes.mouse_encoding, 1);
    }

    #[test]
    fn terminal_msg_status_roundtrip() {
        let msg = TerminalMessage {
            msg_type: "status".into(),
            session_id: "s1".into(),
            status: "exited".into(),
            exit_code: 1,
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "status");
        assert_eq!(decoded.status, "exited");
        assert_eq!(decoded.exit_code, 1);
    }

    #[test]
    fn terminal_msg_control_roundtrip() {
        // Simple control message with no body
        let msg = TerminalMessage {
            msg_type: "handoff".into(),
            device_id: "dev1".into(),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).unwrap();
        let decoded = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(decoded.msg_type, "handoff");
        assert_eq!(decoded.device_id, "dev1");
    }

    #[test]
    fn e2e_auth_binary_roundtrip() {
        // E2E auth body contains binary protobuf data that must survive
        // the TerminalMessage round-trip without corruption.
        let auth_body = AuthBody {
            pubkey: "ssh-ed25519 AAAA test".into(),
            ecdh_pub: vec![0x00, 0x01, 0x80, 0xFF, 0xFE], // non-UTF8 bytes
            signature: vec![0xDE, 0xAD, 0xBE, 0xEF],
            challenge: b"ed25519".to_vec(),
            reconnect_token: vec![],
            sender_id: 0,
            ecdh_signature: vec![],
            key_confirm: vec![],
            ecdh_pub_echo: vec![],
            pubkey_raw: vec![],
            user_pubkey_raw: vec![],
            bootstrap_fingerprint: vec![],
            register_key: false,
            auth_issued_at: 0,
            pake_request: vec![],
            pake_response: vec![],
            pake_finish: vec![],
            identity_handshake: None,
        };
        let body_bytes = auth_body.encode_to_vec();

        let hdr = Header {
            sid: "sess-e2e".into(),
            r#type: MsgType::TypeAuth as i32,
            ..Default::default()
        };
        let frame = encode_frame(&hdr, &body_bytes).unwrap();

        // Decode to TerminalMessage (server hub intermediary)
        let msg = frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(msg.msg_type, "auth");

        // Re-encode from TerminalMessage back to frame
        let frame2 = terminal_msg_to_frame(&msg).unwrap();
        let (_, body2) = decode_frame(&frame2).unwrap();

        // Binary body must be bit-identical
        assert_eq!(body2, body_bytes);
    }

    #[test]
    fn msg_class_class_a_members() {
        // Spec §6.1 Class A: must travel E2E encrypted.
        assert_eq!(msg_class(MsgType::TypeCreate), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeError), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeFilesCwd), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeClaim), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeClaimPrompt), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeClaimAck), MsgClass::A);
        // §6.8 rev-2 — TOFU challenge/response must travel on OLD session E2E.
        assert_eq!(msg_class(MsgType::TypeTofuChallenge), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeTofuCode), MsgClass::A);
        assert_eq!(msg_class(MsgType::TypeHeartbeat), MsgClass::A);
    }

    #[test]
    fn msg_class_class_b_members() {
        // Spec §6.1 Class B: header-only metadata, body MUST be empty.
        assert_eq!(msg_class(MsgType::TypeStatus), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeReconcile), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeClientDisconnected), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeDeviceReconnected), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeSnapshotBegin), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeHandoff), MsgClass::B);
        assert_eq!(msg_class(MsgType::TypeTakeoverComplete), MsgClass::B);
    }

    #[test]
    fn msg_class_data_plane_members() {
        // Data plane: opaque encrypted bodies, classification does not apply.
        assert_eq!(msg_class(MsgType::TypeOutput), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeInput), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeResize), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeRefresh), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeFileOp), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeAuth), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeKeyReq), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeSessionKey), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeRekey), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeSnapshot), MsgClass::Data);
        assert_eq!(msg_class(MsgType::TypeKill), MsgClass::Data);
        assert_eq!(
            msg_class(MsgType::TypeAuthorizePubkeyRequest),
            MsgClass::Data
        );
        assert_eq!(msg_class(MsgType::TypeAuthorizePubkeyAck), MsgClass::Data);
    }

    #[test]
    fn decode_server_control_rejects_class_a_with_kv_zero() {
        // Spec §6.1 branch 1: Class A without a session key is a bug caught at codec level.
        for t in [
            MsgType::TypeCreate,
            MsgType::TypeError,
            MsgType::TypeFilesCwd,
            MsgType::TypeClaim,
            MsgType::TypeClaimPrompt,
            MsgType::TypeClaimAck,
            MsgType::TypeTofuChallenge,
            MsgType::TypeTofuCode,
        ] {
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                kv: 0, // <-- the violation
                ..Default::default()
            };
            let err = decode_server_control(&hdr, b"", Direction::ServerToClient)
                .expect_err(&format!("{:?} with kv=0 must be rejected", t));
            match err {
                FrameError::UnencryptedClassA { msg_type } => assert_eq!(msg_type, t),
                other => panic!("{:?}: expected UnencryptedClassA, got {:?}", t, other),
            }
        }
    }

    #[test]
    fn decode_server_control_rejects_data_plane_kv_zero_for_opaque_types() {
        // Branch 4: post-handshake Data-plane types MUST be encrypted. A
        // compromised omts forging plaintext TypeInput / TypeFileOp / file
        // chunks was the RCE-as-omtc-user vector — close it at the codec.
        // TypeKill is intentionally absent — see `data_plane_plaintext_allowed`
        // and the `data_plane_plaintext_session_close_accepted` integration
        // test. omts emits plaintext kill from HTTP delete + reconcile.
        for t in [
            MsgType::TypeInput,
            MsgType::TypeOutput,
            MsgType::TypeResize,
            MsgType::TypeRefresh,
            MsgType::TypeFileOp,
            MsgType::TypeSnapshot,
            MsgType::TypeKeyReq,
            MsgType::TypeFileUploadChunk,
            MsgType::TypeFileUploadChunkResp,
            MsgType::TypeFileDownloadStart,
            MsgType::TypeFileDownloadStartResp,
            MsgType::TypeFileDownloadChunk,
            MsgType::TypeFileTransferCancel,
        ] {
            // Sanity: these must be Data-plane (not Class A/B) — otherwise
            // branch 1 / 2 catches them first and this test is moot.
            assert_eq!(
                msg_class(t),
                MsgClass::Data,
                "{:?} must be Data plane for branch 4 to apply",
                t
            );
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                kv: 0, // <-- the violation
                ..Default::default()
            };
            // Body content is irrelevant: the gate fires before body decode.
            // Pass non-empty bytes to make sure we're not accidentally
            // tripping a future "empty body" rule instead.
            let body = b"forged-by-compromised-relay";
            let err = decode_server_control(&hdr, body, Direction::ServerToClient)
                .expect_err(&format!("{:?} with kv=0 must be rejected", t));
            match err {
                FrameError::UnencryptedDataPlane { msg_type } => assert_eq!(msg_type, t),
                other => panic!("{:?}: expected UnencryptedDataPlane, got {:?}", t, other),
            }
        }
    }

    #[test]
    fn decode_server_control_accepts_data_plane_kv_zero_for_handshake_types() {
        // Branch 4 carve-out: handshake types fly before a session key
        // exists. Integrity for these is enforced inside their own
        // handlers (for example, the TypeAuth identity signature).
        for t in [
            MsgType::TypeAuth,
            MsgType::TypeRekey,
            MsgType::TypeSessionKey,
        ] {
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                kv: 0,
                ..Default::default()
            };
            assert!(
                decode_server_control(&hdr, b"opaque-handshake-bytes", Direction::ServerToClient)
                    .is_ok(),
                "{:?} with kv=0 must be accepted (handshake carve-out)",
                t
            );
        }
    }

    #[test]
    fn decode_server_control_accepts_data_plane_kv_zero_for_signed_envelope_types() {
        // Branch 4 carve-out: SignedMeta + rename request/ack ride plaintext
        // because the Ed25519 signature inside the body is the integrity
        // anchor. omts emits these itself (handler_devices.rs +
        // handler_terminal.rs) — confirming with a positive test prevents
        // an over-eager future tightening from breaking device/session
        // rename and signed-meta broadcast.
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
            MsgType::TypeAuthorizePubkeyRequest,
            MsgType::TypeAuthorizePubkeyAck,
        ] {
            let hdr = Header {
                sid: "".into(),
                r#type: t as i32,
                kv: 0,
                ..Default::default()
            };
            assert!(
                decode_server_control(&hdr, b"signed-envelope", Direction::ServerToClient).is_ok(),
                "{:?} with kv=0 must be accepted (Ed25519-signed envelope)",
                t
            );
        }
    }

    #[test]
    fn decode_server_control_accepts_data_plane_kv_positive_for_opaque_types() {
        // Encrypted Data-plane passes the guard; the real AEAD check
        // happens later in the omtc/browser decrypt path.
        for t in [
            MsgType::TypeInput,
            MsgType::TypeFileOp,
            MsgType::TypeOutput,
            MsgType::TypeFileUploadChunk,
        ] {
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                kv: 7,
                ..Default::default()
            };
            assert!(
                decode_server_control(&hdr, b"ciphertext", Direction::ServerToClient).is_ok(),
                "{:?} with kv>0 must pass",
                t
            );
        }
    }

    #[test]
    fn decode_server_control_rejects_class_b_with_non_empty_body() {
        // Spec §6.1 branch 2: Class B body MUST be empty.
        for t in [
            MsgType::TypeStatus,
            MsgType::TypeReconcile,
            MsgType::TypeClientDisconnected,
            MsgType::TypeDeviceReconnected,
            MsgType::TypeSnapshotBegin,
            MsgType::TypeHandoff,
            MsgType::TypeTakeoverComplete,
        ] {
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                // Class B is header-only; direction matters for TypeReconcile only.
                ..Default::default()
            };
            let body = b"anything-here-is-a-violation";
            // Pick a direction that does NOT trigger branch 3 for TypeReconcile.
            let dir = if t == MsgType::TypeReconcile {
                Direction::ClientToServer
            } else {
                Direction::ServerToClient
            };
            let err = decode_server_control(&hdr, body, dir)
                .expect_err(&format!("{:?} with body must be rejected", t));
            match err {
                FrameError::ClassBWithBody { msg_type, body_len } => {
                    assert_eq!(msg_type, t);
                    assert_eq!(body_len, body.len());
                }
                other => panic!("{:?}: expected ClassBWithBody, got {:?}", t, other),
            }
        }
    }

    #[test]
    fn decode_server_control_accepts_class_b_with_empty_body() {
        for t in [
            MsgType::TypeStatus,
            MsgType::TypeClientDisconnected,
            MsgType::TypeDeviceReconnected,
            MsgType::TypeSnapshotBegin,
            MsgType::TypeHandoff,
            MsgType::TypeTakeoverComplete,
        ] {
            let hdr = Header {
                sid: "s".into(),
                r#type: t as i32,
                ..Default::default()
            };
            assert!(
                decode_server_control(&hdr, b"", Direction::ServerToClient).is_ok(),
                "{:?} with empty body must be accepted",
                t
            );
        }
    }

    #[test]
    fn decode_server_control_accepts_class_a_with_kv_positive() {
        // Encrypted Class A passes the guard (real AEAD check happens later
        // in the client decrypt path — this guard only catches plaintext ones).
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeCreate as i32,
            kv: 7,
            ..Default::default()
        };
        let body = b"irrelevant-opaque-ciphertext";
        assert!(decode_server_control(&hdr, body, Direction::ServerToClient).is_ok());
    }

    #[test]
    fn decode_server_control_rejects_server_to_client_reconcile() {
        // Spec §6.1 branch 3: TypeReconcile is client→server only. A server
        // synthesizing one would be telling the client that it already handled
        // a reconcile the client never sent — nothing legitimate carries this
        // direction, and reversing it would let omts forge session-list truth.
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeReconcile as i32,
            ..Default::default()
        };
        let err = decode_server_control(&hdr, b"", Direction::ServerToClient)
            .expect_err("server→client TypeReconcile must be rejected");
        match err {
            FrameError::WrongDirectionReconcile => {}
            other => panic!("expected WrongDirectionReconcile, got {:?}", other),
        }
    }

    #[test]
    fn decode_server_control_accepts_client_to_server_reconcile() {
        // Legitimate direction passes (body stays empty — Class B rule from branch 2).
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeReconcile as i32,
            ..Default::default()
        };
        assert!(decode_server_control(&hdr, b"", Direction::ClientToServer).is_ok());
    }

    #[test]
    fn frame_error_display_for_class_split_variants() {
        // Pin the human-readable text — these errors surface in production
        // logs and the message is part of the external-facing contract.
        let e = FrameError::UnencryptedClassA {
            msg_type: MsgType::TypeCreate,
        };
        let s = format!("{}", e);
        assert!(s.contains("Class A"), "got: {}", s);
        assert!(s.contains("TypeCreate"), "got: {}", s);
        assert!(s.contains("kv=0"), "got: {}", s);

        let e = FrameError::ClassBWithBody {
            msg_type: MsgType::TypeStatus,
            body_len: 42,
        };
        let s = format!("{}", e);
        assert!(s.contains("Class B"), "got: {}", s);
        assert!(s.contains("TypeStatus"), "got: {}", s);
        assert!(s.contains("42"), "got: {}", s);

        let e = FrameError::WrongDirectionReconcile;
        let s = format!("{}", e);
        assert!(s.contains("TypeReconcile"), "got: {}", s);
        assert!(
            s.contains("server→client") || s.contains("client-only") || s.contains("client→server"),
            "expected direction wording, got: {}",
            s
        );

        let e = FrameError::UnencryptedDataPlane {
            msg_type: MsgType::TypeFileOp,
        };
        let s = format!("{}", e);
        assert!(s.contains("Data-plane"), "got: {}", s);
        assert!(s.contains("TypeFileOp"), "got: {}", s);
        assert!(s.contains("kv=0"), "got: {}", s);
    }

    #[test]
    fn is_class_a_and_is_class_b_match_msg_class() {
        for t in [
            MsgType::TypeCreate,
            MsgType::TypeError,
            MsgType::TypeFilesCwd,
            MsgType::TypeClaim,
            MsgType::TypeHandoff,
            MsgType::TypeTakeoverComplete,
            MsgType::TypeClaimPrompt,
            MsgType::TypeClaimAck,
            MsgType::TypeStatus,
            MsgType::TypeReconcile,
            MsgType::TypeClientDisconnected,
            MsgType::TypeDeviceReconnected,
            MsgType::TypeSnapshotBegin,
            MsgType::TypeOutput,
            MsgType::TypeInput,
            MsgType::TypeAuthorizePubkeyRequest,
            MsgType::TypeAuthorizePubkeyAck,
        ] {
            assert_eq!(
                is_class_a(t),
                msg_class(t) == MsgClass::A,
                "is_class_a mismatch for {:?}",
                t
            );
            assert_eq!(
                is_class_b(t),
                msg_class(t) == MsgClass::B,
                "is_class_b mismatch for {:?}",
                t
            );
        }
    }
}

/// Error returned by [`canonical_auth_reply_message`] when an input field
/// exceeds the 16-bit length prefix it would be framed with on the wire.
/// Callers are expected to validate at the protocol boundary and surface
/// these as higher-level auth errors.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CanonicalMessageError {
    #[error("sid exceeds 65535 bytes")]
    SidTooLong,
    #[error("reconnect_token exceeds 65535 bytes")]
    ReconnectTokenTooLong,
}

/// Canonical byte string that omtc signs in AUTH_REPLY to bind its Ed25519
/// identity to the ECDH ephemeral AND the reconnect_token it just generated.
/// The browser verifies with omtc's `pubkey_raw`. The domain separator
/// prevents cross-protocol replay.
///
/// Layout (all length-prefixed where variable):
/// ```text
///   "omt-v3-auth-reply-v1" (20 bytes ASCII, fixed domain separator)
///   || u16-BE(sid.len()) || sid (utf-8)
///   || browser_ecdh_pub  (32 bytes, fixed)
///   || omtc_ecdh_pub     (32 bytes, fixed)
///   || u16-BE(reconnect_token.len()) || reconnect_token
/// ```
///
/// Returns `Err` if `sid` or `reconnect_token` exceeds `u16::MAX` bytes.
/// This is the single source of truth; all consumer stacks (browser
/// WebCrypto, future admin tooling, tests) must reproduce these bytes.
pub fn canonical_auth_reply_message(
    sid: &str,
    browser_ecdh_pub: &[u8; 32],
    omtc_ecdh_pub: &[u8; 32],
    reconnect_token: &[u8],
) -> Result<Vec<u8>, CanonicalMessageError> {
    const DOMAIN: &[u8] = b"omt-v3-auth-reply-v1";
    let sid_bytes = sid.as_bytes();
    if sid_bytes.len() > u16::MAX as usize {
        return Err(CanonicalMessageError::SidTooLong);
    }
    if reconnect_token.len() > u16::MAX as usize {
        return Err(CanonicalMessageError::ReconnectTokenTooLong);
    }
    let mut out = Vec::with_capacity(
        DOMAIN.len() + 2 + sid_bytes.len() + 32 + 32 + 2 + reconnect_token.len(),
    );
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(&(sid_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(sid_bytes);
    out.extend_from_slice(browser_ecdh_pub);
    out.extend_from_slice(omtc_ecdh_pub);
    out.extend_from_slice(&(reconnect_token.len() as u16).to_be_bytes());
    out.extend_from_slice(reconnect_token);
    Ok(out)
}

#[cfg(test)]
mod canonical_auth_reply_tests {
    use super::{CanonicalMessageError, canonical_auth_reply_message};

    #[test]
    fn canonical_layout_matches_spec() {
        let browser_ecdh = [0x00u8; 32];
        let omtc_ecdh = [0xFFu8; 32];
        let sid = "s1";
        let token = b"tok-1234";

        let got = canonical_auth_reply_message(sid, &browser_ecdh, &omtc_ecdh, token)
            .expect("inputs are within u16 bounds");

        let mut want = Vec::new();
        want.extend_from_slice(b"omt-v3-auth-reply-v1"); // 20 bytes
        want.extend_from_slice(&(sid.len() as u16).to_be_bytes()); // 0x0002
        want.extend_from_slice(sid.as_bytes()); // "s1"
        want.extend_from_slice(&browser_ecdh); // 32 bytes of 0x00
        want.extend_from_slice(&omtc_ecdh); // 32 bytes of 0xFF
        want.extend_from_slice(&(token.len() as u16).to_be_bytes()); // 0x0008
        want.extend_from_slice(token); // "tok-1234"

        assert_eq!(got, want);
        // Total: 20 + 2 + 2 + 32 + 32 + 2 + 8 = 98 bytes
        assert_eq!(got.len(), 20 + 2 + 2 + 32 + 32 + 2 + 8);
    }

    #[test]
    fn canonical_rejects_oversized_sid() {
        let browser_ecdh = [0x00u8; 32];
        let omtc_ecdh = [0xFFu8; 32];
        let big_sid = "a".repeat(65_536);
        let token = b"tok";

        let err = canonical_auth_reply_message(&big_sid, &browser_ecdh, &omtc_ecdh, token)
            .expect_err("sid of 65536 bytes must be rejected");
        assert_eq!(err, CanonicalMessageError::SidTooLong);
    }

    #[test]
    fn canonical_rejects_oversized_reconnect_token() {
        let browser_ecdh = [0x00u8; 32];
        let omtc_ecdh = [0xFFu8; 32];
        let sid = "s1";
        let big_token = vec![0u8; 65_536];

        let err = canonical_auth_reply_message(sid, &browser_ecdh, &omtc_ecdh, &big_token)
            .expect_err("reconnect_token of 65536 bytes must be rejected");
        assert_eq!(err, CanonicalMessageError::ReconnectTokenTooLong);
    }

    #[test]
    fn known_cross_stack_vector() {
        // Cross-stack vector. Consumer stacks (browser WebCrypto, Python admin
        // tooling) MUST produce the same canonical bytes and the same signature.
        //   seed          = [0x42; 32]
        //   sid           = "omt-cross-vector"
        //   browser_ecdh  = [0xAA; 32]
        //   omtc_ecdh     = [0xBB; 32]
        //   token         = 0x01 0x02 0x03 0x04 0x05 0x06 0x07 0x08
        let seed = [0x42u8; 32];
        let sid = "omt-cross-vector";
        let browser_ecdh = [0xAAu8; 32];
        let omtc_ecdh = [0xBBu8; 32];
        let token: &[u8] = &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];

        let msg = canonical_auth_reply_message(sid, &browser_ecdh, &omtc_ecdh, token)
            .expect("inputs within bounds");

        // Committed cross-stack canonical bytes. Calibrated on first green run.
        const EXPECTED_CANONICAL_HEX: &str = "6f6d742d76332d617574682d7265706c792d763100106f6d742d63726f73732d766563746f72aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb00080102030405060708";
        let got_canonical_hex: String = msg.iter().map(|b| format!("{:02x}", b)).collect();
        assert_eq!(
            got_canonical_hex, EXPECTED_CANONICAL_HEX,
            "committed cross-stack canonical bytes must match: got {got_canonical_hex}"
        );

        use ed25519_dalek::Signer;
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        let sig = signing.sign(&msg).to_bytes();
        const EXPECTED_SIGNATURE_HEX: &str = "16a7b64e4c16d78371d56fc8afd7299f8e5036855174be520c2ab43b034c8327e8889bd512bb15ef5d7ee1a30a9a5ca01c9c82728fa64ad2d4a3cbe95aa55d04";
        let got_sig_hex: String = sig.iter().map(|b| format!("{:02x}", b)).collect();
        assert_eq!(
            got_sig_hex, EXPECTED_SIGNATURE_HEX,
            "committed cross-stack signature must match: got {got_sig_hex}"
        );
    }
}

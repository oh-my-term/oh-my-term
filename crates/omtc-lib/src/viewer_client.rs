//! Viewer-side `omt_v3` + `auth_v2` E2EE client for connecting one `omtc` CLI
//! directly (or over Tailscale DERP / IP-DERP) to another `omtc` device.
//!
//! Speaks the exact same wire protocol as `omtn`/`omta`:
//! - Direct TCP WebSocket `ws://<addr>/ws/device`, OR
//! - Tailscale DERP / IP-DERP tunnel (`omt_p2p::derp::connect_derp_tunnel`) with
//!   raw WebSocket framing (`WebSocketStream::from_raw_socket`).
//! - Confirmed `auth_v2` mutual handshake (Ed25519 / P-384 + X25519 + AES-256-GCM)
//!   supporting both `authorized_keys` and OPAQUE PAKE password authentication
//!   (with optional `register_key` to enroll this `omtc`'s public key).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use omt_common::frame::{COMP_LZ4, COMP_NONE, compress_body, decode_frame, decompress_body, encode_frame};
use omt_common::identity_handshake as hs;
use omt_common::identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm};
use omt_common::message::TerminalMessage;
use omt_common::models::TailscaleEndpoint;
use omt_common::proto::{
    DEVICE_CONTROL_SID, MsgType, StatusBody, terminal_msg_to_parts,
    v3::{AuthBody, CreateAckBody, Header, ResizeBody, SessionKeyBody},
};
use prost::Message as _;
use rand_core::{OsRng, RngCore};
use ring::aead;
pub use ssh_key::PrivateKey;
use subtle::ConstantTimeEq;
use tokio::io::DuplexStream;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::Zeroizing;

use crate::auth::{compute_key_confirm_with_label, derive_session_key_with_salt};
use crate::bootstrap_commit::{bootstrap_fingerprint, versioned_bootstrap_fingerprint};
use crate::e2e_crypto::FrameCrypto;
use crate::identity;
use crate::pake;
use crate::ssh_keys::connection_key_fingerprint;

const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DIRECT_HEAD_START: Duration = Duration::from_millis(500);
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct ConnectTarget {
    pub addresses: Vec<String>,
    pub tailscale: Option<TailscaleEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectedVia {
    Direct(String),
    Derp(String),
}

#[derive(Debug, Clone, Default)]
pub struct DeviceTrust {
    /// Expected `SHA256:...` fingerprint of the remote device identity key.
    pub expected_sha256: Option<String>,
    /// Optional 8-byte TOFU bootstrap commit (16 hex chars) to verify against
    /// `AUTH_REPLY.bootstrap_fingerprint`.
    pub expected_tofu_commit: Option<[u8; 8]>,
}

#[derive(Debug, Clone)]
pub enum AuthMode {
    AuthorizedKeys,
    Password { password: String, register_key: bool },
}

#[derive(Debug, Clone)]
pub struct AuthOutcome {
    pub device_sha256: String,
    pub device_pubkey_raw: Vec<u8>,
    pub bootstrap_verified: bool,
    pub has_bootstrap_fingerprint: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ViewerAuthError {
    #[error("unauthorized by remote device: {0}")]
    Unauthorized(String),
    #[error("remote device identity mismatch (expected {expected}, got {actual})")]
    IdentityMismatch { expected: String, actual: String },
    #[error("remote device TOFU bootstrap fingerprint mismatch")]
    TofuMismatch,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("transport error: {0}")]
    Transport(String),
}

#[derive(Debug, Clone)]
pub enum ViewerEvent {
    Output {
        sid: String,
        status: String,
        data: Vec<u8>,
    },
    ViewerStatus {
        sid: String,
        status: String,
        exit_code: i32,
    },
    SnapshotBegin {
        sid: String,
        data: String,
    },
    Resize {
        sid: String,
        cols: u32,
        rows: u32,
        sender_id: u32,
    },
    CreateAck {
        sid: String,
        create_nonce: Vec<u8>,
        spawned: bool,
    },
    ListSessionsReply {
        sid: String,
        req_id: String,
        data: String,
    },
    Error {
        sid: String,
        req_id: String,
        status: String,
        data: String,
    },
    Heartbeat {
        sid: String,
    },
    Other {
        header: Header,
        body: Vec<u8>,
    },
}

struct SessionCrypto {
    key: [u8; 32],
    kv: u32,
    sender_id: u32,
    send_seq: u64,
}

type CryptoMap = Arc<Mutex<HashMap<String, SessionCrypto>>>;

type TcpWs = WebSocketStream<MaybeTlsStream<TcpStream>>;
type DerpWs = WebSocketStream<DuplexStream>;

enum WsSink {
    Tcp(Box<SplitSink<TcpWs, WsMessage>>),
    Derp(Box<SplitSink<DerpWs, WsMessage>>),
}

enum WsStream {
    Tcp(Box<SplitStream<TcpWs>>),
    Derp(Box<SplitStream<DerpWs>>),
}

impl WsSink {
    async fn send(&mut self, msg: WsMessage) -> Result<(), String> {
        match self {
            Self::Tcp(s) => s.send(msg).await.map_err(|e| e.to_string()),
            Self::Derp(s) => s.send(msg).await.map_err(|e| e.to_string()),
        }
    }

    async fn close(&mut self) {
        let _ = self.send(WsMessage::Close(None)).await;
    }
}

impl WsStream {
    async fn next(&mut self) -> Option<Result<WsMessage, String>> {
        match self {
            Self::Tcp(s) => s.next().await.map(|r| r.map_err(|e| e.to_string())),
            Self::Derp(s) => s.next().await.map(|r| r.map_err(|e| e.to_string())),
        }
    }
}

#[derive(Clone)]
pub struct ViewerSender {
    sink: Arc<tokio::sync::Mutex<WsSink>>,
    crypto: CryptoMap,
}

pub struct ViewerReceiver {
    stream: WsStream,
    sink: Arc<tokio::sync::Mutex<WsSink>>,
    crypto: CryptoMap,
    pending: VecDeque<Vec<u8>>,
}

pub struct ViewerClient {
    via: ConnectedVia,
    sender: ViewerSender,
    receiver: ViewerReceiver,
    /// Keep the DERP tunnel's path watch channel alive while connected.
    _derp_keepalive: Option<tokio::sync::watch::Receiver<omt_p2p::derp::DerpTunnelPath>>,
}

impl ViewerClient {
    /// Connect to a remote `omtc` over Direct TCP (`/ws/device`) and/or Tailscale DERP.
    pub async fn connect(target: &ConnectTarget, timeout: Duration) -> Result<Self, String> {
        let has_direct = !target.addresses.is_empty();
        let has_derp = target
            .tailscale
            .as_ref()
            .is_some_and(|ts| !ts.derp_servers.is_empty());

        if !has_direct && !has_derp {
            return Err("device has neither direct addresses nor Tailscale DERP servers".into());
        }

        let fut = async {
            match (has_direct, target.tailscale.clone()) {
                (true, Some(ts)) if !ts.derp_servers.is_empty() => {
                    let direct_fut = dial_direct_addresses(&target.addresses);
                    let derp_fut = dial_derp(&ts);
                    tokio::pin!(direct_fut, derp_fut);
                    match tokio::time::timeout(DIRECT_HEAD_START, &mut direct_fut).await {
                        Ok(Ok(conn)) => Ok(conn),
                        Ok(Err(d_err)) => derp_fut
                            .await
                            .map_err(|r_err| format!("direct failed ({d_err}); DERP failed ({r_err})")),
                        Err(_) => {
                            tokio::select! {
                                biased;
                                res = &mut direct_fut => match res {
                                    Ok(conn) => Ok(conn),
                                    Err(d_err) => derp_fut.await.map_err(|r_err| {
                                        format!("direct failed ({d_err}); DERP failed ({r_err})")
                                    }),
                                },
                                res = &mut derp_fut => match res {
                                    Ok(conn) => Ok(conn),
                                    Err(r_err) => direct_fut.await.map_err(|d_err| {
                                        format!("direct failed ({d_err}); DERP failed ({r_err})")
                                    }),
                                },
                            }
                        }
                    }
                }
                (true, _) => dial_direct_addresses(&target.addresses).await,
                (false, Some(ts)) => dial_derp(&ts).await,
                (false, None) => unreachable!(),
            }
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| format!("connection timed out after {}s", timeout.as_secs()))?
    }

    pub fn via(&self) -> &ConnectedVia {
        &self.via
    }

    /// Perform the confirmed `auth_v2` handshake for `sid` (e.g. `"@device"` or
    /// a session UUID). Installs the unwrapped E2E session key for `sid`.
    pub async fn authenticate_sid(
        &mut self,
        sid: &str,
        client_identity: &PrivateKey,
        auth: &AuthMode,
        trust: &DeviceTrust,
    ) -> Result<AuthOutcome, ViewerAuthError> {
        let client_pub = identity::public_key(client_identity)
            .map_err(|e| ViewerAuthError::Protocol(format!("invalid local identity key: {e}")))?;
        let client_pub_raw = client_pub.to_bytes();
        let browser_sig_alg = client_pub.algorithm().wire_id();

        let ephemeral = EphemeralSecret::random();
        let client_ephemeral_pub = PublicKey::from(&ephemeral);
        let client_ephemeral_bytes = client_ephemeral_pub.as_bytes().to_vec();

        // Optional PAKE pre-round when using password authentication.
        let (authorization, pake_finish, register_key, auth_issued_at) = match auth {
            AuthMode::AuthorizedKeys => (hs::AUTHORIZED_KEYS, Vec::new(), false, 0u64),
            AuthMode::Password {
                password,
                register_key,
            } => {
                let issued_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
                    .max(1);
                let (ke1, pake_state) =
                    pake::client_login_start(password).map_err(ViewerAuthError::Protocol)?;
                let pake_profile = omt_common::proto::v3::TerminalIdentityHandshake {
                    version: hs::VERSION,
                    flight: hs::PAKE_REQUEST,
                    browser_signature: browser_sig_alg,
                    device_signature: 0,
                    key_exchange: hs::X25519,
                    aead: hs::AES_256_GCM,
                    authorization: hs::PASSWORD,
                    device_id: "direct_cli".to_string(),
                };
                let pake_req = AuthBody {
                    ecdh_pub: client_ephemeral_bytes.clone(),
                    pubkey_raw: client_pub_raw.clone(),
                    pake_request: ke1,
                    register_key: *register_key,
                    auth_issued_at: issued_at,
                    identity_handshake: Some(pake_profile),
                    ..Default::default()
                };
                self.send_plain_frame(sid, MsgType::TypeAuth, "", &pake_req.encode_to_vec())
                    .await
                    .map_err(ViewerAuthError::Transport)?;

                let (reply_hdr, reply_body) = self
                    .wait_handshake_frame(sid, MsgType::TypeAuth, &client_ephemeral_bytes)
                    .await?;
                let ke2_msg = AuthBody::decode(reply_body.as_slice())
                    .map_err(|e| ViewerAuthError::Protocol(format!("decode PAKE reply: {e}")))?;
                if reply_hdr.status == "unauthorized" {
                    let reason = String::from_utf8_lossy(&ke2_msg.challenge).to_string();
                    return Err(ViewerAuthError::Unauthorized(reason));
                }
                if reply_hdr.status != "pake_continue" {
                    return Err(ViewerAuthError::Protocol(format!(
                        "unexpected PAKE reply status: {}",
                        reply_hdr.status
                    )));
                }
                let reply_profile = ke2_msg
                    .identity_handshake
                    .as_ref()
                    .ok_or_else(|| ViewerAuthError::Protocol("missing PAKE reply profile".into()))?;
                hs::profile_bytes(reply_profile, hs::PAKE_RESPONSE)
                    .map_err(|e| ViewerAuthError::Protocol(e.to_string()))?;
                let dev_alg = IdentitySignatureAlgorithm::from_wire(reply_profile.device_signature)
                    .ok_or_else(|| {
                        ViewerAuthError::Protocol("unsupported device signature algorithm".into())
                    })?;
                let dev_pub = IdentityPublicKey::from_bytes(dev_alg, &ke2_msg.pubkey_raw)
                    .ok_or_else(|| ViewerAuthError::Protocol("invalid device public key".into()))?;
                let actual_sha = connection_key_fingerprint(&dev_pub).to_string();
                if let Some(expected) = trust.expected_sha256.as_deref()
                    && actual_sha != expected
                {
                    return Err(ViewerAuthError::IdentityMismatch {
                        expected: expected.to_string(),
                        actual: actual_sha,
                    });
                }
                let digest = pake::transport_digest(&client_ephemeral_bytes, sid);
                let ctx = pake::build_context(
                    &ke2_msg.pubkey_raw,
                    &digest,
                    sid,
                    &client_pub_raw,
                    *register_key,
                    issued_at,
                );
                let ke3 = pake::client_login_finish(
                    pake_state,
                    password,
                    &ke2_msg.pake_response,
                    &ctx,
                    &ke2_msg.pubkey_raw,
                )
                .map_err(ViewerAuthError::Protocol)?;
                (hs::PASSWORD, ke3, *register_key, issued_at)
            }
        };

        // Flight 1: OFFER
        let offer_profile = omt_common::proto::v3::TerminalIdentityHandshake {
            version: hs::VERSION,
            flight: hs::OFFER,
            browser_signature: browser_sig_alg,
            device_signature: 0,
            key_exchange: hs::X25519,
            aead: hs::AES_256_GCM,
            authorization,
            device_id: "direct_cli".to_string(),
        };
        let mut offer_body = AuthBody {
            ecdh_pub: client_ephemeral_bytes.clone(),
            pubkey_raw: client_pub_raw.clone(),
            pake_finish,
            register_key,
            auth_issued_at,
            identity_handshake: Some(offer_profile.clone()),
            ..Default::default()
        };
        let (offer_msg, _) = hs::offer_message(sid, &offer_body)
            .map_err(|e| ViewerAuthError::Protocol(format!("build offer transcript: {e}")))?;
        offer_body.signature = identity::sign(client_identity, &offer_msg)
            .map_err(|e| ViewerAuthError::Protocol(format!("sign offer: {e}")))?;

        self.send_plain_frame(sid, MsgType::TypeAuth, "", &offer_body.encode_to_vec())
            .await
            .map_err(ViewerAuthError::Transport)?;

        // Flight 2: RESPONSE
        let (resp_hdr, resp_raw) = self
            .wait_handshake_frame(sid, MsgType::TypeAuth, &client_ephemeral_bytes)
            .await?;
        let resp = AuthBody::decode(resp_raw.as_slice())
            .map_err(|e| ViewerAuthError::Protocol(format!("decode AUTH response: {e}")))?;
        if resp_hdr.status == "unauthorized" {
            let reason = String::from_utf8_lossy(&resp.challenge).to_string();
            return Err(ViewerAuthError::Unauthorized(reason));
        }
        let resp_profile = resp
            .identity_handshake
            .as_ref()
            .ok_or_else(|| ViewerAuthError::Protocol("missing response handshake profile".into()))?;
        let response_transcript = hs::response_message(&offer_msg, &offer_profile, &resp)
            .map_err(|e| ViewerAuthError::Protocol(format!("invalid AUTH response: {e}")))?;
        let dev_alg = IdentitySignatureAlgorithm::from_wire(resp_profile.device_signature)
            .ok_or_else(|| {
                ViewerAuthError::Protocol("unsupported device signature algorithm".into())
            })?;
        let device_key = IdentityPublicKey::from_bytes(dev_alg, &resp.pubkey_raw)
            .ok_or_else(|| ViewerAuthError::Protocol("invalid device public key".into()))?;
        if !device_key.verify(&response_transcript, &resp.ecdh_signature) {
            return Err(ViewerAuthError::Protocol(
                "remote device handshake signature verification failed".into(),
            ));
        }

        let actual_sha = connection_key_fingerprint(&device_key).to_string();
        if let Some(expected) = trust.expected_sha256.as_deref()
            && actual_sha != expected
        {
            return Err(ViewerAuthError::IdentityMismatch {
                expected: expected.to_string(),
                actual: actual_sha,
            });
        }

        let has_bootstrap_fp = resp.bootstrap_fingerprint.len() == 32;
        let mut bootstrap_verified = false;
        if let Some(commit) = trust.expected_tofu_commit {
            if resp.bootstrap_fingerprint.len() != 32 {
                return Err(ViewerAuthError::TofuMismatch);
            }
            let expected_fp = match &device_key {
                IdentityPublicKey::Ed25519(k) => bootstrap_fingerprint(k.as_bytes(), &commit),
                IdentityPublicKey::EcdsaP384Sha384(_) => {
                    versioned_bootstrap_fingerprint(dev_alg, &resp.pubkey_raw, &commit)
                }
            };
            if expected_fp.ct_eq(&resp.bootstrap_fingerprint).unwrap_u8() != 1 {
                return Err(ViewerAuthError::TofuMismatch);
            }
            bootstrap_verified = true;
        }

        // Derive transport key & verify key_confirm.
        let device_ephemeral: [u8; 32] = resp
            .ecdh_pub
            .as_slice()
            .try_into()
            .map_err(|_| ViewerAuthError::Protocol("bad device ephemeral key".into()))?;
        let shared = ephemeral.diffie_hellman(&PublicKey::from(device_ephemeral));
        if !shared.was_contributory() {
            return Err(ViewerAuthError::Protocol(
                "non-contributory X25519 shared secret".into(),
            ));
        }
        let transport_key = Zeroizing::new(
            derive_session_key_with_salt(shared.as_bytes(), sid, hs::KDF_SALT)
                .map_err(|e| ViewerAuthError::Protocol(e.to_string()))?,
        );
        let expected_confirm = compute_key_confirm_with_label(&transport_key, hs::KEY_CONFIRM);
        if resp.key_confirm.len() != 32 || expected_confirm.ct_eq(&resp.key_confirm).unwrap_u8() != 1
        {
            return Err(ViewerAuthError::Protocol(
                "remote device key_confirm MAC mismatch".into(),
            ));
        }

        // Flight 3: CONFIRMATION
        let mut confirm_profile = resp_profile.clone();
        confirm_profile.flight = hs::CONFIRMATION;
        let confirm_msg = hs::confirmation_message(&response_transcript);
        let confirm_sig = identity::sign(client_identity, &confirm_msg)
            .map_err(|e| ViewerAuthError::Protocol(format!("sign confirmation: {e}")))?;
        let confirm_body = AuthBody {
            ecdh_pub_echo: client_ephemeral_bytes.clone(),
            signature: confirm_sig,
            identity_handshake: Some(confirm_profile),
            ..Default::default()
        };
        self.send_plain_frame(sid, MsgType::TypeAuth, "", &confirm_body.encode_to_vec())
            .await
            .map_err(ViewerAuthError::Transport)?;

        // Receive TypeSessionKey (or unauthorized TypeAuth if confirmation was rejected).
        let (sk_hdr, sk_raw) = self
            .wait_session_key_or_auth_error(sid, &client_ephemeral_bytes, &client_pub_raw)
            .await?;
        if sk_hdr.r#type == MsgType::TypeAuth as i32 {
            let err_body = AuthBody::decode(sk_raw.as_slice()).unwrap_or_default();
            let reason = String::from_utf8_lossy(&err_body.challenge).to_string();
            return Err(ViewerAuthError::Unauthorized(reason));
        }
        let sk_body = SessionKeyBody::decode(sk_raw.as_slice())
            .map_err(|e| ViewerAuthError::Protocol(format!("decode SessionKeyBody: {e}")))?;
        if sk_body.kv == 0 {
            return Err(ViewerAuthError::Protocol("received kv=0 session key".into()));
        }
        let session_key = unwrap_session_key(
            &transport_key,
            &sk_body.pubkey_fingerprint,
            &sk_body.key,
        )
        .map_err(ViewerAuthError::Protocol)?;

        let sender_id = random_nonzero_u32();
        self.sender.crypto.lock().unwrap().insert(
            sid.to_string(),
            SessionCrypto {
                key: session_key,
                kv: sk_body.kv,
                sender_id,
                send_seq: 1,
            },
        );

        Ok(AuthOutcome {
            device_sha256: actual_sha,
            device_pubkey_raw: resp.pubkey_raw,
            bootstrap_verified,
            has_bootstrap_fingerprint: has_bootstrap_fp,
        })
    }

    pub fn sender(&self) -> ViewerSender {
        self.sender.clone()
    }

    pub async fn send_msg(&self, msg: &TerminalMessage) -> Result<(), String> {
        self.sender.send_msg(msg).await
    }

    pub async fn send_raw_input(&self, sid: &str, bytes: &[u8]) -> Result<(), String> {
        self.sender.send_raw_input(sid, bytes).await
    }

    pub async fn recv_event(&mut self) -> Result<Option<ViewerEvent>, String> {
        self.receiver.recv_event().await
    }

    /// Perform one JSON RPC call on `@device` (`TypeListSessions` → `TypeListSessionsReply`).
    pub async fn catalog_request(
        &mut self,
        payload: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let req_id = omt_common::crypto::random_hex(12);
        self.send_msg(&TerminalMessage {
            msg_type: "list_sessions".into(),
            session_id: DEVICE_CONTROL_SID.into(),
            req_id: req_id.clone(),
            data: payload.to_string(),
            ..Default::default()
        })
        .await?;

        let deadline = tokio::time::Instant::now() + timeout;
        let mut stashed = VecDeque::new();
        let res = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break Err("timed out waiting for device catalog response".to_string());
            }
            let raw = match tokio::time::timeout(remaining, self.receiver.next_raw_frame()).await {
                Ok(Ok(Some(f))) => f,
                Ok(Ok(None)) => break Err("remote device closed connection".to_string()),
                Ok(Err(e)) => break Err(e),
                Err(_) => break Err("timed out waiting for device catalog response".to_string()),
            };
            let Ok((hdr, _, _)) = decode_frame(&raw) else {
                continue;
            };
            if hdr.r#type == MsgType::TypeListSessionsReply as i32
                && hdr.sid == DEVICE_CONTROL_SID
                && hdr.req_id == req_id
            {
                let ev = self.receiver.decode_decrypted_frame(&raw)?;
                if let ViewerEvent::ListSessionsReply { data, .. } = ev {
                    let v: serde_json::Value = serde_json::from_str(&data)
                        .map_err(|e| format!("invalid catalog JSON reply: {e}"))?;
                    break Ok(v);
                }
            } else {
                stashed.push_back(raw);
            }
        };
        while let Some(f) = stashed.pop_back() {
            self.receiver.pending.push_front(f);
        }
        res
    }

    /// Authenticate a session `sid` and create a remote PTY via `TypeCreate`,
    /// waiting for the matching `TypeCreateAck`.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_session(
        &mut self,
        sid: &str,
        client_identity: &PrivateKey,
        trust: &DeviceTrust,
        cmd: &str,
        args: &[String],
        cwd: &str,
        name: &str,
        cols: u16,
        rows: u16,
        timeout: Duration,
    ) -> Result<bool, String> {
        self.authenticate_sid(sid, client_identity, &AuthMode::AuthorizedKeys, trust)
            .await
            .map_err(|e| e.to_string())?;

        let mut nonce = [0u8; 32];
        OsRng.fill_bytes(&mut nonce);
        let args_json = if args.is_empty() {
            String::new()
        } else {
            serde_json::to_string(args).unwrap_or_default()
        };

        self.send_msg(&TerminalMessage {
            msg_type: "create".into(),
            session_id: sid.to_string(),
            cmd: cmd.to_string(),
            args: args_json,
            cwd: cwd.to_string(),
            name: name.to_string(),
            cols: i32::from(cols),
            rows: i32::from(rows),
            data: base64::engine::general_purpose::STANDARD.encode(nonce),
            ..Default::default()
        })
        .await?;

        let deadline = tokio::time::Instant::now() + timeout;
        let mut stashed = VecDeque::new();
        let res = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break Err("timed out waiting for remote session creation".to_string());
            }
            let raw = match tokio::time::timeout(remaining, self.receiver.next_raw_frame()).await {
                Ok(Ok(Some(f))) => f,
                Ok(Ok(None)) => break Err("remote device closed connection".to_string()),
                Ok(Err(e)) => break Err(e),
                Err(_) => break Err("timed out waiting for remote session creation".to_string()),
            };
            let Ok((hdr, _, _)) = decode_frame(&raw) else {
                continue;
            };
            if hdr.sid == sid
                && (hdr.r#type == MsgType::TypeCreateAck as i32
                    || hdr.r#type == MsgType::TypeError as i32)
            {
                let ev = self.receiver.decode_decrypted_frame(&raw)?;
                match ev {
                    ViewerEvent::CreateAck {
                        create_nonce,
                        spawned,
                        ..
                    } => {
                        if !create_nonce.is_empty() && create_nonce != nonce {
                            break Err(
                                "remote session create receipt nonce mismatch (session already existed)"
                                    .into(),
                            );
                        }
                        break Ok(spawned);
                    }
                    ViewerEvent::Error { data, status, .. } => {
                        let detail = if !data.is_empty() { data } else { status };
                        break Err(format!("remote create failed: {detail}"));
                    }
                    _ => {}
                }
            } else {
                stashed.push_back(raw);
            }
        };
        while let Some(f) = stashed.pop_back() {
            self.receiver.pending.push_front(f);
        }
        res
    }

    /// Authenticate `sid` and send an encrypted `TypeKill` with `purge_last_page`.
    pub async fn kill_session(
        &mut self,
        sid: &str,
        client_identity: &PrivateKey,
        trust: &DeviceTrust,
    ) -> Result<(), String> {
        self.authenticate_sid(sid, client_identity, &AuthMode::AuthorizedKeys, trust)
            .await
            .map_err(|e| e.to_string())?;
        self.send_msg(&TerminalMessage {
            msg_type: "kill".into(),
            session_id: sid.to_string(),
            status: "purge_last_page".into(),
            ..Default::default()
        })
        .await
    }

    pub fn into_split(self) -> (ViewerSender, ViewerReceiver) {
        (self.sender, self.receiver)
    }

    pub async fn close(&mut self) {
        self.sender.close().await;
    }

    async fn send_plain_frame(
        &mut self,
        sid: &str,
        msg_type: MsgType,
        status: &str,
        body: &[u8],
    ) -> Result<(), String> {
        let header = Header {
            sid: sid.to_string(),
            r#type: msg_type as i32,
            kv: 0,
            status: status.to_string(),
            ..Default::default()
        };
        let frame = encode_frame(&header, body);
        self.sender.send_raw_ws(frame).await
    }

    async fn wait_handshake_frame(
        &mut self,
        sid: &str,
        expected_type: MsgType,
        ecdh_pub_echo: &[u8],
    ) -> Result<(Header, Vec<u8>), ViewerAuthError> {
        let deadline = tokio::time::Instant::now() + DEFAULT_HANDSHAKE_TIMEOUT;
        let mut stashed = VecDeque::new();
        let res = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break Err(ViewerAuthError::Transport(
                    "timed out waiting for remote device auth response".into(),
                ));
            }
            let raw = match tokio::time::timeout(remaining, self.receiver.next_raw_frame()).await {
                Ok(Ok(Some(f))) => f,
                Ok(Ok(None)) => {
                    break Err(ViewerAuthError::Transport(
                        "remote device closed connection during handshake".into(),
                    ));
                }
                Ok(Err(e)) => break Err(ViewerAuthError::Transport(e)),
                Err(_) => {
                    break Err(ViewerAuthError::Transport(
                        "timed out waiting for remote device auth response".into(),
                    ));
                }
            };
            let Ok((hdr, _, body)) = decode_frame(&raw) else {
                continue;
            };
            if hdr.sid == sid && hdr.r#type == expected_type as i32 {
                if let Ok(auth_body) = AuthBody::decode(body)
                    && !auth_body.ecdh_pub_echo.is_empty()
                    && auth_body.ecdh_pub_echo != ecdh_pub_echo
                {
                    stashed.push_back(raw);
                    continue;
                }
                break Ok((hdr, body.to_vec()));
            }
            stashed.push_back(raw);
        };
        while let Some(f) = stashed.pop_back() {
            self.receiver.pending.push_front(f);
        }
        res
    }

    async fn wait_session_key_or_auth_error(
        &mut self,
        sid: &str,
        ecdh_pub_echo: &[u8],
        client_pub_raw: &[u8],
    ) -> Result<(Header, Vec<u8>), ViewerAuthError> {
        let deadline = tokio::time::Instant::now() + DEFAULT_HANDSHAKE_TIMEOUT;
        let mut stashed = VecDeque::new();
        let res = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break Err(ViewerAuthError::Transport(
                    "timed out waiting for session key".into(),
                ));
            }
            let raw = match tokio::time::timeout(remaining, self.receiver.next_raw_frame()).await {
                Ok(Ok(Some(f))) => f,
                Ok(Ok(None)) => {
                    break Err(ViewerAuthError::Transport(
                        "remote device closed connection before session key".into(),
                    ));
                }
                Ok(Err(e)) => break Err(ViewerAuthError::Transport(e)),
                Err(_) => {
                    break Err(ViewerAuthError::Transport(
                        "timed out waiting for session key".into(),
                    ));
                }
            };
            let Ok((hdr, _, body)) = decode_frame(&raw) else {
                continue;
            };
            if hdr.sid == sid && hdr.r#type == MsgType::TypeSessionKey as i32 {
                if let Ok(sk) = SessionKeyBody::decode(body)
                    && !sk.pubkey_fingerprint.is_empty()
                    && sk.pubkey_fingerprint != client_pub_raw
                {
                    stashed.push_back(raw);
                    continue;
                }
                break Ok((hdr, body.to_vec()));
            }
            if hdr.sid == sid
                && hdr.r#type == MsgType::TypeAuth as i32
                && hdr.status == "unauthorized"
            {
                if let Ok(auth_body) = AuthBody::decode(body)
                    && !auth_body.ecdh_pub_echo.is_empty()
                    && auth_body.ecdh_pub_echo != ecdh_pub_echo
                {
                    stashed.push_back(raw);
                    continue;
                }
                break Ok((hdr, body.to_vec()));
            }
            stashed.push_back(raw);
        };
        while let Some(f) = stashed.pop_back() {
            self.receiver.pending.push_front(f);
        }
        res
    }
}

impl ViewerSender {
    async fn send_raw_ws(&self, frame: Vec<u8>) -> Result<(), String> {
        let mut sink = self.sink.lock().await;
        sink.send(WsMessage::Binary(frame.into())).await
    }

    pub async fn send_msg(&self, msg: &TerminalMessage) -> Result<(), String> {
        let (header, body) = terminal_msg_to_parts(msg).map_err(|e| e.to_string())?;
        let frame = self.encrypt_parts(header, &body)?;
        self.send_raw_ws(frame).await
    }

    pub async fn send_raw_input(&self, sid: &str, bytes: &[u8]) -> Result<(), String> {
        let header = Header {
            sid: sid.to_string(),
            r#type: MsgType::TypeInput as i32,
            ..Default::default()
        };
        let frame = self.encrypt_parts(header, bytes)?;
        self.send_raw_ws(frame).await
    }

    pub async fn close(&self) {
        self.sink.lock().await.close().await;
    }

    fn encrypt_parts(&self, mut header: Header, body: &[u8]) -> Result<Vec<u8>, String> {
        let mut map = self.crypto.lock().unwrap();
        let entry = map
            .get_mut(&header.sid)
            .ok_or_else(|| format!("session '{}' is not authenticated", header.sid))?;
        let (comp, payload) = compress_body(body);
        let mut framed_plain = Vec::with_capacity(1 + payload.len());
        framed_plain.push(comp);
        framed_plain.extend_from_slice(&payload);

        header.kv = entry.kv;
        header.sender_id = entry.sender_id;
        header.seq = entry.send_seq;
        let hdr_bytes = header.encode_to_vec();
        let sealed = FrameCrypto::encrypt(
            &entry.key,
            entry.sender_id,
            &mut entry.send_seq,
            &hdr_bytes,
            &framed_plain,
        )
        .map_err(|e| e.to_string())?;
        Ok(encode_frame(&header, &sealed))
    }
}

impl ViewerReceiver {
    async fn next_raw_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(Some(frame));
        }
        loop {
            match self.stream.next().await {
                None => return Ok(None),
                Some(Err(e)) => return Err(e),
                Some(Ok(WsMessage::Binary(bytes))) => return Ok(Some(bytes.to_vec())),
                Some(Ok(WsMessage::Ping(payload))) => {
                    let _ = self.sink.lock().await.send(WsMessage::Pong(payload)).await;
                }
                Some(Ok(WsMessage::Pong(_))) => {}
                Some(Ok(WsMessage::Close(_))) => return Ok(None),
                Some(Ok(WsMessage::Text(_))) => {}
                Some(Ok(_)) => {}
            }
        }
    }

    pub async fn recv_event(&mut self) -> Result<Option<ViewerEvent>, String> {
        let Some(raw) = self.next_raw_frame().await? else {
            return Ok(None);
        };
        self.decode_decrypted_frame(&raw).map(Some)
    }

    fn decode_decrypted_frame(&self, raw: &[u8]) -> Result<ViewerEvent, String> {
        let (header, hdr_bytes, body) = decode_frame(raw).map_err(|e| e.to_string())?;
        let msg_type = MsgType::try_from(header.r#type)
            .map_err(|_| format!("unknown frame type {}", header.r#type))?;

        let plaintext = if header.kv > 0 {
            let key = {
                let map = self.crypto.lock().unwrap();
                map.get(&header.sid).map(|c| c.key)
            };
            let key = key.ok_or_else(|| {
                format!("received encrypted frame for unauthenticated sid '{}'", header.sid)
            })?;
            let decrypted = FrameCrypto::decrypt(&key, hdr_bytes, body)
                .map_err(|e| format!("decrypt failed for {}: {e}", header.sid))?;
            if decrypted.is_empty() {
                Vec::new()
            } else if matches!(decrypted[0], COMP_NONE | COMP_LZ4) {
                decompress_body(&decrypted).map_err(|e| e.to_string())?
            } else {
                return Err(format!("invalid compression tag {}", decrypted[0]));
            }
        } else {
            // Class A types must NEVER be accepted in plaintext.
            if omt_common::proto::is_class_a(msg_type) {
                return Err(format!("rejected unencrypted Class A frame {:?}", msg_type));
            }
            body.to_vec()
        };

        Ok(match msg_type {
            MsgType::TypeOutput => ViewerEvent::Output {
                sid: header.sid,
                status: header.status,
                data: plaintext,
            },
            MsgType::TypeViewerStatus => {
                let sb = StatusBody::decode(plaintext.as_slice()).unwrap_or_default();
                ViewerEvent::ViewerStatus {
                    sid: header.sid,
                    status: sb.status,
                    exit_code: sb.exit_code,
                }
            }
            MsgType::TypeStatus => ViewerEvent::ViewerStatus {
                sid: header.sid,
                status: header.status,
                exit_code: header.exit_code,
            },
            MsgType::TypeViewerSnapshotBegin | MsgType::TypeSnapshotBegin => {
                ViewerEvent::SnapshotBegin {
                    sid: header.sid,
                    data: String::from_utf8_lossy(&plaintext).into_owned(),
                }
            }
            MsgType::TypeResize => {
                let rb = ResizeBody::decode(plaintext.as_slice()).unwrap_or_default();
                ViewerEvent::Resize {
                    sid: header.sid,
                    cols: rb.cols,
                    rows: rb.rows,
                    sender_id: header.sender_id,
                }
            }
            MsgType::TypeCreateAck => {
                let ack = CreateAckBody::decode(plaintext.as_slice()).unwrap_or_default();
                ViewerEvent::CreateAck {
                    sid: header.sid,
                    create_nonce: ack.create_nonce,
                    spawned: ack.spawned,
                }
            }
            MsgType::TypeListSessionsReply => ViewerEvent::ListSessionsReply {
                sid: header.sid,
                req_id: header.req_id,
                data: String::from_utf8_lossy(&plaintext).into_owned(),
            },
            MsgType::TypeError => ViewerEvent::Error {
                sid: header.sid,
                req_id: header.req_id,
                status: header.status,
                data: String::from_utf8_lossy(&plaintext).into_owned(),
            },
            MsgType::TypeHeartbeat => ViewerEvent::Heartbeat { sid: header.sid },
            _ => ViewerEvent::Other {
                header,
                body: plaintext,
            },
        })
    }
}

fn unwrap_session_key(
    transport_key: &[u8; 32],
    aad: &[u8],
    wrapped: &[u8],
) -> Result<[u8; 32], String> {
    if wrapped.len() < 12 + 32 + 16 {
        return Err(format!("wrapped session key too short ({} bytes)", wrapped.len()));
    }
    let nonce: [u8; 12] = wrapped[..12].try_into().unwrap();
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, transport_key)
        .map_err(|e| format!("init transport key: {e}"))?;
    let opening = aead::LessSafeKey::new(unbound);
    let mut in_out = wrapped[12..].to_vec();
    let plain = opening
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            &mut in_out,
        )
        .map_err(|_| "failed to decrypt wrapped session key".to_string())?;
    plain
        .try_into()
        .map_err(|_| "unwrapped session key is not 32 bytes".to_string())
}

fn random_nonzero_u32() -> u32 {
    let mut b = [0u8; 4];
    loop {
        OsRng.fill_bytes(&mut b);
        let v = u32::from_be_bytes(b);
        if v != 0 {
            return v;
        }
    }
}

pub fn format_direct_ws_url(addr: &str) -> Result<String, String> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err("empty direct address".into());
    }
    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        let mut u = url::Url::parse(trimmed).map_err(|e| format!("invalid URL '{trimmed}': {e}"))?;
        if u.path().is_empty() || u.path() == "/" {
            u.set_path("/ws/device");
        }
        return Ok(u.to_string());
    }
    // Check if it's a valid SocketAddr or host:port (wrap bare IPv6 if needed).
    if trimmed.parse::<std::net::SocketAddr>().is_ok() {
        return Ok(format!("ws://{trimmed}/ws/device"));
    }
    let url = format!("ws://{trimmed}/ws/device");
    url::Url::parse(&url).map_err(|e| format!("invalid direct address '{trimmed}': {e}"))?;
    Ok(url)
}

async fn dial_single_direct(addr: String) -> Result<ViewerClient, String> {
    let ws_url = format_direct_ws_url(&addr)?;
    let (ws, _) = tokio::time::timeout(
        DIRECT_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(&ws_url),
    )
    .await
    .map_err(|_| format!("{addr}: connect timed out"))?
    .map_err(|e| format!("{addr}: {e}"))?;
    let (sink, stream) = ws.split();
    let sink = Arc::new(tokio::sync::Mutex::new(WsSink::Tcp(Box::new(sink))));
    let crypto: CryptoMap = Arc::new(Mutex::new(HashMap::new()));
    Ok(ViewerClient {
        via: ConnectedVia::Direct(addr),
        sender: ViewerSender {
            sink: sink.clone(),
            crypto: crypto.clone(),
        },
        receiver: ViewerReceiver {
            stream: WsStream::Tcp(Box::new(stream)),
            sink,
            crypto,
            pending: VecDeque::new(),
        },
        _derp_keepalive: None,
    })
}

async fn dial_direct_addresses(addresses: &[String]) -> Result<ViewerClient, String> {
    if addresses.is_empty() {
        return Err("no direct addresses configured".into());
    }
    if addresses.len() == 1 {
        return dial_single_direct(addresses[0].clone()).await;
    }
    // Race all candidate addresses concurrently, with a slight stagger so the
    // first (e.g. last known working address) wins on LAN without unnecessary
    // extra sockets.
    let mut set = tokio::task::JoinSet::new();
    for (idx, addr) in addresses.iter().cloned().enumerate() {
        set.spawn(async move {
            if idx > 0 {
                tokio::time::sleep(Duration::from_millis((idx as u64).min(4) * 120)).await;
            }
            dial_single_direct(addr).await
        });
    }
    let mut errors = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(client)) => {
                set.abort_all();
                return Ok(client);
            }
            Ok(Err(e)) => errors.push(e),
            Err(e) => errors.push(e.to_string()),
        }
    }
    Err(errors.join("; "))
}

async fn dial_derp(ts: &TailscaleEndpoint) -> Result<ViewerClient, String> {
    let tunnel = omt_p2p::derp::connect_derp_tunnel(ts).await?;
    let label = tunnel.path_rx.borrow().label().to_string();
    let keepalive = tunnel.path_rx;
    let ws = WebSocketStream::from_raw_socket(tunnel.stream, Role::Client, None).await;
    let (sink, stream) = ws.split();
    let sink = Arc::new(tokio::sync::Mutex::new(WsSink::Derp(Box::new(sink))));
    let crypto: CryptoMap = Arc::new(Mutex::new(HashMap::new()));
    Ok(ViewerClient {
        via: ConnectedVia::Derp(label),
        sender: ViewerSender {
            sink: sink.clone(),
            crypto: crypto.clone(),
        },
        receiver: ViewerReceiver {
            stream: WsStream::Derp(Box::new(stream)),
            sink,
            crypto,
            pending: VecDeque::new(),
        },
        _derp_keepalive: Some(keepalive),
    })
}

/// Format an OpenSSH `authorized_keys` line for a local `omtc` identity key.
pub fn format_openssh_pubkey(identity_key: &PrivateKey) -> Result<String, String> {
    let pubkey = identity::public_key(identity_key)?;
    let alg = match pubkey.algorithm() {
        IdentitySignatureAlgorithm::Ed25519 => "ssh-ed25519",
        IdentitySignatureAlgorithm::EcdsaP384Sha384 => "ecdsa-sha2-nistp384",
    };
    let blob = base64::engine::general_purpose::STANDARD.encode(pubkey.openssh_blob());
    Ok(format!("{alg} {blob}"))
}

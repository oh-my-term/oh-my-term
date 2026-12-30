// omtc-lib: client logic as library (Tauri v2 ready)

fn host_is_loopback(host: Option<url::Host<&str>>) -> bool {
    match host {
        Some(url::Host::Domain(name)) => {
            let name = name.to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Validate that a URL carrying registration, device, or WebSocket bearer
/// tokens is not cleartext except for local development loops.
pub fn validate_token_transport_url(server_url: &str, purpose: &str) -> Result<(), String> {
    let parsed =
        url::Url::parse(server_url).map_err(|e| format!("invalid omts URL for {purpose}: {e}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http"
            if host_is_loopback(parsed.host())
                || std::env::var_os("OMT_ALLOW_INSECURE_TRANSPORT").is_some() =>
        {
            Ok(())
        }
        "http" => Err(format!(
            "cleartext HTTP is not allowed for {purpose}; use https:// or localhost-only http://"
        )),
        other => Err(format!(
            "unsupported omts URL scheme for {purpose}: {other}; use https://"
        )),
    }
}

/// Validate that a discovered/node-pinned `candidate_base_url` stays strictly
/// on the same origin (exact scheme, host, port) as `configured_server_url` and
/// only adds an optional `/n<digits>` multi-node path suffix. Prevents sending
/// device or bearer credentials to a misconfigured/cross-origin or downgraded
/// cleartext URL.
pub fn validate_same_origin_node_base_url(
    configured_server_url: &str,
    candidate_base_url: &str,
    purpose: &str,
) -> Result<String, String> {
    validate_token_transport_url(configured_server_url, purpose)?;
    validate_token_transport_url(candidate_base_url, purpose)?;
    let base = url::Url::parse(configured_server_url)
        .map_err(|e| format!("invalid configured URL for {purpose}: {e}"))?;
    let cand = url::Url::parse(candidate_base_url)
        .map_err(|e| format!("invalid target URL for {purpose}: {e}"))?;
    if !cand.username().is_empty()
        || cand.password().is_some()
        || cand.query().is_some()
        || cand.fragment().is_some()
    {
        return Err(format!("invalid node URL components for {purpose}"));
    }
    let same_scheme = base.scheme() == cand.scheme();
    let same_host = base
        .host_str()
        .zip(cand.host_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    let same_port = base.port_or_known_default() == cand.port_or_known_default();
    if !same_scheme || !same_host || !same_port {
        return Err(format!(
            "refusing to send credentials for {purpose} to cross-origin or scheme-mismatched URL"
        ));
    }
    let base_path = base.path().trim_end_matches('/');
    let cand_path = cand.path().trim_end_matches('/');
    let path_ok = if cand_path == base_path {
        true
    } else if let Some(rest) = cand_path.strip_prefix(base_path) {
        rest.strip_prefix("/n")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    } else {
        false
    };
    if !path_ok {
        return Err(format!(
            "refusing to send credentials for {purpose} to unexpected node path"
        ));
    }
    Ok(cand.as_str().trim_end_matches('/').to_string())
}

/// True when reqwest would route requests through an env proxy: any of
/// `HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`, `ALL_PROXY`/
/// `all_proxy` is set and non-empty. `NO_PROXY` exemptions are not parsed —
/// a redundant direct retry is harmless. Windows registry / macOS system
/// proxies are NOT covered (reqwest's `system-proxy` feature is off in this
/// crate), so they need no fallback here.
pub(crate) fn env_proxy_present() -> bool {
    [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
}

/// Compose a WebSocket URL from an HTTP(S) `server_url` that MAY include a
/// path prefix (e.g. `https://host.example/omt-prod`) plus a WebSocket
/// route suffix (e.g. `client` or `terminal/<id>`).
///
/// Rules:
/// - `https://` → `wss://`, `http://` → `ws://`.
/// - Any trailing `/` on the prefix is stripped; the result is always
///   `<scheme>://<host>[:<port>]<prefix>/ws/<suffix>`.
/// - The suffix MUST NOT start with `/`; callers pass `"client"`, not
///   `"/client"`.
pub fn compute_ws_url_checked(server_url: &str, suffix: &str) -> Result<String, String> {
    validate_token_transport_url(server_url, "WebSocket")?;
    let parsed = url::Url::parse(server_url).expect("invalid server_url");
    let scheme = if parsed.scheme() == "https" {
        "wss"
    } else {
        "ws"
    };
    let host = parsed.host_str().expect("server_url has no host");
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = parsed.path().trim_end_matches('/'); // "/omt-prod" or ""
    Ok(format!("{scheme}://{host}{port}{path}/ws/{suffix}"))
}

pub fn compute_ws_url(server_url: &str, suffix: &str) -> String {
    compute_ws_url_checked(server_url, suffix).unwrap_or_else(|e| panic!("{e}"))
}

#[cfg(test)]
mod compute_ws_url_tests {
    use super::compute_ws_url;

    #[test]
    fn ws_url_with_path_prefix() {
        let got = compute_ws_url("https://host.example/omt-prod", "client");
        assert_eq!(got, "wss://host.example/omt-prod/ws/client");
    }

    #[test]
    fn ws_url_without_prefix() {
        let got = compute_ws_url("https://host.example", "client");
        assert_eq!(got, "wss://host.example/ws/client");
    }

    #[test]
    fn ws_url_http_loopback_allowed_for_local_tests() {
        let got = compute_ws_url("http://127.0.0.1:7443/omt", "terminal/abc-123");
        assert_eq!(got, "ws://127.0.0.1:7443/omt/ws/terminal/abc-123");
    }

    #[test]
    #[should_panic(expected = "cleartext HTTP is not allowed")]
    fn ws_url_http_public_host_rejected() {
        let _ = compute_ws_url("http://host.example/omt", "terminal/abc-123");
    }

    #[test]
    fn ws_url_preserves_port() {
        let got = compute_ws_url("https://host.example:7443/omt-prod", "client");
        assert_eq!(got, "wss://host.example:7443/omt-prod/ws/client");
    }

    #[test]
    fn ws_url_trims_trailing_slash_on_prefix() {
        let got = compute_ws_url("https://host.example/omt-prod/", "client");
        assert_eq!(got, "wss://host.example/omt-prod/ws/client");
    }
}

/// Parse the server-has-moved migration JSON body returned by the 30-day
/// 6443 stub (`deploy/nginx/stub-6443.conf`). The stub returns HTTP 410
/// with `Content-Type: application/json` and a body shaped like:
///
/// ```json
/// {"error":"moved","new_url":"https://host/omt-prod",
///  "message":"oh-my-term has moved. Run: omtc init --reset --server ..."}
/// ```
///
/// Returns `Some(message)` when `status == 410 Gone` AND the body parses
/// to the shape above. Callers surface the returned string verbatim to
/// the user. Returns `None` for any other status, parse failure, or
/// missing field — callers then fall back to their normal error path.
///
/// The function intentionally does not take a `reqwest::Response` so it
/// is trivially unit-testable and does not need a runtime.
pub fn parse_migration_hint(status: u16, body: &str) -> Option<String> {
    if status != 410 {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if v.get("error")?.as_str()? != "moved" {
        return None;
    }
    // Prefer the human-readable message; fall back to composing one from new_url.
    if let Some(msg) = v.get("message").and_then(|m| m.as_str())
        && !msg.is_empty()
    {
        return Some(msg.to_string());
    }
    let new_url = v.get("new_url").and_then(|u| u.as_str())?;
    Some(format!(
        "oh-my-term has moved. Run: omtc init --reset --server {new_url}"
    ))
}

/// #210 S3: the only frame types a viewer may push over its P2P data
/// channel — the session-scoped business commands. Everything else is
/// dropped by the source gate before dispatch: the omts-only control plane
/// (TYPE_STATUS lifecycle, TYPE_HANDOFF, TYPE_RECONNECT_HINT, p2p_state
/// revocation), the crypto handshake (TYPE_AUTH / TYPE_REKEY /
/// TYPE_SESSION_KEY), P2P signaling itself (TYPE_P2P_SIGNAL / ACK / STATE /
/// GRANT), and server-bound acks (signed-meta, rename, authorize-pubkey).
/// TYPE_VIEWER_P2P_ACK acknowledges data at the peer on this session.
/// TYPE_CREATE IS allowed (review r3 #12): it is namespaced by its own sid
/// and omta really sends it over the P2P channel — a starting session not
/// yet in the page's session list (`fetchSessions` still in flight) gets
/// its CREATE emitted after grant/negotiation can already have completed,
/// and dropping it killed PTY spawn for that session. The sid-match gate
/// still scopes it to the channel's own session.
fn p2p_inbound_type_allowed(t: omt_common::proto::MsgType) -> bool {
    use omt_common::proto::MsgType;
    matches!(
        t,
        MsgType::TypeInput
            | MsgType::TypeResize
            | MsgType::TypeRefresh
            | MsgType::TypeCreate
            | MsgType::TypeFileOp
            | MsgType::TypeKeyReq
            | MsgType::TypeKill
            | MsgType::TypeHeartbeat
            | MsgType::TypeViewerP2pAck
            | MsgType::TypeFilesCwd
            | MsgType::TypeTofuChallenge
            | MsgType::TypeClaimAck
            | MsgType::TypeFileUploadChunk
            | MsgType::TypeFileDownloadStart
            | MsgType::TypeFileTransferCancel
    )
}

/// Pure half of the #210 S3 source gate, so tests can pin it without a
/// live transport: the frame must decode, name the channel's own session
/// and viewer, be encrypted (kv>0), and carry an allowlisted business type.
pub(crate) fn p2p_inbound_gate_allows(bytes: &[u8], session_id: &str, viewer: u32) -> bool {
    match omt_common::proto::decode_frame(bytes) {
        Ok((header, _)) => {
            header.sid == session_id
                && header.sender_id == viewer
                && header.kv > 0
                && omt_common::proto::MsgType::try_from(header.r#type)
                    .map(p2p_inbound_type_allowed)
                    .unwrap_or(false)
        }
        Err(_) => false,
    }
}

/// Rate-limited (one line per 5 s process-wide) rejection log for the S3
/// source gate. Dropped frames carry no payload and never touch the recv
/// watermark — the log exists so a broken viewer build is diagnosable
/// without letting a hostile one flood the journal.
fn note_p2p_inbound_rejection(session_id: &str, viewer: u32, bytes: &[u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_WARN_MS: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST_WARN_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 5000 {
        return;
    }
    if LAST_WARN_MS
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let msg_type = omt_common::proto::decode_frame(bytes)
        .map(|(h, _)| h.r#type)
        .unwrap_or(-1);
    tracing::warn!(
        session_id,
        viewer,
        msg_type,
        "p2p inbound frame rejected by the source gate (#210 S3)"
    );
}

/// issue #16 W6-01: rate-limited (one line per 5 s process-wide) note for
/// an inbound ENCRYPTED frame that claims `sender_id == 0`. 0 is omtc's
/// own sender number and the nonce is `sender_id || seq` under the
/// session key, so such a frame shares its nonce space with omtc's
/// outbound stream on the same key — the AES-GCM reuse a relay could
/// force by zeroing the unsigned `sender_id` of an AUTH_REPLY. No peer is
/// ever allocated 0 (`AuthHandler::next_sender_id` counts from 1), so the
/// frame is dropped at frame entry, before the recv gate and the
/// admission decrypt: no bookkeeping, and no violation (a keyless relay
/// must not trip the breaker with frames it cannot authenticate).
fn note_reserved_sender_id_drop(session_id: &str, seq: u64, msg_type: i32) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_WARN_MS: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST_WARN_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 5000 {
        return;
    }
    if LAST_WARN_MS
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    tracing::warn!(
        session_id,
        seq,
        msg_type,
        "e2e: dropped encrypted frame claiming reserved sender_id 0 (#16 W6-01)"
    );
}

#[cfg(test)]
mod parse_migration_hint_tests {
    use super::parse_migration_hint;

    #[test]
    fn returns_message_on_410_with_full_body() {
        let body = r#"{"error":"moved","new_url":"https://example.com/omt-prod","message":"oh-my-term has moved. Run: omtc init --reset --server https://example.com/omt-prod"}"#;
        let got = parse_migration_hint(410, body).expect("should parse");
        assert!(got.contains("has moved"));
        assert!(got.contains("omt-prod"));
    }

    #[test]
    fn falls_back_to_new_url_when_message_missing() {
        let body = r#"{"error":"moved","new_url":"https://example.com/omt-prod"}"#;
        let got = parse_migration_hint(410, body).expect("should parse");
        assert!(got.contains("https://example.com/omt-prod"));
        assert!(got.contains("--reset"));
    }

    #[test]
    fn returns_none_for_non_410() {
        let body = r#"{"error":"moved","new_url":"https://x"}"#;
        assert!(parse_migration_hint(404, body).is_none());
        assert!(parse_migration_hint(200, body).is_none());
    }

    #[test]
    fn returns_none_for_non_json_body() {
        assert!(parse_migration_hint(410, "Gone").is_none());
        assert!(parse_migration_hint(410, "").is_none());
    }

    #[test]
    fn returns_none_for_wrong_error_value() {
        let body = r#"{"error":"other","new_url":"https://x"}"#;
        assert!(parse_migration_hint(410, body).is_none());
    }

    #[test]
    fn returns_none_when_new_url_missing_and_no_message() {
        let body = r#"{"error":"moved"}"#;
        assert!(parse_migration_hint(410, body).is_none());
    }
}

pub mod auth;
mod auth_v2;
pub mod authorize_pubkey;
pub mod bootstrap_commit;
pub mod bootstrap_trust;
pub mod create_registry;
pub mod device_rename;
pub mod e2e_crypto;
pub mod file_ops;
pub mod file_transfer;
pub mod holder;
pub mod ingress;
pub mod intent_nonce_cache;
pub mod last_page;
pub mod metainfo_upgrade;
pub mod p2p;
mod stun_discovery;
pub use stun_discovery::resolve as resolve_stun_txt;
#[cfg(test)]
mod p2p_tests;
pub mod pake;
pub mod passwd;
pub mod pty;
pub mod session_rename;
pub mod signed_meta;
pub mod snapshot_v2_emitter;
pub mod snapshot_v2_tracker;
pub mod ssh_keys;
pub mod trusted_users;
pub mod uds_client;
pub mod updater;
pub mod verify_manifest;
pub mod viewer_client;

// Convenience re-export so callers can `use omtc_lib::verify_manifest;`
// and the call site reads naturally (function + module share a name).
pub use self::verify_manifest::verify_manifest;

/// Certificate verification bypass for DANGER_ACCEPT_INVALID_CERTS.
mod danger {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    pub struct NoCertificateVerification(rustls::crypto::CryptoProvider);

    impl NoCertificateVerification {
        pub fn new(provider: rustls::crypto::CryptoProvider) -> Self {
            Self(provider)
        }
    }

    impl ServerCertVerifier for NoCertificateVerification {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }
}

pub mod config {
    use std::path::PathBuf;

    pub const DEFAULT_OUTPUT_FLUSH_MS: u64 = 5;
    pub const MIN_OUTPUT_FLUSH_MS: u64 = 1;
    pub const MAX_OUTPUT_FLUSH_MS: u64 = 1000;
    /// Viewer-echo suppression window: PTY output flushed within this long
    /// after a browser-driven resize/refresh is treated as attach redraw
    /// (status="echo") and never promotes activity. 0 disables suppression.
    pub const DEFAULT_ACTIVITY_ECHO_WINDOW_SECS: u64 = 5;
    pub const MIN_ACTIVITY_ECHO_WINDOW_SECS: u64 = 0;
    pub const MAX_ACTIVITY_ECHO_WINDOW_SECS: u64 = 60;
    /// How long a session stays "working" after its last real PTY output
    /// before omtc reports the idle transition. omts no longer imposes its
    /// own threshold on omtc builds that report activity themselves, so this
    /// value is authoritative. Applied after `omtc takeover` (config is read
    /// at transport start).
    pub const DEFAULT_ACTIVITY_IDLE_AFTER_SECS: u64 = 15;
    pub const MIN_ACTIVITY_IDLE_AFTER_SECS: u64 = 5;
    pub const MAX_ACTIVITY_IDLE_AFTER_SECS: u64 = 3600;
    /// Sanity ceiling (1 TiB) for `file_max_upload_size` /
    /// `file_max_download_size`. Larger configured values clamp down to this;
    /// 0 (unlimited) passes through untouched.
    pub const MAX_FILE_SIZE_LIMIT: u64 = 1024 * 1024 * 1024 * 1024;
    /// Device-side alive-PTY-session hard cap default (`max_alive_sessions`).
    /// Bounds the blast radius of a runaway create loop (compromised browser
    /// session, omta bug) from "hundreds of login shells drag the device
    /// down" to "the next create is refused". Generous: normal humans and
    /// normal automation never get near it. 0 (unlimited) passes through.
    pub const DEFAULT_MAX_ALIVE_SESSIONS: u64 = 64;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum SnapshotStyleMode {
        #[default]
        Visible,
        Full,
    }

    /// #622 P3: which proxy the WebSocket leg uses. `Follow` (the conf-file
    /// default / `None` in [`ClientConfig`]) keeps the 4.2.31 first-cut
    /// behavior of reading the `OMTC_WS_PROXY` env var; the other three
    /// mirror the omtn WebView leg's omt-common `ProxyMode` naming so the
    /// two surfaces read the same way (`system` = curl-style env family
    /// via the shared `system_proxy_for`, not the OS settings omtn reads).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WsProxyMode {
        Follow,
        None,
        System,
        Custom,
    }

    impl WsProxyMode {
        pub fn parse(raw: &str) -> Option<Self> {
            match raw.trim() {
                "follow" => Some(Self::Follow),
                "none" => Some(Self::None),
                "system" => Some(Self::System),
                "custom" => Some(Self::Custom),
                _ => None,
            }
        }

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Follow => "follow",
                Self::None => "none",
                Self::System => "system",
                Self::Custom => "custom",
            }
        }
    }

    /// Loose bool for conf-file / env values: `true`/`1`/`yes` → Some(true),
    /// `false`/`0`/`no` → Some(false), anything else (incl. empty) → None.
    fn parse_bool(raw: &str) -> Option<bool> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        }
    }

    impl SnapshotStyleMode {
        pub fn parse(raw: &str) -> Option<Self> {
            match raw.trim() {
                "visible" => Some(Self::Visible),
                "full" => Some(Self::Full),
                _ => None,
            }
        }

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Visible => "visible",
                Self::Full => "full",
            }
        }
    }

    /// Persisted operating mode for `omtc start`, `omtc takeover`, and `omtc mode`.
    ///
    /// - `Omts`: connected to a registered `omts` server (legacy `/ws/client` or
    ///   `--device-relay` when `device-catalog-owner` matches `device_id`).
    /// - `Direct`: standalone local/LAN listener (`--direct`, no `omts` registration).
    /// - `Tailscale`: native Tailscale mesh / DERP / IP-DERP listener (`omtc mode tailscale`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RunMode {
        Omts,
        Direct,
        Tailscale,
        /// Legacy `run_mode=network` loaded from pre-v5.2.0 `client.conf`.
        /// Allowed to load so `omtc mode tailscale|direct|omts` can migrate
        /// in-place while preserving identity/settings; rejected by `start`.
        RetiredNetwork,
    }

    impl RunMode {
        pub fn parse(s: &str) -> Option<Self> {
            match s.trim().to_ascii_lowercase().as_str() {
                "omts" | "server" => Some(Self::Omts),
                "direct" | "local" => Some(Self::Direct),
                "tailscale" | "ts" => Some(Self::Tailscale),
                "network" | "mesh" => Some(Self::RetiredNetwork),
                _ => None,
            }
        }

        pub fn as_str(&self) -> &'static str {
            match self {
                Self::Omts => "omts",
                Self::Direct => "direct",
                Self::Tailscale => "tailscale",
                Self::RetiredNetwork => "network",
            }
        }
    }

    /// Client configuration loaded from ~/.omt/client.conf or environment variables.
    ///
    /// `release_pubkey_b64` is the Ed25519 pubkey (standard-base64, 44 chars) used to
    /// verify release-manifest signatures during `omtc upgrade`. It is recorded OOB at
    /// `omtc init` time (from the release host's `install.sh`) and is NOT baked into
    /// the binary. See `docs/deploy/release-ceremony.md`.
    #[derive(Debug, Clone, Default)]
    pub struct ClientConfig {
        pub device_id: String,
        pub device_token: String,
        /// The omts this device CONNECTS to — its registration identity, set
        /// by `omtc register` and deliberately NOT an upgrade setting: the
        /// upgrade source is [`Self::release_host`], a fully independent
        /// key. The only coupling is the legacy server-channel fallback
        /// (release_host unset → upgrades read this host's `/dist` tree —
        /// the self-hosted "the deployment IS the channel" shape). Never
        /// hand-edit this to steer upgrades: it decides where the transport
        /// connects (2026-09-21: pointing it at a release channel dropped a
        /// device into a 404 loop). `omtc upgrade` names which source it
        /// picked on every metainfo-path outcome (new build, up-to-date,
        /// ahead, failure).
        pub server_url_cache: String,
        pub release_pubkey_b64: Option<String>,
        pub output_flush_ms: Option<u64>,
        pub activity_echo_window_secs: Option<u64>,
        pub activity_idle_after_secs: Option<u64>,
        pub snapshot_style_mode: Option<SnapshotStyleMode>,
        /// File-transfer size caps in bytes (client.conf `file_max_upload_size`
        /// / `file_max_download_size`, env `SC_FILE_MAX_UPLOAD_SIZE` /
        /// `SC_FILE_MAX_DOWNLOAD_SIZE`). None or 0 = unlimited.
        pub file_max_upload_size: Option<u64>,
        pub file_max_download_size: Option<u64>,
        /// Device-side alive-PTY-session hard cap (client.conf
        /// `max_alive_sessions`, env `SC_MAX_ALIVE_SESSIONS`). The holder
        /// refuses to spawn beyond this many concurrent PTYs and the relay
        /// forward path rejects the create before it reaches the holder.
        /// None = [`DEFAULT_MAX_ALIVE_SESSIONS`]; 0 = unlimited.
        pub max_alive_sessions: Option<u64>,
        /// P2P data-plane opt-out (#208 §5): `p2p_enabled = false` makes this
        /// device refuse P2P negotiation outright — every viewer SIGNAL gets
        /// an immediate empty-blob refusal so the viewer falls back to the
        /// relay at once instead of punching into a black hole. None = on.
        pub p2p_enabled: Option<bool>,
        /// Optional DNS name whose TXT record overrides the STUN hint for omtc.
        pub stun_domain: Option<String>,
        /// Upgrade-channel base URL (gitea#14). Empty/None = no release
        /// channel recorded: `omtc upgrade` keeps the legacy server channel
        /// (`server_url_cache`, `/dist` layout) — that is every install that
        /// predates the channel key, so they never move on their own. When
        /// set, it is a FLAT asset directory (GitHub
        /// `releases/latest/download` or a mirror of it) and wins over
        /// `server_url_cache` for BOTH upgrade paths (metainfo and
        /// `--from-manifest`), matching its documented meaning. Written by
        /// the installer (`omtc init/register --release-host`, the host it
        /// rendered from) or by hand; `SC_RELEASE_HOST` overrides for one
        /// process. The official GitHub channel publishes artifacts signed
        /// with the official prod key, which is the same key the official
        /// installer pins — test rigs that need faster iteration point this
        /// at a local omtd and overwrite `release_pubkey_b64` with their dev
        /// key instead. Every artifact is still verified against the pinned
        /// `release_pubkey_b64`, so a wrong channel fails, never installs.
        pub release_host: Option<String>,
        /// SSH fingerprint of the identity key the transport used on its last
        /// run. Purely diagnostic: the transport logs a warning when this
        /// differs from the current identity, because a changed key means every
        /// browser's TOFU pin will demand re-verification. `omtc register`
        /// deliberately resets it (re-enrollment is a new identity baseline).
        pub identity_fp: Option<String>,
        /// #622 P3: WS-leg proxy mode (`ws_proxy_mode`, written by
        /// `omtc proxy`). None = follow — the `OMTC_WS_PROXY` env var decides
        /// (4.2.31 first-cut behavior, so pre-P3 installs migrate untouched).
        pub ws_proxy_mode: Option<WsProxyMode>,
        /// #622 P3: proxy URL for `ws_proxy_mode=custom` (`ws_proxy_url`,
        /// written by `omtc proxy custom <url>`). Ignored in every other
        /// mode; parsed at connect time with the first-cut failure contract
        /// (redact + explicit error, never a silent direct connection).
        pub ws_proxy_url: Option<String>,
        /// Session last-page cache (feature train 2026-10): the holder
        /// persists a truncation-bounded ANSI snapshot of every session's
        /// final rendered page under ~/.omt/session-cache/ so any viewer
        /// can load it after the session closed/lost. `last_page_enabled`
        /// gates the whole feature (no writes, no serving when false);
        /// the rest tune the dirty-flush policy. None = documented
        /// defaults (see `last_page` module consts).
        pub last_page_enabled: Option<bool>,
        pub last_page_debounce_secs: Option<u64>,
        pub last_page_max_staleness_secs: Option<u64>,
        pub last_page_ttl_days: Option<u64>,
        pub last_page_max_bytes: Option<u64>,
        /// Persisted operating mode (`omts` | `direct` | `network`), written by
        /// `omtc mode` / `omtc register`. None preserves legacy behavior.
        pub run_mode: Option<RunMode>,
        /// Whether to ALSO run the local direct TCP listener alongside `omts`
        /// (device-relay) or `network` mode. Always active in `RunMode::Direct`.
        pub direct_enabled: bool,
        /// Optional fixed listen address for direct TCP listening (e.g. `[::]:4222`).
        /// None uses the default dual-stack `[::]:4222` with auto-bump up to 4242.
        pub direct_listen: Option<String>,
        /// Optional custom `authorized_keys` absolute path for `direct` mode.
        pub direct_authorized_keys: Option<String>,
        /// Optional JSON-encoded list of Tailscale DERP / IP-DERP servers
        /// (`Vec<omt_common::models::DerpServerSpec>`). Can run standalone in
        /// `RunMode::Tailscale` or alongside `direct` / `network` / `omts` device-relay.
        pub tailscale_derp_servers: Option<String>,
        /// Optional shared secret for `omts --derp-policy=token` DERP servers
        /// (persisted inside 0600 `client.conf`, overridable by `OMT_DERP_TOKEN`).
        pub tailscale_derp_token: Option<String>,
    }

    impl ClientConfig {
        /// Returns the default config file path: ~/.omt/client.conf
        pub fn default_config_path() -> PathBuf {
            Self::state_dir_from(
                std::env::var("HOME").ok().as_deref(),
                std::env::var("USERPROFILE").ok().as_deref(),
            )
            .join("client.conf")
        }

        /// The directory `client.conf` lives in — `$HOME/.omt` (`USERPROFILE`
        /// when `HOME` is unset) — which is also where the pty-holder keeps
        /// its pid record and socket (`crate::holder::holder_pid_path`).
        /// `OMT_DIR` is deliberately not consulted: it relocates the
        /// launcher's binaries and files, never the holder's. Exposed so the
        /// directory of ANOTHER process can be resolved from that process's
        /// environment by exactly this rule (issue #16, codex round 3).
        pub fn state_dir_from(home: Option<&str>, userprofile: Option<&str>) -> PathBuf {
            PathBuf::from(home.or(userprofile).unwrap_or("")).join(".omt")
        }

        /// Load config from a key=value file, ignoring unknown keys and comment lines.
        /// Load for a READ-MODIFY-WRITE cycle (4.2.32 audit F-2 slow
        /// batch): a MISSING file means "fresh install" and initializes to
        /// defaults; an EXISTING file that cannot be read is an ERROR —
        /// `unwrap_or_default()` on it would persist a blank config over
        /// the recorded identity and release pin.
        ///
        /// `symlink_metadata` (not `metadata`) decides existence: a DANGLING
        /// symlink at the config path is an existing entry whose target
        /// cannot be read, not "absent" — treating it as absent let the
        /// following save's atomic rename REPLACE the symlink with a
        /// defaults-derived regular file (codex P2). A symlink to a readable
        /// target loads through it (save then replaces the link —
        /// pre-existing behavior, kept).
        pub fn load_or_absent(path: &std::path::Path) -> Result<Self, String> {
            match std::fs::symlink_metadata(path) {
                Ok(_) => Self::load(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                Err(e) => Err(format!("reading config: {}", e)),
            }
        }

        pub fn load(path: &std::path::Path) -> Result<Self, String> {
            let data =
                std::fs::read_to_string(path).map_err(|e| format!("reading config: {}", e))?;
            let mut cfg = ClientConfig::default();
            for line in data.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, val)) = line.split_once('=') {
                    let key = key.trim();
                    let val = val.trim();
                    match key {
                        "device_id" => cfg.device_id = val.to_string(),
                        "device_token" => cfg.device_token = val.to_string(),
                        "server_url_cache" => cfg.server_url_cache = val.to_string(),
                        "release_pubkey_b64" => {
                            let v = val.to_string();
                            cfg.release_pubkey_b64 = if v.is_empty() { None } else { Some(v) };
                        }
                        "output_flush_ms" => {
                            cfg.output_flush_ms = val.parse::<u64>().ok();
                        }
                        "activity_echo_window_secs" => {
                            cfg.activity_echo_window_secs = val.parse::<u64>().ok();
                        }
                        "activity_idle_after_secs" => {
                            cfg.activity_idle_after_secs = val.parse::<u64>().ok();
                        }
                        "snapshot_style_mode" => {
                            cfg.snapshot_style_mode = SnapshotStyleMode::parse(val);
                        }
                        "file_max_upload_size" => {
                            cfg.file_max_upload_size = val.parse::<u64>().ok();
                        }
                        "file_max_download_size" => {
                            cfg.file_max_download_size = val.parse::<u64>().ok();
                        }
                        "max_alive_sessions" => {
                            cfg.max_alive_sessions = val.parse::<u64>().ok();
                        }
                        "p2p_enabled" => {
                            cfg.p2p_enabled = parse_bool(val);
                        }
                        "stun_domain" => {
                            cfg.stun_domain = (!val.is_empty()).then(|| val.to_owned());
                        }
                        "release_host" => {
                            let v = val.to_string();
                            cfg.release_host = if v.is_empty() { None } else { Some(v) };
                        }
                        "identity_fp" => {
                            let v = val.to_string();
                            cfg.identity_fp = if v.is_empty() { None } else { Some(v) };
                        }
                        "ws_proxy_mode" => {
                            cfg.ws_proxy_mode = WsProxyMode::parse(val);
                        }
                        "ws_proxy_url" => {
                            let v = val.to_string();
                            cfg.ws_proxy_url = if v.is_empty() { None } else { Some(v) };
                        }
                        "last_page_enabled" => {
                            cfg.last_page_enabled = parse_bool(val);
                        }
                        "last_page_debounce_secs" => {
                            cfg.last_page_debounce_secs = val.parse::<u64>().ok();
                        }
                        "last_page_max_staleness_secs" => {
                            cfg.last_page_max_staleness_secs = val.parse::<u64>().ok();
                        }
                        "last_page_ttl_days" => {
                            cfg.last_page_ttl_days = val.parse::<u64>().ok();
                        }
                        "last_page_max_bytes" => {
                            cfg.last_page_max_bytes = val.parse::<u64>().ok();
                        }
                        "run_mode" => {
                            cfg.run_mode = RunMode::parse(val);
                        }
                        "direct_enabled" => {
                            cfg.direct_enabled = parse_bool(val).unwrap_or(false);
                        }
                        "direct_listen" => {
                            cfg.direct_listen = (!val.is_empty()).then(|| val.to_owned());
                        }
                        "direct_authorized_keys" => {
                            cfg.direct_authorized_keys = (!val.is_empty()).then(|| val.to_owned());
                        }
                        "network_server"
                        | "network_name"
                        | "network_token"
                        | "network_device_name" => {}
                        "tailscale_derp_servers" => {
                            cfg.tailscale_derp_servers = (!val.is_empty()).then(|| val.to_owned());
                        }
                        "tailscale_derp_token" => {
                            cfg.tailscale_derp_token = (!val.is_empty()).then(|| val.to_owned());
                        }
                        _ => {}
                    }
                }
            }
            Ok(cfg)
        }

        /// Load config from environment variables (SC_SERVER_URL, SC_DEVICE_ID, SC_DEVICE_TOKEN).
        /// Returns None if SC_SERVER_URL is not set or empty.
        pub fn load_from_env() -> Option<Self> {
            let server_url = std::env::var("SC_SERVER_URL").ok()?;
            if server_url.is_empty() {
                return None;
            }
            Some(ClientConfig {
                device_id: std::env::var("SC_DEVICE_ID").unwrap_or_default(),
                device_token: std::env::var("SC_DEVICE_TOKEN").unwrap_or_default(),
                server_url_cache: server_url,
                release_pubkey_b64: std::env::var("SC_RELEASE_PUBKEY_B64")
                    .ok()
                    .filter(|s| !s.is_empty()),
                output_flush_ms: std::env::var("SC_OUTPUT_FLUSH_MS")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                activity_echo_window_secs: None,
                activity_idle_after_secs: None,
                last_page_enabled: None,
                last_page_debounce_secs: None,
                last_page_max_staleness_secs: None,
                last_page_ttl_days: None,
                last_page_max_bytes: None,
                snapshot_style_mode: std::env::var("SC_SNAPSHOT_STYLE_MODE")
                    .ok()
                    .and_then(|s| SnapshotStyleMode::parse(&s)),
                file_max_upload_size: std::env::var("SC_FILE_MAX_UPLOAD_SIZE")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                file_max_download_size: std::env::var("SC_FILE_MAX_DOWNLOAD_SIZE")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                max_alive_sessions: std::env::var("SC_MAX_ALIVE_SESSIONS")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                stun_domain: std::env::var("OMTC_STUN_DOMAIN").ok().filter(|s| !s.trim().is_empty()),
                p2p_enabled: std::env::var("SC_P2P_ENABLED")
                    .ok()
                    .and_then(|s| parse_bool(&s)),
                // Upgrade-channel override (gitea#14). Unlike SC_SERVER_URL —
                // which names the omts host the *server* channel uses — this
                // selects the release channel. Trimmed so a whitespace-only
                // value stays "unset" instead of erasing a recorded channel.
                release_host: std::env::var("SC_RELEASE_HOST")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                identity_fp: None,
                ws_proxy_mode: std::env::var("SC_WS_PROXY_MODE")
                    .ok()
                    .and_then(|s| WsProxyMode::parse(&s)),
                ws_proxy_url: std::env::var("SC_WS_PROXY_URL")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                run_mode: None,
                direct_enabled: false,
                direct_listen: None,
                direct_authorized_keys: None,
                tailscale_derp_servers: None,
                tailscale_derp_token: std::env::var("OMT_DERP_TOKEN")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            })
        }

        pub fn clamp_output_flush_ms(ms: u64) -> u64 {
            ms.clamp(MIN_OUTPUT_FLUSH_MS, MAX_OUTPUT_FLUSH_MS)
        }

        pub fn effective_output_flush_ms(&self) -> u64 {
            self.output_flush_ms
                .map(Self::clamp_output_flush_ms)
                .unwrap_or(DEFAULT_OUTPUT_FLUSH_MS)
        }

        pub fn effective_activity_echo_window_secs(&self) -> u64 {
            self.activity_echo_window_secs
                .map(|s| s.clamp(MIN_ACTIVITY_ECHO_WINDOW_SECS, MAX_ACTIVITY_ECHO_WINDOW_SECS))
                .unwrap_or(DEFAULT_ACTIVITY_ECHO_WINDOW_SECS)
        }

        pub fn effective_activity_idle_after_secs(&self) -> u64 {
            self.activity_idle_after_secs
                .map(|s| s.clamp(MIN_ACTIVITY_IDLE_AFTER_SECS, MAX_ACTIVITY_IDLE_AFTER_SECS))
                .unwrap_or(DEFAULT_ACTIVITY_IDLE_AFTER_SECS)
        }

        pub fn effective_snapshot_style_mode(&self) -> SnapshotStyleMode {
            self.snapshot_style_mode.unwrap_or_default()
        }

        /// Last-page cache policy with the documented defaults filled in
        /// (see the `last_page` module for what each knob means). A
        /// zero/nonpositive debounce or staleness clamps to 1s — the
        /// flush worker would otherwise spin on a degenerate value.
        pub fn effective_last_page_policy(&self) -> crate::last_page::LastPagePolicy {
            let d = self
                .last_page_debounce_secs
                .unwrap_or(crate::last_page::DEFAULT_DEBOUNCE_SECS)
                .max(1);
            let s = self
                .last_page_max_staleness_secs
                .unwrap_or(crate::last_page::DEFAULT_MAX_STALENESS_SECS)
                .max(1);
            let ttl_days = self
                .last_page_ttl_days
                .unwrap_or(crate::last_page::DEFAULT_TTL_DAYS)
                .max(1);
            crate::last_page::LastPagePolicy {
                enabled: self
                    .last_page_enabled
                    .unwrap_or(crate::last_page::DEFAULT_ENABLED),
                debounce: std::time::Duration::from_secs(d),
                max_staleness: std::time::Duration::from_secs(s),
                ttl: std::time::Duration::from_secs(ttl_days * 24 * 3600),
                max_bytes: self
                    .last_page_max_bytes
                    .unwrap_or(crate::last_page::DEFAULT_MAX_BYTES as u64)
                    .clamp(1024, crate::last_page::MAX_FILE_BYTES)
                    as usize,
            }
        }

        /// File-transfer size caps in bytes. 0 = unlimited; values above
        /// `MAX_FILE_SIZE_LIMIT` clamp down to it.
        pub fn effective_file_max_upload_size(&self) -> u64 {
            self.file_max_upload_size
                .unwrap_or(0)
                .min(MAX_FILE_SIZE_LIMIT)
        }

        pub fn effective_file_max_download_size(&self) -> u64 {
            self.file_max_download_size
                .unwrap_or(0)
                .min(MAX_FILE_SIZE_LIMIT)
        }

        /// Alive-PTY-session hard cap. 0 = unlimited.
        pub fn effective_max_alive_sessions(&self) -> u64 {
            self.max_alive_sessions
                .unwrap_or(DEFAULT_MAX_ALIVE_SESSIONS)
        }

        /// P2P opt-out: true unless `p2p_enabled` is explicitly false-y.
        pub fn p2p_disabled(&self) -> bool {
            self.p2p_enabled == Some(false)
        }

        /// Decode `release_pubkey_b64` to a 32-byte Ed25519 pubkey. Returns:
        /// - `Ok(None)` when the field is unset (callers must fail closed)
        /// - `Ok(Some([u8; 32]))` when the field is valid base64 of exactly 32 bytes
        /// - `Err(String)` when the field is present but malformed (length/base64)
        pub fn decoded_release_pubkey(&self) -> Result<Option<[u8; 32]>, String> {
            let Some(s) = self.release_pubkey_b64.as_ref() else {
                return Ok(None);
            };
            use base64::{Engine, engine::general_purpose::STANDARD};
            let bytes = STANDARD
                .decode(s.as_bytes())
                .map_err(|e| format!("release_pubkey_b64 not valid base64: {}", e))?;
            if bytes.len() != 32 {
                return Err(format!(
                    "release_pubkey_b64 must decode to 32 bytes, got {}",
                    bytes.len()
                ));
            }
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            Ok(Some(out))
        }

        /// Parse and validate `tailscale_derp_servers` JSON array from `client.conf`.
        pub fn effective_tailscale_derp_token(&self) -> Option<String> {
            if let Ok(v) = std::env::var("OMT_DERP_TOKEN") {
                let t = v.trim();
                if !t.is_empty() && !t.contains('\r') && !t.contains('\n') {
                    return Some(t.to_string());
                }
            }
            if let Some(t) = self
                .tailscale_derp_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(t.to_string());
            }
            let tok_path = Self::default_config_path().with_file_name("derp.token");
            std::fs::read_to_string(tok_path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.contains('\r') && !s.contains('\n'))
        }

        pub fn tailscale_derp_explicitly_disabled(&self) -> bool {
            if std::env::var("OMT_DISABLE_DEFAULT_DERP")
                .ok()
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false)
            {
                return true;
            }
            self.tailscale_derp_servers
                .as_deref()
                .map(str::trim)
                .is_some_and(|v| v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none"))
        }

        pub fn parsed_tailscale_derp_servers(
            &self,
        ) -> Result<Vec<omt_common::models::DerpServerSpec>, String> {
            let Some(raw) = self
                .tailscale_derp_servers
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(Vec::new());
            };
            if raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("none") {
                return Ok(Vec::new());
            }
            let specs: Vec<omt_common::models::DerpServerSpec> = serde_json::from_str(raw)
                .map_err(|e| format!("invalid tailscale_derp_servers in client.conf: {e}"))?;
            omt_common::models::validate_derp_server_list(&specs)?;
            Ok(specs)
        }

        /// Reject control characters in a value destined for the key=value
        /// config file. The writer interpolates raw (no quoting/escaping),
        /// so a `\n` smuggled into any field would synthesize arbitrary
        /// config lines — e.g. a server-controlled `release_pubkey_b64`
        /// replacing the update trust anchor. Fail closed at the boundary.
        fn check_conf_value(field: &str, value: &str) -> Result<(), String> {
            if value.chars().any(|c| c.is_control()) {
                return Err(format!(
                    "config field {field} contains a control character — refusing to write the config"
                ));
            }
            Ok(())
        }

        /// Save config to a key=value file, creating parent directories as needed.
        /// On Unix, sets file permissions to 0600.
        pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
            Self::check_conf_value("device_id", &self.device_id)?;
            Self::check_conf_value("device_token", &self.device_token)?;
            Self::check_conf_value("server_url_cache", &self.server_url_cache)?;
            if let Some(pk) = self.release_pubkey_b64.as_ref() {
                Self::check_conf_value("release_pubkey_b64", pk)?;
            }
            if let Some(host) = self.release_host.as_ref() {
                Self::check_conf_value("release_host", host)?;
            }
            if let Some(fp) = self.identity_fp.as_ref() {
                Self::check_conf_value("identity_fp", fp)?;
            }
            if let Some(url) = self.ws_proxy_url.as_ref() {
                Self::check_conf_value("ws_proxy_url", url)?;
            }
            if let Some(v) = self.direct_listen.as_ref() {
                Self::check_conf_value("direct_listen", v)?;
            }
            if let Some(v) = self.direct_authorized_keys.as_ref() {
                Self::check_conf_value("direct_authorized_keys", v)?;
            }
            if let Some(v) = self.tailscale_derp_servers.as_ref() {
                Self::check_conf_value("tailscale_derp_servers", v)?;
            }
            if let Some(v) = self.tailscale_derp_token.as_ref() {
                Self::check_conf_value("tailscale_derp_token", v)?;
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("creating config dir: {}", e))?;
            }
            let mut content = format!(
                "device_id={}\ndevice_token={}\nserver_url_cache={}\n",
                self.device_id, self.device_token, self.server_url_cache
            );
            if let Some(pk) = self.release_pubkey_b64.as_ref() {
                content.push_str(&format!("release_pubkey_b64={}\n", pk));
            }
            if let Some(ms) = self.output_flush_ms {
                content.push_str(&format!("output_flush_ms={}\n", ms));
            }
            if let Some(secs) = self.activity_echo_window_secs {
                content.push_str(&format!("activity_echo_window_secs={}\n", secs));
            }
            if let Some(secs) = self.activity_idle_after_secs {
                content.push_str(&format!("activity_idle_after_secs={}\n", secs));
            }
            if let Some(mode) = self.snapshot_style_mode {
                content.push_str(&format!("snapshot_style_mode={}\n", mode.as_str()));
            }
            if let Some(v) = self.file_max_upload_size {
                content.push_str(&format!("file_max_upload_size={}\n", v));
            }
            if let Some(v) = self.file_max_download_size {
                content.push_str(&format!("file_max_download_size={}\n", v));
            }
            if let Some(v) = self.max_alive_sessions {
                content.push_str(&format!("max_alive_sessions={}\n", v));
            }
            if let Some(domain) = &self.stun_domain {
                content.push_str(&format!("stun_domain={domain}\n"));
            }
            if let Some(on) = self.p2p_enabled {
                content.push_str(&format!(
                    "p2p_enabled={}\n",
                    if on { "true" } else { "false" }
                ));
            }
            if let Some(host) = self.release_host.as_ref() {
                content.push_str(&format!("release_host={}\n", host));
            }
            if let Some(fp) = self.identity_fp.as_ref() {
                content.push_str(&format!("identity_fp={}\n", fp));
            }
            if let Some(mode) = self.ws_proxy_mode {
                content.push_str(&format!("ws_proxy_mode={}\n", mode.as_str()));
            }
            if let Some(url) = self.ws_proxy_url.as_ref() {
                content.push_str(&format!("ws_proxy_url={}\n", url));
            }
            if let Some(on) = self.last_page_enabled {
                content.push_str(&format!(
                    "last_page_enabled={}\n",
                    if on { "true" } else { "false" }
                ));
            }
            if let Some(secs) = self.last_page_debounce_secs {
                content.push_str(&format!("last_page_debounce_secs={}\n", secs));
            }
            if let Some(secs) = self.last_page_max_staleness_secs {
                content.push_str(&format!("last_page_max_staleness_secs={}\n", secs));
            }
            if let Some(days) = self.last_page_ttl_days {
                content.push_str(&format!("last_page_ttl_days={}\n", days));
            }
            if let Some(bytes) = self.last_page_max_bytes {
                content.push_str(&format!("last_page_max_bytes={}\n", bytes));
            }
            if let Some(mode) = self.run_mode {
                content.push_str(&format!("run_mode={}\n", mode.as_str()));
            }
            if self.direct_enabled {
                content.push_str("direct_enabled=true\n");
            }
            if let Some(v) = self.direct_listen.as_ref() {
                content.push_str(&format!("direct_listen={}\n", v));
            }
            if let Some(v) = self.direct_authorized_keys.as_ref() {
                content.push_str(&format!("direct_authorized_keys={}\n", v));
            }
            if let Some(v) = self.tailscale_derp_servers.as_ref() {
                content.push_str(&format!("tailscale_derp_servers={}\n", v));
            }
            if let Some(v) = self.tailscale_derp_token.as_ref() {
                content.push_str(&format!("tailscale_derp_token={}\n", v));
            }
            // Write-through a unique 0600 sibling + atomic rename (4.2.32
            // audit P3-17): `fs::write` would briefly materialize the
            // device_token under the process umask (0644 by default) before
            // the chmod below, and that chmod failure was swallowed. The
            // unique name keeps concurrent saves from clobbering each other
            // and survives a crashed leftover from a previous save; a
            // pre-existing world-readable file is replaced (never patched),
            // so its mode converges to 0600 as well.
            #[cfg(unix)]
            {
                use std::io::Write as _;
                use std::os::unix::fs::OpenOptionsExt;
                static TMP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
                // Open first: a failure here means we created nothing,
                // so there is nothing of OURS to clean up (never delete a
                // name we did not just create — codex18 P3).
                let mut file = match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp_path)
                {
                    Ok(f) => f,
                    Err(e) => return Err(format!("writing config: {}", e)),
                };
                // From here on the tmp file is ours; failure cleans it up.
                if let Err(e) = file
                    .write_all(content.as_bytes())
                    .and_then(|()| file.sync_all())
                {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(format!("writing config: {}", e));
                }
                if let Err(e) = std::fs::rename(&tmp_path, path) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(format!("writing config: {}", e));
                }
            }
            #[cfg(not(unix))]
            {
                use std::io::Write as _;
                let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
                let mut tmp = tempfile::NamedTempFile::new_in(parent)
                    .map_err(|e| format!("writing config: {}", e))?;
                tmp.write_all(content.as_bytes())
                    .and_then(|()| tmp.as_file().sync_all())
                    .map_err(|e| format!("writing config: {}", e))?;
                // `NamedTempFile::persist` uses MoveFileExW(MOVEFILE_REPLACE_EXISTING)
                // on Windows so an existing client.conf is never deleted before replacement.
                tmp.persist(path)
                    .map_err(|e| format!("writing config: {}", e.error))?;
            }
            Ok(())
        }
    }

    #[cfg(all(test, unix))]
    mod save_perms_tests {
        use super::*;

        #[test]
        fn save_writes_0600_and_converges_legacy_0644() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("client.conf");
            let cfg = ClientConfig {
                device_id: "dev-1".into(),
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "fresh save must be 0600");

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            cfg.save(&path).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "legacy 0644 must converge to 0600");

            // The unique-tmp + rename path must not leave siblings behind.
            let entries: Vec<std::ffi::OsString> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name())
                .collect();
            let expected: Vec<std::ffi::OsString> = vec!["client.conf".into()];
            assert_eq!(entries, expected);
        }
    }

    #[cfg(test)]
    mod state_dir_tests {
        use super::*;

        /// issue #16, codex round 3: the holder's record directory is
        /// `$HOME/.omt` (`USERPROFILE` without `HOME`) and `OMT_DIR` never
        /// moves it. The holder-side identity check in `omtc` resolves
        /// another process's directory through this same function.
        #[test]
        fn state_dir_is_home_dot_omt_whatever_omt_dir_says() {
            assert_eq!(
                ClientConfig::state_dir_from(Some("/home/u"), Some("/users/u")),
                PathBuf::from("/home/u/.omt")
            );
            assert_eq!(
                ClientConfig::state_dir_from(None, Some("/users/u")),
                PathBuf::from("/users/u/.omt")
            );
            // Without any home the path stays relative, as it always was.
            assert_eq!(ClientConfig::state_dir_from(None, None), PathBuf::from(".omt"));
            assert_eq!(
                ClientConfig::state_dir_from(Some(""), Some("/users/u")),
                PathBuf::from(".omt")
            );
            // The config path is built on it.
            assert!(ClientConfig::default_config_path().ends_with(".omt/client.conf"));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Mutex;

        static ENV_GUARD: Mutex<()> = Mutex::new(());

        // 4.2.32 audit F-2 slow batch: load_or_absent must treat a DANGLING
        // symlink as "existing but unreadable" (error), not "absent"
        // (defaults) — the latter let the following save's atomic rename
        // replace the symlink with a defaults-derived regular file.
        #[cfg(unix)]
        #[test]
        fn load_or_absent_rejects_dangling_symlink() {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("real.conf");
            let link = tmp.path().join("client.conf");
            std::os::unix::fs::symlink(&target, &link).unwrap(); // target never created

            let err = ClientConfig::load_or_absent(&link).unwrap_err();
            assert!(err.contains("reading config"), "got: {err}");
            // The link itself is untouched (no save ever ran).
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }

        #[test]
        fn load_or_absent_initializes_only_when_missing() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            // Missing file: fresh-install defaults.
            let fresh = ClientConfig::load_or_absent(&path).unwrap();
            assert_eq!(fresh.device_id, "");
            // Existing file: real contents, not defaults.
            let cfg = ClientConfig {
                device_id: "dev-9".into(),
                ..ClientConfig::default()
            };
            cfg.save(&path).unwrap();
            let loaded = ClientConfig::load_or_absent(&path).unwrap();
            assert_eq!(loaded.device_id, "dev-9");
        }

        #[test]
        fn roundtrip_with_release_pubkey() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            let mut cfg = ClientConfig {
                device_id: "dev-1".into(),
                device_token: "tok-1".into(),
                server_url_cache: "https://omts.example:6443".into(),
                release_pubkey_b64: Some("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=".into()),
                output_flush_ms: Some(5),
                activity_echo_window_secs: None,
                activity_idle_after_secs: None,
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(
                !raw.contains("server_url_cached_at="),
                "legacy server_url_cached_at must not be written:\n{raw}"
            );
            assert!(raw.contains("output_flush_ms=5\n"));
            let loaded = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded.device_id, cfg.device_id);
            assert_eq!(loaded.device_token, cfg.device_token);
            assert_eq!(loaded.server_url_cache, cfg.server_url_cache);
            assert_eq!(loaded.release_pubkey_b64, cfg.release_pubkey_b64);
            assert_eq!(loaded.output_flush_ms, cfg.output_flush_ms);
            assert_eq!(loaded.effective_output_flush_ms(), 5);

            cfg.release_host = Some("https://mirror.example.com/omt/".into());
            cfg.save(&path).unwrap();
            let loaded_pref = ClientConfig::load(&path).unwrap();
            assert_eq!(
                loaded_pref.release_host.as_deref(),
                Some("https://mirror.example.com/omt/")
            );
            cfg.release_host = None;
            cfg.save(&path).unwrap();
            let loaded_nopref = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded_nopref.release_host, None);

            cfg.release_pubkey_b64 = None;
            cfg.output_flush_ms = None;
            cfg.save(&path).unwrap();
            let loaded2 = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded2.release_pubkey_b64, None);
            assert_eq!(loaded2.output_flush_ms, None);
            assert_eq!(loaded2.effective_output_flush_ms(), 5);
        }

        #[test]
        fn p2p_enabled_opt_out_parses_and_survives_save() {
            assert!(!ClientConfig::default().p2p_disabled(), "default is on");
            assert_eq!(parse_bool("true"), Some(true));
            assert_eq!(parse_bool(" FALSE "), Some(false));
            assert_eq!(parse_bool("1"), Some(true));
            assert_eq!(parse_bool("0"), Some(false));
            assert_eq!(parse_bool(""), None);
            assert_eq!(parse_bool("banana"), None);
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            let cfg = ClientConfig {
                p2p_enabled: Some(false),
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("p2p_enabled=false\n"), "raw:\n{raw}");
            assert!(ClientConfig::load(&path).unwrap().p2p_disabled());
            // Unknown/garbage values keep P2P on (None = on).
            std::fs::write(&path, "p2p_enabled=banana\n").unwrap();
            let cfg_garbage = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg_garbage.p2p_enabled, None);
            assert!(!cfg_garbage.p2p_disabled());
            // Explicit re-enable round-trips.
            std::fs::write(&path, "p2p_enabled=false\n").unwrap();
            let mut off = ClientConfig::load(&path).unwrap();
            assert!(off.p2p_disabled());
            off.p2p_enabled = Some(true);
            off.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("p2p_enabled=true\n"), "raw:\n{raw}");
            assert!(!ClientConfig::load(&path).unwrap().p2p_disabled());
        }

        /// #622 P3: ws_proxy_mode / ws_proxy_url parse, round-trip and
        /// tolerate garbage (garbage mode = None = follow, same loose-parse
        /// posture as every other conf key).
        #[test]
        fn ws_proxy_conf_round_trip() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            let cfg = ClientConfig {
                ws_proxy_mode: Some(WsProxyMode::Custom),
                ws_proxy_url: Some("socks5://127.0.0.1:1080".into()),
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("ws_proxy_mode=custom\n"), "raw:\n{raw}");
            assert!(
                raw.contains("ws_proxy_url=socks5://127.0.0.1:1080\n"),
                "raw:\n{raw}"
            );
            let loaded = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded.ws_proxy_mode, Some(WsProxyMode::Custom));
            assert_eq!(
                loaded.ws_proxy_url.as_deref(),
                Some("socks5://127.0.0.1:1080")
            );

            // Default config: no ws_proxy lines at all (follow via env).
            ClientConfig::default().save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(!raw.contains("ws_proxy_"), "raw:\n{raw}");
            let loaded = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded.ws_proxy_mode, None);
            assert_eq!(loaded.ws_proxy_url, None);

            // Garbage mode falls back to follow; a blank url clears.
            std::fs::write(&path, "ws_proxy_mode=banana\nws_proxy_url=\n").unwrap();
            let loaded = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded.ws_proxy_mode, None);
            assert_eq!(loaded.ws_proxy_url, None);
        }

        #[test]
        fn file_size_limits_default_unlimited_parse_env_and_save_roundtrip() {
            assert_eq!(
                ClientConfig::default().effective_file_max_upload_size(),
                0,
                "default must be unlimited"
            );
            assert_eq!(
                ClientConfig::default().effective_file_max_download_size(),
                0
            );
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            std::fs::write(
                &path,
                "file_max_upload_size=52428800\nfile_max_download_size=1048576\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.file_max_upload_size, Some(52428800));
            assert_eq!(cfg.file_max_download_size, Some(1048576));
            cfg.save(&path).unwrap();
            let reloaded = ClientConfig::load(&path).unwrap();
            assert_eq!(reloaded.effective_file_max_upload_size(), 52428800);
            assert_eq!(reloaded.effective_file_max_download_size(), 1048576);
            // 0 means unlimited too, not "unconfigured".
            std::fs::write(&path, "file_max_upload_size=0\n").unwrap();
            let zero = ClientConfig::load(&path).unwrap();
            assert_eq!(zero.file_max_upload_size, Some(0));
            assert_eq!(zero.effective_file_max_upload_size(), 0);
            // Garbage values degrade to unlimited (unknown = ignored).
            std::fs::write(&path, "file_max_upload_size=banana\n").unwrap();
            let garbage = ClientConfig::load(&path).unwrap();
            assert_eq!(garbage.file_max_upload_size, None);
            assert_eq!(garbage.effective_file_max_upload_size(), 0);
            // Above the sanity ceiling clamps down; the 0 sentinel survives.
            let huge = ClientConfig {
                file_max_upload_size: Some(MAX_FILE_SIZE_LIMIT + 1),
                file_max_download_size: Some(0),
                ..Default::default()
            };
            assert_eq!(huge.effective_file_max_upload_size(), MAX_FILE_SIZE_LIMIT);
            assert_eq!(huge.effective_file_max_download_size(), 0);
            // env override wins over the (absent) conf file.
            let _guard = ENV_GUARD.lock().unwrap();
            temp_env::with_vars(
                [
                    ("SC_SERVER_URL", Some("https://omts.example")),
                    ("SC_FILE_MAX_UPLOAD_SIZE", Some("2048")),
                    ("SC_FILE_MAX_DOWNLOAD_SIZE", Some("4096")),
                ],
                || {
                    let cfg = ClientConfig::load_from_env().unwrap();
                    assert_eq!(cfg.file_max_upload_size, Some(2048));
                    assert_eq!(cfg.effective_file_max_upload_size(), 2048);
                    assert_eq!(cfg.file_max_download_size, Some(4096));
                },
            );
        }

        /// gitea#14: the upgrade channel must be expressible without touching
        /// client.conf (e2e rigs, self-hosters). An empty value stays "unset"
        /// so the legacy server channel is kept.
        #[test]
        fn release_channel_flows_through_env() {
            let _guard = ENV_GUARD.lock().unwrap();
            let github = "https://github.com/oh-my-term/release-omtc/releases/latest/download";
            temp_env::with_vars(
                [
                    ("SC_SERVER_URL", Some("https://omts.example")),
                    ("SC_RELEASE_HOST", Some(github)),
                ],
                || {
                    let cfg = ClientConfig::load_from_env().unwrap();
                    assert_eq!(cfg.release_host.as_deref(), Some(github));
                },
            );
            temp_env::with_vars(
                [
                    ("SC_SERVER_URL", Some("https://omts.example")),
                    ("SC_RELEASE_HOST", Some("")),
                ],
                || {
                    let cfg = ClientConfig::load_from_env().unwrap();
                    assert_eq!(cfg.release_host, None);
                },
            );
        }

        #[test]
        fn max_alive_sessions_persists_through_save_and_env() {
            let _env = ENV_GUARD.lock().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");

            // Default: no key anywhere → DEFAULT_MAX_ALIVE_SESSIONS.
            let cfg = ClientConfig {
                device_id: "dev-1".into(),
                device_token: "tok-1".into(),
                server_url_cache: "https://omts.example".into(),
                ..Default::default()
            };
            assert_eq!(
                cfg.effective_max_alive_sessions(),
                DEFAULT_MAX_ALIVE_SESSIONS
            );

            // A set value must SURVIVE save() — save() rewrites the whole
            // file and runs unconditionally at omtc startup, so a key it
            // drops would be silently wiped from user settings.
            cfg.save(&path).unwrap();
            let mut with_cap = ClientConfig::load(&path).unwrap();
            with_cap.max_alive_sessions = Some(7);
            with_cap.save(&path).unwrap();
            let reloaded = ClientConfig::load(&path).unwrap();
            assert_eq!(reloaded.max_alive_sessions, Some(7));
            assert_eq!(reloaded.effective_max_alive_sessions(), 7);

            // 0 = unlimited passes through load→save→reload untouched.
            with_cap.max_alive_sessions = Some(0);
            with_cap.save(&path).unwrap();
            let reloaded_zero = ClientConfig::load(&path).unwrap();
            assert_eq!(reloaded_zero.max_alive_sessions, Some(0));
            assert_eq!(reloaded_zero.effective_max_alive_sessions(), 0);

            // Env override.
            temp_env::with_vars(
                [
                    ("SC_SERVER_URL", Some("https://omts.example")),
                    ("SC_MAX_ALIVE_SESSIONS", Some("12")),
                ],
                || {
                    let cfg = ClientConfig::load_from_env().unwrap();
                    assert_eq!(cfg.effective_max_alive_sessions(), 12);
                },
            );
        }

        #[test]
        fn save_refuses_control_characters_in_conf_fields() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            // RegisterResponse values land raw in the key=value file: a `\n`
            // would let a compromised omts plant a release_pubkey_b64 (the
            // update trust anchor) or any other config line.
            let cfg = ClientConfig {
                device_id: "0123456789abcde\nrelease_pubkey_b64=QUFBQQ==\n".to_string(),
                ..Default::default()
            };
            let err = cfg
                .save(&path)
                .expect_err("newline in device_id must fail the write");
            assert!(err.contains("control character"), "unexpected error: {err}");
            assert!(
                !path.exists(),
                "nothing may be written when validation fails"
            );

            let cfg = ClientConfig {
                device_id: "0123456789abcdef".to_string(),
                device_token: "tok\r\nmalicious".to_string(),
                ..Default::default()
            };
            assert!(cfg.save(&path).is_err());
            assert!(!path.exists());

            // Optional string fields are covered too.
            let cfg = ClientConfig {
                release_pubkey_b64: Some("QUFBQQ==\ninjected=1".to_string()),
                ..Default::default()
            };
            assert!(cfg.save(&path).is_err());

            // A clean config still writes (and round-trips).
            let cfg = ClientConfig {
                device_id: "0123456789abcdef".to_string(),
                device_token: "t".repeat(64),
                server_url_cache: "https://omts.example".to_string(),
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            let reloaded = ClientConfig::load(&path).unwrap();
            assert_eq!(reloaded.device_id, "0123456789abcdef");
        }

        #[test]
        fn identity_fp_roundtrip_and_unknown_keys_dropped() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 identity_fp=SHA256:oaEjz+sj4xOUUhR9xkEpjZbDAnrXRcHncE0AuDVhOtM\n\
                 some_future_key=ignored\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(
                cfg.identity_fp.as_deref(),
                Some("SHA256:oaEjz+sj4xOUUhR9xkEpjZbDAnrXRcHncE0AuDVhOtM")
            );

            // save() rewrites the whole file: identity_fp survives, unknown
            // keys are dropped.
            cfg.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(
                raw.contains("identity_fp=SHA256:oaEjz+sj4xOUUhR9xkEpjZbDAnrXRcHncE0AuDVhOtM\n")
            );
            assert!(!raw.contains("some_future_key="));
            let reloaded = ClientConfig::load(&path).unwrap();
            assert_eq!(reloaded.identity_fp, cfg.identity_fp);

            // Clearing it removes the line.
            let mut cleared = cfg.clone();
            cleared.identity_fp = None;
            cleared.save(&path).unwrap();
            assert!(
                !std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("identity_fp=")
            );
        }

        #[test]
        fn save_drops_legacy_server_url_cached_at() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 server_url_cached_at=1700000000\n\
                 release_pubkey_b64=APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=\n",
            )
            .unwrap();

            let cfg = ClientConfig::load(&path).unwrap();
            cfg.save(&path).unwrap();

            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(
                !raw.contains("server_url_cached_at="),
                "save must drop legacy server_url_cached_at:\n{raw}"
            );
            assert!(raw.contains("server_url_cache=https://omts.example\n"));
            assert!(
                raw.contains("release_pubkey_b64=APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=\n")
            );
        }

        #[test]
        fn decoded_release_pubkey_validates_length() {
            let mut cfg = ClientConfig::default();
            assert_eq!(cfg.decoded_release_pubkey().unwrap(), None);

            cfg.release_pubkey_b64 = Some("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=".into());
            let key = cfg.decoded_release_pubkey().unwrap().unwrap();
            assert_eq!(key.len(), 32);

            cfg.release_pubkey_b64 = Some("AAAA".into());
            assert!(cfg.decoded_release_pubkey().is_err());

            cfg.release_pubkey_b64 = Some("!!!not-base64!!!".into());
            assert!(cfg.decoded_release_pubkey().is_err());
        }

        #[test]
        fn output_flush_ms_loads_and_clamps() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 output_flush_ms=0\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.output_flush_ms, Some(0));
            assert_eq!(cfg.effective_output_flush_ms(), 1);

            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 output_flush_ms=2500\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.output_flush_ms, Some(2500));
            assert_eq!(cfg.effective_output_flush_ms(), 1000);

            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 output_flush_ms=not-a-number\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.output_flush_ms, None);
            assert_eq!(cfg.effective_output_flush_ms(), 5);
        }

        #[test]
        fn activity_windows_load_clamp_and_default() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");

            // Absent keys fall back to the defaults.
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.effective_activity_echo_window_secs(), 5);
            assert_eq!(cfg.effective_activity_idle_after_secs(), 15);

            // Values outside the clamp bounds are pulled back in.
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 activity_echo_window_secs=600\n\
                 activity_idle_after_secs=7200\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.effective_activity_echo_window_secs(), 60);
            assert_eq!(cfg.effective_activity_idle_after_secs(), 3600);

            // Invalid values fall back to the defaults; valid values persist
            // through a save/load round trip.
            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 activity_echo_window_secs=zero\n\
                 activity_idle_after_secs=30\n",
            )
            .unwrap();
            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.activity_echo_window_secs, None);
            assert_eq!(cfg.effective_activity_echo_window_secs(), 5);
            assert_eq!(cfg.activity_idle_after_secs, Some(30));
            cfg.save(&path).unwrap();
            let loaded = ClientConfig::load(&path).unwrap();
            assert_eq!(loaded.activity_idle_after_secs, Some(30));
            assert_eq!(loaded.effective_activity_idle_after_secs(), 30);
        }

        #[test]
        fn snapshot_style_mode_loads_round_trips_and_defaults_to_visible() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");

            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 snapshot_style_mode=full\n",
            )
            .unwrap();

            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.snapshot_style_mode, Some(SnapshotStyleMode::Full));
            assert_eq!(cfg.effective_snapshot_style_mode(), SnapshotStyleMode::Full);

            cfg.save(&path).unwrap();
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(saved.contains("snapshot_style_mode=full\n"));

            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.snapshot_style_mode, Some(SnapshotStyleMode::Full));
            assert_eq!(cfg.effective_snapshot_style_mode(), SnapshotStyleMode::Full);

            let cfg = ClientConfig::default();
            assert_eq!(
                cfg.effective_snapshot_style_mode(),
                SnapshotStyleMode::Visible
            );
        }

        #[test]
        fn snapshot_style_mode_invalid_value_falls_back_to_visible() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("client.conf");

            std::fs::write(
                &path,
                "device_id=dev-1\n\
                 device_token=tok-1\n\
                 server_url_cache=https://omts.example\n\
                 snapshot_style_mode=sideways\n",
            )
            .unwrap();

            let cfg = ClientConfig::load(&path).unwrap();
            assert_eq!(cfg.snapshot_style_mode, None);
            assert_eq!(
                cfg.effective_snapshot_style_mode(),
                SnapshotStyleMode::Visible
            );
        }

        #[test]
        fn snapshot_style_mode_loads_from_env() {
            let _guard = ENV_GUARD.lock().unwrap();
            temp_env::with_vars(
                [
                    ("SC_SERVER_URL", Some("https://omts.example")),
                    ("SC_DEVICE_ID", Some("dev-1")),
                    ("SC_DEVICE_TOKEN", Some("tok-1")),
                    ("SC_SNAPSHOT_STYLE_MODE", Some("full")),
                ],
                || {
                    let cfg = ClientConfig::load_from_env().unwrap();
                    assert_eq!(cfg.server_url_cache, "https://omts.example");
                    assert_eq!(cfg.device_id, "dev-1");
                    assert_eq!(cfg.device_token, "tok-1");
                    assert_eq!(cfg.snapshot_style_mode, Some(SnapshotStyleMode::Full));
                    assert_eq!(cfg.effective_snapshot_style_mode(), SnapshotStyleMode::Full);
                },
            );
        }
    }
}

pub mod api {
    use serde::{Deserialize, Serialize};

    /// Response from the device registration endpoint.
    #[derive(Debug, Clone, Deserialize)]
    pub struct RegisterResponse {
        pub device_id: String,
        pub device_token: String,
    }

    /// Validate server-provided registration identity BEFORE it reaches
    /// `ClientConfig::save` (whose key=value writer interpolates raw).
    /// omts mints `device_id` as 16 lowercase-hex chars and tokens as 64;
    /// the checks below accept that shape plus slack for future formats,
    /// while hard-failing the injection class: control characters (a `\n`
    /// would synthesize arbitrary config lines, e.g. a planted
    /// `release_pubkey_b64` update trust anchor) and non-URL/hostname-safe
    /// device-id characters (same charset rule as the omta known-hosts
    /// device id).
    pub fn validate_register_response(resp: &RegisterResponse) -> Result<(), String> {
        // Control characters first: they are the injection class (a `\n`
        // synthesizes config lines), so they deserve the precise error even
        // though the device-id charset would also reject them.
        for (field, value) in [
            ("device_id", &resp.device_id),
            ("device_token", &resp.device_token),
        ] {
            if value.chars().any(|c| c.is_control()) {
                return Err(format!(
                    "register response: {field} contains a control character"
                ));
            }
        }
        let id_ok = !resp.device_id.is_empty()
            && resp.device_id.len() <= 64
            && resp
                .device_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !id_ok {
            return Err(format!(
                "register response: malformed device_id ({} chars)",
                resp.device_id.len()
            ));
        }
        if resp.device_token.is_empty() || resp.device_token.len() > 256 {
            return Err("register response: malformed device_token".to_string());
        }
        Ok(())
    }

    /// Payload for creating or updating a session on the server.
    #[derive(Debug, Clone, Serialize)]
    pub struct SessionPayload {
        pub session_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub session_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub context_size_used: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub conversation_rounds: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub working_directory: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub git_branch: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub last_context_lines: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub prompt: Option<String>,
    }

    /// Render an error together with its full `source()` chain.
    ///
    /// reqwest's `Display` stops at "error sending request for url …" and
    /// hides the actual cause (DNS failure, TCP refused, TLS certificate
    /// rejection, timeout), which makes field diagnosis guesswork. Walk the
    /// chain so the printed message names the root cause.
    pub(crate) fn err_chain(context: &str, e: impl std::error::Error) -> String {
        let mut msg = format!("{context}: {e}");
        let mut src = e.source();
        while let Some(err) = src {
            msg.push_str(&format!(": {err}"));
            src = err.source();
        }
        msg
    }

    #[cfg(test)]
    mod err_chain_tests {
        use super::err_chain;

        #[derive(Debug)]
        struct Leaf;
        impl std::fmt::Display for Leaf {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "leaf cause")
            }
        }
        impl std::error::Error for Leaf {}

        #[derive(Debug)]
        struct Wrapper;
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "outer layer")
            }
        }
        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&Leaf)
            }
        }

        #[test]
        fn renders_full_source_chain() {
            assert_eq!(
                err_chain("register request", Wrapper),
                "register request: outer layer: leaf cause"
            );
        }

        #[test]
        fn single_error_has_no_tail() {
            assert_eq!(
                err_chain("update session", Leaf),
                "update session: leaf cause"
            );
        }
    }

    /// Build the shared reqwest client shape: 5s timeout, redirects disabled
    /// (so `X-Device-Token` / `X-Reg-Token` / `X-Read-Token` are never forwarded
    /// across cross-origin redirects), optional `danger_accept_invalid_certs`,
    /// optional env-proxy bypass.
    fn build_http_client(insecure: bool, no_proxy: bool) -> reqwest::Client {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5));
        if no_proxy {
            builder = builder.no_proxy();
        }
        if insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        builder.build().expect("reqwest client")
    }

    /// HTTP REST client for the oh-my-term server API.
    pub struct ApiClient {
        pub server_url: String,
        pub device_token: String,
        /// Direct-route client (`.no_proxy()`): the primary route, so a
        /// stray or broken proxy env var cannot take the agent down.
        http: reqwest::Client,
        /// Env-proxy client (default reqwest builder: honors
        /// HTTP_PROXY/HTTPS_PROXY/ALL_PROXY). `Some` only when an env proxy
        /// is visible; used as the last-resort fallback route.
        http_proxied: Option<reqwest::Client>,
        /// Route memory: set once a fallback attempt succeeds via the proxy,
        /// so networks that REQUIRE the proxy converge to proxy-first
        /// instead of paying the direct timeouts on every request. Flips
        /// back when a direct retry wins after proxy attempts failed.
        prefer_proxy: std::sync::atomic::AtomicBool,
    }

    impl ApiClient {
        /// Create a new ApiClient with a 5-second request timeout.
        ///
        /// TLS verification is enabled unless:
        /// - caller passes `insecure=true` via [`new_with_insecure`], OR
        /// - the legacy env var `DANGER_ACCEPT_INVALID_CERTS` is set (preserved
        ///   for backward compatibility; prefer the explicit flag).
        pub fn new(server_url: &str, device_token: &str) -> Self {
            Self::new_with_insecure(server_url, device_token, false)
        }

        /// Explicit constructor for test / self-signed scenarios. When
        /// `insecure=true`, reqwest is built with
        /// `danger_accept_invalid_certs(true)` for THIS ApiClient only —
        /// no process-wide env mutation, so other clients in the same
        /// process keep their normal TLS verification.
        pub fn new_with_insecure(server_url: &str, device_token: &str, insecure: bool) -> Self {
            // Legacy env var honored for existing CI paths, but the explicit
            // flag is preferred. Either one sets the dangerous-accept bit.
            let env_accept = std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok();
            let insecure = insecure || env_accept;
            // Direct-first: the primary client bypasses proxies so requests
            // never depend on a stray proxy env var. When an env proxy is
            // configured it is kept as the explicit fallback route (see
            // [`send_with_fallback`]).
            let http_proxied = if super::env_proxy_present() {
                Some(build_http_client(insecure, false))
            } else {
                None
            };
            Self {
                server_url: server_url.trim_end_matches('/').to_string(),
                device_token: device_token.to_string(),
                http: build_http_client(insecure, true),
                http_proxied,
                prefer_proxy: std::sync::atomic::AtomicBool::new(false),
            }
        }

        /// Send a request as [direct, direct retry, via proxy] and retry on
        /// transport failure.
        ///
        /// `build` is called once per attempt so each route gets a fresh
        /// RequestBuilder. Only send failures (DNS/TCP/TLS/timeout) advance
        /// the chain — HTTP error statuses come back as `Ok(Response)` and
        /// are handled by the callers. Every failed attempt's full error
        /// chain is folded into the final message; a missing proxy route is
        /// called out explicitly so "your network needs a proxy" stays
        /// actionable.
        async fn send_with_fallback(
            &self,
            ctx: &str,
            build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
        ) -> Result<reqwest::Response, String> {
            use std::sync::atomic::Ordering;
            let proxied = self.http_proxied.as_ref();
            let prefer_proxy = self.prefer_proxy.load(Ordering::Relaxed) && proxied.is_some();
            // (via_proxy, client, label) — primary, primary retry, fallback.
            let mut attempts: Vec<(bool, &reqwest::Client, &str)> = Vec::with_capacity(3);
            if prefer_proxy {
                let p = proxied.unwrap();
                attempts.push((true, p, "via proxy"));
                attempts.push((true, p, "via proxy retry"));
                attempts.push((false, &self.http, "direct"));
            } else {
                attempts.push((false, &self.http, "direct"));
                attempts.push((false, &self.http, "direct retry"));
                if let Some(p) = proxied {
                    attempts.push((true, p, "via proxy"));
                }
            }
            let proxy_configured = proxied.is_some();
            let mut errors: Vec<String> = Vec::new();
            for (i, &(via_proxy, client, label)) in attempts.iter().enumerate() {
                match build(client).send().await {
                    Ok(resp) => {
                        if i > 0 {
                            // Route memory: remember which route actually
                            // worked so the next request skips the failed
                            // primary.
                            self.prefer_proxy.store(via_proxy, Ordering::Relaxed);
                        }
                        return Ok(resp);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "{ctx}: attempt {}/{} ({}) failed: {e}",
                            i + 1,
                            attempts.len(),
                            label
                        );
                        errors.push(err_chain(label, e));
                    }
                }
            }
            let mut msg = format!(
                "{ctx}: all {} attempts failed ({})",
                attempts.len(),
                errors.join("; ")
            );
            if proxy_configured {
                msg.push_str(". Hints: check that the proxy env vars point to a working proxy; ");
            } else {
                msg.push_str(
                    ". Hints: if this network requires a proxy, set HTTPS_PROXY/HTTP_PROXY to a working proxy and retry; ",
                );
            }
            msg.push_str("security software may be blocking omtc's network access — check its logs and whitelist omtc.");
            Err(msg)
        }

        fn ensure_token_transport(&self, purpose: &str) -> Result<(), String> {
            super::validate_token_transport_url(&self.server_url, purpose)
        }

        /// Register this device with the server using a registration token.
        pub async fn register(
            &self,
            name: &str,
            reg_token: &str,
        ) -> Result<RegisterResponse, String> {
            self.ensure_token_transport("device registration")?;
            let resp = self
                .send_with_fallback("register request", |client| {
                    client
                        .post(format!("{}/api/v1/devices/register", self.server_url))
                        .header("Content-Type", "application/json")
                        .header("X-Reg-Token", reg_token)
                        .json(&serde_json::json!({"name": name}))
                })
                .await?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                if let Some(hint) = super::parse_migration_hint(status, &body) {
                    return Err(format!("register refused: {hint}"));
                }
                return Err(format!("register failed: HTTP {}", status));
            }
            let resp: RegisterResponse = resp
                .json()
                .await
                .map_err(|e| format!("parse response: {}", e))?;
            validate_register_response(&resp)?;
            Ok(resp)
        }

        /// Create or update a session on the server.
        pub async fn update_session(&self, payload: &SessionPayload) -> Result<(), String> {
            self.ensure_token_transport("device session update")?;
            let resp = self
                .send_with_fallback("update session", |client| {
                    client
                        .post(format!("{}/api/v1/sessions/update", self.server_url))
                        .header("Content-Type", "application/json")
                        .header("X-Device-Token", &self.device_token)
                        .json(payload)
                })
                .await?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                if let Some(hint) = super::parse_migration_hint(status, &body) {
                    return Err(format!("update refused: {hint}"));
                }
                return Err(format!("update failed: HTTP {}", status));
            }
            Ok(())
        }

        /// Create a terminal session via the server API.
        pub async fn create_terminal_session(
            &self,
            read_token: &str,
            payload: &serde_json::Value,
        ) -> Result<Vec<u8>, String> {
            self.ensure_token_transport("takeover")?;
            let resp = self
                .send_with_fallback("create terminal session", |client| {
                    client
                        .post(format!("{}/api/v1/terminal/sessions", self.server_url))
                        .header("Content-Type", "application/json")
                        .header("X-Read-Token", read_token)
                        .json(payload)
                })
                .await?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                if let Some(hint) = super::parse_migration_hint(status, &body) {
                    return Err(format!("takeover refused: {hint}"));
                }
                return Err(format!("create terminal session failed: HTTP {}", status));
            }
            // body already consumed if we read text() above — but we only do that
            // on the error path, so resp is still intact here.
            resp.bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| format!("read response: {}", e))
        }

        /// Result of a `DELETE /api/v1/devices/self` deregistration call.
        /// `AlreadyGone` covers HTTP 401/404 where the server no longer holds
        /// this device token (already deleted/revoked).
        pub async fn self_delete_checked(&self) -> Result<SelfDeleteOutcome, String> {
            self.ensure_token_transport("device deregistration")?;
            let resp = self
                .send_with_fallback("self-delete", |client| {
                    client
                        .delete(format!("{}/api/v1/devices/self", self.server_url))
                        .header("X-Device-Token", &self.device_token)
                })
                .await?;
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                return Ok(SelfDeleteOutcome::Deleted);
            }
            if status == 401 || status == 404 {
                return Ok(SelfDeleteOutcome::AlreadyGone);
            }
            let body = resp.text().await.unwrap_or_default();
            if let Some(hint) = super::parse_migration_hint(status, &body) {
                return Err(format!("self-delete refused: {hint}"));
            }
            Err(format!("self-delete failed: HTTP {}", status))
        }

        /// Deregister this device from the server (deletes device record).
        pub async fn self_delete(&self) -> Result<(), String> {
            match self.self_delete_checked().await? {
                SelfDeleteOutcome::Deleted => Ok(()),
                SelfDeleteOutcome::AlreadyGone => {
                    Err("self-delete failed: device already removed or token invalid".into())
                }
            }
        }

        /// Discover built-in `omts` DERP / IP-DERP servers via `GET /api/v1/devices/self/derp-config`.
        /// Returns `(servers, pinned_node_base_url)` so multi-node clusters pin
        /// registration to the exact same `omts` node as the advertised relay.
        pub async fn get_derp_config(
            &self,
        ) -> Result<(Vec<omt_common::models::DerpServerSpec>, Option<String>), String> {
            self.ensure_token_transport("DERP config discovery")?;
            let resp = self
                .send_with_fallback("derp config request", |client| {
                    client
                        .get(format!("{}/api/v1/devices/self/derp-config", self.server_url))
                        .header("X-Device-Token", &self.device_token)
                })
                .await?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok((Vec::new(), None));
            }
            if !resp.status().is_success() {
                return Err(format!("derp-config failed: HTTP {}", resp.status().as_u16()));
            }
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("parse derp-config: {e}"))?;
            if !val.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Ok((Vec::new(), None));
            }
            let node_base_url = val
                .get("node_base_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| {
                    super::validate_same_origin_node_base_url(
                        &self.server_url,
                        s,
                        "DERP config discovery",
                    )
                    .ok()
                });
            let servers = val
                .get("servers")
                .cloned()
                .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
            let parsed: Vec<omt_common::models::DerpServerSpec> =
                serde_json::from_value(servers).unwrap_or_default();
            Ok((
                parsed
                    .into_iter()
                    .filter(|s| s.validate().is_ok())
                    .collect(),
                node_base_url,
            ))
        }

        /// Register or renew this device's Curve25519 DERP node key with `omts`
        /// (`POST /api/v1/devices/self/derp-register`) for `--derp-policy=account`.
        pub async fn register_derp_node(
            &self,
            node_key: &[u8; 32],
            ttl_secs: u64,
        ) -> Result<(), String> {
            self.register_derp_node_at(&self.server_url, node_key, ttl_secs)
                .await
        }

        pub async fn register_derp_node_at(
            &self,
            base_url: &str,
            node_key: &[u8; 32],
            ttl_secs: u64,
        ) -> Result<(), String> {
            use base64::Engine as _;
            let target_base = super::validate_same_origin_node_base_url(
                &self.server_url,
                base_url,
                "DERP node registration",
            )?;
            let key_b64 = base64::engine::general_purpose::STANDARD.encode(node_key);
            let resp = self
                .send_with_fallback("derp register request", |client| {
                    client
                        .post(format!("{target_base}/api/v1/devices/self/derp-register"))
                        .header("X-Device-Token", &self.device_token)
                        .json(&serde_json::json!({
                            "node_key_b64": key_b64,
                            "ttl_secs": ttl_secs,
                        }))
                })
                .await?;
            if !resp.status().is_success() {
                return Err(format!("derp-register failed: HTTP {}", resp.status().as_u16()));
            }
            Ok(())
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SelfDeleteOutcome {
        Deleted,
        AlreadyGone,
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn register_rejects_public_cleartext_http_before_sending_token() {
            let api = ApiClient::new("http://public.example.invalid", "");

            let err = api
                .register("test-device", "registration-token")
                .await
                .expect_err("public http:// must be rejected before the token is sent");

            assert!(
                err.contains("cleartext HTTP is not allowed"),
                "unexpected error: {err}"
            );
        }

        /// The shape omts actually mints (auth.rs generate_token: lowercase
        /// hex; device_id = first 16 chars of it).
        fn genuine_response() -> RegisterResponse {
            RegisterResponse {
                device_id: "0123456789abcdef".to_string(),
                device_token: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    .to_string(),
            }
        }

        #[test]
        fn validate_register_response_accepts_genuine_shape() {
            validate_register_response(&genuine_response())
                .expect("genuine omts response must validate");
        }

        #[test]
        fn validate_register_response_rejects_newline_injection() {
            // A compromised omts smuggles config lines through device_id —
            // the same value lands raw in ~/.omt/client.conf next to
            // release_pubkey_b64. (Charset-clean apart from the newline so
            // this pins the CONTROL-CHARACTER check, not the charset one.)
            let mut resp = genuine_response();
            resp.device_id = "abc\nrelease-pubkey-b64-AAA".to_string();
            let err = validate_register_response(&resp).expect_err("newline must be rejected");
            assert!(err.contains("control character"), "unexpected error: {err}");
        }

        #[test]
        fn validate_register_response_rejects_carriage_return_and_tab() {
            for bad in ["0123456789abc\r", "0123456789abc\t", "0123456789abc\u{0}"] {
                let mut resp = genuine_response();
                resp.device_id = bad.to_string();
                assert!(
                    validate_register_response(&resp).is_err(),
                    "{bad:?} must be rejected"
                );
            }
        }

        #[test]
        fn validate_register_response_rejects_wrong_charset_or_length() {
            let mut resp = genuine_response();
            resp.device_id = "device/path".to_string();
            assert!(validate_register_response(&resp).is_err());
            resp.device_id = "device path".to_string();
            assert!(validate_register_response(&resp).is_err());
            resp.device_id = "d".repeat(65);
            assert!(validate_register_response(&resp).is_err());
            resp.device_id = String::new();
            assert!(validate_register_response(&resp).is_err());

            let mut resp = genuine_response();
            resp.device_token = String::new();
            assert!(validate_register_response(&resp).is_err());
            resp.device_token = "t".repeat(257);
            assert!(validate_register_response(&resp).is_err());
        }
    }
}

pub mod ws {
    use crate::api::err_chain;
    use crate::auth::AuthHandler;
    use crate::e2e_crypto::{FrameCrypto, ReconnectTokenManager, ScreenVerdict, SessionKeyStore};
    use futures_util::{SinkExt, StreamExt};
    use omt_common::proto::{
        AuthBody, Header, MsgType, RekeyBody, decode_frame, decode_frame_parts, encode_frame,
        terminal_msg_to_parts,
    };
    use prost::Message;
    use std::borrow::Cow;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite;
    use tokio_util::sync::CancellationToken;

    pub use omt_common::message::TerminalMessage;

    pub use omt_common::proto::{DEVICE_CONTROL_SID, is_device_control_sid};

    pub type ViewerSocket =
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
    const DEVICE_RELAY_PROTOCOL: &str = "omt-device-relay-v1";
    pub const RELAY_CLOSE_EVICTED: u16 = 4001;
    pub const RELAY_EVICTED_ERR: &str = "device relay control evicted";

    pub async fn wait_relay_control_ready(
        control: &mut ViewerSocket,
    ) -> Result<Option<(u16, String)>, String> {
        use tungstenite::Message;
        // Wait up to 20s so both v5 omts (immediate Ping("ready") in <1ms)
        // and 4.x omts (first heartbeat Ping at 15s) succeed without false
        // disconnects, while DB claim failures still fail immediately on close.
        let message = tokio::time::timeout(Duration::from_secs(20), control.next())
            .await
            .map_err(|_| "timed out waiting for device relay route registration".to_string())?;
        match message {
            Some(Ok(Message::Ping(_))) => {
                control.flush().await.map_err(|e| e.to_string())?;
                Ok(None)
            }
            Some(Ok(Message::Text(request))) => {
                if let Some((node, ticket)) = request.split_once('/')
                    && let Ok(node) = node.parse::<u16>()
                    && valid_relay_ticket(ticket)
                {
                    return Ok(Some((node, ticket.to_string())));
                }
                Err("invalid device relay request".into())
            }
            Some(Err(error)) => Err(error.to_string()),
            _ => Err("device relay control closed before route was registered".into()),
        }
    }

    pub async fn next_relay_viewer(control: &mut ViewerSocket) -> Result<(u16, String), String> {
        use tungstenite::Message;
        loop {
            let message = tokio::time::timeout(Duration::from_secs(45), control.next())
                .await
                .map_err(|_| "device relay control timed out".to_string())?;
            match message {
                Some(Ok(Message::Text(request))) => {
                    if let Some((node, ticket)) = request.split_once('/')
                        && let Ok(node) = node.parse::<u16>()
                        && valid_relay_ticket(ticket)
                    {
                        return Ok((node, ticket.to_string()));
                    }
                    return Err("invalid device relay request".into());
                }
                Some(Ok(Message::Ping(_))) => control.flush().await.map_err(|e| e.to_string())?,
                Some(Ok(Message::Pong(_))) => {},
                Some(Ok(Message::Close(Some(frame))))
                    if frame.code
                        == tungstenite::protocol::frame::coding::CloseCode::Library(
                            RELAY_CLOSE_EVICTED,
                        )
                        || frame.reason == "evicted" =>
                {
                    return Err(RELAY_EVICTED_ERR.into());
                }
                Some(Err(error)) => return Err(error.to_string()),
                _ => return Err("device relay control closed or sent an invalid message".into()),
            }
        }
    }

    fn valid_relay_ticket(ticket: &str) -> bool {
        ticket.len() == 32 && ticket.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    /// Shared WebSocket size caps for all viewer entrypoints (direct TCP,
    /// Tailscale DERP/IP-DERP, and account-free network tunnels).
    pub fn viewer_ws_config() -> tungstenite::protocol::WebSocketConfig {
        tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(4 * 1024 * 1024))
            .max_frame_size(Some(2 * 1024 * 1024))
    }

    /// A native omtn uses this entry without cookies or browser credentials.
    /// Terminal access still requires the end-to-end identity exchange.
    #[allow(clippy::result_large_err)] // tungstenite fixes the handshake callback's error type.
    pub async fn accept_viewer(stream: tokio::net::TcpStream) -> Result<ViewerSocket, String> {
        use tungstenite::handshake::server::{ErrorResponse, Request, Response};
        stream.set_nodelay(true).map_err(|e| e.to_string())?;
        let config = viewer_ws_config();
        let upgrade = tokio_tungstenite::accept_hdr_async_with_config(
            tokio_tungstenite::MaybeTlsStream::Plain(stream),
            |request: &Request, response: Response| {
                if request.uri() != "/ws/device" || request.headers().contains_key("origin") {
                    let mut rejection = ErrorResponse::new(None);
                    *rejection.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                    return Err(rejection);
                }
                Ok(response)
            },
            Some(config),
        );
        tokio::time::timeout(Duration::from_secs(5), upgrade)
            .await
            .map_err(|_| "viewer upgrade timed out".to_string())?
            .map_err(|e| e.to_string())
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TransportPeer {
        Omts(u64),
        Viewer,
    }

    fn viewer_frame_allowed(data: &[u8]) -> bool {
        let Ok((header, body)) = decode_frame(data) else {
            return false;
        };
        match MsgType::try_from(header.r#type) {
            Ok(MsgType::TypeAuth) => AuthBody::decode(body)
                .is_ok_and(|auth| auth.identity_handshake.is_some()),
            Ok(MsgType::TypeRekey | MsgType::TypeKeyReq) => true,
            Ok(MsgType::TypeListSessions) => {
                header.kv > 0
                    && is_device_control_sid(&header.sid)
                    && !header.req_id.is_empty()
                    && header.req_id.len() <= 128
            }
            Ok(
                MsgType::TypeCreate
                | MsgType::TypeInput
                | MsgType::TypeResize
                | MsgType::TypeRefresh
                | MsgType::TypeKill
                | MsgType::TypeFileOp
                | MsgType::TypeFileUploadChunk
                | MsgType::TypeFileDownloadStart
                | MsgType::TypeFileTransferCancel
                | MsgType::TypeFilesCwd
                | MsgType::TypeP2pSignal
                | MsgType::TypeViewerP2pAck
                | MsgType::TypeHeartbeat,
            ) => header.kv > 0 && !is_device_control_sid(&header.sid),
            Ok(MsgType::TypeTofuChallenge) => header.kv > 0,
            _ => false,
        }
    }

    #[cfg(test)]
    #[test]
    fn viewer_frames_cannot_exercise_omts_authority() {
        let allows = |kind: MsgType, kv, sid: &str| {
            let data = encode_frame(
                &Header {
                    sid: sid.into(),
                    r#type: kind as i32,
                    req_id: "request".into(),
                    kv,
                    ..Default::default()
                },
                &[],
            ).unwrap();
            viewer_frame_allowed(&data)
        };
        assert!(!allows(MsgType::TypeKill, 0, "session"));
        assert!(allows(MsgType::TypeKill, 1, "session"));
        assert!(!allows(MsgType::TypeHandoff, 0, "session"));
        assert!(!allows(MsgType::TypeCreate, 1, DEVICE_CONTROL_SID));
        assert!(allows(MsgType::TypeListSessions, 1, DEVICE_CONTROL_SID));
        assert!(!allows(MsgType::TypeListSessions, 0, DEVICE_CONTROL_SID));
        assert!(!allows(MsgType::TypeListSessions, 1, "session"));
        assert!(!allows(MsgType::TypeAuth, 0, "session"));
    }

    #[cfg(test)]
    #[tokio::test]
    async fn device_catalog_frame_requires_a_confirmed_viewer_key() {
        use omt_common::identity_handshake as hs;
        use omt_common::proto::v3::{SessionKeyBody, TerminalIdentityHandshake};
        use ssh_key::{Algorithm, PrivateKey};
        use x25519_dalek::{EphemeralSecret, PublicKey};

        let device = PrivateKey::random(&mut rand_core::OsRng, Algorithm::Ed25519).unwrap();
        let viewer = PrivateKey::random(&mut rand_core::OsRng, Algorithm::Ed25519).unwrap();
        let device_key = crate::identity::public_key(&device).unwrap();
        let viewer_key = crate::identity::public_key(&viewer).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ak = dir.path().join("authorized_keys");
        std::fs::write(&ak, viewer.public_key().to_openssh().unwrap()).unwrap();
        let handler = AuthHandler::new(
            device,
            Arc::new(std::sync::Mutex::new(crate::ssh_keys::AuthorizedKeysCache::new(ak))),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (seen, mut messages) = mpsc::channel(2);
        let (mut client, rx) = TerminalClient::new("", "");
        client.set_auth_handler(handler);
        client.set_self_device_id("device-test");
        client.set_p2p_enabled(false);
        client.sender().send(TerminalMessage {
            msg_type: "status".into(),
            session_id: "private-pty".into(),
            status: "running".into(),
            ..Default::default()
        }).await.unwrap();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let socket = accept_viewer(socket).await.unwrap();
            client.run_viewer(socket, rx, &stop, move |message| {
                seen.try_send(message).unwrap();
            }).await
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws/device"))
            .await.unwrap();
        let ephemeral = EphemeralSecret::random();
        let offer = TerminalIdentityHandshake {
            version: hs::VERSION,
            flight: hs::OFFER,
            browser_signature: viewer_key.algorithm().wire_id(),
            key_exchange: hs::X25519,
            aead: hs::AES_256_GCM,
            device_id: "device-test".into(),
            ..Default::default()
        };
        let mut request = AuthBody {
            pubkey_raw: viewer_key.to_bytes(),
            ecdh_pub: PublicKey::from(&ephemeral).as_bytes().to_vec(),
            identity_handshake: Some(offer.clone()),
            ..Default::default()
        };
        let sid = DEVICE_CONTROL_SID;
        let (offer_bytes, _) = hs::offer_message(sid, &request).unwrap();
        request.signature = crate::identity::sign(&viewer, &offer_bytes).unwrap();
        let auth = Header { sid: sid.into(), r#type: MsgType::TypeAuth as i32, ..Default::default() };
        ws.send(tungstenite::Message::Binary(encode_frame(&auth, &request.encode_to_vec()).unwrap().into()))
            .await.unwrap();
        let response = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await.unwrap().unwrap().unwrap().into_data();
        let (response_header, body) = decode_frame(&response).unwrap();
        assert_eq!(response_header.r#type, MsgType::TypeAuth as i32, "no holder status precedes auth");
        let reply = AuthBody::decode(body).unwrap();
        let transcript = hs::response_message(&offer_bytes, &offer, &reply).unwrap();
        assert!(device_key.verify(&transcript, &reply.ecdh_signature));
        let shared = ephemeral.diffie_hellman(&PublicKey::from(<[u8; 32]>::try_from(reply.ecdh_pub).unwrap()));
        let transport = crate::auth::derive_session_key_with_salt(shared.as_bytes(), sid, hs::KDF_SALT)
            .unwrap();

        let mut profile = reply.identity_handshake.unwrap();
        profile.flight = hs::CONFIRMATION;
        let confirmation = AuthBody {
            ecdh_pub_echo: request.ecdh_pub,
            identity_handshake: Some(profile),
            signature: crate::identity::sign(&viewer, &hs::confirmation_message(&transcript)).unwrap(),
            ..Default::default()
        };
        ws.send(tungstenite::Message::Binary(encode_frame(&auth, &confirmation.encode_to_vec()).unwrap().into()))
            .await.unwrap();
        let wrapped = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await.unwrap().unwrap().unwrap().into_data();
        let (key_header, body) = decode_frame(&wrapped).unwrap();
        assert_eq!(key_header.r#type, MsgType::TypeSessionKey as i32);
        let wrapped = SessionKeyBody::decode(body).unwrap();
        let key: [u8; 32] = FrameCrypto::decrypt(&transport, &request.pubkey_raw, &wrapped.key)
            .unwrap().try_into().unwrap();
        let mut seq = 1;
        let list = Header {
            sid: sid.into(),
            req_id: "request-1".into(),
            r#type: MsgType::TypeListSessions as i32,
            kv: wrapped.kv,
            seq,
            sender_id: 1,
            ..Default::default()
        };
        let body = FrameCrypto::encrypt(&key, list.sender_id, &mut seq, &list.encode_to_vec(), &[0]).unwrap();
        ws.send(tungstenite::Message::Binary(encode_frame(&list, &body).unwrap().into()))
            .await.unwrap();
        let received = tokio::time::timeout(Duration::from_secs(3), messages.recv())
            .await.unwrap().unwrap();
        assert_eq!(received.msg_type, "list_sessions");
        assert_eq!(received.req_id, list.req_id);
        cancel.cancel();
        server.await.unwrap().unwrap();
    }

    struct DeviceWriter<S>(S);

    impl<S: futures_util::Sink<tungstenite::Message> + Unpin> DeviceWriter<S> {
        async fn send(&mut self, frame: tungstenite::Message) -> Result<(), ()> {
            match tokio::time::timeout(Duration::from_secs(15), self.0.send(frame)).await {
                Ok(result) => result.map_err(|_| ()),
                Err(_) => {
                    tracing::warn!("device WebSocket write timed out after 15s");
                    Err(())
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn device_writer_times_out_on_a_stalled_return_path() {
        let sink = futures_util::sink::unfold((), |_, _: tungstenite::Message| {
            std::future::pending::<Result<(), ()>>()
        });
        let mut writer = DeviceWriter(Box::pin(sink));
        let start = tokio::time::Instant::now();
        assert!(writer
            .send(tungstenite::Message::Ping(Default::default()))
            .await
            .is_err());
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }

    /// Maximum time the client WS read loop may wait for a frame before
    /// treating the connection as half-open (silently dropped NAT/firewall
    /// mapping) and reconnecting. omts pings every 30s, so 75s tolerates two
    /// missed pings plus RTT; anything longer means the path is dead. Mirrors
    /// the server-side guard in `omts::ws_relay::pumps` (60s read timeout).
    #[cfg(not(test))]
    const WS_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
    /// Shrunk in tests so the half-open regression test runs in seconds.
    #[cfg(test)]
    const WS_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(1);

    /// Maximum time a single frame's decrypt/dispatch/reply may take before
    /// the read loop treats the connection as wedged and reconnects
    /// (issue #12). The dispatch path deliberately awaits backpressure sends
    /// (`reply_tx.reserve()`, the 32-slot chunked-file FIFO, the outbound
    /// queue) — "a full queue applies backpressure to the read loop again
    /// (never a drop)" is the design — but when the write pump itself is
    /// stuck on a dead network path those awaits never return, and the
    /// per-frame await sits OUTSIDE the `WS_READ_IDLE_TIMEOUT` guard, so a
    /// stalled dispatch disarms the half-open watchdog entirely (3h
    /// silent freeze, no log, device offline on the server). Bounding the
    /// dispatch turns such a stall into a connection-level rebuild on the
    /// fast-reconnect path; the stuck await is abandoned (an AUTH that
    /// already reserved one reply slot returns it on drop), and in-flight
    /// work keeps the disconnect semantics a connection loss already had
    /// (file replies whose enqueue was dropped stay unacknowledged — the
    /// browser's own ACK watchdog retries; a file already on disk is NOT
    /// rolled back).
    ///
    /// Scope, honestly: this bounds ASYNC awaits only. A tokio timeout
    /// cannot preempt synchronous code — a std-Mutex file operation, a
    /// `sync_all()`, or PAKE compute inside dispatch can still block the
    /// loop past any deadline. 90s: normal dispatch is sub-second even
    /// under congestion; long-but-alive queue backpressure (a slow yet
    /// progressing writer) can in principle cross it, at the cost of one
    /// reconnect — the queues hold hundreds of frames of slack, so a
    /// crossing this wide means the path is effectively dead.
    #[cfg(not(test))]
    const READ_DISPATCH_STALL: Duration = Duration::from_secs(90);
    /// Shrunk in tests so the dispatch-stall regression test runs in seconds.
    #[cfg(test)]
    const READ_DISPATCH_STALL: Duration = Duration::from_secs(1);

    /// Break-errors for a stalled dispatch. The "ws read error" prefix is a
    /// CONTRACT: `run` resets the reconnect backoff only for errors
    /// containing "read error"/"stream ended" — the dispatch-stall guard
    /// must stay in that class (asserted in dispatch_stall_tests).
    const ERR_WS_DISPATCH_STALL: &str =
        "ws read error: dispatch stall (backpressure deadlock guard, issue #12)";
    const ERR_P2P_DISPATCH_STALL: &str =
        "ws read error: dispatch stall (p2p backpressure guard, issue #12)";

    /// App-layer hook fired after a session rename has been signed and acked:
    /// `(session_id, canonical name)`. See [`TerminalClient::set_on_session_rename`].
    type OnSessionRename = Arc<dyn Fn(&str, &str) + Send + Sync>;

    /// Manages a WebSocket connection to the server with auto-reconnection.
    ///
    /// Usage:
    /// ```ignore
    /// let (client, rx) = TerminalClient::new("https://server", "token");
    /// let cancel = CancellationToken::new();
    /// // Clone `client.tx()` to send messages from other tasks.
    /// client.run(rx, cancel, |msg| { /* handle incoming */ }).await?;
    /// ```
    pub struct TerminalClient {
        server_url: String,
        device_token: String,
        /// This omtc's device_id, used as `scope_id` when signing
        /// `(scope=device, field=name)` entries in response to a
        /// `TypeDeviceRenameRequest` from omts (Sprint 2 B3). Empty string
        /// disables the handler.
        self_device_id: String,
        /// True ONLY for un-relayed direct TCP/WS viewer sockets where the
        /// client may connect in TOFU mode before knowing this device's SHA256
        /// fingerprint (`direct_<addr>` wire device_id).
        allow_direct_tofu: bool,
        takeover: bool,
        tx: mpsc::Sender<TerminalMessage>,
        /// Reverse-reconciliation snapshots travel on their own bounded
        /// channel, not the general message queue. A snapshot is a state
        /// observation, not a message: it must never be handed to a later
        /// connection than the one it was collected for (a stale snapshot
        /// applied to a new connection marks live sessions `lost`). Each
        /// snapshot is tagged with [`Self::snapshot_generation`] at
        /// collection time; the write pump drops tags from a previous
        /// connection, and `run` drains the channel at every connect.
        reconcile_tx: mpsc::Sender<(u64, omt_common::reconcile::ReconcilePayload)>,
        reconcile_rx: std::sync::Mutex<
            Option<mpsc::Receiver<(u64, omt_common::reconcile::ReconcilePayload)>>,
        >,
        /// Monotonic connection generation: bumped when an attempt starts
        /// and again when its handshake completes. Snapshots tagged with an
        /// older value are stale — a collection that straddles either point
        /// is invalidated rather than stamped with the new tag.
        snapshot_gen: Arc<std::sync::atomic::AtomicU64>,
        auth_handler: Option<Arc<std::sync::Mutex<AuthHandler>>>,
        /// Optional one-shot signal fired after a visitor successfully completes
        /// `authorized_keys` / reconnect-token authentication on this connection.
        /// Used by Tailscale DERP tunnels so P2P candidate gathering and socket
        /// allocation NEVER run for unauthenticated peers.
        on_visitor_authorized: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
        key_store: Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: Arc<std::sync::Mutex<ReconnectTokenManager>>,
        /// In-flight chunked file transfers (uploads + downloads) keyed by
        /// transfer_id. Drops on every reconnect — chunked transfers do NOT
        /// survive a WS blip. The store lives on `TerminalClient`, but
        /// `connect_once` calls `drop_all` at the end of every iteration:
        /// in-flight uploads have their `.partial` files unlinked; downloads
        /// have their `cancelled` flag flipped (sender task will exit on the
        /// next iteration). Resume-across-reconnect is a non-goal for the v1
        /// spec — the protobuf has no `resume_offset` field.
        transfer_store: Arc<crate::file_transfer::TransferStore>,
        /// Per-process registry of authorized user pubkeys for #66 rename
        /// intents. Populated at TYPE_AUTH time from `AuthBody.user_pubkey_raw`
        /// (browser → omtc), checked by `device_rename` / `session_rename`
        /// when verifying a `RenameIntentBody`. Survives across sessions
        /// because multi-observer browsers all share one omtc; a per-session
        /// scoping would require either pubkey-per-session bookkeeping or
        /// multi-session-key plumbing, both of which yield no additional
        /// security against a JWT-anchored attacker.
        trusted_users: crate::trusted_users::TrustedUserPubkeys,
        /// Replay cache for signed-intent nonces (issue #184 N5): every
        /// accepted intent's nonce is recorded; a verbatim replay inside
        /// the ±300 s issued_at window is rejected.
        intent_nonces: crate::intent_nonce_cache::IntentNonceCache,
        /// `true` ⇒ omtc rejects rename requests that arrive without a
        /// signed intent envelope. This is the default for public builds.
        /// Tests can call `set_enforce_rename_intent(false)` to exercise the
        /// legacy unsigned grace path.
        enforce_rename_intent: bool,
        /// Multi-node (#197 §4): directed reconnect state set by a
        /// `reconnect_hint` frame — the NEXT connect goes to
        /// `<base>/n<node_id>/ws/client` instead of the deployment base.
        /// The node segment lives only here (never persisted); 3 failed
        /// attempts or 30s without success falls back to the base URL
        /// (the sub-path has no LB failover — omtc must bail out itself
        /// or the hint aims at a dead node and the device stays offline).
        directed_node: Arc<std::sync::Mutex<Option<DirectedReconnect>>>,
        /// App-layer hook fired after a session rename has been signed and
        /// acked: `(session_id, canonical name)`. `omtc terminal` wires this
        /// to the pty-holder's `set_name` so `omtc ls` can show browser-set
        /// names. Optional — unset in tests and when no holder is attached.
        on_session_rename: Option<OnSessionRename>,
        /// #208 P2P data plane: per-viewer channel orchestration. The
        /// runtime lives across reconnects (channels are independent of the
        /// WS), but `connect_once` resets it every iteration — a transport
        /// replacement changes the conn_epoch component of the channel
        /// binding tuple (design §5.5) and viewers renegotiate anyway.
        p2p: std::sync::Arc<crate::p2p::P2pRuntime>,
        /// Inject receiver for ciphertext frames arriving on P2P channels;
        /// merged into the WS read loop (§5.2: two producers, one
        /// decrypt/dispatch path). Behind an async Mutex so reconnect
        /// iterations can re-arm the same receiver (single read loop at a
        /// time, select-cancellation releases the guard).
        p2p_inject: std::sync::Arc<tokio::sync::Mutex<mpsc::Receiver<crate::p2p::P2pInbound>>>,
        /// Device-side WS-ingress flood guard (frame-rate dam + violation
        /// budget). Lives on the client — NOT reset by `connect_once`: the
        /// buckets refill on their own, and a peer that reconnects to flood
        /// again pays the reconnect backoff each round. P2P-injected frames
        /// never feed it (own devices, source-gated + watermarked).
        ingress: crate::ingress::IngressGuard,
        /// Timestamps of recent reconnect_hint-driven clean exits (rate
        /// gate): a hostile relay can drip hints to force immediate
        /// reconnects, resetting the backoff and refilling the ingress dam
        /// every time. More than HINT_MAX_PER_WINDOW within HINT_WINDOW
        /// applies the normal backoff sleep before reconnecting.
        hint_exits: std::sync::Mutex<Vec<std::time::Instant>>,
        /// #28: Some(code) right after a handshake was EXPLICITLY denied
        /// with `X-OMT-Error: account_inactive|device_inactive` on a 403
        /// (code read from the header, never a phrase). The connect loop
        /// takes it to enter the inactive cooldown ladder instead of the
        /// ordinary reconnect backoff; cleared on any successful connect.
        inactive_denial: std::sync::Mutex<Option<&'static str>>,
        /// #28: the denial code of the CURRENT cooldown episode (set when
        /// the ladder starts, cleared on a successful connect). The
        /// takeover-deadline path reads this to convert a parked
        /// handshake window into a real stop (marker + INACTIVE).
        inactive_episode_code: std::sync::Mutex<Option<&'static str>>,
        /// #28: remaining cooldown budget for the CURRENT inactive
        /// episode (1+5+15+60min ladder ≈ 81min total). None = not in an
        /// inactive episode. When the budget is exhausted, the NEXT
        /// explicit denial exits the transport (marker file, typed exit)
        /// instead of retrying. A successful connect resets it.
        inactive_budget: std::sync::Mutex<Option<std::time::Duration>>,
        /// #28: set just before the transport returns because the
        /// inactive denial persisted past the cooldown budget. The
        /// foreground entry checks this to write the stop marker and exit
        /// cleanly (no crash report).
        inactive_exit_code: std::sync::Mutex<Option<&'static str>>,
        /// Timestamp when the most recent relay WS handshake completed; used to
        /// reset reconnect backoff after a healthy connection (>= 30s uptime)
        /// regardless of the disconnect error phrasing (issue #10 #1).
        last_connected_at: std::sync::Mutex<Option<std::time::Instant>>,
        /// #622 P3: WS-leg proxy mode + custom URL, injected once from
        /// client.conf at transport start (`set_ws_proxy`). Every mode is
        /// re-resolved inside `connect_once` (follow/system read the env
        /// there), matching the 4.2.31 first cut.
        ws_proxy_mode: Option<crate::config::WsProxyMode>,
        ws_proxy_url: Option<String>,
    }

    /// State of a `reconnect_hint`-directed reconnect attempt.
    struct DirectedReconnect {
        node_id: u16,
        hint_at: std::time::Instant,
        failures: u32,
    }

    impl DirectedReconnect {
        fn expired(&self) -> bool {
            self.failures >= 3 || self.hint_at.elapsed() >= std::time::Duration::from_secs(30)
        }
    }

    #[derive(Clone)]
    pub struct SessionStateCleaner {
        key_store: Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: Arc<std::sync::Mutex<ReconnectTokenManager>>,
        transfer_store: Arc<crate::file_transfer::TransferStore>,
    }

    /// Generation snapshot of one sid's crypto state. A DELAYED cleanup
    /// (see `schedule_delayed_session_cleanup` in omtc) captures this before
    /// sleeping; at fire time it must still match, otherwise the sid was
    /// re-created in the meantime and the state now belongs to a NEW
    /// generation that must survive.
    #[derive(Clone, PartialEq, Debug, Default)]
    pub struct SessionStateFingerprint {
        key: Option<[u8; 32]>,
        token: Option<[u8; 32]>,
    }

    impl SessionStateCleaner {
        pub fn cleanup_session_state(&self, session_id: &str) {
            cleanup_session_crypto_state(session_id, &self.key_store, &self.reconnect_mgr);
            self.transfer_store.request_cancel_session(session_id);
        }

        pub fn session_state_fingerprint(&self, session_id: &str) -> SessionStateFingerprint {
            let key = self.key_store.lock().unwrap().key_fingerprint(session_id);
            let token = self
                .reconnect_mgr
                .lock()
                .unwrap()
                .token_fingerprint(session_id);
            SessionStateFingerprint { key, token }
        }

        /// Remove the session's crypto state only if it is STILL the state
        /// captured in `expected` — a re-created session's key/token (new
        /// generation) is left alone. The comparison and the removal share
        /// one critical section (same lock order as
        /// [`Self::cleanup_session_state`]) so a state swap between the
        /// check and the delete can never slip through.
        pub fn cleanup_session_state_if_unchanged(
            &self,
            session_id: &str,
            expected: &SessionStateFingerprint,
        ) {
            let stale = {
                // Same lock order as `cleanup_session_crypto_state`.
                let mut key_store = self.key_store.lock().unwrap();
                let mut reconnect_mgr = self.reconnect_mgr.lock().unwrap();
                let stale = key_store.key_fingerprint(session_id) != expected.key
                    || reconnect_mgr.token_fingerprint(session_id) != expected.token;
                if !stale {
                    key_store.remove(session_id);
                    reconnect_mgr.remove(session_id);
                }
                stale
            };
            if stale {
                tracing::debug!(
                    "skip stale crypto cleanup for session {}: state was replaced (new generation)",
                    session_id
                );
            }
        }
    }

    fn cleanup_session_crypto_state(
        session_id: &str,
        key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: &Arc<std::sync::Mutex<ReconnectTokenManager>>,
    ) {
        key_store.lock().unwrap().remove(session_id);
        reconnect_mgr.lock().unwrap().remove(session_id);
    }

    fn close_code_exits_cleanly(code: tungstenite::protocol::frame::coding::CloseCode) -> bool {
        matches!(
            code,
            tungstenite::protocol::frame::coding::CloseCode::Library(4002)
        )
    }

    /// Post-decode flow control for one inbound binary frame (WS or P2P
    /// channel — §5.2: two producers, one dispatch path).
    enum FrameFlow {
        /// Delivered (or handled internally); keep the loop running.
        Forward,
        /// Clean exit requested (handoff).
        HandoffExit,
        /// Directed reconnect to another node (#197).
        Reconnect(u16),
        /// Ingress breaker tripped — drop the connection. The read loop
        /// turns this into a transport error whose text deliberately avoids
        /// the "read error"/"stream ended" substrings, so `run()` escalates
        /// the backoff instead of resetting it.
        Breaker,
    }

    /// Error-string prefix marking an ingress-breaker trip surfaced through
    /// the frame pipeline.
    const TRIP_ERR: &str = "ingress breaker tripped";

    /// Error-string prefix marking an error that is NOT a fresh peer
    /// violation and must not spend the violation budget when it surfaces
    /// through the frame pipeline's Err arm. Two cases: the protocol
    /// violation was already counted at its origin site (the residual is a
    /// local failure, e.g. the rejection reply hit a full queue), or the
    /// failure is purely local to begin with (reply-queue backpressure).
    const NO_COUNT_ERR: &str = "ingress violation not counted: ";

    /// A WS-side decrypt failure naming a REPLAYED frame: omta's P2P
    /// fallback legitimately re-sends unacked ciphertext over the relay, and
    /// the device has already watermarked those frames — a normal protocol
    /// event that must NOT spend the violation budget.
    ///
    /// Anchored with `starts_with` on the error's first bytes: the generic
    /// decrypt wrapper prepends the header's attacker-controlled sid, so a
    /// plain `contains` would let a sid like "replayed frame ..." spoof the
    /// exemption. Only the dedicated mapping below (variant `ReplayedFrame`,
    /// emitted WITHOUT the sid prefix) can produce a string starting with
    /// this marker.
    fn is_p2p_fallback_replay(err: &str) -> bool {
        err.starts_with("replayed frame from sender_id=")
    }

    /// Count one protocol violation for the ingress breaker. WS-origin
    /// frames only (`ws_origin=false` never counts — P2P ingress is out of
    /// the breaker's scope). Logs through the per-window verdict so a flood
    /// cannot turn into a per-frame warn storm. Returns true when the
    /// breaker tripped: the caller must abort with `Err(TRIP_ERR...)`.
    fn note_ingress_violation(
        ingress: &crate::ingress::IngressGuard,
        ws_origin: bool,
        what: &str,
    ) -> bool {
        if !ws_origin {
            return false;
        }
        match ingress.record_violation() {
            crate::ingress::ViolationVerdict::Allowed => {
                tracing::warn!("{}", what);
                false
            }
            crate::ingress::ViolationVerdict::LogSuppressed => {
                tracing::debug!("{} (violation log budget spent this window)", what);
                false
            }
            crate::ingress::ViolationVerdict::Trip => {
                tracing::warn!("{} — {}", what, TRIP_ERR);
                true
            }
        }
    }

    /// reconnect_hint rate gate: more than this many hint-driven reconnects
    /// within the window applies the escalating backoff (hostile-relay
    /// defense — see `hint_exits`).
    const HINT_MAX_PER_WINDOW: usize = 5;
    const HINT_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

    impl TerminalClient {
        /// Create a new client. Returns the client and the outgoing message receiver,
        /// which must be passed to `run()`.
        pub fn new(
            server_url: &str,
            device_token: &str,
        ) -> (Self, mpsc::Receiver<TerminalMessage>) {
            let (tx, rx) = mpsc::channel(256);
            // Small bounded channel: a long disconnect may leave a few
            // stale snapshots queued, and `connect_once` drains them all
            // before the connect-time snapshot is queued. Capacity > 1 so a
            // late stale item cannot occupy the only slot and squeeze out
            // that fresh snapshot.
            let (reconcile_tx, reconcile_rx) = mpsc::channel(4);
            let key_store = Arc::new(std::sync::Mutex::new(SessionKeyStore::new(
                Duration::from_secs(3600),
            )));
            let (p2p, p2p_inject_rx) = crate::p2p::P2pRuntime::new(tx.clone(), key_store.clone());
            (
                Self {
                    server_url: server_url.trim_end_matches('/').to_string(),
                    device_token: device_token.to_string(),
                    self_device_id: String::new(),
                    allow_direct_tofu: false,
                    takeover: false,
                    tx,
                    reconcile_tx,
                    reconcile_rx: std::sync::Mutex::new(Some(reconcile_rx)),
                    snapshot_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    auth_handler: None,
                    on_visitor_authorized: Arc::new(std::sync::Mutex::new(None)),
                    key_store,
                    reconnect_mgr: Arc::new(std::sync::Mutex::new(ReconnectTokenManager::new(
                        Duration::from_secs(300),
                    ))),
                    transfer_store: Arc::new(crate::file_transfer::TransferStore::new()),
                    trusted_users: crate::trusted_users::TrustedUserPubkeys::new(),
                    intent_nonces: crate::intent_nonce_cache::IntentNonceCache::new(),
                    enforce_rename_intent: true,
                    directed_node: Arc::new(std::sync::Mutex::new(None)),
                    on_session_rename: None,
                    p2p: Arc::new(p2p),
                    p2p_inject: Arc::new(tokio::sync::Mutex::new(p2p_inject_rx)),
                    ingress: crate::ingress::IngressGuard::new(),
                    hint_exits: std::sync::Mutex::new(Vec::new()),
                    inactive_denial: std::sync::Mutex::new(None),
                    inactive_episode_code: std::sync::Mutex::new(None),
                    inactive_budget: std::sync::Mutex::new(None),
                    inactive_exit_code: std::sync::Mutex::new(None),
                    last_connected_at: std::sync::Mutex::new(None),
                    ws_proxy_mode: None,
                    ws_proxy_url: None,
                },
                rx,
            )
        }

        /// gitea#8 F09: the shared key-store handle for dispatch-side
        /// viewer-identity checks (SnapshotRequestV2 validation).
        pub fn key_store_handle(&self) -> Arc<std::sync::Mutex<SessionKeyStore>> {
            self.key_store.clone()
        }

        /// Toggle #66 enforcement of the signed rename-intent envelope.
        /// When `true`, omtc rejects rename requests without `RenameIntentBody`
        /// with status=2 MISSING_INTENT. When `false`, legacy unsigned
        /// requests are accepted with `deprecated_unsigned: true` in the ack
        /// for focused migration tests.
        pub fn set_enforce_rename_intent(&mut self, v: bool) {
            self.enforce_rename_intent = v;
        }

        /// Register the app-layer hook for session renames. Fired after a
        /// successful sign+ack for both the signed-intent and the legacy
        /// unsigned path, with `(session_id, canonical name)`.
        pub fn set_on_session_rename(&mut self, f: OnSessionRename) {
            self.on_session_rename = Some(f);
        }

        /// Enable takeover mode: disconnect any existing client for this device.
        pub fn set_takeover(&mut self, v: bool) {
            self.takeover = v;
        }

        /// Set this omtc's `device_id`, used as `scope_id` when signing the
        /// `(scope=device, field=name)` entry in response to a
        /// `TypeDeviceRenameRequest` (Sprint 2 B3). If left unset, the handler
        /// returns status=1 "device id unknown".
        pub fn set_self_device_id(&mut self, device_id: &str) {
            self.self_device_id = device_id.to_string();
        }

        /// Allow `direct_*` TOFU offer `device_id`s on this link (used strictly
        /// for un-relayed direct viewer WebSocket connections).
        pub fn set_allow_direct_tofu(&mut self, allow: bool) {
            self.allow_direct_tofu = allow;
        }

        /// P2P opt-out (#208 §5): forwards to the shared runtime, so a
        /// running transport flips behavior without reconnecting.
        pub fn set_stun_domain(&self, domain: Option<String>) {
            if let Some(domain) = domain {
                self.p2p.set_stun_domain(domain);
            }
        }

        pub fn set_p2p_enabled(&self, on: bool) {
            self.p2p.set_enabled(on);
        }

        /// File-transfer size caps in bytes (0 = unlimited), from client.conf.
        /// Applied to transfers negotiated after this call.
        pub fn set_file_size_limits(&self, upload_limit: u64, download_limit: u64) {
            self.transfer_store.set_limits(upload_limit, download_limit);
        }

        /// #622 P3: inject the client.conf WS-proxy settings. Called once at
        /// transport start; `connect_once` re-resolves on every iteration.
        pub fn set_ws_proxy(
            &mut self,
            mode: Option<crate::config::WsProxyMode>,
            url: Option<String>,
        ) {
            self.ws_proxy_mode = mode;
            self.ws_proxy_url = url;
        }

        /// Set the identity key for E2E authentication.
        /// If not set, the client operates without E2E encryption.
        pub fn set_auth_handler(&mut self, handler: AuthHandler) {
            self.auth_handler = Some(Arc::new(std::sync::Mutex::new(handler)));
        }

        /// Register a one-shot callback notified once this viewer completes
        /// visitor authentication (`TypeAuth` or `TypeRekey`).
        pub fn set_on_visitor_authorized(&mut self, tx: tokio::sync::oneshot::Sender<()>) {
            *self.on_visitor_authorized.lock().unwrap() = Some(tx);
        }

        /// Run one viewer connection already upgraded to WebSocket. Only
        /// the end-to-end handshake and viewer frames can reach session I/O.
        pub async fn run_viewer<S>(
            &self,
            stream: tokio_tungstenite::WebSocketStream<S>,
            rx: mpsc::Receiver<TerminalMessage>,
            cancel: &CancellationToken,
            on_message: impl Fn(TerminalMessage) + Send + Sync + 'static,
        ) -> Result<(), String>
        where
            S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        {
            let reconcile_rx = self
                .reconcile_rx
                .lock()
                .unwrap()
                .take()
                .ok_or("viewer connection has already run")?;
            let file_connection = self.transfer_store.connection_scope(cancel);
            self.run_ws_transport(
                stream,
                file_connection.token(),
                Arc::new(tokio::sync::Mutex::new(rx)),
                Arc::new(tokio::sync::Mutex::new(reconcile_rx)),
                Arc::new(on_message),
                TransportPeer::Viewer,
            )
            .await
        }

        /// Returns a sender handle for queuing outgoing messages.
        /// This can be cloned and shared across tasks.
        pub fn sender(&self) -> mpsc::Sender<TerminalMessage> {
            self.tx.clone()
        }

        /// Sender for reverse-reconciliation snapshots. Producers must tag
        /// each snapshot with the generation observed *before* they collect
        /// the holder state; the write pump drops tags from a connection
        /// that has since been replaced.
        pub fn reconcile_sender(
            &self,
        ) -> mpsc::Sender<(u64, omt_common::reconcile::ReconcilePayload)> {
            self.reconcile_tx.clone()
        }

        /// Current connection generation. Read it before collecting a
        /// snapshot, then send `(generation, snapshot)`; a reconnect during
        /// collection invalidates the snapshot instead of letting it flow
        /// into the new connection.
        pub fn snapshot_generation(&self) -> Arc<std::sync::atomic::AtomicU64> {
            self.snapshot_gen.clone()
        }

        pub fn session_state_cleaner(&self) -> SessionStateCleaner {
            SessionStateCleaner {
                key_store: self.key_store.clone(),
                reconnect_mgr: self.reconnect_mgr.clone(),
                transfer_store: self.transfer_store.clone(),
            }
        }

        pub fn cleanup_session_state(&self, session_id: &str) {
            cleanup_session_crypto_state(session_id, &self.key_store, &self.reconnect_mgr);
        }

        /// Queue a message to be sent to the server.
        pub async fn send(&self, msg: TerminalMessage) -> Result<(), String> {
            self.tx.send(msg).await.map_err(|e| format!("send: {}", e))
        }

        /// Run the WebSocket connection loop with auto-reconnection.
        ///
        /// `rx` is the receiver half returned from `new()`. It is consumed here.
        /// `on_message` is called synchronously for each message received from the server.
        /// Blocks until `cancel` is cancelled or a clean server-initiated exit occurs.
        pub async fn run(
            &self,
            rx: mpsc::Receiver<TerminalMessage>,
            cancel: CancellationToken,
            on_message: impl Fn(TerminalMessage) + Send + Sync + 'static,
            on_connect: impl Fn() + Send + Sync + 'static,
        ) -> Result<(), String> {
            let on_message = Arc::new(on_message);
            let on_connect = Arc::new(on_connect);
            let rx = Arc::new(tokio::sync::Mutex::new(rx));
            let reconcile_rx = Arc::new(tokio::sync::Mutex::new(
                self.reconcile_rx
                    .lock()
                    .unwrap()
                    .take()
                    .expect("TerminalClient::run takes the reconcile receiver only once"),
            ));
            let mut backoff = std::time::Duration::from_secs(1);
            const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

            // Once-per-minute stale-entry sweep for the chunked file-transfer
            // store. Defends against any state leaked when a sender task
            // crashes between the upload-finalize rename and the state-entry
            // removal. Eviction threshold is `TRANSFER_STALE_AFTER` (5 min).
            let sweep_store = self.transfer_store.clone();
            let sweep_cancel = cancel.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = interval.tick() => {
                            let store = sweep_store.clone();
                            // Busy lanes retry on the next tick; no runtime
                            // thread waits for an upload's filesystem lock.
                            if sweep_store.enqueue_work(Box::new(move || store.sweep_stale())).is_err() {
                                tracing::debug!("file transfer sweep deferred: lane busy");
                            }
                        },
                        _ = sweep_cancel.cancelled() => return,
                    }
                }
            });

            loop {
                if cancel.is_cancelled() {
                    return Ok(());
                }

                // Multi-node: a reconnect_hint sets a directed node for the
                // next connect. Bail out to the base URL after 3 failures or
                // 30s — the /n<id>/ sub-path has no LB failover.
                let directed = {
                    let mut guard = self.directed_node.lock().unwrap();
                    match guard.as_mut() {
                        Some(state) if state.expired() => {
                            tracing::warn!(
                                "ws: directed reconnect to node {} gave up after {} failure(s) in {:?} — falling back to the base URL",
                                state.node_id,
                                state.failures,
                                state.hint_at.elapsed()
                            );
                            *guard = None;
                            None
                        }
                        Some(state) => Some(state.node_id),
                        None => None,
                    }
                };

                // Each attempt is a new generation: snapshots collected for
                // the previous connection (or for an attempt that never
                // completed its handshake) are stale from here on.
                *self.last_connected_at.lock().unwrap() = None;
                self.snapshot_gen
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                match self
                    .connect_once(
                        &cancel,
                        rx.clone(),
                        reconcile_rx.clone(),
                        on_message.clone(),
                        on_connect.clone(),
                        directed,
                    )
                    .await
                {
                    Ok(()) => {
                        // A reconnect_hint-driven exit must LOOP — the
                        // directed reconnect happens on the next iteration
                        // (immediately: no backoff sleep). Handoff and cancel
                        // exit for real. Review P0-1: returning here let the
                        // whole process exit on a hint, permanently offlining
                        // devices whose autostart does not restart clean
                        // exits (Linux @reboot cron, Windows RestartOnFailure).
                        if self.directed_node.lock().unwrap().is_some() {
                            // Rate gate: a hostile relay can drip hints to
                            // force immediate reconnects — every one resets
                            // the backoff AND refills a fresh ingress dam.
                            // Past the window budget, reconnect like any
                            // other failure (escalating backoff sleep).
                            let now = std::time::Instant::now();
                            let hinted_flood = {
                                let mut hints = self.hint_exits.lock().unwrap();
                                hints.retain(|t| now.duration_since(*t) < HINT_WINDOW);
                                let flood = hints.len() >= HINT_MAX_PER_WINDOW;
                                if !flood {
                                    hints.push(now);
                                }
                                flood
                            };
                            if hinted_flood {
                                let sleep_dur = omt_common::reconnect::jitter_backoff(backoff);
                                tracing::warn!(
                                    "ws: reconnect_hint flood (>{} in {:?}) — applying backoff {:?} before reconnect",
                                    HINT_MAX_PER_WINDOW,
                                    HINT_WINDOW,
                                    sleep_dur
                                );
                                tokio::select! {
                                    _ = tokio::time::sleep(sleep_dur) => {}
                                    _ = cancel.cancelled() => return Ok(()),
                                }
                                backoff = std::cmp::min(backoff * 2, MAX_BACKOFF);
                            } else {
                                backoff = std::time::Duration::from_secs(1);
                            }
                            continue;
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        if directed.is_some() {
                            let mut guard = self.directed_node.lock().unwrap();
                            if let Some(state) = guard.as_mut() {
                                state.failures += 1;
                            }
                        }
                        // #28: an EXPLICIT denial (X-OMT-Error on a 403
                        // handshake) is not a network problem — the agent
                        // was told, machine-readably, that its account (or
                        // device) is inactive. Run the cooldown ladder
                        // instead of the reconnect backoff: 60s-granularity
                        // probes under a total 1+5+15+60min budget, so a
                        // user who recovers the account is picked back up
                        // within a minute; once the budget is spent the
                        // next denial exits the transport for good (the
                        // foreground layer writes the stop marker).
                        let denial = self.inactive_denial.lock().unwrap().take();
                        if let Some(code) = denial {
                            // Lock ONCE and scope it before any await —
                            // re-locking the same Mutex inside the match
                            // deadlocks on the very first denial (codex
                            // impl review P1).
                            let exhausted = {
                                let mut budget = self.inactive_budget.lock().unwrap();
                                let remaining =
                                    budget.get_or_insert(std::time::Duration::from_secs(81 * 60));
                                if remaining.is_zero() {
                                    true
                                } else {
                                    let slice = std::cmp::min(
                                        *remaining,
                                        std::time::Duration::from_secs(60),
                                    );
                                    *remaining -= slice;
                                    false
                                }
                            };
                            *self.inactive_episode_code.lock().unwrap() = Some(code);
                            if exhausted {
                                tracing::error!(
                                    "ws: server still denies this agent ({code}) after the full cooldown budget — stopping. Run `omtc resume` after the account is reactivated."
                                );
                                *self.inactive_exit_code.lock().unwrap() = Some(code);
                                return Err(format!(
                                    "explicit denial persisted past cooldown ({code})"
                                ));
                            }
                            tracing::warn!(
                                "ws: server denied this agent ({code}); cooling down (probing every 60s — the account being reactivated is picked up automatically)"
                            );
                            tokio::select! {
                                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                                _ = cancel.cancelled() => return Ok(()),
                            }
                            continue;
                        }
                        // Reset backoff after a healthy connection (>=30s uptime)
                        // or clean established-stream read errors so a stale 30s
                        // backoff does not stick after days of uptime (issue #10 #1).
                        let healthy_uptime = self
                            .last_connected_at
                            .lock()
                            .unwrap()
                            .take()
                            .is_some_and(|at| at.elapsed() >= std::time::Duration::from_secs(30));
                        if healthy_uptime || e.contains("read error") || e.contains("stream ended") {
                            backoff = std::time::Duration::from_secs(1);
                        }
                        let sleep_dur = omt_common::reconnect::jitter_backoff(backoff);
                        tracing::warn!("ws: connection lost: {}, reconnecting in {:?}", e, sleep_dur);
                        tokio::select! {
                            _ = tokio::time::sleep(sleep_dur) => {}
                            _ = cancel.cancelled() => return Ok(()),
                        }
                        backoff = std::cmp::min(backoff * 2, MAX_BACKOFF);
                    }
                }
            }
        }

        /// Gate one P2P-channel frame against its channel's (session,
        /// viewer) binding, its attempt's generation, and the viewer→omtc
        /// business-type allowlist (#210 S3), then run the exact WS-frame
        /// path. Rejections never advance the recv watermark and never
        /// reach the control plane: the raw dispatch below also serves
        /// omts-only plaintext frames (handoff, reconnect_hint, p2p
        /// revocation), and a viewer holding the shared session key can
        /// mint valid ciphertext for any type — kv>0 alone is not a
        /// boundary. The generation check (r3 #4) is what closes the
        /// "queued before revoke, consumed after" window: once the attempt
        /// lost its slot, frames it already queued are dead bytes.
        async fn process_p2p_inbound(
            &self,
            inbound: &crate::p2p::P2pInbound,
            on_message: &Arc<dyn Fn(TerminalMessage) + Send + Sync>,
            cancel: &CancellationToken,
            file_fwd: &mpsc::Sender<TerminalMessage>,
        ) -> FrameFlow {
            if !self.p2p.generation_is_current_pub(
                &inbound.session_id,
                inbound.viewer,
                inbound.generation,
            ) || !self
                .p2p
                .inbound_lease_alive(&inbound.session_id, inbound.viewer)
                || !crate::p2p_inbound_gate_allows(
                    &inbound.bytes,
                    &inbound.session_id,
                    inbound.viewer,
                )
            {
                crate::note_p2p_inbound_rejection(
                    &inbound.session_id,
                    inbound.viewer,
                    &inbound.bytes,
                );
                return FrameFlow::Forward;
            }
            self.process_binary_frame(
                &inbound.bytes,
                on_message,
                cancel,
                Some((self.p2p.as_ref(), inbound.viewer, inbound.generation)),
                file_fwd,
            )
            .await
        }

        /// Decrypt/dispatch one inbound ciphertext frame and run the
        /// post-decode policy (handoff/reconnect/P2P control interception/
        /// app forward). Serves the WS read loop; the P2P channel inject
        /// path reaches it only through `process_p2p_inbound`'s source
        /// gate (#210 S3) so the two producers still cannot diverge in
        /// decrypt/dispatch behavior. `p2p_provenance` (batch 3b §5.6
        /// closure 1) carries the channel's (runtime, viewer, generation)
        /// down to the recv-watermark commit, where the clearance is
        /// re-validated under one p2p.inner hold; WS frames pass None.
        #[allow(clippy::too_many_arguments)]
        async fn process_binary_frame(
            &self,
            data: &[u8],
            on_message: &Arc<dyn Fn(TerminalMessage) + Send + Sync>,
            cancel: &CancellationToken,
            p2p_provenance: Option<(&crate::p2p::P2pRuntime, u32, u64)>,
            file_fwd: &mpsc::Sender<TerminalMessage>,
        ) -> FrameFlow {
            // R2 root-cause fix (issue #15): the E2E anti-replay screen now
            // runs at frame entry as a CONTIGUOUS-PREFIX gate. The old
            // max-seen check let an out-of-order frame (a P2P negotiation
            // SIGNAL that overtook relay-blocked input) push the highest-
            // seen watermark past a still-missing prefix; every later
            // delivery of that prefix was then discarded as a replay —
            // unhealable input loss. The gate parks non-contiguous
            // ciphertext frames and advances the watermark only over a
            // contiguous prefix (plus attested control-frame holes), so a
            // retained prefix can always catch up once its transport
            // unblocks, and P2P ACKs now confirm a contiguous prefix. Wire
            // format is unchanged — a pure receive-side algorithm upgrade;
            // against a pre-gate sender this end is no worse off than the
            // max-seen check was.
            //
            // Parked frames re-enter through this same queue as whole
            // ciphertext frames, so every release keeps the full per-frame
            // pipeline (early returns, error accounting) unchanged.
            // Queue slot: (whole frame bytes, P2P source tag, gate-screened,
            // admission-junk).
            type QueuedFrame<'a> = (Cow<'a, [u8]>, Option<(u32, u64)>, bool, bool);
            let mut queue: VecDeque<QueuedFrame<'_>> = VecDeque::new();
            queue.push_back((
                Cow::Borrowed(data),
                p2p_provenance.map(|(_, viewer, generation)| (viewer, generation)),
                false,
                false,
            ));
            // verify10 P2-2 / verify11 F5: relay-path frames keep flowing
            // when no P2P channel task runs (fallback / negotiation) —
            // nudge an ack for the session this batch belongs to
            // (throttled inside). The nudge is armed only by frames that
            // actually DISPATCHED (junk never enters the gate's books,
            // so it must not spend the throttle slot).
            let mut ack_nudge: Option<(String, u32)> = None;
            let mut batch_hdr: Option<(String, u32)> = None;
            while let Some((frame, tag, screened, junk)) = queue.pop_front() {
                if !screened {
                    let (header, hdr_bytes, body) = match decode_frame_parts(&frame) {
                        Ok(parts) => parts,
                        Err(_) => {
                            // Undecodable: it cannot join a seq stream. Let
                            // the screened path emit the canonical decode
                            // error and violation accounting.
                            queue.push_front((frame, tag, true, true));
                            continue;
                        }
                    };
                    // issue #16 W6-01: an encrypted frame claiming omtc's
                    // own sender number wants the same `sender_id || seq`
                    // nonce space as omtc's outbound stream under the
                    // session key. Dropped here — before the gate's books
                    // and the admission decrypt, and without spending a
                    // violation. Parked/released frames re-enter already
                    // screened, so a dropped frame never comes back.
                    if header.kv > 0 && header.sender_id == 0 {
                        crate::note_reserved_sender_id_drop(
                            &header.sid,
                            header.seq,
                            header.r#type,
                        );
                        continue;
                    }
                    if header.kv > 0 {
                        if !crate::e2e_crypto::frame_nonce_matches(body, header.sender_id, header.seq) {
                            continue;
                        }
                        batch_hdr = Some((header.sid.clone(), header.sender_id));
                        // Only the P2P negotiation SIGNAL must overtake the
                        // prefix without parking: it is the frame that
                        // builds the channel the missing prefix needs, so
                        // parking it behind a hole only that channel can
                        // fill would deadlock the negotiation. The Class B
                        // P2P controls (ack/state/grant) are listed too in
                        // case a peer ever encrypts them — they are tiny
                        // and never worth parking.
                        let bypass = matches!(
                            MsgType::try_from(header.r#type),
                            Ok(MsgType::TypeP2pSignal)
                                | Ok(MsgType::TypeP2pAck)
                                | Ok(MsgType::TypeViewerP2pAck)
                                | Ok(MsgType::TypeP2pState)
                                | Ok(MsgType::TypeP2pGrant)
                        );
                        let (verdict, freed) = {
                            let mut store = self.key_store.lock().unwrap();
                            store.recv_gate_screen(
                                &header.sid,
                                header.sender_id,
                                header.seq,
                                bypass,
                                &frame,
                                header.kv,
                                hdr_bytes,
                                body,
                                tag,
                            )
                        };
                        // `freed` frames are seq-tagged and ascending —
                        // whatever mix of below/above runs a screen pass
                        // produced (an abandon's prefix, a gap-fill's tail,
                        // a flush containing this very frame), MERGING by
                        // seq with this frame's own position gives the
                        // correct dispatch order (verify5 #1, verify7 F2).
                        let mut freed_iter = freed.into_iter().peekable();
                        match verdict {
                            ScreenVerdict::Replay => {
                                tracing::debug!(
                                    session_id = %header.sid,
                                    sender = header.sender_id,
                                    seq = header.seq,
                                    "e2e gate: replayed frame dropped"
                                );
                                // The ENTIRE released run dispatches even
                                // under a Replay verdict: these frames left
                                // the park inside this screen pass (an
                                // abandon's fold), and dropping any part of
                                // the run — the prefix at this frame's seq
                                // or the suffix above it — loses them for
                                // good (verify8 P1-1).
                                for (_, bytes, freed_tag) in freed_iter {
                                    queue.push_back((Cow::Owned(bytes), freed_tag, true, false));
                                }
                                continue;
                            }
                            // Parked: this frame waits in the gate, or is
                            // already inside the freed flush (ascending on
                            // its own).
                            ScreenVerdict::Parked => {
                                for (_, bytes, freed_tag) in freed_iter {
                                    queue.push_back((Cow::Owned(bytes), freed_tag, true, false));
                                }
                                continue;
                            }
                            // Pass/PassJunk: frames below this one first,
                            // this frame, then the rest of the freed run.
                            ScreenVerdict::Pass | ScreenVerdict::PassJunk => {
                                let this_junk =
                                    matches!(verdict, ScreenVerdict::PassJunk);
                                while freed_iter
                                    .peek()
                                    .is_some_and(|(fseq, _, _)| *fseq < header.seq)
                                {
                                    let (_, bytes, freed_tag) = freed_iter.next().unwrap();
                                    queue.push_back((Cow::Owned(bytes), freed_tag, true, false));
                                }
                                queue.push_back((frame, tag, true, this_junk));
                                for (_, bytes, freed_tag) in freed_iter {
                                    queue.push_back((Cow::Owned(bytes), freed_tag, true, false));
                                }
                                continue;
                            }
                        }
                    }
                    // Plaintext (kv == 0) frame: no seq stream to join.
                    queue.push_back((frame, tag, true, false));
                    continue;
                }
                // Gate-released frames awaiting dispatch: (seq, bytes, tag).
                type ReleasedFrame = (u64, Vec<u8>, Option<(u32, u64)>);
                let mut settled: Vec<ReleasedFrame> = Vec::new();
                let flow = self
                    .dispatch_screened_frame(
                        &frame,
                        on_message,
                        cancel,
                        tag,
                        junk,
                        file_fwd,
                        &mut settled,
                    )
                    .await;
                if !junk && decode_frame(&frame).is_ok_and(|(header, _)|
                    header.r#type != MsgType::TypeViewerP2pAck as i32)
                {
                    // The frame joined the books and its dispatch settled
                    // (either outcome — a failure mints a NACK that wants
                    // a ride): arm the ack nudge for this batch's session.
                    ack_nudge = batch_hdr.clone();
                }
                if !matches!(flow, FrameFlow::Forward) {
                    // The pipeline terminated (handoff / node reconnect /
                    // breaker) before the remaining frames could dispatch.
                    // The settled-released suffix AND every queued frame
                    // still holding a `pending` bookkeeping entry would
                    // strand there forever (a resend drops as a replay) —
                    // report them all as not-delivered instead: one
                    // resend admission + NACK each (verify10 P1-4; the
                    // ack-tick pending backstop remains the last resort
                    // for any path that still slips through).
                    let hdr = decode_frame_parts(&frame).ok().filter(|(h, _, _)| h.kv > 0);
                    if let Some((h, _, _)) = hdr {
                        let mut store = self.key_store.lock().unwrap();
                        for (rseq, _, _) in &settled {
                            store.note_dispatch_failed(&h.sid, h.sender_id, *rseq);
                        }
                    }
                    let leftover: Vec<_> = queue.drain(..).collect();
                    for (qframe, _, qscreened, qjunk) in &leftover {
                        if !*qscreened || *qjunk {
                            continue;
                        }
                        if let Ok((h, _, _)) = decode_frame_parts(qframe)
                            && h.kv > 0
                        {
                            let mut store = self.key_store.lock().unwrap();
                            store.note_dispatch_failed(&h.sid, h.sender_id, h.seq);
                        }
                    }
                    return flow;
                }
                for (_, bytes, freed_tag) in settled {
                    queue.push_back((Cow::Owned(bytes), freed_tag, true, false));
                }
            }
            if let Some((sid, viewer)) = ack_nudge {
                self.p2p.send_ack_throttled(&sid, viewer);
            }
            FrameFlow::Forward
        }

        /// Run one gate-screened (or plaintext/bypass) frame through the
        /// per-frame pipeline. `tag` rehydrates the (viewer, generation) the
        /// frame arrived on into the P2P provenance the pipeline branches
        /// on; `junk` marks a frame that failed the admission decrypt —
        /// its dispatch failures are never reported back to the gate.
        /// On a SUCCESSFUL dispatch the frame's seq is SETTLED into the
        /// gate (`ack_dispatch_done` — the watermark only ever advances
        /// over settled frames, verify9 #1), and the parked suffix the
        /// settle chain-released is appended to `settled` for the CALLER
        /// to dispatch (they are already marked pending inside the gate).
        #[allow(clippy::type_complexity)]
        // P2P hot path: per-frame pipeline context handed through in one
        // call — same rationale as `recv_gate_screen`.
        #[allow(clippy::too_many_arguments)]
        async fn dispatch_screened_frame(
            &self,
            frame: &[u8],
            on_message: &Arc<dyn Fn(TerminalMessage) + Send + Sync>,
            cancel: &CancellationToken,
            tag: Option<(u32, u64)>,
            junk: bool,
            file_fwd: &mpsc::Sender<TerminalMessage>,
            settled: &mut Vec<(u64, Vec<u8>, Option<(u32, u64)>)>,
        ) -> FrameFlow {
            let p2p_provenance =
                tag.map(|(viewer, generation)| (self.p2p.as_ref(), viewer, generation));
            let outcome = handle_incoming_frame(
                frame,
                &self.auth_handler,
                &self.key_store,
                &self.reconnect_mgr,
                &self.tx,
                &self.self_device_id,
                self.allow_direct_tofu,
                &self.transfer_store,
                &self.trusted_users,
                &self.intent_nonces,
                self.enforce_rename_intent,
                self.on_session_rename.as_ref(),
                cancel,
                &self.ingress,
                p2p_provenance,
                Some(&self.p2p),
                file_fwd,
            )
            .await;
            // verify9 #1 (settlement): the pipeline finished with this
            // frame — walk the watermark over it NOW (never before), and
            // take the chain-released parked suffix for the caller's
            // queue. Booked frames only: junk never entered the books,
            // and kv==0 plaintext has no seq stream.
            if !junk
                && outcome.is_ok()
                && let Ok((h, _, _)) = decode_frame_parts(frame)
                && h.kv > 0
            {
                let mut store = self.key_store.lock().unwrap();
                let released = store.ack_dispatch_done(&h.sid, h.sender_id, h.seq);
                settled.extend(released);
                // Fire post-auth P2P trigger ONLY after a real encrypted (kv > 0)
                // frame has decrypted & authenticated under a session key installed
                // by authorized_keys / reconnect-token verification.
                if store.key_fingerprint(&h.sid).is_some() {
                    drop(store);
                    if let Some(tx) = self.on_visitor_authorized.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                }
            }
            match outcome {
                Ok(Some(terminal_msg)) => {
                    if terminal_msg.msg_type == "handoff" {
                        tracing::info!("ws: received handoff, exiting cleanly");
                        return FrameFlow::HandoffExit;
                    }
                    if terminal_msg.msg_type == "reconnect_hint" && terminal_msg.node_id > 0 {
                        // Multi-node (#197 §5): drain/handoff — exit cleanly
                        // so `run` reconnects via the /n<id>/ sub-path.
                        tracing::info!(
                            "ws: reconnect_hint to node {}, reconnecting",
                            terminal_msg.node_id
                        );
                        return FrameFlow::Reconnect(terminal_msg.node_id as u16);
                    }
                    // #208: the four P2P control types terminate here —
                    // they are transport-internal and never reach the app.
                    match terminal_msg.msg_type.as_str() {
                        "p2p_signal" => {
                            use base64::Engine;
                            let blob = base64::engine::general_purpose::STANDARD
                                .decode(&terminal_msg.data)
                                .unwrap_or_default();
                            let runtime = self.p2p.clone();
                            let session_id = terminal_msg.session_id.clone();
                            let viewer = terminal_msg.sender_id;
                            let attempt = terminal_msg.attempt;
                            let req_id = terminal_msg.req_id.clone();
                            // Reserve the attempt slot SYNCHRONOUSLY (r3
                            // #3): a revoke/reset that lands before the
                            // spawned task's first poll must find a slot to
                            // invalidate, or the channel could be
                            // established after revocation.
                            if let Some(generation) = runtime.reserve_attempt(&session_id, viewer) {
                                tokio::spawn(async move {
                                    runtime
                                        .handle_signal(
                                            session_id, viewer, attempt, req_id, blob, generation,
                                        )
                                        .await;
                                });
                            }
                        }
                        "p2p_state" => {
                            // omts-origin (§5.6): revoke tears the named
                            // viewer's channel immediately; lease/lease_ok
                            // maintain the omtc-local grant-lease backstop
                            // (#210). Unknown statuses stay ignored (old
                            // omts never sends them).
                            match terminal_msg.status.as_str() {
                                "revoke" => {
                                    self.p2p.revoke_viewer(
                                        &terminal_msg.session_id,
                                        terminal_msg.sender_id,
                                    );
                                }
                                "lease" => {
                                    self.p2p.arm_lease(
                                        &terminal_msg.session_id,
                                        terminal_msg.sender_id,
                                    );
                                }
                                "lease_ok" => {
                                    self.p2p.renew_lease(
                                        &terminal_msg.session_id,
                                        terminal_msg.sender_id,
                                    );
                                }
                                other => {
                                    tracing::debug!(
                                        status = %other,
                                        "p2p_state from omts ignored"
                                    );
                                }
                            }
                        }
                        "p2p_ack" => {
                            // Batch 3b (§5.1): advance the viewer's
                            // contiguous downlink watermark — releases the
                            // confirmed prefix of its unacked log. A no-op
                            // (trace only) for legacy viewers (no log),
                            // stale duplicates, and out-of-range acks
                            // (never trusted beyond what was sent).
                            let applied = self.p2p.advance_downlink_acked(
                                &terminal_msg.session_id,
                                terminal_msg.sender_id,
                                terminal_msg.ack_seq,
                            );
                            tracing::trace!(
                                session_id = %terminal_msg.session_id,
                                viewer = terminal_msg.sender_id,
                                watermark = terminal_msg.ack_seq,
                                applied,
                                "p2p ack"
                            );
                        }
                        "p2p_grant" => {
                            if note_ingress_violation(
                                &self.ingress,
                                p2p_provenance.is_none(),
                                "p2p_grant arrived at omtc — protocol violation (grants are browser-bound)",
                            ) {
                                return FrameFlow::Breaker;
                            }
                        }
                        _ => on_message(terminal_msg),
                    }
                    FrameFlow::Forward
                }
                Ok(None) => FrameFlow::Forward,
                Err(e) => {
                    // verify4-6 (issue #15): a REJECTED frame must not
                    // strand the stream — its seq gets ONE resend
                    // admission and is queued for a NACK. But ONLY for
                    // frames that passed the admission decrypt (not
                    // `junk`): junk never entered the books, and minting
                    // bookkeeping for unauthenticated input would let a
                    // keyless relay resurrect dispatched seqs or
                    // double-apply parked ones (verify5 #3, verify6 #3).
                    if !junk
                        && let Ok((h, _, _)) = decode_frame_parts(frame)
                        && h.kv > 0
                    {
                        self.key_store
                            .lock()
                            .unwrap()
                            .note_dispatch_failed(&h.sid, h.sender_id, h.seq);
                    }
                    // Violation accounting for every failure surfacing here
                    // (frame decode, message-plane split, decrypt,
                    // decompress). P2P-origin frames are OUT of the
                    // breaker's scope — they come from the user's own
                    // devices behind the source gate + watermark, and P2P
                    // junk must never close the healthy WS. Trip errors from
                    // explicit sites arrive pre-flagged via TRIP_ERR.
                    if e.starts_with(TRIP_ERR) {
                        tracing::warn!("ws: {}", e);
                        return FrameFlow::Breaker;
                    }
                    // A violation-counted site failed locally afterwards
                    // (e.g. its rejection reply hit a full queue): the peer
                    // violation was already accounted at the site — the
                    // residual is not a new one.
                    if e.starts_with(NO_COUNT_ERR) {
                        tracing::debug!("ws: {}", e);
                        return FrameFlow::Forward;
                    }
                    // A legitimate P2P fallback (omta demotes to the relay
                    // while the ACK for already-delivered frames is still in
                    // flight) REPLAYS ciphertext frames over the WS that this
                    // device has already decrypted and watermarked. That is
                    // normal protocol traffic, not an attack — ignore it
                    // without spending the violation budget.
                    if is_p2p_fallback_replay(&e) {
                        tracing::debug!("ws: ignoring replayed frame after P2P fallback: {}", e);
                        return FrameFlow::Forward;
                    }
                    if p2p_provenance.is_none() {
                        match self.ingress.record_violation() {
                            crate::ingress::ViolationVerdict::Allowed => {
                                tracing::warn!("ws: frame error: {}", e);
                            }
                            crate::ingress::ViolationVerdict::LogSuppressed => {
                                tracing::debug!(
                                    "ws: frame error: {} (violation log budget spent this window)",
                                    e
                                );
                            }
                            crate::ingress::ViolationVerdict::Trip => {
                                tracing::warn!("ws: {} after: {}", TRIP_ERR, e);
                                return FrameFlow::Breaker;
                            }
                        }
                    } else {
                        tracing::debug!("ws: p2p frame dropped: {}", e);
                    }
                    FrameFlow::Forward
                }
            }
        }

        /// Establish a single WebSocket connection, driving it until it closes.
        /// Returns Ok(()) for a clean exit (cancel or handoff), Err for reconnectable failures.
        /// #28: classify a handshake error as an EXPLICIT denial. Only a 403
        /// carrying the exact `X-OMT-Error` header value counts — headers
        /// (not bodies) survive into tungstenite's `Error::Http` intact
        /// even when the response spans TCP segments. Everything else
        /// (network, TLS, 401, 5xx, missing header) stays an ordinary
        /// transient error: a DB blip on the server must never park an
        /// agent.
        fn classify_inactive_handshake(
            e: &tokio_tungstenite::tungstenite::Error,
        ) -> Option<&'static str> {
            if let tokio_tungstenite::tungstenite::Error::Http(resp) = e
                && resp.status().as_u16() == 403
                && let Some(v) = resp
                    .headers()
                    .get("x-omt-error")
                    .and_then(|v| v.to_str().ok())
            {
                return match v {
                    "account_inactive" => Some("account_inactive"),
                    "device_inactive" => Some("device_inactive"),
                    _ => None,
                };
            }
            None
        }

        /// #28: is this transport currently in an inactive episode (an
        /// explicit denial was seen / the cooldown budget is running)?
        /// The takeover handshake-deadline path consults this to report a
        /// park instead of a crash.
        pub fn in_inactive_episode(&self) -> bool {
            self.inactive_denial.lock().unwrap().is_some()
                || self.inactive_budget.lock().unwrap().is_some()
                || self.inactive_episode_code.lock().unwrap().is_some()
        }

        /// #28: take the CURRENT episode's denial code (without ending
        /// the episode) and mark it as a terminal exit — used by the
        /// takeover handshake-deadline path to convert a parked window
        /// into a real stop (marker + INACTIVE).
        pub fn park_inactive_now(&self) -> Option<&'static str> {
            let code = self
                .inactive_episode_code
                .lock()
                .unwrap()
                .or(*self.inactive_denial.lock().unwrap());
            if let Some(c) = code {
                *self.inactive_exit_code.lock().unwrap() = Some(c);
            }
            code
        }

        /// #28: take the inactive-exit code (if the connect loop gave up
        /// after the cooldown budget was spent on explicit denials). The
        /// foreground entry uses this to write the stop marker and exit
        /// cleanly instead of crashing.
        pub fn take_inactive_exit(&self) -> Option<&'static str> {
            self.inactive_exit_code.lock().unwrap().take()
        }

        /// #28: path of the stop marker consulted by every transport
        /// entry (start/takeover/restart/autostart). Presence means "the
        /// agent parked itself after the server repeatedly denied it as
        /// inactive" — entries refuse to run until `omtc resume` clears
        /// it. Content: RFC3339 timestamp + the denial code.
        pub fn inactive_exit_marker_path() -> std::path::PathBuf {
            omt_common::paths::omt_dir().join("transport.inactive-exit")
        }

        /// #28: write the stop marker (cooldown budget exhausted on
        /// explicit denials).
        pub fn write_inactive_exit_marker(code: &str) -> std::io::Result<()> {
            use std::io::Write;
            let path = Self::inactive_exit_marker_path();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut f = std::fs::File::create(&path)?;
            writeln!(f, "{} {}", chrono::Utc::now().to_rfc3339(), code)
        }

        /// #28: read the stop marker (Some(code) if present and shaped
        /// as expected).
        pub fn read_inactive_exit_marker() -> Option<String> {
            let path = Self::inactive_exit_marker_path();
            let content = std::fs::read_to_string(path).ok()?;
            content.split_whitespace().nth(1).map(String::from)
        }

        /// #28: clear the stop marker (`omtc resume`).
        pub fn clear_inactive_exit_marker() {
            let _ = std::fs::remove_file(Self::inactive_exit_marker_path());
        }

        /// #28: stringifying bridge for the handshake error paths — records
        /// an explicit denial (if the headers carry one) for the connect
        /// loop, then returns the chained display string as usual.
        fn note_handshake_error(&self, e: tokio_tungstenite::tungstenite::Error) -> String {
            if let Some(code) = Self::classify_inactive_handshake(&e) {
                *self.inactive_denial.lock().unwrap() = Some(code);
            }
            err_chain("websocket connect", e)
        }

        /// Establish the registered device connection to omts. Session I/O
        /// begins after the WebSocket upgrade has succeeded.
        pub async fn connect_device_relay(
            &self,
            stream: Option<(u16, &str)>,
        ) -> Result<ViewerSocket, String> {
            let Some((node, ticket)) = stream else {
                return self.connect_relay_websocket(None, Some("")).await;
            };
            if !valid_relay_ticket(ticket) {
                return Err("invalid device relay ticket".into());
            }
            let query = format!("ticket={ticket}");
            if node > 0 {
                let directed = self.connect_relay_websocket(Some(node), Some(&query)).await;
                if directed.is_ok() {
                    return directed;
                }
            }
            self.connect_relay_websocket(None, Some(&query)).await
        }

        async fn connect_relay_websocket(
            &self,
            directed_node: Option<u16>,
            device_relay_query: Option<&str>,
        ) -> Result<ViewerSocket, String> {
            // Build the WebSocket URL via the shared helper so a server_url
            // containing a path prefix (e.g. https://host/omt-prod) is
            // respected.
            let pid = std::process::id();
            let client_os = if cfg!(target_os = "windows") {
                "windows"
            } else if cfg!(target_os = "macos") {
                "darwin"
            } else {
                "linux"
            };
            let endpoint = if device_relay_query.is_some() { "device-relay" } else { "client" };
            let base = crate::compute_ws_url_checked(&self.server_url, endpoint)?;
            // Multi-node: a directed reconnect goes through the /n<id>/
            // sub-path (nginx strips it before the owning node).
            let base = match directed_node {
                Some(node) => match base.rsplit_once("/ws/") {
                    Some((before, _)) => format!("{before}/n{node}/ws/{endpoint}"),
                    None => base,
                },
                None => base,
            };
            let mut url = format!(
                "{}?pid={}&version={}&os={}&protocol={}",
                base,
                pid,
                omt_common::version::CLIENT_BUILD,
                client_os,
                omt_common::version::PROTOCOL
            );
            if self.takeover {
                url.push_str("&takeover=true");
            }
            if let Some(query) = device_relay_query.filter(|query| !query.is_empty()) {
                url.push('&');
                url.push_str(query);
            }

            // Build request with auth via Sec-WebSocket-Protocol subprotocol header
            let host = extract_host(&self.server_url);
            let request = tungstenite::http::Request::builder()
                .uri(&url)
                .header(
                    "Sec-WebSocket-Protocol",
                    // Issue #182: the credential-free "omt" sentinel is
                    // offered first so a ≥3.56.26 omts settles the handshake
                    // on it instead of echoing the device token back in the
                    // 101 response headers. omts extracts the token by
                    // prefix, so position is safe; pre-3.56.22 omts parsed
                    // this header positionally and cannot take a two-segment
                    // offer — both controlled deployments are past that now.
                    if device_relay_query.is_some() {
                        format!("omt, {DEVICE_RELAY_PROTOCOL}, device-token.{}", self.device_token)
                    } else {
                        format!("omt, device-token.{}", self.device_token)
                    },
                )
                .header("Sec-WebSocket-Version", "13")
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Host", &host)
                .header(
                    "Sec-WebSocket-Key",
                    tungstenite::handshake::client::generate_key(),
                )
                .body(())
                .map_err(|e| format!("building ws request: {}", e))?;

            let (target_host, port) = split_host_port(&host, self.server_url.starts_with("http://"));
            let ws_proxy = resolve_ws_proxy(
                self.ws_proxy_mode,
                self.ws_proxy_url.as_deref(),
                &std::env::var("OMTC_WS_PROXY").unwrap_or_default(),
                || omt_common::proxy_tunnels::system_proxy_for(&target_host, port),
            )?;
            let connector = std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok().then(|| {
                let config = rustls::ClientConfig::builder()
                    .dangerous()
                    .with_custom_certificate_verifier(std::sync::Arc::new(
                        crate::danger::NoCertificateVerification::new(
                            rustls::crypto::ring::default_provider(),
                        ),
                    ))
                    .with_no_client_auth();
                tokio_tungstenite::Connector::Rustls(std::sync::Arc::new(config))
            });

            const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
            let handshake = async {
                let config = Some(viewer_ws_config());
                let result = if let Some(proxy) = ws_proxy {
                    let stream = omt_common::proxy_tunnels::tunnel_stream(
                        &proxy, &target_host, port, HANDSHAKE_TIMEOUT,
                    )
                    .await
                    .map_err(|e| format!("ws proxy: {e}"))?;
                    tokio_tungstenite::client_async_tls_with_config(request, stream, config, connector).await
                } else {
                    let stream = omt_common::reconnect::connect_tcp_happy_eyeballs(
                        &target_host, port, HANDSHAKE_TIMEOUT,
                    )
                    .await
                    .map_err(|e| format!("websocket connect: {e}"))?;
                    tokio_tungstenite::client_async_tls_with_config(request, stream, config, connector).await
                };
                result.map_err(|e| self.note_handshake_error(e))
            };
            let (ws_stream, response) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
                .await
                .map_err(|_| "websocket connect: handshake timed out after 15s".to_string())??;

            if device_relay_query.is_some() {
                if response.headers().get("Sec-WebSocket-Protocol")
                    .is_none_or(|value| value != DEVICE_RELAY_PROTOCOL)
                {
                    return Err("omts did not negotiate the device relay protocol".into());
                }
            } else {
                tracing::info!("ws: connected to {} (takeover={})", url, self.takeover);
            }
            Ok(ws_stream)
        }

        async fn connect_once(
            &self,
            cancel: &CancellationToken,
            rx: Arc<tokio::sync::Mutex<mpsc::Receiver<TerminalMessage>>>,
            reconcile_rx: Arc<
                tokio::sync::Mutex<mpsc::Receiver<(u64, omt_common::reconcile::ReconcilePayload)>>,
            >,
            on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync>,
            on_connect: Arc<dyn Fn() + Send + Sync>,
            directed_node: Option<u16>,
        ) -> Result<(), String> {
            let file_connection = self.transfer_store.connection_scope(cancel);
            let cancel = file_connection.token();
            // #208 §5.5: a fresh transport iteration changes the conn_epoch
            // component of every channel-binding tuple — tear all P2P state
            // so stale channels can't outlive the transport they were
            // negotiated on. Viewers renegotiate after their own WS settles.
            self.p2p.reset();
            let p2p_inject_rx = self.p2p_inject.clone();
            {
                // Drop injections still queued by the previous epoch's
                // channels — their (session, viewer) binding is stale by
                // definition after the §5.5 conn_epoch change.
                let mut stale = p2p_inject_rx.lock().await;
                while stale.try_recv().is_ok() {}
            }

            let ws_stream = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(()),
                res = self.connect_relay_websocket(directed_node, None) => res?,
            };

            // A completed handshake starts a NEW generation: anything
            // collected while the handshake was in flight still carries the
            // pre-handshake tag and must not be applied here. The bump in
            // `run` only covers snapshots from before the attempt itself.
            let my_gen = self
                .snapshot_gen
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                + 1;
            {
                let mut pending = reconcile_rx.lock().await;
                while pending.try_recv().is_ok() {}
            }

            on_connect();
            *self.last_connected_at.lock().unwrap() = Some(std::time::Instant::now());
            // #28: a completed handshake means the account is fine again
            // (or never was inactive) — reset the cooldown episode.
            *self.inactive_denial.lock().unwrap() = None;
            *self.inactive_budget.lock().unwrap() = None;
            *self.inactive_episode_code.lock().unwrap() = None;

            // FileConnection drop cancels queued requests and schedules a
            // blocking-lane cleanup barrier before new transport file work.
            self.run_ws_transport(
                ws_stream, cancel, rx, reconcile_rx, on_message, TransportPeer::Omts(my_gen),
            ).await
        }

        /// Drive an already upgraded WebSocket. Dialing and authenticating to
        /// omts belongs to the caller; terminal framing and I/O live here.
        async fn run_ws_transport<S>(
            &self,
            ws_stream: tokio_tungstenite::WebSocketStream<S>,
            cancel: &CancellationToken,
            rx: Arc<tokio::sync::Mutex<mpsc::Receiver<TerminalMessage>>>,
            reconcile_rx: Arc<
                tokio::sync::Mutex<mpsc::Receiver<(u64, omt_common::reconcile::ReconcilePayload)>>,
            >,
            on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync>,
            peer: TransportPeer,
        ) -> Result<(), String>
        where
            S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        {
            let p2p_inject_rx = self.p2p_inject.clone();
            let (sink, mut stream) = ws_stream.split();

            // Spawn write pump: reads from outgoing channel and forwards to WS sink
            let write_cancel = cancel.clone();
            let write_key_store = self.key_store.clone();
            let write_p2p = self.p2p.clone();
            let write_reconcile_rx = reconcile_rx.clone();
            let single_viewer = matches!(peer, TransportPeer::Viewer);
            let reconcile_generation = match peer {
                TransportPeer::Omts(generation) => Some(generation),
                TransportPeer::Viewer => None,
            };
            let mut write_handle = tokio::spawn(async move {
                // verify11 F4: the pump's many exit paths all share this
                // guard — acks recorded as delivered since the pump
                // started may never have left the socket, so the
                // delivery ledger is forgotten on ANY exit (the next
                // connection re-reports every pending NACK).
                struct PumpExitLedger {
                    keys: std::sync::Arc<
                        std::sync::Mutex<crate::e2e_crypto::SessionKeyStore>,
                    >,
                }
                impl Drop for PumpExitLedger {
                    fn drop(&mut self) {
                        self.keys.lock().unwrap().clear_all_nack_sent();
                    }
                }
                let _exit_ledger = PumpExitLedger {
                    keys: write_key_store.clone(),
                };
                let mut sink = DeviceWriter(sink);
                let mut rx = rx.lock().await;
                let mut reconcile_rx = write_reconcile_rx.lock().await;
                let viewer_ping_interval = Duration::from_secs(25);
                let mut viewer_ping = tokio::time::interval_at(
                    tokio::time::Instant::now() + viewer_ping_interval,
                    viewer_ping_interval,
                );
                viewer_ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    // Batch 3b codex round 9 finding 3: a demote's barrier
                    // STATE(fallback) that hit a full FIFO is processed HERE,
                    // synthesized by the pump itself ahead of the FIFO. The
                    // pump is the processor, so no FIFO slot can starve it
                    // (tokio serves waiting `send().await` producers first —
                    // a try_send retry would lose forever under saturation).
                    // Same protocol as the STATE hook below: fallback first,
                    // then the residual, then record the filter position.
                    if let Some((bsid, bviewer)) = write_p2p.take_next_pending_barrier_state() {
                        let barrier_msg = TerminalMessage {
                            msg_type: "p2p_state".into(),
                            session_id: bsid,
                            sender_id: bviewer,
                            status: "fallback".into(),
                            ..Default::default()
                        };
                        let replays = write_p2p.take_replays_for(
                            &barrier_msg.session_id,
                            barrier_msg.sender_id,
                            crate::p2p::BarrierKind::Fallback,
                        );
                        let data = match encode_msg_with_encryption(&barrier_msg, &write_key_store)
                        {
                            Ok(d) => d,
                            Err(e) => {
                                tracing::warn!("ws: encode error: {}", e);
                                continue;
                            }
                        };
                        // F5/R4 (issue #15): a failed WS send must hand the
                        // unsent tail back to the log (replay_pending
                        // re-arms; the next barrier STATE redrains it) —
                        // the log entries were already popped.
                        if sink
                            .send(tungstenite::Message::Binary(data.into()))
                            .await
                            .is_err()
                        {
                            write_p2p.restore_replays_for(
                                &barrier_msg.session_id,
                                barrier_msg.sender_id,
                                replays,
                            );
                            return;
                        }
                        let mut it = replays.into_iter().peekable();
                        while it.peek().is_some() {
                            if sink
                                .send(tungstenite::Message::Binary(
                                    it.peek().unwrap().clone().into(),
                                ))
                                .await
                                .is_err()
                            {
                                let unsent: Vec<Vec<u8>> = it.collect();
                                write_p2p.restore_replays_for(
                                    &barrier_msg.session_id,
                                    barrier_msg.sender_id,
                                    unsent,
                                );
                                return;
                            }
                            it.next();
                        }
                        write_p2p.note_state_forwarded(
                            &barrier_msg.session_id,
                            barrier_msg.sender_id,
                            false,
                        );
                        continue;
                    }
                    tokio::select! {
                        _ = viewer_ping.tick(), if peer == TransportPeer::Viewer => {
                            if sink.send(tungstenite::Message::Ping(Default::default())).await.is_err() {
                                return;
                            }
                        }
                        snap = reconcile_rx.recv(), if reconcile_generation.is_some() => {
                            // Reverse-reconciliation snapshots ride their
                            // own channel so a stale one can never be
                            // delivered on a later connection. Tag mismatch
                            // = collected before this connection's
                            // handshake; the connect-time reconcile (via
                            // claim_on_connect) already sent a fresh one.
                            let Some((snapshot_tag, payload)) = snap else { return; };
                            if Some(snapshot_tag) != reconcile_generation {
                                tracing::debug!(
                                    "ws: dropping stale reconcile snapshot (tag {} != {})",
                                    snapshot_tag,
                                    reconcile_generation.unwrap_or_default()
                                );
                                continue;
                            }
                            let data = match serde_json::to_string(&payload) {
                                Ok(d) => d,
                                Err(e) => {
                                    tracing::warn!("ws: reconcile encode error: {}", e);
                                    continue;
                                }
                            };
                            let msg = TerminalMessage {
                                msg_type: "reconcile".into(),
                                data,
                                ..Default::default()
                            };
                            let data = match encode_msg_with_encryption(&msg, &write_key_store) {
                                Ok(d) => d,
                                Err(e) => {
                                    tracing::warn!("ws: reconcile encode error: {}", e);
                                    continue;
                                }
                            };
                            if sink
                                .send(tungstenite::Message::Binary(data.into()))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        msg = rx.recv() => {
                            match msg {
                                Some(mut msg) => {
                                    // Raw frames bypass normal encoding (used for auth/rekey replies)
                                    if msg.msg_type == "__raw_frame" {
                                        use base64::Engine;
                                        let data = base64::engine::general_purpose::STANDARD
                                            .decode(&msg.data)
                                            .unwrap_or_default();
                                        if sink.send(tungstenite::Message::Binary(data.into())).await.is_err() {
                                            return;
                                        }
                                        continue;
                                    }
                                    if peer == TransportPeer::Viewer
                                        && write_key_store.lock().unwrap().get(&msg.session_id).is_none()
                                    {
                                        // The holder can report status for any local PTY. Only
                                        // a viewer authenticated for this session may see it.
                                        continue;
                                    }
                                    if peer == TransportPeer::Viewer {
                                        match msg.msg_type.as_str() {
                                            "status" => msg.msg_type = "viewer_status".into(),
                                            "snapshot_begin" => msg.msg_type = "viewer_snapshot_begin".into(),
                                            "p2p_ack" => msg.msg_type = "viewer_p2p_ack".into(),
                                            _ => {}
                                        }
                                    }
                                    // Batch 3b codex round 7: register_open
                                    // enqueues this internal marker right
                                    // before its STATE(active). It never
                                    // reaches the wire — its FIFO position
                                    // arms the viewer's residual drain so the
                                    // NEXT active for that viewer (this
                                    // open's own) replays the log, while a
                                    // periodic re-assert enqueued earlier
                                    // pops first, finds nothing armed, and
                                    // leaves the residual for the real
                                    // barrier.
                                    if msg.msg_type == "__barrier" {
                                        write_p2p.arm_barrier(&msg.session_id, msg.sender_id);
                                        continue;
                                    }
                                    // Batch 3b codex round 6/7: a barrier STATE
                                    // is the ONE wire point where a viewer's
                                    // residual replay log may cross the omts
                                    // filter flip. Residual before
                                    // STATE(active) — the viewer is still
                                    // unfiltered (open-bound only, see the
                                    // marker above); residual after
                                    // STATE(fallback) — un-filter first. Any
                                    // other drain point can lose the residual
                                    // to the filter.
                                    if msg.msg_type == "p2p_state"
                                        && (msg.status == "active" || msg.status == "fallback")
                                    {
                                        // Batch 3b codex round 10 finding 1: a
                                        // queued active belonging to a DEMOTED
                                        // channel must never reach the wire —
                                        // after the barrier crossed, it would
                                        // re-arm omts's filter with no live
                                        // channel to flip it off, dropping
                                        // every later relay copy. omtc's
                                        // registry is authoritative: an
                                        // unregistered viewer's active is dead.
                                        if msg.status == "active"
                                            && !write_p2p
                                                .viewer_is_registered(
                                                    &msg.session_id,
                                                    msg.sender_id,
                                                )
                                        {
                                            continue;
                                        }
                                        let active = msg.status == "active";
                                        let kind = if active {
                                            crate::p2p::BarrierKind::Active
                                        } else {
                                            crate::p2p::BarrierKind::Fallback
                                        };
                                        let replays = write_p2p.take_replays_for(
                                            &msg.session_id,
                                            msg.sender_id,
                                            kind,
                                        );
                                        let data = match encode_msg_with_encryption(
                                            &msg,
                                            &write_key_store,
                                        ) {
                                            Ok(d) => d,
                                            Err(e) => {
                                                tracing::warn!("ws: encode error: {}", e);
                                                continue;
                                            }
                                        };
                                        if active {
                                            // Residual while the viewer is
                                            // still unfiltered, then the
                                            // STATE re-arms the filter.
                                            // F5/R4 (issue #15): hand the
                                            // unsent tail back on failure.
                                            let mut it = replays.into_iter().peekable();
                                            while it.peek().is_some() {
                                                if sink
                                                    .send(tungstenite::Message::Binary(
                                                        it.peek().unwrap().clone().into(),
                                                    ))
                                                    .await
                                                    .is_err()
                                                {
                                                    let unsent: Vec<Vec<u8>> = it.collect();
                                                    write_p2p.restore_replays_for(
                                                        &msg.session_id,
                                                        msg.sender_id,
                                                        unsent,
                                                    );
                                                    return;
                                                }
                                                it.next();
                                            }
                                            if sink
                                                .send(tungstenite::Message::Binary(
                                                    data.into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                return;
                                            }
                                        } else {
                                            // STATE(fallback) un-filters
                                            // first, then the residual.
                                            if sink
                                                .send(tungstenite::Message::Binary(
                                                    data.into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                write_p2p.restore_replays_for(
                                                    &msg.session_id,
                                                    msg.sender_id,
                                                    replays,
                                                );
                                                return;
                                            }
                                            let mut it = replays.into_iter().peekable();
                                            while it.peek().is_some() {
                                                if sink
                                                    .send(tungstenite::Message::Binary(
                                                        it.peek().unwrap().clone().into(),
                                                    ))
                                                    .await
                                                    .is_err()
                                                {
                                                    let unsent: Vec<Vec<u8>> = it.collect();
                                                    write_p2p.restore_replays_for(
                                                        &msg.session_id,
                                                        msg.sender_id,
                                                        unsent,
                                                    );
                                                    return;
                                                }
                                                it.next();
                                            }
                                        }
                                        // Batch 3b codex round 8 finding 2:
                                        // the STATE is on the wire — record
                                        // omts's filter position. The NEXT
                                        // active for this viewer may drain a
                                        // residual only while the last
                                        // forwarded STATE was a fallback.
                                        write_p2p.note_state_forwarded(
                                            &msg.session_id,
                                            msg.sender_id,
                                            active,
                                        );
                                        continue;
                                    }
                                    let data = match encode_msg_with_encryption(&msg, &write_key_store) {
                                        Ok(d) => d,
                                        Err(e) => {
                                            tracing::warn!("ws: encode error: {}", e);
                                            continue;
                                        }
                                    };
                                    // #208 fan-out: kv>0 frames additionally go
                                    // to every P2P-active viewer of the
                                    // session — identical bytes, so a relay
                                    // copy racing the channel copy is a
                                    // watermark-dropped duplicate, never a
                                    // stream split (design §5.1 asymmetry).
                                    // SNAPSHOT_BEGIN is kv=0 but path-coupled
                                    // (§5.1): it must precede its encrypted
                                    // chunks on the SAME path, so it rides
                                    // the channel too (omta drops the WS copy
                                    // while active).
                                    let mut boundary_bytes: Option<Vec<u8>> = None;
                                    let mut omit_relay_copy = false;
                                    if let Ok((h, _)) = decode_frame(&data)
                                        && (h.kv > 0
                                            || h.r#type == MsgType::TypeSnapshotBegin as i32)
                                    {
                                        // Batch 3b codex round 2: a SIGNAL
                                        // reply is addressed to ONE viewer
                                        // (omts delivers it point-to-point);
                                        // fanning it would leak the origin's
                                        // ICE candidates to every other
                                        // viewer, but NOT fanning it leaves a
                                        // seq hole in every other 3b viewer's
                                        // watermark. Skip the fan AND attest
                                        // the hole (below) so their
                                        // contiguous frontier can jump it.
                                        if (h.kv > 0
                                            && h.r#type != MsgType::TypeP2pSignal as i32)
                                            || h.r#type == MsgType::TypeSnapshotBegin as i32
                                        {
                                            write_p2p.fan_out(&h.sid, &data);
                                            omit_relay_copy = single_viewer
                                                && h.kv > 0
                                                && !matches!(
                                                    msg.msg_type.as_str(),
                                                    "p2p_ack" | "viewer_p2p_ack"
                                                )
                                                && write_p2p.viewer_retained_downlink(&h.sid, h.seq);
                                        }
                                        // Batch 3b §5.1: emit the encrypted
                                        // snapshot boundary immediately AFTER
                                        // the kv=0 BEGIN — 3b viewers defer the
                                        // BEGIN's cursor to this seq-carrying
                                        // frame (a kv=0 frame cannot enter the
                                        // unacked log or the contiguous
                                        // watermark). viewer=0 marks a
                                        // broadcast record (every viewer of the
                                        // session applies it). Wire order on
                                        // BOTH paths: BEGIN → boundary → chunks.
                                        let aux_record = if h.r#type
                                            == MsgType::TypeSnapshotBegin as i32
                                            && write_p2p.session_has_3b_viewers(&h.sid)
                                        {
                                            // §5.1: the encrypted snapshot
                                            // boundary — 3b viewers apply the
                                            // kv=0 BEGIN's deferred cursor here.
                                            Some((
                                                omt_common::proto::v3::DownlinkAuxRecord {
                                                    viewer: 0,
                                                    skipped_seqs: Vec::new(),
                                                    snapshot_begin: true,
                                                },
                                                "boundary",
                                            ))
                                        } else if h.r#type == MsgType::TypeP2pSignal as i32
                                            && write_p2p.session_has_3b_viewers(&h.sid)
                                        {
                                            // Codex round 2: attest the hole the
                                            // addressed SIGNAL reply leaves in
                                            // every OTHER 3b viewer's watermark.
                                            // viewer=0 is a broadcast record: the
                                            // reply reaches only its origin (a
                                            // relay-mode viewer, whose tracker is
                                            // inactive), so "nobody tracking this
                                            // seq will receive it" holds for all
                                            // of them.
                                            Some((
                                                omt_common::proto::v3::DownlinkAuxRecord {
                                                    viewer: 0,
                                                    skipped_seqs: vec![h.seq],
                                                    snapshot_begin: false,
                                                },
                                                "signal-hole",
                                            ))
                                        } else {
                                            None
                                        };
                                        if let Some((record, _kind)) = aux_record {
                                            let aux = omt_common::proto::v3::HeartbeatBody {
                                                seq: 0,
                                                sent_at_ms: 0,
                                                downlink_aux: Some(record),
                                            };
                                            use base64::Engine;
                                            let boundary = TerminalMessage {
                                                msg_type: "heartbeat".into(),
                                                session_id: h.sid.clone(),
                                                data: base64::engine::general_purpose::STANDARD
                                                    .encode(aux.encode_to_vec()),
                                                ..Default::default()
                                            };
                                            if let Ok(b) = encode_msg_with_encryption(
                                                &boundary,
                                                &write_key_store,
                                            ) {
                                                write_p2p.fan_out(&h.sid, &b);
                                                boundary_bytes = Some(b);
                                            }
                                        }
                                    }
                                    if !omit_relay_copy && sink.send(tungstenite::Message::Binary(data.into())).await.is_err() {
                                        return;
                                    }
                                    // verify12 P1-3/F4: delivery is credited
                                    // only when the frame actually LEFT on
                                    // the socket — a p2p_ack's NACK batch
                                    // joins the delivery ledger HERE, not at
                                    // queue time (a queued-but-unsent ack on
                                    // a dying pump stays uncredited, so the
                                    // next connection re-reports it).
                                    if matches!(msg.msg_type.as_str(), "p2p_ack" | "viewer_p2p_ack") {
                                        let mut store = write_key_store.lock().unwrap();
                                        if !msg.ack_abandoned.is_empty() {
                                            store.confirm_ack_delivered(
                                                &msg.session_id,
                                                msg.sender_id,
                                                &msg.ack_abandoned,
                                            );
                                        }
                                        if msg.ack_reset {
                                            // The ack's watermark is
                                            // max(target, contig) — the
                                            // confirm matches by COVERAGE
                                            // (wm >= target), so a send
                                            // already reporting past the
                                            // target still spends the
                                            // report (verify18).
                                            store.confirm_reset_sent(
                                                &msg.session_id,
                                                msg.sender_id,
                                                msg.ack_seq,
                                            );
                                        }
                                    }
                                    if let Some(b) = boundary_bytes
                                        && sink
                                            .send(tungstenite::Message::Binary(b.into()))
                                            .await
                                            .is_err()
                                    {
                                        return;
                                    }
                                }
                                None => return, // channel closed
                            }
                        }
                        _ = write_cancel.cancelled() => {
                            let _ = sink.0.close().await;
                            return;
                        }
                    }
                }
            });

            // Batch 3b (§5.6 closure 1): bulk business replies (file chunk
            // responses) flow through this per-connection FIFO instead of
            // awaiting the outbound channel directly on the read path — a
            // stalled write pump must not stop the read loop from consuming
            // P2P acks/revoke. The 32-slot queue absorbs bursts; a full
            // queue applies backpressure to the read loop again (never a
            // drop — a lost chunk-resp makes the browser time out, retry,
            // and duplicate the write).
            let (file_fwd_tx, mut file_fwd_rx) = mpsc::channel::<TerminalMessage>(32);
            let fwd_reply_tx = self.tx.clone();
            let fwd_cancel = cancel.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = fwd_cancel.cancelled() => return,
                        msg = file_fwd_rx.recv() => match msg {
                            Some(msg) => {
                                if !send_file_reply(&fwd_reply_tx, msg, &fwd_cancel).await {
                                    return;
                                }
                            }
                            None => return,
                        },
                    }
                }
            });
            let file_fwd = file_fwd_tx;

            // Read loop: process incoming messages until cancel or connection closes.
            //
            // The read side is bounded by WS_READ_IDLE_TIMEOUT: omts pings every
            // 30s (client_write_pump), so a healthy connection always delivers a
            // frame well within the window. When a middlebox (carrier NAT,
            // firewall) silently drops the mapping, no FIN/RST reaches us and
            // `stream.next()` would otherwise hang forever — the device stays
            // "online" locally but offline on the server until something else
            // generates traffic. Bounding the read detects the half-open socket
            // and feeds the normal reconnect-with-backoff path.
            //
            // verify11 F5: the receive-gate deadlines (aged skips, the
            // park backstop, stranded pending dispatches) must fire even
            // with NO inbound frames and NO registered P2P channel
            // (relay-only fallback): this sweep ticks every second the
            // WS lives and drives every known (session, viewer) gate —
            // take_ack_snapshot inside send_ack IS the deadline engine.
            let mut ack_sweep = tokio::time::interval(std::time::Duration::from_secs(1));
            ack_sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The idle deadline is an ABSOLUTE instant polled via
            // sleep_until: a per-select-round `timeout(stream.next())`
            // would reset every time another arm (the 1s ack sweep)
            // fires, silently disarming the half-open detection.
            let mut read_deadline = tokio::time::Instant::now() + WS_READ_IDLE_TIMEOUT;
            let mut viewer_auth_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            let mut viewer_auth_extended = false;
            let mut viewer_authenticated = matches!(peer, TransportPeer::Omts(_));
            let result = loop {
                tokio::select! {
                    _ = &mut write_handle => {
                        if cancel.is_cancelled() {
                            break Ok(());
                        }
                        break Err("ws write pump stopped".into());
                    }
                    _ = tokio::time::sleep_until(viewer_auth_deadline), if !viewer_authenticated => {
                        break Err("viewer did not authenticate".into());
                    }
                    _ = ack_sweep.tick() => {
                        let gates = self.key_store.lock().unwrap().list_recv_gates();
                        for (sid, viewer) in gates {
                            self.p2p.send_ack_throttled(&sid, viewer);
                        }
                    }
                    _ = tokio::time::sleep_until(read_deadline) => {
                        tracing::warn!(
                            "ws: no frame for {:?}, dropping half-open connection",
                            WS_READ_IDLE_TIMEOUT
                        );
                        // "ws read error" prefix keeps the fast-reconnect
                        // (backoff reset) path in `run`.
                        break Err("ws read error: read idle timeout (half-open connection)".to_string());
                    }
                    msg = stream.next() => {
                        read_deadline = tokio::time::Instant::now() + WS_READ_IDLE_TIMEOUT;
                        match msg {
                            Some(Ok(tungstenite::Message::Binary(data))) => {
                                // Device-side flood dam: one token per
                                // delivered WS message, spent BEFORE any
                                // parse/decrypt work. A tripped dam ends the
                                // connection on the escalating-backoff path
                                // (no "read error" substring → no reset).
                                if !self.ingress.admit_frame() {
                                    break Err(format!(
                                        "{}: frame rate",
                                        TRIP_ERR
                                    ));
                                }
                                if peer == TransportPeer::Viewer && !viewer_frame_allowed(&data) {
                                    break Err("viewer sent a frame outside the device protocol".into());
                                }
                                // Issue #12: the dispatch is INSIDE the
                                // stall guard — a backpressure await that
                                // never returns (dead write pump) must
                                // reconnect, not freeze the loop with the
                                // idle watchdog disarmed. Note this timeout
                                // is a NEW mid-dispatch cancellation point:
                                // the outer cancel arm cannot interrupt a
                                // selected branch's handler, so dropping
                                // the dispatch future here is what aborts
                                // its in-flight awaits (acquired-but-unused
                                // reserve permits return on drop). A dropped
                                // future cannot run its own bookkeeping
                                // cleanup: seqs the screen booked into
                                // `pending` for this batch are instead
                                // abandoned by the ack tick's pending
                                // backstop past the skip window (verify10
                                // P1-4 — bounded, NACKed, never stranded).
                                let flow = match tokio::time::timeout(
                                    READ_DISPATCH_STALL,
                                    self.process_binary_frame(&data, &on_message, cancel, None, &file_fwd),
                                )
                                .await
                                {
                                    Ok(flow) => flow,
                                    Err(_) => {
                                        tracing::warn!(
                                            "ws: frame dispatch stalled for {:?} (backpressure await never returned — writer dead?), reconnecting",
                                            READ_DISPATCH_STALL
                                        );
                                        break Err(ERR_WS_DISPATCH_STALL.to_string());
                                    }
                                };
                                match flow {
                                    FrameFlow::Forward => {}
                                    FrameFlow::HandoffExit => break Ok(()),
                                    FrameFlow::Reconnect(node) => {
                                        *self.directed_node.lock().unwrap() = Some(
                                            DirectedReconnect {
                                                node_id: node,
                                                hint_at: std::time::Instant::now(),
                                                failures: 0,
                                            },
                                        );
                                        break Ok(());
                                    }
                                    FrameFlow::Breaker => {
                                        break Err(format!(
                                            "{}: protocol violations",
                                            TRIP_ERR
                                        ));
                                    }
                                }
                                if !viewer_authenticated
                                    && let Ok((header, _)) = decode_frame(&data)
                                {
                                    viewer_authenticated = self.key_store.lock().unwrap().has(&header.sid);
                                    // Once a viewer initiates TYPE_AUTH (flight 1), grant a 120s
                                    // human TOFU / bootstrap-commit window before flight 3 arrives,
                                    // while silent/unauthenticated connections still drop at 15s.
                                    if !viewer_authenticated
                                        && !viewer_auth_extended
                                        && header.r#type == MsgType::TypeAuth as i32
                                    {
                                        viewer_auth_extended = true;
                                        viewer_auth_deadline =
                                            tokio::time::Instant::now() + Duration::from_secs(120);
                                    }
                                }
                            }
                            Some(Ok(tungstenite::Message::Close(frame))) => {
                                if peer == TransportPeer::Viewer {
                                    tracing::debug!("ws: viewer closed connection: {:?}", frame);
                                    break Ok(());
                                }
                                if let Some(ref f) = frame {
                                    if close_code_exits_cleanly(f.code) {
                                        tracing::info!("ws: takeover-evicted (4002), exiting cleanly");
                                        break Ok(());
                                    }
                                    // CloseCode 4000 can be a stale-route race while the
                                    // previous client connection is still being cleaned up.
                                    // Treat it as reconnectable unless the server escalates
                                    // to the explicit takeover-evicted code above.
                                    tracing::warn!("ws: server closed connection: {} {}", f.code, f.reason);
                                } else {
                                    tracing::warn!("ws: server closed connection");
                                }
                                break Err("connection closed by server".to_string());
                            }
                            Some(Ok(other)) => {
                                // Ping/Pong/Text — tungstenite answers pings
                                // internally, but a Text flood still costs the
                                // read loop, so it spends the same dam.
                                if !self.ingress.admit_frame() {
                                    break Err(format!("{}: frame rate", TRIP_ERR));
                                }
                                let _ = other;
                            }
                            Some(Err(e)) => {
                                // Capacity/protocol errors (e.g. an oversized
                                // frame rejected by the WebSocketConfig cap)
                                // are hostile-ish input, not a network blip —
                                // the error text must NOT contain the
                                // "read error"/"stream ended" substrings that
                                // `run()` matches for the 1s backoff reset.
                                use tungstenite::Error as WsError;
                                if matches!(
                                    e,
                                    WsError::Capacity(_) | WsError::Protocol(_)
                                ) {
                                    break Err(format!("ws protocol error: {}", e));
                                }
                                break Err(format!("ws read error: {}", e));
                            }
                            None => {
                                break Err("ws stream ended unexpectedly".to_string());
                            }
                        }
                    }
                    // #208 §5.2: ciphertext frames from P2P channels join
                    // the same decrypt/dispatch path as WS frames — after the
                    // #210 S3 source gate (channel-bound session/viewer, kv>0,
                    // business-type allowlist). Lock is held across the await
                    // by this arm only (single read loop; select cancellation
                    // releases the guard).
                    Some(inbound) = async {
                        p2p_inject_rx.lock().await.recv().await
                    } => {
                        // NOTE (verify12 P1-7): P2P inbound does NOT
                        // refresh read_deadline — WS liveness is proven
                        // by WS inbound only (the ack path rides the WS
                        // regardless of which channel the data came
                        // on). A silent half-open WS under an active P2P
                        // channel must still be detected and healed.
                        // Issue #12: same stall guard as the WS dispatch arm
                        // above — this dispatch awaits the same backpressure
                        // sinks and must not outlive a dead writer either.
                        let flow = match tokio::time::timeout(
                            READ_DISPATCH_STALL,
                            self.process_p2p_inbound(&inbound, &on_message, cancel, &file_fwd),
                        )
                        .await
                        {
                            Ok(flow) => flow,
                            Err(_) => {
                                tracing::warn!(
                                    "ws: p2p dispatch stalled for {:?} (backpressure await never returned — writer dead?), reconnecting",
                                    READ_DISPATCH_STALL
                                );
                                break Err(ERR_P2P_DISPATCH_STALL.to_string());
                            }
                        };
                        match flow {
                            FrameFlow::Forward => {}
                            FrameFlow::HandoffExit => break Ok(()),
                            FrameFlow::Reconnect(node) => {
                                *self.directed_node.lock().unwrap() = Some(
                                    DirectedReconnect {
                                        node_id: node,
                                        hint_at: std::time::Instant::now(),
                                        failures: 0,
                                    },
                                );
                                break Ok(());
                            }
                            // P2P frames never feed the ingress guard
                            // (counting is gated on WS origin), so this arm
                            // is unreachable today — kept defensive so a
                            // future slip cannot wedge the loop.
                            FrameFlow::Breaker => {
                                break Err(format!(
                                    "{}: protocol violations",
                                    TRIP_ERR
                                ));
                            }
                        }
                    }
                    _ = cancel.cancelled() => {
                        break Ok(());
                    }
                }
            };

            write_handle.abort();
            // Issue #184 N4: a disconnect ends every multiplexed browser
            // session on this transport — their AUTH-registered intent
            // pubkeys must not keep signing rights for the process
            // lifetime. Reconnected browsers re-AUTH and repopulate.
            self.trusted_users.clear();
            if peer == TransportPeer::Viewer {
                self.p2p.reset();
            }
            result
        }
    }

    /// Encode a TerminalMessage to a binary frame, encrypting the body if a session key exists.
    fn encode_msg_with_encryption(
        msg: &TerminalMessage,
        key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
    ) -> Result<Vec<u8>, String> {
        let (mut header, body) = terminal_msg_to_parts(msg).map_err(|e| e.to_string())?;

        let msg_type = MsgType::try_from(header.r#type).unwrap_or(MsgType::TypeOutput);

        // These auth/rekey control-plane types are never encrypted because they
        // establish or replace the session key.
        let skip_encryption = matches!(
            msg_type,
            MsgType::TypeAuth
                | MsgType::TypeRekey
                | MsgType::TypeSessionKey
                // Sprint 2 B3: device rename ack. Integrity comes from the
                // embedded Ed25519 signature over the SignedMetaEntry — the
                // transport adds nothing, and the frame is not tied to any
                // terminal session (header.sid is empty), so there is no
                // session key to encrypt against.
                | MsgType::TypeDeviceRenameAck
                // Session rename ack: same shape as device rename ack — the
                // signed SignedMetaEntry is the integrity anchor, header.sid
                // is empty, no E2E envelope applies.
                | MsgType::TypeSessionRenameAck
                // Authorize-pubkey ack is a server-visible result for a
                // request with no terminal session id; the protobuf body is
                // already base64-wrapped in TerminalMessage.data.
                | MsgType::TypeAuthorizePubkeyAck
        );

        // Server-visible control messages: header carries the info, body is not encrypted
        let is_server_control = matches!(
            msg_type,
            MsgType::TypeStatus
                | MsgType::TypeClaim
                | MsgType::TypeReconcile
                | MsgType::TypeHandoff
                | MsgType::TypeTakeoverComplete
                | MsgType::TypeClientDisconnected
                | MsgType::TypeDeviceReconnected
                | MsgType::TypeSnapshotBegin
                // #208: Class B header-only coordination — encrypting the
                // empty body would hide status/sender_id/watermark from
                // omts, which needs them for the broadcast filter, STATE
                // reconciliation, and ACK relay bookkeeping.
                | MsgType::TypeP2pState
                | MsgType::TypeP2pAck
        );
        // Output activity is server-coordinated metadata: omts needs the
        // transition to persist and fan it out, while the empty body carries
        // no terminal content. Keep these two exact sentinels header-only even
        // after a session E2E key exists.
        let is_activity_marker = msg_type == MsgType::TypeOutput
            && body.is_empty()
            && matches!(header.status.as_str(), "activity_active" | "activity_idle");

        if skip_encryption || is_server_control || is_activity_marker {
            // Control messages: send unencrypted
            return encode_frame(&header, &body).map_err(|e| e.to_string());
        }

        let mut store = key_store.lock().unwrap();
        if let Some(entry) = store.get_mut(&header.sid) {
            header.kv = entry.current_kv;
            header.sender_id = 0; // client is always sender_id 0
            header.seq = entry.send_seq;

            // Compress before encryption. File-transfer bodies skip the LZ4
            // pass: they are chunked base64 of often pre-compressed content
            // (jpg/mp4/zip), so compressing is a guaranteed no-win CPU cost
            // on weak omtc devices (former TODO at handle_chunked_file_frame).
            // TypeFilesCwd is excluded — its JSON directory listing is plain
            // text that compresses well.
            let (comp_byte, compressed) = if msg_type_skips_compression(&msg_type) {
                (omt_common::frame::COMP_NONE, body.to_vec())
            } else {
                omt_common::frame::compress_body(&body)
            };
            let mut payload = vec![comp_byte];
            payload.extend_from_slice(&compressed);

            let hdr_bytes = header.encode_to_vec();
            let sealed = FrameCrypto::encrypt(
                &entry.current_key,
                0,
                &mut entry.send_seq,
                &hdr_bytes,
                &payload,
            )
            .map_err(|e| e.to_string())?;

            return encode_frame(&header, &sealed).map_err(|e| e.to_string());
        }

        // No key available for a data message — refuse to send plaintext
        Err(format!(
            "no encryption key for session {}: refusing to send plaintext",
            header.sid
        ))
    }

    /// Per-MsgType compression hint for the outbound encode path: file-
    /// transfer bodies are chunked base64 of often pre-compressed content
    /// (jpg/mp4/zip) — an LZ4 pass there is wasted CPU with no size win.
    /// TypeFilesCwd stays compressible (plain-text JSON listing).
    fn msg_type_skips_compression(t: &MsgType) -> bool {
        matches!(
            t,
            MsgType::TypeFileOp
                | MsgType::TypeFileUploadChunk
                | MsgType::TypeFileUploadChunkResp
                | MsgType::TypeFileDownloadStart
                | MsgType::TypeFileDownloadStartResp
                | MsgType::TypeFileDownloadChunk
                | MsgType::TypeFileTransferCancel
        )
    }

    /// Process an incoming binary frame. Returns Some(msg) for normal messages,
    /// None for auth/rekey frames handled internally.
    ///
    /// Async because the chunked file-transfer dispatch tap awaits on
    /// `reply_tx.send(...)` for backpressure — see `handle_chunked_file_frame`.
    #[allow(clippy::too_many_arguments)]
    async fn handle_incoming_frame(
        data: &[u8],
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: &Arc<std::sync::Mutex<ReconnectTokenManager>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        self_device_id: &str,
        allow_direct_tofu: bool,
        transfer_store: &Arc<crate::file_transfer::TransferStore>,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
        enforce_rename_intent: bool,
        on_session_rename: Option<&OnSessionRename>,
        cancel: &CancellationToken,
        ingress: &crate::ingress::IngressGuard,
        p2p_provenance: Option<(&crate::p2p::P2pRuntime, u32, u64)>,
        p2p_runtime: Option<&Arc<crate::p2p::P2pRuntime>>,
        file_fwd: &mpsc::Sender<TerminalMessage>,
    ) -> Result<Option<TerminalMessage>, String> {
        // WS-origin frames feed the breaker; P2P-injected ones never do.
        let ws_origin = p2p_provenance.is_none();
        let (header, hdr_bytes, body) = decode_frame_parts(data).map_err(|e| e.to_string())?;
        let msg_type = MsgType::try_from(header.r#type).unwrap_or(MsgType::TypeOutput);

        match msg_type {
            MsgType::TypeAuth => {
                let prev_fp = if !is_device_control_sid(&header.sid) {
                    key_store.lock().unwrap().key_fingerprint(&header.sid)
                } else {
                    None
                };
                let decoded =
                    AuthBody::decode(body).map_err(|e| format!("decode AuthBody: {e}"))?;
                if decoded.identity_handshake.is_some() {
                    handle_confirmed_identity_auth(
                        &header,
                        &decoded,
                        self_device_id,
                        allow_direct_tofu,
                        auth_handler,
                        key_store,
                        reconnect_mgr,
                        reply_tx,
                        trusted_users,
                        ingress,
                        ws_origin,
                    )
                    .await?;
                    if prev_fp.is_some()
                        && key_store.lock().unwrap().key_fingerprint(&header.sid) != prev_fp
                    {
                        transfer_store.request_cancel_session(&header.sid);
                    }
                    return Ok(None);
                }
                handle_type_auth(
                    &header,
                    body,
                    auth_handler,
                    key_store,
                    reconnect_mgr,
                    reply_tx,
                    trusted_users,
                    ingress,
                    ws_origin,
                )
                .await?;
                if prev_fp.is_some()
                    && key_store.lock().unwrap().key_fingerprint(&header.sid) != prev_fp
                {
                    transfer_store.request_cancel_session(&header.sid);
                }
                Ok(None)
            }
            MsgType::TypeRekey => {
                handle_type_rekey(
                    &header,
                    body,
                    key_store,
                    reconnect_mgr,
                    auth_handler,
                    reply_tx,
                    ingress,
                    ws_origin,
                )?;
                Ok(None)
            }
            _ => {
                // Spec §6.1 (P0-B) codec-level enforcement of the Class A/B split.
                // Class A frames MUST be encrypted (kv > 0). Class B frames MUST be
                // header-only (empty body). Direction for TypeReconcile is pinned.
                use omt_common::proto::{Direction, MsgClass, decode_server_control, msg_class};
                if let Err(e) = decode_server_control(&header, body, Direction::ServerToClient) {
                    // Counted + verdict-logged by the Err arm of
                    // process_binary_frame (this Err surfaces there) — a
                    // per-frame warn here would defeat the log budget.
                    tracing::debug!(
                        "rejecting frame violating message-plane split: session={} type={:?} err={}",
                        header.sid,
                        msg_type,
                        e
                    );
                    return Err(format!("message-plane violation: {}", e));
                }

                let plaintext_body = match msg_class(msg_type) {
                    // Class A: body is encrypted — decrypt with the session key.
                    MsgClass::A => {
                        // decode_server_control already asserted kv > 0.
                        debug_assert!(header.kv > 0, "guard failure: Class A with kv=0");
                        let decrypted = match p2p_provenance {
                            None => {
                                let store = key_store.lock().unwrap();
                                // R2/F3 (issue #15): the seq screen
                                // (recv_gate_screen) ran at the per-frame
                                // entry; this is the pure decrypt.
                                store
                                    .decrypt_with_kv(
                                        &header.sid,
                                        header.kv,
                                        (header.sender_id, header.seq),
                                        hdr_bytes,
                                        body,
                                    )
                                    .map_err(|e| format!(
                                        "decrypt failed for session {}: {}",
                                        header.sid, e
                                    ))?
                            }
                            // P2P source: the clearance re-check and the
                            // watermark commit are one critical section
                            // (batch 3b §5.6 closure 1) — see
                            // P2pRuntime::decrypt_inbound_checked.
                            Some((runtime, viewer, generation)) => runtime
                                .decrypt_inbound_checked(
                                    &header.sid,
                                    viewer,
                                    generation,
                                    key_store,
                                    header.kv,
                                    header.sender_id,
                                    header.seq,
                                    hdr_bytes,
                                    body,
                                )
                                .map_err(|e| {
                                    format!("p2p inbound dropped for session {}: {}", header.sid, e)
                                })?,
                        };
                        omt_common::frame::decompress_body(&decrypted).map_err(|e| {
                            format!("decompress failed for session {}: {}", header.sid, e)
                        })?
                    }
                    // Class B: body is empty by construction of the guard. Carry an
                    // empty vec through so downstream code paths remain uniform.
                    MsgClass::B => Vec::new(),
                    // Data plane (TypeOutput, TypeInput, TypeResize, TypeRefresh,
                    // TypeFileOp, TypeKeyReq, TypeSessionKey, TypeSnapshot, TypeKill).
                    // Existing v3 rules apply: kv > 0 means encrypted, kv == 0 means
                    // legacy/server-side control (resize/refresh/kill carry no secret).
                    MsgClass::Data => {
                        if header.kv > 0 {
                            let decrypted = match p2p_provenance {
                                None => {
                                    let store = key_store.lock().unwrap();
                                    // R2/F3 (issue #15): the seq screen ran at
                                    // the per-frame entry; pure decrypt here.
                                    store
                                        .decrypt_with_kv(
                                            &header.sid,
                                            header.kv,
                                            (header.sender_id, header.seq),
                                            hdr_bytes,
                                            body,
                                        )
                                        .map_err(|e| format!(
                                            "decrypt failed for session {}: {}",
                                            header.sid, e
                                        ))?
                                }
                                // Same watermark-commit clearance as Class A.
                                Some((runtime, viewer, generation)) => runtime
                                    .decrypt_inbound_checked(
                                        &header.sid,
                                        viewer,
                                        generation,
                                        key_store,
                                        header.kv,
                                        header.sender_id,
                                        header.seq,
                                        hdr_bytes,
                                        body,
                                    )
                                    .map_err(|e| {
                                        format!(
                                            "p2p inbound dropped for session {}: {}",
                                            header.sid, e
                                        )
                                    })?,
                            };
                            omt_common::frame::decompress_body(&decrypted).map_err(|e| {
                                format!("decompress failed for session {}: {}", header.sid, e)
                            })?
                        } else {
                            body.to_vec()
                        }
                    }
                };

                // §6.8 rev-2 intercept: TypeTofuChallenge computes the 8-digit
                // code locally, emits a local terminal banner so the user can
                // compare against the browser modal, and replies with TypeTofuCode
                // over the SAME (old) session E2E channel (Class A, kv > 0).
                if msg_type == MsgType::TypeTofuChallenge {
                    handle_type_tofu_challenge(&header, &plaintext_body, auth_handler, reply_tx)?;
                    return Ok(None);
                }

                // Sprint 2 B3: re-sign `(scope=device, scope_id=<self>, field=name)`
                // in response to an omts-issued rename request. omts forwards
                // the freshly-signed SignedMetaEntry into handler_signed_meta's
                // Put pipeline, which enforces rev-monotonicity. omtc has no
                // local signed_meta cache — `prior_rev` comes from omts.
                if msg_type == MsgType::TypeDeviceRenameRequest {
                    // Handler Errs here are: malformed body (a genuine peer
                    // violation — propagates bare and the Err arm counts it)
                    // or an ack-send failure (already NO_COUNT-marked inside
                    // send_device_rename_ack — the Err arm skips it).
                    handle_type_device_rename_request(
                        &plaintext_body,
                        auth_handler,
                        reply_tx,
                        intent_nonces,
                        self_device_id,
                        trusted_users,
                        enforce_rename_intent,
                    )?;
                    return Ok(None);
                }

                // Session rename (parallel path to device rename, but signs at
                // scope=session/field=name). The request body carries session_id
                // explicitly since omtc holds many sessions per connection.
                if msg_type == MsgType::TypeSessionRenameRequest {
                    // Bare propagation — see the device-rename arm.
                    handle_type_session_rename_request(
                        &plaintext_body,
                        auth_handler,
                        reply_tx,
                        trusted_users,
                        intent_nonces,
                        enforce_rename_intent,
                        on_session_rename,
                    )?;
                    return Ok(None);
                }

                if msg_type == MsgType::TypeAuthorizePubkeyRequest {
                    let authorized_keys_path =
                        crate::ssh_keys::home_ssh_dir().join("authorized_keys");
                    // Bare propagation — see the device-rename arm.
                    handle_type_authorize_pubkey_request(
                        &plaintext_body,
                        reply_tx,
                        self_device_id,
                        &authorized_keys_path,
                        intent_nonces,
                    )?;
                    return Ok(None);
                }

                // Chunked file transfer tap. These MsgTypes carry binary
                // protobuf bodies (chunked file bytes); they MUST bypass the
                // `TerminalMessage` / `from_utf8_lossy` boundary in
                // `frame_parts_to_terminal_msg` which would corrupt the
                // payload. We are post-decryption here (Class Data, kv > 0)
                // so the raw `plaintext_body` is the protobuf body. Responses
                // travel via `reply_tx` with base64-encoded data, where
                // `terminal_msg_to_parts` re-decodes them and the write pump
                // re-encrypts via the existing `encode_msg_with_encryption`
                // path (Class Data, AEAD with the session key).
                if matches!(
                    msg_type,
                    MsgType::TypeFileUploadChunk
                        | MsgType::TypeFileDownloadStart
                        | MsgType::TypeFileTransferCancel
                ) {
                    // Reject malformed requests before admission so the ingress
                    // violation budget remains on the WebSocket read loop.
                    let transfer_id = match msg_type {
                        MsgType::TypeFileUploadChunk => omt_common::proto::v3::FileUploadChunkBody::decode(plaintext_body.as_slice()).map_err(|e| e.to_string())?.transfer_id,
                        MsgType::TypeFileDownloadStart => omt_common::proto::v3::FileDownloadStartBody::decode(plaintext_body.as_slice()).map_err(|e| e.to_string())?.transfer_id,
                        _ => {
                            let body = omt_common::proto::v3::FileTransferCancelBody::decode(plaintext_body.as_slice()).map_err(|e| e.to_string())?;
                            if body.acked_bytes > 0 {
                                transfer_store.ack_download(&body.transfer_id, body.acked_bytes);
                            } else {
                                transfer_store.request_cancel(&body.transfer_id);
                            }
                            return Ok(None);
                        }
                    };
                    let job_store = transfer_store.clone();
                    let job_header = header.clone();
                    let job_body = plaintext_body.clone();
                    let job_cancel = cancel.clone();
                    let job_replies = file_fwd.clone();
                    let job_p2p = p2p_runtime.cloned();
                    let runtime = tokio::runtime::Handle::current();
                    if transfer_store.enqueue_transfer(cancel, &header.sid, &transfer_id, Box::new(move || {
                        runtime.block_on(async move {
                            if let Err(error) = handle_chunked_file_frame(msg_type, &job_header, &job_body, &job_store, &job_cancel, &job_replies, job_p2p.as_ref()).await {
                                tracing::warn!(%error, "file transfer request failed");
                            }
                        });
                    })).is_err() {
                        use base64::Engine as _;
                        use omt_common::proto::v3::{FileUploadChunkBody, FileUploadChunkRespBody, FileDownloadStartBody, FileDownloadStartRespBody};
                        let (kind, transfer_id, bytes) = match msg_type {
                            MsgType::TypeFileUploadChunk => {
                                let body = FileUploadChunkBody::decode(plaintext_body.as_slice()).map_err(|e| e.to_string())?;
                                let reply = FileUploadChunkRespBody { transfer_id: body.transfer_id.clone(), chunk_idx: body.chunk_idx, error: "filesystem queue busy".into(), done: false };
                                ("file_upload_chunk_resp", body.transfer_id, reply.encode_to_vec())
                            }
                            MsgType::TypeFileDownloadStart => {
                                let body = FileDownloadStartBody::decode(plaintext_body.as_slice()).map_err(|e| e.to_string())?;
                                let reply = FileDownloadStartRespBody { transfer_id: body.transfer_id.clone(), error: "filesystem queue busy".into(), ..Default::default() };
                                ("file_download_start_resp", body.transfer_id, reply.encode_to_vec())
                            }
                            _ => return Ok(None),
                        };
                        if let Err(error) = file_fwd.try_send(TerminalMessage {
                            msg_type: kind.into(), session_id: header.sid.clone(), req_id: transfer_id,
                            data: base64::engine::general_purpose::STANDARD.encode(bytes), ..Default::default()
                        }) { tracing::warn!(%error, "file transfer busy reply failed"); }
                    }
                    return Ok(None);
                }

                // A garbage create body would be swallowed by the converter
                // and spawn a default-parameter create — reject it outright.
                // The Err arm of process_binary_frame owns violation
                // counting + verdict-logged warning for this failure.
                if msg_type == MsgType::TypeCreate
                    && omt_common::proto::CreateBody::decode(plaintext_body.as_slice()).is_err()
                {
                    return Err(format!(
                        "create body decode failed for session {}",
                        header.sid
                    ));
                }
                let msg = frame_parts_to_terminal_msg(header, &plaintext_body);
                Ok(Some(msg))
            }
        }
    }

    // Cancellation also covers a send already waiting on a full FIFO. A
    // dead connection must not keep the filesystem lane or its forwarder.
    async fn send_file_reply(tx: &mpsc::Sender<TerminalMessage>, reply: TerminalMessage, cancel: &CancellationToken) -> bool {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            result = tx.send(reply) => match result {
                Ok(()) => true,
                Err(error) => { tracing::warn!(%error, "file reply channel closed"); false }
            },
        }
    }

    /// Dispatch a chunked file-transfer frame (post-decryption) into the
    /// `file_transfer` handlers and queue any reply or download-stream chunks
    /// onto `file_fwd` (the per-connection reply FIFO — batch 3b §5.6
    /// closure 1: bulk replies must not await the outbound channel on the
    /// read loop, or inbound P2P acks/revoke stall behind them). Replies
    /// travel as `TerminalMessage` with the chunked MsgType-mapped string
    /// in `msg_type` and the protobuf body base64-encoded in `data`;
    /// `terminal_msg_to_parts` decodes that on the way out and the write
    /// pump re-encrypts under the session key.
    ///
    /// Sends await on the FIFO (never `try_send`): dropping a chunk-resp
    /// would cause the browser to time out and retry, leading to duplicate
    /// chunk writes (out-of-order rejection in `handle_upload_chunk` would
    /// surface it, but blocking is cleaner). The FIFO's 32-slot queue
    /// absorbs bursts before that backpressure reaches the read loop.
    ///
    /// (Outbound chunk bodies skip the LZ4 compression pass — see
    /// `msg_type_skips_compression`.)
    #[allow(clippy::too_many_arguments)]
    async fn handle_chunked_file_frame(
        msg_type: MsgType,
        header: &Header,
        plaintext_body: &[u8],
        transfer_store: &Arc<crate::file_transfer::TransferStore>,
        cancel: &CancellationToken,
        file_fwd: &mpsc::Sender<TerminalMessage>,
        p2p_runtime: Option<&Arc<crate::p2p::P2pRuntime>>,
    ) -> Result<(), String> {
        use base64::Engine;
        use omt_common::proto::v3::{
            FileDownloadStartBody, FileTransferCancelBody, FileUploadChunkBody,
        };
        use prost::Message;

        let sid = header.sid.clone();
        match msg_type {
            MsgType::TypeFileUploadChunk => {
                let body = match FileUploadChunkBody::decode(plaintext_body) {
                    Ok(b) => b,
                    Err(e) => {
                        // Propagated to the Err arm of process_binary_frame
                        // (via the caller's `?`), which owns violation
                        // counting and verdict-logged warning.
                        return Err(format!(
                            "file_upload_chunk: decode body failed for session={}: {}",
                            sid, e
                        ));
                    }
                };
                let resp = crate::file_transfer::handle_upload_chunk(transfer_store, &sid, body);
                let req_id = resp.transfer_id.clone();
                let encoded = resp.encode_to_vec();
                let reply = TerminalMessage {
                    msg_type: "file_upload_chunk_resp".to_string(),
                    session_id: sid,
                    req_id,
                    data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                    ..Default::default()
                };
                // Batch 3b (§5.6 closure 1): enqueue into the per-connection
                // FIFO instead of awaiting the outbound channel inline —
                // .send().await on the FIFO (not try_send) keeps the
                // no-drop rule: the browser would otherwise time out the
                // chunk and retry, duplicating writes.
                send_file_reply(file_fwd, reply, cancel).await;
            }
            MsgType::TypeFileDownloadStart => {
                let body = match FileDownloadStartBody::decode(plaintext_body) {
                    Ok(b) => b,
                    Err(e) => {
                        return Err(format!(
                            "file_download_start: decode body failed for session={}: {}",
                            sid, e
                        ));
                    }
                };
                // Bounded buffer: backpressure the sender task if the WS write
                // pump can't drain reply_tx fast enough.
                let (chunk_tx, mut chunk_rx) =
                    mpsc::channel::<crate::file_transfer::DownloadFrame>(4);
                let resp = crate::file_transfer::handle_download_start(
                    transfer_store.clone(),
                    &sid,
                    body,
                    chunk_tx,
                );
                let req_id = resp.transfer_id.clone();
                let encoded = resp.encode_to_vec();
                let start_reply = TerminalMessage {
                    msg_type: "file_download_start_resp".to_string(),
                    session_id: sid.clone(),
                    req_id,
                    data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                    ..Default::default()
                };
                if !send_file_reply(file_fwd, start_reply, cancel).await {
                    // No chunks will follow if start failed (sender task only
                    // spawns on success), but be safe and don't pump.
                    return Ok(());
                }
                // Forward chunks emitted by the sender task into reply_tx.
                // Belt-and-suspenders: observe `cancel` directly via select!
                // so a slow blocking-I/O stall in the sender task can't pin
                // the forwarder past WS teardown.
                // Same FIFO as start_resp: a chunk can never overtake the
                // start acknowledgement.
                let fwd_tx_cl = file_fwd.clone();
                let cancel_for_fwd = cancel.clone();
                let p2p_for_fwd = p2p_runtime.cloned();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = cancel_for_fwd.cancelled() => return,
                            maybe_frame = chunk_rx.recv() => {
                                let Some(frame) = maybe_frame else { return };
                                let xfer_id = frame.body.transfer_id.clone();
                                let encoded = frame.body.encode_to_vec();
                                if let Some(ref p2p) = p2p_for_fwd {
                                    // Pace bulk download chunks to the P2P downlink ACK window so
                                    // disk-speed bursts never trip DL_CAP_BYTES and fall back to relay.
                                    let approx_wire = encoded.len().saturating_add(256);
                                    if !p2p.wait_downlink_headroom(&frame.session_id, approx_wire, &cancel_for_fwd).await {
                                        return;
                                    }
                                }
                                let chunk_msg = TerminalMessage {
                                    msg_type: "file_download_chunk".to_string(),
                                    session_id: frame.session_id,
                                    req_id: xfer_id,
                                    data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                                    ..Default::default()
                                };
                                if !send_file_reply(&fwd_tx_cl, chunk_msg, &cancel_for_fwd).await {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
            MsgType::TypeFileTransferCancel => {
                let body = match FileTransferCancelBody::decode(plaintext_body) {
                    Ok(b) => b,
                    Err(e) => {
                        return Err(format!(
                            "file_transfer_cancel: decode body failed for session={}: {}",
                            sid, e
                        ));
                    }
                };
                crate::file_transfer::handle_cancel(transfer_store, body);
            }
            _ => {
                debug_assert!(
                    false,
                    "handle_chunked_file_frame called with non-chunked type {:?}",
                    msg_type
                );
            }
        }
        Ok(())
    }

    /// Handle TYPE_TOFU_CHALLENGE (§6.8 rev-2): decode the browser-issued
    /// challenge, compute the 8-digit code using the Ed25519 seed as the HMAC
    /// PRK, emit a local terminal banner for dual-channel verification, and
    /// reply with TYPE_TOFU_CODE on the same session.
    fn handle_type_tofu_challenge(
        header: &Header,
        plaintext_body: &[u8],
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
    ) -> Result<(), String> {
        use omt_common::proto::v3::{TofuChallengeBody, TofuCodeBody};
        use prost::Message;

        let body = TofuChallengeBody::decode(plaintext_body)
            .map_err(|e| format!("decode TofuChallengeBody: {}", e))?;
        if body.challenge.len() != 16 {
            return Err(format!(
                "TofuChallenge.challenge must be 16 bytes, got {}",
                body.challenge.len()
            ));
        }

        let handler = auth_handler
            .as_ref()
            .ok_or_else(|| "no identity key configured — TOFU code unavailable".to_string())?;
        let seed = {
            let h = handler.lock().unwrap();
            h.identity_private_seed()
        };
        if seed.is_empty() {
            return Err("identity key is not ed25519 — TOFU code unavailable".into());
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| format!("system time: {}", e))?
            .as_secs();
        let bucket = now / 60;

        let code_int = omt_common::tofu_code::compute_tofu_code(
            &seed,
            &body.challenge,
            &body.candidate_new_fp,
            bucket,
        );
        let code_str = omt_common::tofu_code::format_tofu_code(code_int);

        // Local dual-channel display.
        eprintln!();
        eprintln!("── TOFU rotation ceremony ─────────────────────────────");
        eprintln!(
            "  Browser-issued challenge: {}",
            hex::encode(&body.challenge)
        );
        eprintln!("  New fingerprint:          {}", body.candidate_new_fp);
        eprintln!("  8-digit code (valid 5m):  {}", code_str);
        eprintln!("  Type this into the browser prompt AND confirm it matches");
        eprintln!("  what the browser displays as \"Code from omtc\".");
        eprintln!("───────────────────────────────────────────────────────");
        eprintln!();

        // Build a TerminalMessage reply. The outbound pipeline in this crate
        // takes TerminalMessage → frame; we emit the body as base64-encoded
        // TofuCodeBody (matches terminal_msg_to_parts for TypeTofuCode).
        let reply_body = TofuCodeBody {
            code: code_str,
            ttl_sec: 300,
        };
        let encoded = reply_body.encode_to_vec();
        use base64::Engine;
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);

        let reply = TerminalMessage {
            msg_type: "tofu_code".to_string(),
            session_id: header.sid.clone(),
            data: data_b64,
            ..Default::default()
        };
        reply_tx
            .try_send(reply)
            .map_err(|e| format!("send tofu_code reply: {}", e))?;
        Ok(())
    }

    /// Handle TYPE_DEVICE_RENAME_REQUEST (Sprint 2 B3): decode the omts-issued
    /// rename request, re-sign `(scope=device, scope_id=<self_device_id>,
    /// field=name)` with the omtc identity key, and reply with a
    /// `TypeDeviceRenameAck` carrying the fresh `SignedMetaEntry`. On any
    /// validation or crypto failure, reply with status=1 so omts can surface
    /// a 5xx to the browser.
    fn handle_type_device_rename_request(
        plaintext_body: &[u8],
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
        self_device_id: &str,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        enforce_intent: bool,
    ) -> Result<(), String> {
        use omt_common::proto::v3::{DeviceRenameAckBody, DeviceRenameRequestBody};
        use prost::Message;

        let req = DeviceRenameRequestBody::decode(plaintext_body)
            .map_err(|e| format!("decode DeviceRenameRequestBody: {}", e))?;

        // Helper: shape an error ack + send it. We reuse the same wire path
        // for validation errors so omts always sees a matching request_id.
        let send_err_ack = |request_id: u64, error: &str| -> Result<(), String> {
            let ack = DeviceRenameAckBody {
                request_id,
                status: 1,
                error: error.to_string(),
                entry: None,
                deprecated_unsigned: false,
            };
            send_device_rename_ack(reply_tx, &ack)
        };

        if self_device_id.is_empty() {
            return send_err_ack(req.request_id, "device id unknown on omtc");
        }

        let handler = match auth_handler.as_ref() {
            Some(h) => h,
            None => {
                return send_err_ack(
                    req.request_id,
                    "no identity key configured on omtc — cannot sign rename",
                );
            }
        };
        trust_rename_intent_pubkey_from_authorized_keys(
            req.intent.as_ref(),
            handler,
            trusted_users,
        );
        let signer = handler.lock().unwrap();
        let signer_fp = signer.pubkey_fingerprint();
        let now_ms = chrono::Utc::now().timestamp_millis();
        // Phase 4a (#66): registry is now fed by handle_type_auth via
        // AuthBody.user_pubkey_raw. `enforce_intent` is plumbed from the
        // TerminalClient config (set_enforce_rename_intent). When enforcement
        // is OFF, legacy unsigned requests still succeed (deprecated_unsigned
        // flag set). When ON, omtc rejects requests without intent envelope.
        let ack = crate::device_rename::handle_device_rename_request(
            &req,
            self_device_id,
            &*signer,
            &signer_fp,
            now_ms,
            trusted_users,
            intent_nonces,
            enforce_intent,
        );
        drop(signer);
        send_device_rename_ack(reply_tx, &ack)
    }

    /// Serialize a `DeviceRenameAckBody` into a `TerminalMessage` and queue it.
    /// The body is protobuf-encoded then base64-wrapped in `TerminalMessage.data`.
    fn send_device_rename_ack(
        reply_tx: &mpsc::Sender<TerminalMessage>,
        ack: &omt_common::proto::v3::DeviceRenameAckBody,
    ) -> Result<(), String> {
        use base64::Engine;
        use prost::Message;

        let encoded = ack.encode_to_vec();
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);
        let reply = TerminalMessage {
            msg_type: "device_rename_ack".to_string(),
            session_id: String::new(),
            data: data_b64,
            ..Default::default()
        };
        reply_tx
            .try_send(reply)
            // Send failures are local backpressure, never a fresh peer
            // violation — mark them so the frame pipeline's Err arm does not
            // count them (decode errors above propagate bare and DO count).
            .map_err(|e| format!("{}send device_rename_ack: {}", NO_COUNT_ERR, e))
    }

    /// Handle TYPE_SESSION_RENAME_REQUEST: decode the omts-issued request,
    /// re-sign `(scope=session, scope_id=<session_id>, field=name)` with the
    /// omtc identity key, and reply with `TypeSessionRenameAck`. Parallel to
    /// `handle_type_device_rename_request` but scoped per-session.
    fn handle_type_session_rename_request(
        plaintext_body: &[u8],
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
        enforce_intent: bool,
        on_session_rename: Option<&OnSessionRename>,
    ) -> Result<(), String> {
        use omt_common::proto::v3::{SessionRenameAckBody, SessionRenameRequestBody};
        use prost::Message;

        let req = SessionRenameRequestBody::decode(plaintext_body)
            .map_err(|e| format!("decode SessionRenameRequestBody: {}", e))?;

        let send_err_ack = |request_id: u64, error: &str| -> Result<(), String> {
            let ack = SessionRenameAckBody {
                request_id,
                status: 1,
                error: error.to_string(),
                entry: None,
                deprecated_unsigned: false,
            };
            send_session_rename_ack(reply_tx, &ack)
        };

        let handler = match auth_handler.as_ref() {
            Some(h) => h,
            None => {
                return send_err_ack(
                    req.request_id,
                    "no identity key configured on omtc — cannot sign rename",
                );
            }
        };
        trust_rename_intent_pubkey_from_authorized_keys(
            req.intent.as_ref(),
            handler,
            trusted_users,
        );
        let signer = handler.lock().unwrap();
        let signer_fp = signer.pubkey_fingerprint();
        let now_ms = chrono::Utc::now().timestamp_millis();
        // Phase 4a (#66): same plumbing as device_rename — registry fed
        // by handle_type_auth, enforcement gate from TerminalClient config.
        let ack = crate::session_rename::handle_session_rename_request(
            &req,
            &*signer,
            &signer_fp,
            now_ms,
            trusted_users,
            intent_nonces,
            enforce_intent,
        );
        drop(signer);
        // Notify the app layer so the holder records the new display name
        // (`omtc ls`). Both the signed-intent and legacy unsigned paths
        // converge here; entry.value is the canonical (NFC/trimmed) bytes.
        if ack.status == 0
            && let (Some(cb), Some(entry)) = (on_session_rename, ack.entry.as_ref())
        {
            cb(&entry.scope_id, &String::from_utf8_lossy(&entry.value));
        }
        send_session_rename_ack(reply_tx, &ack)
    }

    /// Seed the trusted-users registry after a successful AUTH (issue #66
    /// phase 4a). A password-granted key is marked, so the authorized_keys
    /// re-check below leaves it alone (issue #16 W6-03).
    fn register_authenticated_user(
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        pubkey: impl AsRef<[u8]>,
        grant: crate::e2e_crypto::SessionGrant,
    ) {
        if grant == crate::e2e_crypto::SessionGrant::Password {
            trusted_users.insert_password_granted(pubkey);
        } else {
            trusted_users.insert(pubkey);
        }
    }

    fn trust_rename_intent_pubkey_from_authorized_keys(
        intent: Option<&omt_common::proto::v3::RenameIntentBody>,
        auth_handler: &Arc<std::sync::Mutex<AuthHandler>>,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
    ) {
        let Some(intent) = intent else {
            return;
        };
        let Some(key) = omt_common::identity_signature::IdentityPublicKey::from_intent_bytes(
            &intent.user_pubkey,
        ) else {
            return;
        };
        let pubkey = intent.user_pubkey.as_slice();
        let authorization = auth_handler
            .lock()
            .unwrap()
            .authorization_of_connection_fingerprint(&crate::ssh_keys::connection_key_fingerprint(
                &key,
            ));
        if trusted_users.is_authorized(pubkey) {
            // issue #16 W6-03: the entry was seeded by an AUTH (or an earlier
            // lookup) and the owner may have removed the key from
            // authorized_keys since. A key that verifiably left the file
            // loses the entry here. A file that cannot be read right now
            // keeps it — nothing is cleared on a failed read. Neither does a
            // password-granted key: the file never vouched for it.
            if authorization == crate::ssh_keys::KeyAuthorization::Revoked
                && !trusted_users.is_password_granted(pubkey)
            {
                trusted_users.remove(pubkey);
                tracing::warn!(
                    "rename: dropped intent pubkey that left authorized_keys (registry size now {})",
                    trusted_users.len()
                );
            }
            return;
        }

        if authorization == crate::ssh_keys::KeyAuthorization::Listed {
            trusted_users.insert(pubkey);
            tracing::info!(
                "rename: trusted intent pubkey from authorized_keys (registry size now {})",
                trusted_users.len()
            );
        }
    }

    fn send_session_rename_ack(
        reply_tx: &mpsc::Sender<TerminalMessage>,
        ack: &omt_common::proto::v3::SessionRenameAckBody,
    ) -> Result<(), String> {
        use base64::Engine;
        use prost::Message;

        let encoded = ack.encode_to_vec();
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);
        let reply = TerminalMessage {
            msg_type: "session_rename_ack".to_string(),
            session_id: String::new(),
            data: data_b64,
            ..Default::default()
        };
        reply_tx
            .try_send(reply)
            // Local backpressure, not a violation — see send_device_rename_ack.
            .map_err(|e| format!("{}send session_rename_ack: {}", NO_COUNT_ERR, e))
    }

    fn handle_type_authorize_pubkey_request(
        plaintext_body: &[u8],
        reply_tx: &mpsc::Sender<TerminalMessage>,
        self_device_id: &str,
        authorized_keys_path: &std::path::Path,
        intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
    ) -> Result<(), String> {
        use omt_common::proto::v3::AuthorizePubkeyRequestBody;
        use prost::Message;

        let req = AuthorizePubkeyRequestBody::decode(plaintext_body)
            .map_err(|e| format!("decode AuthorizePubkeyRequestBody: {}", e))?;
        let ack = crate::authorize_pubkey::handle_authorize_pubkey_request(
            &req,
            self_device_id,
            authorized_keys_path,
            chrono::Utc::now().timestamp_millis(),
            intent_nonces,
        );
        send_authorize_pubkey_ack(reply_tx, &ack)
    }

    fn send_authorize_pubkey_ack(
        reply_tx: &mpsc::Sender<TerminalMessage>,
        ack: &omt_common::proto::v3::AuthorizePubkeyAckBody,
    ) -> Result<(), String> {
        use base64::Engine;
        use prost::Message;

        let encoded = ack.encode_to_vec();
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);
        let reply = TerminalMessage {
            msg_type: "authorize_pubkey_ack".to_string(),
            session_id: String::new(),
            data: data_b64,
            ..Default::default()
        };
        reply_tx
            .try_send(reply)
            // Local backpressure, not a violation — see send_device_rename_ack.
            .map_err(|e| format!("{}send authorize_pubkey_ack: {}", NO_COUNT_ERR, e))
    }

    fn auth_frame(
        sid: &str,
        msg_type: MsgType,
        status: &str,
        body: &impl prost::Message,
    ) -> Result<TerminalMessage, String> {
        use base64::Engine;
        let header = Header {
            sid: sid.to_owned(),
            r#type: msg_type as i32,
            status: status.to_owned(),
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).map_err(|e| e.to_string())?;
        Ok(TerminalMessage {
            msg_type: "__raw_frame".into(),
            session_id: sid.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(frame),
            ..Default::default()
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_confirmed_identity_auth(
        header: &Header,
        body: &AuthBody,
        device_id: &str,
        allow_direct_tofu: bool,
        handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnects: &Arc<std::sync::Mutex<ReconnectTokenManager>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        ingress: &crate::ingress::IngressGuard,
        ws_origin: bool,
    ) -> Result<(), String> {
        use crate::auth_v2;
        use omt_common::identity_handshake as hs;
        let profile = body
            .identity_handshake
            .as_ref()
            .ok_or("missing identity profile")?;
        let permit = reply_tx
            .reserve()
            .await
            .map_err(|e| format!("outgoing queue closed: {e}"))?;
        let result = (|| {
            let handler = handler
                .as_ref()
                .ok_or("identity key is unavailable")?
                .lock()
                .unwrap();
            match profile.flight {
                hs::PAKE_REQUEST => {
                    let reply = auth_v2::begin_password(
                        &header.sid,
                        device_id,
                        allow_direct_tofu,
                        body,
                        &handler,
                    )?;
                    Ok((
                        auth_frame(&header.sid, MsgType::TypeAuth, "pake_continue", &reply)?,
                        false,
                    ))
                }
                hs::OFFER => {
                    let reply = auth_v2::begin(
                        &header.sid,
                        device_id,
                        allow_direct_tofu,
                        body,
                        &handler,
                        &mut reconnects.lock().unwrap(),
                    )?;
                    Ok((
                        auth_frame(&header.sid, MsgType::TypeAuth, "", &reply)?,
                        false,
                    ))
                }
                hs::CONFIRMATION => {
                    // The same lock order as cleanup: session keys, then reconnect tokens.
                    let mut store = key_store.lock().unwrap();
                    let mut reconnects = reconnects.lock().unwrap();
                    let pending = auth_v2::finish(&header.sid, body, &handler, &mut reconnects)?;
                    let browser_key = pending.reconnect.verifier();
                    let raw = browser_key.to_bytes();
                    let viewer_fp = ring::digest::digest(&ring::digest::SHA256, &raw);
                    let first = !store.has(&header.sid);
                    if first {
                        store.insert_random(&header.sid, 1);
                    }
                    let (kv, wrapped) = store
                        .wrap_session_key_for_browser(
                            &header.sid,
                            pending.reconnect.transport_key(),
                            &raw,
                        )
                        .map_err(|e| format!("wrap confirmed session key: {e}"))?;
                    let frame = auth_frame(
                        &header.sid,
                        MsgType::TypeSessionKey,
                        "",
                        &omt_common::proto::SessionKeyBody {
                            kv,
                            key: wrapped,
                            pubkey_fingerprint: raw,
                        },
                    )?;
                    register_authenticated_user(
                        trusted_users,
                        browser_key.to_intent_bytes(),
                        pending.reconnect.grant(),
                    );
                    reconnects
                        .install_identity_offer(&header.sid, pending)
                        .map_err(|e| e.to_string())?;
                    store.record_authenticated_viewer(
                        &header.sid,
                        viewer_fp
                            .as_ref()
                            .try_into()
                            .expect("SHA-256 digest length"),
                    );
                    Ok((frame, first))
                }
                _ => Err("unsupported terminal identity handshake flight".to_owned()),
            }
        })();

        match result {
            Ok((frame, first)) => {
                permit.send(frame);
                if first {
                    spawn_heartbeat_task(header.sid.clone(), key_store.clone(), reply_tx.clone());
                }
            }
            Err(reason) => {
                if note_ingress_violation(
                    ingress,
                    ws_origin,
                    "terminal identity handshake rejected",
                ) {
                    return Err(format!(
                        "{TRIP_ERR}: terminal identity handshake rejections"
                    ));
                }
                let echo = if profile.flight == hs::CONFIRMATION {
                    &body.ecdh_pub_echo
                } else {
                    &body.ecdh_pub
                };
                let reply = AuthBody {
                    challenge: reason.into_bytes(),
                    ecdh_pub_echo: if echo.len() == 32 {
                        echo.clone()
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                };
                permit.send(auth_frame(
                    &header.sid,
                    MsgType::TypeAuth,
                    "unauthorized",
                    &reply,
                )?);
            }
        }
        Ok(())
    }

    /// Handle TYPE_AUTH: process auth request, derive session key, send reply.
    #[allow(clippy::too_many_arguments)]
    async fn handle_type_auth(
        header: &Header,
        body: &[u8],
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: &Arc<std::sync::Mutex<ReconnectTokenManager>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        trusted_users: &crate::trusted_users::TrustedUserPubkeys,
        ingress: &crate::ingress::IngressGuard,
        ws_origin: bool,
    ) -> Result<(), String> {
        // Reserve both reply slots up front, BEFORE the auth-handler lock
        // (codex review 2026-09-08): the handshake replies were sent with
        // `let _ = try_send`, so a full outgoing queue silently dropped the
        // reply while this function still logged "handshake complete".
        // Reserving first turns that into backpressure (wait for the ws
        // writer to drain) and FIFO slot assignment keeps SESSION_KEY ahead
        // of AUTH_REPLY. A rejection needs only the first slot; the second
        // frees on drop. The auth lock is never held across these awaits and
        // the ws writer never takes the auth lock, so the wait cannot cycle.
        let reply_permit = reply_tx
            .reserve()
            .await
            .map_err(|e| format!("outgoing queue closed: {e}"))?;
        let reply_permit_2 = reply_tx
            .reserve()
            .await
            .map_err(|e| format!("outgoing queue closed: {e}"))?;
        let handler = match auth_handler.as_ref() {
            Some(h) => h,
            None => {
                tracing::error!(
                    "auth: no identity key configured — cannot process auth for session {}",
                    header.sid
                );
                return Err(
                    "no identity key configured on device — E2E encryption required".into(),
                );
            }
        };

        let auth_body = AuthBody::decode(body).map_err(|e| format!("decode AuthBody: {}", e))?;
        if auth_body.identity_handshake.is_some() {
            return Err("versioned identity handshake requires its own verification".into());
        }
        let device_identity = handler.lock().unwrap().device_identity()?;
        if !matches!(
            device_identity,
            omt_common::identity_signature::IdentityPublicKey::Ed25519(_)
        ) {
            drop(reply_permit_2);
            let reply = AuthBody {
                ecdh_pub_echo: auth_body.ecdh_pub,
                challenge:
                    b"Device requires the versioned terminal identity handshake; upgrade omta"
                        .to_vec(),
                ..Default::default()
            };
            reply_permit.send(auth_frame(
                &header.sid,
                MsgType::TypeAuth,
                "identity_handshake_required",
                &reply,
            )?);
            return Ok(());
        }

        // Parse auth_method from challenge field (UTF-8 bytes)
        let auth_method = String::from_utf8(auth_body.challenge.clone()).unwrap_or_default();

        // ── OPAQUE PAKE dispatch (gitea#25) ─────────────────────────────
        // The password path is now a three-frame TYPE_AUTH exchange:
        //   KE1 (pake_request)  → KE2 reply (pake_response, status
        //   "pake_continue") right here, and KE3 (pake_finish) rides the
        //   normal handle_auth_request flow below. Mixed-field frames are
        //   rejected outright: a password path that is not exactly one of
        //   these two shapes terminates the attempt (never falls through
        //   to ed25519).
        if !auth_body.pake_request.is_empty() {
            if !auth_body.pake_finish.is_empty() {
                note_ingress_violation(
                    ingress,
                    ws_origin,
                    "auth: PAKE frame carries both request and finish",
                );
                return Err(format!("{}: mixed pake fields", TRIP_ERR));
            }
            let Some(handler_arc) = auth_handler.as_ref() else {
                return Err(
                    "no identity key configured on device — E2E encryption required".into(),
                );
            };
            let handler = handler_arc.lock().unwrap();
            let ke2 = handler.pake_begin(
                &header.sid,
                &auth_body.ecdh_pub,
                &auth_body.pake_request,
                auth_body.register_key,
                auth_body.auth_issued_at,
                &auth_body.user_pubkey_raw,
            );
            // The browser needs the device's identity pubkey for the PAKE
            // context/identifiers at ClientLogin::finish time — it cannot
            // know it before any reply (password auth is precisely the
            // first-connect path). Riding it on KE2 binds the login to the
            // device identity the SERVER actually holds: a relay swapping
            // the bytes makes the client's finish disagree with the
            // server's identifiers and the login dies (fail-closed).
            let device_pubkey_raw = handler.pubkey_raw();
            drop(handler);
            match ke2 {
                Ok(ke2) => {
                    // KE2-only reply: no session key yet, no AUTH_SUCCESS
                    // semantics — the browser must answer with KE3.
                    let reply = AuthBody {
                        pake_response: ke2,
                        ecdh_pub_echo: auth_body.ecdh_pub.clone(),
                        pubkey_raw: device_pubkey_raw,
                        ..Default::default()
                    };
                    let reply_header = Header {
                        sid: header.sid.clone(),
                        r#type: MsgType::TypeAuth as i32,
                        status: "pake_continue".to_string(),
                        ..Default::default()
                    };
                    let frame = encode_frame(&reply_header, &reply.encode_to_vec())
                        .map_err(|e| e.to_string())?;
                    use base64::Engine;
                    drop(reply_permit_2);
                    reply_permit.send(TerminalMessage {
                        msg_type: "__raw_frame".into(),
                        session_id: header.sid.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(&frame),
                        ..Default::default()
                    });
                    return Ok(());
                }
                Err(e) => {
                    let error_msg = e.to_string();
                    if note_ingress_violation(
                        ingress,
                        ws_origin,
                        &format!(
                            "auth: pake KE1 rejected for session {}: {}",
                            header.sid, error_msg
                        ),
                    ) {
                        return Err(format!("{}: auth rejections", TRIP_ERR));
                    }
                    drop(reply_permit_2);
                    let reply = AuthBody {
                        challenge: error_msg.as_bytes().to_vec(),
                        ecdh_pub_echo: auth_body.ecdh_pub.clone(),
                        ..Default::default()
                    };
                    let reply_header = Header {
                        sid: header.sid.clone(),
                        r#type: MsgType::TypeAuth as i32,
                        status: "unauthorized".to_string(),
                        ..Default::default()
                    };
                    let frame = encode_frame(&reply_header, &reply.encode_to_vec())
                        .map_err(|e| e.to_string())?;
                    use base64::Engine;
                    reply_permit.send(TerminalMessage {
                        msg_type: "__raw_frame".into(),
                        session_id: header.sid.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(&frame),
                        ..Default::default()
                    });
                    return Ok(());
                }
            }
        }

        // #66 phase 4a: extract the browser's user-intent signing pubkey
        // (32 bytes Ed25519). Field absent or wrong length ⇒ pre-#66
        // browser; trusted_users is left unchanged for this session and
        // rename intent verification will fall through to the legacy
        // unsigned path (with `deprecated_unsigned: true` in ack). Any
        // tampering by omts is bounded by the AUTH ECDH-derived transport
        // key — the AuthBody contents are integrity-anchored to the X25519
        // handshake that has not yet completed at this exact line, so a
        // malicious user_pubkey here is detectable downstream when the
        // browser's subsequent rename intent fails to verify against THIS
        // pubkey. We capture the bytes here; insertion into the registry
        // happens AFTER auth_handler.handle_auth_request succeeds, so a
        // failed-auth attacker can never seed the registry.
        // (codex r1 P2-6) A finalization on a non-password method is
        // hostile framing: the field is ignored nowhere and rejected here,
        // before any handshake work runs.
        if auth_method != "password" && !auth_body.pake_finish.is_empty() {
            note_ingress_violation(
                ingress,
                ws_origin,
                "auth: pake finish on a non-password method",
            );
            return Err(format!("{}: malformed pake frame", TRIP_ERR));
        }

        let candidate_user_pubkey: Option<[u8; 32]> = if auth_body.user_pubkey_raw.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&auth_body.user_pubkey_raw);
            Some(arr)
        } else {
            None
        };

        let mut handler = handler.lock().unwrap();

        // Try auth — on failure, send rejection reply.
        let result = {
            let mut mgr = reconnect_mgr.lock().unwrap();
            // qwen Q14 fix: bind user_pubkey_raw into the signed bytes so a
            // compromised omts cannot substitute it post-relay. Empty bytes
            // (pre-#66 browser) collapses to legacy 3-field layout — old
            // signatures still verify because appending nothing is a no-op.
            handler.handle_auth_request(
                &header.sid,
                &auth_body.ecdh_pub,
                &auth_method,
                &auth_body.pubkey,
                &auth_body.signature,
                &auth_body.user_pubkey_raw,
                &auth_body.pake_finish,
                auth_body.register_key,
                auth_body.auth_issued_at,
                &mut mgr,
            )
        };
        let result = match result {
            Ok(r) => {
                // #66 phase 4a: now that auth_handler has authorized this
                // browser (Ed25519 sig + authorized_keys check), seed the
                // user-intent pubkey into the trusted-users registry. From
                // this point on, the rename-intent verifier will accept
                // signatures produced by this browser's user_priv. The
                // registry survives across sessions (multi-observer pattern);
                // duplicate inserts are idempotent.
                if let Some(pk) = candidate_user_pubkey {
                    register_authenticated_user(trusted_users, pk, r.grant);
                    tracing::info!(
                        "auth: registered user_pubkey for session {} (registry size now {})",
                        header.sid,
                        trusted_users.len()
                    );
                }
                r
            }
            Err(e) => {
                let error_msg = e.to_string();
                // Rejections are normal auth friction in ones and twos, but a
                // flood of them is hostile traffic — feed the breaker.
                if note_ingress_violation(
                    ingress,
                    ws_origin,
                    &format!("auth: rejected for session {}: {}", header.sid, error_msg),
                ) {
                    return Err(format!("{}: auth rejections", TRIP_ERR));
                }

                // A rejection carries no SESSION_KEY: release the second
                // slot before replying so capacity-1 channels cannot stall.
                drop(reply_permit_2);

                // Send rejection reply
                let reply = AuthBody {
                    challenge: error_msg.as_bytes().to_vec(),
                    ecdh_pub_echo: auth_body.ecdh_pub.clone(),
                    ..Default::default()
                };
                let reply_header = Header {
                    sid: header.sid.clone(),
                    r#type: MsgType::TypeAuth as i32,
                    status: "unauthorized".to_string(),
                    ..Default::default()
                };
                let reply_body = reply.encode_to_vec();
                let frame = encode_frame(&reply_header, &reply_body).map_err(|e| e.to_string())?;

                use base64::Engine;
                reply_permit.send(TerminalMessage {
                    msg_type: "__raw_frame".into(),
                    session_id: header.sid.clone(),
                    data: base64::engine::general_purpose::STANDARD.encode(&frame),
                    ..Default::default()
                });
                return Ok(());
            }
        };

        // Shared session key for this sid.
        //
        // `result.session_key` is really the per-browser transport key derived
        // from ECDH(device_ephemeral, browser_ephemeral); each observer derives
        // a different one. We use it ONLY to wrap the shared AES-256 session
        // key (stored in SessionKeyStore) and hand it to this browser via a
        // TYPE_SESSION_KEY frame — so late-joining observers inherit the same
        // symmetric key instead of racing their own transport key into the
        // store and silently invalidating earlier observers' decrypts.
        let browser_fp_aad: Vec<u8> = result.browser_verifying_key.as_bytes().to_vec();
        let (wrapped_kv, wrapped_payload, is_first_observer) = {
            let mut store = key_store.lock().unwrap();
            // gitea#8 F09: the authenticated viewer fingerprint for THIS
            // handshake — the relay's refresh dispatcher validates
            // SnapshotRequestV2.viewer_id against exactly this set.
            let viewer_fp = {
                use ring::digest::{SHA256, digest};
                let d = digest(&SHA256, &browser_fp_aad);
                let mut fp = [0u8; 32];
                fp.copy_from_slice(d.as_ref());
                fp
            };
            store.record_authenticated_viewer(&header.sid, viewer_fp);
            let was_empty = !store.has(&header.sid);
            if was_empty {
                let _ = store.insert_random(&header.sid, 1);
            }
            let (kv, payload) = store
                .wrap_session_key_for_browser(&header.sid, &result.session_key, &browser_fp_aad)
                .map_err(|e| format!("wrap session_key: {}", e))?;
            (kv, payload, was_empty)
        };

        // Spawn a per-session heartbeat task that feeds the browser stall detector.
        // Runs every 10s, stops when the session key disappears (session closed /
        // rekey replaced, etc.). Uses the same E2E send path as TypeOutput.
        // Only the first observer triggers it — subsequent observers join an
        // already-running session and must NOT double up the heartbeat stream.
        if is_first_observer {
            spawn_heartbeat_task(header.sid.clone(), key_store.clone(), reply_tx.clone());
        }

        // Token was issued inside handle_auth_request so the ecdh_signature
        // covers it atomically — no separate mgr.issue() here (see #53).
        let token = result.reconnect_token;

        let sender_id = handler.next_sender_id();

        // Deliver the shared session key to this browser, wrapped with its
        // transport key. Browsers already queue TYPE_SESSION_KEY when it
        // lands before TYPE_AUTH reply, so sending it first keeps the attach
        // path robust on transports that occasionally drop the first of two
        // back-to-back control frames (observed on the Android Tauri ws_proxy
        // path). The `pubkey_fingerprint` field doubles as recipient ID —
        // other observers receiving this broadcast will fail the AAD check and
        // silently skip the frame instead of trying to rotate their key.
        let sk_body = omt_common::proto::SessionKeyBody {
            kv: wrapped_kv,
            key: wrapped_payload,
            pubkey_fingerprint: browser_fp_aad,
        };
        let sk_header = Header {
            sid: header.sid.clone(),
            r#type: MsgType::TypeSessionKey as i32,
            ..Default::default()
        };
        let sk_frame =
            encode_frame(&sk_header, &sk_body.encode_to_vec()).map_err(|e| e.to_string())?;
        reply_permit.send(TerminalMessage {
            msg_type: "__raw_frame".into(),
            session_id: header.sid.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(&sk_frame),
            ..Default::default()
        });

        // AUTH_REPLY carries a canonical-message ecdh_signature (#53).
        let pubkey_raw = handler.pubkey_raw();
        let bootstrap_fingerprint = match handler.bootstrap_fingerprint() {
            Ok(Some(fingerprint)) => fingerprint.to_vec(),
            Ok(None) => Vec::new(),
            Err(error) => {
                tracing::warn!(
                    "auth: bootstrap fingerprint unavailable for session {}: {}",
                    header.sid,
                    error
                );
                Vec::new()
            }
        };
        let reply = AuthBody {
            ecdh_pub: result.reply_ecdh_pub,
            signature: Vec::new(),
            pubkey: result.reply_pubkey_fingerprint,
            reconnect_token: token.to_vec(),
            sender_id,
            challenge: Vec::new(),
            ecdh_signature: result.ecdh_signature.to_vec(),
            key_confirm: crate::auth::compute_key_confirm(&result.session_key).to_vec(),
            pake_request: Vec::new(),
            pake_response: Vec::new(),
            pake_finish: Vec::new(),
            // Echo the initiator's ecdh_pub so the browser can silently
            // discard broadcast replies belonging to another observer before
            // attempting ECDH (which would otherwise derive the wrong
            // transport key and fire a false-positive MITM banner).
            ecdh_pub_echo: result.browser_ecdh_pub.clone(),
            // Raw 32-byte Ed25519 verifying key — lets browsers Ed25519-verify
            // subsequent signed attestations without an extra round-trip.
            // Legacy `pubkey` above is a SHA-256 fingerprint; keep both for
            // back-compat.
            pubkey_raw,
            // omtc → browser direction: we don't carry a user_pubkey here.
            // The user pubkey is browser-originated only.
            user_pubkey_raw: Vec::new(),
            bootstrap_fingerprint,
            // gitea#9 fields are browser → omtc only; the reply never sets them.
            register_key: false,
            auth_issued_at: 0,
            identity_handshake: None,
        };

        let reply_header = Header {
            sid: header.sid.clone(),
            r#type: MsgType::TypeAuth as i32,
            ..Default::default()
        };
        let reply_body = reply.encode_to_vec();
        let frame = encode_frame(&reply_header, &reply_body).map_err(|e| e.to_string())?;

        use base64::Engine;
        reply_permit_2.send(TerminalMessage {
            msg_type: "__raw_frame".into(),
            session_id: header.sid.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(&frame),
            ..Default::default()
        });

        // Truthful as of the permit fix: both replies are queued (a full
        // queue now backpressures above instead of dropping the reply).
        tracing::info!(
            "auth: handshake complete for session {}, sender_id={}, first_observer={}",
            header.sid,
            sender_id,
            is_first_observer,
        );
        Ok(())
    }

    fn rekey_reply_message(
        session_id: &str,
        status: &str,
        reply: &RekeyBody,
    ) -> Result<TerminalMessage, String> {
        let reply_header = Header {
            sid: session_id.to_string(),
            r#type: MsgType::TypeRekey as i32,
            status: status.to_string(),
            ..Default::default()
        };
        let frame = encode_frame(&reply_header, &reply.encode_to_vec())
            .map_err(|e| format!("encode rekey reply: {e}"))?;

        use base64::Engine;
        Ok(TerminalMessage {
            msg_type: "__raw_frame".into(),
            session_id: session_id.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(&frame),
            ..Default::default()
        })
    }

    /// Verify the pinned connection signature and refresh the one-use token.
    #[allow(clippy::too_many_arguments)]
    fn handle_type_rekey(
        header: &Header,
        body: &[u8],
        _key_store: &Arc<std::sync::Mutex<SessionKeyStore>>,
        reconnect_mgr: &Arc<std::sync::Mutex<ReconnectTokenManager>>,
        auth_handler: &Option<Arc<std::sync::Mutex<AuthHandler>>>,
        reply_tx: &mpsc::Sender<TerminalMessage>,
        ingress: &crate::ingress::IngressGuard,
        ws_origin: bool,
    ) -> Result<(), String> {
        let rekey_body = RekeyBody::decode(body).map_err(|e| format!("decode RekeyBody: {}", e))?;
        let reject = || {
            if note_ingress_violation(
                ingress,
                ws_origin,
                &format!("rekey: rejected request for session {}", header.sid),
            ) {
                return Err(format!("{}: rekey rejections", TRIP_ERR));
            }
            let reply = rekey_reply_message(
                &header.sid,
                "unauthorized",
                &RekeyBody {
                    sender_id: rekey_body.sender_id,
                    ecdh_pub_echo: rekey_body.ecdh_pub.clone(),
                    ..Default::default()
                },
            )?;
            // The violation was counted above. A full reply queue is local.
            reply_tx
                .try_send(reply)
                .map_err(|e| format!("{NO_COUNT_ERR}send rekey reply: {e}"))
        };

        let proof = reconnect_mgr.lock().unwrap().verify_rekey(
            &header.sid,
            &rekey_body.reconnect_token,
            &rekey_body.ecdh_pub,
            &rekey_body.signature,
        );
        let verified = match proof {
            Ok(proof) => proof,
            Err(err) => {
                tracing::debug!(
                    "rekey: verification failed for session {}: {}",
                    header.sid,
                    err
                );
                return reject();
            }
        };

        // AUTH locks the handler before the token store. Query authorized_keys
        // with no token store lock held, then re-check the proof's generation.
        let revoked = verified.grant == crate::e2e_crypto::SessionGrant::AuthorizedKeys
            && auth_handler.as_ref().is_some_and(|handler| {
                handler
                    .lock()
                    .unwrap()
                    .authorization_of_connection_fingerprint(&verified.fingerprint)
                    == crate::ssh_keys::KeyAuthorization::Revoked
            });

        // Leave the valid token retryable when local backpressure would drop
        // a successful reply. A confirmed revocation takes effect immediately.
        let reply_permit = if revoked {
            None
        } else {
            Some(
                reply_tx
                    .try_reserve()
                    .map_err(|e| format!("{NO_COUNT_ERR}send rekey reply: {e}"))?,
            )
        };
        let refresh = reconnect_mgr
            .lock()
            .unwrap()
            .finish_rekey(verified, revoked);
        let (new_token, reply_permit) = match (refresh, reply_permit) {
            (Ok(token), Some(permit)) => (token, permit),
            (Err(err), permit) => {
                drop(permit);
                tracing::debug!("rekey: refresh failed for session {}: {}", header.sid, err);
                return reject();
            }
            (Ok(_), None) => unreachable!("revoked reconnect cannot refresh"),
        };

        // Echo the initiator's request nonce so observers that receive the
        // broadcast reply but did not initiate this exact rekey silently drop it.
        let reply = RekeyBody {
            new_reconnect_token: new_token.to_vec(),
            sender_id: rekey_body.sender_id,
            reconnect_token: Vec::new(),
            ecdh_pub: Vec::new(),
            signature: Vec::new(),
            key_confirm: Vec::new(),
            ecdh_pub_echo: rekey_body.ecdh_pub.clone(),
        };

        let message = rekey_reply_message(&header.sid, "", &reply)
            .map_err(|e| format!("{NO_COUNT_ERR}{e}"))?;
        reply_permit.send(message);

        tracing::info!("rekey: reconnect successful for session {}", header.sid);
        Ok(())
    }

    /// Spawn a per-session heartbeat task.
    ///
    /// Fires a `TypeHeartbeat` (Class A, E2E-encrypted) every 10 seconds via the
    /// same outbound `TerminalMessage` channel that `TypeOutput` uses, which in
    /// turn encrypts the body via `encode_msg_with_encryption` — this keeps the
    /// heartbeat indistinguishable on the wire from real session output.
    ///
    /// The task exits when the session key is removed from `SessionKeyStore`
    /// (session closed) or when the `reply_tx` channel is dropped.
    fn spawn_heartbeat_task(
        sid: String,
        key_store: Arc<std::sync::Mutex<crate::e2e_crypto::SessionKeyStore>>,
        reply_tx: mpsc::Sender<TerminalMessage>,
    ) {
        tokio::spawn(async move {
            use omt_common::proto::HeartbeatBody;
            use prost::Message;
            use std::time::{Duration, SystemTime, UNIX_EPOCH};

            let mut tick = tokio::time::interval(Duration::from_secs(10));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // First tick fires immediately — skip it so we don't race with the
            // post-auth reply and so the first real heartbeat is +10s in.
            tick.tick().await;

            let mut seq: u64 = 0;
            loop {
                tick.tick().await;

                // Stop the heartbeat if the session key has been removed.
                {
                    let store = key_store.lock().unwrap();
                    if !store.has(&sid) {
                        tracing::debug!("heartbeat: session {} closed, stopping task", sid);
                        return;
                    }
                }

                seq += 1;
                let body = HeartbeatBody {
                    seq,
                    sent_at_ms: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0),
                    downlink_aux: None,
                };
                let body_bytes = body.encode_to_vec();
                use base64::Engine;
                let msg = TerminalMessage {
                    msg_type: "heartbeat".into(),
                    session_id: sid.clone(),
                    data: base64::engine::general_purpose::STANDARD.encode(&body_bytes),
                    ..Default::default()
                };
                if reply_tx.send(msg).await.is_err() {
                    tracing::debug!("heartbeat: reply channel closed for {}, stopping", sid);
                    return;
                }
            }
        });
    }

    /// Convert decoded header + plaintext body into a TerminalMessage.
    //
    // Note: chunked file-transfer types (TypeFileUploadChunk,
    // TypeFileUploadChunkResp, TypeFileDownloadStart, TypeFileDownloadStartResp,
    // TypeFileDownloadChunk, TypeFileTransferCancel) are intentionally absent
    // from the match below. They are intercepted in `handle_incoming_frame`
    // BEFORE this function is called (the dispatch tap), so any arm here
    // would be dead code.
    fn frame_parts_to_terminal_msg(header: Header, body: &[u8]) -> TerminalMessage {
        use omt_common::proto::{
            CreateBody, FileOpBody, MsgType as MsgTypeInner, P2pSignalBody, RefreshBody,
            ResizeBody, msg_type_to_str,
        };

        let msg_type_enum =
            MsgTypeInner::try_from(header.r#type).unwrap_or(MsgTypeInner::TypeOutput);
        let msg_type_str = msg_type_to_str(msg_type_enum);

        let mut msg = TerminalMessage {
            session_id: header.sid,
            status: header.status,
            exit_code: header.exit_code,
            name: header.name,
            device_id: header.device_id,
            req_id: header.req_id,
            // Multi-node (#197 §4): reconnect_hint carries its target in the
            // header — dropping it here silently disarmed the device-side
            // `node_id > 0` gate (found live on test-host: the hint frame fell
            // through to "unknown message type" and the device never moved).
            node_id: header.node_id as i32,
            // P2P data plane (#208 §4): p2p_state carries the viewer id in
            // the header (omtc is the reporting authority; on this device-side
            // decode path it is mostly pass-through, kept for parity with the
            // shared converter).
            sender_id: header.sender_id,
            ..Default::default()
        };

        match msg_type_enum {
            MsgTypeInner::TypeOutput => {
                msg.msg_type = "output".to_string();
                use base64::Engine;
                msg.data = base64::engine::general_purpose::STANDARD.encode(body);
            }
            MsgTypeInner::TypeInput => {
                msg.msg_type = "input".to_string();
                msg.data = String::from_utf8_lossy(body).to_string();
            }
            MsgTypeInner::TypeCreate => {
                msg.msg_type = "create".to_string();
                if let Ok(b) = CreateBody::decode(body) {
                    msg.cmd = b.cmd;
                    msg.args = b.args;
                    msg.cwd = b.cwd;
                    msg.cols = b.cols as i32;
                    msg.rows = b.rows as i32;
                    msg.env = b.env;
                    // #211: agent creation nonce rides base64 in data (empty
                    // when absent — human-created / pre-#211 browsers). Keep
                    // in lockstep with omt-common's frame_to_terminal_msg.
                    if !b.create_nonce.is_empty() {
                        use base64::Engine;
                        msg.data =
                            base64::engine::general_purpose::STANDARD.encode(&b.create_nonce);
                    }
                }
            }
            MsgTypeInner::TypeResize => {
                msg.msg_type = "resize".to_string();
                if let Ok(b) = ResizeBody::decode(body) {
                    msg.cols = b.cols as i32;
                    msg.rows = b.rows as i32;
                }
            }
            MsgTypeInner::TypeRefresh => {
                msg.msg_type = "refresh".to_string();
                if let Ok(b) = RefreshBody::decode(body) {
                    msg.max_bytes = b.max_bytes;
                    // gitea#8 first-request negotiation: surface the
                    // SnapshotRequestV2 submessage as base64 in msg.data so
                    // the device-side dispatcher can bind the viewer
                    // capability + identity (kept in lockstep with
                    // omt-common's frame_to_terminal_msg).
                    if let Some(req) = b.snapshot_v2 {
                        use base64::Engine;
                        msg.data =
                            base64::engine::general_purpose::STANDARD.encode(req.encode_to_vec());
                    }
                }
            }
            MsgTypeInner::TypeStatus => {
                // Class B per spec §6.1 — header-only. The connectivity status
                // arrives via `header.status`; `exit_code` via the header field.
                // Exit_code-bearing Class A status would arrive on the data-plane
                // side (TypeOutput / PTY end-of-stream) per §6.1.
                msg.msg_type = "status".to_string();
                // body is empty by Class B enforcement; do not attempt to decode
                // StatusBody here — that path was the exit_code-spoofing vector.
                debug_assert!(
                    body.is_empty(),
                    "TypeStatus body must be empty under Class B; guard failure"
                );
            }
            MsgTypeInner::TypeFileOp => {
                if let Ok(b) = FileOpBody::decode(body) {
                    msg.msg_type = b.op;
                    msg.cwd = b.path;
                    msg.data = String::from_utf8_lossy(&b.data).to_string();
                    if !b.error.is_empty() {
                        msg.status = b.error;
                    }
                } else {
                    msg.msg_type = "file_op".to_string();
                }
            }
            MsgTypeInner::TypeFilesCwd => {
                msg.msg_type = "files_cwd".to_string();
                msg.cwd = String::from_utf8_lossy(body).to_string();
            }
            MsgTypeInner::TypeSnapshot => {
                msg.msg_type = "snapshot".to_string();
                if let Ok(b) = RefreshBody::decode(body) {
                    msg.max_bytes = b.max_bytes;
                }
            }
            MsgTypeInner::TypeSnapshotV2 => {
                // gitea#8: binary SnapshotFrameV2 — base64 round-trip in
                // msg.data (AUTH / file-chunk pattern). MUST stay out of the
                // lossy UTF-8 default arm below, or every V2 frame body is
                // corrupted on the device-side hop.
                msg.msg_type = "snapshot_v2".to_string();
                use base64::Engine;
                msg.data = base64::engine::general_purpose::STANDARD.encode(body);
            }
            MsgTypeInner::TypeP2pSignal => {
                // P2P negotiation blob (#208): decode P2pSignalBody, preserve
                // the blob as base64 in msg.data (same pattern as AUTH).
                msg.msg_type = "p2p_signal".to_string();
                use base64::Engine;
                if let Ok(b) = P2pSignalBody::decode(body) {
                    msg.attempt = b.attempt;
                    msg.data = base64::engine::general_purpose::STANDARD.encode(b.blob);
                }
            }
            MsgTypeInner::TypeViewerP2pAck => {
                if let Ok(ack) = omt_common::proto::v3::ViewerP2pAckBody::decode(body) {
                    msg.msg_type = "p2p_ack".into();
                    msg.ack_seq = ack.watermark;
                    msg.ack_abandoned = ack.abandoned;
                    msg.ack_reset = ack.reset;
                }
            }
            MsgTypeInner::TypeP2pAck => {
                // Class B header-only (#208): the acked watermark rode in
                // header.seq. Mirrors the shared converter — keeping the two
                // in sync is pinned by p2p_converter_parity tests.
                msg.msg_type = "p2p_ack".to_string();
                msg.ack_seq = header.seq;
            }
            MsgTypeInner::TypeP2pState | MsgTypeInner::TypeP2pGrant => {
                // Class B header-only (#208): viewer id via header.sender_id
                // (copied in the struct init), state/decision via header.status.
                msg.msg_type = msg_type_str.to_string();
            }
            _ => {
                msg.msg_type = msg_type_str.to_string();
                msg.data = String::from_utf8_lossy(body).to_string();
            }
        }

        msg
    }

    #[cfg(test)]
    mod snapshot_v2_converter_parity_tests {
        use super::frame_parts_to_terminal_msg;
        use omt_common::proto::{self, v3};
        use omt_common::snapshot_v2::fixed_vectors;
        use prost::Message as _;

        fn hex(s: &str) -> Vec<u8> {
            let clean: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            (0..clean.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
                .collect()
        }

        fn b64(data: &[u8]) -> String {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(data)
        }

        /// gitea#8: the shared converter (omt-common proto.rs) and this
        /// parallel device-side converter must produce identical
        /// TerminalMessages for every Snapshot V2 fixed vector — this is the
        /// real test behind the long-standing "p2p_converter_parity" comment.
        #[test]
        fn snapshot_v2_vectors_match_shared_converter() {
            for v in fixed_vectors::ALL {
                let body = hex(v);
                let header = v3::Header {
                    sid: "s-demo".into(),
                    r#type: v3::MsgType::TypeSnapshotV2 as i32,
                    kv: 1,
                    seq: 101,
                    status: "snapshot".into(),
                    ..Default::default()
                };
                let frame = proto::encode_frame(&header, &body).unwrap();
                let shared = proto::frame_to_terminal_msg(&frame).unwrap();
                let parallel = frame_parts_to_terminal_msg(header, &body);
                assert_eq!(shared.msg_type, "snapshot_v2");
                assert_eq!(parallel.msg_type, "snapshot_v2");
                assert_eq!(shared.data, b64(&body), "shared keeps binary as base64");
                assert_eq!(parallel.data, shared.data, "parallel converter diverged");
                assert_eq!(parallel.status, shared.status);
                assert_eq!(parallel.session_id, shared.session_id);
                // The vector itself must also pass the structural validator.
                let decoded = v3::SnapshotFrameV2::decode(body.as_slice()).unwrap();
                omt_common::snapshot_v2::validate_frame(&decoded, "s-demo").unwrap();
            }
        }

        /// gitea#8: refresh negotiation parity — the device-side converter
        /// must surface RefreshBody.snapshot_v2 exactly like the shared one.
        #[test]
        fn refresh_negotiation_surfaces_like_shared_converter() {
            let req = v3::SnapshotRequestV2 {
                version: 2,
                viewer_id: vec![0x11; 32],
                viewer_conn_gen: vec![0x22; 16],
                req_id: vec![0x55; 16],
            };
            let body = v3::RefreshBody {
                max_bytes: 262144,
                snapshot_v2: Some(req.clone()),
            }
            .encode_to_vec();
            let header = v3::Header {
                sid: "s-demo".into(),
                r#type: v3::MsgType::TypeRefresh as i32,
                kv: 1,
                seq: 7,
                ..Default::default()
            };
            let frame = proto::encode_frame(&header, &body).unwrap();
            let shared = proto::frame_to_terminal_msg(&frame).unwrap();
            let parallel = frame_parts_to_terminal_msg(header, &body);
            assert_eq!(shared.max_bytes, parallel.max_bytes);
            assert_eq!(shared.data, b64(&req.encode_to_vec()));
            assert_eq!(
                parallel.data, shared.data,
                "negotiation lost on device side"
            );
        }
    }

    /// Extract the host[:port] portion from a URL for the Host header.
    /// (host-without-port, port) for the WS proxy tunnel target: an explicit
    /// :port wins, otherwise the scheme default (http→80, otherwise 443).
    /// IPv6 literals keep their brackets for the CONNECT authority but the
    /// socks5h path strips them inside tunnel_stream.
    fn split_host_port(host_maybe_port: &str, plain_http: bool) -> (String, u16) {
        let default_port: u16 = if plain_http { 80 } else { 443 };
        // [v6]:port — split on the LAST colon outside brackets
        if let Some(rest) = host_maybe_port.strip_prefix('[')
            && let Some((v6, tail)) = rest.split_once(']')
        {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(default_port);
            return (format!("[{v6}]"), port);
        }
        match host_maybe_port.rsplit_once(':') {
            Some((h, p))
                if !h.is_empty() && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) =>
            {
                match p.parse::<u16>() {
                    Ok(port) => (h.to_string(), port),
                    Err(_) => (host_maybe_port.to_string(), default_port),
                }
            }
            _ => (host_maybe_port.to_string(), default_port),
        }
    }

    /// #622 P3: per-connect WS proxy resolution, split out of
    /// `connect_once` so the mode matrix is unit-testable without env
    /// races (the system lookup is injected). Failure contract unchanged
    /// from the first cut: an unparseable value is an explicit error with
    /// the credential-bearing original redacted — never a silent direct
    /// connection.
    fn resolve_ws_proxy(
        mode: Option<crate::config::WsProxyMode>,
        custom_url: Option<&str>,
        env_raw: &str,
        system_lookup: impl FnOnce() -> Option<omt_common::proxy_tunnels::ProxyUrl>,
    ) -> Result<Option<omt_common::proxy_tunnels::ProxyUrl>, String> {
        use crate::config::WsProxyMode;
        use omt_common::proxy_tunnels::ProxyUrl;
        match mode {
            // follow / unset: the 4.2.31 first cut — OMTC_WS_PROXY decides.
            None | Some(WsProxyMode::Follow) => {
                if env_raw.is_empty() {
                    Ok(None)
                } else {
                    ProxyUrl::parse(env_raw)
                        .map(|p| Ok(Some(p)))
                        .unwrap_or_else(|| {
                            Err(format!(
                                "ws proxy: OMTC_WS_PROXY unparseable: {}",
                                ProxyUrl::redact_literal(env_raw)
                            ))
                        })
                }
            }
            // Explicit direct connection: the env var is deliberately
            // ignored (a desktop launcher leaking a proxy env must not
            // override the device's pinned choice).
            Some(WsProxyMode::None) => Ok(None),
            Some(WsProxyMode::System) => Ok(system_lookup()),
            Some(WsProxyMode::Custom) => {
                let raw = custom_url.map(str::trim).unwrap_or_default();
                if raw.is_empty() {
                    Err("ws proxy: ws_proxy_mode=custom but ws_proxy_url is unset \
                         (run: omtc proxy custom <url>)"
                        .to_string())
                } else {
                    ProxyUrl::parse(raw)
                        .map(|p| Ok(Some(p)))
                        .unwrap_or_else(|| {
                            Err(format!(
                                "ws proxy: ws_proxy_url unparseable: {}",
                                ProxyUrl::redact_literal(raw)
                            ))
                        })
                }
            }
        }
    }

    fn extract_host(url: &str) -> String {
        url.replace("https://", "")
            .replace("http://", "")
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    }

    #[cfg(test)]
    mod ws_proxy_split_tests {
        use super::*;
        use crate::config::WsProxyMode;
        use omt_common::proxy_tunnels::ProxyUrl;

        #[test]
        fn host_port_split_covers_scheme_defaults_and_explicit_ports() {
            // https 默认 443；显式端口赢；http 走 80
            assert_eq!(
                split_host_port("omt.example", false),
                ("omt.example".into(), 443)
            );
            assert_eq!(
                split_host_port("omt.example", true),
                ("omt.example".into(), 80)
            );
            assert_eq!(
                split_host_port("omt.example:7443", false),
                ("omt.example".into(), 7443)
            );
            // [v6] 字面量：括号保留给 CONNECT authority
            assert_eq!(split_host_port("[::1]:9443", false), ("[::1]".into(), 9443));
            assert_eq!(split_host_port("[::1]", false), ("[::1]".into(), 443));
            // 非端口冒号（不会出现在 extract_host 产物里，防御）
            assert_eq!(split_host_port("a:b", false), ("a:b".into(), 443));
        }

        /// The #622 P3 mode matrix: every (mode, custom url, env) outcome,
        /// without touching the process env (the env value and the system
        /// lookup are both injected).
        #[test]
        fn ws_proxy_mode_dispatch_matrix() {
            let good = "socks5://127.0.0.1:1080";
            let parsed = ProxyUrl::parse(good).unwrap();
            let sys = ProxyUrl::parse("http://sys-proxy:3128").unwrap();

            // follow / unset = first cut: env decides, env empty = direct.
            assert_eq!(
                resolve_ws_proxy(None, None, "", || unreachable!()).unwrap(),
                None
            );
            assert_eq!(
                resolve_ws_proxy(Some(WsProxyMode::Follow), None, good, || unreachable!()).unwrap(),
                Some(parsed.clone())
            );
            // Unparseable env: explicit error, redacted, never silent direct.
            let err = resolve_ws_proxy(None, None, "junk://x", || unreachable!()).unwrap_err();
            assert!(err.contains("OMTC_WS_PROXY"), "{err}");
            // Credentials in the bad value must not survive into the error.
            let err = resolve_ws_proxy(None, None, "socks5://u:secretpw@[::1", || unreachable!())
                .unwrap_err();
            assert!(!err.contains("secretpw"), "{err}");

            // none: the env var is deliberately ignored.
            assert_eq!(
                resolve_ws_proxy(Some(WsProxyMode::None), None, good, || unreachable!()).unwrap(),
                None
            );

            // system: whatever the (injected) lookup says, both outcomes.
            assert_eq!(
                resolve_ws_proxy(Some(WsProxyMode::System), None, "", || Some(sys.clone()))
                    .unwrap(),
                Some(sys)
            );
            assert_eq!(
                resolve_ws_proxy(Some(WsProxyMode::System), None, good, || None).unwrap(),
                None
            );

            // custom: conf url wins, env is not consulted.
            assert_eq!(
                resolve_ws_proxy(
                    Some(WsProxyMode::Custom),
                    Some("  http://10.0.0.9:8118  "),
                    good,
                    || unreachable!()
                )
                .unwrap()
                .unwrap()
                .display,
                "http://10.0.0.9:8118"
            );
            // Unset / blank custom url = explicit error, not a fallback.
            let err = resolve_ws_proxy(Some(WsProxyMode::Custom), None, "", || unreachable!())
                .unwrap_err();
            assert!(err.contains("ws_proxy_url is unset"), "{err}");
            let err =
                resolve_ws_proxy(Some(WsProxyMode::Custom), Some("  "), "", || unreachable!())
                    .unwrap_err();
            assert!(err.contains("ws_proxy_url is unset"), "{err}");
            // Bad custom url (unknown scheme): redacted error (credentials
            // never leak — the value below parses to None precisely because
            // the scheme is outside the http/socks5/socks5h whitelist).
            let err = resolve_ws_proxy(
                Some(WsProxyMode::Custom),
                Some("junk://user:hunter2@x"),
                "",
                || unreachable!(),
            )
            .unwrap_err();
            assert!(err.contains("ws_proxy_url unparseable"), "{err}");
            assert!(!err.contains("hunter2"), "{err}");
            // r3-p (review omtn-p3d-r13 [P2]): the literal entry refuses an
            // empty/TAB port, so the error must not echo it as a repaired
            // usable `:1080` (the URL-library display used to).
            for raw in ["socks5://proxy.invalid:", "socks5://proxy.invalid:10\t80"] {
                let err =
                    resolve_ws_proxy(Some(WsProxyMode::Custom), Some(raw), "", || unreachable!())
                        .unwrap_err();
                assert!(err.contains("ws_proxy_url unparseable"), "{raw}: {err}");
                assert!(
                    !err.contains("1080"),
                    "{raw}: refused port printed as usable: {err}"
                );
                let err = resolve_ws_proxy(None, None, raw, || unreachable!()).unwrap_err();
                assert!(err.contains("OMTC_WS_PROXY unparseable"), "{raw}: {err}");
                assert!(
                    !err.contains("1080"),
                    "{raw}: refused port printed as usable: {err}"
                );
            }
        }
    }

    #[cfg(test)]
    mod hint_decode_tests {
        use super::*;

        #[test]
        fn reconnect_hint_node_id_survives_device_decode_path() {
            // Regression (live-found on the test-host dual-node env,
            // 2026-08-31): the DEVICE-side converter dropped
            // Header.node_id, so the read loop's `node_id > 0` gate failed
            // and the hint frame fell through to the unknown-type handler —
            // the device never followed a migrate/drain hint. Encode
            // exactly what handle_migrate_device/drain_node send, decode
            // via the same conversion the read loop uses.
            let msg = omt_common::message::TerminalMessage {
                msg_type: "reconnect_hint".to_string(),
                device_id: "dev-1".to_string(),
                node_id: 2,
                ..Default::default()
            };
            let frame = omt_common::proto::terminal_msg_to_frame(&msg).unwrap();
            let (header, _hdr_bytes, body) = omt_common::frame::decode_frame(&frame).unwrap();
            let decoded = frame_parts_to_terminal_msg(header, body);
            assert_eq!(decoded.msg_type, "reconnect_hint");
            assert_eq!(
                decoded.node_id, 2,
                "device decode path must carry the hint's target node"
            );
        }

        #[test]
        fn create_nonce_survives_device_decode_path() {
            // #211 duplicate-converter regression: the device-side
            // frame_parts_to_terminal_msg must surface
            // CreateBody.create_nonce in `data` exactly like omt-common's
            // frame_to_terminal_msg, or the client's creation registry sees
            // an empty nonce for every agent create and every ack would
            // fail closed (agent write-allowance silently degrades to ask).
            use base64::Engine;
            let wire_msg = omt_common::message::TerminalMessage {
                msg_type: "create".to_string(),
                session_id: "sid-nonce".to_string(),
                cmd: "/bin/bash".to_string(),
                data: base64::engine::general_purpose::STANDARD.encode([0x5Au8; 32]),
                ..Default::default()
            };
            let frame = omt_common::proto::terminal_msg_to_frame(&wire_msg).unwrap();
            let (header, _hdr_bytes, body) = omt_common::frame::decode_frame(&frame).unwrap();
            let decoded = frame_parts_to_terminal_msg(header, body);
            assert_eq!(
                decoded.data, wire_msg.data,
                "device decode path must carry the creation nonce"
            );

            // Legacy create (no nonce): data stays empty on this path too.
            let legacy = omt_common::message::TerminalMessage {
                msg_type: "create".to_string(),
                session_id: "sid-nonce".to_string(),
                cmd: "/bin/bash".to_string(),
                ..Default::default()
            };
            let frame = omt_common::proto::terminal_msg_to_frame(&legacy).unwrap();
            let (header, _hdr_bytes, body) = omt_common::frame::decode_frame(&frame).unwrap();
            let decoded = frame_parts_to_terminal_msg(header, body);
            assert_eq!(decoded.data, "", "absent nonce must not fabricate data");
        }
    }

    #[cfg(test)]
    mod chunked_dispatch_tests {
        //! Integration test for the chunked file-transfer dispatch tap.
        //!
        //! Pins the proto-arm ordering, the `msg_type` reply strings, the
        //! base64 body round-trip, and the on-disk side effect (file lands
        //! at `<path>/<name>` after a single is_final chunk). Without this
        //! test, a typo like `"file_upload_chunk_rsp"` would silently
        //! break the round-trip with no compile-time signal.
        use super::*;
        use omt_common::proto::v3::FileUploadChunkRespBody;
        use prost::Message;

        async fn dispatch_file_request(
            client: &TerminalClient,
            kind: MsgType,
            body: impl Message,
            seq: &mut u64,
            cancel: &CancellationToken,
            replies: &mpsc::Sender<TerminalMessage>,
        ) {
            let header = Header {
                sid: "cancel-test".into(), r#type: kind as i32,
                kv: 1, sender_id: 1, seq: *seq, ..Default::default()
            };
            let mut plaintext = vec![omt_common::frame::COMP_NONE];
            plaintext.extend(body.encode_to_vec());
            let sealed = FrameCrypto::encrypt(&[42; 32], 1, seq, &header.encode_to_vec(), &plaintext).unwrap();
            let frame = encode_frame(&header, &sealed).unwrap();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = Arc::new(|_| panic!("file frame escaped dispatch"));
            assert!(matches!(client.process_binary_frame(&frame, &on_message, cancel, None, replies).await, FrameFlow::Forward));
        }

        #[tokio::test]
        async fn issue11_full_file_lane_keeps_cancel_for_active_and_queued_uploads() {
            use omt_common::proto::v3::{FileTransferCancelBody, FileUploadChunkBody};
            let dir = tempfile::tempdir().unwrap();
            let (client, _outbound) = TerminalClient::new("https://omts.example", "test-token");
            client.key_store.lock().unwrap().insert("cancel-test", [42; 32], 1);
            let store = client.transfer_store.clone();
            let parent = CancellationToken::new();
            let connection = store.connection_scope(&parent);
            let (replies, mut responses) = mpsc::channel(64);
            let mut seq = 1;
            let upload = |id: &str, is_final| FileUploadChunkBody {
                transfer_id: id.into(), chunk_idx: 0, is_final,
                total_size: if is_final { 3 } else { 6 }, name: id.into(),
                path: dir.path().to_string_lossy().into(), data: b"new".to_vec(), write_in_place: false,
            };
            dispatch_file_request(&client, MsgType::TypeFileUploadChunk, upload("active", false), &mut seq, connection.token(), &replies).await;
            tokio::time::timeout(Duration::from_secs(3), responses.recv()).await.unwrap().unwrap();
            assert_eq!(store.upload_count(), 1);

            let (started, start_rx) = tokio::sync::oneshot::channel();
            // The lane waits on a slow filesystem job, while ingress remains responsive.
            let (finish, finish_rx) = std::sync::mpsc::channel();
            store.enqueue_work(Box::new(move || {
                started.send(()).unwrap();
                finish_rx.recv_timeout(Duration::from_secs(10)).ok();
            })).unwrap();
            start_rx.await.unwrap();
            for index in 0..16 {
                let id = format!("queued-{index}");
                dispatch_file_request(&client, MsgType::TypeFileUploadChunk, upload(&id, index != 0), &mut seq, connection.token(), &replies).await;
            }
            for id in ["active", "queued-0"] {
                dispatch_file_request(&client, MsgType::TypeFileTransferCancel, FileTransferCancelBody {
                    transfer_id: id.into(), reason: "user cancel".into(), acked_bytes: 0,
                }, &mut seq, connection.token(), &replies).await;
            }
            finish.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let (done, finished) = tokio::sync::oneshot::channel();
                    if store.enqueue_work(Box::new(move || { done.send(()).ok(); })).is_ok() {
                        finished.await.unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            assert_eq!(store.upload_count(), 0, "both admitted cancellations must run");
            assert!(!dir.path().join("active").exists());
            assert!(!dir.path().join("queued-0").exists());
            for index in 1..16 {
                assert_eq!(std::fs::read(dir.path().join(format!("queued-{index}"))).unwrap(), b"new");
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 15, "cancelled partial files must be removed");
        }

        #[tokio::test]
        async fn issue11_disconnected_upload_releases_lane_even_with_full_reply_fifo() {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(crate::file_transfer::TransferStore::new());
            let parent = CancellationToken::new();
            let connection = store.connection_scope(&parent);
            let (replies, _receiver) = mpsc::channel(1);
            replies.send(TerminalMessage::default()).await.unwrap();
            let body = omt_common::proto::v3::FileUploadChunkBody {
                transfer_id: "blocked-reply".into(), chunk_idx: 0, is_final: true, total_size: 3,
                name: "written".into(), path: dir.path().to_string_lossy().into(), data: b"new".to_vec(),
                write_in_place: false,
            };
            let header = Header { sid: "s".into(), r#type: MsgType::TypeFileUploadChunk as i32, ..Default::default() };
            let work_store = store.clone();
            let cancel = connection.token().clone();
            let runtime = tokio::runtime::Handle::current();
            store.enqueue_for_connection(connection.token(), Box::new(move || {
                runtime.block_on(handle_chunked_file_frame(MsgType::TypeFileUploadChunk, &header, &body.encode_to_vec(), &work_store, &cancel, &replies, None)).unwrap();
            })).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !dir.path().join("written").exists() { tokio::task::yield_now().await; }
            }).await.unwrap();
            drop(connection);
            assert!(!parent.is_cancelled());
            let next = store.connection_scope(&parent);
            let (done, finished) = tokio::sync::oneshot::channel();
            store.enqueue_for_connection(next.token(), Box::new(move || { done.send(()).unwrap(); })).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), finished).await.unwrap().unwrap();
            // _receiver was never drained: cancellation released the old send.
        }

        #[tokio::test]
        async fn upload_chunk_dispatch_writes_file_and_replies() {
            use base64::Engine;
            let tmp = tempfile::TempDir::new().unwrap();
            let dest_dir = tmp.path().to_path_buf();
            let store = Arc::new(crate::file_transfer::TransferStore::new());
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(8);
            // The reply now rides the per-connection FIFO — spawn the same
            // forwarder the read loop runs so replies still reach reply_tx.
            let (fwd_tx, mut fwd_rx) = mpsc::channel::<TerminalMessage>(32);
            let fwd_into = reply_tx.clone();
            tokio::spawn(async move {
                while let Some(m) = fwd_rx.recv().await {
                    if fwd_into.send(m).await.is_err() {
                        break;
                    }
                }
            });
            let cancel = CancellationToken::new();

            let body = omt_common::proto::v3::FileUploadChunkBody {
                write_in_place: false,
                transfer_id: "T".to_string(),
                chunk_idx: 0,
                is_final: true,
                total_size: 5,
                name: "test.txt".to_string(),
                path: dest_dir.to_string_lossy().to_string(),
                data: b"hello".to_vec(),
            };
            let header = Header {
                sid: "sess1".to_string(),
                r#type: MsgType::TypeFileUploadChunk as i32,
                kv: 1,
                ..Default::default()
            };
            let plaintext = body.encode_to_vec();

            handle_chunked_file_frame(
                MsgType::TypeFileUploadChunk,
                &header,
                &plaintext,
                &store,
                &cancel,
                &fwd_tx,
                None,
            )
            .await
            .expect("upload chunk dispatch succeeds");

            // Drain first reply.
            let msg = reply_rx
                .recv()
                .await
                .expect("dispatch must emit a reply on reply_tx");
            assert_eq!(msg.msg_type, "file_upload_chunk_resp");
            assert_eq!(msg.session_id, "sess1");
            assert_eq!(msg.req_id, "T");

            // Body decodes as FileUploadChunkRespBody with done=true.
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .expect("reply data is valid base64");
            let resp = FileUploadChunkRespBody::decode(raw.as_slice())
                .expect("reply data decodes as FileUploadChunkRespBody");
            assert_eq!(resp.transfer_id, "T");
            assert_eq!(resp.chunk_idx, 0);
            assert_eq!(resp.error, "", "reply must report success");
            assert!(resp.done, "single is_final chunk must finalize");

            // Verify on-disk side effect: file landed at <dest_dir>/test.txt
            // with the chunk bytes.
            let final_path = dest_dir.join("test.txt");
            let written =
                std::fs::read(&final_path).expect("finalized file must exist at <path>/<name>");
            assert_eq!(written, b"hello");
        }

        /// `TerminalClient::set_file_size_limits` must reach the store the
        /// chunked dispatch actually consults (client.conf → handler).
        #[tokio::test]
        async fn file_size_limits_flow_from_client_into_transfer_store() {
            use base64::Engine;
            let tmp = tempfile::TempDir::new().unwrap();
            let (client, _rx) = TerminalClient::new("https://omts.example", "device-token");
            client.set_file_size_limits(1024, 0);
            let store = client.transfer_store.clone();

            let body = omt_common::proto::v3::FileUploadChunkBody {
                write_in_place: false,
                transfer_id: "T2".to_string(),
                chunk_idx: 0,
                is_final: false,
                total_size: 1025,
                name: "big.txt".to_string(),
                path: tmp.path().to_string_lossy().to_string(),
                data: b"x".to_vec(),
            };
            let header = Header {
                sid: "sess1".to_string(),
                r#type: MsgType::TypeFileUploadChunk as i32,
                kv: 1,
                ..Default::default()
            };
            let cancel = CancellationToken::new();
            let (fwd_tx, mut fwd_rx) = mpsc::channel::<TerminalMessage>(8);

            handle_chunked_file_frame(
                MsgType::TypeFileUploadChunk,
                &header,
                &body.encode_to_vec(),
                &store,
                &cancel,
                &fwd_tx,
                None,
            )
            .await
            .expect("upload chunk dispatch succeeds");

            let reply = fwd_rx.recv().await.expect("dispatch must emit a reply");
            assert_eq!(reply.msg_type, "file_upload_chunk_resp");
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&reply.data)
                .expect("reply data is valid base64");
            let resp = FileUploadChunkRespBody::decode(raw.as_slice())
                .expect("reply data decodes as FileUploadChunkRespBody");
            assert!(
                resp.error.contains("exceeds 1024-byte upload limit"),
                "got: {}",
                resp.error
            );
        }
    }

    #[cfg(test)]
    mod auth_reply_order_tests {
        use super::*;
        use base64::Engine;
        use ed25519_dalek::Signer;
        use ssh_key::PrivateKey;
        use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
        use ssh_key::public::Ed25519PublicKey;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tempfile::TempDir;
        use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

        fn ssh_private_key_from_seed(seed: [u8; 32], comment: &str) -> PrivateKey {
            let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
            let keypair = Ed25519Keypair {
                public: Ed25519PublicKey(signing.verifying_key().to_bytes()),
                private: Ed25519PrivateKey::from_bytes(&seed),
            };
            PrivateKey::new(KeypairData::Ed25519(keypair), comment)
                .expect("create test ssh private key")
        }

        fn browser_sign(
            browser_signing: &ed25519_dalek::SigningKey,
            peer_ecdh_pub: &[u8],
            session_id: &str,
        ) -> Vec<u8> {
            let mut msg =
                Vec::with_capacity("ed25519".len() + peer_ecdh_pub.len() + session_id.len());
            msg.extend_from_slice(b"ed25519");
            msg.extend_from_slice(peer_ecdh_pub);
            msg.extend_from_slice(session_id.as_bytes());
            browser_signing.sign(&msg).to_bytes().to_vec()
        }

        fn decode_raw_frame_type(msg: &TerminalMessage) -> MsgType {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .expect("frame data is base64");
            let (header, _) = omt_common::proto::decode_frame(&raw).expect("decode raw frame");
            MsgType::try_from(header.r#type).expect("valid msg type")
        }

        fn auth_handler_with_authorized_browser(
            browser_pubkey_line: &str,
            tmp: &TempDir,
        ) -> Option<Arc<Mutex<AuthHandler>>> {
            let omtc_key = ssh_private_key_from_seed([0x42; 32], "omtc-test-key");
            let ak_path = tmp.path().join("authorized_keys");
            std::fs::write(&ak_path, format!("{browser_pubkey_line}\n"))
                .expect("write authorized_keys");
            let ak_cache = Arc::new(Mutex::new(crate::ssh_keys::AuthorizedKeysCache::new(
                ak_path,
            )));
            Some(Arc::new(Mutex::new(AuthHandler::new(omtc_key, ak_cache))))
        }

        #[tokio::test]
        async fn auth_success_sends_session_key_before_auth_reply() {
            let tmp = TempDir::new().expect("tempdir");
            let browser_signing = ed25519_dalek::SigningKey::from_bytes(&[0xbb; 32]);
            let browser_ssh_key = ssh_private_key_from_seed([0xbb; 32], "browser-test-key");
            let browser_pubkey_line = browser_ssh_key
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let auth_handler = auth_handler_with_authorized_browser(&browser_pubkey_line, &tmp);

            let browser_secret = EphemeralSecret::random();
            let browser_public = X25519PublicKey::from(&browser_secret);
            let session_id = "auth-order-test";
            let auth_body = AuthBody {
                challenge: b"ed25519".to_vec(),
                ecdh_pub: browser_public.as_bytes().to_vec(),
                pubkey: browser_pubkey_line,
                signature: browser_sign(&browser_signing, browser_public.as_bytes(), session_id),
                user_pubkey_raw: Vec::new(),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.to_string(),
                r#type: MsgType::TypeAuth as i32,
                ..Default::default()
            };
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(8);

            handle_type_auth(
                &header,
                &auth_body.encode_to_vec(),
                &auth_handler,
                &key_store,
                &reconnect_mgr,
                &reply_tx,
                &trusted_users,
                &crate::ingress::IngressGuard::new(),
                true,
            )
            .await
            .expect("auth handler succeeds");

            let first = reply_rx.recv().await.expect("first raw frame");
            let second = reply_rx.recv().await.expect("second raw frame");
            assert_eq!(first.msg_type, "__raw_frame");
            assert_eq!(second.msg_type, "__raw_frame");
            assert_eq!(decode_raw_frame_type(&first), MsgType::TypeSessionKey);
            assert_eq!(decode_raw_frame_type(&second), MsgType::TypeAuth);
        }

        #[tokio::test]
        async fn auth_rejection_echoes_the_initiating_browser_ecdh_key() {
            let tmp = TempDir::new().expect("tempdir");
            let authorized_key = ssh_private_key_from_seed([0xaa; 32], "authorized-test-key");
            let authorized_pubkey_line = authorized_key
                .public_key()
                .to_openssh()
                .expect("encode authorized public key");
            let auth_handler = auth_handler_with_authorized_browser(&authorized_pubkey_line, &tmp);

            let browser_signing = ed25519_dalek::SigningKey::from_bytes(&[0xbb; 32]);
            let browser_ssh_key = ssh_private_key_from_seed([0xbb; 32], "browser-test-key");
            let browser_pubkey_line = browser_ssh_key
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let browser_secret = EphemeralSecret::random();
            let browser_public = X25519PublicKey::from(&browser_secret);
            let session_id = "auth-rejection-echo-test";
            let auth_body = AuthBody {
                challenge: b"ed25519".to_vec(),
                ecdh_pub: browser_public.as_bytes().to_vec(),
                pubkey: browser_pubkey_line,
                signature: browser_sign(&browser_signing, browser_public.as_bytes(), session_id),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.to_string(),
                r#type: MsgType::TypeAuth as i32,
                ..Default::default()
            };
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            // Capacity 2: the handler reserves slots for both replies up
            // front (a rejection only uses one). Production uses 256.
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(2);

            handle_type_auth(
                &header,
                &auth_body.encode_to_vec(),
                &auth_handler,
                &key_store,
                &reconnect_mgr,
                &reply_tx,
                &trusted_users,
                &crate::ingress::IngressGuard::new(),
                true,
            )
            .await
            .expect("semantic auth rejection should be a protocol reply");

            let raw_reply = reply_rx.recv().await.expect("auth rejection reply");
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&raw_reply.data)
                .expect("frame data is base64");
            let (reply_header, reply_body) =
                omt_common::proto::decode_frame(&raw).expect("decode auth rejection frame");
            let reply = AuthBody::decode(reply_body).expect("decode auth rejection body");

            assert_eq!(reply_header.status, "unauthorized");
            assert_eq!(reply.ecdh_pub_echo, browser_public.as_bytes());
        }

        // codex review 2026-09-08 (P1): with the old `let _ = try_send`, a
        // full outgoing queue silently dropped the SESSION_KEY/AUTH_REPLY
        // pair while the handler still reported success. The reserve-based
        // path must backpressure (block) instead — and the handshake frames
        // must arrive once the writer drains.
        #[tokio::test]
        async fn auth_replies_backpressure_instead_of_dropping_on_full_queue() {
            let tmp = TempDir::new().expect("tempdir");
            let browser_signing = ed25519_dalek::SigningKey::from_bytes(&[0xbb; 32]);
            let browser_ssh_key = ssh_private_key_from_seed([0xbb; 32], "browser-test-key");
            let browser_pubkey_line = browser_ssh_key
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let auth_handler = auth_handler_with_authorized_browser(&browser_pubkey_line, &tmp);

            let browser_secret = EphemeralSecret::random();
            let browser_public = X25519PublicKey::from(&browser_secret);
            let session_id = "auth-congestion-test";
            let auth_body = AuthBody {
                challenge: b"ed25519".to_vec(),
                ecdh_pub: browser_public.as_bytes().to_vec(),
                pubkey: browser_pubkey_line,
                signature: browser_sign(&browser_signing, browser_public.as_bytes(), session_id),
                user_pubkey_raw: Vec::new(),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.to_string(),
                r#type: MsgType::TypeAuth as i32,
                ..Default::default()
            };
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(2);

            // Fill the queue to capacity with non-handshake traffic.
            for i in 0..2 {
                reply_tx
                    .send(TerminalMessage {
                        msg_type: "output".into(),
                        session_id: session_id.into(),
                        data: i.to_string(),
                        ..Default::default()
                    })
                    .await
                    .expect("prefill");
            }

            let handle = tokio::spawn(async move {
                handle_type_auth(
                    &header,
                    &auth_body.encode_to_vec(),
                    &auth_handler,
                    &key_store,
                    &reconnect_mgr,
                    &reply_tx,
                    &trusted_users,
                    &crate::ingress::IngressGuard::new(),
                    true,
                )
                .await
                .expect("auth handler succeeds under backpressure");
            });

            // The handler must be BLOCKED on the first reserve, not finished
            // with the handshake replies silently dropped.
            for _ in 0..25 {
                tokio::task::yield_now().await;
            }
            assert!(
                !handle.is_finished(),
                "auth handler completed while the queue was full — replies were dropped"
            );

            // Drain: first the two prefill frames, then the handshake pair.
            let prefill1 = reply_rx.recv().await.expect("prefill 1");
            let prefill2 = reply_rx.recv().await.expect("prefill 2");
            assert_eq!(prefill1.msg_type, "output");
            assert_eq!(prefill2.msg_type, "output");
            let first = reply_rx.recv().await.expect("session key frame");
            let second = reply_rx.recv().await.expect("auth reply frame");
            assert_eq!(decode_raw_frame_type(&first), MsgType::TypeSessionKey);
            assert_eq!(decode_raw_frame_type(&second), MsgType::TypeAuth);
            handle.await.expect("auth task joins");
        }
    }

    #[cfg(test)]
    mod rekey_reply_tests {
        use super::*;
        use base64::{Engine, engine::general_purpose::STANDARD};
        use ed25519_dalek::Signer;
        use omt_common::proto::decode_frame;
        use prost::Message;
        use std::sync::Mutex;
        use std::time::Duration;

        #[tokio::test]
        async fn invalid_rekey_token_returns_addressed_unauthorized_reply() {
            let header = Header {
                sid: "sid-expired".into(),
                r#type: MsgType::TypeRekey as i32,
                ..Default::default()
            };
            let body = RekeyBody {
                reconnect_token: vec![0x44; 32],
                sender_id: 73,
                ecdh_pub: vec![0x66; 32],
                signature: vec![0x55; 64],
                ..Default::default()
            };
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);

            handle_type_rekey(
                &header,
                &body.encode_to_vec(),
                &key_store,
                &reconnect_mgr,
                &None,
                &reply_tx,
                &crate::ingress::IngressGuard::new(),
                true,
            )
            .expect("semantic rejection should be returned as a protocol reply");

            let raw_reply = reply_rx.recv().await.expect("rekey rejection reply");
            assert_eq!(raw_reply.msg_type, "__raw_frame");
            let frame = STANDARD
                .decode(&raw_reply.data)
                .expect("rekey reply frame is base64");
            let (reply_header, reply_body) = decode_frame(&frame).expect("decode rekey reply");
            let reply = RekeyBody::decode(reply_body).expect("decode rekey reply body");

            assert_eq!(reply_header.r#type, MsgType::TypeRekey as i32);
            assert_eq!(reply_header.status, "unauthorized");
            assert_eq!(reply.sender_id, 73);
            assert_eq!(reply.ecdh_pub_echo, vec![0x66; 32]);
        }

        #[tokio::test]
        async fn invalid_rekey_signature_returns_addressed_unauthorized_reply() {
            let session_id = "sid-bad-signature";
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&[0x33; 32]);
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let reconnect_token = reconnect_mgr.lock().unwrap().issue(
                session_id,
                &[0x11; 32],
                &[0x22; 32],
                &signing_key.verifying_key(),
            );
            let body = RekeyBody {
                reconnect_token: reconnect_token.to_vec(),
                sender_id: 74,
                ecdh_pub: vec![0x77; 32],
                signature: vec![0x55; 64],
                ..Default::default()
            };
            let header = Header {
                sid: session_id.into(),
                r#type: MsgType::TypeRekey as i32,
                ..Default::default()
            };
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);

            handle_type_rekey(
                &header,
                &body.encode_to_vec(),
                &key_store,
                &reconnect_mgr,
                &None,
                &reply_tx,
                &crate::ingress::IngressGuard::new(),
                true,
            )
            .expect("signature rejection should be returned as a protocol reply");

            let raw_reply = reply_rx.recv().await.expect("rekey rejection reply");
            let frame = STANDARD
                .decode(&raw_reply.data)
                .expect("rekey reply frame is base64");
            let (reply_header, reply_body) = decode_frame(&frame).expect("decode rekey reply");
            let reply = RekeyBody::decode(reply_body).expect("decode rekey reply body");

            assert_eq!(reply_header.status, "unauthorized");
            assert_eq!(reply.sender_id, 74);
            assert_eq!(reply.ecdh_pub_echo, vec![0x77; 32]);
            assert_eq!(
                reconnect_mgr.lock().unwrap().token_fingerprint(session_id),
                Some(reconnect_token),
                "a bad signature cannot consume the authenticated token"
            );
        }

        #[tokio::test]
        async fn valid_rekey_signature_binds_and_echoes_request_nonce() {
            let session_id = "sid-valid-rekey";
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&[0x33; 32]);
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let reconnect_mgr = Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )));
            let reconnect_token = reconnect_mgr.lock().unwrap().issue(
                session_id,
                &[0x11; 32],
                &[0x22; 32],
                &signing_key.verifying_key(),
            );
            let request_nonce = vec![0x88; 32];
            let mut sign_msg = Vec::new();
            sign_msg.extend_from_slice(&reconnect_token);
            sign_msg.extend_from_slice(&request_nonce);
            sign_msg.extend_from_slice(session_id.as_bytes());
            let body = RekeyBody {
                reconnect_token: reconnect_token.to_vec(),
                sender_id: 75,
                ecdh_pub: request_nonce.clone(),
                signature: signing_key.sign(&sign_msg).to_bytes().to_vec(),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.into(),
                r#type: MsgType::TypeRekey as i32,
                ..Default::default()
            };
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);
            let ingress = crate::ingress::IngressGuard::new();
            let body = body.encode_to_vec();

            reply_tx.try_send(TerminalMessage::default()).unwrap();
            let err = handle_type_rekey(
                &header, &body, &key_store, &reconnect_mgr, &None, &reply_tx, &ingress, true,
            )
            .unwrap_err();
            assert!(err.starts_with(NO_COUNT_ERR));
            assert_eq!(
                reconnect_mgr.lock().unwrap().token_fingerprint(session_id),
                Some(reconnect_token),
                "a full reply queue leaves the authenticated token retryable"
            );
            reply_rx.try_recv().unwrap();
            handle_type_rekey(
                &header, &body, &key_store, &reconnect_mgr, &None, &reply_tx, &ingress, true,
            )
            .expect("valid signed rekey should succeed");

            let raw_reply = reply_rx.recv().await.expect("rekey success reply");
            let frame = STANDARD
                .decode(&raw_reply.data)
                .expect("rekey reply frame is base64");
            let (reply_header, reply_body) = decode_frame(&frame).expect("decode rekey reply");
            let reply = RekeyBody::decode(reply_body).expect("decode rekey reply body");

            assert!(reply_header.status.is_empty());
            assert_eq!(reply.sender_id, 75);
            assert_eq!(reply.ecdh_pub_echo, request_nonce);
            assert_eq!(reply.new_reconnect_token.len(), 32);
        }

        // ---- issue #16 W3-03: REKEY re-checks authorized_keys ----

        fn authorized_keys_line(verifying: &ed25519_dalek::VerifyingKey) -> String {
            ssh_key::PublicKey::new(
                ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
                    verifying.to_bytes(),
                )),
                "browser-test-key",
            )
            .to_openssh()
            .expect("encode browser public key")
        }

        fn handler_over_authorized_keys(path: &std::path::Path) -> Arc<Mutex<AuthHandler>> {
            use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
            let omtc_seed = [0x42; 32];
            let omtc_key = ssh_key::PrivateKey::new(
                KeypairData::Ed25519(Ed25519Keypair {
                    public: ssh_key::public::Ed25519PublicKey(
                        ed25519_dalek::SigningKey::from_bytes(&omtc_seed)
                            .verifying_key()
                            .to_bytes(),
                    ),
                    private: Ed25519PrivateKey::from_bytes(&omtc_seed),
                }),
                "omtc-test-key",
            )
            .expect("create test ssh private key");
            let cache = Arc::new(Mutex::new(crate::ssh_keys::AuthorizedKeysCache::new(
                path.to_path_buf(),
            )));
            Arc::new(Mutex::new(AuthHandler::new(omtc_key, cache)))
        }

        fn fresh_reconnect_mgr() -> Arc<Mutex<ReconnectTokenManager>> {
            Arc::new(Mutex::new(ReconnectTokenManager::new(
                Duration::from_secs(300),
            )))
        }

        /// A correctly signed REKEY for `session_id` under the token most
        /// recently issued for it.
        fn signed_rekey(
            reconnect_mgr: &Arc<Mutex<ReconnectTokenManager>>,
            signing_key: &ed25519_dalek::SigningKey,
            session_id: &str,
        ) -> (Header, Vec<u8>) {
            let token = reconnect_mgr
                .lock()
                .unwrap()
                .token_fingerprint(session_id)
                .expect("a live token for the session");
            let request_nonce = vec![0x88; 32];
            let mut sign_msg = Vec::new();
            sign_msg.extend_from_slice(&token);
            sign_msg.extend_from_slice(&request_nonce);
            sign_msg.extend_from_slice(session_id.as_bytes());
            let body = RekeyBody {
                reconnect_token: token.to_vec(),
                sender_id: 9,
                ecdh_pub: request_nonce,
                signature: signing_key.sign(&sign_msg).to_bytes().to_vec(),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.into(),
                r#type: MsgType::TypeRekey as i32,
                ..Default::default()
            };
            (header, body.encode_to_vec())
        }

        /// Run one REKEY through the real handler; returns `(status, reply)`.
        async fn rekey_reply(
            auth_handler: &Option<Arc<Mutex<AuthHandler>>>,
            reconnect_mgr: &Arc<Mutex<ReconnectTokenManager>>,
            header: &Header,
            body: &[u8],
        ) -> (String, RekeyBody) {
            let key_store = Arc::new(Mutex::new(SessionKeyStore::new(Duration::from_secs(300))));
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);
            handle_type_rekey(
                header,
                body,
                &key_store,
                reconnect_mgr,
                auth_handler,
                &reply_tx,
                &crate::ingress::IngressGuard::new(),
                true,
            )
            .expect("a rekey is always answered with a protocol reply");
            let raw_reply = reply_rx.recv().await.expect("rekey reply");
            let frame = STANDARD
                .decode(&raw_reply.data)
                .expect("rekey reply frame is base64");
            let (reply_header, reply_body) = decode_frame(&frame).expect("decode rekey reply");
            let reply = RekeyBody::decode(reply_body).expect("decode rekey reply body");
            (reply_header.status, reply)
        }

        #[allow(clippy::type_complexity)]
        fn revoked_keys_setup() -> (
            tempfile::TempDir,
            std::path::PathBuf,
            ed25519_dalek::SigningKey,
            Option<Arc<Mutex<AuthHandler>>>,
            Arc<Mutex<ReconnectTokenManager>>,
        ) {
            let tmp = tempfile::TempDir::new().expect("tempdir");
            let ak_path = tmp.path().join("authorized_keys");
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&[0x33; 32]);
            std::fs::write(
                &ak_path,
                format!("{}\n", authorized_keys_line(&signing_key.verifying_key())),
            )
            .expect("write authorized_keys");
            let auth_handler = Some(handler_over_authorized_keys(&ak_path));
            let reconnect_mgr = fresh_reconnect_mgr();
            reconnect_mgr.lock().unwrap().issue(
                "sid-revocation",
                &[0x11; 32],
                &[0x22; 32],
                &signing_key.verifying_key(),
            );
            (tmp, ak_path, signing_key, auth_handler, reconnect_mgr)
        }

        /// A key the owner removed from authorized_keys must not keep its
        /// session alive by rekeying every token window.
        #[tokio::test]
        async fn rekey_is_refused_once_the_connection_key_leaves_authorized_keys() {
            let (_tmp, ak_path, signing_key, auth_handler, reconnect_mgr) = revoked_keys_setup();

            // While the key is listed the rekey goes through as before.
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, "sid-revocation");
            let (status, reply) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert!(status.is_empty(), "listed key must rekey: {status}");
            assert_eq!(reply.new_reconnect_token.len(), 32);

            // The owner deletes the line.
            std::fs::write(&ak_path, "# revoked by the owner\n").expect("rewrite authorized_keys");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, "sid-revocation");
            let (status, reply) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert_eq!(status, "unauthorized");
            assert!(
                reply.new_reconnect_token.is_empty(),
                "a revoked key gets no fresh token"
            );
            assert!(
                reconnect_mgr
                    .lock()
                    .unwrap()
                    .token_fingerprint("sid-revocation")
                    .is_none(),
                "the revoked session holds no reconnect token afterwards"
            );
        }

        #[tokio::test]
        async fn rekey_authorizes_the_authenticated_p384_key_by_openssh_fingerprint() {
            use omt_common::identity_signature::IdentityPublicKey;
            use p384::ecdsa::{Signature, SigningKey};
            use ssh_key::public::{EcdsaPublicKey, KeyData};

            let tmp = tempfile::tempdir().unwrap();
            let ak_path = tmp.path().join("authorized_keys");
            let signing_key = SigningKey::from_slice(&[0x42; 48]).unwrap();
            let key_data = KeyData::Ecdsa(EcdsaPublicKey::NistP384(
                signing_key.verifying_key().to_encoded_point(false),
            ));
            let public_key = ssh_key::PublicKey::new(key_data, "test");
            std::fs::write(&ak_path, public_key.to_openssh().unwrap() + "\n").unwrap();

            let auth_handler = Some(handler_over_authorized_keys(&ak_path));
            let reconnect_mgr = fresh_reconnect_mgr();
            let sid = "sid-p384-revocation";
            let token = reconnect_mgr.lock().unwrap().issue_authenticated(
                sid,
                &[0x11; 32],
                &[0x22; 32],
                IdentityPublicKey::EcdsaP384Sha384(*signing_key.verifying_key()),
                crate::e2e_crypto::SessionGrant::AuthorizedKeys,
            );
            let header = Header {
                sid: sid.into(),
                r#type: MsgType::TypeRekey as i32,
                ..Default::default()
            };
            let body = |token: &[u8], nonce: [u8; 32]| {
                let signed = [token, &nonce, sid.as_bytes()].concat();
                let signature: Signature = signing_key.sign(&signed);
                RekeyBody {
                    reconnect_token: token.to_vec(),
                    ecdh_pub: nonce.to_vec(),
                    signature: signature.to_bytes().to_vec(),
                    ..Default::default()
                }
                .encode_to_vec()
            };
            let (status, reply) = rekey_reply(
                &auth_handler,
                &reconnect_mgr,
                &header,
                &body(&token, [0x33; 32]),
            )
            .await;
            assert!(status.is_empty());
            assert_eq!(reply.new_reconnect_token.len(), 32);

            std::fs::write(&ak_path, "# revoked\n").unwrap();
            let (status, reply) = rekey_reply(
                &auth_handler,
                &reconnect_mgr,
                &header,
                &body(&reply.new_reconnect_token, [0x44; 32]),
            )
            .await;
            assert_eq!(status, "unauthorized");
            assert!(reply.new_reconnect_token.is_empty());
            assert!(reconnect_mgr.lock().unwrap().token_fingerprint(sid).is_none());
        }

        /// The task-book rule for W3-03: a file that cannot be read right now
        /// (an editor's atomic replace leaves it missing for a moment) must
        /// clear nothing — the rekey is refreshed exactly as before, and the
        /// file is consulted again once it is back.
        #[tokio::test]
        async fn rekey_still_refreshes_while_authorized_keys_is_unreadable() {
            let (_tmp, ak_path, signing_key, auth_handler, reconnect_mgr) = revoked_keys_setup();
            let session_id = "sid-revocation";

            // Prove the file is really being consulted before the gap.
            std::fs::write(&ak_path, "# emptied by the owner\n").expect("rewrite authorized_keys");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, _) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert_eq!(status, "unauthorized");

            // Re-authorize (new AUTH = new token), then hit the rename gap:
            // the path is missing.
            reconnect_mgr.lock().unwrap().issue(
                session_id,
                &[0x11; 32],
                &[0x22; 32],
                &signing_key.verifying_key(),
            );
            std::fs::write(
                &ak_path,
                format!("{}\n", authorized_keys_line(&signing_key.verifying_key())),
            )
            .expect("restore authorized_keys");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, _) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert!(status.is_empty(), "restored key must rekey: {status}");

            std::fs::remove_file(&ak_path).expect("simulate the atomic-replace gap");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, reply) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert!(
                status.is_empty(),
                "an unreadable file must not read as a revocation: {status}"
            );
            assert_eq!(
                reply.new_reconnect_token.len(),
                32,
                "nothing is cleared on a failed read"
            );

            // The file comes back without the key: now it is a revocation.
            std::fs::write(&ak_path, "# revoked by the owner\n").expect("rewrite authorized_keys");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, _) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert_eq!(status, "unauthorized");
        }

        /// Rewrite `path` so it names no key while THIS process cannot read
        /// it, and put the mtime back: the cache sees the length change,
        /// reloads — and the reload fails. Returns `false` where file modes
        /// cannot take effect (root reads through any of them).
        #[cfg(unix)]
        pub(super) fn revoke_key_while_unreadable(path: &std::path::Path) -> bool {
            use std::io::Write as _;
            use std::os::unix::fs::PermissionsExt as _;
            if unsafe { libc::getuid() } == 0 {
                eprintln!("skipping: root reads through any mode bits");
                return false;
            }
            let keep_mtime = std::fs::metadata(path)
                .and_then(|m| m.modified())
                .expect("authorized_keys mtime");
            // Opened for writing BEFORE read access goes away: the handle
            // keeps working whatever the mode bits say.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
                .expect("open for write");
            file.set_permissions(std::fs::Permissions::from_mode(0o000))
                .expect("drop read access");
            file.write_all(b"# revoked by the owner\n")
                .expect("rewrite without the key");
            file.set_times(std::fs::FileTimes::new().set_modified(keep_mtime))
                .expect("put the mtime back");
            true
        }

        /// issue #16, codex round 1: the unreadable window may end WITHOUT
        /// the file's mtime or length changing — read access simply comes
        /// back. The failed reload must be retried, or the key stays
        /// `Unverifiable` and keeps rekeying although the file has long
        /// been readable and no longer lists it.
        #[cfg(unix)]
        #[tokio::test]
        async fn rekey_sees_the_revocation_once_authorized_keys_is_readable_again() {
            use std::os::unix::fs::PermissionsExt as _;

            let (_tmp, ak_path, signing_key, auth_handler, reconnect_mgr) = revoked_keys_setup();
            let session_id = "sid-revocation";

            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, _) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert!(status.is_empty(), "listed key must rekey: {status}");

            // The key leaves the file while the file cannot be read...
            if !revoke_key_while_unreadable(&ak_path) {
                return;
            }
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, reply) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert!(
                status.is_empty(),
                "an unreadable file must not read as a revocation: {status}"
            );
            assert_eq!(reply.new_reconnect_token.len(), 32);

            // ...and read access returns with mtime and length exactly as
            // the failed reload recorded them.
            std::fs::set_permissions(&ak_path, std::fs::Permissions::from_mode(0o644))
                .expect("restore read access");
            let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
            let (status, reply) = rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
            assert_eq!(
                status, "unauthorized",
                "a file that is readable again must be re-read"
            );
            assert!(reply.new_reconnect_token.is_empty());
        }

        /// A password login that did not register its key owes nothing to
        /// authorized_keys: its key is legitimately absent from the file, so
        /// its rekeys must keep working (and the grant survives refresh).
        #[tokio::test]
        async fn password_granted_session_keeps_rekeying_without_a_listed_key() {
            let tmp = tempfile::TempDir::new().expect("tempdir");
            let ak_path = tmp.path().join("authorized_keys");
            std::fs::write(&ak_path, "# someone else's keys only\n").expect("write authorized_keys");
            let auth_handler = Some(handler_over_authorized_keys(&ak_path));
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&[0x33; 32]);
            let session_id = "sid-password-grant";
            let reconnect_mgr = fresh_reconnect_mgr();
            reconnect_mgr.lock().unwrap().issue_granted(
                session_id,
                &[0x11; 32],
                &[0x22; 32],
                &signing_key.verifying_key(),
                crate::e2e_crypto::SessionGrant::Password,
            );

            for _ in 0..2 {
                let (header, body) = signed_rekey(&reconnect_mgr, &signing_key, session_id);
                let (status, reply) =
                    rekey_reply(&auth_handler, &reconnect_mgr, &header, &body).await;
                assert!(
                    status.is_empty(),
                    "a password-granted session is not revoked by authorized_keys: {status}"
                );
                assert_eq!(reply.new_reconnect_token.len(), 32);
            }
        }
    }

    #[cfg(test)]
    mod rename_authorized_keys_tests {
        use super::*;
        use base64::Engine;
        use ed25519_dalek::SigningKey;
        use omt_common::proto::v3::{
            DeviceRenameAckBody, DeviceRenameRequestBody, RenameIntentBody,
        };
        use omt_common::rename_intent::{NONCE_LEN, sign_intent};
        use prost::Message;
        use ssh_key::{
            PrivateKey,
            private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData},
            public::Ed25519PublicKey,
        };
        use std::sync::Mutex;
        use tempfile::TempDir;

        fn ssh_private_key_from_seed(seed: [u8; 32], comment: &str) -> PrivateKey {
            let signing = SigningKey::from_bytes(&seed);
            let keypair = Ed25519Keypair {
                public: Ed25519PublicKey(signing.verifying_key().to_bytes()),
                private: Ed25519PrivateKey::from_bytes(&seed),
            };
            PrivateKey::new(KeypairData::Ed25519(keypair), comment)
                .expect("create test ssh private key")
        }

        fn auth_handler_with_authorized_browser(
            browser_pubkey_line: &str,
            tmp: &TempDir,
        ) -> AuthHandler {
            let omtc_key = ssh_private_key_from_seed([0x42; 32], "omtc-test-key");
            let ak_path = tmp.path().join("authorized_keys");
            std::fs::write(&ak_path, format!("{browser_pubkey_line}\n"))
                .expect("write authorized_keys");
            let ak_cache = Arc::new(Mutex::new(crate::ssh_keys::AuthorizedKeysCache::new(
                ak_path,
            )));
            AuthHandler::new(omtc_key, ak_cache)
        }

        fn device_intent(
            user_sk: &SigningKey,
            device_id: &str,
            new_value: &str,
            prior_rev: u64,
            issued_at: i64,
        ) -> RenameIntentBody {
            device_intent_with_nonce(
                user_sk,
                device_id,
                new_value,
                prior_rev,
                issued_at,
                &[0x77; NONCE_LEN],
            )
        }

        fn device_intent_with_nonce(
            user_sk: &SigningKey,
            device_id: &str,
            new_value: &str,
            prior_rev: u64,
            issued_at: i64,
            nonce: &[u8],
        ) -> RenameIntentBody {
            let nonce = nonce.to_vec();
            let signature = sign_intent(
                user_sk,
                "device",
                device_id,
                "name",
                new_value.as_bytes(),
                prior_rev,
                &nonce,
                issued_at,
            )
            .expect("sign rename intent");
            RenameIntentBody {
                scope: "device".to_string(),
                scope_id: device_id.to_string(),
                field: "name".to_string(),
                new_value: new_value.to_string(),
                prior_rev,
                nonce,
                issued_at,
                user_pubkey: user_sk.verifying_key().to_bytes().to_vec(),
                signature: signature.to_vec(),
            }
        }

        #[tokio::test]
        async fn device_rename_accepts_authorized_identity_key_without_prior_auth_registry() {
            let tmp = TempDir::new().expect("tempdir");
            let browser_sk = SigningKey::from_bytes(&[0xbb; 32]);
            let browser_ssh_key = ssh_private_key_from_seed([0xbb; 32], "browser-test-key");
            let browser_pubkey_line = browser_ssh_key
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let handler = auth_handler_with_authorized_browser(&browser_pubkey_line, &tmp);
            let auth_handler = Some(Arc::new(Mutex::new(handler)));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            assert!(
                trusted_users.is_empty(),
                "test starts without TYPE_AUTH registry state"
            );

            let now_secs = chrono::Utc::now().timestamp();
            let req = DeviceRenameRequestBody {
                request_id: 99,
                new_name: "ignored".to_string(),
                prior_rev: 0,
                intent: Some(device_intent(&browser_sk, "dev-1", "renamed", 0, now_secs)),
            };
            let body = req.encode_to_vec();
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);

            handle_type_device_rename_request(
                &body,
                &auth_handler,
                &reply_tx,
                &crate::intent_nonce_cache::IntentNonceCache::new(),
                "dev-1",
                &trusted_users,
                true,
            )
            .expect("handler should send ack");

            let msg = reply_rx.recv().await.expect("device rename ack");
            assert_eq!(msg.msg_type, "device_rename_ack");
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .expect("ack data is base64");
            let ack = DeviceRenameAckBody::decode(raw.as_slice()).expect("decode ack");
            assert_eq!(
                ack.status, 0,
                "authorized_keys identity should rename: {}",
                ack.error
            );
            assert!(ack.entry.is_some());
            assert!(
                trusted_users.is_authorized(&browser_sk.verifying_key().to_bytes()),
                "authorized_keys fallback should seed the in-process registry"
            );
        }

        // ---- issue #16 W6-03: the registry re-checks authorized_keys ----

        /// Submit one browser-signed device rename through the real handler.
        async fn rename_ack(
            auth_handler: &Option<Arc<Mutex<AuthHandler>>>,
            trusted_users: &crate::trusted_users::TrustedUserPubkeys,
            browser_sk: &SigningKey,
            new_name: &str,
            nonce: &[u8],
        ) -> DeviceRenameAckBody {
            let intent = device_intent_with_nonce(
                browser_sk,
                "dev-1",
                new_name,
                0,
                chrono::Utc::now().timestamp(),
                nonce,
            );
            let req = DeviceRenameRequestBody {
                request_id: 99,
                new_name: "ignored".to_string(),
                prior_rev: 0,
                intent: Some(intent),
            };
            let (reply_tx, mut reply_rx) = mpsc::channel::<TerminalMessage>(1);
            handle_type_device_rename_request(
                &req.encode_to_vec(),
                auth_handler,
                &reply_tx,
                &crate::intent_nonce_cache::IntentNonceCache::new(),
                "dev-1",
                trusted_users,
                true,
            )
            .expect("handler should send ack");

            let msg = reply_rx.recv().await.expect("device rename ack");
            assert_eq!(msg.msg_type, "device_rename_ack");
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&msg.data)
                .expect("ack data is base64");
            DeviceRenameAckBody::decode(raw.as_slice()).expect("decode ack")
        }

        #[allow(clippy::type_complexity)]
        fn rename_revocation_setup() -> (
            TempDir,
            std::path::PathBuf,
            SigningKey,
            String,
            Option<Arc<Mutex<AuthHandler>>>,
            crate::trusted_users::TrustedUserPubkeys,
        ) {
            let tmp = TempDir::new().expect("tempdir");
            let browser_sk = SigningKey::from_bytes(&[0xbb; 32]);
            let browser_pubkey_line = ssh_private_key_from_seed([0xbb; 32], "browser-test-key")
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let ak_path = tmp.path().join("authorized_keys");
            let handler = auth_handler_with_authorized_browser(&browser_pubkey_line, &tmp);
            let auth_handler = Some(Arc::new(Mutex::new(handler)));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            (
                tmp,
                ak_path,
                browser_sk,
                browser_pubkey_line,
                auth_handler,
                trusted_users,
            )
        }

        /// A key the owner removed from authorized_keys loses its trusted-users
        /// entry at the next rename; until now it kept signing renames until
        /// the next WS reconnect cleared the registry.
        #[tokio::test]
        async fn device_rename_drops_a_registry_entry_whose_key_left_authorized_keys() {
            let (_tmp, ak_path, browser_sk, _line, auth_handler, trusted_users) =
                rename_revocation_setup();
            let browser_pk = browser_sk.verifying_key().to_bytes();

            // While listed: the rename goes through and seeds the registry.
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "first", &[0x11; NONCE_LEN]).await;
            assert_eq!(ack.status, 0, "{}", ack.error);
            assert!(trusted_users.is_authorized(&browser_pk));

            // The owner deletes the key.
            std::fs::write(&ak_path, "# revoked by the owner\n").expect("rewrite authorized_keys");
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "second", &[0x22; NONCE_LEN]).await;
            assert_eq!(
                ack.status, 3,
                "a revoked key must get UNAUTHORIZED_PUBKEY: {}",
                ack.error
            );
            assert!(
                !trusted_users.is_authorized(&browser_pk),
                "the registry entry is dropped with the key"
            );
        }

        /// Task-book rule: a file that cannot be read right now (an editor's
        /// atomic replace leaves it missing for a moment) clears nothing.
        #[tokio::test]
        async fn device_rename_keeps_the_registry_entry_while_authorized_keys_is_unreadable() {
            let (_tmp, ak_path, browser_sk, line, auth_handler, trusted_users) =
                rename_revocation_setup();
            let browser_pk = browser_sk.verifying_key().to_bytes();

            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "first", &[0x11; NONCE_LEN]).await;
            assert_eq!(ack.status, 0, "{}", ack.error);
            assert!(trusted_users.is_authorized(&browser_pk));

            // The rename gap: the path is missing.
            std::fs::remove_file(&ak_path).expect("simulate the atomic-replace gap");
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "second", &[0x22; NONCE_LEN]).await;
            assert_eq!(
                ack.status, 0,
                "an unreadable file must not revoke: {}",
                ack.error
            );
            assert!(
                trusted_users.is_authorized(&browser_pk),
                "nothing is cleared on a failed read"
            );

            // Back with the key: unchanged. Back without it: dropped.
            std::fs::write(&ak_path, format!("{line}\n")).expect("restore authorized_keys");
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "third", &[0x33; NONCE_LEN]).await;
            assert_eq!(ack.status, 0, "{}", ack.error);
            std::fs::write(&ak_path, "# revoked by the owner\n").expect("rewrite authorized_keys");
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "fourth", &[0x44; NONCE_LEN]).await;
            assert_eq!(ack.status, 3, "{}", ack.error);
            assert!(!trusted_users.is_authorized(&browser_pk));
        }

        /// issue #16, codex round 1 (the REKEY variant's gap, on the rename
        /// path): read access coming back changes neither mtime nor
        /// length. The failed reload must be retried, or the registry entry
        /// outlives its key.
        #[cfg(unix)]
        #[tokio::test]
        async fn device_rename_drops_the_registry_entry_once_authorized_keys_is_readable_again() {
            use std::os::unix::fs::PermissionsExt as _;

            let (_tmp, ak_path, browser_sk, _line, auth_handler, trusted_users) =
                rename_revocation_setup();
            let browser_pk = browser_sk.verifying_key().to_bytes();

            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "first", &[0x11; NONCE_LEN]).await;
            assert_eq!(ack.status, 0, "{}", ack.error);
            assert!(trusted_users.is_authorized(&browser_pk));

            // The key leaves the file while the file cannot be read...
            if !super::rekey_reply_tests::revoke_key_while_unreadable(&ak_path) {
                return;
            }
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "second", &[0x22; NONCE_LEN]).await;
            assert_eq!(
                ack.status, 0,
                "an unreadable file must not revoke: {}",
                ack.error
            );
            assert!(
                trusted_users.is_authorized(&browser_pk),
                "nothing is cleared on a failed read"
            );

            // ...and read access returns with mtime and length unchanged.
            std::fs::set_permissions(&ak_path, std::fs::Permissions::from_mode(0o644))
                .expect("restore read access");
            let ack = rename_ack(&auth_handler, &trusted_users, &browser_sk, "third", &[0x33; NONCE_LEN]).await;
            assert_eq!(
                ack.status, 3,
                "a file that is readable again must be re-read: {}",
                ack.error
            );
            assert!(
                !trusted_users.is_authorized(&browser_pk),
                "the registry entry is dropped with the key"
            );
        }

        #[test]
        fn registering_a_user_records_the_grant() {
            use crate::e2e_crypto::SessionGrant;
            let trusted = crate::trusted_users::TrustedUserPubkeys::new();
            register_authenticated_user(&trusted, [0x11; 32], SessionGrant::AuthorizedKeys);
            register_authenticated_user(&trusted, [0x22; 32], SessionGrant::Password);
            assert!(trusted.is_authorized(&[0x11; 32]));
            assert!(!trusted.is_password_granted(&[0x11; 32]));
            assert!(trusted.is_authorized(&[0x22; 32]));
            assert!(trusted.is_password_granted(&[0x22; 32]));
        }

        /// The password path (no registered key) seeds the registry with a
        /// key that authorized_keys does not list. The re-check must not
        /// mistake that for a revocation (issue #16 W6-03).
        #[tokio::test]
        async fn password_granted_registry_entry_survives_an_unlisted_key() {
            use crate::e2e_crypto::SessionGrant;
            let tmp = TempDir::new().expect("tempdir");
            let browser_sk = SigningKey::from_bytes(&[0xbb; 32]);
            let browser_pk = browser_sk.verifying_key().to_bytes();
            let handler =
                auth_handler_with_authorized_browser("# no keys here\n", &tmp);
            let auth_handler = Some(Arc::new(Mutex::new(handler)));
            let trusted_users = crate::trusted_users::TrustedUserPubkeys::new();
            // What AUTH does on the password path without register_key.
            register_authenticated_user(&trusted_users, browser_pk, SessionGrant::Password);

            for (name, nonce) in [("first", 0x11u8), ("second", 0x22u8)] {
                let ack = rename_ack(
                    &auth_handler,
                    &trusted_users,
                    &browser_sk,
                    name,
                    &[nonce; NONCE_LEN],
                )
                .await;
                assert_eq!(
                    ack.status, 0,
                    "a password-granted key is not revoked by authorized_keys: {}",
                    ack.error
                );
                assert!(trusted_users.is_authorized(&browser_pk));
            }
        }
    }

    #[cfg(test)]
    mod rename_enforcement_default_tests {
        use super::*;

        #[test]
        fn terminal_client_enforces_signed_rename_intents_by_default() {
            let (client, _rx) = TerminalClient::new("https://omts.example", "device-token");

            assert!(
                client.enforce_rename_intent,
                "public omtc must reject unsigned rename requests by default"
            );
        }
    }

    #[cfg(test)]
    mod session_cleanup_tests {
        use super::*;

        #[test]
        fn cleanup_session_state_removes_key_and_reconnect_token() {
            let (client, _rx) = TerminalClient::new("https://omts.example", "device-token");
            let session_id = "sess-cleanup";
            let session_key = [0x11; 32];
            let transport_key = [0x22; 32];
            let signing = ed25519_dalek::SigningKey::from_bytes(&[0x33; 32]);
            let verifying = signing.verifying_key();

            {
                let mut store = client.key_store.lock().unwrap();
                store.insert(session_id, session_key, 1);
            }
            {
                let mut mgr = client.reconnect_mgr.lock().unwrap();
                mgr.issue(session_id, &transport_key, b"ecdh-pub", &verifying);
            }

            client.cleanup_session_state(session_id);

            assert!(
                !client.key_store.lock().unwrap().has(session_id),
                "session key must be removed once the session closes"
            );
            assert!(
                client
                    .reconnect_mgr
                    .lock()
                    .unwrap()
                    .get_nonce(session_id)
                    .is_none(),
                "reconnect token must be removed once the session closes"
            );
        }

        #[test]
        fn delayed_cleanup_skips_a_recreated_generation() {
            let (client, _rx) = TerminalClient::new("https://omts.example", "device-token");
            let cleaner = client.session_state_cleaner();
            let session_id = "sess-gen";
            let signing = ed25519_dalek::SigningKey::from_bytes(&[0x44; 32]);

            {
                let mut store = client.key_store.lock().unwrap();
                store.insert(session_id, [0x11; 32], 1);
                let mut mgr = client.reconnect_mgr.lock().unwrap();
                mgr.issue(session_id, &[0x22; 32], b"ecdh", &signing.verifying_key());
            }
            // A delayed task captured the DEAD generation's fingerprint...
            let dead_fp = cleaner.session_state_fingerprint(session_id);
            assert_ne!(
                dead_fp,
                SessionStateFingerprint::default(),
                "fingerprint must be Some/Some while state exists"
            );
            // ...but the sid was RE-CREATED with fresh state before it fired.
            {
                let mut store = client.key_store.lock().unwrap();
                store.insert(session_id, [0x55; 32], 1);
                let mut mgr = client.reconnect_mgr.lock().unwrap();
                mgr.issue(session_id, &[0x66; 32], b"ecdh", &signing.verifying_key());
            }
            let new_fp = cleaner.session_state_fingerprint(session_id);
            cleaner.cleanup_session_state_if_unchanged(session_id, &dead_fp);

            assert_eq!(
                cleaner.session_state_fingerprint(session_id),
                new_fp,
                "the NEW generation's key/token must survive a stale delayed cleanup"
            );
            assert_ne!(new_fp, dead_fp, "the re-create must be a new generation");
            // Same-generation cleanup still applies.
            let live_fp = cleaner.session_state_fingerprint(session_id);
            cleaner.cleanup_session_state_if_unchanged(session_id, &live_fp);
            assert_eq!(
                cleaner.session_state_fingerprint(session_id),
                SessionStateFingerprint::default(),
                "matching-generation cleanup removes the state"
            );
        }
    }

    #[cfg(test)]
    mod close_code_policy_tests {
        use super::close_code_exits_cleanly;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        #[test]
        fn close_4000_does_not_count_as_clean_exit() {
            assert!(
                !close_code_exits_cleanly(CloseCode::Library(4000)),
                "4000 can be a stale-route race and should reconnect"
            );
        }

        #[test]
        fn close_4002_still_counts_as_clean_exit() {
            assert!(
                close_code_exits_cleanly(CloseCode::Library(4002)),
                "4002 must stay clean-exit to avoid takeover ping-pong"
            );
        }
    }

    #[cfg(test)]
    mod ingress_breaker_tests {
        //! Device-side flood guard: the violation budget trips the breaker on
        //! the WS path; P2P-origin junk must NEVER trip it (own devices,
        //! out of the breaker's scope by design).

        use super::*;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        fn junk_frame() -> Vec<u8> {
            // Not parseable as a frame: header length bytes are zeros →
            // decode_frame_parts fails on every attempt (one violation each).
            vec![0u8; 64]
        }

        fn test_client() -> TerminalClient {
            let (client, _rx) = TerminalClient::new("http://127.0.0.1:1", "tok");
            client
        }

        #[test]
        fn replay_predicate_matches_e2e_crypto_error_text() {
            // The P2P-fallback replay exemption keys on the sid-free
            // `ReplayedFrame` rendering, anchored at the string's first bytes
            // (a `contains` would let a crafted header sid spoof it). Pin the
            // coupling here and in e2e_crypto's own test.
            assert!(super::is_p2p_fallback_replay(
                "replayed frame from sender_id=7 seq=3 last_seen=9"
            ));
            assert!(!super::is_p2p_fallback_replay(
                "decrypt failed for session replayed frame from sender_id=7 seq=3 last_seen=9: no key for session"
            ));
            assert!(!super::is_p2p_fallback_replay(
                "decrypt failed for session s1: message decrypt failed"
            ));
            assert!(!super::is_p2p_fallback_replay(
                "p2p inbound dropped for session s1: replayed frame from sender_id=7 seq=3 last_seen=9"
            ));
        }

        #[tokio::test]
        async fn ws_junk_flood_trips_the_breaker() {
            let client = test_client();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = Arc::new(|_| {});
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let mut last = FrameFlow::Forward;
            for i in 0..(64 + 2) {
                last = client
                    .process_binary_frame(&junk_frame(), &on_message, &cancel, None, &fwd_tx)
                    .await;
                if i < 63 {
                    assert!(
                        matches!(last, FrameFlow::Forward),
                        "violations inside the budget must keep the loop running"
                    );
                }
            }
            assert!(
                matches!(last, FrameFlow::Breaker),
                "the violation budget must trip the breaker"
            );
            assert!(client.ingress.tripped());
        }

        #[tokio::test]
        async fn p2p_junk_never_trips_the_breaker() {
            let client = test_client();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = Arc::new(|_| {});
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let key_store = Arc::new(std::sync::Mutex::new(SessionKeyStore::new(
                Duration::from_secs(60),
            )));
            let (tx_for_p2p, _rx_for_p2p) = mpsc::channel(8);
            let (p2p, _inject) = crate::p2p::P2pRuntime::new(tx_for_p2p, key_store);
            for _ in 0..(64 * 4) {
                let flow = client
                    .process_binary_frame(
                        &junk_frame(),
                        &on_message,
                        &cancel,
                        Some((&p2p, 1, 0)),
                        &fwd_tx,
                    )
                    .await;
                assert!(
                    matches!(flow, FrameFlow::Forward),
                    "P2P junk must be dropped without tripping the WS breaker"
                );
            }
            assert!(
                !client.ingress.tripped(),
                "P2P path must not feed the guard"
            );
        }

        #[allow(clippy::result_large_err)] // tungstenite fixes the handshake-callback Err type
        #[tokio::test]
        async fn oversized_frame_is_classified_as_hostile_protocol_error() {
            // A frame over the explicit WebSocketConfig cap surfaces as
            // tungstenite Error::Capacity. The read loop must label it
            // "ws protocol error" — NOT "ws read error", which run() matches
            // for the 1s backoff reset (a hostile relay could otherwise
            // hammer the client with one oversized frame per second).
            use tokio::net::TcpListener;
            use tokio_tungstenite::accept_hdr_async;
            use tokio_tungstenite::tungstenite::Message;
            use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept ws tcp");
                // Select the client's FIRST offered subprotocol — tungstenite's
                // client refuses a 101 that drops the offer (handshake would
                // fail before the oversized frame ever arrives). Selecting the
                // first offered token is valid RFC 6455 server behavior; the
                // full "omt, device-token.*" offer echoed verbatim is NOT a
                // single valid token.
                let mut ws = accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                    if let Some(proto) = req
                        .headers()
                        .get("Sec-WebSocket-Protocol")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|offer| offer.split(',').next())
                        .and_then(|first| first.trim().parse().ok())
                    {
                        resp.headers_mut().insert("Sec-WebSocket-Protocol", proto);
                    }
                    Ok(resp)
                })
                .await
                .expect("complete websocket handshake");
                // One 5 MiB message — over the client's 4 MiB message cap.
                // The client tears the connection down as soon as it reads
                // the frame HEADER (it never drains the body), so the send
                // may die with a connection reset — that is the expected
                // shape, not a failure.
                let big = vec![0u8; 5 * 1024 * 1024];
                let _ = ws.send(Message::Binary(big.into())).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let (_reconcile_tx, reconcile_rx) = mpsc::channel(1);
            let err = client
                .connect_once(
                    &cancel,
                    Arc::new(tokio::sync::Mutex::new(rx)),
                    Arc::new(tokio::sync::Mutex::new(reconcile_rx)),
                    Arc::new(|_| {}),
                    Arc::new(|| {}),
                    None,
                )
                .await
                .expect_err("oversized frame must end the connection");
            assert!(
                err.contains("ws protocol error"),
                "oversized frame must classify as hostile input, got: {err}"
            );
            assert!(
                !err.contains("read error"),
                "must not hit run()'s backoff-reset substring, got: {err}"
            );
            server.await.unwrap();
        }
    }

    #[cfg(test)]
    mod p2p_recv_gate_tests {
        //! R2 root-cause (issue #15): the contiguous-prefix gate at
        //! process_binary_frame entry. A relay-blocked viewer retains input
        //! 1,2 while the negotiation SIGNAL 3 rides the WS control path
        //! first — under the old max-seen check the SIGNAL pushed the
        //! watermark to 3 and the retained inputs died as replays no matter
        //! how they were re-sent. Now the SIGNAL bypasses with an attested
        //! hole and the retained prefix, arriving late via the channel,
        //! releases in order.

        use super::*;
        use omt_common::frame::COMP_NONE;
        use prost::Message;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        fn sealed_frame(kind: MsgType, seq: u64, plain: &[u8]) -> Vec<u8> {
            let header = Header {
                sid: "s-r2".into(),
                r#type: kind as i32,
                kv: 1,
                sender_id: 7,
                seq,
                ..Default::default()
            };
            let mut ctr = seq;
            let mut plaintext = vec![COMP_NONE];
            plaintext.extend_from_slice(plain);
            let sealed = FrameCrypto::encrypt(
                &[0x42; 32],
                7,
                &mut ctr,
                &header.encode_to_vec(),
                &plaintext,
            )
            .unwrap();
            encode_frame(&header, &sealed).unwrap()
        }

        #[test]
        fn viewer_watermark_is_admitted_on_its_own_direct_channel() {
            let ack = sealed_frame(MsgType::TypeViewerP2pAck, 1, &[]);
            assert!(crate::p2p_inbound_gate_allows(&ack, "s-r2", 7));
            assert!(!crate::p2p_inbound_gate_allows(&ack, "other-session", 7));
            assert!(!crate::p2p_inbound_gate_allows(&ack, "s-r2", 8));
            let grant = sealed_frame(MsgType::TypeP2pGrant, 1, &[]);
            assert!(!crate::p2p_inbound_gate_allows(&grant, "s-r2", 7));
        }

        #[tokio::test]
        async fn signal_overtakes_a_retained_prefix_and_it_catches_up() {
            let (client, _rx) = TerminalClient::new("http://127.0.0.1:1", "tok");
            client.key_store.lock().unwrap().insert("s-r2", [0x42; 32], 1);
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let seen: Arc<std::sync::Mutex<Vec<(String, String)>>> = Arc::default();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = {
                let seen = seen.clone();
                Arc::new(move |m| {
                    seen.lock().unwrap().push((m.msg_type.clone(), m.data.clone()))
                })
            };

            // 0. The stream anchor: in a real attach the session's first
            //    encrypted frame (CREATE/REFRESH, seq 0) reaches omtc over
            //    the WS long before any relay-blocked round — a SIGNAL can
            //    only arrive over a WS that also carried the earlier seqs.
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeInput, 0, b"anchor"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            assert_eq!(seen.lock().unwrap().len(), 1, "the anchor dispatched");

            // 1. The negotiation SIGNAL arrives via the WS control path,
            //    overtaking the relay-blocked input prefix [1, 2].
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeP2pSignal, 3, b"{}"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            // The bypassed SIGNAL never parks: its content went the
            // control arm, and the contiguous watermark stays at 0 (hole
            // attested at 3). A repeat of it is an idempotent replay.
            assert_eq!(seen.lock().unwrap().len(), 1, "the SIGNAL adds no input");
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeP2pSignal, 3, b"{}"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            assert_eq!(seen.lock().unwrap().len(), 1, "repeated SIGNAL is a replay drop");

            // 2. The retained inputs arrive LATE via the channel — under
            //    the old max-seen check both died as replays here.
            for (seq, text) in [(1u64, b"one".as_slice()), (2, b"two".as_slice())] {
                let flow = client
                    .process_binary_frame(
                        &sealed_frame(MsgType::TypeInput, seq, text),
                        &on_message,
                        &cancel,
                        None,
                        &fwd_tx,
                    )
                    .await;
                assert!(matches!(flow, FrameFlow::Forward));
            }

            let applied = seen.lock().unwrap().clone();
            assert_eq!(
                applied,
                vec![
                    ("input".to_string(), "anchor".to_string()),
                    ("input".to_string(), "one".to_string()),
                    ("input".to_string(), "two".to_string()),
                ],
                "the retained prefix must apply in seq order after the SIGNAL"
            );

            // 3. The watermark is now contiguous at 3: a RESENT frame from
            //    any transport is an idempotent replay drop, and frame 4
            //    (post-reconnect fresh input) passes normally.
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeInput, 1, b"one"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeInput, 4, b"four"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            let applied = seen.lock().unwrap().clone();
            assert_eq!(
                applied,
                vec![
                    ("input".to_string(), "anchor".to_string()),
                    ("input".to_string(), "one".to_string()),
                    ("input".to_string(), "two".to_string()),
                    ("input".to_string(), "four".to_string()),
                ],
                "the replayed frame 1 is dropped silently; fresh 4 applies"
            );
        }

        /// verify5 #1: when a gap-filling frame's fold releases a parked
        /// tail, the FILLING frame must dispatch FIRST — a released tail
        /// must never overtake the input that unblocked it.
        #[tokio::test]
        async fn a_gap_fill_dispatches_before_the_tail_it_releases() {
            let (client, _rx) = TerminalClient::new("http://127.0.0.1:1", "tok");
            client.key_store.lock().unwrap().insert("s-r2", [0x42; 32], 1);
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = {
                let seen = seen.clone();
                Arc::new(move |m| {
                    if m.msg_type == "input" {
                        seen.lock().unwrap().push(m.data.clone());
                    }
                })
            };
            // Anchor 0; input 2 arrives early (parks); input 1 fills the
            // gap — its fold releases 2, but 1 must APPLY first.
            for (seq, text) in [(0u64, "zero"), (2, "two"), (1, "one")] {
                let flow = client
                    .process_binary_frame(
                        &sealed_frame(MsgType::TypeInput, seq, text.as_bytes()),
                        &on_message,
                        &cancel,
                        None,
                        &fwd_tx,
                    )
                    .await;
                assert!(matches!(flow, FrameFlow::Forward));
            }
            assert_eq!(
                *seen.lock().unwrap(),
                vec!["zero".to_string(), "one".to_string(), "two".to_string()],
                "the gap filler applies before the tail it released"
            );
        }

        /// verify5 #3: an undecryptable frame at a DISPATCHED seq passes
        /// to dispatch's error path — and its failure must NOT mint a
        /// skip entry that would resurrect the dispatched frame's seq.
        #[tokio::test]
        async fn junk_at_a_dispatched_seq_does_not_resurrect_it() {
            let (client, _rx) = TerminalClient::new("http://127.0.0.1:1", "tok");
            client.key_store.lock().unwrap().insert("s-r2", [0x42; 32], 1);
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = {
                let seen = seen.clone();
                Arc::new(move |m| {
                    if m.msg_type == "input" {
                        seen.lock().unwrap().push(m.data.clone());
                    }
                })
            };
            // Anchor 0, then a real input at 1 (dispatched, watermark 1).
            for (seq, text) in [(0u64, "zero"), (1, "one")] {
                let _ = client
                    .process_binary_frame(
                        &sealed_frame(MsgType::TypeInput, seq, text.as_bytes()),
                        &on_message,
                        &cancel,
                        None,
                        &fwd_tx,
                    )
                    .await;
            }
            // An unauthenticated relay replays seq 1 with junk ciphertext:
            // admission fails, dispatch errors (a counted violation), and
            // the failure report is SUPPRESSED for decrypt failures.
            let junk = {
                let header = Header {
                    sid: "s-r2".into(),
                    r#type: MsgType::TypeInput as i32,
                    kv: 1,
                    sender_id: 7,
                    seq: 1,
                    ..Default::default()
                };
                encode_frame(&header, b"junk-ciphertext").unwrap()
            };
            let _ = client
                .process_binary_frame(&junk, &on_message, &cancel, None, &fwd_tx)
                .await;
            // The junk must not have minted a skip at 1: the real input
            // 1's resend stays a replay, and no input re-applies.
            let flow = client
                .process_binary_frame(
                    &sealed_frame(MsgType::TypeInput, 1, b"one"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            assert_eq!(
                *seen.lock().unwrap(),
                vec!["zero".to_string(), "one".to_string()],
                "junk cannot resurrect a dispatched seq (no double apply)"
            );
        }
    }

    #[cfg(test)]
    mod reserved_sender_id_tests {
        //! issue #16 W6-01: `sender_id` 0 is omtc's own sender number and
        //! the nonce is `sender_id || seq` under the session key, so an
        //! INBOUND encrypted frame claiming 0 shares its nonce space with
        //! omtc's outbound stream on the same key. A relay that zeroed the
        //! unsigned `sender_id` of an AUTH_REPLY used to make the browser
        //! build exactly those frames. They are dropped at frame entry:
        //! never dispatched, never booked in the recv gate, never counted
        //! as an ingress violation.

        use super::*;
        use omt_common::frame::COMP_NONE;
        use prost::Message;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        /// Ciphertext sealed with `nonce = sender || seq` under the session
        /// key — what a browser tricked into `senderId == 0` puts on the wire.
        fn sealed_frame_as(sender: u32, kind: MsgType, seq: u64, plain: &[u8]) -> Vec<u8> {
            let header = Header {
                sid: "s-r2".into(),
                r#type: kind as i32,
                kv: 1,
                sender_id: sender,
                seq,
                ..Default::default()
            };
            let mut ctr = seq;
            let mut plaintext = vec![COMP_NONE];
            plaintext.extend_from_slice(plain);
            let sealed = FrameCrypto::encrypt(
                &[0x42; 32],
                sender,
                &mut ctr,
                &header.encode_to_vec(),
                &plaintext,
            )
            .unwrap();
            encode_frame(&header, &sealed).unwrap()
        }

        type Seen = Arc<std::sync::Mutex<Vec<(String, String)>>>;

        /// A client with the session key installed, plus a recorder of
        /// dispatched `(msg_type, data)` pairs.
        fn client_with_session() -> (TerminalClient, Seen, Arc<dyn Fn(TerminalMessage) + Send + Sync>) {
            let (client, _rx) = TerminalClient::new("http://127.0.0.1:1", "tok");
            client.key_store.lock().unwrap().insert("s-r2", [0x42; 32], 1);
            let seen: Seen = Arc::default();
            let on_message: Arc<dyn Fn(TerminalMessage) + Send + Sync> = {
                let seen = seen.clone();
                Arc::new(move |m| {
                    seen.lock()
                        .unwrap()
                        .push((m.msg_type.clone(), m.data.clone()));
                })
            };
            (client, seen, on_message)
        }

        fn inputs(seen: &Seen) -> Vec<String> {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(kind, _)| kind == "input")
                .map(|(_, data)| data.clone())
                .collect()
        }

        #[tokio::test]
        async fn encrypted_frame_claiming_sender_id_zero_is_dropped() {
            let (client, seen, on_message) = client_with_session();
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);

            // A legitimate viewer (sender 7) anchors its stream at seq 0.
            let flow = client
                .process_binary_frame(
                    &sealed_frame_as(7, MsgType::TypeInput, 0, b"anchor"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            assert_eq!(inputs(&seen), vec!["anchor".to_string()]);

            // The colliding frame: valid ciphertext under the same key, but
            // nonce = 0 || 0 — omtc's own nonce space.
            let flow = client
                .process_binary_frame(
                    &sealed_frame_as(0, MsgType::TypeInput, 0, b"injected"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(
                matches!(flow, FrameFlow::Forward),
                "the drop must not trip the breaker"
            );
            assert_eq!(
                inputs(&seen),
                vec!["anchor".to_string()],
                "a frame claiming sender_id 0 must never dispatch"
            );
            assert!(
                client
                    .key_store
                    .lock()
                    .unwrap()
                    .list_recv_gates()
                    .iter()
                    .all(|(_, sender)| *sender != 0),
                "a dropped frame must not open recv-gate books for sender 0"
            );
            assert!(
                !client.ingress.tripped(),
                "the drop must not spend the violation budget"
            );

            // The legitimate viewer's stream is untouched.
            let flow = client
                .process_binary_frame(
                    &sealed_frame_as(7, MsgType::TypeInput, 1, b"one"),
                    &on_message,
                    &cancel,
                    None,
                    &fwd_tx,
                )
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            assert_eq!(
                inputs(&seen),
                vec!["anchor".to_string(), "one".to_string()],
                "the legitimate sender keeps flowing after the drop"
            );
        }

        /// An undecryptable `sender_id == 0` frame — what a relay WITHOUT
        /// the session key can put on the wire.
        fn junk_frame_claiming_sender_id_zero(seq: u64) -> Vec<u8> {
            let header = Header {
                sid: "s-r2".into(),
                r#type: MsgType::TypeInput as i32,
                kv: 1,
                sender_id: 0,
                seq,
                ..Default::default()
            };
            encode_frame(&header, b"junk-ciphertext").unwrap()
        }

        #[tokio::test]
        async fn sender_id_zero_flood_does_not_trip_the_breaker() {
            // The drop runs before the admission decrypt, so a keyless
            // relay can send these endlessly — they must not become a
            // remote off switch for the device.
            let (client, seen, on_message) = client_with_session();
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            for seq in 0..(64u64 * 4) {
                let flow = client
                    .process_binary_frame(
                        &junk_frame_claiming_sender_id_zero(seq),
                        &on_message,
                        &cancel,
                        None,
                        &fwd_tx,
                    )
                    .await;
                assert!(
                    matches!(flow, FrameFlow::Forward),
                    "frame {seq}: the drop must keep the loop running"
                );
            }
            assert!(!client.ingress.tripped());
            assert!(
                seen.lock().unwrap().is_empty(),
                "none of the flood dispatches"
            );
        }

        #[tokio::test]
        async fn plaintext_frame_with_default_sender_id_zero_still_flows() {
            // kv == 0 frames (Class B control such as TYPE_STATUS, the
            // plaintext kill) carry the protobuf default `sender_id` 0 —
            // the rule is scoped to ENCRYPTED frames only.
            let (client, seen, on_message) = client_with_session();
            let cancel = CancellationToken::new();
            let (fwd_tx, _fwd_rx) = mpsc::channel::<TerminalMessage>(8);
            let frame = {
                let header = Header {
                    sid: "s-r2".into(),
                    r#type: MsgType::TypeStatus as i32,
                    kv: 0,
                    sender_id: 0,
                    seq: 0,
                    ..Default::default()
                };
                encode_frame(&header, &[]).unwrap()
            };
            let flow = client
                .process_binary_frame(&frame, &on_message, &cancel, None, &fwd_tx)
                .await;
            assert!(matches!(flow, FrameFlow::Forward));
            let kinds: Vec<String> = seen
                .lock()
                .unwrap()
                .iter()
                .map(|(kind, _)| kind.clone())
                .collect();
            assert_eq!(
                kinds,
                vec!["status".to_string()],
                "a kv==0 control frame with the default sender_id 0 must still dispatch"
            );
        }
    }

    #[cfg(test)]
    mod reconnect_close_code_tests {
        use super::*;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;
        use tokio::time::timeout;
        use tokio_tungstenite::accept_hdr_async;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        #[allow(clippy::result_large_err)] // tungstenite fixes the handshake-callback Err type
        #[tokio::test]
        async fn close_4000_is_retried_instead_of_clean_exit() {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let (first_close_tx, first_close_rx) = tokio::sync::oneshot::channel();
            let (second_connect_tx, second_connect_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                let mut first_close_tx = Some(first_close_tx);
                let mut second_connect_tx = Some(second_connect_tx);
                for attempt in 1..=2 {
                    let (stream, _) = listener.accept().await.expect("accept ws tcp");
                    let mut ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
                        assert_eq!(req.uri().path(), "/ws/client");
                        Ok(resp)
                    })
                    .await
                    .expect("complete websocket handshake");

                    if attempt == 1 {
                        // Write the close frame directly so the client sees
                        // the 4000 code before the server-side websocket
                        // helper tears down the stream.
                        ws.get_mut()
                            .write_all(&[0x88, 0x02, 0x0F, 0xA0])
                            .await
                            .expect("write raw 4000 close frame");
                        ws.get_mut().flush().await.expect("flush raw close frame");
                        first_close_tx
                            .take()
                            .expect("first close sender available")
                            .send(())
                            .expect("notify first close");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    } else {
                        second_connect_tx
                            .take()
                            .expect("second connect sender available")
                            .send(())
                            .expect("notify second connect");
                        ws.close(Some(CloseFrame {
                            code: CloseCode::Normal,
                            reason: "test complete".into(),
                        }))
                        .await
                        .expect("close second connection");
                    }
                }
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let mut client_task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });

            first_close_rx
                .await
                .expect("server should send initial 4000 close");
            assert!(
                timeout(Duration::from_millis(250), &mut client_task)
                    .await
                    .is_err(),
                "client should not clean-exit immediately on close code 4000"
            );

            timeout(Duration::from_secs(4), second_connect_rx)
                .await
                .expect("client should retry after close code 4000")
                .expect("server should observe second connect");

            cancel.cancel();
            let client_result = timeout(Duration::from_secs(4), client_task)
                .await
                .expect("client task should exit after cancellation")
                .expect("client join should succeed");
            assert!(client_result.is_ok(), "client run should stop cleanly");

            server.await.expect("server join should succeed");
        }
    }

    #[cfg(test)]
    mod read_idle_timeout_tests {
        use super::*;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;
        use tokio::time::timeout;
        use tokio_tungstenite::accept_hdr_async;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        /// Regression: when the network path dies silently (half-open socket —
        /// no FIN/RST ever reaches us), `stream.next()` would hang forever and
        /// the device would stay offline on the server while looking healthy
        /// locally. The read loop must instead time out (WS_READ_IDLE_TIMEOUT)
        /// and reconnect. Simulated by a server that completes the handshake
        /// and then goes fully silent on the first connection.
        #[allow(clippy::result_large_err)] // tungstenite fixes the handshake-callback Err type
        #[tokio::test]
        async fn silent_server_triggers_idle_reconnect() {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let (first_silent_tx, first_silent_rx) = tokio::sync::oneshot::channel();
            let (second_connect_tx, second_connect_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                let mut first_silent_tx = Some(first_silent_tx);
                let mut second_connect_tx = Some(second_connect_tx);
                for attempt in 1..=2 {
                    let (stream, _) = listener.accept().await.expect("accept ws tcp");
                    let mut ws = accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                        assert_eq!(req.uri().path(), "/ws/client");
                        // Echo the requested subprotocol — the client aborts
                        // the handshake ("Server sent no subprotocol") unless
                        // the response selects one it offered. Issue #182:
                        // the offer is sentinel-first ("omt, device-token.<t>")
                        // so a newer omts can settle on the credential-free
                        // sentinel; this fake echoes the first entry like a
                        // legacy server would — echoing the whole comma list
                        // is not a valid negotiation result.
                        if let Some(proto) = req.headers().get("Sec-WebSocket-Protocol") {
                            let offer = proto.to_str().unwrap_or_default();
                            assert!(
                                offer.starts_with("omt, device-token."),
                                "offer must be sentinel-first, got: {offer}"
                            );
                            let first = proto
                                .to_str()
                                .ok()
                                .and_then(|v| v.split(',').next())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            if let Some(value) =
                                first.and_then(|v| tungstenite::http::HeaderValue::from_str(v).ok())
                            {
                                resp.headers_mut().insert("Sec-WebSocket-Protocol", value);
                            }
                        }
                        Ok(resp)
                    })
                    .await
                    .expect("complete websocket handshake");

                    if attempt == 1 {
                        // Handshake done; park this connection in its own task
                        // so the accept loop stays free. The parked task holds
                        // the socket open but never reads or writes — the
                        // client must detect the idle read timeout on its own
                        // and reconnect.
                        first_silent_tx
                            .take()
                            .expect("first silent sender available")
                            .send(())
                            .expect("notify handshake done");
                        tokio::spawn(async move {
                            std::future::pending::<()>().await;
                            drop(ws);
                        });
                    } else {
                        second_connect_tx
                            .take()
                            .expect("second connect sender available")
                            .send(())
                            .expect("notify second connect");
                        // Clean exit so `run` returns Ok instead of looping.
                        // Write the raw close frame (as in the close-code tests
                        // above) so the client observes code 4002 before the
                        // tungstenite helper tears the stream down.
                        ws.get_mut()
                            .write_all(&[0x88, 0x02, 0x0F, 0xA2])
                            .await
                            .expect("write raw 4002 close frame");
                        ws.get_mut().flush().await.expect("flush raw close frame");
                    }
                }
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let mut client_task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });

            first_silent_rx
                .await
                .expect("server should complete first handshake");

            // The client must reconnect on its own shortly after
            // WS_READ_IDLE_TIMEOUT (1s in tests) + 1s backoff. Bound this wait
            // so a regression fails instead of hanging the test.
            timeout(Duration::from_secs(10), second_connect_rx)
                .await
                .expect("client should reconnect after read idle timeout")
                .expect("second connect channel");

            let client_result = timeout(Duration::from_secs(8), &mut client_task)
                .await
                .expect("client task should exit after clean close")
                .expect("client join should succeed");
            assert!(client_result.is_ok(), "client run should stop cleanly");

            server.abort();
        }
    }

    /// Issue #12 regression: the read loop's per-frame dispatch awaits
    /// backpressure sends (AUTH reserves its two reply slots up front), so a
    /// dead write pump with a full outbound queue wedged the dispatch
    /// forever — outside the `WS_READ_IDLE_TIMEOUT` guard, with no log, no
    /// reconnect, and the device offline for hours. The dispatch now runs
    /// under `READ_DISPATCH_STALL`; the loop must exit with a reconnectable
    /// error and the NEXT connection must be able to complete AUTH.
    ///
    /// The stall is simulated without touching the network path: the
    /// client's outbound sender is swapped (before `run` starts) for a
    /// tiny channel that is pre-filled and never drained — exactly
    /// what dispatch sees when the real queue is full because the pump
    /// behind it stopped. The `rx` handed to `run` still drains the original
    /// (now never-fed) channel, so the pump stays alive-but-idle like a
    /// pump stuck on a dead sink.
    #[cfg(test)]
    mod dispatch_stall_tests {
        use super::*;
        use ed25519_dalek::Signer;
        use ssh_key::PrivateKey;
        use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
        use ssh_key::public::Ed25519PublicKey;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tempfile::TempDir;
        use tokio::net::TcpListener;
        use tokio::time::timeout;
        use tokio_tungstenite::accept_hdr_async;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

        fn ssh_private_key_from_seed(seed: [u8; 32], comment: &str) -> PrivateKey {
            let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
            let keypair = Ed25519Keypair {
                public: Ed25519PublicKey(signing.verifying_key().to_bytes()),
                private: Ed25519PrivateKey::from_bytes(&seed),
            };
            PrivateKey::new(KeypairData::Ed25519(keypair), comment)
                .expect("create test ssh private key")
        }

        fn browser_sign(
            browser_signing: &ed25519_dalek::SigningKey,
            peer_ecdh_pub: &[u8],
            session_id: &str,
        ) -> Vec<u8> {
            let mut msg =
                Vec::with_capacity("ed25519".len() + peer_ecdh_pub.len() + session_id.len());
            msg.extend_from_slice(b"ed25519");
            msg.extend_from_slice(peer_ecdh_pub);
            msg.extend_from_slice(session_id.as_bytes());
            browser_signing.sign(&msg).to_bytes().to_vec()
        }

        /// Accept one client connection with the same subprotocol echo the
        /// other transport tests use (see read_idle_timeout_tests).
        #[allow(clippy::result_large_err)] // tungstenite fixes the handshake-callback Err type
        async fn accept_client(
            listener: &TcpListener,
        ) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
            let (stream, _) = listener.accept().await.expect("accept ws tcp");
            accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                assert_eq!(req.uri().path(), "/ws/client");
                if let Some(proto) = req.headers().get("Sec-WebSocket-Protocol") {
                    let first = proto
                        .to_str()
                        .ok()
                        .and_then(|v| v.split(',').next())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(value) =
                        first.and_then(|v| tungstenite::http::HeaderValue::from_str(v).ok())
                    {
                        resp.headers_mut().insert("Sec-WebSocket-Protocol", value);
                    }
                }
                Ok(resp)
            })
            .await
            .expect("complete websocket handshake")
        }

        /// Park a connection forever: hold the socket open without reading
        /// or writing, so the client sees neither a close nor end-of-stream
        /// — the only way out of the read loop must be a timeout guard.
        fn park(ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) {
            tokio::spawn(async move {
                std::future::pending::<()>().await;
                drop(ws);
            });
        }

        /// A TypeAuth frame whose body never parses — dispatch reserves the
        /// reply slots BEFORE decoding, so the stall hits regardless.
        fn stall_auth_frame() -> tungstenite::Message {
            let header = Header {
                sid: "issue12-stall".to_string(),
                r#type: MsgType::TypeAuth as i32,
                ..Default::default()
            };
            let frame = omt_common::proto::encode_frame(&header, &[]).expect("encode auth frame");
            tungstenite::Message::Binary(frame.into())
        }

        /// One real, well-formed ed25519 AUTH challenge the client can
        /// complete (same construction as auth_reply_order_tests).
        fn build_valid_auth_frame(
            browser_signing: &ed25519_dalek::SigningKey,
            browser_pubkey_line: &str,
            session_id: &str,
        ) -> tungstenite::Message {
            let browser_secret = EphemeralSecret::random();
            let browser_public = X25519PublicKey::from(&browser_secret);
            let auth_body = AuthBody {
                challenge: b"ed25519".to_vec(),
                ecdh_pub: browser_public.as_bytes().to_vec(),
                pubkey: browser_pubkey_line.to_string(),
                signature: browser_sign(browser_signing, browser_public.as_bytes(), session_id),
                user_pubkey_raw: Vec::new(),
                ..Default::default()
            };
            let header = Header {
                sid: session_id.to_string(),
                r#type: MsgType::TypeAuth as i32,
                ..Default::default()
            };
            let frame = omt_common::proto::encode_frame(&header, &auth_body.encode_to_vec())
                .expect("encode valid auth frame");
            tungstenite::Message::Binary(frame.into())
        }

        /// Pre-filled, never-drained outbound channel: dispatch's first
        /// `reserve()` pends forever, standing in for a full queue behind a
        /// dead write pump. Capacity 2 because AUTH reserves BOTH reply
        /// slots up front; `prefill` 2 wedges at reserve #1, `prefill` 1
        /// lets reserve #1 through and wedges at #2 (a reservation holds
        /// capacity without producing a message).
        async fn wedged_outbound_with(
            prefill: usize,
        ) -> (
            mpsc::Sender<TerminalMessage>,
            mpsc::Receiver<TerminalMessage>,
        ) {
            let (tx, rx) = mpsc::channel::<TerminalMessage>(2);
            for _ in 0..prefill {
                tx.send(TerminalMessage {
                    msg_type: "orphan-fill".into(),
                    ..Default::default()
                })
                .await
                .expect("fill outbound slots");
            }
            (tx, rx)
        }

        async fn wedged_outbound() -> (
            mpsc::Sender<TerminalMessage>,
            mpsc::Receiver<TerminalMessage>,
        ) {
            wedged_outbound_with(2).await
        }

        /// run() resets the reconnect backoff only for errors containing
        /// "read error"/"stream ended" — a reworded stall error would
        /// silently drop into the escalating-backoff class.
        #[test]
        fn dispatch_stall_errors_stay_in_the_fast_reconnect_class() {
            assert!(ERR_WS_DISPATCH_STALL.contains("read error"));
            assert!(ERR_P2P_DISPATCH_STALL.contains("read error"));
        }

        /// The read loop must exit on a stalled dispatch (rather than hang
        /// with every watchdog disarmed) and `run` must reconnect: the
        /// server observes a second connection within seconds.
        #[tokio::test]
        async fn auth_dispatch_stall_breaks_the_read_loop_and_reconnects() {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let (auth1_sent_tx, auth1_sent_rx) = tokio::sync::oneshot::channel();
            let (second_connect_tx, second_connect_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                // Connection 1: one AUTH frame into a wedged outbound queue.
                let mut ws1 = accept_client(&listener).await;
                ws1.send(stall_auth_frame()).await.expect("send auth frame");
                auth1_sent_tx.send(()).expect("notify auth1 sent");
                park(ws1);
                // Connection 2: proves the read loop exited via the stall
                // guard (only that path reconnects while conn1 stays open).
                let ws2 = accept_client(&listener).await;
                second_connect_tx.send(()).expect("notify second connect");
                park(ws2);
                // Keep accepting (and parking) anything later — a regression
                // that reconnects more than expected must fail on the missing
                // AUTH replies, not hang the accept loop.
                loop {
                    let ws = accept_client(&listener).await;
                    park(ws);
                }
            });

            let (mut client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let (wedged_tx, wedged_rx) = wedged_outbound().await;
            client.tx = wedged_tx;
            let cancel = CancellationToken::new();
            let mut client_task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });
            // Keep the wedged receiver alive-but-unpolled for the whole test:
            // dropping it would turn the stall into an instant
            // "outgoing queue closed" error instead.
            let _wedged_rx_guard = wedged_rx;

            timeout(Duration::from_secs(10), auth1_sent_rx)
                .await
                .expect("server should complete the first handshake")
                .expect("server should send the stalling auth frame");

            // READ_DISPATCH_STALL (1s in tests) + the reset 1s backoff bound
            // this wait; a regression hangs here until the 10s bound fails
            // the test instead of the 3h freeze of the field report.
            timeout(Duration::from_secs(10), second_connect_rx)
                .await
                .expect("client must reconnect after a stalled dispatch")
                .expect("second connect channel");

            cancel.cancel();
            let client_result = timeout(Duration::from_secs(8), &mut client_task)
                .await
                .expect("client task should exit after cancellation")
                .expect("client join should succeed");
            assert!(client_result.is_ok(), "client run should stop cleanly");

            server.abort();
        }

        /// Same wedged queue on connection 1; after the reconnect the queue
        /// is re-attached to a REAL writer (a forwarder task pumps the
        /// wedged receiver into the client's original outbound channel, so
        /// the replies traverse the actual write pump and second WS) — the
        /// SERVER must receive both handshake replies (SESSION_KEY then
        /// AUTH_REPLY) on connection 2.
        #[tokio::test]
        async fn auth_completes_after_the_stall_reconnect() {
            let tmp = TempDir::new().expect("tempdir");
            let browser_signing = ed25519_dalek::SigningKey::from_bytes(&[0xbb; 32]);
            let browser_ssh_key = ssh_private_key_from_seed([0xbb; 32], "browser-test-key");
            let browser_pubkey_line = browser_ssh_key
                .public_key()
                .to_openssh()
                .expect("encode browser public key");
            let ak_path = tmp.path().join("authorized_keys");
            std::fs::write(&ak_path, format!("{browser_pubkey_line}\n"))
                .expect("write authorized_keys");
            let ak_cache = Arc::new(Mutex::new(crate::ssh_keys::AuthorizedKeysCache::new(
                ak_path,
            )));

            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let (auth1_sent_tx, auth1_sent_rx) = tokio::sync::oneshot::channel();
            let (second_connect_tx, second_connect_rx) = tokio::sync::oneshot::channel();
            let (send_auth2_tx, send_auth2_rx) = tokio::sync::oneshot::channel();
            // The server reports the frame types it RECEIVES on connection 2.
            let (reply_types_tx, mut reply_types_rx) =
                tokio::sync::mpsc::unbounded_channel::<MsgType>();

            let auth2_frame =
                build_valid_auth_frame(&browser_signing, &browser_pubkey_line, "issue12-reconnect");
            let server = tokio::spawn(async move {
                let mut send_auth2_rx = Some(send_auth2_rx);
                // Connection 1: wedged queue — dispatch must stall out.
                let mut ws1 = accept_client(&listener).await;
                ws1.send(stall_auth_frame())
                    .await
                    .expect("send stalling auth frame");
                auth1_sent_tx.send(()).expect("notify auth1 sent");
                park(ws1);
                // Connection 2: wait for the queue to be re-attached before
                // the real AUTH rides it — the reserve must not re-wedge.
                let mut ws2 = accept_client(&listener).await;
                second_connect_tx.send(()).expect("notify second connect");
                send_auth2_rx
                    .take()
                    .expect("auth2 gate available")
                    .await
                    .expect("test should release the auth2 gate");
                ws2.send(auth2_frame).await.expect("send valid auth frame");
                // Read the replies off the wire — this is the end-to-end
                // assertion surface (replies must survive the REAL pump).
                use futures_util::StreamExt;
                for _ in 0..2 {
                    let frame = timeout(Duration::from_secs(10), ws2.next())
                        .await
                        .expect("auth replies should reach the server")
                        .expect("connection stays open")
                        .expect("frame decodes");
                    let tungstenite::Message::Binary(data) = frame else {
                        continue;
                    };
                    let (header, _) =
                        omt_common::proto::decode_frame(&data).expect("decode reply frame");
                    let ty = MsgType::try_from(header.r#type).expect("valid msg type");
                    reply_types_tx.send(ty).expect("report reply type");
                }
                park(ws2);
                loop {
                    let ws = accept_client(&listener).await;
                    park(ws);
                }
            });

            let (mut client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            client.set_auth_handler(crate::auth::AuthHandler::new(
                ssh_private_key_from_seed([0x42; 32], "omtc-test-key"),
                ak_cache,
            ));
            // Keep a handle on the REAL outbound channel (the one `run`'s
            // write pump drains) before wedging the client's sender.
            let real_tx = client.tx.clone();
            let (wedged_tx, mut wedged_rx) = wedged_outbound().await;
            client.tx = wedged_tx;
            let cancel = CancellationToken::new();
            let mut client_task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });

            timeout(Duration::from_secs(10), auth1_sent_rx)
                .await
                .expect("server should complete the first handshake")
                .expect("server should send the stalling auth frame");
            timeout(Duration::from_secs(10), second_connect_rx)
                .await
                .expect("client must reconnect after a stalled dispatch")
                .expect("second connect channel");

            // "The write pump recovered": drain the wedged dummies, then
            // bridge the wedged receiver to the real outbound channel so
            // dispatch's replies ride the actual pump and WS.
            for _ in 0..2 {
                let drained = wedged_rx.recv().await.expect("dummy still queued");
                assert_eq!(drained.msg_type, "orphan-fill");
            }
            let forwarder = tokio::spawn(async move {
                while let Some(msg) = wedged_rx.recv().await {
                    if real_tx.send(msg).await.is_err() {
                        break;
                    }
                }
            });
            send_auth2_tx.send(()).expect("release the auth2 gate");

            let first = timeout(Duration::from_secs(10), reply_types_rx.recv())
                .await
                .expect("server should receive the session-key reply")
                .expect("report channel open");
            let second = timeout(Duration::from_secs(10), reply_types_rx.recv())
                .await
                .expect("server should receive the auth reply")
                .expect("report channel open");
            assert_eq!(
                (first, second),
                (MsgType::TypeSessionKey, MsgType::TypeAuth),
                "AUTH must complete on the recovered connection (session key first)"
            );

            cancel.cancel();
            let client_result = timeout(Duration::from_secs(8), &mut client_task)
                .await
                .expect("client task should exit after cancellation")
                .expect("client join should succeed");
            assert!(client_result.is_ok(), "client run should stop cleanly");
            forwarder.abort();
            server.abort();
        }

        /// With ONE slot pre-filled, AUTH's first reserve succeeds and the
        /// stall hits at the SECOND reserve — the already-acquired permit
        /// must be RELEASED when the timeout drops the dispatch future, or
        /// every stall would permanently shrink the outbound queue.
        #[tokio::test]
        async fn stall_releases_the_partially_reserved_permit() {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local websocket listener");
            let addr = listener.local_addr().expect("listener addr");
            let (auth1_sent_tx, auth1_sent_rx) = tokio::sync::oneshot::channel();
            let (second_connect_tx, second_connect_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                let mut ws1 = accept_client(&listener).await;
                ws1.send(stall_auth_frame()).await.expect("send auth frame");
                auth1_sent_tx.send(()).expect("notify auth1 sent");
                park(ws1);
                let ws2 = accept_client(&listener).await;
                second_connect_tx.send(()).expect("notify second connect");
                park(ws2);
                loop {
                    let ws = accept_client(&listener).await;
                    park(ws);
                }
            });

            let (mut client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let (wedged_tx, wedged_rx) = wedged_outbound_with(1).await;
            let wedged_probe = wedged_tx.clone();
            client.tx = wedged_tx;
            let cancel = CancellationToken::new();
            let mut client_task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });
            // Alive but unpolled, as in the first test.
            let _wedged_rx_guard = wedged_rx;

            timeout(Duration::from_secs(10), auth1_sent_rx)
                .await
                .expect("server should complete the first handshake")
                .expect("server should send the stalling auth frame");
            timeout(Duration::from_secs(10), second_connect_rx)
                .await
                .expect("client must reconnect after the second-reserve stall")
                .expect("second connect channel");

            // Capacity 2: one slot holds the dummy, the permit taken by
            // reserve #1 must have returned — one try_send must fit. A
            // leaked permit makes this Full.
            wedged_probe
                .try_send(TerminalMessage {
                    msg_type: "capacity-probe".into(),
                    ..Default::default()
                })
                .expect("reserve #1's permit must be released on stall-drop");

            cancel.cancel();
            let client_result = timeout(Duration::from_secs(8), &mut client_task)
                .await
                .expect("client task should exit after cancellation")
                .expect("client join should succeed");
            assert!(client_result.is_ok(), "client run should stop cleanly");

            server.abort();
        }
    }

    /// #28 inactive-denial cooldown behavior. The paused tokio clock makes
    /// the 60s cooldown slices and the 81-minute budget run in milliseconds
    /// of wall time.
    #[cfg(test)]
    mod inactive_denial_tests {
        use super::*;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;
        use tokio::time::timeout;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        /// Reject the upgrade with a raw HTTP 403 carrying the
        /// X-OMT-Error code — exactly what omts sends for an inactive
        /// account/device. No websocket upgrade happens.
        async fn reject_403(stream: tokio::net::TcpStream, code: &str) {
            use tokio::io::AsyncBufReadExt;
            // Closing with unread request bytes can reset the connection on Windows.
            let mut s = tokio::io::BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(s.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let resp = format!(
                "HTTP/1.1 403 Forbidden\r\nX-OMT-Error: {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            s.write_all(resp.as_bytes()).await.expect("write 403");
            s.flush().await.expect("flush 403");
        }

        /// An explicit denial with budget left COOLS DOWN instead of
        /// stopping: the run must still be alive (probing) after several
        /// cooldown slices have passed.
        #[tokio::test(start_paused = true)]
        async fn explicit_denial_with_budget_cools_down_and_keeps_probing() {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let (denied_tx, denied_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept");
                reject_403(stream, "account_inactive").await;
                denied_tx.send(()).expect("notify denied");
                // Never accept again: later probes park in the TCP backlog.
                std::future::pending::<()>().await;
                #[allow(unreachable_code)]
                drop(listener);
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let client_arc = std::sync::Arc::new(client);
            let mut task = {
                let client = client_arc.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move { client.run(rx, cancel, |_| {}, || {}).await })
            };

            denied_rx.await.expect("first attempt denied");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(client_arc.in_inactive_episode());
            assert_eq!(
                client_arc.take_inactive_exit(),
                None,
                "no exit before the budget is spent"
            );

            // Several cooldown slices pass (virtual time) — the run must
            // still be probing, not parked, not crashed.
            tokio::time::sleep(Duration::from_secs(180)).await;
            assert!(
                timeout(Duration::from_millis(50), &mut task).await.is_err(),
                "run must keep probing while budget remains"
            );

            cancel.cancel();
            let result = timeout(Duration::from_secs(10), &mut task)
                .await
                .expect("run must end on cancel")
                .expect("join");
            assert!(result.is_ok());
            server.abort();
        }

        /// Budget spent + another explicit denial: the run ENDS with the
        /// inactive-exit code armed (the foreground layer writes the stop
        /// marker from it) — not a crash, not an infinite retry. The budget
        /// is pre-spent so the test needs exactly one denial.
        #[tokio::test(start_paused = true)]
        async fn explicit_denial_after_spent_budget_parks() {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept");
                reject_403(stream, "account_inactive").await;
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let client_arc = std::sync::Arc::new(client);
            // Pre-spend the 81-minute cooldown budget.
            *client_arc.inactive_budget.lock().unwrap() = Some(Duration::ZERO);
            let mut task = {
                let client = client_arc.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move { client.run(rx, cancel, |_| {}, || {}).await })
            };

            let result = timeout(Duration::from_secs(600), &mut task)
                .await
                .expect("run must end when a denial lands on a spent budget")
                .expect("join");
            let err = result.expect_err("run must fail after persistent denial");
            assert!(
                err.contains("explicit denial persisted past cooldown"),
                "unexpected error: {err}"
            );
            assert_eq!(client_arc.take_inactive_exit(), Some("account_inactive"));
            assert!(client_arc.in_inactive_episode());
            server.await.expect("server join");
        }

        /// A completed handshake (101) in the middle of an episode resets
        /// it: the account was reactivated server-side, the agent is back
        /// to ordinary reconnect semantics.
        #[tokio::test(start_paused = true)]
        async fn successful_connect_resets_the_episode() {
            use tokio_tungstenite::accept_hdr_async;

            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let (denied_tx, denied_rx) = tokio::sync::oneshot::channel();
            let (connected_tx, connected_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                // attempt 1: explicit denial
                let (stream, _) = listener.accept().await.expect("accept 1");
                reject_403(stream, "account_inactive").await;
                denied_tx.send(()).expect("notify denied");
                // attempt 2: a real upgrade, then hold the stream open
                let (stream, _) = listener.accept().await.expect("accept 2");
                #[allow(clippy::result_large_err)]
                let ws = accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                    assert_eq!(req.uri().path(), "/ws/client");
                    if let Some(proto) = req.headers().get("Sec-WebSocket-Protocol") {
                        let first = proto
                            .to_str()
                            .ok()
                            .and_then(|v| v.split(',').next())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if let Some(v) =
                            first.and_then(|v| tungstenite::http::HeaderValue::from_str(v).ok())
                        {
                            resp.headers_mut().insert("Sec-WebSocket-Protocol", v);
                        }
                    }
                    Ok(resp)
                })
                .await
                .expect("upgrade");
                connected_tx.send(()).expect("notify connected");
                // Park: hold the websocket open until the task is aborted
                // (ws must stay alive — dropping it closes the connection).
                tokio::spawn(async move {
                    let _held = ws;
                    std::future::pending::<()>().await;
                });
                std::future::pending::<()>().await;
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let cancel = CancellationToken::new();
            let client_arc = std::sync::Arc::new(client);
            let mut task = {
                let client = client_arc.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move { client.run(rx, cancel, |_| {}, || {}).await })
            };

            denied_rx.await.expect("first attempt denied");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                client_arc.in_inactive_episode(),
                "the explicit denial must start an episode"
            );

            connected_rx.await.expect("second attempt connected");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                !client_arc.in_inactive_episode(),
                "a completed handshake must reset the episode"
            );
            assert_eq!(client_arc.take_inactive_exit(), None);

            cancel.cancel();
            let result = timeout(Duration::from_secs(10), &mut task)
                .await
                .expect("run must end on cancel")
                .expect("join");
            assert!(result.is_ok());
            server.abort();
        }

        /// Reverse-reconciliation snapshots must never cross a reconnect:
        /// a snapshot collected for connection N is dropped if it only
        /// reaches the write pump after connection N+1's handshake. This is
        /// the stale-snapshot half of the zombie-session fix — applying an
        /// old holder view to a new connection would mark live sessions
        /// `lost`.
        #[tokio::test]
        async fn stale_reconcile_snapshot_never_crosses_a_reconnect() {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let (first_up_tx, first_up_rx) = tokio::sync::oneshot::channel();
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
            let (second_up_tx, second_up_rx) = tokio::sync::oneshot::channel();
            let (first_seen_tx, first_seen_rx) = tokio::sync::oneshot::channel();
            let (second_seen_tx, second_seen_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                let mut ws1 = accept_ws(&listener).await;
                first_up_tx.send(()).expect("notify first");
                let seen1 = collect_reconciles(&mut ws1, Duration::from_millis(800)).await;
                first_seen_tx.send(seen1).expect("send first seen");
                drop(ws1);
                dropped_tx.send(()).expect("notify dropped");

                let mut ws2 = accept_ws(&listener).await;
                second_up_tx.send(()).expect("notify second");
                let seen2 = collect_reconciles(&mut ws2, Duration::from_millis(1200)).await;
                second_seen_tx.send(seen2).expect("send second seen");
                park_ws(ws2);
            });

            let (client, rx) = TerminalClient::new(&format!("http://{}", addr), "device-token");
            let reconcile_tx = client.reconcile_sender();
            let gen_handle = client.snapshot_generation();
            let cancel = CancellationToken::new();
            let task = tokio::spawn({
                let cancel = cancel.clone();
                async move { client.run(rx, cancel, |_| {}, || {}).await }
            });

            timeout(Duration::from_secs(10), first_up_rx)
                .await
                .expect("first connect")
                .expect("first up");
            // The server's accept can complete just before the client's
            // connect-time drain; queue only after the pump is up.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let first_gen = gen_handle.load(std::sync::atomic::Ordering::Acquire);
            reconcile_tx
                .try_send((first_gen, snapshot(&["live-1"])))
                .expect("queue first snapshot");

            let seen1 = timeout(Duration::from_secs(10), first_seen_rx)
                .await
                .expect("first capture")
                .expect("first seen");
            assert_eq!(
                seen1,
                vec![vec!["live-1".to_string()]],
                "the first connection must see its own snapshot"
            );

            // The server has dropped the socket; the client is in its
            // reconnect backoff, so the generation has not moved yet. Queue
            // a snapshot tagged with the OLD generation — exactly what the
            // periodic task produces when it collected just before the
            // disconnect.
            timeout(Duration::from_secs(10), dropped_rx)
                .await
                .expect("drop notice")
                .expect("dropped");
            tokio::time::sleep(Duration::from_millis(100)).await;
            reconcile_tx
                .try_send((first_gen, snapshot(&["stale-live"])))
                .expect("queue stale snapshot");

            timeout(Duration::from_secs(10), second_up_rx)
                .await
                .expect("second connect")
                .expect("second up");
            // The server-side upgrade completes slightly before the client
            // finishes its post-handshake generation bump; read the value
            // only once the pump is up.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let second_gen = gen_handle.load(std::sync::atomic::Ordering::Acquire);
            assert!(
                second_gen > first_gen,
                "each connection must bump the snapshot generation"
            );
            // Post-drain stale case: this snapshot is queued AFTER the new
            // connection's drain, so only the generation tag can reject it —
            // exactly the window where a collection straddled a reconnect.
            reconcile_tx
                .try_send((first_gen, snapshot(&["stale-after-connect"])))
                .expect("queue post-drain stale snapshot");
            tokio::time::sleep(Duration::from_millis(100)).await;
            reconcile_tx
                .try_send((second_gen, snapshot(&["live-2"])))
                .expect("queue fresh snapshot");

            let seen2 = timeout(Duration::from_secs(10), second_seen_rx)
                .await
                .expect("second capture")
                .expect("second seen");
            assert_eq!(
                seen2,
                vec![vec!["live-2".to_string()]],
                "snapshots tagged for an older connection must never reach the new one"
            );

            cancel.cancel();
            let _ = timeout(Duration::from_secs(10), task).await;
            server.abort();
        }

        async fn accept_ws(
            listener: &TcpListener,
        ) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
            use tokio_tungstenite::accept_hdr_async;
            let (stream, _) = listener.accept().await.expect("accept ws tcp");
            #[allow(clippy::result_large_err)]
            accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                if let Some(value) = req
                    .headers()
                    .get("Sec-WebSocket-Protocol")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.split(',').next())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|v| tungstenite::http::HeaderValue::from_str(v).ok())
                {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", value);
                }
                Ok(resp)
            })
            .await
            .expect("complete websocket handshake")
        }

        fn park_ws(ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) {
            tokio::spawn(async move {
                std::future::pending::<()>().await;
                drop(ws);
            });
        }

        fn snapshot(live: &[&str]) -> omt_common::reconcile::ReconcilePayload {
            omt_common::reconcile::ReconcilePayload {
                live: live.iter().map(|s| s.to_string()).collect(),
                recently_exited: vec![],
            }
        }

        async fn collect_reconciles(
            ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
            window: Duration,
        ) -> Vec<Vec<String>> {
            use futures_util::StreamExt;
            let mut out = Vec::new();
            let deadline = tokio::time::Instant::now() + window;
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match tokio::time::timeout(left, ws.next()).await {
                    Ok(Some(Ok(tungstenite::Message::Binary(b)))) => {
                        if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b)
                            && msg.msg_type == "reconcile"
                            && let Ok(p) = serde_json::from_str::<
                                omt_common::reconcile::ReconcilePayload,
                            >(&msg.data)
                        {
                            out.push(p.live);
                        }
                    }
                    Ok(Some(Ok(_))) => {}
                    Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
                }
            }
            out
        }

        /// Only the exact (403, X-OMT-Error) pair classifies as an explicit
        /// denial — a 500 with the header, a 403 without it, or an unknown
        /// code must stay ordinary transient errors (fail-open: a server
        /// hiccup must never park an agent).
        #[test]
        fn classify_requires_exact_403_and_known_code() {
            use tokio_tungstenite::tungstenite;

            fn http_err(status: u16, header: Option<(&str, &str)>) -> tungstenite::Error {
                let mut builder = tungstenite::http::Response::builder().status(status);
                if let Some((k, v)) = header {
                    builder = builder.header(k, v);
                }
                let resp = builder.body(Some(Vec::new())).expect("build response");
                tungstenite::Error::Http(Box::new(resp))
            }
            assert_eq!(
                TerminalClient::classify_inactive_handshake(&http_err(
                    403,
                    Some(("x-omt-error", "account_inactive"))
                )),
                Some("account_inactive")
            );
            assert_eq!(
                TerminalClient::classify_inactive_handshake(&http_err(
                    403,
                    Some(("x-omt-error", "device_inactive"))
                )),
                Some("device_inactive")
            );
            for e in [
                http_err(403, Some(("x-omt-error", "totally_unknown_code"))),
                http_err(403, None),
                http_err(403, Some(("x-other-header", "account_inactive"))),
                http_err(500, Some(("x-omt-error", "account_inactive"))),
                http_err(401, Some(("x-omt-error", "account_inactive"))),
                tungstenite::Error::ConnectionClosed,
            ] {
                assert_eq!(TerminalClient::classify_inactive_handshake(&e), None);
            }
        }

        /// Marker round-trip: write → read code → clear → read None. The
        /// autostart gate and `omtc resume` both hang off this contract.
        /// Serialized on its own lock because temp_env mutates process env.
        #[test]
        fn inactive_exit_marker_round_trip() {
            static OMT_DIR_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = OMT_DIR_ENV_LOCK.lock().unwrap();
            let tmp =
                std::env::temp_dir().join(format!("omt-inactive-marker-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            temp_env::with_var("OMT_DIR", Some(&tmp), || {
                assert_eq!(TerminalClient::read_inactive_exit_marker(), None);
                TerminalClient::write_inactive_exit_marker("account_inactive").unwrap();
                assert_eq!(
                    TerminalClient::read_inactive_exit_marker(),
                    Some("account_inactive".to_string())
                );
                TerminalClient::clear_inactive_exit_marker();
                assert_eq!(TerminalClient::read_inactive_exit_marker(), None);
            });
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    #[cfg(test)]
    mod compression_hint_tests {
        use super::{FrameCrypto, SessionKeyStore, TerminalMessage};
        use omt_common::frame::{COMP_LZ4, COMP_NONE};
        use omt_common::proto::{Header, decode_frame_parts};
        use prost::Message as _;
        use std::sync::Arc;

        /// Encode a large highly-compressible `msg_type` body under a session
        /// key and return the comp byte of the sealed payload.
        fn comp_byte_for(msg_type: &str) -> u8 {
            let key = [7u8; 32];
            let mut store = SessionKeyStore::new(std::time::Duration::from_secs(60));
            store.insert("s", key, 1);
            let store = Arc::new(std::sync::Mutex::new(store));

            // 600 bytes of repeating text: well past the 256-byte compress
            // threshold and LZ4-compressible to a fraction of the original.
            let data = "A".repeat(600);
            let msg = TerminalMessage {
                msg_type: msg_type.into(),
                session_id: "s".into(),
                data,
                ..Default::default()
            };
            let frame =
                super::encode_msg_with_encryption(&msg, &store).expect("encode must succeed");

            let (header, _, sealed): (Header, &[u8], &[u8]) =
                decode_frame_parts(&frame).expect("frame must decode");
            let header_bytes = header.encode_to_vec();
            let payload =
                FrameCrypto::decrypt(&key, &header_bytes, sealed).expect("payload must decrypt");
            payload[0]
        }

        #[test]
        fn file_transfer_bodies_skip_lz4_compression() {
            assert_eq!(comp_byte_for("file_op"), COMP_NONE);
            assert_eq!(comp_byte_for("file_download_chunk"), COMP_NONE);
            assert_eq!(comp_byte_for("file_upload_chunk"), COMP_NONE);
        }

        #[test]
        fn output_and_input_bodies_still_compress() {
            assert_eq!(comp_byte_for("output"), COMP_LZ4);
            assert_eq!(comp_byte_for("input"), COMP_LZ4);
        }

        #[test]
        fn activity_marker_stays_header_only_with_a_session_key() {
            let mut store = SessionKeyStore::new(std::time::Duration::from_secs(60));
            store.insert("s", [7u8; 32], 1);
            let store = Arc::new(std::sync::Mutex::new(store));
            let msg = TerminalMessage {
                msg_type: "output".into(),
                session_id: "s".into(),
                status: "activity_active".into(),
                ..Default::default()
            };

            let frame = super::encode_msg_with_encryption(&msg, &store)
                .expect("activity marker must encode");
            let (header, _, body) = decode_frame_parts(&frame).expect("frame must decode");
            assert_eq!(header.status, "activity_active");
            assert_eq!(header.kv, 0);
            assert!(body.is_empty());
        }
    }
}

#[cfg(test)]
mod class_split_guard_tests {
    use omt_common::proto::{
        Direction, FrameError, Header, MsgClass, MsgType, decode_frame_parts, encode_frame,
        msg_class,
    };

    /// Minimal client-side reproduction of the guard path. We verify the policy
    /// in isolation; wiring into `handle_incoming_frame` is covered by the
    /// higher-level terminal client tests.
    fn client_side_control_check(header: &Header, body: &[u8]) -> Result<(), FrameError> {
        omt_common::proto::decode_server_control(header, body, Direction::ServerToClient)
    }

    fn frame_header(t: MsgType, kv: u32) -> Header {
        Header {
            sid: "s".into(),
            r#type: t as i32,
            kv,
            ..Default::default()
        }
    }

    #[test]
    fn client_rejects_unencrypted_type_create() {
        let hdr = frame_header(MsgType::TypeCreate, 0);
        let err = client_side_control_check(&hdr, b"").expect_err("must reject");
        assert!(matches!(
            err,
            FrameError::UnencryptedClassA {
                msg_type: MsgType::TypeCreate
            }
        ));
    }

    #[test]
    fn client_rejects_type_status_with_exit_code_body() {
        // Attack vector from spec §6.1: server smuggles exit_code via body
        use prost::Message;
        let body = omt_common::proto::StatusBody {
            status: "error".into(),
            exit_code: 137,
        }
        .encode_to_vec();
        let hdr = frame_header(MsgType::TypeStatus, 0);
        let err = client_side_control_check(&hdr, &body).expect_err("must reject");
        assert!(matches!(
            err,
            FrameError::ClassBWithBody {
                msg_type: MsgType::TypeStatus,
                ..
            }
        ));
    }

    #[test]
    fn client_accepts_header_only_type_status() {
        let hdr = frame_header(MsgType::TypeStatus, 0);
        assert!(client_side_control_check(&hdr, b"").is_ok());
    }

    #[test]
    fn client_accepts_encrypted_type_claim() {
        let hdr = frame_header(MsgType::TypeClaim, 3);
        // Opaque ciphertext — guard only checks kv>0, not body content
        assert!(client_side_control_check(&hdr, b"opaque").is_ok());
    }

    #[test]
    fn frame_parts_to_terminal_msg_ignores_status_body() {
        // Even if a rogue frame slipped past the guard (it cannot, but defense
        // in depth), the body-to-message converter must not resurrect exit_code
        // from a Class B TypeStatus body.
        let hdr = Header {
            sid: "s".into(),
            r#type: MsgType::TypeStatus as i32,
            status: "connected".into(),
            exit_code: 0,
            ..Default::default()
        };
        // Construct a forged body; it must have zero influence.
        use prost::Message;
        let body = omt_common::proto::StatusBody {
            status: "exited".into(),
            exit_code: 137,
        }
        .encode_to_vec();
        // We cannot call the private function directly from an external test,
        // so invoke via the public frame_to_terminal_msg path (which uses the
        // same conversion).
        let frame = omt_common::proto::encode_frame(&hdr, &body).unwrap();
        let msg = omt_common::proto::frame_to_terminal_msg(&frame).unwrap();
        assert_eq!(msg.status, "connected");
        assert_eq!(msg.exit_code, 0);
    }

    #[test]
    fn round_trip_encode_decode_preserves_new_types() {
        // Verify TypeClaimPrompt / TypeClaimAck actually survive a wire round trip.
        for t in [MsgType::TypeClaimPrompt, MsgType::TypeClaimAck] {
            assert_eq!(msg_class(t), MsgClass::A);
            let hdr = frame_header(t, 2);
            let frame = encode_frame(&hdr, b"opaque").unwrap();
            let (decoded_hdr, _, body) = decode_frame_parts(&frame).unwrap();
            assert_eq!(decoded_hdr.r#type, t as i32);
            assert_eq!(body, b"opaque");
        }
    }

    #[test]
    fn type_heartbeat_rejected_when_plaintext() {
        // TypeHeartbeat must travel E2E-encrypted (kv > 0); a plaintext
        // heartbeat is rejected by the P0-B Class A codec guard.
        let hdr = frame_header(MsgType::TypeHeartbeat, 0);
        let err = client_side_control_check(&hdr, b"").expect_err("must reject");
        assert!(
            matches!(
                err,
                FrameError::UnencryptedClassA {
                    msg_type: MsgType::TypeHeartbeat
                }
            ),
            "TypeHeartbeat with kv=0 must be rejected as Class A; got {:?}",
            err
        );
    }

    #[test]
    fn type_heartbeat_is_class_a() {
        assert_eq!(msg_class(MsgType::TypeHeartbeat), MsgClass::A);
    }

    #[test]
    fn heartbeat_body_roundtrip() {
        use omt_common::proto::HeartbeatBody;
        use prost::Message;
        let b = HeartbeatBody {
            seq: 7,
            sent_at_ms: 1_700_000_000_123,
            downlink_aux: None,
        };
        let bytes = b.encode_to_vec();
        let got = HeartbeatBody::decode(&*bytes).unwrap();
        assert_eq!(got.seq, 7);
        assert_eq!(got.sent_at_ms, 1_700_000_000_123);
    }

    // -----------------------------------------------------------------
    // Forward-compat pins (UI Sprint 2 / B2).
    //
    // A newer omts may ship a MsgType this omtc does not yet know about
    // (e.g. TypeDeviceRenameRequest landed in PROTOCOL 3.18.0). Any omtc
    // predating that bump MUST degrade gracefully — never panic, never
    // crash the WS read loop. The guarantees below are what B2 pins:
    //
    //   1. MsgType::try_from on an unknown int returns Err (no panic).
    //   2. decode_server_control on an unknown int returns
    //      FrameError::UnknownMsgType (no panic).
    //   3. The WS read loop's call site maps per-frame Err to
    //      `tracing::warn!` and continues (see lib.rs ~L852) — an unknown
    //      type drops exactly that frame, nothing else.
    // -----------------------------------------------------------------

    #[test]
    fn try_from_unknown_msg_type_int_is_err_not_panic() {
        // A freshly-minted MsgType int from a newer omts must NOT panic
        // the try_from path. `_dispatch` on this omtc relies on
        // `.unwrap_or(MsgType::TypeOutput)` or a matching error branch.
        let r = MsgType::try_from(9999);
        assert!(
            r.is_err(),
            "MsgType::try_from(9999) must return Err, got {:?}",
            r
        );
    }

    #[test]
    fn decode_server_control_unknown_type_returns_error_not_panic() {
        // decode_server_control is the first gate in handle_incoming_frame's
        // default branch. For an unknown int, it must return
        // FrameError::UnknownMsgType — NOT panic, NOT silently pass.
        let hdr = Header {
            sid: "s".into(),
            r#type: 9999, // outside the enum
            kv: 0,
            ..Default::default()
        };
        let result = std::panic::catch_unwind(|| {
            omt_common::proto::decode_server_control(&hdr, b"", Direction::ServerToClient)
        });
        let r = result.expect("decode_server_control must not panic on unknown MsgType");
        match r {
            Err(FrameError::UnknownMsgType(s)) => {
                assert!(
                    s.contains("9999"),
                    "error must reference the unknown int, got {}",
                    s
                );
            }
            other => panic!("expected FrameError::UnknownMsgType, got {:?}", other),
        }
    }

    #[test]
    fn unknown_msg_type_frame_roundtrip_does_not_panic() {
        // Encode a frame with a future/unknown MsgType int and push it through
        // the decode path the WS loop uses. We use the codec entry points
        // reachable from tests; the higher-level handle_incoming_frame sits on
        // top of these and converts Err to a logged warning (see ws read loop).
        let hdr = Header {
            sid: "fwd-compat".into(),
            r#type: 9999,
            kv: 0,
            ..Default::default()
        };
        let frame =
            encode_frame(&hdr, b"").expect("encode must succeed — it does not inspect MsgType");
        let result = std::panic::catch_unwind(|| {
            let (decoded_hdr, _, body) = decode_frame_parts(&frame).unwrap();
            // decode_frame_parts does NOT reject unknown types — it only parses the
            // protobuf header. The guard runs a layer up.
            assert_eq!(decoded_hdr.r#type, 9999);
            assert!(body.is_empty());
            // Now run the guard the way handle_incoming_frame's default branch does.
            omt_common::proto::decode_server_control(&decoded_hdr, body, Direction::ServerToClient)
        });
        let guard = result.expect("full unknown-type decode must not panic");
        assert!(
            matches!(guard, Err(FrameError::UnknownMsgType(_))),
            "guard must reject unknown type with UnknownMsgType, got {:?}",
            guard,
        );
    }
}
pub mod identity;

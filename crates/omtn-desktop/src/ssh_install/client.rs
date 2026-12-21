//! russh connection layer for the SSH install channel (gitea oh-my-term#5).
//!
//! Pure async library — no tauri — so the engine and its tests drive real
//! sshd sessions without any window machinery. Responsibilities:
//!
//! - stream acquisition: direct TCP / SOCKS5·HTTP proxy
//!   (`omt_common::proxy_tunnels::tunnel_stream`) / one SSH jump
//!   (`channel_open_direct_tcpip` + nested `connect_stream` handshake);
//! - host key gating: the russh handler consults a per-hop decision
//!   callback and records what it saw in a side slot. The DEFAULT rejects
//!   every key; an unpinned or mismatched key aborts the handshake BEFORE
//!   any credential leaves this machine (issue #5: probe verifies the host
//!   key first, then authenticates);
//! - authentication: password / private key (OpenSSH container, optional
//!   passphrase). keyboard-interactive is deliberately NOT implemented —
//!   callers surface "unsupported" instead of ever auto-filling a password
//!   into an arbitrary server prompt;
//! - agent forwarding: never opened. The jump uses direct-tcpip nesting,
//!   no local ssh-agent is consulted, and no agent channels are requested.
//!   Default key FILES (~/.ssh/id_ed25519 & co) are tried silently before
//!   the credential window opens (gitea #9) — same list, same order as the
//!   ssh CLI itself would try.
//!
//! Per-hop credential isolation (issue #5): when a jump is configured, its
//! credentials MUST be supplied explicitly — the target's password/key is
//! never silently reused for the jump hop.

use std::sync::Arc;

use russh::client::{self, Handle};
use russh::ChannelMsg;

const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Default key files tried silently before the credential window opens:
/// `~/.ssh/{id_ed25519, id_ecdsa, id_rsa}` in that order (the ssh CLI's own
/// default list). Only files that exist and read within the bounded size
/// are returned; decoding happens at authenticate time — an encrypted key
/// without its passphrase surfaces as `KeyRejected` there and is skipped
/// like any other miss. Returns `(display path, pem)` pairs.
pub fn default_key_files() -> Vec<(String, String)> {
    const MAX_KEY_BYTES: u64 = 64 * 1024;
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    else {
        return Vec::new();
    };
    let ssh_dir = std::path::Path::new(&home).join(".ssh");
    let mut out = Vec::new();
    for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
        let path = ssh_dir.join(name);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if !meta.is_file() || meta.len() > MAX_KEY_BYTES {
            continue;
        }
        let Ok(pem) = std::fs::read_to_string(&path) else { continue };
        out.push((format!("~/.ssh/{name}"), pem));
    }
    out
}

/// Credentials for one hop. Held only in memory; Debug is hand-written to
/// keep secrets out of trace output. The secret fields are zeroized on
/// drop. Clone exists for the wizard-session credential cache (accepted
/// credentials are handed out per connection).
#[derive(Clone)]
pub struct HopCredentials {
    pub username: String,
    pub password: Option<zeroize::Zeroizing<String>>,
    /// OpenSSH private key container (openssh-format or PEM), optional
    /// passphrase for encrypted containers.
    pub private_key_pem: Option<zeroize::Zeroizing<String>>,
    pub key_passphrase: Option<zeroize::Zeroizing<String>>,
}

impl std::fmt::Debug for HopCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HopCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field(
                "private_key_pem",
                &self.private_key_pem.as_deref().map(|_| "<redacted>"),
            )
            .field("key_passphrase", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

/// Connection topology: direct, through a proxy, and/or through one SSH
/// jump host (v1 caps at one hop — issue #5).
#[derive(Debug, Clone, Default)]
pub struct Topology {
    pub jump: Option<Endpoint>,
    /// Proxy URL (socks5:// or http://), parsed by omt_common proxy_tunnels.
    pub proxy_url: Option<String>,
}

/// SHA-256 fingerprint of a server public key, base64 (the OpenSSH
/// `SHA256:` spelling minus the prefix — the UI adds it back).
pub fn fingerprint_b64(key: &russh::keys::PublicKey) -> String {
    // ssh-key's own fingerprint is byte-identical to `ssh-keygen -lf`
    // (SHA-256 over the wire-format key) — the user can cross-check it
    // against ssh-keygen output on the target machine.
    key.fingerprint(russh::keys::HashAlg::Sha256)
        .to_string()
        .strip_prefix("SHA256:")
        .unwrap_or_default()
        .to_string()
}

/// What the gate returns when the server presents its host key.
pub enum HostKeyDecision {
    /// Continue the handshake (pin matches, or the user approved TOFU).
    Accept,
    /// Abort before any credential is sent. The message is shown to the
    /// user — fingerprints are fine, secrets never.
    Reject(String),
}

/// Per-hop host-key decision callback, consulted DURING the handshake. It
/// returns a future because a first-contact (TOFU) decision waits on the
/// user; everything the future needs is cloned before it is built, so it
/// is 'static.
pub type HostKeyGate = Arc<
    dyn Fn(
            &Endpoint,
            &russh::keys::PublicKey,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = HostKeyDecision> + Send>>
        + Send
        + Sync,
>;

/// Build the host-key gate: every presented key becomes the OpenSSH-spelled
/// fingerprint + key-type STRINGS (never a borrow of the key) handed to
/// `decide`, which resolves during the handshake.
pub fn make_gate<F, Fut>(decide: F) -> HostKeyGate
where
    F: Fn(Endpoint, String, String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = HostKeyDecision> + Send + 'static,
{
    Arc::new(move |endpoint: &Endpoint, key: &russh::keys::PublicKey| {
        let fut = decide(
            endpoint.clone(),
            fingerprint_b64(key),
            key.algorithm().as_str().to_string(),
        );
        Box::pin(fut)
    })
}

struct ClientHandler {
    gate: HostKeyGate,
    endpoint: Endpoint,
}

/// Handler error: carries the host-key rejection reason (shown to the
/// user) instead of russh's generic "Unknown server key".
#[derive(Debug)]
pub enum HandlerError {
    Russh(russh::Error),
    HostKeyRejected(String),
}

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandlerError::Russh(e) => write!(f, "{e}"),
            HandlerError::HostKeyRejected(m) => write!(f, "{m}"),
        }
    }
}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        HandlerError::Russh(e)
    }
}

impl client::Handler for ClientHandler {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // The trait default rejects everything; our gate is the only path
        // that ever accepts. Host CERTIFICATES are rejected outright in
        // v1 — pinning a raw host key is the whole trust model here.
        let key = match server_public_key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key,
            russh::keys::PublicKeyOrCertificate::Certificate(_) => {
                return Err(HandlerError::HostKeyRejected(
                    "the server presented a host CERTIFICATE, which the SSH installer \
                     does not support yet (raw host keys only)"
                        .into(),
                ));
            }
        };
        match (self.gate)(&self.endpoint, key).await {
            HostKeyDecision::Accept => Ok(true),
            HostKeyDecision::Reject(reason) => Err(HandlerError::HostKeyRejected(reason)),
        }
    }
}

#[derive(Debug)]
pub enum SshError {
    Connect(String),
    HostKeyRejected(String),
    AuthFailed,
    KeyRejected(String),
    NoCredentials,
    KeyboardInteractiveUnsupported,
    Channel(String),
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshError::Connect(m) => write!(f, "cannot connect: {m}"),
            SshError::HostKeyRejected(m) => write!(f, "host key rejected: {m}"),
            SshError::AuthFailed => write!(f, "authentication failed (wrong password or key)"),
            SshError::KeyRejected(m) => write!(f, "private key rejected: {m}"),
            SshError::NoCredentials => write!(f, "no password or private key supplied"),
            SshError::KeyboardInteractiveUnsupported => write!(
                f,
                "this server requires keyboard-interactive authentication, which the \
                 SSH installer does not support yet"
            ),
            SshError::Channel(m) => write!(f, "channel error: {m}"),
        }
    }
}

impl From<russh::Error> for SshError {
    fn from(e: russh::Error) -> Self {
        SshError::Channel(format!("{e}"))
    }
}

/// One established SSH connection to the target. When a jump is in the
/// topology the jump session is already AUTHENTICATED (its credentials
/// were required to open the tunnel) and its handle is kept alive inside —
/// dropping this drops both. The target session is authenticated
/// separately via [`SshConnection::authenticate`] so the engine can order
/// TOFU decision → credential collection → authentication.
pub struct SshConnection {
    handle: Handle<ClientHandler>,
    _jump_handle: Option<Handle<ClientHandler>>,
}

impl SshConnection {
    /// Authenticate the TARGET session with the plan's target credentials.
    /// Host key gating already happened during the handshake — credentials
    /// are only sent here.
    pub async fn authenticate(&mut self, creds: &HopCredentials) -> Result<(), SshError> {
        authenticate(&mut self.handle, creds).await
    }

    /// Try the default ~/.ssh key files against this session. `Ok(Some(path))`
    /// = one key authenticated (path is the display name for the log);
    /// `Ok(None)` = none did, fall back to the credential window. A key the
    /// server rejects, or one that fails to decode (encrypted, unsupported
    /// format), is skipped; only a transport-level failure is an `Err`.
    pub async fn try_default_keys(&mut self, username: &str) -> Result<Option<String>, SshError> {
        for (display, pem) in default_key_files() {
            let creds = HopCredentials {
                username: username.to_string(),
                password: None,
                private_key_pem: Some(zeroize::Zeroizing::new(pem)),
                key_passphrase: None,
            };
            match self.authenticate(&creds).await {
                Ok(()) => return Ok(Some(display)),
                Err(SshError::AuthFailed) | Err(SshError::KeyRejected(_)) => {
                    // russh maps "auth reply channel closed" (transport
                    // drop mid-auth) to AuthFailed too — an empty failure
                    // on a CLOSED connection is a transport error, not a
                    // key mismatch: stop instead of flogging a dead
                    // session (codex P2).
                    if self.handle.is_closed() {
                        return Err(SshError::Channel(
                            "connection closed during authentication".into(),
                        ));
                    }
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    /// Query offered auth methods without sending credentials.
    pub async fn auth_methods(&mut self, username: &str) -> Result<AuthMethods, SshError> {
        probe_auth_methods(&mut self.handle, username).await
    }

    /// Run one command (see [`exec_with_stdin`]).
    pub async fn exec<F>(
        &mut self,
        command: &str,
        stdin_feed: Option<&[u8]>,
        on_chunk: F,
        byte_budget: usize,
    ) -> Result<ExecOutcome, SshError>
    where
        F: FnMut(&[u8]),
    {
        exec_with_stdin(self, command, stdin_feed, on_chunk, byte_budget).await
    }

    /// Open an SFTP session (one channel) on this connection. The
    /// subsystem request must be sent explicitly — russh-sftp expects the
    /// channel to already be an sftp channel when it starts interpreting
    /// the stream (official russh example pattern).
    pub async fn sftp(&mut self) -> Result<russh_sftp::client::SftpSession, SshError> {
        let channel = self.handle.channel_open_session().await?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| SshError::Channel(format!("sftp subsystem refused: {e}")))?;
        russh_sftp::client::SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| SshError::Channel(format!("sftp subsystem: {e}")))
    }

    pub async fn disconnect(self) {
        let _ = self
            .handle
            .disconnect(
                russh::Disconnect::ByApplication,
                "omtn ssh-install done",
                "en",
            )
            .await;
        if let Some(jump) = self._jump_handle {
            let _ = jump
                .disconnect(
                    russh::Disconnect::ByApplication,
                    "omtn ssh-install done",
                    "en",
                )
                .await;
        }
    }
}

/// Authenticate one hop handle.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    creds: &HopCredentials,
) -> Result<(), SshError> {
    let user = creds.username.clone();
    if let Some(password) = creds.password.as_ref().map(|p| p.as_str()) {
        match handle.authenticate_password(&user, password).await? {
            russh::client::AuthResult::Success => return Ok(()),
            russh::client::AuthResult::Failure { .. } => return Err(SshError::AuthFailed),
        }
    }
    if let Some(pem) = creds.private_key_pem.as_ref().map(|p| p.as_str()) {
        let key = russh::keys::decode_secret_key(
            pem,
            creds.key_passphrase.as_ref().map(|p| p.as_str()),
        )
        .map_err(|e| SshError::KeyRejected(format!("{e}")))?;
        // RSA needs an explicit signature hash; every other algorithm
        // ignores the field (russh maps None → no hash for non-RSA).
        let hash_alg = if key.algorithm().is_rsa() {
            Some(russh::keys::HashAlg::Sha256)
        } else {
            None
        };
        let with_hash = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        match handle.authenticate_publickey(&user, with_hash).await? {
            russh::client::AuthResult::Success => return Ok(()),
            russh::client::AuthResult::Failure { .. } => return Err(SshError::AuthFailed),
        }
    }
    Err(SshError::NoCredentials)
}

/// Which auth methods a server offers, probed WITHOUT sending credentials
/// (the SSH "none" query). Some servers accept "none" outright.
pub enum AuthMethods {
    NoneAccepted,
    KeyboardInteractiveOnly,
    /// Password and/or publickey offered; `publickey` tells the engine
    /// whether trying the default key files can pay off at all (a
    /// password-only server would just burn MaxAuthTries budget).
    List { publickey: bool },
}

async fn probe_auth_methods(
    handle: &mut Handle<ClientHandler>,
    username: &str,
) -> Result<AuthMethods, SshError> {
    match handle.authenticate_none(username).await? {
        russh::client::AuthResult::Success => Ok(AuthMethods::NoneAccepted),
        russh::client::AuthResult::Failure {
            remaining_methods, ..
        } => {
            let has = |k: russh::MethodKind| remaining_methods.contains(&k);
            let has_pw = has(russh::MethodKind::Password);
            let has_pk = has(russh::MethodKind::PublicKey);
            let has_ki = has(russh::MethodKind::KeyboardInteractive);
            if has_ki && !has_pw && !has_pk {
                Ok(AuthMethods::KeyboardInteractiveOnly)
            } else {
                Ok(AuthMethods::List { publickey: has_pk })
            }
        }
    }
}

/// A handshake failure inside connect_stream is either our host-key gate
/// rejecting (keep the reason) or a plain russh error (connect failure).
fn map_connect_error(endpoint: &Endpoint, e: HandlerError) -> SshError {
    match e {
        HandlerError::HostKeyRejected(reason) => SshError::HostKeyRejected(reason),
        HandlerError::Russh(e) => SshError::Connect(format!("{}: {e}", endpoint.host)),
    }
}

async fn open_direct_session(
    endpoint: &Endpoint,
    proxy_url: Option<&str>,
    config: Arc<client::Config>,
    gate: HostKeyGate,
) -> Result<Handle<ClientHandler>, SshError> {
    let stream = match proxy_url {
        None => {
            let fut = tokio::net::TcpStream::connect((endpoint.host.as_str(), endpoint.port));
            tokio::time::timeout(CONNECT_TIMEOUT, fut)
                .await
                .map_err(|_| {
                    SshError::Connect(format!(
                        "{}:{} connect timed out",
                        endpoint.host, endpoint.port
                    ))
                })?
                .map_err(|e| SshError::Connect(format!("{}: {e}", endpoint.host)))?
        }
        Some(raw) => {
            let proxy = omt_common::proxy_tunnels::ProxyUrl::parse(raw).ok_or_else(|| {
                // The URL may embed credentials — redact, never echo.
                SshError::Connect("invalid proxy URL".into())
            })?;
            omt_common::proxy_tunnels::tunnel_stream(
                &proxy,
                &endpoint.host,
                endpoint.port,
                CONNECT_TIMEOUT,
            )
            .await
            .map_err(SshError::Connect)?
        }
    };
    let handler = ClientHandler {
        gate,
        endpoint: endpoint.clone(),
    };
    russh::client::connect_stream(config, stream, handler)
        .await
        .map_err(|e| map_connect_error(endpoint, e))
}

/// Connect to the jump (if any) then the target, host-key-gating every
/// hop in order. The jump hop is authenticated with its OWN credentials
/// (per-hop isolation); the target session is returned UNAUTHENTICATED —
/// the engine collects credentials only after the target's host key was
/// accepted, then calls [`SshConnection::authenticate`].
pub async fn connect_session(
    target: &Endpoint,
    topology: &Topology,
    gate: HostKeyGate,
    jump_creds: Option<&HopCredentials>,
) -> Result<SshConnection, SshError> {
    let config = Arc::new(client::Config::default());

    let Some(jump_endpoint) = topology.jump.as_ref() else {
        let handle =
            open_direct_session(target, topology.proxy_url.as_deref(), config, gate).await?;
        return Ok(SshConnection {
            handle,
            _jump_handle: None,
        });
    };

    // Per-hop credential isolation: a jump needs ITS OWN credentials —
    // reusing the target's password on the jump would be exactly the
    // cross-hop backfill issue #5 forbids.
    let jump_creds = jump_creds.ok_or(SshError::AuthFailed)?;
    let mut jump_handle = open_direct_session(
        jump_endpoint,
        topology.proxy_url.as_deref(),
        config.clone(),
        gate.clone(),
    )
    .await?;
    authenticate(&mut jump_handle, jump_creds).await?;

    // Nested handshake: direct-tcpip through the jump, then a second SSH
    // handshake over that channel (russh#182 pattern).
    let channel = jump_handle
        .channel_open_direct_tcpip(target.host.clone(), target.port as u32, "127.0.0.1", 0)
        .await
        .map_err(|e| SshError::Connect(format!("jump refused connection to target: {e}")))?;
    let stream = channel.into_stream();
    let handler = ClientHandler {
        gate,
        endpoint: target.clone(),
    };
    let handle = tokio::time::timeout(
        CONNECT_TIMEOUT,
        russh::client::connect_stream(config, stream, handler),
    )
    .await
    .map_err(|_| SshError::Connect("target through jump: SSH handshake timed out".to_string()))?
    .map_err(|e| map_connect_error(target, e))?;

    // Keep the jump session handle alive alongside the target connection.
    // Dropping it would tear down the tunnel the target stream rides on.
    Ok(SshConnection {
        handle,
        _jump_handle: Some(jump_handle),
    })
}

/// Result of one finished exec.
pub struct ExecOutcome {
    /// Collected stdout (lossy UTF-8, capped by the byte budget).
    pub stdout: String,
    pub exit_code: Option<u32>,
}

/// Run one command. `stdin_feed` is written and EOF'd before reading
/// starts. `on_chunk` receives raw bytes (stdout + stderr) as they arrive
/// for live progress; `byte_budget` caps the collected stdout.
pub async fn exec_with_stdin<F>(
    conn: &mut SshConnection,
    command: &str,
    stdin_feed: Option<&[u8]>,
    mut on_chunk: F,
    byte_budget: usize,
) -> Result<ExecOutcome, SshError>
where
    F: FnMut(&[u8]),
{
    let mut channel = conn.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    if let Some(feed) = stdin_feed {
        channel.data(feed).await?;
        channel.eof().await?;
    }
    let mut collected: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut exit_code = None;
    loop {
        let Some(msg) = channel.wait().await else {
            break;
        };
        match msg {
            ChannelMsg::Data { ref data } => {
                if !truncated {
                    if collected.len() + data.len() > byte_budget {
                        let room = byte_budget.saturating_sub(collected.len());
                        collected.extend_from_slice(&data[..room]);
                        truncated = true;
                    } else {
                        collected.extend_from_slice(data);
                    }
                }
                on_chunk(data);
            }
            // stderr reaches the UI but never the protocol parser (stage
            // markers are stdout-only by contract).
            ChannelMsg::ExtendedData {
                ref data, ext: 1, ..
            } => on_chunk(data),
            ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
            // EOF only means "no more data" — sshd may deliver it BEFORE
            // the exit-status request (observed on output-less commands),
            // so keep waiting for Close; the status precedes Close.
            ChannelMsg::Eof => {}
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok(ExecOutcome {
        stdout: String::from_utf8_lossy(&collected).into_owned(),
        exit_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_public_key() -> russh::keys::PublicKey {
        russh::keys::PublicKey::from_openssh(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEAX3LLL6AFD5Kxm9fvaI54WJf62yPi/2m1jt4170M/a",
        ).unwrap()
    }

    #[test]
    fn fingerprint_is_sha256_base64() {
        let fp = fingerprint_b64(&test_public_key());
        use base64::Engine as _;
        // OpenSSH fingerprint spelling is UNPADDED base64.
        let cfg = base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent);
        let engine = base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, cfg);
        assert_eq!(engine.decode(&fp).unwrap().len(), 32);
        // Deterministic for a fixed key.
        assert_eq!(fp, fingerprint_b64(&test_public_key()));
    }

    #[tokio::test]
    async fn gate_hands_decide_the_openssh_spelled_fingerprint() {
        // The decide callback must receive exactly what the user will see
        // in the confirm window: endpoint, unpadded SHA-256 base64, and
        // the OpenSSH key-type name.
        let gate = make_gate(|ep, fp, key_type| async move {
            assert_eq!(ep.host, "h");
            assert_eq!(fp.len(), 43); // 32-byte SHA-256 in unpadded base64
            assert_eq!(key_type, "ssh-ed25519");
            HostKeyDecision::Reject("test".into())
        });
        let key = test_public_key();
        let ep = Endpoint {
            host: "h".into(),
            port: 22,
        };
        assert!(matches!(gate(&ep, &key).await, HostKeyDecision::Reject(_)));
    }

    #[test]
    fn key_type_spelling_matches_openssh_names() {
        assert_eq!(test_public_key().algorithm().as_str(), "ssh-ed25519");
    }
}

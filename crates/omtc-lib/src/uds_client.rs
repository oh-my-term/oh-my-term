//! Async IPC client for connecting to the PTY holder from the transport.
//! On Unix: connects via a Unix domain socket.
//! On Windows: reads the TCP port from `<sock_path>.port` and connects via TCP.

use crate::holder::{HolderMessage, SessionInfo};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// How long the peer has to answer an `auth_challenge` with a valid proof.
/// The local holder answers immediately; an impostor or a pre-W3-02 holder
/// closes or stays silent instead.
const HOLDER_PROOF_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Upper bound on the proof reply line, newline included (issue #16, codex
/// round 1). The peer has not proved anything yet, so nothing it sends may
/// be buffered without limit: the real reply is a ~100-byte JSON message,
/// and this is the holder's own budget for unauthenticated handshake lines.
const HOLDER_PROOF_LINE_MAX_BYTES: usize = crate::holder::MAX_AUTH_LINE_BYTES;

/// `read_line` with the line capped at `limit` bytes (newline included):
/// `InvalidData` once the line is longer. Reads THROUGH `reader` — whatever
/// it pre-read past the line stays in its buffer for the caller.
async fn read_line_capped<R>(reader: &mut R, line: &mut String, limit: usize) -> std::io::Result<usize>
where
    R: AsyncBufRead + Unpin,
{
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
    // One byte of slack, so an over-long line is DETECTED rather than
    // silently cut off at the cap.
    let read = (&mut *reader)
        .take(limit as u64 + 1)
        .read_line(line)
        .await?;
    if read > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "holder reply line exceeds the handshake cap",
        ));
    }
    Ok(read)
}

/// Blocking form of [`read_line_capped`], plus a TOTAL deadline: a peer
/// that drips a byte well inside any single read timeout would otherwise
/// reset it forever. What arrived before a timeout is kept and the wait
/// resumes, until the line ends, the cap is hit, or `deadline` passes
/// (`TimedOut`).
///
/// No single read may outwait the budget (issue #16, codex round 2):
/// before every read, `arm_read_timeout` is asked to put
/// `min(read_timeout, what is left until the deadline)` on the socket
/// behind `reader`; an arm that fails is an error at once — a wait that
/// cannot be bounded is not entered. And the clock is looked at again
/// once the line has ended: a line that only completed AFTER the deadline
/// is refused like an unfinished one.
///
/// Deliberately NOT `BufRead::read_line` under a cap: `read_line` loops
/// internally until the newline and never hands control back while bytes
/// keep trickling in, so no outer check could ever run. This collects the
/// line one buffer at a time and looks at the clock between buffers.
fn read_line_capped_blocking<R: std::io::BufRead>(
    reader: &mut R,
    line: &mut String,
    limit: usize,
    deadline: std::time::Instant,
    read_timeout: std::time::Duration,
    arm_read_timeout: &mut dyn FnMut(std::time::Duration) -> std::io::Result<()>,
) -> std::io::Result<usize> {
    use std::io::ErrorKind;
    let too_long = || {
        std::io::Error::new(
            ErrorKind::InvalidData,
            "holder reply line exceeds the handshake cap",
        )
    };
    let past_deadline = || {
        std::io::Error::new(
            ErrorKind::TimedOut,
            "holder did not prove its identity before the deadline",
        )
    };
    // Bytes, not a String: UTF-8 is validated once the line is complete
    // (as `read_line` does), and nothing past `limit + 1` is ever stored.
    let mut bytes = Vec::new();
    loop {
        if bytes.len() > limit {
            return Err(too_long());
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(past_deadline());
        }
        // This read blocks for at most what is left of the budget — and
        // never longer than one read timeout while there is more.
        let left = deadline - now;
        if let Err(e) = arm_read_timeout(read_timeout.min(left)) {
            return Err(std::io::Error::new(
                e.kind(),
                format!("cannot bound the wait for the holder: {e}"),
            ));
        }
        let took = {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // One socket read timed out. A peer that has said NOTHING
                // for a whole read timeout is not going to prove anything
                // (the holder answers at once): fail, exactly as before.
                // One that keeps DRIPPING must not reset that timeout
                // forever — the deadline ends that.
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if bytes.is_empty() {
                        return Err(e);
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            if available.is_empty() {
                break; // EOF
            }
            let in_line = available
                .iter()
                .position(|&b| b == b'\n')
                .map_or(available.len(), |newline| newline + 1);
            // One byte of slack past the cap, so an over-long line is
            // DETECTED rather than silently cut off; everything after what
            // is taken stays in the reader.
            let take = in_line.min(limit + 1 - bytes.len());
            bytes.extend_from_slice(&available[..take]);
            take
        };
        reader.consume(took);
        if bytes.last() == Some(&b'\n') {
            break;
        }
    }
    // The line ended — but a read that returned after the deadline makes
    // it late all the same.
    if std::time::Instant::now() >= deadline {
        return Err(past_deadline());
    }
    if bytes.len() > limit {
        return Err(too_long());
    }
    let appended = String::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(ErrorKind::InvalidData, "holder reply line is not valid UTF-8")
    })?;
    let before = line.len();
    line.push_str(&appended);
    Ok(line.len() - before)
}

/// Parse one reply line from the holder and decide whether it proved it
/// holds `token` for our `nonce`. Shared by the async and blocking clients.
fn proof_reply_verifies(line: &str, token: &str, nonce: &str) -> Result<(), String> {
    let reply: HolderMessage =
        serde_json::from_str(line).map_err(|e| format!("auth proof parse: {e}"))?;
    let proved = reply.msg_type == "auth_proof"
        && reply
            .proof
            .as_deref()
            .is_some_and(|claimed| crate::holder::holder_auth_proof_matches(token, nonce, claimed));
    if proved {
        Ok(())
    } else {
        Err(
            "the peer on the holder port did not prove it holds the IPC token \
             (impostor, or a pty-holder older than this omtc — restart it with `omtc restart`)"
                .to_string(),
        )
    }
}

/// issue #16 W3-02: make the holder prove it holds `token` BEFORE this side
/// reveals the token (see `holder::holder_auth_proof`). Nothing but a fresh
/// nonce leaves this process until the proof is verified, so a process
/// squatting on the holder port — or sitting on a stale port file — never
/// sees the token. Must run through the SAME reader the connection keeps
/// using: the proof reply is typically read together with later bytes.
pub async fn prove_holder_then_auth<W, R>(writer: &mut W, reader: &mut R, token: &str) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    use crate::holder::{holder_auth, holder_auth_challenge, new_holder_auth_nonce};

    let nonce = new_holder_auth_nonce();
    let challenge = serde_json::to_string(&holder_auth_challenge(&nonce))
        .map_err(|e| format!("auth challenge: {e}"))?
        + "\n";
    writer
        .write_all(challenge.as_bytes())
        .await
        .map_err(|e| format!("auth challenge send: {e}"))?;

    let mut line = String::new();
    let read = tokio::time::timeout(
        HOLDER_PROOF_TIMEOUT,
        read_line_capped(reader, &mut line, HOLDER_PROOF_LINE_MAX_BYTES),
    )
    .await
    .map_err(|_| "holder did not prove its identity in time".to_string())?
    .map_err(|e| format!("auth proof read: {e}"))?;
    if read == 0 {
        return Err(
            "the peer on the holder port closed the connection without proving its identity \
             (impostor, or a pty-holder older than this omtc — restart it with `omtc restart`)"
                .to_string(),
        );
    }
    proof_reply_verifies(&line, token, &nonce)?;

    let auth_msg = serde_json::to_string(&holder_auth(token))
        .map_err(|e| format!("auth: {e}"))?
        + "\n";
    writer
        .write_all(auth_msg.as_bytes())
        .await
        .map_err(|e| format!("auth send: {e}"))
}

/// Upper bound on ONE blocking read while the proof is awaited (issue #16,
/// codex round 2). Each read is armed with the smaller of this and
/// whatever is left of [`HOLDER_PROOF_TIMEOUT`], so no single read runs
/// past the budget — and a peer that says nothing fails at this timeout,
/// long before the budget is spent.
const HOLDER_PROOF_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Bound each read on the reader's own socket handle as well as the whole
/// handshake. Restore the caller's timeout before the next exchange.
pub fn prove_holder_then_auth_blocking<W, R>(
    writer: &mut W,
    reader: &mut R,
    token: &str,
    arm_read_timeout: &mut dyn FnMut(std::time::Duration) -> std::io::Result<()>,
) -> Result<(), String>
where
    W: std::io::Write,
    R: std::io::BufRead,
{
    use crate::holder::{holder_auth, holder_auth_challenge, new_holder_auth_nonce};

    let nonce = new_holder_auth_nonce();
    let challenge = serde_json::to_string(&holder_auth_challenge(&nonce))
        .map_err(|e| format!("auth challenge: {e}"))?
        + "\n";
    writer
        .write_all(challenge.as_bytes())
        .map_err(|e| format!("auth challenge send: {e}"))?;

    let mut line = String::new();
    let read = read_line_capped_blocking(
        reader,
        &mut line,
        HOLDER_PROOF_LINE_MAX_BYTES,
        std::time::Instant::now() + HOLDER_PROOF_TIMEOUT,
        HOLDER_PROOF_READ_TIMEOUT,
        arm_read_timeout,
    )
    .map_err(|e| format!("auth proof read: {e}"))?;
    if read == 0 {
        return Err(
            "the peer on the holder port closed the connection without proving its identity"
                .to_string(),
        );
    }
    proof_reply_verifies(&line, token, &nonce)?;

    let auth_msg = serde_json::to_string(&holder_auth(token))
        .map_err(|e| format!("auth: {e}"))?
        + "\n";
    writer
        .write_all(auth_msg.as_bytes())
        .map_err(|e| format!("auth send: {e}"))
}

/// The stream a holder connection runs on: the Unix socket, or the
/// loopback TCP connection to the port the record names (Windows).
#[cfg(unix)]
type HolderStream = tokio::net::UnixStream;
#[cfg(windows)]
type HolderStream = tokio::net::TcpStream;

/// The Windows holder endpoint record (`pty.port`): the loopback port and
/// the IPC token, one per line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderPortRecord {
    pub port: u16,
    pub token: String,
}

/// Parse the Windows port record. Both lines are REQUIRED (issue #16, codex
/// round 1): the token is the only thing that lets a client tell the holder
/// from whatever else sits on that port (see `prove_holder_then_auth`). A
/// record without one was written by a pty-holder from before the token
/// existed, or is damaged — the caller must refuse it by name. Accepting
/// it as "no token to prove" made every Windows entry talk to an
/// unverified endpoint: session listings to whoever answered, and the
/// transport's whole business protocol on top.
pub fn parse_holder_port_record(content: &str) -> Result<HolderPortRecord, String> {
    let mut lines = content.lines();
    let port_line = lines.next().ok_or("the holder port file is empty")?;
    let port: u16 = port_line
        .trim()
        .parse()
        .map_err(|e| format!("parsing holder port: {e}"))?;
    let token = lines
        .next()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or(
            "the holder port file has no IPC token (written by a pty-holder older than this \
             omtc, or damaged) — restart the holder with `omtc restart`",
        )?;
    Ok(HolderPortRecord {
        port,
        token: token.to_string(),
    })
}

/// The holder's endpoint as this process read it ONCE from the
/// installation's record (issue #16, codex round 6): the trust decided on
/// that read ([`HolderTrust`]) and the connection made through
/// [`HolderEndpoint::connect`] are then about the same port and the same
/// token. Reading the file a second time for the connection let the two
/// disagree whenever the holder was replaced in between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderEndpoint {
    record: Option<HolderPortRecord>,
}

impl HolderEndpoint {
    /// Read the record behind `sock_path`. Unix has none — the socket path
    /// itself is the boundary — and connects to that path.
    #[cfg(unix)]
    pub fn read(sock_path: &str) -> Result<Self, String> {
        let _ = sock_path;
        Ok(Self { record: None })
    }

    /// Read the record behind `sock_path` (`<sock_path>.port` on Windows):
    /// port and token, both required ([`parse_holder_port_record`]).
    #[cfg(windows)]
    pub fn read(sock_path: &str) -> Result<Self, String> {
        let port_path = std::path::Path::new(sock_path).with_extension("port");
        let content = std::fs::read_to_string(&port_path)
            .map_err(|e| format!("reading holder port file: {}", e))?;
        let record = parse_holder_port_record(&content)
            .map_err(|e| format!("reading holder port file: {}", e))?;
        Ok(Self {
            record: Some(record),
        })
    }

    /// The loopback port the record names; `None` where there is no record.
    pub fn port(&self) -> Option<u16> {
        self.record.as_ref().map(|record| record.port)
    }

    /// The loopback endpoint the record names (`127.0.0.1:<port>` — the
    /// holder binds that address explicitly, IPv4 only; an IPv6 endpoint is
    /// not a combination this build has); `None` where there is no record.
    pub fn loopback_endpoint(&self) -> Option<std::net::SocketAddr> {
        self.port()
            .map(|port| std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)))
    }

    /// Connect to the endpoint. Returns the stream, the token the record
    /// carries (`None` on Unix), and what the connected socket says about
    /// its peer ([`PeerFacts`]; `None` on Unix, and on Windows whenever
    /// nothing can be read — which never allows the old greeting).
    pub async fn connect(&self, sock_path: &str) -> Result<(HolderStream, Option<String>, Option<PeerFacts>), String> {
        #[cfg(unix)]
        {
            let _ = self;
            let stream = tokio::net::UnixStream::connect(sock_path)
                .await
                .map_err(|e| format!("connecting to holder: {}", e))?;
            Ok((stream, None, None))
        }
        #[cfg(windows)]
        {
            let _ = sock_path;
            let record = self
                .record
                .as_ref()
                .ok_or("no holder port record was read")?;
            let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, record.port));
            let stream = tokio::net::TcpStream::connect(addr)
                .await
                .map_err(|e| format!("connecting to holder: {}", e))?;
            // Read on the connected socket, before anything is written on
            // it (issue #16, codex round 6): a blocking table lookup that
            // takes a millisecond or two.
            let peer = peer_facts_of(&stream).await;
            Ok((stream, Some(record.token.clone()), peer))
        }
    }
}

mod peer_identity;
pub use peer_identity::*;

/// The `auth` line of the token-first (pre-proof-round) order: what a
/// client sends an old holder, and what a holder of this line still takes
/// from a client that never heard of the proof round.
pub fn legacy_auth_line(token: &str) -> Result<String, String> {
    use crate::holder::holder_auth;
    serde_json::to_string(&holder_auth(token))
        .map_err(|e| format!("auth: {e}"))
        .map(|line| line + "\n")
}

/// The holders this process already reported greeting the old way.
static LEGACY_HOLDERS_NOTED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// What the user is told about a holder used the old way.
pub fn legacy_holder_notice(pid: u32, version: &str) -> String {
    format!(
        "the pty-holder in use (pid {pid}) is HOLDER {version}, older than this omtc's {}: \
         it predates holder-side IPC authentication, so this connection sent the IPC token \
         without the holder proving itself. Run `omtc restart` when convenient — it \
         interrupts the sessions open then",
        omt_common::version::HOLDER
    )
}

/// Say that the holder `pid` (HOLDER `version`) is being used the old,
/// unauthenticated way — a `warn`, so it reaches the terminal of a short
/// command (tracing writes to stderr) and the log of a long-lived client.
/// Once per process and holder; again when the holder changes. `false` when
/// it was already said for this one.
pub fn note_legacy_holder(pid: u32, version: &str) -> bool {
    let first = LEGACY_HOLDERS_NOTED
        .lock()
        .map(|mut noted| {
            if noted.contains(&pid) {
                false
            } else {
                noted.push(pid);
                true
            }
        })
        .unwrap_or(true);
    if first {
        tracing::warn!("{}", legacy_holder_notice(pid, version));
    }
    first
}

/// Verify the holder on a fresh connection before anything else leaves on
/// it. Every client entry goes through here, so none can skip it: Windows
/// always has a token to verify against (`parse_holder_port_record` refuses
/// a record without one); on Unix the socket itself is the boundary (UDS
/// 0600 inside the user's `~/.omt`) and there is nothing to prove.
///
/// With a token, the order is the caller's [`HolderTrust`] AND what the
/// connected socket says about its peer (`peer`, see [`PeerFacts`]): the
/// proof round unless the installation vouched for an old holder AND the
/// peer is that holder on this very connection
/// ([`legacy_greeting_allowed`] — then the token goes first, and the user
/// is told). A vouched-for holder that is not what this socket is
/// connected to is not vouched for here: proof is demanded, and a peer
/// that cannot give it gets nothing.
async fn verify_holder<W, R>(
    writer: &mut W,
    reader: &mut R,
    token: &Option<String>,
    trust: &HolderTrust,
    peer: Option<&PeerFacts>,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    match (token, trust) {
        (None, _) => Ok(()),
        (Some(token), HolderTrust::VerifiedLegacyHolder { pid, version, endpoint, .. })
            if legacy_greeting_allowed(trust, peer) =>
        {
            let auth = legacy_auth_line(token)?;
            writer
                .write_all(auth.as_bytes())
                .await
                .map_err(|e| format!("auth send: {e}"))?;
            note_legacy_holder(*pid, version);
            Ok(())
        }
        (Some(token), HolderTrust::VerifiedLegacyHolder { endpoint, .. }) => {
            tracing::warn!(
                "the connection to {endpoint} is not the verified pty-holder's ({peer:?}):                  asking for proof instead of the old greeting"
            );
            prove_holder_then_auth(writer, reader, token).await
        }
        (Some(token), HolderTrust::ProveFirst) => {
            prove_holder_then_auth(writer, reader, token).await
        }
    }
}

/// Async sender for writing messages to the holder.
#[derive(Clone)]
pub struct HolderSender {
    tx: mpsc::Sender<HolderMessage>,
}

impl HolderSender {
    /// Non-blocking send (for use in sync callbacks).
    pub fn try_send(&self, msg: HolderMessage) -> Result<(), String> {
        self.tx
            .try_send(msg)
            .map_err(|e| format!("holder send: {}", e))
    }

    /// Bounded-await send for lossless control traffic (gitea#8 M2):
    /// output-credit returns must never drop at a full relay queue —
    /// await capacity instead; a Closed channel is the connection
    /// generation dying (the caller settles by generation).
    pub async fn send(&self, msg: HolderMessage) -> Result<(), String> {
        self.tx
            .send(msg)
            .await
            .map_err(|e| format!("holder send: {}", e))
    }
}

/// Connect to the PTY holder UDS.
///
/// Returns a sender for writing messages and a JoinHandle for the read pump.
/// When the read pump completes, the holder connection is lost.
pub async fn connect_holder(
    sock_path: &str,
    on_message: impl Fn(HolderMessage) + Send + 'static,
) -> Result<(HolderSender, tokio::task::JoinHandle<()>), String> {
    connect_holder_opts(sock_path, on_message, true).await
}

/// `output_credit_opt_in`: opt this connection into holder output-flow
/// control (batch 3b §5.1). Only transports that REPLENISH credits may opt
/// in — `omtc attach` consumes output through its own path and has no
/// replenisher, so opting it in would starve the holder's PTY read loop
/// for every session of that holder (codex round 1).
pub async fn connect_holder_opts(
    sock_path: &str,
    on_message: impl Fn(HolderMessage) + Send + 'static,
    output_credit_opt_in: bool,
) -> Result<(HolderSender, tokio::task::JoinHandle<()>), String> {
    let endpoint = HolderEndpoint::read(sock_path)?;
    connect_holder_with_trust(
        sock_path,
        &endpoint,
        on_message,
        output_credit_opt_in,
        &HolderTrust::ProveFirst,
    )
    .await
}

/// [`connect_holder_opts`] with what the caller knows about the holder:
/// the endpoint as it read it ONCE ([`HolderEndpoint::read`]) and the trust
/// decided on that same read — `omtc` passes `runtime::holder_trust_at`.
/// Nothing in here decides the trust: an entry that was told nothing
/// demands the proof, and a trust for another connection than this one
/// ([`PeerFacts`]) counts for nothing.
pub async fn connect_holder_with_trust(
    sock_path: &str,
    endpoint: &HolderEndpoint,
    on_message: impl Fn(HolderMessage) + Send + 'static,
    output_credit_opt_in: bool,
    trust: &HolderTrust,
) -> Result<(HolderSender, tokio::task::JoinHandle<()>), String> {
    let (stream, token, peer) = endpoint.connect(sock_path).await?;
    greet_and_run(stream, token, peer, on_message, output_credit_opt_in, trust).await
}

/// Connect to the holder, authenticate, synchronously write + flush every
/// message in `messages`, and shut down the write half so socket I/O errors
/// are returned directly to the caller instead of hidden behind a channel.
pub async fn send_messages_with_trust(
    sock_path: &str,
    endpoint: &HolderEndpoint,
    messages: &[HolderMessage],
    trust: &HolderTrust,
) -> Result<(), String> {
    let (stream, token, peer) = endpoint.connect(sock_path).await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::with_capacity(4096, reader);
    verify_holder(&mut writer, &mut reader, &token, trust, peer.as_ref()).await?;
    let hello = serde_json::to_string(&HolderMessage {
        msg_type: "hello".into(),
        ..Default::default()
    })
    .unwrap()
        + "\n";
    writer
        .write_all(hello.as_bytes())
        .await
        .map_err(|e| format!("hello send: {e}"))?;
    for msg in messages {
        let mut line = serde_json::to_vec(msg).map_err(|e| format!("serialize holder msg: {e}"))?;
        line.push(b'\n');
        writer
            .write_all(&line)
            .await
            .map_err(|e| format!("holder send ({}): {e}", msg.msg_type))?;
    }
    writer
        .flush()
        .await
        .map_err(|e| format!("holder flush: {e}"))?;
    let _ = writer.shutdown().await;
    Ok(())
}

/// The body of the transport / attach connection on an already connected
/// `stream`: the greeting ([`verify_holder`], by what `peer` says), the
/// `hello`, and the two pumps.
async fn greet_and_run<S>(
    stream: S,
    token: Option<String>,
    peer: Option<PeerFacts>,
    on_message: impl Fn(HolderMessage) + Send + 'static,
    output_credit_opt_in: bool,
    trust: &HolderTrust,
) -> Result<(HolderSender, tokio::task::JoinHandle<()>), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    // Built BEFORE the handshake: the read pump must keep whatever the
    // BufReader pre-read past the proof reply.
    let mut reader = BufReader::with_capacity(1024 * 1024, reader);

    // If the port file contained an IPC token, the holder first proves it
    // holds it, then this side sends auth (issue #16 W3-02). Mandatory at
    // every entry — see `verify_holder`.
    verify_holder(&mut writer, &mut reader, &token, trust, peer.as_ref()).await?;

    // Batch 3b (#210 §5.1): opt this connection into holder output-flow
    // control. An old holder treats the unknown message as a no-op warning
    // and keeps today's drop-on-overflow semantics.
    let hello = serde_json::to_string(&HolderMessage {
        msg_type: "hello".into(),
        credit_opt_in: output_credit_opt_in,
        ..Default::default()
    })
    .unwrap()
        + "\n";
    writer
        .write_all(hello.as_bytes())
        .await
        .map_err(|e| format!("hello send: {}", e))?;

    let (out_tx, mut out_rx) = mpsc::channel::<HolderMessage>(256);

    // End both pumps with their connection. Dropping the split writer does
    // not close the socket while the reader still owns its half. A viewer
    // that leaves would otherwise strand that reader until the holder exits.
    let read_handle = tokio::spawn(async move {
        let write = async {
            while let Some(msg) = out_rx.recv().await {
                let Ok(mut data) = serde_json::to_vec(&msg) else { continue };
                data.push(b'\n');
                if writer.write_all(&data).await.is_err() {
                    break;
                }
            }
        };
        let read = async move {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(msg) = serde_json::from_str::<HolderMessage>(&line) {
                            on_message(msg);
                        }
                    }
                }
            }
        };
        tokio::select! {
            _ = write => {}
            _ = read => {}
        }
    });

    Ok((HolderSender { tx: out_tx }, read_handle))
}

/// List sessions by connecting to the holder independently (no shared connection).
///
/// `detail` fills the display-only fields (cmdline/preview) — the local CLI
/// listings want them; the transport's claim/reconcile lists pass `false` so
/// reconnects never pay the /proc + vt scan.
///
/// Returns `(live, recently_exited)` — `recently_exited` is pty-holder's LRU of
/// sessions that exited within the last ~60min, used by omtc-terminal to feed
/// authoritative tombstone info to omts on reconcile.
pub async fn list_sessions(
    sock_path: &str,
    detail: bool,
) -> Result<(Vec<SessionInfo>, Vec<omt_common::reconcile::ExitRecord>), String> {
    let endpoint = HolderEndpoint::read(sock_path)?;
    list_sessions_with_trust(sock_path, &endpoint, detail, &HolderTrust::ProveFirst).await
}

/// [`list_sessions`] with what the caller knows about the holder: the
/// endpoint as it read it ONCE and the trust decided on that read (see
/// [`connect_holder_with_trust`]).
pub async fn list_sessions_with_trust(
    sock_path: &str,
    endpoint: &HolderEndpoint,
    detail: bool,
    trust: &HolderTrust,
) -> Result<(Vec<SessionInfo>, Vec<omt_common::reconcile::ExitRecord>), String> {
    let (stream, token, peer) = endpoint.connect(sock_path).await?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);

    // If the port file contained an IPC token, the holder first proves it
    // holds it, then this side sends auth (issue #16 W3-02). Mandatory at
    // every entry — see `verify_holder`.
    verify_holder(&mut writer, &mut reader, &token, trust, peer.as_ref()).await?;

    let msg = serde_json::to_string(&HolderMessage {
        msg_type: "list".into(),
        detail,
        ..Default::default()
    })
    .unwrap()
        + "\n";
    writer
        .write_all(msg.as_bytes())
        .await
        .map_err(|e| format!("send: {}", e))?;

    // The holder broadcasts output/status to EVERY connection, including this
    // throwaway one — with an active session those messages can arrive ahead
    // of the list_result. Read until the actual reply; anything else on the
    // wire is a broadcast to be dropped, not the answer. The deadline is
    // TOTAL, not per-read: under a sustained output flood the broadcasts keep
    // arriving, and the holder's send() drops the list_result outright when
    // its channel is full — a per-read timeout would then loop forever.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut line = String::new();
        match tokio::time::timeout_at(deadline, reader.read_line(&mut line)).await {
            Ok(Ok(0)) => return Err("holder closed the connection".to_string()),
            Ok(Ok(_)) => {
                let resp: HolderMessage = match serde_json::from_str(&line) {
                    Ok(r) => r,
                    Err(e) => return Err(format!("parse: {}", e)),
                };
                if resp.msg_type != "list_result" {
                    continue;
                }
                return Ok((resp.sessions, resp.recently_exited));
            }
            Ok(Err(e)) => return Err(format!("read: {}", e)),
            Err(_) => return Err("list sessions timed out".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::HolderMessage;
    use super::{HolderPortRecord, parse_holder_port_record, verify_holder};

    #[test]
    fn list_sessions_returns_recently_exited_field() {
        // Structural: the public function signature surfaces recently_exited
        // alongside live SessionInfo. Verified by inspecting the source — full IPC
        // round-trip is covered by the existing holder e2e tests.
        let src = include_str!("uds_client.rs");
        assert!(
            src.contains("pub async fn list_sessions"),
            "list_sessions must exist"
        );
        assert!(
            src.contains("recently_exited"),
            "list_sessions return value must include recently_exited"
        );
        assert!(
            src.contains("ExitRecord") || src.contains("Vec<ExitRecord>"),
            "list_sessions must reference ExitRecord type"
        );
    }

    #[tokio::test]
    async fn dropping_last_holder_sender_closes_the_connection() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::time::{Duration, timeout};
        let (transport, holder) = tokio::io::duplex(4096);
        let (sender, pump) = super::greet_and_run(
            transport, None, None, |_| {}, false, &super::HolderTrust::ProveFirst,
        ).await.unwrap();
        let mut holder = BufReader::new(holder);
        let mut line = String::new();
        holder.read_line(&mut line).await.unwrap();
        assert!(line.contains("hello"));
        drop(sender);
        assert_eq!(timeout(Duration::from_secs(1), holder.read_line(&mut line)).await.unwrap().unwrap(), 0);
        pump.await.unwrap();
    }

    /// A throwaway list connection also receives output broadcasts; the client
    /// must skip them and wait for the real list_result (the windows rig e2e: an
    /// output-flooding session made `omtc ls` report "no sessions").
    #[cfg(unix)]
    #[tokio::test]
    async fn list_sessions_skips_broadcasts_before_list_result() {
        use tokio::io::AsyncWriteExt as _;
        let temp = tempfile::TempDir::new().unwrap();
        let sock_path = temp.path().join("pty.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut line = String::new();
            let mut reader = tokio::io::BufReader::new(reader);
            use tokio::io::AsyncBufReadExt as _;
            reader.read_line(&mut line).await.unwrap();
            assert!(line.contains("\"list\""));

            // Broadcast output first — the reply must not be mistaken for it.
            writer
                .write_all(b"{\"type\":\"output\",\"session_id\":\"sid\",\"data\":\"Cg==\"}\n")
                .await
                .unwrap();
            writer
                .write_all(
                    b"{\"type\":\"list_result\",\"sessions\":[{\"id\":\"sid\",\"cmd\":\"sh\",\
                      \"running\":true,\"pid\":42}],\"recently_exited\":[]}\n",
                )
                .await
                .unwrap();
        });

        let (sessions, exits) = super::list_sessions(&sock_path.to_string_lossy(), false)
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "sid");
        assert_eq!(sessions[0].pid, 42);
        assert!(exits.is_empty());
    }

    /// The Windows port record: `port\ntoken`, with some whitespace slack.
    #[test]
    fn parse_port_file_with_token() {
        let expected = Ok(HolderPortRecord {
            port: 12345,
            token: "abcdef0123456789".to_string(),
        });
        assert_eq!(parse_holder_port_record("12345\nabcdef0123456789"), expected);
        assert_eq!(parse_holder_port_record("12345\nabcdef0123456789\n"), expected);
        assert_eq!(parse_holder_port_record(" 12345 \r\n abcdef0123456789 \r\n"), expected);
    }

    /// issue #16, codex round 1: a record WITHOUT a token — the pre-token
    /// one-line format the code used to accept — is refused by name. A
    /// client that accepted it skipped the proof round and talked to
    /// whatever listened on that port.
    #[test]
    fn parse_port_file_without_token_is_refused() {
        for content in ["54321", "54321\n", "12345\n   \n", ""] {
            let err = parse_holder_port_record(content)
                .err()
                .unwrap_or_else(|| panic!("{content:?}: a record without a token must be refused"));
            assert!(
                err.contains("no IPC token") || err.contains("empty"),
                "{content:?}: {err}"
            );
        }
        for content in ["not-a-port\ntoken\n", "70000\ntoken\n", ""] {
            assert!(parse_holder_port_record(content).is_err(), "{content:?}");
        }
        // The message names the way out.
        assert!(parse_holder_port_record("54321")
            .unwrap_err()
            .contains("omtc restart"));
    }

    /// issue #16, codex round 1: every Windows entry parses the record with
    /// the shared, token-requiring parser and verifies the holder through
    /// the one helper — no entry keeps its own "no token, skip the proof"
    /// branch.
    #[test]
    fn windows_entries_cannot_skip_holder_verification() {
        // Needles are joined from fragments: this test is part of the
        // source it scans, and a literal here would match itself.
        let src = include_str!("uds_client.rs");
        let needle = |parts: &[&str]| parts.concat();
        assert!(
            src.contains(&needle(&["parse_holder_port_record", "(&content)"])),
            "connect_ipc must parse the port record with the shared parser"
        );
        assert!(
            !src.contains(&needle(&["filter(|t| ", "!t.is_empty())"])),
            "no hand-rolled lenient token parsing"
        );
        assert!(
            !src.contains(&needle(&["if let Some(", "token) = token"])),
            "an entry must not branch on the token being absent"
        );
        assert_eq!(
            src.matches(&needle(&[
                "verify_holder(&mut writer, &mut reader, ",
                "&token, trust, peer.as_ref()).await?"
            ]))
            .count(),
            3,
            "transport/attach, send_messages, and list connections all verify the holder, \
             with the trust the caller passed in AND what the connected socket says of its peer"
        );
        assert_eq!(
            src.matches(&needle(&["endpoint.connect(", "sock_path).await?"])).count(),
            3,
            "all three connect through the endpoint that was read once"
        );
    }

    /// issue #16, old-holder compatibility: the token-first order is behind
    /// the trust and nowhere else. An entry that takes no trust demands the
    /// proof; the one trust that allows the old order is decided by `omtc`
    /// (`runtime::holder_trust`) — nothing in this file makes one up.
    #[test]
    fn the_token_first_order_is_only_ever_the_callers_decision() {
        let src = include_str!("uds_client.rs");
        let production = src
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("tests module is in this file");
        let production = format!("{production}\n{}", include_str!("uds_client/peer_identity.rs"));
        let needle = |parts: &[&str]| parts.concat();
        assert_eq!(
            production.matches(&needle(&["&HolderTrust::", "ProveFirst"])).count(),
            2,
            "exactly the two entries that take no trust default to the proof round"
        );
        assert_eq!(
            production.matches("HolderTrust::VerifiedLegacyHolder {").count(),
            3,
            "the `let` that reads it in the one rule and the two match arms — nothing here \
             constructs the trust that allows the token-first order"
        );
        // (The three are pattern matches and a `let`; a construction would
        // read `VerifiedLegacyHolder { pid: <value>` — there is none.)
        assert!(
            !production.contains(&needle(&["VerifiedLegacyHolder { pid: ", "4"])),
            "this file never makes up the trust"
        );
        // …and the arm that serves it is gated by the one rule, on the peer
        // of THIS connection, and writes the plain `auth` line, nothing
        // else, before the caller's business messages.
        let arm = production
            .split(&needle(&[
                "(Some(token), HolderTrust::VerifiedLegacyHolder { pid, version, endpoint, .. })\n",
                "            if legacy_greeting_allowed(trust, peer) =>"
            ]))
            .nth(1)
            .and_then(|rest| rest.split("\n        }\n").next())
            .expect("the legacy arm is in this file, gated by the rule");
        assert!(arm.contains("legacy_auth_line(token)?"));
        assert!(arm.contains("note_legacy_holder(*pid, version)"));
        assert!(!arm.contains("auth_challenge"), "no challenge is sent to an old holder: {arm}");
        // The rule is asked nowhere else, and the legacy line is written
        // nowhere else: a vouched-for holder on another connection proves.
        assert_eq!(
            production.matches("legacy_greeting_allowed(trust, peer)").count(),
            1,
            "ONE call site, the gate of that arm (the definition spells its first parameter \
             `trust: …`)"
        );
        assert_eq!(
            production.matches("legacy_auth_line(token)?").count(),
            1,
            "one place writes the token first: {production}"
        );
    }

    /// issue #16, codex round 6 (P1): the old greeting is bound to the
    /// connection it is sent on. The owner of the ESTABLISHED connection
    /// between the two ends is the peer — by both ends, exactly one row.
    /// issue #16, codex round 7 (P2): ESTABLISHED is the table row's OWN
    /// state (`dwState`), filtered on the raw rows before ends or owners
    /// are compared — a close-in-progress row that names both ends vouches
    /// for nothing, and a stale row lying on top of the live one does not
    /// make the lookup ambiguous.
    #[test]
    fn the_peer_is_the_owner_of_the_established_connection_between_both_ends() {
        use super::{
            owner_of_connection as owner, ConnectionOwner, TcpConnectionRow, TCP_STATE_ESTABLISHED,
        };
        let v4 = |a: [u8; 4], p: u16| std::net::SocketAddrV4::new(std::net::Ipv4Addr::from(a), p);
        let (our_end, holder_end) = (v4([127, 0, 0, 1], 40000), v4([127, 0, 0, 1], 5000));
        // MIB_TCP_STATE_CLOSE_WAIT, as Win32 counts states.
        let close_wait = 8;
        let row = |local, remote, pid, state| TcpConnectionRow { local, remote, pid, state };
        let established = |local, remote, pid| row(local, remote, pid, TCP_STATE_ESTABLISHED);

        assert_eq!(owner(&[], our_end, holder_end), ConnectionOwner::Missing);
        // The holder's side of the connection, and ours: the lookup wants
        // the holder's.
        let table = [
            established(holder_end, our_end, 7),
            established(our_end, holder_end, 999 /* us */),
            established(v4([127, 0, 0, 1], 5000), v4([127, 0, 0, 1], 40001), 7),
            established(v4([10, 0, 0, 2], 5000), our_end, 11),
            established(v4([127, 0, 0, 1], 5001), our_end, 11),
        ];
        assert_eq!(owner(&table, our_end, holder_end), ConnectionOwner::One(7));
        // Only the mirrored row (ours): nothing.
        assert_eq!(
            owner(&[established(our_end, holder_end, 999)], our_end, holder_end),
            ConnectionOwner::Missing
        );
        // Another address on the same port is not the peer.
        assert_eq!(
            owner(
                &[established(v4([10, 0, 0, 2], 5000), our_end, 11)],
                our_end,
                holder_end
            ),
            ConnectionOwner::Missing
        );
        // Two ESTABLISHED rows for the one connection cannot be told apart.
        let ambiguous = [
            established(holder_end, our_end, 7),
            established(holder_end, our_end, 11),
        ];
        assert_eq!(owner(&ambiguous, our_end, holder_end), ConnectionOwner::Ambiguous);

        // A row in another state than ESTABLISHED, even naming both ends of
        // the connection, is not the peer a token may be written to.
        assert_eq!(
            owner(&[row(holder_end, our_end, 7, close_wait)], our_end, holder_end),
            ConnectionOwner::Missing,
            "a close-in-progress row vouches for nothing"
        );
        // …and such a stale row lying on top of the live one does not make
        // the live one ambiguous: the states are compared FIRST.
        assert_eq!(
            owner(
                &[
                    established(holder_end, our_end, 7),
                    row(holder_end, our_end, 7, close_wait),
                    row(holder_end, our_end, 11, close_wait),
                ],
                our_end,
                holder_end
            ),
            ConnectionOwner::One(7),
            "non-established rows never enter the match"
        );
    }

    /// issue #16, codex round 6 (P1): the one rule. A trust vouched for
    /// before the connection allows the old greeting only on a socket
    /// whose peer IS the verified holder — same endpoint, the established
    /// row owned by the verified pid, same process instance as verified.
    #[test]
    fn the_old_greeting_is_allowed_only_for_the_verified_holder_on_this_connection() {
        use super::{legacy_greeting_allowed as allowed, ConnectionOwner, HolderTrust, PeerFacts};
        let endpoint = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));
        let elsewhere = std::net::SocketAddr::from(([127, 0, 0, 1], 5001));
        let verified = HolderTrust::VerifiedLegacyHolder {
            pid: 7,
            version: "1.9.11".to_string(),
            endpoint,
            instance: 42,
        };
        let facts = |endpoint, owner, instance_now| PeerFacts {
            endpoint,
            owner,
            instance_now,
        };
        let good = facts(endpoint, ConnectionOwner::One(7), Some(42));

        assert!(allowed(&verified, Some(&good)), "the verified holder, on this connection");
        assert!(!allowed(&verified, None), "no facts (Unix, or nothing could be read): proves");
        assert!(
            !allowed(&HolderTrust::ProveFirst, Some(&good)),
            "no trust: proves, whatever the socket says"
        );
        // The socket is connected somewhere else than the holder verified.
        assert!(!allowed(&verified, Some(&facts(elsewhere, ConnectionOwner::One(7), Some(42)))));
        // The connection's owner: missing, ambiguous, or another process
        // (a squatter that took the port after the holder went away).
        assert!(!allowed(&verified, Some(&facts(endpoint, ConnectionOwner::Missing, None))));
        assert!(!allowed(&verified, Some(&facts(endpoint, ConnectionOwner::Ambiguous, None))));
        assert!(!allowed(&verified, Some(&facts(endpoint, ConnectionOwner::One(11), Some(42)))));
        // The pid is the verified one but the process behind it is not:
        // a recycled pid, or a creation time that cannot be read.
        assert!(!allowed(&verified, Some(&facts(endpoint, ConnectionOwner::One(7), Some(43)))));
        assert!(!allowed(&verified, Some(&facts(endpoint, ConnectionOwner::One(7), None))));
    }

    /// `peer_facts` outside Windows has no table to read: nothing — and
    /// nothing never allows the old greeting.
    #[cfg(not(windows))]
    #[test]
    fn without_the_table_there_are_no_peer_facts() {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));
        assert_eq!(super::peer_facts(addr, addr), None);
    }

    /// issue #16, codex round 6 (P1): the installation vouched for an old
    /// holder — but the socket is connected to somebody else (the holder
    /// went away and the port was taken). The trust is for another
    /// connection: the client demands the proof, and the token never
    /// leaves for a peer that cannot give it.
    #[tokio::test]
    async fn a_vouched_holder_on_another_connection_proves_like_anybody_else() {
        use super::HolderTrust::VerifiedLegacyHolder;
        use tokio::io::{AsyncBufReadExt, BufReader};

        let endpoint = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));
        let trust = VerifiedLegacyHolder {
            pid: 4_242_424,
            version: "1.9.11".to_string(),
            endpoint,
            instance: 42,
        };
        // Not the verified holder: another process owns the connection.
        for (what, peer) in [
            (
                "another process owns the connection",
                Some(super::PeerFacts {
                    endpoint,
                    owner: super::ConnectionOwner::One(11),
                    instance_now: Some(42),
                }),
            ),
            ("no facts could be read", None),
        ] {
            let (client, server) = tokio::io::duplex(64 * 1024);
            let squatter = tokio::spawn(async move {
                let (reader, _writer) = tokio::io::split(server);
                let mut reader = BufReader::new(reader);
                let mut first = String::new();
                reader.read_line(&mut first).await.unwrap();
                first
                // Closes on the challenge: an old holder cannot answer it.
            });
            let connected = super::greet_and_run(
                client,
                Some(TOKEN.to_string()),
                peer,
                |_| {},
                true,
                &trust,
            )
            .await;
            assert!(connected.is_err(), "{what}: no proof, no connection");
            let seen = squatter.await.unwrap();
            assert!(seen.contains("auth_challenge"), "{what}: proof is demanded: {seen}");
            assert!(!seen.contains(TOKEN), "{what}: the token leaked: {seen}");
        }
    }

    /// On Unix there is no token: the socket itself is the boundary, and
    /// the helper sends nothing before the caller's business messages.
    #[tokio::test]
    async fn verify_holder_is_a_no_op_without_a_token() {
        use tokio::io::AsyncReadExt as _;

        let (client, mut server) = tokio::io::duplex(1024);
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = tokio::io::BufReader::new(reader);
        verify_holder(
            &mut writer,
            &mut reader,
            &None,
            &super::HolderTrust::ProveFirst,
            None,
        )
        .await
        .unwrap();
        drop(writer);
        drop(reader);
        let mut received = Vec::new();
        server.read_to_end(&mut received).await.unwrap();
        assert!(received.is_empty(), "no handshake bytes: {received:?}");
    }

    const TOKEN: &str = "live-token-0123456789abcdef";

    /// What a peer on the holder port does after reading the first line.
    #[derive(Clone, Copy, Debug)]
    enum Peer {
        /// The real holder: a valid proof for `TOKEN` bound to the nonce.
        Honest,
        /// A proof computed under a different token.
        WrongProof,
        /// A line that is not a holder message.
        Garbage,
        /// The token-first design's `auth_ok`: must NOT count as a proof.
        AuthOk,
        /// Closes without a word (what a pre-W3-02 holder does).
        Close,
        /// Never answers.
        Silent,
    }

    /// A connected socket pair for the blocking client: a loopback TCP
    /// connection (`std::io::duplex` is still unstable), which also takes
    /// the read timeout the production probe relies on. The client end
    /// is configured like the probe's socket.
    fn socket_pair() -> (std::net::TcpStream, std::net::TcpStream) {
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (client, server)
    }

    /// Drive the blocking client against `peer`; returns the client's
    /// result and every line the peer received.
    fn run_blocking(peer: Peer) -> (Result<(), String>, Vec<String>) {
        use std::io::{BufRead, BufReader, Write};
        use std::time::Duration;

        let (client, mut server) = socket_pair();
        let worker = std::thread::spawn(move || {
            let mut lines = Vec::new();
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                lines.push(line.clone());
                let nonce = nonce_of(&line);
                let reply = match peer {
                    Peer::Honest => proof_line(TOKEN, &nonce),
                    Peer::WrongProof => proof_line("another-token", &nonce),
                    Peer::Garbage => "{\"junk\":true}\n".to_string(),
                    Peer::AuthOk => "{\"type\":\"auth_ok\"}\n".to_string(),
                    Peer::Close | Peer::Silent => String::new(),
                };
                if !reply.is_empty() {
                    server.write_all(reply.as_bytes()).unwrap();
                }
                match peer {
                    // Alive but mute past the client's read timeout.
                    Peer::Silent => std::thread::sleep(Duration::from_millis(800)),
                    Peer::Close => {}
                    // Anything the client sends after an UNverified reply
                    // would be the leak this test hunts. EOF (the client
                    // hung up) ends this read; the caller drops the client
                    // before joining.
                    _ => {
                        let mut more = String::new();
                        if reader.read_line(&mut more).unwrap_or(0) > 0 {
                            lines.push(more);
                        }
                    }
                }
            }
            lines
        });
        let mut writer = client.try_clone().unwrap();
        let arming = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        let result = super::prove_holder_then_auth_blocking(
            &mut writer,
            &mut reader,
            TOKEN,
            &mut |wait| arming.set_read_timeout(Some(wait)),
        );
        // EOF for the peer's follow-up read, so `join` cannot deadlock —
        // every handle of the client socket, the arming clone included.
        drop(writer);
        drop(reader);
        drop(arming);
        let seen = worker.join().unwrap();
        (result, seen)
    }

    /// Drive the async client against `peer` (same contract).
    async fn run_async(peer: Peer) -> (Result<(), String>, Vec<String>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);

        let peer_task = tokio::spawn(async move {
            let mut lines = Vec::new();
            let (server_reader, mut server_writer) = tokio::io::split(server);
            let mut reader = BufReader::new(server_reader);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                lines.push(line.clone());
                let nonce = nonce_of(&line);
                let reply = match peer {
                    Peer::Honest => proof_line(TOKEN, &nonce),
                    Peer::WrongProof => proof_line("another-token", &nonce),
                    Peer::Garbage => "{\"junk\":true}\n".to_string(),
                    Peer::AuthOk => "{\"type\":\"auth_ok\"}\n".to_string(),
                    Peer::Close | Peer::Silent => String::new(),
                };
                if !reply.is_empty() {
                    server_writer.write_all(reply.as_bytes()).await.unwrap();
                }
                match peer {
                    // Alive but mute past the client's proof timeout.
                    Peer::Silent => tokio::time::sleep(super::HOLDER_PROOF_TIMEOUT + std::time::Duration::from_secs(1)).await,
                    Peer::Close => {}
                    // Anything the client sends after an UNverified reply
                    // would be the leak this test hunts.
                    _ => {
                        let mut more = String::new();
                        if let Ok(n) = tokio::time::timeout(
                            std::time::Duration::from_millis(300),
                            reader.read_line(&mut more),
                        )
                        .await
                            && n.unwrap_or(0) > 0
                        {
                            lines.push(more);
                        }
                    }
                }
            }
            lines
        });

        // Through `verify_holder`, the helper every client entry uses —
        // with a token it IS the proof round.
        let result = verify_holder(
            &mut writer,
            &mut reader,
            &Some(TOKEN.to_string()),
            &super::HolderTrust::ProveFirst,
            None,
        )
        .await;
        drop(writer);
        drop(reader);
        let seen = peer_task.await.unwrap();
        (result, seen)
    }

    fn nonce_of(challenge_line: &str) -> String {
        let msg: HolderMessage = serde_json::from_str(challenge_line).unwrap();
        assert_eq!(msg.msg_type, "auth_challenge", "first line: {challenge_line}");
        msg.nonce.expect("the challenge carries a nonce")
    }

    fn proof_line(token: &str, nonce: &str) -> String {
        serde_json::to_string(&HolderMessage {
            msg_type: "auth_proof".into(),
            proof: Some(crate::holder::holder_auth_proof(token, nonce)),
            ..Default::default()
        })
        .unwrap()
            + "\n"
    }

    fn assert_impostor_rejected(result: Result<(), String>, seen: Vec<String>, peer: Peer) {
        assert!(result.is_err(), "{peer:?}: an impostor must be rejected");
        assert_eq!(seen.len(), 1, "{peer:?}: only the challenge may reach the peer, got {seen:?}");
        assert!(!seen[0].contains(TOKEN), "{peer:?}: the token leaked: {seen:?}");
    }

    /// issue #16 W3-02: the client's first line carries only a nonce; the
    /// token leaves this process only after a proof that could not have
    /// been produced without already holding the token.
    #[test]
    fn blocking_client_reveals_the_token_only_to_a_proven_holder() {
        let (result, seen) = run_blocking(Peer::Honest);
        assert!(result.is_ok(), "honest holder: {result:?}");
        assert_eq!(seen.len(), 2);
        assert!(!seen[0].contains(TOKEN), "the challenge must not carry the token");
        let auth: HolderMessage = serde_json::from_str(&seen[1]).unwrap();
        assert_eq!(auth.msg_type, "auth");
        assert_eq!(auth.token.as_deref(), Some(TOKEN));

        for peer in [
            Peer::WrongProof,
            Peer::Garbage,
            Peer::AuthOk,
            Peer::Close,
            // Bounded by the socket's read timeout, as in the probe.
            Peer::Silent,
        ] {
            let (result, seen) = run_blocking(peer);
            assert_impostor_rejected(result, seen, peer);
        }
    }

    #[tokio::test]
    async fn async_client_reveals_the_token_only_to_a_proven_holder() {
        let (result, seen) = run_async(Peer::Honest).await;
        assert!(result.is_ok(), "honest holder: {result:?}");
        assert_eq!(seen.len(), 2);
        assert!(!seen[0].contains(TOKEN), "the challenge must not carry the token");
        let auth: HolderMessage = serde_json::from_str(&seen[1]).unwrap();
        assert_eq!(auth.msg_type, "auth");
        assert_eq!(auth.token.as_deref(), Some(TOKEN));

        // `Silent` waits out the proof timeout (3 s) — it pins that branch.
        for peer in [
            Peer::WrongProof,
            Peer::Garbage,
            Peer::AuthOk,
            Peer::Close,
            Peer::Silent,
        ] {
            let (result, seen) = run_async(peer).await;
            assert_impostor_rejected(result, seen, peer);
        }
    }

    /// issue #16, old-holder compatibility, at the client: an old holder
    /// (one that predates the proof round) takes the token first — and
    /// only the token: no challenge it cannot answer. The user hears of it,
    /// once per process and holder.
    #[tokio::test]
    async fn a_verified_old_holder_is_greeted_token_first_and_the_user_hears_of_it_once() {
        use super::HolderTrust::VerifiedLegacyHolder;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client, server) = tokio::io::duplex(64 * 1024);
        // What a pre-proof-round holder does: takes the token, then serves.
        let old_holder = tokio::spawn(async move {
            let (holder_reader, mut holder_writer) = tokio::io::split(server);
            let mut holder_reader = BufReader::new(holder_reader);
            let mut first = String::new();
            holder_reader.read_line(&mut first).await.unwrap();
            let mut next = String::new();
            tokio::time::timeout(
                std::time::Duration::from_millis(500),
                holder_reader.read_line(&mut next),
            )
            .await
            .expect("the client's first business message follows the token")
            .unwrap();
            holder_writer
                .write_all(b"{\"type\":\"list_result\",\"sessions\":[]}\n")
                .await
                .unwrap();
            (first, next)
        });
        let endpoint = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));
        let trust = VerifiedLegacyHolder {
            pid: 4_242_424,
            version: "1.9.11".to_string(),
            endpoint,
            instance: 42,
        };
        // The body of the transport / attach connection, on a stream that
        // carries a token (the Windows endpoint) — and whose peer is the
        // verified holder (issue #16, codex round 6: the facts of the
        // connected socket, as `HolderEndpoint::connect` reads them).
        let peer = super::PeerFacts {
            endpoint,
            owner: super::ConnectionOwner::One(4_242_424),
            instance_now: Some(42),
        };
        let connected = super::greet_and_run(
            client,
            Some(TOKEN.to_string()),
            Some(peer),
            |_| {},
            true,
            &trust,
        )
        .await;
        assert!(
            connected.is_ok(),
            "an old holder takes the token first: {:?}",
            connected.err()
        );
        drop(connected);
        let (first, next) = old_holder.await.unwrap();
        let first: HolderMessage = serde_json::from_str(&first).unwrap();
        assert_eq!(
            (first.msg_type.as_str(), first.token.as_deref()),
            ("auth", Some(TOKEN)),
            "token first — no challenge an old holder cannot answer"
        );
        assert!(next.contains("\"hello\""), "business messages follow: {next}");

        // Said once per process and holder…
        assert!(
            !super::note_legacy_holder(4_242_424, "1.9.11"),
            "already said for this holder"
        );
        // …and again for another one.
        assert!(super::note_legacy_holder(4_242_425, "1.9.11"));
    }

    /// …while an old holder that the installation did NOT vouch for —
    /// `ProveFirst` is what `omtc` decides when the record says old but the
    /// process it names is not this installation's — is refused: it can
    /// answer the challenge only by closing, and the token never leaves.
    #[tokio::test]
    async fn an_old_holder_the_records_did_not_vouch_for_is_refused() {
        let (result, seen) = run_async(Peer::Close).await;
        assert_impostor_rejected(result, seen, Peer::Close);
        let (result, seen) = run_blocking(Peer::Close);
        assert_impostor_rejected(result, seen, Peer::Close);
    }

    #[test]
    fn the_old_holder_notice_names_the_way_out() {
        let notice = super::legacy_holder_notice(42, "1.9.11");
        for part in [
            "pid 42",
            "HOLDER 1.9.11",
            &format!("older than this omtc's {}", omt_common::version::HOLDER),
            "omtc restart",
            "interrupts the sessions",
        ] {
            assert!(notice.contains(part), "{part:?} is missing from: {notice}");
        }
    }

    /// issue #16 W3-02: the handshake reads through the caller's reader, so
    /// whatever the BufReader pre-read past the proof reply (a pipelined
    /// reply) is still there for the caller.
    #[tokio::test]
    async fn async_handshake_keeps_bytes_preread_past_the_proof() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client, server) = tokio::io::duplex(64 * 1024);
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);
        let server_task = tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt as _;
            let (server_reader, mut server_writer) = tokio::io::split(server);
            let mut reader = BufReader::new(server_reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let nonce = nonce_of(&line);
            let mut burst = proof_line(TOKEN, &nonce);
            // Pipelined behind the proof, in ONE write: the client's first
            // read pulls all of it into its buffer.
            burst.push_str("{\"type\":\"list_result\",\"sessions\":[]}\n");
            server_writer.write_all(burst.as_bytes()).await.unwrap();
            // Stay connected until the client's auth arrived.
            let mut auth = String::new();
            reader.read_line(&mut auth).await.unwrap();
            auth
        });
        super::prove_holder_then_auth(&mut writer, &mut reader, TOKEN)
            .await
            .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("list_result"), "pre-read reply lost, got: {line}");
        let auth = server_task.await.unwrap();
        assert!(auth.contains(TOKEN), "the token follows a verified proof: {auth}");
    }

    /// The capped readers against plain in-memory data: a line at the cap
    /// passes, one byte more is refused, and the bytes behind the line stay
    /// in the SAME reader for the caller.
    #[tokio::test]
    async fn capped_line_readers_bound_the_line_and_keep_what_follows() {
        use std::time::{Duration, Instant};
        const LIMIT: usize = 8;
        let soon = || Instant::now() + Duration::from_secs(5);

        let mut src = std::io::Cursor::new(&b"1234567\nREST"[..]);
        let mut line = String::new();
        let n = super::read_line_capped_blocking(&mut src, &mut line, LIMIT, soon(), Duration::from_secs(5), &mut |_| Ok(())).unwrap();
        assert_eq!((n, line.as_str()), (8, "1234567\n"));
        line.clear();
        super::read_line_capped_blocking(&mut src, &mut line, LIMIT, soon(), Duration::from_secs(5), &mut |_| Ok(())).unwrap();
        assert_eq!(line, "REST", "bytes after the line stay in the caller's reader");

        let mut src = std::io::Cursor::new(&b"12345678\nREST"[..]);
        let mut line = String::new();
        let err = super::read_line_capped_blocking(&mut src, &mut line, LIMIT, soon(), Duration::from_secs(5), &mut |_| Ok(())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(line.len() <= LIMIT + 1, "nothing past the cap is buffered: {line:?}");

        // Past the deadline: TimedOut, before anything is read.
        let mut src = std::io::Cursor::new(&b"1234567\n"[..]);
        let mut line = String::new();
        let err = super::read_line_capped_blocking(
            &mut src,
            &mut line,
            LIMIT,
            Instant::now() - Duration::from_secs(1),
            Duration::from_secs(5),
            &mut |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);

        // `&[u8]` is itself an async buffered reader that advances as it is read.
        let mut src: &[u8] = b"1234567\nREST";
        let mut line = String::new();
        let n = super::read_line_capped(&mut src, &mut line, LIMIT).await.unwrap();
        assert_eq!((n, line.as_str()), (8, "1234567\n"));
        line.clear();
        super::read_line_capped(&mut src, &mut line, LIMIT).await.unwrap();
        assert_eq!(line, "REST", "bytes after the line stay in the caller's reader");

        let mut src: &[u8] = b"12345678\nREST";
        let mut line = String::new();
        let err = super::read_line_capped(&mut src, &mut line, LIMIT).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(line.len() <= LIMIT + 1, "nothing past the cap is buffered: {line:?}");
    }

    /// issue #16, codex round 1: an unverified peer's "proof" line is never
    /// buffered without limit. The cap — not the 3 s timeout — ends the
    /// read, and the token never leaves.
    #[tokio::test]
    async fn async_client_stops_reading_an_endless_proof_line_at_the_cap() {
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client, server) = tokio::io::duplex(64 * 1024);
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);
        let peer = tokio::spawn(async move {
            let (server_reader, mut server_writer) = tokio::io::split(server);
            let mut reader = BufReader::new(server_reader);
            let mut first = String::new();
            reader.read_line(&mut first).await.unwrap();
            // An unterminated line with no end in sight. The client may
            // hang up mid-flood — that is the point.
            let chunk = vec![b'x'; 8192];
            let mut sent = 0usize;
            for _ in 0..64 {
                if server_writer.write_all(&chunk).await.is_err() {
                    break;
                }
                sent += chunk.len();
            }
            // Then mute for longer than the client's proof timeout: if the
            // cap did not end the read, the timeout would.
            tokio::time::sleep(super::HOLDER_PROOF_TIMEOUT + Duration::from_secs(1)).await;
            let mut more = String::new();
            let _ = reader.read_line(&mut more).await;
            (first, sent, more)
        });

        let started = Instant::now();
        let result = verify_holder(
            &mut writer,
            &mut reader,
            &Some(TOKEN.to_string()),
            &super::HolderTrust::ProveFirst,
            None,
        )
        .await;
        let elapsed = started.elapsed();
        drop(writer);
        drop(reader);
        assert!(
            result.is_err(),
            "an endless proof line must be rejected: {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the cap, not the timeout, must end the read; took {elapsed:?}"
        );
        let (first, sent, more) = peer.await.unwrap();
        assert!(
            first.contains("auth_challenge") && !first.contains(TOKEN),
            "{first}"
        );
        assert!(!more.contains(TOKEN), "the token leaked: {more}");
        assert!(
            sent < 64 * 8192,
            "the flood was not cut off: the peer pushed {sent} bytes"
        );
    }

    /// issue #16, codex round 1: the blocking client's socket timeout
    /// bounds ONE read. A peer dripping one byte well inside that timeout
    /// kept `read_line` going forever — the liveness probe never returned,
    /// and neither the retries nor the error message were ever reached.
    /// The total deadline ends the wait.
    #[test]
    fn blocking_client_gives_up_on_a_peer_that_drips_forever() {
        use std::io::{BufRead, BufReader, Write};
        use std::time::{Duration, Instant};

        let (client, mut server) = socket_pair();
        let peer = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut first = String::new();
            let saw_challenge = reader.read_line(&mut first).unwrap_or(0) > 0;
            // One byte per 100 ms: inside the client's 400 ms read timeout,
            // never a newline — until the client hangs up.
            let mut pushed = 0usize;
            while server.write_all(b"x").is_ok() {
                pushed += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            let mut more = String::new();
            let _ = reader.read_line(&mut more);
            (saw_challenge, first, more, pushed)
        });

        let started = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut writer = client.try_clone().unwrap();
            let arming = client.try_clone().unwrap();
            let mut reader = BufReader::new(client);
            let result = super::prove_holder_then_auth_blocking(
                &mut writer,
                &mut reader,
                TOKEN,
                &mut |wait| arming.set_read_timeout(Some(wait)),
            );
            drop(writer);
            drop(reader);
            tx.send((result, started.elapsed())).unwrap();
        });
        let (result, elapsed) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the blocking client is still waiting on a dripping peer after 10 s");
        handle.join().unwrap();

        assert!(result.is_err(), "{result:?}");
        assert!(
            elapsed >= super::HOLDER_PROOF_TIMEOUT,
            "gave up on a mere read timeout while bytes were still arriving: {elapsed:?}"
        );
        assert!(
            elapsed < super::HOLDER_PROOF_TIMEOUT + Duration::from_secs(2),
            "ran past the total deadline: {elapsed:?}"
        );
        let (saw_challenge, first, more, pushed) = peer.join().unwrap();
        assert!(saw_challenge && first.contains("auth_challenge"), "{first}");
        assert!(!first.contains(TOKEN) && !more.contains(TOKEN), "the token leaked");
        assert!(pushed >= 10, "the drip never got going: {pushed} bytes");
    }

    /// A `BufRead` over fixed bytes whose FIRST `fill_buf` first sleeps for
    /// `delay` — a read that takes longer than the caller's budget whatever
    /// timeout it armed (a socket would have timed out; this one does not,
    /// which is the point).
    struct SlowFirstRead {
        data: std::io::Cursor<Vec<u8>>,
        delay: Option<std::time::Duration>,
    }

    impl SlowFirstRead {
        fn new(data: &[u8], delay: std::time::Duration) -> Self {
            Self {
                data: std::io::Cursor::new(data.to_vec()),
                delay: Some(delay),
            }
        }
    }

    impl std::io::Read for SlowFirstRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.data.read(buf)
        }
    }

    impl std::io::BufRead for SlowFirstRead {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            if let Some(delay) = self.delay.take() {
                std::thread::sleep(delay);
            }
            self.data.fill_buf()
        }

        fn consume(&mut self, n: usize) {
            self.data.consume(n);
        }
    }

    /// Hands out one byte per `fill_buf`, `pace` apart, and never a
    /// newline.
    #[derive(Default)]
    struct Drip {
        pace: std::time::Duration,
    }

    impl std::io::Read for Drip {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            buf[0] = b'x';
            Ok(1)
        }
    }

    impl std::io::BufRead for Drip {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            if !self.pace.is_zero() {
                std::thread::sleep(self.pace);
            }
            Ok(b"x")
        }

        fn consume(&mut self, _n: usize) {}
    }

    /// A reader that must never be read from.
    struct NeverRead;

    impl std::io::Read for NeverRead {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            panic!("read without a bounded wait")
        }
    }

    impl std::io::BufRead for NeverRead {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            panic!("read without a bounded wait")
        }

        fn consume(&mut self, _n: usize) {}
    }

    /// issue #16, codex round 2: the deadline used to be checked only
    /// BEFORE a read; a read that returned a complete line after it was
    /// taken for an answer in time.
    #[test]
    fn blocking_read_refuses_a_line_that_only_completed_after_the_deadline() {
        use std::io::ErrorKind;
        use std::time::{Duration, Instant};

        let mut reader = SlowFirstRead::new(
            b"{\"type\":\"auth_proof\"}\n",
            Duration::from_millis(150),
        );
        let mut line = String::new();
        let read = super::read_line_capped_blocking(
            &mut reader,
            &mut line,
            1024,
            Instant::now() + Duration::from_millis(50),
            Duration::from_secs(5),
            &mut |_| Ok(()),
        );
        assert_eq!(
            read.unwrap_err().kind(),
            ErrorKind::TimedOut,
            "a complete line that arrived after the deadline is not an answer in time"
        );
        assert!(line.is_empty());
    }

    /// issue #16, codex round 2: a wait that cannot be bounded is not
    /// entered. When the socket takes no read timeout, a silent peer would
    /// otherwise block the read forever — so the arm failure is the
    /// answer, before anything is read.
    #[test]
    fn blocking_read_fails_closed_when_the_wait_cannot_be_bounded() {
        use std::io::{Error, ErrorKind};
        use std::time::{Duration, Instant};

        let mut line = String::new();
        let err = super::read_line_capped_blocking(
            &mut NeverRead,
            &mut line,
            16,
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(500),
            &mut |_| Err(Error::new(ErrorKind::PermissionDenied, "read timeouts unsupported")),
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("cannot bound"), "{err}");
        assert!(line.is_empty());
    }

    /// …and the client built on it refuses too: the peer gets the
    /// challenge, never the token.
    #[test]
    fn blocking_client_refuses_when_the_socket_takes_no_read_timeout() {
        use std::io::{BufRead, BufReader, Error, ErrorKind};

        let (client, server) = socket_pair();
        let peer = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut first = String::new();
            let saw_challenge = reader.read_line(&mut first).unwrap_or(0) > 0;
            let mut more = String::new();
            let extra = reader.read_line(&mut more).unwrap_or(0);
            (saw_challenge, first, extra, more)
        });
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        let result = super::prove_holder_then_auth_blocking(
            &mut writer,
            &mut reader,
            TOKEN,
            &mut |_| Err(Error::new(ErrorKind::PermissionDenied, "read timeouts unsupported")),
        );
        drop(writer);
        drop(reader);
        let err = result.expect_err("a socket without a read timeout proves nothing");
        assert!(err.contains("cannot bound"), "{err}");
        let (saw_challenge, first, extra, more) = peer.join().unwrap();
        assert!(saw_challenge && first.contains("auth_challenge"), "{first}");
        assert_eq!(extra, 0, "nothing follows the challenge: {more}");
    }

    /// issue #16, codex round 2: every single read is armed with the
    /// smaller of the caller's cap and whatever is left of the budget, so
    /// one read can never outwait the deadline.
    #[test]
    fn blocking_read_never_lets_one_read_outwait_the_remaining_budget() {
        use std::io::ErrorKind;
        use std::time::{Duration, Instant};

        let budget = Duration::from_millis(200);
        let cap = Duration::from_millis(500);

        // A drip: many reads, the budget running out underneath them.
        let mut armed = Vec::new();
        let mut reader = Drip {
            pace: Duration::from_millis(2),
        };
        let started = Instant::now();
        let err = super::read_line_capped_blocking(
            &mut reader,
            &mut String::new(),
            super::HOLDER_PROOF_LINE_MAX_BYTES,
            started + budget,
            cap,
            &mut |wait| {
                armed.push(wait);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(armed.len() >= 3, "the drip never got going: {armed:?}");
        // The first read gets the whole budget (it is smaller than the cap)…
        assert!(
            armed[0] <= budget && armed[0] + Duration::from_millis(10) >= budget,
            "{armed:?}"
        );
        // …every later read no more than the one before…
        for pair in armed.windows(2) {
            assert!(pair[1] <= pair[0], "a read got MORE time than an earlier one: {armed:?}");
        }
        // …and the last one a fraction of it.
        assert!(
            *armed.last().unwrap() < budget / 4,
            "the last read still had most of the budget: {armed:?}"
        );
        assert!(
            started.elapsed() < budget + Duration::from_millis(100),
            "ran past the deadline: {:?}",
            started.elapsed()
        );

        // More budget than the cap: the cap is what a read gets.
        let mut armed = Vec::new();
        let mut reader = SlowFirstRead::new(b"line\n", Duration::ZERO);
        let read = super::read_line_capped_blocking(
            &mut reader,
            &mut String::new(),
            1024,
            Instant::now() + Duration::from_secs(10),
            cap,
            &mut |wait| {
                armed.push(wait);
                Ok(())
            },
        )
        .unwrap();
        assert!(read > 0);
        assert_eq!(armed, vec![cap]);
    }
}

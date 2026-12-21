//! Connection engine: pairing handshake, framed text/file transfer and the
//! reader/writer thread split (design §3.3, §5.1, §5.3).
//!
//! After the cryptographic handshake the caller hands two independent
//! [`FrameChannel`] handles (one per direction) to [`PeerConnection::start`].
//! `start` first completes the `PAIR_STATUS` exchange synchronously, because
//! no user data may flow before both ends trust each other, then spawns:
//!
//! - a reader thread that owns the receive half of the session, drives
//!   incoming transfers, and asks the handler for confirmations;
//! - a writer thread that owns the send half and streams `FILE_CHUNK`s inside
//!   the credit window granted by the peer.
//!
//! All outbound frames go through the writer queue, so control replies never
//! race with data frames. File bytes are staged next to the receive directory
//! and published only after the SHA-256 check, without overwriting anything.

use crate::cert::PeerAccountCert;
use crate::file::{validate_filename, IncomingSink, IncomingTransfer, SenderFlow};
use crate::handshake::Established;
use crate::identity::{fingerprint_for, fingerprint_full, peer_id_for};
use crate::net::FrameChannel;
use crate::session::{SessionReceiver, SessionSender};
use crate::store::{PairKey, PairingRecord, PairingStore};
use crate::wire::{
    CancelReason, CloseReason, ControlFrame, FileAccept, FileChunk, FileComplete, FileFinish,
    FileOffer, FileWindow, PairStatus, REJECT_BUSY, REJECT_DISK_FULL, REJECT_INVALID_OFFER, REJECT_USER_REJECTED,
    TEXT_MAX_BYTES,
};
use crate::{PeerError, Result, MAX_FRAME_LEN};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CHUNK_SIZE: u32 = 256 * 1024;

/// Verified identity of the remote peer, shown in confirmations and events.
#[derive(Debug, Clone)]
pub struct PeerSummary {
    pub pubkey: [u8; 32],
    pub peer_id: String,
    /// Full SHA-256 fingerprint, colon-separated hex (32 bytes).
    pub fingerprint: String,
    pub name: String,
    pub os: String,
    pub cert: PeerAccountCert,
}

pub struct ReceivedFile<'a> {
    pub path: &'a Path,
    pub file: Option<std::fs::File>,
    pub sha256: [u8; 32],
    pub total_bytes: u64,
}

/// What the user is asked before a first pairing is accepted. The full
/// fingerprint of both sides must be compared (design §3.3 P0): `sas` is only
/// a quick visual aid.
#[derive(Debug, Clone)]
pub struct PairPrompt {
    pub peer: PeerSummary,
    pub local_fingerprint: String,
    pub sas: u32,
    /// True when this device already had a pairing record and the peer does
    /// not (re-install / re-pair on the other side).
    pub returning_peer: bool,
}

/// UI callbacks. Every method runs on the reader thread; confirmation methods
/// may block, and the caller is responsible for its own timeout.
pub trait PeerHandler: Send + Sync + 'static {
    fn confirm_pair(&self, _prompt: &PairPrompt) -> bool {
        false
    }

    fn confirm_file(&self, _peer: &PeerSummary, _offer: &FileOffer) -> bool {
        false
    }

    fn on_text(&self, _peer: &PeerSummary, _msg_id: [u8; 16], _sent_at_ms: i64, _text: &str) {}

    fn on_text_delivered(&self, _msg_id: [u8; 16]) {}

    fn on_listener_ports(&self, _peer: &PeerSummary, _v4: u16, _v6: u16) {}

    fn on_file_progress(
        &self,
        _peer: &PeerSummary,
        _transfer_id: [u8; 16],
        _filename: &str,
        _received: u64,
        _total: u64,
    ) {
    }

    fn on_file_received(
        &self,
        _peer: &PeerSummary,
        _transfer_id: [u8; 16],
        _filename: &str,
        _saved: Option<ReceivedFile<'_>>,
        _error: Option<&str>,
    ) {
    }

    fn on_file_sent(&self, _transfer_id: [u8; 16], _filename: &str, _error: Option<&str>) {}

    fn on_file_sending(&self, _transfer_id: [u8; 16], _filename: &str, _sent: u64, _total: u64) {}

    fn on_cert_refresh(&self, _cert_bytes: &[u8]) {}

    fn on_closed(&self, _error: Option<String>) {}
}

pub struct ConnectionConfig {
    pub profile_id: String,
    pub receive_dir: PathBuf,
    pub store: Option<Arc<Mutex<PairingStore>>>,
    pub handler: Arc<dyn PeerHandler>,
    /// Address that was dialled or accepted, remembered for reconnects.
    pub remote_addr: Option<SocketAddr>,
}

/// Reason a transfer was refused, mapped to the on-wire byte.
fn reject_reason(reason: u8) -> &'static str {
    match reason {
        REJECT_USER_REJECTED => "declined by the receiver",
        REJECT_BUSY => "receiver is busy with another transfer",
        REJECT_DISK_FULL => "receiver could not create the destination file",
        REJECT_INVALID_OFFER => "receiver rejected the offer",
        _ => "rejected",
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| PeerError::Other(format!("entropy: {e}")))?;
    Ok(out)
}

enum WriterCmd {
    Frame(ControlFrame),
    Text {
        msg_id: [u8; 16],
        sent_at_ms: i64,
        text: String,
    },
    StartFile {
        path: PathBuf,
        mime: String,
    },
    Accept(FileAccept),
    Window(FileWindow),
    Complete(FileComplete),
    Cancel {
        transfer_id: [u8; 16],
        reason: CancelReason,
        text: String,
    },
    Shutdown,
}

struct Outgoing {
    transfer_id: [u8; 16],
    flow: SenderFlow,
    file: std::fs::File,
    total: u64,
    digest: Sha256,
    sent_finish: bool,
    waiting_accept: bool,
    /// Basename of the file being sent, kept alongside `flow` so the
    /// `on_file_sent` callback can report a human name (the front-end has no
    /// other way to learn the picked path's basename).
    filename: String,
}

pub struct PeerConnection {
    /// `Mutex` makes the connection `Sync` so it can be shared between the
    /// UI command threads and the per-window registry.
    commands: Mutex<Sender<WriterCmd>>,
    peer: PeerSummary,
    sas: u32,
    handshake_id: [u8; 32],
    paired_now: bool,
    closed: Arc<AtomicBool>,
    /// Either worker can end both directions when its loop exits.
    /// FrameChannel is Send but not Sync, so share the handle under a mutex.
    shutdown_handle: Arc<Mutex<Option<Box<dyn FrameChannel>>>>,
}

impl PeerConnection {
    /// Complete the pairing exchange, then start the reader/writer threads.
    /// Blocks while the user confirms a first pairing; call it from a worker
    /// thread.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        mut reader: Box<dyn FrameChannel>,
        mut writer: Box<dyn FrameChannel>,
        established: Established,
        config: ConnectionConfig,
        local_fingerprint: String,
    ) -> Result<Self> {
        let Established {
            crypto,
            remote_pubkey,
            remote_cert,
            local_cert,
            remote_name,
            remote_os,
            sas,
            h_final,
        } = established;
        let (mut sender, mut receiver) = crypto.split();
        let peer = PeerSummary {
            pubkey: remote_pubkey,
            peer_id: peer_id_for(&remote_pubkey),
            fingerprint: fingerprint_full(&fingerprint_for(&remote_pubkey)),
            name: remote_name,
            os: remote_os,
            cert: remote_cert.clone(),
        };
        let key = PairKey::new(
            &config.profile_id,
            &remote_cert.server_id,
            &remote_cert.user_id,
            &peer.pubkey,
        );
        let local_paired = config
            .store
            .as_ref()
            .and_then(|store| store.lock().ok().map(|store| store.contains(&key)))
            .unwrap_or(false);
        let local_status = if local_paired {
            PairStatus::Paired
        } else {
            PairStatus::Unpaired
        };
        write_frame(&mut writer, &mut sender, &ControlFrame::PairStatus(local_status))?;
        let remote_status = match read_control_frame(&mut *reader, &mut receiver)? {
            ControlFrame::PairStatus(status) => status,
            other => {
                return Err(PeerError::Protocol(match other {
                    ControlFrame::Close(_) => "peer closed during pairing",
                    _ => "expected PAIR_STATUS after the handshake",
                }))
            }
        };
        if matches!(remote_status, PairStatus::Rejected) {
            return Err(PeerError::PairRejected);
        }

        let mut paired_now = false;
        if local_status != PairStatus::Paired || remote_status != PairStatus::Paired {
            let prompt = PairPrompt {
                peer: peer.clone(),
                local_fingerprint,
                sas,
                returning_peer: local_paired,
            };
            let accepted = config.handler.confirm_pair(&prompt);
            write_frame(
                &mut writer,
                &mut sender,
                &ControlFrame::PairStatus(if accepted {
                    PairStatus::Accepted
                } else {
                    PairStatus::Rejected
                }),
            )?;
            if !accepted {
                return Err(PeerError::PairRejected);
            }
            match read_control_frame(&mut *reader, &mut receiver)? {
                ControlFrame::PairStatus(PairStatus::Accepted) => {}
                ControlFrame::PairStatus(PairStatus::Rejected) => {
                    return Err(PeerError::PairRejected)
                }
                _ => return Err(PeerError::Protocol("expected the peer's pairing decision")),
            }
            paired_now = !local_paired;
            persist_pairing(&config, &key, &peer, true)?;
        } else {
            // Reconnect: refresh last_seen and the remembered address. Doing
            // this only at pairing time would leave stale endpoints behind
            // after DHCP changes. This never creates a record: if another
            // window revoked the pairing while we were connecting, the
            // reconnect must fail instead of resurrecting it.
            persist_pairing(&config, &key, &peer, false)?;
        }

        let (commands, command_rx) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        // Hard authorization deadline: once either account certificate
        // expires, the connection may not carry another frame, even if both
        // sides keep sending (design §3.2.3).
        // Either side's authorization expiring ends the session.
        let auth_deadline = remote_cert.expires_at.min(local_cert.expires_at);
        let shutdown_handle = Arc::new(Mutex::new(writer.shutdown_handle()));
        let reader_shutdown = shutdown_handle.clone();
        let reader_commands = commands.clone();
        let stop_writer = commands.clone();
        let reader_handler = config.handler.clone();
        let reader_peer = Arc::new(peer.clone());
        let reader_closed = closed.clone();
        let reader_is_closed = closed.clone();
        std::thread::Builder::new()
            .name("omt-peer-reader".into())
            .spawn(move || {
                let error = reader_loop(
                    reader,
                    receiver,
                    reader_commands,
                    reader_handler.clone(),
                    reader_peer,
                    config.receive_dir,
                    IncomingSink::create,
                    auth_deadline,
                    reader_is_closed,
                );
                if !reader_closed.swap(true, Ordering::SeqCst) {
                    shutdown_transport(&reader_shutdown);
                    let _ = stop_writer.send(WriterCmd::Shutdown);
                    reader_handler.on_closed(error.err().map(|e| e.to_string()));
                }
            })
            .map_err(|e| PeerError::Other(format!("spawn reader: {e}")))?;

        let writer_handler = config.handler.clone();
        let writer_closed = closed.clone();
        let writer_shutdown = shutdown_handle.clone();
        std::thread::Builder::new()
            .name("omt-peer-writer".into())
            .spawn(move || {
                let error = writer_loop(
                    writer,
                    sender,
                    command_rx,
                    writer_handler.clone(),
                    auth_deadline,
                    Duration::from_secs(30),
                );
                if !writer_closed.swap(true, Ordering::SeqCst) {
                    shutdown_transport(&writer_shutdown);
                    writer_handler.on_closed(error.err().map(|e| e.to_string()));
                }
            })
            .map_err(|e| {
                closed.store(true, Ordering::SeqCst);
                shutdown_transport(&shutdown_handle);
                PeerError::Other(format!("spawn writer: {e}"))
            })?;

        Ok(Self {
            commands: Mutex::new(commands),
            peer,
            sas,
            handshake_id: h_final,
            paired_now,
            closed,
            shutdown_handle,
        })
    }

    pub fn peer(&self) -> &PeerSummary {
        &self.peer
    }

    pub fn sas(&self) -> u32 {
        self.sas
    }

    /// Both peers derive the same ID, so simultaneous dials pick the same connection.
    pub fn handshake_id(&self) -> [u8; 32] {
        self.handshake_id
    }

    pub fn advertise_listener_ports(&self, v4: Option<u16>, v6: Option<u16>) {
        let payload = LISTENER_PORTS_PING | (u64::from(v4.unwrap_or(0)) << 16) | u64::from(v6.unwrap_or(0));
        let _ = self.writer().send(WriterCmd::Frame(ControlFrame::Ping(payload)));
    }

    /// True when this connection performed a first pairing (both sides had to
    /// confirm), false when the record already existed.
    pub fn paired_now(&self) -> bool {
        self.paired_now
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Queue a text message. Returns the id used for the delivery ack.
    pub fn send_text(&self, text: &str) -> Result<[u8; 16]> {
        if text.len() > TEXT_MAX_BYTES {
            return Err(PeerError::Protocol("text exceeds the per-message cap"));
        }
        if self.is_closed() {
            return Err(PeerError::Other("connection is closed".into()));
        }
        let msg_id = random_bytes::<16>()?;
        self.writer()
            .send(WriterCmd::Text {
                msg_id,
                sent_at_ms: now_unix() * 1000,
                text: text.to_string(),
            })
            .map_err(|_| PeerError::Other("connection writer is gone".into()))?;
        Ok(msg_id)
    }

    /// Queue a file. Files are sent one at a time, in queue order.
    pub fn send_file(&self, path: impl Into<PathBuf>, mime: &str) -> Result<()> {
        if self.is_closed() {
            return Err(PeerError::Other("connection is closed".into()));
        }
        self.writer()
            .send(WriterCmd::StartFile {
                path: path.into(),
                mime: mime.to_string(),
            })
            .map_err(|_| PeerError::Other("connection writer is gone".into()))
    }

    /// Ask the peer to stop (`CLOSE(user_close)`) and end both local loops.
    /// The socket shutdown matters: a peer that stops reading (or a revoked
    /// pairing) must not keep the reader thread receiving and publishing.
    pub fn disconnect(&self) {
        let _ = self
            .writer()
            .send(WriterCmd::Frame(ControlFrame::Close(CloseReason::UserClose)));
        let _ = self.writer().send(WriterCmd::Shutdown);
        self.closed.store(true, Ordering::SeqCst);
        shutdown_transport(&self.shutdown_handle);
    }

    /// Deliver the user's disconnect as a clean close before shutting down.
    pub fn request_close(&self) {
        let _ = self.writer().send(WriterCmd::Frame(ControlFrame::Close(CloseReason::UserClose)));
    }

    fn writer(&self) -> std::sync::MutexGuard<'_, Sender<WriterCmd>> {
        self.commands.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

fn shutdown_transport(handle: &Mutex<Option<Box<dyn FrameChannel>>>) {
    if let Ok(mut slot) = handle.lock() {
        if let Some(transport) = slot.take() {
            let _ = transport.shutdown();
        }
    }
}

impl Drop for PeerConnection {
    fn drop(&mut self) {
        if let Ok(sender) = self.commands.get_mut() {
            let _ = sender.send(WriterCmd::Shutdown);
        }
    }
}

fn persist_pairing(
    config: &ConnectionConfig,
    key: &PairKey,
    peer: &PeerSummary,
    create: bool,
) -> Result<()> {
    let Some(store) = &config.store else {
        return Ok(());
    };
    let mut guard = store
        .lock()
        .map_err(|_| PeerError::Other("pairing store lock poisoned".into()))?;
    let now = now_unix();
    let previous = guard.get(key).cloned();
    if !create && previous.is_none() {
        return Err(PeerError::PairRejected);
    }
    let mut record = PairingRecord {
        key: key.clone(),
        peer_id: peer.peer_id.clone(),
        name: peer.name.clone(),
        os: peer.os.clone(),
        paired_at_unix: previous
            .as_ref()
            .map(|r| r.paired_at_unix)
            .unwrap_or(now),
        last_seen_unix: now,
        auto_receive: previous.as_ref().is_some_and(|r| r.auto_receive),
        last_addrs: previous.as_ref().map(|r| r.last_addrs.clone()).unwrap_or_default(),
    };
    if let Some(addr) = config.remote_addr {
        let value = addr.to_string();
        record.last_addrs.retain(|existing| existing != &value);
        record.last_addrs.insert(0, value);
        record.last_addrs.truncate(crate::store::MAX_REMEMBERED_ADDRS);
    }
    guard.upsert(record);
    if let Err(error) = guard.save() {
        if create {
            if let Some(previous) = previous {
                guard.upsert(previous);
            } else {
                guard.remove(key);
            }
            return Err(error);
        }
        // The pairing was already verified. Writing its latest address and
        // timestamp must not prevent reconnecting (for example, on a full disk).
        tracing::warn!(%error, "could not save updated peer pairing metadata");
    }
    Ok(())
}

fn write_frame(
    writer: &mut Box<dyn FrameChannel>,
    sender: &mut SessionSender,
    frame: &ControlFrame,
) -> Result<()> {
    let wire = sender.seal(frame)?;
    writer.write_frame(&wire)
}

fn read_control_frame(
    reader: &mut dyn FrameChannel,
    receiver: &mut SessionReceiver,
) -> Result<ControlFrame> {
    let wire = reader.read_frame(MAX_FRAME_LEN)?;
    receiver.open(&wire)
}

// PING carries an opaque value echoed by existing peers. The upper word
// distinguishes the listener-port announcement from ordinary pings.
const LISTENER_PORTS_PING: u64 = (u32::from_be_bytes(*b"OMTP") as u64) << 32;

#[allow(clippy::too_many_arguments)]
fn reader_loop(
    mut reader: Box<dyn FrameChannel>,
    mut receiver: SessionReceiver,
    commands: Sender<WriterCmd>,
    handler: Arc<dyn PeerHandler>,
    peer: Arc<PeerSummary>,
    receive_dir: PathBuf,
    mut create_sink: impl FnMut(&Path, &[u8; 16]) -> Result<IncomingSink>,
    auth_deadline: i64,
    closed: Arc<AtomicBool>,
) -> Result<()> {
    let mut incoming: Option<(IncomingTransfer, IncomingSink)> = None;
    let mut cancelled_incoming = None;
    let mut last_activity = Instant::now();
    let mut last_file_progress = last_activity;
    loop {
        // A local disconnect/unpair/revoke ends the reader even if the peer
        // never sends CLOSE (the socket shutdown wakes the pending read).
        if closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if last_activity.elapsed() > Duration::from_secs(90) {
            let _ = commands.send(WriterCmd::Frame(ControlFrame::Close(
                CloseReason::UserClose,
            )));
            return Err(PeerError::Other("idle timeout".into()));
        }
        if now_unix() > auth_deadline {
            let _ = commands.send(WriterCmd::Frame(ControlFrame::Close(
                CloseReason::AuthExpired,
            )));
            return Err(PeerError::Other("certificate expired".into()));
        }
        let wire = match reader.read_frame(MAX_FRAME_LEN) {
            Ok(wire) => wire,
            // A read timeout is a tick: it lets the idle and authorization
            // deadlines run even when the peer is silent.
            Err(PeerError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let frame = receiver.open(&wire)?;
        match frame {
            ControlFrame::Ping(ts) => {
                let _ = commands.send(WriterCmd::Frame(ControlFrame::Pong(ts)));
                if ts & 0xffff_ffff_0000_0000 == LISTENER_PORTS_PING {
                    handler.on_listener_ports(&peer, (ts >> 16) as u16, ts as u16);
                }
            }
            ControlFrame::Pong(_) => {}
            ControlFrame::PairStatus(_) => {
                return Err(PeerError::Protocol("duplicate PAIR_STATUS after ready"));
            }
            ControlFrame::Text {
                msg_id,
                sent_at_ms,
                text,
            } => {
                handler.on_text(&peer, msg_id, sent_at_ms, &text);
                let _ = commands.send(WriterCmd::Frame(ControlFrame::TextAck(msg_id)));
            }
            ControlFrame::TextAck(msg_id) => handler.on_text_delivered(msg_id),
            ControlFrame::FileOffer(offer) => {
                // The sender serializes offers and chunks on one TCP stream.
                // A new offer is also the end of any previous cancelled file.
                cancelled_incoming = None;
                if incoming.is_some() {
                    let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(FileAccept {
                        transfer_id: offer.transfer_id,
                        accepted: false,
                        reject_reason: REJECT_BUSY,
                        initial_granted_limit: 0,
                        resume_offset: 0,
                    })));
                    continue;
                }
                if validate_filename(&offer.filename).is_err() {
                    let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(FileAccept {
                        transfer_id: offer.transfer_id,
                        accepted: false,
                        reject_reason: REJECT_USER_REJECTED,
                        initial_granted_limit: 0,
                        resume_offset: 0,
                    })));
                    continue;
                }
                if !handler.confirm_file(&peer, &offer) {
                    let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(FileAccept {
                        transfer_id: offer.transfer_id,
                        accepted: false,
                        reject_reason: REJECT_USER_REJECTED,
                        initial_granted_limit: 0,
                        resume_offset: 0,
                    })));
                    continue;
                }
                let transfer = match IncomingTransfer::new(offer.clone()) {
                    Ok(transfer) => transfer,
                    Err(e) => {
                        let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(
                            FileAccept {
                                transfer_id: offer.transfer_id,
                                accepted: false,
                                reject_reason: REJECT_USER_REJECTED,
                                initial_granted_limit: 0,
                                resume_offset: 0,
                            },
                        )));
                        return Err(e);
                    }
                };
                let sink = match create_sink(&receive_dir, &offer.transfer_id) {
                    Ok(sink) => sink,
                    Err(_) => {
                        let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(
                            FileAccept {
                                transfer_id: offer.transfer_id,
                                accepted: false,
                                reject_reason: REJECT_DISK_FULL,
                                initial_granted_limit: 0,
                                resume_offset: 0,
                            },
                        )));
                        continue;
                    }
                };
                let _ = commands.send(WriterCmd::Frame(ControlFrame::FileAccept(FileAccept {
                    transfer_id: offer.transfer_id,
                    accepted: true,
                    reject_reason: 0,
                    initial_granted_limit: transfer.granted_limit(),
                    resume_offset: 0,
                })));
                incoming = Some((transfer, sink));
                handler.on_file_progress(&peer, offer.transfer_id, &offer.filename, 0, offer.total_bytes);
                last_file_progress = Instant::now();
            }
            ControlFrame::FileChunk(FileChunk {
                transfer_id,
                offset,
                data,
            }) => {
                if cancelled_incoming == Some(transfer_id) {
                    continue;
                }
                let Some((transfer, sink)) = incoming.as_mut() else {
                    return Err(PeerError::Protocol("file chunk without an accepted offer"));
                };
                if transfer.offer.transfer_id != transfer_id {
                    return Err(PeerError::Protocol("file chunk for an unknown transfer"));
                }
                let advanced = transfer.push_chunk(offset, &data)?;
                if let Err(e) = sink.write(&data) {
                    let message = e.to_string();
                    let _ = commands.send(WriterCmd::Frame(ControlFrame::FileCancel {
                        transfer_id,
                        reason: CancelReason::DiskFull,
                        text: message.clone(),
                    }));
                    handler.on_file_received(
                        &peer,
                        transfer_id,
                        &transfer.offer.filename,
                        None,
                        Some(&message),
                    );
                    cancelled_incoming = Some(transfer_id);
                    incoming = None;
                    continue;
                }
                if last_file_progress.elapsed() >= Duration::from_millis(100) {
                    handler.on_file_progress(
                        &peer, transfer_id, &transfer.offer.filename,
                        transfer.expected_offset(), transfer.total(),
                    );
                    last_file_progress = Instant::now();
                }
                if advanced > 0 {
                    let _ = commands.send(WriterCmd::Frame(ControlFrame::FileWindow(FileWindow {
                        transfer_id,
                        acked_offset: transfer.expected_offset(),
                        granted_limit: transfer.granted_limit(),
                    })));
                }
            }
            ControlFrame::FileFinish(FileFinish {
                transfer_id,
                sha256,
                total_bytes,
            }) => {
                if cancelled_incoming == Some(transfer_id) {
                    cancelled_incoming = None;
                    continue;
                }
                let Some((transfer, _sink)) = incoming.as_ref() else {
                    return Err(PeerError::Protocol("file finish without an accepted offer"));
                };
                if transfer.offer.transfer_id != transfer_id {
                    return Err(PeerError::Protocol("file finish for an unknown transfer"));
                }
                let (transfer, sink) = incoming.take().expect("checked above");
                match transfer.finish(total_bytes, &sha256) {
                    Ok(()) => match sink.publish_with_handle(&receive_dir, &transfer.offer.filename) {
                        Ok((path, file)) => {
                            let _ = commands.send(WriterCmd::Frame(ControlFrame::FileComplete(
                                FileComplete {
                                    transfer_id,
                                    ok: true,
                                    error: String::new(),
                                },
                            )));
                            handler.on_file_received(
                                &peer, transfer_id, &transfer.offer.filename,
                                Some(ReceivedFile { path: &path, file, sha256, total_bytes }), None,
                            );
                        }
                        Err(e) => {
                            let message = e.to_string();
                            let _ = commands.send(WriterCmd::Frame(ControlFrame::FileComplete(
                                FileComplete {
                                    transfer_id,
                                    ok: false,
                                    error: message.clone(),
                                },
                            )));
                            handler.on_file_received(
                                &peer, transfer_id, &transfer.offer.filename, None, Some(&message),
                            );
                        }
                    },
                    Err(e) => {
                        let message = e.to_string();
                        let _ = commands.send(WriterCmd::Frame(ControlFrame::FileComplete(
                            FileComplete {
                                transfer_id,
                                ok: false,
                                error: message.clone(),
                            },
                        )));
                        handler.on_file_received(
                            &peer, transfer_id, &transfer.offer.filename, None, Some(&message),
                        );
                    }
                }
            }
            ControlFrame::FileWindow(window) => {
                let _ = commands.send(WriterCmd::Window(window));
            }
            ControlFrame::FileAccept(accept) => {
                let _ = commands.send(WriterCmd::Accept(accept));
            }
            ControlFrame::FileComplete(complete) => {
                let _ = commands.send(WriterCmd::Complete(complete));
            }
            ControlFrame::FileCancel {
                transfer_id,
                reason,
                text,
            } => {
                let matching = incoming
                    .as_ref()
                    .is_some_and(|(transfer, _)| transfer.offer.transfer_id == transfer_id);
                if matching {
                    let filename = incoming
                        .as_ref()
                        .map(|(transfer, _)| transfer.offer.filename.clone())
                        .unwrap_or_default();
                    incoming = None;
                    handler.on_file_received(
                        &peer,
                        transfer_id,
                        &filename,
                        None,
                        Some(&format!("peer cancelled: {text}")),
                    );
                }
                let _ = commands.send(WriterCmd::Cancel {
                    transfer_id,
                    reason,
                    text,
                });
            }
            ControlFrame::CertRefresh(bytes) => handler.on_cert_refresh(&bytes),
            ControlFrame::Close(CloseReason::AuthExpired) => {
                return Err(PeerError::Other("certificate expired".into()));
            }
            ControlFrame::Close(_) => return Ok(()),
        }
        // An application callback may have waited for user confirmation.
        // Time spent processing an authenticated frame is not idle time.
        last_activity = Instant::now();
    }
}

fn writer_loop(
    mut writer: Box<dyn FrameChannel>,
    mut sender: SessionSender,
    commands: Receiver<WriterCmd>,
    handler: Arc<dyn PeerHandler>,
    auth_deadline: i64,
    keepalive_interval: Duration,
) -> Result<()> {
    let mut outgoing: Option<Outgoing> = None;
    let mut pending: VecDeque<(PathBuf, String)> = VecDeque::new();
    let mut next_keepalive = Instant::now() + keepalive_interval;
    let mut last_file_progress = Instant::now();
    loop {
        // Send as much of the current file as the credit window allows.
        if let Some(state) = outgoing.as_mut() {
            if !state.sent_finish && !state.waiting_accept {
                let mut read_failure: Option<([u8; 16], String)> = None;
                loop {
                    let Some(len) = state.flow.next_chunk_len() else {
                        break;
                    };
                    let mut data = vec![0u8; len];
                    if let Err(e) = read_exact_file(&mut state.file, &mut data) {
                        read_failure = Some((state.transfer_id, e.to_string()));
                        break;
                    }
                    state.digest.update(&data);
                    write_frame(
                        &mut writer,
                        &mut sender,
                        &ControlFrame::FileChunk(FileChunk {
                            transfer_id: state.transfer_id,
                            offset: state.flow.sent(),
                            data,
                        }),
                    )?;
                    state.flow.advance(len)?;
                    if last_file_progress.elapsed() >= Duration::from_millis(100) {
                        handler.on_file_sending(state.transfer_id, &state.filename, state.flow.sent(), state.total);
                        last_file_progress = Instant::now();
                    }
                    if state.flow.is_sent_out() {
                        let digest: [u8; 32] = state.digest.clone().finalize().into();
                        write_frame(
                            &mut writer,
                            &mut sender,
                            &ControlFrame::FileFinish(FileFinish {
                                transfer_id: state.transfer_id,
                                sha256: digest,
                                total_bytes: state.total,
                            }),
                        )?;
                        state.sent_finish = true;
                        break;
                    }
                }
                if let Some((transfer_id, message)) = read_failure {
                    let _ = write_frame(
                        &mut writer,
                        &mut sender,
                        &ControlFrame::FileCancel {
                            transfer_id,
                            reason: CancelReason::LocalError,
                            text: message.clone(),
                        },
                    );
                    handler.on_file_sent(transfer_id, &state.filename, Some(&message));
                    outgoing = None;
                }
            }
        }

        if outgoing.is_none() {
            if let Some((path, mime)) = pending.pop_front() {
                match start_file(&path, &mime) {
                    Ok(state) => {
                        let offer = ControlFrame::FileOffer(FileOffer {
                            transfer_id: state.transfer_id,
                            total_bytes: state.total,
                            chunk_size: CHUNK_SIZE,
                            filename: file_basename(&path),
                            mime: mime.clone(),
                        });
                        handler.on_file_sending(state.transfer_id, &state.filename, 0, state.total);
                        last_file_progress = Instant::now();
                        write_frame(&mut writer, &mut sender, &offer)?;
                        outgoing = Some(state);
                    }
                    Err(e) => {
                        handler.on_file_sent([0u8; 16], &file_basename(&path), Some(&e.to_string()));
                    }
                }
            }
        }

        if now_unix() > auth_deadline {
            let _ = write_frame(
                &mut writer,
                &mut sender,
                &ControlFrame::Close(CloseReason::AuthExpired),
            );
            return Ok(());
        }
        let now = Instant::now();
        if now >= next_keepalive {
            // Existing peers also answer PING, keeping quiet foreground
            // sessions alive without requiring a file or chat message.
            write_frame(&mut writer, &mut sender, &ControlFrame::Ping(0))?;
            next_keepalive = now + keepalive_interval;
        }
        let timeout = next_keepalive.saturating_duration_since(now).min(Duration::from_secs(1));
        let command = match commands.recv_timeout(timeout) {
            Ok(command) => command,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match command {
            WriterCmd::Shutdown => return Ok(()),
            WriterCmd::Frame(frame) => {
                write_frame(&mut writer, &mut sender, &frame)?;
                if matches!(frame, ControlFrame::Close(_)) {
                    return Ok(());
                }
            }
            WriterCmd::Text {
                msg_id,
                sent_at_ms,
                text,
            } => {
                write_frame(
                    &mut writer,
                    &mut sender,
                    &ControlFrame::Text {
                        msg_id,
                        sent_at_ms,
                        text,
                    },
                )?;
            }
            WriterCmd::StartFile { path, mime } => pending.push_back((path, mime)),
            WriterCmd::Accept(accept) => {
                let Some(state) = outgoing.as_mut() else {
                    continue;
                };
                if state.transfer_id != accept.transfer_id || !state.waiting_accept {
                    continue;
                }
                if !accept.accepted {
                    handler.on_file_sent(
                        state.transfer_id,
                        &state.filename,
                        Some(reject_reason(accept.reject_reason)),
                    );
                    outgoing = None;
                    continue;
                }
                state.waiting_accept = false;
                if let Err(e) = state.flow.accept(accept.initial_granted_limit, accept.resume_offset)
                {
                    handler.on_file_sent(state.transfer_id, &state.filename, Some(&e.to_string()));
                    outgoing = None;
                    continue;
                }
                if state.total == 0 && !state.sent_finish {
                    // No chunks will ever arrive for an empty file; the
                    // receiver still needs the empty digest to publish it.
                    let digest: [u8; 32] = Sha256::new().finalize().into();
                    write_frame(
                        &mut writer,
                        &mut sender,
                        &ControlFrame::FileFinish(FileFinish {
                            transfer_id: state.transfer_id,
                            sha256: digest,
                            total_bytes: 0,
                        }),
                    )?;
                    state.sent_finish = true;
                }
            }
            WriterCmd::Window(window) => {
                let Some(state) = outgoing.as_mut() else {
                    continue;
                };
                if state.transfer_id == window.transfer_id {
                    // A regressing window is ignored by `SenderFlow`.
                    let _ = state.flow.on_window(&window);
                }
            }
            WriterCmd::Complete(complete) => {
                let Some(state) = outgoing.as_ref() else {
                    continue;
                };
                if state.transfer_id != complete.transfer_id || !state.sent_finish {
                    continue;
                }
                let error = if complete.ok {
                    None
                } else if complete.error.is_empty() {
                    Some("receiver reported a failure")
                } else {
                    Some(complete.error.as_str())
                };
                handler.on_file_sent(complete.transfer_id, &state.filename, error);
                outgoing = None;
            }
            WriterCmd::Cancel {
                transfer_id,
                reason,
                text,
            } => {
                if let Some(state) = outgoing.as_ref() {
                    if state.transfer_id == transfer_id {
                        let message = format!("peer cancelled ({reason:?}): {text}");
                        handler.on_file_sent(transfer_id, &state.filename, Some(&message));
                        outgoing = None;
                    }
                }
            }
        }
    }
}

fn read_exact_file(file: &mut std::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    file.read_exact(buffer)?;
    Ok(buffer.len())
}

fn start_file(path: &Path, _mime: &str) -> Result<Outgoing> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(PeerError::Other("only regular files can be sent".into()));
    }
    let total = metadata.len();
    let filename = file_basename(path);
    validate_filename(&filename)?;
    let file = std::fs::File::open(path)?;
    let offer = FileOffer {
        transfer_id: [0u8; 16],
        total_bytes: total,
        chunk_size: CHUNK_SIZE,
        filename: filename.clone(),
        mime: String::new(),
    };
    let flow = SenderFlow::new(&offer)?;
    Ok(Outgoing {
        transfer_id: random_bytes::<16>()?,
        flow,
        file,
        total,
        digest: Sha256::new(),
        sent_finish: false,
        waiting_accept: true,
        filename,
    })
}

fn file_basename(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::sign_cert;
    use crate::handshake::{
        initiate, local_certificate, local_key_gate, respond, LocalAuth, TrustConfig,
        LOCAL_SERVER_ID, LOCAL_USER_ID,
    };
    use crate::identity::PeerIdentity;
    use crate::net::{DirectTcpListener, DirectTcpTransport};
    use ed25519_dalek::SigningKey;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};

    const NOW: i64 = 1_700_000_000;

    #[derive(Debug)]
    enum Ev {
        Text(String),
        ListenerPorts(u16, u16),
        Delivered,
        Received {
            path: Option<PathBuf>,
            error: Option<String>,
        },
        Sent(Option<String>),
        Closed(Option<String>),
    }

    struct TestHandler {
        confirm_pair: AtomicBool,
        confirm_file: AtomicBool,
        pair_prompts: AtomicUsize,
        tx: Mutex<Option<mpsc::Sender<Ev>>>,
    }

    impl TestHandler {
        fn new(confirm: bool) -> (Arc<Self>, mpsc::Receiver<Ev>) {
            Self::new_split(confirm, confirm)
        }

        fn new_split(confirm_pair: bool, confirm_file: bool) -> (Arc<Self>, mpsc::Receiver<Ev>) {
            let (tx, rx) = mpsc::channel();
            (
                Arc::new(Self {
                    confirm_pair: AtomicBool::new(confirm_pair),
                    confirm_file: AtomicBool::new(confirm_file),
                    pair_prompts: AtomicUsize::new(0),
                    tx: Mutex::new(Some(tx)),
                }),
                rx,
            )
        }

        fn send(&self, ev: Ev) {
            if let Some(tx) = self.tx.lock().unwrap().as_ref() {
                let _ = tx.send(ev);
            }
        }
    }

    impl PeerHandler for TestHandler {
        fn confirm_pair(&self, prompt: &PairPrompt) -> bool {
            assert_eq!(prompt.peer.fingerprint.len(), 64, "32-byte hex fingerprint");
            assert_eq!(prompt.local_fingerprint.len(), 64);
            self.pair_prompts.fetch_add(1, AtomicOrdering::SeqCst);
            self.confirm_pair.load(AtomicOrdering::SeqCst)
        }

        fn confirm_file(&self, _peer: &PeerSummary, _offer: &FileOffer) -> bool {
            self.confirm_file.load(AtomicOrdering::SeqCst)
        }

        fn on_text(&self, _peer: &PeerSummary, _msg_id: [u8; 16], _ts: i64, text: &str) {
            self.send(Ev::Text(text.to_string()));
        }

        fn on_text_delivered(&self, _msg_id: [u8; 16]) {
            self.send(Ev::Delivered);
        }

        fn on_listener_ports(&self, _peer: &PeerSummary, v4: u16, v6: u16) {
            self.send(Ev::ListenerPorts(v4, v6));
        }

        fn on_file_received(
            &self,
            _peer: &PeerSummary,
            _transfer_id: [u8; 16],
            _filename: &str,
            saved: Option<ReceivedFile<'_>>,
            error: Option<&str>,
        ) {
            self.send(Ev::Received {
                path: saved.map(|saved| saved.path.to_path_buf()),
                error: error.map(str::to_string),
            });
        }

        fn on_file_sent(&self, _transfer_id: [u8; 16], _filename: &str, error: Option<&str>) {
            self.send(Ev::Sent(error.map(str::to_string)));
        }

        fn on_closed(&self, error: Option<String>) {
            self.send(Ev::Closed(error));
        }
    }

    fn local_auth(seed: u8, user: &str) -> (LocalAuth, TrustConfig) {
        let deployment = SigningKey::from_bytes(&[9u8; 32]);
        let kid = [3u8; 8];
        let server_id = [7u8; 16];
        let identity = PeerIdentity::from_seed([seed; 32]);
        // Live clock: the engine now enforces the certificate deadline on
        // every read/write tick, so a fixture anchored to a fixed past time
        // would close immediately.
        let now = now_unix();
        let cert = sign_cert(
            &deployment,
            kid,
            server_id,
            user,
            identity.public_key(),
            5,
            now - 10,
            now + 3_600,
        )
        .unwrap();
        let local = LocalAuth {
            identity,
            cert,
            name: format!("device-{seed}"),
            os: "linux".into(),
        };
        let trust = TrustConfig {
            local_only: false,
            trusted_keys: vec![(kid, deployment.verifying_key().to_bytes())],
            server_id,
            user_id: user.to_string(),
            min_auth_ver: 5,
            now_unix: now,
        };
        (local, trust)
    }

    fn local_fingerprint(auth: &LocalAuth) -> String {
        fingerprint_full(&fingerprint_for(&auth.identity.public_key()))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("omt-peer-engine-{tag}-{nanos}"))
    }

    fn store_with_peer(path: &Path, auth: &LocalAuth, peer_seed: u8) -> Arc<Mutex<PairingStore>> {
        // A file inside the temp dir, not the temp dir itself: reconnects now
        // save the store, and `restrict_dir` must not chmod the shared /tmp.
        let mut store = PairingStore::load(path.join("pairings.json")).unwrap();
        let peer_pubkey = PeerIdentity::from_seed([peer_seed; 32]).public_key();
        let key = PairKey::new(
            "default",
            &auth.cert.server_id,
            &auth.cert.user_id,
            &peer_pubkey,
        );
        store.upsert(PairingRecord {
            key,
            peer_id: peer_id_for(&peer_pubkey),
            name: "known".into(),
            os: "linux".into(),
            paired_at_unix: NOW,
            last_seen_unix: NOW,
            last_addrs: Vec::new(),
            auto_receive: false,
        });
        Arc::new(Mutex::new(store))
    }

    const KEY: [u8; 32] = [42u8; 32];

    struct ServerFixture {
        auth: LocalAuth,
        trust: TrustConfig,
        listener: DirectTcpListener,
        addr: SocketAddr,
    }

    fn server_fixture() -> ServerFixture {
        let listener = DirectTcpListener::bind(None).unwrap();
        let addr = SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            listener.port_v4().expect("IPv4 listener"),
        ));
        let (auth, trust) = local_auth(2, "user-1");
        ServerFixture {
            auth,
            trust,
            listener,
            addr,
        }
    }

    fn spawn_server(
        fx: ServerFixture,
        config: ConnectionConfig,
    ) -> std::thread::JoinHandle<Result<PeerConnection>> {
        let ServerFixture {
            auth,
            trust,
            listener,
            ..
        } = fx;
        let fp = local_fingerprint(&auth);
        std::thread::spawn(move || {
            let mut transport = listener.accept_v4()?;
            let established = respond(&mut transport, &auth, &trust, &[KEY])?;
            let reader = transport.try_clone()?;
            PeerConnection::start(Box::new(reader), Box::new(transport), established, config, fp)
        })
    }

    fn connect_client(
        addr: SocketAddr,
        auth: &LocalAuth,
        trust: &TrustConfig,
        config: ConnectionConfig,
    ) -> Result<PeerConnection> {
        let mut transport = DirectTcpTransport::connect(addr, Duration::from_secs(3))?;
        let established = initiate(&mut transport, auth, trust, &[KEY], None)?;
        let reader = transport.try_clone()?;
        PeerConnection::start(
            Box::new(reader),
            Box::new(transport),
            established,
            config,
            local_fingerprint(auth),
        )
    }

    fn config(
        handler: Arc<TestHandler>,
        receive_dir: PathBuf,
        store: Option<Arc<Mutex<PairingStore>>>,
    ) -> ConnectionConfig {
        ConnectionConfig {
            profile_id: "default".into(),
            receive_dir,
            store,
            handler,
            remote_addr: None,
        }
    }

    fn recv(ev: &mpsc::Receiver<Ev>) -> Ev {
        ev.recv_timeout(Duration::from_secs(15)).expect("event timeout")
    }

    #[test]
    fn text_flows_both_ways_with_delivery_acks() {
        let fx = server_fixture();
        let addr = fx.addr;
        let (server_handler, server_ev) = TestHandler::new(true);
        let (client_handler, client_ev) = TestHandler::new(true);
        let server_thread = spawn_server(fx, config(server_handler.clone(), temp_dir("text-server"), None));
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(client_handler.clone(), temp_dir("text-client"), None),
        )
        .unwrap();
        let server = server_thread.join().unwrap().unwrap();
        assert!(client.paired_now());
        assert!(server.paired_now());
        assert_eq!(client.handshake_id(), server.handshake_id());
        client.advertise_listener_ports(Some(7411), Some(7412));
        assert!(matches!(recv(&server_ev), Ev::ListenerPorts(7411, 7412)));

        client.send_text("hello from the client").unwrap();
        match recv(&server_ev) {
            Ev::Text(text) => assert_eq!(text, "hello from the client"),
            other => panic!("unexpected event: {other:?}"),
        }
        match recv(&client_ev) {
            Ev::Delivered => {}
            other => panic!("unexpected event: {other:?}"),
        }

        server.send_text("reply from the server").unwrap();
        match recv(&client_ev) {
            Ev::Text(text) => assert_eq!(text, "reply from the server"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn idle_writer_sends_a_keepalive_over_tcp() {
        let fx = server_fixture();
        let client = DirectTcpTransport::connect(fx.addr, Duration::from_secs(3)).unwrap();
        let mut server = fx.listener.accept_v4().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let (sender, _) = crate::session::SessionCrypto::new(&[1; 32], &[2; 32], true).split();
        let (_, mut receiver) = crate::session::SessionCrypto::new(&[1; 32], &[2; 32], false).split();
        let (handler, _) = TestHandler::new(true);
        let (commands, pending) = mpsc::channel();
        let writer = std::thread::spawn(move || writer_loop(
            Box::new(client), sender, pending, handler, now_unix() + 30, Duration::from_millis(10),
        ));
        assert!(matches!(read_control_frame(&mut server, &mut receiver).unwrap(), ControlFrame::Ping(0)));
        commands.send(WriterCmd::Shutdown).unwrap();
        writer.join().unwrap().unwrap();
    }

    #[test]
    fn dropping_connection_closes_both_tcp_halves() {
        let fx = server_fixture();
        let addr = fx.addr;
        let (server_handler, events) = TestHandler::new(true);
        let (client_handler, _) = TestHandler::new(true);
        let server_thread = spawn_server(fx, config(server_handler, temp_dir("close-rx"), None));
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr, &client_auth, &client_trust,
            config(client_handler, temp_dir("close-tx"), None),
        ).unwrap();
        let _server = server_thread.join().unwrap().unwrap();
        drop(client);
        assert!(matches!(events.recv_timeout(Duration::from_secs(3)).unwrap(), Ev::Closed(_)));
    }

    #[test]
    fn file_transfer_streams_and_publishes_without_overwrite() {
        let fx = server_fixture();
        let addr = fx.addr;
        let receive_dir = temp_dir("file-server");
        std::fs::create_dir_all(&receive_dir).unwrap();
        // Pre-existing file of the same name must be preserved.
        std::fs::write(receive_dir.join("payload.bin"), b"old").unwrap();
        let (server_handler, server_ev) = TestHandler::new(true);
        let (client_handler, _client_ev) = TestHandler::new(true);
        let server_thread = spawn_server(
            fx,
            config(server_handler.clone(), receive_dir.clone(), None),
        );
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(client_handler.clone(), temp_dir("file-client"), None),
        )
        .unwrap();
        let _server = server_thread.join().unwrap().unwrap();

        // 3 MiB of deterministic pseudo-random bytes.
        let source = temp_dir("file-src").join("payload.bin");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        let mut data = vec![0u8; 3 * 1024 * 1024 + 17];
        let mut state = 0x1234_5678u32;
        for byte in data.iter_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        std::fs::write(&source, &data).unwrap();
        client.send_file(&source, "application/octet-stream").unwrap();

        let saved = match recv(&server_ev) {
            Ev::Received { path, error } => {
                assert!(error.is_none(), "{error:?}");
                path.expect("published path")
            }
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(saved.file_name().unwrap(), "payload (1).bin");
        assert_eq!(std::fs::read(&saved).unwrap(), data);
        assert_eq!(std::fs::read(receive_dir.join("payload.bin")).unwrap(), b"old");
    }

    #[test]
    fn cancelled_receive_drains_queued_file_frames_on_the_same_tcp_connection() {
        let fx = server_fixture();
        let receive_dir = temp_dir("cancelled-file");
        let (handler, events) = TestHandler::new(true);
        let (remote, _) = local_auth(1, "user-1");
        let peer = Arc::new(PeerSummary {
            pubkey: remote.identity.public_key(),
            peer_id: peer_id_for(&remote.identity.public_key()),
            fingerprint: local_fingerprint(&remote),
            name: "sender".into(),
            os: "linux".into(),
            cert: remote.cert,
        });
        let (mut sender, _) = crate::session::SessionCrypto::new(&[1; 32], &[2; 32], true).split();
        let (_, receiver) = crate::session::SessionCrypto::new(&[1; 32], &[2; 32], false).split();
        let mut client = DirectTcpTransport::connect(fx.addr, Duration::from_secs(3)).unwrap();
        let server = fx.listener.accept_v4().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let (commands, replies) = mpsc::channel();
        let failed_id = [3; 16];
        let reader = std::thread::spawn(move || reader_loop(
            Box::new(server), receiver, commands, handler, peer, receive_dir,
            |dir, id| {
                let mut sink = IncomingSink::create(dir, id)?;
                if *id == failed_id {
                    sink.reopen_read_only()?;
                }
                Ok(sink)
            },
            now_unix() + 30,
            Arc::new(AtomicBool::new(false)),
        ));
        let mut send = |frame| client.write_frame(&sender.seal(&frame).unwrap()).unwrap();
        let data = vec![42; 600 * 1024];
        for (id, bytes) in [(failed_id, data.as_slice()), ([4; 16], b"next file")] {
            send(ControlFrame::FileOffer(FileOffer {
                transfer_id: id,
                total_bytes: bytes.len() as u64,
                chunk_size: CHUNK_SIZE,
                filename: "sample.bin".into(),
                mime: "application/octet-stream".into(),
            }));
            assert!(matches!(replies.recv_timeout(Duration::from_secs(3)).unwrap(),
                WriterCmd::Frame(ControlFrame::FileAccept(FileAccept { accepted: true, .. }))));
            for (i, chunk) in bytes.chunks(CHUNK_SIZE as usize).enumerate() {
                send(ControlFrame::FileChunk(FileChunk {
                    transfer_id: id,
                    offset: i as u64 * u64::from(CHUNK_SIZE),
                    data: chunk.to_vec(),
                }));
            }
            send(ControlFrame::FileFinish(FileFinish {
                transfer_id: id,
                sha256: Sha256::digest(bytes).into(),
                total_bytes: bytes.len() as u64,
            }));
            match recv(&events) {
                Ev::Received { path: None, error: Some(_) } if id == failed_id => {
                    assert!(matches!(replies.recv_timeout(Duration::from_secs(3)).unwrap(),
                        WriterCmd::Frame(ControlFrame::FileCancel { transfer_id, .. }) if transfer_id == id));
                }
                Ev::Received { path: Some(path), error: None } if id != failed_id => {
                    assert_eq!(std::fs::read(path).unwrap(), bytes);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        send(ControlFrame::Close(CloseReason::UserClose));
        reader.join().unwrap().unwrap();
    }

    #[test]
    fn zero_byte_file_is_published_with_the_empty_digest() {
        let fx = server_fixture();
        let addr = fx.addr;
        let receive_dir = temp_dir("empty-server");
        std::fs::create_dir_all(&receive_dir).unwrap();
        let (server_handler, server_ev) = TestHandler::new(true);
        let (client_handler, client_ev) = TestHandler::new(true);
        let server_thread = spawn_server(
            fx,
            config(server_handler.clone(), receive_dir.clone(), None),
        );
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(client_handler.clone(), temp_dir("empty-client"), None),
        )
        .unwrap();
        let _server = server_thread.join().unwrap().unwrap();

        let source = temp_dir("empty-src").join("empty.txt");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"").unwrap();
        client.send_file(&source, "text/plain").unwrap();

        let saved = match recv(&server_ev) {
            Ev::Received { path, error } => {
                assert!(error.is_none(), "{error:?}");
                path.expect("published path")
            }
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(std::fs::read(&saved).unwrap(), b"");
        // The sender must also learn the receiver's verdict.
        for _ in 0..10 {
            match recv(&client_ev) {
                Ev::Sent(error) => {
                    assert!(error.is_none(), "{error:?}");
                    break;
                }
                _ => continue,
            }
        }
    }

    #[test]
    fn rejected_file_is_reported_to_the_sender() {
        let fx = server_fixture();
        let addr = fx.addr;
        let (server_handler, _server_ev) = TestHandler::new_split(true, false);
        let (client_handler, client_ev) = TestHandler::new(true);
        let server_thread = spawn_server(fx, config(server_handler, temp_dir("rej-server"), None));
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(client_handler, temp_dir("rej-client"), None),
        )
        .unwrap();
        let _server = server_thread.join().unwrap().unwrap();

        let source = temp_dir("rej-src").join("nope.txt");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"data").unwrap();
        client.send_file(&source, "text/plain").unwrap();
        match recv(&client_ev) {
            Ev::Sent(Some(error)) => assert!(error.contains("declined"), "{error}"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn pair_rejection_fails_both_ends() {
        let fx = server_fixture();
        let addr = fx.addr;
        let (server_handler, _server_ev) = TestHandler::new(false);
        let (client_handler, _client_ev) = TestHandler::new(false);
        let server_thread = spawn_server(fx, config(server_handler, temp_dir("pr-server"), None));
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(client_handler, temp_dir("pr-client"), None),
        );
        assert!(matches!(client, Err(PeerError::PairRejected) | Err(PeerError::Io(_))));
        assert!(server_thread.join().unwrap().is_err());
    }

    #[test]
    fn existing_pairings_skip_the_prompt() {
        let fx = server_fixture();
        let addr = fx.addr;
        let server_store = store_with_peer(&temp_dir("pair-server"), &fx.auth, 1);
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client_store = store_with_peer(&temp_dir("pair-client"), &client_auth, 2);
        let (server_handler, _server_ev) = TestHandler::new(false);
        let (client_handler, _client_ev) = TestHandler::new(false);
        let server_thread = spawn_server(
            fx,
            config(server_handler.clone(), temp_dir("pair-server-rx"), Some(server_store)),
        );
        let client = connect_client(
            addr,
            &client_auth,
            &client_trust,
            config(
                client_handler.clone(),
                temp_dir("pair-client-rx"),
                Some(client_store),
            ),
        )
        .unwrap();
        let server = server_thread.join().unwrap().unwrap();
        assert!(!client.paired_now());
        assert!(!server.paired_now());
        assert_eq!(client_handler.pair_prompts.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(server_handler.pair_prompts.load(AtomicOrdering::SeqCst), 0);
    }

    #[test]
    fn existing_pairing_still_connects_when_metadata_cannot_be_saved() {
        let fx = server_fixture();
        let addr = fx.addr;
        let server_store = store_with_peer(&temp_dir("readonly-pair-server"), &fx.auth, 1);
        let (client_auth, client_trust) = local_auth(1, "user-1");
        let client_store = store_with_peer(&temp_dir("readonly-pair-client"), &client_auth, 2);
        // A directory at the destination makes the save deterministically
        // fail even when the tests run as root.
        std::fs::create_dir_all(server_store.lock().unwrap().path()).unwrap();
        assert!(server_store.lock().unwrap().save().is_err());
        let (server_handler, server_events) = TestHandler::new(false);
        let (client_handler, _) = TestHandler::new(false);
        let server_thread = spawn_server(
            fx,
            config(server_handler, temp_dir("readonly-pair-rx"), Some(server_store)),
        );
        let client = connect_client(
            addr, &client_auth, &client_trust,
            config(client_handler, temp_dir("readonly-pair-tx"), Some(client_store)),
        ).unwrap();
        let _server = server_thread.join().unwrap().unwrap();
        client.send_text("still connected").unwrap();
        assert!(matches!(recv(&server_events), Ev::Text(text) if text == "still connected"));
    }

    fn local_only_auth(seed: u8) -> LocalAuth {
        let now = now_unix();
        let identity = PeerIdentity::from_seed([seed; 32]);
        LocalAuth {
            cert: local_certificate(&identity, now).unwrap(),
            identity,
            name: format!("local-{seed}"),
            os: "linux".into(),
        }
    }

    fn local_only_trust() -> TrustConfig {
        TrustConfig {
            local_only: true,
            trusted_keys: Vec::new(),
            server_id: LOCAL_SERVER_ID,
            user_id: LOCAL_USER_ID.into(),
            min_auth_ver: 1,
            now_unix: now_unix(),
        }
    }

    fn spawn_local_only_server(
        listener: DirectTcpListener,
        auth: LocalAuth,
        trust: TrustConfig,
        config: ConnectionConfig,
    ) -> std::thread::JoinHandle<Result<PeerConnection>> {
        let fp = local_fingerprint(&auth);
        let gate = local_key_gate(&auth.identity.public_key());
        std::thread::spawn(move || {
            let mut transport = listener.accept_v4()?;
            let established = respond(&mut transport, &auth, &trust, &[gate])?;
            let reader = transport.try_clone()?;
            PeerConnection::start(Box::new(reader), Box::new(transport), established, config, fp)
        })
    }

    fn connect_local_only_client(
        addr: SocketAddr,
        auth: &LocalAuth,
        trust: &TrustConfig,
        peer_pubkey: &[u8; 32],
        config: ConnectionConfig,
    ) -> Result<PeerConnection> {
        let mut transport = DirectTcpTransport::connect(addr, Duration::from_secs(3))?;
        let gate = local_key_gate(peer_pubkey);
        let established = initiate(&mut transport, auth, trust, &[gate], Some(peer_pubkey))?;
        let reader = transport.try_clone()?;
        PeerConnection::start(
            Box::new(reader),
            Box::new(transport),
            established,
            config,
            local_fingerprint(auth),
        )
    }

    #[test]
    fn local_only_tcp_pairing_confirms_both_ends_and_transfers_a_file() {
        let listener = DirectTcpListener::bind(None).unwrap();
        let addr = SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            listener.port_v4().expect("IPv4 listener"),
        ));
        let server_auth = local_only_auth(2);
        let client_auth = local_only_auth(1);
        let server_pubkey = server_auth.identity.public_key();
        let receive_dir = temp_dir("local-only-server");
        std::fs::create_dir_all(&receive_dir).unwrap();
        let (server_handler, server_ev) = TestHandler::new(true);
        let (client_handler, client_ev) = TestHandler::new(true);
        let server_thread = spawn_local_only_server(
            listener,
            server_auth,
            local_only_trust(),
            config(server_handler.clone(), receive_dir.clone(), None),
        );
        let client = connect_local_only_client(
            addr,
            &client_auth,
            &local_only_trust(),
            &server_pubkey,
            config(client_handler.clone(), temp_dir("local-only-client"), None),
        )
        .unwrap();
        let server = server_thread.join().unwrap().unwrap();
        assert!(client.paired_now());
        assert!(server.paired_now());
        assert_eq!(client.sas(), server.sas());
        assert_eq!(client.handshake_id(), server.handshake_id());
        assert_eq!(client_handler.pair_prompts.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(server_handler.pair_prompts.load(AtomicOrdering::SeqCst), 1);

        let mut data = vec![0u8; 600 * 1024 + 17];
        let mut state = 0x1357_2468u32;
        for byte in data.iter_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        let source = temp_dir("local-only-src").join("lan.bin");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, &data).unwrap();
        client.send_file(&source, "application/octet-stream").unwrap();

        let saved = match recv(&server_ev) {
            Ev::Received { path, error } => {
                assert!(error.is_none(), "{error:?}");
                path.expect("published path")
            }
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(saved.file_name().unwrap(), "lan.bin");
        assert_eq!(std::fs::read(&saved).unwrap(), data);
        match recv(&client_ev) {
            Ev::Sent(error) => assert!(error.is_none(), "{error:?}"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn local_only_pair_rejection_fails_both_ends() {
        let listener = DirectTcpListener::bind(None).unwrap();
        let addr = SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            listener.port_v4().expect("IPv4 listener"),
        ));
        let server_auth = local_only_auth(2);
        let client_auth = local_only_auth(1);
        let server_pubkey = server_auth.identity.public_key();
        let (server_handler, _server_ev) = TestHandler::new(false);
        let (client_handler, _client_ev) = TestHandler::new(false);
        let server_thread = spawn_local_only_server(
            listener,
            server_auth,
            local_only_trust(),
            config(server_handler.clone(), temp_dir("local-only-rej-server"), None),
        );
        let client = connect_local_only_client(
            addr,
            &client_auth,
            &local_only_trust(),
            &server_pubkey,
            config(client_handler.clone(), temp_dir("local-only-rej-client"), None),
        );
        assert!(matches!(
            client,
            Err(PeerError::PairRejected) | Err(PeerError::Io(_))
        ));
        assert!(server_thread.join().unwrap().is_err());
        assert_eq!(client_handler.pair_prompts.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(server_handler.pair_prompts.load(AtomicOrdering::SeqCst), 1);
    }
}

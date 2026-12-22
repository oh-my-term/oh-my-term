//! PTY holder — Unix domain socket server managing PTY sessions.
//!
//! Runs as a separate long-lived process (`omtc pty-holder`). Uses blocking I/O.

use crate::pty::{self, PtySession};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{Duration, Utc};
use omt_common::reconcile::ExitRecord;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
#[cfg(windows)]
use std::net::{TcpListener as Listener, TcpStream as Stream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, RwLock};

fn is_zero(v: &i32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

const RECENTLY_EXITED_MAX: usize = 100;
const RECENTLY_EXITED_TTL_MIN: i64 = 60;

/// Push an exit record into the recently-exited LRU. Drops entries older than
/// the TTL on each push, then caps at RECENTLY_EXITED_MAX (oldest-first eviction).
fn push_recently_exited(lru: &Arc<RwLock<VecDeque<ExitRecord>>>, sid: &str, exit_code: i32) {
    let now = Utc::now();
    let cutoff = now - Duration::minutes(RECENTLY_EXITED_TTL_MIN);
    let mut w = lru.write().unwrap();
    // Drop entries older than the TTL.
    while w.front().is_some_and(|e| e.exited_at < cutoff) {
        w.pop_front();
    }
    w.push_back(ExitRecord {
        id: sid.to_string(),
        exit_code,
        exited_at: now,
    });
    // Cap.
    while w.len() > RECENTLY_EXITED_MAX {
        w.pop_front();
    }
}

/// Message protocol between holder and transport (JSON newline-delimited).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HolderMessage {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub req_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cols: i32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rows: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionInfo>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_bytes: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recently_exited: Vec<ExitRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// issue #16 W3-02 `auth_challenge` only: the client's fresh random
    /// nonce (hex). The holder answers with `auth_proof` bound to it and
    /// only then expects the client's `auth` line — the token stays
    /// unrevealed until the peer has proved it holds it. Old holders close
    /// on this message type (new omtc + old holder fails closed); old
    /// clients never send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// issue #16 W3-02 `auth_proof` only: hex HMAC-SHA256(token,
    /// "omt-holder-v1" ‖ nonce) — see `holder_auth_proof`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    /// `list` request only: fill the expensive per-session display fields
    /// (cmdline/preview). The transport's claim/reconcile lists leave it
    /// unset so reconnects never pay the /proc + vt scan.
    #[serde(default, skip_serializing_if = "is_false")]
    pub detail: bool,
    /// gitea#8 R7-05: THIS output frame is the head of a read that a V2
    /// safe cut SPLIT — the suffix frame that follows owes the read's
    /// credit, so the receiver must NOT return one here (one read = one
    /// acquire = one eventual return; the double return inflated the
    /// credit pool and weakened backpressure). A whole-block Safe cut
    /// (empty suffix) leaves this false: its head frame IS the read's
    /// only frame and returns the credit as before.
    #[serde(default, skip_serializing_if = "is_false")]
    pub credit_deferred: bool,
    /// `create` / `set_name` only: browser-set display name (HOLDER 1.4.0+).
    /// Old holders ignore the field; old clients simply never send it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Batch 3b (#210 §5.1) output-flow control, sent on the connection's
    /// FIRST message (`auth` or a standalone `hello`). When set, the holder
    /// gates this connection's output on credits: one credit per read
    /// chunk, replenished by the client's `output_credit` messages, so a
    /// slow client back-pressures the PTY read loop instead of overflowing
    /// the (drop-on-full) output queue. Absent → legacy conn, ungated.
    #[serde(default, skip_serializing_if = "is_false")]
    pub credit_opt_in: bool,
    /// `output_credit` only: how many read-chunk credits to return.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub credits: i32,
    /// `create` only, echoed on the status verdicts that answer it: caller
    /// generation binding. The client matches its pending create receipt
    /// against the attempt so a LATE verdict for an older attempt can never
    /// commit a newer request's nonce (receipt donation). 0 = absent →
    /// legacy holders (ignore the unknown field) and legacy verdicts (the
    /// client resolves receipts unconditionally, as before this field).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub attempt: u64,
    /// `snapshot` only (gitea#8 M3): base64 of the proto-encoded
    /// SnapshotRequestV2 forwarded by the omtc relay. Present => the
    /// holder answers with a V2 transaction (`snapshot_v2` frame
    /// messages) instead of the legacy snapshot_result. Old holders
    /// ignore the unknown field; old omtc never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_v2_req: Option<String>,
    /// `snapshot` only, alongside snapshot_v2_req: base64 of the
    /// omtc/device pubkey fingerprint — the identity's source_id. The
    /// holder trusts its UDS peer (omtc verified viewer identity against
    /// the authenticated session before forwarding; wire-spec §2).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_id: String,
    /// `output_credit` only, omtc-INTERNAL (the holder never reads it):
    /// which holder-connection generation the credit was earned under.
    /// The transport's relay loop drops credits whose generation is not its
    /// own, so a reconnect (fresh per-(conn,session) pools) can never be
    /// inflated by stale returns still queued from the dead generation
    /// (gitea#8 M2, codex review F4). 0 = absent (pre-upgrade omtc) —
    /// holders and consumers treat it as any other unknown field.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub conn_gen: u64,
    /// `snapshot_result` only, last-page cache (feature train 2026-10):
    /// true when the bytes came from the DISK cache of a dead session
    /// rather than a live sample. Old relays ignore the field; the new
    /// relay marks the snapshot stream so the browser can label the view.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cached: bool,
    /// `snapshot_result` only, alongside `cached`: unix-seconds capture
    /// time for the browser's "page captured at" banner.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub captured_at_unix: u64,
    /// `kill` only: also purge the sid's last-page cache (user DELETE).
    /// The holder latches the purge BEFORE signaling so neither the
    /// periodic flush nor the wait thread's final capture can resurrect
    /// the file (design review F10).
    #[serde(default, skip_serializing_if = "is_false")]
    pub purge_last_page: bool,
    /// `snapshot_result` only (live sample, not the dead-sid cache — a
    /// frozen view is read-only and needs no input modes): the resident
    /// parser's terminal-mode end-state, sampled under the same commit as
    /// the bytes. The relay forwards it on the trailing confirmation so
    /// the receiver can VERIFY its post-replay buffer/mouse state instead
    /// of trusting the mode-prefix byte chain (issue #8: one lost link
    /// there left fullscreen TUIs in the normal buffer — touch drag
    /// became page scroll while PgUp/PgDn kept working).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<omt_common::message::SnapshotModesInfo>,
}

/// Information about a PTY session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub cmd: String,
    pub running: bool,
    pub pid: u32,
    /// Currently-running foreground command (best-effort; HOLDER 1.2.0+).
    /// Empty when an older holder replies — callers fall back to `cmd`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cmdline: String,
    /// Last few plain-text screen rows (HOLDER 1.2.0+), for local listings.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
    /// Slave tty path of the session's PTY (HOLDER 1.2.1+), e.g.
    /// `/dev/pts/7`. Lets `omtc attach` refuse attaching the terminal it is
    /// itself running in. Empty from older holders (guard degrades off) and
    /// on Windows (sessions live in a headless conhost).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tty: String,
    /// Browser-set display name (HOLDER 1.4.0+), committed via signed rename
    /// or carried on TYPE_CREATE. Empty from older holders and for sessions
    /// that were never named — callers fall back to `cmd`/`cmdline`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

/// Thread-safe connection to a transport.
///
/// Uses a bounded channel + dedicated writer thread so that sends never block
/// on slow TCP writes. This prevents output floods from starving status
/// broadcasts (the Windows TCP IPC backpressure bug).
/// Batch 3b (§5.1): output credits per gated connection, in read chunks
/// (32 KiB each). The PTY reader acquires one credit per connected client
/// before reading; the client replenishes as it consumes. This is what
/// turns a slow consumer into real backpressure instead of silent output
/// drops at the (bounded) send queue.
const OUTPUT_CREDIT_CHUNKS: i32 = 8;
/// A gated connection whose credits stay exhausted this long is treated as
/// dead: the PTY reader evicts it rather than stalling the session for
/// every other consumer (fail-fast, mirrors the §5.7 fragment principle —
/// starvation is a path failure, not a reason to discard).
const OUTPUT_CREDIT_STARVATION: std::time::Duration = std::time::Duration::from_secs(20);

/// Per-session wire-order staging (gitea#8 M2, codex review F10): sid →
/// bounded FIFO of outbound HolderMessages. Commits ENQUEUE here with a
/// short try_send; a dedicated sender thread per session broadcasts in
/// FIFO order — every capacity wait (the gated conns' starvation windows)
/// runs on that thread, outside every commit lock, while the per-session
/// frame order stays exactly the commit order (F1's total order).
type SessionOutboundMap = Arc<RwLock<HashMap<String, Arc<SessionOutbound>>>>;

/// One session's staging FIFO plus its terminal claim. `closed` is set —
/// under the SESSION COMMIT — by the wait thread just before it enqueues
/// the exited verdict: from that commit on, no producer may enqueue behind
/// the verdict (a snapshot/resize-confirm that already holds a clone of
/// this entry checks `closed` inside its own commit, so the check-then-
/// enqueue and the claim serialize on the commit order — codex r5 F15).
struct SessionOutbound {
    tx: std_mpsc::SyncSender<StagedMsg>,
    closed: AtomicBool,
}

/// One FIFO entry. `Broadcast` fans out to every connection (output frames,
/// terminal statuses); `To` preserves the holder's request/reply shape — a
/// snapshot_result is a UNICAST to the asking connection, and routing it
/// through broadcast would deliver one client's snapshot to every other
/// connection (a local `omtc attach` mid-handshake would swallow it as its
/// own; the relay would repaint a remote viewer — codex r3 F16).
#[derive(Debug)]
enum StagedMsg {
    Broadcast(HolderMessage),
    To(usize, HolderMessage),
    /// The session's exit verdict: broadcast like `Broadcast`, then SIGNAL
    /// the waiter that the FIFO has fully drained past the verdict (codex
    /// r6 F15-2 — the teardown may only remove the routing entry once
    /// nothing is left to overtake).
    Terminal(HolderMessage),
}

/// How long do_snapshot may keep retrying the staging enqueue (staging full
/// = the sender thread is blocked on slow conns). The contract's end-to-end
/// snapshot budget — after it the result is dropped loudly (the viewer's
/// refresh watchdog retries), matching the old full-queue drop, instead of
/// blocking the dispatch thread on capacity.
const SNAPSHOT_ENQUEUE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the exited verdict may wait for a staging slot before falling
/// back to a direct (order-degraded) broadcast (codex r3/r4 F15). Sized
/// above one full gated-send starvation window: a single stuck connection
/// dies within OUTPUT_CREDIT_STARVATION, the queue then drains, and the
/// verdict stages IN ORDER — the fallback only fires when EVERY connection
/// is simultaneously wedged past its window.
const EXITED_STAGE_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(OUTPUT_CREDIT_STARVATION.as_secs() + 5);

/// How long the wait thread waits for the read loop's completion signal
/// before proceeding regardless (codex r4 F15): the read loop can lag
/// wait() only while it retries a full staging queue, which the sender's
/// starvation windows bound.
const READ_DONE_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(OUTPUT_CREDIT_STARVATION.as_secs() + 5);

struct HolderConn {
    tx: std_mpsc::SyncSender<Vec<u8>>,
    alive: Arc<AtomicBool>,
    /// Batch 3b: gating is OFF until the client's first message opts in
    /// (legacy clients are never credit-gated — their semantics are
    /// unchanged, drop-on-overflow).
    credit_gated: AtomicBool,
    /// Batch 3b codex round 2: credits are per (connection, SESSION), not a
    /// connection-wide pool — the holder runs one reader thread per PTY
    /// session over the SAME connection set, so a shared pool lets one
    /// session's reader steal another's allowance (an idle session's
    /// blocking read pinned a connection-wide credit indefinitely and
    /// starved a busy session to death). Keyed by session id; a missing
    /// entry means the initial grant.
    credits: std::sync::Mutex<HashMap<String, i32>>,
    credit_cv: std::sync::Condvar,
}

impl HolderConn {
    /// The session's credit pool (initial grant on first touch).
    fn pool<'a>(sid: &str, cnt: &'a mut HashMap<String, i32>) -> &'a mut i32 {
        cnt.entry(sid.to_string()).or_insert(OUTPUT_CREDIT_CHUNKS)
    }

    /// Peek without consuming — the acquisition loop polls this while it
    /// waits; consumption happens exactly once, when every gated conn is
    /// ready and one PTY frame of THIS session is about to be read (codex
    /// round 1: the previous loop consumed a credit per 250 ms wait slice,
    /// draining a healthy conn to zero within ~2 s whenever another conn
    /// was stalled, then starving both out).
    fn has_credit(&self, sid: &str) -> bool {
        if !self.credit_gated.load(Ordering::Relaxed) {
            return true;
        }
        let mut cnt = self.credits.lock().unwrap();
        *Self::pool(sid, &mut cnt) > 0
    }

    fn try_take_credit(&self, sid: &str) -> bool {
        if !self.credit_gated.load(Ordering::Relaxed) {
            return true; // ungated conn: always "ok"
        }
        let mut cnt = self.credits.lock().unwrap();
        let pool = Self::pool(sid, &mut cnt);
        if *pool > 0 {
            *pool -= 1;
            true
        } else {
            false
        }
    }

    /// Wait up to `timeout` for a credit to become available — WITHOUT
    /// consuming it (codex round 1: the acquisition loop sleeps here;
    /// consumption happens exactly once via `try_take_credit` when every
    /// gated conn is ready and a frame is about to be read). Returns
    /// whether a credit is available after the wait.
    fn take_credit_wait(&self, sid: &str, timeout: std::time::Duration) -> bool {
        if !self.credit_gated.load(Ordering::Relaxed) {
            return true;
        }
        let cnt = self.credits.lock().unwrap();
        let sid_owned = sid.to_string();
        let (g, _wait) = self
            .credit_cv
            .wait_timeout_while(cnt, timeout, |c| {
                c.get(&sid_owned).copied().unwrap_or(OUTPUT_CREDIT_CHUNKS) <= 0
            })
            .unwrap();
        g.get(&sid_owned).copied().unwrap_or(OUTPUT_CREDIT_CHUNKS) > 0
    }

    /// Replenish the session's credits (capped at the initial grant).
    fn replenish_credits(&self, sid: &str, n: i32) {
        if !self.credit_gated.load(Ordering::Relaxed) {
            return;
        }
        let mut cnt = self.credits.lock().unwrap();
        let pool = Self::pool(sid, &mut cnt);
        *pool = (*pool + n).min(OUTPUT_CREDIT_CHUNKS);
        self.credit_cv.notify_all();
    }

    /// Drop the session's pool (session exited): a reused session id starts
    /// fresh at the initial grant.
    fn remove_session_credits(&self, sid: &str) {
        self.credits.lock().unwrap().remove(sid);
    }
}

/// Batch 3b: block the caller until EVERY gated connection has granted an
/// output credit for THIS session, failing fast per (connection, SESSION)
/// pair after `OUTPUT_CREDIT_STARVATION` (codex round 4: the stall mark is
/// per pair, not the whole connection — evicting a conn because ONE of its
/// sessions starved cut every OTHER healthy session on that conn off the
/// broadcast set). A stalled pair is skipped by later acquisitions until
/// the conn replenishes the session again (it resumed consuming). Ungated
/// (legacy) connections are never consulted. Pools are per (conn, session)
/// — codex round 2: the holder runs one reader thread per session over the
/// same connection set, so a connection-wide pool would let sessions steal
/// each other's allowance.
fn acquire_output_credits(
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    stalls: &std::sync::Mutex<HashSet<(usize, String)>>,
    sid: &str,
) {
    let mut starved_since: HashMap<usize, std::time::Instant> = HashMap::new();
    loop {
        let gated: Vec<(usize, Arc<HolderConn>)> = {
            let mut stalled = stalls.lock().unwrap();
            let map = conns.read().unwrap();
            // Recovery: a suspended pair whose pool has credits again (its
            // client resumed replenishing) re-earns its flow-control seat.
            stalled.retain(|(id, s)| map.get(id).is_some_and(|c| !c.has_credit(s)));
            map.iter()
                .filter(|(_, c)| c.credit_gated.load(Ordering::Relaxed))
                .filter(|(id, _)| !stalled.contains(&(**id, sid.to_string())))
                .map(|(id, c)| (*id, c.clone()))
                .collect()
        };
        if gated.is_empty() {
            return;
        }
        // Peek phase: a stalled conn must never drain anyone else's pool.
        let mut all_ok = true;
        for (id, conn) in &gated {
            if conn.has_credit(sid) {
                starved_since.remove(id);
                continue;
            }
            all_ok = false;
            let first = *starved_since
                .entry(*id)
                .or_insert_with(std::time::Instant::now);
            if first.elapsed() >= OUTPUT_CREDIT_STARVATION {
                tracing::warn!(
                    "holder: conn {} starved of output credits for session {} for {:?} — suspending flow control for the pair",
                    id,
                    sid,
                    first.elapsed()
                );
                // The pair loses its flow-control seat (output to this conn
                // continues ungated, legacy semantics); every other session
                // on the conn keeps its gated delivery. The next successful
                // replenish for the pair restores the seat.
                stalls.lock().unwrap().insert((*id, sid.to_string()));
                starved_since.remove(id);
                continue;
            }
            // Sleep one slice WITHOUT consuming (wait-then-requeue); the
            // next iteration re-snapshots and re-checks the deadline.
            conn.take_credit_wait(sid, std::time::Duration::from_millis(250));
        }
        if all_ok {
            // Consume exactly one credit per gated conn — one PTY frame of
            // THIS session is about to be read and broadcast. Only this
            // session's reader consumes from its own (conn, session) pools,
            // so the takes cannot fail here.
            for conn in &gated {
                if !conn.1.try_take_credit(sid) {
                    all_ok = false;
                }
            }
            if all_ok {
                return;
            }
        }
    }
}

impl HolderConn {
    /// Create a new connection with a writer thread.
    fn new(mut stream: Stream) -> Self {
        let alive = Arc::new(AtomicBool::new(true));
        let alive_w = alive.clone();
        // Bounded channel: 256 messages. If full, output drops are acceptable.
        let (tx, rx) = std_mpsc::sync_channel::<Vec<u8>>(256);
        std::thread::spawn(move || {
            for data in rx {
                if stream.write_all(&data).is_err()
                    || stream.write_all(b"\n").is_err()
                    || stream.flush().is_err()
                {
                    alive_w.store(false, Ordering::Relaxed);
                    return;
                }
            }
        });
        Self {
            tx,
            alive,
            credit_gated: AtomicBool::new(false),
            credits: std::sync::Mutex::new(HashMap::new()),
            credit_cv: std::sync::Condvar::new(),
        }
    }

    /// Send a message. Returns false if the connection is dead.
    /// Dispatch under shared locks must use non-blocking try_send.
    /// A blocked writer thread (TCP backpressure) must never stall the
    /// dispatch thread — that would prevent session creation (status
    /// broadcast blocks do_create) and can deadlock the accept loop when
    /// do_list holds conns.read() during a blocking send.
    fn send(&self, msg: &HolderMessage) -> bool {
        if !self.alive.load(Ordering::Relaxed) {
            return false;
        }
        let data = serde_json::to_vec(msg).unwrap_or_default();
        // Batch 3b codex round 3: credit-gated connections get LOSSLESS
        // output delivery. Their credits bound the per-session producer
        // rate, but many sessions share ONE 256-slot queue — the sums can
        // exceed the capacity, and the old try_send-and-drop silently lost
        // frames (probe: 264 accepted sends, 8 lost). Blocking with a
        // deadline turns queue saturation into the same fail-fast as
        // credit starvation instead of a silent drop. Only `output` on a
        // gated conn takes this path: control traffic (status/list/...)
        // may arrive while conns locks are held (do_list, do_create) and
        // must never block (see the deadlock note below).
        // Private ACP replies run outside the connections lock. Give them
        // the same bounded delivery guarantee, including snapshot frames.
        if matches!(msg.msg_type.as_str(), "session_event" | "snapshot_result" | "snapshot_v2")
            || (self.credit_gated.load(Ordering::Relaxed) && msg.msg_type == "output")
        {
            let deadline = std::time::Instant::now() + OUTPUT_CREDIT_STARVATION;
            loop {
                if !self.alive.load(Ordering::Relaxed) {
                    return false;
                }
                match self.tx.try_send(data.clone()) {
                    Ok(()) => return true,
                    Err(std_mpsc::TrySendError::Full(_)) => {
                        if std::time::Instant::now() >= deadline {
                            tracing::warn!(
                                "holder: gated output queue stuck past the starvation window for session {} — treating conn as dead",
                                msg.session_id
                            );
                            self.alive.store(false, Ordering::Relaxed);
                            return false;
                        }
                        // Bounded wait for the writer thread to drain; the
                        // alive check above notices a dead writer.
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(std_mpsc::TrySendError::Disconnected(_)) => {
                        self.alive.store(false, Ordering::Relaxed);
                        return false;
                    }
                }
            }
        }
        match self.tx.try_send(data) {
            Ok(()) => true,
            Err(std_mpsc::TrySendError::Full(_)) => {
                // Channel full — log for non-output messages since they matter
                if msg.msg_type != "output" {
                    tracing::warn!(
                        "holder: channel full, dropping {} for session {}",
                        msg.msg_type,
                        msg.session_id
                    );
                }
                true // Connection is alive, just congested
            }
            Err(std_mpsc::TrySendError::Disconnected(_)) => {
                self.alive.store(false, Ordering::Relaxed);
                false
            }
        }
    }
}

/// Generate a random 64-character hex token for IPC authentication.
#[cfg(any(windows, test))]
fn generate_hex_token() -> String {
    use rand_core::{OsRng, RngCore};
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

/// issue #16 W3-02: the holder proves it holds the IPC token BEFORE the
/// client reveals the token. On Windows the IPC endpoint is a loopback TCP
/// port that any local user can reach — and, without an exclusive bind,
/// squat on. A client that sent `auth` first would hand the token to
/// whoever answers; a reply "signed" with that same token would prove
/// nothing. So the client sends only a fresh nonce, the holder answers
/// `proof = HMAC-SHA256(token, "omt-holder-v1" ‖ nonce)`, and only a
/// verified proof gets the token.
///
/// This authenticates a non-forwarding impostor away (stale port file,
/// another process on the port). A peer that relays every byte to the
/// real holder cannot be detected by any handshake — that case is closed
/// by binding the listener exclusively, not by this proof.
pub const HOLDER_AUTH_PROOF_LABEL: &[u8] = b"omt-holder-v1";

/// Shortest / longest nonce the holder accepts (hex chars). A client must
/// never reuse a nonce, so anything shorter than 128 bits of entropy is
/// refused rather than answered.
const HOLDER_AUTH_NONCE_MIN_CHARS: usize = 32;
const HOLDER_AUTH_NONCE_MAX_CHARS: usize = 128;

/// `hex(HMAC-SHA256(key = token, "omt-holder-v1" ‖ nonce))`.
pub fn holder_auth_proof(token: &str, nonce: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(token.as_bytes())
        .expect("HMAC accepts a key of any length");
    mac.update(HOLDER_AUTH_PROOF_LABEL);
    mac.update(nonce.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Constant-time check of a proof received from the peer.
pub fn holder_auth_proof_matches(token: &str, nonce: &str, claimed: &str) -> bool {
    use subtle::ConstantTimeEq;
    let expected = holder_auth_proof(token, nonce);
    bool::from(claimed.as_bytes().ct_eq(expected.as_bytes()))
}

/// A fresh client nonce for `auth_challenge` (32 random bytes, hex).
pub fn new_holder_auth_nonce() -> String {
    use rand_core::{OsRng, RngCore};
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

fn holder_nonce_is_acceptable(nonce: &str) -> bool {
    (HOLDER_AUTH_NONCE_MIN_CHARS..=HOLDER_AUTH_NONCE_MAX_CHARS).contains(&nonce.len())
        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `auth_challenge` a client sends to ask for the holder's proof.
pub fn holder_auth_challenge(nonce: &str) -> HolderMessage {
    HolderMessage {
        msg_type: "auth_challenge".into(),
        nonce: Some(nonce.to_string()),
        ..Default::default()
    }
}

/// The `auth` line that follows a verified proof.
pub fn holder_auth(token: &str) -> HolderMessage {
    HolderMessage {
        msg_type: "auth".into(),
        token: Some(token.to_string()),
        ..Default::default()
    }
}

/// Session extension hosted by the existing authenticated holder listener.
pub trait SessionService: Send + Sync {
    fn connect(self: Arc<Self>, reply: Box<dyn Fn(HolderMessage) -> bool + Send + Sync>) -> Box<dyn SessionPeer>;
    fn active_count(&self) -> usize;
    fn idle(&self) -> bool;
    fn prepare_upgrade(&self) -> bool;
    fn owns(&self, sid: &str) -> bool;
}

pub trait SessionPeer: Send {
    /// Only return true when this peer owns the message. PTY requests
    /// otherwise continue down the existing synchronous dispatch path.
    fn dispatch(&mut self, msg: &HolderMessage, ptys: usize, occupied: bool) -> bool;
}

pub struct PtyHolder {
    service: Option<Arc<dyn SessionService>>,
    sock_path: String,
    sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    recently_exited: Arc<RwLock<VecDeque<ExitRecord>>>,
    conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    /// Codex round 4: (conn_id, session) pairs whose credit pool starved —
    /// flow control is suspended for the pair (delivery continues ungated)
    /// instead of evicting the whole connection. Cleared on the next
    /// successful replenish for the pair, and purged when the session or
    /// the connection ends.
    credit_stalls: Arc<std::sync::Mutex<HashSet<(usize, String)>>>,
    next_id: Mutex<usize>,
    done: Arc<AtomicBool>,
    /// Browser-set display names keyed by session id (HOLDER 1.4.0+).
    /// In-memory by design: the holder owns the PTYs, so its lifetime IS the
    /// sessions' lifetime — there is no "session alive but name lost" state.
    names: Arc<RwLock<HashMap<String, String>>>,
    /// Creating attempt id per live session (create-receipt generation
    /// binding): the idempotent create branch and the exited broadcast echo
    /// the INSTANCE's attempt, so a verdict can never attest an instance a
    /// given request did not create.
    create_attempts: Arc<RwLock<HashMap<String, u64>>>,
    /// IPC authentication token (Windows only — TCP listener has no file-permission guard).
    ipc_token: Option<String>,
    /// #239 R4 (review round 2): connections currently inside the
    /// unauthenticated handshake window. Bounded by MAX_UNAUTH_CONNS —
    /// each holds a socket plus writer/handler threads, so an unbounded
    /// local pile-up is a resource-exhaustion vector even with the auth
    /// deadline in place.
    unauth_conns: Arc<std::sync::atomic::AtomicUsize>,
    /// Handshake deadline; AUTH_DEADLINE in production, shortened in tests.
    auth_deadline: std::time::Duration,
    /// Alive-PTY-session hard cap (device self-protection). 0 = unlimited.
    /// DEFAULT_MAX_ALIVE_SESSIONS unless the production entry point injects
    /// the configured value — new() must stay hermetic for tests.
    max_alive_sessions: u64,
    /// Serializes the whole "capacity check → spawn → insert" sequence in
    /// do_create. Without it, two concurrent IPC connections could each read
    /// N-1 alive sessions and both spawn (spawn happens BEFORE the sessions
    /// insert, so the table alone cannot arbitrate). A dedicated mutex — NOT
    /// the sessions RwLock — so no blocking spawn runs under the table lock.
    create_lock: Arc<std::sync::Mutex<()>>,
    /// Per-session wire-order staging queues (codex review F10 — see the
    /// `SessionOutboundMap` alias). Entries live from create to exit; the
    /// sender thread exits when the channel closes (all senders dropped).
    session_outbound: SessionOutboundMap,
    /// Snapshot V2 emitter (gitea#8 M3): the K=2/Q=8 per-session task
    /// queue the V2 snapshot path admits through.
    snapshot_emitter: Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    /// Snapshot V2 instance generation (gitea#8 M3): 16 random bytes per
    /// holder LIFETIME — a restart draws a fresh one, so no restarted
    /// holder can ride a previous instance's identity/eligibility history
    /// (wire-spec §2 holder_gen).
    #[cfg_attr(not(unix), allow(dead_code))] // only the unix V2 worker reads it
    holder_gen: [u8; omt_common::snapshot_v2::HOLDER_GEN_LEN],
    /// Last-page cache (feature train 2026-10): shared state injected by
    /// the production entry point from client.conf; `new()` keeps the
    /// feature DISABLED so tests stay hermetic.
    last_page: Arc<LastPageShared>,
    /// Whether the endpoint file (`sock_path`, and on Windows its `.port`
    /// file) is still this holder's to remove when `stop()` runs — set by
    /// the production entry point (issue #16, omtc lane, codex round 9):
    /// a successor may have registered at the same path while this holder
    /// was ending. `None`: no check; the file is removed as it always was.
    endpoint_owner_check: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// How many connections may sit in the unauthenticated handshake window at
/// once. Legit local clients are a handful (omta tabs, omtc attach); 64 is
/// generous headroom.
const MAX_UNAUTH_CONNS: usize = 64;

/// Cap on the length of the FIRST (auth) line — the handshake is a small
/// JSON message; anything bigger is hostile (#239 R4 review round 2:
/// `BufReader::lines` otherwise grows its String without bound on an
/// unterminated line). Review round 4: the cap must bound the auth LINE
/// only — the BufReader's first read typically bundles the short auth
/// together with larger pipelined business messages, and counting the
/// whole chunk rejected legitimate connections (35B auth + 32KiB line).
pub(crate) const MAX_AUTH_LINE_BYTES: usize = 16 * 1024;

/// #239 R4 (review round 2): the handshake deadline must be ABSOLUTE
/// (measured from accept), not a per-`read` timeout — a connection that
/// drips one byte per interval otherwise resets the socket timeout forever.
/// `AuthGate` enforces deadline + size cap until [`AuthGate::lift`] —
/// review round 3: the gate wraps the connection's ONE BufReader (not a
/// temporary one), because bytes the BufReader pre-read past the auth
/// line (pipelined `hello`/`list`) live in that buffer; swapping readers
/// at the auth boundary silently dropped them.
struct AuthGate<S> {
    inner: S,
    deadline: std::cell::Cell<Option<std::time::Instant>>,
    /// Bytes consumed of the first (auth) line while gated; `None` once
    /// the line ended (first `\n`) or the gate is lifted. Review round 4:
    /// counting the WHOLE pre-read rejected connections whose BufReader
    /// chunk bundled auth + larger pipelined business messages — only the
    /// auth line itself is hostile-input surface (an unterminated line
    /// would otherwise grow memory without bound until the deadline).
    auth_line_bytes: std::cell::Cell<Option<usize>>,
}

impl<S> AuthGate<S> {
    /// `deadline = None` (no-token mode) constructs an already-lifted gate.
    fn new(inner: S, deadline: Option<std::time::Instant>) -> Self {
        Self {
            inner,
            deadline: std::cell::Cell::new(deadline),
            auth_line_bytes: std::cell::Cell::new(deadline.map(|_| 0)),
        }
    }

    /// Lift the handshake deadline + line cap (after auth succeeded).
    /// Takes `&self` so the caller can reach it through the live
    /// BufReader borrow.
    fn lift(&self) {
        self.deadline.set(None);
        self.auth_line_bytes.set(None);
    }

    /// issue #16 W3-02: the `auth_challenge` round adds a second handshake
    /// line (the client's `auth`). Count it against the same cap — and
    /// count it WHOLE (codex round 1): `buffered` is what the BufReader
    /// still holds at re-arm time, i.e. whatever the peer pipelined behind
    /// its challenge. Those bytes were never counted (the first-line count
    /// stops at the challenge's newline) and no later `read` will ever see
    /// them, so re-arming at 0 let the second line grow to the whole 1 MiB
    /// buffer on top of the cap. Only the line in progress is counted;
    /// bytes after its newline are pre-auth business lines, which are never
    /// counted. Returns `false` when the buffered part of the line is
    /// already over the cap — the caller must fail the handshake. The
    /// absolute deadline is untouched. A no-op once the gate is lifted.
    ///
    /// The count is the bytes BEFORE the newline, exactly like the gate's
    /// own `read` below (codex round 2): counting the newline here made the
    /// verdict depend on how the bytes were segmented — a line of exactly
    /// the cap passed when its newline arrived in a later read and was
    /// refused when it had been pre-read together with the line.
    fn rearm_line_cap(&self, buffered: &[u8]) -> bool {
        if self.deadline.get().is_none() {
            return true;
        }
        let newline = buffered.iter().position(|&b| b == b'\n');
        let in_line = newline.unwrap_or(buffered.len());
        if in_line > MAX_AUTH_LINE_BYTES {
            return false;
        }
        self.auth_line_bytes
            .set(if newline.is_some() { None } else { Some(in_line) });
        true
    }
}

impl<S: std::io::Read> std::io::Read for AuthGate<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(deadline) = self.deadline.get()
            && std::time::Instant::now() >= deadline
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "auth handshake deadline exceeded",
            ));
        }
        let n = self.inner.read(buf)?;
        // Bound the AUTH LINE's memory, not the whole pre-read: stop
        // counting at the first newline — pipelined business lines after
        // it (and everything post-auth) are never counted.
        if let Some(mut len) = self.auth_line_bytes.get() {
            let mut line_done = false;
            for &b in &buf[..n] {
                if b == b'\n' {
                    line_done = true;
                    break;
                }
                len += 1;
                if len > MAX_AUTH_LINE_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "auth handshake line too long",
                    ));
                }
            }
            self.auth_line_bytes
                .set(if line_done { None } else { Some(len) });
        }
        Ok(n)
    }
}

impl PtyHolder {
    pub fn set_session_service(&mut self, service: Arc<dyn SessionService>) {
        self.service = Some(service);
    }

    pub fn new(sock_path: &str) -> Self {
        Self {
            service: None,
            sock_path: sock_path.to_string(),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            recently_exited: Arc::new(RwLock::new(VecDeque::new())),
            conns: Arc::new(RwLock::new(HashMap::new())),
            credit_stalls: Arc::new(std::sync::Mutex::new(HashSet::new())),
            next_id: Mutex::new(0),
            done: Arc::new(AtomicBool::new(false)),
            names: Arc::new(RwLock::new(HashMap::new())),
            ipc_token: None,
            unauth_conns: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            auth_deadline: AUTH_DEADLINE,
            max_alive_sessions: crate::config::DEFAULT_MAX_ALIVE_SESSIONS,
            create_lock: Arc::new(std::sync::Mutex::new(())),
            create_attempts: Arc::new(RwLock::new(HashMap::new())),
            session_outbound: Arc::new(RwLock::new(HashMap::new())),
            snapshot_emitter: std::sync::Arc::new(
                crate::snapshot_v2_emitter::SnapshotV2Emitter::new(),
            ),
            holder_gen: fresh_holder_gen(),
            last_page: Arc::new(LastPageShared::disabled()),
            endpoint_owner_check: None,
        }
    }

    /// Inject the configured alive-session cap (production entry point reads
    /// client.conf; 0 = unlimited). Must be called before `run()` — the cap
    /// is cloned into every IPC connection's HolderCtx at accept time, so
    /// mid-flight changes would only reach new connections.
    pub fn set_max_alive_sessions(&mut self, cap: u64) {
        self.max_alive_sessions = cap;
    }

    /// Inject the last-page cache policy + cache root (production entry
    /// point reads client.conf; see `set_max_alive_sessions` for the
    /// why-a-setter note). Must be called before `run()` — the flush
    /// worker and every HolderCtx snapshot it at startup.
    pub fn configure_last_page(
        &mut self,
        policy: crate::last_page::LastPagePolicy,
        dir: std::path::PathBuf,
        style_mode: crate::config::SnapshotStyleMode,
    ) {
        self.last_page = Arc::new(LastPageShared {
            policy,
            dir,
            style_mode,
            final_captures: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        });
    }

    /// Returns a clone of the shutdown flag.  Setting it to `true` and
    /// connecting to the socket will cause `run()` to exit its accept loop.
    pub fn done_flag(&self) -> Arc<AtomicBool> {
        self.done.clone()
    }

    /// issue #16 (omtc lane, codex round 9, finding 5): the check `stop()`
    /// makes before it removes the endpoint file. Unset — the default —
    /// the file is removed; the omtc entry point sets a check that looks at
    /// the holder's record and its lock, so the endpoint of a successor
    /// that registered at the same path meanwhile is left alone.
    pub fn set_endpoint_owner_check(&mut self, check: impl Fn() -> bool + Send + Sync + 'static) {
        self.endpoint_owner_check = Some(Box::new(check));
    }

    /// Whether the endpoint file is this holder's to remove: what the entry
    /// point's check says, or yes when none is set.
    fn endpoint_is_mine(&self) -> bool {
        self.endpoint_owner_check.as_ref().is_none_or(|check| check())
    }

    /// Run the holder: listen on local socket, accept connections, manage sessions.
    pub fn run(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        let listener = {
            let _ = std::fs::remove_file(&self.sock_path);
            let listener = Listener::bind(&self.sock_path)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.sock_path, std::fs::Permissions::from_mode(0o600))?;
            listener
        };

        #[cfg(windows)]
        let listener = {
            let listener = bind_exclusive_loopback()?;
            let port = listener.local_addr()?.port();
            let token = generate_hex_token();
            let port_path = std::path::PathBuf::from(&self.sock_path).with_extension("port");
            std::fs::write(&port_path, format!("{}\n{}", port, token))?;
            self.ipc_token = Some(token);
            listener
        };

        // Last-page cache (feature train 2026-10): startup TTL sweep (the
        // sweep is an optimization — reads ALWAYS check the expiry too),
        // then the periodic flush worker when the feature is enabled.
        {
            let lp = self.last_page.clone();
            let removed = crate::last_page::sweep_expired(&lp.dir, lp.policy.ttl);
            if removed > 0 {
                tracing::info!(removed, "last-page: startup TTL sweep removed pages");
            }
            if lp.policy.enabled {
                let sessions = self.sessions.clone();
                let done = self.done.clone();
                std::thread::spawn(move || last_page_flush_worker(sessions, done, lp));
            }
        }

        self.run_accept_loop(listener)
    }

    /// Accept loop — shared between Unix and Windows after listener is bound.
    fn run_accept_loop(&self, listener: Listener) -> std::io::Result<()> {
        let admission = Arc::new(RwLock::new(()));
        // Idle watcher thread
        {
            let sessions = self.sessions.clone();
            let conns = self.conns.clone();
            let done = self.done.clone();
            let sock = self.sock_path.clone();
            let service = self.service.clone();
            let admission = admission.clone();
            std::thread::spawn(move || idle_watcher(sessions, conns, done, &sock, service, admission));
        }

        for stream in listener.incoming() {
            if self.done.load(Ordering::Relaxed) {
                break;
            }
            match stream {
                Ok(stream) => {
                    let conn_id = {
                        let mut id = self.next_id.lock().unwrap();
                        let cid = *id;
                        *id += 1;
                        cid
                    };
                    let writer = match stream.try_clone() {
                        Ok(w) => {
                            // Set write timeout so a dead reader can't block
                            // the writer thread forever. Fail closed: a
                            // socket that refuses the timeout would leave a
                            // potentially blocked writer thread behind.
                            if w.set_write_timeout(Some(std::time::Duration::from_secs(2)))
                                .is_err()
                            {
                                continue;
                            }
                            w
                        }
                        Err(_) => continue,
                    };
                    let conn = Arc::new(HolderConn::new(writer));
                    // Token mode (#239 R4): the connection does NOT become a
                    // broadcast receiver here — handle_conn registers it only
                    // after the auth handshake verifies. Without a token the
                    // socket-level gate (UDS 0600 / loopback-only policy) is
                    // the boundary and registration stays immediate.
                    let pending_conn = if self.ipc_token.is_some() {
                        Some(conn.clone())
                    } else {
                        self.conns.write().unwrap().insert(conn_id, conn.clone());
                        None
                    };

                    let ctx = Arc::new(HolderCtx {
                        retirement: Some((admission.clone(), self.done.clone(), self.sock_path.clone())),
                        service: self.service.clone(),
                        sessions: self.sessions.clone(),
                        recently_exited: self.recently_exited.clone(),
                        conns: self.conns.clone(),
                        credit_stalls: self.credit_stalls.clone(),
                        names: self.names.clone(),
                        create_attempts: self.create_attempts.clone(),
                        ipc_token: self.ipc_token.clone(),
                        unauth_conns: self.unauth_conns.clone(),
                        auth_deadline: self.auth_deadline,
                        max_alive_sessions: self.max_alive_sessions,
                        create_lock: self.create_lock.clone(),
                        outbound: self.session_outbound.clone(),
                        snapshot_emitter: self.snapshot_emitter.clone(),
                        holder_gen: self.holder_gen,
                        last_page: self.last_page.clone(),
                    });
                    // #239 R4 (review round 2): bound the unauthenticated
                    // handshake window — the slot is freed by handle_conn
                    // on auth success and on every pre-auth exit.
                    if self.ipc_token.is_some() {
                        let now_unauth = ctx.unauth_conns.fetch_add(1, Ordering::Relaxed) + 1;
                        if now_unauth > MAX_UNAUTH_CONNS {
                            ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
                            tracing::warn!(
                                "holder: rejecting conn_id={}, {} unauthenticated connections already pending",
                                conn_id,
                                now_unauth - 1
                            );
                            continue; // stream drops → connection closed
                        }
                    }
                    std::thread::spawn(move || {
                        handle_conn(stream, conn_id, ctx, pending_conn);
                    });
                }
                Err(e) => {
                    if self.done.load(Ordering::Relaxed) {
                        break;
                    }
                    tracing::error!("holder: accept error: {}", e);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Stop the holder.
    pub fn stop(&self) {
        let was_done = self.done.swap(true, Ordering::Relaxed);
        if !was_done {
            // Unblock accept by connecting (only needed if run() is still in accept loop)
            unblock_accept(&self.sock_path);
        }
        // Always clean up socket and sessions (signal handler sets done but
        // doesn't remove the socket or kill sessions) — the endpoint file
        // only while it is still this holder's (`endpoint_is_mine`).
        if self.endpoint_is_mine() {
            let _ = std::fs::remove_file(&self.sock_path);
            #[cfg(windows)]
            {
                let port_path = std::path::PathBuf::from(&self.sock_path).with_extension("port");
                let _ = std::fs::remove_file(&port_path);
            }
        }

        let sessions: Vec<Arc<PtySession>> = self
            .sessions
            .write()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for s in sessions {
            s.kill();
            s.close();
        }
        // Last-page (design review F7): the killed sessions' wait threads
        // take their FINAL capture right after the read loop hands off —
        // bounded-wait here so the holder process never exits between
        // "sessions killed" and "final pages on disk". Past the deadline
        // the residual window is logged and shutdown proceeds (the
        // periodic flushes bound the loss by max_staleness).
        {
            let (lock, cvar) = &*self.last_page.final_captures;
            let deadline = std::time::Instant::now() + LAST_PAGE_STOP_WAIT;
            let mut inflight = lock.lock().unwrap();
            while *inflight > 0 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    tracing::warn!(
                        inflight = *inflight,
                        "last-page: stop deadline passed with final captures still in flight"
                    );
                    break;
                }
                let (guard, _) = cvar.wait_timeout(inflight, remaining).unwrap();
                inflight = guard;
            }
        }
    }
}

/// How long `stop()` waits for in-flight final captures (design F7).
const LAST_PAGE_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// RAII in-flight ticket for a session's pending FINAL capture (codex
/// review P1-3): registered at wait-thread START — before the child wait
/// and the read-done handshake — so `stop()`'s bounded wait always sees
/// sessions whose capture has not run yet. Drop decrements and notifies
/// even on a panic between registration and the capture's completion.
struct FinalCaptureTicket {
    shared: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>,
}

impl FinalCaptureTicket {
    fn register(shared: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>) -> Self {
        *shared.0.lock().unwrap() += 1;
        Self { shared }
    }
}

impl Drop for FinalCaptureTicket {
    fn drop(&mut self) {
        let mut inflight = self.shared.0.lock().unwrap();
        *inflight = inflight.saturating_sub(1);
        self.shared.1.notify_all();
    }
}

/// issue #16 W3-02: bind the loopback IPC listener with
/// `SO_EXCLUSIVEADDRUSE`. The port is reachable by every local user, and
/// without this option another user's process can bind the SAME port with
/// `SO_REUSEADDR` and receive the connections meant for the holder (the
/// docs leave the distribution to "undefined"). With the option set
/// before `bind`, any later bind to the address by another socket fails
/// with `WSAEACCES` — whatever options it sets.
///
/// `std::net::TcpListener::bind` exposes no hook for the option and makes
/// no exclusivity guarantee, so the socket is built by hand here; the
/// option only works when the holder binds first, which it does: the port
/// file naming the port is written only after this bind returned.
#[cfg(windows)]
fn bind_exclusive_loopback() -> std::io::Result<Listener> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt,
    };

    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    let enabled: i32 = 1;
    // SAFETY: `socket` is a live socket, and `enabled` outlives the call
    // with exactly the length passed.
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&enabled as *const i32).cast(),
            std::mem::size_of::<i32>() as i32,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let loopback: std::net::SocketAddr = "127.0.0.1:0".parse().expect("static loopback addr");
    socket.bind(&loopback.into())?;
    // Same backlog std's TcpListener::bind asks for.
    socket.listen(128)?;
    Ok(socket.into())
}

/// Connect to the listener to unblock its accept loop.
fn unblock_accept(sock_path: &str) {
    #[cfg(unix)]
    {
        let _ = std::os::unix::net::UnixStream::connect(sock_path);
    }
    #[cfg(windows)]
    {
        let port_path = std::path::PathBuf::from(sock_path).with_extension("port");
        if let Ok(content) = std::fs::read_to_string(&port_path) {
            // Port file format: "port\ntoken" — first line is the port.
            if let Some(port_line) = content.lines().next() {
                if let Ok(port) = port_line.trim().parse::<u16>() {
                    let _ = std::net::TcpStream::connect(format!("127.0.0.1:{}", port));
                }
            }
        }
    }
}

fn idle_watcher(
    sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    done: Arc<AtomicBool>,
    sock_path: &str,
    service: Option<Arc<dyn SessionService>>,
    admission: Arc<RwLock<()>>,
) {
    let mut idle_since: Option<std::time::Instant> = None;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        if done.load(Ordering::Relaxed) {
            return;
        }
        let Ok(_exclusive) = admission.try_write() else {
            idle_since = None;
            continue;
        };
        let n_sessions = sessions.read().unwrap().len();
        let n_conns = conns.read().unwrap().len();
        if n_sessions == 0 && n_conns == 0 && service.as_ref().is_none_or(|s| s.idle()) {
            let since = idle_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= std::time::Duration::from_secs(15) {
                tracing::info!("holder: idle for 15 seconds, shutting down");
                done.store(true, Ordering::Release);
                unblock_accept(sock_path);
                return;
            }
        } else {
            idle_since = None;
        }
    }
}

/// Shared holder state handed to every connection handler (codex round 4:
/// one context instead of six parallel Arc parameters).
/// Shared last-page state (feature train 2026-10): policy + cache root +
/// the final-capture in-flight counter `stop()` bounded-waits on. Built
/// once at holder startup from client.conf, cloned into every HolderCtx.
pub struct LastPageShared {
    pub policy: crate::last_page::LastPagePolicy,
    /// The ~/.omt root (the cache lives in `session-cache/` under it).
    pub dir: std::path::PathBuf,
    pub style_mode: crate::config::SnapshotStyleMode,
    pub final_captures: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>,
}

impl LastPageShared {
    #[cfg(all(test, unix))]
    fn clone_policy_for_test(&self) -> LastPageShared {
        LastPageShared {
            policy: self.policy.clone(),
            dir: self.dir.clone(),
            style_mode: self.style_mode,
            final_captures: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        }
    }

    fn disabled() -> Self {
        Self {
            policy: crate::last_page::LastPagePolicy {
                enabled: false,
                ..Default::default()
            },
            dir: std::path::PathBuf::new(),
            style_mode: crate::config::SnapshotStyleMode::Visible,
            final_captures: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        }
    }
}

/// Sample under the session commit lock TOGETHER with the mutation
/// generation, write the file OUTSIDE it, confirm only the sampled
/// generation (design review F6: a mutation landing mid-write keeps the
/// session dirty — no lost tail; `write_lock` serializes file writes vs
/// the wait thread's final capture so an older sample never renames over
/// a newer one). `exit_code.is_some()` marks the FINAL capture → fsync.
///
/// Purge/finalize discipline (codex review P1-2/P2-7): both latches are
/// re-checked UNDER the write lock — a purge that raced this capture
/// (or a final capture that already landed, for the periodic arm) wins
/// and this write stands down, so a delete can never be resurrected and
/// the final record can never be replaced by a periodic one.
enum CaptureOutcome {
    Written,
    SkippedPurged,
    SkippedFinalized,
}

fn last_page_capture(
    session: &PtySession,
    lp: &LastPageShared,
    exit_code: Option<i32>,
) -> Result<CaptureOutcome, std::io::Error> {
    let sid = session.id().to_string();
    let _write = session.last_page.write_lock.lock().unwrap();
    if session.last_page.purged() {
        return Ok(CaptureOutcome::SkippedPurged);
    }
    if exit_code.is_none() && session.last_page.finalized() {
        return Ok(CaptureOutcome::SkippedFinalized);
    }
    let (sampled_gen, data, cols, rows) = session.with_commit(|s| {
        let sampled_gen = s.last_page.generation();
        let data = s.sample_under_commit(lp.policy.max_bytes, lp.style_mode);
        let (cols, rows) = s.size_under_commit();
        (sampled_gen, data, cols, rows)
    });
    let record = crate::last_page::LastPageRecord {
        schema: crate::last_page::SCHEMA,
        sid: sid.clone(),
        captured_at_unix: crate::last_page::unix_now(),
        cols,
        rows,
        exit_code,
        data_b64: {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(&data)
        },
    };
    crate::last_page::write_page(&lp.dir, &sid, &record, exit_code.is_some())?;
    if exit_code.is_some() {
        session.last_page.mark_finalized();
    }
    session.last_page.note_flushed(sampled_gen);
    Ok(CaptureOutcome::Written)
}

/// Purge under the per-sid write lock (codex P1-2): mark_purged and the
/// file delete are atomic against a concurrent capture — once this
/// returns, no in-flight or later writer can resurrect the page.
fn last_page_purge(session: &PtySession, lp: &LastPageShared) {
    let _write = session.last_page.write_lock.lock().unwrap();
    let first = session.last_page.mark_purged();
    let _ = crate::last_page::delete_page(&lp.dir, session.id());
    if first {
        tracing::info!(
            session_id = session.id(),
            "last-page: purge latched (delete intent recorded)"
        );
    }
}

/// Periodic flush worker (feature train 2026-10): 1s tick, per-session
/// dual-threshold decision (see `last_page::should_flush`), hourly TTL
/// sweep. Quiet sessions whose picture did not change never re-write.
fn last_page_flush_worker(
    sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    done: Arc<AtomicBool>,
    lp: Arc<LastPageShared>,
) {
    const TICK: std::time::Duration = std::time::Duration::from_secs(1);
    const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(3600);
    let mut last_sweep = std::time::Instant::now();
    while !done.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
        if done.load(Ordering::Relaxed) {
            break;
        }
        let now = std::time::Instant::now();
        let snapshot: Vec<Arc<PtySession>> = sessions.read().unwrap().values().cloned().collect();
        for session in snapshot {
            if session.last_page.purged() {
                continue;
            }
            let (mutation_gen, flushed_gen, first_dirty, last_mutation) =
                session.last_page.dirty_snapshot();
            if !crate::last_page::should_flush(
                mutation_gen,
                flushed_gen,
                first_dirty,
                last_mutation,
                now,
                &lp.policy,
            ) {
                continue;
            }
            if let Err(err) = last_page_capture(&session, &lp, None) {
                // Keep the dirt state: retried on a later tick. A full
                // disk must degrade the cache, never the holder.
                tracing::warn!(
                    session_id = %session.id(),
                    error = %err,
                    "last-page: periodic flush failed (stays dirty, will retry)"
                );
            }
        }
        if now.duration_since(last_sweep) >= SWEEP_EVERY {
            last_sweep = now;
            let removed = crate::last_page::sweep_expired(&lp.dir, lp.policy.ttl);
            if removed > 0 {
                tracing::info!(removed, "last-page: TTL sweep removed pages");
            }
        }
    }
}

type Retirement = (Arc<RwLock<()>>, Arc<AtomicBool>, String);

struct HolderCtx {
    retirement: Option<Retirement>,
    service: Option<Arc<dyn SessionService>>,
    sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    recently_exited: Arc<RwLock<VecDeque<ExitRecord>>>,
    conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    /// (conn_id, session) pairs whose credit pool starved — see
    /// `acquire_output_credits`.
    credit_stalls: Arc<std::sync::Mutex<HashSet<(usize, String)>>>,
    names: Arc<RwLock<HashMap<String, String>>>,
    create_attempts: Arc<RwLock<HashMap<String, u64>>>,
    ipc_token: Option<String>,
    /// #239 R4 (review round 2): see `PtyHolder::unauth_conns`.
    unauth_conns: Arc<std::sync::atomic::AtomicUsize>,
    /// Handshake deadline (AUTH_DEADLINE in production, shortened in tests).
    auth_deadline: std::time::Duration,
    /// Alive-session cap snapshot (see `PtyHolder::set_max_alive_sessions`):
    /// read once at holder startup, cloned per connection so every IPC
    /// connection enforces the SAME cap for the holder's lifetime.
    max_alive_sessions: u64,
    /// See `PtyHolder::create_lock`.
    create_lock: Arc<std::sync::Mutex<()>>,
    /// See `PtyHolder::session_outbound` (codex review F10).
    outbound: SessionOutboundMap,
    /// Snapshot V2 emitter (gitea#8 M3): the K=2/Q=8 per-session task
    /// queue the V2 snapshot path admits through.
    snapshot_emitter: std::sync::Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    /// Snapshot V2 instance generation (gitea#8 M3): 16 random bytes per
    /// holder LIFETIME — a restart draws a fresh one, so no restarted
    /// holder can ride a previous instance's identity/eligibility history
    /// (wire-spec §2 holder_gen).
    #[cfg_attr(not(unix), allow(dead_code))] // only the unix V2 worker reads it
    holder_gen: [u8; omt_common::snapshot_v2::HOLDER_GEN_LEN],
    /// Last-page cache shared state (feature train 2026-10).
    last_page: Arc<LastPageShared>,
}

/// Random instance generation for a holder lifetime (wire-spec §2): 16
/// bytes from the OS RNG. Used as the identity's holder_gen.
fn fresh_holder_gen() -> [u8; omt_common::snapshot_v2::HOLDER_GEN_LEN] {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; omt_common::snapshot_v2::HOLDER_GEN_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// How long a token-authenticated connection may take to produce its auth
/// handshake before it is dropped. The legit local client sends it
/// immediately; a silent connection must never linger.
const AUTH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// issue #16 W3-02 challenge round: answer the client's `auth_challenge`
/// with a proof bound to its nonce, then read the `auth` line that must
/// follow. Any failure maps to `Err`, which lands in the caller's
/// auth-failed arm (unregister, free the handshake slot, close).
fn prove_then_read_auth(
    reader: &mut BufReader<AuthGate<Stream>>,
    conn: Option<&Arc<HolderConn>>,
    expected_token: &str,
    challenge: &HolderMessage,
) -> Result<HolderMessage, serde_json::Error> {
    use serde::de::Error as _;
    let invalid = |why: String| serde_json::Error::custom(format!("auth_challenge round: {why}"));
    let Some(nonce) = challenge
        .nonce
        .as_deref()
        .filter(|nonce| holder_nonce_is_acceptable(nonce))
    else {
        return Err(invalid("missing or malformed nonce".into()));
    };
    let Some(conn) = conn else {
        return Err(invalid("no writer for the proof".into()));
    };
    let proof = HolderMessage {
        msg_type: "auth_proof".into(),
        proof: Some(holder_auth_proof(expected_token, nonce)),
        ..Default::default()
    };
    if !conn.send(&proof) {
        return Err(invalid("could not send the proof".into()));
    }
    // The client's auth line is still handshake input, counted from
    // whatever the BufReader pre-read together with the challenge (codex
    // round 1) — a pipelined oversized line must not slip past the cap.
    if !reader.get_ref().rearm_line_cap(reader.buffer()) {
        return Err(invalid("auth line too long".into()));
    }
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(n) if n > 0 => {}
        Ok(_) => return Err(invalid("client closed before sending auth".into())),
        Err(e) => return Err(invalid(format!("reading auth: {e}"))),
    }
    serde_json::from_str::<HolderMessage>(line.trim_end_matches(['\n', '\r']))
}

fn handle_conn(stream: Stream, conn_id: usize, ctx: Arc<HolderCtx>, conn: Option<Arc<HolderConn>>) {
    tracing::debug!("holder: new conn_id={}", conn_id);
    // Token mode: the connection is NOT yet a broadcast receiver (see the
    // accept loop) — it must complete the auth handshake inside the
    // ABSOLUTE deadline before it is registered and starts receiving PTY
    // output (#239 R4; absolute deadline + line cap per review round 2 — a
    // per-read timeout alone is defeated by a connection that drips bytes).
    //
    // ONE BufReader serves the whole connection (review round 3): a
    // temporary handshake reader pre-reads past the auth line, and bytes
    // sitting in its buffer die with it — pipelined `hello`/`list` sent
    // together with `auth` would be swallowed. The deadline/cap live in
    // the gate INSIDE this reader and are lifted through it after auth.
    let gate_deadline = ctx
        .ipc_token
        .as_ref()
        .map(|_| std::time::Instant::now() + ctx.auth_deadline);
    let gate = AuthGate::new(stream, gate_deadline);
    let mut reader = BufReader::with_capacity(1024 * 1024, gate);

    if let Some(expected_token) = ctx.ipc_token.clone() {
        // The 1s socket read timeout is NOT the deadline — it only makes
        // sure a blocked read wakes often enough for the gate to observe
        // the absolute deadline (total wait ≤ deadline + 1s).
        if reader
            .get_ref()
            .inner
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .is_err()
        {
            tracing::debug!(
                "holder: conn_id={} could not arm handshake timeout — closing",
                conn_id
            );
            ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
            ctx.conns.write().unwrap().remove(&conn_id);
            ctx.credit_stalls
                .lock()
                .unwrap()
                .retain(|(c, _)| *c != conn_id);
            return;
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                tracing::debug!("holder: conn_id={} no auth message, closing", conn_id);
                ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
                ctx.conns.write().unwrap().remove(&conn_id);
                ctx.credit_stalls
                    .lock()
                    .unwrap()
                    .retain(|(c, _)| *c != conn_id);
                return;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(
                    "holder: conn_id={} auth handshake failed: {} — closing",
                    conn_id,
                    e
                );
                ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
                ctx.conns.write().unwrap().remove(&conn_id);
                ctx.credit_stalls
                    .lock()
                    .unwrap()
                    .retain(|(c, _)| *c != conn_id);
                return;
            }
        }
        let mut first = serde_json::from_str::<HolderMessage>(line.trim_end_matches(['\n', '\r']));
        // issue #16 W3-02: a client may first ask the holder to PROVE it
        // holds the token (see `holder_auth_proof`); the `auth` line then
        // follows the proof. A legacy client's `auth`-first line is
        // unchanged. Whatever the round yields is judged by the same
        // token check below, so a failed round lands in the same
        // auth-failed arm.
        if let Ok(challenge) = &first
            && challenge.msg_type == "auth_challenge"
        {
            first = prove_then_read_auth(&mut reader, conn.as_ref(), &expected_token, challenge);
        }
        match first {
            Ok(msg)
                if msg.msg_type == "auth"
                    && msg.token.as_deref() == Some(expected_token.as_str()) =>
            {
                tracing::debug!("holder: conn_id={} authenticated", conn_id);
                // Verified only now: free the handshake slot, lift the
                // handshake deadline/cap (bytes the reader pre-read past
                // the auth line stay in ITS buffer — review round 3) and
                // the wake timeout, then register as a broadcast receiver.
                ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
                reader.get_ref().lift();
                if reader.get_ref().inner.set_read_timeout(None).is_err() {
                    tracing::debug!(
                        "holder: conn_id={} could not lift handshake timeout — closing",
                        conn_id
                    );
                    ctx.conns.write().unwrap().remove(&conn_id);
                    ctx.credit_stalls
                        .lock()
                        .unwrap()
                        .retain(|(c, _)| *c != conn_id);
                    return;
                }
                if let Some(conn) = conn {
                    ctx.conns.write().unwrap().insert(conn_id, conn);
                }
            }
            _ => {
                tracing::warn!("holder: conn_id={} auth failed, closing", conn_id);
                ctx.unauth_conns.fetch_sub(1, Ordering::Relaxed);
                ctx.conns.write().unwrap().remove(&conn_id);
                ctx.credit_stalls
                    .lock()
                    .unwrap()
                    .retain(|(c, _)| *c != conn_id);
                return;
            }
        }
    }

    // One private reply path per authenticated socket. A subscription
    // cannot retain a dead connection or deliver to another viewer.
    let mut peer = ctx.service.as_ref().and_then(|service| {
        let conn = Arc::downgrade(ctx.conns.read().unwrap().get(&conn_id)?);
        Some(service.clone().connect(Box::new(move |reply| {
            conn.upgrade().is_some_and(|c| c.send(&reply))
        })))
    });
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("holder: conn_id={} read error: {}", conn_id, e);
                break;
            }
        }
        match serde_json::from_str::<HolderMessage>(line.trim_end_matches(['\n', '\r'])) {
            Ok(msg) => {
                // Serialize retirement against PTY creation and ACP reservation across all peers.
                let _dispatch = if let Some((admission, done, socket)) = &ctx.retirement {
                    if msg.msg_type == "retire_if_idle" {
                        let Ok(_exclusive) = admission.try_write() else { continue };
                        if msg.attempt == u64::from(std::process::id())
                            && omt_common::version::can_retire_holder(omt_common::version::HOLDER, &msg.data)
                            && ctx.sessions.read().unwrap().is_empty()
                            && !done.load(Ordering::Acquire)
                            && ctx.service.as_ref().is_none_or(|s| s.prepare_upgrade())
                        {
                            done.store(true, Ordering::Release);
                            unblock_accept(socket);
                            break;
                        }
                        continue;
                    }
                    let guard = admission.read().unwrap();
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    Some(guard)
                } else {
                    None
                };
                tracing::debug!("holder: conn_id={} dispatch type={}", conn_id, msg.msg_type);
                if let Some(peer) = peer.as_mut() {
                    // Serialize admission with PTY spawn until the ACP
                    // service has reserved the id and quota slot.
                    let _admission = (msg.msg_type == "acp_create")
                        .then(|| ctx.create_lock.lock().unwrap());
                    let (count, occupied) = if _admission.is_some() {
                        let sessions = ctx.sessions.read().unwrap();
                        (sessions.len(), sessions.contains_key(&msg.session_id))
                    } else {
                        (0, false)
                    };
                    if peer.dispatch(&msg, count, occupied) {
                        continue;
                    }
                }
                dispatch(&msg, conn_id, &ctx);
            }
            Err(e) => {
                tracing::debug!("holder: conn_id={} parse error: {}", conn_id, e);
            }
        }
    }
    tracing::debug!("holder: UDS conn_id={} closed", conn_id);
    ctx.conns.write().unwrap().remove(&conn_id);
    ctx.credit_stalls
        .lock()
        .unwrap()
        .retain(|(c, _)| *c != conn_id);
}

fn dispatch(msg: &HolderMessage, conn_id: usize, ctx: &HolderCtx) {
    let HolderCtx {
        ref sessions,
        ref recently_exited,
        ref conns,
        ref credit_stalls,
        ref names,
        ref create_attempts,
        ref create_lock,
        ref outbound,
        max_alive_sessions,
        ..
    } = *ctx;
    match msg.msg_type.as_str() {
        "create" => do_create(
            msg,
            max_alive_sessions,
            ctx.service.as_deref(),
            create_lock,
            sessions,
            recently_exited,
            conns,
            credit_stalls,
            names,
            create_attempts,
            outbound,
            &ctx.snapshot_emitter,
            &ctx.last_page,
        ),
        "input" => do_input(msg, sessions),
        "resize" => do_resize(msg, sessions, conns, outbound),
        "kill" => do_kill(msg, sessions, &ctx.last_page),
        "catalog_delete" => {
            do_kill(msg, sessions, &ctx.last_page);
            if let Some(conn) = conns.read().unwrap().get(&conn_id) {
                conn.send(&HolderMessage {
                    msg_type: "catalog_deleted".into(),
                    session_id: msg.session_id.clone(),
                    ..Default::default()
                });
            }
        }
        // Last-page cache purge for an ALREADY-dead sid (the user deleted
        // an exited/lost row server-side). Live sids ride the kill arm's
        // `purge_last_page` marker instead — ordering against the final
        // capture only exists there. Old holders warn+ignore this op; the
        // relay's uds deadline then reports unsupported (by design).
        "last_page_purge" => {
            if let Some(s) = sessions.read().unwrap().get(&msg.session_id) {
                last_page_purge(s, &ctx.last_page);
            } else if ctx.last_page.policy.enabled {
                let _ = crate::last_page::delete_page(&ctx.last_page.dir, &msg.session_id);
            }
            let ack = HolderMessage {
                msg_type: "last_page_purged".into(),
                session_id: msg.session_id.clone(),
                ..Default::default()
            };
            if let Some(conn) = conns.read().unwrap().get(&conn_id) {
                conn.send(&ack);
            }
        }
        "list" => do_list(msg, conn_id, sessions, recently_exited, conns, names),
        "resolve_terminal_path" => {
            let session = sessions.read().unwrap().get(&msg.session_id).cloned();
            let conn = conns.read().unwrap().get(&conn_id).cloned();
            if let Some(conn) = conn {
                do_resolve_terminal_path(msg, session, conn);
            }
        }
        // gitea#8 M3: the V2 path is Unix-only — `PtySession`'s
        // safe-point substrate lives in pty/unix.rs (the Windows pty is a
        // legacy implementation and MUST NOT confirm V2; contract note on
        // the Windows scope). A V2 request on Windows falls back to the
        // legacy snapshot answer (the negotiation field is ignored, so a
        // viewer never sees a V2 BEGIN it could mistake for capability).
        #[cfg(unix)]
        "snapshot" if msg.snapshot_v2_req.is_some() => do_snapshot_v2(
            msg,
            conn_id,
            sessions,
            conns,
            outbound,
            &ctx.snapshot_emitter,
            &ctx.holder_gen,
            &ctx.last_page,
        ),
        #[cfg(unix)]
        "snapshot" => do_snapshot(msg, conn_id, sessions, conns, outbound, &ctx.last_page),
        #[cfg(not(unix))]
        "snapshot" => do_snapshot(msg, conn_id, sessions, conns, outbound, &ctx.last_page),
        "set_name" => do_set_name(msg, sessions, names),
        // Batch 3b (#210 §5.1): opt this connection into output-flow
        // control, and replenish credits as the client consumes output.
        "hello" | "auth" if msg.credit_opt_in => {
            let conns = conns.read().unwrap();
            if let Some(conn) = conns.get(&conn_id) {
                conn.credit_gated.store(true, Ordering::Relaxed);
                tracing::debug!("holder: conn_id={} opted into output credits", conn_id);
            }
        }
        "output_credit" => {
            let conns = conns.read().unwrap();
            if let Some(conn) = conns.get(&conn_id)
                && !msg.session_id.is_empty()
            {
                conn.replenish_credits(&msg.session_id, msg.credits.max(1));
                // A suspended (conn, session) pair restores its seat via the
                // recovery sweep in acquire_output_credits — no bookkeeping
                // needed here.
            }
        }
        other => tracing::warn!("holder: unknown message type: {}", other),
    }
}

fn do_resolve_terminal_path(
    msg: &HolderMessage,
    session: Option<Arc<PtySession>>,
    conn: Arc<HolderConn>,
) {
    let reply = HolderMessage {
        msg_type: "terminal_path_result".into(),
        session_id: msg.session_id.clone(),
        req_id: msg.req_id.clone(),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    if let Some(session) = session.filter(|session| session.is_running()) {
        // Mount lookups may block. Keep one bounded worker off the holder's
        // PTY/control dispatch, returning an unavailable result when busy.
        static SEARCHING: AtomicBool = AtomicBool::new(false);
        let path = std::path::PathBuf::from(&msg.cwd);
        if !msg.cwd.is_empty()
            && msg.cwd.len() <= 4096
            && path.is_relative()
            && !msg.cwd.chars().any(char::is_control)
            && !SEARCHING.swap(true, Ordering::AcqRel)
        {
            let target = conn.clone();
            let mut result = reply.clone();
            if std::thread::Builder::new()
                .name("omt-path-lookup".into())
                .spawn(move || {
                    if let Some(matches) = crate::pty::linux_paths::search(session.pid(), &path)
                        .filter(|_| session.is_running())
                    {
                        result.data = serde_json::to_string(&matches).unwrap_or_default();
                    }
                    SEARCHING.store(false, Ordering::Release);
                    target.send(&result);
                })
                .is_ok()
            {
                return;
            }
            SEARCHING.store(false, Ordering::Release);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = session;
    conn.send(&reply);
}

fn broadcast(conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>, msg: &HolderMessage) {
    // Clone Arc refs under a brief read lock, then release.
    // HolderConn::send() is non-blocking (channel-based), so this is fast.
    // ANY message (including status and unicast replies such as list_result)
    // is dropped when a connection's channel is full — clients must not wait
    // on a single reply forever (uds_client::list_sessions uses a total
    // deadline for exactly this reason).
    let snapshot: Vec<(usize, Arc<HolderConn>)> = {
        let conns = conns.read().unwrap();
        tracing::debug!(
            "holder broadcast: type={} session={} to {} conn(s)",
            msg.msg_type,
            msg.session_id,
            conns.len()
        );
        conns.iter().map(|(id, c)| (*id, c.clone())).collect()
    };
    // Lock released — accept loop can now proceed while we write.
    let dead: Vec<usize> = snapshot
        .iter()
        .filter(|(_, conn)| !conn.send(msg))
        .map(|(id, _)| *id)
        .collect();
    if !dead.is_empty() {
        tracing::debug!("holder: removing {} dead conn(s)", dead.len());
        let mut conns = conns.write().unwrap();
        for id in dead {
            conns.remove(&id);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn do_create(
    msg: &HolderMessage,
    max_alive_sessions: u64,
    service: Option<&dyn SessionService>,
    create_lock: &Arc<std::sync::Mutex<()>>,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    recently_exited: &Arc<RwLock<VecDeque<ExitRecord>>>,
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    credit_stalls: &Arc<std::sync::Mutex<HashSet<(usize, String)>>>,
    names: &Arc<RwLock<HashMap<String, String>>>,
    create_attempts: &Arc<RwLock<HashMap<String, u64>>>,
    outbound: &SessionOutboundMap,
    emitter: &Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    last_page: &Arc<LastPageShared>,
) {
    let cols = if msg.cols > 0 { msg.cols as u16 } else { 80 };
    let rows = if msg.rows > 0 { msg.rows as u16 } else { 24 };

    // Device-side hard cap (see `PtyHolder::create_lock`). The whole
    // "check → spawn → insert" sequence holds this dedicated mutex so two
    // concurrent IPC connections cannot each read N-1 alive sessions and
    // both spawn (spawn happens BEFORE the sessions insert, so the table
    // alone cannot arbitrate); the sessions RwLock itself never spans the
    // blocking spawn.
    let _serial = create_lock.lock().unwrap();
    if sessions.read().unwrap().contains_key(&msg.session_id) {
        // Idempotent: a create for a LIVE sid never respawns. The client-side
        // #211 registry already prevents replacements, and respawning here
        // would (a) bypass the alive-session cap — the old instance keeps
        // running, held by its reader/wait threads even after the table
        // entry is overwritten — and (b) let the OLD instance's wait thread
        // remove the NEW instance's table entry on exit.
        //
        // Echo the INSTANCE's attempt, not the requesting one: the verdict
        // must attest which request created the running instance. A new
        // request's attempt would let the client commit ITS nonce against an
        // instance its own create never spawned.
        let instance_attempt = create_attempts
            .read()
            .unwrap()
            .get(&msg.session_id)
            .copied()
            .unwrap_or(0);
        tracing::debug!(
            "holder: create for live session {} — idempotent, not respawned (instance attempt {})",
            msg.session_id,
            instance_attempt
        );
        broadcast(
            conns,
            &HolderMessage {
                msg_type: "status".into(),
                session_id: msg.session_id.clone(),
                status: "running".into(),
                attempt: instance_attempt,
                ..Default::default()
            },
        );
        return;
    }
    let duplicate = service.is_some_and(|svc| svc.owns(&msg.session_id));
    if max_alive_sessions > 0 || duplicate {
        let alive = (sessions.read().unwrap().len() + service.map_or(0, |svc| svc.active_count())) as u64;
        if duplicate || alive >= max_alive_sessions {
            tracing::warn!(
                "holder: refusing create for session {}: {} alive session(s) >= cap {}",
                msg.session_id,
                alive,
                max_alive_sessions
            );
            broadcast(
                conns,
                &HolderMessage {
                    msg_type: "status".into(),
                    session_id: msg.session_id.clone(),
                    status: "error".into(),
                    exit_code: -1,
                    attempt: msg.attempt,
                    ..Default::default()
                },
            );
            return;
        }
    }

    let session = match pty::start_pty(
        &msg.session_id,
        &msg.cmd,
        &msg.args,
        &msg.cwd,
        &msg.env,
        cols,
        rows,
    ) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            tracing::error!("holder: create failed: {}", e);
            broadcast(
                conns,
                &HolderMessage {
                    msg_type: "status".into(),
                    session_id: msg.session_id.clone(),
                    status: "error".into(),
                    exit_code: -1,
                    attempt: msg.attempt,
                    ..Default::default()
                },
            );
            return;
        }
    };

    tracing::info!(
        "do_create: acquiring sessions write lock for {}",
        msg.session_id
    );
    sessions
        .write()
        .unwrap()
        .insert(msg.session_id.clone(), session.clone());
    create_attempts
        .write()
        .unwrap()
        .insert(msg.session_id.clone(), msg.attempt);
    if !msg.name.is_empty() {
        names
            .write()
            .unwrap()
            .insert(msg.session_id.clone(), msg.name.clone());
    }
    tracing::info!(
        "do_create: sessions insert done, broadcasting status for {}",
        msg.session_id
    );

    broadcast(
        conns,
        &HolderMessage {
            msg_type: "status".into(),
            session_id: msg.session_id.clone(),
            status: "running".into(),
            attempt: msg.attempt,
            ..Default::default()
        },
    );
    tracing::info!(
        "do_create: broadcast done, spawning threads for {}",
        msg.session_id
    );

    // C1.2 wire-order staging (codex review F10): commits below ENQUEUE
    // into this bounded FIFO with a short try_send; the sender thread
    // broadcasts in FIFO order. All capacity waits (gated conns' starvation
    // windows) therefore run outside every commit lock, while the session's
    // frame order stays exactly the commit order. Bounded: when the sender
    // is blocked on slow conns, the read loop's enqueue starts failing and
    // the PTY stops being read — real backpressure, memory stays flat.
    let (outbound_tx, outbound_rx) = std_mpsc::sync_channel::<StagedMsg>(256);
    let (drained_tx, drained_rx) = std_mpsc::channel::<()>();
    {
        let out_conns = conns.clone();
        std::thread::spawn(move || {
            for staged in outbound_rx {
                match staged {
                    StagedMsg::Broadcast(msg) => broadcast(&out_conns, &msg),
                    StagedMsg::To(conn_id, msg) => {
                        let target = out_conns.read().unwrap().get(&conn_id).cloned();
                        if let Some(conn) = target {
                            // 2026-11-06 repro: a saturated/closed queue
                            // used to drop V2 frames without a trace.
                            if !conn.send(&msg) {
                                tracing::warn!(
                                    "holder outbound: staged send to conn {conn_id} dropped (sid={}, type={})",
                                    msg.session_id, msg.msg_type
                                );
                            }
                        }
                    }
                    StagedMsg::Terminal(msg) => {
                        broadcast(&out_conns, &msg);
                        // FIFO drained past the verdict (nothing may follow
                        // it — the closed claim): release the teardown.
                        let _ = drained_tx.send(());
                    }
                }
            }
        });
    }
    let outbound_entry = Arc::new(SessionOutbound {
        tx: outbound_tx,
        closed: AtomicBool::new(false),
    });
    outbound
        .write()
        .unwrap()
        .insert(msg.session_id.clone(), outbound_entry.clone());

    // Read-loop completion signal (codex r4 F15): the wait thread refuses
    // to stage the exited verdict until the read loop has finished — every
    // output chunk the session will ever produce is then already in the
    // FIFO, so the verdict lands strictly behind them.
    let (read_done_tx, read_done_rx) = std_mpsc::channel::<()>();
    // Output reader thread
    let session_r = session.clone();
    let conns_r = conns.clone();
    let stalls_r = credit_stalls.clone();
    let sid = msg.session_id.clone();
    let outbound_r = outbound_entry;
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            // Output gate (codex r2 R07): while an open V2 transaction
            // (or an unreleased cut) owns the stream, STOP READING — the
            // parked bytes stay bounded (at most the in-flight read plus
            // the race window), credits stay conserved (one read = one
            // eventual frame), and the application's own PTY buffering
            // back-pressures it. The wait is bounded: a gate no owner
            // will open (a cancelled worker) is force-released here.
            wait_for_output_gate(&session_r, &outbound_r, &sid, false);
            // Batch 3b (§5.1): real backpressure — wait for every gated
            // consumer to grant a read credit before pulling more PTY
            // bytes. Without credits the read stalls here, the PTY buffer
            // fills, and the producing application slows down: memory
            // stays bounded end-to-end instead of dropping output at a
            // full queue. Credits are per (conn, session): this loop only
            // ever touches its own session's pools (codex round 2), and a
            // pair that starved past the window is skipped, not evicted
            // (codex round 4).
            acquire_output_credits(&conns_r, &stalls_r, &sid);
            match session_r.read(&mut buf) {
                Ok(0) => {
                    tracing::debug!("holder: read_loop session={} got EOF", sid);
                    break;
                }
                Err(e) => {
                    tracing::debug!("holder: read_loop session={} error: {}", sid, e);
                    break;
                }
                Ok(n) => {
                    let data = &buf[..n];
                    // C1.1/C1.2 (gitea#8 M2, codex review F1+F10): ONE
                    // commit covers the staging enqueue AND the ring/vt
                    // append — a snapshot_result committed after these bytes
                    // lands behind their frame in the FIFO (total order),
                    // while the enqueue itself is a short try_send: no
                    // capacity wait ever runs under the lock.
                    loop {
                        // The staging rules live in one extracted,
                        // directly-testable body (r4 F04).
                        let enqueued = session_r.with_commit(|s| {
                            stage_output_block_under_commit(s, &outbound_r, &sid, data)
                        });
                        if enqueued {
                            break;
                        }
                        // Staging full: the sender thread is draining into
                        // slow conns (its per-conn starvation windows bound
                        // the wait). Sleeping HERE — outside the commit —
                        // back-pressures the PTY read loop with bounded
                        // memory; never block under the lock (F10).
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
        }
        // Completion handshake (codex r4 F15): signal AFTER the last chunk
        // is staged — the wait thread stages the exited verdict strictly
        // behind everything this loop produced. The send cannot block
        // (unbounded channel, one receiver).
        // r2 R06: a cut block's parked bytes are ALSO "everything this
        // loop produced" — wait for the gate to open (the worker's flush
        // broadcasts them) before handing the exit path over. r3 N03: if
        // the debt is simply undeliverable (staging wedged), the LAST
        // resort rejoins it into the ring only and reopens the gate —
        // the tail's wire copy is lost (the session is exiting; legacy
        // drops tail output behind the verdict too), but the read_done
        // handshake proceeds instead of hanging forever.
        // r4 F12: a FALSE return means the wait already performed its
        // last-resort ring-only rejoin (epoch-guarded) — proceeding with
        // the handshake is exactly why the false exit exists. A true
        // return delivered (or reopened) normally.
        if !wait_for_output_gate(&session_r, &outbound_r, &sid, true) {
            tracing::warn!(
                session_id = %sid,
                "holder: held output undeliverable at EOF — ring-only rejoin done, proceeding"
            );
        }
        let _ = read_done_tx.send(());
        tracing::debug!("holder: read_loop session={} done", sid);
    });

    // Wait thread
    let session_w = session.clone();
    let conns_w = conns.clone();
    let stalls_w = credit_stalls.clone();
    let sessions_w = sessions.clone();
    let recently_exited_w = recently_exited.clone();
    let names_w = names.clone();
    let attempts_w = create_attempts.clone();
    let outbound_w = outbound.clone();
    let emitter_w = emitter.clone();
    let last_page_w = last_page.clone();
    let sid = msg.session_id.clone();
    let read_done_rx = read_done_rx;
    let drained_rx = drained_rx;
    // Capture THIS instance's attempt at spawn: the exited verdict must
    // attest the instance that is exiting, even if a newer generation has
    // meanwhile replaced the per-sid bookkeeping.
    let instance_attempt = msg.attempt;
    std::thread::spawn(move || {
        // Register the pending FINAL capture BEFORE any blocking step
        // (codex P1-3): stop() can kill this session and check the
        // in-flight counter while this thread is still in wait()/read_done
        // — pre-registration keeps the counter honest from spawn on, and
        // the RAII drop covers panics in between.
        let _final_ticket = if last_page_w.policy.enabled && !session_w.last_page.purged() {
            Some(FinalCaptureTicket::register(
                last_page_w.final_captures.clone(),
            ))
        } else {
            None
        };
        let exit_code = session_w.wait();
        // F15 (codex r4/r5): WAIT for the read loop's completion signal
        // before staging the verdict — every chunk the session produced is
        // then already in the FIFO, so `exited` lands strictly behind them
        // (the old 100ms sleep was a guess, not a handshake). On timeout
        // the closed-claim below still forbids the lagging read loop from
        // enqueuing behind the verdict (it drops its tail chunk instead).
        if read_done_rx.recv_timeout(READ_DONE_DEADLINE).is_err() {
            tracing::warn!(
                session_id = %sid,
                "holder: read loop did not signal completion within {:?} — claiming the queue tail anyway",
                READ_DONE_DEADLINE
            );
        }
        // Last-page FINAL capture (feature train 2026-10): every graceful
        // end — user close (kill), PTY child exit, holder stop() —
        // converges on this thread, after the read-loop handshake so the
        // sample includes the final bytes. Fsynced: the final page must
        // survive power loss, not just process death (periodic flushes
        // rely on the page cache for the in-between window by contract).
        if last_page_w.policy.enabled
            && !session_w.last_page.purged()
            && let Err(err) = last_page_capture(&session_w, &last_page_w, Some(exit_code))
        {
            tracing::warn!(
                session_id = %sid,
                error = %err,
                "last-page: final capture failed (periodic flush bounds the loss)"
            );
        }
        // Claim the queue tail UNDER THE SESSION COMMIT: from this commit
        // on, every producer (snapshot ship, resize confirm, the read
        // loop's retry) checks `closed` inside its own commit and drops
        // instead of enqueuing behind the verdict (codex r5 F15).
        let outbound_entry = {
            let entry = outbound_w.read().unwrap().get(&sid).cloned();
            if let Some(entry) = &entry {
                session_w.with_commit(|_| entry.closed.store(true, Ordering::Release));
            }
            entry
        };
        let exited = HolderMessage {
            msg_type: "status".into(),
            session_id: sid.clone(),
            status: "exited".into(),
            exit_code,
            attempt: instance_attempt,
            ..Default::default()
        };
        // F15 (codex r3): a FULL staging queue must not push the verdict
        // past the session's still-queued output via a direct broadcast —
        // wait (outside every commit) for a slot; only past the deadline
        // fall back to the direct broadcast (the verdict must never be
        // lost, and by then the sender's starvation windows are the only
        // thing left draining).
        let mut staged = false;
        let stage_deadline = std::time::Instant::now() + EXITED_STAGE_DEADLINE;
        if let Some(entry) = outbound_entry {
            loop {
                if entry
                    .tx
                    .try_send(StagedMsg::Terminal(exited.clone()))
                    .is_ok()
                {
                    staged = true;
                    break;
                }
                if std::time::Instant::now() >= stage_deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        // F15-2 (codex r6): hold the routing entry until the sender has
        // flushed PAST the verdict — removing it earlier would let a fresh
        // request's "not found" error direct-send past the old FIFO's
        // still-draining output. Timeout keeps teardown bounded (residual
        // window recorded as a known limitation).
        if staged && drained_rx.recv_timeout(EXITED_STAGE_DEADLINE).is_err() {
            tracing::warn!(
                session_id = %sid,
                "holder: exit verdict staged but the wire queue did not drain in time"
            );
        }
        if !staged {
            broadcast(&conns_w, &exited);
        }
        push_recently_exited(&recently_exited_w, &sid, exit_code);
        // r2 R10: the session's V2 admission state (queue slots, terminal
        // rings, generation histories) dies with it — without this the
        // emitter tables accumulated for the holder process's lifetime.
        emitter_w.remove_session(&sid);
        // Sessions table FIRST: fresh snapshot/resize dispatch for the dying
        // sid must stop before its FIFO goes away (they drop results for
        // FIFO-less sessions anyway, but no new request should even start).
        sessions_w.write().unwrap().remove(&sid);
        // Staging removal LAST: the read loop's sender clone is already
        // dropped (handshake), so this closes the channel — the sender
        // drains everything still queued (the staged verdict included) and
        // exits. A sid re-create before that simply installs a NEW channel;
        // the old sender keeps draining its own.
        outbound_w.write().unwrap().remove(&sid);
        // Compare-and-delete under ONE write lock: if a newer create
        // re-used the sid while this instance was dying, its attempt entry
        // must survive ours — and the check and the delete must not interleave
        // with that newer create's insert.
        {
            let mut attempts = attempts_w.write().unwrap();
            if attempts.get(&sid) == Some(&instance_attempt) {
                attempts.remove(&sid);
            }
        }
        names_w.write().unwrap().remove(&sid);
        // Codex round 3 hygiene: the exited session's per-connection credit
        // pools would otherwise accumulate for the life of each connection.
        {
            let map = conns_w.read().unwrap();
            for conn in map.values() {
                conn.remove_session_credits(&sid);
            }
        }
        // Codex round 4: its stall marks go with it.
        stalls_w.lock().unwrap().retain(|(_, s)| *s != sid);
        session_w.close();
    });
}

fn do_input(msg: &HolderMessage, sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>) {
    // Clone Arc under a brief read lock, then release before write_input().
    // write_input() writes to the child's stdin pipe and can block if the
    // pipe buffer is full (e.g. conhost.exe not consuming fast enough);
    // holding sessions.read() during that block would stall do_create()'s
    // sessions.write() and wedge session creation for all connections.
    let session = sessions.read().unwrap().get(&msg.session_id).cloned();
    match session {
        Some(session) => {
            if let Err(e) = session.write_input(msg.data.as_bytes()) {
                // Previously dropped silently with `let _ = ...`. A stdin pipe
                // that refuses bytes is how "attached but cannot type" surfaces
                // — log loudly so the next stuck-session diagnosis can find it.
                tracing::warn!(
                    session_id = %msg.session_id,
                    bytes = msg.data.len(),
                    error = %e,
                    "pty write_input failed; input dropped"
                );
            }
        }
        None => {
            tracing::debug!(
                session_id = %msg.session_id,
                "do_input: no such session (already exited or not yet created)"
            );
        }
    }
}

/// Record a browser-set display name for a live session (HOLDER 1.4.0+).
/// Fired from the transport after a signed rename ack, and at create time
/// via `create`. Unknown/exited ids are ignored: omtc deliberately does not
/// cross-check session ownership (see session_rename module docs), but a
/// name for a session the holder does not hold would never be cleaned up.
/// (Not perfectly atomic: a rename racing a session exit in the window
/// between the liveness check and the insert can leave one entry behind —
/// keyed by a never-reused UUID, freed at holder exit. Display-only.)
fn do_set_name(
    msg: &HolderMessage,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    names: &Arc<RwLock<HashMap<String, String>>>,
) {
    if msg.name.is_empty() {
        return;
    }
    if !sessions.read().unwrap().contains_key(&msg.session_id) {
        tracing::debug!(
            session_id = %msg.session_id,
            "set_name: no such live session, ignored"
        );
        return;
    }
    names
        .write()
        .unwrap()
        .insert(msg.session_id.clone(), msg.name.clone());
}

fn do_resize(
    msg: &HolderMessage,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    _conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    outbound: &SessionOutboundMap,
) {
    if msg.cols <= 0 || msg.rows <= 0 {
        return;
    }
    let (Ok(cols), Ok(rows)) = (u16::try_from(msg.cols), u16::try_from(msg.rows)) else {
        return;
    };
    // Clone Arc first — resize() takes CONSOLE_LOCK and on Windows calls
    // AttachConsole/SetConsoleScreenBufferSize which can block.
    let session = sessions.read().unwrap().get(&msg.session_id).cloned();
    if let Some(session) = session {
        // C1.1 (codex r4 F14): the geometry change AND its confirmation
        // enqueue are ONE commit. With the enqueue merely following the
        // resize, two connections could interleave resize(A)→resize(B)→
        // confirm(B)→confirm(A) and roll the viewer's newest geometry
        // back; inside one commit the FIFO order IS the commit order. The
        // enqueue stays a short try_send (F10 — never a capacity wait
        // under the lock); a full queue drops the confirmation (a
        // best-effort re-anchor — the next snapshot's trailing geometry
        // report re-anchors anyway).
        session.with_commit(|s| match s.resize_under_commit(cols, rows) {
            Ok((applied_cols, applied_rows)) => {
                let confirm = HolderMessage {
                    msg_type: "resize".into(),
                    session_id: msg.session_id.clone(),
                    cols: i32::from(applied_cols),
                    rows: i32::from(applied_rows),
                    ..Default::default()
                };
                let stage = outbound.read().unwrap().get(&msg.session_id).cloned();
                match stage {
                    Some(entry) => {
                        // The verdict claimed the queue tail: a confirm for
                        // the dying session would enqueue behind it — skip.
                        if entry.closed.load(Ordering::Acquire) {
                            return;
                        }
                        if entry.tx.try_send(StagedMsg::Broadcast(confirm)).is_err() {
                            tracing::debug!(
                                session_id = %msg.session_id,
                                "resize confirmation dropped: session wire queue full"
                            );
                        }
                    }
                    // No staging entry: either teardown already removed
                    // it, or the create is still mid-install (sessions is
                    // published before the outbound entry — a cross-conn
                    // resize can observe that window). Either way a direct
                    // broadcast could bypass the tail claim (codex r6/r7
                    // F15), so suppress the confirm — a best-effort
                    // re-anchor; the next snapshot re-anchors geometry.
                    None => {
                        tracing::debug!(
                            session_id = %msg.session_id,
                            "resize confirmation suppressed: session wire queue already torn down"
                        );
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    session_id = %msg.session_id,
                    cols,
                    rows,
                    error = %error,
                    "PTY resize failed; confirmation suppressed"
                )
            }
        });
    }
}

fn do_kill(
    msg: &HolderMessage,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    lp: &LastPageShared,
) {
    // Clone Arc first — kill() grabs the child Mutex which may contend.
    let session = sessions.read().unwrap().get(&msg.session_id).cloned();
    if let Some(session) = session {
        if msg.purge_last_page {
            // Latch BEFORE the signal (design review F10) and under the
            // write lock (codex P1-2): from here on the wait thread's
            // final capture and any in-flight periodic flush refuse to
            // write — a delete must never be resurrected.
            last_page_purge(&session, lp);
        }
        session.kill();
    } else if msg.purge_last_page {
        // Dead sid (row already gone server-side): just drop the cache.
        let _ = crate::last_page::delete_page(&lp.dir, &msg.session_id);
    }
}

fn do_list(
    msg: &HolderMessage,
    conn_id: usize,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    recently_exited: &Arc<RwLock<VecDeque<ExitRecord>>>,
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    names: &Arc<RwLock<HashMap<String, String>>>,
) {
    // Clone Arc refs under the brief read lock, then release before building
    // SessionInfo: text_preview() touches the vt mutex and (on unix) the
    // detail pass reads /proc — holding sessions.read() through that would
    // stall do_create()'s write lock.
    let session_refs: Vec<Arc<PtySession>> = sessions.read().unwrap().values().cloned().collect();
    // Snapshot the (tiny) name map up front so no lock is held across the
    // /proc scan below.
    let name_by_id = names.read().unwrap().clone();
    let infos: Vec<SessionInfo> = if msg.detail {
        // One /proc pass for all sessions (a per-session scan is
        // O(sessions × processes)).
        #[cfg(unix)]
        let cmdlines = crate::pty::newest_session_cmdlines(
            &session_refs.iter().map(|s| s.pid()).collect::<Vec<u32>>(),
        );
        session_refs
            .iter()
            .map(|s| SessionInfo {
                id: s.id().to_string(),
                cmd: s.cmd().to_string(),
                running: s.is_running(),
                pid: s.pid(),
                #[cfg(unix)]
                cmdline: cmdlines.get(&s.pid()).cloned().unwrap_or_default(),
                #[cfg(not(unix))]
                cmdline: String::new(),
                preview: s.text_preview(),
                #[cfg(unix)]
                tty: s.pty_name(),
                #[cfg(not(unix))]
                tty: String::new(),
                name: name_by_id.get(s.id()).cloned().unwrap_or_default(),
            })
            .collect()
    } else {
        // Fast path — identical to pre-1.2.0 output; used by the transport's
        // claim/reconcile lists on every reconnect.
        session_refs
            .iter()
            .map(|s| SessionInfo {
                id: s.id().to_string(),
                cmd: s.cmd().to_string(),
                running: s.is_running(),
                pid: s.pid(),
                cmdline: String::new(),
                preview: String::new(),
                tty: String::new(),
                name: name_by_id.get(s.id()).cloned().unwrap_or_default(),
            })
            .collect()
    };

    // Read-side filter is defence-in-depth: the LRU is also pruned at push time
    // in push_recently_exited. We intentionally don't prune on read here to avoid
    // taking a write lock on every do_list — entries past the TTL are bounded
    // (max 100) and dropped on the next push.
    let cutoff = Utc::now() - Duration::minutes(RECENTLY_EXITED_TTL_MIN);
    let exits: Vec<ExitRecord> = recently_exited
        .read()
        .unwrap()
        .iter()
        .filter(|e| e.exited_at >= cutoff)
        .cloned()
        .collect();

    tracing::debug!(
        "do_list: conn_id={} sessions={} recently_exited={}",
        conn_id,
        infos.len(),
        exits.len()
    );
    // Clone the Arc to release conns read lock before sending.
    // Holding conns.read() during conn.send() can block the accept loop's
    // conns.write() if the send stalls on a congested channel.
    let conn = conns.read().unwrap().get(&conn_id).cloned();
    if let Some(conn) = conn {
        let ok = conn.send(&HolderMessage {
            msg_type: "list_result".into(),
            sessions: infos,
            recently_exited: exits,
            ..Default::default()
        });
        tracing::debug!("do_list: conn_id={} send={}", conn_id, ok);
    } else {
        tracing::debug!("do_list: conn_id={} NOT FOUND in conns", conn_id);
    }
}

fn do_snapshot(
    msg: &HolderMessage,
    conn_id: usize,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    outbound: &SessionOutboundMap,
    lp: &LastPageShared,
) {
    let conn = match conns.read().unwrap().get(&conn_id) {
        Some(c) => c.clone(),
        None => return,
    };

    let session = match sessions.read().unwrap().get(&msg.session_id) {
        Some(s) => s.clone(),
        None => {
            // F15 (codex r5): a DYING session may still be draining its
            // FIFO — queue the error behind its verdict instead of racing
            // it to the connection (omtc converts this error into an
            // exited status for the browser, which must not overtake the
            // session's final output). Full queue drops it, as before.
            let error = HolderMessage {
                msg_type: "error".into(),
                session_id: msg.session_id.clone(),
                message: "session not found".into(),
                ..Default::default()
            };
            match outbound.read().unwrap().get(&msg.session_id) {
                Some(entry) => {
                    // Dying session: the error rides the FIFO behind the
                    // verdict (full queue drops it, as before).
                    let _ = entry.tx.try_send(StagedMsg::To(conn_id, error));
                }
                None => {
                    // No entry: the waiter held the entry until the sender
                    // flushed PAST the verdict (drain handshake), so the
                    // old FIFO is empty — a direct send cannot overtake
                    // anything. (Timeout-warned teardowns excepted — known
                    // limitation.)
                    drop(error);
                    // Fully-dead sid → last-page cache (feature train
                    // 2026-10). Misses carry DISTINCT codes (never
                    // "session not found": the relay would translate that
                    // into status=exited and rewrite a lost session's
                    // history while tearing down the fresh handshake —
                    // design review F4).
                    let reply = if !lp.policy.enabled {
                        HolderMessage {
                            msg_type: "error".into(),
                            session_id: msg.session_id.clone(),
                            message: "last_page_disabled".into(),
                            ..Default::default()
                        }
                    } else {
                        match crate::last_page::read_page(&lp.dir, &msg.session_id, lp.policy.ttl) {
                            crate::last_page::ReadOutcome::Hit(rec) => HolderMessage {
                                msg_type: "snapshot_result".into(),
                                session_id: msg.session_id.clone(),
                                data: rec.data_b64,
                                cols: rec.cols as i32,
                                rows: rec.rows as i32,
                                cached: true,
                                captured_at_unix: rec.captured_at_unix,
                                ..Default::default()
                            },
                            crate::last_page::ReadOutcome::Absent => HolderMessage {
                                msg_type: "error".into(),
                                session_id: msg.session_id.clone(),
                                message: "last_page_absent".into(),
                                ..Default::default()
                            },
                            crate::last_page::ReadOutcome::Expired => HolderMessage {
                                msg_type: "error".into(),
                                session_id: msg.session_id.clone(),
                                message: "last_page_expired".into(),
                                ..Default::default()
                            },
                            crate::last_page::ReadOutcome::Corrupt(_) => HolderMessage {
                                msg_type: "error".into(),
                                session_id: msg.session_id.clone(),
                                message: "last_page_corrupt".into(),
                                ..Default::default()
                            },
                        }
                    };
                    let _ = conn.send(&reply);
                }
            }
            return;
        }
    };

    let max = if msg.max_bytes > 0 {
        msg.max_bytes as usize
    } else {
        0
    };
    // C1.1/C1.2 (gitea#8 M2, codex review F1+F10): the FINAL sample, its
    // geometry, and the snapshot_result STAGING enqueue happen inside ONE
    // commit — an output frame committed after these bytes lands behind
    // them in the session's wire-order FIFO (total order, F1), while the
    // enqueue is a short try_send: a full staging queue is retried OUTSIDE
    // the lock under the end-to-end snapshot deadline (F10 — no capacity
    // wait under the commit). The blank-heal side effects also run outside
    // the lock; the post-heal re-sample re-enters the same structure. The
    // snapshot byte stream already includes a trailing cursor CUP from
    // normalized_vt_snapshot(); geometry is reported at the exact commit
    // the bytes were sampled.
    let style_mode = load_snapshot_style_mode();
    // F15 (codex r3): a MISSING staging entry means the session is being
    // torn down (its FIFO is gone or going). There is no order left to
    // protect AND no safe send: a direct unicast would overtake the dead
    // FIFO's still-queued output frames. Drop the result — the exited
    // verdict behind those frames supersedes it anyway.
    let stage = outbound.read().unwrap().get(&msg.session_id).cloned();
    if stage.is_none() {
        tracing::debug!(
            session_id = %msg.session_id,
            "snapshot_result dropped: session wire queue already torn down"
        );
        return;
    }
    let deadline = std::time::Instant::now() + SNAPSHOT_ENQUEUE_DEADLINE;
    // Ship one sampled payload as a UNICAST to the asking connection via
    // the session FIFO (short try_send — the enqueue never waits under the
    // commit). `false` = staging full, retry outside the lock; after the
    // deadline the result is dropped loudly (the viewer's refresh watchdog
    // retries) — never a silent reorder (F10/F16).
    let ship = |s: &PtySession, data: Vec<u8>| -> bool {
        // The verdict claimed the queue tail: this snapshot (which may have
        // raced the exit holding an older clone) must NOT enqueue behind
        // it — drop, the verdict supersedes the answer (codex r5 F15).
        if let Some(entry) = &stage
            && entry.closed.load(Ordering::Acquire)
        {
            tracing::debug!(
                session_id = %msg.session_id,
                "snapshot_result dropped: exit verdict already claimed the queue tail"
            );
            return true;
        }
        let (cols, rows) = s.size_under_commit();
        let result = HolderMessage {
            msg_type: "snapshot_result".into(),
            session_id: msg.session_id.clone(),
            data: STANDARD.encode(&data),
            cols: cols as i32,
            rows: rows as i32,
            // Issue #8 fix: sampled under this same commit — the trailing
            // confirmation lets the receiver verify its post-replay state.
            modes: s.snapshot_modes_under_commit(),
            ..Default::default()
        };
        match &stage {
            Some(entry) => match entry.tx.try_send(StagedMsg::To(conn_id, result)) {
                Ok(()) => true,
                Err(_) => {
                    if std::time::Instant::now() >= deadline {
                        tracing::warn!(
                            session_id = %msg.session_id,
                            "snapshot_result dropped: session wire queue stuck past the deadline"
                        );
                        return true; // terminal: budget spent
                    }
                    false // retry outside the commit
                }
            },
            // Unreachable: dropped above when absent.
            None => true,
        }
    };
    let mut heal_attempted = false;
    loop {
        enum Step {
            Done,
            NeedsHeal,
            Retry,
        }
        let step = session.with_commit(|s| {
            let data = s.sample_under_commit(max, style_mode);
            if !heal_attempted
                && (data.is_empty() || crate::pty::normalized_snapshot_is_structurally_blank(&data))
                && s.blank_heal_allowed()
            {
                return Step::NeedsHeal;
            }
            if ship(s, data) {
                Step::Done
            } else {
                Step::Retry
            }
        });
        match step {
            Step::Done => return,
            // Outside the commit: the heal's poll loop never stalls the
            // output loop. The in-lock check was PURE (no cooldown
            // consumed — codex F11); the heal below consumes it once.
            // A test hook may supply the healed bytes to ship verbatim;
            // the real path returns None and the next iteration re-samples
            // in a fresh commit (a still-blank screen after a failed heal
            // ships as-is — the legacy behavior).
            Step::NeedsHeal => {
                heal_attempted = true;
                if let Some(healed) = session.run_blank_heal_side_effects(max, style_mode) {
                    loop {
                        let done = session.with_commit(|s| ship(s, healed.clone()));
                        if done {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
            // Staging full: wait OUTSIDE the commit and retry in a fresh
            // commit (fresh sample — the budget still counts down).
            Step::Retry => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
}

#[cfg(unix)]
/// End-to-end budget for reaching a safe boundary before the transaction
/// fails (C2.1: an unreachable boundary is a FAILED recovery — no unsafe
/// partial may ship). Generous against chatty TUI redraws.
const SNAPSHOT_V2_BOUNDARY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// Snapshot V2 transaction path (gitea#8, M3): the holder's side of the
/// first-request negotiation — a refresh carrying SnapshotRequestV2 is
/// answered with a V2 transaction (BEGIN/CHUNK*/END frames as
/// `snapshot_v2` messages through the session's wire-order FIFO) instead
/// of the legacy snapshot_result. Admission goes through the K=2/Q=8
/// emitter; sampling waits for the tracker's safe boundary (mid-block
/// cut); the encoder folds the tracker axes into BEGIN (full stays off —
/// kind + N12 own that gate this milestone).
///
/// Lifecycle invariants (codex M3 review F03/F04/F12/F13/F14):
/// - ONE worker per admitted task. `Resumed` (an idempotent hit on the
///   running task) NEVER spawns; the worker re-checks ownership
///   (in_flight_task) at every phase boundary — a replacement or a
///   generation turnover cancels the old worker without shipping.
/// - The sampling commit ALSO stages the BEGIN anchor (closed check +
///   bounded try_send under the lock): every output block committing
///   after it enqueues BEHIND the transaction, so post-S output can
///   never overtake the snapshot on the wire.
/// - Each transaction runs under ONE absolute deadline (boundary wait +
///   frame enqueue); the first delivery failure terminates it.
/// - A pre-BEGIN refusal (capacity, already-completed, malformed) still
///   carries a LEGAL snapshot_id — the wire validator rejects empty ones.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn do_snapshot_v2(
    msg: &HolderMessage,
    conn_id: usize,
    sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    outbound: &SessionOutboundMap,
    emitter: &Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    holder_gen: &[u8; omt_common::snapshot_v2::HOLDER_GEN_LEN],
    lp: &LastPageShared,
) {
    use omt_common::proto::v3::SnapshotRequestV2;
    use prost::Message as _;

    // --- decode + validate the forwarded request -------------------------
    let Some(req_b64) = msg.snapshot_v2_req.as_ref() else {
        return;
    };
    // F13: every control reply below ships OFF this connection's read
    // loop — the bounded enqueue retry may wait out its deadline and must
    // not stall input/resize/credit traffic.
    let ship_control = |frame: omt_common::proto::v3::SnapshotFrameV2| {
        let outbound = outbound.clone();
        let sid = msg.session_id.clone();
        // Control replies may fire before any session lookup (garbage
        // requests) — with a session the send rides its commit (R11);
        // without one there is no exit-claim boundary to race.
        let session = sessions.read().unwrap().get(&msg.session_id).cloned();
        std::thread::spawn(move || {
            if let Some(session) = session {
                ship_v2_frame(
                    &outbound,
                    &session,
                    &sid,
                    conn_id,
                    frame,
                    std::time::Instant::now() + SNAPSHOT_ENQUEUE_DEADLINE,
                    None, // control reply: no task token to re-validate
                );
            } else {
                ship_v2_frame_sessionless(
                    &outbound,
                    &sid,
                    conn_id,
                    frame,
                    std::time::Instant::now() + SNAPSHOT_ENQUEUE_DEADLINE,
                );
            }
        });
    };
    // r2 R13: refusals come in two layers. A request that DECODED with a
    // usable identity gets a full-identity ABORT (the viewer can
    // correlate it; the frame validates). A request that did not even
    // decode carries no identity the viewer could match — an
    // empty-identity ABORT frame is uncalled-for traffic, so it is
    // logged and dropped instead.
    let identity_abort = |req: &SnapshotRequestV2, reason: &str| {
        let mut identity = v2_identity(
            &msg.session_id,
            &req.viewer_id,
            &req.viewer_conn_gen,
            &req.req_id,
            &msg.source_id,
            holder_gen,
        );
        // F14: a refused request still names a LEGAL transaction id —
        // the wire validator rejects empty snapshot_ids.
        identity.snapshot_id = crate::snapshot_v2_emitter::fresh_snapshot_id().to_vec();
        ship_control(crate::snapshot_v2_emitter::abort_frame(identity, reason));
    };
    let req_bytes = match base64::engine::general_purpose::STANDARD.decode(req_b64) {
        Ok(bytes) => bytes,
        Err(_) => {
            tracing::debug!(
                session_id = %msg.session_id,
                "snapshot_v2: undecodable request dropped (no identity to correlate)"
            );
            return;
        }
    };
    let req = match SnapshotRequestV2::decode(req_bytes.as_slice()) {
        Ok(req) => req,
        Err(_) => {
            tracing::debug!(
                session_id = %msg.session_id,
                "snapshot_v2: unparseable request dropped (no identity to correlate)"
            );
            return;
        }
    };
    // r4 F11: identity legality comes FIRST — a bad version under an
    // unlawful identity must drop, not answer with an ABORT frame the
    // validator itself rejects (empty viewer_id + wrong version used to
    // take the version branch and build exactly that).
    if req.viewer_id.len() != omt_common::snapshot_v2::VIEWER_ID_LEN
        || req.viewer_conn_gen.len() != omt_common::snapshot_v2::CONN_GEN_LEN
        || req.req_id.len() != omt_common::snapshot_v2::REQ_ID_LEN
    {
        // r3 N10: a decodable request with an UNLAWFUL identity cannot be
        // correlated — an identity-bearing ABORT would fail the wire
        // validator itself. Log and drop.
        tracing::debug!(
            session_id = %msg.session_id,
            "snapshot_v2: lawful-shape check failed (dropped, no valid identity)"
        );
        return;
    }
    if req.version != omt_common::snapshot_v2::SNAPSHOT_V2_VERSION {
        identity_abort(&req, "bad-request-version");
        return;
    }

    // --- session + staging checks (same teardown rules as legacy) --------
    let Some(session) = sessions.read().unwrap().get(&msg.session_id).cloned() else {
        // Reuse the legacy not-found shape: the error rides the dying
        // session's FIFO when one exists (F15 ordering).
        let error = HolderMessage {
            msg_type: "error".into(),
            session_id: msg.session_id.clone(),
            message: "session not found".into(),
            ..Default::default()
        };
        match outbound.read().unwrap().get(&msg.session_id) {
            Some(entry) => {
                let _ = entry.tx.try_send(StagedMsg::To(conn_id, error));
            }
            None => {
                // Fully-dead sid → last-page cache, answered LEGACY (the
                // V2 emitter substrate died with the session; design
                // review F2: a cached page cannot reconstruct V2 BEGIN
                // modes/identity, so the dead path is legacy-only and the
                // browser's V2 client falls back to the legacy replay).
                drop(error);
                let reply = if !lp.policy.enabled {
                    HolderMessage {
                        msg_type: "error".into(),
                        session_id: msg.session_id.clone(),
                        message: "last_page_disabled".into(),
                        ..Default::default()
                    }
                } else {
                    match crate::last_page::read_page(&lp.dir, &msg.session_id, lp.policy.ttl) {
                        crate::last_page::ReadOutcome::Hit(rec) => HolderMessage {
                            msg_type: "snapshot_result".into(),
                            session_id: msg.session_id.clone(),
                            data: rec.data_b64,
                            cols: rec.cols as i32,
                            rows: rec.rows as i32,
                            cached: true,
                            captured_at_unix: rec.captured_at_unix,
                            ..Default::default()
                        },
                        crate::last_page::ReadOutcome::Absent => HolderMessage {
                            msg_type: "error".into(),
                            session_id: msg.session_id.clone(),
                            message: "last_page_absent".into(),
                            ..Default::default()
                        },
                        crate::last_page::ReadOutcome::Expired => HolderMessage {
                            msg_type: "error".into(),
                            session_id: msg.session_id.clone(),
                            message: "last_page_expired".into(),
                            ..Default::default()
                        },
                        crate::last_page::ReadOutcome::Corrupt(_) => HolderMessage {
                            msg_type: "error".into(),
                            session_id: msg.session_id.clone(),
                            message: "last_page_corrupt".into(),
                            ..Default::default()
                        },
                    }
                };
                let _ = conns_send(conns, conn_id, &reply);
            }
        }
        return;
    };
    if outbound.read().unwrap().get(&msg.session_id).is_none() {
        tracing::debug!(
            session_id = %msg.session_id,
            "snapshot_v2 dropped: session wire queue already torn down"
        );
        return;
    }

    // --- admission through the emitter (F10: the request's OWN context) --
    let max = if msg.max_bytes > 0 {
        msg.max_bytes as usize
    } else {
        usize::MAX
    };
    match emitter.submit(
        &msg.session_id,
        &req.viewer_id,
        &req.viewer_conn_gen,
        &req.req_id,
        conn_id,
        &msg.source_id,
        max,
    ) {
        crate::snapshot_v2_emitter::SubmitOutcome::Started
        | crate::snapshot_v2_emitter::SubmitOutcome::ReplacedWaiting => {
            // This thread OWNS the task: run it off the connection's read
            // loop (the safe-point wait can block for the boundary
            // deadline — the conn must keep serving input/resize).
            let outbound = outbound.clone();
            let emitter = emitter.clone();
            let sid = msg.session_id.clone();
            let holder_gen = *holder_gen;
            let viewer = req.viewer_id.clone();
            let conn_gen = req.viewer_conn_gen.clone();
            let req_id = req.req_id.clone();
            std::thread::spawn(move || {
                run_v2_transaction(
                    &sid,
                    viewer,
                    conn_gen,
                    req_id,
                    &session,
                    &outbound,
                    &emitter,
                    &holder_gen,
                );
            });
        }
        // F04: the task is already running under a worker — the duplicate
        // is an idempotent hit, NOT a second execution permit.
        crate::snapshot_v2_emitter::SubmitOutcome::Resumed => {}
        crate::snapshot_v2_emitter::SubmitOutcome::AlreadyCompleted { snapshot_id } => {
            // The transaction ended earlier in this identity generation;
            // answer with an ABORT carrying the ORIGINAL id so the viewer
            // can correlate (a full replay of ended content is M4 state).
            let mut identity = v2_identity(
                &msg.session_id,
                &req.viewer_id,
                &req.viewer_conn_gen,
                &req.req_id,
                &msg.source_id,
                holder_gen,
            );
            identity.snapshot_id = snapshot_id.to_vec();
            ship_control(crate::snapshot_v2_emitter::abort_frame(
                identity,
                "already-completed",
            ));
        }
        crate::snapshot_v2_emitter::SubmitOutcome::RejectedCapacity => {
            let mut identity = v2_identity(
                &msg.session_id,
                &req.viewer_id,
                &req.viewer_conn_gen,
                &req.req_id,
                &msg.source_id,
                holder_gen,
            );
            // F14: a legal id on refusals (see verdict_abort).
            identity.snapshot_id = crate::snapshot_v2_emitter::fresh_snapshot_id().to_vec();
            ship_control(crate::snapshot_v2_emitter::abort_frame(
                identity, "capacity",
            ));
        }
        // r2 R09: a superceded generation's straggler gets an explicit
        // refusal naming ITS identity — the live generation is untouched.
        crate::snapshot_v2_emitter::SubmitOutcome::RejectedStaleGeneration => {
            let mut identity = v2_identity(
                &msg.session_id,
                &req.viewer_id,
                &req.viewer_conn_gen,
                &req.req_id,
                &msg.source_id,
                holder_gen,
            );
            identity.snapshot_id = crate::snapshot_v2_emitter::fresh_snapshot_id().to_vec();
            ship_control(crate::snapshot_v2_emitter::abort_frame(
                identity,
                "stale-generation",
            ));
        }
        // A duplicate still waiting (or the queue) keeps its idempotent
        // answer: the QUEUED descriptor is promoted when the running task
        // completes — nothing to do on this connection.
        crate::snapshot_v2_emitter::SubmitOutcome::QueuedBehindInFlight => {}
    }
}

#[cfg(unix)]
/// Build the wire identity for a V2 transaction.
fn v2_identity(
    sid: &str,
    viewer_id: &[u8],
    viewer_conn_gen: &[u8],
    req_id: &[u8],
    source_id_b64: &str,
    holder_gen: &[u8; omt_common::snapshot_v2::HOLDER_GEN_LEN],
) -> omt_common::proto::v3::SnapshotIdentityV2 {
    let source_id = base64::engine::general_purpose::STANDARD
        .decode(source_id_b64)
        .unwrap_or_default();
    omt_common::proto::v3::SnapshotIdentityV2 {
        sid: sid.to_string(),
        viewer_id: viewer_id.to_vec(),
        viewer_conn_gen: viewer_conn_gen.to_vec(),
        source_id,
        holder_gen: holder_gen.to_vec(),
        req_id: req_id.to_vec(),
        snapshot_id: Vec::new(),
    }
}

#[cfg(unix)]
/// Best-effort direct send when no staging entry exists (mirrors the
/// legacy not-found path's no-entry branch).
fn conns_send(
    conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    conn_id: usize,
    msg: &HolderMessage,
) -> bool {
    let target = conns.read().unwrap().get(&conn_id).cloned();
    target.is_some_and(|conn| conn.send(msg))
}

#[cfg(unix)]
/// Encode one V2 frame as a `snapshot_v2` HolderMessage. F13: the retry
/// window ends at the caller's ABSOLUTE transaction deadline (never a
/// fresh 2s per frame), and the result says whether the frame was
/// delivered — the first false TERMINATES the transaction.
fn ship_v2_frame(
    outbound: &SessionOutboundMap,
    session: &Arc<PtySession>,
    sid: &str,
    conn_id: usize,
    frame: omt_common::proto::v3::SnapshotFrameV2,
    deadline: std::time::Instant,
    ownership: Option<&V2Ownership>,
) -> bool {
    use prost::Message as _;
    let payload = frame.encode_to_vec();
    let msg = HolderMessage {
        msg_type: "snapshot_v2".into(),
        session_id: sid.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(&payload),
        ..Default::default()
    };
    // The session's commit lock is ALSO the exit-claim boundary: the
    // wait thread sets `closed` and stages the verdict under it, so the
    // closed check and the try_send below run ATOMICALLY against that
    // claim (r2 R11 — the old outside-the-lock check could let a frame
    // slip past an already-staged exited verdict). Capacity waits stay
    // OUTSIDE the lock (bounded by the deadline).
    loop {
        // r2 R12: an expired deadline refuses even when the queue has
        // room — a transaction that lost its ordering window must not
        // ship late frames just because capacity appeared.
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                session_id = %sid,
                "snapshot_v2 frame past the transaction deadline (refused)"
            );
            return false;
        }
        let Some(entry) = outbound.read().unwrap().get(sid).cloned() else {
            return false; // teardown: nothing left to order against
        };
        let sent = session.with_commit(|_| {
            // r4 F08: the deadline re-check belongs INSIDE the enqueue's
            // critical section — a worker that passed the loop-head check
            // and then waited for the commit must not stage a frame of an
            // already-expired transaction (the probe got a lone BEGIN
            // this way).
            if std::time::Instant::now() >= deadline {
                return false;
            }
            if entry.closed.load(Ordering::Acquire) {
                return false; // exit verdict claimed the tail
            }
            // r3 N04 + r5 R9 (codex r4 F10 closed): the token check and
            // the try_send share the EMITTER's table lock (guard_send) —
            // submit() runs under the same lock, so a replacement can no
            // longer interleave a fresh task between the check and the
            // send. Lock order stays commit → emitter (the guard only
            // ever runs inside this session commit).
            match ownership {
                Some(own) => own
                    .emitter
                    .guard_send(
                        &own.sid,
                        &own.viewer_id,
                        &own.viewer_conn_gen,
                        &own.req_id,
                        &own.snapshot_id,
                        || {
                            // r6 F04: the LAST blocking acquisition is the
                            // emitter table lock inside guard_send — the
                            // deadline re-check belongs HERE, after it.
                            if std::time::Instant::now() >= deadline {
                                return false;
                            }
                            entry
                                .tx
                                .try_send(StagedMsg::To(conn_id, msg.clone()))
                                .is_ok()
                        },
                    )
                    .unwrap_or(false),
                None => entry
                    .tx
                    .try_send(StagedMsg::To(conn_id, msg.clone()))
                    .is_ok(),
            }
        });
        if sent {
            return true;
        }
        if entry.closed.load(Ordering::Acquire) {
            return false; // the commit-atomic check said no
        }
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                session_id = %sid,
                "snapshot_v2 frame undeliverable past the transaction deadline"
            );
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(unix)]
/// The sessionless control-send shape: used only before any session
/// exists for the sid (undecodable requests) — no commit boundary to
/// race, no exit claim possible.
fn ship_v2_frame_sessionless(
    outbound: &SessionOutboundMap,
    sid: &str,
    conn_id: usize,
    frame: omt_common::proto::v3::SnapshotFrameV2,
    deadline: std::time::Instant,
) -> bool {
    use prost::Message as _;
    let payload = frame.encode_to_vec();
    let msg = HolderMessage {
        msg_type: "snapshot_v2".into(),
        session_id: sid.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(&payload),
        ..Default::default()
    };
    loop {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        let Some(entry) = outbound.read().unwrap().get(sid).cloned() else {
            return false;
        };
        if entry.closed.load(Ordering::Acquire) {
            return false;
        }
        if entry
            .tx
            .try_send(StagedMsg::To(conn_id, msg.clone()))
            .is_ok()
        {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The worker's ownership guard (r3 N04): a live check against the
/// emitter's CURRENT task token — cancellation by replacement or
/// generation turnover makes it false, and every frame send re-validates
/// it inside the send's critical section.
struct V2Ownership {
    emitter: Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    sid: String,
    viewer_id: Vec<u8>,
    viewer_conn_gen: Vec<u8>,
    req_id: Vec<u8>,
    snapshot_id: [u8; omt_common::snapshot_v2::SNAPSHOT_ID_LEN],
}

impl V2Ownership {
    #[cfg_attr(not(unix), allow(dead_code))] // constructed by the unix V2 worker only
    fn of(
        emitter: &Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
        task: &crate::snapshot_v2_emitter::PromotedTask,
        sid: &str,
    ) -> Self {
        Self {
            emitter: emitter.clone(),
            sid: sid.to_string(),
            viewer_id: task.viewer_id.clone(),
            viewer_conn_gen: task.viewer_conn_gen.clone(),
            req_id: task.req_id.clone(),
            snapshot_id: task.snapshot_id,
        }
    }

    fn still_owned(&self) -> bool {
        self.emitter
            .in_flight_task(
                &self.sid,
                &self.viewer_id,
                &self.viewer_conn_gen,
                &self.req_id,
            )
            .is_some_and(|t| t.snapshot_id == self.snapshot_id)
    }
}

#[cfg(unix)]
/// One transaction step's outcome from inside the sampling commit.
enum V2Step {
    /// Sampled, encoded, marked, BEGIN anchored in the FIFO — ship the
    /// remaining frames (frames[1..]).
    Ship(crate::snapshot_v2_emitter::PartialSnapshot),
    /// The transaction fails for `reason` (encode refusal etc.) — ship an
    /// ABORT, free the slot.
    Fail(String),
    /// Ownership was lost (replaced / generation turnover) — stop
    /// silently; the new owner runs the task (F04).
    Lost,
}

#[cfg(unix)]
/// Total budget for ONE transaction (F13, codex M3 review): boundary wait
/// plus frame enqueue share a single absolute deadline measured from the
/// task's admission — a stalled queue can no longer refresh the budget
/// per frame.
const SNAPSHOT_V2_TX_DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);

#[cfg(unix)]
/// Run ONE admitted V2 transaction to its terminal frame, then drain any
/// promotion the completion produced (each promoted descriptor is a full
/// transaction of its own context — F10).
#[allow(clippy::too_many_arguments)]
fn run_v2_transaction(
    sid: &str,
    viewer: Vec<u8>,
    conn_gen: Vec<u8>,
    req_id: Vec<u8>,
    session: &Arc<PtySession>,
    outbound: &SessionOutboundMap,
    emitter: &Arc<crate::snapshot_v2_emitter::SnapshotV2Emitter>,
    holder_gen: &[u8; omt_common::snapshot_v2::HOLDER_GEN_LEN],
) {
    use prost::Message as _;
    let mut viewer = viewer;
    let mut conn_gen = conn_gen;
    let mut req_id = req_id;
    loop {
        // F04: ownership at every transaction boundary — the emitter
        // hands the task (with its snapshot_id and FULL delivery context)
        // only to its current owner.
        let Some(task) = emitter.in_flight_task(sid, &viewer, &conn_gen, &req_id) else {
            return; // cancelled (replaced/turnover/session gone)
        };
        let mut identity = v2_identity(
            sid,
            &task.viewer_id,
            &task.viewer_conn_gen,
            &task.req_id,
            &task.source_id,
            holder_gen,
        );
        identity.snapshot_id = task.snapshot_id.to_vec();
        // r2 R12: ONE budget from the request's ADMISSION (queue waiting
        // included; promotions inherit the descriptor's admission) — not
        // from this worker's start.
        let tx_deadline = task.admitted_at + SNAPSHOT_V2_TX_DEADLINE;
        let ownership = V2Ownership::of(emitter, &task, sid);
        // r4 F07: the gate epoch observed BEFORE this transaction touched
        // the gate — the pre-sampling cleanup paths (expired-at-start,
        // boundary-timeout) never shut a gate themselves, so their flush
        // may only ever release a gate that is STILL the one this worker
        // started under (an orphan left by a corpse owner). The sampling
        // closure overwrites this with the post-shut epoch (its own).
        let gate_epoch0 = session.gate_epoch_now();
        let gate_epoch_cell = std::cell::Cell::new(gate_epoch0);
        if std::time::Instant::now() >= tx_deadline {
            // Already expired while queued: refuse rather than run a
            // transaction whose ordering window is gone.
            // r4 F08: ONE absolute cleanup end shared by the ABORT and
            // the flush (each getting a fresh now+2s used to stretch the
            // convergence bound past admission+4s+2×2s).
            let cleanup_end = tx_deadline + SNAPSHOT_ENQUEUE_DEADLINE;
            let _ = ship_v2_frame(
                outbound,
                session,
                sid,
                task.conn_id,
                crate::snapshot_v2_emitter::abort_frame(identity, "deadline-exceeded"),
                cleanup_end,
                Some(&ownership),
            );
            flush_v2_held_tail(
                session,
                outbound,
                sid,
                cleanup_end,
                gate_epoch0,
                Some(&ownership),
            );
            match emitter.abort(
                sid,
                &task.viewer_id,
                &task.viewer_conn_gen,
                &task.req_id,
                &task.snapshot_id,
            ) {
                Some(next) => {
                    viewer = next.viewer_id;
                    conn_gen = next.viewer_conn_gen;
                    req_id = next.req_id;
                    continue;
                }
                None => return,
            }
        }
        let boundary_budget = SNAPSHOT_V2_BOUNDARY_DEADLINE
            .min(tx_deadline.saturating_duration_since(std::time::Instant::now()));

        // Safe-boundary sampling (C2.1): bytes + axes + geometry + the
        // BEGIN anchor from ONE commit at the first safe offset — or the
        // transaction FAILS (never an unsafe partial).
        let style_mode = load_snapshot_style_mode();
        let step = session.snapshot_v2_at_safe_point(boundary_budget, |s| {
            // r3 N09: the budget is re-checked AFTER acquiring the commit
            // — a worker stalled between the loop-head check and this
            // critical section must not START an already-expired
            // transaction (it used to stage BEGIN and nothing else).
            if std::time::Instant::now() >= tx_deadline {
                return V2Step::Fail("deadline-exceeded".into());
            }
            // F04: ownership re-check UNDER the commit — a replacement or
            // turnover that landed while this worker waited for the
            // boundary cancels it before anything samples or ships.
            if emitter
                .in_flight_task(sid, &task.viewer_id, &task.viewer_conn_gen, &task.req_id)
                .is_none()
            {
                return V2Step::Lost;
            }
            // Code-review P1-5: from HERE this transaction owns whatever
            // gate state exists — a slow-path cut already shut the gate
            // for THIS worker's registered wait, and any gate still shut
            // by a corpse owner is legitimately ours to release. Pin the
            // CURRENT epoch now: the early-failure returns below (raw
            // fallback, encode error) flush with the cell's value, and
            // the pre-sampling epoch would NotOurs the flush — stranding
            // the held tail and the shut gate on the reader's 6s
            // force-release while PTY output stalls behind it.
            gate_epoch_cell.set(s.gate_epoch_now());
            // M5 typed sampling: the origin is explicit. A raw fallback
            // FAILS the transaction here (wire §4 raw contract is not
            // implemented this batch; the legacy snapshot path covers the
            // session) — never raw bytes under a NORMALIZED kind.
            let sampled = s.sample_v2_typed_under_commit(task.max_bytes, style_mode);
            if !sampled.normalized {
                return V2Step::Fail("raw-no-v2-snapshot".into());
            }
            let (modes, axes, _baseline) = s.snapshot_v2_axes_under_commit();
            let geometry = s.size_under_commit();
            let enc_axes = crate::snapshot_v2_emitter::EncoderAxes {
                modes,
                tracker: axes,
                safe: true, // reached through the safe-point substrate
                coords: s.snapshot_v2_coords_under_commit(), // F15
                body_truncated: sampled.body_truncated, // F15
                normalized: sampled.normalized,
                trusted_baseline: !s.parser_lineage_broken_under_commit(),
            };
            match crate::snapshot_v2_emitter::encode_partial_with_axes(
                identity.clone(),
                (sampled.body, geometry),
                &enc_axes,
            ) {
                Ok(partial) => {
                    // Encoded: from here the task completes or aborts —
                    // no replacement. A false return means cancelled.
                    if !emitter.mark_encoded(
                        sid,
                        &task.viewer_id,
                        &task.viewer_conn_gen,
                        &task.req_id,
                        &task.snapshot_id,
                    ) {
                        return V2Step::Lost;
                    }
                    // r2 R02: shut the output gate IN THE SAME COMMIT as
                    // the sampling — from here until the flush, the
                    // reader parks every block and stages NOTHING, so no
                    // output frame can interleave between this
                    // transaction's frames (the fast path used to rely on
                    // a cut that never happened). The epoch AFTER the
                    // shut is THIS transaction's — its flush verifies
                    // against exactly that (r4 F07).
                    s.shut_gate_under_commit();
                    gate_epoch_cell.set(s.gate_epoch_now());
                    // r4 F08: encoding can take real time (16 MiB cap) —
                    // a BEGIN staged past the transaction deadline would
                    // ship alone (every later frame is refused).
                    if std::time::Instant::now() >= tx_deadline {
                        return V2Step::Fail("deadline-exceeded".into());
                    }
                    // F03/F12: stage the BEGIN anchor INSIDE this commit
                    // (closed check + bounded try_send under the lock).
                    // After this commit every output block enqueues BEHIND
                    // the transaction — post-S output can never overtake
                    // the snapshot. A full staging queue FAILS the
                    // transaction (the ordering guarantee is not
                    // negotiable, and the viewer retries with a new req).
                    let staged = outbound
                        .read()
                        .unwrap()
                        .get(sid)
                        .map(|entry| {
                            if entry.closed.load(Ordering::Acquire) {
                                return false;
                            }
                            // r5 R06: the deadline re-check runs AFTER the
                            // lock acquisition — a worker that passed the
                            // earlier check and then WAITED for the staging
                            // lock must not stage a lone BEGIN of an
                            // already-expired transaction.
                            if std::time::Instant::now() >= tx_deadline {
                                return false;
                            }
                            let payload = partial.frames[0].encode_to_vec();
                            let msg = HolderMessage {
                                msg_type: "snapshot_v2".into(),
                                session_id: sid.to_string(),
                                data: base64::engine::general_purpose::STANDARD.encode(&payload),
                                ..Default::default()
                            };
                            entry.tx.try_send(StagedMsg::To(task.conn_id, msg)).is_ok()
                        })
                        .unwrap_or(false);
                    if staged {
                        V2Step::Ship(partial)
                    } else if std::time::Instant::now() >= tx_deadline {
                        V2Step::Fail("deadline-exceeded".into())
                    } else {
                        V2Step::Fail("queue-stalled".into())
                    }
                }
                Err(reason) => V2Step::Fail(reason),
            }
        });
        match step {
            // No safe boundary within the deadline: FAIL the recovery,
            // release the task, keep draining promotions.
            Err(_) => {
                let _ = ship_v2_frame(
                    outbound,
                    session,
                    sid,
                    task.conn_id,
                    crate::snapshot_v2_emitter::abort_frame(identity, "boundary-timeout"),
                    tx_deadline,
                    Some(&ownership),
                );
                flush_v2_held_tail(
                    session,
                    outbound,
                    sid,
                    tx_deadline,
                    gate_epoch_cell.get(),
                    Some(&ownership),
                );
                match emitter.abort(
                    sid,
                    &task.viewer_id,
                    &task.viewer_conn_gen,
                    &task.req_id,
                    &task.snapshot_id,
                ) {
                    Some(next) => {
                        viewer = next.viewer_id;
                        conn_gen = next.viewer_conn_gen;
                        req_id = next.req_id;
                        continue;
                    }
                    None => return,
                }
            }
            Ok(V2Step::Lost) => {
                // Cancelled mid-flight (r2 R04): do NOT flush — the cut
                // that woke us belongs to the CURRENT owner, and flushing
                // here would broadcast its tail and advance the tracker
                // past the boundary the new owner is about to sample. The
                // new owner's own flush (or the reader's bounded forced
                // release, when no owner remains) is what reopens the
                // stream.
                return;
            }
            Ok(V2Step::Fail(reason)) => {
                // 2026-11-06 repro: a LOST abort leaves the viewer's
                // request pending until its own deadline — surface the
                // drop instead of failing silently.
                let aborted = ship_v2_frame(
                    outbound,
                    session,
                    sid,
                    task.conn_id,
                    crate::snapshot_v2_emitter::abort_frame(identity, &reason),
                    tx_deadline,
                    Some(&ownership),
                );
                if !aborted {
                    tracing::warn!(
                        "holder v2: FAIL abort could not be shipped (reason={reason}, conn={}, sid={sid})",
                        task.conn_id
                    );
                }
                flush_v2_held_tail(
                    session,
                    outbound,
                    sid,
                    tx_deadline,
                    gate_epoch_cell.get(),
                    Some(&ownership),
                );
                match emitter.abort(
                    sid,
                    &task.viewer_id,
                    &task.viewer_conn_gen,
                    &task.req_id,
                    &task.snapshot_id,
                ) {
                    Some(next) => {
                        viewer = next.viewer_id;
                        conn_gen = next.viewer_conn_gen;
                        req_id = next.req_id;
                        continue;
                    }
                    None => return,
                }
            }
            Ok(V2Step::Ship(partial)) => {
                // Remaining frames: the FIFO keeps them behind the BEGIN
                // anchor; output blocks may interleave BETWEEN them (the
                // viewer's replay arbiter defers writes during a
                // transaction — M4 wiring). F13: the first delivery
                // failure TERMINATES the transaction. F04: a task that
                // lost ownership mid-shipment stops shipping.
                let mut failed = false;
                let mut cancelled = false;
                for frame in &partial.frames[1..] {
                    if emitter
                        .in_flight_task(sid, &task.viewer_id, &task.viewer_conn_gen, &task.req_id)
                        .is_none()
                    {
                        // r3 N02: cancelled mid-shipment — stop WITHOUT
                        // flushing: the parked debt and the gate belong
                        // to the new owner now (the old flow opened the
                        // new task's gate from under it).
                        cancelled = true;
                        break;
                    }
                    if !ship_v2_frame(
                        outbound,
                        session,
                        sid,
                        task.conn_id,
                        frame.clone(),
                        tx_deadline,
                        Some(&ownership),
                    ) {
                        failed = true;
                        break;
                    }
                }
                if failed {
                    let _ = ship_v2_frame(
                        outbound,
                        session,
                        sid,
                        task.conn_id,
                        crate::snapshot_v2_emitter::abort_frame(identity, "queue-stalled"),
                        tx_deadline,
                        Some(&ownership),
                    );
                }
                if cancelled {
                    return; // no flush, no complete — the new owner owns it all
                }
                // F06: the transaction's frames are ordered — the parked
                // suffixes rejoins the stream now (wire: one frame per
                // owing read, strictly behind END; ring: the suffix — all
                // in one commit, before any newer block can pass it) and
                // the gate reopens (epoch-verified, r4 F07: a replacement
                // that already shut its own gate keeps ours closed here).
                flush_v2_held_tail(
                    session,
                    outbound,
                    sid,
                    tx_deadline,
                    gate_epoch_cell.get(),
                    Some(&ownership),
                );
                match emitter.complete(
                    sid,
                    &task.viewer_id,
                    &task.viewer_conn_gen,
                    &task.req_id,
                    &task.snapshot_id,
                ) {
                    Some(next) => {
                        viewer = next.viewer_id;
                        conn_gen = next.viewer_conn_gen;
                        req_id = next.req_id;
                        continue;
                    }
                    None => return,
                }
            }
        }
    }
}

#[cfg(unix)]
/// Release the parked output back into the stream (F06 + r2 R02/R07):
/// stage the parked suffixes on the wire FIRST (one frame per original
/// read — credit conservation; silent-loss rule), then join the unfed
/// suffix into ring/vt/tracker — all in ONE commit, then OPEN the gate
/// so the reader resumes. `expect_epoch` (r4 F07) is the gate epoch the
/// CALLER observed when it decided it owns the release — a newer owner
/// that re-shut the gate makes this a no-op (NotOurs). Bounded by the
/// deadline; on timeout the parked bytes stay parked and the gate stays
/// shut for the reader's forced release to handle.
fn flush_v2_held_tail(
    session: &Arc<PtySession>,
    outbound: &SessionOutboundMap,
    sid: &str,
    deadline: std::time::Instant,
    expect_epoch: u64,
    ownership: Option<&V2Ownership>,
) {
    let entry = outbound.read().unwrap().get(sid).cloned();
    flush_held_into(
        session,
        entry.as_ref(),
        sid,
        deadline,
        expect_epoch,
        ownership,
    );
}

/// One flush attempt's outcome.
#[derive(Debug)]
enum FlushOutcome {
    /// Delivered (or nothing parked); the gate is open.
    Done,
    /// A NEWER owner's gate is shut — not ours to open. The caller
    /// re-derives its state (the waiter loop re-reads gate_since/epoch).
    NotOurs,
    /// Staging filled `bytes` into the debt; a retry resumes from there
    /// (r4 F13: re-sending the prefix duplicated output and inflated
    /// credits).
    Partial(usize),
}

/// The flush proper: `entry` is the session's staging queue when one
/// still exists (None = torn down — the ring still takes the suffix).
fn flush_held_into(
    session: &Arc<PtySession>,
    entry: Option<&Arc<SessionOutbound>>,
    sid: &str,
    deadline: std::time::Instant,
    expect_epoch: u64,
    ownership: Option<&V2Ownership>,
) -> FlushOutcome {
    // r4 F13 + r5 R08: wire-side progress cursor — bytes of the debt
    // already staged by EARLIER attempts, persisted IN the held buffer so
    // it survives a flush handoff (a failed worker flush → the reader's
    // force-release). Always at a frame boundary (park_lens-aligned);
    // never rewinds.
    let mut staged_bytes = 0usize;
    loop {
        let progress = session.with_commit(|s| {
            // r5 R04: epoch equality alone proves nothing — a stale
            // worker can read the NEW owner's epoch after its own gate
            // died. The release permission binds to TASK OWNERSHIP,
            // re-proven inside this commit: a worker flush only ever
            // runs while its task still holds the slot (the reader's
            // force-release passes None — it is the ownerless last
            // resort and keeps only the epoch check).
            if let Some(own) = ownership
                && !own.still_owned()
            {
                return FlushOutcome::NotOurs;
            }
            // r4 F07: ownership first. A shut gate whose epoch is not the
            // one this releaser observed belongs to a NEWER owner — touch
            // nothing (the new owner's own flush, or the reader's
            // force-release against ITS epoch, is what reopens it).
            if s.output_gated() && s.gate_epoch_now() != expect_epoch {
                return FlushOutcome::NotOurs;
            }
            let held = s.held_under_commit();
            if held.block.is_empty() {
                s.open_gate_under_commit();
                return FlushOutcome::Done;
            }
            // r5 R06: an already-expired budget sends NOTHING — the debt
            // stays parked and the gate stays shut for the reader's
            // forced release (the documented fallback; the probe used to
            // get output frames delivered past a deadline passed in
            // expired).
            if std::time::Instant::now() >= deadline {
                return FlushOutcome::Partial(held.wire_sent);
            }
            staged_bytes = held.wire_sent;
            let Some(entry) = entry else {
                // Teardown: the FIFO is gone; the ring still takes the
                // unfed suffix so a late snapshot sees the true stream.
                let held = s.take_held_under_commit();
                s.commit_released_tail_under_commit(&held.block[held.fed_head..]);
                s.open_gate_under_commit();
                return FlushOutcome::Done;
            };
            if entry.closed.load(Ordering::Acquire) {
                // The exit verdict claimed the tail — legacy drops tail
                // output here too; keep the ring faithful to the stream.
                // (The read_done handshake normally prevents reaching
                // this branch with unflushed bytes.)
                let held = s.take_held_under_commit();
                s.commit_released_tail_under_commit(&held.block[held.fed_head..]);
                s.open_gate_under_commit();
                return FlushOutcome::Done;
            }
            // r4 F04/F13: the debt splits at the EXACT per-read suffix
            // boundaries recorded at park time — one frame per read that
            // still owes one (a Safe cut's whole-consumed block recorded
            // 0: its head already staged its own frame at cut time).
            // `staged_bytes` skips what earlier attempts already sent.
            let debt = &held.block[held.fed_head..];
            // (raw_len, frame) pairs — the cursor advances by RAW debt
            // bytes, never by the base64 envelope's length.
            let mut frames: Vec<(usize, HolderMessage)> = Vec::new();
            let mut offset = 0usize;
            for len in &held.park_lens {
                let seg_start = offset;
                let seg_end = offset + len;
                offset = seg_end;
                // Skip what a partial earlier attempt already staged —
                // a segment is either fully before the cursor or starts
                // at/after it (the cursor only ever advances at frame
                // boundaries).
                if seg_end <= staged_bytes {
                    continue;
                }
                let from = seg_start.max(staged_bytes);
                frames.push((
                    seg_end - from,
                    HolderMessage {
                        msg_type: "output".into(),
                        session_id: sid.to_string(),
                        data: STANDARD.encode(&debt[from..seg_end]),
                        ..Default::default()
                    },
                ));
            }
            let mut sent = staged_bytes;
            for (raw_len, m) in frames {
                match entry.tx.try_send(StagedMsg::Broadcast(m)) {
                    Ok(()) => sent += raw_len,
                    Err(_) => {
                        s.set_held_wire_sent_under_commit(sent);
                        return FlushOutcome::Partial(sent);
                    }
                }
            }
            let held = s.take_held_under_commit();
            s.commit_released_tail_under_commit(&held.block[held.fed_head..]);
            s.open_gate_under_commit();
            FlushOutcome::Done
        });
        match progress {
            FlushOutcome::Done | FlushOutcome::NotOurs => return progress,
            FlushOutcome::Partial(n) => {
                staged_bytes = n;
                if std::time::Instant::now() >= deadline {
                    tracing::warn!(
                        session_id = %sid,
                        "snapshot_v2: held output unflushable past the transaction deadline — the reader's forced release takes over"
                    );
                    return FlushOutcome::Partial(staged_bytes);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

/// One read block through the output staging rules — the reader loop's
/// commit body, extracted for direct testing (r4 F04). Enqueue-first
/// (a staged frame's append happens in the same commit; a failed
/// try_send leaves tracker/ring untouched for the retry). Returns false
/// when staging was full (the caller retries the WHOLE block).
fn stage_output_block_under_commit(
    s: &PtySession,
    outbound_r: &Arc<SessionOutbound>,
    sid: &str,
    data: &[u8],
) -> bool {
    // The verdict claimed the queue tail (closed=
    // true, set under THIS commit by the waiter):
    // check INSIDE the same critical section — an
    // outside check could race the claim between
    // load and enqueue (codex r6 F15-3). Drop the
    // tail chunk instead of racing the verdict; the
    // starvation windows already permit dropping
    // output that cannot be shipped.
    if outbound_r.closed.load(Ordering::Acquire) {
        tracing::debug!(
            session_id = %sid,
            "holder: dropping tail output behind the exit verdict"
        );
        return true;
    }
    // F03 + r2 R02/R07 + r4 F04: the OPEN plan
    // stages the whole block as one frame; a Safe
    // cut's HEAD (pre-S output) stages its OWN
    // frame right here, ahead of the transaction —
    // legacy and non-requester viewers keep seeing
    // every byte, and the requester's wire keeps
    // the contract order `≤S outputs → snapshot →
    // >S outputs` (the head used to vanish from
    // the wire entirely: it joined the ring inside
    // the snapshot but no frame ever carried it).
    // The suffix (Safe) and whole blocks (Park)
    // still owe the flush one frame each, strictly
    // AFTER the transaction's frames.
    let plan = s.output_cut_plan(data);
    if let crate::pty::OutputCut::Safe { head } = plan
        && head > 0
    {
        let head_msg = HolderMessage {
            msg_type: "output".into(),
            session_id: sid.to_string(),
            data: STANDARD.encode(&data[..head]),
            // R7-05: a non-empty suffix means a SECOND
            // frame will carry this read's bytes —
            // defer the credit return to it.
            credit_deferred: head < data.len(),
            ..Default::default()
        };
        if outbound_r
            .tx
            .try_send(StagedMsg::Broadcast(head_msg))
            .is_err()
        {
            return false; // retry the whole block; nothing applied yet
        }
    }
    if matches!(plan, crate::pty::OutputCut::Open) {
        let msg = HolderMessage {
            msg_type: "output".into(),
            session_id: sid.to_string(),
            data: STANDARD.encode(data),
            ..Default::default()
        };
        // Enqueue FIRST: once the frame is staged,
        // the append MUST happen in this same
        // commit (an append without its frame is
        // silent loss). A failed try_send leaves
        // the tracker and the ring untouched (the
        // plan was computed on a tracker clone).
        if outbound_r.tx.try_send(StagedMsg::Broadcast(msg)).is_err() {
            return false;
        }
    }
    s.apply_output_cut(data, &plan);
    true
}

/// The reader's bounded wait while the output gate is shut (r2 R07):
/// normally the worker's flush reopens it within the transaction
/// deadline. If no owner remains (a cancelled worker that never flushed),
/// the wait force-releases the parked output itself — the reader is the
/// parked bytes' last responsible party, so a corpse owner cannot wedge
/// the stream.
///
/// r3 N02: the force-release deadline is measured from when the CURRENT
/// gate closed (`gate_since`). r4 F07: every release attempt re-verifies
/// the gate's OWNERSHIP EPOCH inside the commit — a decision made under
/// one gate can never open a gate a NEWER owner shut. r4 F12: the wait
/// has a FALSE exit — after a second full force window against the SAME
/// undeliverable gate, it rejoins the suffix into the ring only (wire
/// copy lost, like legacy's wedged-queue tail drop), opens the gate and
/// returns false so the EOF handshake (and the read loop) can proceed.
fn wait_for_output_gate(
    session: &Arc<PtySession>,
    outbound: &Arc<SessionOutbound>,
    sid: &str,
    ring_only_on_giveup: bool,
) -> bool {
    while session.output_gated() {
        // The decision (whose gate, how old) pairs with the epoch it was
        // made under — releases re-verify it in-commit (r4 F07).
        let epoch = session.gate_epoch_now();
        let since = session.gate_since();
        let now = std::time::Instant::now();
        if now < since + GATE_FORCE_RELEASE_AFTER {
            std::thread::sleep(std::time::Duration::from_millis(5));
            continue;
        }
        tracing::warn!(
            session_id = %sid,
            "output gate still shut with no owner flushing — force-releasing the parked output"
        );
        match flush_held_into(
            session,
            Some(outbound),
            sid,
            now + SNAPSHOT_ENQUEUE_DEADLINE,
            epoch,
            None, // the reader is the ownerless last resort (r5 R04)
        ) {
            FlushOutcome::Done => return true,
            FlushOutcome::NotOurs => {
                // A newer owner re-shut the gate: its own flush (or a
                // fresh timer against the new gate_since) handles it.
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
            FlushOutcome::Partial(_) => {
                // Undeliverable (staging wedged). r3 N03: keep parking
                // while there is still time — but r4 F12: the wait must
                // have a false exit, or the EOF handshake (and this
                // loop) hang forever on a debt nobody can ship. After a
                // second full window against the SAME gate, rejoin the
                // suffix into the ring only and proceed.
                //
                // r5 R05: the ring-only rejoin drops the debt's WIRE copy
                // — legitimate ONLY on the exit path (the session is
                // ending; legacy drops tail output behind a wedged queue
                // too). A LIVE reader keeps waiting instead: its blocks
                // are real output a viewer must eventually see (C1.2:
                // post bytes are never dropped on timeout), and the
                // backpressure is the point.
                if !ring_only_on_giveup {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                if now < since + GATE_FORCE_RELEASE_AFTER * 2 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                let released = session.with_commit(|s| {
                    if s.output_gated() && s.gate_epoch_now() != epoch {
                        return false; // new owner mid-commit: re-derive
                    }
                    let held = s.take_held_under_commit();
                    s.commit_released_tail_under_commit(&held.block[held.fed_head..]);
                    s.open_gate_under_commit();
                    true
                });
                if released {
                    tracing::warn!(
                        session_id = %sid,
                        "output gate undeliverable past two force windows — ring-only rejoin and proceed"
                    );
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
        }
    }
    true
}

/// How long the reader waits for the owning worker's flush before
/// force-releasing the gate itself (covers the transaction deadline with
/// margin).
const GATE_FORCE_RELEASE_AFTER: std::time::Duration = std::time::Duration::from_secs(6);

fn load_snapshot_style_mode_for_path(path: &Path) -> crate::config::SnapshotStyleMode {
    match crate::config::ClientConfig::load(path) {
        Ok(cfg) => cfg.effective_snapshot_style_mode(),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to load snapshot style mode config; falling back to visible"
            );
            crate::config::SnapshotStyleMode::Visible
        }
    }
}

fn load_snapshot_style_mode() -> crate::config::SnapshotStyleMode {
    load_snapshot_style_mode_for_path(&crate::config::ClientConfig::default_config_path())
}

/// Default socket path: ~/.omt/pty.sock
pub fn holder_socket_path() -> PathBuf {
    crate::config::ClientConfig::default_config_path()
        .parent()
        .unwrap_or(Path::new("/tmp"))
        .join("pty.sock")
}

/// Default PID file path: ~/.omt/pty-holder.pid
pub fn holder_pid_path() -> PathBuf {
    crate::config::ClientConfig::default_config_path()
        .parent()
        .unwrap_or(Path::new("/tmp"))
        .join("pty-holder.pid")
}

/// Where `omtc pty-holder` records the HOLDER it runs, for the clients and
/// `omtc upgrade` to read: ~/.omt/pty-holder.version (issue #16, old-holder
/// compatibility — the version line is what tells an old holder from a new
/// one).
pub fn holder_version_path() -> PathBuf {
    holder_pid_path().with_file_name("pty-holder.version")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn test_ctx(
        sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
        recently_exited: &Arc<RwLock<VecDeque<ExitRecord>>>,
        conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
        outbound: SessionOutboundMap,
    ) -> Arc<HolderCtx> {
        Arc::new(HolderCtx {
            retirement: None,
            service: None,
            sessions: sessions.clone(),
            recently_exited: recently_exited.clone(),
            conns: conns.clone(),
            credit_stalls: Arc::new(std::sync::Mutex::new(HashSet::new())),
            names: Arc::new(RwLock::new(HashMap::new())),
            create_attempts: Arc::new(RwLock::new(HashMap::new())),
            ipc_token: None,
            unauth_conns: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            auth_deadline: AUTH_DEADLINE,
            max_alive_sessions: 0,
            create_lock: Arc::new(std::sync::Mutex::new(())),
            outbound,
            snapshot_emitter: Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            holder_gen: fresh_holder_gen(),
            last_page: test_last_page_shared(),
        })
    }

    #[cfg(unix)]
    #[test]
    fn retirement_is_bound_to_one_holder_and_waits_for_admission() {
        let mut ctx = test_ctx(
            &Default::default(),
            &Default::default(),
            &Default::default(),
            test_outbound(),
        );
        let admission = Arc::new(RwLock::new(()));
        let done = Arc::new(AtomicBool::new(false));
        Arc::get_mut(&mut ctx).unwrap().retirement =
            Some((admission.clone(), done.clone(), String::new()));

        let request = |pid: u32| {
            let (mut client, server) = Stream::pair().unwrap();
            let msg = HolderMessage {
                msg_type: "retire_if_idle".into(),
                attempt: pid.into(),
                data: "2.999.0".into(),
                ..Default::default()
            };
            writeln!(client, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            handle_conn(server, 1, ctx.clone(), None);
            done.load(Ordering::Acquire)
        };
        let pid = std::process::id();
        assert!(!request(pid + 1));
        let creating = admission.read().unwrap();
        assert!(!request(pid));
        drop(creating);

        let args = ["-c".into(), "read -t 5 value && test \"$value\" = alive".into()];
        let terminal = Arc::new(
            pty::start_pty("live", "/bin/bash", &args, "", &HashMap::new(), 80, 24).unwrap(),
        );
        ctx.sessions.write().unwrap().insert("live".into(), terminal.clone());
        assert!(!request(pid));
        terminal.write_input(b"alive\n").unwrap();
        assert_eq!(terminal.wait(), 0);
        ctx.sessions.write().unwrap().remove("live");
        assert!(request(pid));
    }

    /// Test last-page shared state: feature ENABLED, cache root a fresh
    /// tempdir (tests never touch the real ~/.omt).
    #[cfg(unix)]
    fn test_last_page_shared() -> Arc<LastPageShared> {
        Arc::new(LastPageShared {
            policy: crate::last_page::LastPagePolicy::default(),
            dir: std::env::temp_dir().join(format!(
                "omt-holder-test-lp-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            style_mode: crate::config::SnapshotStyleMode::Visible,
            final_captures: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        })
    }

    #[cfg(unix)]
    use crate::last_page::{LastPageRecord, ReadOutcome};

    #[cfg(unix)]
    fn last_page_test_shared(
        sessions: &Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
        conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
        lp: &Arc<LastPageShared>,
    ) -> Arc<HolderCtx> {
        Arc::new(HolderCtx {
            retirement: None,
            service: None,
            sessions: sessions.clone(),
            recently_exited: Arc::new(RwLock::new(VecDeque::new())),
            conns: conns.clone(),
            credit_stalls: Arc::new(std::sync::Mutex::new(HashSet::new())),
            names: Arc::new(RwLock::new(HashMap::new())),
            create_attempts: Arc::new(RwLock::new(HashMap::new())),
            ipc_token: None,
            unauth_conns: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            auth_deadline: AUTH_DEADLINE,
            max_alive_sessions: 0,
            create_lock: Arc::new(std::sync::Mutex::new(())),
            outbound: test_outbound(),
            snapshot_emitter: Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            holder_gen: fresh_holder_gen(),
            last_page: lp.clone(),
        })
    }

    #[cfg(unix)]
    fn last_page_temp_shared() -> Arc<LastPageShared> {
        Arc::new((*test_last_page_shared()).clone_policy_for_test())
    }

    #[cfg(unix)]
    fn seed_cache_page(lp: &LastPageShared, sid: &str) {
        use base64::Engine as _;
        let rec = LastPageRecord {
            schema: crate::last_page::SCHEMA,
            sid: sid.into(),
            captured_at_unix: crate::last_page::unix_now(),
            cols: 80,
            rows: 24,
            exit_code: None,
            data_b64: base64::engine::general_purpose::STANDARD.encode(b"\x1b[2Jcached-page-bytes"),
        };
        crate::last_page::write_page(&lp.dir, sid, &rec, false).unwrap();
    }

    #[cfg(unix)]
    fn read_reply(reader: &mut BufReader<Stream>) -> HolderMessage {
        use std::io::BufRead as _;
        let mut line = String::new();
        reader.read_line(&mut line).expect("reply line");
        serde_json::from_str(&line).expect("reply json")
    }

    #[cfg(unix)]
    fn wait_for_reply_where(
        reader: &mut BufReader<Stream>,
        pred: impl Fn(&HolderMessage) -> bool,
    ) -> HolderMessage {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for holder reply"
            );
            let msg = read_reply(reader);
            if pred(&msg) {
                return msg;
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn last_page_final_capture_lands_on_pty_exit() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let lp = last_page_temp_shared();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let recently_exited = Arc::new(RwLock::new(VecDeque::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        conns
            .write()
            .unwrap()
            .insert(1, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound();

        do_create(
            &HolderMessage {
                msg_type: "create".into(),
                session_id: "sid-lastpage-final".into(),
                cmd: "/bin/bash".into(),
                args: vec!["-c".into(), "echo lastpage-final-marker; exit 7".into()],
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                ..Default::default()
            },
            0,
            None,
            &Arc::new(std::sync::Mutex::new(())),
            &sessions,
            &recently_exited,
            &conns,
            &Arc::new(std::sync::Mutex::new(HashSet::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &outbound,
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &lp,
        );

        let mut reader = BufReader::new(reader);
        let verdict = wait_for_reply_where(&mut reader, |m| {
            m.msg_type == "status" && m.status == "exited"
        });
        assert_eq!(verdict.exit_code, 7);

        // The final capture runs BEFORE the verdict is staged, so the page
        // must be on disk now — with the exit code and the tail bytes.
        match crate::last_page::read_page(&lp.dir, "sid-lastpage-final", lp.policy.ttl) {
            ReadOutcome::Hit(rec) => {
                assert_eq!(rec.exit_code, Some(7));
                let bytes = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    &rec.data_b64,
                )
                .unwrap_or_default();
                let text = String::from_utf8_lossy(&bytes);
                assert!(
                    text.contains("lastpage-final-marker"),
                    "final page misses the tail output: {}",
                    text
                );
            }
            other => panic!("expected cached final page, got {:?}", other),
        }
    }

    #[cfg(unix)]
    #[test]
    fn last_page_purge_is_never_resurrected_by_the_final_capture() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let lp = last_page_temp_shared();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let recently_exited = Arc::new(RwLock::new(VecDeque::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        conns
            .write()
            .unwrap()
            .insert(1, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound();

        do_create(
            &HolderMessage {
                msg_type: "create".into(),
                session_id: "sid-lastpage-purge".into(),
                cmd: "/bin/bash".into(),
                args: vec!["-c".into(), "echo hello; sleep 30".into()],
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                ..Default::default()
            },
            0,
            None,
            &Arc::new(std::sync::Mutex::new(())),
            &sessions,
            &recently_exited,
            &conns,
            &Arc::new(std::sync::Mutex::new(HashSet::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &outbound,
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &lp,
        );

        let mut reader = BufReader::new(reader);
        wait_for_reply_where(&mut reader, |m| {
            m.msg_type == "status" && m.status == "running"
        });

        // A periodic flush's output, then the user DELETEs the session.
        seed_cache_page(&lp, "sid-lastpage-purge");
        dispatch(
            &HolderMessage {
                msg_type: "kill".into(),
                session_id: "sid-lastpage-purge".into(),
                purge_last_page: true,
                ..Default::default()
            },
            1,
            &last_page_test_shared(&sessions, &conns, &lp),
        );
        wait_for_reply_where(&mut reader, |m| {
            m.msg_type == "status" && m.status == "exited"
        });
        // The wait thread's final capture ran after the purge latch — it
        // must have refused to write. Give a beat for any would-be straggler.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            crate::last_page::read_page(&lp.dir, "sid-lastpage-purge", lp.policy.ttl),
            ReadOutcome::Absent,
            "purged page resurrected by the final capture"
        );
    }

    #[cfg(unix)]
    #[test]
    fn last_page_dead_sid_snapshot_serves_cache_and_reports_misses() {
        let lp = last_page_temp_shared();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        conns
            .write()
            .unwrap()
            .insert(10, Arc::new(HolderConn::new(writer)));

        seed_cache_page(&lp, "sid-cached-dead");
        let ctx = last_page_test_shared(&sessions, &conns, &lp);

        // Hit: legacy snapshot_result straight from the disk cache.
        dispatch(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-cached-dead".into(),
                max_bytes: 65536,
                ..Default::default()
            },
            10,
            &ctx,
        );
        let mut reader = BufReader::new(reader);
        let hit = read_reply(&mut reader);
        assert_eq!(hit.msg_type, "snapshot_result");
        assert!(hit.cached, "cache hit must carry the cached marker");
        assert!(hit.captured_at_unix > 0);
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &hit.data)
            .unwrap_or_default();
        assert!(
            String::from_utf8_lossy(&bytes).contains("cached-page-bytes"),
            "cache hit must carry the seeded page bytes"
        );

        // Miss: a DISTINCT error code — never "session not found" (the
        // relay would translate that into a terminal status, F4).
        dispatch(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-never-cached".into(),
                ..Default::default()
            },
            10,
            &ctx,
        );
        let miss = read_reply(&mut reader);
        assert_eq!(miss.msg_type, "error");
        assert_eq!(miss.message, "last_page_absent");
    }

    #[cfg(unix)]
    #[test]
    fn last_page_v2_request_on_dead_sid_answers_legacy_from_cache() {
        use base64::Engine as _;
        use omt_common::proto::v3::SnapshotRequestV2;
        use prost::Message as _;

        let lp = last_page_temp_shared();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        conns
            .write()
            .unwrap()
            .insert(10, Arc::new(HolderConn::new(writer)));

        seed_cache_page(&lp, "sid-cached-v2");
        let req = SnapshotRequestV2 {
            version: omt_common::snapshot_v2::SNAPSHOT_V2_VERSION,
            viewer_id: vec![1u8; 32],
            viewer_conn_gen: vec![2u8; 16],
            req_id: vec![3u8; 16],
        };
        dispatch(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-cached-v2".into(),
                max_bytes: 65536,
                snapshot_v2_req: Some(
                    base64::engine::general_purpose::STANDARD.encode(req.encode_to_vec()),
                ),
                source_id: "src".into(),
                ..Default::default()
            },
            10,
            &last_page_test_shared(&sessions, &conns, &lp),
        );
        let mut reader = BufReader::new(reader);
        let reply = read_reply(&mut reader);
        // Dead sids are legacy-only (design review F2): the answer is a
        // cached snapshot_result, never a V2 transaction.
        assert_eq!(reply.msg_type, "snapshot_result");
        assert!(reply.cached);
    }

    #[cfg(unix)]
    fn test_outbound() -> SessionOutboundMap {
        Arc::new(RwLock::new(HashMap::new()))
    }

    /// A staging map with ONE live session FIFO — exactly what do_create
    /// builds (sender thread dispatches by routing). do_snapshot drops
    /// results for sessions without a FIFO (teardown), so tests that
    /// expect a result must provide one.
    #[cfg(unix)]
    fn test_outbound_with(
        sid: &str,
        conns: &Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
    ) -> SessionOutboundMap {
        let (tx, rx) = std_mpsc::sync_channel::<StagedMsg>(256);
        let sender_conns = conns.clone();
        std::thread::spawn(move || {
            for staged in rx {
                match staged {
                    StagedMsg::Broadcast(msg) | StagedMsg::Terminal(msg) => {
                        broadcast(&sender_conns, &msg)
                    }
                    StagedMsg::To(conn_id, msg) => {
                        if let Some(conn) = sender_conns.read().unwrap().get(&conn_id) {
                            conn.send(&msg);
                        }
                    }
                }
            }
        });
        let map = test_outbound();
        map.write().unwrap().insert(
            sid.to_string(),
            Arc::new(SessionOutbound {
                tx,
                closed: AtomicBool::new(false),
            }),
        );
        map
    }

    // ── batch 3b (#210 §5.1): holder output-flow control ──

    #[cfg(unix)]
    fn test_conn() -> (HolderConn, Stream) {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        // The conn owns the write end; the test keeps the read end alive so
        // the writer thread never sees a closed socket.
        (HolderConn::new(b), a)
    }

    #[cfg(unix)]
    #[test]
    fn session_replay_waits_for_a_full_private_queue() {
        let (mut conn, _reader) = test_conn();
        let (tx, rx) = std_mpsc::sync_channel(1);
        conn.tx = tx;
        conn.tx.send(vec![]).unwrap();
        let writer = std::thread::spawn(move || {
            for kind in ["session_event", "snapshot_result", "snapshot_v2"] {
                assert!(conn.send(&HolderMessage {
                    msg_type: kind.into(),
                    ..Default::default()
                }));
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(rx.recv().unwrap().is_empty());
        for kind in ["session_event", "snapshot_result", "snapshot_v2"] {
            let data = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            let event: HolderMessage = serde_json::from_slice(&data).unwrap();
            assert_eq!(event.msg_type, kind);
        }
        writer.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ungated_conn_is_never_credit_blocked() {
        let (conn, _read_end) = test_conn();
        for _ in 0..64 {
            assert!(conn.try_take_credit("sess-1"), "ungated conn always grants");
        }
    }

    /// #239 R4: with an IPC token configured, a connection must not become a
    /// broadcast receiver (PTY output / status) until its auth handshake
    /// verifies — a silent or wrong-token connection stays unregistered and
    /// is dropped by the auth deadline.
    #[cfg(unix)]
    #[test]
    fn token_mode_registers_broadcast_receivers_only_after_auth() {
        use std::io::Write;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let conns = holder.conns.clone();
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        let _ = server; // keeps the accept loop alive for the test's lifetime

        let auth_line = |token: &str| {
            serde_json::to_string(&HolderMessage {
                msg_type: "auth".into(),
                token: Some(token.to_string()),
                ..Default::default()
            })
            .unwrap()
                + "\n"
        };

        // 1. A silent connection must NOT be a broadcast receiver.
        let _silent = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            conns.read().unwrap().is_empty(),
            "unauthenticated conn must not receive broadcasts"
        );

        // 2. A wrong-token connection must be rejected and stay unregistered.
        let mut wrong = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        wrong.write_all(auth_line("nope").as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            conns.read().unwrap().is_empty(),
            "failed auth must not register the conn"
        );

        // 3. The correct token registers the conn as a broadcast receiver.
        let mut good = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        good.write_all(auth_line("secret-token").as_bytes())
            .unwrap();
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if conns.read().unwrap().len() == 1 {
                return;
            }
        }
        panic!("authenticated conn was not registered as a broadcast receiver");
    }

    /// issue #16 W3-02: the proof formula is pinned against an
    /// independently computed vector (Python `hmac`), so a change to the
    /// label, the concatenation or the encoding cannot pass silently —
    /// both sides share the function, so a drift would be invisible to a
    /// round-trip test.
    #[test]
    fn holder_auth_proof_matches_an_independent_vector() {
        let nonce = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            super::holder_auth_proof("secret-token", nonce),
            "4733b71d9721f41fa863b7fb53b6c950241f54aa8d4a26d134c027ee5e733eda"
        );
        assert_eq!(
            super::holder_auth_proof("live-token", nonce),
            "a89e957a53386073db616f39d75afaf2a56d2a7650448b7c02cc2fd934267351"
        );
        // Bound to BOTH inputs.
        assert!(super::holder_auth_proof_matches(
            "secret-token",
            nonce,
            "4733b71d9721f41fa863b7fb53b6c950241f54aa8d4a26d134c027ee5e733eda"
        ));
        assert!(!super::holder_auth_proof_matches("live-token", nonce, "4733b71d9721f41fa863b7fb53b6c950241f54aa8d4a26d134c027ee5e733eda"));
        assert!(!super::holder_auth_proof_matches(
            "secret-token",
            &nonce[..63],
            "4733b71d9721f41fa863b7fb53b6c950241f54aa8d4a26d134c027ee5e733eda"
        ));
        // Fresh, non-empty, distinct nonces.
        let a = super::new_holder_auth_nonce();
        let b = super::new_holder_auth_nonce();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    fn challenge_line(nonce: &str) -> String {
        serde_json::to_string(&HolderMessage {
            msg_type: "auth_challenge".into(),
            nonce: Some(nonce.to_string()),
            ..Default::default()
        })
        .unwrap()
            + "\n"
    }

    #[cfg(unix)]
    fn token_line(token: &str) -> String {
        serde_json::to_string(&HolderMessage {
            msg_type: "auth".into(),
            token: Some(token.to_string()),
            ..Default::default()
        })
        .unwrap()
            + "\n"
    }

    #[cfg(unix)]
    type ConnsRegistry = Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>;

    /// A holder in token mode with its accept loop running (detached, like
    /// the other token-mode tests), plus the conns registry to assert
    /// registration state.
    #[cfg(unix)]
    fn token_mode_holder() -> (tempfile::TempDir, ConnsRegistry, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let conns = holder.conns.clone();
        let listener = Listener::bind(&sock).unwrap();
        let _server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        (dir, conns, sock)
    }

    /// A connected client half (`writer`, `reader`) with a reply timeout.
    #[cfg(unix)]
    fn connect_client(
        sock: &std::path::Path,
    ) -> (
        std::os::unix::net::UnixStream,
        std::io::BufReader<std::os::unix::net::UnixStream>,
    ) {
        use std::time::Duration;
        let stream = std::os::unix::net::UnixStream::connect(sock).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let writer = stream.try_clone().unwrap();
        let reader = std::io::BufReader::new(stream);
        (writer, reader)
    }

    /// Read one line; fail unless the holder CLOSED the connection (EOF).
    /// A timeout is a failure too — silence is not a rejection.
    #[cfg(unix)]
    fn expect_holder_closed<R: std::io::BufRead>(reader: &mut R, why: &str) {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {}
            Ok(_) => panic!("{why}: the holder answered instead of closing, got: {line}"),
            Err(e) => panic!("{why}: expected EOF, got read error: {e}"),
        }
    }

    #[cfg(unix)]
    const GOOD_NONCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// issue #16 W3-02: on `auth_challenge` the holder answers a proof bound
    /// to the nonce, stays unauthenticated until the token arrives, and
    /// then serves normally.
    #[cfg(unix)]
    #[test]
    fn challenge_round_proves_the_holder_before_the_token_is_sent() {
        use std::io::{BufRead, Write};

        let (_dir, conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);

        // The client has sent nothing but a nonce so far.
        writer
            .write_all(challenge_line(GOOD_NONCE).as_bytes())
            .unwrap();

        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("holder must answer the challenge with a proof");
        let proof: HolderMessage = serde_json::from_str(&line).unwrap();
        assert_eq!(proof.msg_type, "auth_proof");
        assert_eq!(
            proof.proof.as_deref(),
            Some(super::holder_auth_proof("secret-token", GOOD_NONCE).as_str()),
            "the proof must be the HMAC over label ‖ nonce keyed by the token"
        );
        assert!(
            conns.read().unwrap().is_empty(),
            "a challenge alone must not register the conn"
        );

        writer
            .write_all(token_line("secret-token").as_bytes())
            .unwrap();
        writer.write_all(b"{\"type\":\"list\"}\n").unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("the authenticated conn must be served");
        assert!(line.contains("list_result"), "got: {line}");
    }

    /// issue #16, old-holder compatibility: a client of an OLDER omtc — one
    /// that sends its token first, having never heard of the proof round —
    /// is served by a holder of this line exactly as before. The proof
    /// round is an offer to new clients, never a requirement. Pinned on
    /// purpose: it is what lets an old transport keep working next to a
    /// holder that was restarted from the new binary.
    #[cfg(unix)]
    #[test]
    fn a_client_that_sends_its_token_first_is_still_served() {
        use std::io::{BufRead, Write};

        let (_dir, conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);
        assert!(
            conns.read().unwrap().is_empty(),
            "nothing is registered before the client sent anything"
        );

        // When the holder reads the token line relative to the client's
        // next write is its own timing, so nothing is asserted in between:
        // a look at `conns` after the write raced the holder's read task
        // (issue #16, codex round 6). The contract is the client's: served.
        writer
            .write_all(token_line("secret-token").as_bytes())
            .unwrap();
        writer.write_all(b"{\"type\":\"list\"}\n").unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("the token-first client must be served");
        assert!(line.contains("list_result"), "got: {line}");
    }


    /// issue #16 W3-02: a nonce too short to be fresh entropy (or not
    /// hex) gets no proof — a constant nonce would turn the proof into a
    /// replayable value.
    #[cfg(unix)]
    #[test]
    fn challenge_round_refuses_a_weak_nonce() {
        use std::io::Write;
        use std::time::Duration;

        let (_dir, conns, sock) = token_mode_holder();
        for nonce in ["abcd", "", &GOOD_NONCE[..31], &GOOD_NONCE[..32].replace('0', "z")] {
            let (mut writer, mut reader) = connect_client(&sock);
            writer
                .write_all(challenge_line(nonce).as_bytes())
                .unwrap();
            expect_holder_closed(
                &mut reader,
                &format!("nonce {nonce:?}: the holder must close instead of proving anything"),
            );
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            conns.read().unwrap().is_empty(),
            "no refused challenge may register a conn"
        );
    }

    /// issue #16 W3-02: a valid proof does not authenticate the client —
    /// the token check on the following line is unchanged.
    #[cfg(unix)]
    #[test]
    fn challenge_round_still_requires_the_token_after_a_valid_proof() {
        use std::io::{BufRead, Write};
        use std::time::Duration;

        let (_dir, conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);
        writer
            .write_all(challenge_line(GOOD_NONCE).as_bytes())
            .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("auth_proof"), "got: {line}");

        writer
            .write_all(token_line("wrong-token").as_bytes())
            .unwrap();
        expect_holder_closed(
            &mut reader,
            "a wrong token after the proof must close the connection",
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(conns.read().unwrap().is_empty());
    }

    /// issue #16 W3-02: the client's `auth` line after the challenge is
    /// still handshake input — the 16 KiB line cap keeps applying to it
    /// (#239 R4 review round 2), so the extra round opens no unbounded
    /// memory window.
    #[cfg(unix)]
    #[test]
    fn challenge_round_keeps_the_auth_line_cap() {
        use std::io::{BufRead, Write};

        let (_dir, _conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);
        writer
            .write_all(challenge_line(GOOD_NONCE).as_bytes())
            .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("auth_proof"), "got: {line}");

        // Sent AFTER the proof was read, so none of it was pre-read.
        let mut drip = String::from("{\"type\":\"auth\",\"token\":\"");
        drip.push_str(&"x".repeat(20 * 1024));
        writer.write_all(drip.as_bytes()).unwrap();
        expect_holder_closed(
            &mut reader,
            "an oversized unterminated auth line must close the connection",
        );
    }

    /// A VALID auth line with exactly `content` bytes BEFORE its newline
    /// (the newline is not part of the count — same rule as the gate). An
    /// unknown field pads it; serde ignores unknown fields.
    #[cfg(unix)]
    fn padded_token_line(content: usize) -> String {
        let head = "{\"type\":\"auth\",\"token\":\"secret-token\",\"pad\":\"";
        let tail = "\"}";
        assert!(content > head.len() + tail.len());
        let mut line = String::from(head);
        line.push_str(&"x".repeat(content - head.len() - tail.len()));
        line.push_str(tail);
        assert_eq!(line.len(), content);
        line.push('\n');
        line
    }

    /// issue #16, codex round 1: the second handshake line is capped as a
    /// WHOLE line, including whatever the BufReader pre-read together with
    /// the challenge. The gate only sees bytes as they are read, so a client
    /// that pipelined its oversized — otherwise perfectly valid — auth line
    /// behind the challenge had it served straight from the buffer without
    /// ever being counted: up to the whole 1 MiB buffer past the 16 KiB cap.
    #[cfg(unix)]
    #[test]
    fn challenge_round_counts_the_auth_line_preread_with_the_challenge() {
        use std::io::{BufRead, Write};
        use std::time::Duration;

        let (_dir, conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);

        // ONE write: the challenge and the oversized valid auth line. The
        // holder's first read pulls both into its buffer.
        let mut burst = challenge_line(GOOD_NONCE);
        burst.push_str(&padded_token_line(super::MAX_AUTH_LINE_BYTES + 2));
        writer.write_all(burst.as_bytes()).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("auth_proof"), "got: {line}");

        // Nothing more is sent: a holder that took the line for a valid
        // auth would simply sit and wait (the read below then hits its
        // timeout); the capped holder hangs up here.
        expect_holder_closed(
            &mut reader,
            "an oversized auth line pipelined behind the challenge must not authenticate",
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            conns.read().unwrap().is_empty(),
            "an oversized auth line must not register the conn"
        );
    }

    /// The cap stays a LINE length, not "anything pipelined" (review round
    /// 4 of #239 R4): an auth line of exactly `MAX_AUTH_LINE_BYTES`
    /// (newline excluded) pipelined behind the challenge authenticates and
    /// the business line pre-read after it is answered; one byte more does
    /// not.
    #[cfg(unix)]
    #[test]
    fn challenge_round_preread_auth_line_cap_is_exact() {
        use std::io::{BufRead, Write};

        const CAP: usize = super::MAX_AUTH_LINE_BYTES;
        let (_dir, _conns, sock) = token_mode_holder();

        let (mut writer, mut reader) = connect_client(&sock);
        let mut at_cap = challenge_line(GOOD_NONCE);
        at_cap.push_str(&padded_token_line(CAP));
        at_cap.push_str("{\"type\":\"list\"}\n");
        writer.write_all(at_cap.as_bytes()).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("auth_proof"), "got: {line}");
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("an auth line of exactly the cap authenticates");
        assert!(
            line.contains("list_result"),
            "the business line pre-read after it is still answered: {line}"
        );

        let (mut writer, mut reader) = connect_client(&sock);
        let mut over = challenge_line(GOOD_NONCE);
        over.push_str(&padded_token_line(CAP + 1));
        over.push_str("{\"type\":\"list\"}\n");
        writer.write_all(over.as_bytes()).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("auth_proof"), "got: {line}");
        expect_holder_closed(
            &mut reader,
            "one byte over the cap, pipelined behind the challenge, must not authenticate",
        );
    }

    /// Send the challenge and then a valid auth line of `content` bytes
    /// followed by `list`, and report what the holder did with the auth
    /// line. `newline_alone`: the auth line's newline is NOT sent with the
    /// line — it goes out in a later write, after the client has read the
    /// proof (so the line's bytes are already sitting in the holder's
    /// buffer, counted by `rearm_line_cap`, when the newline arrives).
    #[cfg(unix)]
    fn auth_line_verdict(content: usize, newline_alone: bool) -> &'static str {
        use std::io::{BufRead, Write};

        let (_dir, _conns, sock) = token_mode_holder();
        let (mut writer, mut reader) = connect_client(&sock);
        let auth = padded_token_line(content);
        let mut delivered = true;
        if newline_alone {
            let without_newline = auth.strip_suffix('\n').unwrap();
            writer
                .write_all(challenge_line(GOOD_NONCE).as_bytes())
                .unwrap();
            writer.write_all(without_newline.as_bytes()).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("auth_proof"), "got: {line}");
            // A holder that already refused the buffered bytes has hung up
            // by now: this write then fails, or the holder closes with the
            // just-written bytes still unread (the client sees a reset) —
            // either way that IS the verdict.
            delivered = writer.write_all(b"\n{\"type\":\"list\"}\n").is_ok();
        } else {
            let mut burst = challenge_line(GOOD_NONCE);
            burst.push_str(&auth);
            burst.push_str("{\"type\":\"list\"}\n");
            writer.write_all(burst.as_bytes()).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("auth_proof"), "got: {line}");
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => "closed",
            Ok(_) if line.contains("list_result") => "authenticated",
            Ok(_) => panic!("neither authenticated nor closed, got: {line}"),
            Err(e) if !delivered || e.kind() == std::io::ErrorKind::ConnectionReset => "closed",
            Err(e) => panic!("no verdict within the reply timeout: {e}"),
        }
    }

    /// issue #16, codex round 2: the cap on the second handshake line
    /// counts the bytes BEFORE the newline — on both paths that count them,
    /// the gate's `read` and `rearm_line_cap` over the pre-read buffer. The
    /// same bytes must get the same verdict whether the holder pre-read the
    /// whole line together with the challenge or its newline arrived in a
    /// later read. (It used to: newline included on one path, excluded on
    /// the other — a line of exactly the cap depended on segmentation.)
    #[cfg(unix)]
    #[test]
    fn auth_line_cap_verdict_does_not_depend_on_how_the_newline_arrives() {
        const CAP: usize = super::MAX_AUTH_LINE_BYTES;
        assert_eq!(auth_line_verdict(CAP, false), "authenticated");
        assert_eq!(
            auth_line_verdict(CAP, true),
            "authenticated",
            "the same line must pass however its newline arrives"
        );
        assert_eq!(auth_line_verdict(CAP + 1, false), "closed");
        assert_eq!(auth_line_verdict(CAP + 1, true), "closed");
    }

    /// A `Read` handing out fixed chunks, so the wire segmentation is the
    /// test's to decide — the real socket only offers whatever arrived.
    struct Segmented {
        chunks: std::collections::VecDeque<Vec<u8>>,
    }

    impl std::io::Read for Segmented {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(chunk) = self.chunks.front_mut() else {
                return Ok(0);
            };
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            chunk.drain(..n);
            if chunk.is_empty() {
                self.chunks.pop_front();
            }
            Ok(n)
        }
    }

    /// Drive the gate the way the holder drives it for the challenge round:
    /// first line, re-arm the cap over what is buffered, then the second
    /// line. `false` when the gate refuses the second line.
    fn second_line_is_accepted(chunks: Vec<Vec<u8>>) -> bool {
        use std::io::BufRead;
        use std::time::{Duration, Instant};

        let gate = super::AuthGate::new(
            Segmented {
                chunks: chunks.into(),
            },
            Some(Instant::now() + Duration::from_secs(30)),
        );
        let mut reader = BufReader::with_capacity(1024 * 1024, gate);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert!(first.ends_with('\n'), "the challenge line is the first chunk");
        let preread = reader.buffer().len();
        if !reader.get_ref().rearm_line_cap(reader.buffer()) {
            return false;
        }
        // The re-armed count must be exactly what is buffered of the line
        // in progress — never the newline, which is not part of the line.
        let counted = reader.get_ref().auth_line_bytes.get();
        if let Some(counted) = counted {
            let newline_in_buffer = reader.buffer().contains(&b'\n');
            assert_eq!(
                Some(counted),
                if newline_in_buffer { None } else { Some(preread) },
                "re-arm counted {counted} of {preread} buffered bytes"
            );
        }
        let mut second = String::new();
        reader.read_line(&mut second).is_ok()
    }

    /// issue #16, codex round 2: both counting paths — `rearm_line_cap`
    /// over the pre-read buffer and the gate's `read` — count the bytes
    /// before the newline only, so the verdict over one and the same line
    /// is the same for every segmentation. One chunk = one socket read:
    /// whatever shares a chunk with the challenge is pre-read and is judged
    /// by `rearm_line_cap`; the rest goes through the gate's `read`.
    #[test]
    fn auth_line_cap_counts_the_bytes_before_the_newline_only() {
        const CAP: usize = super::MAX_AUTH_LINE_BYTES;
        let challenge = b"{\"type\":\"auth_challenge\",\"nonce\":\"00\"}\n".to_vec();
        let xs = |n: usize| vec![b'x'; n];
        let newline = b"\n".to_vec();

        // Exactly the cap: the whole line pre-read with the challenge; the
        // line pre-read but its newline arriving in a later read; the line
        // split across reads; the line arriving after the challenge.
        assert!(second_line_is_accepted(vec![[challenge.clone(), xs(CAP), newline.clone()].concat()]));
        assert!(second_line_is_accepted(vec![
            [challenge.clone(), xs(CAP)].concat(),
            newline.clone()
        ]));
        assert!(second_line_is_accepted(vec![
            [challenge.clone(), xs(CAP / 2)].concat(),
            [xs(CAP - CAP / 2), newline.clone()].concat()
        ]));
        assert!(second_line_is_accepted(vec![
            challenge.clone(),
            [xs(CAP), newline.clone()].concat()
        ]));

        // One byte over the cap: refused in every one of those segmentations.
        assert!(!second_line_is_accepted(vec![
            [challenge.clone(), xs(CAP + 1), newline.clone()].concat()
        ]));
        assert!(!second_line_is_accepted(vec![
            [challenge.clone(), xs(CAP + 1)].concat(),
            newline.clone()
        ]));
        assert!(!second_line_is_accepted(vec![
            [challenge.clone(), xs(CAP)].concat(),
            [xs(1), newline.clone()].concat()
        ]));
        assert!(!second_line_is_accepted(vec![
            challenge,
            [xs(CAP + 1), newline].concat()
        ]));
    }

    /// #239 R4 (review round 4): the 16KiB cap bounds the AUTH LINE only.
    /// The BufReader's first read typically bundles the short auth with
    /// larger pipelined business messages (reviewer repro: 35B auth +
    /// 32KiB line was rejected as "auth too large"); a >16KiB auth LINE is
    /// still rejected; auth split across writes works; and post-auth
    /// messages of any size flow untouched.
    #[cfg(unix)]
    #[test]
    fn auth_line_cap_bounds_only_the_auth_line() {
        use std::io::{BufRead, Write};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        let _ = &server;

        let mut stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        // One write: 35B auth + a 32KiB business line + a list request.
        let mut pipelined = String::from("{\"type\":\"auth\",\"token\":\"secret-token\"}\n");
        pipelined.push_str(&"x".repeat(32 * 1024));
        pipelined.push('\n');
        pipelined.push_str("{\"type\":\"list\"}\n");
        stream.write_all(pipelined.as_bytes()).unwrap();

        let mut reader =
            std::io::BufReader::new(stream.try_clone().expect("clone for reply reads"));
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("holder must not reject a connection for large pipelined business data");
        assert!(
            line.contains("list_result"),
            "expected list_result for the pipelined list, got: {line}"
        );

        // Post-auth messages of any size flow untouched (parse-err'd, but
        // the connection stays alive and answers the next request).
        let mut oversized = String::from("{\"junk\":\"");
        oversized.push_str(&"y".repeat(256 * 1024));
        oversized.push_str("\":1}\n{\"type\":\"list\"}\n");
        let mut raw = stream;
        raw.write_all(oversized.as_bytes()).unwrap();
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("post-auth large message must not kill the connection");
        assert!(
            line.contains("list_result"),
            "expected a second list_result after a 256KiB post-auth line, got: {line}"
        );
    }

    /// #239 R4: a first line over the cap is hostile (unbounded-memory
    /// drip) and must close the connection even though the deadline has
    /// not fired.
    #[cfg(unix)]
    #[test]
    fn oversized_auth_line_closes_the_connection() {
        use std::io::{Read, Write};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        let _ = &server;

        let mut stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut hostile = "a".repeat(17 * 1024);
        hostile.push('\n');
        stream.write_all(hostile.as_bytes()).unwrap();

        let start = std::time::Instant::now();
        let mut probe = [0u8; 16];
        let n = stream
            .read(&mut probe)
            .expect("read after oversized auth line");
        assert_eq!(n, 0, "oversized auth line must close the connection");
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "rejection must be immediate, not wait for the deadline"
        );
    }

    /// #239 R4: an auth line arriving in fragments (multiple writes) must
    /// authenticate once the newline finally lands.
    #[cfg(unix)]
    #[test]
    fn fragmented_auth_line_still_authenticates() {
        use std::io::{BufRead, Write};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        let _ = &server;

        let mut stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let full = "{\"type\":\"auth\",\"token\":\"secret-token\"}\n";
        let (head, tail) = full.split_at(full.len() / 2);
        stream.write_all(head.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        stream.write_all(tail.as_bytes()).unwrap();
        stream.write_all(b"{\"type\":\"list\"}\n").unwrap();

        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("fragmented auth must authenticate");
        assert!(
            line.contains("list_result"),
            "expected list_result after fragmented auth, got: {line}"
        );
    }

    /// #239 R4 (review round 3): the handshake reader is the connection's
    /// ONE BufReader — bytes it pre-read past the auth line (pipelined
    /// `hello`/`list` sent in the same write as `auth`, the normal client
    /// behavior on Windows TCP) must survive into the message loop, not be
    /// dropped with a temporary reader.
    #[cfg(unix)]
    #[test]
    fn messages_pipelined_with_auth_are_not_swallowed() {
        use std::io::{BufRead, Write};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.ipc_token = Some("secret-token".to_string());
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || holder.run_accept_loop(listener).unwrap());
        let _ = &server;

        let mut stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // ONE write: auth + list back-to-back — the regression is a
        // temporary handshake reader buffering the `list` and dropping it.
        let pipelined = "{\"type\":\"auth\",\"token\":\"secret-token\"}\n{\"type\":\"list\"}\n";
        stream.write_all(pipelined.as_bytes()).unwrap();

        // The list REPLY must arrive: it proves the pipelined `list` was
        // dispatched. do_list answers msg_type "list_result" (the sessions
        // array is skipped when empty, so match the type).
        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("holder must reply to the pipelined list");
        assert!(
            line.contains("list_result"),
            "expected a list_result reply, got: {line}"
        );
    }

    /// issue #16 (omtc lane, codex round 9, finding 5): `stop()` removes the
    /// endpoint file only while it is still this holder's. Without a check
    /// set (the library default) it goes, as it always did.
    #[cfg(unix)]
    #[test]
    fn stop_removes_the_endpoint_file_only_while_it_is_still_the_holder_s() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");

        // Default: no check — the file is this holder's.
        let bound = Listener::bind(&sock).unwrap();
        drop(bound);
        assert!(sock.exists());
        let holder = PtyHolder::new(sock.to_str().unwrap());
        holder.stop();
        assert!(!sock.exists(), "without a check the endpoint file is removed");

        // A successor's endpoint is at the path by now: not this holder's.
        let successor = Listener::bind(&sock).unwrap();
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.set_endpoint_owner_check(|| false);
        holder.stop();
        assert!(sock.exists(), "not this holder's to remove");
        drop(successor);

        // A check that says yes removes it.
        let mut holder = PtyHolder::new(sock.to_str().unwrap());
        holder.set_endpoint_owner_check(|| true);
        holder.stop();
        assert!(!sock.exists());
    }

    /// #239 R4 (review round 2): the handshake deadline is ABSOLUTE, not a
    /// per-read timeout. A slow drip (one byte at a time — every individual
    /// read completes well inside any socket timeout) must still be closed
    /// by the deadline; under the old per-read behavior this connection
    /// would never be closed, and a correct token on a fresh connection
    /// must keep working afterwards.
    #[cfg(unix)]
    #[test]
    fn auth_deadline_is_absolute_not_per_read() {
        use std::io::{Read, Write};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty.sock");
        let mut holder_raw = PtyHolder::new(sock.to_str().unwrap());
        holder_raw.ipc_token = Some("secret-token".to_string());
        holder_raw.auth_deadline = Duration::from_millis(700);
        let holder = Arc::new(holder_raw);
        let server_holder = Arc::clone(&holder);
        // Bind BEFORE spawning so the test's connects can't race the bind.
        let listener = Listener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            server_holder.run_accept_loop(listener).unwrap();
        });

        // Slow drip: each byte lands promptly, so only an absolute deadline
        // can close this connection.
        let mut drip = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        drip.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let start = std::time::Instant::now();
        let mut closed = false;
        for _ in 0..40 {
            if drip.write_all(b"{").is_err() {
                closed = true; // peer closed while we were writing
                break;
            }
            let mut probe = [0u8; 1];
            match drip.read(&mut probe) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(_) => panic!("drip peer must never receive data"),
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {
                    closed = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        if !closed {
            // The connection must be closed by now (deadline 700ms + 1s
            // read-wake slack ≪ 5s). Under a per-read timeout this read
            // times out instead of seeing EOF.
            let mut probe = [0u8; 1];
            assert_eq!(
                drip.read(&mut probe).unwrap(),
                0,
                "slow-drip connection must be closed by the absolute auth deadline"
            );
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "drip connection outlived the absolute deadline"
        );

        // A correct token on a fresh connection still authenticates — the
        // deadline machinery must not have broken the legit path.
        let mut good = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        good.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let auth_line = serde_json::to_string(&HolderMessage {
            msg_type: "auth".into(),
            token: Some("secret-token".to_string()),
            ..Default::default()
        })
        .unwrap()
            + "\n";
        good.write_all(auth_line.as_bytes()).unwrap();
        let mut probe = [0u8; 1];
        // No broadcast traffic is expected here; the assertion is that the
        // connection STAYS OPEN (read would return 0/err if the handler had
        // closed it over a failed handshake).
        match good.read(&mut probe) {
            Ok(0) => panic!("correct-token connection must not be closed"),
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => panic!("unexpected error on legit connection: {e}"),
        }

        holder.stop();
        let _ = server.join();
    }

    #[cfg(unix)]
    #[test]
    fn gated_conn_respects_the_credit_cap_and_replenish() {
        let (conn, _read_end) = test_conn();
        conn.credit_gated.store(true, Ordering::Relaxed);
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(
                conn.try_take_credit("sess-1"),
                "initial grant must cover the cap"
            );
        }
        assert!(!conn.try_take_credit("sess-1"), "cap exhausted");
        assert!(!conn.try_take_credit("sess-1"), "still exhausted");
        conn.replenish_credits("sess-1", 1);
        assert!(conn.try_take_credit("sess-1"), "replenish frees a chunk");
        assert!(!conn.try_take_credit("sess-1"), "and only one");
        // Replenish is capped at the initial grant.
        conn.replenish_credits("sess-1", 100);
        let cnt = conn.credits.lock().unwrap();
        assert_eq!(
            cnt.get("sess-1").copied(),
            Some(OUTPUT_CREDIT_CHUNKS),
            "cap must not grow beyond the initial grant"
        );
    }

    #[cfg(unix)]
    #[test]
    fn take_credit_wait_times_out_when_starved() {
        let (conn, _read_end) = test_conn();
        conn.credit_gated.store(true, Ordering::Relaxed);
        // Drain the initial grant so the pool is genuinely empty.
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(conn.try_take_credit("sess-1"));
        }
        let started = std::time::Instant::now();
        assert!(!conn.take_credit_wait("sess-1", std::time::Duration::from_millis(120)));
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(100),
            "must actually wait, not spin"
        );
        // A replenish from another thread wakes the waiter.
        let conn = std::sync::Arc::new(conn);
        let waker_conn = conn.clone();
        let waker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            waker_conn.replenish_credits("sess-1", 1);
        });
        assert!(conn.take_credit_wait("sess-1", std::time::Duration::from_secs(2)));
        waker.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stalled_conn_starves_alone_and_never_drains_the_healthy_pool() {
        // Codex round 1 regression: with two gated conns, a conn stuck at
        // zero credits must not drain the healthy conn's pool while the
        // acquisition loop waits — and once the stalled conn is
        // replenished, exactly ONE credit per conn is consumed for the
        // one frame about to be read.
        let healthy = std::sync::Arc::new(HolderConn::new(
            std::os::unix::net::UnixStream::pair().unwrap().1,
        ));
        let stalled = std::sync::Arc::new(HolderConn::new(
            std::os::unix::net::UnixStream::pair().unwrap().1,
        ));
        healthy.credit_gated.store(true, Ordering::Relaxed);
        stalled.credit_gated.store(true, Ordering::Relaxed);
        // Keep the read ends alive so the writer threads never die.
        let _keep_a = std::os::unix::net::UnixStream::pair();
        let mut conns: HashMap<usize, Arc<HolderConn>> = HashMap::new();
        conns.insert(1, healthy.clone());
        conns.insert(2, stalled.clone());

        // Drain the stalled conn to zero.
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(stalled.try_take_credit("sess-1"));
        }
        let healthy_before = healthy
            .credits
            .lock()
            .unwrap()
            .get("sess-1")
            .copied()
            .unwrap_or(OUTPUT_CREDIT_CHUNKS);

        // Acquisition blocks on the stalled conn; the healthy pool must
        // stay untouched while it waits.
        let conns_bg = Arc::new(RwLock::new(conns));
        let bg = conns_bg.clone();
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = done.clone();
        let worker = std::thread::spawn(move || {
            let stalls = std::sync::Mutex::new(HashSet::new());
            acquire_output_credits(&bg, &stalls, "sess-1");
            done_bg.store(true, Ordering::Relaxed);
        });
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert!(
            !done.load(Ordering::Relaxed),
            "acquisition must still wait for the stalled conn"
        );
        {
            let c = healthy.credits.lock().unwrap();
            assert_eq!(
                c.get("sess-1").copied(),
                Some(healthy_before),
                "the healthy conn's pool must not drain while another conn is stalled"
            );
        }

        // Replenish the stalled conn: acquisition completes, consuming
        // exactly one credit per conn.
        stalled.replenish_credits("sess-1", 2);
        worker.join().unwrap();
        assert!(done.load(Ordering::Relaxed));
        {
            let c = healthy.credits.lock().unwrap();
            assert_eq!(
                c.get("sess-1").copied(),
                Some(healthy_before - 1),
                "one credit consumed for one frame"
            );
        }
        {
            let c = stalled.credits.lock().unwrap();
            assert_eq!(
                c.get("sess-1").copied(),
                Some(1),
                "2 replenished, 1 consumed"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn credit_pools_are_per_session_and_session_exit_clears_them() {
        // Codex round 3: pools are per (conn, session) — one session's
        // exhausted grant must not block another session's output, and an
        // exited session's pool is dropped so a reused id starts fresh.
        let (conn, _read_end) = test_conn();
        conn.credit_gated.store(true, Ordering::Relaxed);
        // Session A exhausts its own grant.
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(conn.try_take_credit("sess-a"), "initial grant for A");
        }
        assert!(!conn.try_take_credit("sess-a"), "A is exhausted");
        // Session B's pool is independent — full grant of its own.
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(
                conn.try_take_credit("sess-b"),
                "B must never wait on A's exhausted pool"
            );
        }
        // Session exit cleanup: the pool is dropped, not reused.
        conn.remove_session_credits("sess-b");
        let cnt = conn.credits.lock().unwrap();
        assert!(
            !cnt.contains_key("sess-b"),
            "an exited session's pool must not linger"
        );
        drop(cnt);
        assert!(
            conn.try_take_credit("sess-b"),
            "a fresh session re-grants from scratch"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stalled_pair_is_suspended_not_evicted_and_other_sessions_keep_gated_delivery() {
        // Codex round 4: one session's credit starvation on a conn must not
        // evict the conn — another session on the SAME conn keeps its gated
        // delivery, and the starved pair resumes on the next replenish.
        let conn = std::sync::Arc::new(HolderConn::new(
            std::os::unix::net::UnixStream::pair().unwrap().1,
        ));
        let _keep_read = std::os::unix::net::UnixStream::pair();
        conn.credit_gated.store(true, Ordering::Relaxed);
        let mut conns: HashMap<usize, Arc<HolderConn>> = HashMap::new();
        conns.insert(1, conn.clone());
        let conns = Arc::new(RwLock::new(conns));
        let stalls = Arc::new(std::sync::Mutex::new(HashSet::new()));

        // Session A exhausts the conn's pool; its pair hits the deadline and
        // is suspended (simulated here by pre-marking — the 20 s window is
        // not worth a wall-clock test).
        for _ in 0..OUTPUT_CREDIT_CHUNKS {
            assert!(conn.try_take_credit("sess-a"));
        }
        stalls.lock().unwrap().insert((1, "sess-a".to_string()));

        // Acquisition for the starved session no longer blocks: the pair is
        // skipped, and the conn stays in the broadcast set.
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = done.clone();
        let conns_bg = conns.clone();
        let stalls_bg = stalls.clone();
        let worker = std::thread::spawn(move || {
            acquire_output_credits(&conns_bg, &stalls_bg, "sess-a");
            done_bg.store(true, Ordering::Relaxed);
        });
        worker.join().unwrap();
        assert!(
            done.load(Ordering::Relaxed),
            "suspended pair must not block"
        );
        assert!(
            conns.read().unwrap().contains_key(&1),
            "the conn must NOT be evicted"
        );

        // The healthy session B on the same conn still gets gated delivery
        // through the real acquisition path (its own pool).
        let conns_b = conns.clone();
        let stalls_b = stalls.clone();
        let worker_b = std::thread::spawn(move || {
            acquire_output_credits(&conns_b, &stalls_b, "sess-b");
        });
        worker_b.join().expect("session B acquisition must succeed");

        // Replenish restores the suspended pair's seat: the next
        // acquisition sees credits on the marked pair and clears the mark.
        conn.replenish_credits("sess-a", 1);
        let conns_r = conns.clone();
        let stalls_r = stalls.clone();
        let worker_r = std::thread::spawn(move || {
            acquire_output_credits(&conns_r, &stalls_r, "sess-a");
        });
        worker_r.join().expect("recovery acquisition must succeed");
        assert!(
            !stalls.lock().unwrap().contains(&(1, "sess-a".to_string())),
            "credits on a suspended pair must clear the stall mark"
        );
    }

    #[test]
    fn credit_opt_in_serde_roundtrip_and_legacy_default() {
        // New client hello.
        let msg = HolderMessage {
            msg_type: "hello".into(),
            credit_opt_in: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"credit_opt_in\":true"), "json: {json}");
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert!(back.credit_opt_in);

        // Legacy client JSON: field absent → defaults false (never gated).
        let legacy: HolderMessage = serde_json::from_str(r#"{"type":"auth","token":"t"}"#).unwrap();
        assert!(!legacy.credit_opt_in);
    }

    #[test]
    fn output_credit_message_roundtrip() {
        let msg = HolderMessage {
            msg_type: "output_credit".into(),
            session_id: "sess-1".into(),
            credits: 1,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.msg_type, "output_credit");
        assert_eq!(back.credits, 1);
    }

    // ── HolderMessage serialization ──────────────────────────────────────────

    #[test]
    fn holder_message_round_trip_minimal() {
        let msg = HolderMessage {
            msg_type: "list".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        // Zero/empty fields must be skipped (skip_serializing_if guards).
        assert!(json.contains(r#""type":"list""#));
        assert!(!json.contains("session_id"));
        assert!(!json.contains("cols"));
        assert!(!json.contains("rows"));
        assert!(!json.contains("exit_code"));

        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.msg_type, "list");
        assert_eq!(back.cols, 0);
        assert_eq!(back.rows, 0);
    }

    #[test]
    fn holder_message_round_trip_full() {
        let mut env = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        let msg = HolderMessage {
            msg_type: "create".into(),
            session_id: "abc-123".into(),
            cmd: "/bin/bash".into(),
            args: vec!["-l".into()],
            cwd: "/home/user".into(),
            env,
            cols: 120,
            rows: 40,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.msg_type, "create");
        assert_eq!(back.session_id, "abc-123");
        assert_eq!(back.cmd, "/bin/bash");
        assert_eq!(back.args, vec!["-l"]);
        assert_eq!(back.cwd, "/home/user");
        assert_eq!(
            back.env.get("TERM").map(String::as_str),
            Some("xterm-256color")
        );
        assert_eq!(back.cols, 120);
        assert_eq!(back.rows, 40);
    }

    #[test]
    fn holder_message_status_fields() {
        let msg = HolderMessage {
            msg_type: "status".into(),
            session_id: "s1".into(),
            status: "exited".into(),
            exit_code: 1,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""exit_code":1"#));
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.status, "exited");
        assert_eq!(back.exit_code, 1);
    }

    #[test]
    fn holder_message_zero_exit_code_skipped_in_json() {
        // exit_code == 0 must be skipped (is_zero guard)
        let msg = HolderMessage {
            msg_type: "status".into(),
            session_id: "s2".into(),
            status: "exited".into(),
            exit_code: 0,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            !json.contains("exit_code"),
            "exit_code=0 should be omitted, got: {json}"
        );
    }

    #[test]
    fn holder_message_sessions_field_round_trip() {
        let sessions = vec![
            SessionInfo {
                id: "s1".into(),
                cmd: "bash".into(),
                running: true,
                pid: 1234,
                cmdline: "vim src/main.rs".into(),
                preview: "line1\nline2".into(),
                tty: "/dev/pts/7".into(),
                name: "editor".into(),
            },
            SessionInfo {
                id: "s2".into(),
                cmd: "vim".into(),
                running: false,
                pid: 5678,
                cmdline: String::new(),
                preview: String::new(),
                tty: String::new(),
                name: String::new(),
            },
        ];
        let msg = HolderMessage {
            msg_type: "list_result".into(),
            sessions,
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.sessions.len(), 2);
        assert_eq!(back.sessions[0].id, "s1");
        assert!(back.sessions[0].running);
        assert_eq!(back.sessions[1].pid, 5678);
        assert!(!back.sessions[1].running);
    }

    #[test]
    fn holder_message_empty_sessions_skipped_in_json() {
        let msg = HolderMessage {
            msg_type: "list_result".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            !json.contains("sessions"),
            "empty sessions vec should be omitted, got: {json}"
        );
    }

    // ── SessionInfo serialization ────────────────────────────────────────────

    #[test]
    fn session_info_round_trip() {
        let info = SessionInfo {
            id: "xyz".into(),
            cmd: "zsh".into(),
            running: true,
            pid: 42,
            cmdline: "python repl.py".into(),
            preview: ">>> print(1)\n1".into(),
            tty: "/dev/ttys003".into(),
            name: "repl".into(),
        };
        let json = serde_json::to_string(&info).unwrap();
        let back: SessionInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "xyz");
        assert_eq!(back.cmd, "zsh");
        assert!(back.running);
        assert_eq!(back.tty, "/dev/ttys003");
        assert_eq!(back.pid, 42);
        assert_eq!(back.cmdline, "python repl.py");
        assert_eq!(back.preview, ">>> print(1)\n1");
        assert_eq!(back.name, "repl");
    }

    #[test]
    fn session_info_old_json_without_new_fields_parses_with_defaults() {
        // HOLDER < 1.2.0 holders never send cmdline/preview, and holders
        // before 1.2.1 never send tty; pre-1.4.0 holders never send name —
        // new clients must deserialize them as empty strings, not error
        // (guard degrades off).
        let json = r#"{"id":"old","cmd":"bash","running":true,"pid":7}"#;
        let back: SessionInfo = serde_json::from_str(json).unwrap();
        assert_eq!(back.cmdline, "");
        assert_eq!(back.preview, "");
        assert_eq!(back.tty, "");
        assert_eq!(back.name, "");
    }

    #[test]
    fn session_info_empty_new_fields_skipped_in_json() {
        let info = SessionInfo {
            id: "s".into(),
            cmd: "bash".into(),
            running: true,
            pid: 1,
            cmdline: String::new(),
            preview: String::new(),
            tty: String::new(),
            name: String::new(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(
            !json.contains("cmdline")
                && !json.contains("preview")
                && !json.contains("tty")
                && !json.contains("name"),
            "empty cmdline/preview/tty/name should be omitted, got: {json}"
        );
    }

    #[test]
    fn list_detail_flag_round_trip_and_default_absent() {
        let plain = serde_json::to_string(&HolderMessage {
            msg_type: "list".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            !plain.contains("detail"),
            "detail=false must be omitted for old-holder compatibility, got: {plain}"
        );
        let detailed = serde_json::to_string(&HolderMessage {
            msg_type: "list".into(),
            detail: true,
            ..Default::default()
        })
        .unwrap();
        assert!(detailed.contains(r#""detail":true"#));
        // Old holders ignore unknown fields, but a plain list reply from an
        // old holder must still parse into the new struct.
        let back: HolderMessage = serde_json::from_str(&plain).unwrap();
        assert!(!back.detail);
    }

    // ── Path helpers ─────────────────────────────────────────────────────────

    #[test]
    fn holder_socket_path_ends_with_pty_sock() {
        let p = holder_socket_path();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("pty.sock"));
        // The parent directory must be named ".omt" (the config dir).
        let parent_name = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str());
        assert_eq!(parent_name, Some(".omt"));
    }

    #[test]
    fn holder_pid_path_ends_with_pty_holder_pid() {
        let p = holder_pid_path();
        assert_eq!(
            p.file_name().and_then(|s| s.to_str()),
            Some("pty-holder.pid")
        );
        let parent_name = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str());
        assert_eq!(parent_name, Some(".omt"));
    }

    #[test]
    fn socket_and_pid_paths_share_same_dir() {
        let sock = holder_socket_path();
        let pid = holder_pid_path();
        assert_eq!(sock.parent(), pid.parent());
    }

    /// Verify the path functions honour the HOME environment variable.
    /// Uses `unsafe` because `set_var` mutates global state.
    /// This test is intentionally serial-friendly: it restores HOME after use.
    #[test]
    fn recently_exited_pushed_on_wait_thread_exit() {
        use omt_common::reconcile::ExitRecord;
        use std::collections::VecDeque;
        use std::sync::{Arc, RwLock};
        let lru: Arc<RwLock<VecDeque<ExitRecord>>> = Arc::new(RwLock::new(VecDeque::new()));
        push_recently_exited(&lru, "sid-1", 0);
        push_recently_exited(&lru, "sid-2", 137);
        let snap = lru.read().unwrap();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].id, "sid-1");
        assert_eq!(snap[0].exit_code, 0);
        assert_eq!(snap[1].id, "sid-2");
        assert_eq!(snap[1].exit_code, 137);
    }

    #[test]
    fn recently_exited_capped_at_100() {
        use omt_common::reconcile::ExitRecord;
        use std::collections::VecDeque;
        use std::sync::{Arc, RwLock};
        let lru: Arc<RwLock<VecDeque<ExitRecord>>> = Arc::new(RwLock::new(VecDeque::new()));
        for i in 0..150 {
            push_recently_exited(&lru, &format!("sid-{}", i), 0);
        }
        let snap = lru.read().unwrap();
        assert_eq!(snap.len(), 100);
        assert_eq!(
            snap.front().unwrap().id,
            "sid-50",
            "oldest 50 should be evicted"
        );
        assert_eq!(snap.back().unwrap().id, "sid-149");
    }

    #[test]
    fn recently_exited_evicts_older_than_60min() {
        use chrono::{Duration, Utc};
        use omt_common::reconcile::ExitRecord;
        use std::collections::VecDeque;
        use std::sync::{Arc, RwLock};
        let lru: Arc<RwLock<VecDeque<ExitRecord>>> = Arc::new(RwLock::new(VecDeque::new()));
        // Inject a stale entry directly (older than 60 min).
        lru.write().unwrap().push_back(ExitRecord {
            id: "old".into(),
            exit_code: 0,
            exited_at: Utc::now() - Duration::minutes(RECENTLY_EXITED_TTL_MIN + 1),
        });
        push_recently_exited(&lru, "fresh", 0);
        let snap = lru.read().unwrap();
        assert_eq!(snap.len(), 1, "stale entry should be evicted");
        assert_eq!(snap.front().unwrap().id, "fresh");
    }

    #[cfg(unix)]
    #[test]
    fn resize_broadcasts_applied_geometry() {
        use std::io::BufRead as _;

        let args = vec!["0.1".to_string()];
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-resize", "/bin/sleep", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-resize".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(9, Arc::new(HolderConn::new(writer)));
        let recently_exited = Arc::new(RwLock::new(VecDeque::new()));

        dispatch(
            &HolderMessage {
                msg_type: "resize".into(),
                session_id: "sid-resize".into(),
                cols: 153,
                rows: 46,
                ..Default::default()
            },
            9,
            &test_ctx(
                &sessions,
                &recently_exited,
                &conns,
                test_outbound_with("sid-resize", &conns),
            ),
        );

        let mut line = String::new();
        BufReader::new(reader)
            .read_line(&mut line)
            .expect("applied resize confirmation");
        let confirmation: HolderMessage =
            serde_json::from_str(line.trim_end()).expect("resize confirmation json");
        assert_eq!(confirmation.msg_type, "resize");
        assert_eq!(confirmation.session_id, "sid-resize");
        assert_eq!(confirmation.cols, 153);
        assert_eq!(confirmation.rows, 46);

        let _ = session.wait();
        session.close();
    }

    #[cfg(unix)]
    #[test]
    fn failed_resize_does_not_broadcast_confirmation() {
        use std::io::{BufRead as _, ErrorKind};

        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-resize-failed", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();
        session.close();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-resize-failed".into(), session);

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(100)))
            .expect("set read timeout");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(10, Arc::new(HolderConn::new(writer)));

        dispatch(
            &HolderMessage {
                msg_type: "resize".into(),
                session_id: "sid-resize-failed".into(),
                cols: 153,
                rows: 46,
                ..Default::default()
            },
            10,
            &test_ctx(
                &sessions,
                &Arc::new(RwLock::new(VecDeque::new())),
                &conns,
                test_outbound(),
            ),
        );

        let mut line = String::new();
        let error = BufReader::new(reader)
            .read_line(&mut line)
            .expect_err("failed resize must not be confirmed");
        assert!(
            matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            "unexpected read error: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_result_includes_trailing_cursor_cup() {
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-cursor", "/usr/bin/true", &args, "", &env, 20, 3)
                .expect("start test pty"),
        );
        let _ = session.wait();
        session.append_output(b"first\r\nsecond\r\nthird\r\nfourth");
        let (cursor_row, cursor_col) = session.cursor_position();
        let expected_cup = format!("\x1b[{};{}H", cursor_row + 1, cursor_col + 1);

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-cursor".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));

        do_snapshot(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-cursor".into(),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &test_outbound_with("sid-cursor", &conns),
            &test_last_page_shared(),
        );

        let mut line = String::new();
        let mut reader = BufReader::new(reader);
        reader.read_line(&mut line).expect("snapshot result line");
        let result: HolderMessage =
            serde_json::from_str(line.trim_end()).expect("snapshot result json");
        let snapshot = STANDARD.decode(&result.data).expect("snapshot base64");
        let snapshot_text = String::from_utf8_lossy(&snapshot);

        assert_eq!(result.msg_type, "snapshot_result");
        // Applied-geometry report (issue #174): the snapshot result must
        // carry the geometry the snapshot rendered at (start_pty: 20x3).
        assert_eq!(result.cols, 20, "cols must match the vt geometry");
        assert_eq!(result.rows, 3, "rows must match the vt geometry");
        assert!(
            result.message.is_empty(),
            "cursor metadata must not be sent separately: {:?}",
            result.message
        );
        assert!(
            snapshot_text.ends_with(&expected_cup),
            "snapshot must end with cursor CUP {:?}, got: {:?}",
            expected_cup,
            &snapshot_text[snapshot_text.len().saturating_sub(20)..],
        );
        session.close();
    }

    /// gitea#8 M2 (codex r4 F15): through the REAL do_create lifecycle the
    /// exited verdict arrives strictly AFTER every output frame — the read
    /// loop signals completion (handshake), the verdict stages behind all
    /// staged output, and the sender ships the FIFO in order.
    #[cfg(unix)]
    #[test]
    fn exited_verdict_ships_after_all_output_through_do_create() {
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let recently_exited: Arc<RwLock<VecDeque<ExitRecord>>> =
            Arc::new(RwLock::new(VecDeque::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        conns
            .write()
            .unwrap()
            .insert(3, Arc::new(HolderConn::new(writer)));

        do_create(
            &HolderMessage {
                msg_type: "create".into(),
                session_id: "sid-exit-order".into(),
                cmd: "/bin/bash".into(),
                args: vec![
                    "-c".to_string(),
                    "echo one; echo two; echo three".to_string(),
                ],
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                ..Default::default()
            },
            0,
            None,
            &Arc::new(std::sync::Mutex::new(())),
            &sessions,
            &recently_exited,
            &conns,
            &Arc::new(std::sync::Mutex::new(HashSet::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &Arc::new(RwLock::new(HashMap::new())),
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );

        // Read everything the session produces until the exited verdict;
        // bounded by the child's lifetime (echo + exit is instant).
        let mut reader = BufReader::new(reader);
        reader
            .get_ref()
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("set read timeout");
        let mut types: Vec<String> = Vec::new();
        let mut output_text = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "no exited verdict arrived"
            );
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            let msg: HolderMessage = serde_json::from_str(line.trim_end()).expect("message json");
            let is_exit = msg.msg_type == "status" && msg.status == "exited";
            if msg.msg_type == "output" {
                output_text.push_str(&String::from_utf8_lossy(
                    &STANDARD.decode(&msg.data).unwrap_or_default(),
                ));
            }
            types.push(msg.msg_type.clone());
            if is_exit {
                break;
            }
        }
        let exited_pos = types.len() - 1;
        let first_output = types
            .iter()
            .position(|t| t == "output")
            .expect("the session produced output");
        // The creation "running" status (do_create's direct broadcast)
        // legitimately precedes everything; between the session's FIRST
        // output frame and the final verdict NOTHING may intervene.
        assert!(
            !types[first_output..exited_pos]
                .iter()
                .any(|t| t == "status"),
            "no status may intervene between the output and the verdict: {:?}",
            types
        );
        // The session's whole output actually arrived (codex r5: the test
        // must not stop at the verdict without proving the tail shipped).
        for word in ["one", "two", "three"] {
            assert!(
                output_text.contains(word),
                "output must contain {word:?}: {:?}",
                output_text
            );
        }
        // NOTHING may follow the verdict: the closed claim forbids every
        // producer from enqueuing behind it. A short WouldBlock window on
        // the socket proves the queue is empty (the sender thread has
        // nothing left to flush).
        reader
            .get_ref()
            .set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .expect("set tail read timeout");
        let mut tail = String::new();
        match reader.read_line(&mut tail) {
            Err(e) => assert!(
                matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ),
                "unexpected tail error: {e}"
            ),
            Ok(0) => {}
            Ok(_) => panic!("a message arrived after the exit verdict: {tail}"),
        }
    }

    /// gitea#8 M2 (codex review F10): a snapshot_result committed AFTER
    /// output frames must never overtake them — the session's wire-order
    /// staging FIFO is the total order between the two.
    #[cfg(unix)]
    #[test]
    fn snapshot_result_rides_the_wire_order_fifo_behind_output_frames() {
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-fifo", "/usr/bin/true", &args, "", &env, 20, 3)
                .expect("start test pty"),
        );
        let _ = session.wait();
        session.append_output(b"line-one\r\nline-two\r\n");

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-fifo".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));

        // A staging FIFO exactly like do_create's: commits enqueue, the
        // sender thread dispatches in enqueue order.
        let outbound = test_outbound_with("sid-fifo", &conns);
        let stage_tx = outbound
            .read()
            .unwrap()
            .get("sid-fifo")
            .cloned()
            .expect("staging entry");

        // Output frames committed BEFORE the snapshot request.
        for i in 0..2 {
            stage_tx
                .tx
                .try_send(StagedMsg::Broadcast(HolderMessage {
                    msg_type: "output".into(),
                    session_id: "sid-fifo".into(),
                    data: STANDARD.encode(format!("early-{i}").as_bytes()),
                    ..Default::default()
                }))
                .expect("stage early output");
        }

        do_snapshot(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-fifo".into(),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &test_last_page_shared(),
        );

        let mut reader = BufReader::new(reader);
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..3 {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end()).expect("staged message json");
            seen.push(msg.msg_type);
        }
        assert_eq!(
            seen,
            vec![
                "output".to_string(),
                "output".to_string(),
                "snapshot_result".to_string()
            ],
            "the snapshot result must ship BEHIND the earlier output frames"
        );
        session.close();
    }

    /// gitea#8 M3: a refresh carrying SnapshotRequestV2 is answered by a
    /// V2 transaction — BEGIN/CHUNK/END frames as `snapshot_v2` messages
    /// riding the session FIFO BEHIND earlier output, with the identity,
    /// geometry and axis flags folded into BEGIN.
    #[cfg(unix)]
    #[test]
    fn v2_request_ships_frames_behind_output() {
        use omt_common::proto::v3::{SnapshotPhaseV2, SnapshotRequestV2};
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-v2", "/usr/bin/true", &args, "", &env, 80, 24).expect("start test pty"),
        );
        let _ = session.wait();
        session.append_output(b"v2-line\r\n");

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-v2".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));

        let outbound = test_outbound_with("sid-v2", &conns);
        let stage_tx = outbound
            .read()
            .unwrap()
            .get("sid-v2")
            .cloned()
            .expect("staging entry");
        stage_tx
            .tx
            .try_send(StagedMsg::Broadcast(HolderMessage {
                msg_type: "output".into(),
                session_id: "sid-v2".into(),
                data: STANDARD.encode(b"early".as_slice()),
                ..Default::default()
            }))
            .expect("stage early output");

        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());
        let holder_gen = fresh_holder_gen();
        let req = SnapshotRequestV2 {
            version: 2,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x55; 16],
        };
        let source_id_b64 = STANDARD.encode([0x33u8; 32]);
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-v2".into(),
                max_bytes: 65536,
                snapshot_v2_req: Some(STANDARD.encode(req.encode_to_vec())),
                source_id: source_id_b64,
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &holder_gen,
            &test_last_page_shared(),
        );

        let mut reader = BufReader::new(reader);
        let mut seen: Vec<String> = Vec::new();
        let mut frames: Vec<omt_common::proto::v3::SnapshotFrameV2> = Vec::new();
        for _ in 0..4 {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end()).expect("staged message json");
            seen.push(msg.msg_type.clone());
            if msg.msg_type == "snapshot_v2" {
                let bytes = STANDARD.decode(&msg.data).expect("frame base64");
                frames.push(
                    omt_common::proto::v3::SnapshotFrameV2::decode(bytes.as_slice())
                        .expect("frame proto"),
                );
            }
        }
        assert_eq!(
            seen[0], "output",
            "the V2 frames ship BEHIND earlier output"
        );
        assert!(seen[1..].iter().all(|t| t == "snapshot_v2"));
        let phases: Vec<i32> = frames.iter().map(|f| f.phase).collect();
        assert_eq!(
            phases,
            vec![
                SnapshotPhaseV2::BeginMeta as i32,
                SnapshotPhaseV2::Chunk as i32,
                SnapshotPhaseV2::End as i32
            ],
            "BEGIN → CHUNK → END in order"
        );
        for frame in &frames {
            omt_common::snapshot_v2::validate_frame(frame, "sid-v2")
                .expect("holder V2 frames validate");
            let id = frame.identity.as_ref().expect("identity on every frame");
            assert_eq!(id.sid, "sid-v2");
            assert_eq!(id.viewer_id, vec![0x11; 32]);
            assert_eq!(id.viewer_conn_gen, vec![0x22; 16]);
            assert_eq!(id.req_id, vec![0x55; 16]);
            assert_eq!(id.source_id, vec![0x33; 32]);
            assert_eq!(id.holder_gen, holder_gen.to_vec());
            assert!(!id.snapshot_id.is_empty(), "emitter-allocated snapshot id");
        }
        session.close();
    }

    /// gitea#8 M3: a duplicate of an ENDED transaction is answered with an
    /// ABORT carrying the ORIGINAL snapshot id (already-completed) — the
    /// no-reopen invariant on the wire.
    #[cfg(unix)]
    #[test]
    fn v2_duplicate_of_ended_transaction_aborts_with_original_id() {
        use omt_common::proto::v3::{SnapshotPhaseV2, SnapshotRequestV2};
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-v2dup", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-v2dup".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound_with("sid-v2dup", &conns);

        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());
        let req = SnapshotRequestV2 {
            version: 2,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x66; 16],
        };
        let req_msg = HolderMessage {
            msg_type: "snapshot".into(),
            session_id: "sid-v2dup".into(),
            max_bytes: 65536,
            snapshot_v2_req: Some(STANDARD.encode(req.encode_to_vec())),
            source_id: STANDARD.encode([0x33u8; 32]),
            ..Default::default()
        };

        // First request: drain its frames.
        do_snapshot_v2(
            &req_msg,
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );
        let timeout = std::time::Duration::from_secs(10);
        reader.set_read_timeout(Some(timeout)).unwrap();
        let mut reader = BufReader::new(reader);
        let mut first_snapshot_id = Vec::new();
        let mut n = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            let msg: HolderMessage = serde_json::from_str(line.trim_end()).expect("json");
            if msg.msg_type == "snapshot_v2" {
                let bytes = STANDARD.decode(&msg.data).expect("base64");
                let frame = omt_common::proto::v3::SnapshotFrameV2::decode(bytes.as_slice())
                    .expect("proto");
                if frame.phase == SnapshotPhaseV2::BeginMeta as i32 {
                    first_snapshot_id = frame.identity.as_ref().unwrap().snapshot_id.clone();
                }
                n += 1;
                if frame.phase == SnapshotPhaseV2::End as i32 {
                    break;
                }
            }
        }
        assert!(n >= 2, "first transaction shipped BEGIN..END");

        // END can reach the reader while the worker still owns the parked output.
        let deadline = std::time::Instant::now() + timeout;
        while emitter
            .in_flight_task(&req_msg.session_id, &req.viewer_id, &req.viewer_conn_gen, &req.req_id)
            .is_some()
        {
            assert!(std::time::Instant::now() < deadline, "snapshot never completed");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Duplicate: one ABORT carrying the SAME snapshot id.
        do_snapshot_v2(
            &req_msg,
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );
        let mut line = String::new();
        reader.read_line(&mut line).expect("read line");
        let msg: HolderMessage = serde_json::from_str(line.trim_end()).expect("json");
        assert_eq!(msg.msg_type, "snapshot_v2");
        let bytes = STANDARD.decode(&msg.data).expect("base64");
        let frame =
            omt_common::proto::v3::SnapshotFrameV2::decode(bytes.as_slice()).expect("proto");
        assert_eq!(frame.phase, SnapshotPhaseV2::Abort as i32);
        let abort = match frame.payload {
            Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Abort(a)) => a,
            _ => panic!("abort payload"),
        };
        assert_eq!(abort.reason, "already-completed");
        assert_eq!(
            frame.identity.as_ref().unwrap().snapshot_id,
            first_snapshot_id,
            "the duplicate maps back to the ORIGINAL transaction id"
        );
        session.close();
    }

    /// r2 R02/R06/R07 (codex review round 2): with a cut pending, the
    /// transaction's frames are CONTIGUOUS on the FIFO — the block that
    /// closed the sequence parks WHOLE and rejoins AFTER the END (one
    /// frame per read, credit conservation), so live output can never
    /// interleave between BEGIN/CHUNK/END nor overtake the snapshot.
    #[cfg(unix)]
    /// r4 F04/F13: the Safe cut's HEAD stages its own output frame at cut
    /// time (ahead of the transaction — legacy/non-requester viewers see
    /// every byte and the requester's wire keeps `≤S outputs → snapshot →
    /// >S outputs`), and the flush emits ONE frame per owing read at the
    /// > EXACT park boundaries (never a merged or evenly-split blob).
    /// > r5 R04/R06: the worker's flush is bound to TASK OWNERSHIP (epoch
    /// > equality alone let a replaced worker steal the new owner's held)
    /// > and refuses to send output past an expired budget (held stays
    /// > parked for the reader's forced release).
    #[cfg(unix)]
    #[test]
    fn r5_r04_r06_flush_binds_ownership_and_deadline() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-r5", "/usr/bin/true", &args, "", &env, 80, 24).expect("start test pty"),
        );
        let _ = session.wait();
        // A whole-block park shuts the gate (epoch 1) and holds "AB".
        session.with_commit(|s| {
            s.apply_output_cut(b"AB", &crate::pty::OutputCut::Safe { head: 0 });
        });
        let epoch = session.gate_epoch_now();
        assert!(session.output_gated());

        let (tx, rx) = std_mpsc::sync_channel::<StagedMsg>(8);
        let entry = Arc::new(SessionOutbound {
            tx,
            closed: AtomicBool::new(false),
        });
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());
        let viewer = vec![0x11u8; 32];
        assert_eq!(
            emitter.submit("sid-r5", &viewer, &[0x22; 16], &[0xA0; 16], 7, "src", 0),
            crate::snapshot_v2_emitter::SubmitOutcome::Started
        );
        let task = emitter
            .in_flight_task("sid-r5", &viewer, &[0x22; 16], &[0xA0; 16])
            .expect("task");
        let own = V2Ownership::of(&emitter, &task, "sid-r5");
        let far = std::time::Instant::now() + std::time::Duration::from_secs(5);

        // R06: an EXPIRED budget sends nothing — the debt stays parked.
        let expired = std::time::Instant::now() - std::time::Duration::from_secs(1);
        match flush_held_into(&session, Some(&entry), "sid-r5", expired, epoch, Some(&own)) {
            FlushOutcome::Partial(0) => {}
            other => panic!("expired budget must refuse, got {other:?}"),
        }
        assert!(
            session.output_gated(),
            "gate stays shut for the force-release"
        );
        assert!(rx.try_recv().is_err(), "nothing was staged");

        // R04: the task got REPLACED — the old worker's flush must refuse
        // even though the epoch still matches (it read the epoch late).
        assert_eq!(
            emitter.submit("sid-r5", &viewer, &[0x22; 16], &[0xA1; 16], 7, "src", 0),
            crate::snapshot_v2_emitter::SubmitOutcome::ReplacedWaiting
        );
        match flush_held_into(&session, Some(&entry), "sid-r5", far, epoch, Some(&own)) {
            FlushOutcome::NotOurs => {}
            other => panic!("a replaced worker must not flush, got {other:?}"),
        }
        assert!(
            session.output_gated(),
            "the replacement's gate was not touched"
        );

        // The ownerless reader force-release still owns the cleanup.
        match flush_held_into(&session, Some(&entry), "sid-r5", far, epoch, None) {
            FlushOutcome::Done => {}
            other => panic!("reader release must deliver, got {other:?}"),
        }
        assert!(!session.output_gated());
        match rx.try_recv() {
            Ok(StagedMsg::Broadcast(msg)) | Ok(StagedMsg::Terminal(msg)) => {
                assert_eq!(STANDARD.decode(&msg.data).expect("b64"), b"AB");
            }
            other => panic!("the debt frame, got {other:?}"),
        }
        session.close();
    }

    /// r5 R08: the wire-side flush cursor lives in the held buffer — a
    /// flush HANDOFF (failed worker flush → reader force-release, or any
    /// later retry) resumes instead of re-sending the prefix.
    #[cfg(unix)]
    #[test]
    fn r5_r08_flush_cursor_survives_the_handoff() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-r08", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();
        session.with_commit(|s| {
            s.apply_output_cut(b"aa", &crate::pty::OutputCut::Safe { head: 0 });
            s.apply_output_cut(b"BBBBB", &crate::pty::OutputCut::Park);
        });
        let epoch = session.gate_epoch_now();
        // Staging with ONE slot: "aa" fits, "BBBBB" does not.
        let (tx, rx) = std_mpsc::sync_channel::<StagedMsg>(1);
        let entry = Arc::new(SessionOutbound {
            tx,
            closed: AtomicBool::new(false),
        });
        // Short budget: the retry loop stops as soon as the budget ends,
        // leaving "BBBBB" unstaged and the cursor persisted.
        match flush_held_into(
            &session,
            Some(&entry),
            "sid-r08",
            std::time::Instant::now() + std::time::Duration::from_millis(150),
            epoch,
            None,
        ) {
            FlushOutcome::Partial(2) => {}
            other => panic!("partial after the first frame, got {other:?}"),
        }
        match rx.recv() {
            Ok(StagedMsg::Broadcast(msg)) | Ok(StagedMsg::Terminal(msg)) => {
                assert_eq!(STANDARD.decode(&msg.data).expect("b64"), b"aa");
            }
            other => panic!("first frame, got {other:?}"),
        }
        // The handoff: a FRESH flush call (fresh local state) — the
        // cursor must come from the held buffer, not restart at 0.
        match flush_held_into(
            &session,
            Some(&entry),
            "sid-r08",
            std::time::Instant::now() + std::time::Duration::from_millis(200),
            epoch,
            None,
        ) {
            FlushOutcome::Done => {}
            other => panic!("resumed flush completes, got {other:?}"),
        }
        match rx.recv() {
            Ok(StagedMsg::Broadcast(msg)) | Ok(StagedMsg::Terminal(msg)) => {
                assert_eq!(
                    STANDARD.decode(&msg.data).expect("b64"),
                    b"BBBBB",
                    "the resume sends the SECOND frame, never the prefix again"
                );
            }
            other => panic!("second frame, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "exactly two frames total");
        assert!(!session.output_gated());
        session.close();
    }

    #[cfg(unix)]
    #[test]
    fn r4_f04_head_frame_and_exact_park_split() {
        use omt_common::proto::v3::SnapshotRequestV2;
        use prost::Message as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-f04", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();
        // An OPEN sequence blocks the fast path; the closing 'm' is the
        // cut head, "XY" the suffix.
        session.append_output(b"f04\r\x1b[31");

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-f04".into(), session.clone());
        // No conns needed: the session FIFO accumulates for inspection.
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (tx, rx) = std_mpsc::sync_channel::<StagedMsg>(64);
        let outbound: SessionOutboundMap = Arc::new(RwLock::new(HashMap::new()));
        outbound.write().unwrap().insert(
            "sid-f04".into(),
            Arc::new(SessionOutbound {
                tx,
                closed: AtomicBool::new(false),
            }),
        );
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());

        let req = SnapshotRequestV2 {
            version: omt_common::snapshot_v2::SNAPSHOT_V2_VERSION,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x55; 16],
        };
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-f04".into(),
                max_bytes: 65536,
                snapshot_v2_req: Some(STANDARD.encode(req.encode_to_vec())),
                source_id: STANDARD.encode([0x33u8; 32]),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );

        // Wait for the worker's safe-point registration, then stage the
        // closing block through the REAL reader-loop body: the head 'm'
        // must land as its own frame BEFORE any V2 frame.
        let entry = outbound
            .read()
            .unwrap()
            .get("sid-f04")
            .cloned()
            .expect("staging entry");
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let staged = session.with_commit(|s| {
                if !matches!(s.output_cut_plan(b"mXY"), crate::pty::OutputCut::Safe { head: 1 }) {
                    return false;
                }
                // Keep both reads under the same lock so the worker cannot flush between them.
                assert!(stage_output_block_under_commit(s, &entry, "sid-f04", b"mXY"));
                assert!(matches!(s.output_cut_plan(b"ZW"), crate::pty::OutputCut::Park));
                stage_output_block_under_commit(s, &entry, "sid-f04", b"ZW")
            });
            if staged {
                break;
            }
            assert!(
                std::time::Instant::now() < wait_deadline,
                "the worker never registered its safe-point wait"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let mut outputs: Vec<Vec<u8>> = Vec::new();
        let mut v2_count = 0usize;
        let mut first_is_head = None;
        let drain_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            while let Ok(staged) = rx.try_recv() {
                match staged {
                    StagedMsg::Broadcast(msg) | StagedMsg::Terminal(msg) => {
                        assert_eq!(msg.msg_type, "output");
                        let bytes = STANDARD.decode(&msg.data).expect("base64");
                        if first_is_head.is_none() {
                            first_is_head = Some(bytes.clone());
                        }
                        outputs.push(bytes);
                    }
                    StagedMsg::To(_, msg) => {
                        assert_eq!(msg.msg_type, "snapshot_v2");
                        if first_is_head.is_none() {
                            panic!("a V2 frame staged before the head's output frame");
                        }
                        v2_count += 1;
                    }
                }
            }
            if outputs.len() >= 3 && v2_count >= 3 {
                break;
            }
            assert!(
                std::time::Instant::now() < drain_deadline,
                "the worker never staged the full transaction (outputs so far {:?}, v2 {})",
                outputs,
                v2_count
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            first_is_head,
            Some(b"m".to_vec()),
            "the cut's head is the first frame on the wire"
        );
        assert_eq!(v2_count, 3, "BEGIN/CHUNK/END contiguous after the head");
        assert_eq!(
            outputs,
            vec![b"m".to_vec(), b"XY".to_vec(), b"ZW".to_vec()],
            "one frame per owing read at the exact park boundaries"
        );
        session.close();
    }

    #[cfg(unix)]
    #[test]
    fn v2_cut_output_stays_behind_the_whole_transaction() {
        use omt_common::proto::v3::SnapshotRequestV2;
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-v2cut", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();
        // An OPEN sequence: the worker's sampler cannot take the fast path.
        session.append_output(b"v2-cut\r\x1b[31");

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-v2cut".into(), session.clone());
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound_with("sid-v2cut", &conns);
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());

        let req = SnapshotRequestV2 {
            version: omt_common::snapshot_v2::SNAPSHOT_V2_VERSION,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x55; 16],
        };
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-v2cut".into(),
                max_bytes: 65536,
                snapshot_v2_req: Some(STANDARD.encode(req.encode_to_vec())),
                source_id: STANDARD.encode([0x33u8; 32]),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );

        // The reader loop delivers the block that CLOSES the open sequence
        // (plus trailing text): the plan cuts after 'm', the WHOLE block
        // parks behind the transaction, and the worker's flush rejoins it.
        let outbound_entry = outbound
            .read()
            .unwrap()
            .get("sid-v2cut")
            .cloned()
            .expect("staging entry");
        // The worker registers its safe-point wait asynchronously —
        // poll (plan is a side-effect-free clone probe) until the cut
        // applies, all within one commit per attempt.
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let applied = session.with_commit(|s| {
                let data = b"mXY";
                match s.output_cut_plan(data) {
                    crate::pty::OutputCut::Safe { head: 1 } => {
                        s.apply_output_cut(data, &crate::pty::OutputCut::Safe { head: 1 });
                        true
                    }
                    _ => false,
                }
            });
            if applied {
                break;
            }
            assert!(
                std::time::Instant::now() < wait_deadline,
                "the worker never registered its safe-point wait"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Let the worker run its transaction (sample, ship, flush).
        std::thread::sleep(std::time::Duration::from_millis(400));

        let _ = reader.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut reader = BufReader::new(reader);
        let mut seen: Vec<String> = Vec::new();
        // Expect: BEGIN..END then ONE output frame carrying the WHOLE
        // parked block "mXY" — 4 messages total.
        for _ in 0..4 {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            if line.is_empty() {
                break;
            }
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end()).expect("staged message json");
            if msg.msg_type == "snapshot_v2" {
                seen.push("v2".into());
            } else {
                assert_eq!(msg.msg_type, "output");
                let bytes = STANDARD.decode(&msg.data).expect("base64");
                // r3 N01: ONLY the unfed suffix ships — the 'm' head is
                // inside the snapshot already.
                assert_eq!(bytes, b"XY", "the parked suffix, one frame");
                seen.push("output".into());
            }
        }
        assert_eq!(
            seen,
            vec![
                "v2".to_string(),
                "v2".to_string(),
                "v2".to_string(),
                "output".to_string()
            ],
            "BEGIN/CHUNK/END contiguous, then the parked block"
        );
        let _ = outbound_entry;
        session.close();
    }

    /// gitea#8 R7-05: a SPLIT read stages head + suffix frames for ONE
    /// acquired credit — the head defers its return to the suffix, so the
    /// pool neither inflates (the round-6 probe: 4 → deduct 1 → return 2
    /// → 5) nor leaks. Drives the REAL staging function + the real worker
    /// flush.
    #[cfg(unix)]
    #[test]
    fn r7_05_split_read_conserves_the_credit() {
        use omt_common::proto::v3::SnapshotRequestV2;
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env: HashMap<String, String> = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-r705", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();
        session.append_output(b"r705\r\x1b[31"); // open sequence: no fast path

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-r705".into(), session.clone());
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound_with("sid-r705", &conns);
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());

        let req = SnapshotRequestV2 {
            version: omt_common::snapshot_v2::SNAPSHOT_V2_VERSION,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x55; 16],
        };
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-r705".into(),
                max_bytes: 65536,
                snapshot_v2_req: Some(STANDARD.encode(req.encode_to_vec())),
                source_id: STANDARD.encode([0x33u8; 32]),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );

        let outbound_entry = outbound
            .read()
            .unwrap()
            .get("sid-r705")
            .cloned()
            .expect("staging entry");

        // The real read-loop staging: the block "mZ" closes the sequence
        // at 'm' (head) with a non-empty suffix 'Z' — ONE read, TWO frames.
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let staged = session.with_commit(|s| {
                let data = b"mZ";
                match s.output_cut_plan(data) {
                    crate::pty::OutputCut::Safe { head: 1 } => {
                        stage_output_block_under_commit(s, &outbound_entry, "sid-r705", data)
                    }
                    _ => false,
                }
            });
            if staged {
                break;
            }
            assert!(
                std::time::Instant::now() < wait_deadline,
                "the worker never registered its safe-point wait"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Let the worker run its transaction and flush the suffix.
        std::thread::sleep(std::time::Duration::from_millis(400));

        let _ = reader.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut reader = BufReader::new(reader);
        let mut output_frames: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut v2_frames = 0usize;
        // head + BEGIN + CHUNK + END + suffix = 5 lines.
        for _ in 0..5 {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            if line.is_empty() {
                break;
            }
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end()).expect("staged message json");
            if msg.msg_type == "snapshot_v2" {
                v2_frames += 1;
            } else {
                assert_eq!(msg.msg_type, "output");
                let bytes = STANDARD.decode(&msg.data).expect("base64");
                output_frames.push((bytes, msg.credit_deferred));
            }
        }
        assert_eq!(v2_frames, 3, "BEGIN/CHUNK/END");
        assert_eq!(output_frames.len(), 2, "head + suffix frames for one read");
        // Exactly ONE of the two frames owes the read's credit.
        let returns: usize = output_frames.iter().filter(|(_, d)| !d).count();
        assert_eq!(returns, 1, "one read = one eventual credit return");
        let (head_bytes, head_deferred) = &output_frames[0];
        assert_eq!(head_bytes, b"m", "the head frame ships first");
        assert!(
            *head_deferred,
            "the split head defers its credit to the suffix"
        );
        let (suffix_bytes, suffix_deferred) = &output_frames[1];
        assert_eq!(
            suffix_bytes, b"Z",
            "the parked suffix after the transaction"
        );
        assert!(!suffix_deferred, "the suffix returns the read's credit");
        session.close();
    }

    /// gitea#8 M3: garbage in the request field is an ABORT, not a legacy
    /// snapshot_result and not silence.
    #[cfg(unix)]
    #[test]
    fn v2_capacity_refusal_aborts_with_a_legal_snapshot_id() {
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-v2cap", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-v2cap".into(), session.clone());
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound_with("sid-v2cap", &conns);
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());

        // Fill the viewer's terminal ring to its cap (COMPLETED_PER_VIEWER,
        // unit-level — no timing): the viewer's next NEW transaction is
        // refused with capacity.
        let viewer = vec![0x71u8; 32];
        for i in 0..64u64 {
            let mut req = [0u8; 16];
            req[..8].copy_from_slice(&i.to_be_bytes());
            assert!(matches!(
                emitter.submit("sid-v2cap", &viewer, &[0x22; 16], &req, 7, "", 0),
                crate::snapshot_v2_emitter::SubmitOutcome::Started
            ));
            emitter.complete_for_test("sid-v2cap", &viewer, &[0x22; 16], &req);
        }
        let mut fresh_req = [0u8; 16];
        fresh_req[..8].copy_from_slice(&999u64.to_be_bytes());
        let request = omt_common::proto::v3::SnapshotRequestV2 {
            version: omt_common::snapshot_v2::SNAPSHOT_V2_VERSION,
            viewer_id: viewer.clone(),
            viewer_conn_gen: vec![0x22; 16],
            req_id: fresh_req.to_vec(),
        };
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-v2cap".into(),
                // The relay always forwards the authenticated source
                // fingerprint (32 bytes, base64) — the refusal identity
                // carries it too.
                source_id: STANDARD.encode([0x5Au8; 32]),
                snapshot_v2_req: Some(STANDARD.encode(request.encode_to_vec())),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );

        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read line");
        let msg: HolderMessage = serde_json::from_str(line.trim_end()).expect("json");
        assert_eq!(msg.msg_type, "snapshot_v2");
        let bytes = STANDARD.decode(&msg.data).expect("base64");
        let frame =
            omt_common::proto::v3::SnapshotFrameV2::decode(bytes.as_slice()).expect("proto");
        assert_eq!(
            frame.phase,
            omt_common::proto::v3::SnapshotPhaseV2::Abort as i32
        );
        let abort_identity = frame.identity.clone().expect("identity");
        // F14: a LEGAL id — the wire validator rejects 16-byte-empty ones,
        // so an empty-id refusal never reached the viewer as a frame.
        assert_eq!(
            abort_identity.snapshot_id.len(),
            omt_common::snapshot_v2::SNAPSHOT_ID_LEN
        );
        assert!(
            abort_identity.snapshot_id.iter().any(|&b| b != 0),
            "the refusal's id is non-zero"
        );
        // ...and the frame as a whole survives the wire validator.
        crate::snapshot_v2_emitter::validate_frame(&frame, "sid-v2cap")
            .expect("capacity ABORT validates");
        session.close();
    }

    #[cfg(unix)]
    #[test]
    fn v2_garbage_request_aborts() {
        use prost::Message as _;
        use std::io::BufRead as _;

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args: Vec<String> = Vec::new();
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-v2bad", "/usr/bin/true", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let _ = session.wait();

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-v2bad".into(), session.clone());
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));
        let outbound = test_outbound_with("sid-v2bad", &conns);
        let emitter = Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new());

        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-v2bad".into(),
                snapshot_v2_req: Some("!!!not-base64!!!".into()),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );

        // r2 R13: an undecodable request carries no identity the viewer
        // could correlate — it is DROPPED (logged), not answered with an
        // empty-identity ABORT that the wire validator would reject.
        let _ = reader.set_read_timeout(Some(std::time::Duration::from_millis(250)));
        use std::io::Read as _;
        let mut probe = [0u8; 256];
        #[allow(unused_mut)]
        let mut reader = reader;
        match reader.read(&mut probe) {
            Err(_) => {} // timed out: nothing was sent — exactly right
            Ok(0) => {}  // EOF without data: nothing was sent
            Ok(n) => panic!(
                "garbage request must not produce a frame, got: {:?}",
                String::from_utf8_lossy(&probe[..n])
            ),
        }
        let _ = reader.set_read_timeout(None);

        // A request that DECODES but carries an unsupported version keeps
        // its full identity on the refusal (the viewer can correlate it).
        let bad_version = omt_common::proto::v3::SnapshotRequestV2 {
            version: 99,
            viewer_id: vec![0x11; 32],
            viewer_conn_gen: vec![0x22; 16],
            req_id: vec![0x55; 16],
        };
        let _ = reader.set_read_timeout(None);
        do_snapshot_v2(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-v2bad".into(),
                snapshot_v2_req: Some(STANDARD.encode(bad_version.encode_to_vec())),
                source_id: STANDARD.encode([0x33u8; 32]),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &outbound,
            &emitter,
            &fresh_holder_gen(),
            &test_last_page_shared(),
        );
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read line");
        let msg: HolderMessage = serde_json::from_str(line.trim_end()).expect("json");
        assert_eq!(msg.msg_type, "snapshot_v2");
        let bytes = STANDARD.decode(&msg.data).expect("base64");
        let frame =
            omt_common::proto::v3::SnapshotFrameV2::decode(bytes.as_slice()).expect("proto");
        assert_eq!(
            frame.phase,
            omt_common::proto::v3::SnapshotPhaseV2::Abort as i32
        );
        let ident = frame.identity.clone().expect("identity");
        assert_eq!(
            ident.viewer_id.len(),
            32,
            "r2 R13: decoded refusals keep the identity"
        );
        crate::snapshot_v2_emitter::validate_frame(&frame, "sid-v2bad")
            .expect("decoded refusal validates");
        session.close();
    }

    /// gitea#8 M2 (codex review F11): through the REAL do_snapshot path the
    /// blank heal must run — the in-commit eligibility check is pure, so the
    /// heal's own admission is the first (and only) cooldown consumption.
    /// Pre-fix, the double consumption made the heal a permanent no-op and
    /// every blank-screen refresh shipped a blank snapshot.
    #[cfg(unix)]
    #[test]
    fn do_snapshot_heal_runs_once_and_ships_the_hook_bytes() {
        use std::io::BufRead as _;
        use std::sync::atomic::AtomicUsize;

        static HEAL_CALLS: AtomicUsize = AtomicUsize::new(0);
        fn heal_hook(
            _s: &PtySession,
            _max: usize,
            _style: crate::config::SnapshotStyleMode,
        ) -> Option<Vec<u8>> {
            HEAL_CALLS.fetch_add(1, Ordering::SeqCst);
            Some(b"healed-by-hook".to_vec())
        }

        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let args = vec!["-c".to_string(), "sleep 5".to_string()];
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-heal", "/bin/bash", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        // Blank the screen: the in-commit check must see blank + eligible
        // and hand off to the heal without consuming the cooldown.
        session.append_output(b"\x1b[2J\x1b[H");

        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-heal".into(), session.clone());

        let (reader, writer) = Stream::pair().expect("unix stream pair");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(7, Arc::new(HolderConn::new(writer)));

        let prev = crate::pty::set_blank_snapshot_resize_heal_hook(Some(heal_hook));
        do_snapshot(
            &HolderMessage {
                msg_type: "snapshot".into(),
                session_id: "sid-heal".into(),
                ..Default::default()
            },
            7,
            &sessions,
            &conns,
            &test_outbound_with("sid-heal", &conns),
            &test_last_page_shared(),
        );
        crate::pty::set_blank_snapshot_resize_heal_hook(prev);

        let mut line = String::new();
        let mut reader = BufReader::new(reader);
        reader.read_line(&mut line).expect("snapshot result line");
        let result: HolderMessage =
            serde_json::from_str(line.trim_end()).expect("snapshot result json");
        assert_eq!(result.msg_type, "snapshot_result");
        assert_eq!(
            STANDARD.decode(&result.data).unwrap(),
            b"healed-by-hook".to_vec(),
            "the heal's bytes must ship — a skipped heal would send the blank screen"
        );
        assert_eq!(
            HEAL_CALLS.load(Ordering::SeqCst),
            1,
            "admission consumed exactly once (the in-commit check is pure — F11)"
        );
        session.close();
    }

    #[test]
    fn snapshot_requests_use_effective_snapshot_style_mode_from_config() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("client.conf");
        std::fs::write(
            &cfg_path,
            "device_id=dev-1\n\
             device_token=tok-1\n\
             server_url_cache=https://omts.example\n\
             snapshot_style_mode=full\n",
        )
        .unwrap();

        let mode = load_snapshot_style_mode_for_path(&cfg_path);
        assert_eq!(mode, crate::config::SnapshotStyleMode::Full);

        std::fs::write(
            &cfg_path,
            "device_id=dev-1\n\
             device_token=tok-1\n\
             server_url_cache=https://omts.example\n\
             snapshot_style_mode=bogus\n",
        )
        .unwrap();

        let mode = load_snapshot_style_mode_for_path(&cfg_path);
        assert_eq!(mode, crate::config::SnapshotStyleMode::Visible);
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_requests_thread_snapshot_style_mode_through_do_snapshot() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join(".omt");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("client.conf"),
            "device_id=dev-1\n\
             device_token=tok-1\n\
             server_url_cache=https://omts.example\n\
             snapshot_style_mode=full\n",
        )
        .unwrap();
        temp_env::with_var("HOME", Some(tmp.path()), || {
            let args: Vec<String> = Vec::new();
            let env = HashMap::new();
            let session = Arc::new(
                pty::start_pty("sid-style", "/usr/bin/true", &args, "", &env, 20, 3)
                    .expect("start test pty"),
            );
            let _ = session.wait();
            session.append_output(b"styled snapshot");

            let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
                Arc::new(RwLock::new(HashMap::new()));
            sessions
                .write()
                .unwrap()
                .insert("sid-style".into(), session.clone());

            let (reader, writer) = Stream::pair().expect("unix stream pair");
            let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
                Arc::new(RwLock::new(HashMap::new()));
            conns
                .write()
                .unwrap()
                .insert(8, Arc::new(HolderConn::new(writer)));

            let _ = crate::pty::take_last_snapshot_style_mode_for_test();
            do_snapshot(
                &HolderMessage {
                    msg_type: "snapshot".into(),
                    session_id: "sid-style".into(),
                    ..Default::default()
                },
                8,
                &sessions,
                &conns,
                &test_outbound_with("sid-style", &conns),
                &test_last_page_shared(),
            );

            let mut line = String::new();
            let mut reader = BufReader::new(reader);
            reader.read_line(&mut line).expect("snapshot result line");

            assert_eq!(
                crate::pty::take_last_snapshot_style_mode_for_test(),
                Some(crate::config::SnapshotStyleMode::Full)
            );
            session.close();
        });
    }

    #[test]
    fn socket_path_reflects_home_env() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let sentinel = "/tmp/omt-holder-test-home-sentinel";
        temp_env::with_var("HOME", Some(sentinel), || {
            let p = holder_socket_path();
            assert!(
                p.starts_with(sentinel),
                "expected path under {sentinel}, got: {}",
                p.display()
            );
        });
    }

    // ── IPC token authentication ────────────────────────────────────────────

    #[test]
    fn generate_hex_token_is_64_chars() {
        let token = generate_hex_token();
        assert_eq!(token.len(), 64, "token should be 64 hex chars (32 bytes)");
        assert!(
            token.chars().all(|c| c.is_ascii_hexdigit()),
            "token should contain only hex characters, got: {token}"
        );
    }

    #[test]
    fn generate_hex_token_is_unique() {
        let t1 = generate_hex_token();
        let t2 = generate_hex_token();
        assert_ne!(t1, t2, "two consecutive tokens must differ");
    }

    #[test]
    fn holder_message_auth_field_roundtrip() {
        let msg = HolderMessage {
            msg_type: "auth".into(),
            token: Some("abc123".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""token":"abc123""#));
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.msg_type, "auth");
        assert_eq!(back.token.as_deref(), Some("abc123"));
    }

    #[test]
    fn holder_message_token_none_skipped_in_json() {
        let msg = HolderMessage {
            msg_type: "list".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            !json.contains("token"),
            "None token should be omitted, got: {json}"
        );
    }

    #[test]
    fn holder_message_token_none_on_deserialize_when_absent() {
        let json = r#"{"type":"list"}"#;
        let msg: HolderMessage = serde_json::from_str(json).unwrap();
        assert!(msg.token.is_none());
    }

    #[test]
    fn holder_message_name_field_round_trip_and_default_absent() {
        let msg = HolderMessage {
            msg_type: "set_name".into(),
            session_id: "s1".into(),
            name: "prod-db".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""name":"prod-db""#), "got: {json}");
        let back: HolderMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "prod-db");

        // Old clients never send `name` — must deserialize as empty.
        let old: HolderMessage = serde_json::from_str(r#"{"type":"input","data":"x"}"#).unwrap();
        assert_eq!(old.name, "");
    }

    /// set_name records the display name for a live session and do_list
    /// reports it; an unknown session id is ignored (no leaked entry).
    #[cfg(unix)]
    #[test]
    fn set_name_records_live_session_and_list_reports_it() {
        use std::io::BufRead as _;

        let args = vec!["30".to_string()];
        let env = HashMap::new();
        let session = Arc::new(
            pty::start_pty("sid-named", "/bin/sleep", &args, "", &env, 80, 24)
                .expect("start test pty"),
        );
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        sessions
            .write()
            .unwrap()
            .insert("sid-named".into(), session.clone());
        let names: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::new()));

        // Unknown id: must be a no-op (entry would leak — no cleanup path).
        do_set_name(
            &HolderMessage {
                msg_type: "set_name".into(),
                session_id: "sid-ghost".into(),
                name: "ghost".into(),
                ..Default::default()
            },
            &sessions,
            &names,
        );
        assert!(
            names.read().unwrap().is_empty(),
            "set_name for an unknown session must not record anything"
        );

        do_set_name(
            &HolderMessage {
                msg_type: "set_name".into(),
                session_id: "sid-named".into(),
                name: "prod-db".into(),
                ..Default::default()
            },
            &sessions,
            &names,
        );
        assert_eq!(
            names.read().unwrap().get("sid-named").map(String::as_str),
            Some("prod-db")
        );

        // detail=true list reports the name back.
        let (reader, writer) = Stream::pair().expect("unix stream pair");
        reader
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .expect("set read timeout");
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        conns
            .write()
            .unwrap()
            .insert(11, Arc::new(HolderConn::new(writer)));
        do_list(
            &HolderMessage {
                msg_type: "list".into(),
                detail: true,
                ..Default::default()
            },
            11,
            &sessions,
            &Arc::new(RwLock::new(VecDeque::new())),
            &conns,
            &names,
        );
        let mut line = String::new();
        BufReader::new(reader)
            .read_line(&mut line)
            .expect("list reply");
        let reply: HolderMessage = serde_json::from_str(line.trim_end()).expect("list json");
        let listed = reply
            .sessions
            .iter()
            .find(|s| s.id == "sid-named")
            .expect("session in list");
        assert_eq!(listed.name, "prod-db");

        session.kill();
        let _ = session.wait();
        session.close();
    }

    /// do_create carries the TYPE_CREATE header name into the names map, and
    /// the exit cleanup (wait thread) removes it — no leak into later ids.
    #[cfg(unix)]
    #[test]
    fn create_records_name_and_exit_cleanup_drops_it() {
        let sessions: Arc<RwLock<HashMap<String, Arc<PtySession>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let recently_exited = Arc::new(RwLock::new(VecDeque::new()));
        let conns: Arc<RwLock<HashMap<usize, Arc<HolderConn>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let names: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::new()));
        let attempts = attempts_map();

        do_create(
            &HolderMessage {
                msg_type: "create".into(),
                session_id: "sid-create-named".into(),
                cmd: "/bin/sleep".into(),
                args: vec!["0.1".to_string()],
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                name: "created-name".into(),
                ..Default::default()
            },
            0,
            None,
            &Arc::new(std::sync::Mutex::new(())),
            &sessions,
            &recently_exited,
            &conns,
            &Arc::new(std::sync::Mutex::new(HashSet::new())),
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        assert_eq!(
            names
                .read()
                .unwrap()
                .get("sid-create-named")
                .map(String::as_str),
            Some("created-name"),
            "create must record the TYPE_CREATE display name"
        );

        // /bin/sleep 0.1 exits fast; the wait thread removes session + name.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while names.read().unwrap().contains_key("sid-create-named") {
            assert!(
                std::time::Instant::now() < deadline,
                "exit cleanup must drop the recorded name"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!sessions.read().unwrap().contains_key("sid-create-named"));
    }

    // ── device-side alive-session hard cap ──────────────────────────────────

    #[cfg(unix)]
    fn sleep_create(sid: &str, secs: &str) -> HolderMessage {
        HolderMessage {
            msg_type: "create".into(),
            session_id: sid.into(),
            cmd: "/bin/sleep".into(),
            args: vec![secs.to_string()],
            env: HashMap::new(),
            cols: 80,
            rows: 24,
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn attempts_map() -> Arc<RwLock<HashMap<String, u64>>> {
        Arc::new(RwLock::new(HashMap::new()))
    }

    #[cfg(unix)]
    #[allow(clippy::type_complexity)]
    fn cap_test_args() -> (
        Arc<RwLock<HashMap<String, Arc<PtySession>>>>,
        Arc<RwLock<VecDeque<ExitRecord>>>,
        Arc<RwLock<HashMap<usize, Arc<HolderConn>>>>,
        Arc<std::sync::Mutex<HashSet<(usize, String)>>>,
        Arc<RwLock<HashMap<String, String>>>,
        Arc<std::sync::Mutex<()>>,
    ) {
        (
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(VecDeque::new())),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(std::sync::Mutex::new(HashSet::new())),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(std::sync::Mutex::new(())),
        )
    }

    /// Read status broadcasts from a registered conn's stream until one
    /// matches (session, status) or the deadline passes (then panic).
    #[cfg(unix)]
    fn expect_status(read_end: &mut Stream, sid: &str, status: &str) {
        read_end
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        use std::io::BufRead;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let reader = std::io::BufReader::new(read_end);
        for line in reader.lines() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for status"
            );
            let line = line.unwrap();
            let Ok(msg) =
                serde_json::from_str::<HolderMessage>(line.trim_end_matches(['\n', '\r']))
            else {
                continue;
            };
            if msg.msg_type == "status" && msg.session_id == sid && msg.status == status {
                return;
            }
        }
        panic!("stream closed before status ({status}) for {sid} arrived");
    }

    #[cfg(unix)]
    #[test]
    fn create_verdict_echoes_the_request_attempt() {
        // Generation binding: the verdict the client matches its pending
        // receipt against must carry the create's attempt id, so a late
        // verdict for an older attempt can never commit a newer nonce.
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        let (conn, read_end) = test_conn();
        conns.write().unwrap().insert(1, Arc::new(conn));

        let mut create = sleep_create("attempt-1", "5");
        create.attempt = 42;
        do_create(
            &create,
            0,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );

        read_end
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        use std::io::BufRead;
        let reader = std::io::BufReader::new(read_end);
        for line in reader.lines() {
            let line = line.unwrap();
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end_matches(['\n', '\r'])).unwrap();
            if msg.msg_type == "status" && msg.session_id == "attempt-1" && msg.status == "running"
            {
                assert_eq!(
                    msg.attempt, 42,
                    "the verdict must echo the create's attempt id"
                );
                return;
            }
        }
        panic!("stream closed before the running status arrived");
    }

    #[cfg(unix)]
    #[test]
    fn create_refused_at_alive_cap_broadcasts_error() {
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        do_create(
            &sleep_create("cap-a", "5"),
            2,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        do_create(
            &sleep_create("cap-b", "5"),
            2,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        assert_eq!(sessions.read().unwrap().len(), 2);

        // Only now register a listener so it observes the refusal (and not
        // the two "running" successes).
        let (conn, mut read_end) = test_conn();
        conns.write().unwrap().insert(1, Arc::new(conn));

        do_create(
            &sleep_create("cap-c", "5"),
            2,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        assert_eq!(
            sessions.read().unwrap().len(),
            2,
            "create past the cap must not spawn"
        );
        assert!(!sessions.read().unwrap().contains_key("cap-c"));
        expect_status(&mut read_end, "cap-c", "error");
    }

    #[cfg(unix)]
    #[test]
    fn create_for_live_sid_is_idempotent_and_cannot_bypass_cap() {
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        do_create(
            &sleep_create("live-sid", "5"),
            1,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        assert_eq!(sessions.read().unwrap().len(), 1);
        let first = sessions.read().unwrap().get("live-sid").cloned().unwrap();

        let (conn, mut read_end) = test_conn();
        conns.write().unwrap().insert(1, Arc::new(conn));

        // A create for the ALIVE sid is IDEMPOTENT — no respawn (which would
        // bypass the cap: the old instance keeps running under its reader/
        // wait threads), and the duplicate is answered with the create-
        // success status the client's receipt maps.
        do_create(
            &sleep_create("live-sid", "5"),
            1,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        {
            let sessions = sessions.read().unwrap();
            assert_eq!(sessions.len(), 1, "duplicate create must not spawn");
            assert!(
                Arc::ptr_eq(sessions.get("live-sid").unwrap(), &first),
                "the live instance must not be replaced"
            );
        }
        expect_status(&mut read_end, "live-sid", "running");
    }

    #[cfg(unix)]
    #[test]
    fn idempotent_create_echoes_the_instance_attempt_not_the_request() {
        // Generation binding, instance side: the idempotent branch answers a
        // NEW request for a LIVE sid with the INSTANCE's attempt — the
        // client's receipt for the new attempt must stay unresolved instead
        // of committing its nonce against an instance its create never
        // spawned.
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        let mut create_a = sleep_create("gen-sid", "5");
        create_a.attempt = 11;
        do_create(
            &create_a,
            0,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        assert_eq!(attempts.read().unwrap().get("gen-sid"), Some(&11));

        let (conn, read_end) = test_conn();
        conns.write().unwrap().insert(1, Arc::new(conn));

        let mut create_b = sleep_create("gen-sid", "5");
        create_b.attempt = 22;
        do_create(
            &create_b,
            0,
            None,
            &create_lock,
            &sessions,
            &recently_exited,
            &conns,
            &stalls,
            &names,
            &attempts,
            &test_outbound(),
            &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
            &test_last_page_shared(),
        );
        // The broadcast carries attempt 11 (the instance's), never 22.
        read_end
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        use std::io::BufRead;
        let reader = std::io::BufReader::new(read_end);
        for line in reader.lines() {
            let line = line.unwrap();
            let msg: HolderMessage =
                serde_json::from_str(line.trim_end_matches(['\n', '\r'])).unwrap();
            if msg.msg_type == "status" && msg.session_id == "gen-sid" && msg.status == "running" {
                assert_eq!(
                    msg.attempt, 11,
                    "the idempotent verdict must attest the INSTANCE's attempt"
                );
                return;
            }
        }
        panic!("stream closed before the running status arrived");
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_creates_cannot_exceed_cap() {
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        // Each IPC connection dispatches on its own thread (handle_conn), so
        // concurrent do_create calls are the norm — the create_lock must
        // serialize check→spawn→insert or two racers each see N-1.
        std::thread::scope(|scope| {
            for i in 0..6 {
                let sessions = &sessions;
                let recently_exited = &recently_exited;
                let conns = &conns;
                let stalls = &stalls;
                let names = &names;
                let attempts = &attempts;
                let create_lock = &create_lock;
                scope.spawn(move || {
                    do_create(
                        &sleep_create(&format!("race-{i}"), "5"),
                        2,
                        None,
                        create_lock,
                        sessions,
                        recently_exited,
                        conns,
                        stalls,
                        names,
                        attempts,
                        &test_outbound(),
                        &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
                        &test_last_page_shared(),
                    );
                });
            }
        });
        assert_eq!(
            sessions.read().unwrap().len(),
            2,
            "six concurrent creates at cap 2 must spawn exactly two PTYs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cap_zero_is_unlimited() {
        let (sessions, recently_exited, conns, stalls, names, create_lock) = cap_test_args();
        let attempts = attempts_map();
        for i in 0..3 {
            do_create(
                &sleep_create(&format!("free-{i}"), "0.3"),
                0,
            None,
                &create_lock,
                &sessions,
                &recently_exited,
                &conns,
                &stalls,
                &names,
                &attempts,
                &test_outbound(),
                &Arc::new(crate::snapshot_v2_emitter::SnapshotV2Emitter::new()),
                &test_last_page_shared(),
            );
        }
        assert_eq!(
            sessions.read().unwrap().len(),
            3,
            "cap 0 must mean unlimited"
        );
    }
}

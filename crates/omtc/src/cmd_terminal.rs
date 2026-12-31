use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use omtc_lib::config::ClientConfig;
use omtc_lib::create_registry::{CreateDecision, CreateRegistry};
use omtc_lib::ws::TerminalMessage;
use omtc_lib::{file_ops, holder, uds_client, ws};

use crate::cli_util::load_config_or_exit;
use crate::crash_report::record_terminal_crash;
use crate::device_catalog::Catalog;
use crate::runtime::{remove_pid_file, write_pid_file, write_runtime_version_file};

// transport runtime (foreground loop shared by `omtc start` and takeover)

const ACTIVITY_SCAN_INTERVAL: Duration = Duration::from_secs(1);
// Reverse reconciliation cadence. The connect-time reconcile only fires on a
// WS (re)connect, so a transport that stays connected never re-checks the
// holder; a PTY that vanished underneath it (holder restart/crash) would keep
// its row `running` on the server indefinitely. Re-send the holder snapshot on
// this interval so the server can converge those rows.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
// Output produced because a viewer drove the PTY (SIGWINCH redraw after a
// browser resize, blank-snapshot heal inside a refresh, focus-aware TUI
// redrawing on the ESC[I/ESC[O focus report xterm sends on every session
// switch) is not work done by the session. Frames flushed within the echo
// window after such a browser frame carry status="echo" and must stay
// invisible to the activity state machines on both sides — omts otherwise
// promotes them to activity_active and the idle sweep fabricates a
// completed-work marker every time a user merely opens or revisits the
// session. Both windows come from client.conf
// (activity_echo_window_secs / activity_idle_after_secs, defaults 5/15) and
// apply after `omtc takeover`. Echo output never activates an idle session
// and refreshes an active session's lease, so echo suppression alone cannot
// fabricate an idle; the window is additionally clamped below the idle
// window to bound how long a quiet session stays echo-suppressed.
const ECHO_OUTPUT_STATUS: &str = "echo";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityState {
    Active,
    Idle,
}

impl ActivityState {
    fn wire_status(self) -> &'static str {
        match self {
            Self::Active => "activity_active",
            Self::Idle => "activity_idle",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActivityEntry {
    state: ActivityState,
    last_output: Instant,
    /// gitea#34: false while this session's idle→active transition has not
    /// made it onto the wire (`fwd.try_send` failed on a full/closing
    /// channel). The 1s scan retries such markers until they land — a
    /// dropped active marker with no retry left a busy session shown
    /// "done" in every browser forever, because its next transition
    /// required 15s of silence first. Idempotent on the server: the relay
    /// memo de-duplicates a redundant active marker.
    active_marker_pending: bool,
}

#[derive(Debug)]
struct ActivityTracker {
    entries: HashMap<String, ActivityEntry>,
    /// Per-session deadline until which holder output is viewer-echoed
    /// (redraw caused by a just-forwarded browser resize/refresh) and must
    /// not drive activity state.
    echo_until: HashMap<String, Instant>,
    /// Start of the current CONTINUOUS echo-suppression stretch per session
    /// (arms keep arriving with less than one echo window between them).
    /// Bounds how long viewer redraws can suppress activation of a busy
    /// session. Once the cap is hit the suppression stays OFF until a real
    /// >=window gap between arms ends the stretch.
    echo_since: HashMap<String, Instant>,
    /// Last arm time per session — measures the gap that ends a stretch.
    echo_last_arm: HashMap<String, Instant>,
    echo_window: Duration,
    idle_after: Duration,
}

/// gitea#34: viewer-driven redraw suppression must not hold a genuinely
/// busy session (spinner, timer ticks) invisible forever. Once a continuous
/// echo stretch reaches this age, arming stops and real output activates
/// again; the stretch restarts from zero after a window-sized gap, so a
/// quiet session still gets its short suppression windows later.
const ECHO_SUPPRESS_MAX: Duration = Duration::from_secs(30);

impl ActivityTracker {
    fn new(echo_window: Duration, idle_after: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            echo_until: HashMap::new(),
            echo_since: HashMap::new(),
            echo_last_arm: HashMap::new(),
            echo_window,
            idle_after,
        }
    }

    /// Open (or extend) the viewer-echo window for a session. Called when a
    /// browser-originated resize, refresh, or focus-report frame is
    /// forwarded to the holder. `reason` names the forwarding site — it
    /// exists purely for the activity-trace debug logs (RUST_LOG) that pair
    /// arms with output verdicts when diagnosing false working markers.
    fn arm_echo_window(&mut self, session_id: &str, now: Instant, reason: &'static str) {
        if session_id.is_empty() {
            tracing::debug!(reason, "activity-trace: arm skipped (empty sid)");
            return;
        }
        let sid = session_id.to_string();
        // A gap of at least one echo window between arms ends the current
        // suppression stretch (the viewer stopped interacting); anything
        // closer continues it.
        let prev_arm = self.echo_last_arm.get(&sid).copied();
        let fresh_stretch = match prev_arm {
            Some(last) => now.saturating_duration_since(last) >= self.echo_window,
            None => true,
        };
        self.echo_last_arm.insert(sid.clone(), now);
        let since = if fresh_stretch {
            now
        } else {
            self.echo_since.get(&sid).copied().unwrap_or(now)
        };
        if !fresh_stretch && now.saturating_duration_since(since) >= ECHO_SUPPRESS_MAX {
            // gitea#34 + codex F4: dense viewer redraws have suppressed
            // activation for ECHO_SUPPRESS_MAX — long enough that a
            // genuinely busy session (timer ticks) can look "done" in every
            // browser. Stop suppressing AND STAY stopped while arms keep
            // arriving densely (rejecting a single arm only let the next
            // resize open a fresh window — an unlimited loophole). echo_since
            // is deliberately kept so the check keeps failing until a real
            // >=window gap restarts the stretch via fresh_stretch above.
            self.echo_until.remove(&sid);
            tracing::debug!(
                sid = %sid,
                reason,
                gap_since_last_arm = ?prev_arm.map(|t| now.saturating_duration_since(t)),
                stretch_age = ?now.saturating_duration_since(since),
                "activity-trace: arm REFUSED (ECHO_SUPPRESS_MAX stretch)"
            );
            return;
        }
        self.echo_since.insert(sid.clone(), since);
        self.echo_until.insert(sid.clone(), now + self.echo_window);
        tracing::debug!(
            sid = %sid,
            reason,
            window = ?self.echo_window,
            gap_since_last_arm = ?prev_arm.map(|t| now.saturating_duration_since(t)),
            stretch_age = ?now.saturating_duration_since(since),
            "activity-trace: arm accepted"
        );
    }

    fn in_echo_window(&self, session_id: &str, now: Instant) -> bool {
        self.echo_until
            .get(session_id)
            .is_some_and(|until| now < *until)
    }

    /// Record a real holder output event and report whether it changed the
    /// session from idle/unseen to active. The caller emits the marker only
    /// for that transition; output chunks themselves remain in the regular
    /// coalescing buffer.
    fn observe_output(&mut self, session_id: &str, now: Instant) -> bool {
        self.observe_output_echo(session_id, now).0
    }

    /// [`Self::observe_output`] plus the echo verdict for THIS chunk: the
    /// second element mirrors the branch taken (true = the chunk landed
    /// inside the viewer-echo window). The caller persists the flag with the
    /// coalesced bytes so the frame is stamped once, at append time (codex
    /// F7 — the window state at flush time is a different, later fact).
    fn observe_output_echo(&mut self, session_id: &str, now: Instant) -> (bool, bool) {
        if session_id.is_empty() {
            return (false, false);
        }
        if self.in_echo_window(session_id, now) {
            // Viewer-echo output never ACTIVATES an idle session. An
            // already-active session keeps its quiet-lease refreshed, though:
            // consecutive resizes (a long window drag) must not let a genuinely
            // active session go stale enough to idle mid-redraw and fabricate
            // a completed-work marker. The cost is bounded: the completed
            // marker waits until the viewer-driven output stops.
            let leased = matches!(
                self.entries.get(session_id),
                Some(entry) if entry.state == ActivityState::Active
            );
            if leased && let Some(entry) = self.entries.get_mut(session_id) {
                entry.last_output = now;
            }
            tracing::debug!(
                sid = session_id,
                active_lease_refreshed = leased,
                last_arm_ago = ?self
                    .echo_last_arm
                    .get(session_id)
                    .map(|t| now.saturating_duration_since(*t)),
                "activity-trace: output ECHO-suppressed (inside window)"
            );
            return (false, true);
        }

        let became_active = match self.entries.get_mut(session_id) {
            Some(entry) => {
                let became_active = entry.state != ActivityState::Active;
                entry.state = ActivityState::Active;
                entry.last_output = now;
                if became_active {
                    entry.active_marker_pending = true;
                }
                became_active
            }
            None => {
                self.entries.insert(
                    session_id.to_string(),
                    ActivityEntry {
                        state: ActivityState::Active,
                        last_output: now,
                        active_marker_pending: true,
                    },
                );
                true
            }
        };
        // The idle→active transition is the forensic moment (why did this
        // count as work?); plain already-active chunks only log at trace so a
        // streaming session cannot flood the debug channel.
        let fields = (
            self.echo_last_arm
                .get(session_id)
                .map(|t| now.saturating_duration_since(*t)),
            self.echo_until
                .get(session_id)
                .map(|t| t.saturating_duration_since(now)),
        );
        if became_active {
            tracing::debug!(
                sid = session_id,
                last_arm_ago = ?fields.0,
                echo_deadline_in = ?fields.1,
                "activity-trace: output ACTIVATES idle session (outside window)"
            );
        } else {
            tracing::trace!(
                sid = session_id,
                last_arm_ago = ?fields.0,
                "activity-trace: output refreshes active session"
            );
        }
        (became_active, false)
    }

    /// gitea#34: sessions whose idle→active marker has not reached the
    /// wire yet — the scan tick retries these until they land.
    fn pending_active_markers(&self) -> Vec<String> {
        let mut pending: Vec<String> = self
            .entries
            .iter()
            .filter(|(_sid, entry)| {
                entry.state == ActivityState::Active && entry.active_marker_pending
            })
            .map(|(sid, _entry)| sid.clone())
            .collect();
        pending.sort();
        pending
    }

    /// Record whether a session's active marker reached the wire: sent
    /// clears the pending flag; a failure keeps it set for the scan tick.
    fn mark_active_marker_sent_if(&mut self, session_id: &str, sent: bool) {
        if sent && let Some(entry) = self.entries.get_mut(session_id) {
            entry.active_marker_pending = false;
        }
    }

    /// Transition active sessions that have been quiet long enough to idle.
    /// Sorting keeps the result deterministic for tests and diagnostics.
    fn mark_idle_due(&mut self, now: Instant) -> Vec<String> {
        let mut idle = Vec::new();
        for (session_id, entry) in &mut self.entries {
            if entry.state == ActivityState::Active
                && now.saturating_duration_since(entry.last_output) >= self.idle_after
            {
                entry.state = ActivityState::Idle;
                entry.active_marker_pending = false;
                idle.push(session_id.clone());
            }
        }
        idle.sort();
        idle
    }

    /// Undo an idle transition whose marker never made it onto the wire (the
    /// tracker already flipped the entry before the send). The entry returns
    /// to Active so the next scan tick retries the marker; `last_output` is
    /// kept, so a still-quiet session simply re-fires the transition. A
    /// session removed concurrently (exited) is left alone.
    fn restore_active(&mut self, session_id: &str) {
        if let Some(entry) = self.entries.get_mut(session_id)
            && entry.state == ActivityState::Idle
        {
            entry.state = ActivityState::Active;
        }
    }

    /// Return the current state for reconnect replay. An unseen session is
    /// idle, while an overdue active entry is made idle synchronously so a
    /// reconnect does not briefly resurrect stale activity.
    fn state_for(&mut self, session_id: &str, now: Instant) -> ActivityState {
        let Some(entry) = self.entries.get_mut(session_id) else {
            return ActivityState::Idle;
        };
        if entry.state == ActivityState::Active
            && now.saturating_duration_since(entry.last_output) >= self.idle_after
        {
            entry.state = ActivityState::Idle;
            entry.active_marker_pending = false;
        }
        entry.state
    }

    /// Remove a session and report whether it was active immediately before
    /// removal. Exited/error status paths use this to close the activity state.
    fn remove(&mut self, session_id: &str) -> bool {
        self.echo_until.remove(session_id);
        self.echo_since.remove(session_id);
        self.echo_last_arm.remove(session_id);
        matches!(
            self.entries.remove(session_id),
            Some(ActivityEntry {
                state: ActivityState::Active,
                ..
            })
        )
    }
}

/// gitea#8 R7-05: does this holder message owe a read-credit return on
/// the omtc side? A SPLIT read's head frame is staged with
/// credit_deferred=true — the suffix frame that follows returns the
/// read's single credit (one read = one acquire = one eventual return).
/// Extracted from the holder_on_message closure so the receiver half of
/// the conservation invariant is directly testable.
fn output_owes_credit(msg: &holder::HolderMessage) -> bool {
    msg.msg_type == "output" && !msg.credit_deferred
}

fn activity_marker(session_id: String, state: ActivityState) -> TerminalMessage {
    TerminalMessage {
        msg_type: "output".into(),
        session_id,
        status: state.wire_status().into(),
        ..Default::default()
    }
}

// The holder callback runs on a Tokio worker. Keep the socket writer runnable
// while preserving frame order and backpressure on a congested viewer.
fn send_ordered_frame(
    sender: &tokio::sync::mpsc::Sender<TerminalMessage>,
    msg: TerminalMessage,
) -> bool {
    use tokio::sync::mpsc::error::TrySendError;
    let msg = match sender.try_send(msg) {
        Ok(()) => return true,
        Err(TrySendError::Closed(_)) => return false,
        Err(TrySendError::Full(msg)) => msg,
    };
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            match tokio::time::timeout(Duration::from_secs(20), sender.reserve()).await {
                Ok(Ok(permit)) => {
                    permit.send(msg);
                    true
                }
                Ok(Err(_)) => false,
                Err(_) => {
                    tracing::warn!(session_id = %msg.session_id, frame = %msg.msg_type,
                        "viewer queue blocked for 20s");
                    false
                }
            }
        })
    })
}

/// Codex round 5: drain one session's coalesced bytes and enqueue them
/// losslessly while HOLDING the buffer mutex. The holder read task and the
/// periodic flush task share that mutex, so a session's enqueue is atomic
/// with respect to (a) the other flusher and (b) any control message whose
/// caller runs flush_session first — none of them can slip between a
/// session's drained bytes and their enqueue. Blocking here while the
/// buffer lock is held is the backpressure: the holder read task stops
/// returning credits instead of the buffer growing unboundedly.
fn flush_coalesced_session(
    buf: &Arc<std::sync::Mutex<HashMap<String, CoalescedBuf>>>,
    sender: &tokio::sync::mpsc::Sender<TerminalMessage>,
    session_id: &str,
) {
    // Waiting on the shared buffer lock must not block the socket writer.
    tokio::task::block_in_place(|| {
        // ONE lock scope covers drain AND enqueue: the holder read task and
        // the periodic flush task share this mutex, so no control message
        // (which runs flush_session first) can slip between a session's
        // drained bytes and their enqueue, and the two flushers cannot
        // reorder each other (codex round 6 — the r5 drain-then-lock shape
        // left a window between remove and send).
        let mut b = buf.lock().unwrap();
        let entry = b.remove(session_id).unwrap_or_default();
        if entry.data.is_empty() {
            return;
        }
        // codex F7: echo comes from the append-time verdict stored with the
        // bytes, never re-evaluated here.
        let msg =
            coalesced_output_message(session_id, STANDARD.encode(&entry.data), entry.echo_only);
        if !send_ordered_frame(sender, msg) {
            tracing::warn!(
                session_id,
                "coalesced output lost (channel closed or stalled)"
            );
        }
    });
}

#[derive(Default)]
struct FlushSignal {
    started: tokio::sync::Notify,
    urgent: tokio::sync::Notify,
}

impl FlushSignal {
    async fn wait(&self, interval: Duration) {
        self.started.notified().await;
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = self.urgent.notified() => {}
        }
    }
}

#[tokio::test]
async fn output_flush_parks_until_data_and_remembers_early_threshold() {
    let signal = FlushSignal::default();
    let limit = Duration::from_millis(100);
    assert!(tokio::time::timeout(Duration::from_millis(20), signal.wait(Duration::ZERO)).await.is_err());
    signal.started.notify_one();
    signal.urgent.notify_one();
    tokio::time::timeout(limit, signal.wait(Duration::from_secs(10))).await.unwrap();
    signal.started.notify_one();
    tokio::time::timeout(limit, signal.wait(Duration::from_millis(5))).await.unwrap();
}

/// Coalesced output per session. `echo_only` records whether EVERY batch
/// appended so far was viewer-echo (the echo window was open at append
/// time). The flush stamps the frame from this append-time flag instead of
/// re-evaluating the window at flush time (gitea#34 follow-up, codex F7):
/// the window can expire between append and flush, and re-evaluating then
/// would ship a redraw batch as REAL output — omts activates the session
/// while the tracker still considers it idle, and a session that goes
/// quiet right after shows "working" forever.
#[derive(Default)]
struct CoalescedBuf {
    data: Vec<u8>,
    echo_only: bool,
}

/// Append one holder-output batch to a session's [`CoalescedBuf`], folding
/// the append-time echo verdict into `echo_only`. The FIRST batch SETS the
/// verdict (`or_default()` starts it at `false`, so a plain `&=` could never
/// become true — every echo verdict was lost, the flush shipped viewer
/// redraws unstamped, and omts promoted them to activity: the false working
/// marker on every session switch-back). Later batches AND into it, keeping
/// the "EVERY batch was viewer-echo" semantics the flush stamps from.
fn append_coalesced_batch(
    buf: &mut HashMap<String, CoalescedBuf>,
    sid: &str,
    raw: &[u8],
    echo: bool,
) {
    let entry = buf.entry(sid.to_string()).or_default();
    if entry.data.is_empty() {
        entry.echo_only = echo;
    } else {
        entry.echo_only &= echo;
    }
    entry.data.extend_from_slice(raw);
}

fn coalesced_output_message(session_id: &str, data: String, echo: bool) -> TerminalMessage {
    TerminalMessage {
        msg_type: "output".into(),
        session_id: session_id.to_string(),
        data,
        status: if echo {
            ECHO_OUTPUT_STATUS.into()
        } else {
            String::new()
        },
        ..Default::default()
    }
}

fn activity_markers_for_sessions(
    tracker: &std::sync::Mutex<ActivityTracker>,
    session_ids: &[String],
    now: Instant,
) -> Vec<TerminalMessage> {
    let mut tracker = tracker.lock().unwrap();
    session_ids
        .iter()
        .filter(|session_id| !session_id.is_empty())
        .map(|session_id| activity_marker(session_id.clone(), tracker.state_for(session_id, now)))
        .collect()
}

fn snapshot_payload_for_browser(holder_snapshot: Vec<u8>) -> Vec<u8> {
    holder_snapshot
}

/// gitea#8 M3: the identity's source_id for Snapshot V2 — the device
/// pubkey SHA-256, recovered from the OpenSSH-style fingerprint string
/// ("SHA256:<unpadded base64>"). Empty when the format surprises us (the
/// holder then builds the identity with an empty source_id — visible in
/// the wire, not a crash).
fn v2_source_id_b64(pubkey_raw: &[u8]) -> String {
    use base64::Engine;
    // gitea#8 M4 e2e fix: SHA-256 over the RAW key — the browser-side
    // formula (e2e.js sourceIdV2 warms the identical digest from
    // AUTH_REPLY.pubkey_raw). The SSH "SHA256:…" fingerprint hashes the
    // 51-byte openssh blob and never matches; every holder BEGIN used to
    // die in the browser's source-id check.
    match omtc_lib::e2e_crypto::snapshot_v2_fingerprint(pubkey_raw) {
        Some(fp) => base64::engine::general_purpose::STANDARD.encode(fp),
        None => String::new(),
    }
}

fn holder_resize_confirmation_for_browser(msg: holder::HolderMessage) -> TerminalMessage {
    TerminalMessage {
        msg_type: "resize".into(),
        session_id: msg.session_id,
        cols: msg.cols,
        rows: msg.rows,
        ..Default::default()
    }
}

/// Credit-return accumulator (gitea#8 M2, contract C1 credit rule).
///
/// Returning a holder read credit must NEVER be dropped: a lost return
/// starves the holder's per-(conn, session) pool and stalls that session's
/// reads until the 20s starvation suspension. Design (codex review
/// F2/F3/F4/F12):
/// - `return_credit` banks the debt per session and tries an immediate
///   (sync, bounded) ship — the fast path on a healthy channel.
/// - On failure it ensures ONE reliable drain task exists (the `draining`
///   flag). Sustained congestion merges every further failure into that
///   single task's bank — the number of capacity-waiting tasks stays
///   bounded at one, and the debt stays merged per session (F12).
/// - Debts are holder-connection-generation-scoped (F4): every shipped
///   message carries the generation it was earned under, banking under a
///   new generation voids old debt, and the drain drops stale entries —
///   the relay loop drops stale credits, so a fresh per-(conn,session)
///   pool (which restarts at the initial grant) can never be inflated by
///   returns still queued from a dead connection.
/// - A closed channel ends the drain — the process is tearing down; the
///   flag clears so nothing strands.
#[derive(Default)]
struct PendingCreditReturns {
    state: std::sync::Mutex<CreditReturnState>,
    /// Current holder-connection generation (bumped by the relay loop on
    /// every successful (re)connect). Atomic so banking (sync callback)
    /// and bumping (async relay) never serialize on the state lock.
    conn_gen: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct CreditReturnState {
    /// session id -> (banked credits, the connection generation they were
    /// earned under).
    pending: HashMap<String, (i32, u64)>,
    /// Whether the single reliable drain task is running. Set under the
    /// same lock that banks debt; cleared under the same lock that observes
    /// the bank empty — a debt banked while a drain is exiting can never be
    /// left without an owner.
    draining: bool,
}

impl PendingCreditReturns {
    /// Advance to the next holder-connection generation; returns the NEW
    /// generation. Un-shipped debt of the old generation is void (its
    /// pools died with the connection).
    fn bump_generation(&self) -> u64 {
        self.conn_gen
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1
    }

    /// Bank `n` credits for `sid`, then opportunistically ship the whole
    /// per-session debt. `true` when the debt fully shipped. On failure the
    /// single reliable drain task owns the debt (spawned here if not yet
    /// running).
    fn return_credit(
        self: &std::sync::Arc<Self>,
        tx: &tokio::sync::mpsc::Sender<holder::HolderMessage>,
        conn_gen: u64,
        sid: &str,
        n: i32,
    ) -> bool {
        // The generation is the CALLER's fixed value (bound when its
        // connection's callback was created — before the read task could
        // run), never a fresh read: reading here would race the relay's
        // post-connect bump and mis-stamp a new connection's first credits
        // as stale (codex r3 F13).
        let credit_gen = conn_gen;
        let mut st = self.state.lock().unwrap();
        let entry = st.pending.entry(sid.to_string()).or_insert((0, credit_gen));
        // A generation change since this debt was banked voids it: those
        // credits were taken from pools that no longer exist.
        if entry.1 != credit_gen {
            *entry = (0, credit_gen);
        }
        entry.0 += n;
        match tx.try_send(holder::HolderMessage {
            msg_type: "output_credit".into(),
            session_id: sid.to_string(),
            credits: entry.0,
            conn_gen: entry.1,
            ..Default::default()
        }) {
            Ok(()) => {
                st.pending.remove(sid);
                true
            }
            Err(_) => {
                // Full or closed — banked. Ensure exactly one drain waits
                // for capacity (F12: no per-return waiter growth).
                if !st.draining {
                    st.draining = true;
                    let acc = self.clone();
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        acc.drain_reliable(&tx).await;
                    });
                }
                false
            }
        }
    }

    /// Reliable drain: ship every banked current-generation debt, AWAITING
    /// capacity. Stale-generation entries are voided without shipping.
    /// Ends when the bank is empty (flag cleared under the state lock, so a
    /// concurrent banker either sees the drain alive or spawns a new one)
    /// or the channel closed (process teardown).
    async fn drain_reliable(
        self: &std::sync::Arc<Self>,
        tx: &tokio::sync::mpsc::Sender<holder::HolderMessage>,
    ) {
        loop {
            let (sid, credits, credit_gen) = {
                let mut st = self.state.lock().unwrap();
                let now = self.conn_gen.load(std::sync::atomic::Ordering::Acquire);
                // Void stale-generation debt without shipping it (F4).
                st.pending.retain(|_, (_, debt_gen)| *debt_gen == now);
                // Map to owned values first so the iteration borrow ends
                // before the removal (same critical section — a concurrent
                // return_credit cannot slip between pick and remove).
                let Some((sid, (credits, credit_gen))) = st
                    .pending
                    .iter()
                    .find(|(_, (debt, _))| *debt > 0)
                    .map(|(sid, (debt, debt_gen))| (sid.clone(), (*debt, *debt_gen)))
                else {
                    st.draining = false; // bank empty — release the seat
                    return;
                };
                st.pending.remove(&sid);
                (sid, credits, credit_gen)
            };
            if tx
                .send(holder::HolderMessage {
                    msg_type: "output_credit".into(),
                    session_id: sid,
                    credits,
                    conn_gen: credit_gen,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                self.state.lock().unwrap().draining = false;
                return; // channel closed — teardown; debt is void
            }
        }
    }
}

/// Applied-geometry confirmation appended after a snapshot's output chunks
/// (issue #174). `None` when the holder reported 0x0 — older holders don't
/// fill cols/rows on snapshot_result, and the upgrade skew window must keep
/// the old behavior (no confirmation).
fn snapshot_geometry_confirmation_for_browser(
    msg: &holder::HolderMessage,
) -> Option<TerminalMessage> {
    if msg.cols <= 0 || msg.rows <= 0 {
        return None;
    }
    Some(TerminalMessage {
        msg_type: "resize".into(),
        session_id: msg.session_id.clone(),
        cols: msg.cols,
        rows: msg.rows,
        // gitea#8 M2 (CT-GEOM-01 marker): this resize is the TRAILING
        // confirmation of a snapshot replay, not an independent resize.
        // Old viewers ignore the status field on resize (geometry still
        // applies); the M4 arbiter uses the marker to tell "snapshot
        // trailing confirm" apart from "user-initiated resize" so an
        // independent human resize is never swallowed as a replay echo.
        status: "snapshot".into(),
        // Issue #8 fix: same marker frame carries the holder's mode
        // end-state; the receiver verifies its post-replay buffer/mouse
        // state against it (absent for old holders → behavior unchanged).
        snapshot_modes: msg.modes.clone(),
        ..Default::default()
    })
}

/// `takeover`: this start replaces a transport (only the crash context and
/// the wording differ). `keep_holder`: the start keeps the holder it finds
/// — one an upgrade kept (issue #16, codex round 7), and since codex round
/// 8 every holder at all when the start is the autostart recovery's
/// (`cmd_lifecycle::start_decision`): the holder is only ever probed, at
/// this start and on every reconnect.
pub(crate) async fn run_terminal_foreground(takeover: bool, keep_holder: bool) {
    run_terminal_foreground_inner(takeover, None, false, keep_holder).await;
}

use crate::launch::DirectListenConfig;

/// Bind an unspecified IPv6 socket with `IPV6_V6ONLY = 0` so a single listener
/// accepts both IPv6 and IPv4 connections across Linux, macOS, and Windows.
/// Falls back to IPv4 `0.0.0.0:<port>` if the host has IPv6 disabled.
async fn bind_single_direct_addr(
    addr: std::net::SocketAddr,
) -> std::io::Result<tokio::net::TcpListener> {
    if let std::net::SocketAddr::V6(v6) = addr
        && v6.ip().is_unspecified()
    {
        match bind_dual_stack_v6(v6) {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Err(e),
            Err(e) => {
                tracing::debug!(%addr, error = %e, "dual-stack IPv6 bind unavailable; falling back to 0.0.0.0");
                let v4 = std::net::SocketAddr::from(([0, 0, 0, 0], v6.port()));
                return tokio::net::TcpListener::bind(v4).await;
            }
        }
    }
    tokio::net::TcpListener::bind(addr).await
}

fn bind_dual_stack_v6(v6: std::net::SocketAddrV6) -> std::io::Result<tokio::net::TcpListener> {
    let socket = tokio::net::TcpSocket::new_v6()?;
    let _ = socket.set_reuseaddr(true);
    set_ipv6_v6only_false(&socket)?;
    socket.bind(std::net::SocketAddr::V6(v6))?;
    socket.listen(128)
}

#[cfg(unix)]
fn set_ipv6_v6only_false(socket: &tokio::net::TcpSocket) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let opt: libc::c_int = 0;
    let rc = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (&opt as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn set_ipv6_v6only_false(socket: &tokio::net::TcpSocket) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IPV6, IPV6_V6ONLY};
    let opt: i32 = 0;
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            IPPROTO_IPV6,
            IPV6_V6ONLY,
            (&opt as *const i32).cast(),
            std::mem::size_of::<i32>() as i32,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

async fn bind_direct_listener(
    config: DirectListenConfig,
) -> Result<(tokio::net::TcpListener, std::net::SocketAddr), String> {
    if !config.auto_bump {
        let listener = bind_single_direct_addr(config.address)
            .await
            .map_err(|e| format!("cannot listen on {}: {e}", config.address))?;
        let bound = listener.local_addr().unwrap_or(config.address);
        return Ok((listener, bound));
    }
    let ip = config.address.ip();
    let start_port = config.address.port();
    let end_port = omt_common::models::DEFAULT_DIRECT_PORT_MAX.max(start_port);
    for port in start_port..=end_port {
        let candidate = std::net::SocketAddr::new(ip, port);
        match bind_single_direct_addr(candidate).await {
            Ok(listener) => {
                let bound = listener.local_addr().unwrap_or(candidate);
                if port != start_port {
                    tracing::info!(requested = start_port, bound = %bound, "default direct port in use; auto-bumped");
                    println!("Default direct port {start_port} is in use; listening on {bound}");
                }
                return Ok((listener, bound));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(format!("cannot listen on {candidate}: {e}")),
        }
    }
    Err(format!(
        "all direct ports {start_port}..={end_port} on {ip} are in use; pass --listen <ip:port>"
    ))
}

pub(crate) async fn run_device_foreground(
    address: Option<DirectListenConfig>,
    relay: bool,
    tailscale_derp: Vec<omt_common::models::DerpServerSpec>,
    authorized_keys: Option<std::path::PathBuf>,
) -> Result<(), String> {
    run_device_foreground_with_status(
        address,
        relay,
        tailscale_derp,
        authorized_keys,
        false,
        None,
        true,
    )
    .await
}

enum PreviousTransport {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Pinned(crate::runtime::RestartTarget),
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Snapshot(crate::runtime::ProcessSnapshot),
}

impl PreviousTransport {
    #[cfg(target_os = "macos")]
    fn restore_pid_record(&self) -> bool {
        let Self::Pinned(target) = self;
        target.restore_takeover_record()
    }

    #[cfg(not(target_os = "macos"))]
    fn restore_pid_record(&self) -> bool {
        let pid = match self {
            #[cfg(any(target_os = "linux", windows))]
            Self::Pinned(target) => target.pid(),
            #[cfg(not(any(target_os = "linux", windows)))]
            Self::Snapshot(snapshot) => snapshot.pid,
        };
        let record = crate::runtime::pid_file_path();
        if crate::runtime::read_pid_file(&record) != Some(std::process::id()) {
            return false;
        }
        let _ = std::fs::write(record, pid.to_string());
        true
    }
}

/// Snapshot and kernel-pin the tracked previous transport on supported systems
/// using the exact termination predicate (`daemon_termination_look` +
/// `RestartTarget::pinned`). Must be called BEFORE overwriting `terminal.pid`.
fn capture_previous_transport_for_takeover() -> Result<Option<PreviousTransport>, String> {
    let my_pid = std::process::id();
    match crate::runtime::daemon_termination_look() {
        crate::runtime::SnapshotLook::Absent => Ok(None),
        crate::runtime::SnapshotLook::Unknown(why) => Err(format!(
            "cannot safely verify previous transport before takeover: {why}"
        )),
        crate::runtime::SnapshotLook::Running(snapshot) if snapshot.pid == my_pid => Ok(None),
        crate::runtime::SnapshotLook::Running(snapshot) => {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            {
                let target = crate::runtime::RestartTarget::pinned(
                    &snapshot,
                    crate::runtime::Role::Transport,
                )?;
                Ok(Some(PreviousTransport::Pinned(target)))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            {
                Ok(Some(PreviousTransport::Snapshot(snapshot)))
            }
        }
    }
}

fn write_legacy_transport_pid(
    previous: Option<PreviousTransport>,
) -> Result<Option<PreviousTransport>, String> {
    #[cfg(target_os = "macos")]
    if let Some(PreviousTransport::Pinned(mut target)) = previous {
        target.publish_takeover_record()?;
        return Ok(Some(PreviousTransport::Pinned(target)));
    }
    write_pid_file();
    Ok(previous)
}

async fn stop_previous_transport(prev: PreviousTransport) -> Result<(), String> {
    tokio::task::spawn_blocking(move || match prev {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        PreviousTransport::Pinned(target) => {
            #[cfg(target_os = "macos")]
            target.recheck_for_takeover()?;
            match target.end("transport") {
                crate::runtime::EndResult::Ended | crate::runtime::EndResult::AlreadyGone => Ok(()),
                crate::runtime::EndResult::StillThere => {
                    #[cfg(target_os = "macos")]
                    target.restore_takeover_record();
                    Err(format!(
                        "previous transport (pid {}) refused to exit",
                        target.pid()
                    ))
                }
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        PreviousTransport::Snapshot(snapshot) => {
            match crate::runtime::end_transport_if_authorized(
                &snapshot,
                crate::runtime::end_transport_pinned,
            )? {
                crate::runtime::EndResult::Ended | crate::runtime::EndResult::AlreadyGone => Ok(()),
                crate::runtime::EndResult::StillThere => Err(format!(
                    "previous transport (pid {}) refused to exit",
                    snapshot.pid
                )),
            }
        }
    })
    .await
    .map_err(|e| format!("waiting for previous transport to stop: {e}"))?
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_device_foreground_with_status(
    address: Option<DirectListenConfig>,
    relay: bool,
    tailscale_derp: Vec<omt_common::models::DerpServerSpec>,
    authorized_keys: Option<std::path::PathBuf>,
    takeover: bool,
    mut status: Option<crate::takeover_pipe::StatusWriter>,
    keep_holder: bool,
) -> Result<(), String> {
    let emit_fail = |status: &mut Option<crate::takeover_pipe::StatusWriter>, msg: &str| {
        if let Some(w) = status.take() {
            let _ = w.fail(msg);
        }
    };
    let cfg = match ClientConfig::load_or_absent(&ClientConfig::default_config_path()) {
        Ok(c) => c,
        Err(e) => {
            emit_fail(&mut status, &e);
            return Err(e);
        }
    };
    let registered = !cfg.device_token.is_empty() && !cfg.server_url_cache.is_empty() && !cfg.device_id.is_empty();
    if relay && !registered {
        let e = "device relay requires registration with omts".to_string();
        emit_fail(&mut status, &e);
        return Err(e);
    }
    if !relay && (!cfg.device_token.is_empty() || !cfg.server_url_cache.is_empty()) {
        let e = "standalone device mode requires an omtc instance without a legacy registration".to_string();
        emit_fail(&mut status, &e);
        return Err(e);
    }
    let identity_path = std::env::args()
        .skip_while(|arg| arg != "--identity")
        .nth(1)
        .map(std::path::PathBuf::from);
    let key = match omtc_lib::identity::load_or_init_runtime_identity(identity_path.as_deref()) {
        Ok(k) => k,
        Err(e) => {
            emit_fail(&mut status, &e);
            return Err(e);
        }
    };
    let authorized = Arc::new(std::sync::Mutex::new(
        omtc_lib::ssh_keys::AuthorizedKeysCache::new(
            authorized_keys.unwrap_or_else(|| omtc_lib::ssh_keys::home_ssh_dir().join("authorized_keys")),
        ),
    ));
    let identity = Arc::new(omtc_lib::auth::AuthHandler::new(key, authorized));
    let fingerprint = identity.pubkey_fingerprint();
    let direct_id = fingerprint
        .strip_prefix("SHA256:")
        .unwrap_or(&fingerprint)
        .replace('+', "-")
        .replace('/', "_");
    let public_key = identity.pubkey_raw();
    let new_auth = Arc::new(move || identity.for_viewer());
    if public_key.is_empty() {
        let e = "device mode requires a usable device identity key".to_string();
        emit_fail(&mut status, &e);
        return Err(e);
    }

    let mut prev_transport = if takeover {
        match capture_previous_transport_for_takeover() {
            Ok(prev) => prev,
            Err(e) => {
                emit_fail(&mut status, &e);
                return Err(e);
            }
        }
    } else {
        None
    };

    // Older upgraders skip the holder-version query when no holder
    // exists. Check before ensure can manufacture a new empty holder and
    // make a legacy transport with live ACP sessions look safe to stop.
    if keep_holder && prev_transport.is_some() && crate::runtime::is_holder_running().is_none() {
        let error = "Cannot verify ACP ownership without a running holder. Finish active sessions and restart omtc once to migrate.";
        emit_fail(&mut status, error);
        return Err(error.into());
    }
    let holder_policy = crate::runtime::HolderPolicy::for_start(false, keep_holder);
    if let Err(e) = crate::runtime::ensure_holder_with(holder_policy) {
        emit_fail(&mut status, &format!("holder: {e}"));
        return Err(e);
    }
    let catalog = match Catalog::open() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            emit_fail(&mut status, &e);
            return Err(e);
        }
    };
    // A PTY-only holder cannot accept ACP or device catalog requests.
    // Stop before touching the previous transport during the first migration.
    if !crate::runtime::recorded_holder_version()
        .as_deref()
        .is_some_and(omt_common::version::holder_hosts_acp)
    {
        let error = "This holder cannot host ACP. Finish active sessions and restart omtc once to migrate to omtc-holder.";
        emit_fail(&mut status, error);
        return Err(error.into());
    }
    if relay
        && (address.is_some() || !tailscale_derp.is_empty())
        && let Err(e) = catalog.handoff_from_omts(&cfg).await
    {
        emit_fail(&mut status, &e);
        return Err(e);
    }

    // For direct mode takeover, stop the verified previous transport BEFORE
    // binding the TCP port so it releases the socket without a spurious +1 bump,
    // and reload `device-sessions.json` afterward so we never clobber edits made
    // by the outgoing transport. ACP sessions remain in omtc-holder.
    if takeover && (address.is_some() || prev_transport.is_none()) {
        if let Some(prev) = prev_transport.take()
            && let Err(e) = stop_previous_transport(prev).await
        {
            emit_fail(&mut status, &e);
            return Err(e);
        }
        if let Err(e) = catalog.reload().await {
            emit_fail(&mut status, &e);
            return Err(e);
        }
    }

    let listener = if let Some(listen_cfg) = address {
        let (listener, bound) = match bind_direct_listener(listen_cfg).await {
            Ok(pair) => pair,
            Err(e) => {
                emit_fail(&mut status, &e);
                return Err(e);
            }
        };
        crate::runtime::write_direct_listen_record(bound);
        println!("Direct mode listening on {bound}");
        if let Ok(pubkey) = omtc_lib::identity::public_key(
            &omtc_lib::identity::load_or_init_runtime_identity(identity_path.as_deref())?,
        ) {
            let commit_path = omtc_lib::bootstrap_commit::bootstrap_commit_path_for(pubkey.algorithm());
            if let Ok(commit) = omtc_lib::bootstrap_commit::load_or_create_bootstrap_commit(
                &commit_path,
                &pubkey.to_bytes(),
                false,
            ) {
                println!("TOFU Fingerprint (Bootstrap Commit): {}", hex::encode(commit));
            }
        }
        println!("Identity SHA256: {fingerprint}");
        tracing::info!(address = %bound, device_id = %direct_id, %fingerprint, "accepting direct omtn connections");
        Some(listener)
    } else {
        let _ = std::fs::remove_file(crate::runtime::direct_listen_file_path());
        None
    };

    let cancel = CancellationToken::new();
    watch_shutdown_signals(&cancel);
    let cfg = Arc::new(cfg);
    let mut relay_ready_rx = None;
    let mut relay_task = None;
    let mut relay_handle: Option<RelayControlHandle> = None;
    if relay {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = RelayControlHandle::new();
        relay_ready_rx = Some(rx);
        relay_handle = Some(handle.clone());
        relay_task = Some(tokio::spawn(run_device_relay(
            cfg.clone(),
            public_key.clone(),
            new_auth.clone(),
            catalog.clone(),
            cancel.child_token(),
            Some(tx),
            handle,
        )));
    }
    let mut derp_ready_rx = None;
    let mut effective_tailscale_derp = tailscale_derp;
    let mut omts_derp_node_base: Option<String> = None;
    let mut omts_discovered_origins: Vec<String> = Vec::new();
    // Discover omts built-in DERP servers when registered to an omts server.
    if relay && !cfg.server_url_cache.trim().is_empty() && !cfg.device_token.trim().is_empty() {
        let api = omtc_lib::api::ApiClient::new(&cfg.server_url_cache, &cfg.device_token);
        match tokio::time::timeout(Duration::from_secs(5), api.get_derp_config()).await {
            Ok(Ok((discovered, node_base))) => {
                omts_derp_node_base = node_base;
                for spec in discovered {
                    if let Some(orig) = omt_p2p::derp::canonical_derp_origin(&spec.url) {
                        omts_discovered_origins.push(orig);
                    }
                    if !effective_tailscale_derp.iter().any(|s| s.url == spec.url) {
                        effective_tailscale_derp.push(spec);
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::debug!(%err, "omts built-in DERP discovery skipped");
            }
            Err(_) => {
                tracing::debug!("omts built-in DERP discovery timed out");
            }
        }
    }
    // Default to official public punch-only DNS TXT discovery (`txt://stun.ohmyterm.com`)
    // when no DERP server was configured or discovered from omts (unless explicitly disabled).
    if effective_tailscale_derp.is_empty() && !cfg.tailscale_derp_explicitly_disabled() {
        effective_tailscale_derp.push(omt_common::models::DerpServerSpec::default_public());
    }
    let derp_task = if !effective_tailscale_derp.is_empty() {
        let derp_keypair = match crate::derp_config::load_or_create_derp_keypair() {
            Ok(kp) => kp,
            Err(e) => {
                cancel.cancel();
                emit_fail(&mut status, &e);
                return Err(e);
            }
        };
        tracing::info!(
            node_key = %derp_keypair.node_key_string(),
            servers = effective_tailscale_derp.len(),
            "starting Tailscale DERP / IP-DERP listener"
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        derp_ready_rx = Some(rx);
        Some(tokio::spawn(run_tailscale_derp_device(
            effective_tailscale_derp,
            derp_keypair,
            direct_id.clone(),
            cfg.clone(),
            public_key.clone(),
            new_auth.clone(),
            cancel.child_token(),
            Some(tx),
            omts_derp_node_base,
            omts_discovered_origins,
        )))
    } else {
        None
    };

    // Wait for first real remote connection/registration before signaling
    // takeover READY (and before stopping the old transport on non-direct modes).
    if takeover {
        let startup_timeout = Duration::from_secs(25);
        if let Some(rx) = relay_ready_rx {
            match tokio::time::timeout(startup_timeout, rx).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(e))) => {
                    cancel.cancel();
                    let msg = format!("device relay connect failed: {e}");
                    emit_fail(&mut status, &msg);
                    return Err(msg);
                }
                Ok(Err(_)) | Err(_) => {
                    cancel.cancel();
                    let msg = "timed out waiting for device relay control connection".to_string();
                    emit_fail(&mut status, &msg);
                    return Err(msg);
                }
            }
        }
        if listener.is_none()
            && !relay
            && let Some(rx) = derp_ready_rx
        {
            match tokio::time::timeout(startup_timeout, rx).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => {
                    cancel.cancel();
                    let msg = "timed out waiting for at least one Tailscale DERP server handshake".to_string();
                    emit_fail(&mut status, &msg);
                    return Err(msg);
                }
            }
        }
        if let Some(prev) = prev_transport.take() {
            if let Err(e) = stop_previous_transport(prev).await {
                cancel.cancel();
                emit_fail(&mut status, &e);
                return Err(e);
            }
            if let Err(e) = catalog.reload().await {
                cancel.cancel();
                emit_fail(&mut status, &e);
                return Err(e);
            }
            // If an older omtc instance raced back to omts right before
            // stop_previous_transport terminated it, our relay control socket
            // could have been evicted and placed in backoff while the old
            // process's disconnect marked the device offline in omts. Wake
            // reconnect immediately and wait for the control link to be live
            // again before announcing takeover READY.
            if let Some(ref handle) = relay_handle
                && !handle.is_online()
            {
                handle.wake_reconnect();
                if let Err(e) = handle.wait_online(Duration::from_secs(10)).await {
                    tracing::warn!(%e, "device relay control re-establish after takeover timed out");
                }
            }
        }
    }

    write_pid_file();
    write_runtime_version_file();
    if let Some(w) = status.take() {
        let _ = w.ready();
    }
    let Some(listener) = listener else {
        let mut bg = tokio::task::JoinSet::new();
        if let Some(t) = relay_task {
            bg.spawn(async move { t.await.map_err(|e| e.to_string()) });
        }
        if let Some(t) = derp_task {
            bg.spawn(async move { t.await.map_err(|e| e.to_string()) });
        }
        let result = if bg.is_empty() {
            Ok(())
        } else {
            let first = tokio::select! {
                _ = cancel.cancelled() => Ok(()),
                res = bg.join_next() => match res {
                    Some(Ok(inner)) => inner,
                    Some(Err(e)) => Err(e.to_string()),
                    None => Ok(()),
                }
            };
            cancel.cancel();
            while bg.join_next().await.is_some() {}
            first
        };
        cancel.cancel();
        remove_pid_file();
        return result;
    };
    let mut viewers = tokio::task::JoinSet::new();
    const MAX_DIRECT_VIEWERS: usize = 16;
    let result = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            Some(result) = viewers.join_next() => {
                if let Err(error) = result {
                    tracing::warn!(%error, "direct viewer task failed");
                }
            }
            incoming = listener.accept() => {
                let (stream, _) = match incoming {
                    Ok(conn) => conn,
                    Err(error) => break Err(format!("accepting a direct connection: {error}")),
                };
                if viewers.len() >= MAX_DIRECT_VIEWERS {
                    continue;
                }
                let handler = new_auth();
                let public_key = public_key.clone();
                let device_id = direct_id.clone();
                let cfg = cfg.clone();
                let viewer_cancel = cancel.child_token();
                viewers.spawn(async move {
                    let socket = tokio::select! {
                        _ = viewer_cancel.cancelled() => return,
                        result = ws::accept_viewer(stream) => match result {
                            Ok(socket) => socket,
                            Err(error) => {
                                tracing::debug!(%error, "direct viewer upgrade rejected");
                                return;
                            }
                        }
                    };
                    let viewer = ViewerLink {
                        socket: ViewerSocket::WebSocket(Box::new(socket)),
                        relayed: false,
                        allow_direct_tofu: true,
                        on_visitor_authorized: None,
                    };
                    run_device_viewer(&cfg, &device_id, handler, public_key, viewer_cancel, viewer).await;
                });
            }
        }
    };
    cancel.cancel();
    while viewers.join_next().await.is_some() {}
    if let Some(task) = relay_task {
        task.await.map_err(|e| e.to_string())?;
    }
    if let Some(task) = derp_task {
        task.await.map_err(|e| e.to_string())?;
    }
    remove_pid_file();
    result
}

#[derive(Clone)]
struct RelayControlHandle {
    state_tx: Arc<tokio::sync::watch::Sender<bool>>,
    wake: Arc<tokio::sync::Notify>,
}

impl RelayControlHandle {
    fn new() -> Self {
        let (state_tx, _) = tokio::sync::watch::channel(false);
        Self {
            state_tx: Arc::new(state_tx),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn set_online(&self, online: bool) {
        self.state_tx.send_replace(online);
    }

    fn is_online(&self) -> bool {
        *self.state_tx.borrow()
    }

    fn wake_reconnect(&self) {
        self.wake.notify_one();
    }

    async fn wait_online(&self, timeout: Duration) -> Result<(), String> {
        let mut rx = self.state_tx.subscribe();
        if *rx.borrow() {
            return Ok(());
        }
        tokio::time::timeout(timeout, async move {
            loop {
                rx.changed().await.map_err(|_| "relay task stopped".to_string())?;
                if *rx.borrow() {
                    return Ok(());
                }
            }
        })
        .await
        .map_err(|_| "timed out waiting for device relay control reconnect".to_string())?
    }
}

async fn run_device_relay(
    cfg: Arc<ClientConfig>,
    public_key: Vec<u8>,
    new_auth: Arc<impl Fn() -> omtc_lib::auth::AuthHandler + Send + Sync + 'static>,
    catalog: Arc<Catalog>,
    cancel: CancellationToken,
    mut first_connect: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    relay_handle: RelayControlHandle,
) {
    let (mut client, _) = ws::TerminalClient::new(&cfg.server_url_cache, &cfg.device_token);
    client.set_ws_proxy(cfg.ws_proxy_mode, cfg.ws_proxy_url.clone());
    let mut retry = Duration::from_secs(1);
    while !cancel.is_cancelled() {
        let mut evicted = false;
        let result = tokio::select! {
            _ = cancel.cancelled() => return,
            socket = async {
                catalog.handoff_from_omts(&cfg).await?;
                let mut control = client.connect_device_relay(None).await?;
                let initial_viewer = ws::wait_relay_control_ready(&mut control).await?;
                Ok::<_, String>((control, initial_viewer))
            } => socket,
        };
        match result {
            Ok((mut control, mut initial_viewer)) => {
                relay_handle.set_online(true);
                if let Some(tx) = first_connect.take() {
                    let _ = tx.send(Ok(()));
                }
                let connected_at = Instant::now();
                let control_cancel = cancel.child_token();
                let mut viewers = tokio::task::JoinSet::new();
                loop {
                    let incoming = if let Some(first) = initial_viewer.take() {
                        Ok(first)
                    } else {
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            Some(result) = viewers.join_next() => {
                                if let Err(error) = result {
                                    tracing::warn!(%error, "relayed viewer task failed");
                                }
                                continue;
                            }
                            incoming = ws::next_relay_viewer(&mut control) => incoming,
                        }
                    };
                    let (node, ticket) = match incoming {
                        Ok(request) => request,
                        Err(error) => {
                            evicted = error == ws::RELAY_EVICTED_ERR;
                            tracing::debug!(%error, evicted, "device relay control closed");
                            break;
                        }
                    };
                    if viewers.len() >= 16 { continue; }
                    let cfg = cfg.clone();
                    let cancel = control_cancel.child_token();
                    let public_key = public_key.clone();
                    let auth = new_auth();
                    viewers.spawn(async move {
                        let (mut transport, _) = ws::TerminalClient::new(&cfg.server_url_cache, &cfg.device_token);
                        transport.set_ws_proxy(cfg.ws_proxy_mode, cfg.ws_proxy_url.clone());
                        let socket = tokio::select! {
                            _ = cancel.cancelled() => return,
                            result = transport.connect_device_relay(Some((node, &ticket))) => match result {
                                Ok(socket) => socket,
                                Err(error) => {
                                    tracing::debug!(%error, "opening device relay stream");
                                    return;
                                }
                            },
                        };
                        let viewer = ViewerLink {
                            socket: ViewerSocket::WebSocket(Box::new(socket)),
                            relayed: true,
                            allow_direct_tofu: false,
                            on_visitor_authorized: None,
                        };
                        run_device_viewer(&cfg, &cfg.device_id, auth, public_key, cancel, viewer).await;
                    });
                }
                relay_handle.set_online(false);
                control_cancel.cancel();
                while viewers.join_next().await.is_some() {}
                if connected_at.elapsed() > Duration::from_secs(30) {
                    retry = Duration::from_secs(1);
                }
            }
            Err(error) => {
                relay_handle.set_online(false);
                tracing::warn!(%error, "connecting device relay control");
                if let Some(tx) = first_connect.take() {
                    let _ = tx.send(Err(error));
                }
            }
        }
        // When evicted by a newer omtc control connection (e.g. during
        // `omtc takeover`), pause longer before reconnecting so the outgoing
        // process does not race back and evict the incoming takeover transport
        // right before SIGTERM terminates it.
        let base_sleep = if evicted {
            retry.max(Duration::from_secs(5))
        } else {
            retry
        };
        let sleep_dur = omt_common::reconnect::jitter_backoff(base_sleep);
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = relay_handle.wake.notified() => {
                retry = Duration::from_secs(1);
                continue;
            }
            _ = tokio::time::sleep(sleep_dur) => {},
        }
        retry = (retry * 2).min(Duration::from_secs(30));
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_tailscale_derp_device(
    servers: Vec<omt_common::models::DerpServerSpec>,
    keypair: omt_p2p::derp::DerpKeypair,
    device_id: String,
    cfg: Arc<ClientConfig>,
    public_key: Vec<u8>,
    new_auth: Arc<impl Fn() -> omtc_lib::auth::AuthHandler + Send + Sync + 'static>,
    cancel: CancellationToken,
    first_ready: Option<tokio::sync::oneshot::Sender<()>>,
    omts_derp_node_base: Option<String>,
    omts_discovered_origins: Vec<String>,
) {
    const MAX_DERP_VIEWERS: usize = 16;
    let p2p_enabled = !cfg.p2p_disabled()
        && !std::env::var("OMT_DISABLE_P2P")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let stun_override = match stun_discovery_domain(&cfg) {
        Some(domain) => omtc_lib::resolve_stun_txt(&domain)
            .await
            .inspect_err(|error| {
                tracing::warn!(%domain, %error, "STUN TXT discovery failed for Tailscale DERP P2P");
            })
            .ok(),
        None => None,
    };
    // Register and renew our DERP node key with omts when linked to an account
    // (`--derp-policy=account`), with fast backoff on failures AND immediate
    // re-registration whenever a DERP listener reconnects (e.g. after omts restart).
    let reconnect_notify = Arc::new(tokio::sync::Notify::new());
    if !cfg.server_url_cache.trim().is_empty() && !cfg.device_token.trim().is_empty() {
        let api = omtc_lib::api::ApiClient::new(&cfg.server_url_cache, &cfg.device_token);
        let reg_base = omts_derp_node_base
            .clone()
            .unwrap_or_else(|| cfg.server_url_cache.clone());
        let pub_bytes = *keypair.public_bytes();
        let initial_ok = api.register_derp_node_at(&reg_base, &pub_bytes, 24 * 3600).await.is_ok();
        let renew_cancel = cancel.child_token();
        let renew_notify = reconnect_notify.clone();
        tokio::spawn(async move {
            let mut next_wait = if initial_ok {
                Duration::from_secs(8 * 3600)
            } else {
                Duration::from_secs(5)
            };
            let mut last_reg_at = std::time::Instant::now();
            loop {
                tokio::select! {
                    _ = renew_cancel.cancelled() => return,
                    _ = renew_notify.notified() => {
                        // Throttle reconnect-triggered re-registration to once per 5s.
                        if last_reg_at.elapsed() < Duration::from_secs(5) {
                            continue;
                        }
                    }
                    _ = tokio::time::sleep(next_wait) => {}
                }
                last_reg_at = std::time::Instant::now();
                match api.register_derp_node_at(&reg_base, &pub_bytes, 24 * 3600).await {
                    Ok(()) => {
                        next_wait = Duration::from_secs(8 * 3600);
                    }
                    Err(err) => {
                        tracing::debug!(%err, "omts DERP node registration/renewal failed; retrying");
                        next_wait = (next_wait * 2).clamp(Duration::from_secs(5), Duration::from_secs(300));
                    }
                }
            }
        });
    }
    // Bind any configured DERP token strictly to the trusted omts / discovered
    // origins — NEVER broadcast it to arbitrary or third-party DERP relays.
    let mut derp_tokens_by_origin = std::collections::HashMap::new();
    if let Some(tok) = cfg.effective_tailscale_derp_token() {
        if let Some(orig) = omt_p2p::derp::canonical_derp_origin(&cfg.server_url_cache) {
            derp_tokens_by_origin.insert(orig, tok.clone());
        }
        for orig in omts_discovered_origins {
            derp_tokens_by_origin.insert(orig, tok.clone());
        }
    }
    let mut rx = omt_p2p::derp::spawn_derp_listeners_with_options(
        servers,
        keypair,
        cancel.child_token(),
        MAX_DERP_VIEWERS,
        first_ready,
        omt_p2p::derp::DerpTunnelOptions {
            p2p_enabled,
            stun_override,
            derp_tokens_by_origin,
            client_keypair: None,
            reconnect_notify: Some(reconnect_notify),
        },
    );
    let mut viewers = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(result) = viewers.join_next() => {
                if let Err(error) = result {
                    tracing::warn!(%error, "tailscale DERP viewer task failed");
                }
            }
            incoming = rx.recv() => {
                let Some(incoming) = incoming else { break };
                let device_id = device_id.clone();
                let cfg = cfg.clone();
                let public_key = public_key.clone();
                let auth = new_auth();
                let viewer_cancel = cancel.child_token();
                viewers.spawn(async move {
                    // Hold the admission permit for the viewer's full lifetime so
                    // new DERP OPENs are rejected BEFORE OPEN_ACK when full.
                    let _permit = incoming._permit;
                    let mut path_rx = incoming.path_rx;
                    let stream_id = incoming.stream_id;
                    let server_url = incoming.server_url.clone();
                    tracing::info!(
                        url = %server_url,
                        stream_id,
                        path = ?incoming.path,
                        "Tailscale viewer connected"
                    );
                    let path_watch_cancel = viewer_cancel.child_token();
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = path_watch_cancel.cancelled() => break,
                                res = path_rx.changed() => {
                                    if res.is_err() {
                                        break;
                                    }
                                    let next = path_rx.borrow().clone();
                                    tracing::info!(
                                        url = %server_url,
                                        stream_id,
                                        path = next.label(),
                                        "Tailscale viewer path updated"
                                    );
                                }
                            }
                        }
                    });
                    let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
                        incoming.stream,
                        tokio_tungstenite::tungstenite::protocol::Role::Server,
                        Some(ws::viewer_ws_config()),
                    )
                    .await;
                    run_device_viewer(
                        &cfg,
                        &device_id,
                        auth,
                        public_key,
                        viewer_cancel,
                        ViewerLink {
                            socket: ViewerSocket::Tunnel(Box::new(socket)),
                            relayed: false,
                            allow_direct_tofu: true,
                            on_visitor_authorized: incoming.p2p_auth_ready,
                        },
                    )
                    .await;
                });
            }
        }
    }
    while viewers.join_next().await.is_some() {}
}

fn stun_discovery_domain(cfg: &ClientConfig) -> Option<String> {
    std::env::var("OMTC_STUN_DOMAIN")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| cfg.stun_domain.clone())
}

async fn run_device_viewer(
    cfg: &ClientConfig,
    device_id: &str,
    auth: omtc_lib::auth::AuthHandler,
    public_key: Vec<u8>,
    cancel: CancellationToken,
    mut viewer: ViewerLink,
) {
    let (mut client, rx) = ws::TerminalClient::new("", "");
    client.set_auth_handler(auth);
    if let Some(tx) = viewer.on_visitor_authorized.take() {
        client.set_on_visitor_authorized(tx);
    }
    client.set_self_device_id(device_id);
    client.set_allow_direct_tofu(viewer.allow_direct_tofu);
    client.set_stun_domain(stun_discovery_domain(cfg));
    client.set_p2p_enabled(viewer.relayed && !cfg.p2p_disabled()
        && !std::env::var("OMT_DISABLE_P2P").is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes")));
    client.set_file_size_limits(
        cfg.effective_file_max_upload_size(),
        cfg.effective_file_max_download_size(),
    );
    run_terminal_link(
        client,
        rx,
        cfg,
        public_key,
        cancel,
        LinkOptions {
            takeover: false,
            resumed: false,
            keep_holder: true,
            holder_policy: crate::runtime::HolderPolicy::Preserve,
            status: Arc::new(std::sync::Mutex::new(None)),
            prev_transport: Arc::new(std::sync::Mutex::new(None)),
            prev_had_direct: false,
        },
        Some(viewer),
    ).await;
}

/// #28 (`omtc start --resumed`, invoked by `omtc resume`): same as the
/// plain foreground entry, but the holder is only ever probed, never
/// killed — resume promised to preserve locally running sessions. A
/// probe failure re-writes the stop marker (so the autostart gate keeps
/// holding) and exits 0.
pub(crate) async fn run_terminal_foreground_resumed() {
    if let Err(e) = crate::runtime::ensure_holder_running_protected() {
        eprintln!("{e}");
        let _ = omtc_lib::ws::TerminalClient::write_inactive_exit_marker("account_inactive");
        std::process::exit(0);
    }
    run_terminal_foreground_inner(false, None, true, false).await;
}

/// The transport as the `omtc takeover` worker runs it. `keep_holder`: the
/// session-preserving takeover `omtc upgrade` starts after telling the user
/// the holder's sessions stay (issue #16, codex round 6) — that promise is
/// kept here, at the start and on every reconnect: a holder that cannot be
/// used is left running and the takeover is reported as not completed.
pub(crate) async fn run_terminal_foreground_with_status(
    takeover: bool,
    status: Option<crate::takeover_pipe::StatusWriter>,
    keep_holder: bool,
) {
    run_terminal_foreground_inner(takeover, status, false, keep_holder).await;
}

async fn run_terminal_foreground_inner(
    takeover: bool,
    status: Option<crate::takeover_pipe::StatusWriter>,
    resumed: bool,
    keep_holder: bool,
) {
    let crash_context = if takeover { "takeover" } else { "start" };
    // Mode-aware takeover/start routing: if `client.conf` selects `direct`,
    // `network`, or `device-relay` (via `device-catalog-owner` / pending handoff),
    // ALWAYS honor the persisted operating mode — even when a leftover
    // `SC_SERVER_URL` env var is present in the service environment — so
    // takeover can never silently wipe saved network/direct credentials.
    if let Ok(disk_cfg) = ClientConfig::load_or_absent(&ClientConfig::default_config_path()) {
        let has_persisted_device_mode = matches!(
            disk_cfg.run_mode,
            Some(omtc_lib::config::RunMode::Direct | omtc_lib::config::RunMode::Tailscale)
        ) || crate::device_catalog::catalog_is_local(&disk_cfg)
            || crate::device_catalog::catalog_handoff_pending(&disk_cfg);
        let sc_env_set = std::env::var("SC_SERVER_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .is_some();
        if has_persisted_device_mode || !sc_env_set {
            match crate::launch::resolve_launch_from_config(&disk_cfg) {
                Ok(crate::launch::LaunchMode::Device {
                    direct,
                    relay,
                    tailscale_derp,
                    authorized_keys,
                }) => {
                    if let Err(error) = run_device_foreground_with_status(
                        direct,
                        relay,
                        tailscale_derp,
                        authorized_keys,
                        takeover,
                        status,
                        keep_holder,
                    )
                    .await
                    {
                        eprintln!("omtc {crash_context}: {error}");
                        std::process::exit(1);
                    }
                    return;
                }
                Ok(crate::launch::LaunchMode::LegacyOmts) => {}
                Err(error) => {
                    if let Some(w) = status {
                        let _ = w.fail(&error);
                    }
                    eprintln!("omtc {crash_context}: {error}");
                    std::process::exit(1);
                }
            }
        }
    }

    // Capture and kernel-pin any verified previous transport BEFORE overwriting
    // `terminal.pid`, but do NOT terminate it until the new legacy handshake
    // succeeds (`takeover_complete`). Fail closed if a live previous transport
    // cannot be verified so two transports cannot silently coexist.
    let prev_had_direct = takeover && crate::runtime::read_active_direct_listen().is_some();
    let prev_transport_raw = if takeover {
        match capture_previous_transport_for_takeover() {
            Ok(prev) => prev,
            Err(e) => {
                if let Some(w) = status {
                    let _ = w.fail(&e);
                }
                eprintln!("omtc {crash_context}: {e}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    // Wrap status early so that fatal-init exits can emit FAIL to the supervisor.
    let status = std::sync::Arc::new(std::sync::Mutex::new(status));

    // #28 startup gate: a stop marker means this agent parked itself
    // after the server repeatedly denied it as inactive. Every
    // transport entry funnels through here (start / takeover /
    // restart / autostart pulls), so this single gate covers them
    // all — BEFORE the holder starts or any PID is written. The
    // scheduler may keep invoking us every minute; exiting 0 here is
    // cheap and Windows' RestartOnFailure does not retry clean
    // exits. `omtc resume` clears the marker.
    if let Some(code) = ws::TerminalClient::read_inactive_exit_marker() {
        if let Ok(mut guard) = status.lock()
            && let Some(w) = guard.take()
        {
            let _ = w.inactive();
        }
        println!(
            "This agent is parked: the server repeatedly denied it as inactive ({}). \
             After the account is reactivated (sign in again), run `omtc resume` here.",
            code
        );
        tracing::info!(
            "transport entry refused: inactive-exit marker present ({})",
            code
        );
        std::process::exit(0);
    }

    // Ignore SIGHUP
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }

    // Load config BEFORE the holder starts: load_config_or_exit persists an
    // env-provided config (SC_* env vars) to client.conf, and the holder
    // child prefers the OMT_MAX_ALIVE_SESSIONS value this binary exported
    // from the same snapshot at startup (main.rs, pre-runtime) — the two
    // gates must agree on one config snapshot (codex impl-review finding 7).
    let cfg = load_config_or_exit();

    // Ensure PTY holder is running. #28: on a resumed start the
    // destructive ensure was ALREADY done (probe-only) by the resumed
    // entry before reaching here — calling it again would kill a busy
    // holder, which resume promised never to do.
    //
    // issue #16, codex round 6: a transport started by the session-preserving
    // takeover keeps that promise for its whole life — the policy below is
    // what BOTH the start and every reconnect (further down) go through.
    let holder_policy = crate::runtime::HolderPolicy::for_start(resumed, keep_holder);
    if resumed {
        // Already probed by run_terminal_foreground_resumed.
    } else if let Err(e) = crate::runtime::ensure_holder_with(holder_policy) {
        eprintln!("error starting pty holder: {}", e);
        if keep_holder {
            eprintln!(
                "the transport was not started: the running pty-holder could not be reused \
                 and was left as it is (sessions kept). Nothing was changed for the holder — \
                 see the reason above."
            );
        }
        record_terminal_crash(
            crash_context,
            &format!("error starting pty holder: {e}"),
            None,
        );
        if let Ok(mut guard) = status.lock()
            && let Some(w) = guard.take()
        {
            let _ = w.fail(&format!("holder: {}", e));
        }
        std::process::exit(1);
    }

    let server_url = &cfg.server_url_cache;
    if server_url.is_empty() {
        eprintln!("error: no server URL cached, run register first");
        record_terminal_crash(
            crash_context,
            "no server URL cached, run register first",
            None,
        );
        if let Ok(mut guard) = status.lock()
            && let Some(w) = guard.take()
        {
            let _ = w.fail("no server URL cached, run register first");
        }
        std::process::exit(1);
    }

    let (mut client, rx) = ws::TerminalClient::new(server_url, &cfg.device_token);
    client.set_self_device_id(&cfg.device_id);
    // #622 P3: WS-leg proxy mode from client.conf (`omtc proxy`). None =
    // follow, the OMTC_WS_PROXY env var decides (4.2.31 first cut).
    client.set_ws_proxy(cfg.ws_proxy_mode, cfg.ws_proxy_url.clone());
    // File-transfer size caps from client.conf (0 = unlimited).
    client.set_file_size_limits(
        cfg.effective_file_max_upload_size(),
        cfg.effective_file_max_download_size(),
    );
    // P2P opt-out (#208 §5): client.conf `p2p_enabled=false` or
    // OMT_DISABLE_P2P=1 (same switch the omtn shell honors) refuses every
    // viewer SIGNAL with an immediate empty-blob reply.
    let p2p_enabled = !cfg.p2p_disabled()
        && !std::env::var("OMT_DISABLE_P2P")
            .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
    client.set_stun_domain(stun_discovery_domain(&cfg));
    client.set_p2p_enabled(p2p_enabled);
    if !p2p_enabled {
        tracing::info!("p2p disabled by config — viewer SIGNALs will be refused");
    }
    if takeover {
        client.set_takeover(true);
        tracing::info!("Taking over transport...");
    }

    // Load the device identity key for E2E encryption. A transport without a
    // usable identity would have every session rejected at AUTH — and its pid
    // file would still look "healthy" to `omtc start`, so degrade-and-run is
    // how devices get silently stuck. Fail loudly instead; autostart retries
    // and the crash report records the reason.
    let identity_override: Option<std::path::PathBuf> = std::env::args()
        .position(|a| a == "--identity")
        .and_then(|i| std::env::args().nth(i + 1))
        .map(std::path::PathBuf::from);

    let handler =
        match omtc_lib::identity::load_or_init_runtime_identity(identity_override.as_deref()) {
            Ok(key) => {
                let ak_cache = std::sync::Arc::new(std::sync::Mutex::new(
                    omtc_lib::ssh_keys::AuthorizedKeysCache::new(
                        omtc_lib::ssh_keys::home_ssh_dir().join("authorized_keys"),
                    ),
                ));
                omtc_lib::auth::AuthHandler::new(key, ak_cache)
            }
            Err(e) => {
                let reason = format!("identity key unavailable: {e}");
                eprintln!("error: {reason}");
                record_terminal_crash(crash_context, &reason, None);
                if let Ok(mut guard) = status.lock()
                    && let Some(w) = guard.take()
                {
                    let _ = w.fail(&reason);
                }
                std::process::exit(1);
            }
        };

    // Surface identity continuity: a changed fingerprint means the browser's
    // TOFU pin will demand re-verification — never leave that silent.
    let identity_fp = handler.pubkey_fingerprint();
    // gitea#8 M4: the RAW key must be captured BEFORE the handler moves
    // into the client — the V2 refresh branch derives the wire source_id
    // fingerprint from it (SHA-256 over the raw key, e2e_crypto formula).
    let identity_pubkey_raw = handler.pubkey_raw();
    match cfg.identity_fp.as_deref() {
        None => {}
        Some(prev) if prev != identity_fp => {
            tracing::warn!(
                "device identity changed since last run: {} -> {} (browsers will require re-verification)",
                prev,
                identity_fp
            );
        }
        Some(_) => {}
    }
    // Persist ONLY the fingerprint, from a FRESH read: this process's
    // startup snapshot may be hours stale, and writing it back wholesale
    // would revert a concurrent `omtc upgrade` release-pin rotation that
    // committed in between (4.2.32 audit F-2 slow batch: old-snapshot
    // overwrite race). The remaining fresh-read→save window is
    // milliseconds and would need file locking to close entirely.
    match ClientConfig::load_or_absent(&ClientConfig::default_config_path()) {
        Ok(mut fresh) => {
            if fresh.identity_fp.as_deref() != Some(identity_fp.as_str()) {
                fresh.identity_fp = Some(identity_fp.clone());
                if let Err(e) = fresh.save(&ClientConfig::default_config_path()) {
                    tracing::warn!("failed to persist identity_fp to client.conf: {}", e);
                }
            }
        }
        Err(e) => {
            tracing::warn!("not persisting identity_fp (config unreadable): {}", e);
        }
    }
    client.set_auth_handler(handler);
    tracing::info!("E2E encryption enabled (identity {})", identity_fp);

    let previous = match write_legacy_transport_pid(prev_transport_raw) {
        Ok(previous) => previous,
        Err(error) => {
            if let Ok(mut guard) = status.lock()
                && let Some(w) = guard.take()
            {
                let _ = w.fail(&error);
            }
            eprintln!("omtc {crash_context}: {error}");
            std::process::exit(1);
        }
    };
    if !cfg!(target_os = "macos") || previous.is_none() {
        write_runtime_version_file();
    }
    let prev_transport = std::sync::Arc::new(std::sync::Mutex::new(previous));

    let cancel = CancellationToken::new();
    watch_shutdown_signals(&cancel);
    let prev_transport_cleanup = prev_transport.clone();
    run_terminal_link(
        client,
        rx,
        &cfg,
        identity_pubkey_raw,
        cancel,
        LinkOptions {
            takeover,
            resumed,
            keep_holder,
            holder_policy,
            status,
            prev_transport,
            prev_had_direct,
        },
        None,
    ).await;
    // If takeover never reached `takeover_complete` (the previous transport was
    // never stopped and is still alive), restore `terminal.pid` to its PID so a
    // subsequent takeover retry can still find and replace it.
    let restored = prev_transport_cleanup
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
        .is_some_and(|previous| previous.restore_pid_record());
    if !restored {
        remove_pid_file();
    }
}

fn watch_shutdown_signals(cancel: &CancellationToken) {
    // Set up signal handler
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        let sigterm = async {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok() {
                Some(mut signal) => {
                    signal.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        #[cfg(not(unix))]
        let sigterm = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => tracing::info!("SIGINT received, shutting down..."),
            _ = sigterm => tracing::info!("SIGTERM received, shutting down..."),
        }
        cancel_sig.cancel();
    });
}

struct LinkOptions {
    takeover: bool,
    resumed: bool,
    keep_holder: bool,
    holder_policy: crate::runtime::HolderPolicy,
    status: Arc<std::sync::Mutex<Option<crate::takeover_pipe::StatusWriter>>>,
    prev_transport: Arc<std::sync::Mutex<Option<PreviousTransport>>>,
    prev_had_direct: bool,
}

enum ViewerSocket {
    WebSocket(Box<ws::ViewerSocket>),
    Tunnel(Box<tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>>),
}

struct ViewerLink {
    socket: ViewerSocket,
    relayed: bool,
    allow_direct_tofu: bool,
    on_visitor_authorized: Option<tokio::sync::oneshot::Sender<()>>,
}

async fn run_terminal_link(
    mut client: ws::TerminalClient,
    rx: tokio::sync::mpsc::Receiver<TerminalMessage>,
    cfg: &ClientConfig,
    identity_pubkey_raw: Vec<u8>,
    cancel: CancellationToken,
    options: LinkOptions,
    viewer: Option<ViewerLink>,
) {
    let LinkOptions {
        takeover,
        resumed,
        keep_holder,
        holder_policy,
        status,
        prev_transport,
        prev_had_direct,
    } = options;
    let crash_context = if takeover { "takeover" } else { "start" };
    let is_viewer = viewer.is_some();
    let output_flush_ms = std::env::var("OMT_FLUSH_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(ClientConfig::clamp_output_flush_ms)
        .unwrap_or_else(|| cfg.effective_output_flush_ms());
    let ws_sender = client.sender();
    let session_state_cleaner = client.session_state_cleaner();
    let sock_path = holder::holder_socket_path();
    let sock_path_str = sock_path.to_string_lossy().to_string();

    // Activity windows from client.conf (effective after `omtc takeover`).
    // Echo output never activates an idle session and keeps an already-active
    // session's lease refreshed, so the windows cannot fabricate an idle on
    // their own; the clamp below only bounds a single suppression burst so a
    // quiet session cannot stay echo-suppressed for longer than one idle
    // window after its last real output.
    let activity_idle_after = Duration::from_secs(cfg.effective_activity_idle_after_secs());
    let mut activity_echo_window = Duration::from_secs(cfg.effective_activity_echo_window_secs());
    if activity_echo_window >= activity_idle_after {
        tracing::warn!(
            echo_window_secs = cfg.effective_activity_echo_window_secs(),
            idle_after_secs = cfg.effective_activity_idle_after_secs(),
            "activity_echo_window_secs must stay below activity_idle_after_secs; clamping"
        );
        activity_echo_window = activity_idle_after.saturating_sub(Duration::from_secs(1));
    }
    if is_viewer {
        tracing::debug!(
            echo_window = ?activity_echo_window,
            idle_after = ?activity_idle_after,
            "activity windows armed (viewer)"
        );
    } else {
        tracing::info!(
            echo_window = ?activity_echo_window,
            idle_after = ?activity_idle_after,
            "activity windows armed (RUST_LOG=omtc::cmd_terminal=debug prints activity-trace forensics)"
        );
    }

    // Gate: only forward holder→WS output after WS connection is established.
    // During takeover, this prevents the overlap period where both old and new
    // transports forward the same PTY output to the server (causing doubling).
    let ws_ready = Arc::new(AtomicBool::new(!takeover));
    let activity_tracker = Arc::new(std::sync::Mutex::new(ActivityTracker::new(
        activity_echo_window,
        activity_idle_after,
    )));
    // A takeover's claim callback can finish before the server sends
    // takeover_complete. Keep those session ids until holder→WS forwarding is
    // enabled, then replay the current activity state.
    let pending_activity_replay = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    // Activity idle scanner. Holder output callbacks only update the tracker
    // synchronously; this single task handles the configured quiet threshold
    // without spawning a task per output chunk.
    let activity_scan_tracker = activity_tracker.clone();
    let activity_scan_fwd = ws_sender.clone();
    let activity_scan_ready = ws_ready.clone();
    let activity_scan_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(ACTIVITY_SCAN_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    // Takeover output is intentionally dropped until the
                    // server confirms the old transport is gone. While that
                    // gate is closed this tick emits no transition markers
                    // at all (the holder pump still refreshes busy-session
                    // leases through it, gitea#34 — that direction only
                    // ever prevents a false idle).
                    if !activity_scan_ready.load(Ordering::Acquire) {
                        continue;
                    }
                    // gitea#34 follow-up (codex F2): decide AND enqueue under
                    // one lock. Snapshotting the flip list and sending after
                    // the release raced the output callback's active marker:
                    // scan flips Idle → callback flips Active + enqueues
                    // active → scan enqueues the stale idle → every browser
                    // shows "done" for a session the tracker knows is Active
                    // (and the sent active had cleared its pending flag, so
                    // nothing retried). try_send is non-blocking, so holding
                    // the mutex across it is safe.
                    {
                        let mut tracker = activity_scan_tracker.lock().unwrap();
                        for session_id in tracker.mark_idle_due(Instant::now()) {
                            tracing::debug!(
                                sid = %session_id,
                                "activity-trace: IDLE marker (quiet for idle_after)"
                            );
                            if let Err(e) =
                                activity_scan_fwd.try_send(activity_marker(
                                    session_id.clone(),
                                    ActivityState::Idle,
                                ))
                            {
                                // The tracker already flipped this entry to
                                // Idle. Dropping the marker here would leave
                                // it Idle forever, and with omts no longer
                                // sweeping marker-capable omtc the session
                                // would stay "working" in every browser
                                // until the next real output cycle. Roll the
                                // entry back so the next 1s tick resends.
                                tracker.restore_active(&session_id);
                                tracing::warn!(
                                    session_id,
                                    error = %e,
                                    "activity idle marker dropped; will retry next scan"
                                );
                            }
                        }
                        // Retry active markers whose try_send failed on a
                        // full channel — the transition already happened
                        // in-tracker, so nothing else would ever resend
                        // them. Redundant deliveries are de-duplicated by
                        // the relay's activity memo.
                        for session_id in tracker.pending_active_markers() {
                            if activity_scan_fwd
                                .try_send(activity_marker(
                                    session_id.clone(),
                                    ActivityState::Active,
                                ))
                                .is_ok()
                            {
                                tracing::debug!(
                                    sid = %session_id,
                                    "activity-trace: ACTIVE marker (scan retry of pending)"
                                );
                                tracker.mark_active_marker_sent_if(&session_id, true);
                            }
                        }
                    }
                }
                _ = activity_scan_cancel.cancelled() => return,
            }
        }
    });

    // Connect to holder (with reconnect loop in background)
    let holder_cancel = cancel.clone();
    let holder_sock = sock_path_str.clone();
    let ws_fwd = ws_sender.clone();
    // #28: resumed starts never let the reconnect path kill a busy holder.
    let holder_resumed = resumed;
    // issue #16, codex round 6: neither does the session-preserving takeover
    // (it parks nobody — it keeps retrying with the holder left alone).
    let holder_kept = keep_holder;
    let (holder_tx, mut holder_rx) =
        tokio::sync::mpsc::channel::<omtc_lib::holder::HolderMessage>(256);

    // Signed renames land in the transport (omtc-lib) — forward the new
    // display name to the holder so `omtc ls` shows the browser-set name.
    // holder_tx exists only from here on, so the hook is attached after the
    // channel is created (well before `run()` starts the WS loop).
    {
        let holder_tx = holder_tx.clone();
        client.set_on_session_rename(std::sync::Arc::new(move |session_id, name| {
            if let Err(e) = holder_tx.try_send(omtc_lib::holder::HolderMessage {
                msg_type: "set_name".into(),
                session_id: session_id.to_string(),
                name: name.to_string(),
                ..Default::default()
            }) {
                // Display-only loss: `omtc ls` keeps showing the old label
                // until the next rename. Log so the symptom is diagnosable.
                tracing::debug!(
                    session_id,
                    name,
                    error = %e,
                    "set_name dropped (holder channel full or closed)"
                );
            }
        }));
    }

    // Output coalescing buffer: accumulates raw bytes per session, flushed
    // periodically by a dedicated task.  This dramatically reduces the number
    // of WS messages when TUI apps (Claude Code, vim, etc.) produce rapid
    // output, preventing channel overflow and browser disconnects.
    // Uses std::sync::Mutex (not tokio) so the synchronous holder callback
    // can lock without spawning — preserving message order.
    let coalesce_buf: Arc<std::sync::Mutex<HashMap<String, CoalescedBuf>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let coalesce_notify = Arc::new(FlushSignal::default());
    let flush_buf = coalesce_buf.clone();
    let flush_fwd = ws_sender.clone();
    let flush_cancel = cancel.clone();
    let flush_notify = coalesce_notify.clone();
    tokio::spawn(async move {
        let flush_interval = std::time::Duration::from_millis(output_flush_ms);
        loop {
            tokio::select! {
                _ = flush_notify.wait(flush_interval) => {}
                _ = flush_cancel.cancelled() => return,
            }
            // Codex round 5: drain per session and enqueue losslessly with
            // the buffer mutex held (see flush_coalesced_session) — the old
            // drain-all-then-await pattern let control messages overtake a
            // session's still-unsent output.
            // Codex round 7: the enumeration waits on the same mutex the
            // flusher holds across its (potentially slow) lossless send —
            // park this task on the blocking pool for the wait instead of
            // pinning a worker thread.
            let sessions: Vec<String> = tokio::task::block_in_place(|| {
                let buf = flush_buf.lock().unwrap();
                buf.keys().cloned().collect()
            });
            for session_id in sessions {
                flush_coalesced_session(&flush_buf, &flush_fwd, &session_id);
            }
        }
    });

    // Holder relay task: manages holder connection lifecycle
    let relay_ws_ready = ws_ready.clone();
    let relay_coalesce_buf = coalesce_buf.clone();
    let relay_coalesce_notify = coalesce_notify.clone();
    let relay_session_state_cleaner = session_state_cleaner.clone();
    let relay_activity_tracker = activity_tracker.clone();
    // Batch 3b (#210 §5.1): credit returns for holder output flow control —
    // cloned before the move so the dispatcher below keeps its own handle.
    let holder_credit_tx = holder_tx.clone();
    // gitea#8 M2: failed credit returns are BANKED, never dropped (see
    // PendingCreditReturns) — a reliable drain task ships banked debt by
    // awaiting capacity; a closed channel is the generation dying.
    let relay_credit_returns = Arc::new(PendingCreditReturns::default());
    // #211: PTY-instance creation registry — shared by the ws→holder create
    // dispatch (below) and this relay task (deregister on death, reconcile
    // on (re)connect).
    let create_registry = Arc::new(CreateRegistry::new());
    let relay_create_registry = create_registry.clone();
    // Ever-live sid memo (codex P2-11/P2-14): sids this relay has SEEN alive
    // (holder status running, or any reconcile's live list). Unlike the
    // create registry it never shrinks — it distinguishes "was live here,
    // may keep in-flight file transfers" from "never live in this process"
    // (a frozen-view sid: file ops must be refused, and an old holder's
    // "session not found" for it must not be rewritten into exited).
    let ever_live_sessions: Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
        Arc::new(std::collections::HashSet::new().into());
    let relay_ever_live = ever_live_sessions.clone();
    // #211 rev (create receipts): a committed fresh create awaits the
    // holder's actual verdict before the browser sees its success receipt —
    // enqueueing into the holder UDS channel is NOT "spawned" (the holder
    // can refuse: alive-session cap, spawn failure). The holder-status arm
    // below resolves the receipt (non-error status → success nonce, error →
    // fail-closed ack); a holder disconnect fails every outstanding receipt.
    // The entry is inserted BEFORE the create is forwarded so the "running"
    // status cannot outrun it through the forward task.
    let create_receipt_book = Arc::new(CreateReceiptBook::new(
        create_registry.clone(),
        session_state_cleaner.clone(),
    ));
    let relay_create_receipt_book = create_receipt_book.clone();
    // Verdict-timeout sweep ticker: the 10s receipt timeout must stay
    // effective even when no new creates (inserts) or holder statuses
    // arrive. Dies with the terminal runtime.
    {
        let sweep_book = create_receipt_book.clone();
        let sweep_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = sweep_cancel.cancelled() => break,
                    _ = tick.tick() => sweep_book.sweep_expired(),
                }
            }
        });
    }
    tokio::spawn(async move {
        // Threshold for immediate flush (bytes per session)
        const COALESCE_THRESHOLD: usize = 32 * 1024;
        let subscriptions = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<String>::new()));
        let catalog_view = Arc::new(std::sync::Mutex::new(None::<String>));
        let mut first_attempt = is_viewer;

        loop {
            if holder_cancel.is_cancelled() {
                return;
            }
            let fwd = ws_fwd.clone();
            let msg_ws_ready = relay_ws_ready.clone();
            let cb = relay_coalesce_buf.clone();
            let cn = relay_coalesce_notify.clone();
            let session_state_cleaner = relay_session_state_cleaner.clone();
            let activity_tracker = relay_activity_tracker.clone();
            // Per (re)connect iteration: the generation is established
            // BEFORE the callback closure exists — connect_holder starts
            // the read task (and thus the callback) before it returns, so
            // bumping only after a successful connect would let a fresh
            // connection's first credits be stamped with the DEAD
            // generation and dropped by the consumer (codex r3 F13). A
            // failed connect wastes a generation number; nothing stamps it.
            let conn_generation = relay_credit_returns.bump_generation();
            let holder_credit_tx = holder_credit_tx.clone();
            let relay_credit_returns = relay_credit_returns.clone();
            let create_registry = relay_create_registry.clone();
            let receipt_book = relay_create_receipt_book.clone();
            let ever_live = relay_ever_live.clone();
            let subscribed = subscriptions.clone();
            let catalog_sid = catalog_view.clone();
            let ever_live_for_spawns = relay_ever_live.clone();
            let stalled_viewer = holder_cancel.clone();
            let holder_on_message = move |msg: omtc_lib::holder::HolderMessage| {
                // Bound at iteration start: this callback belongs to
                // generation `conn_generation` (see the bump above).
                // Batch 3b (#210 §5.1): the chunk left the holder's queue
                // the moment this callback runs — return its read credit
                // BEFORE any drop path (the ws_ready gate deliberately
                // discards output during takeover; that must not leak the
                // credit or the holder would stall the session). An old
                // (ungated) holder ignores the unknown message type.
                if output_owes_credit(&msg) {
                    // gitea#8 M2: a bare `let _ = try_send` here DROPS the
                    // return whenever the holder channel is full — the
                    // holder's per-(conn,session) pool drains to zero and
                    // the session's reads stall until the 20s starvation
                    // suspension. Bank the debt; on failure the accumulator
                    // keeps exactly ONE reliable drain task waiting for
                    // capacity (codex M2 review F2/F3/F12) and stamps every
                    // ship with the current holder-connection generation
                    // (F4).
                    // gitea#8 R7-05: a SPLIT read's head frame defers its
                    // credit to the suffix frame — returning for both
                    // inflated the pool (probe: 4 → deduct 1 → return 2 →
                    // 5) and weakened backpressure.
                    relay_credit_returns.return_credit(
                        &holder_credit_tx,
                        conn_generation,
                        &msg.session_id,
                        1,
                    );
                }
                // #211 rev: resolve pending create receipts with the
                // holder's actual verdict BEFORE the ws_ready gate — the
                // receipt is device-internal bookkeeping and must survive a
                // takeover gating window (a stuck receipt would hang the
                // browser's create). Non-error status = the PTY instance
                // exists (commit + success receipt); error = refuse, fail
                // closed, free the #211 gate. Attempt-aware: a verdict
                // answering an older create never commits a newer nonce.
                if msg.msg_type == "status" && !msg.session_id.is_empty() {
                    receipt_book.resolve_with_attempt(
                        &msg.session_id,
                        msg.attempt,
                        msg.status != "error",
                        "holder refused the create",
                    );
                }
                if !msg_ws_ready.load(Ordering::Acquire) {
                    tracing::debug!(
                        "holder→ws GATED (ws_ready=false): type={} session={}",
                        msg.msg_type,
                        msg.session_id
                    );
                    // gitea#34: the frame is dropped for the stream (a
                    // takeover must not double-forward), but PTY output is a
                    // fact about the session — keep the activity lease
                    // refreshed so a >idle_after takeover does not flip a
                    // busy session to idle the moment the gate reopens.
                    // No marker is emitted here; the post-gate replay and
                    // the scan tick's pending retries carry the state.
                    if msg.msg_type == "output" {
                        let mut tracker = activity_tracker.lock().unwrap();
                        tracker.observe_output(&msg.session_id, Instant::now());
                    }
                    return; // WS not ready yet (takeover in progress), drop output
                }
                // Helper: drain any pending coalesced output for a session
                // so it arrives at the browser BEFORE control messages (status,
                // snapshot_begin) that depend on correct ordering. Codex
                // round 5: the shared flush enqueues losslessly while holding
                // the buffer mutex, so the following control message can
                // never overtake the drained bytes — if the channel is full,
                // this blocks (backpressuring the holder read task) instead
                // of re-coalescing and letting the control message through.
                let flush_session =
                    |session_id: &str, sender: &tokio::sync::mpsc::Sender<TerminalMessage>| {
                        flush_coalesced_session(&cb, sender, session_id);
                    };

                let forward = |frame| {
                    let sent = send_ordered_frame(&fwd, frame);
                    if !sent && is_viewer {
                        stalled_viewer.cancel();
                    }
                    sent
                };
                match msg.msg_type.as_str() {
                    "session_event" if is_viewer => {
                        let Ok(mut event) = serde_json::from_str::<TerminalMessage>(&msg.data) else {
                            tracing::warn!("malformed holder session event");
                            return;
                        };
                        if event.msg_type == "list_sessions_reply" {
                            *catalog_sid.lock().unwrap() = Some(event.session_id.clone());
                        }
                        if event.msg_type == "acp_live" {
                            subscribed.lock().unwrap().insert(event.session_id.clone());
                            ever_live.lock().unwrap().insert(event.session_id);
                            return;
                        }
                        if event.msg_type == "acp_receipt" {
                            let Ok(attempt) = event.req_id.parse() else { return };
                            let spawned = event.status == "spawned";
                            receipt_book.resolve_with_attempt(&event.session_id, attempt, spawned, &event.data);
                            if event.status != "error" {
                                subscribed.lock().unwrap().insert(event.session_id.clone());
                                ever_live.lock().unwrap().insert(event.session_id);
                                return;
                            }
                            event.msg_type = "error".into();
                            event.status = "acp_create_failed".into();
                            event.req_id.clear();
                        }
                        forward(event);
                    }
                    "output" => {
                        // Only raw holder output drives activity. Snapshot
                        // chunks below are explicitly replay data and must not
                        // make a quiet session appear active.
                        // gitea#34 follow-up (codex F2): the transition and
                        // its enqueue stay under one lock, mirroring the scan
                        // tick — sending outside the lock let a concurrent
                        // scan tick interleave a stale idle marker AFTER this
                        // active one. try_send is non-blocking; holding the
                        // mutex across it is safe. A failed try_send leaves
                        // the marker pending — the 1s scan retries it (a
                        // dropped active marker used to leave a busy session
                        // "done" in every browser forever).
                        // codex F7: the echo verdict is taken HERE, at append
                        // time, and travels with the coalesced bytes — the
                        // flush must not re-evaluate the window later.
                        let batch_echo = {
                            let mut tracker = activity_tracker.lock().unwrap();
                            let (became_active, is_echo) =
                                tracker.observe_output_echo(&msg.session_id, Instant::now());
                            if became_active {
                                let sent = fwd
                                    .try_send(activity_marker(
                                        msg.session_id.clone(),
                                        ActivityState::Active,
                                    ))
                                    .is_ok();
                                tracing::debug!(
                                    sid = %msg.session_id,
                                    sent,
                                    "activity-trace: ACTIVE marker (new transition)"
                                );
                                if !sent {
                                    tracing::debug!(
                                        session_id = %msg.session_id,
                                        "activity active marker dropped; scan tick will retry"
                                    );
                                }
                                tracker.mark_active_marker_sent_if(&msg.session_id, sent);
                            }
                            is_echo
                        };
                        // Decode base64 output from holder and append to coalescing buffer.
                        // The flush task will re-encode and send periodically.
                        // Uses std::sync::Mutex so we lock synchronously here,
                        // preserving the exact order of output chunks.
                        // Codex round 7: this mutex is held across the
                        // flusher's lossless send — a contended append parks
                        // on the blocking pool (single-pump schedulers stay
                        // live; credit returns keep flowing).
                        if let Ok(raw) = STANDARD.decode(&msg.data) {
                            tokio::task::block_in_place(|| {
                                let mut buf = cb.lock().unwrap();
                                // A new session may arrive after the flusher snapshots the other keys.
                                let first = !buf.contains_key(&msg.session_id);
                                append_coalesced_batch(&mut buf, &msg.session_id, &raw, batch_echo);
                                if first {
                                    cn.started.notify_one();
                                }
                                if buf[&msg.session_id].data.len() >= COALESCE_THRESHOLD {
                                    cn.urgent.notify_one();
                                }
                            });
                        }
                    }
                    "status" => {
                        // Ever-live memo (see the declaration): every
                        // running verdict this relay witnesses counts.
                        if msg.status == "running" && !msg.session_id.is_empty() {
                            ever_live.lock().unwrap().insert(msg.session_id.clone());
                        }
                        // A status answering a DIFFERENT (older) attempt
                        // describes a stale instance, not the generation the
                        // client currently awaits or hosts — its death must
                        // not reopen the gate, wipe crypto state, or end the
                        // newer generation's browser view of this sid. The
                        // awaiting attempt is whichever generation holds the
                        // sid: a pending receipt, or the registry entry (a
                        // create is already registered before its receipt is
                        // inserted, so the registry covers the liveness-list
                        // window). Unknown generations (attempt 0, reconciled
                        // survivors) never read as stale. attempt=0 statuses
                        // (legacy holders) resolve to today's behavior.
                        let awaited = receipt_book
                            .pending_attempt(&msg.session_id)
                            .or_else(|| create_registry.attempt_of(&msg.session_id))
                            .filter(|a| *a != 0);
                        let stale_for_pending =
                            awaited.is_some_and(|a| msg.attempt != 0 && msg.attempt != a);
                        if stale_for_pending {
                            tracing::debug!(
                                "holder→ws: dropping stale status for session {} (attempt {} vs awaited {})",
                                msg.session_id,
                                msg.attempt,
                                awaited.unwrap()
                            );
                            return;
                        }
                        // Flush pending output before status so the browser
                        // sees all output before "exited".
                        flush_session(&msg.session_id, &fwd);
                        let was_active = if matches!(msg.status.as_str(), "exited" | "error") {
                            let mut tracker = activity_tracker.lock().unwrap();
                            tracker.remove(&msg.session_id)
                        } else {
                            false
                        };
                        if was_active
                            && let Err(e) = fwd.try_send(activity_marker(
                                msg.session_id.clone(),
                                ActivityState::Idle,
                            ))
                        {
                            tracing::debug!(
                                session_id = %msg.session_id,
                                error = %e,
                                "activity idle marker dropped"
                            );
                        }
                        if matches!(msg.status.as_str(), "exited" | "error")
                            && !msg.session_id.is_empty()
                        {
                            // #211: a dead instance no longer holds a
                            // creation proof — the next create for this
                            // sid is fresh. Attempt-guarded: if a newer
                            // generation registered in the microseconds
                            // since the stale check, its entry survives.
                            create_registry.deregister_if_current(&msg.session_id, msg.attempt);
                            // Cleanup is DELAYED (and generation-checked
                            // at fire time): the frames still queued for
                            // this sid (final output, a create receipt
                            // resolved by this very status) must be
                            // encrypted by the write pump before the key
                            // disappears.
                            schedule_delayed_session_cleanup(
                                &session_state_cleaner,
                                &msg.session_id,
                            );
                        }
                        tracing::debug!(
                            "holder→ws FWD status: session={} status={} exit_code={}",
                            msg.session_id,
                            msg.status,
                            msg.exit_code
                        );
                        let _ = fwd.try_send(TerminalMessage {
                            msg_type: "status".into(),
                            session_id: msg.session_id,
                            status: msg.status,
                            exit_code: msg.exit_code,
                            ..Default::default()
                        });
                    }
                    "resize" => {
                        // The confirm is holder-broadcast: SOME viewer
                        // (browser or a local `omtc attach`) just changed
                        // the PTY geometry, and the SIGWINCH redraw that
                        // follows is viewer-caused. The browser paths arm
                        // the echo window at their own forward sites, but
                        // the ATTACH path had no arm at all: an attached
                        // TUI's redraw after its window resized was
                        // promoted to activity_active, fabricating a
                        // doing/done loop on a session nobody is working
                        // in (2026-10-10 report). Arming here covers every
                        // resize source at one site; the browser paths'
                        // earlier arm is just refreshed (idempotent).
                        activity_tracker.lock().unwrap().arm_echo_window(
                            &msg.session_id,
                            Instant::now(),
                            "holder-resize-confirm",
                        );
                        flush_session(&msg.session_id, &fwd);
                        let _ = fwd.try_send(holder_resize_confirmation_for_browser(msg));
                    }
                    "snapshot_v2" => {
                        // gitea#8 M3: holder V2 frames ride the session
                        // FIFO in BEGIN/CHUNK*/END order — forward each
                        // one verbatim (data is already base64 of the
                        // proto frame; the send-side converter maps it to
                        // TYPE_SNAPSHOT_V2 with status="snapshot").
                        flush_session(&msg.session_id, &fwd);
                        forward(TerminalMessage {
                            msg_type: "snapshot_v2".into(),
                            session_id: msg.session_id,
                            data: msg.data,
                            status: "snapshot".into(),
                            ..Default::default()
                        });
                    }
                    "terminal_path_result" => {
                        let _ = fwd.try_send(TerminalMessage {
                            msg_type: "file_resolve_terminal_path_resp".into(),
                            session_id: msg.session_id,
                            req_id: msg.req_id,
                            data: msg.data,
                            status: "ok".into(),
                            ..Default::default()
                        });
                    }
                    "snapshot_result" => {
                        // Flush pending output before snapshot so the browser
                        // receives it before snapshot_begin discards buffered data.
                        flush_session(&msg.session_id, &fwd);
                        if let Ok(snapshot) = STANDARD.decode(&msg.data) {
                            let snapshot = snapshot_payload_for_browser(snapshot);
                            // Tell the browser a snapshot is coming so it can
                            // discard any live output already buffered (which
                            // overlaps with the snapshot and would cause duplication).
                            // Include cursor position from the holder (passed in
                            // msg.message as "row,col") so the browser can apply
                            // CUP after flushing all buffered data.
                            // Last-page cache (feature train 2026-10): a CACHED
                            // result carries `cached: <captured_at_unix>` instead
                            // — the browser labels the view "page captured at"
                            // and skips the CUP. Old webs parse "row,col" fields
                            // leniently, so the skew window is degraded-but-safe.
                            let begin_data = if msg.cached {
                                format!("cached:{}", msg.captured_at_unix)
                            } else {
                                msg.message.clone()
                            };
                            if !forward(TerminalMessage {
                                msg_type: "snapshot_begin".into(),
                                session_id: msg.session_id.clone(),
                                data: begin_data, // "row,col" cursor or "cached:<unix>"
                                ..Default::default()
                            }) { return; }
                            const CHUNK: usize = 16384;
                            for chunk in snapshot.chunks(CHUNK) {
                                if !forward(TerminalMessage {
                                    msg_type: "output".into(),
                                    session_id: msg.session_id.clone(),
                                    data: STANDARD.encode(chunk),
                                    status: "snapshot".into(),
                                    ..Default::default()
                                }) { return; }
                            }
                            // Applied-geometry report (issue #174): the snapshot
                            // renders at the PTY's geometry, but the snapshot
                            // payload itself carried no size — a surface that
                            // missed the resize broadcasts rendered misaligned
                            // with no recover-size button (lastSeenPtySize
                            // unknown) and the scheduler could not self-heal
                            // (confirmedPty invalidated). A senderId=0 resize
                            // frame right after the chunks lets every observer
                            // re-anchor. Skipped when the holder reports 0x0
                            // (HOLDER < this version during the upgrade skew
                            // window) — behavior then matches the old world.
                            if let Some(confirm) = snapshot_geometry_confirmation_for_browser(&msg)
                            {
                                forward(confirm);
                            }
                        }
                        if msg.cached && !msg.session_id.is_empty() {
                            // Dead-sid state recycle (codex P2-12): a frozen
                            // view is one-shot — the browser closes the WS
                            // after the geometry confirm (and its rare
                            // re-replay retry lands within seconds). The
                            // PTY-death-driven cleanup already ran for this
                            // sid, so re-arm a GENERATION-GUARDED cleanup;
                            // a later frozen view re-AUTHs and rebuilds the
                            // state (and its heartbeat) from scratch.
                            let fingerprint =
                                session_state_cleaner.session_state_fingerprint(&msg.session_id);
                            let cleaner = session_state_cleaner.clone();
                            let sid = msg.session_id.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                                cleaner.cleanup_session_state_if_unchanged(&sid, &fingerprint);
                            });
                        }
                    }
                    "error" => {
                        tracing::warn!("holder error for {}: {}", msg.session_id, msg.message);
                        // Last-page cache miss (dead sid, feature train 2026-10):
                        // surface as an ERROR frame for the viewer — NEVER a
                        // terminal status. "session not found" semantics would
                        // rewrite a lost session's history to exited and tear
                        // down the fresh frozen-view handshake (design F4).
                        if msg.message.starts_with("last_page_") && !msg.session_id.is_empty() {
                            // Wire convention (see omts session_not_found):
                            // the reason rides header.status of the error
                            // frame; the body stays empty (Class A).
                            let _ = fwd.try_send(TerminalMessage {
                                msg_type: "error".into(),
                                session_id: msg.session_id.clone(),
                                status: msg.message.clone(),
                                ..Default::default()
                            });
                        } else if msg.message == "session not found" && !msg.session_id.is_empty() {
                            // Old-holder frozen-view guard (codex P2-14): a
                            // holder predating the last-page cache answers
                            // "session not found" for a DEAD sid's refresh.
                            // Reporting exited would rewrite a lost row's
                            // history — when this relay has no live-session
                            // proof for the sid (the create registry is
                            // reconciled against the holder's live set),
                            // answer with the unsupported-cache error instead
                            // and leave the row's status alone.
                            let known_live = ever_live.lock().unwrap().contains(&msg.session_id);
                            if known_live {
                                // The holder lost a session this relay saw
                                // live (holder restart / device crash): its
                                // creation proof and E2E state died with it.
                                create_registry.deregister(&msg.session_id);
                                let was_active = {
                                    let mut tracker = activity_tracker.lock().unwrap();
                                    tracker.remove(&msg.session_id)
                                };
                                if was_active
                                    && let Err(e) = fwd.try_send(activity_marker(
                                        msg.session_id.clone(),
                                        ActivityState::Idle,
                                    ))
                                {
                                    tracing::debug!(
                                        session_id = %msg.session_id,
                                        error = %e,
                                        "activity idle marker dropped"
                                    );
                                }
                                session_state_cleaner.cleanup_session_state(&msg.session_id);
                                let _ = fwd.try_send(TerminalMessage {
                                    msg_type: "status".into(),
                                    session_id: msg.session_id,
                                    status: "exited".into(),
                                    exit_code: -1,
                                    ..Default::default()
                                });
                            } else {
                                // A sid this relay never saw live is either an
                                // old holder's dead-row refresh (the frozen
                                // view) or a session the browser has not
                                // created yet: the attach snapshot refresh
                                // routinely races TYPE_CREATE. Do NOT touch
                                // the crypto state or the create registry here
                                // — the E2E key this relay just installed is
                                // what makes the pending create decryptable,
                                // and deregistering the fresh create proof
                                // would strand it. Answering while the key is
                                // still present also avoids the old "no
                                // encryption key" encode failure.
                                tracing::info!(
                                    session_id = %msg.session_id,
                                    "holder reports unknown session for a sid this relay never saw live — answering last_page_unsupported (old holder or not-yet-created session?)"
                                );
                                let _ = fwd.try_send(TerminalMessage {
                                    msg_type: "error".into(),
                                    session_id: msg.session_id,
                                    status: "last_page_unsupported".into(),
                                    ..Default::default()
                                });
                            }
                        }
                    }
                    _ => {}
                }
            };
            // The holder's endpoint is read once; the trust is decided on
            // that same read (issue #16, codex round 6).
            let connected = match uds_client::HolderEndpoint::read(&holder_sock) {
                Ok(endpoint) => uds_client::connect_holder_with_trust(
                    &holder_sock,
                    &endpoint,
                    holder_on_message,
                    true,
                    &crate::runtime::holder_trust_at(&endpoint),
                )
                .await,
                Err(e) => Err(e),
            };
            // Idle holders exit normally. Only a new viewer's first failed dial
            // may skip the delay. Even a holder that accepts then repeatedly
            // crashes must follow the usual backoff.
            let cold_start = std::mem::take(&mut first_attempt)
                && connected.is_err()
                && holder_confirmed_absent(
                    crate::runtime::running_holder_standing(),
                    crate::runtime::probe_holder_endpoint(),
                );
            match connected {
                Ok((sender, read_handle)) => {
                    if is_viewer {
                        if sender.send(holder::HolderMessage {
                            msg_type: "session_attach".into(),
                            data: crate::current_client_version(),
                            ..Default::default()
                        }).await.is_err() {
                            read_handle.abort();
                            continue;
                        }
                        // Restore this viewer's read subscriptions only. Never repeat a catalog mutation.
                        let catalog = catalog_view.lock().unwrap().clone();
                        let sessions = subscriptions.lock().unwrap().clone();
                        if let Some(session_id) = catalog {
                            let _ = sender.send(holder::HolderMessage {
                                msg_type: "session_catalog".into(),
                                session_id,
                                req_id: "__push__".into(),
                                ..Default::default()
                            }).await;
                        }
                        for session_id in sessions {
                            if sender.send(holder::HolderMessage {
                                msg_type: "acp_resubscribe".into(),
                                session_id,
                                ..Default::default()
                            }).await.is_err() {
                                break;
                            }
                        }
                        tracing::debug!("holder connected (viewer)");
                    } else {
                        tracing::info!("holder connected");
                    }
                    // The iteration already established `conn_generation`
                    // before the callback existed (F13); the consumer below
                    // drops everything stamped with any other generation
                    // (F4: a fresh connection's pools restart at the grant
                    // and must not be inflated by the dead one's returns).
                    // #211: reconcile the creation registry against the
                    // holder's live set. Client restarts empty the registry
                    // while holder PTYs keep running — unreconciled, the next
                    // create for such a sid would REPLACE a session this
                    // client never created. Survivors are pinned with an
                    // empty nonce (proof unknown) so their creates ack
                    // spawned=false and browsers fail closed.
                    // (codex round-2 P2-E): runs as a bounded-backoff retry
                    // task so a transient list failure no longer leaves the
                    // gate shut until the next reconnect; the forward loop
                    // starts immediately and the reconciled gate keeps
                    // creates fail-closed meanwhile.
                    {
                        let reg = relay_create_registry.clone();
                        let sock = holder_sock.clone();
                        let reconcile_cancel = holder_cancel.clone();
                        let live_memo = ever_live_for_spawns.clone();
                        tokio::spawn(async move {
                            let mut delay = std::time::Duration::from_secs(1);
                            loop {
                                match crate::runtime::list_holder_sessions(&sock, false).await {
                                    Ok((sessions, _)) => {
                                        let ids: Vec<String> =
                                            sessions.iter().map(|s| s.id.clone()).collect();
                                        live_memo.lock().unwrap().extend(ids);
                                        reg.reconcile(sessions.into_iter().map(|s| s.id));
                                        return;
                                    }
                                    Err(e) => {
                                        reg.mark_unreconciled();
                                        tracing::warn!(
                                            "create registry reconcile failed (will retry): {}",
                                            e
                                        );
                                    }
                                }
                                tokio::select! {
                                    _ = tokio::time::sleep(delay) => {}
                                    _ = reconcile_cancel.cancelled() => return,
                                }
                                delay = (delay * 2).min(std::time::Duration::from_secs(30));
                            }
                        });
                    }
                    let mut read_handle = read_handle;
                    let pump_receipt_book = relay_create_receipt_book.clone();
                    loop {
                        tokio::select! {
                            Some(msg) = holder_rx.recv() => {
                                if msg.msg_type == "output_credit" {
                                    // gitea#8 M2 (codex review F2/F4): credit
                                    // returns are LOSSLESS — a drop at a full
                                    // relay queue starves the holder's read
                                    // pool. Await capacity; Closed = the
                                    // process teardown. Credits stamped with
                                    // a dead connection's generation are the
                                    // settlement itself: drop them, the new
                                    // connection's pools restart at the grant.
                                    if msg.conn_gen != conn_generation {
                                        tracing::debug!(
                                            credits = msg.credits,
                                            gen = msg.conn_gen,
                                            "dropping stale-generation credit return"
                                        );
                                        continue;
                                    }
                                    if let Err(e) = sender.send(msg).await {
                                        tracing::debug!(
                                            "credit return channel closed: {}",
                                            e
                                        );
                                    }
                                    continue;
                                }
                                // Relay-leg queue full: a dropped CREATE would
                                // strand its receipt until the verdict timeout
                                // — fail it immediately instead. (HolderSender
                                // consumes the message even on failure, so the
                                // sid is captured before the send.)
                                let is_create = msg.msg_type == "create";
                                let create_sid = msg.session_id.clone();
                                if sender.try_send(msg).is_err() && is_create {
                                    tracing::warn!(
                                        "holder send queue full — create for session {} lost, receipt fails closed",
                                        create_sid
                                    );
                                    pump_receipt_book.resolve(
                                        &create_sid,
                                        false,
                                        "holder send queue full",
                                    );
                                }
                            }
                            _ = &mut read_handle => {
                                tracing::warn!("holder connection lost");
                                break;
                            }
                            _ = holder_cancel.cancelled() => return,
                        }
                    }
                }
                Err(_) if cold_start => tracing::debug!("starting idle holder for viewer"),
                Err(e) => {
                    tracing::warn!("holder connect failed: {}", e);
                }
            }
            // #211 rev: the holder connection is gone — no verdict will ever
            // arrive for outstanding create receipts, so fail them all now
            // (a receipt resolved only on the NEXT holder connect could
            // carry a stale success into a world where the PTY died with
            // the holder).
            relay_create_receipt_book.fail_all();
            if !cold_start {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {},
                    _ = holder_cancel.cancelled() => return,
                }
            }
            // Ensure holder is running before reconnecting. #28: on a
            // resumed start the destructive ensure may SIGKILL a merely
            // busy holder — use the protected variant (PID-alive/IPC-dead
            // holder is never killed: park again instead; NO holder gets
            // started normally, so a later holder exit still recovers)
            // and park again on failure (locally running sessions outrank
            // the reconnect).
            //
            // issue #16, codex round 6: the session-preserving takeover
            // keeps its promise here too. Its holder cannot be reused for
            // now: it is left alone and this transport stays up, retrying —
            // exiting would hand the next start to autostart, whose
            // ordinary ensure may well end that holder.
            if let Err(e) = crate::runtime::ensure_holder_with(holder_policy) {
                if holder_resumed {
                    tracing::warn!(
                        "resumed reconnect: holder probe failed, parking again: {}",
                        e
                    );
                    let _ = omtc_lib::ws::TerminalClient::write_inactive_exit_marker(
                        "account_inactive",
                    );
                    holder_cancel.cancel();
                    return;
                } else if holder_kept {
                    tracing::warn!(
                        "holder cannot be reused on reconnect and was left running (sessions \
                         kept); retrying: {}",
                        e
                    );
                } else {
                    tracing::warn!("ensure holder: {}", e);
                }
            }
        }
    });

    // Claim active sessions on WS connect
    let claim_sock = sock_path_str.clone();
    // Reconcile snapshots (connect-time and periodic alike) go through the
    // client's guarded channel: it is drained at every connect and the
    // write pump rejects tags from a previous connection, so a snapshot
    // can never be applied to a connection it was not collected for.
    let claim_reconcile_tx = client.reconcile_sender();
    let claim_snapshot_gen = client.snapshot_generation();
    let claim_sender = ws_sender.clone();
    let claim_ws_ready = ws_ready.clone();
    let claim_activity_tracker = activity_tracker.clone();
    let claim_pending_activity_replay = pending_activity_replay.clone();
    let claim_ever_live = ever_live_sessions.clone();
    let is_takeover = takeover;
    let claim_on_connect = move || {
        tracing::debug!(
            "claim_on_connect: is_takeover={} ws_ready={}",
            is_takeover,
            claim_ws_ready.load(Ordering::Acquire)
        );
        // Enable holder→WS forwarding now that the WS connection is live.
        // During takeover, we wait for the server's "takeover_complete" message
        // instead — setting ws_ready here would cause output doubling because the
        // old transport is still alive during the server-side handoff window.
        if !is_takeover && !claim_ws_ready.load(Ordering::Acquire) {
            claim_ws_ready.store(true, Ordering::Release);
            tracing::info!("ws_ready: forwarding enabled after WS connect");
        }

        let sock = claim_sock.clone();
        let reconcile_tx = claim_reconcile_tx.clone();
        // Capture the generation HERE, synchronously in the connect
        // callback: the spawned task below may still be running when the
        // connection is replaced, and reading the generation inside it
        // would stamp that stale snapshot with the new connection's tag.
        let snapshot_tag = claim_snapshot_gen.load(Ordering::Acquire);
        let sender = claim_sender.clone();
        let activity_tracker = claim_activity_tracker.clone();
        let pending_activity_replay = claim_pending_activity_replay.clone();
        let activity_ws_ready = claim_ws_ready.clone();
        let ever_live = claim_ever_live.clone();
        tokio::spawn(async move {
            match crate::runtime::list_holder_sessions(&sock, false).await {
                Ok((sessions, recently_exited)) => {
                    let live: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
                    ever_live.lock().unwrap().extend(live.iter().cloned());
                    tracing::debug!(
                        "list_sessions ok: live={} recently_exited={}",
                        live.len(),
                        recently_exited.len()
                    );

                    if !live.is_empty() {
                        let ids_json = serde_json::to_string(&live).unwrap_or_default();
                        let _ = sender
                            .send(TerminalMessage {
                                msg_type: "claim".into(),
                                data: ids_json,
                                ..Default::default()
                            })
                            .await;
                        tracing::info!("claimed {} active sessions", live.len());
                    }

                    // The server clears activity state on every transport
                    // disconnect. Re-send the local state after each claim;
                    // a fresh process has no entry and therefore reports idle.
                    // During takeover, defer until takeover_complete opens the
                    // holder→WS gate so this replay cannot overlap the old
                    // transport.
                    if !live.is_empty() {
                        let defer_replay = {
                            let mut pending = pending_activity_replay.lock().unwrap();
                            if !activity_ws_ready.load(Ordering::Acquire) {
                                *pending = live.clone();
                                true
                            } else {
                                false
                            }
                        };
                        if !defer_replay {
                            let markers = activity_markers_for_sessions(
                                &activity_tracker,
                                &live,
                                Instant::now(),
                            );
                            for marker in markers {
                                if let Err(e) = sender.send(marker).await {
                                    tracing::debug!(error = %e, "activity replay marker dropped");
                                    break;
                                }
                            }
                        }
                    }

                    let payload = omt_common::reconcile::ReconcilePayload {
                        live,
                        recently_exited,
                    };
                    tracing::debug!(
                        "queueing connect-time reconcile: live={} recently_exited={} tag={}",
                        payload.live.len(),
                        payload.recently_exited.len(),
                        snapshot_tag
                    );
                    if reconcile_tx.try_send((snapshot_tag, payload)).is_err() {
                        tracing::debug!("connect-time reconcile snapshot dropped: channel busy");
                    }
                }
                Err(e) => {
                    tracing::warn!("list_sessions failed: {}, skipping reconcile", e);
                    // Don't send reconcile with empty data — an unreachable
                    // holder is not a snapshot of "no sessions".
                }
            }
        });
    };

    // Periodic reverse reconciliation (see RECONCILE_INTERVAL). The first
    // tick is skipped because claim_on_connect just sent a snapshot.
    //
    // Snapshots go through the client's dedicated reconcile channel, not the
    // general message queue: that channel is drained at every connect and
    // the pump drops tags from a previous connection, so a snapshot collected
    // around a reconnect can never be applied to the new connection.
    if !is_viewer {
        let sock = sock_path_str.clone();
        let reconcile_tx = client.reconcile_sender();
        let snapshot_gen = client.snapshot_generation();
        let ready = ws_ready.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(RECONCILE_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await; // connect-time reconcile already covered now
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                if !ready.load(Ordering::Acquire) {
                    continue; // takeover handshake not complete yet
                }
                // Tag with the generation observed BEFORE collecting: a
                // reconnect during the (async) holder read invalidates it.
                let snapshot_tag = snapshot_gen.load(Ordering::Acquire);
                let (sessions, recently_exited) =
                    match crate::runtime::list_holder_sessions(&sock, false).await {
                        Ok(snapshot) => snapshot,
                        Err(e) => {
                            tracing::warn!(
                                "periodic reconcile: list_sessions failed: {}, skipping",
                                e
                            );
                            continue;
                        }
                    };
                let payload = omt_common::reconcile::ReconcilePayload {
                    live: sessions.iter().map(|s| s.id.clone()).collect(),
                    recently_exited,
                };
                match reconcile_tx.try_send((snapshot_tag, payload)) {
                    Ok(()) => {}
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        tracing::debug!("periodic reconcile dropped: previous snapshot pending");
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        });
    }

    // WS message dispatcher
    let dispatch_ws = ws_sender.clone();
    let dispatch_holder = holder_tx.clone();
    let dispatch_ws_ready = ws_ready.clone();
    let dispatch_cleaner = session_state_cleaner.clone();
    let dispatch_activity_tracker = activity_tracker.clone();
    let dispatch_pending_activity_replay = pending_activity_replay.clone();
    let dispatch_create_registry = create_registry.clone();
    let dispatch_ever_live = ever_live_sessions.clone();
    // Fresh-create gate: receipt book (with the #211 registry) +
    // device-side alive-session cap (client.conf, 0 = unlimited).
    let dispatch_create_gate = Arc::new(FreshCreateGate {
        book: create_receipt_book.clone(),
        max_alive: cfg.effective_max_alive_sessions(),
        quota_lock: tokio::sync::Mutex::new(()),
    });
    let status_for_msg = status.clone();
    let prev_transport_for_msg = prev_transport.clone();
    // gitea#8 F09: the relay validates a SnapshotRequestV2's declared
    // viewer_id against the AUTH-recorded fingerprints for the sid.
    let v2_viewer_gate = client.key_store_handle();
    let file_operations = file_ops::FileOperationQueue::new(dispatch_ws.clone());
    let exec_registry = Arc::new(crate::device_exec::ExecRegistry::new());
    let dispatch_exec_cancel = cancel.clone();
    let dispatch_exec_sock = sock_path_str.clone();
    #[cfg(target_os = "macos")]
    let dispatch_cancel = cancel.clone();
    let on_ws_message = move |msg: TerminalMessage| {
        tracing::debug!(
            "ws→client: type={} session={} status={} exit_code={}",
            msg.msg_type,
            msg.session_id,
            msg.status,
            msg.exit_code
        );
        let ws_tx = dispatch_ws.clone();
        // Frozen-view isolation (codex P2-11): file ops for a sid this
        // relay has NEVER seen alive are refused — a dead row's read-only
        // page must not gain a device filesystem surface. Sids that WERE
        // live keep full access (an in-flight transfer at PTY death is
        // nobody's casualty).
        if msg.msg_type.starts_with("file_")
            && !msg.session_id.is_empty()
            && !dispatch_ever_live.lock().unwrap().contains(&msg.session_id)
        {
            tracing::warn!(
                session_id = %msg.session_id,
                msg_type = %msg.msg_type,
                "refusing file op for a sid never live in this relay (frozen-view isolation)"
            );
            let _ = ws_tx.try_send(TerminalMessage {
                msg_type: "error".into(),
                session_id: msg.session_id.clone(),
                status: "session_closed_readonly".into(),
                ..Default::default()
            });
            return;
        }
        let h_tx = dispatch_holder.clone();
        let activity_tracker = dispatch_activity_tracker.clone();
        let pending_activity_replay = dispatch_pending_activity_replay.clone();
        let create_registry = dispatch_create_registry.clone();
        let create_gate = dispatch_create_gate.clone();
        match msg.msg_type.as_str() {
            "create" => {
                // ACP (Agent Client Protocol) session creation rides inside E2E TYPE_CREATE
                // with reserved cmd="__omt_acp__" + JSON args { v: 1, agent_id, initial_prompt? }.
                // NEVER fall through to wrap_login_shell for ACP sentinel commands.
                if msg.cmd.trim() == crate::acp::ACP_CREATE_CMD {
                    let sid = msg.session_id.clone();
                    if !is_viewer {
                        let _ = ws_tx.try_send(TerminalMessage {
                            msg_type: "error".into(),
                            session_id: sid,
                            data: "ACP sessions require device-catalog mode on this device".into(),
                            status: "acp_not_supported".into(),
                            ..Default::default()
                        });
                        return;
                    };
                    let attempt = next_create_attempt();
                    let nonce = STANDARD.decode(&msg.data).unwrap_or_default();
                    match create_registry.on_create_with_attempt(&sid, &nonce, attempt) {
                        CreateDecision::Exists(instance_nonce) => {
                            let _ = ws_tx.try_send(create_ack_message(&sid, &instance_nonce, false));
                            let _ = h_tx.try_send(holder::HolderMessage {
                                msg_type: "snapshot".into(), session_id: sid, ..Default::default()
                            });
                        }
                        CreateDecision::Fresh(nonce) => {
                            if !create_gate.book.insert(&sid, nonce, attempt, ws_tx.clone()) {
                                create_gate.refuse_create(&sid, attempt, &ws_tx, "duplicate or full create queue");
                                return;
                            }
                            let request = holder::HolderMessage {
                                msg_type: "acp_create".into(),
                                session_id: sid.clone(),
                                attempt,
                                data: serde_json::to_string(&msg).expect("serialize ACP create"),
                                ..Default::default()
                            };
                            if h_tx.try_send(request).is_err() {
                                create_gate.book.resolve_with_attempt(&sid, attempt, false, "holder unavailable");
                            }
                        }
                    }
                    return;
                }
                // #211: the creation registry turns every TYPE_CREATE into a
                // verifiable fresh-creation. The nonce rides base64 in data
                // (empty for human-created / pre-#211 browsers — the legacy
                // path stays behavior-identical). A live instance is NEVER
                // replaced or double-spawned: its create is answered with the
                // instance's own nonce so a browser that did not create it
                // fails closed. Session ids come from omts, which #211 treats
                // as untrusted for authorization decisions.
                let create_nonce = STANDARD.decode(&msg.data).unwrap_or_default();
                // Parse args from JSON string
                let mut args: Vec<String> = Vec::new();
                if !msg.args.is_empty() {
                    if let Ok(parsed) = serde_json::from_str::<Vec<String>>(&msg.args) {
                        args = parsed;
                    } else {
                        args = vec![msg.args.clone()];
                    }
                }
                // Parse env from JSON string
                let mut env = std::collections::HashMap::new();
                if !msg.env.is_empty()
                    && let Ok(parsed) = serde_json::from_str(&msg.env)
                {
                    env = parsed;
                }
                // Wrap through login shell
                let (cmd, final_args) = wrap_login_shell(&msg.cmd, args);
                let sid = msg.session_id.clone();

                // Per-request receipt (Class A — encrypted with the session
                // key; encode_msg_with_encryption refuses plaintext). A
                // browser without a matching pending nonce ignores this.
                let send_ack = |nonce: &[u8], spawned: bool| {
                    let _ = ws_tx.try_send(TerminalMessage {
                        msg_type: "create_ack".into(),
                        session_id: sid.clone(),
                        data: STANDARD.encode(nonce),
                        status: if spawned { "spawned" } else { "exists" }.into(),
                        ..Default::default()
                    });
                };

                // The generation id is drawn BEFORE registration so the
                // registry entry carries it atomically — no observable
                // unbound window a stale status could slip through.
                let create_attempt = next_create_attempt();
                match create_registry.on_create_with_attempt(&sid, &create_nonce, create_attempt) {
                    CreateDecision::Exists(instance_nonce) => {
                        if create_registry.is_reconciled() {
                            tracing::info!(
                                "create for live session {} — not forwarded (no replace, #211)",
                                sid
                            );
                        } else {
                            tracing::warn!(
                                "create for session {} before holder reconcile — failing closed (#211)",
                                sid
                            );
                        }
                        send_ack(&instance_nonce, false);
                    }
                    CreateDecision::Fresh(nonce) => {
                        // Holder-authoritative liveness backstop (round-2
                        // P1-A) + verdict-bound receipt (round-1 P1-3), both
                        // in forward_fresh_create. Spawned: the UDS round trip
                        // must not stall the ws read loop.
                        let task_gate = create_gate.clone();
                        let task_holder = h_tx.clone();
                        let task_ws = ws_tx.clone();
                        let task_sock = sock_path_str.clone();
                        let create_msg = omtc_lib::holder::HolderMessage {
                            msg_type: "create".into(),
                            session_id: sid.clone(),
                            cmd,
                            args: final_args,
                            cwd: msg.cwd,
                            env,
                            cols: msg.cols,
                            rows: msg.rows,
                            // TYPE_CREATE carries the server-side display name
                            // in the header; record it so `omtc ls` shows the
                            // same label the browser used at creation time.
                            name: msg.name,
                            attempt: create_attempt,
                            ..Default::default()
                        };
                        tokio::spawn(forward_fresh_create(
                            task_gate,
                            sid,
                            nonce,
                            create_attempt,
                            create_msg,
                            task_holder,
                            task_ws,
                            move || {
                                let sock = task_sock.clone();
                                async move {
                                    crate::runtime::list_holder_sessions(&sock, false).await.map(
                                        |(sessions, _)| {
                                            sessions.into_iter().map(|s| s.id).collect()
                                        },
                                    )
                                }
                            },
                        ));
                    }
                }
            }
            "input" => {
                // xterm reports focus changes (ESC[I / ESC[O) to TUIs that
                // enabled DECSET 1004 (claude, vim, ...). Every session
                // switch emits one, and a focus-aware TUI redraws in
                // response — viewer-caused output, same class as the
                // SIGWINCH redraw after a resize. Without the echo window
                // the redraw marks the session active <1s after switching
                // back to it, and the 15s idle fabricates a completed-work
                // marker on every visit (the doing/done loop).
                if msg.data.contains("\x1b[I") || msg.data.contains("\x1b[O") {
                    activity_tracker.lock().unwrap().arm_echo_window(
                        &msg.session_id,
                        Instant::now(),
                        "focus-report-input",
                    );
                }
                let _ = h_tx.try_send(omtc_lib::holder::HolderMessage {
                    msg_type: "input".into(),
                    session_id: msg.session_id,
                    data: msg.data,
                    ..Default::default()
                });
            }
            "resize" => {
                // The SIGWINCH redraw the PTY produces after this resize is
                // caused by the viewer, not by the session working.
                activity_tracker.lock().unwrap().arm_echo_window(
                    &msg.session_id,
                    Instant::now(),
                    "browser-resize",
                );
                let _ = h_tx.try_send(omtc_lib::holder::HolderMessage {
                    msg_type: "resize".into(),
                    session_id: msg.session_id,
                    cols: msg.cols,
                    rows: msg.rows,
                    ..Default::default()
                });
            }
            "kill" => {
                // Last-page purge marker (feature train 2026-10): omts marks a
                // user DELETE with header.status="purge_last_page" — the holder
                // latches the purge BEFORE signaling so the final capture can
                // never resurrect the file (design F10).
                let purge_last_page = msg.status == "purge_last_page";
                let _ = h_tx.try_send(omtc_lib::holder::HolderMessage {
                    msg_type: "kill".into(),
                    session_id: msg.session_id.clone(),
                    purge_last_page,
                    ..Default::default()
                });
                // Also drop the session's E2E state now (idempotent with the
                // exited-status cleanup). This stops the heartbeat task even
                // when the holder no longer has the PTY — the zombie case the
                // server's unknown-session heartbeat kill targets, where no
                // exited status would ever arrive.
                if !msg.session_id.is_empty() {
                    dispatch_cleaner.cleanup_session_state(&msg.session_id);
                }
            }
            "refresh" => {
                // A refresh can trigger the holder's blank-snapshot resize
                // heal, whose probe SIGWINCH redraw is also viewer-caused.
                activity_tracker.lock().unwrap().arm_echo_window(
                    &msg.session_id,
                    Instant::now(),
                    "browser-refresh",
                );
                // gitea#8 M3 first-request negotiation: a refresh whose
                // body carried SnapshotRequestV2 arrives here with the
                // request as base64 in msg.data — forward it (plus the
                // device source_id) so the holder answers with a V2
                // transaction. Viewer identity binding happens before this
                // hop (the authenticated session); the holder trusts its
                // UDS peer.
                // gitea#8 F09: a present SnapshotRequestV2 is only trusted
                // when its self-declared viewer_id matches an AUTH-recorded
                // fingerprint for this sid. A mismatched declaration is
                // stripped — the refresh still goes out legacy (the
                // connection itself is authenticated; only the V2 identity
                // claim was bogus), and the holder answers legacy so the
                // spoofed request never reaches the V2 admission path.
                let snapshot_v2_req = if msg.data.is_empty() {
                    None
                } else {
                    match omtc_lib::e2e_crypto::validate_snapshot_v2_viewer(
                        &v2_viewer_gate,
                        &msg.session_id,
                        &msg.data,
                    ) {
                        Ok(()) => Some(msg.data.clone()),
                        Err(reason) => {
                            tracing::warn!(
                                "snapshot_v2 request stripped for session {}: {}",
                                msg.session_id,
                                reason
                            );
                            None
                        }
                    }
                };
                let source_id = if snapshot_v2_req.is_some() {
                    v2_source_id_b64(&identity_pubkey_raw)
                } else {
                    String::new()
                };
                let is_v2 = snapshot_v2_req.is_some();
                if let Err(tokio::sync::mpsc::error::TrySendError::Full(m)
                | tokio::sync::mpsc::error::TrySendError::Closed(m)) =
                    h_tx.try_send(omtc_lib::holder::HolderMessage {
                        msg_type: "snapshot".into(),
                        session_id: msg.session_id,
                        max_bytes: msg.max_bytes,
                        snapshot_v2_req,
                        source_id,
                        ..Default::default()
                    })
                {
                    // 2026-11-06 repro: a request that never reaches the
                    // holder fails only at the viewer's deadline. The
                    // failed message is recovered from the error so the
                    // happy path pays no sid clone.
                    tracing::warn!(
                        "holder request drop: snapshot{} (sid={})",
                        if is_v2 { "-v2" } else { "" },
                        m.session_id
                    );
                }
            }
            "takeover_complete" => {
                // Server confirms old client disconnected — safe to forward output now.
                if !dispatch_ws_ready.load(Ordering::Acquire) {
                    dispatch_ws_ready.store(true, Ordering::Release);
                    tracing::info!("ws_ready: forwarding enabled after takeover_complete");
                }
                let pending_sessions = {
                    let mut pending = pending_activity_replay.lock().unwrap();
                    std::mem::take(&mut *pending)
                };
                if !pending_sessions.is_empty() {
                    let sender = ws_tx.clone();
                    tokio::spawn(async move {
                        let markers = activity_markers_for_sessions(
                            &activity_tracker,
                            &pending_sessions,
                            Instant::now(),
                        );
                        for marker in markers {
                            if let Err(e) = sender.send(marker).await {
                                tracing::debug!(
                                    error = %e,
                                    "activity takeover replay marker dropped"
                                );
                                break;
                            }
                        }
                    });
                }
                // Handshake succeeded: stop any pinned non-evicted previous
                // transport (e.g. direct/network/relay mode switch) BEFORE
                // signaling READY to the takeover supervisor.
                let prev_to_stop = prev_transport_for_msg
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take());
                let ready_writer = status_for_msg
                    .lock()
                    .ok()
                    .and_then(|mut guard| guard.take());
                if prev_to_stop.is_some() || prev_had_direct || ready_writer.is_some() {
                    #[cfg(target_os = "macos")]
                    let cancel = dispatch_cancel.clone();
                    #[cfg(target_os = "macos")]
                    let replacing = prev_to_stop.is_some();
                    tokio::spawn(async move {
                        if let Some(prev) = prev_to_stop
                            && let Err(e) = stop_previous_transport(prev).await
                        {
                            tracing::warn!(%e, "previous transport did not exit cleanly after legacy takeover");
                            if let Some(w) = ready_writer {
                                let _ = w.fail(&e);
                            }
                            #[cfg(target_os = "macos")]
                            cancel.cancel();
                            return;
                        }
                        #[cfg(target_os = "macos")]
                        if replacing {
                            if crate::runtime::read_pid_file(&crate::runtime::pid_file_path())
                                != Some(std::process::id())
                            {
                                if let Some(w) = ready_writer {
                                    let _ = w.fail("new transport lost its registration");
                                }
                                cancel.cancel();
                                return;
                            }
                            write_runtime_version_file();
                        }
                        if prev_had_direct {
                            let _ = std::fs::remove_file(crate::runtime::direct_listen_file_path());
                        }
                        if let Some(w) = ready_writer {
                            let _ = w.ready();
                        }
                    });
                }
            }
            "handoff" => {
                tracing::info!("received handoff, exiting for takeover");
            }
            "file_resolve_terminal_path"
                if !msg.req_id.is_empty() && !msg.session_id.is_empty() =>
            {
                let _ = h_tx.try_send(holder::HolderMessage {
                    msg_type: "resolve_terminal_path".into(),
                    session_id: msg.session_id,
                    req_id: msg.req_id,
                    cwd: msg.cwd,
                    ..Default::default()
                });
            }
            "list_sessions" if ws::is_device_control_sid(&msg.session_id) => {
                if !is_viewer { return; }
                // Per-device multiplexed viewer detach: release one terminal
                // session's E2E key on this viewer link without closing the
                // shared device WebSocket.
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&msg.data)
                    && parsed.get("op").and_then(|v| v.as_str()) == Some("detach")
                {
                    if let Some(detach_id) = parsed
                        .get("id")
                        .and_then(|v| v.as_str())
                        .filter(|id| !id.is_empty() && !ws::is_device_control_sid(id))
                    {
                        dispatch_cleaner.cleanup_session_state(detach_id);
                    }
                    let (device_name, explicit) = crate::device_catalog::read_device_name();
                    let reply = TerminalMessage {
                        msg_type: "list_sessions_reply".into(),
                        session_id: msg.session_id,
                        req_id: msg.req_id,
                        data: serde_json::json!({
                            "sessions": [],
                            "device_name": device_name,
                            "device_name_explicit": explicit,
                            "detached": true
                        })
                        .to_string(),
                        ..Default::default()
                    };
                    if let Err(error) = ws_tx.try_send(reply) {
                        tracing::debug!(%error, "could not send catalog detach response");
                    }
                    return;
                }
                // The holder may still be the previous executable. Always
                // run the upgrade from the installed transport.
                if let Ok(request) = serde_json::from_str::<serde_json::Value>(&msg.data) {
                    match request["op"].as_str() {
                        Some("upgrade_omtc" | "upgrade_omtc_status" | "restart_omtc") => {
                            tokio::spawn(async move {
                                let response = async {
                                    tokio::task::spawn_blocking(move || {
                                        crate::device_catalog::remote_upgrade::maintenance_request(&request)
                                    }).await.map_err(|e| e.to_string())?
                                }.await.unwrap_or_else(|error| serde_json::json!({"error": error}));
                                let _ = ws_tx.send(TerminalMessage {
                                    msg_type: "list_sessions_reply".into(),
                                    session_id: msg.session_id,
                                    req_id: msg.req_id,
                                    data: response.to_string(),
                                    ..Default::default()
                                }).await;
                            });
                            return;
                        }
                        Some("exec_start") => {
                            crate::device_exec::handle_exec_start(
                                exec_registry.clone(),
                                dispatch_exec_sock.clone(),
                                ws_tx,
                                msg.session_id,
                                msg.req_id,
                                request,
                                dispatch_exec_cancel.clone(),
                            );
                            return;
                        }
                        Some("exec_cancel") => {
                            crate::device_exec::handle_exec_cancel(
                                &exec_registry,
                                ws_tx,
                                msg.session_id,
                                msg.req_id,
                                &request,
                            );
                            return;
                        }
                        _ => {}
                    }
                }
                if let Err(e) = h_tx.try_send(holder::HolderMessage {
                    msg_type: "session_catalog".into(),
                    session_id: msg.session_id.clone(),
                    req_id: msg.req_id.clone(),
                    data: msg.data,
                    ..Default::default()
                }) {
                    tracing::warn!(%e, "holder catalog queue unavailable");
                    let _ = ws_tx.try_send(TerminalMessage {
                        msg_type: "list_sessions_reply".into(), session_id: msg.session_id,
                        req_id: msg.req_id, data: r#"{"error":"busy"}"#.into(), ..Default::default()
                    });
                }
            }
            "file_list" | "file_list_drives" | "file_probe" | "file_read" | "file_read_range"
            | "file_write"
            | "file_mkdir" | "file_delete" | "file_rename" | "file_move" | "file_copy"
            | "file_paste_dir" => {
                file_operations.enqueue(&ws_tx, msg)
            }
            // Browser→browser CWD sync. It rides the viewer's E2E seq
            // stream, so the relay forwards it here to keep omtc's
            // contiguous receive gate whole (a swallowed seq parks every
            // later frame for 120s); the device itself has nothing to do.
            "files_cwd" => {}
            other => tracing::warn!("ws: unknown message type: {}", other),
        }
    };

    if let Some(ViewerLink { socket, .. }) = viewer {
        let result = match socket {
            ViewerSocket::WebSocket(socket) => client.run_viewer(*socket, rx, &cancel, on_ws_message).await,
            ViewerSocket::Tunnel(socket) => client.run_viewer(*socket, rx, &cancel, on_ws_message).await,
        };
        if let Err(error) = result && !cancel.is_cancelled() {
            tracing::debug!(%error, "viewer disconnected");
        }
        cancel.cancel();
        return;
    }

    tracing::info!("connected to server, waiting for terminal sessions...");

    // Run the WebSocket client (blocks until cancel or clean exit)
    // claim_on_connect is called on every WS (re)connect to rebuild server-side session routes
    let handshake_secs: u64 = std::env::var("OMT_TAKEOVER_HANDSHAKE_DEADLINE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let handshake_deadline = std::time::Duration::from_secs(handshake_secs);
    let status_for_deadline = status.clone();
    let cancel_for_deadline = cancel.clone();
    let deadline_active = takeover;

    let run_fut = client.run(rx, cancel.clone(), on_ws_message, claim_on_connect);
    tokio::pin!(run_fut);
    // #28: after the run future settles, an inactive park outranks any
    // crash-reporting — the agent stopped on purpose (stop marker +
    // supervisor INACTIVE below), it did not fail.
    let inactive_code: Option<&'static str>;
    if deadline_active {
        tokio::select! {
            res = &mut run_fut => {
                inactive_code = client.take_inactive_exit();
                if let Err(e) = res
                    && !cancel.is_cancelled()
                    && inactive_code.is_none() {
                        tracing::error!("Terminal client error: {}", e);
                        record_terminal_crash(crash_context, &format!("terminal client error: {e}"), None);
                        if let Ok(mut guard) = status_for_deadline.lock()
                            && let Some(w) = guard.take()
                        {
                            let _ = w.fail(&e.to_string());
                        }
                    }
            }
            _ = tokio::time::sleep(handshake_deadline) => {
                // If READY was never emitted (writer still present), report deadline.
                let ready_emitted = status_for_deadline.lock().map(|g| g.is_none()).unwrap_or(true);
                // #28: an explicit denial parks the transport (cooldown
                // ladder) — the handshake deadline firing during that
                // window is a PARK, not a crash.
                let parked = client.in_inactive_episode();
                if !ready_emitted {
                    cancel_for_deadline.cancel();
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        &mut run_fut,
                    ).await;
                    inactive_code = client
                        .take_inactive_exit()
                        .or_else(|| client.park_inactive_now());
                    if inactive_code.is_none() && !parked {
                        record_terminal_crash(crash_context, "takeover handshake deadline", None);
                        if let Ok(mut guard) = status_for_deadline.lock()
                            && let Some(w) = guard.take()
                        {
                            let _ = w.fail("handshake deadline");
                        }
                    }
                } else {
                    // Handshake completed normally; await the run loop to its
                    // natural steady-state end.
                    if let Err(e) = run_fut.await
                        && !cancel.is_cancelled() {
                            tracing::error!("Terminal client error: {}", e);
                        }
                    inactive_code = client.take_inactive_exit();
                }
            }
        }
    } else {
        // #28: classify first — an inactive park is a clean stop, and
        // must never reach the crash reporter. The exit code only exists
        // AFTER the run future settles (the cooldown exit is set inside
        // run), so take it once the await returns.
        let res = run_fut.await;
        inactive_code = client.take_inactive_exit();
        if let Err(e) = res
            && !cancel.is_cancelled()
            && inactive_code.is_none()
        {
            tracing::error!("Terminal client error: {}", e);
            record_terminal_crash(crash_context, &format!("terminal client error: {e}"), None);
        }
    }

    // #28: park handling — write the stop marker (idempotent across the
    // cooldown-exit and takeover-deadline paths), report INACTIVE to the
    // takeover supervisor, and let the process exit 0 through the normal
    // cleanup below.
    if let Some(code) = inactive_code {
        if let Err(e) = ws::TerminalClient::write_inactive_exit_marker(code) {
            tracing::error!("failed to write inactive-exit marker: {e}");
        }
        if let Ok(mut guard) = status.lock()
            && let Some(w) = guard.take()
        {
            let _ = w.inactive();
        }
        println!(
            "This agent stopped: the server repeatedly denied it as inactive ({}). \
             After the account is reactivated (sign in again), run `omtc resume` here. \
             Locally running sessions were NOT touched.",
            code
        );
    }
    // Cancel all spawned tasks (holder relay, signal handler) so the process
    // exits cleanly.  Without this, the holder relay keeps its UDS connection
    // alive until the tokio runtime drops, which can race with the new
    // transport during takeover.
    cancel.cancel();

}

// #211: the TYPE_CREATE_ACK TerminalMessage (data = base64 instance nonce,
// status "spawned" | "exists"). Class A — encode_msg_with_encryption
// encrypts it with the session key and refuses plaintext.
fn create_ack_message(session_id: &str, nonce: &[u8], spawned: bool) -> TerminalMessage {
    TerminalMessage {
        msg_type: "create_ack".into(),
        session_id: session_id.to_string(),
        data: STANDARD.encode(nonce),
        status: if spawned { "spawned" } else { "exists" }.into(),
        ..Default::default()
    }
}

/// A fresh create forwarded to the holder, awaiting its verdict.
#[derive(Clone)]
struct PendingCreateReceipt {
    nonce: Vec<u8>,
    attempt: u64,
    ws_tx: tokio::sync::mpsc::Sender<TerminalMessage>,
    inserted_at: std::time::Instant,
}

/// Monotonic generator for create attempt ids (receipt generation binding):
/// each fresh create stamps its HolderMessage, its pending receipt, and its
/// registry entry with the same id, and the holder echoes it on the
/// answering status — a LATE verdict for an older attempt can then never
/// commit a newer request's nonce. The stream is seeded per process with
/// wall-clock nanos mixed with the pid (then forced nonzero), so two omtc
/// process generations — whose holder can outlive a takeover restart — draw
/// effectively disjoint id streams; no pid-reuse or counter-wrap collision
/// window remains in practice.
fn next_create_attempt() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let seed = *SEED.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        (nanos ^ ((std::process::id() as u64).rotate_left(32))) | (1 << 63)
    });
    // Distinct counters keep in-process uniqueness; the seeded high bits
    // keep streams disjoint across processes. Never zero (bit 63 set).
    seed.wrapping_add(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Crypto-state cleanup delay after a session turns dead (create refusal,
/// PTY exit/error): the frames still ahead of the cleanup in the write
/// pump's queue (failure ack, final output) must be encrypted by the pump
/// BEFORE the key disappears — the pump drains in milliseconds, this is
/// generous. Two cleanups for the same sid (e.g. terminate + the status
/// arm) are idempotent.
const SESSION_CLEANUP_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

fn schedule_delayed_session_cleanup(cleaner: &omtc_lib::ws::SessionStateCleaner, sid: &str) {
    // Capture the generation fingerprint BEFORE sleeping: if the sid is
    // re-created within the delay, its new key/token differ and this stale
    // task must NOT remove the new generation's state.
    let fingerprint = cleaner.session_state_fingerprint(sid);
    let cleaner = cleaner.clone();
    let sid = sid.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(SESSION_CLEANUP_DELAY).await;
        cleaner.cleanup_session_state_if_unchanged(&sid, &fingerprint);
    });
}

/// The create-receipt book: every fresh create this client forwarded to the
/// holder is tracked here until the holder's ACTUAL verdict arrives.
///
/// - The success receipt (and the #211 `mark_committed` that makes the nonce
///   echoable) is bound to the holder's first status for the sid — enqueueing
///   into the UDS channel is NOT "spawned" (the holder can refuse: cap,
///   spawn failure), and until commit the registry answers duplicates with
///   `Exists(empty)`, so a refused create never leaks its proof (#211 rev).
/// - Receipts are enqueued as PLAIN TerminalMessages: the write pump assigns
///   their wire sequence numbers in send order (an eagerly-encrypted frame
///   would grab a seq out of order and be discarded by the browser as a
///   replay) and fan out to active P2P viewers like every other message.
///   Because the key is needed at pump time, the crypto-state cleanup after
///   a refusal is DELAYED past the pump's drain window.
/// - A sid whose attempt failed (refused, timed out, dropped) enters a
///   short tombstone window: a still-in-flight older create for the same
///   sid must never have its holder verdict attached to a NEWER request, so
///   retries wait the window out instead of inheriting the stale verdict.
struct CreateReceiptBook {
    registry: Arc<CreateRegistry>,
    cleaner: omtc_lib::ws::SessionStateCleaner,
    pending: std::sync::Mutex<std::collections::HashMap<String, PendingCreateReceipt>>,
    refused_until: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl PendingCreateReceipt {
    /// Attempt-generation binding: a holder verdict carrying a different
    /// non-zero attempt id answers an OLDER create, never this receipt.
    fn matches_attempt(&self, attempt: u64) -> bool {
        attempt == 0 || self.attempt == 0 || attempt == self.attempt
    }
}

impl CreateReceiptBook {
    /// Table bound: the device must not accumulate unbounded await-state
    /// under a create flood. Far above any legitimate concurrency.
    const MAX_PENDING: usize = 32;
    /// How long a forwarded create may wait for its verdict before the
    /// receipt fails closed (either leg's queue can silently drop).
    const VERDICT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    /// Tombstone window after a failed/refused attempt: damps same-sid
    /// retry churn and narrows the stale-verdict window. It is NOT the
    /// correctness mechanism — verdict generation binding (attempt ids) is:
    /// a retried sid's receipt only commits on a verdict echoing ITS OWN
    /// attempt, whatever the tombstone is doing. Entries are best-effort
    /// (bounded table, earliest-deadline eviction).
    const REFUSED_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(15);
    /// Bound on the tombstone table: refusals of DISTINCT sids must not
    /// grow device memory with the request count. Pruned on every
    /// tombstone; beyond this, the soonest-expiring entries are evicted
    /// first (they are the least protective anyway).
    const TOMBSTONE_CAP: usize = 1024;

    fn new(registry: Arc<CreateRegistry>, cleaner: omtc_lib::ws::SessionStateCleaner) -> Self {
        Self {
            registry,
            cleaner,
            pending: std::sync::Mutex::new(std::collections::HashMap::new()),
            refused_until: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Fail every verdict-timed-out receipt. Driven by the dedicated sweep
    /// ticker AND by insert traffic — the timeout must stay effective even
    /// when no new creates arrive. Staleness is re-checked under the same
    /// lock that removes, so a verdict resolving a receipt in between can
    /// never let the sweep remove a NEWER receipt registered since.
    fn sweep_expired(&self) {
        let stale: Vec<(String, PendingCreateReceipt)> = {
            let mut pending = self.pending.lock().unwrap();
            let sids: Vec<String> = pending
                .iter()
                .filter(|(_, r)| r.inserted_at.elapsed() >= Self::VERDICT_TIMEOUT)
                .map(|(s, _)| s.clone())
                .collect();
            sids.into_iter()
                .filter_map(|s| pending.remove(&s).map(|r| (s, r)))
                .collect()
        };
        for (sid, receipt) in stale {
            self.settle(&sid, receipt, false, "verdict timed out");
        }
    }

    /// Register a receipt BEFORE the create is forwarded (the holder's
    /// "running" status can round-trip through the forward task while this
    /// task is still between send and insert). Returns false when the sid is
    /// in its refused cooldown, already awaited, or the table is full — the
    /// caller must refuse closed.
    fn insert(
        &self,
        sid: &str,
        nonce: Vec<u8>,
        attempt: u64,
        ws_tx: tokio::sync::mpsc::Sender<TerminalMessage>,
    ) -> bool {
        {
            let pending = self.pending.lock().unwrap();
            if pending.contains_key(sid) {
                return false;
            }
        }
        self.sweep_expired();
        {
            let mut refused = self.refused_until.lock().unwrap();
            refused.retain(|_, until| *until > std::time::Instant::now());
            if refused.contains_key(sid) {
                return false;
            }
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.len() >= Self::MAX_PENDING {
            return false;
        }
        pending.insert(
            sid.to_string(),
            PendingCreateReceipt {
                nonce,
                attempt,
                ws_tx,
                inserted_at: std::time::Instant::now(),
            },
        );
        true
    }

    /// Resolve one receipt with the holder's verdict. On success the #211
    /// proof becomes echoable exactly when the browser is told "spawned";
    /// on failure the attempt gets the full terminal refusal (fail-closed
    /// ack, terminal status, delayed crypto cleanup, cooldown tombstone).
    fn resolve(&self, sid: &str, spawned: bool, why: &str) {
        let receipt = self.pending.lock().unwrap().remove(sid);
        let Some(receipt) = receipt else {
            return;
        };
        self.settle(sid, receipt, spawned, why);
    }

    /// Attempt-aware resolution for holder status verdicts: a status
    /// answering a DIFFERENT (older) attempt must not commit this receipt's
    /// nonce — leave the receipt pending for its own verdict or the timeout
    /// sweep. attempt==0 on either side means legacy (pre-binding holder or
    /// bookkeeping path) and resolves unconditionally, as before. Check and
    /// removal share ONE critical section so the verdict cannot slip onto a
    /// receipt registered between the two.
    fn resolve_with_attempt(&self, sid: &str, attempt: u64, spawned: bool, why: &str) {
        let receipt = {
            let mut pending = self.pending.lock().unwrap();
            match pending.get(sid) {
                Some(r) if !r.matches_attempt(attempt) => {
                    tracing::debug!(
                        "create receipt for session {} ignoring verdict from attempt {} (awaiting {})",
                        sid,
                        attempt,
                        r.attempt
                    );
                    None
                }
                _ => pending.remove(sid),
            }
        };
        let Some(receipt) = receipt else {
            return;
        };
        self.settle(sid, receipt, spawned, why);
    }

    /// Commit or fail-closed a REMOVED receipt (never called with a receipt
    /// still in the table).
    fn settle(&self, sid: &str, receipt: PendingCreateReceipt, spawned: bool, why: &str) {
        if spawned {
            self.registry
                .mark_committed(sid, &receipt.nonce, receipt.attempt);
            let ack = create_ack_message(sid, &receipt.nonce, true);
            // Plain enqueue: the write pump assigns the wire seq in send
            // order and fans out to P2P viewers — never eagerly encrypt here.
            let _ = receipt.ws_tx.try_send(ack);
        } else {
            self.terminate(sid, receipt, why);
        }
    }

    /// Holder disconnect: no verdict is ever coming for outstanding receipts.
    fn fail_all(&self) {
        let outstanding: Vec<String> = self.pending.lock().unwrap().keys().cloned().collect();
        for sid in outstanding {
            self.resolve(&sid, false, "holder disconnected");
        }
    }

    /// Full terminal refusal for a sid that never reached the holder (gate-1
    /// refusal, book full/cooldown): same semantics as a failed verdict
    /// (see `terminate`) — reopen the #211 gate, fail-closed ack, terminal
    /// status, cooldown tombstone, delayed crypto-state cleanup. Runs
    /// synchronously within the refused create's own forwarding, so the
    /// registry entry is still that create's generation.
    fn reject_sid(
        &self,
        sid: &str,
        attempt: u64,
        ws_tx: &tokio::sync::mpsc::Sender<TerminalMessage>,
        why: &str,
    ) {
        tracing::warn!("create for session {} refused: {}", sid, why);
        self.registry.deregister_if_current(sid, attempt);
        self.fail_closed_tail(sid, ws_tx);
    }

    /// The attempt a PENDING receipt awaits, if any — lets the status arm
    /// tell a stale instance's lifecycle status from the awaited one's.
    fn pending_attempt(&self, sid: &str) -> Option<u64> {
        self.pending.lock().unwrap().get(sid).map(|r| r.attempt)
    }

    /// Outstanding receipt count (diagnostics/tests).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.lock().unwrap().len()
    }

    /// Shared terminal path for a FAILED attempt: roll back the #211
    /// registration, cooldown tombstone, fail-closed ack, terminal status,
    /// delayed crypto cleanup.
    ///
    /// Generation-bound: the rollback only fires while the registry entry
    /// still belongs to THIS attempt. If a newer create has taken the sid
    /// over, its registration/commit survives untouched and the stale
    /// notifications are suppressed — a late failure must not unregister or
    /// frighten the newer generation's browser.
    fn terminate(&self, sid: &str, receipt: PendingCreateReceipt, why: &str) {
        tracing::warn!("create for session {} failed closed: {}", sid, why);
        if !self.registry.deregister_if_current(sid, receipt.attempt) {
            // A newer generation owns the sid — it re-authed to obtain its
            // key, so nothing of THIS generation remains in the crypto
            // stores. Capturing a fingerprint NOW would snapshot the NEW
            // generation's state and delete it; do nothing instead.
            tracing::debug!(
                "create failure for session {} ignored: a newer generation owns the sid",
                sid
            );
            return;
        }
        self.fail_closed_tail(sid, &receipt.ws_tx);
    }

    /// Tombstone + fail-closed ack + terminal status + delayed crypto
    /// cleanup — the tail every failure path shares once the registry
    /// rollback is settled.
    fn fail_closed_tail(&self, sid: &str, ws_tx: &tokio::sync::mpsc::Sender<TerminalMessage>) {
        self.tombstone(sid);
        let _ = ws_tx.try_send(create_ack_message(sid, &[], false));
        let _ = ws_tx.try_send(TerminalMessage {
            msg_type: "status".into(),
            session_id: sid.to_string(),
            status: "error".into(),
            exit_code: -1,
            ..Default::default()
        });
        self.schedule_cleanup(sid);
    }

    fn tombstone(&self, sid: &str) {
        let mut refused = self.refused_until.lock().unwrap();
        // Prune on every tombstone: refusals of distinct sids (a create
        // flood against a full cap) must not grow the table with the total
        // request count.
        let now = std::time::Instant::now();
        refused.retain(|_, until| *until > now);
        if refused.len() >= Self::TOMBSTONE_CAP {
            // Evict the soonest-expiring entries first — they are the least
            // protective and their cooldown is nearly over anyway.
            let mut victims: Vec<(String, std::time::Instant)> =
                refused.iter().map(|(s, t)| (s.clone(), *t)).collect();
            victims.sort_by_key(|(_, t)| *t);
            let excess = refused.len() + 1 - Self::TOMBSTONE_CAP;
            for (s, _) in victims.into_iter().take(excess) {
                refused.remove(&s);
            }
        }
        refused.insert(
            sid.to_string(),
            std::time::Instant::now() + Self::REFUSED_COOLDOWN,
        );
    }

    /// Cleanup must wait for the write pump to encrypt the queued ack/status
    /// with the still-present key (see the module-level sequencing notes).
    fn schedule_cleanup(&self, sid: &str) {
        schedule_delayed_session_cleanup(&self.cleaner, sid);
    }
}

/// Gate-1 bundle for fresh creates: the receipt book (with the #211
/// registry) and the device-side alive-session cap.
struct FreshCreateGate {
    book: Arc<CreateReceiptBook>,
    max_alive: u64,
    quota_lock: tokio::sync::Mutex<()>,
}

impl FreshCreateGate {
    /// Full terminal refusal via the book (see CreateReceiptBook::reject_sid).
    fn refuse_create(
        &self,
        sid: &str,
        attempt: u64,
        ws_tx: &tokio::sync::mpsc::Sender<TerminalMessage>,
        why: &str,
    ) {
        self.book.reject_sid(sid, attempt, ws_tx, why);
    }
}

// #211 (codex review round-2 P1-A): a FRESH verdict must never replace an
// instance the holder still runs — the registry can lose a registration only
// through the interleave races documented on CreateRegistry, so the holder
// itself gets the final say before a replacing create goes out. One local
// UDS round trip per fresh create (creates are rare); the receipt is bound
// to the holder's verdict through the gate's book, so the browser never sees
// a success ack for a create the device did not commit.
///
/// `lister` yields the holder's live session ids; injectable for tests.
/// `gate.max_alive` is the device-side alive-session cap (0 = unlimited);
/// the liveness list fetched for the #211 backstop doubles as its input.
#[allow(clippy::too_many_arguments)]
async fn forward_fresh_create<L, F>(
    gate: Arc<FreshCreateGate>,
    sid: String,
    nonce: Vec<u8>,
    attempt: u64,
    mut create_msg: holder::HolderMessage,
    holder_tx: tokio::sync::mpsc::Sender<holder::HolderMessage>,
    ws_tx: tokio::sync::mpsc::Sender<TerminalMessage>,
    lister: L,
) where
    L: FnOnce() -> F,
    F: std::future::Future<Output = Result<Vec<String>, String>>,
{
    let registry = gate.book.registry.clone();
    // The attempt id was drawn and atomically bound to the registry entry
    // at registration time (on_create_with_attempt); the create message
    // carries the same id, as does the pending receipt below — a late
    // verdict, a late rollback, or a stale lifecycle status can never cross
    // generations.
    create_msg.attempt = attempt;
    let _quota_guard = gate.quota_lock.lock().await;
    let live_ids = match lister().await {
        Ok(ids) => ids,
        Err(e) => {
            // Cannot tell "no such session" from "a survivor the list never
            // revealed" — this create fails closed and rolls back, but the
            // FAILURE SHAPE is the ack-only one (no status=error broadcast,
            // no crypto-state cleanup): a list failure is not evidence the
            // session is dead, and a live survivor must keep its key and
            // its healthy browser view. The gate itself stays as the
            // initial reconcile left it: the next create retries its own
            // liveness list (codex round-3 issue 3 — one transient list
            // failure must not brick all new creates).
            registry.deregister_if_current(&sid, attempt);
            tracing::warn!(
                "create liveness check for session {} failed — receipt fails closed (#211): {}",
                sid,
                e
            );
            let _ = ws_tx.try_send(create_ack_message(&sid, &[], false));
            return;
        }
    };
    if live_ids.iter().any(|id| id == &sid) {
        // The sid is LIVE with a proof we lost: replacing it is exactly
        // what #211 exists to prevent. Pin it proof-less (later creates
        // keep failing closed) and refuse this one. No crypto-state
        // cleanup and no cooldown tombstone — the live session owns both.
        registry.pin_unproved(&sid);
        tracing::warn!(
            "create for live session {} had a lost proof — not forwarded, receipt fails closed (#211)",
            sid
        );
        let _ = ws_tx.try_send(create_ack_message(&sid, &[], false));
        return;
    }
    // Device-side alive-session hard cap (gate 1; the holder's do_create is
    // the authoritative gate 2 — this early refusal just spares the device
    // the spawn and gives the browser a clean rejection). Full refusal
    // shape: failure ack, status=error frame (existing dead-session
    // overlay), cooldown tombstone, and delayed crypto-state cleanup —
    // this session will never exist.
    if gate.max_alive > 0 && live_ids.len() as u64 >= gate.max_alive {
        gate.refuse_create(
            &sid,
            attempt,
            &ws_tx,
            &format!(
                "{} alive session(s) >= cap {} (device-side limit)",
                live_ids.len(),
                gate.max_alive
            ),
        );
        return;
    }
    // Register the receipt BEFORE forwarding (see CreateReceiptBook::insert).
    // An insert failure (duplicate sid awaiting a verdict, or table full
    // under a create flood) refuses closed.
    if !gate
        .book
        .insert(&sid, nonce.clone(), attempt, ws_tx.clone())
    {
        gate.refuse_create(
            &sid,
            attempt,
            &ws_tx,
            "receipt book full or duplicate await",
        );
        return;
    }
    // Forward. mark_committed and the success receipt are deferred until the
    // holder's first status for this sid resolves the book entry — enqueue
    // alone must never read as "spawned", and an enqueue failure rolls the
    // registration and the receipt back so no allowance can outlive a create
    // the holder never saw.
    if holder_tx.send(create_msg).await.is_err() {
        gate.book.resolve(&sid, false, "holder forward failed");
    }
}

fn wrap_login_shell(cmd: &str, args: Vec<String>) -> (String, Vec<String>) {
    match cmd {
        // Unix shells: add -l for login shell
        "bash" | "sh" | "zsh" | "fish" => {
            let mut final_args = vec!["-l".to_string()];
            final_args.extend(args);
            (cmd.to_string(), final_args)
        }
        // Windows shells: pass through directly
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => {
            (cmd.to_string(), args)
        }
        _ => {
            let mut cmd_line = cmd.to_string();
            for a in &args {
                cmd_line.push(' ');
                cmd_line.push_str(a);
            }
            #[cfg(unix)]
            {
                (
                    "bash".to_string(),
                    vec!["-l".to_string(), "-c".to_string(), cmd_line],
                )
            }
            #[cfg(windows)]
            {
                ("cmd.exe".to_string(), vec!["/c".to_string(), cmd_line])
            }
        }
    }
}

#[cfg(test)]
mod reconcile_format_tests {
    #[test]
    fn reconcile_payload_uses_new_json_object_format() {
        let src = include_str!("cmd_terminal.rs");
        // The reconcile sender constructs a ReconcilePayload (JSON object), not
        // a bare Vec<String> of IDs. Look for the new format in the spawn block.
        let payload_built = src.contains("ReconcilePayload");
        assert!(
            payload_built,
            "cmd_terminal.rs must build a ReconcilePayload"
        );
        let live_field = src.contains("live:") || src.contains("live :");
        assert!(live_field, "ReconcilePayload must set live field");
        let recent_field = src.contains("recently_exited:");
        assert!(
            recent_field,
            "ReconcilePayload must set recently_exited field"
        );
    }
}

#[cfg(test)]
mod snapshot_forwarding_tests {
    #[test]
    fn holder_snapshot_payload_is_forwarded_without_reparse() {
        let snapshot = b"\x1b[3J\x1b[2J\x1b[HRepeated status:\r\nRepeated status:\r\n".to_vec();
        let reparsed = omtc_lib::pty::normalize_snapshot_bytes(&snapshot, 24, 80, 0);

        assert_ne!(
            reparsed, snapshot,
            "test fixture must catch accidental re-normalization"
        );
        assert_eq!(
            super::snapshot_payload_for_browser(snapshot.clone()),
            snapshot
        );
    }
}

#[cfg(test)]
mod holder_resize_forwarding_tests {
    use omtc_lib::holder::HolderMessage;

    #[test]
    fn holder_resize_confirmation_preserves_applied_geometry() {
        let forwarded = super::holder_resize_confirmation_for_browser(HolderMessage {
            msg_type: "resize".into(),
            session_id: "sid-resize".into(),
            cols: 153,
            rows: 46,
            ..Default::default()
        });

        assert_eq!(forwarded.msg_type, "resize");
        assert_eq!(forwarded.session_id, "sid-resize");
        assert_eq!(forwarded.cols, 153);
        assert_eq!(forwarded.rows, 46);
    }
}

#[cfg(test)]
mod create_dispatch_tests {
    //! #211: the FRESH create path — holder-authoritative liveness backstop
    //! plus commit-then-receipt (codex review rounds 1-2).

    use super::{CreateReceiptBook, FreshCreateGate, create_ack_message, forward_fresh_create};
    use omtc_lib::create_registry::{CreateDecision, CreateRegistry};
    use omtc_lib::holder::HolderMessage;
    use omtc_lib::ws::TerminalMessage;
    use std::sync::Arc;

    use base64::{Engine, engine::general_purpose::STANDARD};

    fn create_msg(sid: &str) -> HolderMessage {
        HolderMessage {
            msg_type: "create".into(),
            session_id: sid.to_string(),
            cmd: "/bin/bash".into(),
            ..Default::default()
        }
    }

    fn drain_ws(rx: &mut tokio::sync::mpsc::Receiver<TerminalMessage>) -> Vec<TerminalMessage> {
        let mut msgs = Vec::new();
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        msgs
    }

    fn test_gate(registry: &Arc<CreateRegistry>, max_alive: u64) -> Arc<FreshCreateGate> {
        // The TerminalClient supplies the session-state cleaner the book
        // delays crypto-state cleanup through; its Arc-cloned stores
        // outlive the client handle.
        let (client, _rx) = omtc_lib::ws::TerminalClient::new("http://127.0.0.1:1", "tok");
        Arc::new(FreshCreateGate {
            book: Arc::new(CreateReceiptBook::new(
                registry.clone(),
                client.session_state_cleaner(),
            )),
            max_alive,
            quota_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Returns the forwarded holder messages, the live WS receiver (receipt
    /// resolutions deliver through it), and the gate whose book drives
    /// verdicts in the test.
    async fn run_fresh(
        registry: &Arc<CreateRegistry>,
        sid: &str,
        live: Result<Vec<String>, String>,
    ) -> (
        Vec<HolderMessage>,
        tokio::sync::mpsc::Receiver<TerminalMessage>,
        Arc<FreshCreateGate>,
    ) {
        run_fresh_with_cap(registry, sid, live, 0).await
    }

    /// run_fresh with an explicit device-side cap parameter.
    async fn run_fresh_with_cap(
        registry: &Arc<CreateRegistry>,
        sid: &str,
        live: Result<Vec<String>, String>,
        max_alive: u64,
    ) -> (
        Vec<HolderMessage>,
        tokio::sync::mpsc::Receiver<TerminalMessage>,
        Arc<FreshCreateGate>,
    ) {
        let (holder_tx, mut holder_rx) = tokio::sync::mpsc::channel(8);
        let (ws_tx, ws_rx) = tokio::sync::mpsc::channel(8);
        let nonce = b"nonce-1".to_vec();
        registry.reconcile(std::iter::empty::<String>()); // operating state
        assert_eq!(
            registry.on_create_with_attempt(sid, &nonce, 77),
            CreateDecision::Fresh(nonce.clone())
        );
        let gate = test_gate(registry, max_alive);
        forward_fresh_create(
            gate.clone(),
            sid.to_string(),
            nonce,
            77,
            create_msg(sid),
            holder_tx,
            ws_tx,
            || {
                let live = live.clone();
                async move { live }
            },
        )
        .await;
        let mut holder_msgs = Vec::new();
        while let Ok(m) = holder_rx.try_recv() {
            holder_msgs.push(m);
        }
        (holder_msgs, ws_rx, gate)
    }

    #[tokio::test]
    async fn fresh_create_for_dead_sid_is_forwarded_and_acked_success() {
        let reg = Arc::new(CreateRegistry::new());
        let (holder_msgs, mut ws_rx, gate) = run_fresh(&reg, "s1", Ok(vec![])).await;
        assert_eq!(holder_msgs.len(), 1, "create must reach the holder");
        assert_eq!(holder_msgs[0].msg_type, "create");
        // The success receipt is NO LONGER sent at enqueue time: the create
        // awaits the holder's verdict.
        assert!(
            drain_ws(&mut ws_rx).is_empty(),
            "enqueue alone must not read as spawned"
        );
        // While Creating (not yet committed), a duplicate create for the sid
        // must NOT see the nonce — fail-closed empty proof.
        assert_eq!(
            reg.on_create("s1", b"other"),
            CreateDecision::Exists(Vec::new()),
            "the Creating state must not leak the nonce to duplicates"
        );
        // Holder reports the instance running → success receipt with the
        // creation nonce.
        gate.book.resolve("s1", true, "test");
        let ws_msgs = drain_ws(&mut ws_rx);
        assert_eq!(ws_msgs.len(), 1);
        assert_eq!(ws_msgs[0].msg_type, "create_ack");
        assert_eq!(ws_msgs[0].status, "spawned");
        assert_eq!(
            STANDARD.decode(&ws_msgs[0].data).unwrap(),
            b"nonce-1".to_vec(),
            "the success receipt carries the creation nonce"
        );
        assert_eq!(
            reg.registered_nonce("s1"),
            Some(b"nonce-1".to_vec()),
            "the committed instance keeps its proof"
        );
    }

    #[tokio::test]
    async fn holder_error_verdict_fails_the_receipt_closed() {
        // The holder refused the create (cap, spawn failure): the browser
        // must never see a success nonce — the receipt fails closed with
        // the full terminal shape (fail ack + status=error) and the #211
        // gate reopens.
        let reg = Arc::new(CreateRegistry::new());
        let (holder_msgs, mut ws_rx, gate) = run_fresh(&reg, "s1", Ok(vec![])).await;
        assert_eq!(holder_msgs.len(), 1);
        assert!(drain_ws(&mut ws_rx).is_empty());
        gate.book.resolve("s1", false, "test");
        let ws_msgs = drain_ws(&mut ws_rx);
        assert_eq!(ws_msgs.len(), 2, "failure ack + status error");
        assert_eq!(ws_msgs[0].msg_type, "create_ack");
        assert_eq!(ws_msgs[0].status, "exists");
        assert_eq!(
            STANDARD.decode(&ws_msgs[0].data).unwrap(),
            Vec::<u8>::new(),
            "refused create carries no nonce"
        );
        assert_eq!(ws_msgs[1].msg_type, "status");
        assert_eq!(ws_msgs[1].status, "error");
        assert_eq!(reg.registered_nonce("s1"), None, "gate reopens");
        assert_eq!(
            reg.on_create("s1", b"nonce-retry"),
            CreateDecision::Fresh(b"nonce-retry".to_vec())
        );
    }

    #[tokio::test]
    async fn holder_disconnect_fails_every_outstanding_receipt() {
        let reg = Arc::new(CreateRegistry::new());
        let (_holder_msgs, mut ws_rx, gate) = run_fresh(&reg, "s1", Ok(vec![])).await;
        assert!(drain_ws(&mut ws_rx).is_empty());
        gate.book.fail_all();
        let ws_msgs = drain_ws(&mut ws_rx);
        assert_eq!(ws_msgs.len(), 2, "failure ack + status error");
        assert_eq!(
            ws_msgs[0].status, "exists",
            "disconnect never reads as spawned"
        );
        assert_eq!(ws_msgs[1].msg_type, "status");
        assert_eq!(ws_msgs[1].status, "error");
        assert_eq!(reg.registered_nonce("s1"), None);
    }

    #[tokio::test]
    async fn receipt_book_is_bounded_and_deduplicated() {
        let reg = Arc::new(CreateRegistry::new());
        let gate = test_gate(&reg, 0);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(64);
        for i in 0..CreateReceiptBook::MAX_PENDING {
            assert!(
                gate.book
                    .insert(&format!("sid-{i}"), vec![i as u8], 1, ws_tx.clone()),
                "insert {} within capacity must succeed",
                i
            );
        }
        assert!(
            !gate.book.insert("overflow", vec![0], 1, ws_tx.clone()),
            "the table must refuse beyond MAX_PENDING"
        );
        assert!(
            !gate.book.insert("sid-0", vec![1], 1, ws_tx.clone()),
            "a duplicate await for the same sid must refuse"
        );
    }

    #[tokio::test]
    async fn receipt_book_sweeps_timed_out_verdicts() {
        let reg = Arc::new(CreateRegistry::new());
        let gate = test_gate(&reg, 0);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(64);
        // Register two receipts, then backdate one past the verdict timeout
        // (child-module access to the book's private pending map — the sweep
        // rides the next insert).
        assert!(
            gate.book
                .insert("stale", b"n-old".to_vec(), 1, ws_tx.clone())
        );
        assert!(
            gate.book
                .insert("fresh", b"n-new".to_vec(), 2, ws_tx.clone())
        );
        {
            let mut pending = gate.book.pending.lock().unwrap();
            pending.get_mut("stale").unwrap().inserted_at = std::time::Instant::now()
                - CreateReceiptBook::VERDICT_TIMEOUT
                - std::time::Duration::from_secs(1);
        }
        // The next insert sweeps the stale entry and must find room.
        assert!(gate.book.insert("sid-x", b"n-x".to_vec(), 3, ws_tx.clone()));
        assert_eq!(
            reg.registered_nonce("stale"),
            None,
            "timed-out receipt must have been rolled back"
        );
        assert_eq!(
            gate.book.len(),
            2,
            "stale swept, fresh + the new insert remain"
        );
    }

    #[tokio::test]
    async fn create_refused_at_alive_cap_never_reaches_holder() {
        // Device-side cap (gate 1): the liveness list already reports the
        // cap's worth of sessions — refuse with a failure ack PLUS a
        // status=error frame shaped like a holder spawn failure so the
        // browser renders its existing dead-session overlay.
        let reg = Arc::new(CreateRegistry::new());
        let (holder_msgs, mut ws_rx, _gate) =
            run_fresh_with_cap(&reg, "s1", Ok(vec!["a".to_string(), "b".to_string()]), 2).await;
        assert!(holder_msgs.is_empty(), "capped create must not spawn");
        let ws_msgs = drain_ws(&mut ws_rx);
        assert_eq!(ws_msgs.len(), 2, "failure ack + status error");
        assert_eq!(ws_msgs[0].msg_type, "create_ack");
        assert_eq!(ws_msgs[0].status, "exists");
        assert_eq!(ws_msgs[1].msg_type, "status");
        assert_eq!(ws_msgs[1].status, "error");
        assert_eq!(ws_msgs[1].exit_code, -1);
        assert_eq!(reg.registered_nonce("s1"), None, "gate reopens for retry");
    }

    #[tokio::test]
    async fn fresh_create_for_live_sid_is_never_forwarded_and_fails_closed() {
        // codex round-2 P1-A: a lost registry proof must never cause a
        // replacement — the holder's live list has the final say.
        let reg = Arc::new(CreateRegistry::new());
        let (holder_msgs, mut ws_rx, _pending) =
            run_fresh(&reg, "s1", Ok(vec!["s1".to_string()])).await;
        let ws_msgs = drain_ws(&mut ws_rx);
        assert!(holder_msgs.is_empty(), "live instance must not be replaced");
        assert_eq!(ws_msgs.len(), 1);
        assert_eq!(ws_msgs[0].msg_type, "create_ack");
        assert_eq!(ws_msgs[0].status, "exists");
        assert_eq!(
            STANDARD.decode(&ws_msgs[0].data).unwrap(),
            Vec::<u8>::new(),
            "lost-proof receipt carries no nonce"
        );
        assert_eq!(
            reg.on_create("s1", b"other"),
            CreateDecision::Exists(Vec::new()),
            "the live sid is pinned proof-less after the refusal"
        );
    }

    #[tokio::test]
    async fn liveness_list_failure_rolls_back_and_fails_closed() {
        // codex round-3 issue 3: a transient list failure fails THIS create
        // only — the gate is not closed globally, and the rolled-back sid
        // can be retried (each fresh create carries its own liveness list).
        // Round-4: the failure shape is ACK-ONLY — a list failure is not
        // evidence the session is dead, so no status=error broadcast and no
        // crypto-state cleanup that could wound a live survivor.
        let reg = Arc::new(CreateRegistry::new());
        let (holder_msgs, mut ws_rx, _pending) =
            run_fresh(&reg, "s1", Err("holder list unavailable".into())).await;
        let ws_msgs = drain_ws(&mut ws_rx);
        assert!(holder_msgs.is_empty());
        assert_eq!(
            ws_msgs.len(),
            1,
            "fail ack only — no terminal status, no cleanup for a maybe-live session"
        );
        assert_eq!(ws_msgs[0].msg_type, "create_ack");
        assert_eq!(ws_msgs[0].status, "exists");
        assert_eq!(reg.registered_nonce("s1"), None, "registration rolled back");
        // the next create for the sid retries (Fresh again, not bricked)
        assert_eq!(
            reg.on_create("s1", b"nonce-retry"),
            CreateDecision::Fresh(b"nonce-retry".to_vec())
        );
    }

    #[tokio::test]
    async fn refused_sid_tombstone_blocks_a_stale_verdict_donation() {
        // codex round-2 N3: after a FAILED attempt, a still-in-flight older
        // create for the same sid must never have its (late) holder verdict
        // attached to a NEWER request — the tombstone window bars the retry
        // from registering until any stale create is time-barred.
        let reg = Arc::new(CreateRegistry::new());
        let (_holder_msgs, _ws_rx, gate) = run_fresh(&reg, "s1", Ok(vec![])).await;
        gate.book.resolve("s1", false, "test");
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(8);
        assert!(
            !gate
                .book
                .insert("s1", b"n-retry".to_vec(), 9, ws_tx.clone()),
            "a refused sid must cool down before a retry can register"
        );
        // Backdate the tombstone past the cooldown (child-module access to
        // the private map, mirroring the verdict-timeout sweep test): the
        // retry window reopens and a fresh registration is accepted.
        gate.book.refused_until.lock().unwrap().insert(
            "s1".to_string(),
            std::time::Instant::now() - std::time::Duration::from_secs(1),
        );
        assert!(
            gate.book
                .insert("s1", b"n-retry".to_vec(), 9, ws_tx.clone()),
            "an expired tombstone must not bar the retry"
        );
    }

    #[tokio::test]
    async fn tombstone_table_stays_bounded_under_a_refusal_flood() {
        // codex round-3 P1: cap refusals of DISTINCT sids must not grow the
        // tombstone table with the total request count — a flood of capped
        // creates never reaches book.insert (where pruning used to live).
        let reg = Arc::new(CreateRegistry::new());
        let gate = test_gate(&reg, 0);
        for i in 0..(CreateReceiptBook::TOMBSTONE_CAP * 3) {
            gate.book.tombstone(&format!("flood-{i}"));
        }
        assert!(
            gate.book.refused_until.lock().unwrap().len() <= CreateReceiptBook::TOMBSTONE_CAP,
            "the tombstone table must stay within TOMBSTONE_CAP under a flood"
        );
    }

    #[tokio::test]
    async fn verdict_from_a_different_attempt_never_commits_the_nonce() {
        // codex round-2 N3 closure: the holder echoes the create's attempt id
        // on its verdict; a LATE verdict for an older attempt must not
        // commit a newer request's nonce.
        let reg = Arc::new(CreateRegistry::new());
        let gate = test_gate(&reg, 0);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(8);
        assert!(gate.book.insert("s1", b"n-new".to_vec(), 7, ws_tx.clone()));
        // Older attempt's late verdict: ignored, receipt stays pending.
        gate.book.resolve_with_attempt("s1", 3, true, "test");
        assert_eq!(gate.book.len(), 1, "mismatched verdict must not resolve");
        assert_eq!(reg.registered_nonce("s1"), None);
        // The matching verdict commits.
        gate.book.resolve_with_attempt("s1", 7, true, "test");
        assert_eq!(gate.book.len(), 0);
        assert_eq!(
            reg.registered_nonce("s1"),
            Some(b"n-new".to_vec()),
            "the matching attempt's verdict commits the nonce"
        );
    }

    #[tokio::test]
    async fn legacy_attemptless_verdicts_still_resolve() {
        // Version skew: an older holder does not echo attempt ids (0). The
        // receipt must still resolve, as before the binding existed.
        let reg = Arc::new(CreateRegistry::new());
        let gate = test_gate(&reg, 0);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(8);
        assert!(gate.book.insert("s1", b"n-1".to_vec(), 7, ws_tx.clone()));
        gate.book.resolve_with_attempt("s1", 0, true, "test");
        assert_eq!(gate.book.len(), 0, "attemptless verdict = legacy resolve");
        assert_eq!(reg.registered_nonce("s1"), Some(b"n-1".to_vec()));
    }

    #[tokio::test]
    async fn timeout_termination_never_crosses_generations() {
        // codex round-5: a LATE timeout rollback must not unregister,
        // notify, or tombstone a NEWER generation that has since taken the
        // sid over — only the registry rollback's generation check makes
        // the stale termination a no-op for the new owner.
        let reg = Arc::new(CreateRegistry::new());
        reg.reconcile(std::iter::empty::<String>());
        let gate = test_gate(&reg, 0);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::channel(8);
        // Generation A registers (attempt 100) and awaits its verdict...
        assert_eq!(
            reg.on_create_with_attempt("s1", b"n-a", 100),
            CreateDecision::Fresh(b"n-a".to_vec())
        );
        assert!(gate.book.insert("s1", b"n-a".to_vec(), 100, ws_tx.clone()));
        // ...its verdict never arrives, and generation B takes the sid over
        // and commits before A's receipt expires.
        reg.deregister("s1");
        assert_eq!(
            reg.on_create_with_attempt("s1", b"n-b", 200),
            CreateDecision::Fresh(b"n-b".to_vec())
        );
        reg.mark_committed("s1", b"n-b", 200);
        // A's receipt expires.
        {
            let mut pending = gate.book.pending.lock().unwrap();
            pending.get_mut("s1").unwrap().inserted_at = std::time::Instant::now()
                - CreateReceiptBook::VERDICT_TIMEOUT
                - std::time::Duration::from_secs(1);
        }
        gate.book.sweep_expired();
        assert_eq!(gate.book.len(), 0, "the stale receipt itself is dropped");
        assert_eq!(
            reg.registered_nonce("s1"),
            Some(b"n-b".to_vec()),
            "the newer generation's commit must survive the stale termination"
        );
        assert!(
            drain_ws(&mut ws_rx).is_empty(),
            "no stale notifications may reach the browser"
        );
    }

    #[test]
    fn create_ack_message_carries_nonce_and_status() {
        let ack = create_ack_message("s1", b"nonce-9", true);
        assert_eq!(ack.msg_type, "create_ack");
        assert_eq!(ack.session_id, "s1");
        assert_eq!(ack.status, "spawned");
        assert_eq!(STANDARD.decode(&ack.data).unwrap(), b"nonce-9".to_vec());
        let refused = create_ack_message("s1", &[], false);
        assert_eq!(refused.status, "exists");
        assert_eq!(refused.data, "");
    }
}

#[cfg(test)]
mod snapshot_geometry_confirmation_tests {
    use omtc_lib::holder::HolderMessage;

    #[test]
    fn snapshot_confirmation_carries_applied_geometry() {
        let confirm = super::snapshot_geometry_confirmation_for_browser(&HolderMessage {
            msg_type: "snapshot_result".into(),
            session_id: "sid-snap".into(),
            cols: 120,
            rows: 35,
            ..Default::default()
        })
        .expect("positive geometry must yield a confirmation");

        assert_eq!(confirm.msg_type, "resize");
        assert_eq!(confirm.session_id, "sid-snap");
        assert_eq!(confirm.cols, 120);
        assert_eq!(confirm.rows, 35);
    }

    #[test]
    fn snapshot_trailing_confirmation_is_marked_plain_resize_is_not() {
        let trailing = super::snapshot_geometry_confirmation_for_browser(&HolderMessage {
            msg_type: "snapshot_result".into(),
            session_id: "sid-snap".into(),
            cols: 120,
            rows: 35,
            ..Default::default()
        })
        .expect("trailing confirm present");
        assert_eq!(trailing.status, "snapshot");

        let plain = super::holder_resize_confirmation_for_browser(HolderMessage {
            msg_type: "resize".into(),
            session_id: "sid-snap".into(),
            cols: 120,
            rows: 35,
            ..Default::default()
        });
        assert_eq!(
            plain.status, "",
            "independent resize confirm stays unmarked"
        );
    }

    #[test]
    fn snapshot_confirmation_skipped_for_legacy_holder_zero_geometry() {
        assert!(
            super::snapshot_geometry_confirmation_for_browser(&HolderMessage {
                msg_type: "snapshot_result".into(),
                session_id: "sid-snap".into(),
                ..Default::default()
            })
            .is_none(),
            "0x0 (older holder, upgrade skew window) must not confirm"
        );
    }

    #[test]
    fn snapshot_result_handler_appends_confirmation_after_chunks() {
        // The handler must send the geometry confirmation AFTER the output
        // chunks (lastSeenPtySize re-anchors once the snapshot has landed).
        // Source-level ordering assertion in the style of
        // reconcile_format_tests: the confirm block lives after the chunk loop.
        let src = include_str!("cmd_terminal.rs");
        let loop_pos = src
            .find("for chunk in snapshot.chunks(CHUNK)")
            .expect("chunk loop present");
        let confirm_pos = src
            .find("snapshot_geometry_confirmation_for_browser(&msg)")
            .expect("confirmation call present");
        assert!(
            confirm_pos > loop_pos,
            "geometry confirmation must be sent after the snapshot chunks"
        );
    }
}

/// A holder's "session not found" must only destroy crypto/create state for
/// sids this relay actually saw live. A not-yet-created session routinely
/// races the attach snapshot refresh: the snapshot gets the same holder
/// error while the browser's encrypted TYPE_CREATE is still in flight.
/// Deleting the E2E key (or the fresh create proof) there strands the
/// session in "starting" forever — the 2026-11-25 mbp create outage.
#[cfg(test)]
mod holder_not_found_tests {
    #[test]
    fn cleanup_stays_inside_the_ever_live_branch() {
        // Search only the PRODUCTION half: `include_str!` also contains the
        // assertions below (their string literals would satisfy the finds
        // even if the real branch were deleted).
        let src = include_str!("cmd_terminal.rs");
        let src = src.split("#[cfg(test)]").next().unwrap_or("");
        let gate = src
            .find("if known_live {")
            .expect("ever-live gate present");
        let deregister = src
            .find("create_registry.deregister(&msg.session_id)")
            .expect("create-proof deregister present");
        let cleanup = src
            .find("session_state_cleaner.cleanup_session_state(&msg.session_id)")
            .expect("crypto cleanup present");
        let never_live = src
            .find("A sid this relay never saw live")
            .expect("never-live branch comment present");
        assert!(
            gate < deregister && deregister < never_live,
            "create-proof deregister must run only for ever-live sids"
        );
        assert!(
            gate < cleanup && cleanup < never_live,
            "E2E key cleanup must run only for ever-live sids"
        );
    }
}

/// gitea#8 M2 (CT-CREDIT M2 subset, codex review F2/F3/F4/F12): the
/// credit-return accumulator's timings — ship-on-free, bank-on-full, ONE
/// drain that awaits capacity with the debt merged, generation-scoped
/// settlement, and the drain seat never stranded.
#[cfg(test)]
mod snapshot_v2_relay_tests {
    use super::*;

    #[test]
    fn source_id_uses_the_browser_formula() {
        use base64::Engine;
        // The formula itself is pinned byte-level in e2e_crypto's tests
        // (SHA-256 over the RAW key — the browser's sourceIdV2 digest);
        // here the relay helper must agree with it and degrade to empty
        // on non-Ed25519-length input (never a wrong-form fingerprint).
        let key = [0x5Au8; 32];
        let expected = omtc_lib::e2e_crypto::snapshot_v2_fingerprint(&key).unwrap();
        assert_eq!(
            v2_source_id_b64(&key),
            base64::engine::general_purpose::STANDARD.encode(expected)
        );
        assert_eq!(v2_source_id_b64(&[0x5Au8; 31]), "");
        assert_eq!(v2_source_id_b64(&[]), "");
    }

    /// Wiring guard (same pattern as the M2 credit wiring test): the relay
    /// must forward the V2 request field + source_id to the holder AND
    /// consume the holder's `snapshot_v2` frames back to the browser. A
    /// refactor that drops either hop silently reverts the holder to
    /// legacy answers while the web side believes V2 is on.
    #[test]
    fn relay_still_carries_snapshot_v2_both_ways() {
        let src = include_str!("cmd_terminal.rs");
        assert!(
            src.contains("snapshot_v2_req,")
                && src.contains("v2_source_id_b64(&identity_pubkey_raw)"),
            "refresh branch must forward the V2 request + device source_id"
        );
        assert!(
            src.contains("\"snapshot_v2\" => {"),
            "holder->browser consumption branch for snapshot_v2 frames must exist"
        );
    }
}

#[cfg(test)]
mod credit_returns_tests {
    use super::*;

    #[test]
    fn output_owes_credit_follows_the_deferred_flag() {
        let plain = holder::HolderMessage {
            msg_type: "output".into(),
            session_id: "s1".into(),
            ..Default::default()
        };
        assert!(
            output_owes_credit(&plain),
            "an ordinary output frame returns one"
        );
        let deferred = holder::HolderMessage {
            msg_type: "output".into(),
            session_id: "s1".into(),
            credit_deferred: true,
            ..Default::default()
        };
        assert!(
            !output_owes_credit(&deferred),
            "a split read's head frame defers to its suffix"
        );
        let status = holder::HolderMessage {
            msg_type: "status".into(),
            ..Default::default()
        };
        assert!(!output_owes_credit(&status), "non-output never returns");
        // Serde compat both ways: an OLD holder's JSON (no field) parses to
        // false; the field is absent from the wire unless true (byte-compat
        // for every existing deployment).
        let old_json = r#"{"type":"output","session_id":"s1"}"#;
        let parsed: holder::HolderMessage =
            serde_json::from_str(old_json).expect("old holder json parses");
        assert!(!parsed.credit_deferred);
        let serialized = serde_json::to_string(&plain).expect("serialize");
        assert!(
            !serialized.contains("credit_deferred"),
            "false does not change the wire bytes: {serialized}"
        );
        let serialized_deferred = serde_json::to_string(&deferred).expect("serialize");
        assert!(serialized_deferred.contains("credit_deferred"));
    }

    /// Await the accumulator's drain seat release (bounded — a healthy
    /// drain parks only until capacity returns).
    async fn wait_drain_done(acc: &Arc<PendingCreditReturns>) {
        for _ in 0..500 {
            if !acc.state.lock().unwrap().draining {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("drain seat never released");
    }

    #[tokio::test]
    async fn healthy_channel_ships_immediately() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let acc = Arc::new(PendingCreditReturns::default());
        let live_gen = acc.bump_generation();
        assert!(
            acc.return_credit(&tx, live_gen, "s1", 1),
            "free channel ships at once"
        );
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.msg_type, "output_credit");
        assert_eq!(msg.session_id, "s1");
        assert_eq!(msg.credits, 1);
        assert_eq!(
            msg.conn_gen, live_gen,
            "stamped with the earning generation"
        );
        // No debt left behind.
        assert!(acc.state.lock().unwrap().pending.is_empty());
    }

    #[tokio::test]
    async fn full_channel_banks_then_drains_with_next_return() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let acc = Arc::new(PendingCreditReturns::default());
        let live_gen = acc.bump_generation();
        // Fill the single slot with an unrelated message.
        tx.try_send(holder::HolderMessage {
            msg_type: "ping".into(),
            ..Default::default()
        })
        .expect("fill one slot");
        assert!(
            !acc.return_credit(&tx, live_gen, "s1", 1),
            "channel full — banked"
        );
        assert_eq!(acc.state.lock().unwrap().pending.get("s1").unwrap().0, 1);
        // Second return also banks; debt accumulates (one merged entry).
        assert!(!acc.return_credit(&tx, live_gen, "s1", 1));
        assert_eq!(acc.state.lock().unwrap().pending.get("s1").unwrap().0, 2);
        // Room appears (the real task's pump drained) — the NEXT return
        // ships the WHOLE debt in one credit message.
        let _ = rx.try_recv();
        assert!(
            acc.return_credit(&tx, live_gen, "s1", 1),
            "room available — shipped"
        );
        assert!(
            !acc.state.lock().unwrap().pending.contains_key("s1"),
            "debt fully drained"
        );
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.msg_type, "output_credit");
        assert_eq!(msg.session_id, "s1");
        assert_eq!(msg.credits, 3, "banked 2 + this return");
    }

    #[tokio::test]
    async fn single_drain_ships_merged_debt_once_capacity_returns() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let acc = Arc::new(PendingCreditReturns::default());
        let live_gen = acc.bump_generation();
        // The pump's backlog fills the only slot.
        tx.try_send(holder::HolderMessage::default()).unwrap();
        for _ in 0..8 {
            assert!(
                !acc.return_credit(&tx, live_gen, "s1", 1),
                "banked while full"
            );
        }
        // One merged entry, one drain seat — eight failures did not make
        // eight waiters (F12).
        assert_eq!(acc.state.lock().unwrap().pending.get("s1").unwrap().0, 8);
        assert!(
            acc.state.lock().unwrap().draining,
            "the drain task owns the debt"
        );
        assert_eq!(
            rx.len(),
            1,
            "credit must not ship while the channel is full"
        );
        // Capacity returns (pump drained the backlog): the auto-spawned
        // drain ships the whole debt in one message and releases its seat.
        let _backlog = rx.recv().await.unwrap();
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.msg_type, "output_credit");
        assert_eq!((msg.session_id.as_str(), msg.credits), ("s1", 8));
        wait_drain_done(&acc).await;
        assert!(
            acc.state.lock().unwrap().pending.is_empty(),
            "debt fully drained"
        );
    }

    #[tokio::test]
    async fn new_generation_voids_stale_debt_instead_of_shipping_it() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let acc = Arc::new(PendingCreditReturns::default());
        let gen1 = acc.bump_generation();
        tx.try_send(holder::HolderMessage::default()).unwrap(); // backlog
        assert!(!acc.return_credit(&tx, gen1, "s1", 5), "banked while full");
        assert!(acc.state.lock().unwrap().draining);
        // The connection dies and a new generation connects.
        let gen2 = acc.bump_generation();
        assert_ne!(gen1, gen2);
        let _backlog = rx.try_recv(); // capacity returns for the drain
        // The drain runs: the stale entry is VOIDED, nothing ships...
        wait_drain_done(&acc).await;
        assert!(
            acc.state.lock().unwrap().pending.is_empty(),
            "the dead generation's debt is void and cleared"
        );
        // ...and the next generation's returns ship freshly stamped.
        assert!(acc.return_credit(&tx, gen2, "s1", 2));
        let msg = rx.recv().await.unwrap();
        assert_eq!((msg.credits, msg.conn_gen), (2, gen2));
    }

    #[test]
    fn relay_loop_drops_stale_generation_credit_returns() {
        let src = include_str!("cmd_terminal.rs");
        let credit_arm = src
            .find("if msg.msg_type == \"output_credit\" {")
            .expect("relay credit arm present");
        let send_rel = src[credit_arm..]
            .find("sender.send(msg).await")
            .expect("lossless send present");
        let arm = &src[credit_arm..credit_arm + send_rel];
        assert!(
            arm.contains("msg.conn_gen != conn_generation"),
            "the stale-generation drop must guard the lossless send"
        );
    }

    #[tokio::test]
    async fn closed_channel_ends_the_drain_and_releases_the_seat() {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let acc = Arc::new(PendingCreditReturns::default());
        let live_gen = acc.bump_generation();
        tx.try_send(holder::HolderMessage::default()).unwrap();
        assert!(
            !acc.return_credit(&tx, live_gen, "s1", 3),
            "banked while full"
        );
        assert!(acc.state.lock().unwrap().draining);
        drop(rx); // teardown: the channel closes under the parked drain
        wait_drain_done(&acc).await;
        assert!(
            !acc.state.lock().unwrap().draining,
            "the seat is free again — nothing strands"
        );
    }
}

#[cfg(test)]
mod activity_tracker_tests {
    use super::*;
    use omtc_lib::config::{DEFAULT_ACTIVITY_ECHO_WINDOW_SECS, DEFAULT_ACTIVITY_IDLE_AFTER_SECS};

    fn test_tracker() -> ActivityTracker {
        ActivityTracker::new(
            Duration::from_secs(DEFAULT_ACTIVITY_ECHO_WINDOW_SECS),
            Duration::from_secs(DEFAULT_ACTIVITY_IDLE_AFTER_SECS),
        )
    }

    #[test]
    fn real_output_enters_active_only_once_until_idle() {
        let now = Instant::now();
        let mut tracker = test_tracker();

        assert!(tracker.observe_output("sid", now));
        assert!(!tracker.observe_output("sid", now + Duration::from_secs(1)));
        assert!(
            tracker
                .mark_idle_due(now + tracker.idle_after + Duration::from_secs(1))
                .contains(&"sid".into())
        );
        assert!(
            !tracker
                .mark_idle_due(now + tracker.idle_after + Duration::from_secs(2))
                .contains(&"sid".into())
        );
    }

    #[test]
    fn idle_transition_uses_fifteen_second_threshold() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("sid", now));

        assert!(
            tracker
                .mark_idle_due(now + tracker.idle_after - Duration::from_secs(1))
                .is_empty()
        );
        assert_eq!(tracker.mark_idle_due(now + tracker.idle_after), vec!["sid"]);
    }

    #[test]
    fn output_after_idle_enters_active_again() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("sid", now));
        assert_eq!(tracker.mark_idle_due(now + tracker.idle_after), vec!["sid"]);

        assert!(tracker.observe_output("sid", now + tracker.idle_after + Duration::from_secs(1)));
        assert!(!tracker.observe_output("sid", now + tracker.idle_after + Duration::from_secs(2)));
    }

    #[test]
    fn unseen_reconnect_state_is_idle_and_markers_are_empty_output() {
        let now = Instant::now();
        let tracker = std::sync::Mutex::new(test_tracker());
        let markers = activity_markers_for_sessions(&tracker, &["sid".into()], now);

        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].msg_type, "output");
        assert_eq!(markers[0].session_id, "sid");
        assert!(markers[0].data.is_empty());
        assert_eq!(markers[0].status, "activity_idle");
    }

    #[test]
    fn removing_active_session_requires_idle_marker() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("active", now));
        assert!(!tracker.remove("idle"));
        assert!(tracker.remove("active"));
        assert!(!tracker.remove("active"));
    }

    #[test]
    fn snapshot_output_is_marked_and_not_activity_output() {
        let src = include_str!("cmd_terminal.rs");
        let snapshot_pos = src
            .find("\"snapshot_result\" =>")
            .expect("snapshot handler present");
        let snapshot_end = src[snapshot_pos..]
            .find("\"error\" =>")
            .map(|offset| snapshot_pos + offset)
            .expect("error handler follows snapshot handler");
        let snapshot_src = &src[snapshot_pos..snapshot_end];
        assert!(
            snapshot_src.contains("status: \"snapshot\".into()"),
            "snapshot chunks must carry a status marker"
        );

        let output_pos = src.find("\"output\" =>").expect("output handler present");
        let output_src = &src[output_pos..snapshot_pos];
        assert!(
            output_src.contains("tracker.observe_output"),
            "only the raw holder output branch should update activity"
        );
        assert!(
            !snapshot_src.contains("tracker.observe_output"),
            "snapshot_result must not update activity"
        );
    }

    #[test]
    fn browser_resize_and_refresh_arms_the_echo_window() {
        // Wiring guard (same pattern as snapshot_output_is_marked_and_not_activity_output):
        // both browser-driven branches of the WS dispatcher must arm the echo
        // window before forwarding to the holder, or attach redraws promote
        // activity again. Anchored at the dispatcher so the holder-relay
        // match's own resize arm cannot satisfy the search.
        let src = include_str!("cmd_terminal.rs");
        let dispatch_pos = src
            .find("let on_ws_message = move |msg: TerminalMessage| {")
            .expect("ws dispatcher present");
        let resize_rel = src[dispatch_pos..]
            .find("\"resize\" =>")
            .expect("dispatcher resize branch present");
        let kill_rel = src[dispatch_pos + resize_rel..]
            .find("\"kill\" =>")
            .expect("dispatcher kill branch follows resize");
        assert!(
            src[dispatch_pos + resize_rel..dispatch_pos + resize_rel + kill_rel]
                .contains("arm_echo_window"),
            "browser resize must arm the echo window"
        );
        let refresh_rel = src[dispatch_pos..]
            .find("\"refresh\" =>")
            .expect("dispatcher refresh branch present");
        let takeover_rel = src[dispatch_pos + refresh_rel..]
            .find("\"takeover_complete\" =>")
            .expect("dispatcher takeover_complete branch follows refresh");
        assert!(
            src[dispatch_pos + refresh_rel..dispatch_pos + refresh_rel + takeover_rel]
                .contains("arm_echo_window"),
            "browser refresh must arm the echo window"
        );
    }

    #[test]
    fn holder_resize_confirm_arms_the_echo_window() {
        // Wiring guard (same pattern as the browser arms): the holder→ws
        // handler's resize branch must arm the echo window too. The
        // confirm is holder-BROADCAST — it fires for a local `omtc
        // attach`'s resize as well, and the attach path has no arm site of
        // its own; without this one, an attached TUI's SIGWINCH redraw was
        // promoted to activity_active and fabricated a doing/done loop on
        // a session nobody is working in (2026-10-10 report).
        let src = include_str!("cmd_terminal.rs");
        let holder_pos = src
            .find("let holder_on_message = move |msg: omtc_lib::holder::HolderMessage| {")
            .expect("holder handler present");
        let resize_rel = src[holder_pos..]
            .find("\"resize\" => {")
            .expect("holder resize branch present");
        let snap_rel = src[holder_pos + resize_rel..]
            .find("\"snapshot_v2\" =>")
            .expect("snapshot_v2 branch follows resize");
        assert!(
            src[holder_pos + resize_rel..holder_pos + resize_rel + snap_rel]
                .contains("arm_echo_window"),
            "holder-broadcast resize confirm must arm the echo window"
        );
    }

    #[test]
    fn focus_report_input_arms_the_echo_window() {
        // Wiring guard (same pattern as browser_resize_and_refresh_arms_the_echo_window):
        // the dispatcher's input branch must arm the echo window when the
        // forwarded data carries a focus report, or the focus-aware TUI's
        // redraw marks the session active on every session switch.
        let src = include_str!("cmd_terminal.rs");
        let dispatch_pos = src
            .find("let on_ws_message = move |msg: TerminalMessage| {")
            .expect("ws dispatcher present");
        let input_rel = src[dispatch_pos..]
            .find("\"input\" =>")
            .expect("dispatcher input branch present");
        let resize_rel = src[dispatch_pos + input_rel..]
            .find("\"resize\" =>")
            .expect("dispatcher resize branch follows input");
        let input_src = &src[dispatch_pos + input_rel..dispatch_pos + input_rel + resize_rel];
        assert!(
            input_src.contains("\\x1b[I") && input_src.contains("\\x1b[O"),
            "input branch must detect both focus-report sequences"
        );
        assert!(
            input_src.contains("arm_echo_window"),
            "focus-report input must arm the echo window"
        );
    }

    #[test]
    fn echo_window_suppresses_activation_until_expiry() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        tracker.arm_echo_window("sid", now, "test");

        // Redraw output inside the window neither activates nor extends state.
        assert!(!tracker.observe_output("sid", now + Duration::from_millis(100)));
        assert!(
            !tracker.observe_output("sid", now + tracker.echo_window - Duration::from_millis(1))
        );
        assert!(!tracker.entries.contains_key("sid"));

        // After the window, output is real work again.
        assert!(
            tracker.observe_output("sid", now + tracker.echo_window + Duration::from_millis(1))
        );
        assert_eq!(
            tracker.entries.get("sid").map(|e| e.state),
            Some(ActivityState::Active)
        );
    }

    #[test]
    fn echo_window_keeps_active_session_alive_without_activating_idle() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("sid", now));

        tracker.arm_echo_window("sid", now + Duration::from_millis(50), "test");
        // Echo output on an ALREADY-active session refreshes its quiet lease
        // (a long window drag must not idle a working session mid-redraw)…
        assert!(!tracker.observe_output("sid", now + Duration::from_millis(100)));
        let entry = tracker.entries.get("sid").unwrap();
        assert_eq!(entry.state, ActivityState::Active);
        assert_eq!(
            entry.last_output,
            now + Duration::from_millis(100),
            "echo output must refresh the lease of an active session"
        );

        // …but it never ACTIVATES an idle or unseen session, and never
        // creates an entry for one.
        let mut tracker = test_tracker();
        tracker.arm_echo_window("sid", now, "test");
        assert!(!tracker.observe_output("sid", now + Duration::from_millis(10)));
        assert!(!tracker.entries.contains_key("sid"));
    }

    #[test]
    fn restore_active_retries_a_dropped_idle_marker() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("sid", now));
        assert_eq!(tracker.mark_idle_due(now + tracker.idle_after), vec!["sid"]);

        // Marker send failed: the rollback re-arms the transition, and a
        // still-quiet session re-fires it on the next scan tick.
        tracker.restore_active("sid");
        assert_eq!(
            tracker.entries.get("sid").map(|e| e.state),
            Some(ActivityState::Active)
        );
        assert_eq!(
            tracker.mark_idle_due(now + tracker.idle_after + Duration::from_secs(1)),
            vec!["sid"]
        );

        // A session removed concurrently (exited) must not be resurrected.
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("gone", now));
        assert!(tracker.remove("gone"));
        tracker.restore_active("gone");
        assert!(!tracker.entries.contains_key("gone"));
    }

    #[test]
    fn dropped_active_marker_stays_pending_until_sent() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        assert!(tracker.observe_output("sid", now));

        // The idle→active transition armed a pending marker; the first
        // try_send failed on a full channel, so it must stay pending…
        assert_eq!(tracker.pending_active_markers(), vec!["sid"]);
        tracker.mark_active_marker_sent_if("sid", false);
        assert_eq!(tracker.pending_active_markers(), vec!["sid"]);

        // …until a retry lands it on the wire.
        tracker.mark_active_marker_sent_if("sid", true);
        assert!(tracker.pending_active_markers().is_empty());

        // A re-observed output while already active must NOT re-arm the
        // pending flag (no marker is owed for that chunk).
        assert!(!tracker.observe_output("sid", now + Duration::from_secs(1)));
        assert!(tracker.pending_active_markers().is_empty());

        // Going idle clears any pending active marker — the scan tick
        // owns the idle transition from there.
        assert_eq!(
            tracker.mark_idle_due(now + tracker.idle_after + Duration::from_secs(2)),
            vec!["sid"]
        );
        assert!(tracker.pending_active_markers().is_empty());
    }

    #[test]
    fn continuous_echo_rearm_caps_suppression() {
        let now = Instant::now();
        let mut tracker = test_tracker();

        // Re-arm inside each live window: one continuous suppression
        // stretch (a long drag). Once it outlives ECHO_SUPPRESS_MAX, the
        // next arm is refused and real output activates again — a busy
        // session can no longer look "done" under endless viewer redraws.
        tracker.arm_echo_window("sid", now, "test");
        let mut t = Duration::from_secs(4);
        while t < ECHO_SUPPRESS_MAX {
            tracker.arm_echo_window("sid", now + t, "test");
            assert!(
                tracker.in_echo_window("sid", now + t),
                "suppression must hold inside ECHO_SUPPRESS_MAX (t={t:?})"
            );
            t += Duration::from_secs(4);
        }
        tracker.arm_echo_window(
            "sid",
            now + ECHO_SUPPRESS_MAX + Duration::from_secs(1),
            "test",
        );
        assert!(
            !tracker.in_echo_window("sid", now + ECHO_SUPPRESS_MAX + Duration::from_secs(1)),
            "arm past ECHO_SUPPRESS_MAX must be refused"
        );
        // codex F4: dense re-arms right after the refusal must ALSO be
        // rejected — rejecting a single arm only let the next resize open a
        // fresh window, an unlimited loophole.
        let capped = now + ECHO_SUPPRESS_MAX + Duration::from_secs(1);
        for dt in [1, 2, 3] {
            let t = capped + Duration::from_secs(dt);
            tracker.arm_echo_window("sid", t, "test");
            assert!(
                !tracker.in_echo_window("sid", t),
                "dense re-arm after the cap must stay rejected (t={t:?})"
            );
        }
        assert!(tracker.observe_output("sid", now + ECHO_SUPPRESS_MAX + Duration::from_secs(2)));
    }

    #[test]
    fn echo_stretch_resets_after_window_gap() {
        let now = Instant::now();
        let mut tracker = test_tracker();

        // A stretch that ended (gap > echo window) must not count toward
        // the next one: suppression resumes fresh instead of being refused.
        tracker.arm_echo_window("sid", now, "test");
        let gap = now + ECHO_SUPPRESS_MAX + tracker.echo_window + Duration::from_secs(1);
        tracker.arm_echo_window("sid", gap, "test");
        assert!(tracker.in_echo_window("sid", gap + Duration::from_secs(1)));
    }

    #[test]
    fn coalesced_output_echo_stamp_comes_from_append_time() {
        // codex F7: the frame's echo stamp is the append-time verdict passed
        // in by the caller — the flush no longer re-evaluates the window, so
        // a window expiring between append and flush cannot turn a redraw
        // batch into "real" output.
        let plain = coalesced_output_message("sid", "abc".into(), false);
        assert_eq!(plain.status, "");
        assert_eq!(plain.msg_type, "output");
        assert_eq!(plain.session_id, "sid");

        let echo = coalesced_output_message("sid", "redraw".into(), true);
        assert_eq!(echo.status, ECHO_OUTPUT_STATUS);
    }

    #[test]
    fn first_echo_batch_stamps_the_flushed_frame() {
        // Regression (false working on session switch-back): the very first
        // batch appended to a fresh buffer carries the echo verdict — the old
        // `entry.echo_only &= batch_echo` on an `or_default()` entry started
        // from false and could never become true, so a viewer-caused redraw
        // shipped unstamped and omts promoted it to activity.
        let mut buf = HashMap::new();
        append_coalesced_batch(&mut buf, "sid", b"redraw", true);
        assert!(buf["sid"].echo_only, "first echo batch must set the flag");

        // A later REAL batch in the same buffer downgrades it — the flush
        // only stamps "echo" when EVERY batch was viewer-echo.
        append_coalesced_batch(&mut buf, "sid", b"real work", false);
        assert!(!buf["sid"].echo_only);

        // And the echo→echo order keeps it.
        let mut buf2 = HashMap::new();
        append_coalesced_batch(&mut buf2, "sid", b"r1", true);
        append_coalesced_batch(&mut buf2, "sid", b"r2", true);
        assert!(buf2["sid"].echo_only);

        // Fresh buffer with a real batch starts false.
        let mut buf3 = HashMap::new();
        append_coalesced_batch(&mut buf3, "sid", b"work", false);
        assert!(!buf3["sid"].echo_only);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn full_viewer_queue_leaves_the_single_writer_runnable() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(TerminalMessage { msg_type: "session_event".into(), ..Default::default() }).unwrap();
        let sender = tokio::spawn(async move {
            let drain = tokio::spawn(async move {
                let mut frames = Vec::new();
                while let Some(msg) = rx.recv().await {
                    frames.push(msg.msg_type);
                }
                frames
            });
            for kind in ["snapshot_begin", "output", "snapshot_v2"] {
                assert!(send_ordered_frame(&tx, TerminalMessage {
                    msg_type: kind.into(), ..Default::default()
                }));
            }
            drop(tx);
            drain.await.unwrap()
        });
        let frames = tokio::time::timeout(Duration::from_secs(3), sender).await.unwrap().unwrap();
        assert_eq!(frames, ["session_event", "snapshot_begin", "output", "snapshot_v2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flushed_frame_carries_the_echo_stamp_end_to_end() {
        // The wire-level claim of the fix: a viewer-caused redraw batch that
        // goes through the REAL flush leaves as one TypeOutput frame stamped
        // status="echo" (omts relays it but must not promote activity); a
        // batch that mixes in real output ships unstamped. Also covers a
        // buffer re-created after a flush re-SETting the verdict.
        // multi_thread: flush_coalesced_session block_in_place's.
        let buf: Arc<std::sync::Mutex<HashMap<String, CoalescedBuf>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);

        // Echo-only batch → stamped echo.
        {
            let mut b = buf.lock().unwrap();
            append_coalesced_batch(&mut b, "sid", b"redraw", true);
        }
        flush_coalesced_session(&buf, &tx, "sid");
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.msg_type, "output");
        assert_eq!(
            msg.status, ECHO_OUTPUT_STATUS,
            "echo batch must flush stamped"
        );
        assert_eq!(STANDARD.decode(&msg.data).unwrap(), b"redraw");

        // Buffer is gone after the flush; a fresh echo batch re-SETs (the
        // old `&=` would have shipped this unstamped too).
        {
            let mut b = buf.lock().unwrap();
            append_coalesced_batch(&mut b, "sid", b"r2", true);
        }
        flush_coalesced_session(&buf, &tx, "sid");
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.status, ECHO_OUTPUT_STATUS);

        // echo→real mixes down to unstamped, payload concatenated.
        {
            let mut b = buf.lock().unwrap();
            append_coalesced_batch(&mut b, "sid", b"e1", true);
            append_coalesced_batch(&mut b, "sid", b"w1", false);
        }
        flush_coalesced_session(&buf, &tx, "sid");
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.status, "", "mixed batch must ship unstamped");
        assert_eq!(STANDARD.decode(&msg.data).unwrap(), b"e1w1");

        // Nothing left buffered.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn observe_output_echo_reports_batch_verdict() {
        let now = Instant::now();
        let mut tracker = test_tracker();
        tracker.arm_echo_window("sid", now, "test");

        // Inside the window: no activation, the chunk is viewer-echo.
        assert_eq!(
            tracker.observe_output_echo("sid", now + Duration::from_millis(100)),
            (false, true)
        );
        // Outside: the chunk is real output and flips the session active.
        let after = now + tracker.echo_window + Duration::from_millis(1);
        assert_eq!(tracker.observe_output_echo("sid", after), (true, false));
        // Already active: no new transition, still real.
        assert_eq!(
            tracker.observe_output_echo("sid", after + Duration::from_secs(1)),
            (false, false)
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatalogSlotLane {
    /// Core session catalog operations (list/reserve/patch/delete/device settings/LLM CRUD).
    Core,
    /// Slow external-I/O auxiliary operations that must never block session creation.
    Aux,
}

fn classify_catalog_slot_lane(data: &str) -> CatalogSlotLane {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return CatalogSlotLane::Core;
    }
    let op = serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .and_then(|v| v.get("op").and_then(|o| o.as_str()).map(str::to_owned));
    match op.as_deref() {
        Some("list_acp_sessions" | "acp_handoff_info" | "list_dir" | "create_dir" | "test_llm_provider" | "repair_acp_adapter") => CatalogSlotLane::Aux,
        _ => CatalogSlotLane::Core,
    }
}

pub(crate) struct CatalogSlotLimiter {
    core: Arc<tokio::sync::Semaphore>,
    aux: Arc<tokio::sync::Semaphore>,
}

impl CatalogSlotLimiter {
    const CORE_CAPACITY: usize = 8;
    const AUX_CAPACITY: usize = 2;

    pub(crate) fn new() -> Self {
        Self {
            core: Arc::new(tokio::sync::Semaphore::new(Self::CORE_CAPACITY)),
            aux: Arc::new(tokio::sync::Semaphore::new(Self::AUX_CAPACITY)),
        }
    }

    pub(crate) fn try_acquire(
        &self,
        data: &str,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::TryAcquireError> {
        let sem = match classify_catalog_slot_lane(data) {
            CatalogSlotLane::Core => &self.core,
            CatalogSlotLane::Aux => &self.aux,
        };
        sem.clone().try_acquire_owned()
    }
}

/// Whether a failed holder connection may skip the reconnect backoff: the
/// holder is confirmed absent — its record names no live holder and its IPC
/// endpoint has no listener. That is the normal state after the holder exits
/// on its idle timer. A live holder that is not answering, an unreadable
/// record, or an inconclusive probe is not absence and keeps the backoff.
fn holder_confirmed_absent(
    standing: crate::runtime::HolderStanding,
    probe: crate::runtime::HolderProbe,
) -> bool {
    standing == crate::runtime::HolderStanding::Absent
        && probe == crate::runtime::HolderProbe::ListenerGone
}

#[cfg(test)]
mod holder_policy_tests {
    use super::holder_confirmed_absent;
    use crate::runtime::{HolderProbe, HolderStanding};

    #[test]
    fn only_a_confirmed_absent_holder_skips_the_reconnect_backoff() {
        assert!(holder_confirmed_absent(
            HolderStanding::Absent,
            HolderProbe::ListenerGone
        ));
        for probe in [HolderProbe::Ready, HolderProbe::NoAnswer] {
            assert!(
                !holder_confirmed_absent(HolderStanding::Absent, probe),
                "an inconclusive probe is not confirmed absence: {probe:?}"
            );
        }
        for standing in [
            HolderStanding::Current,
            HolderStanding::Kept,
            HolderStanding::LeftAlone,
            HolderStanding::Unverified,
        ] {
            for probe in [
                HolderProbe::Ready,
                HolderProbe::ListenerGone,
                HolderProbe::NoAnswer,
            ] {
                assert!(
                    !holder_confirmed_absent(standing, probe),
                    "a holder that may still own sessions keeps the backoff: {standing:?}/{probe:?}"
                );
            }
        }
    }

    #[test]
    fn the_holder_is_ensured_by_policy_at_start_and_on_every_reconnect() {
        let src = include_str!("cmd_terminal.rs");
        let production = src
            .split("#[cfg(test)]\nmod ")
            .next()
            .expect("the tests module is in this file");
        let ensured = production.matches("ensure_holder_with(holder_policy)").count();
        assert_eq!(
            ensured, 3,
            "the legacy start, the legacy reconnect, and the device-mode start: {ensured}"
        );
        assert!(
            !production.contains("ensure_holder_running()"),
            "the terminating ensure is not called directly anywhere in the transport"
        );
        assert_eq!(
            production.matches("ensure_holder_running_protected()").count(),
            1,
            "only the resumed entry's own probe before the transport runs"
        );
        assert_eq!(
            production.matches("HolderPolicy::for_start(resumed, keep_holder)").count(),
            1,
            "the policy is chosen once, from what the start promised"
        );
    }

    #[test]
    fn only_a_start_that_promised_keeps_the_holder() {
        use crate::runtime::HolderPolicy::{self, Ensure, Preserve};
        assert_eq!(HolderPolicy::for_start(false, false), Ensure, "an ordinary start");
        assert_eq!(HolderPolicy::for_start(true, false), Preserve, "a resumed start (#28)");
        assert_eq!(
            HolderPolicy::for_start(false, true),
            Preserve,
            "the session-preserving takeover an upgrade starts"
        );
        assert_eq!(HolderPolicy::for_start(true, true), Preserve);
    }

    #[test]
    fn catalog_slot_limiter_isolates_slow_aux_ops_from_core_reserve_and_bounds_concurrency() {
        use super::{CatalogSlotLane, CatalogSlotLimiter, classify_catalog_slot_lane};

        assert_eq!(classify_catalog_slot_lane(""), CatalogSlotLane::Core);
        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"reserve","name":"a"}"#),
            CatalogSlotLane::Core
        );
        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"list"}"#),
            CatalogSlotLane::Core
        );
        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"list_acp_sessions","agent_id":"claude"}"#),
            CatalogSlotLane::Aux
        );
        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"list_dir","path":"/tmp"}"#),
            CatalogSlotLane::Aux
        );
        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"test_llm_provider","id":"p1"}"#),
            CatalogSlotLane::Aux
        );

        assert_eq!(
            classify_catalog_slot_lane(r#"{"op":"repair_acp_adapter","agent_id":"claude"}"#),
            CatalogSlotLane::Aux
        );
        let limiter = CatalogSlotLimiter::new();
        // Saturate the aux lane with 2 slow ACP history / directory queries.
        let aux1 = limiter
            .try_acquire(r#"{"op":"list_acp_sessions","agent_id":"claude"}"#)
            .expect("aux slot 1");
        let aux2 = limiter
            .try_acquire(r#"{"op":"list_dir","path":"/tmp"}"#)
            .expect("aux slot 2");
        assert!(
            limiter
                .try_acquire(r#"{"op":"test_llm_provider","id":"p1"}"#)
                .is_err(),
            "3rd concurrent aux op must be bounded (busy)"
        );

        // Core reserve/list/patch operations remain completely unblocked while aux is saturated.
        let mut core_permits = Vec::new();
        for i in 0..CatalogSlotLimiter::CORE_CAPACITY {
            let p = limiter
                .try_acquire(&format!(r#"{{"op":"reserve","name":"s{i}"}}"#))
                .expect("core slot available while aux is full");
            core_permits.push(p);
        }
        assert!(
            limiter.try_acquire(r#"{"op":"list"}"#).is_err(),
            "core lane still enforces bounded backpressure beyond cap"
        );
        drop(core_permits);
        drop(aux1);
        drop(aux2);
        assert!(limiter.try_acquire(r#"{"op":"list_acp_sessions"}"#).is_ok());
    }

    #[tokio::test]
    async fn relay_control_handle_tracks_online_state_and_wakes_immediately() {
        use std::time::Duration;
        let handle = super::RelayControlHandle::new();
        assert!(!handle.is_online());

        let waiter: tokio::task::JoinHandle<Result<(), String>> = {
            let h = handle.clone();
            tokio::spawn(async move { h.wait_online(Duration::from_secs(2)).await })
        };
        let wake_waiter = {
            let h = handle.clone();
            tokio::spawn(async move {
                h.wake.notified().await;
                h.set_online(true);
            })
        };
        tokio::task::yield_now().await;
        handle.wake_reconnect();
        wake_waiter.await.unwrap();
        assert!(waiter.await.unwrap().is_ok());
        assert!(handle.is_online());
        handle.set_online(false);
        assert!(!handle.is_online());
    }
}

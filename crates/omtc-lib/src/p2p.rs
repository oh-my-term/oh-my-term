//! omtc-side P2P data-plane orchestration (#208 design record §4/§5).
//!
//! Responsibilities:
//! - answer TYPE_P2P_SIGNAL negotiations (one `omt_p2p::Endpoint` per
//!   attempt, ice-lite / DTLS-SCTP server);
//! - fan out every encoded kv>0 frame to P2P-active viewers **in addition
//!   to** the single WS copy (omts filters the relay copy for active conns,
//!   so during any transition each frame travels at least one complete
//!   path; identical ciphertext duplicates are watermark-dropped by the
//!   receiver — the documented asymmetry vs. the viewer's unacked model);
//! - author TYPE_P2P_STATE (active/fallback + 30 s re-assert) — omtc is
//!   the authority (§4);
//! - throttle TYPE_P2P_ACK (watermark = the E2E recv_seq per viewer) so
//!   the viewer's unacked buffer can drain;
//! - honor omts revocation (§5.6): drop the named viewer's channel.
//!
//! Downlink losslessness (#210 batch 3b): every encoded kv>0 frame is kept
//! in the per-viewer unacked log ([`DownlinkState`]) until the viewer's
//! contiguous ACK watermark covers it, and a path fallback replays exactly
//! that log across the new channel (barrier replay) — so a WS write-pump
//! stall or the post-revoke filter window can no longer silently drop
//! omtc→viewer frames; the viewer's gap detection covers the rest via
//! TYPE_REFRESH.

use omt_common::message::TerminalMessage;
use omt_p2p::{Endpoint, EndpointConfig, PathEvent, PathHandle, Role, SignalBlob};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use tokio::sync::mpsc;

/// One ciphertext frame injected from a viewer's P2P data channel, carrying
/// the provenance needed to gate it before the shared dispatch (#210 S3):
/// a channel is bound to exactly one (session, viewer) pair, and the read
/// loop drops frames whose header does not name that pair (plus plaintext
/// Class B control types and foreign sessions) so a viewer can never reach
/// the omts-only control plane (handoff / reconnect_hint / revocation) that
/// the raw WS dispatch exists to serve.
pub struct P2pInbound {
    pub bytes: Vec<u8>,
    pub session_id: String,
    pub viewer: u32,
    /// The negotiation attempt's generation tag: the dispatch gate refuses
    /// frames from attempts that were superseded or revoked after this
    /// frame was queued (r3 #4).
    pub generation: u64,
}

/// Per-viewer outbound queue depth before a slow viewer is demoted to
/// relay (§5.7 slow-viewer isolation). Frames beyond this → fallback.
const VIEWER_QUEUE_FRAMES: usize = 256;
/// Concurrent endpoints (negotiating + open) per session (§5.4 resource
/// cap): a viewer spamming renegotiation SIGNALs must not mint unlimited
/// ICE/DTLS endpoints.
const MAX_ENDPOINTS_PER_SESSION: usize = 4;
/// Relay-first switch dwell (2026-11-22): after a channel opens, the viewer
/// asks us to wait this long (clamped) before registering fan-out, and then
/// keep the relay flowing through an overlap window before STATE(active)
/// lets omts filter it. A channel that dies inside the dwell/overlap never
/// flips the filter at all — the relay carries the session throughout, so a
/// marginal direct path can no longer black-hole the terminal.
const SWITCH_DWELL_MAX: Duration = Duration::from_secs(5);
/// Extra delay past the viewer's own switch so the viewer is accepting
/// channel frames before our fan-out starts (it reports active at Open+D).
const SWITCH_DWELL_MARGIN: Duration = Duration::from_millis(750);
/// Relay + P2P overlap: keep omts's filter OFF this long after fan-out
/// registration, so a path that dies right after registering still has a
/// live relay copy. Its length is a bandwidth/latency trade, not a
/// correctness knob.
const SWITCH_OVERLAP: Duration = Duration::from_millis(3000);
/// STATE re-assert cadence while active (design §4).
const STATE_REASSERT: Duration = Duration::from_secs(30);
/// ACK cadence while active (design §4: throttled, loss-tolerant).
const ACK_EVERY: Duration = Duration::from_millis(200);
/// Grant-lease lifetime (#210 §5.6). Armed when omts's lease notice precedes
/// a SIGNAL, renewed by `lease_ok` replies (anchored to the REQUEST time —
/// a delayed reply never buys a fresh full TTL) and torn down the moment it
/// lapses, whatever omts's own revocation path is doing. This is the
/// backstop that keeps a viewer whose conn died from outliving its grant
/// even when every omts→omtc control frame is lost.
const LEASE_TTL: Duration = Duration::from_secs(120);
/// lease_check cadence while a leased channel is active (4 checks per TTL:
/// three lost replies still leave one renewal inside the window).
const LEASE_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// A lease_check with no reply inside this window counts as unanswered —
/// the request slot frees so the next beat can retry, but the lease itself
/// is only renewed by an actual reply.
const LEASE_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// omtc-local view of one viewer's grant lease (§5.6). Keyed by
/// (session, viewer) in `Inner::leases` — it spans negotiation attempts
/// (a supersede must NOT reset the clock) and dies with the channel.
struct LeaseState {
    expires_at: std::time::Instant,
    /// Some(t_request) while a lease_check is unanswered.
    in_flight_since: Option<std::time::Instant>,
}

/// What `lease_tick` decided for a leased viewer.
enum LeaseAction {
    /// Lease lapsed — the channel must be torn down.
    Expired,
    /// A revalidation is in flight and not yet timed out.
    Wait,
    /// Send (or re-send) the lease_check.
    Check,
}

struct Viewer {
    /// Fan-out queue into the viewer's send task. Absent entry in `inner`
    /// ⇒ relay-only (fan-out is a no-op).
    queue: mpsc::Sender<Vec<u8>>,
    /// The registering attempt's generation (r3 fix round): lets the
    /// write-pump's full-queue demotion verify it is tearing down the
    /// attempt it snapshot, not a superseding winner.
    generation: u64,
}

/// Batch 3b (§5.1): in-flight cap per (stream, viewer), byte-accurate. The
/// holder output credits keep the real producer under this; the cap is the
/// hard bound — tripping it keeps the frame in the log (never dropped) and
/// falls the viewer back to relay, where the log replays loss-free.
pub(crate) const DL_CAP_BYTES: usize = 2 * 1024 * 1024;
/// Batch 3b (§5.1): a 3b viewer whose contiguous watermark has not advanced
/// for this long while its channel is open stops being trusted to drain its
/// log — it falls back to relay (log retained) instead of pinning memory.
/// Tightened from 5 s → 3.5 s (with 1 s watchdog resolution) to cut worst-case
/// cellular stall failover from ~10 s down to ~3.5–4.5 s.
const DL_STALL: Duration = Duration::from_millis(3500);
const DL_STALL_MEMORY: Duration = Duration::from_secs(120);

struct DownlinkBackoff {
    last_stall: std::time::Instant,
    level: u8,
    timely_acks: u8,
}

impl DownlinkBackoff {
    fn minimum_deadline(&self) -> Duration {
        Duration::from_secs(4 + 2 * u64::from(self.level))
    }
}

/// One retained downlink frame: the encoded ciphertext (shared across
/// viewers of the same frame) with the seq parsed from its header.
struct FrameRef {
    seq: u64,
    // Read by the barrier replay (step 4); retained from the moment of
    // admission so the log is already the loss-free source of truth.
    #[allow(dead_code)]
    bytes: std::sync::Arc<[u8]>,
    len: usize,
}

/// Per-viewer downlink unacked log (batch 3b §5.1). Only 3b-negotiated
/// viewers get one — a legacy viewer never acks, so its log could only
/// grow. Survives a path fallback (replays from it); cleared when the
/// viewer's WS/E2E identity ends (revoke / reset / teardown).
struct DownlinkState {
    /// Contiguous watermark the viewer offered at negotiation: seqs ≤ base
    /// reached it before this channel existed.
    base: u64,
    /// Highest contiguous confirmed seq (None = nothing confirmed on this
    /// channel yet; the first ack must be ≥ base).
    acked: Option<u64>,
    /// Highest seq admitted so far — bounds a legal ack (§5.1: an ack
    /// beyond what was actually sent is rejected, not trusted).
    sent_high: u64,
    unacked_bytes: usize,
    log: VecDeque<FrameRef>,
    /// Last ACK progress while the log contains outstanding frames.
    progress: std::time::Instant,
    ack_timing: Option<(f64, f64)>,
    /// Set when the viewer fell back with frames still unacked: the log is
    /// the replay source onto the relay (§5.1 barrier). Drained ONLY by the
    /// write pump at the viewer's own barrier STATE (take_replays_for) —
    /// never at demote time (codex round 7: a partial FIFO flush interleaves
    /// the replay with the STATE and desyncs the viewer's frontier; the log
    /// stays whole until the barrier crosses the wire). New frames that
    /// arrive mid-barrier append here too, so the pump's direct relay copy
    /// racing the barrier can never strand a frame on the filtered side.
    replay_pending: bool,
    /// Set once the pump consumed the `__barrier` FIFO marker enqueued by
    /// `register_open`: the NEXT STATE(active) for this viewer is the
    /// re-open's own (not a stale periodic re-assert) and may drain the log
    /// right before it re-arms omts's filter. Cleared at every demote — a
    /// new barrier invalidates any arming left over from an earlier
    /// transition (codex round 8 finding 1).
    barrier_armed: bool,
    /// Proof that the last STATE forwarded on the wire for this viewer was
    /// a fallback — i.e. omts is CURRENTLY un-filtering it. The write pump
    /// maintains it (`note_state_forwarded`); an Active-kind drain requires
    /// it, because a residual replayed before a filter flip that never
    /// happened is dropped at omts (codex round 8 finding 2). A fresh entry
    /// starts false: no state crossed yet, nothing is proven.
    unfiltered: bool,
    /// Set when the barrier STATE(fallback) itself failed to enqueue (FIFO
    /// full): the WRITE PUMP synthesizes and processes it at its loop top
    /// (`take_next_pending_barrier_state`) — no FIFO slot needed — because
    /// that STATE is the only drain trigger for `replay_pending` (round-9
    /// finding 3, mechanism from round 10).
    state_pending: bool,
}

/// Which barrier STATE the write pump just popped — selects the drain rule
/// in `take_replays_for`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarrierKind {
    /// STATE(fallback): un-filters the viewer first — residual drains AFTER
    /// the STATE. Any outbound fallback for the viewer qualifies.
    Fallback,
    /// STATE(active): re-arms omts's filter — residual drains BEFORE the
    /// STATE, and only when the open's `__barrier` marker armed it (a stale
    /// periodic re-assert never drains).
    Active,
}

fn fallback_state_msg(session_id: &str, viewer: u32) -> TerminalMessage {
    TerminalMessage {
        msg_type: "p2p_state".into(),
        session_id: session_id.to_string(),
        sender_id: viewer,
        status: "fallback".to_string(),
        ..Default::default()
    }
}

/// One registry entry per (session, viewer) negotiation attempt (#210 S4):
/// reserved atomically under the `inner` lock BEFORE any expensive
/// negotiation work (STUN resolve, endpoint construction), so concurrent
/// SIGNALs cannot exceed the session cap, and generation-tagged so a
/// superseded attempt's async stages can detect they lost the slot and
/// abandon without touching shared state.
struct AttemptSlot {
    generation: u64,
    /// Task abort handles, attached at spawn time — a negotiating viewer
    /// (SIGNAL answered, channel not yet Open) must be killable by
    /// revoke/reset too, and `sessions` only gains entries at Open.
    /// Removed by whichever of teardown / normal task exit runs first
    /// (idempotent).
    handles: Vec<tokio::task::AbortHandle>,
}

struct Inner {
    /// (session_id, viewer) → attempt slot.
    live: HashMap<(String, u32), AttemptSlot>,
    /// session_id → viewer sender_id → fan-out handle. Only Open channels
    /// appear here; torn down on channel death, revoke, or transport reset.
    sessions: HashMap<String, HashMap<u32, Viewer>>,
    /// (session_id, viewer) → grant lease for viewers omts has put under
    /// lease discipline (§5.6). Empty for legacy omts.
    leases: HashMap<(String, u32), LeaseState>,
    /// Epochs that have EVER been armed with the lease regime (r3 #2/#6):
    /// capability marker, deliberately separate from the lease record.
    /// An expired-then-swept lease must NOT make the gates fall back to
    /// legacy-allow — the epoch stays "capable" until the transport dies
    /// (reset) or a fresh `lease` notice re-arms it.
    lease_capable: std::collections::HashSet<(String, u32)>,
    /// (session_id, viewer) → presence marker for one REAL in-flight
    /// preparation (the uncancellable DNS/Endpoint stage). Deliberately NOT
    /// generation-bound and NOT cleared by reset (r3 #5 final): the socket
    /// work outlives the epoch that started it, so the cap must keep
    /// counting it until the guard's Drop at actual completion.
    preps: HashMap<(String, u32), ()>,
    /// Batch 3b: the viewer's offered contiguous downlink watermark,
    /// recorded when its SIGNAL offer carries `downlink_acked` and consumed
    /// (or dropped) at channel Open — a superseding offer overwrites.
    pending_3b: HashMap<(String, u32), u64>,
    /// Batch 3b codex round 2: (session, viewer) pairs whose SIGNAL answer
    /// accepted the downlink-3b capability. Independent of the unacked-log
    /// map, whose entries are created at Open and dropped when a fallback
    /// replay drains — the capability must drive the boundary/attestation
    /// producer through BOTH of those windows. Cleared only at identity end
    /// (teardown / reset).
    negotiated_3b: std::collections::HashSet<(String, u32)>,
    /// Batch 3b (§5.1): per-viewer downlink unacked log. Key exists ⟺ the
    /// viewer negotiated 3b. The write pump owns log-body mutations; ack
    /// arrivals only advance the watermark and drain the confirmed prefix.
    downlink: HashMap<(String, u32), DownlinkState>,
    // The replay barrier may drop the log before the same viewer reopens.
    downlink_backoff: HashMap<(String, u32), DownlinkBackoff>,
}

pub struct P2pRuntime {
    tx: mpsc::Sender<TerminalMessage>,
    inject_tx: mpsc::Sender<P2pInbound>,
    key_store: std::sync::Arc<std::sync::Mutex<crate::e2e_crypto::SessionKeyStore>>,
    inner: std::sync::Mutex<Inner>,
    /// Generation source for `AttemptSlot` tags (#210 S4).
    generations: std::sync::atomic::AtomicU64,
    /// The §5.6 lease watchdog is a ONE-shot std thread per runtime
    /// (r3 #6); this flag keeps arm_lease idempotent about starting it.
    watchdog_started: std::sync::atomic::AtomicBool,
    /// Config opt-out (#208 §5): false → every viewer SIGNAL gets an
    /// immediate empty-blob refusal (the viewer's `p2p_signal_in` fails and
    /// it falls back to the relay) instead of answering and punching.
    enabled: std::sync::atomic::AtomicBool,
    stun_domain: std::sync::OnceLock<String>,
    /// Batch 3b (codex round 9): SOME viewer entry carries a barrier
    /// STATE(fallback) that hit a full FIFO and still waits for the write
    /// pump to synthesize and process it at its loop top — the pump is the
    /// processor, so no FIFO slot can starve the barrier. Deliberately a
    /// conservative flag, not a count: entries can vanish
    /// (reset/revoke/drain) while pending, and
    /// `take_next_pending_barrier_state` re-scans and CLEARS the flag when
    /// no waiter remains, so bookkeeping drift self-heals.
    barrier_state_waiting: std::sync::atomic::AtomicBool,
    /// Inbound-driven ack throttle (verify10 P2-2): the periodic ack
    /// tick rides the P2P channel's event task, which only runs while
    /// the channel lives and is registered. When traffic falls back to
    /// the relay, inbound frames keep arriving but no tick fires — so
    /// every dispatched encrypted frame nudges an ack from the relay
    /// path too, rate-limited here (per (session, viewer)) so a frame
    /// flood cannot become an ack flood.
    ack_throttle: std::sync::Mutex<std::collections::HashMap<(String, u32), std::time::Instant>>,
    /// Signaled whenever downlink unacked bytes drain (ACK arrival) or a viewer
    /// leaves P2P, so bulk producers (file downloads) pace cleanly to the P2P
    /// window instead of overflowing `DL_CAP_BYTES` and demoting to relay.
    downlink_headroom: std::sync::Arc<tokio::sync::Notify>,
}

impl P2pRuntime {
    pub fn new(
        tx: mpsc::Sender<TerminalMessage>,
        key_store: std::sync::Arc<std::sync::Mutex<crate::e2e_crypto::SessionKeyStore>>,
    ) -> (Self, mpsc::Receiver<P2pInbound>) {
        // Bounded: the read loop drains promptly; a full channel means the
        // read loop is gone (reconnect) — dropping ciphertext then is right.
        let (inject_tx, inject_rx) = mpsc::channel::<P2pInbound>(1024);
        (
            Self {
                tx,
                inject_tx,
                key_store,
                inner: std::sync::Mutex::new(Inner {
                    live: HashMap::new(),
                    sessions: HashMap::new(),
                    leases: HashMap::new(),
                    lease_capable: std::collections::HashSet::new(),
                    preps: HashMap::new(),
                    pending_3b: HashMap::new(),
                    negotiated_3b: std::collections::HashSet::new(),
                    downlink: HashMap::new(),
                    downlink_backoff: HashMap::new(),
                }),
                generations: std::sync::atomic::AtomicU64::new(1),
                watchdog_started: std::sync::atomic::AtomicBool::new(false),
                enabled: std::sync::atomic::AtomicBool::new(true),
                stun_domain: std::sync::OnceLock::new(),
                barrier_state_waiting: std::sync::atomic::AtomicBool::new(false),
                ack_throttle: std::sync::Mutex::new(std::collections::HashMap::new()),
                downlink_headroom: std::sync::Arc::new(tokio::sync::Notify::new()),
            },
            inject_rx,
        )
    }

    /// Config opt-out (§5): false refuses every SIGNAL. Takes effect
    /// immediately on running transports; no restart needed.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn set_stun_domain(&self, domain: String) {
        let _ = self.stun_domain.set(domain);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Refuse a SIGNAL attempt: echo the frame shape with an EMPTY blob (the
    /// req_id MUST be echoed for omts's attempt routing). The viewer's
    /// `p2p_signal_in` fails to decode it and falls back to the relay at
    /// once — no 15 s negotiate timeout, no ICE churn.
    async fn refuse_signal(&self, session_id: &str, viewer: u32, attempt: u32, req_id: String) {
        let reply = TerminalMessage {
            msg_type: "p2p_signal".into(),
            session_id: session_id.to_string(),
            sender_id: viewer,
            attempt,
            req_id,
            data: String::new(),
            ..Default::default()
        };
        if let Err(e) = self.tx.send(reply).await {
            tracing::debug!("p2p refuse reply dropped (outgoing closed): {}", e);
        }
    }

    /// Synchronously reserve this viewer's negotiation slot — called by the
    /// read loop BEFORE the SIGNAL task is spawned (#210 S4/r3): a revoke or
    /// reset that lands between spawn and the task's first poll now finds a
    /// slot to invalidate, so a channel can never be established after
    /// revocation. Enforces the session cap and one in-flight preparation
    /// per viewer (each superseded generation still runs its current
    /// DNS/Endpoint stage to completion — uncancellable spawn_blocking — so
    /// a SIGNAL flood must not stack them). Returns None when the SIGNAL
    /// must be dropped without a task.
    pub fn reserve_attempt(&self, session_id: &str, viewer: u32) -> Option<u64> {
        if session_id.is_empty() || viewer == 0 {
            return None;
        }
        let mut inner = self.inner.lock().unwrap();
        let supersede = inner.live.contains_key(&(session_id.to_string(), viewer));
        // r3 #1: an OPEN channel is never renegotiated over SIGNAL — the
        // viewer tears down (fallback) and re-grants first. Accepting a
        // second negotiation for a registered viewer would let a peer
        // graft its Endpoint onto that viewer's identity.
        if inner
            .sessions
            .get(session_id)
            .is_some_and(|viewers| viewers.contains_key(&viewer))
        {
            tracing::warn!(
                session_id = %session_id,
                viewer,
                "p2p signal: viewer channel already open — refusing renegotiation"
            );
            return None;
        }
        // r3 #6 (fix round): a SIGNAL for a lease-disciplined viewer whose
        // deadline already passed is refused right here — the notice that
        // precedes a legitimate SIGNAL always re-arms the lease first, so
        // an unfresh lease at reserve time means the SIGNAL outran (or
        // lacked) its notice.
        if !Self::lease_alive(&inner, session_id, viewer) {
            tracing::info!(
                session_id = %session_id,
                viewer,
                "p2p signal: grant lease lapsed — dropping attempt"
            );
            return None;
        }
        if inner.preps.contains_key(&(session_id.to_string(), viewer)) {
            tracing::debug!(
                session_id = %session_id,
                viewer,
                "p2p signal: preparation already in flight — dropping attempt"
            );
            return None;
        }
        // r3 #5 (fix round): the session cap counts DISTINCT viewers with a
        // live slot or a real in-flight preparation — a negotiating viewer
        // holds one of each, so summing the maps double-counted it.
        if !supersede {
            let mut in_flight: std::collections::HashSet<u32> = inner
                .live
                .keys()
                .filter(|(s, _)| s == session_id)
                .map(|(_, v)| *v)
                .collect();
            in_flight.extend(
                inner
                    .preps
                    .keys()
                    .filter(|(s, _)| s == session_id)
                    .map(|(_, v)| *v),
            );
            if in_flight.len() >= MAX_ENDPOINTS_PER_SESSION {
                tracing::warn!(
                    session_id = %session_id,
                    viewer,
                    "p2p signal: session endpoint cap reached — dropping attempt"
                );
                return None;
            }
        }
        // Supersede: abort the previous attempt's tasks, drop its fan-out
        // registration, and take the slot. Its in-flight stages observe the
        // generation change and abandon quietly.
        if let Some(old) = inner.live.remove(&(session_id.to_string(), viewer)) {
            for h in old.handles {
                h.abort();
            }
            if let Some(viewers) = inner.sessions.get_mut(session_id) {
                viewers.remove(&viewer);
                if viewers.is_empty() {
                    inner.sessions.remove(session_id);
                }
            }
        }
        let generation = self
            .generations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        inner.live.insert(
            (session_id.to_string(), viewer),
            AttemptSlot {
                generation,
                handles: Vec::new(),
            },
        );
        // Real-resource bookkeeping (r3 #5 final): the presence marker is
        // NOT generation-bound and survives reset — the uncancellable
        // DNS/Endpoint work outlives the epoch that started it, and the
        // guard's Drop (at actual completion) is what releases it.
        inner
            .preps
            .entry((session_id.to_string(), viewer))
            .or_insert(());
        Some(generation)
    }

    /// Handle an incoming (decrypted) viewer SIGNAL. `blob` is the raw
    /// `P2pSignalBody.blob` bytes; `viewer` is the frame's `sender_id`;
    /// `req_id` is the plaintext attempt correlation id omts uses to route
    /// our reply back to the originating conn — it MUST be echoed.
    /// `generation` comes from `reserve_attempt` (called by the read loop
    /// before this task was spawned); the attempt pipeline keeps checking
    /// it at every await handoff and abandons quietly once stale.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_signal(
        self: &std::sync::Arc<Self>,
        session_id: String,
        viewer: u32,
        attempt: u32,
        req_id: String,
        blob: Vec<u8>,
        generation: u64,
    ) {
        // Releases the reservation and the prep budget on every exit path
        // (review r3 #5); `defuse` keeps the slot for the successful spawn.
        struct AttemptGuard {
            runtime: std::sync::Arc<P2pRuntime>,
            session_id: String,
            viewer: u32,
            generation: u64,
            defused: bool,
        }
        impl Drop for AttemptGuard {
            fn drop(&mut self) {
                {
                    let mut inner = self.runtime.inner.lock().unwrap();
                    // The prep presence marker tracks the REAL resource:
                    // removed only at actual completion, whatever
                    // supersede/reset did to the generations in between
                    // (r3 #5 final).
                    inner.preps.remove(&(self.session_id.clone(), self.viewer));
                }
                if !self.defused {
                    self.runtime.release_slot_if_current(
                        &self.session_id,
                        self.viewer,
                        self.generation,
                    );
                }
            }
        }
        let mut guard = AttemptGuard {
            runtime: self.clone(),
            session_id: session_id.clone(),
            viewer,
            generation,
            defused: false,
        };

        if session_id.is_empty() || viewer == 0 {
            return;
        }
        if !self.enabled() {
            tracing::info!(
                session_id = %session_id,
                viewer,
                "p2p disabled by config — refusing SIGNAL"
            );
            self.refuse_signal(&session_id, viewer, attempt, req_id)
                .await;
            return;
        }
        let remote: SignalBlob = match omt_p2p::signal::decode(&blob) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    session_id = %session_id,
                    viewer,
                    error = %e,
                    "p2p signal: dropping undecodable blob"
                );
                return;
            }
        };
        // Batch 3b capability (§5.1): the viewer's offer carries its
        // contiguous downlink watermark. Record it for the Open that seeds
        // the unacked log, and answer with our acceptance — the offer and
        // answer both ride the E2E-encrypted blob, omts sees nothing. A
        // legacy offer (field absent) keeps today's always-WS-copy model.
        let downlink_3b = remote.downlink_acked.is_some();
        // Relay-first switch dwell (2026-11-22): the viewer asks us to prove
        // the direct path before omts starts filtering the relay. Echo the
        // clamped value — the viewer delays its own switch ONLY when the ack
        // is present (a legacy omtc switches at Open, so a one-sided dwell
        // would open a no-output hole).
        let switch_dwell = Duration::from_millis(
            remote
                .switch_dwell_ms
                .unwrap_or(0)
                .min(SWITCH_DWELL_MAX.as_millis() as u32) as u64,
        );
        // Codex round 3 + 4: the capability markers are recorded only once
        // the attempt is known to still own its slot, and the check and the
        // insert share ONE critical section — two separate locks let a
        // concurrent revoke slip between them and the superseded task
        // re-insert markers nothing would ever clean up.
        if let Some(offered) = remote.downlink_acked {
            let mut inner = self.inner.lock().unwrap();
            if !Self::generation_is_current_inner(&inner, &session_id, viewer, generation) {
                return;
            }
            inner
                .pending_3b
                .insert((session_id.to_string(), viewer), offered);
            inner.negotiated_3b.insert((session_id.to_string(), viewer));
        } else if !self.generation_is_current(&session_id, viewer, generation) {
            return;
        }

        // The viewer's blob carries the omts STUN endpoint (from its grant)
        // so we can gather our own srflx candidate. Hostname hints resolve
        // like on the viewer side (review m6: parse() silently dropped them,
        // leaving the answerer host-only while the viewer had a srflx).
        let discovered = match self.stun_domain.get() {
            Some(domain) => crate::stun_discovery::resolve(domain).await.inspect_err(|error| {
                tracing::warn!(%domain, %error, "STUN TXT discovery failed");
            }).ok(),
            None => None,
        };
        let stun = match (discovered, remote.stun_hint.as_deref()) {
            (Some(address), _) => Some(address),
            (None, Some(raw)) if !raw.is_empty() => omt_p2p::endpoint::resolve_stun_addr(raw).await.ok(),
            _ => None,
        };
        // r3 #3/#5: the DNS stage is uncancellable (spawn_blocking inside
        // omt-p2p) — the earliest point a superseded attempt can stop is
        // here, before any socket is bound.
        if !self.generation_is_current(&session_id, viewer, generation) {
            return;
        }
        let cfg = EndpointConfig {
            stun_server: stun,
            ..Default::default()
        };

        let (endpoint, handle) = match Endpoint::new(Role::Answering, cfg).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    session_id = %session_id,
                    viewer,
                    error = %e,
                    "p2p signal: endpoint creation failed"
                );
                return;
            }
        };
        // Every await boundary re-checks the slot generation (#210 S4): a
        // superseding SIGNAL (same viewer) or a revoke/reset invalidates our
        // reservation and this attempt must abandon without replying,
        // registering, or tearing down the winner.
        if !self.generation_is_current(&session_id, viewer, generation) {
            return;
        }
        if let Err(e) = endpoint.apply_remote(remote).await {
            self.release_slot_if_current(&session_id, viewer, generation);
            tracing::warn!(
                session_id = %session_id,
                viewer,
                error = %e,
                "p2p signal: applying remote blob failed"
            );
            return;
        }
        if !self.generation_is_current(&session_id, viewer, generation) {
            return;
        }
        let mut reply_blob = endpoint.local_blob.clone();
        reply_blob.stun_hint = None; // answerer never hints
        if !switch_dwell.is_zero() {
            reply_blob.switch_dwell_ack_ms = Some(switch_dwell.as_millis() as u32);
        }
        if downlink_3b {
            reply_blob.downlink_3b = Some(true);
            // Codex round 3: hand the viewer a negotiated base for its
            // watermark — "everything below this you already have". Codex
            // round 5: a viewer with an OUTSTANDING unacked log (re-offering
            // after a fallback) must NOT be told send_seq — its backlog sits
            // between the confirmed frontier and send_seq and would be
            // skipped by the seed forever. Its true frontier is what it last
            // confirmed (the log's base when nothing confirmed yet). A fresh
            // viewer (no log) genuinely has the whole relay/snapshot history
            // below our next send seq, and anything it consumes between this
            // answer and its Open is floored by its own lastSeen (omta side).
            let inner = self.inner.lock().unwrap();
            reply_blob.downlink_base = match inner.downlink.get(&(session_id.to_string(), viewer)) {
                Some(st) => Some(st.acked.unwrap_or(st.base)),
                None => self
                    .key_store
                    .lock()
                    .unwrap()
                    .get(&session_id)
                    .map(|e| e.send_seq),
            };
        }
        let reply = TerminalMessage {
            msg_type: "p2p_signal".into(),
            session_id: session_id.clone(),
            sender_id: viewer,
            attempt,
            req_id,
            data: {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD
                    .encode(omt_p2p::signal::encode(&reply_blob))
            },
            ..Default::default()
        };
        // Reply with our blob on the same attempt. Encrypted (Class A data
        // plane) via the normal outgoing path. The OWNERSHIP CHECK and the
        // enqueue are one critical section (final r3 #3): `try_send` is
        // sync, so no stale reply can linger past a supersede — and a full
        // outgoing queue cannot park this task (the viewer's negotiate
        // timeout handles a lost reply).
        {
            let inner = self.inner.lock().unwrap();
            let ours = inner
                .live
                .get(&(session_id.to_string(), viewer))
                .is_some_and(|s| s.generation == generation);
            if !ours {
                return;
            }
            if let Err(e) = self.tx.try_send(reply) {
                tracing::debug!("p2p signal reply dropped (outgoing busy/closed): {}", e);
            }
        }

        // §5.4 resource cap + per-viewer mutual exclusion are now enforced
        // by the atomic slot reservation (reserve_attempt, #210 S4).

        self.spawn_viewer(
            session_id,
            viewer,
            attempt,
            endpoint,
            handle,
            generation,
            switch_dwell,
        );
        // Success: the slot stays (spawn_viewer attached the task handles).
        guard.defused = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_viewer(
        self: &std::sync::Arc<Self>,
        session_id: String,
        viewer: u32,
        attempt: u32,
        endpoint: Endpoint,
        handle: PathHandle,
        generation: u64,
        switch_dwell: Duration,
    ) {
        let (queue_tx, queue_rx) = mpsc::channel::<Vec<u8>>(VIEWER_QUEUE_FRAMES);

        /// Await a deadline, or never when none is pending (select arm).
        async fn wait_until(deadline: Option<std::time::Instant>) {
            match deadline {
                Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
                None => std::future::pending::<()>().await,
            }
        }

        // Registration happens at channel Open — not before: until then the
        // viewer is still on relay and must keep receiving the WS copies
        // unfiltered (our STATE(active) is what makes omts filter).
        let sid_for_open = session_id.clone();
        let sid_for_send = session_id.clone();
        let sid_for_events = session_id.clone();
        let runtime_for_send = self.clone();
        let runtime_for_events = self.clone();

        // Send task: drains the fan-out queue into the channel. Send errors
        // (backlog over cap, task gone) demote the viewer to relay.
        let send_endpoint = endpoint.clone();
        let send_task = tokio::spawn(async move {
            let mut queue = queue_rx;
            while let Some(frame) = queue.recv().await {
                if let Err(e) = send_endpoint.send_frame(frame).await {
                    tracing::info!(
                        session_id = %sid_for_send,
                        viewer,
                        error = %e,
                        "p2p viewer send failed — demoting to relay"
                    );
                    // Generation-checked (r3 #3): a stale attempt's send
                    // failure must not tear down the superseding attempt.
                    runtime_for_send.demote_generation(&sid_for_send, viewer, generation);
                    break;
                }
            }
        });

        // Event task: Open → register + STATE(active); Frame → inject into
        // the read loop; Failed → teardown + STATE(fallback); periodic
        // STATE re-assert + throttled ACK + grant-lease beat (§5.6).
        let event_endpoint = endpoint.clone();
        let event_task = tokio::spawn(async move {
            let mut handle = handle;
            let mut registered = false;
            let mut active = false;
            // Relay-first dwell (2026-11-22): Open no longer flips anything.
            // register_at gates fan-out (the viewer starts accepting channel
            // frames at Open+dwell), active_at gates STATE(active) (omts
            // starts filtering relay only then). A path that dies in either
            // window never flips omts's filter — no black hole.
            let mut register_at: Option<std::time::Instant> = None;
            let mut active_at: Option<std::time::Instant> = None;
            let mut state_tick = tokio::time::interval(STATE_REASSERT);
            let mut ack_tick = tokio::time::interval(ACK_EVERY);
            let mut lease_tick = tokio::time::interval(LEASE_CHECK_INTERVAL);
            state_tick.reset(); // first tick completes immediately; consumed below
            ack_tick.reset();
            lease_tick.reset();
            loop {
                tokio::select! {
                    ev = handle.next() => {
                        match ev {
                            Some(PathEvent::Open) => {
                                let transport = event_endpoint
                                    .active_transport()
                                    .map(|t| t.as_str())
                                    .unwrap_or("unknown");
                                if switch_dwell.is_zero() {
                                    tracing::info!(
                                        session_id = %sid_for_events,
                                        viewer,
                                        attempt,
                                        transport,
                                        "p2p channel open — switching viewer data path"
                                    );
                                    // Generation-checked (r3 #3): a stale
                                    // attempt's Open must not register a fan-out
                                    // target over the winner's slot — and an
                                    // Open on an already-revoked slot must not
                                    // resurrect anything.
                                    if runtime_for_events.register_open(
                                        &sid_for_events,
                                        viewer,
                                        Viewer { queue: queue_tx.clone(), generation },
                                        generation,
                                    ) {
                                        registered = true;
                                        active = true;
                                        // r3 #3 (fix round): the active
                                        // publication is generation-gated too —
                                        // a revoke landing between the register
                                        // decision and the send must win.
                                        runtime_for_events.send_state_gated(
                                            &sid_for_events,
                                            viewer,
                                            true,
                                            generation,
                                        );
                                    } else {
                                        break;
                                    }
                                } else {
                                    tracing::info!(
                                        session_id = %sid_for_events,
                                        viewer,
                                        attempt,
                                        transport,
                                        dwell_ms = switch_dwell.as_millis() as u64,
                                        "p2p channel open — relay-first dwell before switching"
                                    );
                                    register_at = Some(
                                        std::time::Instant::now()
                                            + switch_dwell
                                            + SWITCH_DWELL_MARGIN,
                                    );
                                }
                            }
                            Some(PathEvent::Frame(bytes)) => {
                                // Ciphertext omt frame from the viewer — the
                                // read loop gates it against this channel's
                                // (session, viewer) binding, this attempt's
                                // generation, and then runs the same
                                // decrypt/dispatch path as a WS binary frame
                                // (§5.2: two producers, atomic check+commit
                                // under the key-store lock).
                                let inbound = P2pInbound {
                                    bytes,
                                    session_id: sid_for_events.clone(),
                                    viewer,
                                    generation,
                                };
                                if let Err(e) = runtime_for_events.inject_tx.send(inbound).await {
                                    tracing::debug!(
                                        session_id = %sid_for_events,
                                        viewer,
                                        error = %e,
                                        "p2p frame inject dropped (read loop gone)"
                                    );
                                }
                            }
                            Some(PathEvent::Failed(reason)) => {
                                tracing::info!(
                                    session_id = %sid_for_events,
                                    viewer,
                                    reason = %reason,
                                    "p2p path failed — falling back to relay"
                                );
                                break;
                            }
                            None => {
                                tracing::debug!(
                                    session_id = %sid_for_events,
                                    viewer,
                                    "p2p driver exited"
                                );
                                break;
                            }
                        }
                    }
                    _ = wait_until(if registered { None } else { register_at }) => {
                        let now = std::time::Instant::now();
                        if register_at.is_some_and(|d| now >= d) {
                            if runtime_for_events.register_open(
                                &sid_for_events,
                                viewer,
                                Viewer { queue: queue_tx.clone(), generation },
                                generation,
                            ) {
                                registered = true;
                                active_at = Some(now + SWITCH_OVERLAP);
                                tracing::info!(
                                    session_id = %sid_for_events,
                                    viewer,
                                    overlap_ms = SWITCH_OVERLAP.as_millis() as u64,
                                    "p2p dwell elapsed — fan-out registered, relay overlap running"
                                );
                            } else {
                                break;
                            }
                        }
                    }
                    _ = wait_until(if registered && !active { active_at } else { None }) => {
                        let now = std::time::Instant::now();
                        if active_at.is_some_and(|d| now >= d) {
                            // r3 #3 (fix round): a superseded task's active
                            // must never publish over the winner.
                            runtime_for_events.send_state_gated(
                                &sid_for_events,
                                viewer,
                                true,
                                generation,
                            );
                            active = true;
                            tracing::info!(
                                session_id = %sid_for_events,
                                viewer,
                                "p2p relay overlap elapsed — viewer switched to direct"
                            );
                        }
                    }
                    _ = state_tick.tick() => {
                        if active {
                            // r3 #3 (fix round): a superseded task's re-assert
                            // must never publish active over the winner.
                            runtime_for_events.send_state_gated(
                                &sid_for_events,
                                viewer,
                                true,
                                generation,
                            );
                        }
                    }
                    _ = ack_tick.tick() => {
                        if registered {
                            // verify12 P2-8: the periodic tick goes
                            // through the SHARED throttle (like the WS
                            // sweep and the inbound nudge) — one send
                            // arbiter for all drivers, no back-to-back
                            // duplicates in either order.
                            runtime_for_events
                                .send_ack_throttled(&sid_for_events, viewer);
                        }
                    }
                    _ = lease_tick.tick() => {
                        if registered {
                            // §5.6: expired lease tears the channel (and
                            // with it this task, via teardown's abort).
                            runtime_for_events.lease_tick(&sid_for_events, viewer);
                        }
                    }
                }
            }
            let _ = registered;
            // r3 #3: the exit path is generation-gated as a whole — a
            // superseded/revoked attempt must not unregister the winner's
            // fan-out entry or author a misleading STATE(fallback).
            runtime_for_events.attempt_exit(&sid_for_open, viewer, generation, registered);
        });

        // Live registry at SPAWN time (review B2): revoke/reset must reach
        // a negotiating viewer too — `sessions` only gains the Open ones.
        // Generation-checked (#210 S4): if the attempt was superseded or
        // revoked while it negotiated, the slot belongs to someone else —
        // drop this endpoint's tasks instead of overwriting the winner.
        let mut inner = self.inner.lock().unwrap();
        match inner.live.get_mut(&(session_id.clone(), viewer)) {
            Some(slot) if slot.generation == generation => {
                slot.handles = vec![send_task.abort_handle(), event_task.abort_handle()];
            }
            _ => {
                send_task.abort();
                event_task.abort();
            }
        }
    }

    // ── write-pump fan-out ─────────────────────────────────

    /// Batch 3b (§5.1 barrier): collect ONE viewer's retained log for
    /// replay onto the relay. The write pump calls this ONLY at the
    /// viewer's own barrier STATE, bound to that STATE's kind —
    /// STATE(fallback) drains after un-filtering the viewer (always safe:
    /// the fallback itself flips omts's filter before the residual);
    /// STATE(active) drains only when BOTH (a) the open's `__barrier`
    /// marker armed the entry (an in-flight periodic re-assert must not
    /// steal the residual) AND (b) the last STATE forwarded on the wire was
    /// a fallback (`unfiltered` — codex round 8 finding 2: a residual
    /// replayed before a filter flip that never happened is dropped at
    /// omts). The residual is never partially flushed onto the FIFO, so
    /// what drains here is always the whole ascending log. A fully-drained
    /// log for a viewer off the fan list drops the entry.
    pub(crate) fn take_replays_for(
        &self,
        session_id: &str,
        viewer: u32,
        kind: BarrierKind,
    ) -> Vec<Vec<u8>> {
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), viewer);
        let allowed = match kind {
            BarrierKind::Fallback => true,
            BarrierKind::Active => inner
                .downlink
                .get(&key)
                .is_some_and(|st| st.barrier_armed && st.unfiltered),
        };
        let (replays, emptied) = {
            let Some(st) = inner.downlink.get_mut(&key) else {
                return Vec::new();
            };
            if !allowed || !st.replay_pending {
                return Vec::new();
            }
            let mut replays: Vec<Vec<u8>> = Vec::new();
            while let Some(front) = st.log.front() {
                replays.push(front.bytes.to_vec());
                st.unacked_bytes = st.unacked_bytes.saturating_sub(front.len);
                st.log.pop_front();
            }
            st.replay_pending = false;
            st.barrier_armed = false;
            let emptied = st.log.is_empty();
            (replays, emptied)
        };
        let viewer_gone = inner
            .sessions
            .get(session_id)
            .is_none_or(|m| !m.contains_key(&viewer));
        if viewer_gone && emptied {
            inner.downlink.remove(&key);
        }
        replays
    }

    /// F5/impl-review R4 (issue #15): a barrier replay whose WS send
    /// failed partway hands its UNSNT frames back. They re-enter the log
    /// (front, in order — frames admitted since the take sit behind them)
    /// and re-arm `replay_pending`, so the next barrier STATE redrains the
    /// whole tail; omts's filter position is irrelevant to the viewer's
    /// own receipt (identical ciphertext duplicates are watermark-dropped
    /// on the other side). Low-frequency path: the seq is re-decoded from
    /// the bytes exactly like `fan_out` does.
    pub(crate) fn restore_replays_for(&self, session_id: &str, viewer: u32, unsent: Vec<Vec<u8>>) {
        if unsent.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), viewer);
        let st = inner.downlink.entry(key).or_insert_with(|| DownlinkState {
            ack_timing: None,
            base: 0,
            acked: None,
            sent_high: 0,
            unacked_bytes: 0,
            log: VecDeque::new(),
            progress: std::time::Instant::now(),
            replay_pending: false,
            barrier_armed: false,
            unfiltered: true,
            state_pending: false,
        });
        for raw in unsent.into_iter().rev() {
            let seq = omt_common::proto::decode_frame(&raw)
                .map(|(h, _)| h.seq)
                .unwrap_or(0);
            let len = raw.len();
            st.unacked_bytes = st.unacked_bytes.saturating_add(len);
            st.log.push_front(FrameRef {
                seq,
                len,
                bytes: raw.into(),
            });
        }
        st.replay_pending = true;
        st.barrier_armed = false;
    }

    /// Batch 3b (codex round 7): the write pump consumed the `__barrier`
    /// marker `register_open` enqueued ahead of its STATE(active). The
    /// marker travels on the FIFO, so its position — not the wall clock —
    /// binds "the next active for this viewer is the re-open's own". A
    /// periodic re-assert enqueued BEFORE the marker pops first and finds
    /// nothing armed.
    pub(crate) fn arm_barrier(&self, session_id: &str, viewer: u32) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(st) = inner.downlink.get_mut(&(session_id.to_string(), viewer)) {
            st.barrier_armed = true;
        }
    }

    /// Batch 3b (codex round 8 finding 2): the write pump forwarded a
    /// STATE for this viewer on the wire. This is the ONLY evidence that
    /// omts's filter is in a given position — an Active-kind drain may fire
    /// only while the last forwarded STATE was a fallback (the viewer is
    /// being un-filtered), never after an active re-armed it.
    /// Batch 3b (codex round 10 finding 1): may this queued STATE(active)
    /// still go on the wire? A demote removes the viewer from `sessions`,
    /// but an active it (or a periodic re-assert) published earlier may
    /// still sit in the FIFO — after a synthesized (or fast-path) fallback
    /// crossed, forwarding that stale active would re-arm omts's filter
    /// with no live channel left to flip it off, silently dropping every
    /// later relay copy. omtc's registry is authoritative: no registration
    /// → the active belongs to a dead channel → drop it. A REGISTERED
    /// viewer's active is always safe to forward (a re-open's own, or an
    /// idempotent re-assert for a live channel).
    pub(crate) fn viewer_is_registered(&self, session_id: &str, viewer: u32) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .sessions
            .get(session_id)
            .is_some_and(|m| m.contains_key(&viewer))
    }

    pub(crate) fn note_state_forwarded(&self, session_id: &str, viewer: u32, active: bool) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(st) = inner.downlink.get_mut(&(session_id.to_string(), viewer)) {
            st.unfiltered = !active;
        }
    }

    /// Batch 3b (codex round 9 finding 3): hand the write pump ONE pending
    /// barrier STATE(fallback) — a demote whose STATE try_send hit a full
    /// FIFO. The pump synthesizes and processes it itself at its loop top,
    /// ahead of the FIFO: the pump is the processor, so no FIFO slot can be
    /// starved (tokio serves waiting `send().await` producers first, which
    /// is exactly why a try_send retry could lose forever). The caller
    /// clears `state_pending`; processing order among pending viewers is
    /// map order — each gets its own pump iteration, all before any FIFO
    /// message, and each ends with the viewer provably un-filtered before
    /// its residual replays.
    pub(crate) fn take_next_pending_barrier_state(&self) -> Option<(String, u32)> {
        use std::sync::atomic::Ordering;
        if !self.barrier_state_waiting.load(Ordering::Relaxed) {
            return None;
        }
        let mut inner = self.inner.lock().unwrap();
        let found = inner
            .downlink
            .iter()
            .find(|(_, st)| st.state_pending)
            .map(|(k, _)| k.clone());
        // Conservative-flag self-healing: entries may have vanished
        // (reset / revoke / drained) since the flag was set — rescan and
        // clear instead of trusting stale bookkeeping.
        match &found {
            Some(k) => {
                if let Some(st) = inner.downlink.get_mut(k) {
                    st.state_pending = false;
                }
                if !inner.downlink.values().any(|st| st.state_pending) {
                    self.barrier_state_waiting.store(false, Ordering::Relaxed);
                }
            }
            None => self.barrier_state_waiting.store(false, Ordering::Relaxed),
        }
        found
    }

    /// Called by the single write pump after encoding a kv>0 frame. Sync
    /// and non-blocking: each active viewer gets a bounded-queue try_send;
    /// a full queue demotes that viewer to relay (slow-viewer isolation,
    /// §5.7) without stalling the pump.
    ///
    /// Batch 3b (§5.1): for a 3b-negotiated viewer the frame is retained in
    /// its downlink unacked log BEFORE the enqueue, so a queue-full demote
    /// or a cap fallback replays it loss-free. The log never blocks the
    /// pump: over the byte cap it keeps the frame (bounded overshoot) and
    /// falls the viewer back — the real pause lives upstream in the holder
    /// output credits.
    pub fn fan_out(&self, session_id: &str, frame: &[u8]) {
        // F22 (issue #15): a pure-relay session (no registered viewer and no
        // 3b downlink log) paid the header decode plus a full-frame copy for
        // nothing on EVERY kv>0 frame. Cheap key peek first. Both tables
        // count: a mid-barrier (replay_pending) or fallback-retained viewer
        // keeps its downlink entry, so its log append survives this gate —
        // do NOT narrow this to "active viewers only".
        {
            let inner = self.inner.lock().unwrap();
            if !inner.sessions.contains_key(session_id)
                && !inner.downlink.keys().any(|(sid, _)| sid == session_id)
            {
                return;
            }
        }
        // One parse, one retained copy of the bytes shared by every 3b log.
        let seq = omt_common::proto::decode_frame(frame)
            .map(|(h, _)| h.seq)
            .unwrap_or(0);
        let shared: std::sync::Arc<[u8]> = frame.to_vec().into();
        // Codex round 7 finding 1: EVERY viewer of this session that is
        // mid-barrier (replay_pending) retains the frame in its log —
        // regardless of whether other viewers of the session are still
        // active. The pump's direct relay copy races the barrier and omts
        // drops it while the viewer is filtered; the log copy is the
        // delivery guarantee. Collection AND append share one lock scope,
        // so a demote landing mid-way can no longer empty the target list
        // between the two (the round-7 empty-targets interleaving).
        //
        // Mid-barrier appends accept overshoot past DL_CAP_BYTES: the cap's
        // enforcement action (fall back to relay) is a no-op here — the
        // viewer is ALREADY on the relay — and the log drains deterministically
        // at the barrier STATE (deferred to the pump when the FIFO is full),
        // so the growth is bounded by pump progress, with the FIFO's own
        // backpressure upstream.
        let targets: Vec<(u32, mpsc::Sender<Vec<u8>>, u64, bool)> = {
            let mut inner = self.inner.lock().unwrap();
            let barrier: Vec<u32> = inner
                .downlink
                .iter()
                .filter(|(k, st)| k.0 == session_id && st.replay_pending)
                .map(|(k, _)| k.1)
                .collect();
            for viewer in &barrier {
                if let Some(st) = inner.downlink.get_mut(&(session_id.to_string(), *viewer)) {
                    st.sent_high = st.sent_high.max(seq);
                    st.unacked_bytes += shared.len();
                    st.log.push_back(FrameRef {
                        seq,
                        len: shared.len(),
                        bytes: shared.clone(),
                    });
                }
            }
            let targets: Vec<(u32, mpsc::Sender<Vec<u8>>, u64, bool)> = inner
                .sessions
                .get(session_id)
                .into_iter()
                .flat_map(|viewers| viewers.iter())
                // Final r3 #6: a viewer whose grant lease already
                // lapsed receives no new business frames — the sweep
                // (≤5 s away) tears the channel down; until then the
                // deadline is enforced right here.
                .filter(|(id, _)| Self::lease_alive(&inner, session_id, **id))
                // Mid-barrier viewers were served by the barrier append
                // above and have no P2P path yet — their frames replay off
                // the log after the barrier STATE crosses the wire.
                .filter(|(id, _)| !barrier.contains(id))
                .map(|(id, v)| {
                    (
                        *id,
                        v.queue.clone(),
                        v.generation,
                        inner.downlink.contains_key(&(session_id.to_string(), *id)),
                    )
                })
                .collect();
            targets
        };
        if targets.is_empty() {
            return;
        }
        for (viewer, queue, generation, is_3b) in targets {
            let mut cap_fallback = false;
            if is_3b {
                let mut inner = self.inner.lock().unwrap();
                if let Some(st) = inner.downlink.get_mut(&(session_id.to_string(), viewer)) {
                    st.sent_high = st.sent_high.max(seq);
                    // F6 (issue #15): `progress` only advances on ACK, so an
                    // idle-then-first-frame transition would inherit a stale
                    // clock and the sweep could condemn the frame as stalled
                    // before its ACK could ever arrive. Restart it whenever
                    // the log goes empty→non-empty: this frame is the new
                    // frontier.
                    if st.log.is_empty() {
                        st.progress = std::time::Instant::now();
                    }
                    st.unacked_bytes += shared.len();
                    st.log.push_back(FrameRef {
                        seq,
                        len: shared.len(),
                        bytes: shared.clone(),
                    });
                    if st.unacked_bytes > DL_CAP_BYTES {
                        cap_fallback = true;
                    }
                }
            }
            if cap_fallback {
                // Loss-free fallback: the frame is IN the log; the barrier
                // replay (§5.1) delivers it over the relay. The log itself
                // survives the fallback.
                tracing::warn!(
                    session_id = %session_id,
                    viewer,
                    unacked = %{
                        let inner = self.inner.lock().unwrap();
                        inner
                            .downlink
                            .get(&(session_id.to_string(), viewer))
                            .map(|st| st.unacked_bytes)
                            .unwrap_or(0)
                    },
                    "p2p downlink in-flight cap exceeded — falling back to relay (log retained)"
                );
                self.demote_generation(session_id, viewer, generation);
                continue;
            }
            match queue.try_send(frame.to_vec()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        session_id = %session_id,
                        viewer,
                        "p2p viewer queue full — demoting to relay"
                    );
                    // Gated on the snapshot's generation: a superseding
                    // attempt registered in between must survive (r3 fix).
                    self.demote_generation(session_id, viewer, generation);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
    }

    /// Batch 3b (§5.1): the viewer confirmed the contiguous downlink
    /// watermark (TYPE_P2P_ACK over WS). Rejects — with no side effect —
    /// acks beyond `sent_high` (the viewer may never confirm frames omtc
    /// did not send it) and stale duplicates; drains the confirmed prefix
    /// from the log. Returns false when there was nothing to apply (legacy
    /// viewer, no channel, out-of-range, or stale).
    pub fn advance_downlink_acked(&self, session_id: &str, viewer: u32, watermark: u64) -> bool {
        let drained = {
            let mut inner = self.inner.lock().unwrap();
            let key = (session_id.to_string(), viewer);
            let direct = inner.sessions.get(session_id).is_some_and(|viewers| viewers.contains_key(&viewer));
            let Some(st) = inner.downlink.get_mut(&key) else {
                return false;
            };
            if watermark > st.sent_high {
                return false;
            }
            let dominates = match st.acked {
                None => watermark >= st.base,
                Some(a) => watermark > a,
            };
            if !dominates {
                return false;
            }
            st.acked = Some(watermark);
            let now = std::time::Instant::now();
            let acknowledged_output = st.log.front().is_some_and(|frame| frame.seq <= watermark);
            let delay = now.duration_since(st.progress);
            if direct && acknowledged_output {
                let sample = delay.as_secs_f64();
                st.ack_timing = Some(match st.ack_timing {
                    Some((mean, variation)) => (
                        mean + (sample - mean) / 8.0,
                        variation + ((mean - sample).abs() - variation) / 4.0,
                    ),
                    None => (sample, sample / 2.0),
                });
            }
            st.progress = now;
            let mut freed = false;
            while let Some(front) = st.log.front() {
                if front.seq <= watermark {
                    st.unacked_bytes = st.unacked_bytes.saturating_sub(front.len);
                    st.log.pop_front();
                    freed = true;
                } else {
                    break;
                }
            }
            if direct && acknowledged_output
                && let Some(backoff) = inner.downlink_backoff.get_mut(&key)
            {
                backoff.timely_acks = if delay < Duration::from_secs(1) {
                    backoff.timely_acks + 1
                } else {
                    0
                };
                if backoff.timely_acks >= 16 {
                    backoff.timely_acks = 0;
                    backoff.level -= 1;
                    if backoff.level == 0 {
                        inner.downlink_backoff.remove(&key);
                    }
                }
            }
            freed
        };
        if drained {
            self.downlink_headroom.notify_waiters();
        }
        true
    }

    /// Backpressure gate for bulk file download chunks on a session: if any
    /// active P2P viewer's downlink unacked window would exceed the pacing high
    /// water mark (`5/8 * DL_CAP_BYTES`) or its send queue is nearly full, wait
    /// until `advance_downlink_acked` frees headroom (or the viewer leaves P2P /
    /// transfer is cancelled). Prevents disk-speed chunk bursts from tripping
    /// `DL_CAP_BYTES` and kicking an active P2P session back to relay.
    pub async fn wait_downlink_headroom(
        &self,
        session_id: &str,
        incoming_bytes: usize,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> bool {
        const DL_PACE_HIGH_WATER: usize = (DL_CAP_BYTES * 5) / 8;
        const QUEUE_MIN_FREE_SLOTS: usize = 16;
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            let notified = self.downlink_headroom.notified();
            let congested = {
                let inner = self.inner.lock().unwrap();
                match inner.sessions.get(session_id) {
                    None => false,
                    Some(viewers) => viewers.iter().any(|(&viewer_id, viewer)| {
                        let queue_tight = viewer.queue.capacity() <= QUEUE_MIN_FREE_SLOTS;
                        let dl_tight = inner
                            .downlink
                            .get(&(session_id.to_string(), viewer_id))
                            .is_some_and(|st| {
                                !st.replay_pending
                                    && st.unacked_bytes > 0
                                    && st.unacked_bytes.saturating_add(incoming_bytes)
                                        > DL_PACE_HIGH_WATER
                            });
                        queue_tight || dl_tight
                    }),
                }
            };
            if !congested {
                return true;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return false,
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    // ── omts-side control frames ────────────────────────────

    /// Batch 3b test probe: (acked, sent_high, unacked_bytes, log_len) for
    /// a viewer's downlink log, or None when it has none (legacy viewer /
    /// identity ended).
    #[cfg(test)]
    pub(crate) fn downlink_probe(
        &self,
        session_id: &str,
        viewer: u32,
    ) -> Option<(Option<u64>, u64, usize, usize)> {
        let inner = self.inner.lock().unwrap();
        inner
            .downlink
            .get(&(session_id.to_string(), viewer))
            .map(|st| (st.acked, st.sent_high, st.unacked_bytes, st.log.len()))
    }

    /// For a one-viewer transport, suppress a relay copy only when the current
    /// P2P path has taken responsibility for this frame and its fallback replay.
    pub(crate) fn viewer_retained_downlink(&self, session_id: &str, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        self.inner.lock().unwrap().downlink.iter().any(|((sid, _), state)| {
            sid == session_id && !state.unfiltered
                && state.log.back().is_some_and(|frame| frame.seq == seq)
        })
    }

    /// Does this session have any viewer with a negotiated 3b capability?
    /// The write pump uses this to skip boundary/attestation records for
    /// relay-only sessions. Codex round 2: this must NOT be derived from
    /// the unacked-log map — log entries only exist between Open and the
    /// fallback replay drain, while the capability (and omta's tracker)
    /// spans both windows.
    pub fn session_has_3b_viewers(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.negotiated_3b.iter().any(|(s, _)| s == session_id)
    }

    /// Test probe: the live channel's current generation tag (the value an
    /// inbound frame must present to pass the watermark-commit clearance).
    #[cfg(test)]
    pub(crate) fn generation_probe(&self, session_id: &str, viewer: u32) -> Option<u64> {
        let inner = self.inner.lock().unwrap();
        inner
            .live
            .get(&(session_id.to_string(), viewer))
            .map(|s| s.generation)
    }

    /// Batch 3b test probe: rewind the stall clock so `sweep_leases` can be
    /// exercised without real-time waits.
    #[cfg(test)]
    pub(crate) fn force_downlink_stall_for_test(&self, session_id: &str, viewer: u32) {
        self.rewind_downlink_progress_for_test(session_id, viewer, Duration::from_secs(60));
    }

    #[cfg(test)]
    pub(crate) fn rewind_downlink_progress_for_test(&self, session_id: &str, viewer: u32, age: Duration) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(st) = inner.downlink.get_mut(&(session_id.to_string(), viewer)) {
            st.progress = std::time::Instant::now()
                .checked_sub(age)
                .unwrap_or_else(std::time::Instant::now);
        }
    }

    #[cfg(test)]
    pub(crate) fn has_downlink_ack_sample_for_test(&self, session_id: &str, viewer: u32) -> bool {
        self.inner
            .lock()
            .unwrap()
            .downlink
            .get(&(session_id.to_string(), viewer))
            .is_some_and(|st| st.ack_timing.is_some())
    }

    /// Batch 3b test probe: author an outbound STATE the way the
    /// negotiation task's periodic re-assert does, so tests can park one in
    /// the FIFO ahead of a barrier (round-7 finding 4).
    #[cfg(test)]
    pub(crate) fn publish_state_for_tests(&self, session_id: &str, viewer: u32, status: &str) {
        let msg = TerminalMessage {
            msg_type: "p2p_state".into(),
            session_id: session_id.to_string(),
            sender_id: viewer,
            status: status.to_string(),
            ..Default::default()
        };
        let _ = self.tx.try_send(msg);
    }

    /// §5.6 revocation from omts (TYPE_P2P_STATE, status=revoke): drop the
    /// named viewer's channel immediately.
    pub fn revoke_viewer(&self, session_id: &str, viewer: u32) {
        tracing::info!(
            session_id = %session_id,
            viewer,
            "p2p revocation from omts — dropping viewer channel"
        );
        self.teardown(session_id, viewer, true);
    }

    /// TYPE_P2P_STATE(status="lease") from omts, sent before it forwards a
    /// viewer's SIGNAL: grant leases are in force for this viewer on this
    /// transport. Idempotent; re-arming replaces only an already-lapsed
    /// entry (a live expiry is never extended by a notice), and the first
    /// arm starts the §5.6 watchdog thread that enforces the deadline
    /// independently of any queue backpressure (r3 #6).
    pub fn arm_lease(self: &std::sync::Arc<Self>, session_id: &str, viewer: u32) {
        if session_id.is_empty() || viewer == 0 {
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            // r3 #2 (fix round): the capability marker outlives the lease
            // record — once this epoch has been armed, the gates hold it to
            // lease discipline even after the (swept) lease entry is gone.
            inner.lease_capable.insert((session_id.to_string(), viewer));
            match inner.leases.get_mut(&(session_id.to_string(), viewer)) {
                Some(lease) if lease.expires_at > std::time::Instant::now() => {}
                _ => {
                    inner.leases.insert(
                        (session_id.to_string(), viewer),
                        LeaseState {
                            expires_at: std::time::Instant::now() + LEASE_TTL,
                            in_flight_since: None,
                        },
                    );
                }
            }
        }
        // One watchdog per runtime (weak handle: exits with it). Uses a
        // std thread — the deadline must not depend on a tokio worker or
        // on this runtime even having an async context.
        if !self
            .watchdog_started
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let weak = std::sync::Arc::downgrade(self);
            let _ = std::thread::Builder::new()
                .name("omtc-p2p-lease-watchdog".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_secs(1));
                        let Some(runtime) = weak.upgrade() else {
                            break; // runtime gone — the lease state died with it
                        };
                        runtime.sweep_leases();
                    }
                });
        }
    }

    /// TYPE_P2P_STATE(status="lease_ok") from omts: the revalidation
    /// round-trip succeeded. Only a reply to OUR in-flight request counts —
    /// unsolicited or late-beyond-retry replies are ignored, and renewal is
    /// anchored to when WE asked (r3 #7): a reply that sat in a queue never
    /// buys a fresh full TTL. A lapsed lease (deadline passed, watchdog
    /// reaping imminent) is never resurrected by a reply either.
    pub fn renew_lease(&self, session_id: &str, viewer: u32) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(lease) = inner.leases.get_mut(&(session_id.to_string(), viewer))
            && let Some(t_request) = lease.in_flight_since.take()
            && lease.expires_at > std::time::Instant::now()
        {
            lease.expires_at = t_request + LEASE_TTL;
        }
    }

    /// Is this viewer still inside the lease discipline with deadline
    /// unexpired (r3 #6)? Three regimes: unexpired lease → true; expired or
    /// swept lease on a capable epoch → false; never armed → legacy allow.
    /// Every gate (reserve, Open registration, inbound frames) calls this —
    /// the watchdog sweep alone cannot close the unswept window.
    fn lease_alive(inner: &Inner, session_id: &str, viewer: u32) -> bool {
        match inner.leases.get(&(session_id.to_string(), viewer)) {
            Some(lease) => lease.expires_at > std::time::Instant::now(),
            None => !inner
                .lease_capable
                .contains(&(session_id.to_string(), viewer)),
        }
    }

    /// Public half for the inbound-frame gate (r3 #6): refuse business
    /// frames from a viewer whose grant lease already lapsed — even before
    /// the watchdog got around to sweeping the entry and tearing the
    /// channel down.
    pub(crate) fn inbound_lease_alive(&self, session_id: &str, viewer: u32) -> bool {
        let inner = self.inner.lock().unwrap();
        Self::lease_alive(&inner, session_id, viewer)
    }

    /// One lease-maintenance beat for an ACTIVE viewer (called from the
    /// channel's event task every LEASE_CHECK_INTERVAL, and directly from
    /// tests with a backdated lease). Sends the lease_check when due;
    /// tears the channel down — WITHOUT fan-out, the channel is dead — the
    /// moment the lease lapses. Returns true when the viewer was torn down.
    pub(crate) fn lease_tick(&self, session_id: &str, viewer: u32) -> bool {
        // The expiry decision AND the removal are one critical section
        // (final round, same shape as sweep_leases): a reset+re-arm landing
        // mid-beat must not have its fresh lease/attempt killed by the
        // stale decision. Abort handles drop OUTSIDE the lock.
        let mut abort_all: Vec<tokio::task::AbortHandle> = Vec::new();
        let action = {
            let mut inner = self.inner.lock().unwrap();
            let Some(lease) = inner.leases.get_mut(&(session_id.to_string(), viewer)) else {
                return false;
            };
            if lease.expires_at <= std::time::Instant::now() {
                inner.leases.remove(&(session_id.to_string(), viewer));
                let key = (session_id.to_string(), viewer);
                let alive = inner.live.contains_key(&key)
                    || inner
                        .sessions
                        .get(session_id)
                        .is_some_and(|m| m.contains_key(&viewer));
                if alive {
                    abort_all = Self::remove_viewer_state_locked(
                        self, &mut inner, session_id, viewer, true, true,
                    );
                }
                LeaseAction::Expired
            } else {
                match lease.in_flight_since {
                    Some(t) if t.elapsed() < LEASE_CHECK_TIMEOUT => LeaseAction::Wait,
                    // No in-flight request: arm the anchor with THIS beat's
                    // time and send the check.
                    None => {
                        lease.in_flight_since = Some(std::time::Instant::now());
                        LeaseAction::Check
                    }
                    // Stale in-flight request (reply lost): re-send the
                    // check WITHOUT re-anchoring (r3 #7 fix round) — the
                    // anchor stays at the original request time, so a late
                    // reply to any of the retries can only renew to
                    // original+TTL (conservative), never to the retry's
                    // clock.
                    Some(_) => LeaseAction::Check,
                }
            }
        };
        for h in abort_all {
            h.abort();
        }
        match action {
            LeaseAction::Expired => {
                // Expiry enforcement also lives in the watchdog (r3 #6);
                // this beat just happens to be earlier.
                true
            }
            LeaseAction::Wait => false,
            LeaseAction::Check => {
                self.send_state_status(session_id, viewer, "lease_check");
                false
            }
        }
    }

    /// Transport reset (WS reconnect / takeover): tear everything — the
    /// epoch tuple's conn_epoch component changed (§5.5). No STATE frames:
    /// the outgoing path they would ride is the thing being reset.
    pub fn reset(&self) {
        let all: Vec<(String, u32)> = {
            let mut inner = self.inner.lock().unwrap();
            // r3 #11: the whole epoch dies — leases (and their expiry
            // clocks) and the capability markers must not leak into the
            // next one. The prep markers survive: they track REAL socket
            // work that reset cannot cancel (r3 #5 final). Batch 3b: the
            // downlink logs and pending 3b offers die with the epoch too
            // (teardown below clears the per-viewer entries; this clears
            // offers whose channels never opened).
            inner.leases.clear();
            inner.lease_capable.clear();
            inner.pending_3b.clear();
            inner.negotiated_3b.clear();
            inner.downlink_backoff.clear();
            inner.live.keys().map(|(s, v)| (s.clone(), *v)).collect()
        };
        for (session_id, viewer) in all {
            self.teardown(&session_id, viewer, false);
        }
        // Any log entries whose channels were already gone (e.g. demoted
        // viewers with retained logs) end with the epoch as well.
        self.inner.lock().unwrap().downlink.clear();
        self.downlink_headroom.notify_waiters();
    }

    // ── internals ────────────────────────────────────────────

    /// Generation-checked fan-out registration at channel Open (r3 #3):
    /// only the attempt that still owns the slot may register a fan-out
    /// target and switch omts's filter. An expired-but-unswept lease also
    /// refuses the Open (r3 #6 fix round) — the deadline is enforced at
    /// every gate, not only by the watchdog sweep. Returns false when the
    /// attempt was superseded, revoked, or outlived its lease.
    fn register_open(&self, session_id: &str, viewer: u32, v: Viewer, generation: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let ours = inner
            .live
            .get(&(session_id.to_string(), viewer))
            .is_some_and(|s| s.generation == generation);
        if !ours {
            return false;
        }
        if !Self::lease_alive(&inner, session_id, viewer) {
            tracing::info!(
                session_id = %session_id,
                viewer,
                "p2p channel open refused: grant lease lapsed (§5.6)"
            );
            return false;
        }
        inner
            .sessions
            .entry(session_id.to_string())
            .or_default()
            .insert(viewer, v);
        // Batch 3b (§5.1): a 3b offer seeds this viewer's downlink unacked
        // log. A renegotiation (re-open after a path fallback) must NOT
        // reset an existing log — the viewer's fresh offer only moves the
        // base forward and restarts the progress clock; the retained frames
        // replay onto the new channel. A legacy offer removes any stale
        // pending record without creating a log.
        let key = (session_id.to_string(), viewer);
        if let Some(offered) = inner.pending_3b.remove(&key) {
            match inner.downlink.get_mut(&key) {
                Some(st) => {
                    st.base = st.base.max(offered);
                    st.progress = std::time::Instant::now();
                    // Preserve retry backoff for the viewer, but estimate ACK
                    // delay using samples from the new direct channel.
                    st.ack_timing = None;
                }
                None => {
                    inner.downlink.insert(
                        key.clone(),
                        DownlinkState {
                            ack_timing: None,
                            base: offered,
                            acked: None,
                            sent_high: offered,
                            unacked_bytes: 0,
                            log: VecDeque::new(),
                            progress: std::time::Instant::now(),
                            replay_pending: false,
                            barrier_armed: false,
                            unfiltered: false,
                            state_pending: false,
                        },
                    );
                }
            }
        }
        // Batch 3b codex round 7: a residual backlog (replay_pending from a
        // demote) is NOT flushed onto the FIFO here — the write pump drains
        // it right BEFORE this open's STATE(active) crosses the wire, while
        // omts still has the viewer unfiltered. The `__barrier` marker
        // (swallowed by the pump) binds that drain to THIS open's active:
        // a periodic re-assert enqueued earlier pops first and finds the
        // entry unarmed, so it can never steal the residual onto the
        // filtered side (round-7 finding 4). If the marker itself hits a
        // full FIFO, the demote's STATE(fallback) — synthesized by the pump
        // when pending (round 9/10) — still precedes any FIFO active.
        if let Some(st) = inner.downlink.get_mut(&key)
            && st.replay_pending
            && !st.barrier_armed
        {
            let marker = TerminalMessage {
                msg_type: "__barrier".into(),
                session_id: key.0.clone(),
                sender_id: key.1,
                ..Default::default()
            };
            if self.tx.try_send(marker).is_ok() {
                st.barrier_armed = true;
            }
        }
        true
    }

    /// Generation-gated STATE publication (r3 #3 fix round): the ownership
    /// decision AND the outbound enqueue happen in one critical section —
    /// `try_send` is sync, so a superseded or revoked attempt can never
    /// author a STATE frame, not even in the gap between check and send.
    fn send_state_gated(
        &self,
        session_id: &str,
        viewer: u32,
        active: bool,
        generation: u64,
    ) -> bool {
        let inner = self.inner.lock().unwrap();
        if inner
            .live
            .get(&(session_id.to_string(), viewer))
            .is_none_or(|s| s.generation != generation)
        {
            return false;
        }
        // Final r3 #6: an ACTIVE publication is lease-gated too — an
        // expired-unswept lease must not keep re-asserting the filter for
        // up to one sweep period. The fallback answer is the authority
        // path and always goes out.
        if active && !Self::lease_alive(&inner, session_id, viewer) {
            return false;
        }
        let status = if active { "active" } else { "fallback" };
        let msg = TerminalMessage {
            msg_type: "p2p_state".into(),
            session_id: session_id.to_string(),
            sender_id: viewer,
            status: status.to_string(),
            ..Default::default()
        };
        if let Err(e) = self.tx.try_send(msg) {
            tracing::debug!("p2p state dropped (outgoing busy/closed): {}", e);
            return false;
        }
        true
    }

    /// Generation-gated exit of one attempt's event task: releases the slot
    /// and the fan-out registration ONLY while this attempt still owns them,
    /// and only then authors STATE(fallback) — inside the same critical
    /// section (r3 #3 fix round). A superseded attempt's exit must not
    /// unregister the winner or misreport its path state.
    fn attempt_exit(&self, session_id: &str, viewer: u32, generation: u64, registered: bool) {
        let mut inner = self.inner.lock().unwrap();
        let ours = inner
            .live
            .get(&(session_id.to_string(), viewer))
            .is_some_and(|s| s.generation == generation);
        if !ours {
            return;
        }
        inner.live.remove(&(session_id.to_string(), viewer));
        if registered {
            if let Some(viewers) = inner.sessions.get_mut(session_id) {
                viewers.remove(&viewer);
                if viewers.is_empty() {
                    inner.sessions.remove(session_id);
                }
            }
            // Batch 3b codex round 3: channel death is a PATH failure, not
            // an identity end — the retained unacked log replays onto the
            // relay. Codex round 7: the log itself is NOT enqueued here; it
            // drains at the pump when this barrier STATE(fallback) pops
            // (after the viewer is un-filtered). Only the STATE rides the
            // FIFO, so there is no partial-flush interleaving to desync the
            // viewer's frontier (round-7 finding 3).
            Self::begin_relay_barrier_locked(self, &mut inner, session_id, viewer);
        }
    }

    /// Barrier bookkeeping for a demote/exit: author STATE(fallback) and —
    /// for a 3b viewer with a retained log — mark that log as the replay
    /// source. The STATE always reaches omts (omts's filter applies to
    /// legacy viewers too); only the bookkeeping is 3b-scoped.
    ///
    /// Codex round 9 finding 3: the FIFO is NOT trusted to carry this STATE
    /// — a saturated FIFO serves waiting `send().await` producers first, so
    /// a try_send can lose forever. Fast path: try_send (fits → normal FIFO
    /// order). Slow path (Full): the WRITE PUMP synthesizes and processes
    /// the STATE itself at its loop top (`take_next_pending_barrier_state`)
    /// — the pump is the processor, so no slot can be starved. For a viewer
    /// with no 3b entry (legacy) the slow path has no drain to protect;
    /// omts's 90 s stale-state degrade bounds the filter there.
    fn begin_relay_barrier_locked(
        runtime: &P2pRuntime,
        inner: &mut Inner,
        session_id: &str,
        viewer: u32,
    ) {
        let key = (session_id.to_string(), viewer);
        let has_entry = inner.downlink.contains_key(&key);
        if let Err(e) = runtime.tx.try_send(fallback_state_msg(session_id, viewer)) {
            if has_entry {
                if let Some(st) = inner.downlink.get_mut(&key) {
                    st.state_pending = true;
                }
                runtime
                    .barrier_state_waiting
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                tracing::debug!(
                    session_id = %session_id,
                    viewer,
                    "p2p fallback state deferred to the write pump: {}",
                    e
                );
            } else {
                tracing::debug!(
                    session_id = %session_id,
                    viewer,
                    "p2p fallback state dropped (outgoing busy; legacy viewer): {}",
                    e
                );
            }
        }
        if let Some(st) = inner.downlink.get_mut(&key) {
            st.replay_pending = true;
            // A new barrier invalidates any arming left over from an
            // earlier transition (round-8 finding 1).
            st.barrier_armed = false;
        }
    }

    /// Demote gated on this attempt still owning the slot (r3 #3): the
    /// ownership check, the registry surgery and the fallback answer are
    /// one critical section — no window for a superseding attempt to sneak
    /// between check and teardown (r3 fix round).
    fn demote_generation(&self, session_id: &str, viewer: u32, generation: u64) {
        let handles = {
            let mut inner = self.inner.lock().unwrap();
            let ours = inner
                .live
                .get(&(session_id.to_string(), viewer))
                .is_some_and(|s| s.generation == generation);
            if !ours {
                return;
            }
            Self::remove_viewer_state_locked(self, &mut inner, session_id, viewer, true, false)
        };
        for h in handles {
            h.abort();
        }
    }

    /// Lease-expiry sweep: drops lapsed leases and tears down any channel
    /// still riding them. Runs on its own watchdog thread (weak handle —
    /// dies with the runtime) so queue backpressure on the read/write pumps
    /// or a stalled event task can never postpone the §5.6 deadline (r3 #6);
    /// also reaps leases whose channel never opened (r3 #11).
    pub(crate) fn sweep_leases(&self) -> usize {
        let now = std::time::Instant::now();
        let mut abort_all: Vec<tokio::task::AbortHandle> = Vec::new();
        let mut torn_down = 0usize;
        {
            // Collect AND act under one lock (final r3 #3/#6): a notice
            // that re-arms the lease between "collected" and "torn down"
            // would let the sweep kill a freshly re-armed attempt — with
            // the decision and the registry surgery in the same critical
            // section, that race cannot exist. Abort handles are collected
            // and dropped OUTSIDE the lock.
            let mut inner = self.inner.lock().unwrap();
            inner.downlink_backoff.retain(|_, backoff| now.duration_since(backoff.last_stall) < DL_STALL_MEMORY);
            let expired: Vec<(String, u32)> = inner
                .leases
                .iter()
                .filter(|(_, l)| l.expires_at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for k in expired {
                inner.leases.remove(&k);
                let alive = inner.live.contains_key(&k)
                    || inner
                        .sessions
                        .get(&k.0)
                        .is_some_and(|m| m.contains_key(&k.1));
                if alive {
                    tracing::info!(
                        session_id = %k.0,
                        viewer = k.1,
                        "p2p grant lease lapsed — tearing down viewer channel (§5.6)"
                    );
                    let handles =
                        Self::remove_viewer_state_locked(self, &mut inner, &k.0, k.1, true, true);
                    abort_all.extend(handles);
                    torn_down += 1;
                }
            }
            // Batch 3b stall clock (§5.1): a 3b viewer holding UNACKED
            // frames whose contiguous watermark has not moved for DL_STALL
            // is not draining its log — fall it back (log retained; replay
            // delivers the retained frames over the relay). An idle session
            // with nothing outstanding never stalls (nothing to ack), and a
            // re-sent identical watermark does not reset the clock.
            // Opening a channel, advancing the ACK, and appending to an
            // empty log restart `progress`.
            let stalled: Vec<(String, u32)> = inner
                .downlink
                .iter()
                .filter(|(_, st)| st.unacked_bytes > 0)
                .filter(|(key, st)| {
                    let minimum = inner.downlink_backoff.get(*key)
                        .map_or(DL_STALL, DownlinkBackoff::minimum_deadline);
                    let estimated = st.ack_timing.map_or(DL_STALL, |(mean, variation)| {
                        Duration::from_secs_f64(
                            (1.5 + mean + 4.0 * variation).clamp(DL_STALL.as_secs_f64(), 10.0),
                        )
                    });
                    now.duration_since(st.progress) >= minimum.max(estimated)
                })
                .filter(|(k, _)| {
                    inner
                        .sessions
                        .get(&k.0)
                        .is_some_and(|m| m.contains_key(&k.1))
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in stalled {
                let backoff = inner.downlink_backoff.entry(k.clone()).or_insert(DownlinkBackoff {
                    last_stall: now, level: 0, timely_acks: 0,
                });
                backoff.level = (backoff.level + 1).min(3);
                backoff.last_stall = now;
                backoff.timely_acks = 0;
                tracing::info!(
                    session_id = %k.0,
                    viewer = k.1,
                    "p2p downlink watermark stalled — falling back to relay (log retained)"
                );
                let handles =
                    Self::remove_viewer_state_locked(self, &mut inner, &k.0, k.1, true, false);
                abort_all.extend(handles);
                torn_down += 1;
            }
        }
        for h in abort_all {
            h.abort();
        }
        torn_down
    }

    /// Does this attempt still own its reserved slot? Checked at every
    /// async handoff in the negotiation pipeline (#210 S4) and at the
    /// inbound-frame gate (r3 #4).
    pub(crate) fn generation_is_current_pub(
        &self,
        session_id: &str,
        viewer: u32,
        generation: u64,
    ) -> bool {
        self.generation_is_current(session_id, viewer, generation)
    }

    fn generation_is_current(&self, session_id: &str, viewer: u32, generation: u64) -> bool {
        let inner = self.inner.lock().unwrap();
        Self::generation_is_current_inner(&inner, session_id, viewer, generation)
    }

    /// Inner half for callers that already hold the lock — the inbound
    /// watermark-commit critical section reuses this so the clearance and
    /// the recv-seq insert stay one hold.
    fn generation_is_current_inner(
        inner: &Inner,
        session_id: &str,
        viewer: u32,
        generation: u64,
    ) -> bool {
        inner
            .live
            .get(&(session_id.to_string(), viewer))
            .is_some_and(|s| s.generation == generation)
    }

    /// Batch 3b (#210 §5.6 closure 1): receiver-side binding at the recv-
    /// watermark commit. The dispatch-time gate alone leaves a window — a
    /// revoke landing between the entry check and decrypt still lets the
    /// frame execute. Here the FINAL generation + lease clearance is
    /// re-validated under one p2p.inner hold before the decrypt runs.
    /// The decrypt path is synchronous: nothing inside this critical
    /// section awaits. Lock order (crate-wide): p2p.inner → key_store.
    /// The key epoch needs no separate check: an unknown kv (older than
    /// prev_kv) fails the decrypt itself.
    /// R2/F3 (issue #15): the seq ordering/replay screen moved UP to the
    /// per-frame entry (`recv_gate_screen`); this stays the clearance +
    /// pure decrypt.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decrypt_inbound_checked(
        &self,
        session_id: &str,
        viewer: u32,
        generation: u64,
        key_store: &std::sync::Mutex<crate::e2e_crypto::SessionKeyStore>,
        kv: u32,
        sender_id: u32,
        seq: u64,
        hdr_bytes: &[u8],
        body: &[u8],
    ) -> Result<Vec<u8>, String> {
        let inner = self.inner.lock().unwrap();
        if !Self::generation_is_current_inner(&inner, session_id, viewer, generation) {
            return Err(format!(
                "p2p inbound clearance lost: generation {generation} superseded for viewer {viewer}"
            ));
        }
        if !Self::lease_alive(&inner, session_id, viewer) {
            return Err(format!(
                "p2p inbound clearance lost: lease lapsed for viewer {viewer}"
            ));
        }
        // verify4 (#5): keep the inner hold ACROSS the decrypt — dropping
        // it here reopens the revoke race the critical section exists to
        // close (a revoke landing between the clearance and the decrypt
        // would still let the frame produce plaintext).
        let store = key_store.lock().unwrap();
        let plain = store
            .decrypt_with_kv(session_id, kv, (sender_id, seq), hdr_bytes, body)
            .map_err(|e| format!("p2p inbound decrypt failed for viewer {viewer}: {}", e));
        drop(store);
        drop(inner);
        plain
    }

    /// Release a reservation after a failure, only if this attempt still
    /// owns it (never the winner of a supersede). Codex round 3: a failed
    /// negotiation must also drop its capability markers — no channel will
    /// ever exist for this attempt.
    fn release_slot_if_current(&self, session_id: &str, viewer: u32, generation: u64) {
        let key = (session_id.to_string(), viewer);
        let mut inner = self.inner.lock().unwrap();
        if inner
            .live
            .get(&key)
            .is_some_and(|s| s.generation == generation)
        {
            inner.live.remove(&key);
            inner.pending_3b.remove(&key);
            inner.negotiated_3b.remove(&key);
        }
    }

    /// Test observation: live (spawn-time registered) attempt count.
    #[cfg(test)]
    pub(crate) fn live_attempts(&self, session_id: &str, viewer: u32) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.live.contains_key(&(session_id.to_string(), viewer))
    }

    /// Test observation: total live slots across sessions.
    #[cfg(test)]
    pub(crate) fn live_slot_count(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.live.len()
    }

    /// Test hook: backdate a lease so `lease_tick` observes it lapsed.
    #[cfg(test)]
    pub(crate) fn backdate_lease(&self, session_id: &str, viewer: u32, secs: u64) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(lease) = inner.leases.get_mut(&(session_id.to_string(), viewer)) {
            lease.expires_at = std::time::Instant::now()
                .checked_sub(Duration::from_secs(secs))
                .expect("backdate window fits");
        }
    }

    /// Test observation: is a lease armed for this viewer?
    #[cfg(test)]
    pub(crate) fn lease_armed(&self, session_id: &str, viewer: u32) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.leases.contains_key(&(session_id.to_string(), viewer))
    }

    /// Test hook: backdate the in-flight lease_check anchor.
    #[cfg(test)]
    pub(crate) fn backdate_in_flight(&self, session_id: &str, viewer: u32, secs: u64) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(lease) = inner.leases.get_mut(&(session_id.to_string(), viewer)) {
            lease.in_flight_since = Some(
                std::time::Instant::now()
                    .checked_sub(Duration::from_secs(secs))
                    .expect("backdate window fits"),
            );
        }
    }

    /// Test observation: age of the in-flight anchor (None = not in flight).
    #[cfg(test)]
    pub(crate) fn lease_in_flight_age_secs(&self, session_id: &str, viewer: u32) -> Option<u64> {
        let inner = self.inner.lock().unwrap();
        inner
            .leases
            .get(&(session_id.to_string(), viewer))
            .and_then(|l| l.in_flight_since)
            .map(|t| t.elapsed().as_secs())
    }

    /// Test observation: does the inbound lease gate admit this viewer?
    #[cfg(test)]
    pub(crate) fn lease_gate_allows(&self, session_id: &str, viewer: u32) -> bool {
        self.inbound_lease_alive(session_id, viewer)
    }

    /// Test hook: seed a session key entry so the SIGNAL answer's
    /// negotiated base (codex round 3) reflects a real per-session send
    /// counter instead of `None`.
    #[cfg(test)]
    pub(crate) fn seed_session_key_for_tests(&self, session_id: &str, send_seq: u64) {
        let mut store = self.key_store.lock().unwrap();
        store.insert(session_id, [7u8; 32], 1);
        if let Some(entry) = store.get_mut(session_id) {
            entry.send_seq = send_seq;
        }
    }

    /// Test observation: generation of the viewer's live slot.
    #[cfg(test)]
    pub(crate) fn live_generation(&self, session_id: &str, viewer: u32) -> Option<u64> {
        let inner = self.inner.lock().unwrap();
        inner
            .live
            .get(&(session_id.to_string(), viewer))
            .map(|s| s.generation)
    }

    /// Test hook: run the exit the event loop runs when the path dies
    /// (PathEvent::Failed / driver end). Real ICE failure detection needs
    /// seconds of teardown timing, so the replay-barrier test invokes this
    /// directly — it is the same generation-gated attempt_exit.
    #[cfg(test)]
    pub(crate) fn simulate_event_exit(
        &self,
        session_id: &str,
        viewer: u32,
        generation: u64,
        registered: bool,
    ) {
        self.attempt_exit(session_id, viewer, generation, registered);
    }

    /// Review B2: REAL teardown — abort the send + event tasks (which
    /// stops STATE re-assertion and frame injection at the source, not
    /// just the fan-out), drop the fan-out registration, and optionally
    /// emit STATE(fallback). Aborting the tasks drops every Endpoint
    /// clone, whose channel close terminates the driver task (socket +
    /// ICE + DTLS state) via its `None` command arm. Authority path
    /// (revoke / reset / demote): removes the slot unconditionally.
    fn teardown(&self, session_id: &str, viewer: u32, notify_state: bool) {
        // Authority path: the removal decision needs no generation, but the
        // whole transition — registry surgery AND the fallback answer — is
        // one critical section so a later attempt's active publication can
        // never be reordered before it (r3 #3 fix round).
        let handles = Self::remove_viewer_state_locked(
            self,
            &mut self.inner.lock().unwrap(),
            session_id,
            viewer,
            notify_state,
            true,
        );
        for h in handles {
            h.abort();
        }
    }

    /// Lock-held core of every teardown: lease + live slot + fan-out
    /// registration removed atomically, with the optional STATE(fallback)
    /// enqueued INSIDE the section (`try_send` is sync). Returns the abort
    /// handles — drop them OUTSIDE the lock (abort can run the aborted
    /// task's cleanup paths synchronously).
    ///
    /// `clear_downlink`: a teardown ENDS the viewer's identity on this
    /// transport (revoke / lease death / reset), so the batch-3b downlink
    /// log goes with it; a demote (path fallback) keeps the log — the
    /// retained frames replay onto the relay (§5.1).
    fn remove_viewer_state_locked(
        runtime: &P2pRuntime,
        inner: &mut Inner,
        session_id: &str,
        viewer: u32,
        notify_state: bool,
        clear_downlink: bool,
    ) -> Vec<tokio::task::AbortHandle> {
        // The channel is gone — with it the grant lease (§5.6). The
        // capability marker stays: this epoch remains lease-disciplined.
        let key = (session_id.to_string(), viewer);
        inner.leases.remove(&key);
        if clear_downlink {
            // Identity end: the log would never drain again (§5.1).
            inner.downlink.remove(&key);
            inner.downlink_backoff.remove(&key);
        }
        inner.pending_3b.remove(&key);
        if clear_downlink {
            // Identity end only: the negotiated capability dies with the
            // viewer's identity. A demote (path fallback) keeps it — the
            // fallback and re-negotiation windows still get
            // boundary/attestation records (codex round 3: this used to
            // remove unconditionally, contradicting the demote-keeps
            // contract).
            inner.negotiated_3b.remove(&key);
        }
        let handles = inner
            .live
            .remove(&key)
            .map(|s| s.handles)
            .unwrap_or_default();
        if let Some(viewers) = inner.sessions.get_mut(session_id) {
            viewers.remove(&viewer);
            if viewers.is_empty() {
                inner.sessions.remove(session_id);
            }
        }
        runtime.downlink_headroom.notify_waiters();
        if notify_state {
            if clear_downlink {
                // Identity end: no log survives, the STATE alone tells omts
                // to drop the filter.
                let msg = fallback_state_msg(session_id, viewer);
                if let Err(e) = runtime.tx.try_send(msg) {
                    tracing::debug!("p2p state dropped (outgoing busy/closed): {}", e);
                }
            } else {
                // §5.1 barrier, codex round 7: only the STATE rides the
                // FIFO; the log drains at the pump when this STATE pops
                // (after the viewer is un-filtered). No partial backlog
                // enqueue can interleave with the barrier any more.
                Self::begin_relay_barrier_locked(runtime, inner, session_id, viewer);
            }
        }
        handles
    }

    fn send_state_status(&self, session_id: &str, viewer: u32, status: &str) {
        let msg = TerminalMessage {
            msg_type: "p2p_state".into(),
            session_id: session_id.to_string(),
            sender_id: viewer,
            status: status.to_string(),
            ..Default::default()
        };
        if let Err(e) = self.tx.try_send(msg) {
            tracing::debug!("p2p state dropped (outgoing busy/closed): {}", e);
        }
    }

    /// Inbound-driven ack (verify10 P2-2): called after a frame dispatch
    /// settles, this fires an ack at most once per second per (session,
    /// viewer). The P2P channel task's regular tick and the WS-loop ack
    /// sweep ALSO stamp the same ledger (send_ack records every send),
    /// so no two drivers can double-send back to back (verify11 F5).
    pub fn send_ack_throttled(&self, session_id: &str, viewer: u32) {
        // 200ms (verify13 P2-1): aligned with the P2P periodic tick — a
        // 1s hold throttled the viewer's 2 MiB unacked window drain to
        // ~2 MiB/s on bulk traffic. The nudge/sweep drivers share this
        // ledger, so the worst case is still one ack per interval per
        // (session, viewer), not one per driver.
        const ACK_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
        {
            let mut throttle = self.ack_throttle.lock().unwrap();
            let key = (session_id.to_string(), viewer);
            let now = std::time::Instant::now();
            match throttle.get_mut(&key) {
                Some(at) => {
                    if now.duration_since(*at) < ACK_MIN_INTERVAL {
                        return;
                    }
                    *at = now;
                }
                None => {
                    throttle.insert(key, now);
                }
            }
            // Bound the throttle map itself: stale entries (sessions
            // gone quiet for a minute) age out on every pass.
            throttle.retain(|_, at| now.duration_since(*at) < std::time::Duration::from_secs(60));
        }
        self.send_ack(session_id, viewer);
    }

    fn send_ack(&self, session_id: &str, viewer: u32) {
        // take_ack_snapshot also runs the deadline-driven abandon here:
        // the ack tick fires even when no inbound frame arrives, so a
        // stalled skip cannot outlive its deadline just because the
        // sender went quiet (verify6 #2 / verify9 #3 — the park
        // backstop included). Abandoned seqs ride the SAME ack, and the
        // reported watermark is capped below the oldest pending NACK so
        // the sender hears the abandonment BEFORE the watermark would
        // sweep the seq away (verify9 #2). NACK entries are not retired
        // per-ack: they ride EVERY tick until the watermark passes them
        // (take_ack_snapshot retires them there) — a single dropped ack
        // cannot convert an agreed loss back into an unknown one
        // (verify7 F7 / verify9 #5). Only the reset flag needs delivery
        // confirmation (it is one-shot by target, not repeated).
        let snapshot = {
            let mut store = self.key_store.lock().unwrap();
            store.take_ack_snapshot(session_id, viewer)
        };
        let Some((watermark, abandoned, reset_to)) = snapshot else {
            return; // nothing received from this viewer yet
        };
        // Every actual send stamps the shared throttle ledger (verify11
        // F5): the direct periodic tick bypasses the interval CHECK but
        // not the RECORD — an inbound-driven nudge right after a tick
        // send stays suppressed instead of double-sending.
        self.ack_throttle
            .lock()
            .unwrap()
            .insert((session_id.to_string(), viewer), std::time::Instant::now());
        let msg = TerminalMessage {
            msg_type: "p2p_ack".into(),
            session_id: session_id.to_string(),
            sender_id: viewer,
            ack_seq: watermark,
            ack_abandoned: abandoned.clone(),
            ack_reset: reset_to.is_some(),
            ..Default::default()
        };
        if let Err(e) = self.tx.try_send(msg) {
            tracing::debug!("p2p ack dropped (outgoing busy/closed): {}", e);
        }
        // NOTE: no delivery credit here — the write pump confirms the
        // batch only after the frame actually left on the socket
        // (verify12 P1-3/F4); queue success is NOT delivery.
    }
}

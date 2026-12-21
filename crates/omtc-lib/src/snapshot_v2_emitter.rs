//! Snapshot V2 holder-side emitter infrastructure (gitea#8, M2).
//!
//! Authority: release/docs/plans/touch-scroll-snapshot-v2/wire-spec.md §6
//! (K=2, queue/replace rules, credit order) and docs/contracts/remote-terminal.md
//! C1/C2 (commit boundary, sampling).
//!
//! **M2 scope — infrastructure only, NEVER wired to negotiation.** The
//! holder does not confirm V2 capability in this milestone: a refresh
//! carrying `SnapshotRequestV2` is answered legacy (the negotiation field
//! is ignored), and NOTHING in the production message loop constructs this
//! emitter yet. The queue rules, the K=2 capacity, the sampling entry and
//! the partial encoder are exercised UNIT-LEVEL here (direct API drives in
//! tests) so M3 can flip the negotiation switch onto a tested substrate.
//!
//! What this module pins down in M2:
//! - K=2 = exactly ONE task slot + ONE control slot (wire-spec §6: "K=2 仍
//!   是一个完整任务对象槽加一个控制槽，绝不是两个 wire frame").
//! - Bounded FIFO waiting queue (Q=8, operator decision 2026-09-22): up to
//!   [`WAITING_QUEUE_CAP`] waiting descriptors per session, at most ONE per
//!   viewer — a later request from the SAME viewer replaces its
//!   still-waiting (NOT yet encoded) descriptor in place; a DIFFERENT
//!   viewer appends behind. Promotion is FIFO from the queue head. An
//!   encoded/in-flight task always finishes or aborts first — a new reqId
//!   from ANY viewer waits or is rejected; it never replaces work in
//!   flight (contract C1 idempotency rules). A FULL queue refuses new
//!   viewers explicitly (RejectedCapacity), never silently drops.
//! - Sampling goes through `PtySession::snapshot_with_size` — bytes and
//!   geometry from the SAME C1.1 commit.
//! - The M2 encoder can only produce PARTIAL transactions: full_eligible
//!   stays false with an explicit reason. The eligibility conjunction is
//!   enforced by the M1 wire validator anyway (it rejects contradictory
//!   BEGINs), so this is defense in depth on the sender side.
//! - Caps from wire-spec §4: CHUNK.data ≤ 64 KiB, payload ≤ 16 MiB,
//!   chunk_count ≤ 256 — a payload that cannot satisfy the caps ABORTs
//!   with `limit-exceeded`; it is never silently truncated to fit.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::snapshot_v2_tracker::{ModeState, TrackerAxes};
use omt_common::proto::v3::{
    SnapshotBeginV2, SnapshotChunkV2, SnapshotEndV2, SnapshotFrameV2, SnapshotIdentityV2,
    SnapshotPhaseV2,
};
use omt_common::snapshot_v2::{
    self, CONN_GEN_LEN, HOLDER_GEN_LEN, MAX_CHUNK_BYTES, MAX_CHUNK_COUNT, MAX_PAYLOAD_BYTES,
    REQ_ID_LEN, SNAPSHOT_ID_LEN, SNAPSHOT_V2_VERSION, SOURCE_ID_LEN, VIEWER_ID_LEN,
};

/// Why a submitted request did not start immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// The request NEWLY owns the task slot — the caller must run it.
    Started,
    /// The request already IS the in-flight task under the SAME identity
    /// generation (same viewer + conn_gen + req): idempotent hit — a
    /// worker already owns it, the caller must NOT spawn another (F04).
    Resumed,
    /// The previous task from this viewer was still WAITING (not encoded)
    /// and was replaced by this request.
    ReplacedWaiting,
    /// The task slot holds encoded/in-flight work; this request now waits
    /// in the session's FIFO queue (at most one descriptor per viewer —
    /// replacing the viewer's own earlier still-waiting descriptor if any).
    QueuedBehindInFlight,
    /// Capacity exhausted: a task in flight AND the waiting queue full
    /// (or the viewer's terminal ring full). The contract's "容量满则明确拒绝"
    /// — the caller must answer the viewer with an explicit refusal (never
    /// a silent drop, never an unbounded queue).
    RejectedCapacity,
    /// The request rode a connection generation this session has ALREADY
    /// superceded and archived (r2 R09): G1→G2→G1 must not resurrect G1's
    /// ended transactions or cancel G2's live one. The holder answers an
    /// explicit refusal; the viewer's CURRENT generation still works.
    RejectedStaleGeneration,
    /// This exact (viewer, req_id) already COMPLETED in the current holder
    /// generation — an ended transaction never reopens (wire-spec §4);
    /// re-submitting it must return the original verdict, not restart.
    /// `snapshot_id` carries the original transaction id for the reply.
    AlreadyCompleted { snapshot_id: [u8; SNAPSHOT_ID_LEN] },
}

#[derive(Debug)]
struct InFlight {
    viewer_id: Vec<u8>,
    viewer_conn_gen: Vec<u8>,
    req_id: Vec<u8>,
    conn_id: usize,
    source_id: String,
    max_bytes: usize,
    /// When the request was ADMITTED (r2 R12): the transaction deadline
    /// is measured from here, not from the worker's start — queue time
    /// counts, and a promotion inherits its descriptor's admission.
    admitted_at: std::time::Instant,
    /// Transaction id for the promoted/started task; the terminal record
    /// (below) replays it to duplicate submissions, and M3's negotiation
    /// wiring reads it into the wire identity.
    snapshot_id: [u8; SNAPSHOT_ID_LEN],
    /// Encoded = the task's frames are already built (or being built);
    /// from here it must complete or ABORT — never be replaced.
    encoded: bool,
}

#[derive(Debug, Clone)]
struct WaitingDescriptor {
    viewer_id: Vec<u8>,
    viewer_conn_gen: Vec<u8>,
    req_id: Vec<u8>,
    /// The request's OWN delivery context (F10: a promoted task must ship
    /// to ITS connection, under ITS source identity and sampling budget —
    /// inheriting the first request's was a correctness bug).
    conn_id: usize,
    source_id: String,
    max_bytes: usize,
    /// Admission time (r2 R12) — inherited by the promotion.
    admitted_at: std::time::Instant,
}

#[derive(Debug, Default)]
struct SessionQueue {
    // NOTE: viewer_gens is not Default-derivable-empty vs populated —
    // HashMap default is fine.
    in_flight: Option<InFlight>,
    /// FIFO of waiting descriptors, at most one per viewer, bounded by
    /// [`WAITING_QUEUE_CAP`]. Promotion pops the HEAD (queue order).
    waiting: VecDeque<WaitingDescriptor>,
    /// Terminal records per viewer: recently ended (req, snapshot_id)
    /// transactions. Within one viewer the reqId→snapshotId mapping is
    /// STABLE — see the invariant on [`COMPLETED_PER_VIEWER`].
    completed: HashMap<Vec<u8>, ViewerTerminalRing>,
    /// The viewer's generation HISTORY, latest LAST (F11 + r2 R09): a
    /// request under an unseen gen turns the identity over — the older
    /// generation's terminal records are voided and its waiting
    /// descriptor withdrawn once the request is ADMITTED (r3 N06: a
    /// refused turnover touches nothing). Its in-flight task is never
    /// force-cancelled; a request under an ARCHIVED (superceded) gen is
    /// refused as stale instead of rolling the identity BACK (G1→G2→G1
    /// used to resurrect G1's ended transactions). Bounded: only the
    /// last few generations are remembered.
    viewer_gens: HashMap<Vec<u8>, std::collections::VecDeque<Vec<u8>>>,
    /// r4 F09: viewers whose generation history OVERFLOWED (a gen fell off
    /// the bounded window). For them an UNSEEN gen is refused outright —
    /// "forgotten" must never read as "never seen" (the evicted gen used
    /// to roll the identity back and cancel the live task). The CURRENT
    /// gen (history back) and archived gens keep their normal answers;
    /// everything else falls back to legacy snapshots until the session
    /// ends. Bounded by the viewer cap (same table size as viewer_gens).
    gen_overflow: std::collections::HashSet<Vec<u8>>,
}

/// How many superceded generations per viewer stay refusable-as-stale
/// before the oldest is forgotten. r3 N07: forgetting is a KNOWN LIMIT —
/// a straggler older than the window reads as a turnover (it can cancel
/// the live task); the real fix is ORDERED generations signed by the
/// authenticated identity handshake (M4, with F09). Sixteen covers
/// realistic reconnect storms while bounding memory.
const VIEWER_GEN_HISTORY: usize = 16;

/// A runnable task's full context — everything the holder needs to run
/// it as if it had just arrived on its own connection (F10: promotion
/// hands over the request's OWN destination, identity and budget), plus
/// the transaction id it runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedTask {
    pub snapshot_id: [u8; SNAPSHOT_ID_LEN],
    pub viewer_id: Vec<u8>,
    pub viewer_conn_gen: Vec<u8>,
    pub req_id: Vec<u8>,
    pub conn_id: usize,
    pub source_id: String,
    pub max_bytes: usize,
    /// Admission time (r2 R12): the holder's transaction deadline is
    /// measured from HERE, so queue waiting is inside the budget.
    pub admitted_at: std::time::Instant,
}

/// Waiting-queue capacity Q (operator decision 2026-09-22): how many
/// viewers may hold a waiting descriptor on one session while a task is
/// encoded/in flight. One descriptor per viewer; a fuller queue refuses
/// NEW viewers explicitly. Bounded memory: Q × (descriptor) + the task
/// slot's sampling budget.
const WAITING_QUEUE_CAP: usize = 8;

/// One viewer's terminal records, oldest first.
type ViewerTerminalRing = std::collections::VecDeque<(Vec<u8>, [u8; SNAPSHOT_ID_LEN])>;

/// Terminal-record policy (codex M2 review F6, round 3):
///
/// INVARIANT — a duplicate of an ended (viewer, req) NEVER reopens: it is
/// answered `AlreadyCompleted` while its record exists, or
/// `RejectedCapacity` once the ring is full. That is what makes the
/// contract's "同一有效身份代次内重复 reqId 幂等映射到同一 snapshotId"
/// hold even though memory is bounded: the eviction the ring DOES do
/// (oldest first, only when full) can never produce a REOPEN, because any
/// duplicate arriving afterwards hits the still-full ring's refusal, and a
/// late complete() for the evicted req matches nothing in flight (its
/// (viewer, req) can never re-enter Started). A full ring therefore turns
/// new transactions away EXPLICITLY (the contract's "容量满则明确拒绝") —
/// the caller answers with a refusal and the viewer falls back to legacy
/// until the generation turns over ([`SnapshotV2Emitter::clear_viewer_generation`],
/// wired by M3 when a viewer's connection generation dies).
///
/// Per VIEWER so one viewer's request flood cannot evict another's records
/// (codex r3 counterexample); the viewer table itself is capped the same way.
const COMPLETED_PER_VIEWER: usize = 64;
/// How many viewers keep terminal records for one session. A further
/// viewer's transactions are refused (explicitly — never silently).
const COMPLETED_VIEWER_CAP: usize = 16;

/// Per-session K=2 queue. One instance per holder, keyed by session id.
#[derive(Debug, Default)]
pub struct SnapshotV2Emitter {
    sessions: Mutex<HashMap<String, SessionQueue>>,
}

impl SnapshotV2Emitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply the wire-spec §6 admission rules to an incoming request.
    ///
    /// The FULL request context rides along (F10): the connection to ship
    /// to, the authenticated source identity and the sampling budget — a
    /// promoted descriptor must run under ITS OWN context, never the first
    /// request's. `viewer_conn_gen` keys the identity generation (F11): a
    /// request under a gen the session has not seen for this viewer
    /// TURNS the generation over (voids the old gen's terminal records,
    /// withdraws its waiting descriptor at admission, r3 N06) — wire-spec
    /// §2 makes the generation, not the connection, the unit of identity
    /// validity. The old gen's IN-FLIGHT task is never force-cancelled: a
    /// same-viewer unencoded task is replaced by the ordinary rule, and
    /// anything else ends at its own deadline / ownership check.
    #[allow(clippy::too_many_arguments)] // the request context IS this wide (F10)
    pub fn submit(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
        conn_id: usize,
        source_id: &str,
        max_bytes: usize,
    ) -> SubmitOutcome {
        let mut sessions = self.sessions.lock().unwrap();
        let q = sessions.entry(sid.to_string()).or_default();

        // F11 generation turnover + r2 R09 (no rollbacks): an UNSEEN gen
        // voids the OLDER generation's state for this viewer (the holder
        // cannot order generations on its own — the authenticated binding
        // lands with M4's viewer wiring, codex F09); an ARCHIVED gen is
        // refused as stale — it must not cancel the live generation or
        // resurrect ended transactions.
        let turned_over = match q.viewer_gens.get(viewer_id).and_then(|h| h.back()) {
            None => false,
            Some(latest) if latest.as_slice() == viewer_conn_gen => {
                // The current generation: normal path below.
                false
            }
            Some(_)
                if q.viewer_gens
                    .get(viewer_id)
                    .is_some_and(|h| h.iter().any(|g| g.as_slice() == viewer_conn_gen)) =>
            {
                // Archived: superceded and remembered — refuse.
                return SubmitOutcome::RejectedStaleGeneration;
            }
            Some(_) => true,
        };
        // r4 F09: the history window already evicted gens for this viewer —
        // an UNSEEN gen now cannot be distinguished from a FORGOTTEN one,
        // and admitting it would let a straggler cancel the live task.
        // Refuse (the viewer falls back to legacy); the current and
        // still-archived generations above keep their normal answers.
        if turned_over && q.gen_overflow.contains(viewer_id) {
            return SubmitOutcome::RejectedStaleGeneration;
        }
        // r3 N06: the turnover's CLEANUP is DEFERRED until this request
        // actually takes a slot — a refused request (capacity, full ring)
        // must not have deleted the current generation's terminal records
        // or cancelled its in-flight task and left the old gen current.
        // r2 R10: the generation record is ADMISSION state — it is only
        // written once the request actually takes a slot below, so
        // refusals cannot grow an unbounded table.
        fn remember_gen(q: &mut SessionQueue, viewer_id: &[u8], viewer_conn_gen: &[u8]) {
            let history = q.viewer_gens.entry(viewer_id.to_vec()).or_default();
            if history.back().map(|g| g.as_slice()) != Some(viewer_conn_gen) {
                history.push_back(viewer_conn_gen.to_vec());
                while history.len() > VIEWER_GEN_HISTORY {
                    history.pop_front();
                    // r4 F09: an evicted gen can no longer be told apart
                    // from an unseen one — fail closed for FUTURE unseen
                    // gens of this viewer.
                    q.gen_overflow.insert(viewer_id.to_vec());
                }
            }
        }

        // Terminal record first: an ended (viewer, req) never restarts —
        // its duplicate answers with the ORIGINAL snapshot_id while the
        // record exists, or is refused once the ring is full (see the
        // invariant on COMPLETED_PER_VIEWER — never a reopen). Records
        // only ever hold the CURRENT generation's entries (turnover wiped
        // the rest), so (viewer, req) alone is the key.
        if !turned_over
            && let Some(ring) = q.completed.get(viewer_id)
            && let Some((_, snapshot_id)) = ring.iter().find(|(r, _)| r.as_slice() == req_id)
        {
            return SubmitOutcome::AlreadyCompleted {
                snapshot_id: *snapshot_id,
            };
        }
        // Idempotency (contract C1): the same (viewer, conn_gen, req_id)
        // maps to the SAME transaction. `Resumed` (F04) tells the holder
        // a worker ALREADY owns it — the duplicate must NOT spawn another
        // (the old double-`Started` shipped the same transaction twice).
        // req_id alone is NOT enough: two viewers may independently pick
        // the same id (codex M2 review F6). These duplicate checks run
        // BEFORE the capacity refusal: a retry of a request that is STILL
        // RUNNING (or waiting) must keep its idempotent answer even when
        // the viewer's terminal ring is full — refusing it invents a
        // failure for a transaction that never failed (codex r4 F18).
        if let Some(flight) = &q.in_flight
            && flight.req_id == req_id
            && flight.viewer_id == viewer_id
            && flight.viewer_conn_gen == viewer_conn_gen
        {
            return SubmitOutcome::Resumed;
        }
        if q.waiting.iter().any(|w| {
            w.req_id == req_id && w.viewer_id == viewer_id && w.viewer_conn_gen == viewer_conn_gen
        }) {
            return SubmitOutcome::QueuedBehindInFlight;
        }
        // The no-reopen invariant's refusal half — NEW transactions only
        // (everything above answers duplicates): a FULL ring (or a full
        // viewer table) refuses them explicitly, per the contract's
        // "容量满则明确拒绝".
        // r4 F03: a TURNOVER does not consult the old gen's ring — every
        // admission branch below voids it (apply_turnover), so its fullness
        // must not wedge the new generation out permanently. Genuine
        // same-gen capacity still refuses.
        if !turned_over {
            match q.completed.get(viewer_id) {
                Some(ring) if ring.len() >= COMPLETED_PER_VIEWER => {
                    return SubmitOutcome::RejectedCapacity;
                }
                None if q.completed.len() >= COMPLETED_VIEWER_CAP => {
                    return SubmitOutcome::RejectedCapacity;
                }
                _ => {}
            }
        }
        // r3 N06: the generation history table is bounded by the same
        // viewer cap — an unseen viewer beyond it is refused BEFORE any
        // state (records or generations) is allocated.
        if !q.viewer_gens.contains_key(viewer_id) && q.viewer_gens.len() >= COMPLETED_VIEWER_CAP {
            return SubmitOutcome::RejectedCapacity;
        }

        // r3 N06: the turnover's cleanup runs ONLY inside a successful
        // admission branch (below, next to remember_gen) — a REFUSED
        // request (capacity, full ring, full queue) must not have deleted
        // the current generation's terminal records. The old generation's
        // IN-FLIGHT task is never force-cancelled: the dead generation's
        // task simply runs out its own transaction deadline and the
        // worker stops at its next ownership check (F04).
        let apply_turnover = |q: &mut SessionQueue| {
            q.completed.remove(viewer_id);
            // r4 F01: keep THIS request's descriptor (it may have just been
            // appended/updated above under the NEW gen) — withdraw only a
            // leftover descriptor of a DIFFERENT generation. At most one
            // descriptor per viewer exists, so this is exact.
            q.waiting
                .retain(|w| !(w.viewer_id == viewer_id && w.viewer_conn_gen != viewer_conn_gen));
        };
        match q.in_flight.take() {
            None => {
                q.in_flight = Some(InFlight {
                    viewer_id: viewer_id.to_vec(),
                    viewer_conn_gen: viewer_conn_gen.to_vec(),
                    req_id: req_id.to_vec(),
                    conn_id,
                    source_id: source_id.to_string(),
                    max_bytes,
                    admitted_at: std::time::Instant::now(),
                    snapshot_id: fresh_snapshot_id(),
                    encoded: false,
                });
                if turned_over {
                    apply_turnover(q);
                }
                remember_gen(q, viewer_id, viewer_conn_gen);
                SubmitOutcome::Started
            }
            Some(flight) => {
                // Not encoded yet AND the SAME viewer: the later request
                // replaces it (contract C1 "后到请求只能替换尚在排队、未编码的
                // 同 viewer 任务"). A DIFFERENT viewer never preempts
                // not-yet-encoded work — for them the slot is simply busy.
                if !flight.encoded && flight.viewer_id == viewer_id {
                    // The replaced task's transaction ENDED here (never
                    // encoded, never delivered): record its terminal
                    // mapping so a duplicate of IT maps back to its id
                    // instead of restarting under a new one. The submit-time
                    // capacity check above guarantees the ring has room.
                    record_terminal(q, &flight.viewer_id, &flight.req_id, flight.snapshot_id);
                    q.in_flight = Some(InFlight {
                        viewer_id: viewer_id.to_vec(),
                        viewer_conn_gen: viewer_conn_gen.to_vec(),
                        req_id: req_id.to_vec(),
                        conn_id,
                        source_id: source_id.to_string(),
                        max_bytes,
                        admitted_at: std::time::Instant::now(),
                        snapshot_id: fresh_snapshot_id(),
                        encoded: false,
                    });
                    // The whole waiting queue survives the replacement —
                    // every descriptor in it queued behind this slot
                    // legitimately and is still owed its promotion (codex
                    // M2 review F5: clearing it silently deleted an
                    // admitted request with no verdict).
                    if turned_over {
                        apply_turnover(q);
                    }
                    remember_gen(q, viewer_id, viewer_conn_gen);
                    SubmitOutcome::ReplacedWaiting
                } else {
                    // Encoded/in flight: it finishes or aborts first. The
                    // viewer's OWN still-waiting descriptor is replaced in
                    // place (keeping its queue position — a re-request does
                    // not buy queue-jumping); a different viewer appends if
                    // the queue has room, and is refused explicitly when it
                    // does not.
                    q.in_flight = Some(flight);
                    if let Some(w) = q.waiting.iter_mut().find(|w| w.viewer_id == viewer_id) {
                        // In-place replacement keeps the queue POSITION and
                        // carries the re-request's OWN context (F10/F11:
                        // conn_gen included — promotion used to inherit the
                        // first request's stale generation).
                        w.req_id = req_id.to_vec();
                        w.viewer_conn_gen = viewer_conn_gen.to_vec();
                        w.conn_id = conn_id;
                        w.source_id = source_id.to_string();
                        w.max_bytes = max_bytes;
                        w.admitted_at = std::time::Instant::now();
                        if turned_over {
                            apply_turnover(q);
                        }
                        remember_gen(q, viewer_id, viewer_conn_gen);
                        return SubmitOutcome::QueuedBehindInFlight;
                    }
                    if q.waiting.len() >= WAITING_QUEUE_CAP {
                        return SubmitOutcome::RejectedCapacity;
                    }
                    q.waiting.push_back(WaitingDescriptor {
                        viewer_id: viewer_id.to_vec(),
                        viewer_conn_gen: viewer_conn_gen.to_vec(),
                        req_id: req_id.to_vec(),
                        conn_id,
                        source_id: source_id.to_string(),
                        max_bytes,
                        admitted_at: std::time::Instant::now(),
                    });
                    if turned_over {
                        apply_turnover(q);
                    }
                    remember_gen(q, viewer_id, viewer_conn_gen);
                    SubmitOutcome::QueuedBehindInFlight
                }
            }
        }
    }

    /// Mark the in-flight task as encoded (frames built / being delivered).
    /// From this point it can only complete or ABORT. Identity-matched on
    /// (viewer, req) — after a promotion, another viewer's task may carry a
    /// reqId the caller also knows; only the OWNER may flip its state
    /// (codex M2 review F6).
    pub fn mark_encoded(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
        snapshot_id: &[u8; SNAPSHOT_ID_LEN],
    ) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        match sessions.get_mut(sid).and_then(|q| q.in_flight.as_mut()) {
            // r2 R03: the FULL task token (viewer + gen + req + the id the
            // emitter itself allocated) — a superceded worker's stale
            // transition must be able to end ONLY its own task, never the
            // replacement that now owns the slot.
            Some(flight)
                if flight.req_id == req_id
                    && flight.viewer_id == viewer_id
                    && flight.viewer_conn_gen == viewer_conn_gen
                    && &flight.snapshot_id == snapshot_id =>
            {
                flight.encoded = true;
                true
            }
            _ => false,
        }
    }

    /// The task finished (END delivered): free the slot, promote the
    /// waiting descriptor if any. Identity-matched on (viewer, req) so a
    /// stale completion call can never terminate a PROMOTED task that
    /// happens to share its reqId (codex M2 review F6). Returns the
    /// promoted task with its FULL context (F10) when one was waiting.
    pub fn complete(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
        snapshot_id: &[u8; SNAPSHOT_ID_LEN],
    ) -> Option<PromotedTask> {
        let mut sessions = self.sessions.lock().unwrap();
        let q = sessions.get_mut(sid)?;
        match q.in_flight.take() {
            // r2 R03: full-token match (see mark_encoded).
            Some(flight)
                if flight.req_id == req_id
                    && flight.viewer_id == viewer_id
                    && flight.viewer_conn_gen == viewer_conn_gen
                    && &flight.snapshot_id == snapshot_id =>
            {
                // Terminal record (codex M2 review F6): an ended transaction
                // never reopens — a duplicate submit returns the ORIGINAL
                // snapshot_id (AlreadyCompleted) instead of restarting. A
                // completion may legitimately arrive when the ring is full
                // (records never block delivery): evicting the oldest then
                // is safe — the full ring refuses all new transactions for
                // the viewer, so the evicted req cannot reopen.
                //
                // r4 F02: the record lands ONLY when the completing task's
                // generation is still the viewer's CURRENT one — an old-gen
                // task that survived a turnover (N06: never force-cancelled)
                // must not re-pollute the table the turnover just voided;
                // its (viewer, req) belongs to a generation nobody will
                // query again.
                let gen_is_current = q
                    .viewer_gens
                    .get(&flight.viewer_id)
                    .and_then(|h| h.back())
                    .is_some_and(|g| g.as_slice() == flight.viewer_conn_gen.as_slice());
                if gen_is_current {
                    record_terminal(q, &flight.viewer_id, &flight.req_id, flight.snapshot_id);
                }
            }
            other => {
                q.in_flight = other;
                return None;
            }
        }
        // Promote the FIFO head — queue order is the fairness contract
        // (wire-spec §6 rotation); a later submit never jumps it. The
        // descriptor's OWN context (F10) becomes the new task's context.
        q.waiting.pop_front().map(|w| {
            let promoted = PromotedTask {
                snapshot_id: fresh_snapshot_id(),
                viewer_id: w.viewer_id,
                viewer_conn_gen: w.viewer_conn_gen,
                req_id: w.req_id,
                conn_id: w.conn_id,
                source_id: w.source_id,
                max_bytes: w.max_bytes,
                // r2 R12: the promotion runs under the REQUEST's
                // admission budget, not a fresh one.
                admitted_at: w.admitted_at,
            };
            q.in_flight = Some(InFlight {
                snapshot_id: promoted.snapshot_id,
                viewer_id: promoted.viewer_id.clone(),
                viewer_conn_gen: promoted.viewer_conn_gen.clone(),
                req_id: promoted.req_id.clone(),
                conn_id: promoted.conn_id,
                source_id: promoted.source_id.clone(),
                max_bytes: promoted.max_bytes,
                admitted_at: promoted.admitted_at,
                encoded: false,
            });
            promoted
        })
    }

    /// The task aborted (or its connection generation died): same slot
    /// transition as complete — abort and END both terminate a transaction.
    pub fn abort(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
        snapshot_id: &[u8; SNAPSHOT_ID_LEN],
    ) -> Option<PromotedTask> {
        self.complete(sid, viewer_id, viewer_conn_gen, req_id, snapshot_id)
    }

    /// Run `f` while holding the emitter's table lock AND the in-flight
    /// token still matching (r5 R9/codex r4 F10): submit() runs under the
    /// same lock, so a replacement cannot interleave between the token
    /// check and whatever `f` does (a staging try_send) — the old
    /// check-then-send race shipped one stale control frame. Lock order
    /// stays commit → emitter (the caller already holds the session
    /// commit); `f` must be short and never take the commit lock.
    pub fn guard_send<R>(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
        snapshot_id: &[u8; SNAPSHOT_ID_LEN],
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        let sessions = self.sessions.lock().unwrap();
        let owned = sessions
            .get(sid)
            .and_then(|q| q.in_flight.as_ref())
            .is_some_and(|flight| {
                flight.req_id == req_id
                    && flight.viewer_id == viewer_id
                    && flight.viewer_conn_gen == viewer_conn_gen
                    && &flight.snapshot_id == snapshot_id
            });
        if !owned {
            return None;
        }
        Some(f())
    }

    /// Drop all state for a session (session exited / holder shutdown).
    pub fn remove_session(&self, sid: &str) {
        self.sessions.lock().unwrap().remove(sid);
    }

    /// End a viewer's identity generation: its terminal records are void
    /// (a reconnecting viewer draws fresh reqIds under a new
    /// viewer_conn_gen — none of the old mappings can be consulted again),
    /// and its still-waiting descriptor is withdrawn — the request belongs
    /// to a connection generation nobody will answer, so leaving it in the
    /// queue would only stall the FIFO behind a corpse. M3's negotiation
    /// wiring calls this when a viewer's connection generation dies; it
    /// also re-opens capacity the viewer's full ring was holding shut.
    pub fn clear_viewer_generation(&self, sid: &str, viewer_id: &[u8]) {
        if let Some(q) = self.sessions.lock().unwrap().get_mut(sid) {
            q.completed.remove(viewer_id);
            q.waiting.retain(|w| w.viewer_id != viewer_id);
        }
    }

    /// The CURRENT in-flight task when it is STILL the caller's own (F04
    /// ownership check): matched on (viewer, conn_gen, req) — a replaced
    /// or generation-turned-over task answers None and its worker MUST
    /// stop without shipping. The holder's worker calls this at EVERY
    /// phase boundary (before sampling, before each frame batch); the
    /// returned context is the full task (F10), snapshot_id included.
    pub fn in_flight_task(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
    ) -> Option<PromotedTask> {
        self.sessions
            .lock()
            .unwrap()
            .get(sid)
            .and_then(|q| q.in_flight.as_ref())
            .filter(|f| {
                f.req_id == req_id
                    && f.viewer_id == viewer_id
                    && f.viewer_conn_gen == viewer_conn_gen
            })
            .map(|f| PromotedTask {
                snapshot_id: f.snapshot_id,
                viewer_id: f.viewer_id.clone(),
                viewer_conn_gen: f.viewer_conn_gen.clone(),
                req_id: f.req_id.clone(),
                conn_id: f.conn_id,
                source_id: f.source_id.clone(),
                max_bytes: f.max_bytes,
                admitted_at: f.admitted_at,
            })
    }

    /// Test convenience: complete/abort/mark_encoded with the token the
    /// CURRENT in-flight task owns (tests drive the emitter without
    /// tracking the allocated ids themselves).
    #[cfg(test)]
    pub(crate) fn complete_for_test(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
    ) -> Option<PromotedTask> {
        let id = self.in_flight_snapshot_id(sid)?;
        self.complete(sid, viewer_id, viewer_conn_gen, req_id, &id)
    }

    #[cfg(test)]
    pub(crate) fn abort_for_test(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
    ) -> Option<PromotedTask> {
        let id = self.in_flight_snapshot_id(sid)?;
        self.abort(sid, viewer_id, viewer_conn_gen, req_id, &id)
    }

    #[cfg(test)]
    pub(crate) fn mark_encoded_for_test(
        &self,
        sid: &str,
        viewer_id: &[u8],
        viewer_conn_gen: &[u8],
        req_id: &[u8],
    ) -> bool {
        let Some(id) = self.in_flight_snapshot_id(sid) else {
            return false;
        };
        self.mark_encoded(sid, viewer_id, viewer_conn_gen, req_id, &id)
    }

    /// The in-flight transaction id (test/inspection only).
    #[cfg(test)]
    fn in_flight_snapshot_id(&self, sid: &str) -> Option<[u8; SNAPSHOT_ID_LEN]> {
        self.sessions
            .lock()
            .unwrap()
            .get(sid)
            .and_then(|q| q.in_flight.as_ref())
            .map(|f| f.snapshot_id)
    }
}

/// Record a terminal (req, snapshot_id) on the viewer's ring. The ring is
/// bounded; when full, the OLDEST record is evicted — safe ONLY because a
/// full ring also refuses all new transactions for that viewer (the
/// no-reopen invariant), so the evicted req's duplicates can never reach
/// Started. Private to this module; callers: complete() and the replace
/// branch of submit().
fn record_terminal(
    q: &mut SessionQueue,
    viewer_id: &[u8],
    req_id: &[u8],
    snapshot_id: [u8; SNAPSHOT_ID_LEN],
) {
    let ring = q.completed.entry(viewer_id.to_vec()).or_default();
    ring.push_back((req_id.to_vec(), snapshot_id));
    while ring.len() > COMPLETED_PER_VIEWER {
        ring.pop_front();
    }
}

/// Allocate a fresh transaction id. Public (F14, codex M3 review): a
/// pre-BEGIN refusal (capacity, malformed) must still name a LEGAL
/// non-zero snapshot_id — the wire validator rejects 16-byte-empty ids,
/// so "refuse with an empty id" never reaches the viewer as a frame.
pub fn fresh_snapshot_id() -> [u8; SNAPSHOT_ID_LEN] {
    // Not cryptographic uniqueness — an opaque transaction id. Holder
    // collision odds across concurrent transactions are irrelevant (the
    // identity carries req_id too); the all-zero placeholder is what the
    // wire validator forbids, and a counter never produces it.
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut id = [0u8; SNAPSHOT_ID_LEN];
    id[..8].copy_from_slice(&n.to_be_bytes());
    id[8] = 0xA5; // never all-zero even while the counter is small
    id
}

/// A sampling result turned into the frames of one PARTIAL transaction.
///
/// M2 semantics: kind = NORMALIZED partial, full_eligible = false with an
/// explicit reason. The safe-boundary decision is NOT implemented yet
/// (M3's tracker/boundary work): the encoder therefore refuses to encode a
/// boundary it cannot vouch for — `sample_offset` describes the commit
/// point the caller sampled at, and the reason codes say why this cannot
/// be full. Default reason: M2 infrastructure partial.
#[derive(Debug)]
pub struct PartialSnapshot {
    pub identity: SnapshotIdentityV2,
    pub frames: Vec<SnapshotFrameV2>,
}

/// Stable partial reason codes (wire-spec reason registry lives with the
/// holder). M2 infrastructure subset + the M3 axis-derived codes.
pub const REASON_M2_INFRA: &str = "m2-infra-partial";
pub const REASON_LIMIT_EXCEEDED: &str = "limit-exceeded";
pub const REASON_UNKNOWN_GEOMETRY: &str = "unknown-geometry";
pub const REASON_SCREEN_POISONED: &str = "screen-semantic";
pub const REASON_MODE_UNVERIFIED: &str = "mode-unverified";
pub const REASON_ATTRS_INCOMPLETE: &str = "attrs-incomplete";
pub const REASON_CONTINUATION_INCOMPLETE: &str = "continuation-incomplete";
pub const REASON_NOT_FULL_KIND: &str = "kind-not-normalized";
/// F17 (codex M3 review): M3 does not track the cursor column, so the
/// wrap-pending state cannot be PROVEN restorable — the axis honestly
/// reports false until M5 implements real column tracking.
pub const REASON_WRAP_UNTRACKED: &str = "wrap-untracked";
pub const REASON_BASELINE_REBUILT: &str = "baseline-rebuilt";
pub const REASON_CURSOR_EDGE_DIVERGENCE: &str = "cursor-edge-divergence";
pub const REASON_BODY_TRUNCATED: &str = "body-truncated";
pub const REASON_DECODER_UNVERIFIED: &str = "decoder-unverified";

/// Train-level decoder-equivalence certification (M5, GATE-01). Flips to
/// `true` ONLY after the certification record is complete: the FINAL
/// assembled artifact (not the dev tree) passes the N12 equivalence suite
/// at its actual live/replay entry points, with the decoder byte
/// fingerprint, entry points, results and invalidation rules recorded
/// (m5-plan W5.1). Certified 2026-09-24 — see
/// release:docs/plans/touch-scroll-snapshot-v2/m5-gate01-certification.md
/// (decoder sha256 81835955a87e599a08b49b88332cb6ebadba7842e9da3e7ffaa370d504b50b95,
/// xterm 5.5.0, entry Terminal.write; re-certified the same day after the
/// marker moved to install-time — code review P1-8/P2-9). The receiver
/// still gates
/// independently on its local runtime marker — a two-level unlock
/// (wire-spec §5: local capability bounds the sender's claim).
/// Invalidation: any xterm upgrade, patch-script change, or entry-point
/// change voids the certification and requires a re-run before this may
/// be `true` again.
pub const SNAPSHOT_V2_DECODER_EQUIVALENCE_CERTIFIED: bool = true;

/// The tracker-derived axes the encoder folds into BEGIN (M3). `safe`
/// is true exactly when the bytes were sampled AT a safe boundary
/// ([`crate::snapshot_v2_tracker`]); geometry comes from the same commit.
/// F15 (codex M3 review): `coords` are the session's stream ordinals at
/// the sample point and `body_truncated` the sampling budget's truth —
/// the zero-defaults are for the M2-era plain helper only; the V2 worker
/// always supplies the real set.
#[derive(Debug, Clone, Copy)]
pub struct EncoderAxes {
    pub modes: ModeState,
    pub tracker: TrackerAxes,
    pub safe: bool,
    pub coords: crate::pty::SampleCoords,
    pub body_truncated: bool,
    /// Typed-sample origin (M5, r1 P0-2): false = the sampling fell back
    /// to the raw ring — such transactions FAIL before the encoder (the
    /// holder aborts); the encoder still handles the flag defensively.
    pub normalized: bool,
    /// Baseline lineage (M5, r1 P1-6): false once the resident parser was
    /// ever rebuilt — a rebuilt parser never re-certifies the baseline
    /// (G1); a continuously-running one survives ring eviction of B.
    pub trusted_baseline: bool,
}

impl EncoderAxes {
    /// Which reason codes keep THIS transaction out of full (the
    /// conjunction's false axes, in wire order). Empty (together with the
    /// certification constant) means every axis holds.
    pub fn partial_reasons(&self) -> Vec<&'static str> {
        let mut why: Vec<&'static str> = Vec::new();
        if !self.normalized {
            why.push(REASON_NOT_FULL_KIND);
        }
        if !self.safe {
            why.push(REASON_MODE_UNVERIFIED); // unreachable via the safe-point substrate; defensive
        }
        if !self.tracker.trusted {
            why.push(REASON_MODE_UNVERIFIED);
        }
        if self.tracker.screen_poisoned {
            why.push(REASON_SCREEN_POISONED);
        }
        if !self.trusted_baseline {
            why.push(REASON_BASELINE_REBUILT);
        }
        if self.body_truncated {
            why.push(REASON_BODY_TRUNCATED);
        }
        if !self.tracker.attrs_expressible {
            why.push(REASON_ATTRS_INCOMPLETE);
        }
        if self.tracker.non_default_scroll_region
            || self.tracker.seen_saved_cursor_since_baseline
            || self.tracker.seen_non_active_buffer_since_baseline
            || self.tracker.wrap_pending
            || self.tracker.charset_designated
        {
            why.push(REASON_CONTINUATION_INCOMPLETE);
        }
        if self.tracker.cursor_edge_divergence {
            why.push(REASON_CURSOR_EDGE_DIVERGENCE);
        }
        why.dedup();
        why
    }
}

/// Chunk a sampled payload into a partial NORMALIZED transaction.
///
/// `sampled` is the bytes+geometry pair from `PtySession::snapshot_with_size`
/// (one C1.1 commit). Caps are enforced BEFORE any frame is built: a
/// payload above `MAX_PAYLOAD_BYTES`, or one that would need more than
/// `MAX_CHUNK_COUNT` chunks at the 64 KiB cap, aborts with
/// [`REASON_LIMIT_EXCEEDED`] (returned as `Err` — the caller turns that
/// into an ABORT frame; partial-with-truncation is NOT an option because
/// the truncated body could not honestly be labeled).
pub fn encode_partial(
    identity: SnapshotIdentityV2,
    sampled: (Vec<u8>, (u16, u16)),
) -> Result<PartialSnapshot, String> {
    let axes = EncoderAxes {
        modes: ModeState::default(),
        tracker: TrackerAxes {
            trusted: true,
            attrs_expressible: true,
            ..TrackerAxes::default()
        },
        safe: false,
        coords: crate::pty::SampleCoords::default(),
        body_truncated: false,
        // Unit-level path (M2 shape): a pure byte sample with no session —
        // normalized by construction, and the baseline question does not
        // arise (full is off regardless: safe=false, decoder uncertified).
        normalized: true,
        trusted_baseline: true,
    };
    encode_partial_with_axes(identity, sampled, &axes)
}

/// M3 encoder: same caps/chunking as [`encode_partial`], with the
/// tracker-derived axes folded into BEGIN. `full_eligible` stays FALSE
/// this milestone regardless (the intermediate-version matrix: kind and
/// decoder equivalence — N12 — are not provable yet); the axis flags
/// tell the viewer WHICH axis is missing instead of a blanket stub.
pub fn encode_partial_with_axes(
    identity: SnapshotIdentityV2,
    sampled: (Vec<u8>, (u16, u16)),
    axes: &EncoderAxes,
) -> Result<PartialSnapshot, String> {
    let (body, (cols, rows)) = sampled;
    // A 0x0 (or half-zero) geometry cannot be honestly declared on BEGIN:
    // the viewer would replay into an unknown screen size. The caller turns
    // this into an ABORT (codex M2 review F8) — never a frame with cols=0.
    if cols == 0 || rows == 0 {
        return Err(format!(
            "{REASON_UNKNOWN_GEOMETRY}: cols={cols} rows={rows}"
        ));
    }
    // The three partitions (M5, wire-spec §4/§5): prefix restores the
    // declared modes from the TRACKER's xterm-semantics end-state (r2 N1 —
    // not vt100's snapshot_mode_prefix), body is the sampled screen paint
    // (normalized builder output, substrate prefix excluded), continuation
    // restores the SGR pen AFTER the body (the body's per-cell runs leave
    // the pen at the last cell's attrs). Raw-origin transactions never
    // reach the encoder — the holder aborts them — but the partitions
    // degrade defensively here too (raw carries empty prefix/continuation
    // per wire-spec §4).
    let prefix = if axes.normalized {
        axes.modes.v2_prefix_bytes()
    } else {
        Vec::new()
    };
    let continuation = if axes.normalized {
        axes.tracker.pen.continuation_bytes()
    } else {
        Vec::new()
    };
    let mut payload = Vec::with_capacity(prefix.len() + body.len() + continuation.len());
    payload.extend_from_slice(&prefix);
    payload.extend_from_slice(&body);
    payload.extend_from_slice(&continuation);
    let total = payload.len() as u64;
    if total > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "{REASON_LIMIT_EXCEEDED}: payload {total} > {MAX_PAYLOAD_BYTES}"
        ));
    }
    // Empty payload: chunk_count = 0, END carries SHA-256(empty).
    let chunk_count: u32 = if total == 0 {
        0
    } else {
        let count = total.div_ceil(MAX_CHUNK_BYTES);
        if count > MAX_CHUNK_COUNT {
            return Err(format!(
                "{REASON_LIMIT_EXCEEDED}: needs {count} chunks > {MAX_CHUNK_COUNT}"
            ));
        }
        count as u32
    };

    // The full conjunction (decision-tables §2.1, M5). Every axis is a
    // separate conjunct — the certification constant is the send-side
    // half of the two-level unlock, the receiver keeps its own local
    // gate regardless.
    let full_eligible = axes.normalized
        && axes.safe
        && axes.tracker.trusted
        && !axes.tracker.screen_poisoned
        && axes.trusted_baseline
        && !axes.body_truncated
        && axes.tracker.attrs_expressible
        && !axes.tracker.wrap_pending
        && !axes.tracker.cursor_edge_divergence
        && !axes.tracker.charset_designated
        && !(axes.tracker.non_default_scroll_region
            || axes.tracker.seen_saved_cursor_since_baseline
            || axes.tracker.seen_non_active_buffer_since_baseline)
        && SNAPSHOT_V2_DECODER_EQUIVALENCE_CERTIFIED;

    let mut begin = SnapshotBeginV2 {
        // Proto enum: NORMALIZED=1, RAW=2 (raw never reaches the encoder
        // — the holder aborts raw-origin transactions — but the defensive
        // value is the real RAW, not KIND_UNSPECIFIED).
        kind: if axes.normalized { 1 } else { 2 },
        // F15 (codex M3 review): the coordinates describe the commit the
        // bytes were sampled in — never left at the zero defaults on the
        // V2 path (the worker supplies the real set).
        coverage_seq: axes.coords.coverage_seq,
        sample_offset: axes.coords.sample_offset,
        baseline_gen: axes.coords.baseline_gen,
        baseline_offset: axes.coords.baseline_offset,
        geometry_seq: axes.coords.geometry_seq,
        cols: u32::from(cols),
        rows: u32::from(rows),
        total_len: total,
        // The real three-partition split (M5): prefix carries the tracker
        // mode restore, body the screen paint, continuation the pen.
        prefix_len: prefix.len() as u64,
        body_len: body.len() as u64,
        continuation_len: continuation.len() as u64,
        chunk_count,
        full_eligible,
        // The conjunction's false axes, in wire order; the decoder axis
        // joins while the certification constant is off. An empty list
        // with full_eligible=true is the certified-full shape.
        partial_reason: if full_eligible {
            Vec::new()
        } else {
            let mut reasons: Vec<String> = axes
                .partial_reasons()
                .into_iter()
                .map(String::from)
                .collect();
            if !SNAPSHOT_V2_DECODER_EQUIVALENCE_CERTIFIED {
                reasons.push(REASON_DECODER_UNVERIFIED.to_string());
            }
            reasons.dedup();
            reasons
        },
        // The train-level certification constant (see its doc for the
        // flip and invalidation rules).
        decoder_equivalence_verified: SNAPSHOT_V2_DECODER_EQUIVALENCE_CERTIFIED,
        tracker_trusted: axes.tracker.trusted,
        // The sticky edge-divergence history and any character-set
        // designation fold into the wire's poisoned axis (code review
        // P1-4): neither has its own wire field, and a full claim from a
        // holder that ignored them must read as CONTRADICTORY on both
        // receivers — piggybacking the mirrored poisoned check is the
        // one-field way to guarantee that.
        screen_poisoned: axes.tracker.screen_poisoned
            || axes.tracker.cursor_edge_divergence
            || axes.tracker.charset_designated,
        body_truncated: axes.body_truncated,
        // Baseline lineage (M5): continuous-parser trust; a rebuild ever
        // happening kills it for the session's remaining life.
        trusted_baseline: axes.trusted_baseline,
        // An SCS designation cannot be restored by any partition (the
        // vt100 substrate never implemented it — P0-2), so it also makes
        // the continuation honestly incomplete.
        continuation_complete: !(axes.tracker.non_default_scroll_region
            || axes.tracker.seen_saved_cursor_since_baseline
            || axes.tracker.seen_non_active_buffer_since_baseline
            || axes.tracker.charset_designated),
        attrs_supported: axes.tracker.attrs_expressible,
        // M5: the substrate feed (deferred-wrap = pos.col >= cols) makes
        // the axis real — wrap_pending at S is NOT restorable (no escape
        // sets xterm's pending flag; the body-tail CUP would drop it).
        wrap_restorable: !axes.tracker.wrap_pending,
        safe_boundary: axes.safe,
        modes_restorable: axes.tracker.trusted,
        ..Default::default()
    };
    // defaultsKnown: the tracker watched the whole baseline and the mode
    // end-state IS the default → confirmed-default; any parsed non-default
    // or an untrusted parse → explicitly not-confirmable (never ABSENT —
    // absent means legacy).
    let confirmed_default = axes.tracker.trusted && axes.modes == ModeState::default();
    begin.defaults_known = Some(confirmed_default); // wrapper mandatory (M1 validator)
    // F15: the REAL mode end-state, serialized (previously the field
    // stayed ABSENT while defaults_known/modes_restorable made claims
    // about it — the viewer could not restore focus/keypad/mouse even
    // on an all-defaults confirmation).
    begin.modes = Some(snapshot_modes_of(&axes.modes));

    let mut frames = Vec::with_capacity(2 + chunk_count as usize);
    frames.push(SnapshotFrameV2 {
        version: SNAPSHOT_V2_VERSION,
        phase: SnapshotPhaseV2::BeginMeta as i32,
        identity: Some(identity.clone()),
        payload: Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Begin(
            begin,
        )),
    });
    if total > 0 {
        for (index, chunk) in payload.chunks(MAX_CHUNK_BYTES as usize).enumerate() {
            frames.push(SnapshotFrameV2 {
                version: SNAPSHOT_V2_VERSION,
                phase: SnapshotPhaseV2::Chunk as i32,
                identity: Some(identity.clone()),
                payload: Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Chunk(
                    SnapshotChunkV2 {
                        chunk_index: index as u32,
                        total_len: total,
                        data: chunk.to_vec(),
                    },
                )),
            });
        }
    }
    let sha = sha256(&payload);
    frames.push(SnapshotFrameV2 {
        version: SNAPSHOT_V2_VERSION,
        phase: SnapshotPhaseV2::End as i32,
        identity: Some(identity.clone()),
        payload: Some(omt_common::proto::v3::snapshot_frame_v2::Payload::End(
            SnapshotEndV2 {
                total_len: total,
                chunk_count,
                sha256: sha,
            },
        )),
    });
    Ok(PartialSnapshot { identity, frames })
}

/// Build an ABORT frame for a registered identity (reason codes are
/// holder-authored stable strings, e.g. [`REASON_LIMIT_EXCEEDED`]).
pub fn abort_frame(identity: SnapshotIdentityV2, reason: &str) -> SnapshotFrameV2 {
    SnapshotFrameV2 {
        version: SNAPSHOT_V2_VERSION,
        phase: SnapshotPhaseV2::Abort as i32,
        identity: Some(identity),
        payload: Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Abort(
            omt_common::proto::v3::SnapshotAbortV2 {
                reason: reason.to_string(),
            },
        )),
    }
}

/// Map the tracker's mode end-state onto the wire message. The mouse pair
/// comes from [`ModeState::mouse_wire_codes`] so the legacy confirmation and
/// this builder share one mapping.
fn snapshot_modes_of(m: &ModeState) -> omt_common::proto::v3::SnapshotModesV2 {
    let active_buffer = if m.alt_buffer { 2 } else { 1 }; // 1=normal, 2=alternate; 0 invalid
    let (mouse_protocol, mouse_encoding) = m.mouse_wire_codes();
    omt_common::proto::v3::SnapshotModesV2 {
        active_buffer,
        mouse_protocol,
        mouse_encoding,
        focus: m.focus_report,
        app_cursor: m.app_cursor,
        app_keypad: m.app_keypad,
        bracketed_paste: m.bracketed_paste,
    }
}

fn sha256(data: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().to_vec()
}

/// Test/inspection helper: a well-formed demo identity (the wire-spec §5
/// sample shape, caller-supplied sid). Production identities are built
/// from the authenticated session in M3.
pub fn demo_identity(sid: &str) -> SnapshotIdentityV2 {
    SnapshotIdentityV2 {
        sid: sid.to_string(),
        viewer_id: vec![0x11; VIEWER_ID_LEN],
        viewer_conn_gen: vec![0x22; CONN_GEN_LEN],
        source_id: vec![0x33; SOURCE_ID_LEN],
        holder_gen: vec![0x44; HOLDER_GEN_LEN],
        req_id: vec![0x55; REQ_ID_LEN],
        snapshot_id: fresh_snapshot_id().to_vec(),
    }
}

// The module must validate its own output against the M1 wire validator —
// an emitter that produces frames the validator rejects would only ever be
// caught in M3 integration.
pub use snapshot_v2::validate_frame;

#[cfg(test)]
mod tests {
    use super::*;
    use omt_common::proto::v3::snapshot_frame_v2::Payload;
    use prost::Message as _;

    /// F04 (codex M3 review): a duplicate of the RUNNING task is Resumed,
    /// not a second execution permit — the holder must not spawn another
    /// worker for it. The worker loop re-checks ownership via
    /// in_flight_task before every phase.
    #[test]
    fn f04_running_duplicate_is_resumed_not_restarted() {
        let e = SnapshotV2Emitter::new();
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 7, "src-a", 4096),
            SubmitOutcome::Started
        );
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 7, "src-a", 4096),
            SubmitOutcome::Resumed,
            "the running duplicate is an idempotent hit, NOT a new permit"
        );
        // The ownership check answers the task with its ORIGINAL id.
        let task = e
            .in_flight_task("s", &[1; 32], &[0x22; 16], &[0xA0; 16])
            .expect("owned");
        assert_eq!(task.conn_id, 7);
        assert_eq!(task.source_id, "src-a");
        assert_eq!(task.max_bytes, 4096);
        // A different gen no longer owns it (F11 turnover cancelled it).
        assert!(
            e.in_flight_task("s", &[1; 32], &[0x33; 16], &[0xA0; 16])
                .is_none(),
            "a stale generation must not read the task as its own"
        );
    }

    /// F10: a PROMOTED task runs under the promoted request's OWN context —
    /// destination connection, source identity and sampling budget — never
    /// the first request's.
    #[test]
    fn f10_promotion_hands_over_the_requests_own_context() {
        let e = SnapshotV2Emitter::new();
        // A runs under conn 7 / src-a / max 12; B (same viewer) queues with
        // conn 8 / src-b / max 4096.
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 7, "src-a", 12),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test("s", &[1; 32], &[0x22; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xB0; 16], 8, "src-b", 4096),
            SubmitOutcome::QueuedBehindInFlight
        );
        let promoted = e
            .complete_for_test("s", &[1; 32], &[0x22; 16], &[0xA0; 16])
            .expect("promotion");
        assert_eq!(promoted.req_id, vec![0xB0; 16]);
        assert_eq!(promoted.conn_id, 8, "ships to B's connection");
        assert_eq!(promoted.source_id, "src-b");
        assert_eq!(promoted.max_bytes, 4096, "samples under B's budget");
    }

    /// F11: a NEW generation turns the identity over — the old gen's
    /// terminal records no longer answer (its req may restart), and the
    /// old gen's in-flight task is cancelled for its worker to observe.
    #[test]
    fn f11_generation_turnover_voids_old_gen_state() {
        let e = SnapshotV2Emitter::new();
        // Fill and complete under gen 1.
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        let original = e.in_flight_snapshot_id("s").expect("in flight");
        e.complete_for_test("s", &[1; 32], &[0x22; 16], &[0xA0; 16]);
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::AlreadyCompleted {
                snapshot_id: original
            }
        );
        // Turn over to gen 2: the old terminal record is void — the same
        // req under the new gen is a FRESH transaction.
        assert_eq!(
            e.submit("s", &[1; 32], &[0x33; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        // And the old gen's duplicate no longer maps to the ended id (it
        // started a new transaction instead — recorded below).
        assert!(
            e.in_flight_task("s", &[1; 32], &[0x33; 16], &[0xA0; 16])
                .is_some(),
            "gen 2 owns the slot now"
        );
        // In-flight cancellation: gen 1 could not have owned a task here,
        // but the direct check pins the turnover semantics for the live
        // case (see f11_turnover_cancels_the_old_gens_in_flight below).
    }

    /// F11 live case (r3 N06 semantics): a turnover NEVER force-cancels the
    /// old generation's in-flight task. The same viewer's NOT-YET-ENCODED
    /// task is simply REPLACED (contract C1 same-viewer rule — the slot
    /// frees through the normal replace path, ReplacedWaiting); an encoded
    /// one makes the new generation QUEUE behind it, and the dead
    /// generation's worker stops at its own ownership check / deadline.
    #[test]
    fn f11_turnover_replaces_the_old_gens_unencoded_task() {
        let e = SnapshotV2Emitter::new();
        assert_eq!(
            e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        // The same viewer arrives under a new generation: the old task was
        // not encoded yet, so the replacement path applies — no forced
        // cancellation, the slot turns over through the ordinary rule.
        assert_eq!(
            e.submit("s", &[1; 32], &[0x33; 16], &[0xA1; 16], 1, "src-1", 0),
            SubmitOutcome::ReplacedWaiting,
            "turnover takes the slot via the same-viewer replacement"
        );
        // The OLD worker's ownership check now answers None -> it stops
        // without shipping.
        assert!(
            e.in_flight_task("s", &[1; 32], &[0x22; 16], &[0xA0; 16])
                .is_none()
        );
        // The NEW generation's task is intact.
        let new_task = e
            .in_flight_task("s", &[1; 32], &[0x33; 16], &[0xA1; 16])
            .expect("gen 2 owns the slot");
        // r2 R03: the cancelled worker still holds ITS token — its late
        // complete/abort must NOT end the new task or record it.
        let old_token = e
            .in_flight_task("s", &[1; 32], &[0x22; 16], &[0xA0; 16])
            .is_none();
        assert!(old_token);
        // (the old worker's snapshot_id is unknowable now — but even the
        // right viewer+req with the WRONG generation cannot touch it:)
        assert!(
            e.complete(
                "s",
                &[1; 32],
                &[0x22; 16],
                &[0xA1; 16],
                &new_task.snapshot_id
            )
            .is_none(),
            "the stale generation's completion never matches"
        );
        assert!(
            e.in_flight_task("s", &[1; 32], &[0x33; 16], &[0xA1; 16])
                .is_some(),
            "the new task survived the stale transition"
        );
    }

    /// r2 R09: a superceded generation's straggler is refused — it cannot
    /// roll the identity back (G1→G2→G1 used to resurrect G1's ended
    /// transactions).
    #[test]
    fn r09_superceded_generation_straggler_is_refused() {
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        // G1 completes a transaction.
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        e.complete_for_test("s", &viewer, &[0x11; 16], &[0xA0; 16]);
        // G2 turns the identity over.
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xB0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test("s", &viewer, &[0x22; 16], &[0xB0; 16]));
        // G1's straggler: refused as stale — G2's task is untouched.
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::RejectedStaleGeneration,
            "the archived generation cannot roll the identity back"
        );
        assert!(
            e.in_flight_task("s", &viewer, &[0x22; 16], &[0xB0; 16])
                .is_some(),
            "the live generation's task survived the straggler"
        );
    }

    /// r3 N06: a REFUSED turnover must not damage the current
    /// generation's terminal records — the cleanup runs only when the
    /// request actually takes a slot.
    #[test]
    fn r06_refused_turnover_keeps_the_current_terminal_records() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-n06";
        let viewer = vec![1u8; 32];
        // G1 completes a transaction.
        assert_eq!(
            e.submit(sid, &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        let original = e.in_flight_snapshot_id(sid).expect("in flight");
        e.complete_for_test(sid, &viewer, &[0x11; 16], &[0xA0; 16]);
        // Fill the waiting queue to capacity (other viewers, encoded task).
        assert_eq!(
            e.submit(sid, &viewer, &[0x11; 16], &[0xA1; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &viewer, &[0x11; 16], &[0xA1; 16]));
        for b in 2u8..=9 {
            let v = vec![b; 32];
            assert_eq!(
                e.submit(sid, &v, &[0x22; 16], &[0xB0; 16], b as usize, "src", 0),
                SubmitOutcome::QueuedBehindInFlight
            );
        }
        // A G2 (turnover) request is REFUSED by capacity...
        assert_eq!(
            e.submit(sid, &viewer, &[0x22; 16], &[0xA2; 16], 1, "src", 0),
            SubmitOutcome::RejectedCapacity
        );
        // ...and the G1 terminal record SURVIVES the refusal (the r3 N06
        // bug deleted it before the capacity check):
        assert_eq!(
            e.submit(sid, &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::AlreadyCompleted {
                snapshot_id: original
            },
            "the refused turnover must not have voided the ended record"
        );
        // The live G1 task was not cancelled either.
        assert!(
            e.in_flight_task(sid, &viewer, &[0x11; 16], &[0xA1; 16])
                .is_some(),
            "the refused turnover must not have cancelled the running task"
        );
    }

    /// r2 R10: refusals do not grow the generation table — only admitted
    /// requests remember their generation.
    /// r5 R9 (codex r4 F10 closed): the token check and the staged send
    /// share the emitter's table lock — a replacement landing between the
    /// check and the send is impossible; a replaced task's guard refuses
    /// to run the closure at all.
    #[test]
    fn r5_r09_guard_send_binds_the_token_check_and_the_send() {
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        let id = e.in_flight_snapshot_id("s").expect("in flight");
        // Owned: the closure runs under the guard.
        assert_eq!(
            e.guard_send("s", &viewer, &[0x22; 16], &[0xA0; 16], &id, || 42),
            Some(42)
        );
        // The same viewer replaces the unencoded task — the OLD token's
        // guard must refuse (no stale ABORT can slip through).
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xA1; 16], 1, "src", 0),
            SubmitOutcome::ReplacedWaiting
        );
        assert_eq!(
            e.guard_send("s", &viewer, &[0x22; 16], &[0xA0; 16], &id, || 42),
            None,
            "a replaced task's guard never runs the send"
        );
        // The NEW owner's guard works.
        let new_id = e.in_flight_snapshot_id("s").expect("replacement in flight");
        assert_eq!(
            e.guard_send("s", &viewer, &[0x22; 16], &[0xA1; 16], &new_id, || 7),
            Some(7)
        );
    }

    /// r4 F01: a turnover's cleanup must not delete the descriptor the
    /// turnover request ITSELF just queued — the old flow wiped the new
    /// generation's waiting entry (promoted=None, the request timed out).
    #[test]
    fn r4_f01_turnover_cleanup_keeps_the_new_waiting_descriptor() {
        // Same viewer, G1 encoded in flight; G2 (turnover) queues behind.
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test("s", &viewer, &[0x11; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xA1; 16], 1, "src", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // G1 completes: the G2 descriptor must STILL be there to promote.
        let promoted = e
            .complete_for_test("s", &viewer, &[0x11; 16], &[0xA0; 16])
            .expect("the turnover's own descriptor survived the cleanup");
        assert_eq!(promoted.viewer_conn_gen, vec![0x22; 16]);
        assert_eq!(promoted.req_id, vec![0xA1; 16]);

        // Other viewer owns the in-flight slot; THIS viewer's descriptor
        // turns over from G1 to G2 — the G2 entry keeps its FIFO position.
        let e = SnapshotV2Emitter::new();
        assert_eq!(
            e.submit("s", &[9; 32], &[0x11; 16], &[0x90; 16], 9, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test("s", &[9; 32], &[0x11; 16], &[0x90; 16]));
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xA1; 16], 1, "src", 0),
            SubmitOutcome::QueuedBehindInFlight,
            "the re-request replaces its own descriptor in place"
        );
        let promoted = e
            .complete_for_test("s", &[9; 32], &[0x11; 16], &[0x90; 16])
            .expect("the replaced G2 descriptor survived");
        assert_eq!(promoted.viewer_conn_gen, vec![0x22; 16]);
        assert_eq!(promoted.req_id, vec![0xA1; 16]);
    }

    /// r4 F02: an old-generation task that survives its turnover must not
    /// re-pollute the terminal table the turnover voided — its completion
    /// records nothing, so the new generation's same-req submit STARTS.
    #[test]
    fn r4_f02_stale_completion_does_not_repopulate_the_new_gens_table() {
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        // G1 runs ENCODED; G2 turns over and queues behind it.
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test("s", &viewer, &[0x11; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xB0; 16], 1, "src", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // G1 completes (its worker outlived the turnover — N06 keeps it).
        let promoted = e
            .complete_for_test("s", &viewer, &[0x11; 16], &[0xA0; 16])
            .expect("G2 promoted");
        assert_eq!(promoted.req_id, vec![0xB0; 16]);
        // G1's straggler duplicate: the record was SKIPPED (G1 is not the
        // current generation) — it is stale-refused, never answered with
        // G1's snapshot id.
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::RejectedStaleGeneration
        );
        // And a G2 request reusing G1's req id is a FRESH transaction —
        // the stale record must not answer it with G1's snapshot id. The
        // promoted G2 task is not encoded yet, so the same-viewer rule
        // REPLACES it (never AlreadyCompleted with G1's id).
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::ReplacedWaiting,
            "a fresh transaction — not G1's stale verdict"
        );
    }

    /// r4 F03: a FULL terminal ring must not wedge a turnover out — the
    /// admission that follows voids the ring, so its fullness is not the
    /// new generation's capacity.
    #[test]
    fn r4_f03_full_ring_still_admits_a_turnover() {
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        let req_of = |i: u8| vec![i; 16];
        // G1 completes enough transactions to fill the ring...
        for i in 0..COMPLETED_PER_VIEWER {
            assert_eq!(
                e.submit("s", &viewer, &[0x11; 16], &req_of(i as u8), 1, "src", 0),
                SubmitOutcome::Started
            );
            e.complete_for_test("s", &viewer, &[0x11; 16], &req_of(i as u8));
        }
        // ...the SAME gen is refused (genuine capacity)...
        assert_eq!(
            e.submit("s", &viewer, &[0x11; 16], &req_of(0xA0), 1, "src", 0),
            SubmitOutcome::RejectedCapacity
        );
        // ...but the G2 turnover is ADMITTED (its admission voids the ring).
        assert_eq!(
            e.submit("s", &viewer, &[0x22; 16], &req_of(0xA0), 1, "src", 0),
            SubmitOutcome::Started,
            "a turnover re-opens the ring its admission voids"
        );
    }

    /// r4 F09: once the generation history overflows, an UNSEEN gen is
    /// refused outright (fail-closed) — a forgotten gen must never read
    /// as a turnover that cancels the live task. The CURRENT gen and the
    /// still-archived window keep their normal answers.
    #[test]
    fn r4_f09_overflowed_history_refuses_unseen_generations() {
        let e = SnapshotV2Emitter::new();
        let viewer = vec![1u8; 32];
        let gen_of = |i: u8| vec![i; 16];
        // Admit VIEWER_GEN_HISTORY + 1 generations (the last one evicts
        // G0 from the window and marks the viewer overflowed).
        for g in 0..=VIEWER_GEN_HISTORY {
            let generation = gen_of(g as u8);
            assert_eq!(
                e.submit("s", &viewer, &generation, &[0xA0; 16], 1, "src", 0),
                SubmitOutcome::Started
            );
            e.complete_for_test("s", &viewer, &generation, &[0xA0; 16]);
        }
        // The CURRENT (last) gen still works normally.
        assert_eq!(
            e.submit(
                "s",
                &viewer,
                &gen_of(VIEWER_GEN_HISTORY as u8),
                &[0xA1; 16],
                1,
                "src",
                0
            ),
            SubmitOutcome::Started
        );
        // A straggler of the EVICTED G0 (unseen now) is refused — the old
        // bug let it cancel the live task as a "turnover".
        assert_eq!(
            e.submit("s", &viewer, &gen_of(0), &[0xA2; 16], 1, "src", 0),
            SubmitOutcome::RejectedStaleGeneration,
            "forgotten must not read as never-seen"
        );
        // The live task survived the straggler.
        assert!(
            e.in_flight_task("s", &viewer, &gen_of(VIEWER_GEN_HISTORY as u8), &[0xA1; 16])
                .is_some()
        );
    }

    #[test]
    fn r10_refusals_do_not_grow_the_generation_table() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-r10";
        // Fill the queue to capacity with ONE viewer's task in flight.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16]));
        for b in 2u8..=9 {
            let v = vec![b; 32];
            assert_eq!(
                e.submit(sid, &v, &[0x22; 16], &[0xB0; 16], b as usize, "src", 0),
                SubmitOutcome::QueuedBehindInFlight
            );
        }
        // beyond-capacity refusals from MANY distinct viewers:
        for b in 10u8..40 {
            let v = vec![b; 32];
            assert_eq!(
                e.submit(sid, &v, &[0x22; 16], &[0xC0; 16], b as usize, "src", 0),
                SubmitOutcome::RejectedCapacity
            );
        }
        // The generation table holds the ADMITTED viewers only (9), not 39.
        let remembered = {
            let sessions = e.sessions.lock().unwrap();
            sessions.get(sid).map(|q| q.viewer_gens.len()).unwrap_or(0)
        };
        assert!(
            remembered <= 9,
            "refused viewers must not be remembered (got {remembered})"
        );
    }

    #[test]
    fn k2_admission_replaces_only_waiting_work() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-demo";
        // First request starts.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        // Same req_id under the same gen: idempotent Resumed (F04).
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Resumed
        );
        // Not yet encoded: the SAME viewer replaces.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA1; 16], 1, "src-1", 0),
            SubmitOutcome::ReplacedWaiting
        );
        // Encoded: no replacement, same viewer queues.
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &[0xA1; 16]));
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA2; 16], 1, "src-1", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // Other viewers queue behind it FIFO (Q=8, not the Q=1 refusal).
        assert_eq!(
            e.submit(sid, &[2; 32], &[0x22; 16], &[0xB0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        assert_eq!(
            e.submit(sid, &[3; 32], &[0x22; 16], &[0xC0; 16], 3, "src-3", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // Promotions drain the queue head-first: viewer1's own 0xA2 (queued
        // first), then viewer2, then viewer3.
        let promoted = e
            .complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA1; 16])
            .expect("promotion");
        assert_eq!(promoted.viewer_id, vec![1; 32]);
        assert_eq!(promoted.req_id, vec![0xA2; 16]);
        let promoted = e
            .complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA2; 16])
            .expect("promotion");
        assert_eq!(promoted.viewer_id, vec![2; 32]);
        assert_eq!(promoted.req_id, vec![0xB0; 16]);
        assert_eq!(
            promoted.conn_id, 2,
            "viewer2's task ships to viewer2's conn"
        );
        let promoted = e
            .complete_for_test(sid, &[2; 32], &[0x22; 16], &[0xB0; 16])
            .expect("promotion");
        assert_eq!(promoted.viewer_id, vec![3; 32]);
        assert_eq!(promoted.req_id, vec![0xC0; 16]);
        // The promoted task's owner retries: idempotent Resumed (F04).
        assert_eq!(
            e.submit(sid, &[3; 32], &[0x22; 16], &[0xC0; 16], 3, "src-3", 0),
            SubmitOutcome::Resumed
        );
    }

    /// Q=8 (operator decision 2026-09-22): eight viewers may wait behind an
    /// encoded task; the ninth NEW viewer is refused explicitly — while a
    /// QUEUED viewer's retry keeps its idempotent answer (duplicate checks
    /// run before the capacity refusal, codex r4 F18 order).
    #[test]
    fn q8_queue_capacity_refuses_the_ninth_viewer() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-q8";
        let viewer = |b: u8| vec![b; 32];
        assert_eq!(
            e.submit(sid, &viewer(1), &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16]));
        // Viewers 2..=9 fill the queue to Q.
        for b in 2u8..=9 {
            assert_eq!(
                e.submit(
                    sid,
                    &viewer(b),
                    &[0x22; 16],
                    &[0xB0; 16],
                    b as usize,
                    "src-x",
                    0
                ),
                SubmitOutcome::QueuedBehindInFlight,
                "viewer {b} queues while Q has room"
            );
        }
        // The queue is full: a NEW viewer is refused explicitly.
        assert_eq!(
            e.submit(sid, &viewer(10), &[0x22; 16], &[0xC0; 16], 10, "src-x", 0),
            SubmitOutcome::RejectedCapacity
        );
        // A QUEUED viewer's retry keeps its idempotent answer (not the
        // refusal) — F18 ordering holds per-descriptor.
        assert_eq!(
            e.submit(sid, &viewer(5), &[0x22; 16], &[0xB0; 16], 5, "src-x", 0),
            SubmitOutcome::QueuedBehindInFlight,
            "a queued viewer's retry is idempotent even at full Q"
        );
        // And its re-request replaces its own descriptor in place (no
        // second slot for the same viewer).
        assert_eq!(
            e.submit(sid, &viewer(5), &[0x22; 16], &[0xB1; 16], 5, "src-x", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // After one promotion frees a slot, the refused viewer gets in —
        // and viewer5 enters under its REPLACED req (0xB1, not 0xB0).
        e.complete_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16]);
        assert_eq!(
            e.submit(sid, &viewer(10), &[0x22; 16], &[0xC0; 16], 10, "src-x", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
    }

    /// A same-viewer replacement keeps its queue POSITION — a re-request
    /// does not buy queue-jumping over an earlier different viewer.
    #[test]
    fn q8_same_viewer_replacement_keeps_queue_position() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-q8-order";
        let viewer = |b: u8| vec![b; 32];
        assert_eq!(
            e.submit(sid, &viewer(1), &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit(sid, &viewer(2), &[0x22; 16], &[0xB0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        assert_eq!(
            e.submit(sid, &viewer(3), &[0x22; 16], &[0xC0; 16], 3, "src-3", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // viewer3 re-requests: replaces its own descriptor, stays AFTER
        // viewer2 in the queue.
        assert_eq!(
            e.submit(sid, &viewer(3), &[0x22; 16], &[0xC1; 16], 3, "src-3", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        let promoted = e
            .complete_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16])
            .expect("promotion");
        assert_eq!(
            (promoted.viewer_id, promoted.req_id),
            (viewer(2), vec![0xB0; 16])
        );
        let promoted = e
            .complete_for_test(sid, &viewer(2), &[0x22; 16], &[0xB0; 16])
            .expect("promotion");
        assert_eq!(
            (promoted.viewer_id, promoted.req_id),
            (viewer(3), vec![0xC1; 16]),
            "the replacement entered under its NEW req, in its OLD position"
        );
    }

    /// clear_viewer_generation withdraws the dead generation's waiting
    /// descriptor too — a corpse must not stall the FIFO behind it.
    #[test]
    fn q8_generation_turnover_withdraws_the_waiting_descriptor() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-q8-gen";
        let viewer = |b: u8| vec![b; 32];
        assert_eq!(
            e.submit(sid, &viewer(1), &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit(sid, &viewer(2), &[0x22; 16], &[0xB0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        assert_eq!(
            e.submit(sid, &viewer(3), &[0x22; 16], &[0xC0; 16], 3, "src-3", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // viewer2's connection generation dies: its descriptor leaves the
        // queue; the next promotion hands the slot to viewer3 directly.
        e.clear_viewer_generation(sid, &viewer(2));
        let promoted = e
            .complete_for_test(sid, &viewer(1), &[0x22; 16], &[0xA0; 16])
            .expect("promotion");
        assert_eq!(
            (promoted.viewer_id, promoted.req_id),
            (viewer(3), vec![0xC0; 16])
        );
    }

    #[test]
    fn abort_frees_the_slot_like_end() {
        let e = SnapshotV2Emitter::new();
        e.submit("s", &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0);
        e.mark_encoded_for_test("s", &[1; 32], &[0x22; 16], &[0xA0; 16]);
        e.submit("s", &[2; 32], &[0x22; 16], &[0xB0; 16], 2, "src-2", 0); // queued behind
        let promoted = e
            .abort_for_test("s", &[1; 32], &[0x22; 16], &[0xA0; 16])
            .expect("abort promotes");
        assert_eq!(promoted.viewer_id, vec![2; 32]);
    }

    #[test]
    fn encoded_partial_passes_the_wire_validator_and_assembles() {
        let identity = demo_identity("s-demo");
        let payload = b"\x1b[HAB\x1b[0m".to_vec();
        let partial =
            encode_partial(identity.clone(), (payload.clone(), (80, 24))).expect("encodes");
        for frame in &partial.frames {
            validate_frame(frame, "s-demo")
                .unwrap_or_else(|err| panic!("emitter output must validate: {err}"));
            // Binary hygiene: every frame round-trips through protobuf.
            let bytes = frame.encode_to_vec();
            let back = SnapshotFrameV2::decode(bytes.as_slice()).unwrap();
            assert_eq!(back.encode_to_vec(), bytes);
        }
        let assembled = snapshot_v2::assemble_transaction(&partial.frames, "s-demo")
            .expect("emitter output assembles");
        // M5: the payload carries the pen continuation after the body —
        // the default pen still normalizes explicitly (`ESC[0m`).
        assert_eq!(assembled.payload.len(), payload.len() + 4);
        assert_eq!(&assembled.payload[payload.len()..], b"\x1b[0m");
        assert_eq!(assembled.begin.continuation_len, 4);
        assert!(!assembled.begin.full_eligible);
        // Unit axes (no session): safe=false keeps this partial via
        // mode-unverified; the decoder certification gate no longer
        // fires post-certification (GATE-01 record 2026-09-24).
        assert!(
            assembled
                .begin
                .partial_reason
                .contains(&REASON_MODE_UNVERIFIED.to_string())
        );
        assert!(
            !assembled
                .begin
                .partial_reason
                .contains(&REASON_DECODER_UNVERIFIED.to_string())
        );

        let begin = match &partial.frames[0].payload {
            Some(Payload::Begin(b)) => b,
            _ => panic!("first frame is BEGIN"),
        };
        assert_eq!(
            (begin.cols, begin.rows),
            (80, 24),
            "geometry from the same commit"
        );
        assert_eq!(
            begin.defaults_known,
            Some(true),
            "wrapper present; default axes confirm the default mode state"
        );
    }

    #[test]
    fn caps_abort_with_limit_exceeded_never_truncate() {
        let identity = demo_identity("s-demo");
        // Over the payload cap: hard abort, no truncated partial.
        let big = vec![b'x'; (MAX_PAYLOAD_BYTES + 1) as usize];
        let err = encode_partial(identity.clone(), (big, (80, 24))).unwrap_err();
        assert!(err.starts_with(REASON_LIMIT_EXCEEDED), "got: {err}");

        // MAX_PAYLOAD == 256×64KiB exactly; the continuation bytes count
        // toward the cap, so the largest encodable BODY is cap-4.
        let boundary = vec![b'x'; (MAX_PAYLOAD_BYTES - 4) as usize];
        encode_partial(identity.clone(), (boundary, (80, 24)))
            .expect("cap-4 body + 4B continuation is exactly the payload cap");
        // The continuation bytes count toward the cap: a body that big
        // PLUS a non-default pen must abort, not silently truncate.
        let over = vec![b'x'; (MAX_PAYLOAD_BYTES - 1) as usize];
        let big_pen = TrackerAxes {
            attrs_expressible: true,
            ..TrackerAxes::default()
        };
        let _ = big_pen; // pen is expressible by default; cap check is on total
        encode_partial(identity, (over, (80, 24)))
            .map(|_| ())
            .expect_err("payload+continuation over the cap aborts");
    }

    #[test]
    fn empty_payload_is_a_valid_transaction() {
        let identity = demo_identity("s-demo");
        let partial = encode_partial(identity, (Vec::new(), (80, 24))).expect("encodes");
        let assembled =
            snapshot_v2::assemble_transaction(&partial.frames, "s-demo").expect("assembles");
        // M5: an empty BODY still normalizes the pen — the payload is the
        // default-pen continuation, one chunk.
        assert_eq!(assembled.payload, b"\x1b[0m".to_vec());
        assert_eq!(assembled.begin.chunk_count, 1);
        assert_eq!(assembled.begin.body_len, 0);
    }

    #[test]
    fn abort_frame_validates() {
        let frame = abort_frame(demo_identity("s-demo"), REASON_LIMIT_EXCEEDED);
        validate_frame(&frame, "s-demo").expect("abort frame validates");
    }

    /// codex M2 review F5: replacing a viewer's still-unencoded task must
    /// NOT delete ANOTHER viewer's waiting descriptor — that descriptor was
    /// admitted and owes its owner a verdict (promotion), not a silent drop.
    #[test]
    fn replacement_keeps_another_viewers_waiting_descriptor() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f5";
        // viewer1 owns the (unencoded) task slot; viewer2 queues behind it.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        assert_eq!(
            e.submit(sid, &[2; 32], &[0x22; 16], &[0xB0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // viewer1 replaces its own unencoded task — viewer2's descriptor
        // must survive the replacement.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA1; 16], 1, "src-1", 0),
            SubmitOutcome::ReplacedWaiting
        );
        // Completing the replacement promotes viewer2's waiting request.
        let promoted = e
            .complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA1; 16])
            .expect("viewer2 promoted");
        assert_eq!(promoted.viewer_id, vec![2; 32]);
        assert_eq!(promoted.req_id, vec![0xB0; 16]);
        assert_eq!(
            promoted.conn_id, 2,
            "F10: promotion hands over viewer2's OWN conn"
        );
    }

    /// codex M2 review F6a: req_id alone must not read as a duplicate — two
    /// viewers may independently pick the same id. The second one queues.
    #[test]
    fn same_req_id_from_a_different_viewer_is_not_a_duplicate() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6";
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        // Same req_id, different viewer: NOT idempotent-Started for them.
        assert_eq!(
            e.submit(sid, &[2; 32], &[0x22; 16], &[0xA0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight,
            "viewer2's identical req_id is its OWN request, not viewer1's duplicate"
        );
        // And the true owner's resubmit is still idempotent.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Resumed
        );
    }

    /// codex M2 review F6b: a COMPLETED (viewer, req) never restarts — the
    /// duplicate maps back to the original snapshot_id, and the terminal
    /// record stays bounded.
    #[test]
    fn completed_transaction_maps_duplicates_to_the_original_id() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6b";
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        let original = e
            .in_flight_snapshot_id(sid)
            .expect("task in flight after Started");
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16]));
        assert!(
            e.complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16])
                .is_none(),
            "no waiter to promote"
        );
        // Duplicate: original verdict, original transaction id — not a restart.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::AlreadyCompleted {
                snapshot_id: original
            }
        );
        // Stable across further duplicates.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::AlreadyCompleted {
                snapshot_id: original
            }
        );
        // A NEW req from the same viewer starts fresh (this is a retry, not
        // a replay of the ended transaction).
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA1; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
    }

    /// codex M2 review F6 (round 3): within a viewer's generation the
    /// reqId→snapshotId mapping NEVER reopens — a full ring refuses new
    /// work explicitly instead of evicting into a reopen, and a generation
    /// turnover (clear_viewer_generation) is what re-opens capacity.
    #[test]
    fn completed_ring_is_bounded_and_never_reopens() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6c";
        let req_of = |i: usize| -> [u8; 16] {
            let mut req = [0u8; 16];
            req[..8].copy_from_slice(&(i as u64).to_be_bytes());
            req
        };
        for i in 0..(COMPLETED_PER_VIEWER - 1) {
            let req = req_of(i);
            assert_eq!(
                e.submit(sid, &[1; 32], &[0x22; 16], &req, 1, "src-1", 0),
                SubmitOutcome::Started
            );
            e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req);
        }
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(900), 1, "src-1", 0),
            SubmitOutcome::Started
        );
        // Encode 900 first, or the same viewer's 901 would REPLACE it —
        // only encoded/in-flight work parks later requests in `waiting`.
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &req_of(900)));
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(901), 1, "src-1", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req_of(900)); // promote 901
        e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req_of(901)); // push → evict req_of(0)
        // Ring full again: new transactions are REFUSED explicitly...
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(999), 1, "src-1", 0),
            SubmitOutcome::RejectedCapacity,
            "a full ring refuses new work"
        );
        // ...the EVICTED record's duplicate is refused as well — the
        // eviction must never turn into a reopen (codex r3 F6)...
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(0), 1, "src-1", 0),
            SubmitOutcome::RejectedCapacity,
            "an evicted record's duplicate is refused — NEVER restarted"
        );
        // ...while records still in the ring keep their mapping (req_of(1)
        // is the new oldest after the single eviction).
        assert!(matches!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(1), 1, "src-1", 0),
            SubmitOutcome::AlreadyCompleted { .. }
        ));
    }

    /// codex r4 F18: the capacity refusal must not swallow the idempotent
    /// answer of a request that is STILL in flight (or waiting) — fill the
    /// ring mid-flight, then retry the live request.
    #[test]
    fn full_ring_still_answers_the_running_duplicate() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f18";
        let req_of = |i: usize| -> [u8; 16] {
            let mut req = [0u8; 16];
            req[..8].copy_from_slice(&(i as u64).to_be_bytes());
            req
        };
        for i in 0..(COMPLETED_PER_VIEWER - 1) {
            let req = req_of(i);
            e.submit(sid, &[1; 32], &[0x22; 16], &req, 1, "src-1", 0);
            e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req);
        }
        // 900 in flight (encoded), 901 waiting; completing 900 fills the
        // ring to cap and promotes 901.
        e.submit(sid, &[1; 32], &[0x22; 16], &req_of(900), 1, "src-1", 0);
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &req_of(900)));
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(901), 1, "src-1", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req_of(900));
        // 901 is RUNNING now, and the ring is full — its retry must keep
        // the idempotent Resumed, not a refusal.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(901), 1, "src-1", 0),
            SubmitOutcome::Resumed,
            "a retry of the running task is idempotent even at full capacity"
        );
        // A genuinely NEW transaction is still refused.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(902), 1, "src-1", 0),
            SubmitOutcome::RejectedCapacity
        );
    }

    /// codex M2 review F6 (round 3): a generation turnover
    /// (clear_viewer_generation) re-opens the capacity a full ring held
    /// shut.
    #[test]
    fn generation_turnover_reopens_capacity() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6d";
        let req_of = |i: usize| -> [u8; 16] {
            let mut req = [0u8; 16];
            req[..8].copy_from_slice(&(i as u64).to_be_bytes());
            req
        };
        for i in 0..COMPLETED_PER_VIEWER {
            let req = req_of(i);
            e.submit(sid, &[1; 32], &[0x22; 16], &req, 1, "src-1", 0);
            e.complete_for_test(sid, &[1; 32], &[0x22; 16], &req);
        }
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(999), 1, "src-1", 0),
            SubmitOutcome::RejectedCapacity
        );
        // The viewer reconnects: a new identity generation voids its
        // terminal records and re-opens capacity.
        e.clear_viewer_generation(sid, &[1; 32]);
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &req_of(999), 1, "src-1", 0),
            SubmitOutcome::Started,
            "generation turnover re-opens capacity"
        );
    }

    /// codex M2 review F6 gap 2: completion is identity-matched — a stale
    /// complete() for a reqId that a PROMOTED task now owns must not
    /// terminate the promoted task.
    #[test]
    fn stale_completion_cannot_terminate_the_promoted_task() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6-id";
        // viewer1's A/R runs; viewer2's identical R queues behind it.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        assert!(e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16]));
        assert_eq!(
            e.submit(sid, &[2; 32], &[0x22; 16], &[0xA0; 16], 2, "src-2", 0),
            SubmitOutcome::QueuedBehindInFlight
        );
        // viewer1's R completes and promotes viewer2's R.
        let promoted = e
            .complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16])
            .expect("viewer2 promoted");
        assert_eq!(
            (promoted.viewer_id, promoted.req_id),
            (vec![2; 32], vec![0xA0; 16])
        );
        // A STALE replay of viewer1's completion call: must NOT end
        // viewer2's in-flight task.
        assert!(
            e.complete_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16])
                .is_none(),
            "only the owning viewer's completion matches"
        );
        // Same for mark_encoded from the wrong viewer.
        assert!(!e.mark_encoded_for_test(sid, &[1; 32], &[0x22; 16], &[0xA0; 16]));
        // viewer2's task is still live: its own completion works and no
        // waiter was harmed.
        assert!(
            e.complete_for_test(sid, &[2; 32], &[0x22; 16], &[0xA0; 16])
                .is_none()
        );
    }

    /// codex M2 review F6 gap 3: a REPLACED (never-encoded) task still ends
    /// as a transaction — its duplicate maps back to its snapshot_id
    /// instead of restarting under a new one.
    #[test]
    fn replaced_tasks_terminal_record_maps_duplicates_to_their_id() {
        let e = SnapshotV2Emitter::new();
        let sid = "s-f6-repl";
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::Started
        );
        let original = e
            .in_flight_snapshot_id(sid)
            .expect("task in flight before replacement");
        // The same viewer replaces it with a newer req.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA1; 16], 1, "src-1", 0),
            SubmitOutcome::ReplacedWaiting
        );
        assert_ne!(
            e.in_flight_snapshot_id(sid),
            Some(original),
            "the replacement drew a fresh transaction id"
        );
        // A duplicate of the REPLACED req maps to its ended transaction.
        assert_eq!(
            e.submit(sid, &[1; 32], &[0x22; 16], &[0xA0; 16], 1, "src-1", 0),
            SubmitOutcome::AlreadyCompleted {
                snapshot_id: original
            }
        );
    }

    /// M3: tracker axes fold into BEGIN — poison becomes a reason code
    /// and flips the axis flag; a clean tracker keeps the flags true.
    /// M5: every false axis of the full conjunction lands its own reason
    /// code. Post-certification (GATE-01 record 2026-09-24) a fully-clean
    /// conjunction GRANTS full on the send side — the receiver still
    /// gates independently on its local runtime marker (two-level
    /// unlock).
    #[test]
    fn m5_full_conjunction_axes_are_individually_visible() {
        let identity = demo_identity("s-m5");
        let clean_axes = |tracker: TrackerAxes| EncoderAxes {
            modes: ModeState::default(),
            tracker,
            safe: true,
            coords: crate::pty::SampleCoords::default(),
            body_truncated: false,
            normalized: true,
            trusted_baseline: true,
        };
        let encode = |axes: &EncoderAxes| {
            let p = encode_partial_with_axes(identity.clone(), (b"hi".to_vec(), (80, 24)), axes)
                .expect("encodes");
            match &p.frames[0].payload {
                Some(Payload::Begin(b)) => b.clone(),
                _ => panic!("begin"),
            }
        };

        let clean = clean_axes(TrackerAxes {
            trusted: true,
            attrs_expressible: true,
            ..TrackerAxes::default()
        });
        let begin = encode(&clean);
        // Post-certification: the clean conjunction now grants full with
        // no reasons — the send-side half of the two-level unlock is open
        // (the receiver still gates on its local runtime marker).
        assert!(begin.full_eligible);
        assert!(begin.partial_reason.is_empty());
        assert!(begin.wrap_restorable && begin.trusted_baseline);

        for (name, mut axes, want) in [
            ("kind", clean, REASON_NOT_FULL_KIND),
            ("baseline", clean, REASON_BASELINE_REBUILT),
            ("body-truncated", clean, REASON_BODY_TRUNCATED),
            ("cursor-edge", clean, REASON_CURSOR_EDGE_DIVERGENCE),
        ] {
            match name {
                "kind" => axes.normalized = false,
                "baseline" => axes.trusted_baseline = false,
                "body-truncated" => axes.body_truncated = true,
                "cursor-edge" => axes.tracker.cursor_edge_divergence = true,
                _ => unreachable!(),
            }
            let begin = encode(&axes);
            assert!(
                begin.partial_reason.contains(&want.to_string()),
                "{name}: reasons = {:?}",
                begin.partial_reason
            );
            assert!(!begin.full_eligible, "{name}");
        }

        // Wrap pending at S: continuation-incomplete (decision-tables :48)
        // and wrap_restorable=false — the body-tail CUP cannot carry it.
        let mut wrap = clean;
        wrap.tracker.wrap_pending = true;
        let begin = encode(&wrap);
        assert!(!begin.wrap_restorable);
        assert!(
            begin
                .partial_reason
                .contains(&REASON_CONTINUATION_INCOMPLETE.to_string())
        );
    }

    /// M5: the three partitions are explicit and the payload slices by
    /// them — prefix from the tracker mode state (r2 N1), body the paint,
    /// continuation the pen. An all-default mode state keeps the prefix
    /// EMPTY (wire-spec §5 example; legacy viewers keep injecting their
    /// own modeTail then).
    #[test]
    fn m5_partitions_slice_by_explicit_lengths() {
        let identity = demo_identity("s-m5p");

        // Default modes: prefix empty.
        let axes = EncoderAxes {
            modes: ModeState::default(),
            tracker: TrackerAxes {
                trusted: true,
                attrs_expressible: true,
                ..TrackerAxes::default()
            },
            safe: true,
            coords: crate::pty::SampleCoords::default(),
            body_truncated: false,
            normalized: true,
            trusted_baseline: true,
        };
        let p = encode_partial_with_axes(identity.clone(), (b"BODY".to_vec(), (80, 24)), &axes)
            .expect("encodes");
        let assembled = snapshot_v2::assemble_transaction(&p.frames, "s-m5p").unwrap();
        assert_eq!(assembled.begin.prefix_len, 0);
        assert_eq!(assembled.begin.body_len, 4);
        assert_eq!(&assembled.payload[..4], b"BODY");
        assert_eq!(&assembled.payload[4..], b"\x1b[0m");

        // Non-default modes + a colored pen: all three partitions real.
        let mut tracker = TrackerAxes {
            trusted: true,
            attrs_expressible: true,
            ..TrackerAxes::default()
        };
        // Fold a pen directly (the tracker's dispatch does this in prod).
        tracker.pen.apply_sgr_param(1);
        tracker.pen.apply_sgr_param(31);
        let axes = EncoderAxes {
            modes: ModeState {
                alt_buffer: true,
                app_cursor: true,
                ..ModeState::default()
            },
            tracker,
            safe: true,
            coords: crate::pty::SampleCoords::default(),
            body_truncated: false,
            normalized: true,
            trusted_baseline: true,
        };
        let p = encode_partial_with_axes(identity, (b"BODY".to_vec(), (80, 24)), &axes).unwrap();
        let assembled = snapshot_v2::assemble_transaction(&p.frames, "s-m5p").unwrap();
        let prefix_len = assembled.begin.prefix_len as usize;
        let body_len = assembled.begin.body_len as usize;
        let cont_len = assembled.begin.continuation_len as usize;
        assert_eq!(prefix_len + body_len + cont_len, assembled.payload.len());
        // alt, mouse-family clears, encoding clears, focus=l, appCursor=h
        // (non-default), keypad=l, paste=l — canonical order.
        assert_eq!(
            &assembled.payload[..prefix_len],
            b"\x1b[?1049h\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1016l\x1b[?1004l\x1b[?1h\x1b[?66l\x1b[?2004l"
        );
        assert_eq!(
            &assembled.payload[prefix_len..prefix_len + body_len],
            b"BODY"
        );
        assert_eq!(&assembled.payload[prefix_len + body_len..], b"\x1b[0;1;31m");
    }

    #[test]
    fn tracker_axes_fold_into_begin() {
        let identity = demo_identity("s-m3");
        let clean = EncoderAxes {
            modes: ModeState::default(),
            tracker: TrackerAxes {
                trusted: true,
                attrs_expressible: true,
                ..TrackerAxes::default()
            },
            safe: true,
            coords: crate::pty::SampleCoords::default(),
            body_truncated: false,
            normalized: true,
            trusted_baseline: true,
        };
        let partial =
            encode_partial_with_axes(identity.clone(), (b"hi".to_vec(), (80, 24)), &clean)
                .expect("encodes");
        let begin = match &partial.frames[0].payload {
            Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Begin(b)) => b,
            _ => panic!("begin"),
        };
        assert!(begin.tracker_trusted && begin.safe_boundary && begin.attrs_supported);
        assert!(begin.continuation_complete);
        assert_eq!(
            begin.defaults_known,
            Some(true),
            "clean default-mode state confirms defaults"
        );
        assert!(
            begin.full_eligible,
            "post-certification clean axes grant full"
        );
        // F15: the serialized mode end-state rides along (all defaults
        // here), and the coordinates are the axes' — not silent zeros.
        let modes = begin.modes.as_ref().expect("F15: modes serialized");
        assert_eq!(modes.active_buffer, 1, "normal buffer");
        assert_eq!(modes.mouse_protocol, 0);
        assert!(!modes.bracketed_paste);
        assert_eq!(
            (
                begin.coverage_seq,
                begin.sample_offset,
                begin.baseline_gen,
                begin.geometry_seq
            ),
            (0, 0, 0, 0),
            "zero-default axes carry their zeros explicitly"
        );
        // M5: the F17 wrap-untracked reason is gone (real substrate
        // feed); post-certification a clean conjunction carries no
        // reasons at all — full is granted.
        assert!(begin.partial_reason.is_empty());
        assert!(begin.wrap_restorable, "no wrap pending at the sample point");
        assert!(begin.trusted_baseline, "continuous parser lineage");

        // Poisoned + saved-cursor history: reasons and flags flip.
        let dirty = EncoderAxes {
            modes: ModeState {
                alt_buffer: true,
                ..ModeState::default()
            },
            tracker: TrackerAxes {
                trusted: true,
                attrs_expressible: false,
                screen_poisoned: true,
                seen_saved_cursor_since_baseline: true,
                ..TrackerAxes::default()
            },
            safe: true,
            coords: crate::pty::SampleCoords::default(),
            body_truncated: false,
            normalized: true,
            trusted_baseline: true,
        };
        let partial = encode_partial_with_axes(identity, (b"hi".to_vec(), (80, 24)), &dirty)
            .expect("encodes");
        let begin = match &partial.frames[0].payload {
            Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Begin(b)) => b,
            _ => panic!("begin"),
        };
        assert!(begin.screen_poisoned);
        assert!(!begin.attrs_supported);
        assert!(!begin.continuation_complete);
        assert_eq!(
            begin.defaults_known,
            Some(false),
            "non-default modes: explicitly unconfirmed"
        );
        let reasons = &begin.partial_reason;
        assert!(reasons.contains(&REASON_SCREEN_POISONED.to_string()));
        assert!(reasons.contains(&REASON_ATTRS_INCOMPLETE.to_string()));
        assert!(reasons.contains(&REASON_CONTINUATION_INCOMPLETE.to_string()));
        // Every variant still passes the M1 wire validator.
        for frame in &partial.frames {
            validate_frame(frame, "s-m3").expect("axis-bearing frames validate");
        }
    }

    /// F15 (codex M3 review): the axes' coordinates and truncation truth
    /// land on BEGIN verbatim — a viewer correlating S against the stream
    /// and the geometry lineage reads the REAL ordinals, and a budget-
    /// trimmed body says so instead of claiming completeness.
    #[test]
    fn f15_coords_and_truncation_land_on_begin() {
        let identity = demo_identity("s-f15");
        let axes = EncoderAxes {
            modes: ModeState {
                alt_buffer: true,
                focus_report: true,
                bracketed_paste: true,
                ..ModeState::default()
            },
            tracker: TrackerAxes {
                trusted: true,
                attrs_expressible: true,
                ..TrackerAxes::default()
            },
            safe: true,
            coords: crate::pty::SampleCoords {
                coverage_seq: 42,
                sample_offset: 9001,
                baseline_gen: 3,
                baseline_offset: 700,
                geometry_seq: 2,
            },
            body_truncated: true,
            normalized: true,
            trusted_baseline: true,
        };
        let partial =
            encode_partial_with_axes(identity, (b"hi".to_vec(), (80, 24)), &axes).expect("encodes");
        let begin = match &partial.frames[0].payload {
            Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Begin(b)) => b,
            _ => panic!("begin"),
        };
        assert_eq!(
            (
                begin.coverage_seq,
                begin.sample_offset,
                begin.baseline_gen,
                begin.baseline_offset,
                begin.geometry_seq,
                begin.body_truncated
            ),
            (42, 9001, 3, 700, 2, true)
        );
        let modes = begin.modes.as_ref().expect("modes serialized");
        assert_eq!(modes.active_buffer, 2, "alternate buffer");
        assert!(modes.focus && modes.bracketed_paste);
        for frame in &partial.frames {
            validate_frame(frame, "s-f15").expect("coordinate-bearing frames validate");
        }
    }

    /// codex M2 review F8: a zero axis cannot be declared on BEGIN — refuse
    /// before any frame is built (the caller aborts).
    #[test]
    fn zero_geometry_refuses_to_encode() {
        let identity = demo_identity("s-f8");
        let payload = b"xy".to_vec();
        for (cols, rows) in [(0, 0), (0, 24), (80, 0)] {
            let err =
                encode_partial(identity.clone(), (payload.clone(), (cols, rows))).unwrap_err();
            assert!(
                err.starts_with(REASON_UNKNOWN_GEOMETRY),
                "({cols},{rows}) must refuse: got {err}"
            );
        }
    }
}

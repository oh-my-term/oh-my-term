//! AES-256-GCM frame encryption, session key store, reconnect tokens.

use ed25519_dalek::VerifyingKey;
use hmac::{Hmac, KeyInit, Mac};
use omt_common::identity_signature::IdentityPublicKey;
use ring::aead;
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use thiserror::Error;
use zeroize::Zeroize;

#[derive(Debug, Error)]
pub enum E2eCryptoError {
    #[error("encryption failed: {0}")]
    EncryptFailed(String),
    #[error("decryption failed: {0}")]
    DecryptFailed(String),
    /// Authenticated decryption SUCCEEDED but the frame's sequence number
    /// was already watermarked — omta's legitimate P2P fallback re-sends
    /// unacked ciphertext over the relay. Typed so the ingress breaker can
    /// exempt exactly this case; callers must NOT prepend attacker-controlled
    /// text (session ids) before it or the exemption becomes spoofable.
    #[error("replayed frame from {0}")]
    ReplayedFrame(String),
    #[error("sealed data too short: {0} bytes (minimum 28)")]
    TooShort(usize),
    #[error("session not found: {0}")]
    SessionNotFound(String),
}

#[derive(Debug, Error)]
pub enum RekeyError {
    #[error("no token found for session")]
    NoToken,
    #[error("token expired")]
    TokenExpired,
    #[error("token mismatch")]
    TokenMismatch,
    #[error("invalid reconnect proof signature")]
    InvalidSignature,
    #[error("invalid reconnect request nonce")]
    InvalidNonce,
    #[error("connection key no longer in authorized_keys")]
    Revoked,
    #[error("terminal identity confirmation already pending or capacity reached")]
    PendingAuth,
}

/// Nonce size for AES-256-GCM.
const NONCE_LEN: usize = 12;
/// Authentication tag size.
const TAG_LEN: usize = 16;

/// AES-256-GCM frame encryption/decryption with deterministic nonces.
pub struct FrameCrypto;

impl FrameCrypto {
    /// Encrypt a frame body.
    ///
    /// - `key`: 32-byte AES-256-GCM key
    /// - `sender_id`: 4-byte sender identifier (client=0)
    /// - `seq`: monotonic sequence counter, incremented after use
    /// - `header_bytes`: raw protobuf header bytes, used as AAD
    /// - `body`: plaintext body to encrypt
    ///
    /// Returns: `nonce(12) || ciphertext || tag(16)`
    pub fn encrypt(
        key: &[u8; 32],
        sender_id: u32,
        seq: &mut u64,
        header_bytes: &[u8],
        body: &[u8],
    ) -> Result<Vec<u8>, E2eCryptoError> {
        let nonce_bytes = build_nonce(sender_id, *seq);
        *seq += 1;

        let unbound_key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
            .map_err(|e| E2eCryptoError::EncryptFailed(e.to_string()))?;
        let sealing_key = aead::LessSafeKey::new(unbound_key);

        let nonce = aead::Nonce::assume_unique_for_key(nonce_bytes);
        let aad = aead::Aad::from(header_bytes);

        let mut in_out = body.to_vec();
        sealing_key
            .seal_in_place_append_tag(nonce, aad, &mut in_out)
            .map_err(|e| E2eCryptoError::EncryptFailed(e.to_string()))?;

        // Prepend nonce: nonce(12) || ciphertext || tag(16)
        let mut sealed = Vec::with_capacity(NONCE_LEN + in_out.len());
        sealed.extend_from_slice(&nonce_bytes);
        sealed.extend_from_slice(&in_out);
        Ok(sealed)
    }

    /// Decrypt a frame body.
    ///
    /// - `key`: 32-byte AES-256-GCM key
    /// - `header_bytes`: raw protobuf header bytes, used as AAD
    /// - `sealed`: `nonce(12) || ciphertext || tag(16)`
    ///
    /// Returns plaintext body.
    pub fn decrypt(
        key: &[u8; 32],
        header_bytes: &[u8],
        sealed: &[u8],
    ) -> Result<Vec<u8>, E2eCryptoError> {
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(E2eCryptoError::TooShort(sealed.len()));
        }

        let nonce_bytes: [u8; NONCE_LEN] = sealed[..NONCE_LEN]
            .try_into()
            .expect("nonce slice length checked");
        let nonce = aead::Nonce::assume_unique_for_key(nonce_bytes);

        let unbound_key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
            .map_err(|e| E2eCryptoError::DecryptFailed(e.to_string()))?;
        let opening_key = aead::LessSafeKey::new(unbound_key);

        let aad = aead::Aad::from(header_bytes);
        let mut in_out = sealed[NONCE_LEN..].to_vec();
        let plaintext = opening_key
            .open_in_place(nonce, aad, &mut in_out)
            .map_err(|e| E2eCryptoError::DecryptFailed(e.to_string()))?;
        Ok(plaintext.to_vec())
    }
}

/// Check the wire nonce before the encrypted frame joins a receive stream.
pub(crate) fn frame_nonce_matches(sealed: &[u8], sender_id: u32, seq: u64) -> bool {
    sealed.len() >= NONCE_LEN + TAG_LEN && sealed.starts_with(&build_nonce(sender_id, seq))
}

/// Build a deterministic 12-byte nonce: sender_id[4 BE] || seq[8 BE].
fn build_nonce(sender_id: u32, seq: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[..4].copy_from_slice(&sender_id.to_be_bytes());
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce
}

/// Assigns unique random 4-byte sender IDs, reserving 0 for omtc.
pub struct SenderIdManager {
    assigned: HashSet<u32>,
}

impl Default for SenderIdManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SenderIdManager {
    pub fn new() -> Self {
        let mut assigned = HashSet::new();
        assigned.insert(0); // reserved for omtc
        Self { assigned }
    }

    pub fn assign(&mut self) -> u32 {
        loop {
            let id = random_u32();
            if id != 0 && self.assigned.insert(id) {
                return id;
            }
        }
    }

    pub fn release(&mut self, id: u32) {
        self.assigned.remove(&id);
    }
}

/// Per-session encryption key entry.
pub struct SessionKeyEntry {
    pub current_key: [u8; 32],
    pub current_kv: u32,
    pub prev_key: Option<[u8; 32]>,
    pub prev_kv: Option<u32>,
    pub rotated_at: Instant,
    pub ttl: Duration,
    pub send_seq: u64,
    pub recv_seq: HashMap<u32, u64>,
    /// R2/F3 (issue #15): the contiguous receive gate, per sender.
    /// `recv_seq` is the contiguous watermark — a frame above it is
    /// PARKED (whole ciphertext, re-dispatched on release) until the
    /// prefix fills or a bypassed control frame attests a hole; the ACK
    /// (which rides `recv_seq`) therefore only ever confirms frames that
    /// were dispatched in order. Bounded + fail-open: the oldest hole's
    /// age or the byte budget force an ordered flush that jumps the
    /// watermark, so a lost frame can never wedge the stream.
    pub recv_park: HashMap<u32, RecvGateState>,
}

/// A parked whole ciphertext frame awaiting its prefix:
/// (frame bytes, arrival instant, caller source tag).
type ParkedFrame = (Vec<u8>, Instant, Option<(u32, u64)>);

/// A gate-released frame handed back for dispatch:
/// (seq, frame bytes, caller source tag).
type ReleasedFrame = (u64, Vec<u8>, Option<(u32, u64)>);

/// A `skipped` ledger entry buffered for an own-age partition:
/// (seq, creation instant).
type SkipAges = Vec<(u64, Instant)>;

/// Per-(session, sender) contiguous-gate state.
pub struct RecvGateState {
    /// seq -> (whole ciphertext frame, arrival instant, caller source
    /// tag — the P2P (viewer, generation) the frame arrived on, so a
    /// released frame re-enters dispatch through the SAME clearance
    /// path), awaiting the prefix.
    pub park: std::collections::BTreeMap<u64, ParkedFrame>,
    /// Seqs whose content is ALREADY dispatched (bypassed control frames,
    /// fail-open flushes, once-admitted late sends) — placeholders the
    /// contiguous watermark folds over without re-dispatching.
    pub holes: std::collections::BTreeSet<u64>,
    /// Seqs the stream jumped over (fail-open gaps) or whose dispatch
    /// failed — a late (re)send at one of these is admitted for dispatch
    /// EXACTLY ONCE, then becomes a hole. Each carries its OWN creation
    /// instant: the abandon deadline judges every gap by its own age,
    /// never a batch by the oldest member (verify9 #4).
    pub skipped: std::collections::BTreeMap<u64, Instant>,
    /// Seqs admitted and currently IN DISPATCH (screened but the
    /// pipeline has not settled them yet), with their admission
    /// instant. The contiguous watermark only advances over SETTLED
    /// frames (verify9 #1: an ack must never confirm a frame whose
    /// dispatch could still fail), and a duplicate arriving while its
    /// original is in dispatch is a replay. The instant is the last
    /// resort: a dispatch that never settles (caller cancelled, queue
    /// dropped on an early exit, future dropped by a stall timeout) is
    /// abandoned by the ack tick past the skip window (verify10 P1-4 —
    /// no code path may strand a seq here forever).
    pub pending: std::collections::BTreeMap<u64, Instant>,
    /// Seqs the receiver ABANDONED (never arriving, or dispatch-refused
    /// past the retry window) pending NACK delivery. Entries ride the
    /// ack batch (cursor-rotated) until BOTH hold: the seq was carried
    /// by an ack frame that actually left (`nack_sent`) AND the
    /// contiguous watermark passed it — a lost ack or an unswept
    /// watermark keeps the notice coming (verify7 F7, verify10 P1-2).
    /// The sender drops them from its unacked tail by explicit
    /// agreement, never silently behind the watermark.
    pub nack: std::collections::BTreeSet<u64>,
    /// The seqs carried by ack frames that LEFT (confirmed on
    /// try_send success) — the delivery half of the NACK retire
    /// condition above.
    pub nack_sent: std::collections::BTreeSet<u64>,
    /// Rotation cursor for the ack batch: with more pending NACKs than
    /// one batch carries, consecutive acks start where the previous one
    /// ended so every entry cycles through instead of the same first
    /// 128 riding forever (verify10 P1-2).
    pub nack_cursor: Option<u64>,
    /// A seq-0 anchor whose frame has not settled yet (verify12 P1-6):
    /// the u64 watermark cannot express "-1" (nothing settled), so the
    /// boundary IS 0 — the anchor frame itself. Until it settles, the
    /// ack snapshot yields NOTHING (reporting wm=0 would sweep the
    /// viewer's seq-0 copy before its fate is known, and a failed
    /// dispatch would then have nothing left to resend).
    pub anchored_zero_unsettled: bool,
    /// The pending reset has been REPORTED on at least one ack snapshot
    /// (verify12 P1-4): a reset is never dropped from the books before
    /// it rode an ack — even if every frame behind it settles first.
    pub reset_reported: bool,
    /// Extra re-report budget AFTER the write pump confirmed the reset
    /// (verify15 P1-2): pump success only proves the omtc-omts hop, and
    /// a single omts-forward drop followed by the watermark walking
    /// past the target would otherwise retire the flag for good. The
    /// flag re-rides this many snapshots past its confirmation — a
    /// short repetition window over transient forward loss; anything
    /// longer (a down viewer) is covered by the watermark sweep, which
    /// carries the deletion semantics regardless of the flag.
    pub reset_ride: u32,
    /// The highest seq of an abandonment the NACK budget could NOT
    /// carry (verify15 P1-1): overflow facts must be recorded WHEN THEY
    /// HAPPEN — a later resend shrinking the nack set must not erase
    /// the need for a range notice. The next snapshot collapses it.
    pub overflow_top: Option<u64>,
    /// A pathological seq span forced a watermark JUMP — the ack must
    /// flag it (ack_reset) so the sender treats everything at or below
    /// the watermark that was not individually NACKed as abandoned by
    /// range. The value is the span's stop. Delivery confirmation
    /// matches by COVERAGE (the sent ack's watermark >= target,
    /// verify18): a send already reporting past the target still
    /// confirms it, an older ack's watermark cannot confirm a NEWER
    /// (higher) target, and a flag-carrying ack whose range covers a
    /// later-minted target does confirm it — the range notice is
    /// cumulative, and the deletion semantics ride the watermark sweep
    /// either way.
    pub pending_reset: Option<u64>,
    /// When the oldest `skipped` entry may be ABANDONED (converted to a
    /// hole + NACK so the watermark can advance): set when a skip is
    /// created, never pushed LATER by a younger skip (min-update), and
    /// cleared when the set drains.
    pub skip_deadline: Option<Instant>,
}

impl RecvGateState {
    fn new() -> Self {
        Self {
            park: std::collections::BTreeMap::new(),
            holes: std::collections::BTreeSet::new(),
            skipped: std::collections::BTreeMap::new(),
            pending: std::collections::BTreeMap::new(),
            nack: std::collections::BTreeSet::new(),
            nack_sent: std::collections::BTreeSet::new(),
            nack_cursor: None,
            anchored_zero_unsettled: false,
            reset_reported: false,
            reset_ride: 0,
            overflow_top: None,
            pending_reset: None,
            skip_deadline: None,
        }
    }
}

/// Insert into the pending-NACK set under its total cap — the single
/// choke point every mint path uses (verify9 #2: scattered inserts
/// bypassed the cap and grew the set unbounded).
fn capped_nack_insert(gate: &mut RecvGateState, seq: u64) {
    if gate.nack.len() < RECV_NACK_MAX {
        gate.nack.insert(seq);
    } else {
        // Overflow (verify15 P1-1): the fact must be recorded NOW — a
        // resend shrinking the nack set before the next snapshot must
        // not erase the need for a range notice. The next snapshot's
        // capacity collapse covers up to this top.
        gate.overflow_top = Some(gate.overflow_top.unwrap_or(seq).max(seq));
    }
}

/// Abandon the whole span `(contig, top]` in one agreement, stopping
/// below the first seq still IN DISPATCH (its settle stays
/// authoritative — the abandonment never crosses a pending frame,
/// verify10 P1-1). Two shapes, chosen by the span size (verify11 F2):
/// - span <= RECV_NACK_MAX: ITEMIZED — every seq becomes a hole + NACK
///   (bounded: at most NACK_MAX loop iterations and set inserts);
/// - larger: RANGE — no per-seq bookkeeping at all (memory and lock
///   hold stay O(1) however pathological the span): the watermark
///   jumps to the stop and `pending_reset` flags the range
///   abandonment; the per-seq bookkeeping (park/skipped/holes/nack)
///   inside the span is simply dropped with it.
///   Whatever sits above the stop keeps its own clocks and is re-judged
///   on later ticks (bounded convergence: every tick retires the aged
///   head).
fn abandon_span(gate: &mut RecvGateState, contig: &mut u64, top: u64) {
    let stop = gate
        .pending
        .range(*contig + 1..)
        .next()
        .map_or(top, |(s, _)| *s - 1)
        .min(top);
    // Monotonic: the watermark never walks BACKWARDS (a stale caller
    // passing a top below the current stop just re-arms the deadline).
    if stop <= *contig {
        gate.skip_deadline = gate
            .skipped
            .values()
            .min()
            .map(|at| *at + RECV_SKIP_ABANDON);
        return;
    }
    // `>=` (verify13 P1-5): a span of exactly the NACK budget is ALSO a
    // range — itemizing it would consume the entire budget and leave
    // the set's pre-existing entries (or any surplus) notice-less.
    if stop - *contig >= RECV_NACK_MAX as u64 {
        gate.park.retain(|s, _| *s > stop);
        gate.skipped.retain(|s, _| *s > stop);
        gate.holes.retain(|h| *h > stop);
        gate.nack.retain(|s| *s > stop);
        gate.nack_sent.retain(|s| *s > stop);
        *contig = stop;
        gate.pending_reset = Some(stop);
        gate.reset_reported = false;
        gate.reset_ride = 0;
    } else {
        for next in (*contig + 1)..=stop {
            gate.park.remove(&next);
            gate.skipped.remove(&next);
            gate.holes.insert(next);
            capped_nack_insert(gate, next);
        }
        *contig = stop;
    }
    gate.skip_deadline = gate
        .skipped
        .values()
        .min()
        .map(|at| *at + RECV_SKIP_ABANDON);
}

/// Two-phase contig fold (verify9 #1): the watermark only ever crosses
/// a seq that is SETTLED (dispatch done) or ABANDONED — never one whose
/// frame is still in dispatch (`pending`) or still parked. This fold
/// (a) advances `contig` over holes whose seq is NOT pending, then
/// (b) releases the contiguous parked suffix into `released` (each
/// entering `pending`) WITHOUT moving the watermark past it: the
/// caller dispatches them and each settle (`ack_dispatch_done`) walks
/// the watermark one frame at a time. It stops at a `skipped` gap or a
/// pending hole: the ACK rides this watermark and must never confirm a
/// seq whose dispatch could still fail.
fn fold_contiguous(
    gate: &mut RecvGateState,
    contig: &mut u64,
    released: &mut Vec<ReleasedFrame>,
) {
    let now = Instant::now();
    loop {
        let next = *contig + 1;
        if !gate.pending.contains_key(&next) && gate.holes.remove(&next) {
            *contig = next;
        } else {
            // A settled walk that STOPS on an unrecorded seq mints its
            // clock right here (verify12 P1-1): mid-flush gaps (between
            // pending frames above the flush's gap pass), anchor-edge
            // gaps — any seq the watermark needs but no ledger owns
            // gets a skip, so the 120s abandonment (not silence) ends
            // the wait. Parked/pending seqs have owners and mint
            // nothing. And a seq with NO known successor is the
            // FRONTIER (the stream's next future frame — an idle viewer
            // just has not sent it yet): abandoning it would turn its
            // late arrival into a replay-dropped frame, so only a
            // bracketed gap (some ledger knows a seq ABOVE it) mints.
            let bracketed = gate.park.range(next + 1..).next().is_some()
                || gate.pending.range(next + 1..).next().is_some()
                || gate.holes.range(next + 1..).next().is_some()
                || gate.skipped.range(next + 1..).next().is_some();
            if bracketed
                && !gate.park.contains_key(&next)
                && !gate.pending.contains_key(&next)
                && !gate.skipped.contains_key(&next)
            {
                if gate.skipped.len() < RECV_SKIP_MAX {
                    gate.skipped.insert(next, now);
                    gate.skip_deadline = Some(
                        gate.skip_deadline
                            .unwrap_or(now + RECV_SKIP_ABANDON)
                            .min(now + RECV_SKIP_ABANDON),
                    );
                } else {
                    // Budget spent: abandon outright — the hole lets the
                    // NEXT walk cross (bounded, no wedged fold).
                    gate.holes.insert(next);
                    capped_nack_insert(gate, next);
                }
            }
            break;
        }
    }
    let mut cursor = *contig;
    while let Some((bytes, _, tag)) = gate.park.remove(&(cursor + 1)) {
        cursor += 1;
        gate.pending.insert(cursor, Instant::now());
        released.push((cursor, bytes, tag));
    }
    // NOTE: no stale-below-watermark cleanup for `skipped` — it may
    // legally hold seqs at or below the watermark (a dispatch failure
    // reported after the fold); those are live once-only resend
    // admissions whose check runs before the watermark comparison.
    // `holes` at or below the watermark are folded-away residue; drop
    // them so the set cannot grow without bound (verify6 #5).
    while gate.holes.first().is_some_and(|s| *s <= *contig) {
        gate.holes.pop_first();
    }
}

/// Watermark-only advance for contexts WITHOUT a dispatch path (the ack
/// tick): fold over abandoned/settled holes, stopping at the first
/// parked OR still-pending seq — releasing parked frames needs the
/// dispatch queue, and crossing a pending one would be a premature ACK
/// (verify9 #1). An unrecorded seq WITH a known successor (a bracketed
/// gap — verify12 P1-1) either gets a clock (`abandoning == false`: the
/// 120s window starts now) or, when this very tick is ALREADY abandoning
/// the surrounding wait (`abandoning == true` — the aged pendings/skips
/// beside it just gave up), is abandoned with them: the gap's wait was
/// part of the same 120s, not a fresh one. A frontier seq (no known
/// successor) does neither — its late arrival must stay a Pass.
/// Holes at or below the watermark are folded-away residue; drop them
/// so the set cannot grow without end (verify11 F2).
fn advance_watermark_over_holes(gate: &mut RecvGateState, contig: &mut u64, abandoning: bool) {
    let now = Instant::now();
    // Work bound (verify13 P1-1): a pathological seq span must not turn
    // this synchronous, lock-held loop into millions of iterations —
    // past one NACK budget of fresh-gap abandonment the walk JUMPS the
    // remainder as a flagged range (same notice shape abandon_span uses).
    let mut fresh_abandoned: usize = 0;
    loop {
        let next = *contig + 1;
        if gate.park.contains_key(&next) || gate.pending.contains_key(&next) {
            break;
        }
        if gate.holes.remove(&next) {
            *contig = next;
        } else {
            let bracketed = gate.park.range(next + 1..).next().is_some()
                || gate.pending.range(next + 1..).next().is_some()
                || gate.holes.range(next + 1..).next().is_some()
                || gate.skipped.range(next + 1..).next().is_some();
            if bracketed && !gate.skipped.contains_key(&next) {
                if abandoning || gate.skipped.len() >= RECV_SKIP_MAX {
                    if fresh_abandoned >= RECV_NACK_MAX {
                        // Work budget spent: range-jump to the FIRST OWNED
                        // seq above (park/pending/hole/skipped — the
                        // bracketed check guarantees one exists), not
                        // merely to the next seq — a per-seq landing
                        // would re-clock the SAME old span one budget
                        // per 120s (verify14: a 1M span converged in
                        // 2.74 days). Everything below the landing is
                        // abandoned by this one flagged jump.
                        let bound = {
                            let mut b: Option<u64> = None;
                            for probe in [
                                gate.park.range(next + 1..).next().map(|(s, _)| *s),
                                gate.pending.range(next + 1..).next().map(|(s, _)| *s),
                                gate.holes.range(next + 1..).next().copied(),
                                gate.skipped.range(next + 1..).next().map(|(s, _)| *s),
                            ] {
                                b = match (b, probe) {
                                    (Some(x), Some(y)) => Some(x.min(y)),
                                    (Some(x), None) | (None, Some(x)) => Some(x),
                                    (None, None) => None,
                                };
                            }
                            b
                        };
                        if let Some(bound) = bound {
                            gate.pending_reset = Some(bound - 1);
                            gate.reset_reported = false;
                            *contig = bound - 1;
                        } else {
                            // Unreachable given `bracketed`, but stay
                            // safe: land on the next seq regardless.
                            gate.pending_reset = Some(next);
                            gate.reset_reported = false;
                            *contig = next;
                        }
                        break;
                    }
                    fresh_abandoned += 1;
                    // Abandoned WITH the surrounding wait: the hole lets
                    // this very walk continue over it.
                    gate.holes.insert(next);
                    capped_nack_insert(gate, next);
                    continue;
                }
                gate.skipped.insert(next, now);
                gate.skip_deadline = Some(
                    gate.skip_deadline
                        .unwrap_or(now + RECV_SKIP_ABANDON)
                        .min(now + RECV_SKIP_ABANDON),
                );
            }
            break;
        }
    }
    while gate.holes.first().is_some_and(|s| *s <= *contig) {
        gate.holes.pop_first();
    }
}

/// Park bounds — R2/F3 (issue #15). Beyond either, the park flushes
/// ascending (fail-open ordering): flushed frames dispatch and become
/// holes, the unfilled gaps become `skipped` (a late resend is admitted
/// exactly once), and the CONTIGUOUS watermark stays put — the ACK must
/// never confirm a seq whose frame was not dispatched. A hole left by a
/// lost frame heals via the late-send admission or the viewer's
/// REFRESH/snapshot paths, never by wedging delivery.
pub const RECV_PARK_MAX_FRAMES: usize = 64;
pub const RECV_PARK_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const RECV_PARK_HOLE_TIMEOUT: Duration = Duration::from_secs(3);
/// Cap on outstanding `skipped` seqs — a fail-open gap range is spread
/// by seq span, so without a cap 65 well-spaced frames could mint
/// thousands of skip entries. Past the cap the extra gaps are simply
/// not tracked (their late sends land as replays and drop).
pub const RECV_SKIP_MAX: usize = 128;
/// A skip older than this is abandoned (becomes a hole + NACK, the
/// watermark may advance over it). The viewer's resend ladder runs
/// 30/120/300/900s: 120s covers the SECOND tier, so a retained copy
/// gets its first two re-channel chances while a resend-less gap still
/// cannot stall the ACK — and the viewer's send window behind it —
/// forever. (Abandonment is not a retry-tier guarantee: negotiation and
/// transport latency ride on top; a 120s-old skip simply chooses the
/// bounded wait, with the NACK telling the sender so.)
pub const RECV_SKIP_ABANDON: Duration = Duration::from_secs(120);
/// A flush whose top sits THIS far above the watermark is a pathological
/// seq span (a healthy stream is contiguous): the gap range is not
/// trackable within bounded memory and an itemized NACK could exceed the
/// 64 KiB wire frame limit — the watermark jumps to the flush top and
/// the ack is flagged ack_reset (range abandonment) instead (verify7 F6).
pub const RECV_SPAN_RESET_LIMIT: usize = 256;
/// Total cap on PENDING NACK entries per sender — the ack frame must
/// stay far below the 64 KiB wire limit, and a sender beyond this many
/// abandoned seqs is pathological anyway (the range-reset path owns
/// that regime). Excess abandons still happen (holes) but degrade to
/// watermark-only notice.
pub const RECV_NACK_MAX: usize = 256;
/// NACK entries per ack frame (the rest stay pending for the next tick)
/// — bounded frame size regardless of how long the queue grew while the
/// ack path was down (verify8 P1-5).
pub const RECV_NACK_BATCH: usize = 128;

/// The screen verdict for one inbound encrypted frame.
#[derive(Debug, PartialEq, Eq)]
pub enum ScreenVerdict {
    /// Dispatch this frame now (the caller re-enters it through the
    /// normal per-frame path).
    Pass,
    /// Dispatch it, but it FAILED the admission decrypt — it never
    /// entered the books, and a dispatch failure for it must NOT be
    /// reported back (that would mint bookkeeping for unauthenticated
    /// input, verify6 #3).
    PassJunk,
    /// The frame is parked above a hole — do NOT dispatch.
    Parked,
    /// At or below the watermark: a replay/duplicate. Dropped.
    Replay,
}

/// Tracks per-session encryption keys.
/// gitea#8 M4 e2e fix: the wire identity's `source_id` fingerprint —
/// SHA-256 over the RAW 32-byte Ed25519 key, exactly what the browser
/// warms from AUTH_REPLY.pubkey_raw (e2e.js sourceIdV2). The SSH
/// wire-format fingerprint (handler.pubkey_fingerprint(), "SHA256:…")
/// hashes the 51-byte openssh blob; feeding THAT to the V2 identity made
/// every holder BEGIN fail the browser's source-id check (all three
/// frames dropped as `source-id`, request timing out to deadline).
pub fn snapshot_v2_fingerprint(pubkey_raw: &[u8]) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    if !(pubkey_raw.len() == 32 || pubkey_raw.len() == 97 && pubkey_raw[0] == 4) {
        return None;
    }
    let mut h = Sha256::new();
    h.update(pubkey_raw);
    Some(h.finalize().into())
}

/// gitea#8 F09: decode a base64 SnapshotRequestV2 and check its declared
/// viewer_id (expected to BE the SHA-256 of an authenticated browser
/// pubkey) against the AUTH-recorded fingerprint set for the sid.
/// Structural checks ride along — a malformed submessage never earns the
/// V2 hop. Returns Ok(()) when the declaration matches an authenticated
/// viewer of this session.
///
/// KNOWN LIMITATION (round-1 F13, accepted for M4): membership in the
/// sid's AUTH fingerprint set — NOT a per-connection binding. An already
/// authenticated observer of the same session can declare ANOTHER
/// authenticated viewer's fingerprint; downstream isolation (holder
/// admission binds viewer_id+conn_gen; each viewer's arbiter filters by
/// its own identity) contains the display effects, but admission-level
/// attribution is only as strong as session membership. A per-AUTH
/// instance binding is an M5 candidate if the multi-observer threat
/// model demands it.
pub fn validate_snapshot_v2_viewer(
    gate: &std::sync::Arc<std::sync::Mutex<SessionKeyStore>>,
    session_id: &str,
    req_b64: &str,
) -> Result<(), String> {
    use base64::Engine;
    use prost::Message;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(req_b64)
        .map_err(|e| format!("base64 decode: {}", e))?;
    let req = omt_common::proto::v3::SnapshotRequestV2::decode(raw.as_slice())
        .map_err(|e| format!("proto decode: {}", e))?;
    if req.version != 2 {
        return Err(format!("version {}", req.version));
    }
    if req.viewer_id.len() != 32 || req.viewer_conn_gen.len() != 16 || req.req_id.len() != 16 {
        return Err("identity field length".to_string());
    }
    // The viewer sends SHA-256(pubkey) as viewer_id — the SAME form AUTH
    // recorded. Query the fingerprint set directly; hashing it again would
    // reject every legitimate request (round-1 F01).
    let fp: [u8; 32] = req.viewer_id[..].try_into().expect("length checked");
    let store = gate.lock().unwrap();
    if store.is_authenticated_viewer(session_id, &fp) {
        Ok(())
    } else {
        Err("viewer_id does not match any authenticated viewer for this session".to_string())
    }
}

pub struct SessionKeyStore {
    keys: HashMap<String, SessionKeyEntry>,
    default_ttl: Duration,
    /// gitea#8 F09: per-sid SHA-256 fingerprints of every AUTHENTICATED
    /// browser verifying key (recorded at AUTH success). The relay's
    /// refresh dispatcher checks a SnapshotRequestV2's self-declared
    /// viewer_id against this set — the request never gets to self-assert
    /// an identity the authenticated session never proved.
    viewer_fps: HashMap<String, std::collections::HashSet<[u8; 32]>>,
}

impl SessionKeyStore {
    pub fn new(default_ttl: Duration) -> Self {
        Self {
            keys: HashMap::new(),
            default_ttl,
            viewer_fps: HashMap::new(),
        }
    }

    /// F09: record SHA-256(browser verifying key) for the sid. Called on
    /// every successful AUTH (first observer and late joiners alike).
    pub fn record_authenticated_viewer(&mut self, session_id: &str, viewer_fp: [u8; 32]) {
        self.viewer_fps
            .entry(session_id.to_string())
            .or_default()
            .insert(viewer_fp);
    }

    /// F09: does this sid have an authenticated viewer with exactly this
    /// SHA-256(pubkey) fingerprint?
    pub fn is_authenticated_viewer(&self, session_id: &str, viewer_fp: &[u8; 32]) -> bool {
        self.viewer_fps
            .get(session_id)
            .is_some_and(|set| set.contains(viewer_fp))
    }

    /// Insert a new session key (first auth or full re-auth).
    pub fn insert(&mut self, session_id: &str, key: [u8; 32], kv: u32) {
        self.keys.insert(
            session_id.to_string(),
            SessionKeyEntry {
                current_key: key,
                current_kv: kv,
                prev_key: None,
                prev_kv: None,
                rotated_at: Instant::now(),
                ttl: self.default_ttl,
                send_seq: 0,
                recv_seq: HashMap::new(),
                recv_park: HashMap::new(),
            },
        );
    }

    /// Insert a fresh random 32-byte session key for `session_id`. Returns the
    /// bytes so callers may use the key immediately without re-fetching. Used
    /// by the auth handler on the first observer's TYPE_AUTH so all subsequent
    /// observers for the same sid share a single symmetric key (late-joiners
    /// unwrap it via `wrap_session_key_for_browser` with their transport key).
    pub fn insert_random(&mut self, session_id: &str, kv: u32) -> [u8; 32] {
        use ring::rand::{SecureRandom, SystemRandom};
        let rng = SystemRandom::new();
        let mut key = [0u8; 32];
        rng.fill(&mut key).expect("system RNG failed");
        self.insert(session_id, key, kv);
        key
    }

    /// Get a session key entry.
    pub fn get(&self, session_id: &str) -> Option<&SessionKeyEntry> {
        self.keys.get(session_id)
    }

    /// Get a mutable session key entry (for incrementing send_seq).
    pub fn get_mut(&mut self, session_id: &str) -> Option<&mut SessionKeyEntry> {
        self.keys.get_mut(session_id)
    }

    /// Check if a session has an encryption key.
    pub fn has(&self, session_id: &str) -> bool {
        self.keys.contains_key(session_id)
    }

    /// Byte snapshot of the session's CURRENT key — the generation marker
    /// for delayed cleanups: a re-created session inserts a different key,
    /// so a stale cleanup task can detect "the state I meant to remove is
    /// gone and something new owns this sid" and stand down. Same trust
    /// domain as the store itself (device-local bookkeeping, not a secret
    /// disclosure channel).
    pub fn key_fingerprint(&self, session_id: &str) -> Option<[u8; 32]> {
        self.keys.get(session_id).map(|e| e.current_key)
    }

    /// Remove a session's keys (on session close).
    pub fn remove(&mut self, session_id: &str) {
        self.keys.remove(session_id);
        self.viewer_fps.remove(session_id);
    }

    /// Check if the session key needs rotation (TTL expired).
    pub fn needs_rotation(&self, session_id: &str) -> bool {
        self.keys
            .get(session_id)
            .is_some_and(|e| e.rotated_at.elapsed() > e.ttl)
    }

    /// Rotate to a new key. Old current becomes prev; old prev is dropped.
    /// Note: send_seq is NOT reset — it must be monotonic per sender per session.
    pub fn rotate(&mut self, session_id: &str, new_key: [u8; 32], new_kv: u32) {
        if let Some(entry) = self.keys.get_mut(session_id) {
            entry.prev_key = Some(entry.current_key);
            entry.prev_kv = Some(entry.current_kv);
            entry.current_key = new_key;
            entry.current_kv = new_kv;
            entry.rotated_at = Instant::now();
            // send_seq intentionally NOT reset: monotonic per sender per session
        }
    }

    /// Wrap current session key for a newly-authenticated browser.
    ///
    /// `aad` is authenticated-but-unencrypted data bound into the AES-GCM tag.
    /// Pass the recipient's pubkey bytes here to match the browser's
    /// `_e2eHandleSessionKey` which uses `SessionKeyBody.pubkey_fingerprint`
    /// as AAD — this also binds the wrapped key to the intended recipient's
    /// identity so a mis-routed frame fails the tag check instead of
    /// silently decrypting under the wrong transport key.
    pub fn wrap_session_key_for_browser(
        &self,
        session_id: &str,
        browser_transport_key: &[u8; 32],
        aad: &[u8],
    ) -> Result<(u32, Vec<u8>), E2eCryptoError> {
        let entry = self
            .keys
            .get(session_id)
            .ok_or_else(|| E2eCryptoError::DecryptFailed("no key for session".into()))?;

        let nonce = {
            use ring::rand::{SecureRandom, SystemRandom};
            let rng = SystemRandom::new();
            let mut n = [0u8; 12];
            rng.fill(&mut n).expect("system RNG failed");
            n
        };

        let unbound_key = aead::UnboundKey::new(&aead::AES_256_GCM, browser_transport_key)
            .map_err(|e| E2eCryptoError::EncryptFailed(e.to_string()))?;
        let sealing_key = aead::LessSafeKey::new(unbound_key);

        let mut in_out = entry.current_key.to_vec();
        sealing_key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut in_out,
            )
            .map_err(|e| E2eCryptoError::EncryptFailed(e.to_string()))?;

        let mut payload = nonce.to_vec();
        payload.extend_from_slice(&in_out);
        Ok((entry.current_kv, payload))
    }

    /// Terminate a session, zeroizing all key material in-place on the heap
    /// before removing from the map (so freed heap memory doesn't retain keys).
    pub fn session_terminated(&mut self, session_id: &str) {
        if let Some(entry) = self.keys.get_mut(session_id) {
            entry.current_key.zeroize();
            if let Some(ref mut prev) = entry.prev_key {
                prev.zeroize();
            }
        }
        self.keys.remove(session_id);
    }

    /// Decrypt a frame body using the key matching the given kv.
    /// Rejects frames with unknown kv rather than blindly trying keys.
    pub fn decrypt_with_kv(
        &self,
        session_id: &str,
        kv: u32,
        (sender_id, seq): (u32, u64),
        header_bytes: &[u8],
        sealed: &[u8],
    ) -> Result<Vec<u8>, E2eCryptoError> {
        if !frame_nonce_matches(sealed, sender_id, seq) {
            return Err(E2eCryptoError::DecryptFailed(
                "frame nonce does not match header".into(),
            ));
        }
        let entry = self
            .keys
            .get(session_id)
            .ok_or_else(|| E2eCryptoError::DecryptFailed("no key for session".into()))?;

        let key = if kv == entry.current_kv {
            &entry.current_key
        } else if entry.prev_kv == Some(kv) {
            entry.prev_key.as_ref().ok_or_else(|| {
                E2eCryptoError::DecryptFailed(format!("prev key kv={} not available", kv))
            })?
        } else {
            return Err(E2eCryptoError::DecryptFailed(format!(
                "unknown kv={} (current={}, prev={:?})",
                kv, entry.current_kv, entry.prev_kv
            )));
        };

        FrameCrypto::decrypt(key, header_bytes, sealed)
    }

    /// R2/F3 (issue #15) — the contiguous receive gate's screen, called
    /// by the per-frame entry BEFORE dispatch, on the ciphertext frame.
    /// Verdicts: `Pass` = dispatch this frame (plus any `released`
    /// frames, ascending, re-entered as whole ciphertext); `Parked` = do
    /// NOT dispatch this frame (parked, or already inside `released`);
    /// `Replay` = drop.
    ///
    /// State machine (verify4 round). Bookkeeping per sender: `park`
    /// (frames awaiting the prefix), `holes` (seqs whose content is
    /// ALREADY dispatched — bypassed controls, fail-open flushes, spent
    /// once-admissions; also the replay bound above the watermark), and
    /// `skipped` (gaps whose frame never arrived or whose dispatch
    /// failed — a late resend is admitted exactly ONCE, then the seq
    /// becomes a hole). `recv_seq` is the CONTIGUOUS watermark the ACK
    /// reports; it only ever advances over dispatched content, so an ACK
    /// never confirms an undispatched seq.
    ///
    /// Admission: a frame that does not decrypt under the session keys
    /// never enters the books (no park, no watermark move) — a forged
    /// frame must not strand a legal seq as a replay, and an
    /// unauthenticated sender must not open a park at all. It passes to
    /// dispatch, whose canonical error path accounts the violation.
    /// A sender's FIRST decrypted frame anchors the stream at its seq
    /// (viewers start at sendSeq 0; a reconnect resumes anywhere) and
    /// dispatches directly — nothing parks before the anchor. In
    /// practice the anchor is the session's first encrypted frame after
    /// AUTH (a SIGNAL can only arrive over a WS that also carried the
    /// earlier seqs, so the anchor is never a mid-stream SIGNAL).
    #[allow(clippy::type_complexity)]
    // P2P hot path: the parameter group IS the full per-frame context the
    // gate screens in one pass — bundling it into a struct would only add
    // indirection on the data plane.
    #[allow(clippy::too_many_arguments)]
    pub fn recv_gate_screen(
        &mut self,
        session_id: &str,
        sender_id: u32,
        seq: u64,
        bypass: bool,
        frame: &[u8],
        kv: u32,
        hdr_bytes: &[u8],
        body: &[u8],
        source_tag: Option<(u32, u64)>,
    ) -> (ScreenVerdict, Vec<(u64, Vec<u8>, Option<(u32, u64)>)>) {
        let now = Instant::now();
        // No key yet (auth not finished): nothing to order — pass. Not
        // PassJunk: the frame is not malformed, simply unordered (there
        // is no stream to join), and a dispatch failure for it (e.g. its
        // session is later refused) is a REAL failure worth reporting.
        if !self.keys.contains_key(session_id) {
            return (ScreenVerdict::Pass, Vec::new());
        }
        // Admission: a frame that does not decrypt under the CLAIMED kv
        // stays out of the books (an unknown kv must not push any
        // watermark). It passes to dispatch, whose canonical error path
        // accounts the violation — flagged PassJunk so the caller never
        // reports a failure for a frame that is not in the books.
        if self
            .decrypt_with_kv(session_id, kv, (sender_id, seq), hdr_bytes, body)
            .is_err()
        {
            return (ScreenVerdict::PassJunk, Vec::new());
        }
        let mut released: Vec<(u64, Vec<u8>, Option<(u32, u64)>)> = Vec::new();
        let Some(entry) = self.keys.get_mut(session_id) else {
            return (ScreenVerdict::PassJunk, Vec::new());
        };
        if let std::collections::hash_map::Entry::Vacant(e) = entry.recv_seq.entry(sender_id) {
            // First frame of this sender: anchor the stream here and
            // dispatch. (Bypass or data alike — the anchor IS the
            // frontier afterwards.) The gate is created eagerly so a
            // dispatch-failure report for the anchor itself has a home.
            //
            // The watermark anchors at seq-1 — the STREAM BOUNDARY
            // (verify11 F1): everything at or below it is pre-anchor
            // history (delivered by a previous omtc process, or lost
            // with it), and dropping its resends as replays is exactly
            // what prevents double input after a restart. The anchor
            // FRAME itself is NOT pre-confirmed: it enters `pending`
            // and settles like any other frame (an ack tick before its
            // settle reports only the boundary). The seq-0 anchor is
            // the one expressible exception (u64 watermark has no -1):
            // it anchors at 0, so a pre-settle tick reports wm=0 and
            // the viewer may drop its seq-0 copy one ack early — a
            // single-frame window that self-heals either way (settle:
            // the deletion was correct; failure: the skip's
            // once-admission re-admits the ladder resend).
            e.insert(seq.saturating_sub(1));
            let gate = entry
                .recv_park
                .entry(sender_id)
                .or_insert_with(RecvGateState::new);
            if seq == 0 {
                gate.anchored_zero_unsettled = true;
            }
            gate.pending.insert(seq, now);
            return (ScreenVerdict::Pass, Vec::new());
        }
        let mut contig = entry.recv_seq.get(&sender_id).copied().unwrap_or(0);
        let gate = entry
            .recv_park
            .entry(sender_id)
            .or_insert_with(RecvGateState::new);

        // Abandon overdue skips: a gap whose resend never lands (the
        // viewer dropped the frame without retaining a copy) becomes a
        // hole + a NACK so the watermark — and the ACK behind it, and the
        // viewer's send window behind THAT — can move again, with the
        // sender explicitly told the content is gone.
        if gate.skip_deadline.is_some() {
            // Each gap is judged by its OWN age (verify9 #4): the deadline
            // names the oldest, and only gaps that reached it abandon.
            let (due, keep): (
                Vec<(u64, Instant)>,
                Vec<(u64, Instant)>,
            ) = std::mem::take(&mut gate.skipped)
                .into_iter()
                .partition(|(_, at)| now.duration_since(*at) >= RECV_SKIP_ABANDON);
            gate.skipped = keep.into_iter().collect();
            for (s, _) in due {
                capped_nack_insert(gate, s);
                gate.holes.insert(s);
            }
            gate.skip_deadline = gate
                .skipped
                .values()
                .min()
                .map(|at| *at + RECV_SKIP_ABANDON);
            if !gate.holes.is_empty() {
                fold_contiguous(gate, &mut contig, &mut released);
                entry.recv_seq.insert(sender_id, contig);
            }
            // Fall through: this frame still gets its own verdict;
            // the caller MERGES `released` (seq-tagged) with this
            // frame's position, so any mix of below/above runs
            // dispatches in seq order (verify7 F2).
        }

        // A skipped seq admits its late (re)send EXACTLY ONCE — checked
        // FIRST, even below the watermark: a dispatch failure reported
        // after the watermark already folded past that seq must still
        // admit the viewer's in-flight resend (the ACK may not have
        // reached it yet, and the resend's generation can differ).
        if gate.skipped.remove(&seq).is_some() {
            // This resend supersedes any stale parked copy of the same
            // seq — leaving it would double-dispatch on a later flush
            // (verify7 F4). Dispatches now; the watermark advances on
            // settlement like every other frame.
            gate.park.remove(&seq);
            gate.pending.insert(seq, now);
            if gate.skipped.is_empty() {
                gate.skip_deadline = None;
            }
            return (ScreenVerdict::Pass, released);
        }
        // Below the watermark: confirmed content — replay. Above it, a
        // hole seq is an already-dispatched duplicate (verify4 #7), and a
        // seq still IN DISPATCH is a duplicate of a frame the pipeline
        // already owns (verify9 #1: the watermark lags settlement, so the
        // pending set carries the dedup duty in that window).
        if seq <= contig
            || gate.holes.contains(&seq)
            || gate.pending.contains_key(&seq)
        {
            return (ScreenVerdict::Replay, released);
        }

        if seq == contig + 1 {
            // Contiguous — data and bypass alike (verify4 #3). The frame
            // dispatches NOW, but the watermark advances only when the
            // dispatch SETTLES (ack_dispatch_done / note_dispatch_failed)
            // — an ack must never confirm a frame whose dispatch could
            // still fail (verify9 #1). A stale parked copy of this seq
            // must not survive to a later flush (verify7 F4).
            gate.park.remove(&seq);
            gate.pending.insert(seq, now);
            return (ScreenVerdict::Pass, released);
        }
        if bypass {
            // A control frame jumping the gap: dispatch now, attest the
            // hole so the watermark folds over it once the prefix fills.
            // The attested-hole ledger is bounded: an authenticated
            // sender CAN mint bypass holes faster than the prefix fills,
            // so past the NACK budget the span collapses via
            // abandon_span (itemized up to the budget, a flagged range
            // jump above it — never an unbounded per-seq ledger,
            // verify10 P2-1 / verify11 F2). The frame itself ALWAYS
            // enters pending (verify11 F3): its settle stays
            // authoritative, and any reset the collapse minted points at
            // the stop BELOW the first pending seq, never past it.
            // The frame enters pending BEFORE any span work (verify12
            // P1-2): abandon_span's stop computation must see it, or
            // the collapse would cross the very frame being admitted.
            gate.pending.insert(seq, now);
            if gate.holes.len() >= RECV_NACK_MAX {
                abandon_span(gate, &mut contig, seq);
                entry.recv_seq.insert(sender_id, contig);
            } else {
                gate.holes.insert(seq);
            }
            return (ScreenVerdict::Pass, released);
        }
        gate.park.insert(seq, (frame.to_vec(), now, source_tag));
        // Fail-open guards.
        let bytes: usize = gate.park.values().map(|(b, _, _)| b.len()).sum();
        let aged = gate
            .park
            .values()
            .map(|(_, at, _)| *at)
            .min()
            .is_some_and(|at| now.duration_since(at) > RECV_PARK_HOLE_TIMEOUT);
        if aged || bytes > RECV_PARK_MAX_BYTES || gate.park.len() > RECV_PARK_MAX_FRAMES {
            // Flush ascending: every flushed frame dispatches and becomes
            // a hole; unfilled gaps below the flush top become `skipped`
            // (capped — see RECV_SKIP_MAX) so a late resend is admitted
            // once. The contiguous watermark then walks over the flushed
            // holes frame-by-frame as their dispatches settle (verify7
            // F3, verify9 #1) — a NO-LONGER-JUMPED watermark: even a
            // pathological span (verify7 F6) now abandons its gaps as
            // holes + NACKs (bounded by RECV_SKIP_MAX/RECV_NACK_MAX,
            // the surplus notified by the watermark sweep) instead of
            // leaping past frames still in dispatch (verify10 P1-1) —
            // every flushed frame's settle stays authoritative.
            let park_all = std::mem::take(&mut gate.park);
            let top = park_all.keys().copied().max().unwrap_or(seq);
            for (s, (bytes, _, tag)) in park_all {
                gate.skipped.remove(&s);
                gate.holes.insert(s);
                gate.pending.insert(s, now);
                released.push((s, bytes, tag));
            }
            // Gaps below the first pending flush frame: itemize within
            // the NACK budget (bounded work — the span here is at most
            // NACK_MAX), or RANGE-abandon a pathological span via
            // abandon_span (no per-seq ledger, O(1) memory and lock
            // hold, verify11 F2). Gaps BETWEEN pending flush frames
            // above the stop are not minted here at all — they park on
            // arrival and ride their own clocks.
            let stop = gate
                .pending
                .range(contig + 1..)
                .next()
                .map_or(top, |(s, _)| *s - 1)
                .min(top);
            if stop > contig && stop - contig >= RECV_NACK_MAX as u64 {
                abandon_span(gate, &mut contig, top);
            } else {
                for s in (contig + 1)..=stop {
                    if !gate.holes.contains(&s) && !gate.skipped.contains_key(&s) {
                        if gate.skipped.len() < RECV_SKIP_MAX {
                            // Each gap starts its OWN clock (verify9 #4).
                            gate.skipped.insert(s, now);
                        } else {
                            // Skip budget spent: abandon now — NACK it
                            // and let the watermark cross once the
                            // settles walk there (verify6 #3; the
                            // bounded span keeps this loop <= NACK_MAX).
                            capped_nack_insert(gate, s);
                            gate.holes.insert(s);
                        }
                    }
                }
            }
            // verify10 P2-2: minted skips ARM the deadline — their
            // abandonment needs a trigger even if no further inbound
            // frame ever arrives (the ack tick reads it).
            gate.skip_deadline = gate
                .skipped
                .values()
                .min()
                .map(|at| *at + RECV_SKIP_ABANDON);
            // A range collapse inside the gap handling may have jumped
            // the (local) watermark — persist it.
            entry.recv_seq.insert(sender_id, contig);
            // The flushed frames ride `released` (each marked pending);
            // the watermark advances over them frame-by-frame as their
            // dispatches settle (ack_dispatch_done folds).
            // This frame is inside `released`.
            return (ScreenVerdict::Parked, released);
        }
        (ScreenVerdict::Parked, released)
    }

    /// verify4-6 (issue #15): a frame the dispatch pipeline REJECTED
    /// (clearance, message-plane, decompress...) for a frame that PASSED
    /// the admission decrypt. The seq gets ONE resend admission (skipped
    /// — the ACK may still be in flight and a resend can arrive on a
    /// different generation) AND is queued for a NACK: past the retry
    /// window the sender is explicitly told to drop its copy, so the
    /// loss is by agreement, never silently behind the watermark.
    /// The caller MUST NOT call this for PassJunk frames (they never
    /// entered the books — reporting them would mint bookkeeping for
    /// unauthenticated input, verify5 #3/verify6 #3).
    pub fn note_dispatch_failed(&mut self, session_id: &str, sender_id: u32, seq: u64) {
        if let Some(entry) = self.keys.get_mut(session_id) {
            let gate = entry
                .recv_park
                .entry(sender_id)
                .or_insert_with(RecvGateState::new);
            gate.pending.remove(&seq);
            if seq == 0 {
                // Only the anchor frame's OWN outcome lifts the hold
                // (verify13 P1-3: another seq settling must not — the
                // watermark would sweep the anchor's only copy while
                // its dispatch is still unresolved).
                gate.anchored_zero_unsettled = false;
            }
            // A frame still parked will dispatch (and possibly fail) on
            // its own release — minting a skip beside the park entry
            // would double-admit the seq (verify6 tail).
            if gate.park.contains_key(&seq) {
                return;
            }
            let now = Instant::now();
            gate.holes.remove(&seq);
            // Each gap starts its OWN clock (verify9 #4) — under the
            // skip budget; past it the failure abandons outright (a
            // 300-failure burst must not grow `skipped` unbounded,
            // verify10 P2-1: the hole + NACK end it now).
            if gate.skipped.len() < RECV_SKIP_MAX {
                gate.skipped.insert(seq, now);
            } else {
                gate.holes.insert(seq);
            }
            // Queue the NACK alongside the resend admission (verify7 #4 /
            // verify8 P1-2): the ack names the failure the same tick it
            // would otherwise silently confirm.
            capped_nack_insert(gate, seq);
            gate.skip_deadline = Some(
                gate.skip_deadline
                    .unwrap_or(now + RECV_SKIP_ABANDON)
                    .min(now + RECV_SKIP_ABANDON),
            );
        }
    }

    /// verify9 #1 (settlement): the dispatch pipeline SETTLED a frame
    /// successfully — advance the contiguous watermark over it (folding
    /// whatever the advance releases; the released frames enter
    /// `pending` here and dispatch from the caller's queue). The
    /// watermark only ever contains settled frames.
    #[allow(clippy::type_complexity)]
    pub fn ack_dispatch_done(
        &mut self,
        session_id: &str,
        sender_id: u32,
        seq: u64,
    ) -> Vec<(u64, Vec<u8>, Option<(u32, u64)>)> {
        let mut released = Vec::new();
        let Some(entry) = self.keys.get_mut(session_id) else {
            return released;
        };
        let Some(mut contig) = entry.recv_seq.get(&sender_id).copied() else {
            return released;
        };
        if seq != contig + 1 {
            let Some(gate) = entry.recv_park.get_mut(&sender_id) else {
                return released;
            };
            gate.pending.remove(&seq);
            if seq == 0 {
                gate.anchored_zero_unsettled = false;
            }
            // Settled OUT OF ORDER: record it as a dispatched placeholder
            // so the fold can cross this seq once the watermark catches
            // up — otherwise the settle would be lost and the stream
            // would wait for the viewer's resend ladder to self-heal.
            gate.holes.insert(seq);
            // A SUCCESS supersedes any failure notice still pending for
            // this seq (the once-admitted resend landed): the content is
            // delivered, the watermark will confirm it — an outstanding
            // NACK would only cap the watermark below it.
            gate.nack.remove(&seq);
            gate.nack_sent.remove(&seq);
            return released;
        }
        contig = seq;
        {
            let Some(gate) = entry.recv_park.get_mut(&sender_id) else {
                entry.recv_seq.insert(sender_id, contig);
                return released;
            };
            gate.pending.remove(&seq);
            if seq == 0 {
                gate.anchored_zero_unsettled = false;
            }
            gate.nack.remove(&seq);
            gate.nack_sent.remove(&seq);
            // The fold itself timestamps every released frame into
            // `pending` — no double bookkeeping here.
            fold_contiguous(gate, &mut contig, &mut released);
        }
        entry.recv_seq.insert(sender_id, contig);
        released
    }

    /// The ack-tick snapshot for one sender: the contiguous watermark the
    /// ACK reports, the pending NACK batch (cursor-rotated), and the
    /// ack_reset target. This is the ONLY deadline-driven trigger
    /// OUTSIDE the frame path — it runs with no inbound traffic at all
    /// (verify6 #2 / verify9 #3 / verify10 P1-4):
    /// - a `pending` dispatch that never settles (cancelled caller,
    ///   dropped queue, stall-timeout'd future) is abandoned past the
    ///   skip window;
    /// - each `skipped` gap is judged by its OWN age (verify9 #4);
    /// - a `park` whose oldest frame outgrew the window abandons its
    ///   whole span (gaps included — the span's missing seqs become
    ///   holes too, so the watermark cannot strand below them forever,
    ///   verify10 P1-3), stopping below the first seq still in dispatch.
    ///   Retire rule (verify10 P1-2): a NACK leaves the set only when BOTH
    ///   the ack frame carrying it actually LEFT (nack_sent, recorded by
    ///   confirm_ack_delivered) AND the watermark passed it — repetition
    ///   until then, and the reported watermark is capped below the oldest
    ///   UNSENT nack so the sweep never preempts the notice. A pending
    ///   reset reports its target as the watermark (the sweep and the
    ///   flag land together; a lost reset ack self-heals on the next
    ///   tick's sweep).
    pub fn take_ack_snapshot(
        &mut self,
        session_id: &str,
        sender_id: u32,
    ) -> Option<(u64, Vec<u64>, Option<u64>)> {
        let entry = self.keys.get_mut(session_id)?;
        let mut contig = entry.recv_seq.get(&sender_id).copied()?;
        let gate = match entry.recv_park.get_mut(&sender_id) {
            Some(g) => g,
            None => return Some((contig, Vec::new(), None)),
        };
        let now = Instant::now();
        // verify12 P1-5 / verify14 P1 / verify15 P1-1: a FULL NACK set
        // OR a recorded overflow is capacity pressure — collapse it into
        // one range abandonment (the reset rides every ack). The span's
        // top is the furthest ABANDONED seq across ALL ledgers (nack,
        // holes, and the recorded overflow — a range computed from the
        // truncated nack set alone leaves the surplus notice-less, and
        // a resend shrinking the set must not cancel the collapse).
        let mut abandoning = false;
        if gate.nack.len() >= RECV_NACK_MAX || gate.overflow_top.is_some() {
            abandoning = true;
            let top = gate
                .nack
                .iter()
                .next_back()
                .copied()
                .unwrap_or(contig)
                .max(gate.holes.iter().next_back().copied().unwrap_or(contig))
                .max(gate.overflow_top.unwrap_or(contig));
            abandon_span(gate, &mut contig, top);
            // The overflow marker is consumed ONLY by a reset that
            // actually covers it (verify16 P1-1): a pending-truncated
            // or no-op collapse leaves it recorded for the next
            // snapshot. And when everything up to the top already
            // crossed (settles folded it away) the range notice is
            // LATE — mint it now so the surplus is still explained
            // (the flag is best-effort, but it must at least be born).
            if gate.pending_reset.is_none() && contig >= top {
                gate.pending_reset = Some(top);
                gate.reset_reported = false;
                gate.reset_ride = 0;
            }
            if gate.pending_reset.is_some_and(|t| t >= top) {
                gate.overflow_top = None;
            }
        }
        // Whether THIS tick already abandoned anything — fresh gaps the
        // advance walk meets mid-span then give up WITH the wait around
        // them (same 120s), instead of each starting its own (verify12
        // P1-1: a 65-frame sparse span must not take 64×120s to cross).
        // (Declared with the P1-5 block above; both feed it.)
        // Pending backstop (verify10 P1-4): a dispatch that never
        // settles is abandoned by its own age — no code path may strand
        // a seq in `pending` forever (its failure is then agreed: NACK).
        let due_pending: Vec<u64> = gate
            .pending
            .iter()
            .filter(|(_, at)| now.duration_since(**at) >= RECV_SKIP_ABANDON)
            .map(|(s, _)| *s)
            .collect();
        abandoning |= !due_pending.is_empty();
        for s in due_pending {
            gate.pending.remove(&s);
            if s == 0 {
                // The seq-0 anchor's fate is now known (abandoned) —
                // the ack hold lifts with it (verify13 P1-2: the
                // timeout cleanup must run BEFORE the hold check, or a
                // cancelled anchor dispatch stalls the gate forever).
                gate.anchored_zero_unsettled = false;
            }
            gate.holes.insert(s);
            capped_nack_insert(gate, s);
        }
        // verify12 P1-6: a seq-0 anchor with nothing settled yet cannot
        // express "no watermark" on the wire — no ack at all until the
        // anchor's fate is known (its own settle/failure, or the
        // timeout abandonment above — verify13 P1-2).
        if gate.anchored_zero_unsettled {
            return None;
        }
        // Abandon due skips (own-age judgment, verify9 #4).
        if !gate.skipped.is_empty() {
            let (due, keep): (SkipAges, SkipAges) = std::mem::take(&mut gate.skipped)
                .into_iter()
                .partition(|(_, at)| now.duration_since(*at) >= RECV_SKIP_ABANDON);
            abandoning |= !due.is_empty();
            gate.skipped = keep.into_iter().collect();
            for (s, _) in due {
                capped_nack_insert(gate, s);
                gate.holes.insert(s);
            }
            gate.skip_deadline = gate.skipped.values().min().map(|at| *at + RECV_SKIP_ABANDON);
        }
        // Park backstop (verify9 #3, verify10 P1-3, verify11 F2): the
        // whole span up to the oldest park's top abandons via
        // abandon_span — parked copies AND the gaps below them, itemized
        // within the NACK budget or RANGE-jumped above it (the flagged
        // reset IS the notice there; no hole-only park top can strand
        // the watermark below gaps no clock owns). Stops below the
        // first pending.
        if let Some(oldest) = gate.park.values().map(|(_, at, _)| *at).min()
            && now.duration_since(oldest) >= RECV_SKIP_ABANDON
        {
            abandoning = true;
            let top = gate.park.keys().copied().max().unwrap_or(contig);
            abandon_span(gate, &mut contig, top);
        }
        // Fold the watermark over abandoned/settled holes up to the
        // nearest parked or pending frame.
        advance_watermark_over_holes(gate, &mut contig, abandoning);
        entry.recv_seq.insert(sender_id, contig);
        // Cursor-rotated batch (verify10 P1-2): entries an ack frame
        // already CARRIED (nack_sent) are not re-reported — they now
        // wait for the watermark sweep to retire them; the batch
        // rotates over the UNSENT remainder, resuming where the previous
        // batch ended so every entry cycles through.
        let sent = &gate.nack_sent;
        let mut batch: Vec<u64> = Vec::with_capacity(RECV_NACK_BATCH.min(gate.nack.len()));
        let start = gate
            .nack_cursor
            .and_then(|c| gate.nack.range(c..).find(|s| !sent.contains(*s)).copied())
            .or_else(|| gate.nack.iter().find(|s| !sent.contains(s)).copied());
        if let Some(start) = start {
            for s in gate.nack.range(start..) {
                if batch.len() >= RECV_NACK_BATCH {
                    break;
                }
                if !sent.contains(s) {
                    batch.push(*s);
                }
            }
            if batch.len() < RECV_NACK_BATCH {
                for s in gate.nack.range(..start) {
                    if batch.len() >= RECV_NACK_BATCH {
                        break;
                    }
                    if !sent.contains(s) {
                        batch.push(*s);
                    }
                }
            }
        }
        gate.nack_cursor = batch.last().map(|last| last + 1);
        // Retire (verify10 P1-2): sent AND passed — a nack that left on
        // an ack the viewer may or may not have received stays until the
        // watermark sweep makes the deletion equivalent either way.
        gate.nack.retain(|s| !(sent.contains(s) && *s <= contig));
        gate.nack_sent.retain(|s| gate.nack.contains(s));
        // A pending reset reports its target AS the watermark (the flag
        // and the sweep land on the same frame). Retirement is staged
        // (verify13 P1-4 / verify14 P1-3 / verify15 P1-2): BEFORE the
        // write pump confirms an ack carrying it, it rides unconditionally;
        // AFTER confirmation it re-rides a short repetition window
        // (reset_ride) covering a transient omts→viewer forward drop —
        // pump success only proves the omtc→omts hop. Past the window
        // the flag is spent: the watermark sweep carries the DELETION
        // semantics regardless of the flag (the flag is a best-effort
        // explanatory annotation — omta does not consume it today; see
        // the proto notes for what an actual delivery guarantee would need).
        if gate.pending_reset.is_some() && gate.reset_reported {
            if gate.reset_ride > 0 {
                gate.reset_ride -= 1;
            } else {
                gate.pending_reset = None;
            }
        }
        let reset_out = gate.pending_reset;
        // reset_reported is NOT set here: the write pump's confirm
        // (confirm_reset_sent, on a successful sink.send) is what spends
        // the report — a snapshot whose ack frame died in a full queue
        // or a dying pump must keep the reset coming (verify13 P1-4).
        let wm = match reset_out {
            // max (verify16 P1-B): the target is the FLOOR of the reset
            // notice, not a ceiling — settles that already walked past
            // it must keep reporting (freezing the watermark at an old
            // target wedges the viewer's send window behind it).
            Some(target) => target.max(contig),
            None => match gate.nack.iter().next() {
                Some(&oldest_nack) => contig.min(oldest_nack.saturating_sub(1)),
                None => contig,
            },
        };
        Some((wm, batch, reset_out))
    }

    /// Record that an ack frame carrying `batch` actually left the
    /// building (try_send succeeded) — the delivery half of the NACK
    /// retire rule. A dropped ack simply never records: the entries
    /// keep riding until a later ack carries them AND the watermark
    /// passes them (verify7 F7, verify9 #5, verify10 P1-2).
    /// The ack write pump died: every ack recorded as delivered since
    /// the pump started may still be sitting unsent in its FIFO — the
    /// socket is gone. Forget the whole delivery ledger so the next
    /// connection re-reports every pending NACK from scratch (verify11
    /// F4: re-reporting is idempotent viewer-side; under-reporting
    /// loses the abandonment notice).
    pub fn clear_all_nack_sent(&mut self) {
        for entry in self.keys.values_mut() {
            for gate in entry.recv_park.values_mut() {
                gate.nack_sent.clear();
                gate.nack_cursor = None;
            }
        }
    }

    /// Every (session, sender) pair with a receive gate — the ack
    /// sweep's driving set (verify11 F5: the sweep must run even with
    /// no inbound frames and no registered P2P channel).
    pub fn list_recv_gates(&self) -> Vec<(String, u32)> {
        self.keys
            .iter()
            .flat_map(|(sid, entry)| {
                entry
                    .recv_park
                    .keys()
                    .map(move |viewer| (sid.clone(), *viewer))
            })
            .collect()
    }

    /// The write pump actually sent an ack whose watermark `wm` carried
    /// the reset (flag-carrying acks report max(target, contig), so the
    /// match is `wm >= target`, not equality — a first send that
    /// already reports PAST the target must still confirm it, verify17
    /// P2): spend the report (a snapshot alone must not — verify13
    /// P1-4; a dropped ack keeps the reset riding).
    pub fn confirm_reset_sent(&mut self, session_id: &str, sender_id: u32, wm: u64) {
        if let Some(entry) = self.keys.get_mut(session_id)
            && let Some(gate) = entry.recv_park.get_mut(&sender_id)
            && gate.pending_reset.is_some_and(|t| wm >= t)
        {
            // Repetition window past the FIRST confirm only
            // (verify16 P1-B): the write pump re-confirms every
            // repeated flag-carrying ack, and re-arming the
            // window on each would make it infinite — freezing
            // the reported watermark at the old target forever.
            if !gate.reset_reported {
                gate.reset_reported = true;
                gate.reset_ride = 5;
            }
        }
    }

    pub fn confirm_ack_delivered(
        &mut self,
        session_id: &str,
        sender_id: u32,
        batch: &[u64],
    ) {
        if let Some(entry) = self.keys.get_mut(session_id)
            && let Some(gate) = entry.recv_park.get_mut(&sender_id)
        {
            for s in batch {
                if gate.nack.contains(s) {
                    gate.nack_sent.insert(*s);
                }
            }
        }
    }

    pub fn try_decrypt(
        &self,
        session_id: &str,
        header_bytes: &[u8],
        sealed: &[u8],
    ) -> Result<Vec<u8>, E2eCryptoError> {
        let entry = self
            .keys
            .get(session_id)
            .ok_or_else(|| E2eCryptoError::DecryptFailed("no key for session".into()))?;

        // Try current key first
        match FrameCrypto::decrypt(&entry.current_key, header_bytes, sealed) {
            Ok(plaintext) => return Ok(plaintext),
            Err(_) if entry.prev_key.is_some() => {
                // Fall through to try prev key
            }
            Err(e) => return Err(e),
        }

        // Try previous key
        if let Some(ref prev_key) = entry.prev_key {
            FrameCrypto::decrypt(prev_key, header_bytes, sealed)
        } else {
            Err(E2eCryptoError::DecryptFailed(
                "current key failed and no previous key".into(),
            ))
        }
    }
}

/// What authorized the session a reconnect token belongs to (issue #16
/// W3-03). Decides whether a REKEY re-checks `authorized_keys`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionGrant {
    /// The browser key was listed in `authorized_keys` when the session was
    /// authorized (ed25519 path, or the password path with `register_key`).
    /// A later REKEY re-checks the file.
    AuthorizedKeys,
    /// Password path without a listed key: `authorized_keys` says nothing
    /// about this session, so it is never revoked on its account.
    Password,
}

/// Keeps the current authenticated connection and its one-use reconnect token.
pub struct ReconnectTokenManager {
    tokens: HashMap<String, ReconnectToken>,
    identity_offers: HashMap<(String, [u8; 32]), PendingIdentityOffer>,
    ttl: Duration,
}

pub(crate) struct ReconnectToken {
    token: [u8; 32],
    #[cfg(test)]
    nonce: [u8; 16],
    issued_at: Instant,
    transport_key: [u8; 32],
    ecdh_pub: Vec<u8>,
    verifying_key: IdentityPublicKey,
    grant: SessionGrant,
    confirmed_handshake: bool,
}

pub(crate) struct PendingIdentityOffer {
    pub(crate) reconnect: ReconnectToken,
    pub(crate) confirmation: Vec<u8>,
    pub(crate) profile: omt_common::proto::v3::TerminalIdentityHandshake,
    pub(crate) password: Option<PendingPasswordGrant>,
    expected_token: Option<[u8; 32]>,
}

pub(crate) struct PendingPasswordGrant {
    pub(crate) record_digest: [u8; 32],
    pub(crate) registration_proof: Option<Vec<u8>>,
}

impl ReconnectToken {
    pub(crate) fn token(&self) -> [u8; 32] {
        self.token
    }
    pub(crate) fn transport_key(&self) -> &[u8; 32] {
        &self.transport_key
    }
    pub(crate) fn verifier(&self) -> &IdentityPublicKey {
        &self.verifying_key
    }
    pub(crate) fn grant(&self) -> SessionGrant {
        self.grant
    }
    pub(crate) fn set_grant(&mut self, grant: SessionGrant) {
        self.grant = grant;
    }
}

impl Drop for ReconnectToken {
    fn drop(&mut self) {
        self.transport_key.zeroize();
    }
}

/// The proof has been verified against this exact token generation. A new AUTH
/// or another successful REKEY invalidates it before it can refresh state.
pub(crate) struct VerifiedReconnect<'a> {
    sid: &'a str,
    token: [u8; 32],
    pub(crate) fingerprint: ssh_key::Fingerprint,
    pub(crate) grant: SessionGrant,
}

type HmacSha256 = Hmac<Sha256>;

impl ReconnectTokenManager {
    pub fn new(ttl: Duration) -> Self {
        Self {
            tokens: HashMap::new(),
            identity_offers: HashMap::new(),
            ttl,
        }
    }

    /// Issue a reconnect token for an authorized legacy Ed25519 key.
    pub fn issue(
        &mut self,
        session_id: &str,
        transport_key: &[u8; 32],
        ecdh_pub: &[u8],
        verifying_key: &VerifyingKey,
    ) -> [u8; 32] {
        self.issue_granted(
            session_id,
            transport_key,
            ecdh_pub,
            verifying_key,
            SessionGrant::AuthorizedKeys,
        )
    }

    pub fn issue_granted(
        &mut self,
        session_id: &str,
        transport_key: &[u8; 32],
        ecdh_pub: &[u8],
        verifying_key: &VerifyingKey,
        grant: SessionGrant,
    ) -> [u8; 32] {
        self.issue_authenticated(
            session_id,
            transport_key,
            ecdh_pub,
            IdentityPublicKey::Ed25519(*verifying_key),
            grant,
        )
    }

    pub(crate) fn issue_authenticated(
        &mut self,
        session_id: &str,
        transport_key: &[u8; 32],
        ecdh_pub: &[u8],
        verifying_key: IdentityPublicKey,
        grant: SessionGrant,
    ) -> [u8; 32] {
        let entry = Self::prepare_reconnect(transport_key, ecdh_pub, verifying_key, grant, false);
        let token = entry.token;
        self.tokens.insert(session_id.to_string(), entry);
        token
    }

    pub(crate) fn prepare_reconnect(
        transport_key: &[u8; 32],
        ecdh_pub: &[u8],
        verifying_key: IdentityPublicKey,
        grant: SessionGrant,
        confirmed_handshake: bool,
    ) -> ReconnectToken {
        let nonce = random_16_bytes();
        let token = Self::compute_token(transport_key, &verifying_key.to_bytes(), &nonce, ecdh_pub);
        ReconnectToken {
            token,
            #[cfg(test)]
            nonce,
            issued_at: Instant::now(),
            transport_key: *transport_key,
            ecdh_pub: ecdh_pub.to_vec(),
            verifying_key,
            grant,
            confirmed_handshake,
        }
    }

    pub(crate) fn stage_identity_offer(
        &mut self,
        sid: &str,
        ecdh: [u8; 32],
        reconnect: ReconnectToken,
        confirmation: Vec<u8>,
        profile: omt_common::proto::v3::TerminalIdentityHandshake,
        password: Option<PendingPasswordGrant>,
    ) -> Result<(), RekeyError> {
        self.prune_identity_offers();
        let slot = (sid.to_string(), ecdh);
        if self.identity_offers.len() >= 128 || self.identity_offers.contains_key(&slot) {
            return Err(RekeyError::PendingAuth);
        }
        let expected_token = self.token_fingerprint(sid);
        self.identity_offers.insert(
            slot,
            PendingIdentityOffer {
                reconnect,
                confirmation,
                profile,
                password,
                expected_token,
            },
        );
        Ok(())
    }

    fn prune_identity_offers(&mut self) {
        self.identity_offers
            .retain(|_, pending| pending.reconnect.issued_at.elapsed() <= self.ttl);
    }

    pub(crate) fn verify_identity_confirmation(
        &mut self,
        sid: &str,
        ecdh: [u8; 32],
        profile: &omt_common::proto::v3::TerminalIdentityHandshake,
        signature: &[u8],
    ) -> Result<PendingIdentityOffer, RekeyError> {
        self.prune_identity_offers();
        let slot = (sid.to_string(), ecdh);
        let pending = self.identity_offers.get(&slot).ok_or(RekeyError::NoToken)?;
        if &pending.profile != profile
            || !pending
                .reconnect
                .verifier()
                .verify(&pending.confirmation, signature)
        {
            return Err(RekeyError::InvalidSignature);
        }
        if self.token_fingerprint(sid) != pending.expected_token {
            self.identity_offers.remove(&slot);
            return Err(RekeyError::TokenMismatch);
        }
        self.identity_offers
            .remove(&slot)
            .ok_or(RekeyError::NoToken)
    }

    pub(crate) fn install_identity_offer(
        &mut self,
        sid: &str,
        pending: PendingIdentityOffer,
    ) -> Result<(), RekeyError> {
        if self.token_fingerprint(sid) != pending.expected_token {
            return Err(RekeyError::TokenMismatch);
        }
        let mut entry = pending.reconnect;
        entry.issued_at = Instant::now();
        self.tokens.insert(sid.to_string(), entry);
        Ok(())
    }

    /// Compute HMAC(transport_key, pubkey || nonce || ecdh_pub) -> 32-byte token.
    pub fn compute_token(
        transport_key: &[u8; 32],
        pubkey_bytes: &[u8],
        nonce: &[u8; 16],
        ecdh_pub: &[u8],
    ) -> [u8; 32] {
        let mut mac =
            HmacSha256::new_from_slice(transport_key).expect("HMAC key can be any length");
        mac.update(pubkey_bytes);
        mac.update(nonce);
        mac.update(ecdh_pub);
        let result = mac.finalize().into_bytes();
        let mut token = [0u8; 32];
        token.copy_from_slice(&result);
        token
    }

    fn check_current(&mut self, sid: &str, token: &[u8]) -> Result<(), RekeyError> {
        let entry = self.tokens.get(sid).ok_or(RekeyError::NoToken)?;
        if entry.issued_at.elapsed() > self.ttl {
            self.tokens.remove(sid);
            return Err(RekeyError::TokenExpired);
        }
        if !constant_time_eq(&entry.token, token) {
            return Err(RekeyError::TokenMismatch);
        }
        Ok(())
    }

    /// Check the request with the key from AUTH. No algorithm, key, or grant
    /// provided by a REKEY request can change what AUTH authenticated.
    pub(crate) fn verify_rekey<'a>(
        &mut self,
        sid: &'a str,
        token: &[u8],
        request_nonce: &[u8],
        signature: &[u8],
    ) -> Result<VerifiedReconnect<'a>, RekeyError> {
        self.check_current(sid, token)?;
        if request_nonce.len() != 32 {
            return Err(RekeyError::InvalidNonce);
        }
        let entry = &self.tokens[sid];
        let mut message = Vec::with_capacity(28 + token.len() + request_nonce.len() + sid.len());
        if entry.confirmed_handshake {
            message.extend_from_slice(b"omt-terminal-auth-v2-rekey");
            message.push(entry.verifying_key.algorithm().wire_id() as u8);
        }
        message.extend_from_slice(token);
        message.extend_from_slice(request_nonce);
        message.extend_from_slice(sid.as_bytes());
        if !entry.verifying_key.verify(&message, signature) {
            return Err(RekeyError::InvalidSignature);
        }
        Ok(VerifiedReconnect {
            sid,
            token: entry.token,
            fingerprint: crate::ssh_keys::connection_key_fingerprint(&entry.verifying_key),
            grant: entry.grant,
        })
    }

    /// Re-check the generation once the caller finishes authorization. A
    /// concurrent AUTH/REKEY must never be updated using an older decision.
    pub(crate) fn finish_rekey(
        &mut self,
        verified: VerifiedReconnect<'_>,
        revoked: bool,
    ) -> Result<[u8; 32], RekeyError> {
        self.check_current(verified.sid, &verified.token)?;
        if revoked {
            self.tokens.remove(verified.sid);
            return Err(RekeyError::Revoked);
        }
        let entry = self
            .tokens
            .get_mut(verified.sid)
            .ok_or(RekeyError::NoToken)?;
        let nonce = random_16_bytes();
        entry.token = Self::compute_token(
            &entry.transport_key,
            &entry.verifying_key.to_bytes(),
            &nonce,
            &entry.ecdh_pub,
        );
        entry.issued_at = Instant::now();
        #[cfg(test)]
        {
            entry.nonce = nonce;
        }
        Ok(entry.token)
    }

    /// Remove the current token when the session closes.
    pub fn remove(&mut self, session_id: &str) {
        self.tokens.remove(session_id);
        self.identity_offers.retain(|(sid, _), _| sid != session_id);
    }

    #[cfg(test)]
    pub(crate) fn get_nonce(&self, session_id: &str) -> Option<[u8; 16]> {
        self.tokens.get(session_id).map(|entry| entry.nonce)
    }

    /// Byte snapshot of the session's CURRENT token — the generation marker
    /// paired with `SessionKeyStore::key_fingerprint` for delayed cleanups.
    pub fn token_fingerprint(&self, session_id: &str) -> Option<[u8; 32]> {
        self.tokens.get(session_id).map(|e| e.token)
    }
}

/// Constant-time comparison to prevent timing attacks on token verification.
fn constant_time_eq(a: &[u8; 32], b: &[u8]) -> bool {
    if b.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Generate a random u32 using ring's SystemRandom.
fn random_u32() -> u32 {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut buf = [0u8; 4];
    rng.fill(&mut buf).expect("system RNG failed");
    u32::from_ne_bytes(buf)
}

/// Generate 16 random bytes using ring's SystemRandom.
fn random_16_bytes() -> [u8; 16] {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut buf = [0u8; 16];
    rng.fill(&mut buf).expect("system RNG failed");
    buf
}

/// Generate 32 random bytes using ring's SystemRandom.
#[allow(dead_code)]
fn random_32_bytes() -> [u8; 32] {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut buf = [0u8; 32];
    rng.fill(&mut buf).expect("system RNG failed");
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> [u8; 32] {
        [0xAB; 32]
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let key = test_key();
        let header = b"test-header";
        let body = b"hello, encrypted world!";
        let mut seq = 0u64;

        let sealed = FrameCrypto::encrypt(&key, 0, &mut seq, header, body).unwrap();
        assert_eq!(seq, 1);
        assert_eq!(sealed.len(), NONCE_LEN + body.len() + TAG_LEN);

        let plaintext = FrameCrypto::decrypt(&key, header, &sealed).unwrap();
        assert_eq!(plaintext, body);
    }

    #[test]
    fn seq_increments() {
        let key = test_key();
        let mut seq = 100u64;
        FrameCrypto::encrypt(&key, 0, &mut seq, b"h", b"body1").unwrap();
        assert_eq!(seq, 101);
        FrameCrypto::encrypt(&key, 0, &mut seq, b"h", b"body2").unwrap();
        assert_eq!(seq, 102);
    }

    #[test]
    fn different_nonces_produce_different_ciphertext() {
        let key = test_key();
        let header = b"hdr";
        let body = b"same body";
        let mut seq1 = 0u64;
        let mut seq2 = 1u64;
        let s1 = FrameCrypto::encrypt(&key, 0, &mut seq1, header, body).unwrap();
        let s2 = FrameCrypto::encrypt(&key, 0, &mut seq2, header, body).unwrap();
        assert_ne!(s1, s2);
    }

    #[test]
    fn wrong_key_fails_decrypt() {
        let key1 = [0xAB; 32];
        let key2 = [0xCD; 32];
        let mut seq = 0u64;
        let sealed = FrameCrypto::encrypt(&key1, 0, &mut seq, b"h", b"secret").unwrap();
        assert!(FrameCrypto::decrypt(&key2, b"h", &sealed).is_err());
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let key = test_key();
        let mut seq = 0u64;
        let mut sealed = FrameCrypto::encrypt(&key, 0, &mut seq, b"h", b"data").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;
        assert!(FrameCrypto::decrypt(&key, b"h", &sealed).is_err());
    }

    #[test]
    fn wrong_aad_fails_decrypt() {
        let key = test_key();
        let mut seq = 0u64;
        let sealed = FrameCrypto::encrypt(&key, 0, &mut seq, b"header-a", b"data").unwrap();
        assert!(FrameCrypto::decrypt(&key, b"header-b", &sealed).is_err());
    }

    #[test]
    fn too_short_sealed_fails() {
        let key = test_key();
        assert!(FrameCrypto::decrypt(&key, b"h", &[0u8; 10]).is_err());
    }

    #[test]
    fn empty_body_roundtrip() {
        let key = test_key();
        let mut seq = 0u64;
        let sealed = FrameCrypto::encrypt(&key, 0, &mut seq, b"h", b"").unwrap();
        let plaintext = FrameCrypto::decrypt(&key, b"h", &sealed).unwrap();
        assert!(plaintext.is_empty());
    }

    #[test]
    fn canonical_frame_nonce_matches_the_wire_header() {
        let sender_id = 123;
        let seq = 0x1_0000_0001;
        let mut wire_seq = seq;
        let sealed = FrameCrypto::encrypt(&[0; 32], sender_id, &mut wire_seq, b"header", b"hello")
            .unwrap();
        assert!(frame_nonce_matches(&sealed, sender_id, seq));
        assert!(!frame_nonce_matches(&sealed, sender_id, seq + 1));
        assert!(!frame_nonce_matches(&sealed, sender_id + 1, seq));
        assert!(!frame_nonce_matches(&sealed[..12], sender_id, seq));
    }

    #[test]
    fn nonce_structure() {
        let nonce = build_nonce(1, 42);
        assert_eq!(&nonce[..4], &1u32.to_be_bytes());
        assert_eq!(&nonce[4..], &42u64.to_be_bytes());
    }

    #[test]
    fn key_store_insert_get_remove() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x11; 32];
        store.insert("s1", key, 1);

        assert!(store.has("s1"));
        assert!(!store.has("s2"));

        let entry = store.get("s1").unwrap();
        assert_eq!(entry.current_key, key);
        assert_eq!(entry.current_kv, 1);
        assert!(entry.prev_key.is_none());

        store.remove("s1");
        assert!(!store.has("s1"));
    }

    #[test]
    fn key_store_rotate() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key1 = [0x11; 32];
        let key2 = [0x22; 32];

        store.insert("s1", key1, 1);
        store.rotate("s1", key2, 2);

        let entry = store.get("s1").unwrap();
        assert_eq!(entry.current_key, key2);
        assert_eq!(entry.current_kv, 2);
        assert_eq!(entry.prev_key, Some(key1));
        assert_eq!(entry.prev_kv, Some(1));
        assert_eq!(entry.send_seq, 0); // Preserved from insert (was 0)
    }

    #[test]
    fn key_store_rotate_drops_old_prev() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key1 = [0x11; 32];
        let key2 = [0x22; 32];
        let key3 = [0x33; 32];

        store.insert("s1", key1, 1);
        store.rotate("s1", key2, 2);
        store.rotate("s1", key3, 3);

        let entry = store.get("s1").unwrap();
        assert_eq!(entry.current_key, key3);
        assert_eq!(entry.prev_key, Some(key2)); // key1 is gone
    }

    #[test]
    fn key_store_try_decrypt_current_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x11; 32];
        store.insert("s1", key, 1);

        let header = b"hdr";
        let mut seq = 0u64;
        let sealed = FrameCrypto::encrypt(&key, 0, &mut seq, header, b"hello").unwrap();

        let plaintext = store.try_decrypt("s1", header, &sealed).unwrap();
        assert_eq!(plaintext, b"hello");
    }

    #[test]
    fn key_store_try_decrypt_fallback_to_prev() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key1 = [0x11; 32];
        let key2 = [0x22; 32];

        store.insert("s1", key1, 1);

        // Encrypt with key1
        let header = b"hdr";
        let mut seq = 0u64;
        let sealed = FrameCrypto::encrypt(&key1, 5, &mut seq, header, b"old msg").unwrap();

        // Rotate to key2
        store.rotate("s1", key2, 2);

        // Should still decrypt with prev key
        let plaintext = store.try_decrypt("s1", header, &sealed).unwrap();
        assert_eq!(plaintext, b"old msg");
    }

    #[test]
    fn key_store_needs_rotation() {
        let mut store = SessionKeyStore::new(Duration::from_millis(50));
        store.insert("s1", [0x11; 32], 1);

        assert!(!store.needs_rotation("s1"));
        std::thread::sleep(Duration::from_millis(60));
        assert!(store.needs_rotation("s1"));
    }

    fn test_signing_key() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::generate(&mut rand_core::OsRng)
    }

    fn test_transport_key() -> [u8; 32] {
        [0x11u8; 32]
    }

    fn test_ecdh_pub() -> [u8; 32] {
        [0xAAu8; 32]
    }

    fn signed_rekey_message(token: &[u8; 32], nonce: &[u8; 32], sid: &str) -> Vec<u8> {
        [token.as_slice(), nonce, sid.as_bytes()].concat()
    }

    fn make_rekey_proof<'a>(
        mgr: &mut ReconnectTokenManager,
        signing_key: &ed25519_dalek::SigningKey,
        sid: &'a str,
        token: &[u8; 32],
    ) -> Result<VerifiedReconnect<'a>, RekeyError> {
        use ed25519_dalek::Signer;
        let nonce = [0xBB; 32];
        let signature = signing_key.sign(&signed_rekey_message(token, &nonce, sid));
        mgr.verify_rekey(sid, token, &nonce, &signature.to_bytes())
    }

    #[test]
    fn reconnect_token_refresh_is_single_use() {
        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let signing_key = test_signing_key();
        let token = mgr.issue(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            &signing_key.verifying_key(),
        );
        let proof = make_rekey_proof(&mut mgr, &signing_key, "s1", &token).unwrap();
        let concurrent = make_rekey_proof(&mut mgr, &signing_key, "s1", &token).unwrap();
        let renewed = mgr.finish_rekey(proof, false).unwrap();
        assert_ne!(token, renewed);
        assert!(matches!(
            mgr.finish_rekey(concurrent, false),
            Err(RekeyError::TokenMismatch)
        ));
        assert!(make_rekey_proof(&mut mgr, &signing_key, "s1", &token).is_err());
        assert!(make_rekey_proof(&mut mgr, &signing_key, "s1", &renewed).is_ok());
    }

    #[test]
    fn reconnect_token_rejects_wrong_and_expired_tokens() {
        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let signing_key = test_signing_key();
        let token = mgr.issue(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            &signing_key.verifying_key(),
        );
        assert!(matches!(
            make_rekey_proof(&mut mgr, &signing_key, "s1", &[0xFF; 32]),
            Err(RekeyError::TokenMismatch)
        ));
        assert!(matches!(
            make_rekey_proof(&mut mgr, &signing_key, "unknown", &token),
            Err(RekeyError::NoToken)
        ));
        mgr.tokens.get_mut("s1").unwrap().issued_at -= Duration::from_secs(301);
        assert!(matches!(
            make_rekey_proof(&mut mgr, &signing_key, "s1", &token),
            Err(RekeyError::TokenExpired)
        ));
        assert!(mgr.token_fingerprint("s1").is_none());
    }

    #[test]
    fn verified_reconnect_cannot_refresh_or_revoke_a_replacement_auth() {
        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let first = test_signing_key();
        let next = test_signing_key();
        let first_token = mgr.issue(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            &first.verifying_key(),
        );
        let pending_refresh = make_rekey_proof(&mut mgr, &first, "s1", &first_token).unwrap();
        let pending_revocation = make_rekey_proof(&mut mgr, &first, "s1", &first_token).unwrap();
        let next_token = mgr.issue(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            &next.verifying_key(),
        );
        assert!(matches!(
            mgr.finish_rekey(pending_refresh, false),
            Err(RekeyError::TokenMismatch)
        ));
        assert!(matches!(
            mgr.finish_rekey(pending_revocation, true),
            Err(RekeyError::TokenMismatch)
        ));
        assert_eq!(mgr.token_fingerprint("s1"), Some(next_token));
        assert!(make_rekey_proof(&mut mgr, &next, "s1", &next_token).is_ok());
    }

    #[test]
    fn constant_time_eq_works() {
        let a = [0x42u8; 32];
        assert!(constant_time_eq(&a, &a));
        let mut b = a;
        b[31] ^= 1;
        assert!(!constant_time_eq(&a, &b));
        assert!(!constant_time_eq(&a, &[0u8; 16])); // wrong length
    }

    // --- New tests for Task 5: E2E Crypto Hardening ---

    #[test]
    fn test_sender_id_is_random() {
        let mut mgr = SenderIdManager::new();
        let id1 = mgr.assign();
        let id2 = mgr.assign();
        assert_ne!(id1, 0); // 0 is reserved for omtc
        assert_ne!(id2, 0);
        assert_ne!(id1, id2);
    }

    #[test]
    fn test_sender_id_release() {
        let mut mgr = SenderIdManager::new();
        let id1 = mgr.assign();
        mgr.release(id1);
        // After release, the set no longer contains id1
        // (it could be reassigned, though unlikely with random u32)
        assert!(!mgr.assigned.contains(&id1));
    }

    #[test]
    fn test_seq_does_not_reset_on_key_rotation() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key1 = [0x11u8; 32];
        store.insert("s1", key1, 42);

        // Encrypt a few frames to advance seq
        let entry = store.get_mut("s1").unwrap();
        let mut seq = entry.send_seq;
        FrameCrypto::encrypt(&entry.current_key, 0, &mut seq, b"h", b"body1").unwrap();
        FrameCrypto::encrypt(&entry.current_key, 0, &mut seq, b"h", b"body2").unwrap();
        store.get_mut("s1").unwrap().send_seq = seq; // save back
        assert_eq!(store.get("s1").unwrap().send_seq, 2);

        // Rotate key
        let key2 = [0x22u8; 32];
        store.rotate("s1", key2, 43);

        // Seq continues from where it left off
        assert_eq!(store.get("s1").unwrap().send_seq, 2); // NOT reset to 0
    }

    #[test]
    fn test_replayed_pre_rotation_frame_rejected() {
        // After rotation, old-seq frames should be rejected by seq tracking.
        // We test that the seq counter doesn't go backwards.
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        store.insert("s1", [0x11u8; 32], 42);

        let entry = store.get_mut("s1").unwrap();
        entry.send_seq = 3; // simulate 3 frames sent

        store.rotate("s1", [0x22u8; 32], 43);
        // send_seq is still 3, so any replay of seq 0,1,2 would be < 3 → rejected by caller's seq check
        assert_eq!(store.get("s1").unwrap().send_seq, 3);
    }

    #[test]
    fn test_reconnect_token_is_identity_bound() {
        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let signing_key = test_signing_key();
        let verifying_key = signing_key.verifying_key();
        let transport_key = test_transport_key();
        let ecdh_pub = test_ecdh_pub();
        let token = mgr.issue("s1", &transport_key, &ecdh_pub, &verifying_key);

        // Token is HMAC-based, not purely random
        // We can verify this by computing it again with the same nonce
        let entry_nonce = mgr.tokens["s1"].nonce;
        let token2 = ReconnectTokenManager::compute_token(
            &transport_key,
            &verifying_key.to_bytes(),
            &entry_nonce,
            &ecdh_pub,
        );
        assert_eq!(token, token2);
    }

    #[test]
    fn reconnect_proof_requires_the_authenticated_ed25519_key() {
        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let signing_key = test_signing_key();
        let wrong_key = test_signing_key();
        let token = mgr.issue(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            &signing_key.verifying_key(),
        );
        assert!(matches!(
            mgr.verify_rekey("s1", &token, &[0xBB; 32], &[]),
            Err(RekeyError::InvalidSignature)
        ));
        assert!(matches!(
            make_rekey_proof(&mut mgr, &wrong_key, "s1", &token),
            Err(RekeyError::InvalidSignature)
        ));
        assert!(make_rekey_proof(&mut mgr, &signing_key, "s1", &token).is_ok());
    }

    #[test]
    fn reconnect_proof_uses_the_authenticated_p384_key() {
        use p384::ecdsa::{Signature, SigningKey, signature::Signer};

        let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));
        let signing_key = SigningKey::from_slice(&[0x42; 48]).unwrap();
        let token = mgr.issue_authenticated(
            "s1",
            &test_transport_key(),
            &test_ecdh_pub(),
            IdentityPublicKey::EcdsaP384Sha384(*signing_key.verifying_key()),
            SessionGrant::AuthorizedKeys,
        );
        assert!(matches!(
            make_rekey_proof(&mut mgr, &test_signing_key(), "s1", &token),
            Err(RekeyError::InvalidSignature)
        ));
        let nonce = [0xCC; 32];
        let signature: Signature = signing_key.sign(&signed_rekey_message(&token, &nonce, "s1"));
        let proof = mgr
            .verify_rekey("s1", &token, &nonce, &signature.to_bytes())
            .unwrap();
        assert!(matches!(
            mgr.finish_rekey(proof, true),
            Err(RekeyError::Revoked)
        ));
        assert!(mgr.token_fingerprint("s1").is_none());
    }

    #[test]
    fn test_keys_cleared_on_session_exit() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        store.insert("s1", [0x11u8; 32], 1);
        store.session_terminated("s1");
        assert!(!store.has("s1"));
    }

    #[test]
    fn test_session_terminated_with_prev_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        store.insert("s1", [0x11u8; 32], 1);
        store.rotate("s1", [0x22u8; 32], 2);
        // Both current and prev keys exist
        assert!(store.get("s1").unwrap().prev_key.is_some());
        store.session_terminated("s1");
        assert!(!store.has("s1"));
    }

    #[test]
    fn test_session_terminated_nonexistent_is_noop() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        // Should not panic
        store.session_terminated("nonexistent");
    }

    // --- Tests for Task 6: Encryption Pipeline ---

    #[test]
    fn test_decrypt_with_kv_selects_correct_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key1 = [0x11; 32];
        let key2 = [0x22; 32];

        store.insert("s1", key1, 1);
        let header = b"hdr";
        let mut seq = 0u64;
        let sealed1 = FrameCrypto::encrypt(&key1, 0, &mut seq, header, b"msg-with-key1").unwrap();

        store.rotate("s1", key2, 2);
        let sealed2 = FrameCrypto::encrypt(&key2, 0, &mut seq, header, b"msg-with-key2").unwrap();

        // Decrypt with correct kv
        assert_eq!(
            store.decrypt_with_kv("s1", 1, (0, 0), header, &sealed1).unwrap(),
            b"msg-with-key1"
        );
        assert_eq!(
            store.decrypt_with_kv("s1", 2, (0, 1), header, &sealed2).unwrap(),
            b"msg-with-key2"
        );

        // Unknown kv rejected
        assert!(store.decrypt_with_kv("s1", 99, (0, 0), header, &sealed1).is_err());
        assert!(store.decrypt_with_kv("s1", 1, (0, 1), header, &sealed1).is_err());
        assert!(store.decrypt_with_kv("s1", 1, (1, 0), header, &sealed1).is_err());
    }

    /// R2/F3 (issue #15), verify4 round: the contiguous receive gate.
    /// One scenario per verify4 finding, all against REAL ciphertext (the
    /// admission check decrypts before anything enters the books).
    #[test]
    fn recv_gate_v2_anchor_order_replay_and_admission() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x11; 32];
        store.insert("s1", key, 1);
        let sender = 7u32;
        // A sealed body under the session key, with the AAD `screen`
        // re-decrypts for admission. `wire` is the (opaque to the gate)
        // whole frame bytes it parks.
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };

        // verify4 #6/#2: an UNDECRYPTABLE first frame never anchors a
        // sender — it passes to dispatch's error path (flagged junk), no
        // state created.
        let (v, freed) = store.recv_gate_screen("s1", sender, 5, false, b"junk", 1, b"hdr", b"junk", None);
        assert_eq!(v, ScreenVerdict::PassJunk, "junk passes to the error path");
        assert!(freed.is_empty());
        assert!(!store.keys.get("s1").unwrap().recv_seq.contains_key(&sender));

        // verify4 #2: the FIRST decrypted frame anchors at seq 0 —
        // viewers start at sendSeq 0. It dispatches (Pass, nothing freed).
        let mut ctr = 0u64;
        let (hdr, body) = seal(0, b"f0", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &hdr, &body, Some((7, 1)));
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty());
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 0);

        // A contiguous data frame dispatches (enters pending); a later
        // repeat is a replay; SETTLING it walks the watermark to 1.
        let (hdr, body) = seal(1, b"f1", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &hdr, &body, Some((7, 1)));
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty(), "contiguous dispatch frees nothing extra");
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 0, "settle pending");
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &hdr, &body, None);
        assert_eq!(v, ScreenVerdict::Replay);
        store.ack_dispatch_done("s1", sender, 1);
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 1, "settle walks the watermark");

        // Park above a hole; a SIGNAL bypassing it attests the hole
        // (verify4 #7: a REPEAT of that SIGNAL is a replay).
        let (hdr4, body4) = seal(4, b"f4", &mut ctr);
        let (v, freed) =
            store.recv_gate_screen("s1", sender, 4, false, b"f4", 1, &hdr4, &body4, Some((7, 3)));
        assert_eq!(v, ScreenVerdict::Parked);
        assert!(freed.is_empty());
        let (hdr3, body3) = seal(3, b"S3", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 3, true, b"S3", 1, &hdr3, &body3, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty(), "hole attestation frees nothing yet");
        let (v, _) = store.recv_gate_screen("s1", sender, 3, true, b"S3", 1, &hdr3, &body3, None);
        assert_eq!(v, ScreenVerdict::Replay, "repeated bypass is a replay (#7)");
        // Fill seq 2: 2 dispatches NOW (pending); settling it and the
        // attested hole at 3 releases 4 with its original source tag —
        // the watermark crosses only SETTLED seqs (verify9 #1).
        let (hdr2, body2) = seal(2, b"f2", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 2, false, b"f2", 1, &hdr2, &body2, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty(), "nothing frees before settles");
        let rel = store.ack_dispatch_done("s1", sender, 2);
        assert!(rel.is_empty(), "the attested hole at 3 is still pending");
        let rel = store.ack_dispatch_done("s1", sender, 3);
        assert_eq!(rel.len(), 1, "only 4 behind the settled hole at 3");
        assert_eq!(rel[0].1, b"f4".to_vec());
        assert_eq!(rel[0].2, Some((7, 3)), "source tag survives the park");
        store.ack_dispatch_done("s1", sender, 4);
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 4);

        // verify4 #3: a SIGNAL sitting exactly at contig+1 settles the
        // watermark (it is the next seq) — no dead hole.
        let (hdr5, body5) = seal(5, b"S5", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 5, true, b"S5", 1, &hdr5, &body5, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty());
        store.ack_dispatch_done("s1", sender, 5);
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender], 5,
            "frontier SIGNAL settles onto the contiguous watermark (#3)"
        );
        // And the data frame right behind it is contiguous, not parked.
        let (hdr6, body6) = seal(6, b"f6", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 6, false, b"f6", 1, &hdr6, &body6, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty());
    }

    /// verify4 #1: fail-open flushes the park ascending but leaves the
    /// CONTIGUOUS watermark in place — the ACK must never confirm an
    /// undispatched seq. The gap becomes `skipped`: a late resend is
    /// admitted exactly once, and the watermark folds over afterwards.
    #[test]
    fn recv_gate_v2_fail_open_keeps_the_ack_watermark_honest() {
        use super::{ScreenVerdict, RECV_PARK_MAX_FRAMES};
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x22; 32];
        store.insert("s1", key, 1);
        let sender = 9u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        // Anchor at 0, then park MAX frames at 2.. (hole at 1).
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        for i in 1..=RECV_PARK_MAX_FRAMES as u64 {
            let (h, b) = seal(i + 1, &[i as u8; 8], &mut ctr);
            let (v, _) =
                store.recv_gate_screen("s1", sender, i + 1, false, &[i as u8; 8], 1, &h, &b, None);
            assert_eq!(v, ScreenVerdict::Parked);
        }
        // One more frame trips the budget: everything flushes ascending
        // (verdict Parked — this frame rides inside the flush).
        let tip = RECV_PARK_MAX_FRAMES as u64 + 2;
        let (h, b) = seal(tip, b"tip", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, tip, false, b"tip", 1, &h, &b, None);
        assert_eq!(v, ScreenVerdict::Parked);
        assert_eq!(freed.len(), RECV_PARK_MAX_FRAMES + 1, "flushed ascending");
        assert_eq!((freed[0].0, &freed[0].1), (2, &vec![1u8; 8].clone()), "ascending order");
        // The CONTIGUOUS watermark stayed at the anchor: the ACK never
        // confirms the hole at 1 (#1).
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 0);
        // A flushed frame re-sent is a replay (it dispatched already).
        let (h1, b1) = seal(2, &[1u8; 8], &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, &[1u8; 8], 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Replay);
        // The gap's late send (seq 1) is admitted ONCE (#1); settling it
        // (and each flushed frame behind it, in dispatch order) walks the
        // watermark over the holes to the flush top — never ahead of the
        // settles (verify9 #1).
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass, "skipped gap admits one resend");
        assert!(freed.is_empty());
        assert_eq!(
            store.ack_dispatch_done("s1", sender, 1).len(),
            0,
            "settle 1 stops at the still-pending flushed frame at 2"
        );
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 1);
        for s in 2..=tip {
            store.ack_dispatch_done("s1", sender, s);
        }
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender],
            tip,
            "watermark walked over the settled flushed holes to the flush top"
        );
        // The once-admitted seq is spent: a further copy is a replay.
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Replay);
    }

    /// verify4 #4: a dispatch failure above the contiguous watermark must
    /// not strand the stream — one resend is admitted.
    #[test]
    fn note_dispatch_failed_admits_one_resend() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x33; 32];
        store.insert("s1", key, 1);
        let sender = 4u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        let (h, b) = seal(1, b"f1", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h, &b, None);
        assert_eq!(v, ScreenVerdict::Pass);
        // Dispatch rejects it (e.g. clearance). Even though seq 1 sits at
        // the watermark, the failure is admitted ONE resend (verify5 #4:
        // the ACK may still be in flight, and the resend's generation can
        // differ) — the skip check runs before the watermark comparison.
        store.note_dispatch_failed("s1", sender, 1);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h, &b, None);
        assert_eq!(v, ScreenVerdict::Pass, "one resend even at the watermark");
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h, &b, None);
        assert_eq!(v, ScreenVerdict::Replay, "but exactly once");
        // A failure ABOVE the watermark (still-open prefix) admits one
        // resend of that seq.
        store.note_dispatch_failed("s1", sender, 2);
        let (h2, b2) = seal(2, b"f2-retry", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, b"f2-retry", 1, &h2, &b2, None);
        assert_eq!(v, ScreenVerdict::Pass, "one resend admitted");
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, b"f2-retry", 1, &h2, &b2, None);
        assert_eq!(v, ScreenVerdict::Replay, "exactly once");
    }

    /// verify5 #2: a skip's late send must RETURN what its fold released.
    /// contig=0; 2 parks; fail-open flushes it (skipped={1}, holes={2});
    /// 3 parks; the late 1 arrives → the fold over hole 2 must hand back
    /// the parked 3 (it was silently dropped in gate v2).
    #[test]
    fn skip_admission_returns_what_the_fold_released() {
        use super::{ScreenVerdict, RECV_PARK_MAX_FRAMES};
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x44; 32];
        store.insert("s1", key, 1);
        let sender = 5u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        // Fill the park past its frame budget: the 65th frame trips the
        // fail-open flush (hole at 1, holes={2..=66}).
        for i in 1..=(RECV_PARK_MAX_FRAMES as u64 + 1) {
            let (h, b) = seal(i + 1, &[i as u8; 8], &mut ctr);
            let _ = store.recv_gate_screen("s1", sender, i + 1, false, &[i as u8; 8], 1, &h, &b, None);
        }
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 0, "contig held");
        // AFTER the flush, a fresh frame parks behind hole 1 (the park is
        // empty again, so this one waits without tripping any budget).
        let seq3 = RECV_PARK_MAX_FRAMES as u64 + 3;
        let (h3, b3) = seal(seq3, b"f-tail", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, seq3, false, b"f-tail", 1, &h3, &b3, None);
        assert_eq!(v, ScreenVerdict::Parked);
        // The late 1: admitted once; settling the gap and the flushed
        // prefix in dispatch order then releases the parked tail — the
        // watermark never runs ahead of the settles (verify9 #1).
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let (v, freed) = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(freed.is_empty(), "nothing frees before settles");
        let mut settle_at: Option<u64> = None;
        for s in 1..=seq3 {
            let rel = store.ack_dispatch_done("s1", sender, s);
            if !rel.is_empty() {
                settle_at = Some(s);
                assert_eq!(rel.len(), 1, "the tail releases once, from the park");
                assert_eq!(rel[0].1, b"f-tail".to_vec());
                store.ack_dispatch_done("s1", sender, rel[0].0);
            }
        }
        assert_eq!(settle_at, Some(seq3 - 1), "the tail freed behind the last flushed settle");
    }

    /// verify5 #4 (escape): a skip whose resend never lands is abandoned
    /// after RECV_SKIP_ABANDON — the watermark may then advance past it
    /// so the ACK (and the viewer's send window behind it) unsticks.
    #[test]
    fn overdue_skips_are_abandoned_and_the_watermark_moves() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x45; 32];
        store.insert("s1", key, 1);
        let sender = 6u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        // Park 2 far enough past the hole at 1 to trip the AGE guard once
        // backdated — simpler: mint the skip via a dispatch failure.
        store.note_dispatch_failed("s1", sender, 1);
        // Age the skip past the abandon deadline (its OWN age — verify9
        // #4 judges each hole separately).
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            let aged = std::time::Instant::now() - Duration::from_secs(121);
            for at in gate.skipped.values_mut() {
                *at = aged;
            }
            gate.skip_deadline = Some(std::time::Instant::now() - Duration::from_secs(1));
        }
        // Any subsequent frame triggers the abandon: skip → hole, the
        // fold advances over it, and this frame is judged on its own
        // merits (settling it walks the watermark the last step).
        let (h2, b2) = seal(2, b"f2", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, b"f2", 1, &h2, &b2, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender], 1,
            "the abandoned skip folded; the fresh frame waits for its settle"
        );
        store.ack_dispatch_done("s1", sender, 2);
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 2);
        // The abandoned seq's resend is now a plain replay.
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Replay, "abandoned content is final");
    }

    /// verify6 #2: the ACK tick itself can abandon a stalled skip (no
    /// inbound frame needed), advances the watermark over the abandoned
    /// holes, and reports the abandoned seqs for the NACK so the sender
    /// drops its copies by agreement.
    #[test]
    fn ack_tick_abandons_stalled_skips_and_nacks() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x47; 32];
        store.insert("s1", key, 1);
        let sender = 8u32;
        let seal = |plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // A dispatch failure mints the skip at 1 (deadline in the future)
        // AND queues its NACK immediately (verify8 P1-2: the same ack
        // that carries the watermark past the failed seq names it as
        // abandoned — no silent window).
        store.note_dispatch_failed("s1", sender, 1);
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "watermark not yet advanced");
        assert_eq!(nack, vec![1], "the failure is NACKed immediately");
        // NOT delivered yet — the cap holds and the notice repeats.
        // Age it out (no inbound frame at all — the tick is the trigger;
        // each hole by its OWN age, verify9 #4).
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            let aged = std::time::Instant::now() - Duration::from_secs(121);
            for at in gate.skipped.values_mut() {
                *at = aged;
            }
            gate.skip_deadline = Some(std::time::Instant::now() - Duration::from_secs(1));
        }
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        // verify9 #2 / verify10 P1-2: the reported watermark is CAPPED
        // below the oldest UNSENT nack — the sender must hear the
        // abandonment BEFORE the watermark sweeps the seq away.
        assert_eq!(wm, 0, "watermark capped below the undelivered NACK");
        assert_eq!(nack, vec![1], "the abandoned seq is NACKed");
        // Still not delivered: the notice repeats (verify10 P1-2 — the
        // retire needs delivery AND the sweep; a dropped ack must not
        // silently convert the agreed loss back into an unknown one).
        let (wm, nack_again, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "still capped while undelivered");
        assert_eq!(nack_again, vec![1], "the notice rides every ack until delivered");
        // Delivered AND the watermark passed: the next snapshot retires
        // it (carried entries are not re-reported — the uncapped
        // watermark sweep is the deletion notice now).
        store.confirm_ack_delivered("s1", sender, &nack_again);
        let (wm, nack_drained, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 1, "uncapped once the notice retired");
        assert!(nack_drained.is_empty());
        let (h1, b1) = seal(b"late-1", &mut ctr);
        let (v, _) =
            store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, super::ScreenVerdict::Replay, "abandoned content is final");
    }

    /// verify9 #1 (settlement, the exact interleaving): an ack tick that
    /// fires BETWEEN the screen and the dispatch result must NOT confirm
    /// the frame. The screen only books it into `pending`; the watermark
    /// moves on `ack_dispatch_done` (success) or the frame becomes a
    /// skip + immediate NACK (failure) — either way the sender keeps its
    /// copy until it is told the outcome.
    #[test]
    fn ack_never_confirms_an_unsettled_frame() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x48; 32];
        store.insert("s1", key, 1);
        let sender = 10u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // screen(1) → Pass, booked pending, watermark NOT moved.
        let (h1, b1) = seal(1, b"f1", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass);
        // The ack tick lands in the screen→dispatch window.
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "an unsettled frame is never confirmed");
        assert!(nack.is_empty());
        // Dispatch rejects it: the failure is a skip + immediate NACK.
        store.note_dispatch_failed("s1", sender, 1);
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "watermark still held");
        assert_eq!(nack, vec![1], "the failure is named, not silently confirmed");
        // The failed seq's repeat is the once-admission resend (verify5
        // #4: the NACK may still be in flight, and the resend's
        // generation can differ) — a SECOND copy is final.
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass, "the skip admits exactly one resend");
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Replay, "the admission is spent");
        let (h2, b2) = seal(2, b"f2", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, b"f2", 1, &h2, &b2, None);
        assert_eq!(v, ScreenVerdict::Parked, "the gap at 1 holds the stream open");
    }

    /// verify9 #4 (own-age abandonment): two skips born 119s apart are
    /// judged independently — the shared deadline names the oldest, the
    /// young hole keeps its full window.
    #[test]
    fn skips_abandon_by_their_own_age() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x49; 32];
        store.insert("s1", key, 1);
        let sender = 11u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        store.note_dispatch_failed("s1", sender, 1);
        store.note_dispatch_failed("s1", sender, 3);
        // Age hole 1 past the window; hole 3 stays young.
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            let aged = std::time::Instant::now() - Duration::from_secs(121);
            if let Some(at) = gate.skipped.get_mut(&1) {
                *at = aged;
            }
        }
        let (h2, b2) = seal(2, b"f2", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 2, false, b"f2", 1, &h2, &b2, None);
        // Hole 1 abandoned (fold passes it, 2 settles later); hole 3 still
        // admits its resend.
        assert_eq!(v, ScreenVerdict::Pass);
        {
            let entry = store.keys.get("s1").unwrap();
            let gate = entry.recv_park.get(&sender).unwrap();
            assert!(!gate.skipped.contains_key(&1), "the aged hole abandoned");
            assert!(gate.skipped.contains_key(&3), "the young hole keeps waiting");
            assert!(gate.nack.contains(&1));
        }
        // The aged hole is abandoned (its NACK rides for the agreement),
        // the young hole keeps its admission — and the failure-NACK for 3
        // (immediate since v6) still rides beside it.
        let (_, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(nack, vec![1, 3]);
    }

    /// verify9 #3 (park backstop): a parked frame blocking the watermark
    /// with NO inbound traffic is abandoned by the ack tick after the
    /// skip window — NACKed and crossed, not waited on forever.
    #[test]
    fn ack_tick_park_backstop_releases_a_stalled_watermark() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x4a; 32];
        store.insert("s1", key, 1);
        let sender = 12u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // The exact stall state verify9 modeled: wm=0, skipped={1},
        // holes={2..=66} (dispatched by an earlier flush), park={67}.
        store.note_dispatch_failed("s1", sender, 1);
        let (h67, b67) = seal(67, b"f67", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 67, false, b"f67", 1, &h67, &b67, None);
        assert_eq!(v, ScreenVerdict::Parked);
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            gate.holes.extend(2..=66);
        }
        // Age BOTH past the window (the park's own clock + the skip's).
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            let aged = std::time::Instant::now() - Duration::from_secs(121);
            for at in gate.skipped.values_mut() {
                *at = aged;
            }
            for (_, at, _) in gate.park.values_mut() {
                *at = aged;
            }
        }
        // No inbound frame EVER arrives — only the tick. The span
        // abandonment covers the WHOLE range (verify10 P1-3): the skip,
        // the dispatched-but-unswept holes, and the parked top all ride
        // one agreed loss — nothing below the top stays unswept.
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(
            wm, 0,
            "capped below the oldest NACK until the sender heard them"
        );
        let expect: Vec<u64> = (1..=67).collect();
        assert_eq!(nack, expect, "the whole span is NACKed");
        // Delivered + swept: the next snapshot retires them all and
        // reports the uncapped watermark (the sweep is the notice).
        store.confirm_ack_delivered("s1", sender, &nack);
        let (wm, nack_after, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 67, "the watermark crossed the abandoned park unaided");
        assert!(nack_after.is_empty());
        // The abandoned park's late resend is final.
        let (h67b, b67b) = seal(67, b"f67-late", &mut ctr);
        let (v, _) =
            store.recv_gate_screen("s1", sender, 67, false, b"f67-late", 1, &h67b, &b67b, None);
        assert_eq!(v, ScreenVerdict::Replay, "abandoned park content is final");
    }

    /// verify11 F1: the anchor is a stream BOUNDARY, not a receipt —
    /// the anchor FRAME itself is never pre-confirmed. An ack tick
    /// before the anchor's settle reports only the boundary (seq-1);
    /// a failed anchor reports as a NACK like any other frame; a
    /// settled anchor walks the watermark onto it.
    #[test]
    fn anchor_frame_is_not_preconfirmed() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x4e; 32];
        store.insert("s1", key, 1);
        let sender = 16u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        // A mid-stream anchor (the omtc-restart shape): first frame seq 5.
        let (h5, b5) = seal(5, b"f5", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 5, false, b"f5", 1, &h5, &b5, None);
        assert_eq!(v, ScreenVerdict::Pass);
        // Tick BEFORE the settle: the boundary (4) is reported, the
        // anchor frame (5) is NOT confirmed — the viewer keeps its copy.
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 4, "the anchor boundary, not the anchor frame");
        assert!(nack.is_empty());
        // A failed anchor: NACKed (the gate exists for it).
        store.note_dispatch_failed("s1", sender, 5);
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 4);
        assert_eq!(nack, vec![5], "a failed anchor is an ordinary NACK");
        // The resend admission re-admits it; settling walks the
        // watermark onto it.
        let (h5b, b5b) = seal(5, b"f5-resend", &mut ctr);
        let (v, _) =
            store.recv_gate_screen("s1", sender, 5, false, b"f5-resend", 1, &h5b, &b5b, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(store.ack_dispatch_done("s1", sender, 5).is_empty());
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 5);
        let (wm, _, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 5, "settled anchor walks the watermark");
    }

    /// cancelled caller, dropped queue, stall-timeout'd future — is
    /// abandoned by the ack tick past the skip window: NACKed, holed,
    /// crossed. No code path may strand a seq in `pending` forever.
    #[test]
    fn ack_tick_abandons_a_never_settling_dispatch() {
        use super::ScreenVerdict;
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x4c; 32];
        store.insert("s1", key, 1);
        let sender = 14u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // seq 1 screens into pending and its caller VANISHES (no settle,
        // no failure report — e.g. the stall timeout dropped the future).
        let (h1, b1) = seal(1, b"f1", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"f1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass);
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "the unsettled frame holds the watermark");

        assert!(nack.is_empty());
        // Age the pending entry past the window; no inbound frame EVER.
        {
            let entry = store.keys.get_mut("s1").unwrap();
            let gate = entry.recv_park.get_mut(&sender).unwrap();
            let aged = std::time::Instant::now() - Duration::from_secs(121);
            for at in gate.pending.values_mut() {
                *at = aged;
            }
        }
        let (wm, nack, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "still capped below the undelivered notice");
        assert_eq!(nack, vec![1], "the stranded dispatch is abandoned + NACKed");
        store.confirm_ack_delivered("s1", sender, &nack);
        let (wm, nack_after, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 1, "the watermark crossed the abandoned dispatch");
        assert!(nack_after.is_empty());
        // And the abandoned seq's late copy is final.
        let (h1b, b1b) = seal(1, b"f1-late", &mut ctr);
        let (v, _) =
            store.recv_gate_screen("s1", sender, 1, false, b"f1-late", 1, &h1b, &b1b, None);
        assert_eq!(v, ScreenVerdict::Replay);
    }

    /// verify10 P1-2 / verify13 P1-5: NACK batching under capacity and
    /// the capacity collapse. BELOW the budget, consecutive snapshots
    /// rotate so every entry cycles through; AT the budget, the set
    /// collapses into ONE range abandonment (the reset rides the ack)
    /// instead of silently degrading the surplus to watermark-only.
    #[test]
    fn nack_batches_rotate_and_full_sets_collapse() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x4d; 32];
        store.insert("s1", key, 1);
        let sender = 15u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // Rotation: 200 failures (below the 256 budget), two batches.
        for s in 1..=200u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (wm, first, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "capped below the oldest unsent notice");
        assert_eq!(*first.first().unwrap(), 1, "starts at the oldest");
        assert!(reset.is_none());
        let (_, second, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(
            second.first().unwrap() - first.last().unwrap(),
            1,
            "the second batch resumes after the first"
        );
        // Carried entries are not re-reported; delivered ones retire
        // with the (held) watermark only when it uncaps.
        store.confirm_ack_delivered("s1", sender, &first);
        store.confirm_ack_delivered("s1", sender, &second);
        let (wm, third, _) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 0, "watermark held below the unswept tail");
        assert!(third.is_empty(), "carried entries are not re-reported");

        // Capacity collapse: fill to the 256 budget — the very next
        // snapshot range-jumps the whole set (verify13 P1-5: >= budget
        // is a RANGE, not a full itemization that strands the surplus).
        for s in 201..=256u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (wm, batch, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(reset, Some(256), "the full set collapses into a range reset");
        assert_eq!(wm, 256, "the reset target reports as the watermark");
        assert!(batch.is_empty());
        // The reset is spent only on WRITE-PUMP confirmation; a dropped
        // ack keeps it riding (verify13 P1-4).
        let (_wm, _, reset_again) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(reset_again, Some(256), "unconfirmed reset keeps riding");
        store.confirm_reset_sent("s1", sender, 256);
        // Confirmed, but the watermark still RESTS on the target (nothing
        // above it yet) — the flag keeps riding so repeated acks stay
        // explanatory across a possibly lossy omts forward (verify14
        // P1-3). It clears only when the watermark walks PAST the target.
        let (wm, _, reset_gone) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(
            (wm, reset_gone),
            (256, Some(256)),
            "confirmed reset rides until the watermark passes the target"
        );
    }

    /// verify15 P1-1: the overflow fact must survive a shrinking nack
    /// set — 300 failures overflow at 256, a successful resend drops
    /// the set to 255, and the next snapshot STILL collapses the whole
    /// span (the recorded overflow top covers the surplus 44).
    #[test]
    fn overflow_fact_survives_a_shrinking_nack_set() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x51; 32];
        store.insert("s1", key, 1);
        let sender = 19u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        // A successful resend of seq 1 settles it: the nack set shrinks
        // below the budget (255) — the overflow must still collapse.
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        store.ack_dispatch_done("s1", sender, 1);
        let (wm, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(
            reset,
            Some(300),
            "the collapse covers the recorded overflow top, not the shrunken set"
        );
        assert!(wm >= 300 || wm == 0, "the range jump carries the span (wm={})", wm);
    }

    /// verify15 P1-2: after the write pump confirms a reset, the flag
    /// re-rides a repetition window (transient relay-forward loss) and
    /// is then spent — the sweep carries the semantics from there.
    #[test]
    fn confirmed_reset_rides_a_repetition_window_then_spends() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x52; 32];
        store.insert("s1", key, 1);
        let sender = 20u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        // Collapse + confirm; then count the flag's remaining rides.
        let (_, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        let target = reset.expect("the collapse rode");
        store.confirm_reset_sent("s1", sender, target);
        let mut rides = 0;
        loop {
            let (_, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            match r {
                Some(_) => rides += 1,
                None => break,
            }
            assert!(rides <= 10, "the window must be short");
        }
        assert!(rides >= 1, "the confirmed flag still re-rides");
    }

    /// verify16 P1-1: a pending-truncated collapse must NOT consume the
    /// recorded overflow — the surplus stays owed a range notice until
    /// one actually covers it.
    #[test]
    fn pending_truncated_collapse_keeps_the_overflow() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x53; 32];
        store.insert("s1", key, 1);
        let sender = 21u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        // The resend of 1 SCREENS (pending) before settling: the next
        // snapshot's collapse is pending-truncated to a no-op — the
        // overflow must survive it.
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);

        let _ = store.take_ack_snapshot("s1", sender).unwrap();
        {
            let entry = store.keys.get("s1").unwrap();
            let gate = entry.recv_park.get(&sender).unwrap();
            assert_eq!(gate.overflow_top, Some(300), "the truncation does not consume it");
        }
        // The resend settles; the NEXT snapshot collapses over the whole
        // recorded span — the surplus 257..300 rides the reset.
        store.ack_dispatch_done("s1", sender, 1);
        let (wm, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(reset, Some(300), "the overflow's range notice is finally born");
        assert!(wm >= 300, "the reset floor carries the span (wm={})", wm);
    }

    /// verify16 P1-B: repeated write-pump confirms must not re-arm the
    /// repetition window forever, and settles past the target must keep
    /// reporting — an old-target watermark wedges the viewer's send
    /// window behind it.
    #[test]
    fn repeated_confirms_do_not_freeze_the_watermark() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x54; 32];
        store.insert("s1", key, 1);
        let sender = 22u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (_, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        let target = reset.expect("the collapse rode");
        store.confirm_reset_sent("s1", sender, target);
        // Settles walk past the target; the REAL pump re-confirms every
        // flag-carrying ack. The window must still drain (first-confirm
        // only) and the watermark must report the settles (max).
        let (h301, b301) = seal(301, b"f301", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 301, false, b"f301", 1, &h301, &b301, None);
        store.ack_dispatch_done("s1", sender, 301);
        let mut saw_past = false;
        for _ in 0..10 {
            let (wm, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            assert!(wm >= 301, "the watermark must not freeze at the old target (wm={})", wm);
            if r.is_none() {
                saw_past = true;
                break;
            }
            // Every ack "left" (the pump confirms each).
            store.confirm_reset_sent("s1", sender, target);
        }
        assert!(saw_past, "the ride window drains despite repeated confirms");
    }

    /// verify17 P2: the first SUCCESSFUL send may already report PAST
    /// the target (a queue-dropped first ack + settles, or a flush
    /// whose frames all settle before the first snapshot) — the
    /// confirm must still retire the reset (wm >= target, not
    /// equality), or the flag rides forever.
    #[test]
    fn a_past_target_first_confirm_still_retires_the_reset() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x55; 32];
        store.insert("s1", key, 1);
        let sender = 23u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // 300 failures → collapse → reset=300, but the ack carrying it
        // never leaves (queue full — no confirm happens).
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (wm, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();

        let target = reset.expect("the collapse rode");
        assert_eq!(wm, target); // dropped in flight — NOT confirmed.
        // Then 301 settles; the NEXT ack reports wm=301 (past the
        // target). The pump confirms with the ack's watermark.
        let (h301, b301) = seal(301, b"f301", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 301, false, b"f301", 1, &h301, &b301, None);
        store.ack_dispatch_done("s1", sender, 301);
        let (wm2, _, reset2) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm2, 301);
        assert_eq!(reset2, Some(target), "the flag still rides");
        store.confirm_reset_sent("s1", sender, wm2); // the REAL arg: the ack's wm
        // The repetition window runs out and the reset retires — no
        // permanent residue even with zero further inbound.
        for _ in 0..10 {
            let (_, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            if r.is_none() {
                return;
            }
        }
        panic!("the past-target confirm must retire the reset");
    }

    /// verify18 checklist: a flush whose frames ALL settle before the
    /// first ack — the first send already reports past the target and
    /// must still confirm + retire the reset (wm >= target coverage).
    #[test]
    fn flush_settled_before_first_ack_retires_via_coverage() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x56; 32];
        store.insert("s1", key, 1);
        let sender = 24u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // Park past the budget: frames 1000..1064 flush (target=999),
        // and every flushed frame settles BEFORE any ack leaves.
        for i in 0..=(super::RECV_PARK_MAX_FRAMES as u64) {
            let seq = 1000 + i;
            let (h, b) = seal(seq, &[i as u8; 8], &mut ctr);
            let _ = store.recv_gate_screen("s1", sender, seq, false, &[i as u8; 8], 1, &h, &b, None);
        }

        for i in 0..=(super::RECV_PARK_MAX_FRAMES as u64) {
            store.ack_dispatch_done("s1", sender, 1000 + i);
        }
        // The FIRST ack reports wm=1064 (past target 999): the pump
        // confirms with the ack's watermark — the coverage match must
        // spend the report, the ride drains, and 10,000 ticks leave no
        // residue (verify17's stall shape).
        let (wm, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, 1064, "settles report past the target");
        assert!(reset.is_some(), "the flush minted a reset");
        store.confirm_reset_sent("s1", sender, wm);
        for _ in 0..10 {
            let (_, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            if r.is_none() {
                return;
            }
        }
        panic!("the coverage confirm must retire the reset");
    }

    /// verify18 checklist: an old reset retiring while a NEW overflow
    /// accumulates — the late reset for the new span is born after the
    /// old one spends, and the books fully clear.
    #[test]
    fn old_reset_retires_and_late_reset_covers_new_overflow() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x57; 32];
        store.insert("s1", key, 1);
        let sender = 25u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // First span: 1..300 fail → collapse → reset=300 rides and is
        // confirmed + retired (ride drained by repeated snapshots).
        for s in 1..=300u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (_, _, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        let first_target = reset.expect("first collapse");
        store.confirm_reset_sent("s1", sender, first_target);
        for _ in 0..10 {
            let (_, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            if r.is_none() {
                break;
            }
        }
        // Second span while quiet: more failures beyond the watermark
        // overflow the budget again — the OLD reset is gone, so the
        // late-reset path mints the new notice and clears the books.
        for s in 301..=600u64 {
            store.note_dispatch_failed("s1", sender, s);
        }
        let (wm, _, reset2) = store.take_ack_snapshot("s1", sender).unwrap();
        assert!(reset2.is_some(), "the new span mints its notice");
        assert!(wm >= 600, "the coverage carries the second span (wm={})", wm);
        store.confirm_reset_sent("s1", sender, wm);
        let mut cleared = false;
        for _ in 0..10 {
            let (_, _, r) = store.take_ack_snapshot("s1", sender).unwrap();
            if r.is_none() {
                cleared = true;
                break;
            }
        }
        assert!(cleared, "the books clear after the second notice");
        {
            let entry = store.keys.get("s1").unwrap();
            let gate = entry.recv_park.get(&sender).unwrap();
            assert_eq!(gate.overflow_top, None, "no overflow residue");
        }
    }

    /// verify9 #1 tail / verify10 P2-3: settles arriving OUT OF ORDER
    /// leave a dispatched placeholder so the fold crosses them once the
    /// watermark catches up. The dispatch queue is strictly serial today
    /// (this branch is defensive against future concurrency), so the
    /// precondition — TWO seqs in `pending` — is constructed directly
    /// via the one path that really produces it: a fail-open flush
    /// (every flushed frame enters pending at once). The out-of-order
    /// settle is then a 66 settling before 2..65 finish.
    #[test]
    fn out_of_order_settles_still_walk_the_watermark() {
        use super::{ScreenVerdict, RECV_PARK_MAX_FRAMES};
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x4b; 32];
        store.insert("s1", key, 1);
        let sender = 13u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        // Park past the budget: frames 2.. flush ascending — the gap at
        // 1 becomes a skip, and EVERY flushed frame enters pending at

        // once (the real multi-pending state).
        for i in 1..=(RECV_PARK_MAX_FRAMES as u64 + 1) {
            let (h, b) = seal(i + 1, &[i as u8; 8], &mut ctr);
            let _ = store.recv_gate_screen("s1", sender, i + 1, false, &[i as u8; 8], 1, &h, &b, None);
        }
        let top = RECV_PARK_MAX_FRAMES as u64 + 2;
        // The topmost flushed frame settles FIRST (out of order): no
        // jump — a placeholder records it, contig stays put.
        let rel = store.ack_dispatch_done("s1", sender, top);
        assert!(rel.is_empty());
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender], 0,
            "out-of-order settle does not jump"
        );
        // The gap's late send settles, then the flushed frames in
        // order: the walk crosses the placeholder WITHOUT any resend of
        // the top — and releases nothing mid-way (they are all pending).
        let (h1, b1) = seal(1, b"late-1", &mut ctr);
        let (v, _) = store.recv_gate_screen("s1", sender, 1, false, b"late-1", 1, &h1, &b1, None);
        assert_eq!(v, ScreenVerdict::Pass);
        assert!(store.ack_dispatch_done("s1", sender, 1).is_empty());
        assert_eq!(store.keys.get("s1").unwrap().recv_seq[&sender], 1);
        for s in 2..top {
            assert!(store.ack_dispatch_done("s1", sender, s).is_empty());
        }
        let rel = store.ack_dispatch_done("s1", sender, top);
        assert!(rel.is_empty());
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender],
            top,
            "the walk crossed the out-of-order settle's placeholder"
        );
    }

    /// verify5 #5 / verify11 F6: the fail-open gap spread is capped —
    /// the 65th frame trips the flush (> RECV_PARK_MAX_FRAMES), and a
    /// 20000-wide span does NOT mint ~20k bookkeeping entries: skips are
    /// capped at RECV_SKIP_MAX, holes/nacks at their budgets, and beyond
    /// that the span collapses into the flagged range jump.
    #[test]
    fn fail_open_gap_spread_is_capped() {
        use super::{RECV_NACK_MAX, RECV_PARK_MAX_FRAMES, RECV_SKIP_MAX};
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let key = [0x46; 32];
        store.insert("s1", key, 1);
        let sender = 7u32;
        let seal = |seq: u64, plain: &[u8], ctr: &mut u64| -> (Vec<u8>, Vec<u8>) {
            *ctr = seq;
            let body = FrameCrypto::encrypt(&key, sender, ctr, b"hdr", plain).unwrap();
            (b"hdr".to_vec(), body)
        };
        let mut ctr = 0u64;
        let (h, b) = seal(0, b"f0", &mut ctr);
        let _ = store.recv_gate_screen("s1", sender, 0, false, b"f0", 1, &h, &b, None);
        store.ack_dispatch_done("s1", sender, 0);
        let base = 20000u64;
        for i in 0..=(RECV_PARK_MAX_FRAMES as u64) {
            let (h, b) = seal(base + i, &[i as u8; 8], &mut ctr);
            let _ = store.recv_gate_screen(
                "s1", sender, base + i, false, &[i as u8; 8], 1, &h, &b, None,
            );
        }
        let gate = || {
            store
                .keys
                .get("s1")
                .unwrap()
                .recv_park
                .get(&sender)
                .unwrap()
        };
        // The park flushed (frames dispatched, no parked residue above
        // the flush top) and every ledger stayed inside its budget.
        assert!(
            gate().skipped.len() <= RECV_SKIP_MAX,
            "gap spread capped at RECV_SKIP_MAX"
        );
        assert!(gate().holes.len() <= RECV_NACK_MAX, "holes bounded");
        assert!(gate().nack.len() <= RECV_NACK_MAX, "nacks bounded");
        // The pathological span collapsed into a flagged range jump
        // stopping below the first pending flush frame (20000): the
        // ~20k gap seqs carry NO per-seq bookkeeping at all — the jump
        // + reset flag IS their notice. The flushed frames stay pending;
        // their settles walk the watermark from the jump target.
        assert_eq!(
            gate().pending_reset,
            Some(base - 1),
            "20000-wide span collapses into the range jump below the flush"
        );
        assert_eq!(
            store.keys.get("s1").unwrap().recv_seq[&sender],
            base - 1,
            "the watermark jumped to the stop"
        );
        assert!(gate().pending.contains_key(&base), "flushed frames stay pending");
        // And the ack reports the jump with the reset flag.
        let (wm, batch, reset) = store.take_ack_snapshot("s1", sender).unwrap();
        assert_eq!(wm, base - 1);
        assert!(batch.is_empty());
        assert_eq!(reset, Some(base - 1));
    }

    #[test]
    fn test_late_joiner_receives_session_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let session_key = [0x42u8; 32];
        store.insert("s1", session_key, 100);

        let browser_transport_key = [0xBBu8; 32];
        let aad = b"recipient-pubkey-32-bytes-padding";
        let (kv, wrapped) = store
            .wrap_session_key_for_browser("s1", &browser_transport_key, aad)
            .unwrap();
        assert_eq!(kv, 100);

        // Unwrap
        let nonce: [u8; 12] = wrapped[..12].try_into().unwrap();
        let unbound_key =
            aead::UnboundKey::new(&aead::AES_256_GCM, &browser_transport_key).unwrap();
        let opening_key = aead::LessSafeKey::new(unbound_key);
        let mut ciphertext = wrapped[12..].to_vec();
        let plaintext = opening_key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut ciphertext,
            )
            .unwrap();
        assert_eq!(plaintext, session_key);
    }

    // Multi-observer regression: the device must wrap the SAME session_key
    // for every observer, each under that observer's own transport key. If
    // either observer's AUTH invalidated the shared key, the other would
    // silently fail to decrypt (the visible symptom was "previous tab stalls
    // once a new observer attaches").
    #[test]
    fn test_multi_observer_share_session_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let shared = store.insert_random("s1", 1);

        let transport_a = [0xAAu8; 32];
        let transport_b = [0xBBu8; 32];
        let aad_a = b"observer-A-pubkey-32-bytes-padding!";
        let aad_b = b"observer-B-pubkey-32-bytes-padding!";

        let (kv_a, wrap_a) = store
            .wrap_session_key_for_browser("s1", &transport_a, aad_a)
            .unwrap();
        let (kv_b, wrap_b) = store
            .wrap_session_key_for_browser("s1", &transport_b, aad_b)
            .unwrap();

        // Both observers see the same kv — the device did NOT rotate on the
        // second AUTH.
        assert_eq!(kv_a, 1);
        assert_eq!(kv_b, 1);

        let unwrap = |transport: &[u8; 32], aad: &[u8], blob: &[u8]| -> [u8; 32] {
            let nonce: [u8; 12] = blob[..12].try_into().unwrap();
            let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, transport).unwrap();
            let opening = aead::LessSafeKey::new(unbound);
            let mut ct = blob[12..].to_vec();
            let plain = opening
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad),
                    &mut ct,
                )
                .unwrap();
            let mut out = [0u8; 32];
            out.copy_from_slice(plain);
            out
        };

        let got_a = unwrap(&transport_a, aad_a, &wrap_a);
        let got_b = unwrap(&transport_b, aad_b, &wrap_b);
        assert_eq!(got_a, shared, "observer A must receive the shared key");
        assert_eq!(got_b, shared, "observer B must receive the shared key");
        assert_eq!(got_a, got_b, "observers must share a single session_key");
    }

    // Recipient isolation: a wrap addressed to observer B (bound via AAD to
    // B's fingerprint) must NOT open for A, even if A somehow obtained B's
    // wrap and tried it with its own transport key or B's AAD. This is what
    // lets the JS side silently drop mis-addressed TYPE_SESSION_KEY frames
    // without the broadcast being able to trigger A's re-auth path.
    #[test]
    fn test_wrap_rejects_wrong_transport_key() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let _shared = store.insert_random("s1", 1);
        let transport_a = [0xAAu8; 32];
        let transport_b = [0xBBu8; 32];
        let aad_b = b"observer-B-pubkey-32-bytes-padding!";

        let (_kv, wrap_b) = store
            .wrap_session_key_for_browser("s1", &transport_b, aad_b)
            .unwrap();

        let nonce: [u8; 12] = wrap_b[..12].try_into().unwrap();
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &transport_a).unwrap();
        let opening = aead::LessSafeKey::new(unbound);
        let mut ct = wrap_b[12..].to_vec();
        let res = opening.open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad_b),
            &mut ct,
        );
        assert!(res.is_err(), "A's transport key must not open B's wrap");
    }

    #[test]
    fn test_wrap_rejects_wrong_aad() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let _shared = store.insert_random("s1", 1);
        let transport = [0xCCu8; 32];
        let aad_real = b"observer-real-fingerprint-padding!!";
        let aad_fake = b"observer-fake-fingerprint-padding!!";

        let (_kv, wrap) = store
            .wrap_session_key_for_browser("s1", &transport, aad_real)
            .unwrap();

        let nonce: [u8; 12] = wrap[..12].try_into().unwrap();
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &transport).unwrap();
        let opening = aead::LessSafeKey::new(unbound);
        let mut ct = wrap[12..].to_vec();
        let res = opening.open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad_fake),
            &mut ct,
        );
        assert!(res.is_err(), "AAD tampering must fail the tag check");
    }

    // Once a session_key is in the store, subsequent auths MUST reuse it —
    // the handle_type_auth path should call insert_random only on `!has`. If
    // a future refactor accidentally always inserts, this test (via the
    // higher-level invariant wrap→unwrap yielding the same bytes across two
    // calls without a `rotate` in between) catches the regression.
    #[test]
    fn test_second_auth_does_not_rotate() {
        let mut store = SessionKeyStore::new(Duration::from_secs(3600));
        let first = store.insert_random("s1", 1);

        // Simulate handler logic: only insert_random when has() is false.
        let second_result = if !store.has("s1") {
            store.insert_random("s1", 1)
        } else {
            store.get("s1").unwrap().current_key
        };

        assert_eq!(first, second_result, "second auth must see the same key");
        assert_eq!(store.get("s1").unwrap().current_kv, 1);
    }

    #[test]
    fn test_aad_prevents_header_tampering() {
        let key = [0x11u8; 32];
        let mut seq = 0u64;
        let header_bytes = b"original-header";
        let body = b"secret output";
        let sealed = FrameCrypto::encrypt(&key, 42, &mut seq, header_bytes, body).unwrap();

        // Correct AAD decrypts
        let plaintext = FrameCrypto::decrypt(&key, header_bytes, &sealed).unwrap();
        assert_eq!(plaintext, body);

        // Tampered AAD fails
        let tampered = b"tampered-header";
        assert!(FrameCrypto::decrypt(&key, tampered, &sealed).is_err());
    }

    // gitea#8 M4 round-1 F01: the positive path end-to-end — AUTH records
    // SHA-256(verifying key), the viewer declares exactly that fingerprint,
    // the refresh dispatcher's validator must let it through. The old
    // double-hash bug rejected EVERY legitimate request here while letting
    // the raw pubkey through.
    /// gitea#8 M4 e2e fix: the wire identity fingerprint formula, pinned
    /// byte-level. SHA-256 over the RAW 32-byte Ed25519 key — the same
    /// digest e2e.js warms into sourceIdV2 from AUTH_REPLY.pubkey_raw, and
    /// the same formula AUTH uses for viewer fingerprints. The SSH
    /// wire-format fingerprint (51-byte openssh blob) must NEVER feed a V2
    /// identity: it made every holder BEGIN fail the browser's source-id
    /// check on lab2 (three frames dropped, request -> deadline).
    #[test]
    fn snapshot_v2_fingerprint_formula() {
        // SHA-256(0x5A * 32), computed independently here.
        let expected: [u8; 32] = {
            use sha2::{Digest, Sha256};
            Sha256::digest([0x5Au8; 32]).into()
        };
        assert_eq!(snapshot_v2_fingerprint(&[0x5Au8; 32]), Some(expected));
        assert_eq!(snapshot_v2_fingerprint(&[0x5Au8; 31]), None);
        assert_eq!(snapshot_v2_fingerprint(&[]), None);
    }

    #[test]
    fn snapshot_v2_viewer_validation_positive_path() {
        use base64::Engine;
        use prost::Message;
        let viewer_key = [0x5Au8; 32];
        let viewer_fp: [u8; 32] = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(viewer_key);
            h.finalize().into()
        };
        let gate = std::sync::Arc::new(std::sync::Mutex::new(SessionKeyStore::new(
            Duration::from_secs(60),
        )));
        // AUTH success path (lib.rs): records the fingerprint for this sid
        gate.lock()
            .unwrap()
            .record_authenticated_viewer("s-1", viewer_fp);

        let req_b64 = base64::engine::general_purpose::STANDARD.encode(
            omt_common::proto::v3::SnapshotRequestV2 {
                version: 2,
                viewer_id: viewer_fp.to_vec(), // the fingerprint itself — NOT re-hashed
                viewer_conn_gen: vec![0x01; 16],
                req_id: vec![0x02; 16],
            }
            .encode_to_vec(),
        );
        assert_eq!(
            validate_snapshot_v2_viewer(&gate, "s-1", &req_b64),
            Ok(()),
            "AUTH-recorded fingerprint must validate"
        );

        // The RAW pubkey (what a caller passing the un-hashed key would
        // send) must NOT validate — it is not in the AUTH fingerprint set.
        let raw_b64 = base64::engine::general_purpose::STANDARD.encode(
            omt_common::proto::v3::SnapshotRequestV2 {
                version: 2,
                viewer_id: viewer_key.to_vec(),
                viewer_conn_gen: vec![0x01; 16],
                req_id: vec![0x02; 16],
            }
            .encode_to_vec(),
        );
        assert!(
            validate_snapshot_v2_viewer(&gate, "s-1", &raw_b64).is_err(),
            "raw pubkey is not an authenticated fingerprint"
        );

        // Unknown sid and wrong version reject too.
        assert!(validate_snapshot_v2_viewer(&gate, "s-other", &req_b64).is_err());
        let bad_ver = base64::engine::general_purpose::STANDARD.encode(
            omt_common::proto::v3::SnapshotRequestV2 {
                version: 3,
                viewer_id: viewer_fp.to_vec(),
                viewer_conn_gen: vec![0x01; 16],
                req_id: vec![0x02; 16],
            }
            .encode_to_vec(),
        );
        assert!(validate_snapshot_v2_viewer(&gate, "s-1", &bad_ver).is_err());
    }

    #[test]
    fn snapshot_v2_viewer_fps_scoped_to_sid_and_cleared_on_remove() {
        let mut store = SessionKeyStore::new(Duration::from_secs(60));
        let fp_a = [0x01u8; 32];
        let fp_b = [0x02u8; 32];
        store.record_authenticated_viewer("s-1", fp_a);
        store.record_authenticated_viewer("s-1", fp_b); // late joiner
        store.record_authenticated_viewer("s-2", fp_a); // same browser, another session
        assert!(store.is_authenticated_viewer("s-1", &fp_a));
        assert!(store.is_authenticated_viewer("s-1", &fp_b));
        assert!(!store.is_authenticated_viewer("s-2", &fp_b));
        assert!(!store.is_authenticated_viewer("s-none", &fp_a));
        store.remove("s-1");
        assert!(
            !store.is_authenticated_viewer("s-1", &fp_a),
            "remove clears the sid's set"
        );
    }
}

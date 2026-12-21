//! Per-user file-transfer relay policy: deny switches and bandwidth shaping
//! for relayed file-transfer data frames (browser→device upload chunks,
//! device→browser download chunks).
//!
//! Scope is relay-only by construction: while a P2P direct channel is
//! active those frames never traverse omts (the transport switch is
//! whole-connection, with no per-type filtering), so this policy can never
//! throttle or block the direct path.
//!
//! The global default lives in the `config` table
//! (`file_transfer_relay_bps`, bytes/sec; empty/0 = unlimited). Per-user
//! overrides live on the users row (`file_relay_policy` + `file_relay_bps`):
//! NULL/`global` follows the global default, `unlimited` lifts it, `custom`
//! uses the row's `file_relay_bps`, `deny` rejects relayed file transfers.
//!
//! Resolution results are TTL-cached: chunk frames arrive at line rate and
//! must not hit the DB per frame. The short TTL keeps admin edits effective
//! in seconds — the same order of magnitude as multi-node config
//! propagation — without a cache-invalidation protocol.
//!
//! Bandwidth shaping is a refilling token bucket per user (both directions
//! draw from the same bucket; frames are charged by wire length, which is
//! exactly the resource omts spends). Over-budget frames come back as
//! [`GateVerdict::Throttle`]: the caller forwards them from a spawned task
//! after the delay, never by sleeping on the WS read pump.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use omts_storage::Store;

pub const CONFIG_KEY_FILE_TRANSFER_RELAY_BPS: &str = "file_transfer_relay_bps";

pub const USER_POLICY_GLOBAL: &str = "global";
pub const USER_POLICY_UNLIMITED: &str = "unlimited";
pub const USER_POLICY_CUSTOM: &str = "custom";
pub const USER_POLICY_DENY: &str = "deny";

/// Upper bound accepted from the admin API — 1 TB/s is already far past any
/// NIC; anything larger is a typo (e.g. bytes/s entered as bits/s).
pub const MAX_POLICY_BPS: u64 = 1_000_000_000_000;

/// How long a resolved policy (global or per-user) is reused before the DB
/// is consulted again.
const POLICY_TTL: Duration = Duration::from_secs(2);
/// Session → owner resolution is immutable; the TTL only bounds memory.
const SID_TTL: Duration = Duration::from_secs(600);
/// Guard against unbounded session-cache growth on churny nodes.
const SID_CACHE_MAX: usize = 10_000;

/// Cap on bytes a single session may keep parked inside throttled-forward
/// tasks (gitea#24 S3), and a process-wide cap on the grand total. A low
/// `bps` policy must not translate into unbounded relay memory: at 1 B/s an
/// 8 KiB chunk parks for 2+ hours, and without a budget an attacker floods
/// tasks faster than they drain. A frame that would exceed the budget is
/// REFUSED (dropped with a policy reply to the browser) — never forwarded
/// immediately, which would bypass the shaping.
pub const QUEUED_BYTES_PER_SESSION_CAP: u64 = 8 * 1024 * 1024;
pub const QUEUED_BYTES_TOTAL_CAP: u64 = 256 * 1024 * 1024;

/// Same budget, counted in FRAMES: how many parked tasks one session may have,
/// and the process-wide total (issue #16 W2-06). The byte caps above cannot
/// bound this — every over-budget frame parks a tokio task with its own timer,
/// and a tiny frame costs almost no bytes, so a low `bps` policy used to allow
/// millions of parked tasks. omta uploads one chunk at a time (each chunk
/// waits for its ack; 64 KiB–512 KiB), so a legitimate session parks a
/// handful of frames at most.
pub const QUEUED_FRAMES_PER_SESSION_CAP: usize = 256;
pub const QUEUED_FRAMES_TOTAL_CAP: usize = 8192;

/// What one scope (a session, or the whole process) has parked in
/// throttled-forward tasks.
#[derive(Default, Clone, Copy)]
struct QueuedBudget {
    bytes: u64,
    frames: usize,
}

impl QueuedBudget {
    fn fits(self, bytes: u64, bytes_cap: u64, frames_cap: usize) -> bool {
        self.bytes.saturating_add(bytes) <= bytes_cap && self.frames < frames_cap
    }

    fn add(self, bytes: u64) -> Self {
        Self {
            bytes: self.bytes.saturating_add(bytes),
            frames: self.frames.saturating_add(1),
        }
    }

    fn sub(self, bytes: u64) -> Self {
        Self {
            bytes: self.bytes.saturating_sub(bytes),
            frames: self.frames.saturating_sub(1),
        }
    }
}

#[derive(Default)]
struct QueuedFrames {
    by_session: HashMap<String, QueuedBudget>,
    total: QueuedBudget,
}

/// Owns the budget of one frame until it is forwarded or dropped.
pub(crate) struct QueuedFrame {
    queued: Arc<Mutex<QueuedFrames>>,
    sid: String,
    bytes: u64,
}

impl Drop for QueuedFrame {
    fn drop(&mut self) {
        let mut queued = self.queued.lock().unwrap();
        let Some(entry) = queued.by_session.get_mut(&self.sid) else {
            return;
        };
        *entry = entry.sub(self.bytes);
        if entry.frames == 0 {
            queued.by_session.remove(&self.sid);
        }
        queued.total = queued.total.sub(self.bytes);
    }
}

/// Verdict for one relayed file-transfer frame.
#[derive(Debug, Clone, PartialEq)]
pub enum GateVerdict {
    /// Forward now.
    Allowed,
    /// Policy denies this user's relayed file transfer — drop the frame
    /// (browser→device answers with a synthesized error resp).
    Denied,
    /// Over the token bucket: forward after this delay.
    Throttle(Duration),
}

/// Per-user override resolved from the users row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UserPolicy {
    Global,
    Unlimited,
    Custom(u64),
    Deny,
}

impl UserPolicy {
    /// Map a users-row (`file_relay_policy`, `file_relay_bps`) to a policy.
    /// Unknown stored strings degrade to Global (reads see exactly what
    /// evaluation sees — same contract as the P2P relay allowlist).
    pub fn from_row(policy: Option<&str>, bps: Option<u64>) -> Self {
        match policy {
            None | Some(USER_POLICY_GLOBAL) => UserPolicy::Global,
            Some(USER_POLICY_UNLIMITED) => UserPolicy::Unlimited,
            Some(USER_POLICY_DENY) => UserPolicy::Deny,
            Some(USER_POLICY_CUSTOM) => UserPolicy::Custom(bps.unwrap_or(0)),
            Some(_) => UserPolicy::Global,
        }
    }
}

pub struct FileRelayGate {
    /// Cheap `Store` clone (shares the pool), captured on first use so a
    /// throttled forward can be completed from a spawned task.
    store: OnceLock<Store>,
    resolved: Mutex<ResolvedCache>,
    buckets: Mutex<HashMap<String, Bucket>>,
    /// Bytes and frames currently parked in throttled-forward tasks, per
    /// session, and the process-wide total (gitea#24 S3, issue #16 W2-06).
    /// Counters only — the parked frame bytes live in the spawned tasks; these
    /// maps bound how much of that can exist at once. Entries release (and
    /// empty sessions drop out of the map) as each parked frame is finally
    /// forwarded.
    queued: Arc<Mutex<QueuedFrames>>,
}

#[derive(Default)]
struct ResolvedCache {
    global: Option<(u64, Instant)>,
    users: HashMap<String, (UserPolicy, Instant)>,
    sids: HashMap<String, (String, Instant)>,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    /// Consume `cost` bytes from a bucket refilling at `bps` bytes/s
    /// (capacity = one second's worth). Returns the delay before the frame
    /// may be forwarded; the deficit carries as debt so a burst pays for
    /// itself in order. gitea#24 S4: the deficit is kept IN the bucket
    /// (negative `tokens`) instead of being clipped to zero — clipping let
    /// every queued frame borrow the same future quota, so N back-to-back
    /// over-budget chunks all waited only for their own size
    /// (`[0,1s,1s,1s,…]` instead of the correct `[0,1s,2s,3s,…]`) and a
    /// steady oversized stream outran any configured rate.
    fn reserve(&mut self, now: Instant, cost: u64, bps: u64) -> Duration {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        let refilled = (self.tokens + elapsed * bps as f64).min(bps as f64);
        let after = refilled - cost as f64;
        self.tokens = after;
        if after >= 0.0 {
            Duration::ZERO
        } else {
            // Clamp (codex review): the debt is bounded in practice, but a
            // pathological f64 must not panic in from_secs_f64 — cap the
            // quoted delay at 250 years, far past any meaningful session.
            const MAX_QUOTED_DELAY_SECS: f64 = 250.0 * 365.25 * 86_400.0;
            Duration::from_secs_f64((-after / bps as f64).min(MAX_QUOTED_DELAY_SECS))
        }
    }
}

impl FileRelayGate {
    pub fn new() -> Self {
        Self {
            store: OnceLock::new(),
            resolved: Mutex::new(ResolvedCache::default()),
            buckets: Mutex::new(HashMap::new()),
            queued: Arc::default(),
        }
    }

    /// Reserve process and session capacity before checking policy or
    /// spawning a delayed forward. The reservation also covers cancellation.
    pub(crate) fn try_reserve_queued(&self, sid: &str, bytes: u64) -> Option<QueuedFrame> {
        let mut queued = self.queued.lock().unwrap();
        let current = queued.by_session.get(sid).copied().unwrap_or_default();
        if !queued.total.fits(bytes, QUEUED_BYTES_TOTAL_CAP, QUEUED_FRAMES_TOTAL_CAP)
            || !current.fits(bytes, QUEUED_BYTES_PER_SESSION_CAP, QUEUED_FRAMES_PER_SESSION_CAP)
        {
            return None;
        }
        queued.by_session.insert(sid.to_string(), current.add(bytes));
        queued.total = queued.total.add(bytes);
        Some(QueuedFrame { queued: Arc::clone(&self.queued), sid: sid.to_string(), bytes })
    }

    /// Store clone for spawned throttled forwards; `None` before the first
    /// check().
    pub fn store_clone(&self) -> Option<Store> {
        self.store.get().cloned()
    }

    /// Decide what to do with one relayed file-transfer data frame owned by
    /// `session_id`. Unknown sessions / transient DB errors fail OPEN: this
    /// is a bandwidth policy, not a security boundary.
    pub async fn check(&self, store: &Store, session_id: &str, frame_len: u64) -> GateVerdict {
        let _ = self.store.set(store.clone());
        let Some(user_id) = self.owner_of(store, session_id).await else {
            return GateVerdict::Allowed;
        };
        let bps = match self.policy_of(store, &user_id).await {
            UserPolicy::Deny => return GateVerdict::Denied,
            UserPolicy::Unlimited => return GateVerdict::Allowed,
            UserPolicy::Custom(0) | UserPolicy::Global => {
                let bps = self.global_bps(store).await;
                if bps == 0 {
                    return GateVerdict::Allowed;
                }
                bps
            }
            UserPolicy::Custom(bps) => bps,
        };
        let verdict = {
            let mut buckets = self.buckets.lock().expect("file relay buckets");
            buckets
                .entry(user_id)
                .or_insert(Bucket {
                    tokens: bps as f64,
                    last: Instant::now(),
                })
                .reserve(Instant::now(), frame_len, bps)
        };
        if verdict.is_zero() {
            GateVerdict::Allowed
        } else {
            GateVerdict::Throttle(verdict)
        }
    }

    async fn owner_of(&self, store: &Store, session_id: &str) -> Option<String> {
        let now = Instant::now();
        if let Ok(cache) = self.resolved.lock() {
            if let Some((user, at)) = cache.sids.get(session_id) {
                if now.duration_since(*at) < SID_TTL {
                    return Some(user.clone());
                }
            }
        }
        let user_id = match store.get_terminal_session_unscoped(session_id).await {
            Ok(ts) => ts.user_id,
            Err(_) => return None,
        };
        if let Ok(mut cache) = self.resolved.lock() {
            if cache.sids.len() >= SID_CACHE_MAX {
                cache
                    .sids
                    .retain(|_, (_, at)| now.duration_since(*at) < SID_TTL);
            }
            cache
                .sids
                .insert(session_id.to_string(), (user_id.clone(), now));
        }
        Some(user_id)
    }

    async fn policy_of(&self, store: &Store, user_id: &str) -> UserPolicy {
        let now = Instant::now();
        if let Ok(cache) = self.resolved.lock() {
            if let Some((policy, at)) = cache.users.get(user_id) {
                if now.duration_since(*at) < POLICY_TTL {
                    return *policy;
                }
            }
        }
        let policy = match store.get_user_by_id(user_id).await {
            Ok(user) => {
                UserPolicy::from_row(user.file_relay_policy.as_deref(), user.file_relay_bps)
            }
            Err(_) => UserPolicy::Global,
        };
        if let Ok(mut cache) = self.resolved.lock() {
            cache.users.insert(user_id.to_string(), (policy, now));
        }
        policy
    }

    async fn global_bps(&self, store: &Store) -> u64 {
        let now = Instant::now();
        if let Ok(cache) = self.resolved.lock() {
            if let Some((bps, at)) = cache.global {
                if now.duration_since(at) < POLICY_TTL {
                    return bps;
                }
            }
        }
        let bps = store
            .get_config(CONFIG_KEY_FILE_TRANSFER_RELAY_BPS)
            .await
            .ok()
            .and_then(|raw| raw.parse::<u64>().ok())
            .unwrap_or(0);
        if let Ok(mut cache) = self.resolved.lock() {
            cache.global = Some((bps, now));
        }
        bps
    }
}

impl Default for FileRelayGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket_at(bps: u64) -> (Instant, Bucket) {
        let t0 = Instant::now();
        (
            t0,
            Bucket {
                tokens: bps as f64,
                last: t0,
            },
        )
    }

    #[test]
    fn reserve_within_budget_is_immediate() {
        let (t0, mut b) = bucket_at(1024);
        assert_eq!(b.reserve(t0, 512, 1024), Duration::ZERO);
    }

    #[test]
    fn reserve_refills_over_time() {
        let (t0, mut b) = bucket_at(1000);
        assert_eq!(b.reserve(t0, 1000, 1000), Duration::ZERO);
        // 0.5s later the bucket refilled to 500 → a 400-byte frame fits.
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(b.reserve(t1, 400, 1000), Duration::ZERO);
        // Immediately taking 700 more goes 600 into debt → 0.6s delay.
        let t2 = t1;
        assert_eq!(b.reserve(t2, 700, 1000), Duration::from_millis(600));
    }

    #[test]
    fn reserve_capacity_is_one_second_worth() {
        let (t0, mut b) = bucket_at(100);
        // After a long idle the bucket holds at most 1s worth: a 250-byte
        // frame over a 100 B/s limit waits (250-100)/100 = 1.5s.
        let t1 = t0 + Duration::from_secs(60);
        assert_eq!(b.reserve(t1, 250, 100), Duration::from_millis(1500));
    }

    /// gitea#24 S4: a burst of back-to-back over-budget chunks must pay in
    /// order ([0s,1s,2s,3s,…]) — the deficit stays in the bucket instead of
    /// being clipped, which used to let every frame borrow the same quota.
    #[test]
    fn burst_waits_grow_linearly_deficit_carries() {
        let (t0, mut b) = bucket_at(1024);
        // 5 × 1024B back-to-back against a 1024 B/s bucket.
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::ZERO);
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::from_secs(1));
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::from_secs(2));
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::from_secs(3));
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::from_secs(4));
    }

    /// gitea#24 S4: waiting out a quoted delay actually pays the debt —
    /// refill first covers the outstanding deficit, water only rises once
    /// the debt is gone.
    #[test]
    fn debt_is_paid_by_real_elapsed_time() {
        let (t0, mut b) = bucket_at(1024);
        assert_eq!(b.reserve(t0, 1024, 1024), Duration::ZERO);
        // A 2048B frame runs 2s into debt.
        assert_eq!(b.reserve(t0, 2048, 1024), Duration::from_secs(2));
        // At t0+2s the quoted delay has fully elapsed with no further
        // traffic: the bucket is back to exactly zero, so the next frame
        // waits only its own 1s of quota (clipping would have found the
        // bucket "empty but positive" here too — the difference shows in
        // the burst test above, where real debts accumulate in order).
        let t2 = t0 + Duration::from_secs(2);
        assert_eq!(b.reserve(t2, 1024, 1024), Duration::from_secs(1));
        // And a frame that arrives while still in debt waits out BOTH the
        // remaining debt and its own size — every reserve also consumes.
        assert_eq!(b.reserve(t2, 1024, 1024), Duration::from_secs(2));
    }

    /// gitea#24 S3: queued-byte budget — per-session cap, release, and the
    /// process-wide total.
    #[test]
    fn queued_bytes_budget_reserves_and_releases() {
        let gate = FileRelayGate::new();
        let big = QUEUED_BYTES_PER_SESSION_CAP;
        let reservation = gate.try_reserve_queued("s1", big).unwrap();
        assert!(gate.try_reserve_queued("s1", 1).is_none());
        drop(reservation);
        assert!(gate.try_reserve_queued("s1", 1).is_some());

        let reservations: Vec<_> = (0..QUEUED_BYTES_TOTAL_CAP / big)
            .map(|i| gate.try_reserve_queued(&format!("s{i}"), big).unwrap())
            .collect();
        assert!(gate.try_reserve_queued("overflow", 1).is_none());
        drop(reservations);
        assert!(gate.try_reserve_queued("overflow", 1).is_some());
    }

    #[test]
    fn queued_frame_count_is_capped_per_session_and_process_wide() {
        assert_eq!(QUEUED_FRAMES_PER_SESSION_CAP, 256);
        assert_eq!(QUEUED_FRAMES_TOTAL_CAP, 8192);

        let gate = FileRelayGate::new();
        let per_session = QUEUED_FRAMES_PER_SESSION_CAP;
        let mut reservations: Vec<_> = (0..per_session)
            .map(|_| gate.try_reserve_queued("s1", 0).unwrap())
            .collect();
        assert!(gate.try_reserve_queued("s1", 0).is_none());
        drop(reservations.pop());
        reservations.push(gate.try_reserve_queued("s1", 0).unwrap());
        assert!(gate.try_reserve_queued("s1", 0).is_none());
        drop(reservations);

        let reservations: Vec<_> = (0..QUEUED_FRAMES_TOTAL_CAP)
            .map(|i| gate.try_reserve_queued(&format!("s{}", i / per_session), 1).unwrap())
            .collect();
        assert!(gate.try_reserve_queued("overflow", 1).is_none());
        drop(reservations);
        assert!(gate.try_reserve_queued("overflow", 1).is_some());
    }

    #[tokio::test]
    async fn cancelling_delayed_forward_releases_queued_capacity() {
        let gate = FileRelayGate::new();
        let bytes = QUEUED_BYTES_PER_SESSION_CAP;
        let reservation = gate.try_reserve_queued("s1", bytes).unwrap();
        let task = tokio::spawn(async move {
            let _reservation = reservation;
            std::future::pending::<()>().await;
        });
        assert!(gate.try_reserve_queued("s1", 1).is_none());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(gate.try_reserve_queued("s1", bytes).is_some());
    }

    #[test]
    fn user_policy_row_mapping() {
        assert_eq!(UserPolicy::from_row(None, None), UserPolicy::Global);
        assert_eq!(
            UserPolicy::from_row(Some("global"), None),
            UserPolicy::Global
        );
        assert_eq!(
            UserPolicy::from_row(Some("unlimited"), None),
            UserPolicy::Unlimited
        );
        assert_eq!(UserPolicy::from_row(Some("deny"), None), UserPolicy::Deny);
        assert_eq!(
            UserPolicy::from_row(Some("custom"), Some(2048)),
            UserPolicy::Custom(2048)
        );
        // Degenerate inputs degrade, never deny.
        assert_eq!(
            UserPolicy::from_row(Some("bogus"), None),
            UserPolicy::Global
        );
        assert_eq!(
            UserPolicy::from_row(Some("custom"), None),
            UserPolicy::Custom(0)
        );
    }
}

//! Per-token cache of "signature valid, but the DB says this session is
//! gone" JWT authentication outcomes (issue #16 W1-04).
//!
//! The per-IP auth-fail bucket used to be consulted before the token was
//! even looked at, so anyone on the same exit IP could lock a logged-in
//! user's REST calls into 429 with requests that carried no credential at
//! all. Now garbage (missing / forged token) is metered per IP, while a
//! signature-valid-but-revoked token is answered from this cache: no IP-level
//! lockout, and no DB user lookup per request either — which is the cost the
//! old short-circuit (#239 R9) existed to bound.
//!
//! Only definitive rejections are cached. A failed DB lookup says nothing
//! about the token and is never inserted, so a database blip cannot lock a
//! valid session out for the TTL.
//!
//! Bounded in both directions (issue #16 codex r3):
//!
//! - **One check at a time per token.** The first request runs the DB check;
//!   requests arriving while it is in flight wait for its verdict instead of
//!   starting their own ([`AuthRejectCache::resolve`]).
//! - **One check per TTL per token, even when the cache is full.** A full
//!   cache evicts its OLDEST entry in O(1) instead of refusing the insert,
//!   so a token is re-checked only after its TTL ran out or `CAPACITY` other
//!   tokens were admitted since.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::watch;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AuthUser {
    pub user_id: String,
    pub username: String,
    pub role: String,
    pub auth_version: u64,
}

/// How long a revoked token is answered without re-checking the DB. A user
/// disabled and re-enabled inside this window keeps seeing 401 for its
/// remainder at most.
pub(crate) const REJECT_TTL: Duration = Duration::from_secs(60);
/// Entry cap: a flood of distinct revoked tokens cannot grow the map.
pub(crate) const CAPACITY: usize = 4096;

/// Why a signature-valid token was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenReject {
    /// Definitive: the DB says the session is gone. Cached for the TTL.
    Revoked,
    /// The DB could not answer. Never cached.
    LookupFailed,
}

/// Result of the authoritative check behind a signature-valid token.
pub type TokenVerdict = Result<AuthUser, TokenReject>;

pub struct AuthRejectCache {
    inner: Mutex<Inner>,
}

struct Inner {
    /// Cached definitive rejections, by fingerprint.
    entries: HashMap<[u8; 32], Entry>,
    /// Admission tickets in order, oldest first — the eviction queue. A
    /// ticket whose fingerprint was re-admitted later is stale: its entry
    /// carries a newer `seq`, and popping it drops nothing.
    order: VecDeque<([u8; 32], u64)>,
    next_seq: u64,
    /// Authoritative checks in flight, by fingerprint.
    inflight: HashMap<[u8; 32], watch::Receiver<Option<TokenVerdict>>>,
}

struct Entry {
    admitted_at: Instant,
    /// Identifies the admission ticket in `order` that owns this entry.
    seq: u64,
}

impl Entry {
    /// Still within its TTL?
    fn is_fresh(&self) -> bool {
        self.admitted_at.elapsed() < REJECT_TTL
    }
}

enum Joined<'a> {
    /// Answered from the cache — nothing to check.
    Rejected,
    Leading(Leader<'a>),
    Waiting(watch::Receiver<Option<TokenVerdict>>),
}

/// The caller that runs the check. It owns the sending end of the verdict
/// channel, so dropping it (the request was cancelled mid-check) closes the
/// channel and wakes every waiter.
struct Leader<'a> {
    cache: &'a AuthRejectCache,
    fingerprint: [u8; 32],
    verdict: watch::Sender<Option<TokenVerdict>>,
}

impl Leader<'_> {
    /// Publish `verdict` to the waiters and cache it when it is a
    /// definitive rejection.
    fn finish(self, verdict: &TokenVerdict) {
        // Cache first, then release the flight: a request arriving right
        // after the release finds the rejection without a new check.
        if matches!(verdict, Err(TokenReject::Revoked)) {
            self.cache.insert(self.fingerprint);
        }
        // The waiters may all have been cancelled; nothing depends on the send.
        let _ = self.verdict.send(Some(verdict.clone()));
    }
}

impl Drop for Leader<'_> {
    /// Only a leader ever removes its own flight, so the entry under
    /// `fingerprint` is necessarily this one's.
    fn drop(&mut self) {
        self.cache.lock().inflight.remove(&self.fingerprint);
    }
}

impl AuthRejectCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                next_seq: 0,
                inflight: HashMap::new(),
            }),
        }
    }

    /// SHA-256 of a token — the cache never stores the credential itself.
    pub(crate) fn fingerprint(token: &str) -> [u8; 32] {
        let digest = Sha256::digest(token.as_bytes());
        let mut fp = [0u8; 32];
        fp.copy_from_slice(&digest);
        fp
    }

    /// Cached definitive rejection for this token?
    #[cfg(test)]
    pub(crate) fn is_rejected(&self, fingerprint: &[u8; 32]) -> bool {
        self.lock()
            .entries
            .get(fingerprint)
            .is_some_and(Entry::is_fresh)
    }

    /// Remember a definitive rejection. Always succeeds, in O(1): when the
    /// cache is full the oldest entry makes room. A just-admitted entry is
    /// the newest, so it survives the next `CAPACITY` admissions.
    pub(crate) fn insert(&self, fingerprint: [u8; 32]) {
        let mut inner = self.lock();
        let seq = inner.next_seq;
        inner.next_seq += 1;
        // Re-admitting a fingerprint (its entry expired, the token was
        // re-checked) leaves its earlier ticket in `order` as stale.
        inner.entries.insert(
            fingerprint,
            Entry {
                admitted_at: Instant::now(),
                seq,
            },
        );
        inner.order.push_back((fingerprint, seq));
        while inner.order.len() > CAPACITY {
            let Some((oldest, ticket)) = inner.order.pop_front() else {
                break;
            };
            if inner.entries.get(&oldest).is_some_and(|e| e.seq == ticket) {
                inner.entries.remove(&oldest);
            }
        }
    }

    /// Resolve a signature-valid token against the DB — at most ONE check
    /// per fingerprint at a time, and at most one per TTL. The first caller
    /// leads the check; callers that arrive while it is in flight wait for
    /// its verdict, whatever it is. A revoked token is then answered from
    /// the cache for the rest of the TTL. `lookup` is only created by a
    /// caller that actually leads.
    pub(crate) async fn resolve<F, Fut>(&self, fingerprint: [u8; 32], lookup: F) -> TokenVerdict
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = TokenVerdict>,
    {
        loop {
            match self.join_or_lead(fingerprint) {
                Joined::Rejected => return Err(TokenReject::Revoked),
                Joined::Leading(leader) => {
                    let verdict = lookup().await;
                    leader.finish(&verdict);
                    return verdict;
                }
                Joined::Waiting(mut flight) => {
                    if let Some(verdict) = wait_for_verdict(&mut flight).await {
                        return verdict;
                    }
                    // The leader was cancelled before deciding and its flight
                    // is gone. Go around — lead ourselves, or join whoever
                    // already took over — rather than letting every stranded
                    // waiter hit the DB at once.
                }
            }
        }
    }

    /// Under one lock: the cached answer, the check to join, or the right to
    /// lead it. A leader caches a rejection BEFORE it releases its flight,
    /// so a request arriving at any moment finds exactly one of the three —
    /// it can never start a second check for a token that was just checked.
    fn join_or_lead(&self, fingerprint: [u8; 32]) -> Joined<'_> {
        let mut inner = self.lock();
        if inner
            .entries
            .get(&fingerprint)
            .is_some_and(Entry::is_fresh)
        {
            return Joined::Rejected;
        }
        if let Some(flight) = inner.inflight.get(&fingerprint) {
            return Joined::Waiting(flight.clone());
        }
        let (verdict, flight) = watch::channel(None);
        inner.inflight.insert(fingerprint, flight);
        Joined::Leading(Leader {
            cache: self,
            fingerprint,
            verdict,
        })
    }

    /// Drop expired entries (called from the periodic limiter sweep). They
    /// were already answered as "not cached"; this only frees memory.
    pub(crate) fn cleanup(&self) {
        self.lock()
            .entries
            .retain(|_, e| e.admitted_at.elapsed() < REJECT_TTL);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().entries.len()
    }

    #[cfg(test)]
    pub(crate) fn inflight_len(&self) -> usize {
        self.lock().inflight.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panicking holder must not wedge authentication: the state holds
        // nothing but timestamps and verdicts, so a poisoned lock is safe to
        // reuse.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The leader's verdict, or `None` when the channel closed without one (the
/// leader was dropped before deciding).
async fn wait_for_verdict(
    flight: &mut watch::Receiver<Option<TokenVerdict>>,
) -> Option<TokenVerdict> {
    loop {
        if let Some(verdict) = flight.borrow().clone() {
            return Some(verdict);
        }
        if flight.changed().await.is_err() {
            // The leader is gone. A verdict published just before it was
            // dropped still counts.
            return flight.borrow().clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn is_revoked(verdict: &TokenVerdict) -> bool {
        matches!(verdict, Err(TokenReject::Revoked))
    }

    fn a_user() -> AuthUser {
        AuthUser {
            user_id: "u".into(),
            username: "u".into(),
            role: "user".into(),
            auth_version: 0,
        }
    }

    /// A lookup that counts its runs in `calls`, yields a few times before
    /// deciding — so that requests polled after it have already passed the
    /// cache check while this one is still pending — then returns `verdict`.
    fn counting<'a>(
        calls: &'a Arc<AtomicU64>,
        verdict: TokenVerdict,
    ) -> impl FnOnce() -> std::pin::Pin<Box<dyn Future<Output = TokenVerdict> + 'a>> + 'a {
        move || {
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                verdict
            })
        }
    }

    /// Poll a future once without awaiting it.
    fn poll_once<F: Future + Unpin>(fut: &mut F) -> std::task::Poll<F::Output> {
        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        Future::poll(std::pin::Pin::new(fut), &mut cx)
    }

    #[test]
    fn fingerprint_is_32_bytes_and_secret_free() {
        let fp = AuthRejectCache::fingerprint("a.jwt.token");
        assert_eq!(fp.len(), 32);
        assert_ne!(fp, AuthRejectCache::fingerprint("a.jwt.tokes"));
    }

    #[test]
    fn only_inserted_tokens_are_rejected_and_cleanup_drops_nothing_fresh() {
        let cache = AuthRejectCache::new();
        let fp = AuthRejectCache::fingerprint("revoked");
        assert!(!cache.is_rejected(&fp), "a miss for an unknown token");
        cache.insert(fp);
        assert!(cache.is_rejected(&fp));
        cache.cleanup();
        assert_eq!(cache.len(), 1, "fresh entries survive the sweep");
        assert!(!cache.is_rejected(&AuthRejectCache::fingerprint("other")));
    }

    /// codex r3: 32 requests carrying the same not-yet-cached revoked token
    /// are in flight together — one authoritative check, the rest share its
    /// verdict, and the next request is answered from the cache. The old
    /// check / lookup / insert sequence let all 32 miss at once.
    #[tokio::test]
    async fn concurrent_first_requests_share_one_authoritative_check() {
        let cache = AuthRejectCache::new();
        let calls = Arc::new(AtomicU64::new(0));
        let target = AuthRejectCache::fingerprint("revoked-once");
        let requests = (0..32).map(|_| {
            cache.resolve(target, counting(&calls, Err(TokenReject::Revoked)))
        });
        let verdicts: Vec<TokenVerdict> = futures_util::future::join_all(requests).await;
        assert!(verdicts.iter().all(is_revoked));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one check for the whole wave");
        assert!(cache.is_rejected(&target), "the rejection is cached");
        assert_eq!(cache.inflight_len(), 0, "nothing is left in flight");

        let verdict = cache
            .resolve(target, counting(&calls, Err(TokenReject::Revoked)))
            .await;
        assert!(is_revoked(&verdict));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the next request is cached");
    }

    /// The same on a real multi-threaded runtime: requests race for the
    /// cache from four worker threads and still share one check. Checking
    /// the cache and joining the flight are one lock step, so a request can
    /// never slip in between "the leader cached the rejection" and "the
    /// leader released its flight" to start a second check.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_requests_across_threads_still_share_one_check() {
        let cache = Arc::new(AuthRejectCache::new());
        let calls = Arc::new(AtomicU64::new(0));
        let target = AuthRejectCache::fingerprint("revoked-threaded");
        let mut tasks = Vec::new();
        for _ in 0..200 {
            let (cache, calls) = (cache.clone(), calls.clone());
            tasks.push(tokio::spawn(async move {
                cache
                    .resolve(target, move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(3)).await;
                        Err(TokenReject::Revoked)
                    })
                    .await
            }));
        }
        for task in tasks {
            assert!(is_revoked(&task.await.unwrap()));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one check across threads");
        assert_eq!(cache.inflight_len(), 0, "nothing is left in flight");
    }

    /// A valid token is checked, never remembered — but concurrent requests
    /// with it still share the one check.
    #[tokio::test]
    async fn concurrent_requests_with_a_valid_token_share_the_check_and_cache_nothing() {
        let cache = AuthRejectCache::new();
        let calls = Arc::new(AtomicU64::new(0));
        let target = AuthRejectCache::fingerprint("still-valid");
        let requests = (0..8).map(|_| cache.resolve(target, counting(&calls, Ok(a_user()))));
        let verdicts: Vec<TokenVerdict> = futures_util::future::join_all(requests).await;
        assert!(verdicts.iter().all(|v| matches!(v, Ok(u) if u.user_id == "u")));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one check for the wave");

        // One request after another is still checked one by one.
        let verdict = cache
            .resolve(target, || {
                calls.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Ok(a_user()))
            })
            .await;
        assert_eq!(verdict.unwrap().user_id, "u");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a valid token is checked per request");
        assert!(!cache.is_rejected(&target));
        assert_eq!(cache.len(), 0, "a valid token is never remembered");
    }

    /// A failed lookup says nothing about the token: the waiters of that
    /// round share the 401, nothing is remembered, and the next request asks
    /// the DB again.
    #[tokio::test]
    async fn a_failed_lookup_is_never_remembered_not_even_for_its_waiters() {
        let cache = AuthRejectCache::new();
        let calls = Arc::new(AtomicU64::new(0));
        let target = AuthRejectCache::fingerprint("db-blips");
        let requests =
            (0..8).map(|_| cache.resolve(target, counting(&calls, Err(TokenReject::LookupFailed))));
        let verdicts: Vec<TokenVerdict> = futures_util::future::join_all(requests).await;
        assert!(verdicts
            .iter()
            .all(|v| matches!(v, Err(TokenReject::LookupFailed))));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the waiters share this round's answer");
        assert!(!cache.is_rejected(&target));
        assert_eq!(cache.len(), 0, "a failed lookup is not cached");

        let verdict = cache
            .resolve(target, counting(&calls, Err(TokenReject::Revoked)))
            .await;
        assert!(is_revoked(&verdict));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the next request re-checks the DB");
    }

    /// codex r3: a full cache used to refuse new entries, so one uncached
    /// revoked token reached the DB on every request. Now the oldest entry
    /// makes room: 50 replays after saturation cost one check.
    #[tokio::test]
    async fn a_full_cache_evicts_the_oldest_entry_instead_of_reaching_the_db_every_time() {
        let cache = AuthRejectCache::new();
        let full: Vec<[u8; 32]> = (0..CAPACITY)
            .map(|i| AuthRejectCache::fingerprint(&format!("revoked-{i}")))
            .collect();
        for fp in &full {
            cache.insert(*fp);
        }
        assert_eq!(cache.len(), CAPACITY);

        let calls = Arc::new(AtomicU64::new(0));
        let target = AuthRejectCache::fingerprint("one-too-many");
        for _ in 0..50 {
            let verdict = cache
                .resolve(target, counting(&calls, Err(TokenReject::Revoked)))
                .await;
            assert!(is_revoked(&verdict));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one check although the cache was full");
        assert!(cache.is_rejected(&target), "the newcomer is kept");
        assert!(!cache.is_rejected(&full[0]), "the oldest entry made room");
        assert!(cache.is_rejected(&full[1]), "and only that one");
        assert!(cache.is_rejected(&full[CAPACITY - 1]));
        assert_eq!(cache.len(), CAPACITY, "never grows past the capacity");
    }

    /// codex r3: with the cache full, the DB work behind revoked replays is
    /// bounded by the number of distinct tokens, not by the number of
    /// requests. 32 tokens replayed 5 times, in a different order each
    /// round, cost 32 checks — the full cache used to refuse all of them
    /// (160 checks).
    #[tokio::test]
    async fn replays_under_a_full_cache_cost_one_check_per_distinct_token() {
        const DISTINCT: usize = 32;
        const ROUNDS: usize = 5;
        let cache = AuthRejectCache::new();
        // Saturate the cache first: every token under test has to make room.
        for i in 0..CAPACITY {
            cache.insert(AuthRejectCache::fingerprint(&format!("filler-{i}")));
        }
        let tokens: Vec<[u8; 32]> = (0..DISTINCT)
            .map(|i| AuthRejectCache::fingerprint(&format!("old-{i}")))
            .collect();
        let calls = Arc::new(AtomicU64::new(0));
        for round in 0..ROUNDS {
            // 7 is coprime to 32: each round visits the tokens in an order
            // no request can predict from the previous one.
            for i in 0..DISTINCT {
                let token = tokens[(i + round * 7) % DISTINCT];
                let verdict = cache
                    .resolve(token, counting(&calls, Err(TokenReject::Revoked)))
                    .await;
                assert!(is_revoked(&verdict));
            }
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            DISTINCT as u64,
            "{ROUNDS} rounds of {DISTINCT} replays cost one check per token"
        );
        assert_eq!(cache.len(), CAPACITY);
    }

    /// A token re-admitted after its first entry expired gets a second
    /// ticket; the first is stale. Popping the stale one must not drop the
    /// fresh entry.
    #[test]
    fn a_stale_admission_ticket_does_not_evict_the_readmitted_entry() {
        let cache = AuthRejectCache::new();
        let readmitted = AuthRejectCache::fingerprint("twice");
        cache.insert(readmitted);
        cache.insert(readmitted);
        for i in 0..CAPACITY - 1 {
            cache.insert(AuthRejectCache::fingerprint(&format!("filler-{i}")));
        }
        // `CAPACITY` live entries + one stale ticket: the stale one went.
        assert_eq!(cache.len(), CAPACITY);
        assert!(cache.is_rejected(&readmitted), "the fresh entry outlives its stale ticket");
        assert!(cache.is_rejected(&AuthRejectCache::fingerprint("filler-0")));

        // The next admission evicts for real — the oldest live entry.
        cache.insert(AuthRejectCache::fingerprint("next"));
        assert!(!cache.is_rejected(&readmitted), "now it is the oldest");
        assert!(cache.is_rejected(&AuthRejectCache::fingerprint("filler-0")));
        assert_eq!(cache.len(), CAPACITY);
    }

    /// A leader whose request is cancelled mid-check takes its flight with
    /// it, which wakes the waiters; exactly one of them takes the check over
    /// and the other joins it.
    #[tokio::test]
    async fn a_cancelled_leader_wakes_its_waiters_and_one_of_them_takes_over() {
        let cache = Arc::new(AuthRejectCache::new());
        let target = AuthRejectCache::fingerprint("leader-vanishes");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let leader = {
            let cache = cache.clone();
            tokio::spawn(async move {
                cache
                    .resolve(target, || async {
                        let _ = entered_tx.send(());
                        std::future::pending::<()>().await;
                        Err(TokenReject::Revoked)
                    })
                    .await
            })
        };
        entered_rx.await.unwrap();
        assert_eq!(cache.inflight_len(), 1);

        // Two waiters join the flight. Each is polled once so that it is
        // parked on the leader's verdict before the leader goes away.
        let calls = Arc::new(AtomicU64::new(0));
        let mut waiters = Vec::new();
        for _ in 0..2 {
            let (cache, calls) = (cache.clone(), calls.clone());
            waiters.push(Box::pin(async move {
                cache
                    .resolve(target, counting(&calls, Err(TokenReject::Revoked)))
                    .await
            }));
        }
        for waiter in &mut waiters {
            assert!(poll_once(waiter).is_pending());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0, "waiters do not check on their own");

        leader.abort();
        assert!(leader.await.is_err(), "the leader was cancelled");

        let verdicts: Vec<TokenVerdict> = futures_util::future::join_all(waiters).await;
        assert!(verdicts.iter().all(is_revoked));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one waiter took the check over, the other joined it"
        );
        assert!(cache.is_rejected(&target));
        assert_eq!(cache.inflight_len(), 0, "nothing is left in flight");
    }
}

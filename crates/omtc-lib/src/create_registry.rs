//! Client-side PTY-instance creation registry (issue #211).
//!
//! The agent write-allowance (#210) must bind only to a session the browser
//! actually created. The per-request proof is the `CreateBody.create_nonce`:
//! the browser generates 32 random bytes per create attempt, the client
//! registers the nonce of whichever create request actually spawned the PTY
//! instance, and every TYPE_CREATE echoes that instance nonce back
//! (`CreateAckBody`). A relay that substitutes a different session id cannot
//! produce the nonce, so the browser's ack check fails closed to "ask".
//!
//! The registry lives in the client (not the holder): the client loop is the
//! single forwarder for TYPE_CREATE, so the register-before-forward decision
//! is atomic without touching HOLDER (serde protocol) — no double spawn and
//! no PTY replacement can be smuggled past it.
//!
//! # Interleave races and their backstop
//!
//! Death events (exited/error broadcasts, "session not found") and reconcile
//! lists are per-sid messages that can interleave with a NEW registration for
//! the same sid on different tasks: a stale death event (or a reconcile list
//! snapshotted before an in-flight create reached the holder) can drop a
//! just-registered nonce. That alone would let the next create be judged
//! `Fresh` for a still-live instance — so the FRESH path does not trust the
//! registry alone: cmd_terminal's `forward_fresh_create` asks the HOLDER for
//! the sid's liveness (one local UDS round trip) before forwarding a replacing
//! create. A live sid is never replaced; it is re-pinned proof-less
//! ([`Self::pin_unproved`]) and the create fails closed. The registry remains
//! the fast path (the common Exists case costs no round trip); the holder is
//! the authority on whether a sid is replaceable.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// What [`CreateRegistry::on_create`] decided for an incoming TYPE_CREATE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateDecision {
    /// A PTY instance is already live for this session id. The create is NOT
    /// forwarded to the holder (no replacement, no double spawn); the caller
    /// replies `ack(instance_nonce, spawned=false)`. The nonce is the one the
    /// LIVE instance was created with — possibly empty when the instance
    /// predates this registry (client restart, holder survivor), or when a
    /// create for this sid is still IN FLIGHT (registered but not yet
    /// committed): browsers treat empty as "no proof" and fail closed.
    Exists(Vec<u8>),
    /// Fresh creation. The request nonce is now registered as the instance
    /// nonce; the caller runs the holder liveness check, forwards, and
    /// replies `ack(nonce, spawned=true)` only after the holder accepted the
    /// create ([`Self::mark_committed`]). If forwarding fails, the caller
    /// MUST deregister and answer with an empty-nonce failure ack — never a
    /// success ack for an uncommitted create.
    Fresh(Vec<u8>),
}

/// Per-sid registry state.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// A create was accepted and is being verified/forwarded. Its nonce must
    /// NOT be echoed yet — nothing has been committed, and an early echo
    /// would let a browser materialize an allowance for an instance that
    /// never came to be (codex round-3 issue 1). Carries the forwarding
    /// attempt id, bound atomically at registration
    /// ([`Self::on_create_with_attempt`]) so late rollbacks and lifecycle
    /// statuses can always tell generations apart (0 = tests/legacy paths
    /// without an attempt).
    Creating(u64),
    /// The holder accepted this create: the instance is real and its
    /// creation proof is the nonce (empty = proof unknown/lost — fail
    /// closed for later creates). The attempt id identifies WHICH create
    /// request owns this entry.
    Committed(Vec<u8>, u64),
}

#[derive(Default)]
pub struct CreateRegistry {
    instances: Mutex<RegistryState>,
}

#[derive(Default)]
struct RegistryState {
    instances: HashMap<String, Entry>,
    /// True once a reconcile against the holder's live list has succeeded
    /// for the current connection generation. Until then "not in the map"
    /// must NOT be read as "no live instance": a client restart empties the
    /// map while holder PTYs keep running, so creates fail closed until the
    /// first successful list pins every survivor.
    reconciled: bool,
}

impl CreateRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decide an incoming TYPE_CREATE. Idempotent per instance: a second
    /// create for a live sid sees `Exists` even when the first spawn has not
    /// reported running yet (registration happens before the forward).
    ///
    /// Before the first successful [`Self::reconcile`] on this connection,
    /// EVERY create is answered `Exists(empty)` — "proof unknown" — and the
    /// caller must not forward it.
    pub fn on_create(&self, session_id: &str, request_nonce: &[u8]) -> CreateDecision {
        self.on_create_with_attempt(session_id, request_nonce, 0)
    }

    /// [`Self::on_create`] with the forwarding attempt id bound atomically
    /// at registration — no observable `Creating(0)` window exists between
    /// registration and binding, so a status callback can never mistake the
    /// entry for an unknown generation in between.
    pub fn on_create_with_attempt(
        &self,
        session_id: &str,
        request_nonce: &[u8],
        attempt: u64,
    ) -> CreateDecision {
        let mut state = self.instances.lock().unwrap();
        if !state.reconciled {
            return CreateDecision::Exists(Vec::new());
        }
        match state.instances.get(session_id) {
            Some(Entry::Committed(nonce, _)) => CreateDecision::Exists(nonce.clone()),
            // In-flight create: a duplicate create must not receive the
            // pending nonce as if it were a committed instance — fail it
            // closed with an empty nonce.
            Some(Entry::Creating(_)) => CreateDecision::Exists(Vec::new()),
            None => {
                state
                    .instances
                    .insert(session_id.to_string(), Entry::Creating(attempt));
                CreateDecision::Fresh(request_nonce.to_vec())
            }
        }
    }

    /// The instance died (status exited/error broadcast, holder "session not
    /// found"): its creation proof dies with it.
    pub fn deregister(&self, session_id: &str) {
        self.instances.lock().unwrap().instances.remove(session_id);
    }

    /// Reconcile against the holder's live-session list after (re)connecting.
    ///
    /// A client restart empties this registry while the holder's PTYs keep
    /// running; without reconciliation, the next create for such a sid would
    /// be treated as fresh and REPLACE a session the browser never created
    /// (and a hostile relay choosing that sid could destroy arbitrary user
    /// sessions). Live-but-unregistered instances are therefore inserted with
    /// an empty nonce — creatable-proof-unknown, create attempts ack
    /// `spawned=false` with no nonce and the browser fails closed. Entries
    /// whose session is gone are dropped (holder restart = all proofs die).
    ///
    /// On success the registry becomes `reconciled` and creates are decided
    /// normally; callers that fail the list must NOT call this (see
    /// [`Self::mark_unreconciled`]) so creates keep failing closed.
    pub fn reconcile<I>(&self, live_sessions: I)
    where
        I: IntoIterator<Item = String>,
    {
        let live: HashSet<String> = live_sessions.into_iter().collect();
        let mut state = self.instances.lock().unwrap();
        state.instances.retain(|sid, _| live.contains(sid));
        for sid in live {
            state
                .instances
                .entry(sid)
                .or_insert_with(|| Entry::Committed(Vec::new(), 0));
        }
        state.reconciled = true;
    }

    /// Called when the holder's live list could NOT be obtained: creates
    /// stay fail-closed (`Exists(empty)`) until a reconcile succeeds.
    pub fn mark_unreconciled(&self) {
        self.instances.lock().unwrap().reconciled = false;
    }

    /// Whether a reconcile against the holder's live list has succeeded for
    /// the current connection generation (log/diagnostic aid).
    pub fn is_reconciled(&self) -> bool {
        self.instances.lock().unwrap().reconciled
    }

    /// A create reached us for a sid the holder reports LIVE but whose
    /// creation proof we lost (the documented interleave races): pin the
    /// instance with an empty nonce so later creates for it keep failing
    /// closed until it dies. The holder, not the registry, stays the
    /// authority on whether the sid is replaceable — see the Fresh path in
    /// cmd_terminal's create dispatch, which checks holder liveness before
    /// it will ever forward a replacing create.
    pub fn pin_unproved(&self, session_id: &str) {
        self.mark_committed(session_id, &[], 0);
    }

    /// The holder accepted the create: the in-flight registration becomes a
    /// committed instance whose creation proof is `nonce`. From here on,
    /// duplicate creates for the sid are answered with this nonce (the
    /// reconnect-receipt heal).
    pub fn mark_committed(&self, session_id: &str, nonce: &[u8], attempt: u64) {
        self.instances.lock().unwrap().instances.insert(
            session_id.to_string(),
            Entry::Committed(nonce.to_vec(), attempt),
        );
    }

    /// The attempt id that owns this sid's entry (registration, in-flight
    /// or committed); 0 = unknown generation (reconciled survivor).
    pub fn attempt_of(&self, session_id: &str) -> Option<u64> {
        match self.instances.lock().unwrap().instances.get(session_id) {
            Some(Entry::Creating(a)) | Some(Entry::Committed(_, a)) => Some(*a),
            None => None,
        }
    }

    /// Roll back the entry ONLY if it still belongs to `attempt`'s
    /// generation (or its generation is unknown, or the caller has no
    /// attempt info). Returns false — leaving the entry untouched — when a
    /// NEWER create has taken the sid over: a late failure must never
    /// unregister, tombstone, or wipe the state of that newer generation.
    pub fn deregister_if_current(&self, session_id: &str, attempt: u64) -> bool {
        let mut state = self.instances.lock().unwrap();
        match state.instances.get(session_id) {
            Some(Entry::Creating(a)) | Some(Entry::Committed(_, a))
                if *a == attempt || *a == 0 || attempt == 0 =>
            {
                state.instances.remove(session_id);
                true
            }
            _ => false,
        }
    }

    /// Test/inspection helper: the COMMITTED nonce for a sid, if any
    /// (`None` while a create is merely in flight).
    pub fn registered_nonce(&self, session_id: &str) -> Option<Vec<u8>> {
        match self.instances.lock().unwrap().instances.get(session_id) {
            Some(Entry::Committed(nonce, _)) => Some(nonce.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry that has completed its first successful reconcile — the
    /// normal operating state (see the unreconciled gate test below).
    fn reconciled(live: &[&str]) -> CreateRegistry {
        let reg = CreateRegistry::new();
        reg.reconcile(live.iter().map(|s| s.to_string()));
        reg
    }

    #[test]
    fn creates_fail_closed_before_the_first_successful_reconcile() {
        let reg = CreateRegistry::new();
        // Client just started: the holder's live set is unknown, so even a
        // brand-new sid must NOT be judged Fresh (it could name a surviving
        // session the list never revealed). Fail closed with no proof.
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Exists(Vec::new())
        );
        assert_eq!(
            reg.registered_nonce("s1"),
            None,
            "fail-closed creates must not register anything"
        );
        // A failed list keeps the gate shut...
        reg.mark_unreconciled();
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Exists(Vec::new())
        );
        // ...until a reconcile succeeds. (s1 is NOT in the live list: had it
        // been listed, reconcile would pin it as a proof-less survivor and
        // Exists would stay correct — see reconcile_keeps_live_... below.)
        reg.reconcile(["other".to_string()]);
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Fresh(b"nonce-1".to_vec())
        );
    }

    #[test]
    fn fresh_create_is_in_flight_until_committed() {
        let reg = reconciled(&[]);
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Fresh(b"nonce-1".to_vec())
        );
        // Not committed yet: no echoable proof exists.
        assert_eq!(
            reg.registered_nonce("s1"),
            None,
            "an in-flight create must not expose its nonce as instance proof"
        );
        // Holder accepted → the instance proof becomes echoable.
        reg.mark_committed("s1", b"nonce-1", 0);
        assert_eq!(reg.registered_nonce("s1"), Some(b"nonce-1".to_vec()));
    }

    #[test]
    fn duplicate_create_during_in_flight_gets_empty_nonce_not_the_pending_one() {
        // codex round-3 issue 1: while create #1 is being verified/forwarded,
        // a duplicate create must NOT receive the pending nonce as if it were
        // a committed instance — that would let a browser materialize an
        // allowance before the holder ever accepted the create.
        let reg = reconciled(&[]);
        let _ = reg.on_create("s1", b"nonce-1");
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Exists(Vec::new()),
            "in-flight duplicates fail closed"
        );
        // after commit, the duplicate heals with the real nonce
        reg.mark_committed("s1", b"nonce-1", 0);
        assert_eq!(
            reg.on_create("s1", b"nonce-1"),
            CreateDecision::Exists(b"nonce-1".to_vec())
        );
    }

    #[test]
    fn second_create_for_live_sid_exists_and_does_not_replace_nonce() {
        let reg = reconciled(&[]);
        let _ = reg.on_create("s1", b"nonce-1");
        reg.mark_committed("s1", b"nonce-1", 0);
        // A hostile/duplicated create carrying a DIFFERENT nonce must not
        // touch the live instance's registration.
        assert_eq!(
            reg.on_create("s1", b"nonce-attacker"),
            CreateDecision::Exists(b"nonce-1".to_vec())
        );
        assert_eq!(reg.registered_nonce("s1"), Some(b"nonce-1".to_vec()));
    }

    #[test]
    fn human_create_without_nonce_acks_empty_nonce() {
        // Human-created sessions (legacy path) register the empty nonce:
        // acks echo "no proof", which browsers treat as fail-closed.
        let reg = reconciled(&[]);
        assert_eq!(reg.on_create("s2", b""), CreateDecision::Fresh(Vec::new()));
        assert_eq!(
            reg.on_create("s2", b"anything"),
            CreateDecision::Exists(Vec::new())
        );
    }

    #[test]
    fn exit_deregisters_so_next_create_is_fresh_again() {
        let reg = reconciled(&[]);
        let _ = reg.on_create("s3", b"nonce-3");
        reg.deregister("s3");
        assert_eq!(reg.registered_nonce("s3"), None);
        assert_eq!(
            reg.on_create("s3", b"nonce-3b"),
            CreateDecision::Fresh(b"nonce-3b".to_vec())
        );
    }

    #[test]
    fn reconcile_keeps_live_drops_dead_inserts_unknown_survivors() {
        let reg = reconciled(&[]);
        // get into the operating state, then simulate creates from the
        // previous client life
        let _ = reg.on_create("live-with-proof", b"nonce-a");
        reg.mark_committed("live-with-proof", b"nonce-a", 0);
        let _ = reg.on_create("dead", b"nonce-b");
        reg.reconcile(["live-with-proof".to_string(), "survivor".to_string()]);
        // live session keeps its registered proof
        assert_eq!(
            reg.registered_nonce("live-with-proof"),
            Some(b"nonce-a".to_vec())
        );
        // dead entry dropped — a fresh create may spawn again
        assert_eq!(reg.registered_nonce("dead"), None);
        // holder survivor (e.g. client restarted) → live but proof unknown
        assert_eq!(
            reg.registered_nonce("survivor"),
            Some(Vec::new()),
            "live-but-unregistered instances must be pinned with an empty nonce so creates for them fail closed instead of replacing them"
        );
        assert_eq!(
            reg.on_create("survivor", b"x"),
            CreateDecision::Exists(Vec::new())
        );
    }

    #[test]
    fn reconcile_with_empty_live_list_clears_everything() {
        let reg = reconciled(&[]);
        let _ = reg.on_create("s", b"n");
        reg.reconcile(std::iter::empty::<String>());
        assert_eq!(reg.registered_nonce("s"), None);
    }

    #[test]
    fn pin_unproved_fails_closed_a_live_instance_whose_proof_was_lost() {
        // codex round-2 P1-A backstop: when the holder says a sid is live
        // but our registry lost its nonce, the sid must never be judged
        // Fresh (a replace) until the instance dies.
        let reg = reconciled(&[]);
        reg.pin_unproved("s9");
        assert_eq!(
            reg.on_create("s9", b"anything"),
            CreateDecision::Exists(Vec::new())
        );
        // death still frees the sid for a fresh creation
        reg.deregister("s9");
        assert_eq!(
            reg.on_create("s9", b"n"),
            CreateDecision::Fresh(b"n".to_vec())
        );
    }

    #[test]
    fn commit_after_interleave_removal_restores_the_instance() {
        // A stale reconcile snapshot can drop an in-flight registration; the
        // commit that follows the forward must still pin the real instance
        // proof (last writer wins, correctly).
        let reg = reconciled(&[]);
        let _ = reg.on_create("s1", b"n1");
        reg.reconcile(std::iter::empty::<String>());
        assert_eq!(reg.registered_nonce("s1"), None);
        reg.mark_committed("s1", b"n1", 0);
        assert_eq!(reg.registered_nonce("s1"), Some(b"n1".to_vec()));
    }

    #[test]
    fn attempt_binding_gates_rollback_and_generation_peek() {
        // Generation binding: the registering attempt can bind its id; a
        // late rollback from the SAME generation removes the entry, while
        // one from an OLDER generation must leave a newer generation's
        // registration (or commit) untouched.
        let reg = reconciled(&[]);
        assert_eq!(reg.attempt_of("s1"), None);
        // Attempt bound atomically at registration.
        assert_eq!(
            reg.on_create_with_attempt("s1", b"n1", 100),
            CreateDecision::Fresh(b"n1".to_vec())
        );
        assert_eq!(reg.attempt_of("s1"), Some(100));

        // Older generation's rollback: refused, entry survives.
        assert!(!reg.deregister_if_current("s1", 42));
        assert_eq!(reg.attempt_of("s1"), Some(100));

        // Same generation's rollback: fires.
        assert!(reg.deregister_if_current("s1", 100));
        assert_eq!(reg.attempt_of("s1"), None);

        // A newer generation commits; an older rollback must not touch it.
        let _ = reg.on_create_with_attempt("s2", b"n2", 200);
        reg.mark_committed("s2", b"n2", 200);
        assert!(!reg.deregister_if_current("s2", 42));
        assert_eq!(reg.registered_nonce("s2"), Some(b"n2".to_vec()));

        // Unknown generations (reconciled survivors, attempt 0) accept any
        // rollback, and callers without attempt info (attempt 0) are
        // unconditional — legacy behavior preserved.
        reg.reconcile(["survivor".to_string()]);
        assert_eq!(reg.attempt_of("survivor"), Some(0));
        assert!(reg.deregister_if_current("survivor", 999));
        assert_eq!(reg.attempt_of("survivor"), None);
        let _ = reg.on_create("s3", b"n3");
        assert!(reg.deregister_if_current("s3", 0));
    }
}

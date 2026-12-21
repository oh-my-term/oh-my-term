//! Ed25519 browser-signature verification and X25519 ECDH key exchange.

use crate::e2e_crypto::{E2eCryptoError, ReconnectTokenManager};
use crate::ssh_keys::AuthorizedKeysCache;
use ring::hkdf;
use ssh_key::{HashAlg, PrivateKey, PublicKey};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

/// HKDF salt for transport key derivation.
const HKDF_SALT: &[u8] = b"omt-v3-transport";

/// Consecutive password failures before the first on-device notice fires
/// (gitea#24 S2 hardening); re-announced on every further multiple of
/// `2 * BRUTE_FORCE_NOTICE_FIRST` so a silent campaign cannot outgrow
/// the warning.
const BRUTE_FORCE_NOTICE_FIRST: u32 = 5;

/// Human-readable duration for the security notice banners ("45s",
/// "17m 4s", "341d") without pulling in a formatting crate.
fn format_delay(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// On-device brute-force notice (gitea#24 S2 hardening, codex review):
/// fires at BRUTE_FORCE_NOTICE_FIRST consecutive failures, then on every
/// further multiple of `2 * BRUTE_FORCE_NOTICE_FIRST`. Shared by the
/// wrong-proof arm AND the replay arm so a repeated-replay campaign —
/// which also counts failures — cannot stay under the warning threshold.
fn maybe_print_brute_force_notice(count: u32) {
    if count == BRUTE_FORCE_NOTICE_FIRST || count.is_multiple_of(BRUTE_FORCE_NOTICE_FIRST * 2) {
        eprintln!();
        eprintln!("── Security notice ────────────────────────────────────");
        eprintln!("  {count} consecutive password failures on this device.");
        eprintln!(
            "  Next attempt is delayed by {} and the delay keeps doubling.",
            format_delay(crate::passwd::delay_for(count))
        );
        eprintln!("  If this wasn't you, turn password auth off:");
        eprintln!("      omtc passwd --clear");
        eprintln!("  (While running as a background service these lines go to");
        eprintln!("   the omtc log — check `journalctl -u omtc` or equivalent.)");
        eprintln!("───────────────────────────────────────────────────────");
        eprintln!();
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("identity key is not Ed25519")]
    NotEd25519,
    #[error("signing failed: {0}")]
    SigningFailed(String),
    #[error("ECDH failed: invalid peer public key")]
    EcdhFailed,
    #[error("HKDF expand failed")]
    HkdfFailed,
    #[error("invalid auth body: {0}")]
    InvalidAuthBody(String),
    #[error("crypto error: {0}")]
    Crypto(#[from] E2eCryptoError),
    #[error("unsupported auth method: {0}")]
    UnsupportedAuthMethod(String),
    #[error("browser signature verification failed")]
    SignatureVerificationFailed,
    #[error("browser key not in authorized_keys: {fingerprint}")]
    Unauthorized { fingerprint: String },
    #[error("failed to parse browser public key: {0}")]
    InvalidPublicKey(String),
    #[error("password auth is not enabled on this device")]
    PasswordDisabled,
    #[error("password request expired")]
    PasswordStale,
    #[error("password verification failed")]
    PasswordRejected,
    #[error("password attempt rejected: retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("passwd store error: {0}")]
    PasswordStore(String),
}

/// Result of a successful auth handshake.
pub struct AuthResult {
    /// Reply to send back to browser (ecdh_pub, fingerprint).
    pub reply_ecdh_pub: Vec<u8>,
    pub reply_pubkey_fingerprint: String,
    /// Derived session key (also used as transport key for HMAC-based tokens).
    pub session_key: [u8; 32],
    /// Browser's Ed25519 verifying key (for identity-bound reconnect tokens).
    pub browser_verifying_key: ed25519_dalek::VerifyingKey,
    /// Browser's ECDH public key (for identity-bound reconnect tokens).
    pub browser_ecdh_pub: Vec<u8>,
    /// Ed25519 signature over canonical_auth_reply_message(sid, browser_ecdh,
    /// reply_ecdh, reconnect_token). Closes issue #53.
    pub ecdh_signature: [u8; 64],
    /// HMAC-bound reconnect token produced by the auth handler. Caller copies
    /// this directly into `AuthBody.reconnect_token` rather than calling
    /// `issue()` separately — this makes the ecdh_signature's coverage of the
    /// token atomic.
    pub reconnect_token: [u8; 32],
    /// What authorized this session (issue #16 W3-03). The caller seeds the
    /// trusted-users registry accordingly.
    pub grant: crate::e2e_crypto::SessionGrant,
}

/// Handles auth handshake for incoming TYPE_AUTH requests.
pub struct AuthHandler {
    identity_key: PrivateKey,
    authorized_keys: Arc<Mutex<AuthorizedKeysCache>>,
    sender_id_counter: u32,
    /// Brute-force dam for the password path (gitea#9, hardened #25). The
    /// PAKE path burns an attempt per issued KE2 (RFC 9807 §9.2) in
    /// addition to per-failure penalties; success clears the dam.
    passwd_rate: Arc<crate::passwd::RateLimiter>,
    /// Where the password record file lives. Production resolves the real
    /// `~/.omt/passwd`; tests point this at a tempdir.
    passwd_path: std::path::PathBuf,
    /// Consumed-transcript memory for the password path (replay defense).
    passwd_replay: Arc<crate::passwd::ReplayCache>,
    /// In-flight OPAQUE logins (KE1 → KE2 issued, KE3 pending) — gitea#25.
    pending_pake: crate::pake::PendingLogins,
}

/// Password requests older/newer than this (each side) are rejected —
/// bounds how long a relay can sit on a recorded registration.
const PASSWD_FRESHNESS_SECS: u64 = 600;
/// Ledger entries must outlive the request's FULL validity (a browser
/// clock up to one window ahead keeps a request fresh for up to 2×window
/// after first sight) — hence 2×window + margin (round-4 P1-1).
const PASSWD_LEDGER_TTL: std::time::Duration =
    std::time::Duration::from_secs(2 * PASSWD_FRESHNESS_SECS + 100);

impl AuthHandler {
    pub fn new(identity_key: PrivateKey, authorized_keys: Arc<Mutex<AuthorizedKeysCache>>) -> Self {
        Self {
            identity_key,
            authorized_keys,
            sender_id_counter: 0,
            passwd_rate: Arc::new(crate::passwd::RateLimiter::new()),
            passwd_replay: Arc::new(crate::passwd::ReplayCache::new(
                crate::passwd::passwd_path().with_extension("used"),
                PASSWD_LEDGER_TTL,
            )),
            passwd_path: crate::passwd::passwd_path(),
            pending_pake: crate::pake::PendingLogins::default(),
        }
    }

    /// Keep authentication rate and replay protection device-wide while
    /// each viewer owns its unfinished handshake.
    pub fn for_viewer(&self) -> Self {
        Self {
            identity_key: self.identity_key.clone(),
            authorized_keys: self.authorized_keys.clone(),
            sender_id_counter: 0,
            passwd_rate: self.passwd_rate.clone(),
            passwd_path: self.passwd_path.clone(),
            passwd_replay: self.passwd_replay.clone(),
            pending_pake: crate::pake::PendingLogins::default(),
        }
    }

    /// Test constructor: same as [`Self::new`] but with the password key
    /// file relocated to `passwd_path` (a tempdir in tests).
    #[cfg(test)]
    pub(crate) fn with_passwd_path(
        identity_key: PrivateKey,
        authorized_keys: Arc<Mutex<AuthorizedKeysCache>>,
        passwd_path: std::path::PathBuf,
    ) -> Self {
        Self {
            identity_key,
            authorized_keys,
            sender_id_counter: 0,
            passwd_rate: Arc::new(crate::passwd::RateLimiter::new()),
            passwd_replay: Arc::new(crate::passwd::ReplayCache::new(
                passwd_path.with_extension("used"),
                PASSWD_LEDGER_TTL,
            )),
            passwd_path,
            pending_pake: crate::pake::PendingLogins::default(),
        }
    }

    /// Allocate a unique sender_id for a new browser connection.
    pub fn next_sender_id(&mut self) -> u32 {
        self.sender_id_counter += 1;
        self.sender_id_counter
    }

    /// Get the Ed25519 public key fingerprint (SHA-256).
    pub fn pubkey_fingerprint(&self) -> String {
        self.identity_key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .to_string()
    }

    /// Return the raw 32-byte Ed25519 verifying key. Empty vec if the underlying
    /// identity is not an Ed25519 keypair. Populated into `AuthBody.pubkey_raw`
    /// so browsers can Ed25519-verify future signed attestations from this
    /// device without another wire round-trip.
    pub fn pubkey_raw(&self) -> Vec<u8> {
        self.device_identity()
            .map(|key| key.to_bytes())
            .unwrap_or_default()
    }

    pub(crate) fn device_identity(
        &self,
    ) -> Result<omt_common::identity_signature::IdentityPublicKey, String> {
        crate::identity::public_key(&self.identity_key)
    }

    pub(crate) fn sign_device_identity(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        crate::identity::sign(&self.identity_key, message)
    }

    /// Expose the 32-byte Ed25519 private seed. Returns empty vec if the
    /// underlying identity is not an Ed25519 keypair. Required by §6.8 rev-2
    /// challenge-response: the seed is the HKDF PRK for the 8-digit TOFU code.
    ///
    /// SECURITY: returned bytes are sensitive. Callers MUST NOT log them and
    /// should drop the Vec promptly.
    pub fn identity_private_seed(&self) -> Vec<u8> {
        use ssh_key::private::KeypairData;
        match self.identity_key.key_data() {
            KeypairData::Ed25519(kp) => kp.private.to_bytes().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Build the optional first-install fingerprint carried in AUTH_REPLY.
    /// Existing installations without a bootstrap-commit file simply omit it.
    pub fn bootstrap_fingerprint(&self) -> Result<Option<[u8; 32]>, String> {
        self.bootstrap_fingerprint_at(&crate::bootstrap_commit::bootstrap_commit_path())
    }

    fn bootstrap_fingerprint_at(&self, path: &std::path::Path) -> Result<Option<[u8; 32]>, String> {
        let Some(commit) = crate::bootstrap_commit::read_bootstrap_commit(path)? else {
            return Ok(None);
        };
        let pubkey: [u8; 32] = self
            .pubkey_raw()
            .try_into()
            .map_err(|_| "identity public key must be 32-byte Ed25519".to_string())?;
        Ok(Some(crate::bootstrap_commit::bootstrap_fingerprint(
            &pubkey, &commit,
        )))
    }

    /// True iff the raw Ed25519 browser public key appears in the current
    /// `authorized_keys` cache. This uses the same metadata-based reload path
    /// as the AUTH handshake.
    pub fn is_ed25519_pubkey_authorized(&self, pubkey: &[u8; 32]) -> bool {
        self.authorized_keys
            .lock()
            .expect("authorized_keys mutex poisoned")
            .check_ed25519_raw(pubkey)
    }

    /// Three-valued form of [`Self::is_ed25519_pubkey_authorized`] for
    /// REVOCATION decisions (issue #16 W3-03 / W6-03): an `authorized_keys`
    /// that cannot be read right now answers `Unverifiable`, never
    /// `Revoked`.
    pub fn authorization_of_ed25519_pubkey(
        &self,
        pubkey: &[u8; 32],
    ) -> crate::ssh_keys::KeyAuthorization {
        self.authorized_keys
            .lock()
            .expect("authorized_keys mutex poisoned")
            .authorization_of_ed25519(pubkey)
    }

    pub(crate) fn authorization_of_connection_fingerprint(
        &self,
        fingerprint: &ssh_key::Fingerprint,
    ) -> crate::ssh_keys::KeyAuthorization {
        self.authorized_keys
            .lock()
            .expect("authorized_keys mutex poisoned")
            .authorization_of_fingerprint(fingerprint)
    }

    /// Password-path authorization (gitea#9): rate-limit gate, opt-in file
    /// gate, constant-time HMAC proof verify, optional key registration.
    ///
    /// The caller has ALREADY verified the browser's signature over
    /// (auth_method || ecdh_pub || sid || user_pubkey_raw || password_proof
    /// Delegate to [`crate::pake::transport_digest`] — the single
    /// implementation (the wasm interop test pins the same bytes against
    /// the JS mirror, so a second copy here would be a drift hazard).
    fn pake_transport_digest(peer_ecdh_pub: &[u8], session_id: &str) -> [u8; 32] {
        crate::pake::transport_digest(peer_ecdh_pub, session_id)
    }

    /// Load and classify the password store. `~/.omt/pake-setup` always
    /// lives next to `passwd_path` (same directory).
    fn pake_store(&self) -> Result<(crate::pake::Setup, crate::pake::Record), AuthError> {
        let setup_path = self.passwd_path.with_file_name("pake-setup");
        match crate::pake::store_state_at(&setup_path, &self.passwd_path) {
            crate::pake::StoreState::Ready { setup, record } => Ok((setup, record)),
            crate::pake::StoreState::Disabled => Err(AuthError::PasswordDisabled),
            crate::pake::StoreState::LegacyFormat => {
                tracing::error!(
                    "auth: legacy omt-passwd-k1 store — run `omtc passwd` to re-enroll (reset-based migration, #25)"
                );
                Err(AuthError::PasswordStore(
                    "password store needs re-enrollment (omtc passwd)".into(),
                ))
            }
            crate::pake::StoreState::BadStore(e) => {
                tracing::error!("auth: passwd store unusable: {e}");
                Err(AuthError::PasswordStore("passwd store unusable".into()))
            }
        }
    }

    /// KE1 → KE2 (gitea#25). Every issued KE2 burns a rate-limiter attempt
    /// BEFORE any cryptography runs (RFC 9807 §9.2: an attacker can judge a
    /// guess from KE2 alone — with or without KE3, the attempt is spent).
    /// `record_success` on the eventual KE3 clears the dam for legitimate
    /// users; the burn is what makes undelivered KE3s count.
    pub fn pake_begin(
        &self,
        session_id: &str,
        peer_ecdh_pub: &[u8],
        pake_request: &[u8],
        register_key: bool,
        auth_issued_at: u64,
        user_pubkey_raw: &[u8],
    ) -> Result<Vec<u8>, AuthError> {
        let penalty = self.passwd_rate.penalty_remaining();
        if !penalty.is_zero() {
            tracing::warn!(
                retry_after_secs = penalty.as_secs(),
                "auth: password attempt rejected by rate limiter"
            );
            return Err(AuthError::RateLimited {
                retry_after_secs: penalty.as_secs().max(1),
            });
        }
        let (setup, record) = self.pake_store()?;
        let frozen = crate::pake::FrozenIntent {
            register_key,
            auth_issued_at,
            user_pubkey_raw: user_pubkey_raw.to_vec(),
            browser_ecdh_pub: peer_ecdh_pub.to_vec(),
            transport_transcript_digest: Self::pake_transport_digest(peer_ecdh_pub, session_id)
                .to_vec(),
            record_digest: crate::pake::record_digest(&record),
        };
        let rate = &self.passwd_rate;
        let device_id = self.pubkey_raw();
        let ke2 = self
            .pending_pake
            .begin(
                session_id,
                pake_request,
                &setup,
                &record,
                &device_id,
                frozen,
                || {
                    // Atomic admission under the pending lock: re-check the
                    // penalty, then burn. (begin() holds the handler's pending
                    // mutex while this closure runs — see pending_pake_lock.)
                    let penalty = rate.penalty_remaining();
                    if !penalty.is_zero() {
                        return Err("rate limited".to_string());
                    }
                    rate.record_failure();
                    Ok(())
                },
            )
            .map_err(|e| {
                // Store/decode/limiter failures map onto the existing error
                // vocabulary; generic text only — no protocol detail on the wire.
                AuthError::PasswordStore(e)
            })?;
        tracing::info!(
            sid = session_id,
            "auth: pake KE2 issued (attempt burned, register_key={})",
            register_key
        );
        Ok(ke2)
    }

    /// KE3 → authorization outcome (gitea#25). Verifies the finalization
    /// against the pending login (which also re-checks the context binding
    /// built from LOCAL state), enforces the frozen intent, runs the replay
    /// gate and — only when everything passes — the register_key side
    /// effect. The pending slot is consumed one-shot regardless of outcome.
    #[allow(clippy::too_many_arguments)]
    fn pake_complete(
        &self,
        session_id: &str,
        peer_ecdh_pub: &[u8],
        pake_finish: &[u8],
        register_key: bool,
        auth_issued_at: u64,
        verifying_key_raw: &[u8; 32],
        browser_pubkey: &ssh_key::PublicKey,
        fingerprint: &ssh_key::Fingerprint,
    ) -> Result<(), AuthError> {
        self.verify_password_finish(
            session_id,
            peer_ecdh_pub,
            pake_finish,
            register_key,
            auth_issued_at,
            verifying_key_raw,
            fingerprint,
        )?;
        if register_key {
            let line = browser_pubkey
                .to_openssh()
                .map_err(|e| AuthError::InvalidPublicKey(e.to_string()))?;
            self.register_password_key(&line, fingerprint, pake_finish)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn verify_password_finish(
        &self,
        session_id: &str,
        peer_ecdh_pub: &[u8],
        pake_finish: &[u8],
        register_key: bool,
        auth_issued_at: u64,
        verifying_key_raw: &[u8],
        fingerprint: &ssh_key::Fingerprint,
    ) -> Result<[u8; 32], AuthError> {
        // Freshness gate survives unchanged: bounds how long a relay can
        // sit on a recorded (signed) finalization. Stale frames burn
        // nothing — they are recorded traffic, not fresh guesses.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if now.abs_diff(auth_issued_at) > PASSWD_FRESHNESS_SECS {
            self.pending_pake.take(session_id, peer_ecdh_pub);
            return Err(AuthError::PasswordStale);
        }
        // Consume the pending slot UP FRONT (codex r1 P2-4): from the
        // moment a finalization naming this (sid, browser ECDH) arrives,
        // no corrected retry can reuse it — on any outcome path below.
        // Structural absence (codex r1 P1-2) burns NOTHING: an attacker
        // who never passed KE1 admission must not be able to pump the
        // device-wide backoff with forged finalizations.
        let Some(pending) = self.pending_pake.take(session_id, peer_ecdh_pub) else {
            tracing::debug!(
                fingerprint = %fingerprint,
                "auth: pake KE3 without an in-flight login (no admission) — ignored"
            );
            return Err(AuthError::PasswordRejected);
        };
        if pake_finish.is_empty() || pake_finish.len() > crate::pake::MAX_PAKE_FIELD_LEN {
            self.passwd_rate.record_failure();
            return Err(AuthError::PasswordRejected);
        }
        // Credential generation (codex r1 P1-3): the store is re-read and
        // its record digest compared against the one frozen at KE1 — a
        // re-set or clear+re-enroll in between revokes the in-flight login
        // even though the fresh store parses as Ready.
        let (setup, record) = self.pake_store()?;
        let frozen = {
            let device_id = self.pubkey_raw();
            if crate::pake::record_digest(&record) != pending.frozen.record_digest {
                self.passwd_rate.record_failure();
                tracing::warn!(
                    fingerprint = %fingerprint,
                    "auth: pake KE3 against a re-enrolled credential — revoked"
                );
                return Err(AuthError::PasswordRejected);
            }
            // Full one-shot verify against the taken pending state.
            match self
                .pending_pake
                .verify_taken(pending, session_id, pake_finish, &device_id)
            {
                Ok(frozen) => frozen,
                Err(e) => {
                    let count = self.passwd_rate.record_failure();
                    tracing::warn!(
                        attempts = count,
                        fingerprint = %fingerprint,
                        "auth: pake KE3 REJECTED ({e}) — brute-force dam engaged"
                    );
                    maybe_print_brute_force_notice(count);
                    return Err(AuthError::PasswordRejected);
                }
            }
        };
        let _ = setup;
        // Key consistency (codex r1 P1-1): the signature-checked connection
        // key of THIS KE3 frame must be the exact key frozen at KE1 — a
        // relay that swaps pubkey AND user_pubkey_raw and re-signs with its
        // own identity must not turn the victim's login into registering
        // the attacker's long-term key.
        if frozen.user_pubkey_raw != verifying_key_raw {
            self.passwd_rate.record_failure();
            tracing::warn!(
                fingerprint = %fingerprint,
                "auth: pake KE3 key mismatch vs frozen KE1 identity — rejected"
            );
            return Err(AuthError::PasswordRejected);
        }
        // Intent consistency: the KE3 frame must repeat the KE1 values the
        // context already bound (belt and braces — the PAKE context covers
        // them, this catches mixed-frame constructions early).
        if frozen.register_key != register_key || frozen.auth_issued_at != auth_issued_at {
            self.passwd_rate.record_failure();
            tracing::warn!(
                fingerprint = %fingerprint,
                "auth: pake KE3 intent mismatch — rejected"
            );
            return Err(AuthError::PasswordRejected);
        }
        // Replay gate (one ledger per consumed finalization bytes): a KE3
        // can never re-register a key, e.g. after the operator removed it.
        if register_key && self.passwd_replay.contains(pake_finish) {
            let count = self.passwd_rate.record_failure();
            tracing::warn!(
                fingerprint = %fingerprint,
                "auth: pake registration is a REPLAY — rejected"
            );
            maybe_print_brute_force_notice(count);
            return Err(AuthError::PasswordRejected);
        }
        self.passwd_rate.record_success();
        tracing::info!(
            fingerprint = %fingerprint,
            "auth: pake login verified (register_key={})",
            register_key
        );
        Ok(crate::pake::record_digest(&record))
    }

    pub(crate) fn password_record_matches(&self, expected: &[u8; 32]) -> bool {
        self.pake_store()
            .is_ok_and(|(_, record)| &crate::pake::record_digest(&record) == expected)
    }

    pub(crate) fn register_password_key(
        &self,
        line: &str,
        fingerprint: &ssh_key::Fingerprint,
        pake_finish: &[u8],
    ) -> Result<(), AuthError> {
        let ak_path = self
            .authorized_keys
            .lock()
            .expect("authorized_keys mutex poisoned")
            .path()
            .to_path_buf();
        // Consume the ledger entry BEFORE the append (round-4 P1-2
        // carried over): the two steps together must never leave the
        // key registered while replay protection is off; a ledger
        // failure refuses BEFORE any side effect.
        if !self.passwd_replay.record(pake_finish) {
            tracing::error!(
                fingerprint = %fingerprint,
                "auth: replay ledger refused the entry — registration refused before append"
            );
            return Err(AuthError::PasswordStore("could not register key".into()));
        }
        let outcome = crate::ssh_keys::append_authorized_key(&ak_path, line).map_err(|e| {
            // Detail (paths, io errors) is operator information:
            // log it locally, send only a generic code on the wire.
            tracing::error!("auth: register_key append failed: {e}");
            // The append writes the line before fsync; a failure
            // here may still have left the key on disk — the
            // operator MUST check.
            eprintln!();
            eprintln!("── Security notice ────────────────────────────────────");
            eprintln!("  A register_key attempt FAILED, but the key may");
            eprintln!("  have been partially written. Inspect and clean up:");
            eprintln!("      {}", ak_path.display());
            eprintln!("───────────────────────────────────────────────────────");
            eprintln!();
            AuthError::PasswordStore("could not register key".into())
        })?;
        tracing::info!(
            path = %ak_path.display(),
            appended = !outcome.already_present,
            "auth: password register_key wrote authorized_keys"
        );
        // On-device notice (gitea#24 S2 hardening): this flag minted a
        // persistent credential. The operator must see it even when the
        // daemon log goes unread.
        if !outcome.already_present {
            eprintln!();
            eprintln!("── Security notice ────────────────────────────────────");
            eprintln!("  A new long-term access key was just enrolled on this");
            eprintln!("  device via password confirmation.");
            eprintln!("  Key fingerprint: {fingerprint}");
            eprintln!("  If you did NOT just approve a new browser/device,");
            eprintln!("  remove the matching line from:");
            eprintln!("      {}", ak_path.display());
            eprintln!("───────────────────────────────────────────────────────");
            eprintln!();
        }
        Ok(())
    }

    /// Process an incoming TYPE_AUTH request from a browser.
    ///
    /// - `session_id`: the terminal session ID
    /// - `peer_ecdh_pub`: browser's X25519 ephemeral public key (32 bytes)
    /// - `auth_method`: "ed25519", or "password" (gitea#9 `omtc passwd`)
    /// - `browser_pubkey_ssh`: browser's Ed25519 public key in OpenSSH format
    /// - `browser_signature`: browser's Ed25519 signature over the signed
    ///   bytes (see step 5)
    /// - `pake_finish`: password path only (gitea#25) — the OPAQUE
    ///   credential finalization (KE3) whose KE1/KE2 exchange happened on
    ///   prior TYPE_AUTH frames. Ignored on the ed25519 path.
    /// - `register_key`: password path only — after a successful verify,
    ///   append the browser's pubkey to authorized_keys so the NEXT
    ///   connect takes the standard ed25519 path ("register this browser")
    /// - `reconnect_mgr`: the per-process reconnect-token manager; the handler
    ///   issues a fresh HMAC-bound token into it and returns the same bytes in
    ///   `AuthResult.reconnect_token`, so the Ed25519 signature over the
    ///   canonical reply can cover the token atomically.
    ///
    /// Returns AuthResult with reply fields, derived session key, the freshly
    /// issued reconnect token, and an Ed25519 signature (produced internally
    /// with the omtc identity key) over the canonical AUTH_REPLY message —
    /// `canonical_auth_reply_message(sid, browser_ecdh, reply_ecdh, token)`.
    /// `user_pubkey_raw` parameter (#66 phase 4b binding fix per qwen Q14):
    /// the browser's user-intent signing pubkey, copied from
    /// `AuthBody.user_pubkey_raw`. Pass empty slice for pre-#66 browsers.
    /// The bytes are appended to the signed-data buffer so a compromised
    /// omts cannot substitute the user pubkey without breaking the
    /// existing browser identity signature. Empty input collapses the
    /// signed bytes back to the legacy 3-field layout, preserving
    /// backward compatibility with old browsers.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_auth_request(
        &self,
        session_id: &str,
        peer_ecdh_pub: &[u8],
        auth_method: &str,
        browser_pubkey_ssh: &str,
        browser_signature: &[u8],
        user_pubkey_raw: &[u8],
        pake_finish: &[u8],
        register_key: bool,
        auth_issued_at: u64,
        reconnect_mgr: &mut ReconnectTokenManager,
    ) -> Result<AuthResult, AuthError> {
        // 1. Validate auth method
        if auth_method != "ed25519" && auth_method != "password" {
            return Err(AuthError::UnsupportedAuthMethod(auth_method.to_string()));
        }

        // 2. Validate peer_ecdh_pub length
        if peer_ecdh_pub.len() != 32 {
            return Err(AuthError::InvalidAuthBody(format!(
                "ecdh_pub must be 32 bytes, got {}",
                peer_ecdh_pub.len()
            )));
        }

        // 3. Parse browser's public key from OpenSSH format
        let browser_pubkey = PublicKey::from_openssh(browser_pubkey_ssh)
            .map_err(|e| AuthError::InvalidPublicKey(e.to_string()))?;

        // 4. Extract Ed25519 public key data and convert to ed25519_dalek::VerifyingKey
        use ssh_key::public::KeyData;
        let verifying_key = match browser_pubkey.key_data() {
            KeyData::Ed25519(ed25519_pub) => {
                ed25519_dalek::VerifyingKey::from_bytes(&ed25519_pub.0)
                    .map_err(|e| AuthError::InvalidPublicKey(e.to_string()))?
            }
            _ => {
                return Err(AuthError::InvalidPublicKey(
                    "not an Ed25519 key".to_string(),
                ));
            }
        };

        // 5. Verify browser's signature over
        //    (auth_method_bytes || peer_ecdh_pub || session_id.as_bytes()
        //     || user_pubkey_raw)
        //
        // user_pubkey_raw is bound into the signed bytes so a compromised
        // omts cannot substitute it without breaking this signature
        // (qwen Q14 fix, #66 phase 4b). Empty user_pubkey_raw (pre-#66
        // browsers) collapses to the legacy 3-field layout; their existing
        // 3-field signature still verifies because appending zero bytes is
        // a no-op on the byte string.
        //
        // gitea#9: the password method extends the signed layout with the
        // password proof and the register_key flag —
        //     … || pake_finish || register_key_byte
        // so a compromised omts can neither transplant a finalization
        // between handshakes (it is inside the signature) nor flip
        // register_key false→true. The ed25519 layout is byte-identical to
        // before.
        let auth_method_bytes = auth_method.as_bytes();
        let mut signed_data = Vec::with_capacity(
            auth_method_bytes.len()
                + peer_ecdh_pub.len()
                + session_id.len()
                + user_pubkey_raw.len()
                + pake_finish.len()
                + 9,
        );
        signed_data.extend_from_slice(auth_method_bytes);
        signed_data.extend_from_slice(peer_ecdh_pub);
        signed_data.extend_from_slice(session_id.as_bytes());
        signed_data.extend_from_slice(user_pubkey_raw);
        if auth_method == "password" {
            // The finalization must be bound to the EXACT key being
            // authorized/registered — require user_pubkey_raw to be the raw
            // bytes of the (signature-checked) connection key, otherwise a
            // relay could keep the victim's KE3 but substitute its own
            // `pubkey` and re-sign (codex round-2 P1-1, carried over).
            if pake_finish.is_empty() || pake_finish.len() > crate::pake::MAX_PAKE_FIELD_LEN {
                return Err(AuthError::InvalidAuthBody(
                    "pake_finish required on the password path".into(),
                ));
            }
            if user_pubkey_raw.len() != 32 || user_pubkey_raw != verifying_key.as_bytes() {
                return Err(AuthError::InvalidAuthBody(
                    "user_pubkey_raw must equal the authenticated connection key on the password path"
                        .into(),
                ));
            }
            signed_data.extend_from_slice(pake_finish);
            signed_data.push(u8::from(register_key));
            signed_data.extend_from_slice(&auth_issued_at.to_be_bytes());
        }

        let sig_bytes: [u8; 64] = browser_signature
            .try_into()
            .map_err(|_| AuthError::SignatureVerificationFailed)?;
        let signature = ed25519_dalek::Signature::from_bytes(&sig_bytes);

        use ed25519_dalek::Verifier;
        verifying_key
            .verify(&signed_data, &signature)
            .map_err(|_| AuthError::SignatureVerificationFailed)?;

        // 6. Authorization. The standard path checks the browser's pubkey
        // fingerprint against authorized_keys. The password path (gitea#9
        // `omtc passwd`) verifies the device password instead — the
        // operator opt-in file `~/.omt/passwd` gates it, a per-handler
        // rate limiter dam brute force, and on success `register_key`
        // appends the (signature-proven) browser pubkey to authorized_keys
        // so subsequent connects take the standard path again.
        let fingerprint = browser_pubkey.fingerprint(HashAlg::Sha256);
        if auth_method == "password" {
            // gitea#25: the OPAQUE finalization verifies against the pending
            // login opened by the KE1 frame (context binding, frozen intent,
            // freshness window and the replay ledger all live inside
            // `pake_complete`). A password-path failure TERMINATES the auth
            // attempt here — it must never fall through to the ed25519
            // branch below.
            self.pake_complete(
                session_id,
                peer_ecdh_pub,
                pake_finish,
                register_key,
                auth_issued_at,
                verifying_key.as_bytes(),
                &browser_pubkey,
                &fingerprint,
            )?;
        } else {
            let authorized = self
                .authorized_keys
                .lock()
                .expect("authorized_keys mutex poisoned")
                .check(&fingerprint);
            if !authorized {
                return Err(AuthError::Unauthorized {
                    fingerprint: fingerprint.to_string(),
                });
            }
        }

        // 7. Generate our X25519 ephemeral keypair
        let our_secret = EphemeralSecret::random();
        let our_public = X25519PublicKey::from(&our_secret);

        // 8. Compute ECDH shared secret
        let peer_public: [u8; 32] = peer_ecdh_pub
            .try_into()
            .map_err(|_| AuthError::EcdhFailed)?;
        let peer_x25519 = X25519PublicKey::from(peer_public);
        let shared_secret = our_secret.diffie_hellman(&peer_x25519);

        // 9. Derive session key via HKDF-SHA256
        let session_key = derive_session_key(shared_secret.as_bytes(), session_id)?;

        // 10. Client's own fingerprint
        let reply_pubkey_fingerprint = self.pubkey_fingerprint();

        // 10.5. Issue the HMAC-bound reconnect token BEFORE signing, so step 11
        //       can cover it atomically. Prior shape (issue token after the
        //       handler returned) left a wire-level window in which the
        //       signature committed to an empty token — the bug closed here.
        //
        // issue #16 W3-03: record WHAT authorized the session, so a later
        // REKEY only re-checks authorized_keys for sessions that file vouched
        // for. A password login that did not register its key owes nothing to
        // authorized_keys — without this marker its rekeys would all be
        // refused as "revoked".
        let grant = if auth_method == "ed25519" || register_key {
            crate::e2e_crypto::SessionGrant::AuthorizedKeys
        } else {
            match self.authorization_of_ed25519_pubkey(verifying_key.as_bytes()) {
                crate::ssh_keys::KeyAuthorization::Listed => {
                    crate::e2e_crypto::SessionGrant::AuthorizedKeys
                }
                _ => crate::e2e_crypto::SessionGrant::Password,
            }
        };
        let reconnect_token = reconnect_mgr.issue_granted(
            session_id,
            &session_key,
            peer_ecdh_pub,
            &verifying_key,
            grant,
        );

        // 11. Sign canonical(domain ‖ sid ‖ browser_ecdh ‖ omtc_ecdh ‖ reconnect_token)
        //     with identity Ed25519. Closes issue #53.
        let seed = self.identity_private_seed();
        if seed.is_empty() {
            return Err(AuthError::NotEd25519);
        }
        let seed_arr: [u8; 32] = seed
            .as_slice()
            .try_into()
            .map_err(|_| AuthError::SigningFailed("identity seed is not 32 bytes".into()))?;
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed_arr);
        let browser_arr: [u8; 32] = peer_ecdh_pub
            .try_into()
            .map_err(|_| AuthError::EcdhFailed)?;
        let omtc_arr: [u8; 32] = our_public.to_bytes();
        let msg = omt_common::proto::canonical_auth_reply_message(
            session_id,
            &browser_arr,
            &omtc_arr,
            &reconnect_token,
        )
        .map_err(|e| AuthError::SigningFailed(format!("canonical message: {e}")))?;
        use ed25519_dalek::Signer;
        let ecdh_signature = signing.sign(&msg).to_bytes();
        // Zeroize the heap-allocated seed copy; seed_arr on the stack is [u8;32] Copy
        // and will be wiped on function return.
        use zeroize::Zeroize;
        let mut seed_scratch = seed;
        seed_scratch.zeroize();

        Ok(AuthResult {
            reply_ecdh_pub: our_public.as_bytes().to_vec(),
            reply_pubkey_fingerprint,
            session_key,
            browser_verifying_key: verifying_key,
            browser_ecdh_pub: peer_ecdh_pub.to_vec(),
            ecdh_signature,
            reconnect_token,
            grant,
        })
    }
}

/// Derive a 32-byte session key from ECDH shared secret via HKDF-SHA256.
///
/// HKDF-SHA256(ikm=shared_secret, salt="omt-v3-transport", info=session_id)
pub fn derive_session_key(shared_secret: &[u8], session_id: &str) -> Result<[u8; 32], AuthError> {
    derive_session_key_with_salt(shared_secret, session_id, HKDF_SALT)
}

pub(crate) fn derive_session_key_with_salt(
    shared_secret: &[u8],
    session_id: &str,
    salt: &[u8],
) -> Result<[u8; 32], AuthError> {
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, salt);
    let prk = salt.extract(shared_secret);

    // Custom KeyType for 32-byte output
    struct Key32;
    impl hkdf::KeyType for Key32 {
        fn len(&self) -> usize {
            32
        }
    }

    let info = [session_id.as_bytes()];
    let okm = prk
        .expand(&info, Key32)
        .map_err(|_| AuthError::HkdfFailed)?;
    let mut key = [0u8; 32];
    okm.fill(&mut key).map_err(|_| AuthError::HkdfFailed)?;
    Ok(key)
}

/// Verify browser's Ed25519 signature over `challenge || omtc_ecdh_pub || sid`.
///
/// This is the v3 anti-MITM binding: the signature commits to the OMTC's ECDH
/// public key, preventing the server from substituting its own key.
pub fn verify_auth_signature(
    verifying_key: &ed25519_dalek::VerifyingKey,
    challenge: &[u8],
    omtc_ecdh_pub: &[u8],
    sid: &[u8],
    signature_bytes: &[u8],
) -> Result<(), AuthError> {
    let sig = ed25519_dalek::Signature::from_bytes(
        signature_bytes
            .try_into()
            .map_err(|_| AuthError::SignatureVerificationFailed)?,
    );
    let mut msg = Vec::with_capacity(challenge.len() + omtc_ecdh_pub.len() + sid.len());
    msg.extend_from_slice(challenge);
    msg.extend_from_slice(omtc_ecdh_pub);
    msg.extend_from_slice(sid);
    verifying_key
        .verify_strict(&msg, &sig)
        .map_err(|_| AuthError::SignatureVerificationFailed)
}

const KEY_CONFIRM_INFO: &[u8] = b"omt-v3-key-confirm";

/// Compute key confirmation tag: `HMAC-SHA256(transport_key, "omt-v3-key-confirm")`.
pub fn compute_key_confirm(transport_key: &[u8; 32]) -> [u8; 32] {
    compute_key_confirm_with_label(transport_key, KEY_CONFIRM_INFO)
}

pub(crate) fn compute_key_confirm_with_label(transport_key: &[u8; 32], label: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    let mut mac = Hmac::<Sha256>::new_from_slice(transport_key).unwrap();
    mac.update(label);
    mac.finalize().into_bytes().into()
}

/// Constant-time verification of key confirmation tag.
pub fn verify_key_confirm(transport_key: &[u8; 32], confirm: &[u8]) -> bool {
    let expected = compute_key_confirm(transport_key);
    use subtle::ConstantTimeEq;
    expected.ct_eq(confirm).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;
    use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
    use ssh_key::public::Ed25519PublicKey;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Create test AuthHandler, browser signing key, browser pubkey SSH string, and TempDir.
    ///
    /// - Client identity key: seed [0x42; 32]
    /// - Browser identity key: seed [0xBB; 32]
    /// - Browser's public key is written to a temp authorized_keys file
    fn test_setup() -> (AuthHandler, ed25519_dalek::SigningKey, String, TempDir) {
        // Client identity key
        let client_seed = [0x42u8; 32];
        let client_signing = ed25519_dalek::SigningKey::from_bytes(&client_seed);
        let client_verifying = client_signing.verifying_key();
        let client_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(client_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&client_seed),
        };
        let client_private_key =
            PrivateKey::new(KeypairData::Ed25519(client_keypair), "client-key")
                .expect("create client private key");

        // Browser identity key
        let browser_seed = [0xBBu8; 32];
        let browser_signing = ed25519_dalek::SigningKey::from_bytes(&browser_seed);
        let browser_verifying = browser_signing.verifying_key();
        let browser_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(browser_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&browser_seed),
        };
        let browser_ssh_privkey =
            PrivateKey::new(KeypairData::Ed25519(browser_keypair), "browser-key")
                .expect("create browser private key");

        // Write browser's public key to temp authorized_keys file
        let tmp = TempDir::new().unwrap();
        let ak_path = tmp.path().join("authorized_keys");
        let browser_pubkey_line = browser_ssh_privkey
            .public_key()
            .to_openssh()
            .expect("encode browser pubkey");
        std::fs::write(&ak_path, format!("{}\n", browser_pubkey_line)).unwrap();

        let browser_pubkey_ssh = browser_pubkey_line;

        let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(ak_path)));
        let handler = AuthHandler::new(client_private_key, ak_cache);

        (handler, browser_signing, browser_pubkey_ssh, tmp)
    }

    /// Test-local helper: fresh ReconnectTokenManager with a 300s TTL (the
    /// TTL is irrelevant for auth.rs tests but matches production plumbing).
    fn test_reconnect_mgr() -> ReconnectTokenManager {
        ReconnectTokenManager::new(std::time::Duration::from_secs(300))
    }

    #[test]
    fn bootstrap_fingerprint_binds_auth_identity_and_commit() {
        let (handler, _browser, _browser_ssh, tmp) = test_setup();
        let path = tmp.path().join("bootstrap-commit");
        crate::bootstrap_commit::write_bootstrap_commit(&path, &[0, 1, 2, 3, 4, 5, 6, 7]).unwrap();
        let fingerprint = handler
            .bootstrap_fingerprint_at(&path)
            .unwrap()
            .expect("fingerprint present");
        let pubkey: [u8; 32] = handler.pubkey_raw().try_into().unwrap();
        assert_eq!(
            fingerprint,
            crate::bootstrap_commit::bootstrap_fingerprint(&pubkey, &[0, 1, 2, 3, 4, 5, 6, 7],)
        );
    }

    /// Helper: sign (auth_method || peer_ecdh_pub || session_id) with the browser key.
    fn browser_sign(
        browser_signing: &ed25519_dalek::SigningKey,
        peer_ecdh_pub: &[u8],
        session_id: &str,
    ) -> Vec<u8> {
        let auth_method = b"ed25519";
        let mut msg =
            Vec::with_capacity(auth_method.len() + peer_ecdh_pub.len() + session_id.len());
        msg.extend_from_slice(auth_method);
        msg.extend_from_slice(peer_ecdh_pub);
        msg.extend_from_slice(session_id.as_bytes());
        browser_signing.sign(&msg).to_bytes().to_vec()
    }

    #[test]
    fn auth_verifies_browser_signature_and_derives_key() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup();

        // Browser side: generate ECDH keypair
        let browser_secret = EphemeralSecret::random();
        let browser_public = X25519PublicKey::from(&browser_secret);
        let session_id = "test-session-happy";

        // Browser side: sign (peer_ecdh_pub || session_id)
        let sig = browser_sign(&browser_signing, browser_public.as_bytes(), session_id);

        // Client side: handle auth request
        let mut mgr = test_reconnect_mgr();
        let result = handler
            .handle_auth_request(
                session_id,
                browser_public.as_bytes(),
                "ed25519",
                &browser_pubkey_ssh,
                &sig,
                &[],   // user_pubkey_raw — empty in legacy test fixtures
                &[],   // password — legacy tests don't use password auth
                false, // register_key
                0,     // auth_issued_at
                &mut mgr,
            )
            .expect("auth should succeed");

        // Browser side: derive same shared secret
        let client_ecdh_pub: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();
        let client_x25519 = X25519PublicKey::from(client_ecdh_pub);
        let browser_shared = browser_secret.diffie_hellman(&client_x25519);

        // Browser side: derive session key
        let browser_key = derive_session_key(browser_shared.as_bytes(), session_id).unwrap();

        // Both sides should have the same key
        assert_eq!(result.session_key, browser_key);
    }

    #[test]
    fn auth_rejects_unauthorized_browser() {
        let (handler, _browser_signing, _browser_pubkey_ssh, _tmp) = test_setup();

        // Create a different browser key NOT in authorized_keys
        let other_seed = [0xCCu8; 32];
        let other_signing = ed25519_dalek::SigningKey::from_bytes(&other_seed);
        let other_verifying = other_signing.verifying_key();
        let other_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(other_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&other_seed),
        };
        let other_privkey = PrivateKey::new(KeypairData::Ed25519(other_keypair), "other-key")
            .expect("create other private key");
        let other_pubkey_ssh = other_privkey
            .public_key()
            .to_openssh()
            .expect("encode other pubkey");

        let browser_secret = EphemeralSecret::random();
        let browser_public = X25519PublicKey::from(&browser_secret);
        let session_id = "test-session-unauth";

        let sig = browser_sign(&other_signing, browser_public.as_bytes(), session_id);

        let mut mgr = test_reconnect_mgr();
        let result = handler.handle_auth_request(
            session_id,
            browser_public.as_bytes(),
            "ed25519",
            &other_pubkey_ssh,
            &sig,
            &[],
            &[],   // password — legacy tests don't use password auth
            false, // register_key
            0,     // auth_issued_at
            &mut mgr,
        );

        assert!(matches!(result, Err(AuthError::Unauthorized { .. })));
    }

    #[test]
    fn auth_rejects_bad_signature() {
        let (handler, _browser_signing, browser_pubkey_ssh, _tmp) = test_setup();

        let browser_secret = EphemeralSecret::random();
        let browser_public = X25519PublicKey::from(&browser_secret);
        let session_id = "test-session-badsig";

        // All-zeros signature
        let bad_sig = vec![0u8; 64];

        let mut mgr = test_reconnect_mgr();
        let result = handler.handle_auth_request(
            session_id,
            browser_public.as_bytes(),
            "ed25519",
            &browser_pubkey_ssh,
            &bad_sig,
            &[],
            &[],   // password — legacy tests don't use password auth
            false, // register_key
            0,     // auth_issued_at
            &mut mgr,
        );

        assert!(matches!(
            result,
            Err(AuthError::SignatureVerificationFailed)
        ));
    }

    #[test]
    fn auth_rejects_unsupported_method() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup();

        let browser_secret = EphemeralSecret::random();
        let browser_public = X25519PublicKey::from(&browser_secret);
        let session_id = "test-session-method";

        let sig = browser_sign(&browser_signing, browser_public.as_bytes(), session_id);

        let mut mgr = test_reconnect_mgr();
        let result = handler.handle_auth_request(
            session_id,
            browser_public.as_bytes(),
            "psk",
            &browser_pubkey_ssh,
            &sig,
            &[],
            &[],   // password — legacy tests don't use password auth
            false, // register_key
            0,     // auth_issued_at
            &mut mgr,
        );

        assert!(matches!(
            result,
            Err(AuthError::UnsupportedAuthMethod(ref m)) if m == "psk"
        ));
    }

    #[test]
    fn auth_rejects_invalid_ecdh_pub_length() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup();

        let session_id = "test-session-shortpub";
        let short_pub = [0u8; 16];
        let sig = browser_sign(&browser_signing, &short_pub, session_id);

        let mut mgr = test_reconnect_mgr();
        let result = handler.handle_auth_request(
            session_id,
            &short_pub,
            "ed25519",
            &browser_pubkey_ssh,
            &sig,
            &[],
            &[],   // password — legacy tests don't use password auth
            false, // register_key
            0,     // auth_issued_at
            &mut mgr,
        );

        assert!(result.is_err());
        // Should error on invalid ecdh pub length, not on signature
        assert!(matches!(result, Err(AuthError::InvalidAuthBody(_))));
    }

    #[test]
    fn derive_session_key_deterministic() {
        let secret = [0x55u8; 32];
        let k1 = derive_session_key(&secret, "session-1").unwrap();
        let k2 = derive_session_key(&secret, "session-1").unwrap();
        assert_eq!(k1, k2);
    }

    #[test]
    fn derive_session_key_different_sessions() {
        let secret = [0x55u8; 32];
        let k1 = derive_session_key(&secret, "session-1").unwrap();
        let k2 = derive_session_key(&secret, "session-2").unwrap();
        assert_ne!(k1, k2);
    }

    #[test]
    fn sender_id_increments() {
        let (mut handler, _browser_signing, _browser_pubkey_ssh, _tmp) = test_setup();
        assert_eq!(handler.next_sender_id(), 1);
        assert_eq!(handler.next_sender_id(), 2);
        assert_eq!(handler.next_sender_id(), 3);
    }

    /// Keep a test for the old unused authorized_keys path (PathBuf::from("/dev/null")) to ensure
    /// AuthHandler::new still compiles with that pattern in tests.
    #[test]
    fn auth_handler_new_with_devnull() {
        let seed = [0x42u8; 32];
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        let verifying = signing.verifying_key();
        let keypair = Ed25519Keypair {
            public: Ed25519PublicKey(verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&seed),
        };
        let private_key =
            PrivateKey::new(KeypairData::Ed25519(keypair), "test-key").expect("create private key");
        let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(PathBuf::from(
            "/dev/null",
        ))));
        let mut handler = AuthHandler::new(private_key, ak_cache);
        assert_eq!(handler.next_sender_id(), 1);
    }

    #[test]
    fn test_signature_must_bind_ecdh_pub_and_sid() {
        let browser_signing_key = ed25519_dalek::SigningKey::generate(&mut rand_core::OsRng);
        let challenge = [0xABu8; 32];
        let ecdh_pub = [0xCDu8; 32];
        let sid = b"session-123";

        // Correct: sign(challenge || ecdh_pub || sid) -> accepted
        let mut msg = Vec::new();
        msg.extend_from_slice(&challenge);
        msg.extend_from_slice(&ecdh_pub);
        msg.extend_from_slice(sid);
        let sig = browser_signing_key.sign(&msg);
        let verifying_key = browser_signing_key.verifying_key();
        assert!(
            verify_auth_signature(&verifying_key, &challenge, &ecdh_pub, sid, &sig.to_bytes())
                .is_ok()
        );

        // Old-style sign(challenge only) -> REJECTED
        let old_sig = browser_signing_key.sign(&challenge);
        assert!(
            verify_auth_signature(
                &verifying_key,
                &challenge,
                &ecdh_pub,
                sid,
                &old_sig.to_bytes()
            )
            .is_err()
        );

        // sign(challenge || ecdh_pub) without sid -> REJECTED
        let mut no_sid_msg = Vec::new();
        no_sid_msg.extend_from_slice(&challenge);
        no_sid_msg.extend_from_slice(&ecdh_pub);
        let no_sid_sig = browser_signing_key.sign(&no_sid_msg);
        assert!(
            verify_auth_signature(
                &verifying_key,
                &challenge,
                &ecdh_pub,
                sid,
                &no_sid_sig.to_bytes()
            )
            .is_err()
        );
    }

    #[test]
    fn test_key_confirm_detects_mitm() {
        let transport_key_real = [0x11u8; 32];
        let transport_key_mitm = [0x22u8; 32];
        let confirm = compute_key_confirm(&transport_key_real);
        assert!(verify_key_confirm(&transport_key_real, &confirm));
        assert!(!verify_key_confirm(&transport_key_mitm, &confirm));
    }

    #[test]
    fn test_key_confirm_rejects_single_bit_flip() {
        let transport_key = [0x11u8; 32];
        let correct_confirm = compute_key_confirm(&transport_key);
        let mut wrong_confirm = correct_confirm;
        wrong_confirm[0] ^= 0x01;
        assert!(!verify_key_confirm(&transport_key, &wrong_confirm));
        let mut inverted = correct_confirm;
        for byte in inverted.iter_mut() {
            *byte = !*byte;
        }
        assert!(!verify_key_confirm(&transport_key, &inverted));
    }

    #[test]
    fn identity_private_seed_returns_32_bytes_for_ed25519() {
        // §6.8 rev-2: TOFU code HMAC PRK is the 32-byte Ed25519 seed.
        let (handler, _, _, _tmp) = test_setup();
        let seed = handler.identity_private_seed();
        assert_eq!(seed.len(), 32, "Ed25519 seed should be 32 bytes");
        assert_eq!(seed, vec![0x42u8; 32]); // test_setup uses [0x42; 32]

        // Double-check: compute_tofu_code is deterministic with this seed.
        let c = omt_common::tofu_code::compute_tofu_code(
            &seed,
            b"0123456789abcdef",
            "ed25519:test",
            28333333,
        );
        assert!(c < 100_000_000);
    }

    // ---- zts-auth-signature (issue #53) ----
    //
    // Exercises: `AuthResult.ecdh_signature` is a valid Ed25519 signature over
    // `canonical_auth_reply_message(sid, browser_ecdh, reply_ecdh, reconnect_token)`,
    // and every one of those four fields must be covered (flipping any byte
    // breaks verification).

    /// Run a happy-path handshake with the supplied sid and return
    /// (AuthResult, browser_ecdh_pub_32). The reconnect token is now issued
    /// internally by `handle_auth_request` and surfaced via
    /// `AuthResult.reconnect_token`. The omtc verifying key is derived from
    /// the hard-coded `[0x42; 32]` seed in `test_setup`.
    fn run_happy_auth(session_id: &str) -> (AuthResult, [u8; 32]) {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup();
        let browser_secret = EphemeralSecret::random();
        let browser_public = X25519PublicKey::from(&browser_secret);
        let browser_ecdh: [u8; 32] = *browser_public.as_bytes();
        let sig = browser_sign(&browser_signing, &browser_ecdh, session_id);

        let mut mgr = test_reconnect_mgr();
        let result = handler
            .handle_auth_request(
                session_id,
                &browser_ecdh,
                "ed25519",
                &browser_pubkey_ssh,
                &sig,
                &[],   // user_pubkey_raw — empty in legacy test fixtures
                &[],   // password — legacy tests don't use password auth
                false, // register_key
                0,     // auth_issued_at
                &mut mgr,
            )
            .expect("zts-auth happy-path handshake should succeed");
        (result, browser_ecdh)
    }

    /// Omtc's Ed25519 verifying key, derived from the `[0x42; 32]` seed
    /// `test_setup` plants into the identity key.
    fn omtc_verifying_key() -> ed25519_dalek::VerifyingKey {
        let seed = [0x42u8; 32];
        ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key()
    }

    fn signature_from(result: &AuthResult) -> ed25519_dalek::Signature {
        ed25519_dalek::Signature::from_bytes(&result.ecdh_signature)
    }

    #[test]
    fn zts_auth_sig_binds_browser_ecdh() {
        use ed25519_dalek::Verifier;
        let sid = "zts-bind-browser";
        let (result, browser_ecdh) = run_happy_auth(sid);
        let token = result.reconnect_token;

        let omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();

        // Flip one byte of browser_ecdh and rebuild canonical message M'.
        let mut tampered = browser_ecdh;
        tampered[0] ^= 0x01;
        let m_prime =
            omt_common::proto::canonical_auth_reply_message(sid, &tampered, &omtc_ecdh, &token)
                .unwrap();

        let vk = omtc_verifying_key();
        assert!(
            vk.verify(&m_prime, &signature_from(&result)).is_err(),
            "signature must not verify against M' with flipped browser_ecdh"
        );
    }

    #[test]
    fn zts_auth_sig_binds_omtc_ecdh() {
        use ed25519_dalek::Verifier;
        let sid = "zts-bind-omtc";
        let (result, browser_ecdh) = run_happy_auth(sid);
        let token = result.reconnect_token;

        let mut omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();
        omtc_ecdh[0] ^= 0x01;

        let m_prime =
            omt_common::proto::canonical_auth_reply_message(sid, &browser_ecdh, &omtc_ecdh, &token)
                .unwrap();

        let vk = omtc_verifying_key();
        assert!(
            vk.verify(&m_prime, &signature_from(&result)).is_err(),
            "signature must not verify against M' with flipped omtc_ecdh"
        );
    }

    #[test]
    fn zts_auth_sig_binds_sid() {
        use ed25519_dalek::Verifier;
        let sid = "zts-bind-sid";
        let (result, browser_ecdh) = run_happy_auth(sid);
        let token = result.reconnect_token;

        let omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();

        // Flip the final char of sid to produce M'.
        let tampered_sid = "zts-bind-siD";
        let m_prime = omt_common::proto::canonical_auth_reply_message(
            tampered_sid,
            &browser_ecdh,
            &omtc_ecdh,
            &token,
        )
        .unwrap();

        let vk = omtc_verifying_key();
        assert!(
            vk.verify(&m_prime, &signature_from(&result)).is_err(),
            "signature must not verify against M' with modified sid"
        );
    }

    #[test]
    fn zts_auth_sig_binds_reconnect_token() {
        // Closes qwen plan review M2: AUTH_REPLY reconnect_token must be covered by the signature.
        //
        // Token is now HMAC-derived inside handle_auth_request, so we can't
        // feed a known value in — instead, pull the token out of AuthResult
        // and flip a byte locally; canonical(.., flipped) must not verify.
        use ed25519_dalek::Verifier;
        let sid = "zts-bind-rtok";
        let (result, browser_ecdh) = run_happy_auth(sid);

        let omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();

        let mut tampered_token = result.reconnect_token;
        tampered_token[0] ^= 0x01;
        let m_b = omt_common::proto::canonical_auth_reply_message(
            sid,
            &browser_ecdh,
            &omtc_ecdh,
            &tampered_token,
        )
        .unwrap();

        let vk = omtc_verifying_key();
        assert!(
            vk.verify(&m_b, &signature_from(&result)).is_err(),
            "signature must not verify against M_b with flipped reconnect_token"
        );
    }

    #[test]
    fn zts_auth_sig_uses_identity_key() {
        use ed25519_dalek::Verifier;
        let sid = "zts-identity-key";
        let (result, browser_ecdh) = run_happy_auth(sid);
        let token = result.reconnect_token;

        let omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();
        let msg =
            omt_common::proto::canonical_auth_reply_message(sid, &browser_ecdh, &omtc_ecdh, &token)
                .unwrap();

        // Wrong verifying key (from [0x43; 32] seed) — must fail.
        let wrong_vk = ed25519_dalek::SigningKey::from_bytes(&[0x43u8; 32]).verifying_key();
        assert!(
            wrong_vk.verify(&msg, &signature_from(&result)).is_err(),
            "signature must not verify under a non-identity Ed25519 key"
        );

        // Correct verifying key (from [0x42; 32] seed) — must pass.
        let correct_vk = omtc_verifying_key();
        correct_vk
            .verify(&msg, &signature_from(&result))
            .expect("signature must verify under the omtc identity key");
    }

    #[test]
    fn zts_auth_result_sig_populated_on_success() {
        let (result, _browser_ecdh) = run_happy_auth("zts-populated");
        assert_eq!(result.ecdh_signature.len(), 64);
        assert!(
            !result.ecdh_signature.iter().all(|&b| b == 0),
            "ecdh_signature must not be all-zeros on success"
        );
    }

    // ---- password path (gitea#9 `omtc passwd`) ----

    /// Password-path setup: like [`test_setup`] but the browser pubkey is
    /// NOT in authorized_keys (an unrelated/empty file is there instead),
    /// and the key store lives in the tempdir — derived from `password` when
    /// given, absent when `None` (feature off).
    fn test_setup_password(
        password: Option<&str>,
    ) -> (AuthHandler, ed25519_dalek::SigningKey, String, TempDir) {
        let client_seed = [0x42u8; 32];
        let client_signing = ed25519_dalek::SigningKey::from_bytes(&client_seed);
        let client_verifying = client_signing.verifying_key();
        let client_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(client_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&client_seed),
        };
        let client_private_key =
            PrivateKey::new(KeypairData::Ed25519(client_keypair), "client-key")
                .expect("create client private key");

        let browser_seed = [0xBBu8; 32];
        let browser_signing = ed25519_dalek::SigningKey::from_bytes(&browser_seed);
        let browser_verifying = browser_signing.verifying_key();
        let browser_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(browser_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&browser_seed),
        };
        let browser_ssh_privkey =
            PrivateKey::new(KeypairData::Ed25519(browser_keypair), "browser-key")
                .expect("create browser private key");
        let browser_pubkey_ssh = browser_ssh_privkey
            .public_key()
            .to_openssh()
            .expect("encode browser pubkey");

        let tmp = TempDir::new().unwrap();
        let ak_path = tmp.path().join("authorized_keys");
        std::fs::write(&ak_path, "").unwrap();

        let passwd_path = tmp.path().join(".omt").join("passwd");
        let setup_path = tmp.path().join(".omt").join("pake-setup");
        if let Some(pw) = password {
            let mut pw = pw.to_string();
            let device_id = client_private_key
                .public_key()
                .key_data()
                .ed25519()
                .map(|ed| ed.0.to_vec())
                .unwrap_or_default();
            crate::pake::set_password_at(&setup_path, &passwd_path, &device_id, &mut pw).unwrap();
        }

        let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(ak_path)));
        let handler = AuthHandler::with_passwd_path(client_private_key, ak_cache, passwd_path);
        (handler, browser_signing, browser_pubkey_ssh, tmp)
    }

    /// Timestamp helper: now in unix seconds.
    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// PAKE client login state for the in-test browser role (the wasm build
    /// replays the same math in production).
    type TestClientLogin = opaque_ke::ClientLogin<crate::pake::OmtPake>;

    /// Signature over the password-method signed layout:
    /// ('password' || ecdh || sid || user_pubkey_raw || proof ||
    ///  register_key_byte || issued_at_be8).
    fn password_sign(
        browser_signing: &ed25519_dalek::SigningKey,
        peer_ecdh_pub: &[u8],
        session_id: &str,
        user_pubkey_raw: &[u8],
        proof: &[u8],
        register_key: bool,
        issued_at: u64,
    ) -> Vec<u8> {
        let mut msg = Vec::new();
        msg.extend_from_slice(b"password");
        msg.extend_from_slice(peer_ecdh_pub);
        msg.extend_from_slice(session_id.as_bytes());
        msg.extend_from_slice(user_pubkey_raw);
        msg.extend_from_slice(proof);
        msg.push(u8::from(register_key));
        msg.extend_from_slice(&issued_at.to_be_bytes());
        browser_signing.sign(&msg).to_bytes().to_vec()
    }

    /// A fully-built password-method AUTH exchange (client side), so tests
    /// can replay the KE3 verbatim. `state` advances to the finalization
    /// once `submit` has collected KE2.
    struct PasswordRequest {
        sid: String,
        ecdh: [u8; 32],
        pubkey_ssh: String,
        user_pk: [u8; 32],
        state: Option<TestClientLogin>,
        ke1: Vec<u8>,
        finish: Vec<u8>,
        register_key: bool,
        issued_at: u64,
        signature: Vec<u8>,
    }

    /// Start a legitimate login for `browser_signing` (its raw pubkey is
    /// bound as user_pubkey_raw, per the round-2 P1-1 requirement).
    fn build_password_request(
        _browser_signing: &ed25519_dalek::SigningKey,
        browser_pubkey_ssh: &str,
        sid: &str,
        password: &str,
        register_key: bool,
        issued_at: u64,
    ) -> PasswordRequest {
        let secret = EphemeralSecret::random();
        let ecdh: [u8; 32] = *X25519PublicKey::from(&secret).as_bytes();
        let start = TestClientLogin::start(&mut rand_core::OsRng, password.as_bytes())
            .expect("client login start");
        let ke1 = start.message.serialize().to_vec();
        PasswordRequest {
            sid: sid.to_string(),
            ecdh,
            pubkey_ssh: browser_pubkey_ssh.to_string(),
            user_pk: [0u8; 32], // filled by submit (needs the signing key)
            state: Some(start.state),
            ke1,
            finish: Vec::new(),
            register_key,
            issued_at,
            signature: Vec::new(),
        }
    }

    /// Submit only the KE3 (used by replay/tamper tests that need to resend
    /// or mutate recorded bytes).
    fn submit_finish(
        handler: &AuthHandler,
        req: &PasswordRequest,
    ) -> Result<AuthResult, AuthError> {
        let mut mgr = test_reconnect_mgr();
        submit_finish_with_mgr(handler, req, &mut mgr)
    }

    fn submit_finish_with_mgr(
        handler: &AuthHandler,
        req: &PasswordRequest,
        mgr: &mut ReconnectTokenManager,
    ) -> Result<AuthResult, AuthError> {
        handler.handle_auth_request(
            &req.sid,
            &req.ecdh,
            "password",
            &req.pubkey_ssh,
            &req.signature,
            &req.user_pk,
            &req.finish,
            req.register_key,
            req.issued_at,
            mgr,
        )
    }

    /// Drive the full three-frame exchange against `handler`: KE1 → KE2 →
    /// (client finalization) → KE3 through `handle_auth_request`.
    fn submit_password_request(
        handler: &AuthHandler,
        browser_signing: &ed25519_dalek::SigningKey,
        req: &mut PasswordRequest,
        password: &str,
    ) -> Result<AuthResult, AuthError> {
        let mut mgr = test_reconnect_mgr();
        submit_password_request_into(handler, browser_signing, req, password, &mut mgr)
    }

    /// [`submit_password_request`] issuing the token into a caller-owned
    /// manager, so a test can inspect what was recorded for the session.
    fn submit_password_request_into(
        handler: &AuthHandler,
        browser_signing: &ed25519_dalek::SigningKey,
        req: &mut PasswordRequest,
        password: &str,
        mgr: &mut ReconnectTokenManager,
    ) -> Result<AuthResult, AuthError> {
        let user_pk: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        req.user_pk = user_pk;
        let ke2 = handler.pake_begin(
            &req.sid,
            &req.ecdh,
            &req.ke1,
            req.register_key,
            req.issued_at,
            &user_pk,
        )?;
        let state = req.state.take().expect("state consumed once");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &user_pk,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                password.as_bytes(),
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2)
                    .expect("ke2 decode"),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .map_err(|_| AuthError::PasswordRejected)?;
        req.finish = finish.message.serialize().to_vec();
        req.signature = password_sign(
            browser_signing,
            &req.ecdh,
            &req.sid,
            &user_pk,
            &req.finish,
            req.register_key,
            req.issued_at,
        );
        submit_finish_with_mgr(handler, req, mgr)
    }

    /// issue #16 W3-03: the reconnect token records WHAT authorized the
    /// session, because a REKEY may only re-check authorized_keys for
    /// sessions that file vouched for. A password login that did not
    /// register its key is legitimately absent from the file.
    #[test]
    fn reconnect_token_records_what_authorized_the_session() {
        use crate::e2e_crypto::SessionGrant;
        use ed25519_dalek::Signer;

        let grant = |mgr: &mut ReconnectTokenManager,
                     signing: &ed25519_dalek::SigningKey,
                     sid: &str,
                     token: &[u8; 32]| {
            let nonce = [0x44; 32];
            let message = [token.as_slice(), &nonce, sid.as_bytes()].concat();
            let signature = signing.sign(&message);
            mgr.verify_rekey(sid, token, &nonce, &signature.to_bytes())
                .unwrap()
                .grant
        };

        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        let grant_after_password_login = |sid: &str, register_key: bool| {
            let mut mgr = test_reconnect_mgr();
            let mut req = build_password_request(
                &browser_signing,
                &browser_pubkey_ssh,
                sid,
                "device-password-9",
                register_key,
                now_secs(),
            );
            let result = submit_password_request_into(
                &handler,
                &browser_signing,
                &mut req,
                "device-password-9",
                &mut mgr,
            )
            .expect("correct password authorizes");
            grant(&mut mgr, &browser_signing, sid, &result.reconnect_token)
        };
        assert_eq!(
            grant_after_password_login("pw-grant-unregistered", false),
            SessionGrant::Password,
            "an unregistered password login owes nothing to authorized_keys"
        );
        assert_eq!(
            grant_after_password_login("pw-grant-registered", true),
            SessionGrant::AuthorizedKeys,
            "a registered key can be revoked from authorized_keys"
        );

        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup();
        let secret = EphemeralSecret::random();
        let public = X25519PublicKey::from(&secret);
        let sig = browser_sign(&browser_signing, public.as_bytes(), "ed-grant");
        let mut mgr = test_reconnect_mgr();
        let result = handler
            .handle_auth_request(
                "ed-grant",
                public.as_bytes(),
                "ed25519",
                &browser_pubkey_ssh,
                &sig,
                &[],
                b"",
                false,
                0,
                &mut mgr,
            )
            .expect("listed key authorizes");
        assert_eq!(
            grant(
                &mut mgr,
                &browser_signing,
                "ed-grant",
                &result.reconnect_token
            ),
            SessionGrant::AuthorizedKeys
        );
    }

    fn submit_password_auth(
        handler: &AuthHandler,
        browser_signing: &ed25519_dalek::SigningKey,
        browser_pubkey_ssh: &str,
        sid: &str,
        password: &str,
        register_key: bool,
    ) -> Result<AuthResult, AuthError> {
        let mut req = build_password_request(
            browser_signing,
            browser_pubkey_ssh,
            sid,
            password,
            register_key,
            now_secs(),
        );
        submit_password_request(handler, browser_signing, &mut req, password)
    }

    #[test]
    fn password_auth_disabled_rejected() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) = test_setup_password(None);
        let result = submit_password_auth(
            &handler,
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-off",
            "device-password-9",
            false,
        );
        assert!(
            matches!(result, Err(AuthError::PasswordDisabled)),
            "no store file must mean PasswordDisabled"
        );
    }

    #[test]
    fn password_auth_happy_path_registers_key() {
        let (handler, browser_signing, browser_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let result = submit_password_auth(
            &handler,
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-happy",
            "device-password-9",
            true,
        );
        assert!(result.is_ok(), "correct proof must authorize");

        // register_key appended the browser pubkey to authorized_keys, so the
        // NEXT connect takes the standard ed25519 path without the password.
        let raw: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        assert!(handler.is_ed25519_pubkey_authorized(&raw));
        let ak_raw = std::fs::read_to_string(tmp.path().join("authorized_keys")).unwrap();
        assert!(
            ak_raw.contains(&browser_pubkey_ssh),
            "authorized_keys must now contain the browser key"
        );

        // And the standard path does in fact accept it now.
        let secret = EphemeralSecret::random();
        let public = X25519PublicKey::from(&secret);
        let sig = browser_sign(&browser_signing, public.as_bytes(), "pw-happy-ed");
        let mut mgr = test_reconnect_mgr();
        let result2 = handler.handle_auth_request(
            "pw-happy-ed",
            public.as_bytes(),
            "ed25519",
            &browser_pubkey_ssh,
            &sig,
            &[],
            b"",
            false,
            0,
            &mut mgr,
        );
        assert!(result2.is_ok(), "registered key must pass ed25519 path");
    }

    #[test]
    fn password_auth_wrong_proof_then_rate_limited() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        // A self-consistent request built from the WRONG password: valid
        // signature, valid shape, but the HMAC doesn't match the stored K.
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-wrong",
            "wrong-pass-1",
            false,
            now_secs(),
        );
        let result = submit_password_request(&handler, &browser_signing, &mut req, "wrong-pass-1");
        assert!(
            matches!(result, Err(AuthError::PasswordRejected)),
            "wrong password must be rejected"
        );

        // The dam is engaged: even a CORRECT password is refused for a while.
        let mut good = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-wrong",
            "device-password-9",
            false,
            now_secs(),
        );
        let result =
            submit_password_request(&handler, &browser_signing, &mut good, "device-password-9");
        assert!(
            matches!(result, Err(AuthError::RateLimited { .. })),
            "second attempt must hit the rate limiter"
        );
    }

    #[test]
    fn password_auth_still_requires_valid_signature() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-badsig",
            "device-password-9",
            false,
            now_secs(),
        );
        // Drive KE1/KE2/client-finish first (that fills the signature), then
        // corrupt it and submit the recorded KE3: verification must fail
        // before any authorization runs.
        let ke2 = handler
            .pake_begin(
                &req.sid,
                &req.ecdh,
                &req.ke1,
                req.register_key,
                req.issued_at,
                &{
                    let mut pk = [0u8; 32];
                    pk.copy_from_slice(browser_signing.verifying_key().as_bytes());
                    pk
                },
            )
            .expect("begin");
        let state = req.state.take().expect("state");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let user_pk: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &user_pk,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                b"device-password-9",
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .expect("finish");
        req.finish = finish.message.serialize().to_vec();
        req.user_pk = user_pk;
        req.signature = password_sign(
            &browser_signing,
            &req.ecdh,
            &req.sid,
            &user_pk,
            &req.finish,
            req.register_key,
            req.issued_at,
        );
        req.signature[3] ^= 0x04;
        let result = submit_finish(&handler, &req);
        assert!(
            matches!(result, Err(AuthError::SignatureVerificationFailed)),
            "a bogus signature must fail before any proof check"
        );
    }

    #[test]
    fn password_auth_rejects_register_key_tampering() {
        // Round-1 finding #2 regression: a proof computed for
        // register_key=false must not be accepted with the flag flipped to
        // true — both the signature layout and the HMAC transcript cover the
        // flag byte, so the tampered request fails signature verification.
        let (handler, browser_signing, browser_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-tamper",
            "device-password-9",
            false,
            now_secs(),
        );
        // Drive everything for register_key=false, then flip the wire flag:
        // the frozen intent mismatch must refuse the authorization.
        submit_password_request(&handler, &browser_signing, &mut req, "device-password-9")
            .expect("first use with register_key=false succeeds");
        // A fresh exchange with the flag flipped on the KE3 frame only.
        let mut req2 = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-tamper2",
            "device-password-9",
            false,
            now_secs(),
        );
        let _ = submit_password_request(&handler, &browser_signing, &mut req2, "device-password-9");
        req2.register_key = true;
        let result = submit_finish(&handler, &req2);
        assert!(result.is_err(), "tampered register_key must not authorize");
        let ak_raw = std::fs::read_to_string(tmp.path().join("authorized_keys")).unwrap();
        assert!(
            !ak_raw.contains(&browser_pubkey_ssh),
            "authorized_keys must remain untouched by a tampered request"
        );
    }

    #[test]
    fn password_auth_rejects_pubkey_substitution_attack() {
        // Round-2 P1-1 regression: an omts keeps the victim's proof and
        // user_pubkey_raw but swaps in its OWN connection key, re-signing
        // with its own identity. The user_pubkey_raw binding must reject
        // this before any side effect.
        let (handler, victim_signing, _victim_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let victim_raw: [u8; 32] = *victim_signing.verifying_key().as_bytes();

        // Attacker identity (its own ed25519 keypair, SSH-encoded).
        let attacker_seed = [0xCCu8; 32];
        let attacker_signing = ed25519_dalek::SigningKey::from_bytes(&attacker_seed);
        let attacker_verifying = attacker_signing.verifying_key();
        let attacker_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(attacker_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&attacker_seed),
        };
        let attacker_priv = PrivateKey::new(KeypairData::Ed25519(attacker_keypair), "attacker")
            .expect("attacker key");
        let attacker_ssh = attacker_priv.public_key().to_openssh().unwrap();

        // PAKE shape: the victim completes a legitimate login (KE1/KE2/KE3
        // with the right password); the relay then swaps the frame's
        // `pubkey` for the attacker's and re-signs with the attacker's key.
        // The user_pubkey_raw binding rejects this before any side effect.
        let mut req = build_password_request(
            &victim_signing,
            &_victim_pubkey_ssh,
            "pw-subst",
            "device-password-9",
            true,
            now_secs(),
        );
        let ke2 = handler
            .pake_begin(
                &req.sid,
                &req.ecdh,
                &req.ke1,
                req.register_key,
                req.issued_at,
                &victim_raw,
            )
            .expect("begin");
        let state = req.state.take().expect("state");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &victim_raw,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                b"device-password-9",
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .expect("finish");
        req.finish = finish.message.serialize().to_vec();
        req.user_pk = victim_raw;
        req.signature = password_sign(
            &attacker_signing,
            &req.ecdh,
            &req.sid,
            &victim_raw,
            &req.finish,
            true,
            req.issued_at,
        );
        req.pubkey_ssh = attacker_ssh.clone();
        let result = submit_finish(&handler, &req);
        assert!(
            matches!(result, Err(AuthError::InvalidAuthBody(_))),
            "pubkey substitution must be rejected by the raw-key binding"
        );
        let ak_raw = std::fs::read_to_string(tmp.path().join("authorized_keys")).unwrap();
        assert!(
            !ak_raw.contains(&attacker_ssh),
            "the attacker key must never reach authorized_keys"
        );
    }

    #[test]
    fn password_auth_rejects_verbatim_replay_of_registration() {
        // Round-2 P1-2 regression: the same recorded bytes must not
        // re-register after a successful first submission (the operator
        // removed the key; the relay resubmits).
        let (handler, browser_signing, browser_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-replay",
            "device-password-9",
            true,
            now_secs(),
        );
        assert!(
            submit_password_request(&handler, &browser_signing, &mut req, "device-password-9")
                .is_ok(),
            "first use ok"
        );
        let raw: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        assert!(handler.is_ed25519_pubkey_authorized(&raw));

        // Operator revokes the key; the relay resubmits the recorded KE3.
        let ak_path = tmp.path().join("authorized_keys");
        std::fs::write(&ak_path, "").unwrap();
        let result = submit_finish(&handler, &req);
        assert!(
            matches!(result, Err(AuthError::PasswordRejected)),
            "verbatim replay must be rejected"
        );
        let ak_raw = std::fs::read_to_string(&ak_path).unwrap();
        assert!(
            !ak_raw.contains(&browser_pubkey_ssh),
            "the revoked key must NOT be re-added by the replay"
        );
    }

    #[test]
    fn password_auth_replay_survives_omtc_restart() {
        // Round-3: the consumed-transcript ledger is persisted next to the
        // key store, so restarting omtc (a fresh AuthHandler) must NOT let a
        // recorded registration re-add a revoked key within the window.
        let (handler1, browser_signing, browser_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-restart",
            "device-password-9",
            true,
            now_secs(),
        );
        assert!(
            submit_password_request(&handler1, &browser_signing, &mut req, "device-password-9")
                .is_ok(),
            "first use ok"
        );

        // Operator revokes; omtc restarts (new handler, same store files).
        let ak_path = tmp.path().join("authorized_keys");
        std::fs::write(&ak_path, "").unwrap();
        assert!(
            tmp.path().join(".omt").join("passwd.used").exists(),
            "the ledger file must live next to the key store"
        );
        let handler2 = {
            let client_seed = [0x42u8; 32];
            let client_signing = ed25519_dalek::SigningKey::from_bytes(&client_seed);
            let client_verifying = client_signing.verifying_key();
            let client_keypair = Ed25519Keypair {
                public: Ed25519PublicKey(client_verifying.to_bytes()),
                private: Ed25519PrivateKey::from_bytes(&client_seed),
            };
            let client_private_key =
                PrivateKey::new(KeypairData::Ed25519(client_keypair), "client-key")
                    .expect("client key");
            let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(ak_path.clone())));
            AuthHandler::with_passwd_path(
                client_private_key,
                ak_cache,
                tmp.path().join(".omt").join("passwd"),
            )
        };
        let result = submit_finish(&handler2, &req);
        assert!(
            matches!(result, Err(AuthError::PasswordRejected)),
            "replay after restart must be rejected (no pending login; the persisted ledger backs it up)"
        );
        let ak_raw = std::fs::read_to_string(&ak_path).unwrap();
        assert!(
            !ak_raw.contains(&browser_pubkey_ssh),
            "the revoked key must NOT come back after a restart"
        );
    }

    /// codex r1 P1-1: a relay that swaps BOTH `pubkey` and `user_pubkey_raw`
    /// for the attacker's and re-signs must NOT turn the victim's PAKE login
    /// into registering the attacker's long-term key — the frozen KE1 key
    /// identity is checked against the signature-verified key of the KE3.
    #[test]
    fn password_auth_rejects_dual_pubkey_substitution() {
        let (handler, victim_signing, victim_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let victim_raw: [u8; 32] = *victim_signing.verifying_key().as_bytes();

        let attacker_seed = [0xEEu8; 32];
        let attacker_signing = ed25519_dalek::SigningKey::from_bytes(&attacker_seed);
        let attacker_verifying = attacker_signing.verifying_key();
        let attacker_keypair = Ed25519Keypair {
            public: Ed25519PublicKey(attacker_verifying.to_bytes()),
            private: Ed25519PrivateKey::from_bytes(&attacker_seed),
        };
        let attacker_priv = PrivateKey::new(KeypairData::Ed25519(attacker_keypair), "attacker")
            .expect("attacker key");
        let attacker_ssh = attacker_priv.public_key().to_openssh().unwrap();

        // Victim completes KE1/KE2/client-finish for register_key=true.
        let mut req = build_password_request(
            &victim_signing,
            &victim_pubkey_ssh,
            "pw-dual",
            "device-password-9",
            true,
            now_secs(),
        );
        let ke2 = handler
            .pake_begin(
                &req.sid,
                &req.ecdh,
                &req.ke1,
                req.register_key,
                req.issued_at,
                &victim_raw,
            )
            .expect("begin");
        let state = req.state.take().expect("state");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &victim_raw,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                b"device-password-9",
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .expect("finish");
        req.finish = finish.message.serialize().to_vec();
        req.user_pk = victim_raw;
        req.signature = password_sign(
            &attacker_signing,
            &req.ecdh,
            &req.sid,
            &victim_raw,
            &req.finish,
            true,
            req.issued_at,
        );
        // The attacker swaps in its own SSH pubkey AND raw key — but the raw
        // key must equal the signature key, so an honest re-sign uses the
        // attacker raw bytes everywhere. The frozen KE1 identity (victim)
        // then disagrees and the registration is refused.
        let attacker_raw: [u8; 32] = *attacker_verifying.as_bytes();
        req.user_pk = attacker_raw;
        req.pubkey_ssh = attacker_ssh.clone();
        req.signature = password_sign(
            &attacker_signing,
            &req.ecdh,
            &req.sid,
            &attacker_raw,
            &req.finish,
            true,
            req.issued_at,
        );
        let result = submit_finish(&handler, &req);
        assert!(result.is_err(), "dual-pubkey substitution must be refused");
        let ak_raw = std::fs::read_to_string(tmp.path().join("authorized_keys")).unwrap();
        assert!(
            !ak_raw.contains(&attacker_ssh),
            "the attacker key must never reach authorized_keys"
        );
    }

    /// codex r1 P1-2: forged finalizations without an admitted pending login
    /// must NOT pump the device-wide backoff — a correct login right after a
    /// burst of them still goes through.
    #[test]
    fn password_auth_unadmitted_ke3_does_not_pump_backoff() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        // Ten forged KE3s, never preceded by a KE1.
        for i in 0..10 {
            let mut req = build_password_request(
                &browser_signing,
                &browser_pubkey_ssh,
                &format!("pw-forged-{i}"),
                "device-password-9",
                false,
                now_secs(),
            );
            req.finish = vec![7u8; 64]; // arbitrary garbage
            req.user_pk = *browser_signing.verifying_key().as_bytes();
            req.signature = password_sign(
                &browser_signing,
                &req.ecdh,
                &req.sid,
                &req.user_pk,
                &req.finish,
                false,
                req.issued_at,
            );
            assert!(submit_finish(&handler, &req).is_err());
        }
        // A legitimate login immediately after must NOT be rate-limited.
        let mut good = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-after-forged",
            "device-password-9",
            false,
            now_secs(),
        );
        let result =
            submit_password_request(&handler, &browser_signing, &mut good, "device-password-9");
        assert!(
            result.is_ok(),
            "a legitimate login must go THROUGH right after the forged burst"
        );
    }

    /// codex r1 P1-3: re-enrolling the password between KE1 and KE3 revokes
    /// the in-flight login — the OLD password must not complete afterwards.
    #[test]
    fn password_auth_reenroll_revokes_inflight_login() {
        let (handler, browser_signing, browser_pubkey_ssh, tmp) =
            test_setup_password(Some("device-password-9"));
        let user_pk: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-reenroll",
            "device-password-9",
            true,
            now_secs(),
        );
        let ke2 = handler
            .pake_begin(
                &req.sid,
                &req.ecdh,
                &req.ke1,
                req.register_key,
                req.issued_at,
                &user_pk,
            )
            .expect("begin");
        let state = req.state.take().expect("state");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &user_pk,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                b"device-password-9",
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .expect("finish");
        req.finish = finish.message.serialize().to_vec();
        req.user_pk = user_pk;
        req.signature = password_sign(
            &browser_signing,
            &req.ecdh,
            &req.sid,
            &user_pk,
            &req.finish,
            req.register_key,
            req.issued_at,
        );
        // The operator re-enrolls with a NEW password before the KE3 lands.
        let setup_path = tmp.path().join(".omt").join("pake-setup");
        let passwd_path = tmp.path().join(".omt").join("passwd");
        let mut new_pw = "rotated-password-9".to_string();
        crate::pake::set_password_at(&setup_path, &passwd_path, &device_id, &mut new_pw).unwrap();
        // The old-password KE3 must now be refused and register nothing.
        let result = submit_finish(&handler, &req);
        assert!(result.is_err(), "old-password KE3 must die after re-enroll");
        let ak_raw = std::fs::read_to_string(tmp.path().join("authorized_keys")).unwrap();
        assert!(
            !ak_raw.contains(&browser_pubkey_ssh),
            "no key may be registered by a revoked in-flight login"
        );
    }

    #[test]
    fn password_auth_rejects_stale_requests() {
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-stale",
            "device-password-9",
            true,
            now_secs() - 3600,
        );
        let result =
            submit_password_request(&handler, &browser_signing, &mut req, "device-password-9");
        assert!(
            matches!(result, Err(AuthError::PasswordStale)),
            "a request outside the freshness window must be rejected"
        );
    }

    #[test]
    fn password_auth_proof_not_replayable_across_handshakes() {
        // A KE3 recorded on sid A (attacker plays omts) must fail on sid B:
        // the pending login is keyed by (sid, browser ECDH) and the PAKE
        // context binds both, so transplanted finalization bytes never
        // authorize another session.
        let (handler, browser_signing, browser_pubkey_ssh, _tmp) =
            test_setup_password(Some("device-password-9"));
        let mut req = build_password_request(
            &browser_signing,
            &browser_pubkey_ssh,
            "pw-replay-a",
            "device-password-9",
            false,
            now_secs(),
        );
        let ke2 = handler
            .pake_begin(
                &req.sid,
                &req.ecdh,
                &req.ke1,
                req.register_key,
                req.issued_at,
                &{
                    let mut pk = [0u8; 32];
                    pk.copy_from_slice(browser_signing.verifying_key().as_bytes());
                    pk
                },
            )
            .expect("begin");
        let state = req.state.take().expect("state");
        let digest = AuthHandler::pake_transport_digest(&req.ecdh, &req.sid);
        let device_id = handler.pubkey_raw();
        let user_pk: [u8; 32] = *browser_signing.verifying_key().as_bytes();
        let context = crate::pake::build_context(
            &device_id,
            &digest,
            &req.sid,
            &user_pk,
            req.register_key,
            req.issued_at,
        );
        let finish = state
            .finish(
                &mut rand_core::OsRng,
                b"device-password-9",
                opaque_ke::CredentialResponse::<crate::pake::OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: crate::pake::identifiers(&device_id),
                    ksf: Some(&crate::pake::ksf()),
                },
            )
            .expect("finish");
        req.finish = finish.message.serialize().to_vec();
        req.user_pk = user_pk;
        req.signature = password_sign(
            &browser_signing,
            &req.ecdh,
            &req.sid,
            &user_pk,
            &req.finish,
            req.register_key,
            req.issued_at,
        );
        // Transplant: same recorded KE3, different sid.
        req.sid = "pw-replay-b".into();
        let result = submit_finish(&handler, &req);
        assert!(result.is_err(), "replayed proof must not authorize");
    }
}

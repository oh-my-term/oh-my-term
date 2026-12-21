//! Device password authentication opt-in (gitea#9 `omtc passwd`).
//!
//! The operator runs `omtc passwd` to derive an auth key from the password
//! and store it in `~/.omt/passwd` (0600). The file's existence is the
//! single source of truth for "password auth is enabled" — no server-side
//! flag, no client.conf entry. `omtc passwd --clear` (or deleting the file)
//! turns the feature off.
//!
//! The password itself NEVER crosses the wire. The browser derives the same
//! key K = Argon2id(password, fixed domain salt) and authenticates with an
//! HMAC-SHA256 proof over the handshake transcript (see
//! [`crate::auth`]); omtc verifies the proof with the stored K. The relay
//! (omts) therefore sees only a transcript-bound HMAC — replaying it on a
//! different handshake fails, and it cannot be transplanted between keys.
//!
//! Threat note: K is a password-equivalent credential. Reading the file
//! already requires local access at the same privilege that could append
//! authorized_keys directly, so storing K (rather than a PHC) does not
//! widen the local attack surface. The KDF domain is registered in
//! omta `docs/kdf-domains.md` (#189 registry).
//!
//! The password is ONLY an authorization factor for the AUTH handshake
//! (`AuthBody.challenge = "password"`): the E2E session key still derives
//! from the X25519 handshake, never from the password.
//!
//! Every operation has an `_at(path)` variant so `AuthHandler` tests can
//! point the store at a tempdir without touching process-wide env vars.

use argon2::{Algorithm, Argon2, Params, Version};
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

/// Domain-separated KDF tag. Also the storage-file prefix so future format
/// changes are detectable on disk.
const KDF_DOMAIN: &[u8] = b"omt-passwd-k1";
/// Fixed 16-byte salt: KDF_DOMAIN padded with NULs. Fixed salt makes K
/// computable by both ends from the password alone; argon2id's memory cost
/// (19 MiB) keeps per-guess offline work high.
const KDF_SALT: &[u8; 16] = b"omt-passwd-k1\x00\x00\x00";

/// `~/.omt/passwd` next to the rest of the device state.
pub fn passwd_path() -> PathBuf {
    omt_common::paths::omt_dir().join("passwd")
}

/// Password auth is on iff the store file exists. Deleting the file is a
/// valid off switch; `omtc passwd --clear` is the friendly spelling.
pub fn is_enabled() -> bool {
    is_enabled_at(&passwd_path())
}

pub fn is_enabled_at(path: &Path) -> bool {
    path.is_file()
}

/// K = Argon2id(password, fixed domain salt), OWASP baseline params
/// (m=19 MiB, t=2, p=1) — the same profile as the omta identity vault KDF,
/// so the browser can recompute K from the typed password.
pub fn derive_key(password: &str) -> Result<[u8; 32], String> {
    let params = Params::new(19456, 2, 1, Some(32)).map_err(|e| format!("argon2 params: {e}"))?;
    let ctx = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    ctx.hash_password_into(password.as_bytes(), KDF_SALT, &mut out)
        .map_err(|e| format!("argon2: {e}"))?;
    Ok(out)
}

fn encode_store(key: &[u8; 32]) -> String {
    use base64::Engine as _;
    format!(
        "{}:{}",
        String::from_utf8_lossy(KDF_DOMAIN),
        base64::engine::general_purpose::STANDARD.encode(key)
    )
}

fn decode_store(contents: &str) -> Result<[u8; 32], String> {
    use base64::Engine as _;
    let line = contents.trim();
    let tag = String::from_utf8_lossy(KDF_DOMAIN).into_owned();
    let encoded = line
        .strip_prefix(&format!("{tag}:"))
        .ok_or_else(|| format!("unknown passwd store format (expected {tag}:…)"))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|e| format!("decode stored key: {e}"))?;
    let len = bytes.len();
    bytes
        .try_into()
        .map_err(|_| format!("stored key must be 32 bytes, got {len}"))
}

/// Derive K from `password` and atomically write the store file (0600) via
/// a temp file + rename, so a crash or a concurrent read never observes a
/// truncated or world-readable store. Returns the target path.
pub fn set_password(password: &mut str) -> Result<PathBuf, String> {
    set_password_at(&passwd_path(), password)
}

pub fn set_password_at(path: &Path, password: &mut str) -> Result<PathBuf, String> {
    if password.chars().count() < 8 {
        return Err("password too short: need at least 8 characters".into());
    }
    let key = derive_key(password)?;
    password.zeroize();
    let line = encode_store(&key);

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    // Unique, exclusively-created temp file in the same directory (rename
    // must stay on one filesystem): create_new() never follows a planted
    // symlink and concurrent `omtc passwd` runs cannot clobber each other's
    // temp file (codex round-2 P2-3).
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("passwd-tmp.{}.{}", std::process::id(), nanos));
    let write_tmp = || -> Result<(), String> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(line.as_bytes())
            .and_then(|()| {
                #[cfg(unix)]
                {
                    f.sync_all()
                }
                #[cfg(not(unix))]
                {
                    f.flush()
                }
            })
            .map_err(|e| format!("write {}: {e}", tmp.display()))
    };
    // An open failure must not remove_file a path this call may not have
    // created (round-3) — hence no cleanup around this call.
    write_tmp()?;
    // Rename replaces the destination on both unix and Windows, so an
    // existing store's permissions are replaced along with its content.
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("publish {}: {e}", path.display())
    })?;
    Ok(path.to_path_buf())
}

/// Remove the opt-in file. Returns false when it was already absent.
pub fn clear() -> Result<bool, String> {
    clear_at(&passwd_path())
}

pub fn clear_at(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

pub enum VerifyError {
    /// No `~/.omt/passwd` — password auth is off.
    Disabled,
    /// The store file exists but is unreadable/unparseable.
    BadStore(String),
    /// Proof mismatch (constant-time HMAC comparison).
    Invalid,
}

/// Verify an HMAC-SHA256 proof over `transcript` against the stored K.
/// Constant-time compare; the password itself is never seen by this crate.
pub fn verify_proof(proof: &[u8], transcript: &[u8]) -> Result<(), VerifyError> {
    verify_proof_at(&passwd_path(), proof, transcript)
}

pub fn verify_proof_at(path: &Path, proof: &[u8], transcript: &[u8]) -> Result<(), VerifyError> {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    let stored = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(VerifyError::Disabled),
        Err(e) => {
            return Err(VerifyError::BadStore(format!(
                "read {}: {e}",
                path.display()
            )));
        }
    };
    let key = decode_store(&stored).map_err(VerifyError::BadStore)?;

    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&key)
        .map_err(|e| VerifyError::BadStore(format!("hmac key: {e}")))?;
    mac.update(transcript);
    let expected = mac.finalize().into_bytes();

    use subtle::ConstantTimeEq;
    if bool::from(proof.ct_eq(expected.as_slice())) {
        Ok(())
    } else {
        Err(VerifyError::Invalid)
    }
}

/// Brute-force dam for password auth: consecutive failures force an
/// increasing delay before the next verification attempt. State lives in
/// the omtc process (the daemon holds the AUTH path); success clears it.
/// The counter also lands in the log so the device operator sees attempts.
#[derive(Default)]
pub struct RateLimiter {
    failures: std::sync::Mutex<Option<Failures>>,
}

#[derive(Default)]
struct Failures {
    count: u32,
    last: Option<std::time::Instant>,
}

/// Delay before attempt n+1 after n consecutive failures: 1s, 2s, 4s, …
/// with NO cap (gitea#24 S2 hardening): an unattended guessing campaign
/// must pay exponentially growing wall-clock, not settle into a 30s
/// steady state that still allows ~2.9k guesses/day. Shift saturates at
/// 63 so the multiply can never overflow u64 (≈292 billion years —
/// effectively "no further attempts in this lifetime").
pub(crate) fn delay_for(count: u32) -> std::time::Duration {
    let shift = count.saturating_sub(1).min(u64::BITS - 1);
    std::time::Duration::from_secs(1u64 << shift)
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long the caller must wait before the next attempt is allowed.
    /// Zero means "go ahead".
    pub fn penalty_remaining(&self) -> std::time::Duration {
        let guard = self.failures.lock().unwrap();
        match guard.as_ref() {
            Some(f) => match f.last {
                Some(last) => {
                    let total = delay_for(f.count);
                    let elapsed = last.elapsed();
                    total.saturating_sub(elapsed)
                }
                None => std::time::Duration::ZERO,
            },
            None => std::time::Duration::ZERO,
        }
    }

    pub fn record_failure(&self) -> u32 {
        let mut guard = self.failures.lock().unwrap();
        let f = guard.get_or_insert_with(Failures::default);
        f.count = f.count.saturating_add(1);
        f.last = Some(std::time::Instant::now());
        f.count
    }

    pub fn record_success(&self) {
        *self.failures.lock().unwrap() = None;
    }
}

/// Consumed-transcript ledger for the password path (gitea#9, codex
/// round-2 P1-2 / round-3): a successful `register_key=true` request is
/// recorded so the same bytes can never be replayed verbatim — e.g. by a
/// relay resubmitting a recorded handshake after the operator removed the
/// registered key. The ledger is persisted next to the key store
/// (`<store>.used`, one `<expiry>-<hex>` line per entry) so an omtc
/// restart cannot resurrect a revoked key; entries expire once they are
/// older than the `auth_issued_at` freshness window, after which the
/// timestamp alone rejects the request. All operations fail closed: an
/// unusable ledger rejects registrations rather than risking a replay.
pub struct ReplayCache {
    seen: std::sync::Mutex<std::collections::HashMap<[u8; 32], std::time::SystemTime>>,
    used_path: std::path::PathBuf,
    ttl: std::time::Duration,
}

/// A request stays replayable for up to 2× the freshness window (browser
/// clock may run up to `window` ahead), so ledger entries must outlive the
/// request itself — callers pass 2×window (+margin).
const REPLAY_CAP: usize = 4096;

impl ReplayCache {
    pub fn new(used_path: std::path::PathBuf, ttl: std::time::Duration) -> Self {
        Self {
            seen: std::sync::Mutex::new(std::collections::HashMap::new()),
            used_path,
            ttl,
        }
    }

    fn digest(transcript: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(transcript).into()
    }

    /// True when this transcript was already consumed (a replay).
    /// Fail-closed: an unreadable ledger counts as a replay (registration
    /// refused), while a missing ledger is simply empty history.
    pub fn contains(&self, transcript: &[u8]) -> bool {
        let digest = Self::digest(transcript);
        if self.seen.lock().unwrap().contains_key(&digest) {
            return true;
        }
        match std::fs::read_to_string(&self.used_path) {
            Ok(raw) => match Self::parse(&raw) {
                Some(entries) => entries.iter().any(|(d, _)| d == &digest),
                None => {
                    tracing::error!(
                        "auth: password replay ledger malformed — refusing registration"
                    );
                    true
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                tracing::error!(
                    "auth: password replay ledger unreadable ({e}) — refusing registration"
                );
                true
            }
        }
    }

    /// Consume a transcript (callers do this once the verify passed and
    /// before the side effect runs). False when the ledger is unusable or
    /// at capacity — callers must then refuse the registration so nothing
    /// happens without the replay protection being in place.
    pub fn record(&self, transcript: &[u8]) -> bool {
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(transcript).into();
        let now = std::time::SystemTime::now();
        let expiry = now + self.ttl;
        {
            let mut guard = self.seen.lock().unwrap();
            self.prune(&mut guard);
            // Capacity must count PERSISTED entries too (round-4 P2-4):
            // after a restart the in-memory map is empty while the ledger
            // file may already hold unexpired lines.
            let persisted =
                Self::parse(&std::fs::read_to_string(&self.used_path).unwrap_or_default())
                    .map(|entries: Vec<([u8; 32], std::time::SystemTime)>| entries.len())
                    .unwrap_or(0);
            if guard.len() + persisted >= REPLAY_CAP {
                tracing::error!("auth: password replay ledger at capacity — registration refused");
                return false;
            }
            guard.insert(digest, now);
        }
        use std::io::Write as _;
        let append = || -> std::io::Result<()> {
            if let Some(dir) = self.used_path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&self.used_path)?;
            writeln!(
                f,
                "{}-{}",
                expiry
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
                hex::encode(digest)
            )
        };
        match append() {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("auth: password replay ledger unusable: {e}");
                false
            }
        }
    }

    /// Parse ledger lines into (digest, expiry); None on any malformed line
    /// (a hand-mangled ledger must not silently read as empty).
    fn parse(raw: &str) -> Option<Vec<([u8; 32], std::time::SystemTime)>> {
        let now = std::time::SystemTime::now();
        let mut out = Vec::new();
        for line in raw.lines() {
            let (exp, hexd) = line.split_once('-')?;
            let expiry_secs = exp.parse::<u64>().ok()?;
            let digest = <[u8; 32]>::try_from(hex::decode(hexd).ok()?.as_slice()).ok()?;
            let Some(expiry) =
                std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(expiry_secs))
            else {
                continue; // absurd expiry = treat as expired, never panic (round-4 P2-3)
            };
            if now.duration_since(expiry).is_ok() {
                continue; // expired
            }
            out.push((digest, expiry));
        }
        Some(out)
    }

    fn prune(&self, guard: &mut std::collections::HashMap<[u8; 32], std::time::SystemTime>) {
        let now = std::time::SystemTime::now();
        guard.retain(|_, at| now.duration_since(*at).unwrap_or_default() < self.ttl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HMAC helper mirroring what the browser computes (HMAC-SHA256(K, m)).
    fn hmac(key: &[u8; 32], msg: &[u8]) -> Vec<u8> {
        use hmac::{Hmac, KeyInit, Mac};
        use sha2::Sha256;
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
        mac.update(msg);
        mac.finalize().into_bytes().to_vec()
    }

    #[test]
    fn derive_key_is_deterministic_and_domain_bound() {
        let a = derive_key("correct horse").unwrap();
        let b = derive_key("correct horse").unwrap();
        let c = derive_key("wrong horse").unwrap();
        assert_eq!(a, b, "fixed salt ⇒ both ends derive the same K");
        assert_ne!(a, c);
    }

    /// Cross-implementation vector: this K was independently confirmed by
    /// the vendored hash-wasm argon2id the browser uses (codex round-2) —
    /// pinning it here catches any drift between the two KDF stacks.
    #[test]
    fn derive_key_matches_browser_stack_vector() {
        let k = derive_key("device-pass-1").unwrap();
        assert_eq!(
            hex::encode(k),
            "2f85a9431e5b93d525fead4c71a636617805992275ff4e597c1211842578922f"
        );
    }

    #[test]
    fn proof_roundtrip_at_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".omt").join("passwd");
        assert!(!is_enabled_at(&path));
        assert!(matches!(
            verify_proof_at(&path, &[0u8; 32], b"t"),
            Err(VerifyError::Disabled)
        ));

        let mut pw = "correct horse".to_string();
        set_password_at(&path, &mut pw).unwrap();
        assert!(is_enabled_at(&path));
        let key = derive_key("correct horse").unwrap();

        assert!(verify_proof_at(&path, &hmac(&key, b"transcript-1"), b"transcript-1").is_ok());
        assert!(matches!(
            verify_proof_at(&path, &hmac(&key, b"transcript-2"), b"transcript-1"),
            Err(VerifyError::Invalid)
        ));
        // Proof bound to the exact transcript bytes.
        assert!(matches!(
            verify_proof_at(&path, &hmac(&key, b"transcript-1"), b"transcript-2"),
            Err(VerifyError::Invalid)
        ));

        clear_at(&path).unwrap();
        assert!(!is_enabled_at(&path));
        assert!((clear_at(&path) == Ok(false)), "second clear is a no-op");

        // Store-level failures are operator errors, not caller errors.
        std::fs::write(&path, "garbage").unwrap();
        assert!(matches!(
            verify_proof_at(&path, &hmac(&key, b"x"), b"x"),
            Err(VerifyError::BadStore(_))
        ));
    }

    #[test]
    #[cfg(unix)]
    fn store_rewrite_keeps_mode_tight_on_unix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwd");
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&path, "omt-passwd-k1:AAAA").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let mut pw = "correct horse".to_string();
        set_password_at(&path, &mut pw).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "rewriting an existing 0644 store must land 0600"
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("passwd-tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files must not survive the rename: {leftovers:?}"
        );
    }

    #[test]
    fn short_password_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwd");
        let mut pw = "short".to_string();
        assert!(set_password_at(&path, &mut pw).is_err());
        assert!(!path.exists(), "nothing written for a rejected password");
    }

    #[test]
    fn rate_limiter_penalty_grows_and_clears() {
        let rl = RateLimiter::new();
        assert_eq!(rl.penalty_remaining(), std::time::Duration::ZERO);
        assert_eq!(rl.record_failure(), 1);
        assert_eq!(rl.record_failure(), 2);
        assert_eq!(rl.record_failure(), 3);
        // After 3 failures the next attempt waits ~4s (1<<2).
        let p = rl.penalty_remaining();
        assert!(p > std::time::Duration::from_secs(3) && p <= std::time::Duration::from_secs(4));
        rl.record_success();
        assert_eq!(rl.penalty_remaining(), std::time::Duration::ZERO);
    }

    #[test]
    fn delay_is_uncapped_but_overflow_safe() {
        assert_eq!(delay_for(0), std::time::Duration::from_secs(1));
        // No 30s cap anymore: 6 failures ⇒ 1<<5 = 32s, 7 ⇒ 64s.
        assert_eq!(delay_for(6), std::time::Duration::from_secs(32));
        assert_eq!(delay_for(7), std::time::Duration::from_secs(64));
        // Absurd counts saturate instead of panicking on shift overflow.
        assert_eq!(
            delay_for(u32::MAX),
            std::time::Duration::from_secs(1u64 << 63)
        );
    }
}

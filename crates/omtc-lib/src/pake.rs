//! OPAQUE PAKE, device side (gitea#25 — F2 remediation).
//!
//! Replaces the retired Argon2id+HMAC password proof (`omt-passwd-k1`,
//! gitea#9): a compromised relay could always decode that proof (it is an
//! endpoint of the transport key) and mount an offline dictionary attack.
//! With OPAQUE (RFC 9807) the relay — passive or active — never sees any
//! material that can verify a password guess offline:
//!
//! - the browser runs the OPAQUE *client* (wasm build of the same crate),
//! - omtc runs the OPAQUE *server* (this module): it stores the password
//!   record plus the [`ServerSetup`] and walks KE2/KE3,
//! - omts only relays the TYPE_AUTH frames untouched.
//!
//! Online guessing (an attacker driving KE1→KE2 and judging the guess
//! locally from KE2 without ever sending KE3, RFC 9807 §9.2) is dammed by
//! the existing per-device exponential backoff — every KE2 issued burns an
//! attempt, regardless of whether KE3 follows.
//!
//! Storage (all 0600, temp-file + rename like the old store):
//! - `~/.omt/pake-setup` — serialized `ServerSetup` (OPRF seed + AKE static
//!   key). Generated once per device at first `omtc passwd`; NEVER silently
//!   regenerated when a record already exists — a replaced setup would
//!   invalidate the record and, worse, invite offline guessing against a
//!   setup the attacker chose. Missing/corrupt setup + live record is an
//!   operator error, not an auto-fix.
//! - `~/.omt/passwd` — `omt-pake-v1:<b64(ServerRegistration)>`. The old
//!   `omt-passwd-k1:` prefix is refused with a re-set instruction (migration
//!   is reset-based: converting needs the password, and an online migration
//!   would run through the very proof we are retiring).
//!
//! Suite constants are pinned here and mirrored by the wasm build; the two
//! sides MUST stay byte-compatible (CI proves interop with the real wasm
//! artifact, not a mock). Context binding covers the outer handshake and
//! the authorization intent, built INDEPENDENTLY on both ends from local
//! state — a relay must not be able to transplant a PAKE run onto a
//! different channel by claiming different transcript bytes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use argon2::{Algorithm, Argon2, Params, Version};
use opaque_ke::{
    CipherSuite, CredentialFinalization, CredentialRequest, Identifiers, RegistrationUpload,
    ServerLogin, ServerRegistration, ServerSetup,
};
use rand_core::OsRng;
use zeroize::Zeroize;

pub use crate::passwd::passwd_path;

// ── suite (pinned; mirror in omta's wasm build) ──────────────────────────

/// The oh-my-term OPAQUE ciphersuite. Ristretto255 OPRF + 3DH
/// (Ristretto255/SHA-512) + Argon2id KSF. Every component is an explicit
/// constant: "same crate version" is necessary but not sufficient for
/// interop, so nothing here may drift between the device and wasm builds.
pub struct OmtPake;

impl CipherSuite for OmtPake {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2_pake::Sha512>;
    type Ksf = Argon2<'static>;
}

/// KSF parameters: the same OWASP profile the retired omt-passwd-k1 domain
/// used (m=19456 KiB, t=2, p=1). The crate's `Argon2` KSF salts internally
/// with a fixed zero salt — fine here, the OPRF blinding already injects
/// per-run randomness ahead of the KSF.
/// Concrete aliases so callers (auth.rs, CLI) never spell the generics.
pub type Setup = ServerSetup<OmtPake>;
pub type Record = ServerRegistration<OmtPake>;

pub fn ksf() -> Argon2<'static> {
    let params = Params::new(19456, 2, 1, None).expect("static argon2 params are valid");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Credential identifier: constant per device password (registration and
/// login MUST agree; it must not vary per connection).
pub const CREDENTIAL_ID: &[u8] = b"omt-device-passwd";

/// The digest of the outer handshake that the PAKE context binds to:
/// both ends compute the SAME bytes locally (the browser from its own
/// ephemeral X25519 public key and the sid; the device from the KE1
/// frame's ecdh_pub and the sid it serves). A relay transplanting the
/// exchange onto a different connection breaks the context, and the
/// KE2/KE3 MACs stop agreeing.
pub fn transport_digest(peer_ecdh_pub: &[u8], session_id: &str) -> [u8; 32] {
    use sha2_pake::Digest;
    let mut h = sha2_pake::Sha256::new();
    h.update(b"omt-pake-transport-v1");
    h.update(peer_ecdh_pub);
    h.update(session_id.as_bytes());
    h.finalize().into()
}

/// Context domain tag. Bumped only on a deliberate context-encoding change
/// (which breaks existing logins mid-flight — pair with a PROTOCOL bump).
pub const CTX_DOMAIN: &[u8] = b"omt-pake-ctx-v1";

/// Wire-size caps for the PAKE AuthBody fields. The legitimate messages are
/// a few hundred bytes; anything larger is hostile framing.
pub const MAX_PAKE_FIELD_LEN: usize = 4096;

// ── context encoding (deterministic, length-prefixed, fixed order) ───────

/// Deterministic context encoding shared by both ends. Variants carry a
/// 4-byte big-endian length prefix; fields appear in the fixed order below.
/// Both sides build this from LOCAL handshake state — never from values the
/// peer (or the relay in between) asserted.
///
/// ```text
/// CTX_DOMAIN || suite_tag || device_identity_pubkey_raw ||
/// transport_transcript_digest || sid || user_pubkey_raw ||
/// register_key_byte || auth_issued_at_be64
/// ```
///
/// `transport_transcript_digest` is a 32-byte digest of the outer channel
/// as each side knows it locally at PAKE time: SHA-256("omt-pake-transport-
/// v1" || browser_ecdh_pub || sid). The omtc ephemeral ECDH is DELIBERATELY
/// absent — it is only generated on the successful AUTH tail, after KE3,
/// so it cannot be part of a value both ends know at KE1/KE3 time. The
/// browser's ephemeral plus the sid is what pins the login to THIS
/// connection; the device identity key (in the context proper) pins it to
/// THIS device.
pub fn build_context(
    device_identity_pubkey_raw: &[u8],
    transport_transcript_digest: &[u8],
    sid: &str,
    user_pubkey_raw: &[u8],
    register_key: bool,
    auth_issued_at: u64,
) -> Vec<u8> {
    const SUITE_TAG: &[u8] = b"omt-pake-r25519-sha512-3dh-argon2id-v1";
    fn put(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(CTX_DOMAIN);
    put(&mut out, SUITE_TAG);
    put(&mut out, device_identity_pubkey_raw);
    put(&mut out, transport_transcript_digest);
    put(&mut out, sid.as_bytes());
    put(&mut out, user_pubkey_raw);
    out.push(u8::from(register_key));
    out.extend_from_slice(&auth_issued_at.to_be_bytes());
    out
}

/// Registration/login identifiers: server_id = the device's identity
/// public key. `client_id` stays empty — the browser's per-connection key
/// is dynamic and belongs in the context, not in the registration-time
/// identifiers (which must match across registration and every login).
pub fn identifiers(device_identity_pubkey_raw: &[u8]) -> Identifiers<'_> {
    Identifiers {
        client: None,
        server: Some(device_identity_pubkey_raw),
    }
}

/// Client-side OPAQUE login start (mirror of `omt-pake-wasm::client_login_start`).
pub fn client_login_start(
    password: &str,
) -> Result<(Vec<u8>, opaque_ke::ClientLogin<OmtPake>), String> {
    let start = opaque_ke::ClientLogin::<OmtPake>::start(&mut OsRng, password.as_bytes())
        .map_err(|e| format!("pake client start: {e:?}"))?;
    Ok((start.message.serialize().to_vec(), start.state))
}

/// Client-side OPAQUE login finish (mirror of `omt-pake-wasm::client_login_finish`).
pub fn client_login_finish(
    state: opaque_ke::ClientLogin<OmtPake>,
    password: &str,
    ke2: &[u8],
    context: &[u8],
    server_id: &[u8],
) -> Result<Vec<u8>, String> {
    let response = opaque_ke::CredentialResponse::<OmtPake>::deserialize(ke2)
        .map_err(|e| format!("pake ke2 decode: {e:?}"))?;
    let finish = state
        .finish(
            &mut OsRng,
            password.as_bytes(),
            response,
            opaque_ke::ClientLoginFinishParameters {
                context: Some(context),
                identifiers: identifiers(server_id),
                ksf: Some(&ksf()),
            },
        )
        .map_err(|e| format!("pake client finish: {e:?}"))?;
    Ok(finish.message.serialize().to_vec())
}

/// Credential generation: digest of the serialized record. Pending logins
/// freeze the digest at KE1 time and the completion path re-reads the store
/// — a re-set (`omtc passwd`) or clear+re-enroll changes the record bytes,
/// so any in-flight login from the OLD password dies at KE3 (a generation
/// check, without cross-process locking with the CLI).
pub fn record_digest(record: &Record) -> [u8; 32] {
    use sha2_pake::Digest;
    let mut h = sha2_pake::Sha256::new();
    h.update(b"omt-pake-record-gen");
    h.update(record.serialize());
    h.finalize().into()
}

// ── storage ──────────────────────────────────────────────────────────────

/// `~/.omt/pake-setup` — the per-device [`ServerSetup`].
pub fn setup_path() -> PathBuf {
    omt_common::paths::omt_dir().join("pake-setup")
}

const STORE_PREFIX: &str = "omt-pake-v1";

fn write_atomic_0600(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("pake-tmp.{}.{}", std::process::id(), nanos));
    {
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
        f.write_all(contents)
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
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("publish {}: {e}", path.display())
    })?;
    Ok(())
}

fn read_0600(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map_err(|e| format!("stat {}: {e}", path.display()))?
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            tracing::warn!(
                "pake: {} is mode {:o} — expected 0600; continuing",
                path.display(),
                mode
            );
        }
    }
    Ok(bytes)
}

/// How the password store looks to callers.
// Ready carries the deserialized ServerRegistration by value; the variants
// are consumed immediately on match, so the size spread costs nothing.
#[allow(clippy::large_enum_variant)]
pub enum StoreState {
    /// No store at all — password auth is off.
    Disabled,
    /// The retired HMAC store (`omt-passwd-k1:`) — refused, operator must
    /// re-run `omtc passwd` (reset-based migration, #25).
    LegacyFormat,
    /// Unreadable/unparseable/unusable store — refused with the reason.
    BadStore(String),
    /// A live OPAQUE record plus its (loaded) setup.
    Ready {
        setup: ServerSetup<OmtPake>,
        record: ServerRegistration<OmtPake>,
    },
}

pub fn store_state_at(setup_path: &Path, record_path: &Path) -> StoreState {
    let raw = match std::fs::read_to_string(record_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return StoreState::Disabled,
        Err(e) => return StoreState::BadStore(format!("read {}: {e}", record_path.display())),
    };
    let line = raw.trim();
    if line.starts_with("omt-passwd-k1:") {
        return StoreState::LegacyFormat;
    }
    let Some(b64) = line.strip_prefix(&format!("{STORE_PREFIX}:")) else {
        return StoreState::BadStore("unknown passwd store format".into());
    };
    use base64::Engine as _;
    let Ok(record_bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return StoreState::BadStore("passwd store base64 decode failed".into());
    };
    let Ok(record) = ServerRegistration::deserialize(&record_bytes) else {
        return StoreState::BadStore("passwd store record deserialize failed".into());
    };
    // Setup second: a record without its setup is an operator error — never
    // auto-generate a replacement (that would orphan the record and open
    // the "attacker-chosen setup" door).
    let setup_bytes = match std::fs::read(setup_path) {
        Ok(b) => b,
        Err(e) => {
            return StoreState::BadStore(format!(
                "password record exists but pake-setup is unreadable ({e}) — re-run `omtc passwd` to re-enroll; do NOT regenerate the setup alone"
            ));
        }
    };
    let Ok(setup) = <ServerSetup<OmtPake>>::deserialize(&setup_bytes) else {
        return StoreState::BadStore("pake-setup deserialize failed — re-run `omtc passwd`".into());
    };
    StoreState::Ready { setup, record }
}

pub fn store_state() -> StoreState {
    store_state_at(&setup_path(), &passwd_path())
}

/// `omtc passwd`: run the full four-step registration locally (client and
/// server roles both in-process — registration never crosses the relay),
/// persist setup FIRST then record, both 0600. The password is zeroized on
/// every path after the protocol consumed it.
///
/// `device_identity_pubkey_raw` feeds the registration identifiers — the
/// SAME value every login must present (see [`identifiers`]).
pub fn set_password_at(
    setup_path: &Path,
    record_path: &Path,
    device_identity_pubkey_raw: &[u8],
    password: &mut str,
) -> Result<PathBuf, String> {
    if password.chars().count() < 8 {
        return Err("password too short: need at least 8 characters".into());
    }
    let mut rng = OsRng;

    // Existing setup is REUSED when present (the record binds to it);
    // otherwise this device has none yet and mints its one-and-only setup.
    let setup_bytes = match read_0600(setup_path) {
        Ok(bytes) => {
            if <ServerSetup<OmtPake>>::deserialize(&bytes).is_err() {
                return Err(format!(
                    "{} exists but is not a usable pake setup — resolve manually before re-enrolling (a record from another setup cannot be migrated)",
                    setup_path.display()
                ));
            }
            bytes
        }
        Err(_) if !setup_path.exists() => {
            let setup = <ServerSetup<OmtPake>>::new(&mut rng);
            setup.serialize().to_vec()
        }
        Err(e) => return Err(e),
    };
    let setup = <ServerSetup<OmtPake>>::deserialize(&setup_bytes)
        .map_err(|e| format!("re-parse setup: {e:?}"))?;

    // Four steps, in-process:
    let client_start =
        opaque_ke::ClientRegistration::<OmtPake>::start(&mut rng, password.as_bytes())
            .map_err(|e| format!("registration start: {e:?}"))?;
    let server_registration_start =
        ServerRegistration::<OmtPake>::start(&setup, client_start.message, CREDENTIAL_ID)
            .map_err(|e| format!("server registration start: {e:?}"))?;
    let client_finish = client_start
        .state
        .finish(
            &mut rng,
            password.as_bytes(),
            server_registration_start.message,
            opaque_ke::ClientRegistrationFinishParameters::new(
                identifiers(device_identity_pubkey_raw),
                Some(&ksf()),
            ),
        )
        .map_err(|e| format!("registration finish: {e:?}"))?;
    password.zeroize();
    let upload: RegistrationUpload<OmtPake> = client_finish.message;
    let record = <ServerRegistration<OmtPake>>::finish(upload);

    // Setup first, then the record: a crash between the two leaves a
    // setup-without-record (password off) rather than the fatal reverse.
    write_atomic_0600(setup_path, &setup_bytes)?;
    use base64::Engine as _;
    let line = format!(
        "{}:{}",
        STORE_PREFIX,
        base64::engine::general_purpose::STANDARD.encode(record.serialize())
    );
    write_atomic_0600(record_path, line.as_bytes())?;
    Ok(record_path.to_path_buf())
}

/// Clear both files. Pending logins are the caller's (AuthHandler's) to
/// drop — see [`AuthHandler`] wiring in `auth.rs`.
pub fn clear_at(setup_path: &Path, record_path: &Path) -> Result<bool, String> {
    let removed_record = match std::fs::remove_file(record_path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("remove {}: {e}", record_path.display())),
    };
    match std::fs::remove_file(setup_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("remove {}: {e}", setup_path.display())),
    }
    Ok(removed_record)
}

// ── login state machine ──────────────────────────────────────────────────

/// The authorization intent frozen at KE1. KE3 must carry the same values;
/// the context digest already covers them, this struct is the plain copy
/// the post-verify side effect consumes.
#[derive(Clone)]
pub struct FrozenIntent {
    pub register_key: bool,
    pub auth_issued_at: u64,
    pub user_pubkey_raw: Vec<u8>,
    pub browser_ecdh_pub: Vec<u8>,
    pub transport_transcript_digest: Vec<u8>,
    /// Credential generation at KE1 time (see [`record_digest`]).
    pub record_digest: [u8; 32],
}

/// One in-flight server login. `at` is the absolute creation time — the TTL
/// never refreshes (a repeated KE1 must not extend it).
pub(crate) struct Pending {
    server_login: ServerLogin<OmtPake>,
    pub(crate) frozen: FrozenIntent,
    at: Instant,
}

/// Per-connection login slot: at most ONE unfinished login per
/// (sid, browser ECDH). A second KE1 on the same slot is refused until the
/// first one finishes or expires — no overwrite, no TTL refresh.
type SlotKey = (String, Vec<u8>);

pub const PENDING_TTL: Duration = Duration::from_secs(60);
pub const PENDING_CAP: usize = 16;

#[derive(Default)]
pub struct PendingLogins {
    inner: std::sync::Mutex<HashMap<SlotKey, Pending>>,
}

impl PendingLogins {
    /// Prune expired entries (caller holds the internal lock).
    fn prune_expired(map: &mut HashMap<SlotKey, Pending>) {
        let now = Instant::now();
        map.retain(|_, p| now.duration_since(p.at) < PENDING_TTL);
    }

    /// KE1 → KE2. `issue_attempt` runs the atomic admission (backoff
    /// check AND attempt burn) BEFORE any cryptography: a rejected caller
    /// never reaches `ServerLogin::start`, and once KE2 is issued the
    /// attempt stays burned whether or not KE3 ever arrives
    /// (RFC 9807 §9.2).
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &self,
        sid: &str,
        request_bytes: &[u8],
        setup: &ServerSetup<OmtPake>,
        record: &ServerRegistration<OmtPake>,
        device_identity_pubkey_raw: &[u8],
        frozen: FrozenIntent,
        issue_attempt: impl FnOnce() -> Result<(), String>,
    ) -> Result<Vec<u8>, String> {
        if request_bytes.len() > MAX_PAKE_FIELD_LEN {
            return Err("pake request oversized".into());
        }
        let mut guard = self.inner.lock().unwrap();
        let map = &mut *guard;
        Self::prune_expired(map);
        let key: SlotKey = (sid.to_string(), frozen.browser_ecdh_pub.clone());
        if map.contains_key(&key) {
            return Err("pake login already in flight for this session".into());
        }
        if map.len() >= PENDING_CAP {
            return Err("pake pending table full".into());
        }
        // Atomic admission: burn the attempt (or bail) before computing.
        // The caller's closure runs while this lock is held — that is the
        // atomicity boundary (check-and-burn cannot be raced by a second
        // begin on another thread).
        issue_attempt()?;
        let request = CredentialRequest::<OmtPake>::deserialize(request_bytes)
            .map_err(|e| format!("pake request decode: {e:?}"))?;
        let mut rng = OsRng;
        let context = build_context(
            device_identity_pubkey_raw,
            &frozen.transport_transcript_digest,
            sid,
            &frozen.user_pubkey_raw,
            frozen.register_key,
            frozen.auth_issued_at,
        );
        let start = ServerLogin::start(
            &mut rng,
            setup,
            Some(record.clone()),
            request,
            CREDENTIAL_ID,
            opaque_ke::ServerLoginParameters {
                context: Some(&context),
                identifiers: identifiers(device_identity_pubkey_raw),
            },
        )
        .map_err(|e| format!("pake server start: {e:?}"))?;
        let response_bytes = start.message.serialize().to_vec();
        map.insert(
            key,
            Pending {
                server_login: start.state,
                frozen,
                at: Instant::now(),
            },
        );
        Ok(response_bytes)
    }

    /// KE3 → verified. The pending entry is REMOVED up front (one-shot on
    /// every path): once a finalization naming this (sid, browser ECDH)
    /// arrives, no corrected retry may reuse the slot. The context is
    /// rebuilt from the FROZEN KE1 values plus the same local handshake
    /// digest — the KE3 frame's register_key / issued_at must already have
    /// been checked against the frozen copy by the caller.
    pub fn finish(
        &self,
        sid: &str,
        browser_ecdh_pub: &[u8],
        finish_bytes: &[u8],
        device_identity_pubkey_raw: &[u8],
    ) -> Result<FrozenIntent, String> {
        if finish_bytes.len() > MAX_PAKE_FIELD_LEN {
            self.take(sid, browser_ecdh_pub);
            return Err("pake finish oversized".into());
        }
        let Some(pending) = self.take(sid, browser_ecdh_pub) else {
            return Err("no pake login in flight for this session".into());
        };
        self.verify_taken(pending, sid, finish_bytes, device_identity_pubkey_raw)
    }

    /// Verify a finalization against an already-taken pending entry. Split
    /// from [`Self::finish`] so the auth path can consume the slot up front
    /// (one-shot on every outcome) and run its generation/intent checks
    /// between the take and the cryptography.
    pub(crate) fn verify_taken(
        &self,
        pending: Pending,
        sid: &str,
        finish_bytes: &[u8],
        device_identity_pubkey_raw: &[u8],
    ) -> Result<FrozenIntent, String> {
        let finalization = CredentialFinalization::<OmtPake>::deserialize(finish_bytes)
            .map_err(|e| format!("pake finish decode: {e:?}"))?;
        let context = build_context(
            device_identity_pubkey_raw,
            &pending.frozen.transport_transcript_digest,
            sid,
            &pending.frozen.user_pubkey_raw,
            pending.frozen.register_key,
            pending.frozen.auth_issued_at,
        );
        let result = pending.server_login.finish(
            finalization,
            opaque_ke::ServerLoginParameters {
                context: Some(&context),
                identifiers: identifiers(device_identity_pubkey_raw),
            },
        );
        match result {
            Ok(_finish_result) => Ok(pending.frozen),
            Err(e) => Err(format!("pake verify failed: {e:?}")),
        }
    }

    /// Drop everything (`omtc passwd` re-set / `--clear`): a login started
    /// under the old password must never complete afterwards.
    pub fn clear_all(&self) {
        self.inner.lock().unwrap().clear();
    }

    /// Drop the pending entries of one session (store went away mid-login).
    pub fn clear_by_session(&self, sid: &str) {
        self.inner.lock().unwrap().retain(|(s, _), _| s != sid);
    }

    /// Atomically remove and return the pending entry for (sid, browser
    /// ECDH). Expired entries behave as absent. This is the one-shot
    /// consumption primitive every KE3 path funnels through.
    pub(crate) fn take(&self, sid: &str, browser_ecdh_pub: &[u8]) -> Option<Pending> {
        let mut guard = self.inner.lock().unwrap();
        let map = &mut *guard;
        Self::prune_expired(map);
        let key: SlotKey = (sid.to_string(), browser_ecdh_pub.to_vec());
        map.remove(&key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opaque_ke::CredentialResponse;

    fn tmp() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("pake-setup");
        let record = dir.path().join("passwd");
        (dir, setup, record)
    }

    #[test]
    fn register_then_store_is_ready() {
        let (_d, setup, record) = tmp();
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        assert!(pw.bytes().all(|b| b == 0), "password zeroized");
        assert!(matches!(
            store_state_at(&setup, &record),
            StoreState::Ready { .. }
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&setup, &record] {
                let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} must be 0600", p.display());
            }
        }
        clear_at(&setup, &record).unwrap();
        assert!(matches!(
            store_state_at(&setup, &record),
            StoreState::Disabled
        ));
    }

    #[test]
    fn legacy_store_is_refused_not_migrated() {
        let (_d, setup, record) = tmp();
        std::fs::write(&record, "omt-passwd-k1:AAAA").unwrap();
        assert!(matches!(
            store_state_at(&setup, &record),
            StoreState::LegacyFormat
        ));
    }

    #[test]
    fn record_without_setup_is_bad_store_not_autofixed() {
        let (_d, setup, record) = tmp();
        // Register, then lose the setup: refusing beats regenerating.
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        std::fs::remove_file(&setup).unwrap();
        match store_state_at(&setup, &record) {
            StoreState::BadStore(msg) => assert!(msg.contains("re-run"), "{msg}"),
            _ => panic!("expected BadStore"),
        }
    }

    /// Full local login round-trip: the browser-side steps run in-process
    /// (the wasm build replays the same math). Verifies the context/ident
    /// wiring agrees on both sides and that a wrong password fails at KE3.
    #[test]
    fn login_roundtrip_and_wrong_password() {
        let (_d, setup, record) = tmp();
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        let StoreState::Ready { setup, record } = store_state_at(&setup, &record) else {
            panic!("store not ready")
        };

        let device_id = [7u8; 32];
        let digest = [9u8; 32];
        let frozen = FrozenIntent {
            register_key: false,
            auth_issued_at: 42,
            user_pubkey_raw: vec![1; 32],
            browser_ecdh_pub: vec![2; 32],
            transport_transcript_digest: digest.to_vec(),
            record_digest: [0u8; 32],
        };
        let pending = PendingLogins::default();

        let mut rng = OsRng;
        let client =
            opaque_ke::ClientLogin::<OmtPake>::start(&mut rng, b"correct horse battery").unwrap();
        let ke1 = client.message.serialize().to_vec();
        let ke2 = pending
            .begin(
                "sid-1",
                &ke1,
                &setup,
                &record,
                &device_id,
                frozen.clone(),
                || Ok(()),
            )
            .unwrap();

        let context = build_context(
            &device_id,
            &digest,
            "sid-1",
            &frozen.user_pubkey_raw,
            false,
            42,
        );
        let finish = client
            .state
            .finish(
                &mut rng,
                b"correct horse battery",
                CredentialResponse::<OmtPake>::deserialize(&ke2).unwrap(),
                opaque_ke::ClientLoginFinishParameters {
                    context: Some(&context),
                    identifiers: identifiers(&device_id),
                    ksf: Some(&ksf()),
                },
            )
            .unwrap();
        let ke3 = finish.message.serialize().to_vec();
        let got = pending
            .finish("sid-1", &frozen.browser_ecdh_pub, &ke3, &device_id)
            .unwrap();
        assert_eq!(got.auth_issued_at, 42);

        // Wrong password: KE3 fails to verify, and the slot was consumed.
        let mut rng = OsRng;
        let client = opaque_ke::ClientLogin::<OmtPake>::start(&mut rng, b"wrong horse").unwrap();
        let ke1 = client.message.serialize().to_vec();
        let ke2 = pending
            .begin(
                "sid-2",
                &ke1,
                &setup,
                &record,
                &device_id,
                frozen.clone(),
                || Ok(()),
            )
            .unwrap();
        let finish = client.state.finish(
            &mut rng,
            b"wrong horse",
            CredentialResponse::<OmtPake>::deserialize(&ke2).unwrap(),
            opaque_ke::ClientLoginFinishParameters {
                context: Some(&build_context(
                    &device_id,
                    &digest,
                    "sid-2",
                    &frozen.user_pubkey_raw,
                    false,
                    42,
                )),
                identifiers: identifiers(&device_id),
                ksf: Some(&ksf()),
            },
        );
        // A wrong password can fail at client finish (MAC mismatch)…
        if let Ok(finish) = finish {
            let ke3 = finish.message.serialize().to_vec();
            assert!(
                pending
                    .finish("sid-2", &frozen.browser_ecdh_pub, &ke3, &device_id)
                    .is_err()
            );
        }
        // Either way the slot is gone (one-shot).
        assert!(
            pending
                .finish("sid-2", &frozen.browser_ecdh_pub, &[0u8; 8], &device_id)
                .is_err()
        );
    }

    /// Context mismatch = channel transplant: a KE3 computed against a
    /// different context (here: a different transcript digest) must fail
    /// server-side even though the password is right.
    #[test]
    fn context_transplant_is_rejected() {
        let (_d, setup, record) = tmp();
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        let StoreState::Ready { setup, record } = store_state_at(&setup, &record) else {
            panic!("store not ready")
        };
        let device_id = [7u8; 32];
        let digest = [9u8; 32];
        let frozen = FrozenIntent {
            register_key: false,
            auth_issued_at: 1,
            user_pubkey_raw: vec![1; 32],
            browser_ecdh_pub: vec![2; 32],
            transport_transcript_digest: digest.to_vec(),
            record_digest: [0u8; 32],
        };
        let pending = PendingLogins::default();
        let mut rng = OsRng;
        let client =
            opaque_ke::ClientLogin::<OmtPake>::start(&mut rng, b"correct horse battery").unwrap();
        let ke2 = pending
            .begin(
                "sid",
                &client.message.serialize(),
                &setup,
                &record,
                &device_id,
                frozen.clone(),
                || Ok(()),
            )
            .unwrap();
        // Attacker relays the PAKE onto a DIFFERENT outer channel (digest 6):
        // the browser's local context (what it must build from ITS handshake
        // state) no longer matches the context the server froze into KE2, so
        // the client-side MAC check over KE2 fails FIRST — and even a forged
        // KE3 would die at the server's context check in `finish`.
        let finish = client.state.finish(
            &mut rng,
            b"correct horse battery",
            CredentialResponse::<OmtPake>::deserialize(&ke2).unwrap(),
            opaque_ke::ClientLoginFinishParameters {
                context: Some(&build_context(
                    &device_id,
                    &[6u8; 32],
                    "sid",
                    &frozen.user_pubkey_raw,
                    false,
                    1,
                )),
                identifiers: identifiers(&device_id),
                ksf: Some(&ksf()),
            },
        );
        match finish {
            Err(_) => { /* rejected client-side, as it must be */ }
            Ok(finish) => {
                let ke3 = finish.message.serialize().to_vec();
                assert!(
                    pending
                        .finish("sid", &frozen.browser_ecdh_pub, &ke3, &device_id)
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn second_ke1_on_same_slot_is_refused() {
        let (_d, setup, record) = tmp();
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        let StoreState::Ready { setup, record } = store_state_at(&setup, &record) else {
            panic!("store not ready")
        };
        let frozen = FrozenIntent {
            register_key: false,
            auth_issued_at: 1,
            user_pubkey_raw: vec![],
            browser_ecdh_pub: vec![2; 32],
            transport_transcript_digest: vec![9; 32],
            record_digest: [0u8; 32],
        };
        let pending = PendingLogins::default();
        let mut rng = OsRng;
        let client =
            opaque_ke::ClientLogin::<OmtPake>::start(&mut rng, b"correct horse battery").unwrap();
        let ke1 = client.message.serialize().to_vec();
        pending
            .begin(
                "sid",
                &ke1,
                &setup,
                &record,
                &[7u8; 32],
                frozen.clone(),
                || Ok(()),
            )
            .unwrap();
        assert!(
            pending
                .begin("sid", &ke1, &setup, &record, &[7u8; 32], frozen, || Ok(()))
                .is_err()
        );
    }

    #[test]
    fn clear_all_drops_pending() {
        let (_d, setup, record) = tmp();
        let mut pw = "correct horse battery".to_string();
        set_password_at(&setup, &record, &[7u8; 32], &mut pw).unwrap();
        let StoreState::Ready { setup, record } = store_state_at(&setup, &record) else {
            panic!("store not ready")
        };
        let frozen = FrozenIntent {
            register_key: false,
            auth_issued_at: 1,
            user_pubkey_raw: vec![],
            browser_ecdh_pub: vec![2; 32],
            transport_transcript_digest: vec![9; 32],
            record_digest: [0u8; 32],
        };
        let pending = PendingLogins::default();
        let mut rng = OsRng;
        let client =
            opaque_ke::ClientLogin::<OmtPake>::start(&mut rng, b"correct horse battery").unwrap();
        pending
            .begin(
                "sid",
                &client.message.serialize(),
                &setup,
                &record,
                &[7u8; 32],
                frozen,
                || Ok(()),
            )
            .unwrap();
        pending.clear_all();
        assert!(
            pending
                .finish("sid", &[2u8; 32], &[0u8; 8], &[7u8; 32])
                .is_err()
        );
    }
}

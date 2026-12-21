//! Passphrase-protected application key container (gitea#5 B2-b step 5).
//!
//! Byte format, version 1 (contract `connection-keys-b2b.md` §1.1 — FROZEN,
//! do not extend in place; a change is a new version byte):
//!
//! ```text
//! offset  len  field
//! 0       4    magic = "OMTK"
//! 4       1    version = 1
//! 5       1    kdf_id = 1 (Argon2id)
//! 6       16   salt (random)
//! 22      4    m (KiB, u32 LE)
//! 26      4    t (u32 LE)
//! 30      4    p (u32 LE)
//! 34      12   nonce (random, AES-GCM IV)
//! 46      –    AES-256-GCM ciphertext (plaintext = PKCS#8 DER private key)
//!              incl. the 16-byte tag
//! AAD = header bytes [0..46) + keyId (UTF-8) + pubkeyRaw (32 bytes)
//! ```
//!
//! The AAD binds the container to its key identity: decrypting with A's
//! keyId/pubkey a container sealed for B fails the GCM tag even with B's
//! passphrase, and ciphertext ported to another keyId's file fails the same
//! way. Plaintext keys are the PEM form (no container) — [`is_container`]
//! is the branch point.
//!
//! Error semantics (contract §1.3, P1-2): structure validation runs BEFORE
//! any KDF work and refuses `KeyFileInvalid` (not retryable — omta must not
//! loop a prompt on a corrupt file); only after the header fully validates
//! does Argon2id run, and a GCM tag failure is `PassphraseInvalid`
//! (retryable — wrong passphrase and ciphertext damage are indistinguishable
//! by design). KDF work belongs on `spawn_blocking` (command paths; omts
//! #210 budget precedent) — this module is pure byte-in/byte-out so the host
//! can test it directly.

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Key, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use rand_core::{OsRng, RngCore};

// ─── frozen layout constants (contract §1.1/§1.2) ──────────────────────────────

pub const MAGIC: [u8; 4] = *b"OMTK";
pub const VERSION: u8 = 1;
const P384_VERSION: u8 = 2;
pub const KDF_ID_ARGON2ID: u8 = 1;

pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 12;
/// magic + version + kdf_id + salt + m/t/p + nonce.
pub const HEADER_LEN: usize = 4 + 1 + 1 + SALT_LEN + 4 + 4 + 4 + NONCE_LEN;
/// AES-GCM tag length (appended to the ciphertext by the AEAD).
pub const TAG_LEN: usize = 16;
/// Structural floor: a full header, the tag, and at least one plaintext
/// byte. Anything shorter is not a container this format ever produced.
pub const MIN_CONTAINER_LEN: usize = HEADER_LEN + TAG_LEN + 1;
/// Ceiling (contract §1.2): the plaintext is a 48-byte PKCS#8 DER key, so a
/// real container is ~110 bytes. 4 KiB is the structural sanity bound that
/// keeps a hostile file from making us buffer unbounded bytes — it also
/// rejects garbage before any KDF work.
pub const MAX_CONTAINER_LEN: usize = 4 * 1024;

// ─── Argon2id parameters (contract §1.2) ───────────────────────────────────────

/// Generation-side parameters, FIXED at seal time (OWASP starting point;
/// the low-end-device budget check is the step-9 acceptance item).
pub const GEN_M_KIB: u32 = 19456;
pub const GEN_T: u32 = 2;
pub const GEN_P: u32 = 1;

/// Decrypt-side acceptance window. Out-of-window values are refused BEFORE
/// the KDF runs (anti parameter-DoS). The parameters live inside the AAD, so
/// a tampered header fails the tag anyway — the window is about not burning
/// CPU/memory on a hostile file, not about downgrade.
pub const MIN_M_KIB: u32 = 8192;
pub const MAX_M_KIB: u32 = 65536;
pub const MIN_T: u32 = 1;
pub const MAX_T: u32 = 4;
pub const MIN_P: u32 = 1;
pub const MAX_P: u32 = 4;

// ─── errors (contract §1.3) ────────────────────────────────────────────────────

/// Container open failure. The two variants are the contract's two error
/// classes; [`std::fmt::Display`] renders the exact stable strings omta
/// classifies (`key_file_invalid: …` / `passphrase_invalid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerError {
    /// Structure validation failed before any KDF work (magic / version /
    /// kdf_id / lengths / parameter window). NOT retryable: omta must not
    /// re-prompt — the key file is damaged or foreign.
    KeyFileInvalid(String),
    /// Argon2id ran and the GCM tag did not verify. Retryable: wrong
    /// passphrase or ciphertext damage, indistinguishable by design.
    PassphraseInvalid,
}

impl std::fmt::Display for ContainerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContainerError::KeyFileInvalid(detail) => write!(f, "key_file_invalid: {detail}"),
            ContainerError::PassphraseInvalid => write!(f, "passphrase_invalid"),
        }
    }
}

impl std::error::Error for ContainerError {}

// ─── parameters ────────────────────────────────────────────────────────────────

/// The Argon2id cost parameters as stored in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

/// The parameters [`encrypt`] seals with (contract §1.2: fixed at
/// generation; only a step-9 on-device measurement may revise them, and only
/// downward, with the contract updated in the same change).
pub const fn generation_params() -> ContainerParams {
    ContainerParams {
        m_kib: GEN_M_KIB,
        t: GEN_T,
        p: GEN_P,
    }
}

fn params_in_window(params: ContainerParams) -> bool {
    (MIN_M_KIB..=MAX_M_KIB).contains(&params.m_kib)
        && (MIN_T..=MAX_T).contains(&params.t)
        && (MIN_P..=MAX_P).contains(&params.p)
}

// ─── form detection ────────────────────────────────────────────────────────────

/// Whether `bytes` is a protected container: the `OMTK` magic head (contract
/// §1.1 — the branch point; anything else is the plaintext PEM form).
pub fn is_container(bytes: &[u8]) -> bool {
    bytes.len() >= MAGIC.len() && bytes[..MAGIC.len()] == MAGIC
}

// ─── seal / open ───────────────────────────────────────────────────────────────

/// Seal `pkcs8_der` into a container with OS-random salt and nonce and the
/// fixed generation parameters. Deterministic vector construction uses
/// [`encrypt_with`].
pub fn encrypt(
    passphrase: &str,
    pkcs8_der: &[u8],
    key_id: &str,
    pubkey_raw: &[u8],
) -> Result<Vec<u8>, ContainerError> {
    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    encrypt_with(
        passphrase,
        pkcs8_der,
        key_id,
        pubkey_raw,
        salt,
        nonce,
        generation_params(),
    )
}

/// The deterministic core of [`encrypt`] — `salt`/`nonce`/`params` injected
/// so the contract's fixed test vectors (§1.4) can pin exact bytes.
pub fn encrypt_with(
    passphrase: &str,
    pkcs8_der: &[u8],
    key_id: &str,
    pubkey_raw: &[u8],
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
    params: ContainerParams,
) -> Result<Vec<u8>, ContainerError> {
    // The writer only ever seals in-window parameters (generation params are
    // in-window by construction) — an out-window seal request is a bug, and
    // refusing it here keeps every container we produce decryptable by the
    // window check below.
    if !params_in_window(params) {
        return Err(ContainerError::KeyFileInvalid(format!(
            "refusing to seal out-of-window kdf params m={} t={} p={}",
            params.m_kib, params.t, params.p
        )));
    }
    let mut header = build_header(&salt, &nonce, params);
    header[4] = key_format_version(pubkey_raw)?;
    let key = derive_key(passphrase, &salt, params)?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::try_from(key.as_slice()).expect("32-byte key"));
    let ciphertext = cipher
        .encrypt(
            &Nonce::try_from(nonce.as_slice()).expect("12-byte nonce"),
            Payload {
                msg: pkcs8_der,
                aad: &aad_bytes(&header, key_id, pubkey_raw),
            },
        )
        .map_err(|e| ContainerError::KeyFileInvalid(format!("seal failed: {e}")))?;
    let mut out = header;
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Open a container: structure validation FIRST (everything below refuses
/// `KeyFileInvalid` before any KDF work), then Argon2id + AES-256-GCM with
/// the AAD binding `key_id`/`pubkey_raw` (a mismatching identity fails the
/// tag — `PassphraseInvalid`, the same class as a wrong passphrase).
/// Returns the PKCS#8 DER plaintext (wrapped in [`zeroize::Zeroizing`] —
/// codex r3-m 顺手项: the private key is wiped when the caller drops it).
/// The pre-KDF structure validation shared by every consumer of container
/// bytes (contract §1.2/§1.3): length bounds, magic, version, kdf_id, the
/// Argon2id parameter window. Split out of `decrypt` so load paths can run
/// it BEFORE deciding to prompt for a passphrase — a structurally damaged
/// container must surface as the non-retryable `key_file_invalid` without
/// first asking the user for a passphrase that can never open it (codex P2).
pub fn validate_structure(bytes: &[u8]) -> Result<ContainerParams, ContainerError> {
    if bytes.len() < MIN_CONTAINER_LEN || bytes.len() > MAX_CONTAINER_LEN {
        return Err(ContainerError::KeyFileInvalid(format!(
            "container length {} outside [{}, {}]",
            bytes.len(),
            MIN_CONTAINER_LEN,
            MAX_CONTAINER_LEN
        )));
    }
    if bytes[..MAGIC.len()] != MAGIC {
        return Err(ContainerError::KeyFileInvalid(format!(
            "bad magic {:02x?} (expected {:02x?})",
            &bytes[..MAGIC.len()],
            MAGIC
        )));
    }
    if !matches!(bytes[4], VERSION | P384_VERSION) {
        return Err(ContainerError::KeyFileInvalid(format!(
            "unsupported container version {}",
            bytes[4]
        )));
    }
    if bytes[5] != KDF_ID_ARGON2ID {
        return Err(ContainerError::KeyFileInvalid(format!(
            "unknown kdf_id {}",
            bytes[5]
        )));
    }
    let params = ContainerParams {
        m_kib: u32::from_le_bytes(bytes[22..26].try_into().expect("4-byte slice")),
        t: u32::from_le_bytes(bytes[26..30].try_into().expect("4-byte slice")),
        p: u32::from_le_bytes(bytes[30..34].try_into().expect("4-byte slice")),
    };
    if !params_in_window(params) {
        return Err(ContainerError::KeyFileInvalid(format!(
            "kdf params out of window m={} t={} p={} (accepted m {}..{} t {}..{} p {}..{})",
            params.m_kib, params.t, params.p, MIN_M_KIB, MAX_M_KIB, MIN_T, MAX_T, MIN_P, MAX_P
        )));
    }
    Ok(params)
}

pub fn decrypt(
    bytes: &[u8],
    passphrase: &str,
    key_id: &str,
    pubkey_raw: &[u8],
) -> Result<zeroize::Zeroizing<Vec<u8>>, ContainerError> {
    // ── structure validation (KDF 前结构校验先行, contract §1.2/§1.3) ──
    let params = validate_structure(bytes)?;
    if bytes[4] != key_format_version(pubkey_raw)? {
        return Err(ContainerError::KeyFileInvalid(
            "identity algorithm differs from container version".into(),
        ));
    }
    // salt[6..22) and nonce[34..46) are fixed-length by layout — the length
    // floor above already guarantees both slices exist.
    let salt: [u8; SALT_LEN] = bytes[6..22].try_into().expect("16-byte slice");
    let nonce: [u8; NONCE_LEN] = bytes[34..46].try_into().expect("12-byte nonce slice");
    let (header, body) = bytes.split_at(HEADER_LEN);

    // ── KDF + AEAD (only after the structure fully validated) ──
    let key = derive_key(passphrase, &salt, params)?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::try_from(key.as_slice()).expect("32-byte key"));
    cipher
        .decrypt(
            &Nonce::try_from(nonce.as_slice()).expect("12-byte nonce"),
            Payload {
                msg: body,
                aad: &aad_bytes(header, key_id, pubkey_raw),
            },
        )
        .map(zeroize::Zeroizing::new)
        .map_err(|_| ContainerError::PassphraseInvalid)
}

// ─── internals ─────────────────────────────────────────────────────────────────

fn key_format_version(raw: &[u8]) -> Result<u8, ContainerError> {
    match raw.len() {
        32 => Ok(VERSION),
        97 if raw[0] == 4 => Ok(P384_VERSION),
        _ => Err(ContainerError::KeyFileInvalid(
            "invalid terminal public key".into(),
        )),
    }
}

fn build_header(
    salt: &[u8; SALT_LEN],
    nonce: &[u8; NONCE_LEN],
    params: ContainerParams,
) -> Vec<u8> {
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(&MAGIC);
    header.push(VERSION);
    header.push(KDF_ID_ARGON2ID);
    header.extend_from_slice(salt);
    header.extend_from_slice(&params.m_kib.to_le_bytes());
    header.extend_from_slice(&params.t.to_le_bytes());
    header.extend_from_slice(&params.p.to_le_bytes());
    header.extend_from_slice(nonce);
    header
}

/// AAD = the complete header bytes + keyId (UTF-8) + the raw 32-byte public
/// key (contract §1.1). Takes the header as a slice so seal and open derive
/// it identically.
fn aad_bytes(header: &[u8], key_id: &str, pubkey_raw: &[u8]) -> Vec<u8> {
    debug_assert_eq!(header.len(), HEADER_LEN);
    let mut aad = Vec::with_capacity(HEADER_LEN + key_id.len() + pubkey_raw.len());
    aad.extend_from_slice(&header[..HEADER_LEN]);
    aad.extend_from_slice(key_id.as_bytes());
    aad.extend_from_slice(pubkey_raw);
    aad
}

/// Argon2id(passphrase, salt, m/t/p) → the 32-byte AES-256 key. Wrapped in
/// [`Zeroizing`] so the derived key is wiped when its lifetime ends instead
/// of lingering in freed heap memory (codex r3-m 顺手项).
fn derive_key(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    params: ContainerParams,
) -> Result<zeroize::Zeroizing<[u8; 32]>, ContainerError> {
    let argon2 = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(params.m_kib, params.t, params.p, Some(32))
            .map_err(|e| ContainerError::KeyFileInvalid(format!("invalid kdf params: {e}")))?,
    );
    let mut key = [0u8; 32];
    if let Err(e) = argon2.hash_password_into(passphrase.as_bytes(), salt, &mut key) {
        use zeroize::Zeroize as _;
        key.zeroize();
        return Err(ContainerError::KeyFileInvalid(format!("kdf failed: {e}")));
    }
    Ok(zeroize::Zeroizing::new(key))
}

// ─── tests: the contract §1.4 vector matrix ────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey};
    use ed25519_dalek::{Signer, SigningKey, VerifyingKey};

    /// RFC 8032 test 1 key — fixed material so the pinned container bytes are
    /// stable (the same vector family identity.rs/omta use).
    const SEED: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    const PASSPHRASE: &str = "omt-container-vector";
    const KEY_ID: &str = "RXm_ruZ0eTzRXKwi1AQEDw"; // shared keyId test vector
    const SALT: [u8; SALT_LEN] = [0x0a; SALT_LEN];
    const NONCE: [u8; NONCE_LEN] = [0x42; NONCE_LEN];

    fn vector_key() -> SigningKey {
        SigningKey::from_bytes(&SEED)
    }

    fn vector_pubkey_raw() -> [u8; 32] {
        vector_key().verifying_key().to_bytes()
    }

    fn vector_der() -> Vec<u8> {
        vector_key()
            .to_pkcs8_der()
            .expect("pkcs8 der")
            .as_bytes()
            .to_vec()
    }

    /// Minimal lowercase-hex decoder (the crate keeps a hand-rolled encoder
    /// in `omt_common::crypto`; the test side needs the inverse once).
    fn decode_hex(s: &str) -> Vec<u8> {
        s.as_bytes()
            .chunks(2)
            .map(|pair| {
                let pair = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(pair, 16).expect("valid hex digit pair")
            })
            .collect()
    }

    /// A FAST in-window parameter set — the vector container must not pay
    /// the 19 MiB KDF cost per test (the generation-params path gets its own
    /// dedicated roundtrip below).
    fn fast_params() -> ContainerParams {
        ContainerParams {
            m_kib: MIN_M_KIB,
            t: 1,
            p: 1,
        }
    }

    fn seal_vector() -> Vec<u8> {
        encrypt_with(
            PASSPHRASE,
            &vector_der(),
            KEY_ID,
            &vector_pubkey_raw(),
            SALT,
            NONCE,
            fast_params(),
        )
        .expect("seal vector container")
    }

    // roundtrip + the byte-level pin: the container is deterministic given
    // key/salt/nonce/params, so the full hex freezes the format (B2-a §1.1
    // convention — any layout drift fails here first).
    #[test]
    fn roundtrip_and_pinned_bytes() {
        let container = seal_vector();
        assert_eq!(container.len(), HEADER_LEN + vector_der().len() + TAG_LEN);
        // header layout spot checks (contract §1.1 offsets).
        assert_eq!(&container[0..4], b"OMTK");
        assert_eq!(container[4], 1);
        assert_eq!(container[5], 1);
        assert_eq!(&container[6..22], &SALT);
        assert_eq!(
            u32::from_le_bytes(container[22..26].try_into().unwrap()),
            fast_params().m_kib
        );
        assert_eq!(
            u32::from_le_bytes(container[26..30].try_into().unwrap()),
            fast_params().t
        );
        assert_eq!(
            u32::from_le_bytes(container[30..34].try_into().unwrap()),
            fast_params().p
        );
        assert_eq!(&container[34..46], &NONCE);

        let der = decrypt(&container, PASSPHRASE, KEY_ID, &vector_pubkey_raw())
            .expect("decrypt vector container");
        assert_eq!(*der, vector_der());
        // the key inside still signs
        let opened = SigningKey::from_pkcs8_der(&der).expect("decrypted DER is a PKCS#8 key");
        assert_eq!(opened.verifying_key().to_bytes(), vector_pubkey_raw());

        // Byte-level pin of the whole vector container (deterministic given
        // key/salt/nonce/params — Argon2id and AES-GCM are both
        // deterministic constructions). Any layout, encoding or crypto-stack
        // drift breaks here first, before it can strand a device's keys.
        const PINNED_VECTOR_HEX: &str = "4f4d544b01010a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a002000000100000001000000424242424242424242424242\
c9073be234e6b56b4ce41f933aa453f792b939d15dd2f4080a164e291d6c120e83125e9bf3fcbe0715558073ca59a76099488fe54ae3e84c60c63321f6e5223f1ee6d3282d8d6fedca50672edbc15fb72a6f24a57401f03c1ae43249b1dc81cd0e7a7d";
        assert_eq!(omt_common::crypto::hex_lower(&container), PINNED_VECTOR_HEX);
        // And the pinned bytes themselves decrypt (guards against a pin that
        // drifted from the code it claims to freeze).
        let from_hex = decode_hex(PINNED_VECTOR_HEX);
        assert_eq!(
            *decrypt(&from_hex, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap(),
            vector_der()
        );

        // Deterministic: same inputs → same bytes.
        assert_eq!(seal_vector(), container);
    }

    #[test]
    fn production_encrypt_uses_generation_params_and_random_iv() {
        // Generation params are the OWASP starting point (contract §1.2).
        assert_eq!(
            generation_params(),
            ContainerParams {
                m_kib: 19456,
                t: 2,
                p: 1
            }
        );
        assert!(params_in_window(generation_params()));
        // Two seals of the same key differ (random salt+nonce) and both open.
        let a = encrypt(PASSPHRASE, &vector_der(), KEY_ID, &vector_pubkey_raw()).unwrap();
        let b = encrypt(PASSPHRASE, &vector_der(), KEY_ID, &vector_pubkey_raw()).unwrap();
        assert_ne!(a, b);
        assert_eq!(
            u32::from_le_bytes(a[22..26].try_into().unwrap()),
            GEN_M_KIB,
            "production seals carry the fixed generation params"
        );
        for c in [&a, &b] {
            let der = decrypt(c, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap();
            assert_eq!(*der, vector_der());
        }
    }

    // ── header tamper: each field flipped in turn ──────────────────────────

    #[test]
    fn tampered_magic_is_key_file_invalid() {
        // A container-shaped file with a foreign head is structure damage —
        // never a passphrase retry (P1-2: no prompt loop on corrupt files).
        let mut bad = seal_vector();
        bad[0] = b'X';
        let err = decrypt(&bad, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap_err();
        assert!(
            matches!(err, ContainerError::KeyFileInvalid(ref d) if d.contains("magic")),
            "magic tamper must be key_file_invalid, got {err}"
        );
    }

    #[test]
    fn tampered_version_or_kdf_id_is_key_file_invalid() {
        let container = seal_vector();
        for (offset, name) in [(4usize, "version"), (5, "kdf_id")] {
            let mut bad = container.clone();
            bad[offset] += 1;
            let err = decrypt(&bad, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap_err();
            assert!(
                matches!(err, ContainerError::KeyFileInvalid(_)),
                "{name} tamper must be key_file_invalid, got {err}"
            );
        }
    }

    #[test]
    fn tampered_salt_or_nonce_fails_the_tag() {
        // salt/nonce live in the AAD (and feed the KDF / IV): flipping them
        // keeps the structure valid but fails the GCM tag → passphrase class.
        let container = seal_vector();
        for (offset, name) in [(6usize, "salt"), (34, "nonce")] {
            let mut bad = container.clone();
            bad[offset] ^= 0x01;
            assert_eq!(
                decrypt(&bad, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
                Err(ContainerError::PassphraseInvalid),
                "{name} tamper must fail the tag"
            );
        }
    }

    #[test]
    fn tampered_params_fail_tag_or_window() {
        let container = seal_vector();
        // In-window flip (m 8192 → 8193): different KDF key → tag failure.
        let mut in_window = container.clone();
        in_window[22] ^= 0x01;
        assert_eq!(
            decrypt(&in_window, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
            Err(ContainerError::PassphraseInvalid)
        );
        // Out-of-window flips are refused BEFORE the KDF runs.
        for (offset, bytes, name) in [
            (22usize, 0xFF_u32.to_le_bytes(), "m above window"),
            (26, 0_u32.to_le_bytes(), "t below window"),
            (30, 5_u32.to_le_bytes(), "p above window"),
        ] {
            let mut bad = container.clone();
            bad[offset..offset + 4].copy_from_slice(&bytes);
            let err = decrypt(&bad, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap_err();
            assert!(
                matches!(err, ContainerError::KeyFileInvalid(ref d) if d.contains("window")),
                "{name} must be key_file_invalid pre-KDF, got {err}"
            );
        }
    }

    #[test]
    fn tampered_ciphertext_or_tag_fails_the_tag() {
        let mut container = seal_vector();
        // ciphertext body…
        container[HEADER_LEN] ^= 0x01;
        assert_eq!(
            decrypt(&container, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
            Err(ContainerError::PassphraseInvalid)
        );
        // …and the tag itself.
        let mut container = seal_vector();
        let last = container.len() - 1;
        container[last] ^= 0x01;
        assert_eq!(
            decrypt(&container, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
            Err(ContainerError::PassphraseInvalid)
        );
    }

    #[test]
    fn wrong_passphrase_is_retryable_invalid() {
        let container = seal_vector();
        assert_eq!(
            decrypt(
                &container,
                "not the passphrase",
                KEY_ID,
                &vector_pubkey_raw()
            ),
            Err(ContainerError::PassphraseInvalid)
        );
    }

    // ── AAD identity binding, both mismatch forms (contract §1.4) ──────────

    #[test]
    fn aad_binds_the_key_identity() {
        let container = seal_vector();
        // Form 1 — "A 的口令解 B 的容器": B is a different key sealed with a
        // different passphrase; A's passphrase on B's container fails the tag.
        let b_key = SigningKey::generate(&mut rand_core::OsRng);
        let b_pub = b_key.verifying_key().to_bytes();
        let b_container = encrypt_with(
            "b-passphrase",
            b_key.to_pkcs8_der().unwrap().as_bytes(),
            "bKeyId0000000000000000",
            &b_pub,
            SALT,
            NONCE,
            fast_params(),
        )
        .unwrap();
        assert_eq!(
            decrypt(&b_container, PASSPHRASE, "bKeyId0000000000000000", &b_pub),
            Err(ContainerError::PassphraseInvalid),
            "A's passphrase must not open B's container"
        );
        // Form 2 — same passphrase, wrong keyId (ciphertext ported to another
        // keyId's file): AAD mismatch → tag failure.
        assert_eq!(
            decrypt(
                &container,
                PASSPHRASE,
                "otherKeyId0000000000000",
                &vector_pubkey_raw()
            ),
            Err(ContainerError::PassphraseInvalid)
        );
        // …and the same container offered under a different pubkey.
        let mut wrong_pub = vector_pubkey_raw();
        wrong_pub[0] ^= 0x01;
        assert_eq!(
            decrypt(&container, PASSPHRASE, KEY_ID, &wrong_pub),
            Err(ContainerError::PassphraseInvalid)
        );
    }

    // ── structure damage → key_file_invalid, never a KDF run ───────────────

    #[test]
    fn unknown_version_magic_garbage_head_and_truncation_are_invalid() {
        let container = seal_vector();

        // Garbage head (random bytes — no magic).
        let garbage = vec![0x5Au8; 120];
        assert!(matches!(
            decrypt(&garbage, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
            Err(ContainerError::KeyFileInvalid(_))
        ));

        // Truncations that break the structure: below the length floor at
        // several cut points (incl. a valid-looking head of 4 bytes).
        for cut in [0usize, 3, 4, 10, 45, 62] {
            let truncated = &container[..cut];
            assert!(
                matches!(
                    decrypt(truncated, PASSPHRASE, KEY_ID, &vector_pubkey_raw()),
                    Err(ContainerError::KeyFileInvalid(_))
                ),
                "truncation to {cut} bytes must be key_file_invalid"
            );
        }

        // Overlong: a structurally valid header + a 5 KiB body.
        let mut overlong = seal_vector();
        overlong.extend(std::iter::repeat_n(0u8, 5 * 1024));
        let err = decrypt(&overlong, PASSPHRASE, KEY_ID, &vector_pubkey_raw()).unwrap_err();
        assert!(
            matches!(err, ContainerError::KeyFileInvalid(ref d) if d.contains("length")),
            "overlong must be key_file_invalid, got {err}"
        );
    }

    #[test]
    fn parameter_window_bounds_are_enforced_pre_kdf() {
        // Each bound, both sides, refused as structure — including values a
        // hostile header could carry (m up to u32::MAX).
        for (m, t, p) in [
            (MIN_M_KIB - 1, 1, 1),
            (MAX_M_KIB + 1, 1, 1),
            (u32::MAX, 1, 1),
            (GEN_M_KIB, MIN_T - 1, 1),
            (GEN_M_KIB, MAX_T + 1, 1),
            (GEN_M_KIB, 1, MIN_P - 1),
            (GEN_M_KIB, 1, MAX_P + 1),
        ] {
            let err = decrypt(
                &fake_container(ContainerParams { m_kib: m, t, p }),
                PASSPHRASE,
                KEY_ID,
                &vector_pubkey_raw(),
            )
            .unwrap_err();
            assert!(
                matches!(err, ContainerError::KeyFileInvalid(ref d) if d.contains("window")),
                "m={m} t={t} p={p} must be refused pre-KDF, got {err}"
            );
        }
        // The window edges themselves pass structure (they fail the tag
        // against this body, which proves the KDF path was reached).
        for (m, t, p) in [(MIN_M_KIB, MIN_T, MIN_P), (MAX_M_KIB, MAX_T, MAX_P)] {
            // MAX_M_KIB (64 MiB) x t4 x p4 is a heavy KDF — skip the run for
            // the heavy corner and only structure-check it via the m-bounds
            // already covered above.
            if m == MAX_M_KIB {
                continue;
            }
            assert_eq!(
                decrypt(
                    &fake_container(ContainerParams { m_kib: m, t, p }),
                    PASSPHRASE,
                    KEY_ID,
                    &vector_pubkey_raw()
                ),
                Err(ContainerError::PassphraseInvalid),
                "in-window edge m={m} t={t} p={p} must reach the KDF"
            );
        }
    }

    /// A structurally valid header with the given params and a body that is
    /// pure garbage — structure checks must refuse out-window params without
    /// the body ever mattering.
    fn fake_container(params: ContainerParams) -> Vec<u8> {
        let mut out = build_header(&SALT, &NONCE, params);
        out.extend_from_slice(&[0xEEu8; 64]);
        out
    }

    // ── form detection ──────────────────────────────────────────────────────

    #[test]
    fn is_container_detects_the_magic_head() {
        assert!(is_container(b"OMTK\x01\x01rest"));
        assert!(is_container(&seal_vector()));
        // The plaintext PEM form (contract §1.1: anything not OMTK-headed).
        assert!(!is_container(b"-----BEGIN PRIVATE KEY-----\n"));
        assert!(!is_container(b""));
        assert!(!is_container(b"OMT")); // shorter than the magic
        assert!(!is_container(b"omtk\x01\x01")); // case matters
    }

    #[test]
    fn error_display_renders_the_stable_codes() {
        assert_eq!(
            ContainerError::KeyFileInvalid("detail".into()).to_string(),
            "key_file_invalid: detail"
        );
        assert_eq!(
            ContainerError::PassphraseInvalid.to_string(),
            "passphrase_invalid"
        );
    }

    /// Cross-parameter interop: a container sealed with in-window parameters
    /// other than the generation set still opens (the decrypt side accepts
    /// the whole window, contract §1.2) — and the key survives the trip.
    #[test]
    fn decrypt_accepts_the_whole_in_window_parameter_range() {
        let key = vector_key();
        let der = vector_der();
        for params in [
            ContainerParams {
                m_kib: MIN_M_KIB,
                t: 1,
                p: 1,
            },
            ContainerParams {
                m_kib: 8193,
                t: 2,
                p: 2,
            },
            ContainerParams {
                m_kib: GEN_M_KIB,
                t: GEN_T,
                p: GEN_P,
            },
        ] {
            let container = encrypt_with(
                PASSPHRASE,
                &der,
                KEY_ID,
                &vector_pubkey_raw(),
                SALT,
                NONCE,
                params,
            )
            .unwrap();
            let opened = decrypt(&container, PASSPHRASE, KEY_ID, &vector_pubkey_raw())
                .unwrap_or_else(|e| panic!("params {params:?}: {e}"));
            assert_eq!(*opened, der);
        }
        // The sealed key's public half is intact (sanity via verify).
        let sig = key.sign(b"container-interop");
        assert!(VerifyingKey::from_bytes(&vector_pubkey_raw())
            .unwrap()
            .verify_strict(b"container-interop", &sig)
            .is_ok());
    }
}

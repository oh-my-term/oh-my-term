//! omtn↔omtn end-to-end peer transfer (gitea #19).
//!
//! Layering:
//! - [`domains`]: KDF/HMAC/signature domain separation (registered in
//!   `release/docs/kdf-domains.md`).
//! - [`wire`]: handshake bytes and encrypted transport frames
//!   (`[proto_ver][seq][ct_len]` header used as AEAD AAD).
//! - [`identity`]: per-instance Ed25519 peer identity, `peer_id` and
//!   fingerprints.
//! - [`cert`]: `PeerAccountCert` issued by omts and strict validation.
//! - [`handshake`]: three-step authenticated key exchange with a
//!   Commit-Reveal SAS.
//! - [`session`]: transport encryption, sequence discipline, control frames.
//! - [`file`]: streaming file transfer with credit-based backpressure and
//!   strict filename validation.
//! - [`net`]: direct-TCP listener/connector and local address enumeration.
//! - [`store`]: local pairing records.
//! - [`discovery`]: rotating mDNS tags derived from the account LAN key.
//!
//! The crate never forwards payloads through omts and has no relay fallback:
//! a failed direct connection is reported as an error.

pub mod address_lease;
pub mod cert;
pub mod discovery;
pub mod domains;
pub mod engine;
pub mod file;
pub mod handshake;
pub mod identity;
pub mod net;
pub mod session;
pub mod store;
pub mod wire;

/// Independent peer-transfer wire version (not `PROTOCOL`, which tracks the
/// terminal `omt_v3` wire).
pub const PROTOCOL: u16 = 1;

/// Maximum plaintext payload of one transport frame (512 KiB).
pub const MAX_PLAINTEXT_LEN: usize = 512 * 1024;
/// Ciphertext length = plaintext + 16-byte Poly1305 tag.
pub const MAX_CIPHERTEXT_LEN: usize = MAX_PLAINTEXT_LEN + 16;
/// On-wire frame size: 14-byte canonical header + ciphertext.
pub const MAX_FRAME_LEN: usize = 14 + MAX_CIPHERTEXT_LEN;
/// Transport sequence cap per direction; the connection is closed and
/// re-handshaked before it can wrap.
pub const MAX_CONN_SEQ: u64 = 1u64 << 32;

#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
    #[error("peer protocol version {peer} is incompatible with local {local}")]
    VersionIncompatible { peer: u16, local: u16 },
    #[error("authentication failed: {0}")]
    Auth(&'static str),
    #[error("certificate invalid: {0}")]
    Cert(&'static str),
    #[error("peer key mismatch")]
    KeyMismatch,
    #[error("pairing rejected")]
    PairRejected,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, PeerError>;

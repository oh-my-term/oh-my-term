//! Release-host URL defaults used by the self-update flow.
//!
//! SECURITY: the effective Ed25519 pubkey used to verify release manifest
//! signatures is NOT compiled into the binary. It is pinned in
//! `~/.omt/client.conf` as `release_pubkey_b64`, written at `omtc init` time
//! from an out-of-band channel (the `install.sh` rendered and served by the
//! release host). The constants in this file are URL defaults only.
//!
//! Threat model (see `docs/deploy/release-ceremony.md`):
//! - File / release host may be compromised → mitigated by pinned pubkey:
//!   any tampered manifest fails Ed25519 verification
//! - `omts` HTTP API server may be compromised → irrelevant; `omts` never
//!   participates in the release-signing flow and never sees the release key
//! - Release private key lives only in the CI/CD secret store — never on
//!   any public-facing host, never on the release host, never on `omts`
//!
//! Key rotation: signed `next_pubkey` in manifest (convenience path — see
//! `crates/omtc-lib/src/updater.rs`), or re-register via a fresh
//! `curl <release-host>/install.sh | bash` (authoritative, OOB path).

// The URL defaults live in `release_host` (the code-distribution-host
// module); re-exported here for the self-update flow's import path.
pub use crate::release_host::{CANONICAL_FALLBACK_URL, DEFAULT_RELEASE_HOST};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_release_host_is_https() {
        assert!(
            DEFAULT_RELEASE_HOST.starts_with("https://"),
            "DEFAULT_RELEASE_HOST must be HTTPS, got: {DEFAULT_RELEASE_HOST}"
        );
    }

    #[test]
    fn canonical_fallback_is_github_https() {
        assert!(
            CANONICAL_FALLBACK_URL.starts_with("https://github.com/"),
            "CANONICAL_FALLBACK_URL must be github.com HTTPS, got: {CANONICAL_FALLBACK_URL}"
        );
    }
}

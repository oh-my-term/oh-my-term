//! Compile-time constants for the **code distribution host**.
//!
//! Per spec §6.3 and §6.5, `omts` MUST NOT be the code distribution host.
//! Both `omtc` self-update and the redirect target of `/install.sh` on `omts`
//! point at `DEFAULT_RELEASE_HOST`. This constant is baked into the binary at
//! build time and is never read from disk or the network.
//!
//! The release signing pubkey (spec §6.3) lives in a separate module
//! (`release_key.rs`) introduced by a later plan — keep the two concerns
//! split so bumping the host does not imply touching key material.

/// Default release host — the code distribution origin: the public
/// `release-omtc` GitHub repository's "latest" release assets (a FLAT
/// directory — GitHub release assets have no path hierarchy, so every
/// artifact, `metainfo.json` included, sits directly under `…/download/`).
///
/// Used by:
/// - the rendered `install.sh` (release pipeline) as the origin for `omtc`
///   binary downloads;
/// - `omtc` self-update as the default `release_host` upgrade channel
///   (see `omtc_lib::metainfo_upgrade::upgrade_channel`).
///
/// The trailing slash is intentionally omitted; callers append the path with
/// an explicit `/`.
pub const DEFAULT_RELEASE_HOST: &str =
    "https://github.com/oh-my-term/release-omtc/releases/latest/download";

/// Canonical fallback URL — used by `omtc` self-update when the
/// user-configured `release_host` serves an invalid manifest. Kept here so
/// both host strings live next to each other.
pub const CANONICAL_FALLBACK_URL: &str =
    "https://github.com/oh-my-term/release-omtc/releases/latest/download";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_release_host_is_https() {
        assert!(
            DEFAULT_RELEASE_HOST.starts_with("https://"),
            "DEFAULT_RELEASE_HOST must use https, got: {DEFAULT_RELEASE_HOST}"
        );
    }

    #[test]
    fn default_release_host_has_no_trailing_slash() {
        assert!(
            !DEFAULT_RELEASE_HOST.ends_with('/'),
            "DEFAULT_RELEASE_HOST must NOT end with '/', got: {DEFAULT_RELEASE_HOST}"
        );
    }

    /// gitea#14: the distribution origin is the public `release-omtc` repo's
    /// flat "latest" asset directory. Pinning the shape here keeps a typo'd
    /// org/repo pair (which yields a dead channel) out of the binary.
    #[test]
    fn default_release_host_points_at_public_releases_repo() {
        assert_eq!(
            DEFAULT_RELEASE_HOST,
            "https://github.com/oh-my-term/release-omtc/releases/latest/download"
        );
    }

    #[test]
    fn canonical_fallback_matches_default_release_host() {
        assert_eq!(
            CANONICAL_FALLBACK_URL, DEFAULT_RELEASE_HOST,
            "the manifest-path fallback must lead back to the default channel"
        );
    }

    #[test]
    fn canonical_fallback_url_is_https() {
        assert!(
            CANONICAL_FALLBACK_URL.starts_with("https://"),
            "CANONICAL_FALLBACK_URL must use https, got: {CANONICAL_FALLBACK_URL}"
        );
    }
}

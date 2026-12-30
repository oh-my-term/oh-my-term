//! Server-hosted metainfo upgrade flow — schema v2.
//!
//! Operator-controlled upgrade channel. omtc fetches `{server}/metainfo.json`,
//! compares `client_version`, and if the server advertises a newer build, prompts
//! the user (y/N), looks up the binary for the current platform, downloads the
//! artifact (gzip-compressed when a `.gz` entry exists, bare binary otherwise) +
//! inline-signed manifest, verifies the Ed25519 signature against the
//! runtime-pinned release pubkey, sha256-checks the downloaded bytes against the
//! verified manifest, decompresses `.gz` artifacts only AFTER verification, and
//! hands the binary bytes back to the caller for atomic swap.
//!
//! Trust model: metainfo carries an inline Ed25519 signature verified against
//! the runtime-pinned release pubkey (same scheme as per-binary manifests).
//! The per-binary manifests also carry inline signatures and are verified
//! before any bytes are trusted, forming defense-in-depth.
//!
//! Schema-v2 specifics (see `omt_common::metainfo`):
//! - Lookup is by `platform` field (`linux/amd64`, …) AND a version-suffix
//!   match against `client_version` — see [`pick_binary_for_platform`]. The
//!   version filter exists because metainfos sometimes list multiple
//!   historical artifacts per platform; without it, BTreeMap order would
//!   silently downgrade omtc to the oldest version.
//! - The binary URL is `{artifact_base}/{binary_key}` and the manifest URL is
//!   `{artifact_base}/{entry.manifest}`. `{artifact_base}` is the channel base
//!   plus the artifact layout's path prefix — see [`ArtifactLayout`].

use std::io::{BufRead, BufReader, Read, Write};

use crate::updater::{HttpSource, UpdateError};
use crate::verify_manifest::verify_manifest;
use omt_common::crypto::sha256_hex;
use omt_common::metainfo::{Metainfo, VersionCompare, compare_versions};

/// How artifact keys in a metainfo document are turned into URLs.
///
/// The layout follows the config key the channel base came from (gitea#14):
/// both shapes have always existed in the wild, and the metainfo schema stays
/// layout-agnostic (keys are bare filenames), so the *channel* decides.
///
/// - [`ArtifactLayout::Dist`] — server channel. The base is the device's
///   registered omts/omtd host (`client.conf::server_url_cache`) and the
///   signed artifacts live under its `dist/` tree:
///   `{base}/metainfo.json`, `{base}/dist/{key}`.
/// - [`ArtifactLayout::Flat`] — release channel. The base is a flat asset
///   directory (`client.conf::release_host`, e.g. GitHub
///   `releases/latest/download`, which has no path hierarchy): everything —
///   `metainfo.json` included — sits directly under `{base}/`:
///   `{base}/metainfo.json`, `{base}/{key}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactLayout {
    /// Artifacts under `{base}/dist/` (omtd static tree served next to omts).
    Dist,
    /// Artifacts beside `metainfo.json` (GitHub release assets, mirrors of it).
    Flat,
}

impl ArtifactLayout {
    /// Directory the metainfo's artifact keys resolve against, with no
    /// trailing slash.
    pub fn artifact_base(self, channel_base: &str) -> String {
        let base = channel_base.trim_end_matches('/');
        match self {
            Self::Dist => format!("{base}/dist"),
            Self::Flat => base.to_string(),
        }
    }
}

/// Resolve the metainfo upgrade channel from `~/.omt/client.conf`.
///
/// Precedence (gitea#14):
/// 1. `release_host` — the durable release-channel preference written at
///    installation time (the installer passes the host it rendered from) or
///    by hand for self-hosted mirrors. Flat asset layout. This is how NEW
///    installs end up on the default GitHub channel: their client.conf
///    carries `release_host`, older ones do not.
/// 2. `server_url_cache` — legacy server channel (`/dist` layout), unchanged
///    behavior for installs that predate the channel key.
///
/// Empty/whitespace values are treated as unset; both results have no
/// trailing slash. Fail-closed: the caller still verifies every metainfo and
/// manifest against the pinned `release_pubkey_b64`, so a wrong channel can
/// only fail, never install.
pub fn upgrade_channel(
    release_host: Option<&str>,
    server_url_cache: &str,
) -> (String, ArtifactLayout) {
    let host = release_host
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| h.trim_end_matches('/'));
    match host {
        Some(base) => (base.to_string(), ArtifactLayout::Flat),
        None => (
            server_url_cache.trim_end_matches('/').to_string(),
            ArtifactLayout::Dist,
        ),
    }
}

/// [`upgrade_channel`] over the three sources a device may carry, resolving
/// the per-process override against the durable client.conf value:
///
/// `SC_RELEASE_HOST` (env) > `client.conf::release_host` (disk) > legacy
/// server channel (`server_url_cache`). The env value must never be shadowed
/// by the env-snapshot config (`SC_SERVER_URL` alone must not switch a device
/// with a recorded channel back to the server channel), which is why the env
/// and disk values arrive here separately instead of pre-merged.
/// A present-but-blank channel value is "unset", not "clear the channel": it
/// must not shadow the next source down.
fn usable_release_host(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|h| !h.is_empty())
}

pub fn upgrade_channel_from_sources(
    env_release_host: Option<&str>,
    disk_release_host: Option<&str>,
    server_url_cache: &str,
) -> (String, ArtifactLayout) {
    upgrade_channel(
        effective_release_host(env_release_host, disk_release_host).as_deref(),
        server_url_cache,
    )
}

/// The effective RELEASE channel from the per-process override and the
/// durable `client.conf` value: the first usable (non-blank) value, env
/// first. `None` when neither is set — the caller decides its own fallback
/// (the metainfo path falls back to the legacy server channel, the manifest
/// path to [`crate::updater`] official default).
///
/// This is the ONE selection rule both upgrade paths share. It deliberately
/// does NOT special-case the official default host: an explicit
/// `SC_RELEASE_HOST` naming the official channel is a legitimate choice and
/// must beat a recorded mirror, exactly as it does on the metainfo path.
pub fn effective_release_host(
    env_release_host: Option<&str>,
    disk_release_host: Option<&str>,
) -> Option<String> {
    usable_release_host(env_release_host)
        .or_else(|| usable_release_host(disk_release_host))
        .map(str::to_string)
}

/// Inputs to the metainfo-driven upgrade flow.
#[derive(Debug, Clone)]
pub struct MetainfoUpgradeOpts {
    /// Channel base URL (no trailing slash), e.g. `https://omts.example:6443`
    /// (server channel) or
    /// `https://github.com/oh-my-term/release-omtc/releases/latest/download`
    /// (release channel). `metainfo.json` is fetched from
    /// `{channel_base}/metainfo.json`.
    pub channel_base: String,
    /// Where artifacts live relative to [`Self::channel_base`] — must match
    /// the channel (see [`ArtifactLayout`], [`upgrade_channel`]).
    pub artifact_layout: ArtifactLayout,
    /// Current on-disk client version (`omt_common::version::CLIENT`),
    /// possibly overridden at runtime by `OMT_FORCE_VERSION` for test-only
    /// upgrade-path coverage.
    pub current_version: String,
    /// Structured platform key (`linux/amd64`, …). Matches
    /// [`Metainfo::current_platform`].
    pub platform: String,
    /// Base64-encoded Ed25519 release pubkey for inline-manifest
    /// verification. Sourced from `~/.omt/client.conf::release_pubkey_b64`
    /// (written OOB by `omtc init`). Empty string disables verification —
    /// allowed ONLY in tests; production callers MUST supply a real
    /// pubkey or the plan stage will fail closed.
    pub release_pubkey_b64: String,
}

/// Result of a successful metainfo upgrade fetch.
#[derive(Debug)]
pub struct MetainfoUpgradeOutcome {
    pub binary_bytes: Vec<u8>,
    pub from_version: String,
    pub to_version: String,
    pub project_version: String,
}

/// Verified inline manifest metadata needed by callers before binary fetch and
/// after a successful swap.
#[derive(Debug, Clone)]
pub struct VerifiedMetainfoManifest {
    pub sha256: String,
    pub version: String,
    pub next_pubkey_b64: String,
    pub next_pubkey: [u8; 32],
}

/// What the metainfo flow decided to do, before any user prompting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetainfoDecision {
    /// Server has a newer build; download URLs + sha256 attached.
    UpgradeAvailable {
        from: String,
        to: String,
        project_version: String,
        /// Absolute URL of the versioned binary
        /// (`{artifact_base}/{binary_key}`).
        download_url: String,
        /// Absolute URL of the inline-signed manifest
        /// (`{artifact_base}/{entry.manifest}`).
        manifest_url: String,
        sha256: String,
        size: u64,
    },
    /// Versions match; nothing to do.
    UpToDate(String),
    /// Local build is newer than what's published. Don't auto-downgrade; warn.
    Ahead { current: String, published: String },
    /// Either side is unparseable. Caller should log raw values and bail.
    Unknown { current: String, published: String },
}

/// Structured upgrade plan for the platform-match path.
///
/// Returned by the pure-logic [`plan_upgrade`] helper so callers (and
/// tests) can assert on exact field values without spinning up a
/// mock HTTP source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradePlan {
    pub binary_key: String,
    pub binary_sha256: String,
    pub binary_size: u64,
    pub manifest_name: String,
    pub target_version: String,
}

/// Pure planner: given a parsed metainfo doc + current version + platform,
/// return an [`UpgradePlan`] or `None`. `None` means "nothing to do" for any
/// reason (up-to-date, local ahead, platform missing, version strings
/// unparseable).
///
/// This is the test-friendly entry point for Task 4. The IO-driven flow
/// below ([`plan_metainfo_upgrade`]) layers HTTP fetches on top.
pub fn plan_upgrade(m: &Metainfo, current_version: &str, platform: &str) -> Option<UpgradePlan> {
    match compare_versions(current_version, &m.client_version) {
        VersionCompare::Upgrade { .. } => {}
        _ => return None,
    }
    let (key, entry) = pick_binary_for_platform(m, platform)?;
    Some(UpgradePlan {
        binary_key: key.to_string(),
        binary_sha256: entry.sha256.clone(),
        binary_size: entry.size,
        manifest_name: entry.manifest.clone(),
        target_version: m.client_version.clone(),
    })
}

/// Find the omtc binary in `m.binaries` matching `platform` and the
/// metainfo's advertised `client_version`. Returns `None` if no such
/// entry exists.
///
/// `omtc upgrade` only swaps the omtc binary, so launcher entries
/// (`omtc-launcher-*`) are excluded — they share `platform` with their
/// omtc sibling, so a launcher entry would otherwise be a valid match
/// here. The version-suffix predicate refuses entries that don't match
/// the advertised `client_version`: without it, BTreeMap iteration
/// returned the lexicographically-first key (typically the oldest
/// version) and silently downgraded omtc. The sibling defenses live in
/// [`Metainfo::find_binary_for_platform`] (same version filter, no
/// launcher rule) and `scripts/release/build-metainfo.py` (server-side
/// filter at metainfo emit time).
fn pick_binary_for_platform<'a>(
    m: &'a Metainfo,
    platform: &str,
) -> Option<(&'a str, &'a omt_common::metainfo::BinaryEntry)> {
    let suffix = format!("-v{}", m.client_version);
    let suffix_exe = format!("-v{}.exe", m.client_version);
    let is_candidate = |k: &str| {
        k.starts_with("omtc-")
            && !k.starts_with("omtc-launcher-")
            && (k.ends_with(&suffix)
                || k.ends_with(&suffix_exe)
                || k.ends_with(&format!("{suffix}.gz"))
                || k.ends_with(&format!("{suffix_exe}.gz")))
    };
    // Prefer the gzip-compressed artifact; fall back to the bare binary so a
    // metainfo published before the .gz rollout (or during the bare+gz
    // transition, when only the bare twin is present) still upgrades.
    // Old omtc binaries only know the bare suffixes, so they keep matching
    // the bare twin and never pick up a `.gz` entry by accident.
    m.binaries
        .iter()
        .find(|(k, v)| v.platform == platform && is_candidate(k) && k.ends_with(".gz"))
        .or_else(|| {
            m.binaries
                .iter()
                .find(|(k, v)| v.platform == platform && is_candidate(k))
        })
        .map(|(k, v)| (k.as_str(), v))
}

fn fetch_metainfo_at_url<S: HttpSource>(
    url: &str,
    src: &S,
    release_pubkey_b64: &str,
) -> Result<Metainfo, UpdateError> {
    if release_pubkey_b64.trim().is_empty() {
        return Err(UpdateError::ManifestParse(
            "release pubkey is required to verify signed metainfo (empty pin)".into(),
        ));
    }
    let bytes = src.fetch(url)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| UpdateError::ManifestParse(format!("metainfo not utf-8: {e}")))?;
    let metainfo =
        Metainfo::parse(&bytes).map_err(|e| UpdateError::ManifestParse(e.to_string()))?;
    if metainfo.signature.is_some() {
        verify_manifest(text, release_pubkey_b64)
            .map_err(|e| UpdateError::ManifestParse(format!("metainfo signature: {e}")))?;
        eprintln!("[upgrade] metainfo signature verified");
    } else {
        return Err(UpdateError::ManifestParse(
            "metainfo.json has no signature but release pubkey is configured".into(),
        ));
    }
    Ok(metainfo)
}

/// Fetch and parse `{server}/metainfo.json`, verifying its inline Ed25519
/// signature against the release pubkey. An EMPTY pubkey is fail-closed:
/// unsigned metainfo must never be accepted silently at the library level
/// (issue #184 N3) — callers that legitimately have no pin must opt out
/// explicitly before reaching this function.
pub fn fetch_server_metainfo<S: HttpSource>(
    channel_base: &str,
    src: &S,
    release_pubkey_b64: &str,
) -> Result<Metainfo, UpdateError> {
    let base = channel_base.trim_end_matches('/');
    let url = format!("{base}/metainfo.json");
    fetch_metainfo_at_url(&url, src, release_pubkey_b64)
}

/// Decide what to do without downloading the binary yet — separates the
/// "should we upgrade?" logic from the IO-heavy download path so callers can
/// prompt the user before pulling megabytes.
pub fn plan_metainfo_upgrade<S: HttpSource>(
    opts: &MetainfoUpgradeOpts,
    src: &S,
) -> Result<MetainfoDecision, UpdateError> {
    plan_metainfo_target(opts, src, None)
}

pub fn plan_metainfo_target<S: HttpSource>(
    opts: &MetainfoUpgradeOpts,
    src: &S,
    target: Option<&str>,
) -> Result<MetainfoDecision, UpdateError> {
    let base = opts.channel_base.trim_end_matches('/');
    let metainfo = if let Some(version) = target
        && !base.ends_with(&format!("/releases/download/v{version}"))
    {
        // Flat omtd mirrors co-host stable `metainfo.json` alongside per-version
        // signed catalogs (`metainfo-v<ver>.json`), so check the versioned
        // catalog first and fall back to `metainfo.json` for single-version channels.
        let versioned_url = format!("{base}/metainfo-v{version}.json");
        match fetch_metainfo_at_url(&versioned_url, src, &opts.release_pubkey_b64) {
            Ok(m) => m,
            Err(_) => fetch_server_metainfo(&opts.channel_base, src, &opts.release_pubkey_b64)?,
        }
    } else {
        fetch_server_metainfo(&opts.channel_base, src, &opts.release_pubkey_b64)?
    };
    if let Some(version) = target {
        if version != metainfo.client_version {
            return Err(UpdateError::ManifestParse(format!(
                "requested omtc {version}, signed channel offers {}", metainfo.client_version
            )));
        }
        if version != opts.current_version {
            crate::updater::assert_newer_version(&opts.current_version, version)?;
        }
    } else if metainfo.client_version.contains('-') {
        return Err(UpdateError::ManifestParse("pre-release requires --version".into()));
    }
    match compare_versions(&opts.current_version, &metainfo.client_version) {
        VersionCompare::UpToDate(v) => Ok(MetainfoDecision::UpToDate(v)),
        VersionCompare::Ahead {
            current,
            metainfo: m,
        } => Ok(MetainfoDecision::Ahead {
            current,
            published: m,
        }),
        VersionCompare::Unknown {
            current,
            metainfo: m,
        } => Ok(MetainfoDecision::Unknown {
            current,
            published: m,
        }),
        VersionCompare::Upgrade { from, to } => {
            let (binary_key, entry) = pick_binary_for_platform(&metainfo, &opts.platform)
                .ok_or_else(|| {
                    UpdateError::ManifestParse(format!(
                        "metainfo: no omtc binary for platform {} matching client_version {}",
                        opts.platform, metainfo.client_version
                    ))
                })?;
            let base = opts.artifact_layout.artifact_base(&opts.channel_base);
            let download_url = format!("{base}/{binary_key}");
            let manifest_url = format!("{base}/{}", entry.manifest);
            Ok(MetainfoDecision::UpgradeAvailable {
                from,
                to,
                project_version: metainfo.project_version.clone(),
                download_url,
                manifest_url,
                sha256: entry.sha256.clone(),
                size: entry.size,
            })
        }
    }
}

/// Download the inline-signed manifest at `manifest_url`, verify its
/// Ed25519 signature against `release_pubkey_b64`, and return the verified
/// `sha256` field from the manifest body.
///
/// The signature is verified BEFORE trusting any field in the manifest
/// body — so this is the authoritative source of the binary's expected
/// SHA-256, not the metainfo's (unsigned) copy. The `expected_sha_from_metainfo`
/// argument is compared to the manifest's `sha256` as an extra consistency
/// check; a mismatch means either a stale metainfo or a stale manifest, and
/// we fail closed.
pub fn fetch_and_verify_manifest<S: HttpSource>(
    src: &S,
    manifest_url: &str,
    release_pubkey_b64: &str,
    expected_sha_from_metainfo: &str,
    expected_version_from_metainfo: &str,
    current_version: &str,
) -> Result<String, UpdateError> {
    Ok(fetch_and_verify_manifest_details(
        src,
        manifest_url,
        release_pubkey_b64,
        expected_sha_from_metainfo,
        expected_version_from_metainfo,
        current_version,
    )?
    .sha256)
}

/// Fetch an inline-signed manifest, verify its signature and structural
/// next-pubkey hash, and return the verified fields needed by the metainfo
/// upgrade flow.
pub fn fetch_and_verify_manifest_details<S: HttpSource>(
    src: &S,
    manifest_url: &str,
    release_pubkey_b64: &str,
    expected_sha_from_metainfo: &str,
    expected_version_from_metainfo: &str,
    current_version: &str,
) -> Result<VerifiedMetainfoManifest, UpdateError> {
    let manifest_bytes = src.fetch(manifest_url)?;
    let manifest_text = std::str::from_utf8(&manifest_bytes)
        .map_err(|e| UpdateError::ManifestParse(format!("manifest not utf-8: {e}")))?;
    let _parsed = verify_manifest(manifest_text, release_pubkey_b64)
        .map_err(|e| UpdateError::ManifestParse(format!("manifest verify: {e}")))?;
    let manifest = crate::updater::Manifest::parse(&manifest_bytes)?;
    manifest.verify_next_pubkey_hash()?;
    crate::updater::assert_newer_version(current_version, &manifest.version)?;
    if manifest.version != expected_version_from_metainfo {
        return Err(UpdateError::ManifestParse(format!(
            "manifest version {} does not match metainfo client_version {}",
            manifest.version, expected_version_from_metainfo
        )));
    }
    let sha = manifest.sha256.as_str();
    if sha.eq_ignore_ascii_case(expected_sha_from_metainfo) {
        eprintln!("[upgrade] manifest signature verified (sha256 match with metainfo)");
        let next_pubkey = manifest.decoded_next_pubkey()?;
        Ok(VerifiedMetainfoManifest {
            sha256: sha.to_string(),
            version: manifest.version,
            next_pubkey,
            next_pubkey_b64: manifest.next_pubkey,
        })
    } else {
        Err(UpdateError::Sha256Mismatch {
            expected: expected_sha_from_metainfo.to_string(),
            actual: sha.to_string(),
        })
    }
}

/// Upper bound on the decompressed omtc binary. Release binaries are tens of
/// MB; this cap only exists so a malicious gzip bomb cannot turn a verified
/// small artifact into unbounded memory. Not a trust check — the trust check
/// is the Ed25519 manifest signature over the exact (compressed) bytes.
const MAX_DECOMPRESSED_BINARY_BYTES: u64 = 256 * 1024 * 1024;

/// Download the artifact at `download_url`, verify its sha256 matches
/// `expected` (the signature covers these compressed bytes, so verification
/// happens BEFORE any decompression — the gzip parser never sees unverified
/// input), decompress `.gz` artifacts with a size cap, and return the binary
/// bytes. Caller is responsible for the atomic swap.
pub fn fetch_and_verify_binary<S: HttpSource>(
    src: &S,
    download_url: &str,
    expected_sha256: &str,
) -> Result<Vec<u8>, UpdateError> {
    let bytes = src.fetch(download_url)?;
    let got = sha256_hex(&bytes);
    if got != expected_sha256.to_ascii_lowercase() {
        return Err(UpdateError::Sha256Mismatch {
            expected: expected_sha256.to_string(),
            actual: got,
        });
    }
    eprintln!("[upgrade] sha256 match ({got})");
    if download_url.ends_with(".gz") {
        let binary = decompress_gzip_with_cap(&bytes, MAX_DECOMPRESSED_BINARY_BYTES)?;
        eprintln!(
            "[upgrade] decompressed {} -> {} bytes",
            bytes.len(),
            binary.len()
        );
        Ok(binary)
    } else {
        Ok(bytes)
    }
}

/// Inflate a gzip stream, refusing outputs beyond `cap` bytes.
fn decompress_gzip_with_cap(compressed: &[u8], cap: u64) -> Result<Vec<u8>, UpdateError> {
    let mut decoder = flate2::read::GzDecoder::new(compressed);
    let mut out = Vec::new();
    decoder
        .by_ref()
        .take(cap)
        .read_to_end(&mut out)
        .map_err(|e| UpdateError::Decompress(e.to_string()))?;
    // `take` hides an over-long stream behind a clean EOF; one more read
    // tells us whether the inner stream really ended at the cap.
    let mut extra = [0u8; 1];
    match decoder.read(&mut extra) {
        Ok(0) => {}
        Ok(_) => {
            return Err(UpdateError::Decompress(format!(
                "decompressed artifact exceeds {cap} byte cap"
            )));
        }
        Err(e) => return Err(UpdateError::Decompress(e.to_string())),
    }
    Ok(out)
}

/// One-shot helper that executes plan + manifest-verify + download in a
/// single call. Returns `Ok(None)` for non-actionable decisions
/// (UpToDate / Ahead / Unknown). Useful for tests; production `main.rs`
/// uses the split form so it can prompt between plan and download.
pub fn run_metainfo_upgrade<S: HttpSource>(
    opts: &MetainfoUpgradeOpts,
    src: &S,
) -> Result<Option<MetainfoUpgradeOutcome>, UpdateError> {
    match plan_metainfo_upgrade(opts, src)? {
        MetainfoDecision::UpgradeAvailable {
            from,
            to,
            project_version,
            download_url,
            manifest_url,
            sha256,
            ..
        } => {
            let verified_sha = fetch_and_verify_manifest(
                src,
                &manifest_url,
                &opts.release_pubkey_b64,
                &sha256,
                &to,
                &opts.current_version,
            )?;
            let bytes = fetch_and_verify_binary(src, &download_url, &verified_sha)?;
            eprintln!("[upgrade] downloading {download_url}");
            Ok(Some(MetainfoUpgradeOutcome {
                binary_bytes: bytes,
                from_version: from,
                to_version: to,
                project_version,
            }))
        }
        _ => Ok(None),
    }
}

/// Generic y/N prompt. Returns true only for explicit `y` or `Y`. Empty input
/// or anything else defaults to false (safer for an action that swaps a
/// running binary).
pub fn prompt_yes_no<R: Read, W: Write>(
    question: &str,
    input: R,
    mut out: W,
) -> std::io::Result<bool> {
    write!(out, "{question} [y/N]: ")?;
    out.flush()?;
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let t = line.trim();
    Ok(t == "y" || t == "Y")
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};
    use omt_common::canonical_json::canonicalize;
    use omt_common::metainfo::Metainfo;
    use std::collections::HashMap;
    use std::sync::Mutex;

    const SAMPLE_V2: &str = r#"{
  "schema_version": 2,
  "project_version": "3.26.0",
  "client_version": "3.26.0",
  "generated_at": "2026-04-23T09:00:00Z",
  "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}, "sha256":{}},
  "install_sh": "install-v3.26.0.sh",
  "binaries": {
    "omtc-linux-amd64-v3.26.0":   {"sha256":"aa","size":100,"manifest":"omtc-linux-amd64-v3.26.0.manifest.json",  "platform":"linux/amd64"},
    "omtc-linux-arm64-v3.26.0":   {"sha256":"bb","size":200,"manifest":"omtc-linux-arm64-v3.26.0.manifest.json",  "platform":"linux/arm64"},
    "omtc-windows-amd64-v3.26.0.exe": {"sha256":"cc","size":300,"manifest":"omtc-windows-amd64-v3.26.0.exe.manifest.json","platform":"windows/amd64"}
  }
}"#;

    // ---- plan_upgrade (pure) ------------------------------------------------

    #[test]
    fn plan_picks_amd64_on_amd64() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "linux/amd64").unwrap();
        assert_eq!(plan.binary_key, "omtc-linux-amd64-v3.26.0");
        assert_eq!(plan.manifest_name, "omtc-linux-amd64-v3.26.0.manifest.json");
        assert_eq!(plan.binary_sha256, "aa");
        assert_eq!(plan.binary_size, 100);
        assert_eq!(plan.target_version, "3.26.0");
    }

    #[test]
    fn plan_picks_arm64_on_arm64() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "linux/arm64").unwrap();
        assert_eq!(plan.binary_key, "omtc-linux-arm64-v3.26.0");
    }

    #[test]
    fn plan_picks_windows_exe_on_windows() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "windows/amd64").unwrap();
        assert_eq!(plan.binary_key, "omtc-windows-amd64-v3.26.0.exe");
    }

    #[test]
    fn plan_none_if_current_equals_latest() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        assert!(plan_upgrade(&m, "3.26.0", "linux/amd64").is_none());
    }

    #[test]
    fn plan_none_if_current_newer_than_metainfo() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        assert!(plan_upgrade(&m, "3.27.0", "linux/amd64").is_none());
    }

    #[test]
    fn plan_fails_on_unknown_platform() {
        let m: Metainfo = serde_json::from_str(SAMPLE_V2).unwrap();
        assert!(plan_upgrade(&m, "3.25.0", "macos/arm64").is_none());
    }

    /// Reproduces the prod regression: a metainfo that lists multiple
    /// versioned binaries for the same platform must resolve to the one
    /// matching `client_version`, not whichever key sorts first in the
    /// underlying BTreeMap. Before the fix, this picked
    /// `omtc-linux-amd64-v3.26.2` and silently downgraded omtc.
    #[test]
    fn plan_picks_current_version_when_multiple_versions_present() {
        let metainfo_json = r#"{
  "schema_version": 2,
  "project_version": "3.31.0",
  "client_version": "3.34.0",
  "generated_at": "2026-04-25T07:00:00Z",
  "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}, "sha256":{}},
  "install_sh": "install-v3.34.0.sh",
  "binaries": {
    "omtc-linux-amd64-v3.26.2":   {"sha256":"old","size":1,"manifest":"omtc-linux-amd64-v3.26.2.manifest.json","platform":"linux/amd64"},
    "omtc-linux-amd64-v3.30.0":   {"sha256":"mid","size":2,"manifest":"omtc-linux-amd64-v3.30.0.manifest.json","platform":"linux/amd64"},
    "omtc-linux-amd64-v3.34.0":   {"sha256":"new","size":3,"manifest":"omtc-linux-amd64-v3.34.0.manifest.json","platform":"linux/amd64"},
    "omtc-launcher-linux-amd64-v3.34.0": {"sha256":"lnc","size":4,"manifest":"omtc-launcher-linux-amd64-v3.34.0.manifest.json","platform":"linux/amd64"},
    "omtc-windows-amd64-v3.26.2.exe": {"sha256":"wo","size":5,"manifest":"omtc-windows-amd64-v3.26.2.exe.manifest.json","platform":"windows/amd64"},
    "omtc-windows-amd64-v3.34.0.exe": {"sha256":"wn","size":6,"manifest":"omtc-windows-amd64-v3.34.0.exe.manifest.json","platform":"windows/amd64"}
  }
}"#;
        let m: Metainfo = serde_json::from_str(metainfo_json).unwrap();

        let linux = plan_upgrade(&m, "3.32.0", "linux/amd64").unwrap();
        assert_eq!(linux.binary_key, "omtc-linux-amd64-v3.34.0");
        assert_eq!(linux.target_version, "3.34.0");

        let windows = plan_upgrade(&m, "3.32.0", "windows/amd64").unwrap();
        assert_eq!(windows.binary_key, "omtc-windows-amd64-v3.34.0.exe");
    }

    /// Companion test for the IO-layered planner. Mock metainfo lists an
    /// older version that sorts first; the URL we hand to the downloader
    /// must point at the current-version binary.
    #[test]
    fn plan_metainfo_upgrade_skips_stale_entries() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let metainfo_json = br#"{
  "schema_version": 2,
  "project_version": "3.31.0",
  "client_version": "3.34.0",
  "generated_at": "2026-04-25T07:00:00Z",
  "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}, "sha256":{}},
  "install_sh": "install-v3.34.0.sh",
  "binaries": {
    "omtc-linux-amd64-v3.26.2": {"sha256":"old","size":1,"manifest":"omtc-linux-amd64-v3.26.2.manifest.json","platform":"linux/amd64"},
    "omtc-linux-amd64-v3.34.0": {"sha256":"new","size":3,"manifest":"omtc-linux-amd64-v3.34.0.manifest.json","platform":"linux/amd64"}
  }
}"#;
        let mut src = MockSource::new();
        // Sign the handwritten multi-entry body so it passes the (now
        // mandatory, issue #184 N3) inline signature check.
        let mut body: serde_json::Value = serde_json::from_slice(metainfo_json.as_slice()).unwrap();
        let sig = sk.sign(&canonicalize(&body));
        body["signature"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        );
        src.set(
            "https://srv.test/metainfo.json",
            serde_json::to_vec(&body).unwrap(),
        );
        let plan = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.32.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap();
        match plan {
            MetainfoDecision::UpgradeAvailable {
                download_url,
                manifest_url,
                ..
            } => {
                assert_eq!(
                    download_url,
                    "https://srv.test/dist/omtc-linux-amd64-v3.34.0"
                );
                assert_eq!(
                    manifest_url,
                    "https://srv.test/dist/omtc-linux-amd64-v3.34.0.manifest.json"
                );
            }
            other => panic!("expected UpgradeAvailable, got {other:?}"),
        }
    }

    /// gitea#14: the release channel (client.conf `release_host`) is a FLAT
    /// asset directory — GitHub `releases/latest/download` has no path
    /// hierarchy, so the metainfo and both artifacts sit directly under the
    /// base. The Dist prefix must NOT leak into these URLs.
    #[test]
    fn plan_builds_flat_urls_for_release_channel() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let base = "https://github.com/oh-my-term/release-omtc/releases/latest/download";
        let metainfo_json = br#"{
  "schema_version": 2,
  "project_version": "3.86.30",
  "client_version": "3.86.30",
  "generated_at": "2026-09-18T07:00:00Z",
  "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}, "sha256":{}},
  "install_sh": "install-v3.86.30.sh",
  "binaries": {
    "omtc-linux-amd64-v3.86.30.gz": {"sha256":"new","size":3,"manifest":"omtc-linux-amd64-v3.86.30.manifest.json","platform":"linux/amd64"}
  }
}"#;
        let mut src = MockSource::new();
        let mut body: serde_json::Value = serde_json::from_slice(metainfo_json.as_slice()).unwrap();
        let sig = sk.sign(&canonicalize(&body));
        body["signature"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        );
        src.set(
            &format!("{base}/metainfo.json"),
            serde_json::to_vec(&body).unwrap(),
        );
        let plan = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: base.to_string(),
                artifact_layout: ArtifactLayout::Flat,
                current_version: "3.86.29".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap();
        match plan {
            MetainfoDecision::UpgradeAvailable {
                download_url,
                manifest_url,
                ..
            } => {
                assert_eq!(download_url, format!("{base}/omtc-linux-amd64-v3.86.30.gz"));
                assert_eq!(
                    manifest_url,
                    format!("{base}/omtc-linux-amd64-v3.86.30.manifest.json")
                );
            }
            other => panic!("expected UpgradeAvailable, got {other:?}"),
        }
    }

    /// The channel, not the URL shape, decides the layout: a server channel
    /// base is always joined with `/dist`, even when it carries a path prefix
    /// of its own.
    #[test]
    fn artifact_base_follows_layout() {
        assert_eq!(
            ArtifactLayout::Dist.artifact_base("https://omts.example:6443"),
            "https://omts.example:6443/dist"
        );
        assert_eq!(
            ArtifactLayout::Dist.artifact_base("https://host.example/omt/"),
            "https://host.example/omt/dist"
        );
        assert_eq!(
            ArtifactLayout::Flat.artifact_base("https://mirror.example.com/omt/"),
            "https://mirror.example.com/omt"
        );
    }

    /// Channel resolution (gitea#14): `release_host` wins and always means the
    /// flat release channel; without it the legacy server channel is kept so
    /// pre-channel installs keep their exact upgrade URLs.
    #[test]
    fn upgrade_channel_prefers_release_host() {
        let github = "https://github.com/oh-my-term/release-omtc/releases/latest/download";
        assert_eq!(
            upgrade_channel(Some(github), "https://omts.example:6443"),
            (github.to_string(), ArtifactLayout::Flat)
        );
        // normalization: whitespace + trailing slash must not reach the URLs.
        assert_eq!(
            upgrade_channel(Some(&format!("{github}/")), "https://omts.example"),
            (github.to_string(), ArtifactLayout::Flat)
        );
        assert_eq!(
            upgrade_channel(
                Some("  https://mirror.example.com/omt  "),
                "https://omts.example"
            ),
            (
                "https://mirror.example.com/omt".to_string(),
                ArtifactLayout::Flat
            )
        );
        // Empty/whitespace = not recorded → legacy server channel, byte-for-byte
        // the URLs old installs have always used.
        assert_eq!(
            upgrade_channel(None, "https://omts.example:6443/"),
            (
                "https://omts.example:6443".to_string(),
                ArtifactLayout::Dist
            )
        );
        assert_eq!(
            upgrade_channel(Some(""), "https://omts.example"),
            ("https://omts.example".to_string(), ArtifactLayout::Dist)
        );
        assert_eq!(
            upgrade_channel(Some("   "), "https://omts.example"),
            ("https://omts.example".to_string(), ArtifactLayout::Dist)
        );
        // Nothing recorded anywhere → empty base: the caller's "no channel
        // configured" signal (a release-channel device never needs the
        // registered omts URL, only the server channel does).
        assert_eq!(
            upgrade_channel(None, ""),
            (String::new(), ArtifactLayout::Dist)
        );
    }

    /// The per-process override must win over the durable value, and the
    /// durable value must survive an env snapshot that only names the omts
    /// host (SC_SERVER_URL alone used to shadow a recorded channel).
    #[test]
    fn upgrade_channel_from_sources_prefers_env_then_disk() {
        let github = "https://github.com/oh-my-term/release-omtc/releases/latest/download";
        let mirror = "https://mirror.example.com/omt";
        assert_eq!(
            upgrade_channel_from_sources(Some(mirror), Some(github), "https://omts.example"),
            (mirror.to_string(), ArtifactLayout::Flat)
        );
        assert_eq!(
            upgrade_channel_from_sources(Some("   "), Some(github), "https://omts.example"),
            (github.to_string(), ArtifactLayout::Flat)
        );
        assert_eq!(
            upgrade_channel_from_sources(None, Some(github), "https://omts.example"),
            (github.to_string(), ArtifactLayout::Flat)
        );
        assert_eq!(
            upgrade_channel_from_sources(None, None, "https://omts.example"),
            ("https://omts.example".to_string(), ArtifactLayout::Dist)
        );
    }

    /// The shared release-channel pick (used by BOTH upgrade paths) has no
    /// official-host special case: an explicit env value naming the official
    /// channel is a real choice and must beat a recorded mirror. Filtering it
    /// out made the manifest path resolve env=official + disk=mirror to the
    /// MIRROR — the opposite of the metainfo path's answer for the same
    /// inputs.
    #[test]
    fn effective_release_host_keeps_official_as_explicit_choice() {
        let official = omt_common::release_key::DEFAULT_RELEASE_HOST;
        let mirror = "https://mirror.example.com/omt";
        // env wins over disk, whatever the values are.
        assert_eq!(
            effective_release_host(Some(official), Some(mirror)).as_deref(),
            Some(official)
        );
        assert_eq!(
            effective_release_host(Some(mirror), Some(official)).as_deref(),
            Some(mirror)
        );
        // disk-only, including the official channel as the recorded value.
        assert_eq!(
            effective_release_host(None, Some(official)).as_deref(),
            Some(official)
        );
        // The value is handed back verbatim (both consumers trim a trailing
        // slash themselves); only blank values are dropped as "unset".
        assert_eq!(
            effective_release_host(Some(&format!("{official}/")), None).as_deref(),
            Some(format!("{official}/")).as_deref(),
        );
        assert_eq!(
            effective_release_host(Some("   "), Some(mirror)).as_deref(),
            Some(mirror)
        );
        assert_eq!(effective_release_host(None, None), None);
    }

    // ---- mock source for IO paths -------------------------------------------

    struct MockSource {
        responses: HashMap<String, Result<Vec<u8>, UpdateError>>,
        log: Mutex<Vec<String>>,
    }
    impl MockSource {
        fn new() -> Self {
            Self {
                responses: HashMap::new(),
                log: Mutex::new(Vec::new()),
            }
        }
        fn set(&mut self, url: &str, body: Vec<u8>) {
            self.responses.insert(url.to_string(), Ok(body));
        }
        fn fail(&mut self, url: &str, msg: &str) {
            self.responses
                .insert(url.to_string(), Err(UpdateError::Network(msg.to_string())));
        }
    }
    impl HttpSource for MockSource {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
            self.log.lock().unwrap().push(url.to_string());
            match self.responses.get(url) {
                Some(Ok(b)) => Ok(b.clone()),
                Some(Err(e)) => Err(match e {
                    UpdateError::Network(m) => UpdateError::Network(m.clone()),
                    _ => UpdateError::Network("mock".into()),
                }),
                None => Err(UpdateError::Network(format!("unmocked: {url}"))),
            }
        }
    }

    /// Build a v2 metainfo pointing at a single binary sha (unsigned).
    fn make_metainfo_v2(
        client_version: &str,
        binary_key: &str,
        platform: &str,
        binary_bytes: &[u8],
    ) -> Vec<u8> {
        make_metainfo_v2_impl(client_version, binary_key, platform, binary_bytes, None)
    }

    /// Build a signed v2 metainfo.
    fn make_signed_metainfo_v2(
        client_version: &str,
        binary_key: &str,
        platform: &str,
        binary_bytes: &[u8],
        sk: &SigningKey,
    ) -> Vec<u8> {
        make_metainfo_v2_impl(client_version, binary_key, platform, binary_bytes, Some(sk))
    }

    fn make_metainfo_v2_impl(
        client_version: &str,
        binary_key: &str,
        platform: &str,
        binary_bytes: &[u8],
        sk: Option<&SigningKey>,
    ) -> Vec<u8> {
        let sha = sha256_hex(binary_bytes);
        let size = binary_bytes.len();
        let mut body: serde_json::Value = serde_json::json!({
            "schema_version": 2,
            "project_version": "3.26.0",
            "client_version": client_version,
            "generated_at": "2026-04-23T09:30:00Z",
            "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
            "install_sh": format!("install-v{client_version}.sh"),
            "binaries": {
                binary_key: {"sha256": sha, "size": size, "manifest": format!("{binary_key}.manifest.json"), "platform": platform}
            }
        });
        if let Some(sk) = sk {
            let canonical = canonicalize(&body);
            let sig = sk.sign(&canonical);
            body["signature"] = serde_json::Value::String(
                base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            );
        }
        serde_json::to_vec(&body).unwrap()
    }

    fn ephemeral_pubkey_b64() -> (SigningKey, String) {
        let sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(sk.verifying_key().to_bytes());
        (sk, b64)
    }

    /// Build an inline-signed manifest matching `verify_manifest` / PR 4.
    fn make_signed_manifest(sha: &str, sk: &SigningKey) -> Vec<u8> {
        make_signed_manifest_for_version(sha, "3.26.0", sk)
    }

    fn make_signed_manifest_for_version(sha: &str, version: &str, sk: &SigningKey) -> Vec<u8> {
        let next_pubkey = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let next_raw = base64::engine::general_purpose::STANDARD
            .decode(next_pubkey)
            .unwrap();
        let next_pubkey_hash = sha256_hex(&next_raw);
        let body = serde_json::json!({
            "sha256": sha,
            "version": version,
            "built_at": 1_776_869_703_i64,
            "next_pubkey": next_pubkey,
            "next_pubkey_hash": next_pubkey_hash,
        });
        let canonical = canonicalize(&body);
        let sig = sk.sign(&canonical);
        let mut full = body;
        full["signature"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        );
        serde_json::to_vec(&full).unwrap()
    }

    // ---- plan_metainfo_upgrade IO paths -------------------------------------

    #[test]
    fn plan_returns_uptodate_when_versions_match() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"BIN-3.26.0";
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        let plan = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.26.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap();
        assert!(matches!(plan, MetainfoDecision::UpToDate(v) if v == "3.26.0"));
    }

    #[test]
    fn signed_prerelease_requires_exact_target() {
        let (sk, pk) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let version = "3.26.0-beta.1";
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(version, "omtc-linux-amd64-v3.26.0-beta.1", "linux/amd64", b"bin", &sk),
        );
        let opts = MetainfoUpgradeOpts {
            channel_base: "https://srv.test".into(),
            artifact_layout: ArtifactLayout::Flat,
            current_version: "3.25.0".into(),
            platform: "linux/amd64".into(),
            release_pubkey_b64: pk,
        };
        assert!(plan_metainfo_upgrade(&opts, &src).is_err());
        assert!(plan_metainfo_target(&opts, &src, Some("3.26.0")).is_err());
        assert!(matches!(
            plan_metainfo_target(&opts, &src, Some(version)).unwrap(),
            MetainfoDecision::UpgradeAvailable { to, .. } if to == version
        ));
    }

    #[test]
    fn plan_returns_upgrade_with_dist_prefixed_url() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"NEW-BIN";
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        let plan = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap();
        match plan {
            MetainfoDecision::UpgradeAvailable {
                from,
                to,
                download_url,
                manifest_url,
                sha256,
                size,
                ..
            } => {
                assert_eq!(from, "3.25.0");
                assert_eq!(to, "3.26.0");
                assert_eq!(
                    download_url,
                    "https://srv.test/dist/omtc-linux-amd64-v3.26.0"
                );
                assert_eq!(
                    manifest_url,
                    "https://srv.test/dist/omtc-linux-amd64-v3.26.0.manifest.json"
                );
                assert_eq!(sha256, sha256_hex(bin));
                assert_eq!(size, bin.len() as u64);
            }
            other => panic!("expected UpgradeAvailable, got {other:?}"),
        }
    }

    #[test]
    fn plan_marks_local_ahead_no_downgrade() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.25.0",
                "omtc-linux-amd64-v3.25.0",
                "linux/amd64",
                b"x",
                &sk,
            ),
        );
        let plan = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.26.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap();
        assert!(matches!(plan, MetainfoDecision::Ahead { .. }));
    }

    #[test]
    fn plan_errors_when_platform_missing() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                b"x",
                &sk,
            ),
        );
        let err = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "solaris/sparc".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    #[test]
    fn plan_propagates_network_error() {
        let (_sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.fail("https://srv.test/metainfo.json", "connection refused");
        let err = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::Network(_)));
    }

    #[test]
    fn plan_rejects_unparseable_metainfo() {
        let (_sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set("https://srv.test/metainfo.json", b"not json".to_vec());
        let err = plan_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    // ---- manifest + binary verify ------------------------------------------

    #[test]
    fn fetch_and_verify_manifest_happy_path() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let sha = "deadbeef".to_string();
        src.set(
            "https://srv.test/dist/x.manifest.json",
            make_signed_manifest(&sha, &sk),
        );
        let out = fetch_and_verify_manifest(
            &src,
            "https://srv.test/dist/x.manifest.json",
            &pk_b64,
            &sha,
            "3.26.0",
            "3.25.0",
        )
        .unwrap();
        assert_eq!(out, sha);
    }

    #[test]
    fn fetch_and_verify_manifest_details_returns_rotation_pubkey() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let sha = "deadbeef".to_string();
        src.set(
            "https://srv.test/dist/x.manifest.json",
            make_signed_manifest(&sha, &sk),
        );
        let out = fetch_and_verify_manifest_details(
            &src,
            "https://srv.test/dist/x.manifest.json",
            &pk_b64,
            &sha,
            "3.26.0",
            "3.25.0",
        )
        .unwrap();
        assert_eq!(out.sha256, sha);
        assert_eq!(out.version, "3.26.0");
        assert_eq!(
            out.next_pubkey_b64,
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        );
        assert_eq!(out.next_pubkey, [0u8; 32]);
    }

    #[test]
    fn fetch_and_verify_manifest_rejects_wrong_key() {
        let (sk, _real_pk_b64) = ephemeral_pubkey_b64();
        let (_other_sk, other_pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let sha = "cafef00d".to_string();
        src.set(
            "https://srv.test/dist/x.manifest.json",
            make_signed_manifest(&sha, &sk),
        );
        let err = fetch_and_verify_manifest(
            &src,
            "https://srv.test/dist/x.manifest.json",
            &other_pk_b64,
            &sha,
            "3.26.0",
            "3.25.0",
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    #[test]
    fn fetch_and_verify_manifest_rejects_sha_mismatch_with_metainfo() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let manifest_sha = "aaaaaaaa".to_string();
        let metainfo_sha = "bbbbbbbb".to_string();
        src.set(
            "https://srv.test/dist/x.manifest.json",
            make_signed_manifest(&manifest_sha, &sk),
        );
        let err = fetch_and_verify_manifest(
            &src,
            "https://srv.test/dist/x.manifest.json",
            &pk_b64,
            &metainfo_sha,
            "3.26.0",
            "3.25.0",
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::Sha256Mismatch { .. }));
    }

    #[test]
    fn fetch_and_verify_binary_accepts_matching_sha256() {
        let mut src = MockSource::new();
        let bin = b"VERIFIED-BINARY";
        let url = "https://srv.test/dist/omtc-linux-amd64-v3.26.0";
        src.set(url, bin.to_vec());
        let bytes = fetch_and_verify_binary(&src, url, &sha256_hex(bin)).unwrap();
        assert_eq!(bytes, bin);
    }

    #[test]
    fn fetch_and_verify_binary_rejects_sha256_mismatch() {
        let mut src = MockSource::new();
        let bin = b"REAL";
        let url = "https://srv.test/dist/omtc-linux-amd64-v3.26.0";
        src.set(url, bin.to_vec());
        let wrong_sha = "f".repeat(64);
        let err = fetch_and_verify_binary(&src, url, &wrong_sha).unwrap_err();
        assert!(matches!(err, UpdateError::Sha256Mismatch { .. }));
    }

    /// Build a two-entry metainfo body with arbitrary keys/entries.
    fn make_metainfo_two_binaries(
        client_version: &str,
        a: (&str, &str, &[u8]),
        b: (&str, &str, &[u8]),
    ) -> Vec<u8> {
        let entry = |(key, platform, bytes): (&str, &str, &[u8])| {
            serde_json::json!({
                "sha256": sha256_hex(bytes),
                "size": bytes.len(),
                "manifest": format!("{key}.manifest.json"),
                "platform": platform,
            })
        };
        let body = serde_json::json!({
            "schema_version": 2,
            "project_version": "3.26.0",
            "client_version": client_version,
            "generated_at": "2026-09-08T00:00:00Z",
            "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
            "install_sh": format!("install-v{client_version}.sh"),
            "binaries": { a.0: entry(a), b.0: entry(b) },
        });
        serde_json::to_vec(&body).unwrap()
    }

    // ---- gzip artifacts ------------------------------------------------------

    #[test]
    fn plan_prefers_gz_artifact_when_bare_and_gz_coexist() {
        let bin = b"BARE-BYTES";
        let gz = b"GZ-BYTES";
        let m: Metainfo = serde_json::from_slice(&make_metainfo_two_binaries(
            "3.26.0",
            ("omtc-linux-amd64-v3.26.0", "linux/amd64", bin),
            ("omtc-linux-amd64-v3.26.0.gz", "linux/amd64", gz),
        ))
        .unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "linux/amd64").unwrap();
        assert_eq!(plan.binary_key, "omtc-linux-amd64-v3.26.0.gz");
        assert_eq!(plan.binary_sha256, sha256_hex(gz));
    }

    #[test]
    fn plan_prefers_windows_exe_gz_twin() {
        let bin = b"WIN-BARE";
        let gz = b"WIN-GZ";
        let m: Metainfo = serde_json::from_slice(&make_metainfo_two_binaries(
            "3.26.0",
            ("omtc-windows-amd64-v3.26.0.exe", "windows/amd64", bin),
            ("omtc-windows-amd64-v3.26.0.exe.gz", "windows/amd64", gz),
        ))
        .unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "windows/amd64").unwrap();
        assert_eq!(plan.binary_key, "omtc-windows-amd64-v3.26.0.exe.gz");
    }

    #[test]
    fn plan_falls_back_to_bare_when_only_bare_published() {
        // Pre-gz-rollout metainfo: only the bare twin exists.
        let m: Metainfo = serde_json::from_slice(&make_metainfo_two_binaries(
            "3.26.0",
            ("omtc-linux-amd64-v3.26.0", "linux/amd64", b"bare"),
            ("omtc-linux-arm64-v3.26.0", "linux/arm64", b"other"),
        ))
        .unwrap();
        let plan = plan_upgrade(&m, "3.25.0", "linux/amd64").unwrap();
        assert_eq!(plan.binary_key, "omtc-linux-amd64-v3.26.0");
    }

    fn gz_of(payload: &[u8]) -> Vec<u8> {
        use flate2::write::GzEncoder;
        use std::io::Write as _;
        let mut enc = GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(payload).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn fetch_and_verify_binary_decompresses_gz_after_sha_check() {
        let mut src = MockSource::new();
        let bin = b"GZ-UPGRADE-PAYLOAD";
        let gz = gz_of(bin);
        let url = "https://srv.test/dist/omtc-linux-amd64-v3.26.0.gz";
        // The manifest sha covers the COMPRESSED bytes; the sha check must run
        // on them (verify-before-decompress) and the return value is the
        // decompressed binary.
        src.set(url, gz.clone());
        let bytes = fetch_and_verify_binary(&src, url, &sha256_hex(&gz)).unwrap();
        assert_eq!(bytes, bin);
    }

    #[test]
    fn fetch_and_verify_binary_rejects_corrupt_gz_payload() {
        let mut src = MockSource::new();
        let bin = b"PAYLOAD";
        let url = "https://srv.test/dist/omtc-linux-amd64-v3.26.0.gz";
        // sha matches what we were told to expect, but the bytes are not gzip
        // at all — the decompressor must fail closed instead of panicking.
        src.set(url, b"not-gzip-at-all".to_vec());
        let err = fetch_and_verify_binary(&src, url, &sha256_hex(b"not-gzip-at-all")).unwrap_err();
        assert!(matches!(err, UpdateError::Decompress(_)));
        let _ = bin;
    }

    #[test]
    fn decompress_gzip_refuses_output_beyond_cap() {
        let bomb = gz_of(&vec![0u8; 4096]);
        let err = decompress_gzip_with_cap(&bomb, 16).unwrap_err();
        assert!(matches!(err, UpdateError::Decompress(_)));
        // Same payload under a generous cap inflates fine.
        assert_eq!(
            decompress_gzip_with_cap(&bomb, u64::MAX).unwrap(),
            vec![0u8; 4096]
        );
    }

    #[test]
    fn run_end_to_end_upgrade_downloads_gz_artifact() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"NEW-GZ-BIN-3.26.0";
        let gz = gz_of(bin);
        let metainfo = {
            let entry = serde_json::json!({
                "sha256": sha256_hex(&gz),
                "size": gz.len(),
                "manifest": "omtc-linux-amd64-v3.26.0.gz.manifest.json",
                "platform": "linux/amd64",
            });
            let mut body = serde_json::json!({
                "schema_version": 2,
                "project_version": "3.26.0",
                "client_version": "3.26.0",
                "generated_at": "2026-09-08T00:00:00Z",
                "ui": {"entry":{"terminal":"ui/t.html","admin":"ui/a.html","trusted_devices":"ui/td.html"}},
                "install_sh": "install-v3.26.0.sh",
                "binaries": { "omtc-linux-amd64-v3.26.0.gz": entry },
            });
            let canonical = canonicalize(&body);
            let sig = sk.sign(&canonical);
            body["signature"] = serde_json::Value::String(
                base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            );
            serde_json::to_vec(&body).unwrap()
        };
        src.set("https://srv.test/metainfo.json", metainfo);
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0.gz.manifest.json",
            make_signed_manifest(&sha256_hex(&gz), &sk),
        );
        src.set("https://srv.test/dist/omtc-linux-amd64-v3.26.0.gz", gz);
        let outcome = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap()
        .expect("upgrade outcome");
        assert_eq!(outcome.binary_bytes, bin);
    }

    // ---- end-to-end run -----------------------------------------------------

    #[test]
    fn run_end_to_end_upgrade_succeeds() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"NEW-BIN-3.26.0";
        let bin_sha = sha256_hex(bin);
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0.manifest.json",
            make_signed_manifest(&bin_sha, &sk),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0",
            bin.to_vec(),
        );
        let outcome = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap()
        .expect("upgrade outcome");
        assert_eq!(outcome.binary_bytes, bin);
        assert_eq!(outcome.from_version, "3.25.0");
        assert_eq!(outcome.to_version, "3.26.0");
    }

    #[test]
    fn run_returns_none_when_uptodate() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                b"bin",
                &sk,
            ),
        );
        let outcome = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.26.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64.clone(),
            },
            &src,
        )
        .unwrap();
        assert!(outcome.is_none());
        // And confirm we never tried to download the binary.
        let log = src.log.lock().unwrap();
        assert!(!log.iter().any(|u| u.contains("/dist/")));
    }

    #[test]
    fn run_rejects_corrupted_binary_download() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let real_bin = b"REAL-3.26.0";
        let trojan = b"TROJAN-DIFFERENT";
        let real_sha = sha256_hex(real_bin);
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                real_bin,
                &sk,
            ),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0.manifest.json",
            make_signed_manifest(&real_sha, &sk),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0",
            trojan.to_vec(),
        );
        let err = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::Sha256Mismatch { .. }));
    }

    #[test]
    fn run_rejects_replayed_manifest_version_from_metainfo() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"NEW-BIN-3.27.0";
        let sha = sha256_hex(bin);
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.27.0",
                "omtc-linux-amd64-v3.27.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.27.0.manifest.json",
            make_signed_manifest_for_version(&sha, "3.26.0", &sk),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.27.0",
            bin.to_vec(),
        );

        let err = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap_err();

        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    #[test]
    fn run_rejects_signed_manifest_not_newer_than_current() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"NEW-BIN-SAME-VERSION";
        let sha = sha256_hex(bin);
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.27.0",
                "omtc-linux-amd64-v3.27.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.27.0.manifest.json",
            make_signed_manifest_for_version(&sha, "3.25.0", &sk),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.27.0",
            bin.to_vec(),
        );

        let err = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap_err();

        assert!(matches!(err, UpdateError::Downgrade { .. }));
    }

    // ---- metainfo signature verification ----------------------------------------

    #[test]
    fn fetch_metainfo_rejects_unsigned_when_pubkey_configured() {
        let (_sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_metainfo_v2("3.26.0", "omtc-linux-amd64-v3.26.0", "linux/amd64", b"bin"),
        );
        let err = fetch_server_metainfo("https://srv.test", &src, &pk_b64).unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
        let msg = format!("{err}");
        assert!(
            msg.contains("no signature"),
            "expected 'no signature', got: {msg}"
        );
    }

    #[test]
    fn fetch_metainfo_accepts_signed_with_correct_key() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                b"bin",
                &sk,
            ),
        );
        let m = fetch_server_metainfo("https://srv.test", &src, &pk_b64).unwrap();
        assert_eq!(m.client_version, "3.26.0");
    }

    #[test]
    fn fetch_metainfo_rejects_wrong_key() {
        let (sk, _real_pk) = ephemeral_pubkey_b64();
        let (_other_sk, other_pk) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                b"bin",
                &sk,
            ),
        );
        let err = fetch_server_metainfo("https://srv.test", &src, &other_pk).unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    #[test]
    fn fetch_metainfo_fails_closed_on_empty_pubkey() {
        // Issue #184 N3: the library must never silently accept unsigned
        // metainfo because the caller passed an empty pin. The omtc CLI's
        // own "could not resolve release pubkey" guard stays as the outer
        // layer; this is the fail-closed inner invariant.
        let mut src = MockSource::new();
        src.set(
            "https://srv.test/metainfo.json",
            make_metainfo_v2("3.26.0", "omtc-linux-amd64-v3.26.0", "linux/amd64", b"bin"),
        );
        let err = fetch_server_metainfo("https://srv.test", &src, "").unwrap_err();
        assert!(matches!(err, UpdateError::ManifestParse(_)));
    }

    #[test]
    fn run_end_to_end_with_signed_metainfo() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let bin = b"SIGNED-META-BIN";
        let bin_sha = sha256_hex(bin);
        src.set(
            "https://srv.test/metainfo.json",
            make_signed_metainfo_v2(
                "3.26.0",
                "omtc-linux-amd64-v3.26.0",
                "linux/amd64",
                bin,
                &sk,
            ),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0.manifest.json",
            make_signed_manifest(&bin_sha, &sk),
        );
        src.set(
            "https://srv.test/dist/omtc-linux-amd64-v3.26.0",
            bin.to_vec(),
        );
        let outcome = run_metainfo_upgrade(
            &MetainfoUpgradeOpts {
                channel_base: "https://srv.test".into(),
                artifact_layout: ArtifactLayout::Dist,
                current_version: "3.25.0".into(),
                platform: "linux/amd64".into(),
                release_pubkey_b64: pk_b64,
            },
            &src,
        )
        .unwrap()
        .expect("upgrade outcome");
        assert_eq!(outcome.binary_bytes, bin);
    }

    #[test]
    fn plan_metainfo_target_prefers_versioned_catalog_in_flat_mirror() {
        let (sk, pk_b64) = ephemeral_pubkey_b64();
        let mut src = MockSource::new();
        let stable_bin = b"STABLE-BIN";
        let beta_bin = b"BETA-BIN";
        src.set(
            "https://mirror.test/share/omtd/dist/metainfo.json",
            make_signed_metainfo_v2(
                "5.13.2",
                "omtc-linux-amd64-v5.13.2.gz",
                "linux/amd64",
                stable_bin,
                &sk,
            ),
        );
        src.set(
            "https://mirror.test/share/omtd/dist/metainfo-v5.13.3-beta.1.json",
            make_signed_metainfo_v2(
                "5.13.3-beta.1",
                "omtc-linux-amd64-v5.13.3-beta.1.gz",
                "linux/amd64",
                beta_bin,
                &sk,
            ),
        );
        let opts = MetainfoUpgradeOpts {
            channel_base: "https://mirror.test/share/omtd/dist".into(),
            artifact_layout: ArtifactLayout::Flat,
            current_version: "5.13.2".into(),
            platform: "linux/amd64".into(),
            release_pubkey_b64: pk_b64,
        };
        let decision = plan_metainfo_target(&opts, &src, Some("5.13.3-beta.1")).unwrap();
        match decision {
            MetainfoDecision::UpgradeAvailable {
                to, download_url, ..
            } => {
                assert_eq!(to, "5.13.3-beta.1");
                assert_eq!(
                    download_url,
                    "https://mirror.test/share/omtd/dist/omtc-linux-amd64-v5.13.3-beta.1.gz"
                );
            }
            other => panic!("expected UpgradeAvailable, got {other:?}"),
        }
    }

    #[test]
    fn prompt_yes_no_accepts_y() {
        let input = std::io::Cursor::new(b"y\n".to_vec());
        let mut out = Vec::new();
        assert!(prompt_yes_no("Upgrade?", input, &mut out).unwrap());
    }

    #[test]
    fn prompt_yes_no_defaults_to_no_on_empty() {
        for r in ["\n", "n\n", "N\n", "no\n", "maybe\n", "yes\n"] {
            let input = std::io::Cursor::new(r.as_bytes().to_vec());
            let mut out = Vec::new();
            assert!(
                !prompt_yes_no("Upgrade?", input, &mut out).unwrap(),
                "{r:?} must NOT confirm"
            );
        }
    }
}

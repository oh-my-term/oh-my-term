//! Installer download capability — omtn owns the mechanics, omta the
//! policy (the AGENTS.md capability-boundary rule, applied to the omtd
//! download channel). The download modal composes these commands; omtn
//! enforces the trust chain regardless of what the page asks for:
//!
//! 1. [`installer_metainfo_verify`] fetches `metainfo.json` itself and
//!    verifies its inline Ed25519 signature against the EFFECTIVE release
//!    pin — the user-configurable OTA pin (rotatable only through the
//!    gated `omta_update_set_config`) with the compile-time builtin as
//!    the default. Page-supplied hashes are never trusted: the signed
//!    document is the only source of artifact sha256/size, and the
//!    returned token is the only way to start a download.
//! 2. [`installer_download_start`] streams the artifact from a URL derived
//!    natively from the verified metainfo URL (the page only names the
//!    artifact key): the official GitHub flat channel maps the key to its
//!    component repo, a self-hosted channel keeps the metainfo's own
//!    `dist/` directory. It emits `installer-download-progress`
//!    events for omta's progress popup, and enforces the signed
//!    sha256/size binding before the bytes count as verified.
//! 3. [`installer_download_save`] offers the save dialog for VERIFIED
//!    downloads only; [`installer_download_cancel`] aborts and cleans up.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// metainfo.json is a small signed document; anything larger is not one.
const METAINFO_BYTE_CAP: usize = 1024 * 1024;
/// Hard stop even if the signed size were missing — the signed size is
/// authoritative, this only bounds a broken/malicious server mid-flight.
const ARTIFACT_BYTE_CAP: u64 = 4 * 1024 * 1024 * 1024;
/// Upper bound `installer_download_save` waits for an in-flight download
/// to reach its terminal state before giving up (slow links; the artifact
/// cap above bounds how long a healthy download can take).
const DOWNLOAD_SAVE_WAIT_CAP: Duration = Duration::from_secs(30 * 60);
/// How long a verified-metainfo token may sit unused before downloads
/// against it are refused (the page re-verifies per download session).
const VERIFY_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
pub struct InstallerState {
    metainfos: Arc<Mutex<HashMap<String, VerifiedMetainfo>>>,
    downloads: Arc<Mutex<HashMap<String, InstallerDownload>>>,
}

struct VerifiedMetainfo {
    /// Validated https URL the signed document was fetched from; the
    /// artifact URL is derived from it (its own base, or the official
    /// component-repo anchor), never taken from the page.
    metainfo_url: String,
    binaries: std::collections::BTreeMap<String, omt_common::metainfo::BinaryEntry>,
    /// The release pin this document verified against, base64. The SSH
    /// installer pins the target to THIS key, not to whatever the global
    /// setting says at install time (the user may rotate it in between).
    release_pin_b64: String,
    created_at: Instant,
}

struct InstallerDownload {
    /// Window label of the caller that started this download. Every later
    /// read/save/reveal/cancel/SSH-package lookup must match it, so a page
    /// in another profile cannot act on an id it merely observed.
    owner: String,
    artifact_key: String,
    /// Trust inputs captured at start from the metainfo this caller
    /// verified. The SSH installer consumes these, never a global
    /// "newest metainfo carrying this key" lookup (issue #18 review).
    sha256: String,
    metainfo_base: String,
    /// Release pin captured with the same verified metainfo as `sha256`.
    release_pin_b64: String,
    staging_path: PathBuf,
    verified: bool,
    /// Where `installer_download_save` copied the verified bytes, if the
    /// user already picked a destination. Kept on the registry entry (not
    /// the filesystem) so `installer_download_reveal` can resolve the path
    /// from the download id alone — never from page-supplied strings.
    saved_path: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    created_at: Instant,
}

#[derive(Clone, Serialize)]
pub struct InstallerBinaryView {
    pub key: String,
    pub sha256: String,
    pub size: u64,
    pub platform: String,
}

#[derive(Clone, Serialize)]
pub struct InstallerMetainfoView {
    pub token: String,
    pub project_version: String,
    pub binaries: Vec<InstallerBinaryView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changelog: Option<omt_common::metainfo::BilingualChangelog>,
}

#[derive(Clone, Serialize)]
pub struct InstallerDownloadProgress {
    pub download_id: String,
    pub artifact_key: String,
    /// downloading | done | failed | cancelled
    pub state: String,
    pub received: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub percent: f64,
    pub error: Option<String>,
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn new_installer_token() -> String {
    use rand_core::RngCore;
    let mut bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut bytes);
    hex_lower(&bytes)
}

/// The effective release pin: the locally configured (gated) pin if set,
/// else the compile-time builtin. Users may rotate the pin via omta's
/// update-channel settings; installer verification follows it. Both shells
/// persist that config natively (desktop config file / Android
/// EncryptedSharedPreferences) — this hook reads the stored copy.
pub(crate) fn effective_release_pin() -> Result<[u8; 32], String> {
    #[cfg(desktop)]
    let pinned = crate::current_omta_update_config()?.pinned_pubkey_b64;
    // Stored pin first, builtin release pubkey as the fallback — the same
    // effective view the update-channel commands present, so a fresh
    // install (nothing stored yet) still verifies against the embedded key.
    #[cfg(target_os = "android")]
    let pinned = crate::effective_omta_update_config()?.pinned_pubkey_b64;
    decode_pin(pinned)
}

/// Resolve a finished, verified download for the SSH-install channel
/// (gitea oh-my-term#5). Returns (staging_path, sha256, artifact_key,
/// metainfo_base, release_pin_b64). The staging file stays put (the TTL sweeper owns its
/// cleanup); the SSH engine reads the bytes and re-verifies the hash.
///
/// `verified == true` means the staged bytes already matched the SIGNED
/// manifest sha256 at download time; the sha256 returned here comes from
/// that same verified metainfo, so the SSH push carries the signed hash
/// end-to-end. Pages can only reach this by download id — never a path.
/// Dist base of a (possibly cache-busted) metainfo URL. The catalog URL
/// the page passes carries `?nocache=…` — the query must go BEFORE
/// cutting the `/metainfo.json` tail, or the whole URL (query included)
/// rides into channel B as the release host and fails register's
/// validation (codex review P1).
fn is_valid_metainfo_filename(file: &str) -> bool {
    if file == "metainfo.json" {
        return true;
    }
    file.strip_prefix("metainfo-v")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|ver| omt_common::metainfo::release_version(ver).is_some())
}

fn metainfo_base_url(url: &str) -> String {
    let trimmed = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    if let Some((base, file)) = trimmed.rsplit_once('/') {
        if is_valid_metainfo_filename(file) {
            return base.to_string();
        }
    }
    trimmed.to_string()
}

pub(crate) fn resolve_verified_download(
    state: &InstallerState,
    download_id: &str,
    owner: &str,
) -> Result<(PathBuf, String, String, String, String), String> {
    // Trust inputs were pinned on the download record when it STARTED from
    // the metainfo THIS caller verified. Never consult the global metainfo
    // table here: another profile verifying a different mirror of the same
    // artifact would otherwise change this install's hash/release host.
    let (staging_path, artifact_key, sha256, metainfo_base, release_pin_b64) = {
        let downloads = state.downloads.lock().unwrap();
        let download = downloads
            .get(download_id)
            .filter(|download| download.owner == owner)
            .ok_or("unknown download id — download the package in the installer first")?;
        if !download.verified {
            return Err("the download has not finished verifying yet".to_string());
        }
        if download.saved_path.is_some() {
            return Err("this download was already saved elsewhere — download again".to_string());
        }
        (
            download.staging_path.clone(),
            download.artifact_key.clone(),
            download.sha256.clone(),
            download.metainfo_base.clone(),
            download.release_pin_b64.clone(),
        )
    };
    Ok((
        staging_path,
        sha256,
        artifact_key,
        metainfo_base,
        release_pin_b64,
    ))
}

fn decode_pin(pinned: Option<String>) -> Result<[u8; 32], String> {
    let encoded = pinned.ok_or("no release pubkey pin configured")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "pinned release pubkey is not valid base64".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "pinned release pubkey must be 32 bytes".to_string())
}

fn https_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // Hop cap: Policy::custom does NOT inherit reqwest's default 10-hop
        // limit, so without this a redirect loop hangs the fetch until the
        // overall timeout (codex review round-2 P2#05).
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if attempt.url().scheme() == "https" {
            attempt.follow()
        } else {
            attempt.error("redirect to a non-https URL")
        }
    })
}

fn verify_inline_signature(value: &serde_json::Value, pin: &[u8; 32]) -> Result<(), String> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let sig_b64 = value
        .get("signature")
        .and_then(|v| v.as_str())
        .ok_or("metainfo document has no signature field")?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64)
        .map_err(|_| "metainfo signature is not valid base64".to_string())?;
    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|_| "metainfo signature is malformed".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(pin)
        .map_err(|_| "pinned release pubkey is malformed".to_string())?;
    // Sign-manifest.sh signs the canonical JSON with the `signature` field
    // removed — byte-identical to what omta-updater verifies for OTA.
    let canonical = omt_common::canonical_json::canonicalize_without(value, "signature");
    verifying_key
        .verify_strict(&canonical, &signature)
        .map_err(|_| "metainfo signature verification failed".to_string())
}

/// Accumulate at most `cap` bytes from `reader`; a hostile stream without a
/// Content-Length fails at `cap + 1` bytes instead of buffering the whole
/// body before the size check. #239 R7.
fn read_capped(reader: impl Read, cap: usize, what: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{what} download failed: {e}"))?;
    if bytes.len() > cap {
        return Err(format!("{what} document is unexpectedly large"));
    }
    Ok(bytes)
}

/// issue #16 W5-05: hosts of the official release channels — the ones the
/// page's built-in mirror table ships (settings.js `_builtinMirrors`).
pub(crate) const OFFICIAL_RELEASE_HOSTS: [&str; 3] = ["github.com", "gitee.com", "gh-proxy.com"];

/// `https://host[:port]` of an https URL; None for http or unparsable input.
/// Origins are what [`assert_page_catalog_url`] compares.
pub(crate) fn https_origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    })
}

/// The origins a page-supplied catalog URL may point at: the official
/// channels plus the https origins of the sources the user confirmed
/// natively (`saved`: the stored omta manifest URL and, on desktop, the
/// stored omtn catalog URL). The server root is deliberately left out
/// (issue #16, codex round 3): its first value can be migrated from page
/// storage without a native confirmation, so it is no proof that the user
/// chose that host as a release source.
pub(crate) fn trusted_release_origins_from(
    saved: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut origins: Vec<String> = OFFICIAL_RELEASE_HOSTS
        .iter()
        .map(|host| format!("https://{host}"))
        .collect();
    origins.extend(saved.into_iter().filter_map(|url| https_origin(&url)));
    origins.sort();
    origins.dedup();
    origins
}

/// issue #16 W5-05: bound on the catalog URL the PAGE hands to
/// [`installer_metainfo_verify`]. That fetch runs natively, outside the
/// page's CSP `connect-src`, so an unchecked URL made the command a GET to
/// any host with any query string — a channel for injected page JS to send
/// data out (the query carries it, success/failure answers back). The
/// legitimate shape is the wizard's: `<channel base>/metainfo.json`, plus
/// omta's `?nocache=<ms>` cache buster, on an official channel or on a
/// source the user already saved natively in Settings → Sources & Updates
/// ("apply default mirror" writes the omta manifest and omtn catalog there
/// before the mirror becomes the wizard's source). Anything else is refused
/// before a socket is opened. This narrows WHERE a catalog may come from;
/// the signature check on the document is unchanged.
///
/// Refusals are `code: detail` — the page translates by the code (codex
/// round 3); the detail is the log-friendly reason.
pub(crate) fn assert_page_catalog_url(
    url: &url::Url,
    trusted_origins: &[String],
) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err("metainfo_url_not_https: the catalog address must use https://".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "metainfo_url_has_credentials: the catalog address must not embed credentials"
                .to_string(),
        );
    }
    if url.fragment().is_some() {
        return Err(
            "metainfo_url_has_fragment: the catalog address must not carry a fragment".to_string(),
        );
    }
    let path_file = url.path().rsplit('/').next().unwrap_or("");
    if !url.path().contains('/') || !is_valid_metainfo_filename(path_file) {
        return Err(
            "metainfo_url_bad_file: the catalog address must point at a metainfo.json".to_string(),
        );
    }
    let bare_cache_buster = match url.query() {
        None => true,
        Some(query) => match query.strip_prefix("nocache=") {
            Some(stamp) => {
                !stamp.is_empty() && stamp.len() <= 20 && stamp.bytes().all(|b| b.is_ascii_digit())
            }
            None => false,
        },
    };
    if !bare_cache_buster {
        return Err(
            "metainfo_url_has_query: the catalog address must not carry a query string".to_string(),
        );
    }
    let origin = https_origin(url.as_str()).unwrap_or_default();
    if !trusted_origins.contains(&origin) {
        // The detail is the bare origin only: the page shows it inside the
        // translated sentence, so a second explanation would be read twice.
        return Err(format!("metainfo_url_untrusted_source: {origin}"));
    }
    Ok(())
}

pub(crate) fn fetch_and_verify_metainfo(
    metainfo_url: &str,
    pin: &[u8; 32],
    egress: &omta_updater::http::EgressProxy,
) -> Result<omt_common::metainfo::Metainfo, String> {
    omta_updater::http::assert_url_allowed(
        metainfo_url,
        omta_updater::http::UrlPolicy { allow_http: false },
    )
    .map_err(|e| e.to_string())?;
    // #3 §4: the channel catalog fetch follows the shell's egress decision
    // (system env / direct / the configured proxy) — the installer download
    // is exactly the leg that needs a proxy most.
    let client = omta_updater::http::apply_egress(
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .redirect(https_redirect_policy()),
        egress,
    )
    .map_err(|e| e.to_string())?
    .build()
    .map_err(|e| e.to_string())?;
    let response = client
        .get(metainfo_url)
        .send()
        .map_err(|e| format!("metainfo download failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("metainfo HTTP {}", response.status()));
    }
    if let Some(length) = response.content_length() {
        if length as usize > METAINFO_BYTE_CAP {
            return Err("metainfo document is unexpectedly large".to_string());
        }
    }
    // Accumulate with a hard cap: a hostile response without Content-Length
    // must fail at cap+1 bytes, before any memory is committed beyond the
    // cap and before signature parsing ever sees the data. #239 R7.
    let bytes = read_capped(response, METAINFO_BYTE_CAP, "metainfo")?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("metainfo is not valid JSON: {e}"))?;
    verify_inline_signature(&value, pin)?;
    let metainfo = omt_common::metainfo::Metainfo::parse(&bytes).map_err(|e| e.to_string())?;
    if metainfo.schema_version != 2 {
        return Err(format!(
            "unsupported metainfo schema version {}",
            metainfo.schema_version
        ));
    }
    Ok(metainfo)
}

/// Artifact keys double as file names on the release host; keep them to a
/// plain charset so the derived URL cannot smuggle path or query tricks.
fn safe_artifact_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !key.starts_with('.')
}

/// The download base is the verified metainfo URL up to its last slash —
/// query strings on the catalog URL (cache busters) stay out of the base.
/// Self-hosted (dist) layout only; the official flat channel derives per
/// component repo instead ([`derive_artifact_url`]).
fn artifact_base_url(metainfo_url: &str) -> Option<String> {
    metainfo_url
        .rsplit_once('/')
        .map(|(base, _)| base.to_string())
}

/// The official channel (gitea#14 split) publishes one GitHub release repo
/// per component, and the signed installer catalog (`metainfo.json`) lives
/// in the omtc channel repo. A metainfo URL there means the FLAT layout:
/// each artifact key maps by prefix to its component repo's
/// `releases/latest/download/<key>` anchor. Any other metainfo URL is a
/// self-hosted channel and keeps the dist layout.
const OFFICIAL_CHANNEL_HOST: &str = "github.com";
const OFFICIAL_CHANNEL_OWNER: &str = "oh-my-term";
const OFFICIAL_CHANNEL_CATALOG_REPO: &str = "release-omtc";
/// The Gitee mainland-China mirror serves byte-identical releases under
/// its own flat anchor (`releases/download/latest/<file>` — Gitee has no
/// GitHub-style `releases/latest/download` path). Artifact URLs derived
/// from a Gitee catalog must stay on Gitee, never hop back to GitHub.
const MIRROR_CHANNEL_HOST: &str = "gitee.com";

/// Artifact-key prefix → the component repo publishing it. This is the JS
/// mirror twin of omta `downloads.js` `_officialChannelBase` — keep the
/// two tables in lockstep. Unknown prefixes stay an error (fail closed,
/// never guessed). Direct Android APKs share the desktop release repo.
const OFFICIAL_ARTIFACT_REPOS: &[(&str, &str)] = &[
    ("omtn-desktop-", "release-omtn"),
    ("omtn-android-", "release-omtn"),
    ("omtc-", "release-omtc"),
];

/// Which flat release layout a catalog URL points at — the official
/// GitHub channel, its Gitee mainland mirror, or neither (self-hosted
/// dist). Strict structural match (https, host, owner, catalog repo, the
/// host's `latest` anchor, the file name); the page's cache buster on the
/// query is ignored. Parsed, never prefix-matched, so lookalike hosts
/// (`github.com.evil.example`, userinfo tricks) cannot pass. The catalog
/// may live in release-omtc (the original home) or release-omtn (ships
/// per-train so the omtn update check never goes stale when omtc itself
/// does not bump) — both are the same flat channel.
enum FlatChannel {
    GitHub,
    Gitee,
}

fn catalog_flat_channel(metainfo_url: &str) -> Option<FlatChannel> {
    let url = url::Url::parse(metainfo_url).ok()?;
    let channel = match url.host_str()? {
        OFFICIAL_CHANNEL_HOST => FlatChannel::GitHub,
        MIRROR_CHANNEL_HOST => FlatChannel::Gitee,
        _ => return None,
    };
    if url.scheme() != "https" {
        return None;
    }
    let segments: Vec<&str> = url
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let github_anchor = ["releases", "latest", "download", "metainfo.json"];
    let gitee_anchor = ["releases", "download", "latest", "metainfo.json"];
    let matches = |repo: &str, anchor: [&str; 4]| {
        segments
            == [
                OFFICIAL_CHANNEL_OWNER,
                repo,
                anchor[0],
                anchor[1],
                anchor[2],
                anchor[3],
            ]
    };
    match channel {
        FlatChannel::GitHub => {
            if matches(OFFICIAL_CHANNEL_CATALOG_REPO, github_anchor)
                || matches("release-omtn", github_anchor)
            {
                Some(FlatChannel::GitHub)
            } else {
                None
            }
        }
        FlatChannel::Gitee => {
            if matches(OFFICIAL_CHANNEL_CATALOG_REPO, gitee_anchor)
                || matches("release-omtn", gitee_anchor)
            {
                Some(FlatChannel::Gitee)
            } else {
                None
            }
        }
    }
}

/// `omtn-desktop-*` → release-omtn, `omtc-*` (launcher included) →
/// release-omtc; anything else → None.
fn official_artifact_repo(artifact_key: &str) -> Option<&'static str> {
    OFFICIAL_ARTIFACT_REPOS
        .iter()
        .find(|(prefix, _)| artifact_key.starts_with(prefix))
        .map(|(_, repo)| *repo)
}

/// The URL an artifact key downloads from, derived from the VERIFIED
/// metainfo URL alone — the page never supplies download URLs. Official
/// flat channel: the key's component repo anchor. Self-hosted: the
/// metainfo's own `dist/` directory (the historical shape, unchanged).
/// Page-facing wrapper for `derive_artifact_url` — the omtn update-check
/// command hands the version popup the current platform artifact's download
/// URL so the popup never fetches the catalog page-side.
// Shared #[path] file: desktop calls this, the android compile unit does
// not — silence the android-side dead_code warning (2026-09-28).
#[allow(dead_code)]
pub(crate) fn derive_artifact_url_for_page(
    metainfo_url: &str,
    artifact_key: &str,
) -> Result<String, String> {
    if safe_artifact_key(artifact_key) {
        derive_artifact_url(metainfo_url, artifact_key)
    } else {
        Err(format!("invalid artifact key {artifact_key}"))
    }
}

fn derive_artifact_url(metainfo_url: &str, artifact_key: &str) -> Result<String, String> {
    match catalog_flat_channel(metainfo_url) {
        Some(FlatChannel::GitHub) => {
            let repo = official_artifact_repo(artifact_key).ok_or_else(|| {
                format!("artifact {artifact_key} has no official component channel")
            })?;
            Ok(format!(
                "https://{OFFICIAL_CHANNEL_HOST}/{OFFICIAL_CHANNEL_OWNER}/{repo}/releases/latest/download/{artifact_key}"
            ))
        }
        Some(FlatChannel::Gitee) => {
            let repo = official_artifact_repo(artifact_key).ok_or_else(|| {
                format!("artifact {artifact_key} has no official component channel")
            })?;
            Ok(format!(
                "https://{MIRROR_CHANNEL_HOST}/{OFFICIAL_CHANNEL_OWNER}/{repo}/releases/download/latest/{artifact_key}"
            ))
        }
        None => {
            let base = artifact_base_url(metainfo_url).ok_or("invalid metainfo URL")?;
            let catalog_file = metainfo_url
                .split(['?', '#'])
                .next()
                .and_then(|u| u.rsplit('/').next())
                .unwrap_or("");
            // Android mirrors, flat `/dist` catalogs, versioned `metainfo-v*.json`
            // catalogs, and `/releases/latest/download` or `/releases/download/v<ver>`
            // symlinks all host artifacts directly beside the verified catalog.
            if (artifact_key.starts_with("omtn-android-") && artifact_key.ends_with(".apk"))
                || base.ends_with("/dist")
                || base.ends_with("/releases/latest/download")
                || base.contains("/releases/download/")
                || catalog_file.starts_with("metainfo-v")
            {
                return Ok(format!("{base}/{artifact_key}"));
            }
            Ok(format!("{base}/dist/{artifact_key}"))
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn fetch_verified_omtc(catalog: &str, platform: &str) -> Result<Vec<u8>, String> {
    let parsed = url::Url::parse(catalog).map_err(|error| error.to_string())?;
    assert_page_catalog_url(&parsed, &crate::trusted_release_origins())?;
    let egress = crate::proxy_config::egress_for_updater();
    let metadata = fetch_and_verify_metainfo(catalog, &effective_release_pin()?, &egress)?;
    let key_prefix = format!("omtc-{platform}-v{}", metadata.client_version);
    let suffix = if platform.starts_with("windows-") { ".exe.gz" } else { ".gz" };
    let key = format!("{key_prefix}{suffix}");
    let artifact = metadata.binaries.get(&key).ok_or("no omtc package for this platform")?;
    let url = derive_artifact_url_for_page(catalog, &key)?;
    let client = omta_updater::http::apply_egress(
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .redirect(https_redirect_policy()),
        &egress,
    ).map_err(|error| error.to_string())?.build().map_err(|error| error.to_string())?;
    let response = client.get(url).send().and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| error.without_url().to_string())?;
    let bytes = read_capped(response, ARTIFACT_BYTE_CAP as usize, "omtc package")?;
    if bytes.len() as u64 != artifact.size
        || !hex_lower(&Sha256::digest(&bytes)).eq_ignore_ascii_case(&artifact.sha256)
    {
        return Err("omtc package failed signed size or digest verification".into());
    }
    Ok(bytes)
}

fn sanitize_staging_name(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn prune_expired(state: &InstallerState, staging_dir: &std::path::Path) {
    let now = Instant::now();
    state
        .metainfos
        .lock()
        .unwrap()
        .retain(|_, meta| now.duration_since(meta.created_at) < VERIFY_TOKEN_TTL);
    // In-flight downloads remove themselves on completion/failure/cancel;
    // verified ones drop out here if the save dialog never happened. Their
    // staged bytes go with them.
    let mut stale_files = Vec::new();
    {
        let mut downloads = state.downloads.lock().unwrap();
        downloads.retain(|_, download| {
            let fresh = now.duration_since(download.created_at) < VERIFY_TOKEN_TTL * 2;
            if !fresh {
                stale_files.push(download.staging_path.clone());
            }
            fresh
        });
    }
    // Blocking file I/O stays outside the registry lock.
    for path in stale_files {
        let _ = std::fs::remove_file(path);
    }
    // Files a crashed run left behind never entered the registry, so the
    // retain above cannot see them — sweep the staging directory instead.
    sweep_stale_staging_files(
        staging_dir,
        std::time::SystemTime::now() - VERIFY_TOKEN_TTL * 2,
    );
}

/// Delete `omtn-installer-*` staging files last modified before `cutoff`.
/// Anything else in the directory belongs to someone else.
fn sweep_stale_staging_files(staging_dir: &std::path::Path, cutoff: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(staging_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("omtn-installer-")
        {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map(|modified| modified < cutoff)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Create the staging directory and derive this download's staging path.
/// `app_cache_dir()` does not promise the directory exists (fresh installs
/// and OS cache clears both land here without one).
fn prepare_staging_path(
    staging_dir: &std::path::Path,
    download_id: &str,
    artifact_key: &str,
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(staging_dir)
        .map_err(|e| format!("cannot prepare download staging dir: {e}"))?;
    Ok(staging_dir.join(format!(
        "omtn-installer-{download_id}-{}",
        sanitize_staging_name(artifact_key)
    )))
}

/// Everything download_loop and its progress events need. Bundled so the
/// loop signature stays readable.
struct DownloadTask<'a> {
    download_id: &'a str,
    artifact_key: &'a str,
    url: &'a str,
    staging_path: &'a std::path::Path,
    entry: &'a omt_common::metainfo::BinaryEntry,
    cancel: &'a AtomicBool,
    /// IPC channel the page passed to `installer_download_start`. Tauri v2
    /// hides `__TAURI__.event` behind the (uninstalled) event plugin, so
    /// this Channel is the supported way for omta to observe progress.
    channel: Option<tauri::ipc::Channel<InstallerDownloadProgress>>,
}

fn emit_progress(
    task: &DownloadTask,
    state: &str,
    received: u64,
    speed_bps: f64,
    error: Option<String>,
) {
    let total = task.entry.size;
    let payload = InstallerDownloadProgress {
        download_id: task.download_id.to_string(),
        artifact_key: task.artifact_key.to_string(),
        state: state.to_string(),
        received,
        total,
        speed_bps,
        percent: if total > 0 {
            (received as f64) * 100.0 / (total as f64)
        } else {
            0.0
        },
        error,
    };
    if let Some(channel) = &task.channel {
        // Primary path: the Channel the page created for THIS download.
        let _ = channel.send(payload.clone());
    }
}

/// #[tauri::command] target — see the module docs. Returns the verified
/// document's token plus its artifact inventory.
#[tauri::command]
pub async fn installer_metainfo_verify(
    app: tauri::AppHandle,
    state: tauri::State<'_, InstallerState>,
    metainfo_url: String,
) -> Result<InstallerMetainfoView, String> {
    let staging_dir = tauri::Manager::path(&app)
        .app_cache_dir()
        .unwrap_or_else(|_| std::env::temp_dir());
    prune_expired(&state, &staging_dir);
    let pin = tokio::task::spawn_blocking(effective_release_pin)
        .await
        .map_err(|e| e.to_string())??;
    // [u8; 32] is Copy: keep the exact key for the download records while
    // the closure consumes its own copy for verification.
    let release_pin_b64 = base64::engine::general_purpose::STANDARD.encode(pin);
    // issue #16 W5-05: the page picks this URL, so confine it to the
    // official channels and the natively saved sources BEFORE anything is
    // fetched (the fetch below runs outside the page's CSP).
    let parsed = url::Url::parse(metainfo_url.trim())
        .map_err(|e| format!("metainfo_url_invalid: {e}"))?;
    assert_page_catalog_url(&parsed, &crate::trusted_release_origins())?;
    let fetch_url = metainfo_url.clone();
    // #3 §4: the installer's catalog fetch follows the shell's egress
    // decision — this command is the shell boundary, so policy resolves
    // here (both shells expose proxy_config::egress_for_updater).
    let metainfo = tokio::task::spawn_blocking(move || {
        fetch_and_verify_metainfo(&fetch_url, &pin, &crate::proxy_config::egress_for_updater())
    })
    .await
    .map_err(|e| e.to_string())??;
    let token = new_installer_token();
    let view = InstallerMetainfoView {
        token: token.clone(),
        project_version: metainfo.project_version.clone(),
        binaries: metainfo
            .binaries
            .iter()
            .map(|(key, entry)| InstallerBinaryView {
                key: key.clone(),
                sha256: entry.sha256.clone(),
                size: entry.size,
                platform: entry.platform.clone(),
            })
            .collect(),
        changelog: metainfo.changelog.clone().and_then(|c| c.into_non_empty()),
    };
    state.metainfos.lock().unwrap().insert(
        token,
        VerifiedMetainfo {
            metainfo_url,
            binaries: metainfo.binaries,
            release_pin_b64,
            created_at: Instant::now(),
        },
    );
    Ok(view)
}

/// #[tauri::command] target — starts staging an artifact listed in a
/// verified metainfo. Progress lands on the `installer-download-progress`
/// event; the returned id correlates events and the save/cancel calls.
#[tauri::command]
pub async fn installer_download_start(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, InstallerState>,
    token: String,
    artifact_key: String,
    // Serialized channel id from the page (new window.__TAURI__.core.Channel()).
    // Tauri v2 keeps __TAURI__.event behind the (uninstalled) event plugin,
    // so a Channel argument is the supported progress transport.
    on_progress: Option<tauri::ipc::JavaScriptChannelId>,
) -> Result<String, String> {
    let (metainfo_url, release_pin_b64, entry) = {
        let metainfos = state.metainfos.lock().unwrap();
        let verified = metainfos
            .get(&token)
            .ok_or("unknown or expired metainfo token — verify again")?;
        let entry = verified
            .binaries
            .get(&artifact_key)
            .ok_or("artifact is not part of the verified metainfo")?
            .clone();
        (
            verified.metainfo_url.clone(),
            verified.release_pin_b64.clone(),
            entry,
        )
    };
    if !safe_artifact_key(&artifact_key) {
        return Err("invalid artifact key".to_string());
    }
    // The page never supplies download URLs: derive from the verified
    // metainfo URL — the signed document's own dist/ directory (self-hosted
    // channel) or the key's official component-repo anchor (flat channel).
    let url = derive_artifact_url(&metainfo_url, &artifact_key)?;
    omta_updater::http::assert_url_allowed(
        &url,
        omta_updater::http::UrlPolicy { allow_http: false },
    )
    .map_err(|e| e.to_string())?;

    let download_id = new_installer_token();
    // Stage under the app cache dir (Android: per-app private storage, no
    // permissions involved; desktop: same sandbox the save dialog reads).
    // The name carries the random download id so concurrent downloads and
    // stale leftovers from a crashed run can never collide on one file.
    let staging_dir = tauri::Manager::path(&app)
        .app_cache_dir()
        .unwrap_or_else(|_| std::env::temp_dir());
    // Housekeeping runs before anything new is staged so its sweep cannot
    // mistake this download's file for a leftover.
    prune_expired(&state, &staging_dir);
    let staging_path = prepare_staging_path(&staging_dir, &download_id, &artifact_key)?;
    let cancel = Arc::new(AtomicBool::new(false));
    state.downloads.lock().unwrap().insert(
        download_id.clone(),
        InstallerDownload {
            owner: webview.label().to_string(),
            artifact_key: artifact_key.clone(),
            sha256: entry.sha256.clone(),
            metainfo_base: metainfo_base_url(&metainfo_url),
            release_pin_b64,
            staging_path: staging_path.clone(),
            verified: false,
            saved_path: None,
            cancel: Arc::clone(&cancel),
            created_at: Instant::now(),
        },
    );
    let emit_id = download_id.clone();
    let emit_key = artifact_key.clone();
    let progress_channel = on_progress.map(|id| id.channel_on(webview));
    let loop_state = Arc::clone(&state.downloads);
    tokio::task::spawn_blocking(move || {
        let task = DownloadTask {
            download_id: &emit_id,
            artifact_key: &emit_key,
            url: &url,
            staging_path: &staging_path,
            entry: &entry,
            cancel: &cancel,
            channel: progress_channel,
        };
        let (_, outcome) = download_loop(&task);
        let mut downloads = loop_state.lock().unwrap();
        match outcome {
            Ok(()) => {
                if let Some(download) = downloads.get_mut(&emit_id) {
                    download.verified = true;
                }
            }
            // Failure/cancellation: drop the entry and its staged bytes —
            // download_loop already emitted the terminal event.
            Err(_) => {
                downloads.remove(&emit_id);
                let _ = std::fs::remove_file(&staging_path);
            }
        }
    });
    Ok(download_id)
}

/// Streams the artifact, emits throttled progress events, and enforces the
/// signed sha256/size binding. `Ok` means the staged file is verified;
/// `Err("__cancelled__")` means the user aborted. All terminal events are
/// emitted here; the caller only cleans up state.
fn download_loop(task: &DownloadTask) -> (u64, Result<(), String>) {
    let total = task.entry.size;
    let mut received: u64 = 0;
    let outcome = (|| -> Result<(), String> {
        // #3 §4: the artifact download is the leg that needs the proxy
        // most — it resolves the egress decision fresh per download.
        let client = omta_updater::http::apply_egress(
            reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .redirect(https_redirect_policy()),
            &crate::proxy_config::egress_for_updater(),
        )
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
        let mut response = client
            .get(task.url)
            .send()
            .map_err(|e| format!("download failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("download HTTP {}", response.status()));
        }
        if let Some(length) = response.content_length() {
            if length != total {
                return Err(format!(
                    "artifact size mismatch: server says {length}, metainfo says {total}"
                ));
            }
        }
        let mut file = std::fs::File::create(task.staging_path)
            .map_err(|e| format!("cannot stage download: {e}"))?;
        let mut hasher = Sha256::new();
        let mut chunk = [0u8; 64 * 1024];
        let mut last_emit = Instant::now();
        let mut speed_window_start = Instant::now();
        let mut speed_window_bytes: u64 = 0;
        let mut speed_bps: f64 = 0.0;
        loop {
            if task.cancel.load(Ordering::Relaxed) {
                return Err("__cancelled__".to_string());
            }
            let read = response
                .read(&mut chunk)
                .map_err(|e| format!("download failed: {e}"))?;
            if read == 0 {
                break;
            }
            received += read as u64;
            if received > total {
                return Err(format!(
                    "downloaded bytes exceed the signed size ({received} > {total})"
                ));
            }
            if received > ARTIFACT_BYTE_CAP {
                return Err("download is unexpectedly large".to_string());
            }
            hasher.update(&chunk[..read]);
            std::io::Write::write_all(&mut file, &chunk[..read])
                .map_err(|e| format!("cannot stage download: {e}"))?;
            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(250) {
                let elapsed = now.duration_since(speed_window_start).as_secs_f64();
                if elapsed > 0.0 {
                    speed_bps = (received - speed_window_bytes) as f64 / elapsed;
                    speed_window_start = now;
                    speed_window_bytes = received;
                }
                last_emit = now;
                emit_progress(task, "downloading", received, speed_bps, None);
            }
        }
        file.sync_all().map_err(|e| e.to_string())?;
        if received != total {
            return Err(format!(
                "download truncated: got {received} bytes, metainfo says {total}"
            ));
        }
        let actual = hex_lower(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(&task.entry.sha256) {
            return Err(
                "sha256 mismatch — the download does not match the signed metainfo".to_string(),
            );
        }
        Ok(())
    })();
    match &outcome {
        Ok(()) => emit_progress(task, "done", received, 0.0, None),
        Err(err) if err == "__cancelled__" => emit_progress(task, "cancelled", received, 0.0, None),
        Err(err) => emit_progress(task, "failed", received, 0.0, Some(err.clone())),
    }
    (received, outcome)
}

/// #[tauri::command] target — persist a VERIFIED download. Desktop offers
/// the save dialog; Android commits straight into the system Downloads
/// collection (MediaStore) with no dialog. Returns the destination the
/// user can find the file at, or "cancelled" when the desktop dialog was
/// dismissed.
#[tauri::command]
pub async fn installer_download_save(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, InstallerState>,
    download_id: String,
) -> Result<String, String> {
    let owner = webview.label().to_string();
    // omta invokes save right after start returns, while the download is
    // still streaming: wait for the terminal state instead of erroring on
    // the race. Removal from the map means failed/cancelled — the entry
    // survives exactly until verification succeeded. A never-existed id
    // fails fast with its own message; the wait cap only cuts off downloads
    // slower than ~2.2 MB/s for the 4 GB signed cap (same slow-link
    // tradeoff VERIFY_TOKEN_TTL makes).
    {
        let downloads = state.downloads.lock().unwrap();
        if downloads
            .get(&download_id)
            .is_none_or(|download| download.owner != owner)
        {
            return Err("unknown download id".to_string());
        }
    }
    let downloads_state = Arc::clone(&state.downloads);
    let wait_id = download_id.clone();
    let wait_owner = owner.clone();
    let (staging_path, artifact_key) = tokio::task::spawn_blocking(move || {
        wait_for_verified(&downloads_state, &wait_id, &wait_owner, DOWNLOAD_SAVE_WAIT_CAP)
    })
    .await
    .map_err(|e| e.to_string())??;

    // Platform seam: where the verified bytes land. The download/verify
    // trust chain above is shared; only this final placement differs.
    #[cfg(desktop)]
    let saved = desktop_save_in_owner_window(
        &owner,
        |label| tauri::Manager::get_webview_window(&app, label),
        |parent| desktop_save_via_dialog(&app, parent, &artifact_key, &staging_path),
    )?;
    #[cfg(target_os = "android")]
    let saved = {
        let _ = &app; // no dialog on Android — the app handle is desktop plumbing
        crate::downloads_sink::commit_to_downloads(&staging_path, &artifact_key)?
    };
    // Dialog dismissed (or the initiating window closed while the download
    // ran) — nothing was placed. Drop the entry AND its staged bytes now:
    // the user gets no completion modal, so the entry would only linger
    // until prune and leak one staging file per dismissed dialog.
    if saved == "cancelled" {
        discard_staged_download(&state, &download_id, &owner);
        return Ok(saved);
    }

    let destination_path = PathBuf::from(&saved);
    // Keep the entry (prune reaps it by TTL) so the saved location stays
    // resolvable by download id for `installer_download_reveal`.
    let mut downloads = state.downloads.lock().unwrap();
    if let Some(download) = downloads
        .get_mut(&download_id)
        .filter(|download| download.owner == owner)
    {
        let staging = download.staging_path.clone();
        download.saved_path = Some(destination_path.clone());
        let _ = std::fs::remove_file(&staging);
    }
    drop(downloads);
    Ok(destination_path.to_string_lossy().to_string())
}

/// Drop the registry entry and staged bytes for a download that produced no
/// destination (dialog dismissed, or the owning window closed first).
fn discard_staged_download(state: &InstallerState, download_id: &str, owner: &str) {
    let removed = {
        let mut downloads = state.downloads.lock().unwrap();
        if downloads
            .get(download_id)
            .is_some_and(|download| download.owner == owner)
        {
            downloads.remove(download_id)
        } else {
            None
        }
    };
    if let Some(download) = removed {
        let _ = std::fs::remove_file(&download.staging_path);
    }
}

/// Desktop save placement for a download owned by `owner` (the initiating
/// webview label, already matched against the download record). The dialog
/// may attach only to that webview's native window. If the window is gone
/// (closed while the download was pending), report "cancelled" without
/// opening any dialog: an unparented dialog can fall back to another window
/// on macOS.
#[cfg(desktop)]
fn desktop_save_in_owner_window<W>(
    owner: &str,
    lookup_window: impl FnOnce(&str) -> Option<W>,
    show_dialog: impl FnOnce(&W) -> Result<String, String>,
) -> Result<String, String> {
    let Some(parent) = lookup_window(owner) else {
        return Ok("cancelled".to_string());
    };
    show_dialog(&parent)
}

/// Desktop placement: the save dialog picks the destination, the staged
/// bytes are copied there. The dialog is parented to `parent` — the native
/// window owning the webview that started the download.
#[cfg(desktop)]
fn desktop_save_via_dialog(
    app: &tauri::AppHandle,
    parent: &tauri::WebviewWindow,
    artifact_key: &str,
    staging_path: &std::path::Path,
) -> Result<String, String> {
    // tauri-plugin-dialog 2.8.1 forwards this parent into rfd 0.16.0's
    // AsyncFileDialog; on macOS rfd's ModalFuture uses it for
    // beginSheetModalForWindow. Without a parent rfd falls back to
    // NSApplication.mainWindow / the first window — possibly another window.
    let destination = tauri_plugin_dialog::DialogExt::dialog(app)
        .file()
        .set_parent(parent)
        .set_file_name(artifact_key)
        .blocking_save_file();
    let Some(destination) = destination else {
        return Ok("cancelled".to_string());
    };
    let destination_path = destination
        .as_path()
        .ok_or("unsupported save destination")?
        .to_path_buf();
    std::fs::copy(staging_path, &destination_path)
        .map_err(|e| format!("failed to write {}: {e}", destination_path.display()))?;
    Ok(destination_path.to_string_lossy().to_string())
}

/// Resolve the saved destination for a download id. Registry lookup only —
/// the page never gets to name arbitrary paths. Desktop-only: Android has
/// no file manager to reveal into.
#[cfg(desktop)]
fn resolved_saved_path(
    downloads_state: &Arc<Mutex<HashMap<String, InstallerDownload>>>,
    download_id: &str,
    owner: &str,
) -> Result<PathBuf, String> {
    let downloads = downloads_state.lock().unwrap();
    let download = downloads
        .get(download_id)
        .filter(|download| download.owner == owner)
        .ok_or("unknown download id")?;
    download
        .saved_path
        .clone()
        .ok_or("download has not been saved yet".to_string())
}

/// #[tauri::command] target — desktop only: open the platform file manager
/// on the saved artifact (selecting the file where the OS supports it) and
/// return the containing directory. Old omtn builds don't register this;
/// omta feature-detects via the `installer_reveal` shell bit.
#[cfg(desktop)]
#[tauri::command]
pub async fn installer_download_reveal(
    webview: tauri::Webview,
    state: tauri::State<'_, InstallerState>,
    download_id: String,
) -> Result<String, String> {
    let owner = webview.label().to_string();
    let saved_path = {
        let downloads = Arc::clone(&state.downloads);
        tokio::task::spawn_blocking(move || {
            resolved_saved_path(&downloads, &download_id, &owner)
        })
            .await
            .map_err(|e| e.to_string())??
    };
    reveal_in_file_manager(&saved_path)?;
    let dir = saved_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| saved_path.clone());
    Ok(dir.to_string_lossy().to_string())
}

#[cfg(desktop)]
fn reveal_in_file_manager(path: &std::path::Path) -> Result<(), String> {
    let spawned = if cfg!(target_os = "windows") {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
    } else {
        let dir = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
    spawned
        .map(|_| ())
        .map_err(|e| format!("cannot open file manager: {e}"))
}

/// Blocks until the download id reaches a terminal state: verified →
/// `(staging_path, artifact_key)`; vanished from the map (failed/cancelled
/// downloads are removed by the download task) → Err; deadline → Err.
fn wait_for_verified(
    downloads_state: &Arc<Mutex<HashMap<String, InstallerDownload>>>,
    download_id: &str,
    owner: &str,
    cap: Duration,
) -> Result<(PathBuf, String), String> {
    let deadline = Instant::now() + cap;
    loop {
        let verified = {
            let downloads = downloads_state.lock().unwrap();
            match downloads
                .get(download_id)
                .filter(|download| download.owner == owner)
            {
                None => return Err("unknown download id".to_string()),
                Some(download) if download.verified => {
                    Some((download.staging_path.clone(), download.artifact_key.clone()))
                }
                Some(_) => None,
            }
        };
        if let Some(pair) = verified {
            return Ok(pair);
        }
        if Instant::now() > deadline {
            return Err("download did not finish in time".to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// #[tauri::command] target — aborts an in-flight download and cleans up.
#[tauri::command]
pub async fn installer_download_cancel(
    webview: tauri::Webview,
    state: tauri::State<'_, InstallerState>,
    download_id: String,
) -> Result<(), String> {
    let owner = webview.label().to_string();
    if let Some(download) = state
        .downloads
        .lock()
        .unwrap()
        .get(&download_id)
        .filter(|download| download.owner == owner)
    {
        download.cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;

    #[test]
    fn metainfo_base_strips_cache_buster_and_filename() {
        // The wizard's catalog URL carries a nonce query (codex review P1:
        // without stripping it the whole URL became the release host and
        // register rejected it).
        assert_eq!(
            metainfo_base_url("https://dist.example.test/ch/metainfo.json?nocache=173123"),
            "https://dist.example.test/ch"
        );
        assert_eq!(
            metainfo_base_url("https://dist.example.test/ch/metainfo.json"),
            "https://dist.example.test/ch"
        );
        // A doubled slash leaves one trailing slash — degenerate input a
        // real catalog never produces; register's normalize handles it.
        assert_eq!(
            metainfo_base_url("https://dist.example.test/ch//metainfo.json#x"),
            "https://dist.example.test/ch/"
        );
    }

    // issue #16 W5-05: installer_metainfo_verify fetches a PAGE-supplied URL
    // natively (outside the page's CSP connect-src), so the URL is confined
    // to trusted release origins and must not carry data.
    #[test]
    fn page_supplied_catalog_url_is_confined_and_bare() {
        let page_url = |raw: &str| url::Url::parse(raw).expect("test URL parses");
        // The trusted list is empty here: an accepted URL would mean no
        // check ran at all.
        let refused = |raw: &str| {
            assert_page_catalog_url(&page_url(raw), &[])
                .expect_err("must be refused before any fetch")
        };
        // The wizard's own URLs: every built-in mirror (gh-proxy prefixes the
        // GitHub path) plus the `?nocache=<ms>` cache buster omta adds.
        let trusted = trusted_release_origins_from([
            "https://dist.example.test/omta-update.json".to_string(),
            // http and junk are never release origins.
            "http://127.0.0.1:8080/".to_string(),
            "not a url".to_string(),
        ]);
        assert_eq!(
            trusted,
            vec![
                "https://dist.example.test",
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        for ok in [
            "https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json",
            "https://gitee.com/oh-my-term/release-omtc/releases/download/latest/metainfo.json?nocache=1731234567890",
            "https://gh-proxy.com/https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?nocache=1",
            // A self-hosted channel: the origin the user saved natively.
            "https://dist.example.test/dist/metainfo.json",
        ] {
            assert_page_catalog_url(&page_url(ok), &trusted)
                .unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        // Other hosts — look-alikes of an official name and another port of
        // a saved origin included — even with the saved sources trusted.
        let refused_by_origin = |raw: &str| {
            assert_page_catalog_url(&page_url(raw), &trusted)
                .expect_err("must be refused before any fetch")
        };
        for bad in [
            "https://evil.example/metainfo.json",
            "https://github.com.evil.example/oh-my-term/release-omtc/releases/latest/download/metainfo.json",
            "https://dist.example.test:8443/metainfo.json",
        ] {
            let err = refused_by_origin(bad);
            // A stable code for the page, the origin as the detail.
            assert!(err.starts_with("metainfo_url_untrusted_source: "), "{bad}: {err}");
        }
        // Data must not ride in the URL. Each must fail on its decoration,
        // not fall through to the origin refusal below it.
        let refused_code = |raw: &str| refused(raw).split(':').next().unwrap_or("").to_string();
        for (bad, code) in [
            ("http://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json", "metainfo_url_not_https"),
            ("https://user:pw@github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json", "metainfo_url_has_credentials"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json#leak", "metainfo_url_has_fragment"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/other.json", "metainfo_url_bad_file"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?token=leak", "metainfo_url_has_query"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?nocache=1&x=leak", "metainfo_url_has_query"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?x=1&nocache=1", "metainfo_url_has_query"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?nocache=1e9", "metainfo_url_has_query"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?nocache=", "metainfo_url_has_query"),
            ("https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json?", "metainfo_url_has_query"),
        ] {
            assert_eq!(refused_code(bad), code, "{bad}");
        }
    }

    use rand_core::RngCore;
    use std::io::Cursor;

    fn signed_metainfo(signer: &ed25519_dalek::SigningKey) -> serde_json::Value {
        let mut value: serde_json::Value = serde_json::json!({
            "schema_version": 2,
            "project_version": "3.61.4",
            "client_version": "3.48.3",
            "generated_at": "2026-09-04T00:00:00Z",
            "ui": {
                "entry": {
                    "terminal": "terminal.deadbeef.html",
                    "admin": "admin.html",
                    "trusted_devices": "devices.html",
                },
                "sha256": {},
            },
            "binaries": {
                "omtn-desktop-macos-arm64-v3.61.4.app.tar.gz": {
                    "sha256": "abc123",
                    "size": 7157239,
                    "manifest": "",
                    "platform": "macos/arm64",
                },
            },
        });
        let canonical = omt_common::canonical_json::canonicalize_without(&value, "signature");
        let signature = signer.sign(&canonical);
        value["signature"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
        );
        value
    }

    #[test]
    fn inline_signature_verifies_against_the_pin() {
        use ed25519_dalek::SigningKey;
        let mut seed = [0u8; 32];
        rand_core::OsRng.fill_bytes(&mut seed);
        let signer = SigningKey::from_bytes(&seed);
        let document = signed_metainfo(&signer);
        let pin = signer.verifying_key().to_bytes();
        assert!(verify_inline_signature(&document, &pin).is_ok());
    }

    #[test]
    fn tampered_documents_are_rejected() {
        use ed25519_dalek::SigningKey;
        let mut seed = [0u8; 32];
        rand_core::OsRng.fill_bytes(&mut seed);
        let signer = SigningKey::from_bytes(&seed);
        let mut document = signed_metainfo(&signer);
        let pin = signer.verifying_key().to_bytes();
        // A swapped artifact hash must not pass: the signed bytes change.
        document["binaries"]["omtn-desktop-macos-arm64-v3.61.4.app.tar.gz"]["sha256"] =
            serde_json::Value::String("deadbeef".to_string());
        assert!(verify_inline_signature(&document, &pin).is_err());
        // The wrong pin (a different key) must not pass either.
        let mut other_seed = [0u8; 32];
        rand_core::OsRng.fill_bytes(&mut other_seed);
        let other = SigningKey::from_bytes(&other_seed);
        let document = signed_metainfo(&signer);
        assert!(verify_inline_signature(&document, &other.verifying_key().to_bytes()).is_err());
        // A document without a signature field is rejected outright.
        let mut unsigned = signed_metainfo(&signer);
        unsigned.as_object_mut().unwrap().remove("signature");
        assert!(verify_inline_signature(&unsigned, &pin).is_err());
    }

    #[test]
    fn artifact_keys_are_tight_file_names() {
        assert!(safe_artifact_key(
            "omtn-desktop-macos-arm64-v3.61.4.app.tar.gz"
        ));
        assert!(safe_artifact_key("omtn-android-v3.61.4.apk"));
        assert!(!safe_artifact_key(""));
        assert!(!safe_artifact_key("../etc/passwd"));
        assert!(!safe_artifact_key("a b.zip"));
        assert!(!safe_artifact_key(".hidden"));
        assert!(!safe_artifact_key("x?nocache=1"));
    }

    #[test]
    fn download_base_derivation_ignores_the_catalog_query() {
        assert_eq!(
            artifact_base_url("https://host.example/omt/metainfo.json?nocache=123"),
            Some("https://host.example/omt".to_string())
        );
        assert_eq!(
            artifact_base_url("https://host.example/metainfo.json"),
            Some("https://host.example".to_string())
        );
        assert_eq!(artifact_base_url("no-slash"), None);
    }

    const OFFICIAL_CATALOG_URL: &str =
        "https://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json";

    #[test]
    fn official_catalog_urls_are_detected_structurally() {
        // The exact URL omta builds for the official channel (cache buster
        // included) is the flat layout.
        assert!(catalog_flat_channel(OFFICIAL_CATALOG_URL).is_some());
        assert!(
            catalog_flat_channel(&format!("{OFFICIAL_CATALOG_URL}?nocache=1710000000")).is_some()
        );
        // Any structural deviation falls back to the dist layout — fail
        // closed toward the shape self-hosted deployments serve.
        assert!(catalog_flat_channel(
            "https://github.com/oh-my-term/release-omtc/releases/download/v3.86.30/metainfo.json"
        )
        .is_none());
        assert!(catalog_flat_channel(
            "https://github.com/acme/release-omtc/releases/latest/download/metainfo.json"
        )
        .is_none());
        // 4.2.6: the omtn update catalog moved to the release-omtn bucket
        // (release-omtc catalogs strand on trains without omtc changes), so
        // the release-omtn flat layout is official TOO — both hosts, both
        // buckets, each host in its own latest-alias shape. gitee.com is the
        // operated mainland mirror of the canonical GitHub channel (same
        // releases, same bytes — publish-gitee-mirror), not a third party.
        assert!(catalog_flat_channel(
            "https://github.com/oh-my-term/release-omtn/releases/latest/download/metainfo.json"
        )
        .is_some());
        assert!(catalog_flat_channel(
            "https://gitee.com/oh-my-term/release-omtn/releases/download/latest/metainfo.json"
        )
        .is_some());
        assert!(catalog_flat_channel(
            "https://github.com.evil.example/oh-my-term/release-omtc/releases/latest/download/metainfo.json"
        )
        .is_none());
        assert!(catalog_flat_channel(
            "https://github.com@evil.example/oh-my-term/release-omtc/releases/latest/download/metainfo.json"
        )
        .is_none());
        assert!(catalog_flat_channel(
            "http://github.com/oh-my-term/release-omtc/releases/latest/download/metainfo.json"
        )
        .is_none());
        assert!(
            catalog_flat_channel("https://omt.example.com/omt/metainfo.json?nocache=1").is_none()
        );
        assert!(catalog_flat_channel("not a url").is_none());
    }

    #[test]
    fn official_channel_maps_artifact_keys_to_component_repos() {
        assert_eq!(
            derive_artifact_url(OFFICIAL_CATALOG_URL, "omtn-desktop-macos-arm64-v3.86.30.app.tar.gz")
                .unwrap(),
            "https://github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-macos-arm64-v3.86.30.app.tar.gz"
        );
        assert_eq!(
            derive_artifact_url(OFFICIAL_CATALOG_URL, "omtc-linux-amd64-v3.86.30.gz").unwrap(),
            "https://github.com/oh-my-term/release-omtc/releases/latest/download/omtc-linux-amd64-v3.86.30.gz"
        );
        // The launcher publishes under the omtc prefix.
        assert_eq!(
            derive_artifact_url(OFFICIAL_CATALOG_URL, "omtc-launcher-windows-amd64-v3.86.30.exe.gz")
                .unwrap(),
            "https://github.com/oh-my-term/release-omtc/releases/latest/download/omtc-launcher-windows-amd64-v3.86.30.exe.gz"
        );
        // The catalog's own cache buster never leaks into the artifact URL.
        assert_eq!(
            derive_artifact_url(
                &format!("{OFFICIAL_CATALOG_URL}?nocache=1710000000"),
                "omtn-desktop-windows-amd64-v3.86.30.zip"
            )
            .unwrap(),
            "https://github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-windows-amd64-v3.86.30.zip"
        );
    }

    #[test]
    fn official_channel_refuses_unmapped_keys() {
        for key in [
            "omtn-ios-v3.86.30.ipa",
            "omts-linux-amd64-v3.86.30.gz",
            "deploy-receipt-v3.86.30.json",
        ] {
            assert!(
                derive_artifact_url(OFFICIAL_CATALOG_URL, key).is_err(),
                "{key} must not derive an official URL"
            );
        }
    }

    #[test]
    fn android_apk_uses_the_verified_omtn_mirror() {
        let key = "omtn-android-v5.8.13.apk";
        for base in [
            "https://github.com/oh-my-term/release-omtn/releases/latest/download",
            "https://gitee.com/oh-my-term/release-omtn/releases/download/latest",
            "https://gh-proxy.com/https://github.com/oh-my-term/release-omtn/releases/latest/download",
            "https://omt.example.com/omt/dist",
        ] {
            assert_eq!(
                derive_artifact_url(&format!("{base}/metainfo.json?nocache=123"), key).unwrap(),
                format!("{base}/{key}")
            );
        }
    }

    #[test]
    fn self_hosted_channels_keep_the_dist_layout() {
        assert_eq!(
            derive_artifact_url(
                "https://omt.example.com/omt/metainfo.json?nocache=123",
                "omtn-desktop-macos-arm64-v3.86.30.app.tar.gz"
            )
            .unwrap(),
            "https://omt.example.com/omt/dist/omtn-desktop-macos-arm64-v3.86.30.app.tar.gz"
        );
        // GitHub-style `/releases/latest/download` catalogs (including omtd compat
        // mirrors) serve artifacts directly beside metainfo.json without `/dist/`.
        assert_eq!(
            derive_artifact_url(
                "https://github.com/acme/release-omtc/releases/latest/download/metainfo.json",
                "omtc-linux-amd64-v3.86.30.gz"
            )
            .unwrap(),
            "https://github.com/acme/release-omtc/releases/latest/download/omtc-linux-amd64-v3.86.30.gz"
        );
        assert_eq!(
            derive_artifact_url(
                "https://mirror.example.com/share/omtd/releases/latest/download/metainfo.json",
                "omtn-desktop-macos-arm64-v5.14.0.app.tar.gz"
            )
            .unwrap(),
            "https://mirror.example.com/share/omtd/releases/latest/download/omtn-desktop-macos-arm64-v5.14.0.app.tar.gz"
        );
        // No slash in the URL: still an error, exactly as before.
        assert!(derive_artifact_url("no-slash", "omtc-linux-amd64-v1.gz").is_err());
        // Flat `/dist` and versioned `metainfo-v<ver>.json` catalogs serve
        // artifacts alongside the catalog without duplicating `/dist/dist/`.
        assert_eq!(
            derive_artifact_url(
                "https://mirror.example.com/share/omtd/dist/metainfo-v5.11.1-beta.2.json",
                "omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
            )
            .unwrap(),
            "https://mirror.example.com/share/omtd/dist/omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
        );
        assert_eq!(
            derive_artifact_url(
                "https://mirror.example.com/share/omtd/releases/download/v5.11.1-beta.2/metainfo.json",
                "omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
            )
            .unwrap(),
            "https://mirror.example.com/share/omtd/releases/download/v5.11.1-beta.2/omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
        );
        assert_eq!(
            derive_artifact_url(
                "https://github.com/oh-my-term/release-omtn/releases/download/v5.11.1-beta.2/metainfo.json",
                "omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
            )
            .unwrap(),
            "https://github.com/oh-my-term/release-omtn/releases/download/v5.11.1-beta.2/omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz"
        );
        assert!(assert_page_catalog_url(
            &url::Url::parse("https://mirror.example.com/share/omtd/dist/metainfo-v5.11.1-beta.2.json").unwrap(),
            &["https://mirror.example.com".to_string()]
        )
        .is_ok());
        assert!(assert_page_catalog_url(
            &url::Url::parse("https://mirror.example.com/share/omtd/dist/metainfo-vbad.json").unwrap(),
            &["https://mirror.example.com".to_string()]
        )
        .is_err());
        assert_eq!(
            metainfo_base_url("https://mirror.example.com/share/omtd/dist/metainfo-v5.11.1-beta.2.json?nocache=1"),
            "https://mirror.example.com/share/omtd/dist"
        );
    }

    /// Endless stream: hands out as many bytes as asked, counts what was
    /// actually consumed so the test can prove the reader stopped at the cap.
    struct Endless {
        served: usize,
    }
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.served += buf.len();
            buf.fill(0x41);
            Ok(buf.len())
        }
    }

    #[test]
    fn metainfo_read_is_bounded_before_any_parsing() {
        // A stream without Content-Length serving far more than the cap must
        // fail at cap+1 bytes — the reader never buffers the whole body.
        let mut endless = Endless { served: 0 };
        let error = read_capped(&mut endless, METAINFO_BYTE_CAP, "metainfo")
            .expect_err("oversized stream must be rejected");
        assert!(error.contains("unexpectedly large"), "{error}");
        assert!(
            endless.served <= METAINFO_BYTE_CAP + 64 * 1024 + 1,
            "reader consumed {} bytes; the bound did not hold",
            endless.served
        );

        // At/below the cap the full body comes back.
        let small = vec![7_u8; 1024];
        let got = read_capped(Cursor::new(small.clone()), METAINFO_BYTE_CAP, "metainfo")
            .expect("small body must read fine");
        assert_eq!(got, small);
    }

    #[test]
    fn staging_names_keep_file_extensions() {
        assert_eq!(
            sanitize_staging_name("omtn-desktop-macos-arm64-v3.61.4.app.tar.gz"),
            "omtn-desktop-macos-arm64-v3.61.4.app.tar.gz"
        );
        assert_eq!(
            sanitize_staging_name("weird name/x.zip"),
            "weird_name_x.zip"
        );
    }

    #[test]
    fn staging_dir_is_created_even_when_missing() {
        let base = tempfile::TempDir::new().unwrap();
        // app_cache_dir() may not exist yet (fresh install, OS cache clear).
        let nested = base.path().join("cache").join("deeper");
        let path = prepare_staging_path(&nested, "id-1", "omtn-android-v1.apk").unwrap();
        assert!(nested.is_dir());
        assert_eq!(path, nested.join("omtn-installer-id-1-omtn-android-v1.apk"));
        // A path occupied by a FILE cannot serve as the staging dir.
        let occupied = base.path().join("occupied");
        std::fs::write(&occupied, b"x").unwrap();
        assert!(prepare_staging_path(&occupied, "id", "k").is_err());
    }

    #[test]
    fn staging_sweep_keeps_fresh_and_foreign_files() {
        let base = tempfile::TempDir::new().unwrap();
        let stale = base.path().join("omtn-installer-old-x.zip");
        let fresh = base.path().join("omtn-installer-new-y.zip");
        let foreign = base.path().join("unrelated.bin");
        for file in [&stale, &fresh, &foreign] {
            std::fs::write(file, b"x").unwrap();
        }
        // A past cutoff expires nothing yet — an active download's file
        // (last written moments ago) must survive.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        sweep_stale_staging_files(base.path(), past);
        assert!(stale.is_file() && fresh.is_file() && foreign.is_file());
        // A far-future cutoff expires every staging file — but the foreign
        // file is not ours to touch.
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        sweep_stale_staging_files(base.path(), future);
        assert!(!stale.exists());
        assert!(!fresh.exists());
        assert!(foreign.is_file());
    }

    #[test]
    fn release_pins_decode_to_exactly_32_bytes() {
        let key = [7u8; 32];
        let encoded = base64::engine::general_purpose::STANDARD.encode(key);
        assert_eq!(decode_pin(Some(encoded)).unwrap(), key);
        assert_eq!(
            decode_pin(None).unwrap_err(),
            "no release pubkey pin configured"
        );
        assert!(decode_pin(Some("not base64!!".into())).is_err());
        assert!(decode_pin(Some(
            base64::engine::general_purpose::STANDARD.encode([0u8; 16])
        ))
        .is_err());
    }

    // installer_download_save must wait out the start→verify race instead of
    // erroring immediately (caught live on the lab omtn-linux rig: the
    // download completed and staged, but save bailed before verification).
    #[test]
    fn wait_for_verified_waits_for_late_verification() {
        let map: Arc<Mutex<HashMap<String, InstallerDownload>>> = Arc::default();
        map.lock().unwrap().insert(
            "dl".into(),
            InstallerDownload {
                owner: "win-a".into(),
                artifact_key: "k".into(),
                sha256: "00".repeat(32),
                metainfo_base: "https://dist.example.test/ch".into(),
                release_pin_b64: "AA==".into(),
                staging_path: PathBuf::from("/tmp/staged"),
                verified: false,
                saved_path: None,
                cancel: Arc::new(AtomicBool::new(false)),
                created_at: Instant::now(),
            },
        );
        let waiter_map = Arc::clone(&map);
        let waiter = std::thread::spawn(move || {
            wait_for_verified(&waiter_map, "dl", "win-a", Duration::from_secs(5))
        });
        std::thread::sleep(Duration::from_millis(250));
        assert!(!waiter.is_finished());
        map.lock().unwrap().get_mut("dl").unwrap().verified = true;
        let (path, key) = waiter.join().unwrap().expect("verified pair");
        assert_eq!(path, PathBuf::from("/tmp/staged"));
        assert_eq!(key, "k");
    }

    #[test]
    fn wait_for_verified_reports_vanished_download() {
        let map: Arc<Mutex<HashMap<String, InstallerDownload>>> = Arc::default();
        map.lock().unwrap().insert(
            "dl".into(),
            InstallerDownload {
                owner: "win-a".into(),
                artifact_key: "k".into(),
                sha256: "00".repeat(32),
                metainfo_base: "https://dist.example.test/ch".into(),
                release_pin_b64: "AA==".into(),
                staging_path: PathBuf::from("/tmp/staged"),
                verified: false,
                saved_path: None,
                cancel: Arc::new(AtomicBool::new(false)),
                created_at: Instant::now(),
            },
        );
        // Failed/cancelled downloads are removed from the map by the
        // download task — the waiter must surface that as an error.
        map.lock().unwrap().remove("dl");
        let err = wait_for_verified(&map, "dl", "win-a", Duration::from_secs(1)).unwrap_err();
        assert!(err.contains("unknown download id"), "{err}");
    }

    #[test]
    fn saved_path_resolution_requires_a_save() {
        let map: Arc<Mutex<HashMap<String, InstallerDownload>>> = Arc::default();
        map.lock().unwrap().insert(
            "dl".into(),
            InstallerDownload {
                owner: "win-a".into(),
                artifact_key: "k".into(),
                sha256: "00".repeat(32),
                metainfo_base: "https://dist.example.test/ch".into(),
                release_pin_b64: "AA==".into(),
                staging_path: PathBuf::from("/tmp/staged"),
                verified: true,
                saved_path: None,
                cancel: Arc::new(AtomicBool::new(false)),
                created_at: Instant::now(),
            },
        );
        // Verified but not saved yet — reveal must refuse.
        assert_eq!(
            resolved_saved_path(&map, "dl", "win-a").unwrap_err(),
            "download has not been saved yet"
        );
        // After save records the destination, the id resolves to it.
        map.lock().unwrap().get_mut("dl").unwrap().saved_path =
            Some(PathBuf::from("/home/u/Downloads/app.apk"));
        assert_eq!(
            resolved_saved_path(&map, "dl", "win-a").unwrap(),
            PathBuf::from("/home/u/Downloads/app.apk")
        );
        // Unknown ids never resolve.
        assert_eq!(
            resolved_saved_path(&map, "nope", "win-a").unwrap_err(),
            "unknown download id"
        );
        // Another window's download id is indistinguishable from unknown.
        assert_eq!(
            resolved_saved_path(&map, "dl", "win-b").unwrap_err(),
            "unknown download id"
        );
        assert_eq!(
            wait_for_verified(&map, "dl", "win-b", Duration::from_secs(1)).unwrap_err(),
            "unknown download id"
        );
    }

    #[test]
    fn cancelled_download_discards_entry_and_staged_bytes() {
        let base = tempfile::TempDir::new().unwrap();
        let staged = base.path().join("staged.zip");
        std::fs::write(&staged, b"bytes").unwrap();
        let state = InstallerState::default();
        state.downloads.lock().unwrap().insert(
            "dl".into(),
            InstallerDownload {
                owner: "win-a".into(),
                artifact_key: "k".into(),
                sha256: "00".repeat(32),
                metainfo_base: "https://dist.example.test/ch".into(),
                release_pin_b64: "AA==".into(),
                staging_path: staged.clone(),
                verified: true,
                saved_path: None,
                cancel: Arc::new(AtomicBool::new(false)),
                created_at: Instant::now(),
            },
        );
        // Another window cannot discard this download.
        discard_staged_download(&state, "dl", "win-b");
        assert!(state.downloads.lock().unwrap().contains_key("dl"));
        assert!(staged.is_file());
        // The owner's cancel removes the entry and its staged bytes.
        discard_staged_download(&state, "dl", "win-a");
        assert!(!state.downloads.lock().unwrap().contains_key("dl"));
        assert!(!staged.exists());
    }

    // macOS: a save dialog without a parent attaches to mainWindow / the
    // first window, so after window A starts a download and the user
    // switches to B the sheet could land on B. The dialog must be parented
    // to A's native window, and if A closed meanwhile it must not open at all.
    #[cfg(desktop)]
    #[test]
    fn save_dialog_attaches_only_to_the_owning_window() {
        use std::cell::{Cell, RefCell};
        let looked_up = RefCell::new(Vec::<String>::new());
        let shown_parent = RefCell::new(Vec::<&'static str>::new());
        let saved = desktop_save_in_owner_window(
            "win-a",
            |label| {
                looked_up.borrow_mut().push(label.to_string());
                Some("parent-a")
            },
            |parent| {
                shown_parent.borrow_mut().push(*parent);
                Ok("/tmp/saved.zip".to_string())
            },
        )
        .unwrap();
        assert_eq!(saved, "/tmp/saved.zip");
        assert_eq!(*looked_up.borrow(), ["win-a"]);
        assert_eq!(*shown_parent.borrow(), ["parent-a"]);

        // Closed owner window: the dialog must never open (rfd would
        // otherwise fall back to another window).
        let opened = Cell::new(false);
        let saved = desktop_save_in_owner_window(
            "win-a",
            |_| None::<&'static str>,
            |_: &&'static str| {
                opened.set(true);
                Ok("/tmp/elsewhere.zip".to_string())
            },
        )
        .unwrap();
        assert_eq!(saved, "cancelled");
        assert!(!opened.get());
    }
}

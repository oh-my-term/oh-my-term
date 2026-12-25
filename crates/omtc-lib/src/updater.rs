//! Self-update manifest parsing, signature verification, and atomic binary swap.
//!
//! See (archived specs, see git history) §6.3
//! for the threat model this module defends against.

use ed25519_dalek::{Signature, VerifyingKey};
use omt_common::crypto::sha256_hex;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("manifest parse error: {0}")]
    ManifestParse(String),
    #[error("manifest signature invalid")]
    SignatureInvalid,
    #[error("manifest version {manifest} is not greater than current {current}")]
    Downgrade { manifest: String, current: String },
    #[error("binary sha256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("binary decompression error: {0}")]
    Decompress(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("next_pubkey_hash field inconsistent with next_pubkey")]
    NextPubkeyHashInconsistent,
    #[error("next_pubkey is not valid base64-32-bytes")]
    NextPubkeyInvalid,
    #[error(
        "release_pubkey_b64 missing from ~/.omt/client.conf. Rerun the trusted \
         installer so the release signing key is pinned before upgrade"
    )]
    ReleasePubkeyMissing,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub sha256: String,
    pub version: String,
    pub built_at: i64,
    pub next_pubkey: String,      // base64, 32 bytes when decoded
    pub next_pubkey_hash: String, // hex SHA-256 of decoded next_pubkey
}

impl Manifest {
    /// Parse manifest JSON bytes. Does NOT verify signature — callers must
    /// call `verify_manifest_signature` on the same bytes first.
    pub fn parse(bytes: &[u8]) -> Result<Self, UpdateError> {
        serde_json::from_slice(bytes).map_err(|e| UpdateError::ManifestParse(e.to_string()))
    }

    /// Return the decoded 32-byte `next_pubkey`, or error if malformed.
    pub fn decoded_next_pubkey(&self) -> Result<[u8; 32], UpdateError> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let raw = STANDARD
            .decode(self.next_pubkey.as_bytes())
            .map_err(|_| UpdateError::NextPubkeyInvalid)?;
        if raw.len() != 32 {
            return Err(UpdateError::NextPubkeyInvalid);
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        Ok(out)
    }

    /// Verify the `next_pubkey_hash` structural-integrity field matches.
    pub fn verify_next_pubkey_hash(&self) -> Result<(), UpdateError> {
        let pk = self.decoded_next_pubkey()?;
        let hex_hash = sha256_hex(&pk);
        if hex_hash != self.next_pubkey_hash.to_ascii_lowercase() {
            return Err(UpdateError::NextPubkeyHashInconsistent);
        }
        Ok(())
    }
}

/// Verify Ed25519 signature `sig_bytes` over `body_bytes` with `pubkey_bytes`.
/// Uses `verify_strict` which rejects malleable signatures.
pub fn verify_manifest_signature(
    body_bytes: &[u8],
    sig_bytes: &[u8; 64],
    pubkey_bytes: &[u8; 32],
) -> Result<(), UpdateError> {
    let vk = VerifyingKey::from_bytes(pubkey_bytes).map_err(|_| UpdateError::SignatureInvalid)?;
    let sig = Signature::from_bytes(sig_bytes);
    vk.verify_strict(body_bytes, &sig)
        .map_err(|_| UpdateError::SignatureInvalid)
}
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// Abstraction over HTTP fetch so the updater can be driven by either
/// `reqwest` in production or a mock in tests. All URLs passed in are
/// absolute; implementations must NOT follow arbitrary redirects silently
/// between different hostnames without verifying the final body.
pub trait HttpSource {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError>;
}

pub struct UpdateOpts {
    pub current_version: String,
    pub release_host: String,
    pub canonical_fallback: String,
    pub allow_fallback: bool,
    pub binary_name: String,
    /// Runtime-pinned Ed25519 release pubkey, sourced from
    /// `~/.omt/client.conf::release_pubkey_b64`. Written OOB by `omtc init`
    /// (from the release host's `install.sh`). NOT a compile-time constant —
    /// each private deployment has its own keypair.
    pub release_pubkey: [u8; 32],
}

#[derive(Debug)]
pub struct UpdateOutcome {
    pub binary_bytes: Vec<u8>,
    pub manifest: Manifest,
    pub used_fallback: bool,
}

/// Run the verify-and-fetch update flow. Does NOT perform the atomic rename —
/// caller is responsible for writing `outcome.binary_bytes` to disk safely.
/// On any verification failure against `release_host` (and if `allow_fallback`
/// is true), retries against `canonical_fallback` with the same logic. Loud
/// logs are written to stderr at every failure.
pub fn run_update<S: HttpSource>(opts: &UpdateOpts, src: &S) -> Result<UpdateOutcome, UpdateError> {
    if opts.release_pubkey.iter().all(|&b| b == 0) {
        eprintln!(
            "[self-update] ERROR: release_pubkey_b64 is all-zeros (no pubkey pinned). \
             Rerun the trusted installer so the release signing key is pinned"
        );
        return Err(UpdateError::ReleasePubkeyMissing);
    }

    match try_from_host(&opts.release_host, opts, src) {
        Ok(mut out) => {
            out.used_fallback = false;
            Ok(out)
        }
        Err(primary_err) => {
            eprintln!(
                "[self-update] ERROR: update from release_host {host} failed: {primary_err}",
                host = opts.release_host,
            );
            if !opts.allow_fallback {
                eprintln!(
                    "[self-update] NOTE: --no-release-fallback active; not retrying canonical fallback."
                );
                return Err(primary_err);
            }
            if opts.release_host == opts.canonical_fallback {
                eprintln!("[self-update] NOTE: release_host equals canonical fallback; no retry.");
                return Err(primary_err);
            }
            eprintln!(
                "[self-update] WARN: retrying canonical fallback {fb}",
                fb = opts.canonical_fallback,
            );
            match try_from_host(&opts.canonical_fallback, opts, src) {
                Ok(mut out) => {
                    out.used_fallback = true;
                    eprintln!(
                        "[self-update] WARN: canonical fallback succeeded. The configured \
                         release_host served invalid data. Investigate."
                    );
                    Ok(out)
                }
                Err(fb_err) => {
                    eprintln!("[self-update] ERROR: canonical fallback also failed: {fb_err}");
                    // Return the downgrade error specifically (so callers can distinguish)
                    // — if BOTH hosts served a downgrade, keep that diagnostic.
                    if matches!(fb_err, UpdateError::Downgrade { .. }) {
                        Err(fb_err)
                    } else {
                        Err(primary_err)
                    }
                }
            }
        }
    }
}

fn try_from_host<S: HttpSource>(
    host: &str,
    opts: &UpdateOpts,
    src: &S,
) -> Result<UpdateOutcome, UpdateError> {
    let host = host.trim_end_matches('/');
    let manifest_url = format!("{host}/{bin}.manifest.json", bin = opts.binary_name);
    let bin_url = format!("{host}/{bin}", bin = opts.binary_name);

    // Inline-signed manifest (PR 4 onward): the `.sig` sidecar is GONE.
    // Every manifest JSON carries a top-level `signature` field that is an
    // Ed25519 signature over the canonical JSON of the manifest with the
    // `signature` field omitted. Verify that BEFORE trusting any field in
    // the manifest body.
    let manifest_bytes = src.fetch(&manifest_url)?;
    let manifest_text = std::str::from_utf8(&manifest_bytes)
        .map_err(|e| UpdateError::ManifestParse(format!("manifest not utf-8: {e}")))?;
    let pubkey_b64 = {
        use base64::{Engine, engine::general_purpose::STANDARD};
        STANDARD.encode(opts.release_pubkey)
    };
    let _ = crate::verify_manifest::verify_manifest(manifest_text, &pubkey_b64).map_err(|e| {
        eprintln!("[self-update] inline manifest signature verification failed: {e}");
        UpdateError::SignatureInvalid
    })?;
    let manifest = Manifest::parse(&manifest_bytes)?;
    manifest.verify_next_pubkey_hash()?;
    assert_newer_version(&opts.current_version, &manifest.version)?;

    let binary = src.fetch(&bin_url)?;
    let got = sha256_hex(&binary);
    if got != manifest.sha256.to_ascii_lowercase() {
        return Err(UpdateError::Sha256Mismatch {
            expected: manifest.sha256.clone(),
            actual: got,
        });
    }

    Ok(UpdateOutcome {
        binary_bytes: binary,
        manifest,
        used_fallback: false,
    })
}

/// Print a warning to `err_out` describing the override, then read one line
/// from `input`. Returns `true` iff the user typed `y` or `Y` (default: no).
///
/// The warning copy is deliberately verbose and mentions that the override
/// pins a trust anchor; a user who click-throughs has at least been warned
/// in unambiguous language.
pub fn prompt_confirm_override<R: Read, W: Write>(
    new_value: &str,
    flag: &str,
    input: R,
    mut err_out: W,
) -> Result<bool, UpdateError> {
    writeln!(
        err_out,
        "\nWARNING: {flag} changes the self-update trust anchor."
    )
    .map_err(|e| UpdateError::Io(e.to_string()))?;
    writeln!(err_out, "New value: {new_value}").map_err(|e| UpdateError::Io(e.to_string()))?;
    writeln!(
        err_out,
        "If an attacker can write to your filesystem, they could use this to"
    )
    .map_err(|e| UpdateError::Io(e.to_string()))?;
    writeln!(
        err_out,
        "silently install a trojaned omtc binary. Confirm only if you"
    )
    .map_err(|e| UpdateError::Io(e.to_string()))?;
    writeln!(
        err_out,
        "initiated this change yourself. Type 'y' to confirm [y/N]: "
    )
    .map_err(|e| UpdateError::Io(e.to_string()))?;
    err_out.flush().ok();

    let mut reader = BufReader::new(input);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| UpdateError::Io(e.to_string()))?;
    let trimmed = line.trim();
    Ok(trimmed == "y" || trimmed == "Y")
}

/// State file persisting user confirmations for `--release-host` and
/// `--no-release-fallback` overrides. Stored at
/// `~/.config/omtc/release-host-overrides.toml` (Unix) or the Windows
/// equivalent under `%APPDATA%\omtc\`. File mode on Unix: 0600.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct OverrideState {
    /// Each entry is a fully-normalized URL string the user has confirmed.
    #[serde(default)]
    pub confirmed_release_hosts: Vec<String>,
    #[serde(default)]
    pub no_fallback_confirmed: bool,
}

impl OverrideState {
    /// Return the default override-state file path.
    ///
    /// Unix: `$XDG_CONFIG_HOME/omtc/release-host-overrides.toml`
    ///        (fallback `$HOME/.config/omtc/release-host-overrides.toml`).
    /// Windows: `%APPDATA%\omtc\release-host-overrides.toml`.
    pub fn default_path() -> PathBuf {
        #[cfg(unix)]
        {
            let base = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    format!("{}/.config", std::env::var("HOME").unwrap_or_default())
                });
            PathBuf::from(base)
                .join("omtc")
                .join("release-host-overrides.toml")
        }
        #[cfg(windows)]
        {
            let base = std::env::var("APPDATA").unwrap_or_default();
            PathBuf::from(base)
                .join("omtc")
                .join("release-host-overrides.toml")
        }
    }

    pub fn load_from(path: &Path) -> Result<Self, UpdateError> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                toml::from_str(&s).map_err(|e| UpdateError::Io(format!("parse overrides: {e}")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(OverrideState::default()),
            Err(e) => Err(UpdateError::Io(format!("read overrides: {e}"))),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), UpdateError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| UpdateError::Io(format!("mkdir overrides: {e}")))?;
        }
        let body =
            toml::to_string(self).map_err(|e| UpdateError::Io(format!("encode overrides: {e}")))?;
        std::fs::write(path, body).map_err(|e| UpdateError::Io(format!("write overrides: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn is_release_host_confirmed(&self, url: &str) -> bool {
        self.confirmed_release_hosts.iter().any(|u| u == url)
    }

    pub fn confirm_release_host(&mut self, url: &str) {
        if !self.is_release_host_confirmed(url) {
            self.confirmed_release_hosts.push(url.to_string());
        }
    }

    pub fn confirm_no_fallback(&mut self) {
        self.no_fallback_confirmed = true;
    }
}

/// Return Ok iff `manifest_ver` is strictly greater than `current_ver` per
/// SemVer precedence including pre-release identifiers. Any parse failure
/// is treated as NOT-greater (fail-closed).
pub fn assert_newer_version(current_ver: &str, manifest_ver: &str) -> Result<(), UpdateError> {
    let parse = omt_common::metainfo::release_version;
    let cur = parse(current_ver);
    let man = parse(manifest_ver);
    let ok = match (cur, man) {
        (Some(c), Some(m)) => m > c,
        _ => false,
    };
    if !ok {
        return Err(UpdateError::Downgrade {
            manifest: manifest_ver.to_string(),
            current: current_ver.to_string(),
        });
    }
    Ok(())
}

/// Scheme/host gate for self-update URLs — shared by the downloader
/// ([`ReqwestSource::fetch`]) and by `omtc init/register --release-host`
/// validation, so a channel recorded on disk can never be one the downloader
/// would refuse (and vice versa).
///
/// Parsing goes through `reqwest::Url` — the same parser the HTTP client
/// applies — so a URL accepted here is one the downloader will request exactly
/// like this (schemes/hosts are case-insensitive, ports must be valid, bracket
/// hosts must be real IPv6). On top of that:
/// - `https://` anywhere;
/// - plain `http://` ONLY for loopback hosts (`localhost`, `127.0.0.0/8`,
///   `::1`) — dev/test rigs behind `DANGER_ACCEPT_INVALID_CERTS`;
/// - userinfo, query and fragment are rejected: a channel base is joined with
///   `/metainfo.json` and `/{key}`, so neither has any business in it.
pub fn is_permitted_update_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_control()) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let scheme = parsed.scheme();
    let is_https = scheme == "https";
    let is_http = scheme == "http";
    if !is_https && !is_http {
        return false;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    // Typed host, not `host_str()`: the string form of an IPv6 host is
    // BRACKETED (`[::1]`), which `Ipv6Addr::from_str` rejects — the loopback
    // exception silently never fired for `[::1]`. `Url::host()` hands us the
    // parser's own classification (Domain / Ipv4 / Ipv6), so what we accept
    // here is exactly what the client will dial.
    let is_loopback_host = url_host_is_loopback(&parsed);
    match parsed.host_str() {
        Some(host) if !host.is_empty() => is_https || is_loopback_host,
        _ => false,
    }
}

/// Loopback test on the URL's PARSED host: `localhost` by name, any
/// `127.0.0.0/8` IPv4, or `::1`. Shared by [`is_permitted_update_url`] and
/// the per-redirect-hop gate ([`is_permitted_redirect_target`]).
fn url_host_is_loopback(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Per-redirect-HOP scheme/host gate. Deliberately NARROWER than
/// [`is_permitted_update_url`]: legitimate release hosts redirect (GitHub
/// release assets hand off to a CDN with a SIGNED query string), so the
/// query/fragment/userinfo ban — a channel-BASE rule — must not apply here.
/// What must hold on every hop is the transport policy: `https://` anywhere,
/// plain `http://` only for loopback dev rigs.
fn is_permitted_redirect_target(url: &reqwest::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => url_host_is_loopback(url),
        _ => false,
    }
}

/// Redirect policy for the updater's HTTP clients: follow at most
/// [`MAX_REDIRECTS`] hops, and re-check the scheme/host policy on EVERY hop
/// ([`is_permitted_redirect_target`]). reqwest's stock `Policy::limited`
/// would silently follow a `https://` channel 302-ing to a public
/// `http://` (or an intranet) address, defeating the "public hosts must be
/// TLS" rule the initial URL is checked against.
///
/// `previous()` includes the INITIAL URL, and the stock limit compares with
/// `>` — mirror that exactly so the hop budget does not silently shrink.
const MAX_REDIRECTS: usize = 5;

fn update_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let url = attempt.url().clone();
        if !is_permitted_redirect_target(&url) {
            return attempt.error(format!(
                "redirect target not permitted (https required; plain http only for \
                 loopback): {url}"
            ));
        }
        attempt.follow()
    })
}

/// Production `HttpSource` backed by `reqwest` blocking (we already spin up
/// one runtime in the CLI; for the updater path a blocking client is simpler
/// and keeps no background state). Enforces: HTTPS-only (with loopback http
/// exception for tests) on the request AND on every redirect hop, streamed
/// body caps (`MAX_METADATA_BODY_BYTES` for `.json`, `MAX_BINARY_BODY_BYTES`
/// for artifacts), configurable timeout.
pub struct ReqwestSource {
    /// Direct-route client (`.no_proxy()`): the primary route, so a stray or
    /// broken proxy env var cannot break upgrades.
    client: reqwest::blocking::Client,
    /// Env-proxy client (default reqwest builder: honors
    /// HTTP_PROXY/HTTPS_PROXY/ALL_PROXY). `Some` only when an env proxy is
    /// visible (see [`crate::env_proxy_present`]); last-resort fallback route.
    client_proxied: Option<reqwest::blocking::Client>,
    /// Route memory, mirroring `api::ApiClient`: set once a fallback attempt
    /// succeeds via the proxy so proxy-required networks converge to
    /// proxy-first instead of paying the direct timeouts on every fetch.
    prefer_proxy: std::sync::atomic::AtomicBool,
    /// Per-read budget handed to the clients (see
    /// [`Self::body_read_total_budget`]).
    read_timeout: std::time::Duration,
}

impl ReqwestSource {
    pub fn new(timeout: std::time::Duration) -> Self {
        // DANGER_ACCEPT_INVALID_CERTS: skip TLS verification (E2E only).
        // Lets the metainfo upgrade flow talk to a self-signed E2E omts.
        // Production deployments do not set this env var, so behavior for
        // canonical-host fetches is unchanged.
        let insecure = std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok();
        let client_proxied = if crate::env_proxy_present() {
            Some(Self::build_client(timeout, false, insecure))
        } else {
            None
        };
        Self {
            client: Self::build_client(timeout, true, insecure),
            client_proxied,
            prefer_proxy: std::sync::atomic::AtomicBool::new(false),
            read_timeout: timeout,
        }
    }

    /// Total wall-clock budget for ONE body. reqwest blocking applies its
    /// timeout per `Read::read` call, so the streamed reader bounds the whole
    /// download separately: a few times the per-read budget absorbs slow
    /// links while a deliberate drip-feed still hits the deadline.
    fn body_read_total_budget(&self) -> std::time::Duration {
        self.read_timeout.saturating_mul(4)
    }

    fn build_client(
        timeout: std::time::Duration,
        no_proxy: bool,
        insecure: bool,
    ) -> reqwest::blocking::Client {
        let mut builder = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .redirect(update_redirect_policy())
            .user_agent(format!("omtc/{}", omt_common::version::CLIENT_BUILD));
        if no_proxy {
            builder = builder.no_proxy();
        }
        if insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        builder.build().expect("reqwest blocking client")
    }
}

impl HttpSource for ReqwestSource {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        if !is_permitted_update_url(url) {
            // http allowed ONLY for loopback tests; production URLs must be TLS.
            return Err(UpdateError::Network(format!(
                "URL not permitted (https required; plain http only for loopback): {url}"
            )));
        }
        use std::sync::atomic::Ordering;
        let proxied = self.client_proxied.as_ref();
        let prefer_proxy = self.prefer_proxy.load(Ordering::Relaxed) && proxied.is_some();
        // (via_proxy, client, label) — primary, primary retry, fallback.
        let mut attempts: Vec<(bool, &reqwest::blocking::Client, &str)> = Vec::with_capacity(3);
        if prefer_proxy {
            let p = proxied.unwrap();
            attempts.push((true, p, "via proxy"));
            attempts.push((true, p, "via proxy retry"));
            attempts.push((false, &self.client, "direct"));
        } else {
            attempts.push((false, &self.client, "direct"));
            attempts.push((false, &self.client, "direct retry"));
            if let Some(p) = proxied {
                attempts.push((true, p, "via proxy"));
            }
        }
        let proxy_configured = proxied.is_some();
        let mut errors: Vec<String> = Vec::new();
        let mut resp = None;
        for (i, &(via_proxy, client, label)) in attempts.iter().enumerate() {
            match client.get(url).send() {
                Ok(r) => {
                    if i > 0 {
                        // Route memory: remember which route actually worked
                        // so the next fetch skips the failed primary.
                        self.prefer_proxy.store(via_proxy, Ordering::Relaxed);
                    }
                    resp = Some(r);
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        "GET {url}: attempt {}/{} ({}) failed: {e}",
                        i + 1,
                        attempts.len(),
                        label
                    );
                    errors.push(crate::api::err_chain(label, e));
                }
            }
        }
        let Some(mut resp) = resp else {
            let mut msg = format!(
                "GET {url}: all {} attempts failed ({})",
                attempts.len(),
                errors.join("; ")
            );
            if proxy_configured {
                msg.push_str(". Hints: check that the proxy env vars point to a working proxy.");
            } else {
                msg.push_str(". Hints: if this network requires a proxy, set HTTPS_PROXY/HTTP_PROXY to a working proxy and retry.");
            }
            return Err(UpdateError::Network(msg));
        };
        let status = resp.status();
        if !status.is_success() {
            return Err(UpdateError::Network(format!("GET {url}: HTTP {status}")));
        }
        // Size caps are applied by artifact KIND, not one global number: a
        // metainfo/manifest is a small signed JSON document (a few KB), the
        // binary artifact is tens of MB. Streaming read — the previous
        // `resp.bytes()` buffered the WHOLE body before checking the cap, so
        // an oversized/hostile response was fully downloaded (and allocated)
        // before being rejected.
        let max = if url.ends_with(".json") {
            MAX_METADATA_BODY_BYTES
        } else {
            MAX_BINARY_BODY_BYTES
        };
        // Content-Length is an early reject only (a server may lie or omit
        // it); the streamed cap below is the authoritative check.
        if let Some(len) = resp.content_length()
            && len > max
        {
            return Err(UpdateError::Network(format!(
                "body too large (Content-Length {len} > {max} cap): {url}"
            )));
        }
        // Streaming read with THREE bounds: the per-request cap, a chunked
        // loop that aborts as soon as the cap is crossed (a server that omits
        // or lies about Content-Length cannot make us buffer it whole), and a
        // TOTAL wall-clock deadline. The last one matters because reqwest's
        // blocking `Read` impl recomputes its timeout deadline for EVERY
        // `read()` call (`wait::timeout` in blocking/response.rs), so a
        // server dribbling one byte per (timeout - 1)s would otherwise hold
        // this loop open indefinitely.
        let total_deadline = std::time::Instant::now() + self.body_read_total_budget();
        let mut body: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if std::time::Instant::now() >= total_deadline {
                return Err(UpdateError::Network(format!(
                    "body read exceeded its total time budget for {url}"
                )));
            }
            let n = resp
                .read(&mut chunk)
                .map_err(|e| UpdateError::Network(format!("body {url}: {e}")))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
            if body.len() as u64 > max {
                return Err(UpdateError::Network(format!(
                    "body too large (> {max} byte cap): {url}"
                )));
            }
        }
        Ok(body)
    }
}

/// Cap for signed metadata documents (`metainfo.json`, `*.manifest.json`).
/// Real documents are a few KB; this only bounds a hostile/looped response.
const MAX_METADATA_BODY_BYTES: u64 = 8 * 1024 * 1024;

/// Cap for the omtc binary artifact (compressed or bare). Release binaries
/// are tens of MB.
const MAX_BINARY_BODY_BYTES: u64 = 50 * 1024 * 1024;

/// Extract `OMT_RELEASE_PUBKEY_B64="..."` from install.sh text.
///
/// Only accepts the exact line shape `OMT_RELEASE_PUBKEY_B64="<44-char base64>"`
/// to avoid matching comments, variable re-assignments, or unrelated content.
pub fn extract_pubkey_from_install_sh(script: &str) -> Option<String> {
    for line in script.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("OMT_RELEASE_PUBKEY_B64=") else {
            continue;
        };
        let rest = rest.trim();
        let inner = rest
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')));
        let val = inner.unwrap_or(rest);
        if val.len() != 44 {
            continue;
        }
        use base64::{Engine, engine::general_purpose::STANDARD};
        if STANDARD
            .decode(val.as_bytes())
            .ok()
            .is_some_and(|v| v.len() == 32)
        {
            return Some(val.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn ephemeral_keypair() -> (SigningKey, [u8; 32]) {
        let sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let pk = sk.verifying_key().to_bytes();
        (sk, pk)
    }

    #[test]
    fn parse_valid_manifest_succeeds() {
        let json = r#"{
  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
  "version": "3.3.4",
  "built_at": 1745000000,
  "next_pubkey": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
  "next_pubkey_hash": "<unused in this test>"
}"#;
        let m = Manifest::parse(json.as_bytes()).expect("parse ok");
        assert_eq!(m.version, "3.3.4");
        assert_eq!(m.sha256.len(), 64);
    }

    #[test]
    fn valid_signature_accepted() {
        let (sk, pk) = ephemeral_keypair();
        let body = b"some-manifest-bytes";
        let sig = sk.sign(body).to_bytes();
        assert!(verify_manifest_signature(body, &sig, &pk).is_ok());
    }

    #[test]
    fn permitted_urls_accept_https_and_loopback_http() {
        // The default channel (gitea#14) and any TLS mirror.
        assert!(is_permitted_update_url(
            "https://github.com/oh-my-term/release-omtc/releases/latest/download"
        ));
        assert!(is_permitted_update_url("https://dl.example.com/omt"));
        assert!(is_permitted_update_url("https://omts.example:6443"));
        // Loopback http is for dev/test rigs only — every spelling the gate
        // documents must actually be downloadable.
        assert!(is_permitted_update_url("http://localhost:8080"));
        assert!(is_permitted_update_url(
            "http://127.0.0.1:6443/metainfo.json"
        ));
        assert!(is_permitted_update_url("http://127.5.0.1"));
        assert!(is_permitted_update_url("http://[::1]:9000/x"));
        // case-insensitive scheme/host and full-form IPv6 are legal URLs; the
        // same parser as the HTTP client decides, not a hand-rolled split.
        assert!(is_permitted_update_url("HTTPS://dl.example.com/omt"));
        assert!(is_permitted_update_url("http://LOCALHOST:8080"));
        assert!(is_permitted_update_url("http://[0:0:0:0:0:0:0:1]:8080"));
    }

    #[test]
    fn permitted_urls_reject_plain_http_and_lookalike_loopback() {
        assert!(!is_permitted_update_url("http://dl.example.com/omt"));
        // The old prefix check let this through; the parsed-host check must not.
        assert!(!is_permitted_update_url(
            "http://127.0.0.1.example.com/metainfo.json"
        ));
        assert!(!is_permitted_update_url("ftp://dl.example.com/omt"));
        assert!(!is_permitted_update_url("dl.example.com/omt"));
        assert!(!is_permitted_update_url("https://"));
        // userinfo / query / fragment have no business in a channel base.
        assert!(!is_permitted_update_url(
            "https://user:pw@dl.example.com/omt"
        ));
        assert!(!is_permitted_update_url("https://dl.example.com/omt?x=1"));
        assert!(!is_permitted_update_url("https://dl.example.com#frag"));
        // control characters are refused before parsing.
        assert!(!is_permitted_update_url("https://dl.example.com/\nomt"));
        // URLs the HTTP client itself would refuse to request: recording them
        // as a channel would only move the failure to upgrade time.
        assert!(!is_permitted_update_url("https://example.com:garbage"));
        assert!(!is_permitted_update_url("http://[::1]junk"));
        assert!(!is_permitted_update_url("https://[not-an-ip]"));
    }

    /// Redirect hops are judged by the typed parsed host too: the bracketed
    /// IPv6 string form must not sneak a loopback miss past the gate.
    #[test]
    fn redirect_target_gate_judges_scheme_and_parsed_host() {
        let ok = |u: &str| is_permitted_redirect_target(&reqwest::Url::parse(u).unwrap());
        // https anywhere, http only for loopback — same policy as the entry
        // URL, but WITHOUT the query ban (CDN hand-offs carry signed queries).
        assert!(ok(
            "https://cdn.example.com/omtc-linux-amd64-v3.86.30?sig=abc"
        ));
        assert!(ok("http://localhost:8080/x?token=1"));
        assert!(ok("http://127.0.0.1:6443/metainfo.json"));
        assert!(ok("http://[::1]:9000/x"));
        assert!(ok("http://[0:0:0:0:0:0:0:1]:8080"));
        assert!(!ok("http://dl.example.com/omt"));
        assert!(!ok("http://127.0.0.1.example.com/x"));
        assert!(!ok("ftp://dl.example.com/omt"));
        assert!(!ok("file:///etc/passwd"));
    }

    #[test]
    fn invalid_signature_rejected() {
        let (_sk, pk) = ephemeral_keypair();
        let body = b"some-manifest-bytes";
        let bad_sig = [0u8; 64];
        let err = verify_manifest_signature(body, &bad_sig, &pk).unwrap_err();
        assert!(matches!(err, UpdateError::SignatureInvalid));
    }

    #[test]
    fn tampered_body_rejected() {
        let (sk, pk) = ephemeral_keypair();
        let body = b"original";
        let sig = sk.sign(body).to_bytes();
        let tampered = b"tampered";
        let err = verify_manifest_signature(tampered, &sig, &pk).unwrap_err();
        assert!(matches!(err, UpdateError::SignatureInvalid));
    }

    #[test]
    fn newer_version_accepted() {
        assert!(assert_newer_version("3.3.3", "3.3.4").is_ok());
        assert!(assert_newer_version("3.3.3", "3.4.0").is_ok());
        assert!(assert_newer_version("3.3.3", "4.0.0").is_ok());
    }

    #[test]
    fn same_version_rejected() {
        let err = assert_newer_version("3.3.3", "3.3.3").unwrap_err();
        assert!(matches!(err, UpdateError::Downgrade { .. }));
    }

    #[test]
    fn older_version_rejected() {
        let err = assert_newer_version("3.3.3", "3.3.2").unwrap_err();
        assert!(matches!(err, UpdateError::Downgrade { .. }));
        let err = assert_newer_version("3.3.3", "2.9.9").unwrap_err();
        assert!(matches!(err, UpdateError::Downgrade { .. }));
    }

    #[test]
    fn malformed_version_rejected_as_downgrade() {
        // Unparseable versions MUST NOT silently pass.
        let err = assert_newer_version("3.3.3", "not-a-version").unwrap_err();
        assert!(matches!(err, UpdateError::Downgrade { .. }));
    }

    #[test]
    fn next_pubkey_rotation_roundtrip() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        // Manifest N is signed by key_a and announces key_b as next_pubkey.
        // Manifest N+1 is signed by key_b. Clients who installed N must
        // accept N+1 when verifying against key_b.
        let (sk_a, pk_a) = ephemeral_keypair();
        let (sk_b, pk_b) = ephemeral_keypair();

        // --- Manifest N ---
        let next_pk_b64 = STANDARD.encode(pk_b);
        let next_pk_hash = sha256_hex(&pk_b);
        let n_json = format!(
            r#"{{"sha256":"{z}","version":"3.3.4","built_at":1,"next_pubkey":"{b64}","next_pubkey_hash":"{h}"}}"#,
            z = "0".repeat(64),
            b64 = next_pk_b64,
            h = next_pk_hash,
        );
        let n_sig = sk_a.sign(n_json.as_bytes()).to_bytes();
        verify_manifest_signature(n_json.as_bytes(), &n_sig, &pk_a).unwrap();
        let n_manifest = Manifest::parse(n_json.as_bytes()).unwrap();
        n_manifest.verify_next_pubkey_hash().unwrap();
        // Client extracts the announced next key.
        let announced_next = n_manifest.decoded_next_pubkey().unwrap();
        assert_eq!(announced_next, pk_b);

        // --- Manifest N+1, signed by key_b ---
        let (_sk_c, pk_c) = ephemeral_keypair();
        let next2_b64 = STANDARD.encode(pk_c);
        let next2_hash = sha256_hex(&pk_c);
        let n1_json = format!(
            r#"{{"sha256":"{z}","version":"3.3.5","built_at":2,"next_pubkey":"{b64}","next_pubkey_hash":"{h}"}}"#,
            z = "1".repeat(64),
            b64 = next2_b64,
            h = next2_hash,
        );
        let n1_sig = sk_b.sign(n1_json.as_bytes()).to_bytes();
        // Client verifies with the key it just rotated INTO.
        verify_manifest_signature(n1_json.as_bytes(), &n1_sig, &announced_next).unwrap();

        // Signing N+1 with the OLD key_a must fail against announced_next.
        let bad_sig = sk_a.sign(n1_json.as_bytes()).to_bytes();
        assert!(verify_manifest_signature(n1_json.as_bytes(), &bad_sig, &announced_next).is_err());
    }

    use std::io::Cursor;

    #[test]
    fn prompt_accepts_lowercase_y() {
        let mut input = Cursor::new(b"y\n".to_vec());
        let mut err_out: Vec<u8> = Vec::new();
        let ok = prompt_confirm_override(
            "https://evil.example.com/",
            "--release-host",
            &mut input,
            &mut err_out,
        )
        .unwrap();
        assert!(ok);
        let msg = String::from_utf8(err_out).unwrap();
        assert!(msg.contains("https://evil.example.com/"));
        assert!(
            msg.to_lowercase().contains("trust anchor") || msg.to_lowercase().contains("warning")
        );
    }

    #[test]
    fn prompt_default_no_on_empty_and_other() {
        for reply in ["\n", "n\n", "\n\n", "no\n", "maybe\n"] {
            let mut input = Cursor::new(reply.as_bytes().to_vec());
            let mut err_out: Vec<u8> = Vec::new();
            let ok =
                prompt_confirm_override("https://x/", "--release-host", &mut input, &mut err_out)
                    .unwrap();
            assert!(!ok, "reply {reply:?} must not confirm");
        }
    }

    #[test]
    fn prompt_capital_y_accepted() {
        let mut input = Cursor::new(b"Y\n".to_vec());
        let mut err_out: Vec<u8> = Vec::new();
        let ok = prompt_confirm_override("https://x/", "--release-host", &mut input, &mut err_out)
            .unwrap();
        assert!(ok);
    }

    #[test]
    fn override_state_roundtrip_with_custom_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("release-host-overrides.toml");
        let mut state = OverrideState::default();
        state.confirm_release_host("https://mirror.example.com/omtc/");
        state.confirm_no_fallback();
        state.save_to(&path).unwrap();

        let loaded = OverrideState::load_from(&path).unwrap();
        assert!(loaded.is_release_host_confirmed("https://mirror.example.com/omtc/"));
        assert!(!loaded.is_release_host_confirmed("https://OTHER.example.com/"));
        assert!(loaded.no_fallback_confirmed);
    }

    #[test]
    fn override_state_missing_file_returns_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("does-not-exist.toml");
        let loaded = OverrideState::load_from(&path).unwrap();
        assert!(loaded.confirmed_release_hosts.is_empty());
        assert!(!loaded.no_fallback_confirmed);
    }

    #[test]
    fn override_state_file_mode_is_0600() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("overrides.toml");
            let mut state = OverrideState::default();
            state.confirm_release_host("https://x/");
            state.save_to(&path).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let mode = meta.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "override state file must be 0600");
        }
    }

    struct MockSource {
        responses: std::collections::HashMap<String, Result<Vec<u8>, UpdateError>>,
        fetch_log: std::sync::Mutex<Vec<String>>,
    }
    impl MockSource {
        fn new() -> Self {
            Self {
                responses: std::collections::HashMap::new(),
                fetch_log: std::sync::Mutex::new(Vec::new()),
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
            self.fetch_log.lock().unwrap().push(url.to_string());
            match self.responses.get(url) {
                Some(Ok(body)) => Ok(body.clone()),
                Some(Err(e)) => Err(match e {
                    UpdateError::Network(m) => UpdateError::Network(m.clone()),
                    _ => UpdateError::Network("mock error".to_string()),
                }),
                None => Err(UpdateError::Network(format!("unmocked: {url}"))),
            }
        }
    }

    /// Produce an inline-signed manifest for the new PR 4 flow (no `.sig`
    /// sidecar). The signature covers the canonical JSON of the body
    /// WITHOUT the `signature` field.
    fn make_signed_manifest(
        binary_bytes: &[u8],
        version: &str,
        sk: &ed25519_dalek::SigningKey,
    ) -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use ed25519_dalek::Signer;
        use omt_common::canonical_json::canonicalize;
        let sha = sha256_hex(binary_bytes);
        let (_next_sk, next_pk) = ephemeral_keypair();
        let body = serde_json::json!({
            "sha256": sha,
            "version": version,
            "built_at": 1_i64,
            "next_pubkey": STANDARD.encode(next_pk),
            "next_pubkey_hash": sha256_hex(&next_pk),
        });
        let sig = sk.sign(&canonicalize(&body));
        let mut full = body;
        full["signature"] = serde_json::Value::String(STANDARD.encode(sig.to_bytes()));
        serde_json::to_vec(&full).unwrap()
    }

    /// Manifest with the `signature` field intentionally replaced by an
    /// invalid base64 Ed25519 sig (all zeros, wrong key). Used to simulate
    /// a tampered/forged manifest coming from a compromised mirror.
    fn tamper_signature(manifest: &[u8]) -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let mut v: serde_json::Value = serde_json::from_slice(manifest).unwrap();
        v["signature"] = serde_json::Value::String(STANDARD.encode([0u8; 64]));
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn end_to_end_valid_update_accepted() {
        let (sk, pk) = ephemeral_keypair();
        let binary = b"NEW-BINARY-CONTENTS-v3.3.4";
        let manifest = make_signed_manifest(binary, "3.3.4", &sk);
        let mut src = MockSource::new();
        let host = "https://release.example/";
        src.set(&format!("{host}omtc-linux-amd64.manifest.json"), manifest);
        src.set(&format!("{host}omtc-linux-amd64"), binary.to_vec());

        let out = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: host.into(),
                canonical_fallback: "https://canonical.example/".into(),
                allow_fallback: true,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: pk,
            },
            &src,
        )
        .unwrap();
        assert_eq!(out.binary_bytes, binary);
        assert!(!out.used_fallback);
    }

    #[test]
    fn invalid_signature_falls_back_to_canonical() {
        let (sk, pk) = ephemeral_keypair();
        let binary = b"GOOD-BINARY";
        let good_manifest = make_signed_manifest(binary, "3.3.4", &sk);
        let tampered = tamper_signature(&good_manifest);
        let mut src = MockSource::new();
        let host = "https://compromised.example/";
        let fb = "https://canonical.example/";
        // Primary serves manifest with a TAMPERED inline signature.
        src.set(&format!("{host}omtc-linux-amd64.manifest.json"), tampered);
        // Fallback serves good everything.
        src.set(
            &format!("{fb}omtc-linux-amd64.manifest.json"),
            good_manifest,
        );
        src.set(&format!("{fb}omtc-linux-amd64"), binary.to_vec());

        let out = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: host.into(),
                canonical_fallback: fb.into(),
                allow_fallback: true,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: pk,
            },
            &src,
        )
        .unwrap();
        assert!(out.used_fallback, "must have fallen back to canonical");
        assert_eq!(out.binary_bytes, binary);
    }

    #[test]
    fn downgrade_rejected_and_fallback_also_rejects_lower() {
        let (sk, pk) = ephemeral_keypair();
        let binary = b"OLDER";
        let manifest = make_signed_manifest(binary, "3.3.2", &sk);
        let mut src = MockSource::new();
        let host = "https://release.example/";
        src.set(
            &format!("{host}omtc-linux-amd64.manifest.json"),
            manifest.clone(),
        );
        src.set(
            "https://canonical.example/omtc-linux-amd64.manifest.json",
            manifest,
        );

        let err = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: host.into(),
                canonical_fallback: "https://canonical.example/".into(),
                allow_fallback: true,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: pk,
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::Downgrade { .. }));
    }

    #[test]
    fn no_fallback_flag_does_not_retry() {
        let (sk, pk) = ephemeral_keypair();
        let binary = b"BIN";
        let good_manifest = make_signed_manifest(binary, "3.3.4", &sk);
        let tampered = tamper_signature(&good_manifest);
        let mut src = MockSource::new();
        let host = "https://release.example/";
        src.set(&format!("{host}omtc-linux-amd64.manifest.json"), tampered);
        // Fallback URL WOULD work, but we must not hit it.
        src.fail(
            "https://canonical.example/omtc-linux-amd64.manifest.json",
            "canary",
        );

        let err = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: host.into(),
                canonical_fallback: "https://canonical.example/".into(),
                allow_fallback: false,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: pk,
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::SignatureInvalid));
        let log = src.fetch_log.lock().unwrap();
        assert!(
            !log.iter()
                .any(|u| u.starts_with("https://canonical.example/")),
            "must not have touched fallback host; log: {log:?}"
        );
    }

    #[test]
    fn sha256_mismatch_falls_back() {
        let (sk, pk) = ephemeral_keypair();
        let real_binary = b"THE-REAL-BINARY";
        let fake_binary = b"TROJAN-DIFFERENT-BYTES";
        let manifest = make_signed_manifest(real_binary, "3.3.4", &sk);
        let mut src = MockSource::new();
        let host = "https://release.example/";
        let fb = "https://canonical.example/";
        src.set(
            &format!("{host}omtc-linux-amd64.manifest.json"),
            manifest.clone(),
        );
        src.set(&format!("{host}omtc-linux-amd64"), fake_binary.to_vec());
        src.set(&format!("{fb}omtc-linux-amd64.manifest.json"), manifest);
        src.set(&format!("{fb}omtc-linux-amd64"), real_binary.to_vec());

        let out = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: host.into(),
                canonical_fallback: fb.into(),
                allow_fallback: true,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: pk,
            },
            &src,
        )
        .unwrap();
        assert!(out.used_fallback);
        assert_eq!(out.binary_bytes, real_binary);
    }

    #[test]
    fn zero_release_pubkey_fails_closed_before_any_fetch() {
        let src = MockSource::new();
        // Mock will not be hit — we bail out before any fetch.
        let err = run_update(
            &UpdateOpts {
                current_version: "3.3.3".into(),
                release_host: "https://release.example/".into(),
                canonical_fallback: "https://canonical.example/".into(),
                allow_fallback: true,
                binary_name: "omtc-linux-amd64".into(),
                release_pubkey: [0u8; 32], // unpinned / missing pubkey
            },
            &src,
        )
        .unwrap_err();
        assert!(matches!(err, UpdateError::ReleasePubkeyMissing));
        let log = src.fetch_log.lock().unwrap();
        assert!(
            log.is_empty(),
            "missing pubkey must fail-closed before any fetch; log: {log:?}"
        );
    }

    #[test]
    fn next_pubkey_hash_mismatch_rejected() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let (_sk, pk) = ephemeral_keypair();
        let wrong_hash = "ff".repeat(32);
        let json = format!(
            r#"{{"sha256":"{z}","version":"3.3.4","built_at":1,"next_pubkey":"{b64}","next_pubkey_hash":"{h}"}}"#,
            z = "0".repeat(64),
            b64 = STANDARD.encode(pk),
            h = wrong_hash,
        );
        let m = Manifest::parse(json.as_bytes()).unwrap();
        assert!(matches!(
            m.verify_next_pubkey_hash().unwrap_err(),
            UpdateError::NextPubkeyHashInconsistent
        ));
    }

    #[test]
    #[ignore = "integration: spin up a local http server"]
    fn reqwest_source_fetches_small_body() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut s = stream.unwrap();
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nABC");
            }
        });
        let src = ReqwestSource::new(std::time::Duration::from_secs(5));
        let body = src.fetch(&format!("http://{addr}/x")).unwrap();
        assert_eq!(&body, b"ABC");
    }

    /// Env-mutating tests below serialize on this lock: cargo runs tests in
    /// parallel threads, and reqwest reads proxy env vars while the client is
    /// being built, so a concurrent set_var/remove_var from a sibling test
    /// would silently change which route gets exercised.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Snapshot every proxy-relevant env var and clear it, so the test's
    /// single manipulated variable is the only signal reqwest sees:
    /// - dev shells routinely export http_proxy/NO_PROXY, and NO_PROXY
    ///   containing 127.0.0.1 would make even a configured proxy skip
    ///   loopback targets;
    /// - REQUEST_METHOD makes hyper-util treat the process as CGI and
    ///   disable proxy matching entirely.
    ///   Uses var_os so non-Unicode originals survive the round-trip.
    ///   Restores everything on drop.
    struct ProxyEnvGuard(Vec<(String, Option<std::ffi::OsString>)>);

    impl ProxyEnvGuard {
        fn take() -> Self {
            const VARS: &[&str] = &[
                "ALL_PROXY",
                "all_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "NO_PROXY",
                "no_proxy",
                "REQUEST_METHOD",
            ];
            let saved = VARS
                .iter()
                .map(|k| ((*k).to_string(), std::env::var_os(k)))
                .collect();
            for k in VARS {
                // SAFETY: test-only global env mutation, serialized by ENV_LOCK.
                unsafe {
                    std::env::remove_var(k);
                }
            }
            ProxyEnvGuard(saved)
        }
    }

    impl Drop for ProxyEnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                // SAFETY: restores the snapshot taken in `take`.
                unsafe {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "integration: mutates env + spins up a local http server"]
    fn reqwest_source_ignores_dead_env_proxy_when_direct_works() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _proxy_env = ProxyEnvGuard::take();
        use std::io::Write as _;
        use std::net::TcpListener;
        // Reserve a port, then drop the listener so nothing listens there —
        // connects to it are refused instantly.
        let dead_port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // ALL_PROXY covers both schemes (HTTPS_PROXY only applies to https://,
        // and the loopback exception here is plain http://).
        // SAFETY: test-only global env mutation, matching holder.rs tests.
        unsafe {
            std::env::set_var("ALL_PROXY", format!("http://127.0.0.1:{dead_port}"));
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut s = stream.unwrap();
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nXYZ");
            }
        });
        let src = ReqwestSource::new(std::time::Duration::from_secs(5));
        let fetched = src.fetch(&format!("http://{addr}/x"));
        unsafe {
            std::env::remove_var("ALL_PROXY");
        }
        // Direct is the primary route: a dead env proxy must not break fetch.
        let body = fetched.expect("direct-first should succeed despite dead env proxy");
        assert_eq!(&body, b"XYZ");
    }

    #[test]
    #[ignore = "integration: mutates env + spins up a local http server"]
    fn reqwest_source_falls_back_to_proxy_when_direct_refused() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _proxy_env = ProxyEnvGuard::take();
        use std::io::Write as _;
        use std::net::TcpListener;
        // Fake HTTP proxy: reqwest proxies plain http:// URLs with an
        // absolute-URI GET, so a raw listener that answers every connection
        // with a fixed response is enough.
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = proxy.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in proxy.incoming() {
                let mut s = stream.unwrap();
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nPQR");
            }
        });
        // Direct target: bind then DROP so connects are refused instantly and
        // only the proxy route can succeed.
        let dead_port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // SAFETY: test-only global env mutation, matching holder.rs tests.
        unsafe {
            std::env::set_var("ALL_PROXY", format!("http://{proxy_addr}"));
        }
        let src = ReqwestSource::new(std::time::Duration::from_secs(5));
        let fetched = src.fetch(&format!("http://127.0.0.1:{dead_port}/x"));
        unsafe {
            std::env::remove_var("ALL_PROXY");
        }
        let body = fetched.expect("proxy fallback should succeed when direct is refused");
        assert_eq!(&body, b"PQR");
    }

    /// A loopback-http channel that 302s to a PUBLIC http address must be
    /// refused at the redirect hop — reqwest's stock limited policy would
    /// follow it silently and defeat the "public hosts must be TLS" rule.
    #[test]
    #[ignore = "integration: spins up a local http server"]
    fn reqwest_source_refuses_redirect_to_public_http() {
        use std::io::Write as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut s = stream.unwrap();
                // TEST-NET-3: never a loopback address, so the gate must
                // reject it before any connection is attempted.
                let _ = s.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://203.0.113.9/x\r\nContent-Length: 0\r\n\r\n",
                );
            }
        });
        let src = ReqwestSource::new(std::time::Duration::from_secs(5));
        let err = src
            .fetch(&format!("http://{addr}/x"))
            .expect_err("redirect to public http must be refused");
        let msg = err.to_string();
        assert!(
            msg.contains("not permitted"),
            "error must name the redirect gate, got: {msg}"
        );
    }

    /// The size cap must abort mid-stream, not after buffering the whole
    /// body: this server streams more than the metadata cap with NO
    /// Content-Length, so only the streamed check can catch it.
    #[test]
    #[ignore = "integration: spins up a local http server"]
    fn reqwest_source_aborts_oversized_body_midstream() {
        use std::io::Write as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut s = stream.unwrap();
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                );
                let chunk = vec![b'a'; 64 * 1024];
                let header = format!("{:x}\r\n", chunk.len());
                // Far more than MAX_METADATA_BODY_BYTES.
                for _ in 0..200 {
                    let _ = s.write_all(header.as_bytes());
                    let _ = s.write_all(&chunk);
                    let _ = s.write_all(b"\r\n");
                    let _ = s.flush();
                }
            }
        });
        let src = ReqwestSource::new(std::time::Duration::from_secs(30));
        let err = src
            .fetch(&format!("http://{addr}/metainfo.json"))
            .expect_err("oversized body must be refused");
        assert!(
            err.to_string().contains("too large"),
            "error must be the size cap, got: {err}"
        );
    }

    /// A server dribbling one byte at a time must hit the TOTAL body
    /// deadline, not ride the per-read timeout forever (reqwest blocking
    /// recomputes its timeout for every `read()` call).
    #[test]
    #[ignore = "integration: spins up a local http server + takes seconds"]
    fn reqwest_source_enforces_total_body_deadline_against_slow_drip() {
        use std::io::Write as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            // Serve ONE connection for its whole (never-ending) drip.
            let mut incoming = listener.incoming();
            if let Some(Ok(mut s)) = incoming.next() {
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                );
                let _ = s.flush();
                // One byte per 20ms, forever — far slower than any real
                // artifact transfer. Chunk framing: `1\r\n` size, `a` data.
                loop {
                    let _ = s.write_all(b"1\r\na\r\n");
                    let _ = s.flush();
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        });
        // Per-read budget 300ms -> total budget 1.2s; the drip must be cut
        // off instead of trickling forever.
        let src = ReqwestSource::new(std::time::Duration::from_millis(300));
        let started = std::time::Instant::now();
        let err = src
            .fetch(&format!("http://{addr}/metainfo.json"))
            .expect_err("slow-drip body must hit the total deadline");
        assert!(
            err.to_string().contains("time budget"),
            "error must be the total deadline, got: {err}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the deadline must cut the drip off, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn extract_pubkey_parses_double_quoted_line() {
        let b64 = "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=";
        let script = format!(
            "#!/bin/sh\n# header\nOMT_RELEASE_PUBKEY_B64=\"{b64}\"\n\
             echo install\n"
        );
        assert_eq!(
            extract_pubkey_from_install_sh(&script).as_deref(),
            Some(b64)
        );
    }

    #[test]
    fn extract_pubkey_parses_single_quoted_and_bare() {
        let b64 = "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=";
        assert_eq!(
            extract_pubkey_from_install_sh(&format!("OMT_RELEASE_PUBKEY_B64='{b64}'\n")).as_deref(),
            Some(b64)
        );
        assert_eq!(
            extract_pubkey_from_install_sh(&format!("OMT_RELEASE_PUBKEY_B64={b64}\n")).as_deref(),
            Some(b64)
        );
    }

    #[test]
    fn extract_pubkey_rejects_wrong_length_and_bad_base64() {
        assert_eq!(extract_pubkey_from_install_sh(""), None);
        assert_eq!(
            extract_pubkey_from_install_sh("OMT_RELEASE_PUBKEY_B64=\"tooshort\"\n"),
            None
        );
        // 44 chars but not valid base64 (contains `!`)
        assert_eq!(
            extract_pubkey_from_install_sh(
                "OMT_RELEASE_PUBKEY_B64=\"!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!=\"\n"
            ),
            None
        );
    }
}

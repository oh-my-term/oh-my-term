//! Signed over-the-air updater for the omta bundle embedded by omtn.
//!
//! Download and activation are deliberately separate. [`install_update`]
//! validates into `pending/`; omtn calls [`activate_pending`] before creating
//! its WebView on a later launch, then reports success with [`mark_healthy`]
//! or rolls back with [`mark_failed`].

pub mod bundle;
pub mod error;
pub mod http;
pub mod manifest;
pub mod state;
pub mod store;

pub use error::{Result, WebUpdaterError};
pub use manifest::WebManifest;
pub use state::{State, StateMachine};
pub use store::Store;

use std::fs;

use base64::{engine::general_purpose::STANDARD, Engine};

pub use crate::bundle::verify_inner_integrity;
use crate::bundle::{assert_bundle_hash, safe_extract, safe_extract_brotli};
use crate::http::{assert_url_allowed, HttpSource, UrlPolicy};
use crate::manifest::{
    assert_bundle_size, assert_newer, resolve_bundle_url, resolve_sibling_changelog_urls,
    verify_signed_changelog, verify_signed_manifest, MANIFEST_BYTES_CAP,
};
use omt_common::metainfo::BilingualChangelog;

pub struct InstallInput<'a> {
    /// Full URL of the signed channel/version manifest. It is independent of
    /// the omts base URL and URL prefix.
    pub manifest_url: &'a str,
    /// The consumer's `OMTN_CONTRACT`. Pass `None` for consumers with no
    /// native contract — the manifest's
    /// `min_omtn_contract` floor is then not applied (the signature still is).
    pub omtn_contract: Option<u32>,
    pub pinned_pubkey: &'a [u8; 32],
    /// Explicit opt-in for deployments whose update origin only supports HTTP.
    pub allow_http: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    UpToDate,
    Quarantined {
        version: String,
    },
    UpdateReady {
        new_version: String,
        built_at: i64,
        pending_pubkey_rotation: bool,
    },
}

/// Read-only counterpart of [`install_update`]: fetch and verify the signed
/// manifest, compare versions, and report whether an update is available —
/// without downloading the bundle, staging anything, or mutating `state`.
/// Use this to answer "is there a new version?" before asking the user to
/// confirm a download.
#[derive(Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    UpToDate,
    Available {
        new_version: String,
        built_at: i64,
        changelog: Option<BilingualChangelog>,
    },
    UpdateReady {
        new_version: String,
        built_at: i64,
        changelog: Option<BilingualChangelog>,
    },
    Quarantined { version: String },
}

/// Load durable updater state, or create it from the omta version bundled in
/// omtn. Call this once during native startup, then call [`activate_pending`].
pub fn load_or_new_state(store: &Store, bundled_version: &str) -> Result<State> {
    store.ensure_layout()?;
    store.cleanup_scratch()?;
    let state_path = store.state_path();
    if !state_path.exists() {
        if store.pending().exists() {
            fs::remove_dir_all(store.pending())?;
        }
        let state = State::new(bundled_version, 0);
        state.save_atomic(&state_path)?;
        return Ok(state);
    }

    let mut state = State::load(&state_path)?;
    match state.state {
        StateMachine::UpdateReady if !store.pending().exists() => {
            clear_pending_metadata(&mut state);
            state.state = StateMachine::Active;
            state.save_atomic(&state_path)?;
        }
        StateMachine::Active | StateMachine::RolledBack => {
            // This also finishes cleanup interrupted after a health or
            // quarantine verdict made it to disk.
            if store.pending().exists() {
                fs::remove_dir_all(store.pending())?;
            }
            store.clear_pending_anchor()?;
            if state.state == StateMachine::Active && state.previous_version.is_none() {
                store.finalize_healthy()?;
            }
        }
        _ => {}
    }
    Ok(state)
}

/// Align the effective version with the bundled fallback when desktop cannot
/// load a valid `active/` tree. The highest version ever accepted remains the
/// anti-downgrade floor, so a later probe can recover that exact release while
/// older releases remain blocked.
///
/// This is intentionally separate from [`adopt_newer_bundled`]: callers must
/// only use it when the bundled fallback is the version that will actually be
/// loaded (desktop has no bundle bytes to seed into `active/`). In-progress
/// swaps and health checks are left untouched so rollback/quarantine metadata
/// cannot be bypassed.
pub fn reconcile_unavailable_active_fallback(
    store: &Store,
    state: &mut State,
    bundled_version: &str,
) -> Result<bool> {
    if !matches!(state.state, StateMachine::Active | StateMachine::RolledBack) {
        return Ok(false);
    }
    let active = store.active();
    let active_missing_or_invalid = !active.exists() || verify_inner_integrity(&active).is_err();
    if !active_missing_or_invalid {
        return Ok(false);
    }
    let removed_corrupt_active = active.exists();
    if removed_corrupt_active {
        fs::remove_dir_all(&active)?;
    }

    let stale_previous_metadata = state.previous_version.is_some()
        || state.previous_built_at.is_some()
        || store.previous().exists();
    if state.current_version == bundled_version
        && state.current_built_at == 0
        && !stale_previous_metadata
    {
        return Ok(removed_corrupt_active);
    }

    // There is no valid on-disk active release to roll back to. Discard a
    // stale previous tree as well; otherwise a later failed OTA could restore
    // it while state.current_version says the embedded fallback is effective.
    if store.previous().exists() {
        fs::remove_dir_all(store.previous())?;
    }
    state.current_version = bundled_version.to_string();
    state.current_built_at = 0;
    state.previous_version = None;
    state.previous_built_at = None;
    state.save_atomic(&store.state_path())?;
    Ok(true)
}

/// Make a newer omta shipped inside a newly installed omtn the local floor.
/// Stored OTA trees older than that floor are removed so the shell loader uses
/// its embedded fallback. Anti-downgrade/quarantine history is preserved.
pub fn adopt_newer_bundled(
    store: &Store,
    state: &mut State,
    bundled_version: &str,
    bundled_tar_gz: Option<&[u8]>,
) -> Result<bool> {
    match assert_newer(&state.current_version, bundled_version) {
        Ok(()) => {}
        Err(WebUpdaterError::Downgrade { .. }) => return Ok(false),
        Err(error) => return Err(error),
    }
    // Drop OTA-only dirs. active/ is re-seeded from the bundle when its bytes
    // are available (mobile), so the OTA system has a real dir to manage and
    // future OTA swaps can roll back to it; otherwise (desktop) active/ is
    // orphaned and the embedded fallback serves the newly-adopted bundle.
    for path in [store.pending(), store.previous(), store.previous_old()] {
        if path.exists() {
            fs::remove_dir_all(path)?;
        }
    }
    store.clear_pending_anchor()?;
    if let Some(tar_gz) = bundled_tar_gz {
        if store.active().exists() {
            fs::remove_dir_all(store.active())?;
        }
        let staging = store.new_staging_dir()?;
        safe_extract(tar_gz, &staging)?;
        verify_inner_integrity(&staging)?;
        fs::rename(staging, store.active())?;
    } else if store.active().exists() {
        fs::remove_dir_all(store.active())?;
    }
    // If this exact bundled version previously failed its health check, do not
    // silently trust it: re-verify via HealthCheck so the native watchdog can
    // re-run it (mark_healthy clears failed_version on success; a repeat
    // failure re-quarantines). See issue #100.
    let previously_failed = state.failed_version.as_deref() == Some(bundled_version);
    state.current_version = bundled_version.to_string();
    state.current_built_at = 0;
    if assert_newer(&state.highest_seen_version, bundled_version).is_ok() {
        state.highest_seen_version = bundled_version.to_string();
    }
    state.previous_version = None;
    state.previous_built_at = None;
    clear_pending_metadata(state);
    state.state = if previously_failed {
        StateMachine::HealthCheck
    } else {
        StateMachine::Active
    };
    state.save_atomic(&store.state_path())?;
    Ok(true)
}

/// The staged-pending bundle reported as an [`InstallOutcome::UpdateReady`].
/// Used when a check/probe arrives while `pending/` already holds a bundle.
fn pending_as_update_ready(state: &State) -> InstallOutcome {
    InstallOutcome::UpdateReady {
        new_version: state.pending_version.clone().unwrap_or_default(),
        built_at: state.pending_built_at.unwrap_or(0),
        pending_pubkey_rotation: state.pending_next_pubkey.is_some(),
    }
}

fn is_prerelease_version(version: &str) -> bool {
    omt_common::metainfo::release_version(version)
        .is_some_and(|parsed| !parsed.pre.is_empty())
}

/// Whether a verified manifest may be downloaded for the effective current
/// release without violating the monotonic anti-downgrade floor. A manifest
/// strictly above the floor is a normal update; the exact floor is also
/// allowed when effective current is lower because `active/` had disappeared
/// and the embedded fallback is serving instead. The recovery form must still
/// be at least as new as the last accepted manifest timestamp, while versions
/// below the floor remain blocked.
fn manifest_is_installable(
    state: &State,
    manifest_version: &str,
    manifest_built_at: i64,
) -> Result<bool> {
    manifest_is_installable_for_target(state, manifest_version, manifest_built_at, false)
}

/// Like [`manifest_is_installable`], but when `explicit_target` is true and the
/// requested signed manifest is a pre-release (`X.Y.Z-<pre>`), allows switching
/// across pre-releases on the same or newer `(major, minor, patch)` line as long
/// as it remains strictly above any seen stable release floor. Stable targets
/// and automatic updates always follow the strict monotonic rule.
fn manifest_is_installable_for_target(
    state: &State,
    manifest_version: &str,
    manifest_built_at: i64,
    explicit_target: bool,
) -> Result<bool> {
    if explicit_target && is_prerelease_version(manifest_version) {
        if manifest_version == state.current_version {
            return Ok(false);
        }
        let target_ver = omt_common::metainfo::release_version(manifest_version).ok_or_else(|| {
            WebUpdaterError::ManifestParse(format!("bad manifest version: {manifest_version}"))
        })?;
        let floor_ver = omt_common::metainfo::release_version(&state.highest_seen_version)
            .ok_or_else(|| {
                WebUpdaterError::ManifestParse(format!(
                    "bad floor version: {}",
                    state.highest_seen_version
                ))
            })?;
        if floor_ver.pre.is_empty() {
            return Ok(target_ver > floor_ver);
        }
        let target_core = (target_ver.major, target_ver.minor, target_ver.patch);
        let floor_core = (floor_ver.major, floor_ver.minor, floor_ver.patch);
        return Ok(target_core >= floor_core);
    }
    match assert_newer(&state.current_version, manifest_version) {
        Ok(()) => {}
        Err(WebUpdaterError::Downgrade { .. }) => return Ok(false),
        Err(error) => return Err(error),
    }
    match assert_newer(&state.highest_seen_version, manifest_version) {
        Ok(()) => Ok(true),
        Err(WebUpdaterError::Downgrade { .. })
            if state.highest_seen_version == manifest_version =>
        {
            Ok(manifest_built_at >= state.last_seen_built_at)
        }
        Err(WebUpdaterError::Downgrade { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Fetch, verify and unpack a newer omta into `pending/`. Active files and the
/// currently running WebView are never changed by this function.
pub fn install_update<H: HttpSource>(
    input: &InstallInput<'_>,
    store: &Store,
    state: &mut State,
    http: &H,
) -> Result<InstallOutcome> {
    install_update_target(input, store, state, http, None)
}

pub fn install_update_target<H: HttpSource>(
    input: &InstallInput<'_>,
    store: &Store,
    state: &mut State,
    http: &H,
    target: Option<&str>,
) -> Result<InstallOutcome> {
    if let (Some(want), Some(pending)) = (target, state.pending_version.as_deref()) {
        if want != pending {
            return Err(WebUpdaterError::State(format!("omta {pending} is already staged")));
        }
    }
    store.ensure_layout()?;
    store.cleanup_scratch()?;
    match state.state {
        // A pending bundle is already staged — report it as such. Folding
        // this into UpToDate made the UI claim "running the latest
        // (current)" while a newer omta sat in pending/ waiting for its
        // activation (restart or hot swap).
        StateMachine::UpdateReady => {
            return Ok(pending_as_update_ready(state));
        }
        StateMachine::Swapping | StateMachine::HealthCheck => {
            return Err(WebUpdaterError::State(format!(
                "cannot download while state is {:?}",
                state.state
            )))
        }
        StateMachine::Active | StateMachine::RolledBack => {}
    }
    let policy = UrlPolicy {
        allow_http: input.allow_http,
    };
    if http
        .url_policy()
        .is_some_and(|http_policy| http_policy != policy)
    {
        return Err(WebUpdaterError::UrlPolicyMismatch);
    }
    assert_url_allowed(input.manifest_url, policy)?;

    let manifest_bytes = http.fetch(input.manifest_url, MANIFEST_BYTES_CAP)?;
    let manifest = verify_signed_manifest(&manifest_bytes, input.pinned_pubkey)?;
    if let Some(want) = target {
        if manifest.version != want {
            return Err(WebUpdaterError::State(format!(
                "requested omta {want}, signed channel offers {}", manifest.version
            )));
        }
        if want != state.current_version && state.failed_version.as_deref() != Some(want)
            && !manifest_is_installable_for_target(state, want, manifest.built_at, true)? {
            return Err(WebUpdaterError::State(format!("omta {want} is below the allowed update floor")));
        }
    } else if manifest.version.contains('-') {
        return Ok(InstallOutcome::UpToDate);
    }
    manifest.verify_contract(input.omtn_contract)?;
    assert_bundle_size(manifest.bundle.size)?;

    if state.failed_version.as_deref() == Some(manifest.version.as_str()) {
        return Ok(InstallOutcome::Quarantined {
            version: manifest.version,
        });
    }
    if state.pending_version.as_deref() == Some(manifest.version.as_str()) {
        // The advertised version is already staged in pending/ — same honest
        // report as above, with the manifest's authoritative built_at.
        return Ok(InstallOutcome::UpdateReady {
            new_version: manifest.version,
            built_at: manifest.built_at,
            pending_pubkey_rotation: state.pending_next_pubkey.is_some(),
        });
    }
    if !manifest_is_installable_for_target(state, &manifest.version, manifest.built_at, target.is_some())? {
        return Ok(InstallOutcome::UpToDate);
    }
    // Prefer Brotli companion bundle when advertised in the signed manifest
    // (smaller transfer size), falling back cleanly to the canonical gzip
    // bundle on download failure. Both paths enforce manifest-declared size
    // cap + exact actual downloaded byte count + SHA-256 verification.
    let mut used_brotli = false;
    let bundle_path = store
        .tmp_dir()
        .join(format!("omta-{}.bundle", manifest.version));
    if let Some(br) = &manifest.bundle.brotli {
        if assert_bundle_size(br.size).is_ok() {
            if let Ok(br_url) = resolve_bundle_url(input.manifest_url, &br.url, policy) {
                if http.fetch_to_file(&br_url, &bundle_path, br.size).is_ok() {
                    let actual_br = fs::metadata(&bundle_path).map(|m| m.len()).unwrap_or(0);
                    if actual_br == br.size && assert_bundle_hash(&bundle_path, &br.sha256).is_ok()
                    {
                        used_brotli = true;
                    } else {
                        let _ = fs::remove_file(&bundle_path);
                    }
                }
            }
        }
    }
    if !used_brotli {
        let bundle_url = resolve_bundle_url(input.manifest_url, &manifest.bundle.url, policy)?;
        http.fetch_to_file(&bundle_url, &bundle_path, manifest.bundle.size)?;
        let actual_size = fs::metadata(&bundle_path)?.len();
        if actual_size != manifest.bundle.size {
            return Err(WebUpdaterError::DownloadSizeMismatch {
                expected: manifest.bundle.size,
                actual: actual_size,
            });
        }
        assert_bundle_hash(&bundle_path, &manifest.bundle.sha256)?;
    }

    let staging = store.new_staging_dir()?;
    let archive_bytes = fs::read(&bundle_path)?;
    if used_brotli {
        safe_extract_brotli(&archive_bytes, &staging)?;
    } else {
        safe_extract(&archive_bytes, &staging)?;
    }
    verify_inner_integrity(&staging)?;
    store.replace_pending(&staging)?;
    // Keep the verified bundle bytes + signed manifest beside pending/ so
    // activation can re-verify against the pinned key (issue #184 N1).
    fs::rename(&bundle_path, store.pending_bundle())?;
    fs::write(store.pending_manifest(), &manifest_bytes)?;

    let pending_rotation = manifest.decoded_next_pubkey()? != *input.pinned_pubkey;
    state.pending_version = Some(manifest.version.clone());
    state.pending_built_at = Some(manifest.built_at);
    state.pending_next_pubkey = pending_rotation.then_some(manifest.next_pubkey);
    // Opt-in pre-releases must not raise the monotonic anti-downgrade floor:
    // rolling back or switching between test builds (e.g. 5.11.6-beta ->
    // 5.11.3-beta.1) must remain possible while older stable versions stay
    // blocked by the highest stable release seen.
    if !is_prerelease_version(&manifest.version) {
        state.highest_seen_version = manifest.version.clone();
        state.last_seen_built_at = state.last_seen_built_at.max(manifest.built_at);
    }
    state.state = StateMachine::UpdateReady;
    state.save_atomic(&store.state_path())?;

    Ok(InstallOutcome::UpdateReady {
        new_version: manifest.version,
        built_at: manifest.built_at,
        pending_pubkey_rotation: pending_rotation,
    })
}

/// Probe the signed channel without side effects. Mirrors the pre-download
/// portion of [`install_update`]: state-machine guard, URL policy, manifest
/// fetch/verify, contract and size checks, and the quarantine/pending/newer
/// comparisons. It never calls `fetch_to_file`, never writes to `store`, and
/// never mutates `state`, so it is safe to run before asking the user to
/// confirm a download.
fn fetch_probe_changelog<H: HttpSource>(
    input: &InstallInput<'_>,
    policy: UrlPolicy,
    manifest: &WebManifest,
    http: &H,
) -> Option<BilingualChangelog> {
    if let Some(inline) = manifest.changelog.clone().and_then(|c| c.into_non_empty()) {
        return Some(inline);
    }
    for url in resolve_sibling_changelog_urls(input.manifest_url, &manifest.version, policy) {
        if let Ok(bytes) = http.fetch(&url, MANIFEST_BYTES_CAP) {
            if let Some(cl) = verify_signed_changelog(&bytes, input.pinned_pubkey, &manifest.version)
            {
                return Some(cl);
            }
        }
    }
    None
}

pub fn probe_update<H: HttpSource>(
    input: &InstallInput<'_>,
    state: &State,
    http: &H,
) -> Result<ProbeOutcome> {
    match state.state {
        // Same honesty as install_update: a staged pending bundle must not be
        // reported as "up to date" — the UI would claim the CURRENT version
        // is the latest while a newer one waits in pending/.
        StateMachine::UpdateReady => {
            return Ok(ProbeOutcome::UpdateReady {
                new_version: state.pending_version.clone().unwrap_or_default(),
                built_at: state.pending_built_at.unwrap_or(0),
                changelog: None,
            });
        }
        StateMachine::Swapping | StateMachine::HealthCheck => {
            return Err(WebUpdaterError::State(format!(
                "cannot probe while state is {:?}",
                state.state
            )))
        }
        StateMachine::Active | StateMachine::RolledBack => {}
    }
    let policy = UrlPolicy {
        allow_http: input.allow_http,
    };
    if http
        .url_policy()
        .is_some_and(|http_policy| http_policy != policy)
    {
        return Err(WebUpdaterError::UrlPolicyMismatch);
    }
    assert_url_allowed(input.manifest_url, policy)?;

    let manifest_bytes = http.fetch(input.manifest_url, MANIFEST_BYTES_CAP)?;
    let manifest = verify_signed_manifest(&manifest_bytes, input.pinned_pubkey)?;
    if manifest.version.contains('-') {
        return Ok(ProbeOutcome::UpToDate);
    }
    manifest.verify_contract(input.omtn_contract)?;
    assert_bundle_size(manifest.bundle.size)?;

    if state.failed_version.as_deref() == Some(manifest.version.as_str()) {
        return Ok(ProbeOutcome::Quarantined {
            version: manifest.version,
        });
    }
    if state.pending_version.as_deref() == Some(manifest.version.as_str()) {
        let changelog = fetch_probe_changelog(input, policy, &manifest, http);
        return Ok(ProbeOutcome::UpdateReady {
            new_version: manifest.version,
            built_at: manifest.built_at,
            changelog,
        });
    }
    if manifest_is_installable(state, &manifest.version, manifest.built_at)? {
        let changelog = fetch_probe_changelog(input, policy, &manifest, http);
        Ok(ProbeOutcome::Available {
            new_version: manifest.version,
            built_at: manifest.built_at,
            changelog,
        })
    } else {
        Ok(ProbeOutcome::UpToDate)
    }
}

/// Re-verify the staged pending tree against the pinned release key before
/// activation (issue #184 N1). `verify_inner_integrity` alone cannot catch a
/// same-uid local tamper: the attacker can rewrite the extracted files AND
/// `FILES.sha256` together. The anchor — bundle bytes + signed manifest kept
/// beside `pending/` — closes that hole, because a matching signature cannot
/// be produced without the release private key. On success the pending tree
/// is re-extracted from the verified bytes, discarding any tampered copy.
fn reverify_pending_anchor(store: &Store, state: &State, pinned_pubkey: &[u8; 32]) -> Result<()> {
    let manifest_bytes = fs::read(store.pending_manifest()).map_err(|e| {
        WebUpdaterError::State(format!(
            "pending activation anchor missing (re-download required): {e}"
        ))
    })?;
    let manifest = verify_signed_manifest(&manifest_bytes, pinned_pubkey)?;
    if manifest.version != state.pending_version.as_deref().unwrap_or("") {
        return Err(WebUpdaterError::State(format!(
            "anchor version {} != staged {}",
            manifest.version,
            state.pending_version.as_deref().unwrap_or("")
        )));
    }
    let pending_path = store.pending_bundle();
    let use_brotli = match &manifest.bundle.brotli {
        Some(br) if assert_bundle_hash(&pending_path, &br.sha256).is_ok() => true,
        _ => {
            assert_bundle_hash(&pending_path, &manifest.bundle.sha256)?;
            false
        }
    };
    let staging = store.new_staging_dir()?;
    let archive_bytes = fs::read(&pending_path)?;
    if use_brotli {
        safe_extract_brotli(&archive_bytes, &staging)?;
    } else {
        safe_extract(&archive_bytes, &staging)?;
    }
    verify_inner_integrity(&staging)?;
    store.replace_pending(&staging)?;
    Ok(())
}

/// Quarantine a pending bundle whose activation check failed: mark the
/// version failed, restoring the last good tree if activation already moved it.
fn quarantine_pending(store: &Store, state: &mut State, pending_version: &str) -> Result<()> {
    if state.state == StateMachine::Swapping {
        store.restore_previous_if_active_missing()?;
    }
    let mut settled = state.clone();
    settled.failed_version = Some(pending_version.to_string());
    settled.previous_version = None;
    settled.previous_built_at = None;
    clear_pending_metadata(&mut settled);
    settled.state = StateMachine::RolledBack;
    // While state says Swapping, absence of pending/ means it was already
    // activated. Commit the verdict before removing pending/ so a restart
    // can never confuse the restored tree with the rejected release.
    settled.save_atomic(&store.state_path())?;
    *state = settled;
    if store.pending().exists() {
        fs::remove_dir_all(store.pending())?;
    }
    store.clear_pending_anchor()
}

/// Activate a downloaded omta before WebView creation. The operation is
/// idempotent when resumed from `SWAPPING` after a process/power failure.
/// Returns true only when omtn must health-check the newly active version.
/// `pinned_pubkey` is required whenever a pending tree is staged — a missing
/// pin is fail-closed (quarantine + re-download), never a silent bypass.
pub fn activate_pending(
    store: &Store,
    state: &mut State,
    pinned_pubkey: Option<&[u8; 32]>,
) -> Result<bool> {
    if !matches!(
        state.state,
        StateMachine::UpdateReady | StateMachine::Swapping
    ) {
        return Ok(false);
    }
    let pending_version = state
        .pending_version
        .clone()
        .ok_or_else(|| WebUpdaterError::State("pending version missing".into()))?;
    let pending_built_at = state
        .pending_built_at
        .ok_or_else(|| WebUpdaterError::State("pending built_at missing".into()))?;

    if state.state == StateMachine::UpdateReady {
        let check = pinned_pubkey.ok_or_else(|| {
            WebUpdaterError::State(
                "release key not pinned; refusing to activate a staged bundle".into(),
            )
        });
        if let Err(error) = check.and_then(|key| reverify_pending_anchor(store, state, key)) {
            quarantine_pending(store, &mut *state, &pending_version)?;
            return Err(error);
        }
        state.previous_version = Some(state.current_version.clone());
        state.previous_built_at = Some(state.current_built_at);
        state.state = StateMachine::Swapping;
        state.save_atomic(&store.state_path())?;
    } else if store.pending().exists() {
        // Crash-resume mid-SWAPPING: the tree sat on disk through the crash
        // window — hold it to the same signed-anchor bar before the rename.
        // (Once the rename has happened pending/ is gone and this is a no-op.)
        let check = pinned_pubkey.ok_or_else(|| {
            WebUpdaterError::State(
                "release key not pinned; refusing to activate a staged bundle".into(),
            )
        });
        if let Err(error) = check.and_then(|key| reverify_pending_anchor(store, state, key)) {
            quarantine_pending(store, &mut *state, &pending_version)?;
            return Err(error);
        }
    }

    if !store.finish_pending_activation()? {
        return Err(WebUpdaterError::State(
            "activation has no pending or active directory".into(),
        ));
    }
    state.current_version = pending_version;
    state.current_built_at = pending_built_at;
    state.pending_version = None;
    state.pending_built_at = None;
    state.state = StateMachine::HealthCheck;
    state.save_atomic(&store.state_path())?;
    Ok(true)
}

/// Commit a healthy omta and return an authorized replacement trust root, if
/// the signed manifest announced one. The caller persists the returned key.
pub fn mark_healthy(store: &Store, state: &mut State) -> Result<Option<[u8; 32]>> {
    if state.state != StateMachine::HealthCheck {
        return Ok(None);
    }
    if state.rollback_had_previous.is_some() {
        return Err(WebUpdaterError::State("rollback already started".into()));
    }
    let rotated = state
        .pending_next_pubkey
        .as_deref()
        .map(decode_pubkey)
        .transpose()?;
    // Keep rollback data until Active is durable.
    let mut settled = state.clone();
    settled.previous_version = None;
    settled.previous_built_at = None;
    settled.pending_next_pubkey = None;
    settled.failed_version = None;
    settled.state = StateMachine::Active;
    settled.save_atomic(&store.state_path())?;
    *state = settled;
    // Failure to clean up must not suppress an authorized pin rotation after
    // committing Active. load_or_new_state retries interrupted cleanup.
    if let Err(error) = store
        .finalize_healthy()
        .and_then(|()| store.clear_pending_anchor())
    {
        eprintln!("omta-updater: committed update, cleanup will be retried: {error}");
    }
    Ok(rotated)
}

/// Roll back an omta that failed its startup health check. The bad version is
/// quarantined and `highest_seen_version`/`last_seen_built_at` stay monotonic.
pub fn mark_failed(store: &Store, state: &mut State, bundled_version: &str) -> Result<()> {
    if state.state != StateMachine::HealthCheck {
        return Ok(());
    }
    let state_path = store.state_path();
    let had_previous = match state.rollback_had_previous {
        Some(had_previous) => had_previous,
        None => {
            let had_previous = store.previous().exists();
            let mut intent = state.clone();
            intent.rollback_had_previous = Some(had_previous);
            intent.save_atomic(&state_path)?;
            *state = intent;
            had_previous
        }
    };
    store.rollback(had_previous)?;
    store.clear_pending_anchor()?;
    let mut settled = state.clone();
    settled.current_version = settled
        .previous_version
        .take()
        .unwrap_or_else(|| bundled_version.to_string());
    settled.current_built_at = settled.previous_built_at.take().unwrap_or(0);
    settled.failed_version = Some(state.current_version.clone());
    clear_pending_metadata(&mut settled);
    settled.state = StateMachine::RolledBack;
    settled.save_atomic(&state_path)?;
    *state = settled;
    Ok(())
}

fn decode_pubkey(encoded: &str) -> Result<[u8; 32]> {
    STANDARD
        .decode(encoded)
        .map_err(|_| WebUpdaterError::NextPubkeyInvalid)?
        .try_into()
        .map_err(|_| WebUpdaterError::NextPubkeyInvalid)
}

fn clear_pending_metadata(state: &mut State) {
    state.pending_version = None;
    state.pending_built_at = None;
    state.pending_next_pubkey = None;
    state.rollback_had_previous = None;
}

/// Seed/recover active omta from the copy bundled in omtn.
pub fn seed_from_bundle_if_needed(
    store: &Store,
    state: &mut State,
    bundled_version: &str,
    bundled_tar_gz: &[u8],
) -> Result<bool> {
    store.ensure_layout()?;
    let bundled = omt_common::metainfo::release_version(bundled_version)
        .ok_or_else(|| WebUpdaterError::ManifestParse(format!("bad bundled: {bundled_version}")))?;
    let active_ok = store.active().join("terminal.html").exists()
        && verify_inner_integrity(&store.active()).is_ok();
    if active_ok {
        match omt_common::metainfo::release_version(&state.current_version) {
            Some(current) if current >= bundled => return Ok(false),
            None => return Ok(false),
            Some(_) => {}
        }
    }

    if store.active().exists() {
        fs::remove_dir_all(store.active())?;
    }
    let staging = store.new_staging_dir()?;
    safe_extract(bundled_tar_gz, &staging)?;
    verify_inner_integrity(&staging)?;
    fs::rename(staging, store.active())?;

    state.current_version = bundled_version.to_string();
    state.current_built_at = 0;
    if crate::manifest::assert_newer(&state.highest_seen_version, bundled_version).is_ok() {
        state.highest_seen_version = bundled_version.to_string();
    }
    state.previous_version = None;
    state.previous_built_at = None;
    clear_pending_metadata(state);
    state.state = StateMachine::Active;
    state.save_atomic(&store.state_path())?;
    Ok(true)
}

#[cfg(test)]
mod seed_tests {
    use std::io::Cursor;

    use flate2::{write::GzEncoder, Compression};
    use sha2::{Digest, Sha256};
    use tar::{Builder, Header};
    use tempfile::TempDir;

    use super::*;

    fn bundle(html: &[u8]) -> Vec<u8> {
        let hash = omt_common::crypto::hex_lower(&Sha256::digest(html));
        let files = format!("{hash}  terminal.html\n");
        let gzip = GzEncoder::new(Vec::new(), Compression::fast());
        let mut tar = Builder::new(gzip);
        for (path, bytes) in [("terminal.html", html), ("FILES.sha256", files.as_bytes())] {
            let mut header = Header::new_gnu();
            header.set_path(path).unwrap();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append(&header, Cursor::new(bytes)).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn seed_creates_verified_active_tree() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        let mut state = State::new("0.0.0", 0);
        assert!(seed_from_bundle_if_needed(
            &store,
            &mut state,
            "1.0.0",
            &bundle(b"<html>seed</html>")
        )
        .unwrap());
        assert_eq!(state.current_version, "1.0.0");
        verify_inner_integrity(&store.active()).unwrap();
    }

    #[test]
    fn seed_does_not_downgrade_valid_active_tree() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        let mut state = State::new("0.0.0", 0);
        seed_from_bundle_if_needed(&store, &mut state, "2.0.0", &bundle(b"new")).unwrap();
        assert!(!seed_from_bundle_if_needed(&store, &mut state, "1.0.0", &bundle(b"old")).unwrap());
        assert_eq!(
            fs::read(store.active().join("terminal.html")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn corrupt_active_is_recovered_without_lowering_highest_seen() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        fs::create_dir_all(store.active()).unwrap();
        fs::write(store.active().join("terminal.html"), b"corrupt").unwrap();
        let mut state = State::new("3.0.0", 100);
        assert!(seed_from_bundle_if_needed(&store, &mut state, "1.0.0", &bundle(b"seed")).unwrap());
        assert_eq!(state.current_version, "1.0.0");
        assert_eq!(state.highest_seen_version, "3.0.0");
    }

    #[test]
    fn restart_between_restore_and_state_commit_keeps_known_good_tree() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        for (path, html) in [(store.active(), b"bad"), (store.previous(), b"old")] {
            fs::create_dir(&path).unwrap();
            safe_extract(&bundle(html), &path).unwrap();
        }
        let mut state = State::new("2.0.0", 200);
        state.state = StateMachine::HealthCheck;
        state.previous_version = Some("1.0.0".into());
        state.previous_built_at = Some(100);
        // Persist the intent, then stop between restoring the previous tree
        // and committing RolledBack to state.json.
        state.rollback_had_previous = Some(true);
        state.save_atomic(&store.state_path()).unwrap();
        fs::rename(store.active(), store.root().join("failed-test")).unwrap();
        let mut state = load_or_new_state(&store, "0.9.0").unwrap();
        assert!(mark_healthy(&store, &mut state).is_err());
        fs::rename(store.previous(), store.active()).unwrap();

        let mut state = load_or_new_state(&store, "0.9.0").unwrap();
        mark_failed(&store, &mut state, "0.9.0").unwrap();
        assert_eq!(
            fs::read(store.active().join("terminal.html")).unwrap(),
            b"old"
        );
        assert_eq!(state.current_version, "1.0.0");
        assert_eq!(state.last_seen_built_at, 200);
        assert_eq!(state.failed_version.as_deref(), Some("2.0.0"));
        assert_eq!(state.state, StateMachine::RolledBack);
        assert_eq!(State::load(&store.state_path()).unwrap(), state);
    }

    #[test]
    fn interrupted_health_commit_leaves_the_previous_tree_for_rollback() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        fs::create_dir(store.previous()).unwrap();
        let mut state = State::new("2.0.0", 200);
        state.state = StateMachine::HealthCheck;
        state.previous_version = Some("1.0.0".into());
        state.save_atomic(&store.state_path()).unwrap();
        let blocked_temp_file = store.state_path().with_extension("json.tmp");
        fs::create_dir(&blocked_temp_file).unwrap();

        assert!(mark_healthy(&store, &mut state).is_err());
        assert!(store.previous().is_dir());
        assert_eq!(state.state, StateMachine::HealthCheck);
        fs::remove_dir(&blocked_temp_file).unwrap();
        mark_healthy(&store, &mut state).unwrap();
        assert_eq!(state.state, StateMachine::Active);
        // Simulate a process that died before post-commit cleanup.
        fs::create_dir_all(store.previous()).unwrap();
        load_or_new_state(&store, "1.0.0").unwrap();
        assert!(!store.previous().exists());
    }

    #[test]
    fn rejecting_pending_after_first_swap_rename_restores_previous() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        fs::create_dir(store.previous()).unwrap();
        fs::write(store.previous().join("terminal.html"), b"old").unwrap();
        fs::create_dir(store.pending()).unwrap();
        let mut state = State::new("1.0.0", 100);
        state.state = StateMachine::Swapping;
        state.previous_version = Some("1.0.0".into());
        state.pending_version = Some("2.0.0".into());
        state.pending_built_at = Some(200);
        state.save_atomic(&store.state_path()).unwrap();

        assert!(activate_pending(&store, &mut state, None).is_err());
        assert_eq!(
            fs::read(store.active().join("terminal.html")).unwrap(),
            b"old"
        );
        assert_eq!(state.current_version, "1.0.0");
        assert_eq!(state.state, StateMachine::RolledBack);
        assert!(!store.pending().exists());
        assert_eq!(State::load(&store.state_path()).unwrap(), state);
    }

    #[test]
    fn newer_bundled_version_replaces_older_ota_trees_but_keeps_quarantine_floor() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        for path in [store.active(), store.pending(), store.previous()] {
            fs::create_dir_all(path).unwrap();
        }
        let mut state = State::new("1.0.0", 100);
        state.highest_seen_version = "3.0.0".into();
        state.failed_version = Some("3.0.0".into());
        state.pending_version = Some("1.1.0".into());
        state.pending_built_at = Some(110);
        state.state = StateMachine::UpdateReady;
        state.save_atomic(&store.state_path()).unwrap();

        assert!(adopt_newer_bundled(&store, &mut state, "2.0.0", None).unwrap());
        assert_eq!(state.current_version, "2.0.0");
        assert_eq!(state.highest_seen_version, "3.0.0");
        assert_eq!(state.failed_version.as_deref(), Some("3.0.0"));
        assert_eq!(state.state, StateMachine::Active);
        assert!(!store.active().exists());
        assert!(!store.pending().exists());
        assert!(!store.previous().exists());
    }

    #[test]
    fn older_bundled_version_does_not_replace_newer_ota() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        let mut state = State::new("2.0.0", 100);
        assert!(!adopt_newer_bundled(&store, &mut state, "1.0.0", None).unwrap());
        assert_eq!(state.current_version, "2.0.0");
    }

    #[test]
    fn missing_active_reconciles_effective_version_without_lowering_floor() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        let mut state = State::new("3.54.11", 100);
        state.highest_seen_version = "3.54.11".into();
        state.save_atomic(&store.state_path()).unwrap();

        assert!(reconcile_unavailable_active_fallback(&store, &mut state, "3.54.3").unwrap());
        assert_eq!(state.current_version, "3.54.3");
        assert_eq!(state.current_built_at, 0);
        assert_eq!(state.highest_seen_version, "3.54.11");
        assert_eq!(state.state, StateMachine::Active);

        let mut aligned = State::new("3.54.11", 0);
        assert!(!reconcile_unavailable_active_fallback(&store, &mut aligned, "3.54.11").unwrap());
    }

    #[test]
    fn corrupt_active_reconciles_to_bundled_version_without_lowering_floor() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        fs::create_dir_all(store.active()).unwrap();
        fs::write(store.active().join("terminal.html"), b"corrupt").unwrap();
        fs::write(store.active().join("FILES.sha256"), b"not a checksum\n").unwrap();

        let mut state = State::new("3.54.11", 100);
        state.highest_seen_version = "3.54.11".into();
        state.save_atomic(&store.state_path()).unwrap();

        assert!(reconcile_unavailable_active_fallback(&store, &mut state, "3.54.3").unwrap());
        assert!(!store.active().exists());
        assert_eq!(state.current_version, "3.54.3");
        assert_eq!(state.highest_seen_version, "3.54.11");
    }

    #[test]
    fn recovery_floor_allows_exact_floor_but_blocks_older_versions() {
        let mut state = State::new("3.54.3", 0);
        state.highest_seen_version = "3.54.11".into();
        state.last_seen_built_at = 100;

        assert!(manifest_is_installable(&state, "3.54.11", 100).unwrap());
        assert!(manifest_is_installable(&state, "3.54.11", 101).unwrap());
        assert!(!manifest_is_installable(&state, "3.54.11", 99).unwrap());
        assert!(!manifest_is_installable(&state, "3.54.10", 101).unwrap());
        assert!(!manifest_is_installable(&state, "3.54.3", 101).unwrap());
    }

    #[test]
    fn canonical_semver_order_places_0_dev_below_beta_rc_and_stable() {
        let ladder = [
            "5.14.1",
            "5.14.2-0.dev.20270101.g0123456",
            "5.14.2-0.dev.20270102.ge117d42",
            "5.14.2-alpha.1",
            "5.14.2-beta.1",
            "5.14.2-beta.2",
            "5.14.2-rc.1",
            "5.14.2",
        ];
        for pair in ladder.windows(2) {
            assert!(
                assert_newer(pair[0], pair[1]).is_ok(),
                "expected {} < {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn explicit_prerelease_target_can_switch_within_line_without_breaking_stable_floor() {
        // Legacy dev APK booted on 5.14.2-dev.20270101.e117d42 can explicitly install 5.14.2-beta.1,
        // while downgrading to an older line (5.14.1 or 5.14.1-beta.9) stays blocked.
        let dev_state = State::new("5.14.2-dev.20270101.e117d42", 100);
        assert!(
            manifest_is_installable_for_target(&dev_state, "5.14.2-beta.1", 101, true).unwrap()
        );
        assert!(
            !manifest_is_installable_for_target(&dev_state, "5.14.1-beta.9", 101, true).unwrap()
        );
        assert!(!manifest_is_installable_for_target(&dev_state, "5.14.1", 101, true).unwrap());
        assert!(manifest_is_installable_for_target(&dev_state, "5.14.2", 101, true).unwrap());

        // Stable floor 5.14.1 with current 5.14.2-beta.2 allows switching back to 5.14.2-beta.1,
        // while still blocking 5.14.1-beta.9 and 5.14.1.
        let mut beta_state = State::new("5.14.2-beta.2", 200);
        beta_state.highest_seen_version = "5.14.1".into();
        assert!(
            manifest_is_installable_for_target(&beta_state, "5.14.2-beta.1", 150, true).unwrap()
        );
        assert!(
            !manifest_is_installable_for_target(&beta_state, "5.14.1-beta.9", 250, true).unwrap()
        );
        assert!(!manifest_is_installable_for_target(&beta_state, "5.14.1", 250, true).unwrap());
    }

    #[test]
    fn adopt_re_verifies_bundled_version_that_previously_failed() {
        // issue #100: adopt must not silently un-quarantine a previously-failed
        // bundled version. Re-enter HealthCheck so the watchdog can re-run it,
        // and seed active/ from the bundle bytes (mobile) so a future OTA swap
        // has a rollback target. failed_version is NOT cleared here — mark_healthy
        // clears it once the re-verification succeeds.
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        let mut state = State::new("1.0.0", 100);
        state.failed_version = Some("2.0.0".into()); // bundled 2.0.0 previously failed
        state.save_atomic(&store.state_path()).unwrap();

        let bytes = bundle(b"<html>2.0.0</html>");
        assert!(adopt_newer_bundled(&store, &mut state, "2.0.0", Some(&bytes)).unwrap());
        assert_eq!(state.current_version, "2.0.0");
        assert_eq!(state.state, StateMachine::HealthCheck);
        assert_eq!(state.failed_version.as_deref(), Some("2.0.0"));
        assert!(store.active().join("terminal.html").exists());
    }

    #[test]
    fn adopt_keeps_active_when_bundled_not_previously_failed() {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        store.ensure_layout().unwrap();
        let mut state = State::new("1.0.0", 100);
        state.failed_version = Some("3.0.0".into()); // a different version failed
        let bytes = bundle(b"<html>2.0.0</html>");
        assert!(adopt_newer_bundled(&store, &mut state, "2.0.0", Some(&bytes)).unwrap());
        assert_eq!(state.state, StateMachine::Active);
        assert!(store.active().join("terminal.html").exists());
    }
}

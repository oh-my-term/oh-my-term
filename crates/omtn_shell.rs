use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use omt_common::crypto::hex_lower;
use sha2::{Digest, Sha256};
use std::path::Path;

const ALLOWED_ENTRIES: &[&str] = &[
    "admin.html",
    "index.html",
    "native-confirm.html",
    "native-ssh-creds.html",
    "oauth-callback.html",
    "onboarding.html",
    "profile-switcher.html",
    "terminal.html",
    "trusted-devices.html",
];
/// issue #16 (codex round 2): the entries that are the SHELL's own security
/// UI — the native confirmation and the SSH-credentials page. They load
/// through `omta_load_entry` like every other entry but must never follow
/// the OTA-activated omta: a shell newer than the active bundle hands these
/// pages kinds the bundle's build never knew (copy missing next to a live
/// Approve), and an older bundle's copy of the page lacks the current
/// safeguards. The build-embedded page — assembled, dictionary inlined — is
/// the one the shell was built and tested with.
#[allow(dead_code)] // desktop-only: mobile confirms via a system dialog, so its omta_load_entry has no shell-owned branch
pub fn is_shell_owned_entry(entry: &str) -> bool {
    matches!(entry, "native-confirm.html" | "native-ssh-creds.html" | "profile-switcher.html")
}

const MAX_HTML_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CHECKSUM_FILE_BYTES: u64 = 1024 * 1024;

/// Flag file name that enables verbose `tracing::debug!` logging of the omta
/// load / health-check path. Default off; create this file in the app's
/// data directory and restart to turn it on (Android: `adb shell run-as
/// <pkg> touch files/<FLAG>`; desktop: prefer `RUST_LOG`/`OMT_DEBUG`).
pub const DEBUG_LOAD_LOG_FLAG: &str = "debug_load_logging";

/// Whether verbose load/health-check tracing is enabled via the flag file.
/// Checked once at startup (subscriber arming) — restart to take effect.
#[allow(dead_code)] // used by omtn-android setup; desktop uses RUST_LOG/OMT_DEBUG env instead
pub fn debug_load_logging_enabled(app_data_dir: &Path) -> bool {
    app_data_dir.join(DEBUG_LOAD_LOG_FLAG).exists()
}

/// Status snapshot surfaced to omta (and the startup status layer) via the
/// `omta_update_get_status` command. Shared across omtn-android/omtn-desktop so
/// the state→status mapping lives in one place.
#[derive(Clone, Debug, serde::Serialize)]
pub struct OmtaUpdateStatus {
    pub state: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub built_at: Option<i64>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Pure presentation mapping from the updater state machine to [`OmtaUpdateStatus`].
/// Extracted from each binary's `omta_update_get_status` so it is unit-testable
/// (incl. the HealthCheck → "activating" variant) and not duplicated.
pub fn omta_update_status_from_state(state: &omta_updater::State) -> OmtaUpdateStatus {
    match state.state {
        omta_updater::StateMachine::UpdateReady => {
            let pending = state
                .pending_version
                .clone()
                .unwrap_or_else(|| "unknown".into());
            OmtaUpdateStatus {
                state: "update_ready".to_string(),
                current_version: state.current_version.clone(),
                latest_version: state.pending_version.clone(),
                built_at: state.pending_built_at,
                message: format!("omta {pending} will activate after restart"),
                source: None,
            }
        }
        omta_updater::StateMachine::RolledBack => {
            let failed = state
                .failed_version
                .clone()
                .unwrap_or_else(|| "unknown".into());
            OmtaUpdateStatus {
                state: "quarantined".to_string(),
                current_version: state.current_version.clone(),
                latest_version: state.failed_version.clone(),
                built_at: None,
                message: format!("omta {failed} is quarantined after a failed health check"),
                source: None,
            }
        }
        omta_updater::StateMachine::HealthCheck => OmtaUpdateStatus {
            state: "activating".to_string(),
            current_version: state.current_version.clone(),
            latest_version: Some(state.current_version.clone()),
            built_at: None,
            message: format!(
                "omta {} is undergoing its startup health check",
                state.current_version
            ),
            source: None,
        },
        // Active | Swapping — normal operation.
        _ => OmtaUpdateStatus {
            state: "active".to_string(),
            current_version: state.current_version.clone(),
            latest_version: None,
            built_at: None,
            message: "omta updates are enabled".to_string(),
            source: None,
        },
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct OmtaUpdateConfig {
    #[serde(alias = "enabled")]
    pub update_enabled: bool,
    pub manifest_url: Option<String>,
    pub allow_http: bool,
    pub pinned_pubkey_b64: Option<String>,
}

#[derive(Clone)]
pub struct OmtaRuntime {
    web_root: std::path::PathBuf,
    state: std::sync::Arc<std::sync::Mutex<RuntimeState>>,
    /// Serve-source evidence for the health-check gate ([`ServeLedger`]) —
    /// its own mutex, so a serve never has to touch the updater state lock's
    /// critical section. Lock order is `state` → `served`, never the reverse.
    served: std::sync::Arc<std::sync::Mutex<ServeLedger>>,
    /// Lock-free mirror of [`RuntimeState::generation`], stored ONLY at a
    /// window-open site (under the state lock, Release) so a page load can
    /// stamp its record without ever waiting on that lock (Acquire). A stale
    /// read can only stamp a serve into the window it actually raced with —
    /// which the gate then ignores — never grant a newer window evidence.
    generation_mirror: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// The persisted updater state plus the HealthCheck window identity
/// (gitea#15). Both live under the SAME mutex: a window can only be opened
/// (generation bump) or re-checked (watchdog rollback) inside the critical
/// section, which is what closes the check-then-act gap the previous
/// lock-free generation atomic left open.
#[derive(Debug, Clone)]
struct RuntimeState {
    persisted: omta_updater::State,
    /// Monotonic HealthCheck window id. The initialize-time window is 0;
    /// every runtime window OPEN bumps it under the lock. Watchdogs carry
    /// the id they were armed for and re-check it under the lock before
    /// rolling anything back.
    generation: u64,
}

impl RuntimeState {
    fn new(persisted: omta_updater::State) -> Self {
        Self {
            persisted,
            generation: 0,
        }
    }
}

/// Entries whose page reports `omta_ready` (omta's `notifyOmtaReady` callers:
/// the terminal tail and the onboarding page). Only these can commit a health
/// check, so only their serve source is evidence about the activated bundle.
const READY_REPORTING_ENTRIES: &[&str] = &["terminal.html", "onboarding.html"];

/// Where an `omta_load_entry` serve took its page bytes from. The health check
/// cares (gitea#19 follow-up): a page served from [`ServedEntrySource::Active`]
/// IS the activated bundle, while the build-embedded fallback is the rollback
/// target itself — an OLD build that still reads the activated version from
/// `omta_update_get_status` (status-first shell_bridge) and would otherwise
/// vouch for a bundle it never was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServedEntrySource {
    /// The activated OTA bundle (`web/active/`).
    Active,
    /// The build-embedded fallback page.
    BundledFallback,
}

impl ServedEntrySource {
    /// The label `audit_served_entry` logs (historical spellings kept).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::BundledFallback => "bundled-fallback",
        }
    }
}

/// The page a reporting WebView currently shows, and where its bytes came
/// from. One record per WebView: a serve of ANY entry replaces the previous
/// one, because a navigation means the earlier page is gone (see
/// [`ServeLedger::record`]).
#[derive(Debug)]
struct PageServe {
    entry: String,
    source: ServedEntrySource,
}

/// Per-HealthCheck-window evidence of which page each reporting WebView was
/// served, and from where (gitea#19 follow-up; page-level binding per the
/// codex round-3 review). Deliberately NOT part of [`RuntimeState`]:
/// `omta_load_entry` records a serve from a command that must never wait
/// behind the updater state lock (a download holds it across the whole
/// fetch, and desktop's loader wraps the entry load in a 15s guard), so this
/// lives on its own mutex and the state lock is only ever taken BEFORE it
/// (never the other way round).
#[derive(Debug, Default)]
struct ServeLedger {
    /// HealthCheck window (generation) → the page evidence per REPORTER.
    /// The reporter is the shell's own identity for the WebView that called
    /// `omta_load_entry` — desktop: the tauri [`tauri::WebviewWindow`] label
    /// (injected into the command, never sent by the page); mobile: the
    /// fixed single-WebView key. Binding evidence to the loading WebView is
    /// what keeps a report from borrowing another page's (or another
    /// window's) active serve.
    page_serves: std::collections::HashMap<u64, std::collections::HashMap<String, PageServe>>,
    /// Reporter → the load id whose result may still publish (see
    /// [`ServeLedger::begin_load`]). A read that finishes after a newer load
    /// began can no longer reach a document, so it must not overwrite the
    /// newer load's record.
    pending_load: std::collections::HashMap<String, u64>,
    /// Monotonic load-id source for [`ServeLedger::begin_load`].
    load_counter: u64,
}

impl ServeLedger {
    /// Stamp the START of a load for `reporter` and hand back its id. Only
    /// the most recently begun load per reporter may publish evidence: its
    /// response is the one the WebView is still awaiting, while an older
    /// load's response is dead once the WebView navigated on (mobile reads
    /// run on a blocking pool, so a slow read CAN finish after a newer load).
    fn begin_load(&mut self, reporter: &str) -> u64 {
        self.load_counter += 1;
        self.pending_load
            .insert(reporter.to_string(), self.load_counter);
        self.load_counter
    }

    /// Publish what a load served, IF it is still its reporter's latest load
    /// (a stale load is dropped: its document is gone and publishing would
    /// replace the record of the load that actually reached the WebView).
    /// Returns whether the record was accepted, so the caller can log a drop
    /// OUTSIDE the ledger lock (this critical section must stay I/O-free).
    /// Last publish wins PER REPORTER, across entries: onboarding navigating
    /// to terminal must replace onboarding's record with terminal's, so a
    /// fallback terminal can never inherit the active record of a page the
    /// SAME WebView has already left. (Per-entry last-serve-wins would still
    /// let that fallback terminal report ride in on the active onboarding
    /// record.)
    fn record(
        &mut self,
        load: u64,
        generation: u64,
        reporter: &str,
        entry: &str,
        source: ServedEntrySource,
    ) -> bool {
        if self.pending_load.get(reporter) != Some(&load) {
            return false;
        }
        self.page_serves.entry(generation).or_default().insert(
            reporter.to_string(),
            PageServe {
                entry: entry.to_string(),
                source,
            },
        );
        true
    }

    /// A new window opened: older windows' records can never be consulted
    /// again (`mark_ready` looks up the CURRENT generation only), so drop
    /// them instead of growing the map across a process lifetime. Pending
    /// load ids go with them, and that is deliberate fail-closed behavior: a
    /// read stamped before the window opened must not publish evidence into
    /// the new one. Liveness survives because the post-activation reload
    /// always begins a NEW load (fresh stamp) — the dropped record belongs to
    /// a document the activation replaced or is about to replace.
    fn reset(&mut self) {
        self.page_serves.clear();
        self.pending_load.clear();
    }

    /// Whether THIS WebView's current page is a readiness-reporting entry the
    /// given window served from `active/`. Anything else fails closed: an
    /// unknown reporter (a page the loader never served — e.g. a window
    /// navigated straight to an entry without a `omta_load_entry` pass), a
    /// reporter whose current page is a bundled fallback, or one sitting on a
    /// page that never reports ready (`native-confirm.html`, admin/oauth…).
    fn reporter_is_on_active_ready_entry(&self, generation: u64, reporter: &str) -> bool {
        self.page_serves
            .get(&generation)
            .and_then(|pages| pages.get(reporter))
            .is_some_and(|serve| {
                serve.source == ServedEntrySource::Active
                    && READY_REPORTING_ENTRIES.contains(&serve.entry.as_str())
            })
    }

    fn latest_source_for(&self, generation: u64, reporter: &str) -> Option<ServedEntrySource> {
        self.page_serves
            .get(&generation)
            .and_then(|pages| pages.get(reporter))
            .map(|serve| serve.source)
    }
}

/// Decode the persisted release pin for activation-time re-verification
/// (issue #184 N1). Returns `None` when no pin is configured or the stored
/// pin is malformed — `activate_pending` treats a missing pin as fail-closed
/// for any staged pending bundle, so a machine that never configured OTA
/// starts normally while a staged bundle still cannot bypass the signature.
fn decode_activation_pin(pinned_pubkey_b64: Option<&str>) -> Option<[u8; 32]> {
    let encoded = pinned_pubkey_b64?;
    match BASE64
        .decode(encoded)
        .map_err(|_| "invalid base64".to_string())
        .and_then(|bytes| bytes.try_into().map_err(|_| "wrong length".to_string()))
    {
        Ok(key) => Some(key),
        Err(error) => {
            tracing::warn!("omta release pin unusable for activation re-verify: {error}");
            None
        }
    }
}

/// A ready report as the shell received it: the reporting WebView's
/// shell-side identity plus the serve-evidence snapshot taken AT RECEIVE
/// TIME ([`OmtaRuntime::capture_ready_report`]). The snapshot travels with
/// the report through the commit retry loop, so a report the updater state
/// lock makes wait cannot borrow evidence a later load (a navigation, or a
/// recycled window label) earned in the meantime — codex round-4. The
/// identity is shell-owned end to end and never round-trips through the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyReport {
    reporter: String,
    generation: u64,
    is_on_active_ready_entry: bool,
}

/// Tri-state result of `mark_ready`, so callers never need a blocking lock
/// to tell "lost the lock race" (retry) apart from "nothing to commit".
#[derive(Debug, PartialEq, Eq)]
pub enum ReadyOutcome {
    /// Health check committed; carries the authorized rotated release key
    /// when the signed manifest announced one.
    Committed(Option<String>),
    /// Not in HealthCheck — already settled elsewhere, nothing to do.
    NotHealthCheck,
    /// State lock held by another operation (e.g. a download or a hot-swap
    /// activation in flight) — retry later.
    Locked,
    /// The report carries no proof that the reporting WebView itself was
    /// served the activated bundle in this window (gitea#19 follow-up;
    /// page-level binding per the codex round-3 review): a bundled fallback
    /// serve, a page that never reports ready, a WebView the loader never
    /// served, or a report the shell could not attribute at all. Deliberately
    /// ignored, no state change. Callers answer `true` so the page stops
    /// re-sending: retrying cannot change the answer, and the health-check
    /// watchdog owns this window's outcome.
    SuppressedFallbackServe,
}

impl OmtaRuntime {
    pub fn initialize(
        app_data_dir: &Path,
        bundled_version: &str,
        bundle_bytes: Option<&[u8]>,
        pinned_pubkey_b64: Option<&str>,
    ) -> Result<Self, String> {
        let web_root = app_data_dir.join("web");
        let store = omta_updater::Store::new(&web_root);
        let mut state = omta_updater::load_or_new_state(&store, bundled_version)
            .map_err(|error| error.to_string())?;
        // A HealthCheck persisted across runs is a residual from a prior session
        // that crashed mid-health-check. adopt only runs when bundled > current,
        // so if we see HealthCheck AND adopt did not run, it's that residual —
        // treat it as failed. adopt's OWN HealthCheck (A2: bundled was previously
        // failed) must NOT be pre-failed here; the native watchdog re-verifies it.
        let persisted_health_check = state.state == omta_updater::StateMachine::HealthCheck;
        let adopted =
            omta_updater::adopt_newer_bundled(&store, &mut state, bundled_version, bundle_bytes)
                .map_err(|error| error.to_string())?;
        // Desktop has no bundle bytes to seed into active/. If an older omtn
        // replaced a newer one while the OTA tree was missing or invalid, the
        // embedded fallback is what the loader will serve; make that effective
        // version explicit while retaining highest_seen as the anti-downgrade floor.
        if bundle_bytes.is_none() {
            omta_updater::reconcile_unavailable_active_fallback(
                &store,
                &mut state,
                bundled_version,
            )
            .map_err(|error| error.to_string())?;
        }
        if persisted_health_check && !adopted {
            omta_updater::mark_failed(&store, &mut state, bundled_version)
                .map_err(|error| error.to_string())?;
        }
        let activation_pin = decode_activation_pin(pinned_pubkey_b64);
        omta_updater::activate_pending(&store, &mut state, activation_pin.as_ref())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            web_root,
            state: std::sync::Arc::new(std::sync::Mutex::new(RuntimeState::new(state))),
            served: std::sync::Arc::new(std::sync::Mutex::new(ServeLedger::default())),
            generation_mirror: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }

    /// The HealthCheck window a page load belongs to, WITHOUT taking the
    /// state lock (a load must never wait behind a download, and desktop's
    /// `omta_load_entry` runs on the main thread). Callers MUST capture this
    /// BEFORE reading the entry: a read that started in an older window is
    /// that older window's evidence, even if it is recorded after a newer
    /// activation already opened its window (codex review of this batch).
    pub fn current_generation_unlocked(&self) -> u64 {
        self.generation_mirror
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Stamp the start of an `omta_load_entry` for `reporter` and hand back
    /// the load id its publish must carry (see [`Self::record_served_entry`]).
    /// Must be called at command-receive time, BEFORE the read — arrival
    /// order is document order, which is what "the WebView's latest load"
    /// means (a blocking-pool read that starts later can still finish later,
    /// so the stamp may not be taken inside the read task).
    pub fn begin_omta_load(&self, reporter: &str) -> u64 {
        let mut ledger = self
            .served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ledger.begin_load(reporter)
    }

    /// Record where a serve's page bytes came from, and WHICH WebView took
    /// them (gitea#19 follow-up; page-level binding per the codex round-3
    /// review). Both shells call this from `omta_load_entry` with the load id
    /// [`Self::begin_omta_load`] handed out before the read, the generation
    /// captured BEFORE the read, the reporter the command itself ran for, and
    /// the source the SAME read produced, so a serve never re-reads the
    /// active entry — and never the state file — for bookkeeping, and a
    /// record is never dropped for lock contention. The reporter must be a
    /// shell-side identity (desktop window label / mobile fixed key), never a
    /// page-supplied string: the gate would otherwise trust the very page it
    /// is checking.
    pub fn record_served_entry(
        &self,
        load: u64,
        generation: u64,
        reporter: &str,
        entry: &str,
        source: ServedEntrySource,
    ) {
        // A panic while holding this lock cannot have corrupted a plain map,
        // and a lost record is fail-OPEN for the gate — so take the inner
        // guard instead of degrading the evidence (same idiom as
        // omtn-desktop's omta_config_write_lock). The critical section stays
        // I/O-free: a dropped record is logged after the guard is gone.
        let accepted = {
            let mut ledger = self
                .served
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ledger.record(load, generation, reporter, entry, source)
        };
        if !accepted {
            tracing::debug!(
                reporter,
                load,
                "omtn: dropped a stale omta entry read (a newer load owns the WebView)"
            );
        }
    }

    /// A new HealthCheck window opened: the pages are about to be (re)served,
    /// so previous windows' evidence must not gate the new one.
    fn reset_serve_ledger(&self) {
        let mut ledger = self
            .served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ledger.reset();
    }

    /// Open a NEW HealthCheck window: bump the generation under the state
    /// lock, reset the ledger, and publish the new id to the lock-free mirror
    /// LAST (Release) — a serve that observes the new id (Acquire load) can
    /// only record AFTER the reset, so a record for the current window can
    /// never be wiped by the window opening.
    fn open_new_window(&self, rs: &mut RuntimeState) -> u64 {
        rs.generation += 1;
        self.reset_serve_ledger();
        self.generation_mirror
            .store(rs.generation, std::sync::atomic::Ordering::Release);
        rs.generation
    }

    /// Query whether `reporter` was last served from the active OTA directory
    /// or the build-embedded fallback in the current generation.
    pub fn served_source_for(&self, reporter: &str) -> Option<ServedEntrySource> {
        let generation = self.current_generation_unlocked();
        let ledger = self
            .served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ledger.latest_source_for(generation, reporter)
    }

    pub fn snapshot(&self) -> Result<omta_updater::State, String> {
        self.state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())
            .map(|rs| rs.persisted.clone())
    }

    /// The HealthCheck window id a watchdog armed RIGHT NOW must carry.
    /// Startup arms read this (the initialize-time window is 0); hot-swap
    /// arms get their window id from `activate_now` instead, captured inside
    /// the activation critical section (gitea#15).
    #[allow(dead_code)] // used by both platforms' setup watchdog arms, which are cfg-gated
    pub fn current_generation(&self) -> Result<u64, String> {
        self.state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())
            .map(|rs| rs.generation)
    }

    /// Whether a newly-activated omta is currently undergoing its startup
    /// health check. The native WebView watchdog arms only while this is true.
    #[allow(dead_code)] // used by both platforms' setup watchdog arms, which are cfg-gated
    pub fn is_health_check(&self) -> Result<bool, String> {
        Ok(self.snapshot()?.state == omta_updater::StateMachine::HealthCheck)
    }

    /// Capture a ready report for `reporter` at command-receive time: the
    /// WebView's ledger record is read NOW, and the resulting [`ReadyReport`]
    /// must be handed to `mark_ready` unchanged for every commit retry. The
    /// ledger record the reporter had when its report arrived is the page
    /// that produced the report; anything the ledger gains afterwards belongs
    /// to a different page and must never be picked up by a waiting report.
    ///
    /// Known residual (codex round-2 review, accepted): tauri runs EVERY
    /// command body inside a spawned future (`respond_async_serialized_inner`
    /// → `async_runtime::spawn`), sync and async alike, so there is no true
    /// "receive time" a shell-side hook could capture at and no per-invoke
    /// document identity. A command body CAN therefore be polled after a
    /// LATER command's body — this snapshot might read a record a later load
    /// published, and a late load body might publish over a newer load. Both
    /// need the runtime to starve one already-received command for longer
    /// than a whole loader pass (>100 ms prime delay + entry read) while
    /// another worker runs the rest, AND a navigation to interleave, during a
    /// health-check window; in the ready case the activated page has then
    /// really loaded (checksum-verified), so the commit is substantively
    /// sound. Closing it outright needs a per-document nonce the page echoes
    /// (an omta protocol change, out of shell-side scope) — not a shell-side
    /// hook, which does not exist.
    pub fn capture_ready_report(&self, reporter: &str) -> ReadyReport {
        // state → served is the allowed lock order; taking `served` alone
        // (the state lock is NOT held here) never violates it.
        let ledger = self
            .served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = self.current_generation_unlocked();
        ReadyReport {
            reporter: reporter.to_string(),
            generation,
            is_on_active_ready_entry: ledger
                .reporter_is_on_active_ready_entry(generation, reporter),
        }
    }

    /// Commit a health check on behalf of the WebView that reported ready.
    /// `report` is the receive-time [`ReadyReport`]; `None` means the shell
    /// could not attribute the command call to a WebView, which is
    /// fail-closed: an unattributable report proves nothing about the
    /// activated bundle and is ignored.
    pub fn mark_ready(
        &self,
        version: &str,
        report: Option<&ReadyReport>,
    ) -> Result<ReadyOutcome, String> {
        tracing::debug!(version, "omtn: omta_ready received");
        // gitea#19 follow-up: only a page served from active/ IS the activated
        // bundle. A fallback serve reads the same `omta_update_get_status`
        // current_version (status-first shell_bridge) while actually being the
        // OLD build, so committing it would finalize a health check for a
        // bundle that never loaded — and `mark_healthy` → `finalize_healthy`
        // would delete the only rollback copy. Neither mark_healthy nor
        // mark_failed here: the fallback IS the rollback target, so its report
        // carries no rollback semantics to exercise (a first-install serve has
        // no activation window at all). The watchdog owns the outcome and
        // rolls the window back at its deadline.
        let Some(report) = report else {
            tracing::warn!(
                version,
                "omtn: omta_ready suppressed — the shell could not attribute the report \
                 to a WebView (fail-closed)"
            );
            return Ok(ReadyOutcome::SuppressedFallbackServe);
        };
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            // Callers must NEVER disambiguate this with a blocking lock —
            // check_for_update holds the same lock across the whole network
            // download, and omta_ready used to be a sync (main-thread)
            // command: waiting here froze every window's UI.
            Err(std::sync::TryLockError::WouldBlock) => return Ok(ReadyOutcome::Locked),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("omta updater state lock poisoned".to_string())
            }
        };
        if state.persisted.state != omta_updater::StateMachine::HealthCheck {
            tracing::debug!("omtn: mark_ready no-op (not in HealthCheck anymore)");
            return Ok(ReadyOutcome::NotHealthCheck);
        }
        if state.persisted.current_version != version {
            diag_log(
                "ready_mismatch",
                &format!(
                    "expected={} got={version} reporter={}",
                    state.persisted.current_version, report.reporter
                ),
            );
            return Err(format!(
                "omta ready version mismatch: expected {}, got {version}",
                state.persisted.current_version
            ));
        }
        if state.generation != report.generation {
            // The window moved while this report waited for the lock: its
            // evidence was captured for an OLDER window and must not commit
            // the new one (the new window's own reload reports for itself).
            diag_log(
                "ready_suppressed",
                &format!(
                    "reason=gen_moved version={version} reporter={} captured={} current={}",
                    report.reporter, report.generation, state.generation
                ),
            );
            tracing::warn!(
                version,
                reporter = %report.reporter,
                captured = report.generation,
                current = state.generation,
                "omtn: omta_ready suppressed — the health-check window moved while the \
                 report waited"
            );
            return Ok(ReadyOutcome::SuppressedFallbackServe);
        }
        if !report.is_on_active_ready_entry {
            diag_log(
                "ready_suppressed",
                &format!(
                    "reason=not_active_entry version={version} reporter={} gen={}",
                    report.reporter, report.generation
                ),
            );
            tracing::warn!(
                version,
                reporter = %report.reporter,
                "omtn: omta_ready suppressed — this WebView's page was not served from \
                 active/ in this health-check window (a bundled fallback or a page that \
                 never reports ready cannot vouch for the bundle)"
            );
            return Ok(ReadyOutcome::SuppressedFallbackServe);
        }
        let store = omta_updater::Store::new(&self.web_root);
        omta_updater::mark_healthy(&store, &mut state.persisted)
            .map_err(|error| error.to_string())
            .map(|rotated| {
                diag_log(
                    "ready_committed",
                    &format!("version={version} reporter={} gen={}", report.reporter, state.generation),
                );
                tracing::debug!(version, "omtn: omta marked healthy");
                ReadyOutcome::Committed(rotated.map(|key| BASE64.encode(key)))
            })
    }

    /// Test-only: force the updater state into HealthCheck so watchdog
    /// window semantics can be pinned without staging a signed bundle.
    /// Opens a NEW window every call (generation bump under the lock), so
    /// tests can also simulate the post-TOCTOU "window moved" state by
    /// calling it again with a different version.
    #[cfg(test)]
    pub fn enter_health_check_for_test(&self, version: &str) {
        let mut rs = self.state.lock().unwrap();
        rs.persisted.current_version = version.to_string();
        rs.persisted.state = omta_updater::StateMachine::HealthCheck;
        // Same window-open sequence as activate_now (mirror + ledger reset).
        self.open_new_window(&mut rs);
    }

    /// Roll the active omta back to the previous version iff the HealthCheck
    /// window the caller was armed for is STILL the current one (the
    /// newly-activated omta never reported ready). The native WebView
    /// health-check watchdog calls this on its native timeout so a
    /// parser/script hang during the `document.write` injection recovers
    /// in-place (rollback + reload) instead of leaving a permanent white
    /// screen until the next app restart.
    ///
    /// Returns `Ok(None)` when the window has MOVED since the caller was
    /// armed (a newer activation opened a newer window — gitea#15): the
    /// caller must fully stand down, including any missing-active recovery.
    /// `Ok(Some(rolled_back))` reports a decision made for the caller's OWN
    /// window.
    pub fn mark_failed_if_health_check(
        &self,
        bundled_version: &str,
        window_generation: u64,
    ) -> Result<Option<bool>, String> {
        let mut rs = self
            .state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())?;
        // Window identity FIRST: a superseded watchdog must stand down
        // regardless of what the state enum says. Checking the state first
        // would let a stale watchdog fall through as Ok(Some(false)) when a
        // newer window already settled (Active/RolledBack) — and desktop
        // hot-swap arms run with include_missing_active=true, so that false
        // would still reach the missing-active recovery and reload over the
        // newer activation (codex diff review, gitea#15).
        if rs.generation != window_generation {
            tracing::debug!(
                window_generation,
                current = rs.generation,
                "omtn: watchdog mark_failed no-op (superseded: a newer activation owns the window)"
            );
            return Ok(None);
        }
        if rs.persisted.state != omta_updater::StateMachine::HealthCheck {
            tracing::debug!("omtn: watchdog mark_failed no-op (not in HealthCheck)");
            return Ok(Some(false));
        }
        let store = omta_updater::Store::new(&self.web_root);
        omta_updater::mark_failed(&store, &mut rs.persisted, bundled_version)
            .map_err(|error| error.to_string())?;
        tracing::warn!(bundled_version, "omtn: watchdog rolled back failed omta");
        Ok(Some(true))
    }

    /// Activate a downloaded (pending) omta at RUNTIME — the hot-swap half of
    /// "switch to the new version without restarting omtn". This is the exact
    /// same `activate_pending` the startup path runs (idempotent, resumes from
    /// SWAPPING), so state-machine behavior (verify → quarantine on failure,
    /// HealthCheck entry, previous_version bookkeeping) is identical. The
    /// caller must arm the health-check watchdog and the WEBVIEW decides when
    /// to reload — this method never touches any window.
    ///
    /// Returns `Some(window)` when a NEW HealthCheck window was opened — the
    /// id captured INSIDE the activation critical section, so the watchdog
    /// armed with it can never be confused with a later window (gitea#15).
    /// `None` = nothing to activate.
    pub fn activate_now(&self, pinned_pubkey_b64: Option<&str>) -> Result<Option<u64>, String> {
        let mut rs = self
            .state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())?;
        let store = omta_updater::Store::new(&self.web_root);
        // The pin is CALLER-provided (the commands re-read the stored
        // config at invoke time): a runtime booted before the user saved
        // their channel must still activate with the saved pin — caching it
        // here at boot quarantined every first-configure→download→switch
        // sequence (2026-11-09 field report).
        let activation_pin = decode_activation_pin(pinned_pubkey_b64);
        let activation =
            omta_updater::activate_pending(&store, &mut rs.persisted, activation_pin.as_ref());
        // activate_pending can fail AFTER it already mutated memory into the
        // new window: it writes current_version + HealthCheck before its
        // final save_atomic, and a Swapping-retry failure may also have
        // re-entered HealthCheck. The in-memory window is real regardless of
        // the persistence outcome, so the window id must move on BOTH paths —
        // otherwise a stale watchdog (whose id now matches again) could roll
        // the just-activated version back (codex diff review, gitea#15).
        // Bumping on the quarantine failure path is harmless: the failed
        // bundle is already quarantined, so there is nothing a watchdog
        // could usefully do for that window anyway.
        let activated = match activation {
            Ok(activated) => activated,
            Err(error) => {
                self.open_new_window(&mut rs);
                return Err(error.to_string());
            }
        };
        if !activated {
            return Ok(None);
        }
        let gen = self.open_new_window(&mut rs);
        diag_log(
            "activated",
            &format!("gen={gen} version={}", rs.persisted.current_version),
        );
        Ok(Some(gen))
    }

    pub fn check_for_update(
        &self,
        config: &OmtaUpdateConfigView,
        egress: omta_updater::http::EgressProxy,
    ) -> Result<omta_updater::InstallOutcome, String> {
        self.check_for_version(config, egress, None)
    }

    pub fn check_for_version(
        &self,
        config: &OmtaUpdateConfigView,
        egress: omta_updater::http::EgressProxy,
        target: Option<&str>,
    ) -> Result<omta_updater::InstallOutcome, String> {
        let target = target.map(omt_common::metainfo::requested_version).transpose()?;
        let manifest_url = config
            .manifest_url
            .as_deref()
            .ok_or_else(|| "omta manifest URL is not configured".to_string())?;
        let tagged;
        let mut fallback_manifest_url: Option<&str> = None;
        let manifest_url = if let Some(version) = target.as_deref() {
            let (base, file) = manifest_url.rsplit_once('/').ok_or("invalid omta manifest URL")?;
            let channel = omt_common::metainfo::release_channel_for_version(base, version)?;
            if channel == base && file == "omta-update.json" {
                // Flat omtd mirror: omta-update.json tracks latest stable while
                // individual releases/pre-releases live at omta-v<version>.manifest.json.
                tagged = format!("{base}/omta-v{version}.manifest.json");
                fallback_manifest_url = Some(manifest_url);
            } else {
                tagged = format!("{channel}/{file}");
            }
            &tagged
        } else {
            manifest_url
        };
        let encoded_pin = config
            .pinned_pubkey_b64
            .as_deref()
            .ok_or_else(|| "omta public key is not pinned".to_string())?;
        let pinned_pubkey: [u8; 32] = BASE64
            .decode(encoded_pin)
            .map_err(|_| "invalid omta pinned public key".to_string())?
            .try_into()
            .map_err(|_| "invalid omta pinned public key length".to_string())?;
        let http = omta_updater::http::ReqwestHttpSource::with_egress(config.allow_http, egress)
            .map_err(|error| error.to_string())?;
        let store = omta_updater::Store::new(&self.web_root);
        let mut rs = self
            .state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())?;
        let attempt = omta_updater::install_update_target(
            &omta_updater::InstallInput {
                manifest_url,
                omtn_contract: Some(omt_common::version::OMTN_CONTRACT),
                pinned_pubkey: &pinned_pubkey,
                allow_http: config.allow_http,
            },
            &store,
            &mut rs.persisted,
            &http,
            target.as_deref(),
        );
        match attempt {
            Err(omta_updater::WebUpdaterError::Http(ref msg))
                if msg.contains("404 Not Found") && fallback_manifest_url.is_some() =>
            {
                omta_updater::install_update_target(
                    &omta_updater::InstallInput {
                        manifest_url: fallback_manifest_url.unwrap(),
                        omtn_contract: Some(omt_common::version::OMTN_CONTRACT),
                        pinned_pubkey: &pinned_pubkey,
                        allow_http: config.allow_http,
                    },
                    &store,
                    &mut rs.persisted,
                    &http,
                    target.as_deref(),
                )
                .map_err(|error| error.to_string())
            }
            other => other.map_err(|error| error.to_string()),
        }
    }

    /// Probe the signed channel without downloading or staging. Returns the
    /// same kind of outcome decision as [`check_for_update`] but leaves
    /// `pending/` and updater state untouched.
    pub fn probe_for_update(
        &self,
        config: &OmtaUpdateConfigView,
        egress: omta_updater::http::EgressProxy,
    ) -> Result<omta_updater::ProbeOutcome, String> {
        let manifest_url = config
            .manifest_url
            .as_deref()
            .ok_or_else(|| "omta manifest URL is not configured".to_string())?;
        let encoded_pin = config
            .pinned_pubkey_b64
            .as_deref()
            .ok_or_else(|| "omta public key is not pinned".to_string())?;
        let pinned_pubkey: [u8; 32] = BASE64
            .decode(encoded_pin)
            .map_err(|_| "invalid omta pinned public key".to_string())?
            .try_into()
            .map_err(|_| "invalid omta pinned public key length".to_string())?;
        let http = omta_updater::http::ReqwestHttpSource::with_egress(config.allow_http, egress)
            .map_err(|error| error.to_string())?;
        let rs = self
            .state
            .lock()
            .map_err(|_| "omta updater state lock poisoned".to_string())?;
        omta_updater::probe_update(
            &omta_updater::InstallInput {
                manifest_url,
                omtn_contract: Some(omt_common::version::OMTN_CONTRACT),
                pinned_pubkey: &pinned_pubkey,
                allow_http: config.allow_http,
            },
            &rs.persisted,
            &http,
        )
        .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OmtaUpdateConfigView {
    pub update_enabled: bool,
    pub manifest_url: Option<String>,
    /// True when the effective `manifest_url` came from the shell's
    /// zero-config default instead of being stored explicitly (both shells:
    /// the official GitHub release channel, gitea#14). omta uses this to
    /// present "empty = follow the shell default" honestly: a default URL
    /// must not be written back as if the user had typed it, and the
    /// settings-page migration must not re-root a default channel.
    pub manifest_url_derived: bool,
    pub allow_http: bool,
    /// Issue #182: the raw pin is deliberately NOT serialized back to the
    /// renderer — echoing it let injected page JS replay the current pin in
    /// `omta_update_set_config` to defeat "pin changed" detection. The field
    /// stays for internal use (equality checks, persistence write-back);
    /// renderers get `pubkey_fingerprint` for display and submit a new pin
    /// only when rotating (empty submit keeps the previous pin via the
    /// `incoming.or(previous).or(builtin)` fallback in validate_update_config).
    #[serde(skip_serializing)]
    pub pinned_pubkey_b64: Option<String>,
    pub pubkey_fingerprint: Option<String>,
}

pub fn read_active_entry(app_data_dir: &Path, entry: &str) -> Result<Option<String>, String> {
    if !ALLOWED_ENTRIES.contains(&entry) {
        return Err(format!("omta entry is not allowed: {entry}"));
    }
    tracing::debug!(entry, "omtn: read_active_entry");

    let active = app_data_dir.join("web/active");
    if !active.exists() {
        tracing::debug!(entry, "omtn: no active omta dir; using bundled fallback");
        return Ok(None);
    }
    let app_data = app_data_dir
        .canonicalize()
        .map_err(|error| format!("resolve app data directory failed: {error}"))?;
    let active = active
        .canonicalize()
        .map_err(|error| format!("resolve active omta directory failed: {error}"))?;
    if !active.starts_with(&app_data) {
        return Err("active omta directory escapes app data".to_string());
    }

    let entry_path = active.join(entry);
    if !entry_path.exists() {
        tracing::debug!(entry, "omtn: active entry missing; using bundled fallback");
        return Ok(None);
    }
    let entry_path = canonical_file_in(&active, &entry_path, "omta entry")?;
    let metadata = entry_path
        .metadata()
        .map_err(|error| format!("read omta entry metadata failed: {error}"))?;
    if metadata.len() > MAX_HTML_BYTES {
        return Err(format!("omta entry exceeds {MAX_HTML_BYTES} bytes"));
    }

    let checksums_path = active.join("FILES.sha256");
    let checksums_path = canonical_file_in(&active, &checksums_path, "omta checksum file")?;
    let checksum_metadata = checksums_path
        .metadata()
        .map_err(|error| format!("read omta checksum metadata failed: {error}"))?;
    if checksum_metadata.len() > MAX_CHECKSUM_FILE_BYTES {
        return Err("omta checksum file is too large".to_string());
    }
    let checksums = std::fs::read_to_string(&checksums_path)
        .map_err(|error| format!("read omta checksum file failed: {error}"))?;
    let expected = checksum_for_entry(&checksums, entry)?;
    let bytes = std::fs::read(&entry_path)
        .map_err(|error| format!("read active omta entry failed: {error}"))?;
    let actual = hex_lower(&Sha256::digest(&bytes));
    if actual != expected {
        return Err(format!("active omta checksum mismatch for {entry}"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("active omta entry is not UTF-8: {entry}"))
}

fn canonical_file_in(root: &Path, path: &Path, label: &str) -> Result<std::path::PathBuf, String> {
    let resolved = path
        .canonicalize()
        .map_err(|error| format!("resolve {label} failed: {error}"))?;
    if !resolved.starts_with(root) || !resolved.is_file() {
        return Err(format!("{label} escapes active omta directory"));
    }
    Ok(resolved)
}

fn checksum_for_entry(checksums: &str, entry: &str) -> Result<String, String> {
    let mut found = None;
    for line in checksums.lines() {
        let Some((hash, name)) = line.split_once("  ") else {
            return Err("invalid FILES.sha256 line".to_string());
        };
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid SHA-256 in FILES.sha256".to_string());
        }
        if name == entry {
            if found.is_some() {
                return Err(format!("duplicate checksum for {entry}"));
            }
            found = Some(hash.to_ascii_lowercase());
        }
    }
    found.ok_or_else(|| format!("FILES.sha256 does not contain {entry}"))
}

/// The identifier the release assemble stamps into the bundled omta page:
/// `window.__OMT_WEB_ASSETS_VERSION__ = '<WEB_ASSETS_VERSION>';` (release
/// repo Makefile, terminal.html only). The shell embeds those pages at build
/// time and serves them as the bundled fallback whenever read_active_entry
/// has nothing usable, so once an OTA moves the live version forward the
/// fallback page still carries the build-time stamp (gitea#19: a page
/// reporting that stale global fails the health check's version match and
/// the OTA is rolled back). The shell deliberately does NOT relabel this
/// global at serve time: its value is the page's own build version, and
/// rewriting it to the updater's current version would let a page that never
/// was the activated bundle vouch for that bundle's health check.
const ASSETS_VERSION_STAMP_IDENT: &str = "window.__OMT_WEB_ASSETS_VERSION__";

/// Valid omta version accepted by `omta_ready`, the embedded assets stamp
/// check, and the updater's persisted `current_version`. Follows the same
/// strict SemVer contract as `omt_common::metainfo::release_version` (both
/// stable `X.Y.Z` and pre-release tags such as `5.11.3-beta.1` / `5.11.3-beta1`).
pub fn valid_omta_version(version: &str) -> bool {
    let version = version.trim();
    !version.is_empty()
        && version.len() <= 64
        && omt_common::metainfo::release_version(version).is_some()
}

fn plausible_assets_version(version: &str) -> bool {
    valid_omta_version(version)
}

/// The literal-string assignment `ws = ws <quote> <version> <quote>` that
/// follows the stamp identifier → (index of the version literal, its length).
/// `None` when the identifier is not followed by a literal version
/// assignment — a plain read (`win.__OMT_WEB_ASSETS_VERSION__ || ""`), a
/// non-literal right-hand side, or a comment.
fn stamp_assignment_span(after: &str) -> Option<(usize, usize)> {
    let without_space = after.trim_start();
    let leading = after.len() - without_space.len();
    let after_eq = without_space.strip_prefix('=')?;
    let after_eq_ws = after_eq.trim_start();
    let before_quote = after_eq.len() - after_eq_ws.len();
    let quote = after_eq_ws.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value = &after_eq_ws[quote.len_utf8()..];
    let value_len = value.find(quote)?;
    if !plausible_assets_version(&value[..value_len]) {
        return None;
    }
    let value_start = leading + 1 + before_quote + quote.len_utf8();
    Some((value_start, value_len))
}

/// The build version the page's own stamp declares, if it carries one. This
/// is a recognition of a controlled assemble format (one assignment of a
/// digit-only version), not a JavaScript parser.
pub fn embedded_assets_stamp(html: &str) -> Option<&str> {
    let mut rest = html;
    while let Some(start) = rest.find(ASSETS_VERSION_STAMP_IDENT) {
        let after_ident = &rest[start + ASSETS_VERSION_STAMP_IDENT.len()..];
        if let Some((value_start, value_len)) = stamp_assignment_span(after_ident) {
            return Some(&after_ident[value_start..value_start + value_len]);
        }
        rest = after_ident;
    }
    None
}

/// The updater's live omta version, read straight from the persisted state
/// file. Deliberately lock-free: `omta_load_entry` must never wait on the
/// runtime state lock (a concurrent update download holds it across the
/// whole fetch, and the loader wraps the entry load in a 15s guard), while
/// `save_atomic` publishes state via temp+rename so a concurrent reader sees
/// the old or the new file, never a torn one. `None` = unknown (missing or
/// unreadable state, implausible version).
pub fn read_live_version(app_data_dir: &Path) -> Option<String> {
    let state_path = omta_updater::Store::new(app_data_dir.join("web")).state_path();
    let version = omta_updater::State::load(&state_path).ok()?.current_version;
    plausible_assets_version(&version).then(|| version.trim().to_string())
}

/// gitea#19 evidence hook, run by both shells' `omta_load_entry` after the
/// serve decision: log which page actually went out and whether its build
/// stamp disagrees with the updater's live version. The recorded incident
/// (an AVD whose live page reported 3.72.18 while the updater had activated
/// 3.72.20) could not be attributed afterwards; the two candidate mechanisms
/// — the OTA page never loaded (fallback served) versus an activated bundle
/// still carrying a stale stamp — leave different traces here. Pure logging:
/// the serve decision and the page bytes are untouched.
pub fn audit_served_entry(entry: &str, source: &str, html: &str, app_data_dir: &Path) {
    let live = read_live_version(app_data_dir);
    let stamp = embedded_assets_stamp(html);
    match (&stamp, &live) {
        (Some(stamp), Some(live)) if stamp != live => tracing::warn!(
            entry,
            source,
            page_stamp = %stamp,
            live_version = %live,
            "omtn: served omta page stamp disagrees with the updater's live version \
             (gitea#19) — stale bundle or wrong page served"
        ),
        (None, _) if entry == "terminal.html" => tracing::warn!(
            entry,
            source,
            live_version = live.as_deref().unwrap_or("unknown"),
            "omtn: served terminal page carries no assets version stamp (gitea#19)"
        ),
        _ => tracing::debug!(entry, source, "omtn: omta entry served"),
    }
}

/// Test seam: called by each watchdog thread right before it takes the state
/// lock (gitea#15 TOCTOU point). Tests inject a gate so the mark_failed runs
/// only after the main thread has opened a newer window — turning the
/// check→act ordering from a wall-clock bet into a causal guarantee
/// (gitea#10). Compiled out of production builds; the hook is run with the
/// state mutex released, so a gate that blocks never wedges the setter.
#[cfg(test)]
static WATCHDOG_PRE_CHECK_HOOK: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
    std::sync::Mutex::new(None);

// --- gitea #10 crash/reload forensics sink ---------------------------------
// The 2026-10-27 "page reloads out of nowhere" hunt showed the watchdog's
// lifecycle only existed in tracing logs that cannot be read off a real
// device. These best-effort appends to a fixed diagnostics file (the same
// reload-diag.log the terminate witness uses; path installed by the shell
// crate's user at setup) make every armed/exit/fire decision inspectable
// via devicectl or the remote-debug `reload_diag_read` command.
static DIAG_LOG_PATH: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Install the diagnostics sink (best-effort; None disables file output —
/// host/test builds keep working, events then go nowhere).
#[allow(dead_code)]
pub fn set_diag_log_path(path: Option<std::path::PathBuf>) {
    *DIAG_LOG_PATH.lock().unwrap() = path;
}

/// The installed sink's parent directory (empty when unset) — the read-only
/// `reload_diag_read` command joins "reload-diag.log" onto this so the
/// renderer never passes a path.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn diag_log_path() -> std::path::PathBuf {
    DIAG_LOG_PATH
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_default()
}

/// Append one `<unix-secs> wd <event> <fields...>` line. Never panics, never
/// blocks meaningfully: a full/unwritable path just drops the line.
pub fn diag_log(event: &str, fields: &str) {
    use std::io::Write as _;
    let Ok(path) = DIAG_LOG_PATH.lock() else { return };
    let Some(path) = path.as_ref() else { return };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("{secs} wd {event} {fields}\n");
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = f.write_all(line.as_bytes());
}

/// Install/clear the pre-check gate. Only tests call this.
#[cfg(test)]
pub fn set_watchdog_pre_check_hook(hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
    *WATCHDOG_PRE_CHECK_HOOK.lock().unwrap() = hook;
}

/// Arm the shared native health-check watchdog: after `deadline_secs` without
/// `omta_ready` committing the health check, roll the active omta back
/// (quarantining the failed version) and call `on_rollback` (each platform
/// reloads the relevant WebView).
///
/// `window_generation` is the HealthCheck window the caller wants guarded —
/// hot-swap arms take it from `activate_now`'s return (captured inside the
/// activation critical section), startup arms take `current_generation()`.
/// The timer self-neutralizes when the state leaves HealthCheck before the
/// deadline (`Ok(Some(false))`) AND when a newer activation opened a newer
/// window (`Ok(None)` — the watchdog stands down COMPLETELY, including any
/// missing-active recovery, gitea#15).
///
/// Returns the thread handle so tests can join it — assertions about a
/// watchdog NOT having fired are only a final fact once the thread has exited
/// through any of its return paths (gitea#10).
///
/// `include_missing_active`: android also treats a missing `active/` as a
/// failure to recover from (its seed path may legitimately re-create it);
/// desktop hot-swap passes true as well, desktop STARTUP passes false —
/// never-OTA desktop users have no `active/` by design (embedded fallback)
/// and must not be reloaded out of nowhere.
pub fn spawn_omta_health_watchdog<F>(
    runtime: &OmtaRuntime,
    bundled_version: &str,
    window_generation: u64,
    deadline_secs: u64,
    include_missing_active: bool,
    on_rollback: F,
) -> std::thread::JoinHandle<()>
where
    F: FnOnce() + Send + 'static,
{
    let runtime = runtime.clone();
    let version = bundled_version.to_string();
    let active_dir = runtime.web_root.join("active");
    // gitea #10: armed is logged with the decision inputs so a later fire can
    // be attributed to the right arm source (health_check vs missing_active —
    // they can both be true; do NOT collapse them into one enum).
    let armed_health_check = runtime.is_health_check().unwrap_or(false);
    let armed_active_exists = active_dir.exists();
    diag_log(
        "armed",
        &format!(
            "gen={window_generation} deadline={deadline_secs} health_check={armed_health_check} \
             active_exists={armed_active_exists} include_missing_active={include_missing_active} \
             version={version}"
        ),
    );
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(deadline_secs));
        #[cfg(test)]
        {
            let pre_check = WATCHDOG_PRE_CHECK_HOOK.lock().unwrap().clone();
            if let Some(pre_check) = pre_check {
                pre_check();
            }
        }
        let rolled_back = match runtime.mark_failed_if_health_check(&version, window_generation) {
            // A newer activation owns the window: stand down entirely.
            // Falling through to the missing-active check here would let
            // a stale watchdog reload/recover over the NEWER activation
            // (gitea#15).
            Ok(None) => {
                diag_log("stand_down", "reason=generation_superseded");
                tracing::debug!(
                    window_generation,
                    "omtn: health-check watchdog superseded; newer window owns the health check"
                );
                return;
            }
            Ok(Some(rolled_back)) => rolled_back,
            Err(error) => {
                diag_log("error", &format!("mark_failed={error}"));
                tracing::error!("omtn: health-check watchdog mark_failed failed: {error}");
                return;
            }
        };
        // Recover when a rollback happened OR (android semantics) active/ is
        // still missing. If omta_ready beat the timer (no rollback, active/
        // present / not required), there is nothing to do.
        let missing_active_failure = include_missing_active && !active_dir.exists();
        if !rolled_back && !missing_active_failure {
            diag_log("stand_down", "reason=no_action_needed");
            return;
        }
        diag_log(
            "fired",
            &format!(
                "rolled_back={rolled_back} missing_active={missing_active_failure} \
                 active_exists={} include_missing_active={include_missing_active}",
                active_dir.exists()
            ),
        );
        tracing::warn!("omtn: health-check watchdog timed out; rolled back and reloading");
        on_rollback();
    })
}

/// Built-in official HTTPS mirrors for omta manifests. Every mirror serves
/// identical Ed25519-signed release artifacts verified against the same
/// pinned release key, so probing or switching among them without changing
/// `pinned_pubkey_b64` or enabling `allow_http` never re-roots trust.
pub const OFFICIAL_OMTA_MANIFEST_URLS: &[&str] = &[
    "https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json",
    "https://gitee.com/oh-my-term/release-omta/releases/download/latest/omta-update.json",
    "https://gh-proxy.com/https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json",
];

pub fn is_official_omta_manifest_url(url: Option<&str>) -> bool {
    match url {
        Some(u) => OFFICIAL_OMTA_MANIFEST_URLS.contains(&u.trim()),
        None => false,
    }
}

/// Issue #189 (N2): whether saving `validated` over `current` must pass the
/// native confirmation gate. The update channel is a trust anchor — a changed
/// pin re-roots the signer, a changed manifest URL re-roots the source, and
/// enabling allow_http downgrades it to plaintext; none of these may move
/// silently from renderer JS. Disabling allow_http only strictens the channel
/// and applies directly. Switching/probing strictly between the built-in
/// official HTTPS mirrors while keeping the exact same `pinned_pubkey_b64`
/// and `allow_http == false` preserves the identical trust root and applies
/// without a native prompt so Auto mirror detection works smoothly.
// omtn-android's callers live behind cfg(android/ios); on its host builds
// (where the workspace clippy gate runs) the function is unreferenced.
#[allow(dead_code)]
pub fn update_channel_confirm_required(
    current: &OmtaUpdateConfigView,
    validated: &OmtaUpdateConfigView,
) -> bool {
    if validated.pinned_pubkey_b64 != current.pinned_pubkey_b64 {
        return true;
    }
    if validated.allow_http && !current.allow_http {
        return true;
    }
    if validated.manifest_url != current.manifest_url {
        let both_official = !validated.allow_http
            && is_official_omta_manifest_url(current.manifest_url.as_deref())
            && is_official_omta_manifest_url(validated.manifest_url.as_deref());
        if !both_official {
            return true;
        }
    }
    false
}

pub fn validate_update_config(
    mut config: OmtaUpdateConfig,
    previous_pin: Option<&str>,
    builtin_pin: Option<&str>,
) -> Result<OmtaUpdateConfigView, String> {
    config.manifest_url = trimmed_option(config.manifest_url);
    config.pinned_pubkey_b64 = trimmed_option(config.pinned_pubkey_b64)
        .or_else(|| previous_pin.and_then(nonempty).map(str::to_string))
        .or_else(|| builtin_pin.and_then(nonempty).map(str::to_string));

    if let Some(manifest_url) = config.manifest_url.as_deref() {
        let parsed = url::Url::parse(manifest_url)
            .map_err(|error| format!("invalid omta manifest URL: {error}"))?;
        if parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.fragment().is_some()
        {
            return Err(
                "omta manifest URL must be an absolute HTTP(S) URL without credentials or fragment"
                    .to_string(),
            );
        }
        match parsed.scheme() {
            "https" => {}
            "http" if config.allow_http => {}
            "http" => {
                return Err("plain HTTP omta updates require allow_http to be enabled".to_string());
            }
            _ => return Err("omta manifest URL must use http:// or https://".to_string()),
        }
    }

    let pubkey_fingerprint = config
        .pinned_pubkey_b64
        .as_deref()
        .map(validate_pubkey)
        .transpose()?;
    // A channel may be saved partially (or cleared) without a URL/key; the
    // probe/check entrypoints enforce that a fully-configured channel exists
    // before touching the network. There is no longer an "enabled" gesture:
    // a configured channel implies updates are allowed.

    Ok(OmtaUpdateConfigView {
        update_enabled: config.update_enabled,
        manifest_url: config.manifest_url,
        // validate cannot know whether the URL came from storage or was
        // derived — shells that derive a default channel overwrite this
        // after the call.
        manifest_url_derived: false,
        allow_http: config.allow_http,
        pinned_pubkey_b64: config.pinned_pubkey_b64,
        pubkey_fingerprint,
    })
}

fn trimmed_option(value: Option<String>) -> Option<String> {
    value.and_then(|value| nonempty(&value).map(str::to_string))
}

fn nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn validate_pubkey(encoded: &str) -> Result<String, String> {
    let bytes = BASE64
        .decode(encoded)
        .map_err(|_| "omta pinned public key must be standard base64".to_string())?;
    if bytes.len() != 32 || BASE64.encode(&bytes) != encoded {
        return Err(
            "omta pinned public key must be canonical standard base64 encoding of 32 bytes"
                .to_string(),
        );
    }
    Ok(hex_lower(&Sha256::digest(bytes)))
}

/// Issue #2: narrow the entry page's CSP `connect-src` to the
/// runtime-configured API origin before the shell serves it.
///
/// The assembled pages ship a static policy whose `connect-src` keeps the
/// `https:` / `wss:` scheme wildcards — the server address is
/// user-configured, so a signed static bundle cannot know it. That makes
/// `connect-src` the one open exfiltration channel for an in-page XSS (every
/// other subresource directive already denies external origins, and the
/// shell's navigation guard blocks cross-origin navigations). The shell,
/// unlike the page, knows the configured API root at load time and every
/// entry serve passes through `omta_load_entry`, so the wildcard is
/// load-time narrowed here: scheme wildcards are dropped from the
/// `omt-csp-v1` meta's `connect-src` and the configured origin (plus its
/// WebSocket twin — an `https://` host-source does NOT match `wss://` URLs
/// under CSP3 scheme matching, so both spellings must be pinned) is added.
///
/// Failure semantics are deliberately fail-open to today's policy: a missing
/// / unparseable / non-HTTP(S) `api_base_url`, a page without the
/// `omt-csp-v1` meta, an origin that does not serialize to CSP host-source
/// grammar, or a policy shape this rewrite does not recognize all leave the
/// HTML byte-identical — this is a hardening layer, and the worst case is
/// the status-quo CSP, never a broken page. Idempotent by construction: a
/// second pass finds no scheme wildcards and both origins already present.
pub fn pin_entry_csp_connect_src(html: &str, api_base_url: Option<&str>) -> String {
    const META_PREFIX: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"omt-csp-v1;";
    const DIRECTIVE: &str = "connect-src ";
    // Bare scheme wildcards are the exfiltration surface; exact sources such
    // as `http://ipc.localhost` (kept) are not wildcards.
    const SCHEME_WILDCARDS: &[&str] = &["https:", "wss:", "http:"];

    let Some(origin) = api_origin(api_base_url) else {
        return html.to_string();
    };
    let ws_origin = websocket_twin_origin(&origin);
    // Scope every search to the one real CSP meta's content attribute: from
    // the meta prefix to its closing quote. A marker in a comment or script
    // never matches the prefix, and a directive whose terminator would fall
    // outside the attribute is not one we produced — leave it.
    let Some(meta_at) = html.find(META_PREFIX) else {
        return html.to_string();
    };
    let content_at = meta_at + META_PREFIX.len();
    let Some(rel_attr_end) = html[content_at..].find('"') else {
        return html.to_string();
    };
    let attr_end = content_at + rel_attr_end;
    let content = &html[content_at..attr_end];
    let Some(directive_at) = content.find(DIRECTIVE) else {
        return html.to_string();
    };
    let value_at = content_at + directive_at + DIRECTIVE.len();
    let Some(rel_term) = html[value_at..attr_end].find(';') else {
        return html.to_string();
    };
    let term_at = value_at + rel_term;
    let tokens: Vec<&str> = html[value_at..term_at].split_whitespace().collect();
    let mut pinned: Vec<&str> = tokens
        .iter()
        .copied()
        .filter(|token| !SCHEME_WILDCARDS.contains(token))
        .collect();
    for extra in [&origin, ws_origin.as_deref().unwrap_or("")] {
        if !extra.is_empty() && !pinned.contains(&extra) {
            pinned.push(extra);
        }
    }
    if pinned == tokens {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + origin.len() * 2);
    out.push_str(&html[..value_at]);
    out.push_str(&pinned.join(" "));
    out.push_str(&html[term_at..]);
    out
}

/// The onboarding entry is exempt from connect-src pinning: its whole job is
/// to reach a server the user is ABOUT to configure (page-side reachability
/// probe before the native validate/persist), and it carries no
/// authenticated session or sensitive data worth exfiltrating. Every other
/// entry talks to the already-configured origin only.
pub fn entry_needs_csp_pin(entry: &str) -> bool {
    entry != "onboarding.html"
}

/// Serialize the origin (scheme://host[:port]) of an absolute http(s) URL,
/// rejecting anything that does not serialize to CSP host-source grammar
/// (a `;`/quote/space in the serialized host would splice the meta
/// attribute or the policy — fail open instead of pinning it).
fn api_origin(api_base_url: Option<&str>) -> Option<String> {
    fn is_csp_origin(origin: &str) -> bool {
        let Some(rest) = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
        else {
            return false;
        };
        !rest.is_empty()
            && !rest.starts_with(':')
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    }
    let raw = api_base_url?.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    is_csp_origin(&origin).then_some(origin)
}

/// `https://h` → `wss://h`, `http://h` → `ws://h`. CSP scheme matching does
/// not upgrade an https host-source to wss URLs, so the WebSocket twin must
/// be pinned explicitly (desktop/iOS pages open the terminal WebSocket
/// directly from the page; only Android routes it through the Rust proxy).
fn websocket_twin_origin(origin: &str) -> Option<String> {
    let swapped = match origin.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}"),
        None => match origin.strip_prefix("http://") {
            Some(rest) => format!("ws://{rest}"),
            None => return None,
        },
    };
    Some(swapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use tempfile::TempDir;

    /// Issue #182: the renderer-facing config JSON must not carry the raw
    /// pinned pubkey — echoing it let injected page JS replay the pin in
    /// omta_update_set_config to defeat "pin changed" detection. Only the
    /// fingerprint travels to the page.
    #[test]
    fn config_view_json_never_contains_the_raw_pin() {
        let view = OmtaUpdateConfigView {
            update_enabled: true,
            manifest_url: Some("https://updates.example/omta-update.json".into()),
            manifest_url_derived: false,
            allow_http: false,
            pinned_pubkey_b64: Some("SUPERSECRETPINVALUE-b64".into()),
            pubkey_fingerprint: Some("a".repeat(64)),
        };
        let json = serde_json::to_string(&view).unwrap();
        assert!(
            !json.contains("SUPERSECRETPINVALUE"),
            "raw pin leaked into renderer JSON: {json}"
        );
        assert!(json.contains("a".repeat(64).as_str()));
        assert!(json.contains("manifest_url"));
    }

    /// Issue #189 (N2): the update-channel gate must fire not only on pin
    /// changes but on a moved manifest URL or an allow_http enablement —
    /// both re-root the channel while leaving the pin byte-identical.
    #[test]
    fn update_channel_confirm_required_covers_url_and_allow_http() {
        let mk = |url: Option<&str>, allow_http: bool, pin: Option<&str>| OmtaUpdateConfigView {
            update_enabled: true,
            manifest_url: url.map(str::to_string),
            manifest_url_derived: false,
            allow_http,
            pinned_pubkey_b64: pin.map(str::to_string),
            pubkey_fingerprint: None,
        };
        let cur = mk(Some("https://a.test/m.json"), false, Some("pin"));
        // Identical channel: no gate (config-save path must not regress).
        assert!(!update_channel_confirm_required(
            &cur,
            &mk(Some("https://a.test/m.json"), false, Some("pin"))
        ));
        // URL moved with identical pin: gate.
        assert!(update_channel_confirm_required(
            &cur,
            &mk(Some("https://evil.test/m.json"), false, Some("pin"))
        ));
        // URL cleared with identical pin: still a channel move: gate.
        assert!(update_channel_confirm_required(
            &cur,
            &mk(None, false, Some("pin"))
        ));
        // allow_http enabled, everything else identical: gate.
        assert!(update_channel_confirm_required(
            &cur,
            &mk(Some("https://a.test/m.json"), true, Some("pin"))
        ));
        // allow_http disabled is a strictening: applies directly.
        assert!(!update_channel_confirm_required(
            &mk(Some("https://a.test/m.json"), true, Some("pin")),
            &mk(Some("https://a.test/m.json"), false, Some("pin"))
        ));
        // Pin rotation alone still gates (pre-#189 behavior preserved).
        assert!(update_channel_confirm_required(
            &cur,
            &mk(Some("https://a.test/m.json"), false, Some("pin2"))
        ));
        // First-time pin (None -> Some) still gates (#182 preserved).
        assert!(update_channel_confirm_required(
            &mk(Some("https://a.test/m.json"), false, None),
            &mk(Some("https://a.test/m.json"), false, Some("pin"))
        ));
        // Switching between built-in official HTTPS mirrors with the exact
        // same pin does not re-root trust (supports silent Auto mirror probing).
        let gh = mk(Some(OFFICIAL_OMTA_MANIFEST_URLS[0]), false, Some("pin"));
        let gitee = mk(Some(OFFICIAL_OMTA_MANIFEST_URLS[1]), false, Some("pin"));
        let ghproxy = mk(Some(OFFICIAL_OMTA_MANIFEST_URLS[2]), false, Some("pin"));
        assert!(!update_channel_confirm_required(&gh, &gitee));
        assert!(!update_channel_confirm_required(&gh, &ghproxy));
        // Moving from an official mirror to an arbitrary host still gates.
        assert!(update_channel_confirm_required(
            &gh,
            &mk(Some("https://evil.test/m.json"), false, Some("pin"))
        ));
        // Switching official mirrors while rotating the pin still gates.
        assert!(update_channel_confirm_required(
            &gh,
            &mk(Some(OFFICIAL_OMTA_MANIFEST_URLS[1]), false, Some("pin2"))
        ));
    }

    fn write_active(root: &Path, entry: &str, html: &str) {
        let active = root.join("web/active");
        fs::create_dir_all(&active).unwrap();
        fs::write(active.join(entry), html).unwrap();
        let hash = omt_common::crypto::hex_lower(&Sha256::digest(html.as_bytes()));
        fs::write(active.join("FILES.sha256"), format!("{hash}  {entry}\n")).unwrap();
    }

    /// The production `omta_load_entry` sequence in one step: stamp a load
    /// for `reporter`, then publish what the read produced.
    fn serve_entry(
        runtime: &OmtaRuntime,
        generation: u64,
        reporter: &str,
        entry: &str,
        source: ServedEntrySource,
    ) {
        let load = runtime.begin_omta_load(reporter);
        runtime.record_served_entry(load, generation, reporter, entry, source);
    }

    /// The report a shell builds for `reporter` at receive time.
    fn ready_report(runtime: &OmtaRuntime, reporter: &str) -> ReadyReport {
        runtime.capture_ready_report(reporter)
    }

    /// How many per-WebView page records the ledger currently holds across
    /// all windows (test introspection into the private ledger).
    fn ledger_page_records(runtime: &OmtaRuntime) -> usize {
        runtime
            .served
            .lock()
            .unwrap()
            .page_serves
            .values()
            .map(std::collections::HashMap::len)
            .sum()
    }

    #[test]
    fn debug_load_logging_enabled_follows_flag_file() {
        // Default off (no flag file); on only when the flag file is present.
        let temp = TempDir::new().unwrap();
        assert!(!debug_load_logging_enabled(temp.path()));
        fs::write(temp.path().join(DEBUG_LOAD_LOG_FLAG), "").unwrap();
        assert!(debug_load_logging_enabled(temp.path()));
    }

    #[test]
    fn activate_now_without_pending_is_a_no_op() {
        let temp = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(temp.path(), "3.50.15", None, None).unwrap();
        // No pending download → nothing to activate, no error.
        assert!(runtime.activate_now(None).unwrap().is_none());
    }

    #[test]
    fn initialize_reconciles_missing_desktop_active_to_bundled_version() {
        let temp = TempDir::new().unwrap();
        let store = omta_updater::Store::new(temp.path().join("web"));
        store.ensure_layout().unwrap();
        let mut state = omta_updater::State::new("3.54.11", 100);
        state.highest_seen_version = "3.54.11".into();
        state.save_atomic(&store.state_path()).unwrap();

        let runtime = OmtaRuntime::initialize(temp.path(), "3.54.3", None, None).unwrap();
        let state = runtime.snapshot().unwrap();
        assert_eq!(state.current_version, "3.54.3");
        assert_eq!(state.current_built_at, 0);
        assert_eq!(state.highest_seen_version, "3.54.11");
        assert_eq!(state.state, omta_updater::StateMachine::Active);
    }

    #[test]
    fn watchdog_generation_and_missing_active_semantics() {
        // One sequential test: scenarios share the pre-check hook (a
        // process-global test seam), so parallel tests arming their own
        // watchdogs would park each other nondeterministically.
        // Scenarios in order:
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let temp = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(temp.path(), "3.50.15", None, None).unwrap();

        // 1. Window guard + the gitea#15 TOCTOU, pinned causally: the state
        //    IS in HealthCheck, so a stale watchdog whose window re-check
        //    were deleted would roll back (mark_failed succeeds without any
        //    dirs) and fire its callback.
        //
        //    The gate parks the stale watchdog thread right before it takes
        //    the state lock — the exact race point of gitea#15 (its lock-free
        //    era checked the generation there and never re-checked under the
        //    lock). The main thread then opens a NEWER window (different
        //    version), so when the stale watchdog finally runs mark_failed
        //    the window id under the lock has moved and it must stand down
        //    COMPLETELY — no rollback, no missing-active recovery, no
        //    callback.
        runtime.enter_health_check_for_test("3.50.15");
        let gate = Arc::new(std::sync::Mutex::new(false));
        let gate_cv = Arc::new(std::sync::Condvar::new());
        let hook_gate = gate.clone();
        let hook_cv = gate_cv.clone();
        set_watchdog_pre_check_hook(Some(Arc::new(move || {
            let mut open = hook_gate.lock().unwrap();
            while !*open {
                open = hook_cv.wait(open).unwrap();
            }
        })));
        let first_fired = Arc::new(AtomicBool::new(false));
        let marker = first_fired.clone();
        let stale_window = runtime.current_generation().unwrap();
        // include_missing_active=true on purpose (desktop hot-swap arms this
        // way): if the window re-check ever regresses to a plain false —
        // e.g. state checked before the window id, or the check dropped —
        // the stale watchdog must NOT be able to reach the missing-active
        // recovery and fire over the newer window. temp has no web/active,
        // so any fall-through fires the callback and fails the asserts.
        let superseded =
            spawn_omta_health_watchdog(&runtime, "3.50.15", stale_window, 1, true, move || {
                marker.store(true, Ordering::SeqCst);
            });
        // The stale watchdog is parked in the hook — open a newer window
        // underneath it, then release it into mark_failed.
        runtime.enter_health_check_for_test("3.51.0");
        *gate.lock().unwrap() = true;
        gate_cv.notify_all();
        set_watchdog_pre_check_hook(None);
        // Join covers every exit path, so the assertions below are final
        // facts: the watchdog has already run its window re-check.
        superseded
            .join()
            .expect("superseded watchdog thread panicked");
        assert!(
            !first_fired.load(Ordering::SeqCst),
            "superseded watchdog fired"
        );
        // The newer window was NOT rolled back by the stale timer.
        assert!(
            runtime.is_health_check().unwrap(),
            "stale watchdog rolled the newer window back"
        );
        assert_eq!(
            runtime.snapshot().unwrap().current_version,
            "3.51.0",
            "stale watchdog clobbered the newer window"
        );

        // 2. Positive control (codex plan review, gitea#15): a watchdog armed
        //    for the CURRENT window whose bundled version differs from the
        //    activated one must STILL roll back on timeout — the window
        //    re-check guards identity, not version equality. This is the
        //    normal OTA case (current_version = manifest.version, while the
        //    shell passes its own WEB_ASSETS as bundled fallback).
        runtime.enter_health_check_for_test("9.9.9");
        let current_window = runtime.current_generation().unwrap();
        let rolled_fired = Arc::new(AtomicBool::new(false));
        let marker = rolled_fired.clone();
        let legitimate =
            spawn_omta_health_watchdog(&runtime, "3.50.15", current_window, 0, false, move || {
                marker.store(true, Ordering::SeqCst);
            });
        legitimate
            .join()
            .expect("legitimate watchdog thread panicked");
        assert!(
            rolled_fired.load(Ordering::SeqCst),
            "window re-check disabled a legitimate rollback"
        );
        assert_eq!(
            runtime.snapshot().unwrap().state,
            omta_updater::StateMachine::RolledBack,
            "legitimate watchdog did not roll back"
        );

        // 3. Not in HealthCheck and include_missing_active=false (desktop
        //    startup semantics): nothing to recover → callback never runs.
        //    Join before asserting: "never fired" must be a final fact, not
        //    a 400ms observation (gitea#10 follow-up). State here is
        //    RolledBack from the positive control above.
        let settled_fired = Arc::new(AtomicBool::new(false));
        let marker = settled_fired.clone();
        let settled_window = runtime.current_generation().unwrap();
        let settled =
            spawn_omta_health_watchdog(&runtime, "3.50.15", settled_window, 0, false, move || {
                marker.store(true, Ordering::SeqCst);
            });
        settled.join().expect("settled watchdog thread panicked");
        assert!(
            !settled_fired.load(Ordering::SeqCst),
            "desktop watchdog fired with nothing to do"
        );

        // 4. include_missing_active=true (android semantics): active/ missing
        //    counts as a failure → callback runs even without a rollback.
        //    Poll instead of a fixed sleep: under load the 0s watchdog's
        //    wake + mark_failed file probe can legitimately overshoot.
        let missing_fired = Arc::new(AtomicBool::new(false));
        let marker = missing_fired.clone();
        let missing_window = runtime.current_generation().unwrap();
        let missing =
            spawn_omta_health_watchdog(&runtime, "3.50.15", missing_window, 0, true, move || {
                marker.store(true, Ordering::SeqCst);
            });
        let poll_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !missing_fired.load(Ordering::SeqCst) && std::time::Instant::now() < poll_deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            missing_fired.load(Ordering::SeqCst),
            "android watchdog should reload on missing active/"
        );
        let _ = missing.join();
    }

    #[test]
    fn omta_update_status_maps_state_machine() {
        use omta_updater::StateMachine;
        // Active → "active".
        let active = omta_updater::State::new("3.43.14", 100);
        let s = omta_update_status_from_state(&active);
        assert_eq!(s.state, "active");
        assert_eq!(s.current_version, "3.43.14");
        assert!(s.latest_version.is_none());

        // HealthCheck → "activating" (the variant the startup status layer keys
        // off to show "校验新版本…"). latest echoes the activating version.
        let mut hc = omta_updater::State::new("3.43.14", 100);
        hc.state = StateMachine::HealthCheck;
        let s = omta_update_status_from_state(&hc);
        assert_eq!(s.state, "activating");
        assert_eq!(s.latest_version.as_deref(), Some("3.43.14"));

        // UpdateReady → "update_ready" with pending version.
        let mut ur = omta_updater::State::new("3.43.14", 100);
        ur.state = StateMachine::UpdateReady;
        ur.pending_version = Some("3.43.15".into());
        let s = omta_update_status_from_state(&ur);
        assert_eq!(s.state, "update_ready");
        assert_eq!(s.latest_version.as_deref(), Some("3.43.15"));

        // RolledBack → "quarantined" with the failed version.
        let mut rb = omta_updater::State::new("3.43.14", 100);
        rb.state = StateMachine::RolledBack;
        rb.failed_version = Some("3.43.15".into());
        let s = omta_update_status_from_state(&rb);
        assert_eq!(s.state, "quarantined");
        assert_eq!(s.latest_version.as_deref(), Some("3.43.15"));
    }

    #[test]
    fn served_source_for_distinguishes_active_ota_and_bundled_fallback() {
        let temp = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(temp.path(), "5.13.0-beta.4", None, None).unwrap();
        assert_eq!(runtime.served_source_for("main"), None);

        let gen = runtime.current_generation_unlocked();
        let load1 = runtime.begin_omta_load("main");
        runtime.record_served_entry(
            load1,
            gen,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );
        assert_eq!(
            runtime.served_source_for("main"),
            Some(ServedEntrySource::BundledFallback)
        );

        let load2 = runtime.begin_omta_load("main");
        runtime.record_served_entry(
            load2,
            gen,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert_eq!(
            runtime.served_source_for("main"),
            Some(ServedEntrySource::Active)
        );
    }

    #[test]
    fn mark_failed_if_health_check_is_noop_when_active() {
        // A fresh runtime starts in Active (no pending update). The watchdog
        // rollback must be a no-op in this state so a native timeout during a
        // normal cold start never rolls a known-good omta back.
        let temp = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(temp.path(), "3.43.14", None, None).unwrap();
        assert_eq!(
            runtime.snapshot().unwrap().state,
            omta_updater::StateMachine::Active
        );
        assert_eq!(
            runtime.mark_failed_if_health_check("3.43.14", 0).unwrap(),
            Some(false)
        );
        assert_eq!(
            runtime.snapshot().unwrap().state,
            omta_updater::StateMachine::Active
        );
    }

    #[test]
    fn active_entry_requires_fixed_allowlist_and_matching_digest() {
        let td = TempDir::new().unwrap();
        write_active(td.path(), "terminal.html", "<p>updated</p>");
        assert_eq!(
            read_active_entry(td.path(), "terminal.html")
                .unwrap()
                .as_deref(),
            Some("<p>updated</p>")
        );
        assert!(read_active_entry(td.path(), "../terminal.html").is_err());
        assert!(read_active_entry(td.path(), "assets/app.js").is_err());

        fs::write(td.path().join("web/active/terminal.html"), "tampered").unwrap();
        assert!(read_active_entry(td.path(), "terminal.html").is_err());
    }

    #[test]
    fn release_html_allowlist_is_complete_and_fixed() {
        let td = TempDir::new().unwrap();
        for entry in [
            "admin.html",
            "index.html",
            "oauth-callback.html",
            "onboarding.html",
            "terminal.html",
            "trusted-devices.html",
        ] {
            assert_eq!(read_active_entry(td.path(), entry).unwrap(), None);
        }
        assert!(read_active_entry(td.path(), "ui/terminal.html").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn active_entry_rejects_symlink_outside_active_directory() {
        use std::os::unix::fs::symlink;

        let td = TempDir::new().unwrap();
        let active = td.path().join("web/active");
        fs::create_dir_all(&active).unwrap();
        let outside = td.path().join("outside.html");
        fs::write(&outside, "secret").unwrap();
        symlink(&outside, active.join("terminal.html")).unwrap();
        let hash = omt_common::crypto::hex_lower(&Sha256::digest(b"secret"));
        fs::write(
            active.join("FILES.sha256"),
            format!("{hash}  terminal.html\n"),
        )
        .unwrap();
        assert!(read_active_entry(td.path(), "terminal.html").is_err());
    }

    // ---- gitea#19: which page went out, and does its build stamp agree with
    // the updater's live version? Recognition only — the shell never relabels
    // the page's own stamp (a restamped fallback could vouch for an OTA that
    // never actually loaded).

    #[test]
    fn stamp_recognizes_the_unminified_assemble_stamp() {
        // The release Makefile emits exactly this shape.
        let html = "<script>\nwindow.__OMT_WEB_ASSETS_VERSION__ = '3.72.18';\n</script>";
        assert_eq!(embedded_assets_stamp(html), Some("3.72.18"));
    }

    #[test]
    fn stamp_recognizes_the_minified_stamp() {
        // scripts/minify-assembled-html.js emits exactly this shape.
        let html = "<script>window.__OMT_WEB_ASSETS_VERSION__=\"3.86.30\";</script>";
        assert_eq!(embedded_assets_stamp(html), Some("3.86.30"));
    }

    #[test]
    fn valid_omta_version_and_stamp_accept_prerelease_semver() {
        for ok in ["5.11.2", "5.11.3-beta.1", "5.11.3-beta1", "5.11.3-rc.2"] {
            assert!(valid_omta_version(ok), "should accept {ok}");
            let html = format!("<script>window.__OMT_WEB_ASSETS_VERSION__=\"{ok}\";</script>");
            assert_eq!(embedded_assets_stamp(&html), Some(ok));
        }
        for bad in ["", "5.11", "v5.11.3", "5.11.3+build1", "../5.11.3", "5.11.3-"] {
            assert!(!valid_omta_version(bad), "should reject {bad}");
        }
        let td = TempDir::new().unwrap();
        write_state(td.path(), "5.11.3-beta.1");
        assert_eq!(read_live_version(td.path()).as_deref(), Some("5.11.3-beta.1"));
    }

    #[test]
    fn prerelease_hotswap_commits_ready_and_disarms_watchdog() {
        let temp = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(temp.path(), "5.11.2", None, None).unwrap();
        write_active(
            temp.path(),
            "terminal.html",
            r#"<html><head><meta name="omt-omta-caps" content="multi-profile-v1 direct-profile-v1 workspace-first-v1 remote-debug-direct-v1"></head><script>window.__OMT_WEB_ASSETS_VERSION__="5.11.3-beta.1";</script></html>"#,
        );
        runtime.enter_health_check_for_test("5.11.3-beta.1");
        let gen = runtime.current_generation().unwrap();
        let served_html = read_active_entry(temp.path(), "terminal.html")
            .unwrap()
            .expect("active terminal.html must be readable");
        assert!(declares_omta_capability(&served_html, "workspace-first-v1"));
        assert!(declares_omta_capability(&served_html, "remote-debug-direct-v1"));
        assert_eq!(embedded_assets_stamp(&served_html), Some("5.11.3-beta.1"));
        assert!(valid_omta_version("5.11.3-beta.1"));
        serve_entry(&runtime, gen, "main", "terminal.html", ServedEntrySource::Active);
        let report = ready_report(&runtime, "main");
        assert_eq!(
            runtime.mark_ready("5.11.3-beta.1", Some(&report)).unwrap(),
            ReadyOutcome::Committed(None)
        );
        assert_eq!(
            runtime.mark_failed_if_health_check("5.11.2", gen).unwrap(),
            Some(false)
        );
        let snap = runtime.snapshot().unwrap();
        assert_eq!(snap.state, omta_updater::StateMachine::Active);
        assert_eq!(snap.current_version, "5.11.3-beta.1");
    }

    #[test]
    fn stamp_ignores_reads_comments_and_non_literal_assignments() {
        // The page source also READS the identifier (shell_bridge fallback,
        // downloads.js), mentions it in comments, and can assign non-literals.
        let html = concat!(
            "<script>const v = String(win && win.__OMT_WEB_ASSETS_VERSION__ || '').trim();</script>\n",
            "<script>// window.__OMT_WEB_ASSETS_VERSION__ is stamped by assemble</script>\n",
            "<script>if (x) window.__OMT_WEB_ASSETS_VERSION__ = computed;</script>\n",
            "<script>window.__OMT_WEB_ASSETS_VERSION__ = '3.72.18';</script>",
        );
        assert_eq!(embedded_assets_stamp(html), Some("3.72.18"));
        // None of the above: no stamp at all.
        assert_eq!(
            embedded_assets_stamp("<html><body>onboarding</body></html>"),
            None
        );
        assert_eq!(embedded_assets_stamp(""), None);
    }

    fn write_state(root: &Path, version: &str) {
        let store = omta_updater::Store::new(root.join("web"));
        fs::create_dir_all(store.root()).unwrap();
        omta_updater::State::new(version, 100)
            .save_atomic(&store.state_path())
            .unwrap();
    }

    #[test]
    fn read_live_version_reads_the_persisted_state_lock_free() {
        let td = TempDir::new().unwrap();
        assert_eq!(read_live_version(td.path()), None, "no state yet");
        write_state(td.path(), "3.72.20");
        assert_eq!(read_live_version(td.path()).as_deref(), Some("3.72.20"));
        // A corrupt or implausible state file is "unknown", never a guess.
        fs::write(td.path().join("web/state.json"), "{not json").unwrap();
        assert_eq!(read_live_version(td.path()), None);
    }

    #[test]
    fn audit_is_a_pure_logging_hook() {
        // The hook must not rewrite the page or touch the serve decision.
        let td = TempDir::new().unwrap();
        write_state(td.path(), "3.72.20");
        let page = "<script>window.__OMT_WEB_ASSETS_VERSION__ = '3.72.18';</script>";
        let before = page.to_string();
        // Divergent stamp, missing stamp, agreeing stamp: none may panic or
        // mutate; the page comes back exactly as served.
        audit_served_entry("terminal.html", "bundled-fallback", page, td.path());
        audit_served_entry(
            "terminal.html",
            "active",
            "<html>no stamp</html>",
            td.path(),
        );
        audit_served_entry("terminal.html", "active", page, td.path());
        assert_eq!(page, before.as_str());
    }

    // ---- gitea#19 follow-up: a health check may only be committed by a page
    // the shell served from active/. The bundled fallback IS the rollback
    // target: a stale build that reads the activated version from
    // `omta_update_get_status` (status-first shell_bridge) and reports it must
    // not finalize the very activation that failed to load.
    //
    // Page-level binding (codex round-3 review): the evidence must belong to
    // the REPORTING WebView — a record any readiness page earned inside the
    // generation would let a fallback page borrow it (a fallback terminal
    // reporting right after an active onboarding navigated away, or a second
    // window riding on the first window's record).

    /// The recorded incident shape: an OTA activation entered HealthCheck, the
    /// active entry was unusable so the loader served the embedded fallback,
    /// and that OLD page reported the NEW current_version. mark_ready must
    /// ignore the report (no commit, no failure) and the previous/ rollback
    /// copy must survive for the watchdog to restore.
    #[test]
    fn fallback_served_page_cannot_commit_the_health_check() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        // The rollback copy an activation leaves behind — what finalize_healthy
        // deletes on a (here unfounded) healthy commit.
        let previous = td.path().join("web/previous");
        fs::create_dir_all(&previous).unwrap();
        fs::write(previous.join("terminal.html"), "<html>old page</html>").unwrap();

        // No active/ dir → the loader serves the embedded fallback, and the
        // shell records exactly that (one read produced both the bytes and
        // the source).
        let window = runtime.current_generation_unlocked();
        assert_eq!(read_active_entry(td.path(), "terminal.html").unwrap(), None);
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
        );
        assert!(
            runtime.is_health_check().unwrap(),
            "a fallback report settled the health check"
        );
        assert!(
            previous.join("terminal.html").exists(),
            "a fallback report destroyed the rollback copy"
        );

        // The rollback capability still works end to end: the watchdog rolls
        // the window back and previous/ becomes the active page again.
        let window = runtime.current_generation().unwrap();
        assert_eq!(
            runtime
                .mark_failed_if_health_check("3.50.15", window)
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            runtime.snapshot().unwrap().state,
            omta_updater::StateMachine::RolledBack
        );
        assert_eq!(
            fs::read_to_string(td.path().join("web/active/terminal.html")).unwrap(),
            "<html>old page</html>"
        );
    }

    /// Positive control: the normal OTA path (loader served the activated
    /// page from active/, the page reports) still commits.
    #[test]
    fn active_served_page_still_commits_the_health_check() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );

        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
        assert_eq!(
            runtime.snapshot().unwrap().state,
            omta_updater::StateMachine::Active
        );
    }

    /// The codex round-3 repro, closed: onboarding was served from active/,
    /// then navigated the SAME WebView to terminal.html, which the loader
    /// could only serve as the bundled fallback — and that fallback still
    /// reports the new current_version. A per-generation "some readiness page
    /// was served active" gate would let it ride in on onboarding's record;
    /// the per-WebView record (last serve wins, across entries) cannot.
    #[test]
    fn a_fallback_page_cannot_borrow_the_record_of_the_page_it_replaced() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "onboarding.html", "<html>new onboarding</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "onboarding.html",
            ServedEntrySource::Active,
        );
        // Onboarding navigated to terminal before reporting; the active entry
        // is gone (or rejected), so this serve produced the fallback.
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "the fallback terminal inherited onboarding's active record"
        );
        assert!(
            runtime.is_health_check().unwrap(),
            "a borrowed record settled the health check"
        );

        // The same window later re-served the REAL terminal page: its own
        // (replaced) record is now positive again and the window can commit.
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// Multi-window desktop shape: window B was served the fallback while
    /// window A legitimately loaded the activated page. B's report must not
    /// commit via A's record, and A's own report must still commit — each
    /// WebView is judged on its own record only.
    #[test]
    fn a_window_cannot_commit_on_another_windows_record() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        serve_entry(
            &runtime,
            window,
            "terminal-2",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "terminal-2")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "a fallback window borrowed the primary window's record"
        );
        assert!(
            matches!(
                runtime
                    .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                    .unwrap(),
                ReadyOutcome::Committed(_)
            ),
            "the window that really loaded the activated page lost its commit"
        );
    }

    /// The sensitive-confirm window is not a readiness page: even served from
    /// active/ (the only source its loader pass could produce in an activated
    /// tree), `native-confirm.html` must never enable a commit.
    #[test]
    fn the_confirm_window_cannot_commit_even_when_served_from_active() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "sensitive-confirm",
            "native-confirm.html",
            ServedEntrySource::Active,
        );
        assert_eq!(
            runtime
                .mark_ready(
                    "3.72.20",
                    Some(&ready_report(&runtime, "sensitive-confirm"))
                )
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "a confirm-window page vouched for the bundle"
        );

        // An unknown reporter (a WebView the loader never served — e.g. a
        // window navigated straight to an entry without a load pass) is the
        // fail-closed default, not a loophole.
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "ghost-window")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe
        );
    }

    /// A shell that cannot attribute an `omta_ready` call to a WebView
    /// reports no identity: fail-closed, the report proves nothing and is
    /// ignored (never a state change, never an error the page would retry).
    #[test]
    fn an_unattributed_report_cannot_commit() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );

        assert_eq!(
            runtime.mark_ready("3.72.20", None).unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "an unattributed report rode in on a recorded window"
        );
        // The window stays open: the attributed report can still commit it.
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// codex round-4, finding 1: a report the commit retry makes WAIT must not
    /// borrow evidence that appeared while it waited. The ledger may have
    /// moved on — the same WebView navigated to an active page, or the closed
    /// window's label was reused by a new window that loaded active — but the
    /// report carries the evidence snapshot taken when it ARRIVED (its page
    /// was the fallback), so it stays suppressed.
    #[test]
    fn a_waiting_report_cannot_borrow_evidence_gained_later() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        // Window "terminal-2" was served the fallback and reports; the report
        // (its receive-time evidence snapshot) is captured here...
        serve_entry(
            &runtime,
            window,
            "terminal-2",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );
        let waiting_report = ready_report(&runtime, "terminal-2");
        // ...and while it waits, the stale window's label is reused by a NEW
        // window whose load produces the ACTIVE page.
        serve_entry(
            &runtime,
            window,
            "terminal-2",
            "terminal.html",
            ServedEntrySource::Active,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&waiting_report))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "a waiting report borrowed the evidence its reporter gained later"
        );
        assert!(
            runtime.is_health_check().unwrap(),
            "a borrowed record settled the health check"
        );

        // The other direction is NOT suppressed by design: a report whose OWN
        // page was active when it arrived still commits even if its
        // reporter's record has since turned negative (that record belongs to
        // a page that came after the report — it cannot retroactively
        // discredit the report's page).
        let own_page_report = ready_report(&runtime, "terminal-2");
        serve_entry(
            &runtime,
            window,
            "terminal-2",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&own_page_report))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// codex round-4, finding 1 (same-window variant): the fallback
    /// onboarding's queued report must not commit via the active terminal
    /// page the SAME WebView navigated to afterwards.
    #[test]
    fn a_navigation_cannot_backfill_a_waiting_report() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "onboarding.html",
            ServedEntrySource::BundledFallback,
        );
        let onboarding_report = ready_report(&runtime, "main");
        // The navigation's load publishes the ACTIVE terminal page while the
        // onboarding report is still pending.
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&onboarding_report))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "the navigation's active record vouched for the fallback onboarding report"
        );

        // The terminal page's OWN report (captured after its serve) commits.
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// codex round-4, finding 2: a load whose read finishes after a newer load
    /// began can no longer reach a document (the WebView navigated on), so its
    /// result must be DROPPED — a late ACTIVE read must not resurrect evidence
    /// for a page that never loaded.
    #[test]
    fn a_stale_load_cannot_publish_over_a_newer_one() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();

        // Load 1 starts reading active/terminal.html...
        let stale = runtime.begin_omta_load("main");
        // ...the WebView navigates on and load 2 completes first: the record
        // is onboarding's fallback.
        let current = runtime.begin_omta_load("main");
        runtime.record_served_entry(
            current,
            window,
            "main",
            "onboarding.html",
            ServedEntrySource::BundledFallback,
        );
        // ...and load 1's read finally completes with ACTIVE bytes.
        runtime.record_served_entry(
            stale,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );

        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "a dead load's active read overwrote the current page's record"
        );
        assert!(
            runtime.is_health_check().unwrap(),
            "a dead load's active read settled the health check"
        );

        // The current load publishing (a loader retry of the same entry)
        // still lands and can commit.
        let retry = runtime.begin_omta_load("main");
        runtime.record_served_entry(
            retry,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// A WebView's evidence is the page it is on NOW, last serve wins: a
    /// fallback serve after an active one retracts the evidence (a fallback
    /// page must not ride in on an earlier active serve of the same entry),
    /// and the other way round restores it.
    #[test]
    fn the_last_serve_of_a_webview_decides_its_evidence() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();

        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe
        );
        // Still HealthCheck: the suppressed report left the window open, so a
        // later serve of the real page can commit it (loader retry / reload).
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// Pages that never report `omta_ready` (admin/oauth/…) carry no evidence
    /// either way: a fallback serve of one must not block the commit, and an
    /// active serve of one must not enable it.
    #[test]
    fn non_ready_reporting_entries_carry_no_evidence() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.20");
        let window = runtime.current_generation_unlocked();

        serve_entry(
            &runtime,
            window,
            "admin",
            "admin.html",
            ServedEntrySource::Active,
        );
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "admin")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "an active serve of a non-reporting page is not evidence"
        );
        serve_entry(
            &runtime,
            window,
            "admin",
            "admin.html",
            ServedEntrySource::BundledFallback,
        );
        // Still suppressed — but now because of the MISSING evidence, which is
        // the fail-closed default, not because of admin.html.
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "admin")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe
        );
    }

    /// A new window invalidates older windows' evidence: a stale record from a
    /// superseded window must not suppress the new activation's legitimate
    /// report (the loader re-serves the page after the swap).
    #[test]
    fn a_new_window_discards_older_windows_serve_evidence() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.19");
        let old_window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            old_window,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );

        // A newer activation opens a NEW window; the loader then serves the
        // activated page from active/ inside it.
        runtime.enter_health_check_for_test("3.72.20");
        write_active(td.path(), "terminal.html", "<html>page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// Fail-closed by default: a window whose page was never recorded (a serve
    /// the loader did not report — e.g. a page that loaded before the window
    /// opened and only now reports) cannot commit either. This is the
    /// hot-swap shape that motivated generation-scoped evidence.
    #[test]
    fn a_window_without_recorded_active_serves_cannot_commit() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.19");
        // A page served in the PREVIOUS window, from the fallback...
        let old_window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            old_window,
            "main",
            "terminal.html",
            ServedEntrySource::BundledFallback,
        );
        // ...a hot swap opens a new window (ledger reset) and the STALE page
        // reports the new version without ever having been re-served.
        runtime.enter_health_check_for_test("3.72.20");
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe
        );
    }

    /// The race codex flagged in this batch: a page read that STARTED in an
    /// older window must stay that window's evidence even when a newer
    /// activation opens its window while the read is in flight — otherwise the
    /// OLD page (which reads the new current_version via status-first) could
    /// vouch for a bundle that never loaded. Note the OLD window records
    /// ACTIVE evidence here and is STILL refused: generation scoping, not just
    /// the ledger reset, is what refuses it.
    #[test]
    fn a_serve_captured_before_the_window_cannot_vouch_for_it() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        runtime.enter_health_check_for_test("3.72.19");
        write_active(td.path(), "terminal.html", "<html>old page</html>");

        // The loader captures the window id, THEN reads the entry — and a
        // newer activation opens a new window in between.
        let captured = runtime.current_generation_unlocked();
        runtime.enter_health_check_for_test("3.72.20");
        serve_entry(
            &runtime,
            captured,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert_eq!(
            runtime.current_generation_unlocked(),
            captured + 1,
            "test precondition: the window moved after the capture"
        );
        assert_eq!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::SuppressedFallbackServe,
            "pre-window evidence authorized the new window"
        );

        // A read captured INSIDE the new window still commits.
        write_active(td.path(), "terminal.html", "<html>new page</html>");
        let window = runtime.current_generation_unlocked();
        serve_entry(
            &runtime,
            window,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.20", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    /// The mirror must never publish a window the ledger has not been reset
    /// for: every window-open site goes through the same bump+publish+reset
    /// sequence, so a serve can record into the window it actually raced with.
    #[test]
    fn the_generation_mirror_tracks_opened_windows() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "3.50.15", None, None).unwrap();
        assert_eq!(runtime.current_generation_unlocked(), 0);
        // A record from window 0 must NOT survive the window open, and this
        // must be the LEDGER RESET doing it — generation isolation alone
        // would hide a missing reset, since mark_ready only consults the
        // current window's bucket (codex round-2, finding 4).
        serve_entry(
            &runtime,
            0,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert_eq!(ledger_page_records(&runtime), 1, "precondition: recorded");
        runtime.enter_health_check_for_test("3.72.20");
        assert_eq!(runtime.current_generation_unlocked(), 1);
        assert_eq!(
            ledger_page_records(&runtime),
            0,
            "opening a window did not clear the serve ledger"
        );
        // The new window's own record endorses it.
        serve_entry(
            &runtime,
            1,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        runtime.enter_health_check_for_test("3.72.21");
        assert_eq!(runtime.current_generation_unlocked(), 2);
        // Authoritative and mirror agree.
        assert_eq!(
            runtime.current_generation().unwrap(),
            runtime.current_generation_unlocked()
        );
        // A no-op activation does NOT open a window and must not reset the
        // ledger either: the window-2 record recorded BEFORE it survives, and
        // it still endorses a commit afterwards (codex round-2, finding 4: a
        // record written after the no-op would have proven nothing).
        serve_entry(
            &runtime,
            2,
            "main",
            "terminal.html",
            ServedEntrySource::Active,
        );
        assert!(runtime.activate_now(None).unwrap().is_none());
        assert_eq!(runtime.current_generation_unlocked(), 2);
        assert_eq!(
            ledger_page_records(&runtime),
            1,
            "a no-op activation wiped the serve ledger"
        );
        assert!(matches!(
            runtime
                .mark_ready("3.72.21", Some(&ready_report(&runtime, "main")))
                .unwrap(),
            ReadyOutcome::Committed(_)
        ));
    }

    #[test]
    fn channel_validation_accepts_partial_config_and_rejects_malformed() {
        let valid_pin =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7_u8; 32]);
        let valid = validate_update_config(
            OmtaUpdateConfig {
                update_enabled: true,
                manifest_url: Some("https://updates.example/omta-update.json".into()),
                pinned_pubkey_b64: Some(valid_pin.clone()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(valid.pinned_pubkey_b64.as_deref(), Some(valid_pin.as_str()));
        assert!(valid.pubkey_fingerprint.is_some());

        // A URL without a pin (or no channel at all) is accepted: the channel
        // may be saved partially or cleared, and probe/check enforce a
        // fully-configured channel before any network use.
        let no_pin = validate_update_config(
            OmtaUpdateConfig {
                update_enabled: true,
                manifest_url: Some("https://updates.example/a.json".into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert!(no_pin.pubkey_fingerprint.is_none());

        let cleared = validate_update_config(
            OmtaUpdateConfig {
                update_enabled: true,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert!(cleared.manifest_url.is_none());

        for (url, allow_http, pin) in [
            (Some("omta-update.json"), false, Some(valid_pin.as_str())),
            (
                Some("http://updates.example/a.json"),
                false,
                Some(valid_pin.as_str()),
            ),
            (
                Some("https://updates.example/a.json"),
                false,
                Some("not-base64"),
            ),
        ] {
            assert!(validate_update_config(
                OmtaUpdateConfig {
                    update_enabled: true,
                    manifest_url: url.map(str::to_string),
                    allow_http,
                    pinned_pubkey_b64: pin.map(str::to_string),
                },
                None,
                None,
            )
            .is_err());
        }
    }

    #[test]
    fn changing_url_without_pin_keeps_the_existing_trust_root() {
        let pin = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9_u8; 32]);
        let view = validate_update_config(
            OmtaUpdateConfig {
                update_enabled: true,
                manifest_url: Some("https://new.example/channel.json".into()),
                ..Default::default()
            },
            Some(&pin),
            None,
        )
        .unwrap();
        assert_eq!(view.pinned_pubkey_b64.as_deref(), Some(pin.as_str()));
    }

    /// gitea#14 follow-up: the shell now ships a DEFAULT channel URL, so the
    /// "URL configured but no pin" state is reachable without any stored
    /// config (dev builds carry no builtin pin). probe/check must refuse the
    /// network on it — fail closed, never fetch unsigned. The guard sits
    /// before the HTTP source is used, so this test performs no I/O.
    #[test]
    fn probe_and_check_refuse_the_network_without_a_pin() {
        let td = TempDir::new().unwrap();
        let runtime = OmtaRuntime::initialize(td.path(), "1.0.0", None, None).unwrap();
        let config = validate_update_config(
            OmtaUpdateConfig {
                update_enabled: true,
                manifest_url: Some("https://channel.invalid/omta-update.json".into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert!(config.pinned_pubkey_b64.is_none());
        assert_eq!(
            runtime
                .probe_for_update(&config, omta_updater::http::EgressProxy::System)
                .unwrap_err(),
            "omta public key is not pinned"
        );
        assert_eq!(
            runtime
                .check_for_update(&config, omta_updater::http::EgressProxy::System)
                .unwrap_err(),
            "omta public key is not pinned"
        );
    }

    // ------------------------------------------------------------------
    // Issue #2: CSP connect-src load-time pinning. These tests are the
    // contract that "封死"s the policy — the shipped static policy keeps the
    // https:/wss: wildcards, and every shell serve
    // narrows them to the configured origin. Loosening either side breaks
    // here before it ships.
    // ------------------------------------------------------------------

    /// A realistic assembled-page meta: wildcards present, directive in
    /// mid-policy position, other directives around it untouched.
    fn csp_meta_page() -> String {
        "<html><head>\n<meta http-equiv=\"Content-Security-Policy\" \
content=\"omt-csp-v1; default-src 'self'; script-src 'self' blob: 'wasm-unsafe-eval' \
'sha256-abcdefghes='; img-src 'self' data: blob:; \
connect-src 'self' https: wss: http://ipc.localhost; worker-src 'self' blob:; base-uri 'self'\">\n\
</head><body></body></html>"
            .to_string()
    }

    #[test]
    fn pin_entry_csp_connect_src_pins_to_configured_origin() {
        let out =
            pin_entry_csp_connect_src(&csp_meta_page(), Some("https://omt.example.com:8443/omt/"));
        assert!(
            out.contains("connect-src 'self' http://ipc.localhost https://omt.example.com:8443 wss://omt.example.com:8443;"),
            "wildcards gone, origin + WebSocket twin pinned: {out}"
        );
        // Every other directive survives byte-identically.
        assert!(out.contains("default-src 'self';"));
        assert!(out.contains("script-src 'self' blob: 'wasm-unsafe-eval' 'sha256-abcdefghes=';"));
        assert!(out.contains("img-src 'self' data: blob:;"));
        assert!(out.contains("worker-src 'self' blob:;"));
        assert!(out.contains("base-uri 'self'"));
    }

    #[test]
    fn pin_entry_csp_connect_src_is_idempotent() {
        let once = pin_entry_csp_connect_src(&csp_meta_page(), Some("https://omt.example.com"));
        let twice = pin_entry_csp_connect_src(&once, Some("https://omt.example.com"));
        assert_eq!(once, twice, "second pin must be a no-op");
    }

    #[test]
    fn pin_entry_csp_connect_src_keeps_http_origin_with_ws_twin() {
        let out = pin_entry_csp_connect_src(&csp_meta_page(), Some("http://127.0.0.1:18443/"));
        assert!(out.contains(
            "connect-src 'self' http://ipc.localhost http://127.0.0.1:18443 ws://127.0.0.1:18443;"
        ));
    }

    #[test]
    fn entry_needs_csp_pin_exempts_onboarding() {
        // Onboarding's job is to probe the server the user is ABOUT to
        // configure — pinning it to the old origin would block the probe.
        assert!(!entry_needs_csp_pin("onboarding.html"));
        for entry in [
            "terminal.html",
            "admin.html",
            "index.html",
            "oauth-callback.html",
        ] {
            assert!(entry_needs_csp_pin(entry), "{entry} must be pinned");
        }
    }

    /// issue #16 (codex round 2): only the shell's own security pages are
    /// pinned to the build; every OTA page keeps following the active bundle.
    #[test]
    fn only_the_confirm_and_creds_pages_are_shell_owned() {
        assert!(is_shell_owned_entry("native-confirm.html"));
        assert!(is_shell_owned_entry("native-ssh-creds.html"));
        for entry in ALLOWED_ENTRIES {
            if is_shell_owned_entry(entry) {
                continue;
            }
            assert!(!is_shell_owned_entry(entry), "{entry} must follow the active omta");
        }
        for entry in ["", "native-confirm.html.bak", "NATIVE-CONFIRM.HTML", "onboarding.html"] {
            assert!(!is_shell_owned_entry(entry), "{entry}");
        }
    }

    #[test]
    fn pin_entry_csp_connect_src_fail_open_cases() {
        let page = csp_meta_page();
        // No / blank / non-http(s) / unparseable base URL: byte-identical.
        for base in [
            None,
            Some(""),
            Some("   "),
            Some("ftp://x"),
            Some("not a url"),
        ] {
            assert_eq!(
                pin_entry_csp_connect_src(&page, base),
                page,
                "base={base:?}"
            );
        }
        // A marker in a comment or a non-meta context must not be treated as
        // the policy (codex review: the rewrite used to start at the first
        // bare marker anywhere in the file). The comment stays verbatim AND
        // the real meta still gets pinned — the boundary scoping must find
        // the actual meta, not be confused into fail-open by the decoy.
        let comment_first = format!(
            "<!-- omt-csp-v1; connect-src 'self' https:; -->\n{}",
            csp_meta_page()
        );
        let pinned = pin_entry_csp_connect_src(&comment_first, Some("https://omt.example.com"));
        assert!(
            pinned.starts_with("<!-- omt-csp-v1; connect-src 'self' https:; -->"),
            "the decoy comment must stay verbatim: {pinned}"
        );
        assert!(
            pinned.contains("connect-src 'self' http://ipc.localhost https://omt.example.com wss://omt.example.com;"),
            "the real meta must still be pinned: {pinned}"
        );
        // A connect-src whose `;` terminator would fall outside the meta
        // content attribute (truncated policy, next `;` lives in a script)
        // is not a shape we produced — leave it, never splice past the
        // attribute boundary.
        let truncated = "<meta http-equiv=\"Content-Security-Policy\" \
content=\"omt-csp-v1; connect-src 'self' https:\">\
<script>const x = 1; </script>";
        assert_eq!(
            pin_entry_csp_connect_src(truncated, Some("https://omt.example.com")),
            truncated
        );
    }

    #[test]
    fn pin_entry_csp_connect_src_rejects_non_csp_origin_serializations() {
        // Hosts that serialize with CSP-host-source-breaking characters must
        // fail open: a `;` or `"` spliced into the meta would truncate the
        // policy (codex review).
        let page = csp_meta_page();
        for base in [
            "https://a;b.example/",  // `;` inside the host
            "https://a\"b.example/", // `"` inside the host
        ] {
            assert_eq!(
                pin_entry_csp_connect_src(&page, Some(base)),
                page,
                "base={base} must fail open"
            );
        }
    }

    #[test]
    fn pin_entry_csp_connect_src_preserves_unknown_sources() {
        // A future static policy may add exact sources (e.g. a second fixed
        // origin); the pin must keep them and only drop scheme wildcards.
        let page = "<meta http-equiv=\"Content-Security-Policy\" content=\"omt-csp-v1; \
connect-src 'self' https://mirror.example.com wss: https:; base-uri 'self'\">";
        let out = pin_entry_csp_connect_src(page, Some("https://omt.example.com"));
        assert!(out.contains(
            "connect-src 'self' https://mirror.example.com https://omt.example.com wss://omt.example.com;"
        ));
    }
    // codex round-2 P1-2 (2026-11-10): pin cache lifecycle N/P. A runtime
    // booted WITHOUT a pin that then downloads a signed update and tries to
    // hot-swap must refuse and quarantine — OmtaRuntime caches the startup
    // pin and never re-reads the stored config, so "save pin in settings →
    // download → immediately switch" (the 2026-11-09 OnePlus field report
    // path) fails closed even though the channel itself is fully pinned.
    // The same runtime booted WITH the pin activates into HealthCheck. This
    // runs on host because the AVD rig cannot hold a stable settings-page
    // session (JNI storage failures — see the round-2 review).
    mod pin_lifecycle {
        use super::*;
        use ed25519_dalek::Signer;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;

        const OLD_HTML: &[u8] = b"<html>old build</html>";
        const NEW_HTML: &[u8] = b"<html>new build</html>";
        const OLD_VERSION: &str = "9.9.8";
        const NEW_VERSION: &str = "9.9.9";

        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }

        fn build_bundle(html: &[u8]) -> Vec<u8> {
            let files = format!("{}  terminal.html\n", hex(&sha2::Sha256::digest(html)));
            let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            let mut tar = tar::Builder::new(gzip);
            for (path, bytes) in [("terminal.html", html), ("FILES.sha256", files.as_bytes())] {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.set_path(path).unwrap();
                header.set_cksum();
                tar.append(&header, std::io::Cursor::new(bytes)).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap()
        }

        fn signed_manifest(signing_key: &ed25519_dalek::SigningKey, bundle: &[u8]) -> Vec<u8> {
            signed_version(signing_key, bundle, NEW_VERSION)
        }

        fn signed_version(signing_key: &ed25519_dalek::SigningKey, bundle: &[u8], version: &str) -> Vec<u8> {
            let pubkey = signing_key.verifying_key().to_bytes();
            let mut value = serde_json::json!({
                "schema_version": 1,
                "artifact": "omta",
                "version": version,
                "built_at": 200i64,
                "bundle_format": 1,
                "bundle": {
                    "url": "omta-v9.9.9.tar.gz",
                    "sha256": hex(&sha2::Sha256::digest(bundle)),
                    "size": bundle.len(),
                },
                "min_omtn_contract": 2,
                "next_pubkey": base64::engine::general_purpose::STANDARD.encode(pubkey),
                "next_pubkey_hash": hex(&sha2::Sha256::digest(pubkey)),
            });
            let signature = signing_key.sign(&omt_common::canonical_json::canonicalize(&value));
            value["signature"] = serde_json::Value::String(
                base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
            );
            serde_json::to_vec(&value).unwrap()
        }

        /// Loopback channel: serves the manifest at `<base>/omta-update.json`
        /// and the bundle at `<base>/omta-v9.9.9.tar.gz`. One request per
        /// connection, then close. The returned guard stops and JOINS the
        /// listener thread on drop (also on a mid-test panic — codex round-3
        /// P2-2), so no thread or port leaks out of a failed test; stream
        /// reads/writes carry timeouts so a stalled peer cannot wedge the
        /// join.
        struct ChannelGuard {
            stop: Arc<std::sync::atomic::AtomicBool>,
            handle: Option<std::thread::JoinHandle<()>>,
        }

        impl Drop for ChannelGuard {
            fn drop(&mut self) {
                self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(handle) = self.handle.take() {
                    let _ = handle.join();
                }
            }
        }

        fn spawn_channel(manifest: Vec<u8>, bundle: Vec<u8>) -> (String, ChannelGuard) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_flag = stop.clone();
            listener.set_nonblocking(true).expect("listener nonblocking");
            let handle = std::thread::spawn(move || {
                while !stop_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    };
                    // Winsock inherits the listener's nonblocking mode on accept.
                    stream.set_nonblocking(false).unwrap();
                    let timeout = Some(std::time::Duration::from_secs(5));
                    let _ = stream.set_read_timeout(timeout);
                    let _ = stream.set_write_timeout(timeout);
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf) else { continue };
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let Some(path) = request.split(' ').nth(1) else { continue };
                    let response = if path.ends_with("omta-update.json") {
                        Some(manifest.clone())
                    } else if path.ends_with(".tar.gz") {
                        Some(bundle.clone())
                    } else {
                        None
                    };
                    if let Some(body) = response {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    let _ = stream.flush();
                }
            });
            (
                format!("http://127.0.0.1:{port}"),
                ChannelGuard {
                    stop,
                    handle: Some(handle),
                },
            )
        }

        fn channel_view(base: &str, pin_b64: &str) -> OmtaUpdateConfigView {
            OmtaUpdateConfigView {
                update_enabled: true,
                manifest_url: Some(format!("{base}/omta-update.json")),
                manifest_url_derived: false,
                allow_http: true,
                pinned_pubkey_b64: Some(pin_b64.to_string()),
                pubkey_fingerprint: None,
            }
        }

        fn disk_state(app_data_dir: &std::path::Path) -> omta_updater::State {
            let store = omta_updater::Store::new(app_data_dir.join("web"));
            omta_updater::load_or_new_state(&store, OLD_VERSION).unwrap()
        }

        fn assert_staged(runtime: &OmtaRuntime, app_data_dir: &std::path::Path) {
            // Memory and disk must BOTH be UpdateReady with the staged files
            // present before activation is attempted (codex round-2 gating).
            let snap = runtime.snapshot().unwrap();
            assert_eq!(snap.state, omta_updater::StateMachine::UpdateReady, "memory");
            let on_disk = disk_state(app_data_dir);
            assert_eq!(on_disk.state, omta_updater::StateMachine::UpdateReady, "disk");
            assert_eq!(on_disk.pending_version.as_deref(), Some(NEW_VERSION));
            let store = omta_updater::Store::new(app_data_dir.join("web"));
            assert!(store.pending().join("terminal.html").is_file());
            assert!(store.pending_manifest().is_file());
            assert!(store.pending_bundle().is_file());
        }

        #[test]
        fn targeted_omta_checks_signed_version_before_staging() {
            let key = ed25519_dalek::SigningKey::from_bytes(&[42; 32]);
            let pin = base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());
            let bundle = build_bundle(NEW_HTML);
            let beta = "9.9.9-beta.1";
            let (base, _channel) = spawn_channel(signed_version(&key, &bundle, beta), bundle);
            let dir = tempfile::tempdir().unwrap();
            let runtime = OmtaRuntime::initialize(dir.path(), OLD_VERSION, None, None).unwrap();
            let check = |v| runtime.check_for_version(
                &channel_view(&base, &pin), omta_updater::http::EgressProxy::Direct, v,
            );
            assert!(check(Some("9.9.9")).is_err());
            assert!(matches!(check(None).unwrap(), omta_updater::InstallOutcome::UpToDate));
            assert!(runtime.snapshot().unwrap().pending_version.is_none());
            check(Some(beta)).unwrap();
            assert_eq!(runtime.snapshot().unwrap().pending_version.as_deref(), Some(beta));
            assert!(check(Some("9.9.9")).is_err());
        }

        #[test]
        fn flat_omtd_mirror_serves_stable_latest_and_targeted_beta() {
            let key = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
            let pin = base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());
            let stable_ver = "9.9.9";
            let beta_ver = "9.10.0-beta";
            let bundle = build_bundle(NEW_HTML);
            let stable_manifest = signed_version(&key, &bundle, stable_ver);
            let beta_manifest = signed_version(&key, &bundle, beta_ver);

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_flag = stop.clone();
            listener.set_nonblocking(true).expect("listener nonblocking");
            let handle = std::thread::spawn(move || {
                while !stop_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    let timeout = Some(std::time::Duration::from_secs(5));
                    let _ = stream.set_read_timeout(timeout);
                    let _ = stream.set_write_timeout(timeout);
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf) else { continue };
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let Some(path) = request.split(' ').nth(1) else { continue };
                    let body = match path {
                        "/dist/omta-update.json" => Some(stable_manifest.clone()),
                        "/dist/omta-v9.10.0-beta.manifest.json" => Some(beta_manifest.clone()),
                        "/dist/omta-v9.9.9.tar.gz" => Some(bundle.clone()),
                        _ => None,
                    };
                    if let Some(body) = body {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    let _ = stream.flush();
                }
            });
            let _guard = ChannelGuard {
                stop,
                handle: Some(handle),
            };
            let base = format!("http://127.0.0.1:{port}/dist");
            let dir_stable = tempfile::tempdir().unwrap();
            let runtime_stable =
                OmtaRuntime::initialize(dir_stable.path(), OLD_VERSION, None, None).unwrap();
            runtime_stable
                .check_for_version(
                    &channel_view(&base, &pin),
                    omta_updater::http::EgressProxy::Direct,
                    None,
                )
                .unwrap();
            assert_eq!(
                runtime_stable.snapshot().unwrap().pending_version.as_deref(),
                Some(stable_ver)
            );

            let dir_beta = tempfile::tempdir().unwrap();
            let runtime_beta =
                OmtaRuntime::initialize(dir_beta.path(), OLD_VERSION, None, None).unwrap();
            assert!(runtime_beta
                .check_for_version(
                    &channel_view(&base, &pin),
                    omta_updater::http::EgressProxy::Direct,
                    Some("v9.10.0-missing"),
                )
                .is_err());
            runtime_beta
                .check_for_version(
                    &channel_view(&base, &pin),
                    omta_updater::http::EgressProxy::Direct,
                    Some("v9.10.0-beta"),
                )
                .unwrap();
            assert_eq!(
                runtime_beta.snapshot().unwrap().pending_version.as_deref(),
                Some(beta_ver)
            );
        }

        #[test]
        fn activation_pin_lifecycle_np() {
            let mut key_bytes = [0u8; 32];
            getrandom::fill(&mut key_bytes).expect("entropy");
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&key_bytes);
            let pin_b64 = base64::engine::general_purpose::STANDARD
                .encode(signing_key.verifying_key().to_bytes());
            let old_bundle = build_bundle(OLD_HTML);
            let new_bundle = build_bundle(NEW_HTML);
            let manifest = signed_manifest(&signing_key, &new_bundle);
            let (base, _channel) = spawn_channel(manifest, new_bundle.clone());

            // N: booted with NO pin — the field-report shape: fresh shell,
            // pin saved in settings only AFTER boot, download + switch in
            // the same session.
            let dir_n = tempfile::tempdir().unwrap();
            let runtime_n =
                OmtaRuntime::initialize(dir_n.path(), OLD_VERSION, Some(&old_bundle), None)
                    .unwrap();
            // adopt only seeds active/ when bundled > current; a first boot
            // starts with no active tree (the AVD field shape), so lay one
            // down explicitly — the quarantine assertions need a survivor.
            let store_n0 = omta_updater::Store::new(dir_n.path().join("web"));
            std::fs::create_dir_all(store_n0.active()).unwrap();
            std::fs::write(store_n0.active().join("terminal.html"), OLD_HTML).unwrap();
            runtime_n
                .check_for_update(
                    &channel_view(&base, &pin_b64),
                    omta_updater::http::EgressProxy::Direct,
                )
                .unwrap();
            assert_staged(&runtime_n, dir_n.path());

            // FIXED semantics (2026-11-10): the commands re-read the stored
            // config at invoke time, so a runtime booted before the save
            // activates with the CURRENT pin — pin=None at boot must not
            // quarantine a fully-staged, fully-signed update.
            let window_n = runtime_n
                .activate_now(Some(&pin_b64))
                .unwrap()
                .expect("N activates with the invoke-time pin");
            assert!(window_n > 0);
            assert_eq!(
                runtime_n.snapshot().unwrap().state,
                omta_updater::StateMachine::HealthCheck
            );
            assert_eq!(disk_state(dir_n.path()).state, omta_updater::StateMachine::HealthCheck);
            let store_n = omta_updater::Store::new(dir_n.path().join("web"));
            assert_eq!(
                std::fs::read_to_string(store_n.active().join("terminal.html")).unwrap(),
                String::from_utf8_lossy(NEW_HTML),
                "N hot-swaps into the new build"
            );

            // The un-pinned shape must keep failing closed: activation with
            // NO pin anywhere (old shell, empty config) still refuses and
            // quarantines — the safety semantics are unchanged.
            let dir_u = tempfile::tempdir().unwrap();
            let runtime_u =
                OmtaRuntime::initialize(dir_u.path(), OLD_VERSION, Some(&old_bundle), None)
                    .unwrap();
            let store_u0 = omta_updater::Store::new(dir_u.path().join("web"));
            std::fs::create_dir_all(store_u0.active()).unwrap();
            std::fs::write(store_u0.active().join("terminal.html"), OLD_HTML).unwrap();
            runtime_u
                .check_for_update(
                    &channel_view(&base, &pin_b64),
                    omta_updater::http::EgressProxy::Direct,
                )
                .unwrap();
            assert_staged(&runtime_u, dir_u.path());
            let err_u = runtime_u.activate_now(None).unwrap_err();
            assert!(
                err_u.contains("release key not pinned"),
                "un-pinned activation must still refuse, got: {err_u}"
            );
            let snap_u = runtime_u.snapshot().unwrap();
            assert_eq!(snap_u.state, omta_updater::StateMachine::RolledBack);
            assert_eq!(snap_u.failed_version.as_deref(), Some(NEW_VERSION));
            let disk_u = disk_state(dir_u.path());
            assert_eq!(disk_u.state, omta_updater::StateMachine::RolledBack);
            assert_eq!(disk_u.failed_version.as_deref(), Some(NEW_VERSION));
            let store_u = omta_updater::Store::new(dir_u.path().join("web"));
            assert!(!store_u.pending().exists(), "quarantined tree removed");
            // The signature anchor is TWO files (bundle + manifest) — both
            // must be gone (codex round-3 P2-1).
            assert!(!store_u.pending_bundle().exists(), "quarantined bundle removed");
            assert!(!store_u.pending_manifest().is_file(), "quarantined anchor removed");
            assert_eq!(
                std::fs::read_to_string(store_u.active().join("terminal.html")).unwrap(),
                String::from_utf8_lossy(OLD_HTML),
                "old active survives the quarantine"
            );

            // P: the same channel, but the runtime booted WITH the pin (the
            // user saved the config and restarted before downloading).
            let dir_p = tempfile::tempdir().unwrap();
            let runtime_p = OmtaRuntime::initialize(
                dir_p.path(),
                OLD_VERSION,
                Some(&old_bundle),
                Some(&pin_b64),
            )
            .unwrap();
            let store_p0 = omta_updater::Store::new(dir_p.path().join("web"));
            std::fs::create_dir_all(store_p0.active()).unwrap();
            std::fs::write(store_p0.active().join("terminal.html"), OLD_HTML).unwrap();
            runtime_p
                .check_for_update(
                    &channel_view(&base, &pin_b64),
                    omta_updater::http::EgressProxy::Direct,
                )
                .unwrap();
            assert_staged(&runtime_p, dir_p.path());

            let window = runtime_p
                .activate_now(Some(&pin_b64))
                .unwrap()
                .expect("P activates");
            assert!(window > 0, "activation opens a health-check window");
            let snap_p = runtime_p.snapshot().unwrap();
            assert_eq!(snap_p.state, omta_updater::StateMachine::HealthCheck);
            assert_eq!(snap_p.current_version, NEW_VERSION.to_string());
            let disk_p = disk_state(dir_p.path());
            assert_eq!(disk_p.state, omta_updater::StateMachine::HealthCheck);
            let store_p = omta_updater::Store::new(dir_p.path().join("web"));
            assert_eq!(
                std::fs::read_to_string(store_p.active().join("terminal.html")).unwrap(),
                String::from_utf8_lossy(NEW_HTML),
                "active/ must hold the new build after the swap"
            );
        }

        // codex round-3 P1-1: the BOOT path must reactivate a pending
        // bundle with the effective pin too. The builtin fallback itself
        // lives in the shells (lib.rs read_effective_activation_pin /
        // desktop activation_pin_at), which hand initialize() its result —
        // so the shell-level model of "builtin-only install restarted" is
        // initialize() receiving the channel pin on the second boot.
        #[test]
        fn boot_reactivates_pending_with_effective_pin() {
            let mut key_bytes = [0u8; 32];
            getrandom::fill(&mut key_bytes).expect("entropy");
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&key_bytes);
            let pin_b64 = base64::engine::general_purpose::STANDARD
                .encode(signing_key.verifying_key().to_bytes());
            let old_bundle = build_bundle(OLD_HTML);
            let new_bundle = build_bundle(NEW_HTML);
            let manifest = signed_manifest(&signing_key, &new_bundle);
            let (base, _channel) = spawn_channel(manifest, new_bundle);

            // Session 1: download under the channel pin (booted with no
            // pin stored — the same field-report shape as the N group).
            let dir = tempfile::tempdir().unwrap();
            let runtime = OmtaRuntime::initialize(dir.path(), OLD_VERSION, Some(&old_bundle), None)
                .unwrap();
            let store0 = omta_updater::Store::new(dir.path().join("web"));
            std::fs::create_dir_all(store0.active()).unwrap();
            std::fs::write(store0.active().join("terminal.html"), OLD_HTML).unwrap();
            runtime
                .check_for_update(
                    &channel_view(&base, &pin_b64),
                    omta_updater::http::EgressProxy::Direct,
                )
                .unwrap();
            assert_staged(&runtime, dir.path());
            drop(runtime);

            // Session 2 (restart): the boot code re-reads the effective pin
            // and passes it to initialize(), which auto-activates the
            // staged bundle into HealthCheck — NOT quarantine. This is the
            // path that misbehaved when the boot read had no builtin
            // fallback.
            let restarted =
                OmtaRuntime::initialize(dir.path(), OLD_VERSION, Some(&old_bundle), Some(&pin_b64))
                    .unwrap();
            let snap = restarted.snapshot().unwrap();
            assert_eq!(snap.state, omta_updater::StateMachine::HealthCheck);
            assert_eq!(snap.current_version, NEW_VERSION.to_string());
            let disk = disk_state(dir.path());
            assert_eq!(disk.state, omta_updater::StateMachine::HealthCheck);
            let store = omta_updater::Store::new(dir.path().join("web"));
            assert_eq!(
                std::fs::read_to_string(store.active().join("terminal.html")).unwrap(),
                String::from_utf8_lossy(NEW_HTML),
                "the restarted shell serves the downloaded build"
            );
        }
    }
}

pub fn declares_omta_capability(html: &str, capability: &str) -> bool {
    fn attr<'a>(tag: &'a str, wanted: &str) -> Option<&'a str> {
        let lower = tag.to_ascii_lowercase();
        let mut from = 0;
        while let Some(rel) = lower[from..].find(wanted) {
            let at = from + rel;
            let boundary = at == 0 || tag.as_bytes()[at - 1].is_ascii_whitespace();
            let mut i = at + wanted.len();
            while i < tag.len() && tag.as_bytes()[i].is_ascii_whitespace() {
                i += 1;
            }
            if boundary && tag.as_bytes().get(i) == Some(&b'=') {
                i += 1;
                while i < tag.len() && tag.as_bytes()[i].is_ascii_whitespace() {
                    i += 1;
                }
                if let Some(&quote) = tag.as_bytes().get(i) {
                    if quote == b'"' || quote == b'\'' {
                        let start = i + 1;
                        if let Some(len) = tag[start..].find(quote as char) {
                            return Some(&tag[start..start + len]);
                        }
                    }
                }
            }
            from = at + wanted.len();
        }
        None
    }
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if !rest
            .get(1..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("meta"))
        {
            rest = &rest[1..];
            continue;
        }
        let Some(end) = rest.find('>') else {
            return false;
        };
        let tag = &rest[..end];
        if attr(tag, "name").is_some_and(|name| name.eq_ignore_ascii_case("omt-omta-caps"))
            && attr(tag, "content").is_some_and(|content| {
                content
                    .split_whitespace()
                    .any(|token| token == capability)
            })
        {
            return true;
        }
        rest = &rest[end..];
    }
    false
}

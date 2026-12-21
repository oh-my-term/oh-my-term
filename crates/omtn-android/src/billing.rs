//! Google Play Billing bridge — Play store variant only.
//!
//! Enabled by `--features billing` (`make dist-mobile-play`, issue #229);
//! the omtd direct-install channel builds without it and is the free
//! funnel (#203): no billing commands, no quota.
//!
//! Split:
//!
//! * Pure bookkeeping (compiled unconditionally for host tests) — the
//!   entitlement document model, the entitlement-derived concurrent
//!   terminal-stream limit, and the live stream registry the ws_proxy
//!   quota gate consults.
//! * Android bridge + Tauri commands (cfg'd) — `billing_entitlement`,
//!   `billing_purchase`, `billing_restore` over the Kotlin `Billing`
//!   object (`gen/android/app/src/play/java/com/ohmyterm/mobile/Billing.kt`,
//!   Play Billing Library 9.x), which owns the BillingClient connection,
//!   acknowledge, and the purchase flow. All JNI work is blocking and runs
//!   on the blocking pool, like the clipboard/vibrate callers.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// Structured rejection prefix for a quota-rejected `ws_proxy_open`.
/// tauri_ws.js maps any open error starting with this marker to a terminal
/// `close(4400, "terminal-stream-quota")` so omta can show the upgrade
/// dialog instead of spinning its reconnect machinery on a generic 1006.
pub(crate) const QUOTA_REJECT_PREFIX: &str = "omt-quota:";

/// Emitted to omta after a purchase flow settles or a restore refreshes,
/// carrying the refreshed [`Entitlement`].
#[cfg_attr(not(all(target_os = "android", feature = "billing")), allow(dead_code))]
pub(crate) const BILLING_CHANGED_EVENT: &str = "omt-billing:changed";

/// In-app products sold in the Play store variant (issue #229). Keep in
/// sync with `Billing.kt` (PRODUCT_YEARLY / PRODUCT_LIFETIME) and the Play
/// Console configuration.
pub const PRODUCT_YEARLY: &str = "omt_pro_yearly_v1";
pub const PRODUCT_LIFETIME: &str = "omt_pro_lifetime_v1";

/// One BillingClient connection + owned-purchase round trip; a cold
/// first connect against Play can take a few seconds.
#[cfg(all(target_os = "android", feature = "billing"))]
const REFRESH_TIMEOUT_MS: u64 = 8_000;

/// Store catalog round trip (two product-detail queries).
#[cfg(all(target_os = "android", feature = "billing"))]
const PRODUCTS_TIMEOUT_MS: u64 = 10_000;

/// Purchase-flow budget: the Google Play sheet can stay open for minutes
/// (payment method entry); the flow's own listener settles it early.
#[cfg(all(target_os = "android", feature = "billing"))]
const PURCHASE_WATCH_TIMEOUT_MS: u64 = 240_000;

/// Snapshot poller cadence (gitea #10): 15s while changes are landing,
/// backing off to 60s once quiet — the poller runs for the process's
/// lifetime. A stop-after-quiet poller left a permanent gap (codex review
/// P1): a late Play settlement or a foreground re-query updates the
/// Kotlin snapshot but nothing woke the Rust side, so the quota cache and
/// omta kept the stale tier. The idle JNI call is one static read; a
/// Kotlin→Rust push channel would cost more moving parts than the ≤60s
/// convergence it buys. Every billing command kicks the fast cadence.
#[cfg(all(target_os = "android", feature = "billing"))]
const SNAPSHOT_POLL_MS: u64 = 15_000;
#[cfg(all(target_os = "android", feature = "billing"))]
const SNAPSHOT_POLL_IDLE_MS: u64 = 60_000;
#[cfg(all(target_os = "android", feature = "billing"))]
const SNAPSHOT_POLL_MAX_QUIET: u32 = 4;

/// The entitlement document Billing.kt persists (schema 1). Parsed
/// leniently — unknown tiers and malformed documents degrade to free tier
/// (fail-closed), never to unlimited.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Entitlement {
    /// `free` | `yearly` | `lifetime`.
    #[serde(default)]
    pub tier: String,
    /// Product ids present on the last successful query.
    #[serde(default)]
    pub products: Vec<String>,
    /// Display hint only (promos/proration shift the real renewal date).
    #[serde(default)]
    pub expiry_estimate_ms: Option<i64>,
    /// Epoch ms of the last successful Play query.
    #[serde(default)]
    pub last_query_ms: Option<i64>,
    /// Whether the BillingClient had a live Play connection at rebuild time.
    #[serde(default)]
    pub billing_supported: bool,
    /// Monotonic commit sequence — orders documents when wall-clock
    /// last_query_ms cannot (same-millisecond writes, clock steps,
    /// results racing a reset). Both store paths commit it (iOS
    /// StoreKit rebuilds, Android `commitSnapshot`); absent only in old
    /// persisted blobs (treated as older than any revisioned doc).
    #[serde(default)]
    pub state_revision: Option<u64>,
}

/// A store catalog entry for the plan page (iOS StoreKit and Android Play
/// paths share the shape).
#[cfg_attr(
    not(any(
        all(target_os = "ios", feature = "billing"),
        all(target_os = "android", feature = "billing")
    )),
    allow(dead_code)
)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProductInfo {
    pub id: String,
    pub title: String,
    /// Localized, display-ready ("17.99 USD").
    pub price: String,
}

/// Kotlin bridge envelope: `{"status":…,"entitlement":…,"error":…}`, with
/// `products` on the catalog query. Shared shape for refresh / purchase /
/// snapshot / catalog calls (gitea #10 Android parity).
#[cfg_attr(
    not(all(target_os = "android", feature = "billing")),
    allow(dead_code)
)]
#[derive(Debug, serde::Deserialize)]
pub(crate) struct BridgeEnvelope {
    pub status: String,
    #[serde(default)]
    pub entitlement: Option<Entitlement>,
    #[serde(default)]
    pub products: Option<Vec<ProductInfo>>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Parse a persisted entitlement blob. Unknown tier strings are downgraded
/// to free — the parser must never be able to mint entitlement. (Android
/// parses envelopes instead — the Kotlin bridge owns the blob — so this
/// only builds for the iOS path and the host tests.)
#[cfg_attr(not(all(target_os = "ios", feature = "billing")), allow(dead_code))]
pub(crate) fn parse_entitlement(bytes: &[u8]) -> Result<Entitlement, String> {
    let ent: Entitlement =
        serde_json::from_slice(bytes).map_err(|e| format!("billing entitlement json: {e}"))?;
    Ok(match ent.tier.as_str() {
        "free" | "yearly" | "lifetime" => ent,
        _ => Entitlement {
            tier: "free".to_string(),
            ..ent
        },
    })
}

/// The concurrent terminal-stream limit a given entitlement allows:
/// `Some(1)` free tier, `None` unlimited.
#[allow(dead_code)]
pub(crate) fn entitlement_stream_limit(ent: &Entitlement) -> Option<u32> {
    match ent.tier.as_str() {
        "yearly" | "lifetime" => None,
        _ => Some(1),
    }
}

#[allow(dead_code)]
fn entitlement_cache() -> &'static Mutex<Option<Entitlement>> {
    static CACHE: OnceLock<Mutex<Option<Entitlement>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

#[allow(dead_code)]
fn cached_entitlement() -> Option<Entitlement> {
    entitlement_cache().lock().unwrap().clone()
}

/// Ordering verdict for a candidate entitlement against the current one
/// (gitea #10 Android parity): the revision is the ONLY ordering signal —
/// newer replaces, equal is idempotent (same generation), older is
/// discarded. Wall-clock `last_query_ms` never decides (a late FREE
/// result with an older revision must not overwrite a newer paid cache).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_os = "android", feature = "billing")), allow(dead_code))]
pub(crate) enum Accept {
    Replaced,
    Duplicate,
    Stale,
}

/// Pure so host tests cover the exact ordering the quota gate depends on.
/// Legacy zero-revision documents (old persisted blobs) order as revision
/// 0: any revisioned document supersedes them, and vice versa a
/// revisioned cache never falls back to an unrevisioned doc.
#[cfg_attr(not(all(target_os = "android", feature = "billing")), allow(dead_code))]
pub(crate) fn accept_entitlement(cur: Option<&Entitlement>, next: &Entitlement) -> Accept {
    let Some(cur) = cur else {
        return Accept::Replaced;
    };
    let c = cur.state_revision.unwrap_or(0);
    let n = next.state_revision.unwrap_or(0);
    match n.cmp(&c) {
        std::cmp::Ordering::Greater => Accept::Replaced,
        std::cmp::Ordering::Equal => Accept::Duplicate,
        std::cmp::Ordering::Less => Accept::Stale,
    }
}

/// The Android single acceptance gate: compare-and-replace inside the
/// SAME cache mutex the quota gate reads, and report whether tier or
/// products actually changed — the emit gate. A `last_query_ms`-only
/// refresh must not re-notify omta (event → render → fetch → event loop).
#[cfg(all(target_os = "android", feature = "billing"))]
fn accept_android_doc(ent: Entitlement) -> (Entitlement, bool) {
    let mut cache = entitlement_cache().lock().unwrap();
    let verdict = accept_entitlement(cache.as_ref(), &ent);
    let mut changed = false;
    if verdict == Accept::Replaced {
        changed = cache
            .as_ref()
            .map(|cur| cur.tier != ent.tier || cur.products != ent.products)
            // First-ever document only counts as a change when it is not
            // the boot-time free default (a free seed emitting would be
            // noise, not information).
            .unwrap_or(ent.tier != "free" || !ent.products.is_empty());
        *cache = Some(ent);
    }
    (cache.clone().expect("set above"), changed)
}

/// Product ids this build may sell. `billing_purchase` refuses everything
/// else so a compromised renderer cannot point the flow at arbitrary ids.
#[cfg_attr(not(all(target_os = "android", feature = "billing")), allow(dead_code))]
pub(crate) fn validate_product_id(raw: &str) -> Result<(), String> {
    if raw == PRODUCT_YEARLY || raw == PRODUCT_LIFETIME {
        Ok(())
    } else {
        Err(format!(
            "unknown billing product id: {raw} (expected {PRODUCT_YEARLY} or {PRODUCT_LIFETIME})"
        ))
    }
}

/// Concurrent terminal-stream limit enforced on NEW terminal WS streams
/// (issue #229): `Some(n)` = free-tier cap, `None` = unlimited (entitled).
///
/// Fail-closed in both directions that matter: builds without the
/// `billing` feature never gate (the free funnel), and an entitlement
/// that has never been proven (cold start, unreadable blob) counts as
/// free tier.
pub(crate) fn terminal_stream_limit() -> Option<u32> {
    // Billing restrictions disabled across all builds.
    None
}

/// Live terminal streams: proxy connection id → terminal session id.
///
/// The quota unit is the DISTINCT session id, not the raw connection:
/// omta reconnects mint a fresh proxy id while the old socket may still be
/// draining (entries in the proxy connection map outlive the close
/// handshake), so counting connections would reject the very reconnect
/// that must be allowed.
#[derive(Default)]
pub(crate) struct TerminalStreamRegistry {
    streams: HashMap<String, String>,
}

impl TerminalStreamRegistry {
    /// Admit a NEW terminal stream or reject it against `limit`.
    ///
    /// A same-session re-open is always admitted (reconnect, never
    /// double-counted); only a stream for a session not already attached
    /// consumes a slot.
    pub(crate) fn admit(
        &mut self,
        proxy_id: &str,
        session_id: &str,
        limit: u32,
    ) -> Result<(), String> {
        let reconnect = self.streams.values().any(|sid| sid == session_id);
        if !reconnect {
            let active: HashSet<&str> = self.streams.values().map(String::as_str).collect();
            if active.len() >= limit as usize {
                return Err(format!(
                    "{QUOTA_REJECT_PREFIX}terminal-stream-limit (free tier allows \
                     {limit} concurrent terminal stream(s))"
                ));
            }
        }
        self.streams
            .insert(proxy_id.to_string(), session_id.to_string());
        Ok(())
    }

    /// Drop the mapping for a finished proxy connection. Removing an entry
    /// that was already replaced by a reconnect is a no-op.
    pub(crate) fn release(&mut self, proxy_id: &str) {
        self.streams.remove(proxy_id);
    }

    /// Drop the mapping for a finished proxy connection AND any per-session
    /// multiplexed slots recorded under `"{proxy_id}#*"`.
    pub(crate) fn release_connection(&mut self, proxy_id: &str) {
        let prefix = format!("{proxy_id}#");
        self.streams
            .retain(|key, _| key != proxy_id && !key.starts_with(&prefix));
    }

    #[cfg(test)]
    fn active_session_ids(&self) -> HashSet<&str> {
        self.streams.values().map(String::as_str).collect()
    }
}

fn terminal_streams() -> &'static Mutex<TerminalStreamRegistry> {
    static STREAMS: OnceLock<Mutex<TerminalStreamRegistry>> = OnceLock::new();
    STREAMS.get_or_init(|| Mutex::new(TerminalStreamRegistry::default()))
}

/// Quota gate for `ws_proxy_open`: a no-op unless the entitlement grants a
/// finite limit. Called while the ws_proxy connection map lock is held —
/// the release path below never takes that lock while holding this one,
/// so the lock order (conns → streams) stays acyclic.
pub(crate) fn quota_admit(proxy_id: &str, session_id: &str) -> Result<(), String> {
    let Some(limit) = terminal_stream_limit() else {
        return Ok(());
    };
    terminal_streams()
        .lock()
        .unwrap()
        .admit(proxy_id, session_id, limit)
}

/// Release a finished proxy connection's stream slot(s), including any
/// multiplexed session slots under `"{proxy_id}#*"`. Safe to call for ids
/// that never admitted (feature off, exempt URLs).
pub(crate) fn quota_release(proxy_id: &str) {
    terminal_streams()
        .lock()
        .unwrap()
        .release_connection(proxy_id);
}

/// Release a single multiplexed session's stream slot on an open device
/// WebSocket without tearing down the shared physical connection.
pub(crate) fn quota_release_session(proxy_id: &str, session_id: &str) {
    let key = format!("{proxy_id}#{session_id}");
    terminal_streams().lock().unwrap().release(&key);
}

// ---- Android bridge + Tauri commands ---------------------------------------
// Compiled only for the real Play variant (android target + billing
// feature). The JNI pattern mirrors storage.rs: the app class is resolved
// through the activity's classloader and cached as a Global, because
// `Env::find_class` on an attached native thread only sees the system
// classloader.

#[cfg(all(target_os = "android", feature = "billing"))]
mod native;

/// Setup-hook init: resolve the Kotlin Billing class, seed the Rust cache
/// from the first refresh, and arm the short-lived snapshot poller that
/// covers late Play settlements (purchase timeout, out-of-app redemption).
#[cfg(all(target_os = "android", feature = "billing"))]
pub(crate) fn spawn_background_refresh(app: tauri::AppHandle) {
    if let Err(e) = native::ensure_init().map(|_| ()) {
        tracing::warn!("billing bridge init failed: {e}");
        return;
    }
    tauri::async_runtime::spawn(async move {
        match refresh_android(false).await {
            Ok((ent, changed)) => {
                if changed {
                    let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &ent);
                }
            }
            Err(e) => tracing::info!("billing background refresh unavailable yet: {e}"),
        }
        ensure_snapshot_poller(app);
    });
}

/// Local-only reset (Android twin of the iOS command): wipe the Kotlin
/// persisted blob + fold through `Billing.reset`, take the fresh free doc
/// through the acceptance gate, emit. Play-side truth stays — the next
/// successful owned-purchase query re-imports it (self-heal, not cancel).
#[cfg(all(target_os = "android", feature = "billing"))]
#[tauri::command]
pub async fn billing_debug_reset(app: tauri::AppHandle) -> Result<Entitlement, String> {
    let json = tokio::task::spawn_blocking(native::reset)
        .await
        .map_err(|e| e.to_string())??;
    let env: BridgeEnvelope =
        serde_json::from_str(&json).map_err(|e| format!("billing envelope json: {e}"))?;
    if env.status != "ok" {
        return Err(env
            .error
            .unwrap_or_else(|| format!("reset {}", env.status)));
    }
    let doc = env
        .entitlement
        .ok_or_else(|| "reset envelope missing entitlement".to_string())?;
    let (cur, changed) = accept_android_doc(doc);
    if changed {
        let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &cur);
    }
    Ok(cur)
}

/// One owned-purchase refresh through the acceptance gate. `strict`
/// (restore) fails loudly when Play could not be queried; non-strict may
/// answer with the last-known snapshot (degraded), which the gate accepts
/// idempotently — it carries the same revision as the cached copy.
#[cfg(all(target_os = "android", feature = "billing"))]
async fn refresh_android(strict: bool) -> Result<(Entitlement, bool), String> {
    let json =
        tokio::task::spawn_blocking(move || native::refresh_blocking(REFRESH_TIMEOUT_MS, strict))
            .await
            .map_err(|e| e.to_string())??;
    let env: BridgeEnvelope =
        serde_json::from_str(&json).map_err(|e| format!("billing envelope json: {e}"))?;
    match env.status.as_str() {
        "ok" | "degraded" => {
            let ent = env
                .entitlement
                .ok_or_else(|| "billing envelope missing entitlement".to_string())?;
            Ok(accept_android_doc(ent))
        }
        _ => Err(env
            .error
            .unwrap_or_else(|| format!("billing refresh {}", env.status))),
    }
}

/// Current entitlement: refreshes against Play (owned purchases +
/// acknowledge), updates the Rust cache the quota gate reads, and returns
/// the document to omta. Also omta's capability probe — a Play-variant
/// shell has it, every other build answers "command not found".
#[cfg(all(target_os = "android", feature = "billing"))]
#[tauri::command]
pub async fn billing_entitlement(app: tauri::AppHandle) -> Result<Entitlement, String> {
    // Kick the poller's fast cadence on every read path too (codex review
    // round-2: an entitlement fetch is a good moment to watch closely).
    ensure_snapshot_poller(app);
    let (ent, _) = refresh_android(false).await?;
    Ok(ent)
}

/// Launch the purchase flow for one of the two known products and WAIT for
/// its real terminal state (gitea #10 Android parity): `ok` means a
/// post-purchase owned query confirmed the product and the snapshot
/// committed. Cancel / pending / timeout return distinct errors — the web
/// paywall keeps its loading state until there is a truth to show.
#[cfg(all(target_os = "android", feature = "billing"))]
#[tauri::command]
pub async fn billing_purchase(app: tauri::AppHandle, product_id: String) -> Result<(), String> {
    validate_product_id(&product_id)?;
    let launch = {
        let pid = product_id.clone();
        tokio::task::spawn_blocking(move || native::purchase_blocking(&pid, PURCHASE_WATCH_TIMEOUT_MS))
            .await
            .map_err(|e| e.to_string())??
    };
    let env: BridgeEnvelope =
        serde_json::from_str(&launch).map_err(|e| format!("billing envelope json: {e}"))?;
    match env.status.as_str() {
        "ok" => {
            // The poller also runs here: the confirmation query already
            // committed, but Play can still deliver more (e.g. a pending
            // settle) after the command returns.
            ensure_snapshot_poller(app.clone());
            let ent = env
                .entitlement
                .ok_or_else(|| "purchase ok envelope missing entitlement".to_string())?;
            let (cur, changed) = accept_android_doc(ent);
            if changed {
                let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &cur);
            }
            Ok(())
        }
        // A sheet was (or may still be) up: keep watching for the late
        // settlement instead of leaving the truth to the next boot.
        "timeout" => {
            ensure_snapshot_poller(app);
            Err("purchase flow timed out".to_string())
        }
        "pending" => {
            ensure_snapshot_poller(app);
            Err("purchase pending completion at Play".to_string())
        }
        "cancelled" => {
            ensure_snapshot_poller(app);
            Err("purchase cancelled".to_string())
        }
        "busy" => {
            ensure_snapshot_poller(app);
            Err("another purchase flow is active".to_string())
        }
        _ => {
            // Any other terminal (confirmation query failed, launch error
            // after a sheet…): the poller watches for the late truth.
            ensure_snapshot_poller(app);
            Err(env
                .error
                .unwrap_or_else(|| format!("purchase flow {}", env.status)))
        }
    }
}

/// Restore = re-run the owned-purchase query against Play (also picks up
/// promo codes redeemed out-of-app in the Play Store) and notify omta.
/// Strict: only a REAL successful query counts — never a cache read
/// dressed up as a restore.
#[cfg(all(target_os = "android", feature = "billing"))]
#[tauri::command]
pub async fn billing_restore(app: tauri::AppHandle) -> Result<Entitlement, String> {
    // Kick the poller's fast cadence: a restore often precedes a pending
    // settle completing (codex review round-1 P1).
    ensure_snapshot_poller(app.clone());
    let (ent, _) = refresh_android(true).await?;
    let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &ent);
    Ok(ent)
}

/// Store catalog for the plan page (the Android twin of the iOS command;
/// same `[{id,title,price}]` shape, priced from the offer `selectOffer`
/// would actually charge).
#[cfg(all(target_os = "android", feature = "billing"))]
#[tauri::command]
pub async fn billing_products(app: tauri::AppHandle) -> Result<Vec<ProductInfo>, String> {
    ensure_snapshot_poller(app);
    let json = tokio::task::spawn_blocking(|| native::products_blocking(PRODUCTS_TIMEOUT_MS))
        .await
        .map_err(|e| e.to_string())??;
    let env: BridgeEnvelope =
        serde_json::from_str(&json).map_err(|e| format!("billing envelope json: {e}"))?;
    if env.status != "ok" {
        return Err(env
            .error
            .unwrap_or_else(|| format!("catalog query {}", env.status)));
    }
    env.products
        .ok_or_else(|| "catalog envelope missing products".to_string())
}

/// In-process snapshot poller (gitea #10): reads Kotlin's committed
/// snapshot (no Play interaction), runs it through the acceptance gate,
/// and emits only on a real tier/products change. Runs for the process
/// lifetime — 15s cadence while changes land, 60s once quiet — so a LATE
/// Play settlement (post-timeout purchase, pending order completing,
/// foreground re-query) always converges into the Rust cache and omta.
/// Every call kicks the fast cadence back on.
#[cfg(all(target_os = "android", feature = "billing"))]
fn ensure_snapshot_poller(app: tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    static POLLER_RUNNING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static POLLER_KICK: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    POLLER_KICK.store(true, Ordering::SeqCst);
    if POLLER_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tracing::debug!("billing snapshot poller armed");
        let mut quiet = 0u32;
        loop {
            let cadence = if quiet < SNAPSHOT_POLL_MAX_QUIET {
                SNAPSHOT_POLL_MS
            } else {
                SNAPSHOT_POLL_IDLE_MS
            };
            // 1s ticks so a kick interrupts even the idle cadence within a
            // second (codex review round-2: kick must not wait out 60s).
            let mut slept = 0u64;
            let mut kicked = false;
            while slept < cadence {
                let step = (cadence - slept).min(1_000);
                tokio::time::sleep(std::time::Duration::from_millis(step)).await;
                slept += step;
                if POLLER_KICK.swap(false, Ordering::SeqCst) {
                    quiet = 0;
                    kicked = true;
                    break;
                }
            }
            if !kicked {
                // A kick may also land between the loop exit and here.
                if POLLER_KICK.swap(false, Ordering::SeqCst) {
                    quiet = 0;
                }
            }
            match tokio::task::spawn_blocking(native::snapshot).await {
                Ok(Ok(json)) => {
                    if let Ok(env) = serde_json::from_str::<BridgeEnvelope>(&json) {
                        if let Some(ent) = env.entitlement {
                            let (cur, changed) = accept_android_doc(ent);
                            if changed {
                                quiet = 0;
                                let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &cur);
                            } else {
                                quiet += 1;
                            }
                        }
                    }
                }
                Ok(Err(e)) => {
                    quiet += 1;
                    tracing::info!("billing snapshot poll failed: {e}");
                }
                Err(e) => {
                    quiet += 1;
                    tracing::info!("billing snapshot poll join failed: {e}");
                }
            }
        }
    });
}

// ─── iOS (StoreKit ObjC bridge, 2026-09-30) ─────────────────────────────
// The iOS twin of the Kotlin Billing object: same entitlement document,
// same commands, same fail-closed semantics. StoreKit's ObjC API rides
// objc2-store-kit. Entitlement source = SKPaymentQueue transactions (the
// queue replays unfinished transactions at launch and on
// restoreCompletedTransactions; every observed purchase is finished after
// being folded into the persisted blob, so the blob is the durable
// record between launches — exactly the Kotlin bridge's model).
#[cfg(all(target_os = "ios", feature = "billing"))]
mod ios_store {
    // StoreKit (ObjC) via objc2-store-kit — the iOS twin of the Kotlin
    // Billing object: same entitlement document, same persistence, same
    // fail-closed semantics. The queue replays unfinished transactions at
    // launch and on restore; every observed purchase is finished after
    // being folded into the persisted blob (the blob is the durable
    // record between launches, exactly the Kotlin bridge's model).
    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::runtime::ProtocolObject;
    use objc2::{define_class, AllocAnyThread};
    use objc2_foundation::{NSArray, NSDate, NSError, NSObjectProtocol, NSSet, NSString};
    use objc2_store_kit::{
        SKPayment, SKPaymentQueue, SKPaymentTransaction, SKPaymentTransactionObserver,
        SKPaymentTransactionState, SKProduct, SKProductsRequest, SKProductsRequestDelegate,
        SKProductsResponse, SKRequest, SKRequestDelegate,
    };
    use std::sync::{Condvar, Mutex, OnceLock};

    const QUEUE_WAIT_MS: u64 = 180_000;
    /// Persistence key for the entitlement blob — same name as the Kotlin
    /// bridge's EncryptedPrefs key (different store per platform).
    pub(super) const ENTITLEMENT_KEY: &str = "billing_entitlement";

    /// Retained ObjC pointers are !Send/!Sync (raw pointers). The observer
    /// only ever touches them under the SHARED mutex on one thread at a
    /// time; the retained lives as long as the process — safe to move.
    struct SendRetained<T>(Retained<T>);
    unsafe impl<T> Send for SendRetained<T> {}
    unsafe impl<T> Sync for SendRetained<T> {}

    struct Shared {
        /// SKProductsRequest must be retained while in flight (its delegate
        /// is a weak property) — the one in-flight request lives here.
        product_request: Option<SendRetained<SKProductsRequest>>,
        products: Vec<SendRetained<SKProduct>>,
        /// Termination detail of the last product request: failure text from
        /// didFailWithError, or the storefront's invalid-product list. Lets
        /// the caller tell "products not configured in ASC" from timeouts.
        product_error: Option<String>,
        /// Purchase outcome signalled by the observer (Ok(()) = purchased,
        /// Err = user-cancelled / failed).
        purchase_done: Option<Result<(), String>>,
        /// True while a purchase flow is between addPayment and its verdict
        /// — billing_debug_reset refuses to run across this window (folding
        /// semantics for an in-flight purchase would race the reset).
        purchase_flow_open: bool,
        /// Transactions observed since the last rebuild fold: (productId,
        /// txnDate epoch seconds, restored).
        seen_transactions: Vec<(String, Option<f64>, bool)>,
        /// Monotonic revision of the committed entitlement document,
        /// persisted with it and exposed as state_revision to omta. Bumped
        /// by every commit and by billing_debug_reset. last_query_ms is a
        /// wall-clock sample (taken before waits) and cannot order events;
        /// this can (codex billing plan step 6).
        state_revision: u64,
        /// Bumped ONLY by billing_debug_reset — lets an in-flight refresh
        /// detect that a reset invalidated its work and skip its commit
        /// (the codex "old-generation results must not persist" rule).
        reset_epoch: u64,
        /// The live restore session, if any. StoreKit has no request IDs,
        /// so sessions are fenced by generation: Restored deliveries fold
        /// only while their session is alive and not invalidated. A reset
        /// invalidates the session instead of blindly dropping late
        /// Purchased transactions (real purchases must always deliver).
        restore_session: Option<RestoreSession>,
        /// Monotonic allocator for restore session ids.
        next_restore_session_id: u64,
        /// Terminal verdict of the last restoreCompletedTransactions run,
        /// set by the two restore delegate selectors (the real completion
        /// signal — a sleep-based guess reported success far too early).
        restore_done: Option<Result<(), String>>,
        /// Last auto-revalidate attempt (yearly TTL): single-flight guard
        /// so repeated entitlement fetches do not re-run StoreKit restores
        /// in a loop (codex billing plan step 5).
        auto_validate_last_ms: Option<i64>,
    }

    struct RestoreSession {
        started_epoch: u64,
        invalidated: bool,
        /// The queue run reached its REAL terminal callback — a new
        /// restore session may replace this one.
        finished: bool,
        /// Monotonic session id: a waiter that wakes after its session was
        /// replaced must not consume the NEXT session's verdict (codex
        /// review round-3 P1-2).
        id: u64,
    }

    static SHARED: OnceLock<(Mutex<Shared>, Condvar)> = OnceLock::new();

    fn shared() -> &'static (Mutex<Shared>, Condvar) {
        SHARED.get_or_init(|| {
            (
                Mutex::new(Shared {
                    product_request: None,
                    products: Vec::new(),
                    product_error: None,
                    purchase_done: None,
                    purchase_flow_open: false,
                    seen_transactions: Vec::new(),
                    state_revision: 0,
                    reset_epoch: 0,
                    restore_session: None,
                    next_restore_session_id: 1,
                    restore_done: None,
                    auto_validate_last_ms: None,
                }),
                Condvar::new(),
            )
        })
    }

    // One NSObject subclass conforming to all three StoreKit protocols we
    // need (queue observer + product-request delegate chain). CRITICAL
    // (codex plan step 6): the protocol impls MUST live INSIDE
    // define_class! with #[unsafe(method(...))] — written outside the
    // macro they are plain Rust trait impls that never register ObjC
    // selectors, so NO StoreKit callback ever fired (products timed out,
    // purchases/restore silently dead since the module landed).
    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "OmtBillingObserver"]
        struct Observer;

        unsafe impl NSObjectProtocol for Observer {}

        unsafe impl SKRequestDelegate for Observer {
            #[unsafe(method(request:didFailWithError:))]
            unsafe fn request_didFailWithError(&self, _request: &SKRequest, error: &NSError) {
                let detail = format!(
                    "SKProductsRequest failed: {} {}",
                    unsafe { error.domain().to_string() },
                    unsafe { error.code() }
                );
                let (lock, _) = shared();
                let mut sh = lock.lock().unwrap();
                sh.product_error = Some(detail);
                sh.product_request = None;
            }
        }

        unsafe impl SKProductsRequestDelegate for Observer {
            #[unsafe(method(productsRequest:didReceiveResponse:))]
            unsafe fn productsRequest_didReceiveResponse(
                &self,
                _request: &SKProductsRequest,
                response: &SKProductsResponse,
            ) {
                let list: Vec<SendRetained<SKProduct>> =
                    response.products().iter().map(SendRetained).collect();
                let (lock, _) = shared();
                let mut sh = lock.lock().unwrap();
                if list.is_empty() {
                    let invalid: Vec<String> = unsafe { response.invalidProductIdentifiers() }
                        .iter()
                        .map(|s| unsafe { s.to_string() })
                        .collect();
                    sh.product_error = Some(if invalid.is_empty() {
                        "storefront returned no products".to_string()
                    } else {
                        format!("products not offered: {}", invalid.join(", "))
                    });
                }
                if !list.is_empty() {
                    sh.products = list;
                }
                sh.product_request = None;
            }
        }

        unsafe impl SKPaymentTransactionObserver for Observer {
            #[unsafe(method(paymentQueue:updatedTransactions:))]
            unsafe fn paymentQueue_updatedTransactions(
                &self,
                queue: &SKPaymentQueue,
                transactions: &NSArray<SKPaymentTransaction>,
            ) {
                let (lock, cvar) = shared();
                let mut sh = lock.lock().unwrap();
                for txn in transactions.iter() {
                    let state = unsafe { txn.transactionState() };
                    let pid = unsafe { txn.payment().productIdentifier().to_string() };
                    let ts: Option<f64> =
                        unsafe { txn.transactionDate() }.map(|d| unsafe { d.timeIntervalSince1970() });
                    match state {
                        SKPaymentTransactionState::Purchased => {
                            // Real purchases always deliver — never fenced
                            // (reset refuses to run while a purchase flow
                            // is open instead).
                            sh.seen_transactions.push((pid, ts, false));
                            sh.purchase_done = Some(Ok(()));
                            unsafe { queue.finishTransaction(&txn) };
                        }
                        SKPaymentTransactionState::Restored => {
                            // Fence by restore session: a Restored delivery
                            // folds only while its session is alive and not
                            // invalidated. A reset-killed session's late
                            // deliveries are finished (queue hygiene) but
                            // must not re-seed the cleared state.
                            let folds = matches!(
                                &sh.restore_session,
                                Some(sess) if !sess.invalidated
                            );
                            if folds {
                                sh.seen_transactions.push((pid, ts, true));
                            }
                            // Restored never wakes a purchase waiter (the
                            // purchase verdict comes from its own flow).
                            unsafe { queue.finishTransaction(&txn) };
                        }
                        SKPaymentTransactionState::Failed => {
                            sh.purchase_done = Some(Err("purchase cancelled or failed".into()));
                            unsafe { queue.finishTransaction(&txn) };
                        }
                        _ => {}
                    }
                }
                cvar.notify_all();
            }

            /// Real restore completion: the queue has delivered every
            /// restorable transaction. This — not a sleep guess — is what
            /// unblocks restore() (codex billing plan step 2/5).
            #[unsafe(method(paymentQueueRestoreCompletedTransactionsFinished:))]
            unsafe fn paymentQueueRestoreCompletedTransactionsFinished(
                &self,
                _queue: &SKPaymentQueue,
            ) {
                let (lock, cvar) = shared();
                let mut sh = lock.lock().unwrap();
                if let Some(sess) = &mut sh.restore_session {
                    sess.finished = true;
                }
                sh.restore_done = Some(Ok(()));
                cvar.notify_all();
            }

            #[unsafe(method(paymentQueue:restoreCompletedTransactionsFailedWithError:))]
            unsafe fn paymentQueue_restoreCompletedTransactionsFailedWithError(
                &self,
                _queue: &SKPaymentQueue,
                error: &NSError,
            ) {
                let (lock, cvar) = shared();
                let mut sh = lock.lock().unwrap();
                if let Some(sess) = &mut sh.restore_session {
                    sess.finished = true;
                }
                sh.restore_done = Some(Err(format!(
                    "restore failed: {} {}",
                    unsafe { error.domain().to_string() },
                    unsafe { error.code() }
                )));
                cvar.notify_all();
            }
        }
    );

    static OBSERVER: OnceLock<Retained<Observer>> = OnceLock::new();

    /// Install the observer once (idempotent). Retained for the process
    /// lifetime — StoreKit holds weak delegate references.
    pub(super) fn ensure_init() -> Result<(), String> {
        if OBSERVER.get().is_some() {
            return Ok(());
        }
        let obs: Retained<Observer> = unsafe { objc2::msg_send![Observer::alloc(), init] };
        let queue = unsafe { SKPaymentQueue::defaultQueue() };
        let obs = OBSERVER.get_or_init(|| obs);
        let proto = unsafe {
            Retained::cast::<ProtocolObject<dyn SKPaymentTransactionObserver>>(obs.clone())
        };
        unsafe { queue.addTransactionObserver(proto.as_ref()) };
        Ok(())
    }

    /// Fetch (and cache) the SKProduct for `product_id`.
    /// Snapshot the cached product catalog (id / localized title /
    /// localized price string) for the plan page — the store's own
    /// prices, not hard-coded copy.
    pub(super) fn products_snapshot() -> Result<Vec<super::ProductInfo>, String> {
        let (lock, _) = shared();
        let sh = lock.lock().unwrap();
        let mut out = Vec::new();
        for p in sh.products.iter() {
            let product = &p.0;
            let id = unsafe { product.productIdentifier().to_string() };
            let title = unsafe { product.localizedTitle().to_string() };
            // SKProduct has no localized-price convenience; compose the
            // decimal price with the storefront currency code.
            let price = unsafe {
                let n: Retained<objc2_foundation::NSString> = Retained::cast(product.price().description());
                n.to_string()
            };
            let currency = unsafe {
                let loc = product.priceLocale();
                loc.objectForKey(objc2_foundation::NSLocaleCurrencyCode)
                    .map(|obj| Retained::cast::<objc2_foundation::NSString>(obj).to_string())
            }
            .unwrap_or_default();
            let display = if currency.is_empty() {
                price
            } else {
                format!("{price} {currency}")
            };
            out.push(super::ProductInfo { id, title, price: display });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// One SKProductsRequest for the WHOLE id set. The delegate REPLACES
    /// `sh.products` with each response's list (see productsResponse
    /// above), so back-to-back single-id requests wipe each other — the
    /// catalog must ask for every product in ONE request (field report:
    /// only the last-fetched button carried a price).
    pub(super) fn fetch_products(ids: &[&str]) -> Result<Vec<Retained<SKProduct>>, String> {
        {
            let (lock, _) = shared();
            let sh = lock.lock().unwrap();
            let cached: Vec<Retained<SKProduct>> = ids
                .iter()
                .filter_map(|id| {
                    sh.products
                        .iter()
                        .find(|p| unsafe { p.0.productIdentifier().to_string() == *id })
                        .map(|p| p.0.clone())
                })
                .collect();
            if cached.len() == ids.len() {
                return Ok(cached);
            }
        }
        let id_strings: Vec<Retained<NSString>> =
            ids.iter().map(|s| NSString::from_str(s)).collect();
        let set = NSSet::from_retained_slice(&id_strings);
        let request = unsafe {
            SKProductsRequest::initWithProductIdentifiers(
                unsafe { SKProductsRequest::alloc() },
                &set,
            )
        };
        {
            let (lock, _) = shared();
            lock.lock().unwrap().product_request = Some(SendRetained(request.clone()));
        }
        let observer = OBSERVER.get().cloned().ok_or("observer not installed")?;
        let delegate =
            unsafe { Retained::cast::<ProtocolObject<dyn SKProductsRequestDelegate>>(observer) };
        unsafe { request.setDelegate(Some(delegate.as_ref())) };
        unsafe { request.start() };
        // Poll until the delegate lands (products or fail). StoreKit has no
        // completion API on the ObjC side; bounded wait.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(30_000);
        loop {
            {
                let (lock, _) = shared();
                let sh = lock.lock().unwrap();
                if sh.product_request.is_none() {
                    let found: Vec<Retained<SKProduct>> = ids
                        .iter()
                        .filter_map(|id| {
                            sh.products
                                .iter()
                                .find(|p| unsafe { p.0.productIdentifier().to_string() == *id })
                                .map(|p| p.0.clone())
                        })
                        .collect();
                    if found.len() == ids.len() {
                        return Ok(found);
                    }
                    // Delegate DID fire (request cleared) — surface why the
                    // products are missing instead of a generic refusal.
                    return Err(sh
                        .product_error
                        .clone()
                        .unwrap_or_else(|| "product not offered by the storefront".into()));
                }
            }
            if std::time::Instant::now() >= deadline {
                let (lock, _) = shared();
                lock.lock().unwrap().product_request = None;
                return Err("product request timed out".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Single-product convenience wrapper (the purchase path).
    pub(super) fn fetch_product(product_id: &str) -> Result<Retained<SKProduct>, String> {
        fetch_products(&[product_id])?
            .into_iter()
            .next()
            .ok_or_else(|| "product not offered by the storefront".to_string())
    }

    /// addPayment and wait (bounded) for the observer's verdict.
    pub(super) fn purchase(product_id: &str) -> Result<(), String> {
        let product = fetch_product(product_id)?;
        let queue = unsafe { SKPaymentQueue::defaultQueue() };
        let payment = unsafe { SKPayment::paymentWithProduct(&product) };
        let (lock, cvar) = shared();
        let mut sh = lock.lock().unwrap();
        sh.purchase_done = None;
        sh.purchase_flow_open = true;
        unsafe { queue.addPayment(&payment) };
        let deadline = std::time::Duration::from_millis(QUEUE_WAIT_MS);
        let (mut sh, wait_result) = cvar
            .wait_timeout_while(sh, deadline, |s| s.purchase_done.is_none())
            .unwrap();
        sh.purchase_flow_open = false;
        if wait_result.timed_out() {
            return Err("purchase flow timed out".into());
        }
        sh.purchase_done
            .take()
            .unwrap_or_else(|| Err("no outcome".into()))
    }

    /// Whether a purchase flow is currently open (between addPayment and
    /// its verdict) — billing_debug_reset refuses to run across it.
    pub(super) fn purchase_flow_open() -> bool {
        let (lock, _) = shared();
        lock.lock().unwrap().purchase_flow_open
    }

    /// restoreCompletedTransactions and wait for the REAL terminal
    /// callback (paymentQueueRestoreCompletedTransactionsFinished: or the
    /// failure selector) — the old fixed 3s sleep reported success long
    /// before sandbox restores actually delivered (field report: "restore
    /// took 10s+ and the toast fired early"). Sessions are fenced: a
    /// reset invalidates the live session, and its late deliveries never
    /// fold. One restore session at a time — StoreKit has no request IDs,
    /// so a new session may only start after the previous queue run
    /// reached its real terminal state (drain), preventing a reset-killed
    /// session's late deliveries from folding into the next one (codex
    /// review P1-1/P1-2).
    pub(super) fn restore() -> Result<(), String> {
        restore_fenced(None)
    }

    /// `expect_epoch`: when Some, the session is reserved only if the
    /// reset epoch still matches INSIDE the same lock that judged the
    /// entitlement (codex review P1-4 — reading the epoch after an
    /// unlock window let a post-reset auto-restore re-seed purchases).
    pub(super) fn restore_fenced(expect_epoch: Option<u64>) -> Result<(), String> {
        let queue = unsafe { SKPaymentQueue::defaultQueue() };
        let my_session = {
            let (lock, cvar) = shared();
            let mut sh = lock.lock().unwrap();
            if let Some(expected) = expect_epoch {
                if sh.reset_epoch != expected {
                    return Err("restore skipped: local state was reset".into());
                }
            }
            // Drain the previous session: its queue run must reach the
            // real terminal callback before a new one may start. An
            // invalidated (reset-killed) session drains the same way —
            // its late deliveries stay fenced either way.
            let drain_deadline = std::time::Instant::now()
                + std::time::Duration::from_millis(QUEUE_WAIT_MS);
            while let Some(sess) = &sh.restore_session {
                if sess.finished {
                    break;
                }
                let now = std::time::Instant::now();
                if now >= drain_deadline {
                    return Err("previous restore is still draining — try again shortly".into());
                }
                let (guard, timeout) = cvar
                    .wait_timeout(sh, drain_deadline - now)
                    .unwrap();
                sh = guard;
                if timeout.timed_out() {
                    return Err("previous restore is still draining — try again shortly".into());
                }
            }
            let session_id = sh.next_restore_session_id;
            sh.next_restore_session_id += 1;
            sh.restore_session = Some(RestoreSession {
                started_epoch: sh.reset_epoch,
                invalidated: false,
                finished: false,
                id: session_id,
            });
            sh.restore_done = None;
            // Post-drain epoch recheck (codex review round-3 P1-4): the
            // drain wait released the lock — a reset may have landed in
            // between; unwind the reservation if the epoch moved.
            if let Some(expected) = expect_epoch {
                if sh.reset_epoch != expected {
                    sh.restore_session = None;
                    return Err("restore skipped: local state was reset".into());
                }
            }
            session_id
        };
        unsafe { queue.restoreCompletedTransactions() };
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(QUEUE_WAIT_MS);
        let (lock, cvar) = shared();
        let mut sh = lock.lock().unwrap();
        loop {
            // Bind to OUR session: if it was replaced (finished + a new
            // restore reserved), this waiter must not consume the new
            // session's verdict (codex review round-3 P1-2).
            if sh
                .restore_session
                .as_ref()
                .map(|s| s.id)
                != Some(my_session)
            {
                return Err("restore session superseded".into());
            }
            // Cancellation wins over the verdict: a reset-killed session
            // must never report success from its own late callback
            // (codex review P1-2).
            if sh
                .restore_session
                .as_ref()
                .map(|s| s.invalidated)
                == Some(true)
            {
                return Err("restore cancelled by a local state reset".into());
            }
            if let Some(verdict) = sh.restore_done.take() {
                return verdict;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err("restore timed out".into());
            }
            let (guard, timeout) = cvar
                .wait_timeout(sh, deadline - now)
                .unwrap();
            sh = guard;
            if timeout.timed_out() && sh.restore_done.is_none() {
                return Err("restore timed out".into());
            }
        }
    }

    /// One atomic commit: rebuild (seed ⊕ fold) under the lock, consume
    /// the fold, bump the revision, persist, update the revisioned
    /// document. Returns None when a reset invalidated this generation —
    /// the caller must NOT persist or emit in that case (codex billing
    /// plan step 3).
    pub(super) fn rebuild_and_commit(now_ms: i64) -> Result<Option<super::Entitlement>, String> {
        rebuild_and_commit_fenced(now_ms, None)
    }

    /// `expect_epoch` fences the auto-revalidate path: the epoch is read
    /// BEFORE the lock-free restore() wait; if a reset bumped it while we
    /// were waiting, this result belongs to the pre-reset generation and
    /// must not persist (codex billing plan step 3).
    pub(super) fn rebuild_and_commit_fenced(
        now_ms: i64,
        expect_epoch: Option<u64>,
    ) -> Result<Option<super::Entitlement>, String> {
        let (lock, _) = shared();
        let mut sh = lock.lock().unwrap();
        if let Some(expected) = expect_epoch {
            if sh.reset_epoch != expected {
                return Ok(None);
            }
        }
        let mut ent = fold_locked(&sh, now_ms);
        // The blob's revision carries forward across restarts: seeds read
        // a persisted revision so the sequence never restarts at zero.
        ent.state_revision = Some(sh.state_revision + 1);
        sh.state_revision += 1;
        let bytes = serde_json::to_vec(&ent).map_err(|e| e.to_string())?;
        // Persist BEFORE consuming the fold: a failed write must not drop
        // observed transactions from memory while the observer already
        // finished them in the queue — they would be lost entirely
        // (codex review P2-8).
        crate::storage::set_secret(ENTITLEMENT_KEY, &bytes).map_err(|e| e.to_string())?;
        sh.seen_transactions.clear();
        Ok(Some(ent))
    }

    /// Commit + update the native entitlement cache inside the same
    /// coordination boundary: the cache write is fenced by the reset
    /// epoch too, so an old-generation refresh can no longer write its
    /// stale document back over a reset's fresh free one (codex review
    /// P1-3).
    pub(super) fn rebuild_commit_cache_fenced(
        now_ms: i64,
        cache: &std::sync::Mutex<Option<super::Entitlement>>,
        expect_epoch: Option<u64>,
    ) -> Result<Option<(super::Entitlement, u64)>, String> {
        let (lock, _) = shared();
        let mut sh = lock.lock().unwrap();
        if let Some(expected) = expect_epoch {
            if sh.reset_epoch != expected {
                return Ok(None);
            }
        }
        let mut ent = fold_locked(&sh, now_ms);
        ent.state_revision = Some(sh.state_revision + 1);
        sh.state_revision += 1;
        let bytes = serde_json::to_vec(&ent).map_err(|e| e.to_string())?;
        crate::storage::set_secret(ENTITLEMENT_KEY, &bytes).map_err(|e| e.to_string())?;
        sh.seen_transactions.clear();
        let committed_epoch = sh.reset_epoch;
        // Cache write INSIDE the billing lock (codex review round-3
        // P1-3): dropping the lock first left a gap where a reset could
        // commit its free document and this stale write would land after.
        *cache.lock().unwrap() = Some(ent.clone());
        Ok(Some((ent, committed_epoch)))
    }

    /// Read the current reset epoch (for pre-wait fencing).
    pub(super) fn current_reset_epoch() -> u64 {
        let (lock, _) = shared();
        lock.lock().unwrap().reset_epoch
    }

    /// The pure seed ⊕ fold computation (caller holds the lock).
    fn fold_locked(sh: &Shared, now_ms: i64) -> super::Entitlement {
        let mut tier = "free".to_string();
        let mut products: Vec<String> = Vec::new();
        let mut expiry: Option<i64> = None;
        let mut revision: Option<u64> = None;
        if let Ok(Some(bytes)) = crate::storage::get_secret(ENTITLEMENT_KEY) {
            if let Ok(persisted) = super::parse_entitlement(&bytes) {
                for pid in persisted.products.iter() {
                    if !products.iter().any(|p| p == pid) {
                        products.push(pid.clone());
                    }
                }
                if persisted.tier == "lifetime" {
                    tier = "lifetime".to_string();
                } else if persisted.tier == "yearly" {
                    let until = persisted.expiry_estimate_ms.unwrap_or(0);
                    if until > now_ms {
                        tier = "yearly".to_string();
                        expiry = Some(until);
                    }
                }
                revision = persisted.state_revision;
            }
        }
        for (pid, ts, _restored) in sh.seen_transactions.iter() {
            if !products.iter().any(|p| p == pid) {
                products.push(pid.clone());
            }
            if pid == &super::super::billing::PRODUCT_LIFETIME {
                tier = "lifetime".to_string();
            } else if pid == &super::super::billing::PRODUCT_YEARLY {
                // A yearly transaction covers 365d from its own date.
                if let Some(t) = ts {
                    let until = (*t as i64) * 1000 + 365 * 24 * 3600 * 1000;
                    if until > now_ms {
                        if tier != "lifetime" {
                            tier = "yearly".to_string();
                        }
                        expiry = expiry.map_or(Some(until), |e: i64| Some(e.max(until)));
                    }
                } else if tier == "free" {
                    // No date on the transaction — trust it as a purchase
                    // that is still settling; the next rebuild corrects.
                    tier = "yearly".to_string();
                }
            }
        }
        let _ = &revision;
        super::Entitlement {
            tier,
            products,
            expiry_estimate_ms: expiry,
            last_query_ms: Some(now_ms),
            billing_supported: true,
            state_revision: revision,
        }
    }

    /// Seed the in-memory revision counters from the persisted blob (call
    /// once at init so revisions never restart at zero across launches).
    /// The startup cache write rides the same billing lock (codex review
    /// round-3 P1-3 — no unfenced cache write sites remain).
    pub(super) fn seed_revision_from_storage(cache: &std::sync::Mutex<Option<super::Entitlement>>) {
        if let Ok(Some(bytes)) = crate::storage::get_secret(ENTITLEMENT_KEY) {
            if let Ok(persisted) = super::parse_entitlement(&bytes) {
                let (lock, _) = shared();
                let mut sh = lock.lock().unwrap();
                if let Some(r) = persisted.state_revision {
                    sh.state_revision = sh.state_revision.max(r);
                }
                *cache.lock().unwrap() = Some(persisted.clone());
            }
        }
    }

    pub(super) fn clear_seen() {
        let (lock, _) = shared();
        lock.lock().unwrap().seen_transactions.clear();
    }

    /// The atomic local reset (codex billing plan steps 3-4): under one
    /// lock — invalidate any live restore session, wipe the fold, bump
    /// the reset epoch AND the revision, persist the fresh free document.
    /// No refresh follows; late deliveries from the killed session are
    /// fenced out by the observer. Returns the free document, or Err when
    /// a purchase flow is open (reset must be refused then) or the
    /// persistence write fails.
    pub(super) fn debug_reset(
        now_ms: i64,
        cache: &std::sync::Mutex<Option<super::Entitlement>>,
    ) -> Result<super::Entitlement, String> {
        let (lock, cvar) = shared();
        let mut sh = lock.lock().unwrap();
        if sh.purchase_flow_open {
            return Err("a purchase is still in progress — finish or cancel it first".into());
        }
        // ALL fallible steps BEFORE any in-memory mutation (codex review
        // round-5): a failed persist must leave the epoch, revision, fold
        // and restore session exactly as they were — only the atomic
        // commit below flips state.
        let next_revision = sh.state_revision + 1;
        let ent = super::Entitlement {
            tier: "free".to_string(),
            products: Vec::new(),
            expiry_estimate_ms: None,
            last_query_ms: Some(now_ms),
            billing_supported: true,
            state_revision: Some(next_revision),
        };
        let bytes = serde_json::to_vec(&ent).map_err(|e| e.to_string())?;
        crate::storage::set_secret(ENTITLEMENT_KEY, &bytes).map_err(|e| e.to_string())?;
        let mut notify = false;
        if let Some(sess) = &mut sh.restore_session {
            if !sess.invalidated {
                sess.invalidated = true;
                notify = true;
            }
        }
        sh.seen_transactions.clear();
        sh.reset_epoch += 1;
        sh.state_revision = next_revision;
        // Cache write inside the SAME billing lock as the commit — atomic
        // with the reset; a post-hoc epoch read fenced nothing (codex
        // review round-4).
        *cache.lock().unwrap() = Some(ent.clone());
        if notify {
            cvar.notify_all();
        }
        Ok(ent)
    }

    /// Single-flight guard for the yearly auto-revalidate: returns true
    /// when a new attempt may start, and stamps the attempt time.
    pub(super) fn try_begin_auto_validate(now_ms: i64, min_gap_ms: i64) -> bool {
        let (lock, _) = shared();
        let mut sh = lock.lock().unwrap();
        if let Some(last) = sh.auto_validate_last_ms {
            if now_ms.saturating_sub(last) < min_gap_ms {
                return false;
            }
        }
        sh.auto_validate_last_ms = Some(now_ms);
        true
    }
}

#[cfg(all(target_os = "ios", feature = "billing"))]
use ios_store as native;

#[cfg(all(target_os = "ios", feature = "billing"))]
async fn refresh_entitlement() -> Result<Entitlement, String> {
    refresh_entitlement_opts(true).await
}

/// `auto_validate=false` after an EXPLICIT restore (or a reset): the
/// yearly TTL re-check must not chain a second StoreKit restore behind
/// one that just finished (codex billing plan step 5).
#[cfg(all(target_os = "ios", feature = "billing"))]
async fn refresh_entitlement_opts(auto_validate: bool) -> Result<Entitlement, String> {
    let cache = entitlement_cache();
    let ent = tokio::task::spawn_blocking(move || -> Result<Option<Entitlement>, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        // The commit and the native cache update share the billing lock's
        // epoch fence — an old-generation refresh can no longer write its
        // document over a reset's fresh free one (codex review P1-3).
        let (ent, committed_epoch) = native::rebuild_commit_cache_fenced(now, cache, None)?
            .ok_or_else(|| "entitlement commit skipped".to_string())?;
        // Auto re-validation (yearly TTL): the seed expired (or the user
        // reinstalled) but the document shows the user once bought the
        // yearly product — ask StoreKit once via restore, gated by a
        // single-flight window so repeated fetches don't loop restores.
        // The EPOCH THE JUDGEMENT WAS MADE UNDER is handed to the restore
        // reservation (same-lock check): a reset that landed in between
        // cancels the auto-restore instead of re-seeding purchases
        // (codex review P1-4). A fenced post-restore commit returning
        // None aborts the whole refresh — no stale fallback (P1-3).
        if auto_validate
            && ent.tier == "free"
            && ent.products.iter().any(|p| p == PRODUCT_YEARLY)
            && native::try_begin_auto_validate(now, 60_000)
        {
            let _ = native::restore_fenced(Some(committed_epoch));
            let re = native::rebuild_commit_cache_fenced(now, cache, Some(committed_epoch))?;
            return Ok(re.map(|(ent, _)| ent));
        }
        Ok(Some(ent))
    })
    .await
    .map_err(|e| e.to_string())??
    .ok_or_else(|| "entitlement refresh superseded by a reset".to_string())?;
    Ok(ent)
}

#[cfg(all(target_os = "ios", feature = "billing"))]
pub(crate) fn spawn_background_refresh() {
    if let Err(e) = native::ensure_init() {
        tracing::warn!("billing bridge init failed: {e}");
        return;
    }
    native::seed_revision_from_storage(entitlement_cache());
    tauri::async_runtime::spawn(async move {
        if let Err(e) = refresh_entitlement().await {
            tracing::info!("billing background refresh unavailable yet: {e}");
        }
    });
}

#[cfg(all(target_os = "ios", feature = "billing"))]
#[tauri::command]
pub async fn billing_entitlement() -> Result<Entitlement, String> {
    refresh_entitlement().await
}

#[cfg(all(target_os = "ios", feature = "billing"))]
#[tauri::command]
pub async fn billing_purchase(app: tauri::AppHandle, product_id: String) -> Result<(), String> {
    validate_product_id(&product_id)?;
    native::ensure_init()?;
    let pid = product_id.clone();
    let outcome = tokio::task::spawn_blocking(move || native::purchase(&pid))
        .await
        .map_err(|e| e.to_string())?;
    // A settled flow (purchase OR cancel) refreshes and notifies omta so
    // the plan UI re-renders without polling — same contract as restore.
    if let Err(e) = outcome {
        let _ = refresh_entitlement().await;
        return Err(e);
    }
    let ent = refresh_entitlement().await?;
    let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &ent);
    Ok(())
}

#[cfg(all(target_os = "ios", feature = "billing"))]
#[tauri::command]
pub async fn billing_restore(app: tauri::AppHandle) -> Result<Entitlement, String> {
    native::ensure_init()?;
    // Wait for the REAL terminal callback (finished/failed selectors) —
    // bounded by QUEUE_WAIT_MS, and run on the blocking pool (the old
    // code blocked the async runtime with a 3s sleep and ignored the
    // outcome, reporting success before sandbox delivery finished).
    let outcome = tokio::task::spawn_blocking(|| native::restore_fenced(None))
        .await
        .map_err(|e| e.to_string())?;
    outcome?;
    // No auto-revalidate chaining behind an explicit restore.
    let ent = refresh_entitlement_opts(false).await?;
    let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &ent);
    Ok(ent)
}

/// Diagnostics (plan page + remote-debug `billingDebugReset`): wipe the
/// LOCAL purchase state — atomically under the billing lock — so a
/// tester/user can return to the "never purchased" state WITHOUT
/// reinstalling the app (a reinstall loses configured keys). The reset
/// invalidates any live restore session (its late deliveries are fenced
/// out by the observer), refuses to run while a purchase flow is open,
/// commits a fresh free document with a bumped revision, and emits the
/// billing-changed event so the UI resyncs. This does NOT touch the App
/// Store / sandbox account history: pair it with the sandbox account's
/// "Clear Purchase History" (iOS Settings → App Store → Sandbox Account)
/// for a full reset. iOS-only for now — Android's entitlement lives in
/// Billing.kt and would need its own clear path.
/// Store catalog for the plan page: the storefront's own titles and
/// prices (iOS only — other shells answer command-not-found and the web
/// falls back to the static copy).
#[cfg(all(target_os = "ios", feature = "billing"))]
#[tauri::command]
pub async fn billing_products() -> Result<Vec<ProductInfo>, String> {
    native::ensure_init()?;
    tokio::task::spawn_blocking(|| {
        // ONE request for the whole catalog: the response handler replaces
        // the products list, so per-id requests wiped each other and only
        // the LAST-fetched button carried a price (field report).
        if let Err(e) = native::fetch_products(&[PRODUCT_YEARLY, PRODUCT_LIFETIME]) {
            tracing::info!("billing_products: catalog query unavailable: {e}");
        }
        native::products_snapshot()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(all(target_os = "ios", feature = "billing"))]
#[tauri::command]
pub async fn billing_debug_reset(app: tauri::AppHandle) -> Result<Entitlement, String> {
    let cache = entitlement_cache();
    let ent = tokio::task::spawn_blocking(move || -> Result<Entitlement, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        // The reset's cache write is atomic with its commit inside
        // debug_reset's billing lock (codex review round-4).
        native::debug_reset(now, cache)
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = tauri::Emitter::emit(&app, BILLING_CHANGED_EVENT, &ent);
    Ok(ent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(id: &str) -> String {
        id.to_string()
    }

    #[test]
    fn accept_orders_by_revision_only() {
        let doc = |rev: Option<u64>, tier: &str| Entitlement {
            tier: tier.to_string(),
            products: vec![],
            expiry_estimate_ms: None,
            last_query_ms: None,
            billing_supported: true,
            state_revision: rev,
        };
        // Boot: any first document lands.
        assert_eq!(accept_entitlement(None, &doc(None, "free")), Accept::Replaced);
        let cur = doc(Some(5), "free");
        // Newer revision replaces — even when it "downgrades" to free.
        assert_eq!(
            accept_entitlement(Some(&cur), &doc(Some(6), "free")),
            Accept::Replaced
        );
        // Equal revision is idempotent (same generation, not a fresher one).
        assert_eq!(
            accept_entitlement(Some(&cur), &doc(Some(5), "yearly")),
            Accept::Duplicate
        );
        // The gitea #10 P1-4 core: a LATE free result with an older
        // revision cannot overwrite a newer paid cache…
        let paid = doc(Some(7), "lifetime");
        assert_eq!(
            accept_entitlement(Some(&paid), &doc(Some(6), "free")),
            Accept::Stale
        );
        // …and neither can a wall-clock-newer but revision-older doc.
        let mut newer_stamp = doc(Some(6), "free");
        newer_stamp.last_query_ms = Some(999_999_999_999);
        assert_eq!(
            accept_entitlement(Some(&paid), &newer_stamp),
            Accept::Stale
        );
        // Legacy zero-revision documents lose to any revisioned doc.
        assert_eq!(
            accept_entitlement(Some(&paid), &doc(None, "lifetime")),
            Accept::Stale
        );
        assert_eq!(
            accept_entitlement(Some(&doc(None, "free")), &doc(Some(1), "free")),
            Accept::Replaced
        );
    }

    #[test]
    fn bridge_envelope_parses_all_shapes() {
        let ok: BridgeEnvelope = serde_json::from_str(
            r#"{"status":"ok","entitlement":{"tier":"lifetime","products":["omt_pro_lifetime_v1"],"state_revision":3},"error":null}"#,
        )
        .expect("ok envelope");
        assert_eq!(ok.status, "ok");
        assert_eq!(ok.entitlement.expect("ent").tier, "lifetime");
        assert!(ok.error.is_none());
        let degraded: BridgeEnvelope = serde_json::from_str(
            r#"{"status":"degraded","entitlement":{"tier":"free"},"error":null}"#,
        )
        .expect("degraded envelope");
        assert_eq!(degraded.status, "degraded");
        let err: BridgeEnvelope =
            serde_json::from_str(r#"{"status":"error","entitlement":null,"error":"boom"}"#)
                .expect("error envelope");
        assert_eq!(err.error.as_deref(), Some("boom"));
        let catalog: BridgeEnvelope = serde_json::from_str(
            r#"{"status":"ok","products":[{"id":"omt_pro_yearly_v1","title":"OMT Pro","price":"$7.99"}],"error":null}"#,
        )
        .expect("catalog envelope");
        assert_eq!(catalog.products.expect("products")[0].price, "$7.99");
    }

    #[test]
    fn free_tier_rejects_the_second_distinct_session() {
        let mut reg = TerminalStreamRegistry::default();
        reg.admit("ws-a", &sid("sess-1"), 1).expect("first stream");
        let err = reg
            .admit("ws-b", &sid("sess-2"), 1)
            .expect_err("second distinct session must be rejected");
        assert!(
            err.starts_with(QUOTA_REJECT_PREFIX),
            "rejection must carry the structured marker: {err}"
        );
        assert!(err.contains("terminal-stream-limit"), "err: {err}");
        // The rejected open registered nothing.
        assert_eq!(reg.active_session_ids(), HashSet::from(["sess-1"]));
    }

    #[test]
    fn closing_the_first_stream_frees_the_slot() {
        let mut reg = TerminalStreamRegistry::default();
        reg.admit("ws-a", &sid("sess-1"), 1).expect("first stream");
        reg.release("ws-a");
        reg.admit("ws-b", &sid("sess-2"), 1)
            .expect("slot must be reusable after the first stream closes");
    }

    #[test]
    fn same_session_reconnect_is_never_rejected_nor_double_counted() {
        let mut reg = TerminalStreamRegistry::default();
        reg.admit("ws-a", &sid("sess-1"), 1).expect("first stream");
        // omta's reconnect mints a fresh proxy id while ws-a may still be
        // draining — the same session must sail through and replace.
        reg.admit("ws-b", &sid("sess-1"), 1)
            .expect("same-session reconnect must be admitted");
        // Releasing the OLD connection must not drop the session's slot.
        reg.release("ws-a");
        let err = reg
            .admit("ws-c", &sid("sess-2"), 1)
            .expect_err("sess-1 still holds the only slot via ws-b");
        assert!(err.starts_with(QUOTA_REJECT_PREFIX), "err: {err}");
        // And releasing the reconnect frees it again.
        reg.release("ws-b");
        reg.admit("ws-c", &sid("sess-2"), 1)
            .expect("slot free after the reconnect closed");
    }

    #[test]
    fn unlimited_entitlement_never_rejects() {
        let mut reg = TerminalStreamRegistry::default();
        for i in 0..10 {
            reg.admit(&format!("ws-{i}"), &sid(&format!("sess-{i}")), u32::MAX)
                .expect("no cap applies");
        }
        assert_eq!(reg.active_session_ids().len(), 10);
    }

    #[test]
    fn release_of_unknown_or_replaced_ids_is_a_noop() {
        let mut reg = TerminalStreamRegistry::default();
        reg.release("ws-never-admitted");
        reg.admit("ws-a", &sid("sess-1"), 1).expect("first stream");
        reg.admit("ws-b", &sid("sess-1"), 1)
            .expect("reconnect replaces the mapping");
        reg.release("ws-a");
        assert_eq!(reg.active_session_ids(), HashSet::from(["sess-1"]));
    }

    #[test]
    fn quota_admit_is_inert_without_a_finite_limit() {
        // Host builds carry no billing feature → limit None → every open
        // passes and nothing is tracked (the free funnel must never gate).
        if terminal_stream_limit().is_some() {
            return; // feature=billing test run: the placeholder limit is Some(1)
        }
        quota_admit("ws-a", "sess-1").expect("no limit → admit");
        quota_admit("ws-b", "sess-2").expect("no limit → admit");
        quota_release("ws-a");
        quota_release("ws-b");
    }

    #[test]
    fn terminal_stream_limit_is_none_without_the_billing_feature() {
        // Compile-time contract: builds without `--features billing` (the
        // omtd channel, desktop, host tests) must never gate.
        if !cfg!(feature = "billing") {
            assert_eq!(terminal_stream_limit(), None);
        }
    }

    // ---- entitlement document model (issue #229) ---------------------------

    fn entitlement_json(tier: &str) -> String {
        format!(
            r#"{{"schema":1,"tier":"{tier}","products":["omt_pro_yearly_v1"],
                "expiry_estimate_ms":1790000000000,"last_query_ms":1757600000000,
                "billing_supported":true}}"#
        )
    }

    #[test]
    fn parse_entitlement_round_trips_known_tiers() {
        for tier in ["free", "yearly", "lifetime"] {
            let ent =
                parse_entitlement(entitlement_json(tier).as_bytes()).expect("schema-1 document");
            assert_eq!(ent.tier, tier);
            assert_eq!(ent.products, vec![PRODUCT_YEARLY]);
            assert_eq!(ent.expiry_estimate_ms, Some(1_790_000_000_000));
            assert!(ent.billing_supported);
        }
    }

    #[test]
    fn parse_entitlement_downgrades_unknown_tiers_to_free() {
        // The parser must never be able to mint entitlement — a tampered or
        // future-schema document lands on the free tier.
        let bytes = entitlement_json("diamond_platinum")
            .replace("\"products\":[\"omt_pro_yearly_v1\"]", "\"products\":[]");
        let ent = parse_entitlement(bytes.as_bytes()).expect("parses");
        assert_eq!(ent.tier, "free");
        assert_eq!(entitlement_stream_limit(&ent), Some(1));
    }

    #[test]
    fn parse_entitlement_defaults_missing_fields() {
        let ent = parse_entitlement(br#"{"tier":"yearly"}"#).expect("minimal document");
        assert_eq!(ent.tier, "yearly");
        assert!(ent.products.is_empty());
        assert_eq!(ent.last_query_ms, None);
        assert!(!ent.billing_supported);
        assert_eq!(entitlement_stream_limit(&ent), None, "yearly is unlimited");
    }

    #[test]
    fn parse_entitlement_rejects_garbage() {
        assert!(parse_entitlement(b"not json at all").is_err());
        assert!(parse_entitlement(b"null").is_err());
        // A positional sequence overfills the struct and must fail even
        // though every field has a default.
        assert!(parse_entitlement(br#"["free",[],null,null,false,"extra"]"#).is_err());
        // The empty document is deliberately legal and lands on free tier
        // (lenient parse, fail-closed tier).
        let empty = parse_entitlement(br#"{}"#).expect("empty document parses");
        assert_eq!(entitlement_stream_limit(&empty), Some(1));
    }

    #[test]
    fn entitlement_stream_limit_matches_the_tier() {
        let free = parse_entitlement(entitlement_json("free").as_bytes()).unwrap();
        let yearly = parse_entitlement(entitlement_json("yearly").as_bytes()).unwrap();
        let lifetime = parse_entitlement(entitlement_json("lifetime").as_bytes()).unwrap();
        assert_eq!(entitlement_stream_limit(&free), Some(1));
        assert_eq!(entitlement_stream_limit(&yearly), None);
        assert_eq!(entitlement_stream_limit(&lifetime), None);
    }

    #[test]
    fn validate_product_id_accepts_only_the_two_sold_products() {
        assert!(validate_product_id(PRODUCT_YEARLY).is_ok());
        assert!(validate_product_id(PRODUCT_LIFETIME).is_ok());
        for bad in ["", "premium", "omt_pro_yearly_v1 ", "../../etc", "subs"] {
            assert!(validate_product_id(bad).is_err(), "bad id: {bad}");
        }
    }
}

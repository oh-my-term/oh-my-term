package com.ohmyterm.mobile

import android.app.Activity
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Log
import com.android.billingclient.api.AcknowledgePurchaseParams
import com.android.billingclient.api.BillingClient
import com.android.billingclient.api.BillingClientStateListener
import com.android.billingclient.api.BillingFlowParams
import com.android.billingclient.api.BillingResult
import com.android.billingclient.api.PendingPurchasesParams
import com.android.billingclient.api.ProductDetails
import com.android.billingclient.api.Purchase
import com.android.billingclient.api.PurchasesUpdatedListener
import com.android.billingclient.api.QueryProductDetailsParams
import com.android.billingclient.api.QueryPurchasesParams
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.json.JSONArray
import org.json.JSONObject

/**
 * Google Play Billing bridge for the Play store variant (issue #229).
 *
 * This file lives in the `src/play/java` sourceset, which gradle only adds
 * when `omt-variant.properties` says `play=true` — build.rs writes that
 * marker exactly when the cargo `billing` feature is on, so the omtd
 * direct-install channel never compiles (or ships) any billing code.
 *
 * Threading: every BillingClient call is posted to the main thread (Google
 * requires launchBillingFlow on the UI thread; everything else follows the
 * same route for one consistent story). The Rust `billing_*` commands call
 * the @JvmStatic entry points from worker threads and bridge results back
 * with latches, so no callback ever has to reach into Rust.
 *
 * Local-validation model (#203/#229: no anti-crack investment): a purchase
 * counts while Google's queryPurchasesAsync still returns it — expired or
 * cancelled subscriptions simply drop out of the query, and the next
 * successful refresh downgrades the tier. Nothing is verified against a
 * server; the entitlement blob is written into Storage (EncryptedPrefs) so
 * a crash/offline restart keeps the last known state.
 *
 * 2026-10 rework (gitea #10 Android parity review, four invariants):
 *
 * 1. A failed owned-purchase query never wipes a known entitlement —
 *    per-type summaries seed from the persisted blob at init, and only a
 *    SUCCESSFUL query result (an empty success counts) replaces one.
 * 2. Purchase completion is its own signal (`activeFlow`) — an ordinary
 *    refresh can no longer end a purchase wait early, and the wait only
 *    releases after a post-purchase query confirmed the product and
 *    committed the snapshot.
 * 3. Restore (strict refresh) waits for the connection AND both post-call
 *    successful queries, or fails loudly — it never reports success from
 *    a cache.
 * 4. Every visible state change commits through [commitSnapshot] with a
 *    monotonic `state_revision`; query batches are serialized and
 *    epoch/batch fenced so a stale callback cannot reorder the snapshot.
 */
object Billing {
    private const val TAG = "OhMyTermBilling"

    /** Storage blob key — the Rust side reads/writes the same key. */
    const val ENTITLEMENT_KEY: String = "billing_entitlement"

    /** In-app product ids; keep in sync with crates/omtn-android/src/billing.rs and Play Console. */
    const val PRODUCT_YEARLY: String = "omt_pro_yearly_v1"
    const val PRODUCT_LIFETIME: String = "omt_pro_lifetime_v1"

    /** Display hint only (see commitSnapshot): promos/proration shift the real date. */
    private const val YEAR_MS: Long = 366L * 24L * 60L * 60L * 1000L

    /** Upper bound for one owned-purchase batch's callbacks (deadline drain). */
    private const val BATCH_DEADLINE_MS: Long = 15_000

    private val main = Handler(Looper.getMainLooper())

    // ---- committed snapshot (single write path) ----------------------------
    // Everything omta can observe goes through commitSnapshot: bump
    // state_revision, persist, publish. Ordering between concurrent
    // producers is the revision, never the wall clock.
    @Volatile
    private var snapshotJson: String = freeEntitlementJson()

    @Volatile
    private var snapshotRevision: Long = 0

    /** Epoch ms of the last query batch where BOTH types succeeded. */
    @Volatile
    private var lastVerifiedMs: Long? = null

    // ---- per-type known-entitlement summaries (main thread only) ----------
    // NOT fake Purchases: an entitlement summary seeded from the persisted
    // blob at init. A FAILED query preserves it (invariant 1: a cold-start
    // Play outage must not rewrite a paid tier to free); only a successful
    // query — an empty success counts — replaces one.
    private data class EntSummary(val products: List<String>, val expiryMs: Long?)

    private var knownSubs: EntSummary? = null
    private var knownInapp: EntSummary? = null

    // ---- query-batch serialization (main thread only) ---------------------
    // One batch (SUBS + INAPP owned queries) runs at a time; demand chains
    // behind it. A batch's callbacks carry their batch reference — a batch
    // superseded by a purchase notification, or whose connection epoch went
    // stale (disconnect), commits nothing; its unsettled waiters roll into
    // the next batch (invariant 4: purchase queries never reuse
    // pre-purchase results).
    private class QueryBatch(val id: Long, val epoch: Long) {
        var subsResult: List<Purchase>? = null
        var subsError: String? = null
        var inappResult: List<Purchase>? = null
        var inappError: String? = null
        var settled = 0

        /** Per-type completion: a duplicate callback for a type already
         *  settled must not double-count (codex review P2) — without this a
         *  repeated SUBS callback alone would settle the whole batch. */
        var subsSettled = false
        var inappSettled = false
        var finished = false
        val waiters = ArrayList<(Boolean, String?) -> Unit>()

        /** Deadline drain (codex review round-2): a callback that never
         *  returns must not block the batch queue forever. */
        var deadline: Runnable? = null
    }

    private var activeBatch: QueryBatch? = null
    private val batchWaiters = ArrayDeque<(Boolean, String?) -> Unit>()
    private var connectionEpoch: Long = 0
    private var nextBatchId: Long = 0

    // ---- purchase flow (main thread only; envelope fields volatile) -------
    private class Flow(var id: Long, val productId: String) {
        /** launchBillingFlow returned OK — the sheet is (or was) up. */
        @Volatile var launched = false

        /** Timed out before the launch: a late product query must NOT launch. */
        @Volatile var aborted = false

        /**
         * The flow reached its REAL terminal state (codex review P1).
         * Deliberately NOT the waiter latch: a launched flow that times out
         * reports "timeout" to its waiter but KEEPS the activeFlow slot —
         * only the true terminal callback frees it, so a late cancel can
         * never be attributed to the next order.
         */
        @Volatile var terminal = false

        @Volatile var status: String = "timeout"
        @Volatile var error: String? = null
        @Volatile var entitlementJson: String? = null

        /**
         * The atomically-published result envelope (codex review round-2
         * P2): a single volatile ref the worker thread returns, so a late
         * success racing the timeout read can never mix status=ok with
         * entitlement=null across separate field reads.
         */
        @Volatile var envelopeJson: String? = null
        val done = CountDownLatch(1)
    }

    private var activeFlow: Flow? = null
    private var nextFlowId: Long = 0

    /** Display-time catalog snapshot (offerToken/price shown to the user) — purchase re-checks against it. */
    private data class OfferRef(val offerToken: String?, val price: String?)
    private var lastCatalog: Map<String, OfferRef> = emptyMap()

    // ---- connection wait queue ----------------------------------------------

    private val connectionWaiters = ArrayList<(Boolean) -> Unit>()

    private val purchasesListener =
        PurchasesUpdatedListener { result, purchases ->
            // The purchase notification invalidates any in-flight query
            // batch: post-purchase truth must come from a query that
            // STARTED after this moment (invariant 4).
            dropActiveBatch()
            if (result.responseCode == BillingClient.BillingResponseCode.OK && purchases != null) {
                for (p in purchases) acknowledgeIfNeeded(p)
            }
            val flow = activeFlow
            if (flow != null && flow.launched) {
                when (result.responseCode) {
                    BillingClient.BillingResponseCode.OK -> {
                        val hit =
                            purchases.orEmpty().firstOrNull { it.products.contains(flow.productId) }
                        when (hit?.purchaseState) {
                            Purchase.PurchaseState.PURCHASED -> confirmFlowPurchase(flow)
                            Purchase.PurchaseState.PENDING ->
                                finishFlow(flow, "pending", "purchase pending at Play")
                            else -> finishFlow(flow, "error", "purchase result missing ${flow.productId}")
                        }
                    }
                    BillingClient.BillingResponseCode.USER_CANCELED ->
                        finishFlow(flow, "cancelled", null)
                    else -> finishFlow(flow, "error", "billing flow ${result.responseCode}")
                }
            }
            // Every flow outcome (and every out-of-app change) re-queries
            // the owned-purchase truth.
            enqueueBatch(null)
        }

    /** Idempotent; safe to call from the Tauri setup hook and every command. */
    @JvmStatic
    fun init(ctx: Context) {
        synchronized(this) {
            if (client != null) return
            Storage.init(ctx)
            // Seed the in-memory snapshot from the persisted blob so a
            // restart (crash or offline) keeps the last known tier until
            // the first live query completes — including the per-type
            // summaries, so a FAILED first query cannot rewrite a paid
            // tier to free (invariant 1).
            runCatching { Storage.getSecret(ENTITLEMENT_KEY) }
                .getOrNull()
                ?.let { bytes -> String(bytes, Charsets.UTF_8) }
                ?.takeIf { it.isNotBlank() }
                ?.let { seed(it) }
            val appContext = ctx.applicationContext
            client = BillingClient.newBuilder(appContext)
                .setListener(purchasesListener)
                .enablePendingPurchases(
                    PendingPurchasesParams.newBuilder().enableOneTimeProducts().build(),
                )
                .build()
        }
        client?.let { c ->
            main.post { ensureConnecting(c) }
        }
    }

    /** Populate snapshot + summaries from the persisted blob (old blobs with
     *  only a tier still seed the matching summary). */
    private fun seed(blob: String) {
        try {
            val obj = JSONObject(blob)
            snapshotJson = blob
            snapshotRevision = obj.optLong("state_revision", 0L)
            lastVerifiedMs =
                if (obj.isNull("last_query_ms")) null else obj.optLong("last_query_ms")
            val products = ArrayList<String>()
            val arr = obj.optJSONArray("products")
            if (arr != null) for (i in 0 until arr.length()) products.add(arr.optString(i))
            val tier = obj.optString("tier", "free")
            val expiry = if (obj.isNull("expiry_estimate_ms")) null else obj.optLong("expiry_estimate_ms")
            if (products.contains(PRODUCT_LIFETIME) || tier == "lifetime") {
                knownInapp = EntSummary(listOf(PRODUCT_LIFETIME), null)
            }
            if (products.contains(PRODUCT_YEARLY) || tier == "yearly") {
                knownSubs = EntSummary(listOf(PRODUCT_YEARLY), expiry)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "failed to seed entitlement from persisted blob", t)
        }
    }

    // ---- connection ---------------------------------------------------------

    @Volatile
    private var client: BillingClient? = null

    private var connecting = false

    /** Run [action] once the BillingClient is ready; waits share one
     *  startConnection round (in-flight waiters all resolve together). */
    private fun whenReady(action: (Boolean) -> Unit) {
        val c = client
        if (c != null && c.isReady) {
            action(true)
            return
        }
        if (c == null) {
            action(false)
            return
        }
        connectionWaiters.add(action)
        ensureConnecting(c)
    }

    private fun ensureConnecting(c: BillingClient) {
        if (connecting || c.isReady) return
        connecting = true
        c.startConnection(object : BillingClientStateListener {
            override fun onBillingSetupFinished(result: BillingResult) {
                connecting = false
                val ok = result.responseCode == BillingClient.BillingResponseCode.OK
                if (!ok) Log.w(TAG, "billing setup failed: ${result.responseCode} ${result.debugMessage}")
                val waiters = ArrayList(connectionWaiters)
                connectionWaiters.clear()
                for (w in waiters) w(ok)
                if (ok) enqueueBatch(null)
            }

            override fun onBillingServiceDisconnected() {
                Log.w(TAG, "billing service disconnected (epoch $connectionEpoch)")
                connecting = false
                // Stale the epoch: in-flight batch callbacks carry the old
                // epoch and commit nothing. The next demand reconnects.
                connectionEpoch += 1
                dropActiveBatch()
                val waiters = ArrayList(connectionWaiters)
                connectionWaiters.clear()
                for (w in waiters) w(false)
            }
        })
    }

    // ---- owned-purchase query batches ---------------------------------------

    /** Queue an owned-purchase batch. [onDone] (main thread) fires only after
     *  a batch that STARTED after this call fully settled — the strict
     *  guarantee restore depends on. Waiters of a dropped batch roll into
     *  the next one. */
    private fun enqueueBatch(onDone: ((Boolean, String?) -> Unit)?) {
        if (onDone != null) batchWaiters.addLast(onDone)
        val c = client
        if (c == null) {
            settleWaiters(listOfNotNull(onDone).also { batchWaiters.removeAll(it) }, false, "billing client not initialized")
            return
        }
        if (!c.isReady) {
            whenReady { ok ->
                if (ok) {
                    if (activeBatch == null) startNextBatch()
                } else {
                    val stuck = ArrayList(batchWaiters)
                    batchWaiters.clear()
                    settleWaiters(stuck, false, "billing connection unavailable")
                }
            }
            return
        }
        if (activeBatch == null) startNextBatch()
    }

    private fun startNextBatch() {
        val c = client ?: return
        if (!c.isReady || activeBatch != null) return
        val batch = QueryBatch(++nextBatchId, connectionEpoch)
        // Snapshot the demand THIS batch serves; later arrivals wait for
        // the next batch (post-call-start guarantee).
        batch.waiters.addAll(batchWaiters)
        batchWaiters.clear()
        activeBatch = batch
        // Deadline drain: if a callback never lands (Play client wedged),
        // settle the missing types as errors so the queue keeps moving.
        batch.deadline = Runnable {
            if (batch !== activeBatch || batch.finished) return@Runnable
            if (!batch.subsSettled) batch.subsError = "subs query deadline"
            if (!batch.inappSettled) batch.inappError = "inapp query deadline"
            batch.settled = 2
            Log.w(TAG, "billing batch ${batch.id} deadline drain")
            finishBatch(batch)
        }
        main.postDelayed(batch.deadline!!, BATCH_DEADLINE_MS)
        c.queryPurchasesAsync(
            QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.SUBS).build(),
        ) { result, purchases -> onQueryResult(batch, true, result, purchases) }
        c.queryPurchasesAsync(
            QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.INAPP).build(),
        ) { result, purchases -> onQueryResult(batch, false, result, purchases) }
    }

    private fun onQueryResult(batch: QueryBatch, subs: Boolean, result: BillingResult, purchases: List<Purchase>?) {
        if (batch !== activeBatch || batch.epoch != connectionEpoch || batch.finished) return
        if (subs && batch.subsSettled) return // duplicate callback for a settled type
        if (!subs && batch.inappSettled) return
        if (subs) batch.subsSettled = true else batch.inappSettled = true
        val ok = result.responseCode == BillingClient.BillingResponseCode.OK
        if (ok) {
            val owned = purchases.orEmpty().filter { it.purchaseState == Purchase.PurchaseState.PURCHASED }
            if (subs) batch.subsResult = owned else batch.inappResult = owned
            // acknowledge failures retry on every later successful query
            for (p in owned) acknowledgeIfNeeded(p)
        } else {
            if (subs) batch.subsError = "subs query ${result.responseCode}" else batch.inappError = "inapp query ${result.responseCode}"
        }
        batch.settled += 1
        if (batch.settled >= 2) finishBatch(batch)
    }

    private fun finishBatch(batch: QueryBatch) {
        batch.finished = true
        batch.deadline?.let { main.removeCallbacks(it) }
        batch.deadline = null
        activeBatch = null
        val bothOk = batch.subsError == null && batch.inappError == null
        if (bothOk || batch.subsResult != null || batch.inappResult != null) {
            // Staged replace: only the SUCCESSFUL types replace their
            // summary (an empty success clears — expired subs genuinely
            // drop out); lastVerifiedMs moves only on a both-ok batch.
            batch.subsResult?.let { list -> knownSubs = summaryOf(list) }
            batch.inappResult?.let { list -> knownInapp = summaryOf(list) }
            if (bothOk) lastVerifiedMs = System.currentTimeMillis()
            commitSnapshot()
        }
        settleWaiters(batch.waiters, bothOk, batch.subsError ?: batch.inappError)
        if (activeBatch == null && batchWaiters.isNotEmpty()) startNextBatch()
    }

    /** Invalidate the in-flight batch (purchase notification / disconnect):
     *  commits nothing; unsettled waiters roll into the next batch. */
    private fun dropActiveBatch() {
        val b = activeBatch ?: return
        b.finished = true
        b.deadline?.let { main.removeCallbacks(it) }
        b.deadline = null
        activeBatch = null
        // Prepend so the rolled waiters keep seniority over fresh demand.
        for (i in b.waiters.indices.reversed()) batchWaiters.addFirst(b.waiters[i])
        b.waiters.clear()
    }

    private fun settleWaiters(list: List<(Boolean, String?) -> Unit>, ok: Boolean, reason: String?) {
        for (w in list) runCatching { w(ok, reason) }
    }

    private fun summaryOf(owned: List<Purchase>): EntSummary {
        val products = owned.flatMap { it.products }.distinct()
        val yearly = owned.firstOrNull { it.products.contains(PRODUCT_YEARLY) }
        val expiry = yearly?.let { it.purchaseTime + YEAR_MS }
        return EntSummary(products, expiry)
    }

    /** Merge the per-type summaries into the entitlement document, bump the
     *  revision, persist, publish. The single write path (invariant 4). */
    private fun commitSnapshot() {
        val subs = knownSubs
        val inapp = knownInapp
        val products = (subs?.products.orEmpty() + inapp?.products.orEmpty()).distinct()
        val tier = when {
            products.contains(PRODUCT_LIFETIME) -> "lifetime"
            products.contains(PRODUCT_YEARLY) -> "yearly"
            else -> "free"
        }
        val expiry = if (tier == "yearly") subs?.expiryMs else null
        snapshotRevision += 1
        snapshotJson = JSONObject()
            .put("schema", 1)
            .put("tier", tier)
            .put("products", JSONArray(products))
            .put("expiry_estimate_ms", expiry ?: JSONObject.NULL)
            .put("last_query_ms", lastVerifiedMs ?: JSONObject.NULL)
            .put("billing_supported", client?.isReady == true)
            .put("state_revision", snapshotRevision)
            .toString()
        try {
            Storage.setSecret(ENTITLEMENT_KEY, snapshotJson.toByteArray(Charsets.UTF_8))
        } catch (t: Throwable) {
            // A storage reset/failure must not crash the shell; the in-memory
            // copy still serves this process and Storage's notice mechanism
            // surfaces the reset to omta.
            Log.w(TAG, "failed to persist entitlement", t)
        }
    }

    private fun acknowledgeIfNeeded(p: Purchase) {
        val c = client ?: return
        if (p.purchaseState != Purchase.PurchaseState.PURCHASED || p.isAcknowledged) return
        c.acknowledgePurchase(
            AcknowledgePurchaseParams.newBuilder().setPurchaseToken(p.purchaseToken).build(),
        ) { _ -> }
    }

    // ---- JNI entry points (worker threads wait on latches) -----------------

    /**
     * Blocking refresh for the Rust worker thread. `strict` (restore):
     * waits for the connection AND both post-call successful queries or
     * returns an error envelope — never a cached success. Non-strict:
     * may answer with the cached snapshot flagged `degraded`. Always a
     * JSON envelope `{"status":…,"entitlement":…,"error":…}`.
     */
    @JvmStatic
    fun refreshBlocking(timeoutMs: Long, strict: Boolean): String {
        val done = CountDownLatch(1)
        val out = arrayOfNulls<String>(1)
        main.post {
            whenReady { ready ->
                if (!ready) {
                    out[0] =
                        if (strict) errorEnvelope("billing connection unavailable")
                        else okEnvelope("degraded")
                    done.countDown()
                    return@whenReady
                }
                enqueueBatch { ok, reason ->
                    out[0] =
                        when {
                            ok -> okEnvelope("ok")
                            strict -> errorEnvelope("refresh failed: ${reason ?: "unknown"}")
                            else -> okEnvelope("degraded")
                        }
                    done.countDown()
                }
            }
        }
        return if (done.await(timeoutMs, TimeUnit.MILLISECONDS)) {
            out[0] ?: errorEnvelope("refresh produced no result")
        } else {
            errorEnvelope("refresh timed out after ${timeoutMs}ms")
        }
    }

    /**
     * Blocking purchase flow for the Rust worker thread. Returns an
     * envelope whose status is one of ok | cancelled | pending | timeout |
     * busy | error; `ok` carries the committed entitlement AFTER a
     * post-purchase owned-query confirmed the product (invariant 2).
     */
    @JvmStatic
    fun purchaseBlocking(activity: Activity, productId: String, timeoutMs: Long): String {
        val flow = Flow(0, productId)
        val registered = CountDownLatch(1)
        main.post {
            val cur = activeFlow
            if (cur != null && cur !== flow && !cur.terminal) {
                // An occupied flow (in flight, OR launched-then-timed-out
                // waiting for its real terminal callback) keeps its slot —
                // concurrent purchases report busy (codex review P1: the
                // waiter latch is not the flow's terminal state).
                publishFlow(flow, "busy", "another purchase flow is active", terminal = true)
                registered.countDown()
                return@post
            }
            flow.id = ++nextFlowId
            activeFlow = flow
            registered.countDown()
            startFlowLaunch(activity, flow)
        }
        registered.await()
        if (flow.status == "busy") return flowEnvelope(flow)
        if (!flow.done.await(timeoutMs, TimeUnit.MILLISECONDS)) {
            main.post {
                if (flow === activeFlow) {
                    if (!flow.launched) {
                        // Never launched (still querying the offer): abort —
                        // the late query must not put a sheet up. This IS a
                        // terminal state for the flow.
                        flow.aborted = true
                        finishFlow(flow, "timeout", "purchase flow timed out pre-launch")
                    } else {
                        // The sheet may still settle out-of-band: report the
                        // timeout to the waiter but KEEP the slot — only the
                        // real terminal callback marks the flow terminal and
                        // frees the slot for the next order.
                        publishFlow(flow, "timeout", "purchase flow timed out", terminal = false)
                    }
                }
            }
            // The pre-launch abort settles via finishFlow (latch released);
            // the launched branch deliberately does not — the envelope
            // fields above are volatile and already readable.
            flow.done.await(2_000, TimeUnit.MILLISECONDS)
        }
        return flowEnvelope(flow)
    }

    private fun startFlowLaunch(activity: Activity, flow: Flow) {
        whenReady { ready ->
            if (!ready) {
                finishFlow(flow, "error", "billing connection unavailable")
                return@whenReady
            }
            if (flow.aborted) return@whenReady // timed out pre-launch: never put the sheet up
            val c = client
            if (c == null) {
                finishFlow(flow, "error", "billing client lost")
                return@whenReady
            }
            queryOffer(flow.productId) { detail, offerToken, price ->
                if (flow.aborted || flow !== activeFlow) {
                    return@queryOffer // timed out or replaced mid-query
                }
                if (detail == null) {
                    finishFlow(flow, "error", "product unavailable: ${flow.productId}")
                    return@queryOffer
                }
                // The offer the user SAW (productsBlocking snapshot) must be
                // the offer charged — a catalog drift fails loudly instead
                // of silently repricing.
                val shown = lastCatalog[flow.productId]
                if (shown != null && shown.offerToken != offerToken) {
                    finishFlow(flow, "error", "catalog_changed")
                    return@queryOffer
                }
                if (shown != null && price != null && shown.price != price) {
                    finishFlow(flow, "error", "catalog_changed")
                    return@queryOffer
                }
                val params =
                    BillingFlowParams.ProductDetailsParams.newBuilder().setProductDetails(detail)
                if (offerToken != null) params.setOfferToken(offerToken)
                val res = c.launchBillingFlow(
                    activity,
                    BillingFlowParams.newBuilder()
                        .setProductDetailsParamsList(listOf(params.build()))
                        .build(),
                )
                if (res.responseCode == BillingClient.BillingResponseCode.OK) {
                    flow.launched = true
                } else {
                    finishFlow(
                        flow,
                        if (res.responseCode == BillingClient.BillingResponseCode.USER_CANCELED) "cancelled" else "error",
                        "launchBillingFlow ${res.responseCode}",
                    )
                }
            }
        }
    }

    /** Confirm a PURCHASED outcome with a post-purchase owned query, then
     *  release the waiter with the committed snapshot (invariant 2). */
    private fun confirmFlowPurchase(flow: Flow) {
        enqueueBatch { ok, reason ->
            if (flow.terminal) {
                return@enqueueBatch // already terminal (a late confirmation
                // still commits the snapshot — the poller carries it on)
            }
            if (!ok) {
                finishFlow(flow, "error", "confirmation query failed: ${reason ?: "unknown"}")
                return@enqueueBatch
            }
            val ent = runCatching { JSONObject(snapshotJson) }.getOrNull()
            val tier = ent?.optString("tier") ?: "free"
            val has = ent?.optJSONArray("products")?.let { arr ->
                (0 until arr.length()).any { arr.optString(it) == flow.productId }
            } ?: false
            if (tier != "free" && has) {
                finishFlow(flow, "ok", null)
            } else {
                finishFlow(flow, "error", "purchase not reflected in owned query")
            }
        }
    }

    /** Publish a flow result; `terminal` also frees the slot and the waiter. */
    private fun publishFlow(flow: Flow, status: String, error: String?, terminal: Boolean) {
        flow.status = status
        flow.error = error
        flow.entitlementJson = if (status == "ok") snapshotJson else null
        flow.envelopeJson = JSONObject()
            .put("status", status)
            .put("entitlement", flow.entitlementJson?.let { JSONObject(it) } ?: JSONObject.NULL)
            .put("error", error ?: JSONObject.NULL)
            .toString()
        if (terminal) {
            flow.terminal = true
            if (activeFlow === flow) activeFlow = null
            flow.done.countDown()
        }
    }

    /** Terminal state for a flow; releases the Rust waiter and the slot. */
    private fun finishFlow(flow: Flow, status: String, error: String?) {
        publishFlow(flow, status, error, terminal = true)
    }

    /** Current committed snapshot — cheap, no Play interaction. */
    @JvmStatic
    fun snapshot(): String = okEnvelope("ok")

    /**
     * Local-only reset (the Android twin of iOS's debug_reset): drop the
     * persisted blob and the in-memory fold, commit a fresh free doc with a
     * bumped revision. The Play-side truth is untouched — the next
     * successful owned-purchase query re-imports it. This is the self-heal
     * entry for a stale local cache (the omta diagnostics button), NOT a
     * purchase cancel. Refuses to run under a live purchase flow.
     */
    @JvmStatic
    fun reset(): String = synchronized(this) {
        if (activeFlow != null) {
            return okEnvelope("busy")
        }
        knownSubs = null
        knownInapp = null
        lastVerifiedMs = null
        runCatching { Storage.removeSecret(ENTITLEMENT_KEY) }
            .onFailure { Log.w(TAG, "reset: failed to drop persisted blob", it) }
        // commitSnapshot bumps the revision (so Rust's accept gate and the
        // poller both take this doc over anything older) and re-persists a
        // clean free doc in place of the dropped blob.
        commitSnapshot()
        okEnvelope("ok")
    }

    /**
     * Store catalog (titles + localized prices of the ACTUAL purchase
     * offer) for the plan page. Envelope
     * `{"status":…,"products":[{"id","title","price"}…],"error":…}`.
     */
    @JvmStatic
    fun productsBlocking(timeoutMs: Long): String {
        val done = CountDownLatch(1)
        val out = arrayOfNulls<String>(1)
        main.post {
            whenReady { ready ->
                if (!ready) {
                    out[0] = productsEnvelope(null, "billing connection unavailable")
                    done.countDown()
                    return@whenReady
                }
                queryCatalog { list, error ->
                    out[0] =
                        if (list != null) productsEnvelope(list, null)
                        else productsEnvelope(null, error ?: "catalog query failed")
                    done.countDown()
                }
            }
        }
        return if (done.await(timeoutMs, TimeUnit.MILLISECONDS)) {
            out[0] ?: productsEnvelope(null, "catalog query produced no result")
        } else {
            productsEnvelope(null, "catalog query timed out after ${timeoutMs}ms")
        }
    }

    /** Foreground resume: Play may have settled a purchase while backgrounded. */
    @JvmStatic
    fun onForeground() {
        main.post {
            dropActiveBatch()
            enqueueBatch(null)
        }
    }

    // ---- offer selection (display + purchase share one choice) -------------

    /**
     * Stable offer choice: for SUBS the no-intro, non-installment P1Y
     * INFINITE auto-renew base plan (ties broken by basePlanId); for INAPP
     * the one-time (non-rental) offer. Returns offerToken (null for INAPP)
     * + the display price of that offer.
     */
    private fun selectOffer(detail: ProductDetails): Pair<String?, String>? {
        return try {
            if (detail.productId == PRODUCT_YEARLY) {
                detail.subscriptionOfferDetails
                    ?.filter { od ->
                        val phases = od.pricingPhases.pricingPhaseList
                        // Single-phase P1Y with billingCycleCount==0 rules
                        // out intro/trial (extra phases) and installments
                        // (cycle > 0) — but a PREPAID year also fits those,
                        // so the recurrence mode must say infinite
                        // auto-renew (NON_RECURRING prepaid years also
                        // report cycleCount 0 — codex review).
                        phases.size == 1 &&
                            phases[0].billingPeriod == "P1Y" &&
                            phases[0].billingCycleCount == 0 &&
                            phases[0].recurrenceMode ==
                            ProductDetails.RecurrenceMode.INFINITE_RECURRING
                    }
                    ?.sortedBy { it.basePlanId }
                    ?.firstOrNull()
                    ?.let { od ->
                        val phase = od.pricingPhases.pricingPhaseList.first()
                        od.offerToken to phase.formattedPrice
                    }
            } else {
                // Pick from the offer LIST, excluding rental and preorder
                // offers (both live in OneTimePurchaseOfferDetails in 9.1 —
                // javap: getRentalDetails()/getPreorderDetails(); the
                // single-offer getter is just the list's first item, which
                // could be a rental). Carry the chosen offer's real token.
                detail.oneTimePurchaseOfferDetailsList
                    ?.firstOrNull { it.rentalDetails == null && it.preorderDetails == null }
                    ?.let { od -> od.offerToken to od.formattedPrice }
            }
        } catch (t: Throwable) {
            Log.w(TAG, "offer selection failed for ${detail.productId}", t)
            null
        }
    }

    private fun queryOffer(
        productId: String,
        onResult: (ProductDetails?, String?, String?) -> Unit,
    ) {
        val c = client ?: return onResult(null, null, null)
        val type =
            if (productId == PRODUCT_YEARLY) BillingClient.ProductType.SUBS
            else BillingClient.ProductType.INAPP
        val params = QueryProductDetailsParams.newBuilder()
            .setProductList(
                listOf(
                    QueryProductDetailsParams.Product.newBuilder()
                        .setProductId(productId)
                        .setProductType(type)
                        .build(),
                ),
            )
            .build()
        c.queryProductDetailsAsync(params) { billingResult, detailsResult ->
            if (billingResult.responseCode != BillingClient.BillingResponseCode.OK) {
                return@queryProductDetailsAsync onResult(null, null, "product query ${billingResult.responseCode}")
            }
            val detail = detailsResult.productDetailsList.firstOrNull { it.productId == productId }
            if (detail == null) return@queryProductDetailsAsync onResult(null, null, "product missing from catalog")
            val (token, price) = selectOffer(detail) ?: return@queryProductDetailsAsync onResult(null, null, "no purchasable offer")
            onResult(detail, token, price)
        }
    }

    private fun queryCatalog(onResult: (List<JSONObject>?, String?) -> Unit) {
        val c = client ?: return onResult(null, "billing client not initialized")
        val pending = intArrayOf(2)
        // The JSON item is the wire payload; the OfferRef sidecar keeps the
        // offer identity WITHOUT a JSON round-trip — `optString("token")`
        // turns JSONObject.NULL into the literal string "null" and a null
        // INAPP token would then always mismatch at purchase time
        // (codex review P1: lifetime purchases died as catalog_changed).
        val items = ArrayList<JSONObject>()
        val refs = ArrayList<Pair<String, OfferRef>>()
        var failure: String? = null
        fun settle() {
            synchronized(pending) { pending[0] -= 1 }
            val finishedAll = synchronized(pending) { pending[0] == 0 }
            if (finishedAll) {
                if (failure != null) return onResult(null, failure)
                // Record what the UI will SHOW — purchase compares against it.
                lastCatalog = refs.toMap()
                onResult(items, null)
            }
        }
        fun query(type: String, productId: String) {
            val params = QueryProductDetailsParams.newBuilder()
                .setProductList(
                    listOf(
                        QueryProductDetailsParams.Product.newBuilder()
                            .setProductId(productId)
                            .setProductType(type)
                            .build(),
                    ),
                )
                .build()
            c.queryProductDetailsAsync(params) { billingResult, detailsResult ->
                if (billingResult.responseCode != BillingClient.BillingResponseCode.OK) {
                    failure = "product query ${billingResult.responseCode}"
                    return@queryProductDetailsAsync settle()
                }
                val detail = detailsResult.productDetailsList.firstOrNull { it.productId == productId }
                val (token, price) = detail?.let { selectOffer(it) } ?: (null to null)
                if (detail != null && price != null) {
                    items.add(
                        JSONObject()
                            .put("id", productId)
                            .put("title", detail.title)
                            .put("price", price),
                    )
                    refs.add(productId to OfferRef(token, price))
                } else {
                    failure = failure ?: "no purchasable offer for $productId"
                }
                settle()
            }
        }
        query(BillingClient.ProductType.SUBS, PRODUCT_YEARLY)
        query(BillingClient.ProductType.INAPP, PRODUCT_LIFETIME)
    }

    // ---- envelopes -----------------------------------------------------------

    private fun flowEnvelope(flow: Flow): String =
        // The published envelope, or a CONSTANT timeout fallback — never a
        // read of the flow's mutable fields (codex review round-3 P2: a
        // publish racing this read could still tear status from
        // entitlement).
        flow.envelopeJson
            ?: JSONObject()
                .put("status", "timeout")
                .put("entitlement", JSONObject.NULL)
                .put("error", "purchase flow produced no result")
                .toString()

    private fun okEnvelope(status: String): String =
        JSONObject()
            .put("status", status)
            .put("entitlement", JSONObject(snapshotJson))
            .put("error", JSONObject.NULL)
            .toString()

    private fun errorEnvelope(error: String): String =
        JSONObject()
            .put("status", "error")
            .put("entitlement", JSONObject.NULL)
            .put("error", error)
            .toString()

    private fun productsEnvelope(products: List<JSONObject>?, error: String?): String =
        JSONObject()
            .put("status", if (products != null) "ok" else "error")
            .put(
                "products",
                products?.let { JSONArray(it.map { j -> j as Any }) } ?: JSONObject.NULL,
            )
            .put("error", error ?: JSONObject.NULL)
            .toString()

    private fun freeEntitlementJson(): String =
        JSONObject()
            .put("schema", 1)
            .put("tier", "free")
            .put("products", JSONArray())
            .put("expiry_estimate_ms", JSONObject.NULL)
            .put("last_query_ms", JSONObject.NULL)
            .put("billing_supported", false)
            .put("state_revision", 0)
            .toString()
}

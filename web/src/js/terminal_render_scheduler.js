// Fit reasons that represent an explicit human intent to make THIS surface
// own the shared PTY: opening/switching to the session, changing font
// settings, manual refit. 'window-resize' is deliberately NOT here: it also
// fires for visibilitychange→doRefit / pageshow / orientation returns, which
// a phone toggling network (app switch, screen off/on) hits incidentally —
// that is not resize intent, and it stole the PTY from the active observer
// (reproduced: reconnect + visibility cycle on the loser surface). A real
// window/rotation resize changes the local geometry anyway and is delivered
// through the changed-geometry path below, not this whitelist.
const GEOMETRY_STEAL_REASONS = new Set([
    'session-visible', 'session-reuse', 'font-settings',
    'manual', 'manual-refit', 'files-view-switch',
]);

export class TerminalRenderScheduler {
    constructor(entry) {
        this.entry = entry;
        this.pending = false;
        this.lastCols = null;
        this.lastRows = null;
        this.confirmedPtyCols = null;
        this.confirmedPtyRows = null;
        // True from a successful resize send until omtc confirms any geometry.
        // Lets any flush re-deliver our own still-unconfirmed human resize
        // (e.g. the confirm was lost when the WS dropped) — reliable delivery
        // of an existing human action, not a steal against another observer.
        this.pendingOwnResize = false;
        // Latched at requestFit time when the fit was human-initiated
        // (GEOMETRY_STEAL_REASONS) and consumed by the next flush that runs.
        // Latching — instead of reading lastReason at flush time — means a
        // queued human reason cannot be overwritten by a coalesced automatic
        // reason (resize-observer echo) before the flush fires, and a bare
        // flush() with no queued request never inherits an old reason.
        this.humanStealPending = false;
        this.lastReason = null;
        this.timer = null;
        this.suppressResizeForPending = false;
        this.forceResizeForPending = false;
        this.refreshCanvasRowsForPending = false;
        this.needsViewportScrollResync = false;
    }

    requestFit(reason, { sendResize = true, forceResize = false } = {}) {
        this.lastReason = reason;
        if (GEOMETRY_STEAL_REASONS.has(reason)) {
            this.humanStealPending = true;
        }
        if (forceResize === true) {
            this.forceResizeForPending = true;
        }
        if (
            this.entry?.rendererKind === 'canvas'
            && (reason === 'files-view-switch' || reason === 'session-visible' || reason === 'session-reuse')
        ) {
            this.refreshCanvasRowsForPending = true;
        }
        if (sendResize === false || this.entry?.app?._suppressTerminalResizeSend === true) {
            this.suppressResizeForPending = true;
        }
        if (this.pending) return;
        this.pending = true;
        this.timer = setTimeout(() => {
            this.timer = null;
            this.flush();
        }, 0);
    }

    requestResizeObserved(reason) {
        // FitAddon emits onResize synchronously. The active fit already owns
        // these dimensions, including the decision to send them to the PTY.
        if (this.fitting && reason === 'xterm-onresize') return;
        this.requestFit(reason, {
            sendResize: this.entry?.app?._suppressTerminalResizeSend === true ? false : true,
        });
    }

    recordResizeRequested(cols, rows) {
        if (!Number.isInteger(cols) || cols <= 0 || !Number.isInteger(rows) || rows <= 0) {
            return false;
        }
        this.lastCols = cols;
        this.lastRows = rows;
        this.pendingOwnResize = true;
        return true;
    }

    confirmPtyGeometry(cols, rows) {
        if (!Number.isInteger(cols) || cols <= 0 || !Number.isInteger(rows) || rows <= 0) {
            return false;
        }
        this.confirmedPtyCols = cols;
        this.confirmedPtyRows = rows;
        this.pendingOwnResize = false;
        return true;
    }

    invalidatePtyGeometry() {
        this.confirmedPtyCols = null;
        this.confirmedPtyRows = null;
    }

    matchesConfirmedPtyGeometry(cols, rows) {
        return Number.isInteger(cols) && Number.isInteger(rows)
            && this.confirmedPtyCols === cols
            && this.confirmedPtyRows === rows;
    }

    hasUnconfirmedPtyGeometry() {
        return Number.isInteger(this.lastCols) && this.lastCols > 0
            && Number.isInteger(this.lastRows) && this.lastRows > 0
            && (this.confirmedPtyCols !== this.lastCols
                || this.confirmedPtyRows !== this.lastRows);
    }

    isVisible() {
        const el = this.entry && this.entry.el;
        return !!el && el.style.display !== 'none' && el.offsetWidth > 0 && el.offsetHeight > 0;
    }

    flush(opts = {}) {
        let { forceResize = false, sendResize = true, allowPtySteal = null } = opts;
        if (this.timer) {
            clearTimeout(this.timer);
            this.timer = null;
        }
        this.pending = false;
        const entry = this.entry;
        if (!entry || !entry.term || !entry.fitAddon) return;
        // iOS lock/unlock layout hold (gitea #10 review P1): while the
        // foreground resync re-samples the viewport, mid-resync geometry
        // (stale keyboard padding squeezing the terminal to a sliver) is
        // TRANSIENT garbage — fitting now reads a garbage rows count and
        // pushes a bogus PTY resize (repro: 25→7 rows). Keep the request
        // pending and retry; the hold releases when layout settles (or the
        // resync's caps give up, whichever comes first).
        if (entry.app?._normalWindowResizePending === true && !entry.app._splitView
            && entry.app._iosResumeFitHold !== true) {
            // The trailing window event requests a fresh fit. A local-only
            // observation during the drag must not suppress its settled send.
            this.suppressResizeForPending = false;
            return;
        }
        if (entry.app?._iosResumeFitHold === true) {
            // Preserve THIS flush's control parameters across the deferral
            // (review r2 P2): a caller-invoked flush({sendResize:false}) must
            // not turn into an unrestricted send on the retry. Conservative
            // merge: a send may only happen if NO deferred flush forbade it;
            // a force requested by any deferred flush stays requested. ?? (not
            // ||) so an explicit allowPtySteal:false survives (review r3).
            const prev = this._holdFlushOpts;
            this._holdFlushOpts = {
                sendResize: (prev ? prev.sendResize !== false : true) && sendResize !== false,
                forceResize: (prev && prev.forceResize === true) || forceResize === true,
                allowPtySteal: prev ? (prev.allowPtySteal ?? allowPtySteal) : allowPtySteal,
            };
            this.pending = true;
            this.timer = setTimeout(() => {
                this.timer = null;
                this.flush(this._holdFlushOpts);
            }, 150);
            return;
        }
        if (this._holdFlushOpts) {
            // A deferred flush's parameters are still outstanding (review
            // r3: the hold can release between the deferral and its retry,
            // and an unparametrized flush() must not drop them). Consume
            // them into THIS run with the same merge semantics.
            const h = this._holdFlushOpts;
            this._holdFlushOpts = null;
            sendResize = h.sendResize !== false && sendResize !== false;
            forceResize = h.forceResize === true || forceResize === true;
            allowPtySteal = h.allowPtySteal ?? allowPtySteal;
        }
        if (!this.isVisible()) {
            entry.needsResizeOnShow = true;
            // xterm's Viewport keeps its own scrollTop anchor. While the
            // element has no layout box (display:none) scrollTop assignments
            // are no-ops and offsetHeight reads record garbage, so the anchor
            // freezes at the hide-time position even as output advances the
            // buffer's ydisp. The next visible flush must force a resync.
            this.needsViewportScrollResync = true;
            return;
        }
        const resyncViewportScroll = this.needsViewportScrollResync;
        this.needsViewportScrollResync = false;
        this.fitting = true;
        try {
            entry.fitAddon.fit();
        } finally {
            this.fitting = false;
        }
        if (resyncViewportScroll) {
            // Without this, the first user scroll after switching back to a
            // long-running session re-anchors the buffer to the stale frozen
            // scrollTop — the view jumps to where the session was hidden
            // instead of scrolling from the current position. syncScrollArea
            // re-measures the viewport metrics (all recorded-from-hidden
            // values mismatch) and re-anchors scrollTop to the live ydisp.
            const viewport = entry.term?._core?.viewport;
            if (viewport && typeof viewport.syncScrollArea === 'function') {
                try {
                    viewport.syncScrollArea(true);
                    // The re-anchor assigns scrollTop under xterm's
                    // _ignoreNextScrollEvent flag, expecting the scroll event
                    // from that assignment to consume it. Chromium does not
                    // reliably dispatch that event right after the element
                    // un-hides, leaving the flag armed to swallow the user's
                    // next real scroll (amount 0). Disarm it: if the event
                    // does arrive, the re-anchored scrollTop maps to the
                    // current ydisp and yields amount 0 — the same no-op the
                    // flag would have produced.
                    viewport._ignoreNextScrollEvent = false;
                } catch (e) {}
            }
        }
        const resurfacedCanvas = this.refreshCanvasRowsForPending === true;
        this.refreshCanvasRowsForPending = false;
        if (entry.rendererKind === 'dom-android-chrome' || resurfacedCanvas) {
            try { entry.term.refresh(0, entry.term.rows - 1); } catch (e) {}
        }
        const cols = entry.term.cols;
        const rows = entry.term.rows;
        const shouldSendResize = sendResize !== false && this.suppressResizeForPending !== true;
        const forceResizeForThisFlush = forceResize === true || this.forceResizeForPending === true;
        // A geometry omtc confirmed earlier but that no longer matches what the
        // browser last sent is stale. Two very different stale cases:
        //  - our own resize was sent but its omtc confirmation was lost (WS
        //    dropped mid-flight): pendingOwnResize is still true — re-send on
        //    every unsuppressed flush until omtc confirms. That is reliable
        //    delivery of an existing human action, not a steal.
        //  - another observer resized the shared PTY (their confirm cleared
        //    pendingOwnResize): re-asserting OUR geometry would fight the
        //    last-human-action-wins rule. Only a human action on this surface
        //    (GEOMETRY_STEAL_REASONS / allowPtySteal) may take it back; the
        //    recover-size button covers the rest.
        // Null confirmedPty (never confirmed, or older omtc without
        // resize-confirmation) is left to the changed-geometry path so we don't
        // re-send forever on legacy holders.
        const staleConfirmedPty = Number.isInteger(this.confirmedPtyCols)
            && Number.isInteger(this.confirmedPtyRows)
            && (this.confirmedPtyCols !== this.lastCols
                || this.confirmedPtyRows !== this.lastRows);
        const stealAllowed = allowPtySteal === true
            || (allowPtySteal !== false && this.humanStealPending);
        const geometryChanged = cols !== this.lastCols || rows !== this.lastRows;
        const mayStealPty = staleConfirmedPty && (stealAllowed || this.pendingOwnResize);
        this.suppressResizeForPending = false;
        this.forceResizeForPending = false;
        this.humanStealPending = false;
        if (shouldSendResize && (forceResizeForThisFlush || geometryChanged || mayStealPty)) {
            const sent = entry.sendResize ? entry.sendResize(cols, rows) !== false : false;
            if (sent) {
                this.recordResizeRequested(cols, rows);
            }
        }
        if (entry.scrollState && entry.scrollState.shouldFollow(entry.term)) {
            entry.scrollState.scrollToBottom(entry.term);
        }
        entry.needsResizeOnShow = false;
        entry.app?._syncSessionLoadingVisibility?.(entry.sessionId, entry);
        entry.app?._syncForeignSizeMismatchButton?.(entry.sessionId, entry);
    }

    dispose() {
        if (this.timer) clearTimeout(this.timer);
        this.timer = null;
        this.pending = false;
        this.refreshCanvasRowsForPending = false;
        this.needsViewportScrollResync = false;
    }
}

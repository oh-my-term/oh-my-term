const CLEAR_SAVED_LINES = new Uint8Array([0x1b, 0x5b, 0x33, 0x4a, 0x1b, 0x5b, 0x32, 0x4a, 0x1b, 0x5b, 0x48]);
const BEGIN_SYNC = new Uint8Array([0x1b, 0x5b, 0x3f, 0x32, 0x30, 0x32, 0x36, 0x68]);
const DISABLE_AUTOWRAP = new Uint8Array([0x1b, 0x5b, 0x3f, 0x37, 0x6c]);
const ENABLE_AUTOWRAP = new Uint8Array([0x1b, 0x5b, 0x3f, 0x37, 0x68]);
const END_SYNC = new Uint8Array([0x1b, 0x5b, 0x3f, 0x32, 0x30, 0x32, 0x36, 0x6c]);
// DECSET 1004 (focus reporting). term.reset() in flush() restores every DEC
// private mode to default, so a TUI that asserted ?1004h once at startup
// (claude, vim, ...) silently stops receiving ESC[I/ESC[O after any replay —
// the ring has long evicted the escape that set it. Captured before the reset
// and appended to the replayed bytes so the post-replay mode matches the
// pre-replay mode. Browser-side sibling of the holder's fullscreen
// mode-prefix re-attach (CLIENT 3.55.0).
const RESTORE_FOCUS_REPORT = new Uint8Array([0x1b, 0x5b, 0x3f, 0x31, 0x30, 0x30, 0x34, 0x68]);
const CLEAR_SAVED_ONLY = new Uint8Array([0x1b, 0x5b, 0x33, 0x4a]);
const FULL_SCREEN_REDRAW = new Uint8Array([0x1b, 0x5b, 0x32, 0x4a, 0x1b, 0x5b, 0x48]);
const TRACE_MAX_BYTES = 512 * 1024;
const TRACE_MAX_BUFFER_ROWS = 2000;
const TRACE_MAX_VISIBLE_ROWS = 300;
const TRACE_MAX_STAGES = 80;
const TRACE_MAX_OUTBOUND = 200;
const TRACE_ARM_TTL_MS = 60_000;
// Projected (post-selector) trace responses travel as single WS frames through
// the omts relay, whose ws_max_frame_size is 1 MiB. Keep the projected JSON well
// under that budget so dumpSnapshotReplayTrace never kills the Remote Debug
// session (see docs/guides/remote-debug.md "Trace Selectors").
const OMT_TRACE_PROJECTED_MAX_BYTES = 900 * 1024;
const TRACE_OUTBOUND_MAX_FETCH = 16;

// Round-4 Q06: total intake budget for a pending candidate (snapshot +
// live held behind the freeze gates). The render buffer's own hard limit
// protects the normal path; a frozen candidate used to grow without bound.
const REPLAY_INTAKE_CAP_BYTES = 64 * 1024 * 1024;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function asBytes(chunk) {
    if (chunk instanceof Uint8Array) return chunk;
    if (chunk instanceof ArrayBuffer) return new Uint8Array(chunk);
    if (ArrayBuffer.isView(chunk)) return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    return encoder.encode(chunk || '');
}

function traceNow() {
    return new Date().toISOString();
}

function fnv1aBytes(bytes) {
    let h = 0x811c9dc5;
    for (const byte of bytes) {
        h ^= byte;
        h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h.toString(16).padStart(8, '0');
}

function bytesToBase64(bytes) {
    if (bytes.toBase64) return bytes.toBase64();
    let binary = '';
    const CHUNK = 0x8000;
    for (let i = 0; i < bytes.length; i += CHUNK) {
        binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
    }
    if (typeof btoa === 'function') return btoa(binary);
    return globalThis.Buffer.from(binary, 'binary').toString('base64');
}

function traceBytes(chunk, maxBytes = TRACE_MAX_BYTES) {
    const bytes = asBytes(chunk);
    const stored = bytes.byteLength > maxBytes ? bytes.subarray(0, maxBytes) : bytes;
    return {
        length: bytes.byteLength,
        storedLength: stored.byteLength,
        truncated: stored.byteLength !== bytes.byteLength,
        hash: fnv1aBytes(bytes),
        base64: bytesToBase64(stored),
        preview: decoder.decode(stored.subarray(0, Math.min(stored.byteLength, 240))),
    };
}

function captureTerminalRows(entry) {
    const buffer = entry?.term?.buffer?.active;
    const length = Number.isFinite(buffer?.length) ? buffer.length : 0;
    const rows = [];
    const limit = Math.min(length, TRACE_MAX_BUFFER_ROWS);
    for (let i = 0; i < limit; i += 1) {
        rows.push({
            bufferIndex: i,
            text: buffer?.getLine?.(i)?.translateToString?.(true) || '',
        });
    }
    const visibleRows = [...(entry?.el?.querySelectorAll?.('.xterm:not(.replay-shield) .xterm-rows > div') || [])]
        .slice(0, TRACE_MAX_VISIBLE_ROWS)
        .map((row, domIndex) => ({ domIndex, text: row.textContent || '' }));
    const viewport = entry?.el?.querySelector?.('.xterm-viewport');
    return {
        cols: entry?.term?.cols,
        rows: entry?.term?.rows,
        bufferLength: length,
        bufferRowsTruncated: length > rows.length,
        viewportY: buffer?.viewportY,
        baseY: buffer?.baseY,
        cursorX: buffer?.cursorX,
        cursorY: buffer?.cursorY,
        rows,
        visibleRows,
        visibleRowsTruncated: ((entry?.el?.querySelectorAll?.('.xterm:not(.replay-shield) .xterm-rows > div') || []).length || 0) > visibleRows.length,
        viewport: {
            scrollTop: viewport?.scrollTop,
            scrollHeight: viewport?.scrollHeight,
            clientHeight: viewport?.clientHeight,
        },
    };
}

function makeTraceId() {
    return 'snap-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8);
}

function concatBytes(chunks) {
    const total = chunks.reduce((sum, c) => sum + asBytes(c).byteLength, 0);
    const out = new Uint8Array(total);
    let off = 0;
    for (const chunk of chunks) {
        const bytes = asBytes(chunk);
        out.set(bytes, off);
        off += bytes.byteLength;
    }
    return out;
}

function startsWithAt(bytes, pattern, offset) {
    if (offset < 0 || offset + pattern.byteLength > bytes.byteLength) return false;
    for (let i = 0; i < pattern.byteLength; i += 1) {
        if (bytes[offset + i] !== pattern[i]) return false;
    }
    return true;
}

function cursorCupBytes(cursorRow, cursorCol) {
    if (!Number.isFinite(cursorRow) || !Number.isFinite(cursorCol)) return null;
    return encoder.encode(`\x1b[${cursorRow + 1};${cursorCol + 1}H`);
}

function stripLegacyTrailingCursorCup(snapshot, cursorRow, cursorCol) {
    const bytes = asBytes(snapshot);
    const cup = cursorCupBytes(cursorRow, cursorCol);
    if (!cup || cup.byteLength > bytes.byteLength) return snapshot;
    const offset = bytes.byteLength - cup.byteLength;
    if (!startsWithAt(bytes, cup, offset)) return snapshot;
    return bytes.slice(0, offset);
}

export function compactSnapshotFullScreenRedrawHistory(snapshot) {
    const bytes = asBytes(snapshot);
    let count = 0;
    let last = -1;
    for (let i = 0; i <= bytes.byteLength - FULL_SCREEN_REDRAW.byteLength; i += 1) {
        if (startsWithAt(bytes, FULL_SCREEN_REDRAW, i)) {
            count += 1;
            last = i;
            i += FULL_SCREEN_REDRAW.byteLength - 1;
        }
    }
    if (count <= 1) return snapshot;
    const start = startsWithAt(bytes, CLEAR_SAVED_ONLY, last - CLEAR_SAVED_ONLY.byteLength)
        ? last - CLEAR_SAVED_ONLY.byteLength
        : last;
    return bytes.slice(start);
}

export class TerminalSnapshotReplay {
    constructor(entry) {
        this.entry = entry;
        this.phase = 'live';
        this.snapshotBuffer = [];
        this.liveOutputBuffer = [];
        this.timer = null;
        this.maxTimer = null;
        this.cursorRow = null;
        this.cursorCol = null;
        this.suppressResize = false;
        this.waitingForWriteDrain = false;
        this.flushAfterWriteDrain = false;
        // Issue #8 (codex round-3 P1): transaction identity. A write
        // callback submitted by a PREVIOUS transaction on this same
        // object (double begin before the callback fired) must not act
        // for the new one — it would consume the new stash and settle
        // the replay early, stranding the new payload in snapshotBuffer.
        this.txSeq = 0;
        // Issue #8 (codex round-3 P1): the trailing confirmation is the
        // wire boundary between snapshot bytes and live output. Once it
        // arrived, later frames are LIVE output — mixing them into the
        // snapshot let the mode restore override newer program state
        // (e.g. a TUI exit sequence: ?1049l replayed, then stale
        // alternate+mouse forced back on top of it).
        this.snapshotIntakeClosed = false;
        this.trace = null;
        this.traceExpireTimer = null;
        // Visual shield covering the viewport while the replay's
        // clear+reset+rewrite runs underneath — the user keeps seeing the
        // old frame until the freshly replayed one is ready (one atomic
        // swap, no intermediate blank frame).
        this.shieldElement = null;
        this.shieldRemoveTimer = null;
        this.shieldRemoveRafs = [];
        this.shieldRemoveRafScheduled = false;
        this.shieldResizeDisposable = null;
        this.entry.onXtermWriteDrained = () => this.onXtermWriteDrained();
    }

    record(operation, phase, input = null, extra = null) {
        this.entry?.app?._recordTerminalOperation?.(this.entry, operation, { phase, input, extra });
    }

    armTrace({
        requestedBy = 'remote-debug',
        maxBytes = TRACE_MAX_BYTES,
        maxStages = TRACE_MAX_STAGES,
        maxOutbound = TRACE_MAX_OUTBOUND,
        ttlMs = TRACE_ARM_TTL_MS,
    } = {}) {
        this.clearTraceExpiryTimer();
        const traceId = makeTraceId();
        this.trace = {
            id: traceId,
            state: 'armed',
            requestedBy,
            sessionId: this.entry?.sessionId || null,
            createdAt: traceNow(),
            startedAt: null,
            completedAt: null,
            completionReason: null,
            maxBytes,
            maxStages,
            maxOutbound,
            droppedStages: 0,
            droppedOutboundData: 0,
            cursorRow: null,
            cursorCol: null,
            suppressResize: false,
            snapshotChunks: [],
            liveOutputChunks: [],
            outboundData: [],
            stages: [],
            rawSnapshot: null,
            compactedSnapshot: null,
            replayBytes: null,
        };
        if (ttlMs > 0) {
            this.traceExpireTimer = setTimeout(() => {
                if (!this.trace || this.trace.state !== 'armed') return;
                this.trace.state = 'expired';
                this.trace.completedAt = traceNow();
                this.trace.completionReason = 'arm-timeout';
                this.traceExpireTimer = null;
            }, ttlMs);
        }
        return { armed: true, traceId, state: 'armed' };
    }

    dumpTrace() {
        return this.trace ? JSON.parse(JSON.stringify(this.trace)) : null;
    }

    // Selector-projected trace for Remote Debug wire output. Unlike dumpTrace
    // (full deep clone for in-page diagnostics), this returns the compact
    // summary by default and expands large fields only per `selectors`, so the
    // response stays under the omts relay WS frame budget. See projectTrace.
    dumpTraceProjected(selectors = {}) {
        return this.trace ? projectTrace(this.trace, selectors) : null;
    }

    clearTrace() {
        this.clearTraceExpiryTimer();
        this.trace = null;
    }

    clearTraceExpiryTimer() {
        if (!this.traceExpireTimer) return;
        clearTimeout(this.traceExpireTimer);
        this.traceExpireTimer = null;
    }

    traceActive() {
        return this.trace && this.trace.state === 'capturing';
    }

    startTrace({ cursorRow, cursorCol, suppressResize }) {
        if (!this.trace || this.trace.state !== 'armed') return;
        this.clearTraceExpiryTimer();
        this.trace.state = 'capturing';
        this.trace.startedAt = traceNow();
        this.trace.cursorRow = Number.isFinite(cursorRow) ? cursorRow : null;
        this.trace.cursorCol = Number.isFinite(cursorCol) ? cursorCol : null;
        this.trace.suppressResize = suppressResize === true;
    }

    completeTrace(reason) {
        if (!this.trace || this.trace.state !== 'capturing') return;
        this.clearTraceExpiryTimer();
        this.trace.state = 'complete';
        this.trace.completedAt = traceNow();
        this.trace.completionReason = reason;
    }

    traceStage(name, extra = null) {
        if (!this.traceActive()) return;
        if (this.trace.stages.length >= this.trace.maxStages) {
            this.trace.droppedStages += 1;
            return;
        }
        this.trace.stages.push({
            name,
            timestamp: traceNow(),
            replayPhase: this.phase,
            extra,
            buffer: captureTerminalRows(this.entry),
        });
    }

    recordOutboundData(data, { filtered = null, sentData = null, sent = false } = {}) {
        if (!this.traceActive()) return;
        if (this.trace.outboundData.length >= this.trace.maxOutbound) {
            this.trace.droppedOutboundData += 1;
            return;
        }
        this.trace.outboundData.push({
            timestamp: traceNow(),
            replayPhase: this.phase,
            raw: traceBytes(data, this.trace.maxBytes),
            filtered: filtered == null ? null : traceBytes(filtered, this.trace.maxBytes),
            sentData: sentData == null ? null : traceBytes(sentData, this.trace.maxBytes),
            sent: sent === true,
        });
    }

    begin({ cursorRow = null, cursorCol = null, suppressResize = false } = {}) {
        // Round-5 S05: a disposed replay must not come back to life
        // (symmetric with the flush() guard).
        if (this.phase === 'disposed') return;
        // Issue #8 (codex round-2 P1): a stashed mode payload belongs to
        // ONE replay transaction — a second begin() (frozen double-buffer,
        // reconnect rebuild) must not inherit the previous transaction's
        // modes.
        this.pendingModes = null;
        // Codex round-3 P1: the bump invalidates any write callback the
        // previous transaction on this object still has queued inside
        // xterm (it must not consume THIS transaction's stash or settle
        // it). Order-wise the queued bytes still parse first — xterm's
        // write buffer is FIFO — so the new full-state snapshot repaints
        // over whatever the stale bytes painted; no drain wait needed.
        this.txSeq += 1;
        this.snapshotIntakeClosed = false;
        this.startTrace({ cursorRow, cursorCol, suppressResize });
        this.traceStage('begin-before', { cursorRow, cursorCol, suppressResize });
        this.record('snapshot-replay-begin', 'before', null, { cursorRow, cursorCol, suppressResize });
        this.clearTimers();
        // Codex round-4 P2: a settle-time scroll rAF from the PREVIOUS
        // transaction must not fire inside this one — it called
        // scrollToBottom() under a fresh selection freeze and re-enabled
        // auto-follow the user had just turned off.
        this._cancelPostRenderScroll();
        this.phase = 'snapshot_pending';
        this.intakeBytes = 0; // round-5 S04: the budget is PER CANDIDATE
        this.snapshotBuffer = [];
        this.liveOutputBuffer = [];
        this.waitingForWriteDrain = this.entry.xtermWritePending === true;
        this.flushAfterWriteDrain = false;
        this.cursorRow = Number.isFinite(cursorRow) ? cursorRow : null;
        this.cursorCol = Number.isFinite(cursorCol) ? cursorCol : null;
        this.suppressResize = suppressResize === true;
        this.entry.renderBuffer = [];
        this.entry.renderFlushPending = false;
        // A snapshot replaces the whole terminal state with bounded data, so
        // the output ACCOUNTING re-arms from scratch (R10) — but the PAUSE
        // itself survives (gitea#8 round-3 N05, contract :445): auto
        // recovery must never clear a watchdog pause; only an explicit
        // user resume action does.
        this.entry.outputWatchdogWindow = [];
        this.entry.outputWatchdogBacklogRemaining = 0;
        if (this.entry.clearRenderFlushTimer) this.entry.clearRenderFlushTimer();
        if (this.entry.frozenBuffer) this.entry.frozenBuffer = [];
        this.entry.deferredFullScreenRedraw = null;
        this.entry.deferredFullScreenRedrawTail = null;
        this.entry.deferredRedrawBytes = 0;
        this.maxTimer = setTimeout(() => this.flush(), 500);
        this.record('snapshot-replay-begin', 'after', null, { cursorRow, cursorCol, suppressResize });
        this.traceStage('begin-after', { cursorRow, cursorCol, suppressResize });
    }

    // ── Replay visual shield ────────────────────────────────────────────
    //
    // The replay flush runs term.clear()+term.reset() before rewriting the
    // full snapshot; without the shield that paints an intermediate blank
    // frame even when the end state is identical to the old one. The shield
    // is a visual-only clone of the current xterm viewport laid OVER the
    // live terminal (sibling of .xterm inside the per-session container),
    // removed after the replayed frame has painted. It is content-agnostic:
    // it never inspects or compares terminal text.

    _mountReplayShield() {
        const entry = this.entry;
        const termEl = entry?.term?.element;
        if (!termEl || typeof termEl.cloneNode !== 'function') return;
        const host = termEl.parentNode;
        if (!host || typeof host.appendChild !== 'function') return;
        // Consecutive replays reuse the already-mounted shield instead of
        // stacking clones — but a reveal scheduled by the PREVIOUS replay
        // must not fire mid-way through this one, so cancel it and re-arm
        // the safety valve.
        if (this.shieldElement && this.shieldElement.parentNode === host) {
            if (this.shieldRemoveTimer) {
                clearTimeout(this.shieldRemoveTimer);
                this.shieldRemoveTimer = setTimeout(() => this._removeReplayShield(), 800);
            }
            const cancel = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;
            for (const handle of this.shieldRemoveRafs) {
                try { cancel(handle); } catch (_) {}
            }
            this.shieldRemoveRafs = [];
            this.shieldRemoveRafScheduled = false;
            entry.replayShieldCount = (entry.replayShieldCount || 0) + 1;
            this.record('replay-shield', 'reused', null, {});
            return;
        }
        this._removeReplayShield(true);
        let shield;
        try {
            shield = termEl.cloneNode(true);
        } catch (_) {
            return;
        }
        if (!shield || typeof shield.classList?.add !== 'function') return;
        shield.classList.add('replay-shield');
        shield.setAttribute('aria-hidden', 'true');
        // The clone must not own focus or duplicate the accessibility tree:
        // strip the helpers textarea and the screen-reader tree.
        if (typeof shield.querySelectorAll === 'function') {
            shield.querySelectorAll('.xterm-helpers, .xterm-accessibility-tree')
                .forEach(node => node.remove());
        }
        // Canvas bitmaps do NOT survive cloneNode — copy them over so a
        // canvas-rendered session shows its last painted frame under the
        // shield instead of a transparent blank (DOM renderer has no
        // canvases and naturally skips this).
        let canvasesCopied = 0;
        if (typeof termEl.querySelectorAll === 'function' && typeof shield.querySelectorAll === 'function') {
            const sources = termEl.querySelectorAll('canvas');
            const targets = shield.querySelectorAll('canvas');
            if (sources.length === targets.length) {
                for (let i = 0; i < sources.length; i++) {
                    try {
                        const src = sources[i];
                        const dst = targets[i];
                        const w = src.width || dst.width;
                        const h = src.height || dst.height;
                        if (w && h && typeof dst.getContext === 'function') {
                            dst.width = w;
                            dst.height = h;
                            dst.getContext('2d').drawImage(src, 0, 0);
                            canvasesCopied += 1;
                        }
                    } catch (_) { /* a stale canvas must not abort the shield */ }
                }
            }
        }
        host.appendChild(shield);
        this.shieldElement = shield;
        // cloneNode keeps no scroll offsets; mirror the viewport scrollTop so
        // the frozen scrollbar thumb matches what the user was looking at.
        try {
            const srcViewport = typeof termEl.querySelector === 'function'
                ? termEl.querySelector('.xterm-viewport') : null;
            const dstViewport = typeof shield.querySelector === 'function'
                ? shield.querySelector('.xterm-viewport') : null;
            if (srcViewport && dstViewport) dstViewport.scrollTop = srcViewport.scrollTop;
        } catch (_) { /* visual only */ }
        entry.replayShieldCount = (entry.replayShieldCount || 0) + 1;
        // Any resize during the replay invalidates the frozen frame — drop
        // the shield immediately instead of showing a misaligned overlay.
        if (this.shieldResizeDisposable?.dispose) {
            try { this.shieldResizeDisposable.dispose(); } catch (_) {}
        }
        this.shieldResizeDisposable = typeof entry.term?.onResize === 'function'
            ? entry.term.onResize(() => this._removeReplayShield())
            : null;
        // Safety valve: never freeze the viewport for more than 800ms, even
        // if a write-drain callback is lost. Removal is idempotent, so this
        // and the post-write path simply race benignly.
        this.shieldRemoveTimer = setTimeout(() => this._removeReplayShield(), 800);
        this.record('replay-shield', 'mounted', null, { canvasesCopied });
    }

    _scheduleReplayShieldRemoval() {
        if (!this.shieldElement || this.shieldRemoveRafScheduled) return;
        this.shieldRemoveRafScheduled = true;
        const raf = typeof requestAnimationFrame === 'function'
            ? requestAnimationFrame.bind(globalThis)
            : (fn) => setTimeout(fn, 16);
        // Double rAF: the write callback fires when the parser consumed the
        // bytes; the freshly replayed frame is painted by the following
        // render pass(es), so reveal on the frame after next.
        const handle1 = raf(() => {
            const handle2 = raf(() => {
                this.shieldRemoveRafScheduled = false;
                this._removeReplayShield();
            });
            this.shieldRemoveRafs.push(handle2);
        });
        this.shieldRemoveRafs.push(handle1);
    }

    _removeReplayShield(silent = false) {
        if (this.shieldRemoveTimer) {
            clearTimeout(this.shieldRemoveTimer);
            this.shieldRemoveTimer = null;
        }
        const cancel = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;
        for (const handle of this.shieldRemoveRafs) {
            try { cancel(handle); } catch (_) {}
        }
        this.shieldRemoveRafs = [];
        this.shieldRemoveRafScheduled = false;
        if (this.shieldResizeDisposable?.dispose) {
            try { this.shieldResizeDisposable.dispose(); } catch (_) {}
            this.shieldResizeDisposable = null;
        }
        const shield = this.shieldElement;
        this.shieldElement = null;
        if (shield?.parentNode) {
            shield.parentNode.removeChild(shield);
            if (!silent) this.record('replay-shield', 'removed', null, {});
        }
    }

    /** Round-4 Q05: the user actively unfroze (selection dismissed,
     *  watchdog "continue") — a snapshot that exhausted its passive freeze
     *  budget gets a FRESH budget and an immediate flush attempt; without
     *  this, nothing would ever resume the candidate. */
    onUnfreeze() {
        if (this.phase === 'disposed' || this.phase === 'live') return;
        this.freezeWaits = 0;
        this.flush();
    }

    clearTimers() {
        if (this.timer) clearTimeout(this.timer);
        if (this.maxTimer) clearTimeout(this.maxTimer);
        if (this.freezeTimer) clearTimeout(this.freezeTimer); // N05 freeze-hold retry
        this.timer = null;
        this.maxTimer = null;
        this.freezeTimer = null;
    }

    // 2026-09-17 16s-loop incident: the CLASS-ENDING dispose() below is
    // the live one (a duplicate earlier definition used to shadow-read as
    // this one — round-5 observation: dead copy removed). A replay whose
    // entry got aborted mid-recovery survived across reconnect cycles
    // stuck at a non-live phase — gating the loading state and the
    // attach-snapshot refresh scheduling forever; the abort path must
    // dispose the stale replay so the next cycle starts clean.

    /** Round-4 Q06: bounded intake — overflow TERMINATES the candidate
     *  (never a truncated delivery presented as complete) and hands the
     *  terminal a fresh live replay, so output resumes through the normal
     *  hard-limited paths with a visible drop marker. */
    _intakeWithinCap(chunk) {
        this.intakeBytes = (this.intakeBytes || 0) + asBytes(chunk).byteLength;
        if (this.intakeBytes <= REPLAY_INTAKE_CAP_BYTES) return true;
        this.record('snapshot-replay-overflow', 'abort-candidate', chunk, {
            intakeBytes: this.intakeBytes,
        });
        this.dispose();
        const entry = this.entry;
        if (entry && !entry.disposed && entry.snapshotReplay === this) {
            entry.snapshotReplay = new TerminalSnapshotReplay(entry);
            // Round-5 S03: the candidate is DEAD — the attach-recovery
            // lifecycle it was part of must settle HERE, or the lingering
            // followup flag keeps the loading overlay up until the 15s
            // timer tears down a perfectly healthy connection (the
            // single-shot variant of the 16s-loop incident).
            entry.attachSnapshotRefreshFollowupPending = false;
            entry.attachSnapshotRefreshInFlight = false;
            entry.attachSnapshotRefreshScheduled = false;
            if (entry.attachSnapshotRefreshTimer) {
                clearTimeout(entry.attachSnapshotRefreshTimer);
                entry.attachSnapshotRefreshTimer = null;
            }
        }
        return false;
    }

    /** Issue #8: the trailing confirmation carries the snapshot's mode
     *  end-state AND marks the wire boundary after the snapshot bytes —
     *  everything that follows was generated after the snapshot commit.
     *  Stash the modes for the drain point (issue #8 fix proper) and
     *  close snapshot intake so later frames buffer as LIVE output
     *  (codex round-3 P1: they used to keep appending to snapshotBuffer,
     *  and the post-write mode restore then forced the snapshot-time
     *  modes back over output that had already legitimately exited the
     *  TUI). Atomic on purpose: stashing without closing (or the
     *  reverse) recreates one half of the bug. */
    noteSnapshotConfirmation(modes) {
        if (this.phase === 'disposed') return;
        this.pendingModes = modes;
        this.snapshotIntakeClosed = true;
    }

    handleOutput(chunk) {
        if (this.phase === 'live') return false;
        if (this.snapshotIntakeClosed) return this.handleLiveOutput(chunk);
        if (!this._intakeWithinCap(chunk)) return false;
        this.snapshotBuffer.push(chunk);
        if (this.traceActive()) {
            this.trace.snapshotChunks.push({
                index: this.trace.snapshotChunks.length,
                ...traceBytes(chunk, this.trace.maxBytes),
            });
        }
        this.record('snapshot-replay-output', 'buffered', chunk, { snapshotChunks: this.snapshotBuffer.length });
        if (this.timer) clearTimeout(this.timer);
        this.timer = setTimeout(() => this.flush(), 100);
        return true;
    }

    handleLiveOutput(chunk) {
        if (this.phase === 'live') return false;
        if (!this._intakeWithinCap(chunk)) return false;
        this.liveOutputBuffer.push(chunk);
        if (this.traceActive()) {
            this.trace.liveOutputChunks.push({
                index: this.trace.liveOutputChunks.length,
                ...traceBytes(chunk, this.trace.maxBytes),
            });
        }
        this.record('snapshot-replay-live-output', 'buffered', chunk, { liveChunks: this.liveOutputBuffer.length });
        return true;
    }

    // Post-reset DEC private modes that must survive a replay. Private xterm
    // state (no public modes getter); optional chaining degrades to "was off"
    // — the pre-fix behavior — on xterm upgrades that move it.
    readSendFocus(term) {
        try {
            return term?._core?.coreService?.decPrivateModes?.sendFocus === true;
        } catch (e) {
            return false;
        }
    }

    buildReplayBytes(sendFocus) {
        const rawSnapshot = concatBytes(this.snapshotBuffer);
        const snapshot = stripLegacyTrailingCursorCup(rawSnapshot, this.cursorRow, this.cursorCol);
        const compactedSnapshot = compactSnapshotFullScreenRedrawHistory(snapshot);
        const replayBytes = concatBytes([
            CLEAR_SAVED_LINES,
            BEGIN_SYNC,
            DISABLE_AUTOWRAP,
            compactedSnapshot,
            ENABLE_AUTOWRAP,
            END_SYNC,
            ...(sendFocus ? [RESTORE_FOCUS_REPORT] : []),
        ]);
        if (this.traceActive()) {
            this.trace.rawSnapshot = traceBytes(rawSnapshot, this.trace.maxBytes);
            this.trace.compactedSnapshot = traceBytes(compactedSnapshot, this.trace.maxBytes);
            this.trace.replayBytes = traceBytes(replayBytes, this.trace.maxBytes);
        }
        return replayBytes;
    }

    flush() {
        // Round-4 Q04: a disposed replay must never come back to life —
        // residual timer callbacks (freeze retries the dispose path could
        // not all cancel) stop here.
        if (this.phase === 'disposed') return;
        if (this.phase === 'live' || this.phase === 'snapshot_writing') return;
        // gitea#8 round-3 N05: the freeze gates apply to legacy snapshot
        // writes exactly as to V2 ones — a selection menu open or an
        // output-watchdog pause must not have its screen swapped by an
        // automatic replay flush (C4: X3's permission to CONSUME legacy
        // is not a permission to bypass the write gates). Bounded retry,
        // ~1.2s; exhaustion leaves the buffers queued and defers to the
        // resume path / a later flush trigger.
        if (this.entry.selectionFrozen === true || this.entry.splitFrozen === true || this.entry.outputWatchdogPaused === true) {
            if ((this.freezeWaits || 0) < 12) {
                this.freezeWaits = (this.freezeWaits || 0) + 1;
                // Round-4 Q04: at most ONE pending retry — a begin()'s
                // maxTimer chain and an output timer chain used to
                // overwrite the handle and leave a second live callback.
                if (this.freezeTimer) clearTimeout(this.freezeTimer);
                this.freezeTimer = setTimeout(() => {
                    this.freezeTimer = null;
                    this.flush();
                }, 100);
                return;
            }
            this.record('snapshot-replay-flush', 'freeze-hold', null, {});
            return;
        }
        if (this.waitingForWriteDrain) {
            this.flushAfterWriteDrain = true;
            this.record('snapshot-replay-flush', 'waiting-for-write-drain', null, {
                snapshotChunks: this.snapshotBuffer.length,
                liveChunks: this.liveOutputBuffer.length,
            });
            this.traceStage('waiting-for-write-drain', {
                snapshotChunks: this.snapshotBuffer.length,
                liveChunks: this.liveOutputBuffer.length,
            });
            return;
        }
        this.clearTimers();
        this.phase = 'snapshot_writing';
        this.freezeWaits = 0; // a future freeze gets a fresh bounded budget
        const term = this.entry.term;
        this.record('snapshot-replay-flush', 'before-clear-reset', null, {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        this.traceStage('before-clear-reset', {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        this._mountReplayShield();
        // Read BEFORE reset: after it the mode is already gone.
        const sendFocusBefore = this.readSendFocus(term);
        try { term.clear(); } catch (e) {}
        try { term.reset(); } catch (e) {}
        this.traceStage('after-clear-reset', {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        const bytes = this.buildReplayBytes(sendFocusBefore);
        this.record('snapshot-replay-flush', 'before-snapshot-write', bytes, {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        this.traceStage('before-snapshot-write', {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        // Codex round-3 P1: the callback only acts for the transaction
        // that SUBMITTED the write — a second begin() in between made
        // the stale callback consume the new transaction's stashed modes
        // and settle it early (its payload never left snapshotBuffer).
        // Codex round-4 P1: the legacy payload also joins the PHYSICAL
        // write-count barrier (xtermWritePendingCount — same protocol as
        // _writeTracked and the V2 writer). A bare term.write() let a NEW
        // transaction's sync clear+reset run AHEAD of these still-parsing
        // bytes: they re-entered the alternate buffer, the new (normal)
        // snapshot painted into it, and the drain-point verify then
        // flipped to an EMPTY normal screen (FIFO orders the bytes, not
        // the sync reset). With the count armed, begin() sees
        // xtermWritePending and defers this flush until the old bytes
        // really drained.
        const tx = this.txSeq;
        const entry = this.entry;
        entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1;
        entry.xtermWritePending = true;
        const doneWrite = () => {
            try {
                if (this.txSeq === tx) {
                    // Drain follow-ups FIRST, count release LAST: the verify
                    // write and the settle-released live chunks must join the
                    // count before this write's own unit returns, or the
                    // drain notification fires between them and a waiting new
                    // transaction's reset still jumps ahead of the verify
                    // bytes (same blank-screen class as above).
                    this.afterSnapshotWrite();
                }
            } finally {
                // PHYSICAL release even for a transaction-stale callback or
                // an unexpected throw in the follow-ups (codex round-5
                // hardening: a skipped release pins xtermWritePending forever
                // and every later begin defers its flush — livelock).
                // (gitea#8 round-4 Q03: an early zero lets the next writer's
                // reset jump ahead of a still-parsing write.)
                entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1);
                entry.xtermWritePending = entry.xtermWritePendingCount > 0;
                if (!entry.xtermWritePending && entry.onXtermWriteDrained) entry.onXtermWriteDrained();
            }
        };
        // A 256 KiB replay as ONE write monopolises xterm for that whole
        // parse in one task (its 12 ms yield budget only applies between
        // writes). Feed the same bytes as ordered slices; xterm keeps parser
        // state across write() calls and FIFO preserves the byte order.
        // Submit them all synchronously: chaining from the previous slice's
        // callback lets an unrelated live write slip into the middle of the
        // snapshot.
        const slicer = typeof window !== 'undefined'
            && window.__omtTerminalOutput
            && window.__omtTerminalOutput.chunkWriteSlices;
        const slices = slicer ? slicer(bytes) : [bytes];
        for (let i = 0; i < slices.length; i++) {
            term.write(slices[i], i === slices.length - 1 ? doneWrite : undefined);
        }
    }

    onXtermWriteDrained() {
        if (this.phase === 'disposed' || !this.waitingForWriteDrain) return;
        this.waitingForWriteDrain = false;
        if (this.flushAfterWriteDrain || this.snapshotBuffer.length > 0) {
            this.flushAfterWriteDrain = false;
            this.flush();
        }
    }

    afterSnapshotWrite() {
        if (this.phase === 'disposed') return;
        this.record('snapshot-replay-write', 'after-snapshot-write-drain', null, {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        this.traceStage('after-snapshot-write-drain', {
            snapshotChunks: this.snapshotBuffer.length,
            liveChunks: this.liveOutputBuffer.length,
        });
        // Issue #8 fix: the snapshot bytes have PHYSICALLY drained — the
        // one point where the terminal's post-replay mode state is final.
        // Verify it against the holder-reported end-state (stashed by the
        // trailing confirmation) and force-restore any divergence BEFORE
        // settle() releases the buffered live output (it must land on the
        // corrected buffer). Local writes only; nothing goes to the PTY.
        // Codex round-2 P1: the stash lives on THIS replay object (per
        // transaction; begin() clears it, dispose drops it with the
        // object) — an entry-level stash leaked modes across replays.
        if (this.pendingModes) {
            const modes = this.pendingModes;
            this.pendingModes = null;
            this.entry.app?._snapshotModesVerifyRestore?.(this.entry, this.entry.term, modes);
        }
        this._scheduleReplayShieldRemoval();
        this.settle();
    }

    settle() {
        if (this.phase === 'disposed') return;
        this.phase = 'live';
        this.entry.app?._attachDiag?.(this.entry.sessionId, 'snapshot_applied', { path: 'legacy' });
        // Legacy 快照落屏完成 = 恢复真正完成(预算回满点,r3 review P2)。
        this.entry.app?._refillSnapshotRecoveryBudget?.(this.entry);
        if (!this.suppressResize && this.entry.scheduler) {
            this.entry.scheduler.requestFit('snapshot-replay');
        }
        const attachFollowupPending = this.entry.attachSnapshotRefreshFollowupPending === true;
        if (attachFollowupPending) {
            this.entry.attachSnapshotRefreshFollowupPending = false;
            // The follow-up is a second full snapshot. Only re-request when the
            // surface geometry moved away from the one the first replay was
            // rendered for; otherwise the extra round buys nothing and keeps
            // the attach overlay (and the relay-first P2P gate) waiting.
            const req = this.entry.attachSnapshotRequestedGeometry;
            const cols = this.entry.term?.cols;
            const rows = this.entry.term?.rows;
            const geometryMoved = !req
                || !Number.isInteger(cols) || !Number.isInteger(rows)
                || cols <= 0 || rows <= 0
                || req.cols !== cols || req.rows !== rows;
            if (geometryMoved) {
                if (this.entry.scheduler) {
                    this.entry.scheduler.requestFit('attach-snapshot-followup');
                }
                this.record('attach-snapshot-refresh', 'followup-schedule', null, {
                    reason: 'attach-followup',
                    requestedCols: req?.cols,
                    requestedRows: req?.rows,
                    cols,
                    rows,
                });
                this.entry.app?._scheduleAttachSnapshotRefresh?.(
                    this.entry.sessionId,
                    this.entry,
                    'attach-followup',
                );
            } else {
                this.record('attach-snapshot-refresh', 'followup-skipped-geometry-stable', null, {
                    cols,
                    rows,
                });
            }
        }
        const live = this.liveOutputBuffer;
        this.liveOutputBuffer = [];
        this.record('snapshot-replay-settle', 'before-live-replay', null, { liveChunks: live.length });
        this.traceStage('before-live-replay', { liveChunks: live.length });
        for (const chunk of live) {
            this.entry.appendLiveOutput(chunk);
        }
        if (this.entry.rendererKind === 'canvas') {
            const restored = this.entry.app?._restoreCanvasRenderer?.(
                this.entry,
                { defer: false, reason: 'snapshot-replay-settle' },
            );
            if (!restored) {
                const rows = this.entry.term?.rows;
                if (Number.isFinite(rows) && rows > 0) {
                    try { this.entry.term.refresh(0, rows - 1); } catch (e) {}
                }
            }
        }
        const ss = this.entry.scrollState;
        if (ss && ss.shouldFollow(this.entry.term)) {
            ss.scrollToBottom(this.entry.term);
            this._schedulePostRenderScroll(ss);
        }
        // Completion must not ride a paint callback: a hidden tab's rAF never
        // fires, so the loading state never cleared and the reconnect-attempt
        // timeout tore HEALTHY connections every 15s (2026-09-17 16s-loop —
        // every tab in the shell looped for an hour and healed simultaneously
        // on window focus). Scroll polish stays in the rAF; the loading/
        // reconnect state machine advances synchronously in BOTH branches.
        this.entry.app?._syncSessionLoadingVisibility?.(this.entry.sessionId, this.entry);
        this.record('snapshot-replay-settle', 'after-live-replay', null, { liveChunks: live.length });
        this.traceStage('after-live-replay', { liveChunks: live.length });
        this.completeTrace('settled');
    }

    _schedulePostRenderScroll(ss) {
        this._cancelPostRenderScroll();
        const raf = typeof requestAnimationFrame === 'function' ? requestAnimationFrame : (cb) => setTimeout(cb, 0);
        this._postRenderScrollRaf = raf(() => {
            this._postRenderScrollRaf = null;
            // Codex round-4 P2: re-check at FIRE time, not schedule time —
            // the user may have turned auto-follow off (scrollToBottom
            // re-enables it) or entered a freeze in the frame between;
            // and a new transaction may have begun under us.
            if (this.phase !== 'disposed'
                && this.entry.selectionFrozen !== true
                && this.entry.splitFrozen !== true
                && this.entry.outputWatchdogPaused !== true
                && ss.shouldFollow(this.entry.term)) {
                ss.scrollToBottom(this.entry.term);
                this.entry.app?._syncSessionLoadingVisibility?.(this.entry.sessionId, this.entry);
            }
        });
    }

    _cancelPostRenderScroll() {
        if (this._postRenderScrollRaf) {
            const cancel = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;
            cancel(this._postRenderScrollRaf);
            this._postRenderScrollRaf = null;
        }
    }

    dispose() {
        this.clearTimers();
        this._cancelPostRenderScroll();
        this._removeReplayShield(true);
        this.snapshotBuffer = [];
        this.liveOutputBuffer = [];
        this.waitingForWriteDrain = false;
        this.flushAfterWriteDrain = false;
        if (this.traceActive()) this.completeTrace('disposed');
        this.clearTraceExpiryTimer();
        this.phase = 'disposed';
        if (this.entry.onXtermWriteDrained) this.entry.onXtermWriteDrained = null;
    }
}

function clampRange(range, len) {
    if (!Array.isArray(range) || range.length < 2) return null;
    const start = Math.floor(Number(range[0]));
    const limit = Math.floor(Number(range[1]));
    if (!Number.isFinite(start) || !Number.isFinite(limit) || start < 0 || limit <= 0 || start >= len) {
        return null;
    }
    return { start, end: Math.min(len, start + limit) };
}

function projectTraceBytes(tb, expand) {
    if (!tb || typeof tb !== 'object') return null;
    const out = {
        length: tb.length,
        storedLength: tb.storedLength,
        truncated: tb.truncated === true,
        hash: tb.hash,
        preview: tb.preview,
    };
    if (expand) out.base64 = tb.base64;
    return out;
}

function projectChunkList(chunks, expand) {
    if (!Array.isArray(chunks)) return [];
    return chunks.map((c) => {
        const out = {
            index: c.index,
            length: c.length,
            storedLength: c.storedLength,
            truncated: c.truncated === true,
            hash: c.hash,
        };
        if (expand) {
            out.base64 = c.base64;
            out.preview = c.preview;
        }
        return out;
    });
}

function projectOutboundList(entries, range) {
    if (!Array.isArray(entries)) return [];
    const len = entries.length;
    let expandStart = -1;
    let expandEnd = -1;
    if (range) {
        const clamped = clampRange(range, len);
        if (clamped) {
            expandStart = clamped.start;
            expandEnd = Math.min(clamped.end, clamped.start + TRACE_OUTBOUND_MAX_FETCH);
        }
    }
    return entries.map((entry, index) => {
        const expand = index >= expandStart && index < expandEnd;
        return {
            index,
            timestamp: entry.timestamp,
            replayPhase: entry.replayPhase,
            sent: entry.sent === true,
            raw: projectTraceBytes(entry.raw, expand),
            filtered: entry.filtered ? projectTraceBytes(entry.filtered, expand) : null,
            sentData: entry.sentData ? projectTraceBytes(entry.sentData, expand) : null,
        };
    });
}

function projectStageBuffer(buffer, includeBuffer, includeVisible) {
    if (!buffer || typeof buffer !== 'object') return null;
    const rows = Array.isArray(buffer.rows) ? buffer.rows : [];
    const visibleRows = Array.isArray(buffer.visibleRows) ? buffer.visibleRows : [];
    const rowsText = rows.map((r) => (r && typeof r.text === 'string' ? r.text : '')).join('\n');
    const out = {
        cols: buffer.cols,
        bufferLength: buffer.bufferLength,
        bufferRowsTruncated: buffer.bufferRowsTruncated === true,
        viewportY: buffer.viewportY,
        baseY: buffer.baseY,
        cursorX: buffer.cursorX,
        cursorY: buffer.cursorY,
        rowsCount: rows.length,
        rowsHash: fnv1aBytes(encoder.encode(rowsText)),
        visibleRowsCount: visibleRows.length,
        visibleRowsTruncated: buffer.visibleRowsTruncated === true,
        viewport: buffer.viewport || null,
    };
    if (includeBuffer) out.rows = rows;
    if (includeVisible) out.visibleRows = visibleRows;
    return out;
}

// Project a full in-memory trace into a wire-safe shape. The default (empty
// selectors) returns a compact summary: every large byte field is reduced to
// {length, storedLength, truncated, hash, preview} (no base64) and every stage
// buffer is reduced to geometry + rowsCount/rowsHash (no row text). Selectors
// expand specific fields on demand so each response stays under the relay's WS
// frame budget. If a selector combination still overflows the budget, returns a
// structured error object (does not throw) so the operator can narrow and retry.
export function projectTrace(trace, selectors = {}) {
    if (!trace || typeof trace !== 'object') return null;
    const safe = selectors && typeof selectors === 'object' ? selectors : {};
    const allStages = Array.isArray(trace.stages) ? trace.stages : [];
    const stageRangeGiven = Array.isArray(safe.stageRange);
    const stageClamped = stageRangeGiven ? clampRange(safe.stageRange, allStages.length) : null;
    // stageClamped non-null: slice. stageRangeGiven but clamped null (out of range / invalid):
    // empty. No stageRange at all: every stage, geometry only.
    const selectedStages = stageClamped
        ? allStages.slice(stageClamped.start, stageClamped.end)
        : (stageRangeGiven ? [] : allStages);
    // Row/visible text only expands when a stageRange pins which stages to enrich;
    // without stageRange the response is always geometry-only (safe default).
    const includeBuffer = stageClamped !== null && safe.stageInclude === 'buffer';
    const includeVisible = stageClamped !== null && safe.stageInclude === 'visible';

    const result = {
        id: trace.id,
        state: trace.state,
        requestedBy: trace.requestedBy ?? null,
        sessionId: trace.sessionId ?? null,
        createdAt: trace.createdAt ?? null,
        startedAt: trace.startedAt ?? null,
        completedAt: trace.completedAt ?? null,
        completionReason: trace.completionReason ?? null,
        cursorRow: trace.cursorRow ?? null,
        cursorCol: trace.cursorCol ?? null,
        suppressResize: trace.suppressResize === true,
        maxBytes: trace.maxBytes,
        maxStages: trace.maxStages,
        maxOutbound: trace.maxOutbound,
        droppedStages: trace.droppedStages ?? 0,
        droppedOutboundData: trace.droppedOutboundData ?? 0,
        rawSnapshot: projectTraceBytes(trace.rawSnapshot, safe.includeRawSnapshot === true),
        compactedSnapshot: projectTraceBytes(trace.compactedSnapshot, safe.includeCompactedSnapshot === true),
        replayBytes: projectTraceBytes(trace.replayBytes, safe.includeReplayBytes === true),
        snapshotChunks: projectChunkList(trace.snapshotChunks, safe.includeSnapshotChunks === true),
        liveOutputChunks: projectChunkList(trace.liveOutputChunks, safe.includeLiveOutputChunks === true),
        outboundData: projectOutboundList(trace.outboundData, safe.outboundRange),
        stages: selectedStages.map((stage) => ({
            name: stage.name,
            timestamp: stage.timestamp,
            replayPhase: stage.replayPhase,
            extra: stage.extra ?? null,
            buffer: projectStageBuffer(stage.buffer, includeBuffer, includeVisible),
        })),
        stageRange: stageClamped ? [stageClamped.start, stageClamped.end - stageClamped.start] : null,
    };

    const byteLength = encoder.encode(JSON.stringify(result)).length;
    if (byteLength > OMT_TRACE_PROJECTED_MAX_BYTES) {
        return {
            error: 'projected trace exceeds frame budget',
            byteLength,
            budget: OMT_TRACE_PROJECTED_MAX_BYTES,
            traceId: trace.id ?? null,
            state: trace.state ?? null,
            suggestion: 'narrow stageRange / outboundRange, or split include* flags across separate calls',
        };
    }
    return result;
}

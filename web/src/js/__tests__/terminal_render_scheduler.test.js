import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { TerminalRenderScheduler } from '../terminal_render_scheduler.js';

function makeEntry({ visible = true, cols = 80, rows = 24, rendererKind = 'dom' } = {}) {
    const term = {
        cols,
        rows,
        refresh: vi.fn(),
    };
    return {
        sessionId: 'sid',
        rendererKind,
        term,
        fitAddon: {
            fit: vi.fn(() => {}),
        },
        el: {
            offsetWidth: visible ? 800 : 0,
            offsetHeight: visible ? 400 : 0,
            style: { display: visible ? 'block' : 'none' },
        },
        scrollState: {
            shouldFollow: vi.fn(() => true),
            scrollToBottom: vi.fn(),
        },
        sendResize: vi.fn(),
        app: {
            _syncSessionLoadingVisibility: vi.fn(),
        },
    };
}

describe('TerminalRenderScheduler', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it('coalesces multiple requests into one fit', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.requestFit('a');
        scheduler.requestFit('b');
        vi.runAllTimers();
        expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
    });

    it('holds local and remote dimensions during Normal View resize and fits once at settle', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.recordResizeRequested(80, 24);
        scheduler.confirmPtyGeometry(80, 24);
        entry.fitAddon.fit.mockImplementation(() => {
            entry.term.cols = 120;
            entry.term.rows = 30;
            scheduler.requestResizeObserved('xterm-onresize');
        });

        entry.app._normalWindowResizePending = true;
        for (let frame = 0; frame < 5; frame++) {
            scheduler.requestResizeObserved('resize-observer');
            vi.runAllTimers();
        }
        scheduler.requestFit('visual-viewport', { sendResize: false });
        vi.runAllTimers();
        expect(entry.fitAddon.fit).not.toHaveBeenCalled();
        expect(entry.sendResize).not.toHaveBeenCalled();

        entry.app._normalWindowResizePending = false;
        scheduler.requestFit('window-resize');
        vi.runAllTimers();
        expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
        expect(entry.sendResize).toHaveBeenCalledExactlyOnceWith(120, 30);
    });

    it('does not fit hidden terminal and marks needsResizeOnShow', () => {
        const entry = makeEntry({ visible: false });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.requestFit('hidden');
        vi.runAllTimers();
        expect(entry.fitAddon.fit).not.toHaveBeenCalled();
        expect(entry.needsResizeOnShow).toBe(true);
    });

    it('sends resize only when geometry changed', () => {
        const entry = makeEntry({ cols: 80, rows: 24 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 80;
        scheduler.lastRows = 24;
        scheduler.requestFit('same');
        vi.runAllTimers();
        expect(entry.sendResize).not.toHaveBeenCalled();
        entry.term.cols = 100;
        scheduler.requestFit('changed');
        vi.runAllTimers();
        expect(entry.sendResize).toHaveBeenCalledWith(100, 24);
    });

    it('re-sends an unconfirmed geometry even when cols match lastCols', () => {
        // Regression: the browser sent 162x54 (lastCols) but omtc only ever
        // confirmed 138x58 — the 162 resize was suppressed mid-sidebar-drag or
        // lost during a WS reconnect, so the PTY still renders for 138 cols.
        // cols === lastCols, so the old guard skipped the re-send and the
        // desync persisted until a manual resize. The flush must re-send while
        // the geometry stays unconfirmed. (This fixture sets lastCols by hand,
        // so pendingOwnResize is false — the re-send here rides on the
        // 'files-view-switch' whitelist reason; the full steal/self-heal
        // matrix lives in the "PTY geometry steal gate" block below.)
        const entry = makeEntry({ cols: 162, rows: 54 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 162;
        scheduler.lastRows = 54;
        scheduler.confirmPtyGeometry(138, 58);
        expect(scheduler.hasUnconfirmedPtyGeometry()).toBe(true);

        scheduler.requestFit('files-view-switch');
        vi.runAllTimers();
        expect(entry.sendResize).toHaveBeenCalledWith(162, 54);

        // Once omtc confirms the re-sent geometry, same-size flushes stop re-sending.
        scheduler.confirmPtyGeometry(162, 54);
        entry.sendResize.mockClear();
        scheduler.requestFit('files-view-switch');
        vi.runAllTimers();
        expect(entry.sendResize).not.toHaveBeenCalled();
    });

    it('does not re-send an unconfirmed geometry while resize send is suppressed', () => {
        const entry = makeEntry({ cols: 162, rows: 54 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 162;
        scheduler.lastRows = 54;
        scheduler.confirmPtyGeometry(138, 58);
        // Suppressed flush (e.g. mid-sidebar-drag) must not spam omtc; the
        // next unsuppressed flush is where reconciliation happens.
        scheduler.requestFit('sidebar-resize', { sendResize: false });
        vi.runAllTimers();
        expect(entry.sendResize).not.toHaveBeenCalled();
    });

    it('does not mark geometry as sent when resize send is unavailable', () => {
        const entry = makeEntry({ cols: 100, rows: 30 });
        entry.sendResize = vi.fn(() => false);
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('session-visible-before-ws');
        vi.runAllTimers();

        expect(entry.sendResize).toHaveBeenCalledWith(100, 30);
        expect(scheduler.lastCols).toBeNull();
        expect(scheduler.lastRows).toBeNull();

        entry.sendResize = vi.fn(() => true);
        scheduler.requestFit('ws-open');
        vi.runAllTimers();

        expect(entry.sendResize).toHaveBeenCalledWith(100, 30);
        expect(scheduler.lastCols).toBe(100);
        expect(scheduler.lastRows).toBe(30);
    });

    it('carries forced resize through a queued fit request', () => {
        const entry = makeEntry({ cols: 80, rows: 24 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 80;
        scheduler.lastRows = 24;

        scheduler.requestFit('manual-refit', { forceResize: true });
        vi.runAllTimers();

        expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
        expect(entry.sendResize).toHaveBeenCalledWith(80, 24);
    });

    it('does not force resize while hidden', () => {
        const entry = makeEntry({ visible: false, cols: 80, rows: 24 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 80;
        scheduler.lastRows = 24;

        scheduler.flush({ forceResize: true });

        expect(entry.needsResizeOnShow).toBe(true);
        expect(entry.fitAddon.fit).not.toHaveBeenCalled();
        expect(entry.sendResize).not.toHaveBeenCalled();
    });

    it('can flush a fit without sending resize', () => {
        const entry = makeEntry({ cols: 80, rows: 24 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 40;
        scheduler.lastRows = 12;

        scheduler.flush({ sendResize: false });

        expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
        expect(entry.sendResize).not.toHaveBeenCalled();
        expect(scheduler.lastCols).toBe(40);
        expect(scheduler.lastRows).toBe(12);
    });

    it('refreshes Android Chrome DOM renderer after measured fit', () => {
        const entry = makeEntry({ rendererKind: 'dom-android-chrome' });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.requestFit('android');
        vi.runAllTimers();
        expect(entry.term.refresh).toHaveBeenCalledWith(0, entry.term.rows - 1);
    });

    it('refreshes canvas rows when a hidden terminal resurfaces', () => {
        const entry = makeEntry({ rendererKind: 'canvas' });
        const scheduler = new TerminalRenderScheduler(entry);

        for (const reason of ['files-view-switch', 'session-visible', 'session-reuse']) {
            entry.term.refresh.mockClear();
            scheduler.requestFit(reason);
            vi.runAllTimers();
            expect(entry.term.refresh).toHaveBeenCalledWith(0, entry.term.rows - 1);
        }
    });

    it('keeps a canvas resurfacing repaint across coalesced resize observations', () => {
        const entry = makeEntry({ rendererKind: 'canvas' });
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('session-visible');
        scheduler.requestFit('xterm-onresize');
        vi.runAllTimers();

        expect(entry.term.refresh).toHaveBeenCalledWith(0, entry.term.rows - 1);
    });

    it('keeps a canvas repaint pending until the terminal is measurable', () => {
        const entry = makeEntry({ rendererKind: 'canvas', visible: false });
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('session-visible');
        vi.runAllTimers();
        expect(entry.term.refresh).not.toHaveBeenCalled();

        entry.el.style.display = 'block';
        entry.el.offsetWidth = 800;
        entry.el.offsetHeight = 400;
        scheduler.flush();

        expect(entry.term.refresh).toHaveBeenCalledWith(0, entry.term.rows - 1);
    });

    it('does not force a full canvas refresh for ordinary geometry observations', () => {
        const entry = makeEntry({ rendererKind: 'canvas' });
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('xterm-onresize');
        vi.runAllTimers();

        expect(entry.term.refresh).not.toHaveBeenCalled();
    });

    it('preserves bottom follow after fit', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.requestFit('follow');
        vi.runAllTimers();
        expect(entry.scrollState.shouldFollow).toHaveBeenCalledWith(entry.term);
        expect(entry.scrollState.scrollToBottom).toHaveBeenCalledWith(entry.term);
    });

    it('re-anchors the xterm viewport scrollTop after a hidden session resurfaces', () => {
        // Regression: a session hidden via display:none keeps its xterm
        // viewport scrollTop frozen at the hide-time position while output
        // advances the buffer's ydisp. On switch-back the first user scroll
        // jumped the view back to where the session was hidden. The first
        // visible flush after a hidden period must force the viewport to
        // re-measure and re-anchor scrollTop to the live ydisp.
        const entry = makeEntry();
        entry.term._core = { viewport: { syncScrollArea: vi.fn() } };
        const scheduler = new TerminalRenderScheduler(entry);

        // Flush attempts while hidden arm the resync.
        entry.el.style.display = 'none';
        entry.el.offsetWidth = 0;
        entry.el.offsetHeight = 0;
        scheduler.requestFit('resize-observer');
        vi.runAllTimers();
        expect(entry.needsResizeOnShow).toBe(true);
        expect(entry.term._core.viewport.syncScrollArea).not.toHaveBeenCalled();

        // Resurface flush repairs the stale viewport anchor.
        entry.el.style.display = 'block';
        entry.el.offsetWidth = 800;
        entry.el.offsetHeight = 400;
        scheduler.requestFit('session-visible');
        vi.runAllTimers();
        expect(entry.term._core.viewport.syncScrollArea).toHaveBeenCalledWith(true);

        // Later flushes on a continuously visible terminal leave it alone.
        entry.term._core.viewport.syncScrollArea.mockClear();
        scheduler.requestFit('session-reuse');
        vi.runAllTimers();
        expect(entry.term._core.viewport.syncScrollArea).not.toHaveBeenCalled();
    });

    it('disarms xterm viewport _ignoreNextScrollEvent after the re-anchor', () => {
        // Regression (observed live on e2e): the re-anchor assignment runs
        // under xterm's _ignoreNextScrollEvent flag, but Chromium does not
        // reliably dispatch the scroll event that would consume it right
        // after the element un-hides. The stuck flag then swallows the
        // user's first wheel scroll (amount 0). The resurface flush must
        // disarm the flag; if the event does arrive late, the re-anchored
        // scrollTop maps to the current ydisp and yields amount 0 — the
        // same no-op the flag would have produced.
        const entry = makeEntry();
        entry.term._core = {
            viewport: {
                syncScrollArea: vi.fn(),
                _ignoreNextScrollEvent: true,
            },
        };
        const scheduler = new TerminalRenderScheduler(entry);

        entry.el.style.display = 'none';
        entry.el.offsetWidth = 0;
        entry.el.offsetHeight = 0;
        scheduler.requestFit('resize-observer');
        vi.runAllTimers();

        entry.el.style.display = 'block';
        entry.el.offsetWidth = 800;
        entry.el.offsetHeight = 400;
        scheduler.requestFit('session-visible');
        vi.runAllTimers();
        expect(entry.term._core.viewport._ignoreNextScrollEvent).toBe(false);
    });

    it('never touches the xterm viewport when the terminal did not go hidden', () => {
        const entry = makeEntry();
        entry.term._core = { viewport: { syncScrollArea: vi.fn() } };
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('ws-open');
        vi.runAllTimers();

        expect(entry.term._core.viewport.syncScrollArea).not.toHaveBeenCalled();
    });

    it('resyncs the viewport even when the app cleared needsResizeOnShow itself', () => {
        // connectTerminal's live-WS path clears entry.needsResizeOnShow and
        // calls flush() directly — the scheduler-side flag must still trigger
        // the viewport repair.
        const entry = makeEntry();
        entry.term._core = { viewport: { syncScrollArea: vi.fn() } };
        const scheduler = new TerminalRenderScheduler(entry);

        entry.el.style.display = 'none';
        entry.el.offsetWidth = 0;
        entry.el.offsetHeight = 0;
        scheduler.flush();
        expect(entry.needsResizeOnShow).toBe(true);

        entry.el.style.display = 'block';
        entry.el.offsetWidth = 800;
        entry.el.offsetHeight = 400;
        entry.needsResizeOnShow = false; // app-side clear before direct flush
        scheduler.flush({ forceResize: false });
        expect(entry.term._core.viewport.syncScrollArea).toHaveBeenCalledWith(true);
    });

    it('re-checks loading visibility after a visible fit flush settles', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.requestFit('attach-snapshot-followup');
        vi.runAllTimers();

        expect(entry.app._syncSessionLoadingVisibility).toHaveBeenCalledWith(entry.sessionId, entry);
    });

    it('routes xterm resize observations through the same fit queue', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.requestResizeObserved('xterm-onresize');
        scheduler.requestResizeObserved('xterm-onresize-again');
        vi.runAllTimers();
        expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
    });

    it('keeps requested geometry separate from omtc-confirmed PTY geometry', () => {
        const entry = makeEntry({ cols: 100, rows: 30 });
        const scheduler = new TerminalRenderScheduler(entry);

        scheduler.flush();

        expect(scheduler.lastCols).toBe(100);
        expect(scheduler.lastRows).toBe(30);
        expect(scheduler.matchesConfirmedPtyGeometry(100, 30)).toBe(false);

        expect(scheduler.confirmPtyGeometry(100, 30)).toBe(true);
        expect(scheduler.matchesConfirmedPtyGeometry(100, 30)).toBe(true);
    });

    it('invalidates confirmed PTY geometry without discarding requested geometry', () => {
        const entry = makeEntry({ cols: 100, rows: 30 });
        const scheduler = new TerminalRenderScheduler(entry);
        scheduler.lastCols = 100;
        scheduler.lastRows = 30;
        scheduler.confirmPtyGeometry(100, 30);

        scheduler.invalidatePtyGeometry();

        expect(scheduler.lastCols).toBe(100);
        expect(scheduler.lastRows).toBe(30);
        expect(scheduler.matchesConfirmedPtyGeometry(100, 30)).toBe(false);
    });

    it('records an explicit recovery resize as requested geometry', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);

        expect(scheduler.recordResizeRequested(153, 46)).toBe(true);
        expect(scheduler.lastCols).toBe(153);
        expect(scheduler.lastRows).toBe(46);
        expect(scheduler.recordResizeRequested(0, 46)).toBe(false);
        expect(scheduler.lastCols).toBe(153);
        expect(scheduler.lastRows).toBe(46);
    });

    it('detects requested geometry that never received an omtc confirmation', () => {
        const entry = makeEntry();
        const scheduler = new TerminalRenderScheduler(entry);

        expect(scheduler.hasUnconfirmedPtyGeometry()).toBe(false);
        scheduler.recordResizeRequested(100, 30);
        expect(scheduler.hasUnconfirmedPtyGeometry()).toBe(true);
        scheduler.confirmPtyGeometry(80, 24);
        expect(scheduler.hasUnconfirmedPtyGeometry()).toBe(true);
        scheduler.confirmPtyGeometry(100, 30);
        expect(scheduler.hasUnconfirmedPtyGeometry()).toBe(false);
    });

    // PTY geometry ownership (last-human-action-wins): a foreign confirm
    // (another observer resized the shared PTY) must NOT be auto-stolen back
    // by an automatic flush. Only human-action reasons, an explicit
    // allowPtySteal flush, or our own still-unconfirmed resize may (re)send.
    describe('PTY geometry steal gate', () => {
        // Foreign-stale state: we last sent 80x24, omtc confirmed another
        // observer's 138x58, and our own send has been receipted (no
        // pendingOwnResize). Local geometry is unchanged.
        function makeForeignStaleScheduler({ cols = 80, rows = 24 } = {}) {
            const entry = makeEntry({ cols, rows });
            const scheduler = new TerminalRenderScheduler(entry);
            entry.sendResize = vi.fn(() => true);
            scheduler.recordResizeRequested(cols, rows);
            scheduler.confirmPtyGeometry(138, 58);
            entry.sendResize.mockClear();
            return { entry, scheduler };
        }

        it('does not steal a foreign-confirmed geometry on automatic reasons', () => {
            // 'window-resize' belongs here: visibilitychange→doRefit /
            // pageshow / orientation returns ride it, and a phone toggling
            // network hits those incidentally — not resize intent. A REAL
            // window resize changes local geometry and sends via the
            // changed-geometry path instead.
            for (const reason of ['ws-open', 'xterm-onresize', 'snapshot-replay', 'resize-observer', 'attach-snapshot-followup', 'window-resize']) {
                const { entry, scheduler } = makeForeignStaleScheduler();
                scheduler.requestFit(reason);
                vi.runAllTimers();
                expect(entry.sendResize, reason).not.toHaveBeenCalled();
            }
        });

        it.each([
            'session-visible', 'session-reuse', 'font-settings',
            'manual', 'manual-refit', 'files-view-switch',
        ])('re-asserts local geometry for human reason %s', (reason) => {
            const { entry, scheduler } = makeForeignStaleScheduler();
            scheduler.requestFit(reason);
            vi.runAllTimers();
            expect(entry.sendResize).toHaveBeenCalledWith(80, 24);
        });

        it('does not inherit a consumed human reason into a later bare flush', () => {
            // Regression shape: an old flush implementation kept lastReason
            // forever, so any direct flush() — including reconnect-era ones —
            // silently inherited a human reason from hours earlier and stole.
            const { entry, scheduler } = makeForeignStaleScheduler();
            scheduler.requestFit('session-visible');
            vi.runAllTimers(); // consumes the latched human steal (sends — allowed)
            entry.sendResize.mockClear();

            scheduler.confirmPtyGeometry(138, 58); // still foreign-stale
            scheduler.flush();
            expect(entry.sendResize).not.toHaveBeenCalled();
            expect(scheduler.humanStealPending).toBe(false);
        });

        it('keeps a latched human reason across a coalesced automatic reason', () => {
            // requestFit('session-visible') queues a flush; before the 0ms
            // timer fires, display:none→block work coalesces an automatic
            // 'resize-observer' request on top. The human intent is still
            // pending, so the flush must keep its steal eligibility.
            const { entry, scheduler } = makeForeignStaleScheduler();
            scheduler.requestFit('session-visible');
            scheduler.requestFit('resize-observer');
            vi.runAllTimers();
            expect(entry.sendResize).toHaveBeenCalledWith(80, 24);
        });

        it('re-asserts on a direct flush only with explicit allowPtySteal', () => {
            const { entry, scheduler } = makeForeignStaleScheduler();
            scheduler.flush();
            expect(entry.sendResize).not.toHaveBeenCalled();
            scheduler.flush({ allowPtySteal: true });
            expect(entry.sendResize).toHaveBeenCalledWith(80, 24);
        });

        it('re-delivers our own unconfirmed resize on any flush (self-heal)', () => {
            // We sent 162x54 (recordResizeRequested) but no omtc confirm ever
            // arrived — the confirm was lost when the WS dropped. This is our
            // own pending human action, not a steal: even an automatic reason
            // must keep re-delivering it.
            const entry = makeEntry({ cols: 162, rows: 54 });
            const scheduler = new TerminalRenderScheduler(entry);
            entry.sendResize = vi.fn(() => true);
            scheduler.confirmPtyGeometry(100, 30); // earlier confirmed geometry
            scheduler.recordResizeRequested(162, 54); // ours, unconfirmed

            scheduler.requestFit('ws-open');
            vi.runAllTimers();
            expect(entry.sendResize).toHaveBeenCalledWith(162, 54);

            // A foreign confirm (138x58) clears pendingOwnResize: further
            // automatic flushes must stop re-sending.
            scheduler.confirmPtyGeometry(138, 58);
            entry.sendResize.mockClear();
            scheduler.requestFit('ws-open');
            vi.runAllTimers();
            expect(entry.sendResize).not.toHaveBeenCalled();
        });

        it('still sends a real geometry change regardless of reason', () => {
            // Deferred human action: the user resized the window while the WS
            // was down (send failed, lastCols not updated). The reconnect
            // ws-open flush must deliver the new geometry — that is not a
            // steal, it is a changed local geometry.
            const { entry, scheduler } = makeForeignStaleScheduler({ cols: 100, rows: 32 });
            entry.term.cols = 132;
            entry.term.rows = 41;

            scheduler.requestFit('ws-open');
            vi.runAllTimers();
            expect(entry.sendResize).toHaveBeenCalledWith(132, 41);
        });
    });

    describe('iOS resume fit hold (gitea #10)', () => {
        it('defers fits while the foreground resync owns layout, then retries', () => {
            // The unlock resync re-samples the viewport; a ResizeObserver tick
            // on the mid-resync transient (stale keyboard padding, terminal
            // squeezed to a sliver) would fit garbage and push a bogus PTY
            // resize (repro: 25 -> 7 rows). The flush must keep the request
            // pending while entry.app._iosResumeFitHold is set, and run it
            // once the hold releases.
            const entry = makeEntry();
            entry.app._iosResumeFitHold = true;
            const scheduler = new TerminalRenderScheduler(entry);
            scheduler.requestFit('resize-observer');
            vi.advanceTimersByTime(1000);
            expect(entry.fitAddon.fit).not.toHaveBeenCalled();
            expect(scheduler.pending).toBe(true); // kept, not dropped

            entry.app._iosResumeFitHold = false;
            vi.advanceTimersByTime(200); // hold retry cadence
            expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
            // Exactly one deferred fit — the request was coalesced, not
            // duplicated by the hold's retry cadence.
        });

        it('holds every entry point (observer, xterm-onresize, window-resize path)', () => {
            const entry = makeEntry();
            entry.app._iosResumeFitHold = true;
            const scheduler = new TerminalRenderScheduler(entry);
            scheduler.requestResizeObserved('resize-observer');
            scheduler.requestResizeObserved('xterm-onresize');
            scheduler.requestFit('window-resize');
            // Bounded advance (review r2: an unawaited runAllTimers against a
            // hold that never releases would spin forever): every entry funnels
            // into flush, which defers while the hold is set.
            vi.advanceTimersByTime(1000);
            expect(entry.fitAddon.fit).not.toHaveBeenCalled();
            expect(scheduler.pending).toBe(true);
        });

        it('preserves an explicit allowPtySteal:false across the deferral (review r3)', () => {
            // hold + human-steal reason latched + confirmed PTY gone stale:
            // the deferred flush explicitly FORBADE the steal — the retry
            // must not lose that and grab the shared PTY back.
            const entry = makeEntry();
            entry.app._iosResumeFitHold = true;
            const scheduler = new TerminalRenderScheduler(entry);
            // lastCols match the live term geometry (no geometryChanged
            // send); ONLY the omtc-confirmed PTY is stale — the send below
            // can only happen via the steal path.
            scheduler.lastCols = 80;
            scheduler.lastRows = 24;
            scheduler.confirmedPtyCols = 100;
            scheduler.confirmedPtyRows = 30;
            scheduler.requestFit('session-visible'); // human reason latched
            scheduler.flush({ allowPtySteal: false });
            entry.app._iosResumeFitHold = false;
            vi.advanceTimersByTime(200);
            expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
            expect(entry.sendResize).not.toHaveBeenCalled(); // steal forbidden
        });

        it('an intervening unparametrized flush consumes the deferred parameters instead of dropping them (review r3)', () => {
            const entry = makeEntry();
            entry.app._iosResumeFitHold = true;
            const scheduler = new TerminalRenderScheduler(entry);
            scheduler.flush({ sendResize: false });
            // The hold releases BEFORE the retry fires, and another caller
            // runs a bare flush(): it must inherit the deferred restriction,
            // run the pending work, and cancel the stale retry timer.
            entry.app._iosResumeFitHold = false;
            scheduler.flush();
            expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
            expect(entry.sendResize).not.toHaveBeenCalled();
            vi.advanceTimersByTime(500);
            expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1); // no double run
        });

        it('preserves a caller-forced sendResize:false across the deferral (review r2 P2)', () => {
            // terminal.js repaint paths invoke flush({sendResize:false})
            // directly; the hold's retry must not drop that restriction and
            // let the deferred fit push a PTY resize.
            const entry = makeEntry();
            entry.app._iosResumeFitHold = true;
            const scheduler = new TerminalRenderScheduler(entry);
            scheduler.flush({ sendResize: false });
            vi.advanceTimersByTime(1000); // deferred, retrying with saved opts
            expect(entry.fitAddon.fit).not.toHaveBeenCalled();

            entry.app._iosResumeFitHold = false;
            vi.advanceTimersByTime(200); // retried flush runs with sendResize:false
            expect(entry.fitAddon.fit).toHaveBeenCalledTimes(1);
            expect(entry.sendResize).not.toHaveBeenCalled(); // restriction held
            // lastCols was never recorded (recordResizeRequested lives in the
            // send path), so an unrestricted flush WOULD have sent — this
            // asserts the guard, not a geometry coincidence.
        });
    });
});

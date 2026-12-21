import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
    TerminalSnapshotReplay,
    compactSnapshotFullScreenRedrawHistory,
    projectTrace,
} from '../terminal_snapshot_replay.js';
import { TerminalRenderScheduler } from '../terminal_render_scheduler.js';

const enc = new TextEncoder();

function makeEntry() {
    const writes = [];
    const callbacks = [];
    const viewport = { style: { visibility: '' } };
    const children = [];
    const el = {
        appendChild: vi.fn((node) => {
            children.push(node);
            return node;
        }),
        removeChild: vi.fn((node) => {
            const idx = children.indexOf(node);
            if (idx >= 0) children.splice(idx, 1);
            return node;
        }),
        querySelector: vi.fn((selector) => {
            if (selector === '.xterm-viewport') return viewport;
            if (selector === '[data-omt-snapshot-loading="true"]') {
                return children.find((node) => node?.dataset?.omtSnapshotLoading === 'true') || null;
            }
            return null;
        }),
    };
    const term = {
        rows: 24,
        clear: vi.fn(),
        reset: vi.fn(),
        refresh: vi.fn(),
        write: vi.fn((data, cb) => {
            writes.push(data);
            if (cb) callbacks.push(cb);
        }),
    };
    return {
        sessionId: 'sid',
        app: {
            _recordTerminalOperation: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
            _restoreCanvasRenderer: vi.fn(() => true),
        },
        term,
        renderBuffer: [enc.encode('old live')],
        renderFlushPending: true,
        clearRenderFlushTimer: vi.fn(),
        frozenBuffer: [enc.encode('old frozen')],
        scheduler: { requestFit: vi.fn() },
        scrollState: {
            shouldFollow: vi.fn(() => true),
            scrollToBottom: vi.fn(),
        },
        appendLiveOutput: vi.fn(),
        el,
        viewport,
        writes,
        callbacks,
    };
}

describe('TerminalSnapshotReplay', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it('round-5 S03: intake overflow terminates the candidate AND settles the attach lifecycle', () => {
        const entry = makeEntry();
        Object.assign(entry, {
            attachSnapshotRefreshFollowupPending: true,
            attachSnapshotRefreshInFlight: true,
        });
        const replay = new TerminalSnapshotReplay(entry);
        entry.snapshotReplay = replay;
        replay.begin({});
        expect(entry.snapshotReplay.phase).toBe('snapshot_pending');
        const ok = replay.handleOutput(new Uint8Array(64 * 1024 * 1024 + 1));
        expect(ok).toBe(false);
        // the 16s-loop family: a lingering followup flag keeps the loading
        // overlay armed until the 15s timer tears down a HEALTHY connection
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(entry.snapshotReplay).not.toBe(replay);
        expect(entry.snapshotReplay.phase).toBe('live');
    });

    it('round-5 S04: the intake budget is PER CANDIDATE, not per object lifetime', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        entry.snapshotReplay = replay;
        replay.begin({});
        expect(replay.handleOutput(new Uint8Array(60 * 1024 * 1024))).toBe(true);
        replay.begin({}); // the next snapshot reuses the same live object
        expect(replay.handleOutput(new Uint8Array(10 * 1024 * 1024))).toBe(true);
    });

    it('round-5 S05: begin() on a disposed replay is a no-op (no resurrection)', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.dispose();
        replay.begin({});
        expect(replay.phase).toBe('disposed');
    });

    it('clears pending buffers on snapshot_begin', () => {
        const entry = makeEntry();
        entry.deferredFullScreenRedraw = enc.encode('stale redraw');
        entry.deferredFullScreenRedrawTail = [enc.encode('stale incremental')];
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        expect(entry.renderBuffer).toEqual([]);
        expect(entry.renderFlushPending).toBe(false);
        expect(entry.clearRenderFlushTimer).toHaveBeenCalled();
        expect(entry.frozenBuffer).toEqual([]);
        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(entry.deferredFullScreenRedrawTail).toBeNull();
    });

    it('writes snapshot once with clear/reset and wrapping escapes', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);
        expect(entry.term.clear).toHaveBeenCalledTimes(1);
        expect(entry.term.reset).toHaveBeenCalledTimes(1);
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        const bytes = entry.writes[0];
        const text = new TextDecoder().decode(bytes);
        expect(text.startsWith('\x1b[3J\x1b[2J\x1b[H')).toBe(true);
        expect(text).toContain('\x1b[?2026h');
        expect(text).toContain('\x1b[?7l');
        expect(text).toContain('snapshot');
        expect(text).toContain('\x1b[?7h');
        expect(text).toContain('\x1b[?2026l');
    });

    it('re-asserts DECSET 1004 after the reset when focus reporting was on', () => {
        // term.reset() restores DEC private modes to default, so a TUI that
        // asserted ?1004h once at startup would silently stop receiving
        // focus reports after any replay. The replayed bytes must carry the
        // mode back when it was on before the reset.
        const entry = makeEntry();
        entry.term._core = { coreService: { decPrivateModes: { sendFocus: true } } };
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);
        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text.endsWith('\x1b[?1004h')).toBe(true);
    });

    it('does not enable focus reporting when it was off before the replay', () => {
        // Programs that never asked for focus reports must not start
        // receiving them — xterm would inject ESC[I/ESC[O into their input.
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);
        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text).not.toContain('\x1b[?1004h');
    });

    it('replays ansi-bearing snapshot bytes unchanged inside the wrapper', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('\x1b[31mred\x1b[0m\r\n\x1b[2;1Hnext'));
        vi.advanceTimersByTime(100);

        expect(entry.term.clear).toHaveBeenCalledTimes(1);
        expect(entry.term.reset).toHaveBeenCalledTimes(1);
        expect(entry.term.write).toHaveBeenCalledTimes(1);

        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text.startsWith('\x1b[3J\x1b[2J\x1b[H')).toBe(true);
        expect(text).toContain('\x1b[31mred\x1b[0m');
        expect(text).toContain('\x1b[2;1Hnext');
        expect(text).toContain('\x1b[?2026h');
        expect(text).toContain('\x1b[?2026l');
    });

    it('compacts repeated full-screen redraws in snapshot history to the last redraw', () => {
        const compacted = compactSnapshotFullScreenRedrawHistory(enc.encode(
            'old scrollback\x1b[3J\x1b[2J\x1b[Hfirst screen'
            + '\x1b[2D\x1b[3B\x1b[2J\x1b[Hfinal screen',
        ));
        const text = new TextDecoder().decode(compacted);
        expect(text).toBe('\x1b[2J\x1b[Hfinal screen');
    });

    it('keeps snapshot history unchanged when there is only one full-screen redraw', () => {
        const input = enc.encode('\x1b[3J\x1b[2J\x1b[Hcurrent screen');
        expect(compactSnapshotFullScreenRedrawHistory(input)).toBe(input);
    });

    it('uses compacted snapshot bytes when replaying', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('old scrollback\x1b[3J\x1b[2J\x1b[Hfirst screen'));
        replay.handleOutput(enc.encode('\x1b[2D\x1b[3B\x1b[2J\x1b[Hfinal screen'));
        vi.advanceTimersByTime(100);

        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text).not.toContain('old scrollback');
        expect(text).not.toContain('first screen');
        expect(text).toContain('final screen');
        expect(text).toContain('\x1b[?2026h');
        expect(text).toContain('\x1b[?2026l');
    });

    it('does not restore screen-relative snapshot cursor metadata after write drain', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        entry.callbacks.shift()();
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        expect(entry.scheduler.requestFit).toHaveBeenCalledWith('snapshot-replay');
        expect(new TextDecoder().decode(entry.writes[0])).not.toContain('\x1b[2;3H');
    });

    it('strips legacy trailing holder cursor CUP from snapshot bytes', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot\x1b[2;3H'));
        vi.advanceTimersByTime(100);

        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text).toContain('snapshot');
        expect(text).not.toContain('\x1b[2;3H');
    });

    it('buffers live output during replay and releases it after settle', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        replay.handleLiveOutput(enc.encode('live after begin'));
        vi.advanceTimersByTime(100);
        expect(entry.appendLiveOutput).not.toHaveBeenCalled();
        entry.callbacks.shift()();
        expect(entry.appendLiveOutput).toHaveBeenCalledWith(enc.encode('live after begin'));
    });

    it('waits for an in-flight xterm write before clearing and replaying snapshot', () => {
        const entry = makeEntry();
        entry.xtermWritePending = true;
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);

        expect(entry.term.clear).not.toHaveBeenCalled();
        expect(entry.term.reset).not.toHaveBeenCalled();
        expect(entry.term.write).not.toHaveBeenCalled();

        entry.xtermWritePending = false;
        entry.onXtermWriteDrained();

        expect(entry.term.clear).toHaveBeenCalledTimes(1);
        expect(entry.term.reset).toHaveBeenCalledTimes(1);
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        expect(new TextDecoder().decode(entry.writes[0])).toContain('snapshot');
    });

    it('flushes snapshot when xterm write drains before the snapshot timer fires', () => {
        const entry = makeEntry();
        entry.xtermWritePending = true;
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('early-drain snapshot'));
        entry.xtermWritePending = false;
        entry.onXtermWriteDrained();

        expect(entry.term.clear).toHaveBeenCalledTimes(1);
        expect(entry.term.reset).toHaveBeenCalledTimes(1);
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        expect(new TextDecoder().decode(entry.writes[0])).toContain('early-drain snapshot');
        expect(replay.timer).toBeNull();
        expect(replay.maxTimer).toBeNull();
    });

    it('newer snapshot supersedes older buffered bytes', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('old snapshot'));
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('new snapshot'));
        vi.advanceTimersByTime(100);
        const text = new TextDecoder().decode(entry.writes[0]);
        expect(text).not.toContain('old snapshot');
        expect(text).toContain('new snapshot');
    });

    it('session A replay does not mutate session B replay state', () => {
        const entryA = makeEntry();
        entryA.sessionId = 'a';
        const entryB = makeEntry();
        entryB.sessionId = 'b';
        const replayA = new TerminalSnapshotReplay(entryA);
        const replayB = new TerminalSnapshotReplay(entryB);
        replayA.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replayA.handleOutput(enc.encode('a snapshot'));
        expect(replayB.phase).toBe('live');
        expect(entryB.renderBuffer).toEqual([enc.encode('old live')]);
    });

    it('requests one scheduler fit after replay settles', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();
        expect(entry.scheduler.requestFit).toHaveBeenCalledTimes(1);
    });

    it('schedules the pending attach follow-up refresh after the first attach replay settles', () => {
        const entry = makeEntry();
        entry.attachSnapshotRefreshFollowupPending = true;
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('dirty attach snapshot'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(entry.scheduler.requestFit).toHaveBeenCalledWith('attach-snapshot-followup');
        expect(entry.app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid',
            entry,
            'attach-followup',
        );
    });

    it('does not resend recovery geometry when the first attach snapshot settles', () => {
        const entry = makeEntry();
        entry.term.cols = 153;
        entry.term.rows = 46;
        entry.fitAddon = { fit: vi.fn() };
        entry.el.offsetWidth = 800;
        entry.el.offsetHeight = 400;
        entry.el.style = { display: 'block' };
        entry.sendResize = vi.fn(() => true);
        entry.scheduler = new TerminalRenderScheduler(entry);
        entry.scheduler.recordResizeRequested(153, 46);
        entry.attachSnapshotRefreshFollowupPending = true;
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('attach snapshot'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();
        vi.runAllTimers();

        expect(entry.fitAddon.fit).toHaveBeenCalled();
        expect(entry.sendResize).not.toHaveBeenCalled();
    });

    it('uses the shared canvas restore hook after snapshot replay write drain', () => {
        const entry = makeEntry();
        entry.rendererKind = 'canvas';
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('attach snapshot'));
        vi.advanceTimersByTime(100);

        entry.callbacks.shift()();

        expect(entry.app._restoreCanvasRenderer).toHaveBeenCalledWith(
            entry,
            { defer: false, reason: 'snapshot-replay-settle' },
        );
        expect(entry.term.refresh).not.toHaveBeenCalled();
    });

    it('falls back to term.refresh when no shared canvas restore hook is available', () => {
        const entry = makeEntry();
        entry.rendererKind = 'canvas';
        delete entry.app._restoreCanvasRenderer;
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('attach snapshot'));
        vi.advanceTimersByTime(100);

        entry.callbacks.shift()();

        expect(entry.term.refresh).toHaveBeenCalledWith(0, entry.term.rows - 1);
    });

    it('does not schedule an attach follow-up when none is pending', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('regular snapshot'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        expect(entry.scheduler.requestFit).not.toHaveBeenCalled();
        expect(entry.app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });

    it('scrolls to bottom after settle even when suppressResize skips requestFit', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot data'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        expect(entry.scheduler.requestFit).not.toHaveBeenCalled();
        expect(entry.scrollState.shouldFollow).toHaveBeenCalledWith(entry.term);
        expect(entry.scrollState.scrollToBottom).toHaveBeenCalledWith(entry.term);
    });

    it('schedules a deferred scrollToBottom via rAF after settle', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot data'));
        vi.advanceTimersByTime(100);
        entry.scrollState.scrollToBottom.mockClear();
        entry.callbacks.shift()();

        expect(entry.scrollState.scrollToBottom).toHaveBeenCalledTimes(1);

        entry.scrollState.scrollToBottom.mockClear();
        vi.advanceTimersByTime(20);
        expect(entry.scrollState.scrollToBottom).toHaveBeenCalledWith(entry.term);
    });

    it('cancels deferred scrollToBottom on dispose', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot data'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        entry.scrollState.scrollToBottom.mockClear();
        replay.dispose();
        vi.advanceTimersByTime(20);
        expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
    });

    it('does not scroll to bottom when shouldFollow returns false', () => {
        const entry = makeEntry();
        entry.scrollState.shouldFollow.mockReturnValue(false);
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot data'));
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
        vi.advanceTimersByTime(20);
        expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
    });

    it('ignores delayed write callbacks after dispose', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });
        replay.handleOutput(enc.encode('snapshot'));
        replay.handleLiveOutput(enc.encode('late live'));
        vi.advanceTimersByTime(100);
        replay.dispose();
        entry.callbacks.shift()();
        expect(replay.phase).toBe('disposed');
        expect(entry.scheduler.requestFit).not.toHaveBeenCalled();
        expect(entry.appendLiveOutput).not.toHaveBeenCalled();
    });

    it('captures a one-shot replay trace with full source and replay bytes', () => {
        const entry = makeEntry();
        entry.term.cols = 12;
        entry.term.rows = 2;
        entry.term.buffer = {
            active: {
                length: 2,
                viewportY: 0,
                baseY: 0,
                cursorX: 1,
                cursorY: 1,
                getLine: (idx) => ({
                    translateToString: () => ['before', '● Done:'][idx] || '',
                }),
            },
        };
        entry.el = {
            querySelector: () => ({ scrollTop: 0, scrollHeight: 30, clientHeight: 20 }),
            querySelectorAll: () => [{ textContent: 'before' }, { textContent: '● Done:' }],
        };
        const replay = new TerminalSnapshotReplay(entry);

        const armed = replay.armTrace({ requestedBy: 'test' });
        replay.begin({ cursorRow: 1, cursorCol: 2, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot-a'));
        replay.handleOutput(enc.encode('snapshot-b'));
        replay.handleLiveOutput(enc.encode('live-after'));
        replay.recordOutboundData('\x1b[6n', { filtered: null, sent: false });
        vi.advanceTimersByTime(100);
        entry.callbacks.shift()();

        const trace = replay.dumpTrace();
        expect(armed.armed).toBe(true);
        expect(trace.id).toBe(armed.traceId);
        expect(trace.state).toBe('complete');
        expect(trace.snapshotChunks.map((chunk) => chunk.base64)).toEqual([
            'c25hcHNob3QtYQ==',
            'c25hcHNob3QtYg==',
        ]);
        expect(trace.rawSnapshot.base64).toBe('c25hcHNob3QtYXNuYXBzaG90LWI=');
        expect(new TextDecoder().decode(Uint8Array.from(atob(trace.replayBytes.base64), (c) => c.charCodeAt(0))))
            .toContain('snapshot-asnapshot-b');
        expect(trace.liveOutputChunks[0].base64).toBe('bGl2ZS1hZnRlcg==');
        expect(trace.outboundData[0]).toMatchObject({ sent: false });
        expect(trace.stages.map((stage) => stage.name)).toEqual(expect.arrayContaining([
            'begin-before',
            'before-clear-reset',
            'after-clear-reset',
            'before-snapshot-write',
            'after-snapshot-write-drain',
            'after-live-replay',
        ]));
        expect(trace.stages.at(-1).buffer.rows).toContainEqual({ bufferIndex: 1, text: '● Done:' });
    });

    it('caps noisy trace arrays and reports dropped trace records', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.armTrace({
            requestedBy: 'test',
            maxStages: 2,
            maxOutbound: 1,
        });
        replay.begin({ cursorRow: null, cursorCol: null, suppressResize: false });

        replay.traceStage('manual-a');
        replay.traceStage('manual-b');
        replay.traceStage('manual-c');
        replay.recordOutboundData('a', { filtered: 'a', sentData: 'a', sent: true });
        replay.recordOutboundData('b', { filtered: 'b', sentData: 'b', sent: true });

        const trace = replay.dumpTrace();
        expect(trace.stages).toHaveLength(2);
        expect(trace.outboundData).toHaveLength(1);
        expect(trace.droppedStages).toBeGreaterThan(0);
        expect(trace.droppedOutboundData).toBe(1);
    });

    it('expires an armed trace that never sees snapshot_begin', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.armTrace({ requestedBy: 'test', ttlMs: 1000 });

        vi.advanceTimersByTime(999);
        expect(replay.dumpTrace().state).toBe('armed');

        vi.advanceTimersByTime(1);
        const trace = replay.dumpTrace();
        expect(trace.state).toBe('expired');
        expect(trace.completionReason).toBe('arm-timeout');
    });
});

function makeMockTrace(overrides = {}) {
    return {
        id: 'trace-1',
        state: 'complete',
        requestedBy: 'test',
        sessionId: 'sid',
        createdAt: '2026-01-01T00:00:00.000Z',
        startedAt: '2026-01-01T00:00:01.000Z',
        completedAt: '2026-01-01T00:00:02.000Z',
        completionReason: 'settled',
        maxBytes: 524288,
        maxStages: 80,
        maxOutbound: 200,
        droppedStages: 0,
        droppedOutboundData: 0,
        cursorRow: 5,
        cursorCol: 3,
        suppressResize: false,
        snapshotChunks: [
            { index: 0, length: 4, storedLength: 4, truncated: false, hash: 'h0', base64: 'Y2h1bms=', preview: 'chun' },
            { index: 1, length: 4, storedLength: 4, truncated: false, hash: 'h1', base64: 'Y2h1bms=', preview: 'chun' },
        ],
        liveOutputChunks: [
            { index: 0, length: 4, storedLength: 4, truncated: false, hash: 'lh0', base64: 'bGl2ZQ==', preview: 'live' },
        ],
        outboundData: [
            {
                timestamp: 't0', replayPhase: 'snapshot_pending', sent: true,
                raw: { length: 2, storedLength: 2, truncated: false, hash: 'or0', base64: 'cg==', preview: 'r' },
                filtered: null,
                sentData: { length: 2, storedLength: 2, truncated: false, hash: 'os0', base64: 'sw==', preview: 's' },
            },
            {
                timestamp: 't1', replayPhase: 'live', sent: false,
                raw: { length: 2, storedLength: 2, truncated: false, hash: 'or1', base64: 'cg==', preview: 'r' },
                filtered: null, sentData: null,
            },
        ],
        stages: [
            {
                name: 'begin-before', timestamp: 's0', replayPhase: 'snapshot_pending',
                extra: { cursorRow: 5 },
                buffer: {
                    cols: 80, bufferLength: 100, bufferRowsTruncated: false,
                    viewportY: 0, baseY: 0, cursorX: 3, cursorY: 5,
                    rows: [{ bufferIndex: 0, text: 'hello' }, { bufferIndex: 1, text: 'world' }],
                    visibleRows: [{ domIndex: 0, text: 'hello' }],
                    visibleRowsTruncated: false,
                    viewport: { scrollTop: 0, scrollHeight: 100, clientHeight: 50 },
                },
            },
            {
                name: 'after-clear-reset', timestamp: 's1', replayPhase: 'snapshot_writing',
                extra: null,
                buffer: {
                    cols: 80, bufferLength: 100, bufferRowsTruncated: false,
                    viewportY: 0, baseY: 0, cursorX: 0, cursorY: 0,
                    rows: [], visibleRows: [], visibleRowsTruncated: false, viewport: null,
                },
            },
        ],
        rawSnapshot: { length: 7, storedLength: 7, truncated: false, hash: 'rh', base64: 'cmF3c25hcA==', preview: 'rawsnap' },
        compactedSnapshot: { length: 7, storedLength: 7, truncated: false, hash: 'ch', base64: 'Y29tcGFjdA==', preview: 'compact' },
        replayBytes: { length: 9, storedLength: 9, truncated: false, hash: 'ph', base64: 'cmVwbGF5Ynlz', preview: 'repbytes' },
        ...overrides,
    };
}

describe('projectTrace', () => {
    it('returns null for missing trace', () => {
        expect(projectTrace(null, {})).toBeNull();
        expect(projectTrace(undefined, {})).toBeNull();
    });

    it('default summary omits base64 and row text but keeps geometry + hash + preview', () => {
        const result = projectTrace(makeMockTrace(), {});
        expect(result.rawSnapshot.base64).toBeUndefined();
        expect(result.rawSnapshot.hash).toBe('rh');
        expect(result.rawSnapshot.preview).toBe('rawsnap');
        expect(result.compactedSnapshot.base64).toBeUndefined();
        expect(result.replayBytes.base64).toBeUndefined();
        expect(result.snapshotChunks[0].base64).toBeUndefined();
        expect(result.liveOutputChunks[0].base64).toBeUndefined();
        expect(result.outboundData[0].raw.base64).toBeUndefined();
        expect(result.outboundData[0].sentData.base64).toBeUndefined();
        expect(result.stages[0].buffer.rows).toBeUndefined();
        expect(result.stages[0].buffer.visibleRows).toBeUndefined();
        expect(result.stages[0].buffer.rowsCount).toBe(2);
        expect(result.stages[0].buffer.rowsHash).toEqual(expect.any(String));
        expect(result.stages[0].buffer.cols).toBe(80);
        expect(result.stages[1].buffer.rowsCount).toBe(0);
        expect(result.stageRange).toBeNull();
        expect(JSON.stringify(result).length).toBeLessThan(8192);
    });

    it('default summary carries requestedBy and completionReason', () => {
        const result = projectTrace(makeMockTrace(), {});
        expect(result.requestedBy).toBe('test');
        expect(result.completionReason).toBe('settled');
    });

    it('rowsHash is stable across calls for the same trace', () => {
        const a = projectTrace(makeMockTrace(), {});
        const b = projectTrace(makeMockTrace(), {});
        expect(a.stages[0].buffer.rowsHash).toBe(b.stages[0].buffer.rowsHash);
        expect(a.stages[0].buffer.rowsHash).not.toBe(a.stages[1].buffer.rowsHash);
    });

    it('expands rawSnapshot / compactedSnapshot / replayBytes on demand', () => {
        const result = projectTrace(makeMockTrace(), {
            includeRawSnapshot: true,
            includeCompactedSnapshot: true,
            includeReplayBytes: true,
        });
        expect(result.rawSnapshot.base64).toBe('cmF3c25hcA==');
        expect(result.compactedSnapshot.base64).toBe('Y29tcGFjdA==');
        expect(result.replayBytes.base64).toBe('cmVwbGF5Ynlz');
    });

    it('expands snapshot/live chunks on demand', () => {
        const result = projectTrace(makeMockTrace(), {
            includeSnapshotChunks: true,
            includeLiveOutputChunks: true,
        });
        expect(result.snapshotChunks[0].base64).toBe('Y2h1bms=');
        expect(result.liveOutputChunks[0].base64).toBe('bGl2ZQ==');
    });

    it('outboundRange expands only selected entries', () => {
        const result = projectTrace(makeMockTrace(), { outboundRange: [0, 1] });
        expect(result.outboundData[0].raw.base64).toBe('cg==');
        expect(result.outboundData[0].sentData.base64).toBe('sw==');
        expect(result.outboundData[1].raw.base64).toBeUndefined();
        expect(result.outboundData[1].sentData).toBeNull();
    });

    it('outboundRange caps fetch count to the safety limit', () => {
        const entries = Array.from({ length: 30 }, (_, i) => ({
            timestamp: `t${i}`, replayPhase: 'live', sent: true,
            raw: { length: 1, storedLength: 1, truncated: false, hash: `h${i}`, base64: 'AA==', preview: 'x' },
            filtered: null, sentData: null,
        }));
        const result = projectTrace(makeMockTrace({ outboundData: entries }), { outboundRange: [0, 30] });
        const expanded = result.outboundData.filter((e) => e.raw.base64 !== undefined);
        expect(expanded).toHaveLength(16);
    });

    it('stageRange selects which stages are returned (geometry by default)', () => {
        const result = projectTrace(makeMockTrace(), { stageRange: [1, 1] });
        expect(result.stages).toHaveLength(1);
        expect(result.stages[0].name).toBe('after-clear-reset');
        expect(result.stages[0].buffer.rows).toBeUndefined();
        expect(result.stageRange).toEqual([1, 1]);
    });

    it('stageRange out of range yields empty stages', () => {
        const result = projectTrace(makeMockTrace(), { stageRange: [100, 5] });
        expect(result.stages).toEqual([]);
        expect(result.stageRange).toBeNull();
    });

    it('stageInclude buffer expands rows only within stageRange', () => {
        const result = projectTrace(makeMockTrace(), { stageRange: [0, 1], stageInclude: 'buffer' });
        expect(result.stages).toHaveLength(1);
        expect(result.stages[0].buffer.rows).toContainEqual({ bufferIndex: 0, text: 'hello' });
    });

    it('stageInclude visible expands visibleRows', () => {
        const result = projectTrace(makeMockTrace(), { stageRange: [0, 1], stageInclude: 'visible' });
        expect(result.stages[0].buffer.visibleRows).toContainEqual({ domIndex: 0, text: 'hello' });
    });

    it('stageInclude is ignored without stageRange (safe geometry default)', () => {
        const result = projectTrace(makeMockTrace(), { stageInclude: 'buffer' });
        expect(result.stages).toHaveLength(2);
        expect(result.stages[0].buffer.rows).toBeUndefined();
    });

    it('returns a structured error when projected payload exceeds the frame budget', () => {
        const big = 'A'.repeat(1024 * 1024);
        const result = projectTrace(
            makeMockTrace({ rawSnapshot: { length: big.length, storedLength: big.length, truncated: false, hash: 'big', base64: big, preview: 'A' } }),
            { includeRawSnapshot: true },
        );
        expect(result.error).toBe('projected trace exceeds frame budget');
        expect(result.budget).toBe(900 * 1024);
        expect(result.byteLength).toBeGreaterThan(result.budget);
        expect(result.traceId).toBe('trace-1');
    });

    it('default summary for an armed (empty) trace stays tiny', () => {
        const result = projectTrace(makeMockTrace({
            state: 'armed',
            startedAt: null,
            completedAt: null,
            completionReason: null,
            snapshotChunks: [],
            liveOutputChunks: [],
            outboundData: [],
            stages: [],
            rawSnapshot: null,
            compactedSnapshot: null,
            replayBytes: null,
        }), {});
        expect(result.state).toBe('armed');
        expect(result.rawSnapshot).toBeNull();
        expect(result.stages).toEqual([]);
        expect(JSON.stringify(result).length).toBeLessThan(2048);
    });
});

// 2026-09-17 16s-loop incident (gitea #7 follow-up): recovery completion and
// stale-replay lifecycle.
describe('TerminalSnapshotReplay recovery lifecycle (2026-09-17 16s-loop)', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('advances the loading state synchronously on settle even when rAF never fires', () => {
        // Hidden tab: rAF is registered but never runs. settle() used to
        // reach _syncSessionLoadingVisibility only inside the rAF callback
        // when shouldFollow() was true, so a HEALTHY recovery was torn by
        // the 15s reconnect-attempt timeout.
        vi.stubGlobal('requestAnimationFrame', vi.fn(() => 12345));
        vi.stubGlobal('cancelAnimationFrame', vi.fn());
        const entry = makeEntry();
        entry.app._syncSessionLoadingVisibility = vi.fn();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 0, cursorCol: 0, suppressResize: true });
        replay.handleOutput(enc.encode('snapshot body'));
        vi.advanceTimersByTime(150);
        expect(entry.callbacks.length).toBeGreaterThan(0);
        for (const cb of entry.callbacks.splice(0)) cb(); // write drained
        expect(replay.phase).toBe('live');
        expect(entry.app._syncSessionLoadingVisibility).toHaveBeenCalledWith('sid', entry);
        // Scroll polish was scheduled but never executed — irrelevant.
    });

    it('dispose() neutralizes a stale replay (phase disposed, timers cleared)', () => {
        vi.stubGlobal('requestAnimationFrame', vi.fn(() => 12345));
        vi.stubGlobal('cancelAnimationFrame', vi.fn());
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);
        replay.begin({ cursorRow: 0, cursorCol: 0, suppressResize: true });
        replay.handleOutput(enc.encode('partial'));
        replay.dispose();
        expect(replay.phase).toBe('disposed');
        vi.advanceTimersByTime(1000);
        expect(entry.term.write).not.toHaveBeenCalled(); // flush never ran
        expect(entry.app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });
});

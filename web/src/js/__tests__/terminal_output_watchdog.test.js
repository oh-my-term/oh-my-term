// @vitest-environment jsdom
// Output watchdog (R10): a runaway output stream must pause xterm writes
// (flush-side 10s rolling window), stay memory-bounded while paused
// (hard cap drops oldest chunks with a visible tear-line marker), and
// resume without the backlog instantly re-tripping the window.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const terminalSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function extractMethodBody(name) {
    const match = terminalSrc.match(new RegExp(`\\n    ${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\([^)]*\\) \\{`));
    const start = match ? match.index + 1 : -1;
    expect(start).toBeGreaterThanOrEqual(0);
    const open = terminalSrc.indexOf('{', start);
    let depth = 0;
    for (let i = open; i < terminalSrc.length; i += 1) {
        if (terminalSrc[i] === '{') depth += 1;
        if (terminalSrc[i] === '}') {
            depth -= 1;
            if (depth === 0) return terminalSrc.slice(open + 1, i);
        }
    }
    throw new Error(`method not closed: ${name}`);
}

function makeMethod(name, args) {
    return new Function(...args, extractMethodBody(name));
}

function makeApp(config) {
    const app = {
        terminals: {},
        _outputWatchdogWindowMs: config.windowMs,
        _outputWatchdogLimitBytes: config.limitBytes,
        _outputWatchdogBufferHardLimitBytes: config.hardLimitBytes,
        _recordTerminalOperation: vi.fn(),
        _sanitizeTerminalOutputForWrite: vi.fn((d) => d),
        _readTerminalAdvancedSettings: () => ({ renderFlushMs: 16 }),
        _terminalT: (key, vars) => `t:${key}:${JSON.stringify(vars || {})}`,
    };
    for (const [name, args] of [
        ['_writeTracked', ['entry', 'data', 'callback']],
        ['_appendLiveOutput', ['entry', 'chunk']],
        ['_flushRenderBuffer', ['term', 'entry']],
        ['_clearRenderFlushTimer', ['entry']],
        ['_enqueuePausedOutput', ['entry', 'data']],
        ['_enforceRenderBufferHardLimit', ['entry']],
        ['_outputWatchdogAccountWrite', ['entry', 'n']],
        ['_renderBufferBytes', ['entry']],
        ['_chunkByteLength', ['chunk']],
        ['_formatWatchdogBytes', ['n']],
        ['_updateOutputWatchdogBanner', []],
        ['resumeOutputWatchdog', ['sid']],
    ]) {
        app[name] = makeMethod(name, args);
    }
    return app;
}

function makeEntry() {
    const written = [];
    const entry = {
        renderBuffer: [],
        term: {
            write: vi.fn((data, cb) => {
                written.push(data);
                if (cb) cb();
            }),
        },
    };
    entry._written = written;
    return entry;
}

const bytes = (n) => new Uint8Array(n);
const writtenBytes = (entry) => entry._written.reduce((s, c) => s + c.byteLength, 0);

describe('terminal output watchdog (R10)', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <div id="outputWatchdogBanner" style="display:none">
                <span data-i18n="output_watchdog_banner">banner</span>
                <span id="outputWatchdogStats"></span>
                <button id="outputWatchdogResumeBtn">Continue</button>
            </div>
        `;
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('pauses xterm writes when the 10s flush window exceeds the byte budget, then queues instead of writing', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: 4096, hardLimitBytes: 1024 * 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;

        // 4 x 1024 bytes flush fine (4096 is not > 4096)...
        for (let i = 0; i < 4; i += 1) app._writeTracked(entry, bytes(1024));
        expect(entry.outputWatchdogPaused).toBeFalsy();
        expect(writtenBytes(entry)).toBe(4096);

        // ...the 5th pushes the rolling window over the limit → pause.
        app._writeTracked(entry, bytes(1024));
        expect(entry.outputWatchdogPaused).toBe(true);
        // The tripping chunk is queued, not written.
        expect(writtenBytes(entry)).toBe(4096);
        expect(app._renderBufferBytes(entry)).toBe(1024);

        // Subsequent writes queue; nothing more reaches xterm.
        app._writeTracked(entry, bytes(512));
        expect(writtenBytes(entry)).toBe(4096);
        expect(app._renderBufferBytes(entry)).toBe(1536);
        expect(app._recordTerminalOperation).toHaveBeenCalledWith(
            entry,
            'xterm-write',
            expect.objectContaining({ phase: 'watchdog-enqueued' }),
        );
    });

    it('shows the banner with stats when a session pauses and hides it after resume', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: 1024, hardLimitBytes: 1024 * 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;
        const banner = document.getElementById('outputWatchdogBanner');
        const stats = document.getElementById('outputWatchdogStats');

        app._writeTracked(entry, bytes(2048));
        expect(entry.outputWatchdogPaused).toBe(true);
        expect(banner.style.display).toBe('');
        expect(stats.textContent).toContain('t:output_watchdog_stats');
        expect(stats.textContent).toContain('2.0 KB');

        app.resumeOutputWatchdog();
        expect(entry.outputWatchdogPaused).toBe(false);
        expect(banner.style.display).toBe('none');
        expect(stats.textContent).toBe('');
    });

    it('does not pause on enqueue pressure alone (background-tab throttled flush) — only the hard cap applies', () => {
        vi.useFakeTimers();
        const app = makeApp({ windowMs: 10000, limitBytes: 4096, hardLimitBytes: 8192 });
        const entry = makeEntry();
        app.terminals.sid = entry;

        // A parked `tail -f` tab: output keeps arriving, the flush loop is
        // throttled and never runs (timers frozen).
        for (let i = 0; i < 40; i += 1) app._appendLiveOutput(entry, bytes(1024));

        // Flush-side trigger never fired: nothing was written to xterm.
        expect(entry.outputWatchdogPaused).toBeFalsy();
        expect(writtenBytes(entry)).toBe(0);
        // Hard cap held the queue at bay and left a tear-line marker.
        expect(app._renderBufferBytes(entry)).toBeLessThanOrEqual(8192 + 128);
        const markers = entry.renderBuffer.filter((c) => typeof c === 'string' && c.includes('[omt: dropped '));
        expect(markers.length).toBeGreaterThan(0);
        expect(entry.outputWatchdogDroppedBytes).toBeGreaterThan(0);
        // Enqueued-but-not-dropped accounting stays consistent.
        const droppedPlusQueued = (entry.outputWatchdogDroppedBytes || 0) + app._renderBufferBytes(entry);
        expect(droppedPlusQueued).toBeGreaterThanOrEqual(40 * 1024 - 8192);
    });

    it('hard cap drops the oldest chunk exactly once and records the exact dropped byte count', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: 4096, hardLimitBytes: 8192 });
        const entry = makeEntry();
        app.terminals.sid = entry;

        app._appendLiveOutput(entry, bytes(4096));
        expect(entry.outputWatchdogDroppedBytes).toBeUndefined();
        app._appendLiveOutput(entry, bytes(8192));

        expect(entry.outputWatchdogDroppedBytes).toBe(4096);
        expect(entry.renderBuffer.length).toBe(2);
        expect(typeof entry.renderBuffer[0]).toBe('string');
        expect(entry.renderBuffer[0]).toContain('[omt: dropped 4.0 KB of terminal output]');
        // The surviving chunk is the newer one, queued behind the marker.
        expect(entry.renderBuffer[1].byteLength).toBe(8192);
        expect(app._renderBufferBytes(entry)).toBeLessThanOrEqual(8192 + 128);
    });

    it('resume drains the paused backlog without re-tripping the window, then re-pauses on new flood', async () => {
        vi.useFakeTimers();
        const app = makeApp({ windowMs: 10000, limitBytes: 4096, hardLimitBytes: 4 * 1024 * 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;

        // Trip the watchdog directly.
        app._writeTracked(entry, bytes(8192));
        expect(entry.outputWatchdogPaused).toBe(true);

        // A large backlog accumulates while paused (well above the limit).
        for (let i = 0; i < 40; i += 1) app._appendLiveOutput(entry, bytes(64 * 1024));
        const backlog = app._renderBufferBytes(entry);

        app.resumeOutputWatchdog();
        expect(entry.outputWatchdogPaused).toBe(false);
        expect(entry.outputWatchdogBacklogRemaining).toBe(backlog);

        // Catch-up flush drains the whole backlog through xterm...
        await vi.runAllTimersAsync();
        expect(entry.renderBuffer.length).toBe(0);
        // ...without re-pausing (backlog flush is unaccounted)...
        expect(entry.outputWatchdogPaused).toBe(false);
        expect(entry.outputWatchdogBacklogRemaining).toBe(0);
        // ...and the bytes really landed in xterm.
        expect(writtenBytes(entry)).toBe(backlog);

        // New arrivals over the window trip the watchdog again.
        app._writeTracked(entry, bytes(8192));
        expect(entry.outputWatchdogPaused).toBe(true);
    });

    it('flush of the paused buffer leaves everything queued and restarts only after resume', () => {
        vi.useFakeTimers();
        const app = makeApp({ windowMs: 10000, limitBytes: 1024, hardLimitBytes: 1024 * 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;

        app._writeTracked(entry, bytes(2048));
        expect(entry.outputWatchdogPaused).toBe(true);
        app._appendLiveOutput(entry, bytes(256));

        // A scheduled flush timer firing while paused must not write.
        app._flushRenderBuffer(entry.term, entry);
        expect(writtenBytes(entry)).toBe(0);
        expect(app._renderBufferBytes(entry)).toBe(2048 + 256);
        expect(entry.renderFlushPending).toBe(false);

        // After resume the flush loop restarts and drains the queue.
        app.resumeOutputWatchdog();
        vi.runAllTimers();
        expect(entry.renderBuffer.length).toBe(0);
        expect(writtenBytes(entry)).toBe(2048 + 256);
    });

    it('chunked flush pause keeps the unwritten tail behind the re-enqueued head', () => {
        // >64KB queued, flush starts, the first 64KB write trips the
        // watchdog: the tripping chunk is re-enqueued and the remaining
        // tail must queue behind it (not replace it).
        const app = makeApp({ windowMs: 10000, limitBytes: 32 * 1024, hardLimitBytes: 1024 * 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;
        const head = new Uint8Array(64 * 1024).fill(1);
        const tail = new Uint8Array(64 * 1024).fill(2);
        entry.renderBuffer.push(head, tail);

        app._flushRenderBuffer(entry.term, entry);

        expect(entry.outputWatchdogPaused).toBe(true);
        expect(writtenBytes(entry)).toBe(0);
        expect(entry.renderBuffer.length).toBe(2);
        // Order preserved: re-enqueued head first, unwritten tail behind.
        expect(entry.renderBuffer[0].byteLength).toBe(64 * 1024);
        expect(entry.renderBuffer[0][0]).toBe(1);
        expect(entry.renderBuffer[1].byteLength).toBe(64 * 1024);
        expect(entry.renderBuffer[1][0]).toBe(2);
        expect(app._renderBufferBytes(entry)).toBe(128 * 1024);
    });

    it('exposes the budget constants at class level (adjustable, documented)', () => {
        expect(terminalSrc).toMatch(/_outputWatchdogWindowMs = 10000/);
        expect(terminalSrc).toMatch(/_outputWatchdogLimitBytes = 16 \* 1024 \* 1024/);
        expect(terminalSrc).toMatch(/_outputWatchdogBufferHardLimitBytes = 64 \* 1024 \* 1024/);
    });
});


describe('issue11 bounded terminal buffering', () => {
    afterEach(() => { vi.useRealTimers(); delete window.__omtTerminalOutput; });

    it('drains an 8 MiB backlog in order with at most one backlog-sized amount of byte copying', async () => {
        vi.useFakeTimers();
        const app = makeApp({ windowMs: 10000, limitBytes: Infinity, hardLimitBytes: 16 * 1024 * 1024 });
        const entry = makeEntry();
        const input = new Uint8Array(8 * 1024 * 1024);
        for (let i = 0; i < input.length; i++) input[i] = i % 251;
        // Uneven boundaries force merges, while each turn must remain bounded.
        for (let i = 0; i < input.length; i += 30001) entry.renderBuffer.push(input.subarray(i, i + 30001));
        let copied = 0;
        const set = Uint8Array.prototype.set;
        const spy = vi.spyOn(Uint8Array.prototype, 'set').mockImplementation(function (source, offset) {
            copied += source.length;
            return set.call(this, source, offset);
        });
        try {
            app._flushRenderBuffer(entry.term, entry);
            await vi.runAllTimersAsync();
        } finally { spy.mockRestore(); }
        // Allow one chunk for unrelated runner allocations intercepted by the global spy.
        expect(copied).toBeLessThanOrEqual(input.length + 65536);
        expect(entry._written.every((part) => part.byteLength <= 65536)).toBe(true);
        expect(Buffer.compare(Buffer.concat(entry._written.map((part) => Buffer.from(part))), Buffer.from(input))).toBe(0);
        expect(entry.renderBuffer).toEqual([]);
    });

    it('counts scrollback redraw and tail together with queued bytes, then requests snapshot recovery', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: Infinity, hardLimitBytes: 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;
        entry.e2eReady = true;
        entry.ws = { readyState: WebSocket.OPEN };
        entry.snapshotV2 = { markDirty: vi.fn() };
        app._snapshotV2TryRequest = vi.fn(() => 'v2');
        const redraw = bytes(600);
        window.__omtTerminalOutput = { shouldDeferFullScreenRedrawWrite: (_entry, part) => part === redraw };
        app._writeTracked(entry, redraw);
        app._writeTracked(entry, bytes(200));
        expect(entry.deferredRedrawBytes).toBe(800);
        entry.renderBuffer.push(bytes(300));
        app._enforceRenderBufferHardLimit(entry);
        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(entry.deferredFullScreenRedrawTail).toBeNull();
        expect(entry.deferredRedrawBytes).toBe(0);
        expect(app._renderBufferBytes(entry)).toBeLessThan(1024);
        expect(entry.outputWatchdogDroppedBytes).toBe(800);
        expect(entry.snapshotV2.markDirty).toHaveBeenCalledWith('render-hard-limit-drop');
        expect(app._snapshotV2TryRequest).toHaveBeenCalledWith('sid', entry, 'render-hard-limit-drop');
    });

    it('bounds a deferred sequence even when no render queue exists, including UTF-8 string bytes', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: Infinity, hardLimitBytes: 1024 });
        const entry = makeEntry();
        delete entry.renderBuffer;
        const redraw = bytes(700);
        window.__omtTerminalOutput = { shouldDeferFullScreenRedrawWrite: (_entry, part) => part === redraw };
        app._writeTracked(entry, redraw);
        app._writeTracked(entry, '中'.repeat(200));
        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(entry.outputWatchdogDroppedBytes).toBe(1300);
    });
});


describe('issue11 overflow recovery ownership', () => {
    it('requests legacy recovery when the V2 engine explicitly downgraded', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: Infinity, hardLimitBytes: 1024 });
        const entry = makeEntry();
        app.terminals.sid = entry;
        entry.e2eReady = true;
        entry.ws = { readyState: WebSocket.OPEN };
        app._snapshotV2TryRequest = vi.fn(() => 'legacy');
        app._scheduleAttachSnapshotRefresh = vi.fn();
        app._enqueuePausedOutput(entry, bytes(2048));
        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith('sid', entry, 'render-hard-limit-drop');
    });
    it('resumes a V2 terminal using its owning session id', () => {
        const app = makeApp({ windowMs: 10000, limitBytes: 4096, hardLimitBytes: 8192 });
        const entry = makeEntry();
        entry.outputWatchdogPaused = true;
        entry.snapshotV2 = { v2Confirmed: true, onUnfreeze: vi.fn() };
        app.terminals.sid = entry;
        app._snapshotV2TryRequest = vi.fn(() => 'v2');
        app.resumeOutputWatchdog();
        expect(app._snapshotV2TryRequest).toHaveBeenCalledWith('sid', entry, 'manual-refresh');
    });
});

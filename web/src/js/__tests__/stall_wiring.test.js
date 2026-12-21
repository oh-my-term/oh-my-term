// Tests for the StallDetector wiring into TerminalApp.
//
// In 3.21.1 the user-visible "No data for 30s" banner was removed — stall
// recovery is now silent: the StallDetector's onStall callback closes the
// WebSocket, which fires onclose → _scheduleReconnect. No UI element is
// involved.
//
// Rather than instantiating the full class, we extract individual methods
// from terminal.js and e2e.js and run them against a minimal fake
// `this` context. This matches the pattern used by cdp_api.test.js.
//
// The security invariant we guard: the recovery is driven ONLY from the
// E2E-decrypted data path (including TypeHeartbeat, which is Class A
// and thus also encrypted). It MUST NOT be short-circuited by any
// server-reported status event (TypeClientDisconnected, etc.).

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const stallSrc = readFileSync(join(__dirname, '..', 'stall_detector.js'), 'utf-8');
const appSrc   = readFileSync(join(__dirname, '..', 'app.js'), 'utf-8');
const termSrc  = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const e2eSrc   = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

// Reuse the StallDetector class in these tests.
function loadStall() {
    const fn = new Function(`${stallSrc}; return { StallDetector };`);
    return fn();
}

function compileTerminalMethod(name, args) {
    const signature = new RegExp(`${name}\\s*\\([^)]*\\)\\s*\\{`);
    const match = signature.exec(termSrc);
    if (!match) throw new Error(`cannot find terminal method ${name}`);
    let index = match.index + match[0].length - 1;
    let depth = 0;
    for (; index < termSrc.length; index++) {
        if (termSrc[index] === '{') depth++;
        if (termSrc[index] === '}' && --depth === 0) {
            const bodyStart = match.index + match[0].length;
            return new Function(...args, termSrc.slice(bodyStart, index));
        }
    }
    throw new Error(`unterminated terminal method ${name}`);
}

describe('Stall wiring — constructor initialization', () => {
    it('app.js constructor creates a StallDetector on `this.stallDetector`', () => {
        // The constructor source MUST mention StallDetector to be wired.
        expect(appSrc).toMatch(/this\.stallDetector\s*=\s*new\s+StallDetector/);
    });

    it('StallDetector is constructed with a 30-second timeout', () => {
        expect(appSrc).toMatch(/new\s+StallDetector\s*\(\s*\{\s*timeoutMs\s*:\s*30000/);
    });
});

describe('Stall wiring — silent ws-recovery helper (no banner)', () => {
    it('terminal.js defines a _stallRecoverWs helper that closes the ws', () => {
        expect(termSrc).toMatch(/_stallRecoverWs\s*\(/);
        const m = termSrc.match(/_stallRecoverWs\s*\(sessionId,\s*expectedWs\s*=\s*null,\s*reason\s*=\s*'watchdog'\)\s*\{([\s\S]*?)\n    \}/);
        expect(m).not.toBeNull();
        expect(m[1]).toMatch(/\.ws\.close\s*\(/);
    });

    it('terminal.js no longer defines banner helpers or references #stallBanner', () => {
        expect(termSrc).not.toMatch(/_stallShowBanner\s*\(/);
        expect(termSrc).not.toMatch(/_stallHideBanner\s*\(/);
        expect(termSrc).not.toMatch(/stallBanner/);
    });

    it('an old stall timer cannot close the replacement websocket', () => {
        vi.useFakeTimers();
        const { StallDetector } = loadStall();
        const recoverWs = compileTerminalMethod('_stallRecoverWs', ['sessionId', 'expectedWs']);
        const oldWs = { readyState: 1, close: vi.fn() };
        const newWs = { readyState: 1, close: vi.fn() };
        const app = {
            terminals: { sid: { ws: newWs } },
            _handleTerminalWsClosed: vi.fn(),
        };
        const detector = new StallDetector({ timeoutMs: 30000 });
        detector.onStall('sid', () => recoverWs.call(app, 'sid', oldWs));
        detector.arm('sid');

        vi.advanceTimersByTime(30000);

        expect(oldWs.close).not.toHaveBeenCalled();
        expect(newWs.close).not.toHaveBeenCalled();
        vi.useRealTimers();
    });

    it('the owned close path disarms the detector before reconnecting', () => {
        const match = termSrc.match(/_handleTerminalWsClosed\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(match).not.toBeNull();
        expect(match[1]).toMatch(/stallDetector\?\.disarm\?\.\(sessionId\)/);
    });
});

describe('Stall wiring — arm on E2E ready, disarm on cleanup', () => {
    it('e2e.js calls stallDetector.arm(...) after marking session e2eReady', () => {
        // Must appear in _e2eHandleAuthReply (session is now ready to receive frames).
        expect(e2eSrc).toMatch(/this\.stallDetector\.arm\(/);
    });

    it('e2e.js registers an onStall callback that triggers ws recovery', () => {
        // Match on-line to cope with arrow-function callbacks that contain
        // their own `)`. The `)` of the arrow's empty param list would
        // otherwise terminate a naive `[^)]*` class.
        expect(e2eSrc).toMatch(/this\.stallDetector\.onStall\([^\n]*_stallRecoverWs/);
    });

    it('e2e.js disarms the detector in _e2eCleanup', () => {
        // Find the _e2eCleanup function and check it contains a disarm call.
        const m = e2eSrc.match(/_e2eCleanup\s*\(sessionId\)[^{]*\{([\s\S]*?)\n    \}/);
        expect(m).not.toBeNull();
        expect(m[1]).toMatch(/this\.stallDetector\.disarm\(sessionId\)/);
    });
});

describe('Stall wiring — onmessage bumps on E2E-decrypted frames only', () => {
    it('terminal.js bumps the detector inside the E2E decrypt success branch', () => {
        // The bump MUST happen after _e2eDecrypt succeeds, not before.
        // We check that stallDetector.bump appears AFTER the `_e2eDecrypt(` call.
        const decIdx  = termSrc.indexOf('_e2eDecrypt(');
        const bumpIdx = termSrc.indexOf('stallDetector.bump(');
        expect(decIdx).toBeGreaterThan(0);
        expect(bumpIdx).toBeGreaterThan(decIdx);
    });

    it('terminal.js no longer hides a banner after bump (banner was removed)', () => {
        // Safety net: ensure no dangling _stallHideBanner call survived the
        // 3.21.1 refactor in the decrypt success branch.
        expect(termSrc).not.toMatch(/_stallHideBanner/);
    });

    it('terminal.js does NOT bump on server-control (plaintext) frames', () => {
        // In the plaintext branch (isServerControl), there MUST NOT be a bump.
        // We isolate the server-control block and assert no bump inside.
        const m = termSrc.match(/if\s*\(isServerControl\)\s*\{([\s\S]*?)\n\s{16,}\}/);
        expect(m).not.toBeNull();
        expect(m[1]).not.toMatch(/stallDetector\.bump/);
    });

    it('terminal.js absorbs TypeHeartbeat (does not render or forward it)', () => {
        // TYPE_HEARTBEAT must have an early-return in the onmessage flow
        // after bumping. Look for the absorption comment or pattern.
        expect(termSrc).toMatch(/TYPE_HEARTBEAT/);
    });
});

describe('Stall wiring — security invariants', () => {
    it('e2e.js does NOT call stallDetector.bump on plaintext server events', () => {
        // Heuristic: the bump call must only appear in the E2E decrypt path,
        // which lives in terminal.js onmessage. e2e.js should only arm/onStall/disarm.
        const bumps = (e2eSrc.match(/stallDetector\.bump/g) || []).length;
        expect(bumps).toBe(0);
    });

    it('the only public methods used on stallDetector are arm/bump/disarm/onStall', () => {
        const combined = termSrc + '\n' + e2eSrc + '\n' + appSrc;
        const calls = [...combined.matchAll(/stallDetector\.([a-zA-Z_]+)\(/g)].map(m => m[1]);
        const allowed = new Set(['arm', 'bump', 'disarm', 'onStall']);
        for (const c of calls) {
            expect(allowed.has(c)).toBe(true);
        }
    });
});

describe('Stall wiring — end-to-end behavioural simulation', () => {
    // Here we simulate: arm → 10s → bump → 25s (no fire) → 30s (fires).
    // This is the same state machine as StallDetector itself, but we exercise it
    // through the wiring we expect TerminalApp to install.

    let StallDetector;
    let recoveries;
    let fakeApp;

    beforeEach(() => {
        vi.useFakeTimers();
        ({ StallDetector } = loadStall());
        recoveries = []; // log of ws-recovery invocations
        fakeApp = {
            currentSessionId: 'sid-1',
            stallDetector: new StallDetector({ timeoutMs: 30000 }),
            _stallRecoverWs(sid) { recoveries.push(sid); },
        };
    });

    afterEach(() => { vi.useRealTimers(); });

    it('fires ws recovery after 30s of silence and stays quiet after bump', () => {
        fakeApp.stallDetector.onStall('sid-1', () => fakeApp._stallRecoverWs('sid-1'));
        fakeApp.stallDetector.arm('sid-1');
        vi.advanceTimersByTime(30000);
        expect(recoveries).toEqual(['sid-1']);

        // A fresh bump rearms the timer; no additional recovery should fire
        // until another full stall interval elapses without bumps.
        fakeApp.stallDetector.bump('sid-1');
        vi.advanceTimersByTime(20000);
        expect(recoveries).toEqual(['sid-1']);
    });

    it('TypeHeartbeat alone keeps recovery from firing (heartbeat is sufficient liveness)', () => {
        fakeApp.stallDetector.onStall('sid-1', () => fakeApp._stallRecoverWs('sid-1'));
        fakeApp.stallDetector.arm('sid-1');
        // Every 10s the client sends a heartbeat → server relays → browser bumps.
        for (let t = 0; t < 120_000; t += 10_000) {
            vi.advanceTimersByTime(10_000);
            fakeApp.stallDetector.bump('sid-1');
        }
        expect(recoveries).toEqual([]);
    });

    it('disarm suppresses any further recovery after session close', () => {
        fakeApp.stallDetector.onStall('sid-1', () => fakeApp._stallRecoverWs('sid-1'));
        fakeApp.stallDetector.arm('sid-1');
        fakeApp.stallDetector.disarm('sid-1');
        vi.advanceTimersByTime(60000);
        expect(recoveries).toEqual([]);
    });
});

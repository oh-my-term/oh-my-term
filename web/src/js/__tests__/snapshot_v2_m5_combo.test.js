// gitea#8 M5 (W4 combo rows, compat-tests matrix):
//
//  1. partial x continuation drain — a PARTIAL delivery (wrap-pending
//     session, the realistic degraded axis) flows through the REAL
//     client pipeline into a REAL patched xterm Terminal: the
//     continuation still lands the pen for subsequent live output while
//     PartialShown/Degraded accounting stays intact (partial never
//     settles coveredGen).
//  2. M5 holder frames x M4 viewer — the fixed M4 viewer assembly
//     (prefix + its own alt injection + body + continuation + modeTail;
//     source pinned at omta 115e1a3 _deliver :841-871) consumes M5
//     holder frames with a NON-EMPTY prefix: the duplicate 1049h is
//     idempotent before the body, the trailing modeTail over-converges
//     the modes to the same end state, and the delivery stays partial
//     (the M4 viewer has no Applied path). The archived M4 source is
//     checked in as test data, so this also runs in the integrated view.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, it, expect, beforeAll, afterEach, vi } from 'vitest';
import { sha256Of, snapshotHarness } from './helpers/snapshot_v2.js';

const webRoot = path.resolve(import.meta.dirname, '../../..');
const enc = new TextEncoder();
const { P, beginFrame, chunkFrame, endFrame, makeHarness } = snapshotHarness('s-combo');
let Terminal;

/** Load the patched xterm bundle the same way the M3 suite does. */
function loadTerminal() {
    const src = execFileSync('python3', [
        path.join(webRoot, 'scripts', 'patch_xterm_n12.py'),
    ], { maxBuffer: 64 * 1024 * 1024 }).toString();
    const m = { exports: {} };
    // eslint-disable-next-line no-new-func
    new Function('module', 'exports', 'globalThis', src)(m, m.exports, globalThis);
    return m.exports.Terminal;
}

beforeAll(() => { Terminal = loadTerminal(); });
afterEach(() => { delete globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__; });

// The M5 emitter cannot fully restore wrap-pending sessions.
function partialBegin(reqId, over = {}) {
    return beginFrame(reqId, {
        cols: 20, totalLen: 0, bodyLen: 0,
        trustedBaseline: true, attrsSupported: true,
        wrapRestorable: false, continuationComplete: false,
        screenPoisoned: false, bodyTruncated: false,
        decoderEquivalenceVerified: true, fullEligible: false,
        partialReason: ['wrap-untracked', 'continuation-incomplete'],
        ...over,
    });
}

function fullBegin(reqId, over = {}) {
    return partialBegin(reqId, {
        wrapRestorable: true, continuationComplete: true,
        fullEligible: true, partialReason: [],
        ...over,
    });
}

function makeRealHarness(Client) {
    const terminal = new Terminal({ rows: 4, cols: 20, scrollback: 0 });
    const h = makeHarness({ Client, terminal });
    h.entry.selectionFrozen = false;
    return h;
}

function screenText(term) {
    const buffer = term._core._bufferService.buffer;
    const lines = [];
    for (let y = 0; y < term.rows; y++) {
        const line = buffer.lines.get(y);
        if (!line) break;
        lines.push(line.translateToString(true));
    }
    return lines.join('\n');
}

const penFg = (term) => term._core._inputHandler._curAttrData?.fg;
const onAltBuffer = (term) => {
    const svc = term._core._bufferService;
    return svc.buffer === svc.buffers.alt;
};

describe('M5 partial x continuation drain (real client + real xterm)', () => {
    it('a wrap-pending partial still lands the pen for subsequent live output', async () => {
        const h = makeRealHarness();
        h.client.markDirty('test-loss');
        h.client.request('test');
        const reqId = h.reqId();
        // The emitter's realistic wrap-pending payload: prefix empty
        // (default modes), body paint, continuation resets + reds the pen.
        const body = enc.encode('hi');
        const cont = enc.encode('\x1b[0;31m');
        const payload = new Uint8Array([...body, ...cont]);
        h.client.handleFrame(partialBegin(h.reqId(), {
            totalLen: payload.length, prefixLen: 0,
            bodyLen: body.length, continuationLen: cont.length,
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        // xterm settles after parsing its queued writes.
        await vi.waitUntil(() => h.partialShown.mock.calls.length || h.applied.mock.calls.length, { interval: 1 });

        // Delivery went through the REAL terminal: the screen shows the
        // body and the pen is RED for whatever comes next.
        expect(screenText(h.term)).toContain('hi');
        expect(penFg(h.term) & 0xff).toBe(1); // SGR 31 landed on the live pen
        // ...while the ACCOUNTING stays partial: PartialShown (never
        // Applied), degraded state, and the loss is NOT settled.
        expect(h.applied).not.toHaveBeenCalled();
        expect(h.partialShown).toHaveBeenCalledTimes(1);
        expect(h.partialShown.mock.calls[0][0].partialReason)
            .toContain('continuation-incomplete');
        expect(h.client.coveredGen).toBe(0);
        expect(h.client.dirtyGen).toBe(1);
        h.term.dispose();
    });
});

describe('M5 holder frames x M4 viewer (compat matrix)', () => {
    /** The FIXED M4 assembly order (omta 115e1a3 _deliver): the M4
     *  viewer stacks its own reconstruction even when the payload
     *  already carries a holder prefix. */
    function m4Assemble(prefix, body, cont, modes) {
        const parts = [];
        if (prefix.length) parts.push(prefix);
        if (Number(modes.activeBuffer) === 2) parts.push(enc.encode('\x1b[?1049h'));
        parts.push(body);
        if (cont.length) parts.push(cont);
        // M4 modeTail: the trailing over-convergence tail (mouse clears,
        // focus off, keypad/paste off) — same bytes the M5 viewer builds.
        parts.push(enc.encode('\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1016l\x1b[?1004l\x1b[?1l\x1b[?66l\x1b[?2004l'));
        return concatBytes(parts);
    }

    it('duplicate 1049h before the body is idempotent; the modeTail converges to the same end state', async () => {
        const term = new Terminal({ rows: 4, cols: 20, scrollback: 0 });
        // The M5 holder's alt-session payload: prefix already restores
        // alt + focus reporting.
        const prefix = enc.encode('\x1b[?1049h\x1b[?1004h');
        const body = enc.encode('alt-body');
        const cont = enc.encode('\x1b[0;31m');
        const modes = { activeBuffer: 2 };
        const bytes = m4Assemble(prefix, body, cont, modes);
        await new Promise((r) => term.write(bytes, r));
        // End state: alt buffer ACTIVE (one 1049h or two — same state),
        // the body visible, and the pen red for live output.
        expect(onAltBuffer(term)).toBe(true);
        expect(screenText(term)).toContain('alt-body');
        expect(penFg(term) & 0xff).toBe(1);
        term.dispose();

        // And WITHOUT the duplicate (the M5 viewer's own assembly): the
        // same end state — the duplicate was idempotent, not required.
        const term2 = new Terminal({ rows: 4, cols: 20, scrollback: 0 });
        await new Promise((r) => term2.write(concatBytes([prefix, body, cont]), r));
        expect(onAltBuffer(term2)).toBe(true);
        expect(screenText(term2)).toContain('alt-body');
        expect(penFg(term2) & 0xff).toBe(1);
        term2.dispose();
    });

    it('the REAL M4 client stays partial on M5 full frames (pinned archived source)', async () => {
        const m4Source = readFileSync(path.join(import.meta.dirname, 'helpers', 'snapshot_v2_m4_client.js'), 'utf-8');
        expect(createHash('sha256').update(m4Source).digest('hex')).toBe(
            '605ab219b3b1a0b1fd28a00dad050397b8657d3c93ac337185d939af8cf6c31b',
        );
        const M4Client = new Function(`
            ${m4Source.replace(/^export /gm, '')}
            return SnapshotV2Client;
        `)();
        const h = makeRealHarness(M4Client);
        h.client.markDirty('test-loss');
        h.client.request('test');
        const reqId = h.reqId();
        const prefix = enc.encode('\x1b[?1049h\x1b[?1004h');
        const body = enc.encode('m4-view');
        const cont = enc.encode('\x1b[0;31m');
        const payload = new Uint8Array([...prefix, ...body, ...cont]);
        h.client.handleFrame(fullBegin(reqId, {
            totalLen: payload.length, prefixLen: prefix.length,
            bodyLen: body.length, continuationLen: cont.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 2 }),
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        // xterm settles after parsing its queued writes.
        await vi.waitUntil(() => h.partialShown.mock.calls.length || h.applied.mock.calls.length, { interval: 1 });

        // The M4 viewer has NO Applied path: a full claim still delivers
        // partial (its own unverified-locally reason when the local
        // marker is absent — which it is on any pre-M5 shipped page).
        expect(h.applied).not.toHaveBeenCalled();
        expect(h.partialShown).toHaveBeenCalledTimes(1);
        expect(h.partialShown.mock.calls[0][0].partialReason)
            .toContain('full-claim-unverified-locally');
        // ...and the screen/pen state still ends correct (duplicate alt
        // idempotent, modeTail converges, continuation reds the pen).
        expect(onAltBuffer(h.term)).toBe(true);
        expect(screenText(h.term)).toContain('m4-view');
        expect(penFg(h.term) & 0xff).toBe(1);
        h.term.dispose();
    });
});

function concatBytes(parts) {
    const len = parts.reduce((n, p) => n + p.length, 0);
    const out = new Uint8Array(len);
    let at = 0;
    for (const p of parts) { out.set(p, at); at += p.length; }
    return out;
}

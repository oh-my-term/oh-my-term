/**
 * GATE-01 (gitea#8 M5): decoder-equivalence certification AGAINST THE
 * FINAL ASSEMBLED ARTIFACT — not the dev tree, not a flag switch.
 *
 * What this file certifies (m5-plan W5.1):
 *  1. PRESENCE — the assembled web/static/terminal.html embeds the
 *     patched xterm decoder: the FIXED interim-recovery loop shape is
 *     present and the capability-marker assignment rides the SAME
 *     script (structural probes robust to the minifier's renames and
 *     operand reordering; the stock bundle must FAIL both).
 *  2. FINGERPRINT — the patch script's output hashes to the EXACT
 *     sha256 recorded in release m5-gate01-certification.md (any xterm
 *     upgrade or patch-script change — including the marker's placement
 *     — voids the record and fails here).
 *  3. ENTRY-EQUIVALENCE — the ACTUAL shipped code: the page's embedded
 *     xterm <script> is extracted and evaluated, and the real entry
 *     (Terminal.write) is exercised — every split position of multibyte
 *     payloads, a 64 KiB stream boundary, a multi-cut long stream that
 *     ends on an UNTERMINATED codepoint, and the V2 replay
 *     prefix/body/continuation order.
 *  4. UNLOCK — the receiver-side half of the two-level unlock proves
 *     itself on shipped bytes: executing the embedded script sets
 *     __OMT_XTERM_UTF8_INTERIM_FIXED__=true at INSTALL TIME (the
 *     assignment rides the bundle's top level — code review P2-9).
 *
 * Passing this suite is the precondition for flipping
 * SNAPSHOT_V2_DECODER_EQUIVALENCE_CERTIFIED (the send-side half). It
 * must run where `make assemble` has produced web/static/terminal.html —
 * the integrated view or a release checkout post-build.
 */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { test, expect, beforeAll, afterEach } from 'vitest';

const webRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const assembledPath = path.join(webRoot, 'static', 'terminal.html');
const FLAG = '__OMT_XTERM_UTF8_INTERIM_FIXED__';
/** The certification record's decoder fingerprint (release repo,
 *  docs/plans/touch-scroll-snapshot-v2/m5-gate01-certification.md). */
const CERTIFIED_SHA256 = '81835955a87e599a08b49b88332cb6ebadba7842e9da3e7ffaa370d504b50b95';

/** The FIXED interim-recovery loop, robust to the minifier's local
 *  renames AND its operand reordering — the patch emits
 *  `for(;o<3&&128==(192&(n=this.interim[o+1]));)`, the minified page
 *  carries `for(;o2<3&&(192&(n2=this.interim[o2+1]))==128;)`. Either
 *  order MUST carry the ==128 test — a probe that matched both-absent
 *  would accept a loop that tests nothing. The original buggy code
 *  tested `(n = 63 & this.interim[++o])` for truthiness instead. */
const FIXED_LOOP = /for\(;\w+<3&&(?:128==\(192&\(\w+=this\.interim\[\w+\+1\]\)\)|\(192&\(\w+=this\.interim\[\w+\+1\]\)\)==128);/;
/** The marker assignment — `=true` in the patch output, `=!0` after
 *  minification. Only the DECODER script carries the assignment form. */
const FLAG_ASSIGN = /globalThis\.__OMT_XTERM_UTF8_INTERIM_FIXED__=(!0|true)/;

let assembled;
let patchedBundle;      // the patch script's stdout — fingerprint source of truth
let shippedBundle;      // the xterm <script> extracted FROM the assembled page
let ShippedTerminal;    // Terminal exported by the SHIPPED bytes

beforeAll(() => {
    assembled = readFileSync(assembledPath, 'utf-8');
    patchedBundle = execFileSync('python3', [
        path.join(webRoot, 'scripts', 'patch_xterm_n12.py'),
    ], { maxBuffer: 64 * 1024 * 1024 }).toString();
    const tags = [...assembled.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/g)]
        .map((m) => m[1]);
    const assigning = tags.filter((t) => FLAG_ASSIGN.test(t));
    expect(assigning, 'exactly one embedded script assigns the marker')
        .toHaveLength(1);
    shippedBundle = assigning[0];
    const m = { exports: {} };
    // eslint-disable-next-line no-new-func
    new Function('module', 'exports', 'globalThis', shippedBundle)(m, m.exports, globalThis);
    ShippedTerminal = m.exports.Terminal;
    expect(ShippedTerminal, 'the shipped bundle exports Terminal').toBeDefined();
});

afterEach(() => { delete globalThis[FLAG]; });

/** Screen text via the public line API (same helper family as the M3
 *  equivalence suite). */
function screenOf(term) {
    const buffer = term._core._bufferService.buffer;
    const lines = [];
    for (let y = 0; y < term.rows; y++) {
        const line = buffer.lines.get(y);
        if (!line) break;
        lines.push(line.translateToString(true));
    }
    return lines.join('\n');
}

/** Write parts sequentially, awaiting each write's callback — xterm
 *  renders asynchronously, so screens are comparable only after drain. */
async function writeParts(term, ...parts) {
    for (const part of parts) {
        await new Promise((resolve) => term.write(part, resolve));
    }
}

test('GATE-01 presence: the assembled page embeds the patched decoder + the marker assignment', () => {
    // The FIXED loop shape is in the shipped bytes...
    expect(FIXED_LOOP.test(shippedBundle), 'fixed interim-recovery loop in the shipped script')
        .toBe(true);
    // ...the install-time marker assignment rides the SAME script...
    expect(FLAG_ASSIGN.test(shippedBundle)).toBe(true);
    // ...and the stock bundle must FAIL the loop probe (the probe
    // distinguishes patched from unpatched bytes).
    const original = readFileSync(
        path.join(webRoot, 'node_modules', '@xterm', 'xterm', 'lib', 'xterm.js'),
        'utf8',
    );
    expect(FIXED_LOOP.test(original), 'the probe distinguishes patched from stock')
        .toBe(false);
    expect(FLAG_ASSIGN.test(original), 'stock bytes never assign the marker').toBe(false);
});

test('GATE-01 fingerprint: the patch output hashes to the RECORDED certification value', () => {
    // Exact comparison — a self-consistent-but-drifted patch (xterm
    // upgrade, marker placement change) must FAIL here, not re-certify
    // itself (code review P1-8).
    const fp = createHash('sha256').update(patchedBundle).digest('hex');
    expect(fp).toBe(CERTIFIED_SHA256);
});

test('GATE-01 unlock: executing the SHIPPED script sets the local marker at install time', () => {
    // Install-time assignment (code review P2-9): a page that merely
    // LOADED the certified bytes carries the capability — no write has
    // to happen to split a codepoint first. (Re-evaluated HERE: the
    // afterEach of earlier tests clears the marker this file's own
    // beforeAll set.)
    const m = { exports: {} };
    // eslint-disable-next-line no-new-func
    new Function('module', 'exports', 'globalThis', shippedBundle)(m, m.exports, globalThis);
    expect(globalThis[FLAG]).toBe(true);
});

test('GATE-01 entry equivalence: split writes of multibyte payloads through the shipped Terminal.write', async () => {
    const payloads = [
        'A—B',                 // the original N12 shape (E2 80 94)
        '中文✓🚀',              // BMP + astral mix
        'é́emoji👨‍👩‍👧family', // combining marks + ZWJ sequence
    ];
    for (const text of payloads) {
        const bytes = new TextEncoder().encode(text);
        const oneShot = new ShippedTerminal({ rows: 4, cols: 40, scrollback: 0 });
        await writeParts(oneShot, bytes);
        const reference = screenOf(oneShot);
        oneShot.dispose();
        expect(reference, `payload renders: ${text}`).not.toBe('');
        // EVERY split position — the decoder's interim state must recover
        // equivalently wherever the stream breaks.
        for (let split = 1; split < bytes.length; split++) {
            const chunked = new ShippedTerminal({ rows: 4, cols: 40, scrollback: 0 });
            await writeParts(chunked, bytes.subarray(0, split), bytes.subarray(split));
            expect(screenOf(chunked), `split@${split} of ${text}`).toBe(reference);
            chunked.dispose();
        }
    }
}, 120_000);

test('GATE-01 entry equivalence: 64 KiB stream with mid-codepoint boundaries', async () => {
    const enc = new TextEncoder();
    const unit = '长流水线—';
    let big = '';
    while (enc.encode(big).length < 64 * 1024) big += unit;
    const bytes = enc.encode(big);
    // Split at 64 KiB exactly (mid-codepoint for this payload family) and
    // at a couple of off-by-one neighbors.
    for (const split of [64 * 1024, 64 * 1024 - 1, 64 * 1024 + 1]) {
        if (split <= 0 || split >= bytes.length) continue;
        const oneShot = new ShippedTerminal({ rows: 6, cols: 80, scrollback: 0 });
        await writeParts(oneShot, bytes);
        const reference = screenOf(oneShot);
        oneShot.dispose();
        const chunked = new ShippedTerminal({ rows: 6, cols: 80, scrollback: 0 });
        await writeParts(chunked, bytes.subarray(0, split), bytes.subarray(split));
        expect(screenOf(chunked)).toBe(reference);
        chunked.dispose();
    }
}, 120_000);

test('GATE-01 entry equivalence: multi-cut long stream ending on an UNTERMINATED codepoint', async () => {
    // The long-session + unterminated-tail evidence (m5-plan W4 GATE-01
    // row): many writes land at arbitrary offsets (real transport
    // chunking), and the stream ENDS mid-codepoint — the decoder must
    // hold the interim bytes without corrupting what already rendered.
    const enc = new TextEncoder();
    const unit = '段落—😀';
    let big = '';
    while (enc.encode(big).length < 32 * 1024) big += unit;
    // The stream's last codepoint is a 4-byte emoji with only 3 bytes
    // delivered — deterministically unterminated.
    const delivered = new Uint8Array([...enc.encode(big), ...enc.encode('😀').subarray(0, 3)]);
    const cuts = [];
    for (let at = 997; at < delivered.length - 4; at += 997) cuts.push(at);
    const parts = [];
    let prev = 0;
    for (const c of cuts) { parts.push(delivered.subarray(prev, c)); prev = c; }
    parts.push(delivered.subarray(prev));

    const oneShot = new ShippedTerminal({ rows: 10, cols: 80, scrollback: 0 });
    await writeParts(oneShot, delivered);
    const reference = screenOf(oneShot);
    oneShot.dispose();
    const chunked = new ShippedTerminal({ rows: 10, cols: 80, scrollback: 0 });
    await writeParts(chunked, ...parts);
    // Same delivered bytes, different cut pattern — plus the parked
    // partial codepoint garbling nothing that DID render.
    expect(screenOf(chunked)).toBe(reference);
    // Codex r2 P1-8: a screen equality alone cannot tell whether the
    // residual bytes SURVIVED in the decoder — completing the codepoint
    // must render the emoji and land the cursor exactly like a one-shot
    // of the full stream (a decoder that dropped the residue ends one
    // column short).
    const fullOneShot = new ShippedTerminal({ rows: 10, cols: 80, scrollback: 0 });
    await writeParts(fullOneShot, new Uint8Array([...delivered, enc.encode('😀')[3]]));
    const fullReference = screenOf(fullOneShot);
    const fullCursor = fullOneShot._core._bufferService.buffer;
    const fullPos = { x: fullCursor.x, y: fullCursor.y };
    fullOneShot.dispose();
    await writeParts(chunked, new Uint8Array([enc.encode('😀')[3]]));
    expect(screenOf(chunked)).toBe(fullReference);
    const buf = chunked._core._bufferService.buffer;
    expect({ x: buf.x, y: buf.y }).toEqual(fullPos);
    chunked.dispose();
}, 120_000);

test('GATE-01 replay shape: prefix/body/continuation-order writes render identically to one-shot', async () => {
    // The V2 replay writes mode prefix, body (screen paint), then the pen
    // continuation — verify the ORDER itself introduces no decoder skew
    // beyond the mode bytes' own effect.
    const enc = new TextEncoder();
    const prefix = '\x1b[?1049h';
    const body = 'hello 世界 ' + 'x'.repeat(30);
    const cont = '\x1b[0;31m';
    const whole = prefix + body + cont;
    const oneShot = new ShippedTerminal({ rows: 4, cols: 40, scrollback: 0 });
    await writeParts(oneShot, enc.encode(whole));
    const reference = screenOf(oneShot);
    const parts = new ShippedTerminal({ rows: 4, cols: 40, scrollback: 0 });
    for (const b of enc.encode(prefix)) {
        await writeParts(parts, new Uint8Array([b]));
    }
    await writeParts(parts, enc.encode(body));
    await writeParts(parts, enc.encode(cont));
    expect(screenOf(parts)).toBe(reference);
    // The pen landed RED (the continuation's actual effect, not just
    // "some fg exists" — code review P1-8).
    expect(parts._core._inputHandler._curAttrData?.fg & 0xff).toBe(1);
    oneShot.dispose();
    parts.dispose();
});

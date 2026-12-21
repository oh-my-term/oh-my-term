/**
 * N12 (gitea#8, M3): the vendored xterm 5.5.0 Utf8ToUtf32 interim bug and
 * its patch, verified at the decoder AND screen level.
 *
 * Bug (round7 §II.2): the interim-recovery loop tested
 * `(n = 63 & this.interim[++o])` for truthiness, so a continuation byte
 * with an all-zeros payload (the 0x80 of U+2014 "—" = E2 80 94) read as
 * "nothing stored" — a split write dropped the character: `A—B` chunked
 * `41 E2 80` + `94 42` rendered "AB". web/scripts/patch_xterm_n12.py
 * patches the locked bundle at build time; these tests are the gate the
 * plan requires (decision-tables §4.4: one-shot correctness does NOT
 * generalize to chunked writes — every split must prove equivalent).
 */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { test, expect, beforeAll } from 'vitest';

const webRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..');

/** Load the ORIGINAL (unpatched) locked bundle's Terminal. */
function loadOriginal() {
  const src = readFileSync(
    path.join(webRoot, 'node_modules', '@xterm', 'xterm', 'lib', 'xterm.js'),
    'utf8'
  );
  return buildTerminal(src);
}

/** Load the PATCHED bundle exactly as the build assembles it. */
function loadPatched() {
  const src = execFileSync('python3', [
    path.join(webRoot, 'scripts', 'patch_xterm_n12.py'),
  ], { maxBuffer: 64 * 1024 * 1024 }).toString();
  return buildTerminal(src);
}

function buildTerminal(bundleSrc) {
  const m = { exports: {} };
  // eslint-disable-next-line no-new-func
  new Function('module', 'exports', 'globalThis', bundleSrc)(m, m.exports, globalThis);
  const terminal = new m.exports.Terminal({ rows: 8, cols: 64 });
  return terminal;
}

function decoderOf(terminal) {
  return terminal._core._inputHandler._utf8Decoder;
}

/** Decode in the given chunks; returns the concatenated codepoints. */
function decodeChunked(decoder, bytes, splitAt) {
  decoder.clear();
  const out = [];
  const buf = new Uint32Array(bytes.length + 4);
  let base = 0;
  let prev = 0;
  while (prev < bytes.length) {
    const end = splitAt.find((s) => s > prev) ?? bytes.length;
    const n = decoder.decode(bytes.subarray(prev, end), buf.subarray(base));
    base += n;
    prev = end;
  }
  for (let i = 0; i < base; i++) out.push(buf[i]);
  return out;
}

function decodeOneShot(decoder, bytes) {
  decoder.clear();
  const buf = new Uint32Array(bytes.length + 4);
  const n = decoder.decode(bytes, buf);
  return Array.from(buf.subarray(0, n));
}

/** Terminal.write in explicit chunks, awaiting each callback. */
async function writeChunked(terminal, bytes, splitAt) {
  let prev = 0;
  while (prev < bytes.length) {
    const end = splitAt.find((s) => s > prev) ?? bytes.length;
    await new Promise((resolve) =>
      terminal.write(bytes.subarray(prev, end), resolve));
    prev = end;
  }
}

/** Row text of the active buffer (trimmed), via the public line API. */
function screenText(terminal) {
  const buffer = terminal._core._bufferService.buffer;
  const lines = [];
  for (let y = 0; y < terminal.rows; y++) {
    const line = buffer.lines.get(y);
    if (!line) break;
    lines.push(line.translateToString(true));
  }
  return lines.join('\n');
}

// The fixed sample: A — B (round7's exact counterexample bytes).
const A_EM_DASH_B = [0x41, 0xe2, 0x80, 0x94, 0x42];
// Exhaustive split enumeration — SHORT samples only: the mask is a
// 32-bit shift, so a long sample would silently wrap (F23, codex M3
// review). Longer streams use explicit boundary lists instead.
const ALL_SPLITS = (len) =>
  Array.from({ length: 1 << (len - 1) }, (_, mask) => {
    const splits = [];
    for (let b = 0; b < len - 1; b++) {
      if (mask & (1 << b)) splits.push(b + 1);
    }
    return splits;
  });

let patchedTerminal;
beforeAll(() => {
  patchedTerminal = loadPatched();
});

test('the locked baseline bundle still carries the bug (red side of the gate)', () => {
  const original = decoderOf(loadOriginal());
  // One-shot: correct.
  expect(decodeOneShot(original, new Uint8Array(A_EM_DASH_B))).toEqual([
    0x41, 0x2014, 0x42,
  ]);
  // The round7 chunking drops the em dash — proving the patch is load-
  // bearing, not decorative.
  expect(decodeChunked(original, new Uint8Array(A_EM_DASH_B), [3])).toEqual([
    0x41, 0x42,
  ]);
});

test('decoder equivalence across every split of A—B (patched)', () => {
  const decoder = decoderOf(loadPatched());
  const bytes = new Uint8Array(A_EM_DASH_B);
  const expected = decodeOneShot(decoder, bytes);
  expect(expected).toEqual([0x41, 0x2014, 0x42]);
  for (const splits of ALL_SPLITS(bytes.length)) {
    expect(decodeChunked(decoder, bytes, splits), `splits=${splits}`).toEqual(
      expected
    );
  }
});

test('decoder equivalence for multi-byte payloads across every split', () => {
  const decoder = decoderOf(loadPatched());
  const samples = [
    // CJK 3-byte, 4-byte emoji, combining-free BMP, control + text mix.
    Array.from(new TextEncoder().encode('你好 𝄞 ok')),
    Array.from(new TextEncoder().encode('x😀y')),
    [0x1b, 0x5b, 0x32, 0x4a, ...Array.from(new TextEncoder().encode('清'))],
  ];
  for (const sample of samples) {
    const bytes = new Uint8Array(sample);
    const expected = decodeOneShot(decoder, bytes);
    for (const splits of ALL_SPLITS(bytes.length)) {
      expect(
        decodeChunked(decoder, bytes, splits),
        `sample=${sample.map((b) => b.toString(16))} splits=${splits}`
      ).toEqual(expected);
    }
  }
});

test('64 KiB continuation writes stay equivalent (stream boundaries)', () => {
  const decoder = decoderOf(loadPatched());
  // A long stream whose 64 KiB boundaries land mid-codepoint by design
  // (F23: 6000 × 12-byte units = 72,000 bytes — the stream genuinely
  // CROSSES the 65,536 renderBuffer boundary, unlike the old 36,000-byte
  // stream whose 64 KiB split list was empty).
  const unit = Array.from(new TextEncoder().encode('A—B中😀'));
  const stream = [];
  for (let i = 0; i < 6000; i++) stream.push(...unit);
  const bytes = new Uint8Array(stream);
  const expected = decodeOneShot(decoder, bytes);
  // Split every 65536 bytes (the renderBuffer chunk size) AND at a
  // hand-picked offset that cuts the em dash's E2 80 | 94 across a boundary.
  const splits = [];
  for (let s = 65536; s < bytes.length; s += 65536) splits.push(s);
  expect(splits.length).toBeGreaterThan(0);
  // Find one mid-em-dash boundary: the pattern 41 E2 80 | 94.
  const pattern = [0x41, 0xe2, 0x80];
  outer: for (let i = 0; i + 4 < bytes.length; i++) {
    if (
      bytes[i] === pattern[0] &&
      bytes[i + 1] === pattern[1] &&
      bytes[i + 2] === pattern[2] &&
      bytes[i + 3] === 0x94
    ) {
      splits.push(i + 3); // cut between 80 and 94
      break outer;
    }
  }
  splits.sort((a, b) => a - b);
  expect(decodeChunked(decoder, bytes, splits)).toEqual(expected);
});

test('unterminated trailing codepoint parks across writes', () => {
  const decoder = decoderOf(loadPatched());
  const buf = new Uint32Array(16);
  decoder.clear();
  // Feed a lead + one continuation, then stop: NOTHING decodes yet.
  let n = decoder.decode(new Uint8Array([0xf0, 0x9f]), buf);
  expect(n).toBe(0);
  // Complete the 4-byte emoji across two more writes.
  n += decoder.decode(new Uint8Array([0x98]), buf.subarray(n));
  expect(n).toBe(0);
  n = decoder.decode(new Uint8Array([0x80]), buf.subarray(n));
  expect(n).toBe(1);
  expect(buf[0]).toBe(0x1f600); // 😀
});

test('screen-level equivalence: chunked write renders what one-shot renders', async () => {
  const oneShot = loadPatched();
  const chunked = loadPatched();
  const bytes = new Uint8Array([
    ...Array.from(new TextEncoder().encode('hello ')),
    0xe2, 0x80, 0x94,
    ...Array.from(new TextEncoder().encode(' 世界😀')),
  ]);
  await new Promise((r) => oneShot.write(bytes, r));
  // F23: offsets INSIDE the multibyte characters (byte layout:
  // hello=0..5, ' '=5, —=6..9, ' '=9, 世=10..13, 界=13..16, 😀=16..20).
  // 8 cuts the em dash's 80|94; 11 cuts 世 mid-codepoint; 18 cuts the
  // emoji's tail — the old [6, 9] sat on character boundaries and never
  // exercised the interim path.
  await writeChunked(chunked, bytes, [8, 11, 18]);
  expect(screenText(chunked)).toBe(screenText(oneShot));
  expect(screenText(oneShot)).toContain('—');
  expect(screenText(oneShot)).toContain('😀');
});

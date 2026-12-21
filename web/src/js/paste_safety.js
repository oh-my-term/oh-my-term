// Terminal copy-time sanitization. Spec §6.7.
//
// sanitizeForCopy(text, mode) → { text, flags }
//   - text:  NFC-normalized, with zero-width chars stripped in strict|lenient
//   - flags: { stripped, bidi, mixedScript, tokens }
//       stripped     — true if any zero-width char was removed
//       bidi         — true if any U+202A..U+202E appears (NOT stripped)
//       mixedScript  — true if any single token mixes Latin with Cyrillic/Greek
//       tokens       — array of offending mixed-script token strings (for the modal)
//
// mode:
//   'strict'  — full pipeline; caller shows toast / modal for flags
//   'lenient' — strips but does NOT set bidi/mixedScript flags (no modal, no toast)
//   'off'     — passes raw text through unchanged; all flags false
//
// Pure function. No DOM, no clipboard, no toast. The caller in terminal.js
// decides how to present the flags. Tested with vitest.

export const ZERO_WIDTH_CHARS = new Set([
  '\u200B', // ZERO WIDTH SPACE
  '\u200C', // ZERO WIDTH NON-JOINER
  '\u200D', // ZERO WIDTH JOINER
  '\u2060', // WORD JOINER
  '\uFEFF', // BYTE ORDER MARK / ZERO WIDTH NO-BREAK SPACE
]);

export const BIDI_OVERRIDE_CHARS = new Set([
  '\u202A', // LEFT-TO-RIGHT EMBEDDING
  '\u202B', // RIGHT-TO-LEFT EMBEDDING
  '\u202C', // POP DIRECTIONAL FORMATTING
  '\u202D', // LEFT-TO-RIGHT OVERRIDE
  '\u202E', // RIGHT-TO-LEFT OVERRIDE
]);

function hasBidiOverride(s) {
  for (const c of s) {
    if (BIDI_OVERRIDE_CHARS.has(c)) return true;
  }
  return false;
}

function stripZeroWidth(s) {
  let out = '';
  let stripped = false;
  for (const c of s) {
    if (ZERO_WIDTH_CHARS.has(c)) { stripped = true; continue; }
    out += c;
  }
  return { out, stripped };
}

export function sanitizeForCopy(text, mode) {
  if (mode === 'off') {
    return { text, flags: { stripped: false, bidi: false, mixedScript: false, tokens: [] } };
  }

  // 1. NFC-normalize first so downstream checks operate on canonical text.
  const nfc = text.normalize('NFC');

  // 2. Bi-di override is a FLAG, not a STRIP — populate clipboard, warn user.
  const bidi = hasBidiOverride(nfc);

  // 3. Strip zero-width chars. Applies in both strict and lenient.
  const { out: strippedText, stripped } = stripZeroWidth(nfc);

  // 4. Mixed-script detection. Only in strict. Lenient returns mixedScript=false.
  let mixedScript = false;
  let tokens = [];
  if (mode === 'strict') {
    const found = detectMixedScriptTokens(strippedText);
    if (found.length > 0) {
      mixedScript = true;
      tokens = found;
    }
  }

  return { text: strippedText, flags: { stripped, bidi, mixedScript, tokens } };
}

// Ranges used for mixed-script detection. Any single token that contains BOTH
// a Latin char AND a char from one of the "lookalike" ranges is reported.
// Digits, punctuation, and CJK are classified as NEUTRAL and do not trigger.
const LATIN_RANGES = [
  [0x0041, 0x005A],  // A-Z
  [0x0061, 0x007A],  // a-z
  [0x00C0, 0x024F],  // Latin-1 supplement + Latin Extended-A/B
];

// Cyrillic lookalike ranges (covers Cyrillic, Cyrillic Supplement, Cyrillic Ext-A/B).
const CYRILLIC_RANGES = [
  [0x0400, 0x04FF],
  [0x0500, 0x052F],
  [0x2DE0, 0x2DFF],
  [0xA640, 0xA69F],
];

// Greek lookalike ranges (Greek + Greek Extended).
const GREEK_RANGES = [
  [0x0370, 0x03FF],
  [0x1F00, 0x1FFF],
];

function inRanges(cp, ranges) {
  for (const [lo, hi] of ranges) {
    if (cp >= lo && cp <= hi) return true;
  }
  return false;
}

// Classify a single code point. Returns 'latin', 'cyrillic', 'greek', or 'neutral'.
// Neutral = digits, punctuation, whitespace, CJK, etc. — anything that does NOT
// contribute to mixed-script flagging.
function classifyCodepoint(cp) {
  if (inRanges(cp, LATIN_RANGES)) return 'latin';
  if (inRanges(cp, CYRILLIC_RANGES)) return 'cyrillic';
  if (inRanges(cp, GREEK_RANGES)) return 'greek';
  return 'neutral';
}

// Tokenize on whitespace. Using Intl.Segmenter would be overkill here — for
// homoglyph detection we only care about contiguous non-whitespace runs
// ("tokens" in shell-copy sense). This matches how an attacker would embed
// a homoglyphed URL or identifier.
function tokenize(s) {
  return s.split(/\s+/).filter(t => t.length > 0);
}

// Wiring function for the terminal copy handler. Exported for unit tests.
// Deps are injected so tests can mock clipboard / toast / modal.
export async function handleTerminalCopy(selection, deps) {
  if (!selection) return;
  const { mode, clipboard, toast, confirmModal } = deps;

  if (mode === 'off') {
    await clipboard.writeText(selection);
    return;
  }

  const { text, flags } = sanitizeForCopy(selection, mode);

  if (mode === 'strict' && flags.mixedScript) {
    const ok = await confirmModal({ tokens: flags.tokens });
    if (!ok) return; // user declined — no clipboard write
  }

  await clipboard.writeText(text);

  if (mode === 'strict' && flags.bidi) {
    toast(
      'Copied text contained direction-override characters. Paste into a plain text editor to inspect before running.',
      5000,
      true,
    );
  }
}

function detectMixedScriptTokens(s) {
  const offenders = [];
  for (const tok of tokenize(s)) {
    let hasLatin = false, hasCyr = false, hasGreek = false;
    for (const c of tok) {
      const cp = c.codePointAt(0);
      const klass = classifyCodepoint(cp);
      if (klass === 'latin') hasLatin = true;
      else if (klass === 'cyrillic') hasCyr = true;
      else if (klass === 'greek') hasGreek = true;
    }
    if (hasLatin && (hasCyr || hasGreek)) {
      offenders.push(tok);
    }
  }
  return offenders;
}

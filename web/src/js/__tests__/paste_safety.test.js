import { describe, it, expect } from 'vitest';
import { sanitizeForCopy, ZERO_WIDTH_CHARS, BIDI_OVERRIDE_CHARS } from '../paste_safety.js';

describe('sanitizeForCopy — strip zero-width', () => {
  it('strips U+200B (ZWSP)', () => {
    const input = 'cu\u200Brl example.com';
    const out = sanitizeForCopy(input, 'strict');
    expect(out.text).toBe('curl example.com');
    expect(out.flags.stripped).toBe(true);
  });

  it('strips U+200C (ZWNJ)', () => {
    const out = sanitizeForCopy('a\u200Cb', 'strict');
    expect(out.text).toBe('ab');
    expect(out.flags.stripped).toBe(true);
  });

  it('strips U+200D (ZWJ)', () => {
    const out = sanitizeForCopy('x\u200Dy', 'strict');
    expect(out.text).toBe('xy');
    expect(out.flags.stripped).toBe(true);
  });

  it('strips U+2060 (WJ)', () => {
    const out = sanitizeForCopy('foo\u2060bar', 'strict');
    expect(out.text).toBe('foobar');
    expect(out.flags.stripped).toBe(true);
  });

  it('strips U+FEFF (BOM)', () => {
    const out = sanitizeForCopy('\uFEFFhello', 'strict');
    expect(out.text).toBe('hello');
    expect(out.flags.stripped).toBe(true);
  });

  it('strips all five in one input', () => {
    const input = 'a\u200Bb\u200Cc\u200Dd\u2060e\uFEFFf';
    const out = sanitizeForCopy(input, 'strict');
    expect(out.text).toBe('abcdef');
  });

  it('leaves non-flagged text untouched', () => {
    const out = sanitizeForCopy('hello world', 'strict');
    expect(out.text).toBe('hello world');
    expect(out.flags.stripped).toBe(false);
    expect(out.flags.bidi).toBe(false);
    expect(out.flags.mixedScript).toBe(false);
  });

  it('exports the five zero-width chars as a Set', () => {
    expect(ZERO_WIDTH_CHARS.has('\u200B')).toBe(true);
    expect(ZERO_WIDTH_CHARS.has('\u200C')).toBe(true);
    expect(ZERO_WIDTH_CHARS.has('\u200D')).toBe(true);
    expect(ZERO_WIDTH_CHARS.has('\u2060')).toBe(true);
    expect(ZERO_WIDTH_CHARS.has('\uFEFF')).toBe(true);
    expect(ZERO_WIDTH_CHARS.size).toBe(5);
  });
});

describe('sanitizeForCopy — NFC normalization', () => {
  it('NFC-normalizes decomposed é (NFD) into precomposed (NFC)', () => {
    const nfd = 'cafe\u0301';     // e + combining acute
    const nfc = 'caf\u00E9';       // precomposed é
    expect(nfd).not.toBe(nfc);
    const out = sanitizeForCopy(nfd, 'strict');
    expect(out.text).toBe(nfc);
  });
});

describe('sanitizeForCopy — bi-di override detection', () => {
  it('flags U+202A (LRE)', () => {
    const out = sanitizeForCopy('rm -rf \u202A/safe\u202C', 'strict');
    expect(out.flags.bidi).toBe(true);
    // Text is NOT stripped — clipboard still populated (flag, not strip)
    expect(out.text).toContain('\u202A');
  });

  it('flags U+202B (RLE)', () => {
    expect(sanitizeForCopy('\u202Bx', 'strict').flags.bidi).toBe(true);
  });

  it('flags U+202C (PDF)', () => {
    expect(sanitizeForCopy('\u202Cx', 'strict').flags.bidi).toBe(true);
  });

  it('flags U+202D (LRO)', () => {
    expect(sanitizeForCopy('\u202Dx', 'strict').flags.bidi).toBe(true);
  });

  it('flags U+202E (RLO)', () => {
    expect(sanitizeForCopy('\u202Ex', 'strict').flags.bidi).toBe(true);
  });

  it('does not flag nearby non-override chars', () => {
    // U+2029 (paragraph separator) is outside the range
    expect(sanitizeForCopy('x\u2029y', 'strict').flags.bidi).toBe(false);
    // U+202F (narrow NBSP) is outside the range
    expect(sanitizeForCopy('x\u202Fy', 'strict').flags.bidi).toBe(false);
  });

  it('exports the five bi-di chars as a Set', () => {
    expect(BIDI_OVERRIDE_CHARS.size).toBe(5);
    for (const c of ['\u202A', '\u202B', '\u202C', '\u202D', '\u202E']) {
      expect(BIDI_OVERRIDE_CHARS.has(c)).toBe(true);
    }
  });
});

describe('sanitizeForCopy — mixed-script detection', () => {
  it('flags Latin + Cyrillic in one token ("pаypal" with Cyrillic а)', () => {
    // "pаypal" — the second char is Cyrillic U+0430, which visually renders as Latin 'a'.
    const word = 'p\u0430ypal';
    const out = sanitizeForCopy(word, 'strict');
    expect(out.flags.mixedScript).toBe(true);
    expect(out.flags.tokens).toContain(word);
  });

  it('flags Latin + Greek in one token ("prοd" with Greek omicron)', () => {
    // U+03BF is Greek omicron, looks like Latin 'o'.
    const word = 'pr\u03BFd';
    const out = sanitizeForCopy(word, 'strict');
    expect(out.flags.mixedScript).toBe(true);
    expect(out.flags.tokens).toContain(word);
  });

  it('does NOT flag pure Latin word', () => {
    const out = sanitizeForCopy('prod example.com', 'strict');
    expect(out.flags.mixedScript).toBe(false);
    expect(out.flags.tokens).toEqual([]);
  });

  it('does NOT flag pure Cyrillic word', () => {
    const out = sanitizeForCopy('\u0440\u0430\u0437', 'strict');  // "раз"
    expect(out.flags.mixedScript).toBe(false);
  });

  it('does NOT flag CJK mixed with Latin (allowed combination)', () => {
    const out = sanitizeForCopy('hello 世界', 'strict');
    expect(out.flags.mixedScript).toBe(false);
  });

  it('does NOT flag digits adjacent to Latin letters', () => {
    const out = sanitizeForCopy('abc123', 'strict');
    expect(out.flags.mixedScript).toBe(false);
  });

  it('flags only tokens that mix; reports each offender', () => {
    // First token safe, second token Latin+Cyrillic, third safe.
    const out = sanitizeForCopy('safe p\u0430ypal clean', 'strict');
    expect(out.flags.mixedScript).toBe(true);
    expect(out.flags.tokens.length).toBe(1);
    expect(out.flags.tokens[0]).toBe('p\u0430ypal');
  });

  it('lenient mode does not flag mixed-script even when present', () => {
    const out = sanitizeForCopy('p\u0430ypal', 'lenient');
    expect(out.flags.mixedScript).toBe(false);
  });

  it('off mode passes raw text with no flags', () => {
    const out = sanitizeForCopy('p\u0430ypal\u200B', 'off');
    expect(out.text).toBe('p\u0430ypal\u200B');  // unchanged
    expect(out.flags.stripped).toBe(false);
    expect(out.flags.mixedScript).toBe(false);
  });
});

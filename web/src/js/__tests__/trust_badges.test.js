// Unit tests for the verified_hosts.js allow-list. Loads the source file as
// plain text so test execution does not depend on `make assemble`.
import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';

const verifiedHostsSource = readSource('js/verified_hosts.js');

let VERIFIED_CODE_HOSTS;

beforeAll(() => {
  // verified_hosts.js is a class-method-fragment style file: it assigns to a
  // top-level scope expected to live inside TerminalApp. For testability,
  // the file must expose its allow-list via `globalThis.VERIFIED_CODE_HOSTS = [...]`
  // when loaded as a standalone script.
  const fn = new Function(verifiedHostsSource + '\nreturn globalThis.VERIFIED_CODE_HOSTS;');
  VERIFIED_CODE_HOSTS = fn();

});

describe('VERIFIED_CODE_HOSTS allow-list', () => {
  it('is an array of lowercase origin strings', () => {
    expect(Array.isArray(VERIFIED_CODE_HOSTS)).toBe(true);
    for (const h of VERIFIED_CODE_HOSTS) {
      expect(typeof h).toBe('string');
      expect(h).toBe(h.toLowerCase());
      // Origin means scheme://host[:port] — no path, no trailing slash.
      expect(h).toMatch(/^https?:\/\/[a-z0-9.-]+(:\d+)?$/);
    }
  });

  it('contains at least the canonical app.omt.xxx entry', () => {
    expect(VERIFIED_CODE_HOSTS).toContain('https://app.omt.xxx');
  });
});

// Unit tests for "Upgrade skipped to verified" flow (v3.13.1 follow-up).
//
// Covers the pure state-machine primitive upgradeSkippedEntry and the
// renderer surfacing the per-row "Upgrade" action button for skipped
// entries. Plan reference: (archived plans, see git history)
// (Tests #5 and T3 in the combined matrix; T7 is the manual UI pairing.)
//
// Contract for upgradeSkippedEntry(entry, enteredTrustCode, expectedTrustCode, nowIso):
//   - entry.verification !== 'skipped'   → null (refuse to upgrade a non-skipped row)
//   - entered !== expected → null (wrong code, entry unchanged)
//   - match                              → new entry with
//       verification = 'bootstrap', verified_at = nowIso
//     (original entry object MUST NOT be mutated)
//
// Crockford Base32 comparison ignores case, whitespace and hyphens. Malformed
// input fails closed.
import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const verifiedHostsSource = readSource('js/verified_hosts.js');
const trustSource = readSource('js/trust.js');

let app;

beforeAll(() => {
  new Function(verifiedHostsSource)();
  const codecSource = `
    class TrustApp {
      constructor() { this.VERIFIED_CODE_HOSTS = globalThis.VERIFIED_CODE_HOSTS; }
      ${trustSource}
    }
    return new TrustApp();
  `;
  app = new Function(codecSource)();
});

// --- A. upgradeSkippedEntry — pure state machine ---------------------------

describe('upgradeSkippedEntry', () => {
  const SKIPPED_ENTRY = Object.freeze({
    fingerprint: 'ed25519:AAA',
    device_name: 'lab-pi',
    hostname: 'pi.local',
    first_seen: '2026-04-18T10:00:00.000Z',
    last_seen:  '2026-04-18T11:00:00.000Z',
    signed: true,
    verification: 'skipped',
    verified_at: null,
  });
  const EXPECTED = 'FM7NACS135VV46EHFGBQCG6G94';
  const EXPECTED_COMMIT = 'abcdef0123456789';
  const NOW = '2026-04-19T09:30:00.000Z';

  it('matching trust code flips verification to "bootstrap" and stamps verified_at', () => {
    const out = app.upgradeSkippedEntry(SKIPPED_ENTRY, EXPECTED, EXPECTED, NOW);
    expect(out).not.toBeNull();
    expect(out.verification).toBe('bootstrap');
    expect(out.verified_at).toBe(NOW);
    // Other fields preserved unchanged — we only upgrade the trust label.
    expect(out.fingerprint).toBe(SKIPPED_ENTRY.fingerprint);
    expect(out.device_name).toBe(SKIPPED_ENTRY.device_name);
    expect(out.first_seen).toBe(SKIPPED_ENTRY.first_seen);
    expect(out.last_seen).toBe(SKIPPED_ENTRY.last_seen);
  });

  it('comparison accepts lowercase and grouped user input', () => {
    const out = app.upgradeSkippedEntry(
      SKIPPED_ENTRY,
      'fm7na-cs135-vv46e-hfgbq-cg6g94',
      EXPECTED,
      NOW,
    );
    expect(out).not.toBeNull();
    expect(out.verification).toBe('bootstrap');
  });

  it('comparison accepts the 16-hex bootstrap commit', () => {
    const out = app.upgradeSkippedEntry(
      SKIPPED_ENTRY,
      EXPECTED_COMMIT.toUpperCase(),
      EXPECTED_COMMIT,
      NOW,
    );
    expect(out).not.toBeNull();
    expect(out.verification).toBe('bootstrap');
  });

  it('mismatching trust code returns null — entry unchanged', () => {
    const wrong = '0M7NACS135VV46EHFGBQCG6G94';
    const out = app.upgradeSkippedEntry(SKIPPED_ENTRY, wrong, EXPECTED, NOW);
    expect(out).toBeNull();
  });

  it('rejects non-skipped entries (bootstrap/rotation already verified)', () => {
    const bootstrapped = { ...SKIPPED_ENTRY, verification: 'bootstrap', verified_at: '2026-04-17T00:00:00.000Z' };
    expect(app.upgradeSkippedEntry(bootstrapped, EXPECTED, EXPECTED, NOW)).toBeNull();
    const rotated = { ...SKIPPED_ENTRY, verification: 'rotation', verified_at: '2026-04-17T00:00:00.000Z' };
    expect(app.upgradeSkippedEntry(rotated, EXPECTED, EXPECTED, NOW)).toBeNull();
  });

  it('rejects entries that have no verification field (fail closed until migrated)', () => {
    const legacy = { ...SKIPPED_ENTRY };
    delete legacy.verification;
    delete legacy.verified_at;
    expect(app.upgradeSkippedEntry(legacy, EXPECTED, EXPECTED, NOW)).toBeNull();
  });

  it('rejects null / undefined entry input', () => {
    expect(app.upgradeSkippedEntry(null, EXPECTED, EXPECTED, NOW)).toBeNull();
    expect(app.upgradeSkippedEntry(undefined, EXPECTED, EXPECTED, NOW)).toBeNull();
  });

  it('rejects malformed trust codes', () => {
    expect(app.upgradeSkippedEntry(SKIPPED_ENTRY, 'short', EXPECTED, NOW)).toBeNull();
    expect(app.upgradeSkippedEntry(SKIPPED_ENTRY, EXPECTED, 'short', NOW)).toBeNull();
    expect(app.upgradeSkippedEntry(SKIPPED_ENTRY, 'IM7NACS135VV46EHFGBQCG6G94', EXPECTED, NOW)).toBeNull();
    expect(app.upgradeSkippedEntry(SKIPPED_ENTRY, EXPECTED, 'FM7NACS135VV46EHFGBQCG6G9U', NOW)).toBeNull();
  });

  it('does NOT mutate the input entry on success', () => {
    const entry = { ...SKIPPED_ENTRY };
    const before = JSON.stringify(entry);
    app.upgradeSkippedEntry(entry, EXPECTED, EXPECTED, NOW);
    expect(JSON.stringify(entry)).toBe(before);
  });
});

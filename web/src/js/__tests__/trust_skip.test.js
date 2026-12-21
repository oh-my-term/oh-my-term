// Unit tests for Task 1 (opt-in skip verification on first connection).
// Covers three layers:
//   A) trust.js pure helpers — applySkipVerification / applyBootstrapVerification
//      / migrateKnownHostsEntry. These are the state-machine primitives the
//      e2e.js runtime uses at the known-hosts save point.
//   B) tofu_prompt.js model — skipAllowed flag is set only in bootstrap mode.
//   C) trust.js renderTrustedDevicesList — renders a "Verified via" column with
//      a visible warning marker for 'skipped' entries so the user can audit
//      their own trust decisions locally (server audit deferred).
import { describe, it, expect, beforeAll, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { buildTofuPromptModel } from '../tofu_prompt.js';

const verifiedHostsSource = readSource('js/verified_hosts.js');
const trustSource = readSource('js/trust.js');
const e2eSource = readSource('js/e2e.js');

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

// --- A. trust.js pure helpers ----------------------------------------------

describe('applySkipVerification', () => {
  it('tags entry with verification:"skipped" and null verified_at', () => {
    const entry = {
      fingerprint: 'ed25519:XYZ',
      device_name: 'lab-pi',
      hostname: 'pi.local',
      first_seen: '2026-04-18T10:00:00.000Z',
      last_seen:  '2026-04-18T10:00:00.000Z',
      signed: false,
    };
    const out = app.applySkipVerification(entry);
    expect(out.verification).toBe('skipped');
    expect(out.verified_at).toBe(null);
    // Non-destructive: other fields preserved.
    expect(out.fingerprint).toBe('ed25519:XYZ');
    expect(out.first_seen).toBe('2026-04-18T10:00:00.000Z');
  });

  it('does not mutate the input entry', () => {
    const entry = { fingerprint: 'x', first_seen: 'y', last_seen: 'z' };
    const before = JSON.stringify(entry);
    app.applySkipVerification(entry);
    expect(JSON.stringify(entry)).toBe(before);
  });
});

describe('applyBootstrapVerification', () => {
  it('tags entry with verification:"bootstrap" and verified_at timestamp', () => {
    const entry = { fingerprint: 'ed25519:ABC', first_seen: '2026-04-18T09:00:00.000Z' };
    const nowIso = '2026-04-18T10:00:00.000Z';
    const out = app.applyBootstrapVerification(entry, nowIso);
    expect(out.verification).toBe('bootstrap');
    expect(out.verified_at).toBe(nowIso);
  });

  it('accepts "rotation" mode when passed explicitly', () => {
    const entry = { fingerprint: 'ed25519:NEW', first_seen: '2026-04-18T09:00:00.000Z' };
    const nowIso = '2026-04-18T10:00:00.000Z';
    const out = app.applyBootstrapVerification(entry, nowIso, 'rotation');
    expect(out.verification).toBe('rotation');
    expect(out.verified_at).toBe(nowIso);
  });
});

describe('migrateKnownHostsEntry', () => {
  it('defaults verification:"bootstrap" when field is missing (historic entry)', () => {
    const entry = {
      fingerprint: 'ed25519:LEGACY',
      first_seen: '2026-01-01T00:00:00.000Z',
      last_seen:  '2026-01-05T00:00:00.000Z',
    };
    const out = app.migrateKnownHostsEntry(entry);
    expect(out.verification).toBe('bootstrap');
    // first_seen becomes the best-effort verified_at for legacy entries — we
    // do NOT claim "just verified now" because that would falsely refresh the
    // timestamp on every app load.
    expect(out.verified_at).toBe('2026-01-01T00:00:00.000Z');
  });

  it('preserves existing verification field untouched', () => {
    const entry = {
      fingerprint: 'ed25519:X',
      first_seen: '2026-04-18T09:00:00.000Z',
      verification: 'skipped',
      verified_at: null,
    };
    const out = app.migrateKnownHostsEntry(entry);
    expect(out.verification).toBe('skipped');
    expect(out.verified_at).toBe(null);
  });

  it('returns null for null input (caller passes { [id]: null } when entry deleted)', () => {
    expect(app.migrateKnownHostsEntry(null)).toBe(null);
    expect(app.migrateKnownHostsEntry(undefined)).toBe(null);
  });
});

// --- B. tofu_prompt.js model ------------------------------------------------

describe('buildTofuPromptModel — skipAllowed flag', () => {
  it('bootstrap:true sets skipAllowed:true (escape hatch allowed only on first connection)', () => {
    const m = buildTofuPromptModel({ bootstrap: true });
    expect(m.skipAllowed).toBe(true);
  });

  it('bootstrap:false (rotation) sets skipAllowed:false — no skip on key rotation, ever', () => {
    const m = buildTofuPromptModel({ bootstrap: false });
    expect(m.skipAllowed).toBe(false);
  });
});

// --- C. authVersion 2 skip persistence (no re-prompt loop) ------------------

describe('authVersion 2 skip verification persistence', () => {
  it('saves skipped trust on first authVersion 2 connect and silently matches on subsequent connects', async () => {
    const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'https://example.com' });
    const prevWindow = globalThis.window;
    const prevDocument = globalThis.document;
    const prevStorage = globalThis.localStorage;
    try {
      globalThis.window = dom.window;
      globalThis.document = dom.window.document;
      globalThis.localStorage = dom.window.localStorage;
      dom.window.__omtTofu = { buildTofuPromptModel };
      dom.window.__omtTrustedDevices = {
        probeEphemeralStorage: async () => false,
        recordAcceptance: async () => {},
        canAcceptFingerprintChange: () => true,
      };
      const cls = new Function(`
        class SkipE2EApp {
          constructor() {
            this.VERIFIED_CODE_HOSTS = globalThis.VERIFIED_CODE_HOSTS;
            this.terminals = {};
            this.devices = [];
            this.allDevices = [];
          }
          ${trustSource}
          ${e2eSource}
        }
        return SkipE2EApp;
      `)();
      const e2eApp = new cls();
      e2eApp._showTofuModal = vi.fn(async (_model, ctx) => {
        expect(typeof ctx.onSubmitSkipVerification).toBe('function');
        const ok = await ctx.onSubmitSkipVerification();
        return ok ? 'skipped' : false;
      });
      e2eApp._postTrustEvent = vi.fn();

      const deviceId = 'direct_127_0_0_1_4222';
      const fp = 'SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8';
      const rawB64 = Buffer.alloc(32, 7).toString('base64');

      const firstOk = await e2eApp._knownHostsCheck(
        deviceId, fp, 'm6', undefined, undefined, rawB64, null,
        { authVersion: 2, signatureAlgorithm: 1 },
      );
      expect(firstOk).toBe(true);
      expect(e2eApp._showTofuModal).toHaveBeenCalledTimes(1);

      const saved = e2eApp._knownHostsLoad()[deviceId];
      expect(saved?.verification).toBe('skipped');
      expect(saved?.auth_version).toBe(2);
      expect(saved?.pubkey_raw_b64).toBe(rawB64);

      // Second connect (e.g. terminal attach immediately after catalog reserve)
      // MUST match silently without re-opening the TOFU modal.
      const secondOk = await e2eApp._knownHostsCheck(
        deviceId, fp, 'm6', undefined, undefined, rawB64, null,
        { authVersion: 2, signatureAlgorithm: 1 },
      );
      expect(secondOk).toBe(true);
      expect(e2eApp._showTofuModal).toHaveBeenCalledTimes(1);
    } finally {
      globalThis.window = prevWindow;
      globalThis.document = prevDocument;
      globalThis.localStorage = prevStorage;
    }
  });

  it('accepts mobile acct_ and local_ workspace composite IDs in known_hosts validation', () => {
    const cls = new Function(`
      class IdApp {
        constructor() {
          this._workspaceProfiles = [
            { id: 'acct_0123456789abcdef0123456789abcdef' },
            { id: 'local_AbCdEf0123456789' },
            { id: 'p_0123456789abcdef0123456789abcdef' },
          ];
        }
        ${e2eSource}
      }
      return IdApp;
    `)();
    const app = new cls();
    expect(app._isValidKnownHostsDeviceId('acct_0123456789abcdef0123456789abcdef~dev123')).toBe(true);
    expect(app._isValidKnownHostsDeviceId('local_AbCdEf0123456789~direct_127_0_0_1_4222')).toBe(true);
    expect(app._isValidKnownHostsDeviceId('p_0123456789abcdef0123456789abcdef~dev123')).toBe(true);
    expect(app._isValidKnownHostsDeviceId('evil_0123456789abcdef~dev123')).toBe(false);
    // Ensure server-supplied catalog fingerprints cannot bypass local known_hosts check
    expect(e2eSource).toContain('!viewerTarget.fingerprintFromServer');
    expect(e2eSource).toContain('!hasConflictingPin');
  });

  it('inherits native workspace pin for account direct devices and flags key rotation', async () => {
    const profileId = 'p_0123456789abcdef0123456789abcdef';
    const accountDeviceId = 'dev_acct_direct_01';
    const fullDeviceId = `${profileId}~${accountDeviceId}`;
    const oldFp = 'ed25519:' + 'aa'.repeat(32);
    const newFp = 'ed25519:' + 'bb'.repeat(32);
    const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'https://example.com' });
    const prevWindow = globalThis.window;
    const prevDocument = globalThis.document;
    const prevStorage = globalThis.localStorage;
    try {
      globalThis.window = dom.window;
      globalThis.document = dom.window.document;
      globalThis.localStorage = dom.window.localStorage;
      dom.window.__omtTofu = { buildTofuPromptModel };
      dom.window.__omtTrustedDevices = {
        probeEphemeralStorage: async () => false,
        recordAcceptance: async () => {},
        canAcceptFingerprintChange: () => true,
      };
      const cls = new Function(`
        class TrustApp {
          constructor() {
            this.VERIFIED_CODE_HOSTS = globalThis.VERIFIED_CODE_HOSTS;
            this.terminals = {};
            this.devices = [];
            this.allDevices = [];
            this._shellInfo = { multi_profile: true };
            this._workspaceProfiles = [{ id: '${profileId}' }];
            this._hostInvoke = async (cmd, args) => {
              if (cmd === 'profile_workspace_read_trust' && args.profileId === '${profileId}') {
                return JSON.stringify({
                  '${accountDeviceId}': { fingerprint: '${oldFp}', verification: 'bootstrap', verified_at: '2026-04-18T10:00:00.000Z' },
                });
              }
              return null;
            };
          }
          ${trustSource}
          ${e2eSource}
        }
        return TrustApp;
      `)();
      const trustApp = new cls();
      trustApp._postTrustEvent = vi.fn();
      let seenModel = null;
      trustApp._showTofuModal = vi.fn(async (model) => {
        seenModel = model;
        return false;
      });
      // Window B starts with empty localStorage and inherits native pin keyed by accountEndpointId
      await trustApp._inheritWorkspaceTrust(profileId, fullDeviceId, accountDeviceId, 'direct_127_0_0_1_4222');
      const loaded = trustApp._knownHostsLoad();
      expect(loaded[fullDeviceId]?.fingerprint).toBe(oldFp);
      // Presenting a different key MUST open rotation modal (bootstrap:false, skipAllowed:false) and reject
      const verdict = await trustApp._knownHostsCheck(fullDeviceId, newFp, 'acct-direct');
      expect(trustApp._showTofuModal).toHaveBeenCalledTimes(1);
      expect(seenModel?.bootstrap).toBe(false);
      expect(seenModel?.skipAllowed).toBe(false);
      expect(verdict).toBe(false);

      // Own account window (profileId omitted) MUST ALSO inherit & commit native trust
      const ownStore = {
        [accountDeviceId]: { fingerprint: oldFp, verification: 'bootstrap', verified_at: '2026-04-18T10:00:00.000Z' },
      };
      const ownUpdates = [];
      dom.window.localStorage.clear();
      trustApp._hostInvoke = async (cmd, args) => {
        if (cmd === 'profile_workspace_read_trust' && !args?.profileId) {
          return JSON.stringify(ownStore);
        }
        if (cmd === 'profile_workspace_update_trust' && !args?.profileId) {
          ownUpdates.push(args);
          return null;
        }
        return null;
      };
      await trustApp._inheritWorkspaceTrust(undefined, accountDeviceId, accountDeviceId, 'direct_127_0_0_1_4222');
      expect(trustApp._knownHostsLoad()[accountDeviceId]?.fingerprint).toBe(oldFp);
      await trustApp._commitWorkspaceTrust(accountDeviceId, { fingerprint: oldFp, verification: 'bootstrap' });
      expect(ownUpdates).toHaveLength(1);
      expect(ownUpdates[0].deviceId).toBe(accountDeviceId);
    } finally {
      globalThis.window = prevWindow;
      globalThis.document = prevDocument;
      globalThis.localStorage = prevStorage;
    }
  });
});

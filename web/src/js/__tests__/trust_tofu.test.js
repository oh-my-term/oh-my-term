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

function fixtureOld() {
  return {
    device_name: 'laptop-robin',
    hostname: 'robin-mbp.local',
    fingerprint: 'ed25519:AB12CD34',
    first_seen: '2026-01-12T10:00:00.000Z',
    signed: true, // came from signed_meta
  };
}
function fixtureNew() {
  return {
    fingerprint: 'ed25519:EF56GH78',
    first_seen: '2026-04-17T09:30:00.000Z',
  };
}

describe('showTofuPrompt — fingerprint change DOM', () => {
  it('renders old device identity context and both fingerprints', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    app.showTofuPrompt(dom.window.document, fixtureOld(), fixtureNew());
    const modal = dom.window.document.querySelector('[data-dialog="tofu"]');
    expect(modal).not.toBeNull();
    const text = modal.textContent;
    expect(text).toContain('laptop-robin');
    expect(text).toContain('robin-mbp.local');
    expect(text).toContain('ed25519:AB12CD34');
    expect(text).toContain('ed25519:EF56GH78');
    expect(text).toContain('first seen 2026-01-12');
    expect(text).toContain('just now');
  });

  it('REJECT is the default-focused button', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    app.showTofuPrompt(dom.window.document, fixtureOld(), fixtureNew());
    const doc = dom.window.document;
    const rejectBtn = doc.querySelector('[data-dialog="tofu"] [data-action="reject"]');
    const acceptBtn = doc.querySelector('[data-dialog="tofu"] [data-action="accept"]');
    expect(rejectBtn).not.toBeNull();
    expect(acceptBtn).not.toBeNull();
    // The spec is explicit: "Reject (safe default)" with default focus.
    expect(rejectBtn.getAttribute('autofocus')).not.toBeNull();
    expect(acceptBtn.getAttribute('autofocus')).toBeNull();
    // And rendered so Reject is visually first and tab-order first.
    const btns = doc.querySelectorAll('[data-dialog="tofu"] button');
    expect(btns[0]).toBe(rejectBtn);
  });

  it('Reject click resolves promise with false', async () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    const p = app.showTofuPrompt(dom.window.document, fixtureOld(), fixtureNew());
    dom.window.document.querySelector('[data-dialog="tofu"] [data-action="reject"]').click();
    const result = await p;
    expect(result).toBe(false);
  });

  it('Accept click resolves promise with true', async () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    const p = app.showTofuPrompt(dom.window.document, fixtureOld(), fixtureNew());
    dom.window.document.querySelector('[data-dialog="tofu"] [data-action="accept"]').click();
    const result = await p;
    expect(result).toBe(true);
  });

  it('when old entry is unsigned, shows a visible unverified warning', () => {
    // Fallback when P1-A signed-meta pipeline has not populated signed data.
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    const unsignedOld = { ...fixtureOld(), signed: false };
    app.showTofuPrompt(dom.window.document, unsignedOld, fixtureNew());
    const text = dom.window.document.querySelector('[data-dialog="tofu"]').textContent;
    expect(text).toMatch(/unverified/i);
  });
});

describe('known_hosts entry shape', () => {
  it('resolveKnownHostsDecision returns {action, entry} for first-seen', () => {
    const decision = app.resolveKnownHostsDecision(
      null,
      { fingerprint: 'ed25519:XYZ', device_name: 'foo', hostname: 'foo.local' },
      '2026-04-17T00:00:00.000Z'
    );
    expect(decision.action).toBe('first_seen');
    expect(decision.entry.first_seen).toBe('2026-04-17T00:00:00.000Z');
    expect(decision.entry.fingerprint).toBe('ed25519:XYZ');
  });

  it('resolveKnownHostsDecision returns {action: "match"} when fingerprint unchanged', () => {
    const known = {
      fingerprint: 'ed25519:XYZ',
      device_name: 'foo',
      hostname: 'foo.local',
      first_seen: '2026-01-01T00:00:00.000Z',
      last_seen: '2026-01-05T00:00:00.000Z',
    };
    const decision = app.resolveKnownHostsDecision(
      known,
      { fingerprint: 'ed25519:XYZ', device_name: 'foo', hostname: 'foo.local' },
      '2026-04-17T00:00:00.000Z'
    );
    expect(decision.action).toBe('match');
    expect(decision.entry.last_seen).toBe('2026-04-17T00:00:00.000Z');
  });

  it('resolveKnownHostsDecision returns {action: "changed", oldEntry, newEntry} on mismatch', () => {
    const known = {
      fingerprint: 'ed25519:OLD',
      device_name: 'foo',
      hostname: 'foo.local',
      first_seen: '2026-01-01T00:00:00.000Z',
      signed: true,
    };
    const decision = app.resolveKnownHostsDecision(
      known,
      { fingerprint: 'ed25519:NEW', device_name: 'foo', hostname: 'foo.local' },
      '2026-04-17T00:00:00.000Z'
    );
    expect(decision.action).toBe('changed');
    expect(decision.oldEntry.fingerprint).toBe('ed25519:OLD');
    expect(decision.oldEntry.signed).toBe(true);
    expect(decision.newEntry.fingerprint).toBe('ed25519:NEW');
    expect(decision.newEntry.first_seen).toBe('2026-04-17T00:00:00.000Z');
  });
});

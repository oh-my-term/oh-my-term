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

function hostsFixture() {
  return {
    'dev-aaa': {
      fingerprint: 'ed25519:AAAA1111',
      device_name: 'laptop-robin',
      hostname: 'robin-mbp.local',
      first_seen: '2026-01-12T10:00:00.000Z',
      last_seen: '2026-04-17T08:00:00.000Z',
      signed: true,
    },
    'dev-bbb': {
      fingerprint: 'ed25519:BBBB2222',
      device_name: 'server-prod-01',
      hostname: 'prod01.example.com',
      first_seen: '2026-02-20T00:00:00.000Z',
      last_seen: '2026-04-16T12:30:00.000Z',
      signed: false,
    },
  };
}

describe('renderTrustedDevicesList', () => {
  it('renders one row per entry with device_name, hostname, fingerprint, first-seen, last-seen', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body><table><tbody id="trustedDevicesBody"></tbody></table></body></html>');
    app.renderTrustedDevicesList(dom.window.document, hostsFixture());
    const rows = dom.window.document.querySelectorAll('#trustedDevicesBody tr');
    expect(rows.length).toBe(2);
    const r1 = rows[0].textContent;
    expect(r1).toContain('laptop-robin');
    expect(r1).toContain('robin-mbp.local');
    expect(r1).toContain('ed25519:AAAA1111');
    expect(r1).toContain('2026-01-12');
    expect(r1).toContain('2026-04-17');
  });

  it('renders an empty state when there are no entries', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body><table><tbody id="trustedDevicesBody"></tbody></table></body></html>');
    app.renderTrustedDevicesList(dom.window.document, {});
    const body = dom.window.document.getElementById('trustedDevicesBody').textContent;
    expect(body).toMatch(/No trusted devices/i);
  });
});

describe('revokeTrustedDevice (pure)', () => {
  it('removes the entry for the given device_id', () => {
    const hosts = hostsFixture();
    const after = app.revokeTrustedDevice(hosts, 'dev-aaa');
    expect(after['dev-aaa']).toBeUndefined();
    expect(after['dev-bbb']).toBeDefined();
  });

  it('does not mutate the input object', () => {
    const hosts = hostsFixture();
    const snapshot = JSON.stringify(hosts);
    app.revokeTrustedDevice(hosts, 'dev-aaa');
    expect(JSON.stringify(hosts)).toBe(snapshot);
  });
});

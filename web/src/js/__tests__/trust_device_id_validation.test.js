// Issue #128 — known_hosts device_id is omts-controlled. Two layers pin the
// fix:
//   1. Write gate: e2e.js _knownHostsCheck refuses a malformed device_id
//      (never persists an attacker-shaped known_hosts key), and
//      _knownHostsLoad drops malformed keys from an already-poisoned store.
//   2. Render gate: even if a malformed id somehow reaches rendering,
//      renderTrustedDevicesList (trust.js canonical copy) escapes quotes so
//      it cannot break out of the data-device-id="…" attribute context.
//
// Harness: same class-body concatenation as e2e_known_hosts_pubkey_raw.test.js
// (trust.js + e2e.js merged into one class — rollup does this in the bundle).

import { describe, test, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const e2eSource   = readSource('js/e2e.js');
const trustSource = readSource('js/trust.js');

const Session = new Function(`
    class Session {
${trustSource}
${e2eSource}
    }
    return Session;
`)();

const MALFORMED_IDS = [
    'x" onmouseover="window.__pwned=1',
    "y' onerror='window.__pwned=1",
    "z\\');window.__pwned=1;//",
];

function installLocalStorage(seed) {
    const store = new Map(Object.entries(seed || {}));
    globalThis.localStorage = {
        getItem: (k) => (store.has(k) ? store.get(k) : null),
        setItem: (k, v) => { store.set(k, String(v)); },
        removeItem: (k) => { store.delete(k); },
        clear: () => { store.clear(); },
    };
    return store;
}

function readHosts(store) {
    const raw = store.get('omt_known_hosts');
    return raw ? JSON.parse(raw) : {};
}

const ENTRY = {
    fingerprint: 'ed25519:AAAA',
    device_name: 'dev-a',
    hostname: 'host-a',
    verification: 'bootstrap',
    first_seen: '2026-05-01T00:00:00.000Z',
    last_seen: '2026-05-02T00:00:00.000Z',
    signed: true,
};

describe('known_hosts device_id validation (issue #128)', () => {
    beforeEach(() => {
        globalThis.window = globalThis.window || {};
    });

    test('_isValidKnownHostsDeviceId accepts honest ids, rejects injection payloads', () => {
        const s = new Session();
        expect(s._isValidKnownHostsDeviceId('0123456789abcdef')).toBe(true);
        expect(s._isValidKnownHostsDeviceId('dev-a')).toBe(true);
        expect(s._isValidKnownHostsDeviceId('dev_a-1')).toBe(true);
        expect(s._isValidKnownHostsDeviceId('')).toBe(false);
        expect(s._isValidKnownHostsDeviceId(null)).toBe(false);
        expect(s._isValidKnownHostsDeviceId(undefined)).toBe(false);
        expect(s._isValidKnownHostsDeviceId('a'.repeat(65))).toBe(false);
        for (const id of MALFORMED_IDS) {
            expect(s._isValidKnownHostsDeviceId(id)).toBe(false);
        }
    });

    test('_knownHostsLoad drops malformed keys from a poisoned store', () => {
        const poisoned = {};
        for (const id of MALFORMED_IDS) poisoned[id] = ENTRY;
        poisoned['dev-ok'] = ENTRY;
        const store = installLocalStorage({ omt_known_hosts: JSON.stringify(poisoned) });
        const s = new Session();
        const hosts = s._knownHostsLoad();
        expect(Object.keys(hosts)).toEqual(['dev-ok']);
        expect(store.size).toBe(1);
    });

    test('_knownHostsCheck refuses a malformed device_id without persisting', async () => {
        const store = installLocalStorage({});
        const s = new Session();
        s._showTofuModal = async () => true;
        for (const id of MALFORMED_IDS) {
            const ok = await s._knownHostsCheck(id, 'ed25519:AAAA', 'dev-a', 'host-a');
            expect(ok).toBe(false);
        }
        expect(readHosts(store)).toEqual({});
    });

    test('renderTrustedDevicesList escapes quotes in attribute context (defense in depth)', () => {
        const dom = new JSDOM('<table><tbody id="trustedDevicesBody"></tbody></table>');
        const doc = dom.window.document;
        const s = new Session();
        const hosts = {};
        for (const id of MALFORMED_IDS) hosts[id] = { ...ENTRY, verification: 'skipped' };
        s.renderTrustedDevicesList(doc, hosts);
        const rows = doc.querySelectorAll('tr[data-device-id]');
        expect(rows.length).toBe(MALFORMED_IDS.length);
        for (const row of rows) {
            // No injected event handler may survive on any element.
            expect(row.getAttribute('onmouseover')).toBeNull();
            expect(row.hasAttribute('onerror')).toBe(false);
            // The raw payload round-trips as a single attribute value.
            const attr = row.getAttribute('data-device-id');
            expect(MALFORMED_IDS).toContain(attr);
        }
        const buttons = doc.querySelectorAll('button[data-device-id]');
        expect(buttons.length).toBe(MALFORMED_IDS.length * 2);
        for (const btn of buttons) {
            expect(btn.hasAttribute('onmouseover')).toBe(false);
            expect(MALFORMED_IDS).toContain(btn.getAttribute('data-device-id'));
        }
    });
});

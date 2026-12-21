import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const srcRoot = join(__dirname, '..', '..');

function loadTrustedDevicesPage(knownHosts) {
    const html = readFileSync(join(srcRoot, 'trusted-devices.html'), 'utf-8');
    return new JSDOM(html, {
        url: 'https://example.test/ui/settings/trusted-devices.html',
        runScripts: 'dangerously',
        beforeParse(window) {
            window.matchMedia = () => ({ matches: true });
            window.__omtI18n = {
                createOmtI18n(messages) {
                    return {
                        t(key) {
                            return messages.trusted[key]?.en || key;
                        },
                        tHtml(key) {
                            return messages.trusted[key]?.en || key;
                        },
                        apply() {},
                    };
                },
            };
            window.localStorage.setItem('omt_known_hosts', JSON.stringify(knownHosts));
        },
    });
}

describe('trusted-devices standalone upgrade prompt', () => {
    it('renders skipped device names as text in the upgrade prompt', () => {
        const maliciousName = '<img id="trusted-devices-xss" src=x onerror="window.__xss = true">';
        const dom = loadTrustedDevicesPage({
            'dev-skipped': {
                fingerprint: 'ed25519:AAAA',
                device_name: maliciousName,
                hostname: 'host-a',
                verification: 'skipped',
                first_seen: '2026-05-01T00:00:00.000Z',
                last_seen: '2026-05-02T00:00:00.000Z',
                signed: true,
            },
        });

        dom.window.document.querySelector('[data-action="upgrade"]').click();

        expect(dom.window.document.querySelector('#trusted-devices-xss')).toBeNull();
        expect(dom.window.document.querySelector('.modal-content').textContent).toContain(maliciousName);
    });

    // Issue #128: known_hosts keys are omts-controlled device_ids. Malformed
    // keys (quote payloads meant to break out of data-device-id="…") must be
    // dropped at load — they never reach the renderer, let alone an attribute.
    it('drops malformed device_id keys from a poisoned known_hosts store', () => {
        const dom = loadTrustedDevicesPage({
            'x" onmouseover="window.__pwned = true': {
                fingerprint: 'ed25519:AAAA',
                device_name: 'dev-evil',
                hostname: 'host-a',
                verification: 'bootstrap',
                signed: true,
            },
            'dev-ok': {
                fingerprint: 'ed25519:BBBB',
                device_name: 'dev-ok',
                hostname: 'host-b',
                verification: 'bootstrap',
                signed: true,
            },
        });

        const rows = dom.window.document.querySelectorAll('tr[data-device-id]');
        expect(rows.length).toBe(1);
        expect(rows[0].getAttribute('data-device-id')).toBe('dev-ok');
        expect(dom.window.__pwned).toBeUndefined();
    });
});

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { JSDOM } from 'jsdom';
import { expect, it } from 'vitest';

// Exercise the shell's actual initialization block across loader rewrites.
const src = readFileSync(join(import.meta.dirname, '../../../../crates/omtn-desktop/src/main.rs'), 'utf8');
const start = src.lastIndexOf('(function() {{', src.indexOf('const keepFullscreen ='));
const script = src.slice(start, src.indexOf('}})();', start) + 6)
    .replaceAll('{{', '{').replaceAll('}}', '}');

it.each(['macos', 'windows'])('keeps plain Esc available to the page on %s', platform => {
    const { window } = new JSDOM('', { runScripts: 'outside-only' });
    try {
        window.__OMT_SHELL__ = { desktop_shell: true, platform };
        window.__omtPatchDesktopIdentityCompat = value => value;
        window.eval(script);
        const doc = window.document;
        for (let i = 0; i < 2; i++) {
            doc.open();
            doc.write('<html><body><input></body></html>');
            doc.close();
            window.app = {};
            let seen = 0;
            doc.addEventListener('keydown', () => seen++);
            function press(options = {}) {
                const event = new window.KeyboardEvent('keydown', {
                    key: 'Escape', bubbles: true, cancelable: true, ...options,
                });
                doc.querySelector('input').dispatchEvent(event);
                return event.defaultPrevented;
            }
            window.__omtMacFullscreen = false;
            expect(press()).toBe(false);
            window.__omtMacFullscreen = true;
            expect(press()).toBe(platform === 'macos');
            expect(press({ isComposing: true })).toBe(false);
            expect(press({ key: 'a' })).toBe(false);
            for (const key of ['shiftKey', 'metaKey', 'altKey', 'ctrlKey']) {
                expect(press({ [key]: true })).toBe(false);
            }
            doc.body.insertAdjacentHTML('beforeend', '<dialog open></dialog>');
            expect(press()).toBe(false);
            expect(seen).toBe(9);
        }
    } finally {
        window.close();
    }
});

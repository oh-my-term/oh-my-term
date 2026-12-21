// omtn#2 forensics tool: the IME telemetry recorder (ime_debug.js).
// Behavioural test on the real module — jsdom dispatches real DOM events.

// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { installImeDebug } from '../ime_debug.js';

function terminalDom() {
    document.body.innerHTML = `
        <div id="loginView"><input id="loginUsername" type="text"></div>
        <div class="xterm" id="term1">
            <textarea class="xterm-helper-textarea"></textarea>
        </div>
    `;
}

describe('installImeDebug (omtn#2 telemetry)', () => {
    let api;
    beforeEach(() => {
        delete window.__omtImeDebug;
        terminalDom();
        api = installImeDebug(window);
    });

    it('installs idempotently', () => {
        expect(installImeDebug(window)).toBe(api);
    });

    it('starts disarmed and records nothing', () => {
        const ta = document.querySelector('.xterm-helper-textarea');
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        expect(api.events.length).toBe(0);
        expect(api.isArmed()).toBe(false);
    });

    it('records terminal-path events once each when armed', () => {
        api.enable();
        const ta = document.querySelector('.xterm-helper-textarea');
        ta.dispatchEvent(new InputEvent('beforeinput', {
            bubbles: true, inputType: 'insertCompositionText', data: 'ni',
        }));
        ta.dispatchEvent(new CompositionEvent('compositionupdate', { bubbles: true, data: 'ni' }));
        expect(api.events.length).toBe(2);
        const [bi, cu] = api.events;
        expect(bi.type).toBe('beforeinput');
        expect(bi.inputType).toBe('insertCompositionText');
        expect(bi.data).toBe('ni');
        expect(cu.type).toBe('compositionupdate');
        expect(cu.data).toBe('ni');
        expect(bi.target).toBe('TEXTAREA'); // chain analysis needs the target tag
    });

    it('never records login-form input (privacy boundary)', () => {
        api.enable();
        const u = document.getElementById('loginUsername');
        u.dispatchEvent(new InputEvent('beforeinput', {
            bubbles: true, inputType: 'insertText', data: 'hunter2',
        }));
        expect(api.events.length).toBe(0);
    });

    it('captures keydown fields for the chain analysis', () => {
        api.enable();
        const ta = document.querySelector('.xterm-helper-textarea');
        ta.dispatchEvent(new KeyboardEvent('keydown', {
            bubbles: true, key: 'a', keyCode: 229,
        }));
        expect(api.events.length).toBe(1);
        expect(api.events[0].key).toBe('a');
        expect(api.events[0].keyCode).toBe(229);
    });

    it('caps the ring buffer and supports clear/disable/dump', () => {
        api.enable();
        const ta = document.querySelector('.xterm-helper-textarea');
        for (let i = 0; i < 510; i++) {
            ta.dispatchEvent(new CompositionEvent('compositionupdate', {
                bubbles: true, data: 'x' + i,
            }));
        }
        expect(api.events.length).toBe(500);
        expect(api.events[0].data).toBe('x10'); // spliced from the front
        const dump = JSON.parse(api.dump());
        expect(dump.count).toBe(500);
        expect(dump.armed).toBe(true);
        api.clear();
        expect(api.events.length).toBe(0);
        api.disable();
        ta.dispatchEvent(new CompositionEvent('compositionupdate', {
            bubbles: true, data: 'after-off',
        }));
        expect(api.events.length).toBe(0);
    });
});

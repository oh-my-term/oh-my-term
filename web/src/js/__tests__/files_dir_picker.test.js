// @vitest-environment jsdom
// Directory picker (paste-confirm Browse): the listing path referenced an
// undefined `ws` — a classic (non-module) script throws ReferenceError on
// the read, so the picker's first listing never fired and Browse hung on
// the spinner (2026-09-18 audit A5). This pins the pinned-session
// transport: the listing must go out, and on the PICKED session's ws.

import { describe, it, expect, vi, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');

function loadApp() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this.terminals = { 'sid-1': { ws: null } };
                this.ws = { readyState: 1 }; // a DIFFERENT live socket
                this._fileT = (k) => k;
                this.sent = [];
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('directory picker transport (A5)', () => {
    afterEach(() => {
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('lists over the picked session ws once the fallback timer fires', async () => {
        vi.useFakeTimers();
        const sessionWs = { readyState: 1 };
        const app = loadApp();
        app.terminals['sid-1'].ws = sessionWs;
        // Instance-level spy over the class's real _fileSend: record the
        // (msg, ws) pairs without touching the wire machinery.
        app._fileSend = (msg, cb, ws) => {
            app.sent.push({ msg, ws });
            return 'req';
        };
        const picker = app.pickDirectory('/', 'sid-1');
        // The initial listing rides the 2.5s no-answer fallback — before
        // the A5 fix this threw ReferenceError on the undefined `ws`.
        await vi.advanceTimersByTimeAsync(2600);
        const list = app.sent.find((s) => s.msg.type === 'file_list');
        expect(list).toBeTruthy();
        expect(list.msg.cwd).toBe('/');
        // The listing rides the PICKED session's transport, never the
        // current-session fallback socket.
        expect(list.ws).toBe(sessionWs);
        expect(list.ws).not.toBe(app.ws);
        // Cancel resolves the picker (DOM removal alone does not).
        document.body.querySelector('.omt-dir-picker [data-dp-cancel]').click();
        await expect(picker).resolves.toBe(null);
    });
});

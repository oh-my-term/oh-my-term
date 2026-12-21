import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const body = readSource('body.html');
const terminalSrc = readSource('js/terminal.js');
const appSrc = readSource('js/app.js');

function methodBody(src, name) {
    const start = src.indexOf(name + '(');
    expect(start).toBeGreaterThan(-1);
    let depth = 0;
    let bodyStart = src.indexOf('{', start);
    for (let i = bodyStart; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart + 1, i);
        }
    }
    throw new Error('method not closed: ' + name);
}

describe('inputbox behavior', () => {
    it('renames visible offline input UI to inputbox', () => {
        expect(body).toContain('Inputbox');
        expect(body).not.toContain('Offline input');
        expect(body).not.toContain('when reconnected');
        expect(body).toContain('id="navInputboxItem"');
        expect(body).toContain('data-act="toggle-inputbox"');
        expect(body).toContain('data-act="inputbox-send"');
    });

    it('removes the pending reconnect queue implementation', () => {
        expect(terminalSrc).not.toContain('queueOfflineMessage');
        expect(terminalSrc).not.toContain('_flushPendingMessages');
        expect(terminalSrc).not.toContain('_pendingMessages');
        expect(appSrc).not.toContain('_pendingMessages');
        expect(terminalSrc).not.toContain('will send on reconnect');
    });

    function inputboxPayload() {
        const source = methodBody(terminalSrc, '    _inputboxPayload');
        return new Function('entry', 'text', 'vibe', source);
    }

    it('default send uses the exact textarea text and does not submit it', () => {
        const send = methodBody(terminalSrc, '    sendInputbox');
        const text = 'one\ntwo';
        expect(inputboxPayload()({ term: { modes: { bracketedPasteMode: true } } }, text, false))
            .toEqual({ payload: text, bracketed: false });
        expect(send).toContain('this._sendInput(sessionId, payload);');
        expect(send).toContain("else if (vibe) this.sendSoftKey('Enter');");
    });

    it('vibe mode brackets the text only if supported and then sends Enter', () => {
        const send = methodBody(terminalSrc, '    sendInputbox');
        const text = 'one\ntwo';
        const payload = inputboxPayload();
        expect(payload({ term: { modes: { bracketedPasteMode: true } } }, text, true))
            .toEqual({ payload: '\x1b[200~' + text + '\x1b[201~', bracketed: true });
        expect(payload({ term: { modes: { bracketedPasteMode: false } } }, text, true))
            .toEqual({ payload: text, bracketed: false });
        expect(send.indexOf("if (bracketed) this._sendInput(sessionId, '\\r');"))
            .toBeGreaterThan(send.indexOf('this._sendInput(sessionId, payload);'));
    });

    it('vibe hint copy exists; vibe + compact Send sit right of the textarea', () => {
        expect(body).toContain('inputbox_vibe_hint');
        expect(body).toContain('class="oi-row"');
        expect(body).toContain('class="oi-side"');
        // vibe label sits ABOVE the send button inside the side column
        expect(body.indexOf('oi-vibe')).toBeLessThan(body.indexOf('id="oiSendBtn"'));
    });

    it('Enter stays a newline; Ctrl/Cmd/Alt+Enter sends', () => {
        // The keydown guard fires only for Enter WITH a ctrl-family modifier.
        expect(appSrc).toContain("ev.key !== 'Enter'");
        expect(appSrc).toMatch(/ev\.ctrlKey \|\| ev\.metaKey \|\| ev\.altKey/);
        expect(appSrc).toContain('ev.preventDefault();');
        // and the chord routes into the same send path as the button
        const sendIdx = appSrc.indexOf('this.sendInputbox();');
        const guardIdx = appSrc.indexOf("ev.key !== 'Enter'");
        expect(sendIdx).toBeGreaterThan(guardIdx);
    });

    it('desktop placeholder documents usage and embeds the current shortcut', () => {
        expect(terminalSrc).toContain('_refreshInputboxPlaceholder');
        expect(terminalSrc).toContain("'inputbox_placeholder_desktop'");
        expect(terminalSrc).toContain('{ shortcut: binding }');
        // refreshed when the user rebindinds the toggle shortcut
        const shortcutsSrc = readSource('js/shortcuts.js');
        expect(shortcutsSrc).toContain('this._refreshInputboxPlaceholder?.()');
    });

    it('keeps inputbox available for temporarily offline sessions that connected before', () => {
        const source = methodBody(terminalSrc, '    _inputboxAvailable');
        const available = new Function('sessionId', source);
        const app = { terminals: { offline: { hasConnected: true }, pending: {}, split: { e2eReady: true } } };
        expect(available.call(app, 'offline')).toBe(true);
        expect(available.call(app, 'pending')).toBe(false);
        expect(available.call(app, 'split')).toBe(false);
        app._splitView = {};
        expect(available.call(app, 'split')).toBe(true);
    });
});

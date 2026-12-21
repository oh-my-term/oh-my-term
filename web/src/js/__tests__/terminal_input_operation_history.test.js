// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSource = readSource('js/terminal.js');

function loadApp({ debugMode = true } = {}) {
    const src = `
        class Harness {
            constructor() {
                this.isMobile = false;
                this.modifiers = { ctrl: false, alt: false, shift: false, fn: false, caps: false };
                this._shellInfo = null;
                this._debugMode = ${debugMode ? 'true' : 'false'};
                this._terminalOperationHistory = {
                    records: [],
                    record(x) { this.records.push(x); },
                };
                this.currentSessionId = 'sess-1';
            }
            _syncInputMode() {}
            _sendInput() {}
            clearModifiers() {}
            _showTerminalPathMenu() {}
            _terminalTHtml(key) { return key; }
            escHtml(s) { return String(s); }
            ${terminalSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function makeEntry() {
    return {
        sessionId: 'sess-1',
        ws: { readyState: 1 },
        el: document.createElement('div'),
        disposables: [],
        snapshotReplay: null,
    };
}

describe('debug-mode terminal-message-input recording', () => {
    it('records what the page sends to the PTY while debug mode is on', () => {
        const app = loadApp({ debugMode: true });
        const sendSpy = vi.fn();
        app._sendInput = sendSpy;
        const entry = makeEntry();
        app.terminals = { 'sess-1': entry };

        app._handleTerminalData('sess-1', '语音', entry);

        expect(sendSpy).toHaveBeenCalledWith('sess-1', '语音', entry.ws);
        const inputs = app._terminalOperationHistory.records.filter(
            (r) => r.operation === 'terminal-message-input',
        );
        expect(inputs).toHaveLength(1);
        expect(inputs[0].phase).toBe('send');
        expect(inputs[0].input).toBe('语音');
        expect(inputs[0].sessionId).toBe('sess-1');
    });

    it('does not record when debug mode is off', () => {
        const app = loadApp({ debugMode: false });
        app._sendInput = vi.fn();
        const entry = makeEntry();
        app.terminals = { 'sess-1': entry };

        app._handleTerminalData('sess-1', 'abc', entry);

        expect(app._terminalOperationHistory.records).toHaveLength(0);
    });

    it('does not record gated sends (socket not open)', () => {
        const app = loadApp({ debugMode: true });
        const entry = makeEntry();
        entry.ws = { readyState: 3 };
        app.terminals = { 'sess-1': entry };

        app._handleTerminalData('sess-1', 'abc', entry);

        expect(app._terminalOperationHistory.records).toHaveLength(0);
    });
});

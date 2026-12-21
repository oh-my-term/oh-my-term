// Native shells must not arm the beforeunload leave-warning (2026-10-31
// field report): the shell owns leave/exit semantics (Android back handling
// + exit confirm, desktop window close). The WebView's beforeunload dialog
// on top of those showed a system "Leave this site?" box on every
// back-gesture history pop (Android predictive back), and picking "Leave"
// unloads the page — the shell reloads it, re-arming the dialog, reported
// as repeated prompts. Browsers keep the warning (mis-close protection).

import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');

// Slice the beforeunload wiring (a self-contained statement pair: the
// inNativeShell closure + the addEventListener call) out of the terminal
// fragment so the registered handler can be driven directly.
const START = '// Warn before leaving while connected';
const END = '// Handle resize';
const start = terminalSrc.indexOf(START);
const end = terminalSrc.indexOf(END, start);
if (start < 0 || end < 0) {
    throw new Error('terminal.js beforeunload anchors moved — update this slice');
}
const SEG = terminalSrc.slice(start, end);

const Frag = new Function(`
    return class Frag {
        constructor(shellInfo, connected) {
            this._shellInfo = shellInfo;
            this.connected = connected;
            this._handlers = {};
            const window = { addEventListener: (k, fn) => { this._handlers[k] = fn; } };
            ${SEG}
        }
        fire() {
            let prevented = false;
            const ev = {
                preventDefault: () => { prevented = true; },
                returnValue: 'untouched',
            };
            this._handlers['beforeunload'](ev);
            return { prevented, returnValue: ev.returnValue };
        }
    };
`)();

describe('beforeunload leave-warning arming', () => {
    it('a connected BROWSER page arms the dialog', () => {
        const r = new Frag(null, true).fire();
        expect(r.prevented).toBe(true);
        expect(r.returnValue).toBe('');
    });

    it('a disconnected browser page stays silent', () => {
        expect(new Frag(null, false).fire().prevented).toBe(false);
    });

    it.each([
        ['android', { mobile_shell: true, platform: 'android' }],
        ['ios', { mobile_shell: true, platform: 'ios' }],
        ['desktop', { desktop_shell: true, platform: 'linux' }],
    ])('a connected %s shell never arms the dialog', (_name, shellInfo) => {
        const r = new Frag(shellInfo, true).fire();
        expect(r.prevented).toBe(false);
        expect(r.returnValue).toBe('untouched');
    });

    it('the gate is evaluated at DIALOG time, not registration time', () => {
        // _shellInfo is injected by the shell early in startup, but the
        // handler must stay correct even if it arrives after wiring.
        const frag = new Frag(null, true);
        frag._shellInfo = { mobile_shell: true, platform: 'android' };
        expect(frag.fire().prevented).toBe(false);
    });
});

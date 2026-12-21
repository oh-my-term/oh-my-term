// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this._shellInfo = { desktop_shell: true, platform: 'mac' };
        }
        ${terminalSrc}
    };`)();
}

function makeHarness({ mouseTracking = 'xterm' } = {}) {
    const el = document.createElement('div');
    document.body.appendChild(el);
    const term = {
        cols: 80,
        rows: 24,
        modes: { mouseTrackingMode: mouseTracking },
        buffer: { active: { viewportY: 0, getLine: () => ({ translateToString: () => 'see https://example.com/docs here' }) } },
    };
    window.__omtTerminalBrowser = { isAndroidChromeUserAgent: () => false };
    window.__omtLongPress = { touchToSelectionPoint: () => ({ hitCol: 5, boundaryCol: 5, row: 0 }) };
    const app = new (terminalAppClass())();
    app._terminalT = k => k;
    app._claudeTuiWrapEnabled = () => true;
    app._openTerminalSelectionUrl = vi.fn();
    const entry = { sessionId: 's1', el, term };
    app.terminals.s1 = entry;
    app._initDesktopSelectionMenu(entry);
    const target = document.createElement('span');
    el.appendChild(target);
    const click = (opts) => {
        const event = new MouseEvent('mousedown', {
            bubbles: true, cancelable: true, button: 0, ...opts,
        });
        target.dispatchEvent(event);
        return event;
    };
    return { app, entry, click };
}

describe('desktop cmd/ctrl+click link arbitration (TUI mouse tracking on)', () => {
    it('a URL hit opens externally and CONSUMES the press (nothing reaches xterm/the PTY)', () => {
        window.__omtTerminalRuntime = { terminalHttpUrlAtCell: () => 'https://example.com/docs' };
        const { app, click } = makeHarness();
        const event = click({ metaKey: true });
        expect(app._openTerminalSelectionUrl).toHaveBeenCalledWith('https://example.com/docs');
        expect(event.defaultPrevented).toBe(true);
    });

    it('a miss (no URL at the cell) still lets xterm see the real press (OSC 8 path)', () => {
        window.__omtTerminalRuntime = { terminalHttpUrlAtCell: () => null };
        const { app, click } = makeHarness();
        const event = click({ metaKey: true });
        expect(app._openTerminalSelectionUrl).not.toHaveBeenCalled();
        expect(event.defaultPrevented).toBe(false);
    });

    it('stays out of the way when no mouse tracking is on (plain prompt)', () => {
        window.__omtTerminalRuntime = { terminalHttpUrlAtCell: () => 'https://example.com/docs' };
        const { app, click } = makeHarness({ mouseTracking: 'none' });
        click({ metaKey: true });
        expect(app._openTerminalSelectionUrl).not.toHaveBeenCalled();
    });

    it('plain clicks (no modifier) never take this path', () => {
        window.__omtTerminalRuntime = { terminalHttpUrlAtCell: () => 'https://example.com/docs' };
        const { app, click } = makeHarness();
        click({ metaKey: false });
        expect(app._openTerminalSelectionUrl).not.toHaveBeenCalled();
    });
});

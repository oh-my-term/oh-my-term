// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createNetworkDiagnostics, debugTerminalPaste, summarizeNetworkReport } from '../network_diagnostics.js';
import { installDebugConsole } from '../debug_console.js';

const terminal = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', 'terminal.js'), 'utf8');
const makeHarness = new Function('return new (class {\n' + terminal + '\n})();');

afterEach(() => {
    window.__omtDebug?.restore();
    delete window.__omtNetworkDiagnostics;
    delete window.__omtNetworkTools;
    delete window.__omtDiagSources;
    delete window.app;
    document.body.replaceChildren();
});

describe('network reports', () => {
    it('correlates a network change with separate relay, input, and device proof events', () => {
        let now = 100;
        const diagnostics = createNetworkDiagnostics(() => now);
        const change = diagnostics.startNetworkChange({ source: 'system', private: 'secret.example', nativeId: 42 });
        diagnostics.beginSessionChange('private-session-id', change);
        diagnostics.beginConnection('private-session-id');
        now += 1600;
        diagnostics.record('relay_probe', 'private-session-id', {
            result: 'timeout', budgetMs: 1200, handover: true, host: 'secret.example',
        });
        diagnostics.recordOnce('input_available', 'private-session-id', { transport: 'ws' });
        now += 60;
        diagnostics.recordOnce('first_output', 'private-session-id', { transport: 'ws', output: 'private-pty' });
        now += 7000;
        diagnostics.recordOnce('first_heartbeat', 'private-session-id', { transport: 'ws' });
        diagnostics.record('fallback', 'private-session-id', { reason: 'contains secret.example' });
        const report = diagnostics.report({ sid: 'private-session-id', platform: 'android' });
        expect(report.events.map((event) => event.event)).toEqual([
            'network_change', 'ws_start', 'relay_probe', 'input_available', 'first_output', 'first_heartbeat', 'fallback',
        ]);
        expect(report.events.filter((event) => event.session).every((event) => event.change === change)).toBe(true);
        expect(JSON.stringify(report)).not.toMatch(/private-|secret\.example/);
        expect(report.events.at(-1).reason).toBe('other');
        expect(summarizeNetworkReport(report)).toContain('1.660s');
        expect(summarizeNetworkReport(report)).toContain('8.660s');
    });

    it('retains the selected local capture after recent history expires and ignores other sessions', () => {
        let now = 0;
        const diagnostics = createNetworkDiagnostics(() => now);
        diagnostics.start('A');
        diagnostics.record('ws_start', 'A');
        diagnostics.record('ws_start', 'B');
        diagnostics.mark();
        diagnostics.stop();
        now = 601000;
        expect(diagnostics.report().events).toEqual([]);
        expect(diagnostics.report({ recording: true }).events.map((event) => event.event)).toEqual(['ws_start', 'marker']);
    });
});

describe('export destination', () => {
    it('keeps the destination pinned after preview and uses exactly the frozen filtered log', () => {
        const received = vi.fn(() => 'draft');
        window.app = {
            currentSessionId: 'A',
            _debugExportTarget() { return { id: this.currentSessionId, name: this.currentSessionId, device: 'dev' }; },
            _debugPasteExport: received,
        };
        const console = installDebugConsole(window);
        console.show();
        console.push('warn', 'wanted');
        console.push('warn', 'excluded');
        const filter = document.querySelector('.omt-debug-filter');
        filter.value = 'wanted';
        filter.dispatchEvent(new Event('input'));
        document.querySelector('[data-act="pause"]').click();
        console.push('warn', 'wanted-but-arrived-late');
        document.querySelector('[data-act="export"]').click();
        document.querySelector('[data-export="paste"]').click();
        expect(document.querySelector('[data-paste="target"]').textContent).toContain('A [dev]');
        window.app.currentSessionId = 'B';
        document.querySelector('[data-paste="confirm"]').click();
        expect(received).toHaveBeenCalledExactlyOnceWith('A', expect.stringContaining('wanted'));
        expect(received.mock.calls[0][1]).not.toMatch(/excluded|arrived-late/);
    });

    it('uses one bracketed paste with no Enter and preserves the old session draft on a pane switch', () => {
        const app = makeHarness();
        const entry = {
            sessionId: 'A', hasConnected: true,
            ws: { readyState: WebSocket.OPEN },
            term: { modes: { bracketedPasteMode: true } },
        };
        app.terminals = { A: entry, B: { hasConnected: true } };
        app.currentSessionId = 'A';
        app._e2e = { A: { currentKey: {} } };
        app._sendInput = vi.fn(() => true);
        window.__omtNetworkTools = { debugTerminalPaste };
        expect(app._debugPasteExport('A', 'one\r\ntwo\x1b[201~')).toBe('terminal');
        expect(app._sendInput).toHaveBeenCalledExactlyOnceWith('A', '\x1b[200~one\ntwo[201~\x1b[201~', entry.ws);
        app._inputboxDrafts.A = 'previous';
        app.currentSessionId = 'B';
        expect(app._debugPasteExport('A', 'report')).toBe('draft');
        expect(app._inputboxDrafts.A).toBe('previous\n\nreport');
        expect(app._inputboxDrafts.B).toBeUndefined();
        expect(app._sendInput).toHaveBeenCalledTimes(1);
    });
});

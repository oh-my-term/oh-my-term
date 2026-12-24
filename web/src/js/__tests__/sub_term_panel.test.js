// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderSafeMarkdown } from '../acp_view.js';
import { readSource, fragmentClass } from './helpers/source.js';

const SubTermPanelClass = fragmentClass(readSource('js/sub_term_panel.js'));

function makeMockTerminalCtor() {
    return class MockTerminal {
        constructor(opts) {
            this.opts = opts;
            this.cols = 80;
            this.rows = 24;
            this.modes = { bracketedPasteMode: false };
            this.writes = [];
            this.focused = false;
            this.resetCount = 0;
            this._onData = null;
        }
        loadAddon(addon) { addon._term = this; }
        open(el) { this.el = el; }
        onData(cb) { this._onData = cb; }
        write(data) { this.writes.push(data); }
        focus() { this.focused = true; }
        reset() { this.resetCount++; }
        dispose() { this.disposed = true; }
    };
}

function makeSubTermDom() {
    document.body.innerHTML = `
        <div id="terminalArea" style="position:relative;width:1200px;height:800px">
            <div id="subTermPanel" class="files-panel sub-term-panel" style="display:none">
                <div id="subTermPanelHeader" class="files-panel-header">
                    <button type="button" class="files-panel-btn sub-term-narrow-back" data-act="sub-term-close">Agent</button>
                    <span id="subTermPanelTitle" class="files-panel-title">Terminal</span>
                    <button type="button" class="files-panel-btn" data-act="sub-term-restart"></button>
                    <button type="button" class="files-panel-btn" data-act="sub-term-kill"></button>
                    <button type="button" class="files-panel-btn sub-term-desktop-only" data-act="sub-term-maximize"></button>
                    <button type="button" class="files-panel-btn sub-term-desktop-only" data-act="sub-term-collapse"></button>
                    <button type="button" class="files-panel-btn sub-term-desktop-only" data-act="sub-term-close"></button>
                </div>
                <div id="subTermPanelBody" class="files-panel-body sub-term-panel-body"></div>
                <div class="files-panel-resize-grip"></div>
            </div>
        </div>
    `;
}

describe('ACP companion terminal panel and command linkages', () => {
    beforeEach(() => {
        makeSubTermDom();
        globalThis.Terminal = makeMockTerminalCtor();
        globalThis.FitAddon = { FitAddon: class { fit() {} } };
        globalThis.WebSocket = { OPEN: 1 };
    });

    it('opens floating panel on wide screens, hides without killing shell, and sends text without auto-Enter', () => {
        const sent = [];
        const app = new SubTermPanelClass();
        Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
        app.currentSessionId = 'acp-1';
        app.sessions = [{ id: 'acp-1', name: 'Claude', device_id: 'd1' }];
        app._isAcpSession = (id) => id === 'acp-1';
        app.getDeviceName = () => 'mac';
        app.terminals = {
            'acp-1': {
                ws: { readyState: 1 },
                acpView: {
                    cwd: '/tmp/repo',
                    _omtcCapabilitiesKnown: true,
                    omtcCapabilities: { subTerm: true },
                    sendCommand: (cmd) => { sent.push(cmd); return true; },
                },
            },
        };

        // Open companion terminal -> sends sub_term_open once.
        expect(app.openSubTermPanel({ sessionId: 'acp-1' })).toBe(true);
        const panel = document.getElementById('subTermPanel');
        expect(panel.style.display).toBe('flex');
        expect(panel.classList.contains('narrow-fullscreen')).toBe(false);
        expect(sent[0]).toMatchObject({ op: 'sub_term_open', cwd: '/tmp/repo', restart: false });

        // Receive sub_term_ready -> becomes ready.
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp/repo', reused: false, replay_b64: '' });

        // Hide via closeSubTermPanel -> hides panel WITHOUT sending sub_term_close!
        app.closeSubTermPanel('acp-1');
        expect(panel.style.display).toBe('none');
        expect(sent.some(c => c.op === 'sub_term_close')).toBe(false);

        // Send selected command -> re-opens panel, writes text WITHOUT trailing newline, focuses terminal!
        const beforeCount = sent.length;
        expect(app.sendTextToSubTerm('acp-1', 'git status\n')).toBe(true);
        expect(panel.style.display).toBe('flex');
        expect(sent.length).toBe(beforeCount + 1);
        expect(sent.at(-1).op).toBe('sub_term_input');
        const decoded = new TextDecoder().decode(app._subTermDecodeBase64(sent.at(-1).data_b64));
        expect(decoded).toBe('git status');
        expect(app.terminals['acp-1']._subTerm.term.focused).toBe(true);

        // Explicit Stop Shell sends sub_term_close and closes panel.
        app.stopSubTerm('acp-1');
        expect(sent.at(-1)).toEqual({ op: 'sub_term_close' });
        expect(panel.style.display).toBe('none');
    });

    it('uses narrow-fullscreen mode on narrow screens', () => {
        const app = new SubTermPanelClass();
        Object.defineProperty(window, 'innerWidth', { value: 390, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 844, configurable: true });
        app.currentSessionId = 'acp-1';
        app.sessions = [{ id: 'acp-1', name: 'Claude', device_id: 'd1' }];
        app._isAcpSession = () => true;
        app.terminals = {
            'acp-1': {
                ws: { readyState: 1 },
                acpView: {
                    cwd: '/tmp',
                    _omtcCapabilitiesKnown: true,
                    omtcCapabilities: { subTerm: true },
                    sendCommand: () => true,
                },
            },
        };
        expect(app.openSubTermPanel({ sessionId: 'acp-1' })).toBe(true);
        expect(document.getElementById('subTermPanel').classList.contains('narrow-fullscreen')).toBe(true);
    });

    it('adds Send to Terminal button only on shell code blocks in renderSafeMarkdown', () => {
        const sent = [];
        const frag = renderSafeMarkdown(
            '```bash\necho hello\n```\n\n```json\n{"a":1}\n```\n',
            {
                doc: document,
                sendToTerminal: (code) => sent.push(code),
                t: (_k, fb) => fb || _k,
            },
        );
        const host = document.createElement('div');
        host.appendChild(frag);
        const sendBtns = host.querySelectorAll('.acp-code-send-btn');
        expect(sendBtns.length).toBe(1);
        sendBtns[0].click();
        expect(sent).toEqual(['echo hello']);
    });

    it('anchors the upgrade tooltip near the clicked button instead of a far-away toast', () => {
        const app = new SubTermPanelClass();
        app.showToast = vi.fn();
        app.currentSessionId = 'acp-old';
        app._isAcpSession = () => true;
        app.terminals = {
            'acp-old': {
                ws: { readyState: 1 },
                acpView: {
                    _omtcCapabilitiesKnown: true,
                    omtcCapabilities: { subTerm: false },
                },
            },
        };
        const anchor = document.createElement('button');
        anchor.getBoundingClientRect = () => ({ left: 420, top: 30, bottom: 56, right: 448, width: 28, height: 26 });
        document.body.appendChild(anchor);

        expect(app.openSubTermPanel({ sessionId: 'acp-old', anchor })).toBe(false);
        const tip = document.querySelector('.sub-term-anchor-tip');
        expect(tip).not.toBeNull();
        expect(tip.textContent).toContain('Upgrade omtc');
        expect(parseInt(tip.style.top, 10)).toBeGreaterThanOrEqual(56);
        expect(app.showToast).not.toHaveBeenCalled();
        app._hideSubTermAnchorNotice();
        expect(document.querySelector('.sub-term-anchor-tip')).toBeNull();
    });

    it('retries sub_term_open when initial send drops during reconnect and resyncs on transport ready', async () => {
        const sent = [];
        let allowSend = false;
        const app = new SubTermPanelClass();
        Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
        app.currentSessionId = 'acp-1';
        app._isAcpSession = () => true;
        app.terminals = {
            'acp-1': {
                ws: { readyState: 1 },
                acpView: {
                    cwd: '/tmp',
                    _omtcCapabilitiesKnown: true,
                    omtcCapabilities: { subTerm: true },
                    sendCommand: (cmd) => {
                        sent.push(cmd);
                        return Promise.resolve(allowSend);
                    },
                },
            },
        };

        // First open while E2EE/transport is still reconnecting -> send resolves false, NOT stuck!
        expect(app.openSubTermPanel({ sessionId: 'acp-1' })).toBe(true);
        await Promise.resolve();
        expect(sent.length).toBe(1);
        expect(app.terminals['acp-1']._subTerm.ready).toBe(false);

        // Transport reconnect completes -> automatically re-sends sub_term_open!
        allowSend = true;
        app._onSubTermEvent('acp-1', { type: 'sub_term_transport_ready' });
        expect(sent.length).toBe(2);
        expect(sent[1]).toMatchObject({ op: 'sub_term_open', restart: false });
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp', reused: false, replay_b64: '' });
        expect(app.terminals['acp-1']._subTerm.ready).toBe(true);
        app._removeSubTermInstance('acp-1');
    });
});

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
            this.buffer = { active: { baseY: 0 } };
            this.writes = [];
            this.resizes = [];
            this.refreshCount = 0;
            this.focused = false;
            this.resetCount = 0;
            this._onData = null;
        }
        loadAddon(addon) { addon._term = this; }
        registerLinkProvider(provider) {
            if (!this.linkProviders) this.linkProviders = [];
            this.linkProviders.push(provider);
            return { dispose() {} };
        }
        open(el) { this.el = el; }
        onData(cb) { this._onData = cb; }
        write(data, cb) {
            this.writes.push(data);
            if (typeof cb === 'function') cb();
        }
        resize(cols, rows) {
            this.cols = cols;
            this.rows = rows;
            this.resizes.push([cols, rows]);
        }
        refresh() { this.refreshCount++; }
        scrollToTop() { this.scrolled = 'top'; }
        scrollToBottom() { this.scrolled = 'bottom'; }
        scrollPages(n) { this.scrolled = `pages:${n}`; }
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
                    <button type="button" class="files-panel-btn split-subterm-locate" hidden></button>
                    <button type="button" class="files-panel-btn freeze-btn sub-term-freeze-btn" data-act="sub-term-freeze"></button>
                    <button type="button" class="files-panel-btn sub-term-nav-btn" data-act="sub-term-nav"></button>
                    <button type="button" class="files-panel-btn sub-term-desktop-only" data-act="sub-term-close"></button>
                    <button type="button" class="files-panel-btn sub-term-desktop-only" data-act="sub-term-maximize"></button>
                    <button type="button" class="files-panel-btn sub-term-close-btn" data-act="sub-term-kill"></button>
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
        globalThis.FitAddon = {
            FitAddon: class {
                fit() {}
                proposeDimensions() { return { cols: 80, rows: 24 }; }
            },
        };
        globalThis.WebSocket = { OPEN: 1 };
        // Give termInner non-zero layout so _fitSubTermNow measures synchronously in jsdom.
        Object.defineProperty(HTMLElement.prototype, 'offsetWidth', { configurable: true, get() { return 520; } });
        Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, get() { return 300; } });
    });

    it('opens floating panel on wide screens, minimizes without killing shell, confirms running children on kill, and sends text without auto-Enter', async () => {
        const sent = [];
        const app = new SubTermPanelClass();
        Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
        app.currentSessionId = 'acp-1';
        app.sessions = [{ id: 'acp-1', name: 'Claude', device_id: 'd1' }];
        app._isAcpSession = (id) => id === 'acp-1';
        app.getDeviceName = () => 'mac';
        app.showConfirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
        app._updateSoftKeyboardVisibility = vi.fn();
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

        // Open companion terminal -> sends sub_term_open once with sender_id.
        expect(app.openSubTermPanel({ sessionId: 'acp-1' })).toBe(true);
        const panel = document.getElementById('subTermPanel');
        expect(panel.style.display).toBe('flex');
        expect(panel.classList.contains('narrow-fullscreen')).toBe(false);
        expect(sent[0]).toMatchObject({ op: 'sub_term_open', cwd: '/tmp/repo', restart: false });
        expect(typeof sent[0].sender_id).toBe('string');
        expect(app._activeSubTermInputSessionId()).toBe('acp-1');
        expect(app._updateSoftKeyboardVisibility).toHaveBeenCalled();

        // Receive sub_term_ready -> becomes ready.
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp/repo', cols: 80, rows: 24, reused: false, replay_b64: '' });

        // Minimize via _ (closeSubTermPanel) -> hides panel WITHOUT sending sub_term_close!
        app.closeSubTermPanel('acp-1');
        expect(panel.style.display).toBe('none');
        expect(app._activeSubTermInputSessionId()).toBeNull();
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

        // Clicking X (stopSubTerm) closes the panel optimistically right away
        // (zero network-latency lag) while asynchronously asking omtc to close.
        app.stopSubTerm('acp-1');
        expect(sent.at(-1)).toEqual({ op: 'sub_term_close', force: false });
        expect(panel.style.display).toBe('none');

        // If omtc replies with running children and user cancels -> NOT forced, panel reopens.
        app._onSubTermEvent('acp-1', { type: 'sub_term_close_confirm', children: ['vim', 'python3'] });
        await Promise.resolve();
        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        expect(app.showConfirm.mock.calls[0][1]).toContain('vim, python3');
        expect(panel.style.display).toBe('flex');
        expect(sent.some(c => c.op === 'sub_term_close' && c.force === true)).toBe(false);

        // User confirms -> sends force: true and closes panel.
        app._onSubTermEvent('acp-1', { type: 'sub_term_close_confirm', children: ['vim'] });
        await Promise.resolve();
        expect(sent.at(-1)).toEqual({ op: 'sub_term_close', force: true });
        expect(panel.style.display).toBe('none');
    });

    it('syncs foreign window resizes with mismatch button and reasserts local size on click', () => {
        const sent = [];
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
                    sendCommand: (cmd) => { sent.push(cmd); return true; },
                },
            },
        };
        app.openSubTermPanel({ sessionId: 'acp-1' });
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp', cols: 80, rows: 24, reused: false, replay_b64: '' });
        const inst = app.terminals['acp-1']._subTerm;

        // Another device resizes companion terminal to 48x16 -> local xterm adapts & shows sync button.
        app._onSubTermEvent('acp-1', { type: 'sub_term_resized', cols: 48, rows: 16, sender_id: 'other-phone' });
        expect(inst.term.cols).toBe(48);
        expect(inst.term.rows).toBe(16);
        expect(inst.mismatchBtn.style.display).toBe('inline-flex');

        // Clicking sync button reasserts local size, sends sub_term_resize + snapshot refresh, hides button.
        inst.term.cols = 80;
        inst.term.rows = 24;
        inst.mismatchBtn.click();
        expect(inst.mismatchBtn.style.display).toBe('none');
        expect(sent.some(c => c.op === 'sub_term_resize' && c.cols === 80 && c.rows === 24)).toBe(true);
        expect(sent.at(-1)).toMatchObject({ op: 'sub_term_open', restart: false });
        app._removeSubTermInstance('acp-1');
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
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp', cols: 80, rows: 24, reused: false, replay_b64: '' });
        expect(app.terminals['acp-1']._subTerm.ready).toBe(true);
        app._removeSubTermInstance('acp-1');
    });

    it('subTermPanel header omits restart/collapse buttons and provides nav, minimize, maximize, and kill', () => {
        const body = readSource('body.html');
        const start = body.indexOf('id="subTermPanel"');
        const end = body.indexOf('id="outputWatchdogBanner"', start);
        const section = body.slice(start, end);
        expect(section).not.toContain('data-act="sub-term-restart"');
        expect(section).not.toContain('data-act="sub-term-collapse"');
        expect(section).toContain('data-act="sub-term-freeze"');
        expect(section).toContain('data-act="sub-term-nav"');
        expect(section).toContain('data-act="sub-term-close"');
        expect(section).toContain('data-act="sub-term-maximize"');
        expect(section).toContain('data-act="sub-term-kill"');
        expect(section).not.toContain('>⌖<');
    });

    it('supports freeze/unfreeze buffering, docked inputbox, selection/link/path providers', () => {
        const sent = [];
        const initLongPress = vi.fn();
        const initDesktopSel = vi.fn();
        const initCopyKeys = vi.fn();
        window.__omtTerminalSelectionText = {
            terminalSelectionLinkProvider: vi.fn(() => ({ kind: 'url-links' })),
        };
        window.__omtTerminalPathLinks = {
            terminalPathLinkProvider: vi.fn(() => ({ kind: 'path-links' })),
        };
        const app = new SubTermPanelClass();
        Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
        app.currentSessionId = 'acp-1';
        app._isAcpSession = () => true;
        app._initLongPressSelection = initLongPress;
        app._initDesktopSelectionMenu = initDesktopSel;
        app._initSelectionCopyKeys = initCopyKeys;
        app._syncFreezeButton = vi.fn();
        app.terminals = {
            'acp-1': {
                ws: { readyState: 1 },
                acpView: {
                    cwd: '/tmp',
                    _omtcCapabilitiesKnown: true,
                    omtcCapabilities: { subTerm: true },
                    sendCommand: (cmd) => { sent.push(cmd); return true; },
                },
            },
        };

        app.openSubTermPanel({ sessionId: 'acp-1' });
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp', cols: 80, rows: 24, reused: false, replay_b64: '' });
        const inst = app.terminals['acp-1']._subTerm;

        // URL link provider, file path link provider, and desktop/long-press selection wired.
        expect(inst.term.linkProviders).toEqual([{ kind: 'url-links' }, { kind: 'path-links' }]);
        expect(initLongPress).toHaveBeenCalledTimes(1);
        expect(initDesktopSel).toHaveBeenCalledTimes(1);
        expect(initCopyKeys).toHaveBeenCalledTimes(1);

        // Freeze buffers incoming output & shows frozen badge; unfreeze hides badge & flushes.
        expect(inst.frozenBadge.hidden).toBe(true);
        expect(app.toggleSubTermFreeze('acp-1')).toBe(true);
        expect(inst.frozenBadge.hidden).toBe(false);
        const beforeWrites = inst.term.writes.length;
        app._onSubTermEvent('acp-1', { type: 'sub_term_output', data_b64: app._subTermEncodeBase64('buffered-line') });
        expect(inst.term.writes.length).toBe(beforeWrites);
        expect(app.toggleSubTermFreeze('acp-1')).toBe(false);
        expect(inst.frozenBadge.hidden).toBe(true);
        expect(inst.term.writes.length).toBe(beforeWrites + 1);

        // Docked inputbox sends to sub_term_input and clears textarea.
        expect(app.toggleSubTermInputbox('acp-1')).toBe(true);
        inst._inputboxTa.value = 'ls -la';
        inst.inputbox.dispatchEvent(new Event('submit', { cancelable: true }));
        expect(sent.at(-1).op).toBe('sub_term_input');
        expect(new TextDecoder().decode(app._subTermDecodeBase64(sent.at(-1).data_b64))).toBe('ls -la');
        expect(inst._inputboxTa.value).toBe('');

        // Clearing selection freeze removes the badge and flushes buffered output.
        const TerminalClass = fragmentClass(readSource('js/terminal.js'));
        app._setTerminalSelectionFrozen = TerminalClass.prototype._setTerminalSelectionFrozen;
        app._clearTerminalSelectionFreeze = TerminalClass.prototype._clearTerminalSelectionFreeze;
        app._terminalT = () => 'Frozen, clear selection to resume';
        app._setTerminalSelectionFrozen(inst._selectionEntry, true);
        expect(inst.termInner.querySelector('.term-sel-freeze-badge')).not.toBeNull();
        const beforeSelWrites = inst.term.writes.length;
        app._onSubTermEvent('acp-1', { type: 'sub_term_output', data_b64: app._subTermEncodeBase64('held-during-sel') });
        expect(inst.term.writes.length).toBe(beforeSelWrites);
        app._clearTerminalSelectionFreeze();
        expect(inst.termInner.querySelector('.term-sel-freeze-badge')).toBeNull();
        expect(inst._selectionEntry.selectionFrozen).toBe(false);
        expect(inst.term.writes.length).toBe(beforeSelWrites + 1);

        // _subTermDialogHost resolves to inst.root when mounted inside .sub-term-panel-body.
        expect(app._subTermDialogHost('acp-1')).toBe(inst.root);

        delete window.__omtTerminalSelectionText;
        delete window.__omtTerminalPathLinks;
        app._removeSubTermInstance('acp-1');
    });

    it('supports sendTextToSubTerm with { submit: true } and routes openResetTerminal through Side Terminal with fallback', () => {
        const sent = [];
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
                    sendCommand: (cmd) => { sent.push(cmd); return true; },
                },
            },
        };

        // Submit before ready: queued and flushed on sub_term_ready with separate \r even under bracketed paste mode.
        expect(app.sendTextToSubTerm('acp-1', 'claude', null, { submit: true })).toBe(true);
        const inst = app.terminals['acp-1']._subTerm;
        inst.term.modes = { bracketedPasteMode: true };
        app._onSubTermEvent('acp-1', { type: 'sub_term_ready', cwd: '/tmp', cols: 80, rows: 24, reused: true, replay_b64: '' });
        const inputs = sent
            .filter((c) => c.op === 'sub_term_input')
            .map((c) => new TextDecoder().decode(app._subTermDecodeBase64(c.data_b64)));
        expect(inputs).toEqual(['claude', '\r']);

        // Default sendTextToSubTerm (no submit option) still omits \r so arbitrary selected text is never auto-executed.
        sent.length = 0;
        expect(app.sendTextToSubTerm('acp-1', 'rm -rf /tmp/foo\n')).toBe(true);
        const plainInputs = sent
            .filter((c) => c.op === 'sub_term_input')
            .map((c) => new TextDecoder().decode(app._subTermDecodeBase64(c.data_b64)));
        expect(plainInputs).toEqual(['rm -rf /tmp/foo']);

        app._removeSubTermInstance('acp-1');
    });

    it('routes Cmd/Ctrl+clicked OSC 8 hyperlinks through the shell bridge and path link handler', () => {
        const openedExternal = [];
        const navigatedPaths = [];
        window.__omtShellBridge = {
            openExternalUrl: (_win, _shellInfo, payload) => openedExternal.push(payload.url),
        };
        window.__omtTerminalPathLinks = {
            terminalFileLinkPath: (uri) => uri.startsWith('file://') ? uri.slice('file://'.length) : null,
            navigateTerminalPath: (_app, path, sid) => navigatedPaths.push([sid, path]),
        };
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
                    sendCommand: () => true,
                },
            },
        };

        app.openSubTermPanel({ sessionId: 'acp-1' });
        const { linkHandler } = app.terminals['acp-1']._subTerm.term.opts;
        expect(linkHandler).toBeTruthy();
        expect(linkHandler.allowNonHttpProtocols).toBe(true);

        const authUrl = 'https://qoder.com/device/selectAccounts?sourceType=CLI&nonce=abc';
        // Plain click without Cmd/Ctrl does nothing.
        linkHandler.activate({ metaKey: false, ctrlKey: false }, authUrl);
        expect(openedExternal).toEqual([]);

        // Cmd+click (macOS) and Ctrl+click (Linux/Windows) both open in the external browser via shell bridge.
        linkHandler.activate({ metaKey: true, ctrlKey: false }, authUrl);
        linkHandler.activate({ metaKey: false, ctrlKey: true }, 'http://localhost:3000/callback');
        expect(openedExternal).toEqual([authUrl, 'http://localhost:3000/callback']);

        // Non-HTTP file:// OSC 8 hyperlink routes through pathLinks.
        linkHandler.activate({ metaKey: true, ctrlKey: false }, 'file:///tmp/demo.txt');
        expect(navigatedPaths).toEqual([['acp-1', '/tmp/demo.txt']]);

        delete window.__omtShellBridge;
        delete window.__omtTerminalPathLinks;
        app._removeSubTermInstance('acp-1');
    });
});

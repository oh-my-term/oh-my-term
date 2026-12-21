// Multi-window terminal support (omtn-win/mac only):
//   - shell_bridge.openTerminalWindow → native open_terminal_window command
//   - sidebar canOpenTerminalWindow / openNewTerminalWindow / openSessionInNormalView
//   - header gear menu "New Window" item
//   - session context menu normal and Split View entries
//   - ?session=<id> deep link consumed after the first session fetch

// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { openTerminalWindow as bridgeOpenTerminalWindow } from '../shell_bridge.js';

const bodyHtml = readSource('body.html');
const sidebarSource = readSource('js/sidebar.js');
const sessionsSource = readSource('js/sessions.js');
const appSource = readSource('js/app.js');

function loadSidebarApp(shellInfo) {
    const src = `
        class App {
            constructor() {
                this._shellInfo = ${JSON.stringify(shellInfo)};
                this.contextSessionId = null;
            }
            closeMenu() {}
            ${sidebarSource}
        }
        return new App();
    `;
    const app = new Function(src)();
    app.hideContextMenu = vi.fn();
    app.showToast = vi.fn();
    app.t = (key) => key;
    return app;
}

function extractMethod(src, signature) {
    const escaped = signature.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(escaped + '\\s*\\{');
    const m = re.exec(src);
    if (!m) return null;
    let depth = 0;
    for (let i = m.index + m[0].length - 1; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(m.index, i + 1);
        }
    }
    return null;
}

function compileAppMethod(signature) {
    const method = extractMethod(appSource, signature);
    if (!method) throw new Error(`cannot extract ${signature}`);
    const args = signature.slice(signature.indexOf('(') + 1, signature.lastIndexOf(')'));
    const bodyStart = method.indexOf('{', signature.length - 1);
    const body = method.slice(bodyStart + 1, -1);
    return new Function(args, body);
}

const DESKTOP_SHELL = { contract_version: 5, platform: 'macos', desktop_shell: true };
const MOBILE_SHELL = { contract_version: 5, platform: 'android', mobile_shell: true };

describe('shell_bridge.openTerminalWindow', () => {
    beforeEach(() => {
        delete window.__OMT_SHELL_INVOKE__;
        delete window.__OMT_SHELL__;
    });

    it('desktop shell invokes open_terminal_window with the session id', async () => {
        const invoke = vi.fn(async () => undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;
        window.__OMT_SHELL__ = DESKTOP_SHELL;

        const opened = await bridgeOpenTerminalWindow(window, DESKTOP_SHELL, { sessionId: 'sess-42' });

        expect(opened).toBe(true);
        expect(invoke).toHaveBeenCalledWith('open_terminal_window', { sessionId: 'sess-42' });
    });

    it('passes a null session id when no target session is given', async () => {
        const invoke = vi.fn(async () => undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;
        window.__OMT_SHELL__ = DESKTOP_SHELL;

        await bridgeOpenTerminalWindow(window, DESKTOP_SHELL, {});

        expect(invoke).toHaveBeenCalledWith('open_terminal_window', { sessionId: null });
    });

    it('is a no-op on mobile shell and browser (no window concept / own tabs)', async () => {
        const invoke = vi.fn(async () => undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;

        expect(await bridgeOpenTerminalWindow(window, MOBILE_SHELL, { sessionId: 's' })).toBe(false);
        expect(await bridgeOpenTerminalWindow(window, null, { sessionId: 's' })).toBe(false);
        expect(invoke).not.toHaveBeenCalled();
    });

    it('propagates a rejection so the caller can surface the upgrade hint', async () => {
        window.__OMT_SHELL_INVOKE__ = vi.fn(async () => {
            throw new Error('unknown command');
        });
        window.__OMT_SHELL__ = DESKTOP_SHELL;

        await expect(bridgeOpenTerminalWindow(window, DESKTOP_SHELL, {}))
            .rejects.toThrow('unknown command');
    });
});

describe('sidebar multi-window methods', () => {
    beforeEach(() => {
        delete window.__omtShellBridge;
    });

    it('canOpenTerminalWindow is desktop-shell only', () => {
        const desktopApp = loadSidebarApp(DESKTOP_SHELL);
        const mobileApp = loadSidebarApp(MOBILE_SHELL);
        window.__omtShellBridge = { openTerminalWindow: async () => true };

        expect(desktopApp.canOpenTerminalWindow()).toBe(true);
        expect(mobileApp.canOpenTerminalWindow()).toBe(false);
    });

    it('openNewTerminalWindow forwards the session id through the bridge', async () => {
        const app = loadSidebarApp(DESKTOP_SHELL);
        const openTerminalWindow = vi.fn(async () => true);
        window.__omtShellBridge = { openTerminalWindow };

        await app.openNewTerminalWindow('sess-7');

        expect(openTerminalWindow).toHaveBeenCalledWith(window, app._shellInfo, { sessionId: 'sess-7' });
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('a rejected invoke (older omtn) surfaces the upgrade toast, not silence', async () => {
        const app = loadSidebarApp(DESKTOP_SHELL);
        window.__omtShellBridge = {
            openTerminalWindow: vi.fn(async () => {
                throw new Error('unknown command');
            }),
        };

        await app.openNewTerminalWindow();

        expect(app.showToast).toHaveBeenCalledWith('new_window_upgrade_required');
    });

    it('openSessionInNormalView hides the menu and opens the right-clicked session on desktop', async () => {
        const app = loadSidebarApp(DESKTOP_SHELL);
        const openTerminalWindow = vi.fn(async () => true);
        window.__omtShellBridge = { openTerminalWindow };
        app.contextSessionId = 'sess-9';

        await app.openSessionInNormalView();

        expect(app.hideContextMenu).toHaveBeenCalled();
        expect(openTerminalWindow).toHaveBeenCalledWith(window, app._shellInfo, { sessionId: 'sess-9' });
    });

    it('openSessionInNormalView returns an in-place Split View to the selected session', () => {
        const app = loadSidebarApp(MOBILE_SHELL);
        app._splitView = {};
        app._leaveSplitView = vi.fn();
        app.contextSessionId = 'sess-9';
        app.openSessionInNormalView();
        expect(app._leaveSplitView).toHaveBeenCalledWith({ sessionId: 'sess-9' });
    });
});

describe('multi-window menu entries', () => {
    it('header gear menu has a New Normal View item routed to openNewTerminalWindow', () => {
        expect(bodyHtml).toContain('id="newWindowMenuItem"');
        expect(bodyHtml).toContain('data-act="new-terminal-window"');
        expect(appSource).toContain("'new-terminal-window': menuThen(() => this.openNewTerminalWindow())");
    });

    it('header New Normal View item is only shown by showTerminal on desktop shell hosts', () => {
        expect(appSource).toContain("this.canOpenTerminalWindow() ? '' : 'none'");
    });

    it('session context menu offers the view actions supported by the current host', () => {
        expect(sessionsSource).toContain('if (this.canOpenTerminalWindow?.() || this._splitView) {');
        expect(sessionsSource).toContain('data-act="ctx-open-in-normal-view"');
        expect(sessionsSource).toContain('if (this._canEnterSplitView?.()) {');
        expect(sessionsSource).toContain('data-act="ctx-open-in-split-view"');
    });
});

describe('?session= deep link consumption', () => {
    const resume = compileAppMethod('_resumeWindowSession(target = this._pendingWindowSession)');
    const consume = compileAppMethod('_consumeSessionDeepLink()');

    function makeApp(sessionIds) {
        return {
            _splitLayoutKey: () => 'account-1',
            _resumeWindowSession: resume,
            sessions: sessionIds.map((id) => ({ id })),
            connectTerminal: vi.fn(),
        };
    }

    it('connects to the targeted session and strips the query', () => {
        window.history.replaceState(null, '', '/terminal.html?session=sess-1&cdp=1');
        const app = makeApp(['sess-1']);

        consume.call(app);

        expect(app.connectTerminal).toHaveBeenCalledWith('sess-1');
        expect(window.location.search).toBe('?cdp=1');
    });

    it('waits for a late device catalog and opens the target only once', () => {
        window.history.replaceState(null, '', '/terminal.html?session=late');
        const app = makeApp([]);
        consume.call(app);
        app.sessions.push({ id: 'late' });
        app._resumeWindowSession();
        app._resumeWindowSession();
        expect(app.connectTerminal).toHaveBeenCalledExactlyOnceWith('late');
    });

    it.each(['account', 'selection', 'split'])('abandons a pending link on %s change', mode => {
        window.history.replaceState(null, '', '/terminal.html?session=late');
        const app = makeApp([]);
        consume.call(app);
        if (mode === 'account') app._splitLayoutKey = () => 'other';
        if (mode === 'selection') app.currentSessionId = 'chosen';
        if (mode === 'split') app._splitView = {};
        app.sessions.push({ id: 'late' });
        app._resumeWindowSession();
        expect(app.connectTerminal).not.toHaveBeenCalled();
        expect(app._pendingWindowSession).toBeNull();
    });

    it('strips an unknown id without connecting to another session', () => {
        window.history.replaceState(null, '', '/terminal.html?session=gone');
        const app = makeApp(['sess-1']);

        consume.call(app);

        expect(app.connectTerminal).not.toHaveBeenCalled();
        expect(window.location.search).toBe('');
    });

    it('does nothing without a session parameter', () => {
        window.history.replaceState(null, '', '/terminal.html?cdp=1');
        const app = makeApp(['sess-1']);

        consume.call(app);

        expect(app.connectTerminal).not.toHaveBeenCalled();
        expect(window.location.search).toBe('?cdp=1');
    });
});

// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource, fragmentClass } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const dialogMethods = fragmentClass(readSource('js/dialog.js')).prototype;

describe('ACP rename, sidebar tooltip position, recent CWD dropdown, CWD browser return, and UTF-8 title sanitization', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        localStorage.clear();
    });

    it('renames ACP sessions without PTY checkbox and dispatches op: rename_session to attached acpView', async () => {
        const sent = [];
        let capturedOpts = null;
        const app = Object.assign(Object.create(sessionMethods), {
            contextSessionId: 'dev1~acp-1',
            currentSessionId: 'dev1~acp-1',
            sessions: [{ id: 'dev1~acp-1', name: 'Old', session_kind: 'acp', agent_id: 'claude' }],
            terminals: {
                'dev1~acp-1': {
                    isAcp: true,
                    acpView: { sendCommand: (cmd) => { sent.push(cmd); return true; } },
                },
            },
            hideContextMenu: vi.fn(),
            _sessionT: (k) => k,
            _sessionTHtml: (k) => k,
            showPrompt: async (_t, _p, opts) => { capturedOpts = opts; return 'Renamed Agent'; },
            _submitSessionRename: vi.fn(async () => true),
        });

        await app.renameSession(null);
        expect(capturedOpts.checkbox).toBeUndefined();
        expect(app._submitSessionRename).toHaveBeenCalledWith('dev1~acp-1', 'Renamed Agent');
        expect(sent).toEqual([{ op: 'rename_session', name: 'Renamed Agent' }]);
    });

    it('positions expanded sidebar session tooltip near pointer instead of far right edge', () => {
        document.body.innerHTML = `
            <aside id="sidebar" style="width:260px">
                <div class="session-item" data-session-id="s1">
                    <span class="status-badge"></span>
                    <span class="session-item-tooltip">info</span>
                </div>
            </aside>`;
        const sidebar = document.getElementById('sidebar');
        const item = sidebar.querySelector('.session-item');
        const badge = item.querySelector('.status-badge');
        const tip = item.querySelector('.session-item-tooltip');

        Object.defineProperty(window, 'innerWidth', { value: 1200, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
        sidebar.getBoundingClientRect = () => ({ left: 0, right: 260, top: 0, bottom: 800, width: 260, height: 800 });
        item.getBoundingClientRect = () => ({ left: 8, right: 252, top: 60, bottom: 96, width: 244, height: 36 });
        badge.getBoundingClientRect = () => ({ left: 16, right: 32, top: 70, bottom: 86, width: 16, height: 16 });
        Object.defineProperty(tip, 'offsetWidth', { value: 240, configurable: true });
        tip.getBoundingClientRect = () => ({ width: 240, height: 180 });

        const app = Object.create(sessionMethods);
        app._positionSessionTip(item, tip, { x: 24, y: 78 });
        expect(parseInt(tip.style.left, 10)).toBe(30); // pointer.x + 6, right beside trigger
        expect(parseInt(tip.style.top, 10)).toBe(98);  // rect.bottom + 2

        // Collapsed sidebar keeps placing beside the narrow icon rail
        sidebar.classList.add('collapsed');
        sidebar.getBoundingClientRect = () => ({ left: 0, right: 48, top: 0, bottom: 800, width: 48, height: 800 });
        app._positionSessionTip(item, tip, { x: 24, y: 78 });
        expect(parseInt(tip.style.left, 10)).toBe(52); // edge + 4
    });

    it('keeps recent CWDs hidden until input focus/click and returns from CWD browser without creating session', async () => {
        document.body.innerHTML = `
            <div id="newSessionModal">
                <input id="newDeviceId" value="d1:k1">
                <input id="newSessionKind" value="acp">
                <div id="newSessionParamsBody">
                    <div class="ns-cwd-picker-wrap">
                        <div class="ns-cwd-input-row">
                            <input id="newAcpCwd" value="">
                            <button id="browseBtn" type="button">Browse</button>
                        </div>
                        <div id="newAcpRecentCwds" class="ns-recent-cwds ns-recent-cwds-menu" hidden></div>
                    </div>
                </div>
                <div id="newCwdBrowserPanel" hidden>
                    <button id="newCwdBrowserBackBtn" type="button"></button>
                    <button id="newCwdBrowserUndo" type="button" hidden></button>
                    <button id="newCwdBrowserUpBtn" type="button"></button>
                    <button id="newCwdBrowserHiddenBtn" type="button"></button>
                    <div id="newCwdBrowserPath"></div>
                    <div id="newCwdBrowserStatus"></div>
                    <button id="newCwdBrowserRetry" type="button" hidden></button>
                    <div id="newCwdBrowserList"></div>
                </div>
                <button data-new-session-create type="button">Create</button>
            </div>`;
        localStorage.setItem('omt_recent_cwds', JSON.stringify({ d1: ['/proj/a', '/proj/b'] }));

        const app = Object.assign(Object.create(dialogMethods), {
            t: (k) => k,
            _selectedNewSessionDeviceId: () => 'd1',
            _updateAutoAcpSessionName: vi.fn(),
            _listDeviceDirectory: vi.fn(async () => ({ cwd: '/proj/picked', parent: '/proj', entries: [] })),
            _deviceSupportsAcp: vi.fn(() => { throw new Error('must not create session while confirming directory'); }),
        });

        app._renderNewSessionRecentCwds('d1');
        const menu = document.getElementById('newAcpRecentCwds');
        expect(menu.hidden).toBe(true);
        expect(menu.querySelectorAll('.ns-recent-cwd-chip')).toHaveLength(2);

        app._openRecentCwdDropdown('newAcpCwd', 'newAcpRecentCwds');
        expect(menu.hidden).toBe(false);

        const browseBtn = document.getElementById('browseBtn');
        await app._openNsCwdBrowser(browseBtn);
        expect(menu.hidden).toBe(true);
        const createBtn = document.querySelector('[data-new-session-create]');
        expect(createBtn.textContent).toBe('cwd_browser_select_here');

        // Clicking confirm closes CWD browser, preserves selected directory, and returns without creating session
        await app.createSession(createBtn);
        expect(document.getElementById('newCwdBrowserPanel').hidden).toBe(true);
        expect(document.getElementById('newSessionParamsBody').hidden).toBe(false);
        expect(document.getElementById('newAcpCwd').value).toBe('/proj/picked');
        expect(createBtn.textContent).toBe('create');
        expect(app._deviceSupportsAcp).not.toHaveBeenCalled();
    });

    it('sanitizes broken UTF-8 replacement characters in historical session titles', () => {
        const app = Object.create(dialogMethods);
        expect(app._sanitizeHistoricalSessionTitle('仅阅读当前输入里的源码摘录，包括命\uFFFD\uFFFD...'))
            .toBe('仅阅读当前输入里的源码摘录，包括命...');
        expect(app._sanitizeHistoricalSessionTitle('当前财\uFFFD...'))
            .toBe('当前财...');
        expect(app._sanitizeHistoricalSessionTitle('中文标题\uFFFD\uFFFD'))
            .toBe('中文标题…');
    });
});

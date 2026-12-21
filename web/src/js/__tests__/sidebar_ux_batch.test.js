// @vitest-environment jsdom
// Sidebar UX batch (field feedback 2026-09-23): whole-row hover popups with
// prompt collapse, tooltip copy buttons, group "Move…" submenus
// (Top/Bottom/After), devices online-only eye, sessions text search, and
// the prefs_changed multi-client convergence chain.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { sessionMethods, sessionsSrc } from './helpers/sessions.js';

const devicesSrc = readSource('js/devices.js');
const devices = fragmentClass(devicesSrc).prototype;
const appSrc = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const stylesSrc = readSource('styles.css');
const bodySrc = readSource('body.html');
const i18nSrc = readSource('js/i18n.js');

const esc = (s) => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const T = (key, vars = {}) => {
    // Minimal real-dictionary lookups for the keys this suite asserts on.
    const dict = {
        default_group: 'Default', group_move_top: 'Move to Top', group_move_bottom: 'Move to Bottom',
        group_move_after: 'After “{name}”', devices_online_empty: 'No devices online',
        devices_no_matches: 'No matching devices', sessions_no_matches: 'No sessions match the search',
        session_tip_id: 'Session ID', session_info_name: 'Name', session_info_status: 'Status',
        session_info_p2p: 'P2P', session_info_device: 'Device', session_info_group: 'Group',
        session_tip_cmd: 'Command', session_tip_cwd: 'Working dir', session_tip_pid: 'PID',
        session_tip_created: 'Created', session_status_running: 'Running',
        session_p2p_state_off: 'Via relay', session_p2p_state_live: 'Direct (P2P)',
        copy: 'Copy', copied: 'Copied', copy_failed: 'Copy failed',
    };
    return (dict[key] || key).replace('{name}', vars.name || '');
};

describe('local recent sessions', () => {
    beforeEach(() => localStorage.clear());

    function recentApp(account) {
        const app = Object.create(sessionMethods);
        app._splitLayoutKey = () => account;
        app._sessionSearchableText = row => row.group_name;
        app._sessionT = T;
        app.renderSessionList = vi.fn();
        return app;
    }

    it('remembers the toggle and selection order locally while isolating accounts', () => {
        const app = recentApp('user-A');
        const rows = [
            { id: 'a', group_name: 'work' }, { id: 'b', group_name: 'home' },
            { id: 'c', group_name: 'work' }, { id: 'd', group_name: '' },
        ];
        expect(app._recentSessionSortEnabled()).toBe(false);
        app._noteRecentSessionUse('c');
        app._noteRecentSessionUse('b');
        app._noteRecentSessionUse('c');
        app.toggleRecentSessions();

        const reloaded = recentApp('user-A');
        expect(reloaded._recentSessionSortEnabled()).toBe(true);
        expect(reloaded._recentSessionRows(rows, '').map(row => row.id)).toEqual(['c', 'b', 'a', 'd']);
        expect(reloaded._recentSessionRows(rows, 'work').map(row => row.id)).toEqual(['c', 'a']);
        expect(recentApp('user-B')._recentSessionRows(rows, '')).toEqual(rows);
        reloaded.toggleRecentSessions();
        expect(recentApp('user-A')._recentSessionSortEnabled()).toBe(false);
    });
});

describe('devices: dot-only tooltip trigger + prompt collapse', () => {
    it('enter resolves the status dot only; a mid-row sweep never flashes the popup', () => {
        const setup = devices._setupDeviceTooltipPositioning.toString();
        expect(setup).not.toBeNull();
        // Enter path resolves ONLY the dot (2026-09-25 field report: the
        // whole-row trigger intercepted plain mouse travel and scrolling).
        expect(setup).toContain("e.target.closest && e.target.closest('.device-status-dot')");
        // The leave path never conjures a tip up just to close it — the
        // unconditional pin flashed the popup on rows the pointer merely
        // swept across (2026-09-27 field report, macOS desktop).
        expect(setup).toContain("if (!dot.classList.contains('show-tooltip')) return;");
        // Enter delay guards sweep-flash; leave collapses promptly.
        expect(setup).toMatch(/}, 150\);/);
        expect(setup).toMatch(/}, 120\);/);
        // Leaving inside the delay cancels the pending pin outright.
        expect(setup).toContain('left before the enter delay even fired');
        // Keyboard a11y stays anchored on the focusable dot.
        expect(setup).toContain("e.target.closest && e.target.closest('.device-status-dot')");
    });

    it('reveal is JS-pinned only — no bare :hover CSS rule racing the delay', () => {
        expect(stylesSrc).not.toMatch(/\.device-status-dot:hover \.device-status-tooltip/);
        expect(stylesSrc).toMatch(/\.device-status-dot\.show-tooltip \.device-status-tooltip/);
    });
});

describe('devices: id copy button + online-only eye', () => {
    it('the tooltip id line carries a tip-copy button bound to the device id', () => {
        const html = devices._deviceTooltipHtml
            .call({
                _deviceT: T,
                escHtml: esc,
                sessions: [],
                _p2p: null,
                _tipCopyBtnHtml: (t) => `<button class="tip-copy-btn" data-arg-text="${t}">c</button>`,
            }, { id: 'dev-abc' }, { statusText: 'on', connectionState: 'up', p2pLive: false, p2pOff: false });
        expect(html).toContain('device-tip-id-value">dev-abc<');
        expect(html).toContain('tip-copy');
        expect(html).toContain('data-arg-text="dev-abc"');
        expect(devicesSrc).toContain("'tip-copy': (el) =>");
    });

    it('online-only filters connected devices and swaps the empty state', () => {
        const render = devices.renderDeviceList.toString();
        expect(render).toContain('_showOnlineOnlyDevices');
        expect(render).toContain('d.connected === true');
        expect(render).toContain("'devices_online_empty' : 'devices_no_matches'");
        expect(devicesSrc).toContain('toggleOnlineOnlyDevices() {');
        expect(devicesSrc).toContain('_syncOnlineOnlyButton() {');
        expect(devicesSrc).toContain("'toggle-online-only-devices': () => this.toggleOnlineOnlyDevices()");
        expect(bodySrc).toContain('id="onlineOnlyBtn"');
        expect(stylesSrc).toMatch(/\.attached-only-filter-btn \.online-only-eye-closed \{ display: none; \}/);
        expect(i18nSrc).toContain("show_online_devices_only: { en: 'Show online devices only', zh: '只显示在线设备' }");
        expect(i18nSrc).toContain("devices_online_empty: { en: 'No devices online', zh: '没有在线设备' }");
    });
});

describe('group "Move…" submenu (devices + sessions)', () => {
    it('devices: the submenu offers Top/Bottom/After every other group and rewrites groupOrder', () => {
        const menu = devices.showDeviceGroupMoveMenu.toString();
        expect(menu).not.toBeNull();
        expect(menu).toContain('data-arg-pos="top"');
        expect(menu).toContain('data-arg-pos="bottom"');
        expect(menu).toContain("'after:' + g");
        expect(menu).toContain('filter(g => g !== groupName)');
        const move = devices._moveDeviceGroupToPosition.toString();
        expect(move).toContain('fullOrder.unshift(groupName)');
        expect(move).toContain('fullOrder.push(groupName)');
        expect(move).toContain("pos.startsWith('after:')");
        expect(devicesSrc).toContain("'device-group-move': () => this.showDeviceGroupMoveMenu()");
        expect(devicesSrc).not.toContain('moveDeviceGroupUp');
        expect(bodySrc).toContain('id="deviceGroupMoveMenu"');
        expect(bodySrc).not.toContain('device-group-move-up');
    });

    it('sessions: the same dialect against group_order', () => {
        const menu = sessionMethods.showGroupMoveMenu.toString();
        expect(menu).not.toBeNull();
        expect(menu).toContain('data-arg-pos="top"');
        expect(menu).toContain("'after:' + g");
        const move = sessionMethods._moveGroupToPosition.toString();
        expect(move).toContain('fullOrder.unshift(groupName)');
        expect(move).toContain("pos.startsWith('after:')");
        expect(sessionsSrc).not.toContain('moveGroupUp');
        expect(appSrc).toContain("'group-move': () => this.showGroupMoveMenu()");
        expect(bodySrc).toContain('id="groupMoveMenu"');
        expect(bodySrc).not.toContain('data-act="group-move-up"');
        expect(i18nSrc).toContain("group_move_after: { en: 'After “{name}”', zh: '移到「{name}」之后' }");
    });

    it('the click-away guard of both group menus closes through the unified hide', () => {
        // The guard must call the unified close so the submenu goes with the
        // parent menu — a bare display swap on the parent leaves the submenu
        // open behind it (codex #9).
        const sessionShow = sessionMethods.showGroupContextMenu.toString();
        expect(sessionShow).toContain('this._hideGroupContextMenu()');
        expect(sessionsSrc).toContain("document.getElementById('groupMoveMenu')");
        expect(devicesSrc).toContain("document.getElementById('deviceGroupMoveMenu')");
        // Submenu containers ride the shared menu styling (position:fixed,
        // theme-light) — an unstyled div stays in the document flow and the
        // computed left/top never pop it out (codex #4).
        expect(stylesSrc).toMatch(/#contextMenu,\s*\n\s*#groupContextMenu,[\s\S]*?#groupMoveMenu,[\s\S]*?#deviceGroupMoveMenu\s*\{/);
        expect(stylesSrc).toMatch(/body\.theme-light #groupMoveMenu,[\s\S]*?body\.theme-light #deviceGroupMoveMenu\s*\{/);
    });
});

describe('sessions: row info popup + id copy + text search', () => {
    const SESSION = {
        id: 'sess-123', name: 'build', cmd: 'bash', cwd: '/home/u/repo', pid: 42,
        status: 'running', group_name: 'work', device_name: 'gpu', device_id: 'dev1',
        created_at: '2026-09-01T10:00:00Z', activity_active: true, activity_completed_unread: false,
    };

    function renderRow() {
        const app = Object.assign(Object.create(sessionMethods), {
            currentSessionId: '', terminals: {},
            escHtml: esc, escAttr: esc,
            _sessionT: T, _sessionTHtml: T,
            _sessionDisplayName: (s) => s.name,
            _sessionSignedNameState: () => ({ verified: true, value: null, reason: null }),
            _isSessionAttached: () => false,
            _p2p: null,
            _tipCopyBtnHtml: (t) => `<button class="tip-copy-btn" data-act="tip-copy" data-arg-text="${t}">c</button>`,
        });
        return app._renderSessionItem(SESSION);
    }

    it('the row tooltip carries the full info card fields and an id copy button', () => {
        const html = renderRow();
        expect(html).toContain('session-item-tooltip');
        for (const needle of ['build', 'sess-123', 'bash', '/home/u/repo', '42', 'gpu', 'work', 'Running', 'Via relay']) {
            expect(html).toContain(needle);
        }
        expect(html).toContain('data-act="tip-copy"');
        expect(html).toContain('data-arg-text="sess-123"');
        // The old badge-scoped id tip is gone — the id lives on the row card.
        expect(html).not.toContain('session-p2p-tooltip');
        // Activity/pending local hints stay.
        expect(html).toContain('session-activity-tooltip');
    });

    it('copy goes shell-bridge first and toasts; falls back to navigator.clipboard', async () => {
        const toasts = [];
        const app = { _sessionT: T, showToast: (m) => toasts.push(m) };
        let bridged = null;
        window.__omtShellBridge = { writeClipboardText: (w, info, payload) => { bridged = payload.text; return Promise.resolve(true); } };
        sessionMethods._copyTipTextValue.call(app, 'hello');
        await Promise.resolve();
        expect(bridged).toBe('hello');
        expect(toasts[0]).toContain('Copied');
        delete window.__omtShellBridge;

        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
        sessionMethods._copyTipTextValue.call(app, 'world');
        await Promise.resolve(); await Promise.resolve();
        expect(writeText).toHaveBeenCalledWith('world');
    });

    it('search filters rows by text and matches group names whole-group', () => {
        expect(sessionsSrc).toContain('_sessionSearchableText(s) {');
        const searchable = sessionMethods._sessionSearchableText
            .call({ _sessionDisplayName: (s) => s.name }, { name: 'build', cmd: 'bash', cwd: '/x', id: 'i1', group_name: 'work' });
        expect(searchable).toContain('build');
        expect(searchable).toContain('work');

        const render = sessionMethods.renderSessionList.toString();
        expect(render).toContain("document.getElementById('sessionSearchInput')?.value");
        expect(render).toContain('groupMatches');
        expect(render).toContain('sessions_no_matches');
        // The no-matches early return still syncs the toolbar buttons —
        // their pressed state must not go stale behind the empty state
        // (codex #11).
        expect(render).toMatch(/sessions_no_matches'\)[\s\S]{0,300}_syncAttachedOnlyButton\(\)/);
        expect(bodySrc).toContain('id="sessionSearchInput"');
        expect(appSrc).toContain("'render-session-list': () => this.renderSessionList()");
        expect(i18nSrc).toContain("search_sessions: { en: 'Search sessions', zh: '搜索会话' }");
    });

    it('clears the search when opening a row or pressing the clear button', () => {
        document.body.innerHTML = '<input id="sessionSearchInput" value="build">';
        const input = document.getElementById('sessionSearchInput');
        const app = {
            _clearSessionSearch: sessionMethods._clearSessionSearch,
            renderSessionList: vi.fn(),
            connectTerminal: vi.fn(() => expect(input.value).toBe('')),
        };
        const { click } = sessionMethods._dataActSessions.call(app);
        click['session-item']({ getAttribute: () => 'sid' });
        expect(app.connectTerminal).toHaveBeenCalledWith('sid');
        expect(app.renderSessionList).toHaveBeenCalledTimes(1);
        input.value = 'term';
        click['clear-session-search']();
        expect(input.value).toBe('');
        expect(document.activeElement).toBe(input);
    });

    it('设备提示在列表刷新后仍能找到原设备', () => {
        const deviceSetup = devices._setupDeviceTooltipPositioning.toString();
        expect(deviceSetup).toMatch(/classList\.contains\('show-tooltip'\)\) return;/);
        expect(deviceSetup).toMatch(/data-device-id="\$\{CSS\.escape/);
    });

    it('markup/styles/i18n contracts for the row popup', () => {
        expect(stylesSrc).toMatch(/\.session-item\.show-item-tooltip \.session-item-tooltip/);
        expect(stylesSrc).toMatch(/body\.theme-light \.session-item-tooltip/);
        expect(stylesSrc).toMatch(/\.tip-copy-btn \{/);
        expect(i18nSrc).toContain("session_tip_cmd: { en: 'Command', zh: '命令' }");
    });
});

describe('prefs_changed convergence chain', () => {
    beforeEach(() => { localStorage.clear(); });

    it('terminal.js routes the hint to the throttled re-seed', () => {
        expect(terminalSrc).toContain("header.status === 'prefs_changed'");
        expect(terminalSrc).toContain('this._onServerPrefsChanged?.()');
        expect(sessionsSrc).toContain('_onServerPrefsChanged() {');
        expect(sessionsSrc).toMatch(/now - this\._prefsReseedAt < 5000/);
    });

    it('a GET returning after a local PUT departure drops the stale doc (generation guard)', async () => {
        // codex #1: the PUT compare-and-deletes the marker on success, so a
        // slower GET would otherwise seed the pre-PUT server doc over the
        // freshly written one.
        const sync = sessionMethods._syncPrefsFromServer;
        let resolveGet;
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn(() => new Promise((res) => { resolveGet = res; })),
            renderSessionList: () => {},
            _syncUserPref: () => {},
            _syncDeviceUiPref: () => {},
        };
        const pending = sync.call(app);
        app._prefSyncSeq = (app._prefSyncSeq || 0) + 1; // a PUT departed while the GET was in flight
        resolveGet({ prefs: { group_order: '["stale"]' } });
        await pending;
        expect(localStorage.getItem('terminalGroupOrder')).toBe(null);
    });

    it('a hint throttled away schedules one catch-up re-seed when the window closes', async () => {
        // codex #3: dropping the second hint outright let a local edit PUT
        // the previous doc back over another client's fresh rename.
        vi.useFakeTimers();
        try {
            const hint = sessionMethods._onServerPrefsChanged;
            let forces = 0;
            const app = {
                _prefsReseedAt: Date.now() - 1000, // inside the 5s window
                _syncPrefsFromServer: (o) => { if (o && o.force) forces += 1; },
            };
            hint.call(app);
            expect(forces).toBe(0); // throttled away
            await vi.advanceTimersByTimeAsync(4000); // window closes
            expect(forces).toBe(1); // the catch-up read ran
        } finally {
            vi.useRealTimers();
        }
    });

    it('the device_ui retry ships the marker doc, not this tab’s memoized one', () => {
        // codex #2: two same-origin tabs share localStorage markers; the
        // retry used to overwrite the sibling's marker with this tab's
        // older in-memory document.
        expect(sessionsSrc).toContain('this._syncDeviceUiPref({ keepMarker: true })');
        const sync = devices._syncDeviceUiPref.toString();
        expect(sync).toMatch(/opts\.keepMarker[\s\S]*?localStorage\?\.getItem\(marker\)/);
    });

    it('_syncPrefsFromServer is re-entrant via force and seeds on demand', async () => {
        const sync = sessionMethods._syncPrefsFromServer;
        let calls = 0;
        let renders = 0;
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn(async () => { calls += 1; return { prefs: { group_order: '["beta","alpha"]' } }; }),
            renderSessionList: () => { renders += 1; },
            _syncUserPref: () => {},
            _syncDeviceUiPref: () => {},
            allDevices: [],
            renderDeviceList: () => {},
        };
        await sync.call(app);
        expect(calls).toBe(1);
        await sync.call(app); // once-guard holds without force
        expect(calls).toBe(1);
        await sync.call(app, { force: true });
        expect(calls).toBe(2);
        expect(localStorage.getItem('terminalGroupOrder')).toBe('["beta","alpha"]');
        expect(renders).toBeGreaterThanOrEqual(1);
    });

    it('app.js keeps a periodic (~60s) re-seed backstop for pages without a terminal socket', () => {
        expect(appSrc).toContain('_prefReSeedTicks');
        expect(appSrc).toMatch(/_prefReSeedTicks >= 12/);
    });

    it('_saveSessionOrder keeps rows hidden by a search (appended past the visible slice)', () => {
        // codex #7: dragging while a search filter hides rows used to
        // overwrite the whole order with just the visible ids.
        document.body.innerHTML = '<div id="sessionList">'
            + '<div class="session-item" data-session-id="a"></div>'
            + '<div class="session-item" data-session-id="c"></div>'
            + '</div>';
        const save = sessionMethods._saveSessionOrder;
        const app = {
            _loadSessionOrder: () => ['a', 'b', 'c', 'd'],
            _syncUserPref: vi.fn(),
        };
        save.call(app);
        expect(app._syncUserPref).toHaveBeenCalledWith('session_order', ['a', 'c', 'b', 'd']);
    });

    it('session grouping uses a null-prototype map (a group named "constructor" must not crash the list)', () => {
        expect(sessionsSrc).toMatch(/const groups = Object\.create\(null\)/);
    });
});

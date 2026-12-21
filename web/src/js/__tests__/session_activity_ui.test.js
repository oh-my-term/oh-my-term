// @vitest-environment jsdom
import { beforeEach, afterEach, describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const sessionsSource = readSource('js/sessions.js');
const terminalSource = readSource('js/terminal.js');
const utilsSource = readSource('js/utils.js');
const styles = readSource('styles.css');

function makeApp() {
    const App = new Function(`
        return class ActivityApp {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.sessions = [];
                this.terminals = {};
                this.currentSessionId = null;
                this.renderSessionList = () => {};
                this._emitCdpEvent = () => {};
                this.escHtml = String;
                this._sessionT = (key) => key;
                this._sessionSignedNameState = () => ({ verified: true, reason: null });
                this._sessionDisplayName = (session) => session.name;
            }
            ${sessionsSource}
            ${utilsSource}
        };
    `)();
    return new App();
}

let storage;

beforeEach(() => {
    const values = new Map();
    storage = {
        getItem: vi.fn((key) => values.has(key) ? values.get(key) : null),
        setItem: vi.fn((key, value) => values.set(key, String(value))),
        removeItem: vi.fn((key) => values.delete(key)),
    };
    // jsdom 29 exposes localStorage as a getter-only own property; replace
    // it via defineProperty (vitest 5 upgrade — plain assignment throws).
    Object.defineProperty(globalThis, 'localStorage', {
        value: storage,
        configurable: true,
    });
});

afterEach(() => {
    vi.restoreAllMocks();
    delete globalThis.localStorage;
});

describe('session output activity UI', () => {
    it('applies a pushed transition to the addressed session only', () => {
        const app = makeApp();
        app.sessions = [
            { id: 'session-a', activity_active: false },
            { id: 'session-b', activity_active: false },
        ];
        app.renderSessionList = vi.fn();
        app._emitCdpEvent = vi.fn();

        app._applySessionActivityUpdate('session-b', true);

        expect(app.sessions[0].activity_active).toBe(false);
        expect(app.sessions[1].activity_active).toBe(true);
        expect(app.renderSessionList).toHaveBeenCalledTimes(1);
        expect(app._emitCdpEvent).toHaveBeenCalledWith('session_activity_changed', {
            id: 'session-b',
            active: true,
        });
        expect(storage.setItem).not.toHaveBeenCalled();
    });

    it('marks only a strict true-to-false push as completed in the server-backed model', () => {
        const app = makeApp();
        app.sessions = [
            { id: 'session-a', activity_active: true },
            { id: 'session-b', activity_active: false },
        ];
        app.renderSessionList = vi.fn();
        app._emitCdpEvent = vi.fn();

        app._applySessionActivityUpdate('session-a', false);

        expect(app.sessions[0].activity_active).toBe(false);
        expect(app.sessions[1].activity_active).toBe(false);
        expect(app.sessions[0].activity_completed_unread).toBe(true);
        expect(storage.setItem).not.toHaveBeenCalled();
        expect(app.renderSessionList).toHaveBeenCalledTimes(1);
        expect(app._emitCdpEvent).toHaveBeenCalledWith('session_activity_changed', {
            id: 'session-a',
            active: false,
        });

        app.renderSessionList.mockClear();
        app._applySessionActivityUpdate('session-b', false);
        app._applySessionActivityUpdate('session-a', false);
        expect(app.sessions[1].activity_completed_unread).toBeUndefined();
        expect(app.renderSessionList).not.toHaveBeenCalled();
    });

    it('fetches completed state from omts and removes the legacy local cache once', async () => {
        const app = makeApp();
        app.api = vi.fn().mockResolvedValue([{
            id: 'session-a',
            activity_active: false,
            activity_completed_unread: true,
        }]);
        app.renderSessionList = vi.fn();

        await app.fetchSessions();
        await app.fetchSessions();

        expect(app.sessions[0].activity_completed_unread).toBe(true);
        expect(storage.removeItem).toHaveBeenCalledTimes(1);
        expect(storage.removeItem).toHaveBeenCalledWith('terminalSessionActivityUnread');
    });

    it('optimistically acknowledges completed work through the encoded API path', async () => {
        const app = makeApp();
        app.sessions = [{ id: 'session/a', activity_completed_unread: true }];
        app.renderSessionList = vi.fn();
        app.api = vi.fn().mockResolvedValue({ ok: true });

        await expect(app._acknowledgeSessionActivity('session/a')).resolves.toBe(true);
        expect(app.sessions[0].activity_completed_unread).toBe(false);
        expect(app.renderSessionList).toHaveBeenCalledTimes(1);
        expect(app.api).toHaveBeenCalledWith(
            'POST',
            '/api/v1/terminal/sessions/session%2Fa/activity-read',
        );
    });

    it('refetches authoritative state when acknowledgement fails', async () => {
        const app = makeApp();
        app.sessions = [{ id: 'session-a', activity_completed_unread: true }];
        app.renderSessionList = vi.fn();
        app.api = vi.fn().mockRejectedValue(new Error('offline'));
        app.fetchSessions = vi.fn().mockResolvedValue(undefined);
        vi.spyOn(console, 'warn').mockImplementation(() => {});

        await expect(app._acknowledgeSessionActivity('session-a')).resolves.toBe(false);
        expect(app.fetchSessions).toHaveBeenCalledTimes(1);
    });

    it('applies an acknowledgement push and refetches authoritative state', () => {
        const app = makeApp();
        app.sessions = [{ id: 'session-a', activity_completed_unread: true }];
        app.renderSessionList = vi.fn();
        app.fetchSessions = vi.fn().mockResolvedValue(undefined);

        app._applySessionActivityAcknowledged('session-a');

        expect(app.sessions[0].activity_completed_unread).toBe(false);
        expect(app.renderSessionList).toHaveBeenCalledTimes(1);
        expect(app.fetchSessions).toHaveBeenCalledTimes(1);
    });

    it('renders active output before a completed marker, and hides both when unread is absent', () => {
        const app = makeApp();
        const base = {
            id: 'session-a',
            name: 'build',
            cmd: 'bash',
            cwd: '',
            pid: 1,
            group_name: '',
            status: 'running',
        };

        expect(app._renderSessionItem({ ...base, activity_active: true }))
            .toContain('session-activity-indicator is-active');
        expect(app._renderSessionItem({ ...base, activity_active: false }))
            .not.toContain('session-activity-indicator');
        expect(app._renderSessionItem({ ...base, activity_active: 1 }))
            .not.toContain('session-activity-indicator');
        expect(app._renderSessionItem({ ...base, status: 'exited', activity_active: true }))
            .not.toContain('session-activity-indicator');

        const activeAndUnread = app._renderSessionItem({
            ...base,
            activity_active: true,
            activity_completed_unread: true,
        });
        expect(activeAndUnread).toContain('session-activity-indicator is-active');
        expect(activeAndUnread).not.toContain('session-activity-indicator is-complete');

        const completed = app._renderSessionItem({
            ...base,
            activity_active: false,
            activity_completed_unread: true,
        });
        expect(completed).toContain('session-activity-indicator is-complete');
        expect(completed).toContain('session-activity-complete-icon');
        expect(completed).toContain('session_activity_completed_tooltip');
    });

    it('places the active indicator immediately before the drag handle and exposes a custom tooltip', () => {
        const app = makeApp();
        const html = app._renderSessionItem({
            id: 'session-a',
            name: 'build',
            cmd: 'bash',
            cwd: '',
            pid: 1,
            group_name: '',
            status: 'running',
            activity_active: true,
        });

        expect(html.indexOf('session-activity-indicator')).toBeGreaterThan(-1);
        expect(html.indexOf('session-activity-indicator')).toBeLessThan(html.indexOf('drag-handle'));
        expect(html).toMatch(/<span class="session-activity-indicator is-active"[^>]*>[\s\S]*?<\/span><\/span>\s*<span class="drag-handle"/);
        expect(html).toContain('session-activity-tooltip');
        expect(html).toContain('aria-label="session_activity_active"');
        expect(html).toContain('role="tooltip"');
    });

    it('preserves a quote at the start of a session name in its badge attribute', () => {
        const app = makeApp();
        const element = document.createElement('div');
        element.innerHTML = app._renderSessionItem({ id: 's', name: '"Quoted"', status: 'running' });
        expect(element.querySelector('.status-badge').getAttribute('data-initial')).toBe('"');
    });

    it('places a completed check immediately before the drag handle', () => {
        const app = makeApp();
        const html = app._renderSessionItem({
            id: 'session-a',
            name: 'build',
            cmd: 'bash',
            cwd: '',
            pid: 1,
            group_name: '',
            status: 'running',
            activity_active: false,
            activity_completed_unread: true,
        });

        expect(html).toMatch(/<span class="session-activity-indicator is-complete"[^>]*>[\s\S]*?session-activity-complete-icon[\s\S]*?session-activity-tooltip[\s\S]*?<\/span><\/span>\s*<span class="drag-handle"/);
        expect(html.indexOf('session-activity-indicator is-complete')).toBeLessThan(html.indexOf('drag-handle'));
    });

    it('routes a user-scoped activity frame by header sid', () => {
        expect(terminalSource).toMatch(/header\.status === 'activity_active'/);
        expect(terminalSource).toMatch(/_applySessionActivityUpdate\?\.\(\s*header\.sid/);
        expect(terminalSource).toMatch(/header\.status === 'activity_acknowledged'/);
        expect(terminalSource).toMatch(/_applySessionActivityAcknowledged\?\.\(header\.sid\)/);
    });

    it('acknowledges completion before connectTerminal early-returns for the current session', () => {
        const start = terminalSource.indexOf('connectTerminal(sessionId, options) {');
        const clearIndex = terminalSource.indexOf('_acknowledgeSessionActivity?.(sessionId)', start);
        const existingIndex = terminalSource.indexOf('const existingEntry = this.terminals[sessionId];', start);
        expect(clearIndex).toBeGreaterThan(start);
        expect(clearIndex).toBeLessThan(existingIndex);
    });

    it('does not animate the activity indicator and themes both states', () => {
        expect(styles).toMatch(/\.session-activity-indicator\s*\{/);
        expect(styles).toMatch(/\.session-activity-indicator\.is-active\s*\{/);
        expect(styles).toMatch(/\.session-activity-indicator\.is-complete\s*\{/);
        expect(styles).toMatch(/\.session-activity-complete-icon\s*\{/);
        expect(styles).toMatch(/\.session-activity-tooltip\s*\{/);
        // Fixed positioning (JS-owned placement) keeps the tip out of the
        // sidebar's overflow clip — the old absolute/right:0 anchor spilled
        // past the sidebar edge on every realistic width.
        expect(styles).toMatch(/\.session-activity-tooltip\s*\{[\s\S]*?position:\s*fixed;[\s\S]*?z-index:\s*70;/);
        expect(styles).toMatch(/\.session-activity-indicator:hover \.session-activity-tooltip/);
        expect(styles).toMatch(/\.session-activity-indicator:focus-visible \.session-activity-tooltip/);
        const activityRules = styles.match(/\.session-activity-indicator[^}]*\{[^}]*\}/g) || [];
        expect(activityRules.join('\n')).not.toMatch(/animation\s*:/);
        expect(styles).toMatch(/body\.theme-light \.session-activity-indicator/);
        expect(styles).toMatch(/body\.theme-light \.session-activity-indicator\.is-complete/);
        expect(styles).toMatch(/body\.theme-light \.session-activity-tooltip/);
    });
});

describe('session pending flag UI', () => {
    const baseSession = {
        id: 'session-a',
        name: 'build',
        cmd: 'bash',
        cwd: '',
        pid: 1,
        group_name: '',
        status: 'running',
    };

    function makePendingApp() {
        const app = makeApp();
        app.showMessage = () => {};
        app.contextSessionId = null;
        app.sessions = [];
        return app;
    }

    it('renders the pending flag as an independent badge next to the activity marker', () => {
        const app = makePendingApp();

        // Only the flag.
        const flag = app._renderSessionItem({ ...baseSession, pending: true });
        expect(flag).toContain('session-pending-indicator');
        expect(flag).toContain('session-pending-icon');
        expect(flag).not.toContain('session-activity-indicator');

        // Activity markers stay; the flag renders to their LEFT (user-set
        // to-do outranks machine-set activity in reading order).
        const both = app._renderSessionItem({
            ...baseSession,
            pending: true,
            activity_active: false,
            activity_completed_unread: true,
        });
        expect(both.indexOf('session-activity-indicator is-complete')).toBeGreaterThan(-1);
        expect(both.indexOf('session-pending-indicator')).toBeGreaterThan(-1);
        expect(both.indexOf('session-pending-indicator'))
            .toBeLessThan(both.indexOf('session-activity-indicator is-complete'));
        expect(both.indexOf('session-pending-indicator')).toBeLessThan(both.indexOf('drag-handle'));
        expect(both).toContain('aria-label="session_pending"');

        // Strict-true gating: missing or falsy pending renders nothing.
        expect(app._renderSessionItem({ ...baseSession })).not.toContain('session-pending-indicator');
        expect(app._renderSessionItem({ ...baseSession, pending: false }))
            .not.toContain('session-pending-indicator');
        expect(app._renderSessionItem({ ...baseSession, pending: 1 }))
            .not.toContain('session-pending-indicator');
    });

    it('toggles the flag through PATCH and reflects the new value locally', async () => {
        const app = makePendingApp();
        app.sessions = [{ ...baseSession, pending: false }];
        app.renderSessionList = vi.fn();
        app.api = vi.fn().mockResolvedValue({});

        await app._toggleSessionPending('session-a');
        expect(app.api).toHaveBeenCalledWith(
            'PATCH',
            '/api/v1/terminal/sessions/session-a',
            { pending: true },
        );
        expect(app.sessions[0].pending).toBe(true);
        expect(app.renderSessionList).toHaveBeenCalled();

        await app._toggleSessionPending('session-a');
        expect(app.api).toHaveBeenLastCalledWith(
            'PATCH',
            '/api/v1/terminal/sessions/session-a',
            { pending: false },
        );
        expect(app.sessions[0].pending).toBe(false);
    });

    it('does not show a toast when toggling pending state', async () => {
        const app = makePendingApp();
        app.sessions = [{ ...baseSession, pending: false }];
        app.renderSessionList = vi.fn();
        app.showToast = vi.fn();
        app.api = vi.fn().mockResolvedValue({});

        await app._toggleSessionPending('session-a');
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('refetches authoritative state when the toggle fails', async () => {
        const app = makePendingApp();
        app.sessions = [{ ...baseSession, pending: false }];
        app.renderSessionList = vi.fn();
        app.api = vi.fn().mockRejectedValue(new Error('offline'));
        app.fetchSessions = vi.fn().mockResolvedValue(undefined);
        app.showMessage = vi.fn();
        vi.spyOn(console, 'error').mockImplementation(() => {});

        await app._toggleSessionPending('session-a');
        expect(app.sessions[0].pending).toBe(false);
        expect(app.fetchSessions).toHaveBeenCalledTimes(1);
    });

    it('routes the pending_changed invalidation push to a refetch', () => {
        expect(terminalSource).toMatch(/header\.status === 'pending_changed'/);
        expect(terminalSource).toMatch(/_applySessionPendingChanged\?\.\(header\.sid\)/);

        const app = makePendingApp();
        app.fetchSessions = vi.fn().mockResolvedValue(undefined);
        app._applySessionPendingChanged('session-a');
        expect(app.fetchSessions).toHaveBeenCalledTimes(1);
    });

    it('offers the pending toggle in the context menu with a state-aware label', () => {
        const app = makePendingApp();
        // The i18n module resolves labels; don't let another test file's
        // dictionary decide which language this assertion expects.
        const originalI18n = globalThis.__omtI18n;
        globalThis.__omtI18n = undefined;
        app._sessionTHtml = app._sessionT;
        const cleanup = () => { globalThis.__omtI18n = originalI18n; document.body.innerHTML = ''; };
        const menuDom = '<div id="contextMenu" style="display:none"></div>'
            + '<div id="moveGroupMenu" style="display:none"></div>'
            + '<div id="groupContextMenu" style="display:none"></div>';
        try {
            app.sessions = [{ ...baseSession, pending: false }];
            app.terminals = {};
            document.body.innerHTML = menuDom;

            app.showContextMenu('session-a', 10, 10);
            const menu = document.getElementById('contextMenu');
            expect(menu.innerHTML).toContain('data-act="ctx-toggle-pending"');
            expect(menu.innerHTML).toContain('session_context_mark_pending');
            app.hideContextMenu();
            document.body.innerHTML = '';

            app.sessions = [{ ...baseSession, pending: true }];
            document.body.innerHTML = menuDom;
            app.showContextMenu('session-a', 10, 10);
            expect(document.getElementById('contextMenu').innerHTML)
                .toContain('session_context_unmark_pending');
        } finally {
            cleanup();
        }
    });

    it('closes the context menu with a quick fade when the pending toggle runs', () => {
        vi.useFakeTimers();
        try {
            const app = makePendingApp();
            app.contextSessionId = null;
            app.terminals = {};
            app.sessions = [{ ...baseSession, pending: false }];
            app.api = vi.fn().mockResolvedValue({});
            app.renderSessionList = vi.fn();
            document.body.innerHTML = '<div id="contextMenu" style="display:none"></div>'
                + '<div id="moveGroupMenu" style="display:none"></div>'
                + '<div id="groupContextMenu" style="display:none"></div>';
            const menu = document.getElementById('contextMenu');

            app.showContextMenu('session-a', 10, 10);
            expect(menu.style.display).toBe('block');

            void app._toggleSessionPending('session-a');
            // Fade-out starts immediately; the menu leaves the layout after it.
            expect(menu.classList.contains('ctx-menu-closing')).toBe(true);
            expect(menu.style.display).toBe('block');
            vi.advanceTimersByTime(200);
            expect(menu.classList.contains('ctx-menu-closing')).toBe(false);
            expect(menu.style.display).toBe('none');
        } finally {
            vi.useRealTimers();
            document.body.innerHTML = '';
        }
    });

    it('cancels a pending fade-out when the menu is reopened mid-fade', () => {
        vi.useFakeTimers();
        try {
            const app = makePendingApp();
            app.contextSessionId = null;
            app.terminals = {};
            app.sessions = [{ ...baseSession, pending: false }];
            document.body.innerHTML = '<div id="contextMenu" style="display:none"></div>'
                + '<div id="moveGroupMenu" style="display:none"></div>'
                + '<div id="groupContextMenu" style="display:none"></div>';
            const menu = document.getElementById('contextMenu');

            app.showContextMenu('session-a', 10, 10);
            app.hideContextMenu();
            expect(menu.classList.contains('ctx-menu-closing')).toBe(true);

            app.showContextMenu('session-a', 10, 10);
            expect(menu.classList.contains('ctx-menu-closing')).toBe(false);
            vi.advanceTimersByTime(200);
            expect(menu.style.display).toBe('block');
        } finally {
            vi.useRealTimers();
            document.body.innerHTML = '';
        }
    });
});

it.each([
    ['idle', 'running'], ['sleeping', 'sleeping'], ['thinking', 'busy'],
    ['error', 'error'], ['awaiting_permission', 'starting'],
])('uses just the left status icon for cached %s sessions', (agent_state, style) => {
    const app = makeApp();
    app._cachedSessionReason = () => 'cached read only';
    app._sessionT = (key, args) => args?.state || key;
    const row = document.createElement('div');
    row.innerHTML = app._renderSessionItem({
        id: 'sample', name: 'Sample', session_kind: 'acp', agent_state, status: 'running', _cachedAt: 1,
    });
    expect(row.querySelector('.catalog-chip')).toBeNull();
    const icon = row.querySelector('.status-badge.status-cached.status-' + style);
    expect(icon.getAttribute('aria-label')).toContain('acp_state_' + agent_state);
    expect(icon.getAttribute('aria-label')).toContain('cached read only');
});

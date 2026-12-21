import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { terminal, termSrc } from './helpers/terminal.js';

const bodySrc = readSource('body.html');
const stylesSrc = readSource('styles.css');
const i18nSrc = readSource('js/i18n.js');

function makeNode(id) {
    return {
        id,
        style: {},
        dataset: {},
        classList: {
            _set: new Set(),
            add(cls) { this._set.add(cls); },
            remove(cls) { this._set.delete(cls); },
            toggle(cls, on) { on ? this._set.add(cls) : this._set.delete(cls); },
            contains(cls) { return this._set.has(cls); },
        },
        title: '',
        querySelector: () => null,
    };
}

function makeDom() {
    const nodes = {
        connDot: makeNode('connDot'),
        disconnectedOverlay: makeNode('disconnectedOverlay'),
        reconnectCapsule: makeNode('reconnectCapsule'),
        terminalArea: makeNode('terminalArea'),
        overlayRetryCountdown: makeNode('overlayRetryCountdown'),
        viewTabFiles: makeNode('viewTabFiles'),
    };
    nodes.disconnectedOverlay.style.display = 'none';
    return {
        nodes,
        document: { getElementById: (id) => nodes[id] || null },
    };
}

function installDom() {
    const { nodes, document } = makeDom();
    globalThis.document = document;
    return nodes;
}

function makeApp({ entry, currentSessionId = 'sid' } = {}) {
    const nodes = installDom();
    const app = {
        terminals: { sid: entry || {} },
        currentSessionId,
        connected: null,
        _reconnectOverlayCollapsed: null,
        _reconnectOverlayCollapsibleModes: new Set([
            'loading', 'loading-timeout', 'reconnect-prompt', 'disconnected',
        ]),
        _terminalT: vi.fn((key) => `t:${key}`),
        _connDotTitleText: vi.fn(function () {
            return `t:${this.connected ? 'connected' : 'disconnected'}`;
        }),
        _resetSessionLoading: vi.fn(),
        _setOverlayCopy: vi.fn(),
        _overlayCopyState: vi.fn(() => ({})),
        _overlayCopyWithDetail: vi.fn((prefix, copy) => copy),
        _updateInputboxVisibility: vi.fn(),
        _saveInputboxState: vi.fn(),
        _restoreInputboxState: vi.fn(),
        _updateHeaderReconnectBtn: vi.fn(),
        _cancelPendingOfflineOverlay: vi.fn(),
        _scheduleOfflineOverlay: vi.fn(),
        _shouldShowSessionLoading: vi.fn(() => false),
        fetchSessions: vi.fn(() => Promise.resolve()),
        _syncSessionLoadingVisibility: vi.fn(() => false),
        _armConnDotReconnecting: terminal._armConnDotReconnecting,
        _clearConnDotReconnecting: terminal._clearConnDotReconnecting,
        _hideReconnectCapsule: terminal._hideReconnectCapsule,
        _reconnectCapsuleStale: terminal._reconnectCapsuleStale,
        collapseReconnectOverlay: terminal.collapseReconnectOverlay,
        expandReconnectOverlay: terminal.expandReconnectOverlay,
        _showOverlayState: terminal._showOverlayState,
        _hideOverlay: terminal._hideOverlay,
        _stopReconnectCountdownTicker: terminal._stopReconnectCountdownTicker,
        _hideReconnectCountdown: terminal._hideReconnectCountdown,
        _renderReconnectCountdown: terminal._renderReconnectCountdown,
        _startReconnectCountdownTicker: terminal._startReconnectCountdownTicker,
        setConnected: terminal.setConnected,
    };
    return { app, nodes };
}

function uninstallDom() {
    delete globalThis.document;
}

describe('connDot reconnecting hint', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => { vi.useRealTimers(); uninstallDom(); });

    it('arms after 400ms and clears on recovery', () => {
        const { app, nodes } = makeApp();
        app._armConnDotReconnecting();
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(false);
        vi.advanceTimersByTime(400);
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(true);
        expect(nodes.connDot.title).toBe('t:reconnecting');

        app._clearConnDotReconnecting();
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(false);
    });

    it('recovery before the delay fires leaves the dot untouched', () => {
        const { app, nodes } = makeApp();
        app._armConnDotReconnecting();
        vi.advanceTimersByTime(200);
        app._clearConnDotReconnecting();
        vi.advanceTimersByTime(400);
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(false);
    });

    it('setConnected(false) arms, setConnected(true) clears and restores title', () => {
        const { app, nodes } = makeApp();
        app.setConnected(false);
        vi.advanceTimersByTime(400);
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(true);

        app.setConnected(true);
        expect(nodes.connDot.classList.contains('reconnecting')).toBe(false);
        expect(nodes.connDot.title).toBe('t:connected');
    });
});

describe('reconnect popup collapse capsule', () => {
    afterEach(() => uninstallDom());

    it('collapse hides the popup and shows the capsule; expand restores the mode', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');

        app.collapseReconnectOverlay();
        expect(nodes.disconnectedOverlay.style.display).toBe('none');
        expect(nodes.reconnectCapsule.style.display).toBe('flex');

        app.expandReconnectOverlay();
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');
        expect(nodes.disconnectedOverlay.dataset.mode).toBe('disconnected');
    });

    it('refuses to collapse terminal-state overlays', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_session_ended', { mode: 'ended' });
        app.collapseReconnectOverlay();
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');
        // _showOverlayState proactively hides the capsule; collapse of a
        // terminal state must not bring it up either.
        expect(nodes.reconnectCapsule.style.display).toBe('none');
    });

    it('newer reconnect-family states stay collapsed; terminal states pop the capsule', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        app.collapseReconnectOverlay();

        app._showOverlayState('overlay_connect_timeout', { mode: 'loading-timeout' });
        expect(nodes.disconnectedOverlay.style.display).toBe('none');
        expect(nodes.reconnectCapsule.style.display).toBe('flex');
        // expand restores the NEWEST collapsed mode
        app.expandReconnectOverlay();
        expect(nodes.disconnectedOverlay.dataset.mode).toBe('loading-timeout');

        // A terminal state must never stay hidden behind the capsule.
        app.collapseReconnectOverlay();
        app._showOverlayState('overlay_session_ended', { mode: 'ended' });
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');
        expect(nodes.disconnectedOverlay.dataset.mode).toBe('ended');
        expect(nodes.reconnectCapsule.style.display).toBe('none');
    });

    it('E2E failure overlay (DOM-direct) drops the capsule, collapse state, and pulse', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        app.collapseReconnectOverlay();
        expect(nodes.reconnectCapsule.style.display).toBe('flex');

        const fn = terminal._showE2eFailureOverlay;
        app._showE2eFailureOverlay = (...a) => fn.call(app, ...a);
        app._showE2eFailureOverlay('sid');

        expect(nodes.reconnectCapsule.style.display).toBe('none');
        expect(app._reconnectOverlayCollapsed).toBeNull();
        // The stale expand must not resurrect a reconnect popup over it.
        app.expandReconnectOverlay();
        expect(nodes.disconnectedOverlay.dataset.mode).toBe('e2e-failed');
    });

    it('collapse flags terminalArea so the size-sync chip yields the corner', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        app.collapseReconnectOverlay();
        expect(nodes.terminalArea.classList.contains('reconnect-capsule-visible')).toBe(true);

        app.expandReconnectOverlay();
        expect(nodes.terminalArea.classList.contains('reconnect-capsule-visible')).toBe(false);

        app.collapseReconnectOverlay();
        app.setConnected(true);
        expect(nodes.terminalArea.classList.contains('reconnect-capsule-visible')).toBe(false);
    });

    it('recovery (_hideOverlay / setConnected(true)) hides the capsule and clears collapse', () => {
        const { app, nodes } = makeApp();
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        app.collapseReconnectOverlay();

        app._hideOverlay();
        expect(nodes.reconnectCapsule.style.display).toBe('none');

        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        app.collapseReconnectOverlay();
        app.setConnected(true);
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        // A later collapsible overlay shows normally (not suppressed).
        app._showOverlayState('overlay_device_transport_lost', { mode: 'disconnected' });
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');
    });
});

describe('reconnect backoff countdown', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => { vi.useRealTimers(); uninstallDom(); });

    it('renders while a retry deadline is pending and stops once it clears', () => {
        const { app, nodes } = makeApp();
        nodes.disconnectedOverlay.style.display = 'flex';
        const entry = {};
        app.terminals.sid = entry;
        entry.reconnectRetryAt = Date.now() + 8000;

        app._startReconnectCountdownTicker('sid', entry);
        expect(nodes.overlayRetryCountdown.style.display).toBe('block');
        expect(nodes.overlayRetryCountdown.textContent).toBe('t:retry_countdown');

        // Deadline passes or retry fires → next tick tears the ticker down
        // and hides the line.
        entry.reconnectRetryAt = null;
        vi.advanceTimersByTime(500);
        expect(nodes.overlayRetryCountdown.style.display).toBe('none');
    });

    it('renders only for the current session', () => {
        const { app, nodes } = makeApp();
        nodes.disconnectedOverlay.style.display = 'flex';
        const entry = { reconnectRetryAt: Date.now() + 5000 };
        app.terminals.other = entry;
        app._startReconnectCountdownTicker('other', entry);
        expect(nodes.overlayRetryCountdown.style.display).toBe('none');
    });

    it('keeps countdowns independent for two displayed split panes', () => {
        const { app, nodes } = makeApp();
        const panes = new Map();
        const lines = new Map();
        app._terminalT = (_key, { s }) => String(s);
        app._splitPane = sid => panes.get(sid);
        for (const [sid, seconds] of [['sid', 4], ['other', 8]]) {
            const line = makeNode('countdown');
            const overlay = makeNode('overlay');
            overlay.style.display = 'flex';
            overlay.querySelector = selector => selector === '.overlay-countdown' ? line : null;
            panes.set(sid, { reconnectOverlay: overlay });
            lines.set(sid, line);
            const entry = app.terminals[sid] = { reconnectRetryAt: Date.now() + seconds * 1000 };
            app._startReconnectCountdownTicker(sid, entry);
        }
        expect(lines.get('sid').textContent).toBe('4');
        expect(lines.get('other').textContent).toBe('8');
        expect(nodes.overlayRetryCountdown.textContent).toBeUndefined();
        app.terminals.sid.reconnectRetryAt = null;
        vi.advanceTimersByTime(1000);
        expect(lines.get('sid').style.display).toBe('none');
        expect(lines.get('other').textContent).toBe('7');
        expect(lines.get('other').style.display).toBe('block');
    });
});

describe('reconnect hints source contracts', () => {
    it('wires the capsule and collapse button into the DOM and styles', () => {
        expect(bodySrc).toContain('id="reconnectCapsule"');
        expect(bodySrc).toContain('id="overlayCollapseBtn"');
        expect(bodySrc).toContain('data-act="expand-reconnect-overlay"');
        expect(bodySrc).toContain('data-act="collapse-reconnect-overlay"');
        expect(stylesSrc).toMatch(/\.conn-dot\.reconnecting\s*\{/);
        expect(stylesSrc).toMatch(/\.reconnect-capsule\s*\{/);
        // Collapse button lives in the panel corner (outside .overlay-actions,
        // whose loading-mode display:none used to swallow it). Reconnect-family
        // modes only; never on ended/e2e.
        expect(bodySrc).toMatch(/<button id="overlayCollapseBtn"[^>]*class="overlay-collapse-btn"/);
        for (const mode of ['loading', 'loading-timeout', 'reconnect-prompt', 'disconnected']) {
            expect(stylesSrc).toContain(`.connection-overlay[data-mode="${mode}"] .overlay-collapse-btn`);
        }
        expect(stylesSrc).not.toContain('[data-mode="ended"] .overlay-collapse-btn');
        expect(stylesSrc).not.toContain('[data-mode="e2e-failed"] .overlay-collapse-btn');
        // Solid capsule pinned to the corner; the size-sync chip yields.
        expect(stylesSrc).toMatch(/#terminalArea\.reconnect-capsule-visible \.term-size-sync-btn/);
        expect(bodySrc).toContain('top:8px;right:8px;');
    });

    it('never leaves a pulse on non-reconnecting terminal states (source contract)', () => {
        // Dead-session focus: the clear must follow the false-arm.
        expect(termSrc).toMatch(/if \(this\._showDeadSessionOverlay\(sessionId, entry, session\)\) \{[\s\S]*?this\.setConnected\(false\);[\s\S]*?this\._clearConnDotReconnecting\?\.\(\);[\s\S]*?return;/);
        // E2E rejection drops the reconnect-attempt timers (no 15s late arm).
        const e2eSrc = readSource('js/e2e.js');
        expect(e2eSrc).toMatch(/_clearReconnectAttemptTimers\?\.\(entry\)/);
        // Pruning the current session drops every reconnect hint.
        const sessionsSrc = readSource('js/sessions.js');
        expect(sessionsSrc).toMatch(/this\.setConnected\(false\);[\s\S]*?this\._clearConnDotReconnecting\?\.\(\);[\s\S]*?this\._hideReconnectCapsule\?\.\(\);/);
    });

    it('ships the i18n keys', () => {
        expect(i18nSrc).toContain("collapse: { en: 'Collapse', zh: '收起' }");
        expect(i18nSrc).toContain("reconnecting: { en: 'Reconnecting', zh: '重连中' }");
        expect(i18nSrc).toContain('reconnecting_title:');
        expect(i18nSrc).toContain("retry_countdown: { en: 'Retrying in {s}s', zh: '{s} 秒后重连' }");
    });

    it('wires the backoff countdown into the schedule/recover lifecycle', () => {
        // The schedule stamps the deadline and drives the ticker only from
        // the second attempt on (the first 200ms retry stays silent).
        expect(termSrc).toMatch(/entry\.reconnectRetryAt = Date\.now\(\) \+ delay;/);
        // P2P-active sessions keep the countdown invisible (p2pUiSilent gate).
        expect(termSrc).toMatch(/if \(!isFirst && showReconnect && !p2pUiSilent\) this\._startReconnectCountdownTicker\(sessionId, entry\);/);
        expect(termSrc).toMatch(/entry\.reconnectRetryAt = null;/);
        // Recovery and terminal paths drop the ticker.
        const stops = termSrc.match(/_stopReconnectCountdownTicker\?\.\(\);/g) || [];
        expect(stops.length).toBeGreaterThanOrEqual(3);
        expect(bodySrc).toContain('id="overlayRetryCountdown"');
        expect(bodySrc).toContain('reconnect-capsule-countdown');
    });

    it('clears the retry schedule wherever the reconnect timer is torn down', () => {
        // Detach: the schedule is gone — its countdown must not outlive it
        // (frozen "Retrying in 0s") and the capsule drops with it.
        expect(termSrc).toMatch(/_detachSession\(sessionId\) \{[\s\S]*?entry\.reconnectTimer = null; \}[\s\S]*?entry\.reconnectRetryAt = null;[\s\S]*?this\._stopReconnectCountdownTicker\?\.\(\);[\s\S]*?this\._clearConnDotReconnecting\?\.\(\);[\s\S]*?this\._hideReconnectCapsule\?\.\(\);[\s\S]*?this\.renderSessionList\(\);/);
        // device_reconnected keep-path: cancelling the retry also cancels its
        // countdown (stale retryAt would render a frozen 0s).
        expect(termSrc).toMatch(/entry\.reconnectAttempt = 0;[\s\S]*?entry\.reconnectTimer = null; \}[\s\S]*?entry\.reconnectRetryAt = null;[\s\S]*?this\._stopReconnectCountdownTicker\?\.\(\);/);
        // Session switch: the previous session's countdown line must not
        // leak into the new session's loading popup.
        expect(termSrc).toMatch(/if \(isNewSession\) \{[\s\S]*?this\._reconnectOverlayCollapsed = null;[\s\S]*?this\._hideReconnectCapsule\?\.\(\);[\s\S]*?this\._stopReconnectCountdownTicker\?\.\(\);/);
        // The corner yield must beat the chip's inline top (terminal_runtime
        // positions it inline per entry — a plain selector never wins).
        expect(stylesSrc).toMatch(/#terminalArea\.reconnect-capsule-visible \.term-size-sync-btn \{ top: 42px !important; \}/);
    });
});

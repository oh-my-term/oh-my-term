import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const termSrc = readSource('js/terminal.js');
const bodyHtml = readSource('body.html');
const stylesCss = readSource('styles.css');
const i18nSrc = readSource('js/i18n.js');

function loadMethod(name) {
    const re = new RegExp(name + '\\s*\\(([^)]*)\\)\\s*\\{([\\s\\S]*?)\\n\\s{4}\\}');
    const m = termSrc.match(re);
    if (!m) throw new Error(`cannot extract ${name}`);
    // eslint-disable-next-line no-new-func
    return new Function(m[1], m[2]);
}

describe('session attach loading overlay', () => {
    it('real _setOverlayCopy populates the structured fields and clears omitted copy', () => {
        const setOverlayCopy = loadMethod('_setOverlayCopy');
        const title = { textContent: 'old title' };
        const body = { textContent: 'stale body copy' };
        const advice = { textContent: 'stale advice copy' };
        const selectors = [];
        const overlay = {
            querySelector(selector) {
                selectors.push(selector);
                if (selector === '.overlay-title') return title;
                if (selector === '.overlay-body') return body;
                if (selector === '.overlay-advice') return advice;
                return null;
            },
        };
        globalThis.document = {
            getElementById(id) {
                return id === 'disconnectedOverlay' ? overlay : null;
            },
        };

        setOverlayCopy.call({}, { title: 'Connecting...' });

        expect(selectors).toEqual(['.overlay-title', '.overlay-body', '.overlay-advice']);
        expect(title.textContent).toBe('Connecting...');
        expect(body.textContent).toBe('');
        expect(advice.textContent).toBe('');
    });

    it('appends timestamped progress lines and keeps the log pinned to the latest step', () => {
        const appendSessionLoadingStep = loadMethod('_appendSessionLoadingStep');
        const renderSessionLoadingLog = loadMethod('_renderSessionLoadingLog');
        const log = {
            innerHTML: '',
            scrollTop: 0,
            scrollHeight: 96,
            scrollTo(options) {
                this.scrollTop = options.top;
            },
        };
        const overlay = {
            dataset: { mode: 'loading' },
            querySelector(selector) {
                return selector === '.overlay-log' ? log : null;
            },
        };
        globalThis.document = {
            getElementById(id) {
                return id === 'disconnectedOverlay' ? overlay : null;
            },
        };
        const entry = {};
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _formatSessionLoadingTimestamp() {
                return '12:34:56.789';
            },
            _ensureSessionLoadingState(target) {
                if (!target.sessionLoading) {
                    target.sessionLoading = { active: true, lastMessage: null, lines: [] };
                }
                return target.sessionLoading;
            },
            _renderSessionLoadingLog(sessionId) {
                return renderSessionLoadingLog.call(this, sessionId);
            },
        };

        appendSessionLoadingStep.call(app, 'sid', 'E2E authentication');
        appendSessionLoadingStep.call(app, 'sid', 'Replaying snapshot');

        expect(entry.sessionLoading.lines).toEqual([
            '12:34:56.789  E2E authentication',
            '12:34:56.789  Replaying snapshot',
        ]);
        expect(log.innerHTML).toContain('12:34:56.789');
        expect(log.innerHTML).toContain('Replaying snapshot');
        expect(log.scrollTop).toBe(96);
    });

    it('shows a loading overlay with connecting copy and current progress for the current session', () => {
        const showSessionLoading = loadMethod('_showSessionLoading');
        const overlayCopyState = loadMethod('_overlayCopyState');
        const renderSessionLoadingLog = loadMethod('_renderSessionLoadingLog');
        const title = { textContent: '' };
        const body = { textContent: 'stale body copy' };
        const advice = { textContent: 'stale advice copy' };
        const log = { innerHTML: '', scrollTop: 0, scrollHeight: 0, scrollTo() {} };
        const overlay = {
            style: { display: 'none' },
            dataset: {},
            querySelector(selector) {
                if (selector === '.overlay-title') return title;
                if (selector === '.overlay-body') return body;
                if (selector === '.overlay-advice') return advice;
                if (selector === '.overlay-log') return log;
                return null;
            },
        };
        globalThis.document = {
            getElementById(id) {
                return id === 'disconnectedOverlay' ? overlay : null;
            },
        };
        const entry = {
            sessionLoading: {
                lines: ['12:34:56.789  Opening terminal connection'],
            },
        };
        const setOverlayCopy = loadMethod('_setOverlayCopy');
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _terminalT(key) {
                const copy = {
                    overlay_connecting_title: 'Connecting...',
                    overlay_connecting_body: 'Establishing the terminal transport and replaying session state.',
                    overlay_connecting_advice: 'Keep this tab open while the loading log advances.',
                };
                return copy[key] || key;
            },
            _overlayCopyState(prefix, vars) {
                return overlayCopyState.call(this, prefix, vars);
            },
            _setOverlayCopy(copy) {
                return setOverlayCopy.call(this, copy);
            },
            _renderSessionLoadingLog(sessionId) {
                return renderSessionLoadingLog.call(this, sessionId);
            },
        };

        showSessionLoading.call(app, 'sid');

        expect(overlay.style.display).toBe('flex');
        expect(overlay.dataset.mode).toBe('loading');
        expect(title.textContent).toBe('Connecting...');
        expect(body.textContent).toBe('Establishing the terminal transport and replaying session state.');
        expect(advice.textContent).toBe('Keep this tab open while the loading log advances.');
        expect(log.innerHTML).toContain('Opening terminal connection');
    });

    it('does not show the terminal loading overlay while the current session is in files view', () => {
        const showSessionLoading = loadMethod('_showSessionLoading');
        const overlay = {
            style: { display: 'none' },
            dataset: {},
            querySelector() {
                return null;
            },
        };
        globalThis.document = {
            getElementById(id) {
                return id === 'disconnectedOverlay' ? overlay : null;
            },
        };
        const app = {
            currentSessionId: 'sid',
            terminals: {
                sid: {
                    sessionLoading: {
                        lines: ['12:34:56.789  Opening terminal connection'],
                    },
                },
            },
            _isFilesViewActive(sessionId) {
                return sessionId === 'sid';
            },
            _setOverlayCopy() {
                throw new Error('overlay copy should not be touched while files view is active');
            },
            _overlayCopyState() {
                throw new Error('overlay copy state should not be computed while files view is active');
            },
            _renderSessionLoadingLog() {
                throw new Error('overlay log should not render while files view is active');
            },
        };

        showSessionLoading.call(app, 'sid');

        expect(overlay.style.display).toBe('none');
        expect(overlay.dataset.mode).toBeUndefined();
    });

    it('switches the overlay into a retry state after the loading timeout fires', () => {
        const armSessionLoadingTimeout = loadMethod('_armSessionLoadingTimeout');
        const showSessionLoading = loadMethod('_showSessionLoading');
        const overlayCopyState = loadMethod('_overlayCopyState');
        const renderSessionLoadingLog = loadMethod('_renderSessionLoadingLog');
        const title = { textContent: '' };
        const body = { textContent: 'stale body copy' };
        const advice = { textContent: 'stale advice copy' };
        const log = { innerHTML: '', scrollTop: 0, scrollHeight: 0, scrollTo() {} };
        const overlay = {
            style: { display: 'none' },
            dataset: {},
            querySelector(selector) {
                if (selector === '.overlay-title') return title;
                if (selector === '.overlay-body') return body;
                if (selector === '.overlay-advice') return advice;
                if (selector === '.overlay-log') return log;
                return null;
            },
        };
        globalThis.document = {
            getElementById(id) {
                return id === 'disconnectedOverlay' ? overlay : null;
            },
        };
        const entry = {
            sessionLoading: {
                active: true,
                lines: ['12:34:56.789  Opening terminal connection'],
                lastMessage: 'Opening terminal connection',
                timedOut: false,
                timeoutTimer: null,
            },
            ws: { readyState: 0 },
            wsConfirmed: false,
            e2eReady: false,
        };
        const setOverlayCopy = loadMethod('_setOverlayCopy');
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _sessionLoadingTimeoutMs: 15000,
            _appendSessionLoadingStep(sessionId, message) {
                this.terminals[sessionId].sessionLoading.lines.push(message);
            },
            _terminalT(key) {
                const copy = {
                    overlay_connecting_title: 'Connecting...',
                    overlay_connecting_body: 'Establishing the terminal transport and replaying session state.',
                    overlay_connecting_advice: 'Keep this tab open while the loading log advances.',
                    overlay_connect_timeout: 'Connection timed out',
                    overlay_connect_timeout_title: 'Connection timed out',
                    overlay_connect_timeout_body: 'The browser did not finish attaching before the timeout expired.',
                    overlay_connect_timeout_advice: 'Review the loading log below, then retry the attach if the device is reachable.',
                };
                return copy[key] || key;
            },
            _overlayCopyState(prefix, vars) {
                return overlayCopyState.call(this, prefix, vars);
            },
            _setOverlayCopy(copy) {
                return setOverlayCopy.call(this, copy);
            },
            _renderSessionLoadingLog(sessionId) {
                return renderSessionLoadingLog.call(this, sessionId);
            },
            _showSessionLoading(sessionId) {
                return showSessionLoading.call(this, sessionId);
            },
            _shouldShowSessionLoading() {
                return true;
            },
            _syncSessionLoadingVisibility(sessionId, runtimeEntry) {
                return runtimeEntry === entry ? this._showSessionLoading(sessionId) : false;
            },
            _hideOverlay() {},
            _detachSession() {},
            _beginSessionLoading() {},
            _attachSession() {},
        };

        app._budgetNow = () => Date.now();
        armSessionLoadingTimeout.call(app, 'sid');
        expect(entry.sessionLoading.timeoutTimer).not.toBeNull();

        entry.sessionLoading.timeoutTimer._onTimeout();

        expect(entry.sessionLoading.timedOut).toBe(true);
        expect(entry.sessionLoading.lines).toContain('Connection timed out');
        expect(overlay.dataset.mode).toBe('loading-timeout');
        expect(title.textContent).toBe('Connection timed out');
        expect(body.textContent).toBe('The browser did not finish attaching before the timeout expired.');
        expect(advice.textContent).toBe('Review the loading log below, then retry the attach if the device is reachable.');
        expect(log.innerHTML).toContain('Connection timed out');
    });

    it('retrySessionLoading force-restarts a stuck attach attempt for the current session', () => {
        const retrySessionLoading = loadMethod('retrySessionLoading');
        const calls = [];
        const app = {
            currentSessionId: 'sid',
            terminals: {
                sid: {
                    sessionLoading: {
                        active: true,
                        timedOut: true,
                        timeoutTimer: null,
                    },
                    ws: { readyState: 0 },
                },
            },
            _hideOverlay() { calls.push('hide'); },
            _detachSession(sessionId) { calls.push(['detach', sessionId]); },
            _beginSessionLoading(sessionId, message) { calls.push(['begin', sessionId, message]); },
            _attachSession(sessionId) { calls.push(['attach', sessionId]); },
            _terminalT(key) {
                if (key === 'overlay_retry_connecting') return 'Retrying terminal connection';
                return key;
            },
        };

        retrySessionLoading.call(app);

        expect(calls).toEqual([
            'hide',
            ['detach', 'sid'],
            ['begin', 'sid', 'Retrying terminal connection'],
            ['attach', 'sid'],
        ]);
    });

    it('loading timeout auto-restarts a stuck attach attempt for the current session', () => {
        const armSessionLoadingTimeout = loadMethod('_armSessionLoadingTimeout');
        const calls = [];
        const entry = {
            sessionLoading: {
                active: true,
                lines: ['12:34:56.789  Replaying terminal snapshot'],
                lastMessage: 'Replaying terminal snapshot',
                timedOut: false,
                timeoutTimer: null,
            },
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: null,
            snapshotReplay: { phase: 'snapshot_pending' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: false,
            ended: false,
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _sessionLoadingTimeoutMs: 15000,
            _appendSessionLoadingStep(sessionId, message) {
                calls.push(['step', sessionId, message]);
                this.terminals[sessionId].sessionLoading.lines.push(message);
            },
            _terminalT(key) {
                if (key === 'overlay_connect_timeout') return 'Connection timed out';
                if (key === 'overlay_retry_connecting') return 'Retrying terminal connection';
                return key;
            },
            _shouldShowSessionLoading() {
                return true;
            },
            _syncSessionLoadingVisibility(sessionId) {
                calls.push(['sync', sessionId]);
                return true;
            },
            _hideOverlay() {
                calls.push('hide');
            },
            _detachSession(sessionId) {
                calls.push(['detach', sessionId]);
            },
            _beginSessionLoading(sessionId, message) {
                calls.push(['begin', sessionId, message]);
            },
            _attachSession(sessionId) {
                calls.push(['attach', sessionId]);
            },
        };

        app._budgetNow = () => Date.now();
        armSessionLoadingTimeout.call(app, 'sid');
        entry.sessionLoading.timeoutTimer._onTimeout();

        expect(entry.sessionLoading.timedOut).toBe(true);
        expect(entry.sessionLoading.lines).toContain('Connection timed out');
        expect(calls).toEqual([
            ['step', 'sid', 'Connection timed out'],
            ['sync', 'sid'],
            'hide',
            ['detach', 'sid'],
            ['begin', 'sid', 'Retrying terminal connection'],
            ['attach', 'sid'],
        ]);
    });

    it('loading timeout converts a stuck reconnect attempt into the next backoff retry instead of immediately reattaching', () => {
        const armSessionLoadingTimeout = loadMethod('_armSessionLoadingTimeout');
        const failReconnectAttempt = loadMethod('_failReconnectAttempt');
        const calls = [];
        const entry = {
            reconnectAttemptActive: true,
            reconnectAttempt: 2,
            sessionLoading: {
                active: true,
                lines: [
                    '00:33:57.477  E2E authentication',
                    '00:33:57.478  Trying E2E resume',
                    '00:35:41.548  Replaying terminal snapshot',
                ],
                lastMessage: 'Replaying terminal snapshot',
                timedOut: false,
                timeoutTimer: null,
            },
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: false,
            e2eStatus: 'pending',
            snapshotReplay: { phase: 'snapshot_pending' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: false,
            ended: false,
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _sessionLoadingTimeoutMs: 15000,
            _appendSessionLoadingStep(sessionId, message) {
                calls.push(['step', sessionId, message]);
                this.terminals[sessionId].sessionLoading.lines.push(message);
            },
            _terminalT(key) {
                if (key === 'overlay_connect_timeout') return 'Connection timed out';
                if (key === 'overlay_retry_connecting') return 'Retrying terminal connection';
                return key;
            },
            _shouldShowSessionLoading() {
                return true;
            },
            _syncSessionLoadingVisibility(sessionId) {
                calls.push(['sync', sessionId]);
                return true;
            },
            _hideOverlay() {
                calls.push('hide');
            },
            _detachSession(sessionId) {
                calls.push(['detach', sessionId]);
            },
            _scheduleReconnect(sessionId) {
                calls.push(['schedule', sessionId]);
            },
            _failReconnectAttempt(sessionId, runtimeEntry) {
                return failReconnectAttempt.call(this, sessionId, runtimeEntry);
            },
            _beginSessionLoading(sessionId, message) {
                calls.push(['begin', sessionId, message]);
            },
            _attachSession(sessionId) {
                calls.push(['attach', sessionId]);
            },
        };

        app._budgetNow = () => Date.now();
        armSessionLoadingTimeout.call(app, 'sid');
        entry.sessionLoading.timeoutTimer._onTimeout();

        expect(entry.sessionLoading.timedOut).toBe(true);
        expect(entry.sessionLoading.lines).toContain('Connection timed out');
        expect(app.terminals.sid.reconnectAttempt).toBe(2);
        expect(calls).toEqual([
            ['step', 'sid', 'Connection timed out'],
            ['sync', 'sid'],
            ['detach', 'sid'],
            ['schedule', 'sid'],
        ]);
    });

    it('loading timeout converts a stuck background attach into a scheduled reconnect retry', () => {
        const armSessionLoadingTimeout = loadMethod('_armSessionLoadingTimeout');
        const failReconnectAttempt = loadMethod('_failReconnectAttempt');
        const calls = [];
        const entry = {
            reconnectAttemptActive: false,
            reconnectAttempt: 0,
            sessionLoading: {
                active: true,
                lines: [
                    '00:33:57.477  E2E authentication',
                    '00:33:57.478  Trying E2E resume',
                ],
                lastMessage: 'Trying E2E resume',
                timedOut: false,
                timeoutTimer: null,
            },
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: false,
            e2eStatus: 'pending',
            snapshotReplay: { phase: 'snapshot_pending' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: false,
            ended: false,
        };
        const app = {
            currentSessionId: 'sid-2',
            terminals: { sid: entry },
            _sessionLoadingTimeoutMs: 15000,
            _appendSessionLoadingStep(sessionId, message) {
                calls.push(['step', sessionId, message]);
                this.terminals[sessionId].sessionLoading.lines.push(message);
            },
            _terminalT(key) {
                if (key === 'overlay_connect_timeout') return 'Connection timed out';
                if (key === 'overlay_retry_connecting') return 'Retrying terminal connection';
                return key;
            },
            _shouldShowSessionLoading() {
                return true;
            },
            _syncSessionLoadingVisibility(sessionId) {
                calls.push(['sync', sessionId]);
                return true;
            },
            _detachSession(sessionId) {
                calls.push(['detach', sessionId]);
            },
            _scheduleReconnect(sessionId) {
                calls.push(['schedule', sessionId]);
            },
            _failReconnectAttempt(sessionId, runtimeEntry) {
                return failReconnectAttempt.call(this, sessionId, runtimeEntry);
            },
            _beginSessionLoading(sessionId, message) {
                calls.push(['begin', sessionId, message]);
            },
            _attachSession(sessionId) {
                calls.push(['attach', sessionId]);
            },
        };

        app._budgetNow = () => Date.now();
        armSessionLoadingTimeout.call(app, 'sid');
        entry.sessionLoading.timeoutTimer._onTimeout();

        expect(entry.sessionLoading.timedOut).toBe(true);
        expect(entry.sessionLoading.lines).toContain('Connection timed out');
        expect(app.terminals.sid.reconnectAttempt).toBe(0);
        expect(calls).toEqual([
            ['step', 'sid', 'Connection timed out'],
            ['sync', 'sid'],
            ['detach', 'sid'],
            ['schedule', 'sid'],
        ]);
    });

    it('only keeps loading visible while the target session is still attaching', () => {
        const shouldShowSessionLoading = loadMethod('_shouldShowSessionLoading');

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: null,
            wsConfirmed: false,
            e2eReady: false,
            e2eStatus: null,
            snapshotReplay: { phase: 'snapshot_pending' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            ended: false,
        })).toBe(true);

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: null,
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: false,
            ended: false,
        })).toBe(false);

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: null,
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            attachSnapshotResizeTarget: { cols: 120, rows: 40 },
            needsResizeOnShow: false,
            ended: false,
        })).toBe(true);

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: null,
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: true,
            reconnectAttemptActive: true,
            ended: false,
        })).toBe(false);

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: null,
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: true,
            reconnectAttemptActive: false,
            ended: false,
        })).toBe(true);

        expect(shouldShowSessionLoading.call({}, 'sid', {
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: 'rejected',
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            ended: false,
        })).toBe(false);
    });

});

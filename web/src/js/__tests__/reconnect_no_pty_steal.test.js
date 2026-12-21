import { describe, it, expect, beforeEach, vi } from 'vitest';
import { makeAttachApp, makeAttachEntry, useAttachTimers } from './helpers/attach_snapshot.js';
import { terminal } from './helpers/terminal.js';

useAttachTimers();

describe('reconnect must not steal PTY geometry (last-human-action-wins)', () => {
    it('automatic reconnect refresh requests the snapshot without any resize', () => {
        // No humanAttachPending: e2e re-auth / rekey / observer-resume recovery
        // after a network drop. Confirmed PTY geometry is foreign — the refresh
        // must NOT assert our geometry onto the shared PTY.
        const entry = makeAttachEntry();
        const app = makeAttachApp(entry);

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).not.toHaveBeenCalled();
        expect(entry.attachSnapshotResizeTarget).toBeFalsy();
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws);
        expect(entry.humanAttachPending).not.toBe(true);
    });

    it('human attach asserts its geometry through the resize-target flow', () => {
        const entry = makeAttachEntry({ humanAttachPending: true });
        const app = makeAttachApp(entry);

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, entry.ws);
        expect(entry.attachSnapshotResizeTarget).toMatchObject({
            cols: 153,
            rows: 46,
            reason: 'session-key',
            ws: entry.ws,
        });
        expect(app._sendRefresh).not.toHaveBeenCalled();
        // Consumed exactly once — later automatic refreshes stay steal-free.
        expect(entry.humanAttachPending).toBe(false);
    });

    it('clears the pending assert when omtc already confirmed our geometry', () => {
        const entry = makeAttachEntry({
            humanAttachPending: true,
            matches: true,
        });
        const app = makeAttachApp(entry);

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).not.toHaveBeenCalled();
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expect(entry.humanAttachPending).toBe(false);
    });

    it('legacy omtc: automatic reconnect refreshes without resizing', () => {
        const entry = makeAttachEntry();
        const app = makeAttachApp(entry, { _omtcSupportsPtyResizeConfirmation: () => false });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'rekey');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).not.toHaveBeenCalled();
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        // No deferred legacy resize either.
        vi.advanceTimersByTime(200);
        expect(app._sendResize).not.toHaveBeenCalled();
    });

    it('legacy omtc: human attach still resizes then refreshes', () => {
        const entry = makeAttachEntry({ humanAttachPending: true });
        const app = makeAttachApp(entry, { _omtcSupportsPtyResizeConfirmation: () => false });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, entry.ws);
        expect(entry.humanAttachPending).toBe(false);
        expect(app._sendRefresh).not.toHaveBeenCalled();
        vi.advanceTimersByTime(100);
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws);
    });

    it('reassertTerminalSize (recover button) re-arms the human assert gate', () => {
        const entry = makeAttachEntry();
        entry.attachSnapshotRefreshCount = 2; // auto recovery already capped out
        const app = makeAttachApp(entry);
        app.currentSessionId = 'sid';

        app.reassertTerminalSize();

        expect(entry.humanAttachPending).toBe(true);
        expect(entry.attachSnapshotRefreshCount).toBe(0);

        vi.advanceTimersByTime(75);
        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, entry.ws);
        expect(entry.attachSnapshotResizeTarget).toBeTruthy();
    });

    it('the pending assert survives a dropped WS until the attach finally completes', () => {
        // User opened the session (flag armed), the WS died before e2e was
        // ready, the automatic retry reconnects later: the FIRST attach
        // refresh still asserts the user's geometry, exactly once.
        const entry = makeAttachEntry({ humanAttachPending: true, e2eReady: false });
        const app = makeAttachApp(entry);
        entry.e2eReady = true; // re-auth completed on the retry

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);
        expect(app._sendResize).toHaveBeenCalledTimes(1);
        expect(entry.humanAttachPending).toBe(false);
    });
});

describe('connectTerminal arms the human assert only when it opens a WS', () => {
    let fakeApp;

    beforeEach(() => {
        const el = { style: { display: 'none' }, offsetHeight: 10 };
        fakeApp = {
            connectTerminal: terminal.connectTerminal,
            terminals: {},
            sessions: [],
            // Sidebar layout predicate (omtn#1 bug 2) — drawer branch not
            // under test here; the wide-layout default keeps the sidebar.
            isNarrowViewport: () => false,
            sidebarCollapsed: true,
            _openSessionWS: vi.fn(),
            _requestTerminalFit: vi.fn(),
            renderSessionList: vi.fn(),
            _updateInputboxVisibility: vi.fn(),
            _saveInputboxState: vi.fn(),
            _restoreInputboxState: vi.fn(),
            _updateAutoScrollIndicator: vi.fn(),
            _shouldShowSessionLoading: vi.fn(() => false),
            _resetSessionLoading: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _focusTerminalAfterConnect: terminal._focusTerminalAfterConnect,
            _logObserverDiagnostic: vi.fn(),
            _emitCdpEvent: vi.fn(),
            _persistDeadSessionState: vi.fn(),
            _showDeadSessionOverlay: vi.fn(() => false),
            _showE2eFailureOverlay: vi.fn(),
            _deactivateFilesInstance: vi.fn(),
            // Clipboard-image paste bridge + per-session inputbox drafts.
            _saveInputboxDraft: vi.fn(),
            _restoreInputboxDraft: vi.fn(),
            _updateFreezeUI: vi.fn(),
            _hideTerminalSelectionOverlay: vi.fn(),
            _getFilesInstance: vi.fn(() => null),
            switchView: vi.fn(),
            setSessionLabel: vi.fn(),
            _hideOverlay: vi.fn(),
            setConnected: vi.fn(),
            _syncMobileLandscapeHeader: vi.fn(),
            _getOrCreateTerminal(sessionId) {
                const entry = this.terminals[sessionId] || (this.terminals[sessionId] = {});
                entry.ws ??= null;
                entry.term ??= { focus: vi.fn(), cols: 153, rows: 46 };
                entry.fitAddon ??= {};
                entry.el ??= el;
                entry.scheduler ??= { flush: vi.fn() };
                return entry;
            },
        };
        vi.stubGlobal('document', {
            title: 't',
            getElementById: () => ({ style: {} }),
        });
    });

    it('arms humanAttachPending right before opening the WS', () => {
        fakeApp.connectTerminal('sid');
        expect(fakeApp._openSessionWS).toHaveBeenCalledTimes(1);
        expect(fakeApp.terminals.sid.humanAttachPending).toBe(true);
    });

    it('re-clicking the current already-connected session does not re-arm', () => {
        fakeApp.connectTerminal('sid');
        const entry = fakeApp.terminals.sid;
        entry.ws = { readyState: 1 };
        entry.humanAttachPending = false; // consumed by a completed attach

        fakeApp.connectTerminal('sid');
        expect(fakeApp._openSessionWS).toHaveBeenCalledTimes(1);
        expect(entry.humanAttachPending).toBe(false);
    });

    it('switching to a session whose background WS already reconnected does not arm the flag', () => {
        fakeApp.connectTerminal('sid-a');
        fakeApp.connectTerminal('sid-b'); // current session is now sid-b
        fakeApp._openSessionWS.mockClear();
        const entry = fakeApp.terminals['sid-a'];
        // Background auto-reconnect succeeded on its own; user now switches to it.
        entry.ws = { readyState: 1 };
        entry.wsConfirmed = true;
        entry.humanAttachPending = false;
        entry.needsResizeOnShow = true;

        fakeApp.connectTerminal('sid-a');

        expect(fakeApp._openSessionWS).not.toHaveBeenCalled();
        expect(entry.humanAttachPending).toBe(false);
        // The deferred fit flush is human-driven, so it MAY take the PTY back.
        expect(entry.scheduler.flush).toHaveBeenCalledWith({ forceResize: false, allowPtySteal: true });
    });
});

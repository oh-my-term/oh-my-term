import { describe, it, expect, vi } from 'vitest';
import { makeAttachApp, makeAttachEntry, makeScheduler, useAttachTimers } from './helpers/attach_snapshot.js';
import { terminal } from './helpers/terminal.js';

useAttachTimers();

// A human attach asserts geometry. An automatic reconnect must leave the shared PTY alone.
function makeEntry(overrides) {
    return makeAttachEntry({ humanAttachPending: true, matches: true, ...overrides });
}

describe('attach snapshot refresh geometry guard', () => {
    const omtcSupportsPtyResizeConfirmation = terminal._omtcSupportsPtyResizeConfirmation;

    it('refreshes directly when omtc-confirmed PTY geometry is unchanged', () => {
        const entry = makeEntry();
        const app = makeAttachApp(entry, { _sendResize: vi.fn(), _sendRefresh: vi.fn() });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(entry.scheduler.flush).toHaveBeenCalledWith({ sendResize: false });
        expect(entry.scheduler.matchesConfirmedPtyGeometry).toHaveBeenCalledWith(153, 46);
        expect(app._sendResize).not.toHaveBeenCalled();
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws);
    });

    it.each([false, true])('pulls the first snapshot for a hidden split pane (resize confirmations: %s)', supportsConfirmation => {
        const entry = makeEntry({ matches: false });
        const app = makeAttachApp(entry, {
            _splitView: {},
            _splitCanResize: vi.fn(() => false),
            _omtcSupportsPtyResizeConfirmation: vi.fn(() => supportsConfirmation),
            _sendResize: vi.fn(() => false),
        });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).not.toHaveBeenCalled();
        expect(app._sendRefresh).toHaveBeenCalledExactlyOnceWith('sid', 256 * 1024, entry.ws);
    });

    it('pulls the snapshot when the split pane hides just before a legacy resize', () => {
        const entry = makeEntry();
        const app = makeAttachApp(entry, { _sendResize: vi.fn(() => false) });

        app._sendLegacyAttachSnapshotRefresh('sid', entry, 'session-key', 0, 153, 46);

        expect(app._sendRefresh).toHaveBeenCalledExactlyOnceWith('sid', 256 * 1024, entry.ws);
    });

    it('waits for one target resize confirmation when PTY geometry is unknown', () => {
        const entry = makeEntry({
            scheduler: makeScheduler({ lastCols: 120, lastRows: 40 }),
        });
        const app = makeAttachApp(entry, { _sendResize: vi.fn(), _sendRefresh: vi.fn() });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).toHaveBeenCalledTimes(1);
        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, entry.ws);
        expect(entry.scheduler.recordResizeRequested).toHaveBeenCalledWith(153, 46);
        expect(app._sendRefresh).not.toHaveBeenCalled();
        expect(entry.attachSnapshotResizeTarget).toMatchObject({
            cols: 153,
            rows: 46,
            reason: 'session-key',
            refreshCount: 0,
            ws: entry.ws,
        });
    });

    it('unlocks pending refresh only for a matching omtc resize confirmation', () => {
        const entry = makeEntry({
            wsConfirmed: true,
            attachSnapshotRefreshInFlight: true,
        });
        entry.attachSnapshotResizeTarget = {
            cols: 153,
            rows: 46,
            reason: 'rekey',
            refreshCount: 0,
            ws: entry.ws,
        };
        const app = makeAttachApp(entry, {
            currentSessionId: 'sid',
            _sendAttachSnapshotRefresh: vi.fn(() => true),
        });
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        terminal._processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 73,
        }, entry);

        expect(entry.scheduler.confirmPtyGeometry).not.toHaveBeenCalled();
        expect(app._sendAttachSnapshotRefresh).not.toHaveBeenCalled();
        expect(app._recordTerminalOperation).toHaveBeenLastCalledWith(
            entry,
            'pty-resize-confirmation',
            {
                phase: 'viewer-request',
                extra: {
                    confirmed: { cols: 153, rows: 46 },
                    senderId: 73,
                    term: { cols: 153, rows: 46 },
                    target: {
                        cols: 153,
                        rows: 46,
                        reason: 'rekey',
                        refreshCount: 0,
                        attempts: 0,
                        sameWebSocket: true,
                    },
                    confirmedPtyBefore: { cols: null, rows: null },
                },
            },
        );

        terminal._processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 0,
        }, entry);

        expect(entry.scheduler.confirmPtyGeometry).toHaveBeenCalledWith(153, 46);
        expect(app._sendAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid', entry, 'rekey', 0,
        );
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(app._recordTerminalOperation).toHaveBeenLastCalledWith(
            entry,
            'pty-resize-confirmation',
            expect.objectContaining({
                phase: 'omtc-confirmation',
                extra: expect.objectContaining({
                    confirmed: { cols: 153, rows: 46 },
                    senderId: 0,
                }),
            }),
        );
        log.mockRestore();
    });

    it('retries an unconfirmed target on the same websocket and stops after confirmation', () => {
        const entry = makeEntry({
            wsConfirmed: true,
            scheduler: makeScheduler(),
        });
        const app = makeAttachApp(entry, { currentSessionId: 'sid' });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'rekey');
        vi.advanceTimersByTime(75);
        expect(app._sendResize).toHaveBeenCalledTimes(1);
        vi.advanceTimersByTime(999);
        expect(app._sendResize).toHaveBeenCalledTimes(1);
        vi.advanceTimersByTime(1);
        expect(app._sendResize).toHaveBeenCalledTimes(2);

        terminal._processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 0,
        }, entry);
        vi.advanceTimersByTime(1000);

        expect(app._sendResize).toHaveBeenCalledTimes(2);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
    });

    it('retargets a pending confirmation when the viewport changes before retry', () => {
        const entry = makeEntry({
            wsConfirmed: true,
            scheduler: makeScheduler(),
        });
        const app = makeAttachApp(entry, { currentSessionId: 'sid' });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'rekey');
        vi.advanceTimersByTime(75);
        expect(app._sendResize).toHaveBeenLastCalledWith('sid', 153, 46, entry.ws);

        entry.term.cols = 80;
        entry.term.rows = 24;
        vi.advanceTimersByTime(1000);

        expect(app._sendResize).toHaveBeenLastCalledWith('sid', 80, 24, entry.ws);
        expect(entry.attachSnapshotResizeTarget).toMatchObject({ cols: 80, rows: 24 });

        terminal._processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 0,
        }, entry);
        expect(app._sendRefresh).not.toHaveBeenCalled();
        expect(entry.attachSnapshotResizeTarget).not.toBeNull();

        terminal._processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 80, rows: 24, _sender_id: 0,
        }, entry);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(app._sendRefresh).toHaveBeenCalledOnce();
    });

    it('does not let an old websocket schedule callback mutate the replacement schedule', () => {
        const wsA = { readyState: 1, name: 'old' };
        const wsB = { readyState: 1, name: 'new' };
        const entry = makeEntry({
            ws: wsA,
            scheduler: makeScheduler(),
        });
        const app = makeAttachApp(entry);

        app._scheduleAttachSnapshotRefresh('sid', entry, 'old-ws');
        vi.advanceTimersByTime(20);

        // Simulate the owned close cleanup followed by a recovery schedule.
        entry.attachSnapshotRefreshScheduled = false;
        entry.ws = wsB;
        app._scheduleAttachSnapshotRefresh('sid', entry, 'new-ws');

        vi.advanceTimersByTime(55);
        expect(app._sendResize).not.toHaveBeenCalled();
        expect(app._sendRefresh).not.toHaveBeenCalled();
        expect(entry.attachSnapshotRefreshScheduled).toBe(true);

        vi.advanceTimersByTime(20);
        expect(app._sendResize).toHaveBeenCalledOnce();
        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, wsB);
    });

    it('uses confirmation only for an omtc version that implements the contract', () => {
        const app = {
            sessions: [{ id: 'sid-new', client_version: '3.39.36', client_os: 'linux' }],
        };

        expect(omtcSupportsPtyResizeConfirmation.call(app, 'sid-new')).toBe(true);
        app.sessions[0].client_version = '3.40.0';
        expect(omtcSupportsPtyResizeConfirmation.call(app, 'sid-new')).toBe(true);
        app.sessions[0].client_version = '3.39.35';
        expect(omtcSupportsPtyResizeConfirmation.call(app, 'sid-new')).toBe(false);
        app.sessions[0].client_version = '3.39.36';
        app.sessions[0].client_os = 'windows';
        expect(omtcSupportsPtyResizeConfirmation.call(app, 'sid-new')).toBe(false);
        app.sessions[0].client_os = '';
        expect(omtcSupportsPtyResizeConfirmation.call(app, 'sid-new')).toBe(false);
        expect(omtcSupportsPtyResizeConfirmation.call(app, 'missing')).toBe(false);
    });

    it('keeps older omtc versions attachable without pretending geometry was confirmed', () => {
        const entry = makeEntry();
        const app = makeAttachApp(entry, { _omtcSupportsPtyResizeConfirmation: () => false });

        app._scheduleAttachSnapshotRefresh('sid', entry, 'session-key');
        vi.advanceTimersByTime(75);

        expect(app._sendResize).toHaveBeenCalledOnce();
        expect(app._sendResize).toHaveBeenCalledWith('sid', 153, 46, entry.ws);
        expect(entry.scheduler.recordResizeRequested).toHaveBeenCalledWith(153, 46);
        expect(entry.attachSnapshotResizeTarget).toBeFalsy();
        expect(app._sendRefresh).not.toHaveBeenCalled();

        vi.advanceTimersByTime(100);
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws);
    });
});

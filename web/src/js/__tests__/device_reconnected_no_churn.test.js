import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { terminal } from './helpers/terminal.js';

const processMessage = terminal._processTerminalMessage;

function makeEntry(overrides = {}) {
    return {
        ended: false,
        reconnectAttempt: 3,
        reconnectTimer: { stale: true },
        ...overrides,
    };
}

function makeApp({ entry, currentSessionId = 'sid' } = {}) {
    const app = {
        terminals: { sid: entry },
        currentSessionId,
        fetchSessions: vi.fn(() => Promise.resolve()),
        setConnected: vi.fn(),
        _hideOverlay: vi.fn(),
        _syncSessionLoadingVisibility: vi.fn(() => false),
        _showDeadSessionOverlay: vi.fn(),
        _scheduleAttachSnapshotRefresh: vi.fn(),
        _snapshotV2TryRequest: vi.fn(() => 'v2'),
        _setSnapshotRecoveryStatus: vi.fn(),
        _detachSession: vi.fn(),
        _startReconnectAttempt: vi.fn(),
        _attachSession: vi.fn(),
        _emitCdpEvent: vi.fn(),
        _recordTerminalOperation: vi.fn(),
    };
    app._processTerminalMessage = (...args) => processMessage.call(app, ...args);
    return app;
}

async function deliver(app, msg) {
    app._processTerminalMessage('sid', msg, app.terminals.sid);
    // The branch defers its work behind Promise.resolve(fetchSessions()).finally
    await Promise.resolve();
    await Promise.resolve();
}

describe('device_reconnected: same-process blip must not churn browser sessions', () => {
    beforeEach(() => {
        vi.spyOn(console, 'log').mockImplementation(() => {});
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('same_process keeps the WS: no detach/attach/reconnect, recovers connected UI', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'device_reconnected', status: 'same_process' });

        expect(app._detachSession).not.toHaveBeenCalled();
        expect(app._attachSession).not.toHaveBeenCalled();
        expect(app._startReconnectAttempt).not.toHaveBeenCalled();
        // The offline status flipped the indicator grey and no status=running
        // arrives on a kept WS — connected state must be restored explicitly.
        expect(app.setConnected).toHaveBeenCalledWith(true);
        expect(app._hideOverlay).toHaveBeenCalled();
        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith('sid', entry, 'device-reconnected');
        expect(entry.reconnectAttempt).toBe(0);
        expect(entry.reconnectTimer).toBeNull();
    });

    it('same_process on a background session refreshes without touching global chrome', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry, currentSessionId: 'other' });

        await deliver(app, { type: 'device_reconnected', status: 'same_process' });

        expect(app.setConnected).not.toHaveBeenCalled();
        expect(app._hideOverlay).not.toHaveBeenCalled();
        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith('sid', entry, 'device-reconnected');
        expect(app._detachSession).not.toHaveBeenCalled();
    });

    it('starts a fresh round for parked recovery even after the old attach refresh cap', async () => {
        const entry = makeEntry({
            ws: { readyState: WebSocket.OPEN },
            attachSnapshotRefreshCount: 2,
            snapshotV2: { parked: true, v2Confirmed: true },
        });
        const app = makeApp({ entry });

        await deliver(app, { type: 'device_reconnected', status: 'same_process' });

        expect(app._snapshotV2TryRequest).toHaveBeenCalledWith('sid', entry, 'device-reconnected');
        expect(app._setSnapshotRecoveryStatus).toHaveBeenCalledWith(entry, 'snapshot_recovery_refreshing', true);
        expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
        expect(app._detachSession).not.toHaveBeenCalled();
    });

    it('missing status (old omts) or daemon restart keeps the legacy teardown path', async () => {
        for (const status of [undefined, '', 'whatever']) {
            const entry = makeEntry();
            const app = makeApp({ entry });
            await deliver(app, { type: 'device_reconnected', status });
            expect(app._detachSession).toHaveBeenCalledWith('sid');
            expect(app._startReconnectAttempt).toHaveBeenCalledWith('sid', entry);
            expect(app._attachSession).toHaveBeenCalledWith('sid');
            expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
        }
    });

    it('already-ended sessions stay untouched in both branches', async () => {
        for (const status of [undefined, 'same_process']) {
            const entry = makeEntry({ ended: true });
            const app = makeApp({ entry });
            await deliver(app, { type: 'device_reconnected', status });
            expect(app._detachSession).not.toHaveBeenCalled();
            expect(app._attachSession).not.toHaveBeenCalled();
            expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
            expect(app._showDeadSessionOverlay).not.toHaveBeenCalled();
        }
    });
});

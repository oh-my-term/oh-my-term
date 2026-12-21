import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { terminal } from './helpers/terminal.js';

function makeEntry(overrides = {}) {
    return {
        ended: false,
        wsConfirmed: false,
        ...overrides,
    };
}

function makeApp({ entry, currentSessionId = 'sid', graceMs = 2000 } = {}) {
    const app = {
        terminals: { sid: entry },
        currentSessionId,
        fetchSessions: vi.fn(() => Promise.resolve()),
        setConnected: vi.fn(),
        _hideOverlay: vi.fn(),
        _showOverlayState: vi.fn(),
        _syncSessionLoadingVisibility: vi.fn(() => false),
        _showDeadSessionOverlay: vi.fn(),
        _scheduleAttachSnapshotRefresh: vi.fn(),
        _detachSession: vi.fn(),
        _startReconnectAttempt: vi.fn(),
        _attachSession: vi.fn(),
        _emitCdpEvent: vi.fn(),
        _recordTerminalOperation: vi.fn(),
        _readTerminalAdvancedSettings: vi.fn(() => ({ renderFlushMs: 5, reconnectOverlayGraceMs: graceMs })),
        _cancelPendingOfflineOverlay: terminal._cancelPendingOfflineOverlay,
        _scheduleOfflineOverlay: terminal._scheduleOfflineOverlay,
        _processTerminalMessage: terminal._processTerminalMessage,
    };
    return app;
}

async function deliver(app, msg) {
    app._processTerminalMessage('sid', msg, app.terminals.sid);
    await Promise.resolve();
    await Promise.resolve();
}

describe('device-offline overlays are grace-gated (no popup flash on blips)', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.spyOn(console, 'log').mockImplementation(() => {});
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.restoreAllMocks();
    });

    it('client_disconnected schedules instead of showing immediately; fires after grace and self-clears', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'client_disconnected' });

        expect(app._showOverlayState).not.toHaveBeenCalled();
        expect(entry.offlineOverlayDelayTimer).toBeTruthy();

        vi.advanceTimersByTime(2000);

        expect(app._showOverlayState).toHaveBeenCalledTimes(1);
        expect(app._showOverlayState).toHaveBeenCalledWith('overlay_device_transport_lost', { mode: 'disconnected', vars: {} });
        // Self-clear: a stale truthy field would suppress every future
        // offline popup for this session.
        expect(entry.offlineOverlayDelayTimer).toBeNull();
    });

    it('a second offline event after the first fired schedules again', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'client_disconnected' });
        vi.advanceTimersByTime(2000);
        expect(app._showOverlayState).toHaveBeenCalledTimes(1);

        await deliver(app, { type: 'client_disconnected' });
        vi.advanceTimersByTime(2000);
        expect(app._showOverlayState).toHaveBeenCalledTimes(2);
    });

    it('device_reconnected(same_process) within the grace cancels the popup entirely', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'client_disconnected' });
        await deliver(app, { type: 'device_reconnected', status: 'same_process' });

        vi.advanceTimersByTime(5000);
        expect(app._showOverlayState).not.toHaveBeenCalled();
        expect(app.setConnected).toHaveBeenCalledWith(true);
    });

    it('device_reconnected (legacy) within the grace also cancels the popup', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'client_disconnected' });
        await deliver(app, { type: 'device_reconnected', status: '' });

        vi.advanceTimersByTime(5000);
        expect(app._showOverlayState).not.toHaveBeenCalled();
    });

    it('status:offline flips the indicator immediately but gates the overlay', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'status', status: 'offline' });

        expect(app.setConnected).toHaveBeenCalledWith(false);
        expect(app._showOverlayState).not.toHaveBeenCalled();

        vi.advanceTimersByTime(2000);
        expect(app._showOverlayState).toHaveBeenCalledWith('overlay_device_offline', { mode: 'disconnected', vars: {} });
    });

    it('status:running within the grace cancels the pending offline overlay', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry });

        await deliver(app, { type: 'status', status: 'offline' });
        await deliver(app, { type: 'status', status: 'running' });

        vi.advanceTimersByTime(5000);
        expect(app._showOverlayState).not.toHaveBeenCalled();
    });

    it('consecutive offline signals keep a single pending timer (first deadline wins)', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry, graceMs: 3000 });

        await deliver(app, { type: 'client_disconnected' });
        const first = entry.offlineOverlayDelayTimer;
        vi.advanceTimersByTime(2000);
        await deliver(app, { type: 'client_disconnected' });

        expect(entry.offlineOverlayDelayTimer).toBe(first);
        vi.advanceTimersByTime(1000);
        expect(app._showOverlayState).toHaveBeenCalledTimes(1);
    });

    it('does not show for a background session even after the grace', async () => {
        const entry = makeEntry();
        const app = makeApp({ entry, currentSessionId: 'other' });

        await deliver(app, { type: 'client_disconnected' });
        vi.advanceTimersByTime(3000);

        expect(app._showOverlayState).not.toHaveBeenCalled();
    });

    it('does not show for an ended session', async () => {
        const entry = makeEntry({ ended: true });
        const app = makeApp({ entry });

        await deliver(app, { type: 'client_disconnected' });
        vi.advanceTimersByTime(3000);

        expect(app._showOverlayState).not.toHaveBeenCalled();
    });
});

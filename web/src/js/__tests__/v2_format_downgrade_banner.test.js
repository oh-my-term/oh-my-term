// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { pendingRefresh, useAttachTimers } from './helpers/attach_snapshot.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal } from './helpers/terminal.js';

const sidebar = fragmentClass(readSource('js/sidebar.js')).prototype;

// Format downgrade hands recovery to the legacy path. Its settle must
// clear the old recovery notice.
const makeEntry = (wsReady = true) => {
    const el = document.createElement('div');
    const popup = document.createElement('div');
    popup.className = 'terminal-recovery-popup';
    el.appendChild(popup);
    return { el, ws: wsReady ? { readyState: 1 } : { readyState: 3 } };
};

describe('v2 format-downgrade recovery popup removal', () => {
    const onDowngrade = terminal._onSnapshotV2FormatDowngrade;

    it('removes the popup and fires the one legacy refresh', () => {
        const entry = makeEntry();
        const calls = { refresh: 0 };
        const fake = {
            terminals: { s1: entry },
            _recordTerminalOperation: () => {},
            _sendRefresh: () => { calls.refresh += 1; },
        };
        onDowngrade.call(fake, 's1', entry, 'raw-no-v2-snapshot');
        expect(entry.el.querySelector('.terminal-recovery-popup')).toBeNull();
        expect(calls.refresh).toBe(1);
    });

    it('popup removal happens even when the ws gate blocks the refresh', () => {
        const entry = makeEntry(false);
        const fake = {
            terminals: { s1: entry },
            _recordTerminalOperation: () => {},
            _sendRefresh: () => { throw new Error('must not run'); },
        };
        onDowngrade.call(fake, 's1', entry, 'raw-no-v2-snapshot');
        expect(entry.el.querySelector('.terminal-recovery-popup')).toBeNull();
    });

    it('a foreign entry (session swapped) touches nothing', () => {
        const entry = makeEntry();
        const fake = {
            terminals: { s1: { el: document.createElement('div'), ws: { readyState: 1 } } },
            _recordTerminalOperation: () => {},
            _sendRefresh: () => { throw new Error('must not run'); },
        };
        onDowngrade.call(fake, 's1', entry, 'raw-no-v2-snapshot');
        expect(entry.el.querySelector('.terminal-recovery-popup')).not.toBeNull();
    });
});

describe('terminal display recovery popup', () => {
    it('refreshes the affected pane, preserves expanded details and clears after recovery', () => {
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES);
        i18n.setLanguage('zh');
        const entry = {
            el: document.createElement('div'),
            ws: { readyState: WebSocket.CLOSED },
            snapshotV2: { v2Confirmed: true, attempts: 3, lastFailure: 'deadline' },
        };
        const app = {
            currentSessionId: 'other-pane',
            terminals: { affected: entry },
            refreshTerminalSnapshot: sidebar.refreshTerminalSnapshot,
            _snapshotV2TryRequest: vi.fn(() => 'v2'),
            _setSnapshotRecoveryStatus: terminal._setSnapshotRecoveryStatus,
            _showSnapshotV2RecoveryPopup: terminal._showSnapshotV2RecoveryPopup,
            _onSnapshotV2Applied: terminal._onSnapshotV2Applied,
            _i18n: i18n,
            _terminalT: i18n.t,
            _recordTerminalOperation: () => {},
        };

        app._showSnapshotV2RecoveryPopup('affected', entry);
        const card = entry.el.querySelector('[role="dialog"]');
        const details = card.querySelector('details');
        const button = card.querySelector('.terminal-recovery-refresh');
        const close = card.querySelector('.terminal-recovery-close');
        const status = card.querySelector('[role="status"]');
        expect(card.querySelector('h2').textContent).toBe('终端画面无法自动恢复');
        expect(details.open).toBe(false);
        expect(details.querySelector('strong').textContent).toBe('3');
        expect(details.querySelector('code').textContent).toBe('deadline');
        button.click();
        expect(status.textContent).toContain('无法开始刷新');
        expect(app._snapshotV2TryRequest).not.toHaveBeenCalled();

        entry.ws.readyState = WebSocket.OPEN;
        details.open = true;
        button.click();
        expect(app._snapshotV2TryRequest).toHaveBeenCalledWith('affected', entry, 'manual-refresh', 256 * 1024);
        expect(button.disabled).toBe(true);
        expect(status.textContent).toContain('正在刷新');

        entry.snapshotV2.lastFailure = 'abort:no-capacity';
        app._showSnapshotV2RecoveryPopup('affected', entry);
        expect(details.open).toBe(true);
        expect(details.querySelector('code').textContent).toBe('abort:no-capacity');
        expect(button.disabled).toBe(false);
        expect(status.textContent).toContain('仍未恢复');

        expect(close.getAttribute('aria-label')).toBe('关闭');
        close.click();
        const popup = card.closest('.terminal-recovery-popup');
        expect(popup.hidden).toBe(true);
        app._showSnapshotV2RecoveryPopup('affected', entry);
        expect(popup.hidden).toBe(true);

        app._onSnapshotV2Applied('affected', entry, {});
        expect(entry.el.querySelector('[role="dialog"]')).toBeNull();
    });
});

describe('v2 format-downgrade legacy refresh settle', () => {
    useAttachTimers();

    it('releases the attach wait immediately if the send is refused', () => {
        const { app, entry, expectSettled } = pendingRefresh({ entry: makeEntry(), sendResult: false });
        app._onSnapshotV2FormatDowngrade('sid', entry, 'raw-no-v2-snapshot');
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expectSettled();
    });

    it('releases the wait if the transport drops the queued refresh', () => {
        const { app, entry, expectSettled } = pendingRefresh({ entry: makeEntry() });
        app._onSnapshotV2FormatDowngrade('sid', entry, 'raw-no-v2-snapshot');
        expect(entry.attachSnapshotRefreshInFlight).toBe(true);
        const settle = app._sendRefresh.mock.calls[0][3];
        expect(settle).toBeTypeOf('function');
        settle(false, 'relay-blocked');
        expectSettled();
    });

    it('ignores a later unanswered fallback without invalidating the downgrade callback', () => {
        const { app, entry, expectSettled } = pendingRefresh({ entry: makeEntry() });
        entry.snapshotV2 = { formatDowngraded: true };
        app._onSnapshotV2FormatDowngrade('sid', entry, 'raw-no-v2-snapshot');
        expect(entry.__v2FallbackAttempt).toBe(1);
        const settle = app._sendRefresh.mock.calls[0][3];
        app._onSnapshotV2Unanswered('sid', entry, 'no-answer');
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expect(entry.__v2FallbackAttempt).toBe(1);
        settle(false, 'relay-blocked');
        expectSettled();
    });

    it('keeps the wait armed after a successful send until an answer arrives', () => {
        const { app, entry, clear } = pendingRefresh({ entry: makeEntry() });
        entry.snapshotV2 = { formatDowngraded: true };
        app._onSnapshotV2FormatDowngrade('sid', entry, 'raw-no-v2-snapshot');
        const settle = app._sendRefresh.mock.calls[0][3];
        settle(true, undefined);
        expect(entry.attachSnapshotRefreshInFlight).toBe(true);
        expect(clear).not.toHaveBeenCalled();
    });
});

// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const utilsSource = readSource('js/utils.js');
const sidebarSource = readSource('js/sidebar.js');
const stylesSource = readSource('styles.css');

function makeApp() {
    const src = `
        class Harness {
            ${utilsSource}
            ${sidebarSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

describe('remote debug modal', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        vi.restoreAllMocks();
        delete window.__omtRemoteDebug;
        delete globalThis.app;
        delete window.app;
        Object.defineProperty(navigator, 'clipboard', {
            configurable: true,
            value: { writeText: vi.fn().mockResolvedValue(undefined) },
        });
    });

    it('starts explicitly, waits for page WebSocket before exposing the code, hides to gear/menu indicators, and stops the session', async () => {
        const alertSpy = vi.spyOn(window, 'alert').mockImplementation(() => {});
        let onStatus = null;
        const session = {
            code: 'ABCD1234-PAGEONLY',
            relayCode: 'ABCD1234',
            ttlSeconds: 600,
            expiresAtMs: Date.now() + 600000,
            connectionState: 'connecting',
            closed: false,
            close: vi.fn(),
            extend: vi.fn().mockResolvedValue({ ttlSeconds: 1200, expiresAtMs: Date.now() + 1200000 }),
        };
        window.__omtRemoteDebug = {
            startRemoteDebugPageSession: vi.fn(async (opts) => {
                onStatus = opts.onStatus;
                return session;
            }),
        };
        const app = makeApp();
        document.body.innerHTML = `
            <div id="header">
              <div></div>
              <div>
                <button class="menu-btn"></button>
                <div id="headerMenu">
                  <div id="remoteDebugMenuItem" class="menu-item">Remote Debug</div>
                </div>
              </div>
            </div>
        `;

        await app.startRemoteDebug();

        expect(alertSpy).not.toHaveBeenCalled();
        expect(window.__omtRemoteDebug.startRemoteDebugPageSession).not.toHaveBeenCalled();
        const modal = document.querySelector('.modal-overlay[data-remote-debug-modal]');
        expect(modal).toBeTruthy();
        expect(modal.textContent).toContain('Remote Debug');
        expect(modal.querySelector('[data-remote-debug-start]')).toBeTruthy();
        expect(modal.querySelector('[data-remote-debug-status]').textContent).toContain('Idle');
        expect(modal.querySelector('[data-remote-debug-allow-write]').checked).toBe(false);

        modal.querySelector('[data-remote-debug-start]').click();
        await Promise.resolve();
        await Promise.resolve();

        expect(window.__omtRemoteDebug.startRemoteDebugPageSession).toHaveBeenCalledTimes(1);
        expect(window.__omtRemoteDebug.startRemoteDebugPageSession).toHaveBeenCalledWith(
            expect.objectContaining({ allowWrite: false }),
        );
        const startedModal = document.querySelector('.modal-overlay[data-remote-debug-modal]');
        expect(startedModal.querySelector('[data-remote-debug-code]')).toBeNull();
        expect(startedModal.textContent).toContain('Waiting for browser debug WebSocket');
        expect(startedModal.querySelector('[data-remote-debug-status]').textContent).toContain('Connecting');

        session.connectionState = 'connected';
        onStatus('connected');
        const connectedModal = document.querySelector('.modal-overlay[data-remote-debug-modal]');
        expect(connectedModal.querySelector('[data-remote-debug-code]').textContent).toBe('ABCD1234-PAGEONLY');
        expect(connectedModal.querySelector('[data-remote-debug-countdown]').textContent).toContain('10:00');

        connectedModal.querySelector('[data-remote-debug-extend]').click();
        await Promise.resolve();
        await Promise.resolve();
        expect(session.extend).toHaveBeenCalledTimes(1);
        expect(document.querySelector('[data-remote-debug-countdown]').textContent).toContain('20:00');
        const extendedModal = document.querySelector('.modal-overlay[data-remote-debug-modal]');

        extendedModal.querySelector('[data-remote-debug-copy]').click();
        await Promise.resolve();
        await Promise.resolve();

        expect(navigator.clipboard.writeText).toHaveBeenCalledWith('ABCD1234-PAGEONLY');
        expect(extendedModal.querySelector('[data-remote-debug-copy-status]').textContent).toContain('Copied');

        extendedModal.querySelector('[data-remote-debug-hide]').click();
        expect(document.querySelector('.modal-overlay[data-remote-debug-modal]')).toBeNull();
        expect(document.querySelector('[data-remote-debug-chip]')).toBeNull();
        const gear = document.querySelector('.menu-btn');
        expect(gear.className).toContain('remote-debug-gear-active');

        app.toggleMenu();
        const item = document.querySelector('#remoteDebugMenuItem');
        expect(item.className).toContain('remote-debug-menu-attention');

        await app.startRemoteDebug();
        const reopened = document.querySelector('.modal-overlay[data-remote-debug-modal]');
        expect(reopened).toBeTruthy();
        reopened.querySelector('[data-remote-debug-stop]').click();
        expect(session.close).toHaveBeenCalledTimes(1);
        expect(gear.className).not.toContain('remote-debug-gear-active');
        expect(item.className).not.toContain('remote-debug-menu-attention');
    });

    it('passes checked write permission once, keeps it immutable, and resets after stop', async () => {
        const session = {
            code: 'ABCD1234-PAGEONLY',
            relayCode: 'ABCD1234',
            ttlSeconds: 600,
            expiresAtMs: Date.now() + 600000,
            allowWrite: true,
            capabilities: { write: true },
            connectionState: 'connecting',
            closed: false,
            close: vi.fn(),
            extend: vi.fn(),
        };
        window.__omtRemoteDebug = {
            startRemoteDebugPageSession: vi.fn().mockResolvedValue(session),
        };
        const app = makeApp();
        document.body.innerHTML = `
            <button class="menu-btn"></button>
            <div id="headerMenu"><div id="remoteDebugMenuItem" class="menu-item">Remote Debug</div></div>
        `;

        await app.startRemoteDebug();
        const modal = document.querySelector('[data-remote-debug-modal]');
        const checkbox = modal.querySelector('[data-remote-debug-allow-write]');
        checkbox.checked = true;
        modal.querySelector('[data-remote-debug-start]').click();
        await Promise.resolve();
        await Promise.resolve();

        expect(window.__omtRemoteDebug.startRemoteDebugPageSession).toHaveBeenCalledWith(
            expect.objectContaining({ allowWrite: true }),
        );
        const activeModal = document.querySelector('[data-remote-debug-modal]');
        const activeCheckbox = activeModal.querySelector('[data-remote-debug-allow-write]');
        expect(activeCheckbox.checked).toBe(true);
        expect(activeCheckbox.disabled).toBe(true);
        expect(activeModal.querySelector('[data-remote-debug-write-warning]').textContent)
            .toContain('Write access enabled');
        expect(stylesSource).toContain('.remote-debug-write-warning');
        expect(stylesSource).toContain('body.theme-light .remote-debug-write-warning');

        activeModal.querySelector('[data-remote-debug-hide]').click();
        expect(document.querySelector('.menu-btn').className).toContain('remote-debug-write-enabled');
        await app.startRemoteDebug();
        document.querySelector('[data-remote-debug-stop]').click();
        await app.startRemoteDebug();
        expect(document.querySelector('[data-remote-debug-allow-write]').checked).toBe(false);
    });

    it('enables debug history automatically while a remote debug session is active', async () => {
        const session = {
            code: 'ABCD1234-PAGEONLY',
            relayCode: 'ABCD1234',
            ttlSeconds: 600,
            expiresAtMs: Date.now() + 600000,
            connectionState: 'connected',
            closed: false,
            close: vi.fn(),
            extend: vi.fn(),
        };
        window.__omtRemoteDebug = {
            startRemoteDebugPageSession: vi.fn().mockResolvedValue(session),
        };
        const app = makeApp();
        app._debugMode = false;
        app._terminalOperationHistory = { setEnabled: vi.fn() };
        document.body.innerHTML = `
            <div id="header">
              <button class="menu-btn"></button>
              <div id="headerMenu">
                <div id="remoteDebugMenuItem" class="menu-item">Remote Debug</div>
              </div>
            </div>
        `;

        await app.startRemoteDebug();
        document.querySelector('[data-remote-debug-start]').click();
        await Promise.resolve();
        await Promise.resolve();

        expect(app._debugMode).toBe(true);
        expect(app._terminalOperationHistory.setEnabled).toHaveBeenLastCalledWith(true);

        document.querySelector('[data-remote-debug-stop]').click();

        expect(app._debugMode).toBe(false);
        expect(app._terminalOperationHistory.setEnabled).toHaveBeenLastCalledWith(false);
    });

    it('auto-copies the authorization code and shows a toast once when the code first becomes available', async () => {
        let onStatus = null;
        const session = {
            code: 'ABCD1234-PAGEONLY',
            relayCode: 'ABCD1234',
            ttlSeconds: 600,
            expiresAtMs: Date.now() + 600000,
            connectionState: 'connecting',
            closed: false,
            close: vi.fn(),
            extend: vi.fn(),
        };
        window.__omtRemoteDebug = {
            startRemoteDebugPageSession: vi.fn(async (opts) => {
                onStatus = opts.onStatus;
                return session;
            }),
        };
        const app = makeApp();
        const toastSpy = vi.fn();
        window.app = { showToast: toastSpy };
        document.body.innerHTML = `
            <div id="header">
              <button class="menu-btn"></button>
              <div id="headerMenu">
                <div id="remoteDebugMenuItem" class="menu-item">Remote Debug</div>
              </div>
            </div>
        `;

        await app.startRemoteDebug();
        document.querySelector('[data-remote-debug-start]').click();
        await Promise.resolve();
        await Promise.resolve();

        session.connectionState = 'connected';
        onStatus('connected');
        await Promise.resolve();
        await Promise.resolve();

        expect(navigator.clipboard.writeText).toHaveBeenCalledWith('ABCD1234-PAGEONLY');
        await vi.waitFor(() => {
            expect(toastSpy).toHaveBeenCalledWith('Copied.', expect.any(Number));
        });

        onStatus('ready');
        await Promise.resolve();
        await Promise.resolve();

        expect(navigator.clipboard.writeText).toHaveBeenCalledTimes(1);
        expect(toastSpy).toHaveBeenCalledTimes(1);
    });

    it('deduplicates rapid start and extend clicks while the previous request is pending', async () => {
        let onStatus = null;
        const startReq = deferred();
        const extendReq = deferred();
        const session = {
            code: 'ABCD1234-PAGEONLY',
            relayCode: 'ABCD1234',
            ttlSeconds: 600,
            expiresAtMs: Date.now() + 600000,
            connectionState: 'connecting',
            closed: false,
            close: vi.fn(),
            extend: vi.fn(() => extendReq.promise),
        };
        window.__omtRemoteDebug = {
            startRemoteDebugPageSession: vi.fn((opts) => {
                onStatus = opts.onStatus;
                return startReq.promise.then(() => session);
            }),
        };
        const app = makeApp();
        document.body.innerHTML = `
            <div id="header">
              <div></div>
              <div>
                <button class="menu-btn"></button>
                <div id="headerMenu">
                  <div id="remoteDebugMenuItem" class="menu-item">Remote Debug</div>
                </div>
              </div>
            </div>
        `;

        await app.startRemoteDebug();
        const startBtn = document.querySelector('[data-remote-debug-start]');
        startBtn.click();
        startBtn.click();

        expect(window.__omtRemoteDebug.startRemoteDebugPageSession).toHaveBeenCalledTimes(1);
        expect(startBtn.disabled).toBe(true);

        startReq.resolve();
        await Promise.resolve();
        await Promise.resolve();

        session.connectionState = 'connected';
        onStatus('connected');
        const extendBtn = document.querySelector('[data-remote-debug-extend]');
        extendBtn.click();
        extendBtn.click();

        expect(session.extend).toHaveBeenCalledTimes(1);
        expect(extendBtn.disabled).toBe(true);

        extendReq.resolve({ ttlSeconds: 1200, expiresAtMs: Date.now() + 1200000 });
        await Promise.resolve();
        await Promise.resolve();

        expect(document.querySelector('[data-remote-debug-extend]').disabled).toBe(false);
    });
});

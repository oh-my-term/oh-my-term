import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const sessionsSrc = readFileSync(join(__dirname, '..', 'sessions.js'), 'utf8');
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf8');

const PUBKEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA browser';

function makeApp() {
    const src = `
        class E2EApp {
            constructor() {
                this.currentSessionId = 's1';
                this.terminals = { s1: {} };
                this.retryE2E = vi.fn();
                this.toggleSettings = vi.fn();
                this.settingsTab = vi.fn();
                this._e2eCleanup = vi.fn();
                this._e2eUpdateIcon = vi.fn();
                this._showE2eFailureOverlay = vi.fn();
                this.t = (key, vars = {}) => {
                    const dict = {
                        error_unauthorized: 'Unauthorized',
                        e2e_auth_rejected_title: 'E2E auth rejected: ' + (vars.message || 'Unauthorized'),
                        e2e_auth_rejected_authorized_keys: 'Add this public key to the target omtc authorized_keys:',
                        e2e_auth_rejected_pubkey_unavailable: 'current browser public key unavailable',
                        e2e_authorize_modal_title: 'Authorize this browser',
                        e2e_authorize_modal_body: 'The target omtc does not trust this browser key yet. Authorize it from another browser, then retry.',
                        e2e_authorize_modal_pubkey_label: 'Browser public key',
                        e2e_authorize_modal_qr_label: 'Scan to authorize',
                        e2e_authorize_modal_retry: 'Retry',
                        e2e_authorize_modal_open_identity: 'Open E2E Identity',
                        copy: 'Copy',
                        copied: 'Copied',
                        close: 'Close',
                    };
                    return dict[key] || key;
                };
                this.tHtml = this.t;
                this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
                this.escAttr = this.escHtml;
            }
            ${sessionsSrc}
            ${e2eSrc}
        }
        return new E2EApp();
    `;
    return new Function('vi', src)(vi);
}

describe('missing authorized_keys E2E modal', () => {
    let dom;
    let app;

    beforeEach(() => {
        dom = new JSDOM('<!doctype html><html><body><div id="disconnectedOverlay"><span class="overlay-label"></span></div></body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        Object.defineProperty(globalThis, 'navigator', {
            value: dom.window.navigator,
            configurable: true,
        });
        globalThis.__omtAuthorizePubkey = {
            renderAuthorizePubkeyQrSvg: vi.fn(() => '<svg data-testid="authorize-pubkey-qr"></svg>'),
        };
        app = makeApp();
    });

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.navigator;
        delete globalThis.__omtAuthorizePubkey;
    });

    it('classifies missing authorized_keys as a modal-worthy rejection detail', () => {
        const details = app._e2eAuthRejectedDetails(
            'browser key not in authorized_keys: SHA256:test',
            PUBKEY,
        );

        expect(details.kind).toBe('authorized_keys_missing');
        expect(details.pubkey).toBe(PUBKEY);
        expect(details.title).toBe('Authorize this browser');
        expect(details.body).toContain('does not trust');
        expect(details.message).toContain('Add this public key to the target omtc');
        expect(details.message).toContain(PUBKEY);
    });

    it('offers the P-384 connection key once per failed direct catalog, then retries immediately', async () => {
        const key = 'ecdsa-sha2-nistp384 AAAAE2VjZHNhLXNoYTItbmlzdHAzODQAAAAIbmlzdHAzODQAAABhBHLM3jN1N2IkXgFdqS5I+gKElVItxCNWx+PfUdz1al4Z3nQqzToZ95rzctyXBfVg2Fe5BRGgQGrBN75htpWZzkyGwcUxCu3MT/CwSryTrlxj0V5KAVfPaue6X6yF595mYg== phone';
        const target = { deviceId: 'p~host', name: 'workstation', fingerprint: 'pinned' };
        const path = '/api/v1/terminal/sessions';
        app.devices = [{ id: target.deviceId, connected: false }];
        app.sessions = [{ device_id: target.deviceId, id: 'existing' }];
        app._deviceViewerTarget = () => target;
        app._setupOnlineDeviceId = target.deviceId;
        app.closeSetupSuccess = vi.fn();
        app.fetchSessions = vi.fn();
        app._syncCatalogDeviceName = vi.fn();
        app._saveSyncedDeviceMeta = vi.fn();
        const details = app._e2eAuthRejectedDetails('browser key not in authorized_keys: SHA256:test', key);
        app._exchangeDeviceCatalog = vi.fn(() => new Promise((_, reject) => {
            const sid = '@device/p-host';
            app.terminals[sid] = { deviceRequestReject: reject };
            app._e2eReject(sid, details.message, { details });
            delete app.terminals[sid];
        }));
        expect(await app._listDeviceSessions(target, path)).toEqual(app.sessions);
        const modal = () => document.querySelector('[data-e2e-authorize-pubkey-modal]');
        expect(app.closeSetupSuccess).toHaveBeenCalled();
        expect(modal().textContent).toContain(target.name);
        expect(modal().textContent).toContain(key);
        expect(app._catalogNeedsAuthorization.has(target.deviceId)).toBe(true);
        modal().querySelector('[data-e2e-authorize-close]').click();
        app._deviceCatalogBackoff.clear();
        await app._listDeviceSessions(target, path);
        expect(modal()).toBeNull();
        await app._trustAndLoadDeviceCatalog(target.deviceId);
        expect(modal()).not.toBeNull();
        app._exchangeDeviceCatalog.mockResolvedValueOnce({ sessions: [] });
        modal().querySelector('[data-e2e-authorize-retry]').click();
        await vi.waitFor(() => expect(app.fetchSessions).toHaveBeenCalledOnce());
        expect(app._catalogNeedsAuthorization.has(target.deviceId)).toBe(false);
        expect(app.devices[0].connected).toBe(true);
        expect(modal()).toBeNull();
    });

    it('keeps other device errors from replacing an open authorization dialog', async () => {
        const details = app._e2eAuthRejectedDetails('browser key not in authorized_keys', PUBKEY);
        app._deviceSessionApi = vi.fn().mockRejectedValue({ e2eRejectDetails: details });
        const list = (deviceId, relay = false) => app._listDeviceSessions({ deviceId, name: deviceId, fingerprint: 'pin', relay }, '/api/v1/terminal/sessions');
        const modal = () => document.querySelector('[data-e2e-authorize-pubkey-modal]');
        await list('relay', true);
        app._deviceSessionApi.mockRejectedValueOnce(new Error('timeout'));
        await list('unreachable');
        expect(modal()).toBeNull();
        await list('first');
        await list('second');
        expect(modal().textContent).toContain('first');
        expect(app._catalogNeedsAuthorization.has('second')).toBe(true);
    });

    it('does not classify browser signature mismatch as a missing-authorized-key modal', () => {
        const details = app._e2eAuthRejectedDetails(
            'browser signature verification failed',
            PUBKEY,
        );

        expect(details.kind).toBeUndefined();
        expect(details.message).toContain('signature mismatch');
    });

    it('renders public key text, QR, and a Retry button that resumes E2E', () => {
        app.terminals.s1.e2eRejectDetails = app._e2eAuthRejectedDetails(
            'browser key not in authorized_keys: SHA256:test',
            PUBKEY,
        );

        app._showE2eAuthorizePubkeyModal('s1');

        const modal = document.querySelector('[data-e2e-authorize-pubkey-modal]');
        expect(modal).not.toBeNull();
        expect(modal.textContent).toContain('Authorize this browser');
        expect(modal.textContent).toContain(PUBKEY);
        expect(modal.querySelector('[data-e2e-authorize-pubkey-qr]').innerHTML).toContain('<svg');
        expect(globalThis.__omtAuthorizePubkey.renderAuthorizePubkeyQrSvg).toHaveBeenCalledWith(PUBKEY, expect.any(Object));

        modal.querySelector('[data-e2e-authorize-retry]').click();

        expect(app.retryE2E).toHaveBeenCalled();
        expect(document.querySelector('[data-e2e-authorize-pubkey-modal]')).toBeNull();
    });

    it('keeps Retry outside the scroll area and copies the complete key from its preview', async () => {
        let resize;
        vi.stubGlobal('ResizeObserver', class {
            constructor(callback) { resize = height => callback([{ contentRect: { height } }]); }
            observe() {}
        });
        vi.stubGlobal('getComputedStyle', () => ({ lineHeight: '18px' }));
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', { value: { writeText } });
        app._showE2eAuthorizePubkeyModal('s1', {
            kind: 'authorized_keys_missing', title: 'Authorize', body: 'Instructions', pubkey: PUBKEY,
        });
        const modal = document.querySelector('.e2e-key-dialog');
        const copy = modal.querySelector('.e2e-key-header [data-e2e-authorize-copy]');
        expect(modal.querySelector('.e2e-authorize-pubkey-box [data-e2e-authorize-copy]')).toBeNull();
        expect(modal.querySelector('.e2e-key-scroll [data-e2e-authorize-retry]')).toBeNull();
        expect(modal.querySelector(':scope > .modal-actions [data-e2e-authorize-retry]')).not.toBeNull();
        const toggle = modal.querySelector('[data-e2e-key-toggle]');
        resize(72);
        expect(toggle.hidden).toBe(false);
        expect(toggle.getAttribute('aria-expanded')).toBe('false');
        copy.click();
        expect(writeText).toHaveBeenCalledWith(PUBKEY);
        toggle.click();
        expect(toggle.getAttribute('aria-expanded')).toBe('true');
        toggle.click();
        expect(toggle.getAttribute('aria-expanded')).toBe('false');
        resize(54);
        expect(toggle.hidden).toBe(true);
    });

    it('keeps authorization dialogs and Retry actions with their pane', () => {
        const a = document.createElement('div');
        const b = document.createElement('div');
        document.body.append(a, b);
        app._splitView = { panes: new Map([
            ['s1', { terminal: a }], ['s2', { terminal: b }],
        ]) };
        app.terminals.s2 = {};
        const details = app._e2eAuthRejectedDetails(
            'browser key not in authorized_keys: SHA256:test', PUBKEY,
        );

        app._e2eReject('s1', details.message, { details });
        app._e2eReject('s2', details.message, { details });

        const selector = '[data-e2e-authorize-pubkey-modal]';
        expect(a.querySelector(selector)).not.toBeNull();
        expect(b.querySelector(selector)).not.toBeNull();
        expect(app._showE2eFailureOverlay).toHaveBeenCalledWith('s2');
        expect(b.querySelector('[role="dialog"]').hasAttribute('aria-modal')).toBe(false);
        b.querySelector('[data-e2e-authorize-retry]').click();
        expect(app.retryE2E).toHaveBeenCalledWith('s2');
        expect(b.querySelector(selector)).toBeNull();
        expect(a.querySelector(selector)).not.toBeNull();
    });

    it('stashes details in _e2eReject and opens the modal for the current Normal View session', () => {
        const details = app._e2eAuthRejectedDetails(
            'browser key not in authorized_keys: SHA256:test',
            PUBKEY,
        );
        app._showE2eAuthorizePubkeyModal = vi.fn();

        app._e2eReject('s1', details.message, { details });

        expect(app.terminals.s1.e2eRejectDetails).toEqual(details);
        expect(app._showE2eFailureOverlay).toHaveBeenCalledWith('s1');
        expect(app._showE2eAuthorizePubkeyModal).toHaveBeenCalledWith('s1');
    });

    it('attaches e2eRejectDetails for direct device catalog requests and supports overrideDetails + onRetry', () => {
        const rejectFn = vi.fn();
        app.terminals['@device/direct_127_0_0_1_4222'] = { deviceRequestReject: rejectFn };
        const details = app._e2eAuthRejectedDetails(
            'browser key not in authorized_keys: SHA256:test',
            PUBKEY,
        );

        app._e2eReject('@device/direct_127_0_0_1_4222', details.message, { details });

        expect(rejectFn).toHaveBeenCalledTimes(1);
        const err = rejectFn.mock.calls[0][0];
        expect(err).toBeInstanceOf(Error);
        expect(err.e2eRejectDetails?.kind).toBe('authorized_keys_missing');
        expect(err.e2eRejectDetails?.sessionId).toBe('@device/direct_127_0_0_1_4222');

        // Simulate cleaned-up catalog terminal entry and direct modal invocation with onRetry.
        delete app.terminals['@device/direct_127_0_0_1_4222'];
        const onRetry = vi.fn();
        app._showE2eAuthorizePubkeyModal(err.e2eRejectDetails.sessionId, err.e2eRejectDetails, onRetry);

        const modal = document.querySelector('[data-e2e-authorize-pubkey-modal]');
        expect(modal).not.toBeNull();
        expect(modal.textContent).toContain(PUBKEY);
        expect(modal.querySelector('[data-e2e-authorize-pubkey-qr]').innerHTML).toContain('<svg');

        modal.querySelector('[data-e2e-authorize-retry]').click();
        expect(onRetry).toHaveBeenCalledTimes(1);
        expect(app.retryE2E).not.toHaveBeenCalled();
    });

    it('does not mislabel unrelated handshake errors as authorized_keys rejections', () => {
        const msg = app._e2eAuthRejectedMessage(
            'identity handshake is addressed to a different device',
            PUBKEY,
        );
        expect(msg).toContain('identity handshake is addressed to a different device');
        expect(msg).not.toContain('Add this public key to the target omtc');
    });
});

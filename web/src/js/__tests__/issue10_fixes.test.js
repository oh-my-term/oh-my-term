// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const utilsClass = fragmentClass(readSource('js/utils.js'));
const sessionsClass = fragmentClass(readSource('js/sessions.js'));
const devicesClass = fragmentClass(readSource('js/devices.js'));
const terminalClass = fragmentClass(readSource('js/terminal.js'));
const appSource = readSource('js/app.js');
const i18nSource = readSource('js/i18n.js');

afterEach(() => {
    document.body.innerHTML = '';
});

describe('issue #10 frontend fixes', () => {
    it('#4: reconnectNow detaches an already-OPEN relay socket before attaching', () => {
        const calls = [];
        const ws = { readyState: 1 };
        globalThis.WebSocket = { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 };
        const app = {
            currentSessionId: 's1',
            terminals: { s1: { ws, ended: false, reconnectAttemptActive: false } },
            _detachSession: vi.fn((sid) => { calls.push(['detach', sid]); app.terminals[sid].ws = null; }),
            _startReconnectAttempt: vi.fn((sid) => calls.push(['start', sid])),
            _attachSession: vi.fn((sid) => calls.push(['attach', sid])),
            _hideOverlay: vi.fn(),
            _updateHeaderReconnectBtn: vi.fn(),
        };
        terminalClass.prototype.reconnectNow.call(app, 's1');
        expect(calls).toEqual([
            ['detach', 's1'],
            ['start', 's1'],
            ['attach', 's1'],
        ]);
    });

    it('#5: showMessage and showUnverifiedNameDialog set role=dialog, trap Tab, and restore focus', async () => {
        const trigger = document.createElement('button');
        document.body.append(trigger);
        trigger.focus();

        const app = Object.assign(new utilsClass(), {
            escHtml: (s) => String(s),
            escAttr: (s) => String(s),
            t: (k) => k,
            tHtml: (k) => k,
        });

        const p1 = app.showMessage('Notice', 'Hello');
        const msgDialog = document.querySelector('[role="dialog"]');
        expect(msgDialog).not.toBeNull();
        expect(msgDialog.getAttribute('aria-modal')).toBe('true');
        expect(msgDialog.getAttribute('aria-label')).toBe('Notice');
        expect(document.activeElement.id).toBe('_msgOk');
        document.getElementById('_msgOk').click();
        await p1;
        expect(document.activeElement).toBe(trigger);

        const p2 = app.showUnverifiedNameDialog('device', 'no_tofu', 'my-host');
        const uvDialog = document.querySelector('[role="dialog"]');
        expect(uvDialog).not.toBeNull();
        expect(uvDialog.getAttribute('aria-modal')).toBe('true');
        expect(document.activeElement.id).toBe('_uvCancel');
        const tabEv = new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true });
        uvDialog.dispatchEvent(tabEv);
        expect(document.activeElement.id).toBe('_uvConfirm');
        document.getElementById('_uvCancel').click();
        expect(await p2).toBeNull();
        expect(document.activeElement).toBe(trigger);
    });

    it('#6: auth errors in app.js use localized i18n keys instead of English literals', () => {
        expect(appSource).not.toContain("'Network error: '");
        expect(appSource).not.toContain("'Verification failed'");
        expect(appSource).not.toContain("'Registration failed'");
        expect(appSource).not.toContain("'Login failed: '");
        expect(i18nSource).toContain('login_network_error:');
        expect(i18nSource).toContain('login_verification_failed:');
        expect(i18nSource).toContain('registration_failed:');
        expect(i18nSource).toContain('login_failed_detail:');
    });

    it('#7: Enter and Space activate focused session badges, group headers, and device rows', () => {
        document.body.innerHTML = `
            <div id="sessionList">
                <div class="group-header" role="button" tabindex="0" aria-expanded="true"></div>
                <div class="session-item" data-session-id="s1"><span class="status-badge" tabindex="0"></span></div>
            </div>
            <div id="deviceList">
                <div class="group-header" role="button" tabindex="0" aria-expanded="true"><button type="button" class="group-add-btn">+</button></div>
                <div class="device-item" data-device-id="d1"><span class="device-status-dot" tabindex="0"></span></div>
            </div>
        `;
        const sessionList = document.getElementById('sessionList');
        const deviceList = document.getElementById('deviceList');
        const clicks = [];
        sessionList.querySelector('.group-header').addEventListener('click', () => clicks.push('s-group'));
        sessionList.querySelector('.session-item').addEventListener('click', () => clicks.push('s-row'));
        deviceList.querySelector('.group-header').addEventListener('click', () => clicks.push('d-group'));
        deviceList.querySelector('.device-item').addEventListener('click', () => clicks.push('d-row'));

        const sHost = Object.create(sessionsClass.prototype);
        sHost._setupSessionKeyboardMenu(sessionList);
        const dHost = Object.create(devicesClass.prototype);
        dHost._setupDeviceKeyboardAccess(deviceList);

        sessionList.querySelector('.group-header').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        sessionList.querySelector('.status-badge').dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
        deviceList.querySelector('.group-header').dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
        deviceList.querySelector('.device-status-dot').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));

        expect(clicks).toEqual(['s-group', 's-row', 'd-group', 'd-row']);
    });
});

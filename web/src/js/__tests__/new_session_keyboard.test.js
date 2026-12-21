import { describe, it, expect, beforeEach } from 'vitest';
import { sessionHttp } from './helpers/session_http.js';
import { replyJson } from './helpers/local_http.js';

function keydown(el, key, init = {}) {
    const event = new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
    el.dispatchEvent(event);
    return event;
}

let app, window, document, requests, routes;

beforeEach(async () => {
    ({ app, window, document, requests, routes } = await sessionHttp([
        { device_id: 'dev-a', client_key: 'key-a', device_name: 'Alpha', client_os: 'linux' },
        { device_id: 'dev-b', client_key: 'key-b', device_name: 'Beta', client_os: 'darwin' },
    ], [{ id: 's1', device_id: 'dev-b' }]));
    app._installPopupEscapeRouter();
    await app.openNewSessionDialog();
});

const createRequests = () => requests.filter(({ method }) => method === 'POST');
const field = id => document.getElementById(id);

describe('New session dialog defaults', () => {
    it('preselects the active session device', async () => {
        await app.fetchSessions();
        app.currentSessionId = 's1';
        await app.openNewSessionDialog();
        expect(document.querySelector('#newConnectionList .conn-item.selected').dataset.val).toBe('dev-b:key-b');
        expect(field('newDeviceId').value).toBe('dev-b:key-b');
    });

    it('focuses the session name on open and orders the tab stops', () => {
        const name = field('newName');
        const create = document.querySelector('[data-new-session-create]');
        const search = field('newDeviceSearch');
        const row = document.querySelector('#newConnectionList .conn-item');
        expect(document.activeElement).toBe(name);
        expect([name.tabIndex, create.tabIndex, search.tabIndex, row.tabIndex]).toEqual([1, 2, 3, 4]);
    });
});

describe('New session dialog keys', () => {
    it('Enter in the name field sends a single new session request', async () => {
        document.querySelector('[data-session-kind="terminal"]').click();
        routes.set('POST /api/v1/terminal/sessions', [response => replyJson(response, { error: 'expired' }, 401)]);
        const name = field('newName');
        name.value = 'build';
        expect(keydown(name, 'Enter').defaultPrevented).toBe(true);
        await expect.poll(() => field('loginUsername'), { timeout: 2000 }).toBeTruthy();
        await app._fetchProviders();
        expect(createRequests().map(({ body }) => body.name)).toEqual(['build']);
    });

    it('leaves Enter in buttons and multiline prompts to the focused control', () => {
        const cancel = document.querySelector('[data-act="new-session-cancel"]');
        cancel.focus();
        expect(keydown(cancel, 'Enter').defaultPrevented).toBe(false);
        expect(createRequests()).toHaveLength(0);
        document.querySelector('[data-session-kind="acp"]').click();
        expect(keydown(field('newAcpInitialPrompt'), 'Enter').defaultPrevented).toBe(false);
        expect(createRequests()).toHaveLength(0);
        expect(document.querySelector('#newSessionModal').classList.contains('is-creating')).toBe(false);
    });

    it('dismisses sort before the underlying dialog', () => {
        const trigger = field('newDeviceSort');
        trigger.click();
        keydown(trigger, 'Escape');
        expect(field('newDeviceSortMenu').hidden).toBe(true);
        expect(field('newSessionModal').style.display).toBe('flex');
        expect(document.activeElement).toBe(trigger);
    });

    it('handles the Enter following composition without creating', () => {
        const name = field('newName');
        name.dispatchEvent(new window.CompositionEvent('compositionend', { bubbles: true }));
        expect(keydown(name, 'Enter').defaultPrevented).toBe(false);
        expect(document.querySelector('[data-new-session-create]').disabled).toBe(false);
        expect(createRequests()).toHaveLength(0);
    });

    it('Ctrl+K focuses device search including right after composition', () => {
        const name = field('newName');
        keydown(name, 'k', { ctrlKey: true });
        expect(document.activeElement).toBe(field('newDeviceSearch'));
        name.focus();
        name.dispatchEvent(new window.CompositionEvent('compositionend', { bubbles: true }));
        keydown(name, 'k', { metaKey: true });
        expect(document.activeElement).toBe(field('newDeviceSearch'));
    });

    it('Escape closes the dialog', () => {
        expect(field('newSessionModal').style.display).toBe('flex');
        keydown(field('newName'), 'Escape');
        expect(field('newSessionModal').style.display).toBe('none');
    });
});

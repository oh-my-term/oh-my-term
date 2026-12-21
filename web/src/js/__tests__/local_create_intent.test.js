// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';
import { filledDialog, quickCreateApp, sessionDefaultsApp as makeApp } from './helpers/new_session.js';

const storageError = OMT_I18N_DICTIONARIES.common.session_create_storage_unavailable.en;

afterEach(() => vi.restoreAllMocks());

describe('local create-intent registry', () => {
    it('registers, peeks (idempotently), and forgets', () => {
        const app = makeApp();
        app._registerLocalCreate('sid-1', { cmd: 'zsh', args: '-l', cwd: '/srv', name: 'dev', deviceId: 'd1' });
        expect(app._peekLocalCreate('sid-1')).toEqual({
            cmd: 'zsh', args: '-l', cwd: '/srv', name: 'dev', deviceId: 'd1', approvedPubkeyRawB64: null, approvedUnpinned: true,
        });
        // PEEK semantics: the e2e path may re-send TYPE_CREATE on a fresh WS
        // while the session is still starting — the record must survive a
        // read (TTL is the only reaper for unconsumed entries).
        expect(app._peekLocalCreate('sid-1')).toEqual(app._peekLocalCreate('sid-1'));
        app._forgetLocalCreate('sid-1');
        expect(app._peekLocalCreate('sid-1')).toBeNull();
    });

    it('persists across storage resets of the app object (refresh survival)', () => {
        const app1 = makeApp();
        app1._registerLocalCreate('sid-2', { cmd: 'bash', args: '', cwd: '', name: '', deviceId: 'd2' });
        // A reloaded page reads the same localStorage with a fresh app.
        const app2 = makeApp();
        expect(app2._peekLocalCreate('sid-2').cmd).toBe('bash');
    });

    it('expires entries after the TTL and prunes them on read', () => {
        const app = makeApp();
        app._registerLocalCreate('sid-3', { cmd: 'bash', args: '', cwd: '', name: '', deviceId: '' });
        const map = JSON.parse(localStorage.getItem('terminalPendingCreates'));
        map['sid-3'].ts = Date.now() - (11 * 60 * 1000);
        localStorage.setItem('terminalPendingCreates', JSON.stringify(map));
        expect(app._peekLocalCreate('sid-3')).toBeNull();
        expect(JSON.parse(localStorage.getItem('terminalPendingCreates'))['sid-3']).toBeUndefined();
    });

    it('a failed storage write does not throw and leaves no intent', () => {
        const app = makeApp();
        const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
            throw new DOMException('Storage is full', 'QuotaExceededError');
        });
        expect(() => app._registerLocalCreate('sid-4', {
            cmd: 'bash', args: '-l', cwd: '', name: '', deviceId: 'd4',
        })).not.toThrow();
        expect(write).toHaveBeenCalledWith('terminalPendingCreates', expect.any(String));
        expect(app._peekLocalCreate('sid-4')).toBeNull();
    });

    it('rejects garbage documents and empty session ids', () => {
        localStorage.setItem('terminalPendingCreates', '{not json');
        const app = makeApp();
        expect(app._peekLocalCreate('sid-x')).toBeNull();
        app._registerLocalCreate('', { cmd: 'bash', args: '', cwd: '', name: '', deviceId: '' });
        expect(localStorage.getItem('terminalPendingCreates')).toBe('{not json');
    });
});

describe('create storage pre-flight', () => {
    const key = '__omt_create_storage_probe';
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it.each([true, false])('checks that the backend retained the write (retained=%s)', async retained => {
        const probe = makeApp()._localCreateStorageWritable();
        expect(localStorage.getItem(key)).toBeTruthy();
        await vi.advanceTimersByTimeAsync(100);
        // WebKit can discard an accepted page-map write after the backend reports an error.
        if (!retained) localStorage.removeItem(key);
        await vi.advanceTimersByTimeAsync(149);
        expect(vi.getTimerCount()).toBe(1);
        await vi.advanceTimersByTimeAsync(1);
        await expect(probe).resolves.toBe(retained);
        expect(localStorage.getItem(key)).toBeNull();
    });

    it('rejects immediately when setItem throws', async () => {
        const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
            throw new DOMException('Storage is full', 'QuotaExceededError');
        });
        await expect(makeApp()._localCreateStorageWritable()).resolves.toBe(false);
        expect(write).toHaveBeenCalledWith(key, expect.any(String));
        expect(vi.getTimerCount()).toBe(0);
    });
});

describe('human create entry points', () => {
    it('dialog create: body has NO exec params; empty name takes the bare shell name; intent registered', async () => {
        const app = filledDialog({ id: 'sid-9', name: '', status: 'starting' });
        await app.createSession(null);

        const [method, path, body] = app.api.mock.calls[0];
        expect([method, path]).toEqual(['POST', '/api/v1/terminal/sessions']);
        // SECURITY (#2): routing/display fields only. /usr/bin/bash IS the
        // resolved default shell here, so its bare name rides along (#236).
        expect(body).toEqual({ device_id: 'd1', client_key: 'key1', group_name: 'build', name: 'bash' });
        expect(body.cmd).toBeUndefined();
        expect(body.args).toBeUndefined();
        expect(body.cwd).toBeUndefined();
        // SECURITY (#1): the spawn parameters live in the local intent record.
        expect(app._peekLocalCreate('sid-9')).toEqual({
            cmd: '/usr/bin/bash', args: '-l', cwd: '/tmp', name: 'bash', deviceId: 'd1', approvedPubkeyRawB64: null, approvedUnpinned: true,
        });
        expect(app.connectTerminal).toHaveBeenCalledWith('sid-9');
    });

    it('dialog create: a user-typed name travels (and still no cmd anywhere)', async () => {
        const app = filledDialog({ id: 'sid-10', name: 'my shell', status: 'starting' });
        document.getElementById('newName').value = 'my shell';
        await app.createSession(null);
        const body = app.api.mock.calls[0][2];
        expect(body.name).toBe('my shell');
        expect(JSON.stringify(body)).not.toContain('/usr/bin/bash');
    });

    it('dialog create failure registers nothing', async () => {
        const app = filledDialog(undefined);
        app.api = vi.fn().mockRejectedValue(new Error('boom'));
        await app.createSession(null);
        expect(app.showModalError).toHaveBeenCalled();
        expect(localStorage.getItem('terminalPendingCreates')).toBeNull();
    });

    it('dialog create: storage pre-flight failure creates no server row', async () => {
        const app = filledDialog({ id: 'sid-11', status: 'starting' });
        app._localCreateStorageWritable = vi.fn().mockResolvedValue(false);
        await app.createSession(null);
        expect(app.api).not.toHaveBeenCalled();
        expect(app._errorCodeLine).toHaveBeenCalledWith('OMT-S101', storageError);
        expect(app.showModalError).toHaveBeenCalledWith(storageError);
        expect(localStorage.getItem('terminalPendingCreates')).toBeNull();
    });

    function makeQuickCreateApp() {
        const app = quickCreateApp();
        app._resolveNewSessionDefaults = () => ({ cmd: 'bash', args: '-l', cwd: '/srv' });
        return app;
    }

    it('quick-create: body has no exec params; resolved defaults go to the intent record', async () => {
        const app = makeQuickCreateApp();
        await app.createSessionOnDeviceOf('s1');
        const [method, path, body] = app.api.mock.calls[0];
        expect([method, path]).toEqual(['POST', '/api/v1/terminal/sessions']);
        // Quick-create always spawns the resolved default shell, so the bare
        // shell name is the display name (#236).
        expect(body).toEqual({ device_id: 'd1', client_key: 'key1', group_name: 'build', name: 'bash' });
        expect(app._peekLocalCreate('new-1')).toEqual({
            cmd: 'bash', args: '-l', cwd: '/srv', name: 'bash', deviceId: 'd1', approvedPubkeyRawB64: null, approvedUnpinned: true,
        });
        expect(app.connectTerminal).toHaveBeenCalledWith('new-1');
    });

    it('quick-create: storage pre-flight failure creates no server row', async () => {
        const app = makeQuickCreateApp();
        app._localCreateStorageWritable = vi.fn().mockResolvedValue(false);
        await app.createSessionOnDeviceOf('s1');
        expect(app.api).not.toHaveBeenCalled();
        expect(app._errorCodeLine).toHaveBeenCalledWith('OMT-S101', storageError);
        expect(app.showMessage).toHaveBeenCalledWith(expect.any(String), storageError, 'error');
        expect(localStorage.getItem('terminalPendingCreates')).toBeNull();
    });
});

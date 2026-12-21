// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { filledDialog, quickCreateApp, sessionDefaultsApp } from './helpers/new_session.js';
import { sessionMethods } from './helpers/sessions.js';

function renameApp(newName) {
    return {
        _hideGroupContextMenu: vi.fn(),
        _contextGroupName: 'old',
        showPrompt: vi.fn().mockResolvedValue(newName),
        sessions: [
            { id: 'a', device_id: 'd1', group_name: 'old' },
            { id: 'b', device_id: 'd1', group_name: 'old' },
            { id: 'c', device_id: 'd1', group_name: 'other' },
        ],
        api: vi.fn().mockResolvedValue({}),
        fetchSessions: vi.fn().mockResolvedValue(undefined),
        showMessage: vi.fn(),
        _sessionT: (key) => key,
    };
}

describe('session group name bound (issue #16 W2-07)', () => {
    it('quick-create does not reuse a group name the server would refuse', async () => {
        const app = quickCreateApp({ groupName: 'g'.repeat(257) });
        app._sessionT = key => key;
        await app.createSessionOnDeviceOf('s1');
        // The create still happens — without the group, so it lands in the
        // default group — and the user is told why.
        expect(app.api).toHaveBeenCalledTimes(1);
        const body = app.api.mock.calls[0][2];
        expect(body).not.toHaveProperty('group_name');
        expect(app.connectTerminal).toHaveBeenCalledWith('new-1');
        expect(app.showMessage).toHaveBeenCalledTimes(1);
        expect(app.showMessage).toHaveBeenCalledWith(
            'session_info_title', 'group_name_too_long_for_quick_create', 'info');
    });

    it('quick-create reuses a group name at the limit, silently', async () => {
        const atLimit = '名'.repeat(256);
        const app = quickCreateApp({ groupName: atLimit });
        await app.createSessionOnDeviceOf('s1');
        expect(app.api.mock.calls[0][2].group_name).toBe(atLimit);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('renaming a group refuses a name over the limit before any row is moved', async () => {
        const app = renameApp(`  ${'n'.repeat(257)}  `);
        await sessionMethods.renameGroup.call(app);
        expect(app.api).not.toHaveBeenCalled();
        expect(app.fetchSessions).not.toHaveBeenCalled();
        expect(app.showMessage).toHaveBeenCalledWith('error_title', 'group_name_too_long', 'error');
    });

    it('renaming a group to a name at the limit moves exactly that group', async () => {
        const atLimit = 'n'.repeat(256);
        const app = renameApp(atLimit);
        await sessionMethods.renameGroup.call(app);
        expect(app.api.mock.calls.map(c => [c[0], c[1], c[2]])).toEqual([
            ['PATCH', '/api/v1/terminal/sessions/a', { group_name: atLimit }],
            ['PATCH', '/api/v1/terminal/sessions/b', { group_name: atLimit }],
        ]);
        expect(app.fetchSessions).toHaveBeenCalledTimes(1);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it.each([
        ['newName', 'session_name_too_long'],
        ['newGroupName', 'group_name_too_long'],
    ])('checks code points before submitting %s', async (id, error) => {
        const app = filledDialog({ id: 'should-not-create' });
        const input = document.getElementById(id);
        expect(input).toBeInstanceOf(HTMLInputElement);
        // HTML maxlength counts UTF-16 units and would reject 256 astral characters.
        expect(input.hasAttribute('maxlength')).toBe(false);
        input.value = '😀'.repeat(257);
        await app.createSession(null);
        expect(app.t).toHaveBeenCalledWith(error, { max: 256 });
        expect(app.showModalError).toHaveBeenCalledWith(error);
        expect(app._runExclusiveUiAction).not.toHaveBeenCalled();
        expect(app.api).not.toHaveBeenCalled();
    });

    it('the new-session dialog refuses a field over the limit by code points', () => {
        const fieldError = sessionDefaultsApp()._createFieldLengthError;
        expect(fieldError('😀'.repeat(256), '名'.repeat(256))).toBeNull();
        expect(fieldError('😀'.repeat(257), '')).toBe('session_name_too_long');
        expect(fieldError('', 'n'.repeat(257))).toBe('group_name_too_long');
        expect(fieldError('e\u0301'.repeat(257), '')).toBe('session_name_too_long');
    });
});

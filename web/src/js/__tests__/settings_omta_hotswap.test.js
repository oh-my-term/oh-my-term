// @vitest-environment jsdom
// omta hot-swap offer behavior: a staged pending bundle must surface the
// activate/restart flow, and a missing activate_now (old omtn) must tell the
// user to restart instead of silently doing nothing after they confirmed
// "Reload & switch".
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const settingsSource = readSource('js/settings.js');

function settingsAppClass() {
    return new Function(`return class TestSettingsApp {
        constructor() {
            this.terminals = {};
        }
        ${settingsSource}
    }`)();
}

function makeApp(invoker) {
    const App = settingsAppClass();
    const app = new App();
    app._omtaUpdateBridge = () => invoker;
    app.t = (key, vars = {}) => {
        let s = key;
        for (const [k, v] of Object.entries(vars || {})) s = s.split(`{${k}}`).join(String(v));
        return s;
    };
    app._setOmtaUpdateStatus = vi.fn();
    app._omtaResultMessage = vi.fn(() => 'status');
    app.showConfirm = vi.fn(async () => true);
    return app;
}

describe('omta hot swap offer', () => {
    let invokes;
    let reloadSpy;
    let originalDescriptor;

    beforeEach(() => {
        invokes = {};
        reloadSpy = vi.fn();
        // jsdom's location.reload is non-configurable — swap the whole
        // window.location object for one with a spyable reload.
        const href = window.location.href;
        originalDescriptor = Object.getOwnPropertyDescriptor(window, 'location');
        Object.defineProperty(window, 'location', {
            value: { href, reload: reloadSpy },
            writable: true,
            configurable: true,
        });
    });

    afterEach(() => {
        if (originalDescriptor) Object.defineProperty(window, 'location', originalDescriptor);
        vi.restoreAllMocks();
    });

    it('reloads after a successful activate_now', async () => {
        invokes.omta_update_probe = async () => ({ state: 'update_ready', current_version: '3.52.8', latest_version: '3.52.10' });
        invokes.omta_update_activate_now = async () => true;
        const app = makeApp(async (cmd) => invokes[cmd]());
        await app._omtaCheckFlow({ setStatus: vi.fn(), button: null });
        expect(invokes.omta_update_activate_now).toBeDefined();
        expect(reloadSpy).toHaveBeenCalled();
        expect(app.showConfirm).toHaveBeenCalledTimes(1); // the switch-now dialog only
    });

    it('a missing activate_now explains the restart instead of going silent', async () => {
        invokes.omta_update_probe = async () => ({ state: 'update_ready', current_version: '3.52.8', latest_version: '3.52.10' });
        invokes.omta_update_activate_now = async () => { throw new Error('unknown command omta_update_activate_now'); };
        invokes.omta_update_get_status = async () => ({ state: 'update_ready', current_version: '3.52.8', latest_version: '3.52.10' });
        const app = makeApp(async (cmd) => invokes[cmd]());
        const setStatus = vi.fn();
        await app._omtaCheckFlow({ setStatus, button: null });
        expect(reloadSpy).not.toHaveBeenCalled();
        // The user confirmed "Reload & switch" — they must be told why that
        // cannot happen and what actually works (restart omtn).
        expect(app.showConfirm).toHaveBeenCalledTimes(2);
        const [title] = app.showConfirm.mock.calls[1];
        expect(String(title)).toContain('settings_omta_restart_needed_title');
    });

    it('probe update_ready skips the redundant download', async () => {
        invokes.omta_update_probe = async () => ({ state: 'update_ready', current_version: '3.52.8', latest_version: '3.52.10' });
        invokes.omta_update_activate_now = async () => true;
        const app = makeApp(async (cmd) => {
            if (cmd === 'omta_update_check') throw new Error('must not re-download a staged bundle');
            return invokes[cmd]();
        });
        await app._omtaCheckFlow({ setStatus: vi.fn(), button: null });
        expect(reloadSpy).toHaveBeenCalled();
    });

    it('source keeps the recognized probe states and the unknown-command guard', () => {
        expect(settingsSource).toContain("'update_ready', 'up_to_date', 'quarantined'");
        expect(settingsSource).toMatch(/unknown command\|not registered\|unrecognized/);
        expect(settingsSource).toContain('settings_omta_restart_needed_title');
    });
});

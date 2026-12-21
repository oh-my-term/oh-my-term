// B2-a step 3 (gitea#5) — device/global key binding UI behavior tests.
//
// The UI is behind DEVICE_KEY_BINDING_UI_ENABLED (a bundled build constant,
// false until contract §5 acceptance). What these tests pin:
//   - the section exists ONLY when the flag is on AND the registry probe is
//     'supported' (never from version/platform inference, contract §2)
//   - pinning a key routes identity_device_binding_set through the NATIVE
//     confirm; the page paints the returned state and surfaces errors
//     verbatim — no page-side confirm as security approval
//   - unbinding calls identity_device_binding_clear
//   - the global default block calls identity_default_key_set
//   - flag off (default) → no section, no native mutation calls

import { describe, test, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import {
    base64urlNopadEncode,
    deriveScope,
    resolveEffectiveIdentity,
} from '../identity_keys.js';

const devicesSrc = readSource('js/devices.js');
const settingsSrc = readSource('js/settings.js');

const dom = new JSDOM('<!doctype html><html><body></body></html>');
globalThis.document = dom.window.document;
globalThis.window = dom.window;

const Registry = {
    base64urlNopadEncode,
    deriveScope,
    resolveEffectiveIdentity,
};

function makeDevicesApp({ invoke, registry, flag = true, capability = 'supported' }) {
    const Frag = new Function(`
        return class Frag {
            ${devicesSrc}
        };
    `)();
    const app = new Frag();
    window.__omtIdentityKeys = { ...Registry, DEVICE_KEY_BINDING_UI_ENABLED: flag };
    window.__omtAuthorizePubkey = {
        sshFingerprint: () => 'SHA256:fp',
    };
    app._deviceT = (_k, vars) => _k;
    app.t = (_k) => _k;
    app.escHtml = (s) => String(s ?? '');
    app.escAttr = (s) => String(s ?? '');
    app.tHtml = (_k) => _k;
    app._shellInvoke = () => invoke;
    app._identityRegistry = async () => registry;
    app._identityRegistryCapability = capability;
    app._identityScopeOrNull = async () => deriveScope('https://omt.example.com', '42');
    return app;
}

const REGISTRY = () => ({
    keys: [
        { keyId: 'kkkkkkkkkkkkkkkkkkkkkA', pubkeySsh: 'ssh-ed25519 AAAAA', comment: 'work key', source: 'explicit', encrypted: true, unlocked: false },
        { keyId: 'kkkkkkkkkkkkkkkkkkkkkB', pubkeySsh: 'ssh-ed25519 BBBBB', comment: '', source: 'auto', encrypted: false, unlocked: true },
    ],
    defaultKeyId: 'kkkkkkkkkkkkkkkkkkkkkA',
    defaultVersion: 5,
    bindings: {},
    deviceVersions: {},
});

describe('flag + capability gating', () => {
    beforeEach(() => {
        window.__omtIdentityKeys = undefined;
    });

    test('flag off (default) → the keys section never exists', () => {
        const app = makeDevicesApp({
            invoke: async () => { throw new Error('must not be called'); },
            registry: REGISTRY(),
            flag: false,
        });
        expect(app._deviceSettingsSections().some((s) => s.id === 'keys')).toBe(false);
    });

    test('flag on but capability unsupported/failed → no section', () => {
        for (const cap of ['unprobed', 'missing', 'failed']) {
            const app = makeDevicesApp({
                invoke: async () => { throw new Error('must not be called'); },
                registry: REGISTRY(),
                flag: true,
                capability: cap,
            });
            expect(app._deviceSettingsSections().some((s) => s.id === 'keys')).toBe(false);
        }
    });

    test('flag on + supported → the section is offered', () => {
        const app = makeDevicesApp({
            invoke: async () => REGISTRY(),
            registry: REGISTRY(),
        });
        expect(app._deviceSettingsSections().some((s) => s.id === 'keys')).toBe(true);
    });
});

describe('_renderDeviceKeysSection', () => {
    beforeEach(() => {
        window.__omtIdentityKeys = { ...Registry, DEVICE_KEY_BINDING_UI_ENABLED: true };
        window.__omtAuthorizePubkey = { sshFingerprint: () => 'SHA256:fp' };
    });

    test('registry absent → unavailable copy, no native mutation', async () => {
        let calls = 0;
        const app = makeDevicesApp({
            invoke: async () => { calls += 1; return null; },
            registry: null,
        });
        const body = document.createElement('div');
        document.body.appendChild(body);
        await app._renderDeviceKeysSection(body, 'dev1');
        expect(body.textContent).toBe('device_settings_keys_unavailable');
        expect(calls).toBe(0);
        body.remove();
    });

    test('empty registry → single-key copy, no mutation entry', async () => {
        let calls = 0;
        const app = makeDevicesApp({
            invoke: async () => { calls += 1; return null; },
            registry: { keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} },
        });
        const body = document.createElement('div');
        document.body.appendChild(body);
        await app._renderDeviceKeysSection(body, 'dev1');
        expect(body.textContent).toBe('device_settings_keys_empty');
        expect(calls).toBe(0);
        body.remove();
    });

    test('pin routes the picked keyId through the native confirm command', async () => {
        const seen = [];
        const app = makeDevicesApp({
            invoke: async (cmd, args) => {
                seen.push([cmd, args]);
                if (cmd === 'identity_device_binding_set') {
                    return { ...REGISTRY(), bindings: { [args.scope]: { dev1: { keyId: args.keyId, bindingVersion: 6 } } } };
                }
                return REGISTRY();
            },
            registry: REGISTRY(),
        });
        const body = document.createElement('div');
        document.body.appendChild(body);
        await app._renderDeviceKeysSection(body, 'dev1');
        const radios = body.querySelectorAll('input[name="deviceKeysPick"]');
        expect(radios.length).toBe(2);
        radios[1].checked = true;
        body.querySelector('[data-device-keys-set]').dispatchEvent(new window.Event('click', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 0));
        expect(seen.some(([cmd, args]) => cmd === 'identity_device_binding_set'
            && args.deviceId === 'dev1'
            && args.keyId === 'kkkkkkkkkkkkkkkkkkkkkB'
            && typeof args.scope === 'string'
            && args.scope.length === 22)).toBe(true);
        body.remove();
    });

    test('a native refusal surfaces verbatim in the section status', async () => {
        const app = makeDevicesApp({
            invoke: async (cmd) => {
                if (cmd === 'identity_device_binding_set') {
                    throw new Error('identity_binding_changed');
                }
                return REGISTRY();
            },
            registry: REGISTRY(),
        });
        const section = document.createElement('section');
        section.className = 'ds-section';
        const statusEl = document.createElement('div');
        statusEl.className = 'device-settings-status';
        const body = document.createElement('div');
        section.appendChild(body);
        section.appendChild(statusEl);
        document.body.appendChild(section);
        await app._renderDeviceKeysSection(body, 'dev1');
        body.querySelector('[data-device-keys-set]').dispatchEvent(new window.Event('click', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 0));
        expect(statusEl.textContent).toBe('identity_binding_changed');
        section.remove();
    });

    test('bound device shows the unbind button which calls identity_device_binding_clear', async () => {
        const scope = await deriveScope('https://omt.example.com', '42');
        const bound = REGISTRY();
        bound.bindings = { [scope]: { dev1: { keyId: 'kkkkkkkkkkkkkkkkkkkkkA', bindingVersion: 3 } } };
        const seen = [];
        const app = makeDevicesApp({
            invoke: async (cmd, args) => {
                seen.push([cmd, args]);
                return bound;
            },
            registry: bound,
        });
        const body = document.createElement('div');
        document.body.appendChild(body);
        await app._renderDeviceKeysSection(body, 'dev1');
        const clearBtn = body.querySelector('[data-device-keys-clear]');
        expect(clearBtn).not.toBe(null);
        clearBtn.dispatchEvent(new window.Event('click', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 0));
        expect(seen.some(([cmd, args]) => cmd === 'identity_device_binding_clear'
            && args.deviceId === 'dev1' && args.scope === scope)).toBe(true);
        body.remove();
    });

    // B2-b: the MOBILE RegistryKeyView has no path concept (contract b2b §2
    // 裁决③ — `identity_keys[].path` is null / the field is simply absent).
    // The rows must render from keyId/comment/encrypted/unlocked alone.
    test('mobile registry view (path null / absent) renders the rows unchanged', async () => {
        const mobile = REGISTRY();
        mobile.keys[0].path = null;
        delete mobile.keys[1].path;
        const app = makeDevicesApp({
            invoke: async () => { throw new Error('must not mutate'); },
            registry: mobile,
        });
        const body = document.createElement('div');
        document.body.appendChild(body);
        await app._renderDeviceKeysSection(body, 'dev1');
        const radios = body.querySelectorAll('input[name="deviceKeysPick"]');
        expect(radios.length).toBe(2);
        expect(radios[0].value).toBe('kkkkkkkkkkkkkkkkkkkkkA');
        expect(body.textContent).toContain('work key');
        expect(body.textContent).not.toContain('undefined');
        expect(body.textContent).not.toContain('null');
        body.remove();
    });
});

describe('global default key block (settings identity tab)', () => {
    beforeEach(() => {
        window.__omtIdentityKeys = { ...Registry, DEVICE_KEY_BINDING_UI_ENABLED: true };
        window.__omtAuthorizePubkey = { sshFingerprint: () => 'SHA256:fp' };
    });

    test('renders keys and calls identity_default_key_set with the picked keyId', async () => {
        const seen = [];
        const Frag = new Function(`
            return class Frag {
                ${settingsSrc}
            };
        `)();
        const app = new Frag();
        app.t = (_k) => _k;
        app.escHtml = (s) => String(s ?? '');
        app.escAttr = (s) => String(s ?? '');
        app.tHtml = (_k) => _k;
        app._shellInvoke = () => async (cmd, args) => {
            seen.push([cmd, args]);
            return REGISTRY();
        };
        app._identityRegistryCapability = 'supported';

        const host = document.createElement('div');
        const slot = document.createElement('div');
        slot.setAttribute('data-identity-default-key', '');
        host.appendChild(slot);
        document.body.appendChild(host);
        await app._renderIdentityDefaultKeyBlock(host);
        expect(host.querySelectorAll('input[name="identityDefaultKeyPick"]').length).toBe(2);
        expect(host.querySelector('input[value="kkkkkkkkkkkkkkkkkkkkkA"]').checked).toBe(true);

        host.querySelector('input[value="kkkkkkkkkkkkkkkkkkkkkB"]').checked = true;
        host.querySelector('[data-identity-default-set]').dispatchEvent(new window.Event('click', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 0));
        expect(seen.some(([cmd, args]) => cmd === 'identity_default_key_set'
            && args.keyId === 'kkkkkkkkkkkkkkkkkkkkkB')).toBe(true);
        host.remove();
    });

    test('flag off → block stays empty and no registry call happens', async () => {
        let calls = 0;
        const Frag = new Function(`
            return class Frag {
                ${settingsSrc}
            };
        `)();
        const app = new Frag();
        app._shellInvoke = () => async () => { calls += 1; return REGISTRY(); };
        app._identityRegistryCapability = 'supported';
        window.__omtIdentityKeys = { ...Registry, DEVICE_KEY_BINDING_UI_ENABLED: false };

        const host = document.createElement('div');
        const slot = document.createElement('div');
        slot.setAttribute('data-identity-default-key', '');
        host.appendChild(slot);
        document.body.appendChild(host);
        await app._renderIdentityDefaultKeyBlock(host);
        expect(slot.textContent).toBe('');
        expect(calls).toBe(0);
        host.remove();
    });
});

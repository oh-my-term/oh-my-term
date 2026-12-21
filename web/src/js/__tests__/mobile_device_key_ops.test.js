// Issue #13: the key lifecycle (generate/import/rename/export/remove) moved
// to Settings → Key management; the per-device section is back to a pure
// binding picker. This file now pins:
// - the REAL gate helpers — `_mobileKeyMgmtUiAvailable` / `_probeMobileKeyOps`
//   live in the devices.js fragment, while settings.js loads standalone in
//   its own tests and stubs them (settings_native_identity.test.js says so);
// - the device section's manage-UI absence (no generate/import/export/
//   details buttons here anymore, even with both gates open) and the
//   empty-registry pointer note that directs recovery to Settings.
import { describe, test, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import {
    base64urlNopadEncode,
    deriveScope,
    resolveEffectiveIdentity,
} from '../identity_keys.js';

const devicesSrc = readSource('js/devices.js');

// SAR P3-6: escHtml/escAttr come from the REAL utils.js implementations
// (verbatim slice), not identity stubs — the injected-markup assertions
// must fail if an unescaped keyId/comment/fingerprint ever reaches HTML.
const utilsSrc = readSource('js/utils.js');
const escStart = utilsSrc.indexOf('    escHtml(s) {');
const escEnd = utilsSrc.indexOf('    jsArg(s) {');
if (escStart < 0 || escEnd < 0 || escEnd < escStart) {
    throw new Error('utils.js esc helper anchors moved — update this slice');
}
const escHelpers = utilsSrc.slice(escStart, escEnd);

const dom = new JSDOM('<!doctype html><html><body></body></html>');
globalThis.document = dom.window.document;
globalThis.window = dom.window;

const Registry = { base64urlNopadEncode, deriveScope, resolveEffectiveIdentity };

function makeDevicesApp({
    invoke,
    registry,
    mobileFlag = true,
    capability = 'supported',
}) {
    const Frag = new Function(`
        return class Frag {
            ${escHelpers}
            ${devicesSrc}
        };
    `)();
    const app = new Frag();
    window.__omtIdentityKeys = {
        ...Registry,
        DEVICE_KEY_BINDING_UI_ENABLED: true,
        MOBILE_KEY_MGMT_UI_ENABLED: mobileFlag,
    };
    window.__omtAuthorizePubkey = { sshFingerprint: () => 'SHA256:fp' };
    app._deviceT = (_k, vars) => (_k + (vars ? ':' + JSON.stringify(vars) : ''));
    app.t = (_k) => _k;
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
        { keyId: 'kkkkkkkkkkkkkkkkkkkkkB', pubkeySsh: 'ssh-ed25519 BBBBB', comment: 'backup', source: 'explicit', encrypted: false, unlocked: false },
    ],
    defaultKeyId: 'kkkkkkkkkkkkkkkkkkkkkA',
    defaultVersion: 5,
    bindings: {},
    deviceVersions: {},
});

// invoke double that understands the probe. The mutation commands are gone
// from the device page — reaching one here is a failure.
function makeInvoke({ probeError = 'invalid protect: choose either passphrase or noneExplicit, not both' } = {}) {
    const calls = [];
    const invoke = async (cmd, args) => {
        calls.push([cmd, args]);
        if (cmd === 'identity_key_generate' && args && args.protect
            && args.protect.passphrase && args.protect.noneExplicit) {
            // The zero-side-effect probe payload — refused before anything
            // is generated. A REAL generate never carries both arms.
            throw new Error(probeError);
        }
        throw new Error('unexpected command ' + cmd);
    };
    invoke.calls = calls;
    return invoke;
}

function makeSection() {
    const section = document.createElement('section');
    section.className = 'ds-section';
    const statusEl = document.createElement('div');
    statusEl.className = 'device-settings-status';
    const body = document.createElement('div');
    section.appendChild(body);
    section.appendChild(statusEl);
    document.body.appendChild(section);
    return { section, body, statusEl };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('mobile key-management gates (the real devices.js helpers)', () => {
    beforeEach(() => {
        window.__omtIdentityKeys = undefined;
    });

    test('flag off → _mobileKeyMgmtUiAvailable is false regardless of capability', async () => {
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: REGISTRY(), mobileFlag: false });
        expect(app._mobileKeyMgmtUiAvailable()).toBe(false);
        const app2 = makeDevicesApp({
            invoke, registry: REGISTRY(), mobileFlag: false, capability: 'unsupported',
        });
        expect(app2._mobileKeyMgmtUiAvailable()).toBe(false);
    });

    test('flag on + supported capability → available (the shipped gates-open state)', async () => {
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: REGISTRY() });
        expect(app._mobileKeyMgmtUiAvailable()).toBe(true);
        const app2 = makeDevicesApp({
            invoke, registry: REGISTRY(), capability: 'unsupported',
        });
        expect(app2._mobileKeyMgmtUiAvailable()).toBe(false);
    });

    test('probe: the structured native refusal (invalid protect: …) reads as supported', async () => {
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: REGISTRY() });
        expect(await app._probeMobileKeyOps(invoke)).toBe(true);
    });

    test('probe: absent command or uppercased unrelated error → unsupported (fail-closed)', async () => {
        // codex P3: `INVALID PROTECT: command unavailable` is NOT native's
        // structured refusal — treat as unsupported.
        for (const probeError of [
            'command identity_key_generate not allowed by ACL',
            'INVALID PROTECT: command unavailable',
            'io: filesystem error',
        ]) {
            const invoke = makeInvoke({ probeError });
            const app = makeDevicesApp({ invoke, registry: REGISTRY() });
            expect(await app._probeMobileKeyOps(invoke)).toBe(false);
        }
    });

    test('probe result is cached: a second call does not re-invoke', async () => {
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: REGISTRY() });
        await app._probeMobileKeyOps(invoke);
        const probes1 = invoke.calls.filter(([c]) => c === 'identity_key_generate').length;
        await app._probeMobileKeyOps(invoke);
        const probes2 = invoke.calls.filter(([c]) => c === 'identity_key_generate').length;
        expect(probes2).toBe(probes1);
    });

    test('rename probe: the structured identity_key_not_found refusal reads as supported', async () => {
        // The probe payload is an unregistrarble keyId (" ") — native's
        // plan phase refuses it with the structured error BEFORE any dialog
        // or write. Both the bare code and a detailed form must pass.
        for (const err of [
            'identity_key_not_found',
            'identity_key_not_found: key " " is not registered',
        ]) {
            const calls = [];
            const invoke = async (cmd, args) => {
                calls.push([cmd, args]);
                throw new Error(err);
            };
            const app = makeDevicesApp({ invoke, registry: REGISTRY() });
            expect(await app._probeIdentityKeyRename(invoke)).toBe(true);
            expect(calls[0][0]).toBe('identity_key_set_comment');
            expect(calls[0][1].keyId).toBe(' ');
        }
    });

    test('rename probe: an old shell without the command reads as unsupported (fail-closed)', async () => {
        // 4.3.23-era shells have identity_key_generate but not
        // identity_key_set_comment — the generate probe passes, rename must
        // not inherit it. Anything that is not the structured refusal
        // (missing command, ACL, mid-string occurrences) closes the gate.
        for (const err of [
            'Command identity_key_set_comment not found',
            'identity_key_set_comment not allowed by ACL',
            'SOMETHING identity_key_not_found ELSE',
            'io: filesystem error',
        ]) {
            const invoke = async () => { throw new Error(err); };
            const app = makeDevicesApp({ invoke, registry: REGISTRY() });
            expect(await app._probeIdentityKeyRename(invoke)).toBe(false);
        }
    });

    test('rename probe result is cached: a second call does not re-invoke', async () => {
        let calls = 0;
        const invoke = async () => {
            calls += 1;
            throw new Error('identity_key_not_found');
        };
        const app = makeDevicesApp({ invoke, registry: REGISTRY() });
        await app._probeIdentityKeyRename(invoke);
        await app._probeIdentityKeyRename(invoke);
        expect(calls).toBe(1);
    });
});

describe('device section is a pure binding picker (issue #13)', () => {
    beforeEach(() => {
        window.__omtIdentityKeys = {
            ...Registry, DEVICE_KEY_BINDING_UI_ENABLED: true, MOBILE_KEY_MGMT_UI_ENABLED: true,
        };
        window.__omtAuthorizePubkey = { sshFingerprint: () => 'SHA256:fp' };
    });

    test('no manage buttons render even with both gates open', async () => {
        // The lifecycle moved to Settings → Key management; the old device
        // page manage row must stay GONE (no dead handlers resurrect).
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: REGISTRY() });
        const { body } = makeSection();
        await app._renderDeviceKeysSection(body, 'dev1');
        await flush();
        for (const sel of ['[data-device-keys-manage]', '[data-device-keys-generate]',
            '[data-device-keys-import]', '[data-device-keys-export]', '[data-device-keys-details]',
            '[data-device-keys-genform]', '[data-device-keys-importform]']) {
            expect(body.querySelector(sel)).toBe(null);
        }
        // The picker itself is intact: two rows, set + clear actions.
        expect(body.querySelectorAll('input[name="deviceKeysPick"]').length).toBe(2);
        expect(body.querySelector('[data-device-keys-set]')).not.toBe(null);
        body.remove();
    });

    test('empty registry → the Settings pointer note, no mutation entry', async () => {
        const invoke = makeInvoke();
        const empty = { keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} };
        const app = makeDevicesApp({ invoke, registry: empty });
        const { body } = makeSection();
        await app._renderDeviceKeysSection(body, 'dev1');
        await flush();
        expect(body.textContent).toBe('device_settings_keys_empty');
        expect(invoke.calls).toHaveLength(0);
        body.remove();
    });

    test('the mobile registry view (keys[].path null/absent) still renders rows', async () => {
        // The mobile RegistryKeyView has no path concept (b2b §2 裁决③):
        // entries arrive with path null or with the field missing entirely.
        const reg = REGISTRY();
        reg.keys[0].path = null;
        delete reg.keys[1].path;
        const invoke = makeInvoke();
        const app = makeDevicesApp({ invoke, registry: reg });
        const { body } = makeSection();
        await app._renderDeviceKeysSection(body, 'dev1');
        await flush();
        expect(body.querySelectorAll('input[name="deviceKeysPick"]').length).toBe(2);
        expect(body.textContent).not.toContain('undefined');
        expect(body.textContent).not.toContain('null');
        body.remove();
    });
});

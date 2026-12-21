// B2-a step 3 (gitea#5) — device identity capture layer behavior tests.
//
// Covers crypto.js's capture layer (_captureDeviceIdentity and friends) plus
// the e2e.js reconnect registry branch, against the REAL identity_keys.js
// module (window.__omtIdentityKeys) and a scripted native invoke. The
// contract points pinned here:
//   §1.3  capture → keyRef {scope, deviceId, keyId, bindingVersion} passed
//         UNTOUCHED to get_identity_pubkey_ssh
//   §1.2  stale snapshot detection (version AND keyId), context_required
//         recovery instead of "no identity", legacy degradation (no registry)
//   §2    capability probe distinguishes missing vs failed

import { describe, test, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { ed25519 } from '@noble/curves/ed25519';
import {
    base64urlNopadEncode,
    deriveScope,
    resolveEffectiveIdentity,
    verifyRegistryEntry,
} from '../identity_keys.js';


// crypto.js and e2e.js are class-body fragments of the same runtime class —
// concatenate them exactly like the assemble pipeline does.
const cryptoSrc = readSource('js/crypto.js');
const e2eSrc = readSource('js/e2e.js');

function makeApp({ invoke, registry, sessions = [], windowOverrides = {} }) {
    const Frag = new Function(`
        return class Frag {
            ${cryptoSrc}
            ${e2eSrc}
        };
    `)();
    const app = new Frag();
    // Minimal environment the fragments expect.
    globalThis.window = {
        __omtIdentityKeys: {
            base64urlNopadEncode,
            deriveScope,
            resolveEffectiveIdentity,
            verifyRegistryEntry,
        },
        ...windowOverrides,
    };
    app.t = (_k, vars) => {
        const dict = {
            identity_error_binding_changed: 'binding changed',
            identity_error_context_required: 'context required',
            identity_error_key_not_found: 'key not found',
        };
        return dict[_k] || _k;
    };
    app.sessions = sessions;
    app._userKeyPub = null;
    app._shellInvoke = () => invoke;
    app._nativeIdentityBridge = true;
    app._isTauri = false;
    if (registry !== undefined) app._identityRegistry = async () => registry;
    return app;
}

// A real ed25519 keypair rendered as an OpenSSH line, plus its keyId.
function makeKey(seed) {
    const priv = ed25519.utils.randomPrivateKey();
    const pub = ed25519.getPublicKey(priv);
    const alg = new TextEncoder().encode('ssh-ed25519');
    const wire = new Uint8Array(4 + alg.length + 4 + 32);
    const view = new DataView(wire.buffer);
    view.setUint32(0, alg.length, false);
    wire.set(alg, 4);
    view.setUint32(4 + alg.length, 32, false);
    wire.set(pub, 4 + alg.length + 4);
    let bin = '';
    for (const b of wire) bin += String.fromCharCode(b);
    const pubkeySsh = `ssh-ed25519 ${btoa(bin)} test@host`;
    const keyId = base64urlNopadEncode(
        new Uint8Array(require('crypto').createHash('sha256').update(wire).digest().slice(0, 16)));
    return { pubkeySsh, keyId, pub, priv };
}

const SCOPE_PROMISE = deriveScope('https://omt.example.com', '42');
const SCOPE = 'scopePlaceholderWillBeReplaced';

describe('_captureDeviceIdentity', () => {
    beforeEach(() => {
        globalThis.window = undefined;
    });

    test('no registry command → null (legacy path, capability missing)', async () => {
        const app = makeApp({
            invoke: () => { throw new Error('command identity_key_registry not found'); },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        expect(await app._captureDeviceIdentity('dev1')).toBe(null);
        expect(app._identityRegistryCapability).toBe('missing');
    });

    test('tauri ACL rejection (omtn-android shape) → null (legacy path, missing)', async () => {
        // omtn-android does not register identity_key_registry; tauri v2
        // answers "Command … not allowed by ACL" (no ": " detail part).
        // Regression: that shape used to classify as 'failed' and hard-fail
        // every session open on mobile (2026-09-16 acceptance rig).
        const app = makeApp({
            invoke: () => { throw new Error('Command identity_key_registry not allowed by ACL'); },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        expect(await app._captureDeviceIdentity('dev1')).toBe(null);
        expect(app._identityRegistryCapability).toBe('missing');
    });

    test('registry runtime failure propagates (never degraded to legacy)', async () => {
        const app = makeApp({
            invoke: () => { throw new Error('identity config corrupt: bad json'); },
        });
        await expect(app._captureDeviceIdentity('dev1')).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'key_unavailable',
        });
        expect(app._identityRegistryCapability).toBe('failed');
    });

    test('empty deviceId in registry mode stops (never a silent default)', async () => {
        const app = makeApp({
            invoke: async () => { throw new Error('must not be reached'); },
            registry: { keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        await expect(app._captureDeviceIdentity('')).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'context_required',
        });
        await expect(app._captureDeviceIdentity(undefined)).rejects.toMatchObject({
            reason: 'context_required',
        });
    });

    test('no verified account + bindings present → context_required (never silent)', async () => {
        const k = makeKey();
        const app = makeApp({
            invoke: async () => { throw new Error('should not be reached'); },
            registry: {
                keys: [{ keyId: k.keyId, pubkeySsh: k.pubkeySsh }],
                defaultKeyId: k.keyId,
                defaultVersion: 3,
                bindings: { s1: { dev1: { keyId: k.keyId, bindingVersion: 2 } } },
                deviceVersions: {},
            },
        });
        await expect(app._captureDeviceIdentity('dev1')).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'context_required',
        });
    });

    test('no verified account + empty bindings → null legacy path', async () => {
        const app = makeApp({
            invoke: async () => { throw new Error('should not be reached'); },
            registry: { keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} },
        });
        expect(await app._captureDeviceIdentity('dev1')).toBe(null);
    });

    test('bound device: keyRef forwarded untouched, capture verifies keyId', async () => {
        const k = makeKey();
        const scope = await SCOPE_PROMISE;
        let seenParams = null;
        const app = makeApp({
            invoke: async (_cmd, params) => {
                seenParams = params;
                return k.pubkeySsh;
            },
            registry: {
                keys: [{ keyId: k.keyId, pubkeySsh: k.pubkeySsh }],
                defaultKeyId: k.keyId,
                defaultVersion: 7,
                bindings: { [scope]: { dev9: { keyId: k.keyId, bindingVersion: 4 } } },
                deviceVersions: { [scope]: { dev9: 4 } },
            },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        const snap = await app._captureDeviceIdentity('dev9', { key: 'unlock_identity_action_connect' });
        expect(snap).not.toBe(null);
        expect(seenParams).toEqual({
            keyRef: { scope, deviceId: 'dev9', keyId: k.keyId, bindingVersion: 4 },
        });
        expect(snap.keyRef).toEqual({ scope, deviceId: 'dev9', keyId: k.keyId, bindingVersion: 4 });
        expect(snap.keyId).toBe(k.keyId);
        expect(snap.source).toBe('binding');
        expect(Array.from(snap.pubkeyRaw)).toEqual(Array.from(k.pub));
        // r3 R3-2: the snapshot pins the account generation — a logout or
        // re-login invalidates operations captured earlier.
        expect(snap.accountGen).toBe(0);
        app._clearVerifiedAccountContext();
        expect(await app._identitySnapshotCurrent(snap)).toBe(false);
    });

    test('follower device: version = max(defaultVersion, retained)', async () => {
        const k = makeKey();
        const scope = await SCOPE_PROMISE;
        let seenParams = null;
        const app = makeApp({
            invoke: async (_cmd, params) => { seenParams = params; return k.pubkeySsh; },
            registry: {
                keys: [{ keyId: k.keyId, pubkeySsh: k.pubkeySsh }],
                defaultKeyId: null, // single registered key = implicit default
                defaultVersion: 5,
                bindings: {},
                deviceVersions: { [scope]: { dev2: 9 } },
            },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        const snap = await app._captureDeviceIdentity('dev2');
        expect(seenParams.keyRef).toEqual({
            scope, deviceId: 'dev2', keyId: k.keyId, bindingVersion: 9,
        });
        expect(snap.source).toBe('default');
    });

    test('pure-auto registry: keyId stays null, keyRef still carries scope/device', async () => {
        const k = makeKey();
        const scope = await SCOPE_PROMISE;
        let seenParams = null;
        const app = makeApp({
            invoke: async (_cmd, params) => { seenParams = params; return k.pubkeySsh; },
            registry: { keys: [], defaultKeyId: null, defaultVersion: 2, bindings: {}, deviceVersions: {} },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        const snap = await app._captureDeviceIdentity('dev1');
        expect(seenParams.keyRef).toEqual({
            scope, deviceId: 'dev1', keyId: null, bindingVersion: 2,
        });
        expect(snap.keyId).toBe(null);
    });

    test('native returning a pubkey outside the registry entry → key_not_found', async () => {
        const registered = makeKey();
        const other = makeKey();
        const app = makeApp({
            invoke: async () => other.pubkeySsh,
            registry: {
                keys: [{ keyId: registered.keyId, pubkeySsh: registered.pubkeySsh }],
                defaultKeyId: registered.keyId,
                defaultVersion: 1,
                bindings: {},
                deviceVersions: {},
            },
        });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        await expect(app._captureDeviceIdentity('dev1')).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'key_not_found',
        });
    });
});

describe('snapshot freshness + reconnect registry branch', () => {
    beforeEach(() => { globalThis.window = undefined; });

    test('_identitySnapshotCurrent: same key/version true, moved version false', async () => {
        const k = makeKey();
        const scope = await SCOPE_PROMISE;
        let registry = {
            keys: [{ keyId: k.keyId, pubkeySsh: k.pubkeySsh }],
            defaultKeyId: k.keyId,
            defaultVersion: 7,
            bindings: {},
            deviceVersions: {},
        };
        const app = makeApp({ invoke: async () => k.pubkeySsh, registry });
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        const snap = {
            scope, deviceId: 'dev1', keyId: k.keyId, bindingVersion: 7,
            accountGen: 0, // r4 R4-3: snapshots without it fail closed
        };
        expect(await app._identitySnapshotCurrent(snap)).toBe(true);
        expect(await app._identitySnapshotCurrent({ ...snap, accountGen: undefined })).toBe(false);
        registry = { ...registry, defaultVersion: 8 };
        app._identityRegistry = async () => registry;
        expect(await app._identitySnapshotCurrent(snap)).toBe(false);
        // Fail-closed: an unverifiable snapshot must NOT count as current.
        app._identityRegistry = async () => { throw new Error('ipc down'); };
        expect(await app._identitySnapshotCurrent(snap)).toBe(false);
        // Cleared account context → unverifiable → false.
        app._identityRegistry = async () => registry;
        app._identityAccountCtx = null;
        expect(await app._identitySnapshotCurrent(snap)).toBe(false);
    });

    test('rebind between capture and reconnect forces full AUTH (returns false)', async () => {
        const kA = makeKey();
        const kB = makeKey();
        const scope = await SCOPE_PROMISE;
        const sessions = [];
        const registry = {
            keys: [{ keyId: kA.keyId }, { keyId: kB.keyId }],
            defaultKeyId: kA.keyId,
            defaultVersion: 10,
            bindings: { [scope]: { dev1: { keyId: kB.keyId, bindingVersion: 6 } } },
            deviceVersions: { [scope]: { dev1: 6 } },
        };
        const app = makeApp({ invoke: async () => kA.pubkeySsh, registry, sessions });
        // r5 R5-1: the rekey pre-check delegates to the full freshness
        // discipline — the account context must be present and generation-
        // aligned for a scoped snapshot to count as current.
        app._identityAccountCtx = { userId: '42', baseUrl: 'https://omt.example.com' };
        app._identityAccountCtxGen = 0;
        const session = {
            identity: {
                keyId: kA.keyId,
                scope,
                deviceId: 'dev1',
                bindingVersion: 3, // what the session captured (old follower state)
                accountGen: 0,
                pubkeyRaw: kA.pub,
                pubkeySsh: kA.pubkeySsh,
            },
        };
        expect(await app._e2eIdentityMatchesToken(session)).toBe(false);
        // Current world agrees → true without needing the pubkey compare.
        session.identity.keyId = kB.keyId;
        session.identity.bindingVersion = 6;
        expect(await app._e2eIdentityMatchesToken(session)).toBe(true);
        // Logout/re-login invalidates even a version-identical snapshot.
        session.identity.accountGen = 5;
        expect(await app._e2eIdentityMatchesToken(session)).toBe(false);
    });
});

describe('binding-table errors propagate (never swallowed to null)', () => {
    beforeEach(() => { globalThis.window = undefined; });

    test.each([
        ['identity_binding_changed', 'binding_changed'],
        ['identity_context_required', 'context_required'],
        ['identity_key_not_found', 'key_not_found'],
    ])('%s surfaces as IdentityUnlockError(%s)', async (errMsg, reason) => {
        const app = makeApp({
            invoke: async () => { throw new Error(errMsg); },
            registry: undefined, // exercise the real _getIdentityPublicKeySSH path
        });
        await expect(app._getIdentityPublicKeySSH(
            { scope: 's', deviceId: 'd', keyId: null, bindingVersion: 1 }))
            .rejects.toMatchObject({ name: 'IdentityUnlockError', reason });
    });

    test('legacy actionCtx call still takes the legacy path (no keyRef to native)', async () => {
        const k = makeKey();
        let seenParams = null;
        const app = makeApp({
            invoke: async (_cmd, params) => { seenParams = params; return k.pubkeySsh; },
            registry: undefined,
        });
        const out = await app._getIdentityPublicKeySSH({ key: 'unlock_identity_action_connect' });
        expect(out).toBe(k.pubkeySsh);
        expect(seenParams).toEqual({});
    });
});

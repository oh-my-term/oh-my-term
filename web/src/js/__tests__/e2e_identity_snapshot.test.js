// B2-a contract appendix (release/docs/contracts/connection-keys-b2a.md §1.3):
// per-session identity snapshots. SESSION_KEY recipient filtering, resume
// checks and future operation snapshots must read the session's captured
// identity instead of the last-writer-wins global `_userKeyPub`, so
// concurrent sessions established under different keys stay isolated.
//
// The pure helpers are tested behaviorally (extracting the real method
// source — the e2e module isn't importable standalone); the wiring inside
// the async handshake flows is pinned structurally (house style for this
// layer — see e2e_auth_race.test.js for the rationale).

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

const methodFn = (name, params) => {
    const m = e2eSrc.match(new RegExp(name + '\\(' + params + '\\)\\s*\\{([\\s\\S]*?)\\n    \\}'));
    expect(m, `${name} must exist`).not.toBeNull();
    return new Function(params, m[1]);
};
const myPubkeyRaw = methodFn('_e2eMyPubkeyRaw', 'session');
const identityMatchesTokenSrc = e2eSrc.match(
    /_e2eIdentityMatchesToken\(session\)\s*\{([\s\S]*?)\n    \}/);
const identityMatchesToken = new Function(
    'return async function(session) {' + identityMatchesTokenSrc[1] + '}')();
const ed25519RawFromSsh = methodFn('_ed25519RawFromOpenSshPublicKey', 'publicKeySsh');
const connectionPublicKey = methodFn('_connectionPublicKey', 'publicKeySsh');
const constantTimeEqual = methodFn('_constantTimeEqual', 'a, b');
const b64decode = methodFn('_b64decode', 's');

// The SSH parser reaches this._b64decode — bind the real one.
const parseSsh = (s) => ed25519RawFromSsh.call({ _b64decode: (x) => b64decode.call({}, x) }, s);

const bytes = (arr) => new Uint8Array(arr);
const hex = (u8) => Array.from(u8, (b) => b.toString(16).padStart(2, '0')).join('');
const key32 = (seed) => bytes(Array.from({ length: 32 }, (_, i) => (seed + i) & 0xff));

// Build a real `ssh-ed25519 <b64> [comment]` line the way native emits it.
const sshLine = (raw32, comment = 'comment@host') => {
    const alg = new TextEncoder().encode('ssh-ed25519');
    const wire = new Uint8Array(4 + alg.length + 4 + 32);
    const dv = new DataView(wire.buffer);
    dv.setUint32(0, alg.length);
    wire.set(alg, 4);
    dv.setUint32(4 + alg.length, 32);
    wire.set(raw32, 8 + alg.length);
    const b64 = btoa(String.fromCharCode(...wire));
    return `ssh-ed25519 ${b64} ${comment}`;
};

// Fake `this` carrying the real helpers the extracted methods reach for.
const makeSelf = ({ userKeyPub = null, identityJwk = null } = {}) => ({
    _userKeyPub: userKeyPub,
    _identity: identityJwk,
    _ed25519RawFromOpenSshPublicKey: parseSsh,
    _connectionPublicKey: connectionPublicKey,
    _constantTimeEqual: (a, b) => constantTimeEqual.call({}, a, b),
});

describe('B2-a: _e2eMyPubkeyRaw prefers the per-session identity', () => {
    const globalKey = key32(1);
    const sessionKey = key32(0x90);
    const sshA = sshLine(sessionKey);
    const sshArenamed = sshLine(sessionKey, 'renamed@elsewhere');

    it('returns the session snapshot identity when present', async () => {
        const mine = myPubkeyRaw.call(
            makeSelf({ userKeyPub: globalKey }),
            { identity: { keyId: null, pubkeyRaw: sessionKey, pubkeySsh: sshA } });
        expect(hex(mine)).toBe(hex(sessionKey));
    });

    it('falls back to the global key only when the session has NO snapshot', async () => {
        const self = makeSelf({ userKeyPub: globalKey });
        expect(hex(myPubkeyRaw.call(self, { identity: null }))).toBe(hex(globalKey));
        expect(hex(myPubkeyRaw.call(self, undefined))).toBe(hex(globalKey));
    });

    it('a session WITH a snapshot never borrows the global identity', async () => {
        // Review P2-3: snapshot present but raw unusable → parse its SSH
        // form; if that fails too, drop frames (null) instead of quietly
        // switching to the global key.
        const broken = { identity: { keyId: null, pubkeyRaw: bytes([1, 2]), pubkeySsh: null } };
        expect(myPubkeyRaw.call(makeSelf({ userKeyPub: globalKey }), broken)).toBeNull();

        const parseable = { identity: { keyId: null, pubkeyRaw: null, pubkeySsh: sshA } };
        expect(hex(myPubkeyRaw.call(makeSelf({ userKeyPub: globalKey }), parseable)))
            .toBe(hex(sessionKey));
    });

    it('falls through to the browser JWK identity on the legacy path', async () => {
        // unpadded base64url of 32 bytes 0x01..0x20
        const raw = key32(1);
        let b64 = btoa(String.fromCharCode(...raw)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
        const self = makeSelf({ userKeyPub: null, identityJwk: { privateKeyJwk: { x: b64 } } });
        expect(hex(myPubkeyRaw.call(self, undefined))).toBe(hex(raw));
        // legacy (no snapshot) keeps the JWK fallback…
        expect(hex(myPubkeyRaw.call(self, { identity: null }))).toBe(hex(raw));
        // …but a snapshot session must not reach the JWK either.
        const broken = { identity: { keyId: null, pubkeyRaw: bytes([1, 2]), pubkeySsh: null } };
        expect(myPubkeyRaw.call(self, broken)).toBeNull();
    });
});

describe('B2-a: resume guard — token is bound to the issuing identity', () => {
    const keyA = key32(0xa0);
    const keyB = key32(0xb0);

    it('allows resume when the session has no identity snapshot (legacy)', async () => {
        const self = makeSelf({ userKeyPub: keyA });
        expect(await identityMatchesToken.call(self, { identity: null })).toBe(true);
        expect(await identityMatchesToken.call(self, {})).toBe(true);
    });

    it('allows resume when the current identity is unknown (cold cache)', async () => {
        const self = makeSelf({ userKeyPub: null });
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyA } })).toBe(true);
    });

    it('rejects resume after an identity change (reset/import update the global)', async () => {
        // Review P2-1: the guard must not compare against a stale dedicated
        // cache — `_userKeyPub` is the value the next signature would use.
        const self = makeSelf({ userKeyPub: keyB });
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyA } })).toBe(false);
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: null, pubkeySsh: sshLine(keyA) } })).toBe(false);
    });

    it('allows resume when identities match', async () => {
        const self = makeSelf({ userKeyPub: keyA });
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyA } })).toBe(true);
    });

    it('browser delete+recreate is caught via the JWK identity (review round 2)', async () => {
        // _userKeyPub still holds A from the last AUTH; the browser identity
        // is now B — the next signature would use B, so resume must skip.
        const b64B = btoa(String.fromCharCode(...keyB)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
        const self = makeSelf({ userKeyPub: keyA, identityJwk: { privateKeyJwk: { x: b64B } } });
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyA } })).toBe(false);
    });

    it('native mode ignores a stale browser JWK (source selection mirrors signing)', async () => {
        const b64B = btoa(String.fromCharCode(...keyB)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
        const self = makeSelf({ userKeyPub: keyA, identityJwk: { privateKeyJwk: { x: b64B } } });
        self._nativeIdentityBridge = {};
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyA } })).toBe(true);
        expect(await identityMatchesToken.call(self, { identity: { pubkeyRaw: keyB } })).toBe(false);
    });

    it('a comment-only edit is NOT an identity change (review P2-2)', async () => {
        const self = makeSelf({ userKeyPub: keyA });
        expect(await identityMatchesToken.call(
            self, { identity: { pubkeyRaw: null, pubkeySsh: sshLine(keyA, 'renamed@elsewhere') } },
        )).toBe(true);
    });
});

describe('B2-a: handshake wiring (structural)', () => {
    it('the AUTH pending captures the raw identity pubkey', async () => {
        const m = e2eSrc.match(/__e2ePending\[sessionId\]\s*=\s*\{([\s\S]*?)\n        \};/);
        expect(m, 'pending literal must exist').not.toBeNull();
        expect(m[1]).toMatch(/identityPubkeyRaw:\s*userPubkey \? new Uint8Array\(userPubkey\) : null/);
    });

    it('the session entry pins the identity snapshot from the pending', async () => {
        const m = e2eSrc.match(/this\._e2e\[sessionId\]\s*=\s*\{([\s\S]*?)\n        \};/);
        expect(m, 'session entry literal must exist').not.toBeNull();
        expect(m[1]).toMatch(/identity:\s*\(pending\?\.identityPubkeyRaw \|\| pending\?\.identityPubkeySsh\)/);
        // step 3: the registry context (keyId/scope/deviceId/bindingVersion)
        // activates from the pending; keyId stays null until a registry exists.
        expect(m[1]).toMatch(/keyId:\s*pending\?\.identityKey \?\? null/);
        expect(m[1]).toMatch(/identityVersion:\s*0/);
    });

    it('the resume guard no longer uses a dedicated identity cache', async () => {
        // Review P2-1: the stale-cache variant was removed wholesale.
        expect(e2eSrc).not.toMatch(/_e2eCurrentIdentitySsh/);
    });

    it('the SESSION_KEY recipient filter passes the session snapshot', async () => {
        const m = e2eSrc.match(/const mine = this\._e2eMyPubkeyRaw\(([^)]*)\);/);
        expect(m, 'recipient filter call must exist').not.toBeNull();
        expect(m[1].trim()).toBe('session');
    });

    it('an unresolvable snapshot fails visibly, not by silent drops (review round 2)', async () => {
        const m = e2eSrc.match(/const snapshotBroken = Boolean\(session\?\.identity\) && !mine;([\s\S]*?)\n            \}/);
        expect(m, 'visible-failure branch must exist').not.toBeNull();
        expect(m[1]).toMatch(/_e2eOwnsSessionWs\(sessionId, session, ws\)/);
        expect(m[1]).toMatch(/_e2eReject\(sessionId,/);
    });

    it('_e2eTryReconnect consults the resume guard before signing', async () => {
        const m = e2eSrc.match(/_e2eTryReconnect\(sessionId, ws\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_e2eTryReconnect must exist').not.toBeNull();
        const body = m[1];
        const guardIdx = body.indexOf('_e2eIdentityMatchesToken');
        const signIdx = body.indexOf('_signWithIdentity');
        expect(guardIdx).toBeGreaterThan(-1);
        expect(signIdx).toBeGreaterThan(guardIdx);
    });
});

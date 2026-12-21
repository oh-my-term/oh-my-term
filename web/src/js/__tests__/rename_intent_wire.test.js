import { describe, it, expect, beforeAll, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { ed25519 } from '@noble/curves/ed25519';
import * as renameIntent from '../rename_intent.js';

const protoGenSource = readSource('js/proto_gen.js');
const protoSource = readSource('js/proto.js');
const e2eSource = readSource('js/e2e.js');

let app;

function openSshEd25519(rawPubkey) {
    const alg = new TextEncoder().encode('ssh-ed25519');
    const wire = new Uint8Array(4 + alg.length + 4 + rawPubkey.length);
    const view = new DataView(wire.buffer);
    view.setUint32(0, alg.length, false);
    wire.set(alg, 4);
    view.setUint32(4 + alg.length, rawPubkey.length, false);
    wire.set(rawPubkey, 4 + alg.length + 4);
    return `ssh-ed25519 ${Buffer.from(wire).toString('base64')}`;
}

beforeAll(() => {
    globalThis.window = globalThis;
    window.__omtRenameIntent = renameIntent;
    new Function(protoGenSource)();
    globalThis.$root = globalThis.protobuf.roots['default'];

    const source = `
        class Harness {
            ${protoSource}
            ${e2eSource}
        }
        return new Harness();
    `;
    app = new Function(source)();
});

afterEach(() => {
    vi.restoreAllMocks();
});

beforeEach(() => {
    delete app._userKeyPriv;
    delete app._userKeyPub;
    delete app._identity;
});

describe('_buildSignedRenameIntent', () => {
    it('signs with the browser identity key that is deployed to authorized_keys', async () => {
        vi.spyOn(Date, 'now').mockReturnValue(1_778_140_633_000);

        const identityPriv = new Uint8Array(32).fill(0x42);
        const identityPub = ed25519.getPublicKey(identityPriv);
        app._captureDeviceIdentity = async () => null;
        app._getIdentityPublicKeySSH = async () => openSshEd25519(identityPub);
        app._signWithIdentity = async (msg) => ed25519.sign(msg, identityPriv);

        const b64 = await app._buildSignedRenameIntent('session', 'sess-1', 'renamed', 7);
        const bytes = new Uint8Array(Buffer.from(b64, 'base64'));
        const decoded = app._Proto.RenameIntentBody.decode(bytes);

        expect(decoded.scope).toBe('session');
        expect(decoded.scopeId).toBe('sess-1');
        expect(decoded.newValue).toBe('renamed');
        expect(Number(decoded.priorRev)).toBe(7);
        expect(Number(decoded.issuedAt)).toBe(1_778_140_633);
        expect(decoded.userPubkey).toEqual(identityPub);

        const msg = renameIntent.canonicalIntentMessage({
            scope: decoded.scope,
            scope_id: decoded.scopeId,
            field: decoded.field,
            new_value: decoded.newValue,
            prior_rev: BigInt(decoded.priorRev),
            nonce: decoded.nonce,
            issued_at: BigInt(decoded.issuedAt),
        });
        expect(ed25519.verify(decoded.signature, msg, decoded.userPubkey)).toBe(true);
    });
});

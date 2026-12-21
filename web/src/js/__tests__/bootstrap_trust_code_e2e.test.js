import { beforeAll, beforeEach, describe, expect, test, vi } from 'vitest';
import { ed25519 } from '@noble/curves/ed25519';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';
import {
    bootstrapTrustCodeFromPubkey,
    bootstrapTrustCodesEqual,
    bootstrapFingerprintFromCommit,
    validateBootstrapTrustCodeInput,
} from '../tofu_prompt.js';

const here = dirname(fileURLToPath(import.meta.url));
const e2eSource = readFileSync(join(here, '..', 'e2e.js'), 'utf-8');
const i18nSource = readFileSync(join(here, '..', 'i18n.js'), 'utf-8');
const protoSource = readFileSync(join(here, '..', 'proto.js'), 'utf-8');
const protoGenSource = readFileSync(join(here, '..', 'proto_gen.js'), 'utf-8');
const E2ESession = new Function(`
    class E2ESession {
${protoSource}
${e2eSource}
    }
    return E2ESession;
`)();

function bytesToB64(bytes) {
    return Buffer.from(bytes).toString('base64');
}

beforeAll(() => {
    globalThis.window = globalThis;
    new Function(protoGenSource)();
    globalThis.$root = globalThis.protobuf.roots.default;
    globalThis.WebSocket = { OPEN: 1 };
});

beforeEach(() => {
    globalThis.window = {
        __omtTofu: {
            bootstrapTrustCodeFromPubkey,
            bootstrapTrustCodesEqual,
            bootstrapFingerprintFromCommit,
            validateBootstrapTrustCodeInput,
        },
    };
});

describe('_verifyBootstrapTrustCode', () => {
    test('matches the Rust cross-stack vector locally', async () => {
        const pubkey = Uint8Array.from({ length: 32 }, (_, index) => index);
        const session = new E2ESession();
        const result = await session._verifyBootstrapTrustCode(
            bytesToB64(pubkey),
            'fm7na-cs135-vv46e-hfgbq-cg6g94',
        );
        expect(result).toEqual({ ok: true, reason: 'ok' });
    });

    test('rejects an omts-substituted identity key', async () => {
        const intendedPubkey = Uint8Array.from({ length: 32 }, (_, index) => index);
        const attackerPubkey = new Uint8Array(32).fill(0x99);
        const intendedCode = await bootstrapTrustCodeFromPubkey(intendedPubkey);
        const session = new E2ESession();
        const result = await session._verifyBootstrapTrustCode(
            bytesToB64(attackerPubkey),
            intendedCode,
        );
        expect(result).toEqual({ ok: false, reason: 'trust_code_mismatch' });
    });

    test('fails closed when AUTH_REPLY has no raw identity key', async () => {
        const session = new E2ESession();
        const result = await session._verifyBootstrapTrustCode(
            null,
            'FM7NACS135VV46EHFGBQCG6G94',
        );
        expect(result).toEqual({ ok: false, reason: 'identity_key_unavailable' });
    });

    test('rejects malformed user input before hashing', async () => {
        const session = new E2ESession();
        const result = await session._verifyBootstrapTrustCode(
            bytesToB64(new Uint8Array(32)),
            'too-short',
        );
        expect(result).toEqual({ ok: false, reason: 'bad_trust_code_format' });
    });

    test('the identity-code compatibility verifier still rejects a 16-hex commit', async () => {
        const session = new E2ESession();
        const result = await session._verifyBootstrapTrustCode(
            bytesToB64(new Uint8Array(32)),
            '0123456789abcdef',
        );
        expect(result).toEqual({ ok: false, reason: 'bad_trust_code_format' });
    });

});

describe('bootstrap commit verification', () => {
    test('current omtc fingerprint matches omta local pubkey + commit result', async () => {
        const pubkey = ed25519.getPublicKey(new Uint8Array(32).fill(0x22));
        const commit = '0123456789abcdef';
        const fingerprint = await bootstrapFingerprintFromCommit(pubkey, commit);
        const session = new E2ESession();

        await expect(session._verifyBootstrapCommit(
            'dev-current',
            bytesToB64(pubkey),
            commit,
            fingerprint,
        )).resolves.toEqual({ ok: true, reason: 'ok' });

        await expect(session._verifyBootstrapCommit(
            'dev-current',
            bytesToB64(pubkey),
            'ffffffffffffffff',
            fingerprint,
        )).resolves.toEqual({ ok: false, reason: 'commit_mismatch' });
    });

    test('rejects the real commit when omts substitutes another public key', async () => {
        const realPubkey = ed25519.getPublicKey(new Uint8Array(32).fill(0x22));
        const attackerPubkey = ed25519.getPublicKey(new Uint8Array(32).fill(0x33));
        const commit = '0123456789abcdef';
        const realFingerprint = await bootstrapFingerprintFromCommit(realPubkey, commit);
        const session = new E2ESession();

        await expect(session._verifyBootstrapCommit(
            'dev-current',
            bytesToB64(attackerPubkey),
            commit,
            realFingerprint,
        )).resolves.toEqual({ ok: false, reason: 'commit_mismatch' });
    });

    test('missing fingerprint fails closed with the upgrade message (issue #178 / R7)', async () => {
        // AUTH_REPLY without bootstrapFingerprint = an omtc older than the
        // proof field. The plaintext type 32/33 attestation fallback is gone;
        // first pairing must refuse instead of downgrading the proof.
        const pubkey = ed25519.getPublicKey(new Uint8Array(32).fill(0x11));
        const session = new E2ESession();
        const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
        session.sessions = [{ id: 'sid-legacy', device_id: 'dev-legacy' }];
        session.terminals = { 'sid-legacy': { ws } };

        await expect(session._verifyBootstrapCommit(
            'dev-legacy',
            bytesToB64(pubkey),
            '0123456789abcdef',
        )).resolves.toEqual({ ok: false, reason: 'omtc_upgrade_required' });

        // Fail-closed must be local: no attestation roundtrip on the wire.
        expect(ws.send).not.toHaveBeenCalled();
    });

    test('the transport no longer exempts legacy type 32 from the E2E encryption gate', () => {
        const session = new E2ESession();
        const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
        const sent = session._sendFrame(ws, { sid: 'sid-legacy', type: 32 }, new Uint8Array(18));
        expect(sent).toBe(false);
        expect(ws.send).not.toHaveBeenCalled();
    });

    test('the upgrade reason is wired to an i18n message for the TOFU modal', () => {
        // Reflection pin: _verifyBootstrapCommit's new reason must reach the
        // user as translated copy, not the generic unknown-reason fallback.
        // The copy stays neutral about the cause: an empty proof is also what
        // a current omtc sends before `omtc init --bootstrap-only` has ever
        // run, so blaming an old omtc outright misleads (2026-09-09 rig finding).
        expect(e2eSource).toContain("omtc_upgrade_required: this.t('tofu_reason_omtc_upgrade_required')");
        expect(i18nSource).toContain('tofu_reason_omtc_upgrade_required');
        expect(i18nSource).toContain('设备未提供验证锚点');
    });
});

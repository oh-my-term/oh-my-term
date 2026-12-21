// Browser-side verify of AUTH_REPLY ecdh_signature (issue #53, Task 4).
//
// The canonical message layout and committed cross-stack vector live in
// crates/omt-common/src/proto.rs::canonical_auth_reply_message. This test
// file pins the browser helpers against the SAME hex vector + signature
// that the Rust side commits to — any drift (domain string, length prefix
// width, field order) surfaces here as a mismatch.
//
// Harness pattern mirrors bootstrap_trust_code_e2e.test.js: read e2e.js source
// as a class-body fragment, wrap it in `class E2ESession { ... }`, and stub
// _e2eGetEd25519 with the locally-installed @noble/curves/ed25519 (the
// same module esm.sh serves at runtime).

import { describe, test, expect, beforeEach } from 'vitest';
import { ed25519 } from '@noble/curves/ed25519';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSource = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const p384Vector = JSON.parse(readFileSync(join(__dirname, '../../../..',
    'crates', 'omt-common', 'src', 'identity_signature_test_vector.json'), 'utf-8'));

// e2e.js is a class-body fragment; wrap into a class to instantiate.
const E2ESession = new Function(`
    class E2ESession {
${e2eSource}
    }
    return E2ESession;
`)();

function hexToBytes(hex) {
    return Uint8Array.from(hex.match(/.{2}/g).map((h) => parseInt(h, 16)));
}
function bytesToHex(b) {
    return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
}

// Stub localStorage with an in-memory Map — vitest's default env is node,
// which has no DOM storage. We only need getItem/setItem for _knownHostsLoad.
// Tests that need a specific entry override _knownHostsLoad directly.
function installLocalStorage() {
    const store = new Map();
    globalThis.localStorage = {
        getItem: (k) => (store.has(k) ? store.get(k) : null),
        setItem: (k, v) => { store.set(k, String(v)); },
        removeItem: (k) => { store.delete(k); },
        clear: () => { store.clear(); },
    };
    return store;
}

// Cross-stack canonical vector pinned by crates/omt-common/src/proto.rs:
//   seed        = [0x42; 32]
//   sid         = "omt-cross-vector"
//   browser_ecdh = [0xAA; 32]
//   omtc_ecdh   = [0xBB; 32]
//   token        = 01 02 03 04 05 06 07 08
const CROSS_SID = 'omt-cross-vector';
const CROSS_BROWSER_ECDH = new Uint8Array(32).fill(0xAA);
const CROSS_OMTC_ECDH = new Uint8Array(32).fill(0xBB);
const CROSS_TOKEN = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
const CROSS_CANONICAL_HEX =
    '6f6d742d76332d617574682d7265706c792d763100106f6d742d63726f73732d766563746f72' +
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' +
    'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' +
    '00080102030405060708';
const CROSS_SIG_HEX =
    '16a7b64e4c16d78371d56fc8afd7299f8e5036855174be520c2ab43b034c8327' +
    'e8889bd512bb15ef5d7ee1a30a9a5ca01c9c82728fa64ad2d4a3cbe95aa55d04';
const CROSS_SEED = new Uint8Array(32).fill(0x42);

function buildSession() {
    const s = new E2ESession();
    s._e2eGetEd25519 = async () => ed25519;
    return s;
}

describe('P-384 identity signature interoperability', () => {
    const algorithm = 'ecdsa-p384-sha384';
    const publicKey = hexToBytes(p384Vector.public_key);
    const message = hexToBytes(p384Vector.message);
    const rustSignature = hexToBytes(p384Vector.rustcrypto_signature);

    test('WebCrypto verifies the RustCrypto signature', async () => {
        const session = buildSession();
        expect(await session._e2eVerifyIdentitySignature(
            algorithm, publicKey, message, rustSignature,
        )).toBe(true);
    });

    test('rejects wrong algorithm, invalid point, DER, zero scalars and changed payload', async () => {
        const session = buildSession();
        const invalidPoint = new Uint8Array(97).fill(0xff);
        invalidPoint[0] = 0x04;
        const changedMessage = message.slice();
        changedMessage[0] ^= 1;
        const cases = [
            ['ed25519', publicKey, message, rustSignature],
            [algorithm, invalidPoint, message, rustSignature],
            [algorithm, publicKey, message, hexToBytes(p384Vector.der_signature)],
            [algorithm, publicKey, message, new Uint8Array(96)],
            [algorithm, publicKey, changedMessage, rustSignature],
        ];
        for (const args of cases) {
            expect(await session._e2eVerifyIdentitySignature(...args)).toBe(false);
        }
    });
});

describe('_canonicalAuthReplyMessage (byte-exact mirror of Rust)', () => {
    test('canonical_matches_rust_vector', () => {
        const s = buildSession();
        const msg = s._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        expect(msg).toBeInstanceOf(Uint8Array);
        expect(bytesToHex(msg)).toBe(CROSS_CANONICAL_HEX);
    });
});

describe('_u8 helper', () => {
    test('u8_helper_normalizes_array_input', () => {
        const s = buildSession();
        const fromArray = s._u8([1, 2, 3]);
        expect(fromArray).toBeInstanceOf(Uint8Array);
        expect(Array.from(fromArray)).toEqual([1, 2, 3]);

        const fromNull = s._u8(null);
        expect(fromNull).toBeInstanceOf(Uint8Array);
        expect(fromNull.length).toBe(0);

        const fromUndef = s._u8(undefined);
        expect(fromUndef).toBeInstanceOf(Uint8Array);
        expect(fromUndef.length).toBe(0);

        const src = new Uint8Array([1, 2, 3]);
        expect(s._u8(src)).toBe(src); // identity
    });
});

describe('_ed25519SshFingerprint (SSH SHA256 format)', () => {
    test('fingerprint_helper_matches_ssh_format', async () => {
        const s = buildSession();
        const raw = new Uint8Array(32).fill(0x42);
        const fp = await s._ed25519SshFingerprint(raw);
        expect(typeof fp).toBe('string');
        expect(fp.startsWith('SHA256:')).toBe(true);
        // 32-byte SHA-256 digest → 43 chars base64 no-pad.
        const b64 = fp.slice('SHA256:'.length);
        expect(b64.length).toBe(43);

        // Compute expected digest independently to pin the SSH wire layout:
        //   string "ssh-ed25519" (4B len + 11B ASCII)
        //   string <32 raw bytes> (4B len + 32B)
        const wire = new Uint8Array(4 + 11 + 4 + 32);
        wire[3] = 11;
        wire.set(new TextEncoder().encode('ssh-ed25519'), 4);
        wire[18] = 32;
        wire.set(raw, 19);
        const digest = new Uint8Array(
            await crypto.subtle.digest('SHA-256', wire),
        );
        const bin = Array.from(digest, (b) => String.fromCharCode(b)).join('');
        const expected = `SHA256:${btoa(bin).replace(/=+$/, '')}`;
        expect(fp).toBe(expected);
    });

    test('rejects non-32-byte input', async () => {
        const s = buildSession();
        await expect(s._ed25519SshFingerprint(new Uint8Array(31))).rejects.toThrow(RangeError);
    });
});

describe('_verifyAuthReplySignature', () => {
    const DEVICE_ID = 'dev-abc';
    let session;
    let validFp;

    beforeEach(async () => {
        installLocalStorage();
        session = buildSession();
        // Fingerprint matches noble's public key derived from CROSS_SEED.
        const pub = ed25519.getPublicKey(CROSS_SEED);
        validFp = await session._ed25519SshFingerprint(pub);
    });

    test('verify_accepts_well_formed_reply', async () => {
        // Pin noble's signature against Rust's committed vector first.
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        expect(bytesToHex(sig)).toBe(CROSS_SIG_HEX);

        const pub = ed25519.getPublicKey(CROSS_SEED);
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('ok');
    });

    test('verify_rejects_mismatched_fingerprint', async () => {
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        const pub = ed25519.getPublicKey(CROSS_SEED);
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: 'SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('verify_rejects_bad_signature', async () => {
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        sig[0] ^= 0xff; // flip a byte
        const pub = ed25519.getPublicKey(CROSS_SEED);
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('verify_rejects_missing_pubkey_raw', async () => {
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);

        const r1 = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: null,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r1).toBe('reject');

        const r2 = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: new Uint8Array(31),
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r2).toBe('reject');
    });

    test('verify_reports_rotated_when_pinned_pubkey_differs_but_signature_valid', async () => {
        // Pinned pubkey_raw_b64 is DIFFERENT bytes, but the reply signature is
        // valid under the presented key: this is a device whose identity
        // changed legitimately. Expect 'rotated' — the caller routes it into
        // the gated rotation ceremony instead of a dead-end reject.
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        const pub = ed25519.getPublicKey(CROSS_SEED);

        const otherPub = new Uint8Array(32).fill(0x99);
        const bin = Array.from(otherPub, (b) => String.fromCharCode(b)).join('');
        const pinnedB64 = btoa(bin);

        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: pinnedB64 },
        });

        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('rotated');
    });

    test('verify_rejects_when_pinned_pubkey_differs_and_signature_invalid', async () => {
        // A different key with an INVALID signature is still impersonation —
        // rotation only ever applies to a validly-signed reply.
        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: btoa('x'.repeat(32)) },
        });
        const badSig = new Uint8Array(64).fill(0x42);
        const pub = ed25519.getPublicKey(CROSS_SEED);
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: badSig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('verify_returns_ok_when_pinned_pubkey_matches', async () => {
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        const pub = ed25519.getPublicKey(CROSS_SEED);
        const bin = Array.from(pub, (b) => String.fromCharCode(b)).join('');

        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: btoa(bin) },
        });
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('ok');
    });

    test('verify_rejects_unparsable_pin (store poisoning fails closed)', async () => {
        const msg = session._canonicalAuthReplyMessage(
            CROSS_SID, CROSS_BROWSER_ECDH, CROSS_OMTC_ECDH, CROSS_TOKEN,
        );
        const sig = ed25519.sign(msg, CROSS_SEED);
        const pub = ed25519.getPublicKey(CROSS_SEED);

        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: '!!!not-base64!!!' },
        });
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: sig,
            pubkeyRaw: pub,
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('unsigned_rejected_when_no_prior_pin (strict mode P2)', async () => {
        // Strict mode (#54): unsigned reply is always rejected, even when
        // there is no prior pin. Replaces the former 'legacy_accept_when_no_prior_pin'.
        session._knownHostsLoad = () => ({});
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: new Uint8Array(0),
            pubkeyRaw: new Uint8Array(32),
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('legacy_reject_when_prior_pin_exists', async () => {
        // Once we've pinned pubkey_raw_b64 for this device, an empty
        // ecdh_signature is a downgrade attack — reject (spec §4.2).
        const someB64 = btoa('x'.repeat(32));
        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: someB64 },
        });
        const r = await session._verifyAuthReplySignature({
            sid: CROSS_SID,
            browserEcdh: CROSS_BROWSER_ECDH,
            omtcEcdh: CROSS_OMTC_ECDH,
            ecdhSignature: new Uint8Array(0),
            pubkeyRaw: new Uint8Array(32),
            fingerprint: validFp,
            reconnectToken: CROSS_TOKEN,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });
});

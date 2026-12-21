import { describe, it, expect, beforeAll, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import {
    buildAuthorizePubkeyQrPayload,
    buildAuthorizePubkeyIntent,
    canonicalAuthorizePubkeyMessage,
    canonicalizeAuthorizePubkey,
    boxDownscaleImageData,
    decodeQrFromImageData,
    parseAuthorizePubkeyPayload,
    renderAuthorizePubkeyQrSvg,
    sshFingerprint,
} from '../authorize_pubkey.js';

const protoGenSource = readSource('js/proto_gen.js');

const ZERO_KEY_BODY = 'AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
const ZERO_KEY = `ssh-ed25519 ${ZERO_KEY_BODY}`;
const ZERO_KEY_FP = 'SHA256:kmYcvdi2GkPeWxB6XLjrZB8JHsy2Hm8luHMFp9GMvqk';

let proto;

function b64ToBytes(s) {
    return new Uint8Array(Buffer.from(s, 'base64'));
}

beforeAll(() => {
    globalThis.window = globalThis;
    new Function(protoGenSource)();
    globalThis.$root = globalThis.protobuf.roots.default;
    proto = globalThis.$root.omt.v3;
});

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    delete globalThis.__omtJsQR;
    delete globalThis.__omtQRCode;
});

describe('canonicalizeAuthorizePubkey', () => {
    it('canonicalizes whitespace and strips comments', () => {
        expect(canonicalizeAuthorizePubkey(` \t${ZERO_KEY} phone key  \n`)).toBe(ZERO_KEY);
        expect(canonicalizeAuthorizePubkey(`ssh-ed25519\t${ZERO_KEY_BODY}\tcomment`)).toBe(ZERO_KEY);
    });

    it('rejects authorized_keys options before ssh-ed25519', () => {
        expect(() =>
            canonicalizeAuthorizePubkey(`from="127.0.0.1" ${ZERO_KEY}`)
        ).toThrow(/options/i);
    });

    it('rejects malformed or non-ed25519 public keys', () => {
        expect(() => canonicalizeAuthorizePubkey('ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ==')).toThrow(/ssh-ed25519/i);
        expect(() => canonicalizeAuthorizePubkey('ssh-ed25519 not-base64')).toThrow(/public key|base64/i);
    });
});

describe('sshFingerprint and parseAuthorizePubkeyPayload', () => {
    it('computes OpenSSH SHA256 fingerprint over the public key wire blob', () => {
        expect(sshFingerprint(ZERO_KEY)).toBe(ZERO_KEY_FP);
    });

    it('parses a plain key line and preserves the comment', () => {
        expect(parseAuthorizePubkeyPayload(`${ZERO_KEY} laptop`)).toEqual({
            targetPubkey: `${ZERO_KEY} laptop`,
            fingerprint: ZERO_KEY_FP,
        });
    });

    it('parses JSON QR payload and verifies embedded fingerprint', () => {
        const parsed = parseAuthorizePubkeyPayload(JSON.stringify({
            public_key: `${ZERO_KEY} laptop`,
            fingerprint: ZERO_KEY_FP,
        }));
        expect(parsed).toEqual({
            targetPubkey: `${ZERO_KEY} laptop`,
            fingerprint: ZERO_KEY_FP,
        });
    });

    it('accepts publicKey camelCase JSON payloads', () => {
        const parsed = parseAuthorizePubkeyPayload(JSON.stringify({
            publicKey: `${ZERO_KEY} laptop`,
        }));
        expect(parsed.targetPubkey).toBe(`${ZERO_KEY} laptop`);
        expect(parsed.fingerprint).toBe(ZERO_KEY_FP);
    });

    it('rejects QR fingerprint mismatch', () => {
        expect(() =>
            parseAuthorizePubkeyPayload(JSON.stringify({
                public_key: ZERO_KEY,
                fingerprint: 'SHA256:not-the-right-key',
            }))
        ).toThrow(/fingerprint/i);
    });

    it('rejects an explicitly empty claimed QR fingerprint', () => {
        expect(() =>
            parseAuthorizePubkeyPayload(JSON.stringify({
                public_key: ZERO_KEY,
                fingerprint: '',
            }))
        ).toThrow(/fingerprint/i);
    });
});

describe('authorize pubkey QR payload/render helpers', () => {
    it('builds a JSON QR payload that round-trips through the scanner parser', () => {
        const payload = buildAuthorizePubkeyQrPayload(`${ZERO_KEY} phone browser`);
        const parsedJson = JSON.parse(payload);

        expect(parsedJson).toEqual({
            public_key: `${ZERO_KEY} phone browser`,
            fingerprint: ZERO_KEY_FP,
        });
        expect(parseAuthorizePubkeyPayload(payload)).toEqual({
            targetPubkey: `${ZERO_KEY} phone browser`,
            fingerprint: ZERO_KEY_FP,
        });
    });

    it('renders a QR SVG through the vendored qrcode-generator global', () => {
        const qr = {
            addData: vi.fn(),
            make: vi.fn(),
            createSvgTag: vi.fn((cellSize, margin) => `<svg data-cell="${cellSize}" data-margin="${margin}"></svg>`),
        };
        globalThis.__omtQRCode = vi.fn(() => qr);

        const svg = renderAuthorizePubkeyQrSvg(`${ZERO_KEY} phone browser`, { cellSize: 6, margin: 1 });

        expect(globalThis.__omtQRCode).toHaveBeenCalledWith(0, 'M');
        expect(qr.addData).toHaveBeenCalledWith(buildAuthorizePubkeyQrPayload(`${ZERO_KEY} phone browser`));
        expect(qr.make).toHaveBeenCalled();
        expect(qr.createSvgTag).toHaveBeenCalledWith(6, 1);
        expect(svg).toBe('<svg data-cell="6" data-margin="1"></svg>');
    });

    it('errors clearly when the QR generator vendor is unavailable', () => {
        expect(() => renderAuthorizePubkeyQrSvg(ZERO_KEY)).toThrow(/QR generator/i);
    });
});

describe('canonicalAuthorizePubkeyMessage', () => {
    it('matches the Rust authorize-pubkey canonical byte layout', () => {
        const nonce = new Uint8Array(16).fill(0x42);
        const msg = canonicalAuthorizePubkeyMessage({
            deviceId: 'dev-1',
            targetPubkey: `${ZERO_KEY} laptop`,
            nonce,
            issuedAt: 1_778_140_633,
        });

        const tag = new TextEncoder().encode('omt-v3-authorize-pubkey\0');
        let off = 0;
        expect(msg.slice(off, off + tag.length)).toEqual(tag);
        off += tag.length;

        expect((msg[off] << 8) | msg[off + 1]).toBe(5);
        off += 2;
        expect(new TextDecoder().decode(msg.slice(off, off + 5))).toBe('dev-1');
        off += 5;

        expect((msg[off] << 8) | msg[off + 1]).toBe(ZERO_KEY.length);
        off += 2;
        expect(new TextDecoder().decode(msg.slice(off, off + ZERO_KEY.length))).toBe(ZERO_KEY);
        off += ZERO_KEY.length;

        expect(msg.slice(off, off + 16)).toEqual(nonce);
        off += 16;
        expect(Buffer.from(msg.slice(off, off + 8)).toString('hex')).toBe('0000000069fc45d9');
        off += 8;
        expect(off).toBe(msg.length);
    });
});

describe('buildAuthorizePubkeyIntent', () => {
    it('builds a signed protobuf intent with raw browser identity pubkey and 64-byte signature', async () => {
        const nonce = new Uint8Array(16).fill(0x7a);
        const identityPubkeyRaw = new Uint8Array(32).fill(0x02);
        const signature = new Uint8Array(64).fill(0x03);
        vi.spyOn(Date, 'now').mockReturnValue(1_778_140_633_000);
        vi.stubGlobal('crypto', {
            getRandomValues(out) {
                out.set(nonce);
                return out;
            },
        });

        let signedMessage;
        const intentB64 = await buildAuthorizePubkeyIntent({
            proto,
            deviceId: 'dev-1',
            targetPubkey: `${ZERO_KEY} laptop`,
            identityPubkeyRaw,
            signWithIdentity(message) {
                signedMessage = message;
                return signature;
            },
        });

        const intent = proto.AuthorizePubkeyIntentBody.decode(b64ToBytes(intentB64));
        expect(intent.deviceId).toBe('dev-1');
        expect(intent.targetPubkey).toBe(`${ZERO_KEY} laptop`);
        expect(intent.nonce).toEqual(nonce);
        expect(intent.issuedAt).toBe(1_778_140_633);
        expect(intent.userPubkey).toEqual(identityPubkeyRaw);
        expect(intent.signature).toEqual(signature);
        expect(signedMessage).toEqual(canonicalAuthorizePubkeyMessage({
            deviceId: 'dev-1',
            targetPubkey: ZERO_KEY,
            nonce,
            issuedAt: 1_778_140_633,
        }));
    });

    it('rejects malformed public keys and signatures of the wrong length', async () => {
        await expect(buildAuthorizePubkeyIntent({
            proto,
            deviceId: 'dev-1',
            targetPubkey: ZERO_KEY,
            identityPubkeyRaw: new Uint8Array(31),
            signWithIdentity: () => new Uint8Array(64),
        })).rejects.toThrow(/identityPubkeyRaw/);

        await expect(buildAuthorizePubkeyIntent({
            proto,
            deviceId: 'dev-1',
            targetPubkey: ZERO_KEY,
            identityPubkeyRaw: new Uint8Array(32),
            signWithIdentity: () => new Uint8Array(63),
        })).rejects.toThrow(/signature length/i);
    });
});

describe('decodeQrFromImageData', () => {
    it('uses the vendored jsQR global and returns QR data', () => {
        const imageData = { data: new Uint8ClampedArray(4), width: 1, height: 1 };
        const jsQR = vi.fn(() => ({ data: ZERO_KEY }));
        globalThis.__omtJsQR = { default: jsQR };

        expect(decodeQrFromImageData(imageData)).toBe(ZERO_KEY);
        expect(jsQR).toHaveBeenCalledWith(imageData.data, 1, 1);
    });

    it('errors when jsQR is unavailable or no QR is found', () => {
        const imageData = { data: new Uint8ClampedArray(4), width: 1, height: 1 };
        expect(() => decodeQrFromImageData(imageData)).toThrow(/jsQR/i);
        globalThis.__omtJsQR = () => null;
        expect(() => decodeQrFromImageData(imageData)).toThrow(/QR/i);
    });

    it('decodes small images without any downscale retries', () => {
        const imageData = { data: new Uint8ClampedArray(64 * 48 * 4), width: 64, height: 48 };
        const jsQR = vi.fn(() => ({ data: ZERO_KEY }));
        globalThis.__omtJsQR = { default: jsQR };

        expect(decodeQrFromImageData(imageData)).toBe(ZERO_KEY);
        expect(jsQR).toHaveBeenCalledTimes(1);
        expect(jsQR.mock.calls[0][1]).toBe(64);
        expect(jsQR.mock.calls[0][2]).toBe(48);
    });

    it('retries with box-downscaled copies when the full-size decode fails', () => {
        const imageData = { data: new Uint8ClampedArray(1025 * 2 * 4), width: 1025, height: 2 };
        const jsQR = vi.fn()
            .mockReturnValueOnce(null)
            .mockReturnValueOnce(null)
            .mockReturnValueOnce({ data: ZERO_KEY });
        globalThis.__omtJsQR = { default: jsQR };

        expect(decodeQrFromImageData(imageData)).toBe(ZERO_KEY);
        expect(jsQR.mock.calls.map(call => [call[1], call[2]])).toEqual([
            [1025, 2],   // original size
            [1024, 2],   // retry long edge 1024
            [768, 1],    // retry long edge 768
        ]);
        expect(jsQR.mock.calls[1][0]).not.toBe(imageData.data);
        expect(jsQR.mock.calls[1][0].length).toBe(1024 * 2 * 4);
    });

    it('walks every retry step before giving up on large images', () => {
        const imageData = { data: new Uint8ClampedArray(1025 * 2 * 4), width: 1025, height: 2 };
        const jsQR = vi.fn(() => null);
        globalThis.__omtJsQR = { default: jsQR };

        expect(() => decodeQrFromImageData(imageData)).toThrow(/No QR code found/);
        expect(jsQR.mock.calls.map(call => [call[1], call[2]])).toEqual([
            [1025, 2],
            [1024, 2],
            [768, 1],
            [512, 1],
        ]);
    });

    it('does not retry above the image size (edge exactly at a retry step)', () => {
        const imageData = { data: new Uint8ClampedArray(1024 * 2 * 4), width: 1024, height: 2 };
        const jsQR = vi.fn(() => null);
        globalThis.__omtJsQR = { default: jsQR };

        expect(() => decodeQrFromImageData(imageData)).toThrow(/No QR code found/);
        expect(jsQR.mock.calls.map(call => [call[1], call[2]])).toEqual([
            [1024, 2],
            [768, 2],
            [512, 1],
        ]);
    });
});

describe('boxDownscaleImageData', () => {
    it('averages each source block into the destination pixel', () => {
        // 4x4 image, r = 10*x, g = 10*y, b = 0, a = 255
        const src = new Uint8ClampedArray(4 * 4 * 4);
        for (let y = 0; y < 4; y++) {
            for (let x = 0; x < 4; x++) {
                const i = (y * 4 + x) * 4;
                src[i] = 10 * x;
                src[i + 1] = 10 * y;
                src[i + 2] = 0;
                src[i + 3] = 255;
            }
        }
        const out = boxDownscaleImageData({ data: src, width: 4, height: 4 }, 2);
        expect(out.width).toBe(2);
        expect(out.height).toBe(2);
        // dst pixel (0,0) averages source x=0..1, y=0..1: r=(0+10+0+10)/4, g=(0+0+10+10)/4
        expect(Array.from(out.data.slice(0, 4))).toEqual([5, 5, 0, 255]);
        expect(Array.from(out.data.slice(4, 8))).toEqual([25, 5, 0, 255]);
        expect(Array.from(out.data.slice(8, 12))).toEqual([5, 25, 0, 255]);
        expect(Array.from(out.data.slice(12, 16))).toEqual([25, 25, 0, 255]);
    });

    it('returns the input untouched when no downscale is needed', () => {
        const imageData = { data: new Uint8ClampedArray(16), width: 2, height: 2 };
        expect(boxDownscaleImageData(imageData, 4)).toBe(imageData);
    });

    it('keeps at least one pixel for extreme aspect ratios', () => {
        const imageData = { data: new Uint8ClampedArray(2000 * 4), width: 2000, height: 1 };
        for (let x = 0; x < 2000; x++) imageData.data[x * 4] = x % 100;
        const out = boxDownscaleImageData(imageData, 500);
        expect(out.width).toBe(500);
        expect(out.height).toBe(1);
        // first dst pixel averages source x=0..3 -> r = (0+1+2+3)/4 = 1.5
        // (Uint8ClampedArray rounds half up on store)
        expect(out.data[0]).toBe(2);
        expect(out.data[1]).toBe(0);
        expect(out.data[3]).toBe(0);
    });
});

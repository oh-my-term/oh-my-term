const DOMAIN_TAG = new TextEncoder().encode('omt-v3-authorize-pubkey\0');
const DEVICE_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
const NONCE_LEN = 16;
const RAW_PUBKEY_LEN = 32;
const SIGNATURE_LEN = 64;
const SSH_ED25519 = 'ssh-ed25519';
const SSH_P384 = 'ecdsa-sha2-nistp384';
const KEY_TYPES = [SSH_ED25519, SSH_P384];

const SHA256_K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

const BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;

function _asUint8Array(value, name) {
    if (value instanceof Uint8Array) return value;
    if (Array.isArray(value)) return new Uint8Array(value);
    throw new Error(`${name} must be Uint8Array`);
}

function _bytesToBase64(bytes) {
    if (typeof Buffer !== 'undefined') {
        return Buffer.from(bytes).toString('base64');
    }
    let binary = '';
    for (const b of bytes) binary += String.fromCharCode(b);
    return btoa(binary);
}

function _base64ToBytes(s) {
    if (typeof s !== 'string') throw new Error('base64 input must be a string');
    const compact = s.trim();
    if (compact.length % 4 === 1 || !BASE64_RE.test(compact)) {
        throw new Error('invalid base64 public key body');
    }
    const padded = compact.padEnd(Math.ceil(compact.length / 4) * 4, '=');
    if (typeof Buffer !== 'undefined') {
        return new Uint8Array(Buffer.from(padded, 'base64'));
    }
    const binary = atob(padded);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
    return out;
}

function _readU32BE(bytes, pos) {
    if (bytes.length - pos < 4) throw new Error('truncated string length');
    return (
        (bytes[pos] * 0x1000000) +
        ((bytes[pos + 1] << 16) | (bytes[pos + 2] << 8) | bytes[pos + 3])
    ) >>> 0;
}

function _readSshString(bytes, state) {
    const len = _readU32BE(bytes, state.pos);
    state.pos += 4;
    if (bytes.length - state.pos < len) throw new Error('truncated string body');
    const out = bytes.slice(state.pos, state.pos + len);
    state.pos += len;
    return out;
}

function _decodeAndValidateBlob(encoded, algorithm) {
    let decoded;
    try {
        decoded = _base64ToBytes(encoded);
    } catch (e) {
        throw new Error(`failed to parse public key: ${e.message}`);
    }

    const state = { pos: 0 };
    let keyType;
    let rawPubkey;
    try {
        keyType = new TextDecoder().decode(_readSshString(decoded, state));
        if (keyType === SSH_P384 && new TextDecoder().decode(_readSshString(decoded, state)) !== 'nistp384') {
            throw new Error('incorrect P-384 curve name');
        }
        rawPubkey = _readSshString(decoded, state);
    } catch (e) {
        throw new Error(`failed to parse public key: ${e.message}`);
    }
    if (keyType !== algorithm || !KEY_TYPES.includes(keyType)) throw new Error('public key algorithm mismatch');
    if (keyType === SSH_P384 && (rawPubkey.length !== 97 || rawPubkey[0] !== 4)) throw new Error('invalid P-384 point encoding');
    if (keyType === SSH_ED25519 && rawPubkey.length !== RAW_PUBKEY_LEN) {
        throw new Error(`failed to parse public key: ed25519 key length ${rawPubkey.length} != ${RAW_PUBKEY_LEN}`);
    }
    if (state.pos !== decoded.length) {
        throw new Error('failed to parse public key: trailing key data');
    }
    return decoded;
}

function _u16BE(n) {
    return new Uint8Array([(n >> 8) & 0xff, n & 0xff]);
}

function _i64BE(n) {
    const out = new Uint8Array(8);
    let v = BigInt.asUintN(64, typeof n === 'bigint' ? n : BigInt(n));
    for (let i = 7; i >= 0; i--) {
        out[i] = Number(v & 0xffn);
        v >>= 8n;
    }
    return out;
}

function _concat(...chunks) {
    let len = 0;
    for (const c of chunks) len += c.length;
    const out = new Uint8Array(len);
    let off = 0;
    for (const c of chunks) {
        out.set(c, off);
        off += c.length;
    }
    return out;
}

function _rotr(x, n) {
    return (x >>> n) | (x << (32 - n));
}

function _sha256(bytes) {
    const bitLen = BigInt(bytes.length) * 8n;
    const paddedLen = (((bytes.length + 9 + 63) >> 6) << 6);
    const data = new Uint8Array(paddedLen);
    data.set(bytes);
    data[bytes.length] = 0x80;
    let len = bitLen;
    for (let i = paddedLen - 1; i >= paddedLen - 8; i--) {
        data[i] = Number(len & 0xffn);
        len >>= 8n;
    }

    let h0 = 0x6a09e667;
    let h1 = 0xbb67ae85;
    let h2 = 0x3c6ef372;
    let h3 = 0xa54ff53a;
    let h4 = 0x510e527f;
    let h5 = 0x9b05688c;
    let h6 = 0x1f83d9ab;
    let h7 = 0x5be0cd19;
    const w = new Uint32Array(64);

    for (let offset = 0; offset < data.length; offset += 64) {
        for (let i = 0; i < 16; i++) {
            const p = offset + i * 4;
            w[i] = (
                (data[p] * 0x1000000) +
                ((data[p + 1] << 16) | (data[p + 2] << 8) | data[p + 3])
            ) >>> 0;
        }
        for (let i = 16; i < 64; i++) {
            const s0 = (_rotr(w[i - 15], 7) ^ _rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3)) >>> 0;
            const s1 = (_rotr(w[i - 2], 17) ^ _rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10)) >>> 0;
            w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
        }

        let a = h0;
        let b = h1;
        let c = h2;
        let d = h3;
        let e = h4;
        let f = h5;
        let g = h6;
        let h = h7;
        for (let i = 0; i < 64; i++) {
            const s1 = (_rotr(e, 6) ^ _rotr(e, 11) ^ _rotr(e, 25)) >>> 0;
            const ch = ((e & f) ^ (~e & g)) >>> 0;
            const temp1 = (h + s1 + ch + SHA256_K[i] + w[i]) >>> 0;
            const s0 = (_rotr(a, 2) ^ _rotr(a, 13) ^ _rotr(a, 22)) >>> 0;
            const maj = ((a & b) ^ (a & c) ^ (b & c)) >>> 0;
            const temp2 = (s0 + maj) >>> 0;
            h = g;
            g = f;
            f = e;
            e = (d + temp1) >>> 0;
            d = c;
            c = b;
            b = a;
            a = (temp1 + temp2) >>> 0;
        }

        h0 = (h0 + a) >>> 0;
        h1 = (h1 + b) >>> 0;
        h2 = (h2 + c) >>> 0;
        h3 = (h3 + d) >>> 0;
        h4 = (h4 + e) >>> 0;
        h5 = (h5 + f) >>> 0;
        h6 = (h6 + g) >>> 0;
        h7 = (h7 + h) >>> 0;
    }

    const out = new Uint8Array(32);
    const words = [h0, h1, h2, h3, h4, h5, h6, h7];
    for (let i = 0; i < words.length; i++) {
        out[i * 4] = words[i] >>> 24;
        out[i * 4 + 1] = (words[i] >>> 16) & 0xff;
        out[i * 4 + 2] = (words[i] >>> 8) & 0xff;
        out[i * 4 + 3] = words[i] & 0xff;
    }
    return out;
}

function _fingerprintBlob(blob) {
    return `SHA256:${_bytesToBase64(_sha256(blob)).replace(/=+$/u, '')}`;
}

function _freshNonce() {
    const nonce = new Uint8Array(NONCE_LEN);
    if (!globalThis.crypto || typeof globalThis.crypto.getRandomValues !== 'function') {
        throw new Error('crypto.getRandomValues is unavailable');
    }
    globalThis.crypto.getRandomValues(nonce);
    return nonce;
}

export function canonicalizeAuthorizePubkey(input) {
    if (typeof input !== 'string') throw new Error('public key must be a string');
    const parts = input.trim().split(/\s+/u).filter(Boolean);
    if (!KEY_TYPES.includes(parts[0])) {
        if (parts.slice(1).some((part) => KEY_TYPES.includes(part))) {
            throw new Error('public key line contains authorized_keys options; paste only the public key and optional comment');
        }
        throw new Error('public key must be ssh-ed25519 or ecdsa-sha2-nistp384');
    }
    if (parts.length < 2) throw new Error('failed to parse public key: missing key body');
    _decodeAndValidateBlob(parts[1], parts[0]);
    return `${parts[0]} ${parts[1]}`;
}

function _normalizeAuthorizePubkeyWithComment(input) {
    const key = canonicalizeAuthorizePubkey(input);
    const comment = input.trim().split(/\s+/u).slice(2).join(' ');
    return comment ? `${key} ${comment}` : key;
}

export function sshFingerprint(pubkey) {
    const [algorithm, body] = canonicalizeAuthorizePubkey(pubkey).split(/\s+/u);
    return _fingerprintBlob(_decodeAndValidateBlob(body, algorithm));
}

export function parseAuthorizePubkeyPayload(payload) {
    if (typeof payload !== 'string') throw new Error('QR payload must be a string');
    const trimmed = payload.trim();
    let targetPubkey;
    let claimedFingerprint = null;

    if (trimmed.startsWith('{')) {
        let obj;
        try {
            obj = JSON.parse(trimmed);
        } catch (e) {
            throw new Error(`invalid JSON QR payload: ${e.message}`);
        }
        targetPubkey = obj.public_key ?? obj.publicKey;
        claimedFingerprint = obj.fingerprint ?? null;
        if (typeof targetPubkey !== 'string') {
            throw new Error('JSON QR payload must include public_key or publicKey');
        }
        if (claimedFingerprint !== null && typeof claimedFingerprint !== 'string') {
            throw new Error('JSON QR fingerprint must be a string');
        }
    } else {
        targetPubkey = trimmed;
    }

    const canonical = canonicalizeAuthorizePubkey(targetPubkey);
    const fingerprint = sshFingerprint(canonical);
    if (claimedFingerprint !== null && claimedFingerprint !== fingerprint) {
        throw new Error(`QR fingerprint mismatch: expected ${fingerprint}, got ${claimedFingerprint}`);
    }
    // Keep the user-supplied comment so the target omtc records where the key came from.
    // Fingerprint and signature still cover only the canonical key body.
    const targetWithComment = _normalizeAuthorizePubkeyWithComment(targetPubkey);
    return { targetPubkey: targetWithComment, fingerprint };
}

export function buildAuthorizePubkeyQrPayload(pubkey) {
    const withComment = _normalizeAuthorizePubkeyWithComment(pubkey);
    const canonical = canonicalizeAuthorizePubkey(pubkey);
    return JSON.stringify({
        public_key: withComment,
        fingerprint: sshFingerprint(canonical),
    });
}

export function renderAuthorizePubkeyQrSvg(pubkey, opts = {}) {
    const qrcode = globalThis.__omtQRCode?.default || globalThis.__omtQRCode;
    if (typeof qrcode !== 'function') {
        throw new Error('QR generator vendor is unavailable');
    }
    const cellSize = Number.isFinite(opts.cellSize) ? opts.cellSize : 5;
    const margin = Number.isFinite(opts.margin) ? opts.margin : 2;
    const errorCorrectionLevel = typeof opts.errorCorrectionLevel === 'string'
        ? opts.errorCorrectionLevel
        : 'M';
    const qr = qrcode(0, errorCorrectionLevel);
    qr.addData(buildAuthorizePubkeyQrPayload(pubkey));
    qr.make();
    return qr.createSvgTag(cellSize, margin);
}

export function canonicalAuthorizePubkeyMessage({ deviceId, targetPubkey, nonce, issuedAt }) {
    if (!DEVICE_ID_RE.test(deviceId)) {
        throw new Error(`bad deviceId: ${JSON.stringify(deviceId)}`);
    }
    const nonceBytes = _asUint8Array(nonce, 'nonce');
    if (nonceBytes.length !== NONCE_LEN) {
        throw new Error(`bad nonce: must be Uint8Array(${NONCE_LEN})`);
    }
    const canonical = canonicalizeAuthorizePubkey(targetPubkey);
    const enc = new TextEncoder();
    const deviceBytes = enc.encode(deviceId);
    const keyBytes = enc.encode(canonical);
    return _concat(
        DOMAIN_TAG,
        _u16BE(deviceBytes.length), deviceBytes,
        _u16BE(keyBytes.length), keyBytes,
        nonceBytes,
        _i64BE(issuedAt),
    );
}

export async function buildAuthorizePubkeyIntent({
    proto,
    deviceId,
    targetPubkey,
    identityPubkeyRaw,
    signWithIdentity,
}) {
    if (!proto?.AuthorizePubkeyIntentBody?.encode) {
        throw new Error('proto.AuthorizePubkeyIntentBody encoder is required');
    }
    const userPubkey = _asUint8Array(identityPubkeyRaw, 'identityPubkeyRaw');
    const p384 = userPubkey.length === 97 && userPubkey[0] === 4;
    if (!p384 && userPubkey.length !== RAW_PUBKEY_LEN) {
        throw new Error('identityPubkeyRaw must contain a terminal public key');
    }
    if (typeof signWithIdentity !== 'function') {
        throw new Error('signWithIdentity must be a function');
    }

    const nonce = _freshNonce();
    const issuedAt = Math.floor(Date.now() / 1000);
    const canonicalTargetPubkey = canonicalizeAuthorizePubkey(targetPubkey);
    const message = canonicalAuthorizePubkeyMessage({
        deviceId,
        targetPubkey: canonicalTargetPubkey,
        nonce,
        issuedAt,
    });
    const signature = _asUint8Array(await signWithIdentity(message), 'signature');
    if (signature.length !== (p384 ? 96 : SIGNATURE_LEN)) {
        throw new Error('invalid terminal identity signature length');
    }

    const intent = {
        deviceId,
        // Preserve the comment so omtc writes the origin tag verbatim into authorized_keys.
        targetPubkey: _normalizeAuthorizePubkeyWithComment(targetPubkey),
        nonce,
        issuedAt,
        userPubkey: p384 ? _concat(Uint8Array.of(2), userPubkey) : userPubkey,
        signature,
    };
    return _bytesToBase64(proto.AuthorizePubkeyIntentBody.encode(intent).finish());
}

// Camera photos of a screen (moiré artifacts, perspective) defeat jsQR's
// finder-pattern scan once a QR module spans tens of pixels. Box-filtering the
// image down low-passes the in-module texture so the 1:1:3:1:1 run ratios come
// back. Multiple steps because the pass/fail boundary across scales is not
// monotonic for moiré inputs.
const QR_RETRY_LONG_EDGES = [1024, 768, 512];

export function boxDownscaleImageData(imageData, longEdge) {
    const srcW = imageData.width;
    const srcH = imageData.height;
    const scale = longEdge / Math.max(srcW, srcH);
    if (scale >= 1) return imageData;
    const dstW = Math.max(1, Math.round(srcW * scale));
    const dstH = Math.max(1, Math.round(srcH * scale));
    const src = imageData.data;
    const dst = new Uint8ClampedArray(dstW * dstH * 4);
    for (let dy = 0; dy < dstH; dy++) {
        const sy0 = Math.floor(dy / scale);
        const sy1 = Math.min(srcH, Math.max(sy0 + 1, Math.floor((dy + 1) / scale)));
        for (let dx = 0; dx < dstW; dx++) {
            const sx0 = Math.floor(dx / scale);
            const sx1 = Math.min(srcW, Math.max(sx0 + 1, Math.floor((dx + 1) / scale)));
            let r = 0;
            let g = 0;
            let b = 0;
            let a = 0;
            let count = 0;
            for (let sy = sy0; sy < sy1; sy++) {
                const row = sy * srcW;
                for (let sx = sx0; sx < sx1; sx++) {
                    const i = (row + sx) * 4;
                    r += src[i];
                    g += src[i + 1];
                    b += src[i + 2];
                    a += src[i + 3];
                    count += 1;
                }
            }
            const o = (dy * dstW + dx) * 4;
            dst[o] = r / count;
            dst[o + 1] = g / count;
            dst[o + 2] = b / count;
            dst[o + 3] = a / count;
        }
    }
    return { data: dst, width: dstW, height: dstH };
}

export function decodeQrFromImageData(imageData) {
    const jsQR = globalThis.__omtJsQR?.default || globalThis.__omtJsQR;
    if (typeof jsQR !== 'function') {
        throw new Error('jsQR vendor is unavailable');
    }
    const first = jsQR(imageData.data, imageData.width, imageData.height);
    if (first && typeof first.data === 'string') {
        return first.data;
    }
    const longEdge = Math.max(imageData.width, imageData.height);
    for (const retryEdge of QR_RETRY_LONG_EDGES) {
        if (longEdge <= retryEdge) continue;
        const scaled = boxDownscaleImageData(imageData, retryEdge);
        const result = jsQR(scaled.data, scaled.width, scaled.height);
        if (result && typeof result.data === 'string') {
            return result.data;
        }
    }
    throw new Error('No QR code found in image');
}

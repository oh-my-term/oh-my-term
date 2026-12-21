// B2-a (gitea#5) — identity_keys.js 纯函数测试。
//
// 与 Rust 共享的固定向量（契约 §1.1/§1.2）：
//   keyId  `RXm_ruZ0eTzRXKwi1AQEDw` = 0x01×32 的 ssh-ed25519 wire blob
//          （Rust 侧 identity_registry.rs 测试同钉此值）
//   scope  22 字符 base64url = 16 字节摘要（native validate_scope 钉死长度）
//
// 另把 e2e.js 的既有 wire 解析器拉进来做同输入比对——两个解析器对同一
// 公钥行必须产出逐字节一致的 wire/raw，防止后续单边改动造成 keyId 漂移。

import { describe, test, expect } from 'vitest';
import { readSource } from './helpers/source.js';
import {
    base64urlNopadEncode,
    canonicalBaseUrl,
    parseSshEd25519PublicKey,
    keyIdFromWireBlob,
    keyIdFromPublicKeySsh,
    deriveScope,
    resolveEffectiveIdentity,
    verifyRegistryEntry,
} from '../identity_keys.js';


// 构造 ssh-ed25519 公钥行：u32_be(11)‖"ssh-ed25519"‖u32_be(32)‖raw
function sshEd25519Line(raw) {
    const alg = new TextEncoder().encode('ssh-ed25519');
    const wire = new Uint8Array(4 + alg.length + 4 + raw.length);
    const view = new DataView(wire.buffer);
    view.setUint32(0, alg.length, false);
    wire.set(alg, 4);
    view.setUint32(4 + alg.length, raw.length, false);
    wire.set(raw, 4 + alg.length + 4);
    let bin = '';
    for (const b of wire) bin += String.fromCharCode(b);
    const b64 = btoa(bin);
    return { line: `ssh-ed25519 ${b64} test-comment`, wire };
}

const ONES = new Uint8Array(32).fill(0x01);

describe('keyId (contract §1.1)', () => {
    test('shared Rust vector: 0x01×32 wire blob → RXm_ruZ0eTzRXKwi1AQEDw', async () => {
        const { line, wire } = sshEd25519Line(ONES);
        expect(await keyIdFromPublicKeySsh(line)).toBe('RXm_ruZ0eTzRXKwi1AQEDw');
        expect(await keyIdFromWireBlob(wire)).toBe('RXm_ruZ0eTzRXKwi1AQEDw');
    });

    test('comment and padding do not affect keyId', async () => {
        const { line } = sshEd25519Line(ONES);
        const b64 = line.split(' ')[1];
        const noComment = `ssh-ed25519   ${b64}`;
        const withComment = `ssh-ed25519 ${b64} someone@host extra`;
        expect(await keyIdFromPublicKeySsh(noComment)).toBe('RXm_ruZ0eTzRXKwi1AQEDw');
        expect(await keyIdFromPublicKeySsh(withComment)).toBe('RXm_ruZ0eTzRXKwi1AQEDw');
    });

    test('different key → different keyId, still 22 chars base64url', async () => {
        const other = new Uint8Array(32).fill(0x02);
        const { line } = sshEd25519Line(other);
        const id = await keyIdFromPublicKeySsh(line);
        expect(id).not.toBe('RXm_ruZ0eTzRXKwi1AQEDw');
        expect(id).toMatch(/^[A-Za-z0-9_-]{22}$/);
    });

    test('rejects unsupported algorithms, truncated keys, trailing data and bad base64', async () => {
        const { line } = sshEd25519Line(ONES);
        const b64 = line.split(' ')[1];
        await expect(keyIdFromPublicKeySsh('ssh-rsa AAAA')).rejects.toThrow(/unsupported terminal public key/);
        await expect(keyIdFromPublicKeySsh(`ssh-ed25519 ${b64.slice(0, 8)}`)).rejects.toThrow();
        // 尾随 wire 数据：多一个字节再重编 base64
        const raw = new Uint8Array(33).fill(0x01);
        const padded = sshEd25519Line(raw.slice(0, 32)).line.split(' ')[1];
        const bytes = Uint8Array.from(atob(padded + '='.repeat((4 - (padded.length % 4)) % 4)).split('').map((c) => c.charCodeAt(0)));
        const trailing = new Uint8Array(bytes.length + 1);
        trailing.set(bytes);
        let bin = '';
        for (const b of trailing) bin += String.fromCharCode(b);
        await expect(keyIdFromPublicKeySsh(`ssh-ed25519 ${btoa(bin)}`)).rejects.toThrow(/trailing/);
        await expect(keyIdFromPublicKeySsh('ssh-ed25519 !!!not-base64!!!')).rejects.toThrow();
    });
});

describe('parseSshEd25519PublicKey agrees with the e2e.js parser', () => {
    // e2e.js 是类体片段；按既有测试的读法包成类再取方法，防两处解析器漂移。
    const e2eSource = readSource('js/e2e.js');
    const E2ESession = new Function(`
        class E2ESession {
            ${e2eSource}
        }
        return E2ESession;
    `)();
    const inst = new E2ESession();

    test('same wire blob and raw bytes for identical input', async () => {
        for (const raw of [ONES, new Uint8Array(32).fill(0x42)]) {
            const { line } = sshEd25519Line(raw);
            const parsed = parseSshEd25519PublicKey(line);
            const legacy = inst._ed25519RawFromOpenSshPublicKey(line);
            expect(Array.from(parsed.pubkeyRaw)).toEqual(Array.from(legacy));
            expect(Array.from(parsed.wireBlob)).toEqual(Array.from(inst._b64decode(line.split(' ')[1])));
            expect(parsed.comment).toBe('test-comment');
        }
    });

    test('both reject the same malformed inputs', () => {
        expect(() => parseSshEd25519PublicKey('ssh-rsa AAAA')).toThrow();
        expect(() => inst._ed25519RawFromOpenSshPublicKey('ssh-rsa AAAA')).toThrow();
        expect(() => parseSshEd25519PublicKey('ssh-ed25519 AAAA')).toThrow();
        expect(() => inst._ed25519RawFromOpenSshPublicKey('ssh-ed25519 AAAA')).toThrow();
    });
});

describe('canonicalBaseUrl (contract §1.2)', () => {
    test('lowercases scheme/host, keeps path case, strips trailing slashes', () => {
        expect(canonicalBaseUrl('HTTPS://OMTs.Example.COM/omt/')).toBe('https://omts.example.com/omt');
        expect(canonicalBaseUrl('https://omts.example.com/omt///')).toBe('https://omts.example.com/omt');
        expect(canonicalBaseUrl('https://omts.example.com/OmT')).toBe('https://omts.example.com/OmT');
        expect(canonicalBaseUrl('https://omts.example.com')).toBe('https://omts.example.com');
    });

    test('normalizes the default port away, keeps non-default ports', () => {
        expect(canonicalBaseUrl('https://omts.example.com:443/omt')).toBe('https://omts.example.com/omt');
        expect(canonicalBaseUrl('http://omts.example.com:80/omt')).toBe('http://omts.example.com/omt');
        expect(canonicalBaseUrl('https://omts.example.com:8443/omt')).toBe('https://omts.example.com:8443/omt');
    });

    test('rejects credentials, query, fragment, non-http schemes, garbage', () => {
        expect(() => canonicalBaseUrl('https://user:pass@omts.example.com/omt')).toThrow(/credentials/);
        expect(() => canonicalBaseUrl('https://omts.example.com/omt?x=1')).toThrow(/query or fragment/);
        expect(() => canonicalBaseUrl('https://omts.example.com/omt#frag')).toThrow(/query or fragment/);
        expect(() => canonicalBaseUrl('ftp://omts.example.com')).toThrow(/http\(s\)/);
        expect(() => canonicalBaseUrl('not a url')).toThrow();
        expect(() => canonicalBaseUrl('')).toThrow(/empty/);
    });
});

describe('deriveScope (contract §1.2)', () => {
    test('pinned vectors, 22-char base64url of a 16-byte digest', async () => {
        expect(await deriveScope('https://example.com/omt/', '42')).toBe('D7awagjLHK2AUyfcuRQzVw');
        expect(await deriveScope('https://omt.example.net', 'user-7f3a')).toBe('7hlHH-kGqaqLiBHVcg-q5Q');
    });

    test('canonicalization differences do NOT change the scope', async () => {
        const a = await deriveScope('https://Example.com/omt//', '42');
        const b = await deriveScope('https://example.com/omt', '42');
        expect(a).toBe(b);
    });

    test('different mount path / scheme / port / account never collide', async () => {
        const base = await deriveScope('https://example.com/omt', '42');
        const variants = [
            await deriveScope('https://example.com/other', '42'),
            await deriveScope('http://example.com/omt', '42'),
            await deriveScope('https://example.com:8443/omt', '42'),
            await deriveScope('https://example.com/omt', '43'),
        ];
        for (const v of variants) expect(v).not.toBe(base);
    });

    test('no verified account context → refuse (never an anonymous scope)', async () => {
        for (const acct of [null, undefined, '']) {
            await expect(deriveScope('https://example.com', acct)).rejects.toThrow(/account context/);
        }
    });
});

describe('resolveEffectiveIdentity (contract §1.3, native semantics)', () => {
    const K1 = 'k1'.padEnd(22, 'x');
    const K2 = 'k2'.padEnd(22, 'x');
    const SCOPE = 'D7awagjLHK2AUyfcuRQzVw';

    test('explicit binding wins with its own bindingVersion', () => {
        const registry = {
            keys: [{ keyId: K1 }, { keyId: K2 }],
            defaultKeyId: K1,
            defaultVersion: 7,
            bindings: { [SCOPE]: { dev1: { keyId: K2, bindingVersion: 4 } } },
            deviceVersions: { [SCOPE]: { dev1: 4 } },
        };
        expect(resolveEffectiveIdentity(registry, SCOPE, 'dev1')).toEqual({
            keyId: K2, bindingVersion: 4, effectiveVersion: 4, source: 'binding',
        });
    });

    test('follower: max(defaultVersion, retained deviceVersion)', () => {
        const registry = {
            keys: [{ keyId: K1 }, { keyId: K2 }],
            defaultKeyId: K1,
            defaultVersion: 9,
            bindings: {},
            // 解除绑定后保留计数 4 仍在，但 defaultVersion 9 更大
            deviceVersions: { [SCOPE]: { dev2: 4 } },
        };
        expect(resolveEffectiveIdentity(registry, SCOPE, 'dev2')).toEqual({
            keyId: K1, bindingVersion: null, effectiveVersion: 9, source: 'default',
        });
        // 保留计数更高的场景（default 切换不总是递增所有设备）
        registry.deviceVersions[SCOPE].dev2 = 12;
        expect(resolveEffectiveIdentity(registry, SCOPE, 'dev2').effectiveVersion).toBe(12);
    });

    test('pure-auto registry: keyId stays null', () => {
        const registry = { keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} };
        expect(resolveEffectiveIdentity(registry, SCOPE, 'dev1')).toEqual({
            keyId: null, bindingVersion: null, effectiveVersion: 0, source: 'auto',
        });
    });

    test('single registered key with null default = implicit default', () => {
        const registry = { keys: [{ keyId: K1 }], defaultKeyId: null, defaultVersion: 3, bindings: {}, deviceVersions: {} };
        expect(resolveEffectiveIdentity(registry, SCOPE, 'dev1')).toEqual({
            keyId: K1, bindingVersion: null, effectiveVersion: 3, source: 'default',
        });
    });

    test('unknown scope/device: no retained entry → defaultVersion only', () => {
        const registry = {
            keys: [{ keyId: K1 }, { keyId: K2 }],
            defaultKeyId: K1,
            defaultVersion: 5,
            bindings: {},
            deviceVersions: {},
        };
        expect(resolveEffectiveIdentity(registry, 'anotherScope22charsX', 'devX')).toEqual({
            keyId: K1, bindingVersion: null, effectiveVersion: 5, source: 'default',
        });
    });
});

describe('verifyRegistryEntry', () => {
    test('accepts the registered key, rejects a swapped pubkey or unknown keyId', async () => {
        const { line } = sshEd25519Line(ONES);
        const keyId = await keyIdFromPublicKeySsh(line);
        const other = sshEd25519Line(new Uint8Array(32).fill(0x03));
        const registry = { keys: [{ keyId, pubkeySsh: line }], defaultKeyId: keyId, defaultVersion: 1, bindings: {}, deviceVersions: {} };
        expect(await verifyRegistryEntry(registry, keyId, line)).toBe(true);
        expect(await verifyRegistryEntry(registry, keyId, other.line)).toBe(false);
        expect(await verifyRegistryEntry(registry, 'does-not-exist-22chars', line)).toBe(false);
    });
});

describe('base64urlNopadEncode', () => {
    test('url-safe, unpadded', () => {
        // 251/'?' 组合出会产出 +/ 的字节序列
        const bytes = new Uint8Array([251, 255, 190, 239, 0x3f, 0x2f]);
        const enc = base64urlNopadEncode(bytes);
        expect(enc).not.toMatch(/[+/=]/);
        expect(Buffer.from(bytes).toString('base64url')).toBe(enc);
    });
});

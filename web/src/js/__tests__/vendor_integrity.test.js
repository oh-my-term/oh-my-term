import { readSource } from './helpers/source.js';
import { describe, test, expect, beforeAll } from 'vitest';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join } from 'node:path';
import { JSDOM } from 'jsdom';

const __dirname = import.meta.dirname;
const bundlePath = join(__dirname, '..', 'vendor', 'noble-ed25519.js');
const pinPath    = join(__dirname, '..', 'vendor', 'noble-ed25519.sha256');

describe('vendor noble-ed25519 integrity', () => {
    test('bundled SHA-256 matches pinned value', () => {
        const bytes  = readFileSync(bundlePath);
        const pinned = readFileSync(pinPath, 'utf8').trim();
        const actual = createHash('sha256').update(bytes).digest('hex');
        expect(actual).toBe(pinned);
    });
});

describe('vendor noble-ed25519 API surface (loaded via jsdom)', () => {
    let win;
    beforeAll(() => {
        const dom = new JSDOM('', { runScripts: 'outside-only' });
        dom.window.eval(readFileSync(bundlePath, 'utf8'));
        win = dom.window;
    });

    test('window.__omtNobleEd25519 exists after eval', () => {
        expect(win.__omtNobleEd25519).toBeDefined();
    });

    test('exports x25519 with getSharedSecret', () => {
        expect(typeof win.__omtNobleEd25519.x25519.getSharedSecret).toBe('function');
    });

    test('exports ed25519 with verify', () => {
        expect(typeof win.__omtNobleEd25519.ed25519.verify).toBe('function');
    });

    test('ed25519.verify works on a known vector', () => {
        // Cross-stack vector (see crates/omt-common/src/proto.rs canonical_auth_reply_tests::known_cross_stack_vector).
        // Seed [0x42; 32] → verifying key (fill pubHex after calibration in Step 4 below).
        const { ed25519 } = win.__omtNobleEd25519;
        const pubHex = '2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12';
        const msgHex = '6f6d742d76332d617574682d7265706c792d763100106f6d742d63726f73732d766563746f72' +
                       'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' +
                       'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' +
                       '00080102030405060708';
        const sigHex = '16a7b64e4c16d78371d56fc8afd7299f8e5036855174be520c2ab43b034c8327' +
                       'e8889bd512bb15ef5d7ee1a30a9a5ca01c9c82728fa64ad2d4a3cbe95aa55d04';
        const hex = (s) => Uint8Array.from(s.match(/.{2}/g).map(b => parseInt(b, 16)));
        const ok = ed25519.verify(hex(sigHex), hex(msgHex), hex(pubHex));
        expect(ok).toBe(true);
    });
});

describe('e2e.js supply-chain', () => {
    test('e2e.js does not import from esm.sh', () => {
        const src = readSource('js/e2e.js');
        expect(src).not.toMatch(/esm\.sh/);
    });
});

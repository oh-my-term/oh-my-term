import { describe, expect, test, beforeAll } from 'vitest';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const vendorPath = join(__dirname, '..', 'vendor', 'jsqr.js');
const pinPath = join(__dirname, '..', 'vendor', 'jsqr.sha256');
const lockPath = join(__dirname, '..', '..', '..', 'package-lock.json');

describe('vendor jsQR integrity', () => {
    test('bundled SHA-256 matches pinned value', () => {
        const bytes = readFileSync(vendorPath);
        const pinned = readFileSync(pinPath, 'utf8').trim();
        const actual = createHash('sha256').update(bytes).digest('hex');
        expect(actual).toBe(pinned);
    });

    test('package-lock documents jsqr 1.4.0 and Apache-2.0 license', () => {
        const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
        const jsqr = lock.packages['node_modules/jsqr'];
        expect(jsqr).toBeDefined();
        expect(jsqr.version).toBe('1.4.0');
        expect(jsqr.license).toBe('Apache-2.0');
    });
});

describe('vendor jsQR API surface (loaded via jsdom)', () => {
    let win;

    beforeAll(() => {
        const dom = new JSDOM('', { runScripts: 'outside-only' });
        dom.window.eval(readFileSync(vendorPath, 'utf8'));
        win = dom.window;
    });

    test('window.__omtJsQR exists after eval', () => {
        const jsQR = win.__omtJsQR?.default || win.__omtJsQR;
        expect(typeof jsQR).toBe('function');
    });
});

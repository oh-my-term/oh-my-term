import { beforeAll, describe, expect, test } from 'vitest';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const vendorPath = join(__dirname, '..', 'vendor', 'qrcode-generator.js');
const pinPath = join(__dirname, '..', 'vendor', 'qrcode-generator.sha256');
const lockPath = join(__dirname, '..', '..', '..', 'package-lock.json');

describe('vendor qrcode-generator integrity', () => {
    test('bundled SHA-256 matches pinned value', () => {
        const bytes = readFileSync(vendorPath);
        const pinned = readFileSync(pinPath, 'utf8').trim();
        const actual = createHash('sha256').update(bytes).digest('hex');
        expect(actual).toBe(pinned);
    });

    test('package-lock documents qrcode-generator 1.5.2 and MIT license', () => {
        const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
        const qrcode = lock.packages['node_modules/qrcode-generator'];
        expect(qrcode).toBeDefined();
        expect(qrcode.version).toBe('1.5.2');
        expect(qrcode.license).toBe('MIT');
    });
});

describe('vendor qrcode-generator API surface (loaded via jsdom)', () => {
    let win;

    beforeAll(() => {
        const dom = new JSDOM('', { runScripts: 'outside-only' });
        dom.window.eval(readFileSync(vendorPath, 'utf8'));
        win = dom.window;
    });

    test('window.__omtQRCode creates QR instances', () => {
        const qrcode = win.__omtQRCode?.default || win.__omtQRCode;
        expect(typeof qrcode).toBe('function');
        const qr = qrcode(0, 'M');
        expect(typeof qr.addData).toBe('function');
        expect(typeof qr.make).toBe('function');
        expect(typeof qr.createSvgTag).toBe('function');
    });
});

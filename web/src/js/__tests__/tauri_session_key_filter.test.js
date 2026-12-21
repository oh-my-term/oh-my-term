import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const e2eSrc = readSource('js/e2e.js');

function extractMethod(src, name) {
    const re = new RegExp(`${name}\\s*\\(([^)]*)\\)\\s*\\{([\\s\\S]*?)\\n    \\}`);
    const m = src.match(re);
    if (!m) throw new Error(`cannot extract ${name}`);
    // eslint-disable-next-line no-new-func
    return new Function(m[1], m[2]);
}

describe('Tauri session-key recipient filter', () => {
    const e2eMyPubkeyRaw = extractMethod(e2eSrc, '_e2eMyPubkeyRaw');

    it('returns the cached Tauri identity pubkey when no browser JWK exists', () => {
        const tauriPubkey = new Uint8Array(32).map((_, i) => i + 1);
        const app = {
            _identity: null,
            _userKeyPub: tauriPubkey,
        };

        const out = e2eMyPubkeyRaw.call(app);
        expect(out).toBe(tauriPubkey);
    });
});

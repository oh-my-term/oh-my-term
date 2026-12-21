import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function extractMethodBody(src, name) {
    const start = src.indexOf(`${name}(`);
    expect(start).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    expect(brace).toBeGreaterThan(-1);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(brace + 1, i);
    }
    throw new Error(`method ${name} body not closed`);
}

describe('E2E replay seq commit', () => {
    it('_e2eCheckSeq does not advance lastSeen before decrypt succeeds', () => {
        const body = extractMethodBody(e2eSrc, '_e2eCheckSeq');
        expect(body).not.toMatch(/lastSeen\.set\(/);
    });

    it('_e2eCommitSeq is the only helper that advances lastSeen', () => {
        const checkBody = extractMethodBody(e2eSrc, '_e2eCheckSeq');
        const commitBody = extractMethodBody(e2eSrc, '_e2eCommitSeq');
        expect(checkBody).not.toContain('session.receive.lastSeen.set(senderId, seq)');
        expect(commitBody).toContain('session.receive.lastSeen.set(senderId, seq)');
    });

    it('terminal onmessage commits seq only after successful decrypt', () => {
        const decryptIdx = termSrc.indexOf('const plain = await this._e2eDecrypt(');
        const commitIdx = termSrc.indexOf('this._e2eCommitSeq(', decryptIdx);
        const bumpIdx = termSrc.indexOf('this.stallDetector.bump(');
        expect(decryptIdx).toBeGreaterThan(-1);
        expect(commitIdx).toBeGreaterThan(decryptIdx);
        expect(bumpIdx).toBeGreaterThan(commitIdx);
        // Batch 3b codex rounds 4-6: the only other commit site is
        // settleCarrier — a bypassed carrier committed at the LIVE
        // contiguous frontier (its own attestation may have folded the hole
        // in front of it during dispatch). Carriers attest their seq as a
        // hole otherwise, so lastSeen can never be rewound or outrun.
        const commitSites = [];
        let at = -1;
        while ((at = termSrc.indexOf('this._e2eCommitSeq(', at + 1)) !== -1) {
            commitSites.push(at);
        }
        expect(commitSites.length).toBe(2);
        expect(termSrc.slice(commitSites[0] - 600, commitSites[0])).toContain('settleCarrier');
    });
});

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function extractMethod(src, name) {
    const match = new RegExp(`\\n\\s*${name}\\s*\\(`).exec(src);
    const start = match ? match.index : -1;
    if (start < 0) return null;
    const brace = src.indexOf('{', start);
    if (brace < 0) return null;
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

// gitea#23 (PTY-7b): the #21 fix (f232442) disposed the orphaned snapshot
// replay on reconnect but left it null forever — nothing ever rebuilt it, so
// snapshot_begin/output/settle all hit optional-chaining no-ops and the
// loading overlay stuck. These tests pin the rebuild and the bounded wait.
describe('attach snapshot replay rebuild across reconnects (gitea#23)', () => {
    it('rebuilds the replay in place after disposing it on reconnect', () => {
        const body = extractMethod(termSrc, '_scheduleReconnect');
        expect(body).not.toBeNull();
        expect(body).toMatch(/entry\.snapshotReplay\?\.dispose\?\.\(\)/);
        // The rebuild must be unconditional (fresh object, initial phase
        // 'live') — never a bare null that strands the recovery chain.
        expect(body).toMatch(/new\s+snapshotModule\.TerminalSnapshotReplay\(entry\)/);
        // Anchored to the assignment shape: a conditional rebuild
        // (`if (cond) { … new … }`) must not pass — the rebuild is
        // unconditional on every teardown.
        expect(body).toMatch(/entry\.snapshotReplay\s*=\s*snapshotModule\s*\n?\s*\?\s*new/);
        expect(body).not.toMatch(/entry\.snapshotReplay\s*=\s*null\s*;/);
    });

    it('bounds the wait-snapshot-live reschedule loop (5s, then hand off)', () => {
        const body = extractMethod(termSrc, '_scheduleAttachSnapshotRefresh');
        expect(body).not.toBeNull();
        // The wait branch re-schedules WITHOUT consuming the retry cap; a
        // replay that never settles must not loop here forever.
        expect(body).toMatch(/attachSnapshotRefreshWaitSince/);
        expect(body).toMatch(/Date\.now\(\)\s*-\s*waitSince\s*>\s*5000/);
        expect(body).toMatch(/wait-snapshot-live-timeout/);
        // On timeout the refresh is DROPPED (no further reschedule in that
        // branch): the timeout record must be followed by a plain return.
        const timeoutIdx = body.indexOf('wait-snapshot-live-timeout');
        const rescheduleIdx = body.indexOf('this._scheduleAttachSnapshotRefresh', timeoutIdx);
        const nextReturnIdx = body.indexOf('return;', timeoutIdx);
        expect(nextReturnIdx).toBeGreaterThan(-1);
        expect(rescheduleIdx).toBeGreaterThan(nextReturnIdx);
        // A live replay clears the wait window.
        expect(body).toMatch(/entry\.attachSnapshotRefreshWaitSince\s*=\s*null\s*;\s*\n\s*entry\.attachSnapshotRefreshSent/);
    });

    it('resets the wait window whenever the refresh timer is cleared externally', () => {
        const body = extractMethod(termSrc, '_clearAttachSnapshotRefreshTimer');
        expect(body).not.toBeNull();
        expect(body).toMatch(/entry\.attachSnapshotRefreshWaitSince\s*=\s*null/);
    });
});

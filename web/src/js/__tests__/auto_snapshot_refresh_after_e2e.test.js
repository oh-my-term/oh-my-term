import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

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

describe('automatic terminal snapshot refresh after E2E ready', () => {
    it('has a dedicated attach snapshot refresh helper that uses TYPE_REFRESH, not terminal input', () => {
        const body = extractMethod(termSrc, '_sendAttachSnapshotRefresh');
        expect(body).not.toBeNull();
        expect(body).toMatch(/_sendRefresh\s*\(\s*sessionId\s*,\s*256\s*\*\s*1024\s*,\s*entry\.ws\s*\)/);
        expect(body).not.toMatch(/_sendInput/);
        expect(body).not.toMatch(/\\x0c/);
    });

    it('waits for omtc-confirmed target geometry before attach snapshot refresh', () => {
        const body = extractMethod(termSrc, '_scheduleAttachSnapshotRefresh');
        expect(body).not.toBeNull();
        expect(body).toMatch(/entry\.scheduler\?\.flush\?\.\(\{\s*sendResize:\s*false\s*\}\)/);
        expect(body).toMatch(/matchesConfirmedPtyGeometry\?\.\(cols,\s*rows\)/);
        expect(body).toMatch(/entry\.attachSnapshotResizeTarget\s*=\s*\{/);
        expect(body).toMatch(/_omtcSupportsPtyResizeConfirmation\(sessionId\)/);
        expect(body).toMatch(/_sendLegacyAttachSnapshotRefresh\(/);
        expect(body).toMatch(/this\._sendAttachSnapshotResizeTarget\(sessionId,\s*entry,\s*entry\.attachSnapshotResizeTarget\)/);
        expect(body).toMatch(/this\._sendAttachSnapshotRefresh\(sessionId,\s*entry,\s*reason,\s*refreshCount\)/);
        expect(body).not.toMatch(/cols\s*-\s*1/);
        expect(body).not.toMatch(/setTimeout\([\s\S]{0,500}this\._sendResize/);
    });

    it('waits for the snapshot replay controller to return live before sending attach refresh', () => {
        const body = extractMethod(termSrc, '_scheduleAttachSnapshotRefresh');
        expect(body).not.toBeNull();
        expect(body).toMatch(/entry\.snapshotReplay\s*&&\s*entry\.snapshotReplay\.phase\s*!==\s*'live'/);
        expect(body).toMatch(/entry\.attachSnapshotRefreshScheduled\s*=\s*false/);
        expect(body).toMatch(/_scheduleAttachSnapshotRefresh\s*\(\s*sessionId\s*,\s*entry\s*,\s*reason/);
        expect(body.indexOf('entry.snapshotReplay.phase')).toBeLessThan(
            body.indexOf('this._sendAttachSnapshotRefresh'),
        );
    });

    it('marks attach refresh snapshots so replay does not force an extra resize redraw', () => {
        const refreshBody = extractMethod(termSrc, '_scheduleAttachSnapshotRefresh');
        expect(refreshBody).toMatch(/entry\.attachSnapshotRefreshInFlight\s*=\s*true/);

        const processBody = extractMethod(termSrc, '_processTerminalMessage');
        expect(processBody).toMatch(/let\s+suppressResize\s*=\s*entry\.e2eReady\s*!==\s*true/);
        expect(processBody).toMatch(/suppressResize\s*=\s*true/);
        expect(processBody).toMatch(/snapshotReplay\?\.begin\?\.\(\s*\{\s*cursorRow,\s*cursorCol,\s*suppressResize\s*\}\s*\)/);
    });

    it('suppresses resize for the initial attach replay before E2E is ready', () => {
        const processBody = extractMethod(termSrc, '_processTerminalMessage');
        expect(processBody).toMatch(/let\s+suppressResize\s*=\s*entry\.e2eReady\s*!==\s*true/);
    });

    it('does not speculative-begin snapshot replay before any snapshot arrives', () => {
        const openBody = extractMethod(termSrc, '_openSessionWS');
        expect(openBody).not.toMatch(/snapshotReplay\?\.begin\?\.\(\s*\{\s*suppressResize:\s*true\s*\}\s*\)/);
        expect(openBody).toMatch(/entry\.attachSnapshotRefreshInFlight\s*=\s*false/);
    });

    it('sends one follow-up attach refresh after the first replay settles', () => {
        const refreshBody = extractMethod(termSrc, '_scheduleAttachSnapshotRefresh');
        expect(refreshBody).toMatch(/const\s+refreshCount\s*=\s*entry\.attachSnapshotRefreshCount\s*\|\|\s*0/);
        expect(refreshBody).toMatch(/refreshCount\s*>=\s*2/);
        expect(refreshBody).toMatch(/entry\.attachSnapshotRefreshCount\s*=\s*refreshCount\s*\+\s*1/);
        expect(refreshBody).toMatch(/entry\.attachSnapshotRefreshFollowupPending\s*=\s*refreshCount\s*===\s*0/);

        const replaySrc = readFileSync(join(__dirname, '..', 'terminal_snapshot_replay.js'), 'utf-8');
        expect(replaySrc).toMatch(/entry\.scheduler\.requestFit\('snapshot-replay'\)/);
    });

    it('runs after the shared E2E session key is installed', () => {
        // Order pin (e2eReady strictly before the refresh); the window
        // absorbed the frozen-view P2P/Files gate between them (last-page
        // batch) — 1600 chars, measured ~1160.
        expect(e2eSrc).toMatch(/entry\.e2eReady\s*=\s*true;[\s\S]{0,1600}_scheduleAttachSnapshotRefresh\s*\(\s*sessionId\s*,\s*entry\s*,\s*['"]session-key['"]\s*\)/);
    });

    it('also runs after 0-RTT rekey succeeds on reconnect', () => {
        const rekey = extractMethod(e2eSrc, 'async _e2eHandleRekey');
        expect(rekey).not.toBeNull();
        expect(rekey).toMatch(/entry\.e2eReady\s*=\s*true;[\s\S]*_scheduleAttachSnapshotRefresh\s*\(\s*sessionId\s*,\s*entry\s*,\s*['"]rekey['"]\s*\)/);
    });

    it('both E2E completions clear a stale offline latch (2026-09-21 flap)', () => {
        // A device-WS blip latches deviceOffline; a page that re-attaches
        // during the offline window and then sits on an idle session never
        // sees a relayed data frame to clear it. Both completion points
        // (fresh AUTH + 0-RTT rekey) are the device answering on THIS ws —
        // each must clear the latch, or the P2P grant's negotiate event
        // aborts every reconnect attempt (relay loop, every 15s).
        const clears = e2eSrc.match(/entry\.e2eReady\s*=\s*true;[\s\S]{0,400}entry\.deviceOffline\s*=\s*false;/g) || [];
        expect(clears.length).toBe(2);
    });

    it('removes the old Claude Code Ctrl+L auto-refresh hook', () => {
        expect(termSrc).not.toMatch(/_maybeRefreshClaudeCodeTuiSnapshot/);
        expect(termSrc).not.toMatch(/_terminalLooksLikeClaudeCodeTui/);
    });
});

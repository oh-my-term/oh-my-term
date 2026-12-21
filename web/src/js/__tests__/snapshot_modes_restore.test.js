// Issue #8 fix (2026-10): attach to a running fullscreen TUI occasionally
// left the terminal in the normal buffer with mouse tracking off — the
// Android touch shim's isAlternateBuffer() gate then routed touch drags to
// page scroll while PgUp/PgDn (keyboard path) kept working. The holder now
// reports its terminal-mode end-state on the snapshot trailing
// confirmation (ResizeBody.snapshot_modes), and the receiver VERIFIES its
// post-replay state and force-restores any divergence instead of trusting
// the mode-prefix byte chain.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const terminalSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const v2Src = readFileSync(join(__dirname, '..', 'snapshot_v2_client.js'), 'utf-8');
const protoSrc = readFileSync(join(__dirname, '..', 'proto.js'), 'utf-8');
const replaySrc = readFileSync(join(__dirname, '..', 'terminal_snapshot_replay.js'), 'utf-8');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    // Skip past the parameter list before taking the body '{' — a
    // destructured default ({ live = false } = {}) would otherwise be
    // mistaken for the body opener.
    const bodyStart = src.indexOf('{', src.indexOf(')', start));
    let depth = 0;
    for (let i = bodyStart; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart, i + 1);
        }
    }
    return null;
}

describe('snapshot mode end-state verification (issue #8)', () => {
    it('the restore helper exists and writes LOCAL xterm bytes only', () => {
        const body = extractMethod(terminalSrc, '_snapshotModesVerifyRestore(entry, term, modes, { live = false } = {})');
        expect(body).toBeTruthy();
        // Buffer divergence: force the reported buffer type.
        expect(body).toContain(`wantAlt !== isAlt`);
        expect(body).toContain(`'\\x1b[?1049h'`);
        expect(body).toContain(`'\\x1b[?1049l'`);
        // Mouse families: reset ALL members, then arm the target (xterm
        // treats any reset in an exclusive family as clearing it).
        expect(body).toMatch(/'\\x1b\[\?9l', '\\x1b\[\?1000l', '\\x1b\[\?1002l', '\\x1b\[\?1003l'/);
        expect(body).toMatch(/'\\x1b\[\?1006l', '\\x1b\[\?1016l'/);
        expect(body).toContain(`mouseProtocol === 4`);
        // Codex review P2: the mouse families converge UNCONDITIONALLY —
        // an all-defaults report must also clear a wrongly-armed state,
        // so the reset-then-set is NOT behind a "non-default" guard.
        expect(body).not.toMatch(/if \(mouseProtocol \|\| mouseEncoding \|\| wantAlt\)/);
        // Codex round-2 P2: LIVE runs (late confirm on a live terminal)
        // respect the freeze gates and only write on buffer divergence
        // (an unconditional mouse re-arm clears a user selection).
        expect(body).toMatch(/live && \(entry\.selectionFrozen === true \|\| entry\.outputWatchdogPaused === true\)/);
        expect(body).toMatch(/if \(live && !altDiverged\)/);
        // Codex round-4 P1: the verify write itself joins the physical
        // write-count barrier — a bare term.write() let the NEXT
        // transaction's sync reset run ahead of these still-parsing mode
        // bytes (1049h/mouse armed on top of the new snapshot's state).
        expect(body).toContain('entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1');
        // The write feeds the parser only — never the PTY (no send call).
        expect(body).not.toMatch(/send|ws\./);
    });

    it('the trailing confirmation stashes on the REPLAY object; verification runs after the write physically drains', () => {
        // Codex round-1 P1-2: verifying at confirm-arrival was undone by
        // the replay's clear+reset. Round-2 P1: an ENTRY-level stash
        // leaked modes across replays (dispose/rebuild/double-begin let
        // snapshot B consume snapshot A's modes) — the stash now belongs
        // to the replay transaction object itself. Round-3 P1: the stash
        // is ATOMIC with closing snapshot intake — on the wire the
        // confirm is the boundary between snapshot bytes and live output
        // (holder ships both on one ordered channel), so frames after it
        // must not join the snapshot the modes get verified against.
        expect(terminalSrc).toMatch(
            /replay\.noteSnapshotConfirmation\?\.\(msg\.snapshotModes\)/,
        );
        const noteConfirm = extractMethod(replaySrc, 'noteSnapshotConfirmation(modes) {');
        expect(noteConfirm).toBeTruthy();
        expect(noteConfirm).toContain('this.pendingModes = modes');
        expect(noteConfirm).toContain('this.snapshotIntakeClosed = true');
        // Post-confirm frames divert to the live buffer — BOTH at the
        // routing site (accurate diagnostics) and inside handleOutput
        // (the invariant, for any caller).
        expect(terminalSrc).toMatch(
            /entry\.snapshotReplay\.phase === 'snapshot_pending'\s*\n\s*&& !entry\.snapshotReplay\.snapshotIntakeClosed/,
        );
        expect(extractMethod(replaySrc, 'handleOutput(chunk) {')).toContain(
            'if (this.snapshotIntakeClosed) return this.handleLiveOutput(chunk);',
        );
        // begin() re-opens intake for the new transaction (and clears the
        // stash — round-2 P1).
        const begin = extractMethod(replaySrc, 'begin({ cursorRow = null, cursorCol = null, suppressResize = false } = {}) {');
        expect(begin).toContain('this.pendingModes = null');
        expect(begin).toContain('this.snapshotIntakeClosed = false');
        // Codex round-3 P1 (stale write callback): flush()'s write
        // callback only acts for the transaction that SUBMITTED it — a
        // double begin() in between used to let the old callback consume
        // the NEW transaction's modes and settle it early (payload
        // stranded in snapshotBuffer, flush later a no-op on 'live').
        expect(begin).toContain('this.txSeq += 1');
        // Codex round-4 P2: begin() also cancels the previous
        // transaction's pending scroll rAF (it re-enabled auto-follow
        // under a fresh selection freeze otherwise).
        expect(begin).toContain('this._cancelPostRenderScroll()');
        const flush = extractMethod(replaySrc, 'flush() {');
        expect(flush).toContain('const tx = this.txSeq');
        // Codex round-4 P1: the legacy payload joins the PHYSICAL
        // write-count barrier (xtermWritePendingCount, same protocol as
        // _writeTracked / the V2 writer) — a bare term.write() let a new
        // transaction's sync clear+reset run AHEAD of still-parsing
        // snapshot bytes (they re-entered alternate; the new normal
        // snapshot painted into it; the verify flipped to an EMPTY
        // normal screen). Drain follow-ups run BEFORE the count release
        // so the verify write and settle's live chunks join the count
        // first — the drain notification cannot fire between them.
        expect(flush).toContain('entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1');
        expect(flush).toContain('if (this.txSeq === tx) {');
        const followUpsIdx = flush.indexOf('this.afterSnapshotWrite();');
        const releaseIdx = flush.indexOf("entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1)");
        expect(followUpsIdx).toBeGreaterThan(-1);
        expect(releaseIdx).toBeGreaterThan(followUpsIdx);
        // The stale-callback case still releases its PHYSICAL count.
        expect(flush).toMatch(/if \(!entry\.xtermWritePending && entry\.onXtermWriteDrained\) entry\.onXtermWriteDrained\(\);/);
        // Codex round-2 P1: V2 isolation runs BEFORE the legacy modes
        // branch — a V2-confirmed viewer never applies a foreign legacy
        // confirm's modes (its own Applied path verifies tx.modes).
        const modesBranch = terminalSrc.indexOf("msg.status === 'snapshot' && msg.snapshotModes && !entry.frozenView");
        const v2Iso = terminalSrc.indexOf("msg.status === 'snapshot' && entry.snapshotV2?.v2Confirmed");
        expect(modesBranch).toBeGreaterThan(-1);
        expect(v2Iso).toBeGreaterThan(-1);
        expect(v2Iso).toBeLessThan(modesBranch);
        // The drain point consumes the replay-owned stash, before settle()
        // releases buffered live output; begin() clears it per
        // transaction.
        const afterWrite = extractMethod(replaySrc, 'afterSnapshotWrite() {');
        expect(afterWrite).toBeTruthy();
        const verifyIdx = afterWrite.indexOf('_snapshotModesVerifyRestore?.(this.entry, this.entry.term, modes)');
        const settleIdx = afterWrite.indexOf('this.settle()');
        expect(verifyIdx).toBeGreaterThan(-1);
        expect(settleIdx).toBeGreaterThan(verifyIdx);
        expect(afterWrite).toContain('this.pendingModes = null');
        // The LATE-confirm branch passes { live: true } (frozen-gated,
        // buffer-divergence-only — see the helper test).
        expect(terminalSrc).toMatch(
            /_snapshotModesVerifyRestore\(entry, term, msg\.snapshotModes, \{ live: true \}\)/,
        );
    });

    it('the web proto layer threads snapshotModes from the wire into the message (both decode paths)', () => {
        // Codex review P1-1: both TYPE_RESIZE decode sites must carry the
        // nested message out — regenerating the schema alone drops it.
        const count = (protoSrc.match(/if \(b\.snapshotModes\) msg\.snapshotModes = b\.snapshotModes;/g) || []).length;
        expect(count).toBe(2);
    });

    it('the V2 arbiter verifies modes after Applied (post-S live output lands on the restored state)', () => {
        expect(terminalSrc).toMatch(
            /verifyModesRestore: \(modes\) => this\._snapshotModesVerifyRestore\(runtimeEntry, runtimeEntry\.term, modes\)/,
        );
        const afterWrite = extractMethod(v2Src, '_afterWrite(tx, meta, entryRef)');
        expect(afterWrite).toBeTruthy();
        // Called in the fullLocalOk (APPLIED) path, after appendLive.
        const liveIdx = afterWrite.indexOf('appendLive?.(chunk)');
        const verifyIdx = afterWrite.indexOf('deps.verifyModesRestore?.(tx.modes)');
        expect(liveIdx).toBeGreaterThan(-1);
        expect(verifyIdx).toBeGreaterThan(liveIdx);
    });
});

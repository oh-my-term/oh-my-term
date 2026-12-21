// Regression tests for the stale-session-list TYPE_CREATE gate — UPDATED
// for the local-create-intent contract (codex audit 2026-09-11 #1).
//
// History:
// - Bug (live, 2026-08-30): a stale local list made the record lookup miss,
//   the TYPE_CREATE branch was skipped silently, and a "starting" session
//   sat blank until the stall detector recycled the WS. Fix: refetch the
//   session list on a miss and re-check WS ownership.
// - Audit #1 (2026-09-11): the spawn parameters must come ONLY from this
//   browser's local create intent (agent pending #211, or the human
//   _registerLocalCreate record) — NEVER from the server record, which a
//   compromised omts can rewrite to manufacture an encrypted spawn. A
//   session without local intent is NOT spawned (it stays "starting" for
//   the stall detector); the server record remains a lifecycle hint whose
//   status gate keeps already-started sessions from re-firing.
//
// Source-level structural checks, matching the idiom of
// multi_observer_session_key.test.js (e2e.js is a mixin, not importable).

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

function extractMethod(src, name) {
    const re = new RegExp(`${name}\\s*\\([^)]*\\)\\s*\\{([\\s\\S]*?)\\n    \\}`);
    const m = src.match(re);
    return m ? m[1] : null;
}

describe('TYPE_CREATE on session-key install follows local create intent', () => {
    const body = extractMethod(e2eSrc, 'async _e2eHandleSessionKey');

    it('method exists', () => {
        expect(body).not.toBeNull();
    });

    it('refetches the session list when the local lookup misses', () => {
        // The status gate needs the record; a stale list must not skip the
        // whole decision silently.
        expect(body).toMatch(/let sess = this\.sessions\?\.find\(s => s\.id === sessionId\);/);
        expect(body).toMatch(/if \(!sess\) \{\s*await this\.fetchSessions\(\);/);
        expect(body).toMatch(/sess = this\.sessions\?\.find\(s => s\.id === sessionId\);/);
    });

    it('re-checks WS ownership after the refetch await', () => {
        // The await can straddle a reconnect; the create must not fire on a
        // WS the session entry no longer owns.
        expect(body).toMatch(
            /if \(!sess\) \{\s*await this\.fetchSessions\(\);\s*if \(!this\._e2eOwnsSessionWs\(sessionId, session, ws\)\) return;/
        );
    });

    it('SECURITY: never reads cmd/args/cwd/env off the server record', () => {
        // The old trust ("server record is authoritative") let a compromised
        // omts manufacture an encrypted spawn by rewriting the record.
        expect(body).not.toMatch(/sess\.cmd/);
        expect(body).not.toMatch(/sess\.args/);
        expect(body).not.toMatch(/sess\.cwd/);
        expect(body).not.toMatch(/sess\.env/);
    });

    it('SECURITY: spawns only from the agent pending or the local create record', () => {
        expect(body).toMatch(/const pendingCreate = this\._agentPendingCreateFor\?\.\(sessionId\) \|\| null;/);
        expect(body).toMatch(/this\._peekLocalCreate\(sessionId\)/);
        // Both createOpts builders must be fed from the local sources; the
        // name field of a human create is the user-typed one (no cmd fallback).
        expect(body).toMatch(/cmd: localCreate\.cmd \|\| ''/);
        expect(body).toMatch(/name: localCreate\.name \|\| ''/);
    });

    it('SECURITY: no local intent — no TYPE_CREATE (explicit skip)', () => {
        expect(body).toMatch(/no local create intent for/);
        expect(body).toMatch(/NOT spawning from the server record/);
    });

    it('SECURITY: the intent must match the session device (round-2 re-route pin)', () => {
        // A record for device A must never fire on a session omts re-pointed
        // to trusted device B.
        expect(body).toMatch(/localCreate\.deviceId !== sess\.device_id/);
        expect(body).toMatch(/refusing to spawn on a re-routed device/);
    });

    it('SECURITY: a sent intent is consumed — one execution per confirmation', () => {
        // Retained records would let a compromised omts re-fire the spawn
        // after the PTY exited (omtc deregisters on exit; a resend within the
        // TTL would re-execute). The record must be dropped once the frame
        // is handed to a transport.
        expect(body).toMatch(/_forgetLocalCreate\?\.\(sessionId\)/);
        expect(body).toMatch(/now consumed/);
    });

    it('keeps the intent when the frame was not even enqueued', () => {
        // _sendCreate returns false (without throwing) when the socket is
        // already gone or the E2E key is missing. The old unconditional
        // forget burned the user's confirmation and left the session
        // starting with no TYPE_CREATE on the device.
        expect(body).toMatch(/enqueued = this\._sendCreate\(sessionId, createOpts, entry2\?\.ws\)/);
        expect(body).toMatch(/TYPE_CREATE not enqueued/);
        expect(body).toMatch(/keeping the local create intent for the next handshake/);
        // Consumption stays at ENQUEUE time (one execution per confirmation):
        // delaying it to the async settle would let two windows both spend
        // the same confirmation.
        expect(body).not.toMatch(/onSettled/);
    });

    it('still gates on the record status when a record exists', () => {
        // A record that already left "starting" must not re-fire a create.
        expect(body).toMatch(/sess\.status === 'starting' \|\| !sess\.status/);
    });
});

// Issue #211: agent creation nonce — structural contracts for the
// wire/codec layer, matching the source-check idiom of
// multi_observer_session_key.test.js / e2e_create_stale_session_list.test.js
// (e2e.js, proto.js and terminal.js are mixins, not importable).
//
// Behavioral matrix (materialize-only-on-ack-match, keep/revoke, late acks,
// timeouts) lives in agent/agent_created_session_binding.test.js against the
// importable tools.js functions.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const read = (f) => readFileSync(join(__dirname, '..', f), 'utf-8');
const e2eSrc = read('e2e.js');
const protoSrc = read('proto.js');
const terminalSrc = read('terminal.js');
const makefileSrc = readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');

describe('#211 TYPE_CREATE carries the agent nonce and local params', () => {
    it('e2e consults the pending creation before sending TYPE_CREATE', () => {
        expect(e2eSrc).toMatch(/const pendingCreate = this\._agentPendingCreateFor\?\.\(sessionId\)/);
        // pending hit → the frame uses the REMEMBERED params + nonce, never
        // the (relay-controlled) session record
        expect(e2eSrc).toMatch(/\{ \.\.\.pendingCreate\.params, cols, rows, nonce: pendingCreate\.nonce \}/);
    });

    it('an abandoned agent creation never falls back to the record params (codex round-2 P1-C)', () => {
        expect(e2eSrc).toMatch(/this\._agentCreateAbandoned\?\.\(sessionId\) === true/);
        // peek FIRST (it marks just-expired pendings abandoned), then the
        // abandoned guard decides before any record-params fallback
        expect(e2eSrc).toMatch(
            /_agentPendingCreateFor\?\.\(sessionId\)[\s\S]*?_agentCreateAbandoned\?\.\(sessionId\)/);
    });

    it('the starting-only gate remains, and non-agent spawns read the LOCAL intent (audit #1)', () => {
        expect(e2eSrc).toMatch(/sess\.status === 'starting' \|\| !sess\.status/);
        // Audit #1 (2026-09-11): the record's params are gone; a human
        // create spawns from the local create-intent record instead.
        expect(e2eSrc).toMatch(/cmd: localCreate\.cmd \|\| ''/);
        expect(e2eSrc).not.toMatch(/cmd:\s+sess\.cmd\s+\|\| ''/);
    });

    it('_sendCreate encodes createNonce only when a nonce is present', () => {
        expect(protoSrc).toMatch(/opts\.nonce && opts\.nonce\.length \? \{ createNonce: opts\.nonce \} : \{\}/);
    });

    it('session_create registers the pending creation with a 32-byte nonce', () => {
        const toolsSrc = read('agent/tools.js');
        expect(toolsSrc).toMatch(/registerPendingCreate\(app, session\.id, \{/);
        expect(toolsSrc).toMatch(/crypto\.getRandomValues\(new Uint8Array\(32\)\)/);
        // registration happens BEFORE attach so the spawn frame carries it
        expect(toolsSrc).toMatch(
            /registerPendingCreate\(app, session\.id, \{[\s\S]*?\}\);[\s\S]*?await ensureAttached\(app, session\.id, \{/);
    });

    it('abort on every exit path revokes an ack-raced binding, scoped to our nonce (P1-B)', () => {
        const toolsSrc = read('agent/tools.js');
        expect(toolsSrc).toMatch(/revokeAgentBinding\(state, session\.id, myNonceB64\)/);
        // the finally-block backstop, after the mid-outcome check
        expect(toolsSrc).toMatch(
            /if \(pending && signal && signal\.aborted\) \{\s*revokeAgentBinding\(state, session\.id, myNonceB64\);/);
    });
});

describe('#211 TYPE_CREATE_ACK is Class-A-only and routed to the agent layer', () => {
    it('the E2E-decrypted decoder maps TYPE_CREATE_ACK and decodes CreateAckBody', () => {
        expect(protoSrc).toMatch(/\[P\.MsgType\.TYPE_CREATE_ACK\]: 'create_ack'/);
        expect(protoSrc).toMatch(/P\.CreateAckBody\.decode\(body\)/);
        expect(protoSrc).toMatch(/msg\._createAckNonce = b\.createNonce/);
        expect(protoSrc).toMatch(/msg\._createSpawned = b\.spawned === true/);
    });

    it('the plaintext decoder does NOT recognize it (forged copies drop as unknown)', () => {
        // Exactly one occurrence: the _decodeMessageBody typeMap. A second
        // in _decodeMessage would let an unencrypted relay frame reach the
        // ack matrix.
        const occurrences = protoSrc.split("[P.MsgType.TYPE_CREATE_ACK]").length - 1;
        expect(occurrences).toBe(1);
    });

    it('_processTerminalMessage routes create_ack to the agent hook and stops', () => {
        expect(terminalSrc).toMatch(
            /msg\.type === 'create_ack'[\s\S]*?this\._agentHandleCreateAck\?\.\(sessionId, msg\);[\s\S]*?return;/);
    });
});

describe('#211 assemble pipeline exports the new pending-create API', () => {
    it('window.__omtAgentTools exposes register/pending/ack functions', () => {
        expect(makefileSrc).toMatch(
            /registerPendingCreate, agentPendingCreateFor, handleAgentCreateAck, markCreateAbandoned, isCreateAbandoned/);
    });
});

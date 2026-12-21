// Regression guards for the qwen-review offline state-machine fixes.
//
//   BUG 1 (frontend): `device_reconnected` used to unconditionally clear the
//   overlay + re-attach WS, even on sessions already in 'exited'/'error'
//   (terminal) state. That stomped the "Session has ended" overlay and tried
//   to re-attach a session that the server had declared dead.
//
// Strategy: these are source-pattern tests (same pattern as the neighboring
// reconnect_ux / stall_wiring tests). They enforce the invariants at the
// source level so a future edit that regresses the guard will fail CI.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

describe('offline state — exited overlay must survive device_reconnected', () => {
    it('marks exited sessions with entry.ended = true', () => {
        // In the status handler, status==='exited' must set entry.ended.
        const exitedBranch = termSrc.match(
            /status\s*===\s*['"]exited['"][\s\S]{0,400}?entry\.ended\s*=\s*true/
        );
        expect(exitedBranch).not.toBeNull();
    });

    it('marks error sessions with entry.ended = true', () => {
        const errorBranch = termSrc.match(
            /status\s*===\s*['"]error['"][\s\S]{0,400}?entry\.ended\s*=\s*true/
        );
        expect(errorBranch).not.toBeNull();
    });

    it('device_reconnected early-returns when entry.ended is true', () => {
        // Slice from the device_reconnected branch header to the next
        // `else if (msg.type ===` to get the whole handler body.
        const start = termSrc.search(/msg\.type\s*===\s*['"]device_reconnected['"]/);
        expect(start).toBeGreaterThanOrEqual(0);
        const rest = termSrc.slice(start);
        const nextBranch = rest.search(/\}\s*else\s*if\s*\(\s*msg\.type\s*===/);
        expect(nextBranch).toBeGreaterThan(0);
        const body = rest.slice(0, nextBranch);

        // The guard must appear before _detachSession / _attachSession.
        const guardIdx = body.search(/if\s*\(\s*entry\.ended\s*\)\s*\{[\s\S]{0,200}?return;/);
        const detachIdx = body.search(/_detachSession\(/);
        expect(guardIdx).toBeGreaterThanOrEqual(0);
        expect(detachIdx).toBeGreaterThanOrEqual(0);
        expect(guardIdx).toBeLessThan(detachIdx);
    });
});

describe('offline state — status=offline produces sticky overlay', () => {
    it('handles status==="offline" with a setConnected(false) + overlay', () => {
        const start = termSrc.indexOf("if (msg.status === 'offline')");
        expect(start).toBeGreaterThanOrEqual(0);
        const end = termSrc.indexOf("} else if (msg.status === 'running')", start);
        expect(end).toBeGreaterThan(start);
        const body = termSrc.slice(start, end);
        expect(body).toContain('setConnected(false)');
        expect(body).toContain('overlay_device_offline');
    });
});

describe('waiting for an offline device on an existing relay', () => {
    const methods = new Function('WebSocket', 'document', 'return class { ' + termSrc + '\n}')(
        { OPEN: 1, CONNECTING: 0 }, { visibilityState: 'visible' },
    ).prototype;

    function setup() {
        const ws = { readyState: 1 };
        const entry = { ws, wsNodeId: 1 };
        const calls = [];
        const ctx = {
            terminals: { sid: entry },
            _p2pDataPlaneAlive: () => false,
            _finishReconnectAttempt: () => calls.push('end attempt'),
            _resetUserWaitGeneration: () => {},
            _resetSessionLoading: () => calls.push('end loading'),
            _stopNodeRequery: methods._stopNodeRequery,
            _terminalT: key => key,
            _beginSessionLoading: () => calls.push('begin loading'),
            _startSessionCrypto: (_, __, socket) => calls.push(socket),
            _resumeOfflineRelay: methods._resumeOfflineRelay,
        };
        methods._waitForOfflineRelay.call(ctx, 'sid', entry);
        return { ws, entry, calls, ctx };
    }

    it('stops the old loading budget and authenticates on the same WS when the node comes back', async () => {
        const { ws, entry, calls, ctx } = setup();
        expect(calls).toEqual(['end attempt', 'end loading']);
        ctx.api = async () => ({ node_id: 1, device_online: true });
        await methods._nodeRequeryTick.call(ctx, 'sid', entry);
        expect(calls).toEqual(['end attempt', 'end loading', 'begin loading', ws]);
        expect(entry.ws).toBe(ws);
    });

    it('never acts on a re-query reply after a replacement WS has arrived', async () => {
        const { entry, calls, ctx } = setup();
        let reply;
        ctx.api = () => new Promise(resolve => { reply = resolve; });
        const pending = methods._nodeRequeryTick.call(ctx, 'sid', entry);
        entry.ws = { readyState: 1 };
        reply({ node_id: 1, device_online: true });
        await pending;
        expect(calls).toEqual(['end attempt', 'end loading']);
    });
});

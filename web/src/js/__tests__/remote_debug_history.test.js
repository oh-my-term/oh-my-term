import { describe, it, expect } from 'vitest';
import { buildRemoteDebugCommandHandlers } from '../remote_debug.js';

describe('remote debug operation history command', () => {
    it('returns page-memory xterm operation history without omts upload', async () => {
        const historyDump = {
            sessionId: 'sid',
            capacity: 2,
            totalMessages: 3,
            evictedCount: 1,
            startSeq: 2,
            endSeq: 3,
            entries: [{ seq: 3, operation: 'tracked-write' }],
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: { sessionId: 'sid' } },
            _terminalOperationHistory: {
                dump: (sessionId) => ({ ...historyDump, sessionId }),
            },
        };

        const handlers = buildRemoteDebugCommandHandlers({ app });
        const result = await handlers.dumpXtermOperationHistory({ sessionId: 'sid' });

        expect(result.sessionId).toBe('sid');
        expect(result.totalMessages).toBe(3);
        expect(result.evictedCount).toBe(1);
        expect(result.entries).toEqual([{ seq: 3, operation: 'tracked-write' }]);
    });
});

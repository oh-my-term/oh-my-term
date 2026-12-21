// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');

function extractMethodBody(name) {
    const marker = `\n    ${name}(`;
    const start = terminalSrc.indexOf(marker);
    expect(start).toBeGreaterThanOrEqual(0);
    const open = terminalSrc.indexOf('{', start);
    let depth = 0;
    for (let i = open; i < terminalSrc.length; i += 1) {
        if (terminalSrc[i] === '{') depth += 1;
        if (terminalSrc[i] === '}') {
            depth -= 1;
            if (depth === 0) return terminalSrc.slice(open + 1, i);
        }
    }
    throw new Error(`method not closed: ${name}`);
}

function makeMethod(name, args) {
    return new Function(...args, extractMethodBody(name));
}

describe('terminal input filtering', () => {
    function makeApp() {
        return {
            modifiers: {},
            _recordTerminalOperation: vi.fn(),
            _terminalInputPath: makeMethod('_terminalInputPath', ['sessionId', 'entry']),
            _filterTerminalQueries: makeMethod(
                '_filterTerminalQueries',
                ['data', 'options'],
            ),
            _sendInput: vi.fn(),
        };
    }

    function makeEntry(phase = 'live') {
        return {
            ws: { readyState: WebSocket.OPEN },
            snapshotReplay: {
                phase,
                recordOutboundData: vi.fn(),
            },
        };
    }

    it('forwards live xterm cursor position reports back to the PTY', () => {
        globalThis.WebSocket = { OPEN: 1 };
        const handleTerminalData = makeMethod('_handleTerminalData', ['sessionId', 'data', 'entry']);
        const app = makeApp();
        const entry = makeEntry('live');

        handleTerminalData.call(app, 'sid', '\x1b[11;1R', entry);

        expect(app._sendInput).toHaveBeenCalledWith('sid', '\x1b[11;1R', entry.ws);
        expect(entry.snapshotReplay.recordOutboundData).toHaveBeenCalledWith(
            '\x1b[11;1R',
            { filtered: '\x1b[11;1R', sentData: '\x1b[11;1R', sent: true },
        );
    });

    it('forwards live xterm device attribute responses back to the PTY', () => {
        globalThis.WebSocket = { OPEN: 1 };
        const handleTerminalData = makeMethod('_handleTerminalData', ['sessionId', 'data', 'entry']);
        const app = makeApp();
        const entry = makeEntry('live');

        handleTerminalData.call(app, 'sid', '\x1b[?1;2c\x1b[>0;276;0c', entry);

        expect(app._sendInput).toHaveBeenCalledWith('sid', '\x1b[?1;2c\x1b[>0;276;0c', entry.ws);
    });

    it('still filters cursor position reports generated during snapshot replay', () => {
        globalThis.WebSocket = { OPEN: 1 };
        const handleTerminalData = makeMethod('_handleTerminalData', ['sessionId', 'data', 'entry']);
        const app = makeApp();
        const entry = makeEntry('snapshot_writing');

        handleTerminalData.call(app, 'sid', '\x1b[11;1R', entry);

        expect(app._sendInput).not.toHaveBeenCalled();
        expect(entry.snapshotReplay.recordOutboundData).toHaveBeenCalledWith(
            '\x1b[11;1R',
            { filtered: null, sent: false },
        );
    });

    it('continues to drop terminal query sequences', () => {
        const filterTerminalQueries = makeMethod('_filterTerminalQueries', ['data', 'options']);

        expect(filterTerminalQueries('\x1b[6n', { allowResponses: true })).toBeNull();
        expect(filterTerminalQueries('\x1b[c', { allowResponses: true })).toBeNull();
        expect(filterTerminalQueries('\x1b]10;?\x07', { allowResponses: true })).toBeNull();
    });

    it('preserves regular input while stripping queries and forwarding live responses', () => {
        const filterTerminalQueries = makeMethod('_filterTerminalQueries', ['data', 'options']);

        expect(filterTerminalQueries('a\x1b[6nb\x1b[11;1Rc', { allowResponses: true }))
            .toBe('ab\x1b[11;1Rc');
    });

    it('filters unknown cursor position reports during snapshot replay', () => {
        const filterTerminalQueries = makeMethod('_filterTerminalQueries', ['data', 'options']);

        expect(filterTerminalQueries('a\x1b[?Rb', { allowResponses: false })).toBe('ab');
    });
});

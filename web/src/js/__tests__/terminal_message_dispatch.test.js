import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start);
    let depth = 0;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

describe('terminal message dispatch with snapshot replay', () => {
    it('routes output and snapshot_begin through the per-session replay controller', () => {
        const body = extractMethod(terminalSrc, '    _processTerminalMessage(sessionId, msg, entry)');
        expect(body).not.toBeNull();
        expect(body).toMatch(/snapshotReplay\.handleOutput/);
        expect(body).toMatch(/snapshotReplay\.handleLiveOutput/);
        expect(body).toMatch(/snapshotReplay\?\.begin/);
        expect(body).not.toMatch(/initialBuffer\.push/);
        expect(body).not.toMatch(/entry\.initialLoad\s*=\s*true/);
    });

    it('delivers directory replies and CWD updates for a pane in a background Split View', () => {
        const body = extractMethod(terminalSrc, '    _processTerminalMessage(sessionId, msg, entry)');
        const process = new Function(`return ({ ${body} })._processTerminalMessage;`)();
        const replies = [];
        const cwdUpdates = [];
        const app = {
            currentSessionId: 'keyboard',
            _activeFilesSessionId: 'keyboard',
            _splitView: { panes: new Map([['keyboard', {}]]) },
            _splitPane: sid => sid === 'file-owner' ? {} : undefined,
            _handleFileMessage: msg => replies.push(msg),
            _handleFilesCwd: msg => cwdUpdates.push(msg),
        };
        const files = { type: 'file_list_resp', session_id: 'file-owner', _req_id: 'list-1' };
        const cwd = { type: 'files_cwd', session_id: 'file-owner', cwd: '/tmp' };
        process.call(app, 'file-owner', files, {});
        process.call(app, 'file-owner', cwd, {});
        process.call(app, 'unrelated', { ...files, session_id: 'unrelated' }, {});
        expect(replies).toEqual([files]);
        expect(cwdUpdates).toEqual([cwd]);
    });
});

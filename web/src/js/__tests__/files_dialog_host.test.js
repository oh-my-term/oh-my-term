// @vitest-environment jsdom
import { describe, it, expect, vi, afterEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const App = fragmentClass(...['files', 'utils', 'e2e'].map(name => readSource('js/' + name + '.js')));
function setup() {
    const app = new App();
    app.tHtml = key => key;
    app.currentSessionId = 'b';
    app._activeFilesSessionId = 'a';
    const panel = document.createElement('div');
    panel.className = 'files-panel-body';
    const root = panel.appendChild(document.createElement('div'));
    root.className = 'files-instance';
    document.body.append(panel);
    app.terminals = { a: { files: { root } } };
    const terminal = document.body.appendChild(document.createElement('div'));
    app._splitPane = () => ({ terminal });
    app._splitView = { filePanels: new Map([['a', { sid: 'a', files: { root } }]]) };
    return { app, root, terminal };
}

afterEach(() => document.body.replaceChildren());

describe('file window dialogs', () => {
    it('keeps the transfer in its own window and collapses without cancelling on close', () => {
        const { app, root, terminal } = setup();
        const onCollapse = vi.fn(), onCancel = vi.fn();
        app.showProgress('Downloading', { sessionId: 'a', filename: 'report.xlsx', onCollapse, onCancel });
        expect(root.querySelector('[data-progress-bar]')).toBeTruthy();
        expect(terminal.children).toHaveLength(0);
        app._closeFileDialogs(root);
        expect(onCollapse).toHaveBeenCalledOnce();
        expect(onCancel).not.toHaveBeenCalled();
        expect(root.children).toHaveLength(0);
    });

    it('closes file confirmations locally and keeps unrelated session dialogs in the terminal', async () => {
        const { app, root, terminal } = setup();
        const confirm = app._fileConfirm('Delete', 'report.xlsx');
        expect(root.querySelector('.modal-overlay')).toBeTruthy();
        app._closeFileDialogs(root);
        expect(await confirm).toBe(false);
        const other = app.showMessage('Session', 'Notice', 'info', 'a');
        expect(terminal.querySelector('.modal-overlay')).toBeTruthy();
        terminal.querySelector('#_msgOk').click();
        await other;
    });
});

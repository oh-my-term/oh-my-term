// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));

function loadFrom(file, marker) {
    const src = readFileSync(join(__dirname, '..', file), 'utf8');
    const start = src.indexOf(marker);
    if (start < 0) throw new Error('marker not found in ' + file);
    return src.slice(start);
}

const showPromptSrc = loadFrom('utils.js', 'showPrompt(title, message, options = {}) {');
const renameSrc = loadFrom('sessions.js', 'async renameSession(anchor) {');

function makePromptApp() {
    const App = new Function(`
        return class PromptHarness {
            escHtml(v) { return String(v); }
            escAttr(v) { return String(v); }
            tHtml(k) { return k; }
            ${showPromptSrc}
        };`)();
    return new App();
}

function makeRenameApp({ checked, name }) {
    const App = new Function(`
        return class RenameHarness {
            constructor() {
                this.sent = [];
                this.renamedWith = null;
                this._sessionT = (k) => k;
                this._sessionTHtml = (k) => k;
                this._mockChecked = ${JSON.stringify(checked)};
                this._mockName = ${JSON.stringify(name)};
            }
            hideContextMenu() {}
            showPrompt(_title, _message, opts) {
                opts.checkbox.checked = this._mockChecked;
                return Promise.resolve(this._mockName);
            }
            ${renameSrc}
            _submitSessionRename(id, trimmed) { this.renamedWith = [id, trimmed]; return Promise.resolve(); }
            _handleTerminalData(sessionId, data) { this.sent.push([sessionId, data]); }
        };`)();
    return new App();
}

beforeEach(() => { globalThis.localStorage.clear(); });

describe('showPrompt checkbox plumbing', () => {
    it('renders the row and writes the final state back into options.checkbox', async () => {
        const app = makePromptApp();
        const opts = { checkbox: { labelHtml: 'also do the thing', checked: false } };
        const p = app.showPrompt('t', 'm', opts);
        const modal = document.querySelector('.modal-overlay');
        const box = modal.querySelector('#_promptCheckbox');
        expect(box).toBeTruthy();
        expect(modal.textContent).toContain('also do the thing');
        expect(box.checked).toBe(false);
        box.checked = true;
        modal.querySelector('#_promptInput').value = 'x';
        modal.querySelector('#_promptOk').onclick();
        await expect(p).resolves.toBe('x');
        expect(opts.checkbox.checked).toBe(true);
    });

    it('unchecking before submit is honored too', async () => {
        const app = makePromptApp();
        const opts = { checkbox: { labelHtml: 'L', checked: true } };
        const p = app.showPrompt('t', 'm', opts);
        const modal = document.querySelector('.modal-overlay');
        modal.querySelector('#_promptCheckbox').checked = false;
        modal.querySelector('#_promptInput').value = 'y';
        modal.querySelector('#_promptOk').onclick();
        await p;
        expect(opts.checkbox.checked).toBe(false);
    });

    it('the "?" help button toggles a popover with helpHtml and closes on outside click', async () => {
        const app = makePromptApp();
        const opts = { checkbox: { labelHtml: 'L', helpHtml: 'useful explanation', checked: false } };
        const p = app.showPrompt('t', 'm', opts);
        const modal = document.querySelector('.modal-overlay');
        const helpBtn = modal.querySelector('#_promptCheckboxHelp');
        expect(helpBtn).toBeTruthy();
        expect(modal.querySelector('#_promptCheckboxHelpPop')).toBeNull();
        helpBtn.onclick(new MouseEvent('click', { bubbles: true }));
        const pop = modal.querySelector('#_promptCheckboxHelpPop');
        expect(pop).toBeTruthy();
        expect(pop.textContent).toContain('useful explanation');
        // toggle again closes
        helpBtn.onclick(new MouseEvent('click', { bubbles: true }));
        expect(modal.querySelector('#_promptCheckboxHelpPop')).toBeNull();
        // reopen, then a click elsewhere in the modal closes it
        helpBtn.onclick(new MouseEvent('click', { bubbles: true }));
        expect(modal.querySelector('#_promptCheckboxHelpPop')).toBeTruthy();
        modal.querySelector('#_promptInput').dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(modal.querySelector('#_promptCheckboxHelpPop')).toBeNull();
        modal.querySelector('#_promptOk').onclick();
        await p;
    });
});

describe('renameSession "/rename" forwarding', () => {
    const seed = (app) => {
        app.sessions = [{ id: 's1', name: 'old' }];
        app.contextSessionId = 's1';
        app.terminals = { s1: {} };
    };

    it('checked sends "/rename <name>" then Enter alongside the server rename (no bracketed paste)', async () => {
        vi.useFakeTimers();
        try {
            const app = makeRenameApp({ checked: true, name: 'my codex' });
            seed(app);
            await app.renameSession();
            // codex treats a CR in the same input burst as pasted text (its
            // paste-burst Enter suppression window); the fallback path keeps
            // the Enter as its own write, past that window.
            expect(app.sent).toEqual([['s1', '/rename my codex']]);
            vi.advanceTimersByTime(250);
            expect(app.sent).toEqual([['s1', '/rename my codex'], ['s1', '\r']]);
            expect(app.renamedWith).toEqual(['s1', 'my codex']);
            expect(globalThis.localStorage.getItem('omtRenameSendCommand')).toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });

    it('uses a bracketed paste plus a separate Enter when the TUI enabled it', async () => {
        const app = makeRenameApp({ checked: true, name: 'codex thread' });
        seed(app);
        app.terminals.s1 = { term: { modes: { bracketedPasteMode: true } } };
        const entry = app.terminals.s1;
        await app.renameSession();
        // One paste event followed by an Enter key event: codex's burst
        // detector never sees a fast key stream, so the Enter submits.
        expect(app.sent).toEqual([
            ['s1', '\x1b[200~/rename codex thread\x1b[201~'],
            ['s1', '\r'],
        ]);
        expect(app.renamedWith).toEqual(['s1', 'codex thread']);
        expect(app.terminals.s1).toBe(entry);
    });

    it('the delayed fallback Enter is dropped when the session was replaced', async () => {
        vi.useFakeTimers();
        try {
            const app = makeRenameApp({ checked: true, name: 'gone' });
            seed(app);
            await app.renameSession();
            app.terminals.s1 = {};
            vi.advanceTimersByTime(250);
            expect(app.sent).toEqual([['s1', '/rename gone']]);
        } finally {
            vi.useRealTimers();
        }
    });

    it('unchecked sends nothing to the PTY', async () => {
        const app = makeRenameApp({ checked: false, name: 'plain' });
        seed(app);
        await app.renameSession();
        expect(app.sent).toEqual([]);
        expect(app.renamedWith).toEqual(['s1', 'plain']);
        expect(globalThis.localStorage.getItem('omtRenameSendCommand')).toBeNull();
    });

    it('a detached session disables the checkbox and never forwards', async () => {
        const app = makeRenameApp({ checked: false, name: 'renamed anyway' });
        app._isSessionAttached = () => false;
        app._seenCheckboxOpts = null;
        const origPrompt = app.showPrompt.bind(app);
        app.showPrompt = (t, m, opts) => { app._seenCheckboxOpts = opts.checkbox; return origPrompt(t, m, opts); };
        seed(app);
        await app.renameSession();
        expect(app._seenCheckboxOpts.disabled).toBe(true);
        expect(app._seenCheckboxOpts.helpHtml).toContain('session_rename_send_command_unavailable');
        expect(app.sent).toEqual([]);
        expect(app.renamedWith).toEqual(['s1', 'renamed anyway']);
    });

    it('an empty name submits nothing at all', async () => {
        const app = makeRenameApp({ checked: true, name: '   ' });
        seed(app);
        await app.renameSession();
        expect(app.sent).toEqual([]);
        expect(app.renamedWith).toBeNull();
    });
});

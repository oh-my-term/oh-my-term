// showTypeToConfirm (utils.js): the delete-device guard. The danger button
// stays disabled until the trimmed input equals the expected device name —
// an Enter that would submit must be refused, including mid-IME.

import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const utilsSrc = readSource('js/utils.js');

function loadApp(doc) {
    const harnessSrc = `
        class Harness {
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            _emitCdpEvent = vi.fn();
            ${utilsSrc}
        }
        return new Harness();
    `;
    return new Function('vi', harnessSrc)(vi);
}

function inputEvents(dom) {
    return dom.window;
}

describe('showTypeToConfirm', () => {
    it('enables the danger confirm only on an exact (trimmed) name match', async () => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>');
        globalThis.document = dom.window.document;
        globalThis.window = dom.window;
        const app = loadApp();
        const promise = app.showTypeToConfirm('Delete Device', 'Type the name:', 'build-box', {
            confirmLabel: 'Delete',
        });

        const ok = document.getElementById('_typeConfirmYes');
        const input = document.getElementById('_typeConfirmInput');
        expect(ok.disabled).toBe(true);

        input.value = 'build-bo';
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        expect(ok.disabled).toBe(true);

        input.value = ' build-box ';
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        expect(ok.disabled).toBe(false);

        input.value = 'Build-Box'; // case-sensitive
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        expect(ok.disabled).toBe(true);

        input.value = 'build-box';
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        ok.click();
        await expect(promise).resolves.toBe(true);
        expect(document.getElementById('_typeConfirmYes')).toBeNull();
    });

    it('an Enter mid-IME-composition does not submit even when the name matches', async () => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>');
        globalThis.document = dom.window.document;
        globalThis.window = dom.window;
        const app = loadApp();
        const promise = app.showTypeToConfirm('Delete Device', 'Type the name:', 'dev-1', {});

        const input = document.getElementById('_typeConfirmInput');
        input.value = 'dev-1';
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));

        // IME committing Enter: keyCode 229 / isComposing.
        const imeEnter = new dom.window.KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true, cancelable: true });
        Object.defineProperty(imeEnter, 'isComposing', { value: true });
        input.dispatchEvent(imeEnter);

        // The modal stays up; resolving via cancel proves it never submitted.
        document.getElementById('_typeConfirmNo').click();
        await expect(promise).resolves.toBe(false);
    });

    it('backdrop click and cancel resolve false; CDP registers the modal', async () => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>');
        globalThis.document = dom.window.document;
        globalThis.window = dom.window;
        window.__omt_cdp = { history: [], _modalQueue: [], _modalWaiters: [], pending: null, _dismiss: null };
        const app = loadApp();
        const promise = app.showTypeToConfirm('Delete Device', 'Type the name:', 'dev-1', {});

        expect(window.__omt_cdp.pending.type).toBe('type_to_confirm');
        expect(app._emitCdpEvent).toHaveBeenCalledWith('modal_shown', { type: 'type_to_confirm', title: 'Delete Device' });

        document.querySelector('.modal-overlay').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        await expect(promise).resolves.toBe(false);
        expect(window.__omt_cdp.pending).toBeNull();
        delete window.__omt_cdp;
    });
});

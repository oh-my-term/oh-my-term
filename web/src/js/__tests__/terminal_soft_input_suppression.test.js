// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { SoftKeyboard } from '../soft_keyboard.js';

const sidebarSrc = readSource('js/sidebar.js');
const terminalSrc = readSource('js/terminal.js');

// 软键盘 v3 是独立组件(soft_keyboard.js),直接实例化测 suppression 语义
function makeKb(suppressed) {
    return new SoftKeyboard({
        isMobile: () => true,
        canSend: () => true,
        send() {},
        requestFit() {},
        syncGeometry() {},
        inputSuppressed: () => suppressed,
        forEachTextarea() {},
        focusTerminal() {},
        jsArg: (v) => JSON.stringify(String(v ?? '')),
    });
}

function makeTextarea() {
    const ta = document.createElement('textarea');
    document.body.appendChild(ta);
    return ta;
}

describe('terminal soft-input suppression', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        delete document.documentElement.dataset.omtImeVisible;
    });

    it('suppresses (inputmode=none + readOnly + blur) while suppressed', () => {
        const ta = makeTextarea();
        ta.focus();
        makeKb(true)._syncInputMode(ta);
        expect(ta.getAttribute('inputmode')).toBe('none');
        expect(ta.readOnly).toBe(true);
        expect(document.activeElement).not.toBe(ta);
    });

    it('restores editable inputmode when nothing suppresses', () => {
        const ta = makeTextarea();
        makeKb(false)._syncInputMode(ta);
        expect(ta.readOnly).toBe(false);
        // Restore normalizes an absent attribute to an explicit "" exactly
        // once, then stays silent on re-syncs (F6 idempotence).
        expect(ta.getAttribute('inputmode')).toBe('');
    });

    it('keeps an open native IME untouched through selection suppression', () => {
        // Keyboard-neutrality of the selection UI: while the IME is visibly
        // open, the focused textarea must keep its focus and its attributes
        // verbatim — any poke collapses the IME, repaints the term area,
        // and drifts the live selection off its handles.
        document.documentElement.dataset.omtImeVisible = '1';
        const ta = makeTextarea();
        ta.focus();
        makeKb('selection')._syncInputMode(ta);
        expect(document.activeElement).toBe(ta);
        expect(ta.readOnly).toBe(false);
        expect(ta.getAttribute('inputmode')).toBeNull();
    });

    it('blurs a focused textarea whose IME is already closed under selection suppression', () => {
        // Back-key dismissal leaves the textarea focused with no IME on
        // screen. Suppression must end in the canonical state (unfocused +
        // inputmode=none + readOnly) so no later accidental refocus can
        // raise a keyboard out of a dismissed one — long-press must stay
        // neutral in BOTH directions.
        document.documentElement.dataset.omtImeVisible = '0';
        const ta = makeTextarea();
        ta.focus();
        makeKb('selection')._syncInputMode(ta);
        expect(document.activeElement).not.toBe(ta);
        expect(ta.readOnly).toBe(true);
        expect(ta.getAttribute('inputmode')).toBe('none');
    });

    it('still blocks soft input for an unfocused textarea under selection suppression', () => {
        const ta = makeTextarea();
        makeKb('selection')._syncInputMode(ta);
        expect(ta.readOnly).toBe(true);
        expect(ta.getAttribute('inputmode')).toBe('none');
        expect(document.activeElement).not.toBe(ta);
    });

    it('still collapses an open IME under freeze suppression', () => {
        const ta = makeTextarea();
        ta.focus();
        makeKb('freeze')._syncInputMode(ta);
        expect(document.activeElement).not.toBe(ta);
        expect(ta.readOnly).toBe(true);
    });

    it('keeps suppression while the host stays suppressed', () => {
        const ta = makeTextarea();
        const kb = makeKb(true);
        kb._syncInputMode(ta);
        expect(ta.readOnly).toBe(true);
        kb._syncInputMode(ta); // 重复 sync(overlay 关闭后 frozen 仍生效的场景)
        expect(ta.readOnly).toBe(true);
    });

    it('performs no DOM writes when re-syncing an already-synced textarea (F6)', () => {
        // Redundant attribute-change on a FOCUSED editable makes Chromium
        // re-evaluate the input connection — observed as IME flicker on the
        // edge-to-edge shell. Idempotent writes are the contract.
        for (const reason of [true, 'selection', 'freeze']) {
            document.body.innerHTML = '';
            delete document.documentElement.dataset.omtImeVisible;
            const ta = makeTextarea();
            const kb = makeKb(reason);
            kb._syncInputMode(ta);
            let writes = 0;
            const obs = new MutationObserver((muts) => { writes += muts.length; });
            obs.observe(ta, { attributes: true, attributeFilter: ['inputmode'] });
            kb._syncInputMode(ta);
            obs.disconnect();
            expect(writes).toBe(0);

            document.body.innerHTML = '';
            const tb = makeTextarea();
            tb.setAttribute('inputmode', 'none');
            tb.readOnly = true;
            const kb2 = makeKb(false);
            kb2._syncInputMode(tb); // restore onto a fully-editable state: no-op
            writes = 0;
            const obs2 = new MutationObserver((m) => { writes += m.length; });
            obs2.observe(tb, { attributes: true, attributeFilter: ['inputmode'] });
            kb2._syncInputMode(tb);
            obs2.disconnect();
            expect(writes).toBe(0);
        }
    });

    it('wires freeze/unfreeze and the overlay lifecycle to the sync', () => {
        expect(sidebarSrc).toMatch(/_freeze\(\)\s*\{[\s\S]*?_syncAllInputModes\?\.\(\)/);
        expect(sidebarSrc).toMatch(/this\._frozenBuffer = \[\];\s*\n\s*this\._updateFreezeUI\(\);\s*\n\s*this\._syncAllInputModes\?\.\(\)/);
        const showIdx = terminalSrc.indexOf('\n    _showTerminalSelectionOverlay(');
        const showBody = terminalSrc.slice(showIdx, terminalSrc.indexOf('_hideTerminalSelectionOverlay({ clear = true, forget = false, keepFrozen = false, keepHandles = false }', showIdx));
        expect(showBody).toMatch(/_syncAllInputModes\?\.\(\)/);
        const hideIdx = terminalSrc.indexOf('_hideTerminalSelectionOverlay({ clear = true, forget = false, keepFrozen = false, keepHandles = false }');
        const hideBody = terminalSrc.slice(hideIdx, terminalSrc.indexOf('async _copyTerminalSelection', hideIdx));
        expect(hideBody).toMatch(/_syncAllInputModes\?\.\(\)/);
        // the long-press drag start suppresses too
        expect(terminalSrc).toMatch(/_longPressSelecting = true;[\s\S]{0,300}_syncAllInputModes\?\.\(\)/);
    });
});

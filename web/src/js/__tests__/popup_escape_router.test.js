// Popup ESC router (user feedback 2026-10-19): with a popup open, ESC must
// close the popup instead of falling through to the terminal (xterm forwards
// \x1b to the PTY). One document-level CAPTURE listener routes ESC to the
// topmost live registration; popups register themselves while shown.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const utilsSrc = readSource('js/utils.js');
const appSrc = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const filesSrc = readSource('js/files.js');
const dropdownSrc = readSource('js/dropdown.js');
const shortcutsSrc = readSource('js/shortcuts.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    const bodyStart = src.indexOf('{', src.indexOf(')', start));
    let depth = 0;
    for (let i = bodyStart; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart, i + 1);
        }
    }
    return null;
}

describe('popup ESC router', () => {
    it('the router installs once, captures on document, and consumes BEFORE the callback', () => {
        const install = extractMethod(utilsSrc, '_installPopupEscapeRouter() {');
        expect(install).toBeTruthy();
        expect(install).toContain('this._popupEscapeRouterInstalled');
        expect(install).toMatch(/document\.addEventListener\('keydown',[\s\S]*?, true\)/);
        expect(install).toMatch(/document\.addEventListener\('keyup',[\s\S]*?, true\)/);
        // Capture + stopImmediatePropagation: plain stopPropagation cannot
        // stop other capture listeners already on document (dropdown menus,
        // the terminal selection menu before its migration).
        expect(install).toContain('event.stopImmediatePropagation()');
        expect(install).toContain('event.preventDefault()');
        // Consume-then-callback ordering: a synchronous close + terminal
        // refocus must not let the same ESC reach xterm.
        const consumeIdx = install.indexOf('event.stopImmediatePropagation()');
        const cbIdx = install.indexOf('popup.onEscape()');
        expect(consumeIdx).toBeGreaterThan(-1);
        expect(cbIdx).toBeGreaterThan(consumeIdx);
        // Dead registrations are dropped on the way to the topmost popup.
        expect(install).toContain('const popup = this._popupEscapeTopLive()');
        // One press, one popup: auto-repeat is swallowed until keyup.
        expect(install).toMatch(/_popupEscSwallowed/);
        const swallowedCheck = install.indexOf('if (this._popupEscSwallowed)');
        const keyupClear = install.indexOf("'Escape') this._popupEscSwallowed = false");
        expect(swallowedCheck).toBeGreaterThan(-1);
        expect(keyupClear).toBeGreaterThan(swallowedCheck);
    });

    it('registration is a stack with an idempotent unregister', () => {
        const register = extractMethod(utilsSrc, '_registerPopupEscape(element, onEscape) {');
        expect(register).toBeTruthy();
        expect(register).toContain('this._popupStack.push(entry)');
        expect(register).toContain('this._popupStack.splice(i, 1)');
        expect(register).toContain('if (unregistered) return;');
    });

    it('keeps a background transfer popup out of the active pane’s Escape route', () => {
        const body = extractMethod(utilsSrc, '_popupEscapeTopLive() {');
        const top = new Function(body.slice(1, -1));
        const popup = (sessionId, { hidden = false, connected = true } = {}) => ({
            element: {
                isConnected: connected,
                closest: selector => selector === '.split-pane'
                    ? { dataset: { sessionId } } : hidden ? {} : null,
            },
        });
        const active = popup('a');
        const closed = popup('a', { connected: false });
        const minimized = popup('a', { hidden: true });
        const background = popup('b');
        const app = { currentSessionId: 'a', _popupStack: [active, closed, minimized, background] };

        expect(top.call(app)).toBe(active);
        expect(app._popupStack).toEqual([active, minimized, background]);
        app.currentSessionId = 'b';
        expect(top.call(app)).toBe(background);
    });

    it('the app installs the router at init and injects the dropdown registrar', () => {
        expect(appSrc).toMatch(/this\._installPopupEscapeRouter\(\);/);
        expect(appSrc).toMatch(/window\.__omtDropdowns\.setPopupRegistrar\(/);
        const install = extractMethod(appSrc, 'async init() {');
        expect(install.indexOf('this._installPopupEscapeRouter();'))
            .toBeGreaterThan(install.indexOf('this._installDataActDelegation();'));
    });

    it('the utils dialog family registers on show and unregisters on dismiss', () => {
        for (const [name, cancelValue] of [
            ['showMessage(title, message, type = \'info\', sessionId, dialogHost)', 'dismiss(undefined)'],
            ['showConfirm(title, message, confirmLabel, cancelLabel, sessionId, alternative, dialogHost)', 'dismiss(false)'],
            ['showPrompt(title, message, options = {})', 'dismiss(null)'],
            // codex round-3 A: these two families were originally missed.
            ['showTypeToConfirm(title, message, expectedText, options = {})', 'dismiss(false)'],
            ['showUnverifiedNameDialog(scope, reason, name)', 'dismiss(null)'],
        ]) {
            const body = extractMethod(utilsSrc, name);
            expect(body, name).toBeTruthy();
            expect(body).toContain('this._registerPopupEscape(modal, () =>');
            expect(body).toContain(cancelValue);
            // unregister is the FIRST thing dismiss does.
            const dismissIdx = body.indexOf('const dismiss = (response) => {');
            const unregIdx = body.indexOf('unreg();', dismissIdx);
            expect(unregIdx).toBeGreaterThan(dismissIdx);
            const removeIdx = body.indexOf('modal.remove();', dismissIdx);
            expect(unregIdx).toBeLessThan(removeIdx);
        }
    });

    it('showProgress: collapse button + X/overlay collapse, close notifies the task, cancel can be disabled for commit', () => {
        const body = extractMethod(utilsSrc, 'showProgress(title, opts = {}) {');
        expect(body).toBeTruthy();
        expect(body).toContain('this._registerPopupEscape(modal, () => {');
        // ESC while running collapses (task-backed downloads); after
        // done/error it closes the result view; never falls through.
        expect(body).toMatch(/if \(finished\) \{ close\(\); return; \}/);
        expect(body).toMatch(/if \(onCollapse\) \{ collapse\(\); return; \}/);
        // A dedicated Collapse button renders only when onCollapse is
        // provided (uploads keep the plain cancel-only form).
        expect(body).toContain("data-progress-collapse");
        expect(body).toMatch(/onCollapse = opts\.onCollapse \|\| null;/);
        // X-equivalent (overlay click) COLLAPSES for task-backed downloads.
        expect(body).toMatch(/if \(e\.target === modal\) collapse\(\)/);
        // EVERY removal path notifies onClose so a task drops its stale
        // modal reference (codex round-1 P2: stale task.modal blocked
        // re-expansion from the row badge).
        expect(body).toMatch(/onClose = opts\.onClose \|\| null;/);
        expect((body.match(/if \(onClose\) onClose\(\);/g) || []).length).toBeGreaterThanOrEqual(2);
        // done()/error() mark the modal finished; the uninterruptible-phase
        // guard disables ONLY cancel (collapse stays live).
        expect(body.match(/finished = true;/g) || []).toHaveLength(2);
        expect(body).toContain('disableCancel: () => {');
        expect(body).not.toMatch(/collapseBtn\.disabled = true/);
    });

    it('the paste-file dialog and the directory picker register ESC as cancel', () => {
        const paste = terminalSrc.indexOf('this._registerPopupEscape(overlay, () => close(null))');
        expect(paste).toBeGreaterThan(-1);
        const picker = filesSrc.indexOf('this._registerPopupEscape(overlay, () => close(null))');
        expect(picker).toBeGreaterThan(-1);
        // close() unregisters first in both.
        expect(terminalSrc).toMatch(/const close = \(value\) => \{ unreg\(\); overlay\.remove\(\); resolve\(value\); \};/);
        expect(filesSrc).toMatch(/const close = \(value\) => \{ unreg\(\); overlay\.remove\(\); resolve\(value\); \};/);
    });

    it('the terminal selection menu migrated from its private capture listener to the registry', () => {
        // Primary path: the shared registration (router hosts).
        const regIdx = terminalSrc.indexOf('this._terminalSelectionMenuKeydown = this._registerPopupEscape(menu, () => dismiss());');
        expect(regIdx).toBeGreaterThan(-1);
        // The legacy private capture listener survives ONLY inside the
        // bare-rig fallback branch (hosts without the router — test
        // harnesses), i.e. it must sit strictly AFTER the registration.
        const legacyIdx = terminalSrc.indexOf("document.addEventListener('keydown', escapeClose, true)");
        expect(legacyIdx).toBeGreaterThan(regIdx);
        // The cleanup path CALLS the stored handle (an unregister function
        // on router hosts, a removeEventListener wrapper on bare rigs).
        expect(terminalSrc).toMatch(/try \{ keydownCloser\(\); \} catch/);
    });

    it('dropdown menus ride the shared router when a registrar is injected; admin keeps the standalone path', () => {
        expect(dropdownSrc).toContain('setPopupRegistrar(fn)');
        expect(dropdownSrc).toMatch(/if \(popupRegistrar\) return;/);
        expect(dropdownSrc).toMatch(/menu\._omtDdEsc = popupRegistrar \? popupRegistrar\(menu, escCloseMenu\) : null;/);
        // Both removal paths release the registration.
        expect(dropdownSrc).toMatch(/if \(menu\._omtDdEsc\) menu\._omtDdEsc\(\);/);
        const closeAll = extractMethod(dropdownSrc, 'function closeAll(except) {');
        expect(closeAll).toContain('menu._omtDdEsc');
    });

    it('the shortcut recorder yields ESC to the router BEFORE consuming the event', () => {
        // codex round-2 #11: this window-capture dispatcher sits ahead of the
        // document router. preventDefault/stopPropagation here would keep the
        // router from ever seeing ESC, so the popup-alive check must run and
        // return first; only a router-less host falls through to the old
        // recorder-cancel behavior.
        const body = extractMethod(shortcutsSrc, '_shortcutRecorderOnKey(ev) {');
        expect(body).toBeTruthy();
        const yieldIdx = body.indexOf('_popupEscapeTopLive()');
        const consumeIdx = body.indexOf('ev.preventDefault()');
        expect(yieldIdx).toBeGreaterThan(-1);
        expect(consumeIdx).toBeGreaterThan(yieldIdx);
    });
});

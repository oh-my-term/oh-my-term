// @vitest-environment jsdom
// #223 Files experience: selection auto-menu with a path-aware
// "View in Files" action, and Copy Path in the file context menu.
// (The #223-1 standalone popup window was replaced by the in-page
// floating Files panel — see files_panel.test.js.)

import { afterEach, describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';
import { pathLikeSelectionText } from '../terminal_path_links.js';
import { fragmentClass, readSource } from './helpers/source.js';

const __dirname = import.meta.dirname;
const pathLinksSrc = readSource('js/terminal_path_links.js');
const terminalSrc = readSource('js/terminal.js');
const appSrc = readSource('js/app.js');
const filesSrc = readSource('js/files.js');
const fileMethods = fragmentClass(filesSrc).prototype;
const shellBridgeSrc = readSource('js/shell_bridge.js');
const i18nSrc = readSource('js/i18n.js');
const stylesSrc = readSource('styles.css');
const bodySrc = readSource('body.html');

afterEach(() => vi.unstubAllGlobals());

describe('path-like selection recognition (#223)', () => {
    // Direct module import: the extracted-method sandbox kept losing the
    // sibling dependencies (pathAnchoredOrShaped, EXPLICIT_PATH_PREFIX) as
    // the recognition grew — the module itself is side-effect-free.
    const fn = pathLikeSelectionText;

    it('accepts absolute, home and relative paths with trailing line numbers', () => {
        expect(fn('/var/log/syslog')).toBe('/var/log/syslog');
        expect(fn('~/notes/todo.md')).toBe('~/notes/todo.md');
        expect(fn('./scripts/build.sh:12')).toBe('./scripts/build.sh');
        expect(fn('/etc/hosts\n')).toBe('/etc/hosts');
        // Bare relatives with path shape (2026-09-24): a slash plus a dot
        // (filename) or a second slash — claude/TUI output names files this
        // way; "and/or"-style prose stays out (see below).
        expect(fn('src/app.js')).toBe('src/app.js');
        expect(fn('web/src/js')).toBe('web/src/js');
        // Windows drive-absolute is a path (normalized as absolute).
        expect(fn('C:/src/app.js')).toBe('C:/src/app.js');
    });

    it('rejects prose, URLs, multi-content-line selections and bare words', () => {
        expect(fn('report final.pdf')).toBeNull();
        expect(fn('https://example.com/a')).toBeNull();
        expect(fn('plainword')).toBeNull();
        expect(fn('and/or')).toBeNull();
        expect(fn('TCP/IP')).toBeNull();
        // Dates and single-slash URI forms stay out of the path shape
        // (codex review 2026-09-24).
        expect(fn('01/02/2026')).toBeNull();
        expect(fn('file:/tmp/a')).toBeNull();
        expect(fn('/etc/hosts\n127.0.0.1 localhost')).toBeNull();
        expect(fn('')).toBeNull();
        expect(fn(null)).toBeNull();
    });
});

describe('selection menu "View in Files" + drag auto-menu (#223)', () => {
    it('the selection overlay grows the path item, wired through navigateTerminalPath', () => {
        // Recognition reads the wrap-aware candidate (hard breaks preserved),
        // never the blanket-folded text that erases line structure.
        expect(terminalSrc).toContain('pathLikeSelectionText(viewFilesText)');
        expect(terminalSrc).toContain('pathCandidateSelectionTextForRange');
        expect(terminalSrc).not.toContain('pathLikeSelectionText(foldedText)');
        expect(terminalSrc).toContain("id = 'terminalSelectionViewFiles'");
        expect(terminalSrc).toContain("this._terminalT('view_in_files')");
        expect(terminalSrc).toContain('pathLinksModule.navigateTerminalPath?.(this, viewFilesPath,');
        // The helper is exposed to terminal.js via the long-press namespace.
        const makeSrc = readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');
        expect(makeSrc).toContain('pathCandidateSelectionTextForRange');
    });

    it('a completed left-button drag selection opens the menu without right-click', () => {
        expect(terminalSrc).toContain('const selectionMouseUp = (e) => {');
        expect(terminalSrc).toContain('openDesktopSelectionMenu(snap, e.clientX, e.clientY)');
        // The gesture is desktop-selection-scoped and never fights the
        // right-click snapshot or the TUI-tracking replay path.
        expect(terminalSrc).toContain('if (!desktopSelectionEnabled()) return;');
        expect(terminalSrc).toContain('if (entry._rightClickSelection) return;');
        expect(terminalSrc).toContain("if (term.modes && term.modes.mouseTrackingMode && term.modes.mouseTrackingMode !== 'none') return;");
        // The listener dies with the terminal entry. Since the 2026-09-20
        // window-capture arbitration the mouseup listener sits on WINDOW
        // (a release landing on the open menu overlay must still refresh
        // it), so dispose removes both capture-phase listeners there.
        expect(terminalSrc).toContain("window.removeEventListener('mouseup', selectionMouseUpCapture, true)");
    });

    it('i18n carries the menu label in en and zh', () => {
        expect(i18nSrc).toContain("view_in_files: { en: 'View in Files', zh: '在 Files 中查看' }");
    });
});

describe('file context menu Copy Path (#223-3)', () => {
    it('menu item and dispatch exist', () => {
        expect(filesSrc).toContain('data-act="file-ctx-copypath"');
        expect(filesSrc).toContain("'file-ctx-copypath': ctxThen((p) => this.copyFilePath(p))");
        expect(i18nSrc).toContain("files_copy_path: { en: 'Copy Path', zh: '复制路径' }");
    });

    it('copyFilePath prefers the shell bridge and reports the copied path', async () => {
        const calls = [];
        const app = {
            _shellInfo: { desktop_shell: true },
            showMessage: vi.fn(),
            showToast: vi.fn(),
            _fileT: (key) => key,
        };
        vi.stubGlobal('__omtShellBridge', {
            writeClipboardText: async (_win, _info, { text }) => { calls.push(text); },
        });
        await fileMethods.copyFilePath.call(app, '/tmp/a.txt');
        expect(calls).toEqual(['/tmp/a.txt']);
        // Success is a non-blocking toast naming the path — never the
        // blocking showMessage modal (a copy needs no second click).
        expect(app.showToast).toHaveBeenCalledWith('copied /tmp/a.txt', 3000);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('copyFilePath surfaces clipboard failures', async () => {
        const app = {
            __proto__: fileMethods,
            _shellInfo: { desktop_shell: false },
            showMessage: vi.fn(),
            _fileT: (key) => key,
        };
        vi.stubGlobal('__omtShellBridge', null);
        vi.stubGlobal('navigator', {
            clipboard: { writeText: async () => { throw new Error('denied'); } },
        });
        await fileMethods.copyFilePath.call(app, '/tmp/a.txt');
        expect(app.showMessage).toHaveBeenCalledWith('error_title', 'denied', 'error');
    });
});

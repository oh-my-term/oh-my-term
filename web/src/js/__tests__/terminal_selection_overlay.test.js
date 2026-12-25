import { readSource } from './helpers/source.js';
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;
const terminalSrc = readSource('js/terminal.js');
const runtimeSrc = readSource('js/terminal_runtime.js');
const keyboardSrc = readSource('js/keyboard.js');
const sidebarSrc = readSource('js/sidebar.js');
const shellBridgeSrc = readSource('js/shell_bridge.js');
const appSrc = readSource('js/app.js');
const filesSrc = readSource('js/files.js');
const stylesSrc = readSource('styles.css');
const makefileSrc = () => readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');

describe('terminal selection overlay wiring (omtn-android)', () => {
    it('gates overlay mode on the android shell environment, not just the UA', () => {
        // Dynamic re-read, not a snapshot: __OMT_SHELL__ arrives late on
        // Android cold start and a frozen boolean stranded the first
        // session without handles/menu/dismiss.
        expect(terminalSrc).toContain('overlayMode = () => androidShellActive() && selectionEnabled');
        expect(terminalSrc).toContain('mobile_shell === true');
        expect(terminalSrc).toContain("platform === 'android'");
        expect(terminalSrc).toContain('shouldEnableLongPressSelection');
    });

    it('suppresses the silent copy-on-selection while the drag is active', () => {
        const handlerIdx = terminalSrc.indexOf('_handleTerminalSelectionChange(entry)');
        expect(handlerIdx).toBeGreaterThan(0);
        // Search from the handler: the global dismiss listener earlier in
        // the file legitimately reuses the same flag as a mid-drag guard.
        const guardIdx = terminalSrc.indexOf('this._longPressSelecting === true', handlerIdx);
        expect(guardIdx).toBeGreaterThan(handlerIdx);
        const getSelectionIdx = terminalSrc.indexOf('entry.term.getSelection()', handlerIdx);
        expect(guardIdx).toBeLessThan(getSelectionIdx);
    });

    it('marks the entry so the Android scroll shim yields during the drag', () => {
        expect(terminalSrc).toContain('entry.longPressSelectionDrag = true');
        expect(runtimeSrc).toContain('isSelectionDragActive');
        // Both the touch and pointer paths must be gated.
        const gateCount = runtimeSrc.split('isSelectionDragActive && isSelectionDragActive()').length - 1;
        expect(gateCount).toBe(2);
    });

    it('swallows xterm Viewport touch-scroll in capture during overlay gestures', () => {
        // xterm registers its own touchmove on .xterm that scrolls by setting
        // viewport.scrollTop directly (bypassing scrollLines and the shim
        // gate). The capture-phase handler on el (.xterm's parent) must stop
        // propagation while an overlay-mode selection gesture is live.
        const captureIdx = terminalSrc.indexOf('}, { capture: true, passive: false });');
        expect(captureIdx).toBeGreaterThan(0);
        const handlerSrc = terminalSrc.slice(terminalSrc.lastIndexOf('el.addEventListener(\'touchmove\'', captureIdx), captureIdx);
        expect(handlerSrc).toContain('if (selectionOverlayActive() && dragging)');
        expect(handlerSrc).toContain('e.stopPropagation()');
        expect(handlerSrc).toContain('e.preventDefault()');
        // Overlay mode absorbs the move entirely (handle-only adjustment);
        // only non-overlay browsers fall through to drag-to-extend.
        expect(handlerSrc).toContain('Non-overlay browsers keep the direct drag-to-extend');
    });

    it('focus guard covers the selection UI itself, not just the term area', () => {
        // mousedown default action is focus-follows-mouse: on a menu item /
        // handle / link chooser it blurs the helper textarea and RETRACTS an
        // open IME (menu lives outside .xterm); inside the term area an
        // accidental refocus RAISES one. The guard must preventDefault on
        // both, while staying android-shell + overlay-presence gated.
        const guardIdx = terminalSrc.indexOf("document.addEventListener('mousedown'");
        expect(guardIdx).toBeGreaterThan(0);
        const guardBody = terminalSrc.slice(guardIdx, terminalSrc.indexOf('}, { capture: true });', guardIdx));
        for (const sel of ['.xterm', '#terminalSelectionMenu', '.term-sel-handle', '[data-terminal-link-chooser]']) {
            expect(guardBody).toContain(`t.closest('${sel}')`);
        }
        expect(guardBody).toContain('e.preventDefault()');
        expect(guardBody).toContain('mobile_shell === true');
        expect(guardBody).toContain("platform === 'android'");
    });

    it('has the selection overlay controls with clipboard fallback and paste-safety reuse', () => {
        expect(terminalSrc).toContain('_showTerminalSelectionOverlay');
        expect(terminalSrc).toContain('_hideTerminalSelectionOverlay');
        expect(terminalSrc).toContain('_copyTerminalSelection');
        expect(terminalSrc).toContain('handleTerminalCopy');
        expect(shellBridgeSrc).toContain('writeClipboardText');
        expect(shellBridgeSrc).toContain('clipboard_write_text');
    });

    it('dismisses the overlay at session/view lifecycle boundaries', () => {
        expect(terminalSrc).toContain('this._hideTerminalSelectionOverlay?.()');
        expect(filesSrc).toContain('this._hideTerminalSelectionOverlay?.()');
        // Session teardown matches by data-session before disposing the term.
        expect(terminalSrc).toMatch(/_destroyTerminal[\s\S]*?terminalSelectionMenu/);
    });

    it('styles the overlay with theme-aware classes, not inline colors', () => {
        expect(stylesSrc).toContain('.term-sel-menu');
        expect(stylesSrc).toContain('body.theme-light .term-sel-menu');
        expect(stylesSrc).toContain('body.android-shell .xterm .xterm-accessibility-tree');
        // The overlay markup must use the semantic class, not inline styles.
        const showIdx = terminalSrc.indexOf('\n    _showTerminalSelectionOverlay(');
        expect(showIdx).toBeGreaterThan(0);
        const methodBody = terminalSrc.slice(showIdx, terminalSrc.indexOf('_hideTerminalSelectionOverlay', showIdx));
        expect(methodBody).not.toMatch(/style\.cssText/);
        expect(methodBody).not.toMatch(/background:/);
    });

    it('adds the android-shell body class from shell info', () => {
        expect(appSrc).toContain("classList.add('android-shell')");
    });

    it('omtn-ios shares the mobile selection overlay model (android OR ios gates)', () => {
        // omtn-ios runs the same selection overlay (highlight + drag handles
        // + menu) as omtn-android; every mobile gate must cover both shells,
        // otherwise iOS long-press falls through to native selection with no
        // omta handles/menu.
        const gateCount
            = (terminalSrc.match(/platform === 'android' \|\| (?:this\._shellInfo|si)\.platform === 'ios'/g) || []).length;
        // 4 base gates + the stray-selection scroll closer + the resize refit
        // probe added with the "selection without a long press" fix.
        expect(gateCount).toBe(6);
        expect(appSrc).toContain("|| this._shellInfo.platform === 'ios'");
    });

    it('exposes the selection copy path through the assembled bundle bridge', () => {
        const makefile = readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');
        expect(makefile).toContain('shouldEnableLongPressSelection');
        expect(makefile).toContain('writeClipboardText');
    });

    it('keeps glyph hit-testing separate from half-open selection boundaries', () => {
        // Wide glyphs occupy 2 cells but 1 string unit; mixing the two
        // shifted the selection by one cell per preceding wide glyph
        // (user-visible 2-3 char offset when copying).
        const pressIdx = terminalSrc.indexOf('const { start, end } = pathMatch || walkWordBounds(lineText, strIdx);');
        expect(pressIdx).toBeGreaterThan(0);
        expect(terminalSrc.indexOf('stringIndexAtCell(line, firstCell)')).toBeLessThan(pressIdx);
        expect(terminalSrc.indexOf('anchor = { row, wordStart: startCell, wordEnd: endCell };'))
            .toBeGreaterThan(pressIdx);
        expect(terminalSrc).toContain('{ col: startCell, row }');
        expect(terminalSrc).toContain('{ col: endCell, row }');
        expect(terminalSrc).toContain('touchToSelectionPoint(term, startX, startY)');
        expect(terminalSrc).toContain('pathLinks.cellRangeForStringRange(line, start, end)');
        expect(makefileSrc()).toContain('cellRangeForStringRange');
    });

    it('renders magnifier context directly around a legal cell boundary', () => {
        const showIdx = terminalSrc.indexOf('_showSelectionMagnifier(entry, { boundaryCol, row, clientX, clientY }) {');
        expect(showIdx).toBeGreaterThan(0);
        const body = terminalSrc.slice(showIdx, terminalSrc.indexOf('_hideSelectionMagnifier', showIdx));
        expect(body).toContain('helpers.contextTextAtBoundary');
        expect(body).toContain('term.cols,\n            7,');
        expect(body).toContain('ms-caret-char">│</span>');
        expect(body).not.toContain('stringIndexAtCell');
        expect(body).not.toContain('lineText.slice');
    });

    it('shows the magnifier only while a handle is moving', () => {
        const initIdx = terminalSrc.indexOf('_initLongPressSelection(entry) {');
        const initBody = terminalSrc.slice(initIdx, terminalSrc.indexOf('_applyTerminalSelectionRange(entry, start, end,', initIdx));
        expect(initBody).not.toContain('_showSelectionMagnifier');

        const dragIdx = terminalSrc.indexOf('_setupSelectionHandleDrag(entry, handle, endName)');
        const startIdx = terminalSrc.indexOf("handle.addEventListener('touchstart'", dragIdx);
        const moveIdx = terminalSrc.indexOf("handle.addEventListener('touchmove'", startIdx);
        const finishIdx = terminalSrc.indexOf('const finish = (e) => {', moveIdx);
        expect(terminalSrc.slice(startIdx, moveIdx)).not.toContain('_showSelectionMagnifier');
        expect(terminalSrc.slice(moveIdx, finishIdx)).toContain('_showSelectionMagnifier');
        expect(terminalSrc.slice(finishIdx, terminalSrc.indexOf('handle.addEventListener(\'touchend\'', finishIdx)))
            .toContain('_hideSelectionMagnifier');
    });

    it('keeps plain copy without automatic paragraph reconstruction', () => {
        expect(terminalSrc).not.toContain('terminalSelectionFoldCopy');
        expect(terminalSrc).not.toContain('_claudeTuiWrapEnabled');
        expect(terminalSrc).toContain('id="terminalSelectionCopy"');
    });

    it('offers a manual unwrap editor for multi-line selections with per-line data', () => {
        expect(terminalSrc).toContain("manualUnwrap.id = 'terminalSelectionManualUnwrap'");
        expect(terminalSrc).toContain("this._terminalT('copy_manual_unwrap')");
        // Shown only when the selection module supplied per-line data.
        expect(terminalSrc).toContain('Array.isArray(snapshot?.lines) && snapshot.lines.length > 1');
        // The dialog freezes its data before the hide clears the snapshot.
        expect(terminalSrc).toContain('_showManualUnwrapDialog(entry, { lines: manualLines, text: manualText })');
        // The editable preview is the payload when it is on screen; the
        // editor's rule result only when the preview is closed.
        expect(terminalSrc).toContain('const manual = !preview.hidden ? preview.value : (editedText ?? buildResult());');
        expect(terminalSrc).toContain('_copyTerminalSelection(entry, { manualText: manual })');
        expect(terminalSrc).toContain('data-terminal-manual-unwrap');
        expect(terminalSrc).toContain('this._hideManualUnwrapDialog?.()');
        expect(terminalSrc).not.toContain("this._terminalT('manual_unwrap_tui_aware')");
        expect(terminalSrc).toContain("this._terminalT('manual_unwrap_preview')");
        // Theme-aware surfaces only — no inline colors in the dialog.
        const dialogBody = terminalSrc.slice(
            terminalSrc.indexOf('_showManualUnwrapDialog(entry, { lines, text })'),
            terminalSrc.indexOf('_hideManualUnwrapDialog() {'));
        expect(dialogBody).not.toContain('cssText');
        expect(dialogBody).not.toContain('background:');
        // Capture-phase keys: the terminal textarea keeps focus and xterm
        // listens there in capture too — document capture must run first or
        // Escape/Tab also reach the PTY.
        expect(terminalSrc).toContain("document.addEventListener('keydown', keydown, true)");
        // Default modal layer only (confirm dialogs stack above it later in
        // DOM order); no z-index override for this overlay.
        expect(stylesSrc).not.toContain('.terminal-manual-unwrap-overlay {');
        expect(stylesSrc).toContain('.terminal-manual-unwrap-row');
        expect(stylesSrc).toContain('.terminal-manual-unwrap-text');
        expect(stylesSrc).toContain('body.theme-light .terminal-manual-unwrap-row');
    });

    it('uses one half-open range for highlight, copy, handles, and the capsule', () => {
        const applyIdx = terminalSrc.indexOf('_applyTerminalSelectionRange(entry, start, end');
        expect(applyIdx).toBeGreaterThan(0);
        const applyBody = terminalSrc.slice(applyIdx, terminalSrc.indexOf('_showSelectionMagnifier', applyIdx));
        expect(applyBody).toContain('helpers.orderedCellRange(start, end)');
        expect(applyBody).toContain('startCol: range.start.col');
        expect(applyBody).toContain('endCol: range.end.col');
        expect(terminalSrc).toContain('helpers.selectionTextForRange(term.buffer.active, entry._selectionRange, term.cols)');
        expect(terminalSrc).toContain('helpers.boundaryToClient(entry.term, boundary.col, boundary.row)');
        expect(terminalSrc).not.toContain('pos.x + pos.cellW');
    });

    it('preserves the handle grab offset and refuses endpoint crossing', () => {
        const dragIdx = terminalSrc.indexOf('_setupSelectionHandleDrag(entry, handle, endName)');
        const dragBody = terminalSrc.slice(dragIdx, terminalSrc.indexOf('_showTerminalSelectionOverlay', dragIdx));
        expect(dragBody).toContain('grabOffsetY = e.touches[0].clientY - (pos.y + pos.cellH / 2)');
        expect(dragBody).toContain('e.touches[0].clientY - grabOffsetY');
        expect(dragBody).toContain('compareCellBoundaries(boundary, r.end) >= 0');
        expect(dragBody).toContain('compareCellBoundaries(r.start, boundary) >= 0');
    });

    it('clears live selections even when the menu element is already gone', () => {
        const hideIdx = terminalSrc.indexOf('_hideTerminalSelectionOverlay({ clear = true, forget = false, keepFrozen = false, keepHandles = false } = {}) {');
        expect(hideIdx).toBeGreaterThan(0);
        const body = terminalSrc.slice(hideIdx, terminalSrc.indexOf('async _copyTerminalSelection', hideIdx));
        expect(body).toContain('Object.values(this.terminals)');
        expect(body).toContain('target.term.hasSelection()');
        expect(body).toContain('target._selectionRange = null');
        expect(body).toContain('target.term.clearSelection()');
    });

    it('dismisses the selection on any touch outside the selection UI', () => {
        // Session drawer button, gear menu, page blank — all must cancel.
        // The global listener must be touchstart-only: the gesture's
        // touchend opens the menu synchronously and the browser then
        // synthesizes a click on the same spot, which a persistent click
        // listener would use to tear the fresh menu straight down.
        // Registration is a per-WINDOW singleton keyed on nothing
        // shell-derived (the late-injected __OMT_SHELL__ race skipped it
        // before), resolving the live app dynamically — per-instance
        // stacking made the oldest listener dismiss first and the newest
        // bail, silently skipping per-entry bookkeeping.
        const boundIdx = terminalSrc.indexOf('!window.__omtSelectionDismissBound');
        expect(boundIdx).toBeGreaterThan(0);
        const slice = terminalSrc.slice(boundIdx, terminalSrc.indexOf('let pressTimer', boundIdx));
        expect(slice).toContain("document.addEventListener('touchstart', dismissSelection, { capture: true, passive: true })");
        expect(slice).not.toContain("addEventListener('click'");
        expect(slice).toContain('window.__omtSelectionDismissApp');
        expect(slice).toContain('_longPressSelecting === true');
        expect(slice).toContain('_selectionHandleDragging === true');
        expect(slice).toContain("t.closest('.term-sel-handle')");
        // The dismiss gesture flags the entry it landed in so the same
        // touchstart's bubble phase can skip the 500ms press timer — a slow
        // dismiss tap must not pop a new menu at the tap spot.
        expect(slice).toContain('_suppressPressOnce = true');
    });

    it('renders a pill capsule and one-pixel boundary handles without margins', () => {
        // 224x76 with a 38px radius produces flat top/bottom segments and
        // semicircular ends. 50% would produce the rejected ellipse.
        const magIdx = stylesSrc.indexOf('.term-sel-magnifier {');
        const magBlock = stylesSrc.slice(magIdx, stylesSrc.indexOf('}', stylesSrc.indexOf('box-shadow', magIdx)));
        expect(magBlock).toContain('width: 224px');
        expect(magBlock).toContain('height: 76px');
        expect(magBlock).toContain('border-radius: 38px');
        expect(magBlock).toContain('border: 2px solid');
        expect(stylesSrc).toContain('body.theme-light .term-sel-magnifier');
        const caretIdx = stylesSrc.indexOf('.term-sel-magnifier .ms-caret-char {');
        const caretBlock = stylesSrc.slice(caretIdx, stylesSrc.indexOf('}', caretIdx));
        expect(caretBlock).toContain('color: var(--omt-info)');
        expect(caretBlock).not.toContain('position:');
        const lineIdx = stylesSrc.indexOf('.term-sel-magnifier .ms-line {');
        const lineBlock = stylesSrc.slice(lineIdx, stylesSrc.indexOf('}', lineIdx));
        expect(lineBlock).toContain('display: grid');
        expect(lineBlock).toContain('grid-template-columns: minmax(0, 8ch) 1ch minmax(0, 8ch)');
        expect(terminalSrc).toContain('class="ms-side"><span class="ms-text"></span>');
        expect(stylesSrc).toContain('justify-content: flex-end');
        // Handles must not carry margins: for a fixed box with explicit
        // left/top the used position shifts by the margins, which used to
        // misplace the caret line 8px off the character edge. The caret
        // line height tracks the row via --sel-caret-h so it can never
        // cross into the row above.
        const handleIdx = stylesSrc.indexOf('.term-sel-handle {');
        const handleBlock = stylesSrc.slice(handleIdx, stylesSrc.indexOf('}', handleIdx));
        expect(handleBlock).not.toMatch(/margin/);
        expect(handleBlock).toContain('--sel-caret-h');
        expect(stylesSrc).toContain('height: var(--sel-caret-h)');
        expect(stylesSrc).toContain('width: 1px');
        expect(terminalSrc).toContain('const lineLeft = snap(pos.x - 0.5)');
    });

    it('separates the dark selection menu from the terminal background', () => {
        const menuIdx = stylesSrc.indexOf('.term-sel-menu {');
        const menuBlock = stylesSrc.slice(menuIdx, stylesSrc.indexOf('}', menuIdx));
        expect(menuBlock).toContain('background: var(--omt-surface-raised)');
        expect(menuBlock).toContain('border: 1px solid var(--omt-border-strong)');
        expect(menuBlock).toContain('box-shadow: var(--omt-shadow)');
        expect(stylesSrc).toContain('body.theme-light .term-sel-menu');
    });

    it('keeps edge handles inside the viewport while the caret stays on the boundary', () => {
        // A boundary at the screen edge parks half of the 44px hit target
        // (and the grab ball) off-screen, where touching it fires the Android
        // system edge gesture. The container is pulled fully inside and the
        // caret line is shifted back to the exact boundary column.
        const updIdx = terminalSrc.indexOf('_updateSelectionHandles(entry) {');
        const updBody = terminalSrc.slice(updIdx, terminalSrc.indexOf('_removeSelectionHandles() {', updIdx));
        expect(updBody).toContain('const EDGE_MARGIN = 12;');
        expect(updBody).toContain('window.innerWidth - 44 - EDGE_MARGIN');
        expect(updBody).toContain("'--sel-caret-dx'");
        const beforeIdx = stylesSrc.indexOf('.term-sel-handle::before {');
        const beforeBlock = stylesSrc.slice(beforeIdx, stylesSrc.indexOf('}', beforeIdx));
        expect(beforeBlock).toContain('calc(50% + var(--sel-caret-dx, -0.5px))');
    });

    it('clears the selection when terminal geometry changes (keyboard refit)', () => {
        // Soft keyboard show/hide refits the terminal: the selection's cell
        // coordinates move under the fixed-positioned handles.
        expect(terminalSrc).toContain('_handleTerminalResize(entry) {');
        const resizeIdx = terminalSrc.indexOf('_handleTerminalResize(entry) {');
        const resizeBody = terminalSrc.slice(resizeIdx, terminalSrc.indexOf('_handleTerminalSelectionChange', resizeIdx));
        expect(resizeBody).toContain('_hideTerminalSelectionOverlay()');
        expect(resizeBody).toContain('_selectionHandleDragging === true');
        // runtime wires xterm onResize into the app-layer teardown.
        expect(runtimeSrc).toContain('app._handleTerminalResize?.(entry)');
        // And a selection that vanished on xterm's own (post-resize) must
        // not leave orphaned handles behind.
        const selChangeIdx = terminalSrc.indexOf('_handleTerminalSelectionChange(entry) {');
        const selChangeBody = terminalSrc.slice(selChangeIdx, terminalSrc.indexOf('async ', selChangeIdx + 10));
        expect(selChangeBody).toContain('_hideTerminalSelectionOverlay()');
        expect(selChangeBody).toContain('entry._selectionRange = null');
    });

    it('dismisses the selection from chrome controls (drawer/gear) as a backstop', () => {
        expect(keyboardSrc).toMatch(/toggleSidebar\(\) \{[\s\S]*?_hideTerminalSelectionOverlay\?\.\(\)/);
        expect(sidebarSrc).toMatch(/toggleMenu\(\) \{[\s\S]*?_hideTerminalSelectionOverlay\?\.\(\)/);
    });

    it('recovers when __OMT_SHELL__ lands after init (Android cold-start race)', () => {
        // The watcher in app.js init re-runs the shell refresh once the
        // injected state appears — without it the whole shell-derived state
        // (android-shell CSS scope, soft-keyboard caps, selection gating)
        // stayed dead for the session.
        const appSrc = readSource('js/app.js');
        expect(appSrc).toContain('window.__OMT_SHELL__ || shellWatchTries > 120');
        expect(appSrc).toMatch(/clearInterval\(shellWatch\);[\s\S]*?_refreshShellRuntimeState\(\)/);
        // And the selection gates re-read this._shellInfo on every use
        // (no frozen snapshot at entry creation).
        expect(terminalSrc).toContain('const overlayMode = () => androidShellActive() && selectionEnabled();');
        expect(terminalSrc).toContain('const selectionEnabled = () =>');
        expect(terminalSrc).toContain('if (!pathMatch && !selectionEnabled()) return;');
        // A selection that died mid-gesture (resize during a drag) must not
        // strand stale handles on release.
        expect(terminalSrc).toMatch(/if \(!hasSel\) \{ this\._hideTerminalSelectionOverlay\(\); return; \}/);
    });
});

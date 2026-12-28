import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const termSrc = readSource('js/terminal.js');

describe('Terminal font settings — functional harness', () => {
    function makeReader(isMobile) {
        const m = termSrc.match(/_readFontSettings\s*\(\s*\)\s*\{([\s\S]*?)\n    \}/);
        if (!m) throw new Error('cannot extract _readFontSettings body');
        const body = m[1];
        return () => {
            const ctx = { isMobile };
            const fn = new Function('ctx', 'localStorage', body.replace(/this\./g, 'ctx.'));
            return fn(ctx, globalThis.localStorage);
        };
    }

    beforeEach(() => {
        globalThis.localStorage = {
            _store: {},
            getItem(k) { return this._store[k] ?? null; },
            setItem(k, v) { this._store[k] = String(v); },
            removeItem(k) { delete this._store[k]; },
        };
    });
    afterEach(() => { delete globalThis.localStorage; });

    it('defaults to platform-specific font sizes when no preference is stored', () => {
        const desktop = makeReader(false)();
        const mobile = makeReader(true)();
        expect(desktop.fontSize).toBe(14);
        expect(mobile.fontSize).toBe(11);
        expect(typeof desktop.fontFamily).toBe('string');
        expect(desktop.fontFamily.length).toBeGreaterThan(0);
    });

    it('reads persisted family and clamps size to [10,24]', () => {
        globalThis.localStorage.setItem('term_font_family', "'Menlo', monospace");
        globalThis.localStorage.setItem('term_font_size', '99');
        const read = makeReader(false);
        const s = read();
        expect(s.fontFamily).toBe("'Menlo', monospace");
        expect(s.fontSize).toBe(24);
    });

    it('falls back to default on non-numeric size', () => {
        globalThis.localStorage.setItem('term_font_size', 'abc');
        expect(makeReader(false)().fontSize).toBe(14);
    });

    it('keeps old normal settings and remembers a separate 11px default for Split View', () => {
        const fragment = termSrc.slice(termSrc.indexOf('    _readFontSettings() {'),
            termSrc.indexOf('    _readTerminalAdvancedSettings() {'));
        const App = new Function(`return class { ${fragment} }`)();
        const app = new App();
        app._serverUrl = 'https://example.test';
        app._userId = 12;
        app.applyFontSettings = () => {};
        const legacyKey = 'term_session_font:' + JSON.stringify([app._serverUrl, 12, 'session']);
        localStorage.setItem(legacyKey, '18');
        expect(app._readSessionFontSize('session')).toBe(18);
        app._splitView = {};
        expect(app._readSessionFontSize('session')).toBe(11);
        app._changeSessionFont('session', 2);
        expect(app._readSessionFontSize('session')).toBe(13);
        localStorage.setItem('term_font_size', '16');
        app._splitView.expandedPane = { sid: 'session' };
        expect(app._readSessionFontSize('session')).toBe(18);
        expect(app._readSessionFontSize('another')).toBe(11);
        app._splitView.expandedPane = { sid: 'another' };
        expect(app._readSessionFontSize('another')).toBe(16);
        expect(app._readSessionFontSize('session')).toBe(13);
        app._splitView = null;
        expect(app._readSessionFontSize('session')).toBe(18);
        app._splitView = {};
        app._changeSessionFont('session', 0);
        expect(app._readSessionFontSize('session')).toBe(11);
        expect(localStorage.getItem(legacyKey)).toBe('18');
    });

    it('reports a storage failure instead of claiming the font settings were saved', () => {
        const body = termSrc.match(/_writeFontSettings\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/)?.[1];
        expect(body).toBeTruthy();
        let applied = false;
        const write = new Function('fontFamily', 'fontSize', 'localStorage', body);
        const storage = { setItem() { throw new Error('storage denied'); } };
        expect(write.call({ applyFontSettings() { applied = true; } }, 'monospace', 14, storage)).toBe(false);
        expect(applied).toBe(false);
    });

    it('applies global and per-session font sizes to ACP sessions without dropping mobile/split ACP to 11px', () => {
        const fragment = termSrc.slice(termSrc.indexOf('    _readFontSettings() {'),
            termSrc.indexOf('    _readTerminalAdvancedSettings() {'));
        const applyMatch = termSrc.slice(
            termSrc.indexOf('    applyFontSettings('),
            termSrc.indexOf('\n    // Long-press text selection')
        );
        const App = new Function(`return class { ${fragment}\n${applyMatch} }`)();
        const app = new App();
        app.isMobile = true;
        app._serverUrl = 'https://example.test';
        app._userId = 7;
        app._isAcpSession = (sid) => sid === 'dev1~acp-1';
        let resized = 0;
        const setProps = {};
        const fakeStyle = { setProperty: (k, v) => { setProps[k] = v; } };
        const fakeRootStyle = {};
        app.terminals = {
            'dev1~acp-1': {
                isAcp: true,
                el: { style: fakeStyle },
                acpView: {
                    root: { style: { setProperty: (k, v) => { fakeRootStyle[k] = v; } } },
                    _autoResizeTextarea: () => { resized += 1; },
                },
            },
        };

        // On mobile (and Split View), ACP defaults to 14px rather than terminal's 11px.
        expect(app._readSessionFontSize('dev1~acp-1')).toBe(14);
        app._splitView = {};
        expect(app._readSessionFontSize('dev1~acp-1')).toBe(14);

        // Per-session +2 / reset updates --acp-font-size, --acp-font-scale, and resizes composer.
        app._changeSessionFont('dev1~acp-1', 2);
        expect(app._readSessionFontSize('dev1~acp-1')).toBe(16);
        expect(setProps['--acp-font-size']).toBe('16px');
        expect(setProps['--acp-font-scale']).toBe((16 / 14).toFixed(4));
        expect(fakeRootStyle['--acp-font-size']).toBe('16px');
        expect(fakeRootStyle['--acp-font-scale']).toBe((16 / 14).toFixed(4));
        expect(resized).toBeGreaterThan(0);

        // Explicit global term_font_size applies after resetting per-session override.
        localStorage.setItem('term_font_size', '18');
        app._changeSessionFont('dev1~acp-1', 0);
        expect(app._readSessionFontSize('dev1~acp-1')).toBe(18);
        expect(setProps['--acp-font-size']).toBe('18px');
        expect(setProps['--acp-font-scale']).toBe((18 / 14).toFixed(4));

        // Execution steps and bubble metadata/timestamps scale via --acp-font-scale.
        const css = readSource('styles.css');
        expect(css).toContain('.acp-view .acp-msg-meta');
        expect(css).toContain('.acp-view .acp-tool-header');
        expect(css).toContain('.acp-view .acp-fold-toggle');
        expect(css).toContain('.acp-view .acp-working-indicator');
        expect(css).toContain('var(--acp-font-scale, 1)');
    });
});

describe('Terminal advanced settings — functional harness', () => {
    function makeAdvancedReader() {
        const m = termSrc.match(/_readTerminalAdvancedSettings\s*\(\s*\)\s*\{([\s\S]*?)\n    \}/);
        if (!m) throw new Error('cannot extract _readTerminalAdvancedSettings body');
        return () => {
            const fn = new Function('localStorage', m[1]);
            return fn(globalThis.localStorage);
        };
    }

    beforeEach(() => {
        globalThis.localStorage = {
            _store: {},
            getItem(k) { return this._store[k] ?? null; },
            setItem(k, v) { this._store[k] = String(v); },
            removeItem(k) { delete this._store[k]; },
        };
    });
    afterEach(() => { delete globalThis.localStorage; });

    it('defaults render flush timeout to 5ms and reconnect popup delay to 2000ms', () => {
        expect(makeAdvancedReader()()).toEqual({
            renderFlushMs: 5,
            reconnectOverlayGraceMs: 2000,
        });
    });

    it('reads persisted render flush timeout and allows 0ms', () => {
        globalThis.localStorage.setItem('term_render_flush_ms', '0');
        expect(makeAdvancedReader()().renderFlushMs).toBe(0);
    });

    it('clamps render flush timeout to 1000ms and ignores invalid values', () => {
        globalThis.localStorage.setItem('term_render_flush_ms', '2500');
        expect(makeAdvancedReader()().renderFlushMs).toBe(1000);
        globalThis.localStorage.setItem('term_render_flush_ms', 'abc');
        expect(makeAdvancedReader()().renderFlushMs).toBe(5);
    });

    it('reads persisted reconnect popup delay and clamps it to 0-5000ms', () => {
        globalThis.localStorage.setItem('term_reconnect_overlay_grace_ms', '1800');
        expect(makeAdvancedReader()().reconnectOverlayGraceMs).toBe(1800);

        globalThis.localStorage.setItem('term_reconnect_overlay_grace_ms', '999999');
        expect(makeAdvancedReader()().reconnectOverlayGraceMs).toBe(5000);

        globalThis.localStorage.setItem('term_reconnect_overlay_grace_ms', 'abc');
        expect(makeAdvancedReader()().reconnectOverlayGraceMs).toBe(2000);
    });
});

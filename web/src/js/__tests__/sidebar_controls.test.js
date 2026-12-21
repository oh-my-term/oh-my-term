import { describe, it, expect, vi } from 'vitest';
import { JSDOM } from 'jsdom';
import { readSource } from './helpers/source.js';

const body = readSource('body.html');
const styles = readSource('styles.css');
const sessionsSrc = readSource('js/sessions.js');
const sidebarSrc = readSource('js/sidebar.js');

describe('sidebar controls and collapsed layout', () => {
    it('collapsed mini strip hides the whole toolbar row (omtn#1 bug 3)', () => {
        expect(body).not.toContain('+ Group');
        expect(body).toContain('id="newSessionBtn"');
        expect(body).toContain('class="session-new-icon"');
        expect(body).toContain('class="session-new-label"');
        // The toolbar row (+ Session, filter eyes, search input) is hidden
        // entirely in the collapsed mini strip — expanded-mode UI only. The
        // old per-button reshaping rules are gone: done/pending buttons and
        // the search input had no 44px-safe rendering.
        expect(styles).toMatch(/#sidebar\.collapsed\s+#sessionsPanel\s+>\s*div:first-child\s*\{[^}]*display\s*:\s*none/);
        expect(styles).not.toMatch(/#sidebar\.collapsed\s+#newSessionBtn\s*\{/);
        expect(styles).not.toMatch(/#sidebar\.collapsed\s+#attachedOnlyBtn\s*\{/);
    });

    it('collapsed sidebar cannot create a horizontal scrollbar and session list still scrolls vertically', () => {
        expect(styles).toMatch(/#sidebar\.collapsed\s*\{[^}]*overflow-x\s*:\s*hidden/);
        expect(styles).toMatch(/#sidebar\.collapsed\s+#sessionList\s*\{[^}]*overflow-x\s*:\s*hidden/);
        expect(styles).toMatch(/#sidebar\.collapsed\s+#sessionList\s*\{[^}]*overflow-y\s*:\s*auto/);
    });

    it('keeps session and device lists scrollable on desktop and mobile', () => {
        expect(styles).toMatch(/#sidebar\.collapsed\s+#sessionsPanel\s*\{[^}]*display\s*:\s*flex\s*!important/);
        expect(styles).toMatch(/#sessionsPanel\s*\{[^}]*display\s*:\s*flex[\s\S]*?min-height\s*:\s*0/);
        expect(styles).toMatch(/#devicesPanel\s*\{[^}]*flex-direction\s*:\s*column[\s\S]*?min-height\s*:\s*0/);
        expect(styles).toMatch(/#sessionList\s*\{[^}]*min-height\s*:\s*0[\s\S]*?overflow-y\s*:\s*auto/);
        expect(styles).toMatch(/#deviceList\s*\{[^}]*min-height\s*:\s*0[\s\S]*?overflow-y\s*:\s*auto/);
        expect(styles).toMatch(/@media \(max-width:\s*640px\)[\s\S]*#sessionsPanel,\s*#devicesPanel\s*\{[^}]*min-height\s*:\s*0/);
    });

    it('reduces collapsed group separator spacing and keeps hover title', () => {
        expect(styles).toMatch(/#sidebar\.collapsed\s+\.group-header\s*\{[\s\S]*?margin\s*:\s*3px\s+auto\s+2px\s+auto/);
        expect(sessionsSrc).toMatch(/class="group-header"[\s\S]*title="\$\{this\.escAttr\(displayName\)\}"/);
    });

    it('puts the recent toggle immediately after + Session and keeps the attached-only eye', () => {
        expect(body).toMatch(/id="newSessionBtn"[^>]*>[^]*?<\/button>\s*<button id="recentSessionsBtn"/);
        expect(body).toMatch(/id="recentSessionsBtn"[^>]*>[^]*?<\/button>\s*<button id="attachedOnlyBtn"/);
        expect(body).toMatch(/id="attachedOnlyBtn"[^>]*data-act="toggle-attached-only"/);
        expect(body).toContain('title="Show attached sessions only"');
    });

    it('filters sessions to browser-attached entries when attached-only is enabled', () => {
        expect(sessionsSrc).toMatch(/_showAttachedOnlySessions/);
        expect(sessionsSrc).toMatch(/toggleAttachedOnlySessions\s*\(\)/);
        // The attached-only predicate lives in the shared filter chain helper.
        expect(sessionsSrc).toMatch(/_filteredSessionsForRender\(\)\s*\{[\s\S]*?_showAttachedOnlySessions[\s\S]*?filter\(\s*s\s*=>\s*this\._isSessionAttached\(s\.id\)\s*\)/);
        expect(sessionsSrc).toMatch(/_isSessionAttached\(sessionId\)\s*\{[\s\S]*readyState\s*===\s*WebSocket\.OPEN/);
    });

    it('uses the configurable success color for running sessions', () => {
        const runningRule = styles.match(/\.status-running\s*\{[^}]*\}/);
        expect(runningRule).not.toBeNull();
        expect(runningRule[0]).not.toContain('#00ff41');
        expect(runningRule[0]).toMatch(/background\s*:\s*var\(--omt-success\)/);
    });

    it('group headers render an obvious separator and expose group name on hover', () => {
        expect(styles).toMatch(/\.group-header\s*\{[^}]*border-top\s*:/);
        expect(sessionsSrc).toMatch(/class="group-header"[\s\S]*title="\$\{this\.escAttr\(displayName\)\}"/);
    });

    it('switches visible sidebar tabs on horizontal touch swipe while ignoring vertical, edge, and input gestures', () => {
        const dom = new JSDOM(`<!doctype html><html><body>
            <div id="sidebar">
                <div id="sidebarHeader">
                    <button id="tabSessions"></button>
                    <button id="tabDevices"></button>
                    <button id="tabPeers"></button>
                </div>
                <div id="sessionsPanel"><input id="sessionSearch" /><div id="sessionList"><div class="row">s1</div></div></div>
                <div id="devicesPanel" style="display:none"><div id="deviceList"><span class="drag-handle">::</span></div></div>
                <div id="peersPanel" style="display:none"></div>
            </div>
        </body></html>`, { url: 'https://example.test/' });
        const prevWindow = globalThis.window;
        const prevDocument = globalThis.document;
        const prevGetComputedStyle = globalThis.getComputedStyle;
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.getComputedStyle = dom.window.getComputedStyle;
        Object.defineProperty(dom.window, 'innerWidth', { value: 390, configurable: true });
        try {
            const Harness = new Function(`
                return class Harness {
                    constructor() {
                        this._activeTab = 'sessions';
                        this._shellInfo = { peer_transfer: true };
                        this.fetchAllDevices = () => {};
                        this.openPeersTab = () => {};
                        this._emitCdpEvent = () => {};
                        this._syncNormalWorkspaceTabs = () => {};
                        this._toolbarPosition = () => 'top';
                        this.isNarrowViewport = () => true;
                    }
                    ${sidebarSrc}
                };
            `)();
            const app = new Harness();
            app.initSidebarTabSwipe();

            const fireSwipe = (target, x1, y1, x2, y2) => {
                const ts = new dom.window.Event('touchstart', { bubbles: true });
                Object.defineProperty(ts, 'touches', { value: [{ clientX: x1, clientY: y1 }] });
                target.dispatchEvent(ts);
                const te = new dom.window.Event('touchend', { bubbles: true });
                Object.defineProperty(te, 'changedTouches', { value: [{ clientX: x2, clientY: y2 }] });
                target.dispatchEvent(te);
            };

            const row = document.querySelector('.row');
            // Swipe left: sessions -> devices -> peers
            fireSwipe(row, 260, 200, 140, 210);
            expect(app._activeTab).toBe('devices');
            fireSwipe(row, 260, 200, 140, 205);
            expect(app._activeTab).toBe('peers');
            // Swipe right: peers -> devices -> sessions
            fireSwipe(row, 120, 200, 240, 205);
            expect(app._activeTab).toBe('devices');
            fireSwipe(row, 120, 200, 240, 205);
            expect(app._activeTab).toBe('sessions');

            // Hidden peers tab is skipped
            document.getElementById('tabPeers').hidden = true;
            app._shellInfo = { peer_transfer: false };
            fireSwipe(row, 260, 200, 140, 205);
            expect(app._activeTab).toBe('devices');
            fireSwipe(row, 260, 200, 140, 205);
            expect(app._activeTab).toBe('devices');

            // Vertical scroll, edge swipe, input, and drag handle are ignored
            fireSwipe(row, 200, 300, 140, 120);
            expect(app._activeTab).toBe('devices');
            fireSwipe(row, 10, 200, 180, 200);
            expect(app._activeTab).toBe('devices');
            fireSwipe(document.getElementById('sessionSearch'), 120, 200, 260, 200);
            expect(app._activeTab).toBe('devices');
            fireSwipe(document.querySelector('.drag-handle'), 120, 200, 260, 200);
            expect(app._activeTab).toBe('devices');
        } finally {
            globalThis.window = prevWindow;
            globalThis.document = prevDocument;
            globalThis.getComputedStyle = prevGetComputedStyle;
        }
    });
});

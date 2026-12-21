// @vitest-environment jsdom
// #237: the status badge explains itself on every hover/focus (not just while
// P2P is live), carries the full session id, and keeps the pointer inside so
// the id can be copied; touch gets the same facts through a context-menu
// Info card.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';
import { sessionMethods, sessionsSrc } from './helpers/sessions.js';

const i18nSrc = readSource('js/i18n.js');
const stylesSrc = readSource('styles.css');

const SESSION = {
    id: 'b7e6a1c2-3d4e-4f50-8a19-2c6b9d0e1f2a',
    name: 'bash [Alpha]',
    status: 'running',
    device_id: 'dev-1',
    device_name: 'Alpha',
    group_name: '',
};

function makeTipApp({ p2pLive = false } = {}) {
    const esc = (s) => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
    return Object.assign(Object.create(sessionMethods), {
        currentSessionId: '',
        terminals: {},
        sessions: [SESSION],
        contextSessionId: SESSION.id,
        escHtml: esc,
        escAttr: esc,
        _sessionT: (key) => key,
        _sessionSignedNameState: () => ({ verified: true, value: null, reason: null }),
        _sessionDisplayName: (s) => s.name || s.id,
        _isSessionAttached: () => false,
        _p2p: { isActive: () => p2pLive },
        _tipCopyBtnHtml: (text) => `<button class="tip-copy-btn" data-act="tip-copy" data-arg-text="${text}">c</button>`,
        hideContextMenu: () => {},
    });
}

describe('status badge hover info card (#237)', () => {
    it('renders the info card on the whole row (2026-09-23), with status, p2p state and the full id + copy', () => {
        const html = makeTipApp()._renderSessionItem(SESSION);
        expect(html).toContain('session-item-tooltip');
        expect(html).toContain('session_status_running');
        expect(html).toContain('session_p2p_state_off');
        expect(html).toContain(SESSION.id);
        expect(html).toContain('tabindex="0"');
        expect(html).toContain('data-act="tip-copy"');
        // The old badge-scoped tip is gone — the id lives on the row card.
        expect(html).not.toContain('session-p2p-tooltip');
        // Not p2p-active: no accent ring, but the tip is still there.
        expect(html).not.toContain('p2p-live');
    });

    it('keeps the accent ring while the channel is live', () => {
        const html = makeTipApp({ p2pLive: true })._renderSessionItem(SESSION);
        expect(html).toContain('p2p-live');
        expect(html).toContain('session_p2p_state_live');
    });

    it('positioning covers every status badge, not only p2p-live ones', () => {
        expect(sessionsSrc).toContain(
            "const BADGE_SEL = '.session-activity-indicator, .session-pending-indicator, .status-badge';",
        );
    });

    it('css shows the row card via the JS pin class and lets the pointer enter it', () => {
        // The badge-scoped :hover reveal is retired with the badge tip;
        // the row card is JS-pinned (.show-item-tooltip), never bare CSS.
        expect(stylesSrc).not.toMatch(/\.status-badge:hover \.session-p2p-tooltip/);
        expect(stylesSrc).toMatch(/\.session-item\.show-item-tooltip \.session-item-tooltip \{[^}]*pointer-events: auto;[^}]*user-select: text;/s);
        expect(stylesSrc).toMatch(/\.session-tip-id-value \{[^}]*user-select: text;/s);
    });

    it('i18n covers the id label and the compact p2p states in en and zh', () => {
        expect(i18nSrc).toContain("session_tip_id: { en: 'OMT Session ID', zh: 'OMT 会话 ID' }");
        expect(i18nSrc).toContain("session_p2p_state_live: { en: 'Direct (P2P)', zh: '直连（P2P）' }");
        expect(i18nSrc).toContain("session_p2p_state_off: { en: 'Via relay', zh: '经服务器中继' }");
    });
});

describe('context-menu session info card (#237, touch entry point)', () => {
    it('menu offers Info above Close (Close stays last) and the dispatcher routes it', () => {
        const showIdx = sessionsSrc.indexOf('showContextMenu(sessionId, x, y, anchorEl) {');
        const menuBody = sessionsSrc.slice(showIdx, sessionsSrc.indexOf('hideContextMenu() {', showIdx));
        const closeIdx = menuBody.indexOf('ctx-close-session');
        const infoIdx = menuBody.indexOf('ctx-session-info');
        expect(closeIdx).toBeGreaterThan(-1);
        expect(infoIdx).toBeGreaterThan(-1);
        expect(infoIdx).toBeLessThan(closeIdx);
        expect(sessionsSrc).toContain("'ctx-session-info': () => this.showSessionInfo(),");
    });

    it('the card shows id, status, p2p, device and group, and closes', () => {
        const app = makeTipApp();
        app.showSessionInfo();
        const modal = document.querySelector('.session-info-modal');
        expect(modal, 'info modal should be mounted').toBeTruthy();
        const text = modal.textContent;
        expect(text).toContain(SESSION.id);
        expect(text).toContain('session_status_running');
        expect(text).toContain('session_p2p_state_off');
        expect(text).toContain('Alpha');
        expect(text).toContain('default_group');
        modal.querySelector('#sessionInfoCloseBtn').onclick();
        expect(document.querySelector('.session-info-modal')).toBeNull();
    });

    it('the card behaves like a modal dialog (a11y)', () => {
        const app = makeTipApp();
        const opener = document.createElement('button');
        document.body.appendChild(opener);
        opener.focus();
        app.showSessionInfo();
        const modal = document.querySelector('.session-info-modal');
        expect(modal.getAttribute('role')).toBe('dialog');
        expect(modal.getAttribute('aria-modal')).toBe('true');
        expect(modal.getAttribute('aria-labelledby')).toBe('sessionInfoTitle');
        // Focus moves into the dialog on open…
        expect(document.activeElement.id).toBe('sessionInfoCloseBtn');
        // …Escape closes it and restores focus to the opener…
        modal.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('.session-info-modal')).toBeNull();
        expect(document.activeElement).toBe(opener);

        // …and Tab is clamped to the single action instead of escaping.
        app.showSessionInfo();
        const modal2 = document.querySelector('.session-info-modal');
        const closeBtn = modal2.querySelector('#sessionInfoCloseBtn');
        closeBtn.focus();
        modal2.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
        expect(document.activeElement).toBe(closeBtn);
        expect(document.querySelector('.session-info-modal')).toBeTruthy();
        modal2.querySelector('#sessionInfoCloseBtn').onclick();
        opener.remove();
    });

    it('i18n covers the menu entry and the card labels in en and zh', () => {
        expect(i18nSrc).toContain("session_context_info: { en: 'Info', zh: '信息' }");
        expect(i18nSrc).toContain("session_info_title: { en: 'Session info', zh: '会话信息' }");
        expect(i18nSrc).toContain("session_info_device: { en: 'Device', zh: '设备' }");
    });

    it('falls back to the trailing session UUID prefix instead of the account prefix for unnamed composite IDs', () => {
        const app = {
            _sessionSignedNameState: () => ({ value: null }),
        };
        const baseName = sessionMethods._sessionBaseName.call(app, {
            id: 'acct_0123456789abcdef0123456789abcdef~fedcba9876543210~12345678-0000-4000-8000-000000000001',
            name: '',
            cmd: '',
        });
        expect(baseName).toBe('12345678');
    });
});

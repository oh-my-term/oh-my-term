// @vitest-environment jsdom
import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const css = readSource('styles.css');
const body = readSource('body.html');

describe('Group/move context menus share styling with session context menu', () => {
    // Session menus AND the device-tab menus (#deviceContextMenu,
    // #deviceGroupContextMenu, #deviceMoveGroupMenu) plus the two "Move…"
    // submenus (#groupMoveMenu, #deviceGroupMoveMenu) must share one
    // container rule — a menu that restyles itself is a dialect break.
    const MENU_IDS = ['#contextMenu', '#groupContextMenu', '#moveGroupMenu', '#groupMoveMenu',
        '#deviceContextMenu', '#deviceGroupContextMenu', '#deviceMoveGroupMenu', '#deviceGroupMoveMenu'];

    it('container rule covers all eight menu IDs', () => {
        for (const id of MENU_IDS) {
            expect(css.includes(id), `expected ${id} present in styles.css`).toBe(true);
        }
        const rule = css.match(
            /#contextMenu,\s*#groupContextMenu,\s*#moveGroupMenu,\s*#groupMoveMenu,\s*#deviceContextMenu,\s*#deviceGroupContextMenu,\s*#deviceMoveGroupMenu,\s*#deviceGroupMoveMenu\s*\{[^}]*background\s*:[^;]+;[^}]*\}/
        );
        expect(rule, 'expected shared container rule for all eight menus').not.toBeNull();
        // All eight menus must sit above the bottom toolbar (#header z-index: 62/70 on iOS/mobile).
        const zMatch = rule[0].match(/z-index\s*:\s*(\d+)/);
        expect(zMatch, 'expected z-index on shared menu container rule').not.toBeNull();
        expect(Number(zMatch[1])).toBeGreaterThan(70);
        const subMatch = css.match(/#moveGroupMenu,\s*#groupMoveMenu,\s*#deviceMoveGroupMenu,\s*#deviceGroupMoveMenu\s*\{\s*z-index\s*:\s*(\d+)/);
        expect(subMatch, 'expected elevated z-index for all four move submenus').not.toBeNull();
        expect(Number(subMatch[1])).toBeGreaterThan(Number(zMatch[1]));
    });

    it('.ctx-item base styling is unscoped (not nested under #contextMenu)', () => {
        // Match a top-level `.ctx-item {` rule (no preceding selector)
        const rule = css.match(/(^|\n)\s*\.ctx-item\s*\{[^}]*padding\s*:[^;]+;[^}]*color\s*:[^;]+;[^}]*\}/);
        expect(rule, 'expected unscoped .ctx-item rule with padding+color').not.toBeNull();
    });

    it('.ctx-divider class exists for the "+ New Group" separator', () => {
        const rule = css.match(/\.ctx-divider\s*\{[^}]*border-top\s*:[^;]+;[^}]*\}/);
        expect(rule, 'expected .ctx-divider rule with border-top').not.toBeNull();
    });

    it('body.theme-light covers all eight menu containers', () => {
        const rule = css.match(
            /body\.theme-light\s+#contextMenu,\s*body\.theme-light\s+#groupContextMenu,\s*body\.theme-light\s+#moveGroupMenu,\s*body\.theme-light\s+#groupMoveMenu,\s*body\.theme-light\s+#deviceContextMenu,\s*body\.theme-light\s+#deviceGroupContextMenu,\s*body\.theme-light\s+#deviceMoveGroupMenu,\s*body\.theme-light\s+#deviceGroupMoveMenu\s*\{[^}]*background\s*:[^;]+;[^}]*\}/
        );
        expect(rule, 'expected light-theme override on all eight menus').not.toBeNull();
    });

    it('body.theme-light overrides .ctx-item color', () => {
        const rule = css.match(/body\.theme-light\s+\.ctx-item\s*\{[^}]*color\s*:[^;]+;[^}]*\}/);
        expect(rule, 'expected light-theme .ctx-item color override').not.toBeNull();
    });

    it('body.theme-light overrides .ctx-divider border', () => {
        const rule = css.match(/body\.theme-light\s+\.ctx-divider\s*\{[^}]*border-top-color\s*:[^;]+;[^}]*\}/);
        expect(rule, 'expected light-theme .ctx-divider border override').not.toBeNull();
    });

    it('#groupContextMenu has no inline background/border/box-shadow', () => {
        const match = body.match(/id="groupContextMenu"([^>]*)>/);
        expect(match).not.toBeNull();
        const attrs = match[1];
        expect(attrs).not.toMatch(/background\s*:/);
        expect(attrs).not.toMatch(/border\s*:/);
        expect(attrs).not.toMatch(/box-shadow\s*:/);
    });

    it('#moveGroupMenu has no inline background/border/box-shadow', () => {
        const match = body.match(/id="moveGroupMenu"([^>]*)>/);
        expect(match).not.toBeNull();
        const attrs = match[1];
        expect(attrs).not.toMatch(/background\s*:/);
        expect(attrs).not.toMatch(/border\s*:/);
        expect(attrs).not.toMatch(/box-shadow\s*:/);
    });

    it('renders the new group action as the last keyboard-operable item with a divider', () => {
        const app = Object.create(sessionMethods);
        const group = 'Ops <east>';
        app.sessions = [{ id: 'test-session', group_name: group }];
        const context = document.createElement('div');
        const menu = document.createElement('div');
        context.id = 'contextMenu';
        menu.id = 'moveGroupMenu';
        document.body.append(context, menu);
        try {
            app.showMoveToGroupMenu();
            const add = menu.lastElementChild;
            expect(add?.tagName).toBe('BUTTON');
            expect(add?.dataset.act).toBe('move-to-new-group');
            expect(add?.classList.contains('ctx-divider')).toBe(true);
            expect(add?.style.borderTop).toBe('');
            expect(menu.firstElementChild?.textContent).toBe(group);
        } finally {
            context.remove();
            menu.remove();
        }
    });
});

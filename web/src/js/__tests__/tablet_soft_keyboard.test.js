import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const appSrc = readSource('js/app.js');
const settingsSrc = readSource('js/settings.js');
const i18nSrc = readSource('js/i18n.js');
const stylesSrc = readSource('styles.css');

// Spec (2026-08-31): tablet-mode soft keyboard — auto-show stays the default
// (collapsed form) on mobile shells, with a Settings → Terminal switch to
// turn it off (default off for the switch itself). Phones have no other
// input surface, so the switch lives behind the mobile-shell gate and the
// reader treats anything but the stored '0' as ON.
describe('mobile soft keyboard auto-show setting', () => {
    it('gates visibility on the auto-show preference, defaulting to on', () => {
        expect(appSrc).toContain("localStorage.getItem('omt_soft_kb_auto') !== '0'");
        const condIdx = appSrc.indexOf('const show = this.isMobile && autoShow && softKeyboardCapable');
        expect(condIdx).toBeGreaterThan(0);
    });

    it('restores the keyboard state when updating its visibility', () => {
        const fnIdx = appSrc.indexOf('_updateSoftKeyboardVisibility() {');
        const body = appSrc.slice(fnIdx, appSrc.indexOf('_syncTerminalAreaGeometry()', fnIdx));
        expect(body).toContain('this._syncNormalFloatingKeyboard?.(show);');
    });

    it('re-evaluates visibility on resize (rotation crosses the threshold)', () => {
        const resizeIdx = appSrc.indexOf("window.addEventListener('resize', () => {");
        const body = appSrc.slice(resizeIdx, appSrc.indexOf('});', resizeIdx));
        expect(body).toContain('_updateSoftKeyboardVisibility()');
    });

    it('renders the switch only for mobile shells and stores it read-consistently', () => {
        const renderIdx = settingsSrc.indexOf('setSoftKbAuto');
        expect(renderIdx).toBeGreaterThan(0);
        const renderBlock = settingsSrc.slice(
            settingsSrc.lastIndexOf('mobile_shell', renderIdx),
            renderIdx,
        );
        expect(renderBlock).toContain("mobile_shell === true");
        // Same read as app.js: anything but '0' is on, and ON removes the key
        // so no stray '1' can pin a stale value.
        expect(settingsSrc).toContain("localStorage.getItem('omt_soft_kb_auto') !== '0'");
        expect(settingsSrc).toContain("if (on) localStorage.removeItem('omt_soft_kb_auto')");
        expect(settingsSrc).toContain("localStorage.setItem('omt_soft_kb_auto', '0')");
    });

    it('registers the change action and ships i18n copy for both languages', () => {
        expect(settingsSrc).toContain("'set-soft-kb-auto': (el) => this._setSoftKbAuto(el.checked)");
        expect(i18nSrc).toContain("settings_soft_kb_auto: { en: 'Auto-show on-screen keyboard', zh: '自动弹出屏幕软键盘' }");
        expect(i18nSrc).toContain('settings_soft_kb_auto_desc: { en:');
    });

    it('hides the keyboard with the drawer ONLY inside the phone breakpoint', () => {
        // iPad regression 2026-08-31: `body.mobile-sidebar-open #softKeyboard`
        // leaked outside the ≤640px block, so the tablet push layout (terminal
        // still visible beside the sidebar) lost the keyboard entirely. The
        // hiding rule belongs to the same breakpoint that hides #terminalArea.
        const rule = /body\.mobile-sidebar-open:not\(\.omt-split-active\)\s+#softKeyboard:not\(body\.omt-toolbar-bottom #app > #softKeyboard:not\(\[data-expanded\]\)\)/;
        const idx = stylesSrc.search(rule);
        expect(idx).toBeGreaterThan(0);
        const mediaIdx = stylesSrc.lastIndexOf('@media (max-width: 640px)', idx);
        expect(mediaIdx, 'drawer keyboard-hiding rule must live inside the phone breakpoint').toBeGreaterThan(0);
        // Between the breakpoint's opening brace and the rule, braces must be
        // balanced except for the media block itself still being open.
        const span = stylesSrc.slice(stylesSrc.indexOf('{', mediaIdx), idx);
        const opens = (span.match(/{/g) || []).length;
        const closes = (span.match(/}/g) || []).length;
        expect(
            opens - closes,
            'rule must still be inside the open phone-breakpoint block',
        ).toBe(1);
    });
});

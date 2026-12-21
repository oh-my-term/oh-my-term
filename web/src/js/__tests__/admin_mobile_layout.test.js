import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const adminHtml = readSource('admin.html');

describe('admin narrow-screen shell layout', () => {
    it('consumes safe-area variables in the sticky header and overlays', () => {
        // Defaults read the platform insets via env() (viewport-fit=cover);
        // the omtn-android WindowInsets bridge still overrides them inline.
        expect(adminHtml).toMatch(/:root\s*\{[^}]*--omt-safe-top:\s*env\(safe-area-inset-top, 0px\)/s);
        expect(adminHtml).toMatch(/\.admin-header\s*\{[^}]*padding-top:\s*calc\(8px \+ var\(--omt-safe-top/s);
        expect(adminHtml).toMatch(/\.admin-modal\s*\{[^}]*var\(--omt-safe-top/s);
        expect(adminHtml).toMatch(/\.admin-toast\s*\{[^}]*var\(--omt-safe-top/s);
        expect(adminHtml).toContain('window.__OMT_ANDROID_NATIVE_INSETS__');
        expect(adminHtml).toMatch(/root\.style\.setProperty\('--omt-safe-top'/);
    });

    it('turns wide admin tables into labelled cards on narrow screens', () => {
        expect(adminHtml).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*\.admin-tabs\s*\{[^}]*overflow-x:\s*auto/s);
        expect(adminHtml).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*\.admin-table thead\s*\{[^}]*position:\s*absolute/s);
        expect(adminHtml).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*\.admin-table td::before\s*\{[^}]*content:\s*attr\(data-label\)/s);
        expect(adminHtml).toContain('class="admin-actions"');
        expect(adminHtml).toContain('data-label="${this.escAttr(this.t(\'actions\'))}"');
    });

    it('keeps settings forms usable on narrow touch screens', () => {
        expect(adminHtml).toMatch(/\.admin-settings-view \.admin-btn,[\s\n]*\.admin-settings-modal \.admin-btn\s*\{[^}]*min-height:\s*40px/s);
        expect(adminHtml).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*\.admin-modal-actions \.admin-btn\s*\{[^}]*width:\s*100%/s);
        expect(adminHtml).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*\.admin-settings-view \.admin-field input,[\s\S]*?\.admin-settings-modal \.admin-field textarea\s*\{[^}]*font-size:\s*16px/s);
        expect(adminHtml).toContain('id="systemSettingsForm"');
        expect(adminHtml).toContain('id="providerForm"');
        // The provider modal is a fixed-head + scroll-body + pinned-footer
        // dialog on narrow screens; the browser-callback textarea is gone.
        expect(adminHtml).toContain('admin-modal-body');
        expect(adminHtml).toContain('admin-modal-footer');
        expect(adminHtml).toContain('aria-describedby="opRedirectNativeHint"');
    });

    it('uses theme tokens for new settings surfaces', () => {
        for (const surface of ['admin-settings-group', 'admin-choice-card', 'admin-advanced']) {
            expect(adminHtml).toMatch(new RegExp(
                '\\.' + surface + '\\s*\\{[^}]*border-radius:\\s*var\\(--omt-radius\\)[^}]*background:\\s*var\\(--omt-surface(?:-raised)?\\)',
            ));
        }
    });
});

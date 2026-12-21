import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const body = readSource('body.html');
const sessions = readSource('js/sessions.js');
const app = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const keyboard = readSource('js/keyboard.js');
const softKeyboard = readSource('js/soft_keyboard.js');
const styles = readSource('styles.css');

describe('terminal chrome i18n coverage', () => {
    it('nav dropdown menu text and titles use i18n attributes', () => {
        for (const key of [
            'nav_top',
            'nav_page_up',
            'nav_page_down',
            'nav_bottom',
            'nav_fit',
            'nav_refresh_snapshot',
            'nav_clear_screen',
            'nav_inputbox',
        ]) {
            expect(body).toContain(`data-i18n="${key}"`);
            expect(body).toContain(`data-i18n-title="${key}"`);
        }
        expect(body).toContain('data-i18n="nav_freeze"');
        expect(body).toMatch(/id="navDropdownFreezeItem"[^>]*data-i18n-title="freeze_output_title"/);
        expect(body).not.toContain('> Top');
        expect(body).not.toContain('> Page Up');
        expect(body).not.toContain('> Freeze');
    });

    it('desktop and mobile soft keyboard alt text uses i18n attributes', () => {
        for (const key of [
            'softkey_escape',
            'softkey_delete',
            'softkey_backspace',
            'softkey_tab',
            'softkey_home',
            'softkey_end',
            'softkey_page_up',
            'softkey_page_down',
            'softkey_arrow_left',
            'softkey_arrow_right',
            'softkey_arrow_up',
            'softkey_arrow_down',
            'softkey_ctrl',
            'softkey_alt',
            'softkey_expand_keyboard',
            'softkey_settings',
            'kb_clipboard_key',
            'softkey_collapse_keyboard',
            'softkey_enter',
            'inputbox_send',
            'inputbox_vibe',
        ]) {
            expect(body).toContain(key);
        }
        // The inputbox placeholder is composed dynamically (it embeds the
        // current toggle shortcut); the short mobile copy stays keyed in
        // terminal.js instead of a static data-i18n-placeholder attribute.
        expect(terminalSrc).toContain("'inputbox_placeholder'");
        // v3: Shift 键由 QWERTY 层 JS 渲染(折叠层无 Shift),title 在 keyboard.js 里取 i18n
        expect(softKeyboard).toContain("'softkey_shift'");
        expect(body).not.toMatch(/id="skSnip"[^>]*\stitle=/);
        expect(body).not.toMatch(/id="skCollapse"[^>]*\stitle=/);
    });

    it('terminal placeholder and unlock reset explanation use i18n keys', () => {
        expect(body).toContain('data-i18n="terminal_placeholder"');
        expect(body).toContain('data-i18n="reset_identity_detail"');
        expect(body).not.toContain('awaiting connection_</span>');
        expect(body).not.toContain('drops the encrypted key + reloads');
    });

    it('static buttons and input captions expose i18n text/title/aria/placeholder keys', () => {
        const untranslatedControls = [
            ...body.matchAll(/<(button|input|textarea)\b[^>]*(?:title|aria-label|placeholder)=["'][^"']*[A-Za-z][^"']*["'][^>]*>/g),
        ].filter(match => {
            const tag = match[0];
            return !/data-i18n-(title|aria-label|placeholder|value)=/.test(tag)
                && !/data-key=/.test(tag)
                && !/type="file"/.test(tag);
        });
        expect(untranslatedControls.map(m => m[0])).toEqual([]);

        const untranslatedButtonText = [
            ...body.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g),
        ].filter(([, attrs, inner]) => {
            if (/data-i18n=/.test(attrs) || /data-i18n=/.test(inner)) return false;
            // Language switcher button intentionally displays the target language code ("EN"/"中文").
            if (/\bid=["']helpLangToggle["']/.test(attrs)) return false;
            // Strip numeric character references too: "&#xFE0E;" is an icon's
            // variant selector, not Latin text — its hex digits otherwise
            // read as an English word and flag translated icon buttons.
            const text = inner.replace(/<svg[\s\S]*?<\/svg>/g, '').replace(/<[^>]+>/g, '')
                .replace(/&#x?[0-9a-fA-F]+;/g, '').trim();
            return /[A-Za-z]{2,}/.test(text) && !/^[A-Za-z]$/.test(text);
        });
        expect(untranslatedButtonText.map(m => m[0])).toEqual([]);
    });

    it('session list right-click menu uses translation keys', () => {
        for (const key of [
            'session_context_rename',
            'session_context_open_in_normal_view',
            'session_context_open_in_split_view',
            'session_context_close',
            'session_context_move_to_group',
            'session_context_new_group',
            'session_context_delete_group',
            'session_context_rename_group',
            'session_close_confirm',
        ]) {
            expect(sessions).toContain(key);
        }
        expect(sessions).not.toMatch(/showPrompt\(\s*['"`]Rename Session/);
        expect(sessions).not.toMatch(/showConfirm\(\s*['"`]Close Session/);
        expect(sessions).not.toMatch(/showPrompt\(\s*['"`]New Group/);
        expect(sessions).not.toMatch(/<div class="ctx-item[^>]*>Delete Group/);
        // Rename stays ahead of the view actions.
        expect(
            sessions.indexOf('session_context_rename'),
        ).toBeLessThan(sessions.indexOf('session_context_open_in_normal_view'));
    });

    it('button and tab chrome disables native context menus and touch callout', () => {
        expect(styles).toMatch(/button,\s*\.header-btn,\s*\.view-tab,\s*\.setup-tab[\s\S]*-webkit-touch-callout\s*:\s*none/);
        expect(app).toContain("_installChromeContextMenuGuards()");
        expect(app).toContain("closest('button, .header-btn, .view-tab, .setup-tab')");
        expect(app).toContain("addEventListener('contextmenu'");
        expect(app).toContain("event.preventDefault()");
    });
});

import { readSource } from './helpers/source.js';
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;

function src(name) {
    return readFileSync(join(__dirname, '..', name), 'utf-8');
}

describe('Settings and Files i18n coverage', () => {
    it('Settings descriptions, labels, buttons, and status messages use i18n keys', () => {
        const settings = src('settings.js');
        for (const key of [
            'settings_sources_omts_desc',
            'settings_sources_omtc_desc',
            'settings_mirror_pubkey_label',
            'settings_sources_validate',
            'settings_mirror_apply',
            'settings_profile_display_name',
            'settings_security_change_password',
            'settings_logout_all_title',
            'settings_logout_all_desc',
            'settings_logout_all_action',
            'settings_paste_safety_desc',
            'settings_totp_enabled',
            'settings_linked_none',
            'settings_trusted_empty',
            'settings_identity_desc',
            'settings_identity_public_key',
            'settings_terminal_desc',
            'settings_terminal_font_family',
            'settings_terminal_apply',
            'settings_advanced_desc',
            'settings_advanced_render_flush_ms',
            'settings_advanced_render_flush_purpose',
            'settings_advanced_reconnect_overlay_grace_ms',
            'settings_advanced_reconnect_overlay_grace_purpose',
            'settings_advanced_detail_meta',
            'settings_advanced_saved',
            'settings_language_desc',
        ]) {
            expect(settings).toContain(key);
        }
        const app = src('app.js');
        expect(app).toContain('settings_logout_all_confirm_title');
        expect(app).toContain('settings_logout_all_confirm');
        expect(settings).not.toMatch(/show(?:Message|Confirm|Prompt)\(\s*['"`]/);
    });

    it('Files tab toolbar, empty states, prompts, confirms, progress, and errors use i18n keys', () => {
        const body = readSource('body.html');
        const files = src('files.js');
        const i18n = src('i18n.js');
        for (const key of [
            'files_new_folder',
            'files_new_file',
            'files_upload',
            'files_refresh',
            'files_back',
            'files_edit',
            'files_save',
            'files_not_connected',
            'files_failed_parse_list',
            'files_switch_drive',
            'files_validation_warning',
            'files_save_anyway',
            'files_file_info_unavailable',
            'files_transfer_busy',
            'files_uploading',
            'files_downloading',
            'files_delete_file_confirm',
            'files_delete_folder_confirm',
            'files_rename',
            'files_move',
            'files_delete_failed',
            'files_rename_failed',
            'files_move_failed',
        ]) {
            expect(body + files).toContain(key);
        }
        expect(i18n).toContain('files_no_preview: {');
        expect(body).not.toContain('+ Folder');
        expect(body).not.toContain('+ File');
        expect(body).not.toContain('>Upload<');
        expect(files).not.toMatch(/show(?:Message|Confirm|Prompt|Progress)\(\s*['"`]/);
    });

    it('Settings has an Advanced parameters page for local browser tuning', () => {
        const body = readSource('body.html');
        const settings = src('settings.js');
        expect(body).toMatch(/data-tab="advanced"/);
        expect(body).toContain('data-act="settings-tab" data-arg-tab="advanced"');
        expect(settings).toMatch(/case 'advanced':\s*return\s*this\._renderAdvancedSettings\(content\)/);
        expect(settings).toContain('_renderAdvancedSettings(el)');
        expect(settings).toContain('term_render_flush_ms');
    });

    it('GitHub OAuth notice strings used by the login modal and link-success flow are defined in i18n', () => {
        const i18n = src('i18n.js');
        for (const key of [
            'oauth_notice_github_not_linked_title',
            'oauth_notice_github_not_linked_summary',
            'oauth_notice_github_not_linked_step_sign_in',
            'oauth_notice_github_not_linked_step_open_settings',
            'oauth_notice_github_not_linked_step_link_github',
            'oauth_notice_github_not_linked_step_try_again',
            'oauth_notice_go_to_sign_in',
            'oauth_notice_ok',
            'oauth_notice_github_linked_toast',
            'oauth_notice_github_linked_banner',
        ]) {
            expect(i18n).toContain(`${key}: {`);
        }
    });
});

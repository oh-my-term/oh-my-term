// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { appDom } from './helpers/app_dom.js';

describe('bilingual update changelog UI', () => {
    it('auto-selects current language, supports manual zh/en toggle, and escapes content', () => {
        const { app } = appDom('https://server.example', { lang: 'zh' });
        const el = app._buildChangelogElement(
            {
                zh: '- 修复离线设备提示\n- 新增下载记录 <script>alert(1)</script>',
                en: '- Improve offline device notice\n- Remember downloaded files',
            },
            { version: '5.14.2' },
        );
        expect(el).toBeTruthy();
        expect(el.dataset.changelogLang).toBe('zh');
        expect(el.querySelector('.update-changelog-title')?.textContent).toContain('5.14.2');
        expect(el.querySelectorAll('.update-changelog-list li')).toHaveLength(2);
        expect(el.querySelector('script')).toBeNull();
        expect(el.textContent).toContain('修复离线设备提示');

        const enBtn = el.querySelector('[data-changelog-lang="en"]');
        const zhBtn = el.querySelector('[data-changelog-lang="zh"]');
        expect(zhBtn.getAttribute('aria-pressed')).toBe('true');
        expect(enBtn.getAttribute('aria-pressed')).toBe('false');

        enBtn.click();
        expect(el.dataset.changelogLang).toBe('en');
        expect(enBtn.getAttribute('aria-pressed')).toBe('true');
        expect(el.textContent).toContain('Improve offline device notice');
        expect(el.textContent).not.toContain('修复离线设备提示');

        // Defaulting to English when active language is 'en'
        app._i18n.setLanguage('en');
        const enDefault = app._buildChangelogElement({
            zh: '- 中文条目',
            en: '- English item',
        });
        expect(enDefault.dataset.changelogLang).toBe('en');
        expect(enDefault.textContent).toContain('English item');
    });

    it('renders switchable changelog in omta confirm dialog before downloading', async () => {
        const { app, document: doc } = appDom('https://server.example', { lang: 'zh' });
        const calls = [];
        app._omtaUpdateBridge = () => async (cmd) => {
            calls.push(cmd);
            if (cmd === 'omta_update_probe') {
                return {
                    state: 'available',
                    current_version: '5.14.1',
                    latest_version: '5.14.2',
                    changelog: {
                        zh: '- 新增双语更新日志',
                        en: '- Added bilingual changelogs',
                    },
                };
            }
            return { state: 'up_to_date' };
        };

        const statuses = [];
        const flow = app._omtaCheckFlow({ setStatus: (msg) => statuses.push(msg) });
        await vi.waitFor(() => expect(doc.querySelector('[data-update-changelog="1"]')).toBeTruthy());

        const clBox = doc.querySelector('[data-update-changelog="1"]');
        expect(clBox.textContent).toContain('新增双语更新日志');
        clBox.querySelector('[data-changelog-lang="en"]').click();
        expect(clBox.textContent).toContain('Added bilingual changelogs');

        // User cancels -> omta_update_check must NOT be called
        doc.getElementById('_cfmNo').click();
        await flow;
        expect(calls).toEqual(['omta_update_probe']);
        expect(statuses.at(-1)).toContain('已跳过');
    });

    it('renders switchable changelog inside version modal for omta and omtn updates', async () => {
        const { app, document: doc } = appDom('https://server.example', { lang: 'en' });
        const overlay = doc.createElement('div');
        overlay.innerHTML = '<div data-version-omta-status></div><div data-version-omtn-status></div><div data-version-downloads></div>';
        doc.body.appendChild(overlay);

        app._omtaUpdateBridge = () => async (cmd) => {
            if (cmd === 'omta_update_probe') {
                return {
                    state: 'available',
                    current_version: '5.14.1',
                    latest_version: '5.14.2',
                    changelog: {
                        zh: '- 前端优化',
                        en: '- Web polish',
                    },
                };
            }
            return { state: 'up_to_date' };
        };
        await app._omtaAutoCheck(overlay);
        const omtaCl = overlay.querySelector('[data-version-omta-status] [data-update-changelog="1"]');
        expect(omtaCl).toBeTruthy();
        expect(omtaCl.dataset.changelogLang).toBe('en');
        expect(omtaCl.textContent).toContain('Web polish');
        omtaCl.querySelector('[data-changelog-lang="zh"]').click();
        expect(omtaCl.textContent).toContain('前端优化');

        await app._omtnBridgeCheck(
            overlay,
            overlay.querySelector('[data-version-omtn-status]'),
            async () => ({
                state: 'update_available',
                current_version: '5.14.1',
                latest_version: '5.14.2',
                changelog: {
                    zh: '- 客户端更新',
                    en: '- Native shell update',
                },
                platform_artifact: {
                    key: 'omtn-desktop-macos-arm64-v5.14.2.app.tar.gz',
                    platform: 'macos/arm64',
                    version: '5.14.2',
                    url: 'https://example.invalid/omtn.tar.gz',
                },
            }),
            'macos',
        );
        const omtnCl = overlay.querySelector('[data-version-omtn-status] [data-update-changelog="1"]');
        expect(omtnCl).toBeTruthy();
        expect(omtnCl.textContent).toContain('Native shell update');
    });
});

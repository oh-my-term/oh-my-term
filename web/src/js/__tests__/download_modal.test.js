// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { validateExternalUrl } from '../shell_bridge.js';

const bodyHtml = readSource('body.html');
const appSource = readSource('js/app.js');
const downloadsSource = readSource('js/downloads.js');
const stylesSource = readSource('styles.css');
const i18nSource = readSource('js/i18n.js');

function cardsFor(version) {
    return [
        { platform: 'windows', titleKey: 'download_platform_windows', available: true, binaryKey: 'omtn-desktop-windows-amd64-v' + version + '.zip', version, generatedAt: '', url: 'https://example.test/omt/dist/win-' + version + '.zip' },
        { platform: 'macos', titleKey: 'download_platform_macos', available: true, binaryKey: 'omtn-desktop-macos-arm64-v' + version + '.app.tar.gz', version, generatedAt: '', url: 'https://example.test/omt/dist/mac-' + version + '.app.tar.gz' },
        { platform: 'android', titleKey: 'download_platform_android', available: true, binaryKey: 'omtn-android-v' + version + '.apk', version, generatedAt: '', url: 'https://example.test/omt/dist/android-' + version + '.apk' },
    ];
}

function makeApp({ shellInfo = null, cards = null, fetchError = null } = {}) {
    const app = new Function(`return new (class App {
        constructor() {
            this._fetch = async (path) => {
                if (path !== '/api/v1/version') throw new Error('unexpected path: ' + path);
                return { ok: true, json: async () => ({ project_version: '3.40.0' }) };
            };
            this.escHtml = (s) => String(s);
            this.escAttr = (s) => String(s);
            this.t = (key, vars = {}) => {
                const first = Object.values(vars)[0];
                return first == null ? key : \`\${key}:\${first}\`;
            };
            this.tHtml = this.t;
            this._shellInfo = ${JSON.stringify(shellInfo)};
            this._shellMode = ${JSON.stringify(!!shellInfo)};
            this._fetchDownloadCards = ${fetchError
                ? `async () => { throw new Error(${JSON.stringify(fetchError)}); }`
                : `async () => ${JSON.stringify(cards || cardsFor('3.99.0'))}`};
        }
        ${downloadsSource}
    })();`)();
    return app;
}

function setUserAgent(ua) {
    Object.defineProperty(window.navigator, 'userAgent', { value: ua, configurable: true });
}

describe('downloads inside the version popup', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        window.__OMT_WEB_ASSETS_VERSION__ = '3.40.1';
        window.__omtShellBridge = { validateExternalUrl };
        window.__OMT_SHELL_INVOKE__ = undefined;
        setUserAgent('Mozilla/5.0 (Windows NT 10.0; Win64; x64)');
    });

    it('renders a disabled action for a download with an unsupported URL scheme', async () => {
        const cards = cardsFor('3.99.0');
        cards[0].url = 'file:///example-download.zip';
        await makeApp({ cards }).openVersionModal();
        const card = document.querySelector('[data-download-card="windows"]');
        expect(card.querySelector('a.download-modal-link')).toBeNull();
        expect(card.querySelector('button.download-modal-link').disabled).toBe(true);
    });

    it('renders the download section below the version rows, no standalone modal', async () => {
        const app = makeApp();
        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        expect(modal).not.toBeNull();
        const section = modal.querySelector('[data-version-downloads]');
        expect(section).not.toBeNull();
        expect(document.querySelector('[data-download-modal]')).toBeNull();
        expect(downloadsSource).not.toContain('async openDownloadModal(');
    });

    it('offers only the shell platform inside omtn (windows)', async () => {
        const app = makeApp({ shellInfo: { platform: 'windows', desktop_shell: true } });
        await app.openVersionModal();
        const cards = document.querySelectorAll('[data-download-card]');
        expect(cards.length).toBe(1);
        expect(cards[0].getAttribute('data-download-card')).toBe('windows');
        expect(document.querySelector('[data-download-tab]')).toBeNull();
    });

    it('offers only macos on a mac shell', async () => {
        const app = makeApp({ shellInfo: { platform: 'macos', desktop_shell: true } });
        await app.openVersionModal();
        const cards = document.querySelectorAll('[data-download-card]');
        expect(cards.length).toBe(1);
        expect(cards[0].getAttribute('data-download-card')).toBe('macos');
    });

    it('offers only android on an android shell', async () => {
        const app = makeApp({ shellInfo: { platform: 'android' } });
        await app.openVersionModal();
        const cards = document.querySelectorAll('[data-download-card]');
        expect(cards.length).toBe(1);
        expect(cards[0].getAttribute('data-download-card')).toBe('android');
    });

    it('falls back to the user agent in a plain browser', async () => {
        setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)');
        const app = makeApp();
        await app.openVersionModal();
        const cards = document.querySelectorAll('[data-download-card]');
        expect(cards.length).toBe(1);
        expect(cards[0].getAttribute('data-download-card')).toBe('macos');
    });

    it('shows the not-available note instead of a UA guess on unsupported shell OSes', async () => {
        setUserAgent('Mozilla/5.0 (X11; Linux x86_64)');
        const app = makeApp({ shellInfo: { platform: 'linux', desktop_shell: true } });
        app._fetchDownloadCards = vi.fn(async () => []);
        await app.openVersionModal();
        const section = document.querySelector('[data-version-downloads]');
        expect(section.textContent).toContain('download_not_available');
        expect(document.querySelectorAll('[data-download-card]').length).toBe(0);
        expect(app._fetchDownloadCards).not.toHaveBeenCalled();
    });

    it('renders the versioned artifact name and a download link', async () => {
        const app = makeApp({ shellInfo: { platform: 'windows', desktop_shell: true } });
        await app.openVersionModal();
        const section = document.querySelector('[data-version-downloads]');
        expect(section.textContent).toContain('omtn-desktop-windows-amd64-v3.99.0.zip');
        expect(section.textContent).toContain('download_version_label:3.99.0');
        const link = section.querySelector('a.download-modal-link');
        expect(link).not.toBeNull();
        expect(link.getAttribute('href')).toBe('https://example.test/omt/dist/win-3.99.0.zip');
    });

    it('routes desktop-shell clicks through the native pipeline', async () => {
        const native = vi.fn(async () => ({ state: 'ok' }));
        window.__OMT_SHELL_INVOKE__ = native;
        const app = makeApp({ shellInfo: { platform: 'windows', desktop_shell: true, installer_channel: true } });
        app._downloadInstallerNatively = vi.fn(async () => {});
        vi.spyOn(app, '_shellDownloadInvoke').mockReturnValue(native);
        await app.openVersionModal();
        const link = document.querySelector('[data-version-downloads] a.download-modal-link');
        link.click();
        expect(app._downloadInstallerNatively).toHaveBeenCalledTimes(1);
    });

    it('hands android cards off to the external browser, not the native pipeline', async () => {
        const openExternalUrl = vi.fn();
        window.__omtShellBridge = { openExternalUrl, validateExternalUrl };
        const app = makeApp({ shellInfo: { platform: 'android' } });
        app._downloadInstallerNatively = vi.fn(async () => {});
        await app.openVersionModal();
        const link = document.querySelector('[data-version-downloads] a.download-modal-link');
        link.click();
        expect(app._downloadInstallerNatively).not.toHaveBeenCalled();
        expect(openExternalUrl).toHaveBeenCalledTimes(1);
    });

    it('routes android clicks through the native pipeline only when the apk-installer bit is set', async () => {
        // omtd-channel android shell (installer_apk=true, shell_config.rs) → native
        // pipeline; the Google Play build ships without the feature (#226) and must
        // take the external-browser handoff — pinned by the test above (bit absent).
        const native = vi.fn(async () => ({ state: 'ok' }));
        window.__OMT_SHELL_INVOKE__ = native;
        const app = makeApp({ shellInfo: { platform: 'android', mobile_shell: true, installer_apk: true, installer_channel: true } });
        app._downloadInstallerNatively = vi.fn(async () => {});
        vi.spyOn(app, '_shellDownloadInvoke').mockReturnValue(native);
        await app.openVersionModal();
        const link = document.querySelector('[data-version-downloads] a.download-modal-link');
        link.click();
        expect(app._downloadInstallerNatively).toHaveBeenCalledTimes(1);
    });

    it('swallows echoed double clicks (Android tap echo)', async () => {
        const openExternalUrl = vi.fn();
        window.__omtShellBridge = { openExternalUrl, validateExternalUrl };
        const app = makeApp({ shellInfo: { platform: 'android' } });
        await app.openVersionModal();
        const link = document.querySelector('[data-version-downloads] a.download-modal-link');
        link.click();
        link.click();
        expect(openExternalUrl).toHaveBeenCalledTimes(1);
    });

    it('keeps target=_blank in browser mode and drops it in shell mode', async () => {
        const browserApp = makeApp();
        await browserApp.openVersionModal();
        expect(document.querySelector('[data-version-downloads] a.download-modal-link').getAttribute('target')).toBe('_blank');
        document.body.innerHTML = '';
        const shellApp = makeApp({ shellInfo: { platform: 'windows', desktop_shell: true } });
        await shellApp.openVersionModal();
        expect(document.querySelector('[data-version-downloads] a.download-modal-link').getAttribute('target')).toBe(null);
    });

    it('renders no badge inside a bridge-less (older) shell — only the bridge verdict can badge the card', async () => {
        // 4.2.6: the update verdict moved to the shell's omtn_update_check_now
        // result (version_modal.test.js covers the badged bridge path). An
        // older shell without the check command keeps the fetch-rendered card
        // but must not invent a verdict from a page-side version compare.
        const app = makeApp({
            shellInfo: { platform: 'windows', desktop_shell: true, omtn_version: '3.40.0' },
            cards: cardsFor('3.99.0'),
        });
        await app.openVersionModal();
        const section = document.querySelector('[data-version-downloads]');
        expect(section.querySelector('[data-download-card="windows"]')).not.toBeNull();
        expect(section.querySelector('.download-modal-badge')).toBeNull();
    });

    it('shows a quiet failure note when the catalog cannot be fetched', async () => {
        const app = makeApp({ fetchError: 'HTTP 503' });
        await app.openVersionModal();
        const section = document.querySelector('[data-version-downloads]');
        expect(section.textContent).toContain('download_load_failed');
    });

    it('has a single merged gear menu entry routing to the version popup', () => {
        // The old「版本」/「下载」pair both opened the same popup; the merged
        // 「版本/更新」 entry keeps open-version-modal and nothing else.
        expect(bodyHtml).toContain('data-login-download data-act="open-version-modal"');
        expect((bodyHtml.match(/data-act="open-version-modal"/g) || []).length).toBe(2);
        expect(bodyHtml).not.toContain('data-act="menu-open-version"');
        expect(bodyHtml).not.toContain('data-act="menu-open-download"');
        expect(appSource).toContain("'open-version-modal': menuThen(() => this.openVersionModal())");
        expect(appSource).not.toContain("'menu-open-version'");
        expect(appSource).not.toContain("'menu-open-download'");
        expect(appSource).not.toContain("'open-download-modal'");
        expect(i18nSource).toContain("version_menu: { en: 'Version / Update', zh: '版本/更新' }");
    });

    it('styles the section for both theme modes', () => {
        expect(stylesSource).toContain('.version-downloads {');
        expect(stylesSource).toContain('body.theme-light .version-downloads {');
    });

    it('copies the omtn version as omtn-<platform> and echoes it in the toast', async () => {
        const app = makeApp({ shellInfo: { platform: 'linux', omtn_version: '3.85.3', desktop_shell: true, contract_version: 1 } });
        const toast = vi.fn();
        app.showToast = toast;
        const writeText = vi.fn(async () => {});
        Object.defineProperty(window.navigator, 'clipboard', {
            value: { writeText }, configurable: true,
        });
        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        modal.querySelector('[data-version-value="omtn"] .version-number').click();
        await Promise.resolve();

        expect(writeText).toHaveBeenCalledWith('version_omtn_label-linux 3.85.3');
        expect(toast).toHaveBeenCalledWith('version_omtn_label-linux 3.85.3');
    });

    it('copies every component (omtn with its OS) and echoes the joined string', async () => {
        const app = makeApp({ shellInfo: { platform: 'linux', omtn_version: '3.85.3', desktop_shell: true, contract_version: 1 } });
        const toast = vi.fn();
        app.showToast = toast;
        const writeText = vi.fn(async () => {});
        Object.defineProperty(window.navigator, 'clipboard', {
            value: { writeText }, configurable: true,
        });
        await app.openVersionModal();
        // The omts row resolves asynchronously via /api/v1/version; the omta
        // row needs a resolvable text too — fill both with version-like text.
        const modal = document.querySelector('[data-version-modal]');
        modal.querySelector('[data-version-value="omts"] .version-number').textContent = '3.85.10';
        modal.querySelector('[data-version-value="omta"] .version-number').textContent = '3.71.8';
        modal.querySelector('[data-version-copy-all]').click();
        await Promise.resolve();

        expect(writeText).toHaveBeenCalledWith('version_omts_label 3.85.10\nversion_omta_label 3.71.8\nversion_omtn_label-linux 3.85.3');
        expect(toast).toHaveBeenCalledWith('version_omts_label 3.85.10 / version_omta_label 3.71.8 / version_omtn_label-linux 3.85.3');
    });

    it('surfaces a probe failure as a diagnostic instead of a blank line', async () => {
        const app = makeApp({ shellInfo: { platform: 'linux', omtn_version: '3.85.3', local_assets: true, contract_version: 3 } });
        app._omtaUpdateBridge = () => async () => { throw new Error('omta manifest URL is not configured'); };
        app._omtaResultMessage = () => '';
        await app.openVersionModal();
        await Promise.resolve();
        await Promise.resolve();

        const status = document.querySelector('[data-version-omta-status]');
        expect(status).not.toBeNull();
        expect(status.classList.contains('error')).toBe(true);
        expect(status.textContent).toContain('version_omta_check_failed');
        expect(status.textContent).toContain('omta manifest URL is not configured');
    });

    // gitea#19 P2 遗留清理的版本来源契约（同 notifyOmtaReady 的模式）：
    // omta_update_get_status 的 current_version 是当前激活页面的唯一权威，
    // 注入全局仅作无该 command 老壳的 fallback。
    it('shows the native current_version over the stale injected global (gitea#19)', async () => {
        // 壳 OTA 激活新页面后，build 期注入的 __OMT_WEB_ASSETS_VERSION__
        // 仍是旧值（beforeEach 注入的 3.40.1）—— 弹窗必须报 native 版本。
        const app = makeApp({ shellInfo: { platform: 'android', mobile_shell: true, local_assets: true, contract_version: 4 } });
        app._omtaUpdateBridge = () => async (cmd) => {
            if (cmd === 'omta_update_get_status') return { current_version: '3.72.30' };
            throw new Error('unexpected command: ' + cmd);
        };
        await app.openVersionModal();
        const value = document.querySelector('[data-version-value="omta"] .version-number');
        expect(value.textContent).toBe('3.72.30');
    });

    it('falls back to the injected global when the shell lacks get_status (gitea#19)', async () => {
        // 老壳没有 omta_update_get_status command —— 注入全局仍可信
        // （老壳不 OTA，全局不会 stale）。
        const app = makeApp({ shellInfo: { platform: 'android', mobile_shell: true, local_assets: true, contract_version: 4 } });
        app._omtaUpdateBridge = () => async () => { throw new Error('command omta_update_get_status not found'); };
        await app.openVersionModal();
        const value = document.querySelector('[data-version-value="omta"] .version-number');
        expect(value.textContent).toBe('3.40.1');
    });
});

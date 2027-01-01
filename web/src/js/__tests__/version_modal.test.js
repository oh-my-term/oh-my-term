// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { validateExternalUrl } from '../shell_bridge.js';

const bodyHtml = readSource('body.html');
const appSource = readSource('js/app.js');
const downloadsSource = readSource('js/downloads.js');
const stylesSource = readSource('styles.css');

function makeApp({ shellInfo = null, invoke = vi.fn(async () => ({ state: 'up_to_date' })) } = {}) {
    window.__omtShellBridge = {
        invokeCommand: () => invoke,
        validateExternalUrl,
    };
    const app = new Function('vi', `return new (class App {
        constructor() {
            this._fetch = vi.fn(async (path) => {
                if (path !== '/api/v1/version') throw new Error('unexpected path: ' + path);
                return {
                    ok: true,
                    json: async () => ({ project_version: '3.40.0' }),
                };
            });
            this.escHtml = (s) => String(s);
            this.escAttr = (s) => String(s);
            this.t = (key, vars = {}) => vars.version ? key + ':' + vars.version : key;
            this.tHtml = this.t;
            this._shellInfo = ${JSON.stringify(shellInfo)};
        }
        ${downloadsSource}
    })();`)(vi);
    // _omtaUpdateBridge lives in settings.js on the real app class; expose
    // the probe invoke directly for the auto-check under test.
    app._omtaUpdateBridge = () => invoke;
    return app;
}

describe('version menu and popup', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        window.__OMT_WEB_ASSETS_VERSION__ = '3.40.1';
        window.__omtShellBridge = null;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('folds the header omts version into a Version item in the gear dropdown', () => {
        expect(bodyHtml).not.toContain('id="trustBadges"');
        expect(bodyHtml).not.toContain('id="menuTrustBadges"');
        expect(bodyHtml).toContain('data-act="open-version-modal"');
        expect(appSource).toContain("'open-version-modal': menuThen(() => this.openVersionModal())");
        expect(bodyHtml).toContain('data-i18n="version_menu"');
    });

    it('shows the omts and currently running omta versions', async () => {
        const app = makeApp();

        await app.openVersionModal();

        expect(app._fetch).toHaveBeenCalledWith('/api/v1/version');
        const modal = document.querySelector('[data-version-modal]');
        expect(modal).not.toBeNull();
        expect(modal.textContent).toContain('version_omts_label');
        expect(modal.textContent).toContain('3.40.0');
        expect(modal.textContent).toContain('version_omta_label');
        expect(modal.textContent).toContain('3.40.1');
        expect(modal.textContent).not.toContain('version_omtn_label');
        // Browser mode (the UI): no OTA bridge, so no update status line —
        // the shown version IS the loaded page's version.
        expect(modal.querySelector('[data-version-omta-status]')).toBeNull();
        expect(modal.querySelector('[data-version-omtn-status]')).toBeNull();
    });

    it('uses aligned left-reading version columns', async () => {
        const app = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, omtn_version: '3.43.0' },
        });

        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        expect(modal.querySelectorAll('.version-modal-row')).toHaveLength(3);
        expect(modal.querySelectorAll('[data-version-value]')).toHaveLength(3);
        expect(stylesSource).toMatch(/\.version-modal-row\s*\{[^}]*display:\s*grid[^}]*grid-template-columns:/s);
        expect(stylesSource).toMatch(/\.version-modal-value\s*\{[^}]*justify-content:\s*flex-start[^}]*text-align:\s*left/s);
    });

    it('shows component explanations in anchored popovers without expanding rows', async () => {
        const app = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, omtn_version: '3.43.0' },
        });

        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        const helpButtons = modal.querySelectorAll('[data-version-help]');
        expect(helpButtons).toHaveLength(3);
        const omtaHelp = modal.querySelector('[data-version-help-copy="omta"]');
        expect(omtaHelp.hidden).toBe(true);
        expect(omtaHelp.getAttribute('role')).toBe('tooltip');
        expect(omtaHelp.closest('.version-help-anchor')).not.toBeNull();
        expect(stylesSource).toMatch(/\.version-help-popover\s*\{[^}]*position:\s*fixed[^}]*text-align:\s*left/s);

        helpButtons[1].click();

        expect(helpButtons[1].getAttribute('aria-expanded')).toBe('true');
        expect(omtaHelp.hidden).toBe(false);
        expect(omtaHelp.style.left).toMatch(/px$/);
        expect(omtaHelp.style.top).toMatch(/px$/);
        expect(modal.textContent).toContain('version_omta_help');

        helpButtons[2].click();
        expect(omtaHelp.hidden).toBe(true);
        expect(helpButtons[1].getAttribute('aria-expanded')).toBe('false');

        modal.querySelector('.version-modal').dispatchEvent(new Event('scroll'));
        expect(modal.querySelector('[data-version-help-copy="omtn"]').hidden).toBe(true);

        helpButtons[0].click();
        document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(modal.querySelector('[data-version-help-copy="omts"]').hidden).toBe(true);
    });

    it('closes an open help popover with Escape before closing the modal', async () => {
        const app = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, omtn_version: '3.43.0' },
        });

        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        const button = modal.querySelector('[data-version-help="omta"]');
        button.click();

        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));

        expect(document.querySelector('[data-version-modal]')).not.toBeNull();
        expect(button.getAttribute('aria-expanded')).toBe('false');
        expect(modal.querySelector('[data-version-help-copy="omta"]').hidden).toBe(true);
    });

    // omtn updates by reinstall: opening the popup auto-checks the running
    // shell against the deployment's omtd catalog and fills the status line
    // under the version; the 下载 action hands off to the download popup.
    function stubMetainfo(metainfo) {
        vi.stubGlobal('fetch', vi.fn(async () => ({
            ok: true,
            json: async () => metainfo,
        })));
    }

    function androidMetainfo(version) {
        return {
            project_version: version,
            binaries: { ['omtn-android-v' + version + '.apk']: { platform: 'android/arm64' } },
        };
    }

    // Sources rewrite: the version comparison runs where an installable card
    // exists — a desktop platform whose artifacts live in release-omtn. The
    // store-distributed android key has no official repo URL, so an android
    // shell renders no inline omtn status line at all (store copy instead).
    function desktopMetainfo(version) {
        return {
            project_version: version,
            binaries: {
                ['omtn-desktop-windows-amd64-v' + version + '.zip']: { platform: 'windows/amd64' },
            },
        };
    }

    const omtnShell = (omtn_version, platform = 'windows') => ({
        contract_version: 4,
        local_assets: true,
        platform,
        omtn_version,
    });

    async function flushAutoChecks() {
        // Two rounds: the metainfo fetch and the per-card HEAD probes each
        // settle on their own microtask queues before the section renders.
        await new Promise((resolve) => setTimeout(resolve, 0));
        await new Promise((resolve) => setTimeout(resolve, 0));
    }

    it('renders an omtn status line, no check buttons, and auto-checks on open', async () => {
        stubMetainfo(desktopMetainfo('3.44.0'));
        // The comparison needs an installable card: the desktop key links
        // release-omtn on the official channel.
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });

        await app.openVersionModal();
        await flushAutoChecks();
        const modal = document.querySelector('[data-version-modal]');

        expect(modal.querySelector('[data-version-omtn-status]')).not.toBeNull();
        expect(modal.querySelector('[data-version-omta-update]')).toBeNull();
        expect(modal.querySelector('[data-version-omtn-update]')).toBeNull();
        expect(modal.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_update_available:3.44.0');
    });

    it('omits the omtn status line when the shell version or platform is unknown', async () => {
        const withoutPlatform = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, omtn_version: '3.43.0' },
        });
        await withoutPlatform.openVersionModal();
        expect(document.querySelector('[data-version-omtn-status]')).toBeNull();

        withoutPlatform._closeVersionModal();

        const withoutVersion = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, platform: 'android' },
        });
        await withoutVersion.openVersionModal();
        expect(document.querySelector('[data-version-omtn-status]')).toBeNull();
    });

    it('triggers the in-popup downloads card for the device platform when 下载 is clicked', async () => {
        stubMetainfo(desktopMetainfo('3.44.0'));
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });
        app._shellMode = true; // omtn always runs its omta in shell mode

        await app.openVersionModal();
        await flushAutoChecks();

        const download = document.querySelector('[data-version-omtn-status] [data-version-status-action]');
        expect(download).not.toBeNull();
        expect(download.textContent).toBe('version_omtn_update_download');
        // The downloads section carries this platform's card; the 下载
        // action reuses its link (the click is the confirmation — no extra
        // dialog, and the popup stays open with the download in progress).
        const cardLink = document.querySelector('[data-version-downloads] a.download-modal-link');
        expect(cardLink).not.toBeNull();
        expect(cardLink.getAttribute('href')).toContain('omtn-desktop-windows-amd64-v3.44.0.zip');
        const external = vi.fn();
        window.__omtShellBridge = { openExternalUrl: external };
        download.click();
        await Promise.resolve();
        expect(external).toHaveBeenCalledTimes(1);
        expect(document.querySelector('[data-version-modal]')).not.toBeNull();
    });

    it('reports omtn up to date when the catalog is not newer than the running shell', async () => {
        stubMetainfo(desktopMetainfo('3.44.0'));
        const app = makeApp({ shellInfo: omtnShell('3.44.0') });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_up_to_date');
        expect(status.querySelector('[data-version-status-action]')).toBeNull();

        // A catalog older than the installed build (stale deployment) is also
        // up to date, not a downgrade prompt.
        document.querySelector('[data-version-modal]').remove();
        stubMetainfo(desktopMetainfo('3.43.0'));
        const newer = makeApp({ shellInfo: omtnShell('3.44.0') });
        await newer.openVersionModal();
        await flushAutoChecks();
        expect(document.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_update_up_to_date');
    });

    it('notes when the deployment publishes no omtn build for this platform', async () => {
        stubMetainfo({
            project_version: '3.44.0',
            binaries: { 'omtn-desktop-macos-arm64-v3.44.0.app.tar.gz': { platform: 'macos/arm64' } },
        });
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_omtn_check_no_artifact');
        expect(status.querySelector('[data-version-status-action]')).toBeNull();
    });

    it('official channel: a store-distributed android key reports no artifact even when the catalog lists it', async () => {
        // The official GitHub channel never carries APK assets (store-
        // distributed), so the official catalog's omtn-android key renders
        // the card unavailable and the omtn check honestly says so.
        stubMetainfo(androidMetainfo('3.44.0'));
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_omtn_check_no_artifact');
        expect(status.querySelector('[data-version-status-action]')).toBeNull();
    });

    it('surfaces a failed catalog fetch next to the omtn version', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false, status: 503, json: async () => ({}) })));
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_omtn_check_failed');
        expect(status.classList.contains('error')).toBe(true);
    });

    // 4.2.6 bridge path (desktop shell): ONE omtn_update_check_now call feeds
    // BOTH the omtn status line and the platform download card — the page
    // never fetches the catalog inside a shell (release assets are
    // CORS-blocked in WebKit, so the old page-side fetch reported "Load
    // failed" even while the shell's own check worked).
    function bridgeArtifact(platform = 'windows/amd64') {
        return {
            key: 'omtn-desktop-windows-amd64-v3.44.0.zip',
            platform,
            version: '3.44.0',
            size: 4096,
            sha256: 'a'.repeat(64),
            url: 'https://github.com/oh-my-term/release-omtn/releases/download/v3.44.0/omtn-desktop-windows-amd64-v3.44.0.zip',
            generated_at: '2026-09-20T00:00:00Z',
        };
    }

    function makeBridgeApp(check, invokeImpl = null) {
        const invoke = invokeImpl || vi.fn(async (command) => {
            if (command === 'omtn_update_check_now') return check;
            return { state: 'up_to_date' }; // the omta probe stays quiet
        });
        const app = makeApp({ shellInfo: omtnShell('3.43.0'), invoke });
        app._omtnUpdateBridge = () => invoke;
        return app;
    }

    it('bridge path: one check call feeds the status line and the card; the catalog is never fetched', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'update_available',
            latest_version: '3.44.0',
            platform_artifact: bridgeArtifact(),
        });

        await app.openVersionModal();
        await flushAutoChecks();

        expect(fetch).not.toHaveBeenCalled();
        const modal = document.querySelector('[data-version-modal]');
        const status = modal.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_available:3.44.0');
        expect(status.querySelector('[data-version-status-action]').textContent)
            .toBe('version_omtn_update_download');
        const card = modal.querySelector('[data-download-card="windows"]');
        expect(card).not.toBeNull();
        const link = card.querySelector('[data-download-link]');
        expect(link.tagName).toBe('A');
        expect(link.getAttribute('href')).toBe(bridgeArtifact().url);
        expect(card.querySelector('.download-modal-badge').classList.contains('available')).toBe(true);
    });

    it('bridge path: an up-to-date shell hides the bottom download block', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'up_to_date',
            latest_version: '3.43.0',
            platform_artifact: bridgeArtifact(),
        });

        await app.openVersionModal();
        await flushAutoChecks();

        expect(fetch).not.toHaveBeenCalled();
        const modal = document.querySelector('[data-version-modal]');
        expect(modal.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_update_up_to_date');
        expect(modal.querySelector('[data-version-downloads]').hidden).toBe(true);
        expect(modal.querySelector('[data-download-card="windows"]')).toBeNull();
    });

    it('bridge path: a failed check surfaces on both the status line and the downloads note', async () => {
        const app = makeBridgeApp(null, vi.fn(async (command) => {
            if (command === 'omtn_update_check_now') throw new Error('Load failed');
            return { state: 'up_to_date' };
        }));

        await app.openVersionModal();
        await flushAutoChecks();

        const modal = document.querySelector('[data-version-modal]');
        const status = modal.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_omtn_check_failed');
        expect(status.classList.contains('error')).toBe(true);
        expect(modal.querySelector('[data-version-downloads]').textContent)
            .toContain('download_load_failed');
    });

    it('bridge path: a mismatched platform artifact renders no card', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'update_available',
            latest_version: '3.44.0',
            platform_artifact: bridgeArtifact('macos/arm64'),
        });

        await app.openVersionModal();
        await flushAutoChecks();

        const modal = document.querySelector('[data-version-modal]');
        // The status line still carries the shell's verdict...
        expect(modal.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_update_available:3.44.0');
        // ...but a windows shell has no installable card from a macos artifact.
        expect(modal.querySelector('[data-download-card]')).toBeNull();
        expect(modal.querySelector('[data-version-downloads]').textContent)
            .toContain('version_omtn_check_no_artifact');
    });

    it('bridge path: a pre-4.2.6 shell (no platform_artifact field) is a shell gap, not a channel gap', async () => {
        // 2026-09-21 incident: a 4.2.5 desktop shell on the Gitee channel
        // rendered "this deployment publishes no omtn build" under a
        // perfectly real "Update 4.2.10 available" verdict — the check
        // result predates the platform_artifact field, so the popup blamed
        // the channel for the old shell.
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'update_available',
            current_version: '4.2.5',
            latest_version: '4.2.10',
            download_url: '',
        });

        await app.openVersionModal();
        await flushAutoChecks();

        const modal = document.querySelector('[data-version-modal]');
        const status = modal.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_available:4.2.10');
        // No card to focus → no download button spinning on it.
        expect(status.querySelector('[data-version-status-action]')).toBeNull();
        const note = modal.querySelector('[data-version-downloads]');
        expect(note.textContent).toContain('version_omtn_check_legacy');
        expect(note.textContent).not.toContain('version_omtn_check_no_artifact');
    });

    it('bridge path: a legacy shell with the official channel links the download page', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'update_available',
            current_version: '4.2.5',
            latest_version: '4.2.10',
            download_url: 'https://github.com/oh-my-term/release-omtn/releases/latest',
        });

        await app.openVersionModal();
        await flushAutoChecks();

        const link = document.querySelector('[data-version-downloads] a');
        expect(link).not.toBeNull();
        expect(link.getAttribute('href'))
            .toBe('https://github.com/oh-my-term/release-omtn/releases/latest');
        expect(link.textContent).toBe('version_omtn_check_legacy_link');
    });

    it('bridge path: a current shell with no artifact still reports no build', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const app = makeBridgeApp({
            state: 'update_available',
            current_version: '4.2.10',
            latest_version: '4.2.10',
        });

        await app.openVersionModal();
        await flushAutoChecks();

        const modal = document.querySelector('[data-version-modal]');
        expect(modal.querySelector('[data-version-downloads]').textContent)
            .toContain('version_omtn_check_no_artifact');
        expect(modal.querySelector('[data-version-downloads]').textContent)
            .not.toContain('version_omtn_check_legacy');
    });

    // The omta row auto-probes the OTA channel on open (side-effect-free) and
    // offers 更新 when the probe reports a new version.
    it('offers 更新 below the omta version when the probe finds an update', async () => {
        const invoke = vi.fn(async () => ({
            state: 'available',
            current_version: '3.40.1',
            latest_version: '3.41.0',
        }));
        const app = makeApp({
            shellInfo: { contract_version: 4, local_assets: true, omtn_version: '3.43.0' },
            invoke,
        });
        // The probe/confirm/apply flow itself is covered by the settings test
        // suite; here we verify the status line wires the action into it.
        let flowOpts = null;
        app._omtaCheckFlow = async (opts) => {
            flowOpts = opts;
            opts.setStatus('FLOW-RAN', false);
        };

        await app.openVersionModal();
        await flushAutoChecks();

        const modal = document.querySelector('[data-version-modal]');
        expect(modal.textContent).toContain('version_omtn_label');
        expect(modal.textContent).toContain('3.43.0');
        const omtaValue = modal.querySelector('[data-version-value="omta"]');
        expect(omtaValue.firstElementChild.textContent).toBe('3.40.1');
        const status = modal.querySelector('[data-version-omta-status]');
        expect(status.textContent).toContain('version_update_available:3.41.0');
        const update = status.querySelector('[data-version-status-action]');
        expect(update.textContent).toBe('version_omta_update_apply');

        update.click();
        await Promise.resolve();

        expect(flowOpts).not.toBeNull();
        expect(status.textContent).toContain('FLOW-RAN');
    });

    it('also offers 更新 for an already-staged omta update', async () => {
        const invoke = vi.fn(async () => ({
            state: 'update_ready',
            current_version: '3.40.1',
            latest_version: '3.41.0',
        }));
        const app = makeApp({ shellInfo: omtnShell('3.43.0'), invoke });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omta-status]');
        expect(status.textContent).toContain('version_update_available:3.41.0');
        expect(status.querySelector('[data-version-status-action]')).not.toBeNull();
    });

    it('reports omta already up to date from the auto probe', async () => {
        const app = makeApp({ shellInfo: omtnShell('3.43.0') });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omta-status]');
        expect(status.textContent).toContain('version_update_up_to_date');
        expect(status.querySelector('[data-version-status-action]')).toBeNull();
    });

    it('surfaces a probe failure as a diagnostic on the omta row', async () => {
        const invoke = vi.fn(async () => { throw new Error('no update channel'); });
        const app = makeApp({ shellInfo: omtnShell('3.43.0'), invoke });

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omta-status]');
        expect(status.textContent).toContain('version_omta_check_failed');
        // Not silently blank like the old behavior (this harness's t() does
        // not interpolate, so only the key is asserted here; download_modal
        // covers the interpolated message).
        expect(status.classList.contains('error')).toBe(true);
    });

    it('surfaces a quarantined omta probe as an error status', async () => {
        const invoke = vi.fn(async () => ({
            state: 'quarantined',
            current_version: '3.40.1',
            latest_version: '3.41.0',
        }));
        const app = makeApp({ shellInfo: omtnShell('3.43.0'), invoke });
        app._omtaResultMessage = () => 'QUARANTINED-MSG';

        await app.openVersionModal();
        await flushAutoChecks();

        const status = document.querySelector('[data-version-omta-status]');
        expect(status.textContent).toContain('QUARANTINED-MSG');
        expect(status.classList.contains('error')).toBe(true);
        expect(status.querySelector('[data-version-status-action]')).toBeNull();
    });
});

describe('version popup copy affordances', () => {
    const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

    function makeCopyApp(shellInfo) {
        const written = [];
        const app = makeApp({ shellInfo });
        window.__omtShellBridge = {
            writeClipboardText: vi.fn(async (_win, _info, { text }) => { written.push(text); }),
        };
        app.showToast = vi.fn();
        return { app, written };
    }

    it('renders the copy-all button left of close in the header', async () => {
        const { app } = makeCopyApp({ contract_version: 4, local_assets: true, omtn_version: '3.43.0' });

        await app.openVersionModal();
        const header = document.querySelector('.version-modal-header');
        const copyAll = header.querySelector('[data-version-copy-all]');
        const close = header.querySelector('[data-version-close]');
        expect(copyAll).not.toBeNull();
        expect(close).not.toBeNull();
        // Positional requirement: the copy button precedes the close button.
        expect(copyAll.previousElementSibling).toBeNull();
        expect(copyAll.nextElementSibling).toBe(close);
        expect(downloadsSource.indexOf('data-version-copy-all'))
            .toBeLessThan(downloadsSource.indexOf('data-version-close'));
        expect(stylesSource).toMatch(/\.version-modal-actions/);
    });

    it('copies every listed component as name+version lines', async () => {
        const { app, written } = makeCopyApp({ contract_version: 4, local_assets: true, omtn_version: '3.43.0' });

        await app.openVersionModal();
        document.querySelector('[data-version-copy-all]').click();
        await flush();

        expect(written).toEqual(['version_omts_label 3.40.0\nversion_omta_label 3.40.1\nversion_omtn_label 3.43.0']);
        // The toast echoes exactly what landed in the clipboard.
        expect(app.showToast).toHaveBeenCalledWith('version_omts_label 3.40.0 / version_omta_label 3.40.1 / version_omtn_label 3.43.0');
    });

    it('copies one component on a version-number tap', async () => {
        const { app, written } = makeCopyApp(null);

        await app.openVersionModal();
        const omtaNumber = document.querySelector('[data-version-value="omta"] .version-number');
        omtaNumber.click();
        await flush();

        expect(written).toEqual(['version_omta_label 3.40.1']);
        expect(app.showToast).toHaveBeenCalledWith('version_omta_label 3.40.1');
    });

    it('refuses to copy an unresolved version placeholder', async () => {
        const { app, written } = makeCopyApp(null);

        await app.openVersionModal();
        const omtsNumber = document.querySelector('[data-version-omts]');
        omtsNumber.textContent = 'loading';
        omtsNumber.click();
        await flush();

        expect(written).toEqual([]);
        expect(app.showToast).toHaveBeenCalledWith('copy_failed');

        // The header button has nothing copyable either (omta stubbed out).
        omtsNumber.closest('[data-version-modal]').querySelectorAll('.version-number')
            .forEach((el) => { el.textContent = 'version_unknown'; });
        document.querySelector('[data-version-copy-all]').click();
        await flush();
        expect(written).toEqual([]);
        expect(app.showToast).toHaveBeenLastCalledWith('copy_failed');
    });

    it('resolves omts version from workspace account profiles when primary server is unavailable', async () => {
        const app = makeApp({
            shellInfo: { contract_version: 7, local_assets: true, workspace_first: true, omtn_version: '5.8.0' },
        });
        app._workspacePrimaryUnavailable = true;
        app._serverUrl = '';
        app._workspaceProfiles = [
            { id: 'acct_a', name: 'Prod CN', web_base_url: 'https://cn.example.com/', needs_sign_in: false },
            { id: 'acct_b', name: 'Prod US', web_base_url: 'https://us.example.com/', needs_sign_in: false },
        ];
        app._workspaceServerRequest = async (profile, method, path) => {
            expect(method).toBe('GET');
            expect(path).toBe('/api/v1/version');
            if (profile.id === 'acct_a') return { project_version: '5.8.0' };
            throw new Error('unsupported workspace request');
        };
        vi.stubGlobal('fetch', async (url) => {
            if (url === 'https://us.example.com/api/v1/version') {
                return { ok: true, json: async () => ({ project_version: '5.7.2' }) };
            }
            return { ok: false, json: async () => null };
        });

        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        expect(modal.querySelector('[data-version-omts]').textContent).toBe('5.8.0');
        expect(modal.querySelector('.version-omts-sub')?.textContent).toContain('Prod CN 5.8.0');
        expect(modal.querySelector('.version-omts-sub')?.textContent).toContain('Prod US 5.7.2');
        expect(app._serverVersion).toBe('5.8.0');
    });

    it('bridge path: an older mirror artifact renders the older badge instead of current', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const invoke = vi.fn(async (command) => {
            if (command === 'omtn_update_check_now') {
                return {
                    state: 'up_to_date',
                    current_version: '5.11.1-beta.2',
                    latest_version: '5.9.0',
                    catalog_url: 'https://mirror.example/share/omtd/dist/metainfo.json',
                    platform_artifact: {
                        key: 'omtn-desktop-macos-arm64-v5.9.0.app.tar.gz',
                        platform: 'macos/arm64',
                        version: '5.9.0',
                        size: 4096,
                        sha256: 'a'.repeat(64),
                        url: 'https://mirror.example/share/omtd/dist/omtn-desktop-macos-arm64-v5.9.0.app.tar.gz',
                    },
                };
            }
            return { state: 'up_to_date', current_version: '5.11.3-beta.2' };
        });
        const app = makeApp({
            shellInfo: { contract_version: 7, desktop_shell: true, local_assets: true, platform: 'macos', omtn_version: '5.11.1-beta.2' },
            invoke,
        });
        app._omtnUpdateBridge = () => invoke;

        await app.openVersionModal();
        await flush();

        const modal = document.querySelector('[data-version-modal]');
        expect(modal.querySelector('[data-version-omtn-status]').textContent).toContain('version_update_up_to_date');
        expect(modal.querySelector('[data-version-downloads]').hidden).toBe(true);
        expect(modal.querySelector('[data-download-card="macos"]')).toBeNull();
        expect(app._isVersionText('5.11.1-beta.2')).toBe(true);
        expect(app._compareVersions('5.11.1', '5.11.1-beta.2')).toBeGreaterThan(0);
        expect(app._compareVersions('5.11.1-beta.2', '5.11.1-beta.1')).toBeGreaterThan(0);
        expect(app._compareVersions('5.11.1-beta.10', '5.11.1-beta.2')).toBeGreaterThan(0);
        // Canonical release ladder: prev stable < 0.dev < alpha < beta < rc < stable
        const ladder = [
            '5.14.1',
            '5.14.2-0.dev.20270101.g0123456',
            '5.14.2-0.dev.20270102.ge117d42',
            '5.14.2-alpha.1',
            '5.14.2-beta.1',
            '5.14.2-beta.2',
            '5.14.2-rc.1',
            '5.14.2',
        ];
        for (let i = 0; i < ladder.length - 1; i++) {
            expect(app._compareVersions(ladder[i + 1], ladder[i])).toBeGreaterThan(0);
        }
    });

    it('developer mode omtn target picker fetches a verified versioned build and updates the card', async () => {
        vi.stubGlobal('fetch', vi.fn());
        const invoke = vi.fn(async (command, args) => {
            if (command === 'omtn_update_check_now' && args?.version === '5.11.1-beta.2') {
                return {
                    state: 'update_available',
                    current_version: '5.11.0',
                    latest_version: '5.11.1-beta.2',
                    catalog_url: 'https://mirror.example/share/omtd/dist/metainfo-v5.11.1-beta.2.json',
                    platform_artifact: {
                        key: 'omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz',
                        platform: 'macos/arm64',
                        version: '5.11.1-beta.2',
                        size: 4096,
                        sha256: 'b'.repeat(64),
                        url: 'https://mirror.example/share/omtd/dist/omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz',
                    },
                };
            }
            if (command === 'omtn_update_check_now') {
                return {
                    state: 'up_to_date',
                    current_version: '5.11.0',
                    latest_version: '5.9.0',
                    platform_artifact: {
                        key: 'omtn-desktop-macos-arm64-v5.9.0.app.tar.gz',
                        platform: 'macos/arm64',
                        version: '5.9.0',
                        size: 4096,
                        sha256: 'a'.repeat(64),
                        url: 'https://mirror.example/share/omtd/dist/omtn-desktop-macos-arm64-v5.9.0.app.tar.gz',
                    },
                };
            }
            return { state: 'up_to_date', current_version: '5.11.2' };
        });
        const app = makeApp({
            shellInfo: { contract_version: 7, desktop_shell: true, local_assets: true, platform: 'macos', omtn_version: '5.11.0' },
            invoke,
        });
        app._omtnUpdateBridge = () => invoke;
        app._developerMode = () => true;

        await app.openVersionModal();
        await flush();

        const modal = document.querySelector('[data-version-modal]');
        const disclosure = modal.querySelector('.omta-target-disclosure');
        expect(disclosure).not.toBeNull();
        expect(disclosure.open).toBe(false);
        const input = modal.querySelector('[data-omtn-version]');
        const btn = modal.querySelector('[data-omtn-fetch]');
        expect(input).not.toBeNull();
        expect(btn).not.toBeNull();

        input.value = 'v5.11.1-beta.2';
        btn.click();
        await flush();

        expect(invoke).toHaveBeenCalledWith('omtn_update_check_now', { version: '5.11.1-beta.2' });
        expect(modal.querySelector('[data-version-downloads]').hidden).toBe(false);
        const card = modal.querySelector('[data-download-card="macos"]');
        expect(card.textContent).toContain('omtn-desktop-macos-arm64-v5.11.1-beta.2.app.tar.gz');
        expect(card.querySelector('.download-modal-badge').classList.contains('target')).toBe(true);
        expect(modal.querySelector('[data-omtn-target-status]').textContent).toContain('target_omtn_ready');
    });

    it('omits China ICP filing on iOS and provides a quick shortcut to Settings -> Sources & Updates', async () => {
        const openOmtSourceSettings = vi.fn();
        const app = makeApp({
            shellInfo: {
                contract_version: 7,
                mobile_shell: true,
                local_assets: true,
                platform: 'ios',
                omtn_version: '5.11.4',
            },
        });
        app.openOmtSourceSettings = openOmtSourceSettings;

        await app.openVersionModal();
        const modal = document.querySelector('[data-version-modal]');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('[data-app-filing-link]')).toBeNull();
        expect(modal.textContent).not.toContain('ICP');

        const jumpBtn = modal.querySelector('[data-version-source-settings]');
        expect(jumpBtn).not.toBeNull();
        jumpBtn.click();
        expect(document.querySelector('[data-version-modal]')).toBeNull();
        expect(openOmtSourceSettings).toHaveBeenCalledTimes(1);
    });

    it('shows red dot on gear and Version menu item when an update is found, clearing gear dot on menu open', () => {
        const sidebarSource = readSource('js/sidebar.js');
        document.body.innerHTML = `
            <div>
                <button class="menu-btn" data-act="toggle-menu"></button>
                <div id="headerMenu">
                    <button type="button" id="versionMenuItem" class="menu-item" data-act="open-version-modal"></button>
                </div>
            </div>
        `;
        const app = new Function(`return new (class SidebarHost {
            constructor() {
                this._syncRemoteDebugIndicators = () => {};
                this._syncPasteFileMenuItem = () => {};
                this._syncPlanTabVisibility = () => {};
            }
            ${sidebarSource}
        })();`)();

        const gear = document.querySelector('.menu-btn');
        const versionItem = document.getElementById('versionMenuItem');

        app.setOmtaUpdateAvailable({ state: 'available', latest_version: '5.12.0' });
        expect(gear.classList.contains('has-update-badge')).toBe(true);
        expect(versionItem.classList.contains('has-update-badge')).toBe(true);

        // Opening the gear menu clears the gear dot immediately while keeping the item dot.
        app.toggleMenu();
        expect(gear.classList.contains('has-update-badge')).toBe(false);
        expect(versionItem.classList.contains('has-update-badge')).toBe(true);

        // Closing the menu does not bring back the dismissed gear dot; item dot stays until updated.
        app.closeMenu();
        expect(gear.classList.contains('has-update-badge')).toBe(false);
        expect(versionItem.classList.contains('has-update-badge')).toBe(true);

        // Clearing availability (up_to_date) removes both badges.
        app.setOmtaUpdateAvailable(null);
        expect(gear.classList.contains('has-update-badge')).toBe(false);
        expect(versionItem.classList.contains('has-update-badge')).toBe(false);
    });
});

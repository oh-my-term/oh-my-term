// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

// iOS version check: the App Store is the only omtn distribution channel
// there, so the omtn version row queries the iTunes lookup API instead of
// the omtd catalog. Newer store version → deep-link the store page; absent
// listing (TestFlight) and failed lookups must NOT read as "up to date".

const downloadsSource = readSource('js/downloads.js');

const LOOKUP_URL = 'https://itunes.apple.com/lookup?bundleId=com.ohmyterm.mobile';

function makeApp({ shellInfo, openExternalUrl } = {}) {
    window.__omtShellBridge = {
        openExternalUrl: openExternalUrl || vi.fn(async () => {}),
    };
    return new Function(`return new (class App {
        constructor() {
            this.t = (key, vars = {}) => vars.version ? key + ':' + vars.version : key;
            this.tHtml = this.t;
            this._shellInfo = ${JSON.stringify(shellInfo)};
        }
        ${downloadsSource}
    })();`)();
}

function makeOverlay() {
    const overlay = document.createElement('div');
    overlay.innerHTML = '<span class="version-omtn-status" data-version-omtn-status role="status"></span>';
    document.body.appendChild(overlay);
    return overlay;
}

function stubLookup(body, ok = true) {
    return vi.stubGlobal('fetch', vi.fn(async (url) => {
        if (String(url).startsWith(LOOKUP_URL)) {
            return { ok, json: async () => body };
        }
        throw new Error('unexpected fetch: ' + url);
    }));
}

const IOS_SHELL = { mobile_shell: true, platform: 'ios', omtn_version: '3.86.25', contract_version: 5 };

describe('iOS App Store version check', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        window.__omtShellBridge = null;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('offers the store page jump when the store ships a newer version', async () => {
        const openExternalUrl = vi.fn(async () => {});
        const app = makeApp({ shellInfo: IOS_SHELL, openExternalUrl });
        stubLookup({ resultCount: 1, results: [{ version: '3.90.0', trackId: 1234567 }] });
        const overlay = makeOverlay();

        await app._omtnAutoCheck(overlay);

        const status = overlay.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_available:3.90.0');
        status.querySelector('button').click();
        expect(openExternalUrl).toHaveBeenCalledWith(
            window,
            app._shellInfo,
            { url: 'https://apps.apple.com/app/id1234567' },
        );
    });

    it('reads a same-or-older store version as up to date', async () => {
        const app = makeApp({ shellInfo: IOS_SHELL });
        stubLookup({ resultCount: 1, results: [{ version: '3.86.25', trackId: 1234567 }] });
        const overlay = makeOverlay();

        await app._omtnAutoCheck(overlay);

        expect(overlay.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_update_up_to_date');
    });

    it('shows the absent-listing state when the app is not on the store yet', async () => {
        const app = makeApp({ shellInfo: IOS_SHELL });
        stubLookup({ resultCount: 0, results: [] });
        const overlay = makeOverlay();

        await app._omtnAutoCheck(overlay);

        expect(overlay.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_ios_store_absent');
    });

    it('renders lookup failures as failures, never as "up to date"', async () => {
        const app = makeApp({ shellInfo: IOS_SHELL });
        vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false, status: 503 })));
        const overlay = makeOverlay();

        await app._omtnAutoCheck(overlay);

        const text = overlay.querySelector('[data-version-omtn-status]').textContent;
        expect(text).toContain('version_omtn_check_failed');
        expect(text).not.toContain('version_update_up_to_date');
    });
});

// Android (field report 2026-09-24): the shell deliberately ships NO
// omtn_update_check_now (crates/omtn-android, gitea#27 — store builds are
// store-managed, sideloads update by installing a newer APK) yet reports
// the omtn_update_check capability bit for the settings/set commands. The
// desktop bridge path therefore must not run: it surfaced "Command
// omtn_update_check_now not allowed by ACL". The same ACL gap applies to
// the channel-validate probes — mobile shells report OMTN_CONTRACT 6 but
// never shipped the validate commands, so the probe bridge is null there
// and every validate-gated flow keeps its direct-save path.
const ANDROID_SHELL = {
    mobile_shell: true, platform: 'android', omtn_version: '4.2.13',
    omtn_update_check: true, contract_version: 6, local_assets: true,
    installer_apk: true,
};

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start + signature.length - 1);
    let depth = 0;
    for (; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

describe('android version check: no shell command the ACL rejects', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        window.__omtShellBridge = null;
    });

    it('checks the selected Android mirror and offers its signed APK', async () => {
        const app = makeApp({ shellInfo: ANDROID_SHELL });
        const base = 'https://mirror.example/dist';
        const key = 'omtn-android-v5.8.13.apk';
        const invoke = vi.fn(async () => ({ project_version: '5.8.13', binaries: [{ key }] }));
        window.__omtShellBridge = { invokeCommand: () => invoke, validateExternalUrl: url => url };
        app._resolveMirror = () => ({ omtnCatalog: base + '/metainfo.json', downloads: { omtn: base } });
        app._readDefaultMirrorId = () => 'custom';
        app.escAttr = app.escHtml = String;
        app._shellMode = true;
        app._downloadInstallerNatively = vi.fn(async () => {});
        const overlay = makeOverlay();
        overlay.insertAdjacentHTML('beforeend', '<div data-version-downloads></div>');
        await app._omtnAutoCheck(overlay);
        expect(invoke).toHaveBeenCalledWith('installer_metainfo_verify', { metainfoUrl: base + '/metainfo.json' });
        expect(overlay.querySelector('[data-version-omtn-status]').textContent).toContain('5.8.13');
        overlay.querySelector('[data-download-link]').click();
        expect(app._downloadInstallerNatively.mock.calls[0][0]).toMatchObject({
            binaryKey: key, catalogUrl: base + '/metainfo.json',
        });
    });

    it('shows failed APK signature checks without offering a download', async () => {
        const app = makeApp({ shellInfo: ANDROID_SHELL });
        window.__omtShellBridge.invokeCommand = () => async () => { throw new Error('bad signature'); };
        const overlay = makeOverlay();
        await app._omtnAutoCheck(overlay);
        expect(overlay.textContent).toContain('version_omtn_check_failed');
        expect(overlay.querySelector('[data-download-link]')).toBeNull();
    });

    it('store builds name the store as the update channel', async () => {
        const app = makeApp({ shellInfo: { ...ANDROID_SHELL, installer_apk: false } });
        const overlay = makeOverlay();
        overlay.insertAdjacentHTML('beforeend', '<div data-version-downloads></div>');

        await app._omtnAutoCheck(overlay);

        expect(overlay.querySelector('[data-version-omtn-status]').textContent)
            .toContain('version_omtn_android_store');
    });

    it('uses native omtn_store_update_check on Google Play builds and opens Google Play on update', async () => {
        const invoked = [];
        const openExternalUrl = vi.fn(async () => {});
        const app = makeApp({
            shellInfo: { ...ANDROID_SHELL, installer_apk: false, omtn_store_update_check: true },
            openExternalUrl,
        });
        window.__omtShellBridge.invokeCommand = () => async (cmd) => {
            invoked.push(cmd);
            return {
                state: 'update_available',
                store: 'google_play',
                current_version: '4.2.13',
                latest_version: '5.9.0',
                store_url: 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile',
            };
        };
        const overlay = makeOverlay();
        overlay.insertAdjacentHTML('beforeend', '<div data-version-downloads></div>');

        await app._omtnAutoCheck(overlay);

        expect(invoked).toEqual(['omtn_store_update_check']);
        const status = overlay.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_available:5.9.0');
        status.querySelector('button').click();
        expect(openExternalUrl).toHaveBeenCalledWith(
            window,
            app._shellInfo,
            { url: 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile' },
        );
    });

    it('uses native omtn_store_update_check on Mac App Store builds and opens App Store on update', async () => {
        const invoked = [];
        const openExternalUrl = vi.fn(async () => {});
        const app = makeApp({
            shellInfo: {
                desktop_shell: true,
                mobile_shell: false,
                platform: 'macos',
                omtn_version: '5.8.0',
                contract_version: 6,
                app_store_managed: true,
                omtn_update_check: false,
                omtn_store_update_check: true,
            },
            openExternalUrl,
        });
        window.__omtShellBridge.invokeCommand = () => async (cmd) => {
            invoked.push(cmd);
            return {
                state: 'update_available',
                store: 'app_store',
                current_version: '5.8.0',
                latest_version: '5.9.0',
                store_url: 'https://apps.apple.com/app/id6812598428',
            };
        };
        const overlay = makeOverlay();
        overlay.insertAdjacentHTML('beforeend', '<div data-version-downloads></div>');

        await app._omtnAutoCheck(overlay);

        expect(invoked).toEqual(['omtn_store_update_check']);
        const status = overlay.querySelector('[data-version-omtn-status]');
        expect(status.textContent).toContain('version_update_available:5.9.0');
        status.querySelector('button').click();
        expect(openExternalUrl).toHaveBeenCalledWith(
            window,
            app._shellInfo,
            { url: 'https://apps.apple.com/app/id6812598428' },
        );
    });

    it('surfaces native omtn_store_update_check errors without reporting up to date', async () => {
        const app = makeApp({
            shellInfo: { ...IOS_SHELL, omtn_store_update_check: true },
        });
        window.__omtShellBridge.invokeCommand = () => async () => {
            throw new Error('store unreachable');
        };
        const overlay = makeOverlay();
        overlay.insertAdjacentHTML('beforeend', '<div data-version-downloads></div>');

        await app._omtnAutoCheck(overlay);

        const text = overlay.querySelector('[data-version-omtn-status]').textContent;
        expect(text).toContain('version_omtn_check_failed');
        expect(text).not.toContain('version_update_up_to_date');
    });

    it('the channel-validate probe bridge is null on mobile even at contract 6 (android never shipped the commands)', () => {
        const settingsSrc = readSource('js/settings.js');
        const body = extractMethod(settingsSrc, '_omtaValidateBridge() {');
        expect(body).not.toBeNull();
        // eslint-disable-next-line no-new-func
        const fn = new Function(`return (${body.replace('_omtaValidateBridge() {', 'function() {')});`)();
        expect(fn.call({ _shellInfo: ANDROID_SHELL })).toBeNull();
        // desktop at contract 6 with local assets keeps the probe bridge
        const desktopBridge = () => 'invoke';
        expect(fn.call({
            _shellInfo: { mobile_shell: false, contract_version: 6, local_assets: true },
            _omtaUpdateBridge: desktopBridge,
        })).toBe('invoke');
        // and an older desktop shell keeps the direct-save path
        expect(fn.call({
            _shellInfo: { mobile_shell: false, contract_version: 5, local_assets: true },
            _omtaUpdateBridge: desktopBridge,
        })).toBeNull();
    });
});

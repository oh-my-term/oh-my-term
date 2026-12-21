import { readSource } from './helpers/source.js';
import { describe, it, expect, beforeEach } from 'vitest';
import { existsSync, readFileSync } from 'fs';
import { join } from 'path';
import { JSDOM } from 'jsdom';
import { validateExternalUrl } from '../shell_bridge.js';

const __dirname = import.meta.dirname;
const bodyHtml = readSource('body.html');
const appSource = readSource('js/app.js');
const downloadsPath = join(__dirname, '..', 'downloads.js');
const downloadsSource = existsSync(downloadsPath) ? readFileSync(downloadsPath, 'utf-8') : '';

describe('Download pipeline behavior (cards + native installer flow)', () => {
    function makeApp(extraCtor = '', extraFetch = '') {
        return new Function(`return class App {
            constructor() {
                this._serverUrl = 'https://example.test/omt';
                this._deducedPrefix = () => '/omt';
                this.escHtml = (s) => String(s);
                this.escAttr = (s) => String(s);
                this.t = (k, vars) => {
                    if (!vars || Object.keys(vars).length === 0) return k;
                    const first = Object.values(vars)[0];
                    return first == null ? k : \`\${k}:\${first}\`;
                };
                this.tHtml = this.t;
                ${extraCtor}
            }
            ${downloadsSource}
        }`)();
    }

    beforeEach(() => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>', {
            url: 'https://example.test/omt/ui/terminal.deadbeef.html',
        });
        globalThis.window = dom.window;
        window.__omtShellBridge = { validateExternalUrl };
        globalThis.document = dom.window.document;
    });

    function cardsFor(version) {
        return [
            { platform: 'windows', titleKey: 'download_platform_windows', available: true, binaryKey: 'omtn-desktop-windows-amd64-v' + version + '.zip', version, generatedAt: '', url: 'https://example.test/omt/dist/win-' + version + '.zip' },
            { platform: 'macos', titleKey: 'download_platform_macos', available: true, binaryKey: 'omtn-desktop-macos-arm64-v' + version + '.app.tar.gz', version, generatedAt: '', url: 'https://example.test/omt/dist/mac-' + version + '.app.tar.gz' },
            { platform: 'android', titleKey: 'download_platform_android', available: true, binaryKey: 'omtn-android-v' + version + '.apk', version, generatedAt: '', url: 'https://example.test/omt/dist/android-' + version + '.apk' },
        ];
    }

    function setUserAgent(ua) {
        Object.defineProperty(window.navigator, 'userAgent', { value: ua, configurable: true });
    }

    // makeApp embeds the ctor body in `new Function`, which sees only globals —
    // inline the cards as JSON instead of closing over cardsFor.
    function shellCardsCtor(shellInfo, version) {
        return `
            this._shellMode = true;
            this._shellInfo = ${JSON.stringify(shellInfo)};
            this._fetchDownloadCards = async () => ${JSON.stringify(cardsFor(version))};
        `;
    }

    function activePlatform() {
        const active = document.querySelector('[data-download-tab].active');
        return active ? active.getAttribute('data-download-tab') : '';
    }

    function visiblePlatforms() {
        return Array.from(document.querySelectorAll('[data-download-card]'))
            .filter((el) => !el.hidden)
            .map((el) => el.getAttribute('data-download-card'));
    }



    it('maps omtn-desktop and omtn-android binaries from metainfo into Windows, macOS, and Android cards', () => {
        // Sources rewrite: official per-component channels only — cards link
        // into the omtn component repo (the retired self-hosted /dist
        // channel no longer feeds the download modal).
        const App = makeApp();
        const app = new App();
        const cards = app._buildDownloadCards({
            project_version: '3.39.98',
            binaries: {
                'omtc-windows-amd64-v3.39.30.exe': { platform: 'windows/amd64' },
                'omtn-desktop-windows-amd64-v3.39.98.zip': { platform: 'windows/amd64', generated_at: '2026-07-07T08:00:00Z' },
                'omtn-desktop-macos-arm64-v3.39.98.app.tar.gz': { platform: 'macos/arm64', generated_at: '2026-07-07T08:10:00Z' },
                'omtn-android-v3.39.98.apk': { platform: 'android/arm64', generated_at: '2026-07-07T08:20:00Z' },
                'omtn-android-v3.39.98.aab': { platform: 'android/arm64' },
            },
        });
        expect(cards.map((card) => card.platform)).toEqual(['windows', 'macos', 'android']);
        expect(cards.every((card) => card.available)).toBe(true);
        expect(cards[0].binaryKey).toBe('omtn-desktop-windows-amd64-v3.39.98.zip');
        expect(cards[1].binaryKey).toBe('omtn-desktop-macos-arm64-v3.39.98.app.tar.gz');
        expect(cards[2].binaryKey).toBe('omtn-android-v3.39.98.apk');
        expect(cards[0].generatedAt).toBe('2026-07-07T08:00:00Z');
        expect(cards[1].generatedAt).toBe('2026-07-07T08:10:00Z');
        expect(cards[2].generatedAt).toBe('2026-07-07T08:20:00Z');
        expect(cards[0].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-windows-amd64-v3.39.98.zip');
        expect(cards[1].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-macos-arm64-v3.39.98.app.tar.gz');
        expect(cards[2].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-android-v3.39.98.apk');

    });

    it('ignores stale or non-apk mobile artifacts when selecting the Android card', () => {
        const App = makeApp();
        const app = new App();
        const cards = app._buildDownloadCards({
            project_version: '9.8.7',
            binaries: {
                'omtn-android-v9.8.6.apk': { platform: 'android/arm64' },
                'omtn-android-v9.8.7.aab': { platform: 'android/arm64' },
                'omtn-android-v9.8.7.apk': { platform: 'android/arm64' },
            },
        });
        expect(cards[2].binaryKey).toBe('omtn-android-v9.8.7.apk');
    });

    it('marks cards unavailable when metainfo lacks app binaries', () => {
        const App = makeApp();
        const app = new App();
        const cards = app._buildDownloadCards({
            project_version: '3.39.98',
            binaries: {
                'omtc-windows-amd64-v3.39.30.exe': { platform: 'windows/amd64' },
            },
        });
        expect(cards).toHaveLength(3);
        expect(cards.every((card) => card.available === false)).toBe(true);
    });

    it('fetches metainfo and renders cards without cross-origin HEAD probes', async () => {
        // Sources rewrite: the only channel left is official (cross-origin,
        // CORS-less) — the availability probe is skipped entirely, so the
        // only network request is the catalog fetch itself.
        const App = makeApp();
        const requests = [];
        globalThis.fetch = async (url, options = {}) => {
            requests.push({ url, method: options.method || 'GET' });
            if (String(url).includes('/metainfo.json')) {
                return {
                    ok: true,
                    json: async () => ({
                        project_version: '3.39.98',
                        binaries: {
                            'omtn-desktop-windows-amd64-v3.39.98.zip': { platform: 'windows/amd64', generated_at: '2026-07-07T08:00:00Z' },
                            'omtn-desktop-macos-arm64-v3.39.98.app.tar.gz': { platform: 'macos/arm64', generated_at: '2026-07-07T08:10:00Z' },
                            'omtn-android-v3.39.98.apk': { platform: 'android/arm64', generated_at: '2026-07-07T08:20:00Z' },
                        },
                    }),
                };
            }
            if (String(url).includes('omtn-android-v3.39.98.apk')) {
                return { ok: false };
            }
            return { ok: true };
        };
        const app = new App();
        const cards = await app._fetchDownloadCards();
        expect(cards.map((card) => card.available)).toEqual([true, true, true]);
        expect(cards[0].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-windows-amd64-v3.39.98.zip');
        expect(cards[1].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-macos-arm64-v3.39.98.app.tar.gz');
        expect(cards[2].url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-android-v3.39.98.apk');

        expect(requests).toHaveLength(1);
        expect(requests[0].url).toContain('/release-omtn/releases/latest/download/metainfo.json');
    });






    it('cache-busts binary URLs with the versioned key', () => {
        const App = makeApp();
        const app = new App();
        const url = app._downloadBinaryUrl('omtn-desktop-windows-amd64-v3.47.3.zip');
        expect(url).toContain('github.com/oh-my-term/release-omtn/releases/latest/download/omtn-desktop-windows-amd64-v3.47.3.zip');
        expect(url).toContain('?v=omtn-desktop-windows-amd64-v3.47.3.zip');
    });

    describe('official per-component channel (gitea#14 split, latest release)', () => {
        // Default makeApp has no install source configured → the official
        // GitHub per-component repos are the default download channel.
        const OFFICIAL_BASES = {
            omtc: 'https://github.com/oh-my-term/release-omtc/releases/latest/download',
            omtn: 'https://github.com/oh-my-term/release-omtn/releases/latest/download',
            omts: 'https://github.com/oh-my-term/release-omts/releases/latest/download',
        };

        it('derives the catalog from the omtc channel repo (official-only since the sources rewrite)', () => {
            const App = makeApp();
            const app = new App();
            expect(app._downloadCatalogUrl().startsWith(OFFICIAL_BASES.omtc + '/metainfo.json?nocache=')).toBe(true);
        });

        it('maps artifact keys to their component repo by prefix', () => {
            const App = makeApp();
            const app = new App();
            expect(app._downloadBinaryUrl('omtn-desktop-macos-arm64-v3.86.30.app.tar.gz'))
                .toBe(OFFICIAL_BASES.omtn + '/omtn-desktop-macos-arm64-v3.86.30.app.tar.gz?v=omtn-desktop-macos-arm64-v3.86.30.app.tar.gz');
            expect(app._downloadBinaryUrl('omtc-linux-amd64-v3.56.3.gz'))
                .toBe(OFFICIAL_BASES.omtc + '/omtc-linux-amd64-v3.56.3.gz?v=omtc-linux-amd64-v3.56.3.gz');
        });

        it('routes mobile APK and IPA keys to the omtn release channel and rejects unknown prefixes', () => {
            const App = makeApp();
            const app = new App();
            expect(app._downloadBinaryUrl('omtn-android-v3.86.30.apk'))
                .toBe(OFFICIAL_BASES.omtn + '/omtn-android-v3.86.30.apk?v=omtn-android-v3.86.30.apk');
            expect(app._downloadBinaryUrl('omtn-ios-v3.86.30.ipa'))
                .toBe(OFFICIAL_BASES.omtn + '/omtn-ios-v3.86.30.ipa?v=omtn-ios-v3.86.30.ipa');
            expect(app._downloadBinaryUrl('unknown-v1.0.0.bin')).toBe('');
            const cards = app._buildDownloadCards({
                project_version: '3.86.30',
                binaries: {
                    'omtn-desktop-windows-amd64-v3.86.30.zip': { platform: 'windows/amd64' },
                    'omtn-android-v3.86.30.apk': { platform: 'android/arm64' },
                },
            });
            const android = cards.find((card) => card.platform === 'android');
            expect(android.binaryKey).toBe('omtn-android-v3.86.30.apk');
            expect(android.available).toBe(true);
            expect(android.url).toContain(OFFICIAL_BASES.omtn + '/omtn-android-v3.86.30.apk');
            const windows = cards.find((card) => card.platform === 'windows');
            expect(windows.available).toBe(true);
            expect(windows.url).toContain(OFFICIAL_BASES.omtn + '/');
        });

        it('skips the cross-origin availability probe on the official channel', async () => {
            const App = makeApp();
            const app = new App();
            let probes = 0;
            globalThis.fetch = async () => {
                probes += 1;
                return { ok: true };
            };
            const cards = await app._probeDownloadCards([
                { platform: 'windows', available: true, url: OFFICIAL_BASES.omtn + '/omtn-desktop-windows-amd64-v3.86.30.zip' },
            ]);
            // GitHub release assets are cross-origin with no CORS headers:
            // a HEAD would always reject and mark the card unavailable (a
            // false negative), so the official channel trusts the pipeline
            // instead of probing.
            expect(probes).toBe(0);
            expect(cards[0].available).toBe(true);
        });
    });









    describe('native installer pipeline (omtn mechanism, omta policy)', () => {
        const MAC_KEY = 'omtn-desktop-macos-arm64-v3.61.4.app.tar.gz';

        function nativeShellApp({ invoke, toasts, shellInfo, cardPlatform, cardKey, cardTitleKey }) {
            window.__OMT_SHELL_INVOKE__ = invoke;
            // new Function bodies only see globals — route the toast sink
            // through globalThis instead of closing over `toasts`.
            globalThis.__testToasts = toasts;
            const listeners = [];
            window.__TAURI__ = {
                event: {
                    listen: async (name, cb) => {
                        listeners.push([name, cb]);
                        return () => {};
                    },
                },
            };
            const platform = cardPlatform || 'macos';
            const binaryKey = cardKey || MAC_KEY;
            const App = makeApp(`
                this._shellMode = true;
                this._shellInfo = ${JSON.stringify(shellInfo || { contract_version: 5, platform: 'macos', desktop_shell: true })};
                this.showToast = (msg) => globalThis.__testToasts.push(String(msg));
                this._fetchDownloadCards = async () => [
                    { platform: ${JSON.stringify(platform)}, titleKey: ${JSON.stringify(cardTitleKey || 'download_platform_macos')}, available: true, binaryKey: ${JSON.stringify(binaryKey)}, version: '3.61.4', generatedAt: '', url: 'https://example.test/omt/dist/${binaryKey}' },
                ];
            `);
            return { app: new App(), listeners };
        }

        function drain() {
            return new Promise((resolve) => setTimeout(resolve, 0));
        }

        it('verifies natively, downloads with progress, and saves the verified file', async () => {
            const toasts = [];
            const calls = [];
            const captured = {};
            const invoke = async (cmd, args = {}) => {
                calls.push([cmd, args]);
                if (cmd === 'installer_metainfo_verify') {
                    return {
                        token: 'tok-1',
                        project_version: '3.61.4',
                        binaries: [{ key: MAC_KEY, sha256: 'abc123', size: 7157239, platform: 'macos/arm64' }],
                    };
                }
                if (cmd === 'installer_download_start') {
                    // omtn emits progress while streaming; fire one tick so the
                    // bar/text assertions see the live element (finish() removes
                    // it once the save dialog flow completes).
                    const [, handler] = listeners.find(([name]) => name === 'installer-download-progress');
                    handler({ payload: { artifact_key: MAC_KEY, state: 'downloading', received: 715723, total: 7157239, speed_bps: 1048576, percent: 10 } });
                    captured.progress = document.querySelector('[data-download-progress]');
                    return 'dl-1';
                }
                if (cmd === 'installer_download_save') return '/Users/x/Downloads/' + MAC_KEY;
                throw new Error(`unexpected ${cmd}`);
            };
            const { app, listeners } = nativeShellApp({ invoke, toasts });
            const opened = [];
            window.__omtShellBridge = { validateExternalUrl, openExternalUrl: async (win, info, { url }) => opened.push(url) };

            await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
            document.querySelector('[data-version-downloads] a.download-modal-link').dispatchEvent(
                new window.MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await drain();
            await drain();

            // The page never supplies URLs or hashes: verify fetches the signed
            // metainfo natively (the official channel's catalog by default),
            // the artifact is named by key only, and save is reached only for
            // the verified download id.
            expect(calls[0][0]).toBe('installer_metainfo_verify');
            expect(calls[0][1].metainfoUrl)
                .toMatch(/^https:\/\/github\.com\/oh-my-term\/release-omtn\/releases\/latest\/download\/metainfo\.json\?nocache=\d+$/);
            expect(calls[1]).toEqual(['installer_download_start', { token: 'tok-1', artifactKey: MAC_KEY }]);
            expect(calls[2]).toEqual(['installer_download_save', { downloadId: 'dl-1' }]);
            expect(opened).toEqual([]);

            // Save success now surfaces the completion dialog (path + size +
            // verification statement), not just a toast.
            const dialog = document.querySelector('[data-download-complete]');
            expect(dialog).toBeTruthy();
            expect(dialog.textContent).toContain('download_complete_title');
            expect(dialog.textContent).toContain('download_complete_verified');
            expect(dialog.textContent).toContain(MAC_KEY);
            expect(dialog.textContent).toContain('download_complete_size');
            expect(dialog.textContent).toContain('/Users/x/Downloads/' + MAC_KEY);
            // This shell does not advertise installer_reveal — no file-manager
            // action is offered.
            expect(dialog.querySelector('[data-download-complete-reveal]')).toBeNull();
            dialog.querySelector('[data-download-complete-close]').click();
            expect(document.querySelector('[data-download-complete]')).toBeNull();

            // Progress events drive the in-card bar (received / total / speed).
            expect(captured.progress).toBeTruthy();
            // jsdom normalizes "10.0%" to "10%" — compare numerically.
            expect(parseFloat(captured.progress.querySelector('.download-modal-progress-fill').style.width)).toBe(10);
            expect(captured.progress.querySelector('.download-modal-progress-text').textContent)
                .toContain('download_progress_label');
        });

        it('falls back to the external browser when omtn lacks the pipeline', async () => {
            const toasts = [];
            const opened = [];
            const invoke = async (cmd) => {
                if (cmd === 'installer_metainfo_verify') {
                    throw new Error('Command installer_metainfo_verify not found');
                }
                return null;
            };
            const { app, listeners } = nativeShellApp({ invoke, toasts });
            window.__omtShellBridge = { validateExternalUrl, openExternalUrl: async (win, info, { url }) => opened.push(url) };

            await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
            document.querySelector('[data-version-downloads] a.download-modal-link').dispatchEvent(
                new window.MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await drain();
            await drain();

            expect(opened).toEqual(['https://example.test/omt/dist/' + MAC_KEY]);
            expect(listeners).toEqual([]);
        });

        it('routes feature-flagged omtn-android through the native pipeline into Downloads', async () => {
            const ANDROID_KEY = 'omtn-android-v3.61.4.apk';
            const toasts = [];
            const calls = [];
            const invoke = async (cmd, args = {}) => {
                calls.push([cmd, args]);
                if (cmd === 'installer_metainfo_verify') {
                    return {
                        token: 'tok-a',
                        project_version: '3.61.4',
                        binaries: [{ key: ANDROID_KEY, sha256: 'abc', size: 66_000_000, platform: 'android/arm64' }],
                    };
                }
                if (cmd === 'installer_download_start') return 'dl-a';
                // Android save has no dialog: it commits straight into the
                // system Downloads collection and returns the stored name.
                if (cmd === 'installer_download_save') return ANDROID_KEY;
                throw new Error(`unexpected ${cmd}`);
            };
            const { app } = nativeShellApp({
                invoke,
                toasts,
                shellInfo: {
                    contract_version: 5, platform: 'android', mobile_shell: true,
                    installer_apk: true, installer_channel: true,
                },
                cardPlatform: 'android',
                cardKey: ANDROID_KEY,
                cardTitleKey: 'download_platform_android',
            });
            const opened = [];
            window.__omtShellBridge = { validateExternalUrl, openExternalUrl: async (win, info, { url }) => opened.push(url) };

            await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
            document.querySelector('[data-version-downloads] a.download-modal-link').dispatchEvent(
                new window.MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await drain();
            await drain();

            expect(calls.map(([cmd]) => cmd)).toEqual([
                'installer_metainfo_verify', 'installer_download_start', 'installer_download_save',
            ]);
            expect(opened).toEqual([]);
            const dialog = document.querySelector('[data-download-complete]');
            expect(dialog).toBeTruthy();
            // installer_reveal is desktop-only: no file-manager action on android.
            expect(dialog.querySelector('[data-download-complete-reveal]')).toBeNull();
        });

        it('offers the file-manager handoff when the shell advertises installer_reveal', async () => {
            const toasts = [];
            const calls = [];
            const invoke = async (cmd, args = {}) => {
                calls.push([cmd, args]);
                if (cmd === 'installer_metainfo_verify') {
                    return {
                        token: 'tok-r',
                        project_version: '3.61.4',
                        binaries: [{ key: MAC_KEY, sha256: 'abc', size: 1000, platform: 'macos/arm64' }],
                    };
                }
                if (cmd === 'installer_download_start') return 'dl-r';
                if (cmd === 'installer_download_save') return '/Users/x/Downloads/' + MAC_KEY;
                if (cmd === 'installer_download_reveal') return '/Users/x/Downloads';
                throw new Error(`unexpected ${cmd}`);
            };
            const { app } = nativeShellApp({
                invoke,
                toasts,
                shellInfo: {
                    contract_version: 5, platform: 'macos', desktop_shell: true,
                    installer_channel: true, installer_reveal: true,
                },
            });

            await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
            document.querySelector('[data-version-downloads] a.download-modal-link').dispatchEvent(
                new window.MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await drain();
            await drain();

            const dialog = document.querySelector('[data-download-complete]');
            expect(dialog).toBeTruthy();
            expect(dialog.querySelector('[data-download-complete-reveal]')).toBeTruthy();
            dialog.querySelector('[data-download-complete-reveal]').click();
            await drain();
            expect(calls.some(([cmd]) => cmd === 'installer_download_reveal')).toBe(true);
            expect(document.querySelector('[data-download-complete]')).toBeNull();
        });

        it('hands android cards off to the browser when a pre-API-29 device cannot take the direct save', async () => {
            const ANDROID_KEY = 'omtn-android-v3.61.4.apk';
            const toasts = [];
            const invoke = async (cmd) => {
                if (cmd === 'installer_metainfo_verify') {
                    return {
                        token: 'tok-e',
                        project_version: '3.61.4',
                        binaries: [{ key: ANDROID_KEY, sha256: 'abc', size: 1000, platform: 'android/arm64' }],
                    };
                }
                if (cmd === 'installer_download_start') return 'dl-e';
                if (cmd === 'installer_download_save') {
                    throw new Error('Android 10+ required for the direct Downloads save');
                }
                throw new Error(`unexpected ${cmd}`);
            };
            const { app } = nativeShellApp({
                invoke,
                toasts,
                shellInfo: {
                    contract_version: 5, platform: 'android', mobile_shell: true,
                    installer_apk: true, installer_channel: true,
                },
                cardPlatform: 'android',
                cardKey: ANDROID_KEY,
                cardTitleKey: 'download_platform_android',
            });
            const opened = [];
            window.__omtShellBridge = { validateExternalUrl, openExternalUrl: async (win, info, { url }) => opened.push(url) };

            await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
            document.querySelector('[data-version-downloads] a.download-modal-link').dispatchEvent(
                new window.MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await drain();
            await drain();

            // The download itself verified fine; an old OS just cannot host the
            // file — the user is handed to the browser instead of a dead end.
            expect(opened).toEqual(['https://example.test/omt/dist/' + ANDROID_KEY]);
        });

    });
});

describe('Native installer download progress channel', () => {
    function makeApp(extraCtor = '') {
        return new Function(`return class App {
            constructor() {
                this._serverUrl = 'https://example.test/omt';
                this._deducedPrefix = () => '/omt';
                this.escHtml = (s) => String(s);
                this.escAttr = (s) => String(s);
                this.t = (k, vars) => k;
                this.tHtml = this.t;
                ${extraCtor}
            }
            ${downloadsSource}
        }`)();
    }

    beforeEach(() => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>', {
            url: 'https://example.test/omt/ui/terminal.deadbeef.html',
        });
        globalThis.window = dom.window;
        window.__omtShellBridge = { validateExternalUrl };
        globalThis.document = dom.window.document;
    });

    function stubNativeShell() {
        const startCalls = [];
        const channels = [];
        class FakeChannel {
            constructor() { this.onmessage = null; channels.push(this); }
        }
        window.__TAURI__ = { core: { Channel: FakeChannel } };
        window.__OMT_SHELL_INVOKE__ = async (cmd, args) => {
            if (cmd === 'installer_metainfo_verify') {
                return { token: 'tok-1', binaries: [{ key: 'omtn-desktop-windows-amd64-v9.9.9.zip' }] };
            }
            if (cmd === 'installer_download_start') {
                startCalls.push(args || {});
                return 'dl-1';
            }
            // Never resolves: the progress UI under test only exists
            // mid-download (a completed save tears the card back to idle).
            if (cmd === 'installer_download_save') return new Promise(() => {});
            throw new Error('unexpected command ' + cmd);
        };
        return { startCalls, channels };
    }

    async function clickDownload(app) {
        await app.openVersionModal();
            await new Promise((r) => setTimeout(r, 0));
            await new Promise((r) => setTimeout(r, 0));
        const link = document.querySelector('[data-version-downloads] a.download-modal-link');
        link.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 0));
        await new Promise((r) => setTimeout(r, 0));
    }

    it('passes a core Channel as onProgress and renders its payloads', async () => {
        const { startCalls, channels } = stubNativeShell();
        const App = makeApp(`
            this._shellMode = true;
            this._shellInfo = { contract_version: 1, platform: 'windows', desktop_shell: true, installer_channel: true };
            this._fetchDownloadCards = async () => [
                { platform: 'windows', titleKey: 'download_platform_windows', available: true, binaryKey: 'omtn-desktop-windows-amd64-v9.9.9.zip', version: '9.9.9', generatedAt: '', url: 'https://example.test/omt/dist/win.zip' },
            ];
        `);
        const app = new App();
        await clickDownload(app);

        expect(channels.length).toBe(1);
        expect(startCalls.length).toBe(1);
        expect(startCalls[0].onProgress).toBeInstanceOf(Object);
        expect(startCalls[0].onProgress).toBe(channels[0]);
        expect(startCalls[0].token).toBe('tok-1');

        channels[0].onmessage({
            artifact_key: 'omtn-desktop-windows-amd64-v9.9.9.zip',
            state: 'downloading', received: 50, total: 100, percent: 50, speed_bps: 1024,
        });
        const fill = document.querySelector('.download-modal-progress-fill');
        expect(fill.style.width).toBe('50%');
    });

    it('without the capability bit no Channel is created (legacy path, no send)', async () => {
        const { startCalls, channels } = stubNativeShell();
        const App = makeApp(`
            this._shellMode = true;
            this._shellInfo = { contract_version: 1, platform: 'windows', desktop_shell: true };
            this._fetchDownloadCards = async () => [
                { platform: 'windows', titleKey: 'download_platform_windows', available: true, binaryKey: 'omtn-desktop-windows-amd64-v9.9.9.zip', version: '9.9.9', generatedAt: '', url: 'https://example.test/omt/dist/win.zip' },
            ];
        `);
        const app = new App();
        await clickDownload(app);
        expect(channels.length).toBe(0);
        expect(startCalls.length).toBe(1);
        expect('onProgress' in startCalls[0]).toBe(false);
    });
});
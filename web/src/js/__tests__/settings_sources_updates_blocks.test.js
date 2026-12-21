// @vitest-environment jsdom
// gitea#27: the Sources & Updates page is organized as four independently
// titled blocks (omts connection / omtc update source / omta update source /
// omtn shell). These tests pin the structure at the source level (the
// extractMethod style from attach_refresh_replay_rebuild.test.js) plus the
// omtn block's bridge gating and the desktop/mobile variants.
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { readShellInfo, runOmtnStartupUpdateCheckPolicy } from '../shell_bridge.js';

const settingsSource = readSource('js/settings.js');

function extractMethod(src, name) {
    const match = new RegExp(`\\n\\s*${name}\\s*\\(`).exec(src);
    const start = match ? match.index : -1;
    if (start < 0) return null;
    const brace = src.indexOf('{', start);
    if (brace < 0) return null;
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

function makeDom(shellInfo = { mobile_shell: true, contract_version: 4 }) {
    document.body.innerHTML = '<div id="settingsContent"></div>';
    const app = new Function(`
        return new class {
            constructor() {
                this._isTauri = false;
                this._settingsActive = true;
                this._settingsTab = 'install';
                this._shellInfo = ${JSON.stringify(shellInfo)};
                this.escHtml = value => String(value).replace(/[&<>"]/g, character => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;',
                }[character]));
                this.escAttr = this.escHtml;
                this.t = key => key;
                this.tHtml = this.t;
            }
            ${settingsSource}
        };
    `)();
    app.showToast = vi.fn();
    return { app };
}

beforeEach(() => {
    localStorage.clear();
    delete window.__omtShellBridge;
});

describe('four-block structure (gitea#27, source level)', () => {
    it('renders the four blocks in order: omta, omtn, omtc, omts (2026-09-20 reorder)', () => {
        const body = extractMethod(settingsSource, '_renderInstallSettings');
        expect(body).toBeTruthy();
        const positions = [
            body.indexOf('_renderOmtaUpdatePanel()'),
            body.indexOf('_renderOmtnUpdatePanel()'),
            body.indexOf('_renderOmtcSourcePanel()'),
            body.indexOf('settings_sources_omts_title'),
        ];
        positions.forEach((pos) => expect(pos).toBeGreaterThanOrEqual(0));
        expect([...positions].sort((a, b) => a - b)).toEqual(positions);
    });

    it('the omts URL is always visible; the reconfigure entry is shell-only', () => {
        const body = extractMethod(settingsSource, '_renderInstallSettings');
        expect(body).toContain("const shellMode = !!this._hasTauriHost");
        // Sources rewrite: the URL box shows the effective omts base in
        // every form; only the change entry (reconfigure → shell confirm)
        // is gated to shell mode. The retired install-source editor is
        // gone entirely.
        expect(body).toContain('data-act="reconfigure-connection"');
        expect(body).not.toContain('settInstallSrc');
        expect(body).not.toContain('omt_install_source');
    });

    it('omtc block is a LOCAL declaration feeding the Add-Device command (never pushed)', () => {
        const panel = extractMethod(settingsSource, '_renderOmtcSourcePanel');
        expect(panel).toBeTruthy();
        // Read-only after the sources simplification: no inputs, no Save —
        // the declaration follows the mirror Apply, and no page-side probe
        // exists (the device verifies at install time; the browser fetch
        // was CSP-blocked anyway).
        expect(panel).toContain('settOmtcEffective');
        expect(panel).not.toContain('settOmtcSource');
        expect(panel).not.toContain('settOmtcPubkey');
        expect(panel).not.toContain('omtc-validate');
        expect(panel).not.toContain('data-act="omtc-save"');
        expect(panel).toContain('_officialFingerprintRowText');
        // The one-shot migrate command stays (single upgrade from a host —
        // cmd_upgrade treats it as a per-run override, NOT a persisted
        // channel switch, codex review round-1 #06).
        expect(panel).toContain('omtc upgrade --release-host ');
        expect(panel).not.toContain('omtc init --release-host');
    });

    it('omta startup auto-check default is opt-in (absent preference = unchecked)', () => {
        const body = extractMethod(settingsSource, '_applyOmtaUpdateConfig');
        expect(body).toContain("getItem('omt_omta_auto_check_enabled') === '1'");
        expect(body).not.toContain("!== '0'");
    });
});

describe('omtn block gating and variants (gitea#27)', () => {
    it('renders no omtn block without the omtn_update_check bit (browser, older shells)', () => {
        const { app } = makeDom();
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        expect(el.querySelector('#settOmtnStartupCheck')).toBeNull();
        expect(el.querySelector('[data-act="omtn-update-check"]')).toBeNull();
        expect(el.textContent).not.toContain('settings_sources_omtn_title');
    });

    it('desktop variant: toggle + check-now + status, following the shell-stored default (desktop default off)', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: false, desktop_shell: true, contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();
        expect(el.querySelector('#settOmtnStartupCheck')).toBeTruthy();
        expect(el.querySelector('[data-act="omtn-update-check"]')).toBeTruthy();
        expect(el.querySelector('#settOmtnStatus')).toBeTruthy();
        // Desktop default comes from the shell: off until the user opts in.
        expect(el.querySelector('#settOmtnStartupCheck').checked).toBe(false);
        expect(el.textContent).toContain('settings_omtn_desktop_hint');
        expect(el.textContent).not.toContain('settings_omtn_store_managed');
    });

    it('mobile variant (store build): store-managed note, no check-now button', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: true };
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: true, platform: 'android', contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();
        expect(el.querySelector('#settOmtnStartupCheck').checked).toBe(true);
        expect(el.querySelector('[data-act="omtn-update-check"]')).toBeNull();
        expect(el.querySelector('#settOmtnStatus')).toBeNull();
        expect(el.textContent).toContain('settings_omtn_store_managed');
        expect(el.textContent).toContain('settings_omtn_store_play');
        expect(el.textContent).not.toContain('settings_omtn_desktop_hint');
    });

    it('mobile variant (omtd sideload, installer_apk): download-page copy, never store copy', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: true, platform: 'android', installer_apk: true,
            contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();
        // The sideloaded APK is NOT store-managed — store copy would send the
        // user to Google Play for an app their device never installed from
        // there (review follow-up).
        expect(el.textContent).toContain('settings_omtn_sideload');
        expect(el.querySelector('[data-act="omtn-update-check"]')).not.toBeNull();
        expect(el.textContent).not.toContain('settings_omtn_store_managed');
        expect(el.textContent).not.toContain('settings_omtn_store_play');
        expect(el.querySelector('#settOmtnStartupCheck').checked).toBe(false);
    });

    it('flipping the toggle writes through to the shell immediately', async () => {
        const invoke = vi.fn(async (cmd, args) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            if (cmd === 'omtn_update_check_set') return { enabled: args.enabled };
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: false, desktop_shell: true, contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();
        const box = el.querySelector('#settOmtnStartupCheck');
        box.checked = true;
        box.dispatchEvent(new Event('change', { bubbles: true }));
        await Promise.resolve();
        await Promise.resolve();
        expect(invoke).toHaveBeenCalledWith('omtn_update_check_set', { enabled: true });
        expect(box.checked).toBe(true);
    });

    it('desktop check-now surfaces update_available with a download link and toasts', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            if (cmd === 'omtn_update_check_now') return {
                state: 'update_available',
                current_version: '3.86.33',
                latest_version: '3.87.0',
                download_url: 'https://github.com/oh-my-term/release-omtn/releases/latest',
            };
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: false, desktop_shell: true, contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await app._checkOmtnUpdate(el.querySelector('[data-act="omtn-update-check"]'));
        expect(el.querySelector('#settOmtnStatus').textContent)
            .toContain('settings_omtn_update_available');
        expect(el.querySelector('#settOmtnStatus a').textContent)
            .toContain('settings_omtn_download_page');
        expect(app.showToast).toHaveBeenCalled();
    });

    it('a failed settings read hides the toggle instead of showing a lying switch', async () => {
        const invoke = vi.fn(async () => {
            throw new Error('unknown command omtn_update_check_settings');
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: false, desktop_shell: true, contract_version: 4, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();
        expect(el.querySelector('#settOmtnStartupCheck')).toBeNull();
    });
});

describe('readShellInfo whitelist sync (gitea#27)', () => {
    it('exposes omtn_update_check as a strict boolean capability bit', () => {
        const read = (raw) => readShellInfo({ __OMT_SHELL__: raw });
        expect(read({ omtn_update_check: true }).omtn_update_check).toBe(true);
        expect(read({ omtn_update_check: 'yes' }).omtn_update_check).toBe(false);
        expect(read({}).omtn_update_check).toBe(false);
        expect(read({ omtn_store_update_check: true }).omtn_store_update_check).toBe(true);
        expect(read({ omtn_store_update_check: 'yes' }).omtn_store_update_check).toBe(false);
        expect(read({}).omtn_store_update_check).toBe(false);
        expect(readShellInfo(null)).toBeNull();
    });
});

describe('runOmtnStartupUpdateCheckPolicy (gitea#27)', () => {
    function makeWin(shell, storage, invoke) {
        return {
            __OMT_SHELL__: shell,
            __OMT_SHELL_INVOKE__: invoke,
            localStorage: { getItem: () => null },
            sessionStorage: {
                getItem: (key) => storage.get(`session:${key}`) || null,
                setItem: (key, value) => storage.set(`session:${key}`, value),
            },
        };
    }

    it('no-ops without the omtn_update_check capability bit', async () => {
        const invoke = vi.fn();
        const win = makeWin({ contract_version: 5, local_assets: true }, new Map(), invoke);
        expect(await runOmtnStartupUpdateCheckPolicy(win)).toBeNull();
        expect(invoke).not.toHaveBeenCalled();
    });

    it('runs one check per session when the shell-side flag is enabled', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: true };
            if (cmd === 'omtn_update_check_now') return { state: 'up_to_date', current_version: '3.86.33' };
            throw new Error('unexpected command ' + cmd);
        });
        const storage = new Map();
        const win = makeWin({ contract_version: 5, desktop_shell: true, omtn_update_check: true }, storage, invoke);
        expect(await runOmtnStartupUpdateCheckPolicy(win))
            .toEqual({ state: 'up_to_date', current_version: '3.86.33' });
        expect(await runOmtnStartupUpdateCheckPolicy(win)).toBeNull();
        // First run: settings read + check. Second run: the session marker
        // short-circuits before any invoke.
        expect(invoke).toHaveBeenCalledTimes(2);
    });

    it('returns null when the shell flag is disabled (desktop default off)', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            throw new Error('unexpected command ' + cmd);
        });
        const win = makeWin({ contract_version: 5, desktop_shell: true, omtn_update_check: true }, new Map(), invoke);
        expect(await runOmtnStartupUpdateCheckPolicy(win)).toBeNull();
        expect(invoke).toHaveBeenCalledTimes(1);
    });

    it('mobile shells never reach the invoke: no settings read, no rejected check', async () => {
        // Mobile registers only the settings pair — there is deliberately no
        // omtn_update_check_now there. The desktop_shell gate must short-
        // circuit BEFORE any invoke instead of burning a settings read plus a
        // guaranteed rejection on every cold start (review follow-up).
        const invoke = vi.fn();
        const storage = new Map();
        const win = makeWin({ contract_version: 5, mobile_shell: true, omtn_update_check: true }, storage, invoke);
        expect(await runOmtnStartupUpdateCheckPolicy(win)).toBeNull();
        expect(invoke).not.toHaveBeenCalled();
        expect(storage.get('session:omt_omtn_startup_check_ran')).toBeUndefined();
    });
});

// codex review round-3 fixes: capability gating, in-flight probe races,
// empty-field semantics, first-render availability, post-save refresh.
describe('sources rewrite round-3 fixes', () => {
    const OTA_SHELL = { mobile_shell: false, desktop_shell: true, local_assets: true, contract_version: 6 };

    function renderOmta(shellInfo) {
        const invoke = vi.fn();
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom(shellInfo);
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        return { app, el, invoke };
    }

    it('no channel inputs at all: the blocks are read-only, the probe lives in the mirror Apply', () => {
        // Sources simplification (2026-09-26): the omta/omtn/omtc blocks have
        // no URL/pin inputs and no Save buttons — the channel follows the
        // mirror panel's Apply, which probes first. Only the mirror block
        // configures anything.
        for (const shell of [{ ...OTA_SHELL, contract_version: 5 }, OTA_SHELL]) {
            const { el } = renderOmta(shell);
            expect(el.querySelector('#settOmtaManifest')).toBeNull();
            expect(el.querySelector('#settOmtaPubkey')).toBeNull();
            expect(el.querySelector('#settOmtaAllowHttp')).toBeNull();
            expect(el.querySelector('[data-act="omta-update-save"]')).toBeNull();
            expect(el.querySelector('[data-act="omta-validate"]')).toBeNull();
            // the effective-channel display replaces the inputs
            expect(el.querySelector('#settOmtaEffective')).toBeTruthy();
        }
    });

    it('a NEW desktop shell shows the omtn effective line on the FIRST render (round-3 #4)', async () => {
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') {
                return {
                    enabled: false,
                    catalog_url: 'https://github.com/oh-my-term/release-omtn/releases/latest/download/metainfo.json',
                    catalog_url_configured: false,
                    pubkey_configured: false,
                };
            }
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke };
        const { app } = makeDom({
            mobile_shell: false, desktop_shell: true, contract_version: 6, omtn_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        // Before the settings payload returns, the section already exists.
        expect(el.querySelector('#settOmtnEffective')).toBeTruthy();
        await Promise.resolve();
        await Promise.resolve();
        // …and a configurable-channel shell keeps it (only the loader's
        // removal branch may take it away, for pre-rewrite shells).
        expect(el.querySelector('#settOmtnEffective').textContent)
            .toContain('release-omtn');
    });

    it('a mirror apply refreshes the omtc block and migrate command in place (round-3 #5)', () => {
        const { app, el } = renderOmta(OTA_SHELL);
        const cmd = el.querySelector('#settOmtcMigrateCmd');
        expect(cmd.textContent).toContain('github.com/oh-my-term/release-omtc');
        const mirror = { omtc: 'https://mirror.example.com/omtd' };
        app._refreshOmtcDerivedUi(mirror);
        expect(cmd.textContent).toContain('omtc upgrade --release-host https://mirror.example.com/omtd');
        expect(cmd.textContent).not.toContain('release-omtc');
        expect(el.querySelector('#settOmtcEffective').textContent).toBe('https://mirror.example.com/omtd');
    });
});

describe('store-managed omtn update checks in Sources & Updates', () => {
    it('renders check-now for Mac App Store builds without startup toggle and links to App Store', async () => {
        const openExternalUrl = vi.fn(async () => {});
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_store_update_check') {
                return {
                    state: 'update_available',
                    store: 'app_store',
                    current_version: '5.8.0',
                    latest_version: '5.9.0',
                    store_url: 'https://apps.apple.com/app/id6812598428',
                };
            }
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke, openExternalUrl };
        const { app } = makeDom({
            mobile_shell: false,
            desktop_shell: true,
            platform: 'macos',
            omtn_version: '5.8.0',
            contract_version: 6,
            app_store_managed: true,
            omtn_update_check: false,
            omtn_store_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);

        expect(el.querySelector('#settOmtnStartupCheck')).toBeNull();
        expect(el.querySelector('#settOmtnEffective')).toBeNull();
        expect(el.textContent).toContain('settings_omtn_store_managed');
        expect(el.textContent).toContain('settings_omtn_store_mac');
        const btn = el.querySelector('[data-act="omtn-update-check"]');
        expect(btn).toBeTruthy();

        await app._checkOmtnUpdate(btn);
        expect(invoke).toHaveBeenCalledWith('omtn_store_update_check');
        const link = el.querySelector('#settOmtnStatus a');
        expect(link).toBeTruthy();
        expect(link.textContent).toBe('settings_omtn_open_app_store');
        link.click();
        expect(openExternalUrl).toHaveBeenCalledWith(
            window,
            app._shellInfo,
            { url: 'https://apps.apple.com/app/id6812598428' },
        );
    });

    it('renders check-now for Google Play builds with omtn_store_update_check and links to Play Store', async () => {
        const openExternalUrl = vi.fn(async () => {});
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'omtn_update_check_settings') return { enabled: false };
            if (cmd === 'omtn_store_update_check') {
                return {
                    state: 'update_available',
                    store: 'google_play',
                    current_version: '5.8.0',
                    latest_version: '5.9.0',
                    store_url: 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile',
                };
            }
            throw new Error('unexpected command ' + cmd);
        });
        window.__omtShellBridge = { invokeCommand: () => invoke, openExternalUrl };
        const { app } = makeDom({
            mobile_shell: true,
            platform: 'android',
            omtn_version: '5.8.0',
            contract_version: 6,
            omtn_update_check: true,
            omtn_store_update_check: true,
        });
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        await Promise.resolve();
        await Promise.resolve();

        const btn = el.querySelector('[data-act="omtn-update-check"]');
        expect(btn).toBeTruthy();
        await app._checkOmtnUpdate(btn);
        const link = el.querySelector('#settOmtnStatus a');
        expect(link).toBeTruthy();
        expect(link.textContent).toBe('settings_omtn_open_play_store');
        link.click();
        expect(openExternalUrl).toHaveBeenCalledWith(
            window,
            app._shellInfo,
            { url: 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile' },
        );
    });
});

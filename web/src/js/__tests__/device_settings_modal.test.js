// Device settings modal: desktop section sidebar + mobile top-dropdown in
// one popup, with the P2P force-off switch as the first section. The switch
// writes device_ui.p2pOff through the shared accessors and reconciles live
// sessions immediately.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const devicesSrc = readSource('js/devices.js');
const downloadsSrc = readSource('js/downloads.js');
const termSrc = readSource('js/terminal.js');
// #3 P2 覆盖分区用真实策略模块（构造方式对齐 proxy_policy.test.js：
// 真源 + mock invoke + 预置 localStorage）。
const proxyPolicySrc = readSource('js/proxy_policy.js');

function method(src, signature) {
    const start = src.indexOf(signature);
    expect(start, signature).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(start, i + 1);
    }
    throw new Error('method not closed: ' + signature);
}

function loadApp() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.allDevices = [];
                this.sessions = [];
                this._p2p = null;
                this._prefSyncTimers = {};
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            tHtml(key) { return key; }
            api = vi.fn(async () => ({ ok: true }));
            showMessage = vi.fn(async () => {});
            _emitCdpEvent = vi.fn();
            hideContextMenu = () => {};
            _renderTerminalColorEditor = vi.fn(body => { body.textContent = 'Color editor'; });
            ${method(termSrc, 'getP2pDisabledDevices() {')}
            ${method(termSrc, 'setP2pDeviceDisabled(deviceId, off) {')}
            _applyP2pPrefChange() {}
            ${method(downloadsSrc, '_compareVersions(a, b) {')}
            _syncUserPref(key, value) { this._syncedPrefs = this._syncedPrefs || {}; this._syncedPrefs[key] = value; }
            showConfirm = vi.fn(async () => true);
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function('vi', harnessSrc)(vi);
}

const device = (id, extra = {}) => ({
    id,
    name: id,
    status: 'active',
    connected: false,
    // 3.50.0 introduced file_paste_dir (the drop dir the paste bridge
    // uploads into): the default device must be paste-capable.
    client_version: '3.52.0',
    client_os: 'linux',
    registered_ip: '10.0.0.1',
    created_at: '2026-09-01T00:00:00Z',
    last_seen_at: '2026-09-08T00:00:00Z',
    ...extra,
});

let dom;
let app;

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="deviceList"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    window.localStorage.clear();
    app = loadApp();
});

afterEach(() => {
    delete window.__omt_cdp;
});

function openModal(id) {
    app.allDevices = [device(id)];
    app.showDeviceSettingsModal(id);
    return document.querySelector('[data-device-settings-modal]');
}

describe('device settings modal', () => {
    it('renders the desktop section sidebar and the mobile dropdown shell', () => {
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="p2p"]')).toBeTruthy();
        expect(overlay.querySelector('.device-settings-mobile-trigger')).toBeTruthy();
        expect(overlay.querySelector('.ds-section[data-ds-section="p2p"]')).toBeTruthy();
        expect(overlay.getAttribute('role') === null).toBe(true);
        expect(overlay.querySelector('.modal-content').getAttribute('aria-modal')).toBe('true');
        expect(overlay.querySelectorAll('.device-settings-nav-btn')).toHaveLength(5);
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="agent"]')).toBeTruthy();
        expect(overlay.querySelector('.ds-section[data-ds-section="agent"]')).toBeTruthy();
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="paste"]')).toBeTruthy();
        expect(overlay.querySelector('.ds-section[data-ds-section="paste"]')).toBeTruthy();
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="session"]')).toBeTruthy();
        expect(overlay.querySelector('.ds-section[data-ds-section="session"]')).toBeTruthy();
    });

    it('opens the per-device color editor from the mobile and desktop tabs', () => {
        const overlay = openModal('dev-1');
        const body = overlay.querySelector('[data-device-color-editor]');
        overlay.querySelector('.device-settings-mobile-menu [data-ds-tab="colors"]').click();
        expect(body.style.display).toBe('');
        expect(app._renderTerminalColorEditor).toHaveBeenCalledWith(body, 'device', 'dev-1');
        overlay.querySelector('.device-settings-nav-btn[data-ds-tab="p2p"]').click();
        overlay.querySelector('.device-settings-nav-btn[data-ds-tab="colors"]').click();
        expect(app._renderTerminalColorEditor).toHaveBeenCalledOnce();
    });

    it('switch state mirrors the local p2p-off set; toggling writes it and reconciles', () => {
        app.setP2pDeviceDisabled('dev-1', true);
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('#deviceSettingsP2pOff').checked).toBe(true);

        const reconcile = vi.spyOn(app, '_applyP2pPrefChange').mockImplementation(() => {});
        const sw = overlay.querySelector('#deviceSettingsP2pOff');
        sw.checked = false;
        sw.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(reconcile).toHaveBeenCalled();
        expect(app.getP2pDisabledDevices().has('dev-1')).toBe(false);

        // LOCAL-ONLY (security pin): the off-set lives in its own localStorage
        // key — never in the synced device_ui document, never via _syncUserPref.
        sw.checked = true;
        sw.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(JSON.parse(localStorage.getItem('omt_p2p_off_devices'))).toEqual(['dev-1']);
        expect(localStorage.getItem('terminalDeviceUi')).toBeNull();
        expect(app._syncedPrefs && app._syncedPrefs.device_ui).toBeUndefined();
    });

    it('section switching syncs the mobile dropdown label and panel visibility', () => {
        const overlay = openModal('dev-1');
        // Single section today, but the activation path must already keep
        // nav/dropdown/sections in sync for future sections.
        const navBtn = overlay.querySelector('.device-settings-nav-btn[data-ds-tab="p2p"]');
        navBtn.dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(navBtn.classList.contains('active')).toBe(true);
        expect(overlay.querySelector('.dsmb-current').textContent).toContain('P2P');
        expect(overlay.querySelector('.device-settings-mobile-menu').hasAttribute('hidden')).toBe(true);

        // Mobile menu opens through the data-act dispatch.
        const handler = app._dataActDevices().click['device-settings-mobile-menu'];
        handler(overlay.querySelector('.device-settings-mobile-trigger'));
        expect(overlay.querySelector('.device-settings-mobile-menu').hasAttribute('hidden')).toBe(false);

        // Exactly ONE binding path (the delegate): a second direct click
        // listener used to double-toggle one tap — open, instantly re-close.
        expect(devicesSrc).not.toContain("trigger.addEventListener");
    });

    it('Escape, backdrop and the close button all dismiss the modal', () => {
        const overlay = openModal('dev-1');
        const content = overlay.querySelector('.modal-content');

        content.dispatchEvent(new dom.window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();

        const second = openModal('dev-1');
        second.querySelector('[data-ds-close]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();

        openModal('dev-1');
        document.querySelector('.modal-overlay').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();
    });

    it('a second open replaces the first modal instead of stacking', () => {
        openModal('dev-1');
        openModal('dev-1');
        expect(document.querySelectorAll('[data-device-settings-modal]')).toHaveLength(1);
    });
});

describe('per-device file-paste section', () => {
    it('renders the switch for a paste-capable device, ON by default', () => {
        const overlay = openModal('dev-1');
        const sw = overlay.querySelector('#deviceSettingsPasteOn');
        expect(sw).toBeTruthy();
        expect(sw.checked).toBe(true);
    });

    it('shows an unsupported note instead of the switch for an old device', () => {
        app.allDevices = [device('dev-old', { client_version: '3.49.9' })];
        app.showDeviceSettingsModal('dev-old');
        const overlay = document.querySelector('[data-device-settings-modal]');
        expect(overlay.querySelector('#deviceSettingsPasteOn')).toBeNull();
        expect(overlay.querySelector('[data-ds-section="paste"]').textContent).toContain('3.50.0');
    });

    it('shows the version as unknown when the device reports none', () => {
        app.allDevices = [device('dev-unknown', { client_version: '' })];
        app.showDeviceSettingsModal('dev-unknown');
        const overlay = document.querySelector('[data-device-settings-modal]');
        expect(overlay.querySelector('#deviceSettingsPasteOn')).toBeNull();
        expect(overlay.querySelector('[data-ds-section="paste"]').textContent).toContain('unknown');
    });

    it('toggling off adds the device to the synced off-list without a confirm', () => {
        const overlay = openModal('dev-1');
        const sw = overlay.querySelector('#deviceSettingsPasteOn');
        sw.checked = false;
        sw.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(app._pasteFileEnabledForDevice('dev-1')).toBe(false);
        expect(JSON.parse(localStorage.getItem('terminalDevicePasteFileOff'))).toEqual(['dev-1']);
        expect(app._syncedPrefs.device_paste_file_off).toEqual(['dev-1']);
    });

    it('toggling back on removes the device from the off-list', () => {
        app._updatePasteFileOffDevices(['dev-1']);
        const overlay = openModal('dev-1');
        const sw = overlay.querySelector('#deviceSettingsPasteOn');
        expect(sw.checked).toBe(false);
        sw.checked = true;
        sw.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(app._pasteFileEnabledForDevice('dev-1')).toBe(true);
        expect(localStorage.getItem('terminalDevicePasteFileOff')).toBe('[]');
    });

    it('an unknown device stays off even though the off-list is empty', () => {
        // Default-on must never inject for a device whose omtc capability
        // cannot be verified.
        app.allDevices = [];
        expect(app._pasteFileEnabledForDevice('dev-ghost')).toBe(false);
    });
});

describe('per-device session section (local-only new-session defaults)', () => {
    it('prefills from the stored override and saves strictly locally', () => {
        app._updateDeviceSessionOverride('dev-1', { cmd: 'zsh', args: '-l', cwd: '/srv/app' });
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('#deviceSettingsSessionCmd').value).toBe('zsh');
        expect(overlay.querySelector('#deviceSettingsSessionArgs').value).toBe('-l');
        expect(overlay.querySelector('#deviceSettingsSessionCwd').value).toBe('/srv/app');

        // The harness stubs _syncUserPref as a recorder, so spying on it (not
        // just on api) is what actually pins the LOCAL-ONLY contract: a future
        // sync-channel call would land here.
        const syncSpy = vi.spyOn(app, '_syncUserPref');
        overlay.querySelector('#deviceSettingsSessionCmd').value = 'fish';
        overlay.querySelector('[data-ds-session-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(app._deviceSessionOverride('dev-1')).toEqual({ cmd: 'fish', args: '-l', cwd: '/srv/app' });
        // LOCAL-ONLY: nothing may go through the synced user_prefs path.
        expect(syncSpy).not.toHaveBeenCalled();
        expect(app.api).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_pref_sync_pending_session_defaults')).toBeNull();
    });

    it('clearing every field removes the override entirely (full inherit)', () => {
        app._updateDeviceSessionOverride('dev-1', { cmd: 'zsh', args: '', cwd: '' });
        const overlay = openModal('dev-1');
        overlay.querySelector('#deviceSettingsSessionCmd').value = '  ';
        overlay.querySelector('[data-ds-session-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(app._deviceSessionOverride('dev-1')).toBeNull();
        expect(JSON.parse(localStorage.getItem('terminalDeviceSessionDefaults'))).toEqual({});
    });

    it('a fresh device starts with empty fields (inherit) and its own key', () => {
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('#deviceSettingsSessionCmd').value).toBe('');
        app._updateDeviceSessionOverride('dev-1', { cmd: 'zsh', args: '', cwd: '' });
        app._updateDeviceSessionOverride('dev-2', { cmd: 'fish', args: '', cwd: '' });
        expect(app._deviceSessionOverride('dev-1').cmd).toBe('zsh');
        expect(app._deviceSessionOverride('dev-2').cmd).toBe('fish');
    });
});

// --- per-device connection proxy (#3 三档 P2) -----------------------------
// The override section rides the REAL proxy_policy module on the harness
// window (mock invoke + 预置 localStorage，对齐 proxy_policy.test.js): the
// modal only paints and writes through setDeviceProxyOverride — follow
// deletes the entry, invalid URLs never reach storage.
function mountProxyPolicy({ contractVersion = 7, egressActive = false } = {}) {
    new Function('window', 'localStorage', proxyPolicySrc)(window, localStorage);
    window.__omtShellBridge = {
        readShellInfo: () => ({ contract_version: contractVersion }),
        invokeCommand: () => async (cmd) => {
            if (cmd === 'proxy_config_get') return { mode: 'system', url: '', egress_active: egressActive };
            throw new Error('unexpected command: ' + cmd);
        },
    };
}

function pickProxyMode(overlay, value) {
    const r = overlay.querySelector(`input[name="deviceProxyMode"][value="${value}"]`);
    r.checked = true;
    r.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
    return r;
}

describe('per-device connection proxy section (#3 P2)', () => {
    it('hides the proxy section before contract 7 and without the policy module', () => {
        mountProxyPolicy({ contractVersion: 6 });
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('.ds-section[data-ds-section="proxy"]')).toBeNull();
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="proxy"]')).toBeNull();

        const fresh = new JSDOM('<!doctype html><html><body></body></html>', { url: 'https://example.test/' });
        // no policy mounted at all (old web assets on a new shell shape)
        const saved = globalThis.window;
        globalThis.window = fresh.window;
        globalThis.document = fresh.window.document;
        globalThis.localStorage = fresh.window.localStorage;
        app.allDevices = [device('dev-1')];
        app.showDeviceSettingsModal('dev-1');
        expect(document.querySelector('.ds-section[data-ds-section="proxy"]')).toBeNull();
        globalThis.window = saved;
    });

    it('默认 follow：四档 radio、URL 行隐藏、解析行显示跟随全局、无中继提示', () => {
        mountProxyPolicy();
        const overlay = openModal('dev-1');
        const section = overlay.querySelector('.ds-section[data-ds-section="proxy"]');
        expect(section).toBeTruthy();
        expect(overlay.querySelector('.device-settings-nav-btn[data-ds-tab="proxy"]')).toBeTruthy();
    expect(overlay.querySelectorAll('.ds-section[data-ds-section="proxy"] input[name="deviceProxyMode"]')).toHaveLength(4);
        expect(overlay.querySelector('input[name="deviceProxyMode"][value="follow"]').checked).toBe(true);
        expect(overlay.querySelector('[data-device-proxy-url-row]').style.display).toBe('none');
        expect(overlay.querySelector('[data-device-proxy-resolved]').textContent)
            .toContain('following the app-wide setting');
        expect(overlay.querySelector('[data-device-proxy-relay]').style.display).toBe('none');
    });

    it('custom + URL 保存：写入 omt_device_proxy_v1、原地重绘解析行与中继提示', () => {
        mountProxyPolicy();
        const overlay = openModal('dev-1');
        pickProxyMode(overlay, 'custom');
        const row = overlay.querySelector('[data-device-proxy-url-row]');
        expect(row.style.display).toBe('');
        overlay.querySelector('#deviceProxyUrl').value = 'socks5://h:1080';
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(JSON.parse(localStorage.getItem('omt_device_proxy_v1')))
            .toEqual({ 'dev-1': { mode: 'custom', url: 'socks5://h:1080' } });
        // repaint: custom 保持选中、URL 回填、解析行带 URL、custom 生效 → 中继提示
        expect(overlay.querySelector('input[name="deviceProxyMode"][value="custom"]').checked).toBe(true);
        expect(overlay.querySelector('#deviceProxyUrl').value).toBe('socks5://h:1080');
        expect(overlay.querySelector('[data-device-proxy-resolved]').textContent).toContain('socks5://h:1080');
        expect(overlay.querySelector('[data-device-proxy-relay]').style.display).toBe('block');
    });

    it('坏前缀 URL 不落库（https 代理 P1 拒收），状态行报无效', () => {
        mountProxyPolicy();
        const overlay = openModal('dev-1');
        pickProxyMode(overlay, 'custom');
        overlay.querySelector('#deviceProxyUrl').value = 'https://proxy:443';
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(localStorage.getItem('omt_device_proxy_v1')).toBeNull();
        const statusEl = overlay.querySelector('.ds-section[data-ds-section="proxy"] .device-settings-status');
        expect(statusEl.textContent).toContain('must start with');
    });

    it('空 authority 的前缀（http://）不落库——omtn 完整解析会拒，预检先拦（P2 评审 P2-1）', () => {
        mountProxyPolicy();
        const overlay = openModal('dev-1');
        pickProxyMode(overlay, 'custom');
        overlay.querySelector('#deviceProxyUrl').value = 'http://';
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(localStorage.getItem('omt_device_proxy_v1')).toBeNull();
    });

    it('保存触发 P2P reconcile：切档可能翻转 relay-only gate（P2 评审 P1-1）', () => {
        mountProxyPolicy();
        app._applyP2pPrefChange = vi.fn();
        const overlay = openModal('dev-1');
        pickProxyMode(overlay, 'none');
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(JSON.parse(localStorage.getItem('omt_device_proxy_v1'))).toEqual({ 'dev-1': { mode: 'none', url: '' } });
        expect(app._applyP2pPrefChange).toHaveBeenCalledTimes(1);
    });

    it('follow 保存 = 删除条目（回退壳全局）', () => {
        mountProxyPolicy();
        window.__omtProxyPolicy.setDeviceProxyOverride('dev-1', 'custom', 'http://p:1');
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('input[name="deviceProxyMode"][value="custom"]').checked).toBe(true);
        pickProxyMode(overlay, 'follow');
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(JSON.parse(localStorage.getItem('omt_device_proxy_v1'))).toEqual({});
        expect(overlay.querySelector('[data-device-proxy-resolved]').textContent)
            .toContain('following the app-wide setting');
    });

    it('中继提示跟「生效档位」：follow+全局代理生效 → 显示；none 覆盖 → 不显示（§0a-4）', async () => {
        mountProxyPolicy({ egressActive: true });
        await window.__omtProxyPolicy.refreshGlobalProxy();
        const overlay = openModal('dev-1');
        expect(overlay.querySelector('[data-device-proxy-relay]').style.display).toBe('block');
        // none 覆盖是显式直连，不被全局档拖下水
        pickProxyMode(overlay, 'none');
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(overlay.querySelector('[data-device-proxy-relay]').style.display).toBe('none');
    });

    it('LOCAL-ONLY：保存只写本机 localStorage，不走 user_prefs/api 通道', () => {
        mountProxyPolicy();
        const syncSpy = vi.spyOn(app, '_syncUserPref');
        const overlay = openModal('dev-1');
        pickProxyMode(overlay, 'system');
        overlay.querySelector('[data-ds-proxy-save]').dispatchEvent(new dom.window.Event('click', { bubbles: true }));
        expect(syncSpy).not.toHaveBeenCalled();
        expect(app.api).not.toHaveBeenCalled();
        expect(JSON.parse(localStorage.getItem('omt_device_proxy_v1')))
            .toEqual({ 'dev-1': { mode: 'system', url: '' } });
    });
});

describe('showDeviceSettingsModal openAddProvider jump regression', () => {
    it('opens agent/providers sub-tab without TDZ crash and keeps Close button functional', async () => {
        app.allDevices = [device('dev-provider', { client_version: '5.13.2', connected: true })];
        app._deviceViewerTarget = () => ({ deviceId: 'dev-provider', profileId: 'p1', wireDeviceId: 'dev-provider' });
        app.listDeviceLlmProvidersDetail = vi.fn().mockResolvedValue([]);
        expect(() => app.showDeviceSettingsModal('dev-provider', {
            initialTab: 'agent',
            agentSubTab: 'providers',
            openAddProvider: true,
            agentId: 'claude',
        })).not.toThrow();

        const overlay = document.querySelector('[data-device-settings-modal]');
        expect(overlay).toBeTruthy();
        const providersBtn = overlay.querySelector('[data-agent-page="providers"]');
        const providersPane = overlay.querySelector('[data-agent-pane="providers"]');
        const agentsPane = overlay.querySelector('[data-agent-pane="agents"]');
        expect(providersBtn?.getAttribute('aria-pressed')).toBe('true');
        expect(providersPane?.hidden).toBe(false);
        expect(agentsPane?.hidden).toBe(true);

        // Wait for async provider list load -> Add form opens automatically
        await new Promise((r) => setTimeout(r, 10));
        expect(overlay.querySelector('[data-ds-llm-form-save="1"]')).toBeTruthy();
        expect(overlay.querySelector('.ds-llm-form-grid')).toBeTruthy();

        // Close button MUST respond and remove the modal overlay
        overlay.querySelector('[data-ds-close]').click();
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();
    });

    it('opens edit form directly for editProviderId and uses descriptive placeholder for Agent context limit', async () => {
        app.allDevices = [device('dev-provider-edit', { client_version: '5.14.0', connected: true })];
        app._deviceViewerTarget = () => ({ deviceId: 'dev-provider-edit', profileId: 'p1', wireDeviceId: 'dev-provider-edit' });
        app.listDeviceLlmProvidersDetail = vi.fn().mockResolvedValue([
            {
                id: 'opencode',
                name: 'opencode',
                protocol: 'anthropic',
                base_url: 'https://opencode.ai/inference/go/anthropic',
                has_api_key: true,
                api_key_masked: 'sk-...1234',
                models: [
                    {
                        id: 'deepseek-v4.1-flash',
                        display_name: 'deepseek-v4.1-flash',
                        context_window: 1048576,
                        effective_context_window: null,
                        max_output_tokens: 131072,
                        thinking_levels: ['high'],
                        default_thinking_level: 'high',
                        supports_vision: true,
                    },
                ],
            },
        ]);

        app.showDeviceSettingsModal('dev-provider-edit', {
            initialTab: 'agent',
            agentSubTab: 'providers',
            editProviderId: 'opencode',
            agentId: 'codex',
        });

        const overlay = document.querySelector('[data-device-settings-modal]');
        expect(overlay).toBeTruthy();
        await new Promise((r) => setTimeout(r, 10));

        expect(overlay.querySelector('[data-ds-llm-form-save="1"]')).toBeTruthy();
        const inputs = [...overlay.querySelectorAll('.ds-llm-tok-wrap input')];
        expect(inputs.length).toBeGreaterThanOrEqual(2);
        // Second token input is Agent context limit — should NOT show misleading numeric "200"
        expect(inputs[1].placeholder).not.toBe('200');
        expect(inputs[1].placeholder).toMatch(/Same as model|默认同标称/);

        overlay.querySelector('[data-ds-close]').click();
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();
    });
});

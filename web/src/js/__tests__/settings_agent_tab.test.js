import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import * as storeMod from '../agent/store.js';
import * as providerMod from '../agent/provider.js';

const settingsSource = readSource('js/settings.js');
const panelSource = readSource('js/agent_panel.js');
const bodyHtml = readSource('body.html');

function makeApp() {
    const dom = new JSDOM(
        '<!doctype html>'
        + '<div id="terminalView" style="display:block"></div>'
        + '<div id="mainArea" style="display:flex"></div>'
        + '<div id="terminal" style="display:block"></div>'
        + '<div id="terminalPlaceholder" style="display:none"></div>'
        + '<div id="filesView" style="display:none"></div>'
        + '<div id="loginView" style="display:none"></div>'
        + '<div id="loadingView" style="display:none"></div>'
        + '<div id="helpView" style="display:none"></div>'
        + '<div id="softKeyboard" style="display:none"></div>'
        + '<button id="viewTabTerminal"></button><button id="viewTabFiles"></button>'
        + '<button id="viewTabAgent"></button>'
        + '<div id="settingsView" style="display:none"></div>'
        + '<div id="settingsNav"></div><div id="settingsMobileMenu"></div>'
        + '<span id="settingsMobileCurrent"></span><div id="settingsContent"></div>'
        + '<div id="agentView" style="display:none"></div>',
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    // agent_panel's _agentT: resolve through the instance's t() so tests
    // control the copy without the assembled i18n module.
    globalThis.__omtI18n = {
        omtModuleT: (inst, key, vars) => inst.t(key, vars),
    };
    // The panel fragment reads the agent modules off `window` (the JSDOM
    // window object, NOT the node globalThis).
    dom.window.__omtAgentStore = storeMod;
    dom.window.__omtAgentProvider = providerMod;
    dom.window.__omtAgentPerm = {
        loadYolo: (storage) => storage.getItem('omt_agent_yolo') === '1',
        saveYolo: (storage, on) => storage.setItem('omt_agent_yolo', on ? '1' : '0'),
    };
    const src = `
      class AgentSettingsApp {
        constructor() {
          this._isTauri = false;
          this._settingsTab = 'agent';
          this._settingsActive = false;
          this._shellInfo = {};
          this._agentState = { activeProfileId: null };
          this.t = (key) => ({ settings_agent_tab: 'Agent' }[key] || key);
          this.tHtml = this.t;
          this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
          this.escAttr = this.escHtml;
          this._emitCdpEvent = () => {};
          this._updateSoftKeyboardVisibility = () => {};
          this.closeMenu = () => {};
        }
        ${settingsSource}
        ${panelSource}
      }
      return new AgentSettingsApp();
    `;
    const app = new Function('vi', src)(vi);
    // The panel fragment expects a few instance helpers that live in other
    // fragments; the settings render path only needs these stubs.
    app.showMessageGuard = vi.fn();
    app._agentCaps = () => ({ secrets: false, http: false, fs: false, mcp: false });
    return app;
}

// Each test builds a fresh JSDOM via makeApp(), so no shared localStorage
// needs clearing between tests.

describe('settings agent tab registration', () => {
    it('registers the agent tab button in both nav and mobile menu', () => {
        expect(bodyHtml).toContain('data-tab="agent" data-i18n="settings_agent_tab"');
        // Both the desktop sidebar and the mobile dropdown must expose it.
        const navBtns = bodyHtml.match(/settings-nav-btn"[^>]*data-tab="agent"/g) || [];
        const mobileBtns = bodyHtml.match(/role="menuitem" data-tab="agent"/g) || [];
        expect(navBtns.length).toBe(1);
        expect(mobileBtns.length).toBe(1);
    });

    it("settingsTab('agent') routes to the agent settings renderer", () => {
        const app = makeApp();
        const spy = vi.fn();
        app._agentRenderAgentSettingsInto = spy;
        app.settingsTab('agent');
        expect(spy).toHaveBeenCalledTimes(1);
        expect(spy.mock.calls[0][0]).toBe(document.getElementById('settingsContent'));
    });

    it('openSettingsTab opens the view and positions the agent tab', () => {
        const app = makeApp();
        const spy = vi.fn();
        app._agentRenderAgentSettingsInto = spy;
        app.openSettingsTab('agent');
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.getElementById('mainArea').style.display).toBe('none');
        expect(spy).toHaveBeenCalledTimes(1);
        app.toggleSettings();
        expect(document.getElementById('settingsView').style.display).toBe('none');
        expect(document.getElementById('mainArea').style.display).toBe('flex');
        expect(document.body.classList.contains('agent-mode')).toBe(false);

        // The ordinary terminal entry still follows the original toggle
        // path and never records an Agent return target.
        const normal = makeApp();
        normal.settingsTab = vi.fn();
        normal.toggleSettings();
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.getElementById('mainArea').style.display).toBe('none');
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(normal._settingsReturnToAgent).toBe(false);
        normal.toggleSettings();
        expect(document.getElementById('settingsView').style.display).toBe('none');
        expect(document.getElementById('mainArea').style.display).toBe('flex');
    });

    it('openSettingsTab leaves and restores an active Agent workspace', () => {
        const app = makeApp();
        const spy = vi.fn();
        const harness = { state: { running: true }, requestStop: vi.fn() };
        app._agentRenderAgentSettingsInto = spy;
        app._agentState.harness = harness;
        // Entering the agent workspace requires the master switch; closing
        // settings only returns there while it is still enabled.
        app._setAgentEnabled(true);
        app.switchAgentView(true);
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        expect(document.getElementById('agentView').style.display).toBe('flex');

        app.openSettingsTab('agent');
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(document.getElementById('agentView').style.display).toBe('none');
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.getElementById('mainArea').style.display).toBe('none');
        expect(app._settingsReturnToAgent).toBe(true);
        expect(app._agentState.harness).toBe(harness);
        expect(spy).toHaveBeenCalledTimes(1);

        app.toggleSettings();
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        expect(document.getElementById('agentView').style.display).toBe('flex');
        expect(document.getElementById('settingsView').style.display).toBe('none');
        expect(document.getElementById('mainArea').style.display).toBe('flex');
        expect(app._settingsReturnToAgent).toBe(false);
        expect(app._agentState.harness).toBe(harness);
        expect(harness.requestStop).not.toHaveBeenCalled();
        app._setAgentEnabled(false);
    });

    it('toggleSettings restores Agent after confirmed leave and keeps it on cancel', async () => {
        const app = makeApp();
        const harness = { state: { running: true }, requestStop: vi.fn() };
        app._agentState.harness = harness;
        app._setAgentEnabled(true);
        app.switchAgentView(true);
        app.settingsTab = vi.fn((tab) => { app._settingsTab = tab; });
        app._settingsHasUnsavedChanges = vi.fn(() => true);
        app.showConfirm = vi.fn().mockResolvedValue(false);

        app.toggleSettings();
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(document.getElementById('agentView').style.display).toBe('none');
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(app._settingsReturnToAgent).toBe(true);

        await app.toggleSettings();
        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(document.getElementById('agentView').style.display).toBe('none');
        expect(app._settingsReturnToAgent).toBe(true);
        expect(app._agentState.harness).toBe(harness);

        app.showConfirm.mockResolvedValue(true);
        await app.toggleSettings();
        expect(document.getElementById('settingsView').style.display).toBe('none');
        expect(document.getElementById('mainArea').style.display).toBe('flex');
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        expect(document.getElementById('agentView').style.display).toBe('flex');
        expect(app._settingsReturnToAgent).toBe(false);
        expect(app._agentState.harness).toBe(harness);
        expect(harness.requestStop).not.toHaveBeenCalled();
        app._setAgentEnabled(false);
    });
});

describe('agent settings render (real panel fragment)', () => {
    it('renders a labeled provider form with responsive model cards', () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'volc',
            protocol: 'anthropic',
            base_url: 'https://ark.example/api',
            models: [
                { id: 'm-a', display_name: 'Model A', max_context: 200000, max_output: 8192 },
                'm-b', // legacy bare string
            ],
            model: 'm-a',
            secret_name: 'omt-agent-x1',
        }]));
        app.settingsTab('agent');
        expect(document.getElementById('agentProfilePicker')).toBeTruthy();
        expect(document.getElementById('agentSettingsModalHost')).toBeTruthy();
        expect(document.querySelector('label[for="agentProfileBaseUrl"]')).toBeTruthy();
        expect(document.querySelector('label[for="agentProfileApiKey"]')).toBeTruthy();
        expect(document.getElementById('agentProfileModel')).toBeTruthy();
        const rows = document.querySelectorAll('#agentModelRows .agent-model-row');
        expect(rows.length).toBe(2);
        expect(rows[0].classList.contains('agent-model-card')).toBe(true);
        expect(rows[0].querySelectorAll('label').length).toBe(5);
        expect(rows[0].querySelector('select.agent-model-vision').value).toBe('auto');
        const inputs = rows[0].querySelectorAll('input');
        expect(inputs[0].value).toBe('m-a');
        expect(inputs[1].value).toBe('Model A');
        expect(inputs[2].value).toBe('200000');
        expect(inputs[3].value).toBe('8192');
        // legacy bare string degrades to id-only structured entry
        const legacyInputs = rows[1].querySelectorAll('input');
        expect(legacyInputs[0].value).toBe('m-b');
        expect(legacyInputs[2].value).toBe('');
        // yolo reads the persisted flag, not a harness (none exists here)
        expect(document.getElementById('agentYoloCheck').checked).toBe(false);
    });

    it('tracks provider draft changes and resets the snapshot after loading', () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'volc',
            protocol: 'openai',
            base_url: 'https://api.example/v1',
            models: [{ id: 'm-a', display_name: 'A' }],
            model: 'm-a',
        }]));
        app.settingsTab('agent');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
        document.getElementById('agentProfileName').value = 'renamed';
        expect(app._agentSettingsHasUnsavedChanges()).toBe(true);
        app._agentSettingsMarkClean();
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
        // The snapshot records only that a key is pending; it never stores the
        // key value itself.
        document.getElementById('agentProfileApiKey').value = 'temporary-key';
        expect(app._agentSettingsHasUnsavedChanges()).toBe(true);
        expect(app._agentSettingsSnapshot).not.toContain('temporary-key');
    });

    it('keeps a typed API key dirty until native storage succeeds', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'volc',
            protocol: 'openai',
            base_url: 'https://api.example/v1',
            models: [{ id: 'm-a' }],
            model: 'm-a',
        }]));
        app._agentCaps = () => ({ secrets: true, http: false, fs: false, mcp: false });
        app._hostInvoke = vi.fn();
        app.settingsTab('agent');
        const key = document.getElementById('agentProfileApiKey');
        key.value = 'temporary-key';
        app._agentSettingsSecretPending = true;
        app._agentSaveProviderSecret = vi.fn(async () => false);
        app._agentSaveProfile();
        await Promise.resolve();
        expect(key.value).toBe('temporary-key');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(true);
        expect(app._agentSettingsSnapshot).not.toContain('temporary-key');

        app._agentSaveProviderSecret.mockResolvedValue(true);
        app._agentSaveProfile();
        await Promise.resolve();
        expect(key.value).toBe('');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
    });

    it('rejects empty and non-http provider endpoints before saving', () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'volc',
            protocol: 'openai',
            base_url: 'https://api.example/v1',
            models: [{ id: 'm-a' }],
            model: 'm-a',
        }]));
        app.settingsTab('agent');
        const baseUrl = document.getElementById('agentProfileBaseUrl');
        for (const invalid of ['', 'ftp://api.example/v1', 'api.example/v1']) {
            baseUrl.value = invalid;
            expect(app._agentSaveProfile()).toBe(false);
            expect(app.showMessageGuard).toHaveBeenLastCalledWith('agent_profile_bad_url');
            expect(JSON.parse(localStorage.getItem('omt_agent_profiles'))[0].base_url)
                .toBe('https://api.example/v1');
        }
    });

    it('switches between saved and new provider drafts through the picker', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'saved',
            protocol: 'openai',
            base_url: 'https://api.example/v1',
            models: [{ id: 'm-a' }],
            model: 'm-a',
        }]));
        app.settingsTab('agent');
        const picker = document.getElementById('agentProfilePicker');
        document.getElementById('agentProfileName').value = 'draft';
        app._agentSettingsConfirmSwitch = vi.fn().mockResolvedValue('discard');
        picker.value = '__new__';
        await app._agentSettingsSelectProfile('__new__', picker);
        expect(app._agentSettingsConfirmSwitch).toHaveBeenCalledTimes(1);
        expect(app._agentSettingsNewProfile).toBe(true);
        expect(document.getElementById('agentProfileName').value).toBe('');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
    });

    it('save reads the table, rejects duplicate ids, and round-trips', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify([{
            id: 'p-x1',
            name: 'volc',
            protocol: 'openai',
            base_url: 'https://api.example/v1',
            models: [{ id: 'm-a', display_name: 'A', max_context: 128000, max_output: 4096 }],
            model: 'm-a',
            secret_name: 'omt-agent-x1',
        }]));
        app.settingsTab('agent');
        // duplicate id → refused, nothing saved
        app._agentAppendModelRow({ id: 'm-a' });
        app._agentSaveProfile();
        // the t() stub returns the bare key; the duplicate-id branch fired
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_model_dup_id');
        expect(JSON.parse(localStorage.getItem('omt_agent_profiles'))[0].models.length).toBe(1);
        // fix the duplicate → saved with structured entries
        const rows = document.querySelectorAll('#agentModelRows .agent-model-row');
        rows[1].querySelector('input').value = 'm-b';
        rows[1].querySelectorAll('input')[2].value = '32000';
        app._agentSaveProfile();
        const saved = JSON.parse(localStorage.getItem('omt_agent_profiles'))[0];
        expect(saved.models).toEqual([
            { id: 'm-a', display_name: 'A', max_context: 128000, max_output: 4096 },
            { id: 'm-b', display_name: 'm-b', max_context: 32000, max_output: 0 },
        ]);
        // Settings-first entry has no agent toolbar; save still refreshes the
        // picker/form and clears the provider draft snapshot.
        expect(document.getElementById('agentProfilePicker').value).toBe('p-x1');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
    });

    it('renders when the agent runtime was never initialized (settings-first entry)', () => {
        // Real-device catch: entering Settings → Agent before ever opening
        // the agent panel must not crash on _agentState being undefined.
        const app = makeApp();
        app._agentState = undefined;
        expect(() => app.settingsTab('agent')).not.toThrow();
        expect(document.querySelectorAll('#agentModelRows .agent-model-row').length).toBeGreaterThanOrEqual(1);
        expect(document.getElementById('agentYoloCheck')).toBeTruthy();
    });

    it('renders the workspace / MCP / plugin sections in the settings page', () => {
        const app = makeApp();
        app.settingsTab('agent');
        // caps are all false here → capability notices, sections still present
        expect(document.getElementById('agentWsBox')).toBeTruthy();
        expect(document.getElementById('agentMcpBox')).toBeTruthy();
        expect(document.getElementById('agentPluginBox')).toBeTruthy();
    });

    it('falls back to Profile on mobile shells — the agent tab is desktop-only now', async () => {
        // Reconciled with 450078e: mobile shells render NO agent tab at all
        // (the built-in-workspace variant this case used to pin is gone;
        // agent_mobile_hidden.test.js pins the nav/tab hiding).
        const app = makeApp();
        app._shellInfo = { mobile_shell: true, platform: 'android' };
        app._agentCaps = () => ({ secrets: true, http: true, fs: true, mcp: false });
        app._hostInvoke = vi.fn(async () => []);
        app.settingsTab('agent');
        await new Promise((resolve) => setTimeout(resolve, 0));

        // The guard retargets the render (not the stored tab field), so the
        // content pane is what proves the fallback.
        expect(document.getElementById('settingsContent').dataset.settingsTab).toBe('profile');
        expect(document.getElementById('agentWsBox')).toBeNull();
    });

    it('hides workspace add and MCP form when capabilities are unavailable', () => {
        const app = makeApp();
        app.settingsTab('agent');

        expect(document.getElementById('agentWsAdd')).toBeNull();
        expect(document.querySelector('.agent-mcp-form').hidden).toBe(true);
        expect(document.getElementById('agentMcpBox').textContent)
            .toContain('agent_mcp_need_omtn');
    });

    it('keeps MCP fields when native confirmation is pending and clears them after success', async () => {
        const app = makeApp();
        app._agentCaps = () => ({ secrets: false, http: false, fs: false, mcp: true });
        let addResult = 'pending';
        app._hostInvoke = vi.fn(async (command) => {
            if (command === 'agent_mcp_registry_list') return [];
            if (command === 'agent_mcp_registry_add') {
                if (addResult === 'pending') throw new Error('confirmation required');
                return null;
            }
            return [];
        });
        app.settingsTab('agent');
        await Promise.resolve();
        document.getElementById('agentMcpName').value = 'filesystem';
        document.getElementById('agentMcpCommand').value = '/usr/local/bin/mcp-server';
        document.getElementById('agentMcpArgs').value = '--root /tmp';
        const pending = await app._agentAddMcpServer();
        expect(pending).toBe(false);
        expect(document.getElementById('agentMcpName').value).toBe('filesystem');
        expect(document.getElementById('agentMcpStatus').textContent).toContain('agent_settings_confirmation_pending');
        addResult = 'success';
        const saved = await app._agentAddMcpServer();
        expect(saved).toBe(true);
        expect(document.getElementById('agentMcpName').value).toBe('');
        expect(document.getElementById('agentMcpCommand').value).toBe('');
        expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
    });

});

// issue #16 W8-07, review round 4 ⑨(b): the hint under the env field said
// values "holding a key or a password" are removed. The filter
// (crates/omtn_agent.rs, value_has_credential_field / is_credential_field)
// recognises a credential in a value only as a `name=value` field cut out
// by ; , ? or & — the name written right before the = — whose name is one
// of ten words, or ends with one of them; free text, JVM options and names
// such as token_type are not fields, and neither is a value whose fields
// are separated by spaces (host=… password=…): such a variable gets
// through. The wording is the fix, so these read the real dictionary
// entries, in both languages, off the rendered settings page. The examples
// cited below were run through those two Rust functions as they are in the
// source, and are rows of the Rust decision table
// (inherited_env_withholds_credentials_and_keeps_what_a_server_needs,
// connection_string_field_may_start_with_whitespace).
describe('MCP env hint says what the filter recognises (issue #16 W8-07, review round 4 ⑨)', () => {
    const FIELD_WORDS = ['password', 'passwd', 'pwd', 'passphrase', 'token', 'secret', 'sig', 'signature', 'key', 'credential'];
    const FIELD_EXAMPLES = [';AccountKey=…', ';Password=…', '?access_token=…'];
    const NOT_FIELDS = ['-Djavax.net.ssl.trustStorePassword=…', 'token_type=', 'host=… password=…'];
    const WORDING = {
        en: {
            nameRule: /ends with/i,
            separators: /; , \? or &/,
            tightEquals: /right before the =/,
            wholeVariable: /whole variable/i,
            text: /ordinary text/i,
            jvm: /JVM options/i,
            passedOn: /passed on/i,
            separatedBySpaces: /separated by spaces/i,
            overBroad: /hold a key or a password/i,
            storedNote: /stored in the local MCP config/i,
        },
        zh: {
            nameRule: /结尾/,
            separators: /; , \? 或 &/,
            tightEquals: /紧挨在 = 前面/,
            wholeVariable: /整条变量/,
            text: /普通文字/,
            jvm: /JVM 选项/,
            passedOn: /传给服务器/,
            separatedBySpaces: /用空格分隔/,
            overBroad: /值里含密钥或密码/,
            storedNote: /保存在本机 MCP 配置/,
        },
    };

    // A real dictionary instance, as the assembled app builds it.
    function realI18n(lang) {
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, { storage: { getItem: () => null, setItem() {} } });
        i18n.setLanguage(lang);
        return i18n;
    }

    // The hint the settings page shows under the env field, in `lang`.
    function hintIn(lang) {
        const app = makeApp();
        const i18n = realI18n(lang);
        app.t = (key, vars) => i18n.t(key, vars);
        app._agentCaps = () => ({ secrets: false, http: false, fs: false, mcp: true });
        app._hostInvoke = vi.fn(async () => []);
        app.settingsTab('agent');
        const hint = document.getElementById('agentMcpEnv').parentElement.querySelector('.agent-field-hint');
        return hint.textContent;
    }

    for (const lang of ['en', 'zh']) {
        const words = WORDING[lang];

        it('renders the real ' + lang + ' wording of agent_mcp_env_hint on the settings page', () => {
            const text = hintIn(lang);
            expect(text).toBe(realI18n(lang).t('agent_mcp_env_hint'));
            expect(text).not.toContain('agent_mcp_env_hint');
            // Still says what the field is and where its values end up.
            expect(text).toMatch(words.storedNote);
        });

        it('names the field forms that count as a credential, in ' + lang, () => {
            const text = hintIn(lang);
            // The ten names is_credential_field matches, and how they match.
            for (const word of FIELD_WORDS) expect(text).toContain(word);
            expect(text).toMatch(words.nameRule);
            // Connection-string and URL-query spellings, as the Rust table has them.
            for (const example of FIELD_EXAMPLES) expect(text).toContain(example);
            // What cuts a field out, and that its name sits right before the =.
            expect(text).toMatch(words.separators);
            expect(text).toMatch(words.tightEquals);
        });

        it('says the whole variable is dropped, in ' + lang, () => {
            expect(hintIn(lang)).toMatch(words.wholeVariable);
        });

        it('names what is not a field and that such a variable is passed on, in ' + lang, () => {
            const text = hintIn(lang);
            expect(text).toMatch(words.text);
            expect(text).toMatch(words.jvm);
            // Fields separated by spaces are not cut out at all (libpq keyword strings).
            expect(text).toMatch(words.separatedBySpaces);
            for (const example of NOT_FIELDS) expect(text).toContain(example);
            expect(text).toMatch(words.passedOn);
        });

        it('no longer claims that any value holding a key or a password is removed, in ' + lang, () => {
            expect(hintIn(lang)).not.toMatch(words.overBroad);
        });
    }

    it('the two languages carry different texts', () => {
        const en = realI18n('en').t('agent_mcp_env_hint');
        const zh = realI18n('zh').t('agent_mcp_env_hint');
        expect(en).not.toBe(zh);
        expect(zh).toMatch(/[一-鿿]/);
    });
});

describe('agent goal slash commands', () => {
    function makeGoalApp(goal, resumed) {
        const app = makeApp();
        const input = document.createElement('textarea');
        input.id = 'agentInput';
        document.body.appendChild(input);
        const harness = {
            state: { running: false },
            goal,
            messages: [{ role: 'user', blocks: [{ type: 'text', text: 'earlier' }] }],
            profile: { id: 'profile-1', model: 'model-1' },
            resumeGoal: vi.fn(async () => resumed),
            setGoal: vi.fn(),
            sendUserMessage: vi.fn(async () => ({ status: 'done' })),
        };
        app._agentState = { harness, directKey: '' };
        app._agentEnsureSessionPersisted = vi.fn(async () => true);
        app._agentActiveProfile = () => harness.profile;
        app._agentRenderGoal = vi.fn();
        app._agentResizeInput = vi.fn();
        app._agentSetQueueStatus = vi.fn();
        app._agentUpdateStatus = vi.fn();
        return { app, harness, input };
    }

    it('resumes the saved goal text without creating a goal named resume', async () => {
        const { app, harness, input } = makeGoalApp(
            { text: 'finish the deployment check', status: 'paused', rounds: 4 }, true,
        );
        input.value = '/goal resume';

        await app._agentSend();

        expect(harness.resumeGoal).toHaveBeenCalledTimes(1);
        expect(harness.setGoal).not.toHaveBeenCalled();
        expect(harness.sendUserMessage).toHaveBeenCalledWith('finish the deployment check');
        expect(input.value).toBe('');
    });

    it('reports when there is no paused goal instead of sending resume', async () => {
        const { app, harness, input } = makeGoalApp(null, false);
        input.value = '/goal resume';

        await app._agentSend();

        expect(harness.resumeGoal).toHaveBeenCalledTimes(1);
        expect(harness.sendUserMessage).not.toHaveBeenCalled();
        expect(harness.setGoal).not.toHaveBeenCalled();
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_goal_resume_unavailable');
    });

    it('serializes duplicate sends while the first prompt is being saved', async () => {
        const { app, harness, input } = makeGoalApp(null, false);
        let release;
        app._agentEnsureSessionPersisted = vi.fn(() => new Promise((resolve) => { release = resolve; }));
        input.value = 'inspect once';

        const first = app._agentSend();
        const second = app._agentSend();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(app._agentEnsureSessionPersisted).toHaveBeenCalledTimes(1);
        release(true);
        await Promise.all([first, second]);
        expect(harness.sendUserMessage).toHaveBeenCalledTimes(1);
        expect(harness.sendUserMessage).toHaveBeenCalledWith('inspect once');
    });

    it('keeps the prompt when transcript persistence fails', async () => {
        const { app, input } = makeGoalApp(null, false);
        app._agentEnsureSessionPersisted = vi.fn(async () => false);
        input.value = 'keep this prompt';

        await app._agentSend();

        expect(input.value).toBe('keep this prompt');
    });

    it('uses localized prompts for the first-use task buttons', () => {
        const app = makeApp();
        const transcript = document.createElement('div');
        transcript.id = 'agentTranscript';
        document.body.appendChild(transcript);
        const input = document.createElement('textarea');
        input.id = 'agentInput';
        document.body.appendChild(input);
        const translations = {
            agent_welcome_title: '想先检查什么？',
            agent_welcome_body: '查看设备和会话。',
            agent_welcome_devices: '查看设备',
            agent_welcome_devices_prompt: '列出我的设备。',
            agent_welcome_terminal: '排查终端',
            agent_welcome_terminal_prompt: '检查终端会话。',
            agent_welcome_coordinate: '协调会话',
            agent_welcome_coordinate_prompt: '协调接下来的步骤。',
        };
        app.t = (key) => translations[key] || key;
        app._agentActiveProfile = () => ({ id: 'p' });

        app._agentRenderTranscript([]);
        const tasks = document.querySelectorAll('.agent-welcome-task');
        expect(tasks).toHaveLength(3);
        tasks[0].click();
        expect(input.value).toBe('列出我的设备。');
    });

    it('serializes new-chat and session-switch operations', async () => {
        const app = makeApp();
        let release;
        const order = [];
        app._agentNewSessionUnlocked = vi.fn(async () => {
            order.push('new:start');
            await new Promise((resolve) => { release = resolve; });
            order.push('new:end');
            return true;
        });
        app._agentSwitchSessionUnlocked = vi.fn(async () => { order.push('switch'); return true; });

        const first = app._agentNewSession();
        const second = app._agentSwitchSession('saved');
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(order).toEqual(['new:start']);
        release();
        await Promise.all([first, second]);
        expect(order).toEqual(['new:start', 'new:end', 'switch']);
    });

    it('stops a goal turn even during a between-round persistence gap', async () => {
        const app = makeApp();
        let release;
        const turn = new Promise((resolve) => { release = resolve; });
        const harness = {
            state: { running: false },
            _agentPanelTurnPromise: turn,
            requestStop: vi.fn(),
        };
        app._agentState = { harness, running: true };

        const stopping = app._agentStopCurrentHarness();
        await Promise.resolve();
        expect(harness.requestStop).toHaveBeenCalledTimes(1);
        release();
        await stopping;
        expect(app._agentState.harness).toBeNull();
    });
});

describe('agent session mutations', () => {
    it('keeps the current chat title when renaming another chat', async () => {
        const app = makeApp();
        app._agentState = {
            sessionId: 'current',
            sessions: [
                { id: 'current', title: 'Current chat' },
                { id: 'other', title: 'Other chat' },
            ],
        };
        app._agentTextModal = vi.fn(async () => 'Renamed chat');
        app._agentUpdateMeta = vi.fn(async () => ({ id: 'other', title: 'Renamed chat' }));
        app._agentUpdateChatTitle = vi.fn();
        app._agentRenderSessionList = vi.fn();

        await expect(app._agentRenameSession('other')).resolves.toBe(true);

        expect(app._agentUpdateChatTitle).not.toHaveBeenCalled();
        expect(app._agentRenderSessionList).toHaveBeenCalledTimes(1);
    });

    it('refuses to delete a saved chat held by another tab', async () => {
        const app = makeApp();
        app._agentState = {
            sessionId: 'current',
            sessions: [{ id: 'other', title: 'Other chat' }],
            draftMeta: null,
        };
        app._agentStore = { deleteSession: vi.fn() };
        app._agentModal = vi.fn(async () => true);
        app._agentStopCurrentHarness = vi.fn();
        app._agentRenderSessionList = vi.fn();
        app._agentUpdateStatus = vi.fn();
        const previousNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
        const locks = {
            request: vi.fn(async (_name, _options, callback) => callback(null)),
        };
        Object.defineProperty(globalThis, 'navigator', {
            value: { locks }, configurable: true, writable: true,
        });
        try {
            await expect(app._agentDeleteSession('other')).resolves.toBe(false);
        } finally {
            if (previousNavigator) Object.defineProperty(globalThis, 'navigator', previousNavigator);
            else delete globalThis.navigator;
        }

        expect(locks.request).toHaveBeenCalledWith(
            'omt-agent-session-other',
            { mode: 'exclusive', ifAvailable: true },
            expect.any(Function),
        );
        expect(app._agentStore.deleteSession).not.toHaveBeenCalled();
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_lock_unavailable');
        expect(app._agentState.sessions).toHaveLength(1);
    });
});

describe('Osan native key status, header-only probe, and consent errors', () => {
    it('distinguishes allowed, origin_mismatch, and absent key status on URL edit and native probe', async () => {
        const app = makeApp();
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES);
        i18n.setLanguage('en');
        app.t = i18n.t;
        app._isTauri = true;
        app._settingsActive = true;
        app._agentCaps = () => ({ secrets: true, http: true, fs: false, mcp: false });

        const fetchCalls = [];
        const listeners = new Map();
        const secretOrigins = new Map([['omt-agent-p1', 'https://api.a.test']]);
        app._hostInvoke = async (cmd, args) => {
            if (cmd === 'agent_secret_status') {
                const allowed = secretOrigins.get(args.name);
                if (!allowed) return 'absent';
                return allowed === args.origin ? 'allowed' : 'origin_mismatch';
            }
            if (cmd === 'agent_http_fetch') {
                fetchCalls.push(args);
                queueMicrotask(() => {
                    const cb = listeners.get(`agent-http:${args.request_id}:done`);
                    if (cb) cb({ payload: { status: 200 } });
                });
                return null;
            }
            return null;
        };
        window.__TAURI__ = {
            event: {
                listen: async (ev, cb) => {
                    listeners.set(ev, cb);
                    return () => { listeners.delete(ev); };
                },
            },
        };

        storeMod.saveProfiles(localStorage, [storeMod.normalizeProfile({
            id: 'p1',
            name: 'P1',
            base_url: 'https://api.a.test/hub/v1?region=test',
            protocol: 'openai',
            model: 'gpt-5',
            secret_name: 'omt-agent-p1',
        })]);
        app._agentState.activeProfileId = 'p1';
        app._agentRenderAgentSettingsInto(document.getElementById('settingsContent'));
        await new Promise((r) => setTimeout(r, 10));
        expect(document.getElementById('agentKeyState').textContent).toContain('stored');

        const baseInput = document.getElementById('agentProfileBaseUrl');
        baseInput.value = 'https://api.b.test/hub/v1?region=test';
        baseInput.dispatchEvent(new window.Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 10));
        expect(document.getElementById('agentKeyState').textContent).toContain('previous provider origin');

        await app._agentTestProfileConnection();
        expect(fetchCalls).toHaveLength(0);
        expect(document.getElementById('agentSettingsStatus').textContent).toContain('provider address changed');

        baseInput.value = 'https://api.a.test/hub/v1?region=test#frag';
        baseInput.dispatchEvent(new window.Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 10));
        await app._agentTestProfileConnection();
        expect(fetchCalls).toHaveLength(2);
        expect(fetchCalls[0].url).toBe('https://api.a.test/hub/v1/models?region=test');
        expect(fetchCalls[0].headers_only).toBe(true);
        expect(fetchCalls[1].url).toBe('https://api.a.test/hub/v1/chat/completions?region=test');
        expect(document.getElementById('agentSettingsStatus').textContent).toContain('200');
    });

    it('separates consent_cancelled and consent_busy probe messages', async () => {
        const app = makeApp();
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES);
        i18n.setLanguage('en');
        app.t = i18n.t;
        app._shellInfo = { app_store_managed: true };
        const modalHost = document.createElement('div');
        modalHost.hidden = true;
        document.body.appendChild(modalHost);
        app._agentModalHost = () => modalHost;
        app._agentRenderAgentSettingsInto(document.getElementById('settingsContent'));
        document.getElementById('agentProfileBaseUrl').value = 'https://api.a.test/v1';

        app._agentModal = async () => false;
        await app._agentTestProfileConnection();
        expect(document.getElementById('agentSettingsStatus').textContent).toContain('cancelled');

        let releaseModal;
        app._agentModal = () => new Promise((resolve) => { releaseModal = resolve; });
        const first = app._agentConfirmProviderSend({ id: 'p1' }, { url: 'https://api.a.test/v1/models' });
        await Promise.resolve();
        await app._agentTestProfileConnection();
        expect(document.getElementById('agentSettingsStatus').textContent).toContain('confirmation dialog');
        releaseModal(false);
        await first.catch(() => {});
    });

    it('routes Osan modals to #agentModalHost in agent-mode even if hidden #agentSettingsModalHost exists and serializes concurrent modals', async () => {
        const app = makeApp();
        app._agentEnsureInited();
        app._agentRenderAgentSettingsInto(document.getElementById('settingsContent'));
        app._settingsActive = true;
        // Switching to Agent view hides settingsView and must clear _settingsActive
        app.switchAgentView(true);
        expect(app._settingsActive).toBe(false);
        expect(app._agentModalHost().id).toBe('agentModalHost');

        // Concurrent modals queue instead of clobbering the active dialog
        const firstP = app._agentModal('First dialog', [], [
            { label: 'Approve', value: 'ok-1', kind: 'primary' },
            { label: 'Cancel', value: 'cancel-1', cancel: true },
        ]);
        const secondP = app._agentModal('Second dialog', [], [
            { label: 'Confirm', value: 'ok-2', kind: 'primary' },
        ]);
        const host = document.getElementById('agentModalHost');
        expect(host.hidden).toBe(false);
        expect(host.querySelector('#agentModalTitle').textContent).toBe('First dialog');
        host.querySelector('.modal-btn.primary').click();
        expect(await firstP).toBe('ok-1');
        await new Promise((r) => setTimeout(r, 0));
        expect(host.querySelector('#agentModalTitle').textContent).toBe('Second dialog');
        host.querySelector('.modal-btn.primary').click();
        expect(await secondP).toBe('ok-2');
    });

    it('includes updated DeepSeek deepseek-v4.1-flash preset with 262144/65536 defaults and preset search', () => {
        const app = makeApp();
        app._agentEnsureInited();
        app._agentRenderAgentSettingsInto(document.getElementById('settingsContent'));
        const search = document.getElementById('agentPresetSearch');
        expect(search).toBeTruthy();
        search.value = 'deepseek';
        search.dispatchEvent(new window.Event('input', { bubbles: true }));
        const chips = [...document.querySelectorAll('.osan-preset-chip')];
        expect(chips.some((c) => c.textContent === 'DeepSeek')).toBe(true);
        chips.find((c) => c.textContent === 'DeepSeek').click();
        expect(document.getElementById('agentProfileBaseUrl').value).toBe('https://api.deepseek.com/v1');
        const rows = document.querySelectorAll('#agentModelRows .agent-model-row');
        expect(rows.length).toBeGreaterThanOrEqual(1);
        const inputs = rows[0].querySelectorAll('input');
        expect(inputs[0].value).toBe('deepseek-v4.1-flash');
        expect(inputs[2].value).toBe('262144');
        expect(inputs[3].value).toBe('65536');
    });
});

describe('Osan list and editor navigation', () => {
    it('opens templates only for a new provider and closes the dropdown on selection', () => {
        const app = makeApp();
        app.settingsTab('agent');
        const form = document.querySelector('.agent-provider-section .agent-settings-form');
        expect(form.hidden).toBe(true);
        document.querySelector('.osan-provider-card.is-new').click();
        expect(form.hidden).toBe(false);
        const menu = form.querySelector('details');
        expect(menu.open).toBe(true);
        menu.querySelector('.osan-preset-chip').click();
        expect(menu.open).toBe(false);
        expect(document.getElementById('agentProfileBaseUrl').value).toBeTruthy();
    });

    it('editing and discarding another provider does not change the active provider', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_profiles', JSON.stringify(['a', 'b'].map(id => ({
            id, name: id, protocol: 'openai', base_url: 'https://example.org', model: 'demo', models: ['demo'],
        }))));
        app.settingsTab('agent');
        const active = app._agentState.activeProfileId;
        const card = document.querySelector('[data-profile-id="b"].osan-provider-card');
        card.click();
        expect(document.querySelector('.osan-preset-section').hidden).toBe(true);
        const field = document.getElementById('agentProfileName');
        expect(field.value).toBe('b');
        field.value = 'changed';
        app._agentSettingsConfirmSwitch = async () => 'discard';
        await document.querySelector('.agent-provider-section .osan-back').onclick();
        expect(field.closest('.agent-settings-form').hidden).toBe(true);
        expect(app._agentState.activeProfileId).toBe(active);
        expect(app._agentProfiles().find(p => p.id === 'b').name).toBe('b');
    });

    it('preserves MCP argument boundaries, env and cwd across edit and save', async () => {
        const app = makeApp();
        const server = { name: 'docs', command: 'docs', args: ['a b', ''], env: { LANG: 'en' }, cwd: '/docs' };
        app._agentCaps = () => ({ mcp: true });
        app._hostInvoke = vi.fn(async cmd => cmd === 'agent_mcp_registry_list' ? [server] : null);
        app.settingsTab('agent');
        await app._agentRenderMcpServers();
        const form = document.querySelector('.agent-mcp-form');
        expect(form.hidden).toBe(true);
        document.querySelector('.osan-edit-server').click();
        expect(form.hidden).toBe(false);
        expect(document.getElementById('agentMcpName').readOnly).toBe(true);
        expect(await app._agentAddMcpServer()).toBe(true);
        expect(app._hostInvoke).toHaveBeenCalledWith('agent_mcp_registry_add', server);
        expect(form.hidden).toBe(true);
    });

    it('only requests a specific signed release in developer mode', async () => {
        const app = makeApp();
        const invoke = vi.fn().mockRejectedValue(new Error('unknown command omta_update_version'));
        app._omtaUpdateBridge = () => invoke;
        app.showConfirm = async () => true;
        expect(app._omtaVersionPicker()).toBe('');
        localStorage.setItem('omt_developer_mode', '1');
        const root = document.getElementById('settingsContent');
        root.innerHTML = app._omtaVersionPicker();
        app._bindOmtaVersionPicker(root);
        const input = root.querySelector('input');
        input.value = '../latest';
        await root.querySelector('button').onclick();
        expect(invoke).not.toHaveBeenCalled();
        input.value = 'v5.9.0-beta.1';
        await root.querySelector('button').onclick();
        expect(invoke).toHaveBeenCalledExactlyOnceWith('omta_update_version', { version: '5.9.0-beta.1' });
        expect(root.querySelector('[role=status]').textContent).toContain('target_upgrade_shell');
    });
});

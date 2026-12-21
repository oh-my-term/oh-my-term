import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const settingsSource = readSource('js/settings.js');

function makeApp() {
    const dom = new JSDOM(
        '<!doctype html><div id="settingsNav"></div><div id="settingsMobileMenu"></div><span id="settingsMobileCurrent"></span><div id="settingsContent"></div>',
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    const src = `
      class SettingsApp {
        constructor() {
          this._isTauri = false;
          this._settingsTab = 'advanced';
          this._applyI18n = vi.fn();
          this._advancedSettingsExpanded = {};
          this.t = (key) => ({
            settings_advanced: 'Advanced parameters',
            settings_advanced_desc: 'Latency and performance tuning stored in this browser only.',
            settings_advanced_render_flush_ms: 'Terminal render flush timeout (0-1000 ms)',
            settings_advanced_render_flush_purpose: 'Controls how long terminal drawing work waits before flushing batched output.',
            settings_advanced_render_flush_hint: 'Lower values improve echo feel but can increase browser work during high-output sessions.',
            settings_advanced_reconnect_overlay_grace_ms: 'Reconnect popup delay (0-5000 ms)',
            settings_advanced_reconnect_overlay_grace_purpose: 'Controls how long reconnect status waits before the popup appears.',
            settings_advanced_reconnect_overlay_grace_hint: 'Longer delays keep short reconnect blips from surfacing the popup.',
            settings_advanced_detail_meta: 'Default {defaultValue} ms · Range {min}-{max} ms',
            settings_advanced_saved: 'Advanced parameters saved.',
            save: 'Save',
            reset_to_default: 'Reset to default',
            show_details: 'Show details',
            hide_details: 'Hide details',
          }[key] || key);
          this.tHtml = this.t;
          this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
          this.escAttr = this.escHtml;
          this.jsArg = (value) => JSON.stringify(value);
        }
        _readTerminalAdvancedSettings() {
          return { renderFlushMs: 7, reconnectOverlayGraceMs: 1000 };  // harness-fixed value
        }
        ${settingsSource}
      }
      return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

describe('Settings advanced parameters', () => {
    beforeEach(() => {
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.localStorage;
    });

    it('renders advanced parameters as collapsed cards by default', () => {
        const app = makeApp();
        const el = document.getElementById('settingsContent');

        app._renderAdvancedSettings(el);

        expect(el.innerHTML).toContain('settings-advanced-item');
        expect(el.innerHTML).toContain('Terminal render flush timeout (0-1000 ms)');
        expect(el.innerHTML).toContain('Reconnect popup delay (0-5000 ms)');
        expect(el.innerHTML).toContain('7 ms');
        expect(el.innerHTML).toContain('1000 ms'); // harness-fixed grace value
        expect(el.innerHTML).not.toContain('termRenderFlushMs');
        expect(el.innerHTML).not.toContain('termReconnectOverlayGraceMs');
    });

    it('expands a parameter on demand and shows its editor', () => {
        const app = makeApp();
        const el = document.getElementById('settingsContent');

        app._renderAdvancedSettings(el);
        app._toggleAdvancedSettingExpanded('reconnectOverlayGraceMs');

        expect(el.innerHTML).toContain('termReconnectOverlayGraceMs');
        expect(el.innerHTML).toContain('Longer delays keep short reconnect blips from surfacing the popup.');
    });

    it('saves both advanced parameters and reset removes both keys', () => {
        const app = makeApp();
        const el = document.getElementById('settingsContent');

        app._advancedSettingsExpanded = {
            renderFlushMs: true,
            reconnectOverlayGraceMs: true,
        };
        app._renderAdvancedSettings(el);
        document.getElementById('termRenderFlushMs').value = '9';
        document.getElementById('termReconnectOverlayGraceMs').value = '1200';

        app._advancedSettingsSave();

        expect(localStorage.getItem('term_render_flush_ms')).toBe('9');
        expect(localStorage.getItem('term_reconnect_overlay_grace_ms')).toBe('1200');

        app._advancedSettingsReset();

        expect(localStorage.getItem('term_render_flush_ms')).toBeNull();
        expect(localStorage.getItem('term_reconnect_overlay_grace_ms')).toBeNull();
    });

    it('retains unsaved values while expanding and collapsing other parameters', () => {
        const app = makeApp();
        app._renderAdvancedSettings(document.getElementById('settingsContent'));
        app._toggleAdvancedSettingExpanded('renderFlushMs');
        document.getElementById('termRenderFlushMs').value = '23';
        app._toggleAdvancedSettingExpanded('reconnectOverlayGraceMs');
        expect(document.getElementById('termRenderFlushMs').value).toBe('23');
        app._toggleAdvancedSettingExpanded('renderFlushMs');
        expect(app._settingsHasUnsavedChanges()).toBe(true);
        app._advancedSettingsSave();
        expect(localStorage.getItem('term_render_flush_ms')).toBe('23');
    });

    it('rejects invalid values without silently changing them or discarding other edits', () => {
        const app = makeApp();
        app._advancedSettingsExpanded = { renderFlushMs: true, reconnectOverlayGraceMs: true };
        app._renderAdvancedSettings(document.getElementById('settingsContent'));
        document.getElementById('termRenderFlushMs').value = '1001';
        document.getElementById('termReconnectOverlayGraceMs').value = '1234';
        app._advancedSettingsSave();
        expect(localStorage.getItem('term_render_flush_ms')).toBeNull();
        expect(document.getElementById('termRenderFlushMs').value).toBe('1001');
        expect(document.getElementById('termReconnectOverlayGraceMs').value).toBe('1234');
    });
});

it('orders built-in and discovered agents without mutating the device catalog', () => {
    const app = makeApp();
    const custom = { id: 'extra', name: 'Custom' };
    app._deviceAcpAgents = new Map([['device', [custom]]]);
    app._renderAdvancedSettings(document.getElementById('settingsContent'));
    const list = document.getElementById('settAgentOrder');
    const rows = () => list.querySelectorAll('.agent-order-row');
    expect(rows()[0].querySelector('button').disabled).toBe(true);
    expect(rows()[6].textContent).toContain('Custom');
    rows()[2].querySelector('button').click();
    const catalog = [{ id: 'claude' }, { id: 'codex' }, custom];
    expect(app._orderedAgents(catalog).map(a => a.id)).toEqual(['codex', 'claude', 'extra']);
    expect(catalog[0].id).toBe('claude');
    app._renderAgentOrder(list);
    expect(rows()[1].textContent).toContain('Codex');
    list.querySelector(':scope > button').click();
    expect(app._orderedAgents(catalog)).toEqual(catalog);
});

// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from '../helpers/source.js';

const AgentApp = fragmentClass(readSource('js/settings.js'), readSource('js/agent_panel.js'));
const template = new DOMParser().parseFromString(readSource('body.html'), 'text/html');

function makeApp(mobile, enabled = true) {
    return Object.assign(Object.create(AgentApp.prototype), {
        _shellInfo: { mobile_shell: mobile },
        _agentEnabled: () => enabled,
        switchAgentView: vi.fn(),
    });
}

beforeEach(() => {
    const ids = ['settingsAgentTab', 'settingsMobileMenu', 'viewTabAgent'];
    document.body.replaceChildren(...ids.map(id => template.getElementById(id).cloneNode(true)));
    document.body.classList.remove('agent-mode');
});

describe('mobile shells ship without agent commands', () => {
    it.each([true, false])('syncs both settings entries for mobile_shell=%s', mobile => {
        const desktop = document.getElementById('settingsAgentTab');
        const menu = document.querySelector('#settingsMobileMenu button[data-tab="agent"]');
        desktop.style.display = menu.style.display = mobile ? '' : 'none';
        makeApp(mobile)._syncAgentTabVisibility();
        expect(desktop.style.display).toBe(mobile ? 'none' : '');
        expect(menu.style.display).toBe(mobile ? 'none' : '');
    });

    it('hides a stale mobile opt-in and exits an active agent view', () => {
        const tab = document.getElementById('viewTabAgent');
        tab.style.display = '';
        const app = makeApp(true);
        app._updateAgentEntryVisibility();
        expect(tab.style.display).toBe('none');
        expect(app.switchAgentView).not.toHaveBeenCalled();
        document.body.classList.add('agent-mode');
        app._updateAgentEntryVisibility();
        expect(app.switchAgentView).toHaveBeenCalledExactlyOnceWith(false);
    });

    it('honors the desktop opt-in', () => {
        const tab = document.getElementById('viewTabAgent');
        makeApp(false, true)._updateAgentEntryVisibility();
        expect(tab.style.display).toBe('');
        makeApp(false, false)._updateAgentEntryVisibility();
        expect(tab.style.display).toBe('none');
    });
});

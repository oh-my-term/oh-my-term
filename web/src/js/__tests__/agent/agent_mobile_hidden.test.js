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

describe('Osan settings entry stays visible on mobile while experimental opt-in defaults off', () => {
    it.each([true, false])('keeps both settings entries visible for mobile_shell=%s', mobile => {
        const desktop = document.getElementById('settingsAgentTab');
        const menu = document.querySelector('#settingsMobileMenu button[data-tab="agent"]');
        desktop.style.display = menu.style.display = 'none';
        makeApp(mobile)._syncAgentTabVisibility();
        expect(desktop.style.display).toBe('');
        expect(menu.style.display).toBe('');
    });

    it.each([true, false])('honors the experimental opt-in for mobile_shell=%s', mobile => {
        const tab = document.getElementById('viewTabAgent');
        makeApp(mobile, true)._updateAgentEntryVisibility();
        expect(tab.style.display).toBe('');
        const off = makeApp(mobile, false);
        document.body.classList.add('agent-mode');
        off._updateAgentEntryVisibility();
        expect(tab.style.display).toBe('none');
        expect(off.switchAgentView).toHaveBeenCalledExactlyOnceWith(false);
    });
});

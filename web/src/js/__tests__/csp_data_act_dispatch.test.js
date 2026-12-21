// Runtime smoke for the delegated dispatcher: registers a TerminalApp
// fragment harness (app.js only), mounts body.html, installs the
// delegation, clicks representative static controls and asserts the
// target methods fire with the right arguments. The static ⊆-registry
// test cannot see wiring bugs INSIDE a handler (the navThen-el regression
// this file was born with) — only execution can.
//
// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const appSource = readSource('js/app.js');
const bodyHtml = readSource('body.html');

function loadApp(stub) {
    const src = `
        class StallDetector { constructor(opts) {} subscribe() {} }
        class Harness {
            ${stub}
            ${appSource}
        }
        const app = new Harness();
        app.calls = [];
        app._i18n = null;
        // The other modules' registrars live in their own files; this
        // harness embeds app.js only, so default them to empty tables.
        for (const m of ['_dataActSessions', '_dataActFiles', '_dataActDevices',
                         '_dataActDialog', '_dataActSoftKeyboard', '_dataActSettings']) {
            if (typeof app[m] !== 'function') app[m] = () => ({});
        }
        return app;
    `;
    return new Function(src)();
}

// Records every stubbed method invocation as [name, ...args].
function recorder(names) {
    return names.map((n) => `${n}(...args) { this.calls.push(['${n}', ...args]); }`).join('\n');
}

// All three specs share ONE Harness instance: _installDataActDelegation
// attaches document-level listeners, and jsdom keeps them across body
// resets — a fresh app per spec would stack delegations whose older stub
// tables throw on methods the newer spec stubbed. One instance with the
// union of stubs + a per-spec calls reset keeps the isolation the
// assertions rely on (toEqual([]) / ordering) without listener leaks.
const app = loadApp(recorder([
    'toggleSidebar', 'scrollTerminal', 'closeNavDropdown', 'closeMenu', 'openHelp',
    'sendCtrlKey', 'switchView', 'settingsTab', 'sendSoftKey', 'insertSnippetChar',
    'toggleModifier', 'closeNewSessionDialog', 'setFlickGesture', 'renderDeviceList',
]));
app._installDataActDelegation();

beforeEach(() => {
    document.body.innerHTML = bodyHtml;
    app.calls.length = 0;
    app.currentSessionId = 'active';
    app._navSessionId = null;
});

describe('data-act delegated dispatch over static body.html', () => {
    it('fires no-arg, arg-carrying and wrapped menu actions with correct payloads', () => {
        document.querySelector('.sidebar-toggle').click();
        expect(app.calls).toContainEqual(['toggleSidebar']);

        // navThen wrapper must forward the element: 'where' comes from
        // data-arg-where, and closeNavDropdown still runs after.
        document.getElementById('navDropdown')?.setAttribute('open', '');
        app._navSessionId = 'pane';
        document.querySelector('[data-act="nav-scroll"][data-arg-where="top"]').click();
        expect(app.calls).toContainEqual(['scrollTerminal', 'top', 'pane']);
        expect(app.calls).toContainEqual(['closeNavDropdown']);

        document.querySelector('[data-act="send-ctrl-key"][data-arg-key="w"]').click();
        expect(app.calls).toContainEqual(['sendCtrlKey', 'w']);

        // #viewTabFiles ships disabled (needs a session); use the terminal tab.
        document.querySelector('[data-act="switch-view"][data-arg-view="terminal"]').click();
        expect(app.calls).toContainEqual(['switchView', 'terminal']);

        // Desktop tab: no data-arg-mobile -> false. Mobile listbox row: true.
        document.querySelector('.settings-nav-btn[data-arg-tab="terminal"]').click();
        expect(app.calls).toContainEqual(['settingsTab', 'terminal', false]);
        document.querySelector('[role="menuitem"][data-arg-tab="terminal"]').click();
        expect(app.calls).toContainEqual(['settingsTab', 'terminal', true]);

        document.querySelector('#kbCollapsed [data-arg-key="Enter"]').click();
        expect(app.calls).toContainEqual(['sendSoftKey', 'Enter']);
        document.getElementById('skCtrl').click();
        expect(app.calls).toContainEqual(['toggleModifier', 'ctrl']);

        // Control chars decode from symbolic data-arg values.
        document.querySelector('[data-act="insert-snippet-char"][data-arg-char="esc"]').click();
        expect(app.calls).toContainEqual(['insertSnippetChar', '\x1b']);

        // Wrapped gear-menu action: method + closeMenu ordering.
        document.querySelector('#headerMenu [data-act="open-help"]').click();
        const helpIdx = app.calls.findIndex((c) => c[0] === 'openHelp');
        const closeIdx = app.calls.findIndex((c) => c[0] === 'closeMenu');
        expect(helpIdx).toBeGreaterThan(-1);
        expect(closeIdx).toBeGreaterThan(helpIdx);
    });

    it('modal overlay actions ignore inner-widget clicks (backdrop guard)', () => {
        const overlay = document.getElementById('newSessionModal');

        overlay.querySelector('.modal-content, .modal-field, h3, div')?.click();
        expect(app.calls).toEqual([]);

        overlay.click(); // target === overlay itself
        expect(app.calls).toEqual([['closeNewSessionDialog']]);
    });

    it('change/input actions receive the live element state', () => {
        const flick = document.getElementById('setFlick');
        flick.checked = true;
        flick.dispatchEvent(new Event('change', { bubbles: true }));
        expect(app.calls).toContainEqual(['setFlickGesture', true]);

        document.getElementById('deviceSearchInput')
            .dispatchEvent(new Event('input', { bubbles: true }));
        expect(app.calls).toContainEqual(['renderDeviceList']);
    });
});

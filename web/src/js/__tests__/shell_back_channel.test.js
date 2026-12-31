// window.__omtShellBack — the Android shell's back-gesture first-refusal
// channel (2026-10-31 report: back on Settings offered "exit the app?"
// instead of closing Settings). Layering mirrors the ESC router: popups
// first, then the full-screen settings/help views and sidebar navigation.
// False hands the gesture back to the shell's history/exit handling.

import { describe, expect, it, vi } from 'vitest';
import { appDom } from './helpers/app_dom.js';
import { readSource } from './helpers/source.js';

const appSrc = readSource('js/app.js');

// Slice the hook assignment out of init so it can be driven directly with
// mocked collaborators.
const START = 'window.__omtShellBack = () => {';
const start = appSrc.indexOf(START);
if (start < 0) {
    throw new Error('app.js __omtShellBack anchor moved — update this slice');
}
// The assignment ends at the first "};" line that closes the arrow body.
const end = appSrc.indexOf('};', appSrc.indexOf('return false;', start));
if (end < 0) {
    throw new Error('app.js __omtShellBack closing anchor moved');
}
const SEG = appSrc.slice(start + START.length, end);

const makeHook = doc => new Function('document', `return function () { return () => {${SEG}}; }`)(doc);

function makeApp({
    top = null, settingsActive = false, helpActive = false, tab = 'sessions',
    sidebarOpen = false, sidebarVisible = true, narrow = false, peerView = 'roster',
    filesVisible = false, filesPanelOpen = false, editingFile = null,
} = {}) {
    const fileState = { fileManagerEditing: editingFile };
    const app = {
        _popupEscapeTopLive: vi.fn(() => top),
        _settingsActive: settingsActive,
        toggleSettings: vi.fn(),
        _helpActive: helpActive,
        closeHelp: vi.fn(),
        sidebarCollapsed: !sidebarOpen,
        isNarrowViewport: () => narrow,
        toggleSidebar: vi.fn(function () { this.sidebarCollapsed = !this.sidebarCollapsed; }),
        _activeTab: tab,
        _peerMode: 'workspace',
        _peerView: peerView,
        peerBackToRoster: vi.fn(function () { this._peerView = 'roster'; }),
        _filesPanelOpen: filesPanelOpen,
        _fileState: () => fileState,
        fileEditorBack: vi.fn(function () { fileState.fileManagerEditing = null; }),
        switchView: vi.fn(),
    };
    // The hook body reads its collaborators off `this` (the app instance,
    // captured by the original arrow function) — bind through a plain
    // function so the sliced arrow inherits the mocked app.
    const sidebar = { getClientRects: () => sidebarVisible ? [{}] : [] };
    const filesView = { getClientRects: () => filesVisible ? [{}] : [] };
    const filesPanel = { getClientRects: () => filesPanelOpen ? [{}] : [] };
    const doc = { getElementById: (id) => ({ sidebar, filesView, filesPanel })[id] || null };

    app.__omtShellBack = makeHook(doc).call(app);
    return app;
}

describe('window.__omtShellBack consumption layers', () => {
    it('a popup consumes the back; its onEscape runs', () => {
        const onEscape = vi.fn();
        const app = makeApp({ top: { element: {}, onEscape } });
        expect(app.__omtShellBack()).toBe(true);
        expect(onEscape).toHaveBeenCalledTimes(1);
        expect(app.toggleSettings).not.toHaveBeenCalled();
    });

    it('a popup without onEscape still consumes (swallow-only dialogs)', () => {
        const app = makeApp({ top: { element: {}, onEscape: null } });
        expect(app.__omtShellBack()).toBe(true);
    });

    it('open Settings consumes the back by closing Settings (with the unsaved-changes confirm)', () => {
        const app = makeApp({ settingsActive: true });
        expect(app.__omtShellBack()).toBe(true);
        // No-arg close — toggleSettings(true) would SKIP the unsaved check
        // (codex review 2026-10-31).
        expect(app.toggleSettings).toHaveBeenCalledWith();
    });

    it('open Help consumes the back by closing Help', () => {
        const app = makeApp({ helpActive: true });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.closeHelp).toHaveBeenCalledTimes(1);
    });

    it('popups beat the settings view (same ordering as the ESC router)', () => {
        const app = makeApp({ top: { element: {}, onEscape: vi.fn() }, settingsActive: true });
        app.__omtShellBack();
        expect(app.toggleSettings).not.toHaveBeenCalled();
    });

    it('backs out of the peer detail before closing a narrow sidebar', () => {
        const app = makeApp({ tab: 'peers', sidebarOpen: true, narrow: true, peerView: 'session' });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.peerBackToRoster).toHaveBeenCalledTimes(1);
        expect(app.toggleSidebar).not.toHaveBeenCalled();
        expect(app.__omtShellBack()).toBe(true);
        expect(app.toggleSidebar).toHaveBeenCalledTimes(1);
        expect(app.__omtShellBack()).toBe(false);
    });

    it.each(['sessions', 'devices', 'peers'])('closes the open narrow %s sidebar', (tab) => {
        const app = makeApp({ tab, sidebarOpen: true, narrow: true });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.toggleSidebar).toHaveBeenCalledTimes(1);
    });

    it('returns to the peer roster on a wide layout and keeps the sidebar open', () => {
        const app = makeApp({ tab: 'peers', sidebarOpen: true, peerView: 'session' });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.peerBackToRoster).toHaveBeenCalledTimes(1);
        expect(app.__omtShellBack()).toBe(false);
        expect(app.toggleSidebar).not.toHaveBeenCalled();
    });

    it('does not route Back to a peer detail behind a hidden sidebar', () => {
        const app = makeApp({ tab: 'peers', sidebarOpen: true, sidebarVisible: false, narrow: true, peerView: 'session' });
        expect(app.__omtShellBack()).toBe(false);
        expect(app.peerBackToRoster).not.toHaveBeenCalled();
    });

    it('returns from the narrow Files page to the terminal after the sidebar closes', () => {
        const app = makeApp({ sidebarOpen: true, narrow: true, filesVisible: true });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.toggleSidebar).toHaveBeenCalledTimes(1);
        expect(app.switchView).not.toHaveBeenCalled();
        expect(app.__omtShellBack()).toBe(true);
        expect(app.switchView).toHaveBeenCalledWith('terminal');
    });

    it('returns from file preview/playback to the file list (forceList) before leaving Files', () => {
        const app = makeApp({ narrow: true, filesVisible: true, editingFile: '/home/u/vids/demo.mp4' });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.fileEditorBack).toHaveBeenCalledWith({ forceList: true });
        expect(app.switchView).not.toHaveBeenCalled();
        // Second Back now leaves the file list for the terminal.
        expect(app.__omtShellBack()).toBe(true);
        expect(app.switchView).toHaveBeenCalledWith('terminal');
    });

    it('exits file preview in a wide floating Files panel on Back without switching views', () => {
        const app = makeApp({ narrow: false, filesPanelOpen: true, editingFile: '/home/u/readme.md' });
        expect(app.__omtShellBack()).toBe(true);
        expect(app.fileEditorBack).toHaveBeenCalledWith({ forceList: true });
        expect(app.switchView).not.toHaveBeenCalled();
        expect(app.__omtShellBack()).toBe(false);
    });

    it('minimizes an open ephemeral shell on Back instead of exiting the app', () => {
        const app = makeApp();
        const minimize = vi.fn();
        app._ephemeralShell = { isOpen: () => true, minimize };
        expect(app.__omtShellBack()).toBe(true);
        expect(minimize).toHaveBeenCalledTimes(1);
    });

    it('a bare terminal answers false — the shell keeps its exit semantics', () => {
        const app = makeApp();
        expect(app.__omtShellBack()).toBe(false);
    });

    it('a throwing page answers false, never blocks the shell', () => {
        const app = makeApp();
        app._popupEscapeTopLive = vi.fn(() => { throw new Error('boom'); });
        expect(app.__omtShellBack()).toBe(false);
    });
});

describe('Android Back in workspace dialogs', () => {
    it('closes authorization without retrying or leaving the page', () => {
        const { app, document } = appDom('');
        const retry = vi.fn();
        app._showE2eAuthorizePubkeyModal('', {
            kind: 'authorized_keys_missing', pubkey: 'test-key', title: 'Authorize', body: 'Add key',
        }, retry);
        expect(makeHook(document).call(app)()).toBe(true);
        expect(document.querySelector('[data-e2e-authorize-pubkey-modal]')).toBeNull();
        expect(retry).not.toHaveBeenCalled();
        expect(app._popupEscapeTopLive()).toBeNull();
    });

    it('closes Accounts even during the profile lookup, without reconnecting', async () => {
        const { app, document } = appDom('');
        let finish;
        app._loadWorkspaceProfiles = () => new Promise(resolve => { finish = resolve; });
        app.fetchSessions = vi.fn();
        app._hostInvoke = vi.fn();
        const pending = app._openMobileProfiles();
        expect(makeHook(document).call(app)()).toBe(true);
        finish();
        await pending;
        expect(document.querySelector('[data-device-add-actions]')).toBeNull();
        expect(app.fetchSessions).not.toHaveBeenCalled();
        expect(app._hostInvoke).not.toHaveBeenCalled();
    });
});

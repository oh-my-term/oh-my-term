// @vitest-environment jsdom
// Empty Devices tab: the init hook defaults to the Devices tab on an empty
// device list, and renderDeviceList shows the first-run guide card whose CTA
// rides the existing open-add-client delegate. Method sources are spliced
// into a Harness class (same idiom as device_drag_drop.test.js) because the
// js/ modules are assemble-time class-body fragments, not ES modules.
//
// The init hook and fetchDevices are extracted from the REAL app.js /
// sessions.js sources (regex over the method bodies) so this regression
// fails if the production guard is deleted or the promise result is
// misread — a hand-written copy of the logic would not.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const devicesSource = readSource('js/devices.js');
const sidebarSource = readSource('js/sidebar.js');
const sessionsSource = readSource('js/sessions.js');
const appSource = readSource('js/app.js');

// Real production fragments (fail loudly if the source shape drifts).
function extractMethod(source, signature) {
    const start = source.indexOf(signature);
    if (start < 0) throw new Error(`source fragment not found: ${signature}`);
    // Method bodies in this codebase are indented by exactly 4 spaces and a
    // method ends at the next line that is exactly "    }".
    const end = source.indexOf('\n    }', start);
    if (end < 0) throw new Error(`fragment end not found: ${signature}`);
    return source.slice(start, end + 6);
}
const saveWorkspace = extractMethod(appSource, '_saveWorkspaceForReload() {');
const takeWorkspace = extractMethod(appSource, '_takeWorkspaceForReload() {');
const normalSessionMethods = [
    '_resumeWindowSession(target = this._pendingWindowSession) {',
    '_normalSessionStorageKey() {',
    '_rememberNormalSession(sid) {',
    '_restoreRememberedNormalSession(normalSessionKey) {',
].map(signature => extractMethod(appSource, signature)).join('\n');
const fetchDevicesSource = extractMethod(sessionsSource, 'async fetchDevices(connectedOnly)');
// Extract both the promise chain and the local state it closes over.
const hookStart = appSource.indexOf('Promise.all([startupSessions, this.fetchDevices(false), startupRestore])');
if (hookStart < 0) throw new Error('startup hook not found in app.js');
const hookPrelude = appSource.lastIndexOf('this.initNavDropdownClickAway();', hookStart);
if (hookPrelude < 0) throw new Error('startup hook prelude not found in app.js');
const startupHookPrelude = appSource.slice(appSource.indexOf('\n', hookPrelude) + 1, hookStart);
const hookEnd = appSource.indexOf('.finally', hookStart);
const hookTail = appSource.indexOf('});', hookEnd);
const startupHookSource = appSource.slice(hookStart, hookTail + 3);
if (!startupHookSource.includes('devicesOk === true')) {
    throw new Error('startup hook lost its failure-vs-empty guard');
}

const GUIDE = {
    title: 'No devices yet',
    body: 'Add your first machine: generate an install command below and run it on the target machine. It will register itself and appear here automatically.',
    cta: 'Add device',
};

function loadApp({ apiImpl } = {}) {
    const src = `
        class Harness {
            constructor() {
                this.allDevices = [{ id: 'stale', connected: false }];
                this.devices = [];
                this.sessions = [];
                this._activeTab = 'sessions';
                this._p2p = null;
                this._prefSyncTimers = {};
            }
            escHtml(s) {
                return String(s).replace(/[&<>"']/g, (c) => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
                }[c]));
            }
            escAttr(s) { return this.escHtml(s); }
            api = ${apiImpl ? apiImpl : 'async () => ({ devices: [] })'};
            _deviceT(key) {
                const DICT = {
                    devices_empty: 'No devices registered',
                    devices_empty_guide_title: ${JSON.stringify(GUIDE.title)},
                    devices_empty_guide_body: ${JSON.stringify(GUIDE.body)},
                    devices_empty_guide_cta: ${JSON.stringify(GUIDE.cta)},
                };
                return DICT[key] ?? key;
            }
            _emitCdpEvent() {}
            fetchSessions = async () => true;
            _splitLayoutKey() { return this._accountScope || 'test-account'; }
            connectTerminal(id) { this.currentSessionId = id; }
            ${saveWorkspace}
            ${takeWorkspace}
            ${normalSessionMethods}
            openAddClient = async () => {};
            _deviceUiPrefs() { return { deviceGroups: {}, groupOrder: [], collapsed: {} }; }
            _deviceP2pLiveIds() { return new Set(); }
            getP2pDisabledDevices() { return new Set(); }
            _seedDeviceSignedNames = async () => {};
            _hideStartupLoading() {}
            _consumeSessionDeepLink() {}
            ${fetchDevicesSource}
            ${devicesSource}
            ${sidebarSource}
            // The REAL startup chain, extracted verbatim from app.js init.
            // A return here makes awaiting runStartupHook cover the chain.
            runStartupHook() {
                ${startupHookPrelude}
                return ${startupHookSource}
            }
        }
        return new Harness();
    `;
    return new Function(src)();
}

const SIDEBAR_DOM = `
    <div id="terminalView"></div>
    <button id="tabSessions" class="header-btn tab-active"></button>
    <button id="tabDevices" class="header-btn"></button>
    <button id="tabPeers" class="header-btn"></button>
    <div id="deviceList"></div>
    <div id="sessionList"></div>
    <div id="sessionsPanel"></div>
    <div id="devicesPanel"></div>
    <div id="peersPanel"></div>
    <input id="deviceSearchInput">
`;

describe('empty Devices tab guide', () => {
    let app;
    beforeEach(() => {
        document.body.innerHTML = SIDEBAR_DOM;
        app = loadApp();
        app.openAddClient = vi.fn();
    });

    it('empty device list renders the guide card with title, body and CTA', () => {
        app.allDevices = [];
        app.renderDeviceList();
        const card = document.querySelector('.device-empty-guide');
        expect(card).toBeTruthy();
        expect(card.textContent).toContain(GUIDE.title);
        expect(card.textContent).toContain('Add your first machine');
        const cta = card.querySelector('.device-empty-guide-cta');
        expect(cta).toBeTruthy();
        expect(cta.getAttribute('data-act')).toBe('open-add-client');
        expect(cta.textContent).toContain(GUIDE.cta);
    });

    it('guide CTA rides the document-level delegate to openAddClient', () => {
        app.allDevices = [];
        app.renderDeviceList();
        // Reproduce the app.js document listener (closest('[data-act]') →
        // action map) so the injection + delegation contract is exercised
        // for real, not just attribute-checked.
        const actions = { 'open-add-client': (el) => app.openAddClient(el) };
        document.addEventListener('click', (e) => {
            const el = e.target.closest('[data-act]');
            if (el && actions[el.getAttribute('data-act')]) actions[el.getAttribute('data-act')](el);
        });
        document.querySelector('.device-empty-guide-cta').click();
        expect(app.openAddClient).toHaveBeenCalledTimes(1);
    });

    it('CTA keeps keyboard focus across 5s-poll re-renders', () => {
        app.allDevices = [];
        app.renderDeviceList();
        const cta = document.querySelector('.device-empty-guide-cta');
        cta.focus();
        app.renderDeviceList();
        app.renderDeviceList();
        expect(document.querySelector('.device-empty-guide')).toBe(cta.closest('.device-empty-guide'));
        expect(document.activeElement).toBe(cta);
    });

    it('escapes hostile i18n values — no raw HTML from the dictionary', () => {
        const orig = app._deviceT.bind(app);
        app._deviceT = (key) => key === 'devices_empty_guide_title'
            ? '<img src=x onerror=alert(1)>' : orig(key);
        app.allDevices = [];
        app.renderDeviceList();
        expect(document.querySelector('.device-empty-guide img')).toBeNull();
        expect(document.querySelector('.device-empty-guide-title').textContent)
            .toContain('<img');
    });

    it('devices present renders no guide card', () => {
        app.allDevices = [{ id: 'd1', connected: true }];
        app.renderDeviceList();
        expect(document.querySelector('.device-empty-guide')).toBeNull();
    });

    it('empty guide card survives 5s-poll re-renders (node identity kept)', () => {
        app.allDevices = [];
        app.renderDeviceList();
        const first = document.querySelector('.device-empty-guide');
        app.renderDeviceList();
        app.renderDeviceList();
        expect(document.querySelector('.device-empty-guide')).toBe(first);
    });

    it('language switch updates the card via data-i18n and keeps the CTA + prefix', () => {
        app.allDevices = [];
        app.renderDeviceList();
        // _applyI18n contract (i18n.js): [data-i18n] gets textContent from the
        // dictionary. Simulate a switch to the zh values.
        const zh = {
            devices_empty_guide_title: '还没有设备',
            devices_empty_guide_body: '添加你的第一台机器。',
            devices_empty_guide_cta: '添加设备',
        };
        document.querySelectorAll('[data-i18n]').forEach((el) => {
            const key = el.getAttribute('data-i18n');
            if (zh[key] != null) el.textContent = zh[key];
        });
        const card = document.querySelector('.device-empty-guide');
        expect(card.querySelector('.device-empty-guide-title').textContent).toBe(zh.devices_empty_guide_title);
        const cta = card.querySelector('.device-empty-guide-cta');
        expect(cta.textContent).toContain('+');
        expect(cta.textContent).toContain(zh.devices_empty_guide_cta);
    });
});

describe('init startup hook (REAL app.js chain via extracted source)', () => {
    beforeEach(() => {
        document.body.innerHTML = SIDEBAR_DOM;
    });

    it('restores a mobile Normal View session immediately after a cold launch', async () => {
        const old = loadApp();
        old._shellInfo = { mobile_shell: true };
        old._accountScope = 'mobile-cold';
        old._rememberNormalSession('s1');
        expect(old._takeWorkspaceForReload()).toBeNull();
        const app = loadApp();
        app._shellInfo = old._shellInfo;
        app._accountScope = old._accountScope;
        app.sessions = [{ id: 's1' }];
        await app.runStartupHook();
        expect(app.currentSessionId).toBe('s1');
    });

    it('waits for a successful session list after a cold launch and respects account switches', async () => {
        const app = loadApp();
        app._shellInfo = { mobile_shell: true };
        app._accountScope = 'mobile-retry';
        app._rememberNormalSession('s1');
        app.fetchSessions = async () => false;
        await app.runStartupHook();
        const key = app._pendingNormalSessionKey;
        expect(key).toBe(app._normalSessionStorageKey());
        app.sessions = [{ id: 's1' }];
        app._accountScope = 'other-account';
        app._restoreRememberedNormalSession(key);
        expect(app.currentSessionId).toBeUndefined();
        expect(app._pendingNormalSessionKey).toBeNull();
        app._accountScope = 'mobile-retry';
        app._restoreRememberedNormalSession(key);
        expect(app.currentSessionId).toBe('s1');
    });

    it('keeps the last Mac session through a partial first catalog', async () => {
        window.__OMT_NORMAL_WINDOW__ = 'main';
        try {
            const app = loadApp();
            app._accountScope = 'partial-mac';
            app._shellInfo = { desktop_shell: true };
            app._rememberNormalSession('late');
            app.sessions = [{ id: 'other' }];
            await app.runStartupHook();
            expect(app.currentSessionId).toBeUndefined();
            app.sessions.push({ id: 'late' });
            app._resumeWindowSession();
            expect(app.currentSessionId).toBe('late');
        } finally {
            delete window.__OMT_NORMAL_WINDOW__;
        }
    });

    it('restores a reopened Mac Normal View without reusing that session for a new window', async () => {
        const url = window.location.href;
        window.__OMT_NORMAL_WINDOW__ = 'terminal-2';
        try {
            const old = loadApp();
            old._accountScope = 'mac-reopen';
            old._rememberNormalSession('s1');
            const app = loadApp();
            app._accountScope = old._accountScope;
            app._shellInfo = { desktop_shell: true };
            app.sessions = [{ id: 's1' }];
            await app.runStartupHook();
            expect(app.currentSessionId).toBeUndefined();
            window.history.replaceState(null, '', '?restoreNormal=1');
            app._splitRestoreOnLogin = vi.fn();
            await app.runStartupHook();
            expect(app.currentSessionId).toBe('s1');
            expect(app._splitRestoreOnLogin).not.toHaveBeenCalled();
        } finally {
            delete window.__OMT_NORMAL_WINDOW__;
            window.history.replaceState(null, '', url);
        }
    });

    it('restores the same account’s remembered session after the new list loads', async () => {
        const old = loadApp();
        old.currentSessionId = 's1';
        old._saveWorkspaceForReload();
        const app = loadApp({ apiImpl: 'async () => ({ devices: [{ id: "d1" }] })' });
        app.sessions = [{ id: 's1' }];
        await app.runStartupHook();
        expect(app.currentSessionId).toBe('s1');
        expect(app._takeWorkspaceForReload()).toBeNull();
    });

    it('ignores another account’s remembered session', async () => {
        const old = loadApp();
        old.currentSessionId = 's1';
        old._saveWorkspaceForReload();
        const app = loadApp();
        app._accountScope = 'other-account';
        app.sessions = [{ id: 's1' }];
        await app.runStartupHook();
        expect(app.currentSessionId).toBeUndefined();
    });

    it('success + empty list: seeds allDevices, renders card, switches to Devices', async () => {
        const app = loadApp({ apiImpl: 'async () => ({ devices: [] })' });
        expect(app.allDevices.length).toBe(1); // stale seed proves the reset below
        await app.runStartupHook();
        expect(app.allDevices).toEqual([]);
        expect(app._activeTab).toBe('devices');
        expect(document.getElementById('tabDevices').classList.contains('tab-active')).toBe(true);
        expect(document.getElementById('sessionsPanel').style.display).toBe('none');
        expect(document.querySelector('.device-empty-guide')).toBeTruthy();
    });

    it('failed fetch: keeps Sessions default — no switch, no card, stale list kept', async () => {
        const app = loadApp({ apiImpl: 'async () => { throw new Error("503"); }' });
        await app.runStartupHook();
        expect(app._activeTab).toBe('sessions');
        expect(document.getElementById('tabSessions').classList.contains('tab-active')).toBe(true);
        expect(document.querySelector('.device-empty-guide')).toBeNull();
        expect(app.allDevices.length).toBe(1); // untouched stale seed
    });

    it('success + non-empty list (all offline): Sessions default kept, no card', async () => {
        const app = loadApp({ apiImpl: 'async () => ({ devices: [{ id: "d1", connected: false }] })' });
        await app.runStartupHook();
        expect(app._activeTab).toBe('sessions');
        expect(document.querySelector('.device-empty-guide')).toBeNull();
        expect(app.allDevices.length).toBe(1); // untouched stale seed (not the fetch result)
    });
});

// iOS long-press click suppression: iOS WebKit synthesizes a click when the
// finger lifts after the long-press that opened a context menu (Chromium
// cancels the tap once contextmenu fires — that's why this is iOS-only).
// The synthetic click used to dismiss the menu (capture click-away) AND fire
// the row's tap action (connectTerminal collapses the mobile sidebar), making
// the menu unusable. The fix: long-press openers arm _longPressClickPending;
// a capture-phase click interceptor eats exactly that one click, and any new
// touchstart disarms first so real taps always pass.
//
// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const appSource = readSource('js/app.js');
const sessionsSrc = readSource('js/sessions.js');
const devicesSrc = readSource('js/devices.js');
const osIconsSrc = readSource('js/os_icons.js');

// --- Delegation-level harness (app.js only) — modeled on
// csp_data_act_dispatch.test.js; one instance per file because
// _installDataActDelegation attaches document-level listeners that jsdom
// keeps across body resets.
function loadAppHarness() {
    const src = `
        class StallDetector { constructor(opts) {} subscribe() {} }
        class Harness {
            connectTerminal(...args) { this.calls.push(['connectTerminal', ...args]); }
            _dataActSessions() {
                return { click: { 'session-item': (...a) => this.calls.push(['session-item', ...a]) } };
            }
            _dataActDevices() {
                return { click: { 'device-item': (...a) => this.calls.push(['device-item', ...a]) } };
            }
            ${appSource}
        }
        const app = new Harness();
        app.calls = [];
        app._i18n = null;
        for (const m of ['_dataActFiles', '_dataActDialog', '_dataActSoftKeyboard', '_dataActSettings']) {
            if (typeof app[m] !== 'function') app[m] = () => ({});
        }
        return app;
    `;
    return new Function(src)();
}

const app = loadAppHarness();
app._installDataActDelegation();

// Models the dynamic capture click-away that showContextMenu registers AFTER
// the delegation listeners — stopImmediatePropagation must reach it.
let clickAwayFired = false;
const clickAway = () => { clickAwayFired = true; };
document.addEventListener('click', clickAway, true);

beforeEach(() => {
    document.body.innerHTML = '';
    app.calls.length = 0;
    app._longPressClickPending = false;
    clickAwayFired = false;
});

afterEach(() => {
    vi.useRealTimers();
});

function clickRow(dataAct) {
    const row = document.createElement('div');
    row.setAttribute('data-act', dataAct);
    document.body.appendChild(row);
    row.dispatchEvent(new window.MouseEvent('click', { bubbles: true }));
}

describe('delegation swallows the synthetic post-long-press click', () => {
    it('armed flag: row click handler and later capture click-away are skipped', () => {
        app._longPressClickPending = true;
        clickRow('session-item');
        expect(app.calls).toEqual([]);
        expect(clickAwayFired).toBe(false);
        // One-shot: the flag is consumed.
        expect(app._longPressClickPending).toBe(false);
    });

    it('unarmed click passes through to the row handler and the click-away', () => {
        clickRow('session-item');
        expect(app.calls.some((c) => c[0] === 'session-item')).toBe(true);
        expect(clickAwayFired).toBe(true);
    });

    it('a touchstart disarms a stale flag so the next real tap connects', () => {
        // Finger never produced the synthetic click (e.g. the system callout
        // cancelled the touch): the flag would linger armed.
        app._longPressClickPending = true;
        document.dispatchEvent(new window.Event('touchstart', { bubbles: true }));
        clickRow('session-item');
        expect(app.calls.some((c) => c[0] === 'session-item')).toBe(true);
    });

    it('suppression applies to device rows too', () => {
        app._longPressClickPending = true;
        clickRow('device-item');
        expect(app.calls).toEqual([]);
    });
});

// --- Long-press opener harnesses: the timers must arm the flag when the
// menu opens from a touch hold. The desktop right-click path never goes
// through them, so it stays unarmed by construction.

function touchEventOn(target) {
    const event = new window.Event('touchstart', { bubbles: true });
    Object.defineProperty(event, 'touches', { value: [{ clientX: 10, clientY: 10 }] });
    Object.defineProperty(event, 'target', { value: target });
    return event;
}

function loadSessionsHarness() {
    const src = `
        class Harness {
            constructor() {
                this.sessions = [];
                this.terminals = {};
                this.contextSessionId = null;
                this._longPressTimer = null;
                this._longPressClickPending = false;
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            _sessionTHtml(key) { return key; }
            hideContextMenu = () => {};
            ${sessionsSrc}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('session row long-press arms the suppression', () => {
    let app2;

    beforeEach(() => {
        document.body.innerHTML = '<div id="contextMenu"></div>'
            + '<div id="moveGroupMenu"></div><div id="groupContextMenu"></div>';
        app2 = loadSessionsHarness();
        vi.useFakeTimers();
    });

    it('the 500ms timer arms the flag alongside showContextMenu', () => {
        const row = document.createElement('div');
        row.innerHTML = '<span class="label">s1</span>';
        document.body.appendChild(row);
        app2._startLongPress(touchEventOn(row.querySelector('.label')), 's1');
        vi.advanceTimersByTime(600);
        expect(app2._longPressClickPending).toBe(true);
        expect(document.getElementById('contextMenu').style.display).toBe('block');
    });

    it('a cancelled hold (touchmove cancel) does not arm anything', () => {
        const row = document.createElement('div');
        document.body.appendChild(row);
        app2._startLongPress(touchEventOn(row), 's1');
        app2._cancelLongPress();
        vi.advanceTimersByTime(600);
        expect(app2._longPressClickPending).toBe(false);
        expect(document.getElementById('contextMenu').style.display).not.toBe('block');
    });
});

// --- Device row long-press (harness mirrors device_context_menu.test.js).
function loadDevicesHarness() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this.allDevices = [];
                this.sessions = [];
                this._p2p = null;
                this._prefSyncTimers = {};
                this._deviceLongPressTimer = null;
                this._longPressClickPending = false;
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            api = async () => ({ ok: true });
            showMessage = vi.fn(async () => {});
            showConfirm = vi.fn(async () => true);
            showPrompt = vi.fn(async () => 'renamed');
            hideContextMenu = () => {};
            // devices.js hides its context menu through the shared menu-anchor
            // helpers (group-bar batch); this harness never reaches them.
            _setMenuAnchor() {}
            _clearMenuAnchor() {}
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function('vi', harnessSrc)(vi);
}

const dev = (id) => ({
    id,
    name: id,
    status: 'active',
    connected: false,
    client_version: '3.7.0',
    client_os: 'linux',
    registered_ip: '10.0.0.1',
    created_at: '2026-09-01T00:00:00Z',
    last_seen_at: '2026-09-08T00:00:00Z',
});

describe('device row long-press arms the suppression', () => {
    let app3;

    beforeEach(() => {
        document.body.innerHTML = '<div id="deviceList"></div><div id="deviceContextMenu"></div>'
            + '<div id="deviceMoveGroupMenu"></div><div id="deviceGroupContextMenu"></div>';
        const src = osIconsSrc.replace(/^export /gm, '');
        new Function(`${src}; window.__omtOsIcons = { omtOsKind, omtOsIconSvg };`)();
        app3 = loadDevicesHarness();
        app3.allDevices = [dev('dev-1')];
        vi.useFakeTimers();
    });

    it('the 500ms timer arms the flag alongside showDeviceContextMenu', () => {
        const row = document.createElement('div');
        document.body.appendChild(row);
        app3._startDeviceLongPress(touchEventOn(row), 'dev-1');
        vi.advanceTimersByTime(600);
        expect(app3._longPressClickPending).toBe(true);
        expect(document.getElementById('deviceContextMenu').style.display).toBe('block');
    });
});

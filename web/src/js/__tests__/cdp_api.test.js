import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const appSource = readSource('js/app.js');

// Extract a class method from source by name.
// Handles default parameter values like `data = {}` by first skipping
// past the parameter list (matching parentheses) before counting braces
// for the function body.
function extractMethod(source, methodName) {
    // Find "    methodName(" at the start of a line (4-space indent = class method)
    const startPattern = new RegExp(`^    ${methodName}\\(`, 'm');
    const match = startPattern.exec(source);
    if (!match) throw new Error(`Method ${methodName} not found in source`);

    // First, skip past the parameter list by matching parentheses
    let parenCount = 0;
    let i = match.index;
    // Advance to the opening '('
    while (i < source.length && source[i] !== '(') i++;
    // Now match parentheses
    while (i < source.length) {
        if (source[i] === '(') parenCount++;
        if (source[i] === ')') parenCount--;
        i++;
        if (parenCount === 0) break;
    }
    // Now skip whitespace to find the opening '{' of the function body
    while (i < source.length && source[i] !== '{') i++;

    // Now count braces for the function body
    let braceCount = 0;
    while (i < source.length) {
        if (source[i] === '{') braceCount++;
        if (source[i] === '}') braceCount--;
        if (braceCount === 0) {
            return source.slice(match.index, i + 1);
        }
        i++;
    }
    throw new Error(`Could not find end of method ${methodName}`);
}

// Build callable functions from the extracted methods
function buildInitCdpApi(context) {
    const methodSrc = extractMethod(appSource, '_initCdpApi');
    // Convert class method to standalone function: replace "    _initCdpApi(" with "function _initCdpApi("
    const fnSrc = methodSrc.replace(/^\s*_initCdpApi\(/, 'function _initCdpApi(');
    const fn = new Function('window', 'self', fnSrc + '\n_initCdpApi.call(self);');
    fn(context.window, context.self);
}

function buildEmitCdpEvent(context) {
    const methodSrc = extractMethod(appSource, '_emitCdpEvent');
    const fnSrc = methodSrc.replace(/^\s*_emitCdpEvent\(/, 'function _emitCdpEvent(');
    // Build function once, reuse for each call
    const fn = new Function('window', fnSrc + '\nreturn _emitCdpEvent;');
    const emitFn = fn(context.window);
    return function(name, data) {
        emitFn(name, data);
    };
}

describe('CDP API', () => {
    let fakeWindow;
    let fakeApp;
    let emitCdpEvent;

    beforeEach(() => {
        vi.useFakeTimers();
        fakeWindow = {};
        fakeApp = {
            _activeTab: 'sessions',
            currentSessionId: null,
            terminals: {},
            sessions: [],
            _ready: false,
        };
        // Initialize the CDP API
        buildInitCdpApi({ window: fakeWindow, self: fakeApp });
        emitCdpEvent = buildEmitCdpEvent({ window: fakeWindow });
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('state() returns expected shape with correct values', () => {
        const cdp = fakeWindow.__omt_cdp;
        fakeApp._activeTab = 'devices';
        fakeApp.currentSessionId = 'sess-1';
        fakeApp.sessions = [
            { id: 'sess-1', name: 'Test', status: 'running' },
            { id: 'sess-2', name: 'Other', status: 'stopped' },
        ];
        fakeApp.terminals = {
            'sess-1': { ws: { readyState: 1 } },
        };
        fakeApp._ready = true;

        const state = cdp.state();
        expect(state.activeTab).toBe('devices');
        expect(state.currentSessionId).toBe('sess-1');
        expect(state.sessions).toHaveLength(2);
        expect(state.sessions[0]).toEqual({
            id: 'sess-1', name: 'Test', status: 'running', hasTerminal: true,
        });
        expect(state.sessions[1]).toEqual({
            id: 'sess-2', name: 'Other', status: 'stopped', hasTerminal: false,
        });
        expect(state.wsConnected).toBe(true);
        expect(state.ready).toBe(true);
    });

    it('_emitCdpEvent populates events array with {name, data, timestamp}', () => {
        const cdp = fakeWindow.__omt_cdp;
        const before = Date.now();
        emitCdpEvent('test-event', { foo: 'bar' });
        const after = Date.now();

        expect(cdp.events).toHaveLength(1);
        const evt = cdp.events[0];
        expect(evt.name).toBe('test-event');
        expect(evt.data).toEqual({ foo: 'bar' });
        expect(evt.timestamp).toBeGreaterThanOrEqual(before);
        expect(evt.timestamp).toBeLessThanOrEqual(after);
    });

    it('waitForEvent resolves on matching event', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const promise = cdp.waitForEvent('ready', 5000);

        // Emit the event
        emitCdpEvent('ready', { status: 'ok' });

        const result = await promise;
        expect(result).toEqual({ status: 'ok' });
    });

    it('waitForEvent rejects on timeout', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const promise = cdp.waitForEvent('never-emitted', 100);

        vi.advanceTimersByTime(101);

        await expect(promise).rejects.toThrow('timeout');
    });

    it('events array caps at 1000 entries', () => {
        const cdp = fakeWindow.__omt_cdp;
        for (let i = 0; i < 1005; i++) {
            emitCdpEvent('bulk', { i });
        }
        expect(cdp.events.length).toBe(1000);
        // The first entry should be the 6th event (0-indexed: i=5)
        expect(cdp.events[0].data.i).toBe(5);
        // The last entry should be i=1004
        expect(cdp.events[999].data.i).toBe(1004);
    });

});

// --- Modal CDP Hook Tests ---

const utilsSource = readSource('js/utils.js');

// Minimal DOM element stub
function createFakeElement() {
    const children = {};
    const listeners = {};
    const el = {
        className: '',
        style: {},
        innerHTML: '',
        value: '',
        _removed: false,
        remove() { el._removed = true; },
        appendChild(child) {},
        querySelector(sel) {
            // Return a stub element for each selector, cached by id
            if (!children[sel]) children[sel] = createFakeElement();
            return children[sel];
        },
        addEventListener(name, fn) {
            if (!listeners[name]) listeners[name] = [];
            listeners[name].push(fn);
        },
        _trigger(name, event) {
            if (listeners[name]) {
                for (const fn of listeners[name]) fn(event);
            }
        },
        set onclick(fn) { el._onclick = fn; },
        get onclick() { return el._onclick; },
        focus() {},
    };
    return el;
}

function createModalApp(fakeWindow) {
    // Build _emitCdpEvent bound to our fakeWindow
    const emitFn = buildEmitCdpEvent({ window: fakeWindow });

    const app = {
        escHtml(s) { return s == null ? '' : String(s); },
        escAttr(s) { return s == null ? '' : String(s); },
        _emitCdpEvent: emitFn,
    };

    // Build each modal method from utils.js source and bind to app
    for (const methodName of ['showMessage', 'showConfirm', 'showPrompt']) {
        const methodSrc = extractMethod(utilsSource, methodName);
        // The method body references `window` and `document` — we inject them
        const fnSrc = methodSrc.replace(new RegExp(`^\\s*${methodName}\\(`), `function ${methodName}(`);
        const factory = new Function('window', 'document', fnSrc + `\nreturn ${methodName};`);
        const fn = factory(fakeWindow, fakeWindow.document);
        app[methodName] = function(...args) { return fn.apply(app, args); };
    }

    return app;
}

describe('CDP Modal Hooks', () => {
    let fakeWindow;
    let fakeApp;
    let modalApp;

    beforeEach(() => {
        vi.useFakeTimers();
        fakeWindow = {
            document: {
                createElement() { return createFakeElement(); },
                body: { appendChild() {} },
            },
        };
        fakeApp = {
            _activeTab: 'sessions',
            currentSessionId: null,
            terminals: {},
            sessions: [],
            _ready: false,
        };
        // Initialize the CDP API on fakeWindow
        buildInitCdpApi({ window: fakeWindow, self: fakeApp });
        // Build the modal app with methods from utils.js
        modalApp = createModalApp(fakeWindow);
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('showConfirm respond(true) resolves true', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const promise = modalApp.showConfirm('Delete?', 'Are you sure?');

        expect(cdp.pending).not.toBeNull();
        expect(cdp.pending.type).toBe('confirm');

        cdp.respond(true);
        const result = await promise;
        expect(result).toBe(true);
    });

    it('showPrompt respond(null) resolves null (cancel)', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const promise = modalApp.showPrompt('Name', 'Enter name');

        cdp.respond(null);
        const result = await promise;
        expect(result).toBeNull();
    });

    it('waitForModal resolves when new modal appears', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const waiterPromise = cdp.waitForModal(5000);

        // Modal shown after waiter is registered
        modalApp.showMessage('Later', 'Appearing now');

        const descriptor = await waiterPromise;
        expect(descriptor.type).toBe('message');
        expect(descriptor.title).toBe('Later');

        // Clean up
        cdp._dismiss(undefined);
    });

    it('waitForModal rejects on timeout', async () => {
        const cdp = fakeWindow.__omt_cdp;
        const promise = cdp.waitForModal(100);

        vi.advanceTimersByTime(101);

        await expect(promise).rejects.toThrow('timeout');
    });

    it('concurrent modals queue — second becomes pending after first dismissed', async () => {
        const cdp = fakeWindow.__omt_cdp;

        // Show first modal
        const p1 = modalApp.showMessage('First', 'msg1');
        expect(cdp.pending.title).toBe('First');
        expect(cdp._modalQueue).toHaveLength(0);

        // Show second modal — should be queued since first is pending
        const p2 = modalApp.showConfirm('Second', 'msg2');
        expect(cdp.pending.title).toBe('First'); // still first
        expect(cdp._modalQueue).toHaveLength(1);

        // Dismiss first modal — second should become pending
        cdp.respond(undefined);
        await p1;

        expect(cdp.pending).not.toBeNull();
        expect(cdp.pending.title).toBe('Second');
        expect(cdp.pending.type).toBe('confirm');
        expect(cdp._modalQueue).toHaveLength(0);

        // Dismiss second
        cdp.respond(true);
        await p2;
        expect(cdp.pending).toBeNull();
    });

    it('modal_shown and modal_dismissed events are emitted', async () => {
        const cdp = fakeWindow.__omt_cdp;

        const shownPromise = cdp.waitForEvent('modal_shown', 5000);
        modalApp.showMessage('Evt', 'event test');

        const shownData = await shownPromise;
        expect(shownData.type).toBe('message');
        expect(shownData.title).toBe('Evt');

        const dismissedPromise = cdp.waitForEvent('modal_dismissed', 5000);
        cdp.respond(undefined);

        const dismissedData = await dismissedPromise;
        expect(dismissedData.type).toBe('message');
        expect(dismissedData.title).toBe('Evt');
    });
});

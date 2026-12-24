// Where Osan lives, and chats held by another window. Real harnesses and storage; the provider is a
// double each test drives by hand.
import 'fake-indexeddb/auto';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from '../helpers/source.js';
import { JSDOM } from 'jsdom';
import * as storeMod from '../../agent/store.js';
import * as providerMod from '../../agent/provider.js';
import * as coreMod from '../../agent/core.js';
import * as toolsMod from '../../agent/tools.js';
import * as permMod from '../../agent/perm.js';
import * as workspaceMod from '../../agent/workspace.js';
import * as mcpMod from '../../agent/mcp.js';
import * as markdownMod from '../../agent/markdown.js';

const panelSource = readSource('js/agent_panel.js');
const PanelApp = new Function(`
  class PanelApp {
    constructor() { this._shellInfo = null; this.sessions = []; this.devices = []; }
    t(key, vars) { return key + Object.entries(vars || {}).map(([k, v]) => ' ' + k + '=' + v).join(''); }
    isNarrowViewport() { return false; }
    openSettingsTab() {}
    ${panelSource}
  }
  return PanelApp;`)();

function fakeLocks() {
    const held = new Set();
    return {
        held,
        request: async (name, options, callback) => {
            if (held.has(name)) return callback(null);
            held.add(name);
            try { return await callback({ name }); } finally { held.delete(name); }
        },
    };
}

let locks;
let requests;

function makeApp() {
    const dom = new JSDOM('<!doctype html><div id="terminalView"><div id="mainArea"><div id="agentView"></div></div></div>'
        + '<button id="viewTabAgent"></button>', { url: 'https://example.com' });
    for (const key of ['window', 'document', 'localStorage', 'sessionStorage', 'Event', 'File', 'Blob', 'FileReader', 'location']) {
        globalThis[key] = key === 'window' ? dom.window : dom.window[key];
    }
    locks = fakeLocks();
    Object.defineProperty(globalThis, 'navigator', { value: { locks }, configurable: true, writable: true });
    globalThis.__omtI18n = { omtModuleT: (inst, key, vars) => inst.t(key, vars) };
    requests = [];
    const provider = { ...providerMod, streamCompletion: (opts) => new Promise((resolve, reject) => {
        // Titles are asked for on the side; they are not part of a turn.
        if (!opts.tools || !opts.tools.length) { resolve({ blocks: [{ type: 'text', text: 'Title' }] }); return; }
        opts.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
        const last = opts.messages[opts.messages.length - 1];
        requests.push({ opts, resolve, reject, text: last.blocks.map((b) => b.text || b.content).join(' ') });
    }) };
    Object.assign(dom.window, {
        __omtAgentStore: storeMod, __omtAgentProvider: provider, __omtAgentCore: coreMod, __omtAgentTools: toolsMod,
        __omtAgentPerm: permMod, __omtAgentWorkspace: workspaceMod, __omtAgentMcp: mcpMod, __omtAgentMarkdown: markdownMod,
    });
    storeMod.saveProfiles(localStorage, [storeMod.normalizeProfile({
        id: 'p', name: 'P', base_url: 'https://a.example.com/v1', model: 'm',
    })]);
    const app = new PanelApp();
    app.showMessageGuard = vi.fn();
    app.showTermToast = vi.fn();
    app._agentEnsureInited();
    return app;
}

const settle = async (n = 30) => { for (let i = 0; i < n; i += 1) await new Promise((r) => setTimeout(r, 0)); };
const say = (text) => ({ blocks: [{ type: 'text', text }] });
const use = (name, input, id = 'c1') => ({ blocks: [{ type: 'tool_use', id, name, input }] });
const request = (text) => requests.find((r) => r.text.includes(text));

async function send(app, text) {
    document.getElementById('agentInput').value = text;
    await app._agentSend();
    await settle();
}

function channelFor(app) {
    const posted = [];
    app._agentChannel = { postMessage: (m) => posted.push(m) };
    app._agentWindowId = 'me';
    localStorage.setItem('omt_agent_enabled', '1');
    return posted;
}
const visit = (search) => window.history.replaceState(null, '', search);

async function finishedChat(app, text) {
    await send(app, text);
    await settle();
    request(text).resolve(say('answer'));
    await settle();
    return app._agentState.sessionId;
}

describe('placement preference', () => {
    it('defaults to the page in browsers and to the window in shells that have one', () => {
        const app = makeApp();
        expect(app._agentPlacement()).toBe('page');
        localStorage.setItem('omt_agent_dock', '1');
        expect(app._agentPlacement()).toBe('dock');
        app._shellInfo = { desktop_shell: true, agent_window: true };
        expect(app._agentPlacement()).toBe('window');
        // An older shell without that window, and a phone.
        app._shellInfo = { desktop_shell: true };
        localStorage.setItem('omt_agent_placement', 'window');
        expect(app._agentPlacement()).toBe('page');
        app._shellInfo = { mobile_shell: true };
        expect(app._agentPlacement()).toBe('page');
    });

    it('opens one named browser window and reuses it without reloading it', async () => {
        const app = makeApp();
        const own = { closed: false, focus: vi.fn(), location: { search: '', replace: vi.fn() } };
        window.open = vi.fn(() => own);
        await app._agentSetPlacement('window');
        expect(own.location.replace).toHaveBeenCalledWith('https://example.com/?agent=1');
        expect(localStorage.getItem('omt_agent_placement')).toBe('window');
        expect(app._agentOpenPreferredWindow()).toBe(true);
        expect(window.open).toHaveBeenCalledTimes(1);
        // After a reload of this page the window is found by name.
        app._agentOwnWindowRef = null;
        own.location.search = '?agent=1';
        expect(app._agentOpenPreferredWindow()).toBe(true);
        expect(own.location.replace).toHaveBeenCalledTimes(1);
    });

    it('stays where it is, and says why, when the browser blocks the window', async () => {
        const app = makeApp();
        window.open = vi.fn(() => null);
        await app._agentSetPlacement('window');
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_window_blocked');
        expect(app._agentPlacement()).toBe('page');
    });

    it('hands the idle chat to the window and keeps a working one', async () => {
        const app = makeApp();
        const posted = channelFor(app);
        window.open = () => ({ closed: false, focus() {}, location: { search: '?agent=1' } });
        const id = await finishedChat(app, 'first');
        app._agentOpenOwnWindow();
        await settle();
        expect(posted).toContainEqual({ type: 'open', to: 'window', chatId: id, from: 'me' });
        expect(locks.held.has('omt-agent-session-' + id)).toBe(false);
        await app._agentNewSession();
        await send(app, 'second');
        await settle();
        const busy = app._agentState.sessionId;
        app._agentOpenOwnWindow();
        await settle();
        expect(app._agentState.sessionId).toBe(busy);
        expect(locks.held.has('omt-agent-session-' + busy)).toBe(true);
    });
});

describe('moving back to a page', () => {
    it('refuses while a chat is working and when no page answers', async () => {
        const app = makeApp();
        channelFor(app);
        visit('/?agent=1');
        window.close = vi.fn();
        await app._agentSetPlacement('dock');
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_move_no_main');
        await send(app, 'busy');
        await settle();
        await app._agentSetPlacement('dock');
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_move_running');
        expect(window.close).not.toHaveBeenCalled();
    });

    it('releases the chat before the page that answered opens it', async () => {
        const app = makeApp();
        const posted = channelFor(app);
        const id = await finishedChat(app, 'hello');
        visit('/?agent=1');
        window.close = vi.fn();
        const moving = app._agentSetPlacement('dock');
        await app._agentOnMessage({ type: 'here', to: 'me', from: 'main-1' });
        await moving;
        expect(locks.held.has('omt-agent-session-' + id)).toBe(false);
        expect(posted).toContainEqual({ type: 'open', to: 'main-1', chatId: id, from: 'me' });
        expect(localStorage.getItem('omt_agent_placement')).toBe('dock');
        expect(window.close).toHaveBeenCalled();
    });
});

describe('a chat held by another window', () => {
    async function lockedChat() {
        const app = makeApp();
        const posted = channelFor(app);
        const id = await finishedChat(app, 'hello');
        await app._agentNewSession();
        locks.held.add('omt-agent-session-' + id);
        expect(await app._agentSwitchSession(id)).toBe(false);
        return { app, posted, id };
    }

    it('is readable and refuses messages', async () => {
        const { app } = await lockedChat();
        expect(document.getElementById('agentTranscript').textContent).toContain('answer');
        expect(document.getElementById('agentLockedBanner')).toBeTruthy();
        const before = requests.length;
        await send(app, 'write here');
        await settle();
        expect(requests.length).toBe(before);
        expect(document.getElementById('agentInput').value).toBe('write here');
        await app._agentNewSession();
        expect(document.getElementById('agentLockedBanner')).toBeNull();
    });

    it('is taken over only after the user confirms and the other window lets go', async () => {
        const { app, posted, id } = await lockedChat();
        app._agentModal = vi.fn(async () => false);
        expect(await app._agentTakeOver(id)).toBe(false);
        expect(posted.some((m) => m.type === 'release')).toBe(false);
        app._agentModal = vi.fn(async () => true);
        const taking = app._agentTakeOver(id);
        await settle();
        expect(posted).toContainEqual({ type: 'release', chatId: id, from: 'me' });
        expect(app._agentCurrentHarness()).toBeNull();
        locks.held.delete('omt-agent-session-' + id);
        expect(await taking).toBe(true);
        expect(app._agentCurrentHarness().sessionId).toBe(id);
        expect(document.getElementById('agentLockedBanner')).toBeNull();
    });

    it('opens without asking when the other window has let go already', async () => {
        const { app, id } = await lockedChat();
        locks.held.delete('omt-agent-session-' + id);
        app._agentModal = vi.fn();
        expect(await app._agentTakeOver(id)).toBe(true);
        expect(app._agentModal).not.toHaveBeenCalled();
    });

    it('yields a running chat on request: stops it, frees the lock, keeps the text', async () => {
        const app = makeApp();
        channelFor(app);
        await send(app, 'long job');
        await settle();
        const id = app._agentState.sessionId;
        await app._agentOnMessage({ type: 'release', chatId: id, from: 'other' });
        await settle();
        expect(request('long job').opts.signal.aborted).toBe(true);
        expect(locks.held.has('omt-agent-session-' + id)).toBe(false);
        expect(app._agentCurrentHarness()).toBeNull();
        expect(document.getElementById('agentTranscript').textContent).toContain('long job');
        expect(document.getElementById('agentLockedBanner')).toBeTruthy();
    });

    it('ignores messages meant for another window or without a known type', async () => {
        const app = makeApp();
        channelFor(app);
        const id = await finishedChat(app, 'hello');
        for (const message of [null, 'open', {}, { type: 'open', to: 'someone', chatId: 'x' }, { type: 'release', chatId: 'x' }]) {
            await app._agentOnMessage(message);
        }
        expect(app._agentCurrentHarness().sessionId).toBe(id);
    });
});

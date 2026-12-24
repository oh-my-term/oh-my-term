// Osan: several chats at once. Real harnesses and storage; the provider is a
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

async function startTwo(app) {
    await app._agentNewSession();
    await send(app, 'first task');
    const a = app._agentState.sessionId;
    await app._agentNewSession();
    await send(app, 'second task');
    return { a, b: app._agentState.sessionId };
}

const transcript = () => document.getElementById('agentTranscript').textContent;
const row = (id) => document.querySelector('.agent-session-row[data-session-id="' + id + '"]');

describe('chats that keep running off screen', () => {
    let app;
    beforeEach(() => { app = makeApp(); });

    it('leaves a run going when another chat is opened, and shows neither in the other', async () => {
        const { a, b } = await startTwo(app);
        expect(requests).toHaveLength(2);
        expect(app._agentRunningCount()).toBe(2);
        await app._agentRefreshSessionList();
        expect(app._agentChatStatus(a)).toBe('running');
        expect(app._agentChatStatus(b)).toBe('running');

        request('first task').opts.onDelta('leak?');
        request('first task').resolve(say('first answer'));
        await settle();
        expect(transcript()).not.toContain('leak?');
        expect(transcript()).not.toContain('first answer');
        expect(app._agentState.running).toBe(true);
        expect(app._agentChatStatus(a)).toBe('finished');
        expect(row(a).querySelector('.osan-session-status').textContent).toBe('agent_chat_status_finished');
        expect(app.showTermToast.mock.calls[0][0]).toContain('agent_bg_done');
        expect(document.querySelector('.agent-tab-badge').textContent).toBe('1');

        await app._agentSwitchSession(a);
        expect(transcript()).toContain('first answer');
        expect(app._agentChatStatus(a)).toBe('');
        expect(document.querySelector('.agent-tab-badge')).toBeNull();
        expect(app._agentRunningCount()).toBe(1);
    });

    it('comes back to a run in progress with the text so far', async () => {
        const { a } = await startTwo(app);
        request('first task').opts.onDelta('half an ');
        await app._agentSwitchSession(a);
        expect(transcript()).toContain('half an');
        expect(document.getElementById('agentStopBtn').hidden).toBe(false);
        request('first task').resolve(say('half an answer'));
        await settle();
        expect(transcript()).toContain('half an answer');
        expect(app._agentState.running).toBe(false);
    });

    it('holds each chat lock until its run ends', async () => {
        const { a, b } = await startTwo(app);
        expect([...locks.held].sort()).toEqual(['omt-agent-session-' + a, 'omt-agent-session-' + b].sort());
        request('first task').resolve(say('ok'));
        await settle();
        expect([...locks.held]).toEqual(['omt-agent-session-' + b]);
    });

    it('refuses one run more than the limit and keeps the message', async () => {
        localStorage.setItem('omt_agent_max_parallel', '2');
        await startTwo(app);
        await app._agentNewSession();
        await send(app, 'third task');
        expect(requests).toHaveLength(2);
        expect(document.getElementById('agentInput').value).toBe('third task');
        expect(app.showMessageGuard.mock.calls[0][0]).toContain('agent_parallel_limit n=2');
    });

    it('parks an approval until its chat is opened — never answered, never refused', async () => {
        const { a } = await startTwo(app);
        app._agentAskPermission = vi.fn(async () => ({ allowed: false, remember: 'once' }));
        app._agentAskScopeGrant = vi.fn(async () => ({ action: 'deny' }));
        app.sessions = [{ id: 's1', name: 'one', device_id: 'd1' }];
        request('first task').resolve(use('terminal_write', { session_id: 's1', text: 'rm -rf x' }));
        await settle();
        expect(app._agentAskPermission).not.toHaveBeenCalled();
        expect(app._agentAskScopeGrant).not.toHaveBeenCalled();
        expect(app._agentChatStatus(a)).toBe('approval');
        expect(document.querySelector('.agent-tab-badge').classList.contains('is-waiting')).toBe(true);
        expect(requests).toHaveLength(2);
        await app._agentSwitchSession(a);
        await settle();
        expect(app._agentAskPermission.mock.calls.length + app._agentAskScopeGrant.mock.calls.length).toBe(1);
        // Declined there: the model is told, nothing ran.
        expect(requests).toHaveLength(3);
        expect(requests[2].text).toContain('ERROR');
    });

    it('drops a parked approval when the run is stopped', async () => {
        const { a } = await startTwo(app);
        request('first task').resolve(use('terminal_write', { session_id: 's1', text: 'x' }));
        await settle();
        app._agentRunMap().get(a).harness.requestStop();
        await settle();
        expect(app._agentRunMap().has(a)).toBe(false);
        expect(locks.held.has('omt-agent-session-' + a)).toBe(false);
    });

    it('takes auto-approve away from every chat, not only the one on screen', async () => {
        await startTwo(app);
        app._agentModal = vi.fn(async () => true);
        await app._agentSetPermMode('all');
        expect(app._agentLiveHarnesses().map((h) => h.yolo)).toEqual([true, true]);
        await app._agentSetPermMode('ask');
        expect(app._agentLiveHarnesses().map((h) => h.yolo)).toEqual([false, false]);
        // And what another window turned off is off here.
        for (const h of app._agentLiveHarnesses()) h.yolo = true;
        localStorage.setItem('omt_agent_yolo', '0');
        window.dispatchEvent(new window.StorageEvent('storage', { key: 'omt_agent_yolo', newValue: '0' }));
        expect(app._agentLiveHarnesses().map((h) => h.yolo)).toEqual([false, false]);
    });

    it('withdraws the grants of a changed MCP server from every chat, and is done only when all are', async () => {
        await startTwo(app);
        const [front, back] = app._agentLiveHarnesses();
        front.resetServerPermissions = vi.fn(async () => true);
        back.resetServerPermissions = vi.fn(async () => false);
        expect(await app._agentOnMcpFingerprintChanged('docs')).toBe(false);
        expect(back.resetServerPermissions).toHaveBeenCalledTimes(1);
        back.resetServerPermissions = async () => true;
        expect(await app._agentOnMcpFingerprintChanged('docs')).toBe(true);
    });

    it('lets one chat at a time act on a session, across windows too', async () => {
        const claims = app._agentSessionClaims();
        const [x, y] = [{}, {}];
        expect(await claims.claim('s1', x)).toBe(true);
        expect(await claims.claim('s1', x)).toBe(true);
        expect(await claims.claim('s1', y)).toBe(false);
        expect(await claims.claim('s2', y)).toBe(true);
        expect(locks.held.has('omt-agent-term-s1')).toBe(true);
        claims.releaseAll(x);
        await settle(2);
        expect(await claims.claim('s1', y)).toBe(true);
        locks.held.add('omt-agent-term-s3');        // another window has it
        expect(await claims.claim('s3', x)).toBe(false);
        locks.held.delete('omt-agent-term-s3');
        expect(await claims.claim('s3', x)).toBe(true);
    });

    it('stops and lets go of everything on sign-out', async () => {
        await startTwo(app);
        app._retireAgentLocalData();
        await settle();
        expect(app._agentLiveHarnesses()).toEqual([]);
        expect(locks.held.size).toBe(0);
    });

    it('deletes a chat that is running in the background', async () => {
        const { a, b } = await startTwo(app);
        await app._agentRefreshSessionList();
        app._agentModal = async () => true;
        expect(await app._agentDeleteSession(a)).toBe(true);
        expect(app._agentRunMap().size).toBe(0);
        expect(app._agentState.sessionId).toBe(b);
        expect(app._agentState.running).toBe(true);
    });
});

describe('the harness side of a session claim', () => {
    it('refuses a call on a session another chat works on, and lets go when the turn ends', async () => {
        const claims = { claim: vi.fn(async (sid) => sid !== 'busy'), releaseAll: vi.fn() };
        const ran = [];
        const replies = [use('terminal_write', { session_id: 'busy' }, 'a'), use('terminal_read', { session_id: 'busy' }, 'b'),
            use('terminal_write', { session_id: 'free' }, 'c'), say('done')];
        const harness = new coreMod.AgentHarness({
            registry: { defs: () => [], get: () => ({ risk: 'mutating' }), execute: async (name, input) => { ran.push(name + ':' + input.session_id); return { ok: true, result: 'ok' }; } },
            profile: { id: 'p', model: 'm' }, transportFor: () => ({}), stream: async () => replies.shift(),
            config: { sessionId: 'x', sessionClaims: claims, scope: { mode: 'all' }, yolo: true },
            deps: { provider: providerMod, perm: permMod },
        });
        await harness.sendUserMessage('go');
        expect(ran).toEqual(['terminal_read:busy', 'terminal_write:free']);
        expect(JSON.stringify(harness.messages)).toContain('in use by another Osan chat');
        expect(claims.releaseAll).toHaveBeenCalledWith(harness);
    });
});

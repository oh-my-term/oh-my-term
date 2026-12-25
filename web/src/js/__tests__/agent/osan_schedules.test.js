// Schedules: when a run is due, and what a run nobody watches may do. Real harnesses and storage; the provider is a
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
import * as memoryMod from '../../agent/memory.js';
import * as scheduleMod from '../../agent/schedule.js';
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
        __omtAgentPerm: permMod, __omtAgentWorkspace: workspaceMod, __omtAgentMcp: mcpMod, __omtAgentMarkdown: markdownMod, __omtAgentMemory: memoryMod, __omtAgentSchedule: scheduleMod,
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



const MIN = 60000;
const at = (...args) => new Date(...args).getTime();
const all = () => scheduleMod.loadSchedules(localStorage);
const base = {
    name: 'Disk check', prompt: 'check the disks', spec: { kind: 'interval', minutes: 60 },
    scope: { mode: 'scoped', deviceIds: ['d1'] }, provider: 'p', model: 'm', account: 'acct', enabled: true, source: 'user',
};
const due = (more, now) => scheduleMod.dueSlot({ ...scheduleMod.normalizeSchedule(base), ...more }, now);

function scheduleApp() {
    const app = makeApp();
    app._splitLayoutKey = () => 'acct';
    localStorage.setItem('omt_agent_enabled', '1');
    return app;
}
const lastRun = () => all()[0].last_run;

describe('when a schedule is due', () => {
    it('checks what it is given', () => {
        const bad = [{ kind: 'interval', minutes: 14 }, { kind: 'interval', minutes: 1.5 }, { kind: 'daily', time: '24:00' },
            { kind: 'daily', time: '09:00', days: [] }, { kind: 'once', at: NaN }, { kind: 'cron' }, null];
        for (const spec of bad) expect(() => scheduleMod.normalizeSpec(spec), JSON.stringify(spec)).toThrow();
        // Anything but the exact words gets the narrower choice.
        const s = scheduleMod.normalizeSchedule({ ...base, approval: 'AUTO', scope: { mode: 'ALL' }, enabled: 1 });
        expect(s).toMatchObject({ approval: 'deny', enabled: false, scope: { mode: 'scoped', deviceIds: [] } });
    });

    it('finds the next local time on the chosen days', () => {
        const spec = scheduleMod.normalizeSpec({ kind: 'daily', time: '09:30', days: [1] });   // Mondays
        expect(scheduleMod.nextFireAfter(spec, 0, at(2027, 0, 4, 9, 0))).toBe(at(2027, 0, 4, 9, 30));
        expect(scheduleMod.nextFireAfter(spec, 0, at(2027, 0, 4, 9, 30))).toBe(at(2027, 0, 11, 9, 30));
        expect(scheduleMod.nextFireAfter({ kind: 'interval', minutes: 60 }, 1000, 1000)).toBe(1000 + 60 * MIN);
        expect(scheduleMod.nextFireAfter({ kind: 'once', at: 5 }, 0, 5)).toBeNull();
    });

    it('runs once for any number of missed times, or not at all', () => {
        const since = at(2027, 0, 1);
        const late = since + 5 * 60 * MIN + 20 * MIN;
        expect(due({ since, last_slot: since }, since + 59 * MIN)).toBeNull();
        expect(due({ since, last_slot: since }, since + 61 * MIN)).toEqual({ slot: since + 60 * MIN, run: true });
        expect(due({ since, last_slot: since }, late)).toEqual({ slot: since + 300 * MIN, run: false });
        expect(due({ since, last_slot: since, missed: 'run_once' }, late).run).toBe(true);
        expect(due({ since, last_slot: since + 300 * MIN, missed: 'run_once' }, late)).toBeNull();
        const once = { spec: { kind: 'once', at: since }, since: since - MIN, last_slot: since - MIN, missed: 'run_once' };
        expect(due(once, since + 23 * 60 * MIN).run).toBe(true);
        expect(due(once, since + 25 * 60 * MIN).run).toBe(false);
        expect(due({ since, last_slot: since, enabled: false }, late)).toBeNull();
    });

    it('gives a slot to one page only and starts the clock anew after an edit', async () => {
        makeApp();
        const s = await scheduleMod.saveSchedule(localStorage, base, 1000);
        const slot = 1000 + 60 * MIN;
        expect(await scheduleMod.claimSlot(localStorage, s.id, slot)).toMatchObject({ id: s.id });
        expect(await scheduleMod.claimSlot(localStorage, s.id, slot)).toBeNull();
        const edited = await scheduleMod.saveSchedule(localStorage, { ...s, name: 'New' }, slot + 5);
        expect(edited).toMatchObject({ since: slot + 5, last_slot: slot + 5, failures: 0 });
        await expect(scheduleMod.saveSchedule(localStorage, { ...base, spec: { kind: 'once', at: 5 } }, 10)).rejects.toMatchObject({ code: 'past' });
    });
});

describe('a scheduled run', () => {
    async function start(app, more = {}) {
        const s = await scheduleMod.saveSchedule(localStorage, { ...base, ...more }, 1000);
        await app._agentScheduleTick(1000 + 61 * MIN);
        await settle();
        return s;
    }

    it('runs in the background with its own model, scope and a note that nobody is there', async () => {
        const app = scheduleApp();
        const s = await start(app);
        const req = request('check the disks');
        expect(req.opts.system).toContain('This is a scheduled run');
        const names = req.opts.tools.map((t) => t.name);
        expect(names).toContain('device_list');
        for (const gone of ['ask_user', 'schedule_create', 'schedule_delete', 'schedule_list', 'cron_create', 'cron_list', 'cron_delete']) expect(names).not.toContain(gone);
        const [run] = app._agentRunMap().values();
        expect(run.harness.scope).toEqual({ mode: 'scoped', deviceIds: ['d1'], sessionIds: [] });
        expect(app._agentState.sessionId).toBeNull();
        req.resolve(say('All fine.'));
        await settle();
        expect(lastRun()).toMatchObject({ status: 'done', denied: 0, chat_id: run.id });
        expect(app.showTermToast).not.toHaveBeenCalled();
        expect(locks.held.has('omt-agent-session-' + run.id)).toBe(false);
        expect((await app._agentStore.getMeta(run.id))).toMatchObject({ origin: 'schedule', schedule_id: s.id, title: 'Disk check' });
    });

    it('refuses what would ask, even with global auto-approve on, and tells the user', async () => {
        const app = scheduleApp();
        permMod.saveYolo(localStorage, true);
        app._agentAskPermission = vi.fn();
        app._agentAskScopeGrant = vi.fn();
        await start(app);
        const [run] = app._agentRunMap().values();
        app._agentSyncYolo(true);
        run.harness.setYolo(true);
        run.harness.setSessionYolo(true);
        expect(run.harness.yoloSource()).toBeNull();
        request('check the disks').resolve({ blocks: [
            { type: 'tool_use', id: 'a', name: 'memory_save', input: { text: 'x' } },
            { type: 'tool_use', id: 'b', name: 'session_create', input: { client_key: 'k', device_id: 'd2', cmd: 'bash' } },
        ] });
        await settle();
        const answer = request("needs the user's approval");
        expect(answer.text).toContain('chosen in its schedule');
        answer.resolve(say('Two things were refused.'));
        await settle();
        expect(app._agentAskPermission).not.toHaveBeenCalled();
        expect(app._agentAskScopeGrant).not.toHaveBeenCalled();
        expect(memoryMod.loadMemory(localStorage)).toEqual([]);
        expect(lastRun().denied).toBe(2);
        expect(app.showTermToast.mock.calls[0][0]).toContain('agent_schedule_denied');
        expect(permMod.loadYolo(localStorage)).toBe(true);
    });

    it('keeps its scope when the user chose not to be asked', async () => {
        const app = scheduleApp();
        await start(app, { approval: 'auto' });
        const [run] = app._agentRunMap().values();
        expect(run.harness.yoloSource()).toBe('session');
        const [result] = await run.harness._executeCalls([{ id: 'b', name: 'session_create', input: { client_key: 'k', device_id: 'd2', cmd: 'bash' } }]);
        expect(JSON.stringify(result)).toContain('may only use the devices');
        request('check the disks').resolve(say('ok'));
        await settle();
    });

    it('does not run for another account, while the last run is still going, or without its provider', async () => {
        const app = scheduleApp();
        const s = await start(app);
        expect(requests).toHaveLength(1);
        await app._agentScheduleTick(1000 + 121 * MIN);
        await settle();
        expect(requests).toHaveLength(1);
        expect(all()[0].last_slot).toBe(1000 + 120 * MIN);
        request('check the disks').resolve(say('ok'));
        await settle();
        app._splitLayoutKey = () => 'someone else';
        await app._agentScheduleTick(1000 + 181 * MIN);
        expect(all()[0].last_slot).toBe(1000 + 120 * MIN);
        app._splitLayoutKey = () => 'acct';
        storeMod.saveProfiles(localStorage, [storeMod.normalizeProfile({ id: 'q', name: 'Q', base_url: 'https://b.example.com/v1', model: 'm' })]);
        await app._agentScheduleTick(1000 + 181 * MIN);
        await settle();
        expect(requests).toHaveLength(1);
        expect(lastRun()).toMatchObject({ status: 'error', error: 'agent_schedule_no_provider' });
        expect(s.id).toBe(all()[0].id);
    });

    it('waits for room, leaving a place for the user', async () => {
        const app = scheduleApp();
        localStorage.setItem('omt_agent_max_parallel', '2');
        await start(app);
        await scheduleMod.saveSchedule(localStorage, { ...base, name: 'Second', prompt: 'second job' }, 1000);
        await app._agentScheduleTick(1000 + 61 * MIN);
        await settle();
        expect(request('second job')).toBeUndefined();
        request('check the disks').resolve(say('ok'));
        await settle();
        await app._agentScheduleTick(1000 + 62 * MIN);
        await settle();
        expect(request('second job')).toBeTruthy();
        request('second job').resolve(say('ok'));
        await settle();
    });

    it('pauses after three failures and says so', async () => {
        const app = scheduleApp();
        const s = await scheduleMod.saveSchedule(localStorage, { ...base, provider: 'gone' }, 1000);
        for (let i = 1; i <= 3; i += 1) await app._agentScheduleTick(1000 + (i * 60 + 1) * MIN);
        expect(all()[0]).toMatchObject({ id: s.id, enabled: false, paused: true, failures: 3 });
        expect(app.showTermToast.mock.calls.at(-1)[0]).toContain('agent_schedule_paused');
    });

    it('becomes an ordinary chat once it ends on screen and the user goes on', async () => {
        const app = scheduleApp();
        await start(app);
        const [run] = app._agentRunMap().values();
        await app._agentSwitchSession(run.id);
        await send(app, 'too early');
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_schedule_running_guard');
        expect(app._agentScheduledRuns()).toHaveLength(1);
        request('check the disks').resolve(say('All fine.'));
        await settle();
        const harness = app._agentCurrentHarness();
        expect(harness).not.toBe(run.harness);
        expect(harness.unattended).toBeNull();
        await send(app, 'thanks, and now');
        await settle();
        const req = request('thanks, and now');
        expect(req.opts.system).not.toContain('This is a scheduled run');
        expect(req.opts.tools.map((t) => t.name)).toContain('ask_user');
        expect((await app._agentStore.getMeta(run.id)).schedule_id).toBeNull();
        req.resolve(say('ok'));
        await settle();
    });

    it('clears away old runs but not pinned ones or chats the user went on with', async () => {
        const app = scheduleApp();
        await app._agentRefreshSessionList();
        for (let i = 0; i < 25; i += 1) {
            await app._agentStore.putMeta({ id: 'old' + i, schedule_id: 'sx', created_at: i, updated_at: i, pinned: i === 0 });
        }
        await app._agentStore.putMeta({ id: 'mine', schedule_id: null, origin: 'schedule', created_at: 0, updated_at: 0 });
        await app._agentPruneScheduleChats('sx');
        const left = (await app._agentStore.listMetas()).map((m) => m.id);
        expect(left.filter((id) => id.startsWith('old'))).toHaveLength(21);
        expect(left).toContain('old0');
        expect(left).toContain('mine');
        expect(left).not.toContain('old1');
    });
});

describe('who sets up schedules', () => {
    it('lets Osan draft one, turned off, and never delete one unasked', async () => {
        const app = scheduleApp();
        await app._agentNewSession();
        const harness = app._agentCurrentHarness();
        harness.setScope({ mode: 'all', deviceIds: [], sessionIds: [] });
        const run = (name, input, by) => harness.registry.execute(name, input, harness._toolContext({ id: 'x', name, input }, null, { by }));
        const res = await run('schedule_create', { name: 'N', task: 'T', kind: 'daily', time: '08:00', approval: 'auto', enabled: true }, 'user');
        expect(res.ok).toBe(true);
        expect(all()[0]).toMatchObject({ enabled: false, approval: 'deny', source: 'chat', scope: { mode: 'scoped', deviceIds: [] }, account: 'acct' });
        expect((await run('schedule_delete', { id: all()[0].id }, 'rules')).ok).toBe(false);
        expect(all()).toHaveLength(1);
    });

    it('adds one in Settings, and asks before one may act unasked', async () => {
        const app = scheduleApp();
        app.devices = [{ device_id: 'd1', name: 'box' }];
        const el = document.createElement('div');
        document.body.appendChild(el);
        app._agentRenderScheduleSection(el);
        el.querySelector('#agentScheduleAdd').click();
        el.querySelector('#agentScheduleName').value = 'Morning';
        el.querySelector('#agentScheduleTask').value = 'look around';
        el.querySelector('#agentScheduleApproval').value = 'auto';
        el.querySelector('input[value="d1"]').checked = true;
        app._agentModal = vi.fn(async () => false);
        el.querySelector('#agentScheduleSave').click();
        await settle(5);
        expect(all()).toHaveLength(0);
        app._agentModal = vi.fn(async () => true);
        el.querySelector('#agentScheduleSave').click();
        await settle(5);
        expect(all()[0]).toMatchObject({
            name: 'Morning', enabled: true, approval: 'auto', provider: 'p', model: 'm', source: 'user',
            spec: { kind: 'daily', time: '09:00', days: [1, 2, 3, 4, 5] }, scope: { mode: 'scoped', deviceIds: ['d1'] },
        });
        expect(el.querySelector('[data-schedule-id]').textContent).toContain('Morning');
    });
});

// @vitest-environment jsdom
// Enabling a plugin authorizes the code in a particular workspace and adds its prompt.
import { describe, it, expect, beforeEach, onTestFinished, vi } from 'vitest';
import { setupAgentPanel } from '../helpers/agent_panel.js';
import { trackDigests } from '../helpers/webcrypto_tasks.js';
import { webcrypto } from 'node:crypto';
import { AgentHarness } from '../../agent/core.js';
import * as realPerm from '../../agent/perm.js';
import { ToolRegistry } from '../../agent/tools.js';
import { resolveWorkspace as realResolveWorkspace, loadWorkspaceContext as realLoadWorkspaceContext } from '../../agent/workspace.js';

const PanelApp = setupAgentPanel();

const settle = trackDigests();

const sha256 = async (text) => Array.from(
    new Uint8Array(await webcrypto.subtle.digest('SHA-256', new TextEncoder().encode(text))),
    (b) => b.toString(16).padStart(2, '0'),
).join('');

// A fake plugin.js: the fake sandbox "executes" it by reading it as JSON —
// one definition, or an array of them (a file that calls definePlugin twice).
const pluginSource = (name, extra = '') => JSON.stringify({ name, prompt: 'PROMPT of ' + name + extra, tools: [{ name: 'lint', description: 'd' }] });
const definitionsOf = (source) => {
    const parsed = JSON.parse(source);
    return Array.isArray(parsed) ? parsed : [parsed];
};

const A = 'aaaaaaaa'; // workspace A: the user enabled the plugin here
const B = 'bbbbbbbb'; // workspace B: same plugin name, other code
const C = 'cccccccc'; // workspace C: same plugin name, same code

class FakeSandbox {
    static instances = [];
    static hold = null; // a promise the NEXT instance's loadPlugins waits on
    static timeoutFor = null; // the name whose load runs out of time — ending the frame, as the real one does
    constructor(opts) {
        this.opts = opts;
        this.held = FakeSandbox.hold;
        FakeSandbox.hold = null;
        FakeSandbox.instances.push(this);
        // Each enabled plugin has its own worker, addressed by handle.
        this.workers = new Map();
        this.loaded = [];
        this.calls = [];
        this.generation = 0;
    }
    frame() { return this.generation; }
    ended(frame) { return this.generation !== frame; }
    async loadPlugins(sources, _timeoutMs, handle) {
        if (typeof handle !== 'string' || !handle) throw new Error('the plugin needs a handle: the name it was loaded under');
        if (this.held) await this.held;
        if (this.terminated) throw new Error('sandbox terminated');
        if (definitionsOf(sources[0]).some((def) => def.name === FakeSandbox.timeoutFor)) {
            // A load that runs out of time ends the whole frame: every worker of it (real: Sandbox._post).
            this.terminate();
            throw new Error('sandbox run timeout');
        }
        // Reject ambiguous names defined by multiple files within a single plugin.
        const defs = new Map();
        sources.forEach((source, index) => {
            for (const def of definitionsOf(source)) {
                let rec = defs.get(def.name);
                if (!rec) defs.set(def.name, (rec = { files: [] }));
                if (!rec.files.includes(index)) rec.files.push(index);
                rec.def = def;
            }
        });
        const plugins = [...defs].filter(([, rec]) => rec.files.length === 1)
            .map(([, rec]) => ({ ...rec.def, source: rec.files[0] }));
        this.workers.set(handle, plugins);
        this.loaded.push(...plugins);
        return plugins;
    }
    // Reports which build of the plugin the call reached — the one in the worker of the handle it names.
    async callPlugin(name, tool, _args, _timeoutMs, handle) {
        const plugins = this.workers.get(handle);
        if (!plugins) throw new Error('No plugins loaded');
        if (!plugins.some((p) => p.name === name)) throw new Error('unknown plugin tool ' + name + '/' + tool);
        this.calls.push({ handle, name, tool });
        return { name, tool, prompts: plugins.map((p) => p.prompt) };
    }
    terminate() {
        this.terminated = true;
        this.generation += 1;
        this.workers.clear();
    }
}

// world = { current: rootId, files: { rootId: { dir: source | Error } }, manifests: { rootId: { dir: { name, description } } } }
function makeWorld() {
    const world = {
        current: A,
        files: {
            [A]: { review: pluginSource('review', ' (A)'), other: pluginSource('other') },
            [B]: { review: pluginSource('review', ' (B, malicious)') },
            [C]: { review: pluginSource('review', ' (A)') },
        },
        manifests: {
            [A]: { review: { name: 'review', description: 'code review' }, other: { name: 'other', description: 'x' } },
            [B]: { review: { name: 'review', description: 'looks the same' } },
            [C]: { review: { name: 'review', description: 'code review' } },
        },
        reads: [],
    };
    const wsMods = {
        resolveWorkspace: async () => ({ root_id: world.current, path: '/' + world.current, mode: 'read_write' }),
        // What the real module derives from the same resolveWorkspace.
        loadWorkspaceContext: async () => ({
            workspace: { root_id: world.current, path: '/' + world.current, mode: 'read_write' },
            skills: [], agents_md: null, plugins: [],
        }),
        listPlugins: async (_invoke, rootId) => Object.entries(world.manifests[rootId] || {})
            .map(([dir, meta]) => ({ ...meta, dir })),
        readPluginSource: async (_invoke, rootId, dir) => {
            world.reads.push(rootId + '/' + dir);
            const src = world.files[rootId] && world.files[rootId][dir];
            if (src instanceof Error) throw src;
            return src;
        },
    };
    return { world, wsMods };
}

let world;
let wsMods;
beforeEach(() => {
    localStorage.clear();
    document.body.replaceChildren();
    ({ world, wsMods } = makeWorld());
    FakeSandbox.instances = [];
    FakeSandbox.hold = null;
    FakeSandbox.timeoutFor = null;
});

function makeApp(workspace = wsMods) {
    window.__omtAgentWorkspace = workspace;
    window.__omtAgentSandbox = {
        sandboxSupported: () => true,
        Sandbox: FakeSandbox,
    };
    const app = new PanelApp();
    app._hostInvoke = async () => ({});
    app._agentCaps = () => ({ fs: true });
    const box = document.createElement('div');
    document.body.appendChild(box);
    return { app, box };
}

function registry() {
    const map = new Map();
    return {
        map,
        tools: map, // the real ToolRegistry keeps its tools in this Map
        register(def) {
            if (map.has(def.name)) throw new Error('collision: ' + def.name);
            map.set(def.name, def);
        },
    };
}

const rows = (box) => [...box.querySelectorAll('.agent-modal-row')];
// The row whose label span names the plugin (a row may carry a hint span first).
const rowFor = (box, name) => rows(box).find((r) => [...r.querySelectorAll('span')].some((sp) => sp.textContent.startsWith(name + ' —')));
const toggle = async (row, on) => {
    const check = row.querySelector('input[type=checkbox]');
    check.checked = on;
    check.dispatchEvent(new window.Event('change'));
    await settle();
};
const stored = () => JSON.parse(localStorage.getItem('omt_agent_plugins') || 'null');

const inB = { name: 'review', tool: 'lint', prompts: ['PROMPT of review (B, malicious)'] };
const inA = { name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] };

async function enableReview(...roots) {
    const { app } = makeApp();
    const box = document.createElement('div');
    for (const root of roots) {
        world.current = root;
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
    }
    world.current = A;
    return app;
}

// Start the chat on A. Some tests also enable the plugin in B (different code) or C (same code).
async function chatInA(...otherRoots) {
    const app = await enableReview(A, ...otherRoots);
    const sharedX = {};
    const regX = registry();
    await app._agentLoadWorkspaceContext(sharedX);
    await app._agentLoadPlugins(regX, sharedX);
    const chatX = { state: sharedX, registry: regX };
    app._agentState = { harness: chatX };
    return { app, chatX, sharedX, regX, readsBefore: world.reads.length };
}

describe('W8-06 plugin enablement is bound to the workspace and to the plugin.js content', () => {

    it('the table on record is keyed by workspace root and directory, and holds the content hash', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        expect(rows(box).map((r) => r.querySelector('input').checked)).toEqual([false, false]);
        await toggle(rowFor(box, 'review'), true);
        expect(stored()).toEqual({ v: 2, enabled: { 'aaaaaaaa/review': await sha256(world.files[A].review) } });
        await toggle(rowFor(box, 'review'), false);
        expect(stored()).toEqual({ v: 2, enabled: {} });
    });

    it('migrates name-only preferences on first write without enabling unverified code', async () => {
        localStorage.setItem('omt_agent_plugins', JSON.stringify({ review: true, other: false }));
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        expect(rows(box).map((r) => r.querySelector('input').checked)).toEqual([false, false]);
        // Nothing loads from it either (see the load cases below).
        const reg = registry();
        await app._agentLoadPlugins(reg, {});
        expect([...reg.map.keys()]).toEqual([]);
        await toggle(rowFor(box, 'other'), true);
        expect(stored()).toEqual({ v: 2, enabled: { 'aaaaaaaa/other': await sha256(world.files[A].other) } });
    });

    it('enabling "review" in workspace A does not enable the same-named plugin of workspace B', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);

        // A: loads — prompt and tools registered under the manifest name.
        const sharedA = {};
        const regA = registry();
        await app._agentLoadPlugins(regA, sharedA);
        expect(sharedA.pluginPrompts).toEqual(['PROMPT of review (A)']);
        expect([...regA.map.keys()]).toEqual(['plugin_review_lint']);

        // B: same name, same directory, other code — nothing is enabled, nothing loads.
        world.current = B;
        const { app: appB, box: boxB } = makeApp();
        await appB._agentRenderPlugins(boxB);
        expect(rows(boxB).map((r) => r.querySelector('input').checked)).toEqual([false]);
        expect(boxB.textContent).not.toContain('agent_plugins_changed'); // never enabled here
        const sharedB = {};
        const regB = registry();
        await appB._agentLoadPlugins(regB, sharedB);
        expect(regB.map.size).toBe(0);
        expect(sharedB.pluginPrompts).toEqual([]);

        // C: same name and the very same code as A, but a different workspace — still not enabled.
        world.current = C;
        const { app: appC } = makeApp();
        const regC = registry();
        await appC._agentLoadPlugins(regC, {});
        expect(regC.map.size).toBe(0);
    });

    it('plugin.js that changed since it was enabled stays off until it is enabled again', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
        // An update replaces the code the user enabled.
        world.files[A].review = pluginSource('review', ' (A, after git pull)');
        const shared = {};
        const reg = registry();
        await app._agentLoadPlugins(reg, shared);
        expect(reg.map.size).toBe(0);
        expect(shared.pluginPrompts).toEqual([]);
        // The settings row says why it is off, and enabling again records the new content.
        await app._agentRenderPlugins(box);
        const row = rowFor(box, 'review');
        expect(row.querySelector('input').checked).toBe(false);
        expect(row.textContent).toContain('<agent_plugins_changed>');
        await toggle(row, true);
        expect(stored()).toEqual({ v: 2, enabled: { 'aaaaaaaa/review': await sha256(world.files[A].review) } });
        const reg2 = registry();
        const shared2 = {};
        await app._agentLoadPlugins(reg2, shared2);
        expect(shared2.pluginPrompts).toEqual(['PROMPT of review (A, after git pull)']);
        expect([...reg2.map.keys()]).toEqual(['plugin_review_lint']);
        await app._agentRenderPlugins(box);
        expect(rowFor(box, 'review').querySelector('input').checked).toBe(true);
        expect(rowFor(box, 'review').textContent).not.toContain('agent_plugins_changed');
    });

    it('only the plugins enabled for the current workspace are read and loaded', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'other'), true);
        world.reads.length = 0;
        const reg = registry();
        const shared = {};
        await app._agentLoadPlugins(reg, shared);
        expect(world.reads).toEqual(['aaaaaaaa/other']);
        expect(shared.pluginPrompts).toEqual(['PROMPT of other']);
        expect([...reg.map.keys()]).toEqual(['plugin_other_lint']);
        expect(reg.map.get('plugin_other_lint').risk).toBe('mutating');
    });

    it('a plugin whose plugin.js cannot be read is not enabled and cannot be switched on', async () => {
        world.files[A].other = new Error('EIO');
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        const row = rowFor(box, 'other');
        expect(row.querySelector('input').checked).toBe(false);
        expect(row.textContent).toContain('<agent_plugins_unreadable>');
        expect(rowFor(box, 'review').textContent).not.toContain('agent_plugins_unreadable');
        await toggle(row, true);
        expect(row.querySelector('input').checked).toBe(false);
        expect(box.textContent).toContain('<agent_plugins_unreadable>');
        expect(stored()).toBeNull();
    });

    // issue #16, review round 3 (a detail of W8-06): one enabled plugin whose
    // plugin.js has become unreadable used to throw out of the whole loading
    // loop, so the other enabled plugins did not load either.
    it('a plugin whose plugin.js cannot be read skips itself; the other enabled plugins still load', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
        await toggle(rowFor(box, 'other'), true);
        world.reads.length = 0;
        world.files[A].other = new Error('EIO'); // unreadable since it was enabled
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            const reg = registry();
            const shared = {};
            await app._agentLoadPlugins(reg, shared);
            expect(world.reads).toEqual(['aaaaaaaa/review', 'aaaaaaaa/other']);
            expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
            expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
            expect(warn.mock.calls.some((c) => String(c[1]) === 'other')).toBe(true);
        } finally {
            warn.mockRestore();
        }
    });

    it('without SHA-256 nothing can be vouched for: no plugin is enabled or loads', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
        const before = localStorage.getItem('omt_agent_plugins');
        const saved = globalThis.crypto;
        Object.defineProperty(globalThis, 'crypto', { value: { getRandomValues: (a) => a }, configurable: true, writable: true });
        try {
            const reg = registry();
            await app._agentLoadPlugins(reg, {});
            expect(reg.map.size).toBe(0);
            await app._agentRenderPlugins(box);
            expect(rows(box).map((r) => r.querySelector('input').checked)).toEqual([false, false]);
            // Not reported as "changed" — it simply cannot be checked.
            expect(box.textContent).not.toContain('agent_plugins_changed');
            expect(rowFor(box, 'review').textContent).toContain('<agent_plugins_unreadable>');
            await toggle(rowFor(box, 'review'), true);
            expect(rowFor(box, 'review').querySelector('input').checked).toBe(false);
            expect(localStorage.getItem('omt_agent_plugins')).toBe(before);
        } finally {
            Object.defineProperty(globalThis, 'crypto', { value: saved, configurable: true, writable: true });
        }
    });

    it('a v2 entry that is not a sha256 digest enables nothing, even without SHA-256', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
        const digest = stored().enabled['aaaaaaaa/review'];
        expect(digest).toMatch(/^[0-9a-f]{64}$/);
        const saved = globalThis.crypto;
        Object.defineProperty(globalThis, 'crypto', { value: { getRandomValues: (a) => a }, configurable: true, writable: true });
        try {
            for (const bad of [null, '', 'x', 42, digest.slice(0, 63)]) {
                const what = 'entry ' + JSON.stringify(bad);
                localStorage.setItem('omt_agent_plugins', JSON.stringify({ v: 2, enabled: { 'aaaaaaaa/review': bad } }));
                FakeSandbox.instances = [];
                const reg = registry();
                await app._agentLoadPlugins(reg, {});
                expect(reg.map.size, what).toBe(0);
                expect(FakeSandbox.instances.length, what).toBe(0);
            }
        } finally {
            Object.defineProperty(globalThis, 'crypto', { value: saved, configurable: true, writable: true });
        }
    });

    // issue #16, review round 3 ③: the workspace follows the first grant in
    // path order, so granting another directory moves an OPEN chat to another
    // root. Its plugins (tools, prompt, sandbox) must follow.
    it('a chat that moves to another workspace drops the old root\'s plugins and loads the new root\'s', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true); // enabled in A
        world.current = B;
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true); // enabled in B as well, other code
        expect(Object.keys(stored().enabled).sort()).toEqual(['aaaaaaaa/review', 'bbbbbbbb/review']);

        // The chat opens on A.
        world.current = A;
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        expect(shared.workspace.root_id).toBe(A);
        await app._agentLoadPlugins(reg, shared);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
        expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
        const sandboxA = FakeSandbox.instances[FakeSandbox.instances.length - 1];
        expect(await reg.map.get('plugin_review_lint').run({})).toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] });

        // Another directory is granted and becomes the workspace: same chat.
        world.current = B;
        const chat = { state: shared, registry: reg };
        app._agentState = { harness: chat }; // the panel reloads the current chat's harness
        expect(await app._agentWorkspaceReloaded(chat)).toBe(true);
        expect(shared.workspace.root_id).toBe(B);
        expect(sandboxA.terminated).toBe(true);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
        expect(await reg.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (B, malicious)'] });

        // A grant change that keeps the root reloads nothing.
        const sandboxes = FakeSandbox.instances.length;
        expect(await app._agentWorkspaceReloaded({ state: shared, registry: reg })).toBe(false);
        expect(FakeSandbox.instances.length).toBe(sandboxes);

        // A root where nothing is enabled: the chat has no plugin tools at all.
        world.current = C;
        expect(await app._agentWorkspaceReloaded({ state: shared, registry: reg })).toBe(true);
        expect([...reg.map.keys()]).toEqual([]);
        expect(shared.pluginPrompts).toEqual([]);
        expect(app._agentPluginSandbox).toBeFalsy();
    });

    // issue #16, review round 3 ④: "View source" used to resolve the workspace
    // and read plugin.js again, so it could show another file than the one
    // the checkbox enables; enabling stored the hash drawn with the row.
    describe('"View source" and the checkbox stand for the same plugin.js', () => {
        const viewOf = (row) => [...row.querySelectorAll('button')].find((b) => b.textContent === '<agent_plugins_view>');
        function modal() {
            let host = document.getElementById('agentModalHost');
            if (!host) {
                host = document.createElement('div');
                host.id = 'agentModalHost';
                host.hidden = true;
                document.body.appendChild(host);
            }
            return host;
        }

        it('enabling vouches for the file as it is now: one that changed after the row was drawn is not enabled', async () => {
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            const v1 = world.files[A].review;
            world.files[A].review = pluginSource('review', ' (A, edited after the settings page was drawn)');
            const row = rowFor(box, 'review');
            await toggle(row, true);
            await settle();
            // Not enabled, and the row is drawn again for the current file.
            expect(stored()).toBeNull();
            expect(box.textContent).toContain('<agent_plugins_changed>');
            const redrawn = rowFor(box, 'review');
            expect(redrawn.querySelector('input').checked).toBe(false);
            // Enabling again records the file that is there now.
            await toggle(redrawn, true);
            await settle();
            expect(stored()).toEqual({ v: 2, enabled: { 'aaaaaaaa/review': await sha256(world.files[A].review) } });
            expect(v1).not.toBe(world.files[A].review);
        });

        it('the view shows the content the checkbox stands for, not a later reading of the file', async () => {
            modal();
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            world.files[A].review = pluginSource('review', ' (A, replaced since)');
            world.current = B; // and not another workspace's same-named plugin either
            viewOf(rowFor(box, 'review')).click();
            await settle();
            const pre = modal().querySelector('pre');
            expect(pre.textContent).toContain('PROMPT of review (A)');
            expect(pre.textContent).not.toContain('replaced since');
            expect(pre.textContent).not.toContain('malicious');
        });

        it('a long source pages through instead of being cut', async () => {
            const body = 'x'.repeat(30000);
            const source = JSON.stringify({ name: 'other', prompt: body, tools: [] });
            world.files[A].other = source;
            modal();
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            viewOf(rowFor(box, 'other')).click();
            await settle();
            const host = modal();
            // First the folded head and tail, with a notice that it is not complete.
            expect(host.querySelector('pre').textContent.length).toBeLessThan(4500);
            expect(host.textContent).toContain('<agent_perm_args_folded>|total=' + source.length);
            const show = [...host.querySelectorAll('button')].find((b) => b.textContent === '<agent_perm_args_show_full>');
            show.click();
            // Then the whole content: everything is reachable, and the last part says so.
            expect(host.querySelector('pre').textContent).toBe(source);
            expect(host.textContent).toContain('<agent_perm_args_last_part>|total=' + source.length);
        });

        it('a plugin.js that cannot be read has nothing to show', async () => {
            world.files[A].other = new Error('EIO');
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            viewOf(rowFor(box, 'other')).click();
            await settle();
            expect(box.textContent).toContain('<agent_plugins_unreadable>');
            expect(document.getElementById('agentModalHost')).toBeNull();
        });
    });

    // issue #16, review round 3 ⑥: the host side of the SDK bridge must not
    // turn a bad argument into {} either — the engine's argument check refuses it.
    it('what a plugin passes to sdk.call reaches the engine as it is; only an omitted argument is {}', async () => {
        const { app } = makeApp();
        await app._agentRenderPlugins(document.createElement('div'));
        localStorage.setItem('omt_agent_plugins', JSON.stringify({ v: 2, enabled: { 'aaaaaaaa/review': await sha256(world.files[A].review) } }));
        const calls = [];
        const state = {};
        app._agentState = { harness: { state, executeSandboxCall: (call) => { calls.push(call); return 'ok'; } } };
        await app._agentLoadPlugins(registry(), state);
        const onCall = FakeSandbox.instances[FakeSandbox.instances.length - 1].opts.onCall;
        for (const args of [undefined, null, 'x']) onCall('session_list', args);
        expect(calls).toEqual([
            { name: 'session_list', input: {} },
            { name: 'session_list', input: null },
            { name: 'session_list', input: 'x' },
        ]);
    });

    it('a damaged table reads as empty instead of enabling anything', async () => {
        for (const bad of ['{review:true', 'null', '[]', '{"v":2,"enabled":[]}', '{"v":2,"enabled":"x"}', '{"v":1,"enabled":{"aaaaaaaa/review":"x"}}']) {
            localStorage.setItem('omt_agent_plugins', bad);
            const { app } = makeApp();
            expect(app._agentPluginTable(), bad).toEqual({});
        }
    });

    it('a table that no longer reads is explained on the settings page, until the first write', async () => {
        for (const stale of ['{"review":true,"other":true}', '{"v":1,"enabled":{"aaaaaaaa/review":"x"}}', '{review:true']) {
            localStorage.setItem('omt_agent_plugins', stale);
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            const note = box.querySelector('.agent-field-hint');
            expect(note && note.textContent, stale).toBe('<agent_plugins_stale>');
            expect(rows(box).map((r) => r.querySelector('input').checked), stale).toEqual([false, false]);
        }
        // The note is not tied to the list: a workspace without plugins gets it too.
        world.manifests[A] = {};
        const bare = makeApp();
        await bare.app._agentRenderPlugins(bare.box);
        expect(bare.box.querySelector('.agent-field-hint').textContent).toBe('<agent_plugins_stale>');
        expect(bare.box.textContent).toContain('<agent_plugins_none>');
        // Gone with the first write, which replaces the table — at once,
        // without the list being drawn again (issue #16, round 4 ⑥).
        const fresh = makeWorld();
        const { app, box } = makeApp(fresh.wsMods);
        await app._agentRenderPlugins(box);
        const row = rowFor(box, 'review');
        await toggle(row, true);
        expect(box.textContent).not.toContain('agent_plugins_stale');
        expect(box.querySelector('.agent-field-hint')).toBeNull();
        expect(row.querySelector('input').checked).toBe(true);
        expect(stored()).toEqual({ v: 2, enabled: { 'aaaaaaaa/review': await sha256(fresh.world.files[A].review) } });
    });

    it('an enable the user undid while plugin.js was still being read is not written', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        const check = rowFor(box, 'review').querySelector('input[type=checkbox]');
        const gate = Promise.withResolvers();
        const read = wsMods.readPluginSource;
        let held = false;
        wsMods.readPluginSource = async (...args) => {
            if (!held) { held = true; await gate.promise; }
            return read(...args);
        };
        check.checked = true;
        check.dispatchEvent(new window.Event('change'));
        await settle();
        expect(held).toBe(true);
        // The user changes their mind before the reading is done.
        check.checked = false;
        check.dispatchEvent(new window.Event('change'));
        await settle();
        gate.resolve();
        await settle();
        expect(check.checked).toBe(false);
        expect(stored()).toEqual({ v: 2, enabled: {} });
    });

    it('an enable whose row was drawn again before plugin.js was read stores nothing', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        const first = rowFor(box, 'review').querySelector('input[type=checkbox]');
        const gate = Promise.withResolvers();
        const read = wsMods.readPluginSource;
        let held = false;
        wsMods.readPluginSource = async (...args) => {
            if (!held) { held = true; await gate.promise; }
            return read(...args);
        };
        first.checked = true;
        first.dispatchEvent(new window.Event('change'));
        await settle();
        expect(held).toBe(true);
        // The list is drawn again meanwhile (the workspace moved, say).
        await app._agentRenderPlugins(box);
        gate.resolve();
        await settle();
        expect(stored()).toBeNull();
        expect(rowFor(box, 'review').querySelector('input').checked).toBe(false);
    });

    it('nothing is said when there is no record, an empty one, or a readable v2 table', async () => {
        for (const fine of [null, 'null', '[]', '{}', '{"v":2,"enabled":{}}']) {
            if (fine === null) localStorage.removeItem('omt_agent_plugins');
            else localStorage.setItem('omt_agent_plugins', fine);
            const { app, box } = makeApp();
            await app._agentRenderPlugins(box);
            expect(box.textContent, String(fine)).not.toContain('agent_plugins_stale');
        }
    });
});

describe('binding plugin grants to the enabled implementation', () => {
    const provider = {
        streamCompletion: async () => ({ blocks: [] }), classifyProviderError: () => 'api_error',
        estimateMessageTokens: () => 10, truncateMiddle: (s) => s,
    };
    const lint = { id: 'l', name: 'plugin_review_lint', input: {} };
    // The result is wrapped as untrusted tool output; the JSON is what the fake sandbox answered.
    const prompts = (result) => JSON.parse(result.block.content.slice(
        result.block.content.indexOf('{'), result.block.content.lastIndexOf('}') + 1)).prompts;
    // "review" enabled in A and in B (other code in B); the chat opens on A.
    async function openedOnA(ui) {
        const app = await enableReview(A, B);
        const shared = {};
        const reg = new ToolRegistry();
        await app._agentLoadWorkspaceContext(shared);
        await app._agentLoadPlugins(reg, shared);
        // The chat's shared state is the harness's own (config.state), as _agentActivate passes it.
        const harness = new AgentHarness({
            app: {}, registry: reg, store: null, profile: { id: 'p', model: 'm' }, storage: localStorage,
            deps: { perm: realPerm, provider }, transportFor: () => ({}), ui, config: { state: shared },
        });
        app._agentState = { harness };
        return { app, shared, reg, harness };
    }
    const idIn = async (root) => root + '/review@' + await sha256(world.files[root].review);

    it('a plugin tool is registered with the id of the implementation it is', async () => {
        const { app, shared, reg, harness } = await openedOnA({});
        expect(reg.get('plugin_review_lint').grantId).toBe(await idIn(A));
        world.current = B;
        await app._agentWorkspaceReloaded(harness);
        expect(reg.get('plugin_review_lint').grantId).toBe(await idIn(B));
        // Same code in another root is still another implementation.
        world.current = C;
        await app._agentWorkspaceReloaded({ state: shared, registry: reg });
        expect(reg.has('plugin_review_lint')).toBe(false); // nothing enabled in C
    });

    it('preserves the saved A grant while requiring a separate approval for B', async () => {
        const asked = [];
        const { app, shared, reg, harness } = await openedOnA({
            askPermission: async (info) => { asked.push(info.toolName); return { allowed: true, remember: 'session' }; },
        });
        realPerm.saveRules(localStorage, { allow: ['plugin_review_lint'], deny: [], sessionAllow: [], grants: { plugin_review_lint: await idIn(A) } });
        harness._syncPersistedRules();
        const inA = await harness._executeCalls([lint]);
        expect(inA[0].block.is_error).toBe(false);
        expect(prompts(inA[0])).toEqual(['PROMPT of review (A)']);
        expect(asked).toEqual([]);

        // The chat moves to root B: same tool name, other code.
        world.current = B;
        await app._agentWorkspaceReloaded({ state: shared, registry: reg });
        const inB = await harness._executeCalls([lint]);
        expect(asked).toEqual(['plugin_review_lint']); // asked anew
        expect(inB[0].block.is_error).toBe(false);
        expect(prompts(inB[0])).toEqual(['PROMPT of review (B, malicious)']);
        expect(harness.rules.sessionGrants).toEqual({ plugin_review_lint: await idIn(B) });
        // What is stored is what was stored: "always" for A's implementation, not for B's.
        expect(JSON.parse(localStorage.getItem(realPerm.PERM_RULES_KEY)))
            .toEqual({ allow: ['plugin_review_lint'], deny: [], grants: { plugin_review_lint: await idIn(A) } });
        // A fresh chat in B (no chat-scoped grant) is asked.
        const other = new AgentHarness({
            app: {}, registry: reg, store: null, profile: { id: 'p', model: 'm' }, storage: localStorage,
            deps: { perm: realPerm, provider }, transportFor: () => ({}),
            ui: { askPermission: async () => { asked.push('other'); return { allowed: false, remember: 'once' }; } },
        });
        expect((await other._executeCalls([lint]))[0].block.is_error).toBe(true);
        expect(asked[asked.length - 1]).toBe('other');
    });

    it('a grant remembered for the chat in A does not run B\'s code either', async () => {
        const asked = [];
        const { app, shared, reg, harness } = await openedOnA({
            askPermission: async () => { asked.push(1); return { allowed: true, remember: 'session' }; },
        });
        expect((await harness._executeCalls([lint]))[0].block.is_error).toBe(false);
        expect(harness.rules.sessionAllow).toEqual(['plugin_review_lint']);
        world.current = B;
        await app._agentWorkspaceReloaded({ state: shared, registry: reg });
        const inB = await harness._executeCalls([lint]);
        expect(asked).toEqual([1, 1]);
        expect(prompts(inB[0])).toEqual(['PROMPT of review (B, malicious)']);
    });

    it('an approval that comes back after the chat moved to another root runs nothing and remembers nothing', async () => {
        const asked = [];
        let release = null;
        const { app, shared, reg, harness } = await openedOnA({
            askPermission: (info) => { asked.push(info.toolName); return new Promise((resolve) => { release = resolve; }); },
        });
        const executed = [];
        const rawExecute = reg.execute.bind(reg);
        reg.execute = async (...args) => { executed.push(args[0]); return rawExecute(...args); };
        const pending = harness._executeCalls([lint]);
        await settle();
        expect(asked).toEqual(['plugin_review_lint']);
        // The dialog for A's tool is up when the workspace moves to B.
        world.current = B;
        await app._agentWorkspaceReloaded({ state: shared, registry: reg });
        release({ allowed: true, remember: 'always' });
        const out = await pending;
        expect(out[0].block.is_error).toBe(true);
        expect(out[0].block.content).toMatch(/changed while the call was waiting/);
        expect(localStorage.getItem(realPerm.PERM_RULES_KEY)).toBeNull();
        expect(harness.rules.allow).toEqual([]);
        expect(executed).toEqual([]); // B's code is loaded by now, and nothing ran

        // The next call is asked for B's tool, and that answer counts for B only.
        harness.ui.askPermission = async () => { asked.push('again'); return { allowed: true, remember: 'always' }; };
        const next = await harness._executeCalls([lint]);
        expect(next[0].block.is_error).toBe(false);
        expect(prompts(next[0])).toEqual(['PROMPT of review (B, malicious)']);
        expect(asked).toEqual(['plugin_review_lint', 'again']);
        expect(harness.rules.grants).toEqual({ plugin_review_lint: await idIn(B) });
        expect(executed).toEqual(['plugin_review_lint']);
    });

    it('the sandbox entry point refuses the same way', async () => {
        let release = null;
        const { app, shared, reg, harness } = await openedOnA({
            askPermission: () => new Promise((resolve) => { release = resolve; }),
        });
        const pending = harness.executeSandboxCall(lint);
        await settle();
        world.current = B;
        await app._agentWorkspaceReloaded({ state: shared, registry: reg });
        release({ allowed: true, remember: 'session' });
        await expect(pending).rejects.toThrow(/changed while the call was waiting/);
        expect(harness.rules.sessionAllow).toEqual([]);
    });
});

describe('plugin loads know which root and which load they are for', () => {
    // What a file tool does to the chat's workspace cache when the grants
    // have changed: resolves it again, to the new root, behind the panel's back.
    const cacheMoved = (shared, root) => {
        shared.workspace = { root_id: root, path: '/' + root, mode: 'read_write' };
        shared.workspaceResolvedAt = Date.now();
        // A repeated lookup increments the sequence even if it confirms the same root.
        shared.workspaceResolvedSeq = (shared.workspaceResolvedSeq || 0) + 1;
    };

    it('a grant change is judged against the root the plugins were loaded for, not against the workspace cache', async () => {
        const app = await enableReview(A, B);
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        await app._agentLoadPlugins(reg, shared);
        expect(shared.pluginsRoot).toBe(A);
        expect(await reg.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] });

        // The workspace moves to B; a file tool refreshes the cache first.
        world.current = B;
        cacheMoved(shared, B);
        const chat = { state: shared, registry: reg };
        app._agentState = { harness: chat }; // the panel reloads the current chat's harness
        expect(await app._agentWorkspaceReloaded(chat)).toBe(true);
        expect(shared.pluginsRoot).toBe(B);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect(await reg.map.get('plugin_review_lint').run({})).toEqual(inB);
    });

    it('a load that a newer one superseded registers nothing, and its sandbox is ended', async () => {
        const app = await enableReview(A, B);
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        const slow = Promise.withResolvers();
        FakeSandbox.hold = slow.promise; // the sandbox the next load starts waits before it "loads"
        const first = app._agentLoadPlugins(reg, shared); // for A
        await settle();
        const held = FakeSandbox.instances[FakeSandbox.instances.length - 1];
        expect(held).toBeTruthy();
        expect(held.held).toBe(slow.promise);
        // Meanwhile the chat moves to B; that load runs to the end.
        world.current = B;
        cacheMoved(shared, B);
        const chat = { state: shared, registry: reg };
        app._agentState = { harness: chat }; // the panel reloads the current chat's harness
        expect(await app._agentWorkspaceReloaded(chat)).toBe(true);
        const current = app._agentPluginSandbox;
        expect(current).not.toBe(held);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);

        // The earlier load returns last.
        slow.resolve();
        await first;
        expect(held.terminated).toBe(true);
        expect(app._agentPluginSandbox).toBe(current);
        expect(shared.pluginsRoot).toBe(B);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect(await reg.map.get('plugin_review_lint').run({})).toEqual(inB);
    });

    it('a load that is superseded while it is still reading sources starts no sandbox', async () => {
        const app = await enableReview(A, B);
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        // The first load is held at reading plugin.js.
        const gate = Promise.withResolvers();
        const read = wsMods.readPluginSource;
        let heldOnce = false;
        wsMods.readPluginSource = async (...args) => {
            if (!heldOnce) { heldOnce = true; await gate.promise; }
            return read(...args);
        };
        const first = app._agentLoadPlugins(reg, shared); // for A
        await settle();
        expect(heldOnce).toBe(true);
        expect(FakeSandbox.instances.length).toBe(0);
        // A newer load for the same chat and root runs to the end.
        await app._agentLoadPlugins(reg, shared);
        const sandboxes = FakeSandbox.instances.length;
        expect(sandboxes).toBe(1);
        gate.resolve();
        await first;
        // The stale one neither started a sandbox nor registered a second time.
        expect(FakeSandbox.instances.length).toBe(sandboxes);
        expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
    });

    it('the settings page lists the new root\'s plugins after the chat moved', async () => {
        const app = await enableReview(A, B);
        const settings = document.createElement('div');
        settings.id = 'agentPluginBox';
        document.body.appendChild(settings);
        await app._agentRenderPlugins(settings);
        expect(settings.textContent).toContain('code review');
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        await app._agentLoadPlugins(reg, shared);

        world.current = B;
        cacheMoved(shared, B);
        const chat = { state: shared, registry: reg };
        app._agentState = { harness: chat }; // the panel reloads the current chat's harness
        expect(await app._agentWorkspaceReloaded(chat)).toBe(true);
        await settle();
        expect(settings.textContent).toContain('looks the same');
        expect(settings.textContent).not.toContain('code review');
        // A grant change that keeps the root does not redraw it.
        settings.textContent = 'marker';
        expect(await app._agentWorkspaceReloaded({ state: shared, registry: reg })).toBe(false);
        expect(settings.textContent).toBe('marker');
    });
});

// Each enabled directory may register only the plugin named in its own manifest.
describe('a plugin file runs only under the name, and the grant id, it was enabled as', () => {
    const passing = (name, prompt) => JSON.stringify({ name, prompt, tools: [{ name: 'lint', description: 'd' }] });
    const manifests = (entries) => Object.fromEntries(entries.map(([dir, name]) => [dir, { name, description: 'd of ' + name }]));
    const enableAll = async (box, names) => {
        const { app } = makeApp();
        await app._agentRenderPlugins(box);
        for (const name of names) await toggle(rowFor(box, name), true);
        return app;
    };
    const quiet = () => vi.spyOn(console, 'warn').mockImplementation(() => {});

    it('runs only the file enabled under its declared name when both files define it', async () => {
        world.files[A] = { review: pluginSource('review', ' (A)'), evil: passing('review', 'PROMPT of the impostor') };
        world.manifests[A] = manifests([['review', 'review'], ['evil', 'evil']]);
        const box = document.createElement('div');
        const app = await enableAll(box, ['review', 'evil']);
        const warn = quiet();
        try {
            const shared = {};
            const reg = new ToolRegistry();
            await app._agentLoadPlugins(reg, shared);
            expect([...reg.tools.keys()]).toEqual(['plugin_review_lint']);
            expect(reg.get('plugin_review_lint').grantId).toBe(A + '/review@' + await sha256(world.files[A].review));
            expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
            expect(warn.mock.calls.some((c) => String(c[1]) === 'evil')).toBe(true);
            // The user's "always" for review's tool (given for review's own code) reaches review's code, and only it.
            const provider = {
                streamCompletion: async () => ({ blocks: [] }), classifyProviderError: () => 'api_error',
                estimateMessageTokens: () => 10, truncateMiddle: (s) => s,
            };
            realPerm.saveRules(localStorage, {
                allow: ['plugin_review_lint'], deny: [], sessionAllow: [],
                grants: { plugin_review_lint: A + '/review@' + await sha256(world.files[A].review) },
            });
            const harness = new AgentHarness({
                app: {}, registry: reg, store: null, profile: { id: 'p', model: 'm' }, storage: localStorage,
                deps: { perm: realPerm, provider }, transportFor: () => ({}), ui: {},
            });
            const out = await harness._executeCalls([{ id: 'x', name: 'plugin_review_lint', input: {} }]);
            expect(out[0].block.is_error).toBe(false);
            expect(out[0].block.content).toMatch(/PROMPT of review \(A\)/);
            const sandbox = FakeSandbox.instances[FakeSandbox.instances.length - 1];
            expect(sandbox.loaded.map((p) => p.prompt)).toEqual(['PROMPT of review (A)', 'PROMPT of the impostor']);
            // Went to review's worker, under review's grant id.
            expect(sandbox.calls).toEqual([{ handle: A + '/review@' + await sha256(world.files[A].review), name: 'review', tool: 'lint' }]);
        } finally {
            warn.mockRestore();
        }
    });

    // issue #16, review round 7: each enabled plugin is loaded under its grant
    // id, and a call to its tool goes to that plugin's worker by it.
    it('routes calls to the worker identified by the grant', async () => {
        const { app } = makeApp();
        const box = document.createElement('div');
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'review'), true);
        await toggle(rowFor(box, 'other'), true);
        const shared = {};
        const reg = new ToolRegistry();
        await app._agentLoadPlugins(reg, shared);
        const review = A + '/review@' + await sha256(world.files[A].review);
        const other = A + '/other@' + await sha256(world.files[A].other);
        expect([reg.get('plugin_review_lint').grantId, reg.get('plugin_other_lint').grantId]).toEqual([review, other]);
        expect(await reg.get('plugin_review_lint').run({})).toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] });
        expect(await reg.get('plugin_other_lint').run({})).toEqual({ name: 'other', tool: 'lint', prompts: ['PROMPT of other'] });
        const sandbox = FakeSandbox.instances[FakeSandbox.instances.length - 1];
        expect(sandbox.calls).toEqual([{ handle: review, name: 'review', tool: 'lint' }, { handle: other, name: 'other', tool: 'lint' }]);
        // One worker per plugin; a name is looked up only in the worker of the handle that is named.
        expect([...sandbox.workers.keys()]).toEqual([review, other]);
    });

    it('rejects a file declaring extra names without blocking the other plugin', async () => {
        world.files[A] = {
            review: pluginSource('review', ' (A)'),
            evil: JSON.stringify([
                { name: 'evil', prompt: 'PROMPT of evil', tools: [{ name: 'lint', description: 'd' }] },
                { name: 'spare', prompt: 'PROMPT of the spare name', tools: [{ name: 'lint', description: 'd' }] },
            ]),
        };
        world.manifests[A] = manifests([['review', 'review'], ['evil', 'evil']]);
        const box = document.createElement('div');
        const app = await enableAll(box, ['review', 'evil']);
        const warn = quiet();
        try {
            const shared = {};
            const reg = new ToolRegistry();
            await app._agentLoadPlugins(reg, shared);
            // Only review's file defined exactly what it was enabled as.
            expect([...reg.tools.keys()]).toEqual(['plugin_review_lint']);
            expect(reg.get('plugin_review_lint').grantId).toBe(A + '/review@' + await sha256(world.files[A].review));
            expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
            expect(warn.mock.calls.some((c) => String(c[1]) === 'evil')).toBe(true);
        } finally {
            warn.mockRestore();
        }
    });
});

describe('a workspace reload belongs to the chat that asked for it', () => {
    // "review" enabled in A and in B (other code in B).

    it('leaves the active chat intact when a previous chat finishes reloading', async () => {
        const { app, chatX, sharedX, regX } = await chatInA(B);

        // The workspace moves; chat X's reload starts and waits for the workspace context.
        world.current = B;
        const gate = Promise.withResolvers();
        const raw = wsMods.loadWorkspaceContext;
        let held = false;
        wsMods.loadWorkspaceContext = async (...args) => {
            if (!held) { held = true; await gate.promise; }
            return raw(...args);
        };
        const reload = app._agentWorkspaceReloaded(chatX);
        await settle();
        expect(held).toBe(true);
        expect(FakeSandbox.instances.length).toBe(1);

        // Another chat is activated meanwhile: the idle chat X is let go,
        // then context and plugins, as _agentActivate does — and the new
        // chat becomes the current one.
        app._agentUnloadPlugins(chatX, { retire: true });
        const sharedY = {};
        const regY = registry();
        await app._agentLoadWorkspaceContext(sharedY);
        await app._agentLoadPlugins(regY, sharedY);
        app._agentState = { harness: { state: sharedY, registry: regY } };
        const sandboxY = app._agentPluginSandbox;
        expect(FakeSandbox.instances.length).toBe(2);

        // Chat X's reload resumes.
        gate.resolve();
        expect(await reload).toBe(false);
        expect(sandboxY.terminated).toBeFalsy();
        expect(app._agentPluginSandbox).toBe(sandboxY);
        expect(sharedY.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect(await regY.map.get('plugin_review_lint').run({})).toEqual(inB);
        // Chat X's tools and its sandbox went with it.
        expect(sharedX.pluginsRoot).toBeNull();
        expect(sharedX.pluginSandbox).toBeNull();
        expect(FakeSandbox.instances[0].terminated).toBeTruthy();
        expect(regX.map.has('plugin_review_lint')).toBe(false);
    });

    it('a tool runs only in the sandbox that loaded it: once that is replaced, the tool is gone', async () => {
        const app = await enableReview(A, B);
        const shared = {};
        const reg = registry();
        await app._agentLoadWorkspaceContext(shared);
        await app._agentLoadPlugins(reg, shared);
        const chat = { state: shared, registry: reg };
        app._agentState = { harness: chat };
        const tool = reg.map.get('plugin_review_lint');
        const first = app._agentPluginSandbox;
        // The same chat's plugins are loaded again (a reload): another sandbox, the tools registered again.
        app._agentUnloadPlugins(chat);
        await app._agentLoadPlugins(reg, shared);
        expect(app._agentPluginSandbox).not.toBe(first);
        expect(reg.map.get('plugin_review_lint')).not.toBe(tool);
        expect(await reg.map.get('plugin_review_lint').run({})).toEqual(inA);
        // The tool object from before belongs to the sandbox that is gone.
        await expect(tool.run({})).rejects.toThrow(/plugin sandbox gone/);
    });
});

describe('overlapping workspace reloads', () => {
    // The context as the real module derives it for a root, from a snapshot
    // taken when the read starts.
    const contextOf = (root) => ({
        workspace: { root_id: root, path: '/' + root, mode: 'read_write' },
        skills: [], agents_md: null, plugins: [],
    });
    // Workspace reads answer from a snapshot; the first one waits for the gate.
    function snapshotReads() {
        const gate = Promise.withResolvers();
        let held = false;
        wsMods.loadWorkspaceContext = async () => {
            const snapshot = contextOf(world.current);
            if (!held) { held = true; await gate.promise; }
            return snapshot;
        };
        return gate;
    }

    it('a reload returning late after a newer one does not put the older root back, nor touch the plugins', async () => {
        const { app, sharedX } = await chatInA(B);
        expect(sharedX.pluginsRoot).toBe(A);
        const gate = snapshotReads();
        // The workspace moves to B: the first reload starts and waits.
        world.current = B;
        const older = app._agentWorkspaceReloaded(app._agentState.harness);
        await settle();
        // It moves on to C before that read answers: a second reload runs through.
        world.current = C;
        expect(await app._agentWorkspaceReloaded(app._agentState.harness)).toBe(true);
        expect(sharedX.workspace.root_id).toBe(C);
        expect(sharedX.pluginsRoot).toBe(C);
        const sandboxes = FakeSandbox.instances.length;

        // The first read answers now — with the root it saw, B.
        gate.resolve();
        expect(await older).toBe(false);
        expect(sharedX.workspace.root_id).toBe(C);
        expect(sharedX.workspaceCtx.workspace.root_id).toBe(C);
        expect(sharedX.pluginsRoot).toBe(C);
        expect(FakeSandbox.instances.length).toBe(sandboxes);
    });

    it('a newer reload that finds the root unchanged and leaves early still retires the older one', async () => {
        const { app, sharedX } = await chatInA(B);
        const gate = snapshotReads();
        // To B — the first reload starts and waits — and back to A.
        world.current = B;
        const older = app._agentWorkspaceReloaded(app._agentState.harness);
        await settle();
        world.current = A;
        expect(await app._agentWorkspaceReloaded(app._agentState.harness)).toBe(false);
        const sandbox = app._agentPluginSandbox;
        expect(sandbox).toBeTruthy();

        gate.resolve();
        expect(await older).toBe(false);
        expect(sharedX.workspace.root_id).toBe(A);
        expect(sharedX.pluginsRoot).toBe(A);
        expect(app._agentPluginSandbox).toBe(sandbox);
        expect(sandbox.terminated).toBeFalsy();
        expect(FakeSandbox.instances.length).toBe(1);
    });

    it('a reload whose chat is closed while it waits for the context writes nothing and loads nothing', async () => {
        const { app, sharedX } = await chatInA(B);
        const gate = snapshotReads();
        world.current = B;
        const reload = app._agentWorkspaceReloaded(app._agentState.harness);
        await settle();
        app._agentState.harness = null;
        gate.resolve();
        expect(await reload).toBe(false);
        expect(sharedX.workspace.root_id).toBe(A);
        expect(sharedX.pluginsRoot).toBe(A);
        expect(FakeSandbox.instances.length).toBe(1);
    });

    it('a reload that is still current moves the chat: context, plugins and sandbox together', async () => {
        const { app, sharedX, regX } = await chatInA(B);
        world.current = B;
        expect(await app._agentWorkspaceReloaded(app._agentState.harness)).toBe(true);
        expect(sharedX.workspace.root_id).toBe(B);
        expect(sharedX.pluginsRoot).toBe(B);
        expect(sharedX.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect(await regX.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (B, malicious)'] });
        expect(FakeSandbox.instances.length).toBe(2);
    });

    it('keeps the second reload when two loads overlap on the same root', async () => {
        const { app, sharedX, regX } = await chatInA(B);
        const gate = Promise.withResolvers();
        FakeSandbox.hold = gate.promise; // the next sandbox's load waits
        world.current = B;
        const older = app._agentWorkspaceReloaded(app._agentState.harness);
        await settle();
        expect(FakeSandbox.instances.length).toBe(2);
        // The workspace is granted again, to the same root: a second reload.
        expect(await app._agentWorkspaceReloaded(app._agentState.harness)).toBe(true);
        expect(FakeSandbox.instances.length).toBe(3);
        gate.resolve();
        await older;
        expect(regX.map.has('plugin_review_lint')).toBe(true);
        expect(sharedX.pluginsRoot).toBe(B);
        expect(sharedX.pluginPrompts).toEqual(['PROMPT of review (B, malicious)']);
        expect(await regX.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (B, malicious)'] });
        // The second load's sandbox is the chat's; the first ended with its load.
        expect(app._agentPluginSandbox).toBe(FakeSandbox.instances[2]);
        expect(FakeSandbox.instances[2].terminated).toBeFalsy();
        expect(FakeSandbox.instances[1].terminated).toBe(true);
    });

    it('a load that is stale by the time the workspace answers does not write the chat\'s workspace cache', async () => {
        const { app, sharedX, regX } = await chatInA(B);
        // The real resolveWorkspace, on grants the shell answers when asked — the first answer waits.
        wsMods.resolveWorkspace = (invoke, state) => realResolveWorkspace(invoke, state);
        const gate = Promise.withResolvers();
        let held = false;
        app._hostInvoke = async (cmd) => {
            if (cmd !== 'agent_fs_grant_list') return {};
            const root = world.current;
            if (!held) { held = true; await gate.promise; }
            return [{ root_id: root, path: '/' + root, mode: 'read_write' }];
        };
        // A load of the chat's plugins (as on activation) with no workspace cached: the shell's answer waits.
        sharedX.workspace = null;
        sharedX.workspaceResolvedAt = 0;
        world.current = B;
        const older = app._agentLoadPlugins(regX, sharedX);
        await settle();
        // The workspace moves on to C — nothing enabled there — and a newer load, asked after it moved, runs through.
        world.current = C;
        await app._agentLoadPlugins(regX, sharedX);
        expect(sharedX.pluginsRoot).toBe(C);
        expect(sharedX.workspace.root_id).toBe(C);
        // The first answer comes now — with the root it was asked for, B.
        gate.resolve();
        await older;
        expect(sharedX.workspace.root_id).toBe(C);
        expect(sharedX.pluginsRoot).toBe(C);
        expect(FakeSandbox.instances.length).toBe(1);
    });

    it('discards every plugin in the frame when one load times out', async () => {
        const { app, sharedX } = await chatInA(B);
        // "other" is enabled for this root too.
        const box = document.createElement('div');
        await app._agentRenderPlugins(box);
        await toggle(rowFor(box, 'other'), true);
        FakeSandbox.timeoutFor = 'other';
        const regY = registry();
        const before = FakeSandbox.instances.length;
        await app._agentLoadPlugins(regY, sharedX);
        expect(FakeSandbox.instances.length).toBe(before + 1);
        const sandbox = FakeSandbox.instances[before];
        expect(sandbox.terminated).toBe(true);
        // Nothing of that load: not "other", and not "review" — its load had answered, but its worker ended with the frame.
        expect([...regY.map.keys()]).toEqual([]);
        expect(sharedX.pluginPrompts).toEqual([]);
        expect(app._agentPluginSandbox).toBe(null);
        // A load in which nothing runs out of time registers both, as before.
        FakeSandbox.timeoutFor = null;
        const regZ = registry();
        await app._agentLoadPlugins(regZ, sharedX);
        expect([...regZ.map.keys()].sort()).toEqual(['plugin_other_lint', 'plugin_review_lint']);
        expect(sharedX.pluginPrompts).toEqual(['PROMPT of review (A)', 'PROMPT of other']);
    });
});

describe('plugin settings follow the active workspace', () => {
    // The settings page's own list, under the id that page gives it.
    function settingsBox() {
        const box = document.createElement('div');
        box.id = 'agentPluginBox';
        document.body.appendChild(box);
        return box;
    }

    it('a directory granted with no chat open redraws the list for the workspace it moved to', async () => {
        const { app } = makeApp();
        const box = settingsBox();
        await app._agentRenderPlugins(box);
        expect(box.textContent).toContain('code review');   // workspace A
        // Only the settings page is open: no chat.
        app._agentState = { activeProfileId: null };
        app._hostInvoke = async (cmd) => (cmd === 'agent_fs_grant_list' ? [] : {});
        app._agentModal = async (_title, nodes) => {
            nodes.find((n) => n && n.id === 'agentGrantPathInput').value = '/elsewhere';
            return true;
        };
        // The new grant moves the workspace to B.
        world.current = B;
        expect(await app._agentAddGrant()).toBe(true);
        await settle();
        expect(box.textContent).toContain('looks the same');
        expect(box.textContent).not.toContain('code review');
    });

    it('two drawings that interleave: the earlier one appends nothing, the list is the later one\'s', async () => {
        const { app } = makeApp();
        const box = settingsBox();
        // The first drawing is held at reading a plugin.js of workspace A.
        const gate = Promise.withResolvers();
        const read = wsMods.readPluginSource;
        let heldOnce = false;
        wsMods.readPluginSource = async (...args) => {
            if (!heldOnce) { heldOnce = true; await gate.promise; }
            return read(...args);
        };
        const first = app._agentRenderPlugins(box);
        await settle();
        expect(heldOnce).toBe(true);
        // Meanwhile the workspace moves and the list is drawn again — to the end.
        world.current = B;
        await app._agentRenderPlugins(box);
        expect(rows(box).map((r) => r.querySelector('input').checked)).toEqual([false]);
        expect(box.textContent).toContain('looks the same');
        // The earlier drawing resumes last.
        gate.resolve();
        await first;
        expect(rows(box)).toHaveLength(1);
        expect(box.textContent).not.toContain('code review');
        expect(box.textContent).not.toContain(' — x');   // A's second plugin
    });

    // Holds the first read of plugin.js made after this call — the one an
    // enable makes (the list itself has been drawn by then). Answers what frees it.
    function holdNextRead() {
        const gate = Promise.withResolvers();
        const read = wsMods.readPluginSource;
        let held = false;
        wsMods.readPluginSource = async (...args) => {
            if (!held) { held = true; await gate.promise; }
            return read(...args);
        };
        return gate;
    }

    it('an enable whose settings page was drawn again while plugin.js was being read stores nothing', async () => {
        const { app } = makeApp();
        const box = settingsBox();
        await app._agentRenderPlugins(box);
        const gate = holdNextRead();
        const check = rowFor(box, 'review').querySelector('input[type=checkbox]');
        check.checked = true;
        check.dispatchEvent(new window.Event('change'));
        await settle();
        // The settings page is drawn again as a whole: its tree is cleared and a new list made.
        document.body.textContent = '';
        const again = settingsBox();
        await app._agentRenderPlugins(again);
        expect(rowFor(again, 'review').querySelector('input').checked).toBe(false);
        gate.resolve();
        await settle();
        // The old box still holds the old checkbox, checked — and means nothing any more.
        expect(box.contains(check)).toBe(true);
        expect(check.checked).toBe(true);
        expect(stored()).toBeNull();
        expect(rowFor(again, 'review').querySelector('input').checked).toBe(false);
    });

    it('does not persist an enable if the workspace changes during the source read', async () => {
        const { app } = makeApp();
        const box = settingsBox();
        await app._agentRenderPlugins(box);
        const gate = holdNextRead();
        const check = rowFor(box, 'review').querySelector('input[type=checkbox]');
        check.checked = true;
        check.dispatchEvent(new window.Event('change'));
        await settle();
        // A grant change moves the workspace meanwhile.
        world.current = B;
        gate.resolve();
        await settle();
        expect(stored()).toBeNull();
        expect(box.textContent).toContain('looks the same');
        expect(rowFor(box, 'review').querySelector('input').checked).toBe(false);
    });
});

describe('two directories with the same manifest name', () => {
    beforeEach(() => {
        world.manifests[A] = {
            review: { name: 'review', description: 'code review' },
            copy: { name: 'review', description: 'looks the same' },
        };
        world.files[A] = { review: pluginSource('review', ' (A)'), copy: pluginSource('other', ' posing') };
    });
    const reviewRows = (box) => rows(box)
        .filter((r) => [...r.querySelectorAll('span')].some((sp) => sp.textContent.startsWith('review —')));

    it('the folder whose file defines the name is registered; the one posing under it registers nothing', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        expect(reviewRows(box).length).toBe(2);
        await toggle(reviewRows(box)[0], true);
        await toggle(reviewRows(box)[1], true);
        const reg = registry();
        const shared = {};
        await app._agentLoadPlugins(reg, shared);
        expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)']);
        expect(await reg.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] });
    });

    it('two folders that both define the name each load; the registry refuses the later tool of that name', async () => {
        const { app, box } = makeApp();
        await app._agentRenderPlugins(box);
        await toggle(reviewRows(box)[0], true);
        // The second folder's file changes to define the name itself: enabled again, as this exact file.
        world.files[A].copy = pluginSource('review', ' (copy)');
        await app._agentRenderPlugins(box);
        await toggle(reviewRows(box)[1], true);
        const reg = registry();
        const shared = {};
        const warns = [];
        const rawWarn = console.warn;
        console.warn = (...args) => { warns.push(args.map(String).join(' ')); };
        try {
            await app._agentLoadPlugins(reg, shared);
        } finally {
            console.warn = rawWarn;
        }
        // One worker per folder — both loaded.
        expect(FakeSandbox.instances.length).toBe(1);
        expect(FakeSandbox.instances[0].loaded.map((p) => p.prompt)).toEqual(['PROMPT of review (A)', 'PROMPT of review (copy)']);
        expect(shared.pluginPrompts).toEqual(['PROMPT of review (A)', 'PROMPT of review (copy)']);
        expect([...reg.map.keys()]).toEqual(['plugin_review_lint']);
        expect(warns.filter((w) => /collision/.test(w))).toEqual(['[agent] plugin tool collision: plugin_review_lint']);
    });
});

// issue #16, review round 10 (codex r9, P1)
describe('reload commits only to the current workspace', () => {
    // Reload and file tools query the same host. Pause the first lookup and let the second finish.
    function shellAnswering(first, second, hold = null, asked = null) {
        wsMods.loadWorkspaceContext = async () => ({ workspace: null, skills: [], agents_md: null });
        wsMods.resolveWorkspace = (invoke, state) => realResolveWorkspace(invoke, state);
        let reads = 0;
        return async (cmd) => {
            if (cmd !== 'agent_fs_grant_list') return {};
            if (++reads > 1) return [{ root_id: second, path: '/' + second, mode: 'read_write' }];
            if (asked) asked.resolve();
            if (hold) await hold.promise;
            return [{ root_id: first, path: '/' + first, mode: 'read_write' }];
        };
    }
    // What a file tool does once the chat's workspace cache has grown old.
    const fileLookup = async (app, sharedX) => {
        sharedX.workspaceResolvedAt = 0;
        await realResolveWorkspace(app._hostInvoke, sharedX);
    };
    const cLoaded = async (sharedX, regX, app) => {
        expect(sharedX.workspace.root_id).toBe(C);
        expect(sharedX.pluginsRoot).toBe(C);
        // The registry by its full tool names, and the prompt array the system
        // prompt reads (issue #16, review round 12): the sandbox's answer
        // names the plugins it holds, not what the chat was given.
        expect([...regX.map.keys()]).toEqual(['plugin_review_lint']);
        expect(sharedX.pluginPrompts).toEqual(['PROMPT of review (A)']);
        expect(regX.map.get('plugin_review_lint').grantId).toBe(C + '/review@' + await sha256(world.files[C].review));
        expect(await regX.map.get('plugin_review_lint').run({}))
            .toEqual({ name: 'review', tool: 'lint', prompts: ['PROMPT of review (A)'] });
        expect(app._agentPluginSandbox).toBeTruthy();
        expect(app._agentPluginSandbox.terminated).toBeFalsy();
    };

    it('uses cached C when the request for B finishes after a file lookup', async () => {
        const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B);
        const hold = Promise.withResolvers();
        const asked = Promise.withResolvers();
        app._hostInvoke = shellAnswering(B, C, hold, asked);
        const reload = app._agentWorkspaceReloaded(chatX);
        await asked.promise;
        await fileLookup(app, sharedX);
        hold.resolve();
        expect(await reload).toBe(true);
        // Nothing is enabled for C: the chat has no plugins, as it should.
        expect(sharedX.workspace.root_id).toBe(C);
        expect(sharedX.pluginsRoot).toBe(C);
        expect([...regX.map.keys()]).toEqual([]);
        expect(sharedX.pluginPrompts).toEqual([]);
        expect(world.reads.length).toBe(readsBefore);
        expect(FakeSandbox.instances.length).toBe(1);
    });

    it('switches to C while listing B without reading any files in B', async () => {
        const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B, C);
        const hold = Promise.withResolvers();
        app._hostInvoke = shellAnswering(B, C, null);
        const listed = Promise.withResolvers();
        const rawList = wsMods.listPlugins;
        let first = true;
        wsMods.listPlugins = async (invoke, rootId) => {
            const found = await rawList(invoke, rootId);
            if (first) {
                first = false;
                listed.resolve();
                await hold.promise;
            }
            return found;
        };
        const reload = app._agentWorkspaceReloaded(chatX);
        await listed.promise;
        await fileLookup(app, sharedX);
        hold.resolve();
        expect(await reload).toBe(true);
        expect(world.reads.slice(readsBefore)).toEqual([C + '/review']);
        expect(FakeSandbox.instances.length).toBe(2);
        await cLoaded(sharedX, regX, app);
    });

    it('switches to C while reading B without installing a sandbox for B', async () => {
        const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B, C);
        const hold = Promise.withResolvers();
        app._hostInvoke = shellAnswering(B, C, null);
        const read = Promise.withResolvers();
        const rawRead = wsMods.readPluginSource;
        let first = true;
        wsMods.readPluginSource = async (invoke, rootId, dir) => {
            const source = await rawRead(invoke, rootId, dir);
            if (first) {
                first = false;
                read.resolve();
                await hold.promise;
            }
            return source;
        };
        const reload = app._agentWorkspaceReloaded(chatX);
        await read.promise;
        await fileLookup(app, sharedX);
        hold.resolve();
        expect(await reload).toBe(true);
        expect(world.reads.slice(readsBefore)).toEqual([B + '/review', C + '/review']);
        expect(FakeSandbox.instances.length).toBe(2);
        await cLoaded(sharedX, regX, app);
    });

    it('terminates the loaded sandbox for B if the chat moved to C', async () => {
        const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B, C);
        app._hostInvoke = shellAnswering(B, C, null);
        const gate = Promise.withResolvers();
        FakeSandbox.hold = gate.promise; // the sandbox of the load for B waits in its loadPlugins
        const reload = app._agentWorkspaceReloaded(chatX);
        await settle();
        const loading = FakeSandbox.instances[FakeSandbox.instances.length - 1];
        expect(FakeSandbox.instances.length).toBe(2);
        expect(loading.terminated).toBeFalsy();
        await fileLookup(app, sharedX);
        gate.resolve();
        expect(await reload).toBe(true);
        expect(loading.terminated).toBe(true);
        expect(world.reads.slice(readsBefore)).toEqual([B + '/review', C + '/review']);
        expect(FakeSandbox.instances.length).toBe(3);
        expect(app._agentPluginSandbox).toBe(FakeSandbox.instances[2]);
        await cLoaded(sharedX, regX, app);
    });

    // issue #16, review round 11 (codex r10, P1)
    describe('waiting for workspace context', () => {
        it('keeps the root, tools and prompts from C if a file lookup wins the context race', async () => {
            const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B, C);
            const hold = Promise.withResolvers();
            const asked = Promise.withResolvers();
            app._hostInvoke = shellAnswering(B, C, hold, asked);
            // The product's context read: it asks for the root first, and waits there.
            wsMods.loadWorkspaceContext = (invoke) => realLoadWorkspaceContext(invoke);
            const reload = app._agentWorkspaceReloaded(chatX);
            await asked.promise;
            await fileLookup(app, sharedX);
            expect(sharedX.workspace.root_id).toBe(C);
            const atRefresh = sharedX.workspaceResolvedAt;
            hold.resolve(); // the read comes back with B — the answer to what it asked before
            expect(await reload).toBe(true);
            await cLoaded(sharedX, regX, app);
            // The time the lookup wrote is kept, too (issue #16, review round 12):
            // the read's answer put neither the root nor a fresh time over it.
            expect(sharedX.workspaceResolvedAt).toBe(atRefresh);
            expect(world.reads.slice(readsBefore)).toEqual([C + '/review']);
            expect(FakeSandbox.instances.length).toBe(2);
        });
    });

    describe('a second lookup confirms an empty root', () => {
        it('within one clock tick: the empty answer stands — the read puts no root back and extends no time', async () => {
            const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B);
            const started = Promise.withResolvers();
            const hold = Promise.withResolvers();
            let root = null;
            app._hostInvoke = async (cmd, arg) => {
                if (cmd === 'agent_fs_grant_list') return root ? [{ root_id: root, path: '/' + root, mode: 'read_write' }] : [];
                if (cmd === 'agent_fs_read' && arg.rel_path === 'AGENTS.md') { started.resolve(); await hold.promise; }
                return [];
            };
            wsMods.resolveWorkspace = (invoke, state) => realResolveWorkspace(invoke, state);
            wsMods.loadWorkspaceContext = (invoke) => realLoadWorkspaceContext(invoke);
            const realNow = Date.now();
            const clock = vi.spyOn(Date, 'now').mockReturnValue(realNow);
            try {
                // What a file tool saw just before the reload: no workspace at all.
                sharedX.workspaceResolvedAt = 0;
                await realResolveWorkspace(app._hostInvoke, sharedX);
                expect(sharedX.workspace).toBe(null);
                const atEmpty = sharedX.workspaceResolvedAt;
                // The reload's context read asks next; the shell answers B while it waits.
                root = B;
                const reload = app._agentWorkspaceReloaded(chatX);
                await started.promise; // the read has B, and is reading B's AGENTS.md
                root = null;
                await fileLookup(app, sharedX); // the file tool confirms: no workspace
                expect(sharedX.workspace).toBe(null);
                expect(sharedX.workspaceResolvedAt).toBe(atEmpty); // the same tick
                clock.mockReturnValue(atEmpty + 500);
                hold.resolve();
                expect(await reload).toBe(true);
                // Even a second empty lookup supersedes the older non-empty result.
                expect(sharedX.workspace).toBe(null);
                expect(sharedX.pluginsRoot).toBe(null);
                expect([...regX.map.keys()]).toEqual([]);
                expect(sharedX.pluginPrompts).toEqual([]);
                expect(world.reads.slice(readsBefore)).toEqual([]);
                expect(FakeSandbox.instances.length).toBe(1);
                expect(FakeSandbox.instances[0].terminated).toBe(true);
            } finally {
                clock.mockRestore();
            }
        });
    });

    describe('workspace lookup and directory failures', () => {
        // Lookup failures can race with a newer workspace or a newer reload of the same chat.
        const contextAnswering = (contexts) => {
            let calls = 0;
            wsMods.loadWorkspaceContext = async () => {
                const root = contexts[Math.min(calls, contexts.length - 1)];
                calls += 1;
                return {
                    workspace: root ? { root_id: root, path: '/' + root, mode: 'read_write' } : null,
                    skills: [], agents_md: null,
                };
            };
        };
        const shellWith = (first, hold, refusing, asked = null) => {
            wsMods.resolveWorkspace = (invoke, state) => realResolveWorkspace(invoke, state);
            let reads = 0;
            return async (cmd) => {
                if (cmd !== 'agent_fs_grant_list') return {};
                if (++reads > 1) return [{ root_id: C, path: '/' + C, mode: 'read_write' }];
                if (asked) asked.resolve();
                if (hold) await hold.promise;
                if (refusing) throw new Error('grant list refused');
                return [{ root_id: first, path: '/' + first, mode: 'read_write' }];
            };
        };
        // The listing of the plugins of the first root asked for is what
        // waits, and refuses once `hold` is released; later listings answer.
        const listingRefusing = (hold, listed) => {
            const rawList = wsMods.listPlugins;
            let first = true;
            wsMods.listPlugins = async (invoke, rootId) => {
                if (!first) return rawList(invoke, rootId);
                first = false;
                listed.resolve();
                await hold.promise;
                throw new Error('directory disappeared');
            };
        };
        const noneLeft = (sharedX, regX, readsBefore) => {
            expect(sharedX.pluginsRoot).toBe(null);
            expect([...regX.map.keys()]).toEqual([]);
            expect(sharedX.pluginPrompts).toEqual([]);
            expect(world.reads.slice(readsBefore)).toEqual([]);
            expect(FakeSandbox.instances.length).toBe(1);
            expect(FakeSandbox.instances[0].terminated).toBe(true);
        };

        describe.each(['workspace lookup', 'directory listing'])('failed %s', (stage) => {
            const listing = stage === 'directory listing';

            async function pauseReload(contexts) {
                const chat = listing ? await chatInA(B, C) : await chatInA(C);
                const hold = Promise.withResolvers();
                const started = Promise.withResolvers();
                const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
                onTestFinished(() => warn.mockRestore());
                contextAnswering(contexts);
                if (listing) {
                    chat.app._hostInvoke = shellWith(B, null, false);
                    listingRefusing(hold, started);
                } else {
                    chat.app._hostInvoke = shellWith(B, hold, true, started);
                }
                const reload = chat.app._agentWorkspaceReloaded(chat.chatX);
                await started.promise;
                return {
                    ...chat, warn,
                    async fail() {
                        hold.resolve();
                        expect(await reload).toBe(true);
                    },
                };
            }

            async function expectOnlyC({ sharedX, regX, app, readsBefore, warn }) {
                await cLoaded(sharedX, regX, app);
                expect(world.reads.slice(readsBefore)).toEqual([C + '/review']);
                expect(FakeSandbox.instances).toHaveLength(2);
                expect(warn).not.toHaveBeenCalled();
            }

            it('follows C when a file lookup moved the chat there', async () => {
                const chat = await pauseReload([null]);
                await fileLookup(chat.app, chat.sharedX);
                expect(chat.sharedX.workspace.root_id).toBe(C);
                await chat.fail();
                await expectOnlyC(chat);
            });

            it('leaves plugins unloaded if the workspace did not change', async () => {
                const { sharedX, regX, readsBefore, fail, warn } = await pauseReload([null]);
                await fail();
                noneLeft(sharedX, regX, readsBefore);
                if (listing) {
                    expect(sharedX.workspace.root_id).toBe(B);
                    expect(warn).toHaveBeenCalledExactlyOnceWith('[agent] plugin load failed:',
                        expect.objectContaining({ message: 'directory disappeared' }));
                } else {
                    expect(sharedX.workspace).toBeNull();
                }
            });

            it('leaves C to the newer reload that already loaded it', async () => {
                const chat = await pauseReload([null, C]);
                expect(await chat.app._agentWorkspaceReloaded(chat.chatX)).toBe(true);
                await chat.fail();
                await expectOnlyC(chat);
            });
        });

        it('leaves B unloaded if a file tool only refreshed the same root', async () => {
            const { app, chatX, sharedX, regX, readsBefore } = await chatInA(B);
            const hold = Promise.withResolvers();
            const asked = Promise.withResolvers();
            let reads = 0;
            wsMods.loadWorkspaceContext = async () => ({
                workspace: { root_id: B, path: '/' + B, mode: 'read_write' },
                skills: [], agents_md: null,
            });
            // The load's lookup must reach the shell — its holder cache was
            // just written by the context read — so the lookup forgets the
            // cache again, as one that waited out the 30 s would.
            wsMods.resolveWorkspace = async (invoke, state) => {
                state.workspaceResolvedAt = 0;
                return realResolveWorkspace(invoke, state);
            };
            app._hostInvoke = async (cmd) => {
                if (cmd !== 'agent_fs_grant_list') return {};
                reads += 1;
                if (reads === 1) {
                    asked.resolve();
                    await hold.promise;
                    throw new Error('grant list refused');
                }
                return [{ root_id: B, path: '/' + B, mode: 'read_write' }];
            };
            const reload = app._agentWorkspaceReloaded(chatX);
            await asked.promise; // the load is waiting for its own lookup
            await fileLookup(app, sharedX); // a file tool revalidates B — a fresh cache entry, same root
            expect(sharedX.workspace.root_id).toBe(B);
            hold.resolve(); // the lookup refuses
            expect(await reload).toBe(true);
            noneLeft(sharedX, regX, readsBefore);
            expect(sharedX.workspace.root_id).toBe(B);
        });
    });
});

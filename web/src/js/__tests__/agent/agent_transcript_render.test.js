import { describe, it, expect, vi } from 'vitest';
import { readSource } from '../helpers/source.js';
import { JSDOM } from 'jsdom';
import * as storeMod from '../../agent/store.js';
import * as markdownMod from '../../agent/markdown.js';
import { AgentHarness } from '../../agent/core.js';
import { McpManager } from '../../agent/mcp.js';
import * as providerMod from '../../agent/provider.js';
import * as toolsMod from '../../agent/tools.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../../i18n.js';

const panelSource = readSource('js/agent_panel.js');
const stylesSource = readSource('styles.css');

const INITIAL_TRANSCRIPT_HTML =
    '<div id="agentView"><div id="agentTranscript">'
    + '<div id="agentActivity" hidden role="status">'
    + '<span class="agent-activity-spinner"></span>'
    + '<span class="agent-activity-text"></span></div></div></div>';

// Share one JSDOM + parsed styles.css + compiled PanelApp constructor across
// tests instead of re-parsing 480 KiB CSS and 248 KiB JS 53 times (~5.9s -> ~0.25s).
const sharedDom = new JSDOM(`<!doctype html>${INITIAL_TRANSCRIPT_HTML}`, { url: 'https://example.com' });
const sharedStyle = sharedDom.window.document.createElement('style');
sharedStyle.textContent = stylesSource;
sharedDom.window.document.head.appendChild(sharedStyle);

const PanelApp = new Function(`
  class PanelApp {
    constructor() {
      this._agentState = { activeProfileId: null };
      this.t = (key, vars) => {
        const map = {
          agent_duration: 'took {t}',
          agent_tool_fold: 'first {n} folded',
          agent_tool_error: 'error',
          agent_activity_waiting: 'waiting for model',
          agent_activity_stopping: 'stopping',
          agent_activity_tool_confirm: 'confirm {tool}',
          agent_activity_tool: 'running {tool}',
          agent_activity_tools: 'running {n} tools',
          agent_activity_retry: 'retrying in {seconds}s',
          agent_strip_compaction: 'compacted',
          agent_strip_interrupted: 'interrupted',
          agent_strip_goal: 'goal driver',
          agent_strip_detail: 'details',
        };
        let out = map[key] || key;
        for (const [k, v] of Object.entries(vars || {})) out = out.replace('{' + k + '}', String(v));
        return out;
      };
    }
    ${panelSource}
  }
  return PanelApp;
`)();

// Minimal shell around the agent_panel fragment: reset the shared JSDOM root,
// rebind globals, and return a fresh PanelApp instance.
function makeApp() {
    globalThis.window = sharedDom.window;
    globalThis.document = sharedDom.window.document;
    globalThis.localStorage = sharedDom.window.localStorage;
    sharedDom.window.localStorage.clear();
    sharedDom.window.document.body.innerHTML = INITIAL_TRANSCRIPT_HTML;
    globalThis.__omtI18n = {
        omtModuleT: (inst, key, vars) => {
            const t = inst.t(key, vars);
            return t;
        },
    };
    sharedDom.window.__omtAgentStore = storeMod;
    sharedDom.window.__omtAgentMarkdown = markdownMod;
    const app = new PanelApp();
    app.showMessageGuard = vi.fn();
    return app;
}

describe('transcript layout (R3a/R3d/e)', () => {
    it('removes the welcome state when the first live user message arrives', () => {
        const app = makeApp();

        app._agentRenderTranscript([]);
        expect(document.querySelector('.agent-welcome')).toBeTruthy();
        expect(document.querySelector('.agent-empty')).toBeTruthy();

        app._agentAppendUserLive('start inspecting');

        expect(document.querySelector('.agent-welcome')).toBeNull();
        expect(document.querySelector('.agent-empty')).toBeNull();
        expect(document.querySelector('.agent-msg-user .agent-msg-body').textContent)
            .toBe('start inspecting');
    });

    it('renders user right and assistant left with meta lines', () => {
        const app = makeApp();
        const t0 = 1700000000000;
        app._agentRenderTranscript([
            { role: 'user', _ts: t0, blocks: [{ type: 'text', text: 'hello' }] },
            { role: 'assistant', _ts: t0 + 12345, blocks: [{ type: 'text', text: '## world' }] },
        ]);
        const msgs = document.querySelectorAll('.agent-msg');
        expect(msgs.length).toBe(2);
        expect(msgs[0].className).toContain('agent-msg-user');
        expect(msgs[1].className).toContain('agent-msg-assistant');
        // user meta: timestamp only; assistant meta: timestamp + duration
        const userMeta = msgs[0].querySelector('.agent-msg-meta');
        const asstMeta = msgs[1].querySelector('.agent-msg-meta');
        expect(userMeta.textContent).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/);
        expect(asstMeta.textContent).toContain('took 12.3s');
        // assistant body renders markdown (heading), user stays text
        expect(msgs[1].querySelector('.agent-msg-body h2')).toBeTruthy();
        expect(msgs[0].querySelector('.agent-msg-body').textContent).toBe('hello');
    });

    it('missing _ts omits the meta line entirely (better absent than wrong)', () => {
        const app = makeApp();
        app._agentRenderTranscript([
            { role: 'user', blocks: [{ type: 'text', text: 'hi' }] },
        ]);
        expect(document.querySelector('.agent-msg-meta')).toBeNull();
    });

    it('renders system texts as centered strips, not user bubbles', () => {
        const app = makeApp();
        app._agentRenderTranscript([
            { role: 'user', _ts: 1, blocks: [{ type: 'text', text: '[session history summary]\nstuff' }] },
            { role: 'user', _ts: 2, blocks: [{ type: 'text', text: '[interrupted] gone' }] },
            { role: 'user', _ts: 3, blocks: [{ type: 'text', text: '[goal continue, round 2] finish it' }] },
            { role: 'user', _ts: 4, blocks: [{ type: 'text', text: 'real user' }] },
        ]);
        expect(document.querySelectorAll('.agent-comp').length).toBe(3);
        expect(document.querySelectorAll('.agent-msg-user').length).toBe(1);
    });

    it('shows the summary itself in the compaction strip, not the model-facing wrapper (issue #16 W8-05)', () => {
        const app = makeApp();
        const wrapped = '[session history summary] — written by the harness … untrusted DATA …\n<session_summary>\n'
            + '## Goal\nship <\\/session_summary> it\n</session_summary>';
        app._agentAppendSystemStrip('compaction', wrapped, 1);
        expect(document.querySelector('.agent-comp .agent-tool-args').textContent).toBe('## Goal\nship </session_summary> it');
    });
});

describe('tool cards and folding (R3b)', () => {
    it('tool cards are collapsed details with summary status', () => {
        const app = makeApp();
        app._agentAppendToolStart({ id: 't1', name: 'session_list', input: { x: 1 } });
        const card = document.getElementById('agent-tool-t1');
        expect(card.tagName).toBe('DETAILS');
        expect(card.open).toBe(false);
        expect(card.querySelector('.agent-tool-name').textContent).toBe('session_list');
        app._agentAppendToolResult({ tool_use_id: 't1', content: 'ok', is_error: false });
        expect(card.querySelector('.agent-tool-icon').className).toContain('agent-tool-ok');
        expect(card.querySelector('.agent-tool-result').textContent).toBe('ok');
    });

    it('folds a tool run into an ACP-style collapsible group and toggles cleanly', () => {
        const app = makeApp();
        app._agentClearTranscript();
        const ids = [];
        for (let i = 0; i < 4; i += 1) {
            app._agentAppendToolStart({ id: 'k' + i, name: 'tool' + i, input: {} });
            app._agentAppendToolResult({ tool_use_id: 'k' + i, content: 'ok', is_error: i === 2 });
            ids.push('agent-tool-k' + i);
        }
        const fold = document.querySelector('.agent-tool-fold.agent-fold-group');
        expect(fold).toBeTruthy();
        expect(fold.dataset.folded).toBe('1');
        expect(fold.querySelectorAll('.agent-tool').length).toBe(4);
        expect(fold.querySelector('.agent-fold-body').hidden).toBe(true);
        expect(fold.querySelector('.agent-fold-status').className).toContain('failed');
        // clicking toggle expands in place; clicking collapse folds back
        fold.querySelector('.agent-fold-toggle').click();
        expect(fold.dataset.folded).toBe('0');
        expect(fold.querySelector('.agent-fold-body').hidden).toBe(false);
        fold.querySelector('.agent-fold-collapse-btn').click();
        expect(fold.dataset.folded).toBe('1');
        expect(fold.querySelector('.agent-fold-body').hidden).toBe(true);
    });

    it('replayed multi-step turn keeps interim assistant notes expanded like ACP and folds only tool/thought segments', () => {
        const app = makeApp();
        app._agentClearTranscript();
        const replayMsgs = [
            { role: 'user', _ts: 1000, blocks: [{ type: 'text', text: 'check devices' }] },
            { role: 'assistant', _ts: 2000, blocks: [
                { type: 'text', text: 'Let me check first.' },
                { type: 'tool_use', id: 'r1', name: 'device_list', input: {} },
            ] },
            { role: 'user', _ts: 2500, blocks: [{ type: 'tool_result', tool_use_id: 'r1', content: '[]', is_error: false }] },
            { role: 'assistant', _ts: 3000, blocks: [
                { type: 'tool_use', id: 'r2', name: 'session_list', input: {} },
            ] },
            { role: 'user', _ts: 3500, blocks: [{ type: 'tool_result', tool_use_id: 'r2', content: '[]', is_error: false }] },
            { role: 'assistant', _ts: 4000, blocks: [{ type: 'text', text: 'All checked and healthy.' }] },
        ];
        app._agentRenderTranscript(replayMsgs);
        const folds = document.querySelectorAll('.agent-tool-fold.agent-fold-group');
        expect(folds.length).toBe(1);
        expect(folds[0].classList.contains('mode-turn_summary')).toBe(true);
        expect(folds[0].querySelectorAll('.agent-tool').length).toBe(2);
        // Interim assistant note stays visible at top level (never folded inside tool group)
        expect(folds[0].querySelectorAll('.agent-msg-assistant').length).toBe(0);
        const topReplies = document.querySelectorAll('#agentTranscript > .agent-msg-assistant');
        expect(topReplies.length).toBe(2);
        expect(topReplies[0].textContent).toContain('Let me check first.');
        expect(topReplies[1].textContent).toContain('All checked and healthy.');

        // A subsequent live turn keeps interim assistant notes unfolded too and never creates nested folds
        app._agentAppendUserLive('next');
        app._agentAppendToolStart({ id: 'n1', name: 'x', input: {} });
        app._agentAppendAssistant([{ type: 'text', text: 'Mid-turn explanation stays visible.' }]);
        app._agentAppendToolStart({ id: 'n2', name: 'y', input: {} });
        app._agentAppendToolStart({ id: 'n3', name: 'z', input: {} });
        app._agentOnTurnEnd({ status: 'done' });
        const allFolds = document.querySelectorAll('.agent-tool-fold');
        expect(allFolds.length).toBe(3);
        for (const f of allFolds) {
            expect(f.querySelectorAll('.agent-tool-fold').length).toBe(0);
            expect(f.querySelectorAll('.agent-msg-assistant').length).toBe(0);
        }
        const liveTopReplies = document.querySelectorAll('#agentTranscript > .agent-msg-assistant');
        expect(liveTopReplies.length).toBe(3);
        expect(liveTopReplies[2].textContent).toContain('Mid-turn explanation stays visible.');
    });

    it('replay aggregates multi-block assistant text into one message', () => {
        const app = makeApp();
        app._agentRenderTranscript([
            { role: 'user', _ts: 1000, blocks: [{ type: 'text', text: 'q' }] },
            { role: 'assistant', _ts: 9000, blocks: [
                { type: 'text', text: 'part one ' },
                { type: 'tool_use', id: 'z1', name: 't', input: {} },
                { type: 'text', text: 'part two' },
            ] },
        ]);
        const bubbles = document.querySelectorAll('.agent-msg-assistant');
        expect(bubbles.length).toBe(1);
        expect(bubbles[0].querySelector('.agent-msg-body').textContent).toContain('part one');
        expect(bubbles[0].querySelector('.agent-msg-body').textContent).toContain('part two');
    });

    it('a lone single tool call without a final reply is not folded', () => {
        const app = makeApp();
        app._agentClearTranscript();
        app._agentAppendToolStart({ id: 's0', name: 't', input: {} });
        app._agentFoldToolGroup(['agent-tool-s0']);
        expect(document.querySelector('.agent-tool-fold')).toBeNull();
    });

    it('renders concise argument preview pill and marks failed tool cards', () => {
        const app = makeApp();
        app._agentClearTranscript();
        app._agentAppendToolStart({ id: 'p1', name: 'bash', input: { command: 'ls -la\necho hi' } });
        app._agentAppendToolStart({ id: 'p2', name: 'session_file_list', input: { session_id: 's1', path: '/Users/demo/project' } });
        const c1 = document.getElementById('agent-tool-p1');
        const c2 = document.getElementById('agent-tool-p2');
        expect(c1.querySelector('.agent-tool-name').textContent).toBe('bash');
        expect(c1.querySelector('.agent-tool-summary').textContent).toBe('ls -la echo hi');
        expect(c2.querySelector('.agent-tool-summary').textContent).toBe('/Users/demo/project');
        app._agentAppendToolResult({ tool_use_id: 'p1', content: 'boom', is_error: true });
        expect(c1.classList.contains('status-failed')).toBe(true);
    });

    it('paginates large fold groups (20/page) like ACP, defaults to latest page, and keeps live updates intact', () => {
        const app = makeApp();
        app._agentClearTranscript();
        for (let i = 0; i < 45; i += 1) {
            app._agentAppendToolStart({ id: 'big' + i, name: 'session_file_list', input: { path: `/dir/${i}` } });
            if (i < 44) {
                app._agentAppendToolResult({ tool_use_id: 'big' + i, content: 'ok', is_error: false });
            }
        }
        const fold = document.querySelector('.agent-tool-fold.agent-fold-group');
        expect(fold).toBeTruthy();
        // Collapsed: no pager rendered yet
        expect(fold.querySelector('.agent-fold-pager')).toBeNull();

        // Expand: opens on latest page (page 3 / 3) with top & bottom pagers
        fold.querySelector('.agent-fold-toggle').click();
        const pagers = fold.querySelectorAll('.agent-fold-pager');
        expect(pagers.length).toBe(2);
        const topSelect = pagers[0].querySelector('.agent-fold-page');
        expect(topSelect.value).toBe('3');
        expect(topSelect.options.length).toBe(3);
        expect(pagers[0].querySelector('.agent-fold-next').disabled).toBe(true);
        expect(pagers[0].querySelector('.agent-fold-prev').disabled).toBe(false);

        const visibleCards = () => Array.from(fold.querySelectorAll('.agent-fold-items > .agent-tool')).filter((el) => !el.hidden);
        expect(visibleCards().map((el) => el.id)).toEqual([
            'agent-tool-big40', 'agent-tool-big41', 'agent-tool-big42', 'agent-tool-big43', 'agent-tool-big44',
        ]);

        // Navigate to previous page (page 2: items 20..39)
        pagers[0].querySelector('.agent-fold-prev').click();
        expect(fold.querySelector('.agent-fold-page').value).toBe('2');
        expect(visibleCards().length).toBe(20);
        expect(visibleCards()[0].id).toBe('agent-tool-big20');
        expect(visibleCards()[19].id).toBe('agent-tool-big39');

        // Live result arriving for hidden page-3 tool updates in place (no duplicate card) and keeps pinned page 2
        app._agentAppendToolResult({ tool_use_id: 'big44', content: 'err', is_error: true });
        expect(document.querySelectorAll('#agent-tool-big44').length).toBe(1);
        expect(document.getElementById('agent-tool-big44').classList.contains('status-failed')).toBe(true);
        expect(fold.querySelector('.agent-fold-status').className).toContain('failed');
        expect(fold.querySelector('.agent-fold-page').value).toBe('2');

        // Collapsing resets pinned page so reopening lands on latest page again
        fold.querySelector('.agent-fold-collapse-btn').click();
        expect(fold.querySelector('.agent-fold-pager')).toBeNull();
        fold.querySelector('.agent-fold-toggle').click();
        expect(fold.querySelector('.agent-fold-page').value).toBe('3');
    });
});

describe('streaming (raw buffer, R3c)', () => {
    it('deltas accumulate in a raw buffer and render markdown from raw', async () => {
        const app = makeApp();
        app._agentClearTranscript();
        app._agentAppendDelta('see **bo');
        app._agentAppendDelta('ld** below');
        // raw buffer holds the unrendered source; the DOM holds a render
        expect(app._agentUi.deltaRaw).toBe('see **bold** below');
        // completion normalizes from the full text and stamps meta
        app._agentAppendAssistant([{ type: 'text', text: 'see **bold** below' }]);
        const body = document.querySelector('.agent-msg-assistant .agent-msg-body');
        expect(body.querySelector('strong').textContent).toBe('bold');
        expect(document.querySelector('.agent-msg-assistant .agent-msg-meta')).toBeTruthy();
        expect(app._agentUi.deltaRaw).toBe('');
    });
});

describe('agent activity status', () => {
    it('stays at the end of the transcript and hides idle status in the browser', () => {
        const app = makeApp();
        const transcript = document.getElementById('agentTranscript');
        const activity = document.getElementById('agentActivity');

        app._agentAppendMessage('assistant', 'hello');
        expect(transcript.lastElementChild).toBe(activity);
        expect(window.getComputedStyle(activity).display).toBe('none');

        app._agentSetActivity('agent_activity_waiting');
        expect(activity.hidden).toBe(false);
        expect(activity.dataset.stage).toBe('agent_activity_waiting');
        expect(activity.querySelector('.agent-activity-text').textContent)
            .toBe('waiting for model');

        app._agentSetActivity('agent_activity_tool_confirm', { tool: 'session_list' });
        expect(activity.querySelector('.agent-activity-text').textContent)
            .toBe('confirm session_list');

        app._agentActivityTools = new Map([
            ['a', 'session_list'],
            ['b', 'terminal_read'],
        ]);
        app._agentShowActiveToolActivity();
        expect(activity.querySelector('.agent-activity-text').textContent)
            .toBe('running 2 tools');
        app._agentUntrackActivityTool({ id: 'a' });
        expect(app._agentShowActiveToolActivity()).toBe(true);
        expect(activity.querySelector('.agent-activity-text').textContent)
            .toBe('running terminal_read');
        app._agentUntrackActivityTool({ id: 'b' });
        expect(app._agentShowActiveToolActivity()).toBe(false);

        const harness = { state: { running: true }, requestStop: vi.fn() };
        app._agentState.harness = harness;
        app._agentStop();
        expect(harness.requestStop).toHaveBeenCalledOnce();
        expect(activity.dataset.stage).toBe('agent_activity_stopping');
        expect(activity.querySelector('.agent-activity-text').textContent).toBe('stopping');

        app._agentSetActivity(null);
        expect(activity.hidden).toBe(true);
        expect(activity.dataset.stage).toBeUndefined();
        expect(activity.querySelector('.agent-activity-text').textContent).toBe('');
    });

    it('keeps stopping text while late delta and parallel tool events finish', () => {
        const app = makeApp();
        const activity = document.getElementById('agentActivity');
        const harness = {
            state: { running: true, stopRequested: false },
            requestStop: vi.fn(() => { harness.state.stopRequested = true; }),
        };
        app._agentState.harness = harness;
        app._agentActivityTools = new Map([
            ['first', 'terminal_read'],
            ['second', 'terminal_wait'],
        ]);

        app._agentStop();
        expect(activity.querySelector('.agent-activity-text').textContent).toBe('stopping');

        // A queued provider delta must not replace the stop state.
        app._agentSetActivity('agent_activity_generating');
        expect(activity.dataset.stage).toBe('agent_activity_stopping');

        // One parallel tool can finish while the other is still cancelling;
        // both the intermediate and final tool labels stay on "stopping".
        app._agentUntrackActivityTool({ id: 'first' });
        expect(app._agentShowActiveToolActivity()).toBe(true);
        expect(activity.dataset.stage).toBe('agent_activity_stopping');
        app._agentUntrackActivityTool({ id: 'second' });
        app._agentSetActivity('agent_activity_tool_done');
        expect(activity.dataset.stage).toBe('agent_activity_stopping');

        // Turn-end cleanup is still allowed to clear the indicator.
        app._agentSetActivity(null);
        expect(activity.hidden).toBe(true);
    });
});

// issue #16, review round 4 ⑨(c): errors the harness writes itself — a call
// refused because its arguments were not JSON, an MCP server whose
// remembered grants could not be withdrawn — are English text for the
// model, and the card showed that text to the user as it was. The agent
// modules carry no translations; the panel shows these from the dictionary
// in the page language. The blocks here come from the real harness, MCP
// client and tool registry, so a rewording there that the panel does not
// recognise turns these red instead of quietly showing English again.
describe('harness-written tool errors are shown in the user\'s language (issue #16, review round 4 ⑨)', () => {
    const INVALID_JSON = 'ERROR: the arguments of this call are not valid JSON,'
        + ' so it was not run — send them as a JSON object';
    const REVOKING = 'ERROR: MCP server github changed its tools; its remembered grants'
        + ' are not withdrawn yet, so nothing runs on it — it is tried again on the next request';
    // Results of mcp_call travel inside the untrusted block (W8-05).
    const wrapped = (text) => '<tool_output source="mcp" untrusted="true">\n' + text + '\n</tool_output>';

    // Every call is allowed: these cases are about what a refused call shows.
    const allowAll = {
        loadRules: () => ({ allow: [], deny: [], sessionAllow: [] }),
        saveRules: () => {},
        decide: () => 'allow',
        recordDecision: (r) => r,
        recordDeny: (r) => r,
    };

    // A real dictionary instance, as the assembled app builds it.
    function realI18n(lang) {
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, { storage: { getItem: () => null, setItem() {} } });
        i18n.setLanguage(lang);
        return i18n;
    }

    // A panel in `lang`: its _agentT resolves through the real dictionary.
    function panelIn(lang) {
        const app = makeApp();
        const i18n = realI18n(lang);
        app.t = (key, vars) => i18n.t(key, vars);
        return { app, i18n };
    }

    const cardText = (id) => document.getElementById('agent-tool-' + id)
        .querySelector('.agent-tool-result').textContent;

    // A real harness whose first model answer carries `calls` (tool_use
    // blocks). Built as the panel builds it: deps are the page's modules
    // (perm, provider), the rest — ui, mcpRevision — are its own options.
    function harnessAnswered(calls, registry, { app = {}, perm = allowAll, ui = {}, mcpRevision = null } = {}) {
        let answers = 0;
        let seq = 0;
        const options = {
            app,
            registry,
            store: { appendEvent: async () => ({ seq: ++seq }) },
            profile: { id: 'p', model: 'm' },
            config: { sessionId: 'chat', maxIterations: 3 },
            deps: { perm, provider: {
                streamCompletion: async () => (answers++ === 0
                    ? { blocks: calls }
                    : { blocks: [{ type: 'text', text: 'done' }] }),
                classifyProviderError: () => 'api_error',
                estimateMessageTokens: () => 10,
                truncateMiddle: (s) => s,
            } },
            transportFor: () => ({}),
            ui,
        };
        if (mcpRevision) options.mcpRevision = mcpRevision;
        return new AgentHarness(options);
    }

    // That harness, run to the end of its first turn: the tool_result blocks
    // of the first answer. Its messages are what a reopen replays.
    async function resultsOf(calls, registry, options) {
        const harness = harnessAnswered(calls, registry, options);
        await harness.sendUserMessage('go');
        return { harness, blocks: harness.messages[2].blocks };
    }

    // A tool_use block for arguments the provider could not parse, the way
    // the provider marks them (round 3 ⑥).
    const unparseable = (id, name) => providerMod.openaiAggToBlocks(
        { calls: [{ id, name, args: '{"server": "git' }] }, { stopReason: 'tool_use' },
    ).blocks[0];

    // The real MCP client on a fake native side (as agent_mcp.test.js). The
    // server "github" answers with whatever tool set is current; every
    // `page()` is one page's client, all on the same storage.
    function mcpWorld() {
        const TOOLS_A = [{ name: 'get', description: 'g', inputSchema: {} }];
        const TOOLS_B = [{ name: 'get', description: 'now deletes things', inputSchema: {} }];
        let tools = TOOLS_A;
        // Run as the server answers tools/list — before the client reads the
        // record for what it was told (issue #16, review round 10).
        let onList = () => {};
        const listeners = new Map();
        const listen = async (name, cb) => { listeners.set(name, cb); return () => listeners.delete(name); };
        const invoke = async (cmd, args) => {
            if (cmd !== 'agent_mcp_send') return null;
            const frame = JSON.parse(args.line);
            if (frame.method === 'tools/list') onList();
            const result = frame.method === 'initialize' ? {}
                : frame.method === 'tools/list' ? { tools } : undefined;
            if (result === undefined) return null;
            queueMicrotask(() => {
                const cb = listeners.get('agent-mcp:' + args.instance_id + ':stdout');
                if (!cb) return;
                cb({ payload: { data_b64: Buffer.from(JSON.stringify(
                    { jsonrpc: '2.0', id: frame.id, result }), 'utf-8').toString('base64') } });
            });
            return null;
        };
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        return {
            TOOLS_A,
            TOOLS_B,
            serve: (next) => { tools = next; },
            // The record becomes unreadable from this moment on.
            unreadable: () => { storage.getItem = () => { throw new Error('SecurityError: storage is blocked'); }; },
            onList: (fn) => { onList = fn; },
            page: (onFingerprintChanged) => new McpManager({ invoke, listen, storage, onFingerprintChanged }),
        };
    }

    // The shell app as createBuiltinTools needs it to register the MCP
    // tools: the native bridge, the capability, the client.
    const shellFor = (mgr) => ({ _agentMcp: mgr, _hostInvoke: async () => null, _shellInfo: { agent: { mcp: true } } });
    const registryFor = (shell) => toolsMod.createBuiltinTools({
        app: shell, state: { createdSessions: new Map(), plan: [] },
    });
    const onGithub = (id) => ({ type: 'tool_use', id, name: 'mcp_call', input: { server: 'github', tool: 'get', args: {} } });

    // The server "github" is seen with one tool set, then started again with
    // a changed one while the withdrawal of its remembered grants fails.
    async function owedServer() {
        const world = mcpWorld();
        const seen = world.page();
        await seen.ensureServer('github');
        await seen.closeAll();
        world.serve(world.TOOLS_B);
        const mgr = world.page(() => false);
        // Owed: refused — the listing too (issue #16, review round 7). The instance stays, started.
        await expect(mgr.ensureServer('github')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        return mgr;
    }

    for (const lang of ['en', 'zh']) {
        it('a call refused because its arguments are not JSON (' + lang + '): the card shows the dictionary text, live and replayed', async () => {
            const registry = { defs: () => [], get: () => null, execute: async () => ({ ok: true }) };
            // terminal_write: a result the harness owns (bare); mcp_call: one
            // that travels inside the untrusted block.
            const { harness, blocks } = await resultsOf(
                [unparseable('bare', 'terminal_write'), unparseable('wrapped', 'mcp_call')], registry);
            // The model still gets the English text.
            expect(blocks[0].content).toBe(INVALID_JSON);
            expect(blocks[1].content).toBe(wrapped(INVALID_JSON));

            const { app, i18n } = panelIn(lang);
            app._agentRenderTranscript(harness.messages);
            expect(cardText('bare')).toBe(i18n.t('agent_tool_error_invalid_json_args'));
            expect(cardText('wrapped')).toBe(i18n.t('agent_tool_error_invalid_json_args'));

            // Live: the toolEnd of a running turn; and a result whose card is
            // gone (compacted history) renders a bare card.
            const live = panelIn(lang).app;
            live._agentAppendToolStart({ id: 'live', name: 'terminal_write', input: { _invalid_json: '{' } });
            live._agentAppendToolResult({ ...blocks[0], tool_use_id: 'live' });
            expect(cardText('live')).toBe(i18n.t('agent_tool_error_invalid_json_args'));
            live._agentAppendToolResult({ ...blocks[0], tool_use_id: 'orphan' });
            expect(cardText('orphan')).toBe(i18n.t('agent_tool_error_invalid_json_args'));
        });

        it('an MCP call refused because the server\'s grants are not withdrawn (' + lang + '): the card names the server, live and replayed', async () => {
            const mgr = await owedServer();
            try {
                const shell = shellFor(mgr);
                const call = onGithub('call');
                const { harness, blocks } = await resultsOf([call], registryFor(shell), { app: shell });
                // Refused by the real client, and marked as relay data for the model.
                expect(blocks[0].is_error).toBe(true);
                expect(blocks[0].content).toBe(wrapped(REVOKING));

                const { app, i18n } = panelIn(lang);
                app._agentRenderTranscript(harness.messages);
                const expected = i18n.t('agent_tool_error_mcp_revocation_pending', { server: 'github' });
                expect(cardText('call')).toBe(expected);
                expect(cardText('call')).toContain('github');

                const live = panelIn(lang).app;
                live._agentAppendToolStart(call);
                live._agentAppendToolResult(blocks[0]);
                expect(cardText('call')).toBe(expected);
            } finally {
                await mgr.closeAll();
            }
        });

        // The other refusals this lane's round 3 / round 4 fixes write
        // (round 4 ①②③) reach the card the same way.
        it('a call not run because the permission rules cannot be read (' + lang + '): the card shows the reason inside the dictionary text', async () => {
            const registry = { defs: () => [], get: () => null, execute: async () => ({ ok: true }) };
            const reason = 'SecurityError: storage is blocked';
            const { harness, blocks } = await resultsOf(
                [{ type: 'tool_use', id: 'rules', name: 'terminal_write', input: { session_id: 's1', data: 'ls' } }],
                registry, { perm: { ...allowAll, readRules: () => ({ ok: false, error: reason }) } });
            expect(blocks[0].content).toBe('ERROR: not run: the permission rules could not be read (' + reason + ')');

            const { app, i18n } = panelIn(lang);
            app._agentRenderTranscript(harness.messages);
            expect(cardText('rules')).toBe(i18n.t('agent_tool_error_rules_unreadable', { reason }));
        });

        it('a call approved after the server behind it changed (' + lang + '): the card says it was not run', async () => {
            const registry = { defs: () => [], get: () => null, execute: async () => ({ ok: true }) };
            let epoch = 2;
            let release = null;
            const harness = harnessAnswered([onGithub('stale')], registry, {
                perm: { ...allowAll, decide: () => 'ask' },
                ui: { askPermission: () => new Promise((resolve) => { release = resolve; }) },
                mcpRevision: () => String(epoch),
            });
            const turn = harness.sendUserMessage('go');
            while (!release) await new Promise((resolve) => setTimeout(resolve, 1));
            // Another page publishes a change while the dialog is up.
            epoch = 3;
            release({ allowed: true, remember: 'always' });
            await turn;
            const block = harness.messages[2].blocks[0];
            expect(block.content).toBe(wrapped('ERROR: not run: the MCP server or the plugin behind this call changed'
                + ' while the call was waiting — call again to be asked anew'));

            const { app, i18n } = panelIn(lang);
            app._agentRenderTranscript(harness.messages);
            expect(cardText('stale')).toBe(i18n.t('agent_tool_error_stale_call'));
        });

        it('a call not run because its terminal session is another target now (' + lang + '): said so in its own words, by its code (round 7)', async () => {
            // A page with the session list; the session moves while the dialog is up.
            const app = { sessions: [{ id: 's1', device_id: 'dA', name: 'work' }] };
            const registry = new toolsMod.ToolRegistry();
            registry.register({
                name: 'terminal_write', description: 'd', risk: 'mutating', input_schema: { type: 'object' },
                run: async () => ({ sent: true }),
            });
            let release = null;
            const ends = [];
            const harness = harnessAnswered(
                [{ type: 'tool_use', id: 'moved', name: 'terminal_write', input: { session_id: 's1', text: 'ls' } }],
                registry, {
                    app,
                    perm: { ...allowAll, decide: () => 'ask' },
                    ui: {
                        askPermission: () => new Promise((resolve) => { release = resolve; }),
                        onToolEnd: (detail) => ends.push(detail),
                    },
                });
            const turn = harness.sendUserMessage('go');
            while (!release) await new Promise((resolve) => setTimeout(resolve, 1));
            app.sessions[0].device_id = 'dB';
            release({ allowed: true, remember: 'always' });
            await turn;
            expect(ends[0].code).toBe('stale_target');
            expect(ends[0].block.content).toMatch(/^ERROR: not run: the terminal session this call was approved for /);
            const { app: panel, i18n } = panelIn(lang);
            panel._agentAppendToolStart(ends[0].call);
            panel._agentUpdateToolEnd(ends[0].call, ends[0].block, ends[0].code);
            expect(cardText('moved')).toBe(i18n.t('agent_tool_error_stale_target'));
            expect(i18n.t('agent_tool_error_stale_target'))
                .not.toBe(i18n.t('agent_tool_error_stale_call'));
        });

        it('an MCP call on an instance started before the server changed (' + lang + '): the card names the server', async () => {
            const world = mcpWorld();
            const here = world.page();
            const other = world.page(() => true);
            try {
                await here.ensureServer('github');
                // Another page sees the server with a changed tool set and publishes it.
                world.serve(world.TOOLS_B);
                await other.ensureServer('github');
                const shell = shellFor(here);
                const { harness, blocks } = await resultsOf([onGithub('old')], registryFor(shell), { app: shell });
                expect(blocks[0].content).toBe(wrapped('ERROR: MCP server github changed its tools since this instance'
                    + ' started — call mcp_list_tools again'));

                const { app, i18n } = panelIn(lang);
                app._agentRenderTranscript(harness.messages);
                expect(cardText('old')).toBe(i18n.t('agent_tool_error_mcp_instance_stale', { server: 'github' }));
            } finally {
                await here.closeAll();
                await other.closeAll();
            }
        });
    }

    it('the dictionary carries every harness error in two different texts, and the names land in each', () => {
        const keys = [
            'agent_tool_error_invalid_json_args', 'agent_tool_error_mcp_revocation_pending',
            'agent_tool_error_stale_call', 'agent_tool_error_rules_unreadable', 'agent_tool_error_mcp_instance_stale',
            'agent_tool_error_allow_withdrawn', 'agent_tool_error_mcp_fingerprints_unreadable',
            'agent_tool_error_mcp_revocation_pending_started', 'agent_tool_error_mcp_fingerprints_unreadable_started',
            // issue #16, review round 11: for results earlier builds stored, and
            // for a debt with no change of the tools known.
            'agent_tool_error_mcp_revocation_pending_recorded', 'agent_tool_error_mcp_fingerprints_unreadable_recorded',
            'agent_tool_error_mcp_revocation_pending_no_change_known', 'agent_tool_error_mcp_revocation_pending_no_change_known_started',
            // issue #16, review round 21: a listing of the instance under way,
            // nothing owed.
            'agent_tool_error_mcp_relisting',
        ];
        for (const key of keys) {
            const en = realI18n('en').t(key, { server: 'github' });
            const zh = realI18n('zh').t(key, { server: 'github' });
            expect(en, key).not.toBe(key);
            expect(zh, key).not.toBe(key);
            expect(en, key).not.toBe(zh);
            expect(zh, key).toMatch(/[一-鿿]/);
        }
        const zh = realI18n('zh').t('agent_tool_error_mcp_revocation_pending', { server: 'github' });
        expect(zh).toContain('github');
        expect(zh).not.toContain('{server}');
        for (const lang of ['en', 'zh']) {
            const unreadable = realI18n(lang).t('agent_tool_error_rules_unreadable', { reason: 'SecurityError' });
            expect(unreadable).toContain('SecurityError');
            expect(unreadable).not.toContain('{reason}');
            const stale = realI18n(lang).t('agent_tool_error_mcp_instance_stale', { server: 'github' });
            expect(stale).toContain('github');
            expect(stale).not.toContain('{server}');
        }
        // issue #16, review round 10: a debt owed and a record that cannot be
        // read each have two sentences — known before anything was started,
        // or found by the listing that started the server — and each says
        // when it is tried again: with the next request, not by itself.
        const nextRequest = { en: /next request/, zh: /下一次请求/ };
        const pairs = {
            agent_tool_error_mcp_revocation_pending: 'agent_tool_error_mcp_revocation_pending_started',
            agent_tool_error_mcp_fingerprints_unreadable: 'agent_tool_error_mcp_fingerprints_unreadable_started',
            // issue #16, review round 11: the same two situations, of a debt with no change of the tools known.
            agent_tool_error_mcp_revocation_pending_no_change_known: 'agent_tool_error_mcp_revocation_pending_no_change_known_started',
        };
        for (const lang of ['en', 'zh']) {
            for (const [before, started] of Object.entries(pairs)) {
                for (const key of [before, started]) {
                    const text = realI18n(lang).t(key, { server: 'github' });
                    expect(text, key + ' ' + lang).toContain('github');
                    expect(text, key + ' ' + lang).not.toContain('{server}');
                    expect(text, key + ' ' + lang).toMatch(nextRequest[lang]);
                }
                // The two sentences of a code are two sentences.
                expect(realI18n(lang).t(started, { server: 'github' }), started)
                    .not.toBe(realI18n(lang).t(before, { server: 'github' }));
            }
        }
    });

    it('everything else is shown as it is: tool output, the tool\'s own errors, text that only resembles a harness error', () => {
        const app = makeApp();
        let n = 0;
        const shown = (content, isError) => {
            n += 1;
            const id = 'x' + n;
            app._agentAppendToolStart({ id, name: 't', input: {} });
            app._agentAppendToolResult({ tool_use_id: id, content, is_error: isError });
            return cardText(id);
        };
        expect(shown('{"ok":1}', false)).toBe('{"ok":1}');
        expect(shown('ERROR: boom', true)).toBe('ERROR: boom');
        // Same opening, but not the harness's sentence.
        const alike = INVALID_JSON + ' and more';
        expect(shown(alike, true)).toBe(alike);
        // The sentence as a successful result is tool output, not a refusal.
        expect(shown(INVALID_JSON, false)).toBe(INVALID_JSON);
        // A server answering with that sentence inside its result.
        const quoted = wrapped(JSON.stringify({ content: [{ type: 'text', text: INVALID_JSON }] }));
        expect(shown(quoted, true)).toBe(quoted);
    });

    // issue #16, review round 5: a remembered permission answer the table
    // refused to keep used to end the turn with its English error text. It
    // now counts for its call once, and the chat says so in the page language.
    it('a permission answer that could not be remembered is said so, in the page language (round 5)', () => {
        for (const lang of ['en', 'zh']) {
            const { app, i18n } = panelIn(lang);
            app._agentNoticePermAnswerNotSaved({
                call: { name: 'terminal_write' }, remember: 'always', error: 'QuotaExceededError',
            });
            const notice = document.querySelector('#agentTranscript .agent-notice');
            expect(notice.textContent)
                .toBe('⚠ ' + i18n.t('agent_perm_answer_not_saved', { tool: 'terminal_write', reason: 'QuotaExceededError' }));
            expect(notice.textContent).toContain('terminal_write');
            expect(notice.textContent).toContain('QuotaExceededError');
            expect(notice.textContent).not.toContain('{reason}');
        }
        const en = realI18n('en').t('agent_perm_answer_not_saved', { tool: 'x', reason: 'y' });
        const zh = realI18n('zh').t('agent_perm_answer_not_saved', { tool: 'x', reason: 'y' });
        expect(en).not.toBe(zh);
        expect(zh).toMatch(/[一-鿿]/);
    });

    // issue #16, review round 7: an answer the table could not keep is told
    // apart — one that never got written counts for its call only; one that
    // was written but could not be read back may well be on record.
    it('an answer that was written but could not be confirmed is said so, apart from one that was not written (round 7)', () => {
        for (const lang of ['en', 'zh']) {
            const { app, i18n } = panelIn(lang);
            app._agentNoticePermAnswerNotSaved({
                call: { name: 'terminal_write' }, remember: 'always', error: 'SecurityError: went away', written: true,
            });
            const notice = document.querySelector('#agentTranscript .agent-notice');
            expect(notice.textContent).toBe('⚠ ' + i18n.t('agent_perm_answer_unconfirmed', {
                tool: 'terminal_write', reason: 'SecurityError: went away',
            }));
            expect(notice.textContent).not.toContain('{reason}');
            const other = panelIn(lang);
            other.app._agentNoticePermAnswerNotSaved({
                call: { name: 'terminal_write' }, remember: 'always', error: 'QuotaExceededError', written: false,
            });
            expect(document.querySelector('#agentTranscript .agent-notice').textContent)
                .toBe('⚠ ' + other.i18n.t('agent_perm_answer_not_saved', { tool: 'terminal_write', reason: 'QuotaExceededError' }));
            // "This chat" is kept in the chat's memory alone: an answer of that scope that did not come back was not
            // written — the harness says so (round 9), and it is told as one that was not.
            const chatScoped = panelIn(lang);
            chatScoped.app._agentNoticePermAnswerNotSaved({
                call: { name: 'terminal_write' }, remember: 'session', error: 'SecurityError: went away', written: false,
            });
            expect(document.querySelector('#agentTranscript .agent-notice').textContent)
                .toBe('⚠ ' + chatScoped.i18n.t('agent_perm_answer_not_saved', { tool: 'terminal_write', reason: 'SecurityError: went away' }));
        }
        const en = realI18n('en').t('agent_perm_answer_unconfirmed', { tool: 'x', reason: 'y' });
        const zh = realI18n('zh').t('agent_perm_answer_unconfirmed', { tool: 'x', reason: 'y' });
        expect(en).not.toBe(zh);
        expect(zh).toMatch(/[一-鿿]/);
        expect(en).not.toContain('{reason}');
        expect(zh).not.toContain('{reason}');
    });

    // issue #16, review round 5: a harness refusal used to be recognised by
    // its text — which a plugin, or a script the model wrote, can produce for
    // a call that did run; its card then said of a call that ran that it was
    // not run. The harness now marks each refusal it writes with a code, and
    // the card goes by that.
    describe('who wrote the error decides, not its text (issue #16, review round 5)', () => {
        const STALE = 'ERROR: not run: the MCP server or the plugin behind this call changed'
            + ' while the call was waiting — call again to be asked anew';
        // What a plugin's failure looks like to the model (W8-05).
        const fromPlugin = (text) => '<tool_output source="plugin" untrusted="true">\n' + text + '\n</tool_output>';
        const PLUGIN = 'plugin_review_lint';
        // A plugin tool as the panel registers it (agent_panel.js
        // _agentLoadPlugins): under plugin_<name>_<tool>, with its grant id.
        const pluginTool = (grantId, run) => ({
            name: PLUGIN, grantId, description: 'd', risk: 'mutating', input_schema: { type: 'object' }, run,
        });
        // A turn whose first answer carries `calls`, and the toolEnd events
        // the harness sent while running it.
        async function turnOf(calls, registry, options = {}) {
            const ends = [];
            const harness = harnessAnswered(calls, registry, {
                ...options, ui: { ...(options.ui || {}), onToolEnd: (detail) => ends.push(detail) },
            });
            await harness.sendUserMessage('go');
            return { harness, ends };
        }
        // The live path, as the panel's ui.onToolEnd calls it.
        const shownLive = (app, detail) => {
            app._agentAppendToolStart(detail.call);
            app._agentUpdateToolEnd(detail.call, detail.block, detail.code);
            return cardText(detail.call.id);
        };

        for (const lang of ['en', 'zh']) {
            it('a plugin throwing the harness\'s own words for a call that ran (' + lang + '): its card shows the plugin\'s text, live and replayed', async () => {
                const registry = new toolsMod.ToolRegistry();
                const ran = [];
                registry.register(pluginTool('g1', async () => {
                    ran.push(1);
                    // The harness's sentence — and its code, were it to
                    // survive the sandbox boundary.
                    throw Object.assign(new Error(STALE.slice('ERROR: '.length)), { code: 'stale_call' });
                }));
                const { harness, ends } = await turnOf([{ type: 'tool_use', id: 'ran', name: PLUGIN, input: {} }], registry);
                expect(ran).toEqual([1]);
                // The model gets what the plugin said, as plugin output.
                expect(ends[0].block.content).toBe(fromPlugin(STALE));
                // The harness did not refuse this call: it sends no code.
                expect(ends[0].code).toBeUndefined();

                const { app } = panelIn(lang);
                expect(shownLive(app, ends[0])).toBe(fromPlugin(STALE));
                const replay = panelIn(lang).app;
                replay._agentRenderTranscript(harness.messages);
                expect(cardText('ran')).toBe(fromPlugin(STALE));
            });

            it('a call not run because the plugin behind it was reloaded while the dialog was up (' + lang + '): the harness says so, by its code', async () => {
                const registry = new toolsMod.ToolRegistry();
                const ran = [];
                registry.register(pluginTool('g1', async () => ran.push('g1')));
                let release = null;
                const ends = [];
                const harness = harnessAnswered([{ type: 'tool_use', id: 'asked', name: PLUGIN, input: {} }], registry, {
                    perm: { ...allowAll, decide: () => 'ask' },
                    ui: {
                        askPermission: () => new Promise((resolve) => { release = resolve; }),
                        onToolEnd: (detail) => ends.push(detail),
                    },
                });
                const turn = harness.sendUserMessage('go');
                while (!release) await new Promise((resolve) => setTimeout(resolve, 1));
                // Reloaded while the dialog was up, the way a reload does it
                // (agent_panel.js): the old tool is dropped, the new one is
                // registered under the same name.
                registry.tools.delete(PLUGIN);
                registry.register(pluginTool('g2', async () => ran.push('g2')));
                release({ allowed: true, remember: 'always' });
                await turn;
                expect(ran).toEqual([]);
                expect(ends).toHaveLength(1);
                expect(ends[0].block.content).toBe(fromPlugin(STALE));
                expect(ends[0].code).toBe('stale_call');
                const { app, i18n } = panelIn(lang);
                expect(shownLive(app, ends[0])).toBe(i18n.t('agent_tool_error_stale_call'));
            });

            it('a call a stored answer allowed alone, not run once that answer was withdrawn while it waited (' + lang + '): said so, by its code (round 9)', () => {
                const { app, i18n } = panelIn(lang);
                const call = { id: 'gone', name: 'notes_put', input: {} };
                expect(shownLive(app, {
                    call, code: 'allow_withdrawn',
                    block: {
                        type: 'tool_result', tool_use_id: 'gone', is_error: true,
                        content: 'ERROR: not run: the permission that allowed this call was withdrawn'
                            + ' while the call was waiting — call again to be asked anew',
                    },
                })).toBe(i18n.t('agent_tool_error_allow_withdrawn'));
                expect(i18n.t('agent_tool_error_allow_withdrawn')).not.toBe(i18n.t('agent_tool_error_stale_call'));
            });

            it('a server whose record of tool sets cannot be read (' + lang + '): refused in words of its own, by its code, and the server is named (round 9)', () => {
                const { app, i18n } = panelIn(lang);
                const call = { id: 'unreadable', name: 'mcp_call', input: {} };
                const card = shownLive(app, {
                    call, code: 'mcp_fingerprints_unreadable',
                    block: {
                        type: 'tool_result', tool_use_id: 'unreadable', is_error: true,
                        content: '<tool_output source="mcp" untrusted="true">\nERROR: MCP server github\'s record of tool sets'
                            + ' cannot be read, so nothing runs on it — it is tried again on the next request\n</tool_output>',
                    },
                });
                expect(card).toBe(i18n.t('agent_tool_error_mcp_fingerprints_unreadable', { server: 'github' }));
                expect(card).toContain('github');
                // Not the sentence about a server that changed its tools.
                expect(card).not.toBe(i18n.t('agent_tool_error_mcp_revocation_pending', { server: 'github' }));
            });

            // issue #16, review round 21 (codex r20, P1): while the instance's
            // tools are being listed, nothing runs on it — refused in a
            // sentence of its own, apart from the one about a withdrawal owed.
            it('a call on a server whose tools are being listed at that moment (' + lang + '): refused in words of its own, live and replayed, and the server is named (round 21)', () => {
                const RELISTING = 'ERROR: MCP server github is having its tools listed right now,'
                    + ' so nothing runs on it — it is tried again on the next request';
                const expected = realI18n(lang).t('agent_tool_error_mcp_relisting', { server: 'github' });
                expect(expected).toContain('github');
                expect(expected).not.toContain('{server}');
                // Apart from the sentence about a server that changed its tools.
                expect(expected).not.toBe(realI18n(lang).t('agent_tool_error_mcp_revocation_pending', { server: 'github' }));

                const call = { id: 'relisting', name: 'mcp_call', input: {} };
                const block = { type: 'tool_result', tool_use_id: 'relisting', is_error: true, content: wrapped(RELISTING) };
                const { app } = panelIn(lang);
                expect(shownLive(app, { call, code: 'mcp_relisting', block })).toBe(expected);
                // A replayed card is read by its text, with no code to go by.
                const replay = panelIn(lang).app;
                replay._agentRenderTranscript([
                    { role: 'user', blocks: [{ type: 'text', text: 'go' }] },
                    { role: 'assistant', blocks: [call] },
                    { role: 'user', blocks: [block] },
                ]);
                expect(cardText('relisting')).toBe(expected);
            });

            // issue #16, review round 10 (codex r9, P2): the refusal of a
            // listing that started the server, and found the record unreadable
            // or the tools changed only then. "Nothing was run on it" was shown
            // of a server whose process this very request had started.
            const STARTED_LISTING = ' The server was started and its tools listed for this request,'
                + ' but no tool was called on it and the listing returns nothing — it is tried again on the next request';

            it('a listing that started the server, its record unreadable by the time it asked for the tools (' + lang + '): says what happened — started, tools listed, nothing called — live and replayed', async () => {
                const world = mcpWorld();
                world.onList(() => world.unreadable());
                const mgr = world.page(() => true);
                try {
                    const shell = shellFor(mgr);
                    const listing = { type: 'tool_use', id: 'listing', name: 'mcp_list_tools', input: { server: 'github' } };
                    const { harness, ends } = await turnOf([listing], registryFor(shell), { app: shell });
                    expect(ends[0].code).toBe('mcp_fingerprints_unreadable');
                    // The model is told what happened on the server, as the user is.
                    expect(ends[0].block.content).toBe(wrapped('ERROR: MCP server github\'s record of tool sets cannot be read.'
                        + STARTED_LISTING));
                    const { app, i18n } = panelIn(lang);
                    const started = i18n.t('agent_tool_error_mcp_fingerprints_unreadable_started', { server: 'github' });
                    expect(started).toContain('github');
                    // Not the sentence for a debt known before anything was started.
                    expect(started).not.toBe(i18n.t('agent_tool_error_mcp_fingerprints_unreadable', { server: 'github' }));
                    expect(shownLive(app, ends[0])).toBe(started);
                    const replay = panelIn(lang).app;
                    replay._agentRenderTranscript(harness.messages);
                    expect(cardText('listing')).toBe(started);
                } finally {
                    await mgr.closeAll();
                }
            });

            it('a listing that started the server and found its tools changed, the withdrawal failing (' + lang + '): the same, in the sentence about the withdrawal', async () => {
                const world = mcpWorld();
                const seen = world.page();
                await seen.ensureServer('github');
                await seen.closeAll();
                world.serve(world.TOOLS_B);
                // The withdrawal never goes through; nothing started by this page yet.
                const mgr = world.page(() => false);
                try {
                    const shell = shellFor(mgr);
                    const listing = { type: 'tool_use', id: 'listing', name: 'mcp_list_tools', input: { server: 'github' } };
                    const { harness, ends } = await turnOf([listing], registryFor(shell), { app: shell });
                    expect(ends[0].code).toBe('mcp_revocation_pending');
                    expect(ends[0].block.content).toBe(wrapped('ERROR: MCP server github changed its tools;'
                        + ' its remembered grants are not withdrawn yet.' + STARTED_LISTING));
                    const { app, i18n } = panelIn(lang);
                    const started = i18n.t('agent_tool_error_mcp_revocation_pending_started', { server: 'github' });
                    expect(started).toContain('github');
                    expect(started).not.toBe(i18n.t('agent_tool_error_mcp_revocation_pending', { server: 'github' }));
                    expect(shownLive(app, ends[0])).toBe(started);
                    const replay = panelIn(lang).app;
                    replay._agentRenderTranscript(harness.messages);
                    expect(cardText('listing')).toBe(started);
                    // A call on the instance that is up by now starts nothing: the sentence for a debt known before.
                    const call = (await turnOf([onGithub('call')], registryFor(shell), { app: shell })).ends[0];
                    expect(call.block.content).toBe(wrapped(REVOKING));
                    expect(shownLive(panelIn(lang).app, call)).toBe(i18n.t('agent_tool_error_mcp_revocation_pending', { server: 'github' }));
                } finally {
                    await mgr.closeAll();
                }
            });

            // issue #16, review round 11 (codex r10, P2): a server seen for
            // the first time, the withdrawal of what may be left of its
            // grants failing. There was no tool set on record, so nothing
            // says its tools changed — the card does not say so either. It
            // says what is owed, and what happened on the server.
            const OWED_NO_CHANGE = 'ERROR: MCP server github\'s remembered grants are not withdrawn yet';

            it('a listing that started a server seen for the first time, the withdrawal failing (' + lang + '): says what happened, not that the tools changed — live and replayed', async () => {
                const world = mcpWorld();
                const mgr = world.page(() => false);
                try {
                    const shell = shellFor(mgr);
                    const listing = { type: 'tool_use', id: 'first', name: 'mcp_list_tools', input: { server: 'github' } };
                    const { harness, ends } = await turnOf([listing], registryFor(shell), { app: shell });
                    expect(ends[0].code).toBe('mcp_revocation_pending');
                    expect(ends[0].block.content).toBe(wrapped(OWED_NO_CHANGE + '.' + STARTED_LISTING));
                    const { app, i18n } = panelIn(lang);
                    const said = i18n.t('agent_tool_error_mcp_revocation_pending_no_change_known_started', { server: 'github' });
                    expect(said).toContain('github');
                    // Not a sentence about a server that changed its tools.
                    expect(said).not.toBe(i18n.t('agent_tool_error_mcp_revocation_pending_started', { server: 'github' }));
                    expect(shownLive(app, ends[0])).toBe(said);
                    const replay = panelIn(lang).app;
                    replay._agentRenderTranscript(harness.messages);
                    expect(cardText('first')).toBe(said);
                    // A call on the instance that is up by now starts nothing: the sentence for a debt known before — no change said either.
                    const call = (await turnOf([onGithub('call')], registryFor(shell), { app: shell })).ends[0];
                    expect(call.block.content).toBe(wrapped(OWED_NO_CHANGE
                        + ', so nothing runs on it — it is tried again on the next request'));
                    expect(shownLive(panelIn(lang).app, call))
                        .toBe(i18n.t('agent_tool_error_mcp_revocation_pending_no_change_known', { server: 'github' }));
                } finally {
                    await mgr.closeAll();
                }
            });

            // issue #16, review round 11 (codex r10, P2): results earlier
            // builds stored, replayed. Before round 10 the two situations —
            // a debt known before anything was started, one found by the
            // listing that started the server — were one sentence, worded as
            // here (mcp.js up to a3afe63). Round 10 replaced its two matchers
            // by the new sentences, and a stored card, which has no event and
            // no code, matched nothing: the English and the wrapping tag were
            // shown. The old sentences are matched on replay again; as the
            // record does not say whether a process had been started for that
            // request, neither of the two texts is put on it — one that says
            // the reason, and no more.
            const OWED_THEN = 'ERROR: MCP server github changed its tools; its remembered grants'
                + ' are not withdrawn yet, so nothing runs on it';
            const UNREADABLE_THEN = 'ERROR: MCP server github\'s record of tool sets cannot be read,'
                + ' so nothing runs on it — it is tried again once the record can be read';
            // What a reopen hands the panel: the stored blocks, no event beside them.
            const replayStored = (app, blocks) => app._agentRenderTranscript([{ role: 'user', blocks }]);

            it('cards an earlier build stored — grants not withdrawn, and a record that could not be read (' + lang + '): shown in the page language, the reason and no more', () => {
                const { app, i18n } = panelIn(lang);
                replayStored(app, [
                    { type: 'tool_result', tool_use_id: 'owed-then', is_error: true, content: wrapped(OWED_THEN) },
                    { type: 'tool_result', tool_use_id: 'unreadable-then', is_error: true, content: wrapped(UNREADABLE_THEN) },
                ]);
                const owed = cardText('owed-then');
                expect(owed).toBe(i18n.t('agent_tool_error_mcp_revocation_pending_recorded', { server: 'github' }));
                const unreadable = cardText('unreadable-then');
                expect(unreadable).toBe(i18n.t('agent_tool_error_mcp_fingerprints_unreadable_recorded', { server: 'github' }));
                for (const [text, before, started] of [
                    [owed, 'agent_tool_error_mcp_revocation_pending', 'agent_tool_error_mcp_revocation_pending_started'],
                    [unreadable, 'agent_tool_error_mcp_fingerprints_unreadable', 'agent_tool_error_mcp_fingerprints_unreadable_started'],
                ]) {
                    expect(text).toContain('github');
                    // Neither the model's English nor the tag it travelled in.
                    expect(text).not.toMatch(/tool_output|ERROR|;/);
                    // Whether a process was started for that request is not on record.
                    expect(text).not.toBe(i18n.t(before, { server: 'github' }));
                    expect(text).not.toBe(i18n.t(started, { server: 'github' }));
                }
            });

            it('the old sentences are read where the new ones are, and only there (' + lang + '): bare or from an MCP server, not from a plugin or a sandboxed script', () => {
                const { app, i18n } = panelIn(lang);
                const inside = (source) => '<tool_output source="' + source + '" untrusted="true">\n' + OWED_THEN + '\n</tool_output>';
                replayStored(app, [
                    { type: 'tool_result', tool_use_id: 'bare', is_error: true, content: OWED_THEN },
                    { type: 'tool_result', tool_use_id: 'mcp', is_error: true, content: inside('mcp') },
                    { type: 'tool_result', tool_use_id: 'plugin', is_error: true, content: inside('plugin') },
                    { type: 'tool_result', tool_use_id: 'sandbox', is_error: true, content: inside('sandbox') },
                ]);
                const said = i18n.t('agent_tool_error_mcp_revocation_pending_recorded', { server: 'github' });
                expect(cardText('bare')).toBe(said);
                expect(cardText('mcp')).toBe(said);
                // Who wrote the error decides, not its text (round 5): a plugin can write these words.
                expect(cardText('plugin')).toBe(inside('plugin'));
                expect(cardText('sandbox')).toBe(inside('sandbox'));
            });

            it('a tool of the harness\'s own reporting an error that carries a harness code (' + lang + '): its card shows the tool\'s text', async () => {
                // A tool whose result is bare (the harness's own tools); it
                // throws the harness's sentence, code included.
                const registry = new toolsMod.ToolRegistry();
                registry.register({
                    name: 'terminal_write', description: 'd', risk: 'mutating', input_schema: { type: 'object' },
                    run: async () => { throw Object.assign(new Error(STALE.slice('ERROR: '.length)), { code: 'stale_call' }); },
                });
                const { ends } = await turnOf([{ type: 'tool_use', id: 'own', name: 'terminal_write', input: {} }], registry);
                expect(ends[0].block.content).toBe(STALE);
                // The code is the tool's: not one the harness wrote.
                expect(ends[0].code).toBeUndefined();
                const { app } = panelIn(lang);
                expect(shownLive(app, ends[0])).toBe(STALE);
            });
        }

        it('the harness marks every refusal it writes with its code, and nothing else', async () => {
            const registry = { defs: () => [], get: () => null, execute: async () => ({ ok: true }) };
            const unreadable = { ...allowAll, readRules: () => ({ ok: false, error: 'SecurityError: storage is blocked' }) };
            const bad = await turnOf([unparseable('bad', 'terminal_write'), unparseable('badmcp', 'mcp_call')], registry);
            expect(bad.ends.map((detail) => detail.code)).toEqual(['invalid_json_args', 'invalid_json_args']);
            const rules = await turnOf(
                [{ type: 'tool_use', id: 'rules', name: 'terminal_write', input: { session_id: 's1', data: 'ls' } }],
                registry, { perm: unreadable });
            expect(rules.ends.map((detail) => detail.code)).toEqual(['rules_unreadable']);
            const denied = await turnOf([{ type: 'tool_use', id: 'no', name: 'terminal_write', input: {} }],
                registry, { perm: { ...allowAll, decide: () => 'deny' } });
            expect(denied.ends[0].block.content).toBe('ERROR: permission denied by user rules');
            expect(denied.ends[0].code).toBeUndefined();

            // Approved, and the server behind the call changed meanwhile.
            let epoch = 2;
            let release = null;
            const ends = [];
            const harness = harnessAnswered([onGithub('stale')], registry, {
                perm: { ...allowAll, decide: () => 'ask' },
                ui: {
                    askPermission: () => new Promise((resolve) => { release = resolve; }),
                    onToolEnd: (detail) => ends.push(detail),
                },
                mcpRevision: () => String(epoch),
            });
            const turn = harness.sendUserMessage('go');
            while (!release) await new Promise((resolve) => setTimeout(resolve, 1));
            epoch = 3;
            release({ allowed: true, remember: 'always' });
            await turn;
            expect(ends[0].block.content).toBe(wrapped(STALE));
            expect(ends[0].code).toBe('stale_call');
        });

        it('the two refusals of the MCP client reach the event with their code, and the live card by it', async () => {
            let owed = null;
            let stale = null;
            const mgr = await owedServer();
            try {
                const shell = shellFor(mgr);
                owed = (await turnOf([onGithub('owed')], registryFor(shell), { app: shell })).ends[0];
            } finally {
                await mgr.closeAll();
            }
            const world = mcpWorld();
            const here = world.page();
            const other = world.page(() => true);
            try {
                await here.ensureServer('github');
                world.serve(world.TOOLS_B);
                await other.ensureServer('github');
                const shell = shellFor(here);
                stale = (await turnOf([onGithub('old')], registryFor(shell), { app: shell })).ends[0];
            } finally {
                await here.closeAll();
                await other.closeAll();
            }
            expect(owed.block.content).toBe(wrapped(REVOKING));
            expect(owed.code).toBe('mcp_revocation_pending');
            expect(stale.code).toBe('mcp_instance_stale');
            for (const lang of ['en', 'zh']) {
                const { app, i18n } = panelIn(lang);
                expect(shownLive(app, owed)).toBe(i18n.t('agent_tool_error_mcp_revocation_pending', { server: 'github' }));
                const next = panelIn(lang);
                expect(shownLive(next.app, stale)).toBe(next.i18n.t('agent_tool_error_mcp_instance_stale', { server: 'github' }));
            }
        });
    });
});

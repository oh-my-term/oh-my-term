import { describe, expect, it, vi } from 'vitest';
import { createBuiltinTools, TOOL_GROUPS } from '../../agent/tools.js';

function makeMockApp() {
    const pages = new Map();
    const watchers = [];
    const actions = [];
    const scripts = new Map();

    const app = {
        _shellInfo: {
            platform: 'macos',
            page_sessions: true,
            agent: { secrets: true, http: true, fs: true, mcp: true, bash: true },
        },
        sessions: [
            { id: 'dev1~s1', name: 'remote-shell', status: 'running', device_id: 'dev1' },
        ],
        terminals: {},
        _pageNativeOpen: new Set(),
        api: vi.fn(async (method, path) => {
            if (method === 'GET' && path === '/api/v1/terminal/sessions') {
                return [{ id: 'dev1~s1', name: 'remote-shell', status: 'running', device_id: 'dev1' }];
            }
            return [];
        }),
        _pageSessionsSupported: () => true,
        _isPageSession: (sid) => pages.has(sid) || app.sessions.some((s) => s.id === sid && s.session_kind === 'page'),
        _ensureNativePageOpen: vi.fn(async (sid) => { app._pageNativeOpen.add(sid); return true; }),
        createPageSession: vi.fn(async ({ url, name, group, tags, preset, yolo, visible, viewport, partition, close_policy }) => {
            const id = 'page_test_1';
            const row = {
                id,
                name: name || 'Gemini (Carbon)',
                group_name: group || 'Web Pages',
                tags: tags || [],
                partition: partition || 'default',
                visible: visible !== false,
                viewport: viewport || { width: 1280, height: 800 },
                close_policy: close_policy || 'manual',
                session_kind: 'page',
                is_local_page: true,
                status: 'running',
                url: url || 'https://gemini.google.com/app',
                preset: preset || 'gemini',
                yolo: !!yolo,
                page_state: 'idle',
                auto_approved_count: 0,
                downloads_count: 1,
            };
            pages.set(id, row);
            app.sessions.push(row);
            app._pageNativeOpen.add(id);
            return row;
        }),
        deletePageSession: vi.fn(async (sid) => {
            pages.delete(sid);
            app._pageNativeOpen.delete(sid);
            app.sessions = app.sessions.filter((s) => s.id !== sid);
        }),
        _pageSetYolo: vi.fn(async (sid, enabled) => {
            const r = pages.get(sid);
            if (r) r.yolo = !!enabled;
            return !!enabled;
        }),
        _pageSetRules: vi.fn(async (sid, rules) => {
            const r = pages.get(sid);
            if (r) r.rules = rules;
            return rules;
        }),
        _pageNavigate: vi.fn(async (sid, url) => {
            const r = pages.get(sid);
            if (r) r.url = url;
            return url;
        }),
        _pageReload: vi.fn(async () => {}),
        _pageNavigateHistory: vi.fn(async () => {}),
        _pageRunAction: vi.fn(async (sid, action, payload) => {
            actions.push({ sid, action, payload });
            if (action === 'dom_snapshot') {
                return {
                    ok: true,
                    mode: payload.since ? 'diff' : (payload.full ? 'full' : 'pruned'),
                    snapshot_id: 'snap_1_abc',
                    url: 'https://gemini.google.com/app',
                    state: 'awaiting_approval',
                    intervention_candidates: [
                        { selector: 'button[aria-label="允许"]', text: '允许', intervention_score: 90, yolo_hard_denied: false },
                    ],
                    tree: { tag: 'body', selector: 'body', visible: true, children: [] },
                };
            }
            if (action === 'wait_for') {
                return { ok: true, condition: payload.condition, matched: true, timed_out: false, elapsed_ms: 42 };
            }
            if (action === 'click') {
                return { ok: true, clicked: true, selector: payload.selector || 'button', dom_changed: true, url_changed: false };
            }
            if (action === 'type') {
                return { ok: true, typed: true, selector: payload.selector || 'textarea', dom_changed: true };
            }
            if (action === 'press') {
                return { ok: true, pressed: payload.key, dom_changed: true, url_changed: false };
            }
            if (action === 'audit_log') {
                return { ok: true, count: 1, entries: [{ button_text: '允许', matched_rule: '允许' }] };
            }
            if (action === 'read_state') {
                return { ok: true, page_id: sid, url: 'https://gemini.google.com/app', state: 'idle', yolo: true, items: [] };
            }
            if (action === 'eval') {
                return { ok: true, result: { answer: 42, items: ['a', 'b'] } };
            }
            return { ok: true, sent: true };
        }),
        _pageListDownloads: vi.fn(async () => ([
            { id: 'dl_1', filename: 'report.json', path: '/tmp/report.json', size_bytes: 18, success: true },
        ])),
        _pageReadDownload: vi.fn(async (_sid, dlId) => ({
            ok: true,
            download: { id: dlId, filename: 'report.json', path: '/tmp/report.json' },
            mime_type: 'application/json',
            encoding: 'utf8',
            truncated: false,
            content: '{"total":2}',
        })),
        _pageInjectScript: vi.fn(async (sid, opts) => {
            const id = 'inj_test123';
            scripts.set(id, { injection_id: id, ...opts });
            return { ok: true, injection: { injection_id: id, name: opts.name || 'probe', world: opts.world, persist: opts.persist } };
        }),
        _pageEjectScript: vi.fn(async (_sid, injId) => {
            const removed = scripts.get(injId) || { injection_id: injId };
            scripts.delete(injId);
            return { ok: true, ejected: removed };
        }),
        _pageListScripts: vi.fn(async (sid) => ({
            ok: true,
            page_id: sid,
            builtin_probe: { installed: true, name: 'builtin-human-intervention-probe' },
            scripts: Array.from(scripts.values()),
            audit: [],
        })),
        _agentRegisterWatcher: vi.fn((opts) => {
            watchers.push(opts);
            return { watch_id: 'watch-page-1', session_id: opts.sessionId, session_kind: 'page', events: opts.events };
        }),
        _actions: actions,
        _watchers: watchers,
    };
    return app;
}

describe('Osan Page Session tools & event bus', () => {
    it('registers the compressed page_sessions tool group (6 unified page_* tools) and remote_files session_file_* group', () => {
        const group = TOOL_GROUPS.find((g) => g.id === 'page_sessions');
        expect(group).toBeTruthy();
        expect(group.tools).toEqual([
            'page_create', 'page_read', 'page_prompt',
            'page_act', 'page_control', 'page_script',
        ]);
        const remoteFiles = TOOL_GROUPS.find((g) => g.id === 'remote_files');
        expect(remoteFiles).toBeTruthy();
        expect(remoteFiles.tools).toEqual([
            'session_file_list', 'session_file_read', 'session_file_view_image',
            'session_file_upload', 'session_file_delete',
        ]);
    });

    it('creates, inspects DOM snapshot, controls, injects/ejects scripts, subscribes to page events, and closes a Page Session under strict scope', async () => {
        const app = makeMockApp();
        const state = {
            createdSessions: new Map(),
            scope: { mode: 'scoped', deviceIds: [], sessionIds: [] },
        };
        const registry = createBuiltinTools({ app, state });
        const ctx = { scope: state.scope, agent: { sessionId: 'chat-1', selfStatus: () => ({}) } };

        const runTool = async (name, args) => {
            const out = await registry.execute(name, args, ctx);
            if (!out.ok) throw new Error(out.error || `${name} failed`);
            return out.result;
        };

        // osan_status reports page_sessions capability
        const status = await runTool('osan_status', {});
        expect(status.host.capabilities.page_sessions).toBe(true);

        // Unauthorized page session is rejected by scope
        await expect(runTool('page_dom_snapshot', { session_id: 'page_other' }))
            .rejects.toThrow(/scope|not authorized|not in scope/i);

        // Creating a Page Session adds it to createdSessions scope automatically
        const created = await runTool('page_session_create', {
            url: 'https://gemini.google.com/app',
            name: 'Gemini Carbon',
            group: 'Workers',
            tags: ['batch', 'gemini'],
            partition: 'ephemeral',
            visible: false,
            viewport: { width: 1440, height: 900 },
            close_policy: 'manual',
            yolo: true,
        });
        expect(created.created).toBe(true);
        expect(created.session_id).toBe('page_test_1');
        expect(created.group).toBe('Workers');
        expect(created.tags).toEqual(['batch', 'gemini']);
        expect(created.partition).toBe('ephemeral');
        expect(created.visible).toBe(false);

        // session_list includes the local page session
        const listed = await runTool('session_list', {});
        const pageRow = listed.sessions.find((s) => s.id === 'page_test_1');
        expect(pageRow).toBeTruthy();
        expect(pageRow.session_kind).toBe('page');
        expect(pageRow.yolo).toBe(true);

        // DOM snapshot returns structured tree + intervention candidates
        const snap = await runTool('page_dom_snapshot', { session_id: 'page_test_1' });
        expect(snap.ok).toBe(true);
        expect(snap.snapshot_id).toBe('snap_1_abc');
        expect(snap.intervention_candidates[0].intervention_score).toBe(90);

        // Incremental diff passes `since`
        const diff = await runTool('page_dom_snapshot', { session_id: 'page_test_1', since: 'snap_1_abc' });
        expect(diff.mode).toBe('diff');

        // wait_for (intervention + network_idle), click, type, press, eval, downloads
        const waited = await runTool('page_wait_for', { session_id: 'page_test_1', condition: 'intervention' });
        expect(waited.matched).toBe(true);
        const netWaited = await runTool('page_wait_for', { session_id: 'page_test_1', condition: 'network_idle', idle_ms: 500 });
        expect(netWaited.matched).toBe(true);

        const evalRes = await runTool('page_eval', { session_id: 'page_test_1', code: 'return { answer: 42 };' });
        expect(evalRes.ok).toBe(true);
        expect(evalRes.result.answer).toBe(42);

        const dlList = await runTool('page_downloads', { session_id: 'page_test_1' });
        expect(dlList.count).toBe(1);
        const dlRead = await runTool('page_downloads', { session_id: 'page_test_1', download_id: 'dl_1' });
        expect(dlRead.ok).toBe(true);
        expect(dlRead.content).toBe('{"total":2}');

        const clicked = await runTool('page_click', { session_id: 'page_test_1', selector: 'button[aria-label="允许"]' });
        expect(clicked.dom_changed).toBe(true);

        const typed = await runTool('page_type', { session_id: 'page_test_1', text: 'hello' });
        expect(typed.typed).toBe(true);

        const pressed = await runTool('page_press', { session_id: 'page_test_1', key: 'Enter' });
        expect(pressed.pressed).toBe('Enter');

        // screenshot transparently reports non-wired raster capture
        const shot = await runTool('page_screenshot', { session_id: 'page_test_1' });
        expect(shot.supported).toBe(false);
        expect(shot.primary_channel).toBe('page_read(view:"snapshot")');

        // inject / list / eject script
        const inj = await runTool('page_inject_script', {
            session_id: 'page_test_1',
            name: 'gemini-quota-probe',
            world: 'isolated',
            persist: true,
            code: 'omt.emit("ready", { ok: true });',
        });
        expect(inj.ok).toBe(true);
        expect(inj.injection.injection_id).toBe('inj_test123');

        const scriptsList = await runTool('page_list_scripts', { session_id: 'page_test_1' });
        expect(scriptsList.scripts).toHaveLength(1);
        expect(scriptsList.builtin_probe.installed).toBe(true);

        const ej = await runTool('page_eject_script', { session_id: 'page_test_1', injection_id: 'inj_test123' });
        expect(ej.ok).toBe(true);

        // watch_subscribe registers Page Session events without WS attach
        const watch = await runTool('watch_subscribe', {
            session_id: 'page_test_1',
            events: ['page_intervention', 'page_dom_idle', 'page_navigation', 'page_error', 'page_script_event'],
        });
        expect(watch.session_kind).toBe('page');
        expect(app._watchers[0].events).toContain('page_intervention');
        expect(app._watchers[0].events).toContain('page_script_event');

        // Control: set_rules + audit_log
        await runTool('page_session_control', {
            session_id: 'page_test_1',
            action: 'set_rules',
            rules: { approve_button_texts: ['允许', 'Allow'] },
        });
        const audit = await runTool('page_session_control', {
            session_id: 'page_test_1',
            action: 'audit_log',
        });
        expect(audit.count).toBe(1);

        // Close cleans up
        const closed = await runTool('page_session_close', { session_id: 'page_test_1' });
        expect(closed.closed).toBe(true);
        expect(state.createdSessions.has('page_test_1')).toBe(false);
    });
});

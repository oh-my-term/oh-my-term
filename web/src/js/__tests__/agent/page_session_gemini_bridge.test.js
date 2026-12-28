// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { fragmentClass, readSource } from '../helpers/source.js';
import * as toolsMod from '../../agent/tools.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../../../../..');
const PAGE_SESSION_RS = path.join(REPO_ROOT, 'crates/omtn_page_session_core.rs');

// Extract the exact JS bridge template embedded in `build_bridge_init_script()`
// from Rust so jsdom tests exercise the real production bridge script.
function loadBridgeScript({ pageId = 'page_gemini_test', nonce = 'testnonce1234', yolo = false, rules = {} } = {}) {
    const src = fs.readFileSync(PAGE_SESSION_RS, 'utf8');
    const anchor = 'fn build_bridge_init_script(';
    const fnStart = src.indexOf(anchor);
    if (fnStart < 0) throw new Error('build_bridge_init_script not found');
    const rawStart = src.indexOf('r#"(function() {{', fnStart);
    const rawEnd = src.indexOf('}})();"#', rawStart);
    if (rawStart < 0 || rawEnd < 0) throw new Error('bridge raw string literal bounds not found');
    let tmpl = src.slice(rawStart + 3, rawEnd + 6);
    // Unescape Rust format! double braces {{ -> { and }} -> }
    tmpl = tmpl.replace(/\{\{/g, '{').replace(/\}\}/g, '}');
    tmpl = tmpl
        .replace('{page_id_json}', JSON.stringify(pageId))
        .replace('{nonce_json}', JSON.stringify(nonce))
        .replace('{yolo_lit}', yolo ? 'true' : 'false')
        .replace('{rules_json}', JSON.stringify(rules));
    return tmpl;
}

function mockRect(el, { x = 0, y = 0, width = 0, height = 0 } = {}) {
    el.getBoundingClientRect = () => ({
        x, y, left: x, top: y, right: x + width, bottom: y + height, width, height,
    });
}

function installBridgeInDom({ hostname = 'gemini.google.com', yolo = false, rules = {}, nonce = 'testnonce1234' } = {}) {
    const reports = [];
    const pending = new Map();
    Object.defineProperty(window, 'location', {
        configurable: true,
        value: new URL(`https://${hostname}/app/test-conv`),
    });
    window.__TAURI_INTERNALS__ = {
        invoke: vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_report') {
                reports.push(args);
                if (args.kind === 'action_result' && args.requestId && pending.has(args.requestId)) {
                    const resolve = pending.get(args.requestId);
                    pending.delete(args.requestId);
                    resolve(args.payload);
                }
            }
            return {};
        }),
    };
    // Delete previous non-configurable globals cleanly via iframe? No, use a fresh Function scope per test via jsdom's window
    // Since Object.defineProperty sets configurable:false on window.__omtPageDispatch, we run inside a fresh VM-like wrapper
    // only if not already defined; wait: in jsdom we can run inside a fresh JSDOM instance per test!
    return { reports, pending, nonce, yolo, rules };
}

import { JSDOM } from 'jsdom';

function createBridgeEnv({ url = 'https://gemini.google.com/app/conv-1', yolo = false, rules = {} } = {}) {
    const nonce = 'nonce_bridge_test_01';
    const dom = new JSDOM('<!doctype html><html><body></body></html>', {
        url,
        runScripts: 'dangerously',
        pretendToBeVisual: true,
    });
    const win = dom.window;
    const doc = win.document;

    // Polyfill DataTransfer if jsdom omits it
    if (typeof win.DataTransfer !== 'function') {
        class MockDataTransfer {
            constructor() {
                this._files = [];
                this.items = {
                    add: (f) => { this._files.push(f); },
                };
            }
            get files() {
                const arr = this._files.slice();
                Object.defineProperty(arr, 'item', { value: (i) => arr[i] || null });
                return arr;
            }
        }
        win.DataTransfer = MockDataTransfer;
        // Allow assigning MockDataTransfer.files onto HTMLInputElement.prototype.files in jsdom
        const filesMap = new WeakMap();
        Object.defineProperty(win.HTMLInputElement.prototype, 'files', {
            configurable: true,
            get() { return filesMap.get(this) || []; },
            set(v) { filesMap.set(this, v); },
        });
    }

    const reports = [];
    const pending = new Map();
    let reqSeq = 0;

    win.__TAURI_INTERNALS__ = {
        invoke: async (cmd, args) => {
            if (cmd === 'page_session_report') {
                reports.push(args);
                if (args.kind === 'action_result' && args.requestId && pending.has(args.requestId)) {
                    const resolve = pending.get(args.requestId);
                    pending.delete(args.requestId);
                    resolve(args.payload);
                }
            }
            return {};
        },
    };

    const script = loadBridgeScript({ pageId: 'page_gemini_test', nonce, yolo, rules });
    win.eval(script);

    const dispatch = (action, payload = {}) => new Promise((resolve) => {
        const reqId = 'req-' + (++reqSeq);
        pending.set(reqId, resolve);
        win.__omtPageDispatch(nonce, reqId, action, payload);
    });

    const cleanup = () => dom.window.close();
    return { dom, win, doc, reports, dispatch, cleanup };
}

describe('Page Session Gemini bridge state machine, mode API, 6-state outcomes, and file upload', () => {
    const envs = [];
    const track = (env) => { envs.push(env); return env; };

    afterEach(() => {
        while (envs.length) {
            try { envs.pop().cleanup(); } catch (_) {}
        }
    });

    it('P0: ignores decorative aria-busy (968x24 markdown & 708x0 live-region) even when document.hidden is true, while keeping real deferred-window spinner detection', async () => {
        // Case 1: visible/laid-out body (1280x800) with document.hidden === true (WKWebView child window behavior)
        const env = track(createBridgeEnv({ url: 'https://gemini.google.com/app/task-1' }));
        const { doc, dispatch } = env;
        Object.defineProperty(doc, 'hidden', { configurable: true, get: () => true });
        Object.defineProperty(doc, 'visibilityState', { configurable: true, get: () => 'hidden' });
        mockRect(doc.body, { width: 1280, height: 800 });

        const md = doc.createElement('div');
        md.className = 'markdown markdown-main-panel md-content';
        md.setAttribute('aria-busy', 'true');
        md.textContent = 'OK';
        mockRect(md, { width: 968, height: 24 });

        const liveRegion = doc.createElement('div');
        liveRegion.className = 'hotline-card-live-region';
        liveRegion.setAttribute('aria-busy', 'true');
        mockRect(liveRegion, { width: 708, height: 0 });

        const resp = doc.createElement('model-response');
        resp.textContent = 'OK';
        mockRect(resp, { width: 968, height: 24 });
        doc.body.append(md, liveRegion, resp);

        const idleState = await dispatch('read_state', { limit: 5 });
        expect(idleState.ok).toBe(true);
        expect(idleState.state).toBe('idle');
        expect(idleState.outcome).toBe('success');

        // When Stop response button appears and is visible, Gemini is definitively `thinking`
        const stopBtn = doc.createElement('button');
        stopBtn.setAttribute('aria-label', 'Stop response');
        mockRect(stopBtn, { width: 36, height: 36 });
        doc.body.appendChild(stopBtn);
        const thinkingState = await dispatch('read_state', { limit: 5 });
        expect(thinkingState.state).toBe('thinking');

        // Removing Stop response immediately returns to `idle` even with decorative aria-busy still present
        stopBtn.remove();
        const afterStop = await dispatch('read_state', { limit: 5 });
        expect(afterStop.state).toBe('idle');

        // Case 2: truly layout-deferred hidden native window (body rect = 0x0, children > 0)
        const hiddenEnv = track(createBridgeEnv({ url: 'https://gemini.google.com/app/hidden-1' }));
        mockRect(hiddenEnv.doc.body, { width: 0, height: 0 });
        const bar = hiddenEnv.doc.createElement('mat-progress-bar');
        bar.setAttribute('mode', 'indeterminate');
        mockRect(bar, { width: 0, height: 0 });
        hiddenEnv.doc.body.appendChild(bar);
        const hiddenThinking = await hiddenEnv.dispatch('read_state', {});
        expect(hiddenThinking.state).toBe('thinking');

        // Determinate progress bar must NOT trigger thinking
        bar.setAttribute('mode', 'determinate');
        const hiddenIdle = await hiddenEnv.dispatch('read_state', {});
        expect(hiddenIdle.state).toBe('idle');
    });

    it('A: reads Chat/Task mode + Carbon model label and switches Task mode idempotently with aria-pressed polling', async () => {
        const env = track(createBridgeEnv({ url: 'https://gemini.google.com/app/mode-1' }));
        const { doc, dispatch } = env;
        mockRect(doc.body, { width: 1280, height: 800 });

        const toggleWrap = doc.createElement('chat-spark-toggle');
        const seg1 = doc.createElement('gem-segmented-button');
        const chatBtn = doc.createElement('button');
        chatBtn.setAttribute('aria-pressed', 'true');
        chatBtn.textContent = 'Chat';
        mockRect(chatBtn, { width: 64, height: 32 });
        seg1.appendChild(chatBtn);

        const seg2 = doc.createElement('gem-segmented-button');
        const taskBtn = doc.createElement('button');
        taskBtn.setAttribute('aria-pressed', 'false');
        taskBtn.textContent = 'Task';
        mockRect(taskBtn, { width: 64, height: 32 });
        seg2.appendChild(taskBtn);

        let taskClickCount = 0;
        taskBtn.addEventListener('click', () => {
            taskClickCount += 1;
            // Simulate Angular animation delay before aria-pressed flips
            env.win.setTimeout(() => {
                chatBtn.setAttribute('aria-pressed', 'false');
                taskBtn.setAttribute('aria-pressed', 'true');
            }, 120);
        });

        const modePicker = doc.createElement('button');
        modePicker.setAttribute('data-test-id', 'bard-mode-menu-button');
        modePicker.setAttribute('aria-label', 'Open mode picker, currently Carbon');
        modePicker.textContent = 'Carbon';
        mockRect(modePicker, { width: 90, height: 32 });

        toggleWrap.append(seg1, seg2);
        doc.body.append(toggleWrap, modePicker);

        const before = await dispatch('read_state', {});
        expect(before.page_mode).toBe('chat');
        expect(before.model_label).toBe('Carbon');
        expect(before.available_modes.map((m) => m.id)).toEqual(['chat', 'task']);

        // Switch to Task mode -> clicks once, polls aria-pressed, verifies true
        const switched = await dispatch('set_mode', { mode: 'task' });
        expect(switched.ok).toBe(true);
        expect(switched.changed).toBe(true);
        expect(switched.verified).toBe(true);
        expect(switched.before_pressed).toBe(false);
        expect(switched.after_pressed).toBe(true);
        expect(switched.page_mode).toBe('task');
        expect(switched.model_label).toBe('Carbon');
        expect(taskClickCount).toBe(1);

        // Idempotent second call -> does NOT click again, returns changed:false & after_pressed:true
        const again = await dispatch('set_mode', { mode: 'task' });
        expect(again.ok).toBe(true);
        expect(again.changed).toBe(false);
        expect(again.verified).toBe(true);
        expect(again.after_pressed).toBe(true);
        expect(taskClickCount).toBe(1);
    });

    it('B: distinguishes success / failed (4 structured codes) / awaiting_user_input (never YOLO) and preserves legacy turn_done fields', async () => {
        const env = track(createBridgeEnv({ url: 'https://gemini.google.com/app/states-1', yolo: true }));
        const { doc, reports, dispatch } = env;
        mockRect(doc.body, { width: 1280, height: 800 });

        // 1) Inert comment-only spark-waiting-for-user-banner must NOT activate awaiting_user_input
        const banner = doc.createElement('spark-waiting-for-user-banner');
        banner.innerHTML = '<!---->';
        mockRect(banner, { width: 600, height: 40 });
        doc.body.appendChild(banner);
        expect((await dispatch('read_state', {})).state).toBe('idle');

        // 2) Active thinking -> awaiting_user_input with YOLO ON: MUST NOT auto-click!
        const stopBtn = doc.createElement('button');
        stopBtn.setAttribute('aria-label', 'Stop response');
        mockRect(stopBtn, { width: 32, height: 32 });
        doc.body.appendChild(stopBtn);
        // Trigger tickObserver via set_yolo so lastState becomes 'thinking'
        await dispatch('set_yolo', { enabled: true });

        let bannerBtnClicks = 0;
        banner.innerHTML = '<div>Which target branch should I deploy?</div><button>Continue</button>';
        const bannerBtn = banner.querySelector('button');
        mockRect(bannerBtn, { width: 90, height: 32 });
        bannerBtn.addEventListener('click', () => { bannerBtnClicks += 1; });
        stopBtn.remove();
        await dispatch('set_yolo', { enabled: true });

        expect(bannerBtnClicks).toBe(0);
        const waitRead = await dispatch('read_state', {});
        expect(waitRead.state).toBe('awaiting_user_input');
        expect(waitRead.outcome).toBe('awaiting_user_input');
        expect(waitRead.waiting_summary).toContain('Which target branch');

        const turnDoneWait = reports.filter((r) => r.kind === 'turn_done').at(-1);
        expect(turnDoneWait).toBeTruthy();
        expect(turnDoneWait.payload.outcome).toBe('awaiting_user_input');
        expect(turnDoneWait.payload.waiting_summary).toContain('Which target branch');
        expect(turnDoneWait.payload).toHaveProperty('last_reply');
        expect(turnDoneWait.payload).toHaveProperty('quiet_ms');
        expect(turnDoneWait.payload).toHaveProperty('timestamp');
        const approvalEv = reports.filter((r) => r.kind === 'approval_needed').at(-1);
        expect(approvalEv.payload.intervention_kind).toBe('awaiting_user_input');
        expect(approvalEv.payload.yolo_blocked).toBe(true);
        expect(approvalEv.payload.blocked_reason).toBe('awaiting_user_input_never_yolo');

        // 3) Clear banner & test thinking -> failed for all 4 structured failure codes
        banner.innerHTML = '<!---->';
        const errBox = doc.createElement('div');
        errBox.className = 'error-message';
        mockRect(errBox, { width: 400, height: 40 });
        doc.body.appendChild(errBox);

        const cases = [
            ['You reached your limit, please try again later.', 'quota_or_rate_limit'],
            ['Something went wrong while generating a response.', 'generation_error'],
            ['Network error: failed to fetch response.', 'network_error'],
            ['This request violates our policies and safety policy.', 'safety_blocked'],
        ];
        for (const [msg, expectedCode] of cases) {
            errBox.textContent = '';
            doc.body.appendChild(stopBtn);
            await dispatch('set_yolo', { enabled: true }); // enter thinking
            stopBtn.remove();
            errBox.textContent = msg;
            await dispatch('set_yolo', { enabled: true }); // transition thinking -> failed
            const st = await dispatch('read_state', {});
            expect(st.state).toBe('failed');
            expect(st.outcome).toBe('failed');
            expect(st.failure_code).toBe(expectedCode);
            expect(st.failure_reason).toContain(msg.slice(0, 20));
            const td = reports.filter((r) => r.kind === 'turn_done').at(-1);
            expect(td.payload.outcome).toBe('failed');
            expect(td.payload.failure_code).toBe(expectedCode);
            expect(td.payload.failure_reason).toContain(msg.slice(0, 20));
        }

        // 4) thinking -> idle with assistant reply emits turn_done outcome: "success"
        errBox.remove();
        doc.body.appendChild(stopBtn);
        await dispatch('set_yolo', { enabled: true });
        const replyEl = doc.createElement('model-response');
        replyEl.textContent = 'Deployment finished cleanly.';
        mockRect(replyEl, { width: 600, height: 40 });
        doc.body.appendChild(replyEl);
        stopBtn.remove();
        await dispatch('set_yolo', { enabled: true });
        const tdOk = reports.filter((r) => r.kind === 'turn_done').at(-1);
        expect(tdOk.payload.outcome).toBe('success');
        expect(tdOk.payload.failure_code).toBeNull();
        expect(tdOk.payload.failure_reason).toBeNull();
        expect(tdOk.payload.last_reply).toContain('Deployment finished cleanly.');
    });

    it('C: uploads files to best-matching hidden <input type="file"> via files setter + change event and verifies chips', async () => {
        const env = track(createBridgeEnv({ url: 'https://gemini.google.com/app/upload-1' }));
        const { doc, dispatch } = env;
        mockRect(doc.body, { width: 1280, height: 800 });

        const docInput = doc.createElement('input');
        docInput.type = 'file';
        docInput.hidden = true;
        docInput.setAttribute('accept', '.txt,.pdf,.csv,.zip');
        docInput.setAttribute('data-testid', 'doc-file-input');

        const mediaInput = doc.createElement('input');
        mediaInput.type = 'file';
        mediaInput.hidden = true;
        mediaInput.setAttribute('accept', 'image/*,video/*');
        mediaInput.setAttribute('data-testid', 'media-file-input');

        const received = [];
        docInput.addEventListener('change', (ev) => {
            const f = ev.target.files[0];
            received.push({ which: 'doc', name: f.name, type: f.type, size: f.size });
            const chip = doc.createElement('button');
            chip.setAttribute('aria-label', `close ${f.name}`);
            chip.textContent = `TXT ${f.name}`;
            mockRect(chip, { width: 140, height: 28 });
            doc.body.appendChild(chip);
        });
        mediaInput.addEventListener('change', (ev) => {
            const f = ev.target.files[0];
            received.push({ which: 'media', name: f.name, type: f.type, size: f.size });
        });
        doc.body.append(docInput, mediaInput);

        const txtB64 = Buffer.from('a\nb\nc\n').toString('base64');
        const resDoc = await dispatch('upload_file', {
            filename: 'omt-probe.txt',
            mime_type: 'text/plain',
            data_b64: txtB64,
        });
        expect(resDoc.ok).toBe(true);
        expect(resDoc.uploaded).toBe(true);
        expect(resDoc.files_assigned).toBe(1);
        expect(resDoc.change_dispatched).toBe(true);
        expect(resDoc.matched_accept).toBe('.txt,.pdf,.csv,.zip');
        expect(resDoc.chip_detected).toBe(true);
        expect(resDoc.new_attachment_chips.length).toBe(1);
        expect(received[0]).toEqual({ which: 'doc', name: 'omt-probe.txt', type: 'text/plain', size: 6 });

        const pngB64 = Buffer.from([0x89, 0x50, 0x4e, 0x47]).toString('base64');
        const resImg = await dispatch('upload_file', {
            filename: 'shot.png',
            mime_type: 'image/png',
            data_b64: pngB64,
        });
        expect(resImg.ok).toBe(true);
        expect(resImg.matched_accept).toBe('image/*,video/*');
        expect(received[1]).toEqual({ which: 'media', name: 'shot.png', type: 'image/png', size: 4 });
    });

    it('C (Osan tools): wires page_session_control(set_mode), page_upload_file, and page_downloads for exported csv/md/code files', async () => {
        const AppClass = fragmentClass(
            readSource('js/utils.js'),
            readSource('js/page_sessions.js'),
            readSource('js/agent_panel.js'),
        );
        const invokeCalls = [];
        const app = new AppClass();
        app.t = (k) => k;
        app._pageSessionsSupported = () => true;
        app._isAgentOnlyWindow = () => false;
        app._pageNativeOpen = new Set(['page_dl_1']);
        app._pageSessionsById = new Map([['page_dl_1', {
            id: 'page_dl_1', name: 'Gemini', url: 'https://gemini.google.com/app', preset: 'gemini',
            yolo: false, rules: {}, background: false, downloads_count: 0,
        }]]);
        app._pageInvoke = vi.fn(async (cmd, args) => {
            invokeCalls.push({ cmd, args });
            if (cmd === 'page_session_action' && args.action === 'set_mode') {
                return { ok: true, mode: args.payload.mode, changed: true, verified: true, after_pressed: true };
            }
            if (cmd === 'page_session_upload_file') {
                return { ok: true, uploaded: true, files_assigned: 1, chip_detected: true, filename: 'report.csv' };
            }
            if (cmd === 'page_session_downloads') {
                return [
                    { id: 'dl_1', filename: 'metrics.csv', size_bytes: 24, success: true },
                    { id: 'dl_2', filename: 'summary.md', size_bytes: 32, success: true },
                    { id: 'dl_3', filename: 'script.py', size_bytes: 19, success: true },
                ];
            }
            if (cmd === 'page_session_read_download') {
                return { ok: true, download: { id: args.downloadId, filename: 'metrics.csv' }, mime_type: 'text/csv', encoding: 'utf8', content: 'col1,col2\n1,2\n' };
            }
            return { ok: true };
        });

        window.__omtInvoke = vi.fn(async () => ({}));
        window.__omtAgentWorkspace = {
            listGrants: vi.fn(async () => [{ root_id: 'ws1', path: '/tmp/ws', mode: 'read_write' }]),
            resolveWorkspace: vi.fn(async () => ({ root_id: 'ws1', path: '/tmp/ws', mode: 'read_write' })),
        };

        const state = { createdSessions: new Map(), plan: [], scope: { mode: 'scoped', deviceIds: [], sessionIds: ['page_dl_1'] } };
        const reg = toolsMod.createBuiltinTools({ app, state });
        const ctx = { scope: state.scope };

        // set_mode tool call
        const modeRes = await reg.execute('page_session_control', {
            session_id: 'page_dl_1', action: 'set_mode', mode: 'task',
        }, ctx);
        expect(modeRes.ok).toBe(true);
        expect(modeRes.result.mode).toBe('task');

        // page_upload_file from granted local directory
        const upRes = await reg.execute('page_upload_file', {
            session_id: 'page_dl_1', path: 'report.csv',
        }, ctx);
        expect(upRes.ok).toBe(true);
        expect(upRes.result.chip_detected).toBe(true);
        expect(invokeCalls.find((c) => c.cmd === 'page_session_upload_file').args).toMatchObject({
            pageId: 'page_dl_1', rootId: 'ws1', relPath: 'report.csv',
        });

        // page_downloads list + read exported csv
        const dlList = await reg.execute('page_downloads', { session_id: 'page_dl_1' }, ctx);
        expect(dlList.ok).toBe(true);
        expect(dlList.result.downloads.map((d) => d.filename)).toEqual(['metrics.csv', 'summary.md', 'script.py']);
        const dlRead = await reg.execute('page_downloads', { session_id: 'page_dl_1', download_id: 'dl_1' }, ctx);
        expect(dlRead.ok).toBe(true);
        expect(dlRead.result.mime_type).toBe('text/csv');
        expect(dlRead.result.content).toContain('col1,col2');

        delete window.__omtInvoke;
        delete window.__omtAgentWorkspace;
    });

    it('emits report(turn_done) with outcome:success and last_reply on real DOM idle -> thinking -> idle transition', async () => {
        const env = createBridgeEnv({ url: 'https://gemini.google.com/app/83fad6c96bb14d5d' });
        const { doc, reports } = env;
        try {
            if (doc.readyState === 'loading') {
                await new Promise((r) => doc.addEventListener('DOMContentLoaded', r, { once: true }));
            }
            mockRect(doc.body, { width: 1280, height: 800 });

            // 1) Enter thinking: Stop response button becomes visible
            const stopBtn = doc.createElement('button');
            stopBtn.setAttribute('aria-label', 'Stop response');
            mockRect(stopBtn, { x: 100, y: 700, width: 40, height: 40 });
            doc.body.appendChild(stopBtn);

            // Wait for MutationObserver debounce (250ms) so tickObserver observes `thinking`
            await new Promise((r) => setTimeout(r, 380));
            expect(reports.some((r) => r.kind === 'state' && r.payload?.state === 'thinking')).toBe(true);

            // 2) Finish turn: assistant reply renders and Stop button disappears
            const reply = doc.createElement('model-response');
            reply.textContent = '1+1 等于 2。';
            mockRect(reply, { x: 40, y: 120, width: 600, height: 40 });
            doc.body.appendChild(reply);
            stopBtn.remove();

            await new Promise((r) => setTimeout(r, 380));
            const turnDone = reports.find((r) => r.kind === 'turn_done');
            expect(turnDone).toBeTruthy();
            expect(turnDone.payload.state).toBe('idle');
            expect(turnDone.payload.outcome).toBe('success');
            expect(turnDone.payload.last_reply).toContain('1+1 等于 2');
        } finally {
            env.cleanup();
        }
    });

    it('fast-turn send_prompt syncs lastState=thinking immediately and emits turn_done even when reply completes in <300ms', async () => {
        const env = createBridgeEnv({ url: 'https://gemini.google.com/app/fast-turn' });
        const { doc, reports, dispatch } = env;
        try {
            mockRect(doc.body, { width: 1280, height: 800 });

            const rich = doc.createElement('rich-textarea');
            const editor = doc.createElement('div');
            editor.className = 'ql-editor';
            editor.setAttribute('contenteditable', 'true');
            mockRect(editor, { x: 40, y: 680, width: 600, height: 40 });
            rich.appendChild(editor);
            doc.body.appendChild(rich);

            const sendBtn = doc.createElement('button');
            sendBtn.setAttribute('aria-label', 'Send message');
            mockRect(sendBtn, { x: 660, y: 680, width: 40, height: 40 });
            doc.body.appendChild(sendBtn);

            // Clicking Send immediately enters thinking (Stop button appears), then
            // finishes 60ms later (well inside send_prompt's 200ms settle window!).
            sendBtn.addEventListener('click', () => {
                const stopBtn = doc.createElement('button');
                stopBtn.setAttribute('aria-label', 'Stop response');
                mockRect(stopBtn, { x: 660, y: 680, width: 40, height: 40 });
                doc.body.appendChild(stopBtn);
                setTimeout(() => {
                    const reply = doc.createElement('model-response');
                    reply.textContent = 'Fast answer: 2';
                    mockRect(reply, { x: 40, y: 120, width: 500, height: 32 });
                    doc.body.appendChild(reply);
                    stopBtn.remove();
                }, 60);
            });

            const res = await dispatch('send_prompt', { text: '1+1 等于几' });
            expect(res.ok).toBe(true);
            expect(res.sent).toBe(true);

            const turnDone = reports.find((r) => r.kind === 'turn_done');
            expect(turnDone).toBeTruthy();
            expect(turnDone.payload.outcome).toBe('success');
            expect(turnDone.payload.last_reply).toContain('Fast answer: 2');
        } finally {
            env.cleanup();
        }
    });

    it('relays page_turn_done across windows via BroadcastChannel to wake watch_subscribe without re-broadcast or duplicate fire', () => {
        const PageMixin = fragmentClass(readSource('js/page_sessions.js'));
        const AgentMixin = fragmentClass(readSource('js/agent_panel.js'));

        // Mock BroadcastChannel bus connecting Window A (owning Page Session) and Window B (standalone Osan with watcher)
        const channelsByName = new Map();
        class MockBroadcastChannel {
            constructor(name) {
                this.name = name;
                this._listeners = [];
                this.posted = [];
                if (!channelsByName.has(name)) channelsByName.set(name, new Set());
                channelsByName.get(name).add(this);
            }
            addEventListener(type, fn) {
                if (type === 'message') this._listeners.push(fn);
            }
            postMessage(data) {
                this.posted.push(data);
                for (const peer of channelsByName.get(this.name) || []) {
                    if (peer === this) continue;
                    for (const fn of peer._listeners) fn({ data });
                }
            }
            close() {
                channelsByName.get(this.name)?.delete(this);
            }
        }

        const prevBC = globalThis.BroadcastChannel;
        globalThis.BroadcastChannel = MockBroadcastChannel;
        try {
            localStorage.removeItem('omt_page_sessions_v1');

            const mainWin = new PageMixin();
            mainWin._shellInfo = { desktop_shell: true, page_sessions: true };
            mainWin._isAgentOnlyWindow = () => false;
            mainWin._pageT = (k) => k;
            mainWin.terminals = {};
            mainWin.sessions = [];
            mainWin.renderSessionList = vi.fn();
            mainWin.renderPageList = vi.fn();
            mainWin._renderSplitChrome = vi.fn();
            mainWin._agentNotifyPageEvent = vi.fn();
            mainWin._initPageSessions();

            const pageRec = {
                id: 'page_cross_win_1',
                name: 'Gemini Task',
                url: 'https://gemini.google.com/app/83fad6c96bb14d5d',
                preset: 'gemini',
                yolo: false,
                rules: {},
                background: false,
                page_state: 'thinking',
            };
            mainWin._upsertLocalPageSession(pageRec);

            // Sibling standalone Osan window registers a real watch_subscribe watcher
            const osanWin = new PageMixin();
            osanWin._shellInfo = { desktop_shell: true, page_sessions: true };
            osanWin._isAgentOnlyWindow = () => true;
            osanWin._pageT = (k) => k;
            osanWin.terminals = {};
            osanWin.sessions = [];
            osanWin._agentWatcherMap = AgentMixin.prototype._agentWatcherMap;
            osanWin._agentNotifyPageEvent = AgentMixin.prototype._agentNotifyPageEvent;
            osanWin._agentTriggerWatcher = vi.fn();
            osanWin._initPageSessions();

            const watcher = {
                id: 'watch-cross-1',
                chatId: 'chat-osan-1',
                sessionId: 'page_cross_win_1',
                events: new Set(['page_turn_done', 'page_intervention', 'page_download']),
            };
            osanWin._agentWatcherMap().set(watcher.id, watcher);

            // Native event arrives ONLY in mainWin (owning the WebView)
            mainWin._handleNativePageEvent({
                event_id: 'pe_dedupe_001',
                page_id: 'page_cross_win_1',
                kind: 'turn_done',
                payload: { state: 'idle', outcome: 'success', last_reply: '1+1 等于 2。' },
            });

            // 1) Sibling Osan window's watcher wakes up with page_turn_done
            expect(osanWin._agentTriggerWatcher).toHaveBeenCalledTimes(1);
            expect(osanWin._agentTriggerWatcher).toHaveBeenCalledWith(
                watcher,
                'page_turn_done',
                expect.objectContaining({ outcome: 'success', last_reply: '1+1 等于 2。' }),
            );
            // 2) Receiving window NEVER re-broadcasts
            expect(osanWin._pageHandoffChannel.posted.length).toBe(0);
            expect(mainWin._pageHandoffChannel.posted.length).toBe(1);

            // 3) Duplicate delivery with same event_id is ignored (no double trigger)
            osanWin._handleRelayedPageEvent(mainWin._pageHandoffChannel.posted[0]);
            expect(osanWin._agentTriggerWatcher).toHaveBeenCalledTimes(1);

            clearInterval(mainWin._pageHeartbeatInterval);
            clearInterval(mainWin._pageReconcileInterval);
            clearInterval(osanWin._pageReconcileInterval);
        } finally {
            globalThis.BroadcastChannel = prevBC;
        }
    });

    it('stop auto-confirms Gemini Task cancel dialog, cleans extra dialogs, reports outcome:cancelled, and fixes model_label/quiet_ms/active_dialogs', async () => {
        const env = createBridgeEnv({ url: 'https://gemini.google.com/app/83fad6c96bb14d5d' });
        const { doc, dispatch } = env;
        try {
            mockRect(doc.body, { width: 1280, height: 800 });

            // Body contains transcript text "Gemini\nYou said" which previously fooled model_label fallback.
            const picker = doc.createElement('button');
            picker.setAttribute('aria-label', 'Open mode picker, currently Gemini Carbon');
            mockRect(picker, { x: 20, y: 12, width: 160, height: 32 });
            doc.body.appendChild(picker);

            const fakeBodyReply = doc.createElement('model-response');
            fakeBodyReply.textContent = 'Gemini\nYou said\nWorking on step 1\nWorking on step 2';
            mockRect(fakeBodyReply, { x: 40, y: 100, width: 600, height: 60 });
            doc.body.appendChild(fakeBodyReply);

            const stopBtn = doc.createElement('button');
            stopBtn.setAttribute('aria-label', 'Stop response');
            mockRect(stopBtn, { x: 660, y: 680, width: 40, height: 40 });
            doc.body.appendChild(stopBtn);

            // Clicking Stop opens TWO stacked Gemini Task "Cancel response generation?" dialogs.
            stopBtn.addEventListener('click', () => {
                const mkDlg = (isPrimary) => {
                    const dlg = doc.createElement('div');
                    dlg.setAttribute('role', 'dialog');
                    mockRect(dlg, { x: 300, y: 240, width: 420, height: 180 });
                    const p = doc.createElement('p');
                    p.textContent = 'Cancel response generation? To ask a new question, wait or cancel.';
                    const noBtn = doc.createElement('button');
                    noBtn.textContent = 'No';
                    mockRect(noBtn, { x: 480, y: 360, width: 60, height: 32 });
                    noBtn.addEventListener('click', () => dlg.remove());
                    const yesBtn = doc.createElement('button');
                    yesBtn.textContent = 'Yes, cancel';
                    mockRect(yesBtn, { x: 560, y: 360, width: 100, height: 32 });
                    yesBtn.addEventListener('click', () => {
                        dlg.remove();
                        if (isPrimary) {
                            stopBtn.remove();
                            fakeBodyReply.textContent = 'Stopped\nGemini said\nYou stopped this task';
                        }
                    });
                    dlg.append(p, noBtn, yesBtn);
                    doc.body.appendChild(dlg);
                };
                mkDlg(true);
                mkDlg(false);
            });

            const before = await dispatch('read_state', { limit: 5 });
            expect(before.model_label).toBe('Gemini Carbon');
            expect(before.state).toBe('thinking');
            expect(typeof before.quiet_ms).toBe('number');
            expect(before.last_reply_chars).toBeGreaterThan(20);
            expect(before.last_reply_lines).toBeGreaterThanOrEqual(3);

            // Stop auto-confirms "Yes, cancel" AND dismisses the leftover stacked dialog.
            const stopRes = await dispatch('stop', {});
            expect(stopRes.ok).toBe(true);
            expect(stopRes.stopped).toBe(true);
            expect(stopRes.confirmed_dialog).toBe(true);
            expect(stopRes.dismissed_extra_dialogs).toBe(1);
            expect(stopRes.state_after).toBe('idle');

            // After cancellation, outcome MUST be `cancelled` (not `success`) and dialogs empty.
            const after = await dispatch('read_state', { limit: 5 });
            expect(after.state).toBe('idle');
            expect(after.outcome).toBe('cancelled');
            expect(after.failure_code).toBe('stopped_by_user');
            expect(after.active_dialogs).toEqual([]);
        } finally {
            env.cleanup();
        }
    });
});

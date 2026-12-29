// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const JS_DIR = join(__dirname, '..', '..');

function loadPageMixin() {
    const src = readFileSync(join(JS_DIR, 'page_sessions.js'), 'utf-8');
    return new Function(`return class PageMixin {\n${src}\n};`)();
}

function createHarness(sid = 'page_rebuild_1', invokeHandler = async () => ({ ok: true })) {
    const PageMixin = loadPageMixin();
    const invoke = vi.fn(invokeHandler);
    window.__omtShellBridge = { invokeCommand: () => invoke };
    const app = new PageMixin();
    app._shellInfo = { desktop_shell: true, mobile_shell: false, page_sessions: true };
    app._schedulePageBoundsSync = vi.fn();
    app._pageT = (k) => k;
    app.terminals = {};
    app.sessions = [];
    app._pageNativeOpen = new Set([sid]);
    app._pageStandaloneOpen = new Set();
    app._pageLastBounds = new Map([[sid, {
        x: 20, y: 80, width: 640, height: 500, visible: true, standalone: false, focus: false,
    }]]);
    const rec = {
        id: sid,
        name: 'Gemini',
        url: 'https://gemini.google.com/app/conv-1',
        preset: 'gemini',
        yolo: true,
        rules: {},
        partition: 'default',
        page_state: 'idle',
        background: false,
    };
    app._pageSessionsById = new Map([[sid, rec]]);

    const root = document.createElement('div');
    root.id = 'terminal';
    document.body.appendChild(root);

    const entry = app._createPageTerminalEntry(sid);
    const vp = entry.pageView.viewport;
    vp.getBoundingClientRect = () => ({
        left: 20, top: 80, width: 640, height: 500, right: 660, bottom: 580,
    });
    document.elementFromPoint = () => vp;
    return { app, entry, rec, sid, invoke };
}

describe('Page Session in-place rebuild and timeout auto-recovery', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        globalThis.__omtTrustedHtml = (v) => v;
    });

    it('captures backdrop before rebuilding in place, waits for bridge readiness, hides backdrop, and preserves container', async () => {
        const { app, entry, rec, sid } = createHarness('page_rb_1');
        const originalEl = entry.el;
        const originalVp = entry.pageView.viewport;
        const events = [];

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_capture_backdrop') {
                events.push('capture_backdrop');
                return 'data:image/jpeg;base64,SNAP';
            }
            if (cmd === 'page_session_rebuild') {
                events.push(`rebuild:${entry.pageView.backdropImg.hidden}`);
                // Mid-rebuild bounds sync must NOT prematurely hide backdrop or set_bounds.
                await app._syncPageSessionsBounds();
                return { page_id: sid, url: rec.url, visible: true };
            }
            if (cmd === 'page_session_action' && args.action === 'eval') {
                events.push(`probe:${entry.pageView.backdropImg.hidden}`);
                return { ok: true, result: { alive: true } };
            }
            events.push(cmd);
            return { ok: true };
        });

        const res = await app._pageRebuild(sid, { reason: 'test' });
        expect(res.ok).toBe(true);
        expect(res.rebuilt).toBe(true);
        expect(events).toEqual([
            'capture_backdrop',
            'rebuild:false',
            'probe:false',
        ]);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
        expect(entry.pageView.backdropImg.src).toContain('data:image/jpeg;base64,SNAP');
        // Container, native-open set, viewport DOM, and rec stay untouched.
        expect(app._pageNativeOpen.has(sid)).toBe(true);
        expect(app.terminals[sid]).toBe(entry);
        expect(app.terminals[sid].el).toBe(originalEl);
        expect(app.terminals[sid].pageView.viewport).toBe(originalVp);
        expect(app._pageSessionsById.get(sid)).toBe(rec);
    });

    it('holds backdrop across _pageReload and supports forceRebuild', async () => {
        const { app, entry, sid } = createHarness('page_rb_reload');
        const events = [];

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_capture_backdrop') {
                events.push('capture_backdrop');
                return 'data:image/jpeg;base64,RELOAD';
            }
            if (cmd === 'page_session_reload') {
                events.push(`reload:${entry.pageView.backdropImg.hidden}`);
                return { ok: true, rebuilt: true };
            }
            if (cmd === 'page_session_rebuild') {
                events.push(`rebuild:${entry.pageView.backdropImg.hidden}`);
                return { page_id: sid, url: 'https://gemini.google.com/app/conv-1', visible: true };
            }
            if (cmd === 'page_session_action' && args.action === 'eval') {
                events.push('probe');
                return { ok: true, result: { alive: true } };
            }
            return { ok: true };
        });

        const res1 = await app._pageReload(sid);
        expect(res1.rebuilt).toBe(true);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
        expect(events).toEqual(['capture_backdrop', 'reload:false']);

        events.length = 0;
        const res2 = await app._pageReload(sid, { forceRebuild: true });
        expect(res2.rebuilt).toBe(true);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
        expect(events).toEqual(['capture_backdrop', 'rebuild:false', 'probe']);
    });

    it('auto-retries a timed-out action once via in-place rebuild when bridge probe fails', async () => {
        const { app, entry, sid } = createHarness('page_rb_retry');
        let readAttempts = 0;
        let rebuilt = false;
        const order = [];

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_capture_backdrop') {
                order.push('capture_backdrop');
                return 'data:image/jpeg;base64,DEAD';
            }
            if (cmd === 'page_session_rebuild') {
                order.push(`rebuild:${entry.pageView.backdropImg.hidden}`);
                rebuilt = true;
                return { page_id: sid, url: 'https://gemini.google.com/app/conv-1', visible: true };
            }
            if (cmd === 'page_session_action') {
                if (args.action === 'eval') {
                    order.push(rebuilt ? 'probe:post_rebuild' : 'probe:pre_rebuild');
                    if (!rebuilt) {
                        throw new Error('page session action `eval` timed out after 2000ms');
                    }
                    return { ok: true, result: { alive: true } };
                }
                if (args.action === 'read_state') {
                    readAttempts += 1;
                    order.push(`read_state:${readAttempts}`);
                    if (readAttempts === 1) {
                        throw new Error('page session action `read_state` timed out after 15000ms');
                    }
                    return { ok: true, state: 'idle', title: 'Gemini' };
                }
            }
            return { ok: true };
        });

        const res = await app._pageRunAction(sid, 'read_state', {}, 15000);
        expect(res).toEqual({ ok: true, state: 'idle', title: 'Gemini' });
        expect(readAttempts).toBe(2);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
        expect(order).toEqual([
            'read_state:1',
            'probe:pre_rebuild',
            'capture_backdrop',
            'rebuild:false',
            'probe:post_rebuild',
            'read_state:2',
        ]);
    });

    it('does NOT rebuild when action times out but bridge probe succeeds (slow action on healthy bridge)', async () => {
        const { app, sid } = createHarness('page_rb_healthy');
        let rebuildCalls = 0;

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_rebuild') {
                rebuildCalls += 1;
                return { page_id: sid };
            }
            if (cmd === 'page_session_action' && args.action === 'wait_for') {
                throw new Error('page session action `wait_for` timed out after 15000ms');
            }
            if (cmd === 'page_session_action' && args.action === 'eval') {
                return { ok: true, result: { alive: true } };
            }
            return { ok: true };
        });

        await expect(app._pageRunAction(sid, 'wait_for', { selector: '#done' }, 15000))
            .rejects.toThrow(/timed out/i);
        expect(rebuildCalls).toBe(0);
    });

    it('retries at most once if the rebuilt bridge still times out', async () => {
        const { app, entry, sid } = createHarness('page_rb_once');
        let actionCalls = 0;
        let rebuildCalls = 0;

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_capture_backdrop') return 'data:image/jpeg;base64,ONCE';
            if (cmd === 'page_session_rebuild') {
                rebuildCalls += 1;
                return { page_id: sid };
            }
            if (cmd === 'page_session_action' && args.action === 'eval') {
                if (rebuildCalls === 0) throw new Error('timed out');
                return { ok: true, result: { alive: true } };
            }
            if (cmd === 'page_session_action' && args.action === 'click') {
                actionCalls += 1;
                throw new Error('page session action `click` timed out after 15000ms');
            }
            return { ok: true };
        });

        await expect(app._pageRunAction(sid, 'click', { text: 'Download' }, 15000))
            .rejects.toThrow(/timed out/i);
        expect(rebuildCalls).toBe(1);
        expect(actionCalls).toBe(2);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
    });

    it('deduplicates concurrent _pageRebuild calls for the same session', async () => {
        const { app, sid } = createHarness('page_rb_dedup');
        let rebuildCalls = 0;
        let releaseRebuild;
        const rebuildGate = new Promise((resolve) => { releaseRebuild = resolve; });

        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_capture_backdrop') return 'data:image/jpeg;base64,DEDUP';
            if (cmd === 'page_session_rebuild') {
                rebuildCalls += 1;
                await rebuildGate;
                return { page_id: sid };
            }
            if (cmd === 'page_session_action' && args.action === 'eval') {
                return { ok: true, result: { alive: true } };
            }
            return { ok: true };
        });

        const p1 = app._pageRebuild(sid, { reason: 'caller1' });
        const p2 = app._pageRebuild(sid, { reason: 'caller2' });
        releaseRebuild();
        const [r1, r2] = await Promise.all([p1, p2]);
        expect(rebuildCalls).toBe(1);
        expect(r1.rebuilt).toBe(true);
        expect(r2.rebuilt).toBe(true);
    });
});

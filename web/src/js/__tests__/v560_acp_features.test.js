// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { AcpSessionView } from '../acp_view.js';

function createMemoryCache(initial = {}) {
    const map = new Map(Object.entries(initial));
    return {
        map,
        load: vi.fn(async (sid) => map.get(sid) || null),
        save: vi.fn(async (sid, rec) => {
            map.set(sid, { sessionId: sid, ...rec });
            return true;
        }),
        remove: vi.fn(async (sid) => {
            map.delete(sid);
            return true;
        }),
    };
}

describe('v5.6.0 ACP Delta Cache, Model/Provider Switcher, Context Breakdown & Startup Progress', () => {
    let host;
    let sent;

    beforeEach(() => {
        host = document.createElement('div');
        document.body.appendChild(host);
        sent = [];
    });

    afterEach(() => {
        host.remove();
    });

    it('hydrates from local cache, exposes delta cursor, appends delta events, and resets on epoch mismatch', async () => {
        const cache = createMemoryCache({
            'acp-1': {
                sessionId: 'acp-1',
                historyEpoch: 'ep-100',
                lastSeq: 2,
                events: [
                    { v: 1, seq: 1, ts: 1000, event: { type: 'user_message', turn_id: 't-1', text: 'cached hi' } },
                    { v: 1, seq: 2, ts: 1001, event: { type: 'agent_message_chunk', turn_id: 't-1', text: 'cached reply' } },
                ],
            },
        });
        const view = new AcpSessionView(host, {
            sessionId: 'acp-1',
            session: { agent_id: 'claude', agent_name: 'Claude Code', agent_state: 'idle' },
            historyCache: cache,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const hydrated = await view.ensureCacheHydrated();
        expect(hydrated).toBe(true);
        expect(view.getDeltaSyncCursor()).toEqual({ afterSeq: 2, historyEpoch: 'ep-100' });
        expect(view.items.length).toBe(2);

        // Delta snapshot_begin (after_seq: 2) keeps cached items and appends seq 3 only
        view.handleWireEvent({
            v: 1, seq: 0, ts: 2000,
            event: { type: 'snapshot_begin', after_seq: 2, latest_seq: 3, history_epoch: 'ep-100', state: 'idle' },
        });
        view.handleWireEvent({
            v: 1, seq: 3, ts: 2001,
            event: { type: 'turn_done', turn_id: 't-1', stop_reason: 'end_turn', completed_at_ms: 2001 },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 2002,
            event: { type: 'snapshot_end', latest_seq: 3, history_epoch: 'ep-100', state: 'idle' },
        });
        expect(view.items.length).toBe(2);
        expect(view.lastSeq).toBe(3);

        // Epoch mismatch triggers full reset (after_seq: 0)
        view.handleWireEvent({
            v: 1, seq: 0, ts: 3000,
            event: { type: 'snapshot_begin', after_seq: 0, latest_seq: 1, history_epoch: 'ep-200', state: 'idle' },
        });
        view.handleWireEvent({
            v: 1, seq: 1, ts: 3001,
            event: { type: 'user_message', turn_id: 't-1', text: 'fresh hi' },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 3002,
            event: { type: 'snapshot_end', latest_seq: 1, history_epoch: 'ep-200', state: 'idle' },
        });
        expect(view.historyEpoch).toBe('ep-200');
        expect(view.items.length).toBe(1);
        expect(view.items[0].text).toBe('fresh hi');
        view.destroy();
    });

    it.each(['antigravity', 'claude', 'codex', 'pi', 'opencode', 'qoder'])(
        '%s keeps the confirmed selection on rollback and commits provider and model together', agent => {
            const onAgentSelectionChange = vi.fn();
            const view = new AcpSessionView(host, {
                sessionId: 'switch', session: { agent_id: agent, agent_state: 'idle' },
                onAgentSelectionChange, historyCache: null, sendCommand: () => true,
                availableProviders: [{ id: 'custom', default_model: 'target', max_context_window: 64000 }],
            });
            let seq = 0;
            const emit = event => view.handleWireEvent({ v: 1, seq: ++seq, ts: 1000 + seq, event });
            emit({ type: 'model_update', model_id: 'native' });
            onAgentSelectionChange.mockClear();
            const append = vi.spyOn(view.transcript, 'append');
            emit({ type: 'provider_update', provider_id: null });
            emit({ type: 'turn_error', message: 'Unknown model ID: target' });
            view.render();
            expect(view.modelNameEl.textContent).toBe('native');
            expect(view.providerId).toBe('');
            expect(onAgentSelectionChange).not.toHaveBeenCalled();
            expect(append.mock.calls.some(([item]) => item.event.type === 'system_banner')).toBe(false);
            emit({ type: 'provider_update', provider_id: 'custom', model_id: 'target' });
            emit({ type: 'model_update', model_id: 'target' });
            view.render();
            expect(view.modelNameEl.textContent).toBe('target');
            expect(view.providerId).toBe('custom');
            if (agent === 'antigravity') {
                emit({ type: 'usage_update', used: 244, size: 1048576, input_tokens: 0, output_tokens: 2651 });
                view.render();
                expect(view.modelUsageEl.textContent).toBe('');

                expect(view._resolveContextWindow('target').size).toBe(64000);
                view.providerBadge.click();
                expect(view.customModelInput.form.hidden).toBe(true);
                expect(view.contextMeter.textContent).not.toContain('244');
                expect(view.contextMeter.querySelector('.acp-ctx-track')).toBeNull();
                emit({ type: 'usage_update', usage_source: 'provider', used: 32000, input_tokens: 30000, output_tokens: 2000 });
                view.render();
                expect(view.contextMeter.textContent).toContain('50%');
                expect(view.modelUsageEl.textContent).toContain('50%');
            }
            expect(onAgentSelectionChange).toHaveBeenCalledTimes(1);
            expect(onAgentSelectionChange).toHaveBeenCalledWith({ provider_id: 'custom', model_id: 'target' });
            view.configOptions = [{ id: 'model', current_value: 'target', options: [] }];
            emit({ type: 'provider_update', provider_id: null, model_id: null });
            expect(view._getModelSummary().id).toBe('');
            view.destroy();
        },
    );

    it('renders full token breakdown (total/input/cache/output/cost), custom model form, and claude-env provider switcher', () => {
        const view = new AcpSessionView(host, {
            sessionId: 'acp-2',
            session: { agent_id: 'claude', agent_name: 'Claude Code', agent_state: 'idle' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1000,
            event: {
                type: 'snapshot_begin',
                after_seq: 0,
                latest_seq: 0,
                history_epoch: 'ep-1',
                agent_id: 'claude',
                agent_name: 'Claude Code',
                provider_id: 'opencode',
                selected_model_id: 'deepseek-v4.1-flash',
                available_providers: [
                    { id: 'opencode', name: 'opencode', protocol: 'anthropic', default_model: 'deepseek-v4.1-flash', source: 'claude-env' },
                    { id: 'glm', name: 'glm', protocol: 'anthropic', default_model: 'glm-5-turbo', source: 'claude-env' },
                ],
                state: 'idle',
            },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1001,
            event: {
                type: 'usage_update',
                used: 32000,
                size: 200000,
                total_tokens: 32000,
                input_tokens: 10000,
                cached_read_tokens: 18000,
                cached_write_tokens: 1500,
                output_tokens: 2500,
                thought_tokens: 500,
                cost: { amount: 0.0425, currency: 'USD' },
            },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1002,
            event: { type: 'snapshot_end', latest_seq: 0, history_epoch: 'ep-1', state: 'idle' },
        });
        view.render();

        // Click top-left agent logo button -> opens info popover card (mobile & desktop)
        view.agentLogoBtn.click();
        expect(view.agentInfoCard.hidden).toBe(false);
        expect(view.agentInfoCard.textContent).toContain('Claude Code');
        expect(view.agentInfoCard.textContent).toContain('opencode');

        // Click provider badge -> opens model & context popover directly
        view.providerBadge.click();
        expect(view.modelPopover.hidden).toBe(false);
        const popText = view.modelPopover.textContent;
        expect(popText).toContain('32k');
        expect(popText).toContain('10k');
        expect(popText).toContain('18k');
        expect(popText).toContain('64%');
        expect(popText).toContain('2.5k');
        expect(popText).toContain('$0.0425');
        expect(popText).toContain('claude-env');

        // Switch provider to glm
        const glmBtn = view.modelPopover.querySelector('[data-provider-id="glm"]');
        expect(glmBtn).toBeTruthy();
        glmBtn.click();
        expect(sent).toContainEqual({ op: 'set_provider', provider_id: 'glm' });

        // Open popover again and apply custom model ID
        view.modelCtxBtn.click();
        const input = view.modelPopover.querySelector('.acp-custom-model-input');
        expect(input).toBeTruthy();
        input.value = 'claude-opus-4-6';
        view.modelPopover.querySelector('.acp-custom-model-row').dispatchEvent(new Event('submit', { cancelable: true }));
        expect(sent).toContainEqual({ op: 'set_model', model_id: 'claude-opus-4-6' });
        view.destroy();
    });

    it('renders animated startup card with progressive steps while starting', () => {
        const view = new AcpSessionView(host, {
            sessionId: 'acp-boot',
            session: { agent_id: 'codex', agent_name: 'Codex', cwd: '/home/u/my-project', agent_state: 'starting' },
            historyCache: null,
            sendCommand: () => true,
        });
        view.render();
        expect(host.querySelector('.acp-startup-spinner')).toBeTruthy();
        expect(host.querySelectorAll('.acp-startup-step').length).toBe(5);
        expect(host.querySelector('.acp-startup-step.is-active').dataset.phase).toBe('connect');

        view.handleWireEvent({
            v: 1, seq: 0, ts: 1000,
            event: { type: 'startup_step', phase: 'initializing', detail: 'Waiting for ACP initialize handshake…' },
        });
        view.render();
        expect(host.querySelector('.acp-startup-step.is-active').dataset.phase).toBe('initializing');
        expect(host.querySelector('.acp-startup-detail').textContent).toContain('initialize');

        view.handleWireEvent({
            v: 1, seq: 0, ts: 1005,
            event: { type: 'session_ready', agent_id: 'codex', agent_name: 'Codex', agent_version: '2.14.0', acp_session_id: 's-1', cwd: '/home/u/my-project' },
        });
        view.handleWireEvent({
            v: 1, seq: 1, ts: 1006,
            event: { type: 'agent_status', state: 'idle' },
        });
        view.render();
        expect(host.querySelector('.acp-startup-card')).toBeNull();
        view.destroy();
    });

    it('rejects delta snapshot gaps without advancing cursor, resets full state, routes model clicks via set_model, and prevents write-after-delete', async () => {
        const sent = [];
        const saved = new Map();
        const cache = {
            load: vi.fn(async (sid) => saved.get(sid) || null),
            save: vi.fn(async (sid, rec) => { saved.set(sid, rec); return true; }),
            remove: vi.fn(async (sid) => { saved.delete(sid); return true; }),
        };
        const view = new AcpSessionView(host, {
            sessionId: 'acp-r1-guard',
            session: { agent_id: 'claude', agent_name: 'Claude Code', cwd: '/repo', agent_state: 'idle' },
            historyCache: cache,
            sendCommand: (c) => { sent.push(c); return true; },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1000,
            event: { type: 'snapshot_begin', after_seq: 0, history_epoch: 'ep-1', selected_model_id: 'model-a', state: 'idle' },
        });
        view.handleWireEvent({
            v: 1, seq: 1, ts: 1001,
            event: {
                type: 'config_update',
                config_options: [{ id: 'model', category: 'model', currentValue: 'model-a', options: [{ value: 'model-a', name: 'Model A' }, { value: 'model-b', name: 'Model B' }] }],
            },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1002,
            event: { type: 'snapshot_end', latest_seq: 1, history_epoch: 'ep-1', state: 'idle' },
        });
        expect(view.lastSeq).toBe(1);

        // M3: Clicking Model B from configOptions must send unified set_model
        view.modelCtxBtn.click();
        const opts = Array.from(view.modelPopover.querySelectorAll('.acp-mode-option'));
        const optB = opts.find((b) => b.textContent.includes('Model B'));
        expect(optB).toBeTruthy();
        optB.click();
        expect(sent).toContainEqual({ op: 'set_model', model_id: 'model-b' });

        // M2: Delta snapshot missing seq 2 (jumping straight to seq 3) MUST NOT advance lastSeq
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1010,
            event: { type: 'snapshot_begin', after_seq: 1, history_epoch: 'ep-1', state: 'idle' },
        });
        view.handleWireEvent({
            v: 1, seq: 3, ts: 1011,
            event: { type: 'agent_message_chunk', turn_id: 't-2', text: 'gapped' },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1012,
            event: { type: 'snapshot_end', latest_seq: 3, history_epoch: 'ep-1', state: 'idle' },
        });
        expect(view.lastSeq).toBe(1);

        // M2: Full snapshot reset with selected_model_id: null clears derived state
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1020,
            event: { type: 'snapshot_begin', after_seq: 0, history_epoch: 'ep-2', selected_model_id: null, state: 'idle' },
        });
        view.handleWireEvent({
            v: 1, seq: 0, ts: 1021,
            event: { type: 'snapshot_end', latest_seq: 0, history_epoch: 'ep-2', state: 'idle' },
        });
        expect(view.selectedModelId).toBe('');
        expect(view.configOptions).toEqual([]);
        expect(view.usage).toBeNull();

        // H12: disableCacheWrites() prevents destroy() from resurrecting deleted history
        const saveCallsBefore = cache.save.mock.calls.length;
        await view.disableCacheWrites();
        view.destroy();
        expect(cache.save.mock.calls.length).toBe(saveCallsBefore);

        // M2 (R2): Full snapshot missing seq 2 (1 -> 3) must NOT commit cursor 3
        const view2 = new AcpSessionView(host, {
            sessionId: 'acp-r2-fullgap',
            session: { agent_id: 'claude', agent_name: 'Claude Code', cwd: '/repo', agent_state: 'idle' },
            historyCache: cache,
            sendCommand: () => true,
        });
        view2.handleWireEvent({
            v: 1, seq: 0, ts: 2000,
            event: { type: 'snapshot_begin', after_seq: 0, history_epoch: 'ep-g', state: 'idle' },
        });
        view2.handleWireEvent({
            v: 1, seq: 1, ts: 2001,
            event: { type: 'user_message', turn_id: 't-1', text: 'a' },
        });
        view2.handleWireEvent({
            v: 1, seq: 3, ts: 2002,
            event: { type: 'turn_done', turn_id: 't-1', stop_reason: 'end_turn' },
        });
        view2.handleWireEvent({
            v: 1, seq: 0, ts: 2003,
            event: { type: 'snapshot_end', latest_seq: 3, history_epoch: 'ep-g', state: 'idle' },
        });
        expect(view2.lastSeq).toBe(1);

        // M9 (R2): turn total_tokens without explicit context `used` must NOT render as context occupancy percentage
        view2.handleWireEvent({
            v: 1, seq: 0, ts: 2010,
            event: { type: 'usage_update', total_tokens: 500, size: 200000 },
        });
        view2._renderComposerFooter();
        expect(view2.modelCtxBtn.textContent).toContain('500 tok');
        expect(view2.modelCtxBtn.textContent).not.toContain('500/200k');

        // H12 (R2): disableAllCacheWritesAndClose disables live views' buffered flush timers
        const saveBeforeWipe = cache.save.mock.calls.length;
        await AcpSessionView.disableAllCacheWritesAndClose();
        expect(view2._cacheDisabled).toBe(true);
        // M2 (R3): Full snapshot missing first frame (first_seq: 1, receives 2, 3) MUST NOT commit cursor 3
        const view3 = new AcpSessionView(host, {
            sessionId: 'acp-r3-firstgap',
            session: { agent_id: 'claude', agent_name: 'Claude Code', cwd: '/repo', agent_state: 'idle' },
            historyCache: null,
            sendCommand: () => true,
        });
        view3.handleWireEvent({
            v: 1, seq: 0, ts: 3000,
            event: { type: 'snapshot_begin', after_seq: 0, first_seq: 1, latest_seq: 3, history_epoch: 'ep-f', state: 'idle' },
        });
        view3.handleWireEvent({
            v: 1, seq: 2, ts: 3001,
            event: { type: 'agent_message_chunk', turn_id: 't-1', text: 'partial' },
        });
        view3.handleWireEvent({
            v: 1, seq: 3, ts: 3002,
            event: { type: 'turn_done', turn_id: 't-1', stop_reason: 'end_turn' },
        });
        view3.handleWireEvent({
            v: 1, seq: 0, ts: 3003,
            event: { type: 'snapshot_end', latest_seq: 3, history_epoch: 'ep-f', state: 'idle' },
        });
        expect(view3.lastSeq).toBe(0);
        view3.destroy();
    });
});

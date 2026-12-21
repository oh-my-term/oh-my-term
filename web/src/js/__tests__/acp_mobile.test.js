// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AcpSessionView } from '../acp_view.js';
import { fragmentClass, readSource } from './helpers/source.js';

let view;
beforeEach(() => {
    const host = document.body.appendChild(document.createElement('div'));
    view = new AcpSessionView(host, {
        session: { agent_state: 'idle' }, isMobile: true, historyCache: null, sendCommand: vi.fn(),
        availableProviders: [{ id: 'other', name: 'Other' }],
    });
});
afterEach(() => view.destroy());

it('keeps ACP popups mutually exclusive and returns focus to the trigger on Escape', () => {
    view.agentLogoBtn.click();
    view.attachBtn.click();
    expect(view.agentInfoCard.hidden).toBe(true);
    expect(view.agentLogoBtn.getAttribute('aria-expanded')).toBe('false');
    expect(view.attachMenu.hidden).toBe(false);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(view.attachMenu.hidden).toBe(true);
    expect(document.activeElement).toBe(view.attachBtn);
    view.yoloBadge.click();
    document.body.click();
    expect(view.permMenu.hidden).toBe(true);
});

it('updates usage and provider availability without replacing the active custom model input', () => {
    view.modelCtxBtn.click();
    view.modelPopover.querySelector('.acp-submenu-wrap[data-submenu="model"] .acp-submenu-trigger').click();
    const input = view.modelPopover.querySelector('input');
    input.focus();
    input.value = 'draft';
    input.setSelectionRange(1, 3);
    view.handleWireEvent({ v: 1, seq: 1, event: { type: 'usage_update', used: 42, size: 100 } });
    view.agentState = 'thinking';
    view.render();
    expect(view.modelCtxBtn.textContent).toContain('42%');
    expect(view.modelPopover.querySelector('[data-provider-id="other"]').disabled).toBe(true);
    expect(document.activeElement).toBe(input);
    expect([input.value, input.selectionStart, input.selectionEnd]).toEqual(['draft', 1, 3]);
    input.form.requestSubmit();
    expect(view.sendCommand).toHaveBeenCalledExactlyOnceWith({ op: 'set_model', model_id: 'draft' });
});

function emit(seq, type, fields = {}) {
    view.handleWireEvent({ v: 1, seq, ts: 1700000000000 + seq, event: { type, turn_id: 't', ...fields } });
    view.render();
}

it('reuses unchanged history while a reply streams and clears it on a fresh snapshot', () => {
    emit(1, 'user_message', { text: 'Hello' });
    const first = view.stream.firstElementChild;
    emit(2, 'agent_message_chunk', { text: '**An' });
    emit(3, 'agent_message_chunk', { text: 'swer**' });
    emit(4, 'turn_done', { duration_ms: 5000 });
    expect(view.stream.firstElementChild).toBe(first);
    expect(view.stream.querySelector('strong').textContent).toBe('Answer');
    expect(view.stream.querySelector('.acp-assistant-card + .acp-msg-meta').textContent).toContain('5.0s');
    emit(0, 'snapshot_begin');
    expect(view.stream.querySelector('.acp-msg-row')).toBeNull();
});

it('keeps a pending custom answer focused when completion metadata arrives', () => {
    emit(1, 'tool_call', {
        title: 'AskUserQuestion', tool_call_id: 'q', status: 'in_progress',
        raw_input: { questions: [{ question: 'Which?', options: [{ label: 'A' }, { label: 'B' }] }] },
    });
    view.stream.querySelector('.acp-q-custom-toggle').click();
    const input = view.stream.querySelector('.acp-q-custom-input');
    input.focus();
    input.value = 'custom';
    input.dispatchEvent(new Event('input'));
    input.setSelectionRange(1, 4);
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true }));
    emit(2, 'turn_done', { duration_ms: 5000 });
    expect(document.activeElement).toBe(input);
    expect([input.selectionStart, input.selectionEnd]).toEqual([1, 4]);
    expect(view.stream.querySelector('.acp-q-wizard .acp-msg-meta').textContent).toContain('5.0s');
    emit(3, 'user_message', { text: 'custom' });
    expect(view.stream.querySelector('.acp-q-wizard.is-submitted')).toBeTruthy();
});

it('keeps old archive omissions silent and lets users inspect and dismiss active cache issues', () => {
    view.saveHistoryArchive = vi.fn();
    view._rememberArchiveState({ archiveAvailable: true, archiveIncomplete: true });
    view._setCacheIssue();
    expect(view.cacheNotice.hidden).toBe(true);
    expect(view.canExportHistoryArchive()).toBe(true);
    view._setCacheIssue('capacity', [{ from: 122, to: 123 }]);
    const notice = view.cacheNotice;
    expect(notice.hidden).toBe(false);
    const details = notice.querySelector('.acp-notice-details');
    expect(details.hidden).toBe(true);
    expect(details.textContent).toContain('122–123');
    notice.querySelector('.acp-notice-info').click();
    expect(details.hidden).toBe(false);
    notice.querySelector('.acp-notice-close').click();
    view._setCacheIssue('capacity', [{ from: 122, to: 130 }]);
    expect(notice.hidden).toBe(true);
    view._setCacheIssue();
    view._setCacheIssue('capacity');
    expect(notice.hidden).toBe(false);
});

it('keeps gap record numbers behind help and remembers dismissed gaps on redraw', () => {
    const item = { kind: 'history_gap', gap: { from: 111, to: 222 } };
    const gap = view._renderSingleItem(item);
    expect(gap.querySelector('.acp-notice-label').textContent).not.toContain('111');
    gap.querySelector('.acp-notice-info').click();
    expect(gap.querySelector('.acp-notice-details').textContent).toContain('111–222');
    gap.querySelector('.acp-notice-close').click();
    expect(view._renderSingleItem(item).hidden).toBe(true);
});

it('explains expired detail only when expanded, without offering a futile retry', () => {
    const thought = { kind: 'thought', turnId: 't', text: '', sealed: true, detailExpired: true };
    expect(view._renderThoughtItem(thought).querySelector('.acp-detail-loading')).toBeNull();
    const expanded = view._renderThoughtItem({ ...thought, expanded: true });
    expect(expanded.querySelector('.acp-detail-loading')).not.toBeNull();
    expect(expanded.querySelector('.acp-detail-retry')).toBeNull();
});

it('shows the selected working window even when the agent reports native capacity', () => {
    view.providerId = 'third';
    view.availableProviders = [{ id: 'third', max_context_window: 409600, models: [
        { id: 'deepseek', context_window: 1048576 },
        { id: 'other', context_window: 1048576, effective_context_window: 262144 },
    ] }];
    view.usage = { size: 1048576 };
    for (const agent of ['claude', 'codex', 'pi', 'qoder', 'antigravity', 'opencode']) {
        view.agentId = agent;
        expect(view._resolveContextWindow('deepseek[1m]').size).toBe(409600);
        expect(view._resolveContextWindow('omt-proxy/other').size).toBe(262144);
    }
    view.agentId = 'codex';
    view.usage = { size: 258400 };
    expect(view._resolveContextWindow('deepseek').size).toBe(258400);
    view.providerId = '';
    view.usage = { size: 1048576 };
    expect(view._resolveContextWindow('deepseek').size).toBe(1048576);
});

it('updates only matching ACP menus on a device push and preserves the running turn', () => {
    const App = fragmentClass(readSource('js/sessions.js'), readSource('js/dialog.js'));
    const other = { session: { device_id: 'd2' }, setAvailableProviders: vi.fn() };
    const app = Object.assign(Object.create(App.prototype), {
        terminals: { a: { acpView: view }, b: { acpView: other } },
        _syncCatalogDeviceName: vi.fn(), _applyDeviceAcpPolicyMeta: vi.fn(), fetchSessions: vi.fn(),
    });
    view.session.device_id = 'd1';
    view.agentId = 'claude-code';
    view.modelCtxBtn.click();
    view.sendCommand.mockClear(); // Opening the picker requests Claude quota.
    const push = providers => app._applyDeviceCatalogPush({ deviceId: 'd1' }, {
        sessions: [], next: 'another-page', llm_providers: providers,
    });
    const list = [{ id: 'new', name: 'New', agents: ['claude'] }, { id: 'hidden', agents: ['pi'] }];
    view.agentState = 'thinking';
    push(list);
    const option = () => view.providerOptions.querySelector('[data-provider-id="new"]');
    expect(option().disabled).toBe(true);
    expect(view.providerOptions.textContent).not.toContain('hidden');
    expect(other.setAvailableProviders).not.toHaveBeenCalled();
    const before = option();
    push(list.map(p => ({ ...p })));
    expect(option()).toBe(before);
    view.agentState = 'idle';
    view.render();
    expect(view.providerId).toBe('');
    expect(view.sendCommand).not.toHaveBeenCalled();
    option().click();
    expect(view.sendCommand).toHaveBeenCalledExactlyOnceWith({ op: 'set_provider', provider_id: 'new' });
    push(undefined);
    view.modelCtxBtn.click();
    expect(view._providerSubmenuItem.hidden).toBe(true);
    expect(app._deviceLlmProviders.get('d1')).toEqual([]);
});

it('distinguishes session recovery failure from login failure', () => {
    view._loginActive = true;
    view._loginEvent({ state: 'reopen_failed' });
    expect(view.loginPanel.textContent).toContain('Sign-in completed');
    expect(view.loginPanel.textContent).not.toContain('Check the CLI');
});

// @vitest-environment jsdom
import { MessageChannel, receiveMessageOnPort } from 'node:worker_threads';
import { afterEach, describe, expect, it } from 'vitest';
import { AcpSessionView } from '../acp_view.js';

const commands = [
    { name: 'status', description: 'Show session status' },
    { name: 'review-branch', description: 'Review changes', input_hint: 'branch name' },
    { name: '$review-helper', description: 'Project review skill' },
    { name: '$release', description: 'Release notes' },
];

describe('ACP 输入框的命令和技能补全', () => {
    let view;
    let channel;
    afterEach(() => {
        view.destroy();
        channel.port1.close();
        channel.port2.close();
    });

    function open(agentId, mobile) {
        const host = document.body.appendChild(document.createElement('div'));
        channel = new MessageChannel();
        const receive = () => receiveMessageOnPort(channel.port2)?.message;
        view = new AcpSessionView(host, {
            sessionId: 'device~agent-1',
            session: { agent_id: agentId, agent_state: 'idle' },
            isMobile: mobile,
            historyCache: null,
            sendCommand: channel.port1.postMessage.bind(channel.port1),
        });
        const input = host.querySelector('.acp-composer-input');
        const popup = host.querySelector('.acp-slash-popup');
        const emit = event => {
            view.handleRawOutput(JSON.stringify({ v: 1, seq: 0, event }) + '\n');
            view.render();
        };
        const type = (value, caret = value.length) => {
            input.value = value;
            input.setSelectionRange(caret, caret);
            input.dispatchEvent(new Event('input'));
        };
        const press = (key, options) => input.dispatchEvent(new KeyboardEvent('keydown', { key, cancelable: true, ...options }));
        const labels = () => Array.from(popup.querySelectorAll('.acp-slash-name'), el => el.textContent);
        return { input, popup, receive, emit, type, press, labels };
    }

    it.each(['codex', 'claude', 'pi', 'qoder', 'antigravity', 'opencode'])('%s 只在声明分支能力后展示 /fork，确认后才切换', async agent => {
        const { type, labels, emit, receive } = open(agent, true);
        type('/fork');
        expect(labels()).not.toContain('/fork');
        emit({ type: 'session_ready', acp_session_id: 'parent', agent_id: agent, capabilities: { fork_session: true } });
        emit({ type: 'user_message', text: 'hello', turn_id: 'first' });
        type('/fork');
        expect(labels()).toContain('/fork');
        view._submitPrompt();
        expect(receive()).toBeUndefined();
        view.sidePanel.querySelector('.primary').click();
        expect(receive()).toMatchObject({ op: 'load_session', fork: true, session_id: 'parent' });
        await Promise.resolve();
        expect(view.sidePanel.hidden).toBe(true);
    });

    it('旁问不打断前台、不进入队列、忽略旧回包和缓存', async () => {
        const { type, labels, emit, receive, input } = open('claude', true);
        emit({ type: 'session_ready', agent_id: 'claude', acp_session_id: 'active', capabilities: { queue: true } });
        emit({ type: 'available_commands', commands: [{ name: 'btw', input_hint: 'omt:side-question' }] });
        emit({ type: 'user_message', text: 'first', turn_id: 'first' });
        emit({ type: 'agent_status', state: 'thinking' });
        type('/btw');
        expect(labels()).toContain('/btw');
        type('/btw hello');
        await view._submitPrompt();
        const request = receive();
        expect(request).toMatchObject({ op: 'side_question', session_id: 'active', question: 'hello' });
        expect(receive()).toBeUndefined();
        type('draft');
        const answer = { type: 'side_answer', request_id: request.request_id, answer: '**answer-42**' };
        view._applyWireEvent({ seq: 0, event: answer }, true);
        emit({ ...answer, request_id: 'other' });
        expect(view.sidePanel.textContent).not.toContain('answer-42');
        emit(answer);
        expect(view.sidePanel.querySelector('.acp-side-body strong').textContent).toBe('answer-42');
        expect(input.value).toBe('draft');
        expect(view.agentState).toBe('thinking');
        view.sidePanel.querySelector('button').click();
        expect(view.sidePanel.textContent).toBe('');
    });

    it('旧版 omtc 返回 DSML 时旁问面板不会展示工具指令', async () => {
        const { type, emit, receive } = open('claude', true);
        emit({ type: 'session_ready', agent_id: 'claude', acp_session_id: 'active' });
        emit({ type: 'available_commands', commands: [{ name: 'btw', input_hint: 'omt:side-question' }] });
        emit({ type: 'user_message', text: 'first', turn_id: 'first' });
        type('/btw progress?');
        await view._submitPrompt();
        emit({ type: 'side_answer', request_id: receive().request_id, answer: '\n<｜DSML｜calls>\n<｜DSML｜invoke name="Bash">' });
        expect(view.sidePanel.textContent).not.toMatch(/DSML|Bash/);
        expect(view.sidePanel.textContent).toContain('The model tried to use a tool');
        expect(receive()).toBeUndefined();
    });

    it.each([false, true])('offers a scoped interrupt only after insertion falls back (merge=%s)', merge => {
        const { input, emit, receive } = open('claude', true);
        emit({ type: 'agent_status', state: 'thinking' });
        const first = { queue_id: 'a', text: 'one' };
        const items = merge ? [first, { queue_id: 'b', text: 'two' }] : [first];
        emit({ type: 'queue_update', items });
        const root = input.closest('.acp-view');
        root.querySelector(merge ? '.acp-queue-insert-all-btn' : '.acp-queue-now-btn').click();
        expect(receive()).toEqual(merge ? { op: 'promote_all_queued' } : { op: 'send_queued_now', queue_id: 'a' });
        const head = merge ? { queue_id: 'c', text: 'one two' } : first;
        emit({ type: 'queue_update', items: [head] });
        expect(root.querySelector('[role=alertdialog]')).toBeNull();
        const interrupt = { queue_id: head.queue_id, turn_id: 't1', child_gen: 2 };
        const fallback = { type: 'queue_update', items: [{ ...head, prioritized: true }], interrupt };
        emit(fallback);
        const wait = root.querySelector('.acp-insert-actions .primary');
        expect(document.activeElement).toBe(wait);
        wait.click();
        emit(fallback);
        expect(receive()).toBeUndefined();
        expect(root.querySelector('[role=alertdialog]')).toBeNull();
        root.querySelector('.acp-queue-now-btn').click();
        const stop = root.querySelector('.acp-insert-actions .acp-stop-btn');
        stop.click();
        stop.click();
        expect(receive()).toEqual({ op: 'interrupt_queued', ...interrupt });
        expect(receive()).toBeUndefined();
    });

    it('closes the interrupt offer if the queued prompt leaves while deciding', () => {
        const { input, emit, receive } = open('claude', false);
        const root = input.closest('.acp-view');
        const item = { queue_id: 'a', text: 'one' };
        emit({ type: 'queue_update', items: [item] });
        root.querySelector('.acp-queue-now-btn').click();
        receive();
        emit({ type: 'queue_update', items: [{ ...item, prioritized: true }],
            interrupt: { queue_id: 'a', turn_id: 't1', child_gen: 1 } });
        const stop = root.querySelector('.acp-insert-actions .acp-stop-btn');
        emit({ type: 'queue_update', items: [] });
        expect(root.querySelector('[role=alertdialog]')).toBeNull();
        stop.click();
        expect(receive()).toBeUndefined();
    });

    it('Codex 的 / 列表同时支持内部命令与技能并展示区分标签，发送时自动把 /skill 转为 $skill', () => {
        const { input, popup, receive, emit, type, press, labels } = open('codex', false);
        emit({ type: 'available_commands', commands });
        type('/');
        expect(labels()).toEqual(['/review-branch', '/status', '/release', '/review-helper']);
        const kinds = Array.from(popup.querySelectorAll('.acp-slash-item'), el => ({
            name: el.querySelector('.acp-slash-name')?.textContent,
            kind: el.dataset.cmdKind,
            badge: el.querySelector('.acp-slash-kind')?.textContent,
        }));
        expect(kinds).toEqual([
            { name: '/review-branch', kind: 'command', badge: 'CMD' },
            { name: '/status', kind: 'command', badge: 'CMD' },
            { name: '/release', kind: 'skill', badge: 'SKILL' },
            { name: '/review-helper', kind: 'skill', badge: 'SKILL' },
        ]);
        expect(popup.textContent).toContain('branch name');

        // Picking a built-in command keeps /review-branch intact when sent.
        type('/rev main', 4);
        press('Tab');
        expect(input.value).toBe('/review-branch main');
        expect(input.selectionStart).toBe('/review-branch '.length);
        expect(receive()).toBeUndefined();
        press('Enter');
        const cmd1 = receive();
        expect(cmd1).toMatchObject({ op: 'prompt', text: '/review-branch main' });
        emit({ type: 'user_message', client_req_id: cmd1.client_req_id, text: cmd1.text });

        // Mid-prompt / shows skills only (excludes built-in commands) and auto-converts to $skill on send.
        type('请用 /rev 检查改动', '请用 /rev'.length);
        expect(popup.hidden).toBe(false);
        expect(labels()).toEqual(['/review-helper']);
        expect(popup.querySelector('.acp-slash-kind')?.textContent).toBe('SKILL');
        press('Tab');
        expect(input.value).toBe('请用 /review-helper 检查改动');
        press('Enter');
        const cmd2 = receive();
        expect(cmd2).toMatchObject({ op: 'prompt', text: '请用 $review-helper 检查改动' });
        emit({ type: 'user_message', client_req_id: cmd2.client_req_id, text: cmd2.text });

        // Start-of-prompt /skill also auto-converts to $skill when sent.
        type('/release v5.9.0');
        press('Enter');
        const cmd3 = receive();
        expect(cmd3).toMatchObject({ op: 'prompt', text: '$release v5.9.0' });
        emit({ type: 'user_message', client_req_id: cmd3.client_req_id, text: cmd3.text });

        // Regular file paths with multiple slashes still do not trigger the command popup.
        type('/usr/bin');
        expect(popup.hidden).toBe(true);
    });

    it('手机输入 $ 后收到技能列表，点选时保留前后文，忙碌时进入队列', () => {
        const { input, popup, receive, emit, type, labels } = open('codex', true);
        expect(input.placeholder).toContain('$');
        type('请用 $rev 检查改动', '请用 $rev'.length);
        expect(popup.hidden).toBe(true);
        emit({ type: 'available_commands', commands });
        expect(popup.hidden).toBe(false);
        expect(labels()[0]).toBe('$review-helper');
        popup.querySelector('.acp-slash-item').click();
        expect(input.value).toBe('请用 $review-helper 检查改动');
        expect(input.selectionStart).toBe('请用 $review-helper '.length);
        expect(popup.hidden).toBe(true);
        expect(receive()).toBeUndefined();
        emit({ type: 'session_ready', capabilities: { queue: true } });
        emit({ type: 'agent_status', state: 'thinking' });
        view.actionBtn.click();
        expect(receive()).toMatchObject({
            op: 'prompt', text: '请用 $review-helper 检查改动', delivery: 'queue',
        });
    });

    it('输入法确认键不发送，关闭后不误弹，恢复快照刷新技能列表', () => {
        const { input, popup, receive, emit, type, press, labels } = open('codex', false);
        emit({ type: 'session_ready', commands });
        input.dispatchEvent(new CompositionEvent('compositionstart'));
        type('$');
        press('Enter', { isComposing: true });
        press('Enter');
        expect(view.actionBtn.disabled).toBe(true);
        view.actionBtn.click();
        expect(popup.hidden).toBe(true);
        expect(receive()).toBeUndefined();
        input.dispatchEvent(new CompositionEvent('compositionend'));
        expect(view.actionBtn.disabled).toBe(false);
        press('Enter', { keyCode: 229 });
        expect(input.value).toBe('$');
        expect(labels()).toEqual(['$release', '$review-helper']);
        press('Escape');
        emit({ type: 'available_commands', commands });
        expect(popup.hidden).toBe(true);
        type('$');
        press('ArrowDown');
        press('Enter');
        expect(input.value).toBe('$review-helper ');
        expect(receive()).toBeUndefined();

        type('$');
        emit({ type: 'snapshot_begin', after_seq: 0, state: 'sleeping', agent_id: 'codex' });
        emit({ type: 'available_commands', commands: [{ name: '$after-wake', description: '<b>safe</b>' }] });
        emit({ type: 'snapshot_end', latest_seq: 0, state: 'idle' });
        expect(labels()).toEqual(['$after-wake']);
        expect(popup.querySelector('b')).toBeNull();
        emit({ type: 'available_commands', commands: [] });
        expect(popup.hidden).toBe(true);
    });

    it('启动中、未启用队列和已退出时，按钮和回车都不能发送命令', () => {
        const { input, receive, emit, type, press } = open('codex', false);
        expect(view.actionBtn.disabled).toBe(true);
        type('/status ');
        for (const state of ['starting', 'thinking', 'exited']) {
            emit({ type: 'agent_status', state });
            expect(view.actionBtn.disabled, state).toBe(true);
            view.actionBtn.click();
            press('Enter');
            expect(receive(), state).toBeUndefined();
            expect(input.value).toBe('/status ');
        }
        expect(input.disabled).toBe(true);
    });

    it('其他 Agent 保留原有命令补全，普通美元符号和路径不触发技能', () => {
        const { input, popup, emit, type, press, labels } = open('claude-code', false);
        emit({ type: 'available_commands', commands: [{ name: 'help' }] });
        type('$');
        expect(popup.hidden).toBe(true);
        type('ask /he');
        expect(labels()).toEqual(['/help']);
        press('Tab');
        expect(input.value).toBe('ask /help ');
        emit({ type: 'session_ready', agent_id: 'codex', commands });
        expect(input.placeholder).toContain('$');
        for (const raw of ['cost$rev', 'src/$rev', 'echo $' + '{release}', '$(echo)']) {
            type(raw);
            expect(popup.hidden, raw).toBe(true);
        }
    });
});

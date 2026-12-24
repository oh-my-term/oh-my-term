// @vitest-environment jsdom
import { expect, it, vi, onTestFinished } from 'vitest';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import { AcpSessionView } from '../acp_view.js';
import { acpHistorySummary } from '../acp_history_cache.js';

function setup(agent = 'antigravity') {
    const sent = [];
    const host = document.createElement('div');
    document.body.append(host);
    const v = new AcpSessionView(host, {
        sessionId:'device~session', session:{agent_id:agent,acp_session_id:'current'},
        sendCommand:cmd => { sent.push(cmd); return true; },
    });
    onTestFinished(() => {v.destroy(); host.remove();});
    let seq = 0;
    const emit = (event, live = false) => {
        v.handleWireEvent({seq:live ? 0 : ++seq,ts:Date.now()-66000,event:{turn_id:'t1',...event}});
        v.render();
    };
    return {v,host,sent,emit};
}

it('keeps a long-running agy call visible across messages and shorter calls', () => {
    const {v,host,emit} = setup();
    emit({type:'user_message',text:'go'});
    emit({type:'tool_call',tool_call_id:'a',kind:'execute',title:'python3 /tools/cast.py run',
        raw_input:{CommandLine:'python3 /tools/cast.py run',WaitMsBeforeAsync:5000,toolSummary:'Delegate the fix'}});
    emit({type:'agent_status',state:'running_tool'});
    emit({type:'agent_message_chunk',text:'waiting'});
    expect(v.statusPill.textContent).toBe('In progress');
    expect(v.statusPill.title).toContain('cast.py');
    const working = () => host.querySelector('.acp-working-indicator');
    expect(working().textContent).toContain('Delegate the fix');
    expect(working().querySelector('time').textContent).toContain('1m');
    emit({type:'tool_call',tool_call_id:'b',kind:'read',title:'File index.html'});
    expect(v.statusPill.textContent).toBe('In progress · 2');
    emit({type:'tool_call_update',tool_call_id:'b',status:'completed'});
    emit({type:'agent_status',state:'thinking'});
    expect(v.statusPill.textContent).toBe('In progress');
    expect(v.statusPill.title).toContain('cast.py');
    expect(v._taskRecords()[0]).toMatchObject({type:'background',state:'progress'});
    working().click();
    expect(document.querySelector('.ar-task[open]').dataset.key).toBe('a');
    emit({type:'tool_call_update',tool_call_id:'a',status:'completed'});
    expect(working().textContent).not.toContain('cast.py');
    expect(v._taskClock).toBeNull();
});

it('restores deferred tool details and purpose after reconnect', async () => {
    const {v,emit} = setup();
    const event = {type:'tool_call',turn_id:'t1',tool_call_id:'a',kind:'execute',title:'Run command',
        raw_input:{CommandLine:'npm test',toolSummary:'Run unit tests'}};
    emit(acpHistorySummary({event}).event);
    emit({type:'agent_status',state:'running_tool'});
    expect(v._toolLabel(v.items[0])).toContain('Run unit tests');
    v._history.details = vi.fn(async parts => { parts.at(-1).event = event; });
    await v._restoreRunningTools();
    v.render();
    expect(v.statusPill.textContent).toBe('In progress');
    expect(v.statusPill.title).toContain('npm');
});

it('keeps Claude tasks visible after the turn and stops only the confirmed live ID', () => {
    const {v,emit,sent} = setup('claude');
    const task = {id:'worker',state:'started',tool_call_id:'call1',can_stop:true};
    emit({type:'tool_call',title:'Bash',tool_call_id:'call1',status:'completed',raw_input:{command:'sleep 60'}});
    emit({type:'agent_status',state:'idle'});
    const update = (tasks,session_id='current') => emit({type:'background_tasks',session_id,tasks},true);
    update([task]);
    update([],'other');
    expect(v.statusPill.textContent).toBe('1 in background');
    v.statusPill.click();
    expect(document.querySelectorAll('.ar-task')).toHaveLength(1);
    const stop = document.querySelector('.ar-task .danger');
    stop.click();
    expect(sent).toEqual([]);
    stop.click();
    expect(sent).toEqual([{op:'stop_background_task',session_id:'current',task_id:'worker'}]);
    update([{...task,state:'stopped',can_stop:false}]);
    expect(document.querySelector('.ar-task .danger')).toBeNull();
    expect(v._taskRecords()[0].state).toBe('taskCancelled');
});

it('uses only actual agy TaskId for drafts and never overwrites or sends a prompt', () => {
    const {v,emit,sent} = setup();
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    emit({type:'tool_call',tool_call_id:'call42',title:'Run manage_task',status:'completed',
        raw_input:{Action:'status',TaskId:'session/task-1'}});
    v.statusPill.click();
    const buttons = () => [...document.querySelectorAll('.ar-task button')];
    const stop = buttons().find(b => b.textContent === '请 Agent 停止此任务');
    v.textarea.value = 'draft';
    stop.click();
    expect(v.textarea.value).toBe('draft');
    v.textarea.value = '';
    stop.click();
    expect(v.textarea.value).toContain('session/task-1');
    expect(v.textarea.value).not.toContain('call42');
    expect(sent).toEqual([]);
});

function panel(agent) {
    const ctx = setup(agent);
    const {v,emit,sent} = ctx;
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    emit({type:'session_ready',agent_id:agent,acp_session_id:'current',
        capabilities:{subagents:true,queue:true,load_session:true,new_session:true}});
    emit({type:'agent_status',state:'idle'});
    v.statusPill.click();
    const rows = [{id:'child1',state:'running',description:'same'}, {id:'child2',state:'idle',description:'same'}];
    const respond = (req=sent.at(-1)) => emit({type:'subagents',session_id:'current',request_id:req.request_id,
        rows:rows.map(r=>r.id===req.child_id ? {...r,messages:[{role:'assistant',text:r.id+' reply'}]} : r)},true);
    if (agent !== 'claude') {
        expect(sent.at(-1).op).toBe('list_subagents');
        respond();
        document.querySelector('.ar-child-open').click();
        respond();
    }
    return {...ctx,respond};
}

it('isolates child responses, drafts, and confirmed stop from the parent', async () => {
    const {v,sent,respond,emit} = panel('antigravity');
    const input = document.querySelector('.ar-child-input');
    const picker = document.querySelector('select[aria-label="子 Agent"]');
    v.textarea.value = 'parent draft';
    input.value = 'child draft';
    const old = sent.at(-1);
    picker.value = 'child2';
    picker.onchange();
    respond();
    respond(old);
    expect(input.value).toBe('');
    expect(document.querySelector('.ar-child-msg').textContent).toBe('child2 reply');
    const stop = document.querySelector('.ar-controls .danger');
    stop.click();
    expect(document.querySelector('.ar-controls').textContent).toContain('工作区');
    picker.value = 'child1';
    picker.onchange();
    respond();
    expect(input.value).toBe('child draft');
    await document.querySelector('.ar-controls button').onclick();
    expect(sent.at(-1)).toMatchObject({op:'prompt',text:expect.stringContaining('send_message {"Recipient":"child1","Message":"child draft"}')});
    expect(v.textarea.value).toBe('parent draft');
    stop.click();
    expect(sent.at(-1).text).not.toContain('kill');
    await stop.onclick();
    expect(sent.at(-1).text).toContain('manage_subagents {"Action":"kill","ConversationIds":["child1"]}');
    expect(sent.some(c=>c.op==='cancel')).toBe(false);
    emit({type:'session_ready',acp_session_id:'other'});
    expect(input.isConnected).toBe(false);
});

it('opens a real OpenCode child in this OMT session and offers return to its parent', () => {
    const {v,sent,emit} = panel('opencode');
    const enter = [...document.querySelectorAll('.ar-controls button')].find(b=>!b.hidden);
    enter.click();
    expect(sent.at(-1)).toMatchObject({op:'load_session',session_id:'child1',fork:false});
    emit({type:'session_ready',acp_session_id:'child1'});
    expect(v.returnPreviousBtn.hidden).toBe(false);
    v.returnPreviousBtn.click();
    expect(sent.at(-1)).toMatchObject({op:'load_session',session_id:'current'});
});

it('routes a Claude child stop to the SDK, never the full turn', async () => {
    const {emit,sent} = panel('claude');
    emit({type:'background_tasks',session_id:'current',tasks:[
        {id:'worker',kind:'child',state:'started',can_stop:true,description:'audit'}]},true);
    document.querySelector('.ar-child-open').click();
    const stop = document.querySelector('.ar-controls .danger');
    await stop.onclick();
    await stop.onclick();
    expect(sent.filter(c => c.op !== 'list_subagents')).toEqual([{op:'stop_background_task',session_id:'current',task_id:'worker'}]);
});

it('requests Codex interruption only for an active child and hides controls on disconnect', async () => {
    const {sent,emit} = panel('codex');
    const query = sent.at(-1);
    const stop = document.querySelector('.ar-controls .danger');
    await stop.onclick();
    await stop.onclick();
    expect(sent.at(-1).text).toContain('interrupt_agent {"target":"child1"}');
    emit({type:'subagents',session_id:'current',request_id:query.request_id,
        rows:[{id:'child1',state:'disconnected'}]},true);
    expect(stop.hidden).toBe(true);
    expect(document.querySelector('.ar-child-input').hidden).toBe(true);
});

it.each(['qoder','pi'])('keeps %s calls inspectable without guessing controls from arbitrary output', agent => {
    const {v,sent,emit} = setup(agent);
    emit({type:'tool_call',tool_call_id:'t',title:'Agent',raw_input:{subagent_type:'worker'},raw_output:{agent_id:'abc'}});
    v.statusPill.click();
    expect(v._taskRecords()[0].type).toBe('child');
    expect(document.querySelector('.ar-child-open')).toBeNull();
    expect(sent).toEqual([]);
});

it('limits Qoder shutdown requests to named teammates', async () => {
    const {sent,emit} = panel('qoder');
    const request_id = sent.at(-1).request_id;
    const stop = document.querySelector('.ar-controls .danger');
    expect(stop.hidden).toBe(true);
    emit({type:'subagents',session_id:'current',request_id,rows:[
        {id:'child1',state:'unknown',teammate:'reviewer'}]},true);
    expect(stop.hidden).toBe(false);
    await stop.onclick();
    await stop.onclick();
    expect(sent.at(-1).text).toContain('SendMessage {"to":"reviewer","message":{"type":"shutdown_request"}}');
});

it('folds consecutive auto-approved permissions and cleans backtick titles', () => {
    const { v, host, emit } = setup('claude');
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    for (let i = 1; i <= 3; i++) {
        emit({
            type: 'permission_request',
            request_id: `perm-${i}`,
            turn_id: 'background',
            tool_call_id: `tc-${i}`,
            title: '`cd /Users/liam/ai/hogwarts && npm test`',
            kind: 'other',
            options: [{ option_id: 'allow', name: 'Allow', kind: 'allow_once' }],
        });
        emit({
            type: 'permission_resolved',
            request_id: `perm-${i}`,
            outcome: 'selected',
            option_id: 'allow',
            option_name: 'Allow',
            auto_approved: true,
            auto_approved_mode: 'yolo',
        });
    }
    const group = host.querySelector('.acp-fold-group.mode-tool_chain');
    expect(group).not.toBeNull();
    expect(group.querySelector('.acp-fold-lead').textContent).toBe('自动批准');
    expect(group.querySelector('.acp-fold-detail').textContent).toContain('cd /Users/liam/ai/hogwarts && npm test');
    expect(group.querySelector('.acp-fold-detail').textContent).not.toContain('`');
    group.querySelector('.acp-fold-toggle').click();
    const cards = host.querySelectorAll('.acp-perm-card.resolved.collapsed');
    expect(cards).toHaveLength(3);
    expect(cards[0].querySelector('.acp-perm-title').textContent).toBe('cd /Users/liam/ai/hogwarts && npm test');
});

it('separates subagents and background tasks into two tabs with orthogonal status filtering and main-aligned child view', () => {
    const { v, emit, sent } = setup('claude');
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    emit({
        type: 'session_ready',
        agent_id: 'claude',
        acp_session_id: 'current',
        capabilities: { subagents: true, queue: true, load_session: true, new_session: true },
    });
    emit({ type: 'tool_call', tool_call_id: 'bg-cmd', kind: 'execute', title: 'Bash', status: 'completed', raw_input: { command: 'npm run dev', run_in_background: true } });
    emit({ type: 'tool_call', tool_call_id: 'read-1', kind: 'read', title: 'Read', status: 'completed', raw_input: { file_path: 'src/a.js' } });
    emit({ type: 'agent_status', state: 'idle' });
    emit({
        type: 'background_tasks',
        session_id: 'current',
        tasks: [
            { id: 'agent-aaa111', kind: 'child', state: 'started', can_stop: true, description: 'Resuming agent aaa111' },
            { id: 'bg-shell-1', state: 'started', tool_call_id: 'bg-cmd', can_stop: true },
        ],
    }, true);

    // Status pill distinguishes subagents from background commands and never leaks raw shell keywords.
    expect(v.statusPill.textContent).toBe('子 Agent 1 · 后台 1');
    emit({ type: 'tool_call', tool_call_id: 'shell-set', kind: 'execute', title: 'Bash', status: 'in_progress', raw_input: { command: 'set -euo pipefail\nsleep 5', description: 'Wait for server' } });
    emit({ type: 'agent_status', state: 'running_tool' });
    expect(v.statusPill.textContent).toBe('子 Agent 1 · 后台 1 · 执行中');
    expect(v._toolLabel(v.transcript.toolMap.get('shell-set'))).toBe('Wait for server');
    emit({ type: 'tool_call_update', tool_call_id: 'shell-set', status: 'completed' });
    emit({ type: 'agent_status', state: 'idle' });

    v.statusPill.click();
    const req = sent.at(-1);
    expect(req.op).toBe('list_subagents');
    emit({
        type: 'subagents',
        session_id: 'current',
        request_id: req.request_id,
        rows: [
            { id: 'agent-aaa111', kind: 'child', state: 'running', description: 'Optimize hogwarts' },
            { id: 'agent-bbb222', kind: 'child', state: 'completed', description: 'Optimize taohuayuan' },
        ],
    }, true);

    const tabs = [...document.querySelectorAll('.ar-tab')];
    expect(tabs.map(b => b.dataset.tab)).toEqual(['subagents', 'background']);
    expect(tabs[0].classList.contains('is-active')).toBe(true);
    expect(tabs[0].querySelector('.ar-tab-count').textContent).toBe('2');
    expect(tabs[1].querySelector('.ar-tab-count').textContent).toBe('3');

    // Orthogonal "Active only" toggle filters subagents without touching tabs.
    const activeToggle = document.querySelector('.ar-active-toggle');
    expect(document.querySelectorAll('.ar-child-open')).toHaveLength(2);
    activeToggle.click();
    expect(document.querySelectorAll('.ar-child-open')).toHaveLength(1);
    expect(document.querySelector('.ar-child-card-title').textContent).toBe('Optimize hogwarts');
    activeToggle.click();

    // Switch to Background tasks tab and verify kind pills are separate from status toggle.
    tabs[1].click();
    expect(tabs[1].classList.contains('is-active')).toBe(true);
    const kindPills = [...document.querySelectorAll('.ar-filter-pill')].map(p => p.dataset.kind);
    expect(kindPills).toEqual(['all', 'background', 'command', 'tool']);
    expect(document.querySelectorAll('.ar-task')).toHaveLength(3);
    document.querySelector('.ar-filter-pill[data-kind="tool"]').click();
    expect(document.querySelectorAll('.ar-task')).toHaveLength(1);

    // Drill into a subagent and verify markdown rendering + folded tool cards aligned with main session.
    tabs[0].click();
    document.querySelector('.ar-child-open').click();
    const detailReq = sent.at(-1);
    emit({
        type: 'subagents',
        session_id: 'current',
        request_id: detailReq.request_id,
        rows: [{
            id: 'agent-aaa111',
            kind: 'child',
            state: 'running',
            description: 'Optimize hogwarts',
            messages: [
                { role: 'tool', text: 'Bash', title: 'Run desktop tests', kind: 'execute', status: 'completed', raw_input: { command: 'npm test' }, raw_output: 'ok 12/12' },
                { role: 'tool', text: 'Bash', title: 'Run XR tests', kind: 'execute', status: 'completed', raw_input: { command: 'npm run test:xr' }, raw_output: 'xr ok' },
                { role: 'assistant', text: 'Fixed `XRFrame.session` in the mock.' },
                { role: 'tool', text: 'Bash', title: 'Verify build', kind: 'execute', status: 'completed', raw_input: { command: 'npm run build' } },
                { role: 'tool', text: 'Bash', title: 'Check diff', kind: 'execute', status: 'in_progress', raw_input: { command: 'git diff --stat' } },
            ],
        }],
    }, true);

    const stream = document.querySelector('.ar-child-stream.acp-stream');
    expect(stream).not.toBeNull();
    // Assistant markdown renders inline code element instead of raw backticks.
    const asstCard = stream.querySelector('.acp-assistant-card.ar-child-msg');
    expect(asstCard.querySelector('code')?.textContent).toBe('XRFrame.session');
    // First 2 tools before assistant fold into turn_summary; last 2 trailing tools fold into tool_chain.
    const turnFold = stream.querySelector('.acp-fold-group.mode-turn_summary');
    const chainFold = stream.querySelector('.acp-fold-group.mode-tool_chain');
    expect(turnFold).not.toBeNull();
    expect(chainFold).not.toBeNull();
    // Expanding the fold group reveals real .acp-tool-card items with expandable input/output.
    turnFold.querySelector('.acp-fold-toggle').click();
    const toolCards = document.querySelectorAll('.ar-child-stream .acp-tool-card');
    expect(toolCards).toHaveLength(2);
    expect(toolCards[0].querySelector('.acp-tool-title').textContent).toBe('Run desktop tests');
    toolCards[0].querySelector('.acp-tool-header').click();
    expect(document.querySelector('.ar-child-stream .acp-tool-pre.acp-tool-output').textContent).toBe('ok 12/12');
});

it('keeps a single background result expanded with secondary styling and folds consecutive ones', () => {
    const { v, host } = setup('claude');
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    let seq = 0;
    const emitAt = (ts, event) => {
        v.handleWireEvent({ seq: ++seq, ts, event });
        v.render();
    };
    const base = new Date(2026, 11, 24, 3, 55, 28).getTime();

    emitAt(base, { type: 'user_message', turn_id: 't-26', text: '汇报阶段性进展' });
    emitAt(base + 1000, { type: 'agent_message_chunk', turn_id: 't-26', text: '完整对比报告' });
    emitAt(base + 1000, { type: 'turn_done', turn_id: 't-26', stop_reason: 'end_turn' });

    // A single background task result stays expanded with secondary styling.
    emitAt(base + 5000, {
        type: 'agent_message_chunk',
        turn_id: 'background-1',
        text: '收到：任务 1 完成，已写入 `AGENTS.md`。',
    });
    expect(host.querySelectorAll('.acp-fold-group.mode-background_results')).toHaveLength(0);
    const singleBgCards = host.querySelectorAll('.acp-assistant-card.is-background');
    expect(singleBgCards).toHaveLength(1);
    expect(singleBgCards[0].querySelector('.acp-msg-meta').textContent).toBe('后台任务结果');

    // A second consecutive background result folds both into a collapsed group.
    emitAt(base + 9000, {
        type: 'agent_message_chunk',
        turn_id: 'background-2',
        text: '收到：任务 2 完成，结果见 `bench.jsonl`。',
    });
    let bgGroups = host.querySelectorAll('.acp-fold-group.mode-background_results');
    expect(bgGroups).toHaveLength(1);
    expect(host.querySelectorAll('.acp-assistant-card')).toHaveLength(1); // only the main reply is visible
    expect(bgGroups[0].querySelector('.acp-fold-lead').textContent).toBe('后台任务结果');
    const detailText = bgGroups[0].querySelector('.acp-fold-detail').textContent;
    expect(detailText).toContain('2 条');
    expect(detailText).toContain('03:55:33–03:55:37');
    expect(detailText).toContain('收到：任务 2 完成，结果见 bench.jsonl。');
    expect(detailText).not.toContain('`');

    // Expanding stays open even as a third consecutive background result arrives.
    bgGroups[0].querySelector('.acp-fold-toggle').click();
    expect(host.querySelectorAll('.acp-fold-group.mode-background_results .acp-assistant-card.is-background')).toHaveLength(2);
    emitAt(base + 14000, {
        type: 'agent_message_chunk',
        turn_id: 'background-3',
        text: '收到：任务 3 完成。无待办。',
    });
    bgGroups = host.querySelectorAll('.acp-fold-group.mode-background_results');
    expect(bgGroups).toHaveLength(1);
    expect(bgGroups[0].classList.contains('expanded')).toBe(true);
    expect(bgGroups[0].querySelectorAll('.acp-assistant-card.is-background')).toHaveLength(3);
    expect(bgGroups[0].querySelector('.acp-fold-detail').textContent).toContain('3 条');
    expect(bgGroups[0].querySelector('.acp-fold-detail').textContent).toContain('03:55:33–03:55:42');

    // A new foreground turn splits subsequent background bursts into a separate group.
    emitAt(base + 20000, { type: 'user_message', turn_id: 't-27', text: '继续' });
    emitAt(base + 21000, { type: 'agent_message_chunk', turn_id: 't-27', text: '好的' });
    emitAt(base + 21000, { type: 'turn_done', turn_id: 't-27', stop_reason: 'end_turn' });
    emitAt(base + 25000, { type: 'agent_message_chunk', turn_id: 'background-4', text: '回执 A' });
    emitAt(base + 29000, { type: 'agent_message_chunk', turn_id: 'background-5', text: '回执 B' });
    expect(host.querySelectorAll('.acp-fold-group.mode-background_results')).toHaveLength(2);
});

it('folds repeated auto-retry attempts cleanly for both legacy cancelled logs and recovered turns', () => {
    const { v, host } = setup('claude');
    const lang = createOmtI18n(OMT_I18N_DICTIONARIES);
    lang.setLanguage('zh');
    v.t = lang.t;
    let seq = 0;
    const emitAt = (ts, event) => {
        v.handleWireEvent({ seq: ++seq, ts, event });
        v.render();
    };
    const base = new Date(2026, 11, 24, 11, 22, 29).getTime();

    // Case 1: Legacy history replay matching mbp-aniu session (duplicate user bubbles + auth error + cancelled)
    const errMsg = "ACP 'session/prompt' error: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed";
    emitAt(base, { type: 'user_message', turn_id: 't-15', text: '好的，推送 PR，给我 PR 列表' });
    emitAt(base + 27, { type: 'turn_error', turn_id: 't-15', message: errMsg, duration_ms: 27 });
    emitAt(base + 27, { type: 'system_notice', text: `Transient error (${errMsg}); automatically retrying in 5s (2/10)…` });
    emitAt(base + 3000, { type: 'user_message', turn_id: 't-16', text: '好的，推送 PR，给我 PR 列表' });
    emitAt(base + 3022, { type: 'turn_error', turn_id: 't-16', message: errMsg, duration_ms: 22 });
    emitAt(base + 3022, { type: 'system_notice', text: `Transient error (${errMsg}); automatically retrying in 10s (3/10)…` });
    emitAt(base + 13000, { type: 'user_message', turn_id: 't-17', text: '好的，推送 PR，给我 PR 列表' });
    emitAt(base + 13021, { type: 'turn_error', turn_id: 't-17', message: errMsg, duration_ms: 21 });
    emitAt(base + 13021, { type: 'system_notice', text: `Transient error (${errMsg}); automatically retrying in 20s (4/10)…` });
    emitAt(base + 15000, { type: 'system_notice', text: 'Auto-retry cancelled.' });

    // Only ONE green user bubble should be visible; retry attempts fold into one compact bar; final error stays visible with auth guidance.
    expect(host.querySelectorAll('.acp-user-bubble')).toHaveLength(1);
    const retryGroups = host.querySelectorAll('.acp-fold-group.mode-auto_retry');
    expect(retryGroups).toHaveLength(1);
    expect(retryGroups[0].querySelector('.acp-fold-lead').textContent).toBe('自动重试');
    expect(retryGroups[0].querySelector('.acp-fold-detail').textContent).toContain('已重试 2 次');
    expect(retryGroups[0].querySelector('.acp-fold-detail').textContent).toContain('已取消');
    const authBanner = host.querySelector('.acp-system-banner.level-error.acp-auth-guidance');
    expect(authBanner).not.toBeNull();
    expect(authBanner.textContent).toContain('OAuth session expired');

    // Expanding shows attempt dividers instead of duplicate user bubbles.
    retryGroups[0].querySelector('.acp-fold-toggle').click();
    expect(host.querySelectorAll('.acp-user-bubble')).toHaveLength(1);
    expect(host.querySelectorAll('.acp-fold-group.mode-auto_retry .acp-retry-attempt-row')).toHaveLength(2);

    // Case 2: Tagged auto-retry that recovers on attempt #1 with a tool call + final reply
    emitAt(base + 30000, { type: 'user_message', turn_id: 't-20', text: '帮我跑单测' });
    emitAt(base + 31000, { type: 'turn_error', turn_id: 't-20', message: 'ACP error: 503 Service Unavailable' });
    emitAt(base + 31000, { type: 'system_notice', auto_retry: true, attempt: 1, text: 'Transient error (503); automatically retrying in 2s (1/10)…' });
    emitAt(base + 33000, { type: 'user_message', turn_id: 't-21', auto_retry_attempt: 1, text: '帮我跑单测' });
    emitAt(base + 34000, { type: 'tool_call', turn_id: 't-21', tool_call_id: 'tc-ok', title: 'cargo test', kind: 'execute', status: 'completed' });
    emitAt(base + 35000, { type: 'agent_message_chunk', turn_id: 't-21', text: '全部通过！' });
    emitAt(base + 35000, { type: 'turn_done', turn_id: 't-21', stop_reason: 'end_turn' });

    expect(host.querySelectorAll('.acp-user-bubble')).toHaveLength(2);
    const allRetryGroups = host.querySelectorAll('.acp-fold-group.mode-auto_retry');
    expect(allRetryGroups).toHaveLength(2);
    expect(allRetryGroups[1].querySelector('.acp-fold-lead').textContent).toBe('自动重试 1 次后恢复');
    expect(allRetryGroups[1].querySelector('.acp-fold-status.done')).not.toBeNull();
    expect(host.querySelector('.acp-assistant-body').textContent).toContain('全部通过！');
});

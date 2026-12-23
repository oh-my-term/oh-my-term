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
    expect(v.statusPill.textContent).toBe('cast.py');
    const working = () => host.querySelector('.acp-working-indicator');
    expect(working().textContent).toContain('Delegate the fix');
    expect(working().querySelector('time').textContent).toContain('1m');
    emit({type:'tool_call',tool_call_id:'b',kind:'read',title:'File index.html'});
    expect(v.statusPill.textContent).toContain('+1');
    emit({type:'tool_call_update',tool_call_id:'b',status:'completed'});
    emit({type:'agent_status',state:'thinking'});
    expect(v.statusPill.textContent).toBe('cast.py');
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
    expect(v.statusPill.textContent).toBe('npm');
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

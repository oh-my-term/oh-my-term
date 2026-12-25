// @vitest-environment jsdom
import { describe, it, expect, vi, afterEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { AcpSessionView } from '../acp_view.js';

const App = fragmentClass(readSource('js/devices.js'));
const click = text => Array.from(document.querySelectorAll('button')).find(n => n.textContent === text).click();
const flush = () => new Promise(resolve => setTimeout(resolve, 0));
const app = () => {
    const a = new App();
    a._deviceT = k => k;
    a._deviceViewerTarget = deviceId => ({deviceId});
    a._requestDeviceCatalog = vi.fn(async (_, {request:r}) => ({agent_resources:
        r.action === 'list' ? {groups: [
            {source:'/home/.agents/skills',project:false,items:[{name:'demo',enabled:true,revision:'1',description:'<script>unsafe</script>'}]},
            {source:'/repo/.agents/skills',project:true,items:[{name:'demo',enabled:false,revision:'2'}]},
        ]} : r.action === 'read' ? {content:'hello',revision:'1',config:{command:'demo'}} : {tools:2, ms:10},
    }));
    return a;
};
afterEach(() => document.body.replaceChildren());
describe('agent resources', () => {
    it('scopes mutations to the exact source, escapes text, and shows duplicates', async () => {
        const a = app();
        await a.openAgentResources('device', 'pi', '/repo');
        expect(document.querySelectorAll('.ar-group')).toHaveLength(2);
        expect(document.querySelector('script')).toBeNull();
        expect(document.body.textContent).toContain('ar_duplicate');
        click('ar_enable');
        await flush();
        expect(a._requestDeviceCatalog.mock.calls[1]).toEqual([{deviceId:'device'}, {op:'agent_resources',
            request:{agent:'pi',kind:'skills',action:'enable',cwd:'/repo',source:'/repo/.agents/skills',revision:'2',name:'demo'}}]);
        click('ar_edit');
        await flush();
        expect(document.querySelector('textarea').value).toBe('hello');
        click('ar_back');
        click('ar_close');
        expect(document.querySelector('.ar-panel')).toBeNull();
    });
    it('does not run configured commands on listing or before confirmation', async () => {
        const a = app();
        await a.openAgentResources('device', 'opencode', '/repo', 'mcp');
        click('ar_test');
        await flush();
        const calls = () => a._requestDeviceCatalog.mock.calls.map(c => c[1].request.action);
        expect(calls()).toEqual(['list','read']);
        click('ar_test');
        await flush();
        expect(calls()).toEqual(['list','read','test']);
        expect(document.body.textContent).toContain('10 ms');
    });
    it('does not send an edit to a different directory after typing a new path', async () => {
        const a = app();
        await a.openAgentResources('device', 'codex', '/repo');
        const input = document.querySelector('.ar-controls input');
        input.value = '/other'; input.dispatchEvent(new Event('input'));
        expect(document.querySelector('.ar-item')).toBeNull();
    });
    it('preserves drafts and full IDs when switching to reading mode', () => {
        const host = document.createElement('div');
        document.body.append(host);
        const sessionId = 'session-id-long-enough-to-collapse';
        const v = new AcpSessionView(host, { sessionId, session: { agent_id: 'codex' }, sendCommand: vi.fn() });
        try {
            v.textarea.value = 'draft';
            v.agentLogoBtn.click();
            const id = v.agentInfoCard.querySelector('.acp-info-id .acp-agent-info-v');
            expect(id.textContent).toContain('…');
            id.click();
            v._renderHeader();
            expect(v.agentInfoCard.querySelector('.acp-info-id .acp-agent-info-v').textContent).toBe(sessionId);
            v.header.querySelector('.acp-read-only').click();
            expect(v.root.classList.contains('is-reading')).toBe(true);
            expect(v.agentInfoCard.hidden).toBe(true);
            v.restoreControls.click();
            expect(v.root.classList.contains('is-reading')).toBe(false);
            expect(v.textarea.value).toBe('draft');
        } finally { v.destroy(); }
    });
    it('keeps the current message in place across reading mode layout changes', () => {
        const host = document.createElement('div');
        document.body.append(host);
        const v = new AcpSessionView(host, { sessionId: 'test', session: { agent_id: 'codex' }, sendCommand: vi.fn() });
        try {
            const wrap = v.streamWrap;
            const message = document.createElement('div');
            v.stream.replaceChildren(message);
            message.getBoundingClientRect = () => {
                const top = (v.root.classList.contains('is-reading') ? 900 : 1000) - wrap.scrollTop;
                return { top, bottom: top + 500, height: 500 };
            };
            v.autoFollow = false;
            wrap.scrollTop = 1040;
            v.header.querySelector('.acp-read-only').click();
            expect(wrap.scrollTop).toBe(940);
            wrap.scrollTop = 1150;
            v.restoreControls.click();
            expect(wrap.scrollTop).toBe(1250);
        } finally { v.destroy(); }
    });
    it('keeps session actions mounted during output and limits running status to the current turn', () => {
        const host = document.createElement('div');
        document.body.append(host);
        const open = vi.fn();
        const v = new AcpSessionView(host, {sessionId:'test',session:{agent_id:'opencode',cwd:'/repo'},openAgentResources:open,sendCommand:vi.fn()});
        try {
            v.agentState = 'running_tool';
            for (const id of ['previous','current']) {
                v.transcript.append({seq:1,ts:1000,event:{type:'user_message',turn_id:id,text:'go'}});
                v.transcript.append({seq:2,ts:1001,event:{type:'tool_call',turn_id:id,tool_call_id:id,title:'Bash',kind:'execute',status:'in_progress'}});
            }
            expect(v._taskRecords().map(row => row.state)).toEqual(['progress','unknown']);
            v.agentInfoCard.hidden = false;
            v._renderHeader();
            const b = v.agentInfoCard.querySelector('.ar-task-actions button:last-child');
            v._renderHeader();
            expect(b.isConnected).toBe(true);
            b.click();
            expect(open).toHaveBeenCalledWith('opencode','/repo','mcp');
        } finally { v.destroy(); }
    });
    it('keeps detached task submission distinct from completion and scopes tasks to the session', () => {
        const host = document.createElement('div');
        document.body.append(host);
        const v = new AcpSessionView(host, {sessionId:'test',session:{agent_id:'codex'},sendCommand:vi.fn()});
        try {
            const event = (id,title,raw_input,raw_output) => v.transcript.append({seq:id,ts:1000,event:{
                type:'tool_call',tool_call_id:String(id),kind:'execute',title,status:'completed',raw_input,raw_output}});
            event(1,'spawn_agent',{}, {agent_id:'abc'});
            event(2,'Bash',{run_in_background:true},{task_id:'def'});
            event(3,'ls',{command:'ls'},null);
            expect(v._taskRecords().map(r => [r.type,r.state])).toEqual([
                ['command','ended'],['background','submitted'],['child','submitted']]);
            v._openTasks();
            expect(document.querySelector('.ar-task-count').textContent).toBe('3');
            // Subagents tab defaults active when a child task exists.
            expect(document.querySelectorAll('.ar-task')).toHaveLength(1);
            expect(document.querySelector('.ar-task').textContent).toContain('abc');
            // Background tab holds the detached background + command tasks with kind pills.
            document.querySelector('.ar-tab[data-tab="background"]').click();
            expect(document.querySelectorAll('.ar-task')).toHaveLength(2);
            const pills = [...document.querySelectorAll('.ar-filter-pill')];
            expect(pills.length).toBeGreaterThanOrEqual(3);
            pills[1].click();
            expect(document.querySelectorAll('.ar-task')).toHaveLength(1);
        } finally { v.destroy(); }
        expect(document.querySelector('.ar-panel')).toBeNull();
    });
});

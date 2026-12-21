// @vitest-environment jsdom
import { afterAll, beforeAll, beforeEach, expect, it } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const Sidebar = fragmentClass(readSource('js/sessions.js'), readSource('js/utils.js'));
const app = new Sidebar();
const device = { deviceId: 'dev', target: { deviceId: 'dev', name: '本机' } };

beforeAll(() => {
    const page = new DOMParser().parseFromString(readSource('body.html'), 'text/html');
    document.body.appendChild(page.getElementById('sidebar'));
    app.terminals = {};
});

beforeEach(() => {
    app._sessionListFilter = null;
});

afterAll(() => document.body.replaceChildren());

function pushSessions(...rows) {
    const sessions = rows.map((row, i) => ({
        id: String(i), status: 'running', session_kind: 'acp', created_ms: 1, updated_ms: 1, ...row,
    }));
    app._applyDeviceCatalogPush(device, { sessions });
}

const items = () => [...document.querySelectorAll('#sessionList .session-item')];
const visibleIds = () => items().map(row => row.dataset.sessionId);

it.each(['starting', 'resuming', 'thinking', 'running_tool'])(
    '上轮仍有未读消息时，%s 仅显示一个工作中标记', state => {
        pushSessions({
            agent_state: state, activity_active: false, activity_completed_unread: true, pending: true,
        });
        const [row] = items();
        expect(row.querySelectorAll('.session-activity-indicator')).toHaveLength(1);
        const badge = row.querySelector('.session-activity-indicator.is-active');
        expect(badge.getAttribute('aria-label')).toBe(app._sessionT('acp_state_' + state));
        expect(row.querySelector('.session-acp-state, .is-complete')).toBeNull();
        expect(row.querySelector('.session-pending-indicator')).not.toBeNull();
        app.toggleSessionListFilter('done');
        expect(visibleIds()).toEqual([]);
        app.toggleSessionListFilter('pending');
        expect(visibleIds()).toEqual(['dev~0']);
    },
);

it('审批提醒独占活动标记位置，等待审批的会话不计入已完成', () => {
    pushSessions({
        agent_state: 'awaiting_permission', activity_active: true, activity_completed_unread: true,
    });
    const [row] = items();
    const badges = row.querySelectorAll('.session-activity-indicator');
    expect(badges).toHaveLength(1);
    expect(badges[0].classList.contains('is-approval')).toBe(true);
    expect(badges[0].matches('.is-active, .is-complete')).toBe(false);
    expect(badges[0].textContent).toContain(app._sessionT('acp_sidebar_approval'));
    app.toggleSessionListFilter('done');
    expect(visibleIds()).toEqual([]);
});

it.each(['idle', 'sleeping', 'exited', 'error'])(
    '%s 仅在尚未读过本轮结果时显示已完成', state => {
        pushSessions(
            { agent_state: state, activity_completed_unread: true },
            { agent_state: state, activity_completed_unread: false },
        );
        const [unread, read] = items();
        expect(unread.querySelector('.session-activity-indicator.is-complete')).not.toBeNull();
        expect(read.querySelector('.session-activity-indicator')).toBeNull();
        app.toggleSessionListFilter('done');
        expect(visibleIds()).toEqual(['dev~0']);
    },
);

it('普通终端和未知 Agent 状态沿用设备报告的活动标记', () => {
    pushSessions(
        { session_kind: 'terminal', agent_state: 'idle', activity_active: true },
        { session_kind: 'terminal', agent_state: 'thinking', activity_active: false, activity_completed_unread: true },
        { agent_state: 'future-state', activity_active: true },
        { activity_active: false, activity_completed_unread: true },
    );
    const [shellBusy, shellDone, agentBusy, agentDone] = items();
    for (const row of [shellBusy, agentBusy]) {
        const badge = row.querySelector('.session-activity-indicator.is-active');
        expect(badge.getAttribute('aria-label')).toBe(app._sessionT('session_activity_active'));
    }
    for (const row of [shellDone, agentDone]) {
        expect(row.querySelector('.session-activity-indicator.is-complete')).not.toBeNull();
    }
    app.toggleSessionListFilter('done');
    expect(visibleIds()).toEqual(['dev~1', 'dev~3']);
});

it('另一端已读后退出完成列表，保留用户手动标记的待办', async () => {
    const row = { agent_state: 'idle', activity_active: false, pending: true };
    pushSessions({ ...row, activity_completed_unread: true });
    app.toggleSessionListFilter('done');
    expect(visibleIds()).toEqual(['dev~0']);
    expect(document.getElementById('doneOnlyBtn').getAttribute('aria-pressed')).toBe('true');

    pushSessions({ ...row, activity_completed_unread: false });
    expect(visibleIds()).toEqual([]);
    await expect(app._acknowledgeSessionActivity('dev~0')).resolves.toBe(false);
    app.toggleSessionListFilter('pending');
    expect(document.getElementById('doneOnlyBtn').getAttribute('aria-pressed')).toBe('false');
    expect(document.getElementById('pendingOnlyBtn').getAttribute('aria-pressed')).toBe('true');
    expect(visibleIds()).toEqual(['dev~0']);
    expect(items()[0].querySelector('.session-pending-indicator')).not.toBeNull();
    expect(items()[0].querySelector('.session-activity-indicator')).toBeNull();
});

it('焦点从状态圆点进入复制按钮，再移到待办与审批时只显示对应提示', () => {
    pushSessions({ agent_state: 'awaiting_permission', pending: true });
    const [row] = items();
    const shown = () => [...row.querySelectorAll('[role="tooltip"][aria-hidden="false"]')]
        .map(tip => tip.className);
    const dot = row.querySelector('.status-badge');
    dot.focus();
    expect(shown()).toEqual(['session-item-tooltip']);
    row.querySelector('.tip-copy-btn').focus();
    expect(shown()).toEqual(['session-item-tooltip']);
    row.querySelector('.session-pending-indicator').focus();
    expect(shown()).toEqual(['session-pending-tooltip']);
    row.querySelector('.session-activity-indicator').focus();
    expect(shown()).toEqual(['session-activity-tooltip']);
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    expect(shown()).toEqual([]);

    dot.focus();
    row.querySelector('.tip-copy-btn').focus();
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    expect(document.activeElement).toBe(dot);
    expect(shown()).toEqual([]);
});

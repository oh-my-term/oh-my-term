// @vitest-environment jsdom
import { it, expect, onTestFinished } from 'vitest';
import { AcpSessionView } from '../acp_view.js';

it.each(['claude', 'codex', 'antigravity', 'pi', 'opencode', 'qoder'])(
    'starts a new %s conversation in the same OMT session', agent => {
        const sessionId = 'dev-a~acp-original';
        const sent = [];
        const view = new AcpSessionView(document.createElement('div'), {
            sessionId,
            session: { id: sessionId, agent_id: agent, cwd: '/repo' },
            sendCommand: cmd => { sent.push(cmd); return true; },
        });
        onTestFinished(() => view.destroy());
        const emit = (seq, event) => view.handleWireEvent({ v: 1, seq, ts: Date.now(), event });
        function snapshot(id, previous) {
            emit(0, { type: 'snapshot_begin', after_seq: 0, history_epoch: id,
                acp_session_id: id, previous_conversation: previous, agent_id: agent, state: 'idle', capabilities: { new_session: true } });
            emit(0, { type: 'snapshot_end', history_epoch: id, latest_seq: 0, state: 'idle' });
            view.render();
        }
        snapshot('old');
        expect(view.returnPreviousBtn.hidden).toBe(true);
        view.items.push({ kind: 'user', text: 'old private question' });
        view.newSessionBtn.click();
        expect(sent).toEqual([{ op: 'new_session' }]);
        expect(view.newSessionBtn.disabled).toBe(true);
        expect(view.items[0].text).toBe('old private question');
        emit(1, { type: 'agent_status', state: 'resuming', reason: 'new_session' });
        view.render();
        expect(view.statusPill.textContent).toBe('Starting new conversation…');
        expect(view.newSessionBtn.classList.contains('is-blocked')).toBe(true);
        expect(view.newSessionBtn.getAttribute('aria-disabled')).toBe('true');
        const previous = { session_id: 'old', cwd: '/repo' };
        snapshot('new', previous);
        expect(view.sessionId).toBe(sessionId);
        expect(view.acpSessionId).toBe('new');
        expect(view.items).toHaveLength(0);
        expect(view.returnPreviousBtn.hidden).toBe(false);
        view.returnPreviousBtn.click();
        expect(sent.at(-1)).toEqual({ op: 'load_session', session_id: 'old', cwd: '/repo', fork: false });
        emit(1, { type: 'turn_error', message: 'retry' });
        view.render();
        expect(view.returnPreviousBtn.hidden).toBe(false);
        snapshot('old');
        expect(view.returnPreviousBtn.hidden).toBe(true);
        snapshot('next', previous);
        emit(1, { type: 'user_message', text: 'new question', turn_id: 't1' });
        view.render();
        expect(view.returnPreviousBtn.hidden).toBe(true);
    },
);

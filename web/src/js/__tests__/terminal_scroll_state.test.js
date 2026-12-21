import { describe, it, expect, vi } from 'vitest';
import { TerminalScrollState } from '../terminal_scroll_state.js';

function makeTerm({ viewportY = 0, baseY = 0 } = {}) {
    return {
        buffer: { active: { viewportY, baseY } },
        scrollToBottom: vi.fn(),
        scrollToTop: vi.fn(),
        scrollPages: vi.fn(),
        scrollLines: vi.fn(),
    };
}

describe('TerminalScrollState', () => {
    it('starts in auto-follow mode', () => {
        const state = new TerminalScrollState({ sessionId: 'a' });
        expect(state.autoFollow).toBe(true);
    });

    it('follows output when autoFollow is true', () => {
        const term = makeTerm({ viewportY: 10, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        expect(state.shouldFollow(term)).toBe(true);
    });

    it('self-heals when flag is false but viewport is at bottom', () => {
        const term = makeTerm({ viewportY: 20, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.autoFollow = false;
        expect(state.shouldFollow(term)).toBe(true);
    });

    it('does not follow when user is scrolled up', () => {
        const term = makeTerm({ viewportY: 10, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.autoFollow = false;
        expect(state.shouldFollow(term)).toBe(false);
    });

    it('records user scroll away from bottom', () => {
        const term = makeTerm({ viewportY: 10, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.handleXtermScroll(term);
        expect(state.autoFollow).toBe(false);
    });

    it('records native viewport scroll away from bottom', () => {
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.handleViewportScroll({
            scrollTop: 60,
            scrollHeight: 200,
            clientHeight: 100,
        });
        expect(state.autoFollow).toBe(false);
    });

    it('records native viewport scroll back to bottom', () => {
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.autoFollow = false;
        state.handleViewportScroll({
            scrollTop: 100,
            scrollHeight: 200,
            clientHeight: 100,
        });
        expect(state.autoFollow).toBe(true);
    });

    it('records user scroll back to bottom', () => {
        const term = makeTerm({ viewportY: 20, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.autoFollow = false;
        state.handleXtermScroll(term);
        expect(state.autoFollow).toBe(true);
    });

    it('programmatic bottom scroll does not permanently mask later user scroll', () => {
        const term = makeTerm({ viewportY: 20, baseY: 20 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.withProgrammaticScroll(() => {
            term.buffer.active.viewportY = 10;
            term.buffer.active.baseY = 20;
            state.handleXtermScroll(term);
        });
        state.reconcileAfterProgrammaticScroll(term);
        expect(state.autoFollow).toBe(false);
    });

    it('session scroll guards are independent', () => {
        const a = new TerminalScrollState({ sessionId: 'a' });
        const b = new TerminalScrollState({ sessionId: 'b' });
        const termB = makeTerm({ viewportY: 1, baseY: 5 });
        a.withProgrammaticScroll(() => {
            b.handleXtermScroll(termB);
        });
        expect(b.autoFollow).toBe(false);
    });

    it('scroll APIs update intent', () => {
        const term = makeTerm({ viewportY: 0, baseY: 100 });
        const state = new TerminalScrollState({ sessionId: 'a' });
        state.scrollToTop(term);
        expect(term.scrollToTop).toHaveBeenCalled();
        expect(state.autoFollow).toBe(false);
        state.scrollToBottom(term);
        expect(term.scrollToBottom).toHaveBeenCalled();
        expect(state.autoFollow).toBe(true);
        state.scrollPages(term, -1);
        expect(term.scrollPages).toHaveBeenCalledWith(-1);
        expect(state.autoFollow).toBe(false);
    });
});

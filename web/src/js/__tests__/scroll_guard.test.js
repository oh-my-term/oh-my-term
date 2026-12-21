import { describe, it, expect } from 'vitest';
import { withProgrammaticScroll } from '../scroll_guard.js';

describe('withProgrammaticScroll', () => {
  it('sets _programmaticScroll true for the duration of fn', () => {
    const state = { _programmaticScroll: false };
    let observed = null;
    withProgrammaticScroll(state, () => {
      observed = state._programmaticScroll;
    });
    expect(observed).toBe(true);
    expect(state._programmaticScroll).toBe(false);
  });

  it('restores guard to previous value on normal return', () => {
    const state = { _programmaticScroll: false };
    withProgrammaticScroll(state, () => {});
    expect(state._programmaticScroll).toBe(false);
  });

  it('restores guard even when fn throws — no wedged state', () => {
    const state = { _programmaticScroll: false };
    expect(() => {
      withProgrammaticScroll(state, () => { throw new Error('term disposed'); });
    }).toThrow('term disposed');
    // Critical: guard MUST be released, else onScroll handler ignores every
    // future user drag and _autoScrollToBottom wedges (user-reported symptom:
    // scrollbar cannot be pulled to bottom until Ctrl+L).
    expect(state._programmaticScroll).toBe(false);
  });

  it('returns fn return value', () => {
    const state = { _programmaticScroll: false };
    const r = withProgrammaticScroll(state, () => 42);
    expect(r).toBe(42);
  });

  it('nests correctly — inner restore preserves outer guard', () => {
    const state = { _programmaticScroll: false };
    let innerObserved = null;
    withProgrammaticScroll(state, () => {
      withProgrammaticScroll(state, () => {
        innerObserved = state._programmaticScroll;
      });
      // Must still be true after inner completes.
      expect(state._programmaticScroll).toBe(true);
    });
    expect(innerObserved).toBe(true);
    expect(state._programmaticScroll).toBe(false);
  });
});

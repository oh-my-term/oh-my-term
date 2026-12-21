// Reentrance-guard helper for programmatic scroll operations.
//
// Callers set `state._programmaticScroll = true` around xterm.js scroll
// methods so the onScroll handler (which updates _autoScrollToBottom) can
// ignore those synthetic events. Without a finally, a thrown call — e.g.
// scrollLines() on a disposed term — leaves the guard wedged at true. The
// handler then ignores every user drag forever, and auto-scroll gets stuck
// in whichever state it was in, requiring a full-reset (Ctrl+L → clear) to
// visually recover.
//
// This helper pins the invariant: the guard is always released, even if fn
// throws. The caller's throw is re-raised.
export function withProgrammaticScroll(state, fn) {
  const prev = state._programmaticScroll;
  state._programmaticScroll = true;
  try {
    return fn();
  } finally {
    state._programmaticScroll = prev;
  }
}

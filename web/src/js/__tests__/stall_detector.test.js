import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const src = readFileSync(join(__dirname, '..', 'stall_detector.js'), 'utf-8');

// stall_detector.js is written as a bare module that defines class StallDetector.
// We evaluate it in a Function scope and grab the class from the returned object.
function loadModule() {
  const fn = new Function(`${src}; return { StallDetector };`);
  return fn();
}

describe('StallDetector', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(()  => { vi.useRealTimers(); });

  it('fires onStall after timeoutMs with no bump', () => {
    const { StallDetector } = loadModule();
    const d = new StallDetector({ timeoutMs: 30000 });
    const stalled = vi.fn();
    d.onStall('sid-1', stalled);
    d.arm('sid-1');
    vi.advanceTimersByTime(29999);
    expect(stalled).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(stalled).toHaveBeenCalledTimes(1);
  });

  it('bump resets the timer', () => {
    const { StallDetector } = loadModule();
    const d = new StallDetector({ timeoutMs: 30000 });
    const stalled = vi.fn();
    d.onStall('sid-1', stalled);
    d.arm('sid-1');
    vi.advanceTimersByTime(29000);
    d.bump('sid-1');
    vi.advanceTimersByTime(29000);
    expect(stalled).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1000);
    expect(stalled).toHaveBeenCalledTimes(1);
  });

  it('disarm stops firing', () => {
    const { StallDetector } = loadModule();
    const d = new StallDetector({ timeoutMs: 30000 });
    const stalled = vi.fn();
    d.onStall('sid-1', stalled);
    d.arm('sid-1');
    d.disarm('sid-1');
    vi.advanceTimersByTime(60000);
    expect(stalled).not.toHaveBeenCalled();
  });

  it('is fully independent of any server-reported state', () => {
    // This test encodes the security invariant: the detector API MUST NOT
    // accept a "server says we are connected" signal. If someone later adds
    // such an input, this test breaks — which is the design intent.
    const { StallDetector } = loadModule();
    const d = new StallDetector({ timeoutMs: 30000 });
    // Only four public methods — no method that takes a server status.
    const methods = ['arm', 'bump', 'disarm', 'onStall'];
    for (const m of methods) expect(typeof d[m]).toBe('function');
    // Assert the prototype has NOTHING called 'markServerConnected' or similar.
    for (const name of Object.getOwnPropertyNames(Object.getPrototypeOf(d))) {
      expect(name).not.toMatch(/server|connected|online|status/i);
    }
  });

  it('two sessions are independent', () => {
    const { StallDetector } = loadModule();
    const d = new StallDetector({ timeoutMs: 30000 });
    const a = vi.fn(), b = vi.fn();
    d.onStall('s-a', a);
    d.onStall('s-b', b);
    d.arm('s-a');
    d.arm('s-b');
    vi.advanceTimersByTime(20000);
    d.bump('s-a');
    vi.advanceTimersByTime(15000); // s-b total = 35s (fires), s-a total = 15s since bump
    expect(b).toHaveBeenCalledTimes(1);
    expect(a).not.toHaveBeenCalled();
  });
});

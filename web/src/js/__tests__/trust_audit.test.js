// Unit tests for the browser-side trust-event audit breadcrumb posting.
//
// When the user commits to a trust decision (identity trust code verified,
// rotation code typed, initial-connect skip accepted, or post-hoc upgrade to
// verified), e2e.js fires a POST to /api/v1/devices/self/trust-event so the
// server can surface trust activity on an admin dashboard. Local
// known_hosts remains the source of truth — the POST is STRICTLY
// fire-and-forget and MUST NOT block UX or gate the actual trust
// persistence.
//
// This test file pins four contracts on the e2e.js `_postTrustEvent`
// helper:
//   1. Valid inputs POST to the documented URL with the right JSON body
//      (event + fingerprint + device_id + client_ts).
//   2. A fetch() rejection does not throw up the stack.
//   3. Missing/empty args short-circuit WITHOUT calling fetch (no
//      accidental empty-body logging).
//   4. The helper never awaits the response — it returns synchronously so
//      the caller's trust-flip UX is not tied to network latency.
import { describe, it, expect, beforeEach, beforeAll, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const e2eSource = readSource('js/e2e.js');

// e2e.js is a fragment (class methods, no `class Foo { ... }` wrapper — it
// gets stitched into TerminalApp by `make assemble`). Wrap it the same way
// the existing unit tests do to get a testable instance.
let app;

beforeAll(() => {
  // At runtime e2e.js is stitched into TerminalApp which provides _fetch;
  // here we stub _fetch to delegate to global fetch so the existing spy
  // continues to observe the request (prefix + credentials logic lives in
  // _fetch on TerminalApp, covered by separate tests).
  const src = `
    class E2EApp {
      constructor() {}
      _fetch(path, opts = {}) {
        opts.credentials = opts.credentials || 'same-origin';
        return fetch(path, opts);
      }
      ${e2eSource}
    }
    return new E2EApp();
  `;
  app = new Function(src)();
});

beforeEach(() => {
  // Fresh fetch spy for each test — prevents leakage of call counts /
  // resolved values between tests.
  globalThis.fetch = vi.fn().mockResolvedValue({ ok: true, status: 200 });
});

describe('_postTrustEvent — happy path', () => {
  it('POSTs JSON body with event + fingerprint + device_id + client_ts', () => {
    const before = Date.now();
    app._postTrustEvent(
      'dev-1',
      'bootstrap',
      'ed25519:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
    );
    expect(globalThis.fetch).toHaveBeenCalledTimes(1);
    const [url, init] = globalThis.fetch.mock.calls[0];
    expect(url).toBe('/api/v1/devices/self/trust-event');
    expect(init.method).toBe('POST');
    expect(init.credentials).toBe('same-origin');
    expect(init.headers['content-type']).toBe('application/json');
    const body = JSON.parse(init.body);
    expect(body.device_id).toBe('dev-1');
    expect(body.event).toBe('bootstrap');
    expect(body.fingerprint).toBe(
      'ed25519:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
    );
    // client_ts is a well-formed ISO-8601 UTC string roughly "now".
    expect(typeof body.client_ts).toBe('string');
    expect(body.client_ts).toMatch(/^\d{4}-\d{2}-\d{2}T.*Z$/);
    expect(new Date(body.client_ts).getTime()).toBeGreaterThanOrEqual(before - 1000);
  });

  it('fires for all four documented events (bootstrap/skipped/rotation/upgrade_to_verified)', () => {
    const fp = 'ed25519:' + 'a'.repeat(64);
    for (const ev of ['bootstrap', 'skipped', 'rotation', 'upgrade_to_verified']) {
      app._postTrustEvent('dev-x', ev, fp);
    }
    expect(globalThis.fetch).toHaveBeenCalledTimes(4);
    const events = globalThis.fetch.mock.calls.map(
      ([, init]) => JSON.parse(init.body).event,
    );
    expect(events).toEqual(['bootstrap', 'skipped', 'rotation', 'upgrade_to_verified']);
  });
});

describe('_postTrustEvent — fire-and-forget resilience', () => {
  it('swallows fetch rejection (no thrown promise)', () => {
    globalThis.fetch = vi.fn().mockRejectedValue(new Error('boom'));
    // Must NOT throw. The helper returns undefined synchronously.
    expect(() =>
      app._postTrustEvent(
        'dev-1',
        'skipped',
        'ed25519:' + 'b'.repeat(64),
      ),
    ).not.toThrow();
    expect(globalThis.fetch).toHaveBeenCalledTimes(1);
  });

  it('swallows synchronous throw from fetch() (defensive)', () => {
    globalThis.fetch = vi.fn().mockImplementation(() => {
      throw new Error('synchronous boom');
    });
    expect(() =>
      app._postTrustEvent(
        'dev-1',
        'bootstrap',
        'ed25519:' + 'c'.repeat(64),
      ),
    ).not.toThrow();
  });

  it('returns synchronously (does NOT await the response)', () => {
    let resolveFetch;
    globalThis.fetch = vi.fn().mockImplementation(
      () => new Promise((res) => { resolveFetch = res; }),
    );
    // If the helper awaited, this call would hang. We rely on it returning
    // before resolveFetch() is invoked.
    const ret = app._postTrustEvent(
      'dev-1',
      'rotation',
      'ed25519:' + 'd'.repeat(64),
    );
    expect(ret).toBeUndefined();
    // Clean up the dangling promise so vitest doesn't complain about
    // unresolved state between tests.
    resolveFetch({ ok: true });
  });
});

describe('_postTrustEvent — input guards', () => {
  it('does NOT call fetch when device_id is empty', () => {
    app._postTrustEvent('', 'bootstrap', 'ed25519:' + 'a'.repeat(64));
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('does NOT call fetch when event is empty', () => {
    app._postTrustEvent('dev-1', '', 'ed25519:' + 'a'.repeat(64));
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('does NOT call fetch when fingerprint is empty', () => {
    app._postTrustEvent('dev-1', 'bootstrap', '');
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('does NOT call fetch when fetch global is absent (SSR / non-browser)', () => {
    const prev = globalThis.fetch;
    // Replace with non-function so the helper's `typeof fetch !== 'function'`
    // guard trips. Setting to undefined also works but vitest tracks the
    // reassignment cleanly this way.
    globalThis.fetch = undefined;
    expect(() =>
      app._postTrustEvent('dev-1', 'bootstrap', 'ed25519:' + 'a'.repeat(64)),
    ).not.toThrow();
    globalThis.fetch = prev;
  });
});

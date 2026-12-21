import { describe, test, expect, beforeAll, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';


let extractedBody;
beforeAll(() => {
    const src = readSource('js/app.js');
    const start = src.indexOf('// __TEST_EXPORT_BEGIN _warnLegacyKnownHosts');
    const end   = src.indexOf('// __TEST_EXPORT_END _warnLegacyKnownHosts');
    if (start < 0 || end < 0) throw new Error('sentinels missing in app.js');
    const methodSlice = src.slice(start, end);
    // Convert the method definition into a standalone function expression
    // so `new Function` can parse it. The slice starts with the sentinel
    // comment line; strip that, then rewrite `_warnLegacyKnownHosts()` →
    // `function __fn()`.
    const stripped = methodSlice.replace(/^\/\/ __TEST_EXPORT_BEGIN[^\n]*\n/, '');
    const asFn = stripped.replace(
        /_warnLegacyKnownHosts\s*\(\s*\)\s*\{/,
        'function __fn() {',
    );
    extractedBody = asFn + '; return __fn;';
});

function makeStore(initial = {}) {
    const m = new Map(Object.entries(initial).map(([k, v]) => [k, JSON.stringify(v)]));
    return {
        getItem: (k) => (m.has(k) ? m.get(k) : null),
        setItem: (k, v) => { m.set(k, String(v)); },
        removeItem: (k) => m.delete(k),
        clear: () => m.clear(),
    };
}

function runWithHosts(hostsObj) {
    globalThis.localStorage = makeStore({ omt_known_hosts: hostsObj });
    const fn = new Function(extractedBody)();
    const spyCalls = [];
    const ctx = { _showBanner: (msg, lvl) => spyCalls.push({ msg, lvl }) };
    const n = fn.call(ctx);
    return { n, spyCalls };
}

describe('_warnLegacyKnownHosts', () => {
    beforeEach(() => { globalThis.localStorage = makeStore(); });

    test('returns 0 and does not call banner when all entries are pinned', () => {
        const { n, spyCalls } = runWithHosts({
            dev1: { fingerprint: 'fp1', pubkey_raw_b64: 'AAAA' },
            dev2: { fingerprint: 'fp2', pubkey_raw_b64: 'BBBB' },
        });
        expect(n).toBe(0);
        expect(spyCalls).toHaveLength(0);
    });

    test('counts and warns for entries missing pubkey_raw_b64', () => {
        const { n, spyCalls } = runWithHosts({
            dev1: { fingerprint: 'fp1', pubkey_raw_b64: null },
            dev2: { fingerprint: 'fp2', pubkey_raw_b64: 'BBBB' },
            dev3: { fingerprint: 'fp3' },  // field absent
        });
        expect(n).toBe(2);
        expect(spyCalls).toHaveLength(1);
        expect(spyCalls[0].msg).toMatch(/2 trusted device\(s\) need re-pairing/);
        expect(spyCalls[0].lvl).toBe('warning');
    });

    test('returns 0 on malformed JSON', () => {
        globalThis.localStorage = makeStore();
        globalThis.localStorage.setItem('omt_known_hosts', '{not-json}');
        const fn = new Function(extractedBody)();
        const spyCalls = [];
        const n = fn.call({ _showBanner: (msg, lvl) => spyCalls.push({ msg, lvl }) });
        expect(n).toBe(0);
        expect(spyCalls).toHaveLength(0);
    });
});

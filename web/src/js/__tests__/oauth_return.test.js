// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { consumeOauthReturnHash } from '../shell_bridge.js';

// Minimal `window` with the location/history surface consumeOauthReturnHash
// touches. Drives hash/replaceState via a stub object so the test is
// independent of jsdom URL semantics.
function fakeWin({ hash = '', pathname = '/terminal.html', search = '' } = {}) {
    const replaced = [];
    const href = `http://omt-web.localhost${pathname}${search}${hash}`;
    return {
        location: { href, pathname, search, hash },
        history: {
            replaceState(_state, _title, url) {
                replaced.push(url);
            },
        },
        _replaced: replaced,
    };
}

describe('consumeOauthReturnHash', () => {
    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('returns null when there is no hash', () => {
        const win = fakeWin({ hash: '' });
        expect(consumeOauthReturnHash(win)).toBeNull();
        expect(win._replaced).toHaveLength(0);
    });

    it('returns null for an unrelated fragment and leaves it intact', () => {
        const win = fakeWin({ hash: '#sessions' });
        expect(consumeOauthReturnHash(win)).toBeNull();
        expect(win._replaced).toHaveLength(0);
    });

    it('extracts a native callback code and clears the fragment', () => {
        const state = 'a'.repeat(64);
        const win = fakeWin({ hash: `#oauth_code=provider-code&oauth_state=${state}&oauth_provider=github&oauth_purpose=login` });
        const result = consumeOauthReturnHash(win);
        expect(result).toEqual({ code: 'provider-code', state, provider: 'github', purpose: 'login' });
        expect(win._replaced).toEqual(['/terminal.html']);
        expect(win._replaced[0]).not.toContain('#');
        expect(win._replaced[0]).not.toContain('provider-code');
    });

    it('extracts the error message from the failure fragment', () => {
        const win = fakeWin({ hash: '#code=github_not_linked&message=GitHub+account+not+linked' });
        const result = consumeOauthReturnHash(win);
        // URLSearchParams decodes '+' as a space in form values.
        expect(result).toEqual({ error: 'GitHub account not linked' });
        expect(win._replaced).toEqual(['/terminal.html']);
    });

    it('falls back to the code when no message is present', () => {
        const win = fakeWin({ hash: '#code=oauth_error' });
        expect(consumeOauthReturnHash(win)).toEqual({ error: 'oauth_error' });
    });

    it('preserves an existing query string when clearing the fragment', () => {
        const state = 'b'.repeat(64);
        const win = fakeWin({ pathname: '/terminal.html', search: '?cdp=1', hash: `#oauth_code=abc&oauth_state=${state}&oauth_provider=github&oauth_purpose=link` });
        consumeOauthReturnHash(win);
        expect(win._replaced).toEqual(['/terminal.html?cdp=1']);
    });

    it('still returns the callback if replaceState throws', () => {
        const state = 'c'.repeat(64);
        const win = fakeWin({ hash: `#oauth_code=abc&oauth_state=${state}&oauth_provider=github&oauth_purpose=login` });
        win.history.replaceState = () => {
            throw new Error('cross-origin');
        };
        expect(consumeOauthReturnHash(win)).toEqual({ code: 'abc', state, provider: 'github', purpose: 'login' });
    });

    it('rejects legacy JWT fragments', () => {
        const win = fakeWin({ hash: '#token=attacker.jwt' });
        expect(consumeOauthReturnHash(win)).toBeNull();
        expect(win._replaced).toHaveLength(0);
    });
});

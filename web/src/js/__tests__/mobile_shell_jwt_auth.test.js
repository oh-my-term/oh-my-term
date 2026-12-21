import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const client = fragmentClass(readSource('js/app.js')).prototype;

describe('mobile shell JWT auth wiring', () => {
    let app;
    let localStorageMock;
    let fetchMock;

    beforeEach(() => {
        app = Object.assign(Object.create(client), {
            _hasTauriHost: true, _shellMode: true, _localAssets: true,
            _shellInfo: { mobile_shell: true, local_assets: true, ws_proxy_available: true },
            _serverUrl: 'https://example.test',
            showTerminal() {
                this.terminalShown = true;
                document.getElementById('loginView').style.display = 'none';
            },
            testAuth: vi.fn(async () => true),
            _finishMobileProfileLogin: async () => false,
        });
        localStorageMock = {
            setItem: vi.fn(),
            getItem: vi.fn(() => 'https://example.test'),
        };
        fetchMock = vi.fn(async () => ({ ok: true }));
        vi.stubGlobal('localStorage', localStorageMock);
        vi.stubGlobal('fetch', fetchMock);
    });

    afterEach(() => vi.unstubAllGlobals());

    it('treats versioned Android shell mode as native JWT auth capable', () => {
        expect(app._usesNativeJwtAuth()).toBe(true);
    });

    it('stores JWT tokens from login responses for Android shell mode', () => {
        app._storeToken({ token: 'jwt-shell-token' });

        expect(app._jwtToken).toBe('jwt-shell-token');
        expect(localStorageMock.setItem).toHaveBeenCalledWith('omt_jwt_token', 'jwt-shell-token');
    });

    it('sends websocket JWT subprotocols for Android shell mode', () => {
        app._jwtToken = 'jwt-shell-token';

        // Issue #182: the credential-free "omt" sentinel is offered first so
        // a newer omts settles on it instead of echoing the JWT back; JWT
        // extraction on the server is prefix-based, so position is safe.
        expect(app._wsProtocols()).toEqual(['omt', 'jwt-bearer.jwt-shell-token']);
    });

    it.each([
        { 'X-Test': '1' },
        new Headers({ 'X-Test': '1' }),
        [['X-Test', '1']],
    ].map(headers => [headers]))('attaches JWT without contaminating reusable request headers', async headers => {
        app._jwtToken = 'jwt-shell-token';
        const opts = { headers };
        await app._fetch('/api/v1/terminal/sessions', opts);
        const [url, sent] = fetchMock.mock.calls[0];
        expect(url).toBe('https://example.test/api/v1/terminal/sessions');
        const actual = new Headers(sent.headers);
        expect(actual.get('x-test')).toBe('1');
        expect(actual.get('authorization')).toBe('Bearer jwt-shell-token');
        expect(sent.redirect).toBe('error');
        expect(new Headers(headers).has('authorization')).toBe(false);
        expect(opts).toEqual({ headers });

        app._jwtToken = null;
        await app._fetch('/api/v1/terminal/sessions', opts);
        expect(new Headers(fetchMock.mock.calls[1][1].headers).has('authorization')).toBe(false);
    });

    it('stays on bundled assets after native JWT login succeeds', async () => {
        const loginView = { style: {} };
        vi.stubGlobal('document', {
            getElementById: vi.fn((id) => id === 'loginView' ? loginView : null),
        });

        await app._loginSuccess();

        expect(app._cryptoReady).toBe(true);
        expect(loginView.style.display).toBe('none');
        expect(app.terminalShown).toBe(true);
    });
});

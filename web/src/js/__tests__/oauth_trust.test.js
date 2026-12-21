import { describe, expect, it } from 'vitest';

import {
    oauthTrustFingerprint,
    requiresOAuthTrustConfirmation,
    validateOAuthAuthorizeUrl,
} from '../oauth_trust.js';

const EXPECTED = {
    providerId: 'github-main',
    providerType: 'github',
    state: 'a'.repeat(64),
    callbackUrl: 'https://app.example.test/omt/oauth-callback/browser/github-main',
};

function githubUrl(overrides = {}) {
    const values = {
        client_id: 'client-123',
        response_type: 'code',
        redirect_uri: EXPECTED.callbackUrl,
        scope: 'read:user',
        state: EXPECTED.state,
        ...overrides,
    };
    const url = new URL('https://github.com/login/oauth/authorize');
    Object.entries(values).forEach(([key, value]) => url.searchParams.set(key, value));
    return url.toString();
}

describe('OAuth navigation trust boundary', () => {
    it('accepts a known provider only at its exact official endpoint', () => {
        const descriptor = validateOAuthAuthorizeUrl(githubUrl(), EXPECTED);
        expect(descriptor.authorizationOrigin).toBe('https://github.com');
        expect(descriptor.authorizationPath).toBe('/login/oauth/authorize');
        expect(descriptor.clientId).toBe('client-123');
        expect(descriptor.scopes).toEqual(['read:user']);
    });

    it.each([
        'https://github.com.evil.test/login/oauth/authorize',
        'https://github.com@evil.test/login/oauth/authorize',
        'http://github.com/login/oauth/authorize',
        'javascript:alert(1)',
    ])('rejects a forged GitHub endpoint: %s', (endpoint) => {
        const url = new URL(githubUrl());
        const forged = endpoint.startsWith('javascript:')
            ? endpoint
            : endpoint + url.search;
        expect(() => validateOAuthAuthorizeUrl(forged, EXPECTED)).toThrow();
    });

    // Issue #182: an unknown provider_type used to skip the endpoint allowlist
    // entirely — a compromised omts could hand the OAuth popup (or the Android
    // main webview) any https origin. It must fail closed now.
    it.each([
        'pentest-evil',
        'custom',
        '',
        null,
    ])('rejects an unknown provider type: %s', (providerType) => {
        const url = new URL('https://attacker.example/auth');
        url.searchParams.set('client_id', 'x');
        url.searchParams.set('response_type', 'code');
        url.searchParams.set('redirect_uri', EXPECTED.callbackUrl);
        url.searchParams.set('scope', 'read');
        url.searchParams.set('state', EXPECTED.state);
        expect(() => validateOAuthAuthorizeUrl(
            url.toString(),
            { ...EXPECTED, providerType },
        )).toThrow(/unknown OAuth provider type/i);
    });

    it('rejects callback, state, response type, and duplicate critical parameter changes', () => {
        expect(() => validateOAuthAuthorizeUrl(
            githubUrl({ redirect_uri: 'https://evil.test/callback' }),
            EXPECTED,
        )).toThrow(/callback/i);
        expect(() => validateOAuthAuthorizeUrl(
            githubUrl({ state: 'b'.repeat(64) }),
            EXPECTED,
        )).toThrow(/state/i);
        expect(() => validateOAuthAuthorizeUrl(
            githubUrl({ response_type: 'token' }),
            EXPECTED,
        )).toThrow(/response_type/i);

        const duplicate = githubUrl() + '&redirect_uri='
            + encodeURIComponent('https://evil.test/callback');
        expect(() => validateOAuthAuthorizeUrl(duplicate, EXPECTED)).toThrow(/duplicate/i);
    });

    // Issue #182: this file previously asserted that an unknown provider type
    // (e.g. a future "oidc") is allowed at ANY https endpoint and only goes
    // through the in-page TOFU confirmation. The endpoint-auth PoC showed a
    // compromised omts can abuse exactly that branch to aim the OAuth popup
    // (or the Android main webview) at an attacker origin — the user has just
    // clicked "sign in with X" and reliably approves the confirm. omts has no
    // provider implementation for such types today (resolve() rejects them),
    // so nothing working depends on the old behavior. Unknown provider types
    // now fail closed; reintroducing custom providers requires a native
    // (sensitive-confirm) trust gate, not this in-page TOFU.
    it('rejects a custom HTTPS provider endpoint even though it looks well-formed', () => {
        const callbackUrl = 'https://app.example.test/omt/oauth-callback/browser/custom';
        const state = 'c'.repeat(64);
        const url = new URL('https://login.corp.example/oauth2/authorize');
        url.searchParams.set('client_id', 'corp-client');
        url.searchParams.set('response_type', 'code');
        url.searchParams.set('redirect_uri', callbackUrl);
        url.searchParams.set('scope', 'openid profile');
        url.searchParams.set('state', state);

        expect(() => validateOAuthAuthorizeUrl(url.toString(), {
            providerId: 'custom',
            providerType: 'oidc',
            state,
            callbackUrl,
        })).toThrow(/unknown OAuth provider type/i);
    });

    it('pins stable security properties and asks again after client or scope changes', () => {
        const current = validateOAuthAuthorizeUrl(githubUrl(), EXPECTED);
        const stored = oauthTrustFingerprint(current);
        expect(requiresOAuthTrustConfirmation(stored, current)).toBe(false);

        const changedClient = validateOAuthAuthorizeUrl(
            githubUrl({ client_id: 'different-client' }),
            EXPECTED,
        );
        expect(requiresOAuthTrustConfirmation(stored, changedClient)).toBe(true);

        const expandedScope = validateOAuthAuthorizeUrl(
            githubUrl({ scope: 'read:user user:email' }),
            EXPECTED,
        );
        expect(requiresOAuthTrustConfirmation(stored, expandedScope)).toBe(true);
    });
});

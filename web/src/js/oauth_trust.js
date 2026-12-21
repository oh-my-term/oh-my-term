const KNOWN_AUTHORIZATION_ENDPOINTS = Object.freeze({
    feishu: ['https://accounts.feishu.cn/open-apis/authen/v1/authorize'],
    github: ['https://github.com/login/oauth/authorize'],
    google: ['https://accounts.google.com/o/oauth2/v2/auth'],
    // Must stay in sync with DingTalkProvider::authorize_url in
    // crates/omts/src/oauth.rs — a provider type this table does not know
    // fails closed (issue #182).
    dingtalk: ['https://login.dingtalk.com/oauth2/auth'],
});

const CRITICAL_PARAMS = Object.freeze([
    'client_id',
    'redirect_uri',
    'response_type',
    'scope',
    'state',
]);

const TRANSIENT_PARAMS = new Set([
    'state',
    'nonce',
    'code_challenge',
    'code_challenge_method',
]);

function requireSingleParam(url, name) {
    const values = url.searchParams.getAll(name);
    if (values.length !== 1) {
        throw new Error(values.length > 1
            ? `duplicate OAuth parameter: ${name}`
            : `missing OAuth parameter: ${name}`);
    }
    return values[0];
}

function normalizedHttpsUrl(raw, label) {
    let parsed;
    try {
        parsed = new URL(String(raw || ''));
    } catch (_) {
        throw new Error(`invalid ${label}`);
    }
    if (parsed.protocol !== 'https:') throw new Error(`${label} must use HTTPS`);
    if (parsed.username || parsed.password) throw new Error(`${label} must not contain credentials`);
    if (parsed.hash) throw new Error(`${label} must not contain a fragment`);
    return parsed;
}

function normalizedScopes(raw) {
    return [...new Set(String(raw || '').split(/\s+/).filter(Boolean))].sort();
}

function stableExtraParams(url) {
    const extras = [];
    for (const [name, value] of url.searchParams.entries()) {
        if (CRITICAL_PARAMS.includes(name) || TRANSIENT_PARAMS.has(name)) continue;
        extras.push([name, value]);
    }
    extras.sort(([ak, av], [bk, bv]) => ak.localeCompare(bk) || av.localeCompare(bv));
    return extras;
}

export function validateOAuthAuthorizeUrl(rawUrl, expected) {
    const authorize = normalizedHttpsUrl(rawUrl, 'OAuth authorization URL');
    const callback = normalizedHttpsUrl(expected.callbackUrl, 'OAuth callback URL');

    for (const name of CRITICAL_PARAMS) requireSingleParam(authorize, name);

    const providerType = String(expected.providerType || '').toLowerCase();
    const endpoint = authorize.origin + authorize.pathname;
    const knownEndpoints = KNOWN_AUTHORIZATION_ENDPOINTS[providerType] || null;
    // Issue #182: an unknown provider_type used to skip the endpoint check
    // entirely, which let a compromised omts point the OAuth popup (or, on
    // Android, the main webview) at any https origin it liked. Fail closed:
    // a provider type this omta does not know is rejected — new IdP types
    // ship with a new omta release that adds them to the table.
    if (!knownEndpoints) {
        throw new Error(`unknown OAuth provider type: ${providerType || '(empty)'}`);
    }
    if (!knownEndpoints.includes(endpoint)) {
        throw new Error(`unexpected ${providerType} authorization endpoint`);
    }

    const state = requireSingleParam(authorize, 'state');
    if (state !== expected.state) throw new Error('OAuth state mismatch');

    const redirectUri = requireSingleParam(authorize, 'redirect_uri');
    if (new URL(redirectUri).toString() !== callback.toString()) {
        throw new Error('OAuth callback URL mismatch');
    }

    const responseType = requireSingleParam(authorize, 'response_type');
    if (responseType !== 'code') throw new Error('OAuth response_type must be code');

    const clientId = requireSingleParam(authorize, 'client_id').trim();
    if (!clientId) throw new Error('OAuth client_id must not be empty');

    return {
        providerId: String(expected.providerId || ''),
        providerType,
        authorizationOrigin: authorize.origin,
        authorizationHost: authorize.hostname,
        authorizationPath: authorize.pathname,
        clientId,
        redirectUri: callback.toString(),
        responseType,
        scopes: normalizedScopes(requireSingleParam(authorize, 'scope')),
        extraParams: stableExtraParams(authorize),
        knownProvider: !!knownEndpoints,
        authorizeUrl: authorize.toString(),
    };
}

export function oauthTrustFingerprint(descriptor) {
    return {
        providerId: descriptor.providerId,
        providerType: descriptor.providerType,
        authorizationOrigin: descriptor.authorizationOrigin,
        authorizationPath: descriptor.authorizationPath,
        clientId: descriptor.clientId,
        redirectUri: descriptor.redirectUri,
        responseType: descriptor.responseType,
        scopes: [...descriptor.scopes].sort(),
        extraParams: [...descriptor.extraParams],
    };
}

export function requiresOAuthTrustConfirmation(stored, descriptor) {
    if (!stored || typeof stored !== 'object') return true;
    const current = oauthTrustFingerprint(descriptor);
    for (const field of [
        'providerId',
        'providerType',
        'authorizationOrigin',
        'authorizationPath',
        'clientId',
        'redirectUri',
        'responseType',
    ]) {
        if (stored[field] !== current[field]) return true;
    }

    if (JSON.stringify(stored.scopes || []) !== JSON.stringify(current.scopes)) return true;
    return JSON.stringify(stored.extraParams || []) !== JSON.stringify(current.extraParams);
}

export function oauthTrustStorageKey(serverBaseUrl, providerId) {
    return `omt_oauth_trust:${String(serverBaseUrl || '').replace(/\/+$/, '')}:${providerId}`;
}

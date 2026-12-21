import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const callbackHtml = readSource('oauth-callback.html');
const appSource = readSource('js/app.js');

describe('trusted static OAuth callback contract', () => {
    it('is browser-only and never forwards credentials or codes to Tauri', () => {
        expect(callbackHtml).toContain('/api/v1/auth/oauth/exchange');
        expect(callbackHtml).not.toContain("sessionStorage.setItem('omt_oauth_jwt_token'");
        expect(callbackHtml).toContain("sessionStorage.removeItem('omt_oauth_jwt_token'");
        expect(callbackHtml).toContain("location.replace(basePath + '/')");
        expect(callbackHtml).not.toContain('tauri.localhost');
        expect(callbackHtml).not.toContain('__auth_done');
        expect(callbackHtml).not.toContain('innerHTML');
        expect(callbackHtml).not.toMatch(/[?&]token=/);
    });

    it('accepts the DingTalk authCode parameter as an alias for code', () => {
        expect(callbackHtml).toContain("params.get('code') || params.get('authCode')");
    });

    it('hops to the shell callback scheme on poll success (auto-return)', () => {
        // omtn's consent surface (ASWebAuthenticationSession on iOS,
        // manifest intent-filter on Android) collapses on this navigation;
        // the scheme must stay in lockstep with omtn-android's
        // OAUTH_CALLBACK_SCHEME ("omt-oauth"), pinned by the release repo's
        // shell platform contract test.
        expect(callbackHtml).toContain("'omt-oauth://done?state='");
        // Mobile UA gate: desktop browsers must not fire the scheme hop.
        expect(callbackHtml).toMatch(/iPhone\|iPad\|iPod\|Android/);
        // State is validated as 64-hex before it is ever echoed out.
        expect(callbackHtml).toMatch(/encodeURIComponent\(state\)/);
    });

    it('does not use legacy omts navigation routes from the terminal UI', () => {
        expect(appSource).not.toContain("'/login/oauth/");
        expect(appSource).not.toContain("'/settings/oauth/link/");
        expect(appSource).toContain("'/api/v1/auth/oauth/init'");
        expect(appSource).toContain("'/api/v1/user/oauth-links/init'");
    });
});

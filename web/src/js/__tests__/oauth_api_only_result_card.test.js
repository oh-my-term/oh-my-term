import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const callbackHtml = readSource('oauth-callback.html');
const appSource = readSource('js/app.js');

// API-only deployments (no the UI behind the server) 302 `/` to the
// marketing site. The callback page's notice navigations
// (`/?oauth_notice=...`) therefore landed the user on ohmyterm.com and the
// actual result (e.g. "link this provider in settings first") was lost —
// 2026-11-14 sg field report. Contract: with NO flow nonce (system-browser
// / foreign browser = no SPA to return to) the result renders on the card.
describe('oauth callback page: API-only instance result cards', () => {
    it('renders results on the card when no SPA flow nonce exists', () => {
        expect(callbackHtml).toContain('function finishOnCard');
        // The three notice branches keep their SPA navigation ONLY for
        // nonce-bearing (SPA-initiated) flows.
        expect(callbackHtml).toMatch(/if \(!lastExchangeNonce\) \{\s*\n\s*finishOnCard/);
        // The withheld-ticket notice ("link via settings") carries guidance
        // the user can act on, in both page languages.
        expect(callbackHtml).toContain('尚未绑定账号');
        expect(callbackHtml).toContain('No linked account');
        expect(callbackHtml).toContain('设置 → 关联账号');
    });

    it('keeps the SPA navigation for nonce-bearing browser flows', () => {
        expect(callbackHtml).toContain("location.replace(basePath + '/?oauth_notice=oauth_link_via_settings&settings=linked')");
        expect(callbackHtml).toContain("location.replace(basePath + '/?oauth_notice=oauth_not_linked')");
        expect(callbackHtml).toContain("location.replace(basePath + '/?oauth_notice=oauth_linked&settings=linked')");
    });

    it('auto-returns to the shell on card results too (same scheme hop)', () => {
        expect(callbackHtml.match(/omt-oauth:\/\/done\?state=/g)?.length).toBeGreaterThanOrEqual(2);
    });
});

// Mobile link flows for feishu/google/github ride the system browser since
// 2026-11-14: the in-WebView consent page cannot wake the native provider
// app (universal links are dead in embedded WKWebViews), which made the
// settings "link provider" action an unclosable dead end on iOS.
describe('app: system-browser link flow', () => {
    it('allows the system-browser target for login AND link purposes', () => {
        expect(appSource).toContain("&& (purpose === 'login' || purpose === 'link')");
    });

    it('dispatches parked link outcomes to the link tail, not the JWT tail', () => {
        expect(appSource).toContain("if (result && result.purpose === 'link')");
        expect(appSource).toContain('await this._applyOAuthLinkResult(result)');
    });

    it('keeps reauth on the in-WebView path', () => {
        // The server rejects system-browser + reauth; the client condition
        // must not mention it.
        expect(appSource).not.toContain("purpose === 'reauth' || purpose === 'link'");
    });
});

// 2026-11-15 sg field reports, second batch:
// (a) the not-linked sign-in must hop back to the shell — omts parks the
//     claimable ticket for the poll channel, so the callback page's card
//     is a notice (hop), not an error (stay);
// (b) the shell stores the polled ticket and shows the sign-in notice;
// (c) showLogin must tear down the settings/help panes (they live INSIDE
//     terminalView) or the next sign-in renders half terminal, half
//     settings.
describe('app: not-linked sign-in closes the loop through the poll', () => {
    it('renders the manual-link card as a notice so the shell hops back', () => {
        expect(callbackHtml).toMatch(/finishOnCard\('notice', ZH \? '尚未绑定账号'/);
        // …while genuine provider failures stay error cards (no hop).
        expect(callbackHtml.match(/finishOnCard\('error'/g)?.length).toBeGreaterThanOrEqual(1);
    });

    it('stores the polled ticket and surfaces the sign-in notice', () => {
        expect(appSource).toContain("result.purpose === 'login_not_linked'");
        expect(appSource).toContain('this._storePendingOAuthLinkTicket(');
        expect(appSource).toContain('this._showOAuthNotLinkedNotice(this._oauthDisplayName(result.provider_id))');
    });
});

describe('app: showLogin tears down in-terminal panes', () => {
    it('hides settingsView/helpView so a later sign-in cannot stack panes', () => {
        expect(appSource).toMatch(/showLogin\(\) \{[\s\S]*?const settingsView = document\.getElementById\('settingsView'\);[\s\S]*?if \(settingsView\) settingsView\.style\.display = 'none';/);
        expect(appSource).toMatch(/if \(helpView\) helpView\.style\.display = 'none';[\s\S]*?this\._settingsActive = false;[\s\S]*?this\._helpActive = false;/);
    });
});

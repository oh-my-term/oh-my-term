import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const indexHtml = readSource('index.html');

function loadBuildRedirectTarget() {
    const match = indexHtml.match(/function buildRedirectTarget\(target, currentHref\) \{[\s\S]*?\n  \}/);
    if (!match) throw new Error('Failed to extract buildRedirectTarget from index.html');
    return new Function(`${match[0]}; return buildRedirectTarget;`)();
}

describe('index redirect query preservation', () => {
    it('preserves oauth return markers while removing the page selector', () => {
        const buildRedirectTarget = loadBuildRedirectTarget();
        const out = buildRedirectTarget(
            'ui/terminal.deadbeef.html',
            'https://example.test/omt/?page=terminal&oauth_notice=github_not_linked&settings=linked#frag',
        );

        expect(out).toBe(
            'ui/terminal.deadbeef.html?oauth_notice=github_not_linked&settings=linked#frag',
        );
    });

    it('keeps arbitrary non-page query params for admin redirects too', () => {
        const buildRedirectTarget = loadBuildRedirectTarget();
        const out = buildRedirectTarget(
            'ui/admin.cafefeed.html',
            'https://example.test/omt/?page=admin&foo=bar&oauth_notice=github_linked',
        );

        expect(out).toBe('ui/admin.cafefeed.html?foo=bar&oauth_notice=github_linked');
    });

    it('omits the query string entirely when only page is present', () => {
        const buildRedirectTarget = loadBuildRedirectTarget();
        const out = buildRedirectTarget(
            'ui/terminal.deadbeef.html',
            'https://example.test/omt/?page=terminal',
        );

        expect(out).toBe('ui/terminal.deadbeef.html');
    });
});

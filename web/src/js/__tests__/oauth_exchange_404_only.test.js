import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const page = readSource('oauth-callback.html');

describe('OAuth code exchange', () => {
    it('never replays the code after an HTTP error or transport failure', () => {
        expect(page.match(/\bpostExchange\(/g)).toHaveLength(2); // definition and single call
        expect(page).toContain('postExchange().catch(() => null)');
        expect(page).toContain('if (!response) { fail(); return; }');
    });

    it('posts only to the callback server, with same-origin credentials', () => {
        expect(page).toContain("fetch(basePath + '/api/v1/auth/oauth/exchange'");
        expect(page).toContain("credentials: 'same-origin'");
        expect(page).not.toContain('postExchange(remoteBase');
    });
});

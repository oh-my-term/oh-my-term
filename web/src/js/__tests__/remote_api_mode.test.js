import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';


let _oauthCallbackBase;

beforeAll(() => {
    const src = readSource('js/app.js');
    const extract = (name) => {
        const start = src.indexOf(`// __TEST_EXPORT_BEGIN ${name}`);
        const end = src.indexOf(`// __TEST_EXPORT_END ${name}`);
        if (start < 0 || end < 0) throw new Error(`sentinel comments missing from app.js: ${name}`);
        return new Function(src.slice(start, end) + `; return ${name};`)();
    };
    _oauthCallbackBase = extract('_oauthCallbackBase');
});

describe('_oauthCallbackBase (callback origin selection)', () => {
    const pageBase = 'https://mirror.example.com';
    const apiBase = 'https://api.example.com/omt-prod';

    it('browser target always uses the page origin, even with a remote API configured', () => {
        expect(_oauthCallbackBase('browser', apiBase, pageBase)).toBe(pageBase);
    });

    it('browser target without a remote API uses the page origin', () => {
        expect(_oauthCallbackBase('browser', '', pageBase)).toBe(pageBase);
    });

    it('desktop/android targets use the remote API base when configured', () => {
        expect(_oauthCallbackBase('desktop', apiBase, pageBase)).toBe(apiBase);
        expect(_oauthCallbackBase('android', apiBase, pageBase)).toBe(apiBase);
    });

    it('desktop/android targets fall back to the page base (same-origin shells)', () => {
        expect(_oauthCallbackBase('desktop', '', pageBase)).toBe(pageBase);
    });

    it('trailing slash on the server URL is stripped', () => {
        expect(_oauthCallbackBase('desktop', 'https://api.example.com/omt-prod/', pageBase))
            .toBe('https://api.example.com/omt-prod');
    });
});

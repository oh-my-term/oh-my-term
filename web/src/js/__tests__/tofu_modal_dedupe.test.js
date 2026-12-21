import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const e2eSource = readSource('js/e2e.js');

const Session = new Function(`
    class Session {
${e2eSource}
    }
    return Session;
`)();

describe('TOFU modal dedupe', () => {
    let dom;
    let app;

    beforeEach(() => {
        dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        Object.defineProperty(globalThis, 'navigator', {
            value: dom.window.navigator,
            configurable: true,
        });
        app = new Session();
        app.t = (key, vars = {}) => {
            if (key === 'tofu_accepting_without_verification') return 'accepting';
            if (key === 'tofu_verifying') return 'verifying';
            if (key === 'tofu_invalid_commit_format') return 'invalid commit';
            if (key === 'tofu_verification_error') return `error:${vars.message || ''}`;
            if (key === 'tofu_skip_rejected') return 'skip rejected';
            if (key.startsWith('tofu_reason_')) return key;
            return key;
        };
        window.__omtTofu = {
            tofuContinueEnabled: ({ action, input, skipAcked }) => {
                if (action === 'commit') return /^[0-9a-f]{16}$/i.test(String(input || ''));
                if (action === 'skip') return !!skipAcked;
                if (action === 'reject') return true;
                return false;
            },
            validateBootstrapCommitInput: (input) => /^[0-9a-f]{16}$/i.test(String(input || ''))
                ? String(input).toLowerCase()
                : null,
            validateBootstrapTrustCodeInput: (input) => /^[0-9A-HJKMNP-TV-Z]{26}$/i.test(String(input || ''))
                ? String(input).toUpperCase()
                : null,
        };
    });

    it('keeps only one tofu-ceremony overlay when repeated prompts race', () => {
        const model = {
            title: 'Trust new device',
            deviceName: 'gpu',
            hostname: '',
            oldFp: null,
            newFp: 'SHA256:test',
            firstSeen: null,
            bootstrap: true,
            skipAllowed: true,
        };
        const ctx = {
            gate: { ok: true, reason: 'bootstrap' },
            ephemeral: { persistent: true },
            onSubmitBootstrapTrustCode: async () => ({ ok: true }),
            onSubmitBootstrapCommit: async () => ({ ok: true }),
            onSubmitSkipVerification: async () => true,
        };

        void app._showTofuModal(model, ctx);
        void app._showTofuModal(model, ctx);

        expect(document.querySelectorAll('[data-dialog="tofu-ceremony"]')).toHaveLength(1);
    });
});

// Rotation ceremony modal (identity-drift re-anchor flow).
//
// The rotation modal must verify through the device's bootstrap fingerprint
// (commit input, identity-code fallback) — the former 8-digit
// challenge-response channel was removed: it required an established E2E
// session with the device, which never exists while a rotated key is being
// verified. These tests pin the modal shape (no skip, Reject safe default,
// Accept gated on the anchor) and the accept/cancel wiring.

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

function rotationModel() {
    return {
        title: 'Device key rotated — verify identity',
        deviceName: 'omts-d1',
        hostname: 'fermi',
        oldFp: 'SHA256:old',
        newFp: 'SHA256:new',
        firstSeen: '2026-09-07T06:18:45.000Z',
        bootstrap: false,
        skipAllowed: false,
        // Mirror of buildTofuPromptModel's rotation gating.
        acceptEnabled(raw) {
            const s = String(raw || '').trim();
            return /^[0-9a-f]{16}$/i.test(s)
                || /^[0-9A-HJKMNP-TV-Z]{26}$/i.test(s.replace(/[\s-]/g, ''));
        },
    };
}

describe('TOFU rotation modal — commit-anchor ceremony', () => {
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
            if (key === 'tofu_verifying') return 'verifying';
            if (key === 'tofu_verification_error') return `error:${vars.message || ''}`;
            return key;
        };
        window.__omtTofu = {};
    });

    function rotationCtx(overrides = {}) {
        return {
            gate: { ok: true, reason: 'ok' },
            ephemeral: { persistent: true },
            onSubmitRotationCommit: async () => true,
            ...overrides,
        };
    }

    function openModal(ctx) {
        const promise = app._showTofuModal(rotationModel(), ctx);
        const overlay = document.querySelector('[data-dialog="tofu-ceremony"]');
        expect(overlay).not.toBeNull();
        return { promise, overlay };
    }

    it('opens in the owner pane without taking focus from another session', async () => {
        const terminal = document.createElement('div');
        const activeInput = document.createElement('input');
        document.body.append(activeInput, terminal);
        activeInput.focus();
        app.currentSessionId = 's1';
        app._splitView = { panes: new Map([['s2', { terminal }]]) };

        const { overlay, promise } = openModal(rotationCtx({ sessionId: 's2' }));
        expect(overlay.parentElement).toBe(terminal);
        expect(document.activeElement).toBe(activeInput);
        overlay.querySelector('#tofuCancelBtn').click();
        await expect(promise).resolves.toBe(false);
        expect(terminal.childElementCount).toBe(0);
        await expect(app._showTofuModal(rotationModel(), rotationCtx({ sessionId: 'detached' })))
            .resolves.toBe(false);
    });

    it('renders the commit anchor and never the 8-digit channels', () => {
        const { overlay } = openModal(rotationCtx());

        // Commit anchor present: instruction detail + commit-shaped input.
        expect(overlay.querySelector('[data-tofu-detail="commit"]')).not.toBeNull();
        const input = overlay.querySelector('#tofuCodeInput');
        expect(input).not.toBeNull();
        expect(input.getAttribute('placeholder')).toBe('0123456789abcdef');

        // 8-digit channels removed.
        expect(overlay.querySelector('#tofuEmittedRow')).toBeNull();
        expect(overlay.querySelector('#tofuEmittedCode')).toBeNull();

        // Rotation has no skip escape hatch and no radio group.
        expect(overlay.querySelector('#tofuSkipBlock')).toBeNull();
        expect(overlay.querySelector('#tofuSkipAck')).toBeNull();
        expect(overlay.querySelector('#tofuRadioGroup')).toBeNull();

        // Risk-explanation copy is rendered, and Reject is a standalone
        // button (safe default), Accept starts disabled.
        expect(overlay.textContent).toContain('tofu_modal_rotation_intro');
        expect(overlay.textContent).toContain('tofu_modal_rotation_risk');
        expect(overlay.querySelector('#tofuCancelBtn')).not.toBeNull();
        expect(overlay.querySelector('#tofuAcceptBtn').disabled).toBe(true);
    });

    it('accept stays disabled until the typed input looks like an anchor', () => {
        const { overlay } = openModal(rotationCtx());
        const input = overlay.querySelector('#tofuCodeInput');
        const acceptBtn = overlay.querySelector('#tofuAcceptBtn');

        input.value = '1234-5678';
        input.dispatchEvent(new window.Event('input'));
        expect(acceptBtn.disabled).toBe(true);

        input.value = 'abcdef0123456789';
        input.dispatchEvent(new window.Event('input'));
        expect(acceptBtn.disabled).toBe(false);
    });

    it('accept with a failing anchor keeps the modal open and shows the failure', async () => {
        let submitted = null;
        const { promise, overlay } = openModal(rotationCtx({
            onSubmitRotationCommit: async (value) => {
                submitted = value;
                return false;
            },
        }));
        const input = overlay.querySelector('#tofuCodeInput');
        input.value = 'abcdef0123456789';
        input.dispatchEvent(new window.Event('input'));
        overlay.querySelector('#tofuAcceptBtn').click();
        await Promise.resolve();
        await new Promise((r) => setTimeout(r, 0));

        expect(submitted).toBe('abcdef0123456789');
        expect(overlay.querySelector('#tofuCodeMsg').textContent).toBe('tofu_verification_failed');
        expect(document.querySelector('[data-dialog="tofu-ceremony"]')).not.toBeNull();
        void promise;
    });

    it('accept with a verified anchor resolves true and removes the overlay', async () => {
        const { promise, overlay } = openModal(rotationCtx());
        const input = overlay.querySelector('#tofuCodeInput');
        input.value = 'abcdef0123456789';
        input.dispatchEvent(new window.Event('input'));
        overlay.querySelector('#tofuAcceptBtn').click();
        await expect(promise).resolves.toBe(true);
        expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeNull();
    });

    it('cancel resolves false (safe default)', async () => {
        const { promise, overlay } = openModal(rotationCtx());
        overlay.querySelector('#tofuCancelBtn').click();
        await expect(promise).resolves.toBe(false);
        expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeNull();
    });
});

describe('rotation 8-digit channel removal — source assertions', () => {
    it('e2e.js no longer sends challenge-response frames', () => {
        expect(e2eSource).not.toContain('TYPE_TOFU_CHALLENGE');
        expect(e2eSource).not.toContain('_sendTofuChallengeToOmtc');
        expect(e2eSource).not.toContain('_runChallengeResponseCeremony');
        expect(e2eSource).not.toContain('onSubmitRotationCode');
    });
});

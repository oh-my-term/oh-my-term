// Unit + regression tests for the E2E failure overlay feature.
// Spec: (archived specs, see git history)

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const bodyHtml = readFileSync(join(__dirname, '..', '..', 'body.html'), 'utf-8');
const stylesCss = readFileSync(join(__dirname, '..', '..', 'styles.css'), 'utf-8');
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const i18nSrc = readFileSync(join(__dirname, '..', 'i18n.js'), 'utf-8');
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function extractMethod(src, signature) {
    // Find the method definition — signature immediately followed by `{` (after
    // optional whitespace). This rules out call sites like `this._hideOverlay();`.
    const escaped = signature.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(escaped + '\\s*\\{');
    const m = re.exec(src);
    if (!m) return null;
    const start = m.index;
    // Body-opening `{` is the last char of the match (the signature may itself
    // contain `{}` from default-arg destructuring, so don't search from start).
    let i = m.index + m[0].length - 1;
    let depth = 0;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

function compileMethod(src, signature) {
    const method = extractMethod(src, signature);
    if (!method) throw new Error(`cannot extract ${signature}`);
    const args = signature.slice(signature.indexOf('(') + 1, signature.lastIndexOf(')'));
    const bodyStart = method.indexOf('{', signature.length - 1);
    const body = method.slice(bodyStart + 1, -1);
    // eslint-disable-next-line no-new-func
    return new Function(args, body);
}

function makeE2EApp() {
    const src = `
        class E2EApp {
            ${e2eSrc}
        }
        return new E2EApp();
    `;
    return new Function(src)();
}

describe('overlay functions — data-mode refactor', () => {
    it('_hideOverlay clears overlay.dataset.mode', () => {
        const body = extractMethod(termSrc, '_hideOverlay()');
        expect(body).not.toBeNull();
        expect(body).toMatch(/(delete\s+[a-zA-Z_$][\w$]*\.dataset\.mode|\.removeAttribute\(\s*['"]data-mode['"]\s*\))/);
    });

    it('overlay copy flows through _setOverlayCopy without direct overlay-label mutations', () => {
        expect(termSrc).not.toMatch(/querySelector\(\s*['"]#disconnectedOverlay span['"]/);
        for (const signature of [
            '_showReconnectPrompt(sessionId)',
            '_showOverlay(message, showClose, sessionId = this.currentSessionId)',
            '_showE2eFailureOverlay(sessionId)',
        ]) {
            const body = extractMethod(termSrc, signature);
            expect(body, `${signature} should exist`).not.toBeNull();
            expect(body, `${signature} should route copy through overlay copy helpers`).toMatch(/(_setOverlayCopy\s*\(|_showOverlayState\s*\()/);
            expect(body, `${signature} should stop mutating .overlay-label directly`).not.toMatch(/querySelector\(\s*['"]\.overlay-label['"]\s*\)/);
        }
    });

    it('does not render a stop-auto-reconnect action in the disconnected overlay', () => {
        expect(bodyHtml).not.toContain('overlayStopAutoBtn');
        expect(stylesCss).not.toContain('#overlayStopAutoBtn');
        expect(termSrc).not.toContain('stopAutoReconnect()');
    });
});

describe('new overlay helpers — behavioural', () => {
    let app, overlay, title, body, advice;
    beforeEach(() => {
        const setOverlayCopy = compileMethod(termSrc, '_setOverlayCopy(copy, overlay)');
        const overlayCopyState = compileMethod(termSrc, '_overlayCopyState(prefix, vars = {})');
        const overlayCopyWithDetail = compileMethod(termSrc, '_overlayCopyWithDetail(prefix, copy, detail)');
        const showE2eFailureOverlay = compileMethod(termSrc, '_showE2eFailureOverlay(sessionId)');
        const showIdentityMissingOverlay = compileMethod(termSrc, '_showIdentityMissingOverlay(sessionId)');
        const hideOverlay = compileMethod(termSrc, '_hideOverlay()');
        const retryE2E = compileMethod(termSrc, 'retryE2E(sid = this.currentSessionId)');
        const closeOverlay = compileMethod(termSrc, 'closeOverlay(sessionId = this.currentSessionId)');

        overlay = {
            style: { display: 'none' },
            dataset: {},
            querySelector(selector) {
                if (selector === '.overlay-title') return title;
                if (selector === '.overlay-body') return body;
                if (selector === '.overlay-advice') return advice;
                return null;
            },
        };
        title = { textContent: '' };
        body = { textContent: '' };
        advice = { textContent: '' };
        globalThis.document = {
            getElementById: (id) => id === 'disconnectedOverlay' ? overlay : null,
        };
        app = {
            currentSessionId: 's1',
            terminals: { s1: {} },
            _detachSession: vi.fn(),
            _attachSession: vi.fn(),
            _resetSessionLoading() {},
            _terminalT(key) {
                const copy = {
                    overlay_e2e_failed: 'E2E handshake failed',
                    overlay_e2e_failed_title: 'E2E handshake failed',
                    overlay_e2e_failed_body: 'The encrypted terminal session could not be established.',
                    overlay_e2e_failed_advice: 'Retry the handshake after checking the browser identity and device state.',
                    overlay_e2e_authorize_required_title: 'Browser authorization required',
                    overlay_e2e_authorize_required_body: 'The target omtc has not authorized this browser key yet.',
                    overlay_e2e_authorize_required_advice: 'Authorize this browser key, then retry.',
                    overlay_identity_missing: 'Generate an identity key in Settings before connecting.',
                    overlay_identity_missing_title: 'Identity key required',
                    overlay_identity_missing_body: 'This browser does not have an E2E identity key available for the terminal session.',
                    overlay_identity_missing_advice: 'Open Settings, create or unlock the identity, then retry the connection.',
                    overlay_e2e_security_warning_title: 'Security warning',
                    overlay_e2e_security_warning_body: 'The browser rejected the encrypted terminal handshake because the device identity could not be verified.',
                    overlay_e2e_security_warning_advice: 'Reload only if you have checked the device logs and trust the target path.',
                };
                return copy[key] || key;
            },
            _setOverlayCopy(copy) {
                return setOverlayCopy.call(this, copy);
            },
            _overlayCopyState(prefix, vars) {
                return overlayCopyState.call(this, prefix, vars);
            },
            _overlayCopyWithDetail(prefix, copy, detail) {
                return overlayCopyWithDetail.call(this, prefix, copy, detail);
            },
            _showE2eFailureOverlay(sessionId) {
                return showE2eFailureOverlay.call(this, sessionId);
            },
            _showIdentityMissingOverlay(sessionId) {
                return showIdentityMissingOverlay.call(this, sessionId);
            },
            _hideOverlay() {
                return hideOverlay.call(this);
            },
            retryE2E(sid) {
                return retryE2E.call(this, sid);
            },
            closeOverlay(sid) {
                return closeOverlay.call(this, sid);
            },
        };
    });

    it('_showE2eFailureOverlay keeps semantic body/advice while appending rejection detail', () => {
        app.terminals.s1.e2eRejectMode = 'e2e-failed-security';
        app.terminals.s1.e2eRejectCopyKey = 'overlay_e2e_security_warning';
        app.terminals.s1.e2eRejectMsg = 'Possible MITM attack';
        app._showE2eFailureOverlay('s1');
        expect(overlay.dataset.mode).toBe('e2e-failed-security');
        expect(title.textContent).toBe('Security warning');
        expect(body.textContent).toContain('The browser rejected the encrypted terminal handshake because the device identity could not be verified.');
        expect(body.textContent).toContain('Possible MITM attack');
        expect(advice.textContent).toBe('Reload only if you have checked the device logs and trust the target path.');
        expect(overlay.style.display).toBe('flex');
    });

    it('_showIdentityMissingOverlay renders structured semantic copy instead of flat legacy text', () => {
        app._showIdentityMissingOverlay('s1');
        expect(overlay.dataset.mode).toBe('identity-missing');
        expect(app.terminals.s1.e2eRejectMode).toBe('identity-missing');
        expect(app.terminals.s1.e2eRejectCopyKey).toBe('overlay_identity_missing');
        expect(title.textContent).toBe('Identity key required');
        expect(body.textContent).toBe('This browser does not have an E2E identity key available for the terminal session.');
        expect(advice.textContent).toBe('Open Settings, create or unlock the identity, then retry the connection.');
    });

    it('_showE2eFailureOverlay keeps authorized_keys overlay copy concise and leaves the pubkey details to the modal', () => {
        app.terminals.s1.e2eRejectMode = 'e2e-failed';
        app.terminals.s1.e2eRejectCopyKey = 'overlay_e2e_authorize_required';
        app.terminals.s1.e2eRejectMsg = 'E2E auth rejected: browser key not in authorized_keys: SHA256:test\n\nAdd this public key to the target omtc authorized_keys, then retry:\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest browser';
        app.terminals.s1.e2eRejectDetails = {
            kind: 'authorized_keys_missing',
            pubkey: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest browser',
        };
        app._showE2eFailureOverlay('s1');
        expect(title.textContent).toBe('Browser authorization required');
        expect(body.textContent).toBe('The target omtc has not authorized this browser key yet.');
        expect(advice.textContent).toBe('Authorize this browser key, then retry.');
        expect(body.textContent).not.toContain('authorized_keys');
        expect(body.textContent).not.toContain('ssh-ed25519');
    });

    it('retryE2E calls _hideOverlay then _detachSession then _attachSession', () => {
        const order = [];
        app._hideOverlay = vi.fn(() => order.push('hide'));
        app._detachSession = vi.fn(() => order.push('detach'));
        app._attachSession = vi.fn(() => order.push('attach'));
        app.retryE2E();
        expect(order).toEqual(['hide', 'detach', 'attach']);
        expect(app._detachSession).toHaveBeenCalledWith('s1');
        expect(app._attachSession).toHaveBeenCalledWith('s1');
    });

});

describe('_e2eReject — refactored signature', () => {
    it('accepts opts = {} with default mode="e2e-failed"', () => {
        const body = extractMethod(e2eSrc, '_e2eReject(sessionId, errorMsg, opts = {})');
        expect(body, '_e2eReject must accept opts parameter').not.toBeNull();
        expect(body).toMatch(/mode\s*=\s*['"]e2e-failed['"]/);
    });

    it('stashes e2eRejectMsg, e2eRejectMode on the entry', () => {
        const body = extractMethod(e2eSrc, '_e2eReject(sessionId, errorMsg, opts = {})');
        expect(body).toMatch(/entry\.e2eRejectMsg\s*=\s*errorMsg/);
        expect(body).toMatch(/entry\.e2eRejectMode\s*=\s*mode/);
    });

    it('renders the failure for the current session or a Split View pane', () => {
        const body = extractMethod(e2eSrc, '_e2eReject(sessionId, errorMsg, opts = {})');
        expect(body).toMatch(/currentSessionId\s*===\s*sessionId[\s\S]*?_showE2eFailureOverlay/);
    });
});

describe('_e2eReject call sites', () => {
    it('D1 (identity key missing) passes mode: "identity-missing"', () => {
        // e2e.js — inside _e2eStartAuth, when !cryptoReady || !pubkeySSH.
        expect(e2eSrc).toMatch(/_e2eReject\(sessionId,\s*['"]E2E: generate identity key in Settings['"],\s*\{[^}]*mode:\s*['"]identity-missing['"]/);
    });

    it('D5 (key_confirm MITM) passes mode: "e2e-failed-security"', () => {
        expect(e2eSrc).toMatch(/_e2eReject\(sessionId,\s*['"]E2E key confirmation failed — possible MITM attack['"],\s*\{[^}]*mode:\s*['"]e2e-failed-security['"]/);
    });

    it('D3 authorized_keys rejection uses a dedicated concise overlay copy key', () => {
        expect(e2eSrc).toMatch(/copyKey:\s*details\.kind\s*===\s*['"]authorized_keys_missing['"]\s*\?\s*['"]overlay_e2e_authorize_required['"]\s*:/);
    });

    it('D3 authorized_keys rejection includes an actionable omtc pubkey hint with the current public key', () => {
        expect(e2eSrc).toMatch(/_e2eAuthRejectedMessage\s*\(/);
        expect(e2eSrc).toMatch(/identityPubkeySsh/);
        const app = makeE2EApp();
        const pubkey = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest browser';
        const msg = app._e2eAuthRejectedMessage(
            'browser key not in authorized_keys: SHA256:test',
            pubkey,
        );
        expect(msg).toContain('Add this public key to the target omtc');
        expect(msg).toContain(pubkey);
    });

    it('D3 signature verification rejection does not tell users to re-add an already-present key', () => {
        const app = makeE2EApp();
        const pubkey = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest browser';
        const msg = app._e2eAuthRejectedMessage(
            'browser signature verification failed',
            pubkey,
        );
        expect(msg).toContain('signature mismatch');
        expect(msg).toContain('outdated omtc');
        expect(msg).toContain(pubkey);
        expect(msg).not.toContain('Add this public key to the target omtc');
    });
});

describe('connectTerminal — re-shows overlay for rejected background sessions', () => {
    it('after setting currentSessionId, checks e2eStatus and calls _showE2eFailureOverlay', () => {
        const body = extractMethod(termSrc, 'connectTerminal(sessionId, options)');
        expect(body).not.toBeNull();
        // Must contain a branch that checks entry.e2eStatus === 'rejected' and calls _showE2eFailureOverlay.
        expect(body).toMatch(/e2eStatus\s*===\s*['"]rejected['"][\s\S]{0,120}_showE2eFailureOverlay/);
    });
});

describe('terminal.js pre-WS identity check routes through overlay', () => {
    it('the browser-storage gate only applies when the native identity bridge is unavailable', () => {
        const openSrc = extractMethod(termSrc, '_openSessionWS(sessionId)');
        expect(openSrc).not.toBeNull();
        expect(openSrc).toMatch(/!this\.cryptoReady/);
        expect(openSrc).toMatch(/!this\._nativeIdentityBridge/);
        expect(openSrc).toMatch(/!this\._nativeIdentityBridge[\s\S]*localStorage\.getItem\('omt_identity'\)/);
        expect(openSrc).toMatch(/this\._showIdentityMissingOverlay\(\s*sessionId\s*\)/);
        // The old term.write red banner path is gone.
        expect(openSrc).not.toMatch(/Generate an identity key in Settings before connecting/);
    });
});

describe('terminal.js async-catch routes through _e2eReject', () => {
    it('the extracted session-crypto startup helper calls _e2eReject with the error message', () => {
        const cryptoSrc = extractMethod(
            termSrc,
            '_startSessionCrypto(sessionId, entry, ws, reconnectAttemptId = null)',
        );
        expect(cryptoSrc).not.toBeNull();
        expect(cryptoSrc).toMatch(/catch\s*\([^)]*\)\s*\{[\s\S]*?_e2eReject\(\s*sessionId\s*,\s*['"]E2E startup failed:/);
        expect(cryptoSrc).not.toMatch(/entry\.e2eStatus\s*=\s*['"]rejected['"]/);
    });
});

describe('terminal.js WS confirmation timer', () => {
    it('does not mark connected or hide the overlay after E2E auth was rejected', () => {
        const openSrc = extractMethod(termSrc, '_openSessionWS(sessionId)');
        expect(openSrc).not.toBeNull();
        const timerIdx = openSrc.indexOf('entry.wsConfirmTimer = setTimeout');
        expect(timerIdx).toBeGreaterThan(-1);
        const timerBody = openSrc.slice(timerIdx, timerIdx + 520);
        expect(timerBody).toMatch(/e2eStatus\s*===\s*['"]rejected['"]/);
        const rejectedIdx = timerBody.search(/e2eStatus\s*===\s*['"]rejected['"]/);
        const hideIdx = timerBody.search(/_hideOverlay\s*\(/);
        const returnIdx = timerBody.indexOf('return', rejectedIdx);
        expect(rejectedIdx).toBeGreaterThan(-1);
        expect(returnIdx).toBeGreaterThan(rejectedIdx);
        expect(returnIdx).toBeLessThan(hideIdx);
        expect(hideIdx).toBeGreaterThan(rejectedIdx);
    });
});

describe('terminal.js automatic WS-confirm message paths', () => {
    it('do not hide the rejection overlay when late terminal/control messages arrive after E2E reject', () => {
        const processSrc = extractMethod(termSrc, '_processTerminalMessage(sessionId, msg, entry)');
        expect(processSrc).not.toBeNull();

        const outputIdx = processSrc.indexOf("if (!entry.wsConfirmed && msg.type === 'output')");
        expect(outputIdx).toBeGreaterThan(-1);
        const outputConfirm = processSrc.slice(outputIdx, outputIdx + 900);
        expect(outputConfirm).toMatch(/e2eStatus\s*===\s*['"]rejected['"]/);
        const outputRejectedIdx = outputConfirm.search(/e2eStatus\s*===\s*['"]rejected['"]/);
        const outputReturnIdx = outputConfirm.indexOf('return', outputRejectedIdx);
        const outputHideIdx = outputConfirm.search(/_hideOverlay\s*\(/);
        expect(outputRejectedIdx).toBeLessThan(outputHideIdx);
        expect(outputReturnIdx).toBeGreaterThan(outputRejectedIdx);
        expect(outputReturnIdx).toBeLessThan(outputHideIdx);

        const snapshotIdx = processSrc.indexOf("} else if (msg.type === 'snapshot_begin')");
        expect(snapshotIdx).toBeGreaterThan(-1);
        // Wide window: the 3b contiguous gate defers the kv=0 BEGIN at the
        // top of the branch (~450 chars) before the overlay guard; the V2
        // delivering-drop + legacy-answer note (gitea#8 M4) add ~700 more.
        const snapshotConfirm = processSrc.slice(snapshotIdx, snapshotIdx + 2600);
        expect(snapshotConfirm).toMatch(/e2eStatus\s*===\s*['"]rejected['"]/);
        const snapshotRejectedIdx = snapshotConfirm.search(/e2eStatus\s*===\s*['"]rejected['"]/);
        const snapshotReturnIdx = snapshotConfirm.indexOf('return', snapshotRejectedIdx);
        const snapshotHideIdx = snapshotConfirm.search(/_hideOverlay\s*\(/);
        expect(snapshotRejectedIdx).toBeLessThan(snapshotHideIdx);
        expect(snapshotReturnIdx).toBeGreaterThan(snapshotRejectedIdx);
        expect(snapshotReturnIdx).toBeLessThan(snapshotHideIdx);
    });
});

// Successful AUTH and REKEY clear the reject fields and hide the overlay in
// tests/e2e_direct_terminal_reconnect.py::verify_auth_recovery.

// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { openExternalUrl, validateExternalUrl } from '../shell_bridge.js';

describe('openExternalUrl', () => {
    beforeEach(() => {
        globalThis.window = globalThis;
        delete globalThis.__OMT_SHELL__;
        delete globalThis.__OMT_SHELL_INVOKE__;
        delete globalThis.__TAURI__;
    });

    it('invokes open_external_url in desktop shell mode', async () => {
        const invoke = vi.fn(async () => undefined);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 1,
            platform: 'macos',
            desktop_shell: true,
        };
        globalThis.open = vi.fn();

        await openExternalUrl(globalThis.window, undefined, { url: 'https://example.com' });

        expect(invoke).toHaveBeenCalledWith('open_external_url', { url: 'https://example.com' });
        expect(globalThis.open).not.toHaveBeenCalled();
    });

    it('falls back to window.open when not in shell mode', async () => {
        globalThis.open = vi.fn();

        await openExternalUrl(globalThis.window, null, { url: 'https://example.com' });

        expect(globalThis.open).toHaveBeenCalledWith('https://example.com', '_blank', 'noopener');
    });

    it('does nothing for an empty url', async () => {
        globalThis.open = vi.fn();
        globalThis.__OMT_SHELL_INVOKE__ = vi.fn();

        await openExternalUrl(globalThis.window, null, { url: '' });

        expect(globalThis.open).not.toHaveBeenCalled();
        expect(globalThis.__OMT_SHELL_INVOKE__).not.toHaveBeenCalled();
    });

    it('contract >= 5: a rejected invoke must NOT retry via window.open (double-download guard)', async () => {
        // The native side may have already fired the intent before the
        // promise rejected — retrying would download twice.
        const invoke = vi.fn(async () => { throw new Error('ipc timeout'); });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'android',
            mobile_shell: true,
        };
        globalThis.open = vi.fn();

        await openExternalUrl(globalThis.window, undefined, { url: 'https://example.com/app.apk' });

        expect(invoke).toHaveBeenCalledTimes(1);
        expect(globalThis.open).not.toHaveBeenCalled();
    });

    it('contract < 5: invoke failure still falls back to window.open (older omtn)', async () => {
        const invoke = vi.fn(async () => { throw new Error('unregistered command'); });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 4,
            platform: 'android',
            mobile_shell: true,
        };
        globalThis.open = vi.fn();

        await openExternalUrl(globalThis.window, undefined, { url: 'https://example.com/app.apk' });

        expect(globalThis.open).toHaveBeenCalledWith('https://example.com/app.apk', '_blank', 'noopener');
    });
});

// W4-07 / B4-03 (issue #16 audit): openExternalUrl used to hand whatever it
// was given straight to the native command / window.open. Shells re-check
// natively (omtn validate_external_url), the UI's window.open does not — and
// a terminal OSC 8 hyperlink is the one caller whose URI comes from the
// remote while its visible text can claim to be an https:// link.
describe('openExternalUrl scheme allowlist (W4-07 / B4-03)', () => {
    const BLOCKED = [
        'javascript:alert(1)',
        'JavaScript:fetch(\'/omt/__probe\')',
        'data:text/html,<script>alert(1)</script>',
        'file:///etc/passwd',
        'intent://x#Intent;scheme=zxing;end',
        'vbscript:msgbox(1)',
        'ms-settings:privacy',
        'blob:https://example.com/00000000-0000-0000-0000-000000000000',
        'about:blank',
        'ftp://example.com/pub/a.zip',
        'mailto:a@b.c',
        'omt-web://localhost/terminal.html',
        // Not absolute: new URL() throws without a base, same as omtn's
        // validate_external_url rejecting "/dist/app.apk".
        '//evil.example.com/a',
        '/dist/app.apk',
        'dist/app.apk',
        'not a url',
    ];
    const ALLOWED = [
        'https://example.com',
        'http://10.0.0.1:8080/dist/app.zip',
        'HTTPS://EXAMPLE.COM/A?b=1#c',
    ];

    beforeEach(() => {
        globalThis.window = globalThis;
        delete globalThis.__OMT_SHELL__;
        delete globalThis.__OMT_SHELL_INVOKE__;
        delete globalThis.__TAURI__;
        globalThis.open = vi.fn();
    });

    it.each(BLOCKED)('browser mode: %j is dropped instead of reaching window.open', async (url) => {
        await openExternalUrl(globalThis.window, null, { url });
        expect(globalThis.open).not.toHaveBeenCalled();
    });

    it.each(ALLOWED)('browser mode: %j still opens, byte for byte', async (url) => {
        await openExternalUrl(globalThis.window, null, { url });
        expect(globalThis.open).toHaveBeenCalledTimes(1);
        expect(globalThis.open).toHaveBeenCalledWith(url, '_blank', 'noopener');
    });

    it.each(BLOCKED)('desktop shell: %j never reaches the open_external_url command', async (url) => {
        const invoke = vi.fn(async () => undefined);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = { contract_version: 1, platform: 'macos', desktop_shell: true };

        await openExternalUrl(globalThis.window, undefined, { url });

        expect(invoke).not.toHaveBeenCalled();
        expect(globalThis.open).not.toHaveBeenCalled();
    });

    it.each(BLOCKED)('older mobile shell (fallback path): %j is dropped before the window.open retry', async (url) => {
        // contract < 5 + a rejecting invoke is the one shape that falls
        // through to window.open inside openExternalUrl — the retry must be
        // gated by the same allowlist, not only the native hand-off.
        const invoke = vi.fn(async () => { throw new Error('command open_external_url not found'); });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = { contract_version: 4, platform: 'android', mobile_shell: true };

        await openExternalUrl(globalThis.window, undefined, { url });

        expect(invoke).not.toHaveBeenCalled();
        expect(globalThis.open).not.toHaveBeenCalled();
    });

    it('validateExternalUrl answers with the URL to open or an empty string', () => {
        expect(validateExternalUrl('https://example.com/dist/app.apk')).toBe('https://example.com/dist/app.apk');
        expect(validateExternalUrl(' http://example.com/a ')).toBe(' http://example.com/a ');
        for (const url of BLOCKED) expect(validateExternalUrl(url)).toBe('');
        expect(validateExternalUrl('')).toBe('');
        expect(validateExternalUrl(undefined)).toBe('');
        expect(validateExternalUrl(null)).toBe('');
    });
});

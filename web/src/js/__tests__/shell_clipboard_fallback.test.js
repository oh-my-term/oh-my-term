// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { writeClipboardText } from '../shell_bridge.js';

describe('writeClipboardText', () => {
    beforeEach(() => {
        globalThis.window = globalThis;
        delete globalThis.__OMT_SHELL__;
        delete globalThis.__OMT_SHELL_INVOKE__;
        delete globalThis.__TAURI__;
    });

    function mockWebClipboard(impl) {
        const writeText = vi.fn(impl);
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: { writeText },
        });
        return writeText;
    }

    it('uses the web clipboard when it resolves and never invokes native', async () => {
        const writeText = mockWebClipboard(async () => undefined);
        const invoke = vi.fn(async () => undefined);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'android',
            mobile_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'hello' });

        expect(writeText).toHaveBeenCalledWith('hello');
        expect(invoke).not.toHaveBeenCalled();
    });

    it('falls back to clipboard_write_text in the android shell on web failure', async () => {
        mockWebClipboard(async () => {
            throw new Error('NotAllowedError');
        });
        const invoke = vi.fn(async () => undefined);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'android',
            mobile_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'sel' });

        expect(invoke).toHaveBeenCalledWith('clipboard_write_text', { text: 'sel' });
    });

    it('throws without invoking native outside shell mode', async () => {
        mockWebClipboard(async () => {
            throw new Error('NotAllowedError');
        });

        await expect(writeClipboardText(globalThis.window, undefined, { text: 'x' }))
            .rejects.toThrow('clipboard write unavailable');
    });

    it('invokes native directly when the web clipboard is missing', async () => {
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: undefined,
        });
        const invoke = vi.fn(async () => undefined);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'android',
            mobile_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'native' });

        expect(invoke).toHaveBeenCalledWith('clipboard_write_text', { text: 'native' });
    });

    it('propagates the error when native also fails, for the caller to toast', async () => {
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: undefined,
        });
        const invoke = vi.fn(async () => {
            throw new Error('no clipboard manager');
        });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'android',
            mobile_shell: true,
        };

        await expect(writeClipboardText(globalThis.window, undefined, { text: 'x' }))
            .rejects.toThrow('no clipboard manager');
    });

    // omtn-mac: the WKWebView web write can HANG (promise never settles),
    // so the desktop shell must reach the native command before touching
    // the web API at all.
    it('desktop shell goes native-first and never touches the web clipboard', async () => {
        const writeText = vi.fn(async () => undefined);
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: { writeText },
        });
        const invoke = vi.fn(async () => true);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'macos',
            desktop_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'sel' });

        expect(invoke).toHaveBeenCalledWith('clipboard_write_text', { text: 'sel' });
        expect(writeText).not.toHaveBeenCalled();
    });

    it('desktop shell falls back to the web API when the command is missing (older omtn)', async () => {
        const writeText = vi.fn(async () => undefined);
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: { writeText },
        });
        const invoke = vi.fn(async () => {
            throw new Error('unknown command clipboard_write_text');
        });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'macos',
            desktop_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'sel' });

        expect(writeText).toHaveBeenCalledWith('sel');
    });

    it('desktop shell falls back to the web API when the host has no native writer', async () => {
        const writeText = vi.fn(async () => undefined);
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: { writeText },
        });
        const invoke = vi.fn(async () => false);
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'windows',
            desktop_shell: true,
        };

        await writeClipboardText(globalThis.window, undefined, { text: 'sel' });

        expect(writeText).toHaveBeenCalledWith('sel');
    });

    it('desktop shell still fails loudly when native and web are both unavailable', async () => {
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: undefined,
        });
        const invoke = vi.fn(async () => {
            throw new Error('unknown command clipboard_write_text');
        });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'macos',
            desktop_shell: true,
        };

        await expect(writeClipboardText(globalThis.window, undefined, { text: 'x' }))
            .rejects.toThrow('clipboard write unavailable');
    });

    it('propagates real native errors instead of falling into the hang-prone web path', async () => {
        // A native rejection that is NOT "unknown command" (e.g. the 1 MiB
        // bound or a pasteboard rejection) must reach the caller — falling
        // back to the web API is exactly the WKWebView hang this bridge
        // exists to escape.
        const writeText = vi.fn(async () => undefined);
        Object.defineProperty(globalThis.navigator, 'clipboard', {
            configurable: true,
            value: { writeText },
        });
        const invoke = vi.fn(async () => {
            throw new Error('clipboard text exceeds 1048576 bytes');
        });
        globalThis.__OMT_SHELL_INVOKE__ = invoke;
        globalThis.__OMT_SHELL__ = {
            contract_version: 5,
            platform: 'macos',
            desktop_shell: true,
        };

        await expect(writeClipboardText(globalThis.window, undefined, { text: 'big' }))
            .rejects.toThrow('exceeds 1048576 bytes');
        expect(writeText).not.toHaveBeenCalled();
    });
});

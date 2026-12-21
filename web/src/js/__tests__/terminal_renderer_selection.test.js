import { describe, it, expect } from 'vitest';
import {
    isAndroidChromeUserAgent,
    isSoftwareGpuRenderer,
    chooseTerminalRenderer,
    shouldEnableLongPressSelection,
} from '../terminal_browser_capabilities.js';

const DESKTOP_UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 '
    + '(KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36';

describe('terminal renderer selection', () => {
    it('routes Android Chrome to DOM renderer with Android marker', () => {
        const ua = 'Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 '
            + '(KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36';
        expect(isAndroidChromeUserAgent(ua)).toBe(true);
        expect(chooseTerminalRenderer({ userAgent: ua, hasCanvasAddon: true })).toEqual({
            rendererKind: 'dom-android-chrome',
            useCanvasAddon: false,
        });
    });

    it('keeps CanvasAddon available for desktop Chrome', () => {
        expect(chooseTerminalRenderer({ userAgent: DESKTOP_UA, hasCanvasAddon: true })).toEqual({
            rendererKind: 'canvas',
            useCanvasAddon: true,
        });
    });

    it('falls back to DOM renderer when CanvasAddon is unavailable', () => {
        expect(chooseTerminalRenderer({ userAgent: DESKTOP_UA, hasCanvasAddon: false })).toEqual({
            rendererKind: 'dom',
            useCanvasAddon: false,
        });
    });

    it('falls back to DOM when software GPU is detected', () => {
        expect(chooseTerminalRenderer({
            userAgent: DESKTOP_UA,
            hasCanvasAddon: true,
            isSoftwareGpu: true,
        })).toEqual({
            rendererKind: 'dom-software-gpu',
            useCanvasAddon: false,
        });
    });

    it('forces DOM renderer for mac desktop shells to restore IME input', () => {
        // macOS WebKit + xterm canvas renderer drops direct-commit IME
        // punctuation (e.g. shift+[ → 「, shift+" → “). The DOM renderer's
        // helper-textarea focus path accepts it. Verified on the mac shell.
        expect(chooseTerminalRenderer({
            userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
            hasCanvasAddon: true,
            shellInfo: { platform: 'macos', desktop_shell: true },
        })).toEqual({
            rendererKind: 'dom-macos-desktop-shell',
            useCanvasAddon: false,
        });
    });

    it('does not force DOM for mac desktop shells when shellInfo is absent', () => {
        // Browser-only macOS Safari (no desktop_shell) keeps the canvas path.
        expect(chooseTerminalRenderer({
            userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
            hasCanvasAddon: true,
        })).toEqual({
            rendererKind: 'canvas',
            useCanvasAddon: true,
        });
    });

    it('forces DOM renderer for the iOS shell — canvas layers cost ~150MB per tab (gitea #10)', () => {
        // iPad Pro @2x: the canvas renderer's full-viewport layer canvases
        // measured 446MB with 2-3 open tabs (JetsamEvent 2026-10-26), making
        // WebContent the device's largest process and the first reclaimed in
        // the background — the "terminal refreshes out of nowhere" bug.
        expect(chooseTerminalRenderer({
            // iPadOS desktop-site UA (what omtn-ios WKWebView reports).
            userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
            hasCanvasAddon: true,
            shellInfo: { platform: 'ios', mobile_shell: true },
        })).toEqual({
            rendererKind: 'dom-ios-shell',
            useCanvasAddon: false,
        });
    });

    it('keeps the canvas path for plain iOS Safari with no shell info', () => {
        // Browser-only Safari on iPad is not the shell; without shellInfo
        // the memory triage does not apply.
        expect(chooseTerminalRenderer({
            userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
            hasCanvasAddon: true,
        })).toEqual({
            rendererKind: 'canvas',
            useCanvasAddon: true,
        });
    });
});

describe('long-press selection gating (shouldEnableLongPressSelection)', () => {
    const ANDROID_CHROME_UA = 'Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 '
        + '(KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36';
    const IOS_SAFARI_UA = 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) '
        + 'AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1';

    it('stays disabled in the Android Chrome browser (system selection owns it)', () => {
        expect(shouldEnableLongPressSelection({ userAgent: ANDROID_CHROME_UA })).toBe(false);
        expect(shouldEnableLongPressSelection({
            userAgent: ANDROID_CHROME_UA,
            shellInfo: null,
        })).toBe(false);
    });

    it('opts back in inside the omtn-android WebView shell', () => {
        expect(shouldEnableLongPressSelection({
            userAgent: ANDROID_CHROME_UA,
            shellInfo: { mobile_shell: true, platform: 'android' },
        })).toBe(true);
    });

    it('does not opt in for non-android or non-mobile shell info', () => {
        expect(shouldEnableLongPressSelection({
            userAgent: ANDROID_CHROME_UA,
            shellInfo: { mobile_shell: true, platform: 'macos' },
        })).toBe(false);
        expect(shouldEnableLongPressSelection({
            userAgent: ANDROID_CHROME_UA,
            shellInfo: { desktop_shell: true, platform: 'android' },
        })).toBe(false);
    });

    it('keeps non-android-chrome UAs enabled regardless of shell info', () => {
        expect(shouldEnableLongPressSelection({ userAgent: IOS_SAFARI_UA })).toBe(true);
        expect(shouldEnableLongPressSelection({
            userAgent: IOS_SAFARI_UA,
            shellInfo: { mobile_shell: true, platform: 'android' },
        })).toBe(true);
        expect(shouldEnableLongPressSelection({ userAgent: DESKTOP_UA })).toBe(true);
    });
});

describe('isSoftwareGpuRenderer', () => {
    it('distinguishes software fallbacks from real GPU renderers', () => {
        expect(isSoftwareGpuRenderer('Google SwiftShader')).toBe(true);
        expect(isSoftwareGpuRenderer('llvmpipe (LLVM 15.0.7, 256 bits)')).toBe(true);
        expect(isSoftwareGpuRenderer('ANGLE (NVIDIA GeForce RTX 3080)')).toBe(false);
        expect(isSoftwareGpuRenderer('ANGLE (Intel(R) UHD Graphics 630)')).toBe(false);
    });
});

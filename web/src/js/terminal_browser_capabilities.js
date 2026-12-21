export function isAndroidChromeUserAgent(userAgent) {
    const ua = userAgent || '';
    return /Android/i.test(ua) && /(?:Chrome|Chromium|CriOS)\//i.test(ua);
}

const SOFTWARE_GPU_RE = /SwiftShader|llvmpipe|Software Rasterizer|Microsoft Basic Render/i;

export function isSoftwareGpuRenderer(rendererString) {
    if (!rendererString) return false;
    return SOFTWARE_GPU_RE.test(rendererString);
}

export function detectSoftwareGpu() {
    if (typeof document === 'undefined') return false;
    try {
        const c = document.createElement('canvas');
        const gl = c.getContext('webgl') || c.getContext('experimental-webgl');
        if (!gl) return false;
        const ext = gl.getExtension('WEBGL_debug_renderer_info');
        if (!ext) return false;
        const renderer = gl.getParameter(ext.UNMASKED_RENDERER_WEBGL);
        gl.getExtension('WEBGL_lose_context')?.loseContext();
        return isSoftwareGpuRenderer(renderer);
    } catch (_) {
        return false;
    }
}

// Long-press word selection is disabled on Android Chrome because the browser
// has working system text selection. Inside the omtn-android WebView the same
// UA matches but system selection is not usable, so the shell environment
// (window.__OMT_SHELL__ injected before page scripts) opts back in.
export function shouldEnableLongPressSelection({ userAgent, shellInfo }) {
    if (!isAndroidChromeUserAgent(userAgent)) return true;
    const info = shellInfo || null;
    return !!(info && info.mobile_shell === true && info.platform === 'android');
}

export function chooseTerminalRenderer({ userAgent, hasCanvasAddon, isSoftwareGpu, shellInfo }) {
    if (isAndroidChromeUserAgent(userAgent)) {
        return { rendererKind: 'dom-android-chrome', useCanvasAddon: false };
    }
    // macOS desktop shell (omtn-desktop WKWebView): the xterm canvas renderer
    // drops direct-commit IME punctuation (shift+[ → 「, shift+" → “) that
    // never reaches onData. The DOM renderer's helper-textarea path accepts
    // it. Browser-only macOS Safari (no desktop_shell) is unaffected and
    // keeps the canvas path.
    if (shellInfo && shellInfo.platform === 'macos' && shellInfo.desktop_shell === true) {
        return { rendererKind: 'dom-macos-desktop-shell', useCanvasAddon: false };
    }
    // iOS shell (omtn-ios WKWebView, gitea #10): the canvas renderer holds
    // several full-viewport device-pixel layer canvases per terminal — on an
    // iPad Pro @2x that is ~150MB per open tab, and 2-3 tabs measured 446MB
    // (JetsamEvent 2026-10-26), making WebContent the single largest process
    // on the device and the first to be reclaimed whenever the app is
    // backgrounded ("terminal refreshes out of nowhere"). The DOM renderer
    // only materializes visible rows — the same trade Android Chrome already
    // makes.
    if (shellInfo && shellInfo.platform === 'ios' && shellInfo.mobile_shell === true) {
        return { rendererKind: 'dom-ios-shell', useCanvasAddon: false };
    }
    if (isSoftwareGpu) {
        return { rendererKind: 'dom-software-gpu', useCanvasAddon: false };
    }
    if (hasCanvasAddon) {
        return { rendererKind: 'canvas', useCanvasAddon: true };
    }
    return { rendererKind: 'dom', useCanvasAddon: false };
}

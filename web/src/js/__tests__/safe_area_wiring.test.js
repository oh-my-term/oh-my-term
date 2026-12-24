// @vitest-environment jsdom
import { fragmentClass, readSource } from './helpers/source.js';
import { afterEach, describe, it, expect, vi } from 'vitest';

const COVER_PAGES = [
    'head.html',
    'index.html',
    'onboarding.html',
    'admin.html',
    'trusted-devices.html',
    'profile-switcher.html',
    'native-confirm.html',
    'native-ssh-creds.html',
    'oauth-callback.html',
];

describe('safe-area wiring contract', () => {
    it.each(COVER_PAGES)('%s declares viewport-fit=cover', (page) => {
        const meta = readSource(page);
        expect(meta).toMatch(/name="viewport"[^>]*viewport-fit=cover/);
    });

    it.each([
        'styles.css',
        'admin.html',
        'trusted-devices.html',
        'profile-switcher.html',
        'native-confirm.html',
        'native-ssh-creds.html',
        'oauth-callback.html',
    ])('%s defaults --omt-safe-* to env()', (page) => {
        const html = readSource(page);
        expect(html).toMatch(/--omt-safe-top:\s*env\(safe-area-inset-top, 0px\)/);
        expect(html).toMatch(/--omt-safe-bottom:\s*env\(safe-area-inset-bottom, 0px\)/);
    });

    it('soft keyboard drops its safe-area pad while the system IME is open', () => {
        const css = readSource('styles.css');
        expect(css).toMatch(
            /:root\[data-omt-ime-visible="1"\] #softKeyboard \{\s*padding-bottom:\s*2px;\s*\}/,
        );
        // The IME-hidden shape still pads by the safe inset.
        expect(css).toMatch(/#softKeyboard \{[^}]*padding-bottom:\s*calc\(2px \+ env\(safe-area-inset-bottom\)\)/);
    });

    it.each(['index.html', 'onboarding.html'])('%s pads the body with the safe insets', (page) => {
        const html = readSource(page);
        expect(html).toMatch(/padding:\s*calc\(clamp\(24px, 6vw, 72px\) \+ env\(safe-area-inset-top, 0px\)\)/);
    });

    it('debug console header and input bar honor safe-area insets', () => {
        const css = readSource('styles.css');
        expect(css).toMatch(/\.omt-debug-console\s*\{[^}]*bottom:\s*var\(--omt-ime-bottom,\s*0px\)/s);
        expect(css).toMatch(/\.omt-debug-bar\s*\{[^}]*padding:\s*calc\(6px \+ var\(--omt-safe-top,\s*0px\)\)\s+calc\(10px \+ var\(--omt-safe-right,\s*0px\)\)/s);
        expect(css).toMatch(/\.omt-debug-inputbar\s*\{[^}]*padding:\s*5px\s+calc\(10px \+ var\(--omt-safe-right,\s*0px\)\)\s+calc\(5px \+ var\(--omt-safe-bottom,\s*0px\)\)/s);
        expect(css).toMatch(/:root\[data-omt-ime-visible="1"\] \.omt-debug-inputbar\s*\{\s*padding-bottom:\s*5px;\s*\}/);
    });

    it('narrow-screen new session modal stacks inline fields and wraps resume header', () => {
        const css = readSource('styles.css');
        expect(css).toMatch(/#newSessionModal \.modal-field-inline\s*\{\s*flex-direction:\s*column;/s);
        expect(css).toMatch(/\.ns-acp-resume-head\s*\{[^}]*flex-wrap:\s*wrap/s);
        expect(css).toMatch(/:root\[data-omt-ime-visible="1"\] \.acp-composer\s*\{\s*padding-bottom:\s*8px !important;\s*\}/);
    });
});

describe('safe area on native shells', () => {
    const { _probeSafeAreaFallback: probe } = fragmentClass(readSource('js/app.js')).prototype;
    const root = document.documentElement;

    afterEach(() => {
        vi.unstubAllGlobals();
        root.removeAttribute('style');
    });

    it.each([
        ['ios', '0px', '47px', '34px'],
        ['ios', 'env(safe-area-inset-top, 0px)', '', ''],
        ['ios', '12px', '', ''],
        ['android', '0px', '', ''],
    ])('%s with %s in the stylesheet', (platform, css, top, bottom) => {
        const style = vi.fn(el => el === root
            ? { getPropertyValue: () => css }
            : { paddingTop: '47px', paddingRight: '0px', paddingBottom: '34px', paddingLeft: '0px' });
        vi.stubGlobal('getComputedStyle', style);
        probe.call({ _shellInfo: { mobile_shell: true, platform }, _dbg() {} });
        if (platform === 'android') expect(style).not.toHaveBeenCalled();
        expect(root.style.getPropertyValue('--omt-safe-top')).toBe(top);
        expect(root.style.getPropertyValue('--omt-safe-bottom')).toBe(bottom);
        expect(root.style.getPropertyValue('--omt-safe-right')).toBe('');
        expect(root.style.getPropertyValue('--omt-safe-left')).toBe('');
        expect(document.body.childElementCount).toBe(0);
    });
});

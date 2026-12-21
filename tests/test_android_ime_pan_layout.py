#!/usr/bin/env python3
"""Offline Chromium regression for Android pan layout and resize sends.

Run from the integration view with Python Playwright + Chromium installed.
Uses production CSS, keyboard component, xterm, FitAddon and render scheduler.
Chromium desktop has no Android safe-area environment, so only that CSS env()
value is supplied as test data. No server or transport stubs are involved.
"""
from pathlib import Path
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / 'web'


def settle(page):
    page.evaluate('() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))')
    page.wait_for_function('!render.pending && !layout._androidInsetsCompArmed')


def main():
    app = (WEB / 'src/js/app.js').read_text()
    keyboard = (WEB / 'src/js/keyboard.js').read_text()
    body = (WEB / 'src/body.html').read_text()
    keyboard_dom = body[body.index('<div id="softKeyboard">'):body.index('<div id="newSessionModal"')]
    styles = (WEB / 'src/styles.css').read_text().replace(
        'env(safe-area-inset-bottom)', 'var(--test-safe-bottom, 0px)')
    html = ('<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1">'
            '<style>' + styles + '</style><div id="app"><div id="header">Terminal</div>'
            '<div id="mainArea"><div id="terminalArea"><div id="terminal"></div></div></div>'
            + keyboard_dom)
    soft = (WEB / 'src/js/soft_keyboard.js').read_text().replace('export class SoftKeyboard', 'class SoftKeyboard')
    scheduler = (WEB / 'src/js/terminal_render_scheduler.js').read_text().replace(
        'export class TerminalRenderScheduler', 'class TerminalRenderScheduler')
    setup = r'''
window.pan = true;
window.fakeViewport = new EventTarget();
fakeViewport.height = innerHeight; fakeViewport.offsetTop = 0;
Object.defineProperty(window, 'visualViewport', {value: fakeViewport, configurable: true});
window.layout = Object.create(LayoutApp.prototype);
layout._shellInfo = {platform: 'android'}; layout.isMobile = true; layout.terminals = {};
layout._imePanLiftEnabled = () => pan; layout._syncTerminalAreaGeometry = () => {};
layout._loadNativeAndroidInsets = () => null;
layout._requestTerminalFit = () => window.render?.requestFit('soft-keyboard');
window.hidden = {safeTop:24,safeLeft:0,safeRight:0,safeBottom:safePad,imeBottom:0,
    imeVisible:false,terminalBottomGap:safePad,isLandscape:false,immersiveLandscape:false};
layout._applyAndroidInsets(hidden);
window.kb = new SoftKeyboard(layout._kbHost()); kb.setup();
window.term = new Terminal({fontSize:12,scrollback:100});
window.fit = new FitAddon.FitAddon(); term.loadAddon(fit);
const el = document.createElement('div'); el.style = 'position:absolute;inset:4px';
document.getElementById('terminal').append(el); term.open(el); fit.fit();
layout.currentSessionId = 'active'; layout.terminals.active = {term};
window.resizes = []; window.localResizes = [];
term.onResize(size => localResizes.push(size));
window.render = new TerminalRenderScheduler({el,term,fitAddon:fit,app:layout,
    sendResize:(cols,rows) => {resizes.push({cols,rows});return true;}});
render.recordResizeRequested(term.cols,term.rows); render.confirmPtyGeometry(term.cols,term.rows);
new ResizeObserver(() => render.requestResizeObserved('resize-observer')).observe(el);
window.metrics = () => {
    const t = document.getElementById('terminalArea').getBoundingClientRect();
    const k = document.getElementById('softKeyboard').getBoundingClientRect();
    const pad = parseFloat(getComputedStyle(document.getElementById('softKeyboard')).paddingBottom);
    return {rows:term.rows,cols:term.cols,height:t.height,bottom:t.bottom,
        keysTop:k.top,keysBottom:k.bottom-Math.max(0,pad-2),resizes:[...resizes],localResizes:[...localResizes]};
};
window.setIme = (on,shrink,imeHeight = innerWidth > innerHeight ? 190 : 296) => {
    document.documentElement.style.setProperty('--test-safe-bottom',on?'0px':safePad+'px');
    const p = {...hidden,imeVisible:on,imeBottom:on?imeHeight:0,terminalBottomGap:on?0:safePad};
    window.__OMT_ANDROID_INSETS__ = p;
    document.documentElement.dataset.omtImeVisible = on?'1':'0';
    document.documentElement.style.setProperty('--omt-terminal-bottom-gap',p.terminalBottomGap+'px');
    layout._applyAndroidInsets(p);
    fakeViewport.height = innerHeight-(on&&shrink?imeHeight:0);
    fakeViewport.dispatchEvent(new Event('resize')); fakeViewport.dispatchEvent(new Event('scroll'));
};
'''
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            for width, height in ((393, 820), (820, 393)):
                for safe_pad in (0, 24, 48):
                    for shrink in (True, False):
                        page = browser.new_page(viewport={'width': width, 'height': height})
                        errors = []
                        page.on('pageerror', lambda error: errors.append(error))
                        page.route('http://omt.test/**', lambda route: route.fulfill(body=html, content_type='text/html'))
                        page.goto('http://omt.test/')
                        page.add_style_tag(path=str(WEB / 'node_modules/@xterm/xterm/css/xterm.css'))
                        for path in ('@xterm/xterm/lib/xterm.js', '@xterm/addon-fit/lib/addon-fit.js'):
                            page.add_script_tag(path=str(WEB / 'node_modules' / path))
                        page.evaluate('(pad)=>{window.safePad=pad;document.documentElement.style.setProperty("--test-safe-bottom",pad+"px")}', safe_pad)
                        page.add_script_tag(content='class LayoutApp {\n' + app + '\n' + keyboard + '\n}\n' + soft + scheduler + setup)
                        assert not errors, errors
                        settle(page)
                        page.evaluate(r"() => new Promise(resolve => term.write('\x1b[999;1H', resolve))")
                        initial = page.evaluate('metrics()')
                        # Browser env() may change BEFORE the native IME event.
                        # A viewport listener may also replay the old hidden payload.
                        page.evaluate('document.documentElement.style.setProperty("--test-safe-bottom","0px"); layout._applyAndroidInsets(hidden)')
                        settle(page)
                        pending = page.evaluate('metrics()')
                        assert pending == initial, (initial, pending)
                        page.evaluate('(shrink)=>setIme(true,shrink)', shrink)
                        settle(page)
                        opened = page.evaluate('metrics()')
                        assert (opened['cols'], opened['rows'], opened['height']) == (initial['cols'], initial['rows'], initial['height']), (initial, opened)
                        assert not opened['resizes'] and not opened['localResizes'], opened
                        ime_height = 190 if width > height else 296
                        assert abs(opened['keysBottom'] - (height - ime_height)) <= 1, opened
                        assert abs(opened['bottom'] - opened['keysTop']) <= 1, opened
                        page.evaluate('setIme(false,false)')
                        settle(page)
                        closed = page.evaluate('metrics()')
                        assert closed == initial, (initial, closed)
                        # The OFF mode must still resize for the IME.
                        page.evaluate('pan=false;setIme(true,true)')
                        settle(page)
                        resized = page.evaluate('metrics()')
                        assert resized['rows'] < initial['rows'] and resized['resizes'], (initial, resized)
                        page.evaluate('setIme(false,false)')
                        settle(page)
                        page.evaluate('pan=true;resizes.length=0;localResizes.length=0')
                        if height > width:
                            page.evaluate(r"() => new Promise(resolve => term.write('\x1b[H', resolve))")
                        else:
                            page.evaluate(r"() => new Promise(resolve => term.write('\x1b[999;1H', resolve))")
                        page.evaluate('(shrink)=>setIme(true,shrink,296)', shrink)
                        settle(page)
                        guarded = page.evaluate('metrics()')
                        assert page.evaluate('layout._imePanDeclinedIme'), guarded
                        assert guarded['resizes'] and guarded['rows'] < initial['rows'], guarded
                        assert not errors, errors
                        page.close()
            print('PASS: 12 Android layouts with pan, explicit resize and cursor protection')
        finally:
            browser.close()


if __name__ == '__main__':
    main()

#!/usr/bin/env python3
"""在真实终端页面验证软键盘的手势、输入法、剪贴板和片段编辑。"""

import os
from http import HTTPStatus
from pathlib import Path
from threading import Thread

from playwright.sync_api import sync_playwright
from websockets.sync.server import serve


def main():
    static = Path(os.getenv("OMT_WEB_STATIC_DIR") or Path(__file__).resolve().parents[1] / "web/static")
    html = (static / "terminal.html").read_text()

    def terminal(connection, request):
        if request.path == "/input":
            return None
        if request.path != "/terminal.html":
            return connection.respond(HTTPStatus.NOT_FOUND, "")
        response = connection.respond(HTTPStatus.OK, html)
        del response.headers["Content-Type"]
        response.headers["Content-Type"] = "text/html; charset=utf-8"
        return response

    def echo(socket):
        for frame in socket:
            socket.send(frame)

    with serve(echo, "127.0.0.1", 0, process_request=terminal) as server, sync_playwright() as pw:
        Thread(target=server.serve_forever, daemon=True).start()
        browser = pw.chromium.launch(executable_path=os.getenv("CHROMIUM_BIN"))
        context = browser.new_context(
            viewport={"width": 390, "height": 800}, is_mobile=True, has_touch=True, locale="en-US",
        )
        page = context.new_page()
        page.set_default_timeout(5000)
        errors = []
        page.on("pageerror", lambda error: errors.append(error))
        url = f"http://127.0.0.1:{server.socket.getsockname()[1]}/terminal.html"

        def open_keyboard():
            page.goto(url, wait_until="domcontentloaded")
            page.wait_for_selector("#loginView")
            page.evaluate("""async () => {
                window.check = (ok, message) => { if (!ok) throw Error(message); };
                window.el = id => document.getElementById(id);
                el('loginView').style.display = 'none';
                el('terminalView').style.display = 'block';
                el('mainArea').style.display = 'flex';
                const term = new Terminal();
                const host = el('terminalArea').appendChild(document.createElement('div'));
                term.open(host);
                const ws = new WebSocket('ws://' + location.host + '/input');
                ws.binaryType = 'arraybuffer';
                await new Promise((resolve, reject) => {
                    ws.onopen = resolve;
                    ws.onerror = reject;
                });
                const currentKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 },
                    false, ['encrypt', 'decrypt']);
                const session = app._e2e.keyboard = { currentKey, currentKv: 1, senderId: 1, sendSeq: 0 };
                const frames = [];
                ws.onmessage = event => frames.push(new Uint8Array(event.data));
                window.received = async () => {
                    await session._sendQueue;
                    const expected = session.sendSeq;
                    if (frames.length < expected) {
                        await new Promise((resolve, reject) => {
                            const finish = error => {
                                clearTimeout(timer);
                                ws.removeEventListener('message', onMessage);
                                ws.removeEventListener('close', onClose);
                                if (error) reject(error);
                                else resolve();
                            };
                            const onMessage = () => {
                                if (frames.length >= expected) finish();
                            };
                            const onClose = () => finish(Error(`输入连接提前关闭，收到 ${frames.length}/${expected} 帧`));
                            const timer = setTimeout(() => {
                                finish(Error(`等待终端输入回显超时，收到 ${frames.length}/${expected} 帧`));
                            }, 5000);
                            ws.addEventListener('message', onMessage);
                            ws.addEventListener('close', onClose);
                            if (ws.readyState !== WebSocket.OPEN) onClose();
                        });
                    }
                    return Promise.all(frames.map(async frame => {
                        const { header, body } = app._decodeFrame(frame);
                        check(header.type === app.MsgType.TYPE_INPUT, '输入帧类型不正确');
                        const plain = await app._e2eDecrypt(session, frame.subarray(2, frame.length - body.length), body);
                        return new TextDecoder().decode(plain);
                    }));
                };
                app.isMobile = true;
                app.currentSessionId = 'keyboard';
                app.terminals.keyboard = { term, el: host, ws };
                app.term = term;
                app.setupMobileKeys();
                app._updateSoftKeyboardVisibility();
                window.kb = app._kb;
                check(kb instanceof window.__omtSoftKeyboard.SoftKeyboard, '页面没有挂载真实软键盘');
                check(typeof kb._lookupPinyin === 'function', '软键盘缺少离线词典');
                kb.setLpDelay(250);
                kb.expandSoftKeyboard('qwerty');
                window.touch = (key, type, dx, dy) => {
                    const r = key.getBoundingClientRect();
                    const point = new Touch({ identifier: 1, target: key,
                        clientX: r.x + r.width / 2 + dx, clientY: r.y + r.height / 2 + dy });
                    if (type === 'touchstart') {
                        check(key.contains(document.elementFromPoint(point.clientX, point.clientY)), '按键被遮挡');
                    }
                    key.dispatchEvent(new TouchEvent(type, {
                        bubbles: true, cancelable: true, changedTouches: [point],
                        touches: type === 'touchend' ? [] : [point],
                    }));
                };
            }""")

        open_keyboard()
        page.evaluate(r"""async () => {
            const key = name => document.querySelector('#qwertyLayer [data-key="' + name + '"]');
            for (const enabled of [false, true]) {
                const toggle = el('setFlick');
                if (toggle.checked !== enabled) toggle.click();
                check(kb._flickEnabled === enabled && localStorage.getItem('terminal_kb_flick') === (enabled ? '1' : '0'),
                    '划键提示设置未生效');
                for (const [dy, direction, text] of [[-50, 'up', '1'], [50, 'down', 'Q']]) {
                    touch(key('q'), 'touchstart', 0, 0);
                    touch(key('q'), 'touchmove', 0, dy);
                    touch(key('q'), 'touchend', 0, dy);
                    check(el('flickBadge').classList.contains(direction) === enabled
                        && el('flickBadge').textContent === (enabled ? text : ''), '划键提示方向或内容不对');
                }
            }
            check((await received()).join('') === '1Q1Q', '提示开关不能影响上下划键输出');
            touch(key('g'), 'touchstart', 0, 0);
            for (const [type, dx, count] of [['touchmove', 38, 1], ['touchmove', 86, 5], ['touchend', 98, 6]]) {
                touch(key('g'), type, dx, 0);
                check((await received()).slice(4).join('') === '\x1b[C'.repeat(count), '光标滑动或抬手漏发');
            }
        }""")
        print("划键、光标滑动与抬手补发通过")
        page.evaluate("""() => {
            const entry = app.terminals.keyboard;
            const scheduler = entry.scheduler = new window.__omtTerminalRender.TerminalRenderScheduler(entry);
            visualViewport.dispatchEvent(new Event('resize'));
            check(parseFloat(el('app').style.height) === visualViewport.height
                && scheduler.lastReason === 'visual-viewport' && !scheduler.suppressResizeForPending,
                '浏览器视口变化未通知真实终端调度器');
            window.__OMT_SHELL__ = { platform: 'ios', mobile_shell: true };
            for (const event of ['resize', 'scroll']) {
                scheduler.lastReason = '';
                visualViewport.dispatchEvent(new Event(event));
                check(!el('app').style.height && !scheduler.lastReason, 'iOS 接管视口后不应二次调整高度');
            }
            kb.collapseSoftKeyboard();
            const input = entry.term.textarea;
            input.focus();
            app._longPressSelecting = true;
            document.documentElement.dataset.omtImeVisible = '0';
            kb._syncInputMode(input);
            check(document.activeElement === input && !input.readOnly, '选区不得收起浮动的系统键盘');
            app._longPressSelecting = false;
            delete window.__OMT_SHELL__;
            kb.setExpandNative(true);
        }""")
        print("浏览器与 iOS 视口交接、焦点保持通过")

        def hold_expand():
            expand = page.locator('#kbCollapsed [data-act="expand-soft-keyboard"]')
            expand.evaluate("key => touch(key, 'touchstart', 0, 0)")
            page.wait_for_selector("#layoutMenu.open")
            expand.evaluate("key => touch(key, 'touchend', 0, 0)")
            return page.locator("#layoutMenu.open .lm-item:not([aria-pressed])")

        layouts = hold_expand()
        labels = layouts.all_text_contents()
        assert labels == ["English", "Pinyin", "Shuangpin", "System keyboard"]
        assert not page.locator("#kbFull").is_visible()
        layouts.nth(2).click()
        assert page.evaluate("""() => el('kbFull').style.display === 'block'
            && el('skGlobe').textContent === '双' && kb._defaultLayout === 'qwerty'""")
        page.evaluate("kb.toggleLayoutMenu(el('skGlobe'))")
        assert layouts.all_text_contents() == labels
        page.evaluate("kb.toggleLayoutMenu(el('skGlobe')); kb.collapseSoftKeyboard()")
        hold_expand().last.click()
        assert page.evaluate("""() => el('kbFull').style.display === 'none'
            && document.activeElement === app.terminals.keyboard.term.textarea""")
        assert "".join(page.evaluate("received()")) == "1Q1Q" + "\x1b[C" * 6
        print("长按选择布局与切换系统键盘通过")

        open_keyboard()
        page.evaluate("""() => {
            kb.setLayout('pinyin');
            for (const letter of 'nihao') kb.sendSoftKey(letter);
            const choose = text => [...document.querySelectorAll('.kb-ime-candidates button')]
                .find(button => button.textContent === text).click();
            choose('你');
            check(!localStorage.getItem('terminal_kb_user_phrases'), '尚未完成的词组不能入库');
            choose('号');
        }""")
        assert page.evaluate("received()") == ["你", "号"]
        open_keyboard()
        page.evaluate("""() => {
            kb.setLayout('shuangpin');
            for (const letter of 'nihc') kb.sendSoftKey(letter);
        }""")
        learned = page.locator(".kb-ime-candidates button").first
        for answer in ["#_cfmNo", "#_cfmYes"]:
            assert learned.text_content() == "你号" and learned.evaluate("el => el.matches('.kb-ime-learned')")
            learned.hover()
            page.mouse.down()
            page.wait_for_timeout(page.evaluate("kb._lpDelay + 20"))
            page.mouse.up()
            assert "你号" in page.locator("[data-confirm-message]").text_content()
            page.locator(answer).click()
        assert learned.text_content() == "你好"
        assert page.evaluate("JSON.parse(localStorage.getItem('terminal_kb_user_phrases'))") == []
        assert page.evaluate("received()") == []
        print("拼音跨方案组词、取消与确认删除通过")

        page.evaluate("""() => {
            kb.cancelAllHolds();
            kb.setLayout('qwerty');
            const shift = el('skShift');
            for (const elapsed of [500, 501]) {
                let measured = false;
                for (let tries = 0; tries < 20 && !measured; tries++) {
                    kb.unlockShift();
                    shift.click();
                    check(kb.modifiers.shift, '首次 Shift 未生效');
                    const start = performance.now();
                    kb._lastShiftTap = start - elapsed;
                    kb.toggleShiftOneShot();
                    // 两次读时钟之间刚好跨过计时刻度时，重测本次边界。
                    measured = kb.modifiers.caps || kb._lastShiftTap === start;
                }
                check(measured && shift.classList.contains('locked') === (elapsed === 500)
                    && !kb.modifiers.shift, 'Shift 连按边界有误');
            }
        }""")
        context.grant_permissions(["clipboard-write"])
        page.evaluate("navigator.clipboard.writeText('copied in another app')")
        page.evaluate("app._dataActBody().click['toggle-snippet-panel']()")
        assert page.locator("#snippetPanel").is_visible() and not page.locator("#kbClipboardPanel").is_visible()
        assert not page.evaluate("localStorage.getItem('terminal_kb_clipboard')")
        context.grant_permissions(["clipboard-read", "clipboard-write"])
        page.locator("#kbClipboardTab").click()
        panel = page.locator("#kbClipboardPanel")
        panel.get_by_text("copied in another app").wait_for()
        assert not page.locator("#snippetPanel").is_visible() and not page.locator("#kbClipboardImport").count()
        clear = page.locator("#kbClipboardClear")
        for answer in ["#_cfmNo", "#_cfmYes"]:
            assert "copied in another app" in panel.text_content()
            clear.click()
            page.locator(answer).click()
        assert clear.is_disabled()
        page.locator("#kbSnippetTab").click()
        assert page.locator("#snippetPanel").is_visible()
        page.locator("#kbLibraryClose").click()
        assert not page.locator("#kbLibraryPanel").is_visible()
        print("Shift 连按边界、真实剪贴板及双次确认通过")

        page.evaluate("app.toggleSnippetPanel()")
        page.locator("#spSortBtn").click()
        assert page.locator("#snippetPanel.sorting").count() == 1
        page.locator("#spSortBtn").click()
        add = page.locator('[data-act="start-add-snippet"]')
        add.click()
        assert page.locator("#spForm:modal").count() == 1
        page.fill("#spContent", "x")
        for name in ["nl", "tab", "esc"]:
            page.locator(f'#spForm [data-arg-char="{name}"]').click()
        assert page.input_value("#spContent") == "x\n\t\x1b"
        page.locator('[data-act="cancel-snippet-form"]').click()
        assert not page.locator("#spForm").is_visible()
        add.click()
        page.fill("#spLabel", "vim noh")
        page.fill("#spContent", r"\e:noh\n")
        page.locator('[data-act="save-snippet"]').click()
        page.locator("#spList").get_by_text("vim noh", exact=True).click()
        assert page.evaluate("received()") == ["\x1b:noh\n"]
        assert not page.locator("#snippetPanel.open").count()
        print("原生片段弹窗、控制字符、排序及加密发送通过")
        browser.close()
        server.shutdown()
        assert not errors, errors


if __name__ == "__main__":
    main()

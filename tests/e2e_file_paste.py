#!/usr/bin/env python3
"""验证浏览器剪贴板和文件选择器到真实 omtc 的文件粘贴。"""

from base64 import b64decode
from contextlib import ExitStack
import os
from pathlib import PurePosixPath
from urllib.parse import urlsplit
from uuid import uuid4

import urllib3
from playwright.sync_api import expect, sync_playwright

from e2e_browser_pty import new_authed_page, paste_to_xterm, wait_for_buffer_contains
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    open_test_api_session,
    registered_linux_device,
    run_on_test_device,
)

urllib3.disable_warnings()


def paste_event(page, session_id, files, text=None):
    return page.evaluate("""([sid, files, text]) => {
        const transfer = new DataTransfer();
        if (text !== null) transfer.setData('text/plain', text);
        for (const [name, mime, content] of files) transfer.items.add(new File([content], name, { type: mime }));
        const terminal = app.terminals[sid].el;
        const textarea = terminal.querySelector('textarea');
        const event = new ClipboardEvent('paste', { clipboardData: transfer, bubbles: true, cancelable: true });
        textarea.dispatchEvent(event);
        return event.defaultPrevented;
    }""", [session_id, files, text])


def confirm_paths(dialog, names, directory=None):
    expect(dialog).to_be_visible()
    assert dialog.locator('.paste-file-name-input').evaluate_all('nodes => nodes.map(node => node.value)') == names
    if directory:
        path = dialog.locator('#pasteFileDirInput')
        path.fill(directory)
        expect(path).to_have_value(directory)
        hint = dialog.page.evaluate("app._terminalT('paste_file_cleanup_hint')")
        expect(dialog.locator('[data-pf-hint]')).to_have_text(hint)
    dialog.locator('[data-pf-confirm]').click()


def check_upload(page, dialog, session_id, target, directory, files):
    expect(dialog).to_be_hidden(timeout=12_000)
    page.wait_for_function(
        "sid => !app._pasteActiveBySession?.has(sid)", arg=session_id, timeout=15_000,
    )
    quoted_paths = [f"'{directory}/{name}'" for name in files]
    page.wait_for_function("""([sid, paths]) => {
        const buffer = app.terminals[sid].term.buffer.active;
        const text = Array.from({ length: buffer.length }, (_, row) => buffer.getLine(row).translateToString(true)).join('');
        return paths.every(path => text.includes(path));
    }""", arg=[session_id, quoted_paths], timeout=8000)
    for name, expected in files.items():
        encoded = run_on_test_device(target, 'base64', '-w0', '--', str(PurePosixPath(directory, name)))
        actual = b64decode(encoded, validate=True)
        assert actual == expected, f"omtc 保存的 {name} 内容不符"
    paste_to_xterm(page, session_id, '\x15')


def prepare_default_upload(dialog, cleanup, target, names):
    expect(dialog).to_be_visible()
    value = dialog.locator('#pasteFileDirInput').input_value()
    directory = PurePosixPath(value)
    assert (directory.parent == PurePosixPath('/tmp/omtc') and directory.name != '..'
            and value == str(directory)), '确认窗口未预填 omtc 默认目录'
    hint = dialog.page.evaluate("app._terminalT('paste_file_default_cleanup_hint')")
    expect(dialog.locator('[data-pf-hint]')).to_have_text(hint)
    paths = [str(directory / name) for name in names]
    run_on_test_device(target, 'sh', '-c',
                       'for path; do [ ! -e "$path" ] && [ ! -L "$path" ] || exit 1; done',
                       'check-paste-paths', *paths)
    cleanup.callback(run_on_test_device, target, 'rm', '-f', '--', *paths)
    return value


def check_file_pastes(page, session_id, target, root, cleanup):
    dialog = page.locator('.paste-file-dialog')
    unique = uuid4().hex
    files = [
        [f'报告 最终-{unique}.pdf', 'application/pdf', 'first file'],
        [f'notes-{unique}.txt', 'text/plain', 'second file'],
    ]
    assert paste_event(page, session_id, files), '终端没有拦截文件剪贴板'
    uploaded = {f'报告_最终-{unique}.pdf': b'first file', f'notes-{unique}.txt': b'second file'}
    drop_dir = prepare_default_upload(dialog, cleanup, target, uploaded)
    confirm_paths(dialog, list(uploaded))
    check_upload(page, dialog, session_id, target, drop_dir, uploaded)
    print('✓ 文件剪贴板、名称清理及默认目录落盘')

    retarget = str(PurePosixPath(root, 'retarget'))
    assert paste_event(page, session_id, [['retarget.txt', 'text/plain', 'written in new directory']])
    confirm_paths(dialog, ['retarget.txt'], retarget)
    page.locator('#_cfmYes').click()
    check_upload(page, dialog, session_id, target, retarget, {'retarget.txt': b'written in new directory'})
    print('✓ 询问后创建目录并上传文件')

    declined = str(PurePosixPath(root, 'declined'))
    assert paste_event(page, session_id, [['declined.txt', 'text/plain', 'leave on browser']])
    confirm_paths(dialog, ['declined.txt'], declined)
    page.locator('#_cfmNo').click()
    expect(dialog).to_be_visible()
    expect(dialog.locator('#pasteFileDirInput')).to_have_value(declined)
    dialog.locator('[data-pf-cancel]').click()
    expect(dialog).to_be_hidden()
    run_on_test_device(target, 'test', '!', '-e', declined)
    print('✓ 拒绝创建目录会保留编辑内容，取消后设备上无新增文件')

    assert page.locator('#headerMenu [data-act="paste-file"]').count() == 0
    page.locator('#desktopNavBtn').click()
    menu_item = page.locator('#navDropdown #pasteFileMenuItem')
    expect(menu_item).to_be_enabled()
    with page.expect_file_chooser() as chooser:
        menu_item.click()
    expect(page.locator('#navDropdown')).to_be_hidden()
    chooser.value.set_files({'name': 'menu picked.log', 'mimeType': 'text/plain', 'buffer': b'file chooser content'})
    confirm_paths(dialog, ['menu_picked.log'], root)
    check_upload(page, dialog, session_id, target, root, {'menu_picked.log': b'file chooser content'})
    print('✓ 导航菜单打开实际文件选择器并上传选择的文件')


def check_host_clipboard(page, context, base, session_id, target, cleanup):
    parsed = urlsplit(base)
    context.grant_permissions(['clipboard-read', 'clipboard-write'], origin=f'{parsed.scheme}://{parsed.netloc}')
    textarea = page.locator(f'#term-{session_id} textarea.xterm-helper-textarea')
    textarea.focus()
    marker = 'CLIPBOARD_TEXT_' + uuid4().hex[:10]
    page.evaluate('text => navigator.clipboard.writeText(text)', marker)
    page.keyboard.press('Control+v')
    assert wait_for_buffer_contains(page, session_id, marker, 8), '普通剪贴板文字未到达终端'
    expect(page.locator('.paste-file-dialog')).to_be_hidden()
    paste_to_xterm(page, session_id, '\x15')

    page.evaluate("""async () => {
        const canvas = document.createElement('canvas');
        canvas.width = canvas.height = 2;
        const pixels = canvas.getContext('2d');
        pixels.fillStyle = '#c32a41';
        pixels.fillRect(0, 0, 2, 2);
        const blob = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
        await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
        window.e2eClipboardImage = new Promise(resolve => {
            document.addEventListener('paste', async event => {
                const image = Array.from(event.clipboardData.files).find(file => file.type === 'image/png');
                resolve(event.isTrusted && image ? Array.from(new Uint8Array(await image.arrayBuffer())) : null);
            }, { capture: true, once: true });
        });
    }""")
    textarea.focus()
    page.keyboard.press('Control+v')
    dialog = page.locator('.paste-file-dialog')
    expect(dialog).to_be_visible()
    image = page.evaluate('() => window.e2eClipboardImage')
    assert image, 'Chromium 粘贴事件未携带真实 PNG 图片'
    name = f'clipboard-{uuid4().hex}.png'
    dialog.locator('.paste-file-name-input').fill(name)
    drop_dir = prepare_default_upload(dialog, cleanup, target, [name])
    confirm_paths(dialog, [name])
    check_upload(page, dialog, session_id, target, drop_dir, {name: bytes(image)})
    print('✓ Chromium 真实文字剪贴板及图片快捷键、确认和落盘')

    page.evaluate("""() => {
        for (let i = 0; i < 3 && !document.body.classList.contains('theme-light'); i++) app.cycleTheme();
    }""")
    page.wait_for_function("document.body.classList.contains('theme-light')", timeout=5000)
    assert paste_event(page, session_id, [['light.png', 'image/png', 'theme preview']])
    expect(dialog).to_be_visible()
    dialog.locator('[data-pf-cancel]').click()
    expect(dialog).to_be_hidden()


def main():
    env = browser_test_env()
    base = env['OMT_ENV_PUBLIC_URL'].rstrip('/')
    token = env.get('E2E_TEST_TOKEN') or env.get('SC_TEST_TOKEN')
    name = 'file-paste-' + uuid4().hex[:12]
    with sync_playwright() as playwright, ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, device = registered_linux_device(env, http)
        file_cleanup = stack.enter_context(ExitStack())
        browser, context, page = new_authed_page(
            playwright, base, env['OMT_ENV_URL_PREFIX'], os.getenv('OMT_ADMIN_PASSWORD'), test_token=token,
        )
        stack.callback(browser.close)
        page.set_default_timeout(8000)
        page.on('pageerror', lambda error: print(f'页面错误：{error}'))
        authorize_browser(stack, page, target)
        session_id = create_test_session(stack, http, base, device, name)
        attach_with_device_trust(page, session_id, device['device_id'], name, target, home, fresh=True)
        page.wait_for_function('sid => app.terminals[sid]?.wsConfirmed === true', arg=session_id, timeout=20_000)

        root = run_on_test_device(target, 'mktemp', '-d', '/tmp/omt-paste-e2e.XXXXXXXX').strip()
        assert root.startswith('/tmp/omt-paste-e2e.') and len(PurePosixPath(root).parts) == 3
        file_cleanup.callback(run_on_test_device, target, 'rm', '-rf', '--', root)

        page.evaluate('() => app.fetchAllDevices()')
        assert page.evaluate('sid => app._pasteFileEnabledForSession(sid)', session_id), '测试设备的文件粘贴开关未开启'
        assert page.evaluate("app._deviceT('device_settings_paste_section')") in ('File paste', '粘贴文件')
        check_file_pastes(page, session_id, target, root, file_cleanup)
        check_host_clipboard(page, context, base, session_id, target, file_cleanup)


if __name__ == '__main__':
    main()

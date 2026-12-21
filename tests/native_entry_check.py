"""Check packaged UI entry points in Chromium without connecting to any server."""
from pathlib import Path

from playwright.sync_api import sync_playwright

STATIC = Path(__file__).resolve().parents[1] / 'web/static'


def check(browser):
    page = browser.new_page()
    requests = []
    def respond(route):
        file = STATIC / route.request.url.split('/')[-1].split('?')[0]
        if route.request.is_navigation_request() and file.is_file():
            route.fulfill(path=file, content_type='text/html; charset=utf-8')
        else:
            requests.append(route.request.url)
            route.abort()
    page.route('**/*', respond)
    for name in ('index', 'terminal', 'admin', 'onboarding', 'trusted-devices',
                 'profile-switcher', 'native-confirm', 'native-ssh-creds'):
        page.goto(f'https://app.example.test/{name}.html')
        assert 'Open Oh My Term' in page.locator('body').inner_text(), name
        assert not page.evaluate('!!window.app'), name
        assert not requests, requests
        print(name, 'blocked')
    page.add_init_script('window.__TAURI_INTERNALS__ = {invoke: async () => null}')
    page.goto('https://app.example.test/index.html?page=terminal',wait_until='commit')
    page.wait_for_url('**/terminal.html',timeout=6000)
    assert page.evaluate('!!window.__omtShellBridge && !!window.app')
    print('native bridge simulation reached terminal')
    page.close()


if __name__ == '__main__':
    with sync_playwright() as pw:
        chromium = pw.chromium.launch()
        try:
            check(chromium)
        finally:
            chromium.close()

#!/usr/bin/env python3
"""Embed shared omta styles and the color runtime before CSP hashing."""
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent.parent
CSS = ROOT / 'web/src/styles.css'
PAGES = ('terminal', 'admin', 'trusted-devices', 'index', 'onboarding', 'native-confirm', 'native-ssh-creds', 'oauth-callback', 'profile-switcher')


def inject(html: str, css: str) -> str:
    block = '<style id="omt-ui-foundation">\n' + css + '\n</style>\n'
    html = re.sub(r'\n?<style id="omt-ui-foundation">.*?</style>\n?', '', html, flags=re.S)
    if '</title>' not in html:
        raise ValueError('omta entry has no title')
    return html.replace('</title>', '</title>\n' + block, 1)


def inject_trusted_types(html: str, runtime: str) -> str:
    """Install the Trusted Types policies (issue #16 W4-06) before any page
    script runs. The module is an ES source file; the page form drops the
    `export` keywords and calls the installer."""
    block = ('\n<script id="omt-trusted-types">\n' + runtime
             + '\ninstallTrustedTypes(typeof window !== "undefined" ? window : null);\n</script>\n')
    html = re.sub(r'\n<script id="omt-trusted-types">.*?</script>\n?', '', html, flags=re.S)
    m = re.search(r'<script id="omt-color-theme">.*?</script>\n?', html, flags=re.S)
    if not m:
        raise ValueError('omta entry has no injected color theme script')
    return html[:m.end()] + block + html[m.end():]


def main():
    source = CSS.read_text()
    start = source.index('/* OMT_UI_FOUNDATION_START')
    end = source.index('/* OMT_UI_FOUNDATION_END */') + len('/* OMT_UI_FOUNDATION_END */')
    runtime = (ROOT / 'web/src/js/color_theme.js').read_text()
    trusted = re.sub(r'^export ', '', (ROOT / 'web/src/js/trusted.js').read_text(), flags=re.M)
    for page in PAGES:
        path = ROOT / 'web/static' / (page + '.html')
        html = path.read_text()
        if page != 'terminal':
            html = inject(html, source[start:end])
        # Run immediately after the body opens, before any visible content.
        html = re.sub(r'\n?<script id="omt-color-theme">.*?</script>\n?', '', html, flags=re.S)
        html = re.sub(r'(<body[^>]*>)', lambda m: m[1] + '\n<script id="omt-color-theme">\n' + runtime + '\n</script>\n', html, count=1)
        html = inject_trusted_types(html, trusted)
        path.write_text(html)


if __name__ == '__main__':
    main()

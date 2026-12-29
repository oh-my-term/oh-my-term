#!/usr/bin/env python3
"""Pin inline scripts on every packaged WebView page using a CSP meta tag.
The system browser exchanges authorization codes only on the callback origin.
Keep PAGES in step with check-csp-policy.py and the shell's ALLOWED_ENTRIES
(csp_meta_integrity.test.js pins all three lists).

Run by `make assemble` after the pages are rendered
(must run AFTER render-i18n-html.py and AFTER the minify step: the
injected hashes cover the final bytes). Idempotent: an existing OMT meta
CSP is replaced.
"""

import argparse
import base64
import hashlib
import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
STATIC_DIR = os.path.join(REPO_ROOT, 'web', 'static')

PAGES = [
    'terminal.html',
    'admin.html',
    'onboarding.html',
    'index.html',
    'trusted-devices.html',
    'oauth-callback.html',
    'native-confirm.html',
    'native-ssh-creds.html',
    'profile-switcher.html',
]

# Inline <script> blocks only — external src= scripts are allowed by 'self'.
# Same regex as scripts/gen-csp-script-hashes.py; Chromium hashes the RAW
# block bytes (no strip) — see the #178 browser-verify note there.
SCRIPT_BLOCK_RE = re.compile(r'<script(?![^>]*\bsrc=)[^>]*>(.*?)</script>', re.DOTALL)
# The isolated Agent iframe executes this fixed, non-interpolated bootstrap.
# Its inline hash must be permitted by the inherited parent CSP as well.
# Minify-tolerant (make assemble compresses ` = ` to `=` and may merge the
# const into a declaration chain), mirroring gen-csp-script-hashes.py.
AGENT_FRAME_RE = re.compile(r'FRAME_BOOTSTRAP\s*=\s*`([^`]+)`', re.DOTALL)

META_MARKER_RE = re.compile(
    r'[ \t]*<meta http-equiv="Content-Security-Policy" content="omt-csp-v1[^"]*"[^>]*>\n?'
)

# A CSP meta only governs content that appears AFTER it, so it must land at
# the very top of <head> — before any inline script the page ships. The
# viewport meta is the stable earliest anchor in every omta page template;
# fall back to the <head> open tag, and only then to </head>.
VIEWPORT_RE = re.compile(r'<meta name="viewport"[^>]*>')

POLICY_DIRECTIVES = (
    "default-src 'self'; "
    # 'wasm-unsafe-eval' is required by the vendored Argon2id bundle
    # (hash-wasm compiles its inlined wasm at runtime). Without it Chromium
    # refuses WebAssembly.compile — which silently killed every
    # password-protected crypto path in the browser (identity vault protect /
    # unlock, configuration-backup encryption) with a CompileError, verified
    # 2026-09-10 on test2. It allows wasm compilation ONLY: no eval(), no
    # inline script, hashes above still gate every inline block.
    "script-src 'self' blob: 'wasm-unsafe-eval' {hashes}; "
    "style-src 'self' 'unsafe-inline'; "
    "img-src 'self' data: blob:; "
    "media-src 'self' blob: omt-media: http://omt-media.localhost https://omt-media.localhost; "
    "frame-src 'self' blob:; "
    "font-src 'self' data:; "
    # omtn only: the omts host is user-configured, so WebSocket/fetch to any
    # TLS endpoint must stay possible (origin A keeps plain 'self').
    # http://ipc.localhost is Tauri's WebView2 IPC endpoint — blocking it
    # killed every first-wave invoke after a reload (the postMessage
    # fallback needs a beat to probe), which surfaced as a flash-onboarding
    # and, worst case, a healthy omta hot-swap being watchdog-quarantined
    # before notifyOmtaReady could run (2026-09-08 omtn-win). Not a real
    # network host: browsers without the WebView2 IPC registration cannot
    # reach it, and the nginx header CSP (origin A) stays stricter anyway.
    "connect-src 'self' https: wss: http://ipc.localhost; "
    # Agent workers use data URLs inside an opaque frame whose CSP denies
    # network and module loading. Ordinary omta workers may still use blobs.
    "worker-src 'self' blob: data:; "
    "base-uri 'self'; "
    # issue #16 W4-06. No omta page submits a form for real (the login card
    # is plain inputs; admin.html's three <form>s are preventDefault'ed by
    # the document-level submit listener), so a submitted form can only be an
    # injected one — and form targets are NOT covered by connect-src. The
    # nginx $csp_ui (release repo deploy/nginx/*.conf.template) carries the
    # same two directives: keep the spelling identical.
    "form-action 'none'; "
    # Nothing embeds plugins; stated explicitly rather than inheriting
    # default-src 'self'.
    "object-src 'none'; "
    # issue #16 W4-06: browser-level DOM XSS backstop. Every string-to-markup
    # / string-to-script sink now goes through a Trusted Types policy; a bare
    # string assigned to innerHTML / srcdoc / Worker / Function throws
    # instead of rendering. Policy names are the ones web/src/js/trusted.js
    # creates (`dompurify` is created by DOMPurify itself for the Markdown
    # preview). Keep this list byte-identical to TRUSTED_TYPES_POLICY_NAMES
    # and to check-csp-policy.py CONTRACT — the release nginx $csp_ui needs
    # the same two directives.
    "require-trusted-types-for 'script'; "
    "trusted-types dompurify omt-html omt-sandbox-srcdoc omt-sandbox-worker omt-blob-worker omt-debug-eval"
)


def page_script_hashes(html):
    hashes = set()
    for block in SCRIPT_BLOCK_RE.findall(html) + AGENT_FRAME_RE.findall(html):
        digest = hashlib.sha256(block.encode('utf-8')).digest()
        hashes.add("'sha256-%s'" % base64.b64encode(digest).decode('ascii'))
    return sorted(hashes)


def build_meta(html, path):
    hashes = page_script_hashes(html)
    if not hashes:
        sys.stderr.write('inject-csp-meta: no inline script blocks found in %s\n' % path)
        sys.exit(1)
    policy = POLICY_DIRECTIVES.format(hashes=' '.join(hashes))
    return ('    <meta http-equiv="Content-Security-Policy"'
            ' content="omt-csp-v1; %s">\n' % policy)


def inject(path, check=False):
    with open(path, 'r', encoding='utf-8') as f:
        html = f.read()
    meta = build_meta(html, path)
    if META_MARKER_RE.search(html):
        updated = META_MARKER_RE.sub(meta, html, count=1)
    else:
        m = VIEWPORT_RE.search(html)
        if m and m.start() < html.find('</head>'):
            updated = html[:m.end()] + '\n' + meta.rstrip('\n') + html[m.end():]
        elif '<head>' in html:
            updated = html.replace('<head>', '<head>\n' + meta.rstrip('\n'), 1)
        elif '</head>' in html:
            updated = html.replace('</head>', meta + '</head>', 1)
        else:
            sys.stderr.write('inject-csp-meta: %s has no <head>\n' % path)
            sys.exit(1)
    if check:
        if updated != html:
            sys.stderr.write('inject-csp-meta: %s is missing a current CSP meta — run make assemble\n' % path)
            sys.exit(1)
        return False
    if updated != html:
        with open(path, 'w', encoding='utf-8') as f:
            f.write(updated)
    return updated != html


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--static-dir', default=STATIC_DIR)
    ap.add_argument('--check', action='store_true',
                    help='verify the meta is current instead of writing (CI gate)')
    args = ap.parse_args()

    changed = False
    for page in PAGES:
        path = os.path.join(args.static_dir, page)
        if not os.path.isfile(path):
            sys.stderr.write('inject-csp-meta: missing %s — run make assemble first\n' % path)
            sys.exit(1)
        changed |= inject(path, check=args.check)
    print('inject-csp-meta: %s (%s)' % (
        'check passed' if args.check else 'updated' if changed else 'already current',
        ', '.join(PAGES)))


if __name__ == '__main__':
    main()

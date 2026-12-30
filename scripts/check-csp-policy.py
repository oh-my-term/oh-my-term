#!/usr/bin/env python3
"""Pin the assembled pages' CSP directive contract (issue #2 CI gate).

The omta pages ship a static CSP whose `connect-src` deliberately keeps the
`https:` / `wss:` scheme wildcards — the server address is user-configured,
so a signed static bundle cannot know it. The shells narrow that one directive at load time
(omtn_shell::pin_entry_csp_connect_src, called from every omta_load_entry
serve); every OTHER subresource directive denies external origins outright,
which is what keeps an in-page XSS from loading external scripts/images in
the first place.

This script fails the build if anyone loosens that contract: adds
`unsafe-inline` to script-src, opens img-src to external origins, drops a
directive, or reshapes `connect-src` so the runtime pin no longer knows what
to strip. Any intentional policy change must update CONTRACT below in the
same commit — that is the point.
"""

import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
STATIC_DIR = os.path.join(REPO_ROOT, 'web', 'static')

# Every entry omtn loads locally (crates/omtn_shell.rs ALLOWED_ENTRIES) — the
# same list as scripts/inject-csp-meta.py PAGES.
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

META_RE = re.compile(
    r'<meta http-equiv="Content-Security-Policy" content="(omt-csp-v1; [^"]*)">'
)

# Directive -> expected token set. `'sha256-…'` hash tokens (per-build inline
# script allowlist) are accepted as a class. Order-independent.
CONTRACT = {
    'default-src': {"'self'"},
    'script-src': {"'self'", 'blob:', "'wasm-unsafe-eval'"},  # + any sha256-* hashes
    'style-src': {"'self'", "'unsafe-inline'"},
    'img-src': {"'self'", 'data:', 'blob:'},
    'media-src': {"'self'", 'blob:', 'omt-media:', 'http://omt-media.localhost', 'https://omt-media.localhost'},
    'frame-src': {"'self'", 'blob:'},
    'font-src': {"'self'", 'data:'},
    # THE runtime pin target: omtn_shell::pin_entry_csp_connect_src strips
    # exactly the bare scheme wildcards from this directive. If this set
    # changes, the pin (and its unit tests) must change in the same commit.
    'connect-src': {"'self'", 'https:', 'wss:', 'http://ipc.localhost', 'ipc:'},
    'worker-src': {"'self'", 'blob:', 'data:'},
    'base-uri': {"'self'"},
    # issue #16 W4-06. No page relies on a real form submission, so a
    # submitted form is an injected one; form targets are outside connect-src.
    # Mirrored verbatim by the nginx $csp_ui (release repo).
    'form-action': {"'none'"},
    'object-src': {"'none'"},
    # issue #16 W4-06. The list is the contract in web/src/js/trusted.js
    # (TRUSTED_TYPES_POLICY_NAMES); `dompurify` belongs to DOMPurify.
    'require-trusted-types-for': {"'script'"},
    'trusted-types': {'dompurify', 'omt-html', 'omt-sandbox-srcdoc',
                      'omt-sandbox-worker', 'omt-blob-worker', 'omt-debug-eval'},
}

HASH_TOKEN_RE = re.compile(r"^'sha256-[A-Za-z0-9+/=]+'$")


def parse_policy(content):
    """Return {directive: set(tokens)} from an `omt-csp-v1; …` policy string.

    A duplicated directive is a HARD ERROR even if the duplicate carries the
    expected tokens: browsers keep only the FIRST occurrence, while a naive
    dict build keeps the last — a `connect-src *;` smuggled in front would
    silently open the policy while this check still passes (codex review).
    """
    content = content.split(';', 1)[1] if content.startswith('omt-csp-v1;') else content
    directives = {}
    for part in content.split(';'):
        tokens = part.split()
        if not tokens:
            continue
        if tokens[0] in directives:
            raise ValueError('duplicated directive: %s' % tokens[0])
        directives[tokens[0]] = set(tokens[1:])
    return directives


def check_page(path):
    html = open(path, encoding='utf-8').read()
    metas = META_RE.findall(html)
    if len(metas) != 1:
        return 'expected exactly one omt-csp-v1 meta, found %d' % len(metas)
    try:
        parsed = parse_policy(metas[0])
    except ValueError as exc:
        return str(exc)

    missing = set(CONTRACT) - set(parsed)
    if missing:
        return 'missing directives: %s' % ', '.join(sorted(missing))
    extra = set(parsed) - set(CONTRACT)
    if extra:
        return 'unknown directives (update CONTRACT if intentional): %s' % ', '.join(sorted(extra))

    for directive, expected in CONTRACT.items():
        actual = parsed[directive]
        if directive == 'script-src':
            hashes = {t for t in actual if HASH_TOKEN_RE.match(t)}
            non_hashes = actual - hashes
            if non_hashes != expected:
                return '%s non-hash tokens %s != expected %s' % (
                    directive, sorted(non_hashes), sorted(expected))
            if not hashes:
                return '%s must carry at least one inline script hash' % directive
            continue
        if actual != expected:
            return '%s tokens %s != expected %s' % (
                directive, sorted(actual), sorted(expected))
    return None


def main():
    failed = False
    for page in PAGES:
        path = os.path.join(STATIC_DIR, page)
        if not os.path.isfile(path):
            sys.stderr.write('check-csp-policy: missing %s — run make assemble first\n' % path)
            sys.exit(1)
        problem = check_page(path)
        if problem:
            sys.stderr.write('check-csp-policy: %s: %s\n' % (page, problem))
            failed = True
    if failed:
        sys.stderr.write(
            'check-csp-policy: FAILED — the CSP contract changed. An intentional\n'
            'change must update CONTRACT here AND omtn_shell::pin_entry_csp_connect_src\n'
            '(plus its unit tests) in the same commit (issue #2).\n')
        sys.exit(1)
    print('check-csp-policy: contract intact (%s)' % ', '.join(PAGES))


if __name__ == '__main__':
    main()

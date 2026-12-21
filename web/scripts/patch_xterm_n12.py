#!/usr/bin/env python3
"""Apply the N12 UTF-8 interim fix to the vendored xterm 5.5.0 bundle
(gitea#8, M3) and print the patched bytes to stdout.

The bug (round7 §II.2, decision-tables §4.4): Utf8ToUtf32's interim
recovery loop tests `(n = 63 & this.interim[++o])` for truthiness — a
continuation byte whose 6-bit payload is all zeros (0x80, 0xC0-family
payloads like the second byte of U+2014 "—" = E2 80 94) reads as "no
continuation stored", so the codepoint's bit-weights shift and the
character is DROPPED when the split write completes: `A—B` chunked as
`41 E2 80` + `94 42` renders "AB".

The fix keeps the original `o` semantics (next interim slot index) but
tests the BYTE for the continuation prefix 0b10xxxxxx instead of the
payload's truthiness.

Fail-closed: the baseline sha256 must match the locked 5.5.0 bundle and
the patched marker must not already be present; anything else is an
error, never a silent unpatched cat.

Usage: python3 patch_xterm_n12.py [--check]
  --check  verify only (patch applies cleanly), print nothing.
"""
import hashlib
import sys
from pathlib import Path

WEB_ROOT = Path(__file__).resolve().parent.parent
XTERM = WEB_ROOT / "node_modules" / "@xterm" / "xterm" / "lib" / "xterm.js"

# Locked @xterm/xterm 5.5.0 bundle (package.json pins the version; this
# hash additionally pins the BYTES so a silently-refreshed lockfile can
# never ship an unreviewed bundle through the patched path).
BASELINE_SHA256 = "1f991ac3b4b283ebf96e60ae23a00a52765dd3a2e46fa6fdda9f1aab032f7495"

BUGGY = "for(;(n=63&this.interim[++o])&&o<4;)r<<=6,r|=n;"
FIXED = "for(;o<3&&128==(192&(n=this.interim[o+1]));)r<<=6,r|=63&n,++o;++o;"
MARKER = "/*omt-n12-utf8-interim*/"
# M5 (gitea#8): the patched bundle ALSO assigns the runtime capability
# marker the V2 receiver gates full on. The flag exists iff the shipped
# bytes ARE this patched decoder — a page loading any other bundle never
# sees it, so the gate cannot be satisfied by accident.
# Code review P2-9: the assignment is INSTALL-TIME — appended at the
# bundle's top level so a page that merely LOADED the certified bytes
# carries the capability. The earlier lazy form (inside the fixed loop)
# left full claims degrading to partial until some write happened to
# split a multibyte codepoint, and let one terminal's split unlock every
# other terminal on the page.
FLAG_ASSIGN = (
    MARKER
    + ";(typeof globalThis!==\'undefined\')"
    + "&&(globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__=true);"
)


def main() -> int:
    check_only = "--check" in sys.argv[1:]
    data = XTERM.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if digest != BASELINE_SHA256:
        print(
            f"patch_xterm_n12: baseline mismatch: {XTERM}\n"
            f"  expected sha256 {BASELINE_SHA256}\n"
            f"  got      sha256 {digest}\n"
            "The @xterm/xterm bundle changed — re-verify the fix against the"
            " new bytes and update BASELINE_SHA256 + the patch.",
            file=sys.stderr,
        )
        return 1
    src = data.decode("utf-8")
    count = src.count(BUGGY)
    if count == 0:
        if MARKER in src:
            print(
                "patch_xterm_n12: bundle already carries the patch marker",
                file=sys.stderr,
            )
            return 1
        print(
            "patch_xterm_n12: buggy loop not found in the baseline bundle —"
            " upstream changed shape; re-derive the patch",
            file=sys.stderr,
        )
        return 1
    if count > 1:
        print(f"patch_xterm_n12: ambiguous patch site ({count} hits)", file=sys.stderr)
        return 1
    patched = src.replace(BUGGY, FIXED + MARKER, 1)
    # Install-time capability marker at the bundle's top level (after the
    # UMD wrapper) — set the moment the page executed these bytes.
    patched += "\n" + FLAG_ASSIGN
    if check_only:
        print("patch_xterm_n12: check ok (patch applies to the baseline)")
        return 0
    sys.stdout.write(patched)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

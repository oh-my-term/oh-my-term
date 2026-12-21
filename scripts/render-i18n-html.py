#!/usr/bin/env python3
import argparse
import json
import subprocess
import re
from pathlib import Path


MARKER = "<!-- OMT_I18N_RUNTIME -->"


def strip_exports(source: str) -> str:
    return re.sub(r"^export\s+", "", source, flags=re.MULTILINE)


# Dynamic keys arrive from the native confirmation/SSH IPC replies. Keep
# their complete namespaces; literal keys elsewhere are collected from
# the whole page, including data attributes and ternaries/config objects.
PAGE_DYNAMIC_PREFIXES = {
    "index.html": (), "onboarding.html": (), "admin.html": (),
    "trusted-devices.html": (),
    "native-confirm.html": ("native_confirm_", "nc_", "settings_identity_import_"),
    "native-ssh-creds.html": ("ssh_creds_",),
}


def prune_dictionary(source: str, page: str, html: str, native_keys: str = "") -> str:
    if page not in PAGE_DYNAMIC_PREFIXES:
        return source
    match = re.search(r"const OMT_I18N_DICTIONARIES = \{.*?^\};", source, re.S | re.M)
    if not match:
        raise ValueError("i18n dictionary declaration missing")
    dictionaries = json.loads(subprocess.run(
        ["node", "-"], input=source + "\nprocess.stdout.write(JSON.stringify(OMT_I18N_DICTIONARIES));",
        text=True, capture_output=True, check=True,
    ).stdout)
    tokens = set(re.findall(r"[A-Za-z_][A-Za-z_0-9]*", html + native_keys))
    prefixes = PAGE_DYNAMIC_PREFIXES[page]
    selected = {group: {key: values for key, values in entries.items()
                        if key in tokens or key.startswith(prefixes)}
                for group, entries in dictionaries.items()}
    replacement = "const OMT_I18N_DICTIONARIES = " + json.dumps(selected, ensure_ascii=False, separators=(",", ":")) + ";"
    # Escape HTML closing sequences in translation values before inlining.
    replacement = replacement.replace("</", "<\\/")
    return source[:match.start()] + replacement + source[match.end():]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--i18n", required=True)
    args = ap.parse_args()

    src = Path(args.src).read_text()
    if MARKER not in src:
        raise SystemExit(f"{args.src}: missing {MARKER}")

    native_keys = ""
    if Path(args.src).name == "native-confirm.html":
        # ConfirmView also carries translation keys from Rust. Include every
        # literal key used by native source, plus the declared namespaces.
        crates = Path(args.src).resolve().parents[2] / "crates"
        # Source-only discovery keeps product and integrated builds identical:
        # private integration tests are overlaid into crates/*/tests there.
        native_sources = list(crates.glob("*.rs"))
        for native in ("omtn-desktop", "omtn-android"):
            native_sources.extend((crates / native / "src").rglob("*.rs"))
        native_keys = "\n".join(p.read_text() for p in sorted(native_sources))
    i18n = prune_dictionary(strip_exports(Path(args.i18n).read_text()), Path(args.src).name, src, native_keys)
    runtime = (
        "<script>\n"
        "(function(){\n"
        f"{i18n}\n"
        "window.__omtI18n = { createOmtI18n, escapeHtml, OMT_I18N_DICTIONARIES, omtFallbackT, omtModuleT, omtModuleTHtml };\n"
        "})();\n"
        "</script>"
    )
    rendered = src.replace(MARKER, runtime)
    Path(args.out).write_text(rendered)


if __name__ == "__main__":
    main()

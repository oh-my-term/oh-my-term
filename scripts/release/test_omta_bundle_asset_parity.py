#!/usr/bin/env python3
"""Parity contract: the OTA bundle asset lists must track the assemble entry set.

gitea#18: native-confirm.html was missing from all three asset lists, so the
confirm page (the blocking modal agent/CDP depend on) could never reach
existing shells through OTA. This test pins the three hand-maintained copies
— build-omta-bundle.py ASSET_ALLOWLIST, validate-omta-release.py
EXPECTED_ASSETS and the test_omta_release.py fixture mirror — to the Makefile
assemble/loader entry loop, the single spot that enumerates the assembled
stable-name pages, so the next page addition cannot be forgotten in any one
of them. Desktop-only trust UI is intentionally separate: the profile
switcher is loaded from the signed shell's embedded copy.

Constants are read via AST (not import) so this test never executes the
modules it inspects.
"""

from __future__ import annotations

import ast
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent

SHELL_BUNDLE_ONLY_HTML = {"profile-switcher.html"}


def extract_tuple_const(path: Path, name: str) -> tuple[str, ...]:
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    for node in tree.body:
        if isinstance(node, ast.Assign):
            target = node.targets[0]
        elif isinstance(node, ast.AnnAssign):
            target = node.target
        else:
            continue
        if (
            isinstance(target, ast.Name)
            and target.id == name
            and isinstance(node.value, ast.Tuple)
        ):
            for element in node.value.elts:
                if not (isinstance(element, ast.Constant) and isinstance(element.value, str)):
                    raise AssertionError(
                        f"{path.name}:{name} must be a flat tuple of string literals"
                    )
            return tuple(element.value for element in node.value.elts)
    raise AssertionError(f"{path.name}: module-level constant {name} not found")


def makefile_loader_entries(makefile: Path) -> tuple[str, ...]:
    text = makefile.read_text(encoding="utf-8")
    for match in re.finditer(r"^[ \t]*@for entry in ([^\n;]+);", text, re.MULTILINE):
        entries = tuple(match.group(1).split())
        if entries and all(entry.endswith(".html") for entry in entries):
            return entries
    raise AssertionError("Makefile: assemble/loader entry loop (.html list) not found")


def diff_label(left: tuple[str, ...], right: tuple[str, ...]) -> str:
    return f"left-only: {sorted(set(left) - set(right))}  right-only: {sorted(set(right) - set(left))}"


def main() -> None:
    build = extract_tuple_const(HERE / "build-omta-bundle.py", "ASSET_ALLOWLIST") + extract_tuple_const(
        HERE / "build-omta-bundle.py", "BUNDLE_EXTRA"
    )
    validate = extract_tuple_const(HERE / "validate-omta-release.py", "EXPECTED_ASSETS")
    fixture = extract_tuple_const(HERE / "test_omta_release.py", "EXPECTED_ASSETS")

    assert build == validate, (
        "ASSET_ALLOWLIST and EXPECTED_ASSETS diverge — a bundle could carry an "
        f"asset the validator rejects (or vice versa): {diff_label(build, validate)}"
    )
    assert build == fixture, (
        "test_omta_release EXPECTED_ASSETS must mirror ASSET_ALLOWLIST exactly "
        f"(order included — the fixture drives the bundle byte layout): {diff_label(build, fixture)}"
    )

    entries = set(makefile_loader_entries(REPO_ROOT / "Makefile"))
    allowlist_html = frozenset(name for name in build if name.endswith(".html"))
    assert SHELL_BUNDLE_ONLY_HTML <= entries, "the profile switcher must be built into the shell"
    assert not (allowlist_html & SHELL_BUNDLE_ONLY_HTML), (
        "the desktop profile switcher must be delivered by the signed shell only"
    )
    expected_ota_html = entries - SHELL_BUNDLE_ONLY_HTML
    if allowlist_html != expected_ota_html:
        raise AssertionError(
            "OTA bundle html set diverges from the Makefile assemble/loader "
            f"entries: makefile-only {sorted(expected_ota_html - allowlist_html)} "
            f"bundle-only {sorted(allowlist_html - expected_ota_html)} — add new OTA pages "
            "to the Makefile entry loop AND all three asset lists"
        )
    assert set(build) - allowlist_html <= {"omt-mobile-icon.png", "ui/omt-mobile-icon.png", "LICENSE"}, (
        f"unexpected non-html bundle assets: {sorted(set(build) - allowlist_html)}"
    )

    print("test_omta_bundle_asset_parity: all tests passed")


if __name__ == "__main__":
    sys.exit(main())

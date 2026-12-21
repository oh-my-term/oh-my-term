#!/usr/bin/env python3
"""One-shot release version bumper for `crates/omt-common/src/version.rs`.

What a manual bump used to touch, every time:
  1. the constant line itself,
  2. the trailing `// <ver>: <note>.` changelog comment (prepend new entry),
  3. both tauri.conf.json `version` fields (must equal PROJECT, pinned by
     scripts/release/test_mobile_tauri_version_contract.py),
  4. `make assemble` (the assembled page carries __OMT_WEB_ASSETS_VERSION__).

This script does 1-3 in one shot and can chain 4. It never decrements: an
explicit version must be strictly greater than the current one, and `KEY`
without `=VERSION` bumps the patch segment.

Usage:
  python3 scripts/release/bump_version.py --dry-run \
      --bump WEB_ASSETS --bump PROJECT \
      --note WEB_ASSETS='quota paywall copy fix' \
      --note PROJECT='ships WEB_ASSETS 3.70.23'
  python3 scripts/release/bump_version.py WEB_ASSETS=3.70.23 PROJECT=3.85.1 \
      --note WEB_ASSETS='...' [--assemble]

Exit code 0 on success; non-zero with a message on any refusal (nothing is
written unless every requested change validates).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

# Test seam: point at a fabricated repo tree (see test_bump_version.py).
REPO_ROOT = Path(os.environ.get("OMT_REPO_ROOT", "")) if os.environ.get("OMT_REPO_ROOT") else Path(__file__).resolve().parents[2]
VERSION_RS = REPO_ROOT / "crates" / "omt-common" / "src" / "version.rs"
# Since the 2026-09-15 repo split the shell crates live in the omtn repo.
# OMTN_REPO_ROOT points there; unset, it falls back to REPO_ROOT so the
# single-root test seam keeps working.
OMTN_ROOT = Path(os.environ.get("OMTN_REPO_ROOT", "")) if os.environ.get("OMTN_REPO_ROOT") else REPO_ROOT
# Both shells pin their bundle version to PROJECT (desktop sync is convention
# from b6ae0d2e; android is enforced by test_mobile_tauri_version_contract.py).
TAURI_CONFS = (
    OMTN_ROOT / "crates" / "omtn-desktop" / "tauri.conf.json",
    OMTN_ROOT / "crates" / "omtn-android" / "tauri.conf.json",
)
# The iOS project pins CFBundleShortVersionString to PROJECT (enforced by
# test_mobile_ios_contract.py). It was missed in the 3.85.0 bump — the exact
# drift this sync list exists to prevent.
IOS_PROJECT_YML = OMTN_ROOT / "crates" / "omtn-android" / "gen" / "apple" / "project.yml"


def display(path: Path) -> str:
    """Path for messages: relative when it lives under a known root (the
    omtn repo sits outside REPO_ROOT since the split), absolute otherwise."""
    for root in (REPO_ROOT, OMTN_ROOT):
        try:
            return str(path.relative_to(root))
        except ValueError:
            continue
    return str(path)

BUMPABLE_KEYS = (
    "WEB_ASSETS",
    "PROTOCOL",
    "CLIENT",
    "PROJECT",
    "HOLDER",
    "LAUNCHER_CONTRACT",
)


def parse_version(text: str) -> tuple[int, int, int]:
    parts = text.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        raise ValueError(f"version must be X.Y.Z numeric, got: {text}")
    return tuple(int(p) for p in parts)  # type: ignore[return-value]


def parse_constants(source: str) -> dict[str, str]:
    found: dict[str, str] = {}
    for key in BUMPABLE_KEYS:
        m = re.search(rf'^pub const {re.escape(key)}: &str = "([^"]*)";', source, re.M)
        if not m:
            raise ValueError(f"could not parse {key} from version.rs")
        found[key] = m.group(1)
    return found


def bump_patch(version: str) -> str:
    x, y, z = parse_version(version)
    return f"{x}.{y}.{z + 1}"


def apply_note(line: str, new_version: str, note: str) -> str:
    """Prepend `<new>: <note>.` to the constant's trailing changelog comment."""
    note = note.strip().rstrip()
    if not note.endswith((".", "!", "?")):
        note += "."
    entry = f"{new_version}: {note}"
    m = re.match(r'^(pub const \w+: &str = "[^"]*";)( //.*)?$', line)
    if not m:
        raise ValueError(f"unrecognized version.rs line shape: {line!r}")
    decl, existing = m.group(1), m.group(2)
    if existing:
        # `// <old text>` -> `// <new entry> <old text>`
        return f"{decl} // {entry} {existing[3:].lstrip()}"
    return f"{decl} // {entry}"


def replace_constant(source: str, key: str, new_version: str, note: str | None) -> str:
    pattern = re.compile(
        rf'^(pub const {re.escape(key)}: &str = "([^"]*)";.*)$', re.M
    )
    m = pattern.search(source)
    if not m:
        raise ValueError(f"could not find {key} line in version.rs")
    line = m.group(1)
    # Always swap the literal first; the note prefix then references the NEW
    # version in the changelog entry.
    line = re.sub(rf'"{re.escape(m.group(2))}";', f'"{new_version}";', line, count=1)
    if note:
        line = apply_note(line, new_version, note)
    return source[: m.start()] + line + source[m.end() :]


def sync_tauri_conf(path: Path, old_project: str, new_project: str) -> str:
    """Return the rewritten file text; refuse unexpected current versions."""
    text = path.read_text(encoding="utf-8")
    conf = json.loads(text)
    current = conf.get("version")
    if current != old_project:
        raise ValueError(
            f"{display(path)}: version is {current!r}, expected the "
            f"current PROJECT {old_project!r} — resolve by hand before bumping"
        )
    if current == new_project:
        return text
    # Surgical single-field replace: json.dumps would reformat the whole file.
    replaced, n = re.subn(
        rf'("version":\s*"){re.escape(old_project)}(")',
        rf"\g<1>{new_project}\g<2>",
        text,
        count=1,
    )
    if n != 1:
        raise ValueError(f"{display(path)}: version field not found")
    return replaced


def sync_ios_project_yml(path: Path, old_project: str, new_project: str) -> str:
    """Same contract as sync_tauri_conf, for project.yml's YAML field."""
    text = path.read_text(encoding="utf-8")
    m = re.search(r"CFBundleShortVersionString:\s*(\S+)", text)
    if not m:
        raise ValueError(f"{display(path)}: CFBundleShortVersionString not found")
    if m.group(1) != old_project:
        raise ValueError(
            f"{display(path)}: CFBundleShortVersionString is {m.group(1)!r}, "
            f"expected the current PROJECT {old_project!r} — resolve by hand before bumping"
        )
    if old_project == new_project:
        return text
    replaced, n = re.subn(
        rf"(CFBundleShortVersionString:\s*){re.escape(old_project)}\b",
        rf"\g<1>{new_project}",
        text,
        count=1,
    )
    if n != 1:
        raise ValueError(f"{display(path)}: version field not found")
    return replaced


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "specs",
        nargs="*",
        metavar="KEY[=X.Y.Z]",
        help="constant to bump; bare KEY bumps the patch segment",
    )
    parser.add_argument(
        "--note",
        action="append",
        default=[],
        metavar="KEY=TEXT",
        help="changelog entry prepended to the constant's trailing comment",
    )
    parser.add_argument(
        "--assemble",
        action="store_true",
        help="run `make assemble` after writing (re-stamps the committed page)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="print the planned changes without writing anything",
    )
    args = parser.parse_args()

    notes: dict[str, str] = {}
    for item in args.note:
        key, sep, text = item.partition("=")
        if not sep or not text.strip():
            parser.error(f"--note expects KEY=TEXT, got: {item}")
        if key not in BUMPABLE_KEYS:
            parser.error(f"unknown constant: {key}")
        notes[key] = text

    source = VERSION_RS.read_text(encoding="utf-8")
    current = parse_constants(source)

    planned: dict[str, str] = {}
    for spec in args.specs:
        key, sep, explicit = spec.partition("=")
        if key not in BUMPABLE_KEYS:
            parser.error(f"unknown constant: {key}")
        if sep:
            new = explicit
            try:
                if parse_version(new) <= parse_version(current[key]):
                    parser.error(
                        f"{key}: {new} must be strictly greater than current "
                        f"{current[key]}"
                    )
            except ValueError as exc:
                parser.error(str(exc))
        else:
            new = bump_patch(current[key])
        if key in planned and planned[key] != new:
            parser.error(f"{key} specified twice with different versions")
        planned[key] = new

    if not planned:
        parser.error("nothing to bump: pass KEY or KEY=X.Y.Z")

    for key, new in planned.items():
        if parse_version(new) <= parse_version(current[key]):
            parser.error(f"{key}: {new} must be strictly greater than current {current[key]}")

    # Validate everything (tauri sync included) before any write.
    new_source = source
    for key, new in planned.items():
        new_source = replace_constant(new_source, key, new, notes.get(key))

    project_changes = "PROJECT" in planned
    conf_rewrites: dict[Path, str] = {}
    if project_changes:
        for conf in TAURI_CONFS:
            try:
                conf_rewrites[conf] = sync_tauri_conf(conf, current["PROJECT"], planned["PROJECT"])
            except (ValueError, json.JSONDecodeError) as exc:
                sys.exit(f"bump_version: {exc}")
        try:
            conf_rewrites[IOS_PROJECT_YML] = sync_ios_project_yml(
                IOS_PROJECT_YML, current["PROJECT"], planned["PROJECT"]
            )
        except ValueError as exc:
            sys.exit(f"bump_version: {exc}")

    rel = VERSION_RS.relative_to(REPO_ROOT)
    for key, new in planned.items():
        suffix = f"  ({notes[key].strip()[:60]})" if key in notes else ""
        print(f"bump_version: {rel}: {key} {current[key]} -> {new}{suffix}")
    for conf in conf_rewrites:
        print(f"bump_version: {display(conf)}: version -> {planned['PROJECT']}")

    if args.dry_run:
        print("bump_version: dry run, nothing written")
        return

    VERSION_RS.write_text(new_source, encoding="utf-8")
    for conf, text in conf_rewrites.items():
        conf.write_text(text, encoding="utf-8")

    if args.assemble:
        # Re-stamps web/static/terminal.html with the new WEB_ASSETS version.
        subprocess.run(["make", "assemble"], cwd=REPO_ROOT, check=True)
        print("bump_version: remember to commit the re-assembled web/static/")


if __name__ == "__main__":
    main()

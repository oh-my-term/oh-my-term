#!/usr/bin/env python3
"""Extract and emit bilingual (zh/en) changelogs for release manifests.

Reads ``dist/notes/<bucket>.md`` (``## English -> ### Changes`` and
``## 中文 -> ### 变更``), falling back to the current version's trailing
comment in ``crates/omt-common/src/version.rs`` for ``zh`` when notes have
not been filled yet.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

COMMENT_RE = re.compile(r"<!--.*?-->", re.S)


def _extract_subsection(body: str, section_heading: str, sub_heading: str) -> str:
    sec = re.search(
        rf"^##[ \t]+{re.escape(section_heading)}[ \t]*$(.*?)(?=^##[ \t]+|\Z)",
        body,
        re.M | re.S,
    )
    if not sec:
        return ""
    sub = re.search(
        rf"^###[ \t]+{re.escape(sub_heading)}[ \t]*$(.*?)(?=^###[ \t]+|^##[ \t]+|\Z)",
        sec.group(1),
        re.M | re.S,
    )
    if not sub:
        return ""
    cleaned = COMMENT_RE.sub("", sub.group(1)).strip()
    return cleaned


def extract_bilingual_from_notes(notes_path: Path) -> dict[str, str]:
    """Return non-empty ``{"en": ..., "zh": ...}`` extracted from a bucket note."""
    if not notes_path.is_file():
        return {}
    body = notes_path.read_text(encoding="utf-8")
    en = _extract_subsection(body, "English", "Changes")
    zh = _extract_subsection(body, "中文", "变更")
    out: dict[str, str] = {}
    if zh:
        out["zh"] = zh
    if en:
        out["en"] = en
    return out


def extract_version_rs_zh_note(version_rs: Path, key: str) -> str:
    if not version_rs.is_file():
        return ""
    text = version_rs.read_text(encoding="utf-8")
    m = re.search(
        rf'^pub const {re.escape(key)}: &str = "([^"]+)";(?:[ \t]*//[ \t]*(.*))?$',
        text,
        re.M,
    )
    if not m:
        return ""
    value, comment = m.group(1), (m.group(2) or "").strip()
    if not comment:
        return ""
    seg = re.match(rf"{re.escape(value)}:\s*(.*)", comment)
    if not seg:
        return ""
    return re.split(r"\s+\d+\.\d+\.\d+\s*:", seg.group(1), maxsplit=1)[0].strip()


def resolve_changelog(
    notes_paths: list[Path],
    version_rs: Path | None = None,
    version_key: str = "PROJECT",
) -> dict[str, str]:
    merged: dict[str, str] = {}
    for p in notes_paths:
        cl = extract_bilingual_from_notes(p)
        for lang in ("zh", "en"):
            if lang not in merged and cl.get(lang):
                merged[lang] = cl[lang]
        if "zh" in merged and "en" in merged:
            break
    if "zh" not in merged and version_rs is not None:
        fallback = extract_version_rs_zh_note(version_rs, version_key)
        if fallback:
            merged["zh"] = fallback
    return merged


def write_omta_changelog(
    *,
    version: str,
    changelog: dict[str, str],
    output: Path,
) -> bool:
    if not changelog:
        return False
    doc = {
        "schema_version": 1,
        "artifact": "omta-changelog",
        "version": version,
        "changelog": changelog,
    }
    body = json.dumps(doc, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(body)
    output.chmod(0o644)
    return True


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build signed-ready bilingual changelog JSON.")
    parser.add_argument("--version", required=True)
    parser.add_argument("--notes", action="append", default=[], help="dist/notes/<bucket>.md path(s)")
    parser.add_argument("--version-rs", default="crates/omt-common/src/version.rs")
    parser.add_argument("--version-key", default="WEB_ASSETS")
    parser.add_argument("--output", required=True)
    parser.add_argument("--require-bilingual", action="store_true")
    args = parser.parse_args(argv)

    notes_paths = [Path(p) for p in args.notes]
    cl = resolve_changelog(notes_paths, Path(args.version_rs), args.version_key)
    if args.require_bilingual and not (cl.get("zh") and cl.get("en")):
        print(
            f"release-changelog: both zh and en sections are required (got keys={sorted(cl)})",
            file=sys.stderr,
        )
        return 2
    if not cl:
        print("release-changelog: no changelog entries found — skipped")
        return 0
    out = Path(args.output)
    write_omta_changelog(version=args.version, changelog=cl, output=out)
    print(f"release-changelog: wrote {out} (langs={','.join(sorted(cl))})")
    return 0


if __name__ == "__main__":
    sys.exit(main())

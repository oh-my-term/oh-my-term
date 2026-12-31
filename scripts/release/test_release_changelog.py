#!/usr/bin/env python3
"""Unit tests for bilingual release changelog extraction and embedding."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_changelog  # noqa: E402


def test_extract_bilingual_from_notes():
    with tempfile.TemporaryDirectory() as tmp:
        note = Path(tmp) / "omta.md"
        note.write_text(
            "<!-- omt-notes train PROJECT=5.14.2 CLIENT=5.14.2 WEB_ASSETS=5.14.2 -->\n"
            "## English\n\n"
            "### Changes\n\n"
            "- Added bilingual changelogs.\n"
            "- Improved offline device status.\n\n"
            "### Release info\n\n"
            "Train versions...\n\n"
            "## 中文\n\n"
            "### 变更\n\n"
            "- 新增双语更新日志预览。\n"
            "- 优化离线设备状态展示。\n\n"
            "### 发布信息\n\n"
            "列车版本...\n",
            encoding="utf-8",
        )
        cl = release_changelog.extract_bilingual_from_notes(note)
        assert cl["en"] == "- Added bilingual changelogs.\n- Improved offline device status.", cl
        assert cl["zh"] == "- 新增双语更新日志预览。\n- 优化离线设备状态展示。", cl


def test_omta_changelog_cli_and_metainfo_embedding():
    with tempfile.TemporaryDirectory() as tmp:
        t = Path(tmp)
        dist = t / "dist"
        notes = dist / "notes"
        notes.mkdir(parents=True)
        (dist / "omtc-linux-amd64-v5.14.2.gz").write_bytes(b"bin")
        version_rs = t / "version.rs"
        version_rs.write_text(
            'pub const PROTOCOL: &str = "3.32.0";\n'
            'pub const CLIENT: &str = "5.14.2";\n'
            'pub const PROJECT: &str = "5.14.2";\n'
            'pub const HOLDER: &str = "2.1.24";\n',
            encoding="utf-8",
        )
        (notes / "omtn.md").write_text(
            "## English\n### Changes\n- English note\n## 中文\n### 变更\n- 中文说明\n",
            encoding="utf-8",
        )
        meta_out = dist / "metainfo.json"
        subprocess.run(
            [
                sys.executable,
                str(HERE / "build-metainfo.py"),
                "--dist", str(dist),
                "--version-rs", str(version_rs),
                "--output", str(meta_out),
                "--generated-at", "2027-01-01T00:00:00Z",
                "--git-commit", "deadbeef",
            ],
            check=True,
        )
        meta = json.loads(meta_out.read_text(encoding="utf-8"))
        assert meta["changelog"] == {"en": "- English note", "zh": "- 中文说明"}, meta

        cl_out = dist / "omta-v5.14.2.changelog.json"
        subprocess.run(
            [
                sys.executable,
                str(HERE / "release_changelog.py"),
                "--version", "5.14.2",
                "--notes", str(notes / "omtn.md"),
                "--output", str(cl_out),
                "--require-bilingual",
            ],
            check=True,
        )
        doc = json.loads(cl_out.read_text(encoding="utf-8"))
        assert doc == {
            "artifact": "omta-changelog",
            "changelog": {"en": "- English note", "zh": "- 中文说明"},
            "schema_version": 1,
            "version": "5.14.2",
        }, doc


if __name__ == "__main__":
    test_extract_bilingual_from_notes()
    test_omta_changelog_cli_and_metainfo_embedding()
    print("test_release_changelog: all tests passed")

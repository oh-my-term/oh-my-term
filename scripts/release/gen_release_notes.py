#!/usr/bin/env python3
"""Generate the per-component bilingual release notes (D2).

The repo rule (AGENTS.md, 2026-09-20) requires every component release note
to be fully bilingual; release_notes() used to emit English-only text and the
Chinese half was patched in after the fact with `gh release edit` (the 4.2.12
publish). Notes are now BUILD PRODUCTS: ``make dist-notes`` (run inside
dist-full / dist-server) writes ``dist/notes/<bucket>.md`` and
publish-github-release.py refuses to publish any bucket whose note lacks a
non-empty ``## English`` / ``## 中文`` section or still carries a
``<!-- FILL`` placeholder.

What is generated per bucket:

  - mechanical info (train versions, tag, download URL shape, verification,
    sibling channels) — templated in both languages;
  - the Chinese changelog — extracted from the version constant's trailing
    note comment in version.rs (written at bump time per the repo rule);
  - the English changelog — a ``<!-- FILL:EN -->`` placeholder the operator
    replaces before publishing. The file is regenerated when its English
    section is still unfilled OR the embedded train marker moved (a new
    train invalidates the previous edit); a human-edited file for the SAME
    train is never clobbered.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

VERSION_FILE = "crates/omt-common/src/version.rs"
NOTES_SUBDIR = "notes"
BUCKETS = ("omts", "omtc", "omta", "omtn")
COMPONENT_VERSION_KEY = {
    "omts": "PROJECT",
    "omtc": "CLIENT",
    "omta": "WEB_ASSETS",
    "omtn": "PROJECT",
}
COMPONENT_REPO = {
    "omts": "oh-my-term/release-omts",
    "omtc": "oh-my-term/release-omtc",
    "omta": "oh-my-term/release-omta",
    "omtn": "oh-my-term/release-omtn",
}
COMPONENT_BLURB_EN = {
    "omts": "omts — the relay/API server (Linux binary), the deploy receipt "
            "binding every hash of this train to its source commit",
    "omtc": "omtc for every platform (gz-compressed, each with an "
            "inline-signed manifest), metainfo.json and the installers "
            "(the standalone omtc-launcher binary was retired, gitea#29)",
    "omta": "the omta page/update-channel trio (bundle + manifests, the "
            "GitHub variant pinning this repo's own tag)",
    "omtn": "omtn app bundles (Windows / macOS / Linux / Android APK / iOS IPA)",
}
COMPONENT_BLURB_ZH = {
    "omts": "omts——中继/API 服务器（Linux 二进制）、把本列车每个产物的哈希绑定到源码"
            "提交的部署回执",
    "omtc": "各平台 omtc（gz 压缩，各自带内联签名 manifest）、metainfo.json 与安装器"
            "（独立 omtc-launcher 二进制已退役，gitea#29）",
    "omta": "omta 页面/更新通道三件套（bundle + manifests，GitHub 变体钉在本仓自身 tag）",
    "omtn": "omtn 全平台客户端（Windows / macOS / Linux / Android APK / iOS IPA）",
}
TRAIN_MARKER_RE = re.compile(
    r"^<!-- omt-notes train PROJECT=(\S+) CLIENT=(\S+) WEB_ASSETS=(\S+) -->$", re.M
)


def parse_constants(text: str) -> dict[str, tuple[str, str]]:
    """version constant -> (value, current-version note from the trailing
    comment). The comment accumulates one note per historical version
    (``4.2.11: …. 4.2.10: …``); only the CURRENT version's segment belongs
    in this train's note."""
    out: dict[str, tuple[str, str]] = {}
    for key in ("PROJECT", "CLIENT", "WEB_ASSETS"):
        m = re.search(
            rf'^pub const {key}: &str = "([^"]+)";(?:[ \t]*//[ \t]*(.*))?$',
            text, re.M,
        )
        if not m:
            raise SystemExit(f"gen-release-notes: cannot parse {key} from version.rs")
        value, comment = m.group(1), (m.group(2) or "").strip()
        note = ""
        if comment:
            seg = re.match(rf"{re.escape(value)}:\s*(.*)", comment)
            if seg:
                note = re.split(r"\s+\d+\.\d+\.\d+\s*:", seg.group(1), maxsplit=1)[0].strip()
        out[key] = (value, note)
    return out


def english_section_filled(body: str) -> bool:
    """True when the operator already replaced the English placeholder with
    real content (the ``### Changes`` sub-block, not the mechanical text
    around it)."""
    m = re.search(r"^## English[ \t]*$(.*?)(?=^## |\Z)", body, re.M | re.S)
    if not m:
        return False
    sub = re.search(r"^### Changes[ \t]*$(.*?)(?=^###|^## |\Z)", m.group(1), re.M | re.S)
    if not sub:
        return False
    content = re.sub(r"<!-- FILL[^>]*-->", "", sub.group(1)).strip()
    return bool(content)


def train_marker(project: str, client: str, web: str) -> str:
    return f"<!-- omt-notes train PROJECT={project} CLIENT={client} WEB_ASSETS={web} -->"


def render(bucket: str, versions: dict[str, tuple[str, str]], git_commit: str) -> str:
    project, _ = versions["PROJECT"]
    client, _ = versions["CLIENT"]
    web, web_note = versions["WEB_ASSETS"]
    key = COMPONENT_VERSION_KEY[bucket]
    version = versions[key][0]
    note = versions[key][1]
    siblings_en = "\n".join(
        f"- {COMPONENT_REPO[b]} (v{versions[COMPONENT_VERSION_KEY[b]][0]})"
        for b in sorted(BUCKETS) if b != bucket
    )
    siblings_zh = "\n".join(
        f"- {COMPONENT_REPO[b]}（v{versions[COMPONENT_VERSION_KEY[b]][0]}）"
        for b in sorted(BUCKETS) if b != bucket
    )
    zh_note = note or "<!-- FILL:ZH — version.rs 没有本版本备注；bump 时应写明，再填到这里 -->"
    zh_note = re.sub(rf"^{re.escape(version)}:\s*", "", zh_note)
    return f"""{train_marker(project, client, web)}
{COMPONENT_BLURB_EN[bucket]}.

## English

### Changes

<!-- FILL:EN — replace this placeholder with the English changelog (user-visible changes: trigger + effect); internal/test-only work may be one summary line -->

### Release info

Train versions: PROJECT {project}, CLIENT {client}, WEB_ASSETS {web} (source {git_commit[:12]}). This release is tagged v{version} — the component's own version.

Latest download URL shape: https://github.com/{COMPONENT_REPO[bucket]}/releases/latest/download/<artifact>. Verify a download against SHA256SUMS.txt; every binary also ships an inline-signed <artifact>.manifest.json.

Sibling component channels of this train:
{siblings_en}

Production-signed Android APK and iOS IPA packages are distributed alongside desktop bundles in oh-my-term/release-omtn (and via Google Play / App Store).

## 中文

### 变更

{zh_note}

### 发布信息

列车版本：PROJECT {project}、CLIENT {client}、WEB_ASSETS {web}（源码 {git_commit[:12]}）。本 release 打 v{version} 标签——组件自身版本。

最新下载 URL 形态：https://github.com/{COMPONENT_REPO[bucket]}/releases/latest/download/<artifact>。下载后用 SHA256SUMS.txt 校验；每个二进制都带内联签名的 <artifact>.manifest.json。

本列车兄弟组件通道：
{siblings_zh}

正式签名的 Android APK 与 iOS IPA 随桌面端一并发布在 oh-my-term/release-omtn（同时继续通过 Google Play / App Store 分发）。
"""


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Generate dist/notes/<bucket>.md bilingual release notes.")
    ap.add_argument("--dist", default="dist")
    ap.add_argument("--version-file", default=VERSION_FILE)
    ap.add_argument("--git-commit", default="",
                    help="source commit of the train (falls back to git rev-parse HEAD)")
    args = ap.parse_args(argv)

    vf = Path(args.version_file)
    if not vf.is_file():
        raise SystemExit(f"gen-release-notes: {vf} not found (run from the integrated view)")
    versions = parse_constants(vf.read_text())

    git_commit = args.git_commit
    if not git_commit:
        # The train's public-repo commit, exactly what was integrated: the
        # view's sources lock pins it (the view's own git HEAD is the RELEASE
        # repo, whose commit is not what metainfo carries).
        import json
        import subprocess
        lock = Path("sources.lock.json")
        if lock.is_file():
            try:
                git_commit = json.loads(lock.read_text())["sources"]["oh-my-term"]["commit"]
            except (KeyError, ValueError):
                pass
        if not git_commit:
            probe = subprocess.run(
                ["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=False
            )
            git_commit = probe.stdout.strip() if probe.returncode == 0 else "unknown"

    notes_dir = Path(args.dist) / NOTES_SUBDIR
    notes_dir.mkdir(parents=True, exist_ok=True)
    marker = train_marker(
        versions["PROJECT"][0], versions["CLIENT"][0], versions["WEB_ASSETS"][0]
    )
    for bucket in BUCKETS:
        path = notes_dir / f"{bucket}.md"
        if path.is_file():
            body = path.read_text()
            existing_marker = TRAIN_MARKER_RE.search(body)
            if not english_section_filled(body) or existing_marker is None \
                    or existing_marker.group(0) != marker:
                why = (
                    "English section still unfilled" if not english_section_filled(body)
                    else "train moved since the file was written"
                )
                print(f"gen-release-notes: regenerating {path} ({why})")
            else:
                print(f"gen-release-notes: keeping {path} (human-edited for THIS train)")
                continue
        path.write_text(render(bucket, versions, git_commit))
        print(f"gen-release-notes: wrote {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

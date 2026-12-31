#!/usr/bin/env python3
"""Generate dist/metainfo.json (schema v2) from the current dist/ tree.

Invoked by `make dist`. Output is deterministic (sort_keys + compact
separators) so commits / rsync diffs are reviewable. Requires only the
standard library.

Schema v2 (2026-04-23, deployment-refactor PR 5):
  - Versioned binary keys (``omtc-linux-amd64-v3.26.0``, …) with
    per-entry ``manifest`` + ``platform`` fields.
  - Top-level ``install_sh`` pointing at the versioned installer.
  - Top-level ``git_commit`` identifying the exact source revision used
    to build the signed metainfo.

"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_changelog import resolve_changelog

# Matches the versioned binary names produced by `make dist` at PR 5+.
# The optional `.gz` suffix is the gzip form — since drop-bare
# (docs/plans/drop-bare-omtc.md) omtc publishes gz-only (dist-omtc-gz
# removes the bare intermediate). The omtc-launcher binary was retired
# (gitea#29: the slot bootstrap lives inside omtc now), so launcher
# names intentionally do NOT match — a leftover in dist/ is invisible to
# the catalog instead of riding into it.
VERSIONED_BINARY = re.compile(
    r"^omtc-(?P<os>linux|windows|darwin)-(?P<arch>amd64|arm64|armv7)"
    r"-v(?P<ver>\d+\.\d+\.\d+)(?:\.exe)?(?:\.gz)?$"
)
VERSIONED_DESKTOP_APP = re.compile(
    r"^omtn-desktop-(?P<os>windows|macos)-(?P<arch>amd64|arm64)"
    r"-v(?P<ver>\d+\.\d+\.\d+)(?:\.zip|\.app\.tar\.gz)$"
)
VERSIONED_ANDROID_APP = re.compile(r"^omtn-android-v(?P<ver>\d+\.\d+\.\d+)\.apk$")
VERSIONED_IOS_APP = re.compile(r"^omtn-ios-v(?P<ver>\d+\.\d+\.\d+)\.ipa$")

# Map file-name tokens to the structured `platform` field. Artifact
# filenames use the conventional Rust target token "darwin", but Rust's
# std::env::consts::OS reports "macos"; metainfo must match the runtime key.
OS_ARCH_TO_PLATFORM = {
    ("linux", "amd64"): "linux/amd64",
    ("linux", "arm64"): "linux/arm64",
    ("linux", "armv7"): "linux/armv7",
    ("windows", "amd64"): "windows/amd64",
    ("windows", "arm64"): "windows/arm64",
    ("darwin", "amd64"): "macos/amd64",
    ("darwin", "arm64"): "macos/arm64",
}

def parse_versions(version_rs: Path) -> dict[str, str]:
    """Pull the four `pub const NAME: &str = "X.Y.Z";` constants from version.rs."""
    text = version_rs.read_text()
    out: dict[str, str] = {}
    for key in ("PROTOCOL", "CLIENT", "PROJECT", "HOLDER"):
        m = re.search(rf'pub const {key}: &str = "([^"]+)";', text)
        if not m:
            sys.exit(f"build-metainfo: could not find {key} in {version_rs}")
        out[key] = m.group(1)
    return out


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def platform_for(filename: str) -> str:
    m = VERSIONED_BINARY.match(filename)
    if m:
        key = (m.group("os"), m.group("arch"))
        if key not in OS_ARCH_TO_PLATFORM:
            sys.exit(f"build-metainfo: unsupported os/arch combo: {key}")
        return OS_ARCH_TO_PLATFORM[key]
    desktop = VERSIONED_DESKTOP_APP.match(filename)
    if desktop:
        return f"{desktop.group('os')}/{desktop.group('arch')}"
    if VERSIONED_ANDROID_APP.match(filename):
        return "android/arm64"
    if VERSIONED_IOS_APP.match(filename):
        return "ios/arm64"
    sys.exit(f"build-metainfo: unrecognised binary name: {filename}")


def generated_at_for(path: Path) -> str:
    return _dt.datetime.fromtimestamp(
        path.stat().st_mtime,
        tz=_dt.timezone.utc,
    ).strftime("%Y-%m-%dT%H:%M:%SZ")


def build_binaries(dist_dir: Path, current_version: str, project_version: str) -> dict[str, dict]:
    """Emit metainfo entries for binaries whose version equals
    ``current_version`` only.

    Older versioned artifacts often linger in ``dist/`` so historical
    ``install-vX.Y.Z.sh`` scripts stay resolvable. The metainfo, however,
    is the operator-controlled "what's current" channel — exactly one
    version per platform — so we filter here. Without this filter the
    BTreeMap-ordered lookup in
    ``omtc_lib::metainfo_upgrade::plan_metainfo_upgrade`` picks
    the lexicographically-first key and silently downgrades omtc.
    """
    binaries: dict[str, dict] = {}
    if not dist_dir.exists():
        sys.exit(f"build-metainfo: dist directory missing: {dist_dir}")
    for entry in sorted(os.listdir(dist_dir)):
        m = VERSIONED_BINARY.match(entry)
        desktop = VERSIONED_DESKTOP_APP.match(entry)
        mobile = VERSIONED_ANDROID_APP.match(entry)
        ios_app = VERSIONED_IOS_APP.match(entry)
        include = False
        manifest = ""
        if m:
            if m.group("ver") != current_version:
                continue  # Stale artifact for a non-current version.
            include = True
            manifest = f"{entry}.manifest.json"
        elif desktop:
            if desktop.group("ver") != project_version:
                continue
            include = True
        elif mobile and mobile.group("ver") == project_version:
            include = True
        elif ios_app and ios_app.group("ver") == project_version:
            include = True
        else:
            continue  # Skip unversioned legacy copies + manifests + install.sh + non-published app assets.
        full = dist_dir / entry
        if not include or not full.is_file():
            continue
        binaries[entry] = {
            "sha256": sha256_file(full),
            "size": full.stat().st_size,
            "manifest": manifest,
            "platform": platform_for(entry),
            "generated_at": generated_at_for(full),
        }
    if not binaries:
        sys.exit(
            "build-metainfo: no binaries matching CLIENT version "
            f"{current_version} in {dist_dir}; did `make dist` succeed?"
        )
    return binaries


def build_metainfo(
    dist_dir: Path,
    version_rs: Path,
    generated_at: str,
    git_commit: str,
    notes_paths: list[Path] | None = None,
) -> dict:
    versions = parse_versions(version_rs)
    binaries = build_binaries(dist_dir, versions["CLIENT"], versions["PROJECT"])
    doc = {
        "schema_version": 2,
        "project_version": versions["PROJECT"],
        "client_version": versions["CLIENT"],
        "generated_at": generated_at,
        "git_commit": git_commit,
        # Older schema-v2 readers require these keys.
        "ui": {"entry": {"terminal": "", "admin": "", "trusted_devices": ""}, "sha256": {}},
        "install_sh": f"install-v{versions['CLIENT']}.sh",
        "binaries": binaries,
    }
    candidates = notes_paths if notes_paths is not None else [
        dist_dir / "notes" / "omtn.md",
        dist_dir / "notes" / "omtc.md",
    ]
    changelog = resolve_changelog(candidates, version_rs, "PROJECT")
    if changelog:
        doc["changelog"] = changelog
    return doc


def resolve_git_commit(explicit: str | None) -> str:
    if explicit:
        return explicit
    proc = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--dist",
        default="dist",
        help="dist/ directory containing the built binaries (default: dist)",
    )
    parser.add_argument(
        "--version-rs",
        default="crates/omt-common/src/version.rs",
        help="path to version.rs (default: crates/omt-common/src/version.rs)",
    )
    parser.add_argument(
        "--output",
        default=None,
        help="output path (default: <dist>/metainfo.json)",
    )
    parser.add_argument(
        "--generated-at",
        default=None,
        help="override timestamp (default: current UTC). Useful for reproducible fixtures.",
    )
    parser.add_argument(
        "--git-commit",
        default=None,
        help="override git commit hash (default: git rev-parse HEAD)",
    )
    parser.add_argument(
        "--notes",
        action="append",
        default=None,
        help="optional dist/notes/<bucket>.md path(s) for bilingual changelog extraction",
    )
    parser.add_argument(
        "--pretty",
        action="store_true",
        help="emit indented JSON instead of the default compact form.",
    )
    args = parser.parse_args()

    dist = Path(args.dist).resolve()
    version_rs = Path(args.version_rs).resolve()
    output = Path(args.output) if args.output else dist / "metainfo.json"

    generated_at = args.generated_at or _dt.datetime.now(
        _dt.timezone.utc
    ).strftime("%Y-%m-%dT%H:%M:%SZ")
    git_commit = resolve_git_commit(args.git_commit)
    notes_paths = [Path(p).resolve() for p in args.notes] if args.notes else None

    metainfo = build_metainfo(dist, version_rs, generated_at, git_commit, notes_paths=notes_paths)

    if args.pretty:
        text = json.dumps(metainfo, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    else:
        # Compact canonical form. Matches the inline-signature canonical JSON
        # bytes emitted by `omt_common::canonical_json::canonicalize`.
        text = (
            json.dumps(metainfo, separators=(",", ":"), sort_keys=True, ensure_ascii=False)
            + "\n"
        )

    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(text)

    print(
        f"build-metainfo: wrote {output} "
        f"(schema_version=2 client={metainfo['client_version']} "
        f"project={metainfo['project_version']} "
        f"binaries={len(metainfo['binaries'])})"
    )


if __name__ == "__main__":
    main()

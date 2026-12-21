#!/usr/bin/env python3
"""Unit-ish tests for scripts/release/build-metainfo.py (schema v2).

Exercises two concerns:
  1. The emitter produces JSON that parses back via `json.loads` AND —
     crucially — via the Rust side's `serde_json::from_str::<Metainfo>()`
     (guarded by a companion Rust test loading the same fixture).
  2. Given a small fake `dist/` directory, the output matches
     a golden file byte-for-byte. The golden sample is committed so any
     format drift surfaces in code review immediately.

Run:  python3 scripts/release/test_build_metainfo.py

Exit code 0 on success; non-zero (and noisy stderr) on any failure.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
SCRIPT = HERE / "build-metainfo.py"
FIXTURE_OUT_DIR = REPO_ROOT / "crates" / "omt-common" / "tests" / "fixtures"
FIXTURE_PATH = FIXTURE_OUT_DIR / "metainfo_v2_sample.json"
FIXED_MTIME = 1776934800  # 2026-04-23T09:00:00Z


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def fake_version_rs(tmp: Path) -> Path:
    """Write a minimal version.rs stub with fixed constants."""
    v = tmp / "version.rs"
    v.write_text(
        'pub const PROTOCOL: &str = "3.16.0";\n'
        'pub const CLIENT: &str = "3.26.0";\n'
        'pub const PROJECT: &str = "3.26.0";\n'
        'pub const HOLDER: &str = "1.0.0";\n'
        'pub const LAUNCHER_CONTRACT: &str = "1.0.0";\n'
    )
    return v


def prepare_dist(dist: Path) -> dict[str, bytes]:
    """Create fake binaries with known content.

    Includes both current-version files (3.26.0 — matches the fake
    version.rs) and stale older-version files (3.20.0). Only the
    current-version files should appear in the emitted metainfo —
    historical artifacts may stay on disk so versioned `install-vX.sh`
    scripts keep working, but the operator-controlled upgrade channel
    only ever advertises one version per platform.
    """
    dist.mkdir(parents=True, exist_ok=True)
    files: dict[str, bytes] = {
        "omtc-linux-amd64-v3.26.0": b"L_AMD64_BIN_PAYLOAD",
        "omtc-linux-amd64-v3.26.0.gz": b"L_AMD64_BIN_GZIP_TWIN",
        "omtc-linux-arm64-v3.26.0": b"L_ARM64_BIN_PAYLOAD",
        "omtc-linux-arm64-v3.26.0.gz": b"L_ARM64_BIN_GZIP_TWIN",
        "omtc-linux-armv7-v3.26.0": b"L_ARMV7_BIN_PAYLOAD",
        "omtc-linux-armv7-v3.26.0.gz": b"L_ARMV7_BIN_GZIP_TWIN",
        "omtc-windows-amd64-v3.26.0.exe": b"W_AMD64_BIN_PAYLOAD",
        "omtc-windows-amd64-v3.26.0.exe.gz": b"W_AMD64_BIN_GZIP_TWIN",
        "omtc-darwin-arm64-v3.26.0": b"D_ARM64_BIN_PAYLOAD",
        "omtc-darwin-arm64-v3.26.0.gz": b"D_ARM64_BIN_GZIP_TWIN",
        "omtn-desktop-windows-amd64-v3.26.0.zip": b"DESKTOP_WINDOWS_ZIP",
        "omtn-desktop-macos-arm64-v3.26.0.app.tar.gz": b"DESKTOP_MAC_TGZ",
        "omtn-android-v3.26.0.apk": b"MOBILE_ANDROID_APK",
    }
    stale: dict[str, bytes] = {
        "omtc-linux-amd64-v3.20.0": b"OLD_L_AMD64_BIN",
        "omtc-windows-amd64-v3.20.0.exe": b"OLD_W_AMD64_BIN",
        "omtn-android-v3.20.0.apk": b"OLD_MOBILE_ANDROID_APK",
    }
    for name, body in {**files, **stale}.items():
        path = dist / name
        path.write_bytes(body)
        os.utime(path, (FIXED_MTIME, FIXED_MTIME))
    # An unversioned stray file that MUST be ignored.
    stray = dist / "omtc-linux-amd64"
    stray.write_bytes(b"stray-unversioned")
    os.utime(stray, (FIXED_MTIME, FIXED_MTIME))
    # A leftover launcher artifact (retired, gitea#29) that MUST stay
    # invisible to the catalog — the emitter's regex deliberately does not
    # match launcher names, so a stale dist/ file cannot ride into it.
    launcher_stray = dist / "omtc-launcher-linux-amd64-v3.26.0.gz"
    launcher_stray.write_bytes(b"RETIREMENT_LEFTOVER")
    os.utime(launcher_stray, (FIXED_MTIME, FIXED_MTIME))
    return files


def run_emitter(
    dist: Path,
    version_rs: Path,
    out: Path,
    git_commit: str,
) -> None:
    subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "--dist",
            str(dist),
            "--version-rs",
            str(version_rs),
            "--output",
            str(out),
            "--generated-at",
            "2026-04-23T09:00:00Z",
            "--git-commit",
            git_commit,
        ],
        check=True,
        cwd=REPO_ROOT,
    )


def assert_eq(name: str, got, want) -> None:
    if got != want:
        sys.exit(f"FAIL {name}: got={got!r} want={want!r}")


def test_emitter_roundtrips_and_matches_shape() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        dist = tmp / "dist"
        version_rs = fake_version_rs(tmp)

        bins = prepare_dist(dist)
        out = tmp / "metainfo.json"
        git_commit = "0123456789abcdef0123456789abcdef01234567"

        run_emitter(dist, version_rs, out, git_commit)

        text = out.read_text()
        parsed = json.loads(text)

        assert_eq("schema_version", parsed["schema_version"], 2)
        assert_eq("project_version", parsed["project_version"], "3.26.0")
        assert_eq("client_version", parsed["client_version"], "3.26.0")
        assert_eq("git_commit", parsed["git_commit"], git_commit)
        assert_eq("install_sh", parsed["install_sh"], "install-v3.26.0.sh")

        # Every versioned binary must be present, keyed by filename.
        assert_eq(
            "binaries keys",
            sorted(parsed["binaries"].keys()),
            sorted(bins.keys()),
        )
        # Stray unversioned file must NOT appear.
        if "omtc-linux-amd64" in parsed["binaries"]:
            sys.exit("FAIL: unversioned stray file leaked into metainfo")

        # Retired launcher leftover must NOT appear (gitea#29).
        if any(name.startswith("omtc-launcher-") for name in parsed["binaries"]):
            sys.exit("FAIL: retired launcher artifact leaked into metainfo")

        # Stale older-version artifacts on disk must NOT appear.
        # The metainfo is the operator-controlled "current channel",
        # one version per platform; historical files stay on disk to
        # keep `install-vX.Y.Z.sh` scripts resolvable, but they are
        # never advertised here.
        for stale_key in (
            "omtc-linux-amd64-v3.20.0",
            "omtc-windows-amd64-v3.20.0.exe",
        ):
            if stale_key in parsed["binaries"]:
                sys.exit(f"FAIL: stale-version {stale_key} leaked into metainfo")

        # Platform + size + sha per entry.
        for name, body in bins.items():
            e = parsed["binaries"][name]
            assert_eq(f"{name}.size", e["size"], len(body))
            assert_eq(f"{name}.sha256", e["sha256"], sha256_bytes(body))
            assert_eq(f"{name}.generated_at", e["generated_at"], "2026-04-23T09:00:00Z")
            expected_manifest = "" if name.startswith("omtn-") else f"{name}.manifest.json"
            assert_eq(f"{name}.manifest", e["manifest"], expected_manifest)
            if "linux-amd64" in name:
                assert_eq(f"{name}.platform", e["platform"], "linux/amd64")
            elif "linux-arm64" in name:
                assert_eq(f"{name}.platform", e["platform"], "linux/arm64")
            elif "linux-armv7" in name:
                assert_eq(f"{name}.platform", e["platform"], "linux/armv7")
            elif "windows-amd64" in name:
                assert_eq(f"{name}.platform", e["platform"], "windows/amd64")
            elif "darwin-arm64" in name:
                assert_eq(f"{name}.platform", e["platform"], "macos/arm64")
            elif "android" in name:
                assert_eq(f"{name}.platform", e["platform"], "android/arm64")

        if "omtn-android-v3.20.0.apk" in parsed["binaries"]:
            sys.exit("FAIL: stale Android app artifact leaked into metainfo")
        if "omtn-android-v3.26.0.aab" in parsed["binaries"]:
            sys.exit("FAIL: Android .aab should not be published in metainfo")

        assert_eq("ui.sha256", parsed["ui"]["sha256"], {})
        assert not any(parsed["ui"]["entry"].values())
        # Compact output (no indentation newlines inside the JSON value).
        inner = text.rstrip("\n")
        if re.search(r"\n\s+", inner):
            sys.exit("FAIL: output is not compact (contains indentation)")

        print("test_emitter_roundtrips_and_matches_shape: PASS")


def check_or_write_fixture(write: bool = False) -> None:
    """Verify (or regenerate with --write-fixture) the committed golden fixture."""
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        dist = tmp / "dist"
        version_rs = fake_version_rs(tmp)
        prepare_dist(dist)
        out = tmp / "metainfo.json"
        run_emitter(
            dist,
            version_rs,
            out,
            "0123456789abcdef0123456789abcdef01234567",
        )
        generated = out.read_text()
        if write:
            FIXTURE_OUT_DIR.mkdir(parents=True, exist_ok=True)
            FIXTURE_PATH.write_text(generated)
            print(f"write_fixture: wrote {FIXTURE_PATH}")
        elif FIXTURE_PATH.is_file():
            existing = FIXTURE_PATH.read_text()
            if existing != generated:
                sys.exit(
                    f"FAIL: {FIXTURE_PATH} drifted from emitter output "
                    "(run test_build_metainfo.py --write-fixture to refresh)"
                )


def main() -> None:
    if not SCRIPT.is_file():
        sys.exit(f"cannot find emitter script: {SCRIPT}")
    test_emitter_roundtrips_and_matches_shape()
    check_or_write_fixture(write="--write-fixture" in sys.argv)
    print("test_build_metainfo: all checks passed")


if __name__ == "__main__":
    main()

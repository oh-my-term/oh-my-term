#!/usr/bin/env python3
"""Contract tests for the opt-in desktop build records.

`record_desktop_build.py` (producer, called by the make targets) and
`publish-github-release.py` (consumer) form one gate: a receipt-exempt
desktop artifact only publishes when the dist/ build record names THIS train
with matching hashes. Both halves are pinned here — including the roundtrip
"same bytes pass / patched bytes refuse".
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
RECORDER = HERE / "record_desktop_build.py"

spec = importlib.util.spec_from_file_location(
    "publish_github_release", HERE / "publish-github-release.py"
)
pub = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pub)

PROJECT = "3.86.30"
PROD_KEY = "A" * 43 + "="
DEV_KEY = "B" * 43 + "="


def write(path: Path, content: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    return path


def run_record(args: list[str], env: dict) -> subprocess.CompletedProcess:
    merged = {k: v for k, v in os.environ.items()
              if k not in ("OMTA_RELEASE_PUBKEY_B64", "OMT_RELEASE_PUBKEY_B64",
                           "OMT_ALLOW_DEV_RELEASE_KEY",
                           "OMT_REQUIRE_PRODUCTION_SIGNING")}
    merged.update(env)
    return subprocess.run(
        [sys.executable, str(RECORDER), *args],
        capture_output=True, text=True, check=False, env=merged,
    )


class RecordDesktopBuildTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dist = write(Path(tmp.name) / "dist", b"").parent
        self.elf = write(self.dist / f"omtn-desktop-linux-amd64-v{PROJECT}",
                         b"linux-desktop-elf")
        self.digest = hashlib.sha256(self.elf.read_bytes()).hexdigest()

    # -- producer --------------------------------------------------------
    def test_linux_record_pins_train_artifact_and_key(self):
        proc = run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT, "--artifact", str(self.elf)],
            {"OMTA_RELEASE_PUBKEY_B64": PROD_KEY},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads((self.dist / pub.LINUX_BUILD_RECORD).read_text())
        self.assertEqual(record["project_version"], PROJECT)
        self.assertEqual(record["family"], "omtn-desktop-linux")
        self.assertEqual(record["release_pubkey_b64"], PROD_KEY)
        self.assertFalse(record["dev_release_key"])
        self.assertEqual(record["artifacts"],
                         [{"name": self.elf.name, "sha256": self.digest}])
        self.assertTrue(record["built_at"].endswith("Z"))

    def test_linux_dev_fallback_is_recorded(self):
        (self.dist / f"omtn-desktop-linux-amd64-v{PROJECT}").unlink()
        elf = write(self.dist / f"omtn-desktop-linux-amd64-v{PROJECT}", b"dev-elf")
        proc = run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT, "--artifact", str(elf)],
            {"OMT_ALLOW_DEV_RELEASE_KEY": "1"},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads((self.dist / pub.LINUX_BUILD_RECORD).read_text())
        self.assertTrue(record["dev_release_key"])
        self.assertEqual(record["release_pubkey_b64"], "")

    def test_second_arch_merges_into_the_same_train_record(self):
        # dist-desktop-linux-amd64 then dist-desktop-linux-arm64: both runs
        # call this script; the second must KEEP the first's entry or the
        # publisher's per-artifact hash check fails on the overwritten arch.
        arm64 = write(self.dist / f"omtn-desktop-linux-arm64-v{PROJECT}",
                      b"arm64-elf")
        for elf in (self.elf, arm64):
            proc = run_record(
                ["--dist", str(self.dist), "--family", "linux",
                 "--project-version", PROJECT, "--artifact", str(elf)],
                {"OMTA_RELEASE_PUBKEY_B64": PROD_KEY},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads((self.dist / pub.LINUX_BUILD_RECORD).read_text())
        self.assertEqual(
            sorted(entry["name"] for entry in record["artifacts"]),
            sorted([self.elf.name, arm64.name]),
        )
        digests = {entry["name"]: entry["sha256"] for entry in record["artifacts"]}
        self.assertEqual(digests[arm64.name],
                         hashlib.sha256(arm64.read_bytes()).hexdigest())
        # a record from ANOTHER train is replaced, not merged
        stale = self.dist / pub.LINUX_BUILD_RECORD
        stale.write_text(json.dumps({
            "schema_version": 1, "family": "omtn-desktop-linux",
            "project_version": "8.8.8",
            "artifacts": [{"name": "omtn-desktop-linux-amd64-v8.8.8",
                           "sha256": "0" * 64}],
        }))
        proc = run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT, "--artifact", str(self.elf)],
            {"OMTA_RELEASE_PUBKEY_B64": PROD_KEY},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads(stale.read_text())
        self.assertEqual([entry["name"] for entry in record["artifacts"]],
                         [self.elf.name])

    def test_linux_without_any_pin_refused(self):
        proc = run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT, "--artifact", str(self.elf)],
            {},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("no release pin to record", proc.stderr)

    def test_missing_artifact_refused(self):
        proc = run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT,
             "--artifact", str(self.dist / "omtn-desktop-linux-amd64-v9.9.9")],
            {"OMTA_RELEASE_PUBKEY_B64": PROD_KEY},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("is missing", proc.stderr)

    def test_macos_record_merges_signing_record_and_consumes_it(self):
        bundle = write(self.dist / f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz",
                       b"macos-bundle")
        signing = write(self.dist / "omtn-desktop-macos.signing.json", json.dumps({
            "schema_version": 1, "family": "omtn-desktop-macos",
            "signing_mode": "developer-id+notarized", "notarized": True,
            "signed_at": "2026-09-18T00:00:00Z",
        }).encode())
        proc = run_record(
            ["--dist", str(self.dist), "--family", "macos",
             "--project-version", PROJECT, "--artifact", str(bundle),
             "--signing-record", str(signing)],
            {"OMT_REQUIRE_PRODUCTION_SIGNING": "1"},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads((self.dist / pub.MACOS_BUILD_RECORD).read_text())
        self.assertEqual(record["signing_mode"], "developer-id+notarized")
        self.assertTrue(record["notarized"])
        self.assertTrue(record["production_signing_required"])
        self.assertEqual(record["project_version"], PROJECT)
        self.assertEqual(record["artifacts"][0]["sha256"],
                         hashlib.sha256(bundle.read_bytes()).hexdigest())
        self.assertFalse(signing.exists(),
                         "the signing record must be consumed by the merge")

    def test_macos_without_signing_record_refused(self):
        bundle = write(self.dist / f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz",
                       b"macos-bundle")
        proc = run_record(
            ["--dist", str(self.dist), "--family", "macos",
             "--project-version", PROJECT, "--artifact", str(bundle)],
            {},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("--signing-record", proc.stderr)

    # -- roundtrip with the publisher's gate ------------------------------
    def record_linux(self):
        return run_record(
            ["--dist", str(self.dist), "--family", "linux",
             "--project-version", PROJECT, "--artifact", str(self.elf)],
            {"OMTA_RELEASE_PUBKEY_B64": PROD_KEY},
        )

    def test_roundtrip_accepts_the_recorded_bytes(self):
        self.assertEqual(self.record_linux().returncode, 0)
        record = pub.check_desktop_build_record(
            self.dist, pub.LINUX_BUILD_RECORD, "omtn-desktop-linux",
            PROJECT, [self.elf.name])
        pub.verify_desktop_linux_build_record(
            self.dist, [self.elf.name], PROJECT, PROD_KEY)
        self.assertEqual(record["project_version"], PROJECT)

    def test_roundtrip_refuses_bytes_changed_after_the_build(self):
        self.assertEqual(self.record_linux().returncode, 0)
        self.elf.write_bytes(b"linux-desktop-elf patched-after-build")
        with self.assertRaisesRegex(pub.PublishError, "drifted from its build record"):
            pub.check_desktop_build_record(
                self.dist, pub.LINUX_BUILD_RECORD, "omtn-desktop-linux",
                PROJECT, [self.elf.name])

    def test_roundtrip_refuses_another_train(self):
        self.assertEqual(self.record_linux().returncode, 0)
        with self.assertRaisesRegex(pub.PublishError, "another train"):
            pub.check_desktop_build_record(
                self.dist, pub.LINUX_BUILD_RECORD, "omtn-desktop-linux",
                "3.86.29", [self.elf.name])

    def test_roundtrip_refuses_a_foreign_shell_key(self):
        self.assertEqual(self.record_linux().returncode, 0)
        with self.assertRaisesRegex(pub.PublishError, "different release key"):
            pub.verify_desktop_linux_build_record(
                self.dist, [self.elf.name], PROJECT, DEV_KEY)

    def test_roundtrip_refuses_a_missing_record(self):
        with self.assertRaisesRegex(pub.PublishError, "no build record"):
            pub.check_desktop_build_record(
                self.dist, pub.LINUX_BUILD_RECORD, "omtn-desktop-linux",
                PROJECT, [self.elf.name])

    def test_macos_signing_gate(self):
        bundle = write(self.dist / f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz",
                       b"macos-bundle")
        signing = write(self.dist / "omtn-desktop-macos.signing.json", json.dumps({
            "schema_version": 1, "family": "omtn-desktop-macos",
            "signing_mode": "adhoc", "notarized": False,
        }).encode())
        proc = run_record(
            ["--dist", str(self.dist), "--family", "macos",
             "--project-version", PROJECT, "--artifact", str(bundle),
             "--signing-record", str(signing)],
            {},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        with self.assertRaisesRegex(pub.PublishError, "AD-HOC"):
            pub.verify_desktop_macos_signing(self.dist, [bundle.name], PROJECT)

    def test_makefile_targets_stamp_their_records(self):
        makefile = (HERE.parent.parent / "packaging/native.mk").read_text()
        for needle in (
            "record_desktop_build.py --dist dist --family linux",
            "record_desktop_build.py --dist dist --family macos",
            "--signing-record dist/omtn-desktop-macos.signing.json",
        ):
            self.assertIn(needle, makefile, needle)


if __name__ == "__main__":
    unittest.main()

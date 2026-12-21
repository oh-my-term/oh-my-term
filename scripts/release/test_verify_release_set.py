#!/usr/bin/env python3
"""Contract tests for scripts/release/verify_release_set.py (#1 D)."""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

spec = importlib.util.spec_from_file_location(
    "verify_release_set", HERE / "verify_release_set.py")
vrs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(vrs)

import release_manifest  # noqa: E402


def make_keypair():
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    key = Ed25519PrivateKey.generate()
    pem = key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption())
    raw = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    return pem, base64.b64encode(raw).decode()


class VerifyReleaseSetTest(unittest.TestCase):
    def setUp(self):
        import os
        self._env = os.environ.get("OMT_RELEASE_PUBKEY_B64")
        self.pem, self.pubkey_b64 = make_keypair()
        os.environ["OMT_RELEASE_PUBKEY_B64"] = self.pubkey_b64
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        # A minimal staged train: two buckets, one shared asset, a receipt.
        # Real lock shape: `release` is a TOP-LEVEL key parallel to
        # `sources` (the release repo commit rides the deploy receipt, not
        # the manifest's sources map).
        (self.root / "sources.lock.json").write_text(json.dumps({
            "release": {"commit": "b" * 40},
            "sources": {"oh-my-term": {"commit": "a" * 40}, "omta": {"commit": "c" * 40}}}))
        self.dist = self.root / "dist"
        self.dist.mkdir()
        (self.dist / "omts-linux-amd64-v1.0.0").write_bytes(b"omts-elf")
        (self.dist / "omta-update.json").write_bytes(b"{}")
        (self.dist / "deploy-receipt-v1.0.0.json").write_bytes(b"receipt-bytes")
        (self.dist / ".deploy-ready.json").write_bytes(b"receipt-bytes")
        self.staged = {
            "omts": {
                "omts-linux-amd64-v1.0.0": b"omts-elf",
                "deploy-receipt-v1.0.0.json": b"receipt-bytes",
            },
            "omta": {"omta-update.json": b"{}"},
        }
        self.key_path = self.root / "signing.pem"
        self.key_path.write_bytes(self.pem)
        self.versions = {"PROJECT": "1.0.0", "CLIENT": "1.0.0", "WEB_ASSETS": "1.0.0"}
        self.component_repos = {"omts": "oh-my-term/release-omts", "omta": "oh-my-term/release-omta"}
        self.version_key = {"omts": "PROJECT", "omta": "WEB_ASSETS"}

    def tearDown(self):
        import os
        if self._env is None:
            os.environ.pop("OMT_RELEASE_PUBKEY_B64", None)
        else:
            os.environ["OMT_RELEASE_PUBKEY_B64"] = self._env

    def build_manifest(self) -> bytes:
        return release_manifest.build_release_manifest(
            self.staged, self.versions, self.root, self.key_path,
            self.component_repos, self.version_key, "deploy-receipt-v1.0.0.json")

    def verify(self, *extra):
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(self.build_manifest())
        return subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest), *extra],
            capture_output=True, text=True)

    def test_happy_path_with_dist(self):
        proc = self.verify("--dist-dir", str(self.dist))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("3 assets listed, 3 verified", proc.stdout)

    def test_dot_receipt_only_shape_passes(self):
        (self.dist / "deploy-receipt-v1.0.0.json").unlink()
        proc = self.verify("--dist-dir", str(self.dist))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("3 assets listed, 3 verified", proc.stdout)

    def test_tampered_asset_refuses(self):
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(self.build_manifest())
        (self.dist / "omta-update.json").write_bytes(b"tampered")
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest), "--dist-dir", str(self.dist)],
            capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("omta-update.json", proc.stderr)

    def test_tampered_manifest_signature_refuses(self):
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(self.build_manifest())
        doc = json.loads(manifest.read_bytes())
        doc["train"]["PROJECT"] = "9.9.9"  # edited after signing
        manifest.write_text(json.dumps(doc))
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest)],
            capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("signature verification failed", proc.stderr)

    def test_wrong_trusted_pubkey_refuses(self):
        other_pem, other_b64 = make_keypair()
        proc = self.verify("--pubkey-b64", other_b64)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("differs from the trusted pubkey", proc.stderr)

    def test_missing_dist_file_refuses(self):
        (self.dist / "omta-update.json").unlink()
        proc = self.verify("--dist-dir", str(self.dist))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("dist is missing omta-update.json", proc.stderr)

    def test_receipt_digest_mismatch_refuses(self):
        # Both receipt shapes present, .deploy-ready.json re-anchored after
        # publish → the disagreement with the signed digest must fail.
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(self.build_manifest())
        (self.dist / ".deploy-ready.json").write_bytes(b"other-receipt")
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest), "--dist-dir", str(self.dist)],
            capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("deploy receipt digest mismatch", proc.stderr)

    def test_wrong_tag_refuses(self):
        # SAR must-fix 2 pin: a tags entry that contradicts train.<key>
        # must be REFUSED. (The full-slug keys matter — a short-name lookup
        # silently passes wrong tags because None is tolerated for absent.)
        body = release_manifest.build_manifest_body(
            self.staged, self.versions, self.root, self.component_repos,
            self.version_key, "deploy-receipt-v1.0.0.json")
        body["tags"]["oh-my-term/release-omta"] = "v9.9.9-wrong"
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(
            release_manifest._canonical(
                release_manifest.sign_bytes(body, self.key_path)) + b"\n")
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest)],
            capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("tags[oh-my-term/release-omta]", proc.stderr)

    def test_schema_version_mismatch_refuses(self):
        body = release_manifest.build_manifest_body(
            self.staged, self.versions, self.root, self.component_repos,
            self.version_key, "deploy-receipt-v1.0.0.json")
        body["schema_version"] = 99
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(
            release_manifest._canonical(
                release_manifest.sign_bytes(body, self.key_path)) + b"\n")
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify_release_set.py"),
             "--manifest", str(manifest)],
            capture_output=True, text=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("unsupported manifest schema", proc.stderr)

    def test_manifest_lists_receipt_digest(self):
        manifest = self.root / "release-manifest.json"
        manifest.write_bytes(self.build_manifest())
        doc = json.loads(manifest.read_bytes())
        self.assertEqual(
            doc["deploy_receipt"]["sha256"],
            hashlib.sha256(b"receipt-bytes").hexdigest())


if __name__ == "__main__":
    unittest.main(verbosity=2)

#!/usr/bin/env python3
"""Regression tests for the signed omta release artifact pipeline."""

from __future__ import annotations

import base64
import hashlib
import json
import os
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization


HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
BUNDLE_SCRIPT = HERE / "build-omta-bundle.py"
MANIFEST_SCRIPT = HERE / "build-omta-manifest.py"
VALIDATOR_SCRIPT = HERE / "validate-omta-release.py"
SIGN_SCRIPT = HERE / "sign-manifest.sh"

EXPECTED_ASSETS = (
    "admin.html",
    "index.html",
    "native-confirm.html",
    "native-ssh-creds.html",
    "oauth-callback.html",
    "omt-mobile-icon.png",
    "onboarding.html",
    "terminal.html",
    "trusted-devices.html",
    "ui/omt-mobile-icon.png",
    # The product license rides in every bundle (issue oh-my-term#2); the
    # file content is the release repo's root LICENSE.
    "LICENSE",
)


def run(*args: object, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(arg) for arg in args],
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def prepare_static(root: Path) -> None:
    for index, name in enumerate(EXPECTED_ASSETS):
        if name == "LICENSE":
            continue  # bundle-only member: comes from the project root, not static
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(f"asset-{index}-{name}\n".encode())

    # These are build by-products or residues and must never enter omta.
    (root / ".gitkeep").write_text("")
    (root / "terminal.deadbeef.html").write_text("hashed duplicate")
    (root / "stale-debug.log").write_text("residue")


def build_bundle(source: Path, output: Path) -> subprocess.CompletedProcess[str]:
    return run(
        sys.executable,
        BUNDLE_SCRIPT,
        "--source",
        source,
        "--output",
        output,
    )


def tar_entries(bundle: Path) -> list[tarfile.TarInfo]:
    with tarfile.open(bundle, "r:gz") as archive:
        return archive.getmembers()


def test_bundle_is_strict_and_deterministic() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        static = tmp / "static"
        prepare_static(static)
        first = tmp / "first.tar.gz"
        second = tmp / "second.tar.gz"

        cp = build_bundle(static, first)
        assert cp.returncode == 0, cp.stderr

        # Source mtimes, residue contents, and output name do not affect bytes.
        for path in static.rglob("*"):
            if path.is_file():
                os.utime(path, (1_900_000_000, 1_900_000_000))
        (static / "stale-debug.log").write_text("different ignored residue")
        cp = build_bundle(static, second)
        assert cp.returncode == 0, cp.stderr
        assert first.read_bytes() == second.read_bytes()
        assert stat.S_IMODE(first.stat().st_mode) == 0o644

        entries = tar_entries(first)
        assert [entry.name for entry in entries] == [*EXPECTED_ASSETS, "FILES.sha256"]
        for entry in entries:
            assert entry.isfile()
            assert entry.mode == 0o644
            assert entry.mtime == 0
            assert entry.uid == 0 and entry.gid == 0
            assert entry.uname == "" and entry.gname == ""

        with tarfile.open(first, "r:gz") as archive:
            checksums = archive.extractfile("FILES.sha256").read().decode()
            expected_lines = []
            for name in EXPECTED_ASSETS:
                # LICENSE comes from the release repo, not the static dir
                payload = (static / name).read_bytes() if (static / name).is_file() \
                    else (HERE.parent.parent / "LICENSE").read_bytes()
                expected_lines.append(f"{hashlib.sha256(payload).hexdigest()}  {name}\n")
            assert checksums == "".join(expected_lines)

    print("  PASS: deterministic strict omta bundle")


def test_bundle_requires_every_allowlisted_asset() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        static = tmp / "static"
        prepare_static(static)
        (static / "onboarding.html").unlink()
        cp = build_bundle(static, tmp / "bundle.tar.gz")
        assert cp.returncode != 0
        assert "onboarding.html" in cp.stderr

    print("  PASS: missing allowlisted asset rejected")


def write_keypair(tmp: Path) -> tuple[Path, Path, str]:
    private_key = Ed25519PrivateKey.generate()
    key_path = tmp / "release-key.pem"
    key_path.write_bytes(
        private_key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    raw_pubkey = private_key.public_key().public_bytes(
        serialization.Encoding.Raw,
        serialization.PublicFormat.Raw,
    )
    next_key_path = tmp / "next-pubkey.raw"
    next_key_path.write_bytes(raw_pubkey)
    return key_path, next_key_path, base64.b64encode(raw_pubkey).decode("ascii")


def test_manifest_and_validator_roundtrip() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        static = tmp / "static"
        dist = tmp / "dist"
        dist.mkdir()
        prepare_static(static)
        version = "3.41.3"
        bundle = dist / f"omta-v{version}.tar.gz"
        assert build_bundle(static, bundle).returncode == 0
        key_path, next_key_path, pubkey_b64 = write_keypair(tmp)
        version_manifest = dist / f"omta-v{version}.manifest.json"

        cp = run(
            sys.executable,
            MANIFEST_SCRIPT,
            "--bundle",
            bundle,
            "--version",
            version,
            "--built-at",
            "1785580800",
            "--min-omtn-contract",
            "2",
            "--next-pubkey-path",
            next_key_path,
            "--output",
            version_manifest,
        )
        assert cp.returncode == 0, cp.stderr
        unsigned = json.loads(version_manifest.read_text())
        assert unsigned == {
            "artifact": "omta",
            "schema_version": 1,
            "version": version,
            "built_at": 1785580800,
            "bundle_format": 1,
            "bundle": {
                "url": bundle.name,
                "sha256": hashlib.sha256(bundle.read_bytes()).hexdigest(),
                "size": bundle.stat().st_size,
            },
            "min_omtn_contract": 2,
            "next_pubkey": pubkey_b64,
            "next_pubkey_hash": hashlib.sha256(next_key_path.read_bytes()).hexdigest(),
        }

        cp = run(SIGN_SCRIPT, key_path, version_manifest)
        assert cp.returncode == 0, cp.stderr
        stable = dist / "omta-update.json"
        stable.write_bytes(version_manifest.read_bytes())

        cp = run(
            sys.executable,
            VALIDATOR_SCRIPT,
            "--dist-dir",
            dist,
            "--pubkey-b64",
            pubkey_b64,
        )
        assert cp.returncode == 0, cp.stderr
        assert "signature verified" in cp.stdout
        assert json.loads(stable.read_text()) == json.loads(version_manifest.read_text())

        # Rotation is authorized by the current signing key while announcing
        # a distinct next key. Validation must continue to use the current key.
        rotated_raw = Ed25519PrivateKey.generate().public_key().public_bytes(
            serialization.Encoding.Raw,
            serialization.PublicFormat.Raw,
        )
        next_key_path.write_bytes(rotated_raw)
        cp = run(
            sys.executable,
            MANIFEST_SCRIPT,
            "--bundle",
            bundle,
            "--version",
            version,
            "--built-at",
            "1785580801",
            "--min-omtn-contract",
            "3",
            "--next-pubkey-path",
            next_key_path,
            "--output",
            version_manifest,
        )
        assert cp.returncode == 0, cp.stderr
        assert run(SIGN_SCRIPT, key_path, version_manifest).returncode == 0
        stable.write_bytes(version_manifest.read_bytes())
        cp = run(
            sys.executable,
            VALIDATOR_SCRIPT,
            "--dist-dir",
            dist,
            "--pubkey-b64",
            pubkey_b64,
        )
        assert cp.returncode == 0, cp.stderr
        assert json.loads(stable.read_text())["next_pubkey"] != pubkey_b64

        tampered = bytearray(bundle.read_bytes())
        tampered[-1] ^= 1
        bundle.write_bytes(tampered)
        cp = run(
            sys.executable,
            VALIDATOR_SCRIPT,
            "--dist-dir",
            dist,
            "--pubkey-b64",
            pubkey_b64,
        )
        assert cp.returncode != 0
        assert "sha256" in cp.stderr

    print("  PASS: omta manifest signing and validation roundtrip")


def test_prerelease_manifest_and_stable_latest_gate() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        static = tmp / "static"
        dist = tmp / "dist"
        dist.mkdir()
        prepare_static(static)
        key_path, next_key_path, pubkey_b64 = write_keypair(tmp)

        stable_ver = "5.9.0"
        stable_bundle = dist / f"omta-v{stable_ver}.tar.gz"
        assert build_bundle(static, stable_bundle).returncode == 0
        stable_manifest = dist / f"omta-v{stable_ver}.manifest.json"
        assert run(
            sys.executable, MANIFEST_SCRIPT,
            "--bundle", stable_bundle, "--version", stable_ver,
            "--built-at", "1785580800", "--min-omtn-contract", "2",
            "--next-pubkey-path", next_key_path, "--output", stable_manifest,
        ).returncode == 0
        assert run(SIGN_SCRIPT, key_path, stable_manifest).returncode == 0
        (dist / "omta-update.json").write_bytes(stable_manifest.read_bytes())

        beta_ver = "5.11.4-beta.1"
        beta_bundle = dist / f"omta-v{beta_ver}.tar.gz"
        assert build_bundle(static, beta_bundle).returncode == 0
        beta_manifest = dist / f"omta-v{beta_ver}.manifest.json"
        cp = run(
            sys.executable, MANIFEST_SCRIPT,
            "--bundle", beta_bundle, "--version", beta_ver,
            "--built-at", "1785580801", "--min-omtn-contract", "2",
            "--next-pubkey-path", next_key_path, "--output", beta_manifest,
        )
        assert cp.returncode == 0, cp.stderr
        assert run(SIGN_SCRIPT, key_path, beta_manifest).returncode == 0

        # Stable latest and pre-release coexist in one dist/: both validate cleanly.
        cp = run(sys.executable, VALIDATOR_SCRIPT, "--dist-dir", dist, "--pubkey-b64", pubkey_b64)
        assert cp.returncode == 0, cp.stderr
        cp = run(
            sys.executable, VALIDATOR_SCRIPT,
            "--dist-dir", dist, "--pubkey-b64", pubkey_b64, "--version", f"v{beta_ver}",
        )
        assert cp.returncode == 0, cp.stderr
        assert beta_ver in cp.stdout

        # Putting a pre-release into omta-update.json (latest) MUST fail closed.
        (dist / "omta-update.json").write_bytes(beta_manifest.read_bytes())
        cp = run(sys.executable, VALIDATOR_SCRIPT, "--dist-dir", dist, "--pubkey-b64", pubkey_b64)
        assert cp.returncode != 0
        assert "stable" in cp.stderr

    print("  PASS: pre-release manifest coexists with stable latest and cannot hijack omta-update.json")


def test_makefile_release_inventory() -> None:
    makefile = (REPO_ROOT / "packaging/core.mk").read_text()
    for required in (
        "dist-omta:",
        "sign-omta:",
        "validate-omta:",
        "scripts/release/build-omta-bundle.py",
        "scripts/release/build-omta-manifest.py",
        "scripts/release/sign-manifest.sh",
        "dist/omta-v$(WEB_ASSETS_VERSION).tar.gz",
        "dist/omta-v$(WEB_ASSETS_VERSION).manifest.json",
        "dist/omta-update.json",
        "OMTN_CONTRACT :=",
        "--min-omtn-contract $(OMTN_CONTRACT)",
        "OMTA_NEXT_PUBKEY_B64 ?= $(OMT_RELEASE_PUBKEY_B64)",
        "chmod 0644 dist/omta-update.json",
        "scripts/release/validate-omta-release.py",
        "dist-full: check-web-assets-drift dist",
        "dist-omta",
        "$(MAKE) validate-omta",
    ):
        assert required in makefile, f"Makefile release inventory missing {required!r}"
    # The omta OTA trio ships through the catalog-derived deploy payload:
    # deploy_payload.py must read omta-update.json (bundle url + its
    # inline-signed manifest), not a dist/omta-* glob.
    payload_script = (
        Path(__file__).resolve().parent / "deploy_payload.py"
    ).read_text()
    for required in ('"omta-update.json"', '.get("bundle", {}).get("url")'):
        assert required in payload_script, (
            f"deploy_payload.py must derive the omta trio from {required!r}"
        )
    assert "sign-omta:\n\t$(check_release_signing_key)" in makefile
    assert "@set -e; trap 'rm -f dist/.omta-next-pubkey-raw.bin' EXIT" in makefile

    print("  PASS: Makefile omta release inventory")


def test_brotli_companion_and_ci_size_budget_gate() -> None:
    with tempfile.TemporaryDirectory() as tmpstr:
        tmp = Path(tmpstr)
        static = tmp / "static"
        dist = tmp / "dist"
        dist.mkdir()
        prepare_static(static)
        version = "3.42.0"
        bundle_gz = dist / f"omta-v{version}.tar.gz"
        bundle_br = dist / f"omta-v{version}.tar.br"
        cp = run(
            sys.executable,
            BUNDLE_SCRIPT,
            "--source",
            static,
            "--output",
            bundle_gz,
            "--brotli-output",
            bundle_br,
        )
        assert cp.returncode == 0, cp.stderr
        assert bundle_br.is_file() and bundle_br.stat().st_size > 0
        key_path, next_key_path, pubkey_b64 = write_keypair(tmp)
        version_manifest = dist / f"omta-v{version}.manifest.json"
        cp = run(
            sys.executable,
            MANIFEST_SCRIPT,
            "--bundle",
            bundle_gz,
            "--brotli-bundle",
            bundle_br,
            "--version",
            version,
            "--built-at",
            "1785580900",
            "--min-omtn-contract",
            "2",
            "--next-pubkey-path",
            next_key_path,
            "--output",
            version_manifest,
        )
        assert cp.returncode == 0, cp.stderr
        cp = run(SIGN_SCRIPT, key_path, version_manifest)
        assert cp.returncode == 0, cp.stderr
        (dist / "omta-update.json").write_bytes(version_manifest.read_bytes())

        cp = run(
            sys.executable,
            VALIDATOR_SCRIPT,
            "--dist-dir",
            dist,
            "--pubkey-b64",
            pubkey_b64,
        )
        assert cp.returncode == 0, cp.stderr

        # Mismatched .tar.br payload (even with matching sha256/size in manifest)
        # must fail decompressed-tar parity validation.
        import shutil as _shutil
        import subprocess as _subprocess
        fake_tar = b"not-the-same-tar-stream"
        br_cli = _shutil.which("brotli")
        if br_cli:
            fake_br = _subprocess.run([br_cli, "-q", "1", "-c"], input=fake_tar, capture_output=True, check=True).stdout
        else:
            import brotli as _pybrotli  # type: ignore[import-not-found]
            fake_br = _pybrotli.compress(fake_tar, quality=1)
        orig_br_bytes = bundle_br.read_bytes()
        orig_manifest_bytes = version_manifest.read_bytes()
        try:
            bundle_br.write_bytes(fake_br)
            tampered = json.loads(orig_manifest_bytes)
            tampered.pop("signature")
            tampered["bundle"]["brotli"]["size"] = len(fake_br)
            tampered["bundle"]["brotli"]["sha256"] = hashlib.sha256(fake_br).hexdigest()
            version_manifest.write_text(json.dumps(tampered, separators=(",", ":"), sort_keys=True))
            assert run(SIGN_SCRIPT, key_path, version_manifest).returncode == 0
            (dist / "omta-update.json").write_bytes(version_manifest.read_bytes())
            cp_bad = run(
                sys.executable,
                VALIDATOR_SCRIPT,
                "--dist-dir",
                dist,
                "--pubkey-b64",
                pubkey_b64,
            )
            assert cp_bad.returncode != 0
            assert "differs from bundle.tar.gz" in cp_bad.stderr
        finally:
            bundle_br.write_bytes(orig_br_bytes)
            version_manifest.write_bytes(orig_manifest_bytes)
            (dist / "omta-update.json").write_bytes(orig_manifest_bytes)

        # CI size budget gate: a manifest declaring > 6 MiB must fail loudly
        # before publishing rather than failing on user install.
        oversize = json.loads(version_manifest.read_text())
        oversize.pop("signature")
        oversize["bundle"]["size"] = 6 * 1024 * 1024 + 1
        version_manifest.write_text(json.dumps(oversize, separators=(",", ":"), sort_keys=True))
        cp = run(SIGN_SCRIPT, key_path, version_manifest)
        assert cp.returncode == 0, cp.stderr
        (dist / "omta-update.json").write_bytes(version_manifest.read_bytes())
        cp = run(
            sys.executable,
            VALIDATOR_SCRIPT,
            "--dist-dir",
            dist,
            "--pubkey-b64",
            pubkey_b64,
        )
        assert cp.returncode != 0
        assert "CI size budget" in cp.stderr

    # Live assembled static dir (when present) must stay under the 6 MiB budget.
    live_static = REPO_ROOT / "web/static"
    if (live_static / "terminal.html").is_file():
        with tempfile.TemporaryDirectory() as tmpstr:
            out_gz = Path(tmpstr) / "live.tar.gz"
            assert build_bundle(live_static, out_gz).returncode == 0
            assert out_gz.stat().st_size <= 6 * 1024 * 1024, (
                f"assembled omta bundle {out_gz.stat().st_size} exceeds 6 MiB CI budget"
            )

    print("  PASS: brotli companion bundle and 6 MiB CI size budget gate")


def main() -> None:
    test_bundle_is_strict_and_deterministic()
    test_bundle_requires_every_allowlisted_asset()
    test_manifest_and_validator_roundtrip()
    test_prerelease_manifest_and_stable_latest_gate()
    test_brotli_companion_and_ci_size_budget_gate()
    test_makefile_release_inventory()
    print("test_omta_release: all tests passed")


if __name__ == "__main__":
    main()

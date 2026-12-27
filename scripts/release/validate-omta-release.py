#!/usr/bin/env python3
"""Validate the complete inline-signed omta v1 release inventory."""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path, PurePosixPath

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey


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
    "LICENSE",  # bundle-only (see build-omta-bundle.py BUNDLE_EXTRA)
)
EXPECTED_TOP_LEVEL = {
    "artifact",
    "schema_version",
    "version",
    "built_at",
    "bundle_format",
    "bundle",
    "min_omtn_contract",
    "next_pubkey",
    "next_pubkey_hash",
    "signature",
}
EXPECTED_BUNDLE_FIELDS = {"url", "sha256", "size"}
OPTIONAL_BUNDLE_FIELDS = {"brotli"}
# CI growth gate: fail loudly before publishing if the compressed bundle exceeds
# the 6 MiB release budget (2 MiB headroom below omta-updater's 8 MiB hard cap).
OMTA_BUNDLE_BUDGET_BYTES = 6 * 1024 * 1024
STABLE_SEMVER = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
SEMVER = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+(?:-(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*)?$"
)
SHA256 = re.compile(r"^[0-9a-f]{64}$")


class ValidationError(Exception):
    pass


def require_exact_fields(value: dict, expected: set[str], label: str) -> None:
    actual = set(value)
    if actual != expected:
        raise ValidationError(
            f"{label} fields mismatch: missing={sorted(expected - actual)}, "
            f"extra={sorted(actual - expected)}"
        )


def decode_pubkey(value: str, label: str) -> bytes:
    try:
        decoded = base64.b64decode(value, validate=True)
    except (ValueError, TypeError) as error:
        raise ValidationError(f"{label} is not valid base64: {error}") from error
    if len(decoded) != 32:
        raise ValidationError(f"{label} must decode to 32 bytes, got {len(decoded)}")
    return decoded


def verify_inner_bundle(bundle_path: Path) -> None:
    expected_members = [*EXPECTED_ASSETS, "FILES.sha256"]
    try:
        with tarfile.open(bundle_path, "r:gz") as archive:
            members = archive.getmembers()
            if [member.name for member in members] != expected_members:
                raise ValidationError("omta bundle members do not match the stable allowlist")
            if any(not member.isfile() for member in members):
                raise ValidationError("omta bundle contains a non-regular entry")
            checksums_file = archive.extractfile("FILES.sha256")
            if checksums_file is None:
                raise ValidationError("omta bundle has no readable FILES.sha256")
            lines = checksums_file.read().decode("utf-8").splitlines(keepends=True)
            if len(lines) != len(EXPECTED_ASSETS):
                raise ValidationError("FILES.sha256 does not cover the stable allowlist exactly")
            for line, name in zip(lines, EXPECTED_ASSETS, strict=True):
                match = re.fullmatch(r"([0-9a-f]{64})  ([^\n]+)\n", line)
                if match is None or match.group(2) != name:
                    raise ValidationError(f"FILES.sha256 malformed or out of order at {name}")
                extracted = archive.extractfile(name)
                if extracted is None:
                    raise ValidationError(f"bundle member is not readable: {name}")
                actual = hashlib.sha256(extracted.read()).hexdigest()
                if actual != match.group(1):
                    raise ValidationError(f"FILES.sha256 mismatch for {name}")
    except (OSError, tarfile.TarError, UnicodeDecodeError) as error:
        raise ValidationError(f"invalid omta tar.gz: {error}") from error


def load_json_file(path: Path) -> dict:
    try:
        manifest = json.loads(path.read_bytes())
    except (OSError, json.JSONDecodeError) as error:
        raise ValidationError(f"{path.name} is not valid JSON: {error}") from error
    if not isinstance(manifest, dict):
        raise ValidationError(f"{path.name} must be a JSON object")
    return manifest


def verify_inline_signature(manifest: dict, pubkey_b64: str, label: str) -> None:
    trusted_pubkey = decode_pubkey(pubkey_b64, "release pubkey")
    try:
        signature = base64.b64decode(manifest["signature"], validate=True)
    except (ValueError, TypeError, KeyError) as error:
        raise ValidationError(f"{label}: signature is not valid base64: {error}") from error
    if len(signature) != 64:
        raise ValidationError(f"{label}: signature must decode to 64 bytes, got {len(signature)}")
    body = dict(manifest)
    body.pop("signature")
    canonical = json.dumps(
        body,
        separators=(",", ":"),
        sort_keys=True,
        ensure_ascii=False,
    ).encode("utf-8")
    try:
        Ed25519PublicKey.from_public_bytes(trusted_pubkey).verify(signature, canonical)
    except InvalidSignature as error:
        raise ValidationError(f"{label}: manifest signature verification failed") from error


def validate(dist_dir: Path, pubkey_b64: str, target_version: str | None = None) -> dict:
    if target_version is not None:
        target_version = target_version.strip().lstrip("v")
        if SEMVER.fullmatch(target_version) is None:
            raise ValidationError(
                f"--version must be strict X.Y.Z or X.Y.Z-prerelease semver, got {target_version!r}"
            )
        entry_path = dist_dir / f"omta-v{target_version}.manifest.json"
        entry_label = entry_path.name
    else:
        entry_path = dist_dir / "omta-update.json"
        entry_label = "omta-update.json"

    if not entry_path.is_file():
        raise ValidationError(f"{entry_path} does not exist")
    try:
        entry_bytes = entry_path.read_bytes()
        manifest = json.loads(entry_bytes)
    except (OSError, json.JSONDecodeError) as error:
        raise ValidationError(f"{entry_label} is not valid JSON: {error}") from error
    if not isinstance(manifest, dict):
        raise ValidationError(f"{entry_label} must be a JSON object")
    require_exact_fields(manifest, EXPECTED_TOP_LEVEL, "manifest")

    if manifest["artifact"] != "omta":
        raise ValidationError("manifest artifact must be omta")
    if manifest["schema_version"] != 1:
        raise ValidationError("manifest schema_version must be 1")
    version = manifest["version"]
    if target_version is not None:
        if not isinstance(version, str) or SEMVER.fullmatch(version) is None:
            raise ValidationError("manifest version must be strict X.Y.Z or X.Y.Z-prerelease semver")
        if version != target_version:
            raise ValidationError(
                f"{entry_label} version mismatch: expected {target_version}, got {version}"
            )
    else:
        if not isinstance(version, str) or STABLE_SEMVER.fullmatch(version) is None:
            raise ValidationError(
                "omta-update.json (latest) must point to a stable X.Y.Z version, not a pre-release"
            )
    if not isinstance(manifest["built_at"], int) or manifest["built_at"] <= 0:
        raise ValidationError("manifest built_at must be a positive integer")
    if manifest["bundle_format"] != 1:
        raise ValidationError("manifest bundle_format must be 1")
    if not isinstance(manifest["min_omtn_contract"], int) or manifest["min_omtn_contract"] <= 0:
        raise ValidationError("manifest min_omtn_contract must be positive")

    bundle = manifest["bundle"]
    if not isinstance(bundle, dict):
        raise ValidationError("manifest bundle must be an object")
    extra_bundle_fields = set(bundle) - EXPECTED_BUNDLE_FIELDS - OPTIONAL_BUNDLE_FIELDS
    missing_bundle_fields = EXPECTED_BUNDLE_FIELDS - set(bundle)
    if missing_bundle_fields or extra_bundle_fields:
        raise ValidationError(
            f"bundle fields mismatch: missing={sorted(missing_bundle_fields)}, "
            f"extra={sorted(extra_bundle_fields)}"
        )
    expected_bundle_name = f"omta-v{version}.tar.gz"
    if bundle["url"] != expected_bundle_name or PurePosixPath(bundle["url"]).name != bundle["url"]:
        raise ValidationError(
            f"bundle.url must be the relative release filename {expected_bundle_name}"
        )
    if not isinstance(bundle["sha256"], str) or SHA256.fullmatch(bundle["sha256"]) is None:
        raise ValidationError("bundle.sha256 must be 64 lowercase hex characters")
    if not isinstance(bundle["size"], int) or bundle["size"] <= 0:
        raise ValidationError("bundle.size must be positive")
    if bundle["size"] > OMTA_BUNDLE_BUDGET_BYTES:
        raise ValidationError(
            f"bundle exceeds CI size budget: {bundle['size']} > {OMTA_BUNDLE_BUDGET_BYTES} bytes "
            "(trim assets or increase OMTA_BUNDLE_BUDGET_BYTES after confirming client BUNDLE_BYTES_CAP)"
        )

    bundle_path = dist_dir / expected_bundle_name
    if not bundle_path.is_file():
        raise ValidationError(f"referenced bundle missing: {expected_bundle_name}")
    bundle_bytes = bundle_path.read_bytes()
    if len(bundle_bytes) != bundle["size"]:
        raise ValidationError(
            f"bundle size mismatch: manifest={bundle['size']} actual={len(bundle_bytes)}"
        )
    actual_sha256 = hashlib.sha256(bundle_bytes).hexdigest()
    if actual_sha256 != bundle["sha256"]:
        raise ValidationError(
            f"bundle sha256 mismatch: manifest={bundle['sha256']} actual={actual_sha256}"
        )
    if "brotli" in bundle and bundle["brotli"] is not None:
        br = bundle["brotli"]
        if not isinstance(br, dict):
            raise ValidationError("bundle.brotli must be an object")
        require_exact_fields(br, EXPECTED_BUNDLE_FIELDS, "bundle.brotli")
        expected_br_name = f"omta-v{version}.tar.br"
        if br["url"] != expected_br_name or PurePosixPath(br["url"]).name != br["url"]:
            raise ValidationError(
                f"bundle.brotli.url must be the relative release filename {expected_br_name}"
            )
        if not isinstance(br["sha256"], str) or SHA256.fullmatch(br["sha256"]) is None:
            raise ValidationError("bundle.brotli.sha256 must be 64 lowercase hex characters")
        if not isinstance(br["size"], int) or br["size"] <= 0:
            raise ValidationError("bundle.brotli.size must be positive")
        if br["size"] > OMTA_BUNDLE_BUDGET_BYTES:
            raise ValidationError(
                f"bundle.brotli exceeds CI size budget: {br['size']} > {OMTA_BUNDLE_BUDGET_BYTES} bytes"
            )
        br_path = dist_dir / expected_br_name
        if not br_path.is_file():
            raise ValidationError(f"referenced brotli bundle missing: {expected_br_name}")
        br_bytes = br_path.read_bytes()
        if len(br_bytes) != br["size"]:
            raise ValidationError(
                f"bundle.brotli size mismatch: manifest={br['size']} actual={len(br_bytes)}"
            )
        if hashlib.sha256(br_bytes).hexdigest() != br["sha256"]:
            raise ValidationError("bundle.brotli sha256 mismatch")
        # Verify the Brotli companion decompresses to the exact same tar stream
        # as the canonical gzip bundle so clients cannot receive divergent assets.
        brotli_cli = shutil.which("brotli")
        if brotli_cli:
            cp = subprocess.run(
                [brotli_cli, "-d", "-c"],
                input=br_bytes,
                capture_output=True,
                check=False,
            )
            if cp.returncode != 0:
                raise ValidationError(
                    f"bundle.brotli decompression failed: {cp.stderr.decode('utf-8', errors='replace').strip()}"
                )
            br_tar = cp.stdout
        else:
            try:
                import brotli as pybrotli  # type: ignore[import-not-found]
            except ImportError as error:
                raise ValidationError(
                    "bundle.brotli present but neither `brotli` CLI nor Python `brotli` package is available to verify it"
                ) from error
            try:
                br_tar = pybrotli.decompress(br_bytes)
            except Exception as error:
                raise ValidationError(f"bundle.brotli decompression failed: {error}") from error
        try:
            gz_tar = gzip.decompress(bundle_bytes)
        except OSError as error:
            raise ValidationError(f"gzip bundle decompression failed: {error}") from error
        if br_tar != gz_tar:
            raise ValidationError("bundle.brotli decompressed tar content differs from bundle.tar.gz")

    next_pubkey = decode_pubkey(manifest["next_pubkey"], "next_pubkey")
    if not isinstance(manifest["next_pubkey_hash"], str) or not SHA256.fullmatch(
        manifest["next_pubkey_hash"]
    ):
        raise ValidationError("next_pubkey_hash must be 64 lowercase hex characters")
    if hashlib.sha256(next_pubkey).hexdigest() != manifest["next_pubkey_hash"]:
        raise ValidationError("next_pubkey_hash mismatch")

    version_path = dist_dir / f"omta-v{version}.manifest.json"
    if not version_path.is_file():
        raise ValidationError(f"version manifest missing: {version_path.name}")
    if target_version is None and version_path.read_bytes() != entry_bytes:
        raise ValidationError("omta-update.json differs from the signed version manifest")

    verify_inline_signature(manifest, pubkey_b64, "manifest")

    verify_inner_bundle(bundle_path)
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dist-dir", default="dist")
    parser.add_argument("--pubkey-b64", default=os.environ.get("OMT_RELEASE_PUBKEY_B64", ""))
    parser.add_argument(
        "--version",
        default=None,
        help="validate a specific omta-v<version>.manifest.json (including pre-releases) without requiring omta-update.json",
    )
    args = parser.parse_args()
    if not args.pubkey_b64:
        print("FAIL: release pubkey is required via --pubkey-b64 or OMT_RELEASE_PUBKEY_B64", file=sys.stderr)
        return 1
    try:
        manifest = validate(Path(args.dist_dir), args.pubkey_b64, target_version=args.version)
        # NOTE: the host-relative bundle.url form (release#3) is not a flag —
        # validate() itself has always required bundle.url to be the bare
        # bundle filename and omta-update.json to equal the version manifest.
    except ValidationError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print(
        "validate-omta-release: OK — "
        f"omta v{manifest['version']} bundle and inline signature verified"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

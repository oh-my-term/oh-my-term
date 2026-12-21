#!/usr/bin/env python3
"""Verify a train against its unified release manifest (#1 D).

Given ``release-manifest.json`` (published beside every component release)
and either a local dist directory, this checks the WHOLE chain a consumer
cares about:

  1. the manifest's inline Ed25519 signature verifies under the recorded
     ``release_pubkey_b64`` (and, when provided, that key equals the
     locally trusted ``--pubkey-b64`` / ``OMT_RELEASE_PUBKEY_B64``);
  2. schema shape (train versions, tags, per-repo source commits);
  3. with ``--dist-dir``: every asset the manifest lists exists locally and
     hashes to the recorded sha256 (+size);
  4. the deploy receipt digest in the manifest matches the local receipt
     (``dist/.deploy-ready.json`` or the published receipt asset when it is
     among the checked files).

Usage:
  python3 scripts/release/verify_release_set.py \\
      --manifest release-manifest.json [--dist-dir dist] \\
      [--pubkey-b64 <base64>]

Exit 0 = every check passed; nonzero with a FAIL line otherwise.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_manifest  # noqa: E402  (schema constant + name)

try:
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
except ImportError:  # pragma: no cover
    print("FAIL: the 'cryptography' package is required for signature checks", file=sys.stderr)
    sys.exit(2)


class VerifyError(Exception):
    pass


def load_manifest(path: Path) -> dict:
    try:
        doc = json.loads(path.read_bytes())
    except (OSError, json.JSONDecodeError) as error:
        raise VerifyError(f"manifest is not readable JSON: {error}") from error
    if not isinstance(doc, dict) or doc.get("artifact") != "release-manifest":
        raise VerifyError("not a release manifest (artifact field mismatch)")
    if doc.get("schema_version") != release_manifest.SCHEMA_VERSION:
        raise VerifyError(
            f"unsupported manifest schema {doc.get('schema_version')!r} "
            f"(expected {release_manifest.SCHEMA_VERSION})"
        )
    return doc


def verify_signature(doc: dict, trusted_pubkey_b64: str | None) -> None:
    recorded = doc.get("release_pubkey_b64", "")
    try:
        raw = base64.b64decode(recorded, validate=True)
    except (ValueError, TypeError) as error:
        raise VerifyError(f"release_pubkey_b64 is not valid base64: {error}") from error
    if len(raw) != 32:
        raise VerifyError(f"release_pubkey_b64 must decode to 32 bytes, got {len(raw)}")
    if trusted_pubkey_b64 and trusted_pubkey_b64 != recorded:
        raise VerifyError(
            "manifest signing key differs from the trusted pubkey "
            f"({recorded[:4]}… != {trusted_pubkey_b64[:4]}…)"
        )
    try:
        signature = base64.b64decode(doc["signature"], validate=True)
    except (ValueError, TypeError, KeyError) as error:
        raise VerifyError(f"signature is not valid base64: {error}") from error
    if len(signature) != 64:
        raise VerifyError(f"signature must decode to 64 bytes, got {len(signature)}")
    body = dict(doc)
    body.pop("signature")
    try:
        canonical = json.dumps(
            body, separators=(",", ":"), sort_keys=True, ensure_ascii=False,
        ).encode("utf-8")
    except UnicodeEncodeError as error:
        # e.g. lone surrogates smuggled into a hostile manifest
        raise VerifyError(f"manifest body is not encodable as UTF-8: {error}") from error
    try:
        Ed25519PublicKey.from_public_bytes(raw).verify(signature, canonical)
    except InvalidSignature as error:
        raise VerifyError("manifest signature verification failed") from error


def verify_shape(doc: dict) -> None:
    for key in ("train", "tags", "sources", "assets", "deploy_receipt"):
        if not isinstance(doc.get(key), dict):
            raise VerifyError(f"manifest field {key!r} must be an object")
    train = doc["train"]
    for key in ("PROJECT", "CLIENT", "WEB_ASSETS"):
        if not isinstance(train.get(key), str) or not train[key]:
            raise VerifyError(f"train.{key} missing")
    expected_tags = {
        # Keys must match the builder's full slugs (publish passes
        # oh-my-term/release-<name>); a short-name lookup would always miss
        # and, with None tolerated, silently pass wrong tags.
        "oh-my-term/release-omts": f"v{train['PROJECT']}",
        "oh-my-term/release-omtc": f"v{train['CLIENT']}",
        "oh-my-term/release-omta": f"v{train['WEB_ASSETS']}",
        "oh-my-term/release-omtn": f"v{train['PROJECT']}",
    }
    for repo, tag in expected_tags.items():
        if doc["tags"].get(repo) not in (tag, None):
            raise VerifyError(
                f"tags[{repo}] = {doc['tags'].get(repo)!r}, expected {tag!r} "
                "(partial --only manifests omit the entry)"
            )
    for repo, commit in doc["sources"].items():
        if not isinstance(commit, str) or len(commit) < 7:
            raise VerifyError(f"sources[{repo!r}] is not a commit: {commit!r}")
    for name, entry in doc["assets"].items():
        digest = entry.get("sha256", "")
        if len(digest) != 64 or digest.strip("0123456789abcdef"):
            raise VerifyError(f"assets[{name}].sha256 malformed")
        if not isinstance(entry.get("size"), int) or entry["size"] < 0:
            raise VerifyError(f"assets[{name}].size malformed")
        if not entry.get("repos"):
            raise VerifyError(f"assets[{name}] lists no repo")


def verify_against_dist(doc: dict, dist_dir: Path) -> int:
    """Check every listed asset against local files, then the deploy receipt.

    The receipt rides the dist in two shapes with identical bytes: the
    published ``deploy-receipt-v*.json`` asset and the build machine's
    ``.deploy-ready.json``. Whichever shapes are present must all hash to
    the manifest's receipt digest. A full-train manifest always lists the
    receipt asset, so a dist holding NEITHER shape fails the per-asset
    missing check above (fail-closed) — the digest stays pinned in the
    signed manifest either way.
    """
    checked = 0
    receipt = doc["deploy_receipt"]
    receipt_asset = receipt.get("asset")
    receipt_digest = receipt.get("sha256")

    def note_receipt(name: str, data: bytes) -> None:
        if not receipt_digest:
            return
        actual = hashlib.sha256(data).hexdigest()
        if actual != receipt_digest:
            raise VerifyError(
                f"deploy receipt digest mismatch for {name} "
                f"(manifest {receipt_digest[:12]}…, local {actual[:12]}…)"
            )

    for name, entry in sorted(doc["assets"].items()):
        path = dist_dir / name
        if not path.is_file():
            # A dist carrying only the dot-shape receipt still verifies.
            fallback = dist_dir / ".deploy-ready.json"
            if name == receipt_asset and fallback.is_file():
                data = fallback.read_bytes()
                note_receipt(fallback.name, data)
                checked += 1
                continue
            raise VerifyError(f"dist is missing {name} (listed for {entry['repos']})")
        data = path.read_bytes()
        actual = hashlib.sha256(data).hexdigest()
        if actual != entry["sha256"]:
            raise VerifyError(f"{name}: sha256 mismatch (manifest {entry['sha256'][:12]}…, local {actual[:12]}…)")
        if len(data) != entry["size"]:
            raise VerifyError(f"{name}: size mismatch (manifest {entry['size']}, local {len(data)})")
        if name == receipt_asset and receipt_digest:
            note_receipt(name, data)
        checked += 1

    dot_receipt = dist_dir / ".deploy-ready.json"
    if dot_receipt.is_file():
        # When both shapes are present they must agree with the manifest.
        note_receipt(dot_receipt.name, dot_receipt.read_bytes())
    return checked


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--dist-dir", default=None)
    parser.add_argument(
        "--pubkey-b64", default=os.environ.get("OMT_RELEASE_PUBKEY_B64", ""),
        help="trusted release pubkey; empty = trust the manifest's own record",
    )
    args = parser.parse_args(argv)

    try:
        doc = load_manifest(Path(args.manifest))
        verify_signature(doc, args.pubkey_b64 or None)
        verify_shape(doc)
        checked = None
        if args.dist_dir:
            checked = verify_against_dist(doc, Path(args.dist_dir))
        train = doc["train"]
        summary = (
            f"verify-release-set: OK — train PROJECT {train['PROJECT']}, "
            f"CLIENT {train['CLIENT']}, WEB_ASSETS {train['WEB_ASSETS']}, "
            f"{len(doc['assets'])} assets listed"
        )
        if checked is not None:
            summary += f", {checked} verified against {args.dist_dir}"
        print(summary)
        return 0
    except VerifyError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

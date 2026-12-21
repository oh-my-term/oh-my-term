#!/usr/bin/env python3
"""Build and sign the release inventory shared by the four distribution channels."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

SCHEMA_VERSION = 1
MANIFEST_NAME = "release-manifest.json"

class ManifestError(Exception):
    pass


def load_train_sources(repo_root: Path) -> dict[str, str]:
    if (repo_root / ".git").exists():
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo_root, text=True)
        return {"oh-my-term": commit.strip()}
    # Exported archives can carry an explicit source lock.
    lock_path = repo_root / "sources.lock.json"
    if not lock_path.is_file():
        raise ManifestError("Missing source revision")
    sources = json.loads(lock_path.read_text(encoding="utf-8"))["sources"]
    if not sources or not all(item.get("commit") for item in sources.values()):
        raise ManifestError("Missing source revision")
    return {name: item["commit"] for name, item in sources.items()}


def _canonical(body: dict) -> bytes:
    return json.dumps(body, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")


def sign_bytes(body: dict, signing_key: Path) -> dict:
    """Add the inline ``signature`` field via the shared signing script.

    Signing goes through scripts/release/sign-manifest.sh so the canonical
    form and the Ed25519 tooling stay in exactly one place.
    """
    repo_root = Path(__file__).resolve().parents[2]
    signer = repo_root / "scripts" / "release" / "sign-manifest.sh"
    with tempfile.NamedTemporaryFile(prefix="omt-release-manifest-", suffix=".json") as tmp:
        path = Path(tmp.name)
        path.write_bytes(_canonical(body))
        proc = subprocess.run(
            [str(signer), str(signing_key), str(path)],
            capture_output=True, text=True,
        )
        if proc.returncode != 0:
            raise ManifestError(f"sign-manifest.sh failed: {proc.stderr.strip()}")
        signed = json.loads(path.read_bytes())
    if not signed.get("signature"):
        raise ManifestError("sign-manifest.sh produced no signature field")
    return signed


def build_manifest_body(
    staged: dict[str, dict[str, bytes]],
    versions: dict[str, str],
    repo_root: Path,
    component_repos: dict[str, str],
    component_version_key: dict[str, str],
    receipt_asset_name: str,
) -> dict:
    """Assemble the unsigned manifest body from fully staged buckets.

    ``staged`` maps bucket → {asset name → bytes}, exactly what publish
    verified against the remote. Buckets may be a subset (--only salvage
    runs) — the manifest then describes only what this run publishes.
    """
    assets: dict[str, dict] = {}
    receipt = {"asset": receipt_asset_name, "repo": component_repos["omts"]}
    for bucket, content in sorted(staged.items()):
        repo = component_repos[bucket]
        for name, data in sorted(content.items()):
            if name == MANIFEST_NAME:
                continue  # staged later; covered by the inline signature
            if name.endswith("/SHA256SUMS.txt") or name == "SHA256SUMS.txt":
                # Per-bucket sums share ONE name with DIFFERENT bytes per
                # repo — a name-keyed map cannot carry them. The manifest's
                # per-asset digests supersede the sums for cross-repo
                # verification; per-repo sums stay a local gh convenience.
                continue
            digest = hashlib.sha256(data).hexdigest()
            prior = assets.get(name)
            if prior is not None and prior["sha256"] != digest:
                # Same-name different-byte payloads across buckets: the map
                # is name-keyed, so it CANNOT carry both — refuse instead of
                # silently recording the first bucket's digest for both repos.
                raise ManifestError(
                    f"asset {name!r} has different bytes in different buckets — "
                    "the unified manifest cannot describe a name collision "
                    "(today only the excluded SHA256SUMS.txt legitimately varies)"
                )
            entry = assets.setdefault(name, {
                "sha256": digest,
                "size": len(data),
                "repos": [],
            })
            if repo not in entry["repos"]:
                entry["repos"].append(repo)
            if name == receipt_asset_name:
                receipt["sha256"] = entry["sha256"]
    body = {
        "artifact": "release-manifest",
        "schema_version": SCHEMA_VERSION,
        "train": dict(versions),
        "tags": {
            component_repos[bucket]: f"v{versions[component_version_key[bucket]]}"
            for bucket in sorted(staged)
        },
        "sources": load_train_sources(repo_root),
        "release_pubkey_b64": _release_pubkey(repo_root),
        "deploy_receipt": receipt,
        "assets": assets,
    }
    return body


def _release_pubkey(repo_root: Path) -> str:
    value = os.environ.get("OMT_RELEASE_PUBKEY_B64", "")
    if not value:
        raise ManifestError(
            "OMT_RELEASE_PUBKEY_B64 is unset — the manifest records the "
            'signing family; run inside a loaded env shell'
        )
    return value


def build_release_manifest(
    staged: dict[str, dict[str, bytes]],
    versions: dict[str, str],
    repo_root: Path,
    signing_key: Path,
    component_repos: dict[str, str],
    component_version_key: dict[str, str],
    receipt_asset_name: str,
) -> bytes:
    """Signed manifest bytes: build → sign → canonical serialization."""
    body = build_manifest_body(
        staged, versions, repo_root, component_repos,
        component_version_key, receipt_asset_name,
    )
    signed = sign_bytes(body, signing_key)
    return _canonical(signed) + b"\n"


if __name__ == "__main__":
    print(__doc__, file=sys.stderr)
    sys.exit(2)

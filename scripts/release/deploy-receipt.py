#!/usr/bin/env python3
"""Create and verify the local receipt consumed by prebuilt remote deploys.

The receipt binds the exact rsync payload to the current source commit,
release versions, and release signing pubkey.  It is written only after
``dist-full`` has completed its signature validators; ``deploy-remote-prebuilt``
verifies it before the first remote command.  The pubkey field (schema 2)
closes the "receipt proves hashes, not the signing family" gap from the
2026-09-13 incident: a receipt built under one family's shell can no longer
verify in a deploy shell holding another family's key, and the published
receipt carries the family for post-hoc audits.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path


SCHEMA_VERSION = 2
VERSION_KEYS = ("CLIENT", "PROJECT", "WEB_ASSETS")
# A receipt input of ``payload:<dist-dir>`` is expanded by re-running
# scripts/release/deploy_payload.py — the same derivation the rsync step
# uses.  It must happen at recipe time (inside this script), not as a
# make-level ``$(shell ...)``: that expansion ran while dist-full was still
# building the platform artifacts, so the receipt was derived from catalogs
# that did not yet reference them and silently missed the omtn artifacts.
PAYLOAD_TOKEN = "payload:"


class ReceiptError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def git_output(repo_root: Path, *args: str) -> str:
    try:
        result = subprocess.run(
            ["git", *args],
            cwd=repo_root,
            check=True,
            capture_output=True,
            text=True,
        )
    except subprocess.CalledProcessError as error:
        detail = error.stderr.strip() or error.stdout.strip() or str(error)
        raise ReceiptError(f"git {' '.join(args)} failed: {detail}") from error
    return result.stdout.strip()


def current_commit(repo_root: Path) -> str:
    return git_output(repo_root, "rev-parse", "HEAD")


def require_clean_tracked_tree(repo_root: Path) -> None:
    for args, label in (
        (("diff", "--quiet", "--ignore-submodules", "--"), "unstaged"),
        (("diff", "--cached", "--quiet", "--ignore-submodules", "--"), "staged"),
    ):
        result = subprocess.run(["git", *args], cwd=repo_root, check=False)
        if result.returncode == 1:
            raise ReceiptError(
                f"tracked worktree has {label} changes; commit them and rebuild dist-full"
            )
        if result.returncode != 0:
            raise ReceiptError(f"git {' '.join(args)} failed with exit {result.returncode}")


def parse_versions(repo_root: Path) -> dict[str, str]:
    version_path = repo_root / "crates" / "omt-common" / "src" / "version.rs"
    text = version_path.read_text(encoding="utf-8")
    versions: dict[str, str] = {}
    for key in VERSION_KEYS:
        match = re.search(rf'^pub const {key}: &str = "([^"]+)";', text, re.MULTILINE)
        if match is None:
            raise ReceiptError(f"could not find {key} in {version_path}")
        versions[key] = match.group(1)
    return versions


def repo_relative(repo_root: Path, path: Path) -> str:
    try:
        return path.resolve().relative_to(repo_root.resolve()).as_posix()
    except ValueError as error:
        raise ReceiptError(f"deploy input escapes repository: {path}") from error


def collect_files(repo_root: Path, inputs: list[str]) -> dict[str, str]:
    files: dict[str, str] = {}
    for raw in inputs:
        path = Path(raw)
        if not path.is_absolute():
            path = repo_root / path
        if path.is_symlink():
            raise ReceiptError(f"deploy input must not be a symlink: {path}")
        if path.is_dir():
            entries = sorted(path.rglob("*"))
            regular_entries = 0
            for entry in entries:
                if entry.is_symlink():
                    raise ReceiptError(f"deploy input contains a symlink: {entry}")
                if not entry.is_file():
                    continue
                regular_entries += 1
                relative = repo_relative(repo_root, entry)
                files[relative] = sha256_file(entry)
            if regular_entries == 0:
                raise ReceiptError(f"deploy input directory has no files: {path}")
        elif path.is_file():
            relative = repo_relative(repo_root, path)
            files[relative] = sha256_file(path)
        else:
            raise ReceiptError(f"deploy input does not exist: {path}")
    if not files:
        raise ReceiptError("deploy payload is empty")
    return dict(sorted(files.items()))


def expand_payload_inputs(repo_root: Path, inputs: list[str]) -> list[str]:
    """Resolve ``payload:<dist-dir>`` tokens into repo-relative file paths."""
    expanded: list[str] = []
    for raw in inputs:
        if not raw.startswith(PAYLOAD_TOKEN):
            expanded.append(raw)
            continue
        dist_dir = raw[len(PAYLOAD_TOKEN):].strip("/") or "dist"
        script = repo_root / "scripts" / "release" / "deploy_payload.py"
        # Deliberately NO --components here: the receipt is the FULL dist
        # inventory of this release (publish-github-release checks every
        # bucket asset it uploads against this receipt — installers/launcher
        # are GitHub-channel assets). The narrowed SERVER deploy set is
        # derived separately at deploy-recipe time with --components.
        result = subprocess.run(
            [sys.executable, str(script), dist_dir],
            cwd=repo_root,
            check=False,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            detail = result.stderr.strip() or result.stdout.strip()
            raise ReceiptError(
                "deploy payload derivation failed "
                f"(exit {result.returncode}): {detail}"
            )
        names = result.stdout.split()
        if not names:
            raise ReceiptError(
                f"deploy payload derivation for {dist_dir}/ produced no files"
            )
        expanded.extend(f"{dist_dir}/{name}" for name in names)
    if not expanded:
        raise ReceiptError("deploy payload is empty")
    return expanded


def load_json(path: Path, label: str) -> dict:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ReceiptError(f"invalid {label} at {path}: {error}") from error
    if not isinstance(value, dict):
        raise ReceiptError(f"{label} must be a JSON object: {path}")
    return value


def validate_release_identity(
    repo_root: Path, commit: str, versions: dict[str, str]
) -> None:
    metainfo = load_json(repo_root / "dist" / "metainfo.json", "metainfo")
    omta_update = load_json(repo_root / "dist" / "omta-update.json", "omta update")
    expected = {
        "metainfo git_commit": (
            metainfo.get("git_commit"),
            current_commit(repo_root),
        ),
        "metainfo project_version": (
            metainfo.get("project_version"),
            versions["PROJECT"],
        ),
        "metainfo client_version": (metainfo.get("client_version"), versions["CLIENT"]),
        "omta update version": (omta_update.get("version"), versions["WEB_ASSETS"]),
    }
    mismatches = [
        f"{label}: found {actual!r}, expected {wanted!r}"
        for label, (actual, wanted) in expected.items()
        if actual != wanted
    ]
    if mismatches:
        raise ReceiptError("release identity mismatch; " + "; ".join(mismatches))


def signing_pubkey(label: str) -> str:
    """The shell's release pubkey — the receipt's record of the signing family.

    Fail closed when unset: both create (dist-full env shell) and verify
    (deploy env shell) always run under a loaded env, whose secrets file
    exports this key (the key-family gate enforces the same)."""
    key = os.environ.get("OMT_RELEASE_PUBKEY_B64", "").strip()
    if not key:
        raise ReceiptError(
            f"OMT_RELEASE_PUBKEY_B64 is unset — cannot {label} a receipt without "
            "recording the signing family; run inside a loaded env shell "
            '(eval "$(scripts/load-env.sh <family>/<env>)")'
        )
    return key


def create_receipt(repo_root: Path, receipt_path: Path, inputs: list[str]) -> dict:
    commit = current_commit(repo_root)
    versions = parse_versions(repo_root)
    validate_release_identity(repo_root, commit, versions)
    receipt = {
        "schema_version": SCHEMA_VERSION,
        "git_commit": commit,
        "versions": versions,
        "release_pubkey_b64": signing_pubkey("create"),
        "files": collect_files(repo_root, expand_payload_inputs(repo_root, inputs)),
    }
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    temporary = receipt_path.with_name(receipt_path.name + ".tmp")
    temporary.write_text(
        json.dumps(receipt, separators=(",", ":"), sort_keys=True) + "\n",
        encoding="utf-8",
    )
    temporary.replace(receipt_path)
    return receipt


def verify_receipt(repo_root: Path, receipt_path: Path, inputs: list[str]) -> dict:
    receipt = load_json(receipt_path, "deploy receipt")
    expected_fields = {
        "schema_version",
        "git_commit",
        "versions",
        "release_pubkey_b64",
        "files",
    }
    if set(receipt) != expected_fields:
        raise ReceiptError(
            "deploy receipt fields mismatch: "
            f"found {sorted(receipt)}, expected {sorted(expected_fields)}"
        )
    if receipt.get("schema_version") != SCHEMA_VERSION:
        raise ReceiptError(
            f"unsupported deploy receipt schema: {receipt.get('schema_version')!r}"
        )

    shell_pubkey = signing_pubkey("verify")
    if receipt.get("release_pubkey_b64") != shell_pubkey:
        raise ReceiptError(
            "deploy receipt was built under a different release key ("
            f"{str(receipt.get('release_pubkey_b64'))[:4]}…, this shell holds "
            f"{shell_pubkey[:4]}…) — the payload was signed by another family; "
            "rebuild dist-full in this env's shell or re-load the matching env"
        )

    require_clean_tracked_tree(repo_root)
    commit = current_commit(repo_root)
    versions = parse_versions(repo_root)
    if receipt.get("git_commit") != commit:
        raise ReceiptError(
            "deploy receipt was built for a different commit; run make dist-full"
        )
    if receipt.get("versions") != versions:
        raise ReceiptError(
            "deploy receipt versions do not match version.rs; run make dist-full"
        )
    validate_release_identity(repo_root, commit, versions)

    recorded_files = receipt.get("files")
    if not isinstance(recorded_files, dict) or not recorded_files:
        raise ReceiptError("deploy receipt has no file inventory")
    actual_files = collect_files(repo_root, expand_payload_inputs(repo_root, inputs))
    if set(actual_files) != set(recorded_files):
        added = sorted(set(actual_files) - set(recorded_files))
        missing = sorted(set(recorded_files) - set(actual_files))
        raise ReceiptError(
            "deploy payload inventory changed since dist-full: "
            f"added={added}, missing={missing}"
        )
    changed = sorted(
        name for name, digest in actual_files.items() if recorded_files.get(name) != digest
    )
    if changed:
        raise ReceiptError(
            "deploy payload changed since dist-full: " + ", ".join(changed)
        )
    return receipt


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("create", "verify"))
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--receipt", default="dist/.deploy-ready.json")
    parser.add_argument("inputs", nargs="+")
    args = parser.parse_args()

    repo_root = Path(args.repo_root).resolve()
    receipt_path = Path(args.receipt)
    if not receipt_path.is_absolute():
        receipt_path = repo_root / receipt_path
    try:
        if args.action == "create":
            receipt = create_receipt(repo_root, receipt_path, args.inputs)
            print(
                "deploy-receipt: wrote "
                f"{receipt_path} for {len(receipt['files'])} files at "
                f"{receipt['git_commit'][:12]}"
            )
        else:
            receipt = verify_receipt(repo_root, receipt_path, args.inputs)
            print(
                "deploy-receipt: verified "
                f"{len(receipt['files'])} files for {receipt['git_commit'][:12]}"
            )
    except ReceiptError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

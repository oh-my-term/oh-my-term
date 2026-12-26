#!/usr/bin/env python3
"""Generate the unsigned canonical JSON body for an omta v1 release."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import sys
import time
from pathlib import Path
from urllib.parse import urlparse


SEMVER = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+(?:-(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*)?$"
)


def default_built_at() -> int:
    value = os.environ.get("SOURCE_DATE_EPOCH")
    return int(value) if value is not None else int(time.time())


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bundle", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--built-at", type=int, default=default_built_at())
    parser.add_argument("--min-omtn-contract", type=int, required=True)
    parser.add_argument("--next-pubkey-path", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument(
        "--bundle-url", default=None,
        help="absolute bundle URL to sign instead of the bare filename. The "
             "bare filename (default) is the nginx/gitea form: the updater "
             "resolves it against the manifest URL. An absolute URL pins the "
             "bundle to one host+tag, which the GitHub channel needs — "
             "`releases/latest/download` can switch trains between the two "
             "requests a client makes, while a fixed tag cannot.",
    )
    parser.add_argument(
        "--brotli-bundle", default=None,
        help="optional companion Brotli (.tar.br) bundle path to register under bundle.brotli "
             "(NOTE: legacy omtn shells with deny_unknown_fields reject bundle.brotli; only enable "
             "once min_omtn_contract requires brotli-aware omta-updater).",
    )
    parser.add_argument("--brotli-url", default=None, help="optional absolute https URL for bundle.brotli")
    args = parser.parse_args()

    if not SEMVER.fullmatch(args.version):
        print(f"version must be strict X.Y.Z or X.Y.Z-prerelease semver, got {args.version!r}", file=sys.stderr)
        return 2
    if args.built_at <= 0:
        print("built_at must be a positive Unix timestamp", file=sys.stderr)
        return 2
    if args.min_omtn_contract <= 0:
        print("min_omtn_contract must be positive", file=sys.stderr)
        return 2

    bundle_path = Path(args.bundle)
    bundle_url = args.bundle_url or bundle_path.name
    if args.bundle_url is not None:
        parsed = urlparse(args.bundle_url)
        if parsed.scheme != "https" or not parsed.netloc:
            print("--bundle-url must be an absolute https URL", file=sys.stderr)
            return 2
        if parsed.path.rsplit("/", 1)[-1] != bundle_path.name:
            print(
                f"--bundle-url must end with the bundle filename {bundle_path.name!r}",
                file=sys.stderr,
            )
            return 2
    try:
        bundle = bundle_path.read_bytes()
        next_pubkey = Path(args.next_pubkey_path).read_bytes()
    except OSError as error:
        print(f"build-omta-manifest: {error}", file=sys.stderr)
        return 1
    if len(next_pubkey) != 32:
        print(f"next_pubkey must be 32 bytes, got {len(next_pubkey)}", file=sys.stderr)
        return 2

    bundle_obj: dict[str, object] = {
        # Relative filename (nginx/gitea: resolved beside the manifest) or
        # an absolute https URL (GitHub: pinned to one tag).
        "url": bundle_url,
        "sha256": hashlib.sha256(bundle).hexdigest(),
        "size": len(bundle),
    }
    if args.brotli_bundle:
        br_path = Path(args.brotli_bundle)
        br_url = args.brotli_url or br_path.name
        if args.brotli_url is not None:
            parsed_br = urlparse(args.brotli_url)
            if parsed_br.scheme != "https" or not parsed_br.netloc:
                print("--brotli-url must be an absolute https URL", file=sys.stderr)
                return 2
            if parsed_br.path.rsplit("/", 1)[-1] != br_path.name:
                print(
                    f"--brotli-url must end with the brotli filename {br_path.name!r}",
                    file=sys.stderr,
                )
                return 2
        try:
            br_bytes = br_path.read_bytes()
        except OSError as error:
            print(f"build-omta-manifest: {error}", file=sys.stderr)
            return 1
        bundle_obj["brotli"] = {
            "url": br_url,
            "sha256": hashlib.sha256(br_bytes).hexdigest(),
            "size": len(br_bytes),
        }

    manifest = {
        "artifact": "omta",
        "schema_version": 1,
        "version": args.version,
        "built_at": args.built_at,
        "bundle_format": 1,
        "bundle": bundle_obj,
        "min_omtn_contract": args.min_omtn_contract,
        "next_pubkey": base64.b64encode(next_pubkey).decode("ascii"),
        "next_pubkey_hash": hashlib.sha256(next_pubkey).hexdigest(),
    }
    body = json.dumps(
        manifest,
        separators=(",", ":"),
        sort_keys=True,
        ensure_ascii=False,
    ).encode("utf-8")
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(body)
    output.chmod(0o644)
    print(f"build-omta-manifest: wrote {output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

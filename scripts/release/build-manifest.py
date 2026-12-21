#!/usr/bin/env python3
"""Build a release manifest JSON for an omtc binary.

Usage:
    build-manifest.py \\
        --binary dist/omtc-linux-amd64 \\
        --version 3.3.4 \\
        --next-pubkey-path path/to/next-pubkey-raw-32b \\
        --output dist/omtc-linux-amd64.manifest.json

Emits the manifest body WITHOUT a `signature` field. The signer
(`sign-manifest.sh`) is responsible for canonicalizing this file,
producing an Ed25519 signature over those exact bytes, and splicing
the `signature` field back into the JSON. No separate `.sig` sidecar
is produced.

The output is written with stable key order (sort_keys=True), compact
separators, and `ensure_ascii=False` — exactly the byte sequence the
signer/verifier canonicalization will reproduce.
"""
import argparse
import base64
import hashlib
import json
import sys
import time
from pathlib import Path


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", required=True)
    ap.add_argument("--version", required=True)
    ap.add_argument("--next-pubkey-path", required=True,
                    help="Path to the raw (32-byte) Ed25519 next_pubkey.")
    ap.add_argument("--output", required=True)
    args = ap.parse_args()

    binary = Path(args.binary).read_bytes()
    sha = hashlib.sha256(binary).hexdigest()

    next_pk = Path(args.next_pubkey_path).read_bytes()
    if len(next_pk) != 32:
        print(f"next_pubkey must be 32 bytes, got {len(next_pk)}", file=sys.stderr)
        return 2
    next_b64 = base64.standard_b64encode(next_pk).decode("ascii")
    next_hash = hashlib.sha256(next_pk).hexdigest()

    manifest = {
        "sha256": sha,
        "version": args.version,
        "built_at": int(time.time()),
        "next_pubkey": next_b64,
        "next_pubkey_hash": next_hash,
    }
    # NOTE: no "signature" field yet — sign-manifest.sh canonicalizes this
    # body, signs it, then rewrites the file with the inline signature.
    body = json.dumps(manifest, separators=(",", ":"), sort_keys=True, ensure_ascii=False)
    Path(args.output).write_bytes(body.encode("utf-8"))
    print(f"wrote {args.output} ({len(body)} bytes, sha256={sha[:16]}...)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

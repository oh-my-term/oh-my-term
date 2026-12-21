#!/usr/bin/env bash
set -euo pipefail

# Sign a manifest JSON inline with an Ed25519 private key.
#
# Usage: sign-manifest.sh <signing-key> <manifest.json>
#
# <signing-key> may be either:
#   - a 32-byte raw Ed25519 seed (e.g. ~/.config/oh-my-term/secrets/dev-release.key), or
#   - a PEM-encoded Ed25519 PKCS#8 private key.
# The script autodetects by file size.
#
# Effect: rewrites <manifest.json> in place, adding a `signature` field
# whose value is the base64-encoded Ed25519 signature over the canonical
# JSON of the manifest *without* the signature field. No `.sig` sidecar
# is produced — the signature travels inline with the manifest.
#
# Canonical form (must match omt_common::canonical_json):
#     json.dumps(d, separators=(',',':'), sort_keys=True, ensure_ascii=False)
# UTF-8 encoded.
#
# SECURITY:
#   - Private keys MUST NOT be stored inside the repo. This script refuses to
#     run if the key path is under the current git repo root.
#   - The shared dev release key (the well-known out-of-tree default,
#     ~/.config/oh-my-term/secrets/dev-release.key) is accepted only when
#     OMT_ALLOW_DEV_RELEASE_KEY=1 is set explicitly — the Makefile signing
#     guard enforces the same opt-in.
#   - Requires openssl 3.x Ed25519 support.
#   - See docs/deploy/release-ceremony.md for the ops runbook.

if [ $# -ne 2 ]; then
    echo "usage: $0 <signing-key> <manifest.json>" >&2
    exit 2
fi
SK="$1"
MANIFEST="$2"

# Refuse keys inside the repo; gate the well-known shared dev key behind an
# explicit opt-in.
REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null || true)"
if [ -n "$REPO_ROOT" ]; then
    SK_REAL="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$SK")"
    case "$SK_REAL" in "$REPO_ROOT"/*) echo "REFUSE: signing key is inside git repo" >&2; exit 1;; esac
    DEV_KEY="${OMT_DEV_RELEASE_KEY_PATH:-$HOME/.config/oh-my-term/secrets/dev-release.key}"
    if DEV_KEY_REAL="$(cd "$(dirname "$DEV_KEY")" 2>/dev/null && pwd)"; then
        DEV_KEY_REAL="$DEV_KEY_REAL/$(basename "$DEV_KEY")"
    else
        # Well-known dev key not present on this machine — nothing to gate.
        DEV_KEY_REAL="$DEV_KEY"
    fi
    case "$SK_REAL" in
        "$DEV_KEY_REAL")
            if [ "${OMT_ALLOW_DEV_RELEASE_KEY:-0}" != "1" ]; then
                echo "REFUSE: dev release key requires OMT_ALLOW_DEV_RELEASE_KEY=1" >&2
                echo "Use a personal/production key (scripts/release/gen-release-key.sh), or set the opt-in for dev signing." >&2
                exit 3
            fi
            ;;
        "$REPO_ROOT"/*)
            echo "REFUSE: signing key $SK is inside git repo $REPO_ROOT" >&2
            echo "Move the key outside the working tree." >&2
            exit 3
            ;;
    esac
fi

if [ ! -f "$SK" ]; then
    echo "signing key not found: $SK" >&2
    exit 2
fi
if [ ! -f "$MANIFEST" ]; then
    echo "manifest not found: $MANIFEST" >&2
    exit 2
fi

# ---- Step 1: produce canonical body (no signature field).
CANONICAL="$(mktemp -t omt-sign-canonical.XXXXXX)"
SIGBIN="$(mktemp -t omt-sign-sig.XXXXXX)"
PEM_TMP=""
cleanup() { rm -f "$CANONICAL" "$SIGBIN" "$PEM_TMP"; }
trap cleanup EXIT

python3 - "$MANIFEST" "$CANONICAL" <<'PY'
import json, sys
mf_path, canon_path = sys.argv[1], sys.argv[2]
with open(mf_path, 'r', encoding='utf-8') as f:
    d = json.load(f)
d.pop('signature', None)
body = json.dumps(d, separators=(',', ':'), sort_keys=True, ensure_ascii=False)
with open(canon_path, 'wb') as f:
    f.write(body.encode('utf-8'))
PY

# ---- Step 2: sign the canonical bytes.
SK_SIZE="$(wc -c < "$SK" | awk '{print $1}')"
if [ "$SK_SIZE" = "32" ]; then
    # Raw 32-byte Ed25519 seed — wrap into PEM via python cryptography.
    PEM_TMP="$(mktemp -t omt-sign-pem.XXXXXX)"
    python3 - "$SK" "$PEM_TMP" <<'PY'
import sys
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization
seed = open(sys.argv[1], "rb").read()
if len(seed) != 32:
    raise SystemExit(f"expected 32-byte seed, got {len(seed)}")
sk = Ed25519PrivateKey.from_private_bytes(seed)
pem = sk.private_bytes(
    serialization.Encoding.PEM,
    serialization.PrivateFormat.PKCS8,
    serialization.NoEncryption(),
)
open(sys.argv[2], "wb").write(pem)
PY
    openssl pkeyutl -sign -inkey "$PEM_TMP" -rawin -in "$CANONICAL" -out "$SIGBIN"
else
    # Assume PEM — let openssl reject if not.
    openssl pkeyutl -sign -inkey "$SK" -rawin -in "$CANONICAL" -out "$SIGBIN"
fi

SIG_SIZE="$(wc -c < "$SIGBIN" | awk '{print $1}')"
if [ "$SIG_SIZE" != "64" ]; then
    echo "unexpected signature size: $SIG_SIZE" >&2
    exit 4
fi
SIGB64="$(python3 - "$SIGBIN" <<'PY'
import base64
import sys

with open(sys.argv[1], "rb") as f:
    sys.stdout.write(base64.b64encode(f.read()).decode("ascii"))
PY
)"

# ---- Step 3: splice the signature back into the manifest, rewriting it.
# Keys are emitted in sort_keys order so the rewritten file is itself
# canonical-ish (aside from the extra `signature` key). The Rust/Python
# verifier strips `signature` before re-canonicalizing, so field order on
# disk is not load-bearing for verification — just consistent for readers.
python3 - "$MANIFEST" "$SIGB64" <<'PY'
import json, sys
mf_path, sig_b64 = sys.argv[1], sys.argv[2]
with open(mf_path, 'r', encoding='utf-8') as f:
    d = json.load(f)
d['signature'] = sig_b64
body = json.dumps(d, separators=(',', ':'), sort_keys=True, ensure_ascii=False)
with open(mf_path, 'wb') as f:
    f.write(body.encode('utf-8'))
PY

echo "signed (inline): $MANIFEST"

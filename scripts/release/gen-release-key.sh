#!/usr/bin/env bash
# Generate a fresh Ed25519 release-signing keypair: a raw 32-byte private
# seed (<base>.key, mode 0600) plus its standard-base64 public key
# (<base>.pub.b64). This is the out-of-tree replacement for the former
# scripts/release/dev-keypair/ — release keys live under
# ~/.config/oh-my-term/secrets/ and never enter the git repository.
#
# Usage:
#   scripts/release/gen-release-key.sh <output-base>
#     e.g. scripts/release/gen-release-key.sh ~/.config/oh-my-term/secrets/dev-release
#
# After generating, wire the key into an env:
#   - env TOML [release] key_path = <output-base>.key
#   - secrets file OMT_RELEASE_PUBKEY_B64 = $(cat <output-base>.pub.b64)
#   - secrets file OMT_RELEASE_KEY_PATH = <output-base>.key
# Signing with the shared dev key additionally requires
# OMT_ALLOW_DEV_RELEASE_KEY=1 (see the Makefile check_release_signing_key
# guard); a freshly generated personal key needs no opt-in.
set -euo pipefail

if [ $# -ne 1 ]; then
    echo "usage: $0 <output-base>   e.g. $0 ~/.config/oh-my-term/secrets/dev-release" >&2
    exit 2
fi

BASE="$1"
mkdir -p "$(dirname "$BASE")"

python3 - "$BASE" <<'PY'
import base64, os, sys
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from pathlib import Path
base = os.path.realpath(sys.argv[1])
if any((parent / ".git").exists() for parent in Path(base).parents):
    sys.exit("Store signing keys outside Git worktrees")
if os.path.lexists(base + ".pub.b64"):
    sys.exit("Public key already exists")
os.umask(0o077)
sk = Ed25519PrivateKey.generate()
priv = sk.private_bytes(serialization.Encoding.Raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
pub = sk.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
with open(base + ".key", "xb") as f:
    f.write(priv)
os.chmod(base + ".key", 0o600)
with open(base + ".pub.b64", "x") as f:
    f.write(base64.b64encode(pub).decode() + "\n")
print("wrote", base + ".key", "(0600) and", base + ".pub.b64")
print("pub:", base64.b64encode(pub).decode())
PY

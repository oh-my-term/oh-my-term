#!/usr/bin/env bash
set -euo pipefail
# Test: end-to-end inline-signature roundtrip.
# Generates a fresh keypair with gen-release-key.sh (dogfooding the
# out-of-tree key workflow) — no repo-committed key material involved. The
# signing path being exercised is identical to production `make dist`; only
# the key identity differs.
#
# Verifies:
#   1. build-manifest.py emits a manifest WITHOUT a `signature` field.
#   2. sign-manifest.sh rewrites the manifest with `signature` inline.
#   3. No `.manifest.json.sig` sidecar is produced (legacy format retired).
#   4. `openssl pkeyutl -verify -rawin` accepts the signature when replayed
#      against the same canonical bytes the signer used.
#   5. The well-known shared dev key is refused without the explicit opt-in.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Fresh keypair for the roundtrip.
"$SCRIPT_DIR/gen-release-key.sh" "$TMP/test-release" > "$TMP/keygen.log"
DEV_KEY="$TMP/test-release.key"
DEV_PUB_B64="$TMP/test-release.pub.b64"

# Derive the PEM form on the fly from the raw 32-byte base64 pubkey. We do
# NOT carry a .pub.pem file — it's trivially reconstructable from .pub.b64
# and two encodings of the same data invite drift.
python3 - "$DEV_PUB_B64" "$TMP/dev.pub.pem" <<'PY'
import base64, sys
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
from cryptography.hazmat.primitives import serialization
pub_b64 = open(sys.argv[1]).read().strip()
raw = base64.b64decode(pub_b64)
if len(raw) != 32:
    raise SystemExit(f"expected 32-byte pubkey, got {len(raw)}")
pk = Ed25519PublicKey.from_public_bytes(raw)
pem = pk.public_bytes(
    serialization.Encoding.PEM,
    serialization.PublicFormat.SubjectPublicKeyInfo,
)
open(sys.argv[2], "wb").write(pem)
PY

# Dummy binary to hash.
printf '%s' "dummy-binary-v3.3.4" > "$TMP/omtc-linux-amd64"
# next_pubkey input for build-manifest.py — reuse the fresh pubkey, decoded.
base64 -d < "$DEV_PUB_B64" > "$TMP/next-pk.raw"

MF="$TMP/omtc-linux-amd64.manifest.json"
"$SCRIPT_DIR/build-manifest.py" \
    --binary "$TMP/omtc-linux-amd64" \
    --version 3.3.4 \
    --next-pubkey-path "$TMP/next-pk.raw" \
    --output "$MF"

# (1) Pre-sign: no signature field.
if python3 -c "import json,sys; d=json.load(open('$MF')); sys.exit(0 if 'signature' not in d else 1)"; then
    echo "OK: pre-sign manifest has no 'signature' field"
else
    echo "FAIL: unsigned manifest already has 'signature' field" >&2
    exit 1
fi

# (2) Sign (fresh personal key — no opt-in needed).
"$SCRIPT_DIR/sign-manifest.sh" "$DEV_KEY" "$MF"

# (3) Post-sign: signature field present.
if python3 -c "import json,sys; d=json.load(open('$MF')); sys.exit(0 if 'signature' in d else 1)"; then
    echo "OK: post-sign manifest contains 'signature' field"
else
    echo "FAIL: signature field missing after sign-manifest.sh" >&2
    exit 1
fi

# (4) No legacy .sig sidecar.
if [ -f "$MF.sig" ]; then
    echo "FAIL: legacy .sig sidecar was created at $MF.sig" >&2
    exit 1
fi
echo "OK: no .sig sidecar present"

# (5) Independent openssl verification of the inline signature.
# Reconstruct the canonical bytes that the signer saw, then verify.
python3 - "$MF" "$TMP/canon" "$TMP/sig" <<'PY'
import base64, json, sys
mf_path, canon_path, sig_path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(mf_path, 'r', encoding='utf-8') as f:
    d = json.load(f)
sig_b64 = d.pop('signature')
canonical = json.dumps(d, separators=(',', ':'), sort_keys=True, ensure_ascii=False)
open(canon_path, 'wb').write(canonical.encode('utf-8'))
open(sig_path, 'wb').write(base64.b64decode(sig_b64))
PY

if ! openssl pkeyutl -verify -pubin -inkey "$TMP/dev.pub.pem" \
        -rawin -in "$TMP/canon" -sigfile "$TMP/sig"; then
    echo "FAIL: openssl verify rejected the inline signature" >&2
    exit 1
fi

# (6) The well-known shared dev key requires the explicit opt-in. Point the
# well-known path at a stand-in via OMT_DEV_RELEASE_KEY_PATH so the check is
# deterministic on any machine.
cp "$DEV_KEY" "$TMP/dev-release.key"
MF2="$TMP/omtc-linux-amd64.manifest2.json"
cp "$MF" "$MF2"
if OMT_DEV_RELEASE_KEY_PATH="$TMP/dev-release.key" \
        "$SCRIPT_DIR/sign-manifest.sh" "$TMP/dev-release.key" "$MF2" 2>"$TMP/refuse.log"; then
    echo "FAIL: shared dev key accepted without OMT_ALLOW_DEV_RELEASE_KEY=1" >&2
    exit 1
fi
grep -q "OMT_ALLOW_DEV_RELEASE_KEY=1" "$TMP/refuse.log" \
    || { echo "FAIL: unexpected refusal reason:" >&2; cat "$TMP/refuse.log" >&2; exit 1; }
echo "OK: shared dev key refused without opt-in"
if OMT_DEV_RELEASE_KEY_PATH="$TMP/dev-release.key" OMT_ALLOW_DEV_RELEASE_KEY=1 \
        "$SCRIPT_DIR/sign-manifest.sh" "$TMP/dev-release.key" "$MF2" 2>/dev/null; then
    echo "OK: shared dev key accepted with opt-in"
else
    echo "FAIL: shared dev key refused even with opt-in" >&2
    exit 1
fi

echo "test_sign_manifest: all pass"

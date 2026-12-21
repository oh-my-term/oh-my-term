#!/usr/bin/env bash
# Regenerate web/src/js/vendor/noble-ed25519.js from @noble/curves in node_modules
# and refresh the pinned SHA-256. This is the ONLY supported way to touch the
# vendor file — PRs that edit noble-ed25519.js directly must be rejected.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO/web"

ENTRY="node_modules/@noble/curves/esm/ed25519.js"
OUT="src/js/vendor/noble-ed25519.js"
PIN="src/js/vendor/noble-ed25519.sha256"

test -f "$ENTRY" || { echo "run 'npm install' in web/ first" >&2; exit 1; }

mkdir -p "$(dirname "$OUT")"

npx esbuild "$ENTRY" \
    --bundle \
    --format=iife \
    --global-name=__omtNobleEd25519 \
    --target=es2020 \
    --legal-comments=inline \
    --outfile="$OUT"

sha256sum "$OUT" | awk '{print $1}' > "$PIN"
echo "rebuilt $OUT"
echo "new sha256: $(cat $PIN)"

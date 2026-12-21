#!/usr/bin/env bash
# Regenerate web/src/js/vendor/jsqr.js from jsqr in node_modules and refresh
# the pinned SHA-256. This is the only supported way to touch the QR vendor file.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO/web"

ENTRY="node_modules/jsqr/dist/jsQR.js"
OUT="src/js/vendor/jsqr.js"
PIN="src/js/vendor/jsqr.sha256"

test -f "$ENTRY" || { echo "run 'npm install' in web/ first" >&2; exit 1; }
mkdir -p "$(dirname "$OUT")"

npx esbuild "$ENTRY" \
    --bundle \
    --format=iife \
    --global-name=__omtJsQR \
    --target=es2020 \
    --legal-comments=inline \
    --outfile="$OUT"

sha256sum "$OUT" | awk '{print $1}' > "$PIN"
echo "rebuilt $OUT"
echo "new sha256: $(cat "$PIN")"

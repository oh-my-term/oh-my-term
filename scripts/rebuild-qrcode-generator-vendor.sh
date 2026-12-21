#!/usr/bin/env bash
# Regenerate web/src/js/vendor/qrcode-generator.js from qrcode-generator in
# node_modules and refresh the pinned SHA-256. This is the only supported way
# to touch the QR generator vendor file.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO/web"

ENTRY="node_modules/qrcode-generator/qrcode.js"
OUT="src/js/vendor/qrcode-generator.js"
PIN="src/js/vendor/qrcode-generator.sha256"

test -f "$ENTRY" || { echo "run 'npm install' in web/ first" >&2; exit 1; }
mkdir -p "$(dirname "$OUT")"

npx esbuild "$ENTRY" \
    --bundle \
    --format=iife \
    --global-name=__omtQRCode \
    --target=es2020 \
    --legal-comments=inline \
    --outfile="$OUT"

sha256sum "$OUT" | awk '{print $1}' > "$PIN"
echo "rebuilt $OUT"
echo "new sha256: $(cat "$PIN")"

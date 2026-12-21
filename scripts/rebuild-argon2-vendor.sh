#!/usr/bin/env bash
# Regenerate web/src/js/vendor/argon2id.js from hash-wasm in node_modules
# and refresh the pinned SHA-256. This is the ONLY supported way to touch the
# vendor file — PRs that edit argon2id.js directly must be rejected.
# Vendor scope: the stock argon2 UMD bundle (argon2d/argon2i/argon2id/
# argon2Verify only), wasm inlined as base64 — no network fetch, CDN ban
# holds (#189 Argon2id migration). The lib/*.ts sources are unusable as an
# esbuild entry (the published package omits wasm/*.wasm.json), so we copy
# dist/argon2.umd.min.js verbatim and append one alias line that re-exports
# the UMD global under the project-scoped name __omtArgon2id.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO/web"

SRC="node_modules/hash-wasm/dist/argon2.umd.min.js"
OUT="src/js/vendor/argon2id.js"
PIN="src/js/vendor/argon2id.sha256"

test -f "$SRC" || { echo "run 'npm install' in web/ first" >&2; exit 1; }

mkdir -p "$(dirname "$OUT")"

cat "$SRC" > "$OUT"
cat >> "$OUT" <<'EOF'
// Appended by scripts/rebuild-argon2-vendor.sh — alias the UMD global
// (hashwasm) to the project-scoped name used by crypto.js.
;(typeof window !== 'undefined' ? window : globalThis).__omtArgon2id =
    (typeof window !== 'undefined' ? window : globalThis).hashwasm;
EOF

sha256sum "$OUT" | awk '{print $1}' > "$PIN"
echo "rebuilt $OUT"
echo "new sha256: $(cat $PIN)"

#!/usr/bin/env bash
# tests/no_rust_embed.sh — refuse regression of the code-serving rip.
#
# PR 2 of the deployment refactor removed `rust-embed` from the omts
# dependency tree. This gate runs on every `make test` to catch anyone
# re-adding the crate (which would also imply static-file serving).
set -euo pipefail
if cargo tree -p omts --edges normal 2>/dev/null | grep -q 'rust-embed'; then
    echo "FAIL: rust-embed crept back into omts dependency tree"
    exit 1
fi
echo "no_rust_embed: clean"

#!/usr/bin/env bash
#
# Amendment D — omtc upgrade full-chain test.
#
# Exercises the metainfo-v2 upgrade path end-to-end against the live test
# deployment:
#
#   1. Build a DEBUG omtc (release builds ignore OMT_FORCE_VERSION) and copy
#      it into a throwaway dir; the copy is the "old install" that will be
#      swapped in place — `omtc upgrade` replaces the RUNNING executable
#      (current_exe), never a dist artifact.
#   2. Isolate config in a throwaway HOME whose client.conf is seeded with
#      the deployment's server URL + release pubkey (what `omtc upgrade`
#      actually reads): no real ~/.omt is read or written.
#   3. Run `omtc upgrade --yes` (forced to report an old version) and assert
#      the logs show:
#        - "downloading omtc-linux-amd64-v<NEW_VER>.gz" (versioned gzip
#          artifact; the gz-capable omtc prefers the .gz twin)
#        - "manifest signature verified" (inline-signed manifest path)
#        - "sha256 match" (integrity check over the compressed bytes)
#        - "decompressed" (gz is inflated only AFTER verification)
#   4. Assert the running binary was actually swapped (bytes changed) and
#      the swapped-in binary reports the new CLIENT version.
#
# Requires:
#   - `scripts/load-env.sh <env>` exporting OMT_ENV_PUBLIC_URL and
#     OMT_RELEASE_PUBKEY_B64 (the key the deployment's metainfo is signed
#     with) from ~/.config/oh-my-term/.
#   - A dist/omtc-linux-amd64-v<NEW_VER> binary + .gz twin built with
#     `make dist` and deployed to the environment.
#
# Usage:
#   tests/omtc_upgrade_through_prefix.sh [env_name]   # default: test
#
# Exit 0 on success; non-zero with diagnostic logs on failure.

set -euo pipefail

ENV_NAME="${1:-test}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [ ! -x scripts/load-env.sh ]; then
    echo "FAIL: scripts/load-env.sh missing or not executable" >&2
    exit 2
fi
# shellcheck disable=SC1091
eval "$(scripts/load-env.sh "$ENV_NAME")"

: "${OMT_ENV_PUBLIC_URL:?OMT_ENV_PUBLIC_URL not exported by load-env.sh}"
: "${OMT_RELEASE_PUBKEY_B64:?OMT_RELEASE_PUBKEY_B64 not exported by load-env.sh (the signing key of the deployment)}"

# head -1: the constant's trailing changelog comment quotes log lines
# ("add_local_candidate rejected" … rode in with 3.56.3's passwd note), and
# without it every quoted span in the comment leaks into NEW_VER.
NEW_VER="$(grep '^pub const CLIENT' crates/omt-common/src/version.rs | grep -oP '"[^"]+"' | head -1 | tr -d '"')"
OLD_VER="3.25.0"
if [ "$OLD_VER" = "$NEW_VER" ]; then
    echo "FAIL: bump CLIENT version first (OLD_VER=$OLD_VER == NEW_VER)" >&2
    exit 2
fi

# gz-only publication (drop-bare): dist/ carries the .gz artifact only;
# this lane drives the upgrade with a debug omtc build, so the gz presence
# is just the "make dist ran" sanity check.
GZ="$REPO_ROOT/dist/omtc-linux-amd64-v${NEW_VER}.gz"
if [ ! -s "$GZ" ]; then
    echo "FAIL: $GZ missing; run \`make dist\` first" >&2
    exit 2
fi

echo "[test] building debug omtc (release builds ignore OMT_FORCE_VERSION)"
cargo build -p omtc

# Worktrees share the main checkout's target dir (CARGO_TARGET_DIR), so the
# binary's home comes from cargo metadata, never $REPO_ROOT/target.
TARGET_DIR="$(cargo metadata --no-deps --format-version 1 \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"

TMP="$(mktemp -d -t omt-upgrade-test.XXXXXX)"
trap 'rm -rf "$TMP"' EXIT

OLD="$TMP/omtc-old"
cp "$TARGET_DIR/debug/omtc" "$OLD"
chmod +x "$OLD"
OLD_SHA="$(sha256sum "$OLD" | cut -d' ' -f1)"

mkdir -p "$TMP/home/.omt"
# `omtc upgrade` resolves BOTH its server URL and its release pubkey from
# client.conf — the install-time trust anchor left by the setup-token
# installer (SC_RELEASE_PUBKEY_B64 is read by `omtc start`, never by
# `upgrade`). Seed the isolated HOME the same way a real install looks.
cat > "$TMP/home/.omt/client.conf" <<CONF
server_url_cache=$OMT_ENV_PUBLIC_URL
release_pubkey_b64=$OMT_RELEASE_PUBKEY_B64
CONF
LOG="$TMP/upgrade.log"

echo "[test] running the copy (reporting v$OLD_VER) against $OMT_ENV_PUBLIC_URL"
set +e
HOME="$TMP/home" OMT_FORCE_VERSION="$OLD_VER" \
    "$OLD" upgrade --yes > "$LOG" 2>&1
RC=$?
set -e

if [ $RC -ne 0 ]; then
    echo "FAIL: omtc upgrade exit=$RC" >&2
    sed 's/^/  | /' "$LOG" >&2
    exit 1
fi

fail() { echo "FAIL: $1"; sed 's/^/  | /' "$LOG" >&2; exit 1; }

grep -q "downloading .*omtc-linux-amd64-v${NEW_VER}\.gz" "$LOG" \
    || fail "did not pick versioned gzip artifact"
grep -qi "manifest signature verified" "$LOG" \
    || fail "no sig-verify log line"
grep -qi "sha256 match" "$LOG" \
    || fail "no sha256-check log line"
grep -qi "decompressed" "$LOG" \
    || fail "no decompress log line"

NEW_SHA="$(sha256sum "$OLD" | cut -d' ' -f1)"
if [ "$NEW_SHA" = "$OLD_SHA" ]; then
    fail "the running binary was not swapped in place"
fi

# The swapped-in bytes are the deployment's release artifact: it reports the
# new CLIENT (and ignores OMT_FORCE_VERSION, being a release build).
SWAPPED_VER="$(OMT_FORCE_VERSION="$OLD_VER" "$OLD" version 2>/dev/null || true)"
if [ "$SWAPPED_VER" != "$NEW_VER" ]; then
    fail "swapped-in binary reports '$SWAPPED_VER', expected $NEW_VER"
fi

echo "omtc_upgrade_through_prefix: pass"

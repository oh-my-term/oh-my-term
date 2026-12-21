#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$REPO_ROOT/scripts/e2e/kill-test-omtc.sh"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

mkhome() {
    local base="$1"
    mkdir -p "$base/.omt"
    printf 'server_url_cache=https://lab.example.com/omt\n' > "$base/.omt/client.conf"
}

run_refuse() {
    local expected="$1"
    shift
    if OUT=$("$@" 2>&1); then
        echo "FAIL: expected refusal but script succeeded"
        exit 1
    fi
    grep -q "$expected" <<<"$OUT" || {
        echo "FAIL: expected refusal matching '$expected', got: $OUT"
        exit 1
    }
}

# Test 1: refuse to operate on the current user's ~/.omt by default.
HOME_DIR="$TMPDIR/home/current"
mkdir -p "$HOME_DIR"
mkhome "$HOME_DIR"
run_refuse \
    "refusing to operate on current user's ~/.omt" \
    env HOME="$HOME_DIR" OMT_ENV_ROLE=testing OMT_ENV_PUBLIC_URL="https://lab.example.com/omt" \
        OMT_E2E_LINUX_HOME="$HOME_DIR/.omt" \
        bash "$SCRIPT"

# Test 2: refuse when client.conf points at a different server.
SAFE_HOME="$TMPDIR/home/test-user"
mkdir -p "$SAFE_HOME"
mkhome "$SAFE_HOME"
printf 'server_url_cache=https://prod.example.com/omt\n' > "$SAFE_HOME/.omt/client.conf"
run_refuse \
    "server_url_cache" \
    env HOME="$HOME_DIR" OMT_ENV_ROLE=testing OMT_ENV_PUBLIC_URL="https://lab.example.com/omt" \
        OMT_E2E_LINUX_HOME="$SAFE_HOME/.omt" \
        bash "$SCRIPT"

# Test 3: refuse if a pid file points at a live non-omtc process.
printf 'server_url_cache=https://lab.example.com/omt\n' > "$SAFE_HOME/.omt/client.conf"
sleep 300 &
BAD_PID=$!
printf '%s\n' "$BAD_PID" > "$SAFE_HOME/.omt/terminal.pid"
run_refuse \
    "refusing to signal pid" \
    env HOME="$HOME_DIR" OMT_ENV_ROLE=testing OMT_ENV_PUBLIC_URL="https://lab.example.com/omt" \
        OMT_E2E_LINUX_HOME="$SAFE_HOME/.omt" \
        bash "$SCRIPT"
kill "$BAD_PID" 2>/dev/null || true
rm -f "$SAFE_HOME/.omt/terminal.pid"

# Test 4: kill live transport/holder/worker pids for a dedicated test home and clean runtime files.
(
    exec -a "omtc start" sleep 300
) &
TPID=$!
(
    exec -a "omtc pty-holder" sleep 300
) &
HPID=$!
(
    exec -a "omtc worker" sleep 300
) &
WPID=$!

printf '%s\n' "$TPID" > "$SAFE_HOME/.omt/terminal.pid"
printf '%s\n' "$HPID" > "$SAFE_HOME/.omt/pty-holder.pid"
printf '%s\n' "$WPID" > "$SAFE_HOME/.omt/worker.pid"
touch "$SAFE_HOME/.omt/pty.sock" "$SAFE_HOME/.omt/pty.port"

env HOME="$HOME_DIR" OMT_ENV_ROLE=testing OMT_ENV_PUBLIC_URL="https://lab.example.com/omt" \
    OMT_E2E_LINUX_HOME="$SAFE_HOME/.omt" \
    bash "$SCRIPT"

for pid in "$TPID" "$HPID" "$WPID"; do
    if kill -0 "$pid" 2>/dev/null; then
        echo "FAIL: pid $pid still alive after guarded kill"
        exit 1
    fi
done

for path in terminal.pid pty-holder.pid worker.pid pty.sock pty.port; do
    if [[ -e "$SAFE_HOME/.omt/$path" ]]; then
        echo "FAIL: runtime file still present after guarded kill: $path"
        exit 1
    fi
done

echo "scripts/test-e2e-guard.sh: all tests passed"

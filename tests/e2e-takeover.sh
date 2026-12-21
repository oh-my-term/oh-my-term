#!/usr/bin/env bash
# E2E smoke for the Linux autostart + takeover contract.
#
# Runs locally against the shared test environment and SSHes into the dedicated
# Linux omtc account exported by scripts/load-env.sh.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOAD_ENV_SCRIPT="${OMT_LOAD_ENV_SCRIPT:-$REPO_ROOT/scripts/load-env.sh}"
if [[ -f "$LOAD_ENV_SCRIPT" ]]; then
    # shellcheck source=/dev/null
    eval "$("$LOAD_ENV_SCRIPT" "${OMT_ENV_NAME_OVERRIDE:-test}")"
elif [[ -z "${OMT_ENV_PUBLIC_URL:-}" ]]; then
    echo "FAIL: load-env.sh not found and OMT_ENV_PUBLIC_URL is unset; set OMT_ENV_ROLE=testing, OMT_ENV_PUBLIC_URL, E2E_TEST_TOKEN, OMT_E2E_LINUX_{USER,HOST,HOME} or OMT_LOAD_ENV_SCRIPT" >&2
    exit 1
fi

[[ "${OMT_ENV_ROLE:-}" == "testing" ]] || {
    echo "REFUSE: e2e-takeover on role=${OMT_ENV_ROLE:-<unset>}" >&2
    exit 2
}

BASE_URL="$OMT_ENV_PUBLIC_URL"
TEST_TOKEN="${E2E_TEST_TOKEN:-${SC_TEST_TOKEN:-}}"
E2E_SSH_USER="$OMT_E2E_LINUX_USER"
E2E_SSH_HOST="$OMT_E2E_LINUX_HOST"
E2E_OMT_HOME="$OMT_E2E_LINUX_HOME"
E2E_USER_HOME="$(dirname "$E2E_OMT_HOME")"
LEASE_HELPER="$REPO_ROOT/scripts/e2e/e2e_lease.sh"

[[ -n "$TEST_TOKEN" ]] || {
    echo "FAIL: missing E2E_TEST_TOKEN/SC_TEST_TOKEN" >&2
    exit 1
}
[[ -f "$LEASE_HELPER" ]] || {
    echo "FAIL: missing lease helper at $LEASE_HELPER" >&2
    exit 1
}

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

PASS_COUNT=0
FAIL_COUNT=0

LEASE_DIR=""
LEASE_COOKIE=""

log() {
    echo -e "${YELLOW}[INFO]${NC} $*"
}

pass() {
    echo -e "${GREEN}[PASS]${NC} $*"
    PASS_COUNT=$((PASS_COUNT + 1))
}

fail() {
    echo -e "${RED}[FAIL]${NC} $*"
    FAIL_COUNT=$((FAIL_COUNT + 1))
}

ssh_omt() {
    ssh -o StrictHostKeyChecking=no "${E2E_SSH_USER}@${E2E_SSH_HOST}" "$@"
}

remote_exec() {
    ssh_omt bash -s -- "$E2E_OMT_HOME" "$E2E_USER_HOME" "$@" <<'EOF'
set -euo pipefail
OMT_HOME="$1"
USER_HOME="$2"
shift 2
cd "$USER_HOME"
export HOME="$USER_HOME"
export DANGER_ACCEPT_INVALID_CERTS=1
"$@"
EOF
}

remote_shell() {
    local script="$1"
    ssh_omt bash -s -- "$E2E_OMT_HOME" "$E2E_USER_HOME" "$script" <<'EOF'
set -euo pipefail
OMT_HOME="$1"
USER_HOME="$2"
shift 2
cd "$USER_HOME"
export HOME="$USER_HOME"
export DANGER_ACCEPT_INVALID_CERTS=1
eval "$1"
EOF
}

read_runtime_pids() {
    ssh_omt bash -s -- "$E2E_OMT_HOME" <<'EOF'
set -euo pipefail
OMT_HOME="$1"
read_tracked_pid() {
  local pid_file="$1"
  local expected="$2"
  [[ -f "$pid_file" ]] || return 0
  local pid cmdline
  pid="$(tr -d '[:space:]' < "$pid_file" 2>/dev/null || true)"
  [[ "$pid" =~ ^[0-9]+$ ]] || return 0
  kill -0 "$pid" 2>/dev/null || return 0
  cmdline="$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null || true)"
  [[ "$cmdline" == "$expected"* ]] || return 0
  printf '%s' "$pid"
}
transport_pid="$(read_tracked_pid "$OMT_HOME/terminal.pid" "$OMT_HOME/omtc start")"
holder_pid="$(read_tracked_pid "$OMT_HOME/pty-holder.pid" "$OMT_HOME/omtc pty-holder")"
printf 'transport=%s holder=%s\n' \
  "$transport_pid" \
  "$holder_pid"
EOF
}

extract_pid() {
    local label="$1"
    local line="$2"
    grep -oP "${label}=\\K[0-9]+" <<<"$line" || true
}

wait_for_runtime_running() {
    local timeout_secs="$1"
    local start now line transport holder
    start=$(date +%s)
    while true; do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        holder="$(extract_pid holder "$line")"
        if [[ -n "$transport" && -n "$holder" ]]; then
            printf '%s\n' "$line"
            return 0
        fi
        now=$(date +%s)
        if (( now - start >= timeout_secs )); then
            return 1
        fi
        sleep 1
    done
}

wait_for_transport_running() {
    local timeout_secs="$1"
    local start now line transport
    start=$(date +%s)
    while true; do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        if [[ -n "$transport" ]]; then
            printf '%s\n' "$line"
            return 0
        fi
        now=$(date +%s)
        if (( now - start >= timeout_secs )); then
            return 1
        fi
        sleep 1
    done
}

wait_for_transport_stopped() {
    local timeout_secs="$1"
    local start now line transport
    start=$(date +%s)
    while true; do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        if [[ -z "$transport" ]]; then
            return 0
        fi
        now=$(date +%s)
        if (( now - start >= timeout_secs )); then
            return 1
        fi
        sleep 1
    done
}

wait_for_runtime_stopped() {
    local timeout_secs="$1"
    local start now line transport holder
    start=$(date +%s)
    while true; do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        holder="$(extract_pid holder "$line")"
        if [[ -z "$transport" && -z "$holder" ]]; then
            return 0
        fi
        now=$(date +%s)
        if (( now - start >= timeout_secs )); then
            return 1
        fi
        sleep 1
    done
}

assert_transport_stays_stopped() {
    local duration_secs="$1"
    local deadline line transport
    deadline=$(( $(date +%s) + duration_secs ))
    while (( $(date +%s) < deadline )); do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        if [[ -n "$transport" ]]; then
            echo "$line"
            return 1
        fi
        sleep 5
    done
    return 0
}

assert_stays_stopped() {
    local duration_secs="$1"
    local deadline line transport holder
    deadline=$(( $(date +%s) + duration_secs ))
    while (( $(date +%s) < deadline )); do
        line="$(read_runtime_pids)"
        transport="$(extract_pid transport "$line")"
        holder="$(extract_pid holder "$line")"
        if [[ -n "$transport" || -n "$holder" ]]; then
            echo "$line"
            return 1
        fi
        sleep 5
    done
    return 0
}

ensure_server() {
    log "Checking test server + test auth..."
    local code auth_code
    code=$(curl -sk -o /dev/null -w '%{http_code}' "$BASE_URL/")
    [[ "$code" == "200" || "$code" == "303" ]] || {
        echo "FAIL: server returned HTTP $code at $BASE_URL/" >&2
        exit 1
    }
    auth_code=$(curl -sk -o /dev/null -w '%{http_code}' "$BASE_URL/auth/test?token=$TEST_TOKEN")
    [[ "$auth_code" == "302" ]] || {
        echo "FAIL: test auth returned HTTP $auth_code" >&2
        exit 1
    }
    log "test server is up (HTTP $code), test auth is ready"
}

acquire_lease() {
    log "Acquiring E2E lease..."
    # issue #16 B1-05: behind https the session cookie is `__Host-jwt_token`.
    local lease_cookie_name="jwt_token"
    [[ "$BASE_URL" == https://* ]] && lease_cookie_name="__Host-jwt_token"
    LEASE_COOKIE="$lease_cookie_name=$(curl -sk -c - "$BASE_URL/auth/test?token=$TEST_TOKEN" | awk '/jwt_token/ {print $NF; exit}')"
    [[ "$LEASE_COOKIE" != "$lease_cookie_name=" ]] || {
        echo "FAIL: could not mint E2E lease cookie" >&2
        exit 1
    }
    LEASE_DIR="$(mktemp -d)"
    printf '%s\n' "$LEASE_COOKIE" > "$LEASE_DIR/cookie"
    bash "$LEASE_HELPER" wait-acquire \
      --base-url "$BASE_URL" \
      --cookie-file "$LEASE_DIR/cookie" \
      --holder "${USER:-unknown}@$(hostname -s):$$:e2e-takeover" \
      --state-dir "$LEASE_DIR" \
      --timeout-secs 1800 \
      --sleep-secs 10
}

release_lease() {
    if [[ -n "$LEASE_DIR" ]]; then
        bash "$LEASE_HELPER" release \
          --base-url "$BASE_URL" \
          --cookie-file "$LEASE_DIR/cookie" \
          --state-dir "$LEASE_DIR" >/dev/null 2>&1 || true
        rm -rf "$LEASE_DIR"
        LEASE_DIR=""
    fi
}

cleanup() {
    log "Final cleanup..."
    remote_exec "$E2E_OMT_HOME/omtc" autostart resume >/dev/null 2>&1 || true
    wait_for_runtime_running 15 >/dev/null 2>&1 || true
    release_lease
}

test_autostart_respawn() {
    echo
    echo "============================================"
    echo " Test 1: Autostart Respawn After Kill"
    echo "============================================"

    log "Ensuring autostart is resumed and runtime is active..."
    remote_exec "$E2E_OMT_HOME/omtc" autostart resume >/dev/null
    local before_line before_transport
    if ! before_line="$(wait_for_transport_running 15)"; then
        fail "Test 1: runtime did not become active after autostart resume"
        return
    fi
    before_transport="$(extract_pid transport "$before_line")"
    echo "  Before kill: $before_line"

    log "Killing transport PID $before_transport and watching for a new transport PID..."

    local respawn_line=""
    if respawn_line="$(
        ssh_omt bash -s -- "$E2E_OMT_HOME" "$E2E_USER_HOME" "$before_transport" <<'EOF'
set -euo pipefail
OMT_HOME="$1"
USER_HOME="$2"
OLD_PID="$3"
cd "$USER_HOME"
export HOME="$USER_HOME"
export DANGER_ACCEPT_INVALID_CERTS=1

kill "$OLD_PID" 2>/dev/null || true
deadline=$(( $(date +%s) + 75 ))
while (( $(date +%s) < deadline )); do
    if [[ -f "$OMT_HOME/terminal.pid" ]]; then
        new_pid="$(tr -d '[:space:]' < "$OMT_HOME/terminal.pid" 2>/dev/null || true)"
    else
        new_pid=""
    fi
    if [[ "$new_pid" =~ ^[0-9]+$ ]] && kill -0 "$new_pid" 2>/dev/null && [[ "$new_pid" != "$OLD_PID" ]]; then
        printf 'old=%s new=%s\n' "$OLD_PID" "$new_pid"
        exit 0
    fi
    sleep 1
done
printf 'old=%s new=%s\n' "$OLD_PID" "${new_pid:-none}"
exit 1
EOF
    )"; then
        echo "  Respawn: $respawn_line"
        pass "Test 1: autostart respawned a new transport after kill"
    else
        fail "Test 1: transport did not respawn within 75s ($respawn_line)"
    fi
}

test_autostart_pause() {
    echo
    echo "============================================"
    echo " Test 2: Autostart Pause Holds Runtime Down"
    echo "============================================"

    log "Pausing autostart..."
    remote_exec "$E2E_OMT_HOME/omtc" autostart pause >/dev/null
    if ! wait_for_transport_stopped 10; then
        fail "Test 2: transport did not stop after autostart pause"
        return
    fi

    log "Waiting 70s to ensure the cron heartbeat does not respawn the transport while paused..."
    local stray_line=""
    if stray_line="$(assert_transport_stays_stopped 70 2>/dev/null)"; then
        :
    else
        fail "Test 2: transport unexpectedly respawned while paused ($stray_line)"
        return
    fi

    log "Resuming autostart..."
    remote_exec "$E2E_OMT_HOME/omtc" autostart resume >/dev/null
    if ! wait_for_transport_running 15 >/dev/null; then
        fail "Test 2: transport did not come back after autostart resume"
        return
    fi

    pass "Test 2: autostart pause kept runtime down until explicit resume"
}

test_browser_takeover() {
    echo
    echo "============================================"
    echo " Test 3: Browser-Driven Takeover"
    echo "============================================"

    log "Ensuring runtime is active before browser takeover..."
    remote_exec "$E2E_OMT_HOME/omtc" autostart resume >/dev/null
    if ! wait_for_runtime_running 15 >/dev/null; then
        fail "Test 3: runtime did not become active before browser takeover"
        return
    fi

    log "Running tests/e2e_browser_pty.py for real browser takeover coverage..."
    if OMT_ADMIN_PASSWORD="$OMT_E2E_ADMIN_PASS" python3 tests/e2e_browser_pty.py "${OMT_ENV_NAME_OVERRIDE:-test}"; then
        pass "Test 3: browser-driven PTY takeover passed"
    else
        fail "Test 3: browser-driven PTY takeover failed"
    fi
}

main() {
    echo "============================================"
    echo " oh-my-term E2E: Autostart & Takeover"
    echo "============================================"
    echo

    trap cleanup EXIT

    ensure_server
    acquire_lease

    test_autostart_respawn
    test_autostart_pause
    test_browser_takeover

    echo
    echo "============================================"
    echo " Summary"
    echo "============================================"
    echo -e " ${GREEN}PASS: ${PASS_COUNT}${NC}"
    echo -e " ${RED}FAIL: ${FAIL_COUNT}${NC}"
    echo "============================================"

    if [[ $FAIL_COUNT -gt 0 ]]; then
        exit 1
    fi
}

main "$@"

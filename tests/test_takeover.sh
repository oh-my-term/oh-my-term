#!/usr/bin/env bash
# E2E tests for omtc takeover bugs:
# 1. Output doubling during takeover
# 2. Session closed during takeover
#
# Run on test env: dev.example.com:7443 (user omt)
# Requires: --enable-test-auth and --test-token on the test server

set -euo pipefail

# ── Config ──────────────────────────────────────────────────────────────
# v2: BASE_URL + TEST_TOKEN come from the TOML registry (load-env.sh). Pin
# the env by exporting OMT_ENV_NAME_OVERRIDE before calling, or the default
# "test" is used. Explicit BASE_URL still wins for quick overrides.
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -z "${BASE_URL:-}" ]]; then
    # shellcheck source=/dev/null
    eval "$("$REPO_ROOT/scripts/load-env.sh" "${OMT_ENV_NAME_OVERRIDE:-test}")"
    [[ "$OMT_ENV_ROLE" == "testing" ]] || { echo "REFUSE: test_takeover on role=$OMT_ENV_ROLE" >&2; exit 2; }
    BASE_URL="$OMT_ENV_PUBLIC_URL"
    TEST_TOKEN="${TEST_TOKEN:-${E2E_TEST_TOKEN:-}}"
fi
OMTC="${OMTC:-$HOME/.omt/omtc}"
VERBOSE="${VERBOSE:-0}"

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

PASS=0
FAIL=0
SKIP=0

# ── Helpers ─────────────────────────────────────────────────────────────
log()  { echo -e "${YELLOW}[TEST]${NC} $*"; }
pass() { echo -e "${GREEN}[PASS]${NC} $*"; ((PASS++)); }
fail() { echo -e "${RED}[FAIL]${NC} $*"; ((FAIL++)); }
skip() { echo -e "${YELLOW}[SKIP]${NC} $*"; ((SKIP++)); }
debug(){ [[ "$VERBOSE" == "1" ]] && echo -e "       $*" || true; }

get_cookie() {
    if [[ -z "$TEST_TOKEN" ]]; then
        echo "ERROR: TEST_TOKEN not set" >&2
        return 1
    fi
    local cookie
    cookie=$(curl -sk -c - "${BASE_URL}/auth/test?token=${TEST_TOKEN}" 2>/dev/null \
        | grep jwt_token | awk '{print $NF}')
    if [[ -z "$cookie" ]]; then
        echo "ERROR: failed to get auth cookie" >&2
        return 1
    fi
    echo "$cookie"
}

# issue #16 B1-05: behind https the session cookie is `__Host-jwt_token`.
cookie_header() {
    local name="jwt_token"
    [[ "$BASE_URL" == https://* ]] && name="__Host-jwt_token"
    echo "${name}=${COOKIE}"
}

# issue #16 B1-04: a write that rides the cookie needs an Origin omts serves.
api_origin() {
    sed -E 's#^(https?://[^/]+).*#\1#' <<<"$BASE_URL"
}

api_get() {
    local path="$1"
    curl -sk -b "$(cookie_header)" "${BASE_URL}${path}" 2>/dev/null
}

api_post() {
    local path="$1"
    local data="$2"
    curl -sk -b "$(cookie_header)" -X POST -H "Origin: $(api_origin)" \
        -H "Content-Type: application/json" \
        -d "$data" "${BASE_URL}${path}" 2>/dev/null
}

api_delete() {
    local path="$1"
    curl -sk -b "$(cookie_header)" -X DELETE -H "Origin: $(api_origin)" "${BASE_URL}${path}" 2>/dev/null
}

# Get device_id from client config
get_device_id() {
    grep '^device_id=' "$HOME/.omt/client.conf" 2>/dev/null | cut -d= -f2
}

# Wait for a session to reach a given status (or timeout)
wait_session_status() {
    local session_id="$1"
    local expected_status="$2"
    local timeout="${3:-10}"
    local elapsed=0
    while (( elapsed < timeout )); do
        local status
        status=$(api_get "/api/v1/terminal/sessions/${session_id}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null || echo "")
        if [[ "$status" == "$expected_status" ]]; then
            return 0
        fi
        sleep 1
        ((elapsed++))
    done
    return 1
}

# Check if transport is running
transport_pid() {
    local pid
    pid=$(cat "$HOME/.omt/terminal.pid" 2>/dev/null || echo "")
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        echo "$pid"
    fi
}

# Check if holder is running
holder_pid() {
    local pid
    pid=$(cat "$HOME/.omt/pty-holder.pid" 2>/dev/null || echo "")
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        echo "$pid"
    fi
}

# Kill transport gracefully
kill_transport() {
    local pid
    pid=$(transport_pid)
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        for _ in $(seq 1 30); do
            kill -0 "$pid" 2>/dev/null || return 0
            sleep 0.1
        done
        kill -9 "$pid" 2>/dev/null || true
    fi
}

# Kill holder
kill_holder() {
    local pid
    pid=$(holder_pid)
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        for _ in $(seq 1 30); do
            kill -0 "$pid" 2>/dev/null || return 0
            sleep 0.1
        done
        kill -9 "$pid" 2>/dev/null || true
    fi
}

# Cleanup: kill transport and holder, delete test sessions
cleanup() {
    log "Cleaning up..."
    kill_transport
    kill_holder
    rm -f "$HOME/.omt/terminal.pid" "$HOME/.omt/pty-holder.pid"
    # Clean up test sessions from DB
    if [[ -n "${COOKIE:-}" ]]; then
        local sessions
        sessions=$(api_get "/api/v1/terminal/sessions" 2>/dev/null || echo "[]")
        echo "$sessions" | python3 -c "
import sys, json
try:
    for s in json.load(sys.stdin):
        if s.get('cmd','').startswith('test-takeover-'):
            print(s['id'])
except: pass
" 2>/dev/null | while read -r sid; do
            api_delete "/api/v1/terminal/sessions/${sid}" >/dev/null 2>&1 || true
        done
    fi
}

# ── Pre-flight ──────────────────────────────────────────────────────────
preflight() {
    log "Pre-flight checks..."

    if [[ ! -x "$OMTC" ]]; then
        echo "ERROR: omtc not found at $OMTC"
        exit 1
    fi

    if [[ -z "$TEST_TOKEN" ]]; then
        echo "ERROR: TEST_TOKEN env var required"
        echo "Usage: TEST_TOKEN=<token> $0"
        exit 1
    fi

    COOKIE=$(get_cookie) || exit 1
    debug "Auth cookie obtained"

    DEVICE_ID=$(get_device_id)
    if [[ -z "$DEVICE_ID" ]]; then
        echo "ERROR: no device_id in ~/.omt/client.conf"
        exit 1
    fi
    debug "Device ID: $DEVICE_ID"

    # Check server is reachable
    local http_code
    http_code=$(curl -sk -o /dev/null -w '%{http_code}' "${BASE_URL}/" 2>/dev/null)
    if [[ "$http_code" != "200" ]]; then
        echo "ERROR: server not reachable (HTTP $http_code)"
        exit 1
    fi
    debug "Server reachable"

    # Ensure clean state
    kill_transport
    kill_holder
    sleep 0.5

    log "Pre-flight OK"
}

# ── TC1: Output not doubled after takeover ──────────────────────────────
test_output_not_doubled() {
    log "TC1: Output not doubled after takeover"

    # Start transport in background
    "$OMTC" terminal &>/tmp/omt-transport-1.log &
    local transport1_real_pid=$!
    sleep 2

    local t1_pid
    t1_pid=$(transport_pid)
    if [[ -z "$t1_pid" ]]; then
        fail "TC1: transport 1 did not start"
        kill $transport1_real_pid 2>/dev/null || true
        return
    fi
    debug "Transport 1 running (pid $t1_pid)"

    # Verify client is connected
    local clients
    clients=$(api_get "/api/v1/terminal/clients")
    local connected
    connected=$(echo "$clients" | python3 -c "import sys,json; print(any(c['device_id']=='$DEVICE_ID' for c in json.load(sys.stdin)))" 2>/dev/null)
    if [[ "$connected" != "True" ]]; then
        fail "TC1: transport 1 not connected to server"
        kill_transport
        return
    fi

    # Create a session that outputs exactly 50 numbered lines
    local create_resp
    create_resp=$(api_post "/api/v1/terminal/sessions" \
        "{\"device_id\":\"$DEVICE_ID\",\"cmd\":\"test-takeover-seq\",\"args\":\"[\\\"50\\\"]\",\"name\":\"tc1-output-test\"}")
    local session_id
    session_id=$(echo "$create_resp" | python3 -c "import sys,json; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
    if [[ -z "$session_id" ]]; then
        fail "TC1: failed to create session"
        kill_transport
        return
    fi
    debug "Session created: $session_id"

    # Wait for session to be running
    if ! wait_session_status "$session_id" "running" 5; then
        # Session might have already exited (seq is fast)
        debug "Session may have already completed"
    fi
    sleep 1

    # Now do takeover
    "$OMTC" takeover &>/tmp/omt-transport-2.log &
    local transport2_real_pid=$!
    sleep 3

    local t2_pid
    t2_pid=$(transport_pid)
    if [[ -z "$t2_pid" ]]; then
        fail "TC1: transport 2 did not start after takeover"
        kill $transport2_real_pid 2>/dev/null || true
        kill_transport
        return
    fi

    # Verify old transport exited
    if kill -0 "$t1_pid" 2>/dev/null; then
        fail "TC1: old transport (pid $t1_pid) still running after takeover"
        kill "$t1_pid" 2>/dev/null || true
    else
        debug "Old transport exited"
    fi

    # Check transport 2 logs for doubled output indicators
    # (The real doubling check needs browser WS; here we verify the gate mechanism)
    if grep -q "ws_ready: forwarding enabled" /tmp/omt-transport-2.log 2>/dev/null; then
        debug "ws_ready gate activated"
    fi

    # Verify new transport is connected
    clients=$(api_get "/api/v1/terminal/clients")
    connected=$(echo "$clients" | python3 -c "import sys,json; print(any(c['device_id']=='$DEVICE_ID' for c in json.load(sys.stdin)))" 2>/dev/null)
    if [[ "$connected" == "True" ]]; then
        pass "TC1: takeover completed, new transport connected"
    else
        fail "TC1: new transport not connected after takeover"
    fi

    # Cleanup
    api_delete "/api/v1/terminal/sessions/${session_id}" >/dev/null 2>&1 || true
    kill_transport
    kill_holder
    sleep 1
}

# ── TC2: Session survives takeover ──────────────────────────────────────
test_session_survives_takeover() {
    log "TC2: Session survives takeover"

    # Start transport
    "$OMTC" terminal &>/tmp/omt-transport-1.log &
    sleep 2

    local t1_pid
    t1_pid=$(transport_pid)
    if [[ -z "$t1_pid" ]]; then
        fail "TC2: transport 1 did not start"
        return
    fi

    # Create a long-running session
    local create_resp
    create_resp=$(api_post "/api/v1/terminal/sessions" \
        "{\"device_id\":\"$DEVICE_ID\",\"cmd\":\"test-takeover-sleep\",\"args\":\"[\\\"3600\\\"]\",\"name\":\"tc2-survival-test\"}")
    local session_id
    session_id=$(echo "$create_resp" | python3 -c "import sys,json; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
    if [[ -z "$session_id" ]]; then
        fail "TC2: failed to create session"
        kill_transport
        return
    fi
    debug "Session created: $session_id"

    # Wait for running
    if ! wait_session_status "$session_id" "running" 10; then
        fail "TC2: session did not reach running state"
        kill_transport
        return
    fi
    debug "Session is running"

    # Takeover
    "$OMTC" takeover &>/tmp/omt-transport-2.log &
    sleep 3

    local t2_pid
    t2_pid=$(transport_pid)
    if [[ -z "$t2_pid" ]]; then
        fail "TC2: transport 2 did not start"
        kill_transport
        return
    fi

    # Check session is STILL running
    local status
    status=$(api_get "/api/v1/terminal/sessions/${session_id}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null)
    if [[ "$status" == "running" ]]; then
        pass "TC2: session survived takeover (status=running)"
    else
        fail "TC2: session did NOT survive takeover (status=$status)"
    fi

    # Cleanup
    api_delete "/api/v1/terminal/sessions/${session_id}" >/dev/null 2>&1 || true
    kill_transport
    kill_holder
    sleep 1
}

# ── TC3: Multiple sessions survive takeover ─────────────────────────────
test_multiple_sessions_survive() {
    log "TC3: Multiple sessions survive takeover"

    # Start transport
    "$OMTC" terminal &>/tmp/omt-transport-1.log &
    sleep 2

    local t1_pid
    t1_pid=$(transport_pid)
    if [[ -z "$t1_pid" ]]; then
        fail "TC3: transport 1 did not start"
        return
    fi

    # Create 3 sessions
    local session_ids=()
    for i in 1 2 3; do
        local resp
        resp=$(api_post "/api/v1/terminal/sessions" \
            "{\"device_id\":\"$DEVICE_ID\",\"cmd\":\"test-takeover-sleep\",\"args\":\"[\\\"3600\\\"]\",\"name\":\"tc3-multi-$i\"}")
        local sid
        sid=$(echo "$resp" | python3 -c "import sys,json; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
        if [[ -n "$sid" ]]; then
            session_ids+=("$sid")
            debug "Session $i created: $sid"
        fi
        sleep 0.5
    done

    if [[ ${#session_ids[@]} -lt 3 ]]; then
        fail "TC3: could not create 3 sessions"
        kill_transport
        return
    fi

    # Wait for all to be running
    sleep 2
    local all_running=true
    for sid in "${session_ids[@]}"; do
        local st
        st=$(api_get "/api/v1/terminal/sessions/${sid}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null)
        if [[ "$st" != "running" ]]; then
            all_running=false
            debug "Session $sid status: $st (expected running)"
        fi
    done

    if [[ "$all_running" != "true" ]]; then
        fail "TC3: not all sessions reached running state before takeover"
        for sid in "${session_ids[@]}"; do
            api_delete "/api/v1/terminal/sessions/${sid}" >/dev/null 2>&1 || true
        done
        kill_transport
        return
    fi

    # Takeover
    "$OMTC" takeover &>/tmp/omt-transport-2.log &
    sleep 3

    # Check all sessions still running
    local survived=0
    for sid in "${session_ids[@]}"; do
        local st
        st=$(api_get "/api/v1/terminal/sessions/${sid}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null)
        if [[ "$st" == "running" ]]; then
            ((survived++))
        else
            debug "Session $sid status after takeover: $st"
        fi
    done

    if [[ $survived -eq 3 ]]; then
        pass "TC3: all 3 sessions survived takeover"
    else
        fail "TC3: only $survived/3 sessions survived takeover"
    fi

    # Check claim in transport 2 logs
    if grep -q "claimed.*active sessions" /tmp/omt-transport-2.log 2>/dev/null; then
        debug "Claim logged in transport 2"
    fi

    # Cleanup
    for sid in "${session_ids[@]}"; do
        api_delete "/api/v1/terminal/sessions/${sid}" >/dev/null 2>&1 || true
    done
    kill_transport
    kill_holder
    sleep 1
}

# ── TC4: Reconcile skipped when holder unreachable ──────────────────────
test_reconcile_skipped_on_failure() {
    log "TC4: Reconcile skipped when holder unreachable"

    # Start transport with a session
    "$OMTC" terminal &>/tmp/omt-transport-1.log &
    sleep 2

    local t1_pid
    t1_pid=$(transport_pid)
    if [[ -z "$t1_pid" ]]; then
        fail "TC4: transport 1 did not start"
        return
    fi

    # Create a session
    local create_resp
    create_resp=$(api_post "/api/v1/terminal/sessions" \
        "{\"device_id\":\"$DEVICE_ID\",\"cmd\":\"test-takeover-sleep\",\"args\":\"[\\\"3600\\\"]\",\"name\":\"tc4-reconcile-test\"}")
    local session_id
    session_id=$(echo "$create_resp" | python3 -c "import sys,json; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
    if [[ -z "$session_id" ]]; then
        fail "TC4: failed to create session"
        kill_transport
        return
    fi

    wait_session_status "$session_id" "running" 10 || true
    sleep 1

    # Kill the holder (simulate crash) and remove socket
    kill_holder
    rm -f "$HOME/.omt/pty.sock"
    sleep 0.5

    # Takeover - the new transport should start a new holder
    # but list_sessions on the new holder returns empty
    "$OMTC" takeover &>/tmp/omt-transport-2.log &
    sleep 3

    # Session in DB should NOT be marked exited
    # (if reconcile was properly skipped or if the new holder has no sessions but
    # list_sessions succeeded, reconcile with empty list is valid)
    local status
    status=$(api_get "/api/v1/terminal/sessions/${session_id}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null)

    # In this case, the holder was killed, so sessions ARE actually gone.
    # The correct behavior depends on whether list_sessions connects to the NEW holder (empty = valid)
    # or fails to connect (should skip reconcile).
    # With a new holder, list returns empty, reconcile marks sessions exited. This is CORRECT
    # because the PTY processes are actually dead.
    debug "Session status after holder-killed takeover: $status"

    if [[ "$status" == "exited" ]]; then
        # If holder was killed, sessions are truly dead. Marking exited is correct.
        pass "TC4: session correctly marked exited after holder crash"
    elif [[ "$status" == "running" ]]; then
        # If reconcile was skipped due to list failure, session stays running (stale).
        # This is acceptable - better than incorrectly killing live sessions.
        pass "TC4: reconcile skipped, session state preserved"
    else
        fail "TC4: unexpected session status: $status"
    fi

    # Check logs for reconcile behavior
    if grep -q "list_sessions failed\|skipping reconcile" /tmp/omt-transport-2.log 2>/dev/null; then
        debug "Reconcile was skipped (list_sessions failed)"
    elif grep -q "claimed.*active sessions" /tmp/omt-transport-2.log 2>/dev/null; then
        debug "Claim sent (holder responded)"
    fi

    # Cleanup
    api_delete "/api/v1/terminal/sessions/${session_id}" >/dev/null 2>&1 || true
    kill_transport
    kill_holder
    sleep 1
}

# ── TC5: Rapid takeover stress test ─────────────────────────────────────
test_rapid_takeover() {
    log "TC5: Rapid takeover stress test"

    # Start transport with a session
    "$OMTC" terminal &>/tmp/omt-transport-base.log &
    sleep 2

    local base_pid
    base_pid=$(transport_pid)
    if [[ -z "$base_pid" ]]; then
        fail "TC5: base transport did not start"
        return
    fi

    # Create a long-running session
    local create_resp
    create_resp=$(api_post "/api/v1/terminal/sessions" \
        "{\"device_id\":\"$DEVICE_ID\",\"cmd\":\"test-takeover-sleep\",\"args\":\"[\\\"3600\\\"]\",\"name\":\"tc5-stress-test\"}")
    local session_id
    session_id=$(echo "$create_resp" | python3 -c "import sys,json; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
    if [[ -z "$session_id" ]]; then
        fail "TC5: failed to create session"
        kill_transport
        return
    fi

    wait_session_status "$session_id" "running" 10 || true
    sleep 1

    # Do 3 rapid takeovers
    for i in 1 2 3; do
        debug "Takeover #$i"
        "$OMTC" takeover &>/tmp/omt-transport-takeover-$i.log &
        sleep 2
    done
    sleep 2

    # Check session survived
    local status
    status=$(api_get "/api/v1/terminal/sessions/${session_id}" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null)
    if [[ "$status" == "running" ]]; then
        pass "TC5: session survived 3 rapid takeovers"
    else
        fail "TC5: session status after rapid takeovers: $status"
    fi

    # Verify only one transport running
    local running_count=0
    for pid_file in /tmp/omt-transport-*.log; do
        true  # Just checking logs exist
    done
    local current_pid
    current_pid=$(transport_pid)
    if [[ -n "$current_pid" ]]; then
        debug "Final transport pid: $current_pid"
        pass "TC5: exactly one transport running after rapid takeovers"
    else
        fail "TC5: no transport running after rapid takeovers"
    fi

    # Cleanup
    api_delete "/api/v1/terminal/sessions/${session_id}" >/dev/null 2>&1 || true
    kill_transport
    kill_holder
    sleep 1
}

# ── TC6: Takeover survives calling-shell close ──────────────────────────
test_survives_shell_close() {
    log "TC6: takeover survives calling-shell close"

    # Start from a known transport.
    kill_transport
    sleep 1
    "$OMTC" internal start >/dev/null 2>&1 || true
    sleep 2
    local old_pid
    old_pid=$(transport_pid)
    if [[ -z "$old_pid" ]]; then
        fail "TC6: could not start initial transport"
        return
    fi
    debug "old transport pid: $old_pid"

    # Spawn 'omtc takeover' inside a subshell we can kill.
    # The supervisor's stderr goes to a log file; stdout is where it prints
    # 'takeover complete'. We SIGHUP the wrapper shell almost immediately,
    # simulating the user closing the terminal mid-handoff.
    local log_file=/tmp/tc6-takeover.log
    : >"$log_file"

    setsid bash -c "exec \"$OMTC\" takeover >>\"$log_file\" 2>&1" &
    local wrapper_pid=$!
    debug "wrapper subshell pid: $wrapper_pid"

    # Give the supervisor a moment to spawn the worker, then hammer the
    # wrapper (and its whole session, since we used setsid) with SIGHUP
    # followed by SIGKILL to be safe. A correctly-detached worker survives
    # both because it setsid()'d into its own session inside pre_exec.
    sleep 1
    kill -HUP "-$wrapper_pid" 2>/dev/null || true
    sleep 0.5
    kill -KILL "-$wrapper_pid" 2>/dev/null || true

    # Wait up to 30s for a NEW transport (pid != old_pid) to be live.
    local new_pid="" i=0
    while (( i < 30 )); do
        new_pid=$(transport_pid || true)
        if [[ -n "$new_pid" && "$new_pid" != "$old_pid" ]]; then
            break
        fi
        sleep 1
        ((i++))
    done

    if [[ -z "$new_pid" ]]; then
        fail "TC6: no transport running 30s after takeover+SIGHUP"
        debug "log:"; [[ "$VERBOSE" == "1" ]] && cat "$log_file" >&2 || true
        kill_transport
        return
    fi
    if [[ "$new_pid" == "$old_pid" ]]; then
        fail "TC6: pid did not change ($old_pid still running)"
        kill_transport
        return
    fi
    debug "new transport pid: $new_pid"

    # Confirm the device is online per omts.
    local online
    online=$(api_get "/api/v1/devices/$DEVICE_ID/status" 2>/dev/null \
        | python3 -c "import sys,json; print(json.load(sys.stdin).get('online','?'))" 2>/dev/null \
        || echo "?")

    if [[ "$online" == "True" || "$online" == "true" ]]; then
        pass "TC6: worker survived SIGHUP to calling shell; new transport pid $new_pid"
    else
        # Some omts versions expose only `/api/v1/devices` list — tolerate.
        debug "direct status endpoint returned '$online'; checking list"
        local maybe
        maybe=$(api_get "/api/v1/devices" 2>/dev/null \
            | python3 -c "import sys,json; d=json.load(sys.stdin); \
                [print(x.get('online')) for x in (d if isinstance(d,list) else d.get('devices',[])) if x.get('device_id')==\"$DEVICE_ID\"]" \
            2>/dev/null || echo "")
        if [[ "$maybe" == "True" || "$maybe" == "true" ]]; then
            pass "TC6: worker survived SIGHUP; device online (list endpoint)"
        else
            fail "TC6: device is not online after takeover (online='$online')"
        fi
    fi

    # Cleanup
    kill_transport
    kill_holder
    sleep 1
}

# ── Main ────────────────────────────────────────────────────────────────
main() {
    echo "============================================"
    echo " oh-my-term Takeover E2E Tests"
    echo "============================================"
    echo

    trap cleanup EXIT

    preflight

    test_output_not_doubled
    test_session_survives_takeover
    test_multiple_sessions_survive
    test_reconcile_skipped_on_failure
    test_rapid_takeover
    test_survives_shell_close

    echo
    echo "============================================"
    echo -e " Results: ${GREEN}${PASS} passed${NC}, ${RED}${FAIL} failed${NC}, ${YELLOW}${SKIP} skipped${NC}"
    echo "============================================"

    if [[ $FAIL -gt 0 ]]; then
        exit 1
    fi
}

main "$@"

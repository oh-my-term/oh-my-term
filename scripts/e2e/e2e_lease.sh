#!/usr/bin/env bash
set -euo pipefail
umask 077

RENEW_PID=""

usage() {
  cat <<'EOF' >&2
usage:
  e2e_lease.sh acquire      --base-url URL (--cookie COOKIE | --cookie-file FILE) --holder HOLDER --state-dir DIR [--ttl-secs N]
  e2e_lease.sh renew        --base-url URL (--cookie COOKIE | --cookie-file FILE) --state-dir DIR [--ttl-secs N]
  e2e_lease.sh release      --base-url URL (--cookie COOKIE | --cookie-file FILE) --state-dir DIR
  e2e_lease.sh wait-acquire --base-url URL (--cookie COOKIE | --cookie-file FILE) --holder HOLDER --state-dir DIR [--ttl-secs N] [--timeout-secs N] [--sleep-secs N]
  e2e_lease.sh renew-loop   --base-url URL (--cookie COOKIE | --cookie-file FILE) --state-dir DIR [--ttl-secs N] [--interval-secs N]
  e2e_lease.sh run          --base-url URL (--cookie COOKIE | --cookie-file FILE) --holder HOLDER --state-dir DIR [--ttl-secs N] [--timeout-secs N] [--sleep-secs N] [--renew-interval-secs N] -- command [args...]
EOF
  exit 2
}

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

json_string() {
  python3 - "$1" <<'EOF'
import json, sys
print(json.dumps(sys.argv[1]))
EOF
}

require_nonnegative_integer() {
  local value="$1"
  local label="$2"
  [[ "$value" =~ ^[0-9]+$ ]] || fail "$label must be a non-negative integer"
}

json_get() {
  local file="$1"
  local path="$2"
  python3 - "$file" "$path" <<'EOF'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
path = sys.argv[2].split(".")
cur = data
for part in path:
    if part == "":
        continue
    cur = cur[part]
if cur is None:
    sys.exit(1)
print(cur)
EOF
}

lease_file() {
  printf '%s/lease.json\n' "$STATE_DIR"
}

ensure_state_dir() {
  [[ -n "${STATE_DIR:-}" ]] || fail "--state-dir is required"
  mkdir -p "$STATE_DIR"
}

request_json() {
  local method="$1"
  local path="$2"
  local body="${3:-}"
  local url="${BASE_URL%/}$path"

  local request_cookie="$COOKIE"
  if [[ -n "$COOKIE_FILE" ]]; then
    [[ -f "$COOKIE_FILE" ]] || fail "cookie file missing: $COOKIE_FILE"
    IFS= read -r request_cookie < "$COOKIE_FILE" || true
  fi
  [[ -n "$request_cookie" ]] || fail "lease cookie is empty"

  local origin
  origin="$(sed -E 's#^(https?://[^/]+).*#\1#' <<<"$BASE_URL")"
  local args=(-sS --fail-with-body -X "$method" "$url" \
    -H @- -H "Origin: $origin")
  if [[ -n "$body" ]]; then
    args+=(-H "Content-Type: application/json" -d "$body")
  fi
  printf 'Cookie: %s\n' "$request_cookie" | curl "${args[@]}"
}

parse_common_flags() {
  BASE_URL=""
  COOKIE=""
  COOKIE_FILE=""
  HOLDER=""
  STATE_DIR=""
  TTL_SECS=""
  TIMEOUT_SECS="1800"
  SLEEP_SECS="10"
  INTERVAL_SECS="600"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --base-url) BASE_URL="$2"; shift 2 ;;
      --cookie) COOKIE="$2"; shift 2 ;;
      --cookie-file) COOKIE_FILE="$2"; shift 2 ;;
      --holder) HOLDER="$2"; shift 2 ;;
      --state-dir) STATE_DIR="$2"; shift 2 ;;
      --ttl-secs) TTL_SECS="$2"; shift 2 ;;
      --timeout-secs) TIMEOUT_SECS="$2"; shift 2 ;;
      --sleep-secs) SLEEP_SECS="$2"; shift 2 ;;
      --interval-secs|--renew-interval-secs) INTERVAL_SECS="$2"; shift 2 ;;
      --) shift; break ;;
      *) break ;;
    esac
  done
  REMAINING_ARGS=("$@")
  [[ -n "$BASE_URL" ]] || fail "--base-url is required"
  if [[ -z "$COOKIE" && -z "$COOKIE_FILE" ]]; then
    fail "--cookie or --cookie-file is required"
  fi
  if [[ -n "$TIMEOUT_SECS" ]]; then
    require_nonnegative_integer "$TIMEOUT_SECS" "--timeout-secs"
  fi
  if [[ -n "$SLEEP_SECS" ]]; then
    require_nonnegative_integer "$SLEEP_SECS" "--sleep-secs"
  fi
  if [[ -n "$INTERVAL_SECS" ]]; then
    require_nonnegative_integer "$INTERVAL_SECS" "--interval-secs"
  fi
  if [[ -n "$TTL_SECS" ]]; then
    require_nonnegative_integer "$TTL_SECS" "--ttl-secs"
  fi
}

ttl_json_fragment() {
  if [[ -n "${TTL_SECS:-}" ]]; then
    printf ', "ttl_seconds": %s' "$TTL_SECS"
  fi
}

acquire_once() {
  ensure_state_dir
  [[ -n "$HOLDER" ]] || fail "--holder is required"
  local body response_file
  body=$(printf '{"holder": %s%s}' "$(json_string "$HOLDER")" "$(ttl_json_fragment)")
  response_file="$STATE_DIR/acquire-response.json"
  local rc=0
  request_json POST "/api/v1/admin/e2e/lease/acquire" "$body" >"$response_file" 2>"$STATE_DIR/acquire.err" || rc=$?
  if [[ $rc -eq 0 ]]; then
    mv "$response_file" "$(lease_file)"
    return 0
  fi

  if [[ $rc -ne 22 ]]; then
    cat "$STATE_DIR/acquire.err" >&2 || true
    return "$rc"
  fi

  mv "$response_file" "$STATE_DIR/conflict.json"
  local current_holder current_expiry
  current_holder=$(json_get "$STATE_DIR/conflict.json" lease.holder 2>/dev/null || echo "<unknown>")
  current_expiry=$(json_get "$STATE_DIR/conflict.json" lease.expires_at 2>/dev/null || echo "<unknown>")
  echo "lease held by $current_holder until $current_expiry" >&2
  return 10
}

renew_once() {
  ensure_state_dir
  local lf
  lf="$(lease_file)"
  [[ -f "$lf" ]] || fail "lease state missing: $lf"
  local holder lease_id body response tmp
  holder=$(json_get "$lf" lease.holder)
  lease_id=$(json_get "$lf" lease.lease_id)
  body=$(printf '{"holder": %s, "lease_id": %s%s}' \
    "$(json_string "$holder")" \
    "$(json_string "$lease_id")" \
    "$(ttl_json_fragment)")
  response=$(request_json POST "/api/v1/admin/e2e/lease/renew" "$body") || return $?
  tmp=$(mktemp "$STATE_DIR/lease.json.tmp.XXXXXX")
  printf '%s\n' "$response" > "$tmp"
  mv "$tmp" "$lf"
}

release_once() {
  ensure_state_dir
  local lf
  lf="$(lease_file)"
  if [[ ! -f "$lf" ]]; then
    return 0
  fi
  local holder lease_id body
  holder=$(json_get "$lf" lease.holder)
  lease_id=$(json_get "$lf" lease.lease_id)
  body=$(printf '{"holder": %s, "lease_id": %s}' \
    "$(json_string "$holder")" \
    "$(json_string "$lease_id")")
  request_json POST "/api/v1/admin/e2e/lease/release" "$body" >/dev/null || true
  rm -f "$lf" "$STATE_DIR/conflict.json" "$STATE_DIR/acquire.err"
}

wait_acquire() {
  local deadline now
  deadline=$(( $(date +%s) + TIMEOUT_SECS ))
  while true; do
    local rc
    if acquire_once; then
      return 0
    else
      rc=$?
    fi
    if [[ $rc -ne 10 ]]; then
      return "$rc"
    fi
    now=$(date +%s)
    if (( now >= deadline )); then
      fail "timed out waiting for E2E lease after ${TIMEOUT_SECS}s"
    fi
    sleep "$SLEEP_SECS"
  done
}

renew_loop() {
  while true; do
    sleep "$INTERVAL_SECS"
    if ! renew_once; then
      echo "WARN: lease renewal failed; will retry" >&2
    fi
  done
}

run_with_lease() {
  ensure_state_dir
  [[ ${#REMAINING_ARGS[@]} -gt 0 ]] || fail "run requires a command after --"
  wait_acquire
  renew_loop &
  RENEW_PID=$!
  cleanup() {
    if [[ -n "${RENEW_PID:-}" ]]; then
      kill "$RENEW_PID" 2>/dev/null || true
      wait "$RENEW_PID" 2>/dev/null || true
      RENEW_PID=""
    fi
    release_once
  }
  trap cleanup EXIT INT TERM
  "${REMAINING_ARGS[@]}"
}

SUBCOMMAND="${1:-}"
[[ -n "$SUBCOMMAND" ]] || usage
shift || true

case "$SUBCOMMAND" in
  acquire)
    parse_common_flags "$@"
    acquire_once
    ;;
  renew)
    parse_common_flags "$@"
    renew_once
    ;;
  release)
    parse_common_flags "$@"
    release_once
    ;;
  wait-acquire)
    parse_common_flags "$@"
    wait_acquire
    ;;
  renew-loop)
    parse_common_flags "$@"
    renew_loop
    ;;
  run)
    parse_common_flags "$@"
    run_with_lease
    ;;
  *)
    usage
    ;;
esac

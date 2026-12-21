#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HELPER="$REPO_ROOT/scripts/e2e/e2e_lease.sh"

TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT

STATE_DIR="$TMPDIR/state"
mkdir -p "$STATE_DIR"
FAKEBIN="$TMPDIR/bin"
mkdir -p "$FAKEBIN"
LOG="$TMPDIR/curl.log"
STATE="$TMPDIR/mock-state"
MODE_FILE="$TMPDIR/mode"
WAIT_COUNT="$TMPDIR/wait-count"
RENEW_COUNT="$TMPDIR/renew-count"
export LOG STATE MODE_FILE WAIT_COUNT RENEW_COUNT

cat > "$FAKEBIN/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$LOG"
if [[ "$*" == *"-H @-"* ]]; then cat >> "$LOG"; fi

body=""
prev=""
for arg in "$@"; do
  if [[ "$prev" == "-d" ]]; then
    body="$arg"
    break
  fi
  prev="$arg"
done

mode="basic"
if [[ -f "$MODE_FILE" ]]; then
  mode="$(cat "$MODE_FILE")"
fi

if [[ "$mode" == "wait-success" && "$*" == *"/api/v1/admin/e2e/lease/acquire"* ]]; then
  count=0
  if [[ -f "$WAIT_COUNT" ]]; then
    count="$(cat "$WAIT_COUNT")"
  fi
  if [[ "$count" == "0" ]]; then
    echo 1 > "$WAIT_COUNT"
    cat <<'JSON'
{"error":"lease_held","lease":{"lease_id":"lease-existing","holder":"other-runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:05:00Z"}}
JSON
    exit 22
  fi
  cat <<'JSON'
{"lease":{"lease_id":"lease-2","holder":"alice","issued_at":"2026-05-29T13:06:00Z","expires_at":"2026-05-29T13:36:00Z"}}
JSON
  exit 0
fi

if [[ "$mode" == "wait-timeout" && "$*" == *"/api/v1/admin/e2e/lease/acquire"* ]]; then
  cat <<'JSON'
{"error":"lease_held","lease":{"lease_id":"lease-existing","holder":"other-runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:05:00Z"}}
JSON
  exit 22
fi

if [[ "$mode" == "renew-retry" && "$*" == *"/api/v1/admin/e2e/lease/renew"* ]]; then
  count=0
  if [[ -f "$RENEW_COUNT" ]]; then
    count="$(cat "$RENEW_COUNT")"
  fi
  if [[ "$count" == "0" ]]; then
    echo 1 > "$RENEW_COUNT"
    echo "transient renew failure" >&2
    exit 22
  fi
  python3 - "$body" <<'PYTHON'
import json, sys
assert json.loads(sys.argv[1])["lease_id"] == "lease-1"
PYTHON
  echo 2 > "$RENEW_COUNT"
  cat <<'JSON'
{"lease":{"lease_id":"lease-1","holder":"alice \"qa\" \\ runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:50:00Z"}}
JSON
  exit 0
fi

case "$*" in
  *"/api/v1/admin/e2e/lease/acquire"*)
    python3 - "$body" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["holder"] == 'alice "qa" \\ runner'
PY
    if [[ ! -f "$STATE" ]]; then
      cat <<'JSON'
{"lease":{"lease_id":"lease-1","holder":"alice \"qa\" \\ runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:30:00Z"}}
JSON
      touch "$STATE"
      exit 0
    fi
    cat <<'JSON'
{"error":"lease_held","lease":{"lease_id":"lease-1","holder":"alice \"qa\" \\ runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:30:00Z"}}
JSON
    exit 22
    ;;
  *"/api/v1/admin/e2e/lease/renew"*)
    python3 - "$body" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["holder"] == 'alice "qa" \\ runner'
assert payload["lease_id"] == "lease-1"
assert payload["ttl_seconds"] == 120
PY
    cat <<'JSON'
{"lease":{"lease_id":"lease-1","holder":"alice \"qa\" \\ runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:40:00Z"}}
JSON
    ;;
  *"/api/v1/admin/e2e/lease/release"*)
    python3 - "$body" <<'PY'
import json, sys
payload = json.loads(sys.argv[1])
assert payload["holder"] == 'alice "qa" \\ runner'
assert payload["lease_id"] == "lease-1"
PY
    cat <<'JSON'
{"released":true}
JSON
    ;;
  *"/api/v1/admin/e2e/lease"*)
    cat <<'JSON'
{"lease":null}
JSON
    ;;
  *)
    echo "unexpected curl args: $*" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$FAKEBIN/curl"

PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" acquire \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR"

python3 - "$STATE_DIR/lease.json" <<'EOF'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
assert data["lease"]["lease_id"] == "lease-1"
assert data["lease"]["holder"] == 'alice "qa" \\ runner'
EOF

PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" renew \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --state-dir "$STATE_DIR" \
  --ttl-secs 120

python3 - "$STATE_DIR/lease.json" <<'EOF'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
assert data["lease"]["expires_at"] == "2026-05-29T13:40:00Z"
EOF

PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" release \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --state-dir "$STATE_DIR"

[[ ! -f "$STATE_DIR/lease.json" ]] || {
  echo "FAIL: release should remove state file" >&2
  exit 1
}

grep -q '/api/v1/admin/e2e/lease/acquire' "$LOG" || {
  echo "FAIL: acquire was not called" >&2
  exit 1
}
grep -q '/api/v1/admin/e2e/lease/renew' "$LOG" || {
  echo "FAIL: renew was not called" >&2
  exit 1
}
grep -q '/api/v1/admin/e2e/lease/release' "$LOG" || {
  echo "FAIL: release was not called" >&2
  exit 1
}

# JWT revocation can rotate the admin credential while this process holds the
# lease. A cookie file lets renew/release read the current credential.
rm -f "$STATE" "$STATE_DIR/lease.json"
COOKIE_FILE="$TMPDIR/lease-cookie"
printf '%s\n' 'jwt_token=before-revocation' > "$COOKIE_FILE"
PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" acquire \
  --base-url "https://example.test/omt" \
  --cookie-file "$COOKIE_FILE" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR"
printf '%s\n' 'jwt_token=after-revocation' > "$COOKIE_FILE"
PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" release \
  --base-url "https://example.test/omt" \
  --cookie-file "$COOKIE_FILE" \
  --state-dir "$STATE_DIR"
grep -q 'Cookie: jwt_token=before-revocation' "$LOG" || {
  echo "FAIL: acquire did not read the initial cookie file" >&2
  exit 1
}
grep -q 'Cookie: jwt_token=after-revocation' "$LOG" || {
  echo "FAIL: release did not reload the rotated cookie file" >&2
  exit 1
}

printf 'wait-success' > "$MODE_FILE"
rm -f "$WAIT_COUNT"
PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" wait-acquire \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR" \
  --timeout-secs 2 \
  --sleep-secs 0

python3 - "$STATE_DIR/lease.json" <<'EOF'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
assert data["lease"]["lease_id"] == "lease-2"
EOF

printf 'wait-timeout' > "$MODE_FILE"
if PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" wait-acquire \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR" \
  --timeout-secs 1 \
  --sleep-secs 0; then
  echo "FAIL: wait-acquire should time out" >&2
  exit 1
fi

if PATH="$FAKEBIN:$PATH" \
  bash "$HELPER" acquire \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR" \
  --ttl-secs not-a-number; then
  echo "FAIL: acquire should reject non-numeric ttl" >&2
  exit 1
fi

printf 'renew-retry' > "$MODE_FILE"
rm -f "$RENEW_COUNT"
cat > "$STATE_DIR/lease.json" <<'JSON'
{"lease":{"lease_id":"lease-1","holder":"alice \"qa\" \\ runner","issued_at":"2026-05-29T13:00:00Z","expires_at":"2026-05-29T13:30:00Z"}}
JSON
PATH="$FAKEBIN:$PATH" bash "$HELPER" renew-loop \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --state-dir "$STATE_DIR" \
  --ttl-secs 120 \
  --interval-secs 0 &
renew_pid=$!
trap 'kill "$renew_pid" 2>/dev/null || true; wait "$renew_pid" 2>/dev/null || true; rm -rf "$TMPDIR"' EXIT

deadline=$(( $(date +%s) + 2 ))
while true; do
  if [[ -f "$RENEW_COUNT" ]] && [[ "$(cat "$RENEW_COUNT")" == "2" ]]; then
    break
  fi
  if (( $(date +%s) >= deadline )); then
    echo "FAIL: renew-loop did not retry after a transient renew failure" >&2
    exit 1
  fi
  sleep 0.05
done
kill "$renew_pid" 2>/dev/null || true
wait "$renew_pid" 2>/dev/null || true
trap 'rm -rf "$TMPDIR"' EXIT
[[ "$(cat "$RENEW_COUNT")" == "2" ]] || {
  echo "FAIL: renew-loop did not retry after a transient renew failure" >&2
  exit 1
}

printf 'basic' > "$MODE_FILE"
rm -f "$STATE" "$STATE_DIR/lease.json"
if PATH="$FAKEBIN:$PATH" bash "$HELPER" run \
  --base-url "https://example.test/omt" \
  --cookie "jwt_token=test" \
  --holder 'alice "qa" \ runner' \
  --state-dir "$STATE_DIR" \
  --sleep-secs 0 \
  --ttl-secs 120 --renew-interval-secs 0 \
  -- bash -lc 'exit 17'; then
  echo "FAIL: run should return the child exit status" >&2
  exit 1
else
  rc=$?
fi
[[ "$rc" == "17" ]] || {
  echo "FAIL: run returned $rc instead of child exit status 17" >&2
  exit 1
}
[[ ! -f "$STATE_DIR/lease.json" ]] || {
  echo "FAIL: run cleanup should release and remove lease.json" >&2
  exit 1
}

echo "e2e_lease_helper.sh: all tests passed"

#!/usr/bin/env bash
# user_journey_smoke_offline.sh — Journey 5 of user_journey_smoke.sh, offline.
#
# Journey 5 parses the login response's Set-Cookie headers. Its parser has to
# let a correct deployment through, refuse the shapes a browser would treat
# differently from what the check claims, and never print what the server sent
# (a session cookie's value is a live JWT). This script runs that fragment two
# ways and fails when a case ends with the wrong exit code, without the
# script's own verdict (or without the verdict it is about), or when the
# marker that stands in for a cookie value shows up in the output or in the
# verdict:
#
#   1. against canned responses, with curl replaced by a stand-in that writes
#      what `curl -D <file>` writes into that file;
#   2. with the real curl, against a stand-in for the login endpoint on
#      127.0.0.1 (user_journey_smoke_stand_in.py) — the only way to see where
#      curl puts the body, an informational reply and trailer fields.
#
# The verdict is read from a file that only the script's own pass() and fail()
# write to, not from the output, where a python error or another process could
# print a line that looks like one. The judging itself is checked first,
# against outputs it must refuse.
#
# Run it after changing Journey 5 (from the root of the tests repository):
#     bash tests/user_journey_smoke_offline.sh
# It needs no deployment and no credentials; python3 and curl only.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
smoke="$here/user_journey_smoke.sh"
stand_in="$here/user_journey_smoke_stand_in.py"
grep -q '^echo "## Journey 5: ' "$smoke" && grep -q '^echo "## Journey 6: ' "$smoke" || {
    echo "ERROR: could not find Journey 5 / Journey 6 in $smoke" >&2
    exit 2
}

runner=$(mktemp)
port_file=$(mktemp)
verdict_file=$(mktemp)
trap 'rm -f "$runner" "$port_file" "$verdict_file"' EXIT
{
    cat <<'PRELUDE'
set -euo pipefail
ADMIN_PW=stand-in
# Besides the terminal, pass() and fail() write the verdict into VERDICT_FILE,
# a file the self-test names. Nothing else writes there, so a line that merely
# looks like a verdict (a python error containing FAIL, output of another
# process) is not taken for the script's own.
pass() { printf 'pass %s\n' "$1" > "$VERDICT_FILE"; printf '  PASS %s\n' "$1"; }
fail() { printf 'fail %s\n' "$1" > "$VERDICT_FILE"; printf '  FAIL %s\n' "$1" >&2; exit 1; }
COOKIES=$(mktemp)
trap 'rm -f "$COOKIES"' EXIT
LOGIN_HEADERS_FILE=$(mktemp)
trap 'rm -f "$COOKIES" "$LOGIN_HEADERS_FILE"' EXIT
REPLY="${REPLY:-}"
# The stand-in for curl writes into the file named by -D what curl -D writes:
# the status line, then each header line of REPLY, all ended by CRLF, then the
# empty line that closes the header block. An empty line inside REPLY closes a
# block, so REPLY can carry an informational reply or trailer fields of its
# own. RAW_REPLY=1 writes REPLY byte for byte instead, the whole file.
curl() {
    # LIVE=1: the real curl runs (the stand-in for the login endpoint is up).
    [ "${LIVE:-0}" = 1 ] && { command curl "$@"; return; }
    local out=""
    while [ $# -gt 0 ]; do
        if [ "$1" = "-D" ]; then out="$2"; shift; fi
        shift
    done
    [ "${CURL_RC:-0}" = 0 ] || return "$CURL_RC"
    if [ "${RAW_REPLY:-0}" = 1 ]; then
        printf '%s' "$REPLY" > "$out"
    else
        { printf '%s\r\n' "${STATUS_LINE:-HTTP/1.1 200 OK}"
          printf '%s\n' "$REPLY" | sed 's/$/\r/'
          printf '\r\n'
        } > "$out"
    fi
}
PRELUDE
    # From the comment block right above Journey 5's heading to just before
    # Journey 6's: anchored on the headings the script echoes, so a comment
    # elsewhere that happens to start like the section header changes nothing.
    awk '
        { line[NR] = $0 }
        END {
            start = 0; stop = 0
            for (i = 1; i <= NR; i++) {
                if (!start && line[i] ~ /^echo "## Journey 5: /) start = i
                if (!stop && line[i] ~ /^echo "## Journey 6: /) stop = i
            }
            if (!start || !stop) exit 1
            while (start > 1 && (line[start - 1] ~ /^#/ || line[start - 1] ~ /^echo ""$/)) start--
            stop--
            while (stop > start && (line[stop] ~ /^#/ || line[stop] ~ /^echo ""$/)) stop--
            for (i = start; i <= stop; i++) print line[i]
        }' "$smoke"
} > "$runner"
# The fragment must be Journey 5 whole and nothing else.
if [ "$(grep -c '^echo "## Journey' "$runner")" != 1 ] || ! grep -q 'SESSION_NAME=' "$runner" \
    || ! grep -q 'case "\$BASE" in' "$runner" || grep -q 'load-env.sh' "$runner"; then
    echo "ERROR: could not isolate Journey 5 in $smoke" >&2
    exit 2
fi
# Journey 5 must give its verdict through pass() and fail(), the two functions
# above, for the verdict file to mean anything.
grep -qF 'pass*) pass "' "$runner" && grep -qF 'fail*) fail "' "$runner" || {
    echo "ERROR: Journey 5 in $smoke does not report through pass / fail" >&2
    exit 2
}

NL='
'
CR=$'\r'
GOOD='Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite=Strict'
GOOD_HTTP='Set-Cookie: jwt_token=SECRET; Path=/team/; HttpOnly; SameSite=Strict'
NO_COOKIE='expected exactly one Set-Cookie named jwt_token; found 0 among 0'
PASSING="pass cookie: login HTTP 200; one cookie named __Host-jwt_token; Path=/"
total=0
wrong=0
judge_failures=0

# judge <pass|fail> <label> <output> <exit code> [diagnosis] [verdict]
#
# <verdict> is what the script's own pass() / fail() wrote into the verdict
# file: "pass <text>", "fail <text>", or empty when the script ended without
# either. A pass is exit 0 and a "pass cookie: login HTTP 200; …" verdict; a
# refusal is exit 1 and a "fail …" verdict. Anything else is wrong: another
# exit code (a timeout, a crash, a stand-in that did not exit cleanly), no
# verdict, a verdict printed by something else, a verdict of more than one
# line (its text could then carry a diagnosis the first line does not state).
# A diagnosis asked for must be in the verdict itself, not elsewhere in the
# output. The marker must be absent from both the output and the verdict. The
# matching is done by the shell itself: piping a long output into `grep -q`
# fails with pipefail once grep exits early.
judge() {
    local expect="$1" label="$2" out="$3" rc="$4" want="${5:-}" record="${6:-}" got verdict=ok one_line=1
    total=$((total + 1))
    case "$rc" in 0) got=pass ;; 1) got=fail ;; *) got="exit $rc" ;; esac
    [[ $record == *"$NL"* || $record == *"$CR"* ]] && one_line=0
    if [ "$expect" = pass ]; then
        [[ $one_line = 1 && $got == pass && $record == "pass cookie: login HTTP 200;"* ]] || verdict=WRONG
    else
        [[ $one_line = 1 && $got == fail && $record == "fail "* ]] || verdict=WRONG
    fi
    if [ -n "$want" ]; then
        [[ $one_line = 1 && $record == *"$want"* ]] || verdict="WRONG(without the expected verdict)"
    fi
    if [[ $out == *SECRET* || $record == *SECRET* ]]; then
        verdict="WRONG(value in output)"
    fi
    [ "$verdict" = ok ] || wrong=$((wrong + 1))
    printf '%2d %-5s %s (expect %s) rc=%s\n       verdict: %s\n       output: %s\n' "$total" "${verdict%%(*}" \
        "$label" "$expect" "$rc" \
        "$(printf '%s' "$record" | tr '\n' ' ' | cut -c1-150)" \
        "$(printf '%s' "$out" | tr '\n' ' ' | cut -c1-150)"
}

# The judging must refuse each of these; none of them is a real case.
judge_must_refuse() {  # judge_must_refuse <pass|fail> <label> <output> <exit code> [diagnosis] [verdict]
    local before=$wrong
    judge "$@" > /dev/null
    if [ "$wrong" = "$before" ]; then
        judge_failures=$((judge_failures + 1))
        echo "JUDGE ACCEPTED WHAT IT MUST REFUSE: $2"
    fi
    wrong=$before
    total=$((total - 1))
}
LONG_TEXT=$(head -c 1000000 /dev/zero | tr '\0' x)
judge_must_refuse pass "the marker at the start of a long output that ends with a PASS line" \
    "SECRET${NL}${LONG_TEXT}${NL}  PASS cookie: login HTTP 200; rest" 0 "" "$PASSING"
judge_must_refuse fail "a python error that happens to contain the word FAIL" \
    "Traceback (most recent call last):${NL}RuntimeError: FAIL while reading sample" 1
judge_must_refuse fail "a timeout" "  FAIL whatever" 124
judge_must_refuse fail "a python error without a verdict line" "Traceback (most recent call last):" 1
judge_must_refuse pass "exit 0 without a verdict line" "done" 0
judge_must_refuse pass "the PASS line of another status" "  PASS cookie: login HTTP 302; one cookie" 0
judge_must_refuse pass "a PASS line in the output, but no verdict from pass() (another process printed it)" \
    "## Journey 5: cookie${NL}  PASS cookie: login HTTP 200; one cookie named __Host-jwt_token; Path=/" 0
judge_must_refuse fail "the expected diagnosis somewhere in the output, the verdict says something else" \
    "observed curl exit 18${NL}  FAIL unrelated failure" 1 "curl exit 18" "fail unrelated failure"
judge_must_refuse pass "a correct verdict, but the stand-in for the login endpoint exited non-zero" \
    "## Journey 5: cookie${NL}  PASS cookie: login HTTP 200; one cookie named jwt_token; Path=/" 125 "" "$PASSING"
judge_must_refuse pass "the marker inside the verdict itself" "  PASS cookie: login HTTP 200;" 0 "" \
    "pass cookie: login HTTP 200; one cookie named __Host-jwt_token=SECRET; Path=/"
judge_must_refuse pass "a pass verdict, the status is not 200" "  PASS cookie: login HTTP 302;" 0 "" \
    "pass cookie: login HTTP 302; one cookie named __Host-jwt_token; Path=/"
judge_must_refuse fail "a two-line verdict: the FAIL line is wrong, the next line carries the diagnosis" \
    "  FAIL unrelated failure${NL}observed curl exit 18" 1 "curl exit 18" \
    "fail unrelated failure${NL}observed curl exit 18"
judge_must_refuse pass "a two-line verdict whose first line is a correct pass" \
    "  PASS cookie: login HTTP 200;" 0 "one cookie named __Host-jwt_token; Path=/" \
    "pass cookie: login HTTP 200; one cookie${NL}named __Host-jwt_token; Path=/"
judge_must_refuse pass "a verdict that carries a CR" "  PASS cookie: login HTTP 200;" 0 "" \
    "pass cookie: login HTTP 200; one cookie named __Host-jwt_token; Path=/${CR}"

# check <pass|fail> <https|http> <label> <reply> [status line] [curl exit code] [raw] [expected diagnosis]
# — with the stand-in for curl. A reply is the header lines after the status
# line, one per line; with "raw" it is the whole file, byte for byte.
check() {
    local base raw out rc=0 record
    [ "$2" = https ] && base=https://omt.example || base=http://omt.example
    [ "${7:-}" = raw ] && raw=1 || raw=0
    : > "$verdict_file"
    out=$(BASE="$base" PREFIX=/team REPLY="$4" STATUS_LINE="${5:-HTTP/1.1 200 OK}" VERDICT_FILE="$verdict_file" \
        CURL_RC="${6:-0}" RAW_REPLY="$raw" timeout 20 bash "$runner" 2>&1) || rc=$?
    record=$(cat "$verdict_file" 2>/dev/null)
    judge "$1" "$3" "$out" "$rc" "${8:-}" "$record"
}

# live <pass|fail> <scenario> <label> [expected diagnosis] — the real curl
# against the stand-in for the login endpoint. With STAND_IN_EXIT set, the
# stand-in exits with that code after it answered.
live() {
    local port out rc=0 server status record label="$3"
    # Emptied here, not by the stand-in's redirection: that happens in the
    # child, and a stale port from the case before could otherwise be read first.
    : > "$port_file"
    : > "$verdict_file"
    STAND_IN_EXIT="${STAND_IN_EXIT:-0}" python3 "$stand_in" "$2" > "$port_file" &
    server=$!
    for _ in $(seq 1 50); do
        [ -s "$port_file" ] && break
        sleep 0.1
    done
    port=$(head -1 "$port_file" 2>/dev/null)
    if [ -z "$port" ]; then
        wait "$server" 2>/dev/null
        judge "$1" "$3" "the stand-in for the login endpoint did not start" 125
        return
    fi
    out=$(BASE="http://127.0.0.1:$port" PREFIX="" no_proxy=127.0.0.1,localhost \
        NO_PROXY=127.0.0.1,localhost LIVE=1 VERDICT_FILE="$verdict_file" timeout 20 bash "$runner" 2>&1) || rc=$?
    record=$(cat "$verdict_file" 2>/dev/null)
    wait "$server" 2>/dev/null
    status=$?
    if [ "$status" != 0 ]; then
        # The stand-in must have run its scenario to the end. One that exited
        # any other way proves nothing, whatever Journey 5 said about the answer.
        label="$label [the stand-in exited with $status]"
        rc=125
    fi
    judge "$1" "$label" "$out" "$rc" "${4:-}" "$record"
}

# The two live refusals that depend on the wiring (not on judge alone) are
# checked the same way: with the stand-in leaving by the back door after it
# answered, the case must not count.
live_must_refuse() {  # live_must_refuse <pass|fail> <scenario> <label> [expected diagnosis]
    local before=$wrong
    STAND_IN_EXIT=23 live "$@" > /dev/null
    if [ "$wrong" = "$before" ]; then
        judge_failures=$((judge_failures + 1))
        echo "JUDGE ACCEPTED WHAT IT MUST REFUSE: $3"
    fi
    wrong=$before
    total=$((total - 1))
}
live_must_refuse pass good "the stand-in answers correctly, then exits with 23" "one cookie named jwt_token; Path=/"
live_must_refuse fail truncated "the stand-in answers with a cut-off body, then exits with 23" "curl exit 18"

# --- A correct deployment. -------------------------------------------------
check pass https "https, good" "$GOOD" "" 0 "" "one cookie named __Host-jwt_token; Path=/"
check pass https "another cookie beside it" \
    "${GOOD}${NL}Set-Cookie: csrf=SECRET2; Path=/; HttpOnly"
check pass https "lower-case attribute names" \
    'Set-Cookie: __Host-jwt_token=SECRET; path=/; secure; httponly; samesite=Strict'
check pass https "spaces around = and after ;" \
    'Set-Cookie: __Host-jwt_token=SECRET ; Path = / ; Secure ; HttpOnly ; SameSite = Strict'
check pass https "HTTP/2 status line" "$GOOD" "HTTP/2 200"
check pass https "informational reply, then the response" \
    "${NL}HTTP/1.1 200 OK${NL}${GOOD}" "HTTP/1.1 100 Continue"
check pass https "informational reply carries a decoy with the right name, then the response" \
    "Set-Cookie: __Host-jwt_token=SECRET0; Path=/${NL}${NL}HTTP/1.1 200 OK${NL}${GOOD}" "HTTP/1.1 100 Continue"
check pass https "LF-only line endings, the whole file" \
    "HTTP/1.1 200 OK${NL}${GOOD}${NL}${NL}" "" 0 raw
check pass https "name followed by a space before =" \
    'Set-Cookie: __Host-jwt_token =SECRET; Path=/; Secure; HttpOnly; SameSite=Strict'
check pass https "the marker inside an extension attribute's value" "${GOOD}; X-Trace=SECRET4"
check pass https "the marker as an attribute name" "${GOOD}; SECRET5=1"
check pass https "trailer field after the body" \
    "${GOOD}${NL}${NL}Server-Timing: cdn-cache; desc=SECRET6"
check pass https "trailer field whose value is a number" "${GOOD}${NL}${NL}X-Metric: 12345"
check pass https "trailer field the way the real curl writes it, nothing after it" \
    "HTTP/1.1 200 OK${CR}${NL}${GOOD}${CR}${NL}${CR}${NL}X-Metric: 12345${CR}${NL}" "" 0 raw
check pass http "http, prefix /team" "$GOOD_HTTP"
live pass good "real curl: correct header, look-alike in the body" "one cookie named jwt_token; Path=/"
live pass both "real curl: informational reply with a decoy, then the response" \
    "one cookie named jwt_token; Path=/"
live pass trailer "real curl: chunked body with a look-alike line and a trailer field" \
    "one cookie named jwt_token; Path=/"

# --- What must be refused. -------------------------------------------------
check fail https "wrong-case cookie name" \
    'Set-Cookie: __host-JWT_TOKEN=SECRET; Path=/; Secure; HttpOnly; SameSite=Strict'
check fail https "SecureTest=1 only" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; SecureTest=1; HttpOnly; SameSite=Strict'
check fail https "X-Secure is not Secure" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; X-Secure; HttpOnly; SameSite=Strict'
check fail https "Secure=1" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure=1; HttpOnly; SameSite=Strict'
check fail https "HttpOnly=1" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly=1; SameSite=Strict'
check fail https "Path=/x" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/x; Secure; HttpOnly; SameSite=Strict'
check fail https "two Path attributes" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Path=/; Secure; HttpOnly; SameSite=Strict'
check fail https "bare SameSite" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite'
check fail https "SameSite=None" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite=None'
check fail https "SameSite=Lax" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite=Lax'
check fail https "https with Domain" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite=Strict; Domain=example.test'
check fail https "Domain with spaces around =" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path=/; Secure; HttpOnly; SameSite=Strict; Domain =example.test'
check fail https "unprefixed jwt_token beside it" \
    "${GOOD}${NL}Set-Cookie: jwt_token=SECRET2; Path=/; HttpOnly"
check fail https "jwt_token with a space before = beside it" \
    "${GOOD}${NL}Set-Cookie: jwt_token =SECRET2; Path=/"
check fail https "session cookie set twice" \
    "${GOOD}${NL}${GOOD/SECRET/SECRET3}"
check fail https "no Set-Cookie at all" 'Content-Type: application/json'
check fail https "cookie only in the informational reply" \
    "${GOOD}${NL}${NL}HTTP/1.1 200 OK${NL}Content-Type: application/json" "HTTP/1.1 100 Continue" 0 "" \
    "found 0 among 0"
check fail https "status 302 with a good cookie" "$GOOD" "HTTP/1.1 302 Found" 0 "" "the login answered HTTP 302"
check fail https "status 401 with a good cookie" "$GOOD" "HTTP/1.1 401 Unauthorized" 0 "" "the login answered HTTP 401"
check fail https "unreadable status line" "$GOOD" "garbage" 0 "" "came without a status line"
check fail https "words that are not a status line" "$GOOD" "test 200" 0 "" "came without a status line"
check fail https "four-digit status code" "$GOOD" "HTTP/1.1 2000" 0 "" "came without a status line"
check fail https "leading zero in the status code" "$GOOD" "HTTP/1.1 0200" 0 "" "came without a status line"
check fail https "curl could not connect" "" "HTTP/1.1 200 OK" 7 "" "curl exit 7"
check fail http "http: wrong-case name" \
    'Set-Cookie: JWT_token=SECRET; Path=/team/; HttpOnly; SameSite=Strict'
check fail http "http: Secure over plain http" \
    'Set-Cookie: jwt_token=SECRET; Path=/team/; Secure; HttpOnly; SameSite=Strict' "" 0 "" \
    "carries Secure over plain http"
live fail body_only "real curl: look-alike only in the body" "$NO_COOKIE"
live fail info_only "real curl: cookie only in the informational reply" "$NO_COOKIE"
live fail truncated "real curl: body cut off" "curl exit 18"

# --- Shapes that could get response content into a log: refused, and silent.
check fail https "two Set-Cookie lines wrongly folded into one" \
    "${GOOD}, csrf=SECRET2; Path=/"
check fail https "folded line, second cookie inside the last attribute value" \
    "${GOOD}, csrf=SECRET2"
check fail https "quoted Path value that contains ;" \
    'Set-Cookie: __Host-jwt_token=SECRET; Path="/;SECRET"; Secure; HttpOnly; SameSite=Strict'
check fail https "no = after the name, attributes otherwise correct" \
    'Set-Cookie: __Host-jwt_token; Path=/; Secure; HttpOnly; SameSite=Strict' "" 0 "" "found 0 among 1"
check fail https "only a value, no name" 'Set-Cookie: SECRET'

echo "user_journey_smoke_offline: $total cases, $wrong wrong; judging self-checks failed: $judge_failures"
[ "$wrong" = 0 ] && [ "$judge_failures" = 0 ]

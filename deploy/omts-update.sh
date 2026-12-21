#!/usr/bin/env bash
# omts-update.sh — supervised self-hosted omts upgrade.
#
# Upgrades a self-hosted omts binary from a release channel WITHOUT the
# private release repo: the operator runs this script ON the deploy host,
# the script does discovery / signature verification / atomic swap /
# health check / automatic rollback. Nothing here is unattended — no timers,
# no cron; you run it, it is safe or it puts everything back.
#
# Trust model (same root as `omtc upgrade`):
#   - release-omts channel publishes omts-linux-<arch>-v<ver> together with
#     an inline-signed omts-linux-<arch>-v<ver>.manifest.json
#     (Ed25519 over the canonical JSON without the signature field);
#   - this script verifies that manifest against the pubkey PINNED in
#     omts-update.env at install time, then hash-checks the binary against
#     the manifest's sha256. The channel's SHA256SUMS.txt is transport
#     integrity only and is not trusted.
#
# Requirements: bash, curl, jq, sha256sum, openssl 3.x (Ed25519), and either
# `docker compose` or systemd (unit name configurable) for the restart.
#
# Usage:
#   ./omts-update.sh --check              # dry-run: discover + verify, change nothing
#   ./omts-update.sh                      # upgrade to the channel's newest train
#   ./omts-update.sh --version 4.3.1      # pin a specific train version
#   ./omts-update.sh --rollback           # restore the previous binary
#   Add --force to re-apply the running version, to allow a downgrade, or
#   when the running version cannot be determined (omts down and no
#   update-state file yet) — without it the script refuses in all three.
#
# Configuration: omts-update.env next to this script (see the sample in
# deploy/omts-update.env.example). All values may also come from the
# environment.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENV_FILE="${OMTS_UPDATE_ENV_FILE:-$SCRIPT_DIR/omts-update.env}"

# The env file uses the OMTS_UPDATE_* names (see the sample), so it must be
# sourced BEFORE the defaults below read them — otherwise every value in it
# is silently ignored.
[ -f "$ENV_FILE" ] && . "$ENV_FILE"

# --- defaults (override in omts-update.env) -------------------------------
CHANNEL_BASE="${OMTS_UPDATE_CHANNEL:-https://github.com/oh-my-term/release-omts/releases/latest/download}"
#  GitHub latest shape: .../releases/latest/download/<file>
#  Gitee latest shape:  .../releases/download/latest/<file>
#  Pinned train shape:  .../releases/download/v4.3.1/<file>
PUBKEY_B64="${OMTS_UPDATE_PUBKEY_B64:-}"
OMTS_BIN="${OMTS_UPDATE_BIN:-$SCRIPT_DIR/bin/omts}"
case "$OMTS_BIN" in /*) ;; *) OMTS_BIN="$SCRIPT_DIR/$OMTS_BIN" ;; esac
# Empty health/version URLs are DERIVED from the compose services' --listen
# ports (host networking), falling back to 127.0.0.1:6444 — the port the prod
# compose templates listen on (6443 is the retired migration stub).
HEALTH_URL="${OMTS_UPDATE_HEALTH_URL:-}"
VERSION_URL="${OMTS_UPDATE_VERSION_URL:-}"
HEALTH_RETRIES="${OMTS_UPDATE_HEALTH_RETRIES:-30}"
HEALTH_INTERVAL="${OMTS_UPDATE_HEALTH_INTERVAL:-2}"
RESTART_CMD="${OMTS_UPDATE_RESTART_CMD:-auto}"   # auto | none | arbitrary shell string
SYSTEMD_UNIT="${OMTS_UPDATE_SYSTEMD_UNIT:-omts}"
COMPOSE_FILE_OVERRIDE="${OMTS_UPDATE_COMPOSE_FILE:-}"
COMPOSE_SERVICE_OVERRIDE="${OMTS_UPDATE_COMPOSE_SERVICE:-}"

say()  { echo "omts-update: $*"; }
die()  { echo "omts-update: FAIL: $*" >&2; exit 1; }

# --- args ------------------------------------------------------------------
MODE=upgrade
WANT_VERSION=""
FORCE=0
while [ $# -gt 0 ]; do
    case "$1" in
        --check)    MODE=check ;;
        --rollback) MODE=rollback ;;
        --force)    FORCE=1 ;;
        --version)  [ $# -ge 2 ] || die "--version needs a value"; WANT_VERSION="$2"; shift ;;
        --version=*) WANT_VERSION="${1#--version=}" ;;
        *)          die "unknown argument: $1" ;;
    esac
    shift
done

# --- crash-window recovery --------------------------------------------------
# A previous run may have died between the mv's of a swap or a rollback,
# leaving the binary absent (.old exists) or a stale .new behind. Restore a
# consistent state before anything else. Never in --check: it must not touch
# anything.
if [ "$MODE" != "check" ]; then
    if [ ! -f "$OMTS_BIN" ] && [ -f "$OMTS_BIN.old" ]; then
        say "recovering: $OMTS_BIN missing but .old exists — restoring from .old (an earlier run died mid-swap)"
        mv "$OMTS_BIN.old" "$OMTS_BIN"
    fi
    if [ -f "$OMTS_BIN.new" ]; then
        say "cleaning up leftover $OMTS_BIN.new from an interrupted swap"
        rm -f "$OMTS_BIN.new"
    fi
    if [ "$MODE" = "upgrade" ] && [ ! -f "$OMTS_BIN" ]; then
        die "$OMTS_BIN not found (set OMTS_UPDATE_BIN in $ENV_FILE)"
    fi
fi

# --- preflight -------------------------------------------------------------
command -v curl >/dev/null || die "curl not found"
command -v jq >/dev/null || die "jq not found"
command -v sha256sum >/dev/null || die "sha256sum not found"
command -v openssl >/dev/null || die "openssl not found"
openssl version >/dev/null 2>&1 || die "openssl unusable"
[ -n "$PUBKEY_B64" ] || die "OMTS_UPDATE_PUBKEY_B64 is not set (pin the release pubkey in $ENV_FILE)"

ARCH="$(uname -m)"
case "$ARCH" in
    x86_64|amd64) ARCH=amd64 ;;
    aarch64|arm64) ARCH=arm64 ;;
    *) die "unsupported arch $ARCH" ;;
esac

# --- restart mechanism resolution -------------------------------------------
# RESTART_CMD=auto must never hardcode a service name: the single-node
# template calls the service `omts`, the multi-node template calls them
# `omts1`/`omts2` — and both nodes mount the SAME ./bin/omts, so one upgrade
# must restart every service that mounts this binary, one at a time (each
# drains up to ~75s on SIGTERM). Services are discovered from the resolved
# compose file's bind mounts; OMTS_UPDATE_COMPOSE_SERVICE overrides.
COMPOSE_FILE=""
COMPOSE_SERVICES=""
COMPOSE_CONFIG=""

resolve_compose() {
    local candidate bin_dir
    command -v docker >/dev/null 2>&1 || return 1
    docker compose version >/dev/null 2>&1 || return 1
    # A relative OMTS_UPDATE_COMPOSE_FILE would otherwise resolve against
    # the CALLER's cwd here but against SCRIPT_DIR in the `compose config`
    # below — anchor it to SCRIPT_DIR once.
    case "$COMPOSE_FILE_OVERRIDE" in
        /*) ;;
        *) [ -n "$COMPOSE_FILE_OVERRIDE" ] \
               && COMPOSE_FILE_OVERRIDE="$SCRIPT_DIR/$COMPOSE_FILE_OVERRIDE" ;;
    esac
    for candidate in "$COMPOSE_FILE_OVERRIDE" \
                     "$SCRIPT_DIR/docker-compose.yml" \
                     "$SCRIPT_DIR/docker-compose.multi-node.yml"; do
        [ -n "$candidate" ] && [ -f "$candidate" ] || continue
        COMPOSE_FILE="$candidate"
        break
    done
    [ -n "$COMPOSE_FILE" ] || return 1
    COMPOSE_CONFIG="$(cd "$SCRIPT_DIR" && docker compose -f "$COMPOSE_FILE" config --format json 2>/dev/null)" \
        || { COMPOSE_FILE=""; return 1; }
    if [ -n "$COMPOSE_SERVICE_OVERRIDE" ]; then
        COMPOSE_SERVICES="$COMPOSE_SERVICE_OVERRIDE"
        return 0
    fi
    bin_dir="$(cd "$(dirname "$OMTS_BIN")" && pwd)"
    COMPOSE_SERVICES="$(printf '%s' "$COMPOSE_CONFIG" | jq -r \
        --arg bin "$OMTS_BIN" --arg dir "$bin_dir" '
        .services | to_entries
        | map(select((.value.volumes // [])
                     | any(.source == $bin or .source == $dir)))
        | map(.key) | join(" ")')"
    [ -n "$COMPOSE_SERVICES" ] || { COMPOSE_FILE=""; return 1; }
}

# "No compose here" is a normal outcome (systemd / RESTART_CMD override) —
# never let set -e turn that into a silent exit.
resolve_compose || true

service_listen_port() {  # $1=service -> port from its --listen arg ("" if none)
    # `|| true`: head closing the pipe early must not turn into a silent
    # set -e exit at the caller's assignment.
    printf '%s' "$COMPOSE_CONFIG" | jq -r --arg s "$1" '
        .services[$s].command[]? // empty
        | select(startswith("--listen="))
        | sub("^--listen=";"") | split(":") | last' 2>/dev/null | head -1 || true
}

health_targets() {  # one health URL per line; explicit HEALTH_URL wins
    if [ -n "$HEALTH_URL" ]; then printf '%s\n' "$HEALTH_URL"; return 0; fi
    local svc port
    # if/fi (not `&&`): a trailing empty port must not make the loop return
    # 1 and kill the caller's assignment under pipefail.
    for svc in $COMPOSE_SERVICES; do
        port="$(service_listen_port "$svc")"
        if [ -n "$port" ]; then printf 'http://127.0.0.1:%s/healthz\n' "$port"; fi
    done | sort -u
    return 0
}

# Health endpoints: per-service URLs when derived, else the 6444 default.
# The version URL rides the same host:port (any node reports the train).
if [ -z "$HEALTH_URL" ] && [ -z "$COMPOSE_SERVICES" ]; then
    HEALTH_URL="http://127.0.0.1:6444/healthz"
fi
if [ -z "$VERSION_URL" ]; then
    _first_target="$(health_targets | head -1 || true)"
    VERSION_URL="${_first_target:-http://127.0.0.1:6444/healthz}"
    VERSION_URL="${VERSION_URL%/healthz}/api/v1/version"
    unset _first_target
fi

# Pre-flight: the restart plan must be resolvable BEFORE the swap — never
# discover mid-upgrade that the binary cannot be put back into service.
validate_restart() {
    case "$RESTART_CMD" in
        auto)
            if [ -n "$COMPOSE_SERVICES" ]; then
                say "restart plan: docker compose -f $COMPOSE_FILE restart -> $COMPOSE_SERVICES"
            elif command -v systemctl >/dev/null 2>&1 \
                 && systemctl cat "$SYSTEMD_UNIT" >/dev/null 2>&1; then
                say "restart plan: systemctl restart $SYSTEMD_UNIT"
            else
                die "RESTART_CMD=auto found no compose service mounting $OMTS_BIN and no systemd unit '$SYSTEMD_UNIT' — set OMTS_UPDATE_RESTART_CMD (or the compose knobs) in $ENV_FILE"
            fi
            ;;
        none)
            # if/fi (not `&&`): in rollback mode the `&&` short-circuits and
            # the function returns 1 — killing the whole script silently
            # where validate_restart stands as a bare command.
            if [ "$MODE" = "upgrade" ]; then
                say "WARNING: OMTS_UPDATE_RESTART_CMD=none — you restart omts yourself; the automatic rollback will NOT be able to restart either"
            fi
            ;;
    esac
    return 0
}
if [ "$MODE" != "check" ]; then validate_restart; fi

# Raw 32-byte Ed25519 key -> DER SPKI (fixed 12-byte header), then PEM.
# openssl pkey needs a seekable -in file for DER input — a pipe won't do.
make_pubkey_pem() {
    local spki
    printf '%s' "$PUBKEY_B64" | base64 -d | wc -c | grep -qx 32 \
        || die "pinned pubkey is not 32 bytes of base64"
    spki="$(mktemp)"
    { printf '\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00'
      printf '%s' "$PUBKEY_B64" | base64 -d; } > "$spki"
    openssl pkey -pubin -inform DER -in "$spki" -outform PEM 2>/dev/null \
        || die "cannot parse the pinned pubkey as Ed25519 SPKI"
    rm -f "$spki"
}

verify_manifest() {  # $1=manifest path  $2=binary path  $3=expected version
    local manifest="$1" binary="$2" want_ver="$3" pem sigfile canonfile got_ver got_hash
    jq -e . "$manifest" >/dev/null 2>&1 || die "$manifest is not valid JSON"
    got_ver="$(jq -r '.version' "$manifest")"
    [ "$got_ver" = "$want_ver" ] || die "manifest version '$got_ver' != '$want_ver' (stale manifest?)"
    pem="$(make_pubkey_pem)"
    sigfile="$(mktemp)"; canonfile="$(mktemp)"
    trap 'rm -f "$sigfile" "$canonfile"' RETURN
    jq -r '.signature' "$manifest" | base64 -d > "$sigfile"
    # Canonical JSON: compact, keys sorted, UTF-8 raw, NO trailing newline —
    # must byte-match scripts/release/sign-manifest.sh /
    # omt_common::canonical_json (jq appends a newline; strip it).
    printf '%s' "$(jq -Sc 'del(.signature)' "$manifest")" > "$canonfile"
    openssl pkeyutl -verify -pubin -inkey <(printf '%s' "$pem") \
        -rawin -in "$canonfile" -sigfile "$sigfile" >/dev/null 2>&1 \
        || die "manifest signature does NOT verify against the pinned pubkey — do not trust this channel"
    got_hash="$(sha256sum "$binary" | awk '{print $1}')"
    [ "$got_hash" = "$(jq -r '.sha256' "$manifest")" ] \
        || die "binary sha256 does not match the signed manifest"
    say "signature verified (pinned pubkey) + binary sha256 matches manifest"
}

current_version() {
    if [ -f "$OMTS_BIN.update-state" ]; then
        cat "$OMTS_BIN.update-state"; return
    fi
    curl -fsS --max-time 10 "$VERSION_URL" 2>/dev/null | jq -r '.project_version // empty' || true
}

fetch() {  # $1=file name  $2=dest
    curl -fSL --retry 3 --max-time 300 -o "$2" "$CHANNEL_BASE/$1" \
        || die "cannot fetch $1 from $CHANNEL_BASE"
}

restart_omts() {
    case "$RESTART_CMD" in
        auto)
            local svc
            if [ -n "$COMPOSE_SERVICES" ]; then
                for svc in $COMPOSE_SERVICES; do
                    say "restarting compose service $svc (SIGTERM drain up to ~75s)"
                    (cd "$SCRIPT_DIR" && docker compose -f "$COMPOSE_FILE" restart "$svc") || return 1
                done
            elif command -v systemctl >/dev/null 2>&1 \
                 && systemctl cat "$SYSTEMD_UNIT" >/dev/null 2>&1; then
                systemctl restart "$SYSTEMD_UNIT" || return 1
            else
                die "no restart mechanism — set OMTS_UPDATE_RESTART_CMD in $ENV_FILE"
            fi
            ;;
        none) say "restart disabled (OMTS_UPDATE_RESTART_CMD=none) — restart manually" ;;
        *)    eval "$RESTART_CMD" || return 1 ;;
    esac
}

wait_healthy() {  # $1=expected version — EVERY health target must serve it
    local want="$1" i hurl vurl got="" all_ok
    local targets; targets="$(health_targets)"
    [ -n "$targets" ] || targets="http://127.0.0.1:6444/healthz"
    for i in $(seq 1 "$HEALTH_RETRIES"); do
        all_ok=1
        while read -r hurl; do
            # Explicit URLs: the operator's HEALTH/VERSION pair is used as
            # given. Derived URLs: same host:port, /healthz -> /api/v1/version.
            if [ -n "$HEALTH_URL" ]; then vurl="$VERSION_URL"
            else vurl="${hurl%/healthz}/api/v1/version"; fi
            if ! curl -fsS --max-time 5 "$hurl" >/dev/null 2>&1; then all_ok=0; continue; fi
            got="$(curl -fsS --max-time 5 "$vurl" 2>/dev/null | jq -r '.project_version // empty' || true)"
            [ "$got" = "$want" ] || all_ok=0
        done <<< "$targets"
        if [ "$all_ok" = 1 ]; then say "healthy, serving $want"; return 0; fi
        sleep "$HEALTH_INTERVAL"
    done
    say "health check failed (last reported: '${got:-nothing}')"
    return 1
}

# --- rollback --------------------------------------------------------------
if [ "$MODE" = "rollback" ]; then
    [ -f "$OMTS_BIN.previous" ] || die "no previous binary at $OMTS_BIN.previous"
    say "rolling back..."
    cp -f "$OMTS_BIN" "$OMTS_BIN.rolled-forward" 2>/dev/null || true
    # cp (not mv): .previous stays in place, so --rollback remains repeatable
    # even after an automatic rollback already consumed the failure.
    cp "$OMTS_BIN.previous" "$OMTS_BIN"
    chmod +x "$OMTS_BIN"
    restart_omts || die "restart after rollback failed — service may be DOWN, intervene manually"
    GOT="$(curl -fsS --max-time 10 "$VERSION_URL" 2>/dev/null | jq -r '.project_version // empty' || true)"
    [ -n "$GOT" ] && echo "$GOT" > "$OMTS_BIN.update-state"
    say "rollback done (serving: ${GOT:-unknown})"
    exit 0
fi

# --- discovery -------------------------------------------------------------
STATE_DIR="$(mktemp -d)"
trap 'rm -rf "$STATE_DIR"' EXIT
fetch "SHA256SUMS.txt" "$STATE_DIR/sums"

if [ -z "$WANT_VERSION" ]; then
    # `|| true`: with pipefail, a no-match grep would exit the script
    # silently HERE — the die below is the message the operator should see.
    WANT_VERSION="$(grep -oE "omts-linux-${ARCH}-v[0-9]+(\.[0-9]+)+" "$STATE_DIR/sums" \
        | sed "s/omts-linux-${ARCH}-v//" | sort -V | tail -1 || true)"
    [ -n "$WANT_VERSION" ] || die "no omts-linux-${ARCH}-v* in channel SHA256SUMS.txt"
fi

CUR="$(current_version)"
# A garbage version string (endpoint hiccup) must read as "unknown", never
# as a comparable version — the downgrade gate below compares numerically.
[[ "$CUR" =~ ^[0-9]+(\.[0-9]+)*$ ]] || CUR=""
say "current: ${CUR:-unknown}  target: $WANT_VERSION  channel: $CHANNEL_BASE"

if [ -z "$CUR" ] && [ "$FORCE" != 1 ]; then
    # Without the running version the downgrade gate below cannot run, and a
    # replayed older build passes the signature check just as well as the
    # newest one (issue #16 W7-05). --check changes nothing, so it warns.
    if [ -f "$OMTS_BIN.update-state" ]; then
        # The state file is read first and shadows the version endpoint, so
        # restarting omts would not change anything here.
        why="$OMTS_BIN.update-state holds no version number and shadows $VERSION_URL"
        remedy="Delete that file, or pass --force"
    else
        why="no $OMTS_BIN.update-state, and $VERSION_URL gave none"
        remedy="Start omts, or pass --force"
    fi
    if [ "$MODE" = check ]; then
        say "WARNING: cannot determine the running version ($why) — a downgrade could not be caught if this were a real run"
    else
        die "cannot determine the running version ($why): refusing to update blind, an older signed build would pass every check. $remedy"
    fi
fi

if [ -n "$CUR" ] && [ "$FORCE" != 1 ]; then
    if [ "$CUR" = "$WANT_VERSION" ]; then
        say "already on $WANT_VERSION (use --force to re-apply)"
        exit 0
    fi
    if [ "$(printf '%s\n%s\n' "$CUR" "$WANT_VERSION" | sort -V | head -n1)" != "$CUR" ]; then
        die "refusing downgrade: running $CUR is newer than target $WANT_VERSION (override with --force)"
    fi
fi

ASSET="omts-linux-${ARCH}-v${WANT_VERSION}"
fetch "$ASSET" "$STATE_DIR/omts"
fetch "$ASSET.manifest.json" "$STATE_DIR/manifest.json"
verify_manifest "$STATE_DIR/manifest.json" "$STATE_DIR/omts" "$WANT_VERSION"

if [ "$MODE" = "check" ]; then
    say "--check: verified $ASSET against the pinned pubkey; no changes made"
    exit 0
fi

# --- swap + health + rollback ----------------------------------------------
[ -f "$OMTS_BIN" ] || die "$OMTS_BIN not found (set OMTS_UPDATE_BIN in $ENV_FILE)"
say "swapping binary (old kept at $OMTS_BIN.previous)..."
cp -f "$OMTS_BIN" "$OMTS_BIN.previous"
install -m 0755 "$STATE_DIR/omts" "$OMTS_BIN.new"
mv -f "$OMTS_BIN" "$OMTS_BIN.old"
mv "$OMTS_BIN.new" "$OMTS_BIN"

if ! restart_omts || ! wait_healthy "$WANT_VERSION"; then
    say "unhealthy after upgrade — rolling back automatically"
    mv -f "$OMTS_BIN" "$OMTS_BIN.failed"
    # cp (not mv): .previous survives so --rollback still works afterwards.
    cp "$OMTS_BIN.previous" "$OMTS_BIN"
    chmod +x "$OMTS_BIN"
    restart_omts || die "rollback restart failed — service may be DOWN, intervene manually"
    wait_healthy "${CUR:-?}" || true
    [ -n "$CUR" ] && echo "$CUR" > "$OMTS_BIN.update-state"
    die "upgrade to $WANT_VERSION failed; restored ${CUR:-previous} version (failed binary kept at $OMTS_BIN.failed)"
fi

echo "$WANT_VERSION" > "$OMTS_BIN.update-state"
rm -f "$OMTS_BIN.old"
say "upgraded ${CUR:-?} -> $WANT_VERSION (rollback: $0 --rollback)"

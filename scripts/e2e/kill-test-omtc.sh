#!/usr/bin/env bash
set -euo pipefail

die() {
    echo "ERROR: $*" >&2
    exit 1
}

canonical_path() {
    python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
}

client_conf_value() {
    local key="$1"
    local conf="$2"
    awk -F= -v key="$key" '$1 == key { print substr($0, index($0, "=") + 1); exit }' "$conf"
}

kill_tracked_pid() {
    local label="$1"
    local pid_file="$2"
    local cmdline
    local pid

    [[ -f "$pid_file" ]] || return 0
    pid="$(tr -d '[:space:]' < "$pid_file" 2>/dev/null || true)"
    [[ "$pid" =~ ^[0-9]+$ ]] || return 0
    kill -0 "$pid" 2>/dev/null || return 0

    cmdline="$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null || true)"
    if [[ "$cmdline" != *omtc* ]]; then
        die "refusing to signal pid $pid from $pid_file because cmdline is not omtc: ${cmdline:-<empty>}"
    fi

    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 20); do
        if ! kill -0 "$pid" 2>/dev/null; then
            rm -f "$pid_file"
            echo "stopped $label pid=$pid"
            return 0
        fi
        sleep 0.25
    done
    kill -9 "$pid" 2>/dev/null || true
    rm -f "$pid_file"
    echo "forced $label pid=$pid"
}

[[ "${OMT_ENV_ROLE:-}" == "testing" ]] || die "guarded e2e omtc kill requires OMT_ENV_ROLE=testing"
[[ -n "${OMT_E2E_LINUX_HOME:-}" ]] || die "OMT_E2E_LINUX_HOME is required"
[[ -n "${OMT_ENV_PUBLIC_URL:-}" ]] || die "OMT_ENV_PUBLIC_URL is required"

target_home="${OMT_E2E_LINUX_HOME}"
target_real="${OMT_E2E_LINUX_HOME_REALPATH:-$(canonical_path "$target_home")}"
current_real="$(canonical_path "$HOME/.omt")"

if [[ "$target_real" == "$current_real" && "${OMT_E2E_ALLOW_LOCAL_OMTC:-}" != "1" ]]; then
    die "refusing to operate on current user's ~/.omt ($target_real); set OMT_E2E_ALLOW_LOCAL_OMTC=1 only if you explicitly intend that"
fi

conf_path="$target_home/client.conf"
[[ -f "$conf_path" ]] || die "client config not found at $conf_path"
server_url_cache="$(client_conf_value server_url_cache "$conf_path")"
if [[ "$server_url_cache" != "$OMT_ENV_PUBLIC_URL" ]]; then
    die "client.conf server_url_cache '$server_url_cache' does not match loaded e2e URL '$OMT_ENV_PUBLIC_URL'"
fi

kill_tracked_pid "transport" "$target_home/terminal.pid"
kill_tracked_pid "holder" "$target_home/pty-holder.pid"
kill_tracked_pid "worker" "$target_home/worker.pid"

rm -f \
    "$target_home/terminal.pid" \
    "$target_home/pty-holder.pid" \
    "$target_home/worker.pid" \
    "$target_home/pty.sock" \
    "$target_home/pty.port"

echo "guarded e2e omtc runtime cleanup complete for $target_home"

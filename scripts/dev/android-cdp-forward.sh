#!/usr/bin/env bash
# Forward a rig Android device's omta WebView CDP socket to a local TCP port.
#   scripts/dev/android-cdp-forward.sh <family>/<env> [local-port=9299]
# adb serial resolves from the registry ([clients.android]); the script picks
# the webview_devtools_remote_* socket and verifies the CDP endpoint answers.
set -euo pipefail
if [[ $# -lt 1 ]]; then
    echo "usage: $0 <family>/<env> [local-port]" >&2
    exit 2
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
eval "$(bash "$here/../load-env.sh" "$1")"
port=${2:-9299}
serial=${OMT_E2E_ANDROID_ADB_SERIAL:-}
if [[ -z "$serial" ]]; then
    serial=${OMT_E2E_ANDROID_ADB_CONNECT:?env has no [clients.android] entry}
fi
sockets=$(adb -s "$serial" shell cat /proc/net/unix 2>/dev/null \
    | grep -o 'webview_devtools_remote_[0-9]*' | sort -u || true)
if [[ -z "$sockets" ]]; then
    echo "ERROR: no webview_devtools_remote socket on $serial (omtn/omta not running?)" >&2
    exit 3
fi
count=$(printf '%s\n' "$sockets" | wc -l)
sock=$(printf '%s\n' "$sockets" | head -1)
adb -s "$serial" forward --remove "tcp:$port" 2>/dev/null || true
adb -s "$serial" forward "tcp:$port" "localabstract:$sock"
echo "forwarded tcp:$port -> $sock ($count socket(s) found)"
curl -s --noproxy '*' "http://127.0.0.1:$port/json/version" | head -c 200; echo

#!/usr/bin/env bash
# Resolve the Android build's Java environment (D4), scoped to the
# dist-mobile recipe ONLY — never at Makefile parse time, so a missing JDK
# cannot block unrelated targets.
#
#   bash scripts/release/android_java_env.sh home    # echo a usable JAVA_HOME
#   bash scripts/release/android_java_env.sh jtopts  # echo JAVA_TOOL_OPTIONS
#
# `home`: gradle 8.14 supports Java 17..24 (the system JDK drifted to 25 —
# "Unsupported class file major version 69"). Resolution: an explicit
# JAVA_HOME (validated) wins; else a system java whose main version is in
# range (JAVA_HOME derived from its real path); else a UNIQUE
# /usr/lib/jvm/java-{21,17}-openjdk-* hit. Zero or multiple candidates is
# an error with the install hint.
#
# `jtopts`: gradle dependency resolution runs in the DAEMON, whose jvmargs
# (gradle.properties) override GRADLE_OPTS — proxy settings must ride
# JAVA_TOOL_OPTIONS to reach it (2026-09-20 incident: plugins.gradle.org
# TLS reset because the proxy vanished with GRADLE_OPTS). An existing
# JAVA_TOOL_OPTIONS that already carries proxyHost is preserved verbatim
# (explicit operator config wins); otherwise the proxy flags are APPENDED
# to whatever else is there. http_proxy/https_proxy/no_proxy of the
# standard shapes are honored; anything unparseable is an error, not a
# silent skip.
set -euo pipefail

fail() { echo "android-java-env: FAIL: $*" >&2; exit 1; }

java_major() {  # $1 = java binary -> main version ("21", "25", legacy "1.8" -> "8")
    local v
    # grep -m1, not head -1: with JAVA_TOOL_OPTIONS set (proxy injection)
    # java prints "Picked up JAVA_TOOL_OPTIONS: ..." first on stderr and
    # head -1 grabbed THAT line — every proxied build died as "Java 0"
    # (play AAB build, 2026-10-28).
    v="$("$1" -version 2>&1 | grep -m1 'version "' | sed -n 's/.*version "\([^"]*\)".*/\1/p')"
    local first second
    first="${v%%.*}"
    if [ "$first" = "1" ]; then
        local rest="${v#*.}"
        second="${rest%%.*}"
        [ "$second" = "$rest" ] && second=0
        echo "$second"
    else
        echo "${first:-0}"
    fi
}

cmd="${1:-}"
case "$cmd" in
    home)
        if [ -n "${JAVA_HOME:-}" ]; then
            [ -x "$JAVA_HOME/bin/java" ] || fail "JAVA_HOME=$JAVA_HOME has no bin/java"
            major="$(java_major "$JAVA_HOME/bin/java")"
            { [ "$major" -ge 17 ] && [ "$major" -le 24 ]; } 2>/dev/null \
                || fail "JAVA_HOME=$JAVA_HOME is Java $major; gradle 8.14 needs 17..24 (install openjdk-21-jdk-headless)"
            echo "$JAVA_HOME"
            exit 0
        fi
        if command -v java >/dev/null 2>&1; then
            major="$(java_major "$(command -v java)")" || major=""
            if [ -n "$major" ] && [ "$major" -ge 17 ] 2>/dev/null && [ "$major" -le 24 ] 2>/dev/null; then
                real="$(readlink -f "$(command -v java)")"
                echo "$(dirname "$(dirname "$real")")"
                exit 0
            fi
        fi
        # NB: compgen -G does not brace-expand, so spell both globs out.
        jvm_root="${OMT_JVM_DIR:-/usr/lib/jvm}"
        candidates="$({ compgen -G "$jvm_root/java-21-openjdk-*" || true; \
                        compgen -G "$jvm_root/java-17-openjdk-*" || true; } | grep -v '\.jdk$' || true)"
        count=$(printf '%s\n' "$candidates" | grep -c . || true)
        if [ "$count" = "1" ]; then
            echo "$candidates"
        elif [ "$count" = "0" ]; then
            fail "no Java 17..24 found (system java is $(java_major "$(command -v java)" 2>/dev/null || echo unknown)). apt install openjdk-21-jdk-headless, or set JAVA_HOME"
        else
            fail "multiple JVM candidates, set JAVA_HOME explicitly:
$(printf '%s\n' "$candidates" | sed 's/^/  /')"
        fi
        ;;
    jtopts)
        existing="${JAVA_TOOL_OPTIONS:-}"
        if printf '%s' "$existing" | grep -q 'proxyHost'; then
            printf '%s\n' "$existing"
            exit 0
        fi
        flags=""
        parse_proxy() {  # $1=env name, $2=property prefix
            local raw="${!1:-}"
            [ -n "$raw" ] || return 0
            local hostport="${raw#*://}"
            hostport="${hostport%/}"
            local host="${hostport%%:*}" port="${hostport##*:}"
            case "$raw" in
                http://*|https://*|socks5://*) ;;
                *) fail "$1=$raw is not a http(s):// or socks5:// URL the gradle proxy injection understands" ;;
            esac
            [ "$host" != "$port" ] || port=""   # no port segment
            [ -n "$port" ] || fail "$1=$raw carries no port; the proxy flags need host AND port"
            flags="$flags -D$2.proxyHost=$host -D$2.proxyPort=$port"
        }
        parse_proxy http_proxy http
        parse_proxy https_proxy https
        if [ -n "${no_proxy:-}" ]; then
            np="$(printf '%s' "$no_proxy" | tr ',' '|')"
            flags="$flags -Dhttp.nonProxyHosts=\"$np\""
        fi
        if [ -z "$flags" ]; then
            printf '%s\n' "$existing"
        else
            printf '%s %s\n' "$existing" "$flags" | sed 's/^ //'
        fi
        ;;
    *) fail "unknown command '$cmd' (expected home|jtopts)" ;;
esac

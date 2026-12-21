#!/usr/bin/env bash
# Ensure a reachable MySQL for the per-test-database test suites (issue #197
# Phase 1). Prints an `export OMT_TEST_MYSQL_URL=...` line for the caller to
# eval; starts (and leaves running for reuse) a disposable container when no
# server is reachable.
#
# Resolution order (a bare TCP probe cannot prove credentials — 3306 on a
# dev box is often some OTHER project's MySQL — so our own disposable
# container is preferred over the default port whenever docker exists):
#   1. OMT_TEST_MYSQL_URL already set and its TCP port answers → use it
#      (an explicitly declared target is trusted, e.g. the CI service).
#   2. docker available → reuse or start the omt-test-mysql container on
#      127.0.0.1:3307 → export the 3307 URL.
#   3. no docker, but 127.0.0.1:3306 answers → the built-in default URL
#      (last resort: the caller must have provisioned root/omt-test there).
#   4. Otherwise fail with a clear message.
#
# The disposable container keeps running after the suite so the next run
# reuses it; remove it with `docker rm -f omt-test-mysql`.
set -euo pipefail

CONTAINER=omt-test-mysql
DISPOSABLE_PORT=3307
IMAGE="mysql:8.0@sha256:7dcddc01f13bab2f15cde676d44d01f61fc9f99fe7785e86196dfc07d358ae2b"
FAST_MODE_LABEL="tmpfs-fast-v1"

tcp_up() {
    local host="$1" port="$2"
    timeout 2 bash -c "exec 3<>/dev/tcp/${host}/${port}" 2>/dev/null
}

mysql_url_host() { sed -E 's#mysql://([^:/@]+):([^@/]+)@([^:/]+).*#\3#' <<<"$1"; }
mysql_url_port() {
    local port
    port="$(sed -E 's#mysql://[^@]+@[^:/]+(:([0-9]+))?/.*#\2#' <<<"$1")"
    echo "${port:-3306}"
}

url="${OMT_TEST_MYSQL_URL:-}"
if [[ -n "$url" ]] && tcp_up "$(mysql_url_host "$url")" "$(mysql_url_port "$url")"; then
    echo "# ensure-test-mysql: reusing OMT_TEST_MYSQL_URL target"
    exit 0
fi

if command -v docker >/dev/null 2>&1; then
    if [[ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null || true)" == "true" ]] \
        && [[ "$(docker inspect -f '{{index .Config.Labels "omt.test.mysql.mode"}}' "$CONTAINER" 2>/dev/null || true)" == "$FAST_MODE_LABEL" ]] \
        && tcp_up 127.0.0.1 "$DISPOSABLE_PORT"; then
        echo "export OMT_TEST_MYSQL_URL=mysql://root:omt-test@127.0.0.1:${DISPOSABLE_PORT}/"
        exit 0
    fi

    echo "ensure-test-mysql: starting disposable ${CONTAINER} (${FAST_MODE_LABEL}) on 127.0.0.1:${DISPOSABLE_PORT}" >&2
    if docker inspect "$CONTAINER" >/dev/null 2>&1; then
        echo "Existing $CONTAINER is not a ready test database. Refusing to replace it." >&2
        exit 1
    fi
    # Disposable test DB: keep data dir in RAM (tmpfs) and disable durability
    # fsyncs/binlog so hundreds of per-test CREATE/DROP DATABASE DDLs don't
    # spend minutes waiting on disk barriers.
    docker run -d --name "$CONTAINER" \
        --label "omt.test.mysql.mode=${FAST_MODE_LABEL}" \
        --network host \
        --tmpfs /var/lib/mysql:rw,noexec,nosuid,size=1g \
        -e MYSQL_ROOT_PASSWORD=omt-test \
        "$IMAGE" \
        --bind-address=127.0.0.1 \
        --port="$DISPOSABLE_PORT" \
        --skip-log-bin \
        --innodb-flush-log-at-trx-commit=0 \
        --innodb-doublewrite=0 \
        --sync-binlog=0 \
        --performance-schema=OFF >/dev/null

    # Wait until the server answers queries inside the container (the host
    # may not have a mysql client installed).
    for _ in $(seq 1 90); do
        if docker exec "$CONTAINER" \
            mysqladmin ping -h127.0.0.1 --port="$DISPOSABLE_PORT" -u root -pomt-test --silent \
            >/dev/null 2>&1; then
            echo "export OMT_TEST_MYSQL_URL=mysql://root:omt-test@127.0.0.1:${DISPOSABLE_PORT}/"
            exit 0
        fi
        sleep 1
    done

    echo "FAIL: ${CONTAINER} did not become healthy within 90s." >&2
    docker logs --tail 20 "$CONTAINER" >&2 || true
    exit 1
fi

if tcp_up 127.0.0.1 3306; then
    echo "export OMT_TEST_MYSQL_URL=mysql://root:omt-test@127.0.0.1:3306/"
    exit 0
fi

echo "FAIL: no reachable MySQL for the per-test-database suites." >&2
echo "  Point OMT_TEST_MYSQL_URL at a server, or install docker so a" >&2
echo "  disposable container can be started." >&2
exit 1

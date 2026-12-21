#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'check-formal: %s\n' "$*" >&2; exit 1; }

[[ $# -le 2 ]] || fail "usage: $0 [tla2tools.jar] [results-directory]"
jar=${1:-}
results=${2:-target/formal/results}
mkdir -p "$results"
results=$(cd "$results" && pwd -P)
if [[ -n "$jar" ]]; then
    [[ "$jar" = /* ]] || jar="$PWD/$jar"
else
    cache=$(dirname "$results")/tools
    jar="$cache/tla2tools-1.7.4.jar"
fi
cd "$(dirname "$0")/models"

# Every model gets its own passing configuration. The manifest records only
# the cases that are intentionally broken, plus the invariant each must fail.
shopt -s nullglob
models=(*.tla)
configs=(*.cfg)
(("${#models[@]}" > 0)) || fail 'no TLA+ models'
registered=()
for model in "${models[@]}"; do
    config="${model%.tla}.cfg"
    [[ -f "$config" ]] || fail "missing passing configuration $config"
    registered+=("$config")
done

counterexamples=()
while read -r config module invariant extra || [[ -n "$config" ]]; do
    [[ -z "$config" || "$config" = \#* ]] && continue
    [[ "$config" =~ ^[A-Za-z0-9_]+$ && "$module" =~ ^[A-Za-z0-9_]+$ &&
       "$invariant" =~ ^[A-Za-z0-9_]+$ && -z "$extra" ]] || fail 'invalid counterexamples.tsv entry'
    [[ -f "$config.cfg" && -f "$module.tla" ]] || fail "unknown configuration or module for $config"
    registered+=("$config.cfg")
    counterexamples+=("$config $module $invariant")
done < counterexamples.tsv

expected=$(printf '%s\n' "${registered[@]}" | LC_ALL=C sort)
actual=$(printf '%s\n' "${configs[@]}" | LC_ALL=C sort)
if [[ "$expected" != "$actual" ]]; then
    diff -u <(printf '%s\n' "$expected") <(printf '%s\n' "$actual") >&2 || true
    fail 'each configuration must be registered exactly once'
fi

command -v java >/dev/null || fail 'Java is required (CI uses Java 21)'
sha256=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88

verify_jar() {
    [[ -r "$1" ]] || fail "cannot read $1"
    local actual
    if command -v sha256sum >/dev/null; then
        actual=$(sha256sum < "$1")
    else
        actual=$(shasum -a 256 < "$1")
    fi
    [[ "${actual%% *}" = "$sha256" ]] || fail "unexpected TLC SHA-256 for $1 (expected TLA+ v1.7.4)"
}

if [[ -z "${1:-}" && ! -f "$jar" ]]; then
    mkdir -p "$cache"
    download=$(mktemp "$cache/tla2tools.XXXXXX")
    trap 'rm -f "$download"' EXIT
    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --retry 2 --retry-max-time 60 --max-time 30 \
        --output "$download" https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
    verify_jar "$download"
    mv "$download" "$jar"
    trap - EXIT
fi
verify_jar "$jar"

run_dir=$(mktemp -d "$results/run.XXXXXX")
printf 'check-formal: logs in %s\n' "$run_dir"

run() {
    local module=$1 config=$2 expected=${3:-} code=0
    local log="$run_dir/$config.log"
    java -Xmx512m -XX:ActiveProcessorCount=2 -cp "$jar" tlc2.TLC \
        -workers 1 -metadir "$run_dir/$config.states" -config "$config.cfg" "$module" >"$log" 2>&1 || code=$?
    if [[ -n "$expected" ]]; then
        if [[ "$code" != 12 ]] || ! grep -Fxq "Error: Invariant $expected is violated." "$log"; then
            tail -n 45 "$log" >&2
            fail "$config did not reproduce $expected"
        fi
        printf '%s PASS (expected counterexample: %s)\n' "$config" "$expected"
    else
        if [[ "$code" != 0 ]] || ! grep -Fq 'Model checking completed. No error has been found.' "$log"; then
            tail -n 45 "$log" >&2
            fail "$config did not complete successfully"
        fi
        printf '%s PASS\n' "$config"
    fi
    grep 'distinct states found' "$log" | tail -n 1
}

for model in "${models[@]}"; do
    run "${model%.tla}" "${model%.tla}"
done
for scenario in "${counterexamples[@]}"; do
    read -r config module invariant <<< "$scenario"
    run "$module" "$config" "$invariant"
done
printf 'check-formal: %s models, %s expected counterexamples passed\n' "${#models[@]}" "${#counterexamples[@]}"

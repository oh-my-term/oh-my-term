#!/usr/bin/env bash
# Resolve a Bootlin musl cross toolchain and print the cargo env for ONE
# build line (D4). Eval'd inside dist / dist-server recipes:
#
#   eval "$(bash scripts/release/musl_toolchain_env.sh x86_64)" && \
#       cargo build --release -p omtc --target x86_64-unknown-linux-musl
#
# Resolution order:
#   1. explicit X86_64_MUSL_TC / AARCH64_MUSL_TC env var (validated);
#   2. a UNIQUE ~/toolchains/<arch>--musl--stable-* glob hit — zero or
#      multiple candidates are an error listing them (firstword-style
#      guessing once shipped a delisted 2024.02-1 default nobody had);
#   3. aarch64 may also fall back to the system gnu cross gcc for LINKING
#
# The printed vars scope to the eval'ing shell only — the Makefile recipe —
# so nothing leaks into other build lines.
set -euo pipefail

arch="${1:-}"
case "$arch" in
    x86_64)   tc_var=X86_64_MUSL_TC;    triple=x86_64-unknown-linux-musl;    dir_glob='x86-64--musl--stable-*';   prefix_bin=x86_64-buildroot-linux-musl ;;
    aarch64)  tc_var=AARCH64_MUSL_TC;   triple=aarch64-unknown-linux-musl;   dir_glob='aarch64--musl--stable-*';  prefix_bin=aarch64-buildroot-linux-musl ;;
    armv7)    tc_var=ARMV7_MUSL_TC;     triple=armv7-unknown-linux-musleabihf; dir_glob='armv7-eabihf--musl--stable-*'; prefix_bin=arm-buildroot-linux-musleabihf ;;
    *) echo "musl-toolchain-env: unknown arch '$arch' (expected x86_64, aarch64 or armv7)" >&2; exit 2 ;;
esac

toolchains_root="${OMT_MUSL_TOOLCHAINS_DIR:-$HOME/toolchains}"

fail() { echo "musl-toolchain-env: FAIL: $*" >&2; exit 1; }

tc="${!tc_var:-}"
if [ -n "$tc" ]; then
    [ -x "$tc/bin/${prefix_bin}-gcc" ] \
        || fail "$tc_var=$tc has no bin/${prefix_bin}-gcc — wrong directory?"
else
    # shellcheck disable=SC2086
    candidates=$(compgen -G "$toolchains_root/$dir_glob" || true)
    count=$(printf '%s\n' "$candidates" | grep -c . || true)
    if [ "$count" = "1" ]; then
        tc="$candidates"
    elif [ "$count" = "0" ]; then
        fail "no $toolchains_root/$dir_glob found. Install the Bootlin ${arch} musl stable toolchain (URL arch segment is '${dir_glob%%--*}' WITH a hyphen — e.g. https://toolchains.bootlin.com/downloads/releases/downloads/${dir_glob%%--musl*}--musl--stable-2025.08-1/ …) or set $tc_var explicitly"
    else
        fail "multiple candidates, set $tc_var explicitly:
$(printf '%s\n' "$candidates" | sed 's/^/  /')"
    fi
fi

cc="$tc/bin/${prefix_bin}-gcc"
ar="$tc/bin/${prefix_bin}-ar"
[ -x "$cc" ] || fail "$cc is not executable"
[ -x "$ar" ] || fail "$ar is not executable"

echo "export CC_${triple//-/_}=\"$(cd "$(dirname "$cc")" && pwd)/$(basename "$cc")\""
echo "export AR_${triple//-/_}=\"$(cd "$(dirname "$ar")" && pwd)/$(basename "$ar")\""
echo "export CARGO_TARGET_$(echo "${triple//-/_}" | tr '[:lower:]' '[:upper:]')_LINKER=\"$(cd "$(dirname "$cc")" && pwd)/$(basename "$cc")\""
echo "# musl-toolchain-env: $arch -> $tc ($(basename "$cc"))" >&2

#!/usr/bin/env bash
# Produce the Debian 12 arm64 SYSROOT used by `make dist-desktop-linux-arm64`.
#
# Cross-building omtn-linux arm64 needs the webkit2gtk-4.1/GTK dev set as
# ARM64 libraries + headers. Debian multiarch cannot provide it in an amd64
# image (libwebkit2gtk-4.1-dev:arm64 hard-depends on gobject-introspection:arm64
# → python3-mako:arm64, which has no arm64 package body — apt dead end), so
# the sysroot is the FILESYSTEM of a one-shot linux/arm64 Debian 12 container
# (qemu-user binfmt does the emulation for this ONE apt run; every later
# build runs natively against the exported tree).
#
# One-time cost: ~600MB of arm64 debs + a slow emulated apt (tens of
# minutes). Output: $1 (default ~/toolchains/deb12-arm64-sysroot), reused
# by every build thereafter — re-run only when raising the Debian base.
set -euo pipefail

OUT="${1:-$HOME/toolchains/deb12-arm64-sysroot}"
MIRROR="${OMT_LINUX_APT_MIRROR:-}"
APT_MIRROR_ARG=()
[ -n "$MIRROR" ] && APT_MIRROR_ARG=(--build-arg APT_MIRROR="$MIRROR")

command -v docker >/dev/null || { echo "ERROR: docker CLI required" >&2; exit 1; }
# arm64 container exec needs binfmt registered (see build-env-checklist.md):
if ! docker run --rm --platform linux/arm64 debian:12 true 2>/dev/null; then
    echo "ERROR: cannot exec arm64 containers — install qemu-user + qemu-user-binfmt and 'systemctl restart systemd-binfmt' (docs/guides/build-env-checklist.md)" >&2
    exit 1
fi

echo "sysroot: installing arm64 dev set in a one-shot container (qemu — slow, one time)"
docker run --platform linux/arm64 --name omt-deb12-arm64-sysroot-src \
    --env MIRROR="$MIRROR" debian:12 bash -ec '
    if [ -n "$MIRROR" ]; then
        sed -i -e "s|http://deb.debian.org/debian-security|${MIRROR}/debian-security|" \
               -e "s|http://deb.debian.org/debian|${MIRROR}/debian|" \
               /etc/apt/sources.list.d/debian.sources
    fi
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        libwebkit2gtk-4.1-dev libssl-dev libayatana-appindicator3-dev \
        librsvg2-dev libxdo-dev
    rm -rf /var/lib/apt/lists/*
'
trap 'docker rm -f omt-deb12-arm64-sysroot-src >/dev/null 2>&1 || true' EXIT

echo "sysroot: exporting filesystem to $OUT"
mkdir -p "$OUT.tmp"
docker export omt-deb12-arm64-sysroot-src | tar -x -C "$OUT.tmp"
rm -rf "$OUT"
mv "$OUT.tmp" "$OUT"

# Debian ships dev .so symlinks with ABSOLUTE targets (libdbus-1.so ->
# /lib/aarch64-linux-gnu/libdbus-1.so.3.32.4). Inside a sysroot those dangle
# (they resolve against the BUILD container's root), so the linker silently
# falls back to the static .a and dies on symbols like sd_is_socket that the
# shared lib's own NEEDED entries would have resolved. Rewrite every absolute
# symlink to an equivalent RELATIVE one.
fixed=0
while IFS= read -r -d '' link; do
    target=$(readlink "$link")
    case "$target" in
        /*) ;;
        *) continue ;;
    esac
    if [ -e "$OUT$target" ]; then
        rel=$(realpath -m --relative-to="$(dirname "$link")" "$OUT$target")
        ln -sfn "$rel" "$link"
        fixed=$((fixed + 1))
    fi
done < <(find "$OUT" -type l -print0)
echo "sysroot: rewrote $fixed absolute symlinks to relative"

echo "sysroot: $OUT ready ($(du -sh "$OUT" | cut -f1)); builds now run natively against it"

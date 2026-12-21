# Build environment for the omtn-linux (omtn-desktop) release artifact.
#
# Why a pinned Debian 12 container: the produced ELF must run on older
# still-supported distros. Building on a newer host silently raises the
# required glibc — an Ubuntu 24.04 host build requires GLIBC_2.39 and fails
# to start on Debian 12 / Ubuntu 22.04 with
# `libc.so.6: version GLIBC_2.39 not found`. The Debian 12 toolchain links
# against GLIBC_2.34, covering Debian 12+ and Ubuntu 22.04+.
#
# Raising this base image raises that floor: update the dist-desktop-linux
# comment in the Makefile and docs/deploy/build-and-deploy.md with it.
# (musl or crt-static are not options here: Linux omtn renders through the
# system webkit2gtk, which only ships as dynamic glibc libraries.)
#
# The Rust toolchain and cargo registry are NOT baked in — they are
# bind-mounted from the host by the dist-desktop-linux-amd64 Makefile target
# (see the OMT_LINUX_* variables there), so this image only pins the C
# library and the system -dev set.
FROM debian:12

# Optional mirror override for slow links, e.g.:
#   docker build --build-arg APT_MIRROR=http://mirrors.aliyun.com \
#     -f scripts/docker/debian12-desktop-build.Dockerfile scripts/docker
ARG APT_MIRROR=""
RUN if [ -n "$APT_MIRROR" ]; then \
        sed -i -e "s|http://deb.debian.org/debian-security|${APT_MIRROR}/debian-security|" \
               -e "s|http://deb.debian.org/debian|${APT_MIRROR}/debian|" \
               /etc/apt/sources.list.d/debian.sources; \
    fi \
    && apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        build-essential pkg-config file protobuf-compiler libprotobuf-dev cmake \
        ca-certificates \
        libwebkit2gtk-4.1-dev libssl-dev libayatana-appindicator3-dev \
        librsvg2-dev libxdo-dev \
    && rm -rf /var/lib/apt/lists/*

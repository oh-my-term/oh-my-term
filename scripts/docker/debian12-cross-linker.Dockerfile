# amd64 build container for CROSS-compiling omtn-linux arm64
# (`make dist-desktop-linux-arm64`). It carries ONLY the cross toolchain and
# build utilities — the arm64 webkit2gtk/GTK sysroot is a DIRECTORY produced
# by make-deb12-arm64-sysroot.sh and bind-mounted at /sysroot (Debian
# multiarch cannot ship webkit2gtk dev as :arm64 in an amd64 image;
# see that script). The host rustc (bind-mounted from ~/.rustup) compiles
# --target aarch64-unknown-linux-gnu at native speed.
# NB libc6-dev-arm64-cross (arm64 glibc headers + crt) is only a Recommends
# of gcc-aarch64-linux-gnu — with --no-install-recommends it must be listed
# explicitly, else the cross gcc falls back to the amd64 /usr/include and
# dies on bits/libc-header-start.h.
FROM debian:12

# Optional mirror override for slow links, e.g.:
#   docker build --build-arg APT_MIRROR=http://mirrors.aliyun.com \
#     -f scripts/docker/debian12-cross-linker.Dockerfile scripts/docker
ARG APT_MIRROR=""
RUN if [ -n "$APT_MIRROR" ]; then \
        sed -i -e "s|http://deb.debian.org/debian-security|${APT_MIRROR}/debian-security|" \
               -e "s|http://deb.debian.org/debian|${APT_MIRROR}/debian|" \
               /etc/apt/sources.list.d/debian.sources; \
    fi \
    && apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        build-essential pkg-config file protobuf-compiler libprotobuf-dev cmake ca-certificates \
        gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
    && rm -rf /var/lib/apt/lists/*

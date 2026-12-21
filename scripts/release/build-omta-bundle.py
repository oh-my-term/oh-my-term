#!/usr/bin/env python3
"""Build the deterministic omta v1 tar.gz release bundle.

Only the stable, runtime-addressable files in ``ASSET_ALLOWLIST`` are
packaged. Content-hashed nginx siblings and any other files left in
``web/static`` are deliberately ignored.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import os
import sys
import tarfile
import tempfile
from pathlib import Path


ASSET_ALLOWLIST = (
    "admin.html",
    "index.html",
    "native-confirm.html",
    "native-ssh-creds.html",
    "oauth-callback.html",
    "omt-mobile-icon.png",
    "onboarding.html",
    "terminal.html",
    "trusted-devices.html",
    "ui/omt-mobile-icon.png",
)


LICENSE_NAME = "LICENSE"
# Bundle members beyond ASSET_ALLOWLIST (read from the release repo, not the
# assembled static dir). Mirrored by validate-omta-release.py EXPECTED_ASSETS
# and the parity test — keep the three in lockstep.
BUNDLE_EXTRA = ("LICENSE",)
LICENSE_PATH = Path(__file__).resolve().parents[2] / "LICENSE"


def read_assets(source: Path) -> list[tuple[str, bytes]]:
    assets: list[tuple[str, bytes]] = []
    for name in ASSET_ALLOWLIST:
        path = source / name
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"required regular omta asset missing: {name}")
        assets.append((name, path.read_bytes()))
    if not LICENSE_PATH.is_file():
        raise ValueError(f"omta license missing: {LICENSE_PATH} — cannot bundle")
    assets.append((LICENSE_NAME, LICENSE_PATH.read_bytes()))
    return assets


def tar_header(name: str, size: int) -> tarfile.TarInfo:
    header = tarfile.TarInfo(name)
    header.size = size
    header.mode = 0o644
    header.mtime = 0
    header.uid = 0
    header.gid = 0
    header.uname = ""
    header.gname = ""
    header.type = tarfile.REGTYPE
    return header


def build(source: Path, output: Path) -> None:
    assets = read_assets(source)
    files_sha256 = "".join(
        f"{hashlib.sha256(payload).hexdigest()}  {name}\n"
        for name, payload in assets
    ).encode("utf-8")
    entries = [*assets, ("FILES.sha256", files_sha256)]

    output.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{output.name}.", dir=output.parent)
    try:
        with os.fdopen(fd, "wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz:
                with tarfile.open(fileobj=gz, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                    for name, payload in entries:
                        archive.addfile(tar_header(name, len(payload)), io.BytesIO(payload))
        os.chmod(tmp_name, 0o644)
        os.replace(tmp_name, output)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except FileNotFoundError:
            pass
        raise


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", default="web/static")
    parser.add_argument("--output", required=True)
    args = parser.parse_args()

    try:
        build(Path(args.source), Path(args.output))
    except (OSError, ValueError) as error:
        print(f"build-omta-bundle: {error}", file=sys.stderr)
        return 1

    print(f"build-omta-bundle: wrote {args.output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

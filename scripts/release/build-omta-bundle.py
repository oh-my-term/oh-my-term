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
import shutil
import subprocess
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


def compress_deterministic_gzip(tar_bytes: bytes) -> bytes:
    """Losslessly compress deterministic tar bytes into RFC 1952 gzip.

    Prefers ``pigz -11 -n -p 1`` (single-threaded Zopfli with no filename or
    mtime header) when available: 100% standard gzip, bit-for-bit reproducible,
    and saves ~100 KB over zlib level 9 on the assembled HTML bundle so it
    stays comfortably below omta-updater's 2 MiB ``BUNDLE_BYTES_CAP``.
    Falls back to Python's stdlib ``gzip`` (level 9, mtime=0) if ``pigz`` is
    not installed.
    """
    pigz = shutil.which("pigz")
    if pigz and os.environ.get("OMTA_BUNDLE_NO_PIGZ") != "1":
        proc = subprocess.run(
            [pigz, "-11", "-n", "-p", "1", "-c"],
            input=tar_bytes,
            capture_output=True,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout:
            return proc.stdout
    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf, compresslevel=9, mtime=0) as gz:
        gz.write(tar_bytes)
    return buf.getvalue()


def compress_brotli(tar_bytes: bytes) -> bytes:
    """Losslessly compress deterministic tar bytes with Brotli quality 11."""
    brotli_cli = shutil.which("brotli")
    if brotli_cli:
        proc = subprocess.run(
            [brotli_cli, "-q", "11", "-c"],
            input=tar_bytes,
            capture_output=True,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout:
            return proc.stdout
    try:
        import brotli as pybrotli  # type: ignore[import-not-found]
    except ImportError as error:
        raise ValueError(
            "brotli compression requested but neither `brotli` CLI nor Python `brotli` package is installed"
        ) from error
    return pybrotli.compress(tar_bytes, quality=11)


def _write_atomic(output: Path, data: bytes) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{output.name}.", dir=output.parent)
    try:
        with os.fdopen(fd, "wb") as raw:
            raw.write(data)
        os.chmod(tmp_name, 0o644)
        os.replace(tmp_name, output)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except FileNotFoundError:
            pass
        raise


def build(source: Path, output: Path, brotli_output: Path | None = None) -> None:
    assets = read_assets(source)
    files_sha256 = "".join(
        f"{hashlib.sha256(payload).hexdigest()}  {name}\n"
        for name, payload in assets
    ).encode("utf-8")
    entries = [*assets, ("FILES.sha256", files_sha256)]

    tar_buf = io.BytesIO()
    with tarfile.open(fileobj=tar_buf, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name, payload in entries:
            archive.addfile(tar_header(name, len(payload)), io.BytesIO(payload))
    tar_bytes = tar_buf.getvalue()
    _write_atomic(output, compress_deterministic_gzip(tar_bytes))
    if brotli_output is not None:
        _write_atomic(brotli_output, compress_brotli(tar_bytes))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", default="web/static")
    parser.add_argument("--output", required=True)
    parser.add_argument(
        "--brotli-output",
        default=None,
        help="optional companion Brotli (.tar.br, quality 11) output path",
    )
    args = parser.parse_args()

    try:
        build(
            Path(args.source),
            Path(args.output),
            Path(args.brotli_output) if args.brotli_output else None,
        )
    except (OSError, ValueError) as error:
        print(f"build-omta-bundle: {error}", file=sys.stderr)
        return 1

    print(f"build-omta-bundle: wrote {args.output}")
    if args.brotli_output:
        print(f"build-omta-bundle: wrote {args.brotli_output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

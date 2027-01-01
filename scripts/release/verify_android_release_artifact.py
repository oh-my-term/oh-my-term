#!/usr/bin/env python3
"""Verify that an Android release APK is signed and versioned correctly.

Also enforces the Android 16 KB page-size contract (#226) on the native
libraries, at both layers the loader cares about:

- ELF `PT_LOAD.p_align >= 16384` on 64-bit ABIs (arm64-v8a / x86_64). The
  16 KB requirement never applies to 32-bit ABIs — 16 KB-page devices do
  not execute 32-bit code — so they are skipped.
- APK only: `.so` entries must be STORED (uncompressed) with their zip data
  offset 16 KB-aligned. With `extractNativeLibs=false` the loader mmaps the
  library straight out of the APK, so a compressed or misaligned entry
  breaks 16 KB devices even when the ELF itself is fine.

AAB bundles are deliberately NOT zip-alignment-checked: AGP stores bundle
entries deflated and the Play service re-packages (and aligns) the APKs it
serves, so only the ELF layer is testable there.

Scan scope: APK `lib/**.so` entries and AAB `base/lib/**.so` (the base
module — dynamic-feature modules with native libs, currently unused, would
need adding here). APK entries outside `lib/` are not native libraries.
"""

from __future__ import annotations

import argparse
import re
import shutil
import struct
import subprocess
import sys
import zipfile
from pathlib import Path

PAGE_SIZE_16K = 16384
ABI_64BIT = ("arm64-v8a", "x86_64")
DEV_VERSION_RE = re.compile(r"^\d+\.\d+\.\d+-0\.dev\.\d{8}\.g[0-9a-f]{7,}(\.dirty)?$")


def run(argv: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, capture_output=True, text=True)


def resolve_tool(explicit: str | None, env_root: str | None, relative: str, command: str) -> str:
    if explicit:
        return explicit
    if env_root:
        candidate = Path(env_root) / relative
        if candidate.exists():
            return str(candidate)
    discovered = shutil.which(command)
    if discovered:
        return discovered
    sys.exit(f"FAIL: could not find {command}; set --{command}-path or ANDROID_HOME")


def elf_header_table(data: bytes, label: str) -> tuple[int, int, int, int, int]:
    """Validate the ELF header and return (table_end, e_phoff, e_phentsize,
    e_phnum, is64). `data` may be just the 64-byte header — the table-end
    bound is checked by elf_load_aligns against the bytes it was given."""
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise ValueError(f"{label}: not an ELF file")
    ei_class, ei_data = data[4], data[5]
    if ei_class not in (1, 2):
        raise ValueError(f"{label}: unsupported ELF class {ei_class}")
    if ei_data != 1:
        raise ValueError(f"{label}: unsupported ELF data encoding {ei_data} (only little-endian)")
    is64 = ei_class == 2
    if is64:
        e_phoff = struct.unpack_from("<Q", data, 0x20)[0]
        e_phentsize, e_phnum = struct.unpack_from("<HH", data, 0x36)
        expected_entsize = 56
    else:
        e_phoff = struct.unpack_from("<I", data, 0x1C)[0]
        e_phentsize, e_phnum = struct.unpack_from("<HH", data, 0x2A)
        expected_entsize = 32
    if e_phnum == 0:
        raise ValueError(f"{label}: ELF has no program headers")
    if e_phentsize != expected_entsize:
        raise ValueError(f"{label}: unexpected e_phentsize {e_phentsize} (expected {expected_entsize})")
    table_end = e_phoff + e_phnum * e_phentsize
    return table_end, e_phoff, e_phentsize, e_phnum, is64


def elf_load_aligns(data: bytes, label: str) -> list[int]:
    """Return the p_align of every PT_LOAD segment, or raise ValueError.

    Elf64_Phdr: p_type@0x00, p_flags@0x04, p_align@0x30 (entry 0x38).
    Elf32_Phdr: p_type@0x00, p_flags@0x18, p_align@0x1c (entry 0x20) —
    field order differs between the classes; do not unify the offsets.
    """
    table_end, e_phoff, e_phentsize, e_phnum, is64 = elf_header_table(data, label)
    if table_end > len(data):
        raise ValueError(f"{label}: program header table end {table_end} exceeds read size {len(data)}")
    align_off = 0x30 if is64 else 0x1c
    fmt = "<Q" if is64 else "<I"
    aligns = [
        struct.unpack_from(fmt, data, e_phoff + i * e_phentsize + align_off)[0]
        for i in range(e_phnum)
        if struct.unpack_from("<I", data, e_phoff + i * e_phentsize)[0] == 1  # PT_LOAD
    ]
    if not aligns:
        raise ValueError(f"{label}: ELF has no PT_LOAD segments")
    return aligns


def abi_of(entry: str) -> str:
    # APK: lib/<abi>/x.so; AAB: base/lib/<abi>/x.so
    for part in entry.split("/"):
        if part in ("arm64-v8a", "armeabi-v7a", "x86", "x86_64"):
            return part
    raise ValueError(f"no ABI directory in zip entry: {entry}")


def check_elf_page_size(zf: zipfile.ZipFile, entry: str) -> None:
    abi = abi_of(entry)
    if abi not in ABI_64BIT:
        return
    try:
        with zf.open(entry) as f:
            header = f.read(64)
            table_end, _, _, _, _ = elf_header_table(header, entry)
            f.seek(0)
            data = f.read(table_end)  # header + full program header table
        aligns = elf_load_aligns(data, entry)
    except ValueError as exc:
        sys.exit(f"FAIL: {exc}")
    bad = [a for a in aligns if a < PAGE_SIZE_16K]
    if bad:
        sys.exit(
            f"FAIL: {entry}: ELF PT_LOAD p_align {bad} < {PAGE_SIZE_16K} "
            "(16 KB page-size contract; check NDK version — r28+ defaults to 16 KB)"
        )


def check_apk_zip_alignment(zf: zipfile.ZipFile, apk: Path) -> None:
    for info in zf.infolist():
        if not info.filename.startswith("lib/") or not info.filename.endswith(".so"):
            continue
        if info.compress_type != zipfile.ZIP_STORED:
            sys.exit(
                f"FAIL: {info.filename}: compressed in APK — with extractNativeLibs=false "
                "the loader mmaps libraries out of the APK, .so entries must be STORED"
            )
        nlen, elen = _zip_local_header_extra_lens(zf, info)
        data_offset = info.header_offset + 30 + nlen + elen
        if data_offset % PAGE_SIZE_16K != 0:
            sys.exit(
                f"FAIL: {info.filename}: zip data offset {data_offset} is not "
                f"{PAGE_SIZE_16K}-aligned (16 KB page-size contract; re-check AGP packaging)"
            )


def _zip_local_header_extra_lens(zf: zipfile.ZipFile, info: zipfile.ZipInfo) -> tuple[int, int]:
    """Read nlen/elen from the on-disk local header (infolist carries only
    the central-directory copy, which Android's aligner can diverge from)."""
    with open(zf.filename, "rb") as f:
        f.seek(info.header_offset)
        header = f.read(30)
    if header[:4] != b"PK\x03\x04":
        raise ValueError(f"bad local header at {info.header_offset} in {zf.filename}")
    return struct.unpack_from("<H", header, 26)[0], struct.unpack_from("<H", header, 28)[0]


def check_archive(apk: Path, aab: Path | None, expect_abi: str | None) -> None:
    with zipfile.ZipFile(apk) as zf:
        libs = [i.filename for i in zf.infolist() if i.filename.startswith("lib/") and i.filename.endswith(".so")]
        if not libs:
            sys.exit(f"FAIL: {apk.name}: no native libraries found under lib/")
        if expect_abi and not any(l.startswith(f"lib/{expect_abi}/") for l in libs):
            sys.exit(
                f"FAIL: {apk.name}: no native libraries for the required ABI "
                f"{expect_abi} (found: {sorted({l.split('/')[1] for l in libs})}) — "
                "the sideload APK would not install/run on any real device "
                "(check OMT_ANDROID_TARGETS / the tauri --target flags)")
        check_apk_zip_alignment(zf, apk)
        for entry in libs:
            check_elf_page_size(zf, entry)
    print(f"verify_android_release_artifact: 16 KB page-size OK ({apk.name}: zip + ELF)")

    if aab is not None:
        with zipfile.ZipFile(aab) as zf:
            libs = [
                i.filename
                for i in zf.infolist()
                if i.filename.startswith("base/lib/") and i.filename.endswith(".so")
            ]
            if not libs:
                sys.exit(f"FAIL: {aab.name}: no native libraries found under base/lib/")
            for entry in libs:
                check_elf_page_size(zf, entry)
        print(f"verify_android_release_artifact: 16 KB page-size OK ({aab.name}: ELF)")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--apk", required=True, help="signed APK path")
    parser.add_argument("--aab", help="AAB path (ELF page-size check only — Play re-aligns served APKs)")
    parser.add_argument("--expect-version", required=True, help="expected versionName")
    parser.add_argument("--expect-version-code", type=int, help="expected Android versionCode")
    parser.add_argument("--expect-package", help="expected Android application ID")
    parser.add_argument("--expect-label", help="expected application and launcher labels")
    parser.add_argument("--aapt2-path", help="override aapt2 path")
    parser.add_argument("--expect-abi", default="arm64-v8a",
                        help="ABI the APK MUST carry (codex14: without this a "
                             "build-config regression could ship an APK whose native "
                             "libs silently went missing and verify would still pass)")
    parser.add_argument("--apksigner-path", help="override apksigner path")
    parser.add_argument("--apkanalyzer-path", help="override apkanalyzer path")
    parser.add_argument("--forbid-debug-cert", action="store_true",
                        help="fail if APK is signed with an Android Debug certificate")
    parser.add_argument("--require-dev-version", action="store_true",
                        help="fail unless APK versionName matches X.Y.Z-dev.YYYYMMDD.<sha7>[.dirty]")
    args = parser.parse_args()

    apk = Path(args.apk)
    if not apk.is_file():
        sys.exit(f"FAIL: APK not found: {apk}")
    aab = Path(args.aab) if args.aab else None
    if aab is not None and not aab.is_file():
        sys.exit(f"FAIL: AAB not found: {aab}")

    check_archive(apk, aab, args.expect_abi)

    android_home = os_environ("ANDROID_HOME")
    apksigner = resolve_tool(
        args.apksigner_path,
        android_home,
        "build-tools/36.1.0/apksigner",
        "apksigner",
    )
    apkanalyzer = resolve_tool(
        args.apkanalyzer_path,
        android_home,
        "cmdline-tools/latest/bin/apkanalyzer",
        "apkanalyzer",
    )

    verify = run([apksigner, "verify", "--print-certs", str(apk)])
    if verify.returncode != 0:
        sys.exit(
            "FAIL: APK signature verification failed\n"
            f"{verify.stdout}{verify.stderr}"
        )
    if args.forbid_debug_cert and re.search(r"CN\s*=\s*Android Debug\b", verify.stdout, re.I):
        sys.exit(
            f"FAIL: {apk.name} is signed with an Android Debug certificate — "
            "release APK must be signed with the production release keystore\n"
            f"{verify.stdout}"
        )

    version = run([apkanalyzer, "manifest", "version-name", str(apk)])
    if version.returncode != 0:
        sys.exit(
            "FAIL: could not read APK versionName\n"
            f"{version.stdout}{version.stderr}"
        )
    actual_version = version.stdout.strip()
    if actual_version != args.expect_version:
        sys.exit(
            f"FAIL: APK versionName mismatch: expected {args.expect_version}, got {actual_version}"
        )
    if args.require_dev_version and not DEV_VERSION_RE.fullmatch(actual_version):
        sys.exit(
            f"FAIL: dev APK versionName must match X.Y.Z-dev.YYYYMMDD.<sha7>[.dirty], got {actual_version!r}"
        )

    if args.expect_package or args.expect_label or args.expect_version_code is not None:
        aapt2 = resolve_tool(args.aapt2_path, android_home, "build-tools/36.1.0/aapt2", "aapt2")
        badging = run([aapt2, "dump", "badging", str(apk)])
        if badging.returncode != 0:
            sys.exit(f"FAIL: could not read APK identity\n{badging.stdout}{badging.stderr}")
        try:
            check_identity(badging.stdout, args.expect_package, args.expect_label, args.expect_version_code)
        except ValueError as exc:
            sys.exit(f"FAIL: {exc}")

    print(f"verify_android_release_artifact: PASS ({apk.name}, version={actual_version})")


def os_environ(name: str) -> str | None:
    return __import__("os").environ.get(name)


def check_identity(badging: str, package: str | None, label: str | None,
                   version_code: int | None = None) -> None:
    if package:
        found = re.search(r"^package: name='([^']+)'", badging, re.M)
        actual = found.group(1) if found else None
        if actual != package:
            raise ValueError(f"APK package mismatch: expected {package!r}, got {actual!r}")
    if version_code is not None:
        found = re.search(r"^package: [^\n]*\bversionCode='(\d+)'", badging, re.M)
        actual_code = int(found.group(1)) if found else None
        if actual_code != version_code:
            raise ValueError(f"APK versionCode mismatch: expected {version_code}, got {actual_code}")
    if label:
        app = re.search(r"^application-label:'([^']*)'", badging, re.M)
        launcher = re.search(r"^launchable-activity:.*? label='([^']*)'", badging, re.M)
        for kind, found in [("application", app), ("launcher", launcher)]:
            actual = found.group(1) if found else None
            if actual != label:
                raise ValueError(f"APK {kind} label mismatch: expected {label!r}, got {actual!r}")


if __name__ == "__main__":
    main()

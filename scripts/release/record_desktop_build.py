#!/usr/bin/env python3
"""Write the dist/ build record that vouches for an opt-in desktop artifact.

``dist-full``'s deploy receipt covers only the registered payload, so the
opt-in desktop builds have nothing binding their bytes to the train that
published them:

  - ``omtn-desktop-linux-*``  (make dist-desktop-linux-amd64)
  - ``omtn-desktop-macos-*``  (make dist-desktop-macos-arm64)

The publisher used to bridge that gap with a byte search for the baked-in
release pubkey — which proves a trust root, NOT a build: an ELF from any
train (or a hand-patched one) that carries the right literal passed. This
script closes that hole at the source. Called by the SAME make target that
produces the artifact, it writes a local-only record next to it:

    dist/omtn-desktop-linux.build.json
    dist/omtn-desktop-macos.build.json

holding the project version, the build time, the pin/signing context and the
sha256 of every artifact recorded. ``make publish-github-release`` refuses a
desktop artifact that has no record, a record from another train, or a hash
mismatch — the only recovery is to re-run the build that owns dist/ today.

The record is NOT part of the deploy payload (deploy_payload.py leaves the
whole family unregistered; it stays out of the nginx tree) and is NOT
uploaded to GitHub: it is evidence for the publisher, not a channel file.

Usage:
  record_desktop_build.py --dist dist --family linux \
      --project-version <PROJECT> --artifact dist/omtn-desktop-linux-amd64-v<PROJECT>
  record_desktop_build.py --dist dist --family macos \
      --project-version <PROJECT> \
      --artifact dist/omtn-desktop-macos-arm64-v<PROJECT>.app.tar.gz \
      --signing-record dist/omtn-desktop-macos.signing.json
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import sys
from pathlib import Path

SCHEMA_VERSION = 1

FAMILIES = {
    "linux": "omtn-desktop-linux",
    "macos": "omtn-desktop-macos",
}

# Signing modes the macOS bundle signer (sign_desktop_macos_bundle.sh) can
# report. ONLY developer-id+notarized is production: Gatekeeper blocks both
# ad-hoc bundles and un-notarized Developer ID downloads on other machines.
PRODUCTION_SIGNING_MODE = "developer-id+notarized"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def fail(message: str) -> None:
    print(f"record_desktop_build: ERROR: {message}", file=sys.stderr)
    raise SystemExit(1)


def resolve_linux_pin() -> tuple[str, bool]:
    """The OTA trust root baked into the binary — resolved the way
    crates/omtn-desktop/build.rs resolves it (OMTA_RELEASE_PUBKEY_B64, then
    OMT_RELEASE_PUBKEY_B64), plus the explicit dev-key escape hatch."""
    pin = os.environ.get("OMTA_RELEASE_PUBKEY_B64", "").strip()
    if not pin:
        pin = os.environ.get("OMT_RELEASE_PUBKEY_B64", "").strip()
    dev = os.environ.get("OMT_ALLOW_DEV_RELEASE_KEY", "").strip() == "1"
    return pin, dev


def read_signing_record(path: Path) -> dict:
    """What sign_desktop_macos_bundle.sh recorded while signing this bundle."""
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail(f"signing record {path} is not readable JSON: {error}")
    mode = record.get("signing_mode")
    if mode not in ("developer-id+notarized", "developer-id", "adhoc"):
        fail(f"signing record {path} has an unknown signing_mode {mode!r}")
    return record


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dist", default="dist", help="dist/ directory")
    parser.add_argument("--family", required=True, choices=sorted(FAMILIES))
    parser.add_argument("--project-version", required=True)
    parser.add_argument("--artifact", action="append", required=True,
                        help="dist artifact this build produced (repeatable)")
    parser.add_argument(
        "--signing-record", default=None,
        help="macOS only: the signer's record to merge; deleted after the "
             "merge so only the build record remains",
    )
    args = parser.parse_args(argv)

    dist_dir = Path(args.dist)
    family = FAMILIES[args.family]
    artifacts = []
    for raw in args.artifact:
        path = Path(raw)
        if not path.is_file():
            fail(f"artifact {path} is missing — nothing to record")
        artifacts.append({"name": path.name, "sha256": sha256_file(path)})
    artifacts.sort(key=lambda entry: entry["name"])

    record: dict = {
        "schema_version": SCHEMA_VERSION,
        "family": family,
        "project_version": args.project_version,
        "built_at": _dt.datetime.now(_dt.timezone.utc)
                            .strftime("%Y-%m-%dT%H:%M:%SZ"),
        "artifacts": artifacts,
    }

    if args.family == "linux":
        pin, dev_key = resolve_linux_pin()
        record["release_pubkey_b64"] = pin
        record["dev_release_key"] = dev_key
        if not pin and not dev_key:
            fail(
                "no release pin to record: export OMTA_RELEASE_PUBKEY_B64 "
                "(production) or set OMT_ALLOW_DEV_RELEASE_KEY=1 (test build) "
                "— the publisher compares this against the shell's key"
            )
    else:
        if not args.signing_record:
            fail(
                "--signing-record is required for the macos family (written "
                "by scripts/release/sign_desktop_macos_bundle.sh)"
            )
        signing_path = Path(args.signing_record)
        signing = read_signing_record(signing_path)
        record["signing_mode"] = signing["signing_mode"]
        record["notarized"] = bool(signing.get("notarized"))
        record["production_signing_required"] = (
            os.environ.get("OMT_REQUIRE_PRODUCTION_SIGNING", "").strip() == "1"
        )
        signing_path.unlink(missing_ok=True)

    out_path = dist_dir / f"{family}.build.json"
    out_path.parent.mkdir(parents=True, exist_ok=True)
    # Multi-arch merge (2026-09-21, dist-desktop-linux-arm64): one family
    # record serves BOTH linux arches — the second arch's run must keep the
    # first's entries, or the publisher's per-artifact hash check fails on
    # the overwritten arch. Merge only a SAME-train record (same schema,
    # family and project_version); anything else is a stale file from
    # another train and gets replaced, as before.
    if out_path.is_file():
        try:
            previous = json.loads(out_path.read_text(encoding="utf-8"))
        except (ValueError, OSError):
            previous = None
        if (
            isinstance(previous, dict)
            and previous.get("schema_version") == SCHEMA_VERSION
            and previous.get("family") == family
            and previous.get("project_version") == args.project_version
            and isinstance(previous.get("artifacts"), list)
        ):
            known = {entry["name"]: entry for entry in artifacts}
            for entry in previous["artifacts"]:
                if isinstance(entry, dict) and "name" in entry and "sha256" in entry:
                    known.setdefault(entry["name"], entry)
            record["artifacts"] = sorted(known.values(), key=lambda e: e["name"])
    out_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    print(
        f"record_desktop_build: wrote {out_path} "
        f"({', '.join(entry['name'] for entry in record['artifacts'])})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Publish the current release train to the public GitHub channels (gitea#14).

One GitHub release PER COMPONENT, in that component's own public repo, tagged
with the component's OWN version (the components version independently:
omts/omtn-desktop ride the train PROJECT version, omtc the CLIENT version,
omta the WEB_ASSETS version). The four channels are:

  - oh-my-term/release-omts (v<PROJECT>)   server binary + deploy receipt
  - oh-my-term/release-omtc (v<CLIENT>)    omtc + launcher, metainfo, installer
  - oh-my-term/release-omta (v<WEB_ASSETS>) signed native UI bundle
  - oh-my-term/release-omtn (v<PROJECT>)   omtn-desktop bundles

plus every inline-signed per-binary manifest and a per-repo generated
``SHA256SUMS.txt``. Mobile artifacts (APK / AAB / ipa / R8 mapping) are
store-distributed and MUST NOT appear: they are dropped from the plan and the
final upload list is asserted free of them. The gitea ``release-omta`` channel
is a separate transport kept for the installed base; this script never touches
it. Every asset is bucketed to EXACTLY ONE repo — an asset the bucketing does
not recognise is a hard error, so a new family must be registered deliberately.

No new artifact naming scheme is invented: every asset name is a name the
existing catalogs already use, so the existing validators stay authoritative.

  - The inventory is DERIVED, not globbed: scripts/release/deploy_payload.py
    (the same derivation the deploy rsync and the deploy receipt use) lists
    exactly what this release serves, fail-closed on missing/unregistered
    current-version files. ``metainfo.json`` is part of that payload (it is
    served both at the nginx root and inside /dist), and the receipt copy is
    added here.
  - Every planned asset is hashed and cross-checked against
    ``dist/.deploy-ready.json`` (written by ``make dist-full``), so a publish
    cannot ship bytes the deploy path would reject. The families verified in
    their own way are the omta channel manifests (the signed host-relative
    body ``dist/omta-update.json``, whose bundle bytes the omta release
    validator hashes directly) and the
    opt-in desktop builds (unregistered there — a Linux ELF proves its prod
    trust root by carrying the prod pubkey literal in the binary, see
    ``verify_desktop_linux_pins``, and BOTH desktop families prove they were
    built by THIS train through the dist/ build records written next to them,
    see ``check_desktop_build_record``), plus the receipt copy itself.
  - A FULL train is required: a dist-server-shaped payload (no omtn-desktop
    entries) or a missing opt-in Linux desktop build is refused — the public
    channel must not silently publish a partial platform matrix
    (``--allow-partial-desktop`` is the explicit, loud opt-out).

Publication order keeps the public state coherent at every instant:

  1. every component release is created as a DRAFT (invisible to downloads);
  2. assets are reconciled: identical ones are skipped, one whose remote
     digest/size differs from the local bytes REFUSES the run — a published
     asset is never blindly clobbered, and an interrupted run leaves drafts
     rather than a half-updated public channel;
  3. after a re-fetch verifies every asset of EVERY component by name+size
     (+digest), all four drafts are published — those edits are what flip
     GitHub's ``releases/latest/download/<file>`` alias per repo.

An ALREADY-PUBLISHED release is read-only for this pipeline: it is re-verified
asset by asset (present AND byte-identical) and anything missing or diverging
is a hard error listing the drift — with one documented exception: the
train-scoped catalogs (metainfo, the omta channel manifests, the per-repo
SHA256SUMS) of a later train whose component version did NOT bump keep the
published bytes (see audit_published_assets / train_scoped_assets). Backfilling a public release would move
``latest``-anchored downloads one file at a time — a mid-run failure leaves
the channel serving half of one train and half of another. Recovery for a
published release is therefore explicit: fix the dist, delete the tag/release
(``gh release delete v<VERSION> --repo <repo> --cleanup-tag``) and re-run
against a fresh draft. Only a DRAFT is ever written to.

Stable names (``metainfo.json``, ``omta-update.json``, ``SHA256SUMS.txt``)
resolve through that alias; versioned assets stay reachable forever through
the pinned ``releases/download/v<VERSION>/<file>`` URL. A client that fetched
the PREVIOUS train's manifest can still request an asset that only exists in
the old release — same cross-request window every ``latest``-style channel
has (the gitea channel handles it by keeping history, which GitHub does too,
per tag).

Auth: ``GITHUB_TOKEN`` in the environment, passed to the gh CLI through a
scrubbed environment (``GH_TOKEN``/``GH_HOST`` are removed so the token in
the environment is provably the one used, and the github.com host is the only
target). The token never appears on a command line, in a URL, or in any
output; a missing token exits 2 before anything is uploaded.

Usage:
  GITHUB_TOKEN=... make publish-github-release        # after: make dist-full
  python3 scripts/release/publish-github-release.py --dry-run
  python3 scripts/release/publish-github-release.py --only omtc   # one bucket
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

# Self-locating import: publish is executed by path from several loaders
# (make, tests) — make sure the sibling module resolves regardless of cwd.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_manifest  # noqa: E402

RELEASE_REPO_OWNER = "oh-my-term"

# One public repo per component (gitea#14 channel split): each repo serves
# latest/download anchors for ITS artifacts only, so a consumer of one
# component never races another component's train.
COMPONENT_REPOS = {
    "omts": "release-omts",
    "omtc": "release-omtc",
    "omta": "release-omta",
    "omtn": "release-omtn",
}

# The same map with fully-qualified GitHub slugs — the release manifest
# records names a consumer can resolve without knowing the org.
FULL_COMPONENT_REPOS = {
    bucket: f"{RELEASE_REPO_OWNER}/{name}"
    for bucket, name in COMPONENT_REPOS.items()
}

# The tag each component release carries — the component's OWN version, not
# the shared train tag (the four versions move independently).
COMPONENT_VERSION_KEY = {
    "omts": "PROJECT",
    "omtc": "CLIENT",
    "omta": "WEB_ASSETS",
    "omtn": "PROJECT",
}

# Bucketing rules, evaluated in order; the FIRST prefix hit wins, then the
# exact-name table. Anything that matches neither is a hard error — a new
# artifact family must be registered here deliberately, never silently
# dropped into whichever repo happens to publish first.
BUCKET_PREFIXES = (
    ("omtn-desktop-", "omtn"),
    ("omtn-android-", "omtn"),
    ("omtn-ios-", "omtn"),
    ("omtc-", "omtc"),           # includes omtc-launcher-*
    ("omta-", "omta"),           # the page trio only (WEB_ASSETS-versioned)
    ("omts-", "omts"),
    ("deploy-receipt-", "omts"), # deploy orchestration evidence
    ("install-v", "omtc"),       # install-v<CLIENT>.sh(+.sha256), install-v3.*
)
BUCKET_EXACT_NAMES = {
    # omtc's channel entry point (also read by the desktop installer UI)
    "metainfo.json": "omtc",
    # the omta update-channel manifest (host-relative form) belongs
    # beside the bundle it points at (omta-changelog.json / omta-v*.changelog.json
    # also route to "omta" via BUCKET_PREFIXES ("omta-", "omta"))
    "omta-update.json": "omta",
    # deployment material for the server family (oauth/landing pages use it)
    "omt-mobile-icon.png": "omts",
    # supervised self-hosted updater + its config sample (stable names:
    # repo files, not dist payloads — the version-stamped dist rules do
    # not apply and never will)
    "omts-update.sh": "omts",
    "omts-update.env.example": "omts",
}

DEV_PUBKEY_PATH = Path(os.environ.get("OMT_CONFIG_DIR", Path.home() / ".config/oh-my-term")) / "secrets" / "dev-release.pub.b64"
REPO_ROOT = Path(__file__).resolve().parent.parent.parent
RECEIPT_PATH = Path("dist") / ".deploy-ready.json"
VERSION_KEYS = ("CLIENT", "PROJECT", "WEB_ASSETS")
SUMS_NAME = "SHA256SUMS.txt"
GITHUB_HOST = "github.com"


class PublishError(Exception):
    pass


# Internal/dev mobile build artifacts never go to GitHub: Play-only AAB
# bundles, R8 mapping files, and dev-signed APKs must never leak. Production-
# signed omtn-android-v<PROJECT>.apk and omtn-ios-v<PROJECT>.ipa DO ship in
# release-omtn alongside the desktop bundles.
MOBILE_PREFIXES = ("omtn-android-dev-",)
MOBILE_FORBIDDEN = re.compile(r"\.aab$|-mapping\.txt$|^omtn-android-dev-")

# dist/ family the deploy receipt deliberately does not cover
# (scripts/release/deploy_payload.py::deliberately_unregistered); hashed
# locally and listed in SHA256SUMS.txt. The receipt copy generated here and
# the tag-pinned channel manifests are verified in their own ways too.
RECEIPT_EXEMPT_PREFIXES = ("omtn-desktop-linux-", "omts-linux-arm64-")

# The omta channel manifest is HOST-RELATIVE (release#3, 2026-09-20): its
# bundle.url is the bare bundle filename, resolved by every consumer against
# the manifest's own URL (omta-updater's resolve_bundle_url has joined
# relative names since the signed-update mechanism shipped on 2026-08-02,
# so the entire installed base understands it). One signed body therefore
# serves every host byte-identically — GitHub, the Gitee mirror, and any
# self-hosted dist copy — which is what "mirror" means: the bytes must not
# change when the domain or path does. A latest-alias race (the alias moves
# between a client's manifest fetch and its bundle fetch) can only 404 the
# versioned bundle filename, never serve wrong bytes: the client refetches
# the manifest and converges on the next try, with sha256 as the backstop.
CHANNEL_MANIFEST_NAME = "omta-update.json"
CHANNEL_MANIFEST_ASSETS = (CHANNEL_MANIFEST_NAME,)

# The omtn platform matrix a public train must carry: desktop bundles +
# production-signed Android APK and iOS IPA. Matched as metainfo/dist name
# prefixes of the CURRENT PROJECT version.
DESKTOP_REQUIRED = (
    "omtn-desktop-windows-",
    "omtn-desktop-macos-",
    "omtn-android-",
    "omtn-ios-",
)

# Local build records (record_desktop_build.py, called by the make target that
# produced each opt-in desktop artifact). The deploy receipt deliberately does
# not cover either family, so these are the only proof that the bytes in dist/
# came from the train being published — the byte-searched trust-root pin below
# proves a key, not a build.

# Assets whose bytes are scoped to the TRAIN, not to the component: the
# signed catalogs carry train-level fields (generation timestamps, the
# PROJECT version, the whole-train inventory), so a later train whose
# component version did NOT bump produces different bytes for them while
# every actual component artifact stays identical. Against an
# ALREADY-PUBLISHED component release they are therefore expected to differ
# and are SKIPPED instead of refused — the published component release keeps
# serving its own signed catalog, which is exactly what the installed base
# of that component version should keep reading (codex P1: otherwise a
# PROJECT-only or page-only train could never republish while a component
# tag was already live). SHA256SUMS.txt joins them: it is written from the
# bucket's COMPLETE asset set (stage_bucket), so when the train-scoped
# catalogs diverge the sums file diverges with them (4.2.33, the first train
# that did not bump WEB_ASSETS, refused to publish on exactly that). A
# skipped sums file proves nothing about the payload anyway — every binary,
# bundle and installer is still byte-verified INDIVIDUALLY in the same pass
# and refuses on any drift.
def train_scoped_assets(versions: dict[str, str]) -> set[str]:
    return {
        "metainfo.json",
        CHANNEL_MANIFEST_NAME,
        f"omta-v{versions['WEB_ASSETS']}.manifest.json",
        SUMS_NAME,
    }
LINUX_BUILD_RECORD = "omtn-desktop-linux.build.json"
MACOS_BUILD_RECORD = "omtn-desktop-macos.build.json"
MACOS_PRODUCTION_SIGNING_MODE = "developer-id+notarized"


def omts_asset_name(project_version: str) -> str:
    arch = {
        "x86_64": "amd64",
        "amd64": "amd64",
        "aarch64": "arm64",
        "arm64": "arm64",
    }.get(platform.machine().lower())
    if arch is None:
        raise PublishError(
            f"unsupported build host arch {platform.machine()!r} for the "
            "omts asset name"
        )
    return f"omts-linux-{arch}-v{project_version}"


def receipt_asset_name(project_version: str) -> str:
    return f"deploy-receipt-v{project_version}.json"


def bucket_of(name: str) -> str:
    """The component repo an asset belongs to; unknown names fail closed."""
    for prefix, bucket in BUCKET_PREFIXES:
        if name.startswith(prefix):
            return bucket
    bucket = BUCKET_EXACT_NAMES.get(name)
    if bucket is not None:
        return bucket
    raise PublishError(
        f"asset {name!r} matches no component bucket — register it in "
        "BUCKET_PREFIXES/BUCKET_EXACT_NAMES "
        f"(omts={COMPONENT_REPOS['omts']}, omtc={COMPONENT_REPOS['omtc']}, "
        f"omta={COMPONENT_REPOS['omta']}, omtn={COMPONENT_REPOS['omtn']}) "
        "before it can be published"
    )


def component_repo(bucket: str) -> str:
    return f"{RELEASE_REPO_OWNER}/{COMPONENT_REPOS[bucket]}"


# Asset upload order: the sums file last, so a reader can never see a sums
# file describing assets the release does not (yet) have.
UPLOAD_ORDER_LAST = (SUMS_NAME,)


def sha256_bytes(content: bytes) -> str:
    return hashlib.sha256(content).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def read_versions(repo_root: Path) -> dict[str, str]:
    """CLIENT / PROJECT / WEB_ASSETS from version.rs (the same source the
    whole pipeline signs against)."""
    path = repo_root / "crates" / "omt-common" / "src" / "version.rs"
    text = path.read_text(encoding="utf-8")
    versions = {}
    for key in VERSION_KEYS:
        match = re.search(rf'^pub const {key}: &str = "([^"]+)";', text, re.MULTILINE)
        if match is None:
            raise PublishError(f"could not find {key} in {path}")
        versions[key] = match.group(1)
    return versions


def load_receipt(repo_root: Path, versions: dict[str, str]) -> dict:
    """The dist-full deploy receipt — the integrity anchor of the publish."""
    path = repo_root / RECEIPT_PATH
    if not path.is_file():
        raise PublishError(
            f"{path} missing — run `make dist-full` first; publishing an "
            "unreceipted dist/ would bypass the deploy-path integrity gate"
        )
    try:
        receipt = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise PublishError(f"{path} is not valid JSON: {error}") from error
    if receipt.get("versions") != versions:
        raise PublishError(
            f"{path} was written for versions {receipt.get('versions')} but "
            f"version.rs declares {versions} — rebuild with make dist-full"
        )
    files = receipt.get("files")
    if not isinstance(files, dict) or not files:
        raise PublishError(f"{path} has no file inventory")
    return receipt


def derive_payload(repo_root: Path, dist_dir: Path) -> list[str]:
    """Catalog-derived dist inventory (deploy_payload.py) — the same list the
    deploy rsync and the receipt consume. Fail-closed on drift."""
    script = repo_root / "scripts" / "release" / "deploy_payload.py"
    if not script.is_file():
        raise PublishError(f"missing {script}")
    result = subprocess.run(
        [sys.executable, str(script), str(dist_dir)],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip()
        raise PublishError(
            "dist inventory derivation failed (deploy_payload.py): " + detail
        )
    return result.stdout.split()


def desktop_linux_files(dist_dir: Path, project_version: str) -> list[str]:
    """Opt-in omtn-desktop-linux artifacts of the CURRENT train. deploy_payload
    leaves them unregistered (no installer consumes them), but #14 publishes
    all three desktop platforms, so they ride along when present."""
    return sorted(
        entry.name
        for entry in dist_dir.glob(f"{RECEIPT_EXEMPT_PREFIXES[0]}*-v{project_version}")
        if entry.is_file()
    )


def require_desktop_train(
    dist_dir: Path, versions: dict[str, str], allow_partial: bool
) -> None:
    """Refuse a partial desktop matrix: validate-deploy-prebuilt tolerates a
    dist-server payload (no omtn entries at all), the public channel must
    not."""
    project = versions["PROJECT"]
    metainfo_path = dist_dir / "metainfo.json"
    try:
        metainfo = json.loads(metainfo_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise PublishError(f"{metainfo_path} is not readable JSON: {error}") from error
    binaries = metainfo.get("binaries") or {}
    for family in DESKTOP_REQUIRED:
        present = [
            name for name in binaries
            if name.startswith(family) and f"v{project}" in name
        ]
        if present:
            continue
        raise PublishError(
            f"metainfo carries no {family}v{project} entry — this looks like a "
            "dist-server payload; the public channel publishes a FULL train. "
            "Run `make dist-full` (not dist-server) first"
            + (", or pass --allow-partial-desktop to publish a partial matrix "
               "deliberately" if allow_partial else "")
        )
    if not desktop_linux_files(dist_dir, project) and not allow_partial:
        raise PublishError(
            f"dist/ has no omtn-desktop-linux-*v{project} build — #14 publishes "
            "all three desktop platforms. Run `make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` "
            "first, or pass --allow-partial-desktop to publish without Linux "
            "deliberately"
        )


def require_elf_machine(path: Path, machine: str, label: str) -> None:
    """Assert a Linux ELF's e_machine (the arm64 omts cross build has no
    receipt to hash-match, so its architecture is the cheap hard gate: a
    stray x86-64 binary renamed into the arm64 slot fails here)."""
    elf_machines = {"AArch64": 0xB7, "x86-64": 0x3E}
    want = elf_machines.get(machine)
    if want is None:
        raise PublishError(f"require_elf_machine: unknown machine {machine!r}")
    header = path.read_bytes()[:20]
    if len(header) < 20 or header[:4] != b"\x7fELF":
        raise PublishError(f"{label} is not a Linux ELF — rebuild it")
    got = int.from_bytes(header[18:20], "little")
    if got != want:
        raise PublishError(
            f"{label}: ELF e_machine is 0x{got:04x}, expected {machine} "
            f"(0x{want:04x}) — rebuild with make dist-omts-linux-arm64"
        )


def receipt_relative(name: str, project_version: str) -> str:
    """Map an asset name onto its repo-relative receipt inventory key."""
    if name == omts_asset_name(project_version):
        return "bin/omts"
    return f"dist/{name}"


def resolve_dev_pubkey() -> str:
    """The PUBLIC dev release key (the shared test-family keypair, hardcoded
    in omtn-desktop's build.rs guard and committed as the test-family
    pubkey). The publisher needs it to recognise — and refuse — a dev-family
    dist, and to catch a dev-pinned desktop Linux ELF."""
    dev_pubkey = os.environ.get("OMT_DEV_RELEASE_PUBKEY_B64", "").strip()
    if dev_pubkey:
        return dev_pubkey
    try:
        return DEV_PUBKEY_PATH.read_text(encoding="utf-8").strip()
    except OSError:
        raise PublishError(
            f"cannot read the dev release pubkey at {DEV_PUBKEY_PATH} and "
            "OMT_DEV_RELEASE_PUBKEY_B64 is unset — without it this script "
            "cannot tell a prod-key dist from a dev-key one; export "
            "OMT_DEV_RELEASE_PUBKEY_B64 to continue"
        )


def verify_channel_key(dist_dir: Path) -> str:
    """The public channel is THE default channel: every shell and every omtc
    pins the PROD release key out of the box, so only a prod-family dist may
    be published. Two fail-closed checks on the signed catalogs themselves:

      1. the dist's metainfo and the GitHub channel manifest must verify
         under OMT_RELEASE_PUBKEY_B64 (the key the whole deploy gate tied to
         the env's own secrets file);
      2. that key must NOT be the dev release key — a test-family dist on the
         public channel would rotate every enrolled device's trust root.

    Runs BEFORE anything is uploaded; there is no opt-out.
    """
    pubkey = os.environ.get("OMT_RELEASE_PUBKEY_B64", "").strip()
    if not pubkey:
        raise PublishError(
            "OMT_RELEASE_PUBKEY_B64 is not set — load the target env first "
            "(eval \"$(scripts/load-env.sh <family>/<env>)\"); the public "
            "channel must be published from a PROD-key dist"
        )
    dev_pubkey = resolve_dev_pubkey()
    if pubkey == dev_pubkey:
        raise PublishError(
            "refusing to publish: OMT_RELEASE_PUBKEY_B64 is the PUBLIC dev "
            "release key (test family). The GitHub channel is the default "
            "source for every shell and omtc, and their builtin pin is the "
            "prod key — rebuild the train with `make dist-full` in a "
            "production env (OMT_ALLOW_DEV_RELEASE_KEY unset)"
        )
    for name in ("metainfo.json", CHANNEL_MANIFEST_NAME):
        manifest_path = dist_dir / name
        if not manifest_path.is_file():
            # A missing channel manifest is reported by its own step with the
            # actionable message; only a PRESENT one must prove its key.
            continue
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise PublishError(f"{manifest_path} is not readable JSON: {error}") from error
        if not signed_by(manifest, pubkey):
            raise PublishError(
                f"{name} does not verify under OMT_RELEASE_PUBKEY_B64 — this "
                "dist was not signed by the prod key in this shell; run "
                "`make dist-full` in the production env and publish that"
            )
    return pubkey


def signed_by(manifest: dict, pubkey_b64: str) -> bool:
    """Inline Ed25519 verification over the canonical JSON body (same scheme
    as sign-manifest.sh / validate-omta-release.py)."""
    signature = manifest.get("signature")
    if not signature:
        return False
    try:
        from cryptography.exceptions import InvalidSignature
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
        key = Ed25519PublicKey.from_public_bytes(decode_pubkey_bytes(pubkey_b64))
        body = dict(manifest)
        body.pop("signature")
        canonical = json.dumps(
            body, separators=(",", ":"), sort_keys=True, ensure_ascii=False
        ).encode("utf-8")
        key.verify(base64.b64decode(signature, validate=True), canonical)
        return True
    except (ImportError, InvalidSignature, ValueError, TypeError):
        return False


def decode_pubkey_bytes(pubkey_b64: str) -> bytes:
    decoded = base64.b64decode(pubkey_b64, validate=True)
    if len(decoded) != 32:
        raise ValueError(f"pubkey must decode to 32 bytes, got {len(decoded)}")
    return decoded


def load_channel_manifest(
    dist_dir: Path,
    versions: dict[str, str],
) -> Path:
    """Check the signed host-relative channel manifest (dist/omta-update.json)
    this publisher serves as itself (and, transitionally, as the legacy Gitee
    alias). Deep signature verification lives in validate-omta-release.py
    (the validate-deploy-prebuilt gate); here the publisher pins the channel
    shape — bundle.url must be the bare bundle FILENAME, the form every
    consumer resolves against the manifest's own URL — and the bundle bytes
    it points at."""
    path = dist_dir / CHANNEL_MANIFEST_NAME
    if not path.is_file():
        raise PublishError(
            f"{path} missing — `make sign-omta` writes it next to the bundle"
        )
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise PublishError(f"{path} is not valid JSON: {error}") from error
    bundle = manifest.get("bundle") or {}
    expected_url = f"omta-v{versions['WEB_ASSETS']}.tar.gz"
    url = bundle.get("url")
    if url != expected_url:
        raise PublishError(
            f"{CHANNEL_MANIFEST_NAME} pins bundle.url {url!r}, but the "
            f"host-relative channel form is the bare filename "
            f"{expected_url!r} (release#3) — re-run `make sign-omta` without "
            "the variant --bundle-url overrides"
        )
    bundle_path = dist_dir / expected_url
    if not bundle_path.is_file():
        raise PublishError(f"{bundle_path} missing — run `make dist-full` first")
    bundle_bytes = bundle_path.read_bytes()
    if bundle.get("size") != len(bundle_bytes):
        raise PublishError(f"{CHANNEL_MANIFEST_NAME} bundle size mismatch")
    if bundle.get("sha256") != sha256_bytes(bundle_bytes):
        raise PublishError(f"{CHANNEL_MANIFEST_NAME} bundle sha256 mismatch")
    if not manifest.get("signature"):
        raise PublishError(
            f"{CHANNEL_MANIFEST_NAME} is unsigned — run `make sign-omta` in the "
            "env-loaded shell"
        )
    return path


def verify_desktop_linux_pins(
    dist_dir: Path,
    names: list[str],
    prod_pubkey_b64: str,
    dev_pubkey_b64: str,
) -> None:
    """Trust-root pin check for the opt-in omtn-desktop-linux-* ELFs.

    They are the ONE published family nothing else vouches for: deploy_payload
    leaves them unregistered (no installer consumes them), so neither the
    deploy receipt nor any signed catalog covers them, and metainfo has no
    entry a signature could bind. A stale Linux ELF built by a DEV-family
    shell could therefore ride into a prod publish unnoticed — build.rs only
    panics on a dev pin when OMT_ALLOW_DEV_RELEASE_KEY is unset, so a
    test-env build (or an empty OMTA_RELEASE_PUBKEY_B64) ships a binary whose
    OTA trust root is the public dev key, and it would accept dev-signed omta
    updates forever.

    build.rs bakes the key into the binary as a 44-char canonical base64
    literal (``option_env!("OMTA_RELEASE_PUBKEY_B64")`` in
    crates/omtn-desktop/src/main.rs), so the pins are asserted by byte search:
      - the PROD pubkey literal MUST be present, and
      - the PUBLIC dev key literal MUST NOT be (its presence means the binary
        was built in a dev-family shell, with or without a prod pin too).
    """
    problems: list[str] = []
    for name in names:
        path = dist_dir / name
        blob = path.read_bytes()
        pinned = True
        if prod_pubkey_b64.encode("ascii") not in blob:
            pinned = False
            problems.append(
                f"{name}: the prod release pubkey is not baked into this "
                "binary — it was not built in a production env shell "
                "(OMTA_RELEASE_PUBKEY_B64 unset or a foreign key)"
            )
        if dev_pubkey_b64.encode("ascii") in blob:
            pinned = False
            problems.append(
                f"{name}: built with the PUBLIC dev release key "
                "(OMT_ALLOW_DEV_RELEASE_KEY=1 shell) — its OTA trust root is "
                "the shared test key"
            )
        if pinned:
            print(f"  pin: {name} carries the prod release pubkey")
    if problems:
        raise PublishError(
            "omtn-desktop-linux trust-root pin check failed — rebuild the "
            "Linux desktop artifact in the production env (`make "
            "dist-desktop-linux-amd64` with OMTA_RELEASE_PUBKEY_B64 set and "
            "OMT_ALLOW_DEV_RELEASE_KEY unset) or drop it from the train:\n  "
            + "\n  ".join(problems)
        )


def load_desktop_build_record(dist_dir: Path, name: str) -> dict:
    """Parse a dist/ build record written by record_desktop_build.py."""
    path = dist_dir / name
    if not path.is_file():
        raise PublishError(
            f"{path} missing — no build record vouches for this desktop "
            "artifact, so this publisher cannot tell whether the bytes in "
            "dist/ were built by THIS train (the deploy receipt deliberately "
            "does not cover the opt-in desktop builds). Re-run the owning "
            "build (`make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` / `make "
            "dist-desktop-macos-arm64`) so the record is written next to the "
            "artifact"
        )
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise PublishError(f"{path} is not readable JSON: {error}") from error
    if not isinstance(record, dict) or not record.get("artifacts"):
        raise PublishError(f"{path} has no artifact inventory — rebuild")
    return record


def check_desktop_build_record(
    dist_dir: Path,
    record_name: str,
    family: str,
    project_version: str,
    names: list[str],
) -> dict:
    """A receipt-exempt desktop artifact must be covered by a build record of
    THIS train: same project version, same artifact set, same bytes."""
    record = load_desktop_build_record(dist_dir, record_name)
    if record.get("family") != family:
        raise PublishError(
            f"{record_name} records family {record.get('family')!r}, expected "
            f"{family!r} — rebuild"
        )
    if record.get("project_version") != project_version:
        raise PublishError(
            f"{record_name} was written for PROJECT {record.get('project_version')!r} "
            f"but this train is {project_version!r} — a leftover from another "
            "train. Re-run the owning build (`make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` / "
            "`make dist-desktop-macos-arm64`)"
        )
    recorded = {
        entry.get("name"): entry.get("sha256")
        for entry in record["artifacts"]
        if isinstance(entry, dict)
    }
    # Set equality, both directions: an artifact the record does not list was
    # not produced by this build, and a recorded artifact missing from dist/
    # means dist/ was pruned or rebuilt after the record was written. Either
    # way the desktop payload no longer matches what this train built.
    for name in names:
        digest = recorded.get(name)
        if digest is None:
            raise PublishError(
                f"{record_name} does not list {name} — dist/ holds a desktop "
                "artifact this build did not produce. Re-run the owning build "
                "(`make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` / `make "
                "dist-desktop-macos-arm64`)"
            )
        actual = sha256_file(dist_dir / name)
        if actual != digest:
            raise PublishError(
                f"{name} drifted from its build record "
                f"(record {str(digest)[:12]}…, local {actual[:12]}…) — the "
                "bytes in dist/ are not what this train built. Re-run the "
                "owning build (`make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` / `make "
                "dist-desktop-macos-arm64`)"
            )
    unlisted = sorted(set(recorded) - set(names))
    if unlisted:
        raise PublishError(
            f"{record_name} lists artifacts that are no longer in dist/: "
            f"{', '.join(unlisted)} — dist/ was pruned or rebuilt after this "
            "build. Re-run the owning build (`make dist-desktop-linux-amd64` / `make dist-desktop-linux-arm64` "
            "/ `make dist-desktop-macos-arm64`)"
        )
    return record


def verify_desktop_linux_build_record(
    dist_dir: Path,
    names: list[str],
    project_version: str,
    prod_pubkey_b64: str,
) -> None:
    """Build-record gate behind the trust-root pin check: a prod-pinned ELF
    that was NOT built by this train (an old artifact renamed forward, or one
    touched after the build) must never publish."""
    record = check_desktop_build_record(
        dist_dir, LINUX_BUILD_RECORD, "omtn-desktop-linux", project_version, names
    )
    if record.get("dev_release_key"):
        raise PublishError(
            f"{LINUX_BUILD_RECORD} says this Linux desktop build was made with "
            "OMT_ALLOW_DEV_RELEASE_KEY=1 — its OTA trust root is the shared "
            "test key. Rebuild in a production env (`make "
            "dist-desktop-linux-amd64` with OMTA_RELEASE_PUBKEY_B64 set)"
        )
    if record.get("release_pubkey_b64") != prod_pubkey_b64:
        raise PublishError(
            f"{LINUX_BUILD_RECORD} was built pinned to a different release "
            "key than the one in this shell — the artifact does not belong to "
            "this env's family. Rebuild it in the production env (`make "
            "dist-desktop-linux-amd64`)"
        )
    print(f"  build record: {LINUX_BUILD_RECORD} covers {sorted(names)}")


def verify_desktop_macos_signing(
    dist_dir: Path,
    names: list[str],
    project_version: str,
) -> None:
    """Production-signing evidence for the macOS desktop bundle (P1 review
    leftover): ad-hoc and Developer-ID-only bundles are Gatekeeper-blocked on
    user machines, and nothing else in the deploy path vouches for the signing
    mode. The record is written by the build that signed the bundle."""
    if not names:
        return
    record = check_desktop_build_record(
        dist_dir, MACOS_BUILD_RECORD, "omtn-desktop-macos", project_version, names
    )
    mode = record.get("signing_mode")
    if mode != MACOS_PRODUCTION_SIGNING_MODE or not record.get("notarized"):
        detail = (
            "OMT_MACOS_PEM_PATH is not set — the bundle is AD-HOC and "
            "Gatekeeper blocks it on every other machine"
            if mode == "adhoc"
            else f"signing mode {mode!r} is not a production bundle "
                 "(Developer ID + notarization required)"
        )
        raise PublishError(
            f"{MACOS_BUILD_RECORD} records a non-production macOS signature: "
            f"{detail}. Rebuild with OMT_REQUIRE_PRODUCTION_SIGNING=1 and the "
            "OMT_MACOS_* secrets (`make dist-desktop-macos-arm64`)"
        )
    print(f"  build record: {MACOS_BUILD_RECORD} signed {mode}")


def _find_apksigner() -> str | None:
    candidates: list[Path] = []
    for root in (os.environ.get("ANDROID_HOME"), os.environ.get("ANDROID_SDK_ROOT"), "/opt/android-sdk"):
        if not root:
            continue
        bt = Path(root) / "build-tools"
        if bt.is_dir():
            for child in sorted(bt.iterdir(), reverse=True):
                tool = child / "apksigner"
                if tool.is_file() and os.access(tool, os.X_OK):
                    candidates.append(tool)
    if candidates:
        return str(candidates[0])
    return shutil.which("apksigner")


def _pubkey_byte_forms(pubkey_b64: str) -> list[bytes]:
    forms = [pubkey_b64.encode("utf-8")]
    try:
        raw = base64.b64decode(pubkey_b64, validate=True)
        if len(raw) == 32:
            forms.extend((raw, raw[:16]))
    except Exception:
        pass
    return forms


def _verify_archive_pubkey_pin(
    path: Path, prod_pubkey_b64: str, dev_pubkey_b64: str | None
) -> None:
    prod_forms = _pubkey_byte_forms(prod_pubkey_b64)
    dev_forms = _pubkey_byte_forms(dev_pubkey_b64) if dev_pubkey_b64 and dev_pubkey_b64 != prod_pubkey_b64 else []
    found_prod = False
    found_dev = False
    try:
        with zipfile.ZipFile(path, "r") as zf:
            for info in zf.infolist():
                if info.is_dir():
                    continue
                blob = zf.read(info)
                if any(form in blob for form in prod_forms):
                    found_prod = True
                if dev_forms and any(form in blob for form in dev_forms):
                    found_dev = True
    except (OSError, zipfile.BadZipFile) as error:
        raise PublishError(f"{path.name}: cannot inspect zip archive for release pin: {error}") from error
    if found_dev:
        raise PublishError(
            f"{path.name}: embeds the DEV release pubkey — rebuild in a production env shell"
        )
    if not found_prod:
        raise PublishError(
            f"{path.name}: does not embed the production release pubkey — rebuild in a production env shell"
        )


def _verify_apk_signature_dn(path: Path) -> str:
    apksigner = _find_apksigner()
    if not apksigner:
        raise PublishError(
            "apksigner not found (install Android build-tools or set ANDROID_HOME) — "
            "cannot verify production Android APK signature before publishing"
        )
    proc = subprocess.run(
        [apksigner, "verify", "--print-certs", str(path)],
        capture_output=True, text=True, check=False,
    )
    if proc.returncode != 0:
        raise PublishError(
            f"{path.name}: apksigner verification failed: {(proc.stdout + proc.stderr).strip()[:400]}"
        )
    return proc.stdout


def verify_mobile_android_signing(
    dist_dir: Path,
    names: list[str],
    project_version: str,
    prod_pubkey_b64: str,
    dev_pubkey_b64: str | None,
) -> None:
    """Fail-closed production signing gate for omtn-android APKs: rejects
    Android Debug certificates and dev OTA release pins."""
    if not names:
        return
    for name in sorted(names):
        path = dist_dir / name
        certs_out = _verify_apk_signature_dn(path)
        if re.search(r"CN\s*=\s*Android Debug\b", certs_out, re.I):
            raise PublishError(
                f"refusing to publish {name}: signed with Android Debug certificate — "
                "rebuild dist-mobile with the production release keystore"
            )
        _verify_archive_pubkey_pin(path, prod_pubkey_b64, dev_pubkey_b64)
        print(f"  mobile android: {name} production-signed & prod-pinned")


def verify_mobile_ios_signing(
    dist_dir: Path,
    names: list[str],
    project_version: str,
    prod_pubkey_b64: str,
    dev_pubkey_b64: str | None,
) -> None:
    """Fail-closed production signing gate for omtn-ios IPAs: requires
    _CodeSignature/CodeResources, a non-development embedded.mobileprovision,
    and the production OTA release pin."""
    if not names:
        return
    for name in sorted(names):
        path = dist_dir / name
        try:
            with zipfile.ZipFile(path, "r") as zf:
                entries = set(zf.namelist())
                sig_entries = [e for e in entries if re.match(r"^Payload/[^/]+\.app/_CodeSignature/CodeResources$", e)]
                prov_entries = [e for e in entries if re.match(r"^Payload/[^/]+\.app/embedded\.mobileprovision$", e)]
                if not sig_entries:
                    raise PublishError(f"refusing to publish {name}: IPA has no _CodeSignature/CodeResources")
                if not prov_entries:
                    raise PublishError(f"refusing to publish {name}: IPA has no embedded.mobileprovision")
                prov_raw = zf.read(prov_entries[0])
                m = re.search(rb"<plist.*</plist>", prov_raw, re.S)
                if not m:
                    raise PublishError(f"refusing to publish {name}: embedded.mobileprovision has no plist")
                prov = plistlib.loads(m.group(0))
                ent = prov.get("Entitlements") or {}
                if ent.get("get-task-allow") is True:
                    raise PublishError(
                        f"refusing to publish {name}: signed with a development provisioning profile "
                        "(get-task-allow=true)"
                    )
        except PublishError:
            raise
        except (OSError, zipfile.BadZipFile, Exception) as error:
            raise PublishError(f"refusing to publish {name}: invalid IPA archive: {error}") from error
        _verify_archive_pubkey_pin(path, prod_pubkey_b64, dev_pubkey_b64)
        print(f"  mobile ios: {name} production-signed & prod-pinned")


def refuse_mobile_artifacts(names) -> None:
    """Reject internal/dev mobile build artifacts (.aab, R8 mapping, dev APKs)
    from ever reaching the public GitHub channel."""
    for name in names:
        if name.startswith(MOBILE_PREFIXES) or MOBILE_FORBIDDEN.search(name):
            raise PublishError(
                f"refusing to publish {name}: internal/dev mobile build artifacts "
                "must never reach the GitHub channel"
            )


def build_plan(
    repo_root: Path,
    dist_dir: Path,
    versions: dict[str, str],
    receipt: dict,
    allow_partial_desktop: bool = False,
) -> dict[str, Path]:
    """Return {asset name: local source path} for the whole train. Bucketing
    to the per-component repos happens in publish() (partition_plan) — the
    plan stays the single integrity surface the receipt cross-checks."""
    receipt_files = receipt["files"]
    plan: dict[str, Path] = {}

    # 1. omts server binary (receipt-covered; uploaded raw so the hash is
    #    checkable without unpacking anything). The arm64 cross build rides
    #    along when present (user ruling 2026-09-27: the train ships BOTH
    #    Linux arches) — receipt-exempt like the desktop Linux legs, with an
    #    ELF-arch assertion instead (it is a publish-channel asset, not part
    #    of this host's deploy payload/receipt).
    server_src = repo_root / "bin" / "omts"
    if not server_src.is_file():
        raise PublishError(f"{server_src} missing — run `make dist-full` first")
    plan[omts_asset_name(versions["PROJECT"])] = server_src
    arm64_name = f"omts-linux-arm64-v{versions['PROJECT']}"
    arm64_src = repo_root / "bin" / arm64_name
    if arm64_src.is_file():
        require_elf_machine(arm64_src, "AArch64", arm64_name)
        plan[arm64_name] = arm64_src
    # Inline-signed server manifests (fail-closed: the channel SHA256SUMS is
    # unsigned transport integrity; these manifests are the trust root
    # self-hosted omts-update.sh verifies against). sign-release writes them
    # beside the binaries in bin/.
    for server_name in (omts_asset_name(versions["PROJECT"]), arm64_name):
        manifest_src = repo_root / "bin" / (server_name + ".manifest.json")
        if server_name == arm64_name and not arm64_src.is_file():
            continue
        if not manifest_src.is_file():
            raise PublishError(
                f"{manifest_src} missing — run `make sign-release` (omts "
                "channel manifests are mandatory since the self-update "
                "trust chain landed)"
            )
        plan[server_name + ".manifest.json"] = manifest_src

    # 2. metainfo.json rides beside the payload the way DEPLOY_META_INPUT
    #    rsyncs it beside the dist payload (deploy_payload.py does not list
    #    it — the deploy path pushes it to the nginx root instead).
    metainfo = dist_dir / "metainfo.json"
    if not metainfo.is_file():
        raise PublishError(f"{metainfo} missing — run `make dist-full` first")
    plan["metainfo.json"] = metainfo

    # 2b. The supervised self-hosted updater ships from the repo tree
    #     (stable names, operator-facing tooling — same trust story as this
    #     publisher's own channel: its signature checks ARE the payload).
    for updater_name in ("omts-update.sh", "omts-update.env.example"):
        updater_src = repo_root / "deploy" / updater_name
        if not updater_src.is_file():
            raise PublishError(f"{updater_src} missing — deploy/{updater_name} is a channel asset")
        plan[updater_name] = updater_src

    # 3. Trust-root gate: only a prod-family dist reaches the public channel.
    prod_pubkey = verify_channel_key(dist_dir)
    dev_pubkey = resolve_dev_pubkey()

    # 4. The desktop matrix must be complete BEFORE anything is uploaded.
    require_desktop_train(dist_dir, versions, allow_partial_desktop)
    # 5. The omta channel manifest must be host-relative (release#3) BEFORE
    #    the inventory derivation reads it: an absolute bundle.url (the
    #    pre-4.2.10 host-baked shape) would otherwise fail confusingly as a
    #    missing dist file named after the URL.
    load_channel_manifest(dist_dir, versions)
    # 5b. dist/ inventory from the signed catalogs (including production
    #     omtn-android APK and omtn-ios IPA, excluding internal/dev mobile files).
    payload = derive_payload(repo_root, dist_dir)
    for name in payload:
        if name.startswith(MOBILE_PREFIXES) or MOBILE_FORBIDDEN.search(name):
            raise PublishError(
                f"refusing to publish {name}: internal/dev mobile build artifacts "
                "must never reach the GitHub channel"
            )
        plan[name] = dist_dir / name

    # 6b. The stable name and the version-stamped manifest already carry
    #     exactly the bytes verified above — the plan keeps them as dist has
    #     them.
    version_manifest_asset = f"omta-v{versions['WEB_ASSETS']}.manifest.json"
    for name in (*CHANNEL_MANIFEST_ASSETS, version_manifest_asset):
        if name not in plan:
            raise PublishError(
                f"dist/ has no {name} — the signed omta channel pair is "
                "incomplete; run `make dist-full`"
            )
    print(
        f"  plan: {', '.join((*CHANNEL_MANIFEST_ASSETS, version_manifest_asset))} "
        "serve the host-relative body (bundle.url = bare filename)"
    )

    # 7. Opt-in desktop Linux builds of the current train (receipt-exempt).
    linux_files = desktop_linux_files(dist_dir, versions["PROJECT"])
    for name in linux_files:
        print(f"  plan: including receipt-exempt opt-in artifact {name}")
        plan[name] = dist_dir / name
    # 7b. Mobile red line on the complete plan, BEFORE the pin check below —
    #     publish() re-runs it over the staged list (which also carries the
    #     receipt copy and the sums file).
    refuse_mobile_artifacts(sorted(plan))
    # 7c. Nothing else vouches for those ELFs, so they prove their own prod
    #     trust root here (see verify_desktop_linux_pins) AND their build: a
    #     prod-pinned ELF from another train must not publish either. A
    #     deliberate partial publish (no Linux build at all) needs no record —
    #     there is nothing to vouch for.
    if linux_files:
        verify_desktop_linux_pins(dist_dir, linux_files, prod_pubkey, dev_pubkey)
        verify_desktop_linux_build_record(
            dist_dir, linux_files, versions["PROJECT"], prod_pubkey
        )

    # 7d. Same evidence rule for the macOS bundle, on the signing axis: the
    #     public channel only carries a Developer ID + notarized bundle.
    verify_desktop_macos_signing(
        dist_dir,
        [n for n in plan if n.startswith("omtn-desktop-macos-")],
        versions["PROJECT"],
    )
    # 7e. Fail-closed production signing & release-key pin checks for mobile
    #     APK and IPA artifacts.
    verify_mobile_android_signing(
        dist_dir,
        [n for n in plan if n.startswith("omtn-android-") and n.endswith(".apk")],
        versions["PROJECT"],
        prod_pubkey,
        dev_pubkey,
    )
    verify_mobile_ios_signing(
        dist_dir,
        [n for n in plan if n.startswith("omtn-ios-") and n.endswith(".ipa")],
        versions["PROJECT"],
        prod_pubkey,
        dev_pubkey,
    )

    # 7z. The omts server manifests must carry a PROD-family signature over
    #     their own sha256 field (self-update trust root — a dev-signed or
    #     stale manifest must never reach the public channel).
    for name in (
        omts_asset_name(versions["PROJECT"]),
        f"omts-linux-arm64-v{versions['PROJECT']}",
    ):
        manifest_name = name + ".manifest.json"
        source = plan.get(manifest_name)
        if source is None:
            continue
        verify_omts_manifest(
            source, plan[name], prod_pubkey, dev_pubkey, versions["PROJECT"]
        )

    # 8. Receipt-exempt families are verified in their own way (tag-pinned
    #    channel manifests against the bundle bytes, opt-in desktop Linux
    #    hashed locally); every other asset must hash-match what dist-full
    #    recorded, so this channel cannot diverge from the payload the deploy
    #    path verified.
    for name, source in sorted(plan.items()):
        if name.startswith(RECEIPT_EXEMPT_PREFIXES):
            continue
        if name in CHANNEL_MANIFEST_ASSETS or name == version_manifest_asset:
            continue
        # omts server manifests: their signature IS the vouching (verified
        # below against the prod pubkey); the receipt records payload files,
        # and these live in bin/, not the deploy payload.
        if name == omts_asset_name(versions["PROJECT"]) + ".manifest.json":
            continue
        if name == f"omts-linux-arm64-v{versions['PROJECT']}.manifest.json":
            continue
        # Operator tooling from the repo tree, stable names — no receipt
        # coverage by design (see BUCKET_EXACT_NAMES).
        if name in ("omts-update.sh", "omts-update.env.example"):
            continue
        relative = receipt_relative(name, versions["PROJECT"])
        recorded = receipt_files.get(relative)
        if recorded is None:
            raise PublishError(
                f"{relative} is not covered by the deploy receipt — register it "
                "in deploy_payload.py/deploy-receipt.py before publishing it"
            )
        actual = sha256_file(source)
        if actual != recorded:
            raise PublishError(
                f"{relative} drifted from the deploy receipt "
                f"(receipt {recorded[:12]}…, local {actual[:12]}…) — "
                "rebuild with make dist-full"
            )

    return plan


def build_sums(staged_names: list[str], staged_bytes: dict[str, bytes]) -> str:
    """`sha256sum -c` compatible listing of every uploaded asset (never the
    sums file itself), covering the receipt copy and the receipt-exempt
    families the same way."""
    return "".join(
        f"{staged_bytes[name]}  {name}\n"
        for name in sorted(staged_names) if name != SUMS_NAME
    )


# --- Bilingual release notes (D2, AGENTS.md rule 2026-09-20) ---------------
# Notes are BUILD PRODUCTS: `make dist-notes` (inside dist-full/dist-server)
# writes dist/notes/<bucket>.md — Chinese changelog auto-drafted from the
# version constants' bump notes, English filled in by the operator. The
# 4.2.12 train shipped English-only bodies and patched the Chinese half in
# by hand after the fact; this gate refuses that path.
NOTES_SUBDIR = "notes"
NOTES_PLACEHOLDER_RE = re.compile(r"<!-- FILL[^>]*-->")


def _changelog_block(section_body: str, sub_title: str) -> str:
    sub = re.search(
        rf"^### {sub_title}[ \t]*$(.*?)(?=^###|^## |\Z)", section_body, re.M | re.S
    )
    if not sub:
        return ""
    return NOTES_PLACEHOLDER_RE.sub("", sub.group(1)).strip()


def validate_bilingual_notes(bucket: str, body: str) -> None:
    """Refuse a note without a non-empty bilingual changelog. The mechanical
    info (versions, URLs, siblings) does not count — only the ``### Changes``
    / ``### 变更`` sub-blocks do, and any surviving ``<!-- FILL`` marker is
    an automatic refusal."""
    if NOTES_PLACEHOLDER_RE.search(body):
        raise PublishError(
            f"{bucket}: dist/notes/{bucket}.md still carries a <!-- FILL --> "
            "placeholder — replace it with the real (bilingual) changelog "
            "before publishing"
        )
    for title, sub in (("## English", "Changes"), ("## 中文", "变更")):
        section = re.search(
            rf"^{re.escape(title)}[ \t]*$(.*?)(?=^## |\Z)", body, re.M | re.S
        )
        if section is None:
            raise PublishError(
                f"{bucket}: dist/notes/{bucket}.md has no {title} section — the "
                "release note must be fully bilingual (AGENTS.md, 2026-09-20)"
            )
        if not _changelog_block(section.group(1), sub):
            raise PublishError(
                f"{bucket}: the {title} changelog (### {sub}) is empty — fill "
                f"dist/notes/{bucket}.md and re-run"
            )


def load_release_notes(bucket: str, dist_dir: Path) -> str:
    path = dist_dir / NOTES_SUBDIR / f"{bucket}.md"
    if not path.is_file():
        raise PublishError(
            f"{path} not found — run `make dist-full` (it generates "
            "dist/notes/<bucket>.md via dist-notes) and fill in the English "
            "changelog before publishing"
        )
    body = path.read_text(encoding="utf-8")
    validate_bilingual_notes(bucket, body)
    return body


def redact(text) -> str:
    """Defence in depth: never let a token-shaped value reach a log."""
    text = str(text)
    for name in ("GITHUB_TOKEN", "GH_TOKEN"):
        secret = os.environ.get(name, "").strip()
        if secret:
            text = text.replace(secret, "***")
    return text


def gh_env(token: str) -> dict[str, str]:
    """Environment for the gh child process: the checked token is the only
    credential it can see, and github.com the only host it can reach."""
    env = dict(os.environ)
    for name in ("GH_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "GH_HOST", "GH_REPO"):
        env.pop(name, None)
    env["GITHUB_TOKEN"] = token
    return env


def check_github_env() -> str:
    """Resolve the token and fail closed on ambiguous credentials/hosts."""
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    alt = os.environ.get("GH_TOKEN", "").strip()
    if alt and token and alt != token:
        raise PublishError(
            "both GITHUB_TOKEN and GH_TOKEN are set to different values — set "
            "only GITHUB_TOKEN so the credential that reaches gh is the one "
            "this script audits"
        )
    token = token or alt
    if not token:
        raise PublishError(
            "GITHUB_TOKEN is required in the environment; it is read by the "
            "gh CLI only and is never logged"
        )
    host = os.environ.get("GH_HOST", "").strip()
    if host and host != GITHUB_HOST:
        raise PublishError(
            f"GH_HOST={host!r} would send this publish to another host — the "
            f"public channel lives on {GITHUB_HOST}"
        )
    return token


def run_gh(args: list[str], token: str) -> subprocess.CompletedProcess:
    """Single gh entrypoint for text output: the token travels via the
    (scrubbed) environment only and is never part of argv, a URL, or an error
    message."""
    return subprocess.run(
        ["gh", *args], capture_output=True, text=True, check=False,
        env=gh_env(token),
    )


def run_gh_bytes(args: list[str], token: str) -> subprocess.CompletedProcess:
    """Same seam for binary output (asset re-downloads): hashing
    text-decoded bytes would compare the wrong thing."""
    return subprocess.run(
        ["gh", *args], capture_output=True, check=False, env=gh_env(token),
    )


def fetch_releases(repo: str, token: str) -> list[dict]:
    """Full authenticated release list for a repo: drafts are invisible to the
    per-tag endpoint, and any failure here (auth, network, rate limit) must
    abort rather than look like "release absent"."""
    result = run_gh(["api", "--paginate", f"repos/{repo}/releases"], token)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise PublishError(f"gh api repos/{repo}/releases failed: {redact(detail)}")
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise PublishError(f"unexpected gh api output: {error}") from error


def find_release(repo: str, tag: str, token: str) -> dict | None:
    for release in fetch_releases(repo, token):
        if release.get("tag_name") == tag:
            return release
    return None


def collect_leftover_drafts(token: str) -> list[tuple[str, str]]:
    """Every draft release still standing in ANY component repo — not only
    the buckets this run touched."""
    drafts: list[tuple[str, str]] = []
    for repo in sorted(component_repo(bucket) for bucket in COMPONENT_REPOS):
        drafts += [
            (repo, release.get("tag_name"))
            for release in fetch_releases(repo, token)
            if release.get("draft")
        ]
    return drafts


def assert_no_leftover_drafts(token: str) -> None:
    """Success gate: exit 0 is impossible while ANY component repo still holds
    a draft. A draft is this pipeline's own staging state: while one exists,
    releases/latest keeps serving the previous train, so the channel silently
    lags (2026-09-19: a fail-fast run salvaged bucket-by-bucket with --only
    left v3.72.31 draft for a day — exactly the hole this gate closes)."""
    leftovers = collect_leftover_drafts(token)
    if not leftovers:
        return
    lines = "\n".join(f"  {repo} {tag}" for repo, tag in leftovers)
    raise PublishError(
        "publish succeeded for this run's buckets, but draft release(s) are "
        "still standing — drafts are invisible to releases/latest/download, "
        f"so those channels keep serving the previous train:\n{lines}\n"
        "Re-run with --only <bucket> to verify + flip a forgotten bucket of "
        "this train, or delete a stray draft (gh release delete <tag> --repo "
        "<repo> --cleanup-tag --yes). If another session is mid-publish right "
        "now, let it finish first.")


def hint_leftover_drafts() -> None:
    """Best-effort companion for the FAILURE path: list what is left in draft
    so a bucket-by-bucket salvage cannot forget one. Never raises — the real
    error has already been reported."""
    try:
        token = check_github_env()
        leftovers = collect_leftover_drafts(token)
    except Exception:  # noqa: BLE001 - a hint must never mask the real error
        return
    if not leftovers:
        return
    lines = "\n  ".join(f"{repo} {tag}" for repo, tag in leftovers)
    print(
        "note: still in draft after this failure (invisible to "
        f"releases/latest):\n  {lines}\n"
        "A re-run of this same dist converges them; if salvaging bucket by "
        "bucket, cross every draft off before calling the train published.",
        file=sys.stderr,
    )


def create_release(repo: str, tag: str, notes: str, token: str) -> None:
    """Created as a DRAFT: nothing is publicly visible until every asset has
    been uploaded and re-verified, so an interrupted run cannot leave a
    half-updated public channel (and `latest` keeps pointing at the previous
    train)."""
    result = run_gh([
        "release", "create", tag,
        "--repo", repo,
        "--draft",
        "--title", tag,
        "--notes", notes,
    ], token)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        hint = ""
        if "empty" in detail.lower():
            hint = (" (the publication repo needs at least one commit before "
                    "a release can be tagged)")
        raise PublishError(f"gh release create {tag} failed: {redact(detail)}{hint}")


def asset_state(asset: dict) -> tuple[int, str]:
    size = asset.get("size")
    digest = (asset.get("digest") or "").strip()
    if digest.startswith("sha256:"):
        digest = digest[len("sha256:"):]
    return (int(size) if isinstance(size, int) else -1), digest


def fetch_asset(repo: str, asset: dict, token: str) -> bytes:
    """Download an asset's bytes through the octet-stream media type."""
    result = run_gh_bytes([
        "api", f"repos/{repo}/releases/assets/{asset.get('id')}",
        "-H", "Accept: application/octet-stream",
    ], token)
    if result.returncode != 0:
        detail = (result.stderr or b"").decode(errors="replace").strip()
        raise PublishError(
            f"could not re-download asset {asset.get('name')}: {redact(detail)}"
        )
    return result.stdout


def resolve_remote_digest(
    repo: str, asset: dict, name: str, local: bytes, token: str
) -> tuple[int, str]:
    """(remote size, remote sha256). Size is ALWAYS compared by the callers;
    a missing `digest` field (the API schema allows null) is resolved by
    re-downloading the bytes — a size match alone proves nothing."""
    remote_size, digest = asset_state(asset)
    if not digest:
        digest = sha256_bytes(fetch_asset(repo, asset, token))
    return remote_size, digest


def reconcile_assets(
    repo: str,
    release: dict,
    staged: dict[str, bytes],
    token: str,
    order: list[str],
) -> list[str]:
    """Decide what to upload: missing assets are queued, byte-identical ones
    are skipped, and any asset whose remote digest/size differs REFUSES the
    run — a published asset is never replaced in place (a failed replacement
    would leave the channel with nothing)."""
    existing = {
        asset.get("name", ""): asset for asset in release.get("assets") or []
    }
    pending: list[str] = []
    for name in order:
        asset = existing.get(name)
        if asset is None:
            pending.append(name)
            continue
        local_digest = sha256_bytes(staged[name])
        seen_size, seen_digest = resolve_remote_digest(
            repo, asset, name, staged[name], token)
        mismatch = None
        if seen_size != len(staged[name]):
            mismatch = f"remote size {seen_size} != local {len(staged[name])}"
        elif seen_digest != local_digest:
            mismatch = f"remote digest {seen_digest[:12]}… != local {local_digest[:12]}…"
        if mismatch:
            raise PublishError(
                f"asset {name} already exists on the release and differs: "
                f"{mismatch}. Same-version assets are never replaced — delete "
                "it explicitly (gh release delete-asset "
                f"{release.get('tag_name')} {name} --repo {repo}) if it really "
                "must go"
            )
        print(f"  asset {name}: already present, identical, skipping")
    return pending


def audit_published_assets(
    repo: str,
    release: dict,
    staged: dict[str, bytes],
    token: str,
    order: list[str],
    train_scoped: frozenset[str] = frozenset(),
) -> None:
    """Read-only identity check of an ALREADY-PUBLISHED release: every planned
    asset must exist and be byte-identical. Nothing is uploaded, replaced or
    deleted — a public release is only ever backfilled by deleting it and
    re-publishing a fresh draft, never by mutating it in place (a mid-run
    failure would leave ``releases/latest/download`` serving half a train).

    EXCEPTION — ``train_scoped`` assets (the signed catalogs: metainfo, the
    omta channel manifests, SHA256SUMS.txt): their bytes carry TRAIN-level
    fields (generation timestamps, the PROJECT version, the whole-train
    inventory — and the sums file hashes the complete bucket set, catalogs
    included), so a later train whose component version did NOT bump produces
    different bytes while every actual component artifact stays identical.
    For those a divergence is expected and SKIPPED: the published release
    keeps serving its OWN signed catalog, which is exactly what the installed
    base of that component version should keep reading. A MISSING
    train-scoped asset is still a hard error. The skipped sums file is
    additionally re-derived from the REMOTE assets after the pass (codex19:
    accepting arbitrary sums bytes would ship a broken ``sha256sum -c`` to
    every downloader of that release).

    WIDER EXCEPTION — ``release-manifest.json`` (the unified release
    manifest): same train-scoped drift semantics, plus a missing one is
    ACCEPTED too. A component release whose version did not bump keeps the
    manifest of the train that published it, and a release published before
    this pipeline staged manifests has none — either way the current train's
    manifest rides only the buckets this run actually publishes (manifests
    are emitted on full-train runs, never on --only salvage)."""
    existing = {
        asset.get("name", ""): asset for asset in release.get("assets") or []
    }
    missing = []
    sums_missing = False
    for name in order:
        if name in existing:
            continue
        if name == release_manifest.MANIFEST_NAME:
            print(
                f"  asset {name}: absent — this release was published by an "
                "earlier train (or before manifests were staged); the "
                "current train's manifest rides the buckets it publishes")
            continue
        if name == SUMS_NAME:
            # Deferred: an absent per-repo sums is tolerated ONLY when the
            # rest of the release verifies byte-identical (the catalog is
            # unsigned transport integrity; the signed manifests are the
            # trust root). A release missing component assets still refuses.
            sums_missing = True
            continue
        missing.append(name)
    drifted = []
    sums_to_verify = False
    for name in order:
        asset = existing.get(name)
        if asset is None:
            continue
        local_digest = sha256_bytes(staged[name])
        seen_size, seen_digest = resolve_remote_digest(
            repo, asset, name, staged[name], token)
        if seen_size == len(staged[name]) and seen_digest == local_digest:
            print(f"  asset {name}: already present, identical, skipping")
            continue
        if name in train_scoped or name == release_manifest.MANIFEST_NAME:
            if name == SUMS_NAME:
                # Deferred to after the drift verdict: a component artifact
                # drifting is the more important error, and the sums check
                # only means anything once the rest of the release matches.
                sums_to_verify = True
            print(
                f"  asset {name}: train-scoped catalog differs — the "
                "component version is unchanged, so the published release "
                "keeps serving its own signed catalog (every component "
                "artifact is verified individually in this same pass)")
            continue
        if seen_size != len(staged[name]):
            drifted.append(
                f"{name}: remote size {seen_size} != local {len(staged[name])}")
        else:
            drifted.append(
                f"{name}: remote digest {seen_digest[:12]}… != local "
                f"{local_digest[:12]}…")
    if sums_missing and not missing and not drifted:
        # The pre-sums pipeline shape (or a bucket last written by the omta
        # channel tool): adding the file now would MODIFY a published
        # release, which is exactly what this audit exists to prevent. Every
        # component artifact above was re-verified identical, so leave the
        # absent catalog absent.
        print(
            f"  asset {SUMS_NAME}: absent — this published release carries no "
            "per-repo sums catalog; component artifacts verify identical, so "
            "the catalog stays absent")
    elif sums_missing:
        missing.append(SUMS_NAME)

    if missing or drifted:
        detail = "".join(f"\n  missing: {name}" for name in missing)
        detail += "".join(f"\n  diverging: {item}" for item in drifted)
        raise PublishError(
            f"release {release.get('tag_name')} is already PUBLISHED and does "
            "not match this dist — published releases are never modified by "
            "this pipeline (backfilling one moves "
            "releases/latest/download file by file, and a failure leaves the "
            "public channel half-updated). One version carries ONE payload: "
            "if the published assets are the correct ones, fix this dist to "
            "match them; if THIS dist is the correct payload, bump the "
            "version and publish a new train. Deleting and re-publishing the "
            "same tag is only legitimate byte-for-byte (an interrupted "
            "publish): gh release delete "
            f"{release.get('tag_name')} --repo {repo} --cleanup-tag, then "
            "re-run this publish." + detail
        )
    if sums_to_verify:
        # The train-scoped skip never compares the sums bytes to this dist —
        # so make the skipped file prove ITSELF: a `sha256sum -c` user
        # downloads it against the release it sits on.
        verify_remote_sums(repo, release, token)
        print(f"  asset {SUMS_NAME}: re-derived from the release's own "
              "assets — self-consistent")


def verify_remote_sums(repo: str, release: dict, token: str) -> None:
    """Re-derive the published per-repo SHA256SUMS.txt from the REMOTE assets
    it sits beside and require BYTE equality (codex19/codex20). The
    train-scoped skip in audit_published_assets accepts a diverging sums file
    without comparing bytes — but "keep the published bytes" is only sound
    when those bytes are a TRUE listing: a truncated, corrupt, or
    line-tampered sums breaks `sha256sum -c` for every downloader of that
    release while this pipeline reports all-green. The canonical listing is
    regenerated with the same builder that wrote it (build_sums) and compared
    as a whole: a line-map check would accept duplicate lines (the later
    entry overwrites the earlier wrong one), yet `sha256sum -c` verifies
    every line."""
    assets = {asset.get("name", ""): asset for asset in release.get("assets") or []}
    sums_asset = assets.get(SUMS_NAME)
    if sums_asset is None:
        return  # the missing-branch of the audit already reports this
    names = sorted(set(assets) - {SUMS_NAME, release_manifest.MANIFEST_NAME})
    digests: dict[str, str] = {}
    for name in names:
        _seen_size, digest = resolve_remote_digest(
            repo, assets[name], name, b"", token)
        digests[name] = digest
    canonical = build_sums(names, digests).encode("utf-8")
    if fetch_asset(repo, sums_asset, token) != canonical:
        raise PublishError(
            f"published {SUMS_NAME} on {repo} {release.get('tag_name')} is "
            "not the listing its own assets hash to — the file every "
            "`sha256sum -c` user downloads is corrupt"
        )


def upload_assets(
    repo: str, tag: str, uploads: list[tuple[str, Path]], token: str
) -> None:
    result = run_gh([
        "release", "upload", tag,
        "--repo", repo,
        *[str(path) for _, path in uploads],
    ], token)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise PublishError(
            f"gh release upload {tag} failed: {redact(detail)}\n"
            "NOTE: an asset upload that dies mid-flight can leave an EMPTY "
            "starter/placeholder asset behind (0 bytes, named after the "
            "file). The next run refuses it as a diverging asset, so delete "
            "it by hand before re-running, e.g. gh release delete-asset "
            f"{tag} <name> --repo {repo}"
        )


def verify_release(
    repo: str, tag: str, staged: dict[str, bytes], token: str
) -> dict:
    """Re-fetch the release and confirm every planned asset is really there
    with the bytes we meant to ship, BEFORE the draft goes public."""
    release = find_release(repo, tag, token)
    if release is None:
        raise PublishError(f"release {tag} vanished during publish")
    existing = {
        asset.get("name", ""): asset for asset in release.get("assets") or []
    }
    missing = [name for name in staged if name not in existing]
    if missing:
        raise PublishError(f"assets missing after upload: {sorted(missing)}")
    for name in sorted(staged):
        local_digest = sha256_bytes(staged[name])
        seen_size, seen_digest = resolve_remote_digest(
            repo, existing[name], name, staged[name], token)
        if seen_size != len(staged[name]):
            raise PublishError(
                f"asset {name} uploaded with a different size "
                f"({seen_size} != {len(staged[name])})"
            )
        if seen_digest != local_digest:
            raise PublishError(
                f"asset {name} uploaded with a different digest "
                f"({seen_digest[:12]}… != {local_digest[:12]}…)"
            )
    return release


def publish_draft(repo: str, tag: str, token: str) -> None:
    """The single edit that makes the train public."""
    result = run_gh([
        "release", "edit", tag, "--repo", repo, "--draft=false",
    ], token)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise PublishError(
            f"gh release edit {tag} --draft=false failed: {redact(detail)}"
        )


def refuse_unlisted_assets(release: dict, staged: dict[str, bytes], repo: str) -> None:
    existing = sorted(asset.get("name", "") for asset in release.get("assets") or [])
    unlisted = [
        name for name in existing
        # release-manifest.json rides every FULL-train publish; an --only /
        # salvage run does not stage one, and the manifest already on the
        # release belongs to the train that published it — leave it alone.
        if name not in staged and name != release_manifest.MANIFEST_NAME
    ]
    if unlisted:
        raise PublishError(
            "release already holds assets outside the publish plan: "
            f"{unlisted}. A leftover this pipeline does not control could be a "
            "mobile artifact and it is STILL on the public release; remove it "
            "explicitly, e.g. gh release delete-asset "
            f"{release.get('tag_name')} <name> --repo {repo}, then re-run"
        )


class MissingToken(PublishError):
    """A configuration problem, not a failed publish: exits 2."""


def partition_plan(plan: dict[str, Path]) -> dict[str, dict[str, Path]]:
    """Split the train plan into per-component buckets. Every plan entry must
    land in exactly one bucket (bucket_of fails closed otherwise)."""
    buckets: dict[str, dict[str, Path]] = {}
    for name, source in plan.items():
        buckets.setdefault(bucket_of(name), {})[name] = source
        for extra_bucket in EXTRA_BUCKET_ASSETS.get(name, ()):
            buckets.setdefault(extra_bucket, {})[name] = source
    return buckets


# Assets that ALSO ride a second component's bucket. The signed catalog
# (metainfo.json) primarily anchors release-omtc (omtc's own channel entry
# point), but since 2026-09-20 it also ships in release-omtn on EVERY train:
# the omtn update check's default catalog URL points there, and release-omtc
# only publishes when omtc itself changes — its catalog went stale on
# omtc-less trains and installed shells reported "up to date" forever.
EXTRA_BUCKET_ASSETS: dict[str, tuple[str, ...]] = {
    "metainfo.json": ("omtn",),
}


def verify_omts_manifest(
    path: Path, binary: Path, prod_pubkey: str, dev_pubkey: str, project_version: str
) -> None:
    """Positive gate for the omts server manifests (self-update trust root):
    canonical-JSON Ed25519 signature must verify against the PROD pubkey
    (never the dev one) and the recorded sha256 must match the binary that
    rides the same channel. Mirrors scripts/release/sign-manifest.sh and
    omt_common::canonical_json."""

    data = json.loads(path.read_text(encoding="utf-8"))
    if data.get("version") != project_version:
        raise PublishError(
            f"{path.name}: manifest version {data.get('version')!r} != train "
            f"{project_version!r} — stale manifest, re-run make sign-release"
        )
    recorded = data.get("sha256", "")
    actual = sha256_file(binary)
    if recorded != actual:
        raise PublishError(
            f"{path.name}: manifest sha256 {recorded[:12]}… != binary "
            f"{actual[:12]}… — the manifest is stale (binary rebuilt after "
            "signing?); re-run make sign-release"
        )
    signature = data.get("signature", "")
    canonical = json.dumps(
        {k: v for k, v in data.items() if k != "signature"},
        separators=(",", ":"),
        sort_keys=True,
        ensure_ascii=False,
    ).encode("utf-8")
    raw_pub = base64.b64decode(prod_pubkey, validate=True)
    # Raw 32-byte Ed25519 key -> DER SPKI (fixed 12-byte header).
    dev_raw = base64.b64decode(dev_pubkey, validate=True)
    with tempfile.TemporaryDirectory(prefix="omts-manifest-verify-") as td:
        tdp = Path(td)
        (tdp / "canon").write_bytes(canonical)
        (tdp / "sig").write_bytes(base64.b64decode(signature, validate=True))
        for label, key_bytes in (("prod", raw_pub), ("dev", dev_raw)):
            spki_bytes = bytes.fromhex(
                "302a300506032b6570032100"
            ) + key_bytes
            (tdp / "try.pem").write_bytes(spki_bytes)
            proc = subprocess.run(
                [
                    "openssl", "pkeyutl", "-verify", "-pubin", "-inkey",
                    str(tdp / "try.pem"), "-rawin", "-in", str(tdp / "canon"),
                    "-sigfile", str(tdp / "sig"),
                ],
                capture_output=True, text=True,
            )
            if proc.returncode == 0:
                if label == "dev":
                    raise PublishError(
                        f"{path.name}: signature verifies against the DEV "
                        "release key — refusing to publish"
                    )
                break
        else:
            raise PublishError(
                f"{path.name}: signature verifies against neither the prod "
                "nor the dev release pubkey — re-run make sign-release"
            )
    print(f"  pin: {path.name} signature verified (prod release key)")


def stage_bucket(
    bucket: str,
    assets: dict[str, Path],
    tmp: Path,
    repo_root: Path,
    versions: dict[str, str],
) -> tuple[dict[str, Path], dict[str, bytes]]:
    """Per-repo staging. gh names an asset after the file's basename, so any
    asset whose name differs from its source basename is staged under the
    asset name — bin/omts would otherwise publish as an asset literally
    called "omts". Staged copies live outside dist/: a file stamped
    v<VERSION> dropped into dist/ would trip deploy_payload's
    unregistered-file pin on the next validate-deploy-prebuilt. The omts
    bucket carries the deploy receipt; every bucket gets its OWN
    SHA256SUMS.txt covering its complete asset set (written last, from the
    hashes of everything else)."""
    bdir = tmp / bucket
    bdir.mkdir()
    files: dict[str, Path] = {}
    for name, source in assets.items():
        if source.name == name:
            files[name] = source
        else:
            files[name] = bdir / name
            shutil.copyfile(source, files[name])
    if bucket == "omts":
        receipt_name = receipt_asset_name(versions["PROJECT"])
        files[receipt_name] = bdir / receipt_name
        files[receipt_name].write_bytes((repo_root / RECEIPT_PATH).read_bytes())
    content = {name: path.read_bytes() for name, path in files.items()}
    files[SUMS_NAME] = bdir / SUMS_NAME
    files[SUMS_NAME].write_text(
        build_sums(sorted(content), {
            name: sha256_bytes(data) for name, data in content.items()
        }),
        encoding="utf-8",
    )
    content[SUMS_NAME] = files[SUMS_NAME].read_bytes()
    return files, content


def publish(
    repo_root: Path,
    dist_dir: Path,
    dry_run: bool = False,
    allow_partial_desktop: bool = False,
    only: str | None = None,
) -> dict[str, dict[str, Path]]:
    """Publish every component bucket to its own repo. Phase 1 brings EVERY
    bucket to a fully uploaded + verified draft (or verifies an
    already-published one read-only); phase 2 flips the drafts public.

    Consistency story: EACH repo is only ever flipped by one verified edit,
    and a run interrupted in phase 1 leaves every channel on its previous
    version. Phase 2 flips four repos in sequence — a failure there leaves a
    TRANSIENT cross-repo mix (some components on the new version, some on
    the previous one); the versions are independent by design, and re-running
    this same dist converges the rest (published buckets verify read-only,
    remaining drafts publish). Only exception: an upload killed mid-flight
    can leave an empty starter asset that must be deleted by hand first (the
    error says exactly what to run)."""
    try:
        token = "" if dry_run else check_github_env()
    except PublishError as error:
        raise MissingToken(str(error)) from error
    versions = read_versions(repo_root)
    receipt = load_receipt(repo_root, versions)
    plan = build_plan(
        repo_root, dist_dir, versions, receipt,
        allow_partial_desktop=allow_partial_desktop,
    )
    buckets = partition_plan(plan)
    if only is not None:
        if only not in buckets:
            raise PublishError(
                f"--only {only}: the plan has no assets bucketed to {only!r} "
                f"(plan buckets: {sorted(buckets)})"
            )
        buckets = {only: buckets[only]}

    # Bilingual notes gate, BEFORE any network write (and in --dry-run too):
    # a bucket without a valid dist/notes/<bucket>.md cannot publish.
    notes_bodies = {bucket: load_release_notes(bucket, dist_dir) for bucket in sorted(buckets)}

    with tempfile.TemporaryDirectory(prefix="omt-gh-release-") as tmpstr:
        tmp = Path(tmpstr)
        bucket_files: dict[str, dict[str, Path]] = {}
        staged: dict[str, dict[str, bytes]] = {}
        for bucket in sorted(buckets):
            bucket_files[bucket], staged[bucket] = stage_bucket(
                bucket, buckets[bucket], tmp, repo_root, versions)

        # Unified release manifest (gitea #1 D): one signed list of the
        # whole train — versions, per-repo tags + source commits, receipt
        # digest, every asset's sha256 and the repo(s) it rides. Same bytes
        # in every bucket of a FULL publish (an --only salvage run skips
        # it: a manifest describing unpublished buckets would be a lie).
        # Deterministic content (no timestamps): a re-run against a
        # published release verifies byte-identical like any other asset.
        # Staged BEFORE the ordered lists are derived so it uploads with
        # the bucket; a dry run previews without signing.
        if len(buckets) == len(COMPONENT_REPOS):
            if dry_run:
                # Preview with the UNSIGNED body: the plan (and its per-bucket
                # counts) must match a real run's shape without needing the
                # signing key in a dry-run shell. The pubkey env is always
                # required here (verify_channel_key above enforces it on
                # every path, dry run included) — the body records it.
                preview = release_manifest.build_manifest_body(
                    staged, versions, repo_root, FULL_COMPONENT_REPOS,
                    COMPONENT_VERSION_KEY,
                    receipt_asset_name(versions["PROJECT"]),
                )
                preview_bytes = release_manifest._canonical(preview) + b"\n"
                for bucket in staged:
                    staged[bucket][release_manifest.MANIFEST_NAME] = preview_bytes
                    bucket_files[bucket][release_manifest.MANIFEST_NAME] = (
                        tmp / bucket / release_manifest.MANIFEST_NAME)
                    (tmp / bucket / release_manifest.MANIFEST_NAME).write_bytes(preview_bytes)
                print(
                    "publish-github-release: release-manifest.json staged "
                    "in all buckets (dry run: UNSIGNED preview)"
                )
            else:
                signing_key = os.environ.get("OMT_RELEASE_KEY_PATH", "")
                if not signing_key:
                    raise PublishError(
                        "OMT_RELEASE_KEY_PATH is unset — the unified release "
                        "manifest is signed with the train key; run inside a "
                        "loaded env shell"
                    )
                manifest_bytes = release_manifest.build_release_manifest(
                    staged, versions, repo_root, Path(signing_key),
                    FULL_COMPONENT_REPOS, COMPONENT_VERSION_KEY,
                    receipt_asset_name(versions["PROJECT"]),
                )
                for bucket in staged:
                    staged[bucket][release_manifest.MANIFEST_NAME] = manifest_bytes
                    manifest_path = tmp / bucket / release_manifest.MANIFEST_NAME
                    manifest_path.write_bytes(manifest_bytes)
                    bucket_files[bucket][release_manifest.MANIFEST_NAME] = manifest_path
                print(
                    "publish-github-release: unified release manifest staged in "
                    f"all {len(staged)} buckets ({len(manifest_bytes)} bytes, signed)"
                )


        plans: dict[str, dict] = {}
        for bucket in sorted(buckets):
            content = staged[bucket]
            # Red line, re-checked on each bucket's FINAL upload list: no
            # mobile artifact may reach a public channel, whatever derived
            # name it picked up.
            refuse_mobile_artifacts(sorted(content))
            ordered = [
                name for name in sorted(content) if name not in UPLOAD_ORDER_LAST
            ]
            ordered += [name for name in UPLOAD_ORDER_LAST if name in content]
            repo = component_repo(bucket)
            tag = f"v{versions[COMPONENT_VERSION_KEY[bucket]]}"
            plans[bucket] = {"repo": repo, "tag": tag, "ordered": ordered}
            print(
                f"publish-github-release: {len(ordered)} assets for {repo} "
                f"tag {tag}"
            )
            for name in ordered:
                print(f"  {name}")

        if dry_run:
            print("publish-github-release: dry run, nothing uploaded")
            return buckets

        # Phase 1: every bucket to a verified draft (or a verified, untouched
        # published release).
        drafts: list[tuple[str, str]] = []
        for bucket in sorted(plans):
            repo = plans[bucket]["repo"]
            tag = plans[bucket]["tag"]
            content = staged[bucket]
            ordered = plans[bucket]["ordered"]
            release = find_release(repo, tag, token)
            if release is None:
                create_release(repo, tag, notes_bodies[bucket], token)
                print(f"{repo} {tag}: created as draft")
                was_draft = True
                pending = list(ordered)
            elif release.get("draft"):
                refuse_unlisted_assets(release, content, repo)
                print(f"{repo} {tag}: exists (draft, id {release.get('id')}), "
                      "reconciling assets")
                was_draft = True
                pending = reconcile_assets(
                    repo, release, content, token, ordered)
                # The notes file is the source of truth for the final body:
                # a draft created from an earlier run syncs to whatever the
                # operator finalized since (drafts are writable; a PUBLISHED
                # release is read-only and never edited).
                if (release.get("body") or "") != notes_bodies[bucket]:
                    run_gh(
                        ["release", "edit", tag, "--repo", repo,
                         "--notes", notes_bodies[bucket]],
                        token)
                    print(f"{repo} {tag}: draft body synced to dist/notes/{bucket}.md")
            else:
                # PUBLISHED: read-only. Verify everything, change nothing.
                refuse_unlisted_assets(release, content, repo)
                audit_published_assets(
                    repo, release, content, token, ordered,
                    train_scoped=frozenset(train_scoped_assets(versions)))
                print(f"{repo} {tag}: already published "
                      f"(id {release.get('id')}) — all {len(ordered)} assets "
                      "verified (component artifacts byte-identical, "
                      "train-scoped catalogs keep the published bytes), "
                      "nothing written")
                was_draft = False
                pending = []

            if pending:
                # Drafts only: an upload failure here can leave an empty
                # placeholder ("starter") asset for the file that died
                # mid-upload, which the next run would refuse as a diverging
                # asset — delete it before re-running (gh release
                # delete-asset).
                upload_assets(
                    repo, tag,
                    [(name, bucket_files[bucket][name]) for name in pending],
                    token)
                for name in pending:
                    print(f"  {repo} {tag}: asset {name} uploaded")

            if was_draft:
                verify_release(repo, tag, content, token)
                drafts.append((repo, tag))

        # Phase 2: only after EVERY bucket verified, flip them public.
        for repo, tag in drafts:
            publish_draft(repo, tag, token)
            print(f"{repo} {tag}: published (no longer a draft)")

    # Success gate: green exit requires NO draft anywhere — including buckets
    # a --only salvage never touched (see assert_no_leftover_drafts).
    assert_no_leftover_drafts(token)

    for bucket in sorted(plans):
        repo = plans[bucket]["repo"]
        tag = plans[bucket]["tag"]
        host = f"https://github.com/{repo}/releases/download/{tag}"
        stable = [
            name for name in ("metainfo.json", "omta-update.json", SUMS_NAME)
            if name in staged[bucket]
        ]
        print(f"\n{repo} (pinned, stable across republishes):")
        for name in stable:
            print(f"  {host}/{name}")
        print(f"latest alias (moves to the newest train): "
              f"https://github.com/{repo}/releases/latest/download/<file>")
        print(f"release: https://github.com/{repo}/releases/tag/{tag}")
    return buckets


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--only", default=None, choices=sorted(COMPONENT_REPOS),
        help="publish a single component bucket (default: all four)",
    )
    parser.add_argument(
        "--repo-root", default=".", help="release workspace root (default: cwd)"
    )
    parser.add_argument(
        "--dist-dir", default=None,
        help="dist/ directory (default: <repo-root>/dist)",
    )
    parser.add_argument(
        "--dry-run", action="store_true",
        help="print the asset plan without touching GitHub (no token needed)",
    )
    parser.add_argument(
        "--allow-partial-desktop", action="store_true",
        help="publish with the opt-in Linux desktop build missing (the "
             "Windows/macOS desktop entries are still required)",
    )
    args = parser.parse_args(argv)

    repo_root = Path(args.repo_root).resolve()
    dist_dir = (
        Path(args.dist_dir).resolve() if args.dist_dir else repo_root / "dist"
    )
    try:
        publish(
            repo_root, dist_dir,
            dry_run=args.dry_run,
            allow_partial_desktop=args.allow_partial_desktop,
            only=args.only,
        )
    except MissingToken as error:
        print(f"error: {redact(error)}", file=sys.stderr)
        return 2
    except PublishError as error:
        print(f"FAIL: {redact(error)}", file=sys.stderr)
        hint_leftover_drafts()
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

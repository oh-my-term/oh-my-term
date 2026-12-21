#!/usr/bin/env python3
"""Contract tests for scripts/release/publish-github-release.py (gitea#14).

No network call ever happens: the gh layer is a single helper (``run_gh``)
stubbed per test, and the release tree is a temp repo layout with a fixture
version.rs. The publisher resolves ``deploy_payload.py`` relative to the repo
root it is handed (exactly as in production), so the fixture carries its own
copy — the real one would read the real version.rs.

The stub is a small in-memory GitHub: releases are created as drafts, uploads
record real bytes (digest + size, like the REST asset object), and edit calls
flip the draft. That is what lets these tests pin the publication-order
contract — draft → reconcile (skip identical / refuse diverging) → verify →
publish — instead of just asserting which argv was built.
"""
import base64
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import plistlib
import tempfile
import zipfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "publish_github_release", HERE / "publish-github-release.py"
)
pub = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pub)
sys.path.insert(0, str(HERE))
import release_manifest  # noqa: E402

# Train under test: PROJECT 3.86.30 (3.86.29 already consumed), CLIENT /
# WEB_ASSETS differ so the fixture proves the tag uses PROJECT, not CLIENT.
CLIENT = "3.85.12"
PROJECT = "3.86.30"
WEB_ASSETS = "3.86.20"
TAG = f"v{PROJECT}"
VERSION_RS = (
    'pub const PROTOCOL: &str = "3.4.0";\n'
    f'pub const CLIENT: &str = "{CLIENT}";\n'
    f'pub const PROJECT: &str = "{PROJECT}";\n'
    f'pub const WEB_ASSETS: &str = "{WEB_ASSETS}";\n'
    f'pub const HOLDER: &str = "{CLIENT}";\n'
    "pub const OMTN_CONTRACT: u32 = 7;\n"
)

# metainfo binaries inventory of the fixture train: name -> carries a
# per-binary manifest (mirroring build-metainfo.py). The standalone
# launcher is retired (gitea#29) — no launcher family in the inventory.
BINARIES = {
    "omtc-linux-amd64": True,
    "omtc-linux-arm64": True,
    "omtc-windows-amd64": True,
    "omtc-darwin-arm64": True,
    "omtn-desktop-windows-amd64": False,
    "omtn-desktop-macos-arm64": False,
    "omtn-android": False,
    "omtn-ios": False,
}
SUFFIXES = {
    "omtc-linux-amd64": f"-v{CLIENT}.gz",
    "omtc-linux-arm64": f"-v{CLIENT}.gz",
    "omtc-windows-amd64": f"-v{CLIENT}.exe.gz",
    "omtc-darwin-arm64": f"-v{CLIENT}.gz",
    "omtn-desktop-windows-amd64": f"-v{PROJECT}.zip",
    "omtn-desktop-macos-arm64": f"-v{PROJECT}.app.tar.gz",
    "omtn-android": f"-v{PROJECT}.apk",
    "omtn-ios": f"-v{PROJECT}.ipa",
}


def write(path: Path, content: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)


def hash_of(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def canonical_signature(body: dict, pem: bytes) -> str:
    """What sign-manifest.sh does: inline Ed25519 over the canonical JSON body
    without the signature field."""
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    key = serialization.load_pem_private_key(pem, password=None)
    signable = {k: v for k, v in body.items() if k != "signature"}
    canonical = json.dumps(signable, separators=(",", ":"), sort_keys=True,
                           ensure_ascii=False).encode()
    return base64.b64encode(key.sign(canonical)).decode("ascii")


def build_repo(tmp: Path, pem: bytes, prod_pubkey_b64: str) -> Path:
    """A self-contained release workspace: fixture version.rs, a copy of
    deploy_payload.py, bin/omts, and a full dist/ train."""
    root = tmp / "repo"
    (root / "crates" / "omt-common" / "src").mkdir(parents=True)
    (root / "scripts" / "release").mkdir(parents=True)
    (root / "crates" / "omt-common" / "src" / "version.rs").write_text(VERSION_RS)
    shutil.copy(HERE / "deploy_payload.py", root / "scripts" / "release")
    shutil.copy(HERE / "publish-github-release.py", root / "scripts" / "release")
    shutil.copy(HERE / "release_manifest.py", root / "scripts" / "release")
    shutil.copy(HERE / "sign-manifest.sh", root / "scripts" / "release")
    # The unified release manifest records per-repo source commits. Real
    # lock shape: `release` is a TOP-LEVEL key parallel to `sources` (the
    # release repo commit rides the deploy receipt, not the manifest).
    (root / "sources.lock.json").write_text(json.dumps({
        "release": {"commit": "d" * 40},
        "sources": {
            "oh-my-term": {"commit": "a" * 40},
            "omta": {"commit": "b" * 40},
            "omtn": {"commit": "c" * 40},
        }
    }))

    (root / "bin").mkdir()
    write(root / "bin" / "omts", b"omts-elf-bytes")

    # omts channel trust assets (self-update): an inline-signed manifest for
    # the amd64 asset (named for THIS host's arch — omts_asset_name() derives
    # it from platform.machine()) and the operator updater files from deploy/.
    import platform as _platform
    _arch = {"x86_64": "amd64", "amd64": "amd64", "aarch64": "arm64", "arm64": "arm64"}[
        _platform.machine().lower()
    ]
    manifest = {
        "version": PROJECT,
        "sha256": hash_of(root / "bin" / "omts"),
        "signature": canonical_signature(
            {"version": PROJECT, "sha256": hash_of(root / "bin" / "omts")}, pem
        ),
    }
    (root / "bin" / f"omts-linux-{_arch}-v{PROJECT}.manifest.json").write_text(
        json.dumps(manifest)
    )
    (root / "deploy").mkdir()
    write(root / "deploy" / "omts-update.sh", b"#!/usr/bin/env bash" + b"\n" + b"# fixture updater")
    write(root / "deploy" / "omts-update.env.example", b"# fixture sample" + b"\n")

    dist = root / "dist"
    dist.mkdir()
    binaries = {}
    for family, suffix in SUFFIXES.items():
        name = f"{family}{suffix}"
        if family == "omtn-android":
            buf = io.BytesIO()
            with zipfile.ZipFile(buf, "w") as zf:
                zf.writestr("lib/arm64-v8a/libomtn_android.so", b"apk-bin " + prod_pubkey_b64.encode("ascii"))
            write(dist / name, buf.getvalue())
        elif family == "omtn-ios":
            buf = io.BytesIO()
            prov = plistlib.dumps({
                "Name": "omt-prod-appstore",
                "Entitlements": {
                    "application-identifier": "TEAMID.com.ohmyterm.mobile",
                    "get-task-allow": False,
                },
            })
            with zipfile.ZipFile(buf, "w") as zf:
                zf.writestr("Payload/Oh My Term.app/_CodeSignature/CodeResources", b"<plist/>")
                zf.writestr("Payload/Oh My Term.app/embedded.mobileprovision", b"CMS" + prov + b"END")
                zf.writestr("Payload/Oh My Term.app/omtn", b"ios-bin " + prod_pubkey_b64.encode("ascii"))
            write(dist / name, buf.getvalue())
        else:
            write(dist / name, f"payload-of-{name}".encode())
        entry = {
            "sha256": hash_of(dist / name),
            "size": (dist / name).stat().st_size,
            "platform": "x/plat",
            "generated_at": "2026-09-18T00:00:00Z",
            "manifest": "",
        }
        if BINARIES[family]:
            manifest_name = f"{name}.manifest.json"
            write(dist / manifest_name, f'{{"binary":"{name}"}}'.encode())
            entry["manifest"] = manifest_name
        binaries[name] = entry

    omta_bundle = f"omta-v{WEB_ASSETS}.tar.gz"
    write(dist / omta_bundle, b"omta-bundle-bytes")
    # Host-relative channel body (release#3): bundle.url is the bare bundle
    # filename — every consumer resolves it against the manifest's own URL,
    # so one signed body serves GitHub, the Gitee mirror and any self-hosted
    # dist copy byte-identically. `make sign-omta` writes it as the versioned
    # manifest, the stable omta-update.json AND the legacy Gitee alias (a
    # byte-identical copy under the 4.2.6-4.2.9 filename).
    channel_manifest = {
        "artifact": "omta",
        "schema_version": 1,
        "version": WEB_ASSETS,
        "built_at": 1,
        "bundle_format": 1,
        "bundle": {
            "url": omta_bundle,
            "sha256": hash_of(dist / omta_bundle),
            "size": (dist / omta_bundle).stat().st_size,
        },
        "min_omtn_contract": 7,
        "next_pubkey": "A" * 44,
        "next_pubkey_hash": "b" * 64,
    }
    channel_manifest["signature"] = canonical_signature(channel_manifest, pem)
    channel_bytes = json.dumps(channel_manifest).encode()
    write(dist / f"omta-v{WEB_ASSETS}.manifest.json", channel_bytes)
    write(dist / "omta-update.json", channel_bytes)
    write(dist / f"install-v{CLIENT}.sh", b"#!/bin/sh\n")
    write(dist / f"install-v{CLIENT}.sh.sha256", b"deadbeef\n")
    write(dist / "install-v3.sh", b"#!/bin/sh\n")
    write(dist / "install-v3.ps1", b"# ps\n")
    write(dist / "omt-mobile-icon.png", b"png")
    # Opt-in Linux desktop build: receipt-exempt, published by #14. Like the
    # real ELF it stands in for, it carries the prod release pubkey as a
    # 44-char base64 literal (crates/omtn-desktop/src/main.rs
    # BUILTIN_OMTA_PUBKEY_B64) — the publisher byte-searches for it because
    # nothing else vouches for this family. The build record next to it is
    # what pins the bytes to THIS train (record_desktop_build.py).
    linux_elf = dist / f"omtn-desktop-linux-amd64-v{PROJECT}"
    write(linux_elf, b"linux-desktop-elf " + prod_pubkey_b64.encode("ascii") + b" <pin>")
    write(dist / pub.LINUX_BUILD_RECORD, json.dumps({
        "schema_version": 1,
        "family": "omtn-desktop-linux",
        "project_version": PROJECT,
        "built_at": "2026-09-18T00:00:00Z",
        "release_pubkey_b64": prod_pubkey_b64,
        "dev_release_key": False,
        "artifacts": [{"name": linux_elf.name, "sha256": hash_of(linux_elf)}],
    }).encode())
    # The macOS desktop bundle rides the same evidence rule, on the signing
    # axis: signed Developer ID + notarized, by the build that produced it.
    macos_bundle = dist / f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz"
    write(dist / pub.MACOS_BUILD_RECORD, json.dumps({
        "schema_version": 1,
        "family": "omtn-desktop-macos",
        "project_version": PROJECT,
        "built_at": "2026-09-18T00:00:00Z",
        "signing_mode": "developer-id+notarized",
        "notarized": True,
        "artifacts": [{"name": macos_bundle.name, "sha256": hash_of(macos_bundle)}],
    }).encode())
    # Play-upload residue + historical version: must never be uploaded.
    write(dist / f"omtn-android-play-v{PROJECT}.aab", b"aab")
    write(dist / f"omtn-android-v{PROJECT}-mapping.txt", b"mapping")
    write(dist / "omtc-linux-amd64-v3.48.3", b"stale")

    metainfo = {
        "schema_version": 2,
        "project_version": PROJECT,
        "client_version": CLIENT,
        "binaries": binaries,
        "install_sh": f"install-v{CLIENT}.sh",
    }
    metainfo["signature"] = canonical_signature(metainfo, pem)
    (dist / "metainfo.json").write_text(json.dumps(metainfo))
    write_all_notes(root)
    return root


def notes_body(bucket: str, en: str | None = "Fixture train: English changelog body.",
               zh: str | None = "测试列车：中文变更说明。") -> str:
    """A dist/notes/<bucket>.md stand-in that passes the bilingual gate;
    callers pass en=''/zh='' or inject markers to build refusal variants."""
    if en is not None and "<!-- FILL" not in en:
        en_block = f"### Changes\n\n{en}\n"
    else:
        en_block = f"### Changes\n\n{en or ''}\n"
    zh_section = f"## 中文\n\n### 变更\n\n{zh or ''}\n" if zh is not None else ""
    return (
        f"<!-- omt-notes train PROJECT={PROJECT} CLIENT={CLIENT} "
        f"WEB_ASSETS={WEB_ASSETS} -->\n"
        f"fixture blurb for {bucket}.\n\n"
        f"## English\n\n{en_block}"
        f"{zh_section}"
    )


def write_all_notes(root: Path, **overrides) -> None:
    """One valid bilingual note per bucket; ``overrides`` replaces a bucket's
    whole body, and passing ``False`` drops the file entirely."""
    notes = root / "dist" / "notes"
    notes.mkdir(parents=True, exist_ok=True)
    for bucket in ("omts", "omtc", "omta", "omtn"):
        body = overrides.get(bucket, notes_body(bucket))
        if body is False:
            (notes / f"{bucket}.md").unlink(missing_ok=True)
        else:
            (notes / f"{bucket}.md").write_text(body)


def subprocess_payload(root: Path) -> list[str]:
    proc = subprocess.run(
        [sys.executable, str(root / "scripts" / "release" / "deploy_payload.py"),
         str(root / "dist")],
        capture_output=True, text=True, cwd=root, check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"fixture dist rejected by deploy_payload: {proc.stderr}")
    return proc.stdout.split()


def receipt_for(root: Path) -> dict:
    """What dist-full would have recorded: the deploy inputs (server binary,
    OAuth callback, metainfo) plus the catalog payload — INCLUDING the omtd
    APK, which deploy_payload registers but #14 keeps off GitHub."""
    payload = subprocess_payload(root)
    files = {"bin/omts": hash_of(root / "bin" / "omts")}
    for name in ("dist/oauth-callback.html",):
        path = root / name
        write(path, f"content-of-{name}".encode())
        files[name] = hash_of(path)
    files["dist/metainfo.json"] = hash_of(root / "dist" / "metainfo.json")
    for name in payload:
        files[f"dist/{name}"] = hash_of(root / "dist" / name)
    return {
        "schema_version": 1,
        "git_commit": "a" * 40,
        "versions": {"CLIENT": CLIENT, "PROJECT": PROJECT, "WEB_ASSETS": WEB_ASSETS},
        "files": dict(sorted(files.items())),
    }


class FakeGitHub:
    """In-memory github.com: the publisher's exact write order is recorded,
    uploads capture real bytes, and drafts are visible to the authenticated
    list only until they are published."""

    def __init__(self, releases=(), fail_on=None):
        self.releases = [json.loads(json.dumps(release)) for release in releases]
        self.calls = []          # (args, token)
        self.fail_on = list(fail_on or [])   # argv prefixes that fail once
        self.uploaded_files = []  # (repo, tag, asset name, bytes), in order
        self.asset_ids = 5000
        self.token = "tok_fixture"

    # -- gh stub ---------------------------------------------------------
    def __call__(self, args, token):
        self.calls.append((list(args), token))
        for prefix in self.fail_on:
            if args[:len(prefix)] == prefix:
                self.fail_on.remove(prefix)
                return subprocess_completed(1, stderr=f"gh: boom {self.token}")
        if args[0] == "api" and args[-1].endswith("/releases"):
            repo = args[-1][: -len("/releases")].split("/", 1)[1]
            return subprocess_completed(
                0, stdout=json.dumps(self._public_releases(repo)))
        if args[:2] == ["release", "create"]:
            draft = "--draft" in args
            tag = args[2]
            repo = args[args.index("--repo") + 1]
            body = args[args.index("--notes") + 1] if "--notes" in args else ""
            self.releases.append({
                "id": 100 + len(self.releases),
                "repo": repo,
                "tag_name": tag,
                "draft": draft,
                "body": body,
                "assets": [],
            })
            return subprocess_completed(0, stdout="")
        if args[:2] == ["release", "upload"]:
            index = args.index("--repo") + 2  # skip argv options, files only
            tag = args[2]
            repo = args[args.index("--repo") + 1]
            release = self._by_tag(tag, repo)
            for path in args[index:]:
                data = Path(path).read_bytes()
                name = Path(path).name
                self.uploaded_files.append((repo, tag, name, data))
                self.asset_ids += 1
                release["assets"].append({
                    "id": self.asset_ids,
                    "name": name,
                    "size": len(data),
                    "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
                    "_bytes": data,
                })
            return subprocess_completed(0, stdout="")
        if args[0] == "api" and len(args) > 1 and "/assets/" in args[1] \
                and args[1].split("/")[-1].isdigit():
            asset_id = int(args[1].split("/")[-1])
            for release in self.releases:
                for asset in release["assets"]:
                    if asset.get("id") == asset_id:
                        return subprocess.CompletedProcess(
                            [], 0, stdout=asset["_bytes"], stderr=b"")
            raise AssertionError(f"no asset {asset_id}")
        if args[:2] == ["release", "edit"]:
            release = self._by_tag(
                args[2], args[args.index("--repo") + 1])
            if "--draft=false" in args:
                release["draft"] = False
            if "--notes" in args:
                release["body"] = args[args.index("--notes") + 1]
            return subprocess_completed(0, stdout="")
        raise AssertionError(f"unexpected gh call: {args}")

    def _public_releases(self, repo):
        """The REST shape: no private byte payloads, only THIS repo's
        releases (omts and omtn share the PROJECT tag, so the lookup is
        repo-scoped just like the real API path)."""
        out = []
        for release in self.releases:
            if release.get("repo") != repo:
                continue
            clean = {k: v for k, v in release.items() if k != "assets"}
            clean["assets"] = [{k: v for k, v in a.items() if k != "_bytes"}
                               for a in release.get("assets", [])]
            out.append(clean)
        return out

    def _by_tag(self, tag, repo):
        for release in self.releases:
            if release["tag_name"] == tag and release.get("repo") == repo:
                return release
        raise AssertionError(f"no release {tag} in {repo}")

    def release(self, repo, tag):
        """Direct access for assertions."""
        return self._by_tag(tag, repo)

    def asset_names(self, repo, tag):
        return sorted(a["name"] for a in self.release(repo, tag)["assets"])

    # -- assertions helpers ----------------------------------------------
    def calls_for(self, *prefix):
        return [args for args, _ in self.calls if list(args[:len(prefix)]) == list(prefix)]

    def uploaded(self):
        """(tag, asset name, bytes) per upload, in call order. Bytes were
        captured at upload time: the staged temp dir is gone by the time the
        test inspects them."""
        return list(self.uploaded_files)


def subprocess_completed(returncode, stdout="", stderr=""):
    return subprocess.CompletedProcess([], returncode, stdout=stdout, stderr=stderr)


def _release_or_none(fake, bucket):
    repo = pub.component_repo(bucket)
    tag = {"omts": PROJECT, "omtc": CLIENT,
           "omta": WEB_ASSETS, "omtn": PROJECT}[bucket]
    try:
        return fake.release(repo, f"v{tag}")
    except AssertionError:
        return None


def strip_undigestable(release):
    """Drop the digest field from every asset (the REST schema allows null):
    the publisher must then re-download the bytes instead of trusting size."""
    for asset in release["assets"]:
        asset["digest"] = ""
    return release


# The prod stand-in key file is created per test CLASS (setUpClass); stash
# the path here so the module-level run_publish can hand it to publish.
_SIGNING_KEY_PATH: list[Path] = [Path("/nonexistent-omt-release-key")]


def run_publish(root, fake, env=None, **kwargs):
    """Publish with gh stubbed and a family env applied (prod stand-in key +
    dev stand-in key), unless the caller overrides it."""
    merged = {
        "GITHUB_TOKEN": fake.token,
        "OMT_RELEASE_PUBKEY_B64": env["OMT_RELEASE_PUBKEY_B64"] if env else "",
        "OMT_DEV_RELEASE_PUBKEY_B64": (
            env["OMT_DEV_RELEASE_PUBKEY_B64"] if env else ""),
        # The unified manifest signer — only the full four-bucket path
        # needs it, but every full-fixture run publishes one.
        "OMT_RELEASE_KEY_PATH": str(_SIGNING_KEY_PATH[0]),
    }
    buffer = io.StringIO()
    with mock.patch.dict(os.environ, merged, clear=False), \
            mock.patch.object(pub, "run_gh", side_effect=fake), \
            mock.patch.object(pub, "run_gh_bytes", side_effect=fake), \
            mock.patch.object(pub, "_verify_apk_signature_dn", return_value="Signer #1 certificate DN: CN=Oh My Term Release"), \
            contextlib.redirect_stdout(buffer):
        plan = pub.publish(root, root / "dist", **kwargs)
    return plan, buffer.getvalue()


class PublishGithubReleaseTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        """Ephemeral release keypairs: one standing in for the PROD family
        (signs the fixture train) and one for the DEV family the publisher
        must refuse. A third signs the roundtrip test."""
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

        def keypair():
            private_key = Ed25519PrivateKey.generate()
            pem = private_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            )
            raw = private_key.public_key().public_bytes(
                serialization.Encoding.Raw, serialization.PublicFormat.Raw)
            return pem, base64.b64encode(raw).decode("ascii")

        cls.key_pem, cls.pubkey_b64 = keypair()      # prod stand-in
        cls.dev_pem, cls.dev_pubkey_b64 = keypair()  # dev stand-in
        cls.roundtrip_pem, cls.roundtrip_pubkey_b64 = keypair()
        cls.next_pubkey_path = Path(tempfile.mkdtemp()) / "next-pubkey.raw"
        cls.next_pubkey_path.write_bytes(base64.b64decode(cls.pubkey_b64))
        # File form of the prod stand-in key: the unified release manifest
        # is signed through sign-manifest.sh, which wants a path.
        cls.key_path = Path(tempfile.mkdtemp()) / "prod-stand-in.pem"
        cls.key_path.write_bytes(cls.key_pem)
        _SIGNING_KEY_PATH[0] = cls.key_path

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = build_repo(Path(tmp.name), self.key_pem, self.pubkey_b64)
        self.receipt = receipt_for(self.root)
        (self.root / "dist" / ".deploy-ready.json").write_text(json.dumps(self.receipt))
        self.clean_env = {
            k: v for k, v in os.environ.items()
            if k not in ("GITHUB_TOKEN", "GH_TOKEN", "GH_HOST",
                         "OMT_RELEASE_PUBKEY_B64", "OMT_DEV_RELEASE_PUBKEY_B64")
        }
        # The shell is, by construction, a prod env: its key matches the
        # fixture train's signature and is NOT the dev family key.
        self.family_env = dict(self.clean_env)
        self.family_env["OMT_RELEASE_PUBKEY_B64"] = self.pubkey_b64
        self.family_env["OMT_DEV_RELEASE_PUBKEY_B64"] = self.dev_pubkey_b64
        # The unified release manifest is signed via the key FILE; tests that
        # drive pub.main directly inherit the env as-is.
        self.family_env["OMT_RELEASE_KEY_PATH"] = str(type(self).key_path)

    def run_pub(self, fake, **kwargs):
        return run_publish(self.root, fake, env=self.family_env, **kwargs)


    def expected_names(self, bucket=None):
        """Every asset the train must carry, bucketed per component repo;
        includes the staged ones (receipt copy + per-repo sums) that have no
        local source path in the plan."""
        payload = subprocess_payload(self.root)
        names = set(payload)
        names.add("metainfo.json")
        names.add(f"omtn-desktop-linux-amd64-v{PROJECT}")
        names.add(pub.omts_asset_name(PROJECT))
        # the server binary's inline-signed manifest (self-update trust
        # root) and the operator updater files from deploy/ — both channel
        # assets the publisher stages outside the dist payload.
        names.add(pub.omts_asset_name(PROJECT) + ".manifest.json")
        names.update(pub.BUCKET_EXACT_NAMES)
        names.add(pub.receipt_asset_name(PROJECT))
        if bucket is None:
            return names | {pub.SUMS_NAME, release_manifest.MANIFEST_NAME}
        bucketed = {n for n in names if pub.bucket_of(n) == bucket}
        # The unified release manifest ships in EVERY bucket (same bytes).
        bucketed |= {release_manifest.MANIFEST_NAME}
        # EXTRA_BUCKET_ASSETS copies an asset into additional repos (4.2.6:
        # metainfo.json also ships in release-omtn, the omtn shell's default
        # catalog) — mirror that from the implementation, single source.
        bucketed |= {n for n, extra in pub.EXTRA_BUCKET_ASSETS.items()
                     if bucket in extra}
        return bucketed | {pub.SUMS_NAME}

    def expected_repo_tags(self):
        """(repo, tag) pairs the run must publish, from the component table
        and the fixture's three version numbers."""
        return {
            pub.component_repo(b): f"v{v}"
            for b, v in (
                ("omts", PROJECT), ("omtc", CLIENT),
                ("omta", WEB_ASSETS), ("omtn", PROJECT),
            )
        }

    def expected_plan_names(self):
        return self.expected_names() - {
            pub.receipt_asset_name(PROJECT), pub.SUMS_NAME,
            release_manifest.MANIFEST_NAME}

    @staticmethod
    def flatten(plan):
        """publish() returns {bucket: {asset: source}} — tests mostly reason
        about the whole train."""
        return {name: src for assets in plan.values()
                for name, src in assets.items()}

    @staticmethod
    def fake_elf(machine: int) -> bytes:
        """Minimal 20-byte ELF header with the given little-endian e_machine."""
        return b"\x7fELF" + b"\x02" * 14 + machine.to_bytes(2, "little")

    def test_arm64_omts_rides_along_when_present(self):
        # User ruling 2026-09-27: the train ships BOTH omts Linux arches. The
        # arm64 cross build lives in bin/ (receipt-exempt like the desktop
        # Linux legs), its ELF machine is the hard gate.
        arm64 = self.root / "bin" / f"omts-linux-arm64-v{PROJECT}"
        arm64.write_bytes(self.fake_elf(0xB7))
        # the cross build needs its own inline-signed manifest — the channel
        # requires one beside EVERY omts binary it ships.
        arm64_hash = hash_of(arm64)
        (self.root / "bin" / f"omts-linux-arm64-v{PROJECT}.manifest.json").write_text(
            json.dumps({
                "version": PROJECT,
                "sha256": arm64_hash,
                "signature": canonical_signature(
                    {"version": PROJECT, "sha256": arm64_hash}, self.key_pem),
            }))
        fake = FakeGitHub()
        buckets, output = self.run_pub(fake)
        plan = self.flatten(buckets)
        self.assertIn(f"omts-linux-arm64-v{PROJECT}", plan)
        # it buckets into omts and lands in that repo's SHA256SUMS
        self.assertIn(f"omts-linux-arm64-v{PROJECT}", buckets["omts"])
        sums_data = next(
            data for repo, _tag, name, data in fake.uploaded()
            if repo == "oh-my-term/release-omts" and name == pub.SUMS_NAME)
        if isinstance(sums_data, bytes):
            sums_data = sums_data.decode("utf-8", "replace")
        self.assertIn(f"omts-linux-arm64-v{PROJECT}", sums_data)

    def test_arm64_omts_rejects_wrong_elf_machine(self):
        # A stray x86-64 binary renamed into the arm64 slot must fail closed.
        x86 = self.fake_elf(0x3E)
        (self.root / "bin" / f"omts-linux-arm64-v{PROJECT}").write_bytes(x86)
        with self.assertRaises(pub.PublishError) as ctx:
            self.run_pub(FakeGitHub())
        self.assertIn("e_machine", str(ctx.exception))

    def test_plan_covers_four_families_and_excludes_mobile(self):
        fake = FakeGitHub()
        buckets, output = self.run_pub(fake)
        plan = self.flatten(buckets)

        self.assertEqual(set(plan), self.expected_plan_names())
        self.assertIn(f"omta-v{WEB_ASSETS}.tar.gz", plan)
        self.assertIn("metainfo.json", plan)
        self.assertIn(f"omtc-linux-amd64-v{CLIENT}.gz", plan)
        self.assertIn(f"omtc-windows-amd64-v{CLIENT}.exe.gz.manifest.json", plan)
        self.assertIn(f"omtn-desktop-windows-amd64-v{PROJECT}.zip", plan)
        self.assertIn(f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz", plan)
        self.assertIn(f"omtn-desktop-linux-amd64-v{PROJECT}", plan)
        self.assertIn(f"omtn-android-v{PROJECT}.apk", plan)
        self.assertIn(f"omtn-ios-v{PROJECT}.ipa", plan)
        self.assertIn(pub.omts_asset_name(PROJECT), plan)
        for name in plan:
            self.assertFalse(name.endswith(".aab"), name)
            self.assertFalse(name.endswith("-mapping.txt"), name)
            self.assertFalse(name.startswith("omtn-android-dev-"), name)

        # Four component releases, each a draft first, one upload per repo
        # with its own sums last, then four undraft edits — the LAST write of
        # the whole run is a publish edit.
        creates = fake.calls_for("release", "create")
        self.assertEqual(len(creates), 4)
        for args in creates:
            self.assertIn("--draft", args)
        self.assertEqual(
            {args[args.index("--repo") + 1]: args[2] for args in creates},
            self.expected_repo_tags(),
        )
        uploads = fake.calls_for("release", "upload")
        self.assertEqual(len(uploads), 4)
        uploaded_by_repo = {}
        for repo, _tag, name, _data in fake.uploaded():
            uploaded_by_repo.setdefault(repo, []).append(name)
        self.assertEqual(
            {repo: set(names) for repo, names in uploaded_by_repo.items()},
            {pub.component_repo(b): self.expected_names(b)
             for b in pub.COMPONENT_REPOS},
        )
        for repo, names in uploaded_by_repo.items():
            self.assertEqual(names[-1], pub.SUMS_NAME, repo)
        omtn_uploaded = set(uploaded_by_repo[pub.component_repo("omtn")])
        self.assertIn(f"omtn-android-v{PROJECT}.apk", omtn_uploaded)
        self.assertIn(f"omtn-ios-v{PROJECT}.ipa", omtn_uploaded)
        edits = fake.calls_for("release", "edit")
        self.assertEqual(len(edits), 4)
        for args in edits:
            self.assertIn("--draft=false", args)
        # The publish (undraft) edit is the very last WRITE of the run: only
        # the no-leftover-drafts gate (read-only api scans) may follow it.
        writes = [args for args, _ in fake.calls if args[0] != "api"]
        self.assertEqual(writes[-1][:2], ["release", "edit"])

    def test_omtc_channel_inventory_is_complete(self):
        """omtc-batch contract (oh-my-term 413d5ac): the channel's omtc
        assets are metainfo.json + the versioned .gz + manifest on every
        platform (the standalone launcher was retired, gitea#29), and
        NOTHING goes live until the last asset is uploaded
        (draft -> upload -> verify -> publish)."""
        fake = FakeGitHub()
        self.run_pub(fake)
        uploaded = {
            name for repo, _tag, name, _data in fake.uploaded()
            if repo == pub.component_repo("omtc")}
        self.assertIn("metainfo.json", uploaded)
        for family, suffix in SUFFIXES.items():
            name = f"{family}{suffix}"
            if pub.bucket_of(name) != "omtc":
                continue  # lives in its own component repo now
            self.assertIn(name, uploaded)
            if BINARIES[family]:
                self.assertIn(f"{name}.manifest.json", uploaded)
        # latest/download only moves after the last asset: the undraft edit
        # is the final WRITE and every asset precedes it (only the draft
        # gate's read-only api scans may follow).
        writes = [args for args, _ in fake.calls if args[0] != "api"]
        self.assertEqual(writes[-1][:2], ["release", "edit"])

    def test_publish_is_the_last_write_and_failure_leaves_a_draft(self):
        fake = FakeGitHub(fail_on=[["release", "upload"]])
        with self.assertRaisesRegex(pub.PublishError, "gh release upload"):
            self.run_pub(fake)
        release = fake.release(pub.component_repo("omta"), f"v{WEB_ASSETS}")
        self.assertTrue(release["draft"], "an interrupted run must stay a draft")
        self.assertEqual(fake.calls_for("release", "edit"), [])
        # The upload is one gh call: it either lands whole or not at all, and
        # the re-run reconciles whatever is missing.
        self.assertEqual(release["assets"], [])

    def test_green_exit_refuses_while_a_sibling_bucket_is_still_a_draft(self):
        """The 2026-09-19 hole: a fail-fast run salvaged bucket-by-bucket with
        --only forgot one bucket, which stayed an invisible draft for a day.
        A green exit must be impossible while ANY component repo holds a
        draft — including buckets this run never touched."""
        fake = FakeGitHub(releases=[{
            "id": 901, "repo": pub.component_repo("omta"),
            "tag_name": f"v{WEB_ASSETS}", "draft": True, "assets": [],
        }])
        with self.assertRaisesRegex(pub.PublishError, "draft") as ctx:
            self.run_pub(fake, only="omts")
        self.assertIn(pub.component_repo("omta"), str(ctx.exception))
        self.assertIn(f"v{WEB_ASSETS}", str(ctx.exception))
        # The bucket this run DID own was fully published before the gate
        # tripped — the error names the forgotten sibling, not this bucket.
        self.assertFalse(
            fake.release(pub.component_repo("omts"), f"v{PROJECT}")["draft"])

    def test_failure_hint_lists_leftover_drafts_and_never_raises(self):
        """The failure path must tell the operator exactly which buckets are
        left in draft, so a salvage cannot forget one; and a dead gh layer
        must stay silent rather than mask the original error."""
        fake = FakeGitHub(releases=[{
            "id": 901, "repo": pub.component_repo("omta"),
            "tag_name": f"v{WEB_ASSETS}", "draft": True, "assets": [],
        }])
        stderr = io.StringIO()
        with mock.patch.dict(os.environ, {"GITHUB_TOKEN": fake.token}), \
                mock.patch.object(pub, "run_gh", side_effect=fake), \
                mock.patch.object(pub, "run_gh_bytes", side_effect=fake), \
                contextlib.redirect_stderr(stderr):
            pub.hint_leftover_drafts()
        self.assertIn(pub.component_repo("omta"), stderr.getvalue())
        self.assertIn("still in draft", stderr.getvalue())
        with mock.patch.object(pub, "check_github_env",
                               side_effect=RuntimeError("dead")), \
                contextlib.redirect_stderr(io.StringIO()):
            pub.hint_leftover_drafts()  # must not raise

    def test_rerun_skips_identical_assets_and_never_rewrites(self):
        fake = FakeGitHub()
        self.run_pub(fake)
        writes = ("release", "create"), ("release", "upload"), ("release", "edit")
        after_first = {p: len(fake.calls_for(*p)) for p in writes}
        calls_after_first = len(fake.calls)
        _, second = self.run_pub(fake)
        # No create, no upload, no edit: the second run only reads. It lists
        # the release ONCE and verifies every asset from that listing (a
        # digest-less asset would cost one extra read to re-download), plus
        # the no-leftover-drafts success gate re-lists each repo once.
        new_calls = [args for args, _ in fake.calls[calls_after_first:]]
        self.assertEqual(len(new_calls), 8)
        self.assertTrue(all(args[0] == "api" for args in new_calls), new_calls)
        for prefix, count in after_first.items():
            self.assertEqual(len(fake.calls_for(*prefix)), count, prefix)
        self.assertIn("already present, identical, skipping", second)

    def test_published_diverging_asset_refuses_instead_of_clobbering(self):
        """A published release whose asset differs from the local dist is a
        hard error listing the drift — never an in-place rewrite."""
        existing = {
            "id": 7, "repo": pub.component_repo("omta"),
            "tag_name": f"v{WEB_ASSETS}", "draft": False,
            "assets": [{
                "name": f"omta-v{WEB_ASSETS}.tar.gz",
                "size": 3,
                "digest": "sha256:" + "f" * 64,
            }],
        }
        fake = FakeGitHub(releases=[existing])
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED"):
            self.run_pub(fake)
        self.assertEqual(fake.calls_for("release", "upload"), [])
        self.assertEqual(fake.calls_for("release", "edit"), [])

    def test_draft_diverging_asset_refuses_instead_of_clobbering(self):
        """Same red line while the release is still a draft: identical assets
        are skipped, diverging ones refuse the run (a draft may be completed
        by uploading what is MISSING, never by replacing what is there)."""
        fake = FakeGitHub()
        self.run_pub(fake)
        release = fake.release(pub.component_repo("omta"), f"v{WEB_ASSETS}")
        release["draft"] = True  # roll the published train back to a draft
        for asset in release["assets"]:
            if asset["name"] == f"omta-v{WEB_ASSETS}.tar.gz":
                asset["size"] = asset["size"] + 1  # digest right, size wrong
        uploads_before = len(fake.calls_for("release", "upload"))
        with self.assertRaisesRegex(pub.PublishError, "never replaced"):
            self.run_pub(fake)
        self.assertEqual(len(fake.calls_for("release", "upload")),
                         uploads_before,
                         "a diverging asset must not be rewritten, not even "
                         "on a draft")

    def test_published_release_missing_assets_are_a_hard_error(self):
        """Backfilling a PUBLISHED release moves releases/latest/download one
        file at a time — a mid-run failure leaves the channel half-updated.
        The publisher must therefore verify and refuse, never upload."""
        fake = FakeGitHub()
        self.run_pub(fake)
        release = fake.release(pub.component_repo("omtc"), f"v{CLIENT}")
        # A previous train's channel state: published, but most assets gone —
        # only metainfo.json survived in the omtc repo.
        survivors = {"metainfo.json"}
        release["assets"] = [a for a in release["assets"]
                             if a["name"] in survivors]
        writes_before = (len(fake.calls_for("release", "upload")),
                         len(fake.calls_for("release", "edit")))
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED") as ctx:
            self.run_pub(fake)
        message = str(ctx.exception)
        self.assertIn("missing", message)
        for gone in ("install-v3.sh", f"omtc-linux-amd64-v{CLIENT}.gz",
                     pub.SUMS_NAME):
            self.assertIn(gone, message)
        for kept in survivors:  # survivors are NOT reported as missing
            self.assertNotIn(f"missing: {kept}", message)
        self.assertIn("cleanup-tag", message)  # the documented remediation
        self.assertEqual(
            (len(fake.calls_for("release", "upload")),
             len(fake.calls_for("release", "edit"))),
            writes_before,
            "a published release must never be written to",
        )

    def _older_train_bucket(self, fake, bucket, replacements=None):
        """Rewrite a published bucket the way a REAL earlier train's release
        would look from this train: the named catalog assets carry older
        bytes, and the per-repo SHA256SUMS.txt is a TRUE listing of THOSE
        bytes (self-consistent — what verify_remote_sums demands)."""
        repo = pub.component_repo(bucket)
        release = None
        for r, tag in self.expected_repo_tags().items():
            if r == repo:
                release = fake.release(r, tag)
        bucket_bytes = {name: data for r, _t, name, data in fake.uploaded()
                        if r == repo}
        replaced = dict(bucket_bytes)
        for name, data in (replacements or {}).items():
            replaced[name] = data
        listed = sorted(n for n in replaced
                        if n not in (pub.SUMS_NAME, release_manifest.MANIFEST_NAME))
        # build_sums takes a digest map (stage_bucket hashes first) — the
        # older train's sums is a TRUE listing of the older bytes.
        replaced[pub.SUMS_NAME] = pub.build_sums(
            listed,
            {n: hashlib.sha256(data).hexdigest() for n, data in replaced.items()},
        ).encode()
        for asset in release["assets"]:
            if asset["name"] in replaced:
                data = replaced[asset["name"]]
                asset["_bytes"] = data
                asset["size"] = len(data)
                asset["digest"] = "sha256:" + hashlib.sha256(data).hexdigest()
        return release, replaced

    def test_published_component_release_keeps_its_train_scoped_catalogs(self):
        """Codex P1: a later train whose component version did NOT bump
        re-verifies every component artifact against the published release;
        the train-scoped signed catalogs (metainfo, omta manifests) diverge
        BY DESIGN (train-level timestamps/inventory), and the published
        release keeps serving its own bytes instead of refusing the run.
        SHA256SUMS.txt diverges with them (it hashes the complete bucket
        set, catalogs included — 4.2.33, the first train that did not bump
        WEB_ASSETS, refused to publish on exactly that) and is skipped the
        same way — after proving the published listing still matches the
        published assets — while the component artifacts verify identical."""
        fake = FakeGitHub()
        self.run_pub(fake)
        self._older_train_bucket(
            fake, "omtc", replacements={"metainfo.json": b"older-train-metainfo"})
        _, second = self.run_pub(fake)
        self.assertIn("keeps serving its own signed catalog", second)
        self.assertIn("self-consistent", second)
        self.assertNotIn("does not match this dist", second)
        # the component artifacts still verified byte-identical
        self.assertIn("already present, identical, skipping", second)

    def test_train_scoped_skip_does_not_mask_component_artifact_drift(self):
        """codex19: the catalog/sums skip is scoped EXACTLY to those files —
        a component artifact drifting alongside them still refuses the run
        with zero writes, and its drift error takes precedence over any
        sums-content complaint."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omtc")
        release, replaced = self._older_train_bucket(
            fake, "omtc", replacements={"metainfo.json": b"older-train-metainfo"})
        tampered = f"omtc-linux-amd64-v{CLIENT}.gz"
        data = b"tampered-payload"
        for asset in release["assets"]:
            if asset["name"] == tampered:
                asset["_bytes"] = data
                asset["size"] = len(data)
                asset["digest"] = "sha256:" + hashlib.sha256(data).hexdigest()
        writes_before = (len(fake.calls_for("release", "upload")),
                         len(fake.calls_for("release", "edit")))
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED") as ctx:
            self.run_pub(fake)
        self.assertIn(tampered, str(ctx.exception))
        self.assertNotIn("corrupt", str(ctx.exception),
                         "the artifact drift must take precedence, not the "
                         "sums-content check that never runs")
        self.assertEqual(
            (len(fake.calls_for("release", "upload")),
             len(fake.calls_for("release", "edit"))),
            writes_before, "a published release must never be written to")

    def test_published_corrupt_remote_sums_refuses(self):
        """codex19: a skipped (train-scoped) sums file that is NOT a true
        listing of its own release — here truncated garbage — is refused:
        `sha256sum -c` users download exactly those bytes."""
        fake = FakeGitHub()
        self.run_pub(fake)
        release = fake.release(pub.component_repo("omtc"), f"v{CLIENT}")
        for asset in release["assets"]:
            if asset["name"] == pub.SUMS_NAME:
                asset["_bytes"] = b"older-train-SHA256SUMS.txt"
                asset["size"] = len(asset["_bytes"])
                asset["digest"] = "sha256:" + hashlib.sha256(
                    asset["_bytes"]).hexdigest()
        writes_before = (len(fake.calls_for("release", "upload")),
                         len(fake.calls_for("release", "edit")))
        with self.assertRaisesRegex(pub.PublishError, "corrupt"):
            self.run_pub(fake)
        self.assertEqual(
            (len(fake.calls_for("release", "upload")),
             len(fake.calls_for("release", "edit"))),
            writes_before, "a published release must never be written to")

    def test_published_sums_duplicate_line_refuses(self):
        """codex20: a sums file with a WRONG line for an asset followed by
        the correct duplicate passes a line-map check (the later entry wins)
        yet fails real `sha256sum -c` — the audit must compare the whole
        file against the canonical regeneration."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omtc")
        release = fake.release(repo, f"v{CLIENT}")
        bucket_bytes = {name: data for r, _t, name, data in fake.uploaded()
                        if r == repo}
        names = sorted(n for n in bucket_bytes
                       if n not in (pub.SUMS_NAME, release_manifest.MANIFEST_NAME))
        canonical = pub.build_sums(
            names,
            {n: hashlib.sha256(bucket_bytes[n]).hexdigest() for n in names})
        poisoned = f"{'0' * 64}  {names[0]}\n" + canonical
        data = poisoned.encode()
        for asset in release["assets"]:
            if asset["name"] == pub.SUMS_NAME:
                asset["_bytes"] = data
                asset["size"] = len(data)
                asset["digest"] = "sha256:" + hashlib.sha256(data).hexdigest()
        with self.assertRaisesRegex(pub.PublishError, "corrupt"):
            self.run_pub(fake)

    def test_phase2_publish_failure_is_recovered_by_a_rerun(self):
        """Codex P2: a failure during the phase-2 flips leaves earlier buckets
        published and later ones as drafts; re-running the SAME dist
        completes the set — the published buckets verify read-only, the
        remaining drafts publish."""
        fake = FakeGitHub(fail_on=[["release", "edit"]])
        with self.assertRaisesRegex(pub.PublishError, "draft=false"):
            self.run_pub(fake)
        flipped = [r for r in ("omta", "omtc", "omtn", "omts")
                   if (rel := _release_or_none(fake, r)) and not rel["draft"]]
        self.assertEqual(len(flipped), 0,
                         "the FIRST edit failed, nothing may have flipped")
        # re-run: no failure injection left, the whole set completes
        self.run_pub(fake)
        for bucket in pub.COMPONENT_REPOS:
            repo = pub.component_repo(bucket)
            tag = self.expected_repo_tags()[repo]
            self.assertFalse(fake.release(repo, tag)["draft"], repo)

    def test_published_release_rerun_verifies_without_writing(self):
        """Idempotent re-run against an intact published release: full
        byte-level verification, zero writes."""
        fake = FakeGitHub()
        self.run_pub(fake)
        calls_after_first = len(fake.calls)
        uploads_after_first = len(fake.calls_for("release", "upload"))
        edits_after_first = len(fake.calls_for("release", "edit"))
        _, second = self.run_pub(fake)
        new_calls = [args for args, _ in fake.calls[calls_after_first:]]
        self.assertTrue(all(args[0] == "api" for args in new_calls), new_calls)
        self.assertEqual(len(fake.calls_for("release", "upload")),
                         uploads_after_first)
        self.assertEqual(len(fake.calls_for("release", "edit")),
                         edits_after_first)
        self.assertIn("already present, identical, skipping", second)
        self.assertIn("nothing written", second)

    def test_digestless_asset_identical_bytes_are_downloaded_and_skipped(self):
        """The REST schema allows `digest: null`: identity must then be proven
        by re-downloading the bytes, not by trusting the size."""
        fake = FakeGitHub()
        self.run_pub(fake)
        uploads_after_first = len(fake.calls_for("release", "upload"))
        for repo, tag in self.expected_repo_tags().items():
            strip_undigestable(fake.release(repo, tag))
        _, second = self.run_pub(fake)
        self.assertEqual(len(fake.calls_for("release", "upload")),
                         uploads_after_first)
        self.assertIn("already present, identical, skipping", second)

    def test_digestless_asset_with_different_bytes_refuses(self):
        fake = FakeGitHub()
        self.run_pub(fake)
        uploads_after_first = len(fake.calls_for("release", "upload"))
        release = fake.release(pub.component_repo("omta"), f"v{WEB_ASSETS}")
        strip_undigestable(release)
        for asset in release["assets"]:
            if asset["name"] == f"omta-v{WEB_ASSETS}.tar.gz":
                asset["_bytes"] = b"someone-else-bytes"
                asset["size"] = len(asset["_bytes"])
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED"):
            self.run_pub(fake)
        self.assertEqual(len(fake.calls_for("release", "upload")),
                         uploads_after_first)

    def test_digest_mismatch_with_wrong_size_refuses(self):
        fake = FakeGitHub()
        self.run_pub(fake)
        release = fake.release(pub.component_repo("omta"), f"v{WEB_ASSETS}")
        for asset in release["assets"]:
            if asset["name"] == f"omta-v{WEB_ASSETS}.tar.gz":
                asset["size"] = asset["size"] + 1  # digest right, size wrong
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED"):
            self.run_pub(fake)

    def test_unlisted_existing_asset_refuses(self):
        leftover = {
            "id": 7, "repo": pub.component_repo("omta"),
            "tag_name": f"v{WEB_ASSETS}", "draft": False,
            "assets": [
                {"name": name, "size": 1,
                 "digest": "sha256:" + hashlib.sha256(name.encode()).hexdigest()}
                for name in sorted(self.expected_names("omta"))
            ] + [{"name": f"omtn-android-v{PROJECT}.apk", "size": 1, "digest": ""}],
        }
        fake = FakeGitHub(releases=[leftover])
        with self.assertRaisesRegex(pub.PublishError, "omtn-android"):
            self.run_pub(fake)
        self.assertEqual(fake.calls_for("release", "upload"), [])

    def test_final_upload_list_is_asserted_mobile_free(self):
        """Internal/dev mobile artifacts (.aab, -mapping.txt, omtn-android-dev-*)
        must die before the first gh write."""
        fake = FakeGitHub()
        with mock.patch.object(pub, "desktop_linux_files",
                               return_value=[f"omtn-android-dev-v{PROJECT}.apk"]), \
                self.assertRaisesRegex(pub.PublishError, "internal/dev mobile"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_debug_signed_android_apk_refused(self):
        """A debug-signed Android APK must never reach GitHub Releases."""
        fake = FakeGitHub()
        with mock.patch.dict(os.environ, {
            "GITHUB_TOKEN": fake.token,
            "OMT_RELEASE_PUBKEY_B64": self.pubkey_b64,
            "OMT_DEV_RELEASE_PUBKEY_B64": self.dev_pubkey_b64,
            "OMT_RELEASE_KEY_PATH": str(type(self).key_path),
        }, clear=False), \
                mock.patch.object(pub, "run_gh", side_effect=fake), \
                mock.patch.object(pub, "run_gh_bytes", side_effect=fake), \
                mock.patch.object(pub, "_verify_apk_signature_dn",
                                  return_value="Signer #1 certificate DN: C=US, O=Android, CN=Android Debug"), \
                self.assertRaisesRegex(pub.PublishError, "Android Debug"):
            pub.publish(self.root, self.root / "dist")
        self.assertEqual(fake.calls, [])

    def test_dev_profile_ios_ipa_refused(self):
        """An IPA carrying a development provisioning profile (get-task-allow=true)
        must never reach GitHub Releases."""
        ipa_path = self.root / "dist" / f"omtn-ios-v{PROJECT}.ipa"
        buf = io.BytesIO()
        prov = plistlib.dumps({
            "Name": "dev-profile",
            "Entitlements": {
                "application-identifier": "TEAMID.com.ohmyterm.mobile",
                "get-task-allow": True,
            },
        })
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("Payload/Oh My Term.app/_CodeSignature/CodeResources", b"<plist/>")
            zf.writestr("Payload/Oh My Term.app/embedded.mobileprovision", b"CMS" + prov + b"END")
            zf.writestr("Payload/Oh My Term.app/omtn", b"ios-bin " + self.pubkey_b64.encode("ascii"))
        write(ipa_path, buf.getvalue())
        self.receipt = receipt_for(self.root)
        (self.root / "dist" / ".deploy-ready.json").write_text(json.dumps(self.receipt))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "development provisioning profile"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_dev_family_dist_refused(self):
        """User-decided red line (gitea#14): the public channel is the
        DEFAULT source and every shell/omtc pins the prod key, so a dev
        (test-family) dist is a hard error before any gh call."""
        fake = FakeGitHub()
        env = dict(self.family_env)
        env["OMT_RELEASE_PUBKEY_B64"] = self.dev_pubkey_b64
        with self.assertRaisesRegex(pub.PublishError, "dev"):
            run_publish(self.root, fake, env=env)
        self.assertEqual(fake.calls, [])

    def test_foreign_key_dist_refused(self):
        """A dist signed by a key that is neither the shell key nor the dev
        key is refused just the same (signature does not verify)."""
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "does not verify"):
            run_publish(self.root, fake, env={
                "OMT_RELEASE_PUBKEY_B64": self.roundtrip_pubkey_b64,
                "OMT_DEV_RELEASE_PUBKEY_B64": self.dev_pubkey_b64})
        self.assertEqual(fake.calls, [])

    def test_missing_family_env_refused(self):
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "OMT_RELEASE_PUBKEY_B64"):
            run_publish(self.root, fake, env={})
        self.assertEqual(fake.calls, [])

    def test_unsigned_metainfo_refused(self):
        metainfo = json.loads((self.root / "dist" / "metainfo.json").read_text())
        del metainfo["signature"]
        (self.root / "dist" / "metainfo.json").write_text(json.dumps(metainfo))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "does not verify"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    # -- bilingual notes gate (D2, 4.2.12 hand-patched Chinese aftermath) ----

    def test_missing_notes_file_refuses(self):
        write_all_notes(self.root, omta=False)
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "dist/notes/omta.md"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_unfilled_placeholder_refuses(self):
        write_all_notes(self.root, omtc=notes_body(
            "omtc", en="<!-- FILL:EN — not yet written -->"))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "FILL"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_missing_chinese_section_refuses(self):
        write_all_notes(self.root, omts=notes_body("omts", zh=None))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "bilingual"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_empty_english_changelog_refuses(self):
        # The mechanical text (train versions, URL shape) does NOT count as
        # a changelog: an empty ### Changes block is a refusal even though
        # the section carries a Release-info sub-block around it — same
        # shape the generator emits.
        body = notes_body("omtn", en="")
        body = body.replace(
            "## 中文",
            "### Release info\n\nTrain versions: mechanical text does not count.\n\n## 中文")
        write_all_notes(self.root, omtn=body)
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "### Changes"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_published_bodies_come_from_the_notes_files(self):
        fake = FakeGitHub()
        plan = self.run_pub(fake)
        self.assertTrue(plan)
        for bucket, version in (("omts", PROJECT), ("omtc", CLIENT),
                                ("omta", WEB_ASSETS), ("omtn", PROJECT)):
            release = fake.release(pub.component_repo(bucket), f"v{version}")
            self.assertIn("Fixture train: English changelog body.", release["body"])
            self.assertIn("测试列车：中文变更说明。", release["body"])

    def test_draft_body_syncs_to_the_finalized_notes_file(self):
        # A draft left by an earlier run (empty/old body) is EDITED to the
        # current notes file — the notes file is the source of truth for the
        # final body. A PUBLISHED release is read-only and never edited.
        fake = FakeGitHub(releases=[{
            "id": 42, "repo": pub.component_repo("omtc"), "tag_name": f"v{CLIENT}",
            "draft": True, "body": "stale draft body", "assets": [],
        }])
        self.run_pub(fake)
        release = fake.release(pub.component_repo("omtc"), f"v{CLIENT}")
        self.assertIn("Fixture train: English changelog body.", release["body"])
        self.assertTrue(fake.calls_for("release", "edit"))

    def test_partial_desktop_matrix_refused(self):
        """A dist-server payload must not reach the public channel. The
        receipt is derived from the intact dist/ first: the desktop refusal
        must fire before any receipt/payload complaint."""
        receipt = receipt_for(self.root)
        for name in list(receipt["files"]):
            if "omtn-desktop-" in name:
                receipt["files"].pop(name)
                (self.root / name).unlink()
        (self.root / "dist" / ".deploy-ready.json").write_text(json.dumps(receipt))
        metainfo = json.loads((self.root / "dist" / "metainfo.json").read_text())
        for name in [n for n in metainfo["binaries"] if n.startswith("omtn-desktop-")]:
            del metainfo["binaries"][name]
        metainfo["signature"] = canonical_signature(metainfo, self.key_pem)
        (self.root / "dist" / "metainfo.json").write_text(json.dumps(metainfo))

        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "dist-server payload"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_missing_linux_desktop_refused_unless_explicit(self):
        # The opt-in Linux build is deliberately outside the deploy payload:
        # only the dist/ file disappears, the receipt never listed it.
        (self.root / "dist" / f"omtn-desktop-linux-amd64-v{PROJECT}").unlink()

        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "dist-desktop-linux-amd64"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

        fake = FakeGitHub()
        self.run_pub(fake, allow_partial_desktop=True)
        self.assertNotIn(f"omtn-desktop-linux-amd64-v{PROJECT}",
                         [name for _, _, name, _ in fake.uploaded()])

    def test_linux_desktop_without_prod_pin_refused(self):
        """The Linux ELF is covered by NEITHER the deploy receipt nor any
        signed catalog, so it must prove its prod trust root itself: a binary
        without the baked-in prod pubkey literal (a dev-shell build with
        OMTA_RELEASE_PUBKEY_B64 unset, or a foreign key) never publishes."""
        elf = self.root / "dist" / f"omtn-desktop-linux-amd64-v{PROJECT}"
        elf.write_bytes(b"linux-desktop-elf foreign-pkey")
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "prod release pubkey"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_with_dev_pin_refused(self):
        """A dev-family Linux build embeds the PUBLIC dev key; its OTA trust
        root would accept dev-signed omta updates forever."""
        elf = self.root / "dist" / f"omtn-desktop-linux-amd64-v{PROJECT}"
        elf.write_bytes(b"elf " + self.pubkey_b64.encode() + b" " +
                        self.dev_pubkey_b64.encode() + b" ")
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "PUBLIC dev release key"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_pin_is_logged_and_covered_by_sums(self):
        fake = FakeGitHub()
        _, output = self.run_pub(fake)
        self.assertIn(f"pin: omtn-desktop-linux-amd64-v{PROJECT} carries the "
                      "prod release pubkey", output)
        self.assertIn(f"build record: {pub.LINUX_BUILD_RECORD}", output)

    def test_desktop_build_records_are_local_evidence_never_assets(self):
        """The build records vouch for the dist to the publisher; they are not
        channel files and must not leak into the release."""
        fake = FakeGitHub()
        self.run_pub(fake)
        uploaded = {name for _, _, name, _ in fake.uploaded()}
        self.assertNotIn(pub.LINUX_BUILD_RECORD, uploaded)
        self.assertNotIn(pub.MACOS_BUILD_RECORD, uploaded)
        plan = self.flatten(self.run_pub(FakeGitHub())[0])
        self.assertNotIn(pub.LINUX_BUILD_RECORD, plan)
        self.assertNotIn(pub.MACOS_BUILD_RECORD, plan)

    def test_linux_desktop_without_build_record_refused(self):
        """A receipt-exempt artifact with NO build record cannot be tied to
        this train — the byte-searched pin proves a key, not a build."""
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).unlink()
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "no build record"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_tampered_after_build_refused(self):
        """THE regression this gate exists for (2026-09 codex review): content
        changed AFTER the recorded build still carries the right pubkey
        literal, so only the recorded hash catches it."""
        elf = self.root / "dist" / f"omtn-desktop-linux-amd64-v{PROJECT}"
        elf.write_bytes(b"linux-desktop-elf "
                        + self.pubkey_b64.encode("ascii")
                        + b" <pin> tampered-after-build")
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "drifted from its build record"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_record_from_another_train_refused(self):
        record = json.loads((self.root / "dist" / pub.LINUX_BUILD_RECORD).read_text())
        record["project_version"] = "3.86.29"
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "another"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_record_listing_another_artifact_refused(self):
        """The record must cover exactly the artifacts the build produced: an
        unrecorded ELF (or a renamed old one) in dist/ refuses the run."""
        arm64 = self.root / "dist" / f"omtn-desktop-linux-arm64-v{PROJECT}"
        # A prod-pinned ELF (so the pin check passes) that the record never
        # listed: dist/ holds an artifact this build did not produce.
        write(arm64, b"linux-desktop-elf " + self.pubkey_b64.encode("ascii") + b" <pin>")
        record = json.loads((self.root / "dist" / pub.LINUX_BUILD_RECORD).read_text())
        record["artifacts"] = [
            {"name": arm64.name, "sha256": hash_of(arm64)}]
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "does not list"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_record_listing_missing_artifact_refused(self):
        """Set equality, both directions: a recorded artifact that is not in
        dist/ means dist/ was pruned or rebuilt after the build — the files
        that remain must not ride on the stale record."""
        record = json.loads((self.root / "dist" / pub.LINUX_BUILD_RECORD).read_text())
        record["artifacts"].append(
            {"name": f"omtn-desktop-linux-arm64-v{PROJECT}",
             "sha256": "0" * 64}
        )
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "no longer in dist/"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_partial_publish_without_linux_build_needs_no_record(self):
        """--allow-partial-desktop is the documented way to publish without a
        Linux desktop build: with NO artifact there is nothing to vouch for,
        so the absent record must not block it."""
        (self.root / "dist" / f"omtn-desktop-linux-amd64-v{PROJECT}").unlink()
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).unlink()
        fake = FakeGitHub()
        self.run_pub(fake, allow_partial_desktop=True)
        uploaded = {name for _, _, name, _ in fake.uploaded()}
        self.assertNotIn(f"omtn-desktop-linux-amd64-v{PROJECT}", uploaded)

    def test_linux_desktop_record_from_dev_shell_refused(self):
        record = json.loads((self.root / "dist" / pub.LINUX_BUILD_RECORD).read_text())
        record["dev_release_key"] = True
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "OMT_ALLOW_DEV_RELEASE_KEY=1"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_linux_desktop_record_foreign_pin_refused(self):
        record = json.loads((self.root / "dist" / pub.LINUX_BUILD_RECORD).read_text())
        record["release_pubkey_b64"] = self.roundtrip_pubkey_b64
        (self.root / "dist" / pub.LINUX_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "different release key"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_macos_without_build_record_refused(self):
        (self.root / "dist" / pub.MACOS_BUILD_RECORD).unlink()
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "no build record"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_macos_adhoc_signature_refused(self):
        """P1 review leftover: the public channel only carries a Developer ID
        + notarized bundle — an ad-hoc one is Gatekeeper-blocked everywhere."""
        record = json.loads((self.root / "dist" / pub.MACOS_BUILD_RECORD).read_text())
        record["signing_mode"] = "adhoc"
        record["notarized"] = False
        (self.root / "dist" / pub.MACOS_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "AD-HOC"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_macos_unsigned_notarization_refused(self):
        record = json.loads((self.root / "dist" / pub.MACOS_BUILD_RECORD).read_text())
        record["signing_mode"] = "developer-id"
        record["notarized"] = False
        (self.root / "dist" / pub.MACOS_BUILD_RECORD).write_text(json.dumps(record))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "not a production bundle"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_macos_tampered_after_signing_refused(self):
        bundle = self.root / "dist" / f"omtn-desktop-macos-arm64-v{PROJECT}.app.tar.gz"
        bundle.write_bytes(b"repacked-after-notarization")
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "drifted from its build record"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_channel_manifest_serves_the_host_relative_body(self):
        """release#3: the channel manifest carries the BARE bundle filename
        (every consumer resolves it against the manifest's own URL), so the
        published omta-update.json, the versioned manifest and the legacy
        Gitee alias are byte-identical — a mirror changes where you fetch,
        never the bytes."""
        fake = FakeGitHub()
        self.run_pub(fake)
        omta_uploads = {
            name: content for repo, _tag, name, content in fake.uploaded()
            if repo == pub.component_repo("omta")}
        body = json.loads(omta_uploads["omta-update.json"])
        self.assertEqual(body["bundle"]["url"], f"omta-v{WEB_ASSETS}.tar.gz")
        self.assertEqual(omta_uploads["omta-update.json"],
                         omta_uploads[f"omta-v{WEB_ASSETS}.manifest.json"])

    def test_unified_release_manifest_content(self):
        """The signed train manifest ships byte-identical in every bucket and
        its content is the verifiable inventory: train versions, per-repo
        tags, sources.lock commits, every asset's digest + repos, and the
        deploy receipt digest — all under an inline Ed25519 signature that
        verifies under the train key."""
        fake = FakeGitHub()
        self.run_pub(fake)
        uploads = {}
        for repo, _tag, name, content in fake.uploaded():
            uploads.setdefault(repo, {})[name] = content
        manifests = {repo: up[release_manifest.MANIFEST_NAME]
                     for repo, up in uploads.items() if release_manifest.MANIFEST_NAME in up}
        self.assertEqual(len(manifests), 4, "manifest must ride all four buckets")
        self.assertEqual(len(set(manifests.values())), 1, "same bytes everywhere")
        doc = json.loads(next(iter(manifests.values())))
        self.assertEqual(doc["artifact"], "release-manifest")
        self.assertEqual(doc["train"], {"PROJECT": PROJECT, "CLIENT": CLIENT, "WEB_ASSETS": WEB_ASSETS})
        self.assertEqual(doc["tags"], {
            f"oh-my-term/release-omts": f"v{PROJECT}",
            f"oh-my-term/release-omtc": f"v{CLIENT}",
            f"oh-my-term/release-omta": f"v{WEB_ASSETS}",
            f"oh-my-term/release-omtn": f"v{PROJECT}"})
        lock_sources = json.loads(
            (self.root / "sources.lock.json").read_text())["sources"]
        self.assertEqual(
            doc["sources"],
            {repo: entry["commit"] for repo, entry in lock_sources.items()})
        # Every uploaded asset except the sums + the manifest itself is
        # listed with the digest of the bytes actually uploaded.
        listed = set(doc["assets"])
        for repo, up in uploads.items():
            for name, content in up.items():
                if name in (pub.SUMS_NAME, release_manifest.MANIFEST_NAME):
                    continue
                self.assertIn(name, listed, f"{name} missing from manifest")
                self.assertEqual(doc["assets"][name]["sha256"],
                                 __import__("hashlib").sha256(content).hexdigest())
                self.assertIn(repo, doc["assets"][name]["repos"])
        self.assertNotIn(pub.SUMS_NAME, listed, "per-bucket sums are not listable")
        # Receipt digest matches the staged receipt copy.
        receipt_name = pub.receipt_asset_name(PROJECT)
        self.assertEqual(doc["deploy_receipt"]["sha256"],
                         __import__("hashlib").sha256(
                             uploads[pub.component_repo("omts")][receipt_name]).hexdigest())
        # The inline signature verifies under the train's pubkey.
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
        import base64 as b64
        body = dict(doc); body.pop("signature")
        canonical = json.dumps(body, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode()
        Ed25519PublicKey.from_public_bytes(b64.b64decode(doc["release_pubkey_b64"])).verify(
            b64.b64decode(doc["signature"]), canonical)

    def test_mixed_train_republish_keeps_earlier_manifest(self):
        """SAR must-fix 1A: a later train whose component version did NOT
        bump re-publishes against an already-published release carrying an
        EARLIER train's manifest bytes. The manifest is train-scoped (and a
        missing one is tolerated too) — drift must skip like metainfo, not
        hard-error the whole train."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omtc")
        release = fake.release(repo, f"v{CLIENT}")
        earlier = b'{"artifact":"release-manifest","schema_version":1,"train":{"PROJECT":"0.0.0"}}'
        for asset in release["assets"]:
            if asset["name"] == release_manifest.MANIFEST_NAME:
                asset["_bytes"] = earlier
                asset["size"] = len(earlier)
                asset["digest"] = "sha256:" + hashlib.sha256(earlier).hexdigest()
        uploads_before = len(fake.calls_for("release", "upload"))
        _, out = self.run_pub(fake)  # must not raise
        self.assertEqual(len(fake.calls_for("release", "upload")), uploads_before,
                         "a verified-clean re-run uploads nothing")
        self.assertIn("train-scoped catalog differs", out)

    def test_manifest_missing_on_published_release_is_tolerated(self):
        """SAR must-fix 1A (missing branch): a release published BEFORE
        manifests were staged carries none — a same-version re-run must
        verify clean with a note, not hard-error on the absent asset."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omta")
        release = fake.release(repo, f"v{WEB_ASSETS}")
        release["assets"] = [a for a in release["assets"]
                             if a["name"] != release_manifest.MANIFEST_NAME]
        _, out = self.run_pub(fake)  # must not raise
        self.assertIn("absent — this release was published by an earlier train", out)

    def test_sums_missing_on_published_release_is_tolerated(self):
        """A release published before the per-repo sums catalog existed (or
        last written by the omta channel tool's trio-only publish) must
        re-verify clean when every component artifact matches: adding the
        absent file would MODIFY a published release."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omta")
        release = fake.release(repo, f"v{WEB_ASSETS}")
        release["assets"] = [a for a in release["assets"]
                             if a["name"] != pub.SUMS_NAME]
        _, out = self.run_pub(fake)  # must not raise
        self.assertIn("carries no per-repo sums catalog", out)
        self.assertNotIn("does not match this dist", out)

    def test_sums_missing_alongside_a_missing_component_asset_refuses(self):
        """The absent-sums tolerance is not a hole: a release that is also
        missing a component artifact still refuses."""
        fake = FakeGitHub()
        self.run_pub(fake)
        repo = pub.component_repo("omta")
        release = fake.release(repo, f"v{WEB_ASSETS}")
        gone = f"omta-v{WEB_ASSETS}.tar.gz"
        drop = {pub.SUMS_NAME, gone}
        release["assets"] = [a for a in release["assets"]
                             if a["name"] not in drop]
        with self.assertRaisesRegex(pub.PublishError, "already PUBLISHED") as ctx:
            self.run_pub(fake)
        self.assertIn(f"missing: {gone}", str(ctx.exception))

    def test_only_salvage_tolerates_published_manifest(self):
        """SAR must-fix 1B/3: an --only salvage run stages no manifest (only
        full trains emit one); the manifest already on the published release
        belongs to the train that published that bucket — the unlisted-asset
        refusal must exempt it instead of guiding the operator to delete the
        signed manifest."""
        fake = FakeGitHub()
        self.run_pub(fake)
        self.run_pub(fake, only="omtc")  # must not raise

    def test_absolute_channel_manifest_url_refused(self):
        """release#3: a body still carrying an absolute bundle URL (the
        pre-4.2.10 host-baked variant shape) must not publish — it would
        strand every mirror on one host's bytes."""
        body = json.loads((self.root / "dist" / "omta-update.json").read_text())
        body["bundle"]["url"] = (
            f"https://github.com/{pub.component_repo('omta')}/releases/"
            f"download/v{PROJECT}/OLD.tar.gz")
        body["signature"] = canonical_signature(body, self.key_pem)
        (self.root / "dist" / "omta-update.json").write_text(json.dumps(body))
        fake = FakeGitHub()
        with self.assertRaisesRegex(pub.PublishError, "bare filename"):
            self.run_pub(fake)
        self.assertEqual(fake.calls, [])

    def test_missing_channel_manifest_fails_closed(self):
        dist = self.root / "dist"
        # The stable name IS the payload catalog input: without it the
        # inventory derivation fails closed naming the file.
        (dist / "omta-update.json").unlink()
        with self.assertRaisesRegex(pub.PublishError, "omta-update.json"):
            self.run_pub(FakeGitHub())

    def test_receipt_drift_fails_closed(self):
        write(self.root / "dist" / "install-v3.sh", b"#!/bin/sh\ntampered\n")
        with self.assertRaisesRegex(pub.PublishError, "drifted from the deploy receipt"):
            self.run_pub(FakeGitHub())

    def test_unreceipted_dist_fails_closed(self):
        (self.root / "dist" / ".deploy-ready.json").unlink()
        with self.assertRaisesRegex(pub.PublishError, "make dist-full"):
            self.run_pub(FakeGitHub())

    def test_receipt_for_another_train_fails_closed(self):
        receipt = self.receipt
        receipt["versions"]["PROJECT"] = "3.86.29"
        (self.root / "dist" / ".deploy-ready.json").write_text(json.dumps(receipt))
        with self.assertRaisesRegex(pub.PublishError, "make dist-full"):
            self.run_pub(FakeGitHub())

    def test_asset_outside_receipt_fails_closed(self):
        receipt = self.receipt
        receipt["files"].pop("dist/install-v3.sh")
        (self.root / "dist" / ".deploy-ready.json").write_text(json.dumps(receipt))
        with self.assertRaisesRegex(pub.PublishError, "not covered by the deploy receipt"):
            self.run_pub(FakeGitHub())

    def test_missing_token_exits_two(self):
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, self.clean_env, clear=True), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pub.main(["--repo-root", str(self.root)])
        self.assertEqual(code, 2)
        self.assertIn("GITHUB_TOKEN", err.getvalue())

    def test_token_is_never_logged_and_goes_only_through_the_environment(self):
        token = "ghs_super_secret_token_value"
        fake = FakeGitHub(fail_on=[["api"]])
        fake.token = token  # the stub "leaks" exactly the token under test
        out, err = io.StringIO(), io.StringIO()
        env = dict(self.family_env)
        env["GITHUB_TOKEN"] = token
        with mock.patch.dict(os.environ, env, clear=True), \
                mock.patch.object(pub, "run_gh", side_effect=fake), \
                mock.patch.object(pub, "_verify_apk_signature_dn", return_value="Signer #1 certificate DN: CN=Oh My Term Release"), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pub.main(["--repo-root", str(self.root)])
        self.assertEqual(code, 1)
        self.assertNotIn(token, out.getvalue())
        self.assertNotIn(token, err.getvalue())
        self.assertIn("***", err.getvalue())
        for args, seen_token in fake.calls:
            self.assertNotIn(token, " ".join(args))
            self.assertEqual(seen_token, token)

    def test_conflicting_gh_token_refused(self):
        env = dict(self.clean_env)
        env["GITHUB_TOKEN"] = "tok_a"
        env["GH_TOKEN"] = "tok_b"
        with mock.patch.dict(os.environ, env, clear=True), \
                self.assertRaisesRegex(pub.PublishError, "different values"):
            pub.check_github_env()

    def test_foreign_gh_host_refused(self):
        env = dict(self.clean_env)
        env["GITHUB_TOKEN"] = "tok_a"
        env["GH_HOST"] = "ghe.example.internal"
        with mock.patch.dict(os.environ, env, clear=True), \
                self.assertRaisesRegex(pub.PublishError, "GH_HOST"):
            pub.check_github_env()

    def test_dry_run_needs_no_token_and_uploads_nothing(self):
        fake = FakeGitHub()
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, self.family_env, clear=True), \
                mock.patch.object(pub, "run_gh", side_effect=fake), \
                mock.patch.object(pub, "_verify_apk_signature_dn", return_value="Signer #1 certificate DN: CN=Oh My Term Release"), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pub.main(["--repo-root", str(self.root), "--dry-run"])
        self.assertEqual(code, 0)
        self.assertEqual(fake.calls, [])
        for bucket in pub.COMPONENT_REPOS:
            self.assertIn(
                f"{len(self.expected_names(bucket))} assets for "
                f"{pub.component_repo(bucket)} tag "
                f"v{PROJECT if bucket in ('omts', 'omtn') else WEB_ASSETS if bucket == 'omta' else CLIENT}",
                out.getvalue(),
                bucket,
            )

    def test_sums_covers_every_asset_including_the_receipt_copy(self):
        """EVERY repo gets its own sums file covering its complete asset set
        (the omts one including the receipt copy), and `sha256sum -c` must
        accept each against a copy of that repo's tree."""
        fake = FakeGitHub()
        self.run_pub(fake)
        uploads = {}
        for repo, _tag, name, content in fake.uploaded():
            uploads.setdefault(repo, {})[name] = content
        bucket_of_repo = {pub.component_repo(b): b for b in pub.COMPONENT_REPOS}
        for repo, tag in self.expected_repo_tags().items():
            sums_bytes = uploads[repo][pub.SUMS_NAME]
            lines = sums_bytes.decode().splitlines(keepends=True)
            names = [line.split("  ", 1)[1].strip() for line in lines]
            self.assertEqual(
                names,
                sorted(self.expected_names(bucket_of_repo[repo])
                       - {pub.SUMS_NAME, release_manifest.MANIFEST_NAME}),
                repo,
            )
            # The manifest rides every bucket but is provably absent from
            # every sums file (by design — see release_manifest.py).
            self.assertNotIn(release_manifest.MANIFEST_NAME, names)
            if repo == pub.component_repo("omts"):
                self.assertIn(pub.receipt_asset_name(PROJECT), names)
            for line in lines:
                digest, name = line.strip().split("  ", 1)
                self.assertEqual(
                    digest, hashlib.sha256(uploads[repo][name]).hexdigest(),
                    f"{repo}: {name}")
            # sha256sum -c must accept the file against a copy of the tree.
            with tempfile.TemporaryDirectory() as check_dir:
                check = Path(check_dir)
                for name, content in uploads[repo].items():
                    (check / name).write_bytes(content)
                proc = subprocess.run(
                    ["sha256sum", "-c", pub.SUMS_NAME], cwd=check,
                    capture_output=True, text=True, check=False)
                self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                self.assertEqual(proc.stdout.count(": OK"), len(names), repo)

    def test_signed_channel_body_roundtrip(self):
        """Producer + validator roundtrip for the host-relative channel body
        (release#3): `make sign-omta` writes the SAME signed body as the
        versioned manifest, omta-update.json and the legacy Gitee alias, and
        `make validate-omta` requires bundle.url to be the bare bundle
        filename plus a byte-identical alias — with the same key, over the
        same bundle bytes."""
        validator = HERE / "validate-omta-release.py"
        builder = HERE / "build-omta-manifest.py"
        signer = HERE / "sign-manifest.sh"
        with tempfile.TemporaryDirectory() as tmpstr:
            dist = Path(tmpstr) / "dist"
            dist.mkdir()
            static = Path(tmpstr) / "static"
            for index, name in enumerate((
                "admin.html", "index.html", "native-confirm.html",
                "native-ssh-creds.html",
                "oauth-callback.html", "omt-mobile-icon.png", "onboarding.html",
                "terminal.html", "trusted-devices.html", "ui/omt-mobile-icon.png",
            )):
                write(static / name, f"asset-{index}-{name}".encode())
            bundle = dist / f"omta-v{WEB_ASSETS}.tar.gz"
            proc = subprocess.run(
                [sys.executable, str(HERE / "build-omta-bundle.py"),
                 "--source", str(static), "--output", str(bundle)],
                capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 0, proc.stderr)

            key = Path(tmpstr) / "release-key.pem"
            key.write_bytes(self.key_pem)

            def build(output, bundle_url=None):
                args = [sys.executable, str(builder), "--bundle", str(bundle),
                        "--version", WEB_ASSETS, "--built-at", "1785580800",
                        "--min-omtn-contract", "7",
                        "--next-pubkey-path", str(self.next_pubkey_path),
                        "--output", str(output)]
                if bundle_url:
                    args += ["--bundle-url", bundle_url]
                proc = subprocess.run(args, capture_output=True, text=True,
                                      check=False)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                return proc

            # sign-omta shape: one signed body under two names.
            version_manifest = dist / f"omta-v{WEB_ASSETS}.manifest.json"
            stable = dist / "omta-update.json"
            build(version_manifest)
            build(stable)
            for path in (version_manifest, stable):
                proc = subprocess.run([str(signer), str(key), str(path)],
                                      capture_output=True, text=True, check=False)
                self.assertEqual(proc.returncode, 0, proc.stderr)

            def validate(*extra):
                return subprocess.run(
                    [sys.executable, str(validator), "--dist-dir", str(dist),
                     "--pubkey-b64", self.pubkey_b64, *extra],
                    capture_output=True, text=True, check=False)

            # Happy path: the body verifies.
            # (bundle.url == bare filename is enforced by validate() itself,
            # not by a flag — it has pinned the relative form since day one.)
            self.assertEqual(validate().returncode, 0, proc.stderr)

            # An absolute URL (the pre-4.2.10 host-baked shape) is refused
            # by validate() core.
            absolute = (f"https://github.com/oh-my-term/release-omta/releases/"
                        f"download/v{WEB_ASSETS}/omta-v{WEB_ASSETS}.tar.gz")
            build(dist / "omta-update.json", absolute)
            subprocess.run([str(signer), str(key), str(dist / "omta-update.json")],
                           capture_output=True, text=True, check=False)
            proc = validate()
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("relative release filename", proc.stderr)
            # Tampering with the bundle invalidates the signed body too.
            (dist / "omta-update.json").write_bytes(version_manifest.read_bytes())
            bundle.write_bytes(b"tampered")
            proc = validate()
            self.assertNotEqual(proc.returncode, 0)

    def test_publication_gates(self):
        rules = (HERE.parent.parent / "packaging/core.mk").read_text()
        publish = rules.split("publish-github-release: validate-deploy-prebuilt", 1)[1]
        self.assertLess(publish.index("OMT_ENV_ROLE"), publish.index("publish-github-release.py"))
        self.assertLess(publish.index("deploy_key_family_gate.sh"), publish.index("publish-github-release.py"))
        self.assertIn("deploy-receipt.py verify", rules)


if __name__ == "__main__":
    unittest.main()

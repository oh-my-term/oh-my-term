"""Compute the dist/ file set that THIS release actually serves.

deploy-remote used to rsync versioned globs (dist/omtc-*, dist/omtn-*,
dist/omta-*, dist/install-*), which pushes every historical artifact still
sitting in the local dist/ — and nothing ever fetches old versions
(self-upgrade reads only metainfo.json / omta-update.json), so the deploy
host's disk fills until rsync dies mid-flight (2026-09-09 test env: the
globs walked the local 2.2G dist/ and wrote the remote to 100%).

This script derives the CURRENT-release payload from the signed catalogs
instead:

  - dist/metainfo.json: every ``binaries`` key (bare + .gz twins) + each
    entry's ``manifest`` + ``install_sh`` (+ its .sha256 sidecar), plus
    metainfo.json ITSELF (see STABLE_NAMES)
  - dist/omta-update.json: ``bundle.url`` + its inline-signed manifest
    (``omta-v<VER>.manifest.json``)
  - stable-name files: metainfo.json, omta-update.json

Optional per-env narrowing (2026-09-19: the dist channel is a legacy omtc
self-upgrade fallback; everything else updates from GitHub releases):

  --components omtc,omta,omtn[,omtn-desktop]

keeps only the named families (component_of()). ``omtn-desktop`` is the
omtn family NARROWED to the desktop bundles (omtn-desktop-*): an env that
mirrors omtn but not the mobile APK picks it instead of ``omtn``; plain
``omtn`` keeps meaning the WHOLE family (desktop + android).
Files whose serving channel
moved to GitHub entirely (launcher, install-v3 scripts, icon — see
GITHUB_CHANNEL_NAMES) never ship via dist regardless of the knob.

Fail-closed checks:
  - every payload entry must exist in dist/
  - any local dist/ file stamped with the CURRENT CLIENT / WEB_ASSETS /
    PROJECT version but NOT in the payload is an error — a new artifact
    family no catalog references would silently ship to no one. Exempt:
    deliberately unregistered opt-in artifacts (omtn-desktop-linux-*,
    see Makefile dist-desktop-linux-amd64), GitHub-channel-moved families,
    and files of components this env does not deploy.

Prints one dist/-relative filename per line — the rsync --files-from
input. Errors go to stderr; any check failure exits 2 without printing a
partial list.
"""
import json
import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
VERSION_RS = os.path.join(REPO_ROOT, "crates", "omt-common", "src", "version.rs")

# Artifacts that are deliberately NOT catalog-referenced: dist-desktop-
# linux-amd64 builds by hand with no installer consuming it (see Makefile),
# the omtn-android .aab is the Play-upload bundle (the served channel
# is the .apk, which stays catalog-checked), and the omtn-android R8
# mapping.txt is the Play-Console deobfuscation file — an operator artifact
# collected into dist/ by dist-mobile (6d63fd3) but shipped to no one.
def deliberately_unregistered(name):
    return name.startswith("omtn-desktop-linux-") or (
        name.startswith("omtn-android-")
        and (name.endswith(".aab") or name.endswith("-mapping.txt"))
    )


# Artifact families whose serving channel MOVED to GitHub releases (install
# scripts render GitHub URLs, omta downloads.js routes official-channel keys
# to the GitHub buckets, launcher ships gz-only via release-omtc). metainfo
# still lists some of them (the signed catalog is not re-signed per env), so
# the payload filter and the deploy gate must both know these dist/ copies
# are retired everywhere — not a per-env choice.
GITHUB_CHANNEL_NAMES = (
    "omtc-launcher-",
    "install-v",  # install-v3.sh/.ps1 stable names + install-v<PROJECT>.sh stamped
    "omt-mobile-icon.png",
)


def github_channel_moved(name):
    return name.startswith(GITHUB_CHANNEL_NAMES)


def component_of(name):
    """Which omtd_deploy knob owns a dist/ filename: 'omtc' | 'omta' |
    'omtn' | 'omtn-desktop' | None (stable bootstrap files served for every
    deployment). omtn-desktop-* resolves to the NARROW name so an env can
    mirror the desktop bundles without the android APK."""
    if name.startswith("omtc-launcher-"):
        return "omtc"  # retired from dist via GITHUB_CHANNEL_NAMES; family kept for the orphan check
    if name.startswith("omtc-"):
        return "omtc"
    if name.startswith("omta-"):
        return "omta"
    if name.startswith("omtn-desktop-"):
        return "omtn-desktop"
    if name.startswith("omtn-"):
        return "omtn"
    if name in ("install-v3.sh", "install-v3.ps1", "omt-mobile-icon.png"):
        return "omtc"
    if name == "omta-update.json":
        return "omta"  # points at the omta bundle; shipping it without the bundle is a dead manifest
    return None


def expand_components(components):
    """Resolve the omtn family hierarchy: selecting 'omtn' means the whole
    family, desktop bundles included."""
    expanded = set(components)
    if "omtn" in expanded:
        expanded.add("omtn-desktop")
    return expanded


def add_component_stables(payload, components):
    """Component-scoped stable names: files no catalog lists by name but the
    channel serves alongside their family."""
    if "omta" in components:
        # omta OTA server-channel manifest: only meaningful next to the
        # omta-v<VER>.tar.gz bundle it points at.
        payload.add("omta-update.json")


STABLE_NAMES = (
    # metainfo.json is served twice: at the nginx root (the omta download
    # modal and make check-deploy-consistency read it there) and INSIDE /dist,
    # because `omtc init --release-host <origin>/dist` bootstraps the legacy
    # upgrade channel from it. The dist copy ships whenever ANY component is
    # deployed — it is the channel pointer, not a component artifact.
    "metainfo.json",
    # The remaining stable names belong to the FULL channel inventory (the
    # no---components mode publish-github-release derives its bucket assets
    # from): install-v3.* are the GitHub channel's curl entry points and the
    # icon backs the omts-bucket deployment material. A --components run
    # drops them via GITHUB_CHANNEL_NAMES.
    "install-v3.sh",
    "install-v3.ps1",
    "omt-mobile-icon.png",
)


def read_versions():
    """CLIENT / WEB_ASSETS / PROJECT from version.rs (the bump gate keeps
    them authoritative; deploy_payload only needs them for the completeness
    cross-check)."""
    src = open(VERSION_RS, encoding="utf-8").read()
    versions = {}
    for name in ("CLIENT", "WEB_ASSETS", "PROJECT"):
        m = re.search(rf'pub const {name}: &str = "([^"]+)"', src)
        if not m:
            raise ValueError(f"version.rs: {name} not found")
        versions[name] = m.group(1)
    return versions


def catalog_names(metainfo, omta_update):
    """Files the signed catalogs reference (metainfo + omta-update), given
    the PARSED JSON documents. Pure on purpose: the pull-side mirror
    (sync_omtd_mirror.py) derives its fetch manifest from DOWNLOADED
    catalogs through this same function — one family-rule implementation,
    no dist/ directory needed."""
    names = set()
    for key, entry in metainfo.get("binaries", {}).items():
        names.add(key)
        manifest = entry.get("manifest")
        if manifest:
            names.add(manifest)
    install_sh = metainfo.get("install_sh")
    if install_sh:
        names.add(install_sh)
        names.add(install_sh + ".sha256")
    bundle_url = omta_update.get("bundle", {}).get("url")
    if bundle_url:
        names.add(bundle_url)
        # The inline-signed manifest drops the .tar.gz suffix:
        # omta-v3.70.9.tar.gz → omta-v3.70.9.manifest.json.
        names.add(re.sub(r"\.tar\.gz$", "", bundle_url) + ".manifest.json")
    return names


def catalog_payload(dist_dir):
    """Files the signed catalogs reference, read from a local dist/."""
    def load(name):
        with open(os.path.join(dist_dir, name), encoding="utf-8") as fh:
            return json.load(fh)
    return catalog_names(load("metainfo.json"), load("omta-update.json"))


def assemble_payload(catalog_files, project_version, components):
    """Payload assembly shared by the dist-dir CLI and the pull side:
    catalog references + stable names + the PROJECT-stamped convention
    files + component-scoped stables."""
    payload = set(catalog_files)
    payload.update(STABLE_NAMES)
    add_component_stables(payload, components)
    return payload


def narrow_payload(payload, components):
    """The --components filter: drop GitHub-channel-moved families and
    families this env does not deploy."""
    deployed = expand_components(components)
    return {
        name for name in payload
        if name
        and not github_channel_moved(name)
        and (component_of(name) in deployed or component_of(name) is None)
    }


def derive_pull_manifest(metainfo, omta_update, project_version, components):
    """The pull-side payload: what a mirror must fetch for THIS train given
    the (already downloaded + signature-verified) catalogs and the env's
    omtd_deploy component set. Same assembly + narrow filter as a
    --components run of the CLI — equivalence is pinned by
    test_deploy_payload.py's parity case."""
    return narrow_payload(
        assemble_payload(catalog_names(metainfo, omta_update),
                         project_version, components),
        components)


def main():
    args = sys.argv[1:]
    components = None
    components_was_passed = False
    dist_dir = None
    i = 0
    while i < len(args):
        if args[i] == "--components":
            if i + 1 >= len(args):
                print("deploy_payload.py: --components needs a value", file=sys.stderr)
                return 2
            components = {c.strip() for c in args[i + 1].split(",") if c.strip()}
            components_was_passed = True
            i += 2
            continue
        if dist_dir is None:
            dist_dir = args[i]
        i += 1
    if dist_dir is None:
        print("usage: deploy_payload.py <dist-dir> [--components omtc,omta,omtn]", file=sys.stderr)
        return 2
    dist_dir = dist_dir.rstrip("/") or "dist"
    if not components:
        # absent OR explicitly empty ([] / "") — the full channel either
        # way, matching load-env's and the gate's fallback so the deploy
        # list, receipt and gate can never disagree on what "empty" means.
        components = {"omtc", "omta", "omtn"}
        components_was_passed = False
    unknown = components - {"omtc", "omta", "omtn", "omtn-desktop"}
    if unknown:
        print(f"deploy_payload.py: unknown components: {sorted(unknown)}", file=sys.stderr)
        return 2
    versions = read_versions()
    deployed = expand_components(components)
    payload = assemble_payload(catalog_payload(dist_dir),
                               versions["PROJECT"], components)
    # The component filter IS the server-dist mode switch: with no explicit
    # --components the output stays the FULL channel inventory (installers,
    # launcher, icon included) — publish-github-release.py::derive_payload
    # calls exactly that to derive the GitHub bucket assets, and
    # install-v3.sh is the GitHub channel's curl entry point. Only an
    # explicit --components run (the deploy rsync / seed list) narrows the
    # set AND drops the GitHub-channel-moved families.
    if components_was_passed:
        payload = narrow_payload(payload, components)
    if "omta" in deployed:
        ver_cl = f"omta-v{versions['WEB_ASSETS']}.changelog.json"
        for cl_name in (ver_cl, "omta-changelog.json"):
            if os.path.isfile(os.path.join(dist_dir, cl_name)):
                payload.add(cl_name)

    missing = sorted(name for name in payload
                     if not os.path.isfile(os.path.join(dist_dir, name)))
    if missing:
        print("deploy_payload: referenced files missing from dist/:", file=sys.stderr)
        for name in missing:
            print(f"  {name}", file=sys.stderr)
        return 2

    # Completeness pin: a file stamped with a CURRENT version must be
    # catalog-referenced — unless its family is deliberately not deployed to
    # this env ([deployment] omtd_deploy) or its serving channel moved to
    # GitHub, in which case staying local is the expected shape.
    version_tags = tuple(f"v{v}" for v in versions.values())
    unregistered = []
    for entry in os.listdir(dist_dir):
        if entry in payload or deliberately_unregistered(entry) or github_channel_moved(entry):
            continue
        # Only a KNOWN family opted out via --components is exempt here —
        # an unknown prefix (component_of -> None) must keep failing the
        # completeness pin, else a new artifact family ships to no one
        # unnoticed (codex review P2#3).
        entry_component = component_of(entry)
        if entry_component is not None and entry_component not in deployed:
            continue
        path = os.path.join(dist_dir, entry)
        if not os.path.isfile(path):
            continue
        if any(tag in entry for tag in version_tags):
            unregistered.append(entry)
    if unregistered:
        print(
            "deploy_payload: dist/ holds CURRENT-release files"
            f" (versions {sorted(versions.values())}) that no catalog"
            " references — register them in metainfo.json/omta-update.json"
            " or extend deploy_payload.py:", file=sys.stderr,
        )
        for name in sorted(unregistered):
            print(f"  {name}", file=sys.stderr)
        return 2

    for name in sorted(payload):
        print(name)
    return 0


if __name__ == "__main__":
    sys.exit(main())

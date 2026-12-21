#!/usr/bin/env python3
"""Check the web version against Git tags and compare bundles with the published channel."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_VERSION_FILE = "crates/omt-common/src/version.rs"
OMTA_DIFF_PATHSPEC = "web/src"
# Test sources under web/src never reach the assembled page; a tests-only
# omta diff must not demand a WEB_ASSETS bump (mirrors check_versions.py's
# TEST_ONLY_PREFIXES exemption for the public repo).
TEST_ONLY_RE = re.compile(r"(__tests__/|\.test\.[cm]?[jt]s$|\.spec\.[cm]?[jt]s$)")
TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
GITHUB_API_BASE = "https://api.github.com"
OMTA_CHANNEL_REPO = "oh-my-term/release-omta"


def say(msg: str) -> None:
    print(f"check-web-assets-drift: {msg}")


def die(msg: str) -> None:
    print(f"check-web-assets-drift: FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", "-C", str(repo), *args], capture_output=True, text=True, check=check
    )


def parse_web_assets(text: str) -> str:
    m = re.search(r'^pub const WEB_ASSETS: &str = "([^"]+)";', text, re.M)
    if not m:
        die(f"could not parse WEB_ASSETS from version.rs")
    return m.group(1)


def version_tuple(v: str) -> tuple[int, ...]:
    try:
        return tuple(int(p) for p in v.split("."))
    except ValueError:
        return (0,)


def newest_train_tag(public_repo: Path) -> str | None:
    """Newest ``v<x.y.z>`` tag in the public repo, version-sorted (annotated
    tags and component tags like ``release-omtc@v1`` do not match)."""
    proc = git(public_repo, "tag", "-l", "v*")
    best: tuple[tuple[int, ...], str] | None = None
    for line in proc.stdout.splitlines():
        name = line.strip()
        m = TAG_RE.match(name)
        if not m:
            continue
        key = tuple(int(g) for g in m.groups())
        if best is None or key > best[0]:
            best = (key, name)
    return best[1] if best else None


def tag_exists(repo: Path, tag: str) -> bool:
    return git(repo, "rev-parse", "-q", "--verify", f"refs/tags/{tag}", check=False).returncode == 0


def tag_commit(repo: Path, tag: str) -> str:
    proc = git(repo, "rev-parse", f"refs/tags/{tag}^{{commit}}")
    return proc.stdout.strip()


def version_rs_at(repo: Path, ref: str, version_file: str) -> str:
    proc = git(repo, "show", f"{ref}:{version_file}", check=False)
    if proc.returncode != 0:
        die(f"{ref} has no {version_file} in {repo} — baseline unusable")
    return proc.stdout


def drift_files(omta_repo: Path, tag: str) -> list[str]:
    """web/src files changed between the train tag and the omta checkout's
    WORKING TREE (integrate-view copies the working tree, so uncommitted
    edits must count too)."""
    proc = git(omta_repo, "diff", "--name-only", tag, "--", OMTA_DIFF_PATHSPEC, check=False)
    if proc.returncode != 0:
        die(f"git diff {tag} -- {OMTA_DIFF_PATHSPEC} failed in {omta_repo}: {proc.stderr.strip()}")
    return [
        line.strip()
        for line in proc.stdout.splitlines()
        if line.strip() and not TEST_ONLY_RE.search(line.strip())
    ]


def cmd_pre_build(args: argparse.Namespace) -> int:
    repo_root = Path.cwd()
    version_file = args.version_file
    current_w = parse_web_assets((repo_root / version_file).read_text())
    if git(repo_root, "rev-parse", "--is-shallow-repository").stdout.strip() == "true":
        die("Fetch full history and tags before building a release")
    anchor = newest_train_tag(repo_root)
    if anchor is None:
        roots = git(repo_root, "rev-list", "--max-parents=0", "HEAD").stdout.splitlines()
        if len(roots) != 1:
            die("A single initial commit is required before the first release tag")
        anchor = roots[0]
    tag_w = parse_web_assets(version_rs_at(repo_root, anchor, version_file))
    say(f"anchor {anchor}: WEB_ASSETS was {tag_w}, tree carries {current_w}")

    if version_tuple(current_w) > version_tuple(tag_w):
        say(f"PASS: WEB_ASSETS {tag_w} -> {current_w} bumped this train; web/src edits are covered")
        return 0
    if version_tuple(current_w) < version_tuple(tag_w):
        die(f"WEB_ASSETS {current_w} is BELOW the {anchor} tag's {tag_w} — version monotonicity broken")

    files = drift_files(repo_root, anchor)
    if files:
        listing = "\n".join(f"  {f}" for f in files)
        die(
            f"omta web/src changed since train tag {anchor} but WEB_ASSETS is still {current_w} — "
            f"bump WEB_ASSETS (scripts/release/bump_version.py web-assets) or revert:\n{listing}"
        )
    say(f"PASS: web/src unchanged since train tag {anchor} with WEB_ASSETS {current_w}")
    return 0


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _fetch_json(url: str, timeout: float = 30.0) -> tuple[int, dict | None]:
    # A local test endpoint must not be routed through the ambient proxy.
    handlers = []
    if urllib.parse.urlsplit(url).hostname in ("127.0.0.1", "localhost", "::1"):
        handlers.append(urllib.request.ProxyHandler({}))
    opener = urllib.request.build_opener(*handlers)
    req = urllib.request.Request(
        url, headers={"Accept": "application/vnd.github+json", "User-Agent": "omt-drift-gate"}
    )
    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode())
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            return 404, None
        raise
    # Any other error (DNS, TLS, timeout, 5xx) propagates -> fail closed.


def cmd_post_bundle(args: argparse.Namespace) -> int:
    bundle = Path(args.bundle)
    if not bundle.is_file():
        die(f"bundle not found: {bundle}")
    current_w = parse_web_assets((Path.cwd() / args.version_file).read_text())

    api_base = args.channel_api_base
    url = f"{api_base.rstrip('/')}/repos/{OMTA_CHANNEL_REPO}/releases/tags/v{current_w}"
    try:
        status, release = _fetch_json(url)
    except Exception as exc:  # noqa: BLE001
        die(
            f"cannot query the published omta channel at {url}: {exc} — the byte compare is "
            "fail-closed; fix connectivity/proxy (api.github.com is non-CN) and re-run"
        )

    if status == 404:
        say(f"NOTE: release-omta@v{current_w} is not published yet — first publish for these bytes")
        return 0

    asset = next(
        (a for a in release.get("assets", []) if a.get("name") == bundle.name), None
    )
    digest = (asset or {}).get("digest") or ""
    if not digest.startswith("sha256:"):
        if asset is None:
            say(f"NOTE: release-omta@v{current_w} exists but carries no {bundle.name} asset yet — first publish for these bytes")
            return 0
        die(f"published asset {bundle.name} has no sha256 digest field on {api_base}")
    published = digest.removeprefix("sha256:")
    local = sha256_file(bundle)
    if published == local:
        say(f"PASS: bundle bytes match the published release-omta@v{current_w} asset (sha256 {local[:12]}…)")
        return 0
    die(
        f"omta-v{current_w} was ALREADY PUBLISHED with different bytes "
        f"(channel {published[:12]}…, this build {local[:12]}…) — one version carries one payload; "
        "bump WEB_ASSETS and respin the train (4.2.10 incident)"
    )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="WEB_ASSETS drift gate (fail-closed).")
    sub = ap.add_subparsers(dest="phase", required=True)

    pre = sub.add_parser("pre-build", help="Check web sources against the latest project tag")
    pre.add_argument("--version-file", default=DEFAULT_VERSION_FILE)
    pre.set_defaults(func=cmd_pre_build)

    post = sub.add_parser("post-bundle", help="published-channel byte compare (runs after dist-omta)")
    post.add_argument("--bundle", required=True)
    post.add_argument("--channel-api-base", default=GITHUB_API_BASE)
    post.add_argument("--version-file", default=DEFAULT_VERSION_FILE)
    post.set_defaults(func=cmd_post_bundle)

    args = ap.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())

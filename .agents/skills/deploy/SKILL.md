---
name: deploy
description: Prepare, sign, validate or publish Oh My Term release artifacts from a single checkout. Use for version bumps, release previews and channel publication. For installing or upgrading a running server use omts-deploy.
---

Work from the repository root. Identify the component, commit, target platform, channel and requested stopping point (build, sign, preview or publish). A build request permits local artifacts only. Keep signing keys and registry files outside the checkout.

## Choose a build

- For local binaries use `make build-omtc build-omts`. For the UI use `make check`. See [build dependencies](../../../docs/build.md).
- For omtn select the host-specific target in [packaging](../../../docs/packaging.md) and check its inputs in [native.mk](../../../packaging/native.mk). Distinguish Android dev APK, Play upload and Apple store builds. Do not submit a store build as part of packaging.
- For a release, check the candidate with `git status --short` and `git rev-parse HEAD`. Use a full checkout with tags. Check [component versions](../../../crates/omt-common/src/version.rs). Preview a UI bump with `python3 scripts/release/bump_version.py WEB_ASSETS --dry-run`. When a bump is requested, supply the actual component and release note via `--note KEY=TEXT`, remove `--dry-run` and inspect the diff. Never reuse a published version for changed bytes.

## Validate before distribution

1. Install locked web dependencies with `npm ci --prefix web`. Run `make check-web-assets-drift` and `make test-packaging`. The latter uses temporary test data and does not publish.
2. For an independent omta channel follow the key setup in [packaging](../../../docs/packaging.md). Use the matching public key in the shell. Run `make dist-omta validate-omta`. Check the reported version and signature. Keep the archive and its manifests together. The bundle is loaded by omtn.
3. For a full release, check the required targets and signing environment in [core.mk](../../../packaging/core.mk). Run `make dist-full`, then fill in both the English and Chinese changelogs in `dist/notes/*.md` (publication is refused if either is missing) and run `make sign-changelogs` to embed and sign the bilingual changelogs into `dist/metainfo.json` and `dist/omta-v<ver>.changelog.json` / `dist/omta-changelog.json` and refresh `dist/.deploy-ready.json`. Then run `make validate-deploy-prebuilt` on that same output and preview with `python3 scripts/release/publish-github-release.py --dry-run`. Check the planned repositories, tags and assets against the request. A partial build cannot validate a full release.

Only run `make publish-github-release` with explicit publication authorization for the destinations shown, matching production keys and access to the release repositories. Stop on a failed check or conflicting published artifact. Check the publisher's read-back results and report component versions, destinations and any steps left undone. Do not expose key material or tokens.

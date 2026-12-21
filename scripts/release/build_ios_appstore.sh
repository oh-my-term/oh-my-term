#!/usr/bin/env bash
# Build the omtn-ios App Store archive (and, when signing is configured, the
# exported .ipa) — issue #215 item 1.
#
# MUST run on a macOS host with Xcode + xcodegen + the aarch64-apple-ios rust
# target (see docs/guides/mobile-ios.md; the release toolchain notes live in
# ~/.config/oh-my-term/dev-env.md).
#
#   OMT_IOS_DEVELOPMENT_TEAM  (optional) Apple Team ID. With it the script
#                             exports a TestFlight-ready .ipa (the archive is
#                             always unsigned; -exportArchive does the signing
#                             via ExportOptions-appstore.plist + teamID).
#                             Without it only an unsigned smoke .xcarchive is
#                             produced — enough to prove the pipeline, not to
#                             upload.
#
#   OMT_ASC_KEY_PATH / OMT_ASC_KEY_ID / OMT_ASC_ISSUER_ID  (optional) App
#                             Store Connect API key. On a headless host the
#                             Xcode GUI session cannot answer the automatic-
#                             signing prompt ("User interaction is not
#                             allowed"); with the API key xcodebuild creates
#                             certificates/profiles and talks to ASC with no
#                             GUI. All three must be set together. The same
#                             key drives headless `altool --upload-app`.
#
# Product/policy notes:
#   - The omta bundle signature follows the normal release rules: a --release
#     build needs OMT_ALLOW_DEV_RELEASE_KEY=1 when only the dev key is present
#     (mobile-ios.md); App Store submissions should use the release key.
#   - The build number (CFBundleVersion) is NOT ours to pick: App Store
#     Connect reassigns it per upload via manageAppVersionAndBuildNumber in
#     ExportOptions-appstore.plist.
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
apple_dir="$repo_root/crates/omtn-android/gen/apple"
build_dir="$apple_dir/build"

team=${OMT_IOS_DEVELOPMENT_TEAM:-}

# ASC API key: all three must be set together for headless signing. The
# ${asc_auth_args[@]+…} guard is the bash-3.2-safe expansion (macOS ships
# 3.2; under set -u a plain "${arr[@]}" errors when the array is empty).
asc_auth_args=()
if [[ -n ${OMT_ASC_KEY_PATH:-}${OMT_ASC_KEY_ID:-}${OMT_ASC_ISSUER_ID:-} ]]; then
  : "${OMT_ASC_KEY_PATH:?set OMT_ASC_KEY_PATH when using the ASC API key}"
  : "${OMT_ASC_KEY_ID:?set OMT_ASC_KEY_ID when using the ASC API key}"
  : "${OMT_ASC_ISSUER_ID:?set OMT_ASC_ISSUER_ID when using the ASC API key}"
  [[ -f $OMT_ASC_KEY_PATH ]] || { echo "ERROR: OMT_ASC_KEY_PATH not found: $OMT_ASC_KEY_PATH" >&2; exit 1; }
  asc_auth_args=(
    -authenticationKeyPath "$OMT_ASC_KEY_PATH"
    -authenticationKeyID "$OMT_ASC_KEY_ID"
    -authenticationKeyIssuerID "$OMT_ASC_ISSUER_ID"
  )
fi

project_version=$(python3 - "$repo_root" <<'EOF'
import re, sys, pathlib
text = (pathlib.Path(sys.argv[1]) / "crates/omt-common/src/version.rs").read_text(encoding="utf-8")
print(re.search(r'pub const PROJECT: &str = "([^"]+)"', text).group(1))
EOF
)
echo "== omtn-ios App Store archive: PROJECT $project_version =="

# Everything downstream (make, cargo, cargo metadata) resolves against the
# repo root, not the caller's cwd.
cd "$repo_root"

# protoc must be on PATH for prost-build (brew installs to /opt/homebrew/bin),
# but /usr/bin must come FIRST: xcodebuild -exportArchive hardcodes
# /usr/bin/rsync (openrsync, -E = --extended-attributes) as the client and
# spawns the transfer server via PATH — with a Homebrew rsync 3.x ahead of
# /usr/bin the server rejects --extended-attributes and the ipa packaging
# step dies with "Copy failed" (2026-09-16 TestFlight attempt; fastlane
# issue #27962). Same openrsync on both ends keeps the flag understood.
case ":$PATH:" in
  "/usr/bin:"*) ;;
  *) export PATH="/usr/bin:/opt/homebrew/bin:$PATH" ;;
esac

for tool in cargo xcodegen xcodebuild; do
  command -v "$tool" >/dev/null || { echo "ERROR: $tool not on PATH" >&2; exit 1; }
done
rustup target list --installed 2>/dev/null | grep -qx "aarch64-apple-ios" || {
  echo "ERROR: rust target aarch64-apple-ios missing (rustup target add aarch64-apple-ios)" >&2
  exit 1
}

# The omta bundle sources must be current before build.rs packs them.
make assemble

echo "== cargo build --release --target aarch64-apple-ios =="
# tauri/custom-protocol is REQUIRED: without it tauri compiles in dev mode
# (cfg(dev)), the app tries to proxy to a dev server that doesn't exist on
# the device, and every page load dies with "Failed to request
# tauri://localhost/..." + a misleading local-network-permission hint
# (first TestFlight build was exactly this). `cargo tauri android build`
# injects the same feature automatically — the hand-rolled iOS pipeline
# must pass it explicitly.
# generate_context! embeds frontendDist ("../omta-loader") at compile time;
# the iOS app actually serves omta through the custom-scheme handler, so a
# placeholder satisfies the path check on checkouts where the loader was
# never generated (2026-09-16: fresh rig panicked without it).
mkdir -p "$repo_root/crates/omta-loader"
[[ -f $repo_root/crates/omta-loader/index.html ]] || \
  echo '<!doctype html><html><body></body></html>' > "$repo_root/crates/omta-loader/index.html"
# billing (2026-09-30): the App Store variant carries the StoreKit bridge
# and the concurrent terminal-stream quota — the paid funnel. There is no
# iOS "direct install" funnel, so EVERY archive/TestFlight build enables
# it (sandbox purchases are testable on TestFlight builds).
cargo build --release --target aarch64-apple-ios -p omtn-android --features tauri/custom-protocol,billing

# Resolve the target dir the same way the Makefile does — .cargo config or
# CARGO_TARGET_DIR can redirect it away from <repo>/target entirely
# (codex review round 1).
target_dir=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
libapp_src="$target_dir/aarch64-apple-ios/release/libomtn_android.a"
[[ -f $libapp_src ]] || { echo "ERROR: cargo artifact missing: $libapp_src" >&2; exit 1; }
# Artifact-level dev-mode gate (fail closed): tauri's proxy_dev_request is
# only compiled under cfg(dev). If it is present in the static lib, the
# custom-protocol feature did not reach the build (wrong flags, stale rig
# checkout, feature renamed...) and the app would ship the white-screen
# dev-proxy failure — refuse to package instead (2026-09-16 build 1).
if nm "$libapp_src" 2>/dev/null | grep -q proxy_dev_request; then
  echo "ERROR: libapp.a contains tauri dev-mode proxy symbols — " \
       "tauri/custom-protocol did not reach this build; refusing to package" >&2
  exit 1
fi
# Externals/ is gitignored — the directory may not exist on a fresh checkout.
mkdir -p "$apple_dir/Externals/arm64/release"
cp "$libapp_src" "$apple_dir/Externals/arm64/release/libapp.a"

echo "== xcodegen generate =="
(cd "$apple_dir" && xcodegen generate)

# The archive itself is ALWAYS unsigned: creating the iOS App Development
# certificate needs a local keypair + Xcode GUI interaction, which a headless
# host cannot answer ("User interaction is not allowed", 2026-09-16 TestFlight
# attempt). All signing happens at -exportArchive: with the ASC API key that
# step creates the Apple Distribution certificate and App Store profile and
# re-signs, no GUI involved.
archive_args=(
  -project "$apple_dir/omtn-android.xcodeproj"
  -scheme omtn-android_iOS
  # The xcodegen config name is lowercase; `-configuration Release` does NOT
  # match it and xcodebuild silently falls back to the scheme's debug config
  # (link then fails: Externals/arm64/release/libapp.a is never searched).
  -configuration release
  -destination 'generic/platform=iOS'
  -archivePath "$build_dir/omtn-ios.xcarchive"
  # Every upload needs a UNIQUE ascending build number: the project.yml
  # fallback is a constant "1", and the third TestFlight upload died with
  # ENTITY_ERROR.ATTRIBUTE.INVALID.DUPLICATE against existing build 1
  # (ASC's auto-renumbering is not dependable here). Epoch seconds are
  # always ascending and never collide.
  CURRENT_PROJECT_VERSION="$(date +%s)"
  archive
)
if [[ -n $team ]]; then
  echo "== xcodebuild archive (unsigned; export signs, team $team) =="
  xcodebuild "${archive_args[@]}" CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO
else
  echo "== xcodebuild archive (UNSIGNED smoke: OMT_IOS_DEVELOPMENT_TEAM not set) =="
  xcodebuild "${archive_args[@]}" CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO
fi

if [[ -z $team ]]; then
  echo
  echo "Smoke archive done: $build_dir/omtn-ios.xcarchive"
  echo "No Team ID configured — the TestFlight .ipa export was SKIPPED."
  echo "Set OMT_IOS_DEVELOPMENT_TEAM (and OMT_ASC_* on a headless host) to"
  echo "produce an uploadable ipa."
  exit 0
fi

# Render the team into the export options at build time — the checked-in
# plist stays generic, but an unsigned archive leaves exportArchive nothing
# to infer the team from, so teamID must be explicit.
export_plist="$build_dir/ExportOptions-appstore.plist"
mkdir -p "$build_dir"
cp "$apple_dir/ExportOptions-appstore.plist" "$export_plist"
plutil -replace teamID -string "$team" "$export_plist"

echo "== xcodebuild -exportArchive (signs with Apple Distribution, team $team) =="
xcodebuild \
  -exportArchive \
  -archivePath "$build_dir/omtn-ios.xcarchive" \
  -exportOptionsPlist "$export_plist" \
  -exportPath "$build_dir" \
  -allowProvisioningUpdates ${asc_auth_args[@]+"${asc_auth_args[@]}"}

ipa="$build_dir/Oh My Term.ipa"
[[ -f $ipa ]] || { echo "ERROR: export finished but $ipa not found" >&2; exit 1; }
mv "$ipa" "$build_dir/omtn-ios-v$project_version.ipa"
echo
echo "App Store ipa ready: $build_dir/omtn-ios-v$project_version.ipa"
echo "Upload via Transporter / altool / iTMSTransporter to App Store Connect."

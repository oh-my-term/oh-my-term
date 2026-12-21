#!/usr/bin/env bash
# Sign the omtn-mac (omtn-desktop macOS) .app bundle.
#
# Three tiers, driven by secrets injected via env (same pattern as the
# Android keystore vars — see ~/.config/oh-my-term/secrets/):
#
#   1. Developer ID (production): OMT_MACOS_PEM_PATH signs with a Developer
#      ID Application certificate under hardened runtime + the repo
#      entitlements file. Gatekeeper-clean on user Macs.
#   2. Developer ID + notarization: additionally set OMT_MACOS_ASC_* and the
#      bundle is submitted to Apple's notary service and stapled, so first
#      launch works even without a network check. Apple's notary queue is
#      normally fast but has known slow spells (>10 min); raise
#      OMT_MACOS_NOTARY_MAX_WAIT_SECONDS if a submission outlives the wait.
#   3. Ad-hoc (local dev fallback): no PEM configured — keeps the historical
#      behaviour but prints a loud warning; never acceptable for an omtd
#      release (Gatekeeper blocks ad-hoc bundles on machines that did not
#      build them).
#
# OMT_MACOS_PEM_PATH must be one PEM file holding the unencrypted private
# key, the Developer ID Application (leaf) certificate FIRST, then the
# issuing chain (Apple G2 intermediate). apple-codesign pairs "the first
# encountered certificate" with the signing key — a P12 cannot be used
# here: its bag iteration surfaces the intermediate first (verified for
# both openssl- and cryptography-exported stores, 2026-09-16), which makes
# rcodesign sign with "Developer ID Certification Authority" instead of
# the leaf, and Apple's notary then rejects the timestamp/chain.
set -euo pipefail

usage() {
  echo "usage: $0 <path-to-app-bundle> [--signing-record <path>]" >&2
}

app_bundle=""
signing_record=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --signing-record)
      [[ $# -ge 2 ]] || { usage; exit 64; }
      signing_record=$2
      shift 2
      ;;
    *)
      if [[ -z "$app_bundle" ]]; then
        app_bundle=$1
        shift
      else
        usage
        exit 64
      fi
      ;;
  esac
done
if [[ -z "$app_bundle" ]]; then
  usage
  exit 64
fi

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tool_root=${APPLE_CODESIGN_ROOT:-"$repo_root/target/apple-codesign-root"}
rcodesign_bin="$tool_root/bin/rcodesign"
code_resources_path="$app_bundle/Contents/_CodeSignature/CodeResources"
entitlements="$repo_root/scripts/release/macos-desktop.entitlements"

if [[ ! -d "$app_bundle" ]]; then
  echo "app bundle not found: $app_bundle" >&2
  exit 1
fi

# Misconfiguration guard, kept from the pre-refactor script and INDEPENDENT
# of the production gate below: notarization variables without a signing
# identity mean the operator intended a notarized build — silently falling
# back to ad-hoc would ship a Gatekeeper-blocked bundle with exit 0.
if [[ -z "${OMT_MACOS_PEM_PATH:-}" && -n "${OMT_MACOS_ASC_KEY_PATH:-}" ]]; then
  echo "ERROR: OMT_MACOS_ASC_KEY_PATH is set but OMT_MACOS_PEM_PATH is not —" >&2
  echo "notarization requires a Developer ID signature. Set OMT_MACOS_PEM_PATH," >&2
  echo "or unset the OMT_MACOS_ASC_* variables for an ad-hoc local build." >&2
  exit 1
fi

# Signing tier resolved ONCE, up front — it drives both the production gate
# below and the signing record this script leaves behind (merged into
# dist/omtn-desktop-macos.build.json by record_desktop_build.py, which
# publish-github-release.py checks: anything but developer-id+notarized is a
# hard error on the public channel).
if [[ -n "${OMT_MACOS_PEM_PATH:-}" ]]; then
  if [[ ! -f "$OMT_MACOS_PEM_PATH" ]]; then
    echo "ERROR: OMT_MACOS_PEM_PATH=$OMT_MACOS_PEM_PATH does not exist" >&2
    exit 1
  fi
  if [[ -n "${OMT_MACOS_ASC_KEY_PATH:-}" ]]; then
    signing_mode="developer-id+notarized"
  else
    signing_mode="developer-id"
  fi
else
  signing_mode="adhoc"
fi

# Production gate (P1 review fix): ad-hoc and un-notarized bundles are
# Gatekeeper-blocked on user machines, and the publisher refuses them on the
# public channel anyway — better to fail here, before any signing work.
# Default is UNSET so local/test builds keep the historical fallbacks.
if [[ "${OMT_REQUIRE_PRODUCTION_SIGNING:-}" == "1" && "$signing_mode" != "developer-id+notarized" ]]; then
  echo "================================================================" >&2
  if [[ "$signing_mode" == "adhoc" ]]; then
    echo "ERROR: OMT_REQUIRE_PRODUCTION_SIGNING=1 but OMT_MACOS_PEM_PATH is" >&2
    echo "not set — refusing to sign AD-HOC." >&2
  else
    echo "ERROR: OMT_REQUIRE_PRODUCTION_SIGNING=1 but OMT_MACOS_ASC_KEY_PATH" >&2
    echo "is not set — a Developer ID signature without notarization is not" >&2
    echo "a production artifact." >&2
  fi
  echo "Set OMT_MACOS_PEM_PATH + OMT_MACOS_ASC_* (see docs/reference/env-schema.md)" >&2
  echo "or unset OMT_REQUIRE_PRODUCTION_SIGNING for a local/test build." >&2
  echo "================================================================" >&2
  exit 1
fi

# The notarize feature (default upstream, adds app-store-connect/aws-sdk) is
# required for notary-submit; stripping it silently loses that capability.
if [[ ! -x "$rcodesign_bin" ]]; then
  cargo install apple-codesign --version 0.29.0 --locked --root "$tool_root"
fi

sign_args=()
if [[ "$signing_mode" != "adhoc" ]]; then
  sign_args+=(
    --pem-file "$OMT_MACOS_PEM_PATH"
    # Notarization requires an RFC3161 timestamp; pin Apple's TSA instead of
    # relying on the apple-codesign default.
    --timestamp-url http://timestamp.apple.com/ts01
    # Hardened runtime is mandatory for Developer ID notarization.
    --code-signature-flags runtime
    --entitlements-xml-file "$entitlements"
  )
  "$rcodesign_bin" sign "${sign_args[@]}" "$app_bundle"
else
  echo "================================================================" >&2
  echo "WARNING: OMT_MACOS_PEM_PATH is not set — signing AD-HOC." >&2
  echo "Ad-hoc bundles are BLOCKED by Gatekeeper on other machines." >&2
  echo "Do not publish this artifact through omtd." >&2
  echo "================================================================" >&2
  "$rcodesign_bin" sign "$app_bundle"
fi

if [[ ! -f "$code_resources_path" ]]; then
  echo "bundle signing did not produce $code_resources_path" >&2
  exit 1
fi

# Notarize + staple when App Store Connect API credentials are configured.
# Runs only after a Developer ID signature — Apple rejects notarization of
# non-Developer-ID artifacts.
if [[ "$signing_mode" == "developer-id+notarized" ]]; then
  : "${OMT_MACOS_ASC_KEY_ID:?set OMT_MACOS_ASC_KEY_ID}"
  : "${OMT_MACOS_ASC_ISSUER_ID:?set OMT_MACOS_ASC_ISSUER_ID}"
  api_key_json=$(mktemp "${TMPDIR:-/tmp}/omt-asc-key.XXXXXX.json")
  trap 'rm -f "$api_key_json"' EXIT
  "$rcodesign_bin" encode-app-store-connect-api-key \
    --output-path "$api_key_json" \
    "$OMT_MACOS_ASC_ISSUER_ID" \
    "$OMT_MACOS_ASC_KEY_ID" \
    "$OMT_MACOS_ASC_KEY_PATH"
  "$rcodesign_bin" notary-submit \
    --api-key-file "$api_key_json" \
    --max-wait-seconds "${OMT_MACOS_NOTARY_MAX_WAIT_SECONDS:-1200}" \
    --staple \
    "$app_bundle"
elif [[ "$signing_mode" == "developer-id" ]]; then
  echo "================================================================" >&2
  echo "WARNING: Developer ID signature applied but NOT notarized" >&2
  echo "(OMT_MACOS_ASC_KEY_PATH unset). Gatekeeper still blocks first" >&2
  echo "launch on machines without internet-based assessment." >&2
  echo "================================================================" >&2
fi

# Record what this bundle was signed with, AFTER notarization so the mode
# always reflects a completed pipeline (a slow notary queue must not leave a
# record that claims less than was shipped). Deleted again by
# record_desktop_build.py once the dist/ build record absorbed it.
if [[ -n "$signing_record" ]]; then
  mkdir -p "$(dirname "$signing_record")"
  notarized=false
  [[ "$signing_mode" == "developer-id+notarized" ]] && notarized=true
  printf '{"schema_version":1,"family":"omtn-desktop-macos","signing_mode":"%s","notarized":%s,"signed_at":"%s"}\n' \
    "$signing_mode" "$notarized" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$signing_record"
  echo "sign_desktop_macos_bundle: wrote $signing_record (mode $signing_mode)"
fi

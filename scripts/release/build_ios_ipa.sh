#!/usr/bin/env bash
# Build and production-sign dist/omtn-ios-v<PROJECT>.ipa from a Linux build host
# (driving the configured remote macOS rig for Xcode archive, then signing on
# THIS host with rcodesign + ~/.config/oh-my-term/secrets/ios-linux-signing/).
#
# Fail-closed production checks:
#   - Refuses OMT_ALLOW_DEV_RELEASE_KEY=1
#   - Requires OMTA_RELEASE_PUBKEY_B64 (or OMT_RELEASE_PUBKEY_B64) to be set
#   - Requires rcodesign and the full ios-linux-signing kit (dist.key,
#     apple_distribution.pem, profile.mobileprovision, entitlements.plist)
#   - Refuses dev-mode tauri proxy symbols (proxy_dev_request)
#   - Refuses development provisioning profiles (get-task-allow=true)
#   - Verifies _CodeSignature/CodeResources, embedded.mobileprovision,
#     CFBundleShortVersionString == PROJECT, and embedded release pubkey pin
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CONFIG_PATH="${OMT_MACOS_CROSS_CONFIG:-$HOME/.config/oh-my-term/macos-cross.toml}"
SIGN_DIR="${OMT_IOS_SIGN_DIR:-$HOME/.config/oh-my-term/secrets/ios-linux-signing}"

die() { echo "build_ios_ipa: ERROR: $*" >&2; exit 1; }

if [[ "${OMT_ALLOW_DEV_RELEASE_KEY:-0}" == "1" ]]; then
  die "OMT_ALLOW_DEV_RELEASE_KEY=1 is forbidden for production IPA builds"
fi

RELEASE_PUBKEY_B64="${OMTA_RELEASE_PUBKEY_B64:-${OMT_RELEASE_PUBKEY_B64:-}}"
[[ -n "$RELEASE_PUBKEY_B64" ]] || die "OMTA_RELEASE_PUBKEY_B64 / OMT_RELEASE_PUBKEY_B64 is required"

command -v rcodesign >/dev/null || die "rcodesign not found on PATH"
for f in dist.key apple_distribution.pem profile.mobileprovision entitlements.plist; do
  [[ -f "$SIGN_DIR/$f" ]] || die "missing signing material: $SIGN_DIR/$f"
done

# Fail closed if the provisioning profile is a development profile (get-task-allow=true).
python3 - "$SIGN_DIR/profile.mobileprovision" <<'PY'
import plistlib, re, sys
from pathlib import Path
raw = Path(sys.argv[1]).read_bytes()
m = re.search(rb"<plist.*</plist>", raw, re.S)
if not m:
    raise SystemExit("build_ios_ipa: ERROR: profile.mobileprovision has no embedded plist")
data = plistlib.loads(m.group(0))
ent = data.get("Entitlements") or {}
if ent.get("get-task-allow") is True:
    raise SystemExit("build_ios_ipa: ERROR: profile.mobileprovision is a development profile (get-task-allow=true)")
app_id = str(ent.get("application-identifier") or "")
if not app_id.endswith(".com.ohmyterm.mobile"):
    raise SystemExit(f"build_ios_ipa: ERROR: unexpected application-identifier in profile: {app_id!r}")
PY

PROJECT_VERSION="$(python3 - "$REPO_ROOT/crates/omt-common/src/version.rs" <<'PY'
import re, sys
from pathlib import Path
text = Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r'^pub const PROJECT: &str = "([^"]+)";', text, re.M)
if not m:
    raise SystemExit("build_ios_ipa: ERROR: PROJECT version not found")
print(m.group(1))
PY
)"

OUT_IPA="${1:-$REPO_ROOT/dist/omtn-ios-v${PROJECT_VERSION}.ipa}"

read_remote_cfg() {
  python3 - "$CONFIG_PATH" <<'PY'
import json, sys
from pathlib import Path
cfg = Path(sys.argv[1])
if not cfg.is_file():
    print("{}")
    raise SystemExit(0)
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib
data = tomllib.loads(cfg.read_text(encoding="utf-8"))
print(json.dumps({
    "remote_ssh": data.get("remote_ssh", ""),
    "remote_dir": data.get("remote_dir", "code/omt-mac-build"),
}))
PY
}

cfg_json="$(read_remote_cfg)"
remote_ssh="${OMT_IOS_RIG_SSH:-${OMT_MAC_RIG_SSH:-$(printf '%s' "$cfg_json" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("remote_ssh",""))')}}"
remote_base="${OMT_IOS_RIG_DIR:-code/omt-ios-build}"

[[ -n "$remote_ssh" ]] || die "no macOS build host configured (set OMT_IOS_RIG_SSH or remote_ssh in $CONFIG_PATH)"
if [[ -z "$remote_base" || "$remote_base" == /* || "$remote_base" == *..* || ! "$remote_base" =~ ^[A-Za-z0-9._/-]+$ ]]; then
  die "refusing unsafe remote_dir: $remote_base"
fi

# Ensure assembled web assets exist before syncing to the Mac rig.
[[ -f "$REPO_ROOT/web/static/terminal.html" ]] || die "web/static/terminal.html missing — run make assemble first"

run_id="ios-$$-$(date +%s)-${RANDOM:-0}"
remote_run="${remote_base}.runs/${run_id}"
remote_target="${remote_base}.target"
remote_lock="${remote_base}.lock"
q_run="$(printf '%q' "$remote_run")"
q_target="$(printf '%q' "$remote_target")"
q_lock="$(printf '%q' "$remote_lock")"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/omt-ios-ipa.XXXXXX")"
cleanup() {
  rm -rf "$STAGE"
  ssh -o BatchMode=yes "$remote_ssh" "rm -rf -- \"\$HOME/\"${q_run}" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "build_ios_ipa: building omtn-ios v${PROJECT_VERSION} archive on ${remote_ssh} (${remote_run})"
ssh -o BatchMode=yes "$remote_ssh" "mkdir -p -- \"\$HOME/\"${q_run}/src \"\$HOME/\"${q_target}"

rsync -az --delete --copy-links \
  --exclude target \
  --exclude .git \
  --exclude dist \
  --exclude tmp \
  --exclude '.product-source' \
  --exclude '.omt-*' \
  --exclude web/node_modules \
  --exclude 'crates/omtn-android/gen/android' \
  --exclude 'crates/omtn-android/gen/apple/build' \
  --exclude 'crates/omtn-android/gen/apple/Externals' \
  "$REPO_ROOT/" "${remote_ssh}:${remote_run}/src/"

BUILD_NO="$(date +%s)"
env_fwd="OMTA_RELEASE_PUBKEY_B64=$(printf '%q' "$RELEASE_PUBKEY_B64") OMT_ALLOW_DEV_RELEASE_KEY=0 OMT_IOS_BUILD_NO=$(printf '%q' "$BUILD_NO")"

ssh -o BatchMode=yes "$remote_ssh" \
  "${env_fwd} python3 - \"\$HOME/\"${q_lock} \"\$HOME/\"${q_run} \"\$HOME/\"${q_target}" <<'PY'
import fcntl, os, shutil, subprocess, sys
from pathlib import Path

lock_path = os.path.expanduser(sys.argv[1])
run_dir = Path(os.path.expanduser(sys.argv[2]))
target_dir = Path(os.path.expanduser(sys.argv[3]))
src_dir = run_dir / "src"
apple_dir = src_dir / "crates/omtn-android/gen/apple"

os.makedirs(os.path.dirname(lock_path) or ".", exist_ok=True)
with open(lock_path, "a+") as lf:
    fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
    env = os.environ.copy()
    env["PATH"] = f"/usr/bin:/opt/homebrew/bin:{os.path.expanduser('~')}/.cargo/bin:{env.get('PATH', '')}"
    env["CARGO_TARGET_DIR"] = str(target_dir)

    loader_dir = src_dir / "crates/omta-loader"
    loader_dir.mkdir(parents=True, exist_ok=True)
    loader_index = loader_dir / "index.html"
    if not loader_index.is_file():
        loader_index.write_text("<!doctype html><html><body></body></html>\n", encoding="utf-8")

    subprocess.run(
        [
            "cargo", "build", "--release",
            "--target", "aarch64-apple-ios",
            "-p", "omtn-android",
            "--features", "tauri/custom-protocol,billing",
        ],
        cwd=src_dir,
        env=env,
        check=True,
    )

    libapp = target_dir / "aarch64-apple-ios/release/libomtn_android.a"
    if not libapp.is_file():
        raise SystemExit(f"missing built library: {libapp}")
    nm = subprocess.run(["nm", str(libapp)], capture_output=True, text=True, check=False)
    if "proxy_dev_request" in nm.stdout:
        raise SystemExit("libomtn_android.a contains proxy_dev_request — tauri/custom-protocol missing")

    ext_dir = apple_dir / "Externals/arm64/release"
    ext_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(libapp, ext_dir / "libapp.a")

    subprocess.run(["xcodegen", "generate"], cwd=apple_dir, env=env, check=True)

    archive_path = apple_dir / "build/omtn-ios.xcarchive"
    if archive_path.exists():
        shutil.rmtree(archive_path)
    subprocess.run(
        [
            "xcodebuild",
            "-project", str(apple_dir / "omtn-android.xcodeproj"),
            "-scheme", "omtn-android_iOS",
            "-configuration", "release",
            "-destination", "generic/platform=iOS",
            "-archivePath", str(archive_path),
            f"CURRENT_PROJECT_VERSION={env['OMT_IOS_BUILD_NO']}",
            "archive",
            "CODE_SIGNING_ALLOWED=NO",
            "CODE_SIGNING_REQUIRED=NO",
        ],
        cwd=apple_dir,
        env=env,
        check=True,
    )
    app_dir = archive_path / "Products/Applications/Oh My Term.app"
    if not app_dir.is_dir():
        raise SystemExit(f"archive succeeded but {app_dir} missing")
PY

echo "build_ios_ipa: pulling unsigned Oh My Term.app from ${remote_ssh}"
rsync -az "${remote_ssh}:${remote_run}/src/crates/omtn-android/gen/apple/build/omtn-ios.xcarchive/Products/Applications/Oh My Term.app" "$STAGE/"
APP="$STAGE/Oh My Term.app"
[[ -d "$APP" ]] || die "Oh My Term.app missing after rsync"

echo "build_ios_ipa: signing with Apple Distribution via rcodesign"
cp "$SIGN_DIR/profile.mobileprovision" "$APP/embedded.mobileprovision"
rcodesign sign \
  --pem-file "$SIGN_DIR/dist.key" \
  --pem-file "$SIGN_DIR/apple_distribution.pem" \
  --entitlements-xml-file "$SIGN_DIR/entitlements.plist" \
  "$APP"

mkdir -p "$STAGE/Payload" "$(dirname "$OUT_IPA")"
mv "$APP" "$STAGE/Payload/"
TMP_IPA="$STAGE/omtn-ios-v${PROJECT_VERSION}.ipa"
( cd "$STAGE" && zip -qr "$TMP_IPA" Payload )

python3 - "$TMP_IPA" "$PROJECT_VERSION" "$RELEASE_PUBKEY_B64" <<'PY'
import base64, plistlib, re, sys, zipfile
from pathlib import Path

ipa_path, expect_ver, pubkey_b64 = Path(sys.argv[1]), sys.argv[2], sys.argv[3].strip()
raw_key = base64.b64decode(pubkey_b64, validate=True)
forms = [pubkey_b64.encode(), raw_key, raw_key[:16]]

with zipfile.ZipFile(ipa_path, "r") as zf:
    names = set(zf.namelist())
    if "Payload/Oh My Term.app/_CodeSignature/CodeResources" not in names:
        raise SystemExit("build_ios_ipa: ERROR: IPA missing _CodeSignature/CodeResources")
    if "Payload/Oh My Term.app/embedded.mobileprovision" not in names:
        raise SystemExit("build_ios_ipa: ERROR: IPA missing embedded.mobileprovision")
    info = plistlib.loads(zf.read("Payload/Oh My Term.app/Info.plist"))
    actual_ver = str(info.get("CFBundleShortVersionString") or "")
    if actual_ver != expect_ver:
        raise SystemExit(f"build_ios_ipa: ERROR: IPA version {actual_ver!r} != expected {expect_ver!r}")
    prov_raw = zf.read("Payload/Oh My Term.app/embedded.mobileprovision")
    m = re.search(rb"<plist.*</plist>", prov_raw, re.S)
    if not m or plistlib.loads(m.group(0)).get("Entitlements", {}).get("get-task-allow") is True:
        raise SystemExit("build_ios_ipa: ERROR: IPA carries invalid or development provisioning profile")
    found_key = False
    for entry in names:
        if entry.endswith("/"):
            continue
        blob = zf.read(entry)
        if any(f in blob for f in forms):
            found_key = True
            break
    if not found_key:
        raise SystemExit("build_ios_ipa: ERROR: IPA does not embed expected release pubkey pin")
print(f"build_ios_ipa: verified {ipa_path.name} (version={actual_ver}, signed, prod pin present)")
PY

mv -f "$TMP_IPA" "$OUT_IPA"
echo "build_ios_ipa: wrote $OUT_IPA"

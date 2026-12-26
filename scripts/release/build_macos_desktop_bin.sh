#!/usr/bin/env bash
# Build the omtn-desktop macOS arm64 binary — preferring the configured remote
# native Mac build host (OMT_MAC_RIG_SSH or `remote_ssh` in
# ~/.config/oh-my-term/macos-cross.toml) and falling back to the local osxcross
# toolchain only when no remote Mac host is configured.
set -euo pipefail

OUT_BIN="${1:?usage: build_macos_desktop_bin.sh <output-binary-path>}"
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CONFIG_PATH="${OMT_MACOS_CROSS_CONFIG:-$HOME/.config/oh-my-term/macos-cross.toml}"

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
data = tomllib.loads(cfg.read_text())
print(json.dumps({
    "remote_ssh": data.get("remote_ssh", ""),
    "remote_dir": data.get("remote_dir", "code/omt-mac-build"),
    "env_script": data.get("env_script", ""),
}))
PY
}

cfg_json="$(read_remote_cfg)"
remote_ssh="${OMT_MAC_RIG_SSH:-$(printf '%s' "$cfg_json" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("remote_ssh",""))')}"
remote_dir="${OMT_MAC_RIG_DIR:-$(printf '%s' "$cfg_json" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("remote_dir","code/omt-mac-build"))')}"

mkdir -p "$(dirname "$OUT_BIN")"

if [ -n "$remote_ssh" ]; then
  if [[ -z "$remote_dir" || "$remote_dir" == /* || "$remote_dir" == *..* || ! "$remote_dir" =~ ^[A-Za-z0-9._/-]+$ ]]; then
    echo "build_macos_desktop_bin: refusing unsafe remote_dir: ${remote_dir}" >&2
    exit 1
  fi
  run_id="desktop-$$-$(date +%s)-${RANDOM:-0}"
  remote_run="${remote_dir}.runs/${run_id}"
  remote_target="${remote_dir}.target"
  remote_lock="${remote_dir}.lock"
  q_run="$(printf '%q' "$remote_run")"
  q_target="$(printf '%q' "$remote_target")"
  q_lock="$(printf '%q' "$remote_lock")"
  tmp_out="$(mktemp "$(dirname "$OUT_BIN")/.omtn-desktop.XXXXXX")"
  cleanup_desktop_remote() {
    rm -f "$tmp_out"
    ssh -o BatchMode=yes "$remote_ssh" "rm -rf -- \"\$HOME/\"${q_run}" >/dev/null 2>&1 || true
  }
  trap cleanup_desktop_remote EXIT

  echo "build_macos_desktop_bin: building omtn-desktop natively on ${remote_ssh} (${remote_run})" >&2
  ssh -o BatchMode=yes "$remote_ssh" "mkdir -p -- \"\$HOME/\"${q_run}/src \"\$HOME/\"${q_target}"

  # Omit --protect-args (-s): macOS ships openrsync (protocol 29) which rejects -s;
  # remote_dir is already restricted to [A-Za-z0-9._/-]+ above.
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
    "$REPO_ROOT/" "${remote_ssh}:${remote_run}/src/"

  env_fwd=""
  for v in OMTA_RELEASE_PUBKEY_B64 OMT_ALLOW_DEV_RELEASE_KEY OMT_MAC_APP_STORE OMT_OMTN_VERSION OMT_WEB_ASSETS_VERSION; do
    if [ -n "${!v:-}" ]; then
      env_fwd+="${v}=$(printf '%q' "${!v}") "
    fi
  done

  ssh -o BatchMode=yes "$remote_ssh" \
    "${env_fwd}python3 - \"\$HOME/\"${q_lock} \"\$HOME/\"${q_run} \"\$HOME/\"${q_target}" <<'PY'
import fcntl, os, shutil, subprocess, sys
lock_path = os.path.expanduser(sys.argv[1])
run_dir = os.path.expanduser(sys.argv[2])
target_dir = os.path.expanduser(sys.argv[3])
os.makedirs(os.path.dirname(lock_path) or ".", exist_ok=True)
with open(lock_path, "a+") as lf:
    fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
    env = os.environ.copy()
    env["PATH"] = f"{os.path.expanduser('~')}/.cargo/bin:/opt/homebrew/bin:{env.get('PATH', '')}"
    env["CARGO_TARGET_DIR"] = target_dir
    built = os.path.join(target_dir, "aarch64-apple-darwin", "release", "omtn-desktop")
    if os.path.exists(built):
        os.unlink(built)
    subprocess.run(
        [
            "cargo", "build", "--release", "-p", "omtn-desktop",
            "--target", "aarch64-apple-darwin", "--features", "tauri/custom-protocol",
        ],
        cwd=os.path.join(run_dir, "src"),
        env=env,
        check=True,
    )
    if not (os.path.isfile(built) and os.access(built, os.X_OK)):
        raise SystemExit("built omtn-desktop binary missing or not executable")
    shutil.copy2(built, os.path.join(run_dir, "omtn-desktop.out"))
PY

  rsync -az "${remote_ssh}:${remote_run}/omtn-desktop.out" "$tmp_out"
  file "$tmp_out" | grep -q 'Mach-O 64-bit.*arm64'
  chmod 755 "$tmp_out"
  mv -f "$tmp_out" "$OUT_BIN"
  exit 0
fi

env_script="$(printf '%s' "$cfg_json" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("env_script",""))')"
env_script="${env_script:-$HOME/toolchains/macos-cross/env/aarch64-apple-darwin.sh}"
target_dir="$(cd "$REPO_ROOT" && cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
built_bin="${target_dir}/aarch64-apple-darwin/release/omtn-desktop"
rm -f "$built_bin"
bash -lc "source '$env_script' && cd '$REPO_ROOT' && cargo build --release -p omtn-desktop --target aarch64-apple-darwin --features tauri/custom-protocol"
test -x "$built_bin"
file "$built_bin" | grep -q 'Mach-O 64-bit.*arm64'
if [ "$(realpath "$built_bin")" != "$(realpath -m "$OUT_BIN")" ]; then
  tmp_out="$(mktemp "$(dirname "$OUT_BIN")/.omtn-desktop.XXXXXX")"
  cp "$built_bin" "$tmp_out"
  chmod 755 "$tmp_out"
  mv -f "$tmp_out" "$OUT_BIN"
fi

#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# Default operator config path: ~/.config/oh-my-term/macos-cross.toml
CONFIG_PATH="${OMT_MACOS_CROSS_CONFIG:-$HOME/.config/oh-my-term/macos-cross.toml}"
VERSION="$(
  sed -n 's/^pub const CLIENT: &str = "\([^"]*\)".*/\1/p' \
    "$REPO_ROOT/crates/omt-common/src/version.rs"
)"

log() {
  printf '%s\n' "$*" >&2
}

read_config_json() {
  python3 - "$CONFIG_PATH" <<'PY'
import json
import sys
from pathlib import Path

cfg = Path(sys.argv[1])
if not cfg.is_file():
    print(json.dumps({"mode": "missing"}))
    raise SystemExit(0)

try:
    raw = cfg.read_text()
except Exception as exc:
    print(json.dumps({"mode": "read_error", "error": str(exc)}))
    raise SystemExit(0)

try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib

try:
    data = tomllib.loads(raw)
except Exception as exc:
    print(json.dumps({"mode": "parse_error", "error": str(exc)}))
    raise SystemExit(0)

print(
    json.dumps(
        {
            "mode": "ok",
            "enabled": bool(data.get("enabled", False)),
            "root": data.get("root", ""),
            "env_script": data.get("env_script", ""),
            "remote_ssh": data.get("remote_ssh", ""),
            "remote_dir": data.get("remote_dir", "code/omt-mac-build"),
        }
    )
)
PY
}

json_field() {
  local field="$1"
  python3 -c "import json,sys; print(json.load(sys.stdin).get('$field', ''))"
}

current_ref() {
  git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD
}

current_sha() {
  git -C "$REPO_ROOT" rev-parse HEAD
}

latest_success_run_id() {
  local ref="$1"
  local sha="$2"
  gh run list --workflow macos-binaries.yml \
    --branch "$ref" \
    --commit "$sha" \
    --status success \
    --limit 1 \
    --json databaseId \
    --jq '.[0].databaseId // ""'
}

dispatch_and_wait_run_id() {
  local ref="$1"
  local sha="$2"
  gh workflow run macos-binaries.yml --ref "$ref" >&2

  local run_id=""
  local _i
  for _i in $(seq 1 20); do
    run_id="$(
      gh run list --workflow macos-binaries.yml \
        --branch "$ref" \
        --commit "$sha" \
        --event workflow_dispatch \
        --limit 1 \
        --json databaseId \
        --jq '.[0].databaseId // ""'
    )"
    if [ -n "$run_id" ]; then
      break
    fi
    sleep 3
  done

  test -n "$run_id" || {
    log "acquire-darwin-artifacts: could not discover dispatched workflow run"
    return 1
  }

  gh run watch "$run_id" --exit-status >&2
  printf '%s\n' "$run_id"
}

download_github_artifacts() {
  local run_id="$1"
  local download_dir
  download_dir="$(mktemp -d)"

  if ! gh run download "$run_id" --name omtc-darwin-arm64 --dir "$download_dir"; then
    rm -rf "$download_dir"
    return 1
  fi

  test -s "$download_dir/omtc-darwin-arm64-v${VERSION}" || {
    log "acquire-darwin-artifacts: downloaded artifact missing omtc-darwin-arm64-v${VERSION}"
    rm -rf "$download_dir"
    return 1
  }

  cp -f "$download_dir/omtc-darwin-arm64-v${VERSION}" \
    "$REPO_ROOT/dist/omtc-darwin-arm64-v${VERSION}"
  rm -rf "$download_dir"
}

fallback_github() {
  local reason="$1"
  local ref
  local sha
  ref="${OMT_MACOS_GH_REF:-$(current_ref)}"
  sha="$(current_sha)"
  log "acquire-darwin-artifacts: falling back to GitHub Actions: $reason"

  mkdir -p "$REPO_ROOT/dist"

  local run_id
  run_id="$(latest_success_run_id "$ref" "$sha")"
  if [ -z "$run_id" ]; then
    run_id="$(dispatch_and_wait_run_id "$ref" "$sha")"
  fi

  test -n "$run_id" || {
    log "acquire-darwin-artifacts: no successful macOS workflow run available"
    return 1
  }

  download_github_artifacts "$run_id"
}

build_local() {
  local root="$1"
  local env_script="$2"
  local final_out="$REPO_ROOT/dist/omtc-darwin-arm64-v${VERSION}"
  local tmp_out=""
  local target_dir=""

  # Note: build_local is invoked inside `if ! build_local ...`, which disables
  # `set -e` in bash. Every command below must explicitly propagate errors.
  test -d "$root" || return 1
  test -r "$env_script" || return 1

  # shellcheck disable=SC1090
  source "$env_script" || return 1

  mkdir -p "$REPO_ROOT/dist" || return 1

  target_dir="$(
    cd "$REPO_ROOT" &&
      cargo metadata --format-version 1 --no-deps |
        python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])'
  )" || return 1
  [ -n "$target_dir" ] || return 1

  # Remove any stale previous build binary BEFORE compiling so a failed build
  # can never silently hand back an older release artifact.
  rm -f "$target_dir/aarch64-apple-darwin/release/omtc" || return 1

  (
    cd "$REPO_ROOT" &&
      cargo build --release -p omtc --target aarch64-apple-darwin
  ) || return 1

  test -x "$target_dir/aarch64-apple-darwin/release/omtc" || return 1
  tmp_out="$(mktemp "$REPO_ROOT/dist/.omtc-darwin-arm64-v${VERSION}.XXXXXX")" || return 1
  cp "$target_dir/aarch64-apple-darwin/release/omtc" "$tmp_out" || { rm -f "$tmp_out"; return 1; }
  file "$tmp_out" | grep -q 'Mach-O 64-bit.*arm64' || { rm -f "$tmp_out"; return 1; }
  chmod 755 "$tmp_out" || { rm -f "$tmp_out"; return 1; }
  mv -f "$tmp_out" "$final_out" || { rm -f "$tmp_out"; return 1; }
}

build_remote_mac() {
  local remote_ssh="$1"
  local remote_dir="${2:-code/omt-mac-build}"
  local final_out="$REPO_ROOT/dist/omtc-darwin-arm64-v${VERSION}"
  local tmp_out=""
  local run_id="run-$$-$(date +%s)-${RANDOM:-0}"
  local remote_run="${remote_dir}.runs/${run_id}"
  local remote_target="${remote_dir}.target"
  local remote_lock="${remote_dir}.lock"
  local q_run q_target q_lock

  if [[ -z "$remote_dir" || "$remote_dir" == /* || "$remote_dir" == *..* || ! "$remote_dir" =~ ^[A-Za-z0-9._/-]+$ ]]; then
    log "acquire-darwin-artifacts: refusing unsafe remote_dir: ${remote_dir}"
    return 1
  fi
  q_run="$(printf '%q' "$remote_run")"
  q_target="$(printf '%q' "$remote_target")"
  q_lock="$(printf '%q' "$remote_lock")"

  mkdir -p "$REPO_ROOT/dist" || return 1
  tmp_out="$(mktemp "$REPO_ROOT/dist/.omtc-darwin-arm64-v${VERSION}.XXXXXX")" || return 1
  cleanup_remote() {
    rm -f "$tmp_out"
    ssh -o BatchMode=yes "$remote_ssh" "rm -rf -- \"\$HOME/\"${q_run}" >/dev/null 2>&1 || true
  }

  log "acquire-darwin-artifacts: building omtc darwin-arm64 natively on ${remote_ssh} (${remote_run})"

  ssh -o BatchMode=yes "$remote_ssh" "mkdir -p -- \"\$HOME/\"${q_run}/src \"\$HOME/\"${q_target}" \
    || { cleanup_remote; return 1; }

  # Exclude `.product-source` (integrate-view symlink to raw product worktree)
  # and local scratch dirs so non-build files never leave the build host.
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
    "$REPO_ROOT/" "${remote_ssh}:${remote_run}/src/" || { cleanup_remote; return 1; }

  # Serialize access to the shared incremental CARGO_TARGET_DIR via OS flock,
  # delete any stale binary before compiling, and stage the fresh output inside
  # this run's isolated remote directory before unlocking.
  ssh -o BatchMode=yes "$remote_ssh" \
    "python3 - \"\$HOME/\"${q_lock} \"\$HOME/\"${q_run} \"\$HOME/\"${q_target} $(printf '%q' "${OMT_CLIENT_VERSION:-}")" <<'PY' \
    || { cleanup_remote; return 1; }
import fcntl, os, shutil, subprocess, sys
lock_path = os.path.expanduser(sys.argv[1])
run_dir = os.path.expanduser(sys.argv[2])
target_dir = os.path.expanduser(sys.argv[3])
client_ver = sys.argv[4] if len(sys.argv) > 4 else ""
os.makedirs(os.path.dirname(lock_path) or ".", exist_ok=True)
with open(lock_path, "a+") as lf:
    fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
    env = os.environ.copy()
    env["PATH"] = f"{os.path.expanduser('~')}/.cargo/bin:/opt/homebrew/bin:{env.get('PATH', '')}"
    env["CARGO_TARGET_DIR"] = target_dir
    if client_ver:
        env["OMT_CLIENT_VERSION"] = client_ver
    else:
        env.pop("OMT_CLIENT_VERSION", None)
    built = os.path.join(target_dir, "aarch64-apple-darwin", "release", "omtc")
    if os.path.exists(built):
        os.unlink(built)
    subprocess.run(
        ["cargo", "build", "--release", "-p", "omtc", "--target", "aarch64-apple-darwin"],
        cwd=os.path.join(run_dir, "src"),
        env=env,
        check=True,
    )
    if not (os.path.isfile(built) and os.access(built, os.X_OK)):
        raise SystemExit("built omtc binary missing or not executable")
    shutil.copy2(built, os.path.join(run_dir, "omtc.out"))
PY

  rsync -az "${remote_ssh}:${remote_run}/omtc.out" "$tmp_out" || { cleanup_remote; return 1; }

  file "$tmp_out" | grep -q 'Mach-O 64-bit.*arm64' || { cleanup_remote; return 1; }
  chmod 755 "$tmp_out" || { cleanup_remote; return 1; }
  mv -f "$tmp_out" "$final_out" || { cleanup_remote; return 1; }
  ssh -o BatchMode=yes "$remote_ssh" "rm -rf -- \"\$HOME/\"${q_run}" >/dev/null 2>&1 || true
}

cfg_json="$(read_config_json)"
mode="$(printf '%s' "$cfg_json" | json_field mode)"

remote_ssh="${OMT_MAC_RIG_SSH:-}"
remote_dir="${OMT_MAC_RIG_DIR:-code/omt-mac-build}"
if [ -z "$remote_ssh" ] && [ "$mode" = "ok" ]; then
  remote_ssh="$(printf '%s' "$cfg_json" | json_field remote_ssh)"
  cfg_remote_dir="$(printf '%s' "$cfg_json" | json_field remote_dir)"
  if [ -n "$cfg_remote_dir" ]; then
    remote_dir="$cfg_remote_dir"
  fi
fi

if [ -n "$remote_ssh" ]; then
  if build_remote_mac "$remote_ssh" "$remote_dir"; then
    log "acquire-darwin-artifacts: built natively on remote macOS host ${remote_ssh}"
    exit 0
  fi
  fallback_github "remote_mac_build_failed"
  exit 0
fi

if [ "$mode" != "ok" ]; then
  fallback_github "$mode"
  exit 0
fi

enabled="$(printf '%s' "$cfg_json" | json_field enabled)"
root="$(printf '%s' "$cfg_json" | json_field root)"
env_script="$(printf '%s' "$cfg_json" | json_field env_script)"

case "$root" in
  /*) ;;
  *)
    fallback_github "root_not_absolute"
    exit 0
    ;;
esac

case "$env_script" in
  /*) ;;
  *)
    fallback_github "env_script_not_absolute"
    exit 0
    ;;
esac

if [ "$enabled" != "True" ] && [ "$enabled" != "true" ] && [ "$enabled" != "1" ]; then
  fallback_github "disabled"
  exit 0
fi

if ! build_local "$root" "$env_script"; then
  fallback_github "local_build_failed"
  exit 0
fi

log "acquire-darwin-artifacts: using local macOS cross-compile toolchain"

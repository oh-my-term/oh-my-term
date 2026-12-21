# Oh My Term — SSH-install channel A (gitea oh-my-term#5).
# Rendered and fed via stdin to `bash -s` on the target by omtn. This
# script is SECRET-FREE: the reg token never appears here — it travels on
# a second exec channel straight into `omtc register --stdin-creds`.
# Substitution points (rendered by script.rs after strict charset checks):
#   <TASK_DIR>  private 0700 staging dir under $HOME/.omt (SFTP target)
#   <PKG_NAME>  omtc-<os>-<arch>-v<version>.gz artifact file name
#   <PKG_SHA256>  64-hex sha256 omtn verified the signed manifest against
#   <OMTC_VERSION>  version string (display only)
# Stage protocol (machine-parsed by omtn): lines of the exact shape
#   OMT:STAGE <name> ok
#   OMT:STAGE <name> fail
# Anything else is human-facing chatter. No set -x anywhere: xtrace would
# echo every expansion to stderr.
set -euo pipefail

TASK_DIR='@@TASK_DIR@@'
PKG_NAME='@@PKG_NAME@@'
PKG_SHA256='@@PKG_SHA256@@'
OMTC_VERSION='@@OMTC_VERSION@@'

stage() { printf 'OMT:STAGE %s %s\n' "$1" "$2"; }
note()  { printf '[omt-ssh-install] %s\n' "$1"; }

fail() { stage "$1" fail; exit 1; }

# --- environment preflight -------------------------------------------------
command -v gunzip >/dev/null 2>&1 || { note "missing tool: gunzip"; fail preflight; }
# Linux: sha256sum. macOS: shasum -a 256.
if ! command -v sha256sum >/dev/null 2>&1; then
    command -v shasum >/dev/null 2>&1 || { note "missing tool: sha256sum/shasum"; fail preflight; }
fi

hash_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

# --- package verification --------------------------------------------------
PKG_PATH="$TASK_DIR/$PKG_NAME"
[ -f "$PKG_PATH" ] || { note 'package not found on target'; fail package-verify; }
GOT_SHA="$(hash_file "$PKG_PATH")"
# Compare without echoing either value: a mismatch line prints only the
# stage, never the hashes.
if [ "$GOT_SHA" != "$PKG_SHA256" ]; then
    note 'package hash mismatch'
    fail package-verify
fi
stage package-verify ok

# --- unpack + atomic install ------------------------------------------------
INSTALL_DIR="$HOME/.omt"
CLIENT="$INSTALL_DIR/omtc"
mkdir -p "$INSTALL_DIR"
chmod 0700 "$INSTALL_DIR"
NEW="$TASK_DIR/omtc.incoming"
gunzip -c "$PKG_PATH" > "$NEW" || fail unpack
chmod 0700 "$NEW"
# Move within the same directory tree first so the final rename into
# ~/.omt stays on one filesystem (rename is atomic; cp would not be).
DEST_NEW="$INSTALL_DIR/.omtc.new.$$"
cp -f "$NEW" "$DEST_NEW" || fail unpack
chmod 0755 "$DEST_NEW"
mv -f "$DEST_NEW" "$CLIENT" || fail unpack
stage binary-install ok
note "installed $CLIENT ($OMTC_VERSION)"

# Cleanup staging: the gz and the unpacked copy are no longer needed. The
# directory itself is removed at the end of the task by channel B's script.
rm -f "$NEW"
stage channel-a done

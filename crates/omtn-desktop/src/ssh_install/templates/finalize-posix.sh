# Oh My Term — SSH-install channel B (gitea oh-my-term#5).
# Rendered into `bash -c "<this>"` on a SECOND exec channel by omtn, right
# after channel A installed the binary. Stdin of this channel carries the
# registration credentials as one JSON line — consumed by
# `omtc register --stdin-creds` and by nothing else (bash -c never reads
# stdin for its script).
#
# QUOTING CONTRACT: this script is spliced inside a single-quoted bash -c
# argument, so it must contain NO single-quote characters at all. Every
# literal below uses double quotes; every substituted value is
# charset-validated by script.rs (no quotes, dollars, backticks, backslashes
# can appear in any <SLOT> slot) and script.rs asserts the rendered output
# is single-quote-free before it is sent.
#   <DEVICE_NAME>   device name for register (hostname-like charset)
#   <AUTOSTART_ARGS>  empty | --user | --system  (macOS install mode)
#   <AUTHORIZED_PUBKEY>  one ssh-ed25519 public key line
#   <TASK_DIR>      staging dir created by channel A, removed at the end
# Stage protocol identical to channel A.
set -euo pipefail

OMTC="$HOME/.omt/omtc"
stage() { printf "OMT:STAGE %s %s\n" "$1" "$2"; }
note()  { printf "[omt-ssh-install] %s\n" "$1"; }
fail() { stage "$1" fail; exit 1; }

# --- test-rig TLS env (only when the plan said the server is self-signed) ---
if [ "@@INSECURE_TLS@@" = "1" ]; then
    export DANGER_ACCEPT_INVALID_CERTS=1
    export OMT_INTERNAL_DOMAINS="@@INTERNAL_DOMAIN@@"
fi

# --- register (credentials from stdin, never from argv) ---------------------
# <SKIP_REGISTER> = 1 resumes a half-finished install: client.conf already
# exists from an earlier run, so re-registering (which would mint a NEW
# device identity and orphan the old one) is exactly what must not happen.
if [ "@@SKIP_REGISTER@@" = "1" ]; then
    stage register skipped
elif "$OMTC" register --stdin-creds --name "@@DEVICE_NAME@@" --yes; then
    stage register ok
else
    note "omtc register failed"
    fail register
fi

# --- bootstrap commit --------------------------------------------------------
if "$OMTC" init --bootstrap-only; then
    stage bootstrap ok
else
    note "omtc init failed"
    fail bootstrap
fi

# --- autostart ---------------------------------------------------------------
# Non-fatal like install-v3.sh: a container without cron must not fail the
# whole install after registration already succeeded.
if "$OMTC" autostart enable @@AUTOSTART_ARGS@@; then
    stage autostart ok
else
    note "autostart enable failed (non-fatal) — run omtc autostart enable manually"
    stage autostart partial
fi

# --- authorized key (AFTER register: a failed register must not leave
# dangling browser trust in authorized_keys — install-v3.sh B6 invariant) ----
PUBKEY="@@AUTHORIZED_PUBKEY@@"
SSH_DIR="$HOME/.ssh"
AUTH_KEYS="$SSH_DIR/authorized_keys"
mkdir -p "$SSH_DIR"
chmod 0700 "$SSH_DIR"
touch "$AUTH_KEYS"
chmod 0600 "$AUTH_KEYS"
if grep -qxF "$PUBKEY" "$AUTH_KEYS"; then
    note "authorized key already present"
else
    printf "%s\n" "$PUBKEY" >> "$AUTH_KEYS"
    note "authorized key deployed"
fi
stage authorized-key ok

# --- PATH hint (same as install-v3.sh) ---------------------------------------
for rcfile in "$HOME/.bashrc" "$HOME/.zshrc"; do
    if [ -f "$rcfile" ] && ! grep -qF ".omt" "$rcfile"; then
        printf "\n# Oh My Term client\nexport PATH=\"$HOME/.omt:$PATH\"\n" >> "$rcfile"
    fi
done

# --- cleanup the SSH-install staging directory --------------------------------
rm -rf "@@TASK_DIR@@"
stage channel-b done

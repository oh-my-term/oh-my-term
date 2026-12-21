#!/usr/bin/env bash
# Refuses a deploy when the shell's release key does not belong to the
# target env's trust-root family.
#
# Closes the 2026-09-13 incident: a prod payload was built and signed in a
# test-env shell (the shared dev release key) and shipped
# to production through deploy-remote-prebuilt. The receipt binds commit and
# file hashes but not the signing family, and every validation ran under the
# same wrong shell env, so the cross-family payload sailed through.
#
# Enforced here, before any artifact touch:
#   1. OMT_ENV_NAME is set (i.e. an env was actually loaded);
#   2. the registry declares a `family` for it (fail closed on omission);
#   3. a production env may not run under the test family UNLESS the env
#      explicitly declares `[release] allow_test_family = true` — the
#      documented backward-compatibility window during which the prod
#      channel intentionally stays on the (public) dev keypair so
#      pre-3.86 omtn installs keep their update path; every deploy under
#      the waiver prints a loud warning;
#   4. the shell's OMT_RELEASE_PUBKEY_B64 is byte-identical to the env's
#      own secrets file — a shell that last loaded another env cannot sign
#      or ship;
#   5. every omtn binary artifact in the dist dir embeds the shell's key as
#      its builtin OTA pin (omtn build.rs bakes OMT_RELEASE_PUBKEY_B64 in)
#      and no OTHER known family key — a shell/apk built under a foreign
#      family's shell cannot ship through this gate (gh#239 R1 hardening;
#      the 3.86.19 verification had to probe artifacts by hand).
# Artifact signature verification against that same key is the existing
# validate-metainfo / validate-omta step, which runs right after this gate
# in the same shell env.
set -euo pipefail

CFG_DIR="${OMT_CONFIG_DIR:-$HOME/.config/oh-my-term}"
REGISTRY="$CFG_DIR/registry.toml"

fail() {
    echo "deploy_key_family_gate: FAIL: $*" >&2
    exit 1
}

[[ -n "${OMT_ENV_NAME:-}" ]] || fail "OMT_ENV_NAME is unset — load the target env first: eval \"\$(scripts/load-env.sh <family>/<env>)\""
[[ -n "${OMT_RELEASE_PUBKEY_B64:-}" ]] || fail "OMT_RELEASE_PUBKEY_B64 is unset in the shell — the env's secrets file must define it"

[[ -f "$REGISTRY" ]] || fail "registry not found at $REGISTRY"

entry() {
    python3 -c 'import tomllib, json, sys
with open(sys.argv[1], "rb") as f:
    print(json.dumps(tomllib.load(f)))' "$REGISTRY" \
        | jq -r --arg n "$OMT_ENV_NAME" "$1"
}

family=$(entry '.environments[] | select(.name == $n) | .family // ""')
secrets_file=$(entry '.environments[] | select(.name == $n) | .secrets // ""')
role=$(entry '.environments[] | select(.name == $n) | .role // ""')
env_toml=$(entry '.environments[] | select(.name == $n) | .config // ""')

[[ -n "$family" ]] || fail "registry has no key family for env '$OMT_ENV_NAME' — add `family = \"prod\"` (or \"test\") to its entry"
case "$family" in
    prod|test) ;;
    *) fail "env '$OMT_ENV_NAME' declares unknown family '$family' (expected prod or test)" ;;
esac

allow_test_family=false
if [[ -n "$env_toml" && -f "$env_toml" ]]; then
    allow_test_family=$(python3 -c 'import tomllib, sys
with open(sys.argv[1], "rb") as f:
    cfg = tomllib.load(f)
print("true" if cfg.get("release", {}).get("allow_test_family") is True else "false")' "$env_toml")
fi

if [[ "$role" == "production" && "$family" == "test" ]]; then
    if [[ "$allow_test_family" != "true" ]]; then
        fail "env '$OMT_ENV_NAME' is role=production but family=test — the test family key is the shared dev release key (~/.config/oh-my-term/secrets/dev-release.key), which must never ship to production outside the documented backward-compatibility window. Declare '[release] allow_test_family = true' in the env TOML only for that window (docs/mistakes.md, 2026-09-13)."
    fi
    echo "deploy_key_family_gate: WARNING: $OMT_ENV_NAME ships under the PUBLIC dev keypair by explicit waiver — see the family-switch debt in docs/mistakes.md (2026-09-13)."
fi

[[ -n "$secrets_file" && -f "$secrets_file" ]] || fail "env '$OMT_ENV_NAME' secrets file not found: '$secrets_file'"

env_pubkey=$(python3 -c 'import sys
for line in open(sys.argv[1]):
    line = line.strip()
    if line.startswith("OMT_RELEASE_PUBKEY_B64="):
        print(line.split("=", 1)[1].strip())
        break' "$secrets_file")
[[ -n "$env_pubkey" ]] || fail "no OMT_RELEASE_PUBKEY_B64 in $secrets_file"

if [[ "$env_pubkey" != "$OMT_RELEASE_PUBKEY_B64" ]]; then
    fail "shell key does not belong to env '$OMT_ENV_NAME' (family=$family) — the shell still holds a different env's release key. Re-load the env: eval \"\$(scripts/load-env.sh $OMT_ENV_NAME)\""
fi

# --- Live-channel pin check (2026-09-14 incident) ---
# Everything above proves the SHELL matches the REGISTRY. Neither can see
# what the INSTALLED fleet anchors: omtc pins release_pubkey_b64 in
# client.conf at init/register time, omtn embeds one at build time. Signing
# the channel with any other key — even when the registry blesses it —
# silently rotates the trust root away from every enrolled device (the
# 2026-09-13/14 incident: prod re-shipped under the dev key while the whole
# prod omtc fleet held prod-key pins, breaking omtc upgrade fleet-wide).
# Compare against the LIVE channel: the metainfo.json currently published
# must verify under the key this deploy ships, or the operator must declare
# the rotation explicitly via OMT_RELEASE_PIN_MIGRATION=1.
#
# D3 (2026-09-21): an API-only env ([deployment] serves_dist_channel=false,
# e.g. public-us) has NO channel to pin against — skip the probe with a
# NOTE. This is the ONLY thing the knob exempts: every check above (env
# loaded, family declared and known, prod≠test-family, shell key == env
# key) already ran, and nothing below this block is conditional on it. An
# unset/invalid value keeps the channel-checking default (fail closed).
if [[ "${OMT_ENV_SERVES_DIST_CHANNEL:-true}" == "false" ]]; then
    echo "deploy_key_family_gate: NOTE: $OMT_ENV_NAME serves no dist channel (serves_dist_channel=false) — live-pin probe skipped; family/signature checks above still ran"
elif [[ -n "${OMT_ENV_SERVES_DIST_CHANNEL:-}" && "${OMT_ENV_SERVES_DIST_CHANNEL}" != "true" ]]; then
    fail "OMT_ENV_SERVES_DIST_CHANNEL must be true or false (got: $OMT_ENV_SERVES_DIST_CHANNEL) — re-load the env"
elif [[ -z "${OMT_ENV_URL_PREFIX:-}" ]]; then
    echo "deploy_key_family_gate: NOTE: OMT_ENV_URL_PREFIX unset — skipping the live-channel pin check"
elif ! command -v curl >/dev/null 2>&1; then
    echo "deploy_key_family_gate: NOTE: curl unavailable — skipping the live-channel pin check"
elif [[ -z "${OMT_ENV_PUBLIC_URL:-}" && "${OMT_ENV_URL_PREFIX:-}" != http* && "${OMT_ENV_URL_PREFIX:-}" != file* ]]; then
    echo "deploy_key_family_gate: NOTE: OMT_ENV_PUBLIC_URL unset and OMT_ENV_URL_PREFIX is relative — skipping the live-channel pin check"
else
    # OMT_ENV_URL_PREFIX is usually a bare path (/omt4280); the full public
    # base INCLUDING that prefix lives in OMT_ENV_PUBLIC_URL. An absolute
    # URL prefix (or the tests' file:// fixture) is used as-is.
    channel_base="${OMT_ENV_URL_PREFIX:-}"
    case "$channel_base" in
        http*|file*) ;;
        *) channel_base="${OMT_ENV_PUBLIC_URL}" ;;
    esac
    live_url="${channel_base%/}/metainfo.json"
    # D6 (2026-09-20 audit): verify TLS by default — the pin check exists to
    # trust what the public channel says, so an unauthenticated transport
    # reduces it to theater. Internal self-signed CAs still work: a
    # verification failure falls back to -k exactly once, LOUDLY.
    live_probe=$(curl -sS --max-time 15 -w '\n%{http_code}' "$live_url" 2>/dev/null || true)
    if [[ -z "$live_probe" ]]; then
        echo "deploy_key_family_gate: WARNING: TLS verification failed for $live_url — retrying without certificate verification (internal self-signed CA?); the pin check now runs over an UNAUTHENTICATED transport"
        live_probe=$(curl -ksS --max-time 15 -w '\n%{http_code}' "$live_url" 2>/dev/null || true)
    fi
    live_body=${live_probe%$'\n'*}
    live_code=${live_probe##*$'\n'}
    # file:// fixtures (tests) carry no HTTP status — curl reports 000 with a
    # body on success; treat that as a 200.
    if [[ "$live_code" == "000" && -n "$live_body" ]]; then
        live_code=200
    fi
    case "$live_code" in
        200) ;;
        404)
            echo "deploy_key_family_gate: NOTE: live channel has no metainfo at $live_url (404 — first publish?) — skipping the live-channel pin check"
            ;;
        *)
            # D6 (2026-09-20 audit): an unreachable channel used to skip this
            # check SILENTLY — i.e. exactly when the channel may have been
            # tampered with or taken over, the gate went quiet. Fail closed;
            # the explicit env var keeps a conscious, logged escape hatch.
            if [[ "${OMT_GATE_SKIP_LIVE_PIN:-0}" == "1" ]]; then
                echo "deploy_key_family_gate: WARNING: live metainfo unreachable at $live_url (http=${live_code:-none}) — pin check skipped via OMT_GATE_SKIP_LIVE_PIN=1 (record why in the deploy notes)"
            else
                fail "live metainfo unreachable at $live_url (http=${live_code:-none}) — cannot confirm the channel's current trust root. Fix connectivity, or re-run with OMT_GATE_SKIP_LIVE_PIN=1 to skip the check consciously"
            fi
            ;;
    esac
    if [[ "$live_code" == "200" ]]; then
        verdict=$(OMT_GATE_PUBKEY="$OMT_RELEASE_PUBKEY_B64" OMT_GATE_BODY="$live_body" \
            python3 -c '
import base64, json, os, sys
try:
    doc = json.loads(os.environ["OMT_GATE_BODY"])
    sig = doc.get("signature")
    if not sig:
        print("unsigned"); raise SystemExit(0)
    body = json.dumps({k: v for k, v in doc.items() if k != "signature"},
                      sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    Ed25519PublicKey = __import__("cryptography.hazmat.primitives.asymmetric.ed25519",
                                  fromlist=["Ed25519PublicKey"]).Ed25519PublicKey
    Ed25519PublicKey.from_public_bytes(base64.b64decode(os.environ["OMT_GATE_PUBKEY"])).verify(
        base64.b64decode(sig), body)
    print("verified")
except Exception:
    print("unparseable-or-mismatch")
')
        case "$verdict" in
            verified)
                echo "deploy_key_family_gate: ok — live channel metainfo verifies under the key being shipped" ;;
            unsigned|unparseable-or-mismatch)
                if [[ "${OMT_RELEASE_PIN_MIGRATION:-0}" == "1" ]]; then
                    echo "deploy_key_family_gate: WARNING: live channel metainfo at $live_url does not verify under the key being shipped ($verdict) — shipping anyway via the OMT_RELEASE_PIN_MIGRATION=1 override (announced trust-root rotation; the previously-enrolled fleet must re-anchor or reinstall, note it in docs/mistakes.md)"
                else
                    fail "live channel metainfo at $live_url does not verify under the shell's release pubkey ($verdict) — this deploy would silently rotate the channel trust root away from every device pinned to the current key (2026-09-14 incident). If this IS the announced key cutover, re-run with OMT_RELEASE_PIN_MIGRATION=1."
                fi ;;
        esac
    fi
fi

# --- omtn builtin-pin family assertion (gh#239 R1 hardening, 2026-09-22) ---
# Everything above proves the SHELL, the REGISTRY, and the LIVE channel
# agree. None of it looks INSIDE the omtn artifacts being shipped: a
# desktop bundle or apk built under another family's shell embeds THAT
# family's pubkey as its builtin OTA pin and would pass every check above —
# the exact 2026-09-13/14 incident shape (a dev-embed omtn shipped on the
# prod channel strands the fleet's update path; see
# docs/deploy/pin-generation-inventory.md, gate-gap note).
# Probe every omtn binary artifact under the dist dir: the shipping key
# must be found, and no other known family key may be. Known keys come
# from $CFG_DIR/secrets/*.pub.b64 (dev-release / prod-release); missing
# key files only weaken the NEGATIVE assertion (foreign-key detection) —
# the positive one (the shipping key is embedded) always runs.
OMT_GATE_DIST_DIR="${OMT_GATE_DIST_DIR:-dist}"
if [[ "${OMT_GATE_SKIP_OMTN_BUILTIN:-0}" == "1" ]]; then
    echo "deploy_key_family_gate: WARNING: omtn builtin-pin probe skipped via OMT_GATE_SKIP_OMTN_BUILTIN=1 (record why in the deploy notes)"
elif [[ ! -d "$OMT_GATE_DIST_DIR" ]]; then
    echo "deploy_key_family_gate: NOTE: no dist dir at '$OMT_GATE_DIST_DIR' — skipping the omtn builtin-pin probe"
else
    builtin_probe=$(OMT_GATE_DIST_DIR="$OMT_GATE_DIST_DIR" \
        OMT_GATE_PUBKEY="$OMT_RELEASE_PUBKEY_B64" \
        OMT_GATE_SECRETS_DIR="$CFG_DIR/secrets" \
        python3 - <<'PYEOF'
import base64
import fnmatch
import io
import os
import tarfile
import zipfile

dist = os.environ["OMT_GATE_DIST_DIR"]
shell_key = os.environ["OMT_GATE_PUBKEY"].strip()
secrets_dir = os.environ.get("OMT_GATE_SECRETS_DIR", "")


def key_forms(pubkey_b64):
    """Byte patterns that betray an embedded pin: the b64 text and the raw
    key bytes (full 32B and 16B prefix). Degrade to text-only when the key
    is not valid base64/32B (test fixtures use arbitrary strings)."""
    forms = [pubkey_b64.encode()]
    try:
        raw = base64.b64decode(pubkey_b64, validate=True)
        if len(raw) == 32:
            forms.extend((raw, raw[:16]))
    except Exception:
        pass
    return forms


shell_forms = key_forms(shell_key)
known = {}
for path in sorted(os.listdir(secrets_dir or ".")) if secrets_dir else []:
    if not fnmatch.fnmatch(path, "*.pub.b64"):
        continue
    try:
        key = open(os.path.join(secrets_dir, path)).read().strip()
    except OSError:
        continue
    known[key[:4]] = (path, key_forms(key))
foreign = {sid: (name, forms) for sid, (name, forms) in known.items()
           if sid != shell_key[:4]}

PATTERNS = (
    "omtn-desktop-linux-*",        # raw ELF (no dot suffix)
    "omtn-desktop-windows-*.zip",
    "omtn-desktop-macos-*.app.tar.gz",
    "omtn-android-v*.apk",
    "omtn-android-play-v*.aab",
    "omtn-ios-v*.ipa",
)
candidates = [name for name in sorted(os.listdir(dist))
              if any(fnmatch.fnmatch(name, pat) for pat in PATTERNS)
              and not name.endswith((".sha256", ".txt", ".json"))]

if not candidates:
    print("note: no omtn binary artifacts in %s (dist-server?) — builtin-pin probe skipped" % dist)
    raise SystemExit(0)


def blobs(name):
    """Yield (label, bytes) for the artifact and, for archives, each member."""
    data = open(os.path.join(dist, name), "rb").read()
    yield name, data
    if name.endswith((".zip", ".apk", ".aab", ".ipa")):
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            for info in archive.infolist():
                if not info.is_dir():
                    yield "%s!%s" % (name, info.filename), archive.read(info)
    elif name.endswith(".tar.gz"):
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
            for member in archive.getmembers():
                if member.isfile():
                    handle = archive.extractfile(member)
                    if handle is not None:
                        yield "%s!%s" % (name, member.name), handle.read()


failures = []
probed = 0
for name in candidates:
    found_shell = False
    foreign_hits = set()
    for label, blob in blobs(name):
        probed += 1
        if any(form in blob for form in shell_forms):
            found_shell = True
        for sid, (_fname, forms) in foreign.items():
            if any(form in blob for form in forms):
                foreign_hits.add(sid)
    if foreign_hits:
        failures.append(
            "%s: embeds a DIFFERENT known release key (%s — %s) — built under "
            "another family's shell; rebuild dist-full in the %r env shell"
            % (name, ", ".join(sorted(foreign_hits)),
               ", ".join(foreign[sid][0] for sid in sorted(foreign_hits)),
               os.environ.get("OMT_ENV_NAME", "?")))
    elif not found_shell:
        failures.append(
            "%s: neither the shipping key (%s…) nor any other known family key "
            "found inside — cannot confirm the builtin pin (conscious skip: "
            "OMT_GATE_SKIP_OMTN_BUILTIN=1)" % (name, shell_key[:4]))

if failures:
    print("; ".join(failures))
    raise SystemExit(1)
print("ok:%d artifact(s) (%d member blob(s)) embed the shipping key %s…"
      % (len(candidates), probed, shell_key[:4]))
PYEOF
) || true
    case "$builtin_probe" in
        ok:*)
            echo "deploy_key_family_gate: ok — omtn builtin pin ${builtin_probe#ok:}" ;;
        note:*)
            echo "deploy_key_family_gate: NOTE: ${builtin_probe#note:}" ;;
        *)
            fail "omtn builtin-pin probe: $builtin_probe" ;;
    esac
fi

echo "deploy_key_family_gate: ok (env=$OMT_ENV_NAME family=$family)"

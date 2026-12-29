#!/usr/bin/env bash
# Oh My Term — v3 setup-token installer.
#
# Invoked from the Add-Client dialog's copy-paste command:
#   curl -fsSL '<prefix>/install-v3.sh' | \
#       OMT_SETUP_TOKEN='...' OMT_SERVER_URL='https://host:port' \
#       OMT_RELEASE_HOST='<prefix>' bash
#
# Flow:
#   1. Download omtc binary from OMT_RELEASE_HOST/omtc-<os>-<arch>.
#   2. Install to ~/.omt/omtc.
#   3. GET OMT_SERVER_URL/api/v1/devices/setup-token/<OMT_SETUP_TOKEN>
#      → returns one-time reg_token.
#   4. omtc register --name <hostname> --code "<server_url>/<reg_token>"
#      --release-pubkey <pinned_release_key>.
#   5. Add OMT_AUTHORIZED_PUBKEY to ~/.ssh/authorized_keys.

set -euo pipefail

die() { echo "[install-v3.sh] ERROR: $*" >&2; exit 1; }
info() { echo "[install-v3.sh] $*"; }

OMT_DIRECT="${OMT_DIRECT:-0}"
if [ "$OMT_DIRECT" != "1" ]; then
    : "${OMT_SETUP_TOKEN:?OMT_SETUP_TOKEN env var required}"
    : "${OMT_SERVER_URL:?OMT_SERVER_URL env var required}"
fi
: "${OMT_RELEASE_HOST:?OMT_RELEASE_HOST env var required — e.g. https://dl.example.com}"
: "${OMT_AUTHORIZED_PUBKEY:?OMT_AUTHORIZED_PUBKEY env var required}"
OMT_RELEASE_PUBKEY_B64="${OMT_RELEASE_PUBKEY_B64:-@@RELEASE_PUBKEY_B64@@}"
case "$OMT_RELEASE_PUBKEY_B64" in
    ""|*@@*) die "OMT_RELEASE_PUBKEY_B64 is not rendered; rebuild install-v3.sh via make sign-release" ;;
esac

for tool in awk base64 curl uname hostname openssl python3 sed tr; do
    command -v "$tool" >/dev/null 2>&1 || die "required tool not found: $tool"
done

# --- First-install trust root: print the embedded pubkey fingerprint ---
# This installer and the pubkey it embeds come from the same origin, so a
# compromised release host can replace both together — the manifest
# signature checks below would still "pass" against the attacker's key.
# The fingerprint lets the operator compare it against a trusted
# out-of-band channel before this key is pinned on the device.
# See docs/deploy/release-ceremony.md "First-install trust root".
RELEASE_PUBKEY_FINGERPRINT="$(printf '%s' "$OMT_RELEASE_PUBKEY_B64" | base64 -d | openssl dgst -sha256 -r | sed 's/[[:space:]].*//')"
info "Embedded release pubkey fingerprint (sha256): $RELEASE_PUBKEY_FINGERPRINT"
info "Compare this fingerprint via a trusted out-of-band channel before continuing."

# If the server uses a self-signed TLS cert, callers may export OMT_INSECURE=1.
CURL_FLAGS="-fsS"
[ "${OMT_INSECURE:-0}" = "1" ] && CURL_FLAGS="$CURL_FLAGS -k"

# Artifact + metadata fetches (metainfo, signed manifests, binaries) follow
# redirects: the flat GitHub channel serves them through
# releases/latest/download/<file>, which 302s to objects.githubusercontent.com,
# so a redirect-refusing curl turns every install into a 404/empty-body
# failure. Two limits keep that from becoming a transport downgrade:
#   --max-redirs 5   bounded chain, like a browser's default;
#   --proto-redir '=https'  a redirect target must stay https:// — the trust
#                    root (pubkey, manifests, binaries) never rides http.
# The initial scheme is NOT restricted here (the release-host check above
# deliberately admits http:// loopback for test rigs), only the redirect hops.
# The setup-token EXCHANGE below deliberately keeps plain CURL_FLAGS: it
# carries a bearer credential and must hit exactly the URL the omts server
# issued — no redirect handling, no retry, no third-party hop.
CURL_DOWNLOAD_FLAGS="$CURL_FLAGS -L --max-redirs 5 --proto-redir =https"

INSTALL_DIR="$HOME/.omt"
CLIENT="$INSTALL_DIR/omtc"
TMP="$(mktemp -d -t omt-install-v3-XXXXXX)"
trap 'rm -rf "$TMP"' EXIT

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"
case "$OS" in
    mingw*|msys*|cygwin*) OS="windows" ;;
esac
case "$ARCH" in
    x86_64)        ARCH="amd64" ;;
    aarch64|arm64) ARCH="arm64" ;;
    armv7l|armv7)  ARCH="armv7" ;;
esac
BINARY_NAME="omtc-${OS}-${ARCH}"
if [ "$OS" = "windows" ]; then
    BINARY_NAME="${BINARY_NAME}.exe"
fi
# The omtc-launcher binary was retired (gitea#29): `omtc start` bootstraps
# the omtc-run slot itself. A leftover from an older install is cleaned by
# `omtc`'s own autostart migration (upgrade/start) — NOT here: on Windows
# the scheduled task may still point at the launcher until that migration
# re-creates it, and deleting the file first would break autostart.
# Filenames keep the historic Rust target token "darwin", but metainfo's
# `platform` field uses Rust std::env::consts::OS ("macos") so the omtc
# self-update path resolves the same key at runtime. Translate here so the
# platform lookup against metainfo finds the entry — without this the
# install fails with "unsupported platform: darwin/arm64" even when the
# darwin binaries are present on the release host.
PLATFORM_OS="$OS"
if [ "$OS" = "darwin" ]; then
    PLATFORM_OS="macos"
fi
PLATFORM="${PLATFORM_OS}/${ARCH}"
RELEASE_HOST="${OMT_RELEASE_HOST%/}"
OMT_SERVER_URL="${OMT_SERVER_URL:-}"
OMT_SERVER_URL="${OMT_SERVER_URL%/}"

url_is_loopback_http() {
    local url="$1"
    case "$url" in
        http://localhost|http://localhost/*|http://localhost:*|http://localhost:*/*) return 0 ;;
        http://127.0.0.1|http://127.0.0.1/*|http://127.0.0.1:*|http://127.0.0.1:*/*) return 0 ;;
        http://\[::1\]|http://\[::1\]/*|http://\[::1\]:*|http://\[::1\]:*/*) return 0 ;;
        *) return 1 ;;
    esac
}

require_secure_omts_url() {
    local url="$1"
    case "$url" in
        https://*) ;;
        http://*)
            if ! url_is_loopback_http "$url" && [ "${OMT_ALLOW_INSECURE_TRANSPORT:-0}" != "1" ]; then
                die "OMT_SERVER_URL must use https:// unless it is localhost or OMT_ALLOW_INSECURE_TRANSPORT=1 is set"
            fi
            ;;
        *) die "OMT_SERVER_URL must use https:// URL" ;;
    esac
}

case "$RELEASE_HOST" in
    https://*) ;;
    http://*)
        if ! url_is_loopback_http "$RELEASE_HOST" && [ "${OMT_ALLOW_INSECURE_RELEASE_HOST:-0}" != "1" ]; then
            die "release host must use https:// unless it is localhost or OMT_ALLOW_INSECURE_RELEASE_HOST=1 is set"
        fi
        ;;
    *) die "release host must use https:// URL" ;;
esac

if [ "$OMT_DIRECT" != "1" ]; then
    require_secure_omts_url "$OMT_SERVER_URL"
fi

PUBKEY="$OMT_AUTHORIZED_PUBKEY"
case "$PUBKEY" in
    ""|*$'\n'*|*$'\r'*|*$'\t'*)
        die "OMT_AUTHORIZED_PUBKEY must be a single OpenSSH public key line"
        ;;
esac
PUBKEY_TYPE="$(printf '%s\n' "$PUBKEY" | awk '{print $1}')"
PUBKEY_BODY="$(printf '%s\n' "$PUBKEY" | awk '{print $2}')"
case "$PUBKEY_TYPE" in
    ssh-ed25519|ecdsa-sha2-nistp384) [ -n "$PUBKEY_BODY" ] || die "missing public key data" ;;
    *) die "OMT_AUTHORIZED_PUBKEY must be an Ed25519 or P-384 key" ;;
esac

# A damaged P-384 point can still have the right algorithm, size and base64.
# Validate just the key, without the free-form comment, before changing anything.
if command -v ssh-keygen >/dev/null 2>&1; then
    printf '%s %s\n' "$PUBKEY_TYPE" "$PUBKEY_BODY" | ssh-keygen -l -f - >/dev/null 2>&1 \
        || die "invalid OMT_AUTHORIZED_PUBKEY; copy the connection public key again from Oh My Term"
fi

pick_metainfo_binary() {
    local prefix="$1"
    # Resolve the metainfo key with python3 (already a hard dependency —
    # metainfo signature verification above ran it) instead of sed over
    # JSON: an earlier pipeline resolved keys with a greedy `.*` over a
    # BSD-sed-incompatible regex and picked the wrong entry (2026-09-10
    # a test Mac installed gzip bytes raw). Parsing the JSON has no regex
    # dialect to get wrong.
    #
    # Since drop-bare (docs/plans/drop-bare-omtc.md) the omtc runtime
    # artifact is the `.gz` entry, and since the per-repo channels
    # (gitea#14) the launcher publishes gz-only too — both are decompressed
    # only AFTER the signature + sha256 checks below, never executed raw.
    python3 - "$METAINFO" "$prefix" "$PLATFORM" <<'PY'
import json
import sys

metainfo, prefix, platform = sys.argv[1:4]
try:
    binaries = json.loads(metainfo).get("binaries", {})
except (json.JSONDecodeError, AttributeError):
    raise SystemExit(1)
want_gz = True
names = sorted(
    name
    for name, entry in binaries.items()
    if name.startswith(prefix)
    and name.endswith(".gz") == want_gz
    and isinstance(entry, dict)
    and entry.get("platform") == platform
)
print(names[0] if names else "", end="")
PY
}

artifact_version() {
    # Strip the .gz publication suffix first (BSD-safe — no regex
    # quantifiers), then the Windows .exe suffix.
    local name="${1%.gz}"
    name="${name%.exe}"
    printf '%s' "$name" | sed -n 's/.*-v\([0-9][0-9.]*\)$/\1/p' | sed -n '1p'
}

verify_release_manifest() {
    local manifest_path="$1"
    local expected_version="$2"
    local sha_out="$TMP/$(basename "$manifest_path").sha256"

    # Verify Ed25519 signature using a pure-stdlib implementation (RFC 8032
    # reference). The previous openssl-based path failed silently on macOS
    # because system LibreSSL <3.7.0 (e.g. macOS 14's bundled LibreSSL 3.3.6)
    # does not support `pkeyutl -verify -rawin` and Apple does not ship the
    # `cryptography` Python module either. The pure-Python implementation
    # below depends only on hashlib, so it works on every platform that has
    # python3 — which install-v3.sh already requires for canonicalisation.
    #
    # On verify failure, exits non-zero with a precise error so the bash
    # `die` below surfaces something more useful than "verify failed".
    python3 - "$manifest_path" "$expected_version" "$OMT_RELEASE_PUBKEY_B64" "$sha_out" <<'PY'
import base64
import hashlib
import json
import re
import sys

manifest_path, expected_version, pubkey_b64, sha_out_path = sys.argv[1:]

try:
    with open(manifest_path, "r", encoding="utf-8") as f:
        manifest = json.load(f)
    signature_b64 = manifest.pop("signature")
    signature = base64.b64decode(signature_b64, validate=True)
    if len(signature) != 64:
        raise ValueError(f"signature must be 64 bytes, got {len(signature)}")

    version = manifest.get("version")
    if not isinstance(version, str) or not version:
        raise ValueError("manifest version is missing")
    if expected_version and version != expected_version:
        raise ValueError(f"manifest version {version} does not match artifact version {expected_version}")

    sha256 = manifest.get("sha256")
    if not isinstance(sha256, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", sha256):
        raise ValueError("manifest sha256 must be 64 hex characters")
    sha256 = sha256.lower()

    next_pubkey_b64 = manifest.get("next_pubkey")
    next_pubkey_hash = manifest.get("next_pubkey_hash")
    if not isinstance(next_pubkey_b64, str) or not next_pubkey_b64:
        raise ValueError("manifest next_pubkey is missing")
    next_pubkey = base64.b64decode(next_pubkey_b64, validate=True)
    if len(next_pubkey) != 32:
        raise ValueError(f"manifest next_pubkey must be 32 bytes, got {len(next_pubkey)}")
    expected_next_hash = hashlib.sha256(next_pubkey).hexdigest()
    if next_pubkey_hash != expected_next_hash:
        raise ValueError("manifest next_pubkey_hash does not match next_pubkey")

    pubkey = base64.b64decode(pubkey_b64, validate=True)
    if len(pubkey) != 32:
        raise ValueError(f"release pubkey must be 32 bytes, got {len(pubkey)}")
except Exception as exc:
    raise SystemExit(f"manifest parse failed: {exc}")

canonical = json.dumps(manifest, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")

# --- pure-stdlib Ed25519 verify (RFC 8032 reference) -----------------------
P = 2**255 - 19
Q = 2**252 + 27742317777372353535851937790883648493

def _modp_inv(x):
    return pow(x, P - 2, P)

D = -121665 * _modp_inv(121666) % P

def _recover_x(y, sign):
    if y >= P:
        return None
    x2 = (y * y - 1) * _modp_inv(D * y * y + 1) % P
    if x2 == 0:
        return 0 if sign == 0 else None
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P != 0:
        x = x * pow(2, (P - 1) // 4, P) % P
    if (x * x - x2) % P != 0:
        return None
    if (x & 1) != sign:
        x = P - x
    return x

_g_y = 4 * _modp_inv(5) % P
_g_x = _recover_x(_g_y, 0)
G = (_g_x, _g_y, 1, _g_x * _g_y % P)

def _point_add(a, b):
    A = (a[1] - a[0]) * (b[1] - b[0]) % P
    B = (a[1] + a[0]) * (b[1] + b[0]) % P
    C = 2 * a[3] * b[3] * D % P
    Dt = 2 * a[2] * b[2] % P
    E, F, Gt, Ht = B - A, Dt - C, Dt + C, B + A
    return (E * F % P, Gt * Ht % P, F * Gt % P, E * Ht % P)

def _point_mul(s, p):
    q = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            q = _point_add(q, p)
        p = _point_add(p, p)
        s >>= 1
    return q

def _point_equal(a, b):
    if (a[0] * b[2] - b[0] * a[2]) % P != 0:
        return False
    if (a[1] * b[2] - b[1] * a[2]) % P != 0:
        return False
    return True

def _point_decompress(s):
    if len(s) != 32:
        return None
    y = int.from_bytes(s, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    if x is None:
        return None
    return (x, y, 1, x * y % P)

def _verify(pub, msg, sig):
    a = _point_decompress(pub)
    if a is None:
        return False
    rs = sig[:32]
    r = _point_decompress(rs)
    if r is None:
        return False
    s = int.from_bytes(sig[32:], "little")
    if s >= Q:
        return False
    h = int.from_bytes(hashlib.sha512(rs + pub + msg).digest(), "little") % Q
    return _point_equal(_point_mul(s, G), _point_add(r, _point_mul(h, a)))

if not _verify(pubkey, canonical, signature):
    raise SystemExit(
        f"manifest signature verification failed: {manifest_path} "
        f"(release pubkey {pubkey_b64!r} did not validate the signature; "
        f"this usually means the manifest was signed with a different key)"
    )

with open(sha_out_path, "w", encoding="ascii") as f:
    f.write(sha256)
PY
    local rc=$?
    if [ "$rc" -ne 0 ]; then
        die "manifest signature verification failed: $(basename "$manifest_path")"
    fi

    cat "$sha_out"
}

verify_file_sha256() {
    local path="$1"
    local expected_sha="$2"
    local label="$3"
    local actual_sha
    actual_sha="$(openssl dgst -sha256 -r "$path" | sed 's/[[:space:]].*//')"
    actual_sha="$(printf '%s' "$actual_sha" | tr '[:upper:]' '[:lower:]')"
    expected_sha="$(printf '%s' "$expected_sha" | tr '[:upper:]' '[:lower:]')"
    if [ "$actual_sha" != "$expected_sha" ]; then
        die "sha256 mismatch for $label: signed manifest expected $expected_sha, got $actual_sha"
    fi
}

# Release metadata sits at the channel root the installer was anchored at:
#   <base>/metainfo.json
#   <base>/install-v3.sh
#   <base>/omtc-...
# <base> is either the dist directory on a server (omtd channel) or the
# flat GitHub `releases/latest/download` anchor (gitea#14): both layouts
# keep metainfo.json directly at the base, so no ../ climb is needed.
#
# Cache-bust on every internal fetch. The manifest + metainfo filenames are
# stable per version but their CONTENT can change (e.g. re-signing with a
# different release key after migrating dev->prod, key rotation, manifest
# schema bump). Any intermediate proxy / corporate-network cache that saw an
# earlier `Cache-Control: immutable` response will keep serving the stale
# body for a year, so the next install run downstream picks up an outdated
# signature and fails verification under the freshly-baked release pubkey.
# Appending a unique query string forces a cache miss along the entire path.
# nginx ignores unknown query strings on static files, so this is safe.
NOCACHE="?nocache=$(date +%s)-$$"
METAINFO="$(curl $CURL_DOWNLOAD_FLAGS "$RELEASE_HOST/metainfo.json$NOCACHE" 2>/dev/null || true)"
if [ -n "$METAINFO" ]; then
    # The release pubkey is always baked in (validated above), so a metainfo
    # body without a signature is fatal — fail closed, mirroring the in-binary
    # upgrade path (metainfo_upgrade.rs).
    if printf '%s' "$METAINFO" | grep -q '"signature"'; then
        info "Verifying metainfo signature"
        printf '%s' "$METAINFO" > "$TMP/metainfo.json"
        python3 - "$TMP/metainfo.json" "$OMT_RELEASE_PUBKEY_B64" <<'PY'
import base64, hashlib, json, sys

metainfo_path, pubkey_b64 = sys.argv[1:]
with open(metainfo_path, "r", encoding="utf-8") as f:
    doc = json.load(f)
signature_b64 = doc.pop("signature", None)
if not signature_b64:
    raise SystemExit("metainfo has no signature field")
signature = base64.b64decode(signature_b64, validate=True)
if len(signature) != 64:
    raise SystemExit(f"metainfo signature must be 64 bytes, got {len(signature)}")
pubkey = base64.b64decode(pubkey_b64, validate=True)
if len(pubkey) != 32:
    raise SystemExit(f"release pubkey must be 32 bytes, got {len(pubkey)}")
canonical = json.dumps(doc, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")

P = 2**255 - 19
Q = 2**252 + 27742317777372353535851937790883648493
def _modp_inv(x): return pow(x, P - 2, P)
D = -121665 * _modp_inv(121666) % P
def _recover_x(y, sign):
    if y >= P: return None
    x2 = (y * y - 1) * _modp_inv(D * y * y + 1) % P
    if x2 == 0: return 0 if sign == 0 else None
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P != 0: x = x * pow(2, (P - 1) // 4, P) % P
    if (x * x - x2) % P != 0: return None
    if (x & 1) != sign: x = P - x
    return x
_g_y = 4 * _modp_inv(5) % P; _g_x = _recover_x(_g_y, 0)
G = (_g_x, _g_y, 1, _g_x * _g_y % P)
def _point_add(a, b):
    A = (a[1]-a[0])*(b[1]-b[0]) % P; B = (a[1]+a[0])*(b[1]+b[0]) % P
    C = 2*a[3]*b[3]*D % P; Dt = 2*a[2]*b[2] % P
    E, F, Gt, Ht = B-A, Dt-C, Dt+C, B+A
    return (E*F % P, Gt*Ht % P, F*Gt % P, E*Ht % P)
def _point_mul(s, p):
    q = (0, 1, 1, 0)
    while s > 0:
        if s & 1: q = _point_add(q, p)
        p = _point_add(p, p); s >>= 1
    return q
def _point_equal(a, b):
    return (a[0]*b[2]-b[0]*a[2]) % P == 0 and (a[1]*b[2]-b[1]*a[2]) % P == 0
def _point_decompress(s):
    if len(s) != 32: return None
    y = int.from_bytes(s, "little"); sign = y >> 255; y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    return None if x is None else (x, y, 1, x * y % P)
def _verify(pub, msg, sig):
    a = _point_decompress(pub)
    if a is None: return False
    rs = sig[:32]; r = _point_decompress(rs)
    if r is None: return False
    s = int.from_bytes(sig[32:], "little")
    if s >= Q: return False
    h = int.from_bytes(hashlib.sha512(rs + pub + msg).digest(), "little") % Q
    return _point_equal(_point_mul(s, G), _point_add(r, _point_mul(h, a)))

if not _verify(pubkey, canonical, signature):
    raise SystemExit("metainfo signature verification failed")
PY
        if [ $? -ne 0 ]; then
            die "metainfo signature verification failed"
        fi
    else
        die "metainfo.json has no signature but release pubkey is configured"
    fi
    META_BINARY_NAME="$(pick_metainfo_binary "omtc-${OS}-")"
    if [ -z "$META_BINARY_NAME" ]; then
        die "unsupported platform: $PLATFORM (release metadata has no matching omtc artifacts)"
    fi
    BINARY_NAME="$META_BINARY_NAME"
fi

# Downgrade guard: if an existing omtc is present, refuse to install an
# older version. Protects against stale metainfo or accidentally pointing
# at an older release host. Set OMT_ALLOW_DOWNGRADE=1 to override.
compare_semver() {
    local a="$1" b="$2"
    [ "$a" = "$b" ] && return 1
    local a1 a2 a3 b1 b2 b3
    IFS='.' read -r a1 a2 a3 <<< "$a"
    IFS='.' read -r b1 b2 b3 <<< "$b"
    [ "$a1" -gt "$b1" ] 2>/dev/null && return 0
    [ "$a1" -lt "$b1" ] 2>/dev/null && return 2
    [ "$a2" -gt "$b2" ] 2>/dev/null && return 0
    [ "$a2" -lt "$b2" ] 2>/dev/null && return 2
    [ "$a3" -gt "$b3" ] 2>/dev/null && return 0
    [ "$a3" -lt "$b3" ] 2>/dev/null && return 2
    return 1
}
NEW_VERSION="$(artifact_version "$BINARY_NAME")"
if [ -x "$CLIENT" ] && [ -n "$NEW_VERSION" ]; then
    EXISTING_VERSION="$("$CLIENT" --version 2>/dev/null | sed -n 's/.*[[:space:]]\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -1)" || true
    if [ -n "$EXISTING_VERSION" ]; then
        set +e; compare_semver "$NEW_VERSION" "$EXISTING_VERSION"; CMP=$?; set -e
        if [ "$CMP" = "2" ] && [ "${OMT_ALLOW_DOWNGRADE:-0}" != "1" ]; then
            die "refusing downgrade: existing $EXISTING_VERSION -> $NEW_VERSION. Set OMT_ALLOW_DOWNGRADE=1 to override"
        fi
    fi
fi

if [ "${OMT_TEST_SKIP_DOWNLOAD:-0}" = "1" ]; then
    mkdir -p "$INSTALL_DIR"
    chmod 0700 "$INSTALL_DIR"
    touch "$CLIENT"
    chmod +x "$CLIENT"
    info "[test] skipped download; stub $CLIENT"
else
    BINARY_MANIFEST_NAME="${BINARY_NAME}.manifest.json"
    BINARY_VERSION="$(artifact_version "$BINARY_NAME")"

    info "Downloading signed manifest $BINARY_MANIFEST_NAME from $RELEASE_HOST"
    curl $CURL_DOWNLOAD_FLAGS --retry 3 --retry-delay 2 \
        -o "$TMP/$BINARY_MANIFEST_NAME" \
        "$RELEASE_HOST/$BINARY_MANIFEST_NAME$NOCACHE" \
        || die "manifest download failed: $RELEASE_HOST/$BINARY_MANIFEST_NAME"
    BINARY_SHA256="$(verify_release_manifest "$TMP/$BINARY_MANIFEST_NAME" "$BINARY_VERSION")"

    info "Downloading $BINARY_NAME from $RELEASE_HOST"
    curl $CURL_DOWNLOAD_FLAGS --retry 3 --retry-delay 2 \
        -o "$TMP/$BINARY_NAME" \
        "$RELEASE_HOST/$BINARY_NAME" \
        || die "download failed: $RELEASE_HOST/$BINARY_NAME"
    verify_file_sha256 "$TMP/$BINARY_NAME" "$BINARY_SHA256" "$BINARY_NAME"

    # gz-only publication: the signed sha256 above covers the compressed
    # bytes; decompress only after verification (gzip CRC adds a second
    # integrity layer over the plain bytes).
    BINARY_RAW_NAME="${BINARY_NAME%.gz}"
    if [ "$BINARY_RAW_NAME" != "$BINARY_NAME" ]; then
        if ! gunzip -c "$TMP/$BINARY_NAME" > "$TMP/$BINARY_RAW_NAME"; then
            die "decompressing $BINARY_NAME failed"
        fi
    else
        BINARY_RAW_NAME="$BINARY_NAME"
    fi

    mkdir -p "$INSTALL_DIR"
    chmod 0700 "$INSTALL_DIR"
    chmod +x "$TMP/$BINARY_RAW_NAME"
    mv -f "$TMP/$BINARY_RAW_NAME" "$CLIENT"
    info "installed $CLIENT"
fi

if [ "$OMT_DIRECT" = "1" ]; then
    info "Direct mode enabled (OMT_DIRECT=1): skipping account registration."
    CONF_FILE="$INSTALL_DIR/client.conf"
    # Always persist release_host, release_pubkey_b64, and run_mode=direct so
    # clean direct installs can run `omtc upgrade` and `omtc start` without STUN.
    DIRECT_STUN=""
    if [ -n "${OMTC_STUN_DOMAIN:-}" ]; then
        DIRECT_STUN="$(printf '%s' "$OMTC_STUN_DOMAIN" | tr -d ' \t')"
        case "$DIRECT_STUN" in
            *$'\n'*|*$'\r'*|*[[:cntrl:]]*) die "OMTC_STUN_DOMAIN must not contain control characters" ;;
        esac
    fi
    DIRECT_LISTEN_VAL=""
    if [ -n "${OMT_DIRECT_LISTEN:-}" ]; then
        DIRECT_LISTEN_VAL="$(printf '%s' "$OMT_DIRECT_LISTEN" | tr -d ' \t')"
        case "$DIRECT_LISTEN_VAL" in
            *$'\n'*|*$'\r'*|*[[:cntrl:]]*) die "OMT_DIRECT_LISTEN must not contain control characters" ;;
        esac
    fi
    DIRECT_DERP_JSON=""
    DIRECT_TS_MODE="$(printf '%s' "${OMT_TAILSCALE_MODE:-}" | tr '[:upper:]' '[:lower:]' | tr -d ' \t')"
    if [ -n "${OMT_DERP_URL:-}" ]; then
        case "$OMT_DERP_URL" in
            *$'\n'*|*$'\r'*|*[[:cntrl:]]*|*\"*|*\\*) die "OMT_DERP_URL contains invalid characters" ;;
        esac
        _derp_items=""
        _old_ifs="$IFS"
        IFS=','
        for _raw_u in $OMT_DERP_URL; do
            _u="$(printf '%s' "$_raw_u" | tr -d ' \t')"
            [ -z "$_u" ] && continue
            case "$_u" in
                https://*|http://*|txt://*|TXT://*) ;;
                *) die "OMT_DERP_URL entry must start with https://, http://, or txt:// (got: $_u)" ;;
            esac
            _entry="{\"url\":\"$_u\",\"ip_derp\":false}"
            if [ -n "$_derp_items" ]; then
                _derp_items="$_derp_items,$_entry"
            else
                _derp_items="$_entry"
            fi
        done
        IFS="$_old_ifs"
        [ -n "$_derp_items" ] && DIRECT_DERP_JSON="[$_derp_items]"
    elif [ "$DIRECT_TS_MODE" = "official" ]; then
        DIRECT_DERP_JSON="off"
    fi
    if [ ! -f "$CONF_FILE" ]; then
        umask 077
        CONF_TMP="$(mktemp "$INSTALL_DIR/.client.conf.XXXXXX")"
        {
            printf 'run_mode=direct\n'
            printf 'release_host=%s\n' "$RELEASE_HOST"
            printf 'release_pubkey_b64=%s\n' "$OMT_RELEASE_PUBKEY_B64"
            [ -n "$DIRECT_LISTEN_VAL" ] && printf 'direct_listen=%s\n' "$DIRECT_LISTEN_VAL"
            [ -n "$DIRECT_STUN" ] && printf 'stun_domain=%s\n' "$DIRECT_STUN"
            [ -n "$DIRECT_DERP_JSON" ] && printf 'tailscale_derp_servers=%s\n' "$DIRECT_DERP_JSON"
        } > "$CONF_TMP"
        chmod 0600 "$CONF_TMP"
        mv -f "$CONF_TMP" "$CONF_FILE"
        info "saved direct mode and release trust config to $CONF_FILE"
    else
        # Do NOT append `run_mode=direct` onto an existing registered 4.x/omts
        # or network `client.conf` — omtc refuses to start direct mode when
        # `device_token`/`server_url_cache` are still present. Direct the user
        # to `omtc mode direct`, which exports history and deregisters cleanly.
        if grep -Eq '^[[:space:]]*(device_token|server_url_cache)[[:space:]]*=[[:space:]]*[^[:space:]]' "$CONF_FILE" \
            || grep -Eq '^[[:space:]]*run_mode[[:space:]]*=[[:space:]]*(omts|network)[[:space:]]*$' "$CONF_FILE"; then
            die "existing omts/network registration found in $CONF_FILE; run '$CLIENT mode direct' to cleanly export/deregister and switch to direct mode"
        fi
        grep -q '^run_mode=' "$CONF_FILE" || printf 'run_mode=direct\n' >> "$CONF_FILE"
        grep -q '^release_host=' "$CONF_FILE" || printf 'release_host=%s\n' "$RELEASE_HOST" >> "$CONF_FILE"
        grep -q '^release_pubkey_b64=' "$CONF_FILE" || printf 'release_pubkey_b64=%s\n' "$OMT_RELEASE_PUBKEY_B64" >> "$CONF_FILE"
        if [ -n "$DIRECT_LISTEN_VAL" ] && ! grep -q '^direct_listen=' "$CONF_FILE"; then
            printf 'direct_listen=%s\n' "$DIRECT_LISTEN_VAL" >> "$CONF_FILE"
        fi
        if [ -n "$DIRECT_STUN" ] && ! grep -q '^stun_domain=' "$CONF_FILE"; then
            printf 'stun_domain=%s\n' "$DIRECT_STUN" >> "$CONF_FILE"
            info "appended stun_domain=$DIRECT_STUN to $CONF_FILE"
        fi
        if [ -n "$DIRECT_DERP_JSON" ] && ! grep -q '^tailscale_derp_servers=' "$CONF_FILE"; then
            printf 'tailscale_derp_servers=%s\n' "$DIRECT_DERP_JSON" >> "$CONF_FILE"
            info "appended custom tailscale_derp_servers to $CONF_FILE"
        fi
    fi
else
info "Exchanging setup-token for reg-token..."
EXCHANGE_URL="$OMT_SERVER_URL/api/v1/devices/setup-token/$OMT_SETUP_TOKEN"
if [ -n "${OMT_TEST_EXCHANGE_RESPONSE_FILE:-}" ]; then
    RESP="$(cat "$OMT_TEST_EXCHANGE_RESPONSE_FILE")" \
        || die "failed to read test exchange response file"
else
    RESP="$(curl $CURL_FLAGS "$EXCHANGE_URL")" \
        || die "setup-token exchange failed (server unreachable or token invalid)"
fi

REG_TOKEN="$(printf '%s' "$RESP" | sed -n 's/.*"reg_token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')"
[ -n "$REG_TOKEN" ] || die "setup-token exchange returned no reg_token: $RESP"
SERVER_URL="$OMT_SERVER_URL"
SERVER_URL="${SERVER_URL%/}"
require_secure_omts_url "$SERVER_URL"

# Register FIRST so that a register failure leaves ~/.ssh/authorized_keys
# untouched — no dangling browser trust if the server rejects the reg-token
# or the device is unreachable.  Only once registration succeeds do we
# deploy the browser pubkey (B6).
DEVICE_NAME="$(hostname -s 2>/dev/null || hostname)"
info "Registering as device '$DEVICE_NAME' at $SERVER_URL"
[ "${OMT_INSECURE:-0}" = "1" ] && export DANGER_ACCEPT_INVALID_CERTS=1
if [ "${OMT_TEST_FAIL_REGISTER:-0}" = "1" ]; then
    die "[test] simulated omtc register failure"
elif [ "${OMT_TEST_SKIP_REGISTER:-0}" = "1" ]; then
    info "[test] skipped omtc register"
else
    "$CLIENT" register --name "$DEVICE_NAME" --code "$SERVER_URL/$REG_TOKEN" \
        --release-pubkey "$OMT_RELEASE_PUBKEY_B64" \
        --release-host "$RELEASE_HOST" \
        || die "omtc register failed"
fi

# Create/display the omtc Bootstrap Commit used by omta on first connection. The
# release pubkey is already pinned by `omtc register --release-pubkey` above.
if [ "${OMT_TEST_SKIP_INIT:-0}" = "1" ]; then
    info "[test] skipped omtc init"
else
    info "Creating the first-install Bootstrap Commit..."
    "$CLIENT" init --bootstrap-only < /dev/null \
        || die "omtc init --bootstrap-only failed"
fi
fi

# Deploy browser pubkey to authorized_keys so omtc can verify signed TYPE_CREATE
# frames.  Runs AFTER register succeeds to avoid dangling trust on failure.
mkdir -p "$HOME/.ssh"
chmod 0700 "$HOME/.ssh"
AUTH_KEYS="$HOME/.ssh/authorized_keys"
touch "$AUTH_KEYS"
chmod 0600 "$AUTH_KEYS"
if awk -v t="$PUBKEY_TYPE" -v b="$PUBKEY_BODY" '$1 == t && $2 == b { found=1 } END { exit found ? 0 : 1 }' "$AUTH_KEYS"; then
    info "browser pubkey already present in $AUTH_KEYS"
elif ! grep -qxF "$PUBKEY" "$AUTH_KEYS"; then
    printf '%s\n' "$PUBKEY" >> "$AUTH_KEYS"
    info "deployed browser pubkey to $AUTH_KEYS"
else
    info "browser pubkey already present in $AUTH_KEYS"
fi

# Install autostart so the worker survives reboot without a manual
# `omtc start`. Non-fatal — some environments (containers, Alpine, CI)
# have no init system; user can run `omtc autostart enable` manually later.
# Set OMT_SKIP_AUTOSTART=1 (or test-only OMT_TEST_SKIP_AUTOSTART=1) to opt out.
autostart_result=1
if [ "${OMT_SKIP_AUTOSTART:-0}" = "1" ] || [ "${OMT_TEST_SKIP_AUTOSTART:-0}" = "1" ]; then
    info "autostart skipped (OMT_SKIP_AUTOSTART)"
else
    # `curl | bash` leaves the install script's stdin attached to the pipe,
    # while an interactive terminal is still available as the controlling
    # terminal. macOS uses stdin for its mode chooser, so let it read from
    # that terminal when this is a real interactive invocation. Keep the
    # original stdin path for CI and other non-interactive environments.
    autostart_result=0
    if [ "$OS" = "darwin" ] \
        && { [ -t 1 ] || [ -t 2 ]; } \
        && { : < /dev/tty; } 2>/dev/null; then
        "$CLIENT" autostart enable < /dev/tty 2>&1 || autostart_result=$?
    else
        "$CLIENT" autostart enable 2>&1 || autostart_result=$?
    fi
    if [ "$autostart_result" = "0" ]; then
        info "autostart enabled — omtc will start automatically on boot"
    else
        info "autostart enable failed — worker will not survive reboot; run 'omtc autostart enable' manually to retry"
    fi
fi

# --- PATH hint ---
PATH_LINE='export PATH="$HOME/.omt:$PATH"'
for rcfile in "$HOME/.bashrc" "$HOME/.zshrc"; do
    if [ -f "$rcfile" ] && ! grep -qF '.omt' "$rcfile"; then
        printf '\n# Oh My Term client\n%s\n' "$PATH_LINE" >> "$rcfile"
        info "PATH added to $rcfile"
    fi
done
export PATH="$INSTALL_DIR:$PATH"

if [ "$OMT_DIRECT" = "1" ]; then
    if [ "${DIRECT_TS_MODE:-}" = "official" ]; then
        if command -v tailscale >/dev/null 2>&1; then
            TS_IP="$(tailscale ip -4 2>/dev/null | head -n 1 || true)"
            if [ -n "$TS_IP" ]; then
                info "Tailscale official account detected ($TS_IP) — omtn can connect directly over your tailnet."
            else
                info "Tailscale is installed but not signed in yet. Run 'sudo tailscale up' (or sign in via the Tailscale app) to enable official P2P & relay."
            fi
        else
            if [ "$OS" = "darwin" ]; then
                info "Official Tailscale mode selected: install Tailscale (App Store or 'brew install --cask tailscale') and sign in with the same account as your client."
            else
                info "Official Tailscale mode selected: install via 'curl -fsSL https://tailscale.com/install.sh | sh && sudo tailscale up', using the same account as your client."
            fi
        fi
        info "Switch network profile anytime with: '$CLIENT tailscale use official | custom --derp <url> | trial'"
    fi
    if [ "$autostart_result" = "0" ]; then
        # Startup is asynchronous. Wait briefly for the actual listener port.
        for attempt in 1 2 3 4 5; do
            if direct_info="$("$CLIENT" tofu </dev/null)" && printf '%s\n' "$direct_info" | grep -q '^  addresses:$'; then
                printf '%s\n' "$direct_info"
                exit 0
            fi
            [ "$attempt" = 5 ] || sleep 1
        done
        info "No direct address yet. Check '$CLIENT status' and run '$CLIENT tofu' once listening."
    else
        DIRECT_CMD="$CLIENT start --direct"
        [ -n "${OMT_DIRECT_LISTEN:-}" ] && DIRECT_CMD="$DIRECT_CMD --listen $OMT_DIRECT_LISTEN"
        info "Done (direct mode). Start omtc with:"
        info "  $DIRECT_CMD"
        info "Run '$CLIENT tofu' in another terminal for connection details."
    fi
else
    info "Done. Device registered. If autostart enabled successfully, omtc will come online within ~60s (on reboot / after linger for linux). Otherwise run 'omtc start' manually."
fi

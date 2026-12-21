// TOFU prompt helpers — pure ES module (vitest-testable).
//
// These helpers are the verification state machine for §6.8:
//   - 16-hex bootstrap-commit input validation (`validateBootstrapCommitInput`)
//   - 128-bit identity-code validation for omtc 3.40 compatibility
//
// Both bootstrap (first enrollment) and rotation (key changed on a known
// device) verify through the same anchor: the device's bootstrap fingerprint.
// The former 8-digit challenge-response channel was removed — it required an
// established E2E session with the device, which by definition does not exist
// while a rotated key is being verified (every session was rejected). omtc
// keeps the wire handler for clients still running an older omta.
//
// The class-body file `trust.js` (concatenated into `class TerminalApp {}` by
// the Makefile) consumes these through `window.__omtTofu` so that runtime
// logic stays in one place and the unit tests still exercise the same code
// path via direct import.

// ---------------------------------------------------------------------------
// Prompt state machine
// ---------------------------------------------------------------------------

/**
 * Build a minimal view-model for the TOFU prompt. Renderer reads:
 *   - title, subtitle
 *   - acceptEnabled(rawInput: string) → bool
 *
 * `bootstrap:true` swaps the copy for first-install enrollment. Both modes
 * accept the 16-hex bootstrap commit, with the 26-character identity code
 * (omtc 3.40 compatibility) accepted silently as fallback.
 */
export function buildTofuPromptModel({
    deviceName,
    hostname,
    oldFp,
    newFp,
    firstSeen,
    bootstrap = false,
} = {}) {
    const title = bootstrap
        ? 'Trust new device (first-time enrollment)'
        : 'Device key rotated — verify identity';

    const subtitle = bootstrap
        ? `Device ${deviceName || 'unknown'} at ${hostname || '?'} is asking for trust anchor.`
        : `Device ${deviceName || 'unknown'} at ${hostname || '?'} changed its key.`;

    return {
        title,
        subtitle,
        deviceName: deviceName || '',
        hostname: hostname || '',
        oldFp: oldFp || null,
        newFp: newFp || null,
        firstSeen: firstSeen || null,
        bootstrap,
        // Opt-in "skip verification" escape hatch is permitted ONLY on first
        // connection (bootstrap). Rotation (key change on an already-trusted
        // device) must always verify against the device's physical anchor —
        // a MITM claim on rotation is stronger evidence of attack than a
        // missing physical-access anchor on first use.
        skipAllowed: !!bootstrap,
        acceptEnabled(raw) {
            return validateBootstrapCommitInput(raw) !== null
                || validateBootstrapTrustCodeInput(raw) !== null;
        },
    };
}

/**
 * Decide whether the bootstrap-mode radio dialog's Continue button should be
 * enabled. The dialog has no default action — the user must pick one of
 * {commit, skip, reject} and only then can Continue fire.
 *
 * - `commit` → enabled iff `input` is a valid bootstrap commit or compatibility
 *   identity code.
 * - `skip`   → enabled iff `skipAcked` is true (MITM-risk acknowledgement).
 * - `reject` → always enabled (safe dismiss).
 * - `null`   → disabled (nothing selected yet).
 */
export function tofuContinueEnabled({ action, input, skipAcked } = {}) {
    switch (action || 'commit') {
        case 'commit': return validateBootstrapCommitInput(input) !== null
            || validateBootstrapTrustCodeInput(input) !== null;
        case 'skip':   return !!skipAcked;
        case 'reject': return true;
        default:       return false;
    }
}

// ---------------------------------------------------------------------------
// Input validation
// ---------------------------------------------------------------------------

/**
 * Parse a user-typed 16-hex bootstrap commit. Accepts lowercase and uppercase
 * input plus surrounding whitespace. Returns lowercase hex on success.
 */
export function validateBootstrapCommitInput(raw) {
    if (raw == null) return null;
    const trimmed = String(raw).trim().toLowerCase();
    if (!/^[0-9a-f]{16}$/.test(trimmed)) return null;
    return trimmed;
}

const BOOTSTRAP_FINGERPRINT_DOMAIN = new TextEncoder().encode(
    'omt-bootstrap-fingerprint-v1',
);

/** Compute the full identity-bound fingerprint emitted by current omtc. */
export async function bootstrapFingerprintFromCommit(pubkeyRaw, commitHex) {
    const commit = validateBootstrapCommitInput(commitHex);
    const p384 = pubkeyRaw instanceof Uint8Array && pubkeyRaw.length === 97 && pubkeyRaw[0] === 4;
    if (!(pubkeyRaw instanceof Uint8Array) || !(pubkeyRaw.length === 32 || p384) || !commit) {
        throw new Error('bootstrap fingerprint requires a terminal public key and a 16-hex commit');
    }
    const commitBytes = Uint8Array.from(
        commit.match(/.{2}/g).map((value) => parseInt(value, 16)),
    );
    const domain = p384 ? new TextEncoder().encode('omt-terminal-bootstrap-v2') : BOOTSTRAP_FINGERPRINT_DOMAIN;
    const keyOffset = domain.length + (p384 ? 1 : 0);
    const input = new Uint8Array(keyOffset + pubkeyRaw.length + commitBytes.length);
    input.set(domain, 0);
    if (p384) input[domain.length] = 2;
    input.set(pubkeyRaw, keyOffset);
    input.set(commitBytes, keyOffset + pubkeyRaw.length);
    return new Uint8Array(await crypto.subtle.digest('SHA-256', input));
}

/**
 * Parse a user-typed 128-bit bootstrap trust code. Input is Crockford Base32;
 * case, whitespace and hyphens are ignored. Returns the normalized uppercase
 * 26-character value on success, or `null` otherwise.
 */
export function validateBootstrapTrustCodeInput(raw) {
    if (raw == null) return null;
    const normalized = String(raw).toUpperCase().replace(/[\s-]/g, '');
    if (normalized.length !== 26) return null;
    if (!/^[0-9A-HJKMNP-TV-Z]{26}$/.test(normalized)) return null;
    return normalized;
}

const BOOTSTRAP_TRUST_DOMAIN = new TextEncoder().encode('omt-bootstrap-identity-v1');
const CROCKFORD_BASE32 = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';

/** Compute the same 128-bit identity trust code emitted by omtc. */
export async function bootstrapTrustCodeFromPubkey(pubkeyRaw) {
    if (!(pubkeyRaw instanceof Uint8Array) || pubkeyRaw.length !== 32) {
        throw new Error('bootstrap trust requires a 32-byte Ed25519 public key');
    }
    if (!globalThis.crypto || !globalThis.crypto.subtle) {
        throw new Error('WebCrypto unavailable');
    }
    const input = new Uint8Array(BOOTSTRAP_TRUST_DOMAIN.length + pubkeyRaw.length);
    input.set(BOOTSTRAP_TRUST_DOMAIN, 0);
    input.set(pubkeyRaw, BOOTSTRAP_TRUST_DOMAIN.length);
    const digest = new Uint8Array(await globalThis.crypto.subtle.digest('SHA-256', input));

    let output = '';
    let buffer = 0;
    let bits = 0;
    for (const byte of digest.subarray(0, 16)) {
        buffer = (buffer << 8) | byte;
        bits += 8;
        while (bits >= 5) {
            bits -= 5;
            output += CROCKFORD_BASE32[(buffer >> bits) & 31];
            buffer &= (1 << bits) - 1;
        }
    }
    if (bits > 0) output += CROCKFORD_BASE32[(buffer << (5 - bits)) & 31];
    return output;
}

/** Format a normalized code as five readable groups. */
export function formatBootstrapTrustCode(code) {
    const normalized = validateBootstrapTrustCodeInput(code);
    if (normalized == null) throw new Error('invalid bootstrap trust code');
    return [
        normalized.slice(0, 5),
        normalized.slice(5, 10),
        normalized.slice(10, 15),
        normalized.slice(15, 20),
        normalized.slice(20, 26),
    ].join('-');
}

/** Fixed-length full comparison for normalized trust codes. */
export function bootstrapTrustCodesEqual(left, right) {
    const a = validateBootstrapTrustCodeInput(left);
    const b = validateBootstrapTrustCodeInput(right);
    if (a == null || b == null) return false;
    let difference = 0;
    for (let index = 0; index < 26; index++) {
        difference |= a.charCodeAt(index) ^ b.charCodeAt(index);
    }
    return difference === 0;
}

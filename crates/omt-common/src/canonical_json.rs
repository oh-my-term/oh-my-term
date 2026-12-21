//! Canonical JSON for Ed25519 signing/verification of release manifests.
//!
//! Produces byte-for-byte deterministic output so the Python signer
//! (`scripts/release/sign-manifest.sh`) and the Rust verifier agree on the
//! bytes that were signed. The format matches Python's
//!
//! ```text
//! json.dumps(d, separators=(',',':'), sort_keys=True, ensure_ascii=False)
//! ```
//!
//! UTF-8 encoded. That is: keys sorted lexicographically at every object
//! level, no whitespace between tokens, unicode characters emitted as raw
//! UTF-8 bytes (NOT `\uXXXX`-escaped), standard JSON escapes for `"`, `\`,
//! and control chars.
//!
//! If this module ever disagrees with Python on a given input, every
//! signature generated on one side fails verification on the other — see
//! `canonical_json_tests::python_parity_interop` and
//! `tests/manifest_sign_verify.rs` for the guarding fixtures.

use serde_json::Value;

/// Canonicalize a JSON value into the deterministic byte sequence to be
/// signed.
pub fn canonicalize(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical(&mut out, v);
    out
}

/// Canonicalize after dropping the named top-level field. Used on manifest
/// objects to compute the bytes-to-sign: the `signature` field is spliced in
/// after signing, and verifiers must strip it back out before checking.
pub fn canonicalize_without(v: &Value, key: &str) -> Vec<u8> {
    if let Value::Object(m) = v {
        let mut m2 = m.clone();
        m2.shift_remove(key);
        return canonicalize(&Value::Object(m2));
    }
    canonicalize(v)
}

fn write_canonical(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => write_string(out, s),
        Value::Array(a) => {
            out.push(b'[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(out, item);
            }
            out.push(b']');
        }
        Value::Object(m) => {
            // Sort keys lexicographically by their byte representation —
            // matches Python's `sort_keys=True` on str keys (UTF-8 code-unit
            // order for ASCII, and Python also sorts by str<str which for
            // unicode is code-point order; for manifest keys we only use
            // ASCII so this is safe).
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_string(out, k);
                out.push(b':');
                write_canonical(out, &m[*k]);
            }
            out.push(b'}');
        }
    }
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{08}' => out.extend_from_slice(b"\\b"),
            '\u{0c}' => out.extend_from_slice(b"\\f"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
    out.push(b'"');
}

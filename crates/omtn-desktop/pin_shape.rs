/// Canonical standard base64 of 32 bytes (an Ed25519 public key) is exactly
/// 44 chars: 43 alphabet chars plus one mandatory '=' padding. Kept
/// dependency-free (build scripts cannot use [build-dependencies] here);
/// included by build.rs and by the main.rs test module so the exact same
/// code is exercised by tests (issue #182: the first cut rejected the
/// canonical padding char and broke production builds).
pub fn release_pin_shape_error(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() != 44 {
        return Some(format!("wrong length {} (expected 44)", bytes.len()));
    }
    if !bytes[..43]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return Some("contains non-base64 characters".to_string());
    }
    if bytes[43] != b'=' {
        return Some("missing the canonical '=' padding".to_string());
    }
    None
}

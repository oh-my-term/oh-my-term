//! Tests for the `canonical_json` module — written BEFORE the implementation
//! per TDD. Registered via `#[cfg(test)] mod canonical_json_tests;` in lib.rs.

use crate::canonical_json::{canonicalize, canonicalize_without};
use serde_json::json;

#[test]
fn stable_key_order() {
    // Keys must be sorted lexicographically, not preserved in input order.
    let v = json!({"b": 2, "a": 1, "c": 3});
    assert_eq!(canonicalize(&v), br#"{"a":1,"b":2,"c":3}"#.to_vec());
}

#[test]
fn no_whitespace() {
    // Compact output — no spaces around `,` or `:`, even with nested values.
    let v = json!({"x": [1, 2, {"y": "z"}]});
    assert_eq!(canonicalize(&v), br#"{"x":[1,2,{"y":"z"}]}"#.to_vec());
}

#[test]
fn strip_signature_field() {
    // canonicalize_without drops the named top-level key before canonicalizing.
    let v = json!({"sha256": "abc", "signature": "IGNORE", "version": "1"});
    assert_eq!(
        canonicalize_without(&v, "signature"),
        br#"{"sha256":"abc","version":"1"}"#.to_vec()
    );
}

#[test]
fn unicode_not_escaped_unless_required() {
    // Unicode chars are emitted as raw UTF-8 bytes, NOT \uXXXX escaped —
    // matches Python's `json.dumps(..., ensure_ascii=False)`.
    let v = json!({"name": "测试"});
    assert_eq!(canonicalize(&v), r#"{"name":"测试"}"#.as_bytes().to_vec());
}

#[test]
fn nested_objects_sorted_recursively() {
    // Inner objects are also sorted, independently of outer order.
    let v = json!({"z": {"b": 2, "a": 1}, "a": {"y": 2, "x": 1}});
    assert_eq!(
        canonicalize(&v),
        br#"{"a":{"x":1,"y":2},"z":{"a":1,"b":2}}"#.to_vec()
    );
}

#[test]
fn array_order_preserved() {
    // Array element order is meaningful — do NOT sort.
    let v = json!([3, 1, 2]);
    assert_eq!(canonicalize(&v), b"[3,1,2]".to_vec());
}

#[test]
fn strings_escape_control_chars() {
    // Control chars and JSON metacharacters must be escaped exactly like Python.
    let v = json!({"s": "a\"b\\c\nd\te"});
    assert_eq!(canonicalize(&v), br#"{"s":"a\"b\\c\nd\te"}"#.to_vec());
}

#[test]
fn canonicalize_without_is_noop_on_missing_key() {
    let v = json!({"a": 1, "b": 2});
    assert_eq!(
        canonicalize_without(&v, "signature"),
        br#"{"a":1,"b":2}"#.to_vec()
    );
}

#[test]
fn canonicalize_without_on_non_object_noops() {
    // Stripping a key from a non-object passes through canonicalize unchanged.
    let v = json!([1, 2, 3]);
    assert_eq!(canonicalize_without(&v, "signature"), b"[1,2,3]".to_vec());
}

#[test]
fn python_parity_interop() {
    // CRITICAL parity check: Python's
    //   json.dumps(d, separators=(',',':'), sort_keys=True, ensure_ascii=False)
    // must produce the identical byte sequence for this input. The expected
    // bytes below were generated with Python 3.12; if this test fails, the
    // Rust canonicalizer disagrees with the signer and ALL signatures will be
    // invalid across the Python/Rust boundary.
    let v = json!({
        "name": "测试",
        "nested": {"b": 2, "a": 1},
        "arr": [3, 1, 2, {"z": 26, "y": 25}],
        "sha256": "deadbeef",
    });
    let expected = r#"{"arr":[3,1,2,{"y":25,"z":26}],"name":"测试","nested":{"a":1,"b":2},"sha256":"deadbeef"}"#;
    assert_eq!(canonicalize(&v), expected.as_bytes().to_vec());
}

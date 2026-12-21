//! Shared types for the omtc↔omts reconcile wire protocol.
//!
//! Sent by omtc-terminal after it reconnects to omts and pulls live + recently-
//! exited session lists from pty-holder. The carrier is the body of a
//! `TypeReconcile` frame (JSON-serialized).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

fn default_exited_at() -> DateTime<Utc> {
    Utc::now()
}

/// A pty-holder session that exited recently. Pty-holder retains these in a
/// short-lived LRU so omts can authoritatively tombstone the corresponding DB
/// row even if omtc-terminal wasn't connected to receive the live `exited`
/// broadcast.
///
/// Fields use `#[serde(default)]` so a future omtc that omits one of these
/// (e.g. a renamed/dropped field) still produces a parseable record rather
/// than failing the whole reconcile payload deserialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExitRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default = "default_exited_at")]
    pub exited_at: DateTime<Utc>,
}

/// Body of a `TypeReconcile` frame from omtc.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ReconcilePayload {
    pub live: Vec<String>,
    #[serde(default)]
    pub recently_exited: Vec<ExitRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_roundtrip_full() {
        let p = ReconcilePayload {
            live: vec!["sid-a".into(), "sid-b".into()],
            recently_exited: vec![ExitRecord {
                id: "sid-c".into(),
                exit_code: 0,
                exited_at: Utc::now(),
            }],
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: ReconcilePayload = serde_json::from_str(&json).unwrap();
        assert_eq!(back.live, p.live);
        assert_eq!(back.recently_exited.len(), 1);
        assert_eq!(back.recently_exited[0].id, "sid-c");
        assert_eq!(back.recently_exited[0].exit_code, 0);
    }

    #[test]
    fn payload_deserializes_without_recently_exited_field() {
        // recently_exited field is optional (defaults to empty vec).
        let json = r#"{"live":["x","y"]}"#;
        let p: ReconcilePayload = serde_json::from_str(json).unwrap();
        assert_eq!(p.live, vec!["x".to_string(), "y".to_string()]);
        assert!(p.recently_exited.is_empty());
    }

    #[test]
    fn exit_record_deserializes_with_all_fields_missing() {
        // Forward-compat: an ExitRecord JSON object missing every field still
        // deserializes via #[serde(default)] — id="", exit_code=0, exited_at≈now.
        let before = Utc::now();
        let r: ExitRecord = serde_json::from_str("{}").unwrap();
        let after = Utc::now();
        assert_eq!(r.id, "");
        assert_eq!(r.exit_code, 0);
        assert!(r.exited_at >= before && r.exited_at <= after);
    }

    #[test]
    fn payload_rejects_legacy_string_array() {
        // Old wire format was a bare JSON array of session IDs. Hard-cut: must NOT
        // round-trip into a ReconcilePayload.
        let json = r#"["sid-a","sid-b"]"#;
        let res: Result<ReconcilePayload, _> = serde_json::from_str(json);
        assert!(
            res.is_err(),
            "legacy array must not parse as ReconcilePayload"
        );
    }
}

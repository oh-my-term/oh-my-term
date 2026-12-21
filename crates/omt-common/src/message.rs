use serde::{Deserialize, Serialize};

/// Terminal-mode end-state reported alongside a snapshot (issue #8 fix,
/// 2026-10). The holder knows these from its resident parser — they ride
/// the trailing snapshot confirmation so the receiver can VERIFY its
/// post-replay state instead of trusting the mode-prefix byte chain
/// (one lost link there silently left fullscreen TUIs in the normal
/// buffer: touch drag became page scroll while PgUp/PgDn kept working).
/// Enum values mirror proto SnapshotModesV2 (field comments there are
/// authoritative); only the subset the fix verifies is carried.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SnapshotModesInfo {
    /// 1=normal, 2=alternate; 0 invalid (never sent).
    pub active_buffer: u32,
    /// 0=NONE, 1=X10, 2=VT200, 3=DRAG, 4=ANY.
    pub mouse_protocol: u32,
    /// 0=DEFAULT, 1=SGR, 2=SGR_PIXELS (vt100's legacy UTF-8 encoding maps
    /// to 0: xterm.js cannot decode it anyway, and the restore path only
    /// ever needs to re-arm what the TUI expects).
    pub mouse_encoding: u32,
}

fn is_zero(v: &i32) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Internal message format used in hub channels and handler logic.
/// Converted to/from binary proto frames at the WebSocket boundary.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TerminalMessage {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cmd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub env: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cols: i32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rows: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    #[serde(default, rename = "_req_id", skip_serializing_if = "String::is_empty")]
    pub req_id: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_bytes: i32,
    /// Multi-node (§4): owning node for `moved` / `reconnect_hint`. Class B
    /// routing coordinate — must stay plaintext (the LB needs it).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub node_id: i32,
    /// P2P data plane: negotiation attempt id for `p2p_signal` (routes omtc's
    /// point-to-point replies back to the originating observer).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub attempt: u32,
    /// P2P data plane: viewer sender_id for `p2p_state` (omtc is the reporting
    /// authority; omts maps sender_id to the observer conn).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub sender_id: u32,
    /// P2P data plane: acked watermark carried in `header.seq` of `p2p_ack`
    /// (Class B header-only; the value belongs to the counterparty's seq
    /// space, so it cannot ride the encrypted seq stamping path).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ack_seq: u64,
    /// P2P data plane (`p2p_ack` only, issue #15): seqs the receiver
    /// ABANDONED — never arrived, or dispatch-refused — carried in
    /// `header.ack_abandoned`. The sender drops these from its unacked
    /// tail: the loss is by explicit agreement, never silently behind
    /// the watermark. Absent elsewhere; old peers ignore it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ack_abandoned: Vec<u64>,
    /// P2P data plane (`p2p_ack` only, issue #15): the watermark jumped
    /// past a pathological seq span — everything at or below it that was
    /// not individually NACKed is abandoned by range.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ack_reset: bool,
    /// `snapshot-confirmation` resize only (issue #8 fix): the holder's
    /// terminal-mode end-state for the snapshot that confirm closes.
    /// Absent everywhere else; old peers ignore the unknown field.
    #[serde(default, rename = "snapshotModes", skip_serializing_if = "Option::is_none")]
    pub snapshot_modes: Option<SnapshotModesInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_message_default_has_empty_fields() {
        let msg = TerminalMessage::default();
        assert!(msg.msg_type.is_empty());
        assert!(msg.session_id.is_empty());
        assert!(msg.data.is_empty());
        assert!(msg.cmd.is_empty());
        assert!(msg.args.is_empty());
        assert!(msg.cwd.is_empty());
        assert!(msg.env.is_empty());
        assert!(msg.name.is_empty());
        assert_eq!(msg.cols, 0);
        assert_eq!(msg.rows, 0);
        assert!(msg.status.is_empty());
        assert_eq!(msg.exit_code, 0);
        assert!(msg.device_id.is_empty());
        assert!(msg.req_id.is_empty());
        assert_eq!(msg.max_bytes, 0);
        assert_eq!(msg.node_id, 0);
    }

    #[test]
    fn terminal_message_json_roundtrip_full_fields() {
        let original = TerminalMessage {
            msg_type: "create".into(),
            session_id: "sess-abc".into(),
            data: "some-data".into(),
            cmd: "/bin/bash".into(),
            args: "-l".into(),
            cwd: "/home/user".into(),
            env: r#"{"TERM":"xterm-256color"}"#.into(),
            name: "my shell".into(),
            cols: 120,
            rows: 40,
            status: "running".into(),
            exit_code: 0,
            device_id: "dev-001".into(),
            req_id: "req-xyz".into(),
            max_bytes: 65536,
            node_id: 2,
            attempt: 7,
            sender_id: 5,
            ack_seq: 4242,
            ack_abandoned: vec![11, 12],
            ack_reset: true,
            snapshot_modes: Some(SnapshotModesInfo {
                active_buffer: 2,
                mouse_protocol: 3,
                mouse_encoding: 1,
            }),
        };

        let json = serde_json::to_string(&original).expect("serialize failed");
        let decoded: TerminalMessage = serde_json::from_str(&json).expect("deserialize failed");

        assert_eq!(decoded.msg_type, original.msg_type);
        assert_eq!(decoded.session_id, original.session_id);
        assert_eq!(decoded.data, original.data);
        assert_eq!(decoded.cmd, original.cmd);
        assert_eq!(decoded.args, original.args);
        assert_eq!(decoded.cwd, original.cwd);
        assert_eq!(decoded.env, original.env);
        assert_eq!(decoded.name, original.name);
        assert_eq!(decoded.cols, original.cols);
        assert_eq!(decoded.rows, original.rows);
        assert_eq!(decoded.status, original.status);
        assert_eq!(decoded.exit_code, original.exit_code);
        assert_eq!(decoded.device_id, original.device_id);
        assert_eq!(decoded.req_id, original.req_id);
        assert_eq!(decoded.max_bytes, original.max_bytes);
        assert_eq!(decoded.node_id, original.node_id);
        assert_eq!(decoded.attempt, original.attempt);
        assert_eq!(decoded.sender_id, original.sender_id);
        assert_eq!(decoded.ack_seq, original.ack_seq);
        assert_eq!(decoded.ack_abandoned, original.ack_abandoned);
        assert_eq!(decoded.ack_reset, original.ack_reset);
        // Issue #8: the snapshot trailing confirmation's mode payload
        // survives the hub's JSON round-trip under its camelCase name.
        assert_eq!(decoded.snapshot_modes, original.snapshot_modes);
    }

    #[test]
    fn terminal_message_json_omits_zero_and_empty_fields() {
        let msg = TerminalMessage {
            msg_type: "output".into(),
            session_id: "s1".into(),
            data: "hello".into(),
            ..Default::default()
        };

        let json = serde_json::to_string(&msg).expect("serialize failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        // Zero/empty optional fields should be absent
        assert!(v.get("cols").is_none(), "cols should be omitted when 0");
        assert!(v.get("rows").is_none(), "rows should be omitted when 0");
        assert!(v.get("cmd").is_none(), "cmd should be omitted when empty");
        assert!(
            v.get("exit_code").is_none(),
            "exit_code should be omitted when 0"
        );

        // Present fields should appear
        assert_eq!(v["type"], "output");
        assert_eq!(v["session_id"], "s1");
        assert_eq!(v["data"], "hello");
    }

    #[test]
    fn terminal_message_json_rename_type_field() {
        // msg_type serializes as "type", req_id as "_req_id"
        let msg = TerminalMessage {
            msg_type: "resize".into(),
            session_id: "s2".into(),
            cols: 80,
            rows: 24,
            req_id: "r1".into(),
            ..Default::default()
        };

        let json = serde_json::to_string(&msg).expect("serialize failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        assert_eq!(v["type"], "resize", "msg_type should serialize as 'type'");
        assert_eq!(v["_req_id"], "r1", "req_id should serialize as '_req_id'");
        assert!(
            v.get("msg_type").is_none(),
            "raw field name should not appear"
        );
        assert!(
            v.get("req_id").is_none(),
            "raw req_id field name should not appear"
        );
    }

    #[test]
    fn terminal_message_deserialize_from_json_with_renamed_fields() {
        let json =
            r#"{"type":"status","session_id":"s3","status":"exited","exit_code":1,"_req_id":"r2"}"#;
        let msg: TerminalMessage = serde_json::from_str(json).expect("deserialize failed");

        assert_eq!(msg.msg_type, "status");
        assert_eq!(msg.session_id, "s3");
        assert_eq!(msg.status, "exited");
        assert_eq!(msg.exit_code, 1);
        assert_eq!(msg.req_id, "r2");
    }
}

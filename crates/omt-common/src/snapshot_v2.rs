//! Snapshot V2 wire validation and transaction assembly (gitea#8).
//!
//! Authority: release/docs/plans/touch-scroll-snapshot-v2/wire-spec.md §3-§5
//! and docs/contracts/remote-terminal.md C3.4. This module is the Rust
//! reference validator shared by the holder sender (M2) and the fixed-vector
//! tests; the browser mirror lands with the frontend arbiter (M4). It never
//! sits on the output hot path — validation runs per snapshot frame, and
//! frames only exist once a viewer has negotiated V2.
//!
//! Two validation layers, deliberately separate:
//! - [`validate_frame`] checks a single decoded frame against the structural
//!   contract (version, phase↔payload, identity field widths, caps, mode
//!   value ranges, wire-level consistency of the eligibility flags).
//! - [`check_no_duplicate_fields`] scans the RAW wire bytes for duplicated
//!   field numbers. protobuf decoding is last-value-wins: by the time a
//!   frame is a `SnapshotFrameV2`, duplicate identity or oneof payloads have
//!   already been silently merged. The wire-spec forbids relying on that —
//!   senders must not emit duplicates, receivers must reject them, and this
//!   scan is how a receiver sees them at all.
//!
//! Integer rule: every `uint64` length is checked against the caps as u64
//! (overflow-free) BEFORE any conversion to a platform index — a JS receiver
//! mirrors the same order so neither side ever materializes
//! `Number(2**64-1)` into an allocation.

use crate::proto::v3::{
    SnapshotBeginV2, SnapshotChunkV2, SnapshotEndV2, SnapshotFrameV2, SnapshotIdentityV2,
    SnapshotModesV2, SnapshotPhaseV2,
};

/// `SnapshotFrameV2.version` — the only accepted value (wire-spec §3).
pub const SNAPSHOT_V2_VERSION: u32 = 2;
/// Cap: one `SnapshotChunkV2.data` ≤ 64 KiB (main-session ratified 2026-09-16).
pub const MAX_CHUNK_BYTES: u64 = 64 * 1024;
/// Cap: reassembled payload ≤ 16 MiB.
pub const MAX_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;
/// Cap: 1 ≤ chunk_count ≤ 256 for non-empty payloads.
pub const MAX_CHUNK_COUNT: u64 = 256;
/// Data-plane marker every V2 frame must carry in `Header.status`
/// (enforced on send in `proto::terminal_msg_to_parts`).
pub const SNAPSHOT_V2_STATUS: &str = "snapshot";

/// Field widths from wire-spec §2 (`SnapshotIdentityV2`).
pub const VIEWER_ID_LEN: usize = 32;
pub const CONN_GEN_LEN: usize = 16;
pub const SOURCE_ID_LEN: usize = 32;
pub const HOLDER_GEN_LEN: usize = 16;
pub const REQ_ID_LEN: usize = 16;
pub const SNAPSHOT_ID_LEN: usize = 16;

/// Structural validation failure. Variants carry the rule that was violated;
/// they are stable enough for tests to pin but are NOT the wire ABORT reason
/// codes (those are holder-authored, e.g. `limit-exceeded`).
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SnapshotV2Error {
    #[error("version must be 2, got {0}")]
    Version(u32),
    #[error("phase UNSPECIFIED")]
    PhaseUnspecified,
    #[error("unknown phase value {0}")]
    UnknownPhase(i32),
    #[error("phase {phase:?} does not match payload {payload}")]
    PhasePayloadMismatch {
        phase: String,
        payload: &'static str,
    },
    #[error("no payload for phase {0:?}")]
    MissingPayload(String),
    #[error("identity: {0}")]
    Identity(String),
    #[error("begin: {0}")]
    Begin(String),
    #[error("chunk: {0}")]
    Chunk(String),
    #[error("end: {0}")]
    End(String),
    #[error("abort: {0}")]
    Abort(String),
    #[error("modes: {0}")]
    Modes(String),
    #[error("duplicate field {field} at {level}")]
    DuplicateField { level: &'static str, field: u32 },
    #[error("wire scan: {0}")]
    WireScan(String),
    #[error("transaction: {0}")]
    Transaction(String),
}

fn phase_name(p: SnapshotPhaseV2) -> String {
    format!("{p:?}")
}

fn validate_identity(id: &SnapshotIdentityV2) -> Result<(), SnapshotV2Error> {
    if id.sid.is_empty() {
        return Err(SnapshotV2Error::Identity("sid empty".into()));
    }
    // All-zero ids are forbidden (a pre-BEGIN ABORT still allocates a
    // snapshot_id; all-zero placeholders are protocol errors, wire-spec §2).
    let fixed = [
        ("viewer_id", &id.viewer_id, VIEWER_ID_LEN),
        ("viewer_conn_gen", &id.viewer_conn_gen, CONN_GEN_LEN),
        ("source_id", &id.source_id, SOURCE_ID_LEN),
        ("holder_gen", &id.holder_gen, HOLDER_GEN_LEN),
        ("req_id", &id.req_id, REQ_ID_LEN),
        ("snapshot_id", &id.snapshot_id, SNAPSHOT_ID_LEN),
    ];
    for (name, bytes, want) in fixed {
        if bytes.len() != want {
            return Err(SnapshotV2Error::Identity(format!(
                "{name} must be {want} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes.iter().all(|&b| b == 0) {
            return Err(SnapshotV2Error::Identity(format!("{name} is all-zero")));
        }
    }
    Ok(())
}

fn validate_modes(m: &SnapshotModesV2) -> Result<(), SnapshotV2Error> {
    // active_buffer: 1=normal, 2=alternate; 0 (unset) is invalid — an unknown
    // buffer state must fail, not default.
    if m.active_buffer != 1 && m.active_buffer != 2 {
        return Err(SnapshotV2Error::Modes(format!(
            "active_buffer must be 1 or 2, got {}",
            m.active_buffer
        )));
    }
    if m.mouse_protocol > 4 {
        return Err(SnapshotV2Error::Modes(format!(
            "mouse_protocol out of range: {}",
            m.mouse_protocol
        )));
    }
    if m.mouse_encoding > 2 {
        return Err(SnapshotV2Error::Modes(format!(
            "mouse_encoding out of range: {}",
            m.mouse_encoding
        )));
    }
    Ok(())
}

fn validate_begin(b: &SnapshotBeginV2) -> Result<(), SnapshotV2Error> {
    use crate::proto::v3::SnapshotKindV2;
    let err = |msg: String| SnapshotV2Error::Begin(msg);
    // kind must be declared: KIND_UNSPECIFIED on a decoded BEGIN is either a
    // sender bug or a frame from a half-implemented holder — both refuse.
    let kind = SnapshotKindV2::try_from(b.kind)
        .map_err(|_| err(format!("unknown kind value {}", b.kind)))?;
    if kind == SnapshotKindV2::KindUnspecified {
        return Err(err("kind must be NORMALIZED or RAW".into()));
    }
    // Partition arithmetic, checked as u64 before any usize use.
    if b.total_len > MAX_PAYLOAD_BYTES {
        return Err(err(format!(
            "total_len {} exceeds cap {MAX_PAYLOAD_BYTES}",
            b.total_len
        )));
    }
    let sum = b
        .prefix_len
        .checked_add(b.body_len)
        .and_then(|v| v.checked_add(b.continuation_len))
        .ok_or_else(|| err("length sum overflows u64".into()))?;
    if sum != b.total_len {
        return Err(err(format!(
            "partition lengths {sum} != total_len {}",
            b.total_len
        )));
    }
    // Empty payload: total_len=0, chunk_count=0, no chunks follow.
    // Non-empty: 1..=256.
    if b.total_len == 0 {
        if b.chunk_count != 0 {
            return Err(err("empty payload must declare chunk_count=0".into()));
        }
        if b.prefix_len != 0 || b.body_len != 0 || b.continuation_len != 0 {
            return Err(err(
                "empty payload must declare zero partition lengths".into()
            ));
        }
    } else if b.chunk_count == 0 || b.chunk_count as u64 > MAX_CHUNK_COUNT {
        return Err(err(format!(
            "non-empty payload needs 1..={MAX_CHUNK_COUNT} chunks, got {}",
            b.chunk_count
        )));
    }
    // Unknown geometry fails — never guess 0x0 (wire-spec §6).
    if b.cols == 0 || b.rows == 0 {
        return Err(err(format!("unknown geometry {}x{}", b.cols, b.rows)));
    }
    if let Some(m) = &b.modes {
        validate_modes(m).map_err(|e| err(format!("modes: {e}")))?;
    }
    // Raw (wire-spec §6): best-effort display only — never full, prefix and
    // continuation are EMPTY (the raw history is replayed in order; there is
    // no trusted baseline to derive a mode prefix from).
    if kind == SnapshotKindV2::Raw {
        if b.full_eligible {
            return Err(err("raw snapshots are never full_eligible".into()));
        }
        if b.prefix_len != 0 || b.continuation_len != 0 {
            return Err(err("raw prefix/continuation lengths must be zero".into()));
        }
    }
    // defaults_known wrapper is MANDATORY on a V2 BEGIN (wire-spec §6 table:
    // "V2 BEGIN 缺少 field9 → 拒绝该事务；不能中途切 legacy"). prost maps
    // google.protobuf.BoolValue to Option<bool>, so None is exactly the
    // forbidden absent-wrapper case; Some(false) ("cannot confirm
    // all-defaults") is accepted.
    let Some(defaults_known) = b.defaults_known else {
        return Err(err(
            "defaults_known wrapper missing (field 9 must be present: true, false, or explicit false-presence)"
                .into(),
        ));
    };
    // defaults_known=true conflicts with explicit non-default modes — the
    // metadata is inconsistent, reject the whole BEGIN (wire-spec §6 table:
    // true ∧ conflict ⇒ reject; do NOT silently pick one side).
    if defaults_known && let Some(m) = &b.modes {
        let all_default = m.active_buffer == 1
            && m.mouse_protocol == 0
            && m.mouse_encoding == 0
            && !m.focus
            && !m.app_cursor
            && !m.app_keypad
            && !m.bracketed_paste;
        if !all_default {
            return Err(err(
                "defaults_known=true contradicts explicit non-default modes".into(),
            ));
        }
    }
    // full_eligible is the conjunction of EVERY eligibility axis the wire
    // can see (contract C2.1: kind ∧ safe ∧ tracker.trusted ∧ !poisoned ∧
    // trustedBaseline ∧ !bodyTruncated ∧ geometryKnown(already checked:
    // cols/rows>0) ∧ modesRestorable ∧ attrsSupported ∧ wrapRestorable ∧
    // continuationComplete ∧ decoderEquivalenceVerified). Any single false
    // axis with full_eligible=true is contradictory metadata — reject.
    if b.full_eligible {
        let failed: Vec<&str> = [
            if kind != SnapshotKindV2::Normalized {
                Some("kind must be NORMALIZED for full")
            } else {
                None
            },
            (!b.tracker_trusted).then_some("tracker_trusted"),
            b.screen_poisoned.then_some("screen_poisoned"),
            b.body_truncated.then_some("body_truncated"),
            (!b.trusted_baseline).then_some("trusted_baseline"),
            (!b.continuation_complete).then_some("continuation_complete"),
            (!b.decoder_equivalence_verified).then_some("decoder_equivalence_verified"),
            (!b.attrs_supported).then_some("attrs_supported"),
            (!b.wrap_restorable).then_some("wrap_restorable"),
            (!b.safe_boundary).then_some("safe_boundary"),
            (!b.modes_restorable).then_some("modes_restorable"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if !failed.is_empty() {
            return Err(err(format!(
                "full_eligible=true contradicts failed axes: {}",
                failed.join(", ")
            )));
        }
    } else if b.partial_reason.iter().any(|r| r.is_empty()) {
        // The reason list must carry actual stable codes — an empty string
        // element is a placeholder that says nothing (round-2 finding).
        return Err(err(
            "partial_reason elements must be non-empty reason codes".into(),
        ));
    } else if b.partial_reason.is_empty() {
        // "…都要求 full_eligible=false 且给非空 partial_reason" (wire-spec §6)
        // — a partial without a reason code is undebuggable on real devices.
        return Err(err(
            "full_eligible=false requires a non-empty partial_reason".into(),
        ));
    }
    Ok(())
}

/// Validate one decoded frame (see module docs). `header_sid` is the outer
/// `Header.sid`; `identity.sid` must equal it (wire-spec §2 — receivers must
/// not trust context to carry identity).
pub fn validate_frame(frame: &SnapshotFrameV2, header_sid: &str) -> Result<(), SnapshotV2Error> {
    if frame.version != SNAPSHOT_V2_VERSION {
        return Err(SnapshotV2Error::Version(frame.version));
    }
    let id = frame
        .identity
        .as_ref()
        .ok_or_else(|| SnapshotV2Error::Identity("identity missing".into()))?;
    validate_identity(id)?;
    if id.sid != header_sid {
        return Err(SnapshotV2Error::Identity(format!(
            "identity.sid {sid:?} != header.sid {header_sid:?}",
            sid = id.sid
        )));
    }
    // prost models the enum field as i32: 0 = UNSPECIFIED, any other
    // unrecognized value is a sender bug or corruption — both refuse.
    let phase = SnapshotPhaseV2::try_from(frame.phase)
        .map_err(|_| SnapshotV2Error::UnknownPhase(frame.phase))?;
    if phase == SnapshotPhaseV2::PhaseUnspecified {
        return Err(SnapshotV2Error::PhaseUnspecified);
    }
    match phase {
        SnapshotPhaseV2::BeginMeta => match &frame.payload {
            Some(snapshot_frame_v2::Payload::Begin(b)) => validate_begin(b),
            other => Err(SnapshotV2Error::PhasePayloadMismatch {
                phase: phase_name(phase),
                payload: payload_name(other),
            }),
        },
        SnapshotPhaseV2::Chunk => match &frame.payload {
            Some(snapshot_frame_v2::Payload::Chunk(c)) => validate_chunk(c),
            other => Err(SnapshotV2Error::PhasePayloadMismatch {
                phase: phase_name(phase),
                payload: payload_name(other),
            }),
        },
        SnapshotPhaseV2::End => match &frame.payload {
            Some(snapshot_frame_v2::Payload::End(e)) => validate_end(e),
            other => Err(SnapshotV2Error::PhasePayloadMismatch {
                phase: phase_name(phase),
                payload: payload_name(other),
            }),
        },
        SnapshotPhaseV2::Abort => match &frame.payload {
            Some(snapshot_frame_v2::Payload::Abort(a)) => validate_abort(a),
            other => Err(SnapshotV2Error::PhasePayloadMismatch {
                phase: phase_name(phase),
                payload: payload_name(other),
            }),
        },
        SnapshotPhaseV2::PhaseUnspecified => unreachable!("rejected above"),
    }
}

pub mod snapshot_frame_v2 {
    /// Re-exported oneof module so callers can pattern-match without
    /// importing the generated path directly.
    pub use crate::proto::v3::snapshot_frame_v2::*;
}

fn payload_name(p: &Option<snapshot_frame_v2::Payload>) -> &'static str {
    match p {
        None => "none",
        Some(snapshot_frame_v2::Payload::Begin(_)) => "begin",
        Some(snapshot_frame_v2::Payload::Chunk(_)) => "chunk",
        Some(snapshot_frame_v2::Payload::End(_)) => "end",
        Some(snapshot_frame_v2::Payload::Abort(_)) => "abort",
    }
}

fn validate_chunk(c: &SnapshotChunkV2) -> Result<(), SnapshotV2Error> {
    if c.data.is_empty() {
        return Err(SnapshotV2Error::Chunk("chunk data empty".into()));
    }
    if c.data.len() as u64 > MAX_CHUNK_BYTES {
        return Err(SnapshotV2Error::Chunk(format!(
            "chunk data {} exceeds cap {MAX_CHUNK_BYTES}",
            c.data.len()
        )));
    }
    Ok(())
}

fn validate_end(e: &SnapshotEndV2) -> Result<(), SnapshotV2Error> {
    if e.sha256.len() != 32 {
        return Err(SnapshotV2Error::End(format!(
            "sha256 must be the 32-byte raw digest, got {} bytes",
            e.sha256.len()
        )));
    }
    Ok(())
}

fn validate_abort(a: &crate::proto::v3::SnapshotAbortV2) -> Result<(), SnapshotV2Error> {
    if a.reason.is_empty() {
        return Err(SnapshotV2Error::Abort("reason empty".into()));
    }
    Ok(())
}

// ── Raw-wire duplicate-field scan ─────────────────────────────────────

/// Walk one protobuf message level and return its field numbers in wire
/// order. Recursion is the CALLER's decision — this only reads tags and
/// skips values by wire type, so `bytes` fields are never misparsed as
/// submessages. Returns an error on malformed tag streams or the deprecated
/// wire groups (3/4), which our encoder never emits.
fn scan_field_numbers(mut buf: &[u8]) -> Result<Vec<u32>, SnapshotV2Error> {
    let mut fields = Vec::new();
    while !buf.is_empty() {
        let (tag, rest) = read_varint(buf)?;
        // Check the field number in u64 BEFORE narrowing to u32 — a tag
        // like 2^32+99 would otherwise truncate to 99 and slip past the
        // ceiling check below.
        let field_num = tag >> 3;
        if field_num == 0 {
            return Err(SnapshotV2Error::WireScan("field number 0".into()));
        }
        if field_num > MAX_FIELD_NUMBER as u64 {
            return Err(SnapshotV2Error::WireScan(format!(
                "field number {field_num} exceeds protobuf maximum {MAX_FIELD_NUMBER}"
            )));
        }
        let field = field_num as u32;
        match tag & 7 {
            0 => {
                let (_, rest) = read_varint(rest)?;
                buf = rest;
            }
            1 => {
                if rest.len() < 8 {
                    return Err(SnapshotV2Error::WireScan("truncated fixed64".into()));
                }
                buf = &rest[8..];
            }
            2 => {
                let (len, rest) = read_varint(rest)?;
                let len = usize::try_from(len)
                    .map_err(|_| SnapshotV2Error::WireScan("length overflows usize".into()))?;
                if rest.len() < len {
                    return Err(SnapshotV2Error::WireScan(
                        "truncated length-delimited".into(),
                    ));
                }
                buf = &rest[len..];
            }
            5 => {
                if rest.len() < 4 {
                    return Err(SnapshotV2Error::WireScan("truncated fixed32".into()));
                }
                buf = &rest[4..];
            }
            w => {
                return Err(SnapshotV2Error::WireScan(format!(
                    "deprecated wire type {w}"
                )));
            }
        }
        fields.push(field);
    }
    Ok(fields)
}

fn read_varint(mut buf: &[u8]) -> Result<(u64, &[u8]), SnapshotV2Error> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    loop {
        let Some((&b, rest)) = buf.split_first() else {
            return Err(SnapshotV2Error::WireScan("truncated varint".into()));
        };
        // A 64-bit varint is at most 10 bytes, and the 10th byte may only
        // carry bit 0 — anything higher would be shifted out of u64.
        // checked_shl checks the shift AMOUNT, not lost bits, so the last
        // byte needs this explicit bound.
        if shift == 63 && b > 0x01 {
            return Err(SnapshotV2Error::WireScan(
                "varint 10th byte overflows u64".into(),
            ));
        }
        value |= u64::from(b & 0x7f)
            .checked_shl(shift)
            .ok_or_else(|| SnapshotV2Error::WireScan("varint overflows u64".into()))?;
        buf = rest;
        if b & 0x80 == 0 {
            return Ok((value, buf));
        }
        shift += 7;
        if shift >= 64 {
            return Err(SnapshotV2Error::WireScan("varint too long".into()));
        }
    }
}

/// protobuf field numbers stop at 2^29-1 (536,870,911) — a larger number in
/// a tag is a malformed stream, not a forward-compatible extension.
const MAX_FIELD_NUMBER: u32 = (1 << 29) - 1;

/// Reject duplicates among the KNOWN SINGULAR fields of one level. Repeated
/// fields (BEGIN field 13 `partial_reason`) and ordinary unknown extension
/// fields may legally appear multiple times — wire-spec §4: "Ordinary
/// unknown additional fields may be skipped" — so a blanket any-duplicate
/// rule would misreject legal senders. What stays forbidden is a duplicated
/// oneof, identity field, or key singular metadata field, where protobuf
/// last-value-wins would silently swap semantics.
fn reject_duplicate_known_singular(
    fields: &[u32],
    level: &'static str,
    is_known_singular: impl Fn(u32) -> bool,
) -> Result<(), SnapshotV2Error> {
    let mut seen = std::collections::HashSet::new();
    for &f in fields {
        if !is_known_singular(f) {
            continue;
        }
        if !seen.insert(f) {
            return Err(SnapshotV2Error::DuplicateField { level, field: f });
        }
    }
    Ok(())
}

/// Reject duplicated KNOWN-SINGULAR field numbers anywhere in a V2 frame's
/// raw wire bytes.
///
/// Scans the frame level, the identity submessage (field 3), the oneof
/// payload submessage (4-7), and the BEGIN's nested wrappers
/// (defaults_known=9, modes=19). Field-number to schema mapping:
/// - frame: 1=version, 2=phase, 3=identity (all singular); 4..=7 is the
///   payload oneof, checked for exclusivity below.
/// - identity: 1..=7 all singular.
/// - BEGIN: 1..=12 and 14..=27 singular, 13 `partial_reason` repeated.
/// - CHUNK/END: 1..=3; ABORT: 1; nested BoolValue: 1; Modes: 1..=7.
///
/// Unknown numbers beyond these sets are future extension fields — skipped
/// for duplicate purposes (they still must parse as a well-formed tag
/// stream), never misread as an attack.
pub fn check_no_duplicate_fields(body: &[u8]) -> Result<(), SnapshotV2Error> {
    let top = scan_field_numbers(body)?;
    reject_duplicate_known_singular(&top, "frame", |f| matches!(f, 1..=3))?;
    // Oneof exclusivity: >1 of fields 4..=7 means two payload submessages —
    // different field numbers, so the singular scan above cannot catch it.
    let oneof_count = top.iter().filter(|&&f| (4..=7).contains(&f)).count();
    if oneof_count > 1 {
        return Err(SnapshotV2Error::DuplicateField {
            level: "frame.oneof",
            field: 4,
        });
    }
    // Recurse into identity (field 3).
    if let Some(id_bytes) = field_bytes(body, 3) {
        let fields = scan_field_numbers(id_bytes)?;
        reject_duplicate_known_singular(&fields, "identity", |f| (1..=7).contains(&f))?;
    }
    // Recurse into whichever payload is present.
    for f in 4..=7u32 {
        if let Some(p) = field_bytes(body, f) {
            let fields = scan_field_numbers(p)?;
            match f {
                4 => reject_duplicate_known_singular(
                    &fields,
                    "begin",
                    |fl| matches!(fl, 1..=12 | 14..=27),
                )?,
                5 | 6 => {
                    reject_duplicate_known_singular(&fields, "payload", |fl| (1..=3).contains(&fl))?
                }
                _ => reject_duplicate_known_singular(&fields, "payload", |fl| fl == 1)?,
            }
            if f == 4 {
                // BEGIN nested wrappers, each with its OWN schema:
                // defaults_known (9) is BoolValue — field 1 only, anything
                // else inside is an unknown extension; modes (19) has
                // fields 1..=7.
                for (nested, singular) in [(9u32, 1u32..=1), (19, 1..=7)] {
                    if let Some(n) = field_bytes(p, nested) {
                        let nf = scan_field_numbers(n)?;
                        reject_duplicate_known_singular(&nf, "begin.nested", |fl| {
                            singular.contains(&fl)
                        })?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Extract the first length-delimited occurrence of `field`; None when
/// absent. Walking discipline: the length varint is read ONLY for wire type
/// 2 — a varint field's payload is its value, not a length (reading it
/// unconditionally misaligns the cursor and every later field misparses).
fn field_bytes(buf: &[u8], field: u32) -> Option<&[u8]> {
    let mut cur = buf;
    while !cur.is_empty() {
        let (tag, rest) = read_varint(cur).ok()?;
        match tag & 7 {
            0 => {
                let (_, r) = read_varint(rest).ok()?;
                cur = r;
            }
            1 => cur = rest.get(8..)?,
            2 => {
                let (len, rest) = read_varint(rest).ok()?;
                let len = usize::try_from(len).ok()?;
                if (tag >> 3) as u32 == field {
                    return rest.get(..len).map(|s| &s[..len]);
                }
                cur = rest.get(len..)?;
            }
            5 => cur = rest.get(4..)?,
            _ => return None,
        }
    }
    None
}

// ── Transaction assembly (receiver reference) ──────────────────────────

/// A fully verified V2 snapshot transaction (success branch). Produced only
/// when every CT-level invariant held: identity constant across frames,
/// chunk indexes exactly 0..n-1, END matches BEGIN's total_len/chunk_count,
/// reassembled payload hashes to END.sha256, and the three partitions split
/// by BEGIN's explicit lengths.
#[derive(Debug)]
pub struct AssembledSnapshotV2 {
    pub identity: SnapshotIdentityV2,
    pub begin: SnapshotBeginV2,
    /// prefix || body || continuation (the verified byte string).
    pub payload: Vec<u8>,
    pub prefix: Vec<u8>,
    pub body: Vec<u8>,
    pub continuation: Vec<u8>,
}

/// Assemble and verify a BEGIN..CHUNK*..END sequence. `header_sid` is the
/// outer routing sid every frame must carry (callers match it against their
/// own connection state). ABORT frames are not accepted here — a transaction
/// that ends in ABORT is a failure by definition; this is the success-path
/// reference used by tests and (M4) mirrored by the browser arbiter.
pub fn assemble_transaction(
    frames: &[SnapshotFrameV2],
    header_sid: &str,
) -> Result<AssembledSnapshotV2, SnapshotV2Error> {
    let terr = |msg: String| SnapshotV2Error::Transaction(msg);
    let mut begin: Option<&SnapshotBeginV2> = None;
    let mut identity: Option<&SnapshotIdentityV2> = None;
    let mut chunks: Vec<(u32, &[u8])> = Vec::new();
    let mut end: Option<&SnapshotEndV2> = None;

    for f in frames {
        validate_frame(f, header_sid)?;
        let id = f.identity.as_ref().expect("validated above");
        let phase = SnapshotPhaseV2::try_from(f.phase).expect("validated above");
        match (&f.payload, phase) {
            (Some(snapshot_frame_v2::Payload::Begin(b)), SnapshotPhaseV2::BeginMeta) => {
                if begin.is_some() {
                    return Err(terr("duplicate BEGIN".into()));
                }
                if !chunks.is_empty() || end.is_some() {
                    return Err(terr("BEGIN after chunks/END".into()));
                }
                begin = Some(b);
            }
            (Some(snapshot_frame_v2::Payload::Chunk(c)), SnapshotPhaseV2::Chunk) => {
                let b = begin
                    .as_ref()
                    .ok_or_else(|| terr("CHUNK before BEGIN".into()))?;
                if end.is_some() {
                    return Err(terr("CHUNK after END".into()));
                }
                if c.total_len != b.total_len {
                    return Err(terr(format!(
                        "chunk total_len {} != BEGIN {}",
                        c.total_len, b.total_len
                    )));
                }
                chunks.push((c.chunk_index, &c.data));
            }
            (Some(snapshot_frame_v2::Payload::End(e)), SnapshotPhaseV2::End) => {
                if end.is_some() {
                    return Err(terr("duplicate END".into()));
                }
                if begin.is_none() {
                    return Err(terr("END before BEGIN".into()));
                }
                end = Some(e);
            }
            _ => return Err(terr("ABORT/unexpected phase in success assembly".into())),
        }
        match identity {
            None => identity = Some(id),
            Some(prev) if prev == id => {}
            Some(_) => return Err(terr("identity changed mid-transaction".into())),
        }
    }

    let begin = begin.ok_or_else(|| terr("no BEGIN".into()))?;
    let end = end.ok_or_else(|| terr("no END".into()))?;
    let identity = identity.ok_or_else(|| terr("no identity".into()))?.clone();

    if end.total_len != begin.total_len || end.chunk_count != begin.chunk_count {
        return Err(terr("END does not match BEGIN counts".into()));
    }
    if begin.total_len == 0 {
        if !chunks.is_empty() {
            return Err(terr("empty payload must carry no chunks".into()));
        }
    } else {
        // Arrival-order check: chunk_index must be exactly 0,1,2,… in the
        // order the frames were received. Sorting first would accept an
        // out-of-order stream (BEGIN,CHUNK1,CHUNK0,END) whose reassembled
        // bytes still hash correctly — but wire-spec §4 requires the
        // sequence itself to be contiguous; Header.seq gaps from
        // interleaved heartbeats do NOT count as chunk disorder.
        for (want, (got, _)) in chunks.iter().enumerate() {
            if *got as usize != want {
                return Err(terr(format!(
                    "chunk index {got} out of order/duplicated (arrival position {want})"
                )));
            }
        }
        if chunks.len() as u64 != begin.chunk_count as u64 {
            return Err(terr(format!(
                "got {} chunks, BEGIN declared {}",
                chunks.len(),
                begin.chunk_count
            )));
        }
    }

    let mut payload = Vec::with_capacity(begin.total_len as usize);
    for (_, data) in &chunks {
        payload.extend_from_slice(data);
    }
    if payload.len() as u64 != begin.total_len {
        return Err(terr(format!(
            "reassembled {} bytes, declared {}",
            payload.len(),
            begin.total_len
        )));
    }
    let digest = sha256_digest(&payload);
    if digest != end.sha256 {
        return Err(terr("sha256 mismatch".into()));
    }

    // Split by the explicit partition lengths (never by sniffing escapes).
    let (p, b, c) = (
        begin.prefix_len as usize,
        begin.body_len as usize,
        begin.continuation_len as usize,
    );
    if p + b + c != payload.len() {
        return Err(terr("partition lengths do not split payload".into()));
    }
    Ok(AssembledSnapshotV2 {
        identity,
        begin: begin.clone(),
        prefix: payload[..p].to_vec(),
        body: payload[p..p + b].to_vec(),
        continuation: payload[p + b..].to_vec(),
        payload,
    })
}

fn sha256_digest(data: &[u8]) -> Vec<u8> {
    // omt-common already depends on sha2 via crypto; keep the dependency
    // surface unchanged by using it here.
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().to_vec()
}

/// Fixed wire-spec §5 vectors (bodies only — the AEAD envelope is produced
/// by the real send path, and Header hex lives in the tests that pin it).
pub mod fixed_vectors {
    /// BEGIN_META body.
    pub const BEGIN: &str = concat!(
        "080210011a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111",
        "111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333",
        "33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666",
        "6666666666666666666666224a08011007180220013003380540024a02080150016a126465636f6465722d756e766572",
        "696669656470098001058801049001029a01020801a80101b00101c00101c80101d00101d80101"
    );
    /// CHUNK(0) body.
    pub const CHUNK0: &str = concat!(
        "080210021a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111",
        "111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333",
        "33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666",
        "66666666666666666666662a0910091a051b5b484142"
    );
    /// CHUNK(1) body.
    pub const CHUNK1: &str = concat!(
        "080210021a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111",
        "111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333",
        "33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666",
        "66666666666666666666662a0a080110091a041b5b306d"
    );
    /// END body.
    pub const END: &str = concat!(
        "080210031a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111",
        "111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333",
        "33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666",
        "66666666666666666666663226080910021a20b24090acec0ba4930d6b911abd4050e599500164c1633025cce15a7bb5",
        "807086"
    );
    /// ABORT body.
    pub const ABORT: &str = concat!(
        "080210041a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111",
        "111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333",
        "33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666",
        "66666666666666666666663a090a0774696d656f7574"
    );
    /// payload = ESC[HAB || ESC[0m (hex from wire-spec §5).
    pub const PAYLOAD_HEX: &str = "1b5b4841421b5b306d";
    /// SHA-256(PAYLOAD) — 32-byte raw digest, hex for the test.
    pub const PAYLOAD_SHA256_HEX: &str =
        "b24090acec0ba4930d6b911abd4050e599500164c1633025cce15a7bb5807086";
    /// All five vector bodies in transaction order (ABORT is the alternate
    /// failure branch of the same request).
    pub const ALL: [&str; 5] = [BEGIN, CHUNK0, CHUNK1, END, ABORT];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::v3::SnapshotFrameV2;
    use prost::Message as _; // decode/encode_to_vec on the generated types

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        hex_decode(&s).expect("valid hex")
    }

    fn hex_decode(s: &str) -> Result<Vec<u8>, std::num::ParseIntError> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
            .collect()
    }

    fn decode_frame(hex_str: &str) -> SnapshotFrameV2 {
        SnapshotFrameV2::decode(hex(hex_str).as_slice()).expect("vector decodes")
    }

    const SID: &str = "s-demo";

    #[test]
    fn fixed_vectors_decode_validate_and_reencode() {
        for v in [
            fixed_vectors::BEGIN,
            fixed_vectors::CHUNK0,
            fixed_vectors::CHUNK1,
            fixed_vectors::END,
            fixed_vectors::ABORT,
        ] {
            let bytes = hex(v);
            let frame = SnapshotFrameV2::decode(bytes.as_slice()).expect("decode");
            validate_frame(&frame, SID).unwrap_or_else(|e| panic!("vector invalid: {e} — {v}"));
            check_no_duplicate_fields(&bytes)
                .unwrap_or_else(|e| panic!("vector has duplicates: {e}"));
            // Canonical re-encode must be byte-identical (prost emits fields
            // in tag order, same as the wire-spec generator).
            assert_eq!(frame.encode_to_vec(), bytes, "re-encode mismatch for {v}");
        }
    }

    #[test]
    fn fixed_vector_transaction_assembles() {
        let frames = [
            decode_frame(fixed_vectors::BEGIN),
            decode_frame(fixed_vectors::CHUNK0),
            decode_frame(fixed_vectors::CHUNK1),
            decode_frame(fixed_vectors::END),
        ];
        let assembled = assemble_transaction(&frames, SID).expect("assembles");
        assert_eq!(
            assembled.payload,
            hex(fixed_vectors::PAYLOAD_HEX),
            "payload reassembly"
        );
        assert_eq!(assembled.prefix.len(), 0);
        assert_eq!(assembled.body, b"\x1b[HAB");
        assert_eq!(assembled.continuation, b"\x1b[0m");
        let want = hex(fixed_vectors::PAYLOAD_SHA256_HEX);
        let got = sha256_digest(&assembled.payload);
        assert_eq!(got, want, "sha256 of reassembled payload");
        assert!(!assembled.begin.full_eligible);
        assert_eq!(assembled.begin.partial_reason, ["decoder-unverified"]);
    }

    #[test]
    fn abort_vector_is_valid_but_not_a_success_transaction() {
        let abort = decode_frame(fixed_vectors::ABORT);
        validate_frame(&abort, SID).expect("abort frame itself is valid");
        let begin = decode_frame(fixed_vectors::BEGIN);
        let err = assemble_transaction(&[begin, abort], SID).unwrap_err();
        assert!(matches!(err, SnapshotV2Error::Transaction(_)));
    }

    #[test]
    fn rejects_wrong_sid() {
        let frame = decode_frame(fixed_vectors::BEGIN);
        assert!(matches!(
            validate_frame(&frame, "other-session"),
            Err(SnapshotV2Error::Identity(_))
        ));
    }

    #[test]
    fn rejects_version_and_phase_issues() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.version = 3;
        assert_eq!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Version(3))
        );

        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.phase = SnapshotPhaseV2::End as i32; // begin payload, end phase
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::PhasePayloadMismatch { .. })
        ));

        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.phase = SnapshotPhaseV2::PhaseUnspecified as i32;
        assert_eq!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::PhaseUnspecified)
        );

        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.phase = 99; // unrecognized enum value
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::UnknownPhase(99))
        ));
    }

    #[test]
    fn rejects_duplicate_wire_fields() {
        // BEGIN vector + a second identity submessage appended = duplicate
        // field 3 at frame level. BEGIN layout: [0802][1001][1a9401 + 148B
        // identity]... so the identity field is exactly body[4..155].
        let begin = hex(fixed_vectors::BEGIN);
        let mut hostile = begin.clone();
        hostile.extend_from_slice(&begin[4..155]);
        let err = check_no_duplicate_fields(&hostile).unwrap_err();
        assert!(matches!(
            err,
            SnapshotV2Error::DuplicateField { field: 3, .. }
        ));

        // Two oneof payloads (begin + end): append END's payload field
        // (field 6: `32 26` + 38 bytes = 40 bytes at the tail).
        let end = hex(fixed_vectors::END);
        let mut hostile2 = begin.clone();
        hostile2.extend_from_slice(&end[end.len() - 40..]);
        let err = check_no_duplicate_fields(&hostile2).unwrap_err();
        assert!(
            matches!(err, SnapshotV2Error::DuplicateField { .. }),
            "oneof exclusivity: {err:?}"
        );
    }

    #[test]
    fn rejects_begin_cap_and_consistency_violations() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let b = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = b {
                b.total_len = MAX_PAYLOAD_BYTES + 1;
            }
        }
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Begin(_))
        ));

        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.chunk_count = MAX_CHUNK_COUNT as u32 + 1;
            }
        }
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Begin(_))
        ));

        // full_eligible without decoder_equivalence_verified.
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.full_eligible = true;
            }
        }
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Begin(_))
        ));

        // defaults_known=true contradicting non-default modes.
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.modes.as_mut().unwrap().active_buffer = 2;
            }
        }
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Begin(_))
        ));
    }

    /// P1-1 (codex M1 review): a BEGIN with TWO partial_reason entries and an
    /// unknown extension field is a LEGAL sender — the duplicate scan must
    /// only fire on known singular fields.
    #[test]
    fn accepts_repeated_partial_reason_and_unknown_extension_fields() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.partial_reason.push("tracker-partial".into());
            }
        }
        let bytes = frame.encode_to_vec();
        // Two field-13 entries on the wire — decode + scan must both accept.
        let red = SnapshotFrameV2::decode(bytes.as_slice()).unwrap();
        validate_frame(&red, SID).unwrap();
        check_no_duplicate_fields(&bytes).unwrap();

        // Unknown extension field (99, wire type 2, value "xxx") — legal
        // forward-compat bytes, skipped by the duplicate scan.
        // tag = 99<<3|2 = 794 → varint aa 06.
        let mut extended = bytes.clone();
        extended.extend_from_slice(&[0xaa, 0x06, 0x03, b'x', b'x', b'x']);
        let red = SnapshotFrameV2::decode(extended.as_slice()).unwrap();
        validate_frame(&red, SID).unwrap();
        check_no_duplicate_fields(&extended).unwrap();
        // …but a DUPLICATED known singular field still rejects.
        let mut hostile = bytes.clone();
        hostile.extend_from_slice(&bytes[0..2]); // second field-1 (version)
        assert!(matches!(
            check_no_duplicate_fields(&hostile),
            Err(SnapshotV2Error::DuplicateField { field: 1, .. })
        ));
    }

    /// P1-2: the defaults_known wrapper is mandatory on a V2 BEGIN; only its
    /// value is free. Some(false) keeps false presence on the wire (4a 00).
    #[test]
    fn defaults_known_wrapper_is_mandatory_but_false_is_legal() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.defaults_known = None; // wrapper absent — forbidden
            }
        }
        let bytes = frame.encode_to_vec();
        let red = SnapshotFrameV2::decode(bytes.as_slice()).unwrap();
        let err = validate_frame(&red, SID).unwrap_err();
        assert!(err.to_string().contains("defaults_known"), "got: {err}");

        // Some(false) encodes as the empty wrapper `4a 00` — false presence
        // survives the wire and validates.
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.defaults_known = Some(false);
                b.partial_reason.push("modes-unconfirmed".into());
            }
        }
        let bytes = frame.encode_to_vec();
        assert!(
            bytes.windows(2).any(|w| w == [0x4a, 0x00]),
            "Some(false) must encode as the present-but-empty wrapper"
        );
        let red = SnapshotFrameV2::decode(bytes.as_slice()).unwrap();
        validate_frame(&red, SID).unwrap();
    }

    /// P1-3: kind, raw restrictions, and the full-eligibility conjunction.
    #[test]
    fn rejects_kind_raw_and_full_axis_violations() {
        // kind = KIND_UNSPECIFIED.
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.kind = 0;
            }
        }
        assert!(validate_frame(&frame, SID).is_err());

        // A legal RAW BEGIN (prefix/continuation empty, partial with reason).
        let raw_frame = {
            let mut f = decode_frame(fixed_vectors::BEGIN);
            let p = f.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.kind = 2; // RAW
                b.prefix_len = 0;
                b.continuation_len = 0;
                b.total_len = b.body_len;
                b.partial_reason = vec!["raw-no-baseline".into()];
            }
            f
        };
        validate_frame(&raw_frame, SID).expect("legal raw partial validates");

        // RAW + full_eligible=true — rejected (raw is never full).
        let mut f = raw_frame.clone();
        {
            let p = f.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.full_eligible = true;
            }
        }
        let err = validate_frame(&f, SID).unwrap_err().to_string();
        assert!(err.contains("never full"), "got: {err}");

        // RAW + non-empty prefix — rejected (partition math still must add
        // up, so grow total_len with it).
        let mut f = raw_frame.clone();
        {
            let p = f.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.prefix_len = 1;
                b.total_len += 1;
            }
        }
        let err = validate_frame(&f, SID).unwrap_err().to_string();
        assert!(err.contains("prefix/continuation"), "got: {err}");

        // full_eligible=true with each violating axis. The vector has every
        // axis true except decoder_equivalence_verified, so flipping one
        // axis at a time exercises the conjunction.
        for (flip, axis) in [
            (true, "screen_poisoned"),
            (true, "body_truncated"),
            (false, "tracker_trusted"),
            (false, "trusted_baseline"),
            (false, "continuation_complete"),
            (false, "attrs_supported"),
            (false, "wrap_restorable"),
            (false, "safe_boundary"),
            (false, "modes_restorable"),
        ] {
            let mut f = decode_frame(fixed_vectors::BEGIN);
            {
                let p = f.payload.as_mut().unwrap();
                if let snapshot_frame_v2::Payload::Begin(b) = p {
                    b.full_eligible = true;
                    b.decoder_equivalence_verified = true; // other axes fire
                    match axis {
                        "screen_poisoned" => b.screen_poisoned = flip,
                        "body_truncated" => b.body_truncated = flip,
                        "tracker_trusted" => b.tracker_trusted = flip,
                        "trusted_baseline" => b.trusted_baseline = flip,
                        "continuation_complete" => b.continuation_complete = flip,
                        "attrs_supported" => b.attrs_supported = flip,
                        "wrap_restorable" => b.wrap_restorable = flip,
                        "safe_boundary" => b.safe_boundary = flip,
                        "modes_restorable" => b.modes_restorable = flip,
                        _ => unreachable!(),
                    }
                }
            }
            let err = validate_frame(&f, SID).unwrap_err().to_string();
            assert!(
                err.contains(axis),
                "axis {axis} should be named in the error, got: {err}"
            );
        }

        // partial without a reason code — rejected.
        let mut f = decode_frame(fixed_vectors::BEGIN);
        {
            let p = f.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.partial_reason.clear();
            }
        }
        let err = validate_frame(&f, SID).unwrap_err().to_string();
        assert!(err.contains("partial_reason"), "got: {err}");
    }

    /// P1-4: chunk indexes must arrive 0,1,2,… — reordering that still
    /// reassembles byte-identically is a protocol violation, not a bonus.
    #[test]
    fn transaction_rejects_out_of_order_chunks() {
        let frames = [
            decode_frame(fixed_vectors::BEGIN),
            decode_frame(fixed_vectors::CHUNK1), // swapped
            decode_frame(fixed_vectors::CHUNK0),
            decode_frame(fixed_vectors::END),
        ];
        let err = assemble_transaction(&frames, SID).unwrap_err().to_string();
        assert!(
            err.contains("out of order"),
            "sorted assembly would mask this, got: {err}"
        );
    }

    /// P2-6: the scanner bounds the varint (10th byte may only carry bit 0)
    /// and the protobuf field number ceiling.
    #[test]
    fn wire_scan_rejects_overlong_varint_and_oversized_field_number() {
        // Field 1 (tag 0x08) followed by a 10-byte varint ending 0x02 — the
        // final byte's bits would be shifted out of u64.
        let mut hostile = vec![0x08u8];
        hostile.extend(std::iter::repeat_n(0x80u8, 9));
        hostile.push(0x02);
        let err = check_no_duplicate_fields(&hostile).unwrap_err();
        assert!(matches!(err, SnapshotV2Error::WireScan(_)), "got: {err:?}");

        // Field number 2^29 (one past the legal ceiling 2^29-1). Encode the
        // tag varint, then a 0-length varint for wire type 2 — the field
        // number check fires while reading the tag.
        let tag: u64 = (536_870_912u64 << 3) | 2;
        let mut hostile2 = Vec::new();
        let mut v = tag;
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            hostile2.push(b);
            if v == 0 {
                break;
            }
        }
        hostile2.push(0x00);
        let err = check_no_duplicate_fields(&hostile2).unwrap_err();
        assert!(matches!(err, SnapshotV2Error::WireScan(_)), "got: {err:?}");
    }

    /// Round-2 residue: a field number whose tag exceeds u32 width (2^32+99)
    /// must be rejected as oversized, not truncated to 99 and waved through.
    #[test]
    fn wire_scan_rejects_field_number_above_u32_before_narrowing() {
        let field: u64 = (1u64 << 32) + 99;
        let tag: u64 = (field << 3) | 2;
        let mut hostile = Vec::new();
        let mut v = tag;
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            hostile.push(b);
            if v == 0 {
                break;
            }
        }
        hostile.push(0x00);
        let err = check_no_duplicate_fields(&hostile).unwrap_err();
        assert!(
            err.to_string().contains("exceeds protobuf maximum"),
            "got: {err:?}"
        );
    }

    /// Round-2 P1: BoolValue's schema is field 1 ONLY — repeated unknown
    /// fields 2..=7 inside the defaults_known wrapper are future extensions
    /// to skip, not duplicates to reject.
    #[test]
    fn boolvalue_wrapper_unknown_fields_are_not_duplicates() {
        // Work on the BEGIN submessage bytes (frame field 4), splicing the
        // wrapper variants in with self-consistent lengths, then wrap the
        // result as a minimal single-field frame for the scanner.
        let begin_msg = field_bytes(&hex(fixed_vectors::BEGIN), 4)
            .expect("BEGIN carries field 4")
            .to_vec();
        let w = begin_msg
            .windows(4)
            .position(|win| win == [0x4a, 0x02, 0x08, 0x01])
            .expect("vector carries the true wrapper");

        fn frame_with_field4(p: &[u8]) -> Vec<u8> {
            // tag(field 4, wt 2) + varint length + payload
            let mut out = vec![0x22u8];
            let mut v = p.len() as u64;
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
            out.extend_from_slice(p);
            out
        }

        // Unknown extension fields 2 (twice) inside the wrapper — legal,
        // skipped by the duplicate scan.
        let mut p = begin_msg[..w].to_vec();
        p.extend_from_slice(&[
            0x4a, 0x08, // field 9 wrapper, len 8 = value(2) + ext(3) + ext(3)
            0x08, 0x01, //   value = true
            0x12, 0x01, b'x', // unknown field 2 (len-delimited)
            0x12, 0x01, b'y', // unknown field 2 again — extension repeat
        ]);
        p.extend_from_slice(&begin_msg[w + 4..]);
        check_no_duplicate_fields(&frame_with_field4(&p))
            .unwrap_or_else(|e| panic!("wrapper extensions must be skipped: {e:?}"));

        // …but a repeated field 1 inside the wrapper (two `08 01`) still
        // rejects — that IS BoolValue's singular value.
        let mut p = begin_msg[..w].to_vec();
        p.extend_from_slice(&[
            0x4a, 0x04, // wrapper len 4: value=true …
            0x08, 0x01, //   …stated twice — duplicate singular
            0x08, 0x01,
        ]);
        p.extend_from_slice(&begin_msg[w + 4..]);
        assert!(matches!(
            check_no_duplicate_fields(&frame_with_field4(&p)),
            Err(SnapshotV2Error::DuplicateField {
                level: "begin.nested",
                field: 1
            })
        ));
    }

    /// Round-2 new finding: an EMPTY string reason code is a placeholder
    /// that says nothing — reject it like a missing list.
    #[test]
    fn rejects_empty_string_partial_reason() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        {
            let p = frame.payload.as_mut().unwrap();
            if let snapshot_frame_v2::Payload::Begin(b) = p {
                b.partial_reason = vec![String::new()];
            }
        }
        let err = validate_frame(&frame, SID).unwrap_err().to_string();
        assert!(err.contains("non-empty"), "got: {err}");
    }

    #[test]
    fn rejects_identity_width_and_zero_id() {
        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.identity.as_mut().unwrap().viewer_id.truncate(16);
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Identity(_))
        ));

        let mut frame = decode_frame(fixed_vectors::BEGIN);
        frame.identity.as_mut().unwrap().snapshot_id = vec![0u8; 16];
        assert!(matches!(
            validate_frame(&frame, SID),
            Err(SnapshotV2Error::Identity(_))
        ));
    }

    #[test]
    fn transaction_rejects_gap_duplicate_and_wrong_hash() {
        // Gap: BEGIN + CHUNK1 + END (missing CHUNK0).
        let frames = [
            decode_frame(fixed_vectors::BEGIN),
            decode_frame(fixed_vectors::CHUNK1),
            decode_frame(fixed_vectors::END),
        ];
        assert!(assemble_transaction(&frames, SID).is_err());

        // Duplicate chunk 0.
        let frames = [
            decode_frame(fixed_vectors::BEGIN),
            decode_frame(fixed_vectors::CHUNK0),
            decode_frame(fixed_vectors::CHUNK0),
            decode_frame(fixed_vectors::END),
        ];
        assert!(assemble_transaction(&frames, SID).is_err());

        // Corrupted END digest.
        let mut end = decode_frame(fixed_vectors::END);
        if let Some(snapshot_frame_v2::Payload::End(e)) = end.payload.as_mut() {
            e.sha256[0] ^= 0xff;
        }
        let frames = [
            decode_frame(fixed_vectors::BEGIN),
            decode_frame(fixed_vectors::CHUNK0),
            decode_frame(fixed_vectors::CHUNK1),
            end,
        ];
        assert!(assemble_transaction(&frames, SID).is_err());
    }

    // ── TerminalMessage conversion layer (gitea#8 binary-safe carriage) ──

    fn b64(data: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    #[test]
    fn snapshot_v2_frames_roundtrip_through_terminal_message() {
        use crate::message::TerminalMessage;
        use crate::proto::{frame_to_terminal_msg, terminal_msg_to_frame};
        for v in [
            fixed_vectors::BEGIN,
            fixed_vectors::CHUNK0,
            fixed_vectors::CHUNK1,
            fixed_vectors::END,
            fixed_vectors::ABORT,
        ] {
            let body = hex(v);
            let msg = TerminalMessage {
                msg_type: "snapshot_v2".into(),
                session_id: SID.into(),
                data: b64(&body),
                status: "snapshot".into(),
                ..Default::default()
            };
            let frame = terminal_msg_to_frame(&msg).expect("encodes");
            // Body must survive the TerminalMessage boundary byte-for-byte —
            // the legacy UTF-8 lossy default corrupts every V2 frame.
            let (_, wire_body) = crate::proto::decode_frame(&frame).expect("frame decodes");
            assert_eq!(wire_body, body, "body preserved for {v}");
            let back = frame_to_terminal_msg(&frame).expect("decodes");
            assert_eq!(back.msg_type, "snapshot_v2");
            assert_eq!(back.data, b64(&body), "base64 round-trip for {v}");
            assert_eq!(back.status, "snapshot");
            assert_eq!(back.session_id, SID);
        }
    }

    #[test]
    fn snapshot_v2_requires_status_marker_on_send() {
        use crate::message::TerminalMessage;
        use crate::proto::terminal_msg_to_parts;
        let msg = TerminalMessage {
            msg_type: "snapshot_v2".into(),
            session_id: SID.into(),
            data: b64(&hex(fixed_vectors::BEGIN)),
            status: String::new(), // missing marker
            ..Default::default()
        };
        assert!(matches!(
            terminal_msg_to_parts(&msg),
            Err(crate::proto::FrameError::SnapshotStatusRequired)
        ));
    }

    #[test]
    fn refresh_negotiation_roundtrip_and_legacy_identity() {
        use crate::message::TerminalMessage;
        use crate::proto::v3::{RefreshBody, SnapshotRequestV2};
        use crate::proto::{decode_frame, frame_to_terminal_msg, terminal_msg_to_frame};

        // Legacy refresh (no data): encoded body must be byte-identical to a
        // pre-V2 RefreshBody — old holders see no difference.
        let legacy = TerminalMessage {
            msg_type: "refresh".into(),
            session_id: SID.into(),
            max_bytes: 262144,
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&legacy).expect("encodes");
        let (_, body) = decode_frame(&frame).unwrap();
        assert_eq!(
            body,
            vec![0x08, 0x80, 0x80, 0x10],
            "legacy RefreshBody bytes"
        );

        // V2-declaring refresh: data carries base64 SnapshotRequestV2, the
        // submessage rides RefreshBody field 2 and survives the round trip.
        let req = SnapshotRequestV2 {
            version: 2,
            viewer_id: vec![0x11; VIEWER_ID_LEN],
            viewer_conn_gen: vec![0x22; CONN_GEN_LEN],
            req_id: vec![0x55; REQ_ID_LEN],
        };
        let v2 = TerminalMessage {
            msg_type: "refresh".into(),
            session_id: SID.into(),
            max_bytes: 262144,
            data: b64(&req.encode_to_vec()),
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&v2).expect("encodes");
        let (_, body) = decode_frame(&frame).unwrap();
        let refresh = RefreshBody::decode(body).unwrap();
        assert_eq!(refresh.snapshot_v2.as_ref().unwrap(), &req);
        let back = frame_to_terminal_msg(&frame).expect("decodes");
        assert_eq!(back.max_bytes, 262144);
        assert_eq!(back.data, b64(&req.encode_to_vec()));

        // A garbage negotiation payload is a hard error, never a silent
        // downgrade to legacy.
        let bad = TerminalMessage {
            msg_type: "refresh".into(),
            session_id: SID.into(),
            data: "!!!not-base64!!!".into(),
            ..Default::default()
        };
        assert!(terminal_msg_to_frame(&bad).is_err());
    }
}

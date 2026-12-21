//! TYPE_P2P_SIGNAL blob codec (#208 design record §4).
//!
//! The blob is the direct-API handshake payload: ICE credentials, DTLS
//! fingerprint, UDP ICE candidates, and (optionally, backward-compatible)
//! Direct-TCP candidates + network-kind hint. It travels inside the
//! E2E-encrypted `P2pSignalBody.blob` (base64 in the proto converter), opaque
//! to omts — which is why the attempt id rides `header.req_id` instead.
//!
//! Deliberately JSON (not a binary codec): blobs are tiny (a few hundred
//! bytes per attempt), and debuggability of a failed negotiation beats wire
//! compactness. Legacy peers silently ignore unknown JSON keys (no
//! `deny_unknown_fields`), so adding optional Direct-TCP fields requires no
//! `PROTOCOL` bump.

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Direct-TCP wire protocol version advertised in `SignalBlob::tcp_proto`.
pub const DIRECT_TCP_PROTO_V1: u8 = 1;
/// Hard raw byte ceiling on a serialized `SignalBlob` enforced BEFORE JSON
/// deserialization (large valid legacy/v1 blobs with 8 UDP + 8 TCP candidates
/// are ~3 KiB; 16 KiB leaves generous headroom while blocking huge payloads).
pub const MAX_BLOB_BYTES: usize = 16 * 1024;

/// Kind prefix for entries in `SignalBlob::tcp_candidates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpCandidateKind {
    Host,
    Srflx,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignalBlob {
    /// ICE username fragment.
    pub ufrag: String,
    /// ICE password.
    pub pwd: String,
    /// Local DTLS certificate fingerprint, `sha-256 AA:BB:…` Display form.
    pub fingerprint: String,
    /// SDP `candidate:` strings (host + server-reflexive), budget-capped.
    pub candidates: Vec<String>,
    /// The granting omts's STUN endpoint (`host:port`, from the browser's
    /// TYPE_P2P_GRANT) so the answering side can gather its own srflx
    /// candidate. Set only by the viewer side; ignored by the answerer's
    /// own outgoing blob. Optional — host-candidates-only still works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun_hint: Option<String>,
    /// Batch 3b (#210 §5.1): the viewer's contiguous downlink watermark at
    /// offer time. `None` = legacy viewer without downlink-ACK support →
    /// the answerer keeps legacy relay semantics for this channel (no
    /// unacked log, no strict in-flight cap). Set only by the viewer side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downlink_acked: Option<u64>,
    /// Batch 3b capability answer: the answerer (omtc) sets this to accept
    /// the downlink unacked-buffer semantics (contiguous ACKs, fallback
    /// replay, holder backpressure). Absent = answerer stays legacy → the
    /// viewer must not emit downlink ACKs and falls back to today's
    /// always-WS-copy model. Set only by the answerer side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downlink_3b: Option<bool>,
    /// Batch 3b codex round 3: the answerer's CURRENT per-session downlink
    /// seq at answer time. The viewer seeds its contiguous watermark here —
    /// content below this point reached it via the attach snapshot or the
    /// relay history, so a viewer joining a session whose seq counter is
    /// already high does not inherit a permanent unhealable hole. Set only
    /// by the answerer, together with `downlink_3b`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downlink_base: Option<u64>,
    /// Relay-first switch dwell (2026-11-22): the viewer asks the answerer to
    /// keep delivering on the relay for this long after the channel opens
    /// before omtc registers fan-out / flips omts's relay filter. Set only
    /// by the viewer side, in milliseconds (clamped by the answerer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_dwell_ms: Option<u32>,
    /// The answerer's echo of the dwell it will actually honor. The viewer
    /// MUST NOT delay its own switch unless this is present — a legacy
    /// answerer switches at Open, so a one-sided dwell would open a
    /// no-output hole. Set only by the answerer side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_dwell_ack_ms: Option<u32>,
    /// Direct-TCP candidates (`"host:<ip>:<port>"` / `"srflx:<ip>:<port>"`),
    /// IPv4 and IPv6, budget-capped at 8. Empty/absent on legacy peers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp_candidates: Vec<String>,
    /// Direct-TCP + in-band probe protocol capability (`Some(1)` = v1
    /// authenticated ChaCha20-Poly1305 Direct-TCP + UDP health probes).
    /// Absent on legacy peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_proto: Option<u8>,
    /// Informational egress network kind (`"wifi"`, `"cellular"`, `"wired"`,
    /// `"tunnel"`, `"unknown"`). When either side reports `"cellular"`, the
    /// transport race prioritizes Direct-TCP to avoid carrier UDP QoS policing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_kind: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("signal blob: {0}")]
pub struct SignalBlobError(String);

pub fn encode(blob: &SignalBlob) -> Vec<u8> {
    serde_json::to_vec(blob).expect("SignalBlob is plain strings; JSON cannot fail")
}

/// Format a Direct-TCP candidate entry for `SignalBlob::tcp_candidates`.
pub fn format_tcp_candidate(kind: TcpCandidateKind, addr: SocketAddr) -> String {
    let prefix = match kind {
        TcpCandidateKind::Host => "host",
        TcpCandidateKind::Srflx => "srflx",
    };
    format!("{prefix}:{addr}")
}

/// Parse one `"host:<SocketAddr>"` or `"srflx:<SocketAddr>"` TCP candidate.
pub fn parse_tcp_candidate(raw: &str) -> Result<(TcpCandidateKind, SocketAddr), SignalBlobError> {
    if raw.len() > 128 {
        return Err(SignalBlobError("tcp candidate string too long".into()));
    }
    let (prefix, rest) = raw
        .split_once(':')
        .ok_or_else(|| SignalBlobError(format!("bad tcp candidate '{raw}': missing prefix")))?;
    let kind = match prefix {
        "host" => TcpCandidateKind::Host,
        "srflx" => TcpCandidateKind::Srflx,
        _ => {
            return Err(SignalBlobError(format!(
                "bad tcp candidate '{raw}': unknown prefix '{prefix}'"
            )))
        }
    };
    let addr: SocketAddr = rest
        .parse()
        .map_err(|e| SignalBlobError(format!("bad tcp candidate '{raw}': {e}")))?;
    if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
        return Err(SignalBlobError(format!(
            "bad tcp candidate '{raw}': invalid address"
        )));
    }
    Ok((kind, addr))
}

pub fn decode(bytes: &[u8]) -> Result<SignalBlob, SignalBlobError> {
    if bytes.len() > MAX_BLOB_BYTES {
        return Err(SignalBlobError(format!(
            "blob exceeds max size: {} > {}",
            bytes.len(),
            MAX_BLOB_BYTES
        )));
    }
    let blob: SignalBlob = serde_json::from_slice(bytes)
        .map_err(|e| SignalBlobError(format!("decode failed: {}", e)))?;
    validate_signal_blob(&blob)?;
    Ok(blob)
}

/// Validate a deserialized `SignalBlob` against candidate count, string size,
/// and syntax limits before handing it to ICE/TCP punch machinery.
pub fn validate_signal_blob(blob: &SignalBlob) -> Result<(), SignalBlobError> {
    if blob.ufrag.is_empty() || blob.pwd.is_empty() || blob.fingerprint.is_empty() {
        return Err(SignalBlobError(
            "ufrag/pwd/fingerprint must be non-empty".into(),
        ));
    }
    if blob.ufrag.len() > 256 || blob.pwd.len() > 256 || blob.fingerprint.len() > 256 {
        return Err(SignalBlobError("ufrag/pwd/fingerprint too long".into()));
    }
    if blob.candidates.is_empty() {
        return Err(SignalBlobError("at least one candidate required".into()));
    }
    // Candidate budget (#208 §6): ≤8 per attempt on each side.
    if blob.candidates.len() > 8 {
        return Err(SignalBlobError(format!(
            "candidate budget exceeded: {} > 8",
            blob.candidates.len()
        )));
    }
    for c in &blob.candidates {
        // Per-candidate size guard BEFORE parsing so a hostile/buggy peer
        // cannot force str0m's SDP parser over arbitrarily long strings.
        if c.len() > 256 {
            return Err(SignalBlobError("candidate string too long".into()));
        }
        // Reject junk early so apply_remote fails loudly, not at ICE time.
        str0m::Candidate::from_sdp_string(c)
            .map_err(|e| SignalBlobError(format!("bad candidate '{}': {}", c, e)))?;
    }
    // Direct-TCP candidate budget (§6 reflection discipline): ≤8 per attempt.
    if blob.tcp_candidates.len() > 8 {
        return Err(SignalBlobError(format!(
            "tcp candidate budget exceeded: {} > 8",
            blob.tcp_candidates.len()
        )));
    }
    for tc in &blob.tcp_candidates {
        parse_tcp_candidate(tc)?;
    }
    Ok(())
}

/// Parse every UDP ICE candidate into `str0m::Candidate`.
pub fn blob_candidates(blob: &SignalBlob) -> Result<Vec<str0m::Candidate>, SignalBlobError> {
    blob.candidates
        .iter()
        .map(|c| {
            str0m::Candidate::from_sdp_string(c)
                .map_err(|e| SignalBlobError(format!("bad candidate '{}': {}", c, e)))
        })
        .collect()
}

/// Parse every Direct-TCP candidate into `(kind, SocketAddr)`.
pub fn blob_tcp_candidates(
    blob: &SignalBlob,
) -> Result<Vec<(TcpCandidateKind, SocketAddr)>, SignalBlobError> {
    blob.tcp_candidates
        .iter()
        .map(|c| parse_tcp_candidate(c))
        .collect()
}

/// Format `host:port` for a socket address without pulling display deps.
pub fn fmt_addr(a: SocketAddr) -> String {
    a.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SignalBlob {
        SignalBlob {
            ufrag: "abc".into(),
            pwd: "def".into(),
            fingerprint: "sha-256 AA:BB".into(),
            candidates: vec!["candidate:1 1 udp 2130706431 192.168.1.2 5000 typ host".into()],
            stun_hint: None,
            downlink_acked: None,
            downlink_3b: None,
            downlink_base: None,
            switch_dwell_ms: None,
            switch_dwell_ack_ms: None,
            tcp_candidates: Vec::new(),
            tcp_proto: None,
            net_kind: None,
        }
    }

    #[test]
    fn round_trips() {
        let blob = sample();
        let decoded = decode(&encode(&blob)).unwrap();
        assert_eq!(decoded, blob);
    }

    #[test]
    fn dwell_fields_round_trip_and_legacy_blob_decodes() {
        let mut blob = sample();
        blob.switch_dwell_ms = Some(3000);
        blob.switch_dwell_ack_ms = Some(3000);
        let decoded = decode(&encode(&blob)).unwrap();
        assert_eq!(decoded.switch_dwell_ms, Some(3000));
        assert_eq!(decoded.switch_dwell_ack_ms, Some(3000));

        let mut legacy: serde_json::Value =
            serde_json::from_slice(&encode(&blob)).expect("sample encodes to JSON");
        let obj = legacy.as_object_mut().expect("blob object");
        obj.remove("switch_dwell_ms");
        obj.remove("switch_dwell_ack_ms");
        let bytes = serde_json::to_vec(&legacy).expect("legacy JSON");
        let decoded = decode(&bytes).expect("legacy blob must decode");
        assert_eq!(decoded.switch_dwell_ms, None);
        assert_eq!(decoded.switch_dwell_ack_ms, None);
    }

    #[test]
    fn tcp_fields_round_trip_and_validate() {
        let mut blob = sample();
        blob.tcp_proto = Some(DIRECT_TCP_PROTO_V1);
        blob.net_kind = Some("cellular".into());
        blob.tcp_candidates = vec![
            format_tcp_candidate(TcpCandidateKind::Host, "192.168.1.2:41234".parse().unwrap()),
            format_tcp_candidate(
                TcpCandidateKind::Host,
                "[240e:3b4::1]:41235".parse().unwrap(),
            ),
            format_tcp_candidate(TcpCandidateKind::Srflx, "203.0.113.5:55555".parse().unwrap()),
        ];
        let decoded = decode(&encode(&blob)).unwrap();
        assert_eq!(decoded, blob);
        let parsed = blob_tcp_candidates(&decoded).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].0, TcpCandidateKind::Host);
        assert_eq!(parsed[1].1, "[240e:3b4::1]:41235".parse::<SocketAddr>().unwrap());
        assert_eq!(parsed[2].0, TcpCandidateKind::Srflx);

        // Invalid prefix / port 0 / over budget rejected.
        let mut bad = sample();
        bad.tcp_candidates = vec!["relay:1.2.3.4:1234".into()];
        assert!(decode(&encode(&bad)).is_err());

        bad.tcp_candidates = vec!["host:192.168.1.2:0".into()];
        assert!(decode(&encode(&bad)).is_err());

        bad.tcp_candidates = (0..9)
            .map(|i| format!("host:192.168.1.2:400{i}"))
            .collect();
        assert!(decode(&encode(&bad)).is_err());
    }

    #[test]
    fn rejects_empty_and_oversized() {
        let mut blob = sample();
        blob.candidates = vec![];
        assert!(decode(&encode(&blob)).is_err());

        let mut blob = sample();
        blob.candidates = (0..9)
            .map(|i| {
                format!(
                    "candidate:{} 1 udp 2130706431 192.168.1.2 500{} typ host",
                    i, i
                )
            })
            .collect();
        assert!(
            decode(&encode(&blob)).is_err(),
            "candidate budget must cap at 8"
        );

        let mut blob = sample();
        blob.candidates = vec!["not a candidate".into()];
        assert!(decode(&encode(&blob)).is_err());

        // Raw blob size ceiling enforced BEFORE JSON decoding.
        let huge = vec![b' '; MAX_BLOB_BYTES + 1];
        assert!(decode(&huge).is_err());

        // Large valid legacy blob (8 candidates) still decodes cleanly.
        let mut big_valid = sample();
        big_valid.candidates = (0..8)
            .map(|i| {
                format!(
                    "candidate:{i} 1 udp 2130706431 192.168.1.{i} 500{i} typ host generation 0 ufrag abcd"
                )
            })
            .collect();
        assert!(decode(&encode(&big_valid)).is_ok());
    }

    #[test]
    fn candidates_parse() {
        let cands = blob_candidates(&sample()).unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(fmt_addr(cands[0].addr()), "192.168.1.2:5000");
    }

    #[test]
    fn legacy_blob_without_3b_or_tcp_fields_still_decodes() {
        let legacy = r#"{"ufrag":"abc","pwd":"def","fingerprint":"sha-256 AA:BB",
            "candidates":["candidate:1 1 udp 2130706431 192.168.1.2 5000 typ host"]}"#;
        let decoded = decode(legacy.as_bytes()).unwrap();
        assert_eq!(decoded.downlink_acked, None);
        assert_eq!(decoded.downlink_3b, None);
        assert!(decoded.tcp_candidates.is_empty());
        assert_eq!(decoded.tcp_proto, None);
        assert_eq!(decoded.net_kind, None);
    }

    #[test]
    fn capability_fields_round_trip() {
        let mut blob = sample();
        blob.downlink_acked = Some(41);
        blob.downlink_3b = Some(true);
        let decoded = decode(&encode(&blob)).unwrap();
        assert_eq!(decoded.downlink_acked, Some(41));
        assert_eq!(decoded.downlink_3b, Some(true));
        let legacy_encoded = encode(&sample());
        let legacy_json = std::str::from_utf8(&legacy_encoded).unwrap();
        assert!(
            !legacy_json.contains("downlink"),
            "3b fields must be omitted when unset: {legacy_json}"
        );
        assert!(
            !legacy_json.contains("tcp_"),
            "tcp fields must be omitted when unset: {legacy_json}"
        );
    }
}

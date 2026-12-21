//! LAN discovery helpers for `_omt-peer._tcp.local.` (gitea #19 §4.1).
//!
//! The mDNS advertisement carries no stable identifier: the instance name is
//! `omt-<eph_disc_id>` with a per-session/per-rotation random 6-byte id, and
//! the only TXT data is `v=1` plus a rotating tag. The tag is an HMAC keyed by
//! the account LAN key (`k_lan_disc`), so only devices of the same account can
//! tell which advertisements matter. Discovery itself is privileged: a matched
//! service is still an untrusted endpoint until the handshake verifies the
//! account certificate.
//!
//! Platform backends stay outside this crate: desktop uses `mdns-sd`,
//! Android/iOS use the system DNS-SD stacks.

use crate::domains::{constant_time_eq, hmac_sha256, DOMAIN_LAN_TAG};

/// Service type every omtn peer advertises.
pub const SERVICE_TYPE: &str = "_omt-peer._tcp.local.";
/// TXT protocol version.
pub const TXT_VERSION_KEY: &str = "v";
pub const TXT_VERSION_VALUE: &str = "1";
/// Rotating tag key.
pub const TXT_TAG_KEY: &str = "tag";
/// The tag rotates every 15 minutes.
pub const TAG_EPOCH_MS: u64 = 15 * 60 * 1000;
/// Instance-name prefix; the rest is the 12-hex ephemeral discovery id.
pub const INSTANCE_PREFIX: &str = "omt-";
/// Instance-name suffix used when the two address families listen on
/// different ports (one explicit instance per family).
pub const INSTANCE_V4_SUFFIX: &str = "-v4";
pub const INSTANCE_V6_SUFFIX: &str = "-v6";

/// 15-minute rotation epoch for a wall-clock timestamp in milliseconds.
pub fn tag_epoch(now_ms: u64) -> u64 {
    now_ms / TAG_EPOCH_MS
}

/// One advertisement tag: `HMAC-SHA256(k_lan_disc, label || epoch_u64BE || eph[6])[..8]`.
pub fn lan_tag(key: &[u8; 32], epoch: u64, eph_disc_id: &[u8; 6]) -> [u8; 8] {
    let digest = hmac_sha256(
        key,
        &[DOMAIN_LAN_TAG, &epoch.to_be_bytes(), eph_disc_id],
    );
    let mut tag = [0u8; 8];
    tag.copy_from_slice(&digest[..8]);
    tag
}

/// Lowercase hex of a tag, as carried in the TXT record.
pub fn tag_hex(tag: &[u8; 8]) -> String {
    let mut out = String::with_capacity(16);
    for byte in tag {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Instance name for an advertisement. `family_suffix` is empty for the
/// shared-port instance or [`INSTANCE_V4_SUFFIX`]/[`INSTANCE_V6_SUFFIX`] when
/// the families listen on different ports.
pub fn instance_name(eph_disc_id: &[u8; 6], family_suffix: &str) -> String {
    let mut hex = String::with_capacity(12);
    for byte in eph_disc_id {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{INSTANCE_PREFIX}{hex}{family_suffix}")
}

/// Parse the ephemeral id out of an instance name. Rejects anything that is
/// not `omt-<12 hex>` with an optional known family suffix.
pub fn parse_instance_eph(name: &str) -> Option<[u8; 6]> {
    let rest = name.strip_prefix(INSTANCE_PREFIX)?;
    let rest = rest
        .strip_suffix(INSTANCE_V4_SUFFIX)
        .or_else(|| rest.strip_suffix(INSTANCE_V6_SUFFIX))
        .unwrap_or(rest);
    if rest.len() != 12 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut eph = [0u8; 6];
    for (index, chunk) in rest.as_bytes().chunks(2).enumerate() {
        let value = std::str::from_utf8(chunk).ok()?;
        eph[index] = u8::from_str_radix(value, 16).ok()?;
    }
    Some(eph)
}

/// Whether an advertisement matches one of our account keys. The advertiser's
/// epoch may be one tick behind or ahead of ours because the clocks of two
/// devices are rarely aligned to the same 15-minute boundary.
pub fn matches_tag(
    keys: &[[u8; 32]],
    now_ms: u64,
    instance_name: &str,
    txt_tag: &str,
) -> bool {
    let Some(eph) = parse_instance_eph(instance_name) else {
        return false;
    };
    if txt_tag.len() != 16 {
        return false;
    }
    let mut presented = [0u8; 8];
    for (index, chunk) in txt_tag.as_bytes().chunks(2).enumerate() {
        let Ok(value) = std::str::from_utf8(chunk) else {
            return false;
        };
        let Ok(byte) = u8::from_str_radix(value, 16) else {
            return false;
        };
        presented[index] = byte;
    }
    let epoch = tag_epoch(now_ms);
    keys.iter().any(|key| {
        [epoch.saturating_sub(1), epoch, epoch + 1]
            .iter()
            .any(|candidate| constant_time_eq(&lan_tag(key, *candidate, &eph), &presented))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_matches_the_registered_layout() {
        // Independent reference computation for this exact input.
        let key = [0x42u8; 32];
        let eph = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab];
        let tag = lan_tag(&key, 1234, &eph);
        assert_eq!(tag_hex(&tag), reference_tag_hex());
    }

    /// HMAC-SHA256(key=0x42*32, "omt-peer-lan-tag-v1\0" || 1234u64BE || 0123456789ab)[..8]
    /// computed with an independent implementation.
    fn reference_tag_hex() -> String {
        // Python: hmac.new(b'B'*32, b'omt-peer-lan-tag-v1\0' + (1234).to_bytes(8,'big')
        //                 + bytes.fromhex('0123456789ab'), hashlib.sha256).digest()[:8].hex()
        "b3593b1a17facbcc".to_string()
    }

    #[test]
    fn epochs_are_15_minutes_and_tolerate_one_tick_of_skew() {
        let key = [7u8; 32];
        let eph = [9u8; 6];
        let now = TAG_EPOCH_MS * 100 + 5;
        let name = instance_name(&eph, "");
        let tag = tag_hex(&lan_tag(&key, 99, &eph));
        // Advertiser one epoch behind still matches.
        assert!(matches_tag(&[key], now, &name, &tag));
        // Two epochs behind does not.
        let stale = tag_hex(&lan_tag(&key, 98, &eph));
        assert!(!matches_tag(&[key], now, &name, &stale));
        // A different key never matches.
        assert!(!matches_tag(&[[8u8; 32]], now, &name, &tag));
    }

    #[test]
    fn instance_names_roundtrip_and_reject_garbage() {
        let eph = [0xde, 0xad, 0xbe, 0xef, 0x00, 0x11];
        for suffix in ["", INSTANCE_V4_SUFFIX, INSTANCE_V6_SUFFIX] {
            let name = instance_name(&eph, suffix);
            assert_eq!(parse_instance_eph(&name), Some(eph));
        }
        assert_eq!(parse_instance_eph("omt-xyz"), None);
        assert_eq!(parse_instance_eph("omt-001122334455-v5"), None);
        assert_eq!(parse_instance_eph("other-001122334455"), None);
    }

    #[test]
    fn malformed_tags_do_not_match() {
        let key = [3u8; 32];
        let eph = [4u8; 6];
        let name = instance_name(&eph, "");
        let now = 0;
        assert!(!matches_tag(&[key], now, &name, ""));
        assert!(!matches_tag(&[key], now, &name, "zzzz"));
        assert!(!matches_tag(&[key], now, &name, "0000000000000000"));
    }
}

//! P2P data plane server policy: the direct channel itself is open to every
//! capable viewer; what the operator gates is the RELAYED input fallback —
//! who may be forwarded through this server when their direct channel is
//! not (yet) up.
//!
//! Two controls (enforcement point: the GRANT decision carries
//! `P2P_POLICY_FLAG_RELAY_ALLOWED` and the viewer consults it before falling
//! back — viewer-enforced product policy, not a protocol security boundary):
//!   - global master switch: config key `p2p_relay_enabled` ("1"/"0",
//!     default on). Off stops the fallback for everyone.
//!   - per-user deny override: `users.p2p_relay_deny` (set on creation if the
//!     master switch is off),
//!     read straight off the user row both decision sites already load for
//!     auth-freshness re-checks — no extra query, fresh on every
//!     evaluation (grant query / 30s lease_check).
//!
//! A flag change therefore takes effect at the viewer's NEXT negotiation or
//! lease renewal; an already-established fallback path persists until then
//! (identical to the retired global allowlist's staleness — the viewer-side
//! `s.relayAllowed` snapshot only refreshes on re-negotiation).
//!
//! The historical global allowlist (`p2p_relay_mode`/`p2p_relay_allowlist`
//! config keys) is retired: `Store::migrate_p2p_relay_allowlist` (omts-storage)
//! backfills it into per-user deny flags once, under a named lock with the
//! ledger check, backfill and mark in one transaction.

use omts_storage::Store;

pub const CONFIG_KEY_RELAY_ENABLED: &str = "p2p_relay_enabled";

/// Encode the GRANT's policy word: bit1 marks that this server expresses a
/// relay policy at all (so a viewer can tell "explicitly denied" apart from
/// a pre-allowlist server), bit0 carries the fallback permission.
pub fn policy_flags_word(relay_allowed: bool) -> u32 {
    let mut flags = omt_common::proto::P2P_POLICY_FLAG_PRESENT;
    if relay_allowed {
        flags |= omt_common::proto::P2P_POLICY_FLAG_RELAY_ALLOWED;
    }
    flags
}

#[derive(Debug, Clone, Copy, Default)]
pub struct P2pPolicy {
    pub relay_enabled: bool,
}

impl P2pPolicy {
    pub async fn load(store: &Store) -> Self {
        let relay_enabled = store
            .get_config(CONFIG_KEY_RELAY_ENABLED)
            .await
            .unwrap_or_default();
        Self {
            relay_enabled: relay_enabled.is_empty() || relay_enabled == "1",
        }
    }

    /// May this viewer's input fall back to the relayed path? P2P
    /// negotiation itself is never gated here — only the forwarded fallback
    /// is. `deny` is the viewer's `users.p2p_relay_deny` column (FALSE for
    /// an absent user row — the same answer the old `all` mode gave).
    pub fn relay_allowed(&self, deny: bool) -> bool {
        self.relay_enabled && !deny
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_permission_matrix() {
        // Master off: nobody is relayed, whatever the per-user flag.
        let off = P2pPolicy {
            relay_enabled: false,
        };
        assert!(!off.relay_allowed(false));
        assert!(!off.relay_allowed(true));

        // Master on: allowed unless the per-user deny flag is set.
        let on = P2pPolicy {
            relay_enabled: true,
        };
        assert!(on.relay_allowed(false));
        assert!(!on.relay_allowed(true));
    }

    #[test]
    fn policy_flags_word_encodes_presence_and_permission() {
        assert_eq!(
            policy_flags_word(false),
            omt_common::proto::P2P_POLICY_FLAG_PRESENT
        );
        assert_eq!(
            policy_flags_word(true),
            omt_common::proto::P2P_POLICY_FLAG_PRESENT
                | omt_common::proto::P2P_POLICY_FLAG_RELAY_ALLOWED
        );
    }
}

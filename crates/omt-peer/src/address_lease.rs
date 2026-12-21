//! Short-lived direct addresses published by an authenticated peer.

use crate::net::is_usable_lan_ip;
use std::net::SocketAddr;

pub const MAX_ADDRESSES: usize = 16;
pub const LEASE_SECS: i64 = 180;

pub fn usable(addr: &SocketAddr) -> bool {
    addr.port() != 0
        && is_usable_lan_ip(&addr.ip())
        && !matches!(addr, SocketAddr::V6(addr) if addr.scope_id() != 0 || addr.flowinfo() != 0)
}

/// Sign the deployment, account, device ID, auth epoch, timestamp and all
/// addresses in their advertised order. The directory never changes these
/// values and a transport handshake still verifies the paired public key.
pub fn signing_bytes(
    server_id: &[u8; 16],
    user_id: &str,
    peer_pubkey: &[u8; 32],
    auth_ver: u64,
    timestamp: i64,
    addresses: &[SocketAddr],
) -> Vec<u8> {
    let mut out = b"omt-peer-address-lease-v1\0".to_vec();
    out.extend_from_slice(server_id);
    out.extend_from_slice(&(user_id.len() as u32).to_be_bytes());
    out.extend_from_slice(user_id.as_bytes());
    out.extend_from_slice(peer_pubkey);
    out.extend_from_slice(&auth_ver.to_be_bytes());
    out.extend_from_slice(&timestamp.to_be_bytes());
    for address in addresses {
        let address = address.to_string();
        out.extend_from_slice(&(address.len() as u8).to_be_bytes());
        out.extend_from_slice(address.as_bytes());
    }
    out
}

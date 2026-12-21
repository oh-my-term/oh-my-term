//! Minimal STUN Binding *client* for server-reflexive candidate gathering
//! (#208 design record §3), supporting both UDP and TCP Binding requests over
//! IPv4 and IPv6 (RFC 5389 §10.1 / §15.2).
//!
//! Hand-rolled on purpose — same rationale as the omts side: no new
//! dependency, one method, tight budgets so blocked carrier UDP/TCP never
//! eats the negotiation deadline (issue #15 F10).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::TcpSocket;
use tokio::net::UdpSocket;

const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_XOR_MAPPED: u16 = 0x0020;

/// Tight UDP STUN budget (issue #15 F10): one shared transaction ID retransmitted
/// at 0 ms and 700 ms inside a single 1.6 s deadline so high-RTT (e.g. 900 ms)
/// valid replies to the first request are accepted rather than discarded.
const UDP_RETX_INTERVAL: Duration = Duration::from_millis(700);
const UDP_TOTAL_TIMEOUT: Duration = Duration::from_millis(1600);

/// Single absolute deadline for TCP STUN (connect + write + read). Runs in
/// parallel with UDP STUN and fails fast if omts only opens UDP 3478.
#[cfg(unix)]
const TCP_TOTAL_TIMEOUT: Duration = Duration::from_millis(1500);

fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

fn build_binding_request() -> ([u8; 20], [u8; 12]) {
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    req[2..4].copy_from_slice(&0u16.to_be_bytes());
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    let txid: [u8; 12] = rand::random();
    req[8..20].copy_from_slice(&txid);
    (req, txid)
}

/// Resolve this UDP socket's public `host:port` as seen by `stun_server`.
/// Reuses one STUN transaction ID across retransmissions (RFC 5389 §7.2.1)
/// and drains unrelated datagrams until `UDP_TOTAL_TIMEOUT` so valid high-RTT
/// responses are never rejected as stale.
pub async fn query_mapped_address(
    socket: &UdpSocket,
    stun_server: SocketAddr,
) -> Option<SocketAddr> {
    let (req, txid) = build_binding_request();
    let expected_ip = canonicalize_ip(stun_server.ip());
    let deadline = Instant::now() + UDP_TOTAL_TIMEOUT;
    if socket.send_to(&req, stun_server).await.is_err() {
        return None;
    }
    let mut retx_sent = false;
    let mut retx_at = Instant::now() + UDP_RETX_INTERVAL;
    let mut buf = [0u8; 548];

    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let next_tick = if !retx_sent && retx_at < deadline {
            retx_at
        } else {
            deadline
        };
        let wait = next_tick.saturating_duration_since(now);
        match tokio::time::timeout(wait, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                if canonicalize_ip(from.ip()) == expected_ip {
                    if let Some(addr) = parse_xor_mapped(&buf[..n], &txid) {
                        return Some(addr);
                    }
                }
                // Unrelated / stray datagram — keep waiting until deadline.
            }
            Ok(Err(_)) => return None,
            Err(_) => {
                if !retx_sent && Instant::now() < deadline {
                    retx_sent = true;
                    retx_at = deadline;
                    if socket.send_to(&req, stun_server).await.is_err() {
                        return None;
                    }
                } else {
                    return None;
                }
            }
        }
    }
}

/// Resolve the public TCP `host:port` mapped for `local_bind` (Unix shared-port
/// `SO_REUSEADDR` + `SO_REUSEPORT` matching our TCP hole-punch listener).
/// Bounded by a single absolute `TCP_TOTAL_TIMEOUT` across connect + I/O.
///
/// On Windows, Winsock `SO_REUSEADDR` allows indeterminate delivery across
/// sockets bound to the same port, so shared-port TCP STUN is skipped.
pub async fn query_tcp_mapped_address(
    local_bind: SocketAddr,
    stun_server: SocketAddr,
) -> Option<SocketAddr> {
    if local_bind.is_ipv4() != stun_server.is_ipv4() {
        return None;
    }
    #[cfg(not(unix))]
    {
        let _ = (local_bind, stun_server);
        return None;
    }
    #[cfg(unix)]
    {
        tokio::time::timeout(TCP_TOTAL_TIMEOUT, async move {
            let sock = if stun_server.is_ipv4() {
                TcpSocket::new_v4().ok()?
            } else {
                TcpSocket::new_v6().ok()?
            };
            sock.set_reuseaddr(true).ok()?;
            sock.set_reuseport(true).ok()?;
            sock.bind(local_bind).ok()?;

            let mut stream = sock.connect(stun_server).await.ok()?;
            let _ = stream.set_nodelay(true);

            let (req, txid) = build_binding_request();
            stream.write_all(&req).await.ok()?;

            let mut hdr = [0u8; 20];
            stream.read_exact(&mut hdr).await.ok()?;
            let attr_len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
            if attr_len > 528 {
                return None;
            }
            let mut resp = Vec::with_capacity(20 + attr_len);
            resp.extend_from_slice(&hdr);
            if attr_len > 0 {
                let mut attrs = vec![0u8; attr_len];
                stream.read_exact(&mut attrs).await.ok()?;
                resp.extend_from_slice(&attrs);
            }
            parse_xor_mapped(&resp, &txid)
        })
        .await
        .ok()
        .flatten()
    }
}

pub(crate) fn parse_xor_mapped(resp: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if resp.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([resp[0], resp[1]]);
    if msg_type != BINDING_SUCCESS {
        return None;
    }
    if resp[4..8] != MAGIC_COOKIE.to_be_bytes() || resp[8..20] != *txid {
        return None;
    }
    let attrs_len = u16::from_be_bytes([resp[2], resp[3]]) as usize;
    if !attrs_len.is_multiple_of(4) || 20 + attrs_len > resp.len() {
        return None;
    }
    let end = 20 + attrs_len;

    let mut i = 20;
    while i + 4 <= end {
        let attr = u16::from_be_bytes([resp[i], resp[i + 1]]);
        let len = u16::from_be_bytes([resp[i + 2], resp[i + 3]]) as usize;
        let val_end = i.checked_add(4)?.checked_add(len)?;
        if val_end > end {
            return None;
        }
        let value = &resp[i + 4..val_end];
        if attr == ATTR_XOR_MAPPED {
            if value.len() == 8 && value[1] == 0x01 {
                let port = u16::from_be_bytes([value[2], value[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
                let oct = [
                    value[4] ^ 0x21,
                    value[5] ^ 0x12,
                    value[6] ^ 0xA4,
                    value[7] ^ 0x42,
                ];
                return Some(SocketAddr::from((
                    IpAddr::V4(Ipv4Addr::new(oct[0], oct[1], oct[2], oct[3])),
                    port,
                )));
            }
            if value.len() == 20 && value[1] == 0x02 {
                // RFC 5389 §15.2: IPv6 X-Address = Address XOR (magic_cookie || txid).
                let port = u16::from_be_bytes([value[2], value[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(txid);
                let mut oct = [0u8; 16];
                for j in 0..16 {
                    oct[j] = value[4 + j] ^ mask[j];
                }
                let ip = canonicalize_ip(IpAddr::V6(Ipv6Addr::from(oct)));
                return Some(SocketAddr::from((ip, port)));
            }
        }
        // Attributes are 4-byte padded (RFC 5389 §15).
        let padded = len.div_ceil(4).checked_mul(4)?;
        i = i.checked_add(4)?.checked_add(padded)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_response_v4() {
        let txid = [7u8; 12];
        let ip = Ipv4Addr::new(203, 0, 113, 9);
        let port: u16 = 49152;
        let xport = port ^ (MAGIC_COOKIE >> 16) as u16;
        let mut resp = Vec::new();
        resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes());
        resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&txid);
        resp.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.push(0);
        resp.push(0x01);
        resp.extend_from_slice(&xport.to_be_bytes());
        let cookie = [0x21u8, 0x12, 0xA4, 0x42];
        for (o, c) in ip.octets().iter().zip(cookie) {
            resp.push(o ^ c);
        }

        let parsed = parse_xor_mapped(&resp, &txid).unwrap();
        assert_eq!(parsed, SocketAddr::new(IpAddr::V4(ip), port));
    }

    #[test]
    fn parses_xor_mapped_response_v6() {
        let txid = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let ip: Ipv6Addr = "240e:3b4:1234::99".parse().unwrap();
        let port: u16 = 54321;
        let xport = port ^ (MAGIC_COOKIE >> 16) as u16;
        let mut resp = Vec::new();
        resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&24u16.to_be_bytes());
        resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&txid);
        resp.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        resp.extend_from_slice(&20u16.to_be_bytes());
        resp.push(0);
        resp.push(0x02);
        resp.extend_from_slice(&xport.to_be_bytes());
        let mut mask = [0u8; 16];
        mask[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        mask[4..16].copy_from_slice(&txid);
        for (o, m) in ip.octets().iter().zip(mask) {
            resp.push(o ^ m);
        }

        let parsed = parse_xor_mapped(&resp, &txid).unwrap();
        assert_eq!(parsed, SocketAddr::new(IpAddr::V6(ip), port));
    }

    #[test]
    fn rejects_wrong_txid_and_type() {
        let txid = [7u8; 12];
        let mut resp = Vec::new();
        resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&txid);
        assert!(parse_xor_mapped(&resp, &[8u8; 12]).is_none());
        resp[1] = 0x10; // some error response type
        assert!(parse_xor_mapped(&resp, &txid).is_none());
    }

    #[tokio::test]
    async fn tcp_stun_round_trips_loopback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stun_addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut s, peer)) = listener.accept().await {
                let mut req = [0u8; 20];
                if s.read_exact(&mut req).await.is_ok() {
                    let IpAddr::V4(v4) = peer.ip() else { return };
                    let xport = peer.port() ^ (MAGIC_COOKIE >> 16) as u16;
                    let mut resp = Vec::with_capacity(32);
                    resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
                    resp.extend_from_slice(&12u16.to_be_bytes());
                    resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
                    resp.extend_from_slice(&req[8..20]);
                    resp.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
                    resp.extend_from_slice(&8u16.to_be_bytes());
                    resp.push(0);
                    resp.push(0x01);
                    resp.extend_from_slice(&xport.to_be_bytes());
                    for (o, c) in v4.octets().iter().zip([0x21u8, 0x12, 0xA4, 0x42]) {
                        resp.push(o ^ c);
                    }
                    let _ = s.write_all(&resp).await;
                }
            }
        });

        let local_bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mapped = query_tcp_mapped_address(local_bind, stun_addr)
            .await
            .expect("tcp stun response");
        assert_eq!(mapped.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(mapped.port() > 0);
    }

    #[test]
    fn rejects_truncated_stun_lengths() {
        let txid = [7u8; 12];
        let mut resp = Vec::new();
        resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes()); // declares 12 bytes of attrs
        resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&txid);
        resp.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.extend_from_slice(&[0u8; 4]); // truncated (missing 4 bytes)
        assert!(parse_xor_mapped(&resp, &txid).is_none());
    }

    #[tokio::test]
    async fn udp_stun_accepts_high_rtt_first_reply_across_retransmit() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let Ok((n, from)) = server.recv_from(&mut buf).await else { return };
            if n < 20 {
                return;
            }
            let first_txid: [u8; 12] = buf[8..20].try_into().unwrap();
            // Delay reply past the 700 ms retransmit interval (simulating 900 ms RTT).
            tokio::time::sleep(Duration::from_millis(900)).await;
            let IpAddr::V4(v4) = from.ip() else { return };
            let xport = from.port() ^ (MAGIC_COOKIE >> 16) as u16;
            let mut resp = Vec::with_capacity(32);
            resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
            resp.extend_from_slice(&12u16.to_be_bytes());
            resp.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
            resp.extend_from_slice(&first_txid);
            resp.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
            resp.extend_from_slice(&8u16.to_be_bytes());
            resp.push(0);
            resp.push(0x01);
            resp.extend_from_slice(&xport.to_be_bytes());
            for (o, c) in v4.octets().iter().zip([0x21u8, 0x12, 0xA4, 0x42]) {
                resp.push(o ^ c);
            }
            let _ = server.send_to(&resp, from).await;
        });

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mapped = query_mapped_address(&client, server_addr)
            .await
            .expect("900ms first reply must be accepted using shared txid");
        assert_eq!(mapped, client.local_addr().unwrap());
    }
}

//! Network interface discovery and egress classification for P2P candidate
//! gathering (issue #15 F9 + cellular UDP QoS adaptation).
//!
//! Responsibilities:
//! - Classify the active egress network (`wifi` / `cellular` / `wired` /
//!   `tunnel` / `unknown`). On mobile devices behind a local VPN TUN (`tun0` /
//!   `utun*`), resolve the underlying physical network (`wlan*` vs `rmnet*` /
//!   `pdp_ip*`) so cellular TCP-preference still triggers accurately.
//! - Gather real non-loopback local IPv4 addresses (LAN, mesh/VPN, public)
//!   and globally routable IPv6 unicast addresses (`2000::/3`) while filtering
//!   link-local (`169.254/16`, `fe80::/10`), multicast, and FakeIP benchmark
//!   ranges (`198.18.0.0/15`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Coarse transport environment class, carried as an informational hint in
/// `SignalBlob.net_kind` so either peer on cellular triggers Direct-TCP
/// preference during the TCP/UDP race.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkKind {
    Wifi,
    Cellular,
    Wired,
    Tunnel,
    Unknown,
}

impl NetworkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkKind::Wifi => "wifi",
            NetworkKind::Cellular => "cellular",
            NetworkKind::Wired => "wired",
            NetworkKind::Tunnel => "tunnel",
            NetworkKind::Unknown => "unknown",
        }
    }

    pub fn from_hint(s: &str) -> Self {
        match s {
            "wifi" => NetworkKind::Wifi,
            "cellular" => NetworkKind::Cellular,
            "wired" => NetworkKind::Wired,
            "tunnel" => NetworkKind::Tunnel,
            _ => NetworkKind::Unknown,
        }
    }

    pub fn is_cellular(self) -> bool {
        matches!(self, NetworkKind::Cellular)
    }
}

/// Local addresses and network classification gathered once per negotiation
/// attempt (zero packets sent).
#[derive(Debug, Clone)]
pub struct HostDiscovery {
    /// Actual OS default-route IPv4 address returned by the UDP route probe
    /// (may be a VPN TUN address or `None` if offline). Used as the local
    /// destination label & STUN base for the wildcard primary UDP socket.
    pub routed_v4: Option<Ipv4Addr>,
    /// Primary usable IPv4 address for host/TCP fallback (loopback if offline).
    pub primary_v4: Ipv4Addr,
    /// Candidate IPv4 host addresses, primary non-tunnel first, deduped.
    pub host_v4: Vec<Ipv4Addr>,
    /// Candidate globally routable IPv6 host addresses (`2000::/3`), deduped.
    pub host_v6: Vec<Ipv6Addr>,
    /// Detected active network kind (resolving through VPN TUN when unambiguous).
    pub net_kind: NetworkKind,
}

/// Classify a Unix/Android/iOS/Linux/macOS interface name.
pub fn classify_iface(name: &str) -> NetworkKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("wlan")
        || lower.starts_with("wlp")
        || lower.starts_with("wifi")
        || lower.starts_with("swlan")
        || lower.starts_with("ap")
    {
        NetworkKind::Wifi
    } else if lower.starts_with("rmnet")
        || lower.starts_with("r_rmnet")
        || lower.starts_with("ccmni")
        || lower.starts_with("wwan")
        || lower.starts_with("seth_lte")
        || lower.starts_with("v4-rmnet")
        || lower.starts_with("clat")
        || lower.starts_with("pdp_ip")
        || lower.starts_with("pdp")
    {
        NetworkKind::Cellular
    } else if lower.starts_with("eth")
        || lower.starts_with("enp")
        || lower.starts_with("eno")
        || lower.starts_with("ens")
        || lower.starts_with("enx")
        || lower.starts_with("en0")
        || lower.starts_with("usb")
        || lower.starts_with("rndis")
    {
        // Note: en0 on macOS/iOS is WiFi/Ethernet (never cellular); treating it
        // as non-cellular is all the transport race needs.
        if lower == "en0" {
            NetworkKind::Wifi
        } else {
            NetworkKind::Wired
        }
    } else if lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("utun")
        || lower.starts_with("wg")
        || lower.starts_with("et-")
        || lower.starts_with("vgate")
        || lower.starts_with("tailscale")
        || lower.starts_with("zt")
    {
        NetworkKind::Tunnel
    } else {
        NetworkKind::Unknown
    }
}

/// Is this IPv4 address eligible as a host candidate?
/// Filters loopback, unspecified, link-local (169.254/16), multicast,
/// broadcast, and RFC 2544 benchmark / Clash-Mihomo FakeIP (198.18.0.0/15).
pub fn is_usable_host_v4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
    {
        return false;
    }
    let oct = ip.octets();
    // 198.18.0.0/15 (benchmark / VPN FakeIP pools) — never a real peer IP.
    if oct[0] == 198 && (oct[1] == 18 || oct[1] == 19) {
        return false;
    }
    true
}

/// Is this IPv6 address a globally routable unicast address (`2000::/3`,
/// excluding documentation `2001:db8::/32`)?
/// China Telecom 5G and home broadband universally assign global `/64` IPv6
/// addresses with no NAT — ideal for direct IPv6 TCP/UDP simultaneous open.
pub fn is_global_unicast_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // 2000::/3 (top 3 bits = 001 -> 0x2000..=0x3fff)
    if (segs[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Exclude 2001:db8::/32 documentation prefix.
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    true
}

/// Zero-packet route probe to ask the OS which local IPv4 address it selects
/// for internet egress.
async fn probe_primary_v4() -> Option<Ipv4Addr> {
    let probe = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    probe.connect("192.0.2.1:9").await.ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

/// Zero-packet route probe for global IPv6 egress.
async fn probe_primary_v6() -> Option<Ipv6Addr> {
    let probe = tokio::net::UdpSocket::bind("[::]:0").await.ok()?;
    probe.connect("[2001:db8::1]:9").await.ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V6(v6) if is_global_unicast_v6(v6) => Some(v6),
        _ => None,
    }
}

/// Discover local IPv4/IPv6 host candidates and classify the egress network.
pub async fn discover_hosts() -> HostDiscovery {
    let (route_v4, route_v6) = tokio::join!(probe_primary_v4(), probe_primary_v6());
    let ifaces = enumerate_interfaces();
    let underlay_hint = infer_underlay_from_route_table();
    build_discovery(route_v4, route_v6, &ifaces, underlay_hint)
}

#[derive(Debug, Clone)]
struct IfaceAddr {
    name: String,
    ip: IpAddr,
}

fn build_discovery(
    route_v4: Option<Ipv4Addr>,
    route_v6: Option<Ipv6Addr>,
    ifaces: &[IfaceAddr],
    underlay_hint: Option<NetworkKind>,
) -> HostDiscovery {
    // 1. Classify the primary egress interface (prefer route_v4, then route_v6).
    let primary_iface_kind = route_v4
        .and_then(|v4| {
            ifaces
                .iter()
                .find(|a| a.ip == IpAddr::V4(v4))
                .map(|a| classify_iface(&a.name))
        })
        .or_else(|| {
            route_v6.and_then(|v6| {
                ifaces
                    .iter()
                    .find(|a| a.ip == IpAddr::V6(v6))
                    .map(|a| classify_iface(&a.name))
            })
        })
        .unwrap_or(NetworkKind::Unknown);

    // 2. If default route points at a VPN TUN (e.g. Android CMFA `tun0`),
    //    peek at physical UP interfaces to distinguish WiFi vs Cellular when
    //    unambiguous (or via OS default-route hint).
    let net_kind = if matches!(primary_iface_kind, NetworkKind::Tunnel | NetworkKind::Unknown) {
        infer_physical_kind(ifaces, underlay_hint).unwrap_or(primary_iface_kind)
    } else {
        primary_iface_kind
    };

    // 3. Collect usable IPv4 host candidates, prioritized:
    //    (a) physical/LAN interfaces (Wifi/Wired) first (helps when tun0 is default)
    //    (b) route_v4 if usable
    //    (c) mesh/tunnel/cellular IPv4s (e.g. EasyTier/Tailscale 100.64/10, 10/8)
    let mut host_v4: Vec<Ipv4Addr> = Vec::new();
    let push_v4 = |list: &mut Vec<Ipv4Addr>, ip: Ipv4Addr| {
        if is_usable_host_v4(ip) && !list.contains(&ip) {
            list.push(ip);
        }
    };

    if let Some(v4) = route_v4 {
        let is_tunnel = ifaces
            .iter()
            .find(|a| a.ip == IpAddr::V4(v4))
            .is_some_and(|a| classify_iface(&a.name) == NetworkKind::Tunnel);
        if !is_tunnel {
            push_v4(&mut host_v4, v4);
        }
    }
    for entry in ifaces {
        if let IpAddr::V4(v4) = entry.ip {
            let kind = classify_iface(&entry.name);
            if matches!(kind, NetworkKind::Wifi | NetworkKind::Wired) {
                push_v4(&mut host_v4, v4);
            }
        }
    }
    if let Some(v4) = route_v4 {
        push_v4(&mut host_v4, v4);
    }
    for entry in ifaces {
        if let IpAddr::V4(v4) = entry.ip {
            // Skip docker bridge / veth interfaces when we already have real candidates,
            // but include mesh/tunnel/cellular addresses so LAN/mesh direct paths work.
            let lower = entry.name.to_ascii_lowercase();
            if lower.starts_with("docker")
                || lower.starts_with("br-")
                || lower.starts_with("veth")
                || lower.starts_with("virbr")
            {
                continue;
            }
            push_v4(&mut host_v4, v4);
        }
    }

    // 4. Collect globally routable IPv6 host candidates (route_v6 first).
    let mut host_v6: Vec<Ipv6Addr> = Vec::new();
    let push_v6 = |list: &mut Vec<Ipv6Addr>, ip: Ipv6Addr| {
        if is_global_unicast_v6(ip) && !list.contains(&ip) {
            list.push(ip);
        }
    };
    if let Some(v6) = route_v6 {
        push_v6(&mut host_v6, v6);
    }
    for entry in ifaces {
        if let IpAddr::V6(v6) = entry.ip {
            let kind = classify_iface(&entry.name);
            if matches!(
                kind,
                NetworkKind::Wifi | NetworkKind::Wired | NetworkKind::Cellular
            ) {
                push_v6(&mut host_v6, v6);
            }
        }
    }
    for entry in ifaces {
        if let IpAddr::V6(v6) = entry.ip {
            push_v6(&mut host_v6, v6);
        }
    }

    // Primary IPv4 fallback: prefer the first discovered usable IPv4, else
    // route_v4, else loopback (still lets local loopback tests succeed).
    let primary_v4 = host_v4
        .first()
        .copied()
        .or(route_v4)
        .unwrap_or(Ipv4Addr::LOCALHOST);

    // Keep budgets tight (the full candidate cap is 8 including srflx).
    host_v4.truncate(4);
    host_v6.truncate(3);

    HostDiscovery {
        routed_v4: route_v4,
        primary_v4,
        host_v4,
        host_v6,
        net_kind,
    }
}

/// When the default route goes through a VPN TUN, infer whether the device is
/// currently on WiFi/Wired or Cellular by inspecting active physical interfaces.
///
/// Only returns a concrete physical class when unambiguous (exactly one
/// physical kind holds a usable address, or Linux `/proc/net/route` identifies
/// a single non-tunnel default route). When both WiFi and Cellular have
/// addresses and the active underlay cannot be proved, returns `Unknown`
/// rather than falsely guessing WiFi over Cellular.
fn infer_physical_kind(
    ifaces: &[IfaceAddr],
    underlay_hint: Option<NetworkKind>,
) -> Option<NetworkKind> {
    let mut has_wifi = false;
    let mut has_wired = false;
    let mut has_cellular = false;
    for entry in ifaces {
        let usable = match entry.ip {
            IpAddr::V4(v4) => is_usable_host_v4(v4),
            IpAddr::V6(v6) => is_global_unicast_v6(v6),
        };
        if !usable {
            continue;
        }
        match classify_iface(&entry.name) {
            NetworkKind::Wifi => has_wifi = true,
            NetworkKind::Wired => has_wired = true,
            NetworkKind::Cellular => has_cellular = true,
            _ => {}
        }
    }
    let count = (has_wired as u8) + (has_wifi as u8) + (has_cellular as u8);
    if count == 0 {
        return None;
    }
    if count == 1 {
        return if has_wired {
            Some(NetworkKind::Wired)
        } else if has_wifi {
            Some(NetworkKind::Wifi)
        } else {
            Some(NetworkKind::Cellular)
        };
    }
    // Multiple physical interfaces carry addresses simultaneously (e.g. phone
    // with WiFi + cellular data both up behind VPN TUN): trust the route-table
    // underlay hint if available; otherwise report Unknown rather than guessing.
    underlay_hint
        .filter(|k| matches!(k, NetworkKind::Wired | NetworkKind::Wifi | NetworkKind::Cellular))
        .or(Some(NetworkKind::Unknown))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn infer_underlay_from_route_table() -> Option<NetworkKind> {
    let contents = std::fs::read_to_string("/proc/net/route").ok()?;
    let mut best: Option<(u32, NetworkKind)> = None;
    for line in contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 7 {
            continue;
        }
        // Destination == 00000000 (default route), flags has RTF_UP (0x1).
        if cols[1] != "00000000" {
            continue;
        }
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        if (flags & 0x1) == 0 {
            continue;
        }
        let kind = classify_iface(cols[0]);
        if !matches!(kind, NetworkKind::Wired | NetworkKind::Wifi | NetworkKind::Cellular) {
            continue;
        }
        let metric = cols[6].parse::<u32>().unwrap_or(u32::MAX);
        if best.is_none_or(|(m, _)| metric < m) {
            best = Some((metric, kind));
        }
    }
    best.map(|(_, k)| k)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn infer_underlay_from_route_table() -> Option<NetworkKind> {
    None
}

#[cfg(unix)]
fn enumerate_interfaces() -> Vec<IfaceAddr> {
    use std::ffi::CStr;

    let mut out = Vec::new();
    unsafe {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut addrs) != 0 || addrs.is_null() {
            return out;
        }
        let mut cur = addrs;
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let up = (flags & libc::IFF_UP) != 0 && (flags & libc::IFF_LOOPBACK) == 0;
            if up && !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                if let Ok(name) = CStr::from_ptr(ifa.ifa_name).to_str() {
                    let family = (*ifa.ifa_addr).sa_family as i32;
                    match family {
                        libc::AF_INET => {
                            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                            let v4 = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                            out.push(IfaceAddr {
                                name: name.to_string(),
                                ip: IpAddr::V4(v4),
                            });
                        }
                        libc::AF_INET6 => {
                            let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                            let v6 = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                            out.push(IfaceAddr {
                                name: name.to_string(),
                                ip: IpAddr::V6(v6),
                            });
                        }
                        _ => {}
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(addrs);
    }
    out
}

#[cfg(not(unix))]
fn enumerate_interfaces() -> Vec<IfaceAddr> {
    Vec::new()
}

/// Convenience helper: wrap an IPv4 address with a port.
pub fn v4_socket_addr(ip: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(ip), port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_mobile_and_desktop_ifaces() {
        assert_eq!(classify_iface("wlan0"), NetworkKind::Wifi);
        assert_eq!(classify_iface("wlp2s0"), NetworkKind::Wifi);
        assert_eq!(classify_iface("en0"), NetworkKind::Wifi);
        assert_eq!(classify_iface("rmnet_data1"), NetworkKind::Cellular);
        assert_eq!(classify_iface("r_rmnet_data0"), NetworkKind::Cellular);
        assert_eq!(classify_iface("ccmni0"), NetworkKind::Cellular);
        assert_eq!(classify_iface("v4-rmnet_data2"), NetworkKind::Cellular);
        assert_eq!(classify_iface("pdp_ip0"), NetworkKind::Cellular);
        assert_eq!(classify_iface("eth0"), NetworkKind::Wired);
        assert_eq!(classify_iface("enp3s0"), NetworkKind::Wired);
        assert_eq!(classify_iface("tun0"), NetworkKind::Tunnel);
        assert_eq!(classify_iface("et-exampleuser"), NetworkKind::Tunnel);
        assert_eq!(classify_iface("utun4"), NetworkKind::Tunnel);
    }

    #[test]
    fn filters_fakeip_link_local_and_non_global_v6() {
        assert!(is_usable_host_v4(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(is_usable_host_v4(Ipv4Addr::new(100, 64, 0, 5)));
        assert!(is_usable_host_v4(Ipv4Addr::new(10, 196, 0, 8)));
        assert!(!is_usable_host_v4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_usable_host_v4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(!is_usable_host_v4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!is_usable_host_v4(Ipv4Addr::new(198, 19, 1, 56)));

        assert!(is_global_unicast_v6("240e:3b4:1234::1".parse().unwrap()));
        assert!(!is_global_unicast_v6("fe80::1".parse().unwrap()));
        assert!(!is_global_unicast_v6("fd00::1".parse().unwrap()));
        assert!(!is_global_unicast_v6("::1".parse().unwrap()));
        assert!(!is_global_unicast_v6("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn resolves_cellular_under_vpn_tun_and_gathers_global_v6() {
        let ifaces = vec![
            IfaceAddr {
                name: "tun0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(172, 19, 0, 1)),
            },
            IfaceAddr {
                name: "rmnet_data1".into(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 88, 1, 5)),
            },
            IfaceAddr {
                name: "rmnet_data1".into(),
                ip: IpAddr::V6("240e:3b4:abcd::9".parse().unwrap()),
            },
            IfaceAddr {
                name: "rmnet_data1".into(),
                ip: IpAddr::V6("fe80::1234".parse().unwrap()),
            },
        ];
        let d = build_discovery(Some(Ipv4Addr::new(172, 19, 0, 1)), None, &ifaces, None);
        assert_eq!(d.net_kind, NetworkKind::Cellular);
        assert_eq!(d.routed_v4, Some(Ipv4Addr::new(172, 19, 0, 1)));
        assert!(d.host_v4.contains(&Ipv4Addr::new(10, 88, 1, 5)));
        assert_eq!(d.host_v6, vec!["240e:3b4:abcd::9".parse::<Ipv6Addr>().unwrap()]);
    }

    #[test]
    fn prioritizes_wifi_over_tun_and_skips_docker_bridges() {
        let ifaces = vec![
            IfaceAddr {
                name: "tun0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            },
            IfaceAddr {
                name: "docker0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1)),
            },
            IfaceAddr {
                name: "wlan0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 71, 31)),
            },
            IfaceAddr {
                name: "et-mesh".into(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 196, 0, 8)),
            },
        ];
        let d = build_discovery(Some(Ipv4Addr::new(198, 18, 0, 1)), None, &ifaces, None);
        assert_eq!(d.net_kind, NetworkKind::Wifi);
        assert_eq!(d.primary_v4, Ipv4Addr::new(192, 168, 71, 31));
        assert_eq!(
            d.host_v4,
            vec![Ipv4Addr::new(192, 168, 71, 31), Ipv4Addr::new(10, 196, 0, 8)]
        );
    }

    #[test]
    fn ambiguous_wifi_and_cellular_under_tun_returns_unknown_without_route_hint() {
        let ifaces = vec![
            IfaceAddr {
                name: "tun0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(172, 19, 0, 1)),
            },
            IfaceAddr {
                name: "wlan0".into(),
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
            },
            IfaceAddr {
                name: "rmnet_data1".into(),
                ip: IpAddr::V4(Ipv4Addr::new(10, 88, 1, 5)),
            },
        ];
        let d_ambig = build_discovery(Some(Ipv4Addr::new(172, 19, 0, 1)), None, &ifaces, None);
        assert_eq!(d_ambig.net_kind, NetworkKind::Unknown);

        let d_hinted = build_discovery(
            Some(Ipv4Addr::new(172, 19, 0, 1)),
            None,
            &ifaces,
            Some(NetworkKind::Cellular),
        );
        assert_eq!(d_hinted.net_kind, NetworkKind::Cellular);
    }
}

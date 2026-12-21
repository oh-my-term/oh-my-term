//! Native Tailscale tailnet address and local peer discovery.
//!
//! Works without requiring Tailscale to be installed:
//! - Always detects local Tailscale interface addresses (`100.64.0.0/10` CGNAT
//!   IPv4 + `fd7a:115c:a1e0::/48` Tailscale IPv6).
//! - Optionally queries `tailscale status --json` (bounded 2s timeout) to
//!   surface online tailnet peers for one-click connection on desktop.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use serde::{Deserialize, Serialize};

/// Whether an IP address belongs to Tailscale's CGNAT IPv4 (`100.64.0.0/10`)
/// or Tailscale's ULA IPv6 (`fd7a:115c:a1e0::/48`) range.
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_tailscale_v4(v4),
        IpAddr::V6(v6) => is_tailscale_v6(v6),
    }
}

pub fn is_tailscale_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0b1100_0000) == 64
}

pub fn is_tailscale_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// Enumerate local Tailscale interface IP addresses (`100.64.0.0/10` and
/// `fd7a:115c:a1e0::/48`), preferring IPv4 first.
pub fn local_tailscale_ips() -> Vec<IpAddr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for iface in ifaces {
        let ip = iface.ip().to_canonical();
        if !is_tailscale_ip(ip) {
            continue;
        }
        match ip {
            IpAddr::V4(_) if !v4.contains(&ip) => v4.push(ip),
            IpAddr::V6(_) if !v6.contains(&ip) => v6.push(ip),
            _ => {}
        }
    }
    v4.extend(v6);
    v4
}

/// Discovered peer from local `tailscale status --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTailscalePeer {
    pub hostname: String,
    pub dns_name: String,
    pub ips: Vec<String>,
    pub os: String,
    pub online: bool,
    pub is_self: bool,
}

/// Parse `tailscale status --json` output into a clean peer list.
pub fn parse_tailscale_status_json(raw: &str) -> Result<Vec<LocalTailscalePeer>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("parsing tailscale status JSON: {e}"))?;
    let mut peers = Vec::new();

    let extract = |obj: &serde_json::Value, is_self: bool| -> Option<LocalTailscalePeer> {
        let ips: Vec<String> = obj
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if ips.is_empty() {
            return None;
        }
        let hostname = obj
            .get("HostName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let dns_name = obj
            .get("DNSName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('.')
            .to_string();
        let os = obj
            .get("OS")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let online = if is_self {
            true
        } else {
            obj.get("Online").and_then(|v| v.as_bool()).unwrap_or(false)
        };
        Some(LocalTailscalePeer {
            hostname: if hostname.is_empty() {
                dns_name.split('.').next().unwrap_or("tailscale-peer").to_string()
            } else {
                hostname
            },
            dns_name,
            ips,
            os,
            online,
            is_self,
        })
    };

    if let Some(self_obj) = v.get("Self") {
        if let Some(p) = extract(self_obj, true) {
            peers.push(p);
        }
    }
    if let Some(peer_map) = v.get("Peer").and_then(|v| v.as_object()) {
        for peer_obj in peer_map.values() {
            if let Some(p) = extract(peer_obj, false) {
                peers.push(p);
            }
        }
    }
    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.is_self.cmp(&b.is_self))
            .then_with(|| a.hostname.to_lowercase().cmp(&b.hostname.to_lowercase()))
    });
    Ok(peers)
}

/// Query local `tailscale status --json` if the Tailscale CLI is installed.
/// Always returns an empty list cleanly when Tailscale is not installed or
/// stopped (never errors on non-Tailscale hosts).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub async fn discover_local_tailscale_peers() -> Vec<LocalTailscalePeer> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "tailscale",
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ]
    } else if cfg!(windows) {
        &[
            "tailscale",
            r"C:\Program Files\Tailscale\tailscale.exe",
            r"C:\Program Files (x86)\Tailscale\tailscale.exe",
        ]
    } else {
        &["tailscale", "/usr/bin/tailscale", "/usr/local/bin/tailscale"]
    };

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(2500);
    for bin in candidates {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(["status", "--json"]).kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let per_cmd = remaining.min(std::time::Duration::from_secs(2));
        let Ok(Ok(output)) = tokio::time::timeout(per_cmd, cmd.output()).await else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(&output.stdout) {
            if let Ok(peers) = parse_tailscale_status_json(text) {
                return peers;
            }
        }
    }
    Vec::new()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn discover_local_tailscale_peers() -> Vec<LocalTailscalePeer> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_tailscale_ipv4_and_ipv6_ranges() {
        assert!(is_tailscale_ip("100.64.0.1".parse().unwrap()));
        assert!(is_tailscale_ip("100.127.255.254".parse().unwrap()));
        assert!(!is_tailscale_ip("100.63.255.255".parse().unwrap()));
        assert!(!is_tailscale_ip("100.128.0.1".parse().unwrap()));
        assert!(!is_tailscale_ip("192.168.1.1".parse().unwrap()));
        assert!(is_tailscale_ip("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!is_tailscale_ip("fe80::1".parse().unwrap()));
    }

    #[test]
    fn parses_tailscale_status_json() {
        let sample = r#"{
            "Self": {
                "HostName": "my-mac",
                "DNSName": "my-mac.tailnet.ts.net.",
                "TailscaleIPs": ["100.100.1.1", "fd7a:115c:a1e0::1"],
                "OS": "macOS"
            },
            "Peer": {
                "k1": {
                    "HostName": "dev-box",
                    "DNSName": "dev-box.tailnet.ts.net.",
                    "TailscaleIPs": ["100.100.1.2"],
                    "OS": "linux",
                    "Online": true
                },
                "k2": {
                    "HostName": "offline-win",
                    "DNSName": "offline-win.tailnet.ts.net.",
                    "TailscaleIPs": ["100.100.1.3"],
                    "OS": "windows",
                    "Online": false
                }
            }
        }"#;
        let peers = parse_tailscale_status_json(sample).unwrap();
        assert_eq!(peers.len(), 3);
        assert_eq!(peers[0].hostname, "dev-box");
        assert!(peers[0].online && !peers[0].is_self);
        assert_eq!(peers[1].hostname, "my-mac");
        assert!(peers[1].is_self);
        assert_eq!(peers[2].hostname, "offline-win");
        assert!(!peers[2].online);
    }
}

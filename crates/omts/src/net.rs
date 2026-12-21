//! Network-address helpers. `trust_proxy` is off by default, so direct
//! deployments use only the TCP peer. When omts is explicitly configured behind
//! a trusted reverse proxy, `X-Real-IP` may be used for display and selected
//! proxy-facing rate-limit keys.
//!
//! Spec: (archived specs, see git history) §7.

use axum::http::HeaderMap;
use ipnet::IpNet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

/// Derive the IP shown in UI / stored as `device.registered_ip`.
/// Always returns just the IP component (no port), matching the existing
/// storage format at `handler_devices.rs:65` (`addr.ip().to_string()`).
///
/// * `trust_proxy = true` — prefer `X-Real-IP` if present and parses as a
///   valid IpAddr; fall back to the TCP peer's IP.
/// * `trust_proxy = false` — always the TCP peer's IP (safe default).
///
/// Validation: `X-Real-IP` must parse as `IpAddr`. A header with an unparseable
/// value (e.g., forged garbage) falls back to the peer. This bounds the damage
/// if a misconfigured upstream passes through untrusted client input.
///
pub fn display_ip(headers: &HeaderMap, peer: &SocketAddr, trust_proxy: bool) -> String {
    proxy_aware_ip_addr(headers, peer, trust_proxy).to_string()
}

/// Derive the IP key for rate-limit buckets on routes served through nginx.
///
/// With `trust_proxy = false`, this is always the TCP peer and ignores
/// spoofable headers. With `trust_proxy = true`, nginx is expected to strip and
/// set `X-Real-IP`, so the key becomes the real caller IP instead of the shared
/// nginx/loopback peer. This applies to EVERY proxy-aware bucket — including
/// login-failure limiting (gitea#24 S7): keep `trust_proxy = false` whenever
/// omts is directly reachable, and keep the fronting proxy unconditionally
/// overwriting `X-Real-IP` when it is true.
pub fn rate_limit_ip(headers: &HeaderMap, peer: &SocketAddr, trust_proxy: bool) -> String {
    proxy_aware_ip_addr(headers, peer, trust_proxy).to_string()
}

/// Coarse network key of a client address: IPv4 collapsed to its /24, IPv6
/// to its /64 (issue #16 W1-01). A system-browser OAuth grant is parked with
/// the key of the network that performed the exchange, and only a poll from
/// the same key may claim it — the attacker's shell and the victim's browser
/// sit on different networks. A prefix rather than the exact address because
/// a legitimate sign-in runs the consent page in the system browser and the
/// poll in the shell's WebView: mobile carriers and dual-stack deployments
/// may give those two connections different addresses in one prefix.
/// IPv4-mapped IPv6 addresses (dual-stack listener) key as IPv4 so that the
/// same client matches however the socket reported it.
pub fn net_key(ip: IpAddr) -> String {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        _ => ip,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("v4/{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("v6/{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

/// [`net_key`] of the caller's proxy-aware address — same derivation as
/// [`rate_limit_ip`] (`X-Real-IP` only when `trust_proxy` is on, otherwise
/// the TCP peer). Behind a reverse proxy the pin is only meaningful with
/// `trust_proxy = true`: with it off, every request keys as the proxy's own
/// network and the comparison always passes.
pub fn source_net(headers: &HeaderMap, peer: &SocketAddr, trust_proxy: bool) -> String {
    net_key(proxy_aware_ip_addr(headers, peer, trust_proxy))
}

pub fn ip_in_allowlist(
    headers: &HeaderMap,
    peer: &SocketAddr,
    trust_proxy: bool,
    allowlist: &[IpNet],
) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let ip = proxy_aware_ip_addr(headers, peer, trust_proxy);
    allowlist.iter().any(|net| net.contains(&ip))
}

pub(crate) fn proxy_aware_ip_addr(headers: &HeaderMap, peer: &SocketAddr, trust_proxy: bool) -> IpAddr {
    if trust_proxy {
        if let Some(v) = headers.get("x-real-ip") {
            if let Ok(s) = v.to_str() {
                let trimmed = s.trim();
                if let Ok(ip) = trimmed.parse::<IpAddr>() {
                    return ip;
                }
            }
        }
    }
    peer.ip()
}

// =========================================================================
// Webhook target validation (SSRF guard)
// =========================================================================

/// Failure modes of [`validate_webhook_target`].
#[derive(Debug, thiserror::Error)]
pub enum WebhookTargetError {
    #[error("invalid webhook URL: {0}")]
    InvalidUrl(String),
    #[error("webhook host {host} is a forbidden network address ({kind}): {addr}")]
    ForbiddenAddress {
        host: String,
        addr: IpAddr,
        kind: &'static str,
    },
    #[error("webhook host {0} does not resolve to any address")]
    Unresolvable(String),
}

/// Classify an address as loopback / private / link-local / multicast /
/// broadcast / unspecified, or `None` when it is a normal public address.
/// v6-native ranges are checked first (`::1` stays loopback, it must not decay
/// to 0.0.0.1 via to_ipv4); IPv6 spellings of IPv4 addresses — both mapped
/// (`::ffff:a.b.c.d`) and the older compatible form (`::a.b.c.d`) — are then
/// judged by their IPv4 payload, so neither spelling can smuggle a forbidden
/// host through.
fn forbidden_kind(ip: IpAddr) -> Option<&'static str> {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => {
            // v6-native checks run FIRST: `::1` must stay loopback instead of
            // decaying to 0.0.0.1 (a "public" address) via to_ipv4().
            if let Some(kind) = forbidden_kind_v6(v6) {
                return Some(kind);
            }
            // The v6 form is clean; judge by the v4 payload instead — this
            // catches both IPv4 spellings (`::ffff:a.b.c.d` mapped and the
            // older `::a.b.c.d` compatible) smuggling a forbidden host.
            return v6.to_ipv4().and_then(forbidden_kind_v4);
        }
    };
    forbidden_kind_v4(v4)
}

fn forbidden_kind_v4(v4: std::net::Ipv4Addr) -> Option<&'static str> {
    if v4.is_loopback() {
        Some("loopback")
    } else if v4.is_private() {
        Some("private")
    } else if v4.is_link_local() {
        // 169.254.0.0/16 — includes the cloud metadata service
        // address 169.254.169.254.
        Some("link-local")
    } else if v4.is_multicast() {
        Some("multicast")
    } else if v4.is_broadcast() {
        Some("broadcast")
    } else if v4.is_unspecified() {
        // 0.0.0.0
        Some("unspecified")
    } else {
        None
    }
}

fn forbidden_kind_v6(v6: std::net::Ipv6Addr) -> Option<&'static str> {
    if v6.is_loopback() {
        Some("loopback")
    } else if v6.is_unique_local() {
        Some("unique-local")
    } else if v6.is_unicast_link_local() {
        // fe80::/10
        Some("link-local")
    } else if v6.is_multicast() {
        Some("multicast")
    } else if v6.is_unspecified() {
        Some("unspecified")
    } else {
        None
    }
}

/// Reject webhook URLs whose target is not a public network address.
///
/// The feishu webhook URL is operator-configured but stored as config, so a
/// compromised admin session (or a leaked `--feishu-webhook` flag) must not
/// be able to turn omts into a proxy for probing internal networks —
/// loopback, RFC1918 private ranges, link-local (including the cloud
/// metadata address 169.254.169.254), multicast, broadcast, `0.0.0.0`, and
/// their IPv6 counterparts (incl. IPv4-mapped and unique-local) are all
/// refused, both when an admin saves the config and before every send.
///
/// Domain hosts are resolved via `ToSocketAddrs` and every resolved address
/// must be public. Residual risk, accepted: DNS rebinding TOCTOU — this
/// check and the later HTTP client each do their own DNS resolution, so an
/// attacker who fully controls the webhook domain's DNS could answer the
/// validation lookup with a public address and the delivery lookup with an
/// internal one. Pinning the validated IP through to the request would need
/// a custom reqwest resolver; given the URL comes from an authenticated
/// admin (not end-user input) and re-validation runs on every send, that
/// extra machinery was judged out of proportion.
pub fn validate_webhook_target(raw: &str) -> Result<(), WebhookTargetError> {
    let url = url::Url::parse(raw).map_err(|e| WebhookTargetError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WebhookTargetError::InvalidUrl(format!(
            "scheme must be http or https, got {:?}",
            url.scheme()
        )));
    }

    match url.host() {
        Some(url::Host::Ipv4(v4)) => check_literal(IpAddr::V4(v4)),
        Some(url::Host::Ipv6(v6)) => check_literal(IpAddr::V6(v6)),
        Some(url::Host::Domain(domain)) => {
            let host = domain.to_string();
            let port = url
                .port_or_known_default()
                .ok_or_else(|| WebhookTargetError::InvalidUrl("URL has no port".to_string()))?;
            let addrs: Vec<SocketAddr> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|_| WebhookTargetError::Unresolvable(host.clone()))?
                .collect();
            if addrs.is_empty() {
                return Err(WebhookTargetError::Unresolvable(host));
            }
            for addr in addrs {
                if let Some(kind) = forbidden_kind(addr.ip()) {
                    return Err(WebhookTargetError::ForbiddenAddress {
                        host,
                        addr: addr.ip(),
                        kind,
                    });
                }
            }
            Ok(())
        }
        None => Err(WebhookTargetError::InvalidUrl(
            "URL has no host".to_string(),
        )),
    }
}

fn check_literal(ip: IpAddr) -> Result<(), WebhookTargetError> {
    match forbidden_kind(ip) {
        Some(kind) => Err(WebhookTargetError::ForbiddenAddress {
            host: ip.to_string(),
            addr: ip,
            kind,
        }),
        None => Ok(()),
    }
}

// =========================================================================
// OAuth endpoint override validation (issue #16 W1-05)
// =========================================================================

/// Whether the public Internet routes to an address — for the OAuth
/// endpoint policy, which promises "public" (issue #16 W1-05). It is a
/// positive test, so that a range nobody thought of is refused by default:
/// an IPv4 address must be outside every block of the IANA special-purpose
/// registry, and an IPv6 address must lie inside the one top-level range
/// IANA holds for global unicast (`2000::/3`) and outside the special blocks
/// in it. What this does not do is mirror IANA's allocation table: space
/// inside `2000::/3` that is not yet allocated to a registry, or is listed
/// as reserved for future allocation, is accepted. It is routed nowhere
/// today, so it can only matter to a network that routes it itself — and
/// such a network can do the same with allocated space. An allocation table
/// would have to follow every new IANA assignment to avoid refusing a
/// future IdP, for no security gain. [`forbidden_kind`], the list of
/// known-private ranges shared with the webhooks, let shared address space
/// (100.64.0.0/10), benchmarking and documentation blocks, and most of the
/// reserved IPv6 space through. Webhooks keep that narrower list: an
/// intranet webhook target is a deployment's own choice.
pub fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_globally_routable(v4.octets()),
        // An IPv4 address spelled inside IPv6 is judged by its payload,
        // like in `forbidden_kind`.
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4_globally_routable(v4.octets()),
            None => v6_globally_routable(v6.segments()),
        },
    }
}

fn v4_globally_routable(octets: [u8; 4]) -> bool {
    let [a, b, c, _] = octets;
    match a {
        // "This network", private, loopback.
        0 | 10 | 127 => false,
        // 100.64.0.0/10 — shared address space (carrier-grade NAT).
        100 if b & 0xc0 == 64 => false,
        // 169.254.0.0/16 — link-local.
        169 if b == 254 => false,
        // 172.16.0.0/12 — private.
        172 if b & 0xf0 == 16 => false,
        192 if b == 168 => false, // private
        // 192.0.0.0/24 IETF protocol assignments, 192.0.2.0/24 TEST-NET-1.
        192 if b == 0 && (c == 0 || c == 2) => false,
        // 192.88.99.0/24 — the retired 6to4 relay anycast block.
        192 if b == 88 && c == 99 => false,
        // 198.18.0.0/15 — benchmarking.
        198 if b == 18 || b == 19 => false,
        // 198.51.100.0/24 TEST-NET-2.
        198 if b == 51 && c == 100 => false,
        // 203.0.113.0/24 TEST-NET-3.
        203 if b == 0 && c == 113 => false,
        // 224.0.0.0/4 multicast, 240.0.0.0/4 reserved (incl. broadcast).
        224..=255 => false,
        _ => true,
    }
}

fn v6_globally_routable(seg: [u16; 8]) -> bool {
    let [g0, g1, g2, g3, g4, g5, lo_hi, lo_lo] = seg;
    // 64:ff9b::/96 — the NAT64 well-known prefix: the address names an
    // IPv4 host, so that host decides. (The network-specific prefixes of
    // RFC 8215 lie inside providers' own space and need no rule of their
    // own; 64:ff9b:1::/48 is not inside 2000::/3 and falls through.)
    if g0 == 0x0064 && g1 == 0xff9b && (g2 | g3 | g4 | g5) == 0 {
        return v4_globally_routable([
            (lo_hi >> 8) as u8,
            lo_hi as u8,
            (lo_lo >> 8) as u8,
            lo_lo as u8,
        ]);
    }
    // Everything outside 2000::/3 — the only top-level range IANA holds
    // for global unicast — is unallocated or reserved by the IETF, or
    // special-purpose: the unspecified, loopback and IPv4-compatible
    // spellings (::/96), discard-only (100::/64) and the dummy prefix
    // (100:0:0:1::/64), SRv6 SIDs (5f00::/16), unique-local (fc00::/7),
    // link-local (fe80::/10), the retired site-local (fec0::/10) and
    // multicast (ff00::/8).
    if g0 & 0xe000 != 0x2000 {
        return false;
    }
    // Inside 2000::/3, the special-purpose blocks: 2001::/23 (IETF
    // protocol assignments — Teredo, benchmarking, ORCHID), the two
    // documentation blocks 2001:db8::/32 and 3fff::/20, and 6to4
    // (2002::/16). The few globally reachable anycast services inside
    // 2001::/23 are refused with it; none of them hosts an IdP.
    if g0 == 0x2001 && g1 < 0x0200 {
        return false;
    }
    if (g0 == 0x2001 && g1 == 0x0db8) || (g0 == 0x3fff && g1 < 0x1000) {
        return false;
    }
    g0 != 0x2002
}

/// A destination that passed [`validate_oauth_endpoint_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundTarget {
    /// The host as written in the URL when it is a name; `None` for a
    /// literal IP address.
    pub domain: Option<String>,
    pub port: u16,
    /// Every address the host stands for — all public, or all loopback.
    pub addrs: Vec<IpAddr>,
}

fn is_loopback_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Where an OAuth provider endpoint override (issue #16 W1-05) may point.
///
/// The GitHub token / user-info and Google token / user-info endpoints are
/// the destinations omts POSTs the decrypted `client_secret` to. Left
/// unrestricted they let an admin send that secret anywhere or use omts to
/// probe the network around it. Two shapes are accepted:
///
/// - `https://` on a host whose every resolved address is public;
/// - `http://` or `https://` on a host whose every resolved address is
///   loopback — a stand-in provider on the omts host itself, which the e2e
///   rigs reach through an SSH tunnel.
///
/// Anything else is refused: every address the public Internet does not
/// route to (see [`is_globally_routable`] — private, shared, loopback in a
/// mixed answer, link-local incl. the cloud metadata address, multicast,
/// documentation, benchmarking, reserved, the IPv6 transition spellings,
/// and IPv6 outside `2000::/3`; a NAT64 well-known-prefix address is judged
/// by the IPv4 host it names), a name that does not resolve, and cleartext
/// to a public host. The addresses come from a real lookup, so a
/// name is judged by what it resolves to, not by how it is spelled. This
/// resolves DNS and therefore blocks: call it through
/// `tokio::task::spawn_blocking`. The failure text reuses
/// [`WebhookTargetError`].
pub fn validate_oauth_endpoint_target(raw: &str) -> Result<OutboundTarget, WebhookTargetError> {
    let url = url::Url::parse(raw).map_err(|e| WebhookTargetError::InvalidUrl(e.to_string()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| WebhookTargetError::InvalidUrl("URL has no port".to_string()))?;
    let (domain, addrs) = match url.host() {
        Some(url::Host::Ipv4(v4)) => (None, vec![IpAddr::V4(v4)]),
        Some(url::Host::Ipv6(v6)) => (None, vec![IpAddr::V6(v6)]),
        Some(url::Host::Domain(name)) => {
            let host = name.to_string();
            let resolved: Vec<SocketAddr> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|_| WebhookTargetError::Unresolvable(host.clone()))?
                .collect();
            if resolved.is_empty() {
                return Err(WebhookTargetError::Unresolvable(host));
            }
            (
                Some(host),
                resolved.into_iter().map(|socket| socket.ip()).collect(),
            )
        }
        None => {
            return Err(WebhookTargetError::InvalidUrl(
                "URL has no host".to_string(),
            ))
        }
    };

    let loopback_only = addrs.iter().copied().all(is_loopback_addr);
    let scheme_ok = match url.scheme() {
        "https" => true,
        "http" => loopback_only,
        _ => false,
    };
    if !scheme_ok {
        return Err(WebhookTargetError::InvalidUrl(format!(
            "scheme must be https (plain http only for a loopback host), got {:?}",
            url.scheme()
        )));
    }
    if !loopback_only {
        for addr in &addrs {
            if !is_globally_routable(*addr) {
                return Err(WebhookTargetError::ForbiddenAddress {
                    host: domain.clone().unwrap_or_else(|| addr.to_string()),
                    addr: *addr,
                    kind: "non-public",
                });
            }
        }
    }
    Ok(OutboundTarget { domain, port, addrs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> SocketAddr {
        "127.0.0.1:55555".parse().unwrap()
    }

    #[test]
    fn oauth_endpoint_target_accepts_public_https_and_loopback() {
        // Literal addresses only: the test needs no DNS.
        for ok in [
            "https://8.8.8.8/token",
            "https://8.8.8.8:8443/token",
            "https://[2606:4700:4700::1111]/token",
            "https://[2001:4860:4860::8888]/token",
            // Either side of the special blocks inside 2000::/3, and of
            // 2000::/3 itself.
            "https://[2000::1]/token",
            "https://[2001:200::1]/token",
            "https://[2003::1]/token",
            "https://[2620:4f:8000::1]/token",
            // The far edge of 2000::/3 and of 3fff::/20. These are boundary
            // samples for this classification, not claims that IANA has
            // allocated them: space inside 2000::/3 is taken as public
            // whether or not it is allocated yet (see `is_globally_routable`).
            "https://[3fff:1000::1]/token",
            "https://[3fff:ffff::1]/token",
            // NAT64 spelling of 8.8.8.8.
            "https://[64:ff9b::808:808]/token",
            "https://192.88.98.1/token",
            "https://192.88.100.1/token",
            // Either side of the shared address space (100.64.0.0/10) is public.
            "https://100.63.255.255/token",
            "https://100.128.0.1/token",
            "http://127.0.0.1:18080/token",
            "https://127.0.0.2/token",
            "http://[::1]:18080/token",
        ] {
            let target = validate_oauth_endpoint_target(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
            assert_eq!(target.domain, None, "{ok}");
            assert_eq!(target.addrs.len(), 1, "{ok}");
        }
    }

    #[test]
    fn oauth_endpoint_target_refuses_what_the_public_internet_does_not_route() {
        for bad in [
            "https://10.0.0.1/token",
            "https://172.16.0.1/token",
            "https://192.168.1.10/token",
            "https://169.254.169.254/latest/meta-data",
            "https://0.0.0.0/token",
            "https://224.0.0.1/token",
            "https://255.255.255.255/token",
            "https://[fd00::1]/token",
            "https://[fe80::1]/token",
            // IPv4 spellings inside IPv6 literals are judged by their payload.
            "https://[::ffff:10.0.0.1]/token",
            "https://[::10.0.0.1]/token",
            // Shared address space (carrier-grade NAT), IETF protocol
            // assignments, documentation, benchmarking and reserved blocks
            // are not private — and not addresses the public Internet
            // routes to either (issue #16 W1-05, codex p3).
            "https://100.64.0.1/token",
            "https://100.127.255.254/token",
            "https://192.0.0.1/token",
            "https://192.0.2.1/token",
            "https://198.18.0.1/token",
            "https://198.51.100.1/token",
            "https://203.0.113.1/token",
            "https://240.0.0.1/token",
            "https://192.88.99.2/token",
            // The IPv6 counterparts, the transition spellings, and the
            // edges of 2000::/3 — everything outside it is not routed.
            "https://[::]/token",
            "https://[::8.8.8.8]/token",
            "https://[::ffff:100.64.0.1]/token",
            // NAT64: the well-known prefix names an IPv4 host — a private
            // host is still private; the local-use prefix names whatever
            // the network wants; and the prefix is exactly /96 — one bit
            // more before the IPv4 part is some other address.
            "https://[64:ff9b::a00:1]/token",
            "https://[64:ff9b::1:808:808]/token",
            "https://[64:ff9b:1::1]/token",
            "https://[100::1]/token",
            "https://[100:0:0:1::1]/token",
            "https://[1fff::1]/token",
            "https://[2001::1]/token",
            "https://[2001:1ff::1]/token",
            "https://[2001:db8::1]/token",
            "https://[2002::1]/token",
            "https://[3fff::1]/token",
            "https://[3fff:fff::1]/token",
            "https://[4000::1]/token",
            "https://[5f00::1]/token",
            "https://[8000::1]/token",
            "https://[fec0::1]/token",
            "https://[ff02::1]/token",
            // Cleartext to anything that is not loopback.
            "http://8.8.8.8/token",
            "http://[2606:4700:4700::1111]/token",
            "ftp://8.8.8.8/token",
            "file:///etc/passwd",
            "https:///token",
        ] {
            assert!(
                validate_oauth_endpoint_target(bad).is_err(),
                "{bad} must be refused"
            );
        }
        // A name is judged by what it resolves to; one that resolves to
        // nothing is refused rather than waved through.
        assert!(
            validate_oauth_endpoint_target("https://oauth-endpoint-test.invalid/token").is_err(),
            "an unresolvable endpoint host must be refused"
        );
    }

    #[test]
    fn trust_proxy_reads_valid_x_real_ip() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "203.0.113.5".parse().unwrap());
        assert_eq!(display_ip(&h, &peer(), true), "203.0.113.5");
        assert_eq!(rate_limit_ip(&h, &peer(), true), "203.0.113.5");
    }

    #[test]
    fn trust_proxy_falls_back_when_header_missing() {
        let h = HeaderMap::new();
        assert_eq!(display_ip(&h, &peer(), true), "127.0.0.1");
    }

    #[test]
    fn trust_proxy_ignores_empty_header() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "".parse().unwrap());
        assert_eq!(display_ip(&h, &peer(), true), "127.0.0.1");
    }

    #[test]
    fn trust_proxy_rejects_malformed_header() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "not-an-ip".parse().unwrap());
        assert_eq!(display_ip(&h, &peer(), true), "127.0.0.1");
    }

    #[test]
    fn no_trust_proxy_always_returns_peer_ip_even_if_header_set() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "203.0.113.5".parse().unwrap());
        assert_eq!(display_ip(&h, &peer(), false), "127.0.0.1");
        assert_eq!(rate_limit_ip(&h, &peer(), false), "127.0.0.1");
    }

    #[test]
    fn net_key_collapses_v4_to_24_and_v6_to_64() {
        let v4 = |s: &str| net_key(s.parse::<IpAddr>().unwrap());
        assert_eq!(v4("203.0.113.7"), "v4/203.0.113.0/24");
        assert_eq!(v4("203.0.113.254"), "v4/203.0.113.0/24", "same /24");
        assert_ne!(v4("203.0.114.1"), v4("203.0.113.1"), "adjacent /24 differs");

        let v6 = |s: &str| net_key(s.parse::<IpAddr>().unwrap());
        assert_eq!(
            v6("2001:db8:1:2:3:4:5:6"),
            "v6/2001:db8:1:2::/64",
            "host bits are dropped"
        );
        assert_ne!(v6("2001:db8:1:2::1"), v6("2001:db8:1:3::1"));
    }

    #[test]
    fn net_key_keys_v4_mapped_v6_as_v4() {
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert_eq!(net_key(mapped), "v4/203.0.113.0/24");
        // A plain (non-mapped) v6 address with the same low bits stays v6.
        let plain: IpAddr = "2001:db8::203.0.113.7".parse().unwrap();
        assert!(net_key(plain).starts_with("v6/"));
    }

    #[test]
    fn source_net_follows_trust_proxy_like_rate_limit_ip() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "198.51.100.9".parse().unwrap());
        assert_eq!(source_net(&h, &peer(), true), "v4/198.51.100.0/24");
        assert_eq!(
            source_net(&h, &peer(), false),
            "v4/127.0.0.0/24",
            "header is ignored without trust_proxy"
        );
        let h = HeaderMap::new();
        assert_eq!(source_net(&h, &peer(), true), "v4/127.0.0.0/24");
    }

    #[test]
    fn ipv6_peer() {
        let p: SocketAddr = "[::1]:55555".parse().unwrap();
        assert_eq!(display_ip(&HeaderMap::new(), &p, true), "::1");
    }

    #[test]
    fn allowlist_matches_proxy_aware_ip() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "203.0.113.5".parse().unwrap());
        let allowlist = vec!["203.0.113.0/24".parse::<IpNet>().unwrap()];
        assert!(ip_in_allowlist(&h, &peer(), true, &allowlist));
        assert!(!ip_in_allowlist(&h, &peer(), false, &allowlist));
    }

    #[test]
    fn empty_allowlist_denies_metrics() {
        assert!(!ip_in_allowlist(&HeaderMap::new(), &peer(), true, &[]));
    }

    // ------------------------------------------------------------------
    // validate_webhook_target (R12d)
    // ------------------------------------------------------------------

    fn rejected_kind(url: &str) -> String {
        let err = validate_webhook_target(url).expect_err(url);
        match err {
            WebhookTargetError::ForbiddenAddress { kind, .. } => kind.to_string(),
            other => panic!("expected ForbiddenAddress for {url}, got: {other}"),
        }
    }

    #[test]
    fn webhook_rejects_forbidden_ipv4_literals_per_segment() {
        assert_eq!(rejected_kind("http://127.0.0.1/hook"), "loopback");
        assert_eq!(rejected_kind("http://10.0.0.5/hook"), "private");
        assert_eq!(rejected_kind("http://172.16.1.2/hook"), "private");
        assert_eq!(rejected_kind("http://192.168.1.2/hook"), "private");
        // Cloud metadata service address.
        assert_eq!(rejected_kind("http://169.254.169.254/meta"), "link-local");
        assert_eq!(rejected_kind("http://169.254.0.1/hook"), "link-local");
        assert_eq!(rejected_kind("http://224.0.0.1/hook"), "multicast");
        assert_eq!(rejected_kind("http://255.255.255.255/hook"), "broadcast");
        assert_eq!(rejected_kind("http://0.0.0.0/hook"), "unspecified");
    }

    #[test]
    fn webhook_rejects_forbidden_ipv6_literals() {
        assert_eq!(rejected_kind("http://[::1]/hook"), "loopback");
        assert_eq!(rejected_kind("http://[fe80::1]/hook"), "link-local");
        assert_eq!(rejected_kind("http://[fc00::1]/hook"), "unique-local");
        assert_eq!(rejected_kind("http://[ff02::1]/hook"), "multicast");
        assert_eq!(rejected_kind("http://[::]/hook"), "unspecified");
        // IPv4-mapped spelling must not smuggle a private host through.
        assert_eq!(rejected_kind("http://[::ffff:127.0.0.1]/hook"), "loopback");
        assert_eq!(
            rejected_kind("http://[::ffff:169.254.169.254]/meta"),
            "link-local"
        );
        // The older IPv4-compatible spelling (`::a.b.c.d`) must be judged by
        // its v4 payload too — and must NOT let v6-native ranges escape first
        // (`::1` stays loopback rather than decaying to 0.0.0.1).
        assert_eq!(rejected_kind("http://[::127.0.0.1]/hook"), "loopback");
        assert_eq!(rejected_kind("http://[::10.0.0.5]/hook"), "private");
    }

    #[test]
    fn webhook_allows_public_address_literals() {
        validate_webhook_target("https://8.8.8.8/hook").expect("public IPv4 literal");
        validate_webhook_target("https://203.0.113.10:8443/hook").expect("public IPv4 with port");
        validate_webhook_target("https://[2606:4700::1111]/hook").expect("public IPv6 literal");
    }

    #[test]
    fn webhook_rejects_domain_resolving_to_loopback() {
        // `localhost` resolves via /etc/hosts (no network needed) to a
        // loopback address — covers the resolve-then-check-all-addresses path.
        let err = validate_webhook_target("http://localhost:8080/hook")
            .expect_err("localhost must be rejected");
        match err {
            WebhookTargetError::ForbiddenAddress { kind, .. } => assert_eq!(kind, "loopback"),
            other => panic!("expected ForbiddenAddress, got: {other}"),
        }
    }

    #[test]
    fn webhook_rejects_non_http_schemes_and_garbage() {
        assert!(matches!(
            validate_webhook_target("file:///etc/passwd"),
            Err(WebhookTargetError::InvalidUrl(_))
        ));
        assert!(matches!(
            validate_webhook_target("not a url"),
            Err(WebhookTargetError::InvalidUrl(_))
        ));
    }
}

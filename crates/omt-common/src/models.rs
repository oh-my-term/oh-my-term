use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Well-known default starting port for `omtc --direct` (below all OS ephemeral ranges).
pub const DEFAULT_DIRECT_PORT: u16 = 4222;
/// Upper bound (inclusive) for automatic `+1` port fallback when `DEFAULT_DIRECT_PORT` is in use.
pub const DEFAULT_DIRECT_PORT_MAX: u16 = 4242;

/// Tailscale DERP / IP-DERP relay server specification.
///
/// Supports both standard HTTPS DERP servers (verified via WebPKI roots) and
/// China-friendly IP-DERP servers running on a bare IP with self-signed TLS
/// certificates (`ip_derp = true`, optionally pinned via `cert_sha256` and/or
/// custom `sni`). All oh-my-term terminal and catalog traffic inside the DERP
/// tunnel remains end-to-end encrypted and mutually authenticated by OMT's own
/// Ed25519/P-384 + X25519 + AES-GCM + TOFU/authorized_keys layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerpServerSpec {
    /// Base URL, e.g. `https://derp1.tailscale.com` or `https://1.2.3.4:12345`.
    pub url: String,
    /// Optional human-readable label / region name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// IP-DERP mode: accept self-signed / bare-IP TLS certificates without a
    /// formal CA-signed domain HTTPS certificate.
    #[serde(default)]
    pub ip_derp: bool,
    /// Optional SHA-256 certificate pin (`SHA256:<base64>` or 64-char hex or
    /// Tailscale `sha256-raw:<64-hex>`). When set, the server's leaf TLS
    /// certificate must match this digest exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_sha256: Option<String>,
    /// Optional TLS SNI override (useful when an IP-DERP server presents a
    /// self-signed cert bound to a custom hostname while connecting by raw IP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sni: Option<String>,
    /// Optional HTTP `Host` header for the `GET /derp` Upgrade request when
    /// dialing a fixed IP behind a host-routed reverse proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_header: Option<String>,
    /// Optional TLS certificate hostname override (Tailscale `CertName` when it
    /// differs from `HostName`): TLS ClientHello SNI still uses `sni`/URL host,
    /// while WebPKI verifies the certificate against `cert_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_name: Option<String>,
    /// Optional explicit IPv4 dial override (`"1.2.3.4"` or `"none"` to disable
    /// IPv4 DNS fallback for this DERP node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<String>,
    /// Optional explicit IPv6 dial override (`"2001:db8::1"` or `"none"` to
    /// disable IPv6 DNS fallback for this DERP node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    /// Optional UDP STUN port on this DERP server (Tailscale `STUNPort`).
    /// `None` defaults to standard Tailscale STUN port 3478; `Some(0)` disables
    /// DERP-hosted STUN for this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun_port: Option<u16>,
}

/// Normalize a SHA-256 certificate pin (accepts `SHA256:<b64>`,
/// `sha256-raw:<64-hex>`, or 64-char hex with optional `:` separators) into
/// raw 32-byte digest.
pub fn parse_cert_sha256_pin(raw: &str) -> Result<[u8; 32], String> {
    use base64::{engine::general_purpose::STANDARD, engine::general_purpose::STANDARD_NO_PAD, Engine};
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("certificate SHA-256 pin is empty".into());
    }
    if let Some(rest) = trimmed
        .strip_prefix("SHA256:")
        .or_else(|| trimmed.strip_prefix("sha256:"))
    {
        let hex_candidate: String = rest
            .chars()
            .filter(|c| *c != ':' && !c.is_whitespace())
            .collect();
        if hex_candidate.len() == 64 && hex_candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = [0u8; 32];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = u8::from_str_radix(&hex_candidate[i * 2..i * 2 + 2], 16)
                    .map_err(|_| "invalid hex in SHA256 certificate pin")?;
            }
            return Ok(out);
        }
        let decoded = STANDARD_NO_PAD
            .decode(rest.trim_end_matches('='))
            .or_else(|_| STANDARD.decode(rest))
            .map_err(|_| "invalid base64 in SHA256 certificate pin")?;
        return decoded
            .try_into()
            .map_err(|_| "SHA256 certificate pin must be 32 bytes".to_string());
    }
    let hex_part = trimmed
        .strip_prefix("sha256-raw:")
        .or_else(|| trimmed.strip_prefix("SHA256-RAW:"))
        .unwrap_or(trimmed);
    let clean: String = hex_part.chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
    if clean.len() != 64 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid SHA-256 certificate pin (expected SHA256:<base64> or 64-char hex)".into());
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16)
            .map_err(|_| "invalid hex in SHA-256 certificate pin")?;
    }
    Ok(out)
}

/// Decode a 32-byte Curve25519 Tailscale/DERP node public key from
/// `nodekey:<64-hex>`, `tskey-pub:<base64>`, 64-char hex, or base64.
pub fn parse_derp_node_key(raw: &str) -> Result<[u8; 32], String> {
    use base64::{engine::general_purpose::STANDARD, engine::general_purpose::STANDARD_NO_PAD, Engine};
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("DERP node_key is required".into());
    }
    let body = trimmed
        .strip_prefix("nodekey:")
        .or_else(|| trimmed.strip_prefix("tskey-pub:"))
        .unwrap_or(trimmed);
    if body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&body[i * 2..i * 2 + 2], 16)
                .map_err(|_| "invalid hex in DERP node_key")?;
        }
        return Ok(out);
    }
    let decoded = STANDARD_NO_PAD
        .decode(body.trim_end_matches('='))
        .or_else(|_| STANDARD.decode(body))
        .map_err(|_| "invalid DERP node_key (expected 64-char hex or base64 32-byte key)")?;
    decoded
        .try_into()
        .map_err(|_| "DERP node_key must be exactly 32 bytes".to_string())
}

/// Encode a 32-byte Curve25519 DERP public key in canonical lowercase hex with
/// Tailscale's `nodekey:` prefix.
pub fn format_derp_node_key(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(8 + 64);
    out.push_str("nodekey:");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Default official DNS TXT discovery address for public P2P punch-only DERP nodes.
pub const DEFAULT_PUBLIC_DERP_TXT: &str = "txt://stun.ohmyterm.com";

impl DerpServerSpec {
    /// Default public punch-only DERP discovery spec (`txt://stun.ohmyterm.com`).
    pub fn default_public() -> Self {
        Self {
            url: DEFAULT_PUBLIC_DERP_TXT.to_string(),
            name: None,
            ip_derp: false,
            cert_sha256: None,
            sni: None,
            host_header: None,
            cert_name: None,
            ipv4: None,
            ipv6: None,
            stun_port: None,
        }
    }

    /// Returns true if this spec uses `txt://<domain>` DNS TXT multi-node discovery.
    pub fn is_txt_discovery(&self) -> bool {
        self.txt_discovery_domain().is_some()
    }

    /// If `self.url` is `txt://<domain>` (case-insensitive scheme), returns the normalized domain.
    pub fn txt_discovery_domain(&self) -> Option<&str> {
        let trimmed = self.url.trim();
        let (scheme, rest) = trimmed.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("txt") {
            return None;
        }
        let domain = rest.trim_end_matches('/');
        if domain.is_empty() || domain.contains('/') {
            return None;
        }
        Some(domain)
    }

    pub fn validate(&self) -> Result<(), String> {
        let trimmed = self.url.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err("DERP server URL is required".into());
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err("DERP server URL must start with https://, http://, or txt://".into());
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme == "txt" {
            let domain = rest.trim_end_matches('/');
            if domain.is_empty()
                || domain.len() > 253
                || domain.contains('/')
                || domain.contains(':')
                || domain.contains('@')
                || domain.contains('?')
                || domain.contains('#')
                || domain.chars().any(char::is_whitespace)
                || !domain.contains('.')
                || domain.parse::<std::net::IpAddr>().is_ok()
                || !domain.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err("invalid txt:// DERP discovery domain".into());
            }
            if self.cert_sha256.is_some()
                || self.sni.is_some()
                || self.host_header.is_some()
                || self.cert_name.is_some()
                || self.ipv4.is_some()
                || self.ipv6.is_some()
            {
                return Err(
                    "txt:// discovery entries cannot set per-node cert/sni/ip overrides".into(),
                );
            }
            return Ok(());
        }
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty()
            || authority.contains('@')
            || trimmed.contains('?')
            || trimmed.contains('#')
            || authority.chars().any(char::is_whitespace)
        {
            return Err("invalid DERP server URL".into());
        }
        let (host, port_opt) = if let Some(after_open) = authority.strip_prefix('[') {
            let Some((h, tail)) = after_open.split_once(']') else {
                return Err("DERP server URL has unclosed IPv6 bracket".into());
            };
            if h.parse::<std::net::Ipv6Addr>().is_err() {
                return Err("DERP server URL has invalid IPv6 address".into());
            }
            let port_opt = if tail.is_empty() {
                None
            } else if let Some(p) = tail.strip_prefix(':') {
                Some(p)
            } else {
                return Err("invalid DERP server URL port".into());
            };
            (h, port_opt)
        } else if let Some((h, p)) = authority.split_once(':') {
            if p.contains(':') {
                return Err("IPv6 DERP server URLs must wrap the address in brackets".into());
            }
            (h, Some(p))
        } else {
            (authority, None)
        };
        if host.is_empty() {
            return Err("DERP server URL missing host".into());
        }
        if let Some(p) = port_opt {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid DERP server URL port".into());
            }
            let port_num: u32 = p
                .parse()
                .map_err(|_| "invalid DERP server URL port".to_string())?;
            if port_num == 0 || port_num > 65535 {
                return Err("DERP server URL port must be in 1..=65535".into());
            }
        }
        let is_loopback = matches!(host, "localhost" | "127.0.0.1" | "::1");
        match scheme.as_str() {
            "https" => {}
            "http" if self.ip_derp || is_loopback => {}
            "http" => {
                return Err(
                    "plain http:// DERP requires ip_derp=true or loopback; use https:// for standard DERP"
                        .into(),
                );
            }
            _ => return Err("DERP server URL must use https://, http://, or txt://".into()),
        }
        if let Some(pin) = self.cert_sha256.as_deref() {
            if scheme != "https" {
                return Err("cert_sha256 requires an https:// DERP URL".into());
            }
            if pin.trim().is_empty() {
                return Err("cert_sha256 cannot be empty when specified".into());
            }
            parse_cert_sha256_pin(pin)?;
        }
        if let Some(sni) = self.sni.as_deref() {
            if scheme != "https" {
                return Err("TLS sni requires an https:// DERP URL".into());
            }
            let sni = sni.trim();
            if sni.is_empty()
                || sni.len() > 253
                || sni.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == ':')
            {
                return Err("invalid DERP TLS SNI hostname".into());
            }
        }
        if let Some(hh) = self.host_header.as_deref() {
            let hh = hh.trim();
            if hh.is_empty()
                || hh.len() > 255
                || hh.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/')
            {
                return Err("invalid DERP HTTP host_header".into());
            }
        }
        if let Some(cn) = self.cert_name.as_deref() {
            if scheme != "https" {
                return Err("TLS cert_name requires an https:// DERP URL".into());
            }
            let cn = cn.trim();
            if cn.is_empty()
                || cn.len() > 253
                || cn.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == ':')
            {
                return Err("invalid DERP TLS cert_name".into());
            }
        }
        let mut ipv4_none = false;
        if let Some(v4) = self.ipv4.as_deref() {
            let v4 = v4.trim();
            if v4.eq_ignore_ascii_case("none") {
                ipv4_none = true;
            } else if v4.parse::<std::net::Ipv4Addr>().is_err() {
                return Err("invalid DERP ipv4 override (expected IPv4 address or 'none')".into());
            }
        }
        let mut ipv6_none = false;
        if let Some(v6) = self.ipv6.as_deref() {
            let v6 = v6.trim().trim_matches(|c| c == '[' || c == ']');
            if v6.eq_ignore_ascii_case("none") {
                ipv6_none = true;
            } else if v6.parse::<std::net::Ipv6Addr>().is_err() {
                return Err("invalid DERP ipv6 override (expected IPv6 address or 'none')".into());
            }
        }
        if ipv4_none && ipv6_none {
            return Err("DERP server cannot disable both IPv4 and IPv6".into());
        }
        Ok(())
    }
}

/// Shared cap on configured DERP / IP-DERP servers across `omtc`, `omtn`, and `omts`.
pub const MAX_DERP_SERVERS: usize = 16;

/// Validate a DERP/IP-DERP server list against the shared cap and per-entry rules.
pub fn validate_derp_server_list(servers: &[DerpServerSpec]) -> Result<(), String> {
    if servers.len() > MAX_DERP_SERVERS {
        return Err(format!("too many DERP servers (max {MAX_DERP_SERVERS})"));
    }
    for server in servers {
        server.validate()?;
    }
    Ok(())
}

/// Tailscale / DERP relay endpoint attached to a `DirectDevice`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleEndpoint {
    /// Target `omtc`'s 32-byte Curve25519 DERP public key (`nodekey:<64-hex>`
    /// or base64).
    pub node_key: String,
    /// Ordered list of DERP / IP-DERP servers (tried in latency / failover order).
    pub derp_servers: Vec<DerpServerSpec>,
    /// Optional Tailscale IP (`100.x.y.z` or `fd7a:...`) or MagicDNS label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_ip: Option<String>,
}

impl TailscaleEndpoint {
    pub fn validate(&self) -> Result<(), String> {
        parse_derp_node_key(&self.node_key)?;
        if self.derp_servers.is_empty() {
            return Err("at least one DERP or IP-DERP server is required".into());
        }
        validate_derp_server_list(&self.derp_servers)?;
        Ok(())
    }

    pub fn node_key_bytes(&self) -> Result<[u8; 32], String> {
        parse_derp_node_key(&self.node_key)
    }

    pub fn canonical_node_key_hex(&self) -> String {
        match parse_derp_node_key(&self.node_key) {
            Ok(bytes) => {
                let mut hex = String::with_capacity(64);
                for b in bytes {
                    use std::fmt::Write as _;
                    let _ = write!(&mut hex, "{b:02x}");
                }
                hex
            }
            Err(_) => String::new(),
        }
    }
}

/// Parse a standard Tailscale ACL `derpMap` JSON (or a simple array of
/// `DerpServerSpec` / URLs) into validated `DerpServerSpec` entries.
///
/// Supports Tailscale's official IP-DERP conventions:
/// - `IPv4` / `IPv6` + `DERPPort` (default 443)
/// - `InsecureForTests: true` -> `ip_derp: true`
/// - `CertName: "sha256-raw:<64-hex>"` -> `ip_derp: true`, `cert_sha256: Some(...)`
/// - Bare IP `HostName` -> `ip_derp: true`
pub fn parse_tailscale_derp_map(raw: &str) -> Result<Vec<DerpServerSpec>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("DERP map input is empty".into());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid DERP map JSON: {e}"))?;
    if let Ok(specs) = serde_json::from_value::<Vec<DerpServerSpec>>(val.clone()) {
        if specs.is_empty() {
            return Err("DERP server list is empty".into());
        }
        validate_derp_server_list(&specs)?;
        return Ok(specs);
    }
    let regions = val
        .get("Regions")
        .or_else(|| val.get("regions"))
        .and_then(|v| v.as_object())
        .ok_or("expected Tailscale derpMap JSON with a 'Regions' object")?;
    let mut out = Vec::new();
    for (_rid, region) in regions {
        let region_name = region
            .get("RegionName")
            .or_else(|| region.get("RegionCode"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let Some(nodes) = region
            .get("Nodes")
            .or_else(|| region.get("nodes"))
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for node in nodes {
            if node
                .get("STUNOnly")
                .or_else(|| node.get("stunOnly"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                continue;
            }
            if node
                .get("DERPPort")
                .or_else(|| node.get("derpPort"))
                .and_then(|v| v.as_i64())
                .is_some_and(|p| p < 0)
            {
                continue;
            }
            let hostname = node
                .get("HostName")
                .or_else(|| node.get("hostName"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let ipv4_raw = node
                .get("IPv4")
                .or_else(|| node.get("ipv4"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let ipv6_raw = node
                .get("IPv6")
                .or_else(|| node.get("ipv6"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let ipv4_disabled = ipv4_raw.eq_ignore_ascii_case("none");
            let ipv6_disabled = ipv6_raw.eq_ignore_ascii_case("none");
            if ipv4_disabled && ipv6_disabled {
                continue;
            }
            let valid_ipv4 = if ipv4_disabled || ipv4_raw.is_empty() {
                None
            } else {
                ipv4_raw.parse::<std::net::Ipv4Addr>().ok()
            };
            let valid_ipv6 = if ipv6_disabled || ipv6_raw.is_empty() {
                None
            } else {
                ipv6_raw
                    .trim_matches(|c| c == '[' || c == ']')
                    .parse::<std::net::Ipv6Addr>()
                    .ok()
            };
            let port = node
                .get("DERPPort")
                .or_else(|| node.get("derpPort"))
                .and_then(|v| v.as_u64())
                .filter(|&p| p > 0 && p <= 65535)
                .unwrap_or(443) as u16;
            let stun_port = match node
                .get("STUNPort")
                .or_else(|| node.get("stunPort"))
                .and_then(|v| v.as_i64())
            {
                Some(p) if p < 0 => Some(0u16),
                Some(p) if p > 0 && p <= 65535 && p != 3478 => Some(p as u16),
                _ => None,
            };
            let insecure = node
                .get("InsecureForTests")
                .or_else(|| node.get("insecureForTests"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let cert_name = node
                .get("CertName")
                .or_else(|| node.get("certName"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let format_authority_host = |raw_host: &str| -> String {
                let bare = raw_host.trim_matches(|c| c == '[' || c == ']');
                if bare.parse::<std::net::Ipv6Addr>().is_ok() {
                    format!("[{bare}]")
                } else {
                    bare.to_string()
                }
            };

            let ipv4_override = if ipv4_disabled {
                Some("none".to_string())
            } else {
                valid_ipv4.map(|ip| ip.to_string())
            };
            let ipv6_override = if ipv6_disabled {
                Some("none".to_string())
            } else {
                valid_ipv6.map(|ip| ip.to_string())
            };

            let hostname_bare = hostname.trim_matches(|c| c == '[' || c == ']');
            let hostname_ip = hostname_bare.parse::<std::net::IpAddr>().ok();
            let hostname_usable = match hostname_ip {
                Some(std::net::IpAddr::V4(_)) => !ipv4_disabled,
                Some(std::net::IpAddr::V6(_)) => !ipv6_disabled,
                None => !hostname.is_empty(),
            };
            let primary_host = if hostname_usable {
                Some(format_authority_host(hostname))
            } else if let Some(ip4) = valid_ipv4 {
                Some(ip4.to_string())
            } else {
                valid_ipv6.map(|ip6| format!("[{ip6}]"))
            };
            let Some(primary_host) = primary_host else {
                continue;
            };

            let is_sha256_cert_name = cert_name.is_some_and(|cn| {
                cn.starts_with("sha256-raw:")
                    || cn.starts_with("SHA256-RAW:")
                    || cn.starts_with("SHA256:")
                    || cn.starts_with("sha256:")
                    || (cn.len() == 64 && cn.bytes().all(|b| b.is_ascii_hexdigit()))
            });
            let cert_sha256 = if is_sha256_cert_name {
                cert_name.map(str::to_string)
            } else {
                None
            };
            let dns_cert_name = cert_name.filter(|cn| {
                !is_sha256_cert_name && cn.parse::<std::net::IpAddr>().is_err()
            });
            let dns_hostname = (!hostname.is_empty() && hostname_ip.is_none()).then_some(hostname);

            // Preserve standard TLS verification unless InsecureForTests or a SHA-256 cert pin was explicitly specified.
            let ip_derp = insecure || cert_sha256.is_some();
            let node_name = node
                .get("Name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| region_name.clone());

            let primary_is_ip = primary_host
                .trim_matches(|c| c == '[' || c == ']')
                .parse::<std::net::IpAddr>()
                .is_ok();
            let url = if port == 443 {
                format!("https://{primary_host}")
            } else {
                format!("https://{primary_host}:{port}")
            };
            // Per Tailscale derpmap.go: TLS ClientHello SNI uses HostName (already in `url`
            // when HostName is DNS), while CertName overrides certificate name verification
            // independently without altering SNI.
            let sni = if primary_is_ip {
                dns_hostname.map(str::to_string)
            } else {
                None
            };
            let cert_name_field = dns_cert_name
                .filter(|cn| dns_hostname.is_none_or(|h| !h.eq_ignore_ascii_case(cn)))
                .map(str::to_string);
            let host_header = if primary_is_ip {
                dns_hostname.map(|h| {
                    if port == 443 {
                        h.to_string()
                    } else {
                        format!("{h}:{port}")
                    }
                })
            } else {
                None
            };
            let spec = DerpServerSpec {
                url,
                name: node_name,
                ip_derp,
                cert_sha256,
                sni,
                host_header,
                cert_name: cert_name_field,
                ipv4: ipv4_override,
                ipv6: ipv6_override,
                stun_port,
            };
            spec.validate()?;
            out.push(spec);
        }
    }
    if out.is_empty() {
        return Err("no valid DERP nodes found in derpMap JSON".into());
    }
    validate_derp_server_list(&out)?;
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectDevice {
    pub address: std::net::SocketAddr,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleEndpoint>,
}

impl DirectDevice {
    pub fn has_direct_address(&self) -> bool {
        let ip = self.address.ip().to_canonical();
        self.address.port() != 0 && !ip.is_unspecified() && !ip.is_multicast()
    }

    pub fn validate(&self) -> Result<(), String> {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
        let ip = self.address.ip().to_canonical();
        if let Some(ts) = &self.tailscale {
            ts.validate()?;
            // When Tailscale/DERP is configured, address may be 0.0.0.0:0 / [::]:0
            // (pure DERP/IP-DERP mode) OR a valid direct TCP endpoint (Happy Eyeballs).
            if self.address.port() != 0 && (ip.is_unspecified() || ip.is_multicast()) {
                return Err("invalid direct IP address".into());
            }
            if self.address.port() == 0 && !ip.is_unspecified() {
                return Err("enter a nonzero port for direct IP address".into());
            }
        } else if self.address.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
            return Err("enter a device IP address and nonzero port".into());
        }
        // Empty fingerprint is allowed: the client falls back to standard TOFU
        // confirmation against the live AUTH_REPLY identity on first connect.
        if self.fingerprint.is_empty() {
            return Ok(());
        }
        let digest = self.fingerprint.strip_prefix("SHA256:")
            .and_then(|value| STANDARD_NO_PAD.decode(value).ok())
            .filter(|bytes| bytes.len() == 32)
            .ok_or("invalid SHA256 device fingerprint (expected SHA256:... or leave empty for TOFU)")?;
        if format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)) != self.fingerprint {
            return Err("invalid device fingerprint".into());
        }
        Ok(())
    }

    pub fn ws_url(&self) -> String {
        if self.has_direct_address() {
            format!("ws://{}/ws/device", self.address)
        } else if let Some(ts) = &self.tailscale {
            format!("ws://derp.omt.invalid/{}/ws/device", ts.canonical_node_key_hex())
        } else {
            format!("ws://{}/ws/device", self.address)
        }
    }

    pub fn device_id(&self) -> String {
        if self.fingerprint.is_empty() {
            if !self.has_direct_address()
                && let Some(ts) = &self.tailscale
            {
                let hex = ts.canonical_node_key_hex();
                let short = &hex[..hex.len().min(16)];
                return format!("direct_ts_{short}");
            }
            let addr = self.address.to_string().replace([':', '.', '[', ']'], "_");
            return format!("direct_{addr}");
        }
        self.fingerprint.trim_start_matches("SHA256:").replace('+', "-").replace('/', "_")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountDirectDevice {
    pub id: String,
    pub name: String,
    pub direct_endpoint: DirectDevice,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacySessionMetadata {
    pub id: String,
    pub name: String,
    pub group_name: String,
    pub status: String,
    pub exit_code: i32,
    pub pending: bool,
    pub activity_completed_unread: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    #[serde(default)]
    pub user_id: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub registration_token_hash: String,
    #[serde(skip_serializing)]
    pub device_token_hash: String,
    pub registered_ip: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    #[serde(default)]
    pub client_version: String,
    #[serde(default)]
    pub client_os: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    #[serde(default)]
    pub user_id: String,
    pub device_id: String,
    pub action: String,
    pub source_ip: String,
    pub token_prefix: String,
    pub details: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalSession {
    pub id: String,
    #[serde(default)]
    pub user_id: String,
    pub device_id: String,
    pub name: String,
    pub group_name: String,
    pub cmd: String,
    pub args: String,
    pub cwd: String,
    pub env: String,
    pub pid: i32,
    pub status: String,
    pub exit_code: i32,
    #[serde(default)]
    pub activity_active: bool,
    #[serde(default)]
    pub activity_updated_at: Option<DateTime<Utc>>,
    /// The last activity transition acknowledged by the user. This is kept
    /// out of the public session JSON; HTTP handlers expose the derived
    /// `activity_completed_unread` flag instead.
    #[serde(default, skip_serializing)]
    pub activity_acknowledged_at: Option<DateTime<Utc>>,
    /// User-set to-do flag ("mark as pending" in omta's context menu).
    /// Independent of output activity: only the user's explicit toggle
    /// changes it, and it survives reads and completed-work acknowledgements.
    #[serde(default)]
    pub pending: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: i64,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(skip_serializing)]
    pub trust_token_hash: String,
    pub user_agent_summary: String,
    pub ip: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSession {
    pub setup_id: String,
    #[serde(default, skip_serializing)]
    pub setup_token_hash: String,
    #[serde(default, skip_serializing)]
    pub registration_token_hash: String,
    #[serde(default)]
    pub user_id: String,
    pub state: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub registered_at: Option<DateTime<Utc>>,
    pub online_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: String,
    #[serde(skip_serializing)]
    pub totp_secret_encrypted: String,
    pub totp_enabled: bool,
    pub status: String,
    #[serde(default, skip_serializing)]
    pub auth_version: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Per-user file-transfer relay policy override (see
    /// `omts::file_relay`): None/`global` follows the global default,
    /// `unlimited`/`custom`/`deny` override it. Column order matches the
    /// users SELECTs.
    #[serde(default)]
    pub file_relay_policy: Option<String>,
    /// Bytes/sec for the `custom` policy; 0 is never written (validated at
    /// the admin API).
    #[serde(default)]
    pub file_relay_bps: Option<u64>,
    /// Per-user P2P relay-fallback deny override (see `omts::p2p_policy`):
    /// false allows the relayed input fallback (subject to the global
    /// `p2p_relay_enabled` master switch), true denies it. Column order
    /// matches the users SELECTs.
    #[serde(default)]
    pub p2p_relay_deny: bool,
    /// Last completed login (password+TOTP / trusted-device / OAuth
    /// success). Drives the inactivity sweep (#28): a user whose
    /// COALESCE(last_login_at, created_at) is older than the disable
    /// threshold gets status='disabled_inactive'. NULL only for rows
    /// written by older omts binaries — always read through the
    /// COALESCE, never treat NULL as "active today".
    #[serde(default)]
    pub last_login_at: Option<DateTime<Utc>>,
    /// When the inactivity sweep moved this user to 'disabled_inactive'
    /// (NULL while active / after recovery). The delete sweep measures
    /// M days from here. Admin-forced 'disabled' never sets it.
    #[serde(default)]
    pub disabled_at: Option<DateTime<Utc>>,
    /// Whitelist for the inactivity sweep (#28): exempt users are never
    /// auto-disabled or auto-deleted (e.g. the public-us reviewer
    /// accounts). Admins are exempt by role regardless of this flag.
    #[serde(default)]
    pub inactivity_exempt: bool,
    /// One-shot recovery hint (JSON) parked for the next session to
    /// claim via GET /user/recovery-hint (#28): which devices were
    /// offline when the account was auto-disabled. Claim = read+clear.
    #[serde(default, skip_serializing)]
    pub pending_recovery_hint: Option<String>,
}

/// serde helper: a callback target is a list of candidate URIs, stored as a
/// JSON string-or-array — reading accepts the historical single string (→
/// one-element vec) and arrays; writing emits a single string for 0/1
/// candidates so existing single-callback rows stay byte-identical (an older
/// omts then reads them unchanged), and an array only when there really are
/// multiple candidates (an omts that old simply lacks the feature).
mod uri_list {
    use serde::{Deserializer, Serializer, de};

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct V;
        impl<'de> de::Visitor<'de> for V {
            type Value = Vec<String>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a callback URI string or array of strings")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(if v.is_empty() {
                    Vec::new()
                } else {
                    vec![v.to_string()]
                })
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(s) = seq.next_element::<String>()? {
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_any(V)
    }

    pub fn serialize<S>(v: &Vec<String>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match v.as_slice() {
            [] => serializer.serialize_str(""),
            [only] => serializer.serialize_str(only),
            many => serializer.collect_seq(many.iter()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthRedirectUris {
    #[serde(default, with = "uri_list")]
    pub browser: Vec<String>,
    #[serde(default, with = "uri_list")]
    pub desktop: Vec<String>,
    #[serde(default, with = "uri_list")]
    pub android: Vec<String>,
}

impl OAuthRedirectUris {
    /// First candidate for a target; an empty per-target list falls back to
    /// the browser list (desktop/android are normally copies of it).
    pub fn for_target(&self, target: &str) -> Option<&str> {
        let exact = match target {
            "browser" => &self.browser,
            "desktop" => &self.desktop,
            "android" => &self.android,
            _ => return None,
        };
        exact
            .first()
            .map(String::as_str)
            .or_else(|| self.browser.first().map(String::as_str))
    }

    /// All candidates for a target. Only `browser` carries multiple entries
    /// (registered callbacks); desktop/android are copies of the
    /// browser list kept for shape parity.
    pub fn all_for_target(&self, target: &str) -> &[String] {
        match target {
            "browser" => &self.browser,
            "desktop" => &self.desktop,
            "android" => &self.android,
            _ => &[],
        }
    }

    pub fn from_legacy(redirect_uri: &str) -> Self {
        Self {
            browser: vec![redirect_uri.to_string()],
            desktop: vec![redirect_uri.to_string()],
            android: vec![redirect_uri.to_string()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProvider {
    pub id: String,
    pub display_name: String,
    pub provider_type: String,
    pub app_id: String,
    #[serde(skip_serializing)]
    pub app_secret_encrypted: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub redirect_uris: OAuthRedirectUris,
    #[serde(default)]
    pub native_callback_supported: bool,
    #[serde(default)]
    pub native_callback_registered: bool,
    pub enabled: bool,
    #[serde(default)]
    pub config_json: String,
    /// Feishu-only ceremony: the admin confirmed the
    /// `contact:user.base:readonly` scope is enabled in the provider
    /// console. Required (server-enforced) before a feishu provider may be
    /// saved; the backend cannot verify the provider side itself.
    #[serde(default)]
    pub native_scope_confirmed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Public-safe version returned by GET /auth/providers
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProviderPublic {
    pub id: String,
    pub display_name: String,
    pub provider_type: String,
    #[serde(default)]
    pub native_callback_supported: bool,
    #[serde(default)]
    pub native_callback_registered: bool,
}

impl OAuthProvider {
    pub fn native_callback_enabled(&self) -> bool {
        self.native_callback_supported && self.native_callback_registered
    }

    /// Single (first) callback URL for a target — same shape as before the
    /// multi-candidate change, so existing call sites keep working.
    pub fn callback_url_for_target(&self, target: &str) -> Option<String> {
        match target {
            "browser" => self.redirect_uris.browser.first().cloned(),
            // System-browser flow (Google on mobile shells): the provider
            // consent page opens in the real browser, so the callback must
            // be a genuinely reachable https page — the registered browser
            // candidate, never a shell-only origin.
            "system-browser" => self.redirect_uris.browser.first().cloned(),
            // "ios" shares the android mechanics (same mobile crate, same
            // registered callback list; the shell intercepts the navigation
            // before it loads on both platforms).
            "desktop" | "android" | "ios" if self.native_callback_enabled() => Some(format!(
                "https://tauri.localhost/oauth-callback/{}",
                self.id
            )),
            "desktop" | "android" | "ios" => self.redirect_uris.browser.first().cloned(),
            _ => None,
        }
    }

    /// All candidate callback URLs for a target. `browser` may hold the main
    /// site and additional callbacks; the caller picks per request Origin.
    /// Native-enabled desktop/android have the single fixed tauri origin;
    /// otherwise they mirror the browser list (same fallback as the
    /// single-value variant).
    pub fn callback_urls_for_target(&self, target: &str) -> Vec<String> {
        match target {
            "browser" => self.redirect_uris.browser.clone(),
            "desktop" | "android" | "ios" if self.native_callback_enabled() => vec![format!(
                "https://tauri.localhost/oauth-callback/{}",
                self.id
            )],
            "desktop" => self.redirect_uris.desktop.clone(),
            // No dedicated iOS list: admins register one mobile callback set.
            "android" | "ios" => self.redirect_uris.android.clone(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserOAuthLink {
    pub id: String,
    pub user_id: String,
    pub provider_id: String,
    pub external_user_id: String,
    #[serde(default)]
    pub external_username: String,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_redirect_uris_select_exact_target_and_fall_back_to_browser() {
        let redirects = OAuthRedirectUris {
            browser: vec!["https://app.example/callback/browser".into()],
            desktop: vec!["https://app.example/callback/desktop".into()],
            android: Vec::new(),
        };
        assert_eq!(
            redirects.for_target("desktop"),
            Some("https://app.example/callback/desktop")
        );
        // android mirrors nothing of its own → falls back to the browser list
        assert_eq!(
            redirects.for_target("android"),
            Some("https://app.example/callback/browser")
        );
        assert_eq!(redirects.for_target("unknown"), None);
    }

    #[test]
    fn oauth_redirect_uris_serde_accepts_legacy_string_and_array() {
        let legacy: OAuthRedirectUris = serde_json::from_str(
            r#"{"browser":"https://a.example/cb","desktop":"https://a.example/cb"}"#,
        )
        .expect("legacy single-string JSON must parse");
        assert_eq!(legacy.browser, vec!["https://a.example/cb".to_string()]);
        assert_eq!(legacy.desktop, vec!["https://a.example/cb".to_string()]);
        assert!(legacy.android.is_empty());

        let multi: OAuthRedirectUris = serde_json::from_str(
            r#"{"browser":["https://a.example/cb","https://b.example/cb"],"desktop":"https://a.example/cb"}"#,
        )
        .expect("array JSON must parse");
        assert_eq!(
            multi.browser,
            vec![
                "https://a.example/cb".to_string(),
                "https://b.example/cb".to_string()
            ]
        );

        // null / empty-string / absent → empty vec
        let empty: OAuthRedirectUris = serde_json::from_str(r#"{"browser":"","desktop":null}"#)
            .expect("empty/null JSON must parse");
        assert!(empty.browser.is_empty() && empty.desktop.is_empty());
    }

    #[test]
    fn oauth_redirect_uris_serde_single_candidate_stays_legacy_shaped() {
        // Byte-compat with rows written by pre-multi-candidate omts: one
        // candidate serializes back to a plain string, so an older binary
        // reading a re-saved row sees exactly the old format.
        let single = OAuthRedirectUris::from_legacy("https://a.example/cb");
        let json = serde_json::to_string(&single).expect("serialize failed");
        assert_eq!(
            json,
            r#"{"browser":"https://a.example/cb","desktop":"https://a.example/cb","android":"https://a.example/cb"}"#
        );

        let multi = OAuthRedirectUris {
            browser: vec!["https://a.example/cb".into(), "https://b.example/cb".into()],
            ..single.clone()
        };
        let json = serde_json::to_string(&multi).expect("serialize failed");
        assert!(json.contains(r#""browser":["https://a.example/cb","https://b.example/cb"]"#));

        let none = OAuthRedirectUris::default();
        assert_eq!(
            serde_json::to_string(&none).expect("serialize failed"),
            r#"{"browser":"","desktop":"","android":""}"#
        );
    }

    #[test]
    fn oauth_provider_callback_urls_for_target_multi_and_native() {
        let provider = OAuthProvider {
            id: "feishu".into(),
            display_name: "Feishu".into(),
            provider_type: "feishu".into(),
            app_id: "app".into(),
            app_secret_encrypted: String::new(),
            redirect_uri: "https://a.example/cb".into(),
            redirect_uris: OAuthRedirectUris {
                browser: vec!["https://a.example/cb".into(), "https://b.example/cb".into()],
                desktop: vec!["https://a.example/cb".into()],
                android: vec!["https://a.example/cb".into()],
            },
            native_callback_supported: true,
            native_callback_registered: true,
            enabled: true,
            config_json: String::new(),
            native_scope_confirmed: false,
            created_at: now(),
            updated_at: now(),
        };
        assert_eq!(provider.callback_urls_for_target("browser").len(), 2);
        assert_eq!(
            provider.callback_url_for_target("browser"),
            Some("https://a.example/cb".into())
        );
        // native-enabled desktop/android use the fixed tauri origin
        assert_eq!(
            provider.callback_urls_for_target("desktop"),
            vec!["https://tauri.localhost/oauth-callback/feishu".to_string()]
        );
        let mut non_native = provider.clone();
        non_native.native_callback_registered = false;
        assert_eq!(
            non_native.callback_url_for_target("android"),
            Some("https://a.example/cb".into())
        );
        // non-native android mirrors its own (browser-copied) list
        assert_eq!(
            non_native.callback_urls_for_target("android"),
            vec!["https://a.example/cb".to_string()]
        );
    }
    use chrono::Utc;

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    // --- Device ---

    #[test]
    fn device_sensitive_fields_not_serialized() {
        let device = Device {
            id: "dev-1".into(),
            user_id: "user-1".into(),
            name: "my-machine".into(),
            registration_token_hash: "secret-reg-hash".into(),
            device_token_hash: "secret-device-hash".into(),
            registered_ip: "127.0.0.1".into(),
            status: "online".into(),
            created_at: now(),
            last_seen_at: now(),
            client_version: "3.3.2".into(),
            client_os: "linux".into(),
        };

        let json = serde_json::to_string(&device).expect("serialize Device failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse Device JSON failed");

        assert!(
            v.get("registration_token_hash").is_none(),
            "registration_token_hash must not be serialized"
        );
        assert!(
            v.get("device_token_hash").is_none(),
            "device_token_hash must not be serialized"
        );
        assert_eq!(v["id"], "dev-1");
        assert_eq!(v["name"], "my-machine");
        assert_eq!(v["status"], "online");
    }

    #[test]
    fn device_serialize_public_fields_present() {
        let device = Device {
            id: "dev-2".into(),
            user_id: "user-2".into(),
            name: "laptop".into(),
            registration_token_hash: "hash1".into(),
            device_token_hash: "hash2".into(),
            registered_ip: "192.168.1.1".into(),
            status: "offline".into(),
            created_at: now(),
            last_seen_at: now(),
            client_version: "3.3.1".into(),
            client_os: "windows".into(),
        };

        let json = serde_json::to_string(&device).expect("serialize failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        // Public fields must be present
        assert_eq!(v["id"], "dev-2");
        assert_eq!(v["user_id"], "user-2");
        assert_eq!(v["name"], "laptop");
        assert_eq!(v["registered_ip"], "192.168.1.1");
        assert_eq!(v["status"], "offline");
        assert_eq!(v["client_version"], "3.3.1");
    }

    #[test]
    fn setup_session_sensitive_fields_not_serialized() {
        let session = SetupSession {
            setup_id: "setup-1".into(),
            setup_token_hash: "secret-setup-hash".into(),
            registration_token_hash: "secret-registration-hash".into(),
            user_id: "user-1".into(),
            state: "registered".into(),
            device_id: "device-1".into(),
            device_name: "Office NUC".into(),
            expires_at: now(),
            consumed_at: Some(now()),
            registered_at: Some(now()),
            online_at: None,
            created_at: now(),
        };

        let json = serde_json::to_string(&session).expect("serialize SetupSession failed");
        let v: serde_json::Value =
            serde_json::from_str(&json).expect("parse SetupSession JSON failed");

        assert!(
            v.get("setup_token_hash").is_none(),
            "setup_token_hash must not be serialized"
        );
        assert!(
            v.get("registration_token_hash").is_none(),
            "registration_token_hash must not be serialized"
        );
        assert_eq!(v["setup_id"], "setup-1");
        assert_eq!(v["state"], "registered");
        assert_eq!(v["device_id"], "device-1");

        let round_tripped: SetupSession =
            serde_json::from_value(v).expect("deserialize SetupSession without sensitive fields");
        assert_eq!(
            round_tripped.setup_token_hash, "",
            "setup_token_hash should default when omitted from serialized output"
        );
        assert_eq!(
            round_tripped.registration_token_hash, "",
            "registration_token_hash should default when omitted from serialized output"
        );
    }

    // --- User ---

    #[test]
    fn user_sensitive_fields_not_serialized() {
        let user = User {
            id: "u-1".into(),
            username: "alice".into(),
            display_name: "Alice".into(),
            email: "alice@example.com".into(),
            password_hash: "bcrypt-secret".into(),
            role: "admin".into(),
            totp_secret_encrypted: "encrypted-totp".into(),
            totp_enabled: true,
            status: "active".into(),
            auth_version: 0,
            created_at: now(),
            updated_at: now(),
            file_relay_policy: None,
            file_relay_bps: None,
            p2p_relay_deny: false,
            last_login_at: None,
            disabled_at: None,
            inactivity_exempt: false,
            pending_recovery_hint: None,
        };

        let json = serde_json::to_string(&user).expect("serialize User failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse User JSON failed");

        assert!(
            v.get("password_hash").is_none(),
            "password_hash must not be serialized"
        );
        assert!(
            v.get("totp_secret_encrypted").is_none(),
            "totp_secret_encrypted must not be serialized"
        );
        assert!(
            v.get("auth_version").is_none(),
            "auth_version must not be serialized"
        );
        assert_eq!(v["username"], "alice");
        assert_eq!(v["role"], "admin");
        assert_eq!(v["totp_enabled"], true);
    }

    #[test]
    fn user_serialize_public_fields_present() {
        let user = User {
            id: "u-2".into(),
            username: "bob".into(),
            display_name: "Bob".into(),
            email: "bob@example.com".into(),
            password_hash: "secret-hash".into(),
            role: "user".into(),
            totp_secret_encrypted: "totp-enc".into(),
            totp_enabled: false,
            status: "active".into(),
            auth_version: 0,
            created_at: now(),
            updated_at: now(),
            file_relay_policy: Some("custom".into()),
            file_relay_bps: Some(1024),
            p2p_relay_deny: false,
            last_login_at: None,
            disabled_at: None,
            inactivity_exempt: false,
            pending_recovery_hint: None,
        };

        let json = serde_json::to_string(&user).expect("serialize failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        // Public fields must be present
        assert_eq!(v["id"], "u-2");
        assert_eq!(v["username"], "bob");
        assert_eq!(v["display_name"], "Bob");
        assert_eq!(v["email"], "bob@example.com");
        assert_eq!(v["role"], "user");
        assert_eq!(v["totp_enabled"], false);
        assert_eq!(v["file_relay_policy"], "custom");
        assert_eq!(v["file_relay_bps"], 1024);
        assert_eq!(v["status"], "active");
    }

    // --- TerminalSession ---

    #[test]
    fn terminal_session_json_roundtrip() {
        let original = TerminalSession {
            id: "sess-1".into(),
            user_id: "u-1".into(),
            device_id: "dev-1".into(),
            name: "bash".into(),
            group_name: "work".into(),
            cmd: "/bin/bash".into(),
            args: "-l".into(),
            cwd: "/home/user".into(),
            env: r#"{"TERM":"xterm"}"#.into(),
            pid: 1234,
            status: "running".into(),
            exit_code: 0,
            activity_active: false,
            activity_updated_at: None,
            activity_acknowledged_at: None,
            pending: true,
            created_at: now(),
            updated_at: now(),
        };

        let json = serde_json::to_string(&original).expect("serialize failed");
        let decoded: TerminalSession = serde_json::from_str(&json).expect("deserialize failed");

        assert_eq!(decoded.id, original.id);
        assert_eq!(decoded.device_id, original.device_id);
        assert_eq!(decoded.name, original.name);
        assert_eq!(decoded.cmd, original.cmd);
        assert_eq!(decoded.pid, original.pid);
        assert_eq!(decoded.status, original.status);
        assert_eq!(decoded.exit_code, original.exit_code);
        assert!(decoded.pending);
    }

    // --- OAuthProvider ---

    #[test]
    fn oauth_provider_sensitive_field_not_serialized() {
        let provider = OAuthProvider {
            id: "prov-1".into(),
            display_name: "Feishu".into(),
            provider_type: "feishu".into(),
            app_id: "app-123".into(),
            app_secret_encrypted: "secret-enc".into(),
            redirect_uri: "https://example.com/callback".into(),
            redirect_uris: OAuthRedirectUris::from_legacy("https://example.com/callback"),
            native_callback_supported: false,
            native_callback_registered: false,
            enabled: true,
            config_json: "{}".into(),
            native_scope_confirmed: false,
            created_at: now(),
            updated_at: now(),
        };

        let json = serde_json::to_string(&provider).expect("serialize OAuthProvider failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        assert!(
            v.get("app_secret_encrypted").is_none(),
            "app_secret_encrypted must not be serialized"
        );
        assert_eq!(v["provider_type"], "feishu");
        assert_eq!(v["enabled"], true);
    }

    #[test]
    fn oauth_provider_uses_shared_callback_until_native_callback_is_registered() {
        let mut provider = OAuthProvider {
            id: "github-main".into(),
            display_name: "GitHub".into(),
            provider_type: "github".into(),
            app_id: "app-123".into(),
            app_secret_encrypted: "secret-enc".into(),
            redirect_uri: "https://static.example/callback/github-main".into(),
            redirect_uris: OAuthRedirectUris::from_legacy(
                "https://static.example/callback/github-main",
            ),
            native_callback_supported: true,
            native_callback_registered: false,
            enabled: true,
            config_json: "{}".into(),
            native_scope_confirmed: false,
            created_at: now(),
            updated_at: now(),
        };

        assert_eq!(
            provider.callback_url_for_target("desktop").as_deref(),
            Some("https://static.example/callback/github-main")
        );
        assert_eq!(
            provider.callback_url_for_target("android").as_deref(),
            Some("https://static.example/callback/github-main")
        );

        provider.native_callback_registered = true;
        assert_eq!(
            provider.callback_url_for_target("desktop").as_deref(),
            Some("https://tauri.localhost/oauth-callback/github-main")
        );
        assert_eq!(
            provider.callback_url_for_target("android").as_deref(),
            Some("https://tauri.localhost/oauth-callback/github-main")
        );
    }

    // --- OAuthProviderPublic ---

    #[test]
    fn oauth_provider_public_json_roundtrip() {
        let original = OAuthProviderPublic {
            id: "prov-2".into(),
            display_name: "GitHub".into(),
            provider_type: "github".into(),
            native_callback_supported: false,
            native_callback_registered: false,
        };

        let json = serde_json::to_string(&original).expect("serialize failed");
        let decoded: OAuthProviderPublic = serde_json::from_str(&json).expect("deserialize failed");

        assert_eq!(decoded.id, original.id);
        assert_eq!(decoded.display_name, original.display_name);
        assert_eq!(decoded.provider_type, original.provider_type);
        assert!(!decoded.native_callback_supported);
        assert!(!decoded.native_callback_registered);
    }

    // --- TrustedDevice ---

    #[test]
    fn trusted_device_sensitive_field_not_serialized() {
        let td = TrustedDevice {
            id: 42,
            user_id: "u-1".into(),
            display_name: "Office browser".into(),
            trust_token_hash: "secret-trust-hash".into(),
            user_agent_summary: "Chrome/120 on macOS".into(),
            ip: "10.0.0.1".into(),
            expires_at: now(),
            created_at: now(),
            last_used_at: now(),
        };

        let json = serde_json::to_string(&td).expect("serialize TrustedDevice failed");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse failed");

        assert!(
            v.get("trust_token_hash").is_none(),
            "trust_token_hash must not be serialized"
        );
        assert_eq!(v["id"], 42);
        assert_eq!(v["display_name"], "Office browser");
        assert_eq!(v["user_agent_summary"], "Chrome/120 on macOS");
    }

    // --- ConfigEntry ---

    #[test]
    fn config_entry_json_roundtrip() {
        let original = ConfigEntry {
            key: "feishu_webhook_url".into(),
            value: "https://open.feishu.cn/open-apis/bot/v2/hook/xxx".into(),
            updated_at: now(),
        };

        let json = serde_json::to_string(&original).expect("serialize failed");
        let decoded: ConfigEntry = serde_json::from_str(&json).expect("deserialize failed");

        assert_eq!(decoded.key, original.key);
        assert_eq!(decoded.value, original.value);
    }

    // --- AuditEntry ---

    #[test]
    fn audit_entry_json_roundtrip() {
        let original = AuditEntry {
            id: 100,
            user_id: "u-1".into(),
            device_id: "dev-1".into(),
            action: "login".into(),
            source_ip: "1.2.3.4".into(),
            token_prefix: "abc12".into(),
            details: r#"{"method":"totp"}"#.into(),
            created_at: now(),
        };

        let json = serde_json::to_string(&original).expect("serialize failed");
        let decoded: AuditEntry = serde_json::from_str(&json).expect("deserialize failed");

        assert_eq!(decoded.id, original.id);
        assert_eq!(decoded.action, original.action);
        assert_eq!(decoded.source_ip, original.source_ip);
        assert_eq!(decoded.details, original.details);
    }

    #[test]
    fn direct_device_allows_empty_tofu_fingerprint_and_validates_pinned() {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
        let tofu = DirectDevice {
            address: "192.168.1.10:42042".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: None,
        };
        assert!(tofu.validate().is_ok());
        assert_eq!(tofu.device_id(), "direct_192_168_1_10_42042");

        let pinned = DirectDevice {
            address: "192.168.1.10:42042".parse().unwrap(),
            fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode([7u8; 32])),
            tailscale: None,
        };
        assert!(pinned.validate().is_ok());
        assert!(!pinned.device_id().starts_with("direct_"));

        let bad = DirectDevice {
            address: "192.168.1.10:42042".parse().unwrap(),
            fingerprint: "not-a-fingerprint".to_string(),
            tailscale: None,
        };
        assert!(bad.validate().is_err());

        // Pure IP-DERP Tailscale direct device (no direct IP:port required, no formal HTTPS cert).
        let derp_only = DirectDevice {
            address: "0.0.0.0:0".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: Some(TailscaleEndpoint {
                node_key: format_derp_node_key(&[0xab; 32]),
                derp_servers: vec![DerpServerSpec {
                    url: "https://1.2.3.4:12345".into(),
                    name: Some("cn-ip-derp".into()),
                    ip_derp: true,
                    cert_sha256: None,
                    sni: None,
                    host_header: None,
                    cert_name: None,
                    ipv4: None,
                    ipv6: None,
                    stun_port: None,
                }],
                tailscale_ip: Some("100.100.1.9".into()),
            }),
        };
        assert!(derp_only.validate().is_ok());
        assert!(!derp_only.has_direct_address());
        assert!(derp_only.ws_url().starts_with("ws://derp.omt.invalid/"));
        assert!(derp_only.device_id().starts_with("direct_ts_"));
    }

    #[test]
    fn parses_tailscale_derp_map_json_including_ip_derp_cert_name() {
        let map = r#"{
            "Regions": {
                "900": {
                    "RegionID": 900,
                    "RegionCode": "shanghai",
                    "RegionName": "Aliyun SH",
                    "Nodes": [{
                        "Name": "900a",
                        "HostName": "derp-sh.internal",
                        "IPv4": "47.100.1.2",
                        "DERPPort": 12345,
                        "InsecureForTests": true,
                        "CertName": "sha256-raw:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    }]
                }
            }
        }"#;
        let specs = parse_tailscale_derp_map(map).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].url, "https://derp-sh.internal:12345");
        assert_eq!(specs[0].ipv4.as_deref(), Some("47.100.1.2"));
        assert_eq!(specs[0].ipv6, None);
        assert!(specs[0].ip_derp);
        assert_eq!(
            specs[0].cert_sha256.as_deref(),
            Some("sha256-raw:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(specs[0].sni, None);
        assert_eq!(specs[0].cert_name, None);
    }

    #[test]
    fn parses_dual_stack_cert_name_and_address_family_controls_into_single_node() {
        let map = r#"{
            "Regions": {
                "1": {
                    "RegionName": "DualStack",
                    "Nodes": [
                        {
                            "Name": "1a",
                            "HostName": "edge.example.com",
                            "CertName": "derp.internal.example.com",
                            "IPv4": "198.51.100.10",
                            "IPv6": "2001:db8::10",
                            "DERPPort": 443
                        },
                        {
                            "Name": "1b",
                            "HostName": "v6only.example.com",
                            "IPv4": "none",
                            "IPv6": ""
                        },
                        {
                            "Name": "1c",
                            "HostName": "mixed.example.com",
                            "IPv4": "198.51.100.11"
                        }
                    ]
                }
            }
        }"#;
        let specs = parse_tailscale_derp_map(map).unwrap();
        assert_eq!(specs.len(), 3);

        // Dual-stack node stays a SINGLE DerpServerSpec so omtc never opens two connections with the same node_key.
        assert_eq!(specs[0].url, "https://edge.example.com");
        assert_eq!(specs[0].ipv4.as_deref(), Some("198.51.100.10"));
        assert_eq!(specs[0].ipv6.as_deref(), Some("2001:db8::10"));
        assert_eq!(specs[0].sni, None);
        assert_eq!(specs[0].cert_name.as_deref(), Some("derp.internal.example.com"));
        assert!(!specs[0].ip_derp);

        // IPv4: "none" + empty IPv6 preserves IPv4 disablement while keeping DNS AAAA fallback.
        assert_eq!(specs[1].url, "https://v6only.example.com");
        assert_eq!(specs[1].ipv4.as_deref(), Some("none"));
        assert_eq!(specs[1].ipv6, None);

        // Fixed IPv4 + empty IPv6 retains HostName in url so DNS AAAA fallback still runs.
        assert_eq!(specs[2].url, "https://mixed.example.com");
        assert_eq!(specs[2].ipv4.as_deref(), Some("198.51.100.11"));
        assert_eq!(specs[2].ipv6, None);
    }

    #[test]
    fn parses_derp_map_stun_port_variants() {
        // Per Tailscale derpmap.go: STUNPort < 0 disables STUN (mapped to Some(0)),
        // 0 or omitted or 3478 means default 3478 (None), other 1..=65535 is explicit.
        let map = r#"{
            "Regions": {
                "900": {
                    "RegionName": "StunCheck",
                    "Nodes": [
                        { "Name": "a", "HostName": "a.example.com", "STUNPort": 3479 },
                        { "Name": "b", "HostName": "b.example.com", "STUNPort": -1 },
                        { "Name": "c", "HostName": "c.example.com", "STUNPort": 0 },
                        { "Name": "d", "HostName": "d.example.com" }
                    ]
                }
            }
        }"#;
        let specs = parse_tailscale_derp_map(map).unwrap();
        assert_eq!(specs[0].stun_port, Some(3479));
        assert_eq!(specs[1].stun_port, Some(0));
        assert_eq!(specs[2].stun_port, None);
        assert_eq!(specs[3].stun_port, None);
    }

    #[test]
    fn txt_discovery_derp_spec_validates_domains_and_rejects_bad_inputs() {
        let valid = DerpServerSpec {
            url: DEFAULT_PUBLIC_DERP_TXT.into(),
            name: None,
            ip_derp: false,
            cert_sha256: None,
            sni: None,
            host_header: None,
            cert_name: None,
            ipv4: None,
            ipv6: None,
            stun_port: None,
        };
        assert!(valid.is_txt_discovery());
        assert_eq!(valid.txt_discovery_domain(), Some("stun.ohmyterm.com"));
        assert!(valid.validate().is_ok());

        for bad in [
            "txt://localhost",
            "txt://1.2.3.4",
            "txt://stun.ohmyterm.com/path",
            "txt://stun.ohmyterm.com:53",
            "txt://bad_host.example.com",
        ] {
            let mut s = valid.clone();
            s.url = bad.into();
            assert!(s.validate().is_err(), "{bad} must be rejected");
        }
        let mut with_sni = valid.clone();
        with_sni.sni = Some("other.example.com".into());
        assert!(with_sni.validate().is_err());
    }
}

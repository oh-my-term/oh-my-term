use omt_common::models::{AccountDirectDevice, DirectDevice};

pub(crate) fn format_endpoint_display(endpoint: &DirectDevice, zh: bool) -> String {
    let mut addr_parts = Vec::new();
    if endpoint.has_direct_address() {
        addr_parts.push(endpoint.address.to_string());
    }
    if let Some(ts) = &endpoint.tailscale {
        if let Some(ip) = &ts.tailscale_ip {
            addr_parts.push(format!("Tailscale IP: {ip}"));
        }
        let relays: Vec<String> = ts
            .derp_servers
            .iter()
            .map(|s| {
                let tls = if s.txt_discovery_domain().is_some() {
                    "DNS TXT"
                } else if s.url.starts_with("http://") {
                    if zh { "明文 HTTP" } else { "plaintext HTTP" }
                } else if s.cert_sha256.is_some() {
                    if zh { "IP-DERP 证书固定" } else { "IP-DERP cert-pinned" }
                } else if s.ip_derp {
                    if zh { "IP-DERP 无证书校验" } else { "IP-DERP unverified TLS" }
                } else if zh {
                    "HTTPS CA 校验"
                } else {
                    "HTTPS CA"
                };
                let mut display = format!("{} ({tls})", s.url);
                if let Some(port) = s.stun_port {
                    display.push_str(&format!(" STUN={port}"));
                }
                for (key, val) in [
                    ("pin", &s.cert_sha256), ("SNI", &s.sni), ("Host", &s.host_header),
                    ("cert", &s.cert_name), ("IPv4", &s.ipv4), ("IPv6", &s.ipv6),
                ] {
                    if let Some(value) = val {
                        display.push_str(&format!(" {key}={value}"));
                    }
                }
                display
            })
            .collect();
        addr_parts.push(format!("DERP [{}]: {}", ts.node_key, relays.join(", ")));
    }
    addr_parts.join(" + ")
}

pub async fn fetch_account_direct_endpoint(
    server_url: &str,
    token: &str,
    id: &str,
    proxy: &omta_updater::http::EgressProxy,
) -> Result<DirectDevice, String> {
    if id.len() != 34
        || !id
            .strip_prefix("d_")
            .is_some_and(|suffix| suffix.bytes().all(|b| b.is_ascii_hexdigit()))
        || token.is_empty()
        || token.len() > 8192
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("invalid account direct device request".into());
    }
    let client = crate::omtn_workspace::account_client(proxy)?;
    let url = format!(
        "{}/api/v1/devices/direct/{id}",
        server_url.trim_end_matches('/')
    );
    let mut response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(5))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if !response.status().is_success() {
        return Err("direct device is not in this account".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error.without_url().to_string())?
    {
        if bytes.len() + chunk.len() > 16384 {
            return Err("invalid account device response".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let entry: AccountDirectDevice = serde_json::from_slice(&bytes)
        .map_err(|_| "invalid account device response".to_string())?;
    if entry.id != id {
        return Err("account returned the wrong direct device".into());
    }
    entry.direct_endpoint.validate()?;
    Ok(entry.direct_endpoint)
}

/// Probe `host` across `DEFAULT_DIRECT_PORT..=DEFAULT_DIRECT_PORT_MAX` (`4222..=4242`)
/// to locate an active `omtc --direct` listener (`/ws/device` RFC6455 upgrade `101`).
/// Checks `DEFAULT_DIRECT_PORT` first (fast path), then probes the remaining range
/// concurrently and picks the lowest responding port.
pub async fn probe_direct_device_port(host: &str) -> Result<Option<std::net::SocketAddr>, String> {
    use omt_common::models::{DEFAULT_DIRECT_PORT, DEFAULT_DIRECT_PORT_MAX};
    use std::net::{IpAddr, SocketAddr};
    use std::time::Duration;

    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean.is_empty() || clean.len() > 255 || clean.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid direct device host".into());
    }
    let ip: IpAddr = if let Ok(parsed) = clean.parse::<IpAddr>() {
        parsed
    } else {
        let mut resolved = tokio::net::lookup_host((clean, DEFAULT_DIRECT_PORT))
            .await
            .map_err(|e| format!("cannot resolve host {clean}: {e}"))?;
        let mut first_v6 = None;
        let mut chosen = None;
        for addr in resolved.by_ref() {
            match addr.ip() {
                IpAddr::V4(v4) => {
                    chosen = Some(IpAddr::V4(v4));
                    break;
                }
                IpAddr::V6(v6) => {
                    if first_v6.is_none() {
                        first_v6 = Some(IpAddr::V6(v6));
                    }
                }
            }
        }
        chosen
            .or(first_v6)
            .ok_or_else(|| format!("host {clean} resolved to no IP address"))?
    };

    if probe_single_ws_device(SocketAddr::new(ip, DEFAULT_DIRECT_PORT), Duration::from_millis(500)).await {
        return Ok(Some(SocketAddr::new(ip, DEFAULT_DIRECT_PORT)));
    }

    let mut set = tokio::task::JoinSet::new();
    for port in (DEFAULT_DIRECT_PORT + 1)..=DEFAULT_DIRECT_PORT_MAX {
        let addr = SocketAddr::new(ip, port);
        set.spawn(async move {
            if probe_single_ws_device(addr, Duration::from_millis(1200)).await {
                Some(addr)
            } else {
                None
            }
        });
    }
    let mut best: Option<SocketAddr> = None;
    while let Some(res) = set.join_next().await {
        if let Ok(Some(addr)) = res {
            if best.is_none_or(|cur| addr.port() < cur.port()) {
                best = Some(addr);
            }
        }
    }
    Ok(best)
}

async fn probe_single_ws_device(addr: std::net::SocketAddr, timeout: std::time::Duration) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let res = tokio::time::timeout(timeout, async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.ok()?;
        let req = format!(
            "GET /ws/device HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).await.ok()?;
        let head = std::str::from_utf8(&buf[..n]).ok()?;
        let first_line = head.lines().next()?;
        let is_101 = first_line.starts_with("HTTP/1.1 101 ") || first_line.starts_with("HTTP/1.0 101 ");
        let has_accept = head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        Some(is_101 && has_accept)
    })
    .await;
    matches!(res, Ok(Some(true)))
}

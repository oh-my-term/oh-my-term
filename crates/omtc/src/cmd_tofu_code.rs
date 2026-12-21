use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::cli_util::require_arg;

// ---------------------------------------------------------------------------
// tofu (read-only connection addresses + TOFU fingerprint; safe while running)
// ---------------------------------------------------------------------------

pub(crate) fn connectable_direct_addresses_with_extra(
    listen: Option<SocketAddr>,
    discovery: &omt_p2p::net_probe::HostDiscovery,
    extra_ips: &[IpAddr],
) -> Vec<SocketAddr> {
    let Some(bound) = listen else {
        return Vec::new();
    };
    if !bound.ip().is_unspecified() {
        return vec![bound];
    }
    let port = bound.port();
    let mut out = Vec::new();
    // Surface Tailscale interface IPv4s alongside LAN IPv4s.
    for ip in extra_ips {
        if let IpAddr::V4(v4) = ip {
            let candidate = SocketAddr::new(IpAddr::V4(*v4), port);
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    for ip in &discovery.host_v4 {
        let candidate = SocketAddr::new(IpAddr::V4(*ip), port);
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    if bound.is_ipv6() {
        for ip in extra_ips {
            if let IpAddr::V6(v6) = ip {
                let candidate = SocketAddr::new(IpAddr::V6(*v6), port);
                if !out.contains(&candidate) {
                    out.push(candidate);
                }
            }
        }
        for ip in &discovery.host_v6 {
            let candidate = SocketAddr::new(IpAddr::V6(*ip), port);
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    let loopback_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    if !out.contains(&loopback_v4) {
        out.push(loopback_v4);
    }
    out
}

#[cfg(test)]
pub(crate) fn connectable_direct_addresses(
    listen: Option<SocketAddr>,
    discovery: &omt_p2p::net_probe::HostDiscovery,
) -> Vec<SocketAddr> {
    connectable_direct_addresses_with_extra(listen, discovery, &[])
}

pub(crate) fn format_direct_yaml_with_tailscale(
    name: &str,
    addrs: &[SocketAddr],
    commit_hex: &str,
    sha256_fp: &str,
    tailscale: Option<&omt_common::models::TailscaleEndpoint>,
) -> String {
    let safe_name = name.replace(['\r', '\n'], " ").trim().to_string();
    let mut out = String::new();
    out.push_str("omt_direct:\n");
    out.push_str(&format!("  name: {safe_name}\n"));
    if addrs.is_empty() {
        out.push_str("  addresses: []\n");
    } else {
        out.push_str("  addresses:\n");
        for addr in addrs {
            if addr.is_ipv6() {
                out.push_str(&format!("    - \"{addr}\"\n"));
            } else {
                out.push_str(&format!("    - {addr}\n"));
            }
        }
    }
    out.push_str(&format!("  tofu_fingerprint: {commit_hex}\n"));
    out.push_str(&format!("  identity_sha256: {sha256_fp}\n"));
    if let Some(ts) = tailscale
        && !ts.derp_servers.is_empty()
    {
        out.push_str("  tailscale_derp:\n");
        out.push_str(&format!("    node_key: {}\n", ts.node_key));
        if let Some(ref ts_ip) = ts.tailscale_ip {
            out.push_str(&format!("    tailscale_ip: {ts_ip}\n"));
        }
        out.push_str("    servers:\n");
        for srv in &ts.derp_servers {
            out.push_str(&format!("      - url: {}\n", srv.url));
            if let Some(ref sname) = srv.name {
                let clean = sname.replace(['\r', '\n'], " ");
                out.push_str(&format!("        name: {clean}\n"));
            }
            if srv.ip_derp {
                out.push_str("        ip_derp: true\n");
            }
            if let Some(ref pin) = srv.cert_sha256 {
                out.push_str(&format!("        cert_sha256: {pin}\n"));
            }
            if let Some(ref sni) = srv.sni {
                out.push_str(&format!("        sni: {sni}\n"));
            }
            if let Some(ref hh) = srv.host_header {
                out.push_str(&format!("        host_header: {hh}\n"));
            }
            if let Some(ref cn) = srv.cert_name {
                out.push_str(&format!("        cert_name: {cn}\n"));
            }
            if let Some(ref v4) = srv.ipv4 {
                out.push_str(&format!("        ipv4: {v4}\n"));
            }
            if let Some(ref v6) = srv.ipv6 {
                out.push_str(&format!("        ipv6: {v6}\n"));
            }
            if let Some(sp) = srv.stun_port {
                out.push_str(&format!("        stun_port: {sp}\n"));
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn format_direct_yaml(
    name: &str,
    addrs: &[SocketAddr],
    commit_hex: &str,
    sha256_fp: &str,
) -> String {
    format_direct_yaml_with_tailscale(name, addrs, commit_hex, sha256_fp, None)
}

pub(crate) async fn build_direct_yaml(identity_path: Option<&std::path::Path>) -> Result<(Option<SocketAddr>, Vec<SocketAddr>, String, String, String), String> {
    use omtc_lib::bootstrap_commit::{bootstrap_commit_path_for, load_or_create_bootstrap_commit};

    let identity_key = omtc_lib::identity::load_or_init_runtime_identity(identity_path)
        .map_err(|e| format!("cannot read omtc identity key: {e}"))?;
    let pubkey = omtc_lib::identity::public_key(&identity_key)
        .map_err(|e| format!("cannot validate device identity key: {e}"))?;
    let commit_path = bootstrap_commit_path_for(pubkey.algorithm());
    let commit = load_or_create_bootstrap_commit(&commit_path, &pubkey.to_bytes(), false)
        .map_err(|e| format!("cannot load TOFU Bootstrap Commit: {e}"))?;
    let commit_hex = hex::encode(commit);
    let sha256_fp = omtc_lib::identity::sha256_fingerprint(&identity_key);

    let listen = crate::runtime::read_active_direct_listen();
    let discovery = omt_p2p::net_probe::discover_hosts().await;
    let ts_ips = omt_p2p::tailscale::local_tailscale_ips();
    let addrs = connectable_direct_addresses_with_extra(listen, &discovery, &ts_ips);
    let (name, _) = crate::device_catalog::read_device_name();

    let cfg = omtc_lib::config::ClientConfig::load_or_absent(
        &omtc_lib::config::ClientConfig::default_config_path(),
    )
    .unwrap_or_default();
    let mut derp_servers = cfg.parsed_tailscale_derp_servers().unwrap_or_default();
    if derp_servers.is_empty()
        && !cfg.server_url_cache.trim().is_empty()
        && !cfg.device_token.trim().is_empty()
    {
        let api = omtc_lib::api::ApiClient::new(&cfg.server_url_cache, &cfg.device_token);
        if let Ok(Ok((discovered, _))) =
            tokio::time::timeout(std::time::Duration::from_secs(3), api.get_derp_config()).await
        {
            derp_servers = discovered;
        }
    }
    if derp_servers.is_empty() && !cfg.tailscale_derp_explicitly_disabled() {
        derp_servers.push(omt_common::models::DerpServerSpec::default_public());
    }
    let tailscale_ep = if !derp_servers.is_empty() {
        crate::derp_config::load_or_create_derp_keypair()
            .ok()
            .map(|kp| omt_common::models::TailscaleEndpoint {
                node_key: kp.node_key_string(),
                derp_servers,
                tailscale_ip: ts_ips.first().map(|ip| ip.to_string()),
            })
    } else {
        None
    };

    let yaml = format_direct_yaml_with_tailscale(
        &name,
        &addrs,
        &commit_hex,
        &sha256_fp,
        tailscale_ep.as_ref(),
    );
    Ok((listen, addrs, commit_hex, sha256_fp, yaml))
}

pub(crate) async fn cmd_tofu(args: &[String]) {
    let mut identity_path: Option<std::path::PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--identity" if i + 1 < args.len() => {
                identity_path = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--identity" => {
                eprintln!("omtc tofu: --identity requires a private-key path");
                std::process::exit(2);
            }
            _ => i += 1,
        }
    }

    let (listen, _addrs, _commit_hex, _sha256_fp, yaml) = match build_direct_yaml(identity_path.as_deref()).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    if let Some(bound) = listen {
        println!("# listening on {bound} — paste this YAML into omta (+ Device -> Direct):");
    } else {
        println!("# direct mode is not listening (start with `omtc start --direct`):");
    }
    print!("{yaml}");
}

// ---------------------------------------------------------------------------
// tofu-code (dev/debug dry-run — not the production rotation path)
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_tofu_code_dry_run(args: &[String]) {
    use omt_common::tofu_code::{compute_tofu_code, format_tofu_code};

    let mut challenge_hex = String::new();
    let mut new_fp = String::new();
    let mut at_override: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--challenge" => {
                challenge_hex = require_arg(args, i, "--challenge");
                i += 2;
            }
            "--new-fp" => {
                new_fp = require_arg(args, i, "--new-fp");
                i += 2;
            }
            "--at" => {
                let v = require_arg(args, i, "--at");
                at_override = Some(v.parse::<i64>().unwrap_or_else(|_| {
                    eprintln!("Error: --at must be a unix timestamp");
                    std::process::exit(1);
                }));
                i += 2;
            }
            _ => i += 1,
        }
    }

    if challenge_hex.is_empty() || new_fp.is_empty() {
        eprintln!("Error: --challenge and --new-fp are required");
        std::process::exit(1);
    }
    let challenge = match hex::decode(&challenge_hex) {
        Ok(v) if v.len() == 16 => v,
        _ => {
            eprintln!("Error: --challenge must be exactly 32 hex chars (16 bytes)");
            std::process::exit(1);
        }
    };

    let sk = match omtc_lib::identity::load_or_init_runtime_identity(None) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("Error: cannot read identity key: {e}");
            std::process::exit(1);
        }
    };
    let seed = match sk.key_data().ed25519() {
        Some(kp) => kp.private.to_bytes().to_vec(),
        None => {
            eprintln!("Error: identity key is not ed25519 — tofu-code requires ed25519");
            std::process::exit(1);
        }
    };

    let now = at_override.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
    let bucket = (now / 60) as u64;
    let code = compute_tofu_code(&seed, &challenge, &new_fp, bucket);

    println!("(dry-run) Challenge-response code for the supplied challenge/new_fp/bucket:");
    println!();
    println!("        {}", format_tofu_code(code));
    println!();
    println!("Production rotation: browser issues a challenge over E2E, omtc replies");
    println!("via TypeTofuCode AND displays this locally. Do not type a code produced");
    println!("by this subcommand into a browser prompt — it bypasses the challenge bind.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_p2p::net_probe::{HostDiscovery, NetworkKind};
    use std::net::Ipv6Addr;

    fn sample_discovery() -> HostDiscovery {
        HostDiscovery {
            routed_v4: Some(Ipv4Addr::new(192, 168, 1, 20)),
            primary_v4: Ipv4Addr::new(192, 168, 1, 20),
            host_v4: vec![Ipv4Addr::new(192, 168, 1, 20), Ipv4Addr::new(10, 20, 30, 40)],
            host_v6: vec![Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)],
            net_kind: NetworkKind::Wifi,
        }
    }

    #[test]
    fn expands_wildcard_direct_listen_and_preserves_specific_bind() {
        let d = sample_discovery();
        let expanded_v4 = connectable_direct_addresses(Some("0.0.0.0:4222".parse().unwrap()), &d);
        assert_eq!(
            expanded_v4,
            vec![
                "192.168.1.20:4222".parse::<SocketAddr>().unwrap(),
                "10.20.30.40:4222".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:4222".parse::<SocketAddr>().unwrap(),
            ]
        );

        let expanded_dual = connectable_direct_addresses(Some("[::]:4222".parse().unwrap()), &d);
        assert_eq!(
            expanded_dual,
            vec![
                "192.168.1.20:4222".parse::<SocketAddr>().unwrap(),
                "10.20.30.40:4222".parse::<SocketAddr>().unwrap(),
                "[2001:db8::1]:4222".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:4222".parse::<SocketAddr>().unwrap(),
            ]
        );

        let specific = connectable_direct_addresses(Some("10.20.30.40:42099".parse().unwrap()), &d);
        assert_eq!(specific, vec!["10.20.30.40:42099".parse::<SocketAddr>().unwrap()]);

        assert!(connectable_direct_addresses(None, &d).is_empty());
    }
}

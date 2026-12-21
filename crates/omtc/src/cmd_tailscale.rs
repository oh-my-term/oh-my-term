//! Native Tailscale & DERP / IP-DERP CLI commands and persistent DERP keypair.
//!
//! `omtc tailscale status`     — show local Tailscale IPs, DERP node_key, configured DERP/IP-DERP servers & copy-paste YAML
//! `omtc tailscale test`       — probe a DERP or IP-DERP server (prints RTT + TLS leaf cert SHA-256 fingerprint)
//! `omtc tailscale set-derp`   — configure DERP / IP-DERP servers without switching away from current mode
//! `omtc tailscale clear-derp` — clear saved DERP / IP-DERP servers

use crate::cli_help::TAILSCALE_USAGE as USAGE;
use crate::derp_config::*;
use omt_p2p::derp::probe_derp_server;
use omtc_lib::config::ClientConfig;

pub(crate) async fn cmd_tailscale(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" | "show" => cmd_tailscale_status().await,
        "test" | "probe" => cmd_tailscale_test(&args[1..]).await,
        "set-derp" => cmd_tailscale_set_derp(&args[1..]).await,
        "clear-derp" => cmd_tailscale_clear_derp(&args[1..]).await,
        "-h" | "--help" | "help" => println!("{USAGE}"),
        other => {
            eprintln!(
                "omtc tailscale: unknown subcommand '{other}' (expected: status, test, set-derp, clear-derp)"
            );
            std::process::exit(2);
        }
    }
}

async fn cmd_tailscale_status() {
    let ts_ips = omt_p2p::tailscale::local_tailscale_ips();
    if ts_ips.is_empty() {
        println!("local tailscale IPs: (none detected)");
    } else {
        let joined: Vec<String> = ts_ips.iter().map(|ip| ip.to_string()).collect();
        println!("local tailscale IPs: {}", joined.join(", "));
    }

    let cfg_path = ClientConfig::default_config_path();
    let cfg = ClientConfig::load_or_absent(&cfg_path).unwrap_or_default();
    let servers = cfg.parsed_tailscale_derp_servers().unwrap_or_default();
    let kp = if !servers.is_empty() || cfg.run_mode == Some(omtc_lib::config::RunMode::Tailscale) {
        load_or_create_derp_keypair().ok()
    } else {
        load_existing_derp_keypair().ok().flatten()
    };

    if let Some(ref kp) = kp {
        println!("DERP node_key: {}", kp.node_key_string());
    } else {
        println!("DERP node_key: (not initialized yet; configure a DERP server or enable DERP on omts)");
    }

    if servers.is_empty() {
        if cfg.tailscale_derp_explicitly_disabled() {
            println!("local DERP servers (client.conf): (explicitly disabled)");
        } else {
            println!(
                "local DERP servers (default): {} (punch-only; set custom omts/DERP via `omtc tailscale set-derp --derp <url>`)",
                omt_common::models::DEFAULT_PUBLIC_DERP_TXT
            );
        }
    } else {
        println!("local DERP servers ({}):", servers.len());
        for s in &servers {
            let mut flags = Vec::new();
            if s.ip_derp {
                flags.push("IP-DERP".to_string());
            }
            if let Some(ref pin) = s.cert_sha256 {
                flags.push(format!("cert_sha256={pin}"));
            }
            if let Some(ref sni) = s.sni {
                flags.push(format!("sni={sni}"));
            }
            if let Some(ref hh) = s.host_header {
                flags.push(format!("host={hh}"));
            }
            if let Some(ref cn) = s.cert_name {
                flags.push(format!("cert_name={cn}"));
            }
            if let Some(ref v4) = s.ipv4 {
                flags.push(format!("ipv4={v4}"));
            }
            if let Some(ref v6) = s.ipv6 {
                flags.push(format!("ipv6={v6}"));
            }
            let suffix = if flags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags.join(", "))
            };
            let label = s.name.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
            println!("  - {}{}{}", s.url, label, suffix);
        }
    }

    if !cfg.server_url_cache.trim().is_empty() && !cfg.device_token.trim().is_empty() {
        let api = omtc_lib::api::ApiClient::new(&cfg.server_url_cache, &cfg.device_token);
        match tokio::time::timeout(std::time::Duration::from_secs(3), api.get_derp_config()).await {
            Ok(Ok((omts_servers, node_base))) => {
                if omts_servers.is_empty() {
                    println!(
                        "omts built-in DERP ({}): disabled or none advertised",
                        cfg.server_url_cache
                    );
                } else {
                    let node_info = node_base
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|n| format!(", node={n}"))
                        .unwrap_or_default();
                    println!(
                        "omts built-in DERP ({}{}, {} server(s)):",
                        cfg.server_url_cache,
                        node_info,
                        omts_servers.len()
                    );
                    for s in &omts_servers {
                        let mut flags = Vec::new();
                        if s.ip_derp {
                            flags.push("IP-DERP".to_string());
                        }
                        if let Some(ref pin) = s.cert_sha256 {
                            flags.push(format!("cert_sha256={pin}"));
                        }
                        let suffix = if flags.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", flags.join(", "))
                        };
                        let label = s.name.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
                        println!("  - {}{}{}", s.url, label, suffix);
                    }
                }
            }
            Ok(Err(e)) => {
                println!(
                    "omts built-in DERP ({}): unavailable ({e})",
                    cfg.server_url_cache
                );
            }
            Err(_) => {
                println!(
                    "omts built-in DERP ({}): timed out",
                    cfg.server_url_cache
                );
            }
        }
    }

    if let Ok((_listen, _addrs, _commit, _fp, yaml)) =
        crate::cmd_tofu_code::build_direct_yaml(None).await
    {
        println!("\n# Paste into omta (+ Device -> Direct / Tailscale):");
        print!("{yaml}");
    }
}

async fn cmd_tailscale_test(args: &[String]) {
    if has_help_flag(args, &[]) {
        println!("{USAGE}");
        return;
    }
    let (mut specs, rest) = match parse_derp_cli_args(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("omtc tailscale test: {e}");
            std::process::exit(2);
        }
    };
    match rest.first().map(String::as_str) {
        Some("-h" | "--help") => return println!("{USAGE}"),
        Some(other) => {
            eprintln!("omtc tailscale test: unknown argument '{other}'");
            std::process::exit(2);
        }
        None => {}
    }
    if specs.is_empty() {
        let cfg_path = ClientConfig::default_config_path();
        let cfg = ClientConfig::load_or_absent(&cfg_path).unwrap_or_default();
        specs = match cfg.parsed_tailscale_derp_servers() {
            Ok(list) => list,
            Err(e) => {
                eprintln!(
                    "omtc tailscale test: invalid saved tailscale_derp_servers in {} ({e})",
                    cfg_path.display()
                );
                std::process::exit(1);
            }
        };
    }
    if specs.is_empty() {
        eprintln!(
            "omtc tailscale test: pass --derp <url> [--ip-derp] [--cert-sha256 <pin>] [--sni <host>] (or configure DERP servers first)"
        );
        std::process::exit(2);
    }

    let mut all_ok = true;
    for spec in &specs {
        let res = probe_derp_server(spec).await;
        if res.ok {
            let mode_tag = if res.ip_derp { "IP-DERP" } else { "DERP" };
            println!(
                "[OK] {} ({}) — RTT {} ms",
                res.url,
                mode_tag,
                res.rtt_ms.unwrap_or(0)
            );
            if let Some(ref sk) = res.server_key {
                println!("     server_key:  {sk}");
            }
            if let Some(ref cert) = res.cert_sha256 {
                println!("     cert_sha256: {cert}");
                if spec.ip_derp && spec.cert_sha256.is_none() {
                    println!("     tip: pin this self-signed IP-DERP cert with: --cert-sha256 {cert}");
                }
            }
        } else {
            all_ok = false;
            eprintln!(
                "[FAIL] {} — {}",
                res.url,
                res.error.as_deref().unwrap_or("unknown error")
            );
            if let Some(ref cert) = res.cert_sha256 {
                eprintln!("       observed cert_sha256: {cert}");
            }
        }
    }
    if !all_ok {
        std::process::exit(1);
    }
}

async fn cmd_tailscale_set_derp(args: &[String]) {
    if has_help_flag(args, &[]) {
        println!("{USAGE}");
        return;
    }
    let (specs, rest) = match parse_derp_cli_args(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("omtc tailscale set-derp: {e}");
            std::process::exit(2);
        }
    };
    let mut no_restart = false;
    for arg in &rest {
        match arg.as_str() {
            "-h" | "--help" => return println!("{USAGE}"),
            "--no-restart" => no_restart = true,
            other => {
                eprintln!("omtc tailscale set-derp: unknown option '{other}'");
                std::process::exit(2);
            }
        }
    }
    if specs.is_empty() {
        eprintln!(
            "omtc tailscale set-derp: pass at least one --derp <url> [--ip-derp] or --derp-map <file|json>"
        );
        std::process::exit(2);
    }
    let encoded = match encode_derp_servers_conf(&specs) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
    };
    // Ensure persistent DERP node_key exists right away.
    let kp = match load_or_create_derp_keypair() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("Error initializing DERP keypair: {e}");
            std::process::exit(1);
        }
    };

    let cfg_path = ClientConfig::default_config_path();
    let mut cfg = match ClientConfig::load_or_absent(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    };
    cfg.tailscale_derp_servers = encoded;
    match crate::launch::resolve_launch_from_config(&cfg) {
        Ok(crate::launch::LaunchMode::Device { .. }) => {}
        Ok(crate::launch::LaunchMode::LegacyOmts) => {
            eprintln!(
                "Error: Tailscale DERP / IP-DERP requires device-catalog mode (`omtc mode tailscale`, `omtc mode direct`, or `omtc mode omts --device-relay`).\n\
                 This device is currently in legacy omts mode; switch modes first before running `omtc tailscale set-derp`."
            );
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
    }
    if let Err(e) = cfg.save(&cfg_path) {
        eprintln!("Error saving {}: {e}", cfg_path.display());
        std::process::exit(1);
    }
    println!(
        "Saved {} DERP server(s) (node_key: {}).",
        specs.len(),
        kp.node_key_string()
    );
    crate::cmd_mode::apply_mode_transport_transition_pub(no_restart).await;
    if !no_restart {
        crate::cmd_mode::print_direct_yaml_after_transition_pub().await;
    }
}

async fn cmd_tailscale_clear_derp(args: &[String]) {
    if has_help_flag(args, &[]) {
        println!("{USAGE}");
        return;
    }
    let mut no_restart = false;
    for arg in args {
        match arg.as_str() {
            "--no-restart" => no_restart = true,
            other => {
                eprintln!("omtc tailscale clear-derp: unknown option '{other}'");
                std::process::exit(2);
            }
        }
    }
    let cfg_path = ClientConfig::default_config_path();
    let mut cfg = match ClientConfig::load_or_absent(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error reading {}: {e}", cfg_path.display());
            std::process::exit(1);
        }
    };
    cfg.tailscale_derp_servers = Some("off".into());
    if let Err(e) = crate::launch::resolve_launch_from_config(&cfg) {
        eprintln!(
            "Error: cannot clear DERP servers because the current mode would have no active transport ({e}).\n\
             Enable --direct or switch modes first (e.g. `omtc mode direct` or `omtc mode tailscale --direct`)."
        );
        std::process::exit(1);
    }
    if let Err(e) = cfg.save(&cfg_path) {
        eprintln!("Error saving {}: {e}", cfg_path.display());
        std::process::exit(1);
    }
    println!("Cleared saved Tailscale DERP servers.");
    crate::cmd_mode::apply_mode_transport_transition_pub(no_restart).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derp_keypair_persists_and_reloads_identically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("derp.key");
        let kp1 = load_or_create_derp_keypair_at(&path).unwrap();
        let kp2 = load_or_create_derp_keypair_at(&path).unwrap();
        assert_eq!(kp1.public_bytes(), kp2.public_bytes());
        assert_eq!(kp1.node_key_string(), kp2.node_key_string());
        assert!(kp1.node_key_string().starts_with("nodekey:"));
    }

    #[test]
    fn parse_derp_cli_args_supports_ip_derp_and_pin() {
        let args: Vec<String> = vec![
            "--derp",
            "https://1.2.3.4:3443",
            "--ip-derp",
            "--cert-sha256",
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "--sni",
            "derp.internal",
            "--no-restart",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let (specs, rest) = parse_derp_cli_args(&args).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].url, "https://1.2.3.4:3443");
        assert!(specs[0].ip_derp);
        assert_eq!(specs[0].sni.as_deref(), Some("derp.internal"));
        assert!(specs[0].cert_sha256.is_some());
        assert_eq!(rest, vec!["--no-restart"]);
    }

    #[test]
    fn has_help_flag_runs_before_io_and_respects_value_taking_flags() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(has_help_flag(&s(&["--help", "--derp-map", "./does-not-exist"]), &[]));
        assert!(has_help_flag(&s(&["--derp-map", "./does-not-exist", "-h"]), &[]));
        assert!(has_help_flag(&s(&["--listen", "0.0.0.0:4222", "--help"]), &["--listen", "--authorized-keys"]));
        // `--help` consumed as a value for a value-taking flag is NOT a help request
        assert!(!has_help_flag(&s(&["--derp", "https://a.test", "--derp-name", "--help"]), &[]));
        assert!(!has_help_flag(&s(&["--listen", "--help"]), &["--listen"]));
        assert!(!has_help_flag(&s(&["--", "--help"]), &[]));
    }
}

use std::path::{Path, PathBuf};

use omt_common::models::{DerpServerSpec, parse_tailscale_derp_map};
use omt_p2p::derp::DerpKeypair;
use omtc_lib::config::ClientConfig;

use crate::cli_util::require_arg;

const DERP_KEY_FILE: &str = "derp.key";

pub(crate) fn derp_key_path() -> PathBuf {
    ClientConfig::default_config_path().with_file_name(DERP_KEY_FILE)
}

/// Load or create the device's persistent Curve25519 DERP keypair (`~/.omt/derp.key`, 0600).
pub(crate) fn load_or_create_derp_keypair() -> Result<DerpKeypair, String> {
    load_or_create_derp_keypair_at(&derp_key_path())
}

pub(crate) fn load_or_create_derp_keypair_at(path: &Path) -> Result<DerpKeypair, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            let bytes = hex::decode(trimmed)
                .map_err(|e| format!("invalid DERP key in {}: {e}", path.display()))?;
            if bytes.len() != 32 {
                return Err(format!(
                    "invalid DERP key length in {} (expected 32 bytes, got {})",
                    path.display(),
                    bytes.len()
                ));
            }
            let mut secret = [0u8; 32];
            secret.copy_from_slice(&bytes);
            return Ok(DerpKeypair::from_secret(secret));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    }

    let kp = DerpKeypair::generate();
    let payload = format!("{}\n", hex::encode(kp.secret_bytes()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        static TMP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        if let Err(e) = file.write_all(payload.as_bytes()).and_then(|()| file.sync_all()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {e}", path.display()));
        }
        // Non-clobbering publish via hard_link: if a concurrent process already
        // created `derp.key`, discard ours and reload the winning key.
        match std::fs::hard_link(&tmp_path, path) {
            Ok(()) => {
                let _ = std::fs::remove_file(&tmp_path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp_path);
                return load_or_create_derp_keypair_at(path);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("writing {}: {e}", path.display()));
            }
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        tmp.write_all(payload.as_bytes())
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        match tmp.persist_noclobber(path) {
            Ok(_) => {}
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                return load_or_create_derp_keypair_at(path);
            }
            Err(e) => return Err(format!("writing {}: {}", path.display(), e.error)),
        }
    }
    Ok(kp)
}

/// Read DERP keypair if `~/.omt/derp.key` exists; returns `Ok(None)` when absent.
pub(crate) fn load_existing_derp_keypair() -> Result<Option<DerpKeypair>, String> {
    let path = derp_key_path();
    if !path.exists() {
        return Ok(None);
    }
    load_or_create_derp_keypair_at(&path).map(Some)
}

/// Parse `--derp <url>`, `--ip-derp`, `--cert-sha256 <pin>`, `--sni <host>`,
/// `--derp-name <label>`, and `--derp-map <path-or-json>` flags into validated
/// `DerpServerSpec` entries.
///
/// Modifiers (`--ip-derp`, `--cert-sha256`, `--sni`, `--derp-name`) apply to the
/// most recently added `--derp` entry (or, if placed before the first `--derp`,
/// to that next `--derp` entry).
pub(crate) fn parse_derp_cli_args(args: &[String]) -> Result<(Vec<DerpServerSpec>, Vec<String>), String> {
    let mut specs: Vec<DerpServerSpec> = Vec::new();
    let mut rest: Vec<String> = Vec::new();

    let mut pending_ip_derp = false;
    let mut pending_cert_sha256: Option<String> = None;
    let mut pending_sni: Option<String> = None;
    let mut pending_host_header: Option<String> = None;
    let mut pending_name: Option<String> = None;
    let mut pending_stun_port: Option<u16> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--derp" | "--derp-url" => {
                let raw_urls = require_arg(args, i, &args[i]);
                for part in raw_urls.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let mut spec = DerpServerSpec {
                        url: part.to_string(),
                        name: pending_name.take(),
                        ip_derp: pending_ip_derp,
                        cert_sha256: pending_cert_sha256.take(),
                        sni: pending_sni.take(),
                        host_header: pending_host_header.take(),
                        cert_name: None,
                        ipv4: None,
                        ipv6: None,
                        stun_port: pending_stun_port.take(),
                    };
                    pending_ip_derp = false;
                    if spec.cert_sha256.is_some() {
                        spec.ip_derp = true;
                    }
                    specs.push(spec);
                }
                i += 2;
            }
            "--ip-derp" => {
                if let Some(last) = specs.last_mut() {
                    last.ip_derp = true;
                } else {
                    pending_ip_derp = true;
                }
                i += 1;
            }
            "--cert-sha256" => {
                let pin = require_arg(args, i, "--cert-sha256");
                if pin.trim().is_empty() {
                    return Err("--cert-sha256 requires a non-empty SHA-256 fingerprint".into());
                }
                if let Some(last) = specs.last_mut() {
                    last.cert_sha256 = Some(pin);
                    last.ip_derp = true;
                } else {
                    pending_cert_sha256 = Some(pin);
                }
                i += 2;
            }
            "--sni" => {
                let sni = require_arg(args, i, "--sni");
                if let Some(last) = specs.last_mut() {
                    last.sni = Some(sni);
                } else {
                    pending_sni = Some(sni);
                }
                i += 2;
            }
            "--host-header" => {
                let hh = require_arg(args, i, "--host-header");
                if let Some(last) = specs.last_mut() {
                    last.host_header = Some(hh);
                } else {
                    pending_host_header = Some(hh);
                }
                i += 2;
            }
            "--derp-name" => {
                let name = require_arg(args, i, "--derp-name");
                if let Some(last) = specs.last_mut() {
                    last.name = Some(name);
                } else {
                    pending_name = Some(name);
                }
                i += 2;
            }
            "--stun-port" => {
                let raw = require_arg(args, i, "--stun-port");
                let port: u16 = raw
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid --stun-port '{raw}' (expected 0..=65535)"))?;
                if let Some(last) = specs.last_mut() {
                    last.stun_port = Some(port);
                } else {
                    pending_stun_port = Some(port);
                }
                i += 2;
            }
            "--derp-map" => {
                let src = require_arg(args, i, "--derp-map");
                let raw = if src.trim_start().starts_with('{') || src.trim_start().starts_with('[') {
                    src
                } else {
                    std::fs::read_to_string(&src)
                        .map_err(|e| format!("reading --derp-map file {src}: {e}"))?
                };
                let parsed = parse_tailscale_derp_map(&raw)?;
                specs.extend(parsed);
                i += 2;
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }

    if pending_ip_derp
        || pending_cert_sha256.is_some()
        || pending_sni.is_some()
        || pending_host_header.is_some()
        || pending_name.is_some()
        || pending_stun_port.is_some()
    {
        return Err(
            "--ip-derp / --cert-sha256 / --sni / --host-header / --derp-name / --stun-port must be paired with --derp <url> (cannot be left unbound alongside --derp-map)"
                .into(),
        );
    }

    for spec in &mut specs {
        spec.url = spec.url.trim().to_string();
    }
    omt_common::models::validate_derp_server_list(&specs)?;
    Ok((specs, rest))
}

pub(crate) fn encode_derp_servers_conf(specs: &[DerpServerSpec]) -> Result<Option<String>, String> {
    if specs.is_empty() {
        return Ok(None);
    }
    omt_common::models::validate_derp_server_list(specs)?;
    let json = serde_json::to_string(specs)
        .map_err(|e| format!("serializing tailscale_derp_servers: {e}"))?;
    Ok(Some(json))
}

const DERP_VALUE_FLAGS: &[&str] = &[
    "--derp",
    "--cert-sha256",
    "--sni",
    "--host-header",
    "--derp-name",
    "--stun-port",
    "--derp-map",
];

/// Detect `-h` / `--help` before performing any file I/O while respecting
/// value-taking flags (e.g., `--derp-name --help` treats `--help` as a value).
pub(crate) fn has_help_flag(args: &[String], extra_value_flags: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            return false;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
        if DERP_VALUE_FLAGS.contains(&arg) || extra_value_flags.contains(&arg) {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

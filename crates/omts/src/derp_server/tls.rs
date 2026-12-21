use super::*;

pub(super) fn build_self_signed_ip_derp_tls(
    config: &DerpServerConfig,
) -> Result<(tokio_rustls::TlsAcceptor, String), String> {
    let cert_paths = config
        .cert_dir
        .as_ref()
        .map(|dir| (dir.join("ip-derp-cert.der"), dir.join("ip-derp-key.der")));

    let (cert_der_bytes, key_der_bytes) = if let Some((ref cert_path, ref key_path)) = cert_paths {
        if let Some(parent) = cert_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating IP-DERP cert dir {}: {e}", parent.display()))?;
        }
        // Serialize first-time pair creation across concurrent processes sharing
        // the same cert_dir so two startups never clobber each other's cert/key.
        let _cert_lock = acquire_cert_dir_lock(cert_path.parent().unwrap_or(std::path::Path::new(".")))?;
        let cert_exists = cert_path.try_exists().map_err(|e| {
            format!("checking IP-DERP cert {}: {e}", cert_path.display())
        })?;
        let key_exists = key_path.try_exists().map_err(|e| {
            format!("checking IP-DERP key {}: {e}", key_path.display())
        })?;
        match (cert_exists, key_exists) {
            (true, true) => {
                let c = std::fs::read(cert_path)
                    .map_err(|e| format!("reading IP-DERP cert {}: {e}", cert_path.display()))?;
                let k = std::fs::read(key_path)
                    .map_err(|e| format!("reading IP-DERP key {}: {e}", key_path.display()))?;
                if c.is_empty() || k.is_empty() {
                    return Err(format!(
                        "IP-DERP cert/key file is empty ({} / {}); refuse to silently rotate pin",
                        cert_path.display(),
                        key_path.display()
                    ));
                }
                (c, k)
            }
            (false, false) => {
                generate_and_persist_ip_derp_cert(config, Some((cert_path, key_path)))?
            }
            _ => {
                return Err(format!(
                    "partial IP-DERP cert/key pair on disk ({} exists={}, {} exists={}); restore or remove both before restarting",
                    cert_path.display(),
                    cert_exists,
                    key_path.display(),
                    key_exists
                ));
            }
        }
    } else {
        generate_and_persist_ip_derp_cert(config, None)?
    };

    let cert_der = rustls::pki_types::CertificateDer::from(cert_der_bytes);
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(key_der_bytes.into());
    let digest = Sha256::digest(cert_der.as_ref());
    let cert_sha256 = hex::encode(digest);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| format!("rustls server cert: {e}"))?;
    Ok((tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg)), cert_sha256))
}

fn generate_and_persist_ip_derp_cert(
    config: &DerpServerConfig,
    persist_paths: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut sans = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    if let Some(addr) = config.listen {
        if !addr.ip().is_unspecified() {
            sans.push(addr.ip().to_string());
        }
    }
    if let Some(ref pub_url) = config.public_url {
        if let Ok(parsed) = url::Url::parse(pub_url) {
            if let Some(host) = parsed.host_str() {
                sans.push(host.trim_matches(['[', ']']).to_string());
            }
        }
    }
    sans.sort();
    sans.dedup();
    let certified = rcgen::generate_simple_self_signed(sans)
        .map_err(|e| format!("generate IP-DERP self-signed cert: {e}"))?;
    let cert_bytes = certified.cert.der().as_ref().to_vec();
    let key_bytes = certified.signing_key.serialize_der();
    if let Some((cert_path, key_path)) = persist_paths {
        if let Some(parent) = cert_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating IP-DERP cert dir {}: {e}", parent.display()))?;
        }
        write_file_atomic(key_path, &key_bytes, true)?;
        if let Err(e) = write_file_atomic(cert_path, &cert_bytes, false) {
            let _ = std::fs::remove_file(key_path);
            return Err(e);
        }
    }
    Ok((cert_bytes, key_bytes))
}

struct CertLockGuard(std::path::PathBuf);

impl Drop for CertLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn acquire_cert_dir_lock(dir: &std::path::Path) -> Result<CertLockGuard, String> {
    let lock_path = dir.join(".ip-derp.lock");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => return Ok(CertLockGuard(lock_path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = std::fs::metadata(&lock_path) {
                    if let Ok(modified) = meta.modified() {
                        if modified.elapsed().unwrap_or_default() > Duration::from_secs(60) {
                            let _ = std::fs::remove_file(&lock_path);
                            continue;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for IP-DERP cert dir lock {}",
                        lock_path.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(format!(
                    "creating IP-DERP cert dir lock {}: {e}",
                    lock_path.display()
                ));
            }
        }
    }
}

fn write_file_atomic(path: &std::path::Path, bytes: &[u8], secret: bool) -> Result<(), String> {
    use std::io::Write as _;
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("derp"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(if secret { 0o600 } else { 0o644 });
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("creating {}: {e}", tmp_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("writing {}: {e}", path.display()));
    }
    drop(file);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("chmod 0600 {}: {e}", path.display()));
        }
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("persisting {}: {e}", path.display()));
    }
    Ok(())
}

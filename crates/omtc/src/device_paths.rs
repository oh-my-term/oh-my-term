pub(crate) fn local_device_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                let trimmed = s.trim().trim_end_matches(".local");
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "omtc".to_string())
        .trim()
        .trim_end_matches(".local")
        .to_string()
}

pub(crate) fn display_directory(path: &std::path::Path) -> String {
    let value = path.to_string_lossy();
    #[cfg(windows)]
    if let Some(rest) = value.strip_prefix(r"\\?\") {
        if let Some(share) = rest.strip_prefix(r"UNC\") {
            return format!(r"\\{share}");
        }
        if rest.as_bytes().get(1) == Some(&b':') {
            return rest.to_owned();
        }
    }
    value.into_owned()
}

pub(crate) fn device_catalog_owner_path() -> std::path::PathBuf {
    omtc_lib::config::ClientConfig::default_config_path().with_file_name("device-catalog-owner")
}

pub(crate) fn device_catalog_pending_path() -> std::path::PathBuf {
    omtc_lib::config::ClientConfig::default_config_path().with_file_name("device-catalog-handoff.pending")
}

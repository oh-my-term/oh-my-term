//! Persistent registry of remote `omtc` devices (`~/.omt/devices.json`) plus
//! parser for `omtc tofu` / `omtc tailscale status` `omt_direct:` YAML.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use omt_common::models::{DerpServerSpec, TailscaleEndpoint, parse_derp_node_key};
use serde::{Deserialize, Serialize};

const DEVICES_SCHEMA: u32 = 1;
const DEVICES_FILE: &str = "devices.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SavedDevice {
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleEndpoint>,
    pub identity_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tofu_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_address: Option<String>,
    #[serde(default)]
    pub added_at: u64,
}

impl SavedDevice {
    /// Ordered direct addresses, preferring `last_address` first when present.
    pub(crate) fn ordered_addresses(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.addresses.len());
        if let Some(ref last) = self.last_address
            && self.addresses.iter().any(|a| a == last)
        {
            out.push(last.clone());
        }
        for addr in &self.addresses {
            if !out.contains(addr) {
                out.push(addr.clone());
            }
        }
        out
    }

    pub(crate) fn connect_target(&self) -> omtc_lib::viewer_client::ConnectTarget {
        omtc_lib::viewer_client::ConnectTarget {
            addresses: self.ordered_addresses(),
            tailscale: self.tailscale.clone(),
        }
    }

    pub(crate) fn trust(&self) -> Result<omtc_lib::viewer_client::DeviceTrust, String> {
        let commit = match self.tofu_fingerprint.as_deref() {
            Some(hex_str) if !hex_str.trim().is_empty() => {
                Some(omtc_lib::bootstrap_commit::parse_bootstrap_commit(hex_str)?)
            }
            _ => None,
        };
        Ok(omtc_lib::viewer_client::DeviceTrust {
            expected_sha256: (!self.identity_sha256.trim().is_empty())
                .then(|| self.identity_sha256.clone()),
            expected_tofu_commit: commit,
        })
    }

    pub(crate) fn summary_endpoint(&self) -> String {
        let mut parts = Vec::new();
        if let Some(first) = self.last_address.as_deref().or_else(|| self.addresses.first().map(String::as_str)) {
            if self.addresses.len() > 1 {
                parts.push(format!("{first} (+{})", self.addresses.len() - 1));
            } else {
                parts.push(first.to_string());
            }
        }
        if let Some(ref ts) = self.tailscale {
            parts.push(format!("DERP({})", ts.derp_servers.len()));
        }
        if parts.is_empty() {
            "-".to_string()
        } else {
            parts.join(" + ")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct DevicesFile {
    schema: u32,
    devices: Vec<SavedDevice>,
}

impl Default for DevicesFile {
    fn default() -> Self {
        Self {
            schema: DEVICES_SCHEMA,
            devices: Vec::new(),
        }
    }
}

pub(crate) fn default_devices_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("OMT_DEVICES_PATH")
        && !override_path.trim().is_empty()
    {
        return PathBuf::from(override_path);
    }
    omt_common::paths::omt_dir().join(DEVICES_FILE)
}

pub(crate) fn validate_alias(alias: &str) -> Result<(), String> {
    if alias.is_empty() || alias.len() > 64 {
        return Err("alias must be 1..=64 characters".into());
    }
    if alias.starts_with('-') {
        return Err("alias must not start with '-'".into());
    }
    if !alias
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("alias may only contain ASCII letters, digits, '.', '_' and '-'".into());
    }
    Ok(())
}

pub(crate) fn validate_identity_sha256(fp: &str) -> Result<String, String> {
    let trimmed = fp.trim();
    let Some(b64) = trimmed.strip_prefix("SHA256:") else {
        return Err("identity fingerprint must start with 'SHA256:'".into());
    };
    if b64.len() != 43
        || !b64
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
    {
        return Err("invalid SHA256 identity fingerprint format".into());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn lock_store(path: &Path) -> Result<std::fs::File, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let lock_path = path.with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("opening {}: {e}", lock_path.display()))?;
    file.lock_exclusive()
        .map_err(|e| format!("locking {}: {e}", lock_path.display()))?;
    Ok(file)
}

fn read_store_unlocked(path: &Path) -> Result<DevicesFile, String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(DevicesFile::default());
            }
            let parsed: DevicesFile = serde_json::from_slice(&bytes)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            if parsed.schema != DEVICES_SCHEMA {
                return Err(format!(
                    "unsupported devices.json schema {} (expected {DEVICES_SCHEMA})",
                    parsed.schema
                ));
            }
            Ok(parsed)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DevicesFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn write_store_unlocked(path: &Path, store: &DevicesFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(store)
        .map_err(|e| format!("serializing devices store: {e}"))?;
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
        if let Err(e) = file.write_all(&payload).and_then(|()| file.sync_all()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {e}", path.display()));
        }
        if let Err(e) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {e}", path.display()));
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        tmp.write_all(&payload)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        tmp.persist(path)
            .map_err(|e| format!("writing {}: {}", path.display(), e.error))?;
    }
    Ok(())
}

pub(crate) fn list_devices_at(path: &Path) -> Result<Vec<SavedDevice>, String> {
    let store = read_store_unlocked(path)?;
    Ok(store.devices)
}

pub(crate) fn get_device_at(path: &Path, alias: &str) -> Result<Option<SavedDevice>, String> {
    let store = read_store_unlocked(path)?;
    Ok(store.devices.into_iter().find(|d| d.alias == alias))
}

pub(crate) fn upsert_device_at(
    path: &Path,
    device: SavedDevice,
    force: bool,
) -> Result<(), String> {
    validate_alias(&device.alias)?;
    let _lock = lock_store(path)?;
    let mut store = read_store_unlocked(path)?;
    if let Some(existing) = store.devices.iter_mut().find(|d| d.alias == device.alias) {
        if !force {
            return Err(format!(
                "device alias '{}' already exists (use --force to overwrite)",
                device.alias
            ));
        }
        *existing = device;
    } else {
        store.devices.push(device);
        store.devices.sort_by(|a, b| a.alias.cmp(&b.alias));
    }
    write_store_unlocked(path, &store)
}

pub(crate) fn remove_device_at(path: &Path, alias: &str) -> Result<bool, String> {
    let _lock = lock_store(path)?;
    let mut store = read_store_unlocked(path)?;
    let before = store.devices.len();
    store.devices.retain(|d| d.alias != alias);
    if store.devices.len() == before {
        return Ok(false);
    }
    write_store_unlocked(path, &store)?;
    Ok(true)
}

pub(crate) fn update_last_address_at(path: &Path, alias: &str, addr: &str) -> Result<(), String> {
    let _lock = lock_store(path)?;
    let mut store = read_store_unlocked(path)?;
    let Some(existing) = store.devices.iter_mut().find(|d| d.alias == alias) else {
        return Ok(());
    };
    if existing.last_address.as_deref() == Some(addr) {
        return Ok(());
    }
    existing.last_address = Some(addr.to_string());
    write_store_unlocked(path, &store)
}

// ---------------------------------------------------------------------------
// omt_direct: YAML parser (counterpart to `omtc tofu` / `omtc tailscale status`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParsedTofuYaml {
    pub name: Option<String>,
    pub addresses: Vec<String>,
    pub tofu_fingerprint: Option<String>,
    pub identity_sha256: Option<String>,
    pub tailscale: Option<TailscaleEndpoint>,
}

/// Returns true if `raw` looks like `omtc tofu` / `omt_direct:` YAML output
/// (including full `omtc status` / `omtc tailscale status` output that embeds an
/// `omt_direct:` block).
pub(crate) fn looks_like_tofu_yaml(raw: &str) -> bool {
    raw.lines().any(|line| {
        let t = line.trim();
        t == "omt_direct:"
            || t.starts_with("omt_direct:")
            || t.starts_with("tofu_fingerprint:")
            || t.starts_with("identity_sha256:")
            || t.starts_with("tailscale_derp:")
            || t.starts_with("addresses:")
    })
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].trim().to_string();
    }
    s.to_string()
}

fn strip_inline_comment(raw: &str) -> &str {
    // Strip unquoted trailing `# comment` (preserve `#` inside quotes or URLs).
    let mut in_single = false;
    let mut in_double = false;
    let bytes = raw.as_bytes();
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => {
                if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                    return raw[..i].trim_end();
                }
            }
            _ => {}
        }
    }
    raw.trim_end()
}

/// Parse `omtc tofu` / `omt_direct:` YAML output. If `raw` contains summary
/// header lines above `omt_direct:` (e.g. full `omtc tailscale status` output),
/// slices strictly from the `omt_direct:` line onward so header fields cannot
/// pollute direct addresses or identity pins.
pub(crate) fn parse_tofu_yaml(raw: &str) -> Result<ParsedTofuYaml, String> {
    let lines: Vec<&str> = raw.lines().collect();
    let start_idx = lines
        .iter()
        .position(|line| {
            let trimmed = strip_inline_comment(line).trim();
            trimmed == "omt_direct:"
        })
        .unwrap_or(0);

    let slice = &lines[start_idx..];
    let mut out = ParsedTofuYaml::default();
    let mut ts_node_key: Option<String> = None;
    let mut ts_ip: Option<String> = None;
    let mut derp_servers: Vec<DerpServerSpec> = Vec::new();
    let mut cur_server: Option<DerpServerSpec> = None;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Root,
        Addresses,
        Tailscale,
        DerpServers,
    }
    let mut section = Section::Root;
    let mut section_indent: usize = 0;

    for raw_line in slice {
        let cleaned = strip_inline_comment(raw_line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        if trimmed == "omt_direct:" {
            section = Section::Root;
            section_indent = indent;
            continue;
        }

        // Leave nested sections when indentation drops back.
        if section == Section::DerpServers && indent < section_indent {
            if let Some(srv) = cur_server.take() {
                derp_servers.push(srv);
            }
            section = Section::Tailscale;
        }
        if section == Section::Tailscale && indent <= section_indent && !trimmed.starts_with('-') {
            if let Some(srv) = cur_server.take() {
                derp_servers.push(srv);
            }
            section = Section::Root;
        }
        if section == Section::Addresses && !trimmed.starts_with('-') && indent <= section_indent {
            section = Section::Root;
        }

        match section {
            Section::Addresses => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    let addr = unquote_yaml(item);
                    if !addr.is_empty() && !out.addresses.contains(&addr) {
                        out.addresses.push(addr);
                    }
                    continue;
                }
                section = Section::Root;
            }
            Section::DerpServers => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    if let Some(prev) = cur_server.take() {
                        derp_servers.push(prev);
                    }
                    let rest = item.trim();
                    let mut srv = DerpServerSpec {
                        url: String::new(),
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
                    if let Some((k, v)) = rest.split_once(':') {
                        apply_derp_field(&mut srv, k.trim(), &unquote_yaml(v))?;
                    }
                    cur_server = Some(srv);
                    continue;
                }
                if let Some(ref mut srv) = cur_server
                    && let Some((k, v)) = trimmed.split_once(':')
                {
                    apply_derp_field(srv, k.trim(), &unquote_yaml(v))?;
                    continue;
                }
            }
            Section::Tailscale => {
                if let Some((k, v)) = trimmed.split_once(':') {
                    let key = k.trim();
                    let val = unquote_yaml(v);
                    match key {
                        "node_key" => {
                            if !val.is_empty() {
                                parse_derp_node_key(&val)?;
                                ts_node_key = Some(val);
                            }
                            continue;
                        }
                        "tailscale_ip" => {
                            if !val.is_empty() {
                                ts_ip = Some(val);
                            }
                            continue;
                        }
                        "servers" => {
                            if val != "[]" {
                                section = Section::DerpServers;
                                section_indent = indent + 1;
                            }
                            continue;
                        }
                        _ => {
                            section = Section::Root;
                        }
                    }
                }
            }
            Section::Root => {}
        }

        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = unquote_yaml(v);
            match key {
                "name" => {
                    if !val.is_empty() {
                        out.name = Some(val);
                    }
                }
                "addresses" => {
                    if val == "[]" {
                        section = Section::Root;
                    } else if val.starts_with('[') && val.ends_with(']') {
                        for item in val[1..val.len() - 1].split(',') {
                            let addr = unquote_yaml(item);
                            if !addr.is_empty() && !out.addresses.contains(&addr) {
                                out.addresses.push(addr);
                            }
                        }
                    } else {
                        section = Section::Addresses;
                        section_indent = indent;
                    }
                }
                "tofu_fingerprint" => {
                    if !val.is_empty() {
                        omtc_lib::bootstrap_commit::parse_bootstrap_commit(&val)?;
                        out.tofu_fingerprint = Some(val.to_ascii_lowercase());
                    }
                }
                "identity_sha256" => {
                    if !val.is_empty() {
                        out.identity_sha256 = Some(validate_identity_sha256(&val)?);
                    }
                }
                "tailscale_derp" => {
                    section = Section::Tailscale;
                    section_indent = indent;
                }
                _ => {}
            }
        }
    }

    if let Some(srv) = cur_server.take() {
        derp_servers.push(srv);
    }

    if let Some(node_key) = ts_node_key
        && !derp_servers.is_empty()
    {
        for srv in &derp_servers {
            srv.validate()?;
        }
        out.tailscale = Some(TailscaleEndpoint {
            node_key,
            derp_servers,
            tailscale_ip: ts_ip,
        });
    } else if !derp_servers.is_empty() {
        return Err("tailscale_derp section is missing node_key".into());
    }

    if out.addresses.is_empty() && out.tailscale.is_none() {
        return Err("omt_direct YAML contains neither addresses nor tailscale_derp servers".into());
    }
    Ok(out)
}

fn apply_derp_field(srv: &mut DerpServerSpec, key: &str, val: &str) -> Result<(), String> {
    match key {
        "url" => srv.url = val.to_string(),
        "name" => srv.name = (!val.is_empty()).then(|| val.to_string()),
        "ip_derp" => srv.ip_derp = matches!(val, "true" | "yes" | "1"),
        "cert_sha256" => srv.cert_sha256 = (!val.is_empty()).then(|| val.to_string()),
        "sni" => srv.sni = (!val.is_empty()).then(|| val.to_string()),
        "host_header" => srv.host_header = (!val.is_empty()).then(|| val.to_string()),
        "cert_name" => srv.cert_name = (!val.is_empty()).then(|| val.to_string()),
        "ipv4" => srv.ipv4 = (!val.is_empty()).then(|| val.to_string()),
        "ipv6" => srv.ipv6 = (!val.is_empty()).then(|| val.to_string()),
        "stun_port" => {
            if !val.is_empty() {
                srv.stun_port = Some(
                    val.parse::<u16>()
                        .map_err(|_| format!("invalid stun_port '{val}'"))?,
                );
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_omtc_tofu_yaml_roundtrip() {
        let yaml = "\
# some header line
url: https://not-a-direct-addr.example
omt_direct:
  name: dev-box
  addresses:
    - 192.168.1.20:4222
    - \"[240e:38b::1]:4222\"
    - 127.0.0.1:4222
  tofu_fingerprint: 0123456789abcdef
  identity_sha256: SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
  tailscale_derp:
    node_key: nodekey:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
    tailscale_ip: 100.64.0.9
    servers:
      - url: https://1.2.3.4:12345
        name: shanghai
        ip_derp: true
        sni: derp.example.com
        stun_port: 3478
      - url: txt://stun.ohmyterm.com
";
        let parsed = parse_tofu_yaml(yaml).expect("parse yaml");
        assert_eq!(parsed.name.as_deref(), Some("dev-box"));
        assert_eq!(
            parsed.addresses,
            vec!["192.168.1.20:4222", "[240e:38b::1]:4222", "127.0.0.1:4222"]
        );
        assert_eq!(parsed.tofu_fingerprint.as_deref(), Some("0123456789abcdef"));
        assert_eq!(
            parsed.identity_sha256.as_deref(),
            Some("SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        );
        let ts = parsed.tailscale.expect("tailscale endpoint");
        assert_eq!(ts.tailscale_ip.as_deref(), Some("100.64.0.9"));
        assert_eq!(ts.derp_servers.len(), 2);
        assert_eq!(ts.derp_servers[0].url, "https://1.2.3.4:12345");
        assert!(ts.derp_servers[0].ip_derp);
        assert_eq!(ts.derp_servers[0].sni.as_deref(), Some("derp.example.com"));
        assert_eq!(ts.derp_servers[0].stun_port, Some(3478));
        assert_eq!(ts.derp_servers[1].url, "txt://stun.ohmyterm.com");
    }

    #[test]
    fn store_crud_and_overwrite_guard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let dev = SavedDevice {
            alias: "lab-1".into(),
            name: Some("Lab".into()),
            addresses: vec!["127.0.0.1:4222".into()],
            tailscale: None,
            identity_sha256: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            tofu_fingerprint: Some("0123456789abcdef".into()),
            identity_path: None,
            last_address: None,
            added_at: 100,
        };
        upsert_device_at(&path, dev.clone(), false).unwrap();
        assert!(upsert_device_at(&path, dev.clone(), false).is_err());
        let mut updated = dev.clone();
        updated.name = Some("Lab2".into());
        upsert_device_at(&path, updated.clone(), true).unwrap();
        assert_eq!(get_device_at(&path, "lab-1").unwrap(), Some(updated));
        update_last_address_at(&path, "lab-1", "127.0.0.1:4222").unwrap();
        let fetched = get_device_at(&path, "lab-1").unwrap().unwrap();
        assert_eq!(fetched.last_address.as_deref(), Some("127.0.0.1:4222"));
        assert!(remove_device_at(&path, "lab-1").unwrap());
        assert!(!remove_device_at(&path, "lab-1").unwrap());
        assert!(list_devices_at(&path).unwrap().is_empty());
    }

    #[test]
    fn alias_validation_rejects_flags_and_spaces() {
        assert!(validate_alias("dev-1.prod_01").is_ok());
        assert!(validate_alias("").is_err());
        assert!(validate_alias("-bad").is_err());
        assert!(validate_alias("bad name").is_err());
        assert!(validate_alias("bad/slash").is_err());
    }
}

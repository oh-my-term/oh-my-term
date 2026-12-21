//! TOML loader for the `~/.config/oh-my-term/` deployment tree.
//!
//! See `docs/reference/env-schema.md` for the schema this module parses.

use serde::Deserialize;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EnvConfigError {
    #[error("read {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("parse {0}: {1}")]
    Parse(String, #[source] toml::de::Error),
    #[error("validation: {0}")]
    Validate(String),
}

#[derive(Debug, Deserialize)]
pub struct Registry {
    pub version: u32,
    pub environments: Vec<RegistryEntry>,
}

#[derive(Debug, Deserialize)]
pub struct RegistryEntry {
    pub name: String,
    pub role: String,
    /// Trust-root family: "prod" (private prod release key) or "test" (the
    /// committed dev keypair). Declared in registry v2;
    /// deploy_key_family_gate.sh refuses cross-family deploys.
    #[serde(default)]
    pub family: String,
    pub config: String,
    pub secrets: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Deserialize)]
pub struct EnvConfig {
    pub deployment: Deployment,
    pub nginx: Nginx,
    pub omts: Omts,
    pub oauth: Option<Oauth>,
    pub clients: Option<Clients>,
    pub release: Option<Release>,
}

#[derive(Debug, Deserialize)]
pub struct Deployment {
    pub role: String,
    pub ssh_host: String,
    pub ssh_user: String,
    pub deploy_path: String,
    #[serde(default)]
    pub reboot_allowed: bool,
}

#[derive(Debug, Deserialize)]
pub struct Nginx {
    /// "shared" or "dedicated".
    pub mode: String,
    pub root: String,
    /// Required in `shared` mode.
    pub config_dropin: Option<String>,
    /// Required in `dedicated` mode.
    pub config: Option<String>,
    /// Required in `dedicated` mode.
    pub container_name: Option<String>,
    /// Required in `dedicated` mode.
    pub cert_dir: Option<String>,
    /// Typical in `shared` mode.
    pub domain: Option<String>,
    pub url_prefix: String,
    pub public_url: String,
    /// "existing" (outer nginx terminates TLS) or "self-signed".
    pub tls: String,
}

#[derive(Debug, Deserialize)]
pub struct Omts {
    pub container_name: String,
    pub listen: String,
    pub db_path: String,
    pub server_url: String,
    pub url_prefix: String,
    #[serde(default)]
    pub enable_test_auth: bool,
    /// Trust `X-Real-IP` from the reverse proxy for display/log IP capture
    /// and proxy-facing generic read-rate-limit buckets. Default false —
    /// must be explicitly enabled for deployments where omts sits behind
    /// nginx. Login-failure IP limiting still uses the TCP peer only.
    #[serde(default)]
    pub trust_proxy: bool,
    /// Optional CIDR allowlist for `/metrics` access. Empty means metrics are
    /// disabled to all remote callers until an explicit allowlist is set.
    pub metrics_allow_cidrs: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct Oauth {
    pub feishu: Option<OauthFeishu>,
}

#[derive(Debug, Deserialize)]
pub struct OauthFeishu {
    pub redirect_uri: String,
}

#[derive(Debug, Deserialize)]
pub struct Clients {
    pub linux: Option<LinuxClient>,
    pub windows: Option<WindowsClient>,
}

#[derive(Debug, Deserialize)]
pub struct LinuxClient {
    pub user: String,
    pub host: String,
    pub home: String,
    pub device_name: Option<String>,
    pub device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WindowsClient {
    pub user: String,
    pub host: String,
    pub home: String,
    pub auth: String,
}

#[derive(Debug, Deserialize)]
pub struct Release {
    pub host: String,
    pub key_path: String,
}

pub fn load_registry(path: &Path) -> Result<Registry, EnvConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EnvConfigError::Io(path.display().to_string(), e))?;
    let r: Registry =
        toml::from_str(&text).map_err(|e| EnvConfigError::Parse(path.display().to_string(), e))?;
    Ok(r)
}

pub fn load_env(path: &Path) -> Result<EnvConfig, EnvConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EnvConfigError::Io(path.display().to_string(), e))?;
    let c: EnvConfig =
        toml::from_str(&text).map_err(|e| EnvConfigError::Parse(path.display().to_string(), e))?;
    c.validate()?;
    Ok(c)
}

impl EnvConfig {
    pub fn validate(&self) -> Result<(), EnvConfigError> {
        fn check_prefix(p: &str, field: &str) -> Result<(), EnvConfigError> {
            if !p.starts_with('/') {
                return Err(EnvConfigError::Validate(format!(
                    "{field}.url_prefix must start with '/': {p}"
                )));
            }
            if p.ends_with('/') && p.len() > 1 {
                return Err(EnvConfigError::Validate(format!(
                    "{field}.url_prefix must not end with '/': {p}"
                )));
            }
            Ok(())
        }
        check_prefix(&self.nginx.url_prefix, "nginx")?;
        check_prefix(&self.omts.url_prefix, "omts")?;
        if self.nginx.url_prefix != self.omts.url_prefix {
            return Err(EnvConfigError::Validate(format!(
                "nginx.url_prefix ({}) must equal omts.url_prefix ({})",
                self.nginx.url_prefix, self.omts.url_prefix
            )));
        }
        if let Some(cidrs) = &self.omts.metrics_allow_cidrs {
            for cidr in cidrs {
                cidr.parse::<ipnet::IpNet>().map_err(|e| {
                    EnvConfigError::Validate(format!(
                        "omts.metrics_allow_cidrs entry {:?} is not valid CIDR: {}",
                        cidr, e
                    ))
                })?;
            }
        }
        Ok(())
    }

    /// Server-facing absolute base, e.g. `https://example.com/omt-prod`.
    pub fn base_url(&self) -> String {
        format!("{}{}", self.omts.server_url, self.omts.url_prefix)
    }
}

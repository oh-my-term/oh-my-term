use std::path::PathBuf;
use omtc_lib::config::{ClientConfig, RunMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectListenConfig {
    pub address: std::net::SocketAddr,
    pub auto_bump: bool,
}

/// Resolved transport launch plan derived from `client.conf` + `device-catalog-owner`.
#[allow(clippy::large_enum_variant)]
pub(crate) enum LaunchMode {
    LegacyOmts,
    Device {
        direct: Option<DirectListenConfig>,
        relay: bool,
        tailscale_derp: Vec<omt_common::models::DerpServerSpec>,
        authorized_keys: Option<PathBuf>,
    },
}

/// Parse a `direct_listen` config value into `DirectListenConfig`.
pub(crate) fn direct_listen_from_config(cfg: &ClientConfig) -> Result<DirectListenConfig, String> {
    match cfg.direct_listen.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let address: std::net::SocketAddr = raw
                .parse()
                .map_err(|_| format!("invalid direct_listen in client.conf: {raw}"))?;
            if address.port() == 0 {
                return Err("direct_listen in client.conf must have a nonzero port".into());
            }
            Ok(DirectListenConfig {
                address,
                auto_bump: false,
            })
        }
        None => Ok(DirectListenConfig {
            address: (
                std::net::Ipv6Addr::UNSPECIFIED,
                omt_common::models::DEFAULT_DIRECT_PORT,
            )
                .into(),
            auto_bump: true,
        }),
    }
}

fn direct_authorized_keys_from_config(cfg: &ClientConfig) -> Option<PathBuf> {
    cfg.direct_authorized_keys
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Resolve the persisted launch mode when `omtc start` / `omtc takeover` runs
/// without explicit CLI mode overrides.
pub(crate) fn resolve_launch_from_config(cfg: &ClientConfig) -> Result<LaunchMode, String> {
    let authorized_keys = direct_authorized_keys_from_config(cfg);
    let tailscale_derp = cfg.parsed_tailscale_derp_servers()?;
    match cfg.run_mode {
        Some(RunMode::Direct) => {
            let direct = direct_listen_from_config(cfg)?;
            Ok(LaunchMode::Device {
                direct: Some(direct),
                relay: false,
                tailscale_derp,
                authorized_keys,
            })
        }
        Some(RunMode::Tailscale) => {
            let direct = if cfg.direct_enabled {
                Some(direct_listen_from_config(cfg)?)
            } else {
                None
            };
            let effective_derp = if tailscale_derp.is_empty() && !cfg.tailscale_derp_explicitly_disabled() {
                vec![omt_common::models::DerpServerSpec::default_public()]
            } else {
                tailscale_derp
            };
            if direct.is_none() && effective_derp.is_empty() {
                return Err(
                    "tailscale mode requires either --direct or at least one --derp <url> (run `omtc mode tailscale --derp <url> [--ip-derp]`)"
                        .into(),
                );
            }
            Ok(LaunchMode::Device {
                direct,
                relay: false,
                tailscale_derp: effective_derp,
                authorized_keys,
            })
        }
        Some(RunMode::RetiredNetwork) => Err(
            "legacy Device Network mode (`run_mode=network`) was removed in v5.2.0. \
             Migrate with `omtc mode tailscale --derp <url>`, `omtc mode direct`, or `omtc mode omts`."
                .into(),
        ),
        Some(RunMode::Omts) | None => {
            if crate::device_catalog::catalog_is_local(cfg)
                || crate::device_catalog::catalog_handoff_pending(cfg)
            {
                let direct = if cfg.direct_enabled {
                    Some(direct_listen_from_config(cfg)?)
                } else {
                    None
                };
                Ok(LaunchMode::Device {
                    direct,
                    relay: true,
                    tailscale_derp,
                    authorized_keys,
                })
            } else {
                Ok(LaunchMode::LegacyOmts)
            }
        }
    }
}

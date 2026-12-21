//! Thin mount of the shared identity-registry core
//! (`crates/identity_registry.rs`, hoisted verbatim in B2-b step 1 — zero
//! behavior change). The only shell-coupled piece stays here: the strict
//! store reader injects the desktop config path; every other registry
//! function is pure (values in, values out).

#[path = "../../identity_registry.rs"]
mod registry_core;

pub use registry_core::*;

#[cfg(test)]
pub fn read_config_strict() -> Result<Option<serde_json::Value>, String> {
    registry_core::read_config_strict_at(crate::config_path().as_deref())
}

/// Profile-scoped strict reader (issue #18): every profile owns its identity
/// registry, default key and bindings. The legacy `"default"` profile keeps
/// the historical desktop.json path.
pub fn read_config_strict_for(
    profile_id: &str,
) -> Result<Option<serde_json::Value>, String> {
    registry_core::read_config_strict_at(
        crate::config_path_for_profile(profile_id).as_deref(),
    )
}

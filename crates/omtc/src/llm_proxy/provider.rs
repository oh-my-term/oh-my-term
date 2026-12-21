//! Provider profiles and read-only discovery from claude-env.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const CLAUDE_ENV_SAFE_PASSTHROUGH_KEYS: &[&str] = &[
    "API_TIMEOUT_MS",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
    "CLAUDE_CODE_ENABLE_TELEMETRY",
    "CLAUDE_CODE_EFFORT_LEVEL",
    "ENABLE_CLAUDEAI_MCP_SERVERS",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "DISABLE_PROMPT_CACHING",
    "MAX_THINKING_TOKENS",
];

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LlmProviderModelConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub supports_vision: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking_level: Option<String>,
    /// Native model context window (e.g. 1_000_000, 262_144, 200_000).
    /// When >= 1_000_000, Claude Code automatically receives the `[1m]` model suffix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Effective max context window actually used (e.g. `CLAUDE_CODE_AUTO_COMPACT_WINDOW`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

pub(crate) fn sanitize_provider_models(
    raw: Vec<LlmProviderModelConfig>,
) -> Vec<LlmProviderModelConfig> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for mut m in raw {
        m.id = m.id.trim().chars().take(256).collect();
        if m.id.is_empty() || !seen.insert(m.id.clone()) {
            continue;
        }
        m.display_name = m.display_name.trim().chars().take(256).collect();
        let mut lvl_seen = std::collections::HashSet::new();
        m.thinking_levels = m
            .thinking_levels
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s.len() <= 32 && lvl_seen.insert(s.clone()))
            .take(12)
            .collect();
        m.default_thinking_level = m
            .default_thinking_level
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s.len() <= 32);
        if let Some(ref def) = m.default_thinking_level
            && !m.thinking_levels.is_empty()
            && !m.thinking_levels.iter().any(|l| l == def)
        {
            m.thinking_levels.push(def.clone());
        }
        m.context_window = m.context_window.filter(|&n| n > 0);
        m.effective_context_window = m.effective_context_window.filter(|&n| n > 0);
        m.max_output_tokens = m.max_output_tokens.filter(|&n| n > 0);
        out.push(m);
        if out.len() >= 64 {
            break;
        }
    }
    out
}

pub(crate) fn mask_api_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LlmProtocol {
    #[default]
    Anthropic,
    Openai,
}

impl LlmProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            LlmProtocol::Anthropic => "anthropic",
            LlmProtocol::Openai => "openai",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "anthropic" | "claude" => Ok(LlmProtocol::Anthropic),
            "openai" | "codex" | "pi" => Ok(LlmProtocol::Openai),
            other => Err(format!(
                "invalid LLM protocol {other:?} (expected: anthropic or openai)"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LlmProviderConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub protocol: LlmProtocol,
    pub base_url: String,
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<LlmProviderModelConfig>,
    /// Secret upstream HTTP headers injected server-side by `LlmProxy` (e.g. from
    /// `claude-env`'s `ANTHROPIC_CUSTOM_HEADERS`). NEVER exposed in public info or child env.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub custom_headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// Optional agent IDs this provider targets (empty = available to all agents).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// `"local"` | `"claude-env"` | `"controller"` (reserved for future central push).
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_source() -> String {
    "local".to_string()
}

/// Sanitized provider descriptor exposed in `CatalogPage.llm_providers`.
/// NEVER includes `api_key`, `base_url`, or `extra_env`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LlmProviderPublicInfo {
    pub id: String,
    pub name: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<LlmProviderModelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    pub source: String,
}

/// Detailed provider descriptor returned ONLY on explicit management request
/// (`ListLlmProvidersDetail`). Masks `api_key` so secrets are never revealed in UI lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LlmProviderDetailInfo {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub has_api_key: bool,
    pub api_key_masked: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<LlmProviderModelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct UpsertLlmProviderInput {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub protocol: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub max_context_window: Option<u64>,
    #[serde(default)]
    pub models: Vec<LlmProviderModelConfig>,
    #[serde(default)]
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LlmProviderTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_model: Option<String>,
}

impl LlmProviderConfig {
    pub fn to_public(&self) -> LlmProviderPublicInfo {
        LlmProviderPublicInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            protocol: self.protocol.as_str().to_string(),
            default_model: self.default_model.clone(),
            max_context_window: self.max_context_window,
            models: self.models.clone(),
            agents: self.agents.clone(),
            source: self.source.clone(),
        }
    }

    pub fn to_detail(&self) -> LlmProviderDetailInfo {
        LlmProviderDetailInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            protocol: self.protocol.as_str().to_string(),
            base_url: self.base_url.clone(),
            has_api_key: !self.api_key.trim().is_empty(),
            api_key_masked: mask_api_key(&self.api_key),
            default_model: self.default_model.clone(),
            max_context_window: self.max_context_window,
            models: self.models.clone(),
            agents: self.agents.clone(),
            source: self.source.clone(),
        }
    }

    pub fn find_model(&self, model_id: &str) -> Option<&LlmProviderModelConfig> {
        let needle = model_id.trim();
        if needle.is_empty() {
            return None;
        }
        let needle_stripped = needle
            .strip_prefix("omt-proxy/")
            .unwrap_or(needle);
        let needle_base = needle_stripped
            .rfind('[')
            .filter(|&i| needle_stripped.ends_with(']') && i > 0)
            .map(|i| needle_stripped[..i].trim())
            .unwrap_or(needle_stripped);
        self.models.iter().find(|m| {
            let mid = m.id.trim();
            let mid_base = mid
                .rfind('[')
                .filter(|&i| mid.ends_with(']') && i > 0)
                .map(|i| mid[..i].trim())
                .unwrap_or(mid);
            mid.eq_ignore_ascii_case(needle_stripped) || mid_base.eq_ignore_ascii_case(needle_base)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LlmProviderStoreFile {
    #[serde(default = "default_schema_v1")]
    pub schema_version: u32,
    /// Reserved for future central-controller push coordination.
    #[serde(default = "default_source")]
    pub managed_by: String,
    #[serde(default)]
    pub revision: u64,
    /// Set once `claude-env` providers have been imported (or local store has been
    /// managed) so one-time import never resurrects deleted providers.
    #[serde(default)]
    pub claude_env_imported: bool,
    #[serde(default)]
    pub providers: Vec<LlmProviderConfig>,
}

fn default_schema_v1() -> u32 {
    1
}

impl Default for LlmProviderStoreFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            managed_by: "local".into(),
            revision: 0,
            claude_env_imported: false,
            providers: Vec::new(),
        }
    }
}

pub(crate) fn default_providers_path() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path().with_file_name("llm-providers.json")
}

pub(crate) fn validate_provider_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "invalid provider id {raw:?}: use 1-64 ASCII letters, digits, '-', '_', or '.'"
        ));
    }
    Ok(id.to_string())
}

pub(crate) fn validate_provider_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(format!(
            "provider base_url must start with https:// or http:// (got {raw:?})"
        ));
    }
    if trimmed.contains(char::is_whitespace) {
        return Err("provider base_url must not contain whitespace".into());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn load_providers_from(path: &Path) -> LlmProviderStoreFile {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return LlmProviderStoreFile::default();
    };
    match serde_json::from_str::<LlmProviderStoreFile>(&raw) {
        Ok(mut store) => {
            store.providers.retain(|p| {
                validate_provider_id(&p.id).is_ok()
                    && validate_provider_base_url(&p.base_url).is_ok()
                    && !p.api_key.trim().is_empty()
            });
            for p in &mut store.providers {
                p.custom_headers = normalize_custom_headers(&p.custom_headers);
                p.models = sanitize_provider_models(std::mem::take(&mut p.models));
                if p.source == "claude-env"
                    && p.agents.len() == 4
                    && p.agents
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case("claude-code"))
                    && p.agents.iter().any(|a| a.eq_ignore_ascii_case("codex"))
                    && p.agents.iter().any(|a| a.eq_ignore_ascii_case("pi"))
                    && p.agents.iter().any(|a| a.eq_ignore_ascii_case("opencode"))
                {
                    p.agents.push("qoder".to_string());
                }
            }
            store
        }
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "ignoring invalid llm-providers.json");
            LlmProviderStoreFile::default()
        }
    }
}

fn is_valid_custom_header(key: &str, val: &str) -> bool {
    if key.is_empty() || val.is_empty() || key.contains(['\r', '\n']) || val.contains(['\r', '\n'])
    {
        return false;
    }
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "content-length"
            | "transfer-encoding"
            | "proxy-authorization"
    ) {
        return false;
    }
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Normalize and deduplicate custom headers case-insensitively (lowercased keys)
/// while rejecting reserved hop-by-hop headers and CR/LF injection.
pub(crate) fn normalize_custom_headers(raw: &HashMap<String, String>) -> HashMap<String, String> {
    let mut entries: Vec<(&String, &String)> = raw.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = HashMap::new();
    for (k, v) in entries {
        let key = k.trim();
        let val = v.trim();
        if is_valid_custom_header(key, val) {
            out.insert(key.to_ascii_lowercase(), val.to_string());
        }
    }
    out
}

fn parse_custom_headers(raw: &str) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if is_valid_custom_header(key, val) {
            headers.insert(key.to_ascii_lowercase(), val.to_string());
        }
    }
    headers
}

pub(crate) fn is_safe_claude_env_passthrough(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    CLAUDE_ENV_SAFE_PASSTHROUGH_KEYS.contains(&upper.as_str())
}

/// Optional read-only discovery from `~/.config/claude-env/` (when not overridden
/// in `~/.omt/llm-providers.json`) so users who already set up `claude-env`
/// immediately see their providers without duplicating secrets.
fn discover_claude_env_providers() -> Vec<LlmProviderConfig> {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return Vec::new();
    };
    let dir = PathBuf::from(home).join(".config").join("claude-env");
    discover_claude_env_providers_in(&dir)
}

pub(super) fn discover_claude_env_providers_in(dir: &Path) -> Vec<LlmProviderConfig> {
    let index_path = dir.join("providers.json");
    let Ok(raw) = std::fs::read_to_string(&index_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(map) = val.get("providers").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, meta) in map {
        let Ok(id) = validate_provider_id(name) else {
            continue;
        };
        let settings_path = dir.join(format!("settings-{id}.json"));
        let alt_path = dir.join("settings").join(format!("{id}.json"));
        let env_dot_path = dir.join("env").join(format!("settings.{id}.json"));
        let chosen = if settings_path.is_file() {
            settings_path
        } else if alt_path.is_file() {
            alt_path
        } else if env_dot_path.is_file() {
            env_dot_path
        } else {
            continue;
        };
        let Ok(sraw) = std::fs::read_to_string(&chosen) else {
            continue;
        };
        let Ok(sval) = serde_json::from_str::<serde_json::Value>(&sraw) else {
            continue;
        };
        let env_obj = sval.get("env").and_then(|v| v.as_object());
        let base_url = env_obj
            .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let api_key = env_obj
            .and_then(|e| {
                e.get("ANTHROPIC_AUTH_TOKEN")
                    .or_else(|| e.get("ANTHROPIC_API_KEY"))
            })
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let Ok(base_url) = validate_provider_base_url(base_url) else {
            continue;
        };
        if api_key.is_empty() {
            continue;
        }
        let default_model = sval
            .get("model")
            .and_then(|v| v.as_str())
            .or_else(|| {
                env_obj
                    .and_then(|e| e.get("ANTHROPIC_MODEL"))
                    .and_then(|v| v.as_str())
            })
            .or_else(|| meta.get("default_model").and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let max_context_window = env_obj
            .and_then(|e| e.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW"))
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .filter(|&n| n > 0);
        let custom_headers = env_obj
            .and_then(|e| e.get("ANTHROPIC_CUSTOM_HEADERS"))
            .and_then(|v| v.as_str())
            .map(parse_custom_headers)
            .unwrap_or_default();
        let mut extra_env = HashMap::new();
        if let Some(eobj) = env_obj {
            for (k, v) in eobj {
                if !is_safe_claude_env_passthrough(k) {
                    continue;
                }
                let val_str = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::Bool(b) => {
                        if *b {
                            "1".into()
                        } else {
                            "0".into()
                        }
                    }
                    _ => continue,
                };
                if !val_str.trim().is_empty() {
                    extra_env.insert(k.trim().to_string(), val_str);
                }
            }
        }
        let max_output_tokens = env_obj
            .and_then(|e| e.get("CLAUDE_CODE_MAX_OUTPUT_TOKENS"))
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .filter(|&n| n > 0);
        let default_thinking_level = env_obj
            .and_then(|e| e.get("CLAUDE_CODE_EFFORT_LEVEL"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut models = Vec::new();
        if let Some(ref dm) = default_model {
            let (base_id, suffix_ctx) = strip_claude_model_context_suffix(dm);
            models.push(LlmProviderModelConfig {
                id: base_id.clone(),
                display_name: base_id,
                supports_vision: true,
                thinking_levels: default_thinking_level.iter().cloned().collect(),
                default_thinking_level,
                context_window: suffix_ctx.or(max_context_window),
                effective_context_window: max_context_window,
                max_output_tokens,
            });
        }
        out.push(LlmProviderConfig {
            id: id.clone(),
            name: id,
            protocol: LlmProtocol::Anthropic,
            base_url,
            api_key: api_key.to_string(),
            default_model,
            max_context_window,
            models,
            custom_headers,
            extra_env,
            extra_args: Vec::new(),
            agents: vec![
                "claude-code".to_string(),
                "codex".to_string(),
                "pi".to_string(),
                "opencode".to_string(),
                "qoder".to_string(),
            ],
            source: "claude-env".to_string(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub(crate) fn save_providers_to(path: &Path, store: &LlmProviderStoreFile) -> Result<(), String> {
    let parent = path.parent().ok_or("providers path has no parent")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| format!("serialize: {e}"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("tmpfile: {e}"))?;
    use std::io::Write as _;
    tmp.write_all(&bytes)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.flush())
        .map_err(|e| format!("write: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
    }
    tmp.persist(path).map_err(|e| format!("persist: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// One-time migration: when `~/.omt/llm-providers.json` does not exist yet (or
/// has no local providers and has never imported `claude-env`), import any
/// configured `claude-env` providers into `llm-providers.json` and persist
/// `claude_env_imported = true` so subsequent edits/deletes are authoritative.
pub(crate) fn ensure_claude_env_imported_at(
    store_path: &Path,
    claude_env_dir: Option<&Path>,
) -> LlmProviderStoreFile {
    let exists = store_path.is_file();
    let mut store = load_providers_from(store_path);
    if store.claude_env_imported || (exists && !store.providers.is_empty()) {
        return store;
    }
    let discovered = match claude_env_dir {
        Some(dir) => discover_claude_env_providers_in(dir),
        None => discover_claude_env_providers(),
    };
    if discovered.is_empty() {
        return store;
    }
    for ce in discovered {
        if !store.providers.iter().any(|p| p.id == ce.id) {
            store.providers.push(ce);
        }
    }
    store.claude_env_imported = true;
    store.revision = store.revision.saturating_add(1);
    if let Err(err) = save_providers_to(store_path, &store) {
        tracing::warn!(%err, path = %store_path.display(), "failed to persist one-time claude-env provider import");
    }
    store
}

pub(crate) fn discover_all_providers() -> Vec<LlmProviderConfig> {
    discover_all_providers_with_paths(&default_providers_path(), true)
}

pub(crate) fn discover_all_providers_with_paths(
    path: &Path,
    include_claude_env: bool,
) -> Vec<LlmProviderConfig> {
    if include_claude_env {
        ensure_claude_env_imported_at(path, None).providers
    } else {
        load_providers_from(path).providers
    }
}

pub(crate) fn discover_detail_providers() -> Vec<LlmProviderDetailInfo> {
    discover_all_providers()
        .into_iter()
        .map(|p| p.to_detail())
        .collect()
}

pub(crate) fn upsert_provider_at(
    path: &Path,
    input: UpsertLlmProviderInput,
) -> Result<LlmProviderConfig, String> {
    let id = validate_provider_id(&input.id)?;
    let base_url = validate_provider_base_url(&input.base_url)?;
    let protocol = LlmProtocol::parse(&input.protocol)?;
    let mut store = ensure_claude_env_imported_at(path, None);
    let existing_idx = store.providers.iter().position(|p| p.id == id);
    let existing = existing_idx.map(|i| store.providers[i].clone());

    let api_key = match input.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => k.to_string(),
        None => match existing.as_ref().map(|e| e.api_key.trim()).filter(|s| !s.is_empty()) {
            Some(prev) => prev.to_string(),
            None => return Err("api_key is required when creating a new provider".into()),
        },
    };
    let models = sanitize_provider_models(input.models);
    let default_model = input
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| models.first().map(|m| m.id.clone()));
    let max_context_window = input
        .max_context_window
        .filter(|&n| n > 0)
        .or_else(|| {
            default_model
                .as_deref()
                .and_then(|dm| models.iter().find(|m| m.id == dm))
                .and_then(|m| m.effective_context_window.or(m.context_window))
        });
    let name = {
        let trimmed = input.name.trim();
        if trimmed.is_empty() {
            id.clone()
        } else {
            trimmed.chars().take(128).collect()
        }
    };
    let agents: Vec<String> = input
        .agents
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(16)
        .collect();

    let cfg = LlmProviderConfig {
        id: id.clone(),
        name,
        protocol,
        base_url,
        api_key,
        default_model,
        max_context_window,
        models,
        custom_headers: existing
            .as_ref()
            .map(|e| e.custom_headers.clone())
            .unwrap_or_default(),
        extra_env: existing
            .as_ref()
            .map(|e| e.extra_env.clone())
            .unwrap_or_default(),
        extra_args: existing
            .as_ref()
            .map(|e| e.extra_args.clone())
            .unwrap_or_default(),
        agents,
        source: "local".to_string(),
    };
    match existing_idx {
        Some(idx) => store.providers[idx] = cfg.clone(),
        None => store.providers.push(cfg.clone()),
    }
    store.claude_env_imported = true;
    store.revision = store.revision.saturating_add(1);
    save_providers_to(path, &store)?;
    Ok(cfg)
}

pub(crate) fn delete_provider_at(path: &Path, raw_id: &str) -> Result<bool, String> {
    let id = validate_provider_id(raw_id)?;
    let mut store = ensure_claude_env_imported_at(path, None);
    let before = store.providers.len();
    store.providers.retain(|p| p.id != id);
    let removed = store.providers.len() != before;
    store.claude_env_imported = true;
    if removed || !path.is_file() {
        store.revision = store.revision.saturating_add(1);
        save_providers_to(path, &store)?;
    }
    Ok(removed)
}

pub(crate) fn export_providers_at(path: &Path, ids: &[String]) -> Vec<LlmProviderConfig> {
    let all = ensure_claude_env_imported_at(path, None).providers;
    if ids.is_empty() {
        return all;
    }
    let set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    all.into_iter().filter(|p| set.contains(p.id.as_str())).collect()
}

pub(crate) fn import_providers_at(
    path: &Path,
    incoming: Vec<LlmProviderConfig>,
    overwrite: bool,
) -> Result<usize, String> {
    let mut store = ensure_claude_env_imported_at(path, None);
    let mut count = 0usize;
    for mut p in incoming {
        let Ok(id) = validate_provider_id(&p.id) else {
            continue;
        };
        let Ok(base_url) = validate_provider_base_url(&p.base_url) else {
            continue;
        };
        if p.api_key.trim().is_empty() {
            continue;
        }
        p.id = id.clone();
        p.base_url = base_url;
        p.api_key = p.api_key.trim().to_string();
        if p.name.trim().is_empty() {
            p.name = id.clone();
        }
        p.custom_headers = normalize_custom_headers(&p.custom_headers);
        p.models = sanitize_provider_models(std::mem::take(&mut p.models));
        p.source = "local".to_string();
        if let Some(idx) = store.providers.iter().position(|cur| cur.id == id) {
            if overwrite {
                store.providers[idx] = p;
                count += 1;
            }
        } else {
            store.providers.push(p);
            count += 1;
        }
    }
    store.claude_env_imported = true;
    if count > 0 {
        store.revision = store.revision.saturating_add(1);
        save_providers_to(path, &store)?;
    }
    Ok(count)
}

pub(crate) async fn test_provider_connection(
    id: Option<&str>,
    protocol_raw: &str,
    base_url_raw: &str,
    api_key_override: Option<&str>,
    model_raw: Option<&str>,
) -> Result<LlmProviderTestResult, String> {
    let protocol = LlmProtocol::parse(protocol_raw)?;
    let base_url = validate_provider_base_url(base_url_raw)?;
    let saved = id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|pid| resolve_provider(pid).ok());
    let api_key = api_key_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| saved.as_ref().map(|p| p.api_key.clone()).filter(|s| !s.is_empty()))
        .ok_or_else(|| "API key is required to test connection".to_string())?;
    let custom_headers = saved
        .as_ref()
        .map(|p| p.custom_headers.clone())
        .unwrap_or_default();
    let model = model_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|m| strip_claude_model_context_suffix(m).0)
        .or_else(|| {
            saved
                .as_ref()
                .and_then(|p| p.default_model.as_deref())
                .map(|m| strip_claude_model_context_suffix(m).0)
                .filter(|s| !s.is_empty())
        });

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(8))
        .timeout(std::time::Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let started = std::time::Instant::now();
    let base = base_url.trim_end_matches('/');
    let mut req = match protocol {
        LlmProtocol::Anthropic => {
            let url = if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            let target_model = model
                .clone()
                .unwrap_or_else(|| "claude-3-5-haiku-latest".to_string());
            client
                .post(url)
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(&serde_json::json!({
                    "model": target_model,
                    "max_tokens": 1,
                    "messages": [{ "role": "user", "content": "hi" }],
                }))
        }
        LlmProtocol::Openai => {
            if let Some(ref target_model) = model {
                let url = format!("{base}/chat/completions");
                client
                    .post(url)
                    .bearer_auth(&api_key)
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({
                        "model": target_model,
                        "max_tokens": 1,
                        "messages": [{ "role": "user", "content": "hi" }],
                    }))
            } else {
                let url = format!("{base}/models");
                client.get(url).bearer_auth(&api_key)
            }
        }
    };
    for (k, v) in &custom_headers {
        if !v.contains("{{session_id}}") {
            req = req.header(k.as_str(), v.as_str());
        }
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let latency_ms = started.elapsed().as_millis() as u64;
            let body = resp.text().await.unwrap_or_default();
            if status.is_success() {
                Ok(LlmProviderTestResult {
                    ok: true,
                    status_code: Some(status.as_u16()),
                    latency_ms,
                    message: format!("HTTP {} ({} ms)", status.as_u16(), latency_ms),
                    tested_model: model,
                })
            } else {
                let snippet: String = body.trim().chars().take(180).collect();
                Ok(LlmProviderTestResult {
                    ok: false,
                    status_code: Some(status.as_u16()),
                    latency_ms,
                    message: if snippet.is_empty() {
                        format!("HTTP {}", status.as_u16())
                    } else {
                        format!("HTTP {}: {}", status.as_u16(), snippet)
                    },
                    tested_model: model,
                })
            }
        }
        Err(err) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            Ok(LlmProviderTestResult {
                ok: false,
                status_code: None,
                latency_ms,
                message: err.to_string(),
                tested_model: model,
            })
        }
    }
}

pub(crate) fn discover_public_providers() -> Vec<LlmProviderPublicInfo> {
    discover_all_providers()
        .into_iter()
        .map(|p| p.to_public())
        .collect()
}

fn is_claude_agent_id(agent_id: &str) -> bool {
    let norm = agent_id.trim().to_ascii_lowercase();
    norm == "claude-code" || norm == "claude" || norm.starts_with("claude-")
}

fn is_qoder_agent_id(agent_id: &str) -> bool {
    matches!(
        agent_id.trim().to_ascii_lowercase().as_str(),
        "qoder" | "qodercli" | "qcoder"
    )
}

/// Resolve the default model ID format expected by a specific ACP agent for a
/// given provider.
pub(crate) fn provider_matches_agent(provider_agents: &[String], agent_id: &str) -> bool {
    if provider_agents.is_empty() {
        return true;
    }
    let norm = agent_id.trim().to_ascii_lowercase();
    let is_claude = is_claude_agent_id(&norm);
    let is_qoder = is_qoder_agent_id(&norm);
    provider_agents.iter().any(|a| {
        let al = a.trim().to_ascii_lowercase();
        al == norm
            || (is_claude && (al == "claude-code" || al == "claude"))
            || (is_qoder && is_qoder_agent_id(&al))
    })
}

pub(crate) fn discover_public_providers_for_agent(agent_id: &str) -> Vec<LlmProviderPublicInfo> {
    discover_all_providers()
        .into_iter()
        .filter(|p| provider_matches_agent(&p.agents, agent_id))
        .map(|p| p.to_public())
        .collect()
}

pub(crate) fn resolve_provider(provider_id: &str) -> Result<LlmProviderConfig, String> {
    let id = validate_provider_id(provider_id)?;
    discover_all_providers()
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("LLM provider {id:?} is not configured"))
}

pub(crate) fn resolve_provider_for_agent(
    provider_id: &str,
    agent_id: &str,
) -> Result<LlmProviderConfig, String> {
    let provider = resolve_provider(provider_id)?;
    if !provider_matches_agent(&provider.agents, agent_id) {
        return Err(format!(
            "LLM provider {:?} is not compatible with agent {:?}",
            provider.id, agent_id
        ));
    }
    Ok(provider)
}

/// Strip Claude Code's trailing context-window bracket suffix (e.g. `[1m]`, `[200k]`)
/// for agents that send the literal model ID to the upstream API.
pub(super) fn strip_claude_model_context_suffix(raw: &str) -> (String, Option<u64>) {
    let trimmed = raw.trim();
    if let Some(open) = trimmed.rfind('[')
        && trimmed.ends_with(']')
        && open > 0
    {
        let tag = trimmed[open + 1..trimmed.len() - 1]
            .trim()
            .to_ascii_lowercase();
        let parsed = if let Some(num) = tag.strip_suffix('m') {
            num.parse::<u64>().ok().map(|n| n.saturating_mul(1_000_000))
        } else if let Some(num) = tag.strip_suffix('k') {
            num.parse::<u64>().ok().map(|n| n.saturating_mul(1_000))
        } else {
            None
        };
        if let Some(ctx) = parsed {
            let base = trimmed[..open].trim();
            if !base.is_empty() {
                return (base.to_string(), Some(ctx));
            }
        }
    }
    (trimmed.to_string(), None)
}

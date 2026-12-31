//! Per-agent launch configuration for a proxy lease.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::process::Command;

use jsonc_parser::tokens::Token;
use serde_json::{Map, Value};

mod pi;

pub(crate) use pi::configure_pi_proxy_args;
#[cfg(all(test, unix))]
pub(super) use pi::prepare_pi_agent_dir_overlay;
use pi::{PI_SESSION_DIR_KEYS, pi_config_path, pi_proxy_flag, prepare_pi_overlay};

use super::provider::{strip_claude_model_context_suffix, LlmProtocol, LlmProviderConfig};

const BLOCKED_EXTRA_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "BASH_FUNC_"];
const PROXY_STRIPPED_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "CODEX_CONFIG",
    "CODEX_PATH",
    "OMT_CODEX_EXECUTABLE",
    "OMT_CODEX_JS_ENTRY",
    "MODEL_PROVIDER",
    "OPENCODE_CONFIG_CONTENT",
    "PI_CODING_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    "PI_ACP_SESSION_DIR",
    "PI_ACP_MODEL",
];

const BLOCKED_EXTRA_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "CODEX_CONFIG",
    "CODEX_PATH",
    "OMT_CODEX_EXECUTABLE",
    "OMT_CODEX_JS_ENTRY",
    "MODEL_PROVIDER",
    "OPENCODE_CONFIG_CONTENT",
    "PI_CODING_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    "PI_ACP_SESSION_DIR",
    "PI_ACP_MODEL",
];

pub(crate) fn strip_proxy_env(command: &mut Command) {
    let configured: Vec<_> = command
        .get_envs()
        .filter_map(|(key, _)| {
            let name = key.to_str()?;
            PROXY_STRIPPED_ENV_KEYS
                .iter()
                .any(|protected| name.eq_ignore_ascii_case(protected))
                .then(|| key.to_owned())
        })
        .collect();
    for key in configured {
        command.env_remove(key);
    }
    for key in PROXY_STRIPPED_ENV_KEYS {
        command.env_remove(key);
    }
}

pub(super) fn child_env(command: &Command, name: &str) -> Option<OsString> {
    command
        .get_envs()
        .find(|(key, _)| {
            #[cfg(windows)]
            {
                key.eq_ignore_ascii_case(OsStr::new(name))
            }
            #[cfg(not(windows))]
            {
                *key == OsStr::new(name)
            }
        })
        .map_or_else(
            || std::env::var_os(name),
            |(_, value)| value.map(OsStr::to_owned),
        )
}

pub(crate) fn format_claude_model_id(
    provider: &LlmProviderConfig,
    raw_model: &str,
) -> String {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (base, suffix_ctx) = strip_claude_model_context_suffix(trimmed);
    if suffix_ctx.is_some() {
        return trimmed.to_string();
    }
    let native_ctx = provider
        .find_model(&base)
        .and_then(|m| m.context_window);
    if native_ctx.is_some_and(|ctx| ctx >= 1_000_000) {
        format!("{base}[1m]")
    } else {
        base
    }
}

pub(crate) fn effective_default_model_for_agent(
    provider: &LlmProviderConfig,
    agent_id: &str,
) -> Option<String> {
    let raw = provider
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| provider.models.first().map(|m| m.id.as_str()))?;
    let norm = agent_id.trim().to_ascii_lowercase();
    match norm.as_str() {
        "pi" | "opencode" | "qoder" | "qodercli" | "qcoder" => Some(format!(
            "omt-proxy/{}",
            strip_claude_model_context_suffix(raw).0
        )),
        "codex" | "antigravity" | "agy" => Some(strip_claude_model_context_suffix(raw).0),
        "claude" | "claude-code" => Some(format_claude_model_id(provider, raw)),
        _ => Some(raw.to_string()),
    }
}

// A model's advertised capacity is not its configured working window.
// Older providers only have a provider-wide limit or a model suffix.
pub(super) fn provider_context_window(
    provider: &LlmProviderConfig,
    model: Option<&super::provider::LlmProviderModelConfig>,
    suffix: Option<u64>,
) -> Option<u64> {
    let native = model.and_then(|m| m.context_window).or(suffix).filter(|&n| n > 0);
    let limit = model.and_then(|m| m.effective_context_window).filter(|&n| n > 0)
        .or(provider.max_context_window.filter(|&n| n > 0));
    match (limit, native) {
        (Some(limit), Some(native)) => Some(limit.min(native)),
        _ => limit.or(native),
    }
}

fn prepare_codex_launcher(
    context_window: Option<u64>,
    auto_compact_limit: Option<u64>,
) -> Result<(tempfile::TempDir, String), String> {
    // codex-acp only forwards provider/hooks/projects from CODEX_CONFIG to
    // `codex app-server -c ...` at startup. Pass runtime overrides directly to
    // the codex executable so app-server threads honor them consistently.
    let mut flags = String::from(concat!(
        "-c features.shell_snapshot=false ",
        "-c features.shell_snapshot_v2=false ",
        "-c \"shell_environment_policy.set.OPENAI_API_KEY=''\" ",
        "-c \"shell_environment_policy.set.CODEX_API_KEY=''\" ",
        "-c \"shell_environment_policy.set.ANTHROPIC_API_KEY=''\" ",
        "-c \"shell_environment_policy.set.ANTHROPIC_AUTH_TOKEN=''\"",
    ));
    if let Some(ctx) = context_window.filter(|&n| n > 0) {
        flags.push_str(&format!(" -c model_context_window={ctx}"));
    }
    if let Some(limit) = auto_compact_limit.filter(|&n| n > 0) {
        flags.push_str(&format!(" -c model_auto_compact_token_limit={limit}"));
    }
    let temp = tempfile::Builder::new()
        .prefix("omt-codex-launch-")
        .tempdir()
        .map_err(|e| format!("create Codex launcher directory: {e}"))?;
    #[cfg(unix)]
    let (name, script) = (
        "codex",
        format!(
            "#!/bin/sh\nset -- {flags} \"$@\"\nif [ -n \"$OMT_CODEX_MODEL_CATALOG\" ]; then\n  set -- -c \"model_catalog_json=\\\"$OMT_CODEX_MODEL_CATALOG\\\"\" \"$@\"\nfi\nif [ -n \"$OMT_CODEX_JS_ENTRY\" ]; then\n  exec node \"$OMT_CODEX_JS_ENTRY\" \"$@\"\nfi\nexec \"$OMT_CODEX_EXECUTABLE\" \"$@\"\n"
        ),
    );
    #[cfg(windows)]
    let (name, script) = (
        "codex.cmd",
        format!(
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\nset \"OMT_CAT_FLAG=\"\r\nif defined OMT_CODEX_MODEL_CATALOG set \"OMT_CAT_FLAG=-c model_catalog_json=\\\"%OMT_CODEX_MODEL_CATALOG%\\\"\"\r\nif defined OMT_CODEX_JS_ENTRY goto js\r\n\"%OMT_CODEX_EXECUTABLE%\" %OMT_CAT_FLAG% {flags} %*\r\nexit /b %errorlevel%\r\n:js\r\nnode \"%OMT_CODEX_JS_ENTRY%\" %OMT_CAT_FLAG% {flags} %*\r\nexit /b %errorlevel%\r\n"
        ),
    );
    let path = temp.path().join(name);
    std::fs::write(&path, script).map_err(|e| format!("write Codex launcher: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("set Codex launcher permissions: {e}"))?;
    }
    let path = path
        .to_str()
        .ok_or("Codex launcher path is not valid UTF-8")?
        .to_owned();
    Ok((temp, path))
}

fn child_json_config(command: &Command, key: &str) -> Result<Map<String, Value>, String> {
    let Some(raw) = child_env(command, key).filter(|value| !value.is_empty()) else {
        return Ok(Map::new());
    };
    raw.to_str()
        .and_then(|value| serde_json::from_str(value).ok())
        .ok_or_else(|| format!("{key} must be a JSON object when using an LLM provider"))
}

fn codex_user_config(command: &Command) -> Result<Map<String, Value>, String> {
    let mut config = child_json_config(command, "CODEX_CONFIG")?;
    config.retain(|key, value| match key.as_str() {
        "model_context_window" | "model_auto_compact_token_limit" | "tool_output_token_limit" => {
            value.as_u64().is_some_and(|limit| limit > 0)
        }
        "personality" => value.is_string(),
        "tui" => value.as_object_mut().is_some_and(|tui| {
            tui.retain(|key, value| match key.as_str() {
                "alternate_screen" | "notification_method" | "theme" => value.is_string(),
                "show_tooltips" | "vim_mode_default" => value.is_boolean(),
                "notifications" => value.is_boolean() || is_string_list(value),
                "status_line" => value.is_null() || is_string_list(value),
                _ => false,
            });
            !tui.is_empty()
        }),
        _ => false,
    });
    Ok(config)
}

fn is_string_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn is_opencode_permission_action(value: &Value) -> bool {
    matches!(value.as_str(), Some("allow" | "ask" | "deny"))
}

fn is_opencode_permission(value: &Value) -> bool {
    is_opencode_permission_action(value)
        || value.as_object().is_some_and(|rules| {
            rules.iter().all(|(tool, rule)| {
                is_opencode_permission_action(rule)
                    || (!matches!(
                        tool.as_str(),
                        "todowrite" | "question" | "webfetch" | "websearch" | "doom_loop"
                    ) && rule.as_object().is_some_and(|patterns| {
                        patterns.values().all(is_opencode_permission_action)
                    }))
            })
        })
}

fn parse_agent_jsonc(raw: &str) -> Option<Value> {
    let collect_options = jsonc_parser::CollectOptions {
        comments: jsonc_parser::CommentCollectionStrategy::AsTokens,
        tokens: true,
    };
    let parse_options = jsonc_parser::ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    let parsed = jsonc_parser::parse_to_ast(raw, &collect_options, &parse_options).ok()?;
    let is_json_space = |text: &str| {
        text.bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    };
    let mut end = 0;
    for item in parsed.tokens? {
        let range = item.range;
        if !is_json_space(&raw[end..range.start])
            || match item.token {
                // The JSONC scanner can skip checking unescaped control characters.
                Token::String(_) => raw[range.start..range.end].bytes().any(|byte| byte < b' '),
                // The AST conversion uses a string for numbers outside serde_json's range.
                Token::Number(number) => number.parse::<serde_json::Number>().is_err(),
                _ => false,
            }
        {
            return None;
        }
        end = range.end;
    }
    if !is_json_space(&raw[end..]) {
        return None;
    }
    // OpenCode uses the last matching rule, including within nested objects.
    parsed.value.map(Value::from)
}

fn validate_opencode_permissions(
    config: &mut Map<String, Value>,
    section: &str,
) -> Result<(), String> {
    if config
        .get("permission")
        .is_some_and(|permission| !is_opencode_permission(permission))
    {
        return Err(format!(
            "{section} contains invalid permission rules when using an LLM provider"
        ));
    }
    if let Some(tools) = config.get_mut("tools") {
        let invalid_tools =
            || format!("{section} must map legacy tools to booleans when using an LLM provider");
        let tools = tools.as_object_mut().ok_or_else(invalid_tools)?;
        for value in tools.values_mut() {
            let Value::Bool(enabled) = value else {
                return Err(invalid_tools());
            };
            // OpenCode merges permission over legacy tools in their original order.
            // Removing a key can move a later allow behind a matching deny.
            *enabled = false;
        }
    }
    Ok(())
}

fn opencode_user_config(command: &Command) -> Result<Map<String, Value>, String> {
    const SOURCE: &str = "OPENCODE_CONFIG_CONTENT";
    let Some(raw) = child_env(command, SOURCE).filter(|value| !value.is_empty()) else {
        return Ok(Map::new());
    };
    let Some(Value::Object(mut config)) = raw.to_str().and_then(parse_agent_jsonc) else {
        return Err(format!(
            "{SOURCE} must be a JSONC object when using an LLM provider"
        ));
    };
    validate_opencode_permissions(&mut config, SOURCE)?;
    for key in ["agent", "mode"] {
        let Some(agents) = config.get_mut(key) else {
            continue;
        };
        let agents = agents.as_object_mut().ok_or_else(|| {
            format!("{SOURCE}.{key} must be an object when using an LLM provider")
        })?;
        for (name, agent) in agents.iter_mut() {
            let section = format!("{SOURCE}.{key}.{name}");
            let agent = agent
                .as_object_mut()
                .ok_or_else(|| format!("{section} must be an object when using an LLM provider"))?;
            validate_opencode_permissions(agent, &section)?;
            if agent.get("disable").is_some_and(|v| !v.is_boolean()) {
                return Err(format!(
                    "{section}.disable must be a boolean when using an LLM provider"
                ));
            }
            if agent.get("hidden").is_some_and(|v| !v.is_boolean()) {
                return Err(format!(
                    "{section}.hidden must be a boolean when using an LLM provider"
                ));
            }
            if agent
                .get("mode")
                .is_some_and(|v| !matches!(v.as_str(), Some("primary" | "subagent" | "all")))
            {
                return Err(format!(
                    "{section}.mode must be primary, subagent, or all when using an LLM provider"
                ));
            }
            agent.retain(|field, value| match field.as_str() {
                "permission" => true,
                "tools" => value.as_object().is_some_and(|tools| !tools.is_empty()),
                "disable" | "hidden" => value.is_boolean(),
                "mode" => matches!(value.as_str(), Some("primary" | "subagent" | "all")),
                "description" => value.is_string(),
                _ => false,
            });
        }
        // In OpenCode, any entry under legacy `mode` promotes the named agent to `primary`
        // even without explicit permission or tools rules, so retain empty mode entries.
        if key == "agent" {
            agents.retain(|_, agent| agent.as_object().is_some_and(|agent| !agent.is_empty()));
        }
    }
    config.retain(|key, value| match key.as_str() {
        "permission" => true,
        "formatter" | "lsp" | "snapshot" => value.is_boolean(),
        "username" => value.is_string(),
        "tool_output" => value.as_object_mut().is_some_and(|limits| {
            limits.retain(|key, value| {
                matches!(key.as_str(), "max_lines" | "max_bytes")
                    && value.as_u64().is_some_and(|limit| limit > 0)
            });
            !limits.is_empty()
        }),
        "tools" | "agent" | "mode" => value.as_object().is_some_and(|object| !object.is_empty()),
        _ => false,
    });
    Ok(config)
}

fn qoder_protected_flag(arg: &str) -> bool {
    let flag = arg.split_once('=').map_or(arg, |(name, _)| name);
    matches!(flag, "--config-dir" | "--settings" | "--model" | "-m" | "--context-window")
}

fn qoder_effort_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

// Qoder ACP reloads the user/project settings when opening a session and
// drops the CLI --settings overlay. Keep provider settings lease-local while
// letting Qoder itself handle login and session history in their usual dirs.
fn link_qoder_resources(source: &std::path::Path, profile: &std::path::Path) -> Result<(), String> {
    for name in [".auth", "projects", "skills", "agents", "commands", "plugins"] {
        let target = source.join(name);
        // A login-only profile may not have a projects directory yet. Otherwise
        // the first transcript would disappear when the proxy lease is revoked.
        if name == "projects" && source.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("Cannot prepare Qoder session history: {e}"))?;
        }
        if !target.is_dir() {
            continue;
        }
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(&target, profile.join(name));
        #[cfg(windows)]
        let result = std::os::windows::fs::symlink_dir(&target, profile.join(name));
        result.map_err(|e| format!("Cannot link Qoder {name} into the session profile: {e}"))?;
    }
    Ok(())
}

fn prepare_qoder_settings_file(
    command: &Command,
    proxy_base: &str,
    virtual_token: &str,
    provider: &LlmProviderConfig,
    model_id: &str,
    active_model_meta: Option<&super::provider::LlmProviderModelConfig>,
    eff_ctx: Option<u64>,
) -> Result<(tempfile::TempDir, String), String> {
    let (protocol, auth_type, base_url) = match provider.protocol {
        LlmProtocol::Anthropic => ("anthropic", "api-key", proxy_base.to_string()),
        LlmProtocol::Openai | LlmProtocol::OpenaiResponses => {
            ("openai", "bearer", format!("{proxy_base}/v1"))
        }
    };
    let build_qoder_model =
        |mid: &str, meta: Option<&super::provider::LlmProviderModelConfig>| -> Value {
            let display = meta
                .map(|m| m.display_name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(mid);
            let mut obj = serde_json::Map::new();
            obj.insert("model".into(), Value::String(mid.to_string()));
            obj.insert("displayName".into(), Value::String(display.to_string()));
            let ctx = provider_context_window(provider, meta, None).or(eff_ctx);
            if let Some(ctx_val) = ctx.filter(|&n| n > 0) {
                obj.insert("contextWindow".into(), ctx_val.into());
            }
            if let Some(out_val) = meta
                .and_then(|m| m.max_output_tokens)
                .filter(|&n| n > 0)
            {
                obj.insert("maxOutputTokens".into(), out_val.into());
            }
            let mut caps = serde_json::Map::new();
            caps.insert("tools".into(), Value::Bool(true));
            if let Some(m) = meta {
                caps.insert("vision".into(), Value::Bool(m.supports_vision));
                let mut efforts: Vec<&'static str> = Vec::new();
                for lvl in &m.thinking_levels {
                    if let Some(mapped) = qoder_effort_level(lvl)
                        && !efforts.contains(&mapped)
                    {
                        efforts.push(mapped);
                    }
                }
                if !efforts.is_empty() {
                    caps.insert(
                        "thinking".into(),
                        serde_json::json!({
                            "modes": ["enabled"],
                            "requiresBudgetForEnabled": false,
                            "supportsEffort": true,
                            "supportedEffortLevels": efforts,
                        }),
                    );
                }
            }
            obj.insert("capabilities".into(), Value::Object(caps));
            Value::Object(obj)
        };

    let mut models_vec = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for m in &provider.models {
        let (clean_id, _) = strip_claude_model_context_suffix(&m.id);
        if !clean_id.is_empty() && seen.insert(clean_id.clone()) {
            models_vec.push(build_qoder_model(&clean_id, Some(m)));
        }
    }
    if seen.insert(model_id.to_string()) {
        models_vec.push(build_qoder_model(model_id, active_model_meta));
    }

    let mut settings = serde_json::json!({
        "providers": {
            "omt-proxy": {
                "type": "openai-compatible",
                "protocol": protocol,
                "authType": auth_type,
                "baseUrl": base_url,
                "apiKey": virtual_token,
                "displayName": provider.name,
                "model": model_id,
                "models": models_vec,
            }
        }
    });

    let temp = tempfile::Builder::new()
        .prefix("omt-qoder-settings-")
        .tempdir()
        .map_err(|e| format!("create Qoder settings directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("set Qoder settings dir permissions: {e}"))?;
    }
    let root = child_env(command, "QODER_CONFIG_DIR").filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            child_env(command, key).map(|home| std::path::PathBuf::from(home).join(".qoder"))
        });
    if let Some(source) = root.filter(|path| path.is_absolute()) {
        link_qoder_resources(&source, temp.path())?;
        // Apply user restrictions without copying other providers, credentials or environment.
        match std::fs::read_to_string(source.join("settings.json")) {
            Ok(raw) if !raw.trim().is_empty() => {
                let Some(Value::Object(mut user)) = parse_agent_jsonc(raw.trim_start_matches('\u{feff}')) else {
                    return Err("Cannot parse Qoder user settings.json".into());
                };
                for key in ["permissions", "sandbox", "security", "language", "compression"] {
                    if let Some(value) = user.remove(key) {
                        settings[key] = value;
                    }
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot read Qoder user settings.json: {e}")),
        }
    }
    let path = temp.path().join("settings.json");
    let serialized = serde_json::to_vec(&settings)
        .map_err(|e| format!("serialize Qoder settings: {e}"))?;
    std::fs::write(&path, serialized).map_err(|e| format!("write Qoder settings: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("set Qoder settings permissions: {e}"))?;
    }
    let path_str = temp.path()
        .to_str()
        .ok_or("Qoder settings path is not valid UTF-8")?
        .to_owned();
    Ok((temp, path_str))
}

pub(super) struct AgentLaunchConfig {
    pub env: HashMap<String, String>,
    pub args: Vec<String>,
    pub temp_agent_dir: Option<tempfile::TempDir>,
}

pub(super) fn prepare_agent_launch(
    agent_id: &str,
    proxy_base: &str,
    virtual_token: &str,
    provider: &LlmProviderConfig,
    selected_model: Option<&str>,
    command: &Command,
) -> Result<AgentLaunchConfig, String> {
    let mut temp_agent_dir = None;
    let mut args = Vec::new();

    let mut env = HashMap::new();
    for (k, v) in &provider.extra_env {
        let upper = k.trim().to_ascii_uppercase();
        if upper.is_empty()
            || crate::agent_proxy::is_proxy_key(&upper)
            || BLOCKED_EXTRA_ENV_KEYS.contains(&upper.as_str())
            || BLOCKED_EXTRA_ENV_PREFIXES
                .iter()
                .any(|p| upper.starts_with(p))
        {
            continue;
        }
        env.insert(k.trim().to_string(), v.clone());
    }

    let raw_selected = selected_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("omt-proxy/").unwrap_or(s))
        .or_else(|| {
            provider
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| provider.models.first().map(|m| m.id.as_str()));
    let (clean_model_opt, suffix_ctx) = match raw_selected {
        Some(m) if !m.trim().is_empty() => {
            let (clean, ctx) = strip_claude_model_context_suffix(m);
            (Some(clean).filter(|s| !s.is_empty()), ctx)
        }
        _ => (None, None),
    };
    let active_model_meta = clean_model_opt
        .as_deref()
        .and_then(|m| provider.find_model(m));
    let eff_ctx = provider_context_window(provider, active_model_meta, suffix_ctx);
    let eff_max_output = active_model_meta.and_then(|m| m.max_output_tokens);
    let eff_thinking = active_model_meta
        .and_then(|m| m.default_thinking_level.as_deref())
        .filter(|s| !s.is_empty());
    let configured_proxy_model = || {
        clean_model_opt
            .as_deref()
            .ok_or("The selected LLM provider needs a default_model for this agent")
    };

    match provider.protocol {
        LlmProtocol::Anthropic => {
            env.insert("ANTHROPIC_BASE_URL".into(), proxy_base.to_string());
            env.insert("ANTHROPIC_AUTH_TOKEN".into(), virtual_token.to_string());
            env.insert("ANTHROPIC_API_KEY".into(), virtual_token.to_string());
            env.entry("ENABLE_CLAUDEAI_MCP_SERVERS".into())
                .or_insert_with(|| "0".into());
            if let Some(raw) = raw_selected {
                let model_for_claude = if matches!(agent_id, "claude" | "claude-code") {
                    format_claude_model_id(provider, raw)
                } else {
                    raw.to_string()
                };
                if !model_for_claude.is_empty() {
                    env.insert("ANTHROPIC_MODEL".into(), model_for_claude);
                }
            }
            if let Some(out) = eff_max_output {
                env.entry("CLAUDE_CODE_MAX_OUTPUT_TOKENS".into())
                    .or_insert_with(|| out.to_string());
            }
            if let Some(effort) = eff_thinking {
                env.entry("CLAUDE_CODE_EFFORT_LEVEL".into())
                    .or_insert_with(|| effort.to_string());
            }
        }
        LlmProtocol::Openai | LlmProtocol::OpenaiResponses => {
            env.insert("OPENAI_BASE_URL".into(), format!("{proxy_base}/v1"));
            env.insert("OPENAI_API_KEY".into(), virtual_token.to_string());
            if let Some(ref model) = clean_model_opt {
                env.insert("OPENAI_MODEL".into(), model.clone());
            }
            if let Some(window) = eff_ctx
                && window > 0
            {
                env.insert("OMT_MAX_CONTEXT_WINDOW".into(), window.to_string());
            }
        }
    }

    match agent_id {
        "claude" | "claude-code" => {
            if let Some(window) = eff_ctx {
                env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), window.to_string());
            }
        }
        "antigravity" | "agy" => {
            if let Some(window) = eff_ctx {
                env.insert("AGY_CLI_AUTO_COMPACT_OVERRIDE".into(), window.to_string());
            }
            // --cli_dir_name isolates settings but keeps the shared conversations
            // directory, so session/load still works across provider changes.
            configured_proxy_model()?;
            if provider.extra_args.iter().any(|arg| {
                matches!(arg.split('=').next().unwrap_or("").trim_start_matches('-').replace('-', "_").as_str(),
                    "cli_dir_name" | "app_data_dir" | "gemini_dir" | "settings")
            }) {
                return Err("Antigravity provider cannot override its session settings directory".into());
            }
            let home = child_env(command, if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|v| !v.is_empty())
                .ok_or("Antigravity requires a home directory")?;
            let root = std::path::PathBuf::from(home).join(".gemini/antigravity-cli");
            std::fs::create_dir_all(&root).map_err(|e| format!("create agy config directory: {e}"))?;
            let mut builder = tempfile::Builder::new();
            builder.prefix("omt-");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let dir = builder.tempdir_in(&root)
                .map_err(|e| format!("create agy session settings: {e}"))?;
            let mut settings = match std::fs::read_to_string(root.join("settings.json")) {
                Ok(raw) if !raw.trim().is_empty() => serde_json::from_str::<Map<String, Value>>(
                    raw.trim_start_matches('\u{feff}'),
                ).map_err(|_| "Cannot parse Antigravity settings.json")?,
                Ok(_) => Map::new(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
                Err(e) => return Err(format!("read agy settings: {e}")),
            };
            settings.insert("modelProvider".into(), "gemini".into());
            settings.remove("customModelsConfig");
            std::fs::write(dir.path().join("settings.json"), Value::Object(settings).to_string())
                .map_err(|e| format!("write agy session settings: {e}"))?;
            args.push("--cli_dir_name".into());
            args.push(dir.path().file_name().unwrap().to_string_lossy().into_owned());
            env.insert("GEMINI_API_KEY".into(), virtual_token.into());
            env.insert("GOOGLE_GEMINI_BASE_URL".into(), proxy_base.into());
            temp_agent_dir = Some(dir);
        }
        "codex" => {
            let mut cfg = codex_user_config(command)?;
            let v1_base = format!("{proxy_base}/v1");
            env.insert("OPENAI_BASE_URL".into(), v1_base.clone());
            env.insert("OPENAI_API_KEY".into(), virtual_token.to_string());
            env.insert("CODEX_API_KEY".into(), virtual_token.to_string());
            env.insert("MODEL_PROVIDER".into(), "omt_proxy".into());
            cfg.insert("model_provider".into(), "omt_proxy".into());
            cfg.insert(
                "model_providers".into(),
                serde_json::json!({
                    "omt_proxy": {
                        "name": "omt_proxy",
                        "base_url": v1_base,
                        "wire_api": "responses",
                        "env_key": "OPENAI_API_KEY",
                    }
                }),
            );
            if let Some(ref model) = clean_model_opt {
                cfg.insert("model".into(), model.clone().into());
            }
            if let Some(ctx) = eff_ctx {
                cfg.insert("model_context_window".into(), ctx.into());
                let limit = cfg.get("model_auto_compact_token_limit")
                    .and_then(Value::as_u64).unwrap_or(ctx).min(ctx);
                cfg.insert("model_auto_compact_token_limit".into(), limit.into());
            }
            let codex_ctx = cfg.get("model_context_window").and_then(Value::as_u64);
            let codex_compact_limit = cfg
                .get("model_auto_compact_token_limit")
                .and_then(Value::as_u64);
            let (launcher, path) = prepare_codex_launcher(codex_ctx, codex_compact_limit)?;
            env.insert("CODEX_PATH".into(), path);
            temp_agent_dir = Some(launcher);
            if let Some(effort) = eff_thinking {
                cfg.insert("model_reasoning_effort".into(), effort.into());
            }
            env.insert("CODEX_CONFIG".into(), Value::Object(cfg).to_string());
        }
        "opencode" => {
            let mut cfg = opencode_user_config(command)?;
            let npm_pkg = match provider.protocol {
                LlmProtocol::Anthropic => "@ai-sdk/anthropic",
                LlmProtocol::Openai => "@ai-sdk/openai-compatible",
                LlmProtocol::OpenaiResponses => "@ai-sdk/openai",
            };
            let model_id = configured_proxy_model()?;
            let mut models_map = serde_json::Map::new();
            let build_oc_model = |mid: &str, meta: Option<&super::provider::LlmProviderModelConfig>| {
                let display = meta
                    .map(|m| m.display_name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(mid);
                let mut def = serde_json::json!({ "name": display });
                let ctx = provider_context_window(provider, meta, None).or(eff_ctx);
                if let Some(ctx_val) = ctx {
                    let out_lim = meta
                        .and_then(|m| m.max_output_tokens)
                        .unwrap_or_else(|| (ctx_val / 2).clamp(1, 16_384));
                    def["limit"] = serde_json::json!({
                        "context": ctx_val,
                        "output": out_lim,
                    });
                }
                if let Some(m) = meta {
                    if !m.thinking_levels.is_empty() {
                        def["reasoning"] = Value::Bool(true);
                    }
                    def["modalities"] = serde_json::json!({
                        "input": if m.supports_vision { vec!["text", "image"] } else { vec!["text"] },
                        "output": ["text"],
                    });
                }
                def
            };
            for m in &provider.models {
                let (clean_id, _) = strip_claude_model_context_suffix(&m.id);
                if !clean_id.is_empty() {
                    models_map.insert(clean_id.clone(), build_oc_model(&clean_id, Some(m)));
                }
            }
            if !models_map.contains_key(model_id) {
                models_map.insert(model_id.to_string(), build_oc_model(model_id, active_model_meta));
            }
            cfg.insert("enabled_providers".into(), serde_json::json!(["omt-proxy"]));
            cfg.insert(
                "provider".into(),
                serde_json::json!({
                    "omt-proxy": {
                        "npm": npm_pkg,
                        "name": provider.name,
                        "options": {
                            "baseURL": format!("{proxy_base}/v1"),
                            "apiKey": virtual_token,
                        },
                        "models": Value::Object(models_map),
                    }
                }),
            );
            cfg.insert("model".into(), format!("omt-proxy/{model_id}").into());
            let config = Value::Object(cfg).to_string();
            if config.contains("{env:") || config.contains("{file:") {
                return Err(
                    "OPENCODE_CONFIG_CONTENT cannot expand environment variables or files when using an LLM provider"
                        .into(),
                );
            }
            env.insert("OPENCODE_CONFIG_CONTENT".into(), config);
        }
        "pi" => {
            if provider
                .extra_args
                .iter()
                .any(|arg| pi_proxy_flag(arg).is_some())
            {
                return Err(
                    "Pi provider extra_args cannot override --agent-dir, --session-dir, or --model"
                        .into(),
                );
            }
            let model = configured_proxy_model()?;
            let (dir, sessions_dir) = prepare_pi_overlay(
                proxy_base,
                provider,
                model,
                eff_ctx.unwrap_or(200_000),
                command,
                &env,
            )?;
            let dir_path = dir
                .path()
                .to_str()
                .ok_or("Pi overlay path is not valid UTF-8")?;
            env.insert("PI_CODING_AGENT_DIR".into(), dir_path.into());
            env.insert("PI_ACP_MODEL".into(), format!("omt-proxy/{model}"));
            let sessions_path = pi_config_path(&sessions_dir)?;
            for key in PI_SESSION_DIR_KEYS {
                env.insert(key.into(), sessions_path.clone());
            }
            temp_agent_dir = Some(dir);
        }
        "qoder" | "qodercli" | "qcoder" => {
            if provider.extra_args.iter().any(|arg| qoder_protected_flag(arg)) {
                return Err(
                    "Qoder provider extra_args cannot override --config-dir, --settings, --model or --context-window".into(),
                );
            }
            let model_id = configured_proxy_model()?;
            let (dir, profile_path) = prepare_qoder_settings_file(
                command,
                proxy_base,
                virtual_token,
                provider,
                model_id,
                active_model_meta,
                eff_ctx,
            )?;
            args.push("--config-dir".into());
            args.push(profile_path);
            args.push("--model".into());
            args.push(format!("omt-proxy/{model_id}"));
            if let Some(window) = eff_ctx {
                args.push("--context-window".into());
                args.push(window.to_string());
            }
            if let Some(effort) = eff_thinking.and_then(|lvl| {
                let norm = lvl.trim().to_ascii_lowercase();
                if norm == "none" {
                    Some("none")
                } else {
                    qoder_effort_level(&norm)
                }
            }) {
                args.push("--reasoning-effort".into());
                args.push(effort.into());
            }
            temp_agent_dir = Some(dir);
        }
        _ => {}
    }

    Ok(AgentLaunchConfig {
        env,
        args,
        temp_agent_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn qoder_profile_links_resources_without_changing_user_settings() {
        let source = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("settings.json"), "{}").unwrap();
        link_qoder_resources(source.path(), profile.path()).unwrap();
        std::fs::write(profile.path().join("projects/record"), "keep").unwrap();
        assert_eq!(std::fs::read_to_string(source.path().join("projects/record")).unwrap(), "keep");
        assert!(!profile.path().join("settings.json").exists());
        drop(profile);
        assert!(source.path().join("projects/record").exists());
        assert!(qoder_protected_flag("--config-dir=test"));
    }

    #[test]
    fn working_context_reaches_every_builtin_agent() {
        let home = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("agent");
        cmd.current_dir(home.path()).env("HOME", home.path()).env("USERPROFILE", home.path())
            .env("PI_CODING_AGENT_DIR", home.path().join("pi"))
            .env("CODEX_CONFIG", r#"{"model_auto_compact_token_limit":900000}"#);
        for protocol in ["anthropic", "openai"] {
            for (effective, fallback) in [(Some(409600), 1048576), (None, 409600)] {
                let provider: LlmProviderConfig = serde_json::from_value(serde_json::json!({
                    "id":"test","name":"test","protocol":protocol,
                    "base_url":"http://127.0.0.1:1","api_key":"test","default_model":"deepseek",
                    "max_context_window":fallback,
                    "models":[{"id":"deepseek","context_window":1048576,
                        "effective_context_window":effective,"max_output_tokens":131072}]
                })).unwrap();
                for agent in ["claude", "codex", "antigravity", "agy", "pi", "opencode", "qoder"] {
                    let launch = prepare_agent_launch(agent, "http://127.0.0.1:2", "test", &provider, None, &cmd).unwrap();
                    let env = &launch.env;
                    let parse = |key: &str| serde_json::from_str::<Value>(&env[key]).unwrap();
                    let file = |path: &std::path::Path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
                    let window = match agent {
                        "claude" => env["CLAUDE_CODE_AUTO_COMPACT_WINDOW"].parse().unwrap(),
                        "agy" | "antigravity" => env["AGY_CLI_AUTO_COMPACT_OVERRIDE"].parse().unwrap(),
                        "codex" => {
                            let config = parse("CODEX_CONFIG");
                            assert_eq!(config["model_auto_compact_token_limit"], 409600);
                            let launcher = std::fs::read_to_string(&env["CODEX_PATH"]).unwrap();
                            assert!(
                                launcher.contains("-c model_context_window=409600"),
                                "codex launcher missing context window override: {launcher}"
                            );
                            assert!(
                                launcher.contains("-c model_auto_compact_token_limit=409600"),
                                "codex launcher missing auto compact limit override: {launcher}"
                            );
                            config["model_context_window"].as_u64().unwrap()
                        }
                        "pi" => file(&std::path::Path::new(&env["PI_CODING_AGENT_DIR"]).join("models.json"))
                            ["providers"]["omt-proxy"]["models"][0]["contextWindow"].as_u64().unwrap(),
                        "opencode" => parse("OPENCODE_CONFIG_CONTENT")["provider"]["omt-proxy"]
                            ["models"]["deepseek"]["limit"]["context"].as_u64().unwrap(),
                        "qoder" => {
                            assert!(launch.args.windows(2).any(|pair| pair == ["--context-window", "409600"]));
                            file(&std::path::Path::new(&launch.args[1]).join("settings.json"))["providers"]["omt-proxy"]
                                ["models"][0]["contextWindow"].as_u64().unwrap()
                        }
                        _ => unreachable!(),
                    };
                    assert_eq!(window, 409600, "{agent} {protocol} {effective:?}");
                }
            }
        }
    }

    #[test]
    fn agent_json_config_preserves_non_routing_settings() {
        let mut provider: LlmProviderConfig = serde_json::from_value(serde_json::json!({
            "id": "acceptance",
            "name": "Acceptance",
            "base_url": "http://127.0.0.1:1",
            "api_key": "fixture-only",
            "default_model": "acceptance-model",
        }))
        .unwrap();
        let mut command = Command::new("agent");
        command.env(
            "CODEX_CONFIG",
            r#"{"model":"other","model_provider":"other","model_context_window":123456,
                "model_providers":{"other":{"experimental_bearer_token":"native-credential"}},
                "tui":{"show_tooltips":false,"unused":"native-credential"},
                "tool_output_token_limit":567,"approval_policy":"never"}"#,
        );
        let launch_config = |agent: &str, key: &str, provider: &LlmProviderConfig| {
            let launch = prepare_agent_launch(
                agent,
                "http://127.0.0.1:2",
                "fixture-token",
                provider,
                None,
                &command,
            )
            .unwrap();
            assert!(!launch.env[key].contains("native-credential"));
            serde_json::from_str::<Value>(&launch.env[key]).unwrap()
        };
        let cfg = launch_config("codex", "CODEX_CONFIG", &provider);
        assert_eq!(cfg["model"], "acceptance-model");
        assert_eq!(cfg["model_provider"], "omt_proxy");
        assert_eq!(cfg["model_providers"].as_object().unwrap().len(), 1);
        assert_eq!(cfg["model_context_window"], 123456);
        assert_eq!(cfg["tool_output_token_limit"], 567);
        assert_eq!(cfg["tui"], serde_json::json!({"show_tooltips": false}));
        assert!(cfg.get("approval_policy").is_none());

        provider.default_model = Some("acceptance-model[1m]".into());
        let cfg = launch_config("codex", "CODEX_CONFIG", &provider);
        assert_eq!(cfg["model_context_window"], 1_000_000);
        provider.max_context_window = Some(456789);
        let cfg = launch_config("codex", "CODEX_CONFIG", &provider);
        assert_eq!(cfg["model_context_window"], 456789);

        command.env(
            "OPENCODE_CONFIG_CONTENT",
            r#"{
                // Preserve the user settings and their rule order.
                "model":"native/default","small_model":"native/small","disabled_providers":["omt-proxy"],
                "provider":{"native":{"options":{"apiKey":"native-credential"}}},
                "plugin":["native-credential",],
                "username":"https://fixture.invalid/*user*/",
                "tools":{"websearch":false,"read":false,"bash":true},
                "permission":{
                    "web*":"ask","webfetch":"deny", /* block native fetch */
                    "bash":{"echo allowed":"allow","echo *":"deny","git status":"allow",},
                },
                "agent":{
                    "build":{
                        "model":"native/default","prompt":"{file:native-credential}",
                        "options":{"baseURL":"http://127.0.0.1:1"},
                        "tools":{"read":true,"websearch":false},
                        "permission":{"bash":{"*":"deny","git status":"allow"},"webfetch":"deny"},
                    },
                    "plan":{"prompt":"{env:native-credential}"},
                },
                "mode":{"plan":{"prompt":"{env:native-credential}","permission":"deny"}},
                "tool_output":{"max_lines":11,"unused":"native-credential"},
            } // Closing comments are valid."#,
        );
        let launch = prepare_agent_launch(
            "opencode",
            "http://127.0.0.1:2",
            "fixture-token",
            &provider,
            None,
            &command,
        )
        .unwrap();
        assert!(!launch.env["OPENCODE_CONFIG_CONTENT"].contains("native-credential"));
        let cfg: Value = serde_json::from_str(&launch.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(cfg["model"], "omt-proxy/acceptance-model");
        assert!(cfg.get("small_model").is_none());
        assert!(cfg.get("disabled_providers").is_none());
        assert!(cfg.get("plugin").is_none());
        assert_eq!(cfg["provider"].as_object().unwrap().len(), 1);
        assert_eq!(
            cfg["provider"]["omt-proxy"]["options"],
            serde_json::json!({"baseURL": "http://127.0.0.1:2/v1", "apiKey": "fixture-token"})
        );
        assert_eq!(cfg["username"], "https://fixture.invalid/*user*/");
        assert!(
            launch.env["OPENCODE_CONFIG_CONTENT"]
                .contains(r#""tools":{"websearch":false,"read":false,"bash":false}"#)
        );
        assert!(launch.env["OPENCODE_CONFIG_CONTENT"].contains(
            r#""permission":{"web*":"ask","webfetch":"deny","bash":{"echo allowed":"allow","echo *":"deny","git status":"allow"}}"#
        ));
        assert!(launch.env["OPENCODE_CONFIG_CONTENT"].contains(
            r#""agent":{"build":{"tools":{"read":false,"websearch":false},"permission":{"bash":{"*":"deny","git status":"allow"},"webfetch":"deny"}}}"#
        ));
        assert_eq!(
            cfg["mode"],
            serde_json::json!({"plan":{"permission":"deny"}})
        );
        assert_eq!(cfg["tool_output"], serde_json::json!({"max_lines": 11}));

        for raw in [
            r#"{"username":"{env:fixture}"}"#,
            r#"{"username":"{file:fixture}"}"#,
            r#"{"permission":{"bash":{"\u007bfile:fixture}":"deny",},}}"#,
            r#"{"agent":{"build":{"permission":{"bash":{"{env:fixture}":"deny"}}}}}"#,
        ] {
            command.env("OPENCODE_CONFIG_CONTENT", raw);
            let error = prepare_agent_launch(
                "opencode",
                "http://127.0.0.1:2",
                "fixture-token",
                &provider,
                None,
                &command,
            )
            .err();
            assert_eq!(
                error.as_deref(),
                Some(
                    "OPENCODE_CONFIG_CONTENT cannot expand environment variables or files when using an LLM provider"
                )
            );
        }
    }

    #[test]
    fn invalid_agent_json_reports_only_the_variable_name() {
        let mut command = Command::new("agent");
        for raw in [
            r#"["native-credential"]"#,
            r#"{"api_key":"native-credential",}"#,
            r#"{"api_key":/* comment */"native-credential"}"#,
        ] {
            command.env("CODEX_CONFIG", raw);
            assert_eq!(
                codex_user_config(&command).unwrap_err(),
                "CODEX_CONFIG must be a JSON object when using an LLM provider"
            );
        }
        command.env("CODEX_CONFIG", "");
        assert!(codex_user_config(&command).unwrap().is_empty());

        let deep = format!(r#"{{"ignored":{}0{}}}"#, "[".repeat(520), "]".repeat(520));
        for raw in [
            r#"["native-credential"]"#,
            r#"{"username":"native-credential" /* unterminated }"#,
            r#"{"formatter":false "snapshot":false}"#,
            r#"{formatter:false}"#,
            r#"{"username":'native-credential'}"#,
            "{\"username\":\"not escaped\nline break\"}",
            "{\u{00a0}\"formatter\":false}",
            r#"{"username":1e400}"#,
            r#"{"tool_output":{"max_lines":0x15}}"#,
            &deep,
        ] {
            command.env("OPENCODE_CONFIG_CONTENT", raw);
            assert_eq!(
                opencode_user_config(&command).err().as_deref(),
                Some("OPENCODE_CONFIG_CONTENT must be a JSONC object when using an LLM provider")
            );
        }
        command.env("OPENCODE_CONFIG_CONTENT", "");
        assert!(opencode_user_config(&command).unwrap().is_empty());
    }

    #[test]
    fn opencode_preserves_native_permission_forms_and_rejects_invalid_rules() {
        let mut command = Command::new("opencode");
        for permission in [
            r#""deny""#,
            r#""ask""#,
            r#""allow""#,
            r#"{}"#,
            r#"{"bash":{}}"#,
            r#"{"bash":{"git status":"deny","*":"allow"}}"#,
        ] {
            let raw = format!(r#"{{"permission":{permission}}}"#);
            command.env("OPENCODE_CONFIG_CONTENT", &raw);
            let config = opencode_user_config(&command).unwrap();
            assert_eq!(serde_json::to_string(&config).unwrap(), raw);
        }
        command.env(
            "OPENCODE_CONFIG_CONTENT",
            r#"{"permission":{"webfetch":"allow","*":"ask","webfetch":"deny","bash":{"git status":"deny","*":"deny","git status":"allow"}}}"#,
        );
        let config = opencode_user_config(&command).unwrap();
        assert_eq!(
            serde_json::to_string(&config).unwrap(),
            r#"{"permission":{"webfetch":"deny","*":"ask","bash":{"git status":"allow","*":"deny"}}}"#
        );

        for permission in [
            r#""native-credential""#,
            r#"false"#,
            r#"null"#,
            r#"["allow"]"#,
            r#"{"webfetch":{"*":"deny"}}"#,
            r#"{"bash":{"*":{"*":"deny"}}}"#,
            r#"{"bash":{"*":false}}"#,
            r#"{"webfetch":"deny","bash":"native-credential"}"#,
        ] {
            command.env(
                "OPENCODE_CONFIG_CONTENT",
                format!(r#"{{"permission":{permission}}}"#),
            );
            assert_eq!(
                opencode_user_config(&command).err().as_deref(),
                Some(
                    "OPENCODE_CONFIG_CONTENT contains invalid permission rules when using an LLM provider"
                )
            );
        }
    }

    #[test]
    fn opencode_keeps_legacy_tool_order_without_granting_access() {
        let mut command = Command::new("opencode");
        command.env(
            "OPENCODE_CONFIG_CONTENT",
            r#"{"tools":{"webfetch":true,"web*":false,"write":true,"e*":false,"patch":false,"edit":true},"permission":{"*":"deny","webfetch":"allow","edit":{}}}"#,
        );
        assert_eq!(
            serde_json::to_string(&opencode_user_config(&command).unwrap()).unwrap(),
            r#"{"tools":{"webfetch":false,"web*":false,"write":false,"e*":false,"patch":false,"edit":false},"permission":{"*":"deny","webfetch":"allow","edit":{}}}"#
        );
        command.env("OPENCODE_CONFIG_CONTENT", r#"{"tools":{"bash":true}}"#);
        assert_eq!(
            opencode_user_config(&command).unwrap()["tools"],
            serde_json::json!({"bash": false})
        );

        for tools in [r#"[]"#, r#"null"#, r#"{"read":false,"bash":"allow"}"#] {
            command.env("OPENCODE_CONFIG_CONTENT", format!(r#"{{"tools":{tools}}}"#));
            assert_eq!(
                opencode_user_config(&command).unwrap_err(),
                "OPENCODE_CONFIG_CONTENT must map legacy tools to booleans when using an LLM provider"
            );
        }
    }

    #[test]
    fn opencode_rejects_invalid_permissions_for_a_named_agent() {
        let mut command = Command::new("opencode");
        for (config, error) in [
            (
                r#"{"agent":{"build":{"permission":{"webfetch":false}}}}"#,
                "contains invalid permission rules",
            ),
            (
                r#"{"agent":{"build":{"tools":{"webfetch":"deny"}}}}"#,
                "must map legacy tools to booleans",
            ),
            (r#"{"agent":{"build":false}}"#, "must be an object"),
        ] {
            command.env("OPENCODE_CONFIG_CONTENT", config);
            assert_eq!(
                opencode_user_config(&command).unwrap_err(),
                format!("OPENCODE_CONFIG_CONTENT.agent.build {error} when using an LLM provider")
            );
        }
    }

    #[test]
    fn opencode_preserves_agent_disable_mode_and_legacy_mode_entries() {
        let mut command = Command::new("opencode");
        command.env(
            "OPENCODE_CONFIG_CONTENT",
            serde_json::json!({
                "agent": {
                    "build": { "disable": true, "model": "ignored/model", "permission": { "read": "deny" } },
                    "scratch": { "mode": "subagent", "hidden": true, "permission": { "read": "deny" } }
                },
                "mode": {
                    "explore": { "disable": true, "permission": { "read": "deny" } },
                    "custom_primary": { "description": "Primary mode" }
                }
            })
            .to_string(),
        );
        let filtered = opencode_user_config(&command).unwrap();
        assert_eq!(filtered["agent"]["build"]["disable"], true);
        assert!(filtered["agent"]["build"].get("model").is_none());
        assert_eq!(filtered["agent"]["scratch"]["mode"], "subagent");
        assert_eq!(filtered["agent"]["scratch"]["hidden"], true);
        assert_eq!(filtered["mode"]["explore"]["disable"], true);
        assert_eq!(filtered["mode"]["custom_primary"]["description"], "Primary mode");
    }

}

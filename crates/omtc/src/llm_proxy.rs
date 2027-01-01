//! Local LLM Provider configuration & zero-secret-leak HTTP proxy for `omtc` (v5.4.0).
//!
//! Provider profiles live in ~/.omt/llm-providers.json.
//!
//! Security model:
//! - Real upstream API keys NEVER enter ACP agent child processes (not in env,
//!   not in argv, not in temp settings files).
//! - `omtc` binds an ephemeral loopback HTTP proxy (`127.0.0.1:0`), mints a
//!   random per-session virtual token bound to `(session_id, provider_id)`, and
//!   hands the agent only `http://127.0.0.1:<port>` + the virtual token.
//! - On every request, the proxy verifies the virtual token in constant time,
//!   strips agent auth headers, injects the real upstream credential in memory,
//!   and streams the response (including SSE) back chunk-by-chunk.
//! - Killing/exiting the ACP session immediately revokes the virtual token.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(test)]
use tokio::io::AsyncBufReadExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

mod agent_config;
mod gemini;
mod provider;
mod http_body;
mod http_error;
use http_error::{request_error, write_simple_error, write_upstream_error};
use http_body::{read_bounded_line, read_chunked_body};

#[cfg(all(test, unix))]
use agent_config::prepare_pi_agent_dir_overlay;
use agent_config::{
    AgentLaunchConfig, prepare_agent_launch, provider_context_window,
};
pub(crate) use agent_config::{
    configure_pi_proxy_args, effective_default_model_for_agent, strip_proxy_env,
};
use provider::{
    base_url_has_api_version_suffix, normalize_custom_headers, strip_claude_model_context_suffix,
};
pub(crate) use provider::{
    LlmProtocol, LlmProviderConfig, LlmProviderDetailInfo, LlmProviderPublicInfo,
    LlmProviderTestResult, UpsertLlmProviderInput, default_providers_path, delete_provider_at,
    discover_detail_providers, discover_public_providers, discover_public_providers_for_agent,
    export_providers_at, import_providers_at, is_safe_agent_env_passthrough, load_providers_from,
    resolve_provider_for_agent, save_providers_to, test_provider_connection, upsert_provider_at,
    validate_provider_base_url, validate_provider_id,
};
#[cfg(test)]
use provider::{
    LlmProviderModelConfig, provider_matches_agent,
};

const MAX_REQ_HEADER_BYTES: usize = 64 * 1024;
const RESP_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REQ_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_UPSTREAM_READ_TIMEOUT_SECS: u64 = 120;

struct ProxySessionLease {
    http: reqwest::Client,
    session_id: String,
    agent_id: String,
    selected_model: Option<String>,
    provider: LlmProviderConfig,
    gemini_usage: Option<gemini::UsageSlot>,
    _temp_agent_dir: Option<tempfile::TempDir>,
}

struct ResolvedProxyLease {
    provider: LlmProviderConfig,
    session_id: String,
    agent_id: String,
    selected_model: Option<String>,
    gemini_usage: Option<gemini::UsageSlot>,
    http: reqwest::Client,
}

fn expand_session_headers(
    provider: &mut LlmProviderConfig,
    session_id: &str,
) -> Result<(), String> {
    provider.custom_headers = normalize_custom_headers(&provider.custom_headers);
    for (name, value) in &mut provider.custom_headers {
        if value.contains("{{session_id}}") {
            let expanded = value.replace("{{session_id}}", session_id);
            reqwest::header::HeaderValue::from_str(&expanded)
                .map_err(|_| format!("Invalid session ID for provider header {name}"))?;
            *value = expanded;
        }
    }
    Ok(())
}

fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.host_str().is_some_and(|host| {
        host.trim_end_matches('.') == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
    })
}

pub(crate) struct AgentProxyBinding {
    pub(crate) routed_model: Option<String>,
    pub(crate) token: String,
    pub(crate) env: HashMap<String, String>,
    pub(crate) args: Vec<String>,
}

fn upstream_client(read_timeout: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(read_timeout)
        // A redirect could forward upstream credentials to another origin.
        .redirect(reqwest::redirect::Policy::none())
}

pub(crate) struct LlmProxy {
    read_timeout: Duration,
    port: u16,
    leases: Arc<Mutex<HashMap<String, ProxySessionLease>>>,
}

static GLOBAL_LLM_PROXY: OnceLock<tokio::sync::OnceCell<Arc<LlmProxy>>> = OnceLock::new();

impl LlmProxy {
    pub(crate) fn gemini_usage(&self, token: &str) -> Option<serde_json::Value> {
        let leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let slot = leases.get(token)?.gemini_usage.as_ref()?;
        Some(slot.snapshot())
    }

    pub async fn global() -> Result<Arc<Self>, String> {
        let cell = GLOBAL_LLM_PROXY.get_or_init(tokio::sync::OnceCell::new);
        cell.get_or_try_init(Self::start).await.map(Arc::clone)
    }

    pub async fn start() -> Result<Arc<Self>, String> {
        let seconds = std::env::var("OMT_LLM_PROXY_READ_TIMEOUT_SECS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|seconds| (1..=3600).contains(seconds))
            .unwrap_or(DEFAULT_UPSTREAM_READ_TIMEOUT_SECS);
        Self::start_with_read_timeout(Duration::from_secs(seconds)).await
    }

    async fn start_with_read_timeout(read_timeout: Duration) -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind local LLM proxy: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local LLM proxy addr: {e}"))?
            .port();
        let leases: Arc<Mutex<HashMap<String, ProxySessionLease>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let http_local = upstream_client(read_timeout)
            .no_proxy()
            .build()
            .map_err(|e| format!("init LLM proxy local HTTP client: {e}"))?;

        let leases_bg = Arc::clone(&leases);
        let conn_sem = Arc::new(tokio::sync::Semaphore::new(64));
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::debug!(%err, "LLM proxy accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let leases_c = Arc::clone(&leases_bg);
                let http_local_c = http_local.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) =
                        handle_proxy_conn(stream, leases_c, http_local_c).await
                    {
                        tracing::debug!(%err, "LLM proxy connection ended");
                    }
                });
            }
        });

        tracing::info!(port, "omtc local LLM provider proxy listening on 127.0.0.1");
        Ok(Arc::new(Self { port, leases, read_timeout }))
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Bind a virtual token and prepare the child environment. Revoke by token on teardown.
    pub fn bind_session_lease_for_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        mut provider: LlmProviderConfig,
        selected_model: Option<&str>,
        command: &Command,
    ) -> Result<AgentProxyBinding, String> {
        expand_session_headers(&mut provider, session_id)?;
        let virtual_token = mint_virtual_token()?;
        let proxy_base = self.base_url();
        let agent_norm = agent_id.trim().to_ascii_lowercase();
        let AgentLaunchConfig {
            env,
            mut args,
            temp_agent_dir,
        } = prepare_agent_launch(
            &agent_norm,
            &proxy_base,
            &virtual_token,
            &provider,
            selected_model,
            command,
        )?;

        let routed_model = if matches!(agent_norm.as_str(), "antigravity" | "agy") {
            let model = effective_default_model_for_agent(&provider, &agent_norm)
                .ok_or("Antigravity needs a default provider model")?;
            provider.default_model = Some(model.clone());
            Some(model)
        } else {
            None
        };
        let http = crate::agent_proxy::client(&agent_norm, upstream_client(self.read_timeout))?;
        args.extend(provider.extra_args.iter().cloned());
        {
            let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                virtual_token.clone(),
                ProxySessionLease {
                    http,
                    session_id: session_id.to_string(),
                    gemini_usage: routed_model.as_ref().map(|_| gemini::UsageSlot::default()),
                    agent_id: agent_norm,
                    selected_model: selected_model
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    provider,
                    _temp_agent_dir: temp_agent_dir,
                },
            );
        }

        Ok(AgentProxyBinding {
            routed_model,
            token: virtual_token,
            env,
            args,
        })
    }

    pub fn revoke_token(&self, token: &str) {
        let lease = self
            .leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
        drop(lease);
    }

    // Qoder reads its model catalog, limits and launch flags only at startup.
    // A change confined to upstream routing can reuse the running process.
    pub(crate) fn can_reuse_qoder_profile(&self, token: &str, next: &LlmProviderConfig) -> bool {
        let leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lease) = leases.get(token) else { return false };
        let old = &lease.provider;
        lease.agent_id == "qoder"
            && old.protocol == next.protocol
            && old.default_model == next.default_model
            && old.models == next.models
            && old.max_context_window == next.max_context_window
            && old.extra_args == next.extra_args
            && old.extra_env == next.extra_env
    }

    /// Hot-swap the upstream provider bound to an active virtual token only when
    /// protocol, child extra_args, child extra_env, and max_context_window are
    /// compatible. Returns the previous provider config so callers can roll back
    /// if a follow-up model RPC fails.
    pub fn update_lease_provider_if_compatible(
        &self,
        token: &str,
        mut provider: LlmProviderConfig,
    ) -> Result<LlmProviderConfig, String> {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lease) = guard.get_mut(token) else {
            return Err("Active LLM proxy lease expired; retry switching provider.".into());
        };
        if matches!(lease.agent_id.as_str(), "antigravity" | "agy") {
            return Err("Antigravity requires session/load to change provider".into());
        }
        if lease.provider.protocol != provider.protocol {
            return Err(format!(
                "Cannot hot-swap provider protocol ({} -> {}) without session/load restart.",
                lease.provider.protocol.as_str(),
                provider.protocol.as_str()
            ));
        }
        let old = &lease.provider;
        let restart_on_model_or_ctx_change = omt_common::acp_agents::BuiltinAcpAgent::from_id(
            &lease.agent_id,
        )
        .is_some_and(|agent| {
            matches!(
                agent.spec().llm_proxy_model_policy,
                omt_common::acp_agents::AcpLlmProxyModelPolicy::RestartOnModelOrContextChange
            )
        });
        // These limits live in process settings, including non-default models
        // selectable inside Pi, Qoder and OpenCode.
        let windows = |p: &LlmProviderConfig| {
            let default = p.default_model.as_deref().or_else(|| p.models.first().map(|m| m.id.as_str()));
            let primary = provider_context_window(p, default.and_then(|id| p.find_model(id)),
                default.and_then(|id| strip_claude_model_context_suffix(id).1));
            let models = p.models.iter()
                .filter(|_| restart_on_model_or_ctx_change)
                .map(|m| (m.id.clone(), provider_context_window(p, Some(m), None)))
                .collect::<std::collections::BTreeMap<_, _>>();
            (primary, models)
        };
        if windows(old) != windows(&provider) {
            return Err("Changed context limits require reloading the agent.".into());
        }
        if restart_on_model_or_ctx_change && effective_default_model_for_agent(old, &lease.agent_id)
            != effective_default_model_for_agent(&provider, &lease.agent_id)
        {
            return Err("Target provider requires a different startup model or context window; start a new session to apply it.".into());
        }
        if lease.provider.extra_args != provider.extra_args
            || lease.provider.extra_env != provider.extra_env
            || lease.provider.max_context_window != provider.max_context_window
            || (lease.provider.default_model.is_some() && provider.default_model.is_none())
        {
            return Err(
                "Target provider requires different process environment, default model, context window, or CLI flags; start a new session to apply it."
                    .into(),
            );
        }
        expand_session_headers(&mut provider, &lease.session_id)?;
        let prev = std::mem::replace(&mut lease.provider, provider);
        Ok(prev)
    }

    pub fn restore_lease_provider(&self, token: &str, provider: LlmProviderConfig) -> bool {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lease) = guard.get_mut(token) {
            lease.provider = provider;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn update_lease_provider(&self, token: &str, provider: LlmProviderConfig) -> bool {
        self.update_lease_provider_if_compatible(token, provider)
            .is_ok()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn revoke_session(&self, session_id: &str) {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, lease| lease.session_id != session_id);
    }
}

fn mint_virtual_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| "CSPRNG unavailable for LLM proxy token".to_string())?;
    Ok(format!("omt-llm-{}", hex::encode(bytes)))
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn lookup_lease(
    leases: &Arc<Mutex<HashMap<String, ProxySessionLease>>>,
    candidate: &str,
) -> Option<ResolvedProxyLease> {
    let guard = leases.lock().unwrap_or_else(|e| e.into_inner());
    for (tok, lease) in guard.iter() {
        if ct_eq_str(tok, candidate) {
            return Some(ResolvedProxyLease {
                provider: lease.provider.clone(),
                session_id: lease.session_id.clone(),
                agent_id: lease.agent_id.clone(),
                selected_model: lease.selected_model.clone(),
                gemini_usage: lease.gemini_usage.clone(),
                http: lease.http.clone(),
            });
        }
    }
    None
}

fn is_codex_openai_model_slug(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("gpt-")
        || lower.starts_with("codex-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
}

fn resolve_provider_fallback_model<'a>(
    provider: &'a LlmProviderConfig,
    selected_model: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(sel) = selected_model.map(str::trim).filter(|s| !s.is_empty())
        && (provider.models.is_empty()
            || provider.find_model(sel).is_some()
            || provider.default_model.as_deref() == Some(sel))
    {
        return Some(sel);
    }
    provider
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            provider
                .models
                .first()
                .map(|m| m.id.trim())
                .filter(|s| !s.is_empty())
        })
}

/// Rewrite agent-internal / stale rollout model slugs (e.g. `gpt-6.3-astra`
/// during pre-turn compaction of a forked OpenAI Codex rollout, or
/// `codex-auto-review` for Codex's guardian thread) to the provider's active
/// model when the requested slug is not supported by this provider.
fn rewrite_unsupported_provider_model(
    agent_id: &str,
    provider: &LlmProviderConfig,
    selected_model: Option<&str>,
    body: &mut Vec<u8>,
) {
    let Some(fallback) = resolve_provider_fallback_model(provider, selected_model) else {
        return;
    };
    let first_non_ws = body.iter().copied().find(|b| !b.is_ascii_whitespace());
    if first_non_ws != Some(b'{') {
        return;
    }
    let Ok(mut payload) = serde_json::from_slice::<serde_json::Value>(body) else {
        return;
    };
    let Some(req_model) = payload
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    if req_model == fallback {
        return;
    }
    let should_rewrite = if !provider.models.is_empty() {
        provider.find_model(req_model).is_none()
            && provider.default_model.as_deref() != Some(req_model)
    } else if agent_id == "codex" {
        req_model.eq_ignore_ascii_case("codex-auto-review")
            || (provider.protocol == LlmProtocol::Anthropic
                && is_codex_openai_model_slug(req_model)
                && !is_codex_openai_model_slug(fallback))
    } else {
        false
    };
    if !should_rewrite {
        return;
    }
    tracing::debug!(
        agent = agent_id,
        provider = %provider.id,
        requested = req_model,
        rewritten = fallback,
        "rewrote unsupported model slug to active provider model"
    );
    payload["model"] = serde_json::json!(fallback);
    if let Ok(rewritten) = serde_json::to_vec(&payload) {
        *body = rewritten;
    }
}

fn is_opencode_ai_base_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

fn opencode_session_header_value(session_id: &str) -> Option<&str> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return None;
    }
    Some(trimmed)
}

/// Forward non-hop-by-hop client request headers (such as `User-Agent`,
/// `x-opencode-session`, `anthropic-beta`, `http-referer`, `x-title`, etc.)
/// across protocol-translation bridge calls so upstream gateways that validate
/// client identity/UA do not reject bridged requests.
///
/// Strips headers that must be recomputed for the translated JSON request
/// (`content-type`, `content-length`, `accept-encoding`, `content-encoding`),
/// hop-by-hop headers, auth headers, and any header explicitly overridden in
/// `provider.custom_headers`.
/// Returns `(builder, has_opencode_session, has_anthropic_version)`.
fn apply_bridge_client_headers(
    mut req: reqwest::RequestBuilder,
    headers: &[(String, String)],
    provider: &LlmProviderConfig,
) -> (reqwest::RequestBuilder, bool, bool) {
    // Collect any dynamic hop-by-hop headers listed in `Connection: ...`.
    let mut dynamic_hop_by_hop: Vec<String> = Vec::new();
    for (key, value) in headers {
        if key.eq_ignore_ascii_case("connection") {
            for tok in value.split(',') {
                let t = tok.trim().to_ascii_lowercase();
                if !t.is_empty() && !dynamic_hop_by_hop.contains(&t) {
                    dynamic_hop_by_hop.push(t);
                }
            }
        }
    }
    let mut has_opencode_session = provider.custom_headers.contains_key("x-opencode-session");
    let mut has_anthropic_version = provider.custom_headers.contains_key("anthropic-version");
    for (key, value) in headers {
        let name = key.to_ascii_lowercase();
        if provider.custom_headers.contains_key(&name) {
            continue;
        }
        if matches!(
            name.as_str(),
            "host"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authorization"
                | "transfer-encoding"
                | "te"
                | "trailer"
                | "upgrade"
                | "content-length"
                | "content-type"
                | "accept-encoding"
                | "content-encoding"
                | "authorization"
                | "x-api-key"
                | "x-goog-api-key"
        ) || dynamic_hop_by_hop.iter().any(|h| h == &name)
        {
            continue;
        }
        has_opencode_session |= name == "x-opencode-session";
        has_anthropic_version |= name == "anthropic-version";
        req = req.header(key, value);
    }
    (req, has_opencode_session, has_anthropic_version)
}

async fn handle_proxy_conn(
    stream: TcpStream,
    leases: Arc<Mutex<HashMap<String, ProxySessionLease>>>,
    http_local: reqwest::Client,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let header_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let req_line = match tokio::time::timeout_at(
        header_deadline,
        read_bounded_line(&mut reader, MAX_REQ_HEADER_BYTES),
    )
    .await
    {
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(msg)) if msg.contains("too large") => {
            write_simple_error(reader.get_mut(), 431, "request headers too large").await;
            return Ok(());
        }
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            write_simple_error(reader.get_mut(), 408, "request header timeout").await;
            return Ok(());
        }
    };
    let mut parts = req_line.split_whitespace();
    let method_str = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    let gemini_path = raw_target.starts_with("/v1beta/models/");
    let method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
        Ok(method) => method,
        Err(_) if gemini_path => return gemini::fail(reader.get_mut(), 400, "REQUEST_READ", "Invalid HTTP method").await,
        Err(_) => return Err(format!("invalid HTTP method {method_str:?}")),
    };
    if !raw_target.starts_with('/') {
        write_simple_error(reader.get_mut(), 400, "invalid request target").await;
        return Ok(());
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut total_hdr_bytes = req_line.len();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut presented_token: Option<String> = None;

    loop {
        let remaining = MAX_REQ_HEADER_BYTES.saturating_sub(total_hdr_bytes);
        if remaining == 0 {
            request_error(reader.get_mut(), gemini_path, 431, "request headers too large").await;
            return Ok(());
        }
        let line = match tokio::time::timeout_at(
            header_deadline,
            read_bounded_line(&mut reader, remaining),
        )
        .await
        {
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(msg)) if msg.contains("too large") => {
                request_error(reader.get_mut(), gemini_path, 431, "request headers too large").await;
                return Ok(());
            }
            Ok(Err(_)) if gemini_path => return gemini::fail(reader.get_mut(), 400, "REQUEST_READ", "Invalid or incomplete Gemini request").await,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                request_error(reader.get_mut(), gemini_path, 408, "request header timeout").await;
                return Ok(());
            }
        };
        total_hdr_bytes += line.len();
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            let kl = key.to_ascii_lowercase();
            if kl == "content-length" {
                content_length = val.parse::<usize>().ok();
                continue;
            } else if kl == "transfer-encoding" {
                if val.to_ascii_lowercase().contains("chunked") {
                    is_chunked = true;
                }
                continue;
            } else if kl == "x-api-key" || kl == "x-goog-api-key" {
                presented_token = Some(val.to_string());
                continue;
            } else if kl == "authorization" {
                if let Some(rest) = val
                    .strip_prefix("Bearer ")
                    .or_else(|| val.strip_prefix("bearer "))
                {
                    presented_token = Some(rest.trim().to_string());
                }
                continue;
            } else if matches!(
                kl.as_str(),
                "host"
                    | "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "transfer-encoding"
                    | "content-length"
            ) {
                continue;
            }
            headers.push((key.to_string(), val.to_string()));
        }
    }

    let Some(token) = presented_token.as_deref() else {
        request_error(reader.get_mut(), gemini_path, 401, "missing proxy virtual token").await;
        return Ok(());
    };
    let Some(ResolvedProxyLease {
        provider,
        session_id: lease_session_id,
        agent_id: lease_agent_id,
        selected_model: lease_selected_model,
        gemini_usage: gemini_route,
        http,
    }) = lookup_lease(&leases, token)
    else {
        request_error(
            reader.get_mut(),
            gemini_path,
            401,
            "invalid or revoked proxy virtual token",
        )
        .await;
        return Ok(());
    };

    let body_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut body = if is_chunked {
        match tokio::time::timeout_at(body_deadline, read_chunked_body(&mut reader)).await {
            Ok(Ok(b)) => b,
            Ok(Err(msg)) if msg.contains("limit") || msg.contains("too large") => {
                let reason = if gemini_path { "Chunked request exceeds the proxy limit" } else { &msg };
                request_error(reader.get_mut(), gemini_path, 413, reason).await;
                return Ok(());
            }
            Ok(Err(_)) if gemini_path => return gemini::fail(reader.get_mut(), 400, "REQUEST_READ", "Invalid or incomplete Gemini request").await,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                request_error(reader.get_mut(), gemini_path, 408, "request body read timeout").await;
                return Ok(());
            }
        }
    } else if let Some(len) = content_length {
        if len > MAX_REQ_BODY_BYTES {
            request_error(reader.get_mut(), gemini_path, 413, "request body too large").await;
            return Ok(());
        }
        let mut buf = vec![0u8; len];
        if len > 0 {
            match tokio::time::timeout_at(body_deadline, reader.read_exact(&mut buf)).await {
                Ok(Ok(_)) => {}
                Ok(Err(_)) if gemini_path => return gemini::fail(reader.get_mut(), 400, "REQUEST_READ", "Incomplete Gemini request body").await,
                Ok(Err(e)) => return Err(format!("read body: {e}")),
                Err(_) => {
                    request_error(reader.get_mut(), gemini_path, 408, "request body read timeout").await;
                    return Ok(());
                }
            }
        }
        buf
    } else {
        Vec::new()
    };

    if let Some(usage) = gemini_route {
        let client = if is_loopback_url(&provider.base_url) { &http_local } else { &http };
        return gemini::serve(
            reader.get_mut(), client, &provider, &lease_session_id, (&method, raw_target), &body, usage,
        ).await;
    }

    if method == reqwest::Method::POST && !body.is_empty() {
        rewrite_unsupported_provider_model(
            &lease_agent_id,
            &provider,
            lease_selected_model.as_deref(),
            &mut body,
        );
    }

    // Compose upstream URL cleanly without double version prefix when base_url
    // already carries an explicit API version (e.g. `/v1`, `/v1beta/openai`, `/api/v3`).
    let base = provider.base_url.trim_end_matches('/');
    let base_versioned = base_url_has_api_version_suffix(base);
    let upstream_path = if base_versioned && raw_target.starts_with("/v1/") {
        &raw_target[3..]
    } else if base_versioned && raw_target == "/v1" {
        ""
    } else {
        raw_target
    };
    let upstream_url = format!("{base}{upstream_path}");
    let client_for_upstream = if is_loopback_url(&upstream_url) {
        &http_local
    } else {
        &http
    };

    let is_chat_post = method == reqwest::Method::POST
        && crate::chat_to_responses_bridge::is_chat_completions_path(raw_target);
    if provider.protocol == LlmProtocol::OpenaiResponses && is_chat_post {
        let mut translated = match crate::chat_to_responses_bridge::chat_req_to_responses(&body) {
            Ok(t) => t,
            Err(err) => {
                return crate::responses_bridge::write_request_error(reader.get_mut(), &err).await;
            }
        };
        let resp_url = if base_versioned {
            format!("{base}/responses")
        } else {
            format!("{base}/v1/responses")
        };
        let (mut bridge_req, has_opencode_session, _) =
            apply_bridge_client_headers(client_for_upstream.post(&resp_url), &headers, &provider);
        if !provider.custom_headers.contains_key("content-type") {
            bridge_req = bridge_req.header("content-type", "application/json");
        }
        if !has_opencode_session
            && is_opencode_ai_base_url(&provider.base_url)
            && let Some(sid) = opencode_session_header_value(&lease_session_id)
        {
            bridge_req = bridge_req.header("x-opencode-session", sid);
        }
        match with_provider_headers(bridge_req, &provider)
            .body(std::mem::take(&mut translated.body))
            .send()
            .await
        {
            Ok(bridge_resp) if bridge_resp.status().is_success() => {
                let mut sock = reader.into_inner();
                return crate::chat_to_responses_bridge::stream_responses_to_chat(
                    bridge_resp,
                    &translated,
                    &mut sock,
                )
                .await;
            }
            Ok(mut bridge_err) => {
                const MAX_BRIDGE_ERR_BYTES: usize = 256 * 1024;
                let status = bridge_err.status();
                let reason = status.canonical_reason().unwrap_or("");
                let content_type = bridge_err
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| !s.contains('\r') && !s.contains('\n'))
                    .unwrap_or("application/json")
                    .to_string();
                let retry_after = bridge_err
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| !s.contains('\r') && !s.contains('\n'))
                    .map(String::from);
                let mut err_body = Vec::new();
                while let Ok(Some(chunk)) = bridge_err.chunk().await {
                    let remaining = MAX_BRIDGE_ERR_BYTES.saturating_sub(err_body.len());
                    if remaining == 0 {
                        break;
                    }
                    err_body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
                    status.as_u16(),
                    reason,
                    content_type,
                    err_body.len()
                );
                if let Some(ra) = retry_after {
                    head.push_str(&format!("Retry-After: {ra}\r\n"));
                }
                head.push_str("Connection: close\r\n\r\n");
                let mut sock = reader.into_inner();
                let _ = tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
                    sock.write_all(head.as_bytes()).await?;
                    sock.write_all(&err_body).await?;
                    sock.flush().await
                })
                .await;
                return Ok(());
            }
            Err(err) => {
                write_upstream_error(reader.get_mut(), err).await;
                return Ok(());
            }
        }
    }

    let can_bridge_anthropic = provider.protocol == LlmProtocol::Anthropic
        && method == reqwest::Method::POST
        && crate::responses_bridge::is_responses_path(raw_target);
    let can_bridge_chat_to_responses = provider.protocol == LlmProtocol::Openai && is_chat_post;
    let can_bridge = can_bridge_anthropic || can_bridge_chat_to_responses;
    let mut request = client_for_upstream.request(method, &upstream_url);
    let mut has_anthropic_version = provider.custom_headers.contains_key("anthropic-version");
    let mut has_opencode_session = provider.custom_headers.contains_key("x-opencode-session");
    for (key, value) in &headers {
        let name = key.to_ascii_lowercase();
        if provider.custom_headers.contains_key(&name) {
            continue;
        }
        has_anthropic_version |= name == "anthropic-version";
        has_opencode_session |= name == "x-opencode-session";
        request = request.header(key, value);
    }
    if provider.protocol == LlmProtocol::Anthropic
        && !has_anthropic_version
        && upstream_path
            .split('?')
            .next()
            .is_some_and(|path| path.ends_with("/messages"))
    {
        request = request.header("anthropic-version", "2023-06-01");
    }
    if !has_opencode_session
        && is_opencode_ai_base_url(&provider.base_url)
        && let Some(sid) = opencode_session_header_value(&lease_session_id)
    {
        request = request.header("x-opencode-session", sid);
    }
    request = with_provider_headers(request, &provider);
    if !body.is_empty() || can_bridge {
        request = request.body(body);
    }
    // Cloning a buffered reqwest request shares the body allocation.
    let original = if can_bridge {
        request.try_clone().and_then(|r| r.build().ok())
    } else {
        None
    };
    let mut resp = match request.send().await {
        Ok(r) => r,
        Err(err) => {
            write_upstream_error(reader.get_mut(), err).await;
            return Ok(());
        }
    };

    // Some dual-protocol gateways expose Responses but reject a model's tool set,
    // and some OpenAI gateways only expose Responses (`/v1/responses`) and reject
    // `/v1/chat/completions`. Preserve inspected bytes for transparent forwarding
    // of all other 400s.
    let mut inspected = Vec::new();
    let mut bridge = matches!(resp.status().as_u16(), 404 | 405);
    if original.is_some() && resp.status() == reqwest::StatusCode::BAD_REQUEST {
        while inspected.len() <= 64 * 1024 {
            let Some(chunk) = resp.chunk().await
                .map_err(|e| format!("read upstream chunk: {}", e.without_url()))?
            else {
                bridge = if can_bridge_anthropic {
                    serde_json::from_slice::<serde_json::Value>(&inspected)
                        .is_ok_and(|v| v["error"]["code"] == "unsupported_tool")
                } else {
                    crate::chat_to_responses_bridge::should_fallback_to_responses(
                        resp.status(),
                        &inspected,
                    )
                };
                break;
            };
            inspected.extend_from_slice(&chunk);
        }
    }
    // Take the retained request even when no fallback is needed so the body can be freed.
    if let Some(original) = original
        && bridge
    {
        let body = original
            .body()
            .and_then(reqwest::Body::as_bytes)
            .unwrap_or_default();
        if can_bridge_chat_to_responses {
            let mut translated =
                match crate::chat_to_responses_bridge::chat_req_to_responses(body) {
                    Ok(translated) => translated,
                    Err(err) => {
                        return crate::responses_bridge::write_request_error(
                            reader.get_mut(),
                            &err,
                        )
                        .await;
                    }
                };
            inspected.clear();
            drop(original);
            let resp_url = if base_versioned {
                format!("{base}/responses")
            } else {
                format!("{base}/v1/responses")
            };
            let (mut bridge_req, has_bridge_opencode_session, _) =
                apply_bridge_client_headers(client_for_upstream.post(&resp_url), &headers, &provider);
            if !provider.custom_headers.contains_key("content-type") {
                bridge_req = bridge_req.header("content-type", "application/json");
            }
            if !has_bridge_opencode_session
                && is_opencode_ai_base_url(&provider.base_url)
                && let Some(sid) = opencode_session_header_value(&lease_session_id)
            {
                bridge_req = bridge_req.header("x-opencode-session", sid);
            }
            match with_provider_headers(bridge_req, &provider)
                .body(std::mem::take(&mut translated.body))
                .send()
                .await
            {
                Ok(bridge_resp) if bridge_resp.status().is_success() => {
                    let mut sock = reader.into_inner();
                    return crate::chat_to_responses_bridge::stream_responses_to_chat(
                        bridge_resp,
                        &translated,
                        &mut sock,
                    )
                    .await;
                }
                Ok(bridge_err) => resp = bridge_err,
                Err(err) => {
                    write_upstream_error(reader.get_mut(), err).await;
                    return Ok(());
                }
            }
        } else {
            let mut translated =
                match crate::responses_bridge::responses_req_to_anthropic_with_max_output(
                    body,
                    |model| provider.find_model(model).and_then(|m| m.max_output_tokens),
                ) {
                    Ok(translated) => translated,
                    Err(err) => {
                        return crate::responses_bridge::write_request_error(reader.get_mut(), &err)
                            .await;
                    }
                };
            inspected.clear();
            drop(original);
            let msg_url = if base_versioned {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            let (mut bridge_req, has_bridge_opencode_session, has_bridge_anthropic_version) =
                apply_bridge_client_headers(client_for_upstream.post(&msg_url), &headers, &provider);
            if !provider.custom_headers.contains_key("content-type") {
                bridge_req = bridge_req.header("content-type", "application/json");
            }
            if !has_bridge_anthropic_version {
                bridge_req = bridge_req.header("anthropic-version", "2023-06-01");
            }
            if !has_bridge_opencode_session
                && is_opencode_ai_base_url(&provider.base_url)
                && let Some(sid) = opencode_session_header_value(&lease_session_id)
            {
                bridge_req = bridge_req.header("x-opencode-session", sid);
            }
            match with_provider_headers(bridge_req, &provider)
                .body(std::mem::take(&mut translated.body))
                .send()
                .await
            {
                Ok(bridge_resp) if bridge_resp.status().is_success() => {
                    let mut sock = reader.into_inner();
                    return crate::responses_bridge::stream_anthropic_to_responses(
                        bridge_resp,
                        &translated,
                        &mut sock,
                    )
                    .await;
                }
                Ok(bridge_err) => resp = bridge_err,
                Err(err) => {
                    write_upstream_error(reader.get_mut(), err).await;
                    return Ok(());
                }
            }
        }
    }

    let status = resp.status();
    let reason = status.canonical_reason().unwrap_or("");
    let mut head = format!("HTTP/1.1 {} {}\r\n", status.as_u16(), reason);
    for (k, v) in resp.headers() {
        let kl = k.as_str().to_ascii_lowercase();
        if matches!(
            kl.as_str(),
            "connection" | "keep-alive" | "transfer-encoding" | "content-length"
        ) {
            continue;
        }
        if let Ok(vs) = v.to_str() {
            head.push_str(&format!("{}: {}\r\n", k.as_str(), vs));
        }
    }
    head.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");

    let mut sock = reader.into_inner();
    tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
        sock.write_all(head.as_bytes()).await?;
        sock.flush().await
    })
    .await
    .map_err(|_| "write response head timeout".to_string())?
    .map_err(|e| format!("write response head: {e}"))?;

    let mut prefix_body = (!inspected.is_empty()).then_some(inspected);
    loop {
        let chunk = if let Some(body) = prefix_body.take() {
            body.into()
        } else if let Some(chunk) = resp.chunk().await
            .map_err(|e| format!("read upstream chunk: {}", e.without_url()))?
        {
            chunk
        } else {
            break;
        };
        if chunk.is_empty() {
            continue;
        }
        let prefix = format!("{:x}\r\n", chunk.len());
        tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
            sock.write_all(prefix.as_bytes()).await?;
            sock.write_all(&chunk).await?;
            sock.write_all(b"\r\n").await?;
            sock.flush().await
        })
        .await
        .map_err(|_| "write response chunk timeout".to_string())?
        .map_err(|e| format!("write response chunk: {e}"))?;
    }
    tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
        sock.write_all(b"0\r\n\r\n").await?;
        sock.flush().await
    })
    .await
    .map_err(|_| "write final chunk timeout".to_string())?
    .map_err(|e| format!("write final chunk: {e}"))?;
    Ok(())
}

fn with_provider_headers(
    mut request: reqwest::RequestBuilder,
    provider: &LlmProviderConfig,
) -> reqwest::RequestBuilder {
    for (name, value) in &provider.custom_headers {
        request = request.header(name.as_str(), value.as_str());
    }
    if provider.protocol == LlmProtocol::Anthropic
        && !provider.custom_headers.contains_key("x-api-key")
    {
        request = request.header("x-api-key", &provider.api_key);
    }
    if !provider.custom_headers.contains_key("authorization") {
        request = request.bearer_auth(&provider.api_key);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_proxy_env_handles_case_insensitive_environment_names() {
        let mut command = Command::new("agent");
        command
            .env("oPeNaI_ApI_KeY", "configured-key")
            .env("unrelated", "preserved");
        strip_proxy_env(&mut command);
        assert!(command.get_envs().all(|(key, value)| {
            value.is_none() || (key == "unrelated" && value.unwrap() == "preserved")
        }));
        assert!(command.get_envs().any(|(key, value)| {
            key.eq_ignore_ascii_case(std::ffi::OsStr::new("openai_api_key")) && value.is_none()
        }));
    }

    #[tokio::test]
    async fn upstream_read_timeout_bounds_stalls_without_cutting_off_active_responses() {
        async fn accept(listener: &TcpListener, target: &str) -> TcpStream {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(
                line.split_ascii_whitespace()
                    .nth(1)
                    .is_some_and(|path| path == target)
            );
            let mut len = 0;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("Content-Length")
                {
                    len = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; len]).await.unwrap();
            reader.into_inner()
        }

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", upstream.local_addr().unwrap());
        let proxy = LlmProxy::start_with_read_timeout(Duration::from_millis(500))
            .await
            .unwrap();
        let provider = LlmProviderConfig {
            id: "idle-test".into(),
            name: "Idle test".into(),
            protocol: LlmProtocol::Anthropic,
            base_url,
            api_key: "test-upstream-key".into(),
            default_model: Some("model".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: vec!["codex".into()],
            source: "local".into(),
        };
        let binding = proxy
            .bind_session_lease_for_agent(
                "idle-test",
                "codex",
                provider,
                None,
                &Command::new("agent"),
            )
            .unwrap();
        let upstream = async {
            let _silent = accept(&upstream, "/silent").await;
            let mut native = accept(&upstream, "/native-stall").await;
            native
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\na")
                .await
                .unwrap();

            let mut responses = accept(&upstream, "/v1/responses").await;
            responses
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            drop(responses);
            let mut messages = accept(&upstream, "/v1/messages").await;
            messages.write_all(concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_idle\"}}\n\n",
                "data: {\"type\":\"content_block_start\"",
            ).as_bytes()).await.unwrap();

            let mut active = accept(&upstream, "/active").await;
            active
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            for byte in b"alive" {
                tokio::time::sleep(Duration::from_millis(140)).await;
                active.write_all(&[*byte]).await.unwrap();
            }
        };
        let requests = async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let base = proxy.base_url();
            let silent = client
                .get(format!("{base}/silent"))
                .bearer_auth(&binding.token)
                .send()
                .await
                .unwrap();
            assert_eq!(silent.status(), reqwest::StatusCode::GATEWAY_TIMEOUT);
            assert!(silent.text().await.unwrap().contains("response headers"));

            let mut native = client
                .get(format!("{base}/native-stall"))
                .bearer_auth(&binding.token)
                .send()
                .await
                .unwrap();
            assert_eq!(native.chunk().await.unwrap().unwrap().as_ref(), b"a");
            assert!(native.chunk().await.is_err());

            let bridge = client
                .post(format!("{base}/v1/responses"))
                .bearer_auth(&binding.token)
                .body(r#"{"model":"model","stream":true,"input":"hello"}"#)
                .send()
                .await
                .unwrap();
            let bridge = bridge.text().await.unwrap();
            assert!(bridge.contains("event: response.created"));
            assert!(bridge.contains("event: response.failed"));
            assert!(bridge.contains("timed out waiting for more data"));
            assert!(!bridge.contains("event: response.completed"));

            let active = client
                .get(format!("{base}/active"))
                .bearer_auth(&binding.token)
                .send()
                .await
                .unwrap();
            assert_eq!(active.text().await.unwrap(), "alive");
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(upstream, requests);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn proxy_injects_real_api_key_without_leaking_to_agent_and_revokes_on_close() {
        // Start a mock upstream server that verifies it receives the REAL API key.
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        let up_task = tokio::spawn(async move {
            let (mut sock, _) = upstream.accept().await.unwrap();
            let mut reader = BufReader::new(&mut sock);
            let mut req_text = String::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 || line == "\r\n" {
                    break;
                }
                req_text.push_str(&line);
            }
            assert!(
                req_text.contains("x-api-key: sk-real-secret-999"),
                "upstream must receive real api key, got: {req_text}"
            );
            assert!(
                req_text
                    .to_ascii_lowercase()
                    .contains("x-custom-tenant: secret-tenant-42"),
                "upstream must receive server-side custom headers, got: {req_text}"
            );
            assert!(
                !req_text.contains("omt-llm-"),
                "virtual token must never leak upstream"
            );
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 19\r\nConnection: close\r\n\r\ndata: {\"ok\":true}\n\n";
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let proxy = LlmProxy::start().await.unwrap();
        let provider = LlmProviderConfig {
            id: "test-ds".into(),
            name: "Test DeepSeek".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: format!("http://127.0.0.1:{up_port}"),
            api_key: "sk-real-secret-999".into(),
            default_model: Some("deepseek-chat".into()),
            max_context_window: Some(128_000),
            models: Vec::new(),
            custom_headers: HashMap::from([("X-Custom-Tenant".into(), "secret-tenant-42".into())]),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: Vec::new(),
            source: "local".into(),
        };

        let AgentProxyBinding { env, .. } = proxy
            .bind_session_lease_for_agent(
                "sess-1",
                "claude",
                provider,
                None,
                &Command::new("agent"),
            )
            .unwrap();
        assert_eq!(env.get("ANTHROPIC_BASE_URL").unwrap(), &proxy.base_url());
        assert_eq!(
            env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW").unwrap(),
            "128000"
        );
        assert_eq!(env.get("ANTHROPIC_MODEL").unwrap(), "deepseek-chat");
        let vtok = env.get("ANTHROPIC_AUTH_TOKEN").unwrap().clone();
        assert!(vtok.starts_with("omt-llm-"));
        assert!(!env.values().any(|v| v.contains("sk-real-secret-999")));

        // Agent calls proxy using ONLY the virtual token.
        let client = reqwest::Client::new();
        let res = client
            .post(format!("{}/v1/messages", proxy.base_url()))
            .header("x-api-key", &vtok)
            .body(r#"{"model":"deepseek-chat"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert!(res.text().await.unwrap().contains("\"ok\":true"));
        up_task.await.unwrap();

        // After revoking session, virtual token is rejected with 401.
        proxy.revoke_session("sess-1");
        let res2 = client
            .post(format!("{}/v1/messages", proxy.base_url()))
            .header("x-api-key", &vtok)
            .send()
            .await
            .unwrap();
        assert_eq!(res2.status(), 401);
    }

    #[tokio::test]
    async fn proxy_update_lease_provider_hot_swaps_upstream() {
        let up2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up2_port = up2.local_addr().unwrap().port();
        let up2_task = tokio::spawn(async move {
            let (mut sock, _) = up2.accept().await.unwrap();
            let mut reader = BufReader::new(&mut sock);
            let mut req_text = String::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 || line == "\r\n" {
                    break;
                }
                req_text.push_str(&line);
            }
            assert!(req_text.contains("x-api-key: sk-second-provider"));
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let proxy = LlmProxy::start().await.unwrap();
        let p1 = LlmProviderConfig {
            id: "p1".into(),
            name: "P1".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: "http://127.0.0.1:1".into(),
            api_key: "sk-first".into(),
            default_model: None,
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: Vec::new(),
            source: "local".into(),
        };
        let vtok = proxy
            .bind_session_lease_for_agent("sess-swap", "claude", p1, None, &Command::new("agent"))
            .unwrap()
            .token;
        let p2 = LlmProviderConfig {
            id: "p2".into(),
            name: "P2".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: format!("http://127.0.0.1:{up2_port}"),
            api_key: "sk-second-provider".into(),
            default_model: Some("model-2".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: Vec::new(),
            source: "local".into(),
        };
        assert!(proxy.update_lease_provider(&vtok, p2));
        let client = reqwest::Client::new();
        let res = client
            .post(format!("{}/v1/messages", proxy.base_url()))
            .header("x-api-key", &vtok)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        up2_task.await.unwrap();
    }

    #[tokio::test]
    async fn provider_header_filter_and_hotswap_compat() {
        assert!(!is_safe_agent_env_passthrough("OTEL_EXPORTER_OTLP_HEADERS"));
        assert!(!is_safe_agent_env_passthrough("HTTPS_PROXY"));
        assert!(is_safe_agent_env_passthrough("API_TIMEOUT_MS"));
        let p: LlmProviderConfig = serde_json::from_value(serde_json::json!({
            "id":"test", "name":"test", "protocol":"anthropic",
            "base_url":"https://api.example.com", "api_key":"test"
        })).unwrap();
        let headers = provider::normalize_custom_headers(&HashMap::from([
            ("X-Auth".into(), "first".into()),
            ("x-auth".into(), "test".into()),
            ("Host".into(), "invalid".into()),
        ]));
        assert_eq!(headers, HashMap::from([("x-auth".into(), "test".into())]));

        // Cross-protocol hot-swap must be rejected
        let proxy = LlmProxy::start().await.unwrap();
        let vtok = proxy
            .bind_session_lease_for_agent(
                "sess-compat",
                "claude",
                p.clone(),
                None,
                &Command::new("agent"),
            )
            .unwrap()
            .token;
        let mut openai_p = p.clone();
        openai_p.id = "openai-1".into();
        openai_p.protocol = LlmProtocol::Openai;
        assert!(
            proxy
                .update_lease_provider_if_compatible(&vtok, openai_p)
                .is_err()
        );
    }

    #[tokio::test]
    async fn provider_wires_codex_pi_and_opencode_without_key_leak() {
        let proxy = LlmProxy::start().await.unwrap();
        let provider = LlmProviderConfig {
            id: "opencode".into(),
            name: "opencode".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: "https://opencode.ai/inference/go/anthropic".into(),
            api_key: "sk-top-secret-real-key".into(),
            default_model: Some("deepseek-v4.1-flash[1m]".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::from([("x-opencode-session".into(), "ses-1".into())]),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: vec![
                "claude-code".into(),
                "codex".into(),
                "pi".into(),
                "opencode".into(),
            ],
            source: "local".into(),
        };

        for agent in ["claude", "claude-code", "codex", "pi", "opencode"] {
            assert!(provider_matches_agent(&provider.agents, agent));
        }
        assert!(!provider_matches_agent(&provider.agents, "gemini"));
        assert_eq!(
            effective_default_model_for_agent(&provider, "claude").as_deref(),
            Some("deepseek-v4.1-flash[1m]")
        );
        assert_eq!(
            effective_default_model_for_agent(&provider, "codex").as_deref(),
            Some("deepseek-v4.1-flash")
        );
        assert_eq!(
            effective_default_model_for_agent(&provider, "pi").as_deref(),
            Some("omt-proxy/deepseek-v4.1-flash")
        );
        assert_eq!(
            effective_default_model_for_agent(&provider, "opencode").as_deref(),
            Some("omt-proxy/deepseek-v4.1-flash")
        );

        // Codex env wiring
        let AgentProxyBinding {
            token: tok_c,
            env: env_c,
            ..
        } = proxy
            .bind_session_lease_for_agent(
                "s-c",
                "codex",
                provider.clone(),
                None,
                &Command::new("agent"),
            )
            .unwrap();
        assert_eq!(
            env_c.get("MODEL_PROVIDER").map(String::as_str),
            Some("omt_proxy")
        );
        assert_eq!(
            env_c.get("OPENAI_API_KEY").map(String::as_str),
            Some(tok_c.as_str())
        );
        let codex_cfg: serde_json::Value =
            serde_json::from_str(env_c.get("CODEX_CONFIG").unwrap()).unwrap();
        assert_eq!(codex_cfg["model"], "deepseek-v4.1-flash");
        assert_eq!(codex_cfg["model_context_window"], 1_000_000);
        assert_eq!(
            codex_cfg["model_providers"]["omt_proxy"]["wire_api"],
            "responses"
        );
        assert!(!env_c.values().any(|v| v.contains("sk-top-secret-real-key")));
        let mut changed = provider.clone();
        changed.default_model = Some("deepseek-v4.1-flash[200k]".into());
        assert!(
            proxy
                .update_lease_provider_if_compatible(&tok_c, changed)
                .is_err()
        );
        proxy.revoke_token(&tok_c);

        // OpenCode env wiring
        let AgentProxyBinding {
            token: tok_o,
            env: env_o,
            ..
        } = proxy
            .bind_session_lease_for_agent(
                "s-o",
                "opencode",
                provider.clone(),
                None,
                &Command::new("agent"),
            )
            .unwrap();
        let oc_cfg: serde_json::Value =
            serde_json::from_str(env_o.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(oc_cfg["model"], "omt-proxy/deepseek-v4.1-flash");
        assert_eq!(
            oc_cfg["provider"]["omt-proxy"]["models"]["deepseek-v4.1-flash"]["limit"]["context"],
            1_000_000
        );
        assert_eq!(oc_cfg["provider"]["omt-proxy"]["npm"], "@ai-sdk/anthropic");
        assert_eq!(oc_cfg["provider"]["omt-proxy"]["options"]["apiKey"], tok_o);
        assert!(!env_o.values().any(|v| v.contains("sk-top-secret-real-key")));
        proxy.revoke_token(&tok_o);

        // Pi can use the normal resource directories without copying credentials.
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("skills")).unwrap();
        std::fs::write(source.path().join("skills/test.md"), "test skill").unwrap();
        std::fs::write(
            source.path().join("models.json"),
            r#"{"providers":{"other":{"apiKey":"not-in-overlay"}}}"#,
        )
        .unwrap();
        std::fs::write(source.path().join("auth.json"), "another-private-key").unwrap();
        std::fs::write(
            source.path().join("settings.json"),
            r#"{"defaultProvider":"other","skills":["./skills"],"customSecret":"secret-setting"}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            let overlay = prepare_pi_agent_dir_overlay(
                &proxy.base_url(),
                &provider,
                "deepseek-v4.1-flash",
                1_000_000,
                source.path(),
            )
            .unwrap();
            let pi_dir = overlay.path().to_path_buf();
            let models_raw = std::fs::read_to_string(pi_dir.join("models.json")).unwrap();
            assert!(!models_raw.contains("sk-top-secret-real-key"));
            assert!(!models_raw.contains("not-in-overlay"));
            assert!(!pi_dir.join("auth.json").exists());
            assert_eq!(
                std::fs::read_to_string(pi_dir.join("skills/test.md")).unwrap(),
                "test skill"
            );
            let models_json: serde_json::Value = serde_json::from_str(&models_raw).unwrap();
            assert_eq!(
                models_json["providers"]["omt-proxy"]["api"],
                "anthropic-messages"
            );
            assert_eq!(
                models_json["providers"]["omt-proxy"]["apiKey"],
                "$ANTHROPIC_API_KEY"
            );
            assert_eq!(
                models_json["providers"]["omt-proxy"]["models"][0]["id"],
                "deepseek-v4.1-flash"
            );
            assert_eq!(
                models_json["providers"]["omt-proxy"]["models"][0]["contextWindow"],
                1_000_000
            );
            let settings: serde_json::Value =
                serde_json::from_slice(&std::fs::read(pi_dir.join("settings.json")).unwrap())
                    .unwrap();
            assert_eq!(settings["defaultProvider"], "omt-proxy");
            assert_eq!(settings["defaultModel"], "deepseek-v4.1-flash");
            assert_eq!(settings["skills"], serde_json::json!(["./skills"]));
            assert!(settings.get("customSecret").is_none());
            drop(overlay);
            assert!(!pi_dir.exists());

            std::fs::write(source.path().join("settings.json"), "[]").unwrap();
            assert!(
                prepare_pi_agent_dir_overlay(
                    &proxy.base_url(),
                    &provider,
                    "model",
                    1_000_000,
                    source.path()
                )
                .unwrap_err()
                .contains("parse Pi settings.json")
            );
        }
    }

    #[tokio::test]
    async fn responses_use_the_lease_headers_on_native_route_and_reject_untranslatable_requests() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", upstream.local_addr().unwrap());
        let upstream_task = tokio::spawn(async move {
            for (session, key, status) in [
                ("session-a", "first-key", "400 Bad Request"),
                ("session-a", "first-key", "200 OK"),
                ("session-b", "first-key", "405 Method Not Allowed"),
                ("fixed-session", "second-key", "200 OK"),
                ("session-a", "first-key", "200 OK"),
            ] {
                let (mut socket, _) = upstream.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut prefix = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    prefix.push_str(&line);
                }
                assert!(prefix.starts_with("POST /v1/responses "));
                let prefix = prefix.to_ascii_lowercase();
                assert!(prefix.contains(&format!("x-opencode-session: {session}\r\n")));
                assert!(prefix.contains(&format!("authorization: bearer {key}\r\n")));
                assert_eq!(prefix.matches("x-opencode-session:").count(), 1);
                let len: usize = prefix
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; len];
                reader.read_exact(&mut body).await.unwrap();
                assert_eq!(body, br#"{"model":"model","input":null}"#);
                socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 6\r\nConnection: close\r\n\r\nnative").as_bytes()).await.unwrap();
            }
        });
        let proxy = LlmProxy::start().await.unwrap();
        let provider = LlmProviderConfig {
            id: "first".into(),
            name: "First".into(),
            protocol: LlmProtocol::Anthropic,
            base_url,
            api_key: "first-key".into(),
            default_model: Some("model".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::from([("X-OpenCode-Session".into(), "{{session_id}}".into())]),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: vec!["codex".into()],
            source: "local".into(),
        };
        let a = proxy
            .bind_session_lease_for_agent(
                "session-a",
                "codex",
                provider.clone(),
                None,
                &Command::new("agent"),
            )
            .unwrap()
            .token;
        let b = proxy
            .bind_session_lease_for_agent(
                "session-b",
                "codex",
                provider.clone(),
                None,
                &Command::new("agent"),
            )
            .unwrap()
            .token;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let request = |token: &str| {
            client
                .post(format!("{}/v1/responses", proxy.base_url()))
                .bearer_auth(token)
                .header("x-opencode-session", "spoofed")
                .body(r#"{"model":"model","input":null}"#)
        };
        let other_error = request(&a).send().await.unwrap();
        assert_eq!(other_error.status(), 400);
        assert_eq!(other_error.text().await.unwrap(), "native");
        assert_eq!(
            request(&a).send().await.unwrap().text().await.unwrap(),
            "native"
        );
        let refused = request(&b).send().await.unwrap();
        assert_eq!(refused.status(), 400);
        assert_eq!(
            refused.json::<serde_json::Value>().await.unwrap()["error"]["type"],
            "invalid_request_error"
        );

        let mut second = provider.clone();
        second.id = "second".into();
        second.api_key = "second-key".into();
        second
            .custom_headers
            .insert("X-OpenCode-Session".into(), "fixed-session".into());
        proxy
            .update_lease_provider_if_compatible(&b, second)
            .unwrap();
        assert_eq!(
            request(&b).send().await.unwrap().text().await.unwrap(),
            "native"
        );
        assert_eq!(
            request(&a).send().await.unwrap().text().await.unwrap(),
            "native"
        );
        upstream_task.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_bridges_responses_to_anthropic_when_upstream_returns_404() {
        check_messages_bridge("404 Not Found", "").await;
    }

    #[tokio::test]
    async fn proxy_bridges_responses_when_model_rejects_tools() {
        check_messages_bridge("400 Bad Request", r#"{"error":{"code":"unsupported_tool","type":"invalid_request_error"}}"#).await;
    }

    async fn check_messages_bridge(status: &'static str, error: &'static str) {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        let up_task = tokio::spawn(async move {
            // Request 1: native Responses rejected.
            {
                let (mut sock, _) = upstream.accept().await.unwrap();
                let mut reader = BufReader::new(&mut sock);
                let mut req_line = String::new();
                reader.read_line(&mut req_line).await.unwrap();
                assert!(req_line.starts_with("POST /v1/responses "));
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line).await.unwrap();
                    if n == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                reader.read_exact(&mut body).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}",
                    error.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
            // Request 2: translated /v1/messages -> Anthropic SSE
            {
                let (mut sock, _) = upstream.accept().await.unwrap();
                let mut reader = BufReader::new(&mut sock);
                let mut req_line = String::new();
                reader.read_line(&mut req_line).await.unwrap();
                assert!(req_line.starts_with("POST /v1/messages "));
                let mut content_len = 0usize;
                let mut headers_text = String::new();
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line).await.unwrap();
                    if n == 0 || line == "\r\n" {
                        break;
                    }
                    headers_text.push_str(&line);
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                assert!(
                    headers_text
                        .to_ascii_lowercase()
                        .contains("x-api-key: sk-anth-bridge")
                );
                assert!(
                    headers_text
                        .to_ascii_lowercase()
                        .contains("x-opencode-session: s-bridge")
                );
                assert!(
                    headers_text
                        .to_ascii_lowercase()
                        .contains("anthropic-version: 2023-06-01")
                );
                let mut body = vec![0u8; content_len];
                reader.read_exact(&mut body).await.unwrap();
                let anth_req: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(anth_req["model"], "deepseek-v4.1-flash");
                assert_eq!(anth_req["stream"], true);
                assert_eq!(anth_req["tools"].as_array().unwrap().len(), 1);
                assert_eq!(anth_req["tools"][0]["name"], "exec_command");
                let sse = concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"deepseek-v4.1-flash\",\"usage\":{\"input_tokens\":10}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"OK\"}}\n\n",
                    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let proxy = LlmProxy::start().await.unwrap();
        let provider = LlmProviderConfig {
            id: "anth-only".into(),
            name: "Anthropic Only".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: format!("http://127.0.0.1:{up_port}"),
            api_key: "sk-anth-bridge".into(),
            default_model: Some("deepseek-v4.1-flash".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::from([("x-opencode-session".into(), "{{session_id}}".into())]),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: vec!["codex".into()],
            source: "local".into(),
        };
        let tok = proxy
            .bind_session_lease_for_agent(
                "s-bridge",
                "codex",
                provider,
                None,
                &Command::new("agent"),
            )
            .unwrap()
            .token;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = client
            .post(format!("{}/v1/responses", proxy.base_url()))
            .header("authorization", format!("Bearer {tok}"))
            .header("content-type", "application/json")
            .body(r#"{"model":"deepseek-v4.1-flash","stream":true,"input":"say OK","tools":[{"type":"web_search"},{"type":"function","name":"exec_command","parameters":{"type":"object"}}]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let text = res.text().await.unwrap();
        assert!(text.contains("event: response.created"), "got: {text}");
        assert!(
            text.contains("event: response.output_text.delta"),
            "got: {text}"
        );
        assert!(text.contains("\"delta\":\"OK\""), "got: {text}");
        assert!(text.contains("event: response.completed"), "got: {text}");
        up_task.await.unwrap();
        proxy.revoke_token(&tok);
    }

    #[test]
    fn opencode_ai_host_detection_matches_root_and_subdomains_only() {
        assert!(is_opencode_ai_base_url(
            "https://opencode.ai/inference/go/anthropic"
        ));
        assert!(is_opencode_ai_base_url("https://api.opencode.ai/v1"));
        assert!(!is_opencode_ai_base_url("https://notopencode.ai/v1"));
        assert!(!is_opencode_ai_base_url("https://opencode.ai.evil.test/v1"));
        assert_eq!(
            opencode_session_header_value("ses-123"),
            Some("ses-123")
        );
        assert_eq!(opencode_session_header_value("bad\r\nval"), None);
    }

    #[test]
    fn claude_code_auto_appends_1m_suffix_for_1m_context_models() {
        let provider = LlmProviderConfig {
            id: "bigctx".into(),
            name: "BigCtx".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: "https://api.example.com".into(),
            api_key: "sk-test".into(),
            default_model: Some("claude-sonnet-5-5".into()),
            max_context_window: None,
            models: vec![LlmProviderModelConfig {
                id: "claude-sonnet-5-5".into(),
                display_name: "Claude Sonnet 5.5".into(),
                supports_vision: true,
                thinking_levels: vec!["low".into(), "high".into()],
                default_thinking_level: Some("high".into()),
                context_window: Some(1_000_000),
                effective_context_window: Some(500_000),
                max_output_tokens: Some(64_000),
            }],
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: Vec::new(),
            source: "local".into(),
        };
        assert_eq!(
            effective_default_model_for_agent(&provider, "claude-code").as_deref(),
            Some("claude-sonnet-5-5[1m]")
        );
        assert_eq!(
            effective_default_model_for_agent(&provider, "codex").as_deref(),
            Some("claude-sonnet-5-5")
        );
        let cmd = Command::new("claude");
        let launch = prepare_agent_launch(
            "claude-code",
            "http://127.0.0.1:9999",
            "vtok",
            &provider,
            None,
            &cmd,
        )
        .unwrap();
        assert_eq!(
            launch.env.get("ANTHROPIC_MODEL").map(String::as_str),
            Some("claude-sonnet-5-5[1m]")
        );
        assert_eq!(
            launch.env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW").map(String::as_str),
            Some("500000")
        );
        assert_eq!(
            launch.env.get("CLAUDE_CODE_MAX_OUTPUT_TOKENS").map(String::as_str),
            Some("64000")
        );
        assert_eq!(
            launch.env.get("CLAUDE_CODE_EFFORT_LEVEL").map(String::as_str),
            Some("high")
        );
    }

    #[tokio::test]
    async fn qoder_provider_wires_anthropic_and_openai_without_key_leak() {
        let proxy = LlmProxy::start().await.unwrap();
        let anthropic_provider = LlmProviderConfig {
            id: "my-anth".into(),
            name: "My Anthropic".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: "https://api.example.com/anthropic".into(),
            api_key: "sk-real-secret-qoder-key".into(),
            default_model: Some("claude-sonnet-4-6[1m]".into()),
            max_context_window: None,
            models: vec![LlmProviderModelConfig {
                id: "claude-sonnet-4-6".into(),
                display_name: "Claude Sonnet 4.6".into(),
                supports_vision: true,
                thinking_levels: vec!["low".into(), "high".into(), "unsupported".into()],
                default_thinking_level: Some("high".into()),
                context_window: Some(1_000_000),
                effective_context_window: Some(400_000),
                max_output_tokens: Some(32_000),
            }],
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: vec!["qoder".into()],
            source: "local".into(),
        };

        assert!(provider_matches_agent(&anthropic_provider.agents, "qoder"));
        assert!(provider_matches_agent(&anthropic_provider.agents, "qodercli"));
        assert!(provider_matches_agent(&anthropic_provider.agents, "qcoder"));
        assert_eq!(
            effective_default_model_for_agent(&anthropic_provider, "qoder").as_deref(),
            Some("omt-proxy/claude-sonnet-4-6")
        );

        let AgentProxyBinding {
            token: tok_a,
            env: env_a,
            args: args_a,
            ..
        } = proxy
            .bind_session_lease_for_agent(
                "s-qoder-anth",
                "qoder",
                anthropic_provider.clone(),
                None,
                &Command::new("qodercli"),
            )
            .unwrap();

        assert!(!env_a.values().any(|v| v.contains("sk-real-secret-qoder-key")));
        assert!(!args_a.iter().any(|a| a.contains("sk-real-secret-qoder-key")));
        let settings_idx = args_a.iter().position(|a| a == "--config-dir").unwrap();
        let settings_path = std::path::PathBuf::from(&args_a[settings_idx + 1]).join("settings.json");
        assert!(settings_path.is_file());
        let model_idx = args_a.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args_a[model_idx + 1], "omt-proxy/claude-sonnet-4-6");
        let effort_idx = args_a.iter().position(|a| a == "--reasoning-effort").unwrap();
        assert_eq!(args_a[effort_idx + 1], "high");

        let mut rerouted = anthropic_provider.clone();
        rerouted.id = "alternate".into();
        rerouted.base_url = "https://alternate.example.com".into();
        assert!(proxy.can_reuse_qoder_profile(&tok_a, &rerouted));
        assert!(!proxy.can_reuse_qoder_profile("expired", &rerouted));
        rerouted.models[0].supports_vision = false;
        assert!(!proxy.can_reuse_qoder_profile(&tok_a, &rerouted));

        let mut changed_limits = anthropic_provider.clone();
        changed_limits.models[0].effective_context_window = Some(320_000);
        assert!(proxy.update_lease_provider_if_compatible(&tok_a, changed_limits).is_err());

        let raw_settings = std::fs::read_to_string(&settings_path).unwrap();
        assert!(!raw_settings.contains("sk-real-secret-qoder-key"));
        let parsed: serde_json::Value = serde_json::from_str(&raw_settings).unwrap();
        let p = &parsed["providers"]["omt-proxy"];
        assert_eq!(p["protocol"], "anthropic");
        assert_eq!(p["authType"], "api-key");
        assert_eq!(p["baseUrl"], proxy.base_url());
        assert_eq!(p["apiKey"], tok_a);
        assert_eq!(p["model"], "claude-sonnet-4-6");
        assert_eq!(p["models"][0]["contextWindow"], 400_000);
        assert_eq!(p["models"][0]["maxOutputTokens"], 32_000);
        assert_eq!(p["models"][0]["capabilities"]["vision"], true);
        assert_eq!(
            p["models"][0]["capabilities"]["thinking"]["supportedEffortLevels"],
            serde_json::json!(["low", "high"])
        );

        // Revoking token drops the temp settings directory cleanly.
        proxy.revoke_token(&tok_a);
        assert!(!settings_path.exists());

        // OpenAI protocol uses /v1 baseUrl and bearer authType.
        let mut openai_provider = anthropic_provider.clone();
        openai_provider.protocol = LlmProtocol::Openai;
        openai_provider.default_model = Some("gpt-5.4".into());
        openai_provider.models = Vec::new();
        let AgentProxyBinding {
            token: tok_o,
            args: args_o,
            ..
        } = proxy
            .bind_session_lease_for_agent(
                "s-qoder-openai",
                "qoder",
                openai_provider,
                None,
                &Command::new("qodercli"),
            )
            .unwrap();
        let s_idx = args_o.iter().position(|a| a == "--config-dir").unwrap();
        let parsed_o: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(std::path::Path::new(&args_o[s_idx + 1]).join("settings.json")).unwrap()).unwrap();
        assert_eq!(parsed_o["providers"]["omt-proxy"]["protocol"], "openai");
        assert_eq!(parsed_o["providers"]["omt-proxy"]["authType"], "bearer");
        assert_eq!(
            parsed_o["providers"]["omt-proxy"]["baseUrl"],
            format!("{}/v1", proxy.base_url())
        );
        proxy.revoke_token(&tok_o);

        // Reject extra_args attempting to override --settings or --model.
        let mut bad_provider = anthropic_provider.clone();
        bad_provider.extra_args = vec!["--settings=/tmp/evil.json".into()];
        assert!(
            proxy
                .bind_session_lease_for_agent(
                    "s-qoder-bad",
                    "qoder",
                    bad_provider,
                    None,
                    &Command::new("qodercli"),
                )
                .is_err()
        );

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("llm-providers.json");
        std::fs::write(
            &store_path,
            serde_json::json!({
                "schema_version": 1,
                "providers": [{
                    "id": "legacy-ce",
                    "name": "legacy-ce",
                    "protocol": "anthropic",
                    "base_url": "https://api.example.com",
                    "api_key": "sk-legacy",
                    "default_model": "m1",
                    "agents": ["claude-code", "codex", "pi", "opencode"],
                    "source": "local"
                }]
            })
            .to_string(),
        )
        .unwrap();
        let loaded = load_providers_from(&store_path);
        assert_eq!(loaded.providers.len(), 1);
        assert!(!provider_matches_agent(&loaded.providers[0].agents, "qoder"));
    }

    #[tokio::test]
    async fn opencode_and_pi_use_native_responses_and_proxy_falls_back_from_chat_completions() {
        // 1) OpenCode uses @ai-sdk/openai for openai-responses protocol
        let proxy = LlmProxy::start().await.unwrap();
        let resp_provider = LlmProviderConfig {
            id: "pirten-resp".into(),
            name: "pirten".into(),
            protocol: LlmProtocol::OpenaiResponses,
            base_url: "https://api.example.com".into(),
            api_key: "sk-secret".into(),
            default_model: Some("gpt-6.3-astra".into()),
            max_context_window: None,
            models: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            agents: Vec::new(),
            source: "local".into(),
        };
        let oc_binding = proxy
            .bind_session_lease_for_agent(
                "s-oc-resp",
                "opencode",
                resp_provider.clone(),
                None,
                &Command::new("opencode"),
            )
            .unwrap();
        let oc_cfg: serde_json::Value =
            serde_json::from_str(&oc_binding.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(oc_cfg["provider"]["omt-proxy"]["npm"], "@ai-sdk/openai");
        proxy.revoke_token(&oc_binding.token);

        // 2) Live loopback mock upstream that rejects /v1/chat/completions with a
        //    Responses-only 400 and succeeds on /v1/responses (SSE).
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_url = format!("http://{}", upstream.local_addr().unwrap());
        let server_task = tokio::spawn(async move {
            for expected_idx in 0..2 {
                let (mut sock, _) = upstream.accept().await.unwrap();
                let mut reader = BufReader::new(&mut sock);
                let mut req_line = String::new();
                reader.read_line(&mut req_line).await.unwrap();
                let target = req_line.split_ascii_whitespace().nth(1).unwrap_or("").to_string();
                let mut content_len = 0usize;
                let mut seen_ua = None;
                let mut seen_custom = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("user-agent") {
                            seen_ua = Some(v.trim().to_string());
                        } else if k.eq_ignore_ascii_case("x-client-marker") {
                            seen_custom = Some(v.trim().to_string());
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    reader.read_exact(&mut body).await.unwrap();
                }
                if expected_idx == 0 {
                    assert_eq!(target, "/v1/chat/completions");
                    assert_eq!(seen_ua.as_deref(), Some("opencode/latest/2.6.7/cli"));
                    let err = r#"{"error":{"code":"invalid_request_error","message":"本站当前仅开放 OpenAI Responses 协议（/v1/responses）"}}"#;
                    let resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        err.len(),
                        err
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    assert_eq!(target, "/v1/responses");
                    // Regression: fallback bridge MUST preserve client User-Agent & non-hop-by-hop headers.
                    assert_eq!(seen_ua.as_deref(), Some("opencode/latest/2.6.7/cli"));
                    assert_eq!(seen_custom.as_deref(), Some("keep-me"));
                    let req_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(req_json["model"], "gpt-6.3-astra");
                    assert_eq!(req_json["stream"], true);
                    let sse = concat!(
                        "event: response.created\n",
                        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-6.3-astra\",\"created_at\":1700000000}}\n\n",
                        "event: response.output_text.delta\n",
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello!\"}\n\n",
                        "event: response.completed\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2,\"total_tokens\":7}}}\n\n"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let mut openai_provider = resp_provider.clone();
        openai_provider.protocol = LlmProtocol::Openai;
        openai_provider.base_url = up_url;
        let binding = proxy
            .bind_session_lease_for_agent(
                "s-fallback",
                "opencode",
                openai_provider,
                None,
                &Command::new("opencode"),
            )
            .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = client
            .post(format!("{}/v1/chat/completions", proxy.base_url()))
            .bearer_auth(&binding.token)
            .header("User-Agent", "opencode/latest/2.6.7/cli")
            .header("X-Client-Marker", "keep-me")
            .json(&serde_json::json!({
                "model": "gpt-6.3-astra",
                "stream": true,
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let text = res.text().await.unwrap();
        assert!(text.contains("\"chat.completion.chunk\""));
        assert!(text.contains("\"content\":\"Hello!\""));
        assert!(text.contains("data: [DONE]"));
        proxy.revoke_token(&binding.token);
        server_task.await.unwrap();

        // 3) Direct LlmProtocol::OpenaiResponses bridge must also preserve client User-Agent
        //    (and allow provider.custom_headers to override when explicitly set).
        let upstream2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_url2 = format!("http://{}", upstream2.local_addr().unwrap());
        let server_task2 = tokio::spawn(async move {
            let (mut sock, _) = upstream2.accept().await.unwrap();
            let mut reader = BufReader::new(&mut sock);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).await.unwrap();
            let target = req_line.split_ascii_whitespace().nth(1).unwrap_or("").to_string();
            assert_eq!(target, "/v1/responses");
            let mut content_len = 0usize;
            let mut seen_ua = None;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("user-agent") {
                        seen_ua = Some(v.trim().to_string());
                    }
                }
            }
            let mut body = vec![0u8; content_len];
            if content_len > 0 {
                reader.read_exact(&mut body).await.unwrap();
            }
            assert_eq!(seen_ua.as_deref(), Some("pi/1.12.0 (linux; node/v24.24.0; x64)"));
            let sse = concat!(
                "event: response.created\n",
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_2\",\"model\":\"gpt-6.3-astra\",\"created_at\":1700000000}}\n\n",
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"PiOK\"}\n\n",
                "event: response.completed\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_2\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"total_tokens\":4}}}\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let mut direct_resp_provider = resp_provider;
        direct_resp_provider.base_url = up_url2;
        let mut pi_cmd = Command::new("pi");
        pi_cmd.current_dir(std::env::temp_dir());
        let binding2 = proxy
            .bind_session_lease_for_agent(
                "s-direct-resp",
                "pi",
                direct_resp_provider,
                None,
                &pi_cmd,
            )
            .unwrap();
        let res2 = client
            .post(format!("{}/v1/chat/completions", proxy.base_url()))
            .bearer_auth(&binding2.token)
            .header("User-Agent", "pi/1.12.0 (linux; node/v24.24.0; x64)")
            .json(&serde_json::json!({
                "model": "gpt-6.3-astra",
                "stream": true,
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res2.status(), reqwest::StatusCode::OK);
        let text2 = res2.text().await.unwrap();
        assert!(text2.contains("\"content\":\"PiOK\""));
        proxy.revoke_token(&binding2.token);
        server_task2.await.unwrap();
    }

    #[test]
    fn base_url_has_api_version_suffix_handles_versioned_presets() {
        assert!(base_url_has_api_version_suffix("https://api.openai.com/v1"));
        assert!(base_url_has_api_version_suffix("https://api.openai.com/v1/"));
        assert!(base_url_has_api_version_suffix("https://generativelanguage.googleapis.com/v1beta/openai"));
        assert!(base_url_has_api_version_suffix("https://open.bigmodel.cn/api/coding/paas/v4"));
        assert!(base_url_has_api_version_suffix("https://ark.cn-beijing.volces.com/api/v3"));
        assert!(base_url_has_api_version_suffix("https://api.groq.com/openai/v1"));
        assert!(!base_url_has_api_version_suffix("https://api.openai.com"));
        assert!(!base_url_has_api_version_suffix("https://openrouter.ai/api"));
        assert!(!base_url_has_api_version_suffix("https://opencode.ai/inference/go/anthropic"));
    }

    #[test]
    fn apply_bridge_client_headers_strips_proxy_auth_and_connection_listed_headers() {
        let client = reqwest::Client::new();
        let provider = LlmProviderConfig {
            id: "p1".into(),
            name: "p1".into(),
            protocol: LlmProtocol::OpenaiResponses,
            base_url: "https://api.example.com/v1".into(),
            api_key: "k".into(),
            default_model: None,
            max_context_window: None,
            models: Vec::new(),
            agents: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            source: "local".into(),
        };
        let headers = vec![
            ("Connection".into(), "keep-alive, X-Hop-Secret".into()),
            ("Proxy-Authorization".into(), "Basic abc".into()),
            ("X-Hop-Secret".into(), "should-not-forward".into()),
            ("User-Agent".into(), "pi/1.12.0".into()),
        ];
        let (builder, _, _) =
            apply_bridge_client_headers(client.post("https://api.example.com/v1/responses"), &headers, &provider);
        let built = builder.build().unwrap();
        assert!(built.headers().get("proxy-authorization").is_none());
        assert!(built.headers().get("x-hop-secret").is_none());
        assert_eq!(built.headers().get("user-agent").unwrap(), "pi/1.12.0");
    }

    #[test]
    fn rewrites_unsupported_codex_models_for_provider_lease_without_breaking_configured_models() {
        let provider = LlmProviderConfig {
            id: "opencode".into(),
            name: "opencode".into(),
            protocol: LlmProtocol::Anthropic,
            base_url: "https://opencode.ai/inference/go/anthropic".into(),
            api_key: "k".into(),
            default_model: Some("deepseek-v4.1-flash".into()),
            max_context_window: Some(1_048_576),
            models: vec![
                LlmProviderModelConfig {
                    id: "deepseek-v4.1-flash".into(),
                    display_name: "deepseek-v4.1-flash".into(),
                    supports_vision: true,
                    thinking_levels: Vec::new(),
                    default_thinking_level: None,
                    context_window: Some(1_048_576),
                    effective_context_window: None,
                    max_output_tokens: Some(131_072),
                },
                LlmProviderModelConfig {
                    id: "glm-5".into(),
                    display_name: "glm-5".into(),
                    supports_vision: false,
                    thinking_levels: Vec::new(),
                    default_thinking_level: None,
                    context_window: None,
                    effective_context_window: None,
                    max_output_tokens: None,
                },
            ],
            agents: Vec::new(),
            custom_headers: HashMap::new(),
            extra_env: HashMap::new(),
            extra_args: Vec::new(),
            source: "local".into(),
        };

        // Stale OpenAI rollout model during Codex compaction -> rewritten to active model.
        let mut compact_body = br#"{"model":"gpt-6.3-astra","input":"compact"}"#.to_vec();
        rewrite_unsupported_provider_model("codex", &provider, None, &mut compact_body);
        let parsed: serde_json::Value = serde_json::from_slice(&compact_body).unwrap();
        assert_eq!(parsed["model"], "deepseek-v4.1-flash");

        // Codex auto-review guardian model -> rewritten to selected model when set.
        let mut review_body = br#"{"model":"codex-auto-review","input":"review"}"#.to_vec();
        rewrite_unsupported_provider_model("codex", &provider, Some("glm-5"), &mut review_body);
        let parsed: serde_json::Value = serde_json::from_slice(&review_body).unwrap();
        assert_eq!(parsed["model"], "glm-5");

        // Explicitly configured alternate model on the same provider -> preserved!
        let mut alt_body = br#"{"model":"glm-5","input":"hi"}"#.to_vec();
        rewrite_unsupported_provider_model("codex", &provider, None, &mut alt_body);
        let parsed: serde_json::Value = serde_json::from_slice(&alt_body).unwrap();
        assert_eq!(parsed["model"], "glm-5");

        // Provider with empty model catalog (free-form OpenAI gateway) -> preserves custom model,
        // but Anthropic Codex lease still rewrites stale OpenAI slugs.
        let mut free_anthropic = provider.clone();
        free_anthropic.models.clear();
        let mut stale_body = br#"{"model":"gpt-6.3-astra","input":"hi"}"#.to_vec();
        rewrite_unsupported_provider_model("codex", &free_anthropic, None, &mut stale_body);
        let parsed: serde_json::Value = serde_json::from_slice(&stale_body).unwrap();
        assert_eq!(parsed["model"], "deepseek-v4.1-flash");

        let mut free_openai = free_anthropic.clone();
        free_openai.protocol = LlmProtocol::Openai;
        let mut custom_body = br#"{"model":"gpt-5.4","input":"hi"}"#.to_vec();
        rewrite_unsupported_provider_model("codex", &free_openai, None, &mut custom_body);
        let parsed: serde_json::Value = serde_json::from_slice(&custom_body).unwrap();
        assert_eq!(parsed["model"], "gpt-5.4");
    }

    #[tokio::test]
    async fn test_provider_connection_sends_both_x_api_key_and_bearer_for_anthropic() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut sock);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).await.unwrap();
            assert!(
                req_line.starts_with("POST /api/v1/messages "),
                "unexpected request line: {req_line}"
            );
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 || line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            let lower = headers.to_ascii_lowercase();
            let has_bearer = lower.contains("authorization: bearer sk-bearer-only-test");
            let has_x_api_key = lower.contains("x-api-key: sk-bearer-only-test");
            let has_version = lower.contains("anthropic-version: 2023-06-01");
            let (status, body) = if has_bearer && has_x_api_key && has_version {
                ("200 OK", r#"{"id":"msg_ok","type":"message"}"#)
            } else {
                (
                    "401 Unauthorized",
                    r#"{"type":"error","error":{"type":"authentication_error","message":"missing bearer"}}"#,
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let result = test_provider_connection(
            None,
            "anthropic",
            &format!("http://127.0.0.1:{port}/api"),
            Some("sk-bearer-only-test"),
            Some("deepseek-v4.1-flash-1017"),
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert!(result.ok, "expected 200 OK, got: {:?}", result);
        assert_eq!(result.status_code, Some(200));
    }
}

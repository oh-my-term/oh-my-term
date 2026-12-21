use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use omt_common::models::{AuditEntry, OAuthProvider, OAuthRedirectUris};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

use crate::auth::AuthUser;
use crate::oauth::check_endpoint_overrides;
use crate::server::AppState;

// GET /api/v1/admin/oauth-providers

pub async fn handle_list_providers(State(state): State<Arc<AppState>>) -> Response {
    let providers = state.store.list_oauth_providers().await.unwrap_or_default();
    (StatusCode::OK, Json(providers)).into_response()
}

// POST /api/v1/admin/oauth-providers

#[derive(Deserialize)]
pub struct CreateProviderRequest {
    pub id: String,
    pub display_name: String,
    pub provider_type: String,
    pub app_id: String,
    pub app_secret: String,
    pub redirect_uri: Option<String>,
    pub redirect_uris: Option<OAuthRedirectUris>,
    #[serde(default)]
    pub native_callback_supported: bool,
    #[serde(default)]
    pub native_callback_registered: bool,
    #[serde(default)]
    pub native_scope_confirmed: bool,
    pub config_json: Option<String>,
}

type ProviderError = (StatusCode, Json<Value>);

fn provider_error(status: StatusCode, message: &str) -> ProviderError {
    (status, Json(json!({"error": message})))
}

fn invalid_provider(message: &str) -> ProviderError {
    provider_error(StatusCode::BAD_REQUEST, message)
}

async fn validate_provider_config(
    id: &str,
    provider_type: &str,
    config: &str,
) -> Result<(), ProviderError> {
    const INVALID: &str = "invalid provider config";
    if provider_type == "dingtalk" && !config.trim().is_empty() {
        let Ok(Value::Object(fields)) = serde_json::from_str(config) else {
            return Err(invalid_provider(INVALID));
        };
        if fields
            .get("auto_create_user")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err(invalid_provider(INVALID));
        }
    }
    // Parsing the GitHub/Google endpoint overrides validates the whole config.
    if let Err(error) = check_endpoint_overrides(provider_type, config).await {
        tracing::warn!(provider_type, provider_id = id, %error, "refused OAuth provider config");
        return Err(invalid_provider(INVALID));
    }
    Ok(())
}

// The id appears in callback URLs and DOM attributes.
fn is_valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_redirect_uri(raw: &str) -> Result<(), &'static str> {
    let parsed = url::Url::parse(raw).map_err(|_| "invalid OAuth callback URL")?;
    if parsed.scheme() != "https" {
        return Err("OAuth callback URL must use HTTPS");
    }
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("invalid OAuth callback URL");
    }
    Ok(())
}

const MAX_BROWSER_CALLBACKS: usize = 8;

fn server_origin_callback_error(
    state: &crate::server::AppState,
    provider_type: &str,
    provider_id: &str,
    browser: &[String],
) -> Option<String> {
    if !matches!(provider_type, "feishu" | "google" | "github") {
        return None;
    }
    let base = state.base_url();
    let base = base.trim_end_matches('/');
    let server_origin = url::Url::parse(base)
        .ok()
        .map(|u| u.origin().ascii_serialization());
    if server_origin.is_some_and(|origin| {
        browser.iter().any(|raw| {
            url::Url::parse(raw).is_ok_and(|url| url.origin().ascii_serialization() == origin)
        })
    }) {
        return None;
    }
    Some(format!(
        "browser callback on this server's origin required for feishu/google/github — \
register {base}/oauth-callback/{provider_id} in the provider console and submit it \
in the provider form (mobile system-browser sign-in lands only there)"
    ))
}

/// trim + drop empties + de-duplicate preserving first-seen order.
fn clean_uri_list(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for uri in raw {
        let trimmed = uri.trim();
        if !trimmed.is_empty() && !out.iter().any(|kept| kept == trimmed) {
            out.push(if uri.len() == trimmed.len() {
                uri
            } else {
                trimmed.to_owned()
            });
        }
    }
    out
}

fn normalize_redirect_uris(
    redirect_uris: Option<OAuthRedirectUris>,
    legacy_redirect_uri: Option<String>,
) -> Result<OAuthRedirectUris, &'static str> {
    let mut redirects = match redirect_uris {
        Some(redirects) => redirects,
        None => {
            let legacy = legacy_redirect_uri
                .filter(|uri| !uri.trim().is_empty())
                .ok_or("browser OAuth callback URL required")?;
            OAuthRedirectUris {
                browser: vec![legacy],
                ..Default::default()
            }
        }
    };
    redirects.browser = clean_uri_list(redirects.browser);
    redirects.desktop = clean_uri_list(redirects.desktop);
    redirects.android = clean_uri_list(redirects.android);
    if redirects.browser.len() > MAX_BROWSER_CALLBACKS {
        return Err("too many browser callback URLs (max 8)");
    }
    for uri in redirects
        .browser
        .iter()
        .chain(&redirects.desktop)
        .chain(&redirects.android)
    {
        validate_redirect_uri(uri)?;
    }
    fill_legacy_callbacks(&mut redirects);
    Ok(redirects)
}

fn fill_legacy_callbacks(redirects: &mut OAuthRedirectUris) {
    for legacy in [&mut redirects.desktop, &mut redirects.android] {
        if legacy.is_empty() {
            legacy.clone_from(&redirects.browser);
        }
    }
}

async fn prepare_callbacks(
    state: &AppState,
    id: &str,
    provider_type: &str,
    scope_confirmed: bool,
    mut redirects: OAuthRedirectUris,
) -> Result<OAuthRedirectUris, ProviderError> {
    if matches!(provider_type, "feishu" | "dingtalk" | "google") && !scope_confirmed {
        return Err(invalid_provider(&format!(
            "{provider_type} scope not confirmed"
        )));
    }
    redirects.browser = clean_uri_list(redirects.browser);
    if redirects.browser.len() > MAX_BROWSER_CALLBACKS {
        return Err(invalid_provider("too many browser callback URLs (max 8)"));
    }
    if let Some(error) = server_origin_callback_error(state, provider_type, id, &redirects.browser)
    {
        return Err(invalid_provider(&error));
    }
    fill_legacy_callbacks(&mut redirects);
    Ok(redirects)
}

fn encrypt_provider_secret(state: &AppState, secret: &str) -> Result<String, ProviderError> {
    let crypto = state.crypto.as_ref().ok_or_else(|| {
        provider_error(StatusCode::SERVICE_UNAVAILABLE, "encryption not configured")
    })?;
    crypto.encrypt(secret).map_err(|error| {
        tracing::error!(%error, "encrypt app_secret");
        provider_error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })
}

async fn insert_provider_audit(
    state: &AppState,
    user_id: String,
    addr: SocketAddr,
    headers: &HeaderMap,
    action: &str,
    provider_id: &str,
) {
    let entry = AuditEntry {
        id: 0,
        user_id,
        device_id: String::new(),
        action: action.to_owned(),
        source_ip: crate::net::rate_limit_ip(headers, &addr, state.trust_proxy),
        token_prefix: String::new(),
        details: json!({"provider_id": provider_id}).to_string(),
        created_at: Utc::now(),
    };
    if let Err(error) = state.store.insert_audit(&entry).await {
        tracing::warn!(provider_id, action, %error, "could not audit OAuth provider change");
    }
}

pub async fn handle_create_provider(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateProviderRequest>,
) -> Result<Json<Value>, ProviderError> {
    if !is_valid_provider_id(&req.id) {
        return Err(invalid_provider(
            "provider id must match ^[A-Za-z0-9_-]{1,64}$",
        ));
    }
    if req.native_callback_registered && !req.native_callback_supported {
        return Err(invalid_provider(
            "native callback cannot be registered when unsupported",
        ));
    }

    let redirects =
        normalize_redirect_uris(req.redirect_uris, req.redirect_uri).map_err(invalid_provider)?;
    let config_json = req.config_json.unwrap_or_default();
    validate_provider_config(&req.id, &req.provider_type, &config_json).await?;
    let redirect_uris = prepare_callbacks(
        &state,
        &req.id,
        &req.provider_type,
        req.native_scope_confirmed,
        redirects,
    )
    .await?;
    let app_secret_encrypted = encrypt_provider_secret(&state, &req.app_secret)?;
    let now = Utc::now();
    let provider = OAuthProvider {
        id: req.id,
        display_name: req.display_name,
        provider_type: req.provider_type,
        app_id: req.app_id,
        app_secret_encrypted,
        redirect_uri: redirect_uris.browser.first().cloned().unwrap_or_default(),
        redirect_uris,
        native_callback_supported: req.native_callback_supported,
        native_callback_registered: req.native_callback_registered,
        enabled: true,
        config_json,
        native_scope_confirmed: req.native_scope_confirmed,
        created_at: now,
        updated_at: now,
    };
    if let Err(error) = state.store.create_oauth_provider(&provider).await {
        if error.is_unique_violation() {
            return Err(provider_error(
                StatusCode::CONFLICT,
                "provider id already exists",
            ));
        }
        tracing::error!(%error, "create oauth provider");
        return Err(provider_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        ));
    }
    insert_provider_audit(
        &state,
        auth_user.user_id,
        addr,
        &headers,
        "admin_create_oauth_provider",
        &provider.id,
    )
    .await;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct UpdateProviderRequest {
    pub display_name: Option<String>,
    pub provider_type: Option<String>,
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub redirect_uri: Option<String>,
    pub redirect_uris: Option<OAuthRedirectUris>,
    pub native_callback_supported: Option<bool>,
    pub native_callback_registered: Option<bool>,
    pub native_scope_confirmed: Option<bool>,
    pub config_json: Option<String>,
    pub enabled: Option<bool>,
}

pub async fn handle_update_provider(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateProviderRequest>,
) -> Result<Json<Value>, ProviderError> {
    let existing = state
        .store
        .get_oauth_provider(&id)
        .await
        .map_err(|_| provider_error(StatusCode::NOT_FOUND, "provider not found"))?;
    let redirects = if req.redirect_uris.is_some() || req.redirect_uri.is_some() {
        normalize_redirect_uris(req.redirect_uris, req.redirect_uri).map_err(invalid_provider)?
    } else {
        existing.redirect_uris
    };
    let native_callback_supported = req
        .native_callback_supported
        .unwrap_or(existing.native_callback_supported);
    let native_callback_registered = req
        .native_callback_registered
        .unwrap_or(existing.native_callback_registered);
    if native_callback_registered && !native_callback_supported {
        return Err(invalid_provider(
            "native callback cannot be registered when unsupported",
        ));
    }

    let type_changed = req
        .provider_type
        .as_ref()
        .is_some_and(|kind| kind != &existing.provider_type);
    let app_changed = req
        .app_id
        .as_ref()
        .is_some_and(|app| app != &existing.app_id);
    let provider_type = req.provider_type.unwrap_or(existing.provider_type);
    // A sparse edit can preserve an old config. Changing to a type with
    // structured options must also validate any inherited config.
    let validate = req.config_json.is_some()
        || (type_changed && matches!(provider_type.as_str(), "github" | "dingtalk" | "google"));
    let config_json = req.config_json.unwrap_or(existing.config_json);
    if validate {
        validate_provider_config(&existing.id, &provider_type, &config_json).await?;
    }
    let native_scope_confirmed = req
        .native_scope_confirmed
        .unwrap_or(!type_changed && !app_changed && existing.native_scope_confirmed);
    let redirect_uris = prepare_callbacks(
        &state,
        &existing.id,
        &provider_type,
        native_scope_confirmed,
        redirects,
    )
    .await?;
    let app_secret_encrypted = match req.app_secret {
        Some(secret) => encrypt_provider_secret(&state, &secret)?,
        None => existing.app_secret_encrypted,
    };
    let updated = OAuthProvider {
        id: existing.id,
        display_name: req.display_name.unwrap_or(existing.display_name),
        provider_type,
        app_id: req.app_id.unwrap_or(existing.app_id),
        app_secret_encrypted,
        redirect_uri: redirect_uris.browser.first().cloned().unwrap_or_default(),
        redirect_uris,
        native_callback_supported,
        native_callback_registered,
        enabled: req.enabled.unwrap_or(existing.enabled),
        config_json,
        native_scope_confirmed,
        created_at: existing.created_at,
        updated_at: Utc::now(),
    };
    if let Err(error) = state.store.update_oauth_provider(&updated).await {
        tracing::error!(%error, "update oauth provider");
        return Err(provider_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        ));
    }
    insert_provider_audit(
        &state,
        auth_user.user_id,
        addr,
        &headers,
        "admin_update_oauth_provider",
        &id,
    )
    .await;
    Ok(Json(json!({"ok": true})))
}

pub async fn handle_delete_provider(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ProviderError> {
    if let Err(error) = state.store.delete_oauth_provider(&id).await {
        tracing::error!(%error, "delete oauth provider");
        return Err(provider_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        ));
    }
    insert_provider_audit(
        &state,
        auth_user.user_id,
        addr,
        &headers,
        "admin_delete_oauth_provider",
        &id,
    )
    .await;
    Ok(Json(json!({"ok": true})))
}

// GET /api/v1/admin/settings

pub async fn handle_get_settings(State(state): State<Arc<AppState>>) -> Response {
    use crate::file_relay::CONFIG_KEY_FILE_TRANSFER_RELAY_BPS;
    use crate::handler_auth::{
        OPEN_REGISTRATION, PASSWORD_LOGIN_ENABLED, PASSWORD_REGISTRATION_ENABLED,
        PROVIDER_REGISTRATION_ENABLED, REGISTRATION_APPROVAL_REQUIRED, settings_for_display,
    };
    use crate::p2p_policy::CONFIG_KEY_RELAY_ENABLED;

    let settings = settings_for_display(
        &state,
        &[
            OPEN_REGISTRATION,
            PASSWORD_LOGIN_ENABLED,
            REGISTRATION_APPROVAL_REQUIRED,
            PASSWORD_REGISTRATION_ENABLED,
            PROVIDER_REGISTRATION_ENABLED,
            CONFIG_KEY_RELAY_ENABLED,
            CONFIG_KEY_FILE_TRANSFER_RELAY_BPS,
        ],
    )
    .await;
    let value = |key: &str| settings.get(key).map_or("", String::as_str);
    let relay_bps = value(CONFIG_KEY_FILE_TRANSFER_RELAY_BPS)
        .trim()
        .parse::<u64>()
        .unwrap_or(0);

    Json(serde_json::json!({
        "open_registration": value(OPEN_REGISTRATION) == "1",
        "password_login_enabled": value(PASSWORD_LOGIN_ENABLED) != "0",
        "registration_approval_required": value(REGISTRATION_APPROVAL_REQUIRED) == "1",
        "password_registration_enabled": value(PASSWORD_REGISTRATION_ENABLED) == "1",
        "provider_registration_enabled": value(PROVIDER_REGISTRATION_ENABLED) == "1",
        "p2p_relay_enabled": matches!(value(CONFIG_KEY_RELAY_ENABLED), "" | "1"),
        "file_transfer_relay_bps": relay_bps,
    }))
    .into_response()
}

// PUT /api/v1/admin/settings

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettingsRequest {
    pub open_registration: Option<bool>,
    pub password_login_enabled: Option<bool>,
    pub registration_approval_required: Option<bool>,
    pub password_registration_enabled: Option<bool>,
    pub provider_registration_enabled: Option<bool>,
    /// Relay master switch §5: whether the relayed input fallback exists at
    /// all (validated + canonicalized on write). Per-user relay policy is a
    /// users-row column now (see p2p_policy) — not settable here.
    pub p2p_relay_enabled: Option<bool>,
    /// Retired 2026-09-16 together with the global allowlist. serde would
    /// silently DROP unknown fields, so a stale admin page could get a 200
    /// while its allowlist edit did nothing — the handler rejects any
    /// payload carrying them.
    pub p2p_relay_mode: Option<String>,
    pub p2p_relay_allowlist: Option<String>,
    /// File-transfer relay bandwidth default, bytes/sec (0 = unlimited;
    /// validated on write — see omts::file_relay::MAX_POLICY_BPS).
    pub file_transfer_relay_bps: Option<u64>,
}

pub async fn handle_update_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<UpdateSettingsRequest>,
) -> Response {
    // Retired relay-policy fields first, before ANY write: a stale admin
    // page (opened before the upgrade) still submits them, and a silent
    // drop would report success while the allowlist edit did nothing.
    if req.p2p_relay_mode.is_some() || req.p2p_relay_allowlist.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "p2p_relay_mode/p2p_relay_allowlist are retired: per-user relay access now lives in the user list's Configure dialog; reload the admin page"
            })),
        )
            .into_response();
    }
    // Relay master switch §5 — same canonicalization contract as the
    // config-set API: invalid values are a 400 here, never a silent degrade.
    // Validated BEFORE any set_config runs (review M2: the admin UI now
    // always submits these fields alongside open_registration — a late
    // 400 must not leave the registration flip half-committed and unaudited).
    let mut config_updates: Vec<(&str, String)> = Vec::new();
    for (key, enabled) in [
        (crate::handler_auth::OPEN_REGISTRATION, req.open_registration),
        (crate::handler_auth::REGISTRATION_APPROVAL_REQUIRED, req.registration_approval_required),
        (crate::handler_auth::PASSWORD_REGISTRATION_ENABLED, req.password_registration_enabled),
        (crate::handler_auth::PROVIDER_REGISTRATION_ENABLED, req.provider_registration_enabled),
        (crate::handler_auth::PASSWORD_LOGIN_ENABLED, req.password_login_enabled),
    ] {
        if let Some(enabled) = enabled {
            config_updates.push((key, if enabled { "1" } else { "0" }.to_string()));
        }
    }
    if let Some(enabled) = req.p2p_relay_enabled {
        config_updates.push((
            crate::p2p_policy::CONFIG_KEY_RELAY_ENABLED,
            if enabled {
                "1".to_string()
            } else {
                "0".to_string()
            },
        ));
    }
    // Global file-transfer relay bandwidth default (bytes/sec; 0 =
    // unlimited) — validated before any write, same contract as above.
    if let Some(bps) = req.file_transfer_relay_bps {
        if bps > crate::file_relay::MAX_POLICY_BPS {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "file_transfer_relay_bps must be 0..={}",
                        crate::file_relay::MAX_POLICY_BPS
                    )
                })),
            )
                .into_response();
        }
        config_updates.push((
            crate::file_relay::CONFIG_KEY_FILE_TRANSFER_RELAY_BPS,
            bps.to_string(),
        ));
    }

    let mut changes = serde_json::Map::new();
    if let Err(error) = state.store.set_configs(&config_updates).await {
        tracing::error!(%error, "set admin settings");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal error"})),
        ).into_response();
    }
    for (key, value) in &config_updates {
        changes.insert((*key).into(), serde_json::json!(value));
    }
    if let Some(open_registration) = req.open_registration {
        changes.insert(crate::handler_auth::OPEN_REGISTRATION.into(), serde_json::json!(open_registration));
    }
    let details = serde_json::Value::Object(changes).to_string();

    let remote_ip = crate::net::rate_limit_ip(&headers, &addr, state.trust_proxy);
    let _ = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: auth_user.user_id.clone(),
            device_id: String::new(),
            action: "admin_update_settings".to_string(),
            source_ip: remote_ip,
            token_prefix: String::new(),
            details,
            created_at: Utc::now(),
        })
        .await;

    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

// GET /api/v1/admin/audit-log

pub async fn handle_get_audit_log(State(state): State<Arc<AppState>>) -> Response {
    let entries = state.store.admin_list_audit(100).await.unwrap_or_default();
    (StatusCode::OK, Json(entries)).into_response()
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_utils::{
        TestServer, TestServerFlags, api_get, api_request, test_cookie, test_server,
        test_server_with_flags,
    };
    use reqwest::Method;
    use serde_json::{Value, json};

    const PROVIDERS: &str = "/api/v1/admin/oauth-providers";
    const TEST_SECRET: &str = "test-crypto-secret-32-bytes-long!";
    const APP_ORIGIN: &str = "https://app.example.com";
    const APP_CALLBACK: &str = "https://app.example.com/callback";

    struct ProviderApi {
        server: TestServer,
        cookie: String,
    }

    impl ProviderApi {
        async fn new(secret: &str, origin: Option<&str>) -> Self {
            let server = test_server_with_flags(TestServerFlags {
                crypto_secret: Some(secret.into()),
                server_url: origin.map(str::to_owned),
                ..Default::default()
            })
            .await;
            let cookie = test_cookie(&server).await;
            Self { server, cookie }
        }

        async fn request(
            &self,
            method: Method,
            id: Option<&str>,
            data: Option<&Value>,
        ) -> Result<(), String> {
            let path = id.map(|id| format!("{PROVIDERS}/{id}"));
            let response = api_request(
                &self.server,
                method,
                path.as_deref().unwrap_or(PROVIDERS),
                &self.cookie,
                data,
            )
            .await;
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            match status {
                StatusCode::OK => {
                    assert_eq!(body, json!({"ok": true}));
                    Ok(())
                }
                StatusCode::BAD_REQUEST => {
                    let error = body["error"].as_str().expect("provider error");
                    assert_eq!(body, json!({"error": error}));
                    Err(error.to_owned())
                }
                _ => panic!("unexpected provider response {status}: {body}"),
            }
        }

        async fn create(&self, data: &Value) -> Result<(), String> {
            self.request(Method::POST, None, Some(data)).await
        }

        async fn update(&self, id: &str, data: &Value) -> Result<(), String> {
            self.request(Method::PUT, Some(id), Some(data)).await
        }

        async fn get(&self, id: &str) -> OAuthProvider {
            self.server
                .state
                .store
                .get_oauth_provider(id)
                .await
                .unwrap()
        }
    }

    fn scoped_provider(kind: &str) -> Value {
        let (name, app_id, native) = match kind {
            "feishu" => ("Feishu", "cli_x", true),
            "dingtalk" => ("DingTalk", "client_id", true),
            "google" => ("Google", "google-client", false),
            _ => panic!("unexpected provider {kind}"),
        };
        let mut request = json!({
            "id": format!("{kind}-test"),
            "display_name": name,
            "provider_type": kind,
            "app_id": app_id,
            "app_secret": "s",
            "redirect_uris": {"browser": [], "desktop": [], "android": []},
            "native_callback_supported": native,
            "native_callback_registered": native,
            "native_scope_confirmed": true,
        });
        if kind == "google" {
            request["redirect_uris"]["browser"] =
                json!([format!("{APP_ORIGIN}/oauth-callback/google-test")]);
        }
        request
    }

    #[tokio::test]
    async fn feishu_needs_both_scope_confirmation_and_a_local_browser_callback() {
        let api = ProviderApi::new("secret", None).await;
        let mut request = scoped_provider("feishu");
        request["native_scope_confirmed"] = json!(false);
        assert_eq!(
            api.create(&request).await.unwrap_err(),
            "feishu scope not confirmed"
        );

        request["native_scope_confirmed"] = json!(true);
        let missing = api.create(&request).await.unwrap_err();
        assert!(missing.contains("browser callback on this server's origin required"));
        assert!(matches!(
            api.server
                .state
                .store
                .get_oauth_provider("feishu-test")
                .await,
            Err(omts_storage::StorageError::NotFound)
        ));

        let api = ProviderApi::new("secret", Some(APP_ORIGIN)).await;
        request["redirect_uris"]["browser"] =
            json!(["https://mirror.example.com/oauth-callback/feishu-test"]);
        assert!(
            api.create(&request)
                .await
                .unwrap_err()
                .contains("browser callback on this server's origin required")
        );
        let callback = format!("{APP_ORIGIN}/oauth-callback/feishu-test");
        request["redirect_uris"]["browser"] = json!([callback]);
        api.create(&request).await.unwrap();
        let stored = api.get("feishu-test").await;
        assert!(stored.native_scope_confirmed);
        assert_eq!(stored.redirect_uris.browser, [callback]);
    }

    #[tokio::test]
    async fn scoped_providers_validate_config_before_saving() {
        let dingtalk = ["{not-json", r#"{"auto_create_user":"yes"}"#, "[1,2,3]"];
        let google = [
            "{not-json",
            r#"{"auto_create_user":"yes"}"#,
            r#"{"token_url":"http://127.0.0.1:1/token"}"#,
            r#"{"allowed_domains":"corp.test"}"#,
            r#"{"allowed_domains":["user@corp.test"]}"#,
            r#"{"token_url":"ftp://x/token","userinfo_url":"http://x/u"}"#,
        ];
        let auto_create = r#"{"auto_create_user":true}"#;
        for (kind, origin, invalid, valid) in [
            ("dingtalk", None, dingtalk.as_slice(), auto_create),
            (
                "google",
                Some(APP_ORIGIN),
                google.as_slice(),
                r#"{"auto_create_user":true,"allowed_domains":["Corp.Test"]}"#,
            ),
        ] {
            let api = ProviderApi::new("secret", origin).await;
            let mut request = scoped_provider(kind);
            request["native_scope_confirmed"] = json!(false);
            request["config_json"] = json!(auto_create);
            assert_eq!(
                api.create(&request).await.unwrap_err(),
                format!("{kind} scope not confirmed")
            );

            request["native_scope_confirmed"] = json!(true);
            for bad in invalid {
                request["config_json"] = json!(bad);
                assert_eq!(
                    api.create(&request).await.unwrap_err(),
                    "invalid provider config",
                    "{kind} {bad}"
                );
            }
            request["config_json"] = json!(valid);
            api.create(&request).await.unwrap();
            let stored = api.get(&format!("{kind}-test")).await;
            assert!(stored.native_scope_confirmed);
            assert_eq!(stored.config_json, valid);
        }
    }

    #[tokio::test]
    async fn dingtalk_accepts_no_browser_or_auto_create_config() {
        let api = ProviderApi::new("secret", None).await;
        api.create(&scoped_provider("dingtalk")).await.unwrap();
        let stored = api.get("dingtalk-test").await;
        assert!(stored.config_json.is_empty());
        assert!(stored.redirect_uris.browser.is_empty());
    }

    #[tokio::test]
    async fn provider_changes_recheck_inherited_config_and_reset_app_permissions() {
        for (id, kind, origin, callback, config) in [
            (
                "switch-test",
                "dingtalk",
                None,
                "https://example.com/callback",
                "",
            ),
            (
                "switch-google",
                "google",
                Some(APP_ORIGIN),
                APP_CALLBACK,
                "",
            ),
            (
                "switch-bad-config",
                "dingtalk",
                None,
                "https://example.com/callback",
                "{",
            ),
        ] {
            let api = ProviderApi::new("secret", origin).await;
            let original = OAuthProvider {
                display_name: "Feishu".into(),
                app_id: "old-app".into(),
                app_secret_encrypted: "encrypted".into(),
                native_callback_supported: true,
                native_callback_registered: true,
                config_json: config.into(),
                native_scope_confirmed: true,
                ..omts_storage::test_support::provider(id, "feishu", callback, Utc::now())
            };
            api.server
                .state
                .store
                .create_oauth_provider(&original)
                .await
                .unwrap();

            let mut change = json!({"provider_type":kind});
            if !config.is_empty() {
                change["native_scope_confirmed"] = json!(true);
                assert_eq!(
                    api.update(id, &change).await.unwrap_err(),
                    "invalid provider config"
                );
                assert_eq!(api.get(id).await.provider_type, "feishu");
                continue;
            }
            let error = format!("{kind} scope not confirmed");
            assert_eq!(api.update(id, &change).await.unwrap_err(), error);
            change["app_id"] = json!("new-app");
            assert_eq!(api.update(id, &change).await.unwrap_err(), error);
            assert_eq!(api.get(id).await.app_id, "old-app");

            change["native_scope_confirmed"] = json!(true);
            api.update(id, &change).await.unwrap();
            let stored = api.get(id).await;
            assert_eq!(stored.provider_type, kind);
            assert_eq!(stored.app_id, "new-app");
            assert!(stored.native_scope_confirmed);
            assert_eq!(stored.app_secret_encrypted, original.app_secret_encrypted);
            assert_eq!(
                api.update(id, &json!({"app_id":"another-app"}))
                    .await
                    .unwrap_err(),
                error
            );
            assert_eq!(api.get(id).await.app_id, "new-app");
        }
    }

    // The admin UI now always submits the policy fields alongside
    // open_registration: an invalid payload must 400 WITHOUT leaving a
    // half-applied open_registration flip behind (validation runs before any
    // write).
    #[tokio::test]
    async fn invalid_settings_payload_writes_nothing() {
        let srv = crate::test_utils::test_server().await;
        let state = &srv.state;
        state
            .store
            .set_config("open_registration", "false")
            .await
            .expect("seed closed registration");

        let resp = handle_update_settings(
            axum::extract::State(std::sync::Arc::clone(state)),
            axum::Extension(crate::auth::AuthUser {
                user_id: "admin".to_string(),
                username: "admin".to_string(),
                role: "admin".to_string(),
                auth_version: 1,
            }),
            axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            axum::http::HeaderMap::new(),
            Json(UpdateSettingsRequest {
                open_registration: Some(true),
                password_login_enabled: None,
                registration_approval_required: None,
                password_registration_enabled: None,
                provider_registration_enabled: None,
                p2p_relay_enabled: None,
                p2p_relay_mode: None,
                p2p_relay_allowlist: None,
                file_transfer_relay_bps: Some(crate::file_relay::MAX_POLICY_BPS + 1),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // get_config: empty string = key absent.
        assert_eq!(
            state
                .store
                .get_config("open_registration")
                .await
                .expect("read back"),
            "false",
            "no partial write may survive a 400"
        );
        assert_eq!(
            state
                .store
                .get_config(crate::file_relay::CONFIG_KEY_FILE_TRANSFER_RELAY_BPS)
                .await
                .expect("read bps key"),
            "",
            "invalid file_transfer_relay_bps must not be persisted"
        );
    }

    #[tokio::test]
    async fn retired_p2p_relay_fields_are_rejected_with_no_writes() {
        let srv = crate::test_utils::test_server().await;
        let state = &srv.state;
        state
            .store
            .set_config("open_registration", "false")
            .await
            .expect("seed closed registration");

        let resp = handle_update_settings(
            axum::extract::State(std::sync::Arc::clone(state)),
            axum::Extension(crate::auth::AuthUser {
                user_id: "admin".to_string(),
                username: "admin".to_string(),
                role: "admin".to_string(),
                auth_version: 1,
            }),
            axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            axum::http::HeaderMap::new(),
            Json(UpdateSettingsRequest {
                open_registration: Some(true),
                password_login_enabled: None,
                registration_approval_required: None,
                password_registration_enabled: None,
                provider_registration_enabled: None,
                p2p_relay_enabled: Some(true),
                p2p_relay_mode: Some("allowlist".to_string()),
                p2p_relay_allowlist: Some("alice".to_string()),
                file_transfer_relay_bps: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            state
                .store
                .get_config("open_registration")
                .await
                .expect("read back"),
            "false",
            "the retired-field rejection must precede every write"
        );
    }

    const SETTINGS: &str = "/api/v1/admin/settings";

    async fn put_settings(srv: &TestServer, cookie: &str, changes: Value) -> reqwest::Response {
        api_request(srv, reqwest::Method::PUT, SETTINGS, cookie, Some(&changes)).await
    }

    async fn public_providers(srv: &TestServer) -> Value {
        let resp = srv
            .no_redirect_client()
            .get(format!("{}/auth/providers", srv.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json().await.unwrap()
    }

    #[tokio::test]
    async fn retired_grants_cannot_be_set_by_admin() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let unlock = api_request(
            &srv, Method::POST, "/api/v1/admin/settings/unlock-mirror", &cookie,
            Some(&json!({"acknowledged": true})),
        ).await;
        assert_eq!(unlock.status(), StatusCode::NOT_FOUND);
        for changes in [
            json!({"oauth_allowed_origins": "https://untrusted.example"}),
            json!({"confirm_unreachable_mirror": true}),
        ] {
            let response = put_settings(&srv, &cookie, changes).await;
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        }
    }

    #[tokio::test]
    async fn settings_distinguish_missing_keys_from_a_database_error() {
        let srv = test_server().await;
        async fn body(response: Response) -> serde_json::Value {
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        let admin = || handle_get_settings(State(srv.state.clone()));
        let public = || crate::handler_auth::handle_list_providers(State(srv.state.clone()));
        let mut expected = serde_json::json!({
            "open_registration": false,
            "password_login_enabled": true,
            "registration_approval_required": false,
            "password_registration_enabled": false,
            "provider_registration_enabled": false,
            "p2p_relay_enabled": true,
            "file_transfer_relay_bps": 0,
        });
        assert_eq!(body(admin().await).await, expected);
        let store = &srv.state.store;
        store
            .set_configs(&[
                ("open_registration", "1".into()),
                ("password_registration_enabled", "1".into()),
                ("provider_registration_enabled", "1".into()),
                (
                    crate::p2p_policy::CONFIG_KEY_RELAY_ENABLED,
                    "invalid".into(),
                ),
                (
                    crate::file_relay::CONFIG_KEY_FILE_TRANSFER_RELAY_BPS,
                    " 2048 ".into(),
                ),
                ("internal_secret", "never return".into()),
            ])
            .await
            .unwrap();
        let mut enabled = expected.clone();
        enabled["open_registration"] = true.into();
        enabled["password_registration_enabled"] = true.into();
        enabled["provider_registration_enabled"] = true.into();
        enabled["p2p_relay_enabled"] = false.into();
        enabled["file_transfer_relay_bps"] = 2048.into();
        assert_eq!(body(admin().await).await, enabled);

        store.pool().close().await;
        expected["password_login_enabled"] = false.into();
        expected["registration_approval_required"] = true.into();
        assert_eq!(body(admin().await).await, expected);
        assert_eq!(
            body(public().await).await,
            serde_json::json!({
                "providers": [], "password_login_enabled": false, "open_registration": false,
            })
        );
    }

    #[tokio::test]
    async fn password_login_setting_controls_password_routes_and_public_discovery() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let client = srv.no_redirect_client();
        let defaults: Value = api_get(&srv, SETTINGS, &cookie).await.json().await.unwrap();
        assert_eq!(defaults["password_login_enabled"], true);
        let public = public_providers(&srv).await;
        assert_eq!(public["password_login_enabled"], true);
        assert_eq!(public["open_registration"], false);

        let response = put_settings(
            &srv,
            &cookie,
            json!({
                "password_login_enabled": false,
                "password_registration_enabled": true,
                "open_registration": true,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let public = public_providers(&srv).await;
        assert_eq!(public["password_login_enabled"], false);
        assert_eq!(public["open_registration"], false);
        for route in ["/auth/login", "/auth/totp-verify", "/auth/register"] {
            let response = client
                .post(format!("{}{route}", srv.url()))
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{route}");
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(body["error"], "password login is disabled");
        }

        let response = put_settings(&srv, &cookie, json!({"password_login_enabled": true})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let public = public_providers(&srv).await;
        assert_eq!(public["password_login_enabled"], true);
        assert_eq!(public["open_registration"], true);
    }

    #[tokio::test]
    async fn password_registration_requires_approval_when_enabled() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;
        let client = srv.no_redirect_client();
        let response = put_settings(&srv, &cookie, json!({
            "open_registration": true,
            "password_registration_enabled": true,
            "registration_approval_required": true,
        })).await;
        assert_eq!(response.status(), StatusCode::OK);
        let credentials = serde_json::json!({"username": "waiting-user", "password": "test-password"});
        let response = client
            .post(format!("{}/auth/register", srv.url()))
            .json(&credentials)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("set-cookie").is_none());
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["approval_required"], true);
        let user = srv.state.store.get_user_by_username("waiting-user").await.unwrap();
        assert_eq!(user.display_name, "waiting-user");
        assert_eq!(user.status, crate::handler_auth::PENDING_APPROVAL);

        let login_url = format!("{}/auth/login", srv.url());
        let wrong_password = client
            .post(&login_url)
            .json(&serde_json::json!({"username": "waiting-user", "password": "wrong-password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_password.status(), StatusCode::UNAUTHORIZED);
        let pending = client.post(&login_url).json(&credentials).send().await.unwrap();
        assert_eq!(pending.status(), StatusCode::FORBIDDEN);
        let body: serde_json::Value = pending.json().await.unwrap();
        assert_eq!(body["error"], "account disabled");
        assert!(body["message"].as_str().unwrap().contains("administrator"));

        let response = api_request(
            &srv,
            reqwest::Method::PUT,
            &format!("/api/v1/admin/users/{}/status", user.id),
            &cookie,
            Some(&serde_json::json!({"status": "active"})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let login = client.post(login_url).json(&credentials).send().await.unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        assert!(login.headers().get("set-cookie").is_some());
    }

    #[tokio::test]
    async fn update_settings_audit() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        let resp = put_settings(&srv, &cookie, json!({"open_registration": true})).await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let audits = srv.state.store.admin_list_audit(100).await.unwrap();
        assert!(
            audits.iter().any(|a| a.action == "admin_update_settings"),
            "audit entry for admin_update_settings must exist"
        );
    }

    fn provider_request(id: &str, name: &str, kind: &str, callback: &str) -> Value {
        json!({
            "id": id,
            "display_name": name,
            "provider_type": kind,
            "app_id": "app123",
            "app_secret": "secret456",
            "redirect_uri": callback,
        })
    }

    #[tokio::test]
    async fn provider_mutations_audit_the_actor_and_target() {
        let api = ProviderApi::new(TEST_SECRET, None).await;
        for (id, name) in [
            ("test-provider", "Test Provider"),
            ("upd-provider", "Update Provider"),
            ("del-provider", "Delete Provider"),
        ] {
            let data = provider_request(id, name, "oidc", "https://example.com/callback");
            api.create(&data).await.unwrap();
        }
        let duplicate = provider_request("test-provider", "Duplicate", "oidc", APP_CALLBACK);
        let response = api_request(
            &api.server,
            Method::POST,
            PROVIDERS,
            &api.cookie,
            Some(&duplicate),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error":"provider id already exists"})
        );
        assert_eq!(api.get("test-provider").await.display_name, "Test Provider");

        let crypto = api.server.state.crypto.as_ref().unwrap();
        let old = api.get("upd-provider").await.app_secret_encrypted;
        assert_ne!(old, "secret456");
        assert_eq!(crypto.decrypt(&old).unwrap(), "secret456");
        api.update("upd-provider", &json!({"display_name": "Updated Name"}))
            .await
            .unwrap();
        let updated = api.get("upd-provider").await;
        assert_eq!(updated.display_name, "Updated Name");
        assert_eq!(updated.app_secret_encrypted, old);
        api.update("upd-provider", &json!({"app_secret":"replacement"}))
            .await
            .unwrap();
        let new = api.get("upd-provider").await.app_secret_encrypted;
        assert_ne!(new, "replacement");
        assert_eq!(crypto.decrypt(&new).unwrap(), "replacement");
        api.request(Method::DELETE, Some("del-provider"), None)
            .await
            .unwrap();
        let store = &api.server.state.store;
        assert!(matches!(
            store.get_oauth_provider("del-provider").await,
            Err(omts_storage::StorageError::NotFound)
        ));

        let audits = store.admin_list_audit(100).await.unwrap();
        for (action, id) in [
            ("admin_create_oauth_provider", "test-provider"),
            ("admin_update_oauth_provider", "upd-provider"),
            ("admin_delete_oauth_provider", "del-provider"),
        ] {
            assert!(
                audits.iter().any(|row| {
                    row.action == action
                        && row.user_id == "test-admin"
                        && serde_json::from_str::<Value>(&row.details).unwrap()
                            == json!({"provider_id": id})
                }),
                "missing audit for {action} {id}"
            );
        }
    }

    #[tokio::test]
    async fn secret_changes_require_encryption_and_preserve_existing_values_on_failure() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        let data = provider_request("secret", "Secret", "oidc", APP_CALLBACK);
        let store = &server.state.store;
        let path = format!("{PROVIDERS}/secret");

        let response = api_request(&server, Method::POST, PROVIDERS, &cookie, Some(&data)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let expected = json!({"error": "encryption not configured"});
        assert_eq!(response.json::<Value>().await.unwrap(), expected);
        assert!(store.list_oauth_providers().await.unwrap().is_empty());

        let secret = json!({"app_secret": "replacement"});
        let response = api_request(&server, Method::PUT, &path, &cookie, Some(&secret)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error": "provider not found"})
        );
        let original = OAuthProvider {
            app_secret_encrypted: "existing".into(),
            ..omts_storage::test_support::provider("secret", "oidc", APP_CALLBACK, Utc::now())
        };
        store.create_oauth_provider(&original).await.unwrap();
        let response = api_request(&server, Method::PUT, &path, &cookie, Some(&secret)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.json::<Value>().await.unwrap(), expected);

        let update = json!({"display_name":"Renamed"});
        let response = api_request(&server, Method::PUT, &path, &cookie, Some(&update)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let stored = store.get_oauth_provider("secret").await.unwrap();
        assert_eq!(stored.display_name, "Renamed");
        assert_eq!(stored.app_secret_encrypted, original.app_secret_encrypted);
    }

    fn feishu_callbacks(id: &str, name: &str, callbacks: Value) -> Value {
        json!({
            "id": id,
            "display_name": name,
            "provider_type": "feishu",
            "native_scope_confirmed": true,
            "app_id": "app123",
            "app_secret": "secret456",
            "redirect_uris": callbacks,
        })
    }

    #[tokio::test]
    async fn create_provider_persists_all_callback_targets() {
        let api = ProviderApi::new(TEST_SECRET, Some("https://static.example.test")).await;
        let callbacks = json!({
            "browser": "https://static.example.test/oauth-callback/browser/multi",
            "desktop": "https://static.example.test/oauth-callback/desktop/multi",
            "android": "https://static.example.test/oauth-callback/android/multi"
        });
        api.create(&feishu_callbacks(
            "multi",
            "Multi target",
            callbacks.clone(),
        ))
        .await
        .unwrap();
        let provider = api.get("multi").await;
        let public = public_providers(&api.server).await;
        assert_eq!(
            public["providers"],
            json!([{
                "id": "multi",
                "display_name": "Multi target",
                "provider_type": "feishu",
                "native_callback_supported": false,
                "native_callback_registered": false,
            }])
        );
        assert_eq!(
            serde_json::to_value(provider.redirect_uris).unwrap(),
            callbacks
        );
        assert_eq!(provider.redirect_uri, callbacks["browser"]);
    }

    #[tokio::test]
    async fn browser_callbacks_keep_order_and_legacy_defaults() {
        let api = ProviderApi::new(TEST_SECRET, Some("https://main.example.test/omt")).await;
        let main = "https://main.example.test/omt/oauth-callback/multi-cb";
        let mirror = "https://mirror.example.test/omt/oauth-callback/multi-cb";
        let callbacks = json!({
            "browser": [main, mirror, mirror, ""],
            "desktop": "",
            "android": ""
        });
        api.create(&feishu_callbacks("multi-cb", "Multi callbacks", callbacks))
            .await
            .unwrap();
        let provider = api.get("multi-cb").await;
        assert_eq!(provider.redirect_uri, main);
        assert_eq!(provider.redirect_uris.browser, [main, mirror]);
        assert_eq!(
            provider.redirect_uris.desktop,
            provider.redirect_uris.browser
        );
        assert_eq!(
            provider.redirect_uris.android,
            provider.redirect_uris.browser
        );

        // A stale grant in an upgraded database must never add a callback.
        api.server
            .state
            .store
            .set_config("oauth_allowed_origins", "https://additional.example.test")
            .await
            .unwrap();
        api.update("multi-cb", &json!({"enabled": true}))
            .await
            .unwrap();
        let updated = api.get("multi-cb").await;
        assert_eq!(updated.redirect_uris.browser, provider.redirect_uris.browser);
        assert_eq!(
            updated.redirect_uris.desktop,
            provider.redirect_uris.desktop
        );
        assert_eq!(
            updated.redirect_uris.android,
            provider.redirect_uris.android
        );
    }

    #[tokio::test]
    async fn provider_creation_rejects_invalid_callbacks_ids_and_config() {
        let api = ProviderApi::new(TEST_SECRET, None).await;
        let too_many: Vec<_> = (0..9)
            .map(|i| format!("https://m{i}.example.test/omt/oauth-callback/x"))
            .collect();
        for (browser, error) in [
            (json!(too_many), "too many browser callback URLs (max 8)"),
            (
                json!([
                    "https://main.example.test/omt/oauth-callback/x",
                    "http://insecure.example.test/cb"
                ]),
                "OAuth callback URL must use HTTPS",
            ),
        ] {
            let callbacks = json!({"browser": browser, "desktop": "", "android": ""});
            let data = feishu_callbacks("bad-multi", "Bad multi", callbacks);
            assert_eq!(api.create(&data).await.unwrap_err(), error);
        }
        let unsafe_desktop = json!({
            "browser": "https://static.example.test/oauth-callback/browser/bad",
            "desktop": "http://attacker.example.test/callback",
            "android": ""
        });
        let data = feishu_callbacks("bad-callback", "Bad callback", unsafe_desktop);
        assert_eq!(
            api.create(&data).await.unwrap_err(),
            "OAuth callback URL must use HTTPS"
        );

        let callback = "https://example.com/callback";
        let mut data = provider_request("github-invalid-create", "GitHub", "github", callback);
        data["config_json"] = json!("{");
        assert_eq!(
            api.create(&data).await.unwrap_err(),
            "invalid provider config"
        );

        let mut data = provider_request(
            "invalid-native",
            "Invalid native",
            "github",
            "https://static.example.test/oauth-callback/invalid-native",
        );
        data["native_callback_supported"] = json!(false);
        data["native_callback_registered"] = json!(true);
        assert_eq!(
            api.create(&data).await.unwrap_err(),
            "native callback cannot be registered when unsupported"
        );

        let mut data = provider_request("x');window.__pwned=1;//", "Evil", "github", callback);
        data["config_json"] = Value::Null;
        assert_eq!(
            api.create(&data).await.unwrap_err(),
            "provider id must match ^[A-Za-z0-9_-]{1,64}$"
        );
        assert!(
            api.server
                .state
                .store
                .list_oauth_providers()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn provider_id_charset_is_constrained() {
        for id in ["github", "feishu", "my-provider_2", &"a".repeat(64)] {
            assert!(is_valid_provider_id(id), "{id}");
        }
        for id in ["", "x');window.__pwned=1;//", "has space", &"a".repeat(65)] {
            assert!(!is_valid_provider_id(id), "{id}");
        }
    }

    #[tokio::test]
    async fn github_accepts_numeric_ids_and_logins_but_rejects_unknown_rules() {
        let api = ProviderApi::new(TEST_SECRET, Some(APP_ORIGIN)).await;
        for (index, (config, valid)) in [
            (r#"{"allowed_users":[{"type":"id","value":"12345"}]}"#, true),
            (r#"{"allowed_users":[{"type":"id","value":"12345"},{"type":"login","value":"octocat"}]}"#, true),
            (r#"{"allowed_users":[{"type":"id","value":"octocat"}]}"#, false),
        ].into_iter().enumerate() {
            let id = format!("github-id-allowlist-{index}");
            let mut data = provider_request(&id, "GitHub", "github", APP_CALLBACK);
            data["config_json"] = json!(config);
            let result = api.create(&data).await;
            if valid {
                result.unwrap();
                assert_eq!(api.get(&id).await.config_json, config);
            } else {
                assert_eq!(result.unwrap_err(), "invalid provider config", "{config}");
            }
        }

        let id = "github-valid-update";
        api.create(&provider_request(id, "GitHub", "oidc", APP_CALLBACK))
            .await
            .unwrap();
        let config = r#"{"allowed_users":[{"type":"login","value":"octocat"}]}"#;
        api.update(
            id,
            &json!({"provider_type": "github", "config_json":config}),
        )
        .await
        .unwrap();
        let updated = api.get(id).await;
        assert_eq!(updated.provider_type, "github");
        assert_eq!(updated.config_json, config);

        let id = "github-invalid-update";
        api.create(&provider_request(id, "GitHub", "github", APP_CALLBACK))
            .await
            .unwrap();
        let invalid =
            json!({"config_json": r#"{"allowed_users":[{"type":"team","value":"eng"}]}"#});
        assert_eq!(
            api.update(id, &invalid).await.unwrap_err(),
            "invalid provider config"
        );
        assert!(api.get(id).await.config_json.is_empty());
    }

    #[tokio::test]
    async fn provider_endpoint_overrides_reject_non_public_and_insecure_hosts_except_loopback() {
        let api = ProviderApi::new(TEST_SECRET, Some("https://example.com")).await;
        let callback = "https://example.com/callback";
        let mut data = provider_request("github-mockable", "GitHub", "github", callback);
        let config = r#"{"authorize_url":"http://127.0.0.1:18080/authorize","access_token_url":"http://127.0.0.1:18080/access_token","user_api_url":"http://127.0.0.1:18080/user"}"#;
        data["config_json"] = json!(config);
        api.create(&data).await.unwrap();

        let refused = [
            // A private token endpoint is where the secret would be posted.
            (
                "github",
                r#"{"authorize_url":"https://8.8.8.8/a","access_token_url":"https://10.0.0.1/t","user_api_url":"https://8.8.8.8/u"}"#,
            ),
            (
                "github",
                r#"{"authorize_url":"https://8.8.8.8/a","access_token_url":"https://8.8.8.8/t","user_api_url":"https://192.168.1.10/u"}"#,
            ),
            // The cloud metadata address.
            (
                "github",
                r#"{"authorize_url":"https://8.8.8.8/a","access_token_url":"https://8.8.8.8/t","user_api_url":"https://169.254.169.254/latest/meta-data"}"#,
            ),
            // Cleartext to a public host.
            (
                "github",
                r#"{"authorize_url":"https://8.8.8.8/a","access_token_url":"http://8.8.8.8/t","user_api_url":"https://8.8.8.8/u"}"#,
            ),
            (
                "google",
                r#"{"token_url":"https://10.0.0.1/t","userinfo_url":"https://8.8.8.8/u"}"#,
            ),
            (
                "google",
                r#"{"token_url":"http://8.8.8.8/t","userinfo_url":"https://8.8.8.8/u"}"#,
            ),
        ];
        for (i, (kind, config)) in refused.into_iter().enumerate() {
            let id = format!("endpoint-refused-{i}");
            let mut data = provider_request(&id, "Refused", kind, callback);
            data["native_scope_confirmed"] = json!(true);
            data["config_json"] = json!(config);
            assert_eq!(
                api.create(&data).await.unwrap_err(),
                "invalid provider config",
                "{kind} {config}"
            );
            let changes =
                json!({"provider_type":kind, "native_scope_confirmed":true, "config_json":config});
            assert_eq!(
                api.update("github-mockable", &changes).await.unwrap_err(),
                "invalid provider config",
                "{kind} {config}"
            );
        }
        assert_eq!(api.get("github-mockable").await.config_json, config);

        let accepted = [
            (
                "github",
                r#"{"authorize_url":"http://127.0.0.1:18080/a","access_token_url":"http://127.0.0.1:18080/t","user_api_url":"http://127.0.0.1:18080/u"}"#,
            ),
            (
                "google",
                r#"{"token_url":"http://127.0.0.1:18080/t","userinfo_url":"http://127.0.0.1:18080/u"}"#,
            ),
        ];
        for (i, (kind, config)) in accepted.into_iter().enumerate() {
            let id = format!("endpoint-loopback-{i}");
            let mut data = provider_request(&id, "Loopback", kind, callback);
            data["native_scope_confirmed"] = json!(true);
            data["config_json"] = json!(config);
            api.create(&data).await.unwrap();
            assert_eq!(api.get(&id).await.config_json, config);
        }
    }

    #[tokio::test]
    async fn unrelated_github_edits_preserve_legacy_invalid_config() {
        let api = ProviderApi::new(TEST_SECRET, Some(APP_ORIGIN)).await;
        for (id, changes) in [
            (
                "github-legacy-invalid",
                json!({"provider_type": "github", "display_name": "GitHub Renamed"}),
            ),
            ("github-legacy-invalid-sparse", json!({"enabled": false})),
        ] {
            let original = OAuthProvider {
                display_name: "GitHub".into(),
                app_id: "app123".into(),
                app_secret_encrypted: "encrypted-secret".into(),
                config_json: "{".into(),
                ..omts_storage::test_support::provider(id, "github", APP_CALLBACK, Utc::now())
            };
            api.server
                .state
                .store
                .create_oauth_provider(&original)
                .await
                .unwrap();
            api.update(id, &changes).await.unwrap();
            let stored = api.get(id).await;
            assert_eq!(stored.config_json, original.config_json);
            assert_eq!(stored.app_secret_encrypted, original.app_secret_encrypted);
            assert_eq!(
                stored.display_name,
                changes["display_name"].as_str().unwrap_or("GitHub")
            );
            assert_eq!(
                stored.enabled,
                changes["enabled"].as_bool().unwrap_or(original.enabled)
            );
        }
    }

}

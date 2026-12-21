use async_trait::async_trait;
use serde::Deserialize;
use thiserror::Error;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct OAuthUser {
    /// Stable identity key within the provider's namespace. For DingTalk
    /// this is the unionId (immutable across email renames and transfers) —
    /// it is what link lookups match on, so an org email that is later
    /// reused must never hand the old account to a new holder.
    pub external_user_id: String,
    /// Human-readable handle used for display and (legacy entry) username
    /// derivation. For DingTalk this is the org email (lowercased) — never
    /// used as an identity key.
    pub external_username: String,
    /// Directory display name (DingTalk contact name); None falls back to
    /// `external_username` wherever the caller renders a name.
    pub display_name: Option<String>,
    /// Email used to name auto-created users: DingTalk organization email
    /// or a verified email from Google or GitHub.
    pub org_email: Option<String>,
}

#[async_trait]
pub trait OAuthProviderImpl: Send + Sync {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String;
    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> Result<OAuthUser, String>;
}

// =========================================================================
// Feishu provider
// =========================================================================

#[async_trait]
impl OAuthProviderImpl for crate::feishu::FeishuConfig {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        self.authorize_url_for(state, redirect_uri)
    }

    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> Result<OAuthUser, String> {
        let data = self.exchange_code_for(code, redirect_uri).await?;
        Ok(OAuthUser {
            external_user_id: data.open_id,
            external_username: data.name,
            display_name: None,
            org_email: None,
        })
    }
}

// =========================================================================
// GitHub provider
// =========================================================================

const GITHUB_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_USER_API_URL: &str = "https://api.github.com/user";
const GITHUB_SCOPE_READ_USER: &str = "read:user";
const GITHUB_TOKEN_ACCEPT: &str = "application/json";
const GITHUB_API_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_USER_AGENT: &str = concat!("oh-my-term/", env!("CARGO_PKG_VERSION"));

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubEndpoints {
    authorize_url: String,
    access_token_url: String,
    user_api_url: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubConfig {
    allowed_logins: Option<Vec<String>>,
    allowed_ids: Option<Vec<String>>,
    endpoints: Option<GitHubEndpoints>,
    auto_create_user: bool,
}

/// Shared config_json validation errors for the providers whose config
/// carries structured options (GitHub allowlist/endpoints, Google domains/
/// endpoints). Surfaced verbatim in resolve/allow-list warnings; the admin
/// API deliberately collapses all of them into a generic "invalid provider
/// config".
#[allow(dead_code)]
#[derive(Debug, Error)]
pub(crate) enum ProviderConfigError {
    #[error("invalid provider config JSON: {0}")]
    InvalidJson(serde_json::Error),
    #[error("unsupported allowed_users type: {0}")]
    UnsupportedAllowlistType(String),
    #[error("allowed_users id entry is not a numeric user id: {0}")]
    InvalidAllowedId(String),
    #[error("{0}")]
    IncompleteEndpointOverrides(&'static str),
    #[error("invalid endpoint URL for {0}")]
    InvalidEndpointUrl(&'static str),
    #[error("{0}")]
    InvalidAllowedDomains(&'static str),
    #[error("allowed_domains entry is not a bare domain: {0}")]
    InvalidAllowedDomain(String),
}

#[allow(dead_code)]
#[derive(Deserialize)]
struct GitHubAllowedUserConfig {
    r#type: String,
    value: String,
}

/// `config_json` of a GitHub provider.
///
/// `allowed_users` entries come in two kinds (issue #16 W1-06):
/// - `{"type":"id","value":"<numeric GitHub user id>"}` — the form to
///   prefer. Matched against the immutable numeric id, so it survives the
///   account holder renaming their login.
/// - `{"type":"login","value":"<login>"}` — kept for configs written before
///   id entries existed. Matched against the login, which the holder can
///   rename; whoever holds the name passes.
///
/// Either kind admits the user (remove the `login` entries to retire them);
/// no entries at all still means allow-all. The admin page does not edit
/// this field — it is set through `POST` / `PUT
/// /api/v1/admin/oauth-providers`.
#[allow(dead_code)]
#[derive(Deserialize)]
struct GitHubProviderConfigJson {
    #[serde(default)]
    allowed_users: Vec<GitHubAllowedUserConfig>,
    authorize_url: Option<String>,
    access_token_url: Option<String>,
    user_api_url: Option<String>,
    #[serde(default)]
    auto_create_user: bool,
}

/// Scheme rule for an endpoint override (issue #16 W1-05): `https`, or plain
/// `http` only when the host is spelled as a loopback address (`127.0.0.1`,
/// `[::1]`, `localhost`) — a stand-in provider on the omts host itself,
/// which the e2e rigs reach through an SSH tunnel. This is the cheap
/// spelling check; whether a host NAME resolves to a public address is
/// checked when the config is saved ([`check_endpoint_overrides`]) and
/// again right before a request goes out
/// ([`client_for_overridden_endpoints`]).
fn endpoint_url_allowed(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    match parsed.scheme() {
        "https" => parsed.host().is_some(),
        "http" => match parsed.host() {
            Some(url::Host::Domain(domain)) => domain == "localhost",
            Some(url::Host::Ipv4(v4)) => v4.is_loopback(),
            Some(url::Host::Ipv6(v6)) => v6.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

fn validate_github_endpoint_url(
    field: &'static str,
    raw: &str,
) -> Result<String, ProviderConfigError> {
    if !endpoint_url_allowed(raw) {
        return Err(ProviderConfigError::InvalidEndpointUrl(field));
    }
    Ok(raw.to_string())
}

pub(crate) fn parse_github_config(config_json: &str) -> Result<GitHubConfig, ProviderConfigError> {
    if config_json.trim().is_empty() {
        return Ok(GitHubConfig {
            allowed_logins: None,
            allowed_ids: None,
            endpoints: None,
            auto_create_user: false,
        });
    }

    let parsed: GitHubProviderConfigJson =
        serde_json::from_str(config_json).map_err(ProviderConfigError::InvalidJson)?;

    let mut allowed_logins = Vec::with_capacity(parsed.allowed_users.len());
    let mut allowed_ids = Vec::with_capacity(parsed.allowed_users.len());
    for user in parsed.allowed_users {
        match user.r#type.as_str() {
            "login" => allowed_logins.push(user.value),
            "id" => {
                // Anything but bare digits could never match an id, so
                // refuse it here instead of storing a dead entry.
                if user.value.is_empty() || !user.value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(ProviderConfigError::InvalidAllowedId(user.value));
                }
                allowed_ids.push(user.value);
            }
            other => {
                return Err(ProviderConfigError::UnsupportedAllowlistType(
                    other.to_string(),
                ));
            }
        }
    }

    let endpoints = match (
        parsed.authorize_url.as_deref(),
        parsed.access_token_url.as_deref(),
        parsed.user_api_url.as_deref(),
    ) {
        (None, None, None) => None,
        (Some(authorize_url), Some(access_token_url), Some(user_api_url)) => {
            Some(GitHubEndpoints {
                authorize_url: validate_github_endpoint_url("authorize_url", authorize_url)?,
                access_token_url: validate_github_endpoint_url(
                    "access_token_url",
                    access_token_url,
                )?,
                user_api_url: validate_github_endpoint_url("user_api_url", user_api_url)?,
            })
        }
        _ => return Err(ProviderConfigError::IncompleteEndpointOverrides(
            "GitHub endpoint overrides must set authorize_url, access_token_url, and user_api_url together",
        )),
    };

    Ok(GitHubConfig {
        allowed_logins: (!allowed_logins.is_empty()).then_some(allowed_logins),
        allowed_ids: (!allowed_ids.is_empty()).then_some(allowed_ids),
        endpoints,
        auto_create_user: parsed.auto_create_user,
    })
}

pub(crate) fn oauth_user_allowed(
    provider: &omt_common::models::OAuthProvider,
    oauth_user: &OAuthUser,
) -> Result<bool, ProviderConfigError> {
    match provider.provider_type.as_str() {
        "github" => {
            let config = parse_github_config(&provider.config_json)?;
            // An id entry matches the immutable numeric id; a login entry the
            // renameable login and stays only for older configs. No entries
            // at all is still allow-all.
            let has_list = config.allowed_ids.is_some() || config.allowed_logins.is_some();
            let by_id = config.allowed_ids.as_ref().is_some_and(|allowed_ids| {
                allowed_ids
                    .iter()
                    .any(|id| id == &oauth_user.external_user_id)
            });
            let by_login = config.allowed_logins.as_ref().is_some_and(|allowed_logins| {
                allowed_logins
                    .iter()
                    .any(|login| login == &oauth_user.external_username)
            });
            Ok(!has_list || by_id || by_login)
        }
        "google" => {
            let config = parse_google_config(&provider.config_json)?;
            Ok(config.allowed_domains.as_ref().is_none_or(|domains| {
                oauth_user
                    .org_email
                    .as_deref()
                    // Exactly one '@': a multi-@ string has no well-defined
                    // domain and must not match.
                    .and_then(|email| match email.split('@').collect::<Vec<_>>()[..] {
                        [_, domain] => Some(domain.to_ascii_lowercase()),
                        _ => None,
                    })
                    .is_some_and(|domain| domains.iter().any(|allowed| allowed == &domain))
            }))
        }
        _ => Ok(true),
    }
}

/// Every endpoint override in a github / google `config_json`; empty when
/// the provider uses the built-in endpoints.
fn overridden_endpoints(
    provider_type: &str,
    config_json: &str,
) -> Result<Vec<String>, ProviderConfigError> {
    Ok(match provider_type {
        "github" => parse_github_config(config_json)?
            .endpoints
            .map(|endpoints| {
                vec![
                    endpoints.authorize_url,
                    endpoints.access_token_url,
                    endpoints.user_api_url,
                ]
            })
            .unwrap_or_default(),
        "google" => parse_google_config(config_json)?
            .endpoints
            .map(|endpoints| vec![endpoints.token_url, endpoints.userinfo_url])
            .unwrap_or_default(),
        _ => Vec::new(),
    })
}

/// Parse GitHub/Google options once at save time and validate every custom
/// target. Exchange validates the resolved addresses again before connecting.
pub(crate) async fn check_endpoint_overrides(
    provider_type: &str,
    config_json: &str,
) -> Result<(), String> {
    let endpoints = overridden_endpoints(provider_type, config_json)
        .map_err(|_| "invalid provider configuration")?;
    if endpoints.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        for endpoint in &endpoints {
            crate::net::validate_oauth_endpoint_target(endpoint)
                .map_err(|e| format!("{endpoint}: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("endpoint check task: {e}"))?
}

/// What a caller sees when an overridden endpoint is refused. The reason
/// (address, kind) goes to the log only: this string travels to the login
/// page.
const ENDPOINT_OVERRIDE_REJECTED: &str = "endpoint override rejected by the server's outbound policy";

/// The names to pin for overridden endpoint URLs, each validated first
/// (issue #16 W1-05): one entry per name — reqwest keeps a single override
/// per name, so a second entry would silently replace the first — and no
/// port, which leaves the port to each URL. A pin carrying a port would send
/// every endpoint on that host to one port: a failed login, or a different
/// service on the same host. Resolves DNS, so it blocks; run it through
/// `tokio::task::spawn_blocking`.
fn overridden_endpoint_pins(urls: &[String]) -> Result<Vec<(String, std::net::IpAddr)>, String> {
    let mut pins = Vec::new();
    for url in urls {
        let target = crate::net::validate_oauth_endpoint_target(url)
            .map_err(|e| format!("{url}: {e}"))?;
        if let Some(domain) = target.domain {
            // Every resolved address passed; pinning the first keeps the
            // connection on an address this check saw.
            if !pins.iter().any(|(pinned, _)| *pinned == domain) {
                pins.push((domain, target.addrs[0]));
            }
        }
    }
    Ok(pins)
}

/// Build the client for a request to overridden endpoints (issue #16
/// W1-05), re-validating every destination first — a provider saved before
/// the save-time gate existed, or whose host's DNS answer changed since,
/// must not get the app secret posted to an address the public Internet
/// does not route to.
///
/// A host NAME is then pinned, through `ClientBuilder::resolve`, to an
/// address this very check looked at, so the request cannot be re-pointed
/// by a second, different DNS answer between the check and the connect
/// (DNS rebinding); SNI and `Host` still use the name. Redirects are not
/// followed — a 302 from an allowed host would otherwise walk straight past
/// the check. Providers on the built-in endpoints never come through here.
async fn client_for_overridden_endpoints(
    urls: &[&str],
    timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    let urls: Vec<String> = urls.iter().map(|url| url.to_string()).collect();
    let pins = tokio::task::spawn_blocking(move || overridden_endpoint_pins(&urls)).await;
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(reason)) => {
            tracing::warn!(%reason, "refused a request to an overridden OAuth endpoint");
            return Err(ENDPOINT_OVERRIDE_REJECTED.to_string());
        }
        Err(e) => return Err(format!("endpoint check task: {e}")),
    };
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // Direct only. reqwest otherwise honours the proxy variables, and
        // through a proxy the connection goes to the proxy — which resolves
        // the name itself, past the addresses just checked and pinned. A
        // deployment that reaches the Internet only through a proxy
        // therefore cannot use endpoint overrides; the built-in endpoints
        // keep their own client.
        .no_proxy();
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    for (domain, addr) in pins {
        builder = builder.resolve(&domain, std::net::SocketAddr::new(addr, 0));
    }
    builder.build().map_err(|e| format!("build client: {e}"))
}

struct GitHubProvider {
    client_id: String,
    client_secret: String,
    endpoints: Option<GitHubEndpoints>,
    auto_create_user: bool,
}

async fn github_verified_primary_email(
    client: &reqwest::Client,
    user_api_url: &str,
    access_token: &str,
) -> Result<Option<String>, String> {
    #[derive(Deserialize)]
    struct GitHubEmail {
        email: String,
        primary: bool,
        verified: bool,
    }

    // Keep the request on the same origin as /user, including for validated,
    // DNS-pinned endpoint overrides.
    let mut url = url::Url::parse(user_api_url).map_err(|_| "invalid user API URL")?;
    url.path_segments_mut()
        .map_err(|_| "invalid user API path")?
        .pop_if_empty()
        .push("emails");
    url.set_query(None);
    url.set_fragment(None);

    for page in 1_u32.. {
        let response = client
            .get(url.clone())
            .query(&[("per_page", 100), ("page", page)])
            .header(reqwest::header::ACCEPT, GITHUB_API_ACCEPT)
            .header(reqwest::header::USER_AGENT, GITHUB_USER_AGENT)
            .bearer_auth(access_token)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.without_url().to_string())?;
        let has_next = response
            .headers()
            .get(reqwest::header::LINK)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("rel=\"next\""));
        let entries: Vec<GitHubEmail> = response
            .json()
            .await
            .map_err(|error| error.without_url().to_string())?;
        if let Some(entry) = entries
            .into_iter()
            .find(|entry| entry.primary && entry.verified)
        {
            return Ok(Some(entry.email));
        }
        if !has_next {
            break;
        }
    }
    Ok(None)
}

#[async_trait]
impl OAuthProviderImpl for GitHubProvider {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        let authorize_url = match self.endpoints.as_ref() {
            Some(endpoints) => endpoints.authorize_url.as_str(),
            None => GITHUB_AUTHORIZE_URL,
        };
        let scope = if self.auto_create_user {
            "read:user user:email"
        } else {
            GITHUB_SCOPE_READ_USER
        };
        format!(
            "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}",
            authorize_url,
            urlencoding::encode(&self.client_id),
            urlencoding::encode(redirect_uri),
            urlencoding::encode(scope),
            urlencoding::encode(state),
        )
    }

    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> Result<OAuthUser, String> {
        #[derive(Deserialize)]
        struct GitHubTokenResponse {
            access_token: Option<String>,
            error: Option<String>,
            error_description: Option<String>,
        }

        #[derive(Deserialize)]
        struct GitHubUserResponse {
            id: u64,
            login: String,
        }

        // issue #16 W1-05: a request to an overridden endpoint goes out
        // through a client that re-validated the destination and is pinned
        // to the address it saw.
        static CLIENT: std::sync::LazyLock<reqwest::Client> =
            std::sync::LazyLock::new(reqwest::Client::new);
        let (client, access_token_url, user_api_url) = match self.endpoints.as_ref() {
            Some(endpoints) => {
                let client = client_for_overridden_endpoints(
                    &[&endpoints.access_token_url, &endpoints.user_api_url],
                    None,
                )
                .await?;
                (
                    client,
                    endpoints.access_token_url.as_str(),
                    endpoints.user_api_url.as_str(),
                )
            }
            None => (CLIENT.clone(), GITHUB_ACCESS_TOKEN_URL, GITHUB_USER_API_URL),
        };
        let token_resp = client
            .post(access_token_url)
            .header(reqwest::header::ACCEPT, GITHUB_TOKEN_ACCEPT)
            .header(reqwest::header::USER_AGENT, GITHUB_USER_AGENT)
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code", code),
                ("redirect_uri", redirect_uri),
            ])
            .send()
            .await
            .map_err(|e| format!("token exchange request: {e}"))?;

        if !token_resp.status().is_success() {
            let status = token_resp.status();
            let body_text = token_resp.text().await.unwrap_or_default();
            return Err(format!(
                "token exchange: status {status}, body: {body_text}"
            ));
        }

        let token_payload: GitHubTokenResponse = token_resp
            .json()
            .await
            .map_err(|e| format!("decode token response: {e}"))?;

        if let Some(error) = token_payload.error {
            return Err(format!(
                "token exchange error: {} ({})",
                error,
                token_payload.error_description.unwrap_or_default()
            ));
        }

        let access_token = token_payload
            .access_token
            .ok_or("token exchange: empty access_token")?;

        let user_resp = client
            .get(user_api_url)
            .header(reqwest::header::ACCEPT, GITHUB_API_ACCEPT)
            .header(reqwest::header::USER_AGENT, GITHUB_USER_AGENT)
            .bearer_auth(&access_token)
            .send()
            .await
            .map_err(|e| format!("user info request: {e}"))?;

        if !user_resp.status().is_success() {
            let status = user_resp.status();
            let body_text = user_resp.text().await.unwrap_or_default();
            return Err(format!("user info: status {status}, body: {body_text}"));
        }

        let user: GitHubUserResponse = user_resp
            .json()
            .await
            .map_err(|e| format!("decode user info response: {e}"))?;

        let org_email = if self.auto_create_user {
            match github_verified_primary_email(&client, user_api_url, &access_token).await {
                Ok(email) => email,
                Err(error) => {
                    // A missing scope or email API outage must not prevent
                    // someone whose GitHub ID is already linked from signing in.
                    tracing::warn!(%error, "could not read GitHub email for account creation");
                    None
                }
            }
        } else {
            None
        };
        Ok(OAuthUser {
            external_user_id: user.id.to_string(),
            external_username: user.login,
            display_name: None,
            org_email,
        })
    }
}

// =========================================================================
// Google provider
//
// Standard OpenID Connect authorization-code flow against Google's OAuth2
// endpoints:
//
//  1. POST {token_url}    form: code/client_id/client_secret/redirect_uri/grant_type
//  2. GET  {userinfo_url} Bearer access token → sub/email/email_verified/name
//
// Identity model: external_user_id is the OIDC `sub` (stable across email
// changes). The email is a NAME attribute (username for auto-created
// users), never an identity key, and it is only accepted when Google flags
// it `email_verified`.
//
// Error convention (handlers classify on these prefixes):
//   google:code:        authorization code / credentials rejected, or the
//                       identity carries no verified email address
//   google:permission:  userinfo rejected the access token (401/403)
//   google:upstream:    network failure, timeout, 5xx, undecodable response
//
// config_json endpoint overrides intentionally exclude authorize_url: the
// browser-side trust gate pins Google sign-in to the official
// accounts.google.com endpoint, so an authorize override could never be
// exercised. token_url/userinfo_url overrides remain for the mock E2E.
// =========================================================================

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const GOOGLE_SCOPE: &str = "openid email profile";
const GOOGLE_TOKEN_ACCEPT: &str = "application/json";
const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Google and DingTalk share the same timeout. Custom endpoints still use
/// a fresh client pinned to the addresses validated for that exchange.
fn timed_oauth_client() -> reqwest::Result<reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .timeout(OAUTH_REQUEST_TIMEOUT)
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoogleEndpoints {
    token_url: String,
    userinfo_url: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoogleConfig {
    auto_create_user: bool,
    allowed_domains: Option<Vec<String>>,
    endpoints: Option<GoogleEndpoints>,
}

#[derive(Deserialize)]
struct GoogleProviderConfigJson {
    auto_create_user: Option<bool>,
    #[serde(default)]
    allowed_domains: Option<Vec<String>>,
    token_url: Option<String>,
    userinfo_url: Option<String>,
}

fn validate_google_endpoint_url(
    field: &'static str,
    raw: &str,
) -> Result<String, ProviderConfigError> {
    if !endpoint_url_allowed(raw) {
        return Err(ProviderConfigError::InvalidEndpointUrl(field));
    }
    Ok(raw.to_string())
}

/// Cap an upstream error-body excerpt before it can reach a `detail` field
/// on the login response: the body is upstream-provided and untrusted (a
/// proxy could echo request material), so only a short excerpt travels.
fn cap_upstream_body(body: String) -> String {
    body.chars().take(200).collect()
}

/// Domains are matched case-insensitively against the email's @-suffix.
/// Reject anything that is not a bare hostname so an entry can never be
/// smuggled into an email-shaped comparison.
fn sanitize_google_domain(raw: &str) -> Result<String, ProviderConfigError> {
    let domain = raw.trim().trim_matches('.').to_ascii_lowercase();
    if domain.is_empty()
        || domain.len() > 253
        || domain.contains(['/', '@', ':', '?', '#', ' ', '\t', '\r', '\n'])
        || domain.contains("..")
    {
        return Err(ProviderConfigError::InvalidAllowedDomain(raw.to_string()));
    }
    Ok(domain)
}

pub(crate) fn parse_google_config(config_json: &str) -> Result<GoogleConfig, ProviderConfigError> {
    if config_json.trim().is_empty() {
        return Ok(GoogleConfig {
            auto_create_user: false,
            allowed_domains: None,
            endpoints: None,
        });
    }

    let parsed: GoogleProviderConfigJson =
        serde_json::from_str(config_json).map_err(ProviderConfigError::InvalidJson)?;

    let allowed_domains = match parsed.allowed_domains.as_ref() {
        None => None,
        Some(domains) => {
            if domains.is_empty() {
                // An explicit empty list would mean "deny every domain",
                // which is always a configuration mistake (the guide's
                // allow-all is the ABSENCE of the key) — reject it instead
                // of silently admitting all of Google.
                return Err(ProviderConfigError::InvalidAllowedDomains(
                    "allowed_domains must not be empty — omit the key entirely for allow-all",
                ));
            }
            let mut cleaned = Vec::with_capacity(domains.len());
            for domain in domains {
                cleaned.push(sanitize_google_domain(domain)?);
            }
            Some(cleaned)
        }
    };

    let endpoints = match (parsed.token_url.as_deref(), parsed.userinfo_url.as_deref()) {
        (None, None) => None,
        (Some(token_url), Some(userinfo_url)) => Some(GoogleEndpoints {
            token_url: validate_google_endpoint_url("Google token_url", token_url)?,
            userinfo_url: validate_google_endpoint_url("Google userinfo_url", userinfo_url)?,
        }),
        _ => {
            return Err(ProviderConfigError::IncompleteEndpointOverrides(
                "Google endpoint overrides must set token_url and userinfo_url together",
            ))
        }
    };

    Ok(GoogleConfig {
        auto_create_user: parsed.auto_create_user.unwrap_or(false),
        allowed_domains,
        endpoints,
    })
}

struct GoogleProvider {
    client_id: String,
    client_secret: String,
    endpoints: Option<GoogleEndpoints>,
    #[cfg(test)]
    test_endpoints: Option<GoogleEndpoints>,
}

#[async_trait]
impl OAuthProviderImpl for GoogleProvider {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        format!(
            "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}",
            GOOGLE_AUTHORIZE_URL,
            urlencoding::encode(&self.client_id),
            urlencoding::encode(redirect_uri),
            urlencoding::encode(GOOGLE_SCOPE),
            urlencoding::encode(state),
        )
    }

    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> Result<OAuthUser, String> {
        #[derive(Deserialize)]
        struct GoogleTokenResponse {
            access_token: Option<String>,
            error: Option<String>,
            error_description: Option<String>,
        }

        #[derive(Deserialize)]
        struct GoogleUserInfoResponse {
            sub: String,
            email: Option<String>,
            email_verified: Option<bool>,
            name: Option<String>,
        }

        // issue #16 W1-05: a request to an overridden endpoint goes out
        // through a client that re-validated the destination and is pinned
        // to the address it saw.
        let defaults = (GOOGLE_TOKEN_URL, GOOGLE_USERINFO_URL);
        #[cfg(test)]
        let defaults = self.test_endpoints.as_ref().map_or(defaults, |endpoints| {
            (endpoints.token_url.as_str(), endpoints.userinfo_url.as_str())
        });
        let (client, token_url, userinfo_url) = match self.endpoints.as_ref() {
            Some(endpoints) => {
                let client = client_for_overridden_endpoints(
                    &[&endpoints.token_url, &endpoints.userinfo_url],
                    Some(OAUTH_REQUEST_TIMEOUT),
                )
                .await?;
                (
                    client,
                    endpoints.token_url.as_str(),
                    endpoints.userinfo_url.as_str(),
                )
            }
            None => (
                timed_oauth_client().map_err(|e| format!("google:upstream: build client: {e}"))?,
                defaults.0,
                defaults.1,
            ),
        };

        // Step 1: exchange the authorization code for an access token.
        let token_resp = client
            .post(token_url)
            .header(reqwest::header::ACCEPT, GOOGLE_TOKEN_ACCEPT)
            .form(&[
                ("code", code),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("redirect_uri", redirect_uri),
                ("grant_type", "authorization_code"),
            ])
            .send()
            .await
            .map_err(|e| {
                format!(
                    "google:upstream: token exchange: {}",
                    sanitize_reqwest_error(e)
                )
            })?;

        if !token_resp.status().is_success() {
            let status = token_resp.status();
            let body_text = cap_upstream_body(token_resp.text().await.unwrap_or_default());
            let prefix = if status.is_server_error() {
                "google:upstream"
            } else {
                "google:code"
            };
            return Err(format!(
                "{prefix}: token exchange: status {status}, body: {body_text}"
            ));
        }

        let token_payload: GoogleTokenResponse = token_resp.json().await.map_err(|e| {
            format!(
                "google:upstream: decode token response: {}",
                sanitize_reqwest_error(e)
            )
        })?;

        if let Some(error) = token_payload.error {
            return Err(format!(
                "google:code: token exchange error: {} ({})",
                error,
                token_payload.error_description.unwrap_or_default()
            ));
        }

        let access_token = token_payload
            .access_token
            .ok_or("google:code: token exchange: empty access_token")?;

        // Step 2: fetch the OIDC identity. Google normally verifies email
        // addresses before exposing them, but the claim can still come back
        // missing or unverified — and an unverified address must never name
        // a local account.
        let user_resp = client
            .get(userinfo_url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("google:upstream: userinfo: {}", sanitize_reqwest_error(e)))?;

        if !user_resp.status().is_success() {
            let status = user_resp.status();
            let body_text = cap_upstream_body(user_resp.text().await.unwrap_or_default());
            let prefix = if status.is_server_error() {
                "google:upstream"
            } else if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                "google:permission"
            } else {
                "google:code"
            };
            return Err(format!(
                "{prefix}: userinfo: status {status}, body: {body_text}"
            ));
        }

        let user: GoogleUserInfoResponse = user_resp.json().await.map_err(|e| {
            format!(
                "google:upstream: decode userinfo response: {}",
                sanitize_reqwest_error(e)
            )
        })?;

        let email = user
            .email
            .ok_or("google:code: userinfo: missing email claim")?;
        if user.email_verified != Some(true) {
            return Err(format!(
                "google:code: userinfo: email not verified: {email}"
            ));
        }
        let email = email.to_lowercase();

        Ok(OAuthUser {
            external_user_id: user.sub,
            external_username: email.clone(),
            display_name: user.name,
            org_email: Some(email),
        })
    }
}

// =========================================================================
// DingTalk provider
//
// OAuth2 authorization-code flow for DingTalk enterprise apps, following
// the production-verified sequence in agentbas/internal/auth/dingtalk.go:
//
//  1. POST {api}/v1.0/oauth2/userAccessToken      (clientId/clientSecret/code)
//  2. GET  {api}/v1.0/contact/users/me            header x-acs-dingtalk-access-token
//  3. GET  {oapi}/gettoken?appkey&appsecret       → enterprise access token (cached)
//  4. POST {oapi}/topapi/user/getbyunionid        form field `unionid` (all-lowercase)
//  5. POST {oapi}/topapi/v2/user/get              → result.name + result.org_email
//
// Identity model: the external_user_id is the unionId (stable across email
// renames/transfers). org_email is a NAME attribute (username for
// auto-created users), never an identity key — a reused org email must not
// hand a previous holder's account to the new owner.
//
// Error convention (handlers classify on these prefixes):
//   dingtalk:code:        authorization code / credentials rejected (step 1, 4xx)
//   dingtalk:permission:  app lacks a required permission / member not resolvable
//   dingtalk:upstream:    network failure, timeout, 5xx, or undecodable response
// The oapi gettoken URL carries the app secret as a query parameter, so
// request errors are sanitized with without_url() before they can reach a
// log line.
// =========================================================================

const DINGTALK_AUTHORIZE_URL: &str = "https://login.dingtalk.com/oauth2/auth";
const DINGTALK_API_BASE_URL: &str = "https://api.dingtalk.com";
const DINGTALK_OAPI_BASE_URL: &str = "https://oapi.dingtalk.com";

/// Corp access-token cache entry: keyed by (client_id, oapi_base), valued by
/// (token, fetched_at). Keyed so distinct DingTalk apps never share a token.
type DingTalkCorpTokenCache = Mutex<HashMap<(String, String), (String, Instant)>>;

/// Enterprise (corp) access token cache. The lock only guards the
/// map lookup/insert — it is never held across an `.await`.
fn dingtalk_corp_token_cache() -> &'static DingTalkCorpTokenCache {
    static CACHE: OnceLock<DingTalkCorpTokenCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Format a reqwest error WITHOUT the request URL: reqwest's Display embeds
/// the full URL, and the oapi gettoken call carries the app secret as a
/// query parameter — logging the raw error would leak it. Timeouts and
/// connect failures are still distinguished so callers can classify them.
fn sanitize_reqwest_error(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut msg = e.to_string();
    if e.is_timeout() {
        msg.push_str(" (timeout)");
    } else if e.is_connect() {
        msg.push_str(" (connect failure)");
    }
    msg
}

/// Extract the upstream error fields from a non-2xx DingTalk response body
/// (legacy oapi shape: errcode/errmsg; new api.dingtalk.com shape:
/// code/message). A non-JSON body (gateway HTML etc.) is excerpted instead.
/// The result always carries a leading space so callers can append it after
/// `status {status}`. Body content only — the request URL (which carries the
/// app secret on gettoken) never enters an error string.
async fn dingtalk_error_detail(resp: reqwest::Response) -> String {
    let body = resp.text().await.unwrap_or_default();
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return " (empty error body)".to_string();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let (Some(errcode), Some(errmsg)) = (
            v.get("errcode").and_then(|x| x.as_i64()),
            v.get("errmsg").and_then(|x| x.as_str()),
        ) {
            return format!(" errcode={errcode} errmsg={errmsg}");
        }
        if let Some(code) = v.get("code").and_then(|x| x.as_str()) {
            let message = v
                .get("message")
                .and_then(|x| x.as_str())
                .unwrap_or_default();
            return format!(" code={code} message={message}");
        }
    }
    const MAX_EXCERPT: usize = 200;
    let mut excerpt: String = trimmed.chars().take(MAX_EXCERPT).collect();
    if trimmed.chars().count() > MAX_EXCERPT {
        excerpt.push('…');
    }
    format!(" body={excerpt}")
}

struct DingTalkProvider {
    client_id: String,
    client_secret: String,
    #[cfg(test)]
    test_base: Option<String>,
}

impl DingTalkProvider {
    /// Step 3: enterprise access token, cached per (client_id, oapi_base)
    /// with TTL = expires_in - 120s (fresh token even under clock drift).
    async fn corp_access_token(
        &self,
        oapi_base: &str,
        client: &reqwest::Client,
    ) -> Result<String, String> {
        let key = (self.client_id.clone(), oapi_base.to_string());
        {
            let guard = dingtalk_corp_token_cache()
                .lock()
                .expect("dingtalk corp token cache lock");
            if let Some((token, expires_at)) = guard.get(&key) {
                if *expires_at > Instant::now() {
                    return Ok(token.clone());
                }
            }
        }

        #[derive(Deserialize)]
        struct CorpTokenResp {
            errcode: Option<i64>,
            errmsg: Option<String>,
            access_token: Option<String>,
            expires_in: Option<i64>,
        }

        let url = format!(
            "{oapi_base}/gettoken?appkey={}&appsecret={}",
            urlencoding::encode(&self.client_id),
            urlencoding::encode(&self.client_secret),
        );
        let resp = client.get(&url).send().await.map_err(|e| {
            format!(
                "dingtalk:upstream: corp token request: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = dingtalk_error_detail(resp).await;
            let prefix = if status.is_server_error() {
                "dingtalk:upstream"
            } else {
                "dingtalk:permission"
            };
            return Err(format!("{prefix}: corp token: status {status}{detail}"));
        }
        let payload: CorpTokenResp = resp.json().await.map_err(|e| {
            format!(
                "dingtalk:upstream: decode corp token response: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        if payload.errcode != Some(0) || payload.access_token.is_none() {
            return Err(format!(
                "dingtalk:permission: corp token: errcode={} errmsg={}",
                payload.errcode.unwrap_or_default(),
                payload.errmsg.unwrap_or_default()
            ));
        }
        let token = payload.access_token.expect("checked above");
        let ttl_secs = payload.expires_in.unwrap_or(7200).max(300) - 120;
        {
            let mut guard = dingtalk_corp_token_cache()
                .lock()
                .expect("dingtalk corp token cache lock");
            guard.insert(
                key,
                (
                    token.clone(),
                    Instant::now() + Duration::from_secs(ttl_secs as u64),
                ),
            );
        }
        Ok(token)
    }
}

#[async_trait]
impl OAuthProviderImpl for DingTalkProvider {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        format!(
            "{}?redirect_uri={}&client_id={}&response_type=code&scope=openid&state={}&prompt=consent",
            DINGTALK_AUTHORIZE_URL,
            urlencoding::encode(redirect_uri),
            urlencoding::encode(&self.client_id),
            urlencoding::encode(state),
        )
    }

    async fn exchange_code(&self, code: &str, _redirect_uri: &str) -> Result<OAuthUser, String> {
        let (api_base, oapi_base) = (DINGTALK_API_BASE_URL, DINGTALK_OAPI_BASE_URL);
        #[cfg(test)]
        let (api_base, oapi_base) = self.test_base.as_deref()
            .map_or((api_base, oapi_base), |base| (base, base));
        let client = timed_oauth_client()
            .map_err(|e| format!("dingtalk:upstream: build client: {e}"))?;

        // Step 1: user access token from the authorization code.
        #[derive(Deserialize)]
        struct UserTokenResp {
            #[serde(rename = "accessToken")]
            access_token: Option<String>,
            code: Option<String>,
            message: Option<String>,
        }
        let user_token_resp = client
            .post(format!("{api_base}/v1.0/oauth2/userAccessToken"))
            .json(&serde_json::json!({
                "clientId": self.client_id,
                "clientSecret": self.client_secret,
                "code": code,
                "grantType": "authorization_code",
            }))
            .send()
            .await
            .map_err(|e| {
                format!(
                    "dingtalk:upstream: user token exchange: {}",
                    sanitize_reqwest_error(e)
                )
            })?;
        if !user_token_resp.status().is_success() {
            let status = user_token_resp.status();
            let detail = dingtalk_error_detail(user_token_resp).await;
            let prefix = if status.is_server_error() {
                "dingtalk:upstream"
            } else {
                "dingtalk:code"
            };
            return Err(format!(
                "{prefix}: user token exchange: status {status}{detail}"
            ));
        }
        let user_token_payload: UserTokenResp = user_token_resp.json().await.map_err(|e| {
            format!(
                "dingtalk:upstream: decode user token response: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        let user_token = user_token_payload.access_token.ok_or_else(|| {
            format!(
                "dingtalk:code: user token exchange: empty access_token (code={}, message={})",
                user_token_payload.code.unwrap_or_default(),
                user_token_payload.message.unwrap_or_default()
            )
        })?;

        // Step 2: current user's unionId via the DingTalk user API (the
        // access token goes in the x-acs-dingtalk-access-token header, NOT
        // an Authorization: Bearer header).
        #[derive(Deserialize)]
        struct MeResp {
            #[serde(rename = "unionId")]
            union_id: Option<String>,
            nick: Option<String>,
        }
        let me_resp = client
            .get(format!("{api_base}/v1.0/contact/users/me"))
            .header("x-acs-dingtalk-access-token", &user_token)
            .send()
            .await
            .map_err(|e| format!("dingtalk:upstream: users/me: {}", sanitize_reqwest_error(e)))?;
        if !me_resp.status().is_success() {
            let status = me_resp.status();
            let prefix = if status.is_server_error() {
                "dingtalk:upstream"
            } else {
                "dingtalk:permission"
            };
            let detail = dingtalk_error_detail(me_resp).await;
            return Err(format!("{prefix}: users/me: status {status}{detail}"));
        }
        let me: MeResp = me_resp.json().await.map_err(|e| {
            format!(
                "dingtalk:upstream: decode users/me: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        let union_id = me
            .union_id
            .ok_or("dingtalk:permission: users/me: missing unionId")?;
        let nick = me.nick.unwrap_or_default();

        // Step 3: enterprise access token (cached).
        let corp_token = self.corp_access_token(oapi_base, &client).await?;

        // Step 4: resolve unionId → userid. The form field MUST be the
        // all-lowercase `unionid`; the camelCase variant returns errcode 22.
        #[derive(Deserialize)]
        struct ByUnionResp {
            errcode: Option<i64>,
            errmsg: Option<String>,
            result: Option<ByUnionResult>,
        }
        #[derive(Deserialize)]
        struct ByUnionResult {
            userid: Option<String>,
        }
        let by_union_resp = client
            .post(format!(
                "{oapi_base}/topapi/user/getbyunionid?access_token={corp_token}"
            ))
            .form(&[("unionid", union_id.as_str())])
            .send()
            .await
            .map_err(|e| {
                format!(
                    "dingtalk:upstream: getbyunionid: {}",
                    sanitize_reqwest_error(e)
                )
            })?;
        if !by_union_resp.status().is_success() {
            let status = by_union_resp.status();
            let detail = dingtalk_error_detail(by_union_resp).await;
            let prefix = if status.is_server_error() {
                "dingtalk:upstream"
            } else {
                "dingtalk:permission"
            };
            return Err(format!("{prefix}: getbyunionid: status {status}{detail}"));
        }
        let by_union: ByUnionResp = by_union_resp.json().await.map_err(|e| {
            format!(
                "dingtalk:upstream: decode getbyunionid: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        let userid = by_union.result.and_then(|r| r.userid).ok_or_else(|| {
            format!(
                "dingtalk:permission: getbyunionid: errcode={} errmsg={}",
                by_union.errcode.unwrap_or_default(),
                by_union.errmsg.unwrap_or_default()
            )
        })?;

        // Step 5: member profile — org_email ONLY (the top-level `email` is
        // account-scoped cross-org data and must not be used).
        #[derive(Deserialize)]
        struct UserGetResp {
            errcode: Option<i64>,
            errmsg: Option<String>,
            result: Option<UserGetResult>,
        }
        #[derive(Deserialize)]
        struct UserGetResult {
            name: Option<String>,
            org_email: Option<String>,
        }
        let user_get_resp = client
            .post(format!(
                "{oapi_base}/topapi/v2/user/get?access_token={corp_token}"
            ))
            .form(&[("userid", userid.as_str())])
            .send()
            .await
            .map_err(|e| {
                format!(
                    "dingtalk:upstream: v2/user/get: {}",
                    sanitize_reqwest_error(e)
                )
            })?;
        if !user_get_resp.status().is_success() {
            let status = user_get_resp.status();
            let detail = dingtalk_error_detail(user_get_resp).await;
            let prefix = if status.is_server_error() {
                "dingtalk:upstream"
            } else {
                "dingtalk:permission"
            };
            return Err(format!("{prefix}: v2/user/get: status {status}{detail}"));
        }
        let user_get: UserGetResp = user_get_resp.json().await.map_err(|e| {
            format!(
                "dingtalk:upstream: decode v2/user/get: {}",
                sanitize_reqwest_error(e)
            )
        })?;
        if user_get.errcode != Some(0) {
            return Err(format!(
                "dingtalk:permission: v2/user/get: errcode={} errmsg={}",
                user_get.errcode.unwrap_or_default(),
                user_get.errmsg.unwrap_or_default()
            ));
        }
        let result = user_get
            .result
            .ok_or("dingtalk:permission: v2/user/get: empty result")?;
        let name = result.name.unwrap_or_default();
        let org_email = result
            .org_email
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty());

        Ok(OAuthUser {
            external_user_id: union_id,
            external_username: org_email.clone().unwrap_or_else(|| nick.clone()),
            display_name: Some(name).filter(|n| !n.is_empty()),
            org_email,
        })
    }
}

/// Whether the provider is configured to auto-create a local user on first
/// sign-in (DingTalk, Google, or GitHub; read from config_json's `auto_create_user`).
/// Invalid JSON or a non-bool value means off — never a hard error at the
/// hot path.
pub(crate) fn provider_auto_create_user(provider: &omt_common::models::OAuthProvider) -> bool {
    if !matches!(
        provider.provider_type.as_str(),
        "dingtalk" | "google" | "github"
    ) {
        return false;
    }
    let Ok(serde_json::Value::Object(map)) =
        serde_json::from_str::<serde_json::Value>(&provider.config_json)
    else {
        return false;
    };
    matches!(
        map.get("auto_create_user"),
        Some(serde_json::Value::Bool(true))
    )
}

// =========================================================================
// Factory
// =========================================================================

fn create_provider(
    provider_type: &str,
    app_id: &str,
    app_secret: &str,
    config_json: &str,
    registration_allowed: bool,
) -> Result<Option<Box<dyn OAuthProviderImpl>>, ProviderConfigError> {
    match provider_type {
        "feishu" => Ok(Some(Box::new(crate::feishu::FeishuConfig {
            app_id: app_id.to_string(),
            app_secret: app_secret.to_string(),
            ..Default::default()
        }))),
        "github" => {
            let config = parse_github_config(config_json)?;
            Ok(Some(Box::new(GitHubProvider {
                client_id: app_id.to_string(),
                client_secret: app_secret.to_string(),
                endpoints: config.endpoints,
                auto_create_user: registration_allowed && config.auto_create_user,
            })))
        }
        "dingtalk" => Ok(Some(Box::new(DingTalkProvider {
            client_id: app_id.to_string(),
            client_secret: app_secret.to_string(),
            #[cfg(test)]
            test_base: None,
        }))),
        "google" => {
            let config = parse_google_config(config_json)?;
            Ok(Some(Box::new(GoogleProvider {
                client_id: app_id.to_string(),
                client_secret: app_secret.to_string(),
                endpoints: config.endpoints,
                #[cfg(test)]
                test_endpoints: None,
            })))
        }
        _ => Ok(None),
    }
}

/// Error returned by [`resolve`].
#[derive(Debug, Error)]
pub enum ResolveError {
    /// The `provider_type` field is not a recognised OAuth provider.
    #[error("unsupported provider type: {0}")]
    Unsupported(String),
    /// Decryption of the stored app secret failed.
    #[error("decrypt app_secret: {0}")]
    Decrypt(String),
    /// GitHub config_json failed validation.
    #[error("invalid config_json: {0}")]
    InvalidConfig(#[from] ProviderConfigError),
}

/// Decrypt `provider.app_secret_encrypted` and construct the concrete
/// `OAuthProviderImpl` for the given DB record.
///
/// Returns `Err(ResolveError::Decrypt(_))` if decryption fails, or
/// `Err(ResolveError::Unsupported(_))` if the provider type is unknown.
pub fn resolve(
    provider: &omt_common::models::OAuthProvider,
    crypto: &omt_common::crypto::CryptoService,
) -> Result<Box<dyn OAuthProviderImpl>, ResolveError> {
    resolve_with_registration(provider, crypto, false)
}

pub(crate) fn resolve_with_registration(
    provider: &omt_common::models::OAuthProvider,
    crypto: &omt_common::crypto::CryptoService,
    registration_allowed: bool,
) -> Result<Box<dyn OAuthProviderImpl>, ResolveError> {
    let app_secret = crypto
        .decrypt(&provider.app_secret_encrypted)
        .map_err(|e| ResolveError::Decrypt(e.to_string()))?;
    create_provider(
        &provider.provider_type,
        &provider.app_id,
        &app_secret,
        &provider.config_json,
        registration_allowed,
    )?
    .ok_or_else(|| ResolveError::Unsupported(provider.provider_type.clone()))
}

#[cfg(test)]
mod github_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn github_authorize_url_requests_minimal_scope() {
        let provider = GitHubProvider {
            client_id: "gh-client".to_string(),
            client_secret: "gh-secret".to_string(),
            endpoints: None,
            auto_create_user: false,
        };

        let url = provider.authorize_url("test-state", "https://example.com/callback");

        assert_eq!(
            url,
            "https://github.com/login/oauth/authorize?client_id=gh-client&response_type=code&redirect_uri=https%3A%2F%2Fexample.com%2Fcallback&scope=read%3Auser&state=test-state"
        );
    }

    #[test]
    fn github_config_accepts_login_allowlist() {
        let config = parse_github_config(
            r#"{"allowed_users":[{"type":"login","value":"alice"},{"type":"login","value":"bob"}]}"#,
        )
        .expect("github config should parse");

        assert_eq!(
            config.allowed_logins,
            Some(vec!["alice".to_string(), "bob".to_string()])
        );
    }

    #[test]
    fn github_config_accepts_id_allowlist() {
        let config = parse_github_config(
            r#"{"allowed_users":[{"type":"id","value":"12345"},{"type":"id","value":"67890"}]}"#,
        )
        .expect("github config should parse");

        assert_eq!(
            config.allowed_ids,
            Some(vec!["12345".to_string(), "67890".to_string()])
        );
        assert_eq!(config.allowed_logins, None);
    }

    #[test]
    fn github_config_rejects_non_numeric_id_entries() {
        // An id entry that is not a bare numeric id can never match anything;
        // refusing it at parse time beats an allow-list that silently admits
        // nobody (issue #16 W1-06).
        for bad in ["octocat", "", " 12345", "12345 ", "12a45", "-1"] {
            let err = parse_github_config(&format!(
                r#"{{"allowed_users":[{{"type":"id","value":"{bad}"}}]}}"#
            ))
            .expect_err("a non-numeric id entry must be refused");
            assert!(
                err.to_string().contains("not a numeric user id"),
                "{bad:?}: {err}"
            );
        }
    }

    fn github_provider_with_allowlist(config_json: &str) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "GitHub".to_string(),
            app_id: "gh-client".to_string(),
            app_secret_encrypted: "unused".to_string(),
            config_json: config_json.to_string(),
            ..omts_storage::test_support::provider(
                "github-main",
                "github",
                "https://app.example.com/oauth/callback",
                now,
            )
        }
    }

    fn github_user(id: &str, login: &str) -> OAuthUser {
        OAuthUser {
            external_user_id: id.to_string(),
            external_username: login.to_string(),
            display_name: None,
            org_email: None,
        }
    }

    #[test]
    fn github_allowlist_by_id_matches_external_user_id() {
        // issue #16 W1-06: a GitHub login can be renamed, so a login entry
        // admitted whoever holds the name today. An id entry is matched
        // against the immutable numeric id instead.
        let provider = github_provider_with_allowlist(
            r#"{"allowed_users":[{"type":"id","value":"12345"}]}"#,
        );
        // The listed account is admitted whatever its login is now.
        assert!(oauth_user_allowed(&provider, &github_user("12345", "renamed-later"))
            .expect("config parses"));
        // Another account is refused, with or without the abandoned login.
        assert!(!oauth_user_allowed(&provider, &github_user("67890", "old-login"))
            .expect("config parses"));
        // An id entry is an id: a login that merely spells the same digits
        // does not match.
        assert!(!oauth_user_allowed(&provider, &github_user("67890", "12345"))
            .expect("config parses"));
    }

    #[test]
    fn github_allowlist_keeps_matching_legacy_login_entries() {
        // Configs written before id entries existed keep working unchanged.
        let provider = github_provider_with_allowlist(
            r#"{"allowed_users":[{"type":"login","value":"octocat"}]}"#,
        );
        assert!(oauth_user_allowed(&provider, &github_user("1", "octocat")).expect("config parses"));
        assert!(!oauth_user_allowed(&provider, &github_user("1", "octocat2"))
            .expect("config parses"));
        // A login entry is a login: it does not match the numeric id.
        assert!(!oauth_user_allowed(&provider, &github_user("octocat", "someone-else"))
            .expect("config parses"));
    }

    #[test]
    fn github_allowlist_mixed_entries_admit_either_kind() {
        let provider = github_provider_with_allowlist(
            r#"{"allowed_users":[{"type":"id","value":"12345"},{"type":"login","value":"octocat"}]}"#,
        );
        assert!(oauth_user_allowed(&provider, &github_user("12345", "anything"))
            .expect("config parses"));
        assert!(oauth_user_allowed(&provider, &github_user("99999", "octocat"))
            .expect("config parses"));
        assert!(!oauth_user_allowed(&provider, &github_user("99999", "other"))
            .expect("config parses"));
    }

    /// A provider of `provider_type` whose endpoints come from `config_json`.
    fn provider_with_config(
        crypto: &omt_common::crypto::CryptoService,
        provider_type: &str,
        config_json: String,
    ) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "Overridden".to_string(),
            app_id: "gh-client".to_string(),
            app_secret_encrypted: crypto.encrypt("gh-secret").expect("encrypt secret"),
            config_json,
            ..omts_storage::test_support::provider(
                "github-main",
                provider_type,
                "https://app.example.com/auth/oauth/callback/github-main",
                now,
            )
        }
    }

    fn github_overrides(crypto: &omt_common::crypto::CryptoService, access_token_url: &str, user_api_url: &str) -> omt_common::models::OAuthProvider {
        provider_with_config(
            crypto,
            "github",
            format!(
                r#"{{"authorize_url":"https://8.8.8.8/a","access_token_url":"{access_token_url}","user_api_url":"{user_api_url}"}}"#
            ),
        )
    }

    /// A stand-in endpoint on the loopback, reached by the name `localhost`:
    /// answers every request with `body` and records what arrived — method,
    /// path and `Authorization`.
    async fn stand_in(
        body: &'static str,
    ) -> (
        u16,
        std::sync::Arc<std::sync::Mutex<Vec<(String, String, Option<String>)>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("localhost:0")
            .await
            .expect("bind stand-in");
        let port = listener.local_addr().expect("local addr").port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let app = axum::Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                let record = Arc::clone(&record);
                async move {
                    record.lock().expect("seen").push((
                        method.to_string(),
                        uri.path().to_string(),
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string),
                    ));
                    ([(axum::http::header::CONTENT_TYPE, "application/json")], body)
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve stand-in") });
        (port, seen)
    }

    /// A loopback listener that counts connections and drops each at once.
    async fn counting_listener() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::Ordering;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind counter");
        let port = listener.local_addr().expect("local addr").port();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        (port, connections)
    }

    #[tokio::test]
    async fn exchange_refuses_private_endpoint_overrides_without_connecting() {
        // issue #16 W1-05: a provider saved before this check (or with a host
        // whose DNS answer changed) must not get the app secret posted to a
        // private address. The gate runs right before the request.
        let crypto =
            omt_common::crypto::CryptoService::for_tests("test-crypto-secret-for-oauth-config");
        let provider = |provider_type: &str, config_json: String| {
            provider_with_config(&crypto, provider_type, config_json)
        };
        let github = |access_token_url: &str, user_api_url: &str| {
            github_overrides(&crypto, access_token_url, user_api_url)
        };

        for (label, provider) in [
            (
                "private token endpoint",
                github("https://10.0.0.1/t", "https://8.8.8.8/u"),
            ),
            (
                "private userinfo endpoint",
                github("https://8.8.8.8/t", "https://10.0.0.1/u"),
            ),
            (
                "cloud metadata address",
                github("https://8.8.8.8/t", "https://169.254.169.254/latest/meta-data"),
            ),
            (
                "unique-local v6",
                github("https://[fd00::1]/t", "https://8.8.8.8/u"),
            ),
            (
                "google private token endpoint",
                provider(
                    "google",
                    r#"{"token_url":"https://10.0.0.1/t","userinfo_url":"https://8.8.8.8/u"}"#.to_string(),
                ),
            ),
        ] {
            let provider_impl = resolve(&provider, &crypto).expect("resolve provider");
            let err = provider_impl
                .exchange_code("code", "https://app.example.com/cb")
                .await
                .expect_err("a private endpoint must be refused");
            assert!(
                err.contains("endpoint override rejected"),
                "{label}: {err}"
            );
            // The refusal names no address: it travels to the login page.
            for needle in ["10.0.0.1", "169.254.169.254", "fd00::1"] {
                assert!(!err.contains(needle), "{label}: {err}");
            }
        }

        // Cleartext to a public host is refused one layer earlier: such a
        // config fails to read at all, so no provider is ever built from it.
        assert!(
            resolve(&github("http://8.8.8.8/t", "https://8.8.8.8/u"), &crypto).is_err(),
            "cleartext to a public host must be refused when the config is read"
        );

        // A loopback stand-in is the one non-public destination that gets
        // through: the request is really attempted (nothing listens here).
        let provider_impl = resolve(&github("http://127.0.0.1:1/t", "http://127.0.0.1:1/u"), &crypto)
            .expect("resolve provider");
        let err = provider_impl
            .exchange_code("code", "https://app.example.com/cb")
            .await
            .expect_err("nothing listens on 127.0.0.1:1");
        assert!(
            !err.contains("endpoint override rejected"),
            "a loopback stand-in must reach the request: {err}"
        );
    }

    /// issue #16 W1-05 (codex p3): reqwest keeps ONE address override per
    /// host name. Pinning each endpoint with its own port let the last one
    /// win, and the token request go to the port of the userinfo endpoint —
    /// a failed login, or a different service on the same host.
    #[tokio::test]
    async fn overridden_endpoints_on_one_host_each_keep_their_own_port() {
        let crypto =
            omt_common::crypto::CryptoService::for_tests("test-crypto-secret-for-oauth-config");
        let (token_port, token_seen) = stand_in(r#"{"access_token":"stand-in-token"}"#).await;
        let (user_port, user_seen) = stand_in(r#"{"id":42,"login":"octocat"}"#).await;
        assert_ne!(token_port, user_port);
        let provider = github_overrides(
            &crypto,
            &format!("http://localhost:{token_port}/token"),
            &format!("http://localhost:{user_port}/userinfo"),
        );

        let provider_impl = resolve(&provider, &crypto).expect("resolve provider");
        let user = provider_impl
            .exchange_code("code", "https://app.example.com/cb")
            .await
            .expect("exchange through the stand-ins");

        assert_eq!(user.external_user_id, "42");
        assert_eq!(user.external_username, "octocat");
        assert_eq!(
            *token_seen.lock().expect("seen"),
            vec![("POST".to_string(), "/token".to_string(), None)],
            "the token request belongs to the token endpoint's port"
        );
        assert_eq!(
            *user_seen.lock().expect("seen"),
            vec![(
                "GET".to_string(),
                "/userinfo".to_string(),
                Some("Bearer stand-in-token".to_string())
            )],
            "the userinfo request belongs to the userinfo endpoint's port"
        );
    }

    /// issue #16 W1-05 (codex p3): reqwest reads the proxy variables by
    /// default. Through a proxy the connection goes to the proxy, which
    /// resolves the name itself — past the addresses just checked and
    /// pinned. Overridden endpoints connect directly, nothing else changes.
    /// issue #16 W1-05 (codex p3): one pin per host name. Two endpoints on
    /// one host produced two pins, and reqwest's single override per name
    /// kept only the last.
    #[test]
    fn overridden_endpoint_pins_one_entry_per_name() {
        let pins = overridden_endpoint_pins(&[
            "http://localhost:1/token".to_string(),
            "http://localhost:2/userinfo".to_string(),
            "http://127.0.0.1:3/other".to_string(),
            "http://[::1]:4/other".to_string(),
        ])
        .expect("loopback stand-ins validate");
        assert_eq!(pins.len(), 1, "one entry per name, none for literals: {pins:?}");
        assert_eq!(pins[0].0, "localhost");
        assert!(pins[0].1.is_loopback(), "{pins:?}");
        // A refused URL refuses the whole set: nothing is pinned.
        assert!(overridden_endpoint_pins(&["https://10.0.0.1/token".to_string()]).is_err());
    }

    #[tokio::test]
    async fn overridden_endpoints_never_go_through_a_system_proxy() {
        let (proxy_port, connections) = counting_listener().await;
        // Only this test touches the proxy variables, for the moment the
        // client is built in. The unit tests make no other https request.
        let saved = [
            ("HTTPS_PROXY", std::env::var("HTTPS_PROXY").ok()),
            ("https_proxy", std::env::var("https_proxy").ok()),
        ];
        for name in ["HTTPS_PROXY", "https_proxy"] {
            std::env::set_var(name, format!("http://127.0.0.1:{proxy_port}"));
        }
        let client = client_for_overridden_endpoints(
            &["https://8.8.8.8:1/token"],
            Some(std::time::Duration::from_secs(2)),
        )
        .await;
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }

        let client = client.expect("client");
        // Nothing listens on 8.8.8.8:1 — refused, filtered or timed out;
        // where the attempt went is what matters.
        let _ = client.get("https://8.8.8.8:1/token").send().await;
        assert_eq!(
            connections.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the connection went to the proxy"
        );
    }

    #[test]
    fn github_config_accepts_empty_string_as_allow_all() {
        let config = parse_github_config("").expect("empty github config should parse");

        assert_eq!(config.allowed_logins, None);
    }

    #[test]
    fn github_config_accepts_missing_allowed_users_as_allow_all() {
        let config = parse_github_config("{}").expect("missing allowlist should parse");

        assert_eq!(config.allowed_logins, None);
    }

    #[test]
    fn github_config_accepts_empty_allowed_users_as_allow_all() {
        let config =
            parse_github_config(r#"{"allowed_users":[]}"#).expect("empty allowlist should parse");

        assert_eq!(config.allowed_logins, None);
    }

    #[test]
    fn github_config_accepts_endpoint_overrides() {
        let config = parse_github_config(
            r#"{
                "authorize_url":"http://127.0.0.1:18080/authorize",
                "access_token_url":"http://127.0.0.1:18080/access_token",
                "user_api_url":"http://127.0.0.1:18080/user"
            }"#,
        )
        .expect("github config with endpoint overrides should parse");

        let endpoints = config
            .endpoints
            .expect("endpoint overrides should be present");
        assert_eq!(endpoints.authorize_url, "http://127.0.0.1:18080/authorize");
        assert_eq!(
            endpoints.access_token_url,
            "http://127.0.0.1:18080/access_token"
        );
        assert_eq!(endpoints.user_api_url, "http://127.0.0.1:18080/user");
    }

    #[test]
    fn resolve_uses_github_endpoint_overrides_from_config_json() {
        let crypto =
            omt_common::crypto::CryptoService::for_tests("test-crypto-secret-for-oauth-config");
        let now = chrono::Utc::now();
        let provider = omt_common::models::OAuthProvider {
            display_name: "GitHub".to_string(),
            app_id: "gh-client".to_string(),
            app_secret_encrypted: crypto.encrypt("gh-secret").expect("encrypt secret"),
            config_json: r#"{
                "authorize_url":"http://127.0.0.1:18080/authorize",
                "access_token_url":"http://127.0.0.1:18080/access_token",
                "user_api_url":"http://127.0.0.1:18080/user"
            }"#
            .to_string(),
            ..omts_storage::test_support::provider(
                "github-main",
                "github",
                "https://app.example.com/auth/oauth/callback/github-main",
                now,
            )
        };

        let provider_impl = resolve(&provider, &crypto).expect("resolve github provider");
        let authorize_url = provider_impl.authorize_url("state-123", &provider.redirect_uri);

        assert!(
            authorize_url.starts_with("http://127.0.0.1:18080/authorize?"),
            "authorize_url should use config override, got {authorize_url}"
        );
    }

    #[test]
    fn github_config_rejects_unknown_allowlist_type() {
        // `id` used to be the example here; it is a supported kind since
        // issue #16 W1-06, so the example is a genuinely unknown type.
        let err = parse_github_config(r#"{"allowed_users":[{"type":"team","value":"eng"}]}"#)
            .expect_err("github config should reject unsupported allowlist types");

        assert!(err.to_string().contains("unsupported allowed_users type"));
    }

    #[test]
    fn github_config_rejects_malformed_json() {
        let err = parse_github_config(r#"{"allowed_users":["#)
            .expect_err("github config should reject malformed json");

        assert!(err.to_string().contains("invalid provider config JSON"));
    }

    #[test]
    fn non_github_provider_is_always_allowed() {
        let now = chrono::Utc::now();
        let provider = omt_common::models::OAuthProvider {
            display_name: "Feishu".to_string(),
            app_id: "app-id".to_string(),
            app_secret_encrypted: "unused".to_string(),
            config_json: "{not-json".to_string(),
            ..omts_storage::test_support::provider(
                "feishu-main",
                "feishu",
                "https://app.example.com/oauth/callback",
                now,
            )
        };

        assert!(oauth_user_allowed(
            &provider,
            &OAuthUser {
                external_user_id: "feishu-user".to_string(),
                external_username: "someone".to_string(),
                display_name: None,
                org_email: None,
            }
        )
        .expect("non-github providers ignore config_json"));
    }
}

#[cfg(test)]
pub(crate) mod mock_http {
    use axum::extract::ConnectInfo;
    use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    pub struct Request {
        pub peer: SocketAddr,
        pub method: Method,
        pub uri: Uri,
        pub headers: HeaderMap,
        pub body: String,
    }

    pub struct Server {
        pub base: String,
        pub requests: Arc<Mutex<Vec<Request>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    pub async fn serve(
        respond: impl Fn(&str) -> (u16, &'static str) + Clone + Send + Sync + 'static,
    ) -> Server {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();
        let app = axum::Router::new().fallback(
            move |ConnectInfo(peer): ConnectInfo<SocketAddr>,
                  method: Method,
                  uri: Uri,
                  headers: HeaderMap,
                  body: String| {
                let (status, response) = respond(uri.path());
                received.lock().unwrap().push(Request {
                    peer,
                    method,
                    uri,
                    headers,
                    body,
                });
                async move {
                    (
                        StatusCode::from_u16(status).unwrap(),
                        [(header::CONTENT_TYPE, "application/json")],
                        response,
                    )
                }
            },
        );
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Server {
            base,
            requests,
            task,
        }
    }
}

#[cfg(test)]
mod feishu_tests {
    use super::{OAuthProviderImpl, mock_http};
    use crate::feishu::FeishuConfig;

    #[tokio::test]
    async fn legacy_and_provider_callbacks_share_transport_but_keep_their_own_redirects() {
        let mock = mock_http::serve(|path| match path {
            "/open-apis/authen/v2/oauth/token" => (200, r#"{"code":0,"access_token":"token"}"#),
            "/open-apis/authen/v1/user_info" => {
                (200, r#"{"code":0,"data":{"open_id":"id","name":"user"}}"#)
            }
            _ => (404, "{}"),
        })
        .await;
        let config = FeishuConfig {
            app_id: "test-app".into(),
            app_secret: "test-secret".into(),
            redirect_uri: "https://app.example.com/legacy".into(),
            base_url: Some(mock.base.clone()),
            ..Default::default()
        };
        let provider: &dyn OAuthProviderImpl = &config;
        let redirect = "https://app.example.com/oauth-callback/feishu";
        assert_eq!(
            config.authorize_url("state"),
            provider.authorize_url("state", &config.redirect_uri)
        );
        assert!(
            provider
                .authorize_url("state", redirect)
                .contains(&format!("redirect_uri={}", urlencoding::encode(redirect)))
        );
        let legacy = config.exchange_code("legacy").await.unwrap();
        let user = provider.exchange_code("provider", redirect).await.unwrap();
        assert_eq!(legacy.open_id, "id");
        assert_eq!(user.external_user_id, legacy.open_id);
        assert_eq!(user.external_username, legacy.name);
        assert_eq!(user.display_name, None);
        assert_eq!(user.org_email, None);

        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(
            requests
                .iter()
                .all(|request| request.peer == requests[0].peer)
        );
        for (pair, (code, callback)) in requests.chunks_exact(2).zip([
            ("legacy", config.redirect_uri.as_str()),
            ("provider", redirect),
        ]) {
            assert_eq!(pair[0].method, "POST");
            assert!(!pair[0].headers.contains_key("authorization"));
            let body: serde_json::Value = serde_json::from_str(&pair[0].body).unwrap();
            assert_eq!(body["code"], code);
            assert_eq!(body["redirect_uri"], callback);
            assert_eq!(pair[1].method, "GET");
            assert_eq!(pair[1].headers["authorization"], "Bearer token");
        }
    }
}

#[cfg(test)]
mod dingtalk_tests {
    use super::*;

    const REDIRECT: &str = "https://app.example.com/oauth-callback/dt";
    const TOKEN: &str = "/v1.0/oauth2/userAccessToken";
    const CONTACT: &str = "/v1.0/contact/users/me";
    const UNION_ID: &str = "/topapi/user/getbyunionid";
    const PROFILE: &str = "/topapi/v2/user/get";

    async fn mock_dingtalk(
        failure: Option<(&'static str, u16, &'static str)>,
    ) -> mock_http::Server {
        let mock = mock_http::serve(move |path| {
            if let Some((_, status, body)) = failure.filter(|(target, _, _)| path == *target) {
                return (status, body);
            }
            let body = match path {
                TOKEN => r#"{"accessToken":"u-token","expireIn":7200}"#,
                CONTACT => r#"{"unionId":"union-1","nick":"nick-1"}"#,
                "/gettoken" => r#"{"errcode":0,"errmsg":"ok","access_token":"c-token","expires_in":7200}"#,
                UNION_ID => r#"{"errcode":0,"errmsg":"ok","result":{"userid":"user-1"}}"#,
                PROFILE => r#"{"errcode":0,"errmsg":"ok","result":{"name":"张三","org_email":"zhangsan@corp.test"}}"#,
                _ => return (404, r#"{"errcode":404,"errmsg":"not found"}"#),
            };
            (200, body)
        }).await;
        // The OS may reuse a port from a completed test.
        dingtalk_corp_token_cache()
            .lock()
            .unwrap()
            .retain(|(_, base), _| base != &mock.base);
        mock
    }

    fn provider_for_test(client_id: &str, base: &str) -> DingTalkProvider {
        DingTalkProvider {
            client_id: client_id.to_string(),
            client_secret: "app-secret".to_string(),
            test_base: Some(base.to_owned()),
        }
    }

    #[test]
    fn dingtalk_authorize_url_has_required_params() {
        let provider = provider_for_test("app-key", "http://127.0.0.1");
        let url = provider.authorize_url("state-1", "https://app.example.com/oauth-callback/dt");
        assert!(
            url.starts_with("https://login.dingtalk.com/oauth2/auth?"),
            "unexpected authorize URL: {url}"
        );
        assert!(url.contains("client_id=app-key"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("scope=openid"));
        assert!(url.contains("prompt=consent"));
        assert!(url.contains("state=state-1"));
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fapp.example.com%2Foauth-callback%2Fdt"),
            "redirect_uri must be URL-encoded: {url}"
        );
    }

    #[tokio::test]
    async fn dingtalk_exchange_keeps_union_id_and_falls_back_to_nick_without_org_email() {
        let no_email = r#"{"errcode":0,"errmsg":"ok","result":{"name":"张三"}}"#;
        for (response, email, username) in [
            (None, Some("zhangsan@corp.test"), "zhangsan@corp.test"),
            (Some((PROFILE, 200, no_email)), None, "nick-1"),
        ] {
            let mock = mock_dingtalk(response).await;
            let user = provider_for_test("app-key", &mock.base)
                .exchange_code("the-code", REDIRECT)
                .await
                .unwrap();
            assert_eq!(user.external_user_id, "union-1");
            assert_eq!(user.external_username, username);
            assert_eq!(user.org_email.as_deref(), email);
            assert_eq!(user.display_name.as_deref(), Some("张三"));
            let requests = mock.requests.lock().unwrap();
            let lookup = requests
                .iter()
                .find(|request| request.uri.path() == UNION_ID)
                .unwrap();
            assert_eq!(lookup.method, "POST");
            assert_eq!(lookup.body, "unionid=union-1");
        }
    }

    #[tokio::test]
    async fn dingtalk_corp_token_cached_per_client_id() {
        let mock = mock_dingtalk(None).await;
        for (app, code) in [
            ("app-key", "code-1"),
            ("app-key", "code-2"),
            ("other-key", "code-3"),
        ] {
            provider_for_test(app, &mock.base)
                .exchange_code(code, REDIRECT)
                .await
                .unwrap();
        }
        let requests = mock.requests.lock().unwrap();
        let corp_requests: Vec<_> = requests
            .iter()
            .filter(|request| request.uri.path() == "/gettoken")
            .map(|request| request.uri.query().unwrap())
            .collect();
        assert_eq!(corp_requests.len(), 2);
        assert!(corp_requests[0].contains("appkey=app-key"));
        assert!(corp_requests[1].contains("appkey=other-key"));
        assert_eq!(requests.len(), 14);
        assert!(
            requests
                .iter()
                .all(|request| request.peer == requests[0].peer)
        );
    }

    #[tokio::test]
    async fn dingtalk_exchange_classifies_api_failures_and_limits_error_details() {
        let busy = r#"{"errcode":500,"errmsg":"boom"}"#;
        let forbidden =
            r#"{"code":"Forbidden.AccessDenied","message":"no permission","requestid":"req-1"}"#;
        for (path, status, body, code, prefix) in [
            (CONTACT, 500, busy, "the-code", "dingtalk:upstream:"),
            (
                UNION_ID,
                500,
                busy,
                "the-code",
                "dingtalk:upstream: getbyunionid: status 500",
            ),
            (CONTACT, 403, forbidden, "the-code", "dingtalk:permission:"),
            (
                UNION_ID,
                200,
                r#"{"errcode":22,"errmsg":"no permission"}"#,
                "the-code",
                "dingtalk:permission:",
            ),
            (
                TOKEN,
                400,
                r#"{"code":"InvalidCode","message":"bad code"}"#,
                "bad-code",
                "dingtalk:code:",
            ),
        ] {
            let mock = mock_dingtalk(Some((path, status, body))).await;
            let error = provider_for_test("app-key", &mock.base)
                .exchange_code(code, REDIRECT)
                .await
                .unwrap_err();
            assert!(error.starts_with(prefix), "{path} {status}: {error}");
            if path == UNION_ID && status == 500 {
                assert!(
                    error.contains("errcode=500") && error.contains("errmsg=boom"),
                    "{error}"
                );
            }
            if status == 403 {
                assert!(
                    error.contains("status 403") && error.contains("Forbidden.AccessDenied"),
                    "{error}"
                );
                assert!(!error.contains("requestid"));
            }
        }
    }

    fn oauth_provider(config_json: &str) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "DingTalk".to_string(),
            app_id: "app-key".to_string(),
            app_secret_encrypted: "unused".to_string(),
            config_json: config_json.to_string(),
            ..omts_storage::test_support::provider(
                "dingtalk-main",
                "dingtalk",
                "https://app.example.com/oauth-callback/dingtalk-main",
                now,
            )
        }
    }

    #[test]
    fn provider_auto_create_user_parses_config_json() {
        assert!(provider_auto_create_user(&oauth_provider(
            r#"{"auto_create_user":true}"#
        )));
        assert!(!provider_auto_create_user(&oauth_provider(
            r#"{"auto_create_user":false}"#
        )));
        assert!(!provider_auto_create_user(&oauth_provider(r#"{}"#)));
        assert!(!provider_auto_create_user(&oauth_provider("")));
        assert!(!provider_auto_create_user(&oauth_provider("{not-json")));
        assert!(!provider_auto_create_user(&oauth_provider(
            r#"{"auto_create_user":"yes"}"#
        )));
    }

    #[test]
    fn provider_auto_create_user_only_for_supported_providers() {
        let mut p = oauth_provider(r#"{"auto_create_user":true}"#);
        p.provider_type = "github".to_string();
        assert!(provider_auto_create_user(&p));
        p.provider_type = "feishu".to_string();
        assert!(
            !provider_auto_create_user(&p),
            "auto_create_user must stay opt-in per provider type"
        );
        p.provider_type = "google".to_string();
        assert!(provider_auto_create_user(&p));
    }
}

#[cfg(test)]
mod google_tests {
    use super::*;

    const REDIRECT: &str = "https://app.example.com/oauth-callback/google-main";

    async fn mock_google(failure: Option<(&'static str, u16, &'static str)>) -> mock_http::Server {
        mock_http::serve(move |path| {
            if let Some((_, status, body)) = failure.filter(|(target, _, _)| path == *target) {
                return (status, body);
            }
            match path {
                "/token" => (200, r#"{"access_token":"g-token","token_type":"Bearer"}"#),
                "/userinfo" => (200, r#"{"sub":"sub-1","email":"User@Example.com","email_verified":true,"name":"User One"}"#),
                _ => (404, r#"{"error":"not_found"}"#),
            }
        }).await
    }

    fn provider_for_test(base: &str) -> GoogleProvider {
        GoogleProvider {
            client_id: "google-client".to_string(),
            client_secret: "google-secret".to_string(),
            endpoints: None,
            test_endpoints: Some(GoogleEndpoints {
                token_url: format!("{base}/token"),
                userinfo_url: format!("{base}/userinfo"),
            }),
        }
    }

    #[test]
    fn google_authorize_url_has_required_params() {
        let url = provider_for_test("http://127.0.0.1").authorize_url(
            "state-1",
            "https://app.example.com/oauth-callback/google-main",
        );
        assert!(
            url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"),
            "google authorize URL must use the official endpoint, got: {url}"
        );
        assert!(url.contains("response_type=code"), "{url}");
        assert!(
            url.contains("scope=openid%20email%20profile"),
            "email scope is what makes the userinfo email claim appear: {url}"
        );
        assert!(url.contains("client_id=google-client"), "{url}");
        assert!(
            url.contains(&format!(
                "redirect_uri={}",
                urlencoding::encode("https://app.example.com/oauth-callback/google-main")
            )),
            "{url}"
        );
        assert!(url.contains("state=state-1"), "{url}");
    }

    #[tokio::test]
    async fn google_full_exchange_returns_sub_and_verified_email() {
        let mock = mock_google(None).await;
        let user = provider_for_test(&mock.base)
            .exchange_code("the-code", REDIRECT)
            .await
            .unwrap();
        assert_eq!(user.external_user_id, "sub-1");
        assert_eq!(user.external_username, "user@example.com");
        assert_eq!(user.org_email.as_deref(), Some("user@example.com"));
        assert_eq!(user.display_name.as_deref(), Some("User One"));

        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "{requests:?}");
        let token = &requests[0];
        assert_eq!(token.method, "POST");
        assert_eq!(token.uri, "/token");
        assert!(!token.headers.contains_key("authorization"));
        let form: HashMap<_, _> = url::form_urlencoded::parse(token.body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(form["code"], "the-code");
        assert_eq!(form["client_id"], "google-client");
        assert_eq!(form["client_secret"], "google-secret");
        assert_eq!(form["redirect_uri"], REDIRECT);
        assert!(
            token
                .body
                .contains(&format!("redirect_uri={}", urlencoding::encode(REDIRECT)))
        );
        assert_eq!(form["grant_type"], "authorization_code");
        let info = &requests[1];
        assert_eq!(info.method, "GET");
        assert_eq!(info.uri, "/userinfo");
        assert_eq!(info.headers["authorization"], "Bearer g-token");
        assert_eq!(info.peer, token.peer);
    }

    #[tokio::test]
    async fn google_exchange_classifies_token_userinfo_and_email_failures() {
        for (path, status, body, code, prefix, detail) in [
            (
                "/token",
                400,
                r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
                "bad-code",
                "google:code:",
                None,
            ),
            (
                "/token",
                500,
                r#"{"error":"server_error"}"#,
                "the-code",
                "google:upstream:",
                None,
            ),
            (
                "/userinfo",
                403,
                r#"{"error":"insufficient_permissions"}"#,
                "the-code",
                "google:permission:",
                None,
            ),
            (
                "/userinfo",
                200,
                r#"{"sub":"sub-2","email":"Unverified@Example.com","email_verified":false}"#,
                "the-code",
                "google:code:",
                Some("not verified"),
            ),
            (
                "/userinfo",
                200,
                r#"{"sub":"sub-3","email_verified":true,"name":"No Email"}"#,
                "the-code",
                "google:code:",
                Some("missing email"),
            ),
        ] {
            let mock = mock_google(Some((path, status, body))).await;
            let error = provider_for_test(&mock.base)
                .exchange_code(code, REDIRECT)
                .await
                .unwrap_err();
            assert!(error.starts_with(prefix), "{path} {status}: {error}");
            if let Some(detail) = detail {
                assert!(error.contains(detail), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn resolve_uses_google_endpoint_overrides_from_config_json() {
        let mock = mock_google(None).await;
        let base = &mock.base;
        let crypto =
            omt_common::crypto::CryptoService::for_tests("test-crypto-secret-for-oauth-config");
        let now = chrono::Utc::now();
        let provider = omt_common::models::OAuthProvider {
            display_name: "Google".to_string(),
            app_id: "google-client".to_string(),
            app_secret_encrypted: crypto.encrypt("google-secret").expect("encrypt secret"),
            config_json: format!(
                r#"{{"token_url":"{base}/token","userinfo_url":"{base}/userinfo"}}"#
            ),
            ..omts_storage::test_support::provider(
                "google-main",
                "google",
                "https://app.example.com/oauth-callback/google-main",
                now,
            )
        };

        let provider_impl = resolve(&provider, &crypto).expect("resolve google provider");
        let user = provider_impl
            .exchange_code("the-code", &provider.redirect_uri)
            .await
            .expect("mock google exchange via config overrides should succeed");
        assert_eq!(user.external_user_id, "sub-1");
        // config_json overrides (runtime path) hit the mock: both endpoints.
        assert_eq!(mock.requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn google_config_defaults_on_empty() {
        let config = parse_google_config("").expect("empty google config should parse");
        assert!(!config.auto_create_user);
        assert_eq!(config.allowed_domains, None);
        assert_eq!(config.endpoints, None);
    }

    #[test]
    fn google_config_accepts_auto_create_and_domains() {
        let config = parse_google_config(
            r#"{"auto_create_user":true,"allowed_domains":["Example.COM",".corp.test"]}"#,
        )
        .expect("google config should parse");

        assert!(config.auto_create_user);
        assert_eq!(
            config.allowed_domains,
            Some(vec!["example.com".to_string(), "corp.test".to_string()])
        );
    }

    #[test]
    fn google_config_rejects_partial_endpoint_overrides() {
        let err = parse_google_config(r#"{"token_url":"http://127.0.0.1:1/token"}"#)
            .expect_err("half an override pair must be rejected");
        assert!(
            err.to_string()
                .contains("Google endpoint overrides must set token_url and userinfo_url together"),
            "{err}"
        );
    }

    #[test]
    fn google_config_rejects_bad_endpoint_scheme() {
        let err = parse_google_config(
            r#"{"token_url":"ftp://127.0.0.1:1/token","userinfo_url":"http://127.0.0.1:1/u"}"#,
        )
        .expect_err("non-http(s) endpoint overrides must be rejected");
        assert!(err.to_string().contains("invalid endpoint URL"), "{err}");
    }

    #[test]
    fn google_config_rejects_non_domain_allowlist_entries() {
        let err = parse_google_config(r#"{"allowed_domains":["evil.com/x"]}"#)
            .expect_err("path-carrying domain entries must be rejected");
        assert!(err.to_string().contains("not a bare domain"), "{err}");

        let err = parse_google_config(r#"{"allowed_domains":["user@evil.com"]}"#)
            .expect_err("email-shaped domain entries must be rejected");
        assert!(err.to_string().contains("not a bare domain"), "{err}");

        // An explicit empty array must never decay into allow-all (review
        // P2-4): deny-by-typo is a configuration mistake, reject the save.
        let err = parse_google_config(r#"{"allowed_domains":[]}"#)
            .expect_err("empty allowed_domains must be rejected");
        assert!(
            err.to_string().contains("must not be empty"),
            "empty array must surface as an allowed_domains error: {err}"
        );

        // Whitespace / consecutive-dot entries are not bare hostnames.
        let err = parse_google_config(r#"{"allowed_domains":["corp..test"]}"#)
            .expect_err("consecutive dots must be rejected");
        assert!(err.to_string().contains("not a bare domain"), "{err}");
    }

    #[test]
    fn google_config_rejects_malformed_json() {
        let err = parse_google_config(r#"{"auto_create_user":"#)
            .expect_err("malformed google config must be rejected");
        assert!(
            err.to_string().contains("invalid provider config JSON"),
            "{err}"
        );
    }

    fn google_provider(config_json: &str) -> omt_common::models::OAuthProvider {
        let now = chrono::Utc::now();
        omt_common::models::OAuthProvider {
            display_name: "Google".to_string(),
            app_id: "google-client".to_string(),
            app_secret_encrypted: "unused".to_string(),
            config_json: config_json.to_string(),
            ..omts_storage::test_support::provider(
                "google-main",
                "google",
                "https://app.example.com/oauth-callback/google-main",
                now,
            )
        }
    }

    fn google_remote_user(email: Option<&str>) -> OAuthUser {
        OAuthUser {
            external_user_id: "sub-1".to_string(),
            external_username: email.unwrap_or_default().to_string(),
            display_name: None,
            org_email: email.map(str::to_string),
        }
    }

    #[test]
    fn oauth_user_allowed_google_domains() {
        let provider = google_provider(r#"{"allowed_domains":["corp.test"]}"#);

        assert!(
            oauth_user_allowed(&provider, &google_remote_user(Some("alice@Corp.Test")))
                .expect("valid config"),
            "domain match is case-insensitive"
        );
        assert!(
            !oauth_user_allowed(&provider, &google_remote_user(Some("alice@gmail.com")))
                .expect("valid config"),
            "non-matching domain must be rejected"
        );
        assert!(
            !oauth_user_allowed(
                &provider,
                &google_remote_user(Some("spoofed@evil.com@corp.test"))
            )
            .expect("valid config"),
            "an email whose @-suffix is not the domain must be rejected"
        );
    }

    #[test]
    fn oauth_user_allowed_google_without_domains_is_allow_all() {
        let provider = google_provider(r#"{"auto_create_user":true}"#);
        assert!(
            oauth_user_allowed(&provider, &google_remote_user(Some("anyone@gmail.com")))
                .expect("valid config")
        );

        let provider = google_provider("");
        assert!(
            oauth_user_allowed(&provider, &google_remote_user(Some("anyone@gmail.com")))
                .expect("valid config")
        );
    }

    #[test]
    fn oauth_user_allowed_google_identity_without_email_is_denied_when_domains_set() {
        let provider = google_provider(r#"{"allowed_domains":["corp.test"]}"#);
        let user = OAuthUser {
            external_user_id: "sub-1".to_string(),
            external_username: "sub-1".to_string(),
            display_name: None,
            org_email: None,
        };
        assert!(
            !oauth_user_allowed(&provider, &user).expect("valid config"),
            "no email means no domain to match"
        );
    }

    #[test]
    fn oauth_user_allowed_google_invalid_config_rejects_login() {
        let provider = google_provider(r#"{"allowed_domains":"corp.test"}"#);
        let err = oauth_user_allowed(&provider, &google_remote_user(Some("alice@corp.test")))
            .expect_err("non-array allowed_domains must fail closed");
        assert!(
            err.to_string().contains("invalid provider config JSON"),
            "{err}"
        );
    }
}

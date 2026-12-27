//! Shared omt-agent mechanisms for omtn-desktop and omtn-android
//! (`docs/contracts/agent-harness.md` §5.1 secrets + http_fetch, §5.2 fs,
//! §5.3 mcp). Included from each crate's `agent.rs` via `#[path]` (same
//! pattern as `crates/omtn-confirm.rs` and `crates/ws_proxy_driver.rs`).
//!
//! This file is the MECHANISM layer only (omtn = mechanism, omta = policy):
//! the secret store shape, the origin pin, the scheme→header mapping, fetch
//! validation, and the HTTP driver with the ws_proxy discipline — every
//! accepted `agent_http_fetch` produces exactly one terminal event
//! (`:done` or `:error`), bounded in time, so the omta side can never wedge
//! waiting for a response that never arrives.
//!
//! Security boundary (adversarial review, §5.1): without the origin pin,
//! `agent_http_fetch` is a "spend the key anywhere" primitive. A secret can
//! only be spent on origins the user confirmed at store time, redirects are
//! never followed (a cross-origin redirect with credentials attached is an
//! exfiltration channel), and TLS verification is mandatory in release.

use base64::Engine as _;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

// ---------- limits (all enforced before any network I/O) ----------

/// Secret names become store keys and confirm-view fields.
pub const MAX_SECRET_NAME_LEN: usize = 128;
/// A provider key or API token never needs more; 8 KiB also bounds the
/// confirm payload and the stored file.
pub const MAX_SECRET_VALUE_BYTES: usize = 8 * 1024;
/// Origins shown (and approved) in one confirmation.
pub const MAX_ALLOWED_ORIGINS: usize = 16;
/// Per-request concurrency cap (spam guard, mirrors ws_proxy's bounded map).
pub const MAX_INFLIGHT_HTTP: usize = 8;
/// Request-body ceiling (multimodal LLM requests carry base64 images + long
/// transcripts; 2 MiB was too small and blocked vision sessions).
#[cfg(not(test))]
pub const MAX_REQUEST_BODY_BYTES: usize = 32 * 1024 * 1024;
#[cfg(test)]
pub const MAX_REQUEST_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Header count / per-value / total budgets from the renderer.
pub const MAX_HEADER_COUNT: usize = 32;
pub const MAX_HEADER_NAME_LEN: usize = 128;
pub const MAX_HEADER_VALUE_BYTES: usize = 8 * 1024;
pub const MAX_HEADER_TOTAL_BYTES: usize = 32 * 1024;
/// Response headers carried on the `:done` event.
pub const MAX_DONE_HEADERS: usize = 64;
/// Maximum bytes per `:chunk` event payload (before base64).
pub const CHUNK_EVENT_BYTES: usize = 64 * 1024;
/// Whole-response ceiling; exceeding it terminates the fetch with :error.
#[cfg(not(test))]
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// Shrunk in tests so the response-cap regression runs without megabyte
/// fixtures.
#[cfg(test)]
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024;

/// Upper bound for the outbound connect (TCP + TLS + request write),
/// matching the ws_proxy connect guard.
#[cfg(not(test))]
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum time the response stream may stay silent before the fetch is
/// terminated — the SSE counterpart of ws_proxy's half-open read guard
/// (§3.2: 流空闲超时 120s 看门狗).
#[cfg(not(test))]
pub const HTTP_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(test)]
pub const HTTP_READ_IDLE_TIMEOUT: Duration = Duration::from_millis(300);

/// Upper bound for receiving the response HEADERS. The connect timeout only
/// covers TCP+TLS; a server that completes the handshake and then never
/// answers would otherwise park the inflight slot forever (the JS-side 300s
/// deadline exits the page task but cannot release the native slot).
#[cfg(not(test))]
pub const HTTP_HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(all(test, not(windows)))]
pub const HTTP_HEADERS_TIMEOUT: Duration = Duration::from_millis(300);
// Winsock retries a refused loopback connection before reporting the error.
#[cfg(all(test, windows))]
pub const HTTP_HEADERS_TIMEOUT: Duration = Duration::from_secs(3);

/// Methods the mechanism accepts. CONNECT/TRACE and friends have no agent
/// use case and stay out.
const ALLOWED_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// Headers the HTTP layer owns; renderer-supplied values are rejected so
/// reqwest's framing (and the origin pin) cannot be second-guessed.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "te",
    "trailer",
    "upgrade",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "expect",
];

// ---------- secret store ----------

/// One stored agent secret. `value` is never returned to the renderer —
/// there is no get command; it is only spent via `agent_http_fetch`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentSecret {
    pub value: String,
    #[serde(rename = "allowedOrigins")]
    pub allowed_origins: Vec<String>,
}

/// The whole secret store (desktop: `agent-secrets.json`; android: one
/// EncryptedSharedPreferences blob). Names map keys; BTreeMap keeps
/// `names()` output stable for the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecretStore {
    #[serde(default)]
    secrets: BTreeMap<String, AgentSecret>,
}

impl SecretStore {
    pub fn set(&mut self, name: &str, secret: AgentSecret) {
        self.secrets.insert(name.to_string(), secret);
    }

    pub fn remove(&mut self, name: &str) -> Option<AgentSecret> {
        self.secrets.remove(name)
    }

    pub fn get(&self, name: &str) -> Option<&AgentSecret> {
        self.secrets.get(name)
    }

    /// Names only — the list command must never be able to leak values.
    pub fn names(&self) -> Vec<String> {
        self.secrets.keys().cloned().collect()
    }

    /// Report whether `name` is stored and allowed for `raw_origin` without exposing values or other origins.
    pub fn origin_status(&self, name: &str, raw_origin: &str) -> Result<&'static str, String> {
        let origin = normalize_origin(raw_origin)?;
        if !valid_secret_name(name) {
            return Ok("absent");
        }
        match self.secrets.get(name) {
            None => Ok("absent"),
            Some(secret) => {
                if secret.allowed_origins.iter().any(|allowed| allowed == &origin) {
                    Ok("allowed")
                } else {
                    Ok("origin_mismatch")
                }
            }
        }
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| e.to_string())
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("invalid agent secret store: {e}"))
    }
}

/// Validated output of `agent_secret_set` — the name plus the normalized
/// record the confirm view describes and the apply path persists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSecretSet {
    pub name: String,
    pub value: String,
    pub allowed_origins: Vec<String>,
}

/// Validate a set request before any confirmation is prepared. Rejects
/// empty names/values, oversized values, and non-origin origin strings.
pub fn validate_secret_set(
    name: &str,
    value: &str,
    allowed_origins: &[String],
) -> Result<ValidatedSecretSet, String> {
    if !valid_secret_name(name) {
        return Err(format!(
            "invalid agent secret name (max {MAX_SECRET_NAME_LEN} chars of a-z A-Z 0-9 - _): {name:?}"
        ));
    }
    if value.is_empty() {
        return Err("agent secret value must not be empty".to_string());
    }
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(format!(
            "agent secret value too large (max {MAX_SECRET_VALUE_BYTES} bytes)"
        ));
    }
    if allowed_origins.is_empty() {
        return Err("agent secret needs at least one allowed origin".to_string());
    }
    if allowed_origins.len() > MAX_ALLOWED_ORIGINS {
        return Err(format!(
            "too many allowed origins (max {MAX_ALLOWED_ORIGINS} per secret)"
        ));
    }
    let mut normalized = Vec::with_capacity(allowed_origins.len());
    for raw in allowed_origins {
        let origin = normalize_origin(raw)?;
        if !normalized.contains(&origin) {
            normalized.push(origin);
        }
    }
    Ok(ValidatedSecretSet {
        name: name.to_string(),
        value: value.to_string(),
        allowed_origins: normalized,
    })
}

/// Stable fingerprint of a secret's spendable content (value + origins).
/// `ConfirmStore::prepare` compares it as existing/incoming, so an identical
/// re-set applies without a second confirmation while any change asks again.
pub fn secret_descriptor(value: &str, allowed_origins: &[String]) -> String {
    use sha2::Digest;
    let digest: [u8; 32] =
        sha2::Sha256::digest(format!("{value}\u{1}{}", allowed_origins.join("\u{1}")).as_bytes())
            .into();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- origins ----------

/// Normalize a user-supplied origin to `scheme://host[:port]` (default port
/// dropped, path/query/fragment discarded). Both http and https are accepted
/// at the mechanism level — a cleartext origin is the user's explicit choice,
/// made visible in the confirm view (omta's policy layer keeps its own
/// https-only rule for the `http_request` tool).
pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(format!("invalid allowed origin: {raw:?}"));
    }
    let url: url::Url = trimmed
        .parse()
        .map_err(|e| format!("invalid allowed origin {raw:?}: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "allowed origin must use http:// or https:// (got {raw:?})"
        ));
    }
    if url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(format!("allowed origin must include a host: {raw:?}"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "allowed origin must not contain credentials: {raw:?}"
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// Origin (scheme://host[:port], default port dropped) of a request URL —
/// the comparison basis for the pin.
pub fn url_origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// True when `request_url`'s origin is pinned by the secret. This is the
/// hard exfiltration boundary from the §5.1 adversarial review.
pub fn origin_allowed(request_url: &url::Url, secret: &AgentSecret) -> bool {
    let origin = url_origin(request_url);
    secret
        .allowed_origins
        .iter()
        .any(|allowed| allowed == &origin)
}

// ---------- secret scheme → header ----------

/// Map `secret_scheme` to the header the native side attaches. `'bearer'`
/// and `'x-api-key'` cover the LLM providers; anything else is used as a
/// literal header name (validated) so future mechanisms are not blocked.
/// The renderer never supplies the header value — only the stored secret.
pub fn secret_header(scheme: &str, value: &str) -> Result<(String, String), String> {
    match scheme {
        "bearer" => Ok(("authorization".to_string(), format!("Bearer {value}"))),
        "x-api-key" => Ok(("x-api-key".to_string(), value.to_string())),
        custom => {
            if !valid_header_name(custom) {
                return Err(format!("invalid secret_scheme header name: {custom:?}"));
            }
            if FORBIDDEN_HEADERS.contains(&custom.to_ascii_lowercase().as_str()) {
                return Err(format!("secret_scheme header name not allowed: {custom}"));
            }
            Ok((custom.to_string(), value.to_string()))
        }
    }
}

// ---------- fetch request ----------

/// Deserialized `agent_http_fetch` argument (camelCase keys from JS).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct HttpFetchReq {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub url: String,
    pub method: String,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    #[serde(rename = "bodyB64", default)]
    pub body_b64: Option<String>,
    #[serde(rename = "secretName", default)]
    pub secret_name: Option<String>,
    #[serde(rename = "secretScheme", default)]
    pub secret_scheme: Option<String>,
    #[serde(rename = "headersOnly", default)]
    pub headers_only: bool,
}

/// A fully validated fetch, ready for the driver. `secret_header` is the
/// native-attached (name, value) pair; the renderer's own headers never
/// contain it.
#[derive(Debug, Clone)]
pub struct ValidatedFetch {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub secret_header: Option<(String, String)>,
    pub headers_only: bool,
}

// ---------- fetch lifecycle / cancellation ----------

/// Result of trying to cancel a request. `AlreadyCancelled` and `NotFound`
/// are intentionally non-errors for the command layer, so abort/deadline
/// cleanup can be safely retried after the driver has already finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpCancelResult {
    Cancelled,
    AlreadyCancelled,
    NotFound,
    WrongOwner,
    InvalidRequestId,
}

struct HttpRequestEntry {
    owner: String,
    cancel: Option<oneshot::Sender<()>>,
    cancelled: bool,
}

/// In-flight request table shared by the desktop and mobile command layers.
fn scoped_request_key(scope: &str, request_id: &str) -> String {
    if scope.is_empty() {
        request_id.to_string()
    } else {
        format!("{scope}\u{0}{request_id}")
    }
}

/// The owner is the native webview label, so a request id alone is never
/// enough to cancel another window's request. Entries stay until the driver
/// emits its one terminal event and the command task calls `release`.
#[derive(Default)]
pub struct HttpRequestTable {
    entries: Mutex<HashMap<String, HttpRequestEntry>>,
}

impl HttpRequestTable {
    /// Reserve a renderer id inside a native scope (issue #18: the profile).
    /// Renderer ids are page-chosen, so without a scope two profiles picking
    /// the same id would collide (availability) and could observe each
    /// other's in-flight status. The scope is validated separately and never
    /// part of the renderer-visible id.
    pub fn reserve_scoped(
        &self,
        scope: &str,
        request_id: &str,
        owner: &str,
    ) -> Result<oneshot::Receiver<()>, String> {
        self.reserve_key(&scoped_request_key(scope, request_id), request_id, owner)
    }

    /// Reserve an id before asynchronous secret lookup and URL validation.
    /// Keeping the cancellation receiver from this point closes the window
    /// in which a renderer abort could otherwise be lost.
    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub fn reserve(&self, request_id: &str, owner: &str) -> Result<oneshot::Receiver<()>, String> {
        self.reserve_key(request_id, request_id, owner)
    }

    fn reserve_key(
        &self,
        key: &str,
        request_id: &str,
        owner: &str,
    ) -> Result<oneshot::Receiver<()>, String> {
        if !valid_key(request_id, MAX_SECRET_NAME_LEN) {
            return Err(format!(
                "invalid request id (max {MAX_SECRET_NAME_LEN} chars of a-z A-Z 0-9 - _): {request_id:?}"
            ));
        }
        if owner.is_empty() {
            return Err("request owner must not be empty".to_string());
        }
        let mut entries = self.entries.lock().unwrap();
        if entries.contains_key(key) {
            return Err(format!("request id already in flight: {request_id}"));
        }
        if entries.len() >= MAX_INFLIGHT_HTTP {
            return Err("too many concurrent agent http requests".to_string());
        }
        let (cancel, receiver) = oneshot::channel();
        entries.insert(
            key.to_string(),
            HttpRequestEntry {
                owner: owner.to_string(),
                cancel: Some(cancel),
                cancelled: false,
            },
        );
        Ok(receiver)
    }

    /// Cancel every request owned by `owner` (a destroyed window). Entries
    /// stay until the driver emits its terminal event and releases them.
    pub fn cancel_owner(&self, owner: &str) -> usize {
        let mut entries = self.entries.lock().unwrap();
        let mut cancelled = 0;
        for entry in entries.values_mut() {
            if entry.owner == owner && !entry.cancelled {
                entry.cancelled = true;
                if let Some(cancel) = entry.cancel.take() {
                    let _ = cancel.send(());
                }
                cancelled += 1;
            }
        }
        cancelled
    }

    /// Signal cancellation exactly once. The entry remains until the driver
    /// has emitted its terminal `:error` event and releases the slot.
    pub fn cancel_scoped(&self, scope: &str, request_id: &str, owner: &str) -> HttpCancelResult {
        self.cancel_key(&scoped_request_key(scope, request_id), request_id, owner)
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub fn cancel(&self, request_id: &str, owner: &str) -> HttpCancelResult {
        self.cancel_key(request_id, request_id, owner)
    }

    fn cancel_key(&self, key: &str, request_id: &str, owner: &str) -> HttpCancelResult {
        if !valid_key(request_id, MAX_SECRET_NAME_LEN) {
            return HttpCancelResult::InvalidRequestId;
        }
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(key) else {
            return HttpCancelResult::NotFound;
        };
        if entry.owner != owner {
            return HttpCancelResult::WrongOwner;
        }
        if entry.cancelled {
            return HttpCancelResult::AlreadyCancelled;
        }
        entry.cancelled = true;
        if let Some(cancel) = entry.cancel.take() {
            let _ = cancel.send(());
        }
        HttpCancelResult::Cancelled
    }

    /// Release a completed request only when the caller still owns the
    /// matching entry. The command task releases exactly once; an id cannot
    /// be reserved again while its previous driver is still active.
    pub fn release_scoped(&self, scope: &str, request_id: &str, owner: &str) -> bool {
        self.release_key(&scoped_request_key(scope, request_id), owner)
    }

    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub fn release(&self, request_id: &str, owner: &str) -> bool {
        self.release_key(request_id, owner)
    }

    fn release_key(&self, key: &str, owner: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if entries.get(key).is_some_and(|entry| entry.owner == owner) {
            entries.remove(key);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

/// Validate a fetch request. With `secret = Some((record, scheme))` the
/// origin pin and the scheme header are enforced here; `None` is supported
/// so the mechanism stays generic, but both shells' commands require a
/// secret before calling this (P1a policy — see their module docs).
pub fn validate_fetch(
    req: HttpFetchReq,
    secret: Option<(&AgentSecret, &str)>,
) -> Result<ValidatedFetch, String> {
    if !valid_key(&req.request_id, MAX_SECRET_NAME_LEN) {
        return Err(format!(
            "invalid request id (max {MAX_SECRET_NAME_LEN} chars of a-z A-Z 0-9 - _): {:?}",
            req.request_id
        ));
    }
    let method = req.method.trim().to_ascii_uppercase();
    if !ALLOWED_METHODS.contains(&method.as_str()) {
        return Err(format!("http method not allowed: {}", req.method));
    }
    let url: url::Url = req
        .url
        .parse()
        .map_err(|e| format!("invalid fetch url: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("agent_http_fetch only accepts http:// or https:// URLs".to_string());
    }
    if url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err("fetch url must include a host".to_string());
    }

    let mut headers = Vec::with_capacity(req.headers.len());
    if req.headers.len() > MAX_HEADER_COUNT {
        return Err(format!("too many headers (max {MAX_HEADER_COUNT})"));
    }
    let mut total_header_bytes = 0usize;
    for (name, value) in &req.headers {
        if !valid_header_name(name) {
            return Err(format!("invalid header name: {name:?}"));
        }
        if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("header not allowed: {name}"));
        }
        if value.len() > MAX_HEADER_VALUE_BYTES {
            return Err(format!("header value too large: {name}"));
        }
        total_header_bytes += name.len() + value.len();
        if total_header_bytes > MAX_HEADER_TOTAL_BYTES {
            return Err("combined header size too large".to_string());
        }
        headers.push((name.clone(), value.clone()));
    }

    let body = match &req.body_b64 {
        Some(b64) => {
            let bytes = b64_decode(b64)?;
            if bytes.len() > MAX_REQUEST_BODY_BYTES {
                return Err(format!(
                    "request body too large (max {MAX_REQUEST_BODY_BYTES} bytes)"
                ));
            }
            Some(bytes)
        }
        None => None,
    };

    let secret_header = match secret {
        Some((record, scheme)) => {
            // ★ The pin: a secret may only be spent on its confirmed origins.
            if !origin_allowed(&url, record) {
                return Err(format!(
                    "url origin {} is not in the secret's allowed origins",
                    url_origin(&url)
                ));
            }
            let (name, value) = secret_header(scheme, &record.value)?;
            if headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                return Err(format!(
                    "header {name} conflicts with the secret-attached header"
                ));
            }
            Some((name, value))
        }
        None => None,
    };

    Ok(ValidatedFetch {
        request_id: req.request_id,
        url: req.url,
        method,
        headers,
        body,
        secret_header,
        headers_only: req.headers_only,
    })
}

// ---------- event surface ----------

/// Lifecycle events the driver emits. `tauri::AppHandle` implements this by
/// emitting `agent-http:<request_id>:chunk|done|error` to the webview;
/// tests implement it with a collector (same shape as ws_proxy_driver).
pub trait HttpFetchEvents: Send + Sync {
    fn chunk(&self, request_id: &str, data_b64: &str);
    fn done(&self, request_id: &str, status: u16, headers: Vec<(String, String)>);
    fn error(&self, request_id: &str, message: &str);
}

#[derive(serde::Serialize, Clone)]
struct ChunkEvent {
    #[serde(rename = "dataB64")]
    data_b64: String,
}

#[derive(serde::Serialize, Clone)]
struct HeaderPair {
    name: String,
    value: String,
}

#[derive(serde::Serialize, Clone)]
struct DoneEvent {
    status: u16,
    headers: Vec<HeaderPair>,
}

#[derive(serde::Serialize, Clone)]
struct ErrorEvent {
    message: String,
}

impl HttpFetchEvents for tauri::AppHandle {
    fn chunk(&self, request_id: &str, data_b64: &str) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("agent-http:{request_id}:chunk"),
            ChunkEvent {
                data_b64: data_b64.to_string(),
            },
        );
    }

    fn done(&self, request_id: &str, status: u16, headers: Vec<(String, String)>) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("agent-http:{request_id}:done"),
            DoneEvent {
                status,
                headers: headers
                    .into_iter()
                    .map(|(name, value)| HeaderPair { name, value })
                    .collect(),
            },
        );
    }

    fn error(&self, request_id: &str, message: &str) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("agent-http:{request_id}:error"),
            ErrorEvent {
                message: message.to_string(),
            },
        );
    }
}

// ---------- driver ----------

/// Build the driver's client. Redirects are NEVER followed (a cross-origin
/// redirect carrying the secret is an exfiltration channel — the JS side
/// re-issues against its own origin checks). TLS verification is mandatory
/// in release; debug builds honor the same DANGER_ACCEPT_INVALID_CERTS
/// escape hatch as the mobile ws_proxy so self-signed test environments
/// stay usable (never in release).
pub fn http_fetch_client(
    egress: &omta_updater::http::EgressProxy,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_CONNECT_TIMEOUT);
    builder = omta_updater::http::apply_egress_async(builder, egress)
        .map_err(|e| format!("http client build failed: {e}"))?;
    #[cfg(debug_assertions)]
    if std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok() {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder
        .build()
        .map_err(|e| format!("http client build failed: {e}"))
}

/// Drive one accepted fetch to its terminal event. Exactly one `done` XOR
/// `error` is emitted per call — every exit path inside `run_fetch` funnels
/// into the single Ok/Err return, mirroring ws_proxy's exactly-one-close
/// discipline.
#[allow(dead_code)]
pub async fn drive_http_fetch(
    events: &dyn HttpFetchEvents,
    spec: ValidatedFetch,
    egress: omta_updater::http::EgressProxy,
) {
    drive_http_fetch_inner(events, spec, None, &egress).await;
}

/// Cancellable variant used by the shell command layers. Dropping
/// `run_fetch` on cancellation drops reqwest's response stream and releases
/// the native connection; the command task then releases the table slot.
/// `egress` is the SHELL's proxy decision (#3 §4: mechanism here, policy at
/// the boundary) — the fetch must not become the one leg that silently
/// bypasses the configured egress.
pub async fn drive_http_fetch_with_cancel(
    events: &dyn HttpFetchEvents,
    spec: ValidatedFetch,
    mut cancel: oneshot::Receiver<()>,
    egress: omta_updater::http::EgressProxy,
) {
    drive_http_fetch_inner(events, spec, Some(&mut cancel), &egress).await;
}

async fn drive_http_fetch_inner(
    events: &dyn HttpFetchEvents,
    spec: ValidatedFetch,
    cancel: Option<&mut oneshot::Receiver<()>>,
    egress: &omta_updater::http::EgressProxy,
) {
    let result = match cancel {
        Some(cancel) => tokio::select! {
            biased;
            _ = cancel => Err("request cancelled".to_string()),
            result = run_fetch(events, &spec, egress) => result,
        },
        None => run_fetch(events, &spec, egress).await,
    };
    match result {
        Ok((status, headers)) => events.done(&spec.request_id, status, headers),
        Err(message) => {
            tracing::warn!(
                request_id = %spec.request_id,
                "agent_http_fetch failed: {message}"
            );
            events.error(&spec.request_id, &message);
        }
    }
}

async fn run_fetch(
    events: &dyn HttpFetchEvents,
    spec: &ValidatedFetch,
    egress: &omta_updater::http::EgressProxy,
) -> Result<(u16, Vec<(String, String)>), String> {
    use futures_util::StreamExt;
    let client = http_fetch_client(egress)?;
    let method = reqwest::Method::from_bytes(spec.method.as_bytes())
        .map_err(|e| format!("invalid method: {e}"))?;
    let mut request = client.request(method, &spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name, value);
    }
    if let Some((name, value)) = &spec.secret_header {
        request = request.header(name, value);
    }
    if let Some(body) = &spec.body {
        request = request.body(body.clone());
    }
    let response = match tokio::time::timeout(HTTP_HEADERS_TIMEOUT, request.send()).await {
        Ok(result) => result.map_err(|e| format!("request failed: {e}"))?,
        Err(_elapsed) => {
            return Err(format!(
                "response headers timeout after {HTTP_HEADERS_TIMEOUT:?} (connection answered nothing)"
            ));
        }
    };
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .take(MAX_DONE_HEADERS)
        .collect();

    if spec.headers_only {
        drop(response);
        return Ok((status, headers));
    }

    let mut stream = response.bytes_stream();
    let mut total = 0usize;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let item = match tokio::time::timeout(HTTP_READ_IDLE_TIMEOUT, stream.next()).await {
            Ok(item) => item,
            Err(_elapsed) => {
                return Err(format!(
                    "read idle timeout after {HTTP_READ_IDLE_TIMEOUT:?} (stream silent)"
                ));
            }
        };
        let bytes = match item {
            Some(Ok(bytes)) => bytes,
            None => break,
            Some(Err(e)) => return Err(format!("body read failed: {e}")),
        };
        total += bytes.len();
        if total > MAX_RESPONSE_BYTES {
            return Err(format!("response exceeded {MAX_RESPONSE_BYTES} bytes"));
        }
        pending.extend_from_slice(&bytes);
        while pending.len() >= CHUNK_EVENT_BYTES {
            let chunk: Vec<u8> = pending.drain(..CHUNK_EVENT_BYTES).collect();
            events.chunk(&spec.request_id, &b64_encode(&chunk));
        }
    }
    if !pending.is_empty() {
        events.chunk(&spec.request_id, &b64_encode(&pending));
    }
    Ok((status, headers))
}

// ---------- §5.2 fs limits (all enforced before / during any file I/O) ----------

/// Grants per store — a workspace setup needs a handful, not a forest.
// Desktop-only cap (mobile ships exactly one built-in grant); kept ungated
// so the shared tests and the desktop apply path share one constant.
#[allow(dead_code)]
pub const MAX_FS_GRANTS: usize = 32;
/// Grant root path budget (store file + confirm view).
pub const MAX_FS_PATH_BYTES: usize = 4096;
/// rel_path budget; long enough for nested workspace entries.
pub const MAX_REL_PATH_BYTES: usize = 1024;
/// Per-read ceiling (§5.2: read/write 上限). Files larger than the effective
/// max_bytes are refused, never silently truncated.
pub const MAX_FS_READ_BYTES: u64 = 1024 * 1024;
/// Per-write payload ceiling (after base64 decode).
pub const MAX_FS_WRITE_BYTES: usize = 4 * 1024 * 1024;
/// Listing ceiling per `agent_fs_list` call.
pub const MAX_FS_LIST_ENTRIES: usize = 4096;
/// Default glob result count.
pub const DEFAULT_FS_GLOB_LIMIT: usize = 1000;
/// Glob result ceiling (explicit limit is clamped-checked against this).
pub const MAX_FS_GLOB_LIMIT: usize = 10_000;
/// Safety stop for glob walks over huge trees (results stay ≤ limit; the
/// walk gives up rather than chewing through an unbounded directory tree).
pub const MAX_FS_GLOB_VISITED: usize = 200_000;
/// Glob recursion depth cap (real directories only — symlinked directories
/// are never descended into, so cycles are impossible by construction).
pub const MAX_FS_GLOB_DEPTH: usize = 256;

// ---------- §5.2 fs grant store ----------

/// What the agent may do inside a granted root. Serializes as
/// `"read"` / `"read_write"` (contract §5.2 wire shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsGrantMode {
    Read,
    ReadWrite,
}

impl FsGrantMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "read" => Ok(FsGrantMode::Read),
            "read_write" => Ok(FsGrantMode::ReadWrite),
            other => Err(format!(
                "invalid agent fs grant mode {other:?} (expected \"read\" or \"read_write\")"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FsGrantMode::Read => "read",
            FsGrantMode::ReadWrite => "read_write",
        }
    }
}

/// One granted root: the CANONICAL directory path (resolved at grant time so
/// the stored path is symlink-free and stable) plus the mode.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FsGrant {
    pub path: String,
    pub mode: FsGrantMode,
}

/// The grant store (desktop: `agent-fs-grants.json`; android: one
/// EncryptedSharedPreferences blob). Keyed by root_id, BTreeMap keeps
/// `infos()` stable for the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FsGrantStore {
    #[serde(default)]
    grants: std::collections::BTreeMap<String, FsGrant>,
}

/// Listing entry for `agent_fs_grant_list` (snake_case keys = contract shape).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FsGrantInfo {
    pub root_id: String,
    pub path: String,
    pub mode: FsGrantMode,
}

impl FsGrantStore {
    pub fn set(&mut self, root_id: &str, grant: FsGrant) {
        self.grants.insert(root_id.to_string(), grant);
    }

    // remove/len/info are the desktop grant-management surface (§5.2):
    // mobile ships only the built-in workspace grant and never removes or
    // caps entries. Kept ungated so the shared tests cover them.
    #[allow(dead_code)]
    pub fn remove(&mut self, root_id: &str) -> Option<FsGrant> {
        self.grants.remove(root_id)
    }

    pub fn get(&self, root_id: &str) -> Option<&FsGrant> {
        self.grants.get(root_id)
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.grants.len()
    }

    #[allow(dead_code)]
    pub fn info(&self, root_id: &str) -> Option<FsGrantInfo> {
        self.grants.get(root_id).map(|grant| FsGrantInfo {
            root_id: root_id.to_string(),
            path: grant.path.clone(),
            mode: grant.mode,
        })
    }

    pub fn infos(&self) -> Vec<FsGrantInfo> {
        self.grants
            .iter()
            .map(|(root_id, grant)| FsGrantInfo {
                root_id: root_id.clone(),
                path: grant.path.clone(),
                mode: grant.mode,
            })
            .collect()
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| e.to_string())
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("invalid agent fs grant store: {e}"))
    }
}

/// Stable short id for a granted root: first 8 hex of the sha256 over the
/// canonical path. Ids are opaque handles — the path never travels on the
/// per-operation wire.
pub fn fs_root_id(canonical: &std::path::Path) -> String {
    sha256_hex(canonical.to_string_lossy().as_bytes())[..8].to_string()
}

/// True for id strings this module could have minted (8 lowercase hex).
pub fn valid_fs_root_id(root_id: &str) -> bool {
    root_id.len() == 8
        && root_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validated output of `agent_fs_grant_add` — the canonical directory the
/// confirm view shows and the apply path persists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFsGrant {
    pub root_id: String,
    pub path: String,
    pub mode: FsGrantMode,
}

/// Validate a grant before any confirmation is prepared: the path must
/// resolve to an EXISTING directory (canonicalized here, so symlinks in the
/// user-supplied path are resolved once, up front, and the stored grant is
/// the real location).
pub fn validate_fs_grant_add(raw_path: &str, mode: &str) -> Result<ValidatedFsGrant, String> {
    let mode = FsGrantMode::parse(mode)?;
    if raw_path.is_empty() || raw_path.len() > MAX_FS_PATH_BYTES || raw_path.contains('\0') {
        return Err(format!(
            "invalid agent fs grant path (max {MAX_FS_PATH_BYTES} bytes): {raw_path:?}"
        ));
    }
    let canonical = std::fs::canonicalize(raw_path)
        .map_err(|e| format!("agent fs grant path cannot be resolved: {e}"))?;
    if !canonical.is_dir() {
        return Err(format!(
            "agent fs grant path is not a directory: {}",
            canonical.display()
        ));
    }
    let path = canonical
        .to_str()
        .ok_or_else(|| "agent fs grant path is not valid UTF-8".to_string())?
        .to_string();
    Ok(ValidatedFsGrant {
        root_id: fs_root_id(&canonical),
        path,
        mode,
    })
}

/// Stable fingerprint of a grant (path + mode) for the confirm store: an
/// identical re-grant applies without a second confirmation, any change
/// (including a mode flip) asks again.
// Desktop-only (mobile grants never go through a confirmation); kept ungated
// so the shared tests cover it.
#[allow(dead_code)]
pub fn fs_grant_descriptor(path: &str, mode: FsGrantMode) -> String {
    sha256_hex(format!("{path}\u{1}{}", mode.as_str()).as_bytes())
}

// ---------- §5.2 fs operations ----------
//
// Every path operation is join(root, rel) → resolve → containment check
// (`starts_with(canonical_root)`, the omtn_shell.rs `canonical_file_in`
// precedent): rel_path is lexically validated (no absolute, no `.`/`..`,
// no NUL), and symlinks that resolve outside the root are refused because
// resolution happens BEFORE the containment check. All functions are
// blocking std::fs — command layers must call them under spawn_blocking.

/// rel_path shape: empty (= the root itself) or `/`-separated normal
/// components. Absolute paths and `..` are rejected up front so the join can
/// never be hijacked; the canonicalize containment check remains the real
/// gate against symlink escapes.
pub fn validate_fs_rel_path(rel: &str) -> Result<(), String> {
    if rel.len() > MAX_REL_PATH_BYTES {
        return Err(format!(
            "agent fs rel_path too long (max {MAX_REL_PATH_BYTES} bytes)"
        ));
    }
    if rel.is_empty() {
        return Ok(());
    }
    if rel.starts_with('/') || std::path::Path::new(rel).is_absolute() {
        return Err(format!("agent fs rel_path must be relative: {rel:?}"));
    }
    for component in rel.split('/') {
        if component.is_empty() {
            return Err(format!("agent fs rel_path has an empty component: {rel:?}"));
        }
        if component == "." || component == ".." {
            return Err(format!(
                "agent fs rel_path must not contain . or .. components: {rel:?}"
            ));
        }
        if component.contains('\0') {
            return Err(format!("agent fs rel_path contains NUL: {rel:?}"));
        }
    }
    Ok(())
}

/// Resolve the grant root. The stored path is already canonical, but reality
/// may have changed (directory removed/replaced) — re-resolve every time.
fn fs_root_paths(grant: &FsGrant) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let raw = std::path::PathBuf::from(&grant.path);
    let canonical = raw
        .canonicalize()
        .map_err(|e| format!("agent fs grant root is not reachable: {e}"))?;
    if !canonical.is_dir() {
        return Err(format!(
            "agent fs grant root is not a directory: {}",
            grant.path
        ));
    }
    // Root identity check (review M-4): the grant stored the CANONICAL path
    // at confirmation time. If resolving now lands somewhere else, the stored
    // path was replaced by a symlink — refusing keeps containment scoped to
    // the directory the user actually confirmed instead of its new target.
    if canonical != std::path::Path::new(&grant.path) {
        return Err(format!(
            "agent fs grant root changed identity since confirmation (symlinked?): {}",
            grant.path
        ));
    }
    Ok((raw, canonical))
}

/// Resolve an EXISTING target inside the grant (read/list), refusing any
/// path that resolves outside the canonical root (symlink escape).
fn fs_resolve_existing(grant: &FsGrant, rel: &str) -> Result<std::path::PathBuf, String> {
    validate_fs_rel_path(rel)?;
    let (raw_root, canonical_root) = fs_root_paths(grant)?;
    let resolved = raw_root
        .join(rel)
        .canonicalize()
        .map_err(|e| format!("agent fs path cannot be resolved: {e}"))?;
    if !resolved.starts_with(&canonical_root) {
        return Err(format!("agent fs path escapes the grant root: {rel:?}"));
    }
    Ok(resolved)
}

/// Resolve a possibly-NOT-YET-EXISTING write target. If the target exists it
/// must resolve inside the root (a symlink pointing outside is refused —
/// writing through it would land outside the grant). If it does not exist
/// yet, the nearest EXISTING ancestor is resolved and containment-checked,
/// and creation happens under that verified ancestor.
fn fs_resolve_for_write(
    grant: &FsGrant,
    rel: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    validate_fs_rel_path(rel)?;
    if rel.is_empty() {
        return Err("agent fs write needs a file rel_path, not the grant root".to_string());
    }
    let (raw_root, canonical_root) = fs_root_paths(grant)?;
    let target = raw_root.join(rel);
    if target.exists() {
        let resolved = target
            .canonicalize()
            .map_err(|e| format!("agent fs path cannot be resolved: {e}"))?;
        if !resolved.starts_with(&canonical_root) {
            return Err(format!("agent fs path escapes the grant root: {rel:?}"));
        }
        return Ok((target, canonical_root));
    }
    let mut ancestor = target
        .parent()
        .ok_or_else(|| "agent fs write target has no parent directory".to_string())?
        .to_path_buf();
    loop {
        if let Ok(resolved) = ancestor.canonicalize() {
            if !resolved.starts_with(&canonical_root) {
                return Err(format!("agent fs path escapes the grant root: {rel:?}"));
            }
            return Ok((target, canonical_root));
        }
        if ancestor == raw_root {
            return Err("agent fs grant root is not reachable".to_string());
        }
        ancestor = ancestor
            .parent()
            .ok_or_else(|| "agent fs write target escapes the grant root".to_string())?
            .to_path_buf();
    }
}

/// `agent_fs_read` result (snake_case keys = contract shape).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FsReadOut {
    pub data_b64: String,
    pub size: u64,
}

/// `agent_fs_write` result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FsWriteOut {
    pub size: u64,
}

/// `agent_fs_list` entry. Symlinks are never followed here: a symlink shows
/// `is_dir: false` and the link's own length.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FsListEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Read a file inside the grant. Both grant modes allow reads. Files larger
/// than the effective cap are refused (never silently truncated) so the
/// caller always knows whether it saw the whole file.
pub fn fs_read(grant: &FsGrant, rel: &str, max_bytes: Option<u64>) -> Result<FsReadOut, String> {
    let limit = max_bytes.unwrap_or(MAX_FS_READ_BYTES);
    if limit == 0 || limit > MAX_FS_READ_BYTES {
        return Err(format!(
            "agent_fs_read max_bytes must be 1..={MAX_FS_READ_BYTES} (got {limit})"
        ));
    }
    let path = fs_resolve_existing(grant, rel)?;
    let metadata =
        std::fs::metadata(&path).map_err(|e| format!("agent fs read metadata failed: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("agent fs read target is not a file: {rel:?}"));
    }
    if metadata.len() > limit {
        return Err(format!(
            "agent fs read target is {} bytes, over the {limit}-byte cap — shrink or split the file",
            metadata.len()
        ));
    }
    let data = std::fs::read(&path).map_err(|e| format!("agent fs read failed: {e}"))?;
    Ok(FsReadOut {
        data_b64: b64_encode(&data),
        size: data.len() as u64,
    })
}

/// Read an existing file inside a granted root up to an explicit caller cap
/// (max 20 MiB), used by binary/upload channels such as `page_session_upload_file`
/// that stay strictly within granted directories without raising the 1 MiB text
/// tool cap of `fs_read`.
pub fn fs_read_bounded(
    grant: &FsGrant,
    rel: &str,
    max_bytes: u64,
) -> Result<FsReadOut, String> {
    const HARD_CAP: u64 = 20 * 1024 * 1024;
    if max_bytes == 0 || max_bytes > HARD_CAP {
        return Err(format!(
            "bounded fs read max_bytes must be 1..={HARD_CAP} (got {max_bytes})"
        ));
    }
    let path = fs_resolve_existing(grant, rel)?;
    let file = std::fs::File::open(&path).map_err(|e| format!("agent fs read failed: {e}"))?;
    let metadata = file
        .metadata()
        .map_err(|e| format!("agent fs read metadata failed: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("agent fs read target is not a file: {rel:?}"));
    }
    if metadata.len() > max_bytes {
        return Err(format!(
            "file is {} bytes, over the {max_bytes}-byte upload cap",
            metadata.len()
        ));
    }
    use std::io::Read as _;
    let mut data = Vec::with_capacity((metadata.len() as usize).min(max_bytes as usize));
    file.take(max_bytes + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("agent fs read failed: {e}"))?;
    if (data.len() as u64) > max_bytes {
        return Err(format!(
            "file exceeded the {max_bytes}-byte upload cap while reading"
        ));
    }
    Ok(FsReadOut {
        data_b64: b64_encode(&data),
        size: data.len() as u64,
    })
}

/// Write a file inside the grant (read_write grants only). Atomic: temp file
/// in the target directory + rename, so a reader never sees a torn file.
pub fn fs_write(
    grant: &FsGrant,
    rel: &str,
    data_b64: &str,
    create_parents: bool,
) -> Result<FsWriteOut, String> {
    if grant.mode != FsGrantMode::ReadWrite {
        return Err("agent fs grant is read-only — write refused".to_string());
    }
    let data = b64_decode(data_b64)?;
    if data.len() > MAX_FS_WRITE_BYTES {
        return Err(format!(
            "agent fs write payload too large (max {MAX_FS_WRITE_BYTES} bytes, got {})",
            data.len()
        ));
    }
    let (target, canonical_root) = fs_resolve_for_write(grant, rel)?;
    if let Some(parent) = target.parent() {
        if create_parents {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("agent fs write create parents failed: {e}"))?;
        } else if !parent.is_dir() {
            return Err(format!(
                "agent fs write parent directory does not exist (pass create_parents): {}",
                parent.display()
            ));
        }
    }
    fs_atomic_write(&target, &canonical_root, &data)?;
    Ok(FsWriteOut {
        size: data.len() as u64,
    })
}

/// Create the temp file for `fs_atomic_write`: exclusive (O_EXCL) with a
/// random suffix. Issue #210 S6: the previous predictable
/// `.omt-agent-fs-<pid>-<seq>` name combined with `File::create` (which
/// follows symlinks and truncates) let a local writer who can see the grant
/// directory plant a symlink under the next expected name and redirect the
/// write outside the grant. Exclusive creation makes pre-planting impossible.
fn fs_create_temp_file(
    directory: &std::path::Path,
) -> Result<(std::path::PathBuf, std::fs::File), String> {
    use rand_core::RngCore;
    fs_create_temp_file_seeded(directory, || {
        format!(".omt-agent-fs-{:016x}", rand_core::OsRng.next_u64())
    })
}

/// Seeded variant of `fs_create_temp_file` (candidate names come from the
/// caller) so tests can deterministically plant names the loop must refuse.
fn fs_create_temp_file_seeded(
    directory: &std::path::Path,
    mut candidate_name: impl FnMut() -> String,
) -> Result<(std::path::PathBuf, std::fs::File), String> {
    for _ in 0..8 {
        let candidate = directory.join(candidate_name());
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("agent fs write failed: {e}")),
        }
    }
    Err("agent fs write failed: could not create an exclusive temp file".to_string())
}

/// Canonicalize `directory` and verify it still sits inside the grant root.
/// Containment was already checked when the write target was resolved, but
/// `fs_write` creates missing parents afterwards, and a component swapped
/// for a symlink in between would silently relocate the temp file and the
/// rename outside the grant (issue #210 S6). Returns the canonical parent
/// so the temp file and the rename both stay under the verified path.
/// std cannot eliminate the final swap window (that needs openat2
/// RESOLVE_BENEATH) — tracked as an #210 S6 residual.
fn fs_verified_parent_dir(
    directory: &std::path::Path,
    canonical_root: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let verified = directory
        .canonicalize()
        .map_err(|e| format!("agent fs write parent cannot be resolved: {e}"))?;
    if !verified.starts_with(canonical_root) {
        return Err(format!(
            "agent fs write parent escapes the grant root (changed during write): {}",
            directory.display()
        ));
    }
    Ok(verified)
}

/// Temp-file + rename atomic write. `omt-agent-fs-` prefix keeps leftovers
/// identifiable; the temp file itself is created exclusively with a random
/// name (see `fs_create_temp_file`), which also keeps concurrent writers
/// from clobbering each other's temp file. The parent directory is
/// re-verified against the grant root first (see `fs_verified_parent_dir`).
fn fs_atomic_write(
    target: &std::path::Path,
    canonical_root: &std::path::Path,
    data: &[u8],
) -> Result<(), String> {
    let directory = target
        .parent()
        .ok_or_else(|| "agent fs write target has no parent directory".to_string())?;
    let file_name = target
        .file_name()
        .ok_or_else(|| "agent fs write target has no file name".to_string())?
        .to_os_string();
    let verified_dir = fs_verified_parent_dir(directory, canonical_root)?;
    let (temporary, mut file) = fs_create_temp_file(&verified_dir)?;
    let outcome = (|| -> Result<(), String> {
        std::io::Write::write_all(&mut file, data)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("agent fs write failed: {e}"))?;
        drop(file);
        // std rename replaces an existing destination on every platform
        // (MoveFileEx + MOVEFILE_REPLACE_EXISTING on Windows).
        std::fs::rename(&temporary, verified_dir.join(file_name))
            .map_err(|e| format!("agent fs write failed: {e}"))
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

/// List one directory level inside the grant. Sorted by name so the output
/// is stable across platforms / filesystem order.
pub fn fs_list(grant: &FsGrant, rel: &str) -> Result<Vec<FsListEntry>, String> {
    let directory = fs_resolve_existing(grant, rel)?;
    if !directory.is_dir() {
        return Err(format!("agent fs list target is not a directory: {rel:?}"));
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&directory).map_err(|e| format!("agent fs list failed: {e}"))? {
        let entry = entry.map_err(|e| format!("agent fs list failed: {e}"))?;
        if entries.len() >= MAX_FS_LIST_ENTRIES {
            return Err(format!(
                "agent fs list exceeded {MAX_FS_LIST_ENTRIES} entries — list a subdirectory"
            ));
        }
        // DirEntry::metadata does not follow symlinks (link metadata).
        let metadata = entry
            .metadata()
            .map_err(|e| format!("agent fs list failed: {e}"))?;
        entries.push(FsListEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Glob inside the grant. Matching is implemented natively: `**` matches any
/// number (including zero) of whole path segments; `*` / `?` match within a
/// single segment. Only real directories are descended (symlinked dirs are
/// listed but never followed), so the walk cannot cycle or leave the root.
pub fn fs_glob(
    grant: &FsGrant,
    pattern: &str,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    let limit = limit.unwrap_or(DEFAULT_FS_GLOB_LIMIT);
    if limit == 0 || limit > MAX_FS_GLOB_LIMIT {
        return Err(format!(
            "agent_fs_glob limit must be 1..={MAX_FS_GLOB_LIMIT} (got {limit})"
        ));
    }
    validate_fs_rel_path(pattern).map_err(|e| format!("invalid agent fs glob pattern: {e}"))?;
    if pattern.is_empty() {
        return Err("agent fs glob pattern must not be empty".to_string());
    }
    let pattern_segments: Vec<&str> = pattern.split('/').collect();
    let (raw_root, _) = fs_root_paths(grant)?;
    let mut results: Vec<String> = Vec::new();
    let mut visited = 0usize;
    let mut full = false;
    let mut stack: Vec<(std::path::PathBuf, Vec<String>)> = vec![(raw_root, Vec::new())];
    while let Some((directory, rel_segments)) = stack.pop() {
        visited += 1;
        if visited > MAX_FS_GLOB_VISITED {
            break;
        }
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let mut child_segments = rel_segments.clone();
            child_segments.push(entry.file_name().to_string_lossy().into_owned());
            if glob_segments_match(&pattern_segments, &child_segments) {
                results.push(child_segments.join("/"));
                if results.len() >= limit {
                    full = true;
                    break;
                }
            }
            if let Ok(file_type) = entry.file_type() {
                if file_type.is_dir() && child_segments.len() < MAX_FS_GLOB_DEPTH {
                    stack.push((entry.path(), child_segments));
                }
            }
        }
        if full {
            break;
        }
    }
    results.sort();
    Ok(results)
}

/// `pattern` (segments, may contain `**` as a whole segment) vs `path`
/// (segments). Never crosses '/' with `*` or `?`.
fn glob_segments_match(pattern: &[&str], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((segment, rest)) if *segment == "**" => {
            (0..=path.len()).any(|skip| glob_segments_match(rest, &path[skip..]))
        }
        Some((segment, rest)) => match path.split_first() {
            Some((first, tail)) => {
                glob_segment_match(segment, first) && glob_segments_match(rest, tail)
            }
            None => false,
        },
    }
}

/// Wildcard match within one path segment: `*` = any run, `?` = one char.
fn glob_segment_match(pattern: &str, name: &str) -> bool {
    fn recurse(pattern: &[u8], name: &[u8]) -> bool {
        match (pattern.first(), name.first()) {
            (None, None) => true,
            (Some(b'?'), Some(_)) => recurse(&pattern[1..], &name[1..]),
            (Some(b'*'), _) => {
                recurse(&pattern[1..], name) || (!name.is_empty() && recurse(pattern, &name[1..]))
            }
            (Some(expected), Some(actual)) if expected == actual => {
                recurse(&pattern[1..], &name[1..])
            }
            _ => false,
        }
    }
    recurse(pattern.as_bytes(), name.as_bytes())
}

/// Delete a file or an EMPTY directory inside the grant (read_write grants
/// only). Symlinks are deleted as links (never followed): the target of a
/// symlink is not part of the grant even when the link itself is.
pub fn fs_delete(grant: &FsGrant, rel: &str) -> Result<(), String> {
    if grant.mode != FsGrantMode::ReadWrite {
        return Err("agent fs grant is read-only — delete refused".to_string());
    }
    validate_fs_rel_path(rel)?;
    if rel.is_empty() {
        return Err("refusing to delete the grant root itself".to_string());
    }
    let (raw_root, canonical_root) = fs_root_paths(grant)?;
    let target = raw_root.join(rel);
    let metadata = std::fs::symlink_metadata(&target)
        .map_err(|e| format!("agent fs delete target cannot be resolved: {e}"))?;
    if metadata.is_symlink() {
        // Delete the link itself; its target was never inside the grant.
        return std::fs::remove_file(&target).map_err(|e| format!("agent fs delete failed: {e}"));
    }
    let resolved = target
        .canonicalize()
        .map_err(|e| format!("agent fs delete target cannot be resolved: {e}"))?;
    if !resolved.starts_with(&canonical_root) || resolved == canonical_root {
        return Err(format!(
            "refusing to delete outside (or the root of) the grant: {rel:?}"
        ));
    }
    if metadata.is_dir() {
        std::fs::remove_dir(&resolved)
            .map_err(|e| format!("agent fs delete failed: {e} (directories must be empty)"))
    } else {
        std::fs::remove_file(&resolved).map_err(|e| format!("agent fs delete failed: {e}"))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest: [u8; 32] = sha2::Sha256::digest(bytes).into();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- §5.3 agent_mcp_* ----------
//
// Feature-gated to omtn-desktop: the mobile shells share this file but never
// enable `agent-mcp` (their agent_mcp_* commands are symmetric "not
// supported" stubs, §5.0), so none of the process machinery compiles there.
// Registry + spawn discipline:
// * the registry is a native config file, NEVER workspace content — the
//   workspace is agent-writable, and a registry the agent can edit is a
//   self-escalation primitive (§5.3: 第一性的安全决策);
// * spawn only accepts registry names; the command must be an absolute path
//   (no PATH lookup) and was confirmed by the user at registry_add time
//   (sensitive-confirm kind "agent-mcp-server", bound to the command sha256);
// * send carries exactly one stdio JSON-RPC frame — embedded '\n' is refused
//   so one message can never split into two injected frames;
// * every accepted spawn produces EXACTLY ONE `:exit` event (ws_proxy
//   exactly-one-close discipline) and the child is kill_on_drop, so a
//   dropped waiter task can never leak a process.
#[cfg(feature = "agent-mcp")]
pub mod mcp {
    use super::{b64_encode, valid_key};

    // ---------- limits ----------

    pub const MAX_MCP_SERVERS: usize = 32;
    pub const MAX_MCP_NAME_LEN: usize = 64;
    pub const MAX_MCP_COMMAND_BYTES: usize = 1024;
    pub const MAX_MCP_ARGS: usize = 64;
    pub const MAX_MCP_ARG_BYTES: usize = 16 * 1024;
    pub const MAX_MCP_ENV_ENTRIES: usize = 64;
    pub const MAX_MCP_ENV_KEY_BYTES: usize = 256;
    pub const MAX_MCP_ENV_VALUE_BYTES: usize = 8 * 1024;
    pub const MAX_MCP_CWD_BYTES: usize = 1024;
    pub const MAX_MCP_INSTANCE_ID_LEN: usize = 128;
    pub const MAX_MCP_INSTANCES: usize = 8;
    /// One send = one JSON-RPC frame; frames this large are already exotic.
    pub const MAX_MCP_LINE_BYTES: usize = 2 * 1024 * 1024;
    /// A stdout line longer than this is flushed as multiple (newline-free)
    /// partial stdout events — framing survives because the receiver
    /// concatenates payloads and splits on '\n'.
    pub const MAX_MCP_STDOUT_LINE_EVENT_BYTES: usize = 1024 * 1024;
    pub const MCP_STDERR_CHUNK_BYTES: usize = 64 * 1024;

    // ---------- registry ----------

    /// One registered MCP server. `command_sha256` pins the exact command
    /// string the user confirmed — any change to it re-confirms.
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct McpServerEntry {
        pub name: String,
        pub command: String,
        #[serde(default)]
        pub args: Vec<String>,
        #[serde(default)]
        pub env: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        pub cwd: Option<String>,
        #[serde(default)]
        pub command_sha256: String,
    }

    /// The registry (desktop: `agent-mcp-registry.json` in the config dir,
    /// 0600; sibling of the secret/grant stores, NOT workspace content).
    #[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct McpRegistry {
        #[serde(default)]
        servers: std::collections::BTreeMap<String, McpServerEntry>,
    }

    impl McpRegistry {
        pub fn set(&mut self, entry: McpServerEntry) {
            self.servers.insert(entry.name.clone(), entry);
        }

        pub fn remove(&mut self, name: &str) -> Option<McpServerEntry> {
            self.servers.remove(name)
        }

        pub fn get(&self, name: &str) -> Option<&McpServerEntry> {
            self.servers.get(name)
        }

        pub fn len(&self) -> usize {
            self.servers.len()
        }

        pub fn entries(&self) -> Vec<McpServerEntry> {
            self.servers.values().cloned().collect()
        }

        pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
            serde_json::to_vec(self).map_err(|e| e.to_string())
        }

        pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
            serde_json::from_slice(bytes).map_err(|e| format!("invalid agent mcp registry: {e}"))
        }
    }

    /// sha256 over the command string, hex — the per-entry pin the confirm
    /// flow and the omta-side UI display.
    pub fn mcp_command_sha256(command: &str) -> String {
        super::sha256_hex(command.as_bytes())
    }

    /// Whether an environment variable inherited from the omtn process is
    /// withheld from an MCP server process (issue #16 W8-07).
    ///
    /// An MCP server is third-party code — often an `npx` / `uvx` package
    /// whose content upstream keeps changing — that the user confirmed as one
    /// command line. It needs the ordinary session environment to run at all
    /// (PATH, HOME, proxies, CA bundles, language and toolchain settings), so
    /// nothing is cleared wholesale. What it is not handed is what this
    /// process's environment happens to carry beyond that:
    ///   - omt's own process plumbing: `OMT_*`, `OMTC_*`, and the
    ///     `DANGER_ACCEPT_INVALID_CERTS` debug switch;
    ///   - variables whose name says they are a credential: TOKEN, SECRET,
    ///     PASSWORD / PASSWD / PASS / `*_PWD`, PASSPHRASE, API KEY and `*_KEY`,
    ///     KEYFILE,
    ///     CREDENTIAL(S), AUTH, PAT, NETRC, COOKIE(S), and the SSH / GPG agent
    ///     plumbing — as a word of the name, or run together at its end
    ///     (`PGPASSWORD`, `serviceApiKey`, `MYAPP_SESSION_COOKIE`: issue #16,
    ///     review round 3 ⑧);
    ///   - any variable whose value is a URL with a login
    ///     (`scheme://user:password@host/…`: database and queue URLs, DSNs,
    ///     authenticated proxies) whatever it is called;
    ///   - any variable whose value carries a credential in a `name=value`
    ///     field — connection strings and URL queries
    ///     (`…;AccountKey=…`, `…;SharedAccessSignature=…`, `…;Password=…`,
    ///     `?access_token=…`) — such as `AZURE_STORAGE_CONNECTION_STRING`.
    ///     JVM options (`-Djavax.net.ssl.trustStorePassword=…`) are not
    ///     fields: a variable like `JAVA_TOOL_OPTIONS` carries the proxy and
    ///     trust-store settings a server needs along with them.
    ///
    /// `PWD` (the working directory) is not a password. A server that does
    /// need one of these gets it the explicit way — the registry entry's
    /// `env`, which the user confirmed and which is applied after this
    /// filter. This does not stop the process from reading the user's files
    /// like any program run as that user; it stops the environment from
    /// handing secrets over unasked.
    pub fn mcp_inherited_env_is_private(name: &str, value: &str) -> bool {
        let upper = name.to_ascii_uppercase();
        if upper.starts_with("OMT_")
            || upper.starts_with("OMTC_")
            || upper == "DANGER_ACCEPT_INVALID_CERTS"
        {
            return true;
        }
        if upper != "PWD"
            && upper
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(is_private_env_word)
        {
            return true;
        }
        url_has_login(value) || value_has_credential_field(value)
    }

    /// One separator-delimited word of a variable name (uppercased): does it
    /// say "credential"? Whole words, and words that END with one of them —
    /// names run together without separators (`PGPASSWORD`, `MYSQLPASSWORD`,
    /// camelCase `serviceApiKey`, `awsSecretAccessKey`) matched nothing while
    /// split on non-alphanumerics (issue #16, review round 3 ⑧). `PWD` is a
    /// whole word only: `OLDPWD` is a directory. `PASS` and `PAT` too: they
    /// end ordinary words (`BYPASS`, `COMPASS`).
    fn is_private_env_word(word: &str) -> bool {
        if matches!(
            word,
            "TOKEN"
                | "SECRET"
                | "SECRETS"
                | "PASSWORD"
                | "PASSWD"
                | "PASS"
                | "PWD"
                | "PASSPHRASE"
                | "APIKEY"
                | "KEY"
                | "KEYFILE"
                | "CREDENTIAL"
                | "CREDENTIALS"
                | "AUTH"
                | "PAT"
                | "NETRC"
                | "SSH"
                | "GPG"
        ) {
            return true;
        }
        // A cookie is a login: `*_SESSION_COOKIE`, `AUTH_COOKIE`.
        if word.contains("COOKIE") {
            return true;
        }
        const CREDENTIAL_ENDINGS: [&str; 11] = [
            "PASSWORD",
            "PASSWD",
            "PASSPHRASE",
            "SECRET",
            "SECRETS",
            "TOKEN",
            "APIKEY",
            "KEY",
            "KEYFILE",
            "CREDENTIAL",
            "CREDENTIALS",
        ];
        CREDENTIAL_ENDINGS
            .iter()
            .any(|ending| word.len() > ending.len() && word.ends_with(ending))
    }

    /// `scheme://user[:password]@host…`: between a `://` and the next `/`,
    /// `?` or `#` there is an `@`. Scans the whole value (it may hold several
    /// URLs); false for URLs without a login part.
    fn url_has_login(value: &str) -> bool {
        let mut rest = value;
        while let Some(at) = rest.find("://") {
            let after = &rest[at + 3..];
            let end = after
                .find(['/', '?', '#'])
                .unwrap_or(after.len());
            if after[..end].contains('@') {
                return true;
            }
            rest = after;
        }
        false
    }

    /// A `name=value` field inside a value whose name says "credential":
    /// connection strings (`DefaultEndpointsProtocol=https;AccountName=…;
    /// AccountKey=…`, `…;SharedAccessSignature=…`, `…;Password=…`) and URL
    /// queries (`…?access_token=…`, `…&sig=…`, `…&x-api-key=…`). A field
    /// starts at the beginning of the value or right after a field separator
    /// and is a bare `name=value` — see is_credential_field.
    ///
    /// Whitespace that follows the separator (or opens the value) is skipped:
    /// `…; AccountKey=…` — the way a connection string is usually written to
    /// be readable — carries the same credential as `…;AccountKey=…` and
    /// used to be passed on because its field began with the space (issue
    /// #16, review round 4 ⑨). Whitespace on its own is still not a
    /// separator.
    fn value_has_credential_field(value: &str) -> bool {
        value
            .split([';', '&', '?', ','])
            .map(str::trim_start)
            .any(is_credential_field)
    }

    /// One `name=value` field. The name must come first and be a bare
    /// identifier (letters, digits, `_`, `-`): so `token=` is a field but
    /// `token_type=` is not a credential, `sig=` does not match `design=`, and
    /// neither prose ("the password= field is documented…") nor a JVM option
    /// (`-Djavax.net.ssl.trustStorePassword=…`: the dots) is a field at all.
    /// Whitespace before the name has been trimmed by the caller; whitespace
    /// inside or around the name has not.
    /// With `_` and `-` removed the name is, or ends with, a credential word:
    /// `password`, `AccountKey`, `access_token`, `client_secret`,
    /// `X-Amz-Signature`.
    fn is_credential_field(field: &str) -> bool {
        const ENDINGS: [&str; 10] = [
            "password",
            "passwd",
            "pwd",
            "passphrase",
            "token",
            "secret",
            "sig",
            "signature",
            "key",
            "credential",
        ];
        let mut name: Vec<u8> = Vec::with_capacity(16);
        let mut has_value = false;
        for byte in field.bytes() {
            match byte {
                b'=' => {
                    has_value = true;
                    break;
                }
                b'_' | b'-' => {}
                b if b.is_ascii_alphanumeric() => name.push(b.to_ascii_lowercase()),
                _ => break,
            }
        }
        has_value
            && ENDINGS
                .iter()
                .any(|ending| name == ending.as_bytes() || name.ends_with(ending.as_bytes()))
    }

    /// The environment an MCP server process runs with: this process's
    /// environment minus what mcp_inherited_env_is_private() withholds, plus
    /// the registry entry's own `env` — applied last, so an explicit entry
    /// wins over the filter. Names or values that are not valid UTF-8 are
    /// left as they are (nothing can be said about them).
    fn mcp_apply_env<I>(
        command: &mut tokio::process::Command,
        inherited: I,
        explicit: &std::collections::BTreeMap<String, String>,
    ) where
        I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    {
        let withheld: Vec<String> = inherited
            .into_iter()
            .filter_map(|(name, value)| {
                let name = name.into_string().ok()?;
                let value = value.into_string().ok()?;
                mcp_inherited_env_is_private(&name, &value).then_some(name)
            })
            .collect();
        for name in withheld {
            command.env_remove(&name);
        }
        for (key, value) in explicit {
            command.env(key, value);
        }
    }

    /// Validate a registry add before any confirmation is prepared. The
    /// command must be an ABSOLUTE path — no PATH lookup ever happens for an
    /// MCP server process (which binary runs must be unambiguous).
    #[allow(clippy::too_many_arguments)]
    pub fn validate_mcp_registry_add(
        name: &str,
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
        cwd: Option<&str>,
    ) -> Result<McpServerEntry, String> {
        if !valid_key(name, MAX_MCP_NAME_LEN) {
            return Err(format!(
                "invalid mcp server name (max {MAX_MCP_NAME_LEN} chars of a-z A-Z 0-9 - _): {name:?}"
            ));
        }
        if command.is_empty() || command.len() > MAX_MCP_COMMAND_BYTES || command.contains('\0') {
            return Err(format!(
                "invalid mcp command path (max {MAX_MCP_COMMAND_BYTES} bytes)"
            ));
        }
        if !std::path::Path::new(command).is_absolute() {
            return Err(format!(
                "mcp command must be an absolute path (PATH lookup is disabled): {command:?}"
            ));
        }
        if args.len() > MAX_MCP_ARGS {
            return Err(format!("too many mcp args (max {MAX_MCP_ARGS})"));
        }
        for arg in args {
            if arg.len() > MAX_MCP_ARG_BYTES {
                return Err(format!("mcp arg too large (max {MAX_MCP_ARG_BYTES} bytes)"));
            }
        }
        if env.len() > MAX_MCP_ENV_ENTRIES {
            return Err(format!(
                "too many mcp env entries (max {MAX_MCP_ENV_ENTRIES})"
            ));
        }
        for (key, value) in env {
            if key.is_empty()
                || key.len() > MAX_MCP_ENV_KEY_BYTES
                || key.contains('=')
                || key.contains('\0')
            {
                return Err(format!("invalid mcp env key: {key:?}"));
            }
            if value.len() > MAX_MCP_ENV_VALUE_BYTES {
                return Err(format!("mcp env value too large for {key:?}"));
            }
        }
        if let Some(cwd) = cwd {
            if cwd.is_empty() || cwd.len() > MAX_MCP_CWD_BYTES || cwd.contains('\0') {
                return Err(format!("invalid mcp cwd (max {MAX_MCP_CWD_BYTES} bytes)"));
            }
            if !std::path::Path::new(cwd).is_absolute() {
                return Err(format!("mcp cwd must be an absolute path: {cwd:?}"));
            }
        }
        Ok(McpServerEntry {
            name: name.to_string(),
            command: command.to_string(),
            args: args.to_vec(),
            env: env.clone(),
            cwd: cwd.map(str::to_string),
            command_sha256: mcp_command_sha256(command),
        })
    }

    /// Stable fingerprint of a whole registry entry (name + command + args +
    /// env + cwd) for the confirm store: an identical re-add applies without
    /// a second confirmation; ANY change asks again.
    ///
    /// The input is a JSON serialization of the five fields, so every element
    /// has an explicit boundary. Earlier builds joined the fields and list
    /// items with U+0001 / U+0002, which cannot tell `[]` from `[""]` (both
    /// join to an empty string) — and an empty argument is not the same
    /// command (issue #16, review round 3 ②). Both sides of a comparison are
    /// computed from the stored and the incoming entry by this function at
    /// confirmation time; nothing persists the hash, so changing it costs no
    /// re-confirmation of an unchanged registration.
    pub fn mcp_server_descriptor(entry: &McpServerEntry) -> String {
        // BTreeMap keeps env in key order, so the text is stable. The tuple
        // holds strings, a string vector and a string map only: serialization
        // has no way to fail; the empty fallback keeps this infallible anyway.
        let input = serde_json::to_string(&(
            &entry.name,
            &entry.command,
            &entry.args,
            &entry.env,
            &entry.cwd,
        ))
        .unwrap_or_default();
        super::sha256_hex(input.as_bytes())
    }

    pub fn valid_mcp_instance_id(instance_id: &str) -> bool {
        valid_key(instance_id, MAX_MCP_INSTANCE_ID_LEN)
    }

    /// Name shape check for commands that reference (not store) a server.
    pub fn valid_mcp_name(name: &str) -> bool {
        valid_key(name, MAX_MCP_NAME_LEN)
    }

    /// One send = one frame. Embedded '\n' would let a single message split
    /// into two injected stdio frames; empty lines are never valid JSON-RPC.
    pub fn validate_mcp_line(line: &str) -> Result<(), String> {
        if line.is_empty() {
            return Err("agent_mcp_send line must not be empty".to_string());
        }
        if line.contains('\n') {
            return Err(
                "agent_mcp_send rejects embedded newlines — one message = one stdio frame"
                    .to_string(),
            );
        }
        if line.len() > MAX_MCP_LINE_BYTES {
            return Err(format!(
                "agent_mcp_send line too large (max {MAX_MCP_LINE_BYTES} bytes)"
            ));
        }
        Ok(())
    }

    // ---------- event surface ----------

    /// Lifecycle events the process driver emits, mirroring
    /// `HttpFetchEvents`: `agent-mcp:<instance_id>:stdout|stderr|exit`.
    pub trait McpEvents: Send + Sync {
        fn stdout(&self, instance_id: &str, data_b64: &str);
        fn stderr(&self, instance_id: &str, data_b64: &str);
        fn exit(&self, instance_id: &str, code: i32);
    }

    #[derive(serde::Serialize, Clone)]
    struct McpDataEvent {
        #[serde(rename = "dataB64")]
        data_b64: String,
    }

    #[derive(serde::Serialize, Clone)]
    struct McpExitEvent {
        code: i32,
    }

    impl McpEvents for tauri::AppHandle {
        fn stdout(&self, instance_id: &str, data_b64: &str) {
            use tauri::Emitter;
            let _ = self.emit(
                &format!("agent-mcp:{instance_id}:stdout"),
                McpDataEvent {
                    data_b64: data_b64.to_string(),
                },
            );
        }

        fn stderr(&self, instance_id: &str, data_b64: &str) {
            use tauri::Emitter;
            let _ = self.emit(
                &format!("agent-mcp:{instance_id}:stderr"),
                McpDataEvent {
                    data_b64: data_b64.to_string(),
                },
            );
        }

        fn exit(&self, instance_id: &str, code: i32) {
            use tauri::Emitter;
            let _ = self.emit(
                &format!("agent-mcp:{instance_id}:exit"),
                McpExitEvent { code },
            );
        }
    }

    // ---------- instance table ----------

    /// One live MCP process. `stdin` is taken on close (EOF); `kill` signals
    /// the waiter task, which owns the child and the single `:exit`.
    pub struct McpInstance {
        pub server_name: String,
        stdin: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
        kill: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    /// `agent_mcp_list` entry (snake_case keys = contract shape).
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
    pub struct McpInstanceInfo {
        pub instance_id: String,
        pub server_name: String,
    }

    /// The table key is the FULL owner (profile) plus the renderer's
    /// instance id. Keeping the owner in the key — including for the default
    /// profile — makes ownership exact: no prefix parsing, no short-tag
    /// collisions, and an empty owner can never match every entry.
    type McpInstanceKey = (String, String);

    #[derive(Default)]
    pub struct McpInstanceTable {
        instances:
            std::sync::Mutex<std::collections::BTreeMap<McpInstanceKey, std::sync::Arc<McpInstance>>>,
        /// Instances whose close already removed them from `instances` but
        /// whose waiter has not emitted `:exit` yet. The key stays reserved
        /// so a same-id spawn cannot register early and receive the old
        /// process's late exit.
        departing:
            std::sync::Mutex<std::collections::BTreeMap<McpInstanceKey, std::sync::Arc<McpInstance>>>,
    }

    impl McpInstanceTable {
        /// Atomic duplicate/cap check + insert (two concurrent spawns with
        /// the same owner+id cannot both win).
        pub fn insert_checked(
            &self,
            owner: &str,
            instance_id: &str,
            instance: std::sync::Arc<McpInstance>,
        ) -> Result<(), String> {
            let mut instances = self.instances.lock().unwrap();
            let key = (owner.to_string(), instance_id.to_string());
            if instances.contains_key(&key) {
                return Err(format!("mcp instance id already in use: {instance_id}"));
            }
            if self.departing.lock().unwrap().contains_key(&key) {
                return Err(format!(
                    "mcp instance id is still shutting down: {instance_id}"
                ));
            }
            if instances.len() >= MAX_MCP_INSTANCES {
                return Err(format!(
                    "too many live mcp instances (max {MAX_MCP_INSTANCES})"
                ));
            }
            instances.insert(key, instance);
            Ok(())
        }

        pub fn get(&self, owner: &str, instance_id: &str) -> Option<std::sync::Arc<McpInstance>> {
            self.instances
                .lock()
                .unwrap()
                .get(&(owner.to_string(), instance_id.to_string()))
                .cloned()
        }

        /// Close hand-off: drop the live entry and park it in `departing`
        /// under one lock order, keeping the owner+id reserved until the
        /// waiter emits the single `:exit`.
        fn begin_close(
            &self,
            owner: &str,
            instance_id: &str,
        ) -> Option<std::sync::Arc<McpInstance>> {
            let key = (owner.to_string(), instance_id.to_string());
            let mut instances = self.instances.lock().unwrap();
            let instance = instances.remove(&key)?;
            self.departing
                .lock()
                .unwrap()
                .insert(key, std::sync::Arc::clone(&instance));
            Some(instance)
        }

        /// Waiter hand-off: emit `:exit` and release the key iff the record
        /// still refers to THIS instance (natural exit or an explicit
        /// close). Emitting before the key is released means a spawn that
        /// reuses the same owner+id cannot register early and receive the
        /// old process's late exit (issue #18 review).
        pub fn finish_if_same(
            &self,
            owner: &str,
            instance_id: &str,
            instance: &std::sync::Arc<McpInstance>,
            emit: impl FnOnce(),
        ) -> bool {
            let key = (owner.to_string(), instance_id.to_string());
            let mut instances = self.instances.lock().unwrap();
            let mut departing = self.departing.lock().unwrap();
            let current = departing.get(&key).or_else(|| instances.get(&key));
            if current.is_some_and(|current| std::sync::Arc::ptr_eq(current, instance)) {
                emit();
                departing.remove(&key);
                instances.remove(&key);
                true
            } else {
                false
            }
        }

        /// Instances owned by `owner` only. `McpInstanceInfo.instance_id` is
        /// the renderer's original id (the owner is never exposed).
        pub fn list_for(&self, owner: &str) -> Vec<McpInstanceInfo> {
            self.instances
                .lock()
                .unwrap()
                .iter()
                .filter(|((entry_owner, _), _)| entry_owner == owner)
                .map(|((_, instance_id), instance)| McpInstanceInfo {
                    instance_id: instance_id.clone(),
                    server_name: instance.server_name.clone(),
                })
                .collect()
        }
    }

    // ---------- process driver ----------

    /// Spawn a registered MCP server and wire its pipes to events. Returns
    /// Ok once the instance is registered and pumping; the process's whole
    /// remaining lifecycle (stdout frames, stderr chunks, exactly one
    /// `:exit`, table cleanup) is owned by the spawned tasks. `kill_on_drop`
    /// backstops every path that could drop the waiter without a kill.
    pub async fn mcp_spawn(
        events: std::sync::Arc<dyn McpEvents>,
        table: std::sync::Arc<McpInstanceTable>,
        entry: &McpServerEntry,
        owner: &str,
        instance_id: &str,
    ) -> Result<(), String> {
        if !valid_mcp_instance_id(instance_id) {
            return Err(format!(
                "invalid mcp instance id (max {MAX_MCP_INSTANCE_ID_LEN} chars of a-z A-Z 0-9 - _): {instance_id:?}"
            ));
        }
        // Defense in depth: entries are validated at add time, but the file
        // lives on disk — re-check the executable's shape before spawning.
        if !std::path::Path::new(&entry.command).is_absolute() {
            return Err(format!(
                "mcp command must be an absolute path (PATH lookup is disabled): {:?}",
                entry.command
            ));
        }

        let mut command = tokio::process::Command::new(&entry.command);
        command.args(&entry.args);
        mcp_apply_env(&mut command, std::env::vars_os(), &entry.env);
        if let Some(cwd) = &entry.cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|e| format!("mcp spawn {} failed: {e}", entry.command))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "mcp spawn produced no stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "mcp spawn produced no stdout pipe".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "mcp spawn produced no stderr pipe".to_string())?;
        let (kill_tx, kill_rx) = tokio::sync::oneshot::channel::<()>();
        let instance = std::sync::Arc::new(McpInstance {
            server_name: entry.name.clone(),
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            kill: std::sync::Mutex::new(Some(kill_tx)),
        });
        let instance_for_cleanup = instance.clone();
        if let Err(err) = table.insert_checked(owner, instance_id, instance) {
            // Never leave an orphan process behind a failed registration.
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(err);
        }

        // stdout: one event per line (MCP stdio frames are single-line JSON).
        {
            let events = events.clone();
            let instance_id = instance_id.to_string();
            tokio::spawn(async move {
                pump_stdout(&*events, &instance_id, stdout).await;
            });
        }
        // stderr: raw chunks, no line semantics.
        {
            let events = events.clone();
            let instance_id = instance_id.to_string();
            tokio::spawn(async move {
                pump_stderr(&*events, &instance_id, stderr).await;
            });
        }
        // The waiter owns the child and is the ONLY emitter of :exit — every
        // exit path (natural exit, close signal, dropped handle) funnels
        // through here, so exactly one exit event per accepted spawn.
        {
            let events = events.clone();
            let instance_id = instance_id.to_string();
            let owner = owner.to_string();
            let table = table.clone();
            tokio::spawn(async move {
                let status = tokio::select! {
                    killed = kill_rx => {
                        // Close (or the last handle dropped): kill, then reap.
                        killed.ok();
                        let _ = child.start_kill();
                        child.wait().await
                    }
                    status = child.wait() => status,
                };
                let code = status
                    .map(|status| status.code().unwrap_or(-1))
                    .unwrap_or(-1);
                table.finish_if_same(&owner, &instance_id, &instance_for_cleanup, || {
                    events.exit(&instance_id, code)
                });
            });
        }
        Ok(())
    }

    /// Send one JSON-RPC line to a live instance. The frame is written as
    /// `line + "\n"` — the newline is appended HERE, never accepted in the
    /// payload, so a message can never split into two frames.
    pub async fn mcp_send_line(
        table: &std::sync::Arc<McpInstanceTable>,
        owner: &str,
        instance_id: &str,
        line: &str,
    ) -> Result<(), String> {
        validate_mcp_line(line)?;
        let instance = table
            .get(owner, instance_id)
            .ok_or_else(|| format!("no such mcp instance: {instance_id}"))?;
        let mut stdin = instance.stdin.lock().await;
        let Some(stdin) = stdin.as_mut() else {
            return Err(format!("mcp instance {instance_id} stdin is closed"));
        };
        let mut frame = Vec::with_capacity(line.len() + 1);
        frame.extend_from_slice(line.as_bytes());
        frame.push(b'\n');
        use tokio::io::AsyncWriteExt;
        stdin
            .write_all(&frame)
            .await
            .map_err(|e| format!("mcp send failed (process exited?): {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("mcp send flush failed: {e}"))?;
        Ok(())
    }

    /// Close a live instance: drop stdin (EOF) and signal the waiter, which
    /// kills, reaps, and still emits the instance's single `:exit`.
    pub async fn mcp_close_instance(
        table: &std::sync::Arc<McpInstanceTable>,
        owner: &str,
        instance_id: &str,
    ) -> Result<(), String> {
        let instance = table
            .begin_close(owner, instance_id)
            .ok_or_else(|| format!("no such mcp instance: {instance_id}"))?;
        // Signal the kill BEFORE touching stdin: a sender blocked on a full
        // pipe may hold the stdin lock, and waiting for it first would keep
        // the child alive and the owner+id reserved (issue #18 review P2).
        if let Some(kill) = instance.kill.lock().unwrap().take() {
            let _ = kill.send(());
        }
        *instance.stdin.lock().await = None;
        Ok(())
    }

    /// Bounded line pump: emit one stdout event per '\n'-terminated line
    /// (trailing '\r' stripped, CRLF-tolerant); a line exceeding the event
    /// cap is flushed as newline-free partial events, preserving framing for
    /// a receiver that concatenates payloads and splits on '\n'. EOF flushes
    /// any unterminated remainder.
    async fn pump_stdout(
        events: &dyn McpEvents,
        instance_id: &str,
        stdout: tokio::process::ChildStdout,
    ) {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::with_capacity(MCP_STDERR_CHUNK_BYTES, stdout);
        let mut line: Vec<u8> = Vec::new();
        loop {
            let (newline, payload, consumed) = match reader.fill_buf().await {
                Ok([]) => {
                    if !line.is_empty() {
                        events.stdout(instance_id, &b64_encode(&line));
                    }
                    return;
                }
                Ok(buffer) => match buffer.iter().position(|&byte| byte == b'\n') {
                    Some(at) => (true, buffer[..at].to_vec(), at + 1),
                    None => (false, buffer.to_vec(), buffer.len()),
                },
                Err(_) => return,
            };
            reader.consume(consumed);
            line.extend_from_slice(&payload);
            if newline {
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                events.stdout(instance_id, &b64_encode(&line));
                line.clear();
            } else if line.len() > MAX_MCP_STDOUT_LINE_EVENT_BYTES {
                events.stdout(instance_id, &b64_encode(&line));
                line.clear();
            }
        }
    }

    async fn pump_stderr(
        events: &dyn McpEvents,
        instance_id: &str,
        mut stderr: tokio::process::ChildStderr,
    ) {
        use tokio::io::AsyncReadExt;
        let mut buffer = vec![0u8; MCP_STDERR_CHUNK_BYTES];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => events.stderr(instance_id, &b64_encode(&buffer[..read])),
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn test_path(name: &str) -> String {
        std::env::temp_dir().join(name).to_string_lossy().into_owned()
    }

    #[cfg(test)]
    mod tests {
        use super::super::b64_decode;
        use super::*;
        use std::sync::{Arc, Mutex};

        #[derive(Debug, Clone, PartialEq)]
        enum Captured {
            Stdout(String),
            Stderr(String),
            Exit(i32),
        }

        #[derive(Default, Clone)]
        struct Collector(Arc<Mutex<Vec<Captured>>>);

        impl McpEvents for Collector {
            fn stdout(&self, _id: &str, data_b64: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .push(Captured::Stdout(data_b64.to_string()));
            }
            fn stderr(&self, _id: &str, data_b64: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .push(Captured::Stderr(data_b64.to_string()));
            }
            fn exit(&self, _id: &str, code: i32) {
                self.0.lock().unwrap().push(Captured::Exit(code));
            }
        }

        impl Collector {
            fn stdout_lines(&self) -> Vec<String> {
                self.0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|captured| match captured {
                        Captured::Stdout(data_b64) => {
                            Some(String::from_utf8(b64_decode(data_b64).unwrap()).unwrap())
                        }
                        _ => None,
                    })
                    .collect()
            }
            fn stderr_text(&self) -> String {
                self.0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|captured| match captured {
                        Captured::Stderr(data_b64) => {
                            Some(String::from_utf8(b64_decode(data_b64).unwrap()).unwrap())
                        }
                        _ => None,
                    })
                    .collect()
            }
            fn exits(&self) -> Vec<Captured> {
                self.0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|captured| matches!(captured, Captured::Exit(_)))
                    .cloned()
                    .collect()
            }
        }

        fn env_map(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect()
        }

        // ----- registry validation -----

        #[test]
        fn registry_add_requires_an_absolute_command_path() {
            let env = env_map(&[]);
            assert!(
                validate_mcp_registry_add("srv", &test_path("mcp-server"), &[], &env, None)
                    .is_ok()
            );
            for bad in ["mcp-server", "./mcp-server", "bin/mcp-server"] {
                let err = validate_mcp_registry_add("srv", bad, &[], &env, None)
                    .expect_err("relative command must be rejected");
                assert!(err.contains("absolute path"), "{bad}: {err}");
            }
            // The empty command is its own (shape) error.
            assert!(validate_mcp_registry_add("srv", "", &[], &env, None).is_err());
            let err = validate_mcp_registry_add("srv", &test_path("env"), &[], &env, Some("relative"))
                .expect_err("relative cwd must be rejected");
            assert!(err.contains("cwd"), "{err}");
        }

        #[test]
        fn registry_add_validates_name_args_and_env_shape() {
            let env = env_map(&[]);
            assert!(validate_mcp_registry_add("bad name", &test_path("x"), &[], &env, None).is_err());
            assert!(validate_mcp_registry_add("", &test_path("x"), &[], &env, None).is_err());
            let too_many_args: Vec<String> = (0..=MAX_MCP_ARGS)
                .map(|index| format!("--flag{index}"))
                .collect();
            assert!(
                validate_mcp_registry_add("srv", &test_path("x"), &too_many_args, &env, None).is_err()
            );
            assert!(validate_mcp_registry_add(
                "srv",
                &test_path("x"),
                &[],
                &env_map(&[("BAD=KEY", "v")]),
                None
            )
            .is_err());
            assert!(validate_mcp_registry_add(
                "srv",
                &test_path("x"),
                &[],
                &env_map(&[("k", &"v".repeat(MAX_MCP_ENV_VALUE_BYTES + 1))]),
                None
            )
            .is_err());
        }

        #[test]
        fn command_sha256_and_descriptor_bind_the_confirmed_content() {
            let env = env_map(&[("A", "1")]);
            let entry =
                validate_mcp_registry_add("srv", &test_path("mcp"), &["--flag".to_string()], &env, None)
                    .unwrap();
            assert_eq!(entry.command_sha256, mcp_command_sha256(&test_path("mcp")));
            assert_eq!(entry.command_sha256.len(), 64);
            let base = mcp_server_descriptor(&entry);
            assert_eq!(base, mcp_server_descriptor(&entry));
            let mut other_name = entry.clone();
            other_name.name = "other".to_string();
            assert_ne!(base, mcp_server_descriptor(&other_name));
            let mut other_command = entry.clone();
            other_command.command = "/bin/other".to_string();
            assert_ne!(base, mcp_server_descriptor(&other_command));
            let mut other_args = entry.clone();
            other_args.args = vec!["--two".to_string()];
            assert_ne!(base, mcp_server_descriptor(&other_args));
            let mut other_env = entry.clone();
            other_env.env = env_map(&[("A", "2")]);
            assert_ne!(base, mcp_server_descriptor(&other_env));
            let mut other_cwd = entry.clone();
            other_cwd.cwd = Some("/tmp".to_string());
            assert_ne!(base, mcp_server_descriptor(&other_cwd));
        }

        /// issue #16 W8-07: an MCP server process is not handed the
        /// credential-shaped variables of the omtn process's environment.
        #[test]
        fn inherited_env_withholds_credentials_and_keeps_what_a_server_needs() {
            let private = |name: &str, value: &str| mcp_inherited_env_is_private(name, value);
            // Named like a credential.
            for name in [
                "GITHUB_TOKEN",
                "GH_TOKEN",
                "NODE_AUTH_TOKEN",
                "NPM_TOKEN",
                "HUGGING_FACE_HUB_TOKEN",
                "AWS_SESSION_TOKEN",
                "github_token",
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "DASHSCOPE_API_KEY",
                "APIKEY",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_ACCESS_KEY_ID",
                "SIGNING_KEY",
                "ENCRYPTION_KEY",
                "GOOGLE_CLOUD_KEYFILE_JSON",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "AZURE_CLIENT_SECRET",
                "DATABASE_PASSWORD",
                "MYSQL_PWD",
                "DB_PASS",
                "SUDO_PASS",
                "WALLET_PASSPHRASE",
                "SSH_AUTH_SOCK",
                "SSH_AGENT_PID",
                "GPG_AGENT_INFO",
                "NETRC",
                "GITHUB_PAT",
                "STRIPE_SECRET",
            ] {
                assert!(private(name, "x"), "{name} must be withheld");
            }
            // Run together without separators, or camelCase (review round 3 ⑧).
            for name in [
                "PGPASSWORD",
                "MYSQLPASSWORD",
                "DBPASSWD",
                "WALLETPASSPHRASE",
                "CLIENTSECRET",
                "JWTTOKEN",
                "serviceApiKey",
                "awsSecretAccessKey",
                "GOOGLE_APPLICATION_CREDENTIALS_JSON",
                "MYAPP_SESSION_COOKIE",
                "AUTH_COOKIE",
                "COOKIE",
                "COOKIES",
            ] {
                assert!(private(name, "x"), "{name} must be withheld");
            }
            // omt's own process plumbing.
            for name in [
                "OMT_DIR",
                "OMT_LAUNCHED_BY",
                "OMT_TAKEOVER_WORKER_FD",
                "OMT_DB_URL",
                "OMTC_WS_PROXY",
                "DANGER_ACCEPT_INVALID_CERTS",
            ] {
                assert!(private(name, ""), "{name} must be withheld");
            }
            // A URL with a login, whatever the variable is called.
            for (name, value) in [
                ("DATABASE_URL", "postgres://app:s3cret@db.internal:5432/prod"),
                ("REDIS_URL", "redis://:password@cache.internal/0"),
                ("SENTRY_DSN", "https://9f3a@sentry.internal/42"),
                ("HTTPS_PROXY", "http://alice:hunter2@proxy.corp:8080"),
                ("GIT_ASKPASS_HELPER", "ssh://git@internal/repo and more"),
                ("NOTES", "see https://user:pw@x.test/a and http://y.test/b"),
                ("AMQP_URI", "amqps://a:b@"),
            ] {
                assert!(private(name, value), "{name} with a login must be withheld");
            }
            // A credential in a `name=value` field of the value.
            for (name, value) in [
                (
                    "AZURE_STORAGE_CONNECTION_STRING",
                    "DefaultEndpointsProtocol=https;AccountName=store;AccountKey=QmFzZTY0PT0=;EndpointSuffix=core.windows.net",
                ),
                ("CONN_STR", "Host=db.internal;Username=app;Password=s3cret;Database=prod"),
                (
                    "SQLCONN",
                    "Server=db.internal;Database=prod;User Id=app;Password=s3cret;Encrypt=yes",
                ),
                ("QUEUE_URL", "https://queue.internal/v1?access_token=eyJhbGciOi"),
                ("BLOB_SAS", "https://store.blob.core.windows.net/c?sv=2024&sig=QmFzZTY0"),
                ("OAUTH", "client_id=app&client_secret=s3cret&grant_type=x"),
                ("NOTE", "api_key=abc"),
                // However the field name is spelled.
                (
                    "AZURE_SAS",
                    "BlobEndpoint=https://acct.blob.core.windows.net/;SharedAccessSignature=sv=2021-06-08&ss=b",
                ),
                ("API_URL", "https://api.example.com/v1/export?x-api-key=ak-live-123&format=json"),
                (
                    "SIGNED_URL",
                    "https://bucket.s3.amazonaws.com/obj?X-Amz-Credential=ASI%2F20261124&X-Amz-Signature=abc",
                ),
                ("GIT_REMOTE", "service=user.git;private_key=/home/alice/.ssh/id_ed25519"),
                ("NOTE", "token=abc"),
            ] {
                assert!(private(name, value), "{name} with a credential field must be withheld");
            }
            // The ordinary session environment a server needs to run.
            for (name, value) in [
                ("PATH", "/usr/local/bin:/usr/bin"),
                ("HOME", "/home/alice"),
                ("USER", "alice"),
                ("LOGNAME", "alice"),
                ("SHELL", "/bin/bash"),
                ("TMPDIR", "/tmp"),
                ("LANG", "zh_CN.UTF-8"),
                ("LC_ALL", "C.UTF-8"),
                ("PWD", "/home/alice/project"),
                ("OLDPWD", "/home/alice"),
                ("http_proxy", "http://127.0.0.1:7890"),
                ("HTTPS_PROXY", "http://127.0.0.1:7890"),
                ("ALL_PROXY", "socks5://127.0.0.1:7891"),
                ("NO_PROXY", "localhost,.internal"),
                ("SSL_CERT_FILE", "/etc/ssl/corp-ca.pem"),
                ("NODE_EXTRA_CA_CERTS", "/etc/ssl/corp-ca.pem"),
                ("REQUESTS_CA_BUNDLE", "/etc/ssl/corp-ca.pem"),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("XDG_CONFIG_HOME", "/home/alice/.config"),
                ("XDG_SESSION_TYPE", "wayland"),
                ("DISPLAY", ":0"),
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
                ("XAUTHORITY", "/run/user/1000/xauth"),
                ("NVM_DIR", "/home/alice/.nvm"),
                ("CARGO_HOME", "/home/alice/.cargo"),
                ("GOPATH", "/home/alice/go"),
                ("JAVA_HOME", "/usr/lib/jvm/java-21"),
                ("ANDROID_HOME", "/opt/android-sdk"),
                ("VIRTUAL_ENV", "/home/alice/.venv"),
                ("PYTHONPATH", "/opt/lib"),
                ("PYTHON_KEYRING_BACKEND", "keyring.backends.null"),
                ("PIP_INDEX_URL", "https://pypi.tuna.tsinghua.edu.cn/simple"),
                ("UV_INDEX_URL", "https://pypi.tuna.tsinghua.edu.cn/simple"),
                ("NPM_CONFIG_REGISTRY", "https://registry.npmmirror.com"),
                ("TERM", "xterm-256color"),
                ("KEYBOARD_LAYOUT", "us"),
                ("KEYCLOAK_URL", "https://sso.corp"),
                ("BYPASS_PROXY_CHECK", "1"),
                ("PATTERN", "x"),
                ("AWS_REGION", "cn-north-1"),
                ("AWS_PROFILE", "default"),
                ("GOOGLE_CLOUD_PROJECT", "demo"),
                ("DATABASE_HOST", "db.internal"),
                ("DATABASE_URL", "postgres://db.internal:5432/prod"),
                ("DOCKER_HOST", "unix:///var/run/docker.sock"),
                ("KUBECONFIG", "/home/alice/.kube/config"),
                ("PATTERN_MATCHES", "no@email.test"),
                ("SENTRY_DSN", "https://sentry.internal/42"),
            ] {
                assert!(!private(name, value), "{name} must be passed on");
            }
            // SESSION is not a credential word by itself (review round 3 ⑧):
            // only a specific credential is withheld.
            for (name, value) in [
                ("XDG_SESSION_TYPE", "wayland"),
                ("XDG_SESSION_ID", "2"),
                ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
                ("GDMSESSION", "gnome"),
                ("DESKTOP_SESSION", "gnome"),
                ("OLDPWD", "/home/alice"),
                ("BYPASS_PROXY_CHECK", "1"),
                ("KEYBOARD_LAYOUT", "us"),
                ("KEYCLOAK_URL", "https://sso.corp/.well-known/openid-configuration"),
                ("GIT_ASKPASS", "/usr/bin/askpass"),
                // A query that merely mentions these words is not a credential.
                ("OAUTH_META", "token_type=bearer&token_url=https://sso.corp/token"),
                ("CONFIG_URL", "https://design.example.com/?design=x"),
                ("NOTE", "the password= field is documented elsewhere; see page 3"),
                // JVM options are not `name=value` fields: the same variable
                // carries the proxy and trust-store settings a server needs.
                ("JAVA_TOOL_OPTIONS", "-Dhttp.proxyHost=127.0.0.1 -Dhttp.proxyPort=7890"),
                (
                    "JAVA_TOOL_OPTIONS",
                    "-Djavax.net.ssl.trustStore=/etc/ssl/ca.jks -Djavax.net.ssl.trustStorePassword=changeit",
                ),
            ] {
                assert!(!private(name, value), "{name} must be passed on");
            }
        }

        /// issue #16, review round 4 ⑨: a connection string is often written
        /// with a space after each separator — `…; AccountKey=…` — and
        /// carries the same credential as `…;AccountKey=…`, but reached the
        /// MCP server: the field began with the space, and a field name is a
        /// bare identifier. Whitespace after a separator, or at the start of
        /// the value, is skipped before the field is read.
        #[test]
        fn connection_string_field_may_start_with_whitespace() {
            let private = |name: &str, value: &str| mcp_inherited_env_is_private(name, value);
            let with_credential = [
                (
                    "AZURE_STORAGE_CONNECTION_STRING",
                    "DefaultEndpointsProtocol=https; AccountName=store; AccountKey=QmFzZTY0PT0=; EndpointSuffix=core.windows.net",
                ),
                ("CONN_STR", "Host=db.internal; Username=app; Password=s3cret; Database=prod"),
                ("CONN_STR", "Host=db.internal;\tUsername=app;\tPassword=s3cret"),
                ("CONN_STR", "Host=db.internal;\nUsername=app;\nPassword=s3cret"),
                ("CONN_STR", "Server=db.internal, User Id=app, Password=s3cret"),
                ("CONN_STR", "  Password=s3cret"),
            ];
            let passed_on: Vec<String> = with_credential
                .iter()
                .filter(|(name, value)| !private(name, value))
                .map(|(name, value)| format!("{name}={value:?}"))
                .collect();
            assert!(
                passed_on.is_empty(),
                "credential fields after whitespace were passed on: {passed_on:#?}"
            );
            // Whitespace is not a separator: prose that merely mentions a
            // credential word is still not a field, and JVM options are still
            // not fields.
            for (name, value) in [
                ("NOTE", "see the docs; the password= field is documented elsewhere"),
                ("NOTE", "the password= field is documented elsewhere; see page 3"),
                (
                    "NOTE",
                    "curl -H 'Authorization: Bearer x'; the access_token= value is printed",
                ),
                (
                    "JAVA_TOOL_OPTIONS",
                    "  -Djavax.net.ssl.trustStore=/etc/ssl/ca.jks -Djavax.net.ssl.trustStorePassword=changeit",
                ),
            ] {
                assert!(!private(name, value), "{name} must be passed on");
            }
        }

        /// issue #16 W8-07: the child command is told to drop exactly the
        /// withheld variables and nothing else; the entry's own `env` is set
        /// afterwards, so an explicit value wins over the filter.
        #[test]
        fn mcp_child_environment_drops_the_private_variables_and_keeps_explicit_ones() {
            use std::collections::BTreeMap;
            use std::ffi::OsString;
            let parent = |name: &str, value: &str| (OsString::from(name), OsString::from(value));
            let mut command = tokio::process::Command::new("/bin/true");
            let explicit: BTreeMap<String, String> = [
                ("REGION".to_string(), "cn".to_string()),
                // Re-added on purpose by the user: applied after the filter.
                ("GH_TOKEN".to_string(), "explicit".to_string()),
            ]
            .into_iter()
            .collect();
            mcp_apply_env(
                &mut command,
                [
                    parent("PATH", "/usr/bin"),
                    parent("HOME", "/home/alice"),
                    parent("HTTPS_PROXY", "http://127.0.0.1:7890"),
                    parent("GH_TOKEN", "ghp_from_the_shell"),
                    parent("AWS_SECRET_ACCESS_KEY", "wJalr"),
                    parent("DATABASE_URL", "postgres://app:pw@db/prod"),
                    parent("OMT_DIR", "/opt/omt"),
                    parent("PWD", "/home/alice/project"),
                ],
                &explicit,
            );
            let env: BTreeMap<String, Option<String>> = command
                .as_std()
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            assert_eq!(
                env,
                [
                    ("AWS_SECRET_ACCESS_KEY".to_string(), None),
                    ("DATABASE_URL".to_string(), None),
                    ("GH_TOKEN".to_string(), Some("explicit".to_string())),
                    ("OMT_DIR".to_string(), None),
                    ("REGION".to_string(), Some("cn".to_string())),
                ]
                .into_iter()
                .collect()
            );
        }

        /// issue #16, P3 review ⑤: joining with separators cannot tell
        /// configurations apart once an element contains a separator. And an
        /// ordinary registration must keep its descriptor across versions,
        /// or every unchanged re-registration would ask once more.
        #[test]
        fn descriptor_separates_configurations_that_differ_only_in_element_boundaries() {
            // Built directly: no path validation, so the case runs anywhere.
            let with = |args: &[&str], env: &[(&str, &str)], command: &str, cwd: Option<&str>| McpServerEntry {
                name: "srv".to_string(),
                command: command.to_string(),
                args: args.iter().map(|a| a.to_string()).collect(),
                env: env_map(env),
                cwd: cwd.map(str::to_string),
                command_sha256: String::new(),
            };
            let none = None;
            // No argument is not an empty argument; no cwd is not an empty cwd.
            let no_args = with(&[], &[], "/bin/mcp", none);
            let empty_arg = with(&[""], &[], "/bin/mcp", none);
            assert_ne!(mcp_server_descriptor(&no_args), mcp_server_descriptor(&empty_arg));
            let mut empty_cwd = no_args.clone();
            empty_cwd.cwd = Some(String::new());
            assert_ne!(mcp_server_descriptor(&no_args), mcp_server_descriptor(&empty_cwd));
            // ["a", "b"] vs ["a<US>b"]
            let two_args = with(&["a", "b"], &[], "/bin/mcp", none);
            let one_arg = with(&["a\u{2}b"], &[], "/bin/mcp", none);
            assert_ne!(mcp_server_descriptor(&two_args), mcp_server_descriptor(&one_arg));
            // {"A": "1", "B": "2"} vs {"A": "1<US>B=2"}
            let two_vars = with(&[], &[("A", "1"), ("B", "2")], "/bin/mcp", none);
            let one_var = with(&[], &[("A", "1\u{2}B=2")], "/bin/mcp", none);
            assert_ne!(mcp_server_descriptor(&two_vars), mcp_server_descriptor(&one_var));
            // A command holding the former field separator shifting what follows it.
            let shifted_command = with(&[], &[], "/bin/mcp\u{1}--flag", none);
            let flag_arg = with(&["--flag"], &[], "/bin/mcp", none);
            assert_ne!(
                mcp_server_descriptor(&shifted_command),
                mcp_server_descriptor(&flag_arg)
            );
            // Still stable, and still different for every ordinary change.
            assert_eq!(mcp_server_descriptor(&one_arg), mcp_server_descriptor(&one_arg));
            let mut other = one_arg.clone();
            other.cwd = Some("/tmp".to_string());
            assert_ne!(mcp_server_descriptor(&one_arg), mcp_server_descriptor(&other));
            // An ordinary entry hashes the structured text, not the old join.
            let entry = with(&["--flag", "x y"], &[("A", "1"), ("B", "2")], "/bin/mcp", Some("/tmp/ws"));
            let joined = "srv\u{1}/bin/mcp\u{1}--flag\u{2}x y\u{1}A=1\u{2}B=2\u{1}/tmp/ws";
            assert_ne!(
                mcp_server_descriptor(&entry),
                super::super::sha256_hex(joined.as_bytes())
            );
        }

        #[test]
        fn registry_round_trips_through_json() {
            let mut registry = McpRegistry::default();
            registry.set(
                validate_mcp_registry_add(
                    "b-server",
                    &test_path("b"),
                    &["--stdio".to_string()],
                    &env_map(&[("MCP_MODE", "stdio")]),
                    Some(&test_path("workspace")),
                )
                .unwrap(),
            );
            registry.set(
                validate_mcp_registry_add("a-server", &test_path("a"), &[], &env_map(&[]), None)
                    .unwrap(),
            );
            let bytes = registry.to_json_bytes().unwrap();
            let mut back = McpRegistry::from_json_bytes(&bytes).unwrap();
            assert_eq!(back, registry);
            assert_eq!(back.entries()[0].name, "a-server");
            assert_eq!(back.entries().len(), 2);
            assert!(back.remove("a-server").is_some());
            assert_eq!(back.len(), 1);
            assert!(McpRegistry::from_json_bytes(b"not json").is_err());
        }

        // ----- send-line validation -----

        #[test]
        fn send_line_rejects_embedded_newline_empty_and_oversize() {
            assert!(validate_mcp_line("{\"jsonrpc\":\"2.0\"}").is_ok());
            let err =
                validate_mcp_line("first\nsecond").expect_err("embedded \\n must be rejected");
            assert!(err.contains("rejects embedded newlines"), "{err}");
            assert!(validate_mcp_line("").is_err());
            let err = validate_mcp_line(&"x".repeat(MAX_MCP_LINE_BYTES + 1)).expect_err("oversize");
            assert!(err.contains("too large"), "{err}");
        }

        // ----- driver (real child processes, stdlib only) -----

        async fn wait_for_exit(events: &Collector) -> Vec<Captured> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let exits = events.exits();
                if !exits.is_empty() {
                    return exits;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "no :exit within budget; captured: {:?}",
                    events.0.lock().unwrap()
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }

        /// The §5.3 discipline: spawn → frames on stdout, chunks on stderr,
        /// and EXACTLY ONE :exit with the real code, after which the instance
        /// is gone from the table.
        #[cfg(unix)]
        #[tokio::test]
        async fn spawn_streams_frames_and_emits_exactly_one_exit() {
            let events = Collector::default();
            let table = Arc::new(McpInstanceTable::default());
            let entry = validate_mcp_registry_add(
                "sh-server",
                "/bin/sh",
                &[
                    "-c".to_string(),
                    "printf 'one\\ntwo\\n'; printf 'boom' >&2; exit 7".to_string(),
                ],
                &env_map(&[]),
                None,
            )
            .unwrap();
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "owner-a", "inst-exit",
            )
            .await
            .expect("spawn");
            let exits = wait_for_exit(&events).await;
            assert_eq!(
                exits,
                vec![Captured::Exit(7)],
                "exactly one exit, real code"
            );
            assert_eq!(events.stdout_lines(), vec!["one", "two"]);
            assert!(events.stderr_text().contains("boom"));
            // The exit task also cleans the table.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(table.get("owner-a", "inst-exit").is_none());
            assert!(table.list_for("owner-a").is_empty());
        }

        /// send writes exactly one newline-terminated frame; a cat process
        /// echoes it back as one stdout line.
        #[cfg(unix)]
        #[tokio::test]
        async fn send_round_trips_one_frame_through_a_live_instance() {
            let events = Collector::default();
            let table = Arc::new(McpInstanceTable::default());
            let entry =
                validate_mcp_registry_add("cat-server", "/bin/cat", &[], &env_map(&[]), None)
                    .unwrap();
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "owner-a", "inst-cat",
            )
            .await
            .expect("spawn");
            mcp_send_line(&table, "owner-a", "inst-cat", "{\"jsonrpc\":\"2.0\",\"id\":1}")
                .await
                .expect("send");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !events.stdout_lines().iter().any(|l| l.contains("\"id\":1")) {
                assert!(std::time::Instant::now() < deadline, "echo never arrived");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(
                mcp_send_line(&table, "owner-a", "inst-cat", "a\nb").await.is_err(),
                "embedded newline is refused even on a live instance"
            );
            mcp_close_instance(&table, "owner-a", "inst-cat").await.expect("close");
            let exits = wait_for_exit(&events).await;
            assert_eq!(exits.len(), 1, "close still produces exactly one exit");
            assert!(mcp_send_line(&table, "owner-a", "inst-cat", "late").await.is_err());
        }

        /// Issue #18: ownership is the FULL (owner, instance_id) pair. Two
        /// profiles may use the same renderer id, and a lookup/close/list
        /// under one owner must never reach the other's process. The default
        /// profile participates exactly like any other owner (no empty
        /// prefix that would match everything).
        #[cfg(unix)]
        #[tokio::test]
        async fn instances_are_owned_by_full_key_not_a_prefix() {
            let events = Collector::default();
            let table = Arc::new(McpInstanceTable::default());
            let entry = validate_mcp_registry_add(
                "sleep-server",
                "/bin/sh",
                &["-c".to_string(), "sleep 30".to_string()],
                &env_map(&[]),
                None,
            )
            .unwrap();
            let long_id = "x".repeat(128);
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "default",
                &long_id,
            )
            .await
            .expect("default spawn with a 128-char id");
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "p_other",
                &long_id,
            )
            .await
            .expect("same renderer id under another owner");
            assert_eq!(table.list_for("default").len(), 1);
            assert_eq!(table.list_for("p_other").len(), 1);
            assert!(table.list_for("").is_empty(), "no empty-owner wildcard");
            assert_eq!(table.list_for("default")[0].instance_id, long_id);
            // Cross-owner send/close must not reach the other process.
            assert!(mcp_send_line(&table, "p_other", &"y".repeat(128), "{}")
                .await
                .is_err());
            assert!(mcp_close_instance(&table, "p_other", &"y".repeat(128))
                .await
                .is_err());
            assert_eq!(table.list_for("default").len(), 1);
            mcp_close_instance(&table, "default", &long_id)
                .await
                .expect("close own instance");
            assert!(table.list_for("default").is_empty());
            assert_eq!(table.list_for("p_other").len(), 1);
            mcp_close_instance(&table, "p_other", &long_id)
                .await
                .expect("cleanup");
        }

        /// close kills the child (exit code -1 on unix signal death) and
        /// clears the table entry immediately.
        #[cfg(unix)]
        #[tokio::test]
        async fn close_kills_and_cleans_up() {
            let events = Collector::default();
            let table = Arc::new(McpInstanceTable::default());
            let entry = validate_mcp_registry_add(
                "sleep-server",
                "/bin/sh",
                &["-c".to_string(), "sleep 30".to_string()],
                &env_map(&[]),
                None,
            )
            .unwrap();
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "owner-a", "inst-sleep",
            )
            .await
            .expect("spawn");
            assert_eq!(table.list_for("owner-a").len(), 1);
            mcp_close_instance(&table, "owner-a", "inst-sleep")
                .await
                .expect("close");
            assert!(table.get("owner-a", "inst-sleep").is_none());
            assert!(mcp_close_instance(&table, "owner-a", "inst-sleep").await.is_err());
            let exits = wait_for_exit(&events).await;
            assert_eq!(exits.len(), 1);
            assert_eq!(exits[0], Captured::Exit(-1), "killed, no natural code");
        }

        /// A missing executable fails the spawn itself — no events, no
        /// instance, because no process ever existed. Duplicate instance
        /// ids are refused atomically.
        #[cfg(unix)]
        #[tokio::test]
        async fn spawn_failure_rejects_without_events_and_duplicate_ids_are_refused() {
            let events = Collector::default();
            let table = Arc::new(McpInstanceTable::default());
            let entry = validate_mcp_registry_add(
                "ghost-server",
                "/nonexistent/omt-mcp-test-server",
                &[],
                &env_map(&[]),
                None,
            )
            .unwrap();
            let err = mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &entry,
                "owner-a", "inst-ghost",
            )
            .await
            .expect_err("missing executable must fail");
            assert!(err.contains("spawn"), "{err}");
            assert!(events.0.lock().unwrap().is_empty());
            assert!(table.list_for("owner-a").is_empty());
            let ok_entry =
                validate_mcp_registry_add("srv", "/bin/cat", &[], &env_map(&[]), None).unwrap();
            mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &ok_entry,
                "owner-a",
                "inst-dup",
            )
            .await
            .expect("first spawn");
            let err = mcp_spawn(
                Arc::new(events.clone()) as Arc<dyn McpEvents>,
                table.clone(),
                &ok_entry,
                "owner-a",
                "inst-dup",
            )
            .await
            .expect_err("duplicate id");
            assert!(err.contains("already in use"), "{err}");
            mcp_close_instance(&table, "owner-a", "inst-dup")
                .await
                .expect("cleanup");
        }

        /// A close reserves the owner+id until the waiter has emitted the
        /// old process's `:exit`; a stale waiter must not release it.
        #[test]
        fn close_reserves_the_id_until_the_exit_is_emitted() {
            fn instance() -> std::sync::Arc<McpInstance> {
                std::sync::Arc::new(McpInstance {
                    server_name: "test".into(),
                    stdin: tokio::sync::Mutex::new(None),
                    kill: std::sync::Mutex::new(None),
                })
            }
            let table = McpInstanceTable::default();
            let first = instance();
            table
                .insert_checked("owner-a", "inst-1", std::sync::Arc::clone(&first))
                .unwrap();
            let closed = table.begin_close("owner-a", "inst-1").expect("closed");
            assert!(std::sync::Arc::ptr_eq(&closed, &first));
            assert!(table.get("owner-a", "inst-1").is_none());
            let err = table
                .insert_checked("owner-a", "inst-1", instance())
                .expect_err("the id is still reserved");
            assert!(err.contains("shutting down"), "{err}");
            let mut emitted = 0;
            assert!(!table.finish_if_same("owner-a", "inst-1", &instance(), || emitted += 1));
            assert_eq!(emitted, 0, "a stale waiter emits nothing");
            assert!(table.finish_if_same("owner-a", "inst-1", &first, || emitted += 1));
            assert_eq!(emitted, 1);
            table
                .insert_checked("owner-a", "inst-1", instance())
                .expect("the id is free again");
        }
    }
}

// ---------- shared validators ----------

/// Charset shared by secret names and request ids (they become store keys,
/// confirm fields, and event-name fragments).
fn valid_key(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Name shape check for commands that reference (not store) a secret.
pub fn valid_secret_name(name: &str) -> bool {
    valid_key(name, MAX_SECRET_NAME_LEN)
}

/// RFC 7230 token subset — enough for the header names this surface takes.
fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_HEADER_NAME_LEN
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .map_err(|e| format!("b64: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(allowed: &[&str]) -> AgentSecret {
        AgentSecret {
            value: "sk-test-value".to_string(),
            allowed_origins: allowed.iter().map(|s| s.to_string()).collect(),
        }
    }

    // ----- origins -----

    #[test]
    fn normalize_origin_drops_path_and_default_port() {
        assert_eq!(
            normalize_origin("https://api.example.com/v1#frag").unwrap(),
            "https://api.example.com"
        );
        assert_eq!(
            normalize_origin("https://api.example.com:443/").unwrap(),
            "https://api.example.com"
        );
        assert_eq!(
            normalize_origin("http://127.0.0.1:8080/x").unwrap(),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn normalize_origin_rejects_non_http_and_credentialed_input() {
        assert!(normalize_origin("ftp://example.com").is_err());
        assert!(normalize_origin("https://user:pw@example.com").is_err());
        assert!(normalize_origin("https://").is_err());
        assert!(normalize_origin("").is_err());
    }

    #[test]
    fn origin_pin_matches_only_confirmed_origins() {
        let sec = secret(&["https://api.example.com", "https://other.example:8443"]);
        let ok: url::Url = "https://api.example.com/v1/messages".parse().unwrap();
        let ok_port: url::Url = "https://other.example:8443/x".parse().unwrap();
        let default_port: url::Url = "https://api.example.com:443/v1".parse().unwrap();
        let wrong_host: url::Url = "https://api.example.com.evil/x".parse().unwrap();
        let wrong_port: url::Url = "https://api.example.com:8443/x".parse().unwrap();
        assert!(origin_allowed(&ok, &sec));
        assert!(origin_allowed(&ok_port, &sec));
        assert!(origin_allowed(&default_port, &sec));
        assert!(!origin_allowed(&wrong_host, &sec));
        assert!(!origin_allowed(&wrong_port, &sec));
    }

    // ----- scheme mapping -----

    #[test]
    fn secret_header_maps_known_schemes() {
        assert_eq!(
            secret_header("bearer", "sk-1").unwrap(),
            ("authorization".to_string(), "Bearer sk-1".to_string())
        );
        assert_eq!(
            secret_header("x-api-key", "sk-1").unwrap(),
            ("x-api-key".to_string(), "sk-1".to_string())
        );
        assert_eq!(
            secret_header("x-custom-auth", "sk-1").unwrap(),
            ("x-custom-auth".to_string(), "sk-1".to_string())
        );
    }

    #[test]
    fn secret_header_rejects_invalid_or_managed_header_names() {
        assert!(secret_header("bad header", "v").is_err());
        assert!(secret_header("", "v").is_err());
        assert!(secret_header("Host", "v").is_err());
        assert!(secret_header("content-length", "v").is_err());
        assert!(secret_header("transfer-encoding", "v").is_err());
    }

    // ----- secret set validation -----

    #[test]
    fn validate_secret_set_normalizes_and_dedupes_origins() {
        let out = validate_secret_set(
            "openai-main",
            "sk-abc",
            &[
                "https://api.example.com/v1".to_string(),
                "https://api.example.com:443".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            out.allowed_origins,
            vec!["https://api.example.com".to_string()]
        );
    }

    #[test]
    fn validate_secret_set_rejects_bad_names_values_and_origins() {
        assert!(validate_secret_set("", "v", &["https://a.test".into()]).is_err());
        assert!(validate_secret_set("has space", "v", &["https://a.test".into()]).is_err());
        assert!(validate_secret_set("ok", "", &["https://a.test".into()]).is_err());
        assert!(validate_secret_set(
            "ok",
            &"x".repeat(MAX_SECRET_VALUE_BYTES + 1),
            &["https://a.test".into()]
        )
        .is_err());
        assert!(validate_secret_set("ok", "v", &[]).is_err());
        assert!(validate_secret_set(
            "ok",
            "v",
            &["https://a.test".to_string(), "https://a.test".to_string()]
        )
        .is_ok());
        let too_many: Vec<String> = (0..=MAX_ALLOWED_ORIGINS)
            .map(|i| format!("https://host{i}.test"))
            .collect();
        assert!(validate_secret_set("ok", "v", &too_many).is_err());
    }

    #[test]
    fn secret_descriptor_is_stable_and_sensitive_to_every_field() {
        let base = secret_descriptor("v1", &["https://a.test".to_string()]);
        assert_eq!(
            base,
            secret_descriptor("v1", &["https://a.test".to_string()])
        );
        assert_ne!(
            base,
            secret_descriptor("v2", &["https://a.test".to_string()])
        );
        assert_ne!(
            base,
            secret_descriptor("v1", &["https://b.test".to_string()])
        );
        assert_eq!(base.len(), 64);
    }

    // ----- store -----

    #[test]
    fn secret_store_round_trip_and_names_only_listing() {
        let mut store = SecretStore::default();
        store.set(
            "b-secret",
            AgentSecret {
                value: "v-b".to_string(),
                allowed_origins: vec!["https://b.test".to_string()],
            },
        );
        store.set(
            "a-secret",
            AgentSecret {
                value: "v-a".to_string(),
                allowed_origins: vec!["https://a.test".to_string()],
            },
        );
        // names(): sorted, and values are not part of the listing surface.
        assert_eq!(store.names(), vec!["a-secret", "b-secret"]);
        let bytes = store.to_json_bytes().unwrap();
        let mut back = SecretStore::from_json_bytes(&bytes).unwrap();
        assert_eq!(back, store);
        assert_eq!(back.get("a-secret").unwrap().value, "v-a");
        assert!(back.remove("missing").is_none());
        let removed = back.remove("a-secret").unwrap();
        assert_eq!(removed.value, "v-a");
        assert_eq!(back.names(), vec!["b-secret"]);
        assert!(SecretStore::from_json_bytes(b"not json").is_err());
    }

    // ----- HTTP request lifecycle -----

    #[test]
    fn http_request_table_releases_normal_completion_slot() {
        let table = HttpRequestTable::default();
        let _cancel = table.reserve("req-1", "main").expect("reserve request");
        assert_eq!(table.len(), 1);
        assert!(table.release("req-1", "main"));
        assert_eq!(table.len(), 0);
        // A completed request id can be reused after its driver released the
        // entry, while a duplicate remains rejected during execution.
        let _cancel = table.reserve("req-1", "main").expect("reuse request id");
        assert!(table.reserve("req-1", "main").is_err());
    }

    #[test]
    fn http_request_scope_isolates_identical_renderer_ids() {
        let table = HttpRequestTable::default();
        let _a = table.reserve_scoped("prof-a", "req-1", "win-a").expect("scope a");
        // Same renderer id in another scope is independent, not "in flight".
        let _b = table.reserve_scoped("prof-b", "req-1", "win-b").expect("scope b");
        // A scoped cancel only reaches its own entry.
        assert_eq!(table.cancel_scoped("prof-b", "req-1", "win-b"), HttpCancelResult::Cancelled);
        assert_eq!(table.cancel_scoped("prof-a", "req-1", "win-a"), HttpCancelResult::Cancelled);
        assert!(table.release_scoped("prof-a", "req-1", "win-a"));
        assert!(table.release_scoped("prof-b", "req-1", "win-b"));
        // The page-visible id limit is unchanged: the scope is native-only.
        let long = "a".repeat(MAX_SECRET_NAME_LEN + 1);
        assert!(table.reserve_scoped("prof-a", &long, "win-a").is_err());
    }

    #[test]
    fn http_request_table_cancel_is_idempotent_and_owner_bound() {
        let table = HttpRequestTable::default();
        let mut cancel_rx = table.reserve("req-1", "main").expect("reserve request");

        assert_eq!(table.cancel("req-1", "other"), HttpCancelResult::WrongOwner);
        assert!(matches!(
            cancel_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(table.cancel("req-1", "main"), HttpCancelResult::Cancelled);
        assert_eq!(
            table.cancel("req-1", "main"),
            HttpCancelResult::AlreadyCancelled
        );
        assert_eq!(cancel_rx.try_recv(), Ok(()));

        // Only the recorded owner may release the slot, and cleanup after
        // the driver has already released it is an idempotent no-op.
        assert!(!table.release("req-1", "other"));
        assert!(table.release("req-1", "main"));
        assert!(!table.release("req-1", "main"));
        assert_eq!(table.cancel("req-1", "main"), HttpCancelResult::NotFound);
    }

    // ----- fetch validation -----

    fn fetch_req(url: &str) -> HttpFetchReq {
        HttpFetchReq {
            request_id: "req-1".to_string(),
            url: url.to_string(),
            method: "GET".to_string(),
            headers: std::collections::HashMap::new(),
            body_b64: None,
            secret_name: Some("s".to_string()),
            secret_scheme: Some("bearer".to_string()),
            headers_only: false,
        }
    }

    #[test]
    fn validate_fetch_enforces_the_origin_pin() {
        let sec = secret(&["https://api.example.com"]);
        let err = validate_fetch(fetch_req("https://evil.example/v1"), Some((&sec, "bearer")))
            .expect_err("origin outside the pin must be rejected");
        assert!(err.contains("not in the secret's allowed origins"), "{err}");
        validate_fetch(
            fetch_req("https://api.example.com/v1"),
            Some((&sec, "bearer")),
        )
        .expect("pinned origin must pass");
    }

    #[test]
    fn validate_fetch_rejects_shadowing_the_secret_header() {
        let sec = secret(&["https://api.example.com"]);
        let mut req = fetch_req("https://api.example.com/v1");
        req.headers
            .insert("Authorization".to_string(), "Bearer x".to_string());
        let err = validate_fetch(req, Some((&sec, "bearer")))
            .expect_err("page header must not shadow the secret header");
        assert!(
            err.contains("conflicts with the secret-attached header"),
            "{err}"
        );
    }

    #[test]
    fn validate_fetch_method_url_and_body_guards() {
        let sec = secret(&["https://a.test"]);
        let mut req = fetch_req("https://a.test/x");
        req.method = "TRACE".to_string();
        assert!(validate_fetch(req.clone(), Some((&sec, "bearer"))).is_err());
        let req = fetch_req("ftp://a.test/x");
        assert!(validate_fetch(req, Some((&sec, "bearer"))).is_err());
        let mut req = fetch_req("https://a.test/x");
        req.request_id = "bad id".to_string();
        assert!(validate_fetch(req, Some((&sec, "bearer"))).is_err());
        let mut req = fetch_req("https://a.test/x");
        req.body_b64 = Some(b64_encode(&vec![0u8; MAX_REQUEST_BODY_BYTES + 1]));
        let err = validate_fetch(req, Some((&sec, "bearer"))).unwrap_err();
        assert!(err.contains("body too large"), "{err}");
    }

    #[test]
    fn validate_fetch_rejects_managed_and_oversized_headers() {
        let sec = secret(&["https://a.test"]);
        let mut req = fetch_req("https://a.test/x");
        req.headers.insert("Host".to_string(), "evil".to_string());
        assert!(validate_fetch(req.clone(), Some((&sec, "bearer"))).is_err());
        let mut req = fetch_req("https://a.test/x");
        req.headers
            .insert("x-ok".to_string(), "v".repeat(MAX_HEADER_VALUE_BYTES + 1));
        assert!(validate_fetch(req, Some((&sec, "bearer"))).is_err());
    }

    #[test]
    fn validate_fetch_without_secret_keeps_the_mechanism_generic() {
        let spec = validate_fetch(fetch_req("https://anywhere.example/x"), None).unwrap();
        assert!(spec.secret_header.is_none());
    }

    // ----- driver (real sockets, std TcpListener mock servers — same style
    // as the shell_config reachability tests) -----

    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, PartialEq)]
    enum Captured {
        Chunk(String),
        Done(u16),
        Error(String),
    }

    #[derive(Default, Clone)]
    struct Collector(Arc<Mutex<Vec<Captured>>>);

    impl HttpFetchEvents for Collector {
        fn chunk(&self, _id: &str, data_b64: &str) {
            self.0
                .lock()
                .unwrap()
                .push(Captured::Chunk(data_b64.to_string()));
        }
        fn done(&self, _id: &str, status: u16, _headers: Vec<(String, String)>) {
            self.0.lock().unwrap().push(Captured::Done(status));
        }
        fn error(&self, _id: &str, message: &str) {
            self.0
                .lock()
                .unwrap()
                .push(Captured::Error(message.to_string()));
        }
    }

    impl Collector {
        fn chunks(&self) -> Vec<Captured> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|c| matches!(c, Captured::Chunk(_)))
                .cloned()
                .collect()
        }
        fn terminals(&self) -> Vec<Captured> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|c| !matches!(c, Captured::Chunk(_)))
                .cloned()
                .collect()
        }
    }

    fn decoded_body(events: &Collector) -> Vec<u8> {
        events
            .chunks()
            .iter()
            .flat_map(|c| match c {
                Captured::Chunk(b64) => b64_decode(b64).unwrap(),
                _ => Vec::new(),
            })
            .collect()
    }

    /// Minimal HTTP/1.1 responder bound to an ephemeral loopback port. The
    /// `respond` closure writes the raw response bytes (same style as the
    /// shell_config reachability tests — no extra dev-dependencies).
    struct MockServer {
        addr: std::net::SocketAddr,
    }

    fn spawn_server<F>(respond: F) -> MockServer
    where
        F: Fn(std::net::TcpStream, std::net::SocketAddr) + Send + Sync + 'static,
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock server addr");
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // Drain the request first: closing a socket with unread
                // request bytes sends a TCP RST that races the client's body
                // read (observed as "error decoding response body").
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                respond(stream, addr);
            }
        });
        MockServer { addr }
    }

    async fn drive(spec: ValidatedFetch, events: &Collector) {
        tokio::time::timeout(
            Duration::from_secs(10),
            drive_http_fetch(events, spec, omta_updater::http::EgressProxy::System),
        )
        .await
        .expect("driver must terminate within the test budget");
    }

    #[tokio::test]
    async fn cancellation_emits_one_error_and_releases_the_slot() {
        let table = std::sync::Arc::new(HttpRequestTable::default());
        let cancel_rx = table.reserve("req-1", "main").expect("reserve request");
        let events = Collector::default();
        let spec = validate_fetch(fetch_req("http://127.0.0.1:1/never"), None).unwrap();
        let driver_table = table.clone();
        let driver_events = events.clone();
        let driver = tokio::spawn(async move {
            drive_http_fetch_with_cancel(
                &driver_events,
                spec,
                cancel_rx,
                omta_updater::http::EgressProxy::System,
            )
            .await;
            driver_table.release("req-1", "main");
        });

        // Signal before yielding to the driver. The biased select in the
        // cancellable driver makes this deterministic even if connection
        // refusal happens to be immediately ready on the test host.
        assert_eq!(table.cancel("req-1", "main"), HttpCancelResult::Cancelled);
        driver.await.expect("driver task");
        assert_eq!(
            events.terminals(),
            vec![Captured::Error("request cancelled".to_string())]
        );
        assert_eq!(table.len(), 0, "completed cancellation releases the slot");
        assert_eq!(table.cancel("req-1", "main"), HttpCancelResult::NotFound);
    }

    #[tokio::test]
    async fn streams_chunks_then_exactly_one_done() {
        let body = "0".repeat(50_000);
        let body2 = "1".repeat(50_000);
        let full_len = body.len() + body2.len();
        let server = spawn_server(move |mut stream, _| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {full_len}\r\nX-Probe: yes\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(50));
            stream.write_all(body.as_bytes()).unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(50));
            stream.write_all(body2.as_bytes()).unwrap();
        });
        let events = Collector::default();
        let spec = validate_fetch(fetch_req(&format!("http://{}/v1", server.addr)), None).unwrap();
        drive(spec, &events).await;

        let out = decoded_body(&events);
        assert_eq!(out.len(), full_len, "body must arrive complete");
        assert!(out.starts_with(b"0000"), "body prefix");
        assert!(out.ends_with(b"1111"), "body suffix");
        for chunk in events.chunks() {
            match chunk {
                Captured::Chunk(b64) => assert!(
                    b64_decode(b64.as_str()).unwrap().len() <= CHUNK_EVENT_BYTES,
                    "chunk events must be sliced to CHUNK_EVENT_BYTES"
                ),
                _ => unreachable!(),
            }
        }
        assert_eq!(
            events.terminals(),
            vec![Captured::Done(200)],
            "exactly one terminal, and it is done"
        );
    }

    /// §5.1 hard boundary: redirect policy = none. A 3xx arrives as a plain
    /// response (status + Location header on :done) and the redirect target
    /// is never contacted.
    #[tokio::test]
    async fn redirects_are_not_followed() {
        let target_hits: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
        let target_hits_writer = target_hits.clone();
        let target = spawn_server(move |mut stream, _| {
            *target_hits_writer.lock().unwrap() += 1;
            let body = "should never be fetched";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
        });
        let target_addr = target.addr;
        let origin_server = spawn_server(move |mut stream, _| {
            let head = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
        });
        let events = Collector::default();
        let spec = validate_fetch(
            fetch_req(&format!("http://{}/v1", origin_server.addr)),
            None,
        )
        .unwrap();
        drive(spec, &events).await;

        assert_eq!(
            events.terminals(),
            vec![Captured::Done(302)],
            "3xx surfaces as the terminal status, never followed"
        );
        assert_eq!(*target_hits.lock().unwrap(), 0, "redirect target untouched");
        // Content-Length: 0 → no chunk events at all.
        assert!(events.chunks().is_empty());
    }

    #[tokio::test]
    async fn refused_connection_emits_exactly_one_error() {
        // Bind then drop: the port is closed and connect refuses quickly.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let events = Collector::default();
        let spec = validate_fetch(fetch_req(&format!("http://{addr}/v1")), None).unwrap();
        drive(spec, &events).await;
        let terminals = events.terminals();
        assert_eq!(terminals.len(), 1, "exactly one terminal: {terminals:?}");
        assert!(matches!(&terminals[0], Captured::Error(m) if m.contains("request failed")), "{terminals:?}");
    }

    /// The SSE watchdog: a server that sends headers and then goes silent
    /// must terminate the fetch (ws_proxy's half-open guard, http edition).
    #[tokio::test]
    async fn silent_stream_terminates_after_read_idle_timeout() {
        let server = spawn_server(move |mut stream, _| {
            let head =
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".to_string();
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
            // Park with the socket open: no body, no FIN.
            std::thread::sleep(Duration::from_secs(30));
        });
        let events = Collector::default();
        let spec = validate_fetch(fetch_req(&format!("http://{}/v1", server.addr)), None).unwrap();
        let started = std::time::Instant::now();
        drive(spec, &events).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "idle guard must fire well before the test budget"
        );
        let terminals = events.terminals();
        assert_eq!(terminals.len(), 1, "exactly one terminal: {terminals:?}");
        assert!(
            matches!(&terminals[0], Captured::Error(m) if m.contains("read idle timeout")),
            "expected idle-timeout error: {terminals:?}"
        );
    }

    /// The headers watchdog: a server that accepts the connection (TCP+TLS
    /// done) but never answers must NOT park the inflight slot forever — the
    /// JS-side 300s deadline cannot release the native slot.
    #[tokio::test]
    async fn silent_headers_terminate_after_headers_timeout() {
        let server = spawn_server(move |_stream, _| {
            // Accept + drain the request, then park without writing anything.
            std::thread::sleep(Duration::from_secs(30));
        });
        let events = Collector::default();
        let spec = validate_fetch(fetch_req(&format!("http://{}/v1", server.addr)), None).unwrap();
        let started = std::time::Instant::now();
        drive(spec, &events).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "headers guard must fire well before the test budget"
        );
        let terminals = events.terminals();
        assert_eq!(terminals.len(), 1, "exactly one terminal: {terminals:?}");
        assert!(
            matches!(&terminals[0], Captured::Error(m) if m.contains("response headers timeout")),
            "expected headers-timeout error: {terminals:?}"
        );
    }

    #[tokio::test]
    async fn oversized_response_terminates_with_error() {
        let body = vec![b'x'; MAX_RESPONSE_BYTES + 1];
        let len = body.len();
        let server = spawn_server(move |mut stream, _| {
            let head =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        let events = Collector::default();
        let spec = validate_fetch(fetch_req(&format!("http://{}/big", server.addr)), None).unwrap();
        drive(spec, &events).await;
        let terminals = events.terminals();
        assert_eq!(terminals.len(), 1, "exactly one terminal: {terminals:?}");
        assert!(
            matches!(&terminals[0], Captured::Error(m) if m.contains("response exceeded")),
            "expected size-cap error: {terminals:?}"
        );
    }

    #[test]
    fn client_builder_never_follows_redirects() {
        // Logic-level pin alongside the socket test above: the builder we
        // hand every fetch is constructed with Policy::none() in this module
        // (asserted textually so a refactor cannot silently drop it).
        let source = include_str!("omtn_agent.rs");
        assert!(source.contains("reqwest::redirect::Policy::none()"));
        http_fetch_client(&omta_updater::http::EgressProxy::System).expect("client must build");
    }

    // ----- §5.2 fs (tempdir-backed; tempfile is a dev-dependency of both
    // shells, and these run wherever omtn_agent.rs compiles) -----

    use std::path::{Path, PathBuf};

    fn grant_for(dir: &Path, mode: FsGrantMode) -> FsGrant {
        FsGrant {
            path: dir.canonicalize().unwrap().to_string_lossy().into_owned(),
            mode,
        }
    }

    fn workspace() -> (tempfile::TempDir, FsGrant) {
        let dir = tempfile::tempdir().expect("workspace");
        let grant = grant_for(dir.path(), FsGrantMode::ReadWrite);
        (dir, grant)
    }

    fn write_file(path: &Path, contents: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn grant_validation_canonicalizes_and_rejects_non_directories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let validated = validate_fs_grant_add(dir.path().to_str().unwrap(), "read_write").unwrap();
        assert_eq!(
            validated.path,
            dir.path().canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(
            validated.root_id,
            fs_root_id(&dir.path().canonicalize().unwrap())
        );
        assert!(valid_fs_root_id(&validated.root_id));
        // Non-directory targets cannot become grant roots.
        let err = validate_fs_grant_add(file.to_str().unwrap(), "read").unwrap_err();
        assert!(err.contains("not a directory"), "{err}");
        let err = validate_fs_grant_add(dir.path().join("missing").to_str().unwrap(), "read")
            .unwrap_err();
        assert!(err.contains("cannot be resolved"), "{err}");
        assert!(validate_fs_grant_add(dir.path().to_str().unwrap(), "write").is_err());
        // The descriptor flips on any change (mode included).
        let base = fs_grant_descriptor("/tmp/x", FsGrantMode::Read);
        assert_eq!(base, fs_grant_descriptor("/tmp/x", FsGrantMode::Read));
        assert_ne!(base, fs_grant_descriptor("/tmp/x", FsGrantMode::ReadWrite));
        assert_ne!(base, fs_grant_descriptor("/tmp/y", FsGrantMode::Read));
    }

    #[test]
    fn grant_store_round_trips_and_lists_stably() {
        let mut store = FsGrantStore::default();
        store.set(
            "bbbbbbbb",
            FsGrant {
                path: "/b".to_string(),
                mode: FsGrantMode::ReadWrite,
            },
        );
        store.set(
            "aaaaaaaa",
            FsGrant {
                path: "/a".to_string(),
                mode: FsGrantMode::Read,
            },
        );
        assert_eq!(store.len(), 2);
        let infos = store.infos();
        assert_eq!(infos[0].root_id, "aaaaaaaa"); // BTreeMap order = stable listing
        let bytes = store.to_json_bytes().unwrap();
        let back = FsGrantStore::from_json_bytes(&bytes).unwrap();
        assert_eq!(back, store);
        // mode serializes as the contract's "read" / "read_write".
        let text = String::from_utf8(store.to_json_bytes().unwrap()).unwrap();
        assert!(
            text.contains("\"read_write\"") && text.contains("\"read\""),
            "{text}"
        );
        assert!(store.remove("aaaaaaaa").is_some());
        assert!(store.remove("aaaaaaaa").is_none());
        assert_eq!(store.len(), 1);
        assert!(FsGrantStore::from_json_bytes(b"not json").is_err());
    }

    #[test]
    fn rel_path_validation_rejects_absolute_and_dot_components() {
        assert!(validate_fs_rel_path("").is_ok());
        assert!(validate_fs_rel_path("a/b/c.txt").is_ok());
        for bad in [
            "/etc/passwd",
            "a/../b",
            "./a",
            "a//b",
            "a/.",
            "a/",
            "a\u{0}b",
        ] {
            assert!(
                validate_fs_rel_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let long = "a".repeat(MAX_REL_PATH_BYTES + 1);
        assert!(validate_fs_rel_path(&long).is_err());
    }

    #[test]
    fn read_write_round_trip_with_size_caps() {
        let (_dir, grant) = workspace();
        fs_write(&grant, "notes/a.txt", &b64_encode(b"hello"), true).unwrap();
        let out = fs_read(&grant, "notes/a.txt", None).unwrap();
        assert_eq!(out.size, 5);
        assert_eq!(b64_decode(&out.data_b64).unwrap(), b"hello");

        let oversized = vec![b'x'; MAX_FS_READ_BYTES as usize + 1];
        write_file(&PathBuf::from(&grant.path).join("big.bin"), &oversized);
        let err = fs_read(&grant, "big.bin", None).unwrap_err();
        assert!(err.contains("over the"), "{err}");
        // An explicit smaller max_bytes also refuses (never truncates).
        let err = fs_read(&grant, "notes/a.txt", Some(2)).unwrap_err();
        assert!(err.contains("over the 2-byte cap"), "{err}");
        assert!(fs_read(&grant, "notes/a.txt", Some(0)).is_err());
        assert!(fs_read(&grant, "notes/a.txt", Some(MAX_FS_READ_BYTES + 1)).is_err());
        // Write cap.
        let err = fs_write(
            &grant,
            "big.txt",
            &b64_encode(&vec![0u8; MAX_FS_WRITE_BYTES + 1]),
            true,
        )
        .unwrap_err();
        assert!(err.contains("too large"), "{err}");
        // Overwriting an existing file works and is atomic (no temp litter).
        fs_write(&grant, "notes/a.txt", &b64_encode(b"second"), false).unwrap();
        let out = fs_read(&grant, "notes/a.txt", None).unwrap();
        assert_eq!(b64_decode(&out.data_b64).unwrap(), b"second");
        let names: Vec<String> = std::fs::read_dir(PathBuf::from(&grant.path).join("notes"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["a.txt".to_string()],
            "atomic write leaves no temp files"
        );
        // create_parents=false refuses a missing parent.
        let err = fs_write(&grant, "missing-dir/b.txt", &b64_encode(b"x"), false).unwrap_err();
        assert!(err.contains("create_parents"), "{err}");
    }

    #[test]
    fn read_only_grants_refuse_write_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let grant = grant_for(dir.path(), FsGrantMode::Read);
        write_file(&dir.path().join("a.txt"), b"data");
        let out = fs_read(&grant, "a.txt", None).unwrap();
        assert_eq!(out.size, 4, "reads are allowed on read grants");
        let err = fs_write(&grant, "b.txt", &b64_encode(b"x"), false).unwrap_err();
        assert!(err.contains("read-only"), "{err}");
        let err = fs_delete(&grant, "a.txt").unwrap_err();
        assert!(err.contains("read-only"), "{err}");
    }

    #[test]
    fn temp_files_are_exclusively_created_with_random_names() {
        // Issue #210 S6: the temp file must not be predictable or follow a
        // planted symlink. Seeded candidates exercise the loop's decisions
        // deterministically: a pre-existing file (and, on Unix, a planted
        // symlink) must be SKIPPED (create_new refuses both), the write
        // lands in a fresh name, and nothing outside is touched. If the
        // production loop drops create_new, the planted entry gets followed
        // / truncated — the assertions go red.
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_file, dir.path().join("planted-symlink")).unwrap();
        std::fs::write(dir.path().join("existing.txt"), b"keep").unwrap();

        #[allow(unused_mut)]
        let mut names = vec![
            "existing.txt".to_string(),
            ".omt-agent-fs-fresh".to_string(),
        ];
        #[cfg(unix)]
        names.insert(0, "planted-symlink".to_string());
        let mut queue = names.into_iter();
        let (path, mut file) =
            fs_create_temp_file_seeded(dir.path(), || queue.next().unwrap()).unwrap();
        assert_eq!(path.file_name().unwrap(), ".omt-agent-fs-fresh");
        std::io::Write::write_all(&mut file, b"canary").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&outside_file).unwrap(), b"secret");
        assert_eq!(
            std::fs::read(dir.path().join("existing.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            std::fs::read(dir.path().join(".omt-agent-fs-fresh")).unwrap(),
            b"canary"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_refuses_parent_swapped_outside_the_grant() {
        // The re-verification inside fs_atomic_write must be load-bearing:
        // by the time the write runs, a path component (here `sub`, playing
        // the role of a directory created by create_parents and swapped for
        // an outside symlink) may no longer be inside the grant. Removing
        // the fs_verified_parent_dir call makes this red: the temp file and
        // the rename land in the outside directory.
        let root = tempfile::tempdir().unwrap();
        let canonical_root = root.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("sub")).unwrap();

        let target = root.path().join("sub").join("victim.txt");
        let err = fs_atomic_write(&target, &canonical_root, b"evil").unwrap_err();
        assert!(err.contains("escapes the grant root"), "{err}");
        assert_eq!(std::fs::read(&outside_file).unwrap(), b"secret");
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            1,
            "nothing may be created in the outside directory"
        );
    }

    #[test]
    fn temp_name_exhaustion_fails_closed() {
        // Every candidate already existing: 8 retries then an error, never a
        // fallback to a non-exclusive open.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("taken"), b"x").unwrap();
        let err = fs_create_temp_file_seeded(dir.path(), || "taken".to_string()).unwrap_err();
        assert!(err.contains("exclusive temp file"), "{err}");
    }

    #[test]
    fn verified_parent_dir_refuses_directories_outside_the_grant() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("sub");
        std::fs::create_dir_all(&inside).unwrap();
        let canonical_root = root.path().canonicalize().unwrap();

        // The verified canonical path is returned so temp + rename stay on it.
        assert_eq!(
            fs_verified_parent_dir(&inside, &canonical_root).unwrap(),
            inside.canonicalize().unwrap()
        );
        // A directory outside the root (e.g. a swapped symlink target) must
        // be refused even though lexical containment looked fine earlier.
        let outside = tempfile::tempdir().unwrap();
        let err = fs_verified_parent_dir(outside.path(), &canonical_root).unwrap_err();
        assert!(err.contains("escapes the grant root"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn temp_file_symlink_planting_cannot_redirect_writes() {
        // The old attack: plant a symlink at the predictable temp name
        // pointing outside the grant; File::create would follow it. With
        // exclusive random names the agent never opens the planted path, so
        // the outside target must stay untouched and the write must land in
        // the grant.
        let dir = tempfile::tempdir().unwrap();
        let grant = grant_for(dir.path(), FsGrantMode::ReadWrite);
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();
        std::os::unix::fs::symlink(
            &outside_file,
            dir.path()
                .join(format!(".omt-agent-fs-{}-0", std::process::id())),
        )
        .unwrap();

        fs_write(&grant, "out.txt", &b64_encode(b"hello"), false).unwrap();
        assert_eq!(std::fs::read(&outside_file).unwrap(), b"secret");
        assert_eq!(std::fs::read(dir.path().join("out.txt")).unwrap(), b"hello");
    }

    #[test]
    fn path_and_symlink_escapes_are_refused() {
        let (_dir, grant) = workspace();
        write_file(&PathBuf::from(&grant.path).join("inside.txt"), b"ok");

        // Lexical escapes are rejected by rel_path validation.
        for escape in ["../outside.txt", "a/../../outside.txt"] {
            assert!(fs_read(&grant, escape, None).is_err(), "{escape}");
        }

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let outside_file = outside.path().join("secret.txt");
            std::fs::write(&outside_file, b"secret").unwrap();

            // Symlink to a FILE outside the root: read must refuse.
            let link = std::os::unix::fs::symlink(
                &outside_file,
                PathBuf::from(&grant.path).join("leak.txt"),
            );
            link.unwrap();
            let err = fs_read(&grant, "leak.txt", None).unwrap_err();
            assert!(err.contains("escapes"), "{err}");
            // Writing THROUGH the symlink must refuse too.
            let err = fs_write(&grant, "leak.txt", &b64_encode(b"evil"), false).unwrap_err();
            assert!(err.contains("escapes"), "{err}");
            // Delete removes the link itself, never the outside target.
            fs_delete(&grant, "leak.txt").unwrap();
            assert!(
                outside_file.exists(),
                "the symlink target must be untouched"
            );

            // Symlink to a DIRECTORY outside the root: reading through it,
            // listing it, and creating files under it must all refuse.
            std::os::unix::fs::symlink(outside.path(), PathBuf::from(&grant.path).join("leak-dir"))
                .unwrap();
            assert!(fs_read(&grant, "leak-dir/secret.txt", None).is_err());
            assert!(fs_list(&grant, "leak-dir").is_err());
            assert!(
                fs_write(&grant, "leak-dir/new.txt", &b64_encode(b"evil"), true).is_err(),
                "create_parents under a symlinked dir must refuse"
            );
        }
    }

    #[test]
    fn list_reports_entries_sorted_and_glob_matches_patterns() {
        let (_dir, grant) = workspace();
        write_file(&PathBuf::from(&grant.path).join("b.txt"), b"12345");
        write_file(&PathBuf::from(&grant.path).join("a.txt"), b"1");
        write_file(&PathBuf::from(&grant.path).join("src/inner.rs"), b"x");
        write_file(&PathBuf::from(&grant.path).join("src/deep/nested.rs"), b"x");
        write_file(&PathBuf::from(&grant.path).join("docs/guide.md"), b"x");

        let entries = fs_list(&grant, "").unwrap();
        let names: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.is_dir))
            .collect();
        assert_eq!(
            names,
            vec![
                ("a.txt", false),
                ("b.txt", false),
                ("docs", true),
                ("src", true)
            ]
        );
        assert_eq!(entries[0].size, 1);

        assert_eq!(
            fs_glob(&grant, "*.txt", None).unwrap(),
            vec!["a.txt", "b.txt"]
        );
        assert_eq!(fs_glob(&grant, "*.md", None).unwrap(), Vec::<String>::new());
        // '?' matches within one segment; '*' never crosses '/'.
        assert_eq!(
            fs_glob(&grant, "?.txt", None).unwrap(),
            vec!["a.txt", "b.txt"]
        );
        assert_eq!(
            fs_glob(&grant, "src/*.rs", None).unwrap(),
            vec!["src/inner.rs"]
        );
        // '**' spans any number of segments (including one).
        let mut all_rs = fs_glob(&grant, "**/*.rs", None).unwrap();
        all_rs.sort();
        assert_eq!(all_rs, vec!["src/deep/nested.rs", "src/inner.rs"]);
        // limit truncates deterministically (sorted output).
        let limited = fs_glob(&grant, "**/*", Some(3)).unwrap();
        assert_eq!(limited.len(), 3);
        assert!(fs_glob(&grant, "**/*", Some(0)).is_err());
        assert!(fs_glob(&grant, "**/*", Some(MAX_FS_GLOB_LIMIT + 1)).is_err());
        assert!(fs_glob(&grant, "", None).is_err());
        assert!(fs_glob(&grant, "../**", None).is_err());

        #[cfg(unix)]
        {
            // Symlinked directories are matched as entries but never
            // descended into (no escape, no cycles).
            let outside = tempfile::tempdir().unwrap();
            write_file(&outside.path().join("outside.txt"), b"x");
            std::os::unix::fs::symlink(
                outside.path(),
                PathBuf::from(&grant.path).join("linked-dir"),
            )
            .unwrap();
            let matched = fs_glob(&grant, "**/outside.txt", None).unwrap();
            assert!(
                matched.is_empty(),
                "glob must not descend into symlinked directories: {matched:?}"
            );
            assert!(fs_glob(&grant, "linked-dir", None).unwrap() == vec!["linked-dir"]);
        }
    }

    #[test]
    fn delete_removes_files_and_empty_dirs_only() {
        let (_dir, grant) = workspace();
        write_file(&PathBuf::from(&grant.path).join("a.txt"), b"x");
        write_file(&PathBuf::from(&grant.path).join("sub/inner.txt"), b"x");
        fs_delete(&grant, "a.txt").unwrap();
        // Non-empty directory refuses; empty directory succeeds.
        let err = fs_delete(&grant, "sub").unwrap_err();
        assert!(err.contains("must be empty"), "{err}");
        fs_delete(&grant, "sub/inner.txt").unwrap();
        fs_delete(&grant, "sub").unwrap();
        // The grant root itself is untouchable.
        let err = fs_delete(&grant, "").unwrap_err();
        assert!(err.contains("grant root"), "{err}");
        assert!(fs_delete(&grant, "missing.txt").is_err());
    }

    #[test]
    fn secret_store_origin_status_distinguishes_allowed_mismatch_and_absent() {
        let mut store = SecretStore::default();
        let validated =
            validate_secret_set("k1", "sk-test-value", &["https://api.example.com:443".to_string()])
                .unwrap();
        store.set(
            &validated.name,
            AgentSecret {
                value: validated.value,
                allowed_origins: validated.allowed_origins,
            },
        );
        assert_eq!(store.origin_status("k1", "https://api.example.com/v1").unwrap(), "allowed");
        assert_eq!(store.origin_status("k1", "https://other.example.com/v1").unwrap(), "origin_mismatch");
        assert_eq!(store.origin_status("missing", "https://api.example.com").unwrap(), "absent");
        assert!(store.origin_status("k1", "ftp://api.example.com").is_err());
    }

    #[tokio::test]
    async fn headers_only_fetch_returns_on_response_headers_even_when_body_stalls() {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9999999\r\n\r\n")
                .await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let origin = format!("http://{addr}");
        let sec = secret(&[&origin]);
        let mut req = fetch_req(&format!("{origin}/v1/models"));
        req.headers_only = true;
        let spec = validate_fetch(req, Some((&sec, "bearer"))).unwrap();
        let events = Collector::default();
        drive_http_fetch(&events, spec, omta_updater::http::EgressProxy::Direct).await;
        server.abort();
        assert_eq!(events.terminals(), vec![Captured::Done(200)]);
        assert!(events.chunks().is_empty());
    }
}

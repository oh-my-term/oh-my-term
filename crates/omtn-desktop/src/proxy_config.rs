//! Profile proxy settings. Only the endpoint is persisted. Each profile keeps
//! its own credentials in memory, including when endpoints coincide.
pub use omt_common::proxy_tunnels;

use self::proxy_tunnels::{ProxyConfigView, ProxyMode, ProxyUrl};
use tauri::Manager;

mod credentials;
mod migration;
pub use credentials::ProxyCredentials;
pub(crate) use credentials::{proxy_credentials_for, forget_profile_proxy_credentials};
pub use migration::migrate_plaintext_proxy_credentials_with;

const CREDENTIALS_PLACEHOLDER_AT: &str = "***@";
/// The page echoes this marker to keep credentials for the same endpoint. A literal *** is a valid username.
pub(crate) const CREDENTIALS_KEEP_TOKEN: &str = "__omt_saved_credentials__";

/// The process no longer holds credentials for this endpoint.
const CREDENTIALS_UNAVAILABLE_PREFIX: &str = "proxy credentials unavailable";

/// The current file cannot confirm which endpoint owns the credentials.
const CREDENTIALS_UNVERIFIED_PREFIX: &str = "proxy credentials unverified";

/// For special schemes a backslash terminates the authority too. Match the URL parser
/// to avoid attributing credentials to an @ in the path.
fn authority_end(rest: &str, scheme: &str) -> usize {
    let special = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    );
    rest.find(|c: char| c == '/' || c == '?' || c == '#' || (special && c == '\\'))
        .unwrap_or(rest.len())
}

/// RFC 3986 scheme, excluding embedded URLs in paths and queries.
fn is_url_scheme(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Split the leading authority at its last @. Preserve raw userinfo and the endpoint suffix.
pub fn split_proxy_credentials(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    if !is_url_scheme(scheme) {
        return None;
    }
    let end = authority_end(rest, scheme);
    let (userinfo, hostport) = rest[..end].rsplit_once('@')?;
    Some((
        format!("{scheme}://{hostport}{}", &rest[end..]),
        userinfo.to_string(),
    ))
}

/// Preserve original userinfo bytes before URL normalization.
fn shorthand_userinfo(url: &str) -> Option<String> {
    shorthand_split(url).map(|(_, userinfo)| userinfo)
}

/// Special schemes also accept missing or repeated slashes.
fn shorthand_split(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once(':')?;
    if !is_url_scheme(scheme) {
        return None;
    }
    let special = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    );
    let rest = if special {
        rest.trim_start_matches(['/', '\\'])
    } else {
        rest.strip_prefix("//")?
    };
    let end = authority_end(rest, scheme);
    let (userinfo, hostport) = rest[..end].rsplit_once('@')?;
    Some((
        format!("{scheme}://{hostport}{}", &rest[end..]),
        userinfo.to_string(),
    ))
}

/// An explicit empty userinfo can disappear from the parsed URL.
fn protocol_authority_has_userinfo(url: &str) -> bool {
    // Match WHATWG preprocessing before locating the authority.
    let trimmed = url.trim_matches(|c: char| c <= ' ');
    let stripped: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let Some((scheme, rest)) = stripped.split_once(':') else {
        return false;
    };
    if !is_url_scheme(scheme) {
        return false;
    }
    let special = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    );
    let rest = if special {
        rest.trim_start_matches(['/', '\\'])
    } else {
        match rest.strip_prefix("//") {
            Some(rest) => rest,
            None => return false,
        }
    };
    let end = authority_end(rest, scheme);
    rest[..end].contains('@')
}

fn protocol_userinfo(parsed: &url::Url) -> Option<String> {
    let user = parsed.username();
    match parsed.password() {
        Some(password) => Some(format!("{user}:{password}")),
        None if user.is_empty() => None,
        None => Some(user.to_string()),
    }
}

/// Tabs and line breaks can turn nonempty credentials into an apparent request to clear them.
fn raw_userinfo_erased_by_url_preprocessing(url: &str) -> bool {
    let trimmed = url.trim();
    let raw = split_proxy_credentials(trimmed)
        .map(|(_, userinfo)| userinfo)
        .or_else(|| shorthand_userinfo(trimmed));
    let Some(raw) = raw else {
        return false;
    };
    if raw.is_empty() {
        return false;
    }
    let parser_auth = url::Url::parse(trimmed)
        .ok()
        .and_then(|parsed| protocol_userinfo(&parsed))
        .is_some();
    if parser_auth {
        return false;
    }
    let without_deleted: String = raw
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    without_deleted != raw && (without_deleted.is_empty() || without_deleted == ":")
}

/// The authority-only tail of a value, using the protocol's separator
/// rules and without any userinfo — the repairable hint written for an
/// endpoint the save policy refuses. `None` for values with no literal
/// `://` (a legacy HTTP shorthand has a parser-visible authority but no
/// literal marker; the canonical branch handles those).
fn repairable_authority(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    if !is_url_scheme(scheme) {
        return None;
    }
    let end = authority_end(rest, scheme);
    let (_, hostport) = rest[..end].rsplit_once('@').unwrap_or(("", &rest[..end]));
    Some(format!("{scheme}://{hostport}"))
}

/// Stable prefix of the save error raised when a proxy endpoint is not
/// authority-only or uses an unsupported scheme. The page classifies it and
/// shows the translated wording (`settings_proxy_endpoint_invalid`).
pub const PROXY_ENDPOINT_INVALID_PREFIX: &str = "proxy endpoint invalid";

/// For invalid custom settings WebView2 points to the loopback discard port. A local listener
/// can still answer. WebKitGTK ignores Chromium arguments. The updater and WebSocket tunnel
/// reject an invalid proxy before making a request.
pub(crate) const EGRESS_UNAVAILABLE_PROXY: &str = "http://127.0.0.1:9";

/// Settings and device overrides share this result. The stored endpoint and the tunnel
/// must name the same host, with credentials attributed during the same parse.
struct InspectedCustomProxy {
    /// Parsed from `canonical` + `userinfo` — exactly what every egress leg
    /// dials.
    proxy: ProxyUrl,
    /// `scheme://host:port`, explicit port, no credentials — what is
    /// persisted.
    endpoint: String,
    /// `user:pass` in the parser's own encoding, or `None`.
    userinfo: Option<String>,
}

/// Distinguish the size of the saved address from its size with credentials attached.
enum ProxyInputRejection {
    /// The ORIGINAL bytes exceed the shared 4 KiB cap (checked before trim).
    OriginalTooLong,
    /// The canonical endpoint plus its attributable credentials exceeds the
    /// tunnel parser's 4 KiB cap — the endpoint itself was determined.
    RebuiltTooLong,
    /// Any other refusal; the message is the user-facing reason.
    Refused(String),
}

impl ProxyInputRejection {
    fn into_message(self) -> String {
        match self {
            Self::OriginalTooLong => format!(
                "{PROXY_ENDPOINT_INVALID_PREFIX}: the proxy URL exceeds the proxy \
                 parser's 4096-byte input limit"
            ),
            Self::RebuiltTooLong => rebuilt_over_limit_error(),
            Self::Refused(message) => message,
        }
    }
}

fn analyze_custom_proxy_input(url: &str) -> Result<InspectedCustomProxy, ProxyInputRejection> {
    // Bound the raw input before trimming or parsing.
    if url.len() > proxy_tunnels::MAX_INPUT_BYTES {
        return Err(ProxyInputRejection::OriginalTooLong);
    }
    let trimmed = url.trim();
    // Rule 2a: the canonical, authority-only, explicit-port endpoint.
    let canonical = validate_proxy_endpoint(trimmed).map_err(ProxyInputRejection::Refused)?;
    // Keep raw credentials only when the parsers agree on the authority.
    let userinfo = match split_proxy_credentials(trimmed) {
        // Literal, leading-scheme userinfo: the bytes the tunnel sends.
        Some((_, userinfo)) => Some(userinfo),
        None => match shorthand_userinfo(trimmed) {
            Some(userinfo) => Some(userinfo),
            None => {
                // WHATWG preprocessing can reveal credentials that the raw split missed.
                let parser_userinfo = url::Url::parse(trimmed)
                    .ok()
                    .and_then(|parsed| protocol_userinfo(&parsed));
                // The parsed URL loses the distinction between absent and empty userinfo.
                if parser_userinfo.is_some() || protocol_authority_has_userinfo(trimmed) {
                    return Err(ProxyInputRejection::Refused(format!(
                        "{PROXY_ENDPOINT_INVALID_PREFIX}: the URL carries credentials that \
                         cannot be read back from the original bytes — re-enter it as \
                         scheme://user:pass@host:port"
                    )));
                }
                None
            }
        },
    };
    let rebuilt = match &userinfo {
        Some(userinfo) => insert_proxy_userinfo(&canonical, userinfo),
        None => canonical.clone(),
    };
    // Recheck the length and syntax of the address the tunnel will actually dial.
    let parsed = ProxyUrl::parse(&rebuilt).ok_or_else(|| {
        if rebuilt.len() > proxy_tunnels::MAX_INPUT_BYTES {
            ProxyInputRejection::RebuiltTooLong
        } else {
            ProxyInputRejection::Refused(format!(
                "{PROXY_ENDPOINT_INVALID_PREFIX}: the endpoint is not a valid proxy URL"
            ))
        }
    })?;
    let host = parsed.host();
    if !host.is_ascii() || host.contains('%') {
        return Err(ProxyInputRejection::Refused(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: non-ASCII hostname (IDN) is not supported here; \
             for socks5/socks5h use the punycode (xn--) ASCII form"
        )));
    }
    // Reject ambiguous hosts before attaching credentials.
    let canonical_url = url::Url::parse(&canonical).map_err(|e| {
        ProxyInputRejection::Refused(format!("{PROXY_ENDPOINT_INVALID_PREFIX}: {e}"))
    })?;
    let canonical_is_socks = canonical_url.scheme() != "http";
    if parsed.is_socks5() != canonical_is_socks {
        return Err(ProxyInputRejection::Refused(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: the proxy scheme does not match its \
             canonical form"
        )));
    }
    let canonical_host = canonical_url.host_str().ok_or_else(|| {
        ProxyInputRejection::Refused(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: the endpoint has no host"
        ))
    })?;
    if !proxy_hosts_equal(parsed.host(), canonical_host) {
        return Err(ProxyInputRejection::Refused(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: the proxy host does not match its \
             canonical form"
        )));
    }
    let canonical_port = canonical_url
        .port()
        .unwrap_or(if canonical_is_socks { 1080 } else { 80 });
    if parsed.port() != canonical_port {
        return Err(ProxyInputRejection::Refused(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: the proxy port does not match its \
             canonical form"
        )));
    }
    Ok(InspectedCustomProxy {
        proxy: parsed,
        endpoint: canonical,
        userinfo,
    })
}

/// The shared string-facing gate: [`analyze_custom_proxy_input`] with the
/// rejection rendered as the message the page knows how to classify. Keep
/// the structured form for callers that must tell the two length limits
/// apart.
fn inspect_custom_proxy_input(url: &str) -> Result<InspectedCustomProxy, String> {
    analyze_custom_proxy_input(url).map_err(ProxyInputRejection::into_message)
}

/// Allow the page marker in addition to the endpoint byte limit. Validate the tagged URL
/// before removing it so a malformed authority cannot become a different host.
fn keep_token_endpoint(url: &str) -> Option<String> {
    let max_echo_bytes = proxy_tunnels::MAX_INPUT_BYTES + CREDENTIALS_KEEP_TOKEN.len() + 1;
    if url.len() > max_echo_bytes {
        return None;
    }
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if !is_url_scheme(scheme) {
        return None;
    }
    let end = authority_end(rest, scheme);
    let (userinfo, hostport) = rest[..end].rsplit_once('@')?;
    if userinfo != CREDENTIALS_KEEP_TOKEN || hostport.is_empty() {
        return None;
    }
    let tagged = url::Url::parse(trimmed).ok()?;
    if tagged.host_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(format!("{scheme}://{hostport}{}", &rest[end..]))
}

/// Inspect the endpoint inside a Keep echo through the normal gate, then
/// mark the userinfo as the reserved token so `prepare_save` takes its Keep
/// branch. The echo never carries another userinfo; combining the token
/// with one is not a shape this shell produced.
fn inspect_keep_token_echo(endpoint: &str) -> Result<InspectedCustomProxy, String> {
    if endpoint.contains('@') {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: the reserved keep token must be the only \
             userinfo in the URL"
        ));
    }
    let mut inspected = inspect_custom_proxy_input(endpoint)?;
    inspected.userinfo = Some(CREDENTIALS_KEEP_TOKEN.to_string());
    Ok(inspected)
}

pub(crate) fn parse_custom_proxy_url(url: &str) -> Option<ProxyUrl> {
    inspect_custom_proxy_input(url)
        .ok()
        .map(|inspected| inspected.proxy)
}

/// Host comparison for the two parsers: the URL parser serializes IPv6
/// hosts bracketed (`[::1]`), the tunnel keeps them bare, and special-
/// scheme hosts are lowercased on one side only. Hosts are ASCII by the
/// time this runs (the save policy refused the rest).
fn proxy_hosts_equal(tunnel_host: &str, canonical_host: &str) -> bool {
    fn bare(host: &str) -> &str {
        host.strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host)
    }
    bare(tunnel_host).eq_ignore_ascii_case(bare(canonical_host))
}

/// Persist only a canonical authority. A path or query could contain a secret.
fn validate_proxy_endpoint(raw: &str) -> Result<String, String> {
    let parsed: url::Url = raw
        .trim()
        .parse()
        .map_err(|e: url::ParseError| format!("{PROXY_ENDPOINT_INVALID_PREFIX}: {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "socks5" | "socks5h") {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: unsupported scheme (supported: http, socks5 or socks5h)"
        ));
    }
    if !(parsed.path().is_empty() || parsed.path() == "/") {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: a proxy endpoint must not carry a path"
        ));
    }
    if parsed.query().is_some() {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: a proxy endpoint must not carry a query"
        ));
    }
    if parsed.fragment().is_some() {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: a proxy endpoint must not carry a fragment"
        ));
    }
    // All transports must dial the same ASCII hostname.
    let host = parsed.host_str().unwrap_or_default();
    if !host.is_ascii() || host.contains('%') {
        return Err(format!(
            "{PROXY_ENDPOINT_INVALID_PREFIX}: non-ASCII hostname (IDN) is not supported here; \
             for socks5/socks5h use the punycode (xn--) ASCII form"
        ));
    }
    endpoint_authority(&parsed, &scheme)
        .ok_or_else(|| format!("{PROXY_ENDPOINT_INVALID_PREFIX}: the endpoint has no host"))
}

/// Preserve the explicit port, including scheme defaults omitted by the URL serializer.
fn endpoint_authority(parsed: &url::Url, scheme: &str) -> Option<String> {
    let host = parsed.host_str()?;
    if !host.is_ascii() || host.contains('%') {
        return None;
    }
    let default_port = if scheme == "http" { 80 } else { 1080 };
    let port = parsed.port().unwrap_or(default_port);
    Some(format!("{scheme}://{host}:{port}"))
}

/// What a decorated legacy endpoint carried beyond its authority — for the
/// migration log. The VALUES are never logged (a path/query can carry
/// pasted credentials); only which kinds of decoration were present.
fn describe_decoration(parsed: &url::Url) -> String {
    let mut parts = Vec::new();
    if !parsed.path().is_empty() && parsed.path() != "/" {
        parts.push("path");
    }
    if parsed.query().is_some() {
        parts.push("query");
    }
    if parsed.fragment().is_some() {
        parts.push("fragment");
    }
    parts.join("+")
}

/// The reverse of [`split_proxy_credentials`]: `scheme://userinfo@…`.
fn insert_proxy_userinfo(endpoint: &str, userinfo: &str) -> String {
    match endpoint.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{userinfo}@{rest}"),
        None => endpoint.to_string(),
    }
}

/// The stored `proxy_url` with this process's credentials put back — what
/// the legs that DIAL the proxy use.
pub fn effective_proxy_url(stored: &str, credentials: &ProxyCredentials) -> String {
    match split_proxy_credentials(stored) {
        // Not migrated (the startup rewrite failed, or an older shell wrote
        // the file since): the file's own credentials are the truth.
        Some((endpoint, userinfo)) => insert_proxy_userinfo(&endpoint, &userinfo),
        None => credentials
            .userinfo_for(stored)
            .map(|userinfo| insert_proxy_userinfo(stored, &userinfo))
            .unwrap_or_else(|| stored.to_string()),
    }
}

/// The page receives only the endpoint and a marker for credentials it can keep.
pub fn displayed_proxy_url(stored: &str, credentials: &ProxyCredentials) -> String {
    let display = ProxyUrl::redact(stored);
    if display.is_empty() {
        return display;
    }
    // Never offer Keep when the parser discarded the credentials.
    if raw_userinfo_erased_by_url_preprocessing(stored) {
        return display;
    }
    let parser_auth = url::Url::parse(stored.trim())
        .ok()
        .and_then(|parsed| protocol_userinfo(&parsed))
        .is_some();
    if parser_auth || credentials.userinfo_for(stored).is_some() {
        page_keep_placeholder(&display)
    } else {
        display
    }
}

/// Replace the redactor's `***@` (if present) in a safe authority display
/// with the page-side Keep token. `display` is [`ProxyUrl::redact`] output,
/// always `scheme://[***@]host:port`.
fn page_keep_placeholder(display: &str) -> String {
    match display.split_once("://") {
        Some((scheme, rest)) => {
            let rest = rest
                .strip_prefix(CREDENTIALS_PLACEHOLDER_AT)
                .unwrap_or(rest);
            format!("{scheme}://{CREDENTIALS_KEEP_TOKEN}@{rest}")
        }
        None => display.to_string(),
    }
}

pub fn webview_policy() -> &'static str {
    if cfg!(target_os = "windows") || cfg!(target_os = "linux") {
        "forced"
    } else {
        "system"
    }
}

/// host:port of the saved omts base (web_base_url), defaulting like every
/// other origin consumer — the target `egress_active` answers against.
fn saved_server_endpoint_from(cfg: &serde_json::Value) -> (String, u16) {
    let base = cfg
        .get("web_base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if let Ok(uri) = base.parse::<tokio_tungstenite::tungstenite::http::Uri>() {
        // Require a web scheme — http::Uri happily parses "junk" as an
        // authority-form URI and would answer ("junk", 80).
        if matches!(uri.scheme_str(), Some("http" | "https" | "ws" | "wss")) {
            if let Some(host) = uri.host() {
                let default_port = if matches!(uri.scheme_str(), Some("https" | "wss")) {
                    443
                } else {
                    80
                };
                return (host.to_string(), uri.port_u16().unwrap_or(default_port));
            }
        }
    }
    // unreachable in practice (onboarding validates the URL); a neutral
    // fallback keeps the command total
    ("omts.invalid".to_string(), 443)
}

/// The EFFECTIVE pair: a custom URL carries this process's credentials
/// ([`effective_proxy_url`]). For everything that connects through the
/// proxy; the page never gets this URL.
pub fn read_proxy_config() -> (String, String) {
    read_proxy_config_for(crate::omtn_profiles::DEFAULT_PROFILE_ID)
}

pub fn read_proxy_config_for(profile_id: &str) -> (String, String) {
    read_proxy_config_with(
        crate::config_path_for_profile(profile_id).as_deref(),
        &proxy_credentials_for(profile_id),
    )
}

/// Extract the `(mode, url)` pair from an already-parsed config value.
fn proxy_config_pair(cfg: &serde_json::Value) -> (String, String) {
    let mode = cfg
        .get("proxy_mode")
        .and_then(|v| v.as_str())
        .and_then(ProxyMode::parse)
        .unwrap_or(ProxyMode::System) // pre-config default = today's behavior
        .to_value();
    let url = cfg
        .get("proxy_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (mode, url)
}

/// `(mode, url)` exactly as stored on disk — no credentials re-attached.
/// Callers that DIAL the proxy want [`read_proxy_config`]; the save path and
/// the tests look at the file through this one.
pub fn read_proxy_config_at(store: Option<&std::path::Path>) -> (String, String) {
    proxy_config_pair(&crate::read_config_at(store))
}

/// Keep requires a readable file. A default configuration cannot prove endpoint ownership.
fn read_proxy_config_readable_at(store: Option<&std::path::Path>) -> Option<(String, String)> {
    let text = std::fs::read_to_string(store?).ok()?;
    let cfg: serde_json::Value = serde_json::from_str(&text).ok()?;
    cfg.is_object().then(|| proxy_config_pair(&cfg))
}

/// Path- and store-parameterized [`read_proxy_config`].
pub fn read_proxy_config_with(
    store: Option<&std::path::Path>,
    credentials: &ProxyCredentials,
) -> (String, String) {
    let (mode, url) = read_proxy_config_at(store);
    let url = if mode == ProxyMode::Custom.to_value() {
        effective_proxy_url(&url, credentials)
    } else {
        url
    };
    (mode, url)
}

/// An invalid custom proxy blocks updates before any request leaves the process.
pub fn egress_for_updater() -> omta_updater::http::EgressProxy {
    let (mode, url) = read_proxy_config();
    egress_for_updater_with(&mode, &url)
}

pub fn egress_for_updater_for(profile_id: &str) -> omta_updater::http::EgressProxy {
    let (mode, url) = read_proxy_config_for(profile_id);
    egress_for_updater_with(&mode, &url)
}

fn egress_for_updater_with(mode: &str, url: &str) -> omta_updater::http::EgressProxy {
    match ProxyMode::parse(mode) {
        Some(ProxyMode::None) => omta_updater::http::EgressProxy::Direct,
        Some(ProxyMode::Custom) => match parse_custom_proxy_url(url) {
            Some(_) => omta_updater::http::EgressProxy::Custom(url.to_string()),
            None => omta_updater::http::EgressProxy::Unavailable,
        },
        _ => omta_updater::http::EgressProxy::System,
    }
}

/// Browser args for the WebView leg under the CURRENT global config
/// (windows only; empty elsewhere). Applied at EVERY window build point in
/// main.rs — a config change needs a restart to move existing windows. The
/// save path consumes the pure core's before/after delta for
/// `restart_required`.
pub fn webview_browser_args() -> String {
    let (mode, url) = read_proxy_config();
    webview_browser_args_for(&mode, &url)
}

pub fn webview_browser_args_for_profile(profile_id: &str) -> String {
    let (mode, url) = read_proxy_config_for(profile_id);
    webview_browser_args_for(&mode, &url)
}

/// Pure core: the args a window build would use under the given config.
pub fn webview_browser_args_for(mode: &str, url: &str) -> String {
    webview_args_for_platform(mode, url, cfg!(target_os = "windows"))
}

/// Only WebView2 takes Chromium arguments. Invalid custom settings must not enable direct egress.
pub fn webview_args_for_platform(mode: &str, url: &str, windows: bool) -> String {
    if !windows {
        return String::new();
    }
    match ProxyMode::parse(mode) {
        Some(ProxyMode::None) => "--no-proxy-server".to_string(),
        Some(ProxyMode::Custom) => match parse_custom_proxy_url(url) {
            Some(proxy) => format!("--proxy-server={}", proxy.endpoint()),
            None => {
                tracing::warn!(
                    proxy_mode = %mode,
                    stored = %ProxyUrl::redact(url),
                    "proxy endpoint is unusable for the WebView leg; \
                     pinning egress to an unreachable proxy so remote requests \
                     stop (no direct/system fallback) until the config is \
                     fixed in Settings → Network"
                );
                format!("--proxy-server={EGRESS_UNAVAILABLE_PROXY}")
            }
        },
        _ => String::new(), // system: WebView2 default
    }
}

/// Proxy args each WINDOW was built with, keyed by window label. The flag
/// is per window, not per profile: a main window built before a change and
/// an admin window built after it must not overwrite each other's record,
/// or saving the same value again would hide the main window's restart
/// prompt. `restart_required` compares against the caller's own record.
fn built_webview_args() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static ARGS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    ARGS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn forget_window_webview_args(window_label: &str) {
    built_webview_args().lock().unwrap().remove(window_label);
}

pub(crate) fn note_window_webview_args(window_label: &str, args: &str) {
    built_webview_args()
        .lock()
        .unwrap()
        .insert(window_label.to_string(), args.to_string());
}

fn window_restart_required(window_label: &str, profile_id: &str) -> bool {
    let built = built_webview_args()
        .lock()
        .unwrap()
        .get(window_label)
        .cloned()
        .unwrap_or_default();
    built != webview_browser_args_for_profile(profile_id)
}

fn proxy_config_view_for_window(profile_id: &str, window_label: &str) -> Result<ProxyConfigView, String> {
    proxy_config_view_with(
        crate::config_path_for_profile(profile_id).as_deref(),
        &proxy_credentials_for(profile_id),
        window_restart_required(window_label, profile_id),
    )
}

#[tauri::command]
pub fn proxy_config_get(window: tauri::WebviewWindow) -> Result<ProxyConfigView, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    proxy_config_view_for_window(&profile_id, window.label())
}

/// A profile's proxy controls where credentials are sent. Require native confirmation.
#[tauri::command]
pub async fn proxy_config_set(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    mode: String,
    url: String,
) -> Result<ProxyConfigView, String> {
    let profile = crate::require_window_profile(&window)?;
    let binding = app.state::<crate::ProfilesState>().binding(window.label())
        .ok_or("window is not bound")?;
    let (mode, inspected) = inspect_proxy_save(&mode, &url)?;
    let current = proxy_config_view_for_window(&profile.id, window.label())?;
    if mode == current.mode && url == current.url && !current.needs_reentry {
        return Ok(current);
    }
    // The native prompt shows the exact endpoint, never its userinfo.
    let shown_url = inspected.map(|proxy| proxy.endpoint).unwrap_or_default();
    // Per-request result slot: the confirmation channel only carries
    // bool/error, and two saves for the SAME profile must not consume each
    // other's computed view.
    let mut nonce = [0u8; 16];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let apply_token: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
    let token = crate::confirm_store().prepare_forced(
        crate::omtn_confirm::ConfirmRequest {
            kind: "proxy-config-change".to_string(),
            title: "nc_proxy_change_title".to_string(),
            message: "nc_proxy_change_message".to_string(),
            fields: vec![
                crate::omtn_confirm::ConfirmField {
                    label: "nc_proxy_mode".to_string(),
                    value: mode.clone(),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_proxy_url".to_string(),
                    value: shown_url,
                    value_is_key: false,
                },
            ],
        },
        serde_json::json!({
            "profileId": profile.id,
            "windowLabel": window.label(),
            "windowInstanceId": binding.instance_id,
            "mode": mode,
            "url": url,
            "applyToken": apply_token,
        }),
    )?;
    let rx = crate::confirm_store().attach_waiter(&token)?;
    crate::set_active_confirm_token(Some(token.clone()));
    crate::open_sensitive_confirm_window(&app, &token)?;
    crate::wait_for_confirm_decision(&app, rx, "proxy change declined").await?;
    // Only the apply step can compare the old and new WebView arguments.
    if let Some(view) = last_proxy_view().lock().unwrap().remove(&apply_token) {
        return Ok(view);
    }
    proxy_config_view_for_window(&profile.id, window.label())
}

fn last_proxy_view() -> &'static std::sync::Mutex<std::collections::HashMap<String, ProxyConfigView>> {
    static VIEWS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, ProxyConfigView>>,
    > = std::sync::OnceLock::new();
    VIEWS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Apply the approved proxy change (called from native_confirm_resolve).
pub fn apply_confirmed_proxy_change(
    app: &tauri::AppHandle,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending proxy change".to_string())?;
    let mode = payload["mode"]
        .as_str()
        .ok_or_else(|| "missing mode in pending proxy change".to_string())?;
    let url = payload["url"]
        .as_str()
        .ok_or_else(|| "missing url in pending proxy change".to_string())?;
    let apply_token = payload["applyToken"]
        .as_str()
        .ok_or_else(|| "missing applyToken in pending proxy change".to_string())?;
    let window_label = payload["windowLabel"]
        .as_str()
        .ok_or_else(|| "missing windowLabel in pending proxy change".to_string())?;
    let instance_id = payload["windowInstanceId"].as_u64()
        .ok_or("missing window instance in pending proxy change")?;
    let profiles = app.state::<crate::ProfilesState>();
    let _lifecycle = profiles.lifecycle.lock().unwrap();
    let window = app.get_webview_window(window_label).ok_or("window closed")?;
    if profiles.binding(window_label).is_none_or(|binding| binding.instance_id != instance_id)
        || crate::require_window_profile(&window)?.id != profile_id
    {
        return Err("window is no longer bound to the approved profile".to_string());
    }
    let path = crate::config_path_for_profile(profile_id);
    let mut view = proxy_config_set_with(path.as_deref(), &proxy_credentials_for(profile_id), mode, url)?;
    view.restart_required = window_restart_required(window_label, profile_id);
    last_proxy_view()
        .lock()
        .unwrap()
        .insert(apply_token.to_string(), view);
    Ok(())
}

/// Store-writing core with an explicit config path: the command wrapper
/// resolves the real store; tests pass a temp file (an env override would
/// leak into concurrently-running tests that share the process env).
#[cfg(test)]
fn proxy_config_set_at(
    store: Option<&std::path::Path>,
    mode: &str,
    url: &str,
) -> Result<ProxyConfigView, String> {
    proxy_config_set_with(store, &ProxyCredentials::default(), mode, url)
}

/// What the save path does to the in-memory credential store once the file
/// is committed. Prepared before the write, applied strictly after it —
/// a failed save must not have touched memory.
enum CredentialUpdate {
    /// Remember (endpoint, userinfo) for the endpoint just saved.
    Remember(String, String),
    /// Drop every held credential.
    Forget,
}

/// The error for a Keep echo that cannot be tied to the credential the
/// current config actually uses.
fn keep_unverified_error() -> String {
    format!(
        "{CREDENTIALS_UNVERIFIED_PREFIX}: the current proxy address cannot keep \
         the previous account — re-open Settings → Network, check the address, \
         and enter the username and password again if it needs them"
    )
}

fn credentials_unavailable_error() -> String {
    format!(
        "{CREDENTIALS_UNAVAILABLE_PREFIX}: the current proxy configuration has \
         no usable credentials — enter the username and password again if it \
         needs them"
    )
}

/// The rebuilt `endpoint + credentials` is over the tunnel parser's 4 KiB
/// input bound. Shared by [`prepare_save`] and the Keep verification so the
/// page gets the same actionable wording from both.
fn rebuilt_over_limit_error() -> String {
    format!(
        "{PROXY_ENDPOINT_INVALID_PREFIX}: the endpoint with its credentials \
         exceeds the proxy parser's input limit — shorten the host or the \
         credentials"
    )
}

fn original_over_limit_error() -> String {
    format!(
        "{PROXY_ENDPOINT_INVALID_PREFIX}: the saved proxy URL exceeds the proxy \
         parser's 4096-byte input limit — shorten the address and save again"
    )
}

/// Under the write lock, keep only the credentials currently used by this exact endpoint.
fn verified_keep_credentials(
    endpoint: &str,
    old_mode: &str,
    old_url: &str,
    credentials: &ProxyCredentials,
) -> Result<String, String> {
    if old_mode != ProxyMode::Custom.to_value() || old_url.trim().is_empty() {
        return Err(keep_unverified_error());
    }
    if raw_userinfo_erased_by_url_preprocessing(old_url) {
        return Err(keep_unverified_error());
    }
    let effective = effective_proxy_url(old_url, credentials);
    let current = match analyze_custom_proxy_input(&effective) {
        Ok(current) => current,
        Err(ProxyInputRejection::Refused(_)) => return Err(keep_unverified_error()),
        Err(size_error) => {
            if oversized_proxy_endpoint(&effective).as_deref() != Some(endpoint) {
                return Err(keep_unverified_error());
            }
            return Err(if matches!(size_error, ProxyInputRejection::OriginalTooLong)
                && old_url.len() > proxy_tunnels::MAX_INPUT_BYTES
            {
                original_over_limit_error()
            } else {
                rebuilt_over_limit_error()
            });
        }
    };
    if current.endpoint != endpoint {
        return Err(keep_unverified_error());
    }
    current
        .userinfo
        .ok_or_else(credentials_unavailable_error)
}

/// Identify the endpoint for a length diagnostic only. Never dial this reconstructed address.
fn oversized_proxy_endpoint(effective: &str) -> Option<String> {
    let trimmed = effective.trim();
    // Validate the original host before stripping userinfo.
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let endpoint_only = match split_stored_userinfo(trimmed) {
        Some((endpoint, _)) => endpoint,
        None => {
            // Refuse ambiguous attribution when only the URL parser found credentials.
            let parser_userinfo = protocol_userinfo(&parsed);
            if parser_userinfo.is_some() || protocol_authority_has_userinfo(trimmed) {
                return None;
            }
            trimmed.to_string()
        }
    };
    validate_proxy_endpoint(&endpoint_only).ok()
}

fn split_stored_userinfo(url: &str) -> Option<(String, String)> {
    split_proxy_credentials(url).or_else(|| shorthand_split(url))
}

/// A blank prefill must not silently clear the account on an unchanged endpoint.
fn blank_prefill_names_authenticated_endpoint(
    old_url: &str,
    credentials: &ProxyCredentials,
    endpoint: &str,
) -> bool {
    let effective = effective_proxy_url(old_url, credentials);
    inspect_custom_proxy_input(&effective).is_ok_and(|current| {
        current.endpoint == endpoint && current.userinfo.is_some()
    })
}

/// SOCKS preserves explicit empty userinfo as a request to clear credentials.
fn explicit_empty_socks_userinfo(endpoint: &str, userinfo: &str) -> bool {
    let socks = endpoint
        .split_once("://")
        .is_some_and(|(scheme, _)| matches!(scheme.to_ascii_lowercase().as_str(), "socks5" | "socks5h"));
    socks && (userinfo.is_empty() || userinfo == ":")
}

fn prepare_save(
    mode: &str,
    inspected: Option<&InspectedCustomProxy>,
    disk: Option<&(String, String)>,
    credentials: &ProxyCredentials,
) -> Result<(String, String, CredentialUpdate), String> {
    let Some(inspected) = inspected else {
        // Leaving custom mode drops the held credentials — the file will
        // say the same once it commits. Non-custom modes persist no URL.
        return Ok((mode.to_string(), String::new(), CredentialUpdate::Forget));
    };
    let endpoint = inspected.endpoint.clone();
    let old_mode = disk.map(|(mode, _)| mode.as_str()).unwrap_or("");
    let old_url = disk.map(|(_, url)| url.as_str()).unwrap_or("");
    // Compare against the page prefill even if the legacy URL no longer passes validation.
    // An unedited prefill must never clear credentials hidden by URL normalization.
    if inspected.userinfo.is_none()
        && old_mode == ProxyMode::Custom.to_value()
        && raw_userinfo_erased_by_url_preprocessing(old_url)
    {
        let prefilled = displayed_proxy_url(old_url, credentials);
        if (!prefilled.is_empty() && prefilled == endpoint)
            || (prefilled.is_empty()
                && blank_prefill_names_authenticated_endpoint(old_url, credentials, &endpoint))
        {
            return Err(format!(
                "{PROXY_ENDPOINT_INVALID_PREFIX}: the saved address carries credentials \
                 that cannot be read back safely — re-enter the proxy URL with its \
                 username and password"
            ));
        }
    }
    let update = match inspected.userinfo.as_deref() {
        Some(CREDENTIALS_KEEP_TOKEN) => {
            let (old_mode, old_url) = disk.ok_or_else(keep_unverified_error)?;
            let userinfo = verified_keep_credentials(&endpoint, old_mode, old_url, credentials)?;
            CredentialUpdate::Remember(endpoint.clone(), userinfo)
        }
        Some(userinfo) if explicit_empty_socks_userinfo(&endpoint, userinfo) => CredentialUpdate::Forget,
        Some(userinfo) => CredentialUpdate::Remember(endpoint.clone(), userinfo.to_string()),
        None => CredentialUpdate::Forget,
    };
    let effective = match &update {
        CredentialUpdate::Remember(_, userinfo) => insert_proxy_userinfo(&endpoint, userinfo),
        CredentialUpdate::Forget => endpoint.clone(),
    };
    if parse_custom_proxy_url(&effective).is_none() {
        return Err(if effective.len() > proxy_tunnels::MAX_INPUT_BYTES {
            rebuilt_over_limit_error()
        } else {
            format!("{PROXY_ENDPOINT_INVALID_PREFIX}: the endpoint is not a valid proxy URL")
        });
    }
    Ok((ProxyMode::Custom.to_value(), endpoint, update))
}

fn inspect_proxy_save(mode: &str, url: &str) -> Result<(String, Option<InspectedCustomProxy>), String> {
    let mode = ProxyMode::parse(mode).ok_or_else(|| format!("unknown proxy mode: {mode}"))?;
    let inspected = if mode == ProxyMode::Custom {
        // Only settings can echo the keep marker.
        match keep_token_endpoint(url) {
            Some(endpoint) => Some(inspect_keep_token_echo(&endpoint)?),
            None => Some(inspect_custom_proxy_input(url)?),
        }
    } else {
        if !url.trim().is_empty() {
            return Err(format!(
                "proxy_url must be empty in {} mode",
                mode.to_value()
            ));
        }
        None
    };
    Ok((mode.to_value(), inspected))
}

/// Commit the file before publishing credentials under the same write lock.
pub fn proxy_config_set_with(
    store: Option<&std::path::Path>,
    credentials: &ProxyCredentials,
    mode: &str,
    url: &str,
) -> Result<ProxyConfigView, String> {
    let (mode, inspected) = inspect_proxy_save(mode, url)?;
    let _guard = crate::omta_config_write_lock();
    // Read under the lock so Keep verifies the latest committed endpoint.
    let disk = read_proxy_config_readable_at(store);
    let (old_mode, old_url) = match &disk {
        Some((mode, url)) => (mode.clone(), url.clone()),
        None => (ProxyMode::System.to_value(), String::new()),
    };
    let (mode, stored_url, update) =
        prepare_save(&mode, inspected.as_ref(), disk.as_ref(), credentials)?;
    #[cfg(test)]
    let stored_url_tag = stored_url.clone();
    // restart_required is decided by whether the WebView args actually
    // CHANGE (startup-time on forced platforms) — not by the platform alone.
    let old_args = webview_browser_args_for(&old_mode, &old_url);
    let new_args = webview_browser_args_for(&mode, &stored_url);
    let mut cfg = crate::read_config_at(store);
    cfg["proxy_mode"] = serde_json::Value::String(mode.clone());
    cfg["proxy_url"] = serde_json::Value::String(stored_url);
    crate::write_config_at(store, &cfg)?;
    #[cfg(test)]
    {
        let store_tag = store.map(|p| p.display().to_string()).unwrap_or_default();
        test_sync::pause(&mode, &stored_url_tag, &store_tag);
    }
    match update {
        CredentialUpdate::Remember(endpoint, userinfo) => {
            credentials.remember(&endpoint, &userinfo)
        }
        CredentialUpdate::Forget => credentials.forget_all(),
    }
    proxy_config_view_with(store, credentials, old_args != new_args)
}

/// Pause one selected save between the file commit and credential publication.
#[cfg(test)]
mod test_sync {
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Mutex;

    static ARMED: Mutex<Option<(&'static str, &'static str, String)>> = Mutex::new(None);
    static NOTIFY: Mutex<Option<Sender<()>>> = Mutex::new(None);
    static RESUME: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    static SERIES: Mutex<()> = Mutex::new(());

    /// Serialize the sync-point tests against each other.
    pub(crate) fn series_lock() -> std::sync::MutexGuard<'static, ()> {
        SERIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn arm_before_credential_publish(
        expect: (&'static str, &'static str, String),
    ) -> (Receiver<()>, Sender<()>) {
        let (notify_tx, notify_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        *ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(expect);
        *NOTIFY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(notify_tx);
        *RESUME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(resume_rx);
        (notify_rx, resume_tx)
    }

    pub(crate) fn pause(mode: &str, stored_url: &str, store_tag: &str) {
        let hit = {
            let mut armed = ARMED
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match armed.as_ref() {
                Some((m, u, s)) if *m == mode && *u == stored_url && s == store_tag => {
                    // Take the arm (disarm) before blocking.
                    armed.take().is_some()
                }
                _ => false,
            }
        };
        if hit {
            let notify = NOTIFY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let resume = RESUME
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let (Some(notify), Some(resume)) = (notify, resume) {
                let _ = notify.send(());
                let _ = resume.recv();
            }
        }
    }
}

/// The `ProxyConfigView` of the stored config. `url` is what the page may
/// see ([`displayed_proxy_url`]); `restart_required` is a save-time delta
/// and false on a plain read.
pub fn proxy_config_view_with(
    store: Option<&std::path::Path>,
    credentials: &ProxyCredentials,
    restart_required: bool,
) -> Result<ProxyConfigView, String> {
    let cfg = crate::read_config_at(store);
    let (mode, url) = proxy_config_pair(&cfg);
    let (host, port) = saved_server_endpoint_from(&cfg);
    let effective_url = effective_proxy_url(&url, credentials);
    let needs_reentry = mode == ProxyMode::Custom.to_value()
        && (parse_custom_proxy_url(&effective_url).is_none()
            || raw_userinfo_erased_by_url_preprocessing(&url));
    Ok(ProxyConfigView {
        egress_active: self::proxy_tunnels::egress_active(&mode, &effective_url, &host, port),
        url: displayed_proxy_url(&url, credentials),
        mode,
        webview_policy: webview_policy(),
        restart_required,
        needs_reentry,
        credential_storage: Some("memory"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    mod normalization;
    mod persistence;
    mod shorthand;
    mod socks;

    fn with_temp_store(f: impl FnOnce(std::path::PathBuf)) {
        let directory = tempfile::tempdir().unwrap();
        f(directory.path().join("proxy.json"));
    }
}

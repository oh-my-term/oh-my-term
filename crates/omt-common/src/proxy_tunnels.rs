//! Proxy tunnel helpers (#3 三档代理；comment #622 下沉 omt-common——公开仓
//! omtc 与私有仓 omtn 共用同一实现，omtn 经 workspace git-tag 依赖引用)。
//!
//! Three modes (the user-facing "三档"):
//!   none   — connect directly; env proxy variables are deliberately ignored
//!            (tokio-tungstenite never read them anyway — this mode pins that
//!            fact as a contract instead of an accident).
//!   system — resolve the proxy from the environment, curl/wget semantics:
//!            for a wss target https_proxy ‖ HTTPS_PROXY → all_proxy ‖
//!            ALL_PROXY → http_proxy ‖ HTTP_PROXY, minus no_proxy exclusions.
//!   custom — tunnel through the configured URL.
//!
//! Only the transport changes; the TARGET stays pinned by the caller's origin
//! checks (issue #128) — a proxy is a path, never a destination.

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Proxy mode selected by the user (global config or per-connection
/// override from omta).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    None,
    System,
    Custom,
}

impl ProxyMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "system" => Some(Self::System),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// The persisted/serialized mode string.
    pub fn to_value(&self) -> String {
        match self {
            Self::None => "none".to_string(),
            Self::System => "system".to_string(),
            Self::Custom => "custom".to_string(),
        }
    }
}

/// Response shape of `proxy_config_get`/`proxy_config_set` — identical on
/// every shell so omta's settings page renders one matrix.
#[derive(Debug, serde::Serialize)]
pub struct ProxyConfigView {
    pub mode: String,
    pub url: String,
    /// forced | system — can this platform's WebView leg be pinned to the
    /// config (win/linux yes; mac/android follow the OS).
    pub webview_policy: &'static str,
    /// WebView args are startup-time on forced platforms: true when this
    /// save changes the args the next window build would use.
    pub restart_required: bool,
    /// Does the config actually resolve to a proxy for the saved server
    /// origin (system mode depends on env)? omta's P2P relay-only gate
    /// consumes this — the UDP data plane has no proxy path (#3 §0a-4), so
    /// "which mode is set" alone is not the answer, "does a proxy engage"
    /// is.
    pub egress_active: bool,
    /// issue #16 W9-04 (r2): where THIS shell keeps the proxy credentials —
    /// `"memory"` (the desktop shell holds them for the current run only) or
    /// `"platform"` (the mobile shells store the URL in the system keystore).
    /// OPTIONAL and omitted when unset: shells that do not report the bit
    /// (older desktop shells wrote the credentials to the file in
    /// plaintext) must not inherit the "kept in memory only" promise — the
    /// page falls back to a neutral wording when the field is absent.
    /// Capability-bit pattern, no OMTN_CONTRACT bump.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_storage: Option<&'static str>,
    /// r3-h (review omtn-p3d-r5 [P2]): the stored custom URL cannot be used
    /// by ANY egress leg — a refused startup migration left a value whose
    /// rebuilt form (canonical endpoint plus its credentials) does not
    /// parse, or the value is otherwise unusable. The page must say it has
    /// to be re-entered; `url` already carries only the credential-free
    /// authority it may safely prefill. False on shells that never produce
    /// such a state (mobile) and on every non-custom mode.
    pub needs_reentry: bool,
}

/// Shared `proxy_config_set` validation. Returns the normalized
/// (mode-value, url) to persist — non-custom modes carry an empty url, and
/// the persisted custom url is the REAL one (credentials included;
/// redaction is for display/logs only).
pub fn validate_proxy_set(mode: &str, url: &str) -> Result<(String, String), String> {
    let mode = ProxyMode::parse(mode).ok_or_else(|| format!("unknown proxy mode: {mode}"))?;
    let url = url.trim().to_string();
    match mode {
        ProxyMode::Custom => {
            if ProxyUrl::parse(&url).is_none() {
                return Err(format!(
                    "custom proxy needs a valid http:// or socks5:// URL: {}",
                    ProxyUrl::redact(&url)
                ));
            }
        }
        _ => {
            if !url.is_empty() {
                return Err(format!(
                    "proxy_url must be empty in {} mode",
                    mode.to_value()
                ));
            }
        }
    }
    Ok((mode.to_value(), url))
}

/// Whether the given config engages a proxy for a connection to
/// host:port. A custom URL that fails to parse counts as ACTIVE: every
/// tunneled leg errors on it anyway, so P2P must not become the one leg
/// that silently goes direct.
pub fn egress_active(mode: &str, url: &str, target_host: &str, target_port: u16) -> bool {
    match ProxyMode::parse(mode) {
        Some(ProxyMode::None) => false,
        Some(ProxyMode::System) => system_proxy_for(target_host, target_port).is_some(),
        Some(ProxyMode::Custom) => {
            let _ = url;
            true
        }
        None => false,
    }
}

/// Build the TCP stream to the proxy's far side (HTTP CONNECT or socks5),
/// yielding a raw tunnel for TLS+WS upgrade via
/// `client_async_tls_with_config`. Shared by every shell's ws_proxy —
/// neither the connector nor TLS is involved here, so there is exactly one
/// copy of the framing.
pub async fn tunnel_stream(
    proxy: &ProxyUrl,
    target_host: &str,
    target_port: u16,
    connect_timeout: Duration,
) -> Result<TcpStream, String> {
    let stream = if proxy.is_socks5() {
        use tokio_socks::tcp::socks5::Socks5Stream;
        // socks5h semantics: pass the HOSTNAME (the proxy resolves it).
        // http::Uri::host() returns IPv6 literals BRACKETED — socks5h wants
        // the bare name, strip them.
        let target_host = target_host.trim_start_matches('[').trim_end_matches(']');
        let addr = (proxy.host(), proxy.port());
        let target = (target_host, target_port);
        let stream = match proxy.socks_credentials() {
            Some((user, pass)) => Socks5Stream::connect_with_password(addr, target, user, pass)
                .await
                .map_err(|e| format!("{} socks5: {e}", proxy.display))?,
            None => Socks5Stream::connect(addr, target)
                .await
                .map_err(|e| format!("{} socks5: {e}", proxy.display))?,
        };
        stream.into_inner()
    } else {
        connect_through_http_proxy(proxy, target_host, target_port, connect_timeout).await?
    };
    stream.set_nodelay(true).map_err(|e| format!("proxy TCP_NODELAY: {e}"))?;
    Ok(stream)
}

/// A validated proxy URL (http:// or socks5://, optional userinfo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUrl {
    /// scheme://[***@]host[:port] — credentials REDACTED, safe for logs and
    /// :error payloads to the renderer.
    pub display: String,
    scheme: ProxyScheme,
    host: String,
    port: u16,
    /// Basic-auth value for CONNECT (only set for http-style proxies).
    basic_auth: Option<String>,
    /// Username/password for the socks5 handshake (userinfo of a socks5 URL).
    socks_auth: Option<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyScheme {
    Http,
    Socks5,
}

/// Raw-byte cap for a user-supplied proxy URL. Checked on the ORIGINAL
/// bytes (before any trim) by the shell's common input gate, and by
/// [`ProxyUrl::parse`] on what it is about to interpret. One constant so
/// every entry and display path agrees on the number.
pub const MAX_INPUT_BYTES: usize = 4096;

impl ProxyScheme {
    /// URL-semantics defaults (a bare `http://h` proxy listens on 80), NOT
    /// conventional proxy ports — an explicit port always wins.
    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Socks5 => 1080,
        }
    }
}

impl ProxyUrl {
    /// Parse and validate a user-supplied proxy URL. Rejects anything that
    /// is not http(s)/socks5 with a host (empty host, junk port, unknown
    /// scheme → None; the caller turns that into a config error). Inputs
    /// beyond 4 KiB are rejected outright — a renderer can only hurt itself
    /// with those, but parsing gigabytes first is silly.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        if input.len() > MAX_INPUT_BYTES {
            return None;
        }
        let (scheme_str, rest) = input.split_once("://")?;
        // https:// proxies (TLS to the proxy itself) are OUT OF SCOPE for
        // P1: nobody terminates that TLS leg in this design, and pretending
        // otherwise would send a plaintext CONNECT (credentials included) to
        // a TLS listener. Rejected loudly at parse; revisit with a rustls
        // proxy-leg connector if a deployment ever needs it.
        let scheme = match scheme_str.to_ascii_lowercase().as_str() {
            "http" => ProxyScheme::Http,
            "socks5" | "socks5h" => ProxyScheme::Socks5,
            _ => return None,
        };
        // authority only — a proxy URL with a path/query is a config mistake.
        let authority = rest.split(['/', '?', '#']).next()?;
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        if hostport.is_empty() {
            return None;
        }
        let (host, port) = match hostport.rsplit_once(':') {
            // IPv6 literal: [::1]:1080 — require the brackets form.
            Some((h, p)) if h.starts_with('[') && h.ends_with(']') => {
                (h[1..h.len() - 1].to_string(), p.parse().ok()?)
            }
            // bare IPv6 without brackets and with a port is ambiguous → reject
            Some((h, _)) if h.contains(':') => return None,
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (hostport.to_string(), scheme.default_port()),
        };
        if host.is_empty() || port == 0 {
            return None;
        }
        let (basic_auth, socks_auth) = match (scheme, userinfo) {
            (ProxyScheme::Http, Some(u)) => {
                use base64::Engine as _;
                (
                    Some(format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD.encode(u)
                    )),
                    None,
                )
            }
            // socks5 userinfo is the handshake username/password, not Basic.
            (ProxyScheme::Socks5, Some(u)) => {
                let (user, pass) = u.split_once(':').unwrap_or((u, ""));
                (None, Some((user.to_string(), pass.to_string())))
            }
            _ => (None, None),
        };
        let display = format!(
            "{scheme}://{}{host}:{port}",
            if userinfo.is_some() { "***@" } else { "" },
            scheme = scheme_str.to_ascii_lowercase(),
        );
        Some(Self {
            display,
            scheme,
            host,
            port,
            basic_auth,
            socks_auth,
        })
    }

    pub fn is_socks5(&self) -> bool {
        self.scheme == ProxyScheme::Socks5
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// socks5 username/password from the URL userinfo, if any.
    pub fn socks_credentials(&self) -> Option<(&str, &str)> {
        self.socks_auth
            .as_ref()
            .map(|(u, p)| (u.as_str(), p.as_str()))
    }

    /// scheme://host:port with NO userinfo — the shape browser proxy args
    /// and WebView proxy settings accept (credentials are never valid there;
    /// sending the redacted `***@` form would be a literal bogus userinfo).
    /// P1 ships the mechanism + tests; the P2 WebView legs (wry proxy_url /
    /// --proxy-server) are its first live callers.
    #[allow(dead_code)]
    pub fn endpoint(&self) -> String {
        let scheme = match self.scheme {
            ProxyScheme::Http => "http",
            ProxyScheme::Socks5 => "socks5",
        };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{scheme}://{host}:{}", self.port)
    }

    /// The DISPLAY boundary for an arbitrary (possibly malformed) proxy URL:
    /// `scheme://[***@]host:port` with an explicit port, or the empty string
    /// when the value cannot be parsed as a supported proxy URL. Credentials
    /// are replaced by `***`; everything beyond the authority — path, query,
    /// fragment — is DROPPED, because a path/query can carry a pasted token
    /// too (r3-i, review omtn-p3d-r6 [P2]: the old redactor only masked the
    /// userinfo and kept the suffix, so a refused value reached the settings
    /// page with its query string intact).
    ///
    /// Unparseable input yields nothing rather than the raw bytes: echoing
    /// unknown input is exactly how a password would leak. The output keeps
    /// the URL parser's own host form (special-scheme hosts lowercased,
    /// IPv6 bracketed) and the default port the tunnel would dial (80 for
    /// http, 1080 for socks), so logs, error payloads and the settings-page
    /// prefill all show the same repair target. The function has no length
    /// bound: a longer userinfo is MORE reason to redact, never less; the
    /// bounded twin [`ProxyUrl::redact_within`] exists for refusal paths
    /// that must not parse an unbounded renderer string.
    ///
    /// r3-j (review omtn-p3d-r7 [P2]): the display must agree with the
    /// tunnel about WHERE THE AUTHORITY IS before naming any field. The
    /// tunnel parser ends it at `/ ? #` only, while WHATWG also treats `\`
    /// as a separator for special schemes. For
    /// `http://first.invalid\path@second.invalid:80` the tunnel puts
    /// `first.invalid\path` in the userinfo and dials `second.invalid`,
    /// whereas the URL parser names `first.invalid` as the host — a value
    /// either view could turn into a misleading "proxy host" and, in the
    /// first view, a userinfo fragment shown as the address. Conflicting
    /// interpretations therefore display NOTHING; unambiguous values keep
    /// the URL parser's canonical spelling. The desktop's refusal/migration
    /// rule still uses its own outer-host authority boundary; this function
    /// only decides what may be printed.
    ///
    /// r3-k (review omtn-p3d-r8 [P2]): matching authority END POSITIONS is
    /// not enough — the two parsers can agree where the authority stops and
    /// still name different hosts. `url::Url` percent-DECODES an ASCII host
    /// (`pro%78y.invalid` → `proxy.invalid`), while the tunnel dials the
    /// literal bytes (`pro%78y.invalid`). Printing the decoded name sends
    /// the user after a host that is not the one being connected to. The
    /// display therefore also requires the two views to name the same
    /// target; only canonical spellings that change nothing (ASCII case,
    /// IPv6 brackets, IDN punycode / opaque-host percent serialization) are
    /// allowed. Anything else is omitted like an authority conflict.
    ///
    /// r3-l (review omtn-p3d-r9 [P2]): two corrections at that comparison.
    /// IP literals are equal when they parse to the same address
    /// (`2001:0db8:0:0:0:0:0:1` = URL parser's `2001:db8::1`), not when the
    /// strings match; and a non-ASCII name that ALSO carries a percent
    /// escape is never renamed by IDNA — decoding happens first, so the
    /// punycode spelling can name a different host than the tunnel dials.
    ///
    /// r3-n (review omtn-p3d-r11 [P2]): the SOCKS family is handled by
    /// [`ProxyUrl::redact_socks`] — a whole-URL parse deletes TAB/CR/LF
    /// before it reads the host, so the printed name could be one the
    /// tunnel never dials. The opaque host is serialized from the dialed
    /// bytes instead; a host the serializer refuses displays nothing.
    pub fn redact(input: &str) -> String {
        let input = input.trim();
        if let Some((scheme, rest)) = input.split_once("://") {
            if tunnel_authority_end(rest) != url_authority_end(rest, scheme) {
                return String::new();
            }
            let scheme = scheme.to_ascii_lowercase();
            if matches!(scheme.as_str(), "socks5" | "socks5h") {
                return Self::redact_socks(input, &scheme);
            }
        }
        let parsed = match url::Url::parse(input) {
            Ok(parsed) => parsed,
            Err(_) => return String::new(),
        };
        let scheme = parsed.scheme().to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "socks5" | "socks5h") {
            return String::new();
        }
        let Some(host) = parsed.host_str() else {
            return String::new();
        };
        let default_port = if scheme == "http" { 80 } else { 1080 };
        let port = parsed.port().unwrap_or(default_port);
        // The tunnel view of the same bytes. `parse` is only a cross-check
        // here; values it refuses (over the byte cap, no explicit IPv6
        // port) are not dialable at all and keep the display they had.
        if input.len() <= MAX_INPUT_BYTES
            && let Some(tunnel) = Self::parse(input)
            && (tunnel.port != port || !hosts_name_the_same_target(&tunnel.host, host, &scheme))
        {
            return String::new();
        }
        let has_auth = !parsed.username().is_empty() || parsed.password().is_some();
        format!(
            "{scheme}://{}{host}:{port}",
            if has_auth { "***@" } else { "" }
        )
    }

    /// [`ProxyUrl::redact`] for the SOCKS family, whose host is OPAQUE:
    /// the URL parser does not decode or punycode it, it percent-encodes
    /// the non-ASCII bytes. Building the display from a WHOLE-URL parse
    /// would quietly delete a TAB/CR/LF inside the host (WHATWG removes
    /// them before reading any component) and print a different name than
    /// the tunnel dials. This branch therefore takes the host from the
    /// same literal authority split as [`ProxyUrl::parse`] and serializes
    /// those bytes with `Host::parse_opaque`, which REFUSES TAB/CR/LF (and
    /// the other forbidden opaque-host characters) instead of dropping
    /// them — such a value displays nothing, like every other value the
    /// two views cannot agree on. An existing ASCII escape (`%78`) and the
    /// opaque-host percent-encoding of non-ASCII bytes are the same
    /// serialization the URL parser produces for the same target.
    fn redact_socks(input: &str, scheme: &str) -> String {
        let Some((_, rest)) = input.split_once("://") else {
            return String::new();
        };
        // r3-o (review omtn-p3d-r12 [P2]): the PORT is the whole URL's
        // interpretation, not the literal tail's. The URL library records an
        // empty port as absent (→ the protocol default) and refuses `+1080`
        // and other non-digit text; a Rust integer parse accepted `+1080`
        // (printed as a legal port the runtime refuses) and rejected the
        // empty port (the whole usable old address disappeared from
        // Settings). Only the HOST still comes from the literal authority
        // below, because a whole-URL parse deletes TAB/CR/LF before reading
        // it.
        let Ok(parsed) = url::Url::parse(input) else {
            return String::new();
        };
        let port = parsed.port().unwrap_or(ProxyScheme::Socks5.default_port());
        // r3-o (review omtn-p3d-r12 [P2]): whether AUTHENTICATION EXISTS is
        // the whole URL's reading too — an explicit empty userinfo (`:`)
        // folds to no username/password. The old raw-byte test (`userinfo`
        // non-empty) printed `***@` for `socks5://:@host`, so the Settings
        // page received a literal `***` account as its editable prefill and
        // would save it. This is the same judgement the page's Keep decision
        // uses (`displayed_proxy_url`): a placeholder appears only for
        // credentials the URL parser actually attributes.
        let has_auth = !parsed.username().is_empty() || parsed.password().is_some();
        let Some(serialized) = Self::socks_display_host(rest) else {
            return String::new();
        };
        format!(
            "{scheme}://{}{serialized}:{port}",
            if has_auth { "***@" } else { "" },
        )
    }

    /// The SOCKS host as the URL parser serializes the *dialed* bytes:
    /// split the literal authority like [`ProxyUrl::parse`] (last `@`,
    /// bracketed IPv6, no bare-IPv6-with-port ambiguity) and run
    /// `Host::parse_opaque`, which refuses TAB/CR/LF instead of deleting
    /// them. Shared by both display readings (`redact` keeps the URL
    /// library's port/auth; [`ProxyUrl::redact_literal`] takes the literal
    /// entry's port/auth), so the host is always the one the tunnel dials.
    fn socks_display_host(rest: &str) -> Option<String> {
        let host = literal_host(rest)?;
        url::Host::parse_opaque(host)
            .ok()
            .map(|host| host.to_string())
    }

    /// [`ProxyUrl::redact`] for a consumer whose ACTUAL entry parses the
    /// original string ([`ProxyUrl::parse`]) rather than a whole-URL view:
    /// the omtc WS leg (`omtc proxy status`, its stored/env error messages)
    /// and the mobile shells' WS leg. Their runtime/validation gate is the
    /// literal parser, so the status must interpret the PORT and the AUTH
    /// BRANCH the same way:
    ///
    /// * `socks5://h:` and `socks5://h:10\t80` are REFUSED by the literal
    ///   parser → the address displays nothing (the URL library would have
    ///   dropped the TAB/invented 1080 and printed a usable-looking value);
    /// * `socks5://h:+1080` IS dialed as port 1080 → the address displays
    ///   `:1080` (the URL library refuses `+1080` and used to blank a usable
    ///   endpoint);
    /// * a userinfo the URL library deletes (TAB/CR/LF in the username or
    ///   password) still selects the password branch at runtime → it gets
    ///   the `***@` placeholder, including an explicit empty userinfo
    ///   (`:@`), which the literal parser reads as `Some(("", ""))`.
    ///
    /// The HOST still comes from the original authority through the same
    /// opaque serializer as the other displays, and path/query/fragment are
    /// dropped — a value the two views cannot agree on still displays
    /// nothing. The desktop's EDITABLE address keeps [`ProxyUrl::redact`]
    /// (URL-library) semantics; it is the page's prefill, not a read-only
    /// status line for a literal entry.
    pub fn redact_literal(input: &str) -> String {
        let input = input.trim();
        let Some((scheme, rest)) = input.split_once("://") else {
            // `ProxyUrl::parse` also requires the literal separator: this is
            // not an address the literal consumer would dial.
            return String::new();
        };
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "socks5" | "socks5h") {
            return String::new();
        }
        let Some(tunnel) = Self::parse(input) else {
            // Rejected by the consumer's own gate: no usable port/host to
            // report.
            return String::new();
        };
        if tunnel_authority_end(rest) != url_authority_end(rest, &scheme) {
            // The two parsers disagree about where the authority ends (the
            // HTTP `\` rule): naming any field could slice credentials into
            // a host. Omit, like `redact`.
            return String::new();
        }
        if tunnel.is_socks5() {
            let Some(serialized) = Self::socks_display_host(rest) else {
                return String::new();
            };
            return format!(
                "{scheme}://{}{serialized}:{}",
                if tunnel.socks_auth.is_some() {
                    "***@"
                } else {
                    ""
                },
                tunnel.port(),
            );
        }
        // HTTP family: the display host is the URL parser's spelling, after
        // proving it names the same target the tunnel dials (r3-k/r3-l
        // percent/IDN/IPv6 rules). The port is NOT handed to the URL parser
        // (it refuses `+80`, which the literal entry dials): canonicalize
        // just the literal HOST with a placeholder port.
        let Some(literal) = literal_host(rest) else {
            return String::new();
        };
        let Ok(canonical) = url::Url::parse(&format!("{scheme}://{literal}:1")) else {
            return String::new();
        };
        let Some(host) = canonical.host_str() else {
            return String::new();
        };
        if !hosts_name_the_same_target(&tunnel.host, host, &scheme) {
            return String::new();
        }
        format!(
            "{scheme}://{}{host}:{}",
            if tunnel.basic_auth.is_some() {
                "***@"
            } else {
                ""
            },
            tunnel.port(),
        )
    }

    /// [`ProxyUrl::redact`] for a value whose length is not yet bounded
    /// (typically a rejected renderer-supplied proxy URL): anything over
    /// `max_bytes` RAW bytes is never handed to a parser — the display is
    /// empty. Callers still reject the value through their own gate; this
    /// only keeps the error path from parsing an unbounded string.
    pub fn redact_within(input: &str, max_bytes: usize) -> String {
        if input.len() > max_bytes {
            return String::new();
        }
        Self::redact(input)
    }
}

/// Whether the tunnel's literal host — the bytes handed to
/// `TcpStream::connect` — names the same target as the URL parser's display
/// host. Allowed spellings change no dialing semantics:
///
/// * ASCII case (DNS names are case-insensitive);
/// * an IPv6 spelling of the same address (`2001:0db8:0:0:0:0:0:1` vs the
///   URL parser's compressed `2001:db8::1`, with or without brackets);
/// * an internationalized name: the URL parser's IDNA punycode for special
///   schemes (`bücher.example` → `xn--bcher-kva.example`) or its
///   opaque-host percent serialization for non-special ones
///   (`socks5://bücher.example` → `b%C3%BCcher.example`).
///
/// NOT allowed for a special scheme (http): percent-DECODING a host.
/// `pro%78y.invalid` and `proxy.invalid` are different names; the tunnel
/// resolves the former and the URL parser prints the latter. The same
/// applies when a percent escape hides behind an IDN label
/// (`bücher.pro%78y.invalid`): WHATWG decodes before it punycodes, so the
/// IDN spelling is not proof that the dialed bytes are unchanged.
///
/// r3-m (review omtn-p3d-r10 [P2]): a SOCKS host is OPAQUE — the URL parser
/// does not decode or punycode it, it percent-encodes the non-ASCII bytes
/// and keeps an existing escape as typed (`bücher.pro%78y.invalid` →
/// `b%C3%BCcher.pro%78y.invalid`). The tunnel dials the original bytes, so
/// that serialization names the SAME target and the literal `%78` is part
/// of the safe display. The percent gate therefore applies to special
/// schemes only; applying it to every scheme emptied these SOCKS displays.
fn hosts_name_the_same_target(tunnel_host: &str, shown_host: &str, scheme: &str) -> bool {
    fn bare(host: &str) -> &str {
        host.strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host)
    }
    let tunnel = bare(tunnel_host);
    let shown = bare(shown_host);
    if tunnel.eq_ignore_ascii_case(shown) {
        return true;
    }
    // Two IPv6 spellings can name the same address without being the same
    // string: `2001:0db8:0:0:0:0:0:1` is the same literal as the URL
    // parser's compressed `2001:db8::1`. Compare the ADDRESS VALUE here;
    // the display keeps the URL parser's compressed spelling. r3-l (review
    // omtn-p3d-r9 [P2]).
    if let (Ok(tunnel_addr), Ok(shown_addr)) = (
        tunnel.parse::<std::net::Ipv6Addr>(),
        shown.parse::<std::net::Ipv6Addr>(),
    ) {
        return tunnel_addr == shown_addr;
    }
    // Only a non-ASCII tunnel host can be renamed by serialization: an
    // ASCII one is either spelled identically or decoded to a different
    // name (the case this check exists for).
    //
    // A percent escape disables the IDN allowance for SPECIAL schemes.
    // WHATWG decodes `%XX` BEFORE it punycodes a Unicode label, so
    // `http://bücher.pro%78y.invalid` is shown as
    // `xn--bcher-kva.proxy.invalid` while the tunnel dials the literal
    // bytes including `%78`. That is the same "decoded a different host"
    // defect as a pure-ASCII name, only hidden behind an IDN label.
    //
    // r3-m (review omtn-p3d-r10 [P2]): for the SOCKS family the host is
    // opaque — no decoding, no punycode, the original escape stays literal
    // in the URL parser's serialization too. Comparing that serialization
    // with the shown host is how the parent version displayed
    // `socks5://bücher.pro%78y.invalid`; gating on `%` alone emptied it.
    let percent_blocks_idna = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    );
    if tunnel.is_ascii() {
        return false;
    }
    if percent_blocks_idna && tunnel.contains('%') {
        return false;
    }
    if let Ok(canonical) = url::Host::parse(tunnel)
        && canonical.to_string().eq_ignore_ascii_case(shown)
    {
        return true;
    }
    if let Ok(serialized) = url::Url::parse(&format!("{scheme}://{tunnel}:1"))
        && serialized
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(shown))
    {
        return true;
    }
    false
}

/// The literal host of an authority tail (after `scheme://`): last `@`
/// splits the userinfo, brackets stay on an IPv6 literal, and a bare
/// IPv6-with-port is refused exactly like [`ProxyUrl::parse`]. No
/// serialization here — the SOCKS display runs `Host::parse_opaque` on it,
/// the HTTP display lets the URL parser canonicalize just this host.
fn literal_host(rest: &str) -> Option<&str> {
    let authority = &rest[..tunnel_authority_end(rest)];
    let hostport = match authority.rsplit_once('@') {
        Some((_, hostport)) => hostport,
        None => authority,
    };
    if hostport.is_empty() {
        return None;
    }
    let host = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let tail = &hostport[close + 1..];
        if !tail.is_empty() && !tail.starts_with(':') {
            return None;
        }
        &hostport[..=close]
    } else {
        match hostport.rsplit_once(':') {
            Some((host, _)) if host.contains(':') => return None,
            Some((host, _)) => host,
            None => hostport,
        }
    };
    if host.is_empty() || host == "[]" {
        return None;
    }
    Some(host)
}

/// Where the literal tunnel splitter ends the authority — the same
/// `/ ? #` set as [`ProxyUrl::parse`].
fn tunnel_authority_end(rest: &str) -> usize {
    rest.find(['/', '?', '#']).unwrap_or(rest.len())
}

/// Where WHATWG ends the authority: `/ ? #` for every scheme, plus `\` for
/// the special ones (http/https/ws/wss).
fn url_authority_end(rest: &str, scheme: &str) -> usize {
    let special = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    );
    rest.find(|c: char| c == '/' || c == '?' || c == '#' || (special && c == '\\'))
        .unwrap_or(rest.len())
}

/// Resolve the proxy for a wss target under `system` mode (curl semantics).
/// Returns None when no env proxy applies (direct connect) or the value is
/// unparseable — an unparseable env proxy is IGNORED like curl's
/// "a malformed URL makes the variable ignored, not fatal" behavior.
pub fn system_proxy_for(target_host: &str, target_port: u16) -> Option<ProxyUrl> {
    if no_proxy_excludes(target_host, target_port) {
        return None;
    }
    for name in [
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "http_proxy",
        "HTTP_PROXY",
    ] {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        // A malformed value does NOT disable proxying (curl would also just
        // be unable to use it) — try the next variable, fall through to
        // direct only when nothing usable remains.
        if let Some(proxy) = ProxyUrl::parse(value) {
            return Some(proxy);
        }
    }
    None
}

/// no_proxy matching: comma-separated entries, `*` excludes everything, an
/// entry matches the target host exactly or as a dot-suffix (`example.com`
/// matches `host.example.com`). An entry may pin a port (`host:443`) — it
/// then only matches that port; a bare host entry matches any port. Leading
/// dots tolerated, case-insensitive. CIDR entries are NOT supported (same
/// as curl — that was never a divergence; the real ones are documented in
/// the design doc).
pub fn no_proxy_excludes(target_host: &str, target_port: u16) -> bool {
    let Ok(list) = std::env::var("no_proxy").or_else(|_| std::env::var("NO_PROXY")) else {
        return false;
    };
    // The target may arrive bracketed (http::Uri::host() returns `[::1]` for
    // IPv6 literals) while entries compare bare — normalize both sides.
    let target = target_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    for raw in list.split(',') {
        let entry = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let (host, port) = if entry.starts_with('[') {
            // bracketed IPv6 entry: [::1] or [::1]:443 — checked BEFORE the
            // generic rsplit (a "[::1]:443" rsplit lands on a ':' inside the
            // brackets and used to make the bracket arm unreachable).
            match entry.split_once(']') {
                Some((h, rest)) if h.starts_with('[') => (
                    h[1..].to_string(),
                    rest.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()),
                ),
                _ => (entry.clone(), None),
            }
        } else {
            match entry.rsplit_once(':') {
                Some((h, p)) if !h.is_empty() && h.parse::<u16>().is_err() => {
                    (h.to_string(), p.parse::<u16>().ok())
                }
                _ => (entry.clone(), None),
            }
        };
        if host != target && !target.ends_with(&format!(".{host}")) {
            continue;
        }
        if let Some(entry_port) = port
            && entry_port != target_port
        {
            continue;
        }
        return true;
    }
    false
}

/// Establish the TCP stream to the target through `proxy` using HTTP CONNECT
/// (http/https-style proxies). The returned stream is a raw tunnel to
/// host:port — TLS/WS upgrade happen on top in ws_proxy_driver via
/// `client_async_tls_with_config` (tungstenite 0.30: THE entry point that
/// accepts a pre-connected stream; `connect_async_tls_with_config` resolves
/// DNS+TCP itself and cannot be given a tunnel).
///
/// Bounded by the caller's connect timeout (the whole tunnel setup runs
/// inside the same select as the direct path — a proxy that stalls the
/// handshake still produces a timely :close).
pub async fn connect_through_http_proxy(
    proxy: &ProxyUrl,
    target_host: &str,
    target_port: u16,
    connect_timeout: Duration,
) -> Result<TcpStream, String> {
    let stream = tokio::time::timeout(connect_timeout, async {
        let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
            .await
            .map_err(|e| format!("{} tcp: {e}", proxy.display))?;
        let authority = format!("{target_host}:{target_port}");
        let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
        if let Some(auth) = &proxy.basic_auth {
            req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
        }
        req.push_str("Proxy-Connection: keep-alive\r\n\r\n");
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("{} write: {e}", proxy.display))?;
        // Read until end of the response headers; 200-level means tunneled.
        let mut buf = Vec::with_capacity(512);
        let mut chunk = [0u8; 512];
        loop {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| format!("{} read: {e}", proxy.display))?;
            if n == 0 {
                return Err(format!("{} closed during CONNECT", proxy.display));
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(header_end) = find_header_end(&buf) {
                let head = String::from_utf8_lossy(&buf[..header_end]);
                let status = head.lines().next().unwrap_or_default();
                // Parse the numeric status code — a substring match on " 2"
                // would let a reason phrase ("2FA required" on a 403) fake a
                // tunneled stream. Malformed status lines fail closed.
                let code = status
                    .split_whitespace()
                    .nth(1)
                    .and_then(|t| t.parse::<u16>().ok());
                if code.is_some_and(|c| (200..300).contains(&c)) {
                    return Ok(stream);
                }
                // 407 etc.: keep the status line (no body) in the error.
                return Err(format!("{} refused CONNECT: {status}", proxy.display));
            }
            if buf.len() > 8192 {
                return Err(format!("{} oversized CONNECT response", proxy.display));
            }
        }
    })
    .await;
    match stream {
        Ok(inner) => inner,
        Err(_) => Err(format!("{} CONNECT timeout", proxy.display)),
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Serializes every env-writing test in this crate (cargo test runs test
/// fns in parallel threads of ONE binary; the process env is shared).
/// Included exactly once per crate via #[path], so ws_proxy's tests lock the
/// same instance through `tunnels::ENV_TEST_LOCK`.
#[cfg(test)]
pub(crate) static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_url_parses_shapes() {
        let p = ProxyUrl::parse("http://proxy.lan:3128").unwrap();
        assert_eq!(p.display, "http://proxy.lan:3128");
        assert!(!p.is_socks5());
        let p = ProxyUrl::parse("socks5://u:p@127.0.0.1:1080").unwrap();
        assert!(p.is_socks5());
        assert_eq!(p.display, "socks5://***@127.0.0.1:1080");
        assert!(p.basic_auth.is_none()); // socks auth is not basic
        let p = ProxyUrl::parse("http://user:pass@proxy:3128").unwrap();
        assert_eq!(p.display, "http://***@proxy:3128");
        assert!(p.basic_auth.as_deref().unwrap().starts_with("Basic "));
        // default ports
        assert_eq!(ProxyUrl::parse("socks5://h").unwrap().port, 1080);
        assert_eq!(ProxyUrl::parse("http://h").unwrap().port, 80);
        // IPv6 bracket form
        assert_eq!(ProxyUrl::parse("http://[::1]:3128").unwrap().host, "::1");
        // rejects
        assert!(ProxyUrl::parse("ftp://h:1").is_none());
        assert!(ProxyUrl::parse("http://").is_none());
        assert!(ProxyUrl::parse("http://h:path").is_none());
        assert!(ProxyUrl::parse("http://::1:3128").is_none());
        assert!(ProxyUrl::parse("not a url").is_none());
        assert!(ProxyUrl::parse("http://h:0").is_none());
        assert!(ProxyUrl::parse("http://h:70000").is_none());
        // socks5h accepted (remote DNS is exactly what we want)
        assert!(ProxyUrl::parse("socks5://h:1080").is_some());
        // https:// proxy rejected in P1 (TLS-to-proxy unimplemented)
        assert!(ProxyUrl::parse("https://proxy:443").is_none());
        // endpoint drops credentials and brackets IPv6
        assert_eq!(
            ProxyUrl::parse("http://u:p@h:3128").unwrap().endpoint(),
            "http://h:3128"
        );
        assert_eq!(
            ProxyUrl::parse("socks5://u:p@[::1]:1080")
                .unwrap()
                .endpoint(),
            "socks5://[::1]:1080"
        );
        assert_eq!(
            ProxyUrl::parse("http://h").unwrap().endpoint(),
            "http://h:80"
        );
    }

    #[test]
    fn redact_is_a_safe_authority_display() {
        assert_eq!(ProxyUrl::redact("socks5://a:b@h:1"), "socks5://***@h:1");
        assert_eq!(ProxyUrl::redact("http://h:1"), "http://h:1");
        // An omitted port is written out — the log/page target is the exact
        // address the tunnel would dial.
        assert_eq!(ProxyUrl::redact("http://u:p@h"), "http://***@h:80");
        assert_eq!(ProxyUrl::redact("http://[::1]"), "http://[::1]:80");
        // Suffix (path/query/fragment) is DROPPED, with or without userinfo:
        // a pasted token lives there just as easily as in the userinfo.
        assert_eq!(
            ProxyUrl::redact("http://u:sekrit@h:3128/path?token=abc#frag"),
            "http://***@h:3128"
        );
        assert_eq!(
            ProxyUrl::redact("http://h:3128/path?token=abc"),
            "http://h:3128"
        );
        // Unparseable input yields the empty string, never raw bytes
        // (echoing unknown text is how a password would leak).
        assert_eq!(ProxyUrl::redact("junk"), "");
        assert_eq!(ProxyUrl::redact("http://u:sekrit@"), "");
        assert_eq!(ProxyUrl::redact("http://::1:3128"), "");
        // Unsupported scheme: no proxy display to offer.
        assert_eq!(ProxyUrl::redact("https://u:p@h:443"), "");
        // Malformed leftovers must not smuggle credentials through.
        for raw in ["http:/a:b@h", "a:b@h", "http:/user:pass@https://proxy"] {
            let out = ProxyUrl::redact(raw);
            assert!(!out.contains("pass"), "{raw}: {out}");
            assert!(!out.contains("a:b"), "{raw}: {out}");
        }
        // A LONG userinfo is more reason to redact, never less.
        let long = "u".repeat(5000);
        let out = ProxyUrl::redact(&format!("http://{long}:p@h:1"));
        assert_eq!(out, "http://***@h:1");
        assert!(!out.contains(&long));
    }

    /// r3-j (review omtn-p3d-r7 [P2]): the tunnel splitter and WHATWG
    /// disagree about `\` (a separator only for special schemes). When that
    /// changes where the authority is, no field can be named safely: the
    /// tunnel would put `first.invalid\path` in the userinfo and dial
    /// `second.invalid`, while the URL parser calls `first.invalid` the
    /// host. Both halves were a bug to print. Unambiguous values — slashes,
    /// queries, fragments, IPv6, IDN spellings — keep their exact display.
    #[test]
    fn redact_omits_values_whose_parsers_disagree_on_the_authority() {
        // The review's sample: the tunnel's own display is
        // `http://***@second.invalid:80`, the URL parser's host is
        // `first.invalid` (part of the tunnel's userinfo). Omit it.
        let ambiguous = "http://first.invalid\\path@second.invalid:80";
        assert_eq!(ProxyUrl::parse(ambiguous).unwrap().display, "http://***@second.invalid:80");
        assert_eq!(ProxyUrl::redact(ambiguous), "");
        // A backslash path with no `@` is just as ambiguous: the tunnel
        // would dial a host containing `\`, the URL parser host `h`.
        assert_eq!(ProxyUrl::redact("http://h\\path"), "");
        // The same shape for a NON-special scheme keeps both views
        // identical (no backslash rule), so it still displays.
        assert_eq!(
            ProxyUrl::redact("socks5://first.invalid\\path@second.invalid:1080"),
            "socks5://***@second.invalid:1080"
        );
        // Unambiguous values (the slash/query/authority forms from the
        // previous test) are unchanged.
        assert_eq!(
            ProxyUrl::redact("http://u:p@h:3128/path?token=abc#frag"),
            "http://***@h:3128"
        );
        assert_eq!(ProxyUrl::redact("http://[::1]"), "http://[::1]:80");
        assert_eq!(ProxyUrl::redact("socks5h://[::1]:1444"), "socks5h://[::1]:1444");
    }

    /// r3-k (review omtn-p3d-r8 [P2]): the URL parser DECODES a
    /// percent-encoded ASCII host while the tunnel dials the literal bytes.
    /// `http://u:p@pro%78y.invalid:80` displayed `http://***@proxy.invalid:80`
    /// over a tunnel that connected to `pro%78y.invalid`. Different host,
    /// so the display must be omitted — with and without credentials, and
    /// for a bare authority too (nothing about credentials is involved).
    #[test]
    fn redact_omits_values_whose_host_the_tunnel_does_not_dial() {
        // The tunnel's own display names the literal host …
        assert_eq!(
            ProxyUrl::parse("http://u:p@pro%78y.invalid:80")
                .unwrap()
                .display,
            "http://***@pro%78y.invalid:80"
        );
        // … the URL parser names the decoded one: no unambiguous value.
        assert_eq!(ProxyUrl::redact("http://u:p@pro%78y.invalid:80"), "");
        assert_eq!(ProxyUrl::redact("http://pro%78y.invalid:80"), "");
        // Percent-decoding a DOT is the same trick with a different name.
        assert_eq!(ProxyUrl::redact("http://a%2Eb.invalid:80"), "");
        // Uppercase ASCII and an explicit default port are canonical
        // spellings of the same target — still displayed.
        assert_eq!(
            ProxyUrl::redact("http://PROXY.invalid:80"),
            "http://proxy.invalid:80"
        );
        // HTTP IDN: the URL parser's punycode names the same IDNA target.
        assert_eq!(
            ProxyUrl::redact("http://bücher.example"),
            "http://xn--bcher-kva.example:80"
        );
        // r3-l (review omtn-p3d-r9 [P2]): an IDN label next to a percent
        // escape. WHATWG decodes `%78` BEFORE punycoding, so it prints
        // `xn--bcher-kva.proxy.invalid` while the tunnel dials the literal
        // `bücher.pro%78y.invalid` — a second host hidden behind the IDN
        // spelling. The escape disables the IDN allowance.
        assert_eq!(
            ProxyUrl::parse("http://bücher.pro%78y.invalid:80")
                .unwrap()
                .host(),
            "bücher.pro%78y.invalid"
        );
        assert_eq!(ProxyUrl::redact("http://bücher.pro%78y.invalid:80"), "");
        assert_eq!(ProxyUrl::redact("http://bücher.a%2Eb.invalid:80"), "");
        // Without the escape the very same label IS the IDNA spelling of one
        // target (the raw Unicode name and its punycode are both shown as
        // the punycode; decoding did not change the name).
        assert_eq!(
            ProxyUrl::redact("http://bücher.proxy.invalid:80"),
            "http://xn--bcher-kva.proxy.invalid:80"
        );
        // SOCKS IDN: an ASCII, already-percent-encoded host is the literal
        // tunnel target and keeps its spelling; the raw Unicode form is the
        // URL parser's opaque-host serialization of the same name.
        assert_eq!(
            ProxyUrl::redact("socks5://b%C3%BCcher.example:1080"),
            "socks5://b%C3%BCcher.example:1080"
        );
        assert_eq!(
            ProxyUrl::redact("socks5://bücher.example"),
            "socks5://b%C3%BCcher.example:1080"
        );
        // r3-m (review omtn-p3d-r10 [P2]): a SOCKS host keeps a literal
        // percent escape — the opaque-host parser does not decode it, so
        // the serialization names exactly the bytes the tunnel dials. Both
        // spellings must be displayed (the r3-l percent gate emptied them).
        for scheme in ["socks5", "socks5h"] {
            let raw = format!("{scheme}://bücher.pro%78y.invalid:1080");
            assert_eq!(
                ProxyUrl::parse(&raw).unwrap().host(),
                "bücher.pro%78y.invalid",
                "{raw}: the tunnel dials the literal spelling"
            );
            assert_eq!(
                ProxyUrl::redact(&raw),
                format!("{scheme}://b%C3%BCcher.pro%78y.invalid:1080"),
                "{raw}: the opaque-host serialization names the same target"
            );
        }
        // An ASCII escape under SOCKS is still the literal dialed name.
        assert_eq!(
            ProxyUrl::redact("socks5://pro%78y.invalid:1080"),
            "socks5://pro%78y.invalid:1080"
        );
        // The HTTP percent-decode defect is unchanged: those stay omitted.
        assert_eq!(ProxyUrl::redact("http://bücher.pro%78y.invalid:80"), "");
        // The backslash conflict and an ordinary host are unchanged.
        assert_eq!(ProxyUrl::redact("http://h\\path"), "");
        assert_eq!(ProxyUrl::redact("http://proxy.invalid"), "http://proxy.invalid:80");
    }

    /// r3-n (review omtn-p3d-r11 [P2]): a SOCKS host is opaque, so the
    /// display must be serialized from the bytes the tunnel dials — not
    /// from a whole-URL parse, which deletes TAB/CR/LF before reading the
    /// host. The positive spellings below must show the SAME target the
    /// tunnel gets (including the literal `%78`); a host carrying a TAB is
    /// refused by the opaque-host serializer and therefore displays
    /// nothing instead of the parser's silently different name.
    #[test]
    fn redact_socks_serializes_the_dialed_host_and_refuses_dropped_bytes() {
        for scheme in ["socks5", "socks5h"] {
            // Positive: the shown host is the opaque serialization of the
            // exact bytes the tunnel dials. `%78` is kept literal; the
            // non-ASCII label is percent-encoded (the URL parser's spelling
            // of the same target, not a different name).
            let raw = format!("{scheme}://bücher.pro%78y.invalid:1080");
            let tunnel = ProxyUrl::parse(&raw).unwrap();
            assert_eq!(tunnel.host(), "bücher.pro%78y.invalid", "{raw}");
            let shown_host = url::Host::parse_opaque(tunnel.host()).unwrap();
            assert_eq!(
                ProxyUrl::redact(&raw),
                format!("{scheme}://{shown_host}:{}", tunnel.port()),
                "{raw}"
            );
            // The negative: a TAB inside the host survives in the dialed
            // bytes but is deleted by any whole-URL parse. Two such parses
            // agreeing with each other proves nothing; the display must be
            // empty because its serializer refuses the byte.
            let raw = format!("{scheme}://bücher.pro%78\tY.invalid:1080");
            let tunnel = ProxyUrl::parse(&raw).expect("the tunnel dials the literal bytes");
            assert!(tunnel.host().contains('\t'), "{raw}: {}", tunnel.host());
            assert_eq!(ProxyUrl::redact(&raw), "", "{raw}");
            // TAB immediately after `%78` (the review's exact shape) and a
            // CR are the same case.
            let raw = format!("{scheme}://bücher.pro%78\ty.invalid:1080");
            assert_eq!(ProxyUrl::redact(&raw), "", "{raw}");
            let raw = format!("{scheme}://bücher.pro%78\rY.invalid:1080");
            assert_eq!(ProxyUrl::redact(&raw), "", "{raw}");
        }
    }

    /// r3-o (review omtn-p3d-r12 [P2]): an old value on disk can carry an
    /// EMPTY port (`socks5://proxy.invalid:`). The URL library records no
    /// port and the tunnel falls back to 1080, so the display must keep the
    /// address with the default port. The reverse spelling (`:+1080`) is
    /// accepted by a Rust integer parse but refused by the URL parser (and
    /// by the runtime gate): it must NOT be printed as a legal port. Covers
    /// both SOCKS spellings, a bracketed IPv6 host, and the raw-host TAB
    /// case that made this branch literal in the first place.
    #[test]
    fn redact_socks_keeps_the_url_parsers_port_interpretation() {
        for scheme in ["socks5", "socks5h"] {
            // Empty port → URL parser says absent → protocol default 1080.
            for (raw, shown) in [
                (
                    format!("{scheme}://proxy.invalid:"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
                (
                    format!("{scheme}://[::1]:"),
                    format!("{scheme}://[::1]:1080"),
                ),
                (
                    format!("{scheme}://proxy.invalid"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
                (
                    format!("{scheme}://proxy.invalid:1080"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
            ] {
                assert_eq!(ProxyUrl::redact(&raw), shown, "{raw}");
            }
            // `+1080` is not a port the URL parser (or the runtime gate)
            // accepts.
            for raw in [
                format!("{scheme}://proxy.invalid:+1080"),
                format!("{scheme}://[::1]:+1080"),
            ] {
                assert_eq!(ProxyUrl::redact(&raw), "", "{raw}");
            }
            // The raw host still governs the TAB case.
            let raw = format!("{scheme}://bücher.pro%78\ty.invalid:1080");
            assert_eq!(ProxyUrl::redact(&raw), "", "{raw}");
        }
    }

    /// r3-o (review omtn-p3d-r12 [P2]): an explicit EMPTY userinfo (`:@`)
    /// is authentication the URL parser folds away (`username()` empty,
    /// `password()` None). The display must not invent a `***@` account for
    /// it — the Settings page hands this value back on save, and the shell
    /// would record a literal `***` username. A real account, including one
    /// with an explicit empty password (`user:`), still gets the
    /// placeholder.
    #[test]
    fn redact_socks_does_not_invent_an_account_for_an_explicit_empty_auth() {
        for scheme in ["socks5", "socks5h"] {
            for (raw, shown) in [
                (
                    format!("{scheme}://:@proxy.invalid:1080"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
                // The same old value with an empty port (both r3-o fixes).
                (
                    format!("{scheme}://:@proxy.invalid:"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
                (
                    format!("{scheme}://@proxy.invalid:1080"),
                    format!("{scheme}://proxy.invalid:1080"),
                ),
            ] {
                assert_eq!(ProxyUrl::redact(&raw), shown, "{raw}");
                assert!(!ProxyUrl::redact(&raw).contains("***@"), "{raw}");
            }
            assert_eq!(
                ProxyUrl::redact(&format!("{scheme}://user:pass@proxy.invalid:1080")),
                format!("{scheme}://***@proxy.invalid:1080")
            );
            assert_eq!(
                ProxyUrl::redact(&format!("{scheme}://user:@proxy.invalid:1080")),
                format!("{scheme}://***@proxy.invalid:1080"),
                "an explicit empty PASSWORD is still an account"
            );
        }
    }

    /// r3-l (review omtn-p3d-r9 [P2]): an expanded IPv6 literal with an
    /// explicit port is a normal spelling of the address, not a different
    /// target. The comparison must use the parsed address VALUE; the
    /// display keeps the URL parser's compressed spelling.
    #[test]
    fn redact_accepts_equivalent_ipv6_spellings() {
        for (raw, shown) in [
            (
                "http://[2001:0db8:0:0:0:0:0:1]:8080",
                "http://[2001:db8::1]:8080",
            ),
            ("http://[2001:db8::1]:8080", "http://[2001:db8::1]:8080"),
            // No explicit port: the tunnel parser refuses the bare bracketed
            // form, so only the URL parser's repair target is displayed.
            (
                "http://[2001:0db8:0:0:0:0:0:1]",
                "http://[2001:db8::1]:80",
            ),
            (
                "http://u:p@[2001:0DB8:0:0:0:0:0:1]:3128",
                "http://***@[2001:db8::1]:3128",
            ),
        ] {
            assert_eq!(ProxyUrl::redact(raw), shown, "{raw}");
        }
        // The tunnel itself keeps the literal bytes it is handed; the shown
        // address is the same value in the URL parser's spelling.
        let tunnel = ProxyUrl::parse("http://[2001:0db8:0:0:0:0:0:1]:8080").unwrap();
        assert_eq!(tunnel.host(), "2001:0db8:0:0:0:0:0:1");
        assert_eq!(tunnel.port(), 8080);
        // A different address is still a different target.
        assert_eq!(
            ProxyUrl::redact("http://[2001:db8::2]:8080"),
            "http://[2001:db8::2]:8080"
        );
    }

    /// r3-p (review omtn-p3d-r13 [P2]): a consumer that parses the ORIGINAL
    /// string — the omtc/mobile WS entry — must display the port and auth
    /// branch THAT parser chooses. The URL-library reading used to hide a
    /// usable `:+1080` endpoint and print a refused empty/TAB port as a
    /// legal `:1080`; and a userinfo made only of TAB/CR/LF selected the
    /// password branch at runtime while displaying no account.
    #[test]
    fn redact_literal_follows_the_original_string_entry() {
        for scheme in ["socks5", "socks5h"] {
            // Port: the literal parser's answer, not the URL library's.
            assert_eq!(
                ProxyUrl::redact_literal(&format!("{scheme}://proxy.invalid:")),
                "",
                "{scheme}: the literal entry refuses an empty port"
            );
            assert_eq!(
                ProxyUrl::redact_literal(&format!("{scheme}://proxy.invalid:10\t80")),
                "",
                "{scheme}: the literal entry refuses a TAB inside the port"
            );
            for raw in [
                format!("{scheme}://proxy.invalid:+1080"),
                format!("{scheme}://[::1]:+1080"),
            ] {
                let tunnel = ProxyUrl::parse(&raw).expect("the literal entry dials this");
                assert_eq!(
                    ProxyUrl::redact_literal(&raw),
                    format!(
                        "{scheme}://{}:{}",
                        if tunnel.host().contains(':') {
                            format!("[{}]", tunnel.host())
                        } else {
                            tunnel.host().to_string()
                        },
                        tunnel.port()
                    ),
                    "{raw}: a usable endpoint must not disappear"
                );
            }
            // Auth: the literal parser's branch. The URL library deletes
            // the TAB and reports no account; the tunnel sends 1-byte
            // username/password.
            let raw = format!("{scheme}://\t:\t@proxy.invalid:1080");
            let tunnel = ProxyUrl::parse(&raw).expect("the literal entry dials this");
            assert_eq!(tunnel.socks_credentials(), Some(("\t", "\t")), "{raw}");
            assert_eq!(
                ProxyUrl::redact_literal(&raw),
                format!("{scheme}://***@proxy.invalid:1080"),
                "{raw}"
            );
            // An explicit empty userinfo is also in the literal auth branch
            // (`Some(("", ""))`), unlike the editable desktop reading.
            assert_eq!(
                ProxyUrl::redact_literal(&format!("{scheme}://:@proxy.invalid:1080")),
                format!("{scheme}://***@proxy.invalid:1080")
            );
            // A value the literal entry rejects prints nothing, like every
            // other unparseable display.
            assert_eq!(
                ProxyUrl::redact_literal(&format!("{scheme}://proxy.invalid:0")),
                ""
            );
        }
        // HTTP shares the port/auth reading; host agreement rules unchanged.
        assert_eq!(
            ProxyUrl::redact_literal("http://proxy.invalid:+80"),
            "http://proxy.invalid:80"
        );
        assert_eq!(ProxyUrl::redact_literal("http://proxy.invalid:"), "");
        assert_eq!(
            ProxyUrl::redact_literal("http://u:secret@proxy.invalid:80"),
            "http://***@proxy.invalid:80"
        );
        assert_eq!(ProxyUrl::redact_literal("http://pro%78y.invalid:80"), "");
        assert_eq!(
            ProxyUrl::redact_literal("http://[2001:0db8:0:0:0:0:0:1]:8080"),
            "http://[2001:db8::1]:8080"
        );
    }

    /// r3-j: a refusal path must not parse an unbounded renderer string.
    /// `redact` itself intentionally has no cap (a long userinfo still gets
    /// redacted), so the bounded twin skips the parser entirely over the
    /// cap.
    #[test]
    fn redact_within_skips_the_parser_over_the_raw_byte_cap() {
        assert_eq!(ProxyUrl::redact_within("http://h:1", MAX_INPUT_BYTES), "http://h:1");
        let over = format!("http://h/{}/p", "x".repeat(MAX_INPUT_BYTES));
        assert!(over.len() > MAX_INPUT_BYTES);
        assert_eq!(ProxyUrl::redact_within(&over, MAX_INPUT_BYTES), "");
        assert_eq!(ProxyUrl::redact_within(&over, over.len()), "http://h:80");
    }

    #[test]
    fn parse_rejects_oversized_input() {
        let huge = format!("http://{}:1", "h".repeat(5000));
        assert!(ProxyUrl::parse(&huge).is_none());
    }

    #[test]
    fn no_proxy_matching() {
        let _env = ENV_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        unsafe {
            std::env::set_var("no_proxy", "Example.COM, .internal, *, x");
        }
        assert!(no_proxy_excludes("example.com", 443));
        assert!(no_proxy_excludes("host.internal", 443));
        assert!(no_proxy_excludes("anything-at-all", 443)); // the '*'
        unsafe {
            std::env::set_var("no_proxy", "example.com:443");
        }
        assert!(no_proxy_excludes("example.com", 443));
        assert!(!no_proxy_excludes("example.com", 8443)); // port-pinned entry
        unsafe {
            std::env::set_var("no_proxy", "example.com");
        }
        assert!(no_proxy_excludes("example.com", 443));
        assert!(no_proxy_excludes("a.example.com", 443));
        assert!(!no_proxy_excludes("notexample.com", 443));
        // IPv6: bracketed entries match bracketed targets, port-pinned or bare
        unsafe {
            std::env::set_var("no_proxy", "[::1],[::2]:443");
        }
        assert!(no_proxy_excludes("[::1]", 443));
        assert!(no_proxy_excludes("::1", 8443)); // bare target form too
        assert!(no_proxy_excludes("[::2]", 443));
        assert!(!no_proxy_excludes("[::2]", 8443)); // port-pinned entry
        unsafe {
            std::env::remove_var("no_proxy");
        };
    }

    #[test]
    fn mode_parses() {
        assert_eq!(ProxyMode::parse("none"), Some(ProxyMode::None));
        assert_eq!(ProxyMode::parse("system"), Some(ProxyMode::System));
        assert_eq!(ProxyMode::parse("custom"), Some(ProxyMode::Custom));
        assert_eq!(ProxyMode::parse("bogus"), None);
        assert_eq!(ProxyMode::Custom.to_value(), "custom");
    }

    #[test]
    fn validate_proxy_set_matrix() {
        assert_eq!(
            validate_proxy_set("custom", " socks5://h:1080 ").unwrap(),
            ("custom".to_string(), "socks5://h:1080".to_string())
        );
        assert_eq!(
            validate_proxy_set("none", "").unwrap(),
            ("none".to_string(), String::new())
        );
        assert_eq!(
            validate_proxy_set("system", "").unwrap(),
            ("system".to_string(), String::new())
        );
        // misconfigurations
        assert!(validate_proxy_set("custom", "not a url").is_err());
        assert!(validate_proxy_set("custom", "").is_err());
        assert!(validate_proxy_set("none", "http://h:1").is_err());
        assert!(validate_proxy_set("bogus", "").is_err());
        // the error names a REDACTED url, never the credentials
        let err = validate_proxy_set("custom", "http://u:sekrit@").unwrap_err();
        assert!(!err.contains("sekrit"), "{err}");
        // …and never the path/query either (r3-i): only scheme/host/port
        // survive the display boundary.
        let err = validate_proxy_set("custom", "http://u:sekrit@h:0/path?token=x").unwrap_err();
        assert!(
            err.contains("http://***@h:0")
                && !err.contains("sekrit")
                && !err.contains("path")
                && !err.contains("token"),
            "{err}"
        );
    }

    #[test]
    fn egress_active_matrix() {
        let _env = ENV_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        for k in [
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "http_proxy",
            "HTTP_PROXY",
            "no_proxy",
            "NO_PROXY",
        ] {
            unsafe {
                std::env::remove_var(k);
            };
        }
        // none: never active
        assert!(!egress_active("none", "", "omts.example", 443));
        // system: follows env — no env → direct; env proxy → active; no_proxy hit → direct
        assert!(!egress_active("system", "", "omts.example", 443));
        unsafe {
            std::env::set_var("https_proxy", "http://proxy.lan:3128");
        }
        assert!(egress_active("system", "", "omts.example", 443));
        unsafe {
            std::env::set_var("no_proxy", "omts.example");
        }
        assert!(!egress_active("system", "", "omts.example", 443));
        unsafe {
            std::env::remove_var("no_proxy");
        };
        unsafe {
            std::env::remove_var("https_proxy");
        };
        // custom: active whether or not the URL parses (a bad URL errors the
        // tunneled legs; P2P must not become the silently-direct exception)
        assert!(egress_active(
            "custom",
            "socks5://h:1080",
            "omts.example",
            443
        ));
        assert!(egress_active("custom", "garbage", "omts.example", 443));
        // unknown mode (pre-config default path): read as not-active
        assert!(!egress_active("bogus", "", "omts.example", 443));
    }
}

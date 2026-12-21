use omtc_lib::config::{ClientConfig, DEFAULT_OUTPUT_FLUSH_MS, SnapshotStyleMode};

use crate::cli_util::{normalize_release_host_arg, require_arg, validate_release_pubkey_b64};
use crate::daemon_ctl::start_daemon_background;

pub(crate) fn is_public_host(url_or_code: &str) -> bool {
    let trimmed = url_or_code.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Parse with a real RFC 3986 URL parser so userinfo (`https://localhost:pw@evil.com`)
    // can never spoof an internal host. Fail closed (treat as public) on malformed URLs.
    let parsed = if trimmed.contains("://") {
        reqwest::Url::parse(trimmed)
    } else {
        reqwest::Url::parse(&format!("https://{trimmed}"))
    };
    let Ok(url) = parsed else {
        return true;
    };
    let Some(raw_host) = url.host_str() else {
        return true;
    };
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return true;
    }

    // --- Parsed IPv4 / IPv6 addresses (never prefix-match DNS names!) ---
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified())
            }
            std::net::IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_link_local = (seg0 & 0xffc0) == 0xfe80;
                !(v6.is_loopback() || v6.is_unspecified() || is_ula || is_link_local)
            }
        };
    }

    // --- Loopback + plain names ---
    if host == "localhost" {
        return false;
    }

    // --- Well-known internal DNS suffixes ---
    if host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".lan")
    {
        return false;
    }

    // --- User-overridable internal-domain allowlist ---
    // Operators can whitelist their own internal suffix via env var so the
    // heuristic stays organization-agnostic in shipped binaries.
    // Multiple suffixes comma-separated, leading dot optional.
    if let Ok(extra) = std::env::var("OMT_INTERNAL_DOMAINS") {
        for suffix in extra.split(',').map(|s| s.trim().trim_start_matches('.')) {
            if suffix.is_empty() {
                continue;
            }
            let needle = format!(".{}", suffix.to_ascii_lowercase());
            if host == suffix.to_ascii_lowercase() || host.ends_with(&needle) {
                return false;
            }
        }
    }

    true
}

#[cfg(test)]
mod is_public_host_tests {
    use super::is_public_host;
    #[test]
    fn rejects_localhost_variants() {
        for h in [
            "https://localhost:7443/x",
            "http://127.0.0.1/x",
            "https://foo.localhost/x",
            "https://srv.internal/x",
            "https://10.0.0.1/x",
            "https://192.168.1.1/x",
            "https://172.16.0.1/x",
            "https://172.31.255.255/x",
        ] {
            assert!(!is_public_host(h), "expected internal: {h}");
        }
    }

    #[test]
    fn rejects_ipv6_loopback_and_private() {
        for h in [
            "https://[::1]:7443/x",
            "https://[0:0:0:0:0:0:0:1]/x",
            "https://[fc00::1]/x",      // ULA
            "https://[fd12:3456::1]/x", // ULA
            "https://[fe80::1]/x",      // link-local
            "https://[feab::1]/x",
        ] {
            // link-local range
            assert!(!is_public_host(h), "expected internal (ipv6): {h}");
        }
    }

    #[test]
    fn detects_public() {
        for h in [
            "https://mycompany.com/x",
            "https://example.org/x",
            "https://fcdn.com/x",
            "https://fd.example.com/x",
            "https://8.8.8.8/x",
            "https://172.15.0.1/x", // outside 172.16-31
            "https://172.32.0.1/x",
            "https://[2001:db8::1]/x",
        ] {
            // documentation IPv6 range = public
            assert!(is_public_host(h), "expected public: {h}");
        }
    }

    #[test]
    fn empty_is_not_public() {
        assert!(!is_public_host(""));
    }

    #[test]
    fn env_var_whitelist() {
        // Per-operator allow list overrides. Use a unique suffix that won't
        // accidentally match anything in the hardcoded lists.
        temp_env::with_var(
            "OMT_INTERNAL_DOMAINS",
            Some("corp.example,.lab.example"),
            || {
                assert!(!is_public_host("https://api.corp.example/x"));
                assert!(!is_public_host("https://db.lab.example/x"));
                assert!(is_public_host("https://api.other.com/x"));
            },
        );
    }
}

#[cfg(test)]
mod stdin_creds_tests {
    use super::{StdinCreds, parse_stdin_creds};

    fn minimal() -> &'static str {
        r#"{"reg_token":"tok-1","server_url":"https://omts.internal:7443"}"#
    }

    #[test]
    fn parses_minimal_and_full() {
        let c = parse_stdin_creds(minimal()).unwrap();
        assert_eq!(
            c,
            StdinCreds {
                name: None,
                reg_token: "tok-1".into(),
                server_url: "https://omts.internal:7443".into(),
                release_pubkey_b64: None,
                release_host: None,
                insecure: false,
            }
        );
        let c = parse_stdin_creds(
            r#"{"name":"dev@box","reg_token":"t","server_url":"https://x","release_pubkey_b64":"AAAA","release_host":"https://dl/x","insecure":true}"#,
        )
        .unwrap();
        assert_eq!(c.name.as_deref(), Some("dev@box"));
        assert!(c.insecure);
        assert_eq!(c.release_pubkey_b64.as_deref(), Some("AAAA"));
    }

    #[test]
    fn rejects_missing_required_fields() {
        assert!(
            parse_stdin_creds(r#"{"server_url":"https://x"}"#)
                .unwrap_err()
                .contains("reg_token")
        );
        assert!(
            parse_stdin_creds(r#"{"reg_token":"t"}"#)
                .unwrap_err()
                .contains("server_url")
        );
    }

    #[test]
    fn rejects_unknown_fields_and_bad_types() {
        // A payload with an unexpected key must fail closed — the SSH-install
        // channel contract is a fixed schema, not a grab-bag.
        assert!(
            parse_stdin_creds(r#"{"reg_token":"t","server_url":"https://x","extra":1}"#)
                .unwrap_err()
                .contains("unknown credentials field")
        );
        assert!(parse_stdin_creds(r#"{"reg_token":42,"server_url":"https://x"}"#).is_err());
        assert!(
            parse_stdin_creds(r#"{"reg_token":"t","server_url":"https://x","insecure":"yes"}"#)
                .is_err()
        );
        assert!(parse_stdin_creds("not json").is_err());
        assert!(parse_stdin_creds(r#"["t","https://x"]"#).is_err());
    }

    #[test]
    fn rejects_empty_strings() {
        // Empty strings are treated as missing required values, not defaults.
        assert!(parse_stdin_creds(r#"{"reg_token":"","server_url":"https://x"}"#).is_err());
        assert!(parse_stdin_creds(r#"{"reg_token":"t","server_url":" "}"#).is_err());
    }

    #[test]
    fn error_messages_never_echo_values() {
        // The reg token is a secret: a parse failure must name the field,
        // not repeat the payload.
        let err = parse_stdin_creds(
            r#"{"reg_token":"SECRETSECRET","server_url":"https://x","nope":true}"#,
        )
        .unwrap_err();
        assert!(
            !err.contains("SECRETSECRET"),
            "error leaked the token: {err}"
        );
    }

    #[test]
    fn trims_surrounding_whitespace() {
        let c = parse_stdin_creds(&format!("  {}  \n", minimal())).unwrap();
        assert_eq!(c.reg_token, "tok-1");
    }
}

/// Release trust is not device identity: the pinned pubkey is the update
/// trust anchor and `release_host` is a channel choice. A re-register keeps
/// both when the corresponding flag was not passed (an explicit flag wins),
/// so `omtc register` without release flags can never silently strip the pin
/// and leave the device unable to verify its next upgrade. Same for the P2P
/// opt-out.
pub(crate) fn keep_release_preferences(mut cfg: ClientConfig, old: ClientConfig) -> ClientConfig {
    if cfg.release_pubkey_b64.is_none() {
        cfg.release_pubkey_b64 = old.release_pubkey_b64;
    }
    if cfg.release_host.is_none() {
        cfg.release_host = old.release_host;
    }
    cfg.p2p_enabled = old.p2p_enabled;
    cfg.stun_domain = old.stun_domain;
    // Last-page cache policy is device policy (feature train 2026-10) —
    // re-enrollment must not silently reset the user's knobs.
    cfg.last_page_enabled = cfg.last_page_enabled.or(old.last_page_enabled);
    cfg.last_page_debounce_secs = cfg.last_page_debounce_secs.or(old.last_page_debounce_secs);
    cfg.last_page_max_staleness_secs = cfg
        .last_page_max_staleness_secs
        .or(old.last_page_max_staleness_secs);
    cfg.last_page_ttl_days = cfg.last_page_ttl_days.or(old.last_page_ttl_days);
    cfg.last_page_max_bytes = cfg.last_page_max_bytes.or(old.last_page_max_bytes);
    // #622 P3: the WS proxy setting is a preference of THIS machine's
    // network environment — switching servers must not drop it.
    cfg.ws_proxy_mode = cfg.ws_proxy_mode.or(old.ws_proxy_mode);
    cfg.ws_proxy_url = cfg.ws_proxy_url.or(old.ws_proxy_url);
    // Keep saved direct/tailscale mode parameters so switching back later works
    // without re-entering them; active run_mode is set to Omts on registration.
    cfg.direct_listen = cfg.direct_listen.or(old.direct_listen);
    cfg.direct_authorized_keys = cfg.direct_authorized_keys.or(old.direct_authorized_keys);
    cfg.tailscale_derp_servers = cfg.tailscale_derp_servers.or(old.tailscale_derp_servers);
    cfg.tailscale_derp_token = cfg.tailscale_derp_token.or(old.tailscale_derp_token);
    cfg
}

pub(crate) fn fresh_registered_client_config(
    device_id: String,
    device_token: String,
    server_url: String,
    release_pubkey_b64: Option<String>,
    release_host: Option<String>,
) -> ClientConfig {
    ClientConfig {
        device_id,
        device_token,
        server_url_cache: server_url,
        release_pubkey_b64,
        output_flush_ms: Some(DEFAULT_OUTPUT_FLUSH_MS),
        activity_echo_window_secs: None,
        activity_idle_after_secs: None,
        last_page_enabled: None,
        last_page_debounce_secs: None,
        last_page_max_staleness_secs: None,
        last_page_ttl_days: None,
        last_page_max_bytes: None,
        snapshot_style_mode: Some(SnapshotStyleMode::default()),
        file_max_upload_size: None,
        file_max_download_size: None,
        max_alive_sessions: None,
        p2p_enabled: None,
        stun_domain: None,
        release_host,
        // Re-enrollment is a new identity baseline: the transport re-records
        // identity_fp on its next run.
        identity_fp: None,
        ws_proxy_mode: None,
        ws_proxy_url: None,
        run_mode: Some(omtc_lib::config::RunMode::Omts),
        direct_enabled: false,
        direct_listen: None,
        direct_authorized_keys: None,
        tailscale_derp_servers: None,
        tailscale_derp_token: None,
    }
}

#[cfg(test)]
mod fresh_registered_client_config_tests {
    use super::{fresh_registered_client_config, keep_release_preferences};
    use omtc_lib::config::{DEFAULT_OUTPUT_FLUSH_MS, SnapshotStyleMode};

    const PIN: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    #[test]
    fn defaults_snapshot_style_visible() {
        let cfg = fresh_registered_client_config(
            "dev-1".to_string(),
            "tok-1".to_string(),
            "https://omts.example".to_string(),
            None,
            None,
        );

        assert_eq!(cfg.device_id, "dev-1");
        assert_eq!(cfg.device_token, "tok-1");
        assert_eq!(cfg.server_url_cache, "https://omts.example");
        assert_eq!(cfg.output_flush_ms, Some(DEFAULT_OUTPUT_FLUSH_MS));
        assert_eq!(cfg.snapshot_style_mode, Some(SnapshotStyleMode::Visible));
        assert_eq!(
            cfg.effective_snapshot_style_mode(),
            SnapshotStyleMode::Visible
        );
    }

    #[test]
    fn records_install_provided_release_channel() {
        let cfg = fresh_registered_client_config(
            "dev-1".to_string(),
            "tok-1".to_string(),
            "https://omts.example".to_string(),
            Some("QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=".to_string()),
            Some("https://github.com/oh-my-term/release-omtc/releases/latest/download".to_string()),
        );

        // gitea#14: a fresh install carries the channel it was installed from,
        // alongside the trust anchor — both must survive the config write.
        assert_eq!(
            cfg.release_host.as_deref(),
            Some("https://github.com/oh-my-term/release-omtc/releases/latest/download")
        );
        assert!(
            cfg.decoded_release_pubkey().is_ok(),
            "pin must stay decodable"
        );
    }

    /// A re-register without release flags must keep the recorded trust:
    /// losing the pin would leave the device unable to verify its next
    /// upgrade (codex r2 P1-3).
    #[test]
    fn re_register_keeps_recorded_release_trust() {
        let fresh = fresh_registered_client_config(
            "dev-2".to_string(),
            "tok-2".to_string(),
            "https://omts.example".to_string(),
            None,
            None,
        );
        let old = fresh_registered_client_config(
            "dev-1".to_string(),
            "tok-1".to_string(),
            "https://omts.example".to_string(),
            Some(PIN.to_string()),
            Some("https://github.com/oh-my-term/release-omtc/releases/latest/download".to_string()),
        );

        let merged = keep_release_preferences(fresh, old.clone());
        assert_eq!(merged.release_pubkey_b64.as_deref(), Some(PIN));
        assert_eq!(
            merged.release_host.as_deref(),
            Some("https://github.com/oh-my-term/release-omtc/releases/latest/download")
        );
        assert_eq!(merged.p2p_enabled, old.p2p_enabled);
    }

    /// An explicit flag is an explicit intent: it replaces the recorded value.
    #[test]
    fn re_register_explicit_flag_wins() {
        let flagged = fresh_registered_client_config(
            "dev-2".to_string(),
            "tok-2".to_string(),
            "https://omts.example".to_string(),
            Some("QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=".to_string()),
            Some("https://mirror.example.com/omt".to_string()),
        );
        let old = fresh_registered_client_config(
            "dev-1".to_string(),
            "tok-1".to_string(),
            "https://omts.example".to_string(),
            Some(PIN.to_string()),
            Some("https://github.com/oh-my-term/release-omtc/releases/latest/download".to_string()),
        );

        let merged = keep_release_preferences(flagged, old);
        assert_eq!(
            merged.release_pubkey_b64.as_deref(),
            Some("QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=")
        );
        assert_eq!(
            merged.release_host.as_deref(),
            Some("https://mirror.example.com/omt")
        );
    }
}

/// Credentials delivered over stdin (issue #5 SSH-install channel):
/// a single JSON line so the reg token never appears in argv, environment
/// or shell history on the target machine. Called as
/// `omtc register --stdin-creds [--name N]` on a dedicated SSH exec
/// channel; the install script never touches these values.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct StdinCreds {
    pub(crate) name: Option<String>,
    pub(crate) reg_token: String,
    pub(crate) server_url: String,
    pub(crate) release_pubkey_b64: Option<String>,
    pub(crate) release_host: Option<String>,
    pub(crate) insecure: bool,
}

const STDIN_CREDS_MAX_BYTES: usize = 64 * 1024;

// Only report field names. Invalid input may contain credentials.
fn parse_stdin_creds(line: &str) -> Result<StdinCreds, String> {
    let v: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|_| "credentials line is not valid JSON".to_string())?;
    let obj = v
        .as_object()
        .ok_or_else(|| "credentials must be a JSON object".to_string())?;
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "name"
                | "reg_token"
                | "server_url"
                | "release_pubkey_b64"
                | "release_host"
                | "insecure"
        ) {
            return Err(format!("unknown credentials field: {key}"));
        }
    }
    let get_str = |key: &str| -> Result<Option<String>, String> {
        match obj.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
            Some(serde_json::Value::String(_)) => Err(format!("field '{key}' must not be empty")),
            Some(_) => Err(format!("field '{key}' must be a string")),
        }
    };
    let creds = StdinCreds {
        name: get_str("name")?,
        reg_token: get_str("reg_token")?
            .ok_or_else(|| "field 'reg_token' is required".to_string())?,
        server_url: get_str("server_url")?
            .ok_or_else(|| "field 'server_url' is required".to_string())?,
        release_pubkey_b64: get_str("release_pubkey_b64")?,
        release_host: get_str("release_host")?,
        insecure: match obj.get("insecure") {
            None | Some(serde_json::Value::Null) => false,
            Some(serde_json::Value::Bool(b)) => *b,
            Some(_) => return Err("field 'insecure' must be a boolean".to_string()),
        },
    };
    Ok(creds)
}

/// Read the single credentials line from stdin. EOF or an empty feed is an
/// error (fail closed — nothing registers), and the line is length-capped
/// so a stuck pipe cannot stream the whole terminal into the parser.
pub(crate) fn read_stdin_creds() -> Result<StdinCreds, String> {
    read_stdin_creds_line().and_then(|line| parse_stdin_creds(&line))
}

fn read_stdin_creds_line() -> Result<String, String> {
    use std::io::BufRead;
    let mut line = String::new();
    let stdin = std::io::stdin();
    let n = stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("cannot read credentials from stdin: {e}"))?;
    if n == 0 {
        return Err("no credentials on stdin (EOF) — nothing was registered".to_string());
    }
    if line.len() > STDIN_CREDS_MAX_BYTES {
        return Err(format!(
            "credentials line exceeds {STDIN_CREDS_MAX_BYTES} bytes — refusing to parse"
        ));
    }
    Ok(line)
}

pub(crate) async fn cmd_register(args: &[String]) {
    let mut name = String::new();
    let mut code = String::new();
    let mut reg_token = String::new();
    let mut server_url = String::new();
    let mut release_pubkey_b64: Option<String> = None;
    let mut release_host: Option<String> = None;
    let mut insecure = false;
    // --yes skips the interactive "register with <url>?" confirmation.
    let mut yes = false;
    let mut allow_kill_live_sessions = false;
    // Credentials arrive as one JSON line on stdin instead of argv (issue
    // #5). Mutually exclusive with every credential-bearing argv flag.
    let mut stdin_creds = false;
    let mut argv_creds_seen = false; // any of --code/-c, --reg-token/-r, --server-url/-s

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return crate::cli_help::cmd_help(&["register".into()]),
            "--name" | "-n" => {
                name = require_arg(args, i, "--name");
                i += 2;
            }
            "--code" | "-c" => {
                argv_creds_seen = true;
                code = require_arg(args, i, "--code");
                i += 2;
            }
            "--reg-token" | "-r" => {
                argv_creds_seen = true;
                reg_token = require_arg(args, i, "--reg-token");
                i += 2;
            }
            "--server-url" | "-s" => {
                argv_creds_seen = true;
                server_url = require_arg(args, i, "--server-url");
                i += 2;
            }
            "--release-pubkey" => {
                release_pubkey_b64 = Some(require_arg(args, i, "--release-pubkey"));
                i += 2;
            }
            // Upgrade-channel base (gitea#14) — the flat asset directory this
            // installer rendered from. Validated + trailing-slash-trimmed the
            // same way as `omtc init --release-host`.
            "--release-host" => {
                let value = require_arg(args, i, "--release-host");
                release_host = Some(normalize_release_host_arg("--release-host", &value));
                i += 2;
            }
            // --insecure skips TLS cert verification for this register call
            // AND sets DANGER_ACCEPT_INVALID_CERTS for subsequent transport
            // runs in this same process. Refused against public-looking hosts.
            // Default: OFF. Use only when registering against a dev/test host
            // with a self-signed cert.
            "--insecure" => {
                insecure = true;
                i += 1;
            }
            "--yes" | "-y" => {
                yes = true;
                i += 1;
            }
            "--allow-kill-live-sessions" => {
                allow_kill_live_sessions = true;
                i += 1;
            }
            // One JSON line on stdin: {"reg_token","server_url",...}. Keeps
            // the reg token out of argv/env/history on the target machine
            // (issue #5 SSH-install). See parse_stdin_creds for the schema.
            "--stdin-creds" => {
                stdin_creds = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    if stdin_creds && argv_creds_seen {
        // Set by the --code/-c, --reg-token/-r, --server-url/-s parse arms:
        // matching PARSED FLAGS (not raw argv, whose VALUES could equal a
        // flag string) so the stdin creds can never be silently overridden.
        eprintln!(
            "Error: --stdin-creds cannot be combined with --code/-c, --reg-token/-r \
             or --server-url/-s (credentials would be split across two channels)"
        );
        std::process::exit(2);
    }
    if stdin_creds {
        match read_stdin_creds() {
            Ok(creds) => {
                if name.is_empty() {
                    name = creds.name.unwrap_or_default();
                }
                reg_token = creds.reg_token;
                server_url = creds.server_url;
                release_pubkey_b64 = creds.release_pubkey_b64;
                if creds.release_host.is_some() {
                    let value = creds.release_host.clone().unwrap();
                    release_host = Some(normalize_release_host_arg("--release-host", &value));
                }
                insecure = creds.insecure;
                // stdin carries the credentials, so it cannot also serve the
                // interactive confirmation — behave like non-interactive.
                yes = true;
                println!("Registering with credentials read from stdin.");
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(2);
            }
        }
    }

    if insecure {
        if is_public_host(&code) || is_public_host(&server_url) {
            eprintln!(
                "Error: --insecure refused for a public-looking host. Use a \
                 real CA-signed cert, or register against an internal URL."
            );
            std::process::exit(2);
        }
        eprintln!("(warning) --insecure: TLS verification disabled for this register call");
    }

    // Parse --code: format is <server-url>/<token>
    if !code.is_empty()
        && let Some(idx) = code.rfind('/')
        && idx > 0
    {
        let prefix = &code[..idx];
        reg_token = code[idx + 1..].to_string();
        if (prefix.starts_with("https://") || prefix.starts_with("http://"))
            && server_url.is_empty()
        {
            server_url = prefix.to_string();
        }
    }

    if name.is_empty() {
        let hostname = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "unknown".to_string());
        name = format!("{}@{}", user, hostname);
    }
    if reg_token.is_empty() {
        eprintln!("Error: --code or --reg-token is required");
        std::process::exit(1);
    }
    if server_url.is_empty() {
        eprintln!("Error: --server-url is required (or use --code with a full URL)");
        std::process::exit(1);
    }
    if let Some(pk) = release_pubkey_b64.as_deref() {
        validate_release_pubkey_b64("--release-pubkey", pk);
    }

    // The final resolved base every API call (and the device token) will
    // hit — same normalization ApiClient applies. Shown before confirming so
    // a pasted reg-code cannot silently point this device at another server
    // (issue #178 R1).
    let resolved_server_url = server_url.trim_end_matches('/').to_string();
    println!("Registering '{name}' with server: {resolved_server_url}");
    let is_tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
    match confirm_registration(
        &resolved_server_url,
        yes,
        is_tty,
        std::io::stdin(),
        std::io::stdout(),
    ) {
        Ok(true) => {}
        Ok(false) => {
            println!("Aborted.");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("cannot read confirmation ({e}) — aborted. Pass --yes to skip.");
            std::process::exit(1);
        }
    }

    let api = omtc_lib::api::ApiClient::new_with_insecure(&resolved_server_url, "", insecure);
    let resp = match api.register(&name, &reg_token).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };

    let mut cfg = fresh_registered_client_config(
        resp.device_id.clone(),
        resp.device_token.clone(),
        resolved_server_url.clone(),
        release_pubkey_b64,
        release_host,
    );
    // Re-registering overwrites the config (device identity changes), but the
    // release trust is not identity: the pinned pubkey is the update trust
    // anchor and `release_host` is a channel choice. Keep both across
    // re-registration — an explicit CLI flag wins over the recorded value —
    // so `omtc register` without release flags can never silently strip the
    // pin and leave the device unable to verify its next upgrade.
    // Same for the P2P opt-out.
    // An EXISTING config that cannot be read must abort, not silently
    // drop the recorded release trust: saving without it would strip the
    // pin/channel the device needs to verify its next upgrade (codex F-2
    // follow-up — `if let Ok` treated every failure as "nothing to keep").
    let old_cfg = match ClientConfig::load_or_absent(&ClientConfig::default_config_path()) {
        Ok(old) => {
            cfg = keep_release_preferences(cfg, old.clone());
            old
        }
        Err(e) => {
            let cleanup_api = omtc_lib::api::ApiClient::new_with_insecure(
                &resolved_server_url,
                &resp.device_token,
                insecure,
            );
            let _ = cleanup_api.self_delete_checked().await;
            let config_path = ClientConfig::default_config_path();
            eprintln!(
                "Error: refusing to save config: cannot read existing {}: {e} \
                 (nothing was written; repair or remove the file, then re-register)",
                config_path.display()
            );
            std::process::exit(1);
        }
    };

    // Guard live PTY sessions: if pty-holder has live sessions (or cannot be
    // queried cleanly), legacy `/ws/client` reconcile on the new omts would
    // kill unknown live SIDs. Automatically enable device-relay on the new omts
    // BEFORE overwriting client.conf, or abort unless `--allow-kill-live-sessions`
    // was explicitly passed (never inferred from `--yes` or `--stdin-creds`,
    // which automated installers pass for registration confirmation).
    let holder_check = crate::runtime::count_live_holder_sessions().await;
    let must_protect_live = match &holder_check {
        Ok(0) => false,
        Ok(_) | Err(_) => true,
    };
    let mut enabled_device_relay = false;
    if must_protect_live {
        let handoff_result = match crate::device_catalog::Catalog::open() {
            Ok(catalog) => catalog.handoff_from_omts(&cfg).await,
            Err(e) => Err(e),
        };
        match handoff_result {
            Ok(()) => {
                enabled_device_relay = true;
                println!("Enabled device-relay on the new omts so existing live terminal sessions are preserved.");
            }
            Err(e)
                if allow_kill_live_sessions
                    && !crate::device_catalog::catalog_handoff_pending(&cfg) =>
            {
                eprintln!(
                    "Warning: could not enable device-relay ({e}); continuing in legacy mode because --allow-kill-live-sessions was passed."
                );
            }
            Err(e) => {
                let _ = crate::device_catalog::remove_marker_id(
                    &crate::device_paths::device_catalog_pending_path(),
                    &cfg.device_id,
                );
                let cleanup_api = omtc_lib::api::ApiClient::new_with_insecure(
                    &resolved_server_url,
                    &resp.device_token,
                    insecure,
                );
                let _ = cleanup_api.self_delete_checked().await;
                let detail = match &holder_check {
                    Ok(n) => format!("{n} live terminal session(s) are running in pty-holder"),
                    Err(err) => format!("cannot verify whether pty-holder has live sessions ({err})"),
                };
                eprintln!(
                    "Error: {detail}, and target omts could not enable device-relay ({e}). \
                     Refusing to overwrite {} because legacy reconcile would kill unknown live sessions. \
                     Pass --allow-kill-live-sessions explicitly if you want to discard them.",
                    ClientConfig::default_config_path().display()
                );
                std::process::exit(1);
            }
        }
    }

    let config_path = ClientConfig::default_config_path();
    if let Err(e) = cfg.save(&config_path) {
        let _ = crate::device_catalog::remove_marker_id(
            &crate::device_paths::device_catalog_owner_path(),
            &cfg.device_id,
        );
        let _ = crate::device_catalog::remove_marker_id(
            &crate::device_paths::device_catalog_pending_path(),
            &cfg.device_id,
        );
        let cleanup_api = omtc_lib::api::ApiClient::new_with_insecure(
            &resolved_server_url,
            &resp.device_token,
            insecure,
        );
        let _ = cleanup_api.self_delete_checked().await;
        eprintln!("Error saving config: {}", e);
        std::process::exit(1);
    }
    if enabled_device_relay {
        let _ = crate::device_catalog::commit_single_catalog_owner(&cfg.device_id);
    } else if old_cfg.device_id != cfg.device_id {
        let _ = crate::device_catalog::commit_single_catalog_owner("");
    }
    println!("Registered as {} (device_id: {})", name, resp.device_id);
    println!("Config saved to {}", config_path.display());

    if crate::autostart::confirm_enable_if_tty("Enable omtc autostart? [y/N]") {
        match crate::autostart::enable() {
            Ok(()) => println!("autostart enabled."),
            Err(e) => eprintln!(
                "autostart enable failed: {e:#}. Run `omtc autostart enable` manually to retry."
            ),
        }
    } else if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        println!("Tip: run `omtc autostart enable` to survive reboots.");
    }

    // Auto-start the transport after registration
    println!("\nStarting the transport...");
    start_daemon_background();
}

/// Registration confirmation (issue #178 R1). Registration hands the device
/// identity and device token to the server named on the command line, so the
/// interactive path shows the resolved URL and requires `y`. `--yes` skips;
/// non-TTY callers (installers, e2e) chose the server themselves and cannot
/// answer a prompt, so they proceed with the URL printed on the record.
/// The prompt is injectable (R/W like `metainfo_upgrade::prompt_yes_no`)
/// so tests can pin the three branches without a stdin pipe dance.
pub(crate) fn confirm_registration<R: std::io::Read, W: std::io::Write>(
    server_url: &str,
    yes: bool,
    is_tty: bool,
    input: R,
    mut out: W,
) -> std::io::Result<bool> {
    if yes {
        return Ok(true);
    }
    if !is_tty {
        writeln!(out, "(non-interactive) registering with {server_url}")?;
        return Ok(true);
    }
    omtc_lib::metainfo_upgrade::prompt_yes_no(
        &format!("Register this device with {server_url}?"),
        input,
        out,
    )
}

#[cfg(test)]
mod confirm_registration_tests {
    use super::confirm_registration;

    const URL: &str = "https://omts.example/omt";

    fn run(input: &str, yes: bool, is_tty: bool) -> (bool, String) {
        let mut out = Vec::new();
        let ok = confirm_registration(URL, yes, is_tty, input.as_bytes(), &mut out).unwrap();
        (ok, String::from_utf8(out).unwrap())
    }

    #[test]
    fn yes_flag_skips_the_prompt() {
        let (ok, out) = run("", true, true);
        assert!(ok);
        assert!(out.is_empty(), "no prompt when --yes: {out:?}");
    }

    #[test]
    fn interactive_y_confirms_and_shows_the_url() {
        let (ok, out) = run("y\n", false, true);
        assert!(ok);
        assert!(out.contains(URL), "prompt must name the server: {out:?}");
    }

    #[test]
    fn interactive_anything_else_denies() {
        for answer in ["n\n", "\n", "yes please\n"] {
            let (ok, _) = run(answer, false, true);
            assert!(!ok, "answer {answer:?} must deny");
        }
    }

    #[test]
    fn non_tty_proceeds_with_the_url_on_the_record() {
        let (ok, out) = run("", false, false);
        assert!(ok);
        assert!(
            out.contains(URL),
            "scripted runs still print the target: {out:?}"
        );
    }

    #[test]
    fn is_public_host_rejects_userinfo_spoof_and_handles_ips() {
        use super::is_public_host;
        assert!(is_public_host("https://localhost:secret@evil.example.com/tok"));
        assert!(is_public_host("https://127.0.0.1:pass@public.example.com/tok"));
        assert!(is_public_host("https://fc00.example.com/tok"));
        assert!(is_public_host("https://fd12.example.com/tok"));
        assert!(!is_public_host("https://localhost:8443/tok"));
        assert!(!is_public_host("https://127.0.0.1:8443/tok"));
        assert!(!is_public_host("https://[::1]:8443/tok"));
        assert!(!is_public_host("https://[fd12::1]:8443/tok"));
        assert!(!is_public_host("https://192.168.1.10:8443/tok"));
    }
}

// Minimal hostname support
pub(crate) mod hostname {
    use std::ffi::OsString;

    #[cfg(unix)]
    pub fn get() -> Result<OsString, String> {
        let mut buf = vec![0u8; 256];
        let ret = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if ret != 0 {
            return Err("gethostname failed".to_string());
        }
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok(OsString::from(
            String::from_utf8_lossy(&buf[..len]).to_string(),
        ))
    }

    #[cfg(windows)]
    pub fn get() -> Result<OsString, String> {
        // On Windows, std::env::var("COMPUTERNAME") is the standard hostname source.
        std::env::var("COMPUTERNAME")
            .map(OsString::from)
            .map_err(|_| "COMPUTERNAME not set".to_string())
    }
}

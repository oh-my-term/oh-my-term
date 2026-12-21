//! Onboarding state helpers.
//!
//! Mobile onboarding is a single step: collect a server URL, validate it, and
//! hand control to the bundled terminal HTML (served by Tauri locally from
//! the signed bundle) for login / device registration / OAuth. All auth logic
//! (password, TOTP, Feishu OAuth) lives in the shared web UI at `terminal.html`;
//! omtn-android is a thin signed-HTML shell.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnboardingTlsMode {
    Strict,
    DangerAcceptInvalid,
}

fn onboarding_tls_mode_for(
    debug_build: bool,
    _danger_accept_invalid_env: bool,
) -> OnboardingTlsMode {
    if debug_build {
        OnboardingTlsMode::DangerAcceptInvalid
    } else {
        OnboardingTlsMode::Strict
    }
}

fn onboarding_tls_mode() -> OnboardingTlsMode {
    #[cfg(debug_assertions)]
    {
        onboarding_tls_mode_for(true, std::env::var("DANGER_ACCEPT_INVALID_CERTS").is_ok())
    }

    #[cfg(not(debug_assertions))]
    {
        OnboardingTlsMode::Strict
    }
}

/// Normalise a server URL entered by the user.
///
/// Rules (applied in order):
/// 1. Reject empty input.
/// 2. Reject any scheme that is NOT `https://`.
/// 3. Strip one trailing `/` (if present after the host/port).
///
/// Returns the normalised URL or an error string suitable for the frontend.
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("server URL must not be empty".to_string());
    }

    if !trimmed.starts_with("https://") {
        return Err("not https".to_string());
    }

    let host_part = &trimmed["https://".len()..];
    if host_part.is_empty() {
        return Err("server URL must not be empty".to_string());
    }

    let normalised = trimmed.trim_end_matches('/');
    Ok(normalised.to_string())
}

/// Probe `<base_url>/api/v1/version` and verify the HTTP response is 200.
///
/// On success returns the normalised URL (same as `normalize_server_url` output).
/// On failure returns a human-readable error string.
pub async fn validate_server_url(raw: &str) -> Result<String, String> {
    let base_url = normalize_server_url(raw)?;
    let health_url = format!("{base_url}/api/v1/version");

    let mode = onboarding_tls_mode();
    let mut client = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(std::time::Duration::from_secs(10));
    if mode == OnboardingTlsMode::DangerAcceptInvalid {
        tracing::warn!("onboarding: accepting invalid TLS certificates in debug/e2e mode");
        client = client.danger_accept_invalid_certs(true);
    }
    let client = client
        .build()
        .map_err(|e| format!("http client build failed: {e}"))?;

    let response = client.get(&health_url).send().await.map_err(|e| {
        let msg = e.to_string().to_lowercase();
        if msg.contains("connection refused") {
            "connection refused".to_string()
        } else if msg.contains("timed out") || msg.contains("timeout") {
            "timeout".to_string()
        } else {
            format!("connection error: {e}")
        }
    })?;

    let status = response.status();
    if status.as_u16() == 200 {
        Ok(base_url)
    } else {
        Err(format!("bad status {}", status.as_u16()))
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
pub fn read_saved_web_base_url(
    web_base_url: Option<&[u8]>,
    legacy_server_url: Option<&[u8]>,
) -> Option<String> {
    web_base_url
        .or(legacy_server_url)
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_server_url_strips_trailing_slash() {
        let result = normalize_server_url("https://example.com/").unwrap();
        assert_eq!(result, "https://example.com");
    }

    #[test]
    fn normalize_server_url_strips_multiple_trailing_slashes() {
        let result = normalize_server_url("https://example.com///").unwrap();
        assert_eq!(result, "https://example.com");
    }

    #[test]
    fn normalize_server_url_no_trailing_slash_unchanged() {
        let result = normalize_server_url("https://example.com").unwrap();
        assert_eq!(result, "https://example.com");
    }

    #[test]
    fn normalize_server_url_rejects_http() {
        let err = normalize_server_url("http://example.com").unwrap_err();
        assert_eq!(err, "not https");
    }

    #[test]
    fn normalize_server_url_rejects_http_mixed_case() {
        let err = normalize_server_url("HTTP://example.com").unwrap_err();
        assert_eq!(err, "not https");
    }

    #[test]
    fn normalize_server_url_rejects_no_scheme() {
        let err = normalize_server_url("example.com").unwrap_err();
        assert_eq!(err, "not https");
    }

    #[test]
    fn normalize_server_url_rejects_empty() {
        let err = normalize_server_url("").unwrap_err();
        assert_eq!(err, "server URL must not be empty");
    }

    #[test]
    fn normalize_server_url_rejects_whitespace_only() {
        let err = normalize_server_url("   ").unwrap_err();
        assert_eq!(err, "server URL must not be empty");
    }

    #[test]
    fn normalize_server_url_accepts_https_with_port() {
        let result = normalize_server_url("https://192.168.1.1:6443/").unwrap();
        assert_eq!(result, "https://192.168.1.1:6443");
    }

    #[test]
    fn normalize_server_url_accepts_https_with_port_no_slash() {
        let result = normalize_server_url("https://my.server.example:8443").unwrap();
        assert_eq!(result, "https://my.server.example:8443");
    }

    #[test]
    fn normalize_server_url_trims_leading_whitespace() {
        let result = normalize_server_url("  https://example.com  ").unwrap();
        assert_eq!(result, "https://example.com");
    }

    #[test]
    fn normalize_server_url_rejects_scheme_only() {
        let err = normalize_server_url("https://").unwrap_err();
        assert_eq!(err, "server URL must not be empty");
    }

    #[test]
    fn normalize_server_url_rejects_ftp_scheme() {
        let err = normalize_server_url("ftp://example.com").unwrap_err();
        assert_eq!(err, "not https");
    }

    #[test]
    fn onboarding_tls_mode_debug_build_allows_invalid_certs_even_without_env_override() {
        assert_eq!(
            onboarding_tls_mode_for(true, false),
            OnboardingTlsMode::DangerAcceptInvalid
        );
    }

    #[test]
    fn onboarding_tls_mode_release_build_ignores_env_override() {
        assert_eq!(
            onboarding_tls_mode_for(false, true),
            OnboardingTlsMode::Strict
        );
    }

    #[test]
    fn onboarding_tls_mode_release_build_without_env_is_strict() {
        assert_eq!(
            onboarding_tls_mode_for(false, false),
            OnboardingTlsMode::Strict
        );
    }

    #[test]
    fn read_saved_web_base_url_prefers_new_key() {
        let out = read_saved_web_base_url(
            Some(b"https://example.com/new/"),
            Some(b"https://example.com/legacy/"),
        );
        assert_eq!(out.as_deref(), Some("https://example.com/new/"));
    }

    #[test]
    fn read_saved_web_base_url_falls_back_to_legacy_key() {
        let out = read_saved_web_base_url(None, Some(b"https://example.com/legacy/"));
        assert_eq!(out.as_deref(), Some("https://example.com/legacy/"));
    }
}

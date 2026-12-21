//! Store-managed `omtn` version checks for Apple App Store (iOS / Mac App Store)
//! and Google Play (Android).
//!
//! Shared by `omtn-desktop` and `omtn-android` via `#[path = "../../omtn_store_update.rs"]`.
//! Read-only version lookup only: never downloads binaries or bypasses store
//! distribution.

use std::time::Duration;

pub const APPLE_STORE_URL: &str = "https://apps.apple.com/app/id6812598428";
pub const ITUNES_LOOKUP_URL: &str = "https://itunes.apple.com/lookup?id=6812598428";

pub const GOOGLE_PLAY_STORE_URL: &str =
    "https://play.google.com/store/apps/details?id=com.ohmyterm.mobile";
pub const GOOGLE_PLAY_LOOKUP_URL: &str =
    "https://play.google.com/store/apps/details?id=com.ohmyterm.mobile&hl=en&gl=US";

const MAX_ITUNES_BYTES: usize = 256 * 1024;
const MAX_GOOGLE_PLAY_BYTES: usize = 2 * 1024 * 1024;
const STORE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const STORE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const GOOGLE_PLAY_USER_AGENT: &str = "Mozilla/5.0";

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    AppleAppStore,
    GooglePlay,
}

impl StoreKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppleAppStore => "app_store",
            Self::GooglePlay => "google_play",
        }
    }

    pub const fn default_store_url(self) -> &'static str {
        match self {
            Self::AppleAppStore => APPLE_STORE_URL,
            Self::GooglePlay => GOOGLE_PLAY_STORE_URL,
        }
    }

    pub const fn lookup_url(self) -> &'static str {
        match self {
            Self::AppleAppStore => ITUNES_LOOKUP_URL,
            Self::GooglePlay => GOOGLE_PLAY_LOOKUP_URL,
        }
    }

    const fn max_response_bytes(self) -> usize {
        match self {
            Self::AppleAppStore => MAX_ITUNES_BYTES,
            Self::GooglePlay => MAX_GOOGLE_PLAY_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StoreUpdateCheckStatus {
    pub state: String,
    pub store: String,
    pub current_version: String,
    pub latest_version: String,
    pub store_url: String,
}

pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(STORE_CONNECT_TIMEOUT)
        .timeout(STORE_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
}

#[allow(dead_code)]
pub fn build_default_client() -> Result<reqwest::Client, String> {
    client_builder()
        .build()
        .map_err(|error| format!("store check http client build failed: {error}"))
}

pub fn parse_dotted_version(value: &str) -> Option<Vec<u64>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Option<Vec<u64>> = trimmed
        .split('.')
        .map(|segment| {
            if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            segment.parse::<u64>().ok()
        })
        .collect();
    parts.filter(|segments| segments.len() >= 2)
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    let (latest_parts, current_parts) =
        match (parse_dotted_version(latest), parse_dotted_version(current)) {
            (Some(latest_parts), Some(current_parts)) => (latest_parts, current_parts),
            _ => return false,
        };
    let len = latest_parts.len().max(current_parts.len());
    for index in 0..len {
        let latest_segment = latest_parts.get(index).copied().unwrap_or(0);
        let current_segment = current_parts.get(index).copied().unwrap_or(0);
        if latest_segment != current_segment {
            return latest_segment > current_segment;
        }
    }
    false
}

pub fn parse_itunes_lookup(body: &str) -> Result<Option<(String, String)>, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|error| format!("invalid app store lookup: {error}"))?;
    let Some(app) = json
        .get("results")
        .and_then(|value| value.as_array())
        .and_then(|entries| entries.first())
    else {
        return Ok(None);
    };
    let version = app
        .get("version")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("");
    if version.is_empty() {
        return Ok(None);
    }
    let store_url = app
        .get("trackId")
        .and_then(|value| value.as_u64())
        .map(|track_id| format!("https://apps.apple.com/app/id{track_id}"))
        .unwrap_or_else(|| APPLE_STORE_URL.to_string());
    Ok(Some((version.to_string(), store_url)))
}

fn extract_bracketed_version(haystack: &str, prefix: &str, suffix: &str) -> Option<String> {
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(prefix) {
        let value_start = offset + pos + prefix.len();
        let rest = &haystack[value_start..];
        let end_rel = rest.find(suffix)?;
        let candidate = rest[..end_rel].trim();
        if candidate.len() <= 32 && parse_dotted_version(candidate).is_some() {
            return Some(candidate.to_string());
        }
        offset = value_start;
    }
    None
}

fn extract_json_ld_software_version(html: &str) -> Option<String> {
    let key = "\"softwareVersion\"";
    let mut offset = 0;
    while let Some(pos) = html[offset..].find(key) {
        let after_key = &html[offset + pos + key.len()..];
        let after_colon = after_key.trim_start().strip_prefix(':')?.trim_start();
        if let Some(after_quote) = after_colon.strip_prefix('"') {
            if let Some(end_quote) = after_quote.find('"') {
                let candidate = after_quote[..end_quote].trim();
                if candidate.len() <= 32 && parse_dotted_version(candidate).is_some() {
                    return Some(candidate.to_string());
                }
            }
        }
        offset += pos + key.len();
    }
    None
}

pub fn parse_google_play_version(html: &str) -> Option<String> {
    extract_bracketed_version(html, "\"141\":[[[\"", "\"]]")
        .or_else(|| extract_bracketed_version(html, "[[[\"", "\"]]"))
        .or_else(|| extract_json_ld_software_version(html))
}

async fn read_response_text_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    if let Some(len) = response.content_length() {
        if len as usize > max_bytes {
            return Err(format!("store response exceeds {max_bytes} bytes"));
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("store response read failed: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("store response exceeds {max_bytes} bytes"));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| "store response is not valid UTF-8".to_string())
}

pub async fn check_store_update(
    store: StoreKind,
    current_version: &str,
    client: &reqwest::Client,
) -> Result<StoreUpdateCheckStatus, String> {
    check_store_update_from_url(store, store.lookup_url(), current_version, client).await
}

pub async fn check_store_update_from_url(
    store: StoreKind,
    lookup_url: &str,
    current_version: &str,
    client: &reqwest::Client,
) -> Result<StoreUpdateCheckStatus, String> {
    let mut request = client.get(lookup_url).header("Cache-Control", "no-cache");
    if store == StoreKind::GooglePlay {
        request = request.header("User-Agent", GOOGLE_PLAY_USER_AGENT);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("store lookup failed: {error}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(StoreUpdateCheckStatus {
            state: "store_absent".to_string(),
            store: store.as_str().to_string(),
            current_version: current_version.to_string(),
            latest_version: String::new(),
            store_url: store.default_store_url().to_string(),
        });
    }
    if !status.is_success() {
        return Err(format!("store lookup returned HTTP {}", status.as_u16()));
    }
    let body = read_response_text_bounded(response, store.max_response_bytes()).await?;
    let parsed = match store {
        StoreKind::AppleAppStore => parse_itunes_lookup(&body)?,
        StoreKind::GooglePlay => match parse_google_play_version(&body) {
            Some(version) => Some((version, GOOGLE_PLAY_STORE_URL.to_string())),
            None => return Err("google play version unavailable".to_string()),
        },
    };
    let Some((latest_version, store_url)) = parsed else {
        return Ok(StoreUpdateCheckStatus {
            state: "store_absent".to_string(),
            store: store.as_str().to_string(),
            current_version: current_version.to_string(),
            latest_version: String::new(),
            store_url: store.default_store_url().to_string(),
        });
    };
    let state = if is_newer_version(&latest_version, current_version) {
        "update_available"
    } else {
        "up_to_date"
    };
    Ok(StoreUpdateCheckStatus {
        state: state.to_string(),
        store: store.as_str().to_string(),
        current_version: current_version.to_string(),
        latest_version,
        store_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve_once(status_line: &str, content_type: &str, body: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let response = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/lookup")
    }

    #[test]
    fn dotted_version_comparison_handles_normal_and_malformed_inputs() {
        assert!(is_newer_version("5.8.1", "5.8.0"));
        assert!(is_newer_version("5.10.0", "5.9.9"));
        assert!(!is_newer_version("5.8.0", "5.8.0"));
        assert!(!is_newer_version("5.7.9", "5.8.0"));
        assert!(!is_newer_version("5.x.0", "5.8.0"));
        assert!(!is_newer_version("5.8.0", "5.x.0"));
        assert!(!is_newer_version("6", "5.8.0"));
    }

    #[test]
    fn parses_google_play_primary_and_json_ld_markers() {
        let html = r#"prefix,"141":[[["5.9.2"]],[[[36]],[[[26,"8.0"]]]]],"145":[]"#;
        assert_eq!(parse_google_play_version(html).as_deref(), Some("5.9.2"));

        let fallback = r#"<script type="application/ld+json">{"softwareVersion": "5.10.1"}</script>"#;
        assert_eq!(parse_google_play_version(fallback).as_deref(), Some("5.10.1"));

        assert_eq!(parse_google_play_version("<html>no version</html>"), None);
    }

    #[tokio::test]
    async fn apple_app_store_check_reports_update_up_to_date_and_absent() {
        let client = reqwest::Client::builder().no_proxy().build().expect("client");

        let newer_url = serve_once(
            "200 OK",
            "application/json",
            r#"{"resultCount":1,"results":[{"version":"5.9.0","trackId":6812598428}]}"#,
        );
        let newer = check_store_update_from_url(StoreKind::AppleAppStore, &newer_url, "5.8.0", &client)
            .await
            .expect("newer check");
        assert_eq!(newer.state, "update_available");
        assert_eq!(newer.store, "app_store");
        assert_eq!(newer.latest_version, "5.9.0");
        assert_eq!(newer.store_url, "https://apps.apple.com/app/id6812598428");

        let same_url = serve_once(
            "200 OK",
            "application/json",
            r#"{"resultCount":1,"results":[{"version":"5.8.0","trackId":6812598428}]}"#,
        );
        let same = check_store_update_from_url(StoreKind::AppleAppStore, &same_url, "5.8.0", &client)
            .await
            .expect("same check");
        assert_eq!(same.state, "up_to_date");

        let absent_url = serve_once("200 OK", "application/json", r#"{"resultCount":0,"results":[]}"#);
        let absent = check_store_update_from_url(StoreKind::AppleAppStore, &absent_url, "5.8.0", &client)
            .await
            .expect("absent check");
        assert_eq!(absent.state, "store_absent");
        assert_eq!(absent.store_url, APPLE_STORE_URL);
    }

    #[tokio::test]
    async fn google_play_check_reports_update_up_to_date_404_and_parse_error() {
        let client = reqwest::Client::builder().no_proxy().build().expect("client");

        let newer_url = serve_once(
            "200 OK",
            "text/html",
            r#"<html>"141":[[["5.9.0"]],[[[36]]]]</html>"#,
        );
        let newer = check_store_update_from_url(StoreKind::GooglePlay, &newer_url, "5.8.0", &client)
            .await
            .expect("play newer");
        assert_eq!(newer.state, "update_available");
        assert_eq!(newer.store, "google_play");
        assert_eq!(newer.latest_version, "5.9.0");
        assert_eq!(newer.store_url, GOOGLE_PLAY_STORE_URL);

        let same_url = serve_once(
            "200 OK",
            "text/html",
            r#"<html>"141":[[["5.8.0"]],[[[36]]]]</html>"#,
        );
        let same = check_store_update_from_url(StoreKind::GooglePlay, &same_url, "5.8.0", &client)
            .await
            .expect("play same");
        assert_eq!(same.state, "up_to_date");

        let missing_url = serve_once("404 Not Found", "text/html", "not found");
        let missing = check_store_update_from_url(StoreKind::GooglePlay, &missing_url, "5.8.0", &client)
            .await
            .expect("play 404");
        assert_eq!(missing.state, "store_absent");

        let broken_url = serve_once("200 OK", "text/html", "<html>consent page</html>");
        let err = check_store_update_from_url(StoreKind::GooglePlay, &broken_url, "5.8.0", &client)
            .await
            .expect_err("unparseable play page must error");
        assert!(err.contains("google play version unavailable"));
    }
}

//! HTTP transport and URL-policy enforcement for omta updates.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use url::Url;

use crate::error::{Result, WebUpdaterError};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UrlPolicy {
    pub allow_http: bool,
}

/// Egress proxy decision for update fetches (#3 三档). The updater is pure
/// mechanism — the SHELL resolves its global proxy config into one of these
/// at each check (stale-at-startup would miss mid-session config changes):
/// `System` keeps reqwest's env-default behavior, `Direct` forces no proxy,
/// `Custom` tunnels through the given http://… or socks5://… URL (invalid
/// URLs error the fetch — an invalid custom must not silently fall back to
/// direct and bypass the user's egress intent).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EgressProxy {
    #[default]
    System,
    Direct,
    Custom(String),
    /// The configured egress is known to be unusable (the shell's proxy
    /// validation refused the stored endpoint). The request must NOT be
    /// attempted at all — r3-g (review omtn-p3d-r4 [P2]): pinning a
    /// "guaranteed dead" proxy address was only probabilistic (a local
    /// discard service could listen on it), so the closed gate is expressed
    /// directly: `apply_egress` errors before any dial.
    Unavailable,
}

/// Apply an [`EgressProxy`] to a blocking client builder. Exposed so the
/// shells' own ad-hoc fetch clients (e.g. the desktop channel probe) apply
/// the same decision the update path applies.
pub fn apply_egress(
    builder: reqwest::blocking::ClientBuilder,
    egress: &EgressProxy,
) -> Result<reqwest::blocking::ClientBuilder> {
    match egress {
        EgressProxy::System => Ok(builder),
        EgressProxy::Direct => Ok(builder.no_proxy()),
        EgressProxy::Custom(url) => {
            let proxy = reqwest::Proxy::all(url)
                .map_err(|e| WebUpdaterError::Http(format!("invalid proxy URL: {e}")))?;
            Ok(builder.proxy(proxy))
        }
        EgressProxy::Unavailable => Err(WebUpdaterError::Http(
            "proxy egress unavailable: the configured proxy endpoint is unusable".to_string(),
        )),
    }
}

/// The async-client twin of [`apply_egress`] (same decision, the builder
/// type reqwest's async `Client::builder()` returns) — used by the agent
/// http-fetch leg (#3 §4).
pub fn apply_egress_async(
    builder: reqwest::ClientBuilder,
    egress: &EgressProxy,
) -> Result<reqwest::ClientBuilder> {
    match egress {
        EgressProxy::System => Ok(builder),
        EgressProxy::Direct => Ok(builder.no_proxy()),
        EgressProxy::Custom(url) => {
            let proxy = reqwest::Proxy::all(url)
                .map_err(|e| WebUpdaterError::Http(format!("invalid proxy URL: {e}")))?;
            Ok(builder.proxy(proxy))
        }
        EgressProxy::Unavailable => Err(WebUpdaterError::Http(
            "proxy egress unavailable: the configured proxy endpoint is unusable".to_string(),
        )),
    }
}

/// Parse and validate an update URL. HTTPS is the default; HTTP requires an
/// explicit opt-in. All non-HTTP schemes are rejected even with that opt-in.
pub fn assert_url_allowed(url: &str, policy: UrlPolicy) -> Result<Url> {
    let parsed = Url::parse(url).map_err(|_| WebUpdaterError::InvalidUrl(url.to_string()))?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if policy.allow_http => Ok(parsed),
        "http" => Err(WebUpdaterError::InsecureUrl(url.to_string())),
        _ => Err(WebUpdaterError::UnsupportedUrlScheme(url.to_string())),
    }
}

/// Pluggable fetch source used by updater orchestration and tests.
pub trait HttpSource {
    /// Production sources expose their redirect policy so orchestration can
    /// reject an accidental `allow_http` configuration mismatch.
    fn url_policy(&self) -> Option<UrlPolicy> {
        None
    }

    fn fetch(&self, url: &str, byte_cap: usize) -> Result<Vec<u8>>;
    fn fetch_to_file(&self, url: &str, dest_path: &Path, byte_cap: u64) -> Result<()>;
}

/// Blocking production HTTP implementation. Bodies are read incrementally;
/// Content-Length is only an early rejection and never replaces the hard cap.
pub struct ReqwestHttpSource {
    client: Client,
    policy: UrlPolicy,
}

impl ReqwestHttpSource {
    pub fn new(allow_http: bool) -> Result<Self> {
        Self::with_timeouts(
            allow_http,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CONNECT_TIMEOUT,
            EgressProxy::System,
        )
    }

    /// Default timeouts with an explicit egress proxy decision (#3 三档).
    pub fn with_egress(allow_http: bool, egress: EgressProxy) -> Result<Self> {
        Self::with_timeouts(
            allow_http,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CONNECT_TIMEOUT,
            egress,
        )
    }

    pub fn with_timeouts(
        allow_http: bool,
        request_timeout: Duration,
        connect_timeout: Duration,
        egress: EgressProxy,
    ) -> Result<Self> {
        let policy = UrlPolicy { allow_http };
        let redirect_policy = Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match attempt.url().scheme() {
                "https" => attempt.follow(),
                "http" if policy.allow_http => attempt.follow(),
                "http" => attempt.error("redirect from HTTPS to HTTP is disabled"),
                _ => attempt.error("redirect to a non-HTTP URL is disabled"),
            }
        });
        let builder = Client::builder()
            .timeout(request_timeout)
            .connect_timeout(connect_timeout)
            .redirect(redirect_policy);
        let client = apply_egress(builder, &egress)?
            .build()
            .map_err(|e| WebUpdaterError::Http(e.to_string()))?;
        Ok(Self { client, policy })
    }

    fn response(&self, url: &str, cap: u64) -> Result<Response> {
        assert_url_allowed(url, self.policy)?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|e| WebUpdaterError::Http(e.to_string()))?;
        // reqwest intentionally declines some non-HTTP Location values
        // without invoking the redirect policy and returns the 3xx response.
        // Treat every unresolved redirect as an error.
        if response.status().is_redirection() {
            return Err(WebUpdaterError::Http(format!(
                "redirect rejected at {}",
                response.url()
            )));
        }
        let response = response
            .error_for_status()
            .map_err(|e| WebUpdaterError::Http(e.to_string()))?;
        // Defense in depth: validate the effective URL as well as every
        // redirect hop checked by the redirect policy.
        assert_url_allowed(response.url().as_str(), self.policy)?;
        if response.content_length().is_some_and(|length| length > cap) {
            return Err(WebUpdaterError::DownloadOversize { cap });
        }
        Ok(response)
    }

    fn copy_capped(mut response: Response, mut writer: impl Write, cap: u64) -> Result<u64> {
        let mut received = 0_u64;
        let mut buf = [0_u8; 16 * 1024];
        loop {
            let remaining = cap.saturating_sub(received);
            let read_limit = if remaining >= buf.len() as u64 {
                buf.len()
            } else {
                remaining as usize + 1
            };
            let count = response
                .read(&mut buf[..read_limit])
                .map_err(|e| WebUpdaterError::Http(e.to_string()))?;
            if count == 0 {
                return Ok(received);
            }
            received = received.saturating_add(count as u64);
            if received > cap {
                return Err(WebUpdaterError::DownloadOversize { cap });
            }
            writer.write_all(&buf[..count])?;
        }
    }
}

impl HttpSource for ReqwestHttpSource {
    fn url_policy(&self) -> Option<UrlPolicy> {
        Some(self.policy)
    }

    fn fetch(&self, url: &str, byte_cap: usize) -> Result<Vec<u8>> {
        let response = self.response(url, byte_cap as u64)?;
        let mut body = Vec::with_capacity(response.content_length().unwrap_or(0) as usize);
        Self::copy_capped(response, &mut body, byte_cap as u64)?;
        Ok(body)
    }

    fn fetch_to_file(&self, url: &str, dest_path: &Path, byte_cap: u64) -> Result<()> {
        let response = self.response(url, byte_cap)?;
        let result = (|| {
            let mut file = fs::File::create(dest_path)?;
            Self::copy_capped(response, &mut file, byte_cap)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = result {
            match fs::remove_file(dest_path) {
                Ok(()) => {}
                Err(cleanup) if cleanup.kind() == std::io::ErrorKind::NotFound => {}
                Err(cleanup) => {
                    return Err(WebUpdaterError::Io(format!(
                        "{error}; failed to clean partial download: {cleanup}"
                    )))
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn serve_once(response: Vec<u8>, delay: Duration) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request);
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let _ = socket.write_all(&response);
        });
        (format!("http://{address}/manifest.json"), handle)
    }

    #[test]
    fn scheme_policy() {
        assert!(assert_url_allowed("https://example.com", UrlPolicy::default()).is_ok());
        assert!(matches!(
            assert_url_allowed("http://example.com", UrlPolicy::default()),
            Err(WebUpdaterError::InsecureUrl(_))
        ));
        assert!(assert_url_allowed("http://example.com", UrlPolicy { allow_http: true }).is_ok());
        assert!(matches!(
            assert_url_allowed("file:///tmp/a", UrlPolicy { allow_http: true }),
            Err(WebUpdaterError::UnsupportedUrlScheme(_))
        ));
    }

    #[test]
    fn production_source_enforces_hard_cap_without_content_length() {
        let body = vec![b'x'; 20_000];
        let mut response = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        response.extend_from_slice(&body);
        let (url, server) = serve_once(response, Duration::ZERO);
        let source = ReqwestHttpSource::new(true).unwrap();
        assert!(matches!(
            source.fetch(&url, 19_999),
            Err(WebUpdaterError::DownloadOversize { cap: 19_999 })
        ));
        server.join().unwrap();
    }

    #[test]
    fn production_source_rechecks_redirect_scheme() {
        let response =
            b"HTTP/1.1 302 Found\r\nLocation: file:///tmp/evil\r\nContent-Length: 0\r\n\r\n"
                .to_vec();
        let (url, server) = serve_once(response, Duration::ZERO);
        let source = ReqwestHttpSource::new(true).unwrap();
        assert!(matches!(
            source.fetch(&url, 100),
            Err(WebUpdaterError::Http(_))
        ));
        server.join().unwrap();
    }

    #[test]
    fn egress_proxy_choices_build_or_error() {
        // System/Direct build fine; a VALID custom builds; an invalid custom
        // URL must ERROR (never silently fall back to direct — that would
        // bypass the user's egress intent, #3 design §4).
        for egress in [
            EgressProxy::System,
            EgressProxy::Direct,
            EgressProxy::Custom("socks5://127.0.0.1:1080".to_string()),
            EgressProxy::Custom("http://proxy.lan:3128".to_string()),
        ] {
            ReqwestHttpSource::with_timeouts(
                true,
                DEFAULT_REQUEST_TIMEOUT,
                DEFAULT_CONNECT_TIMEOUT,
                egress,
            )
            .unwrap();
        }
        let err = match ReqwestHttpSource::with_timeouts(
            true,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CONNECT_TIMEOUT,
            EgressProxy::Custom("not a url".to_string()),
        ) {
            Err(e) => e,
            Ok(_) => panic!("invalid custom proxy URL must error"),
        };
        assert!(err.to_string().contains("invalid proxy URL"), "{err}");
        // r3-g (review omtn-p3d-r4 [P2]): an unavailable egress refuses
        // BEFORE a client is built — no proxy address is dialed, so the
        // refusal cannot depend on "nothing happens to listen there".
        let err = ReqwestHttpSource::with_timeouts(
            true,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CONNECT_TIMEOUT,
            EgressProxy::Unavailable,
        )
        .err()
        .expect("unavailable egress must refuse the client");
        assert!(err.to_string().contains("egress unavailable"), "{err}");
    }

    #[test]
    fn production_source_has_request_timeout() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec();
        let (url, server) = serve_once(response, Duration::from_millis(150));
        let source = ReqwestHttpSource::with_timeouts(
            true,
            Duration::from_millis(30),
            Duration::from_millis(30),
            EgressProxy::System,
        )
        .unwrap();
        assert!(matches!(
            source.fetch(&url, 100),
            Err(WebUpdaterError::Http(_))
        ));
        server.join().unwrap();
    }
}

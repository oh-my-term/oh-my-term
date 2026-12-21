//! Central cookie builder.
//!
//! All `Set-Cookie` headers in the server MUST go through this module so
//! that the `Path=` attribute respects the server's configured
//! `url_prefix`. Without scoped paths, cookies on a shared-nginx deployment
//! (multiple omts instances mounted under different path prefixes on the
//! same hostname) would leak between apps — a P0 security issue.
//!
//! Rules baked into [`CookieBuilder::build`]:
//! - When `url_prefix` is empty, `Path=/`.
//! - When `url_prefix` starts with `/` (e.g. `/omt-prod`), `Path=/omt-prod/`.
//!   The trailing slash matches both `/omt-prod` and `/omt-prod/...` per
//!   RFC 6265 §5.1.4.
//!
//! The one exception is the session cookie behind https (issue #16 B1-05):
//! it is `__Host-jwt_token`, which a browser only accepts with `Path=/`, so
//! there the path is not scoped to `url_prefix`. See [`session_cookie`].

/// Compose the post-authentication redirect target: `{prefix}/` when the
/// server is mounted under a url_prefix, else `/`. Every OAuth /
/// test-auth callback lands on this URL, so the result carries the
/// prefix through to the browser so subsequent requests end up on the
/// correct path.
pub fn post_auth_redirect(url_prefix: &str) -> String {
    if url_prefix.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", url_prefix)
    }
}

#[cfg(test)]
mod post_auth_tests {
    use super::*;
    #[test]
    fn root_when_prefix_empty() {
        assert_eq!(post_auth_redirect(""), "/");
    }
    #[test]
    fn trailing_slash_when_prefix_set() {
        assert_eq!(post_auth_redirect("/omt-prod"), "/omt-prod/");
    }
}

/// Cookie `SameSite` attribute.
#[derive(Debug, Clone, Copy)]
pub enum SameSite {
    Strict,
    Lax,
    #[allow(dead_code)]
    None,
}

/// Builder for a single `Set-Cookie` header value.
pub struct CookieBuilder<'a> {
    pub name: &'a str,
    pub value: &'a str,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: SameSite,
    /// `Some(secs)` sets `Max-Age=secs`; `Some(0)` effectively deletes the
    /// cookie on the browser side. `None` omits the attribute (session).
    pub max_age_secs: Option<i64>,
}

impl CookieBuilder<'_> {
    /// Serialize this cookie to its `Set-Cookie` header value, scoped under
    /// `url_prefix` (empty or `/omt-prod`-style).
    pub fn build(&self, url_prefix: &str) -> String {
        let path = if url_prefix.is_empty() {
            "/".to_string()
        } else {
            format!("{}/", url_prefix)
        };
        self.serialize(&path, self.secure)
    }

    /// Serialize a `__Host-` cookie. The prefix is a promise the browser
    /// holds the server to — no `Domain`, `Path=/`, `Secure` — so the path
    /// ignores `url_prefix` and `Secure` is written whether or not the
    /// caller asked for it. Only [`session_cookie`] and
    /// [`clear_session_cookies`] need this.
    pub fn build_host(&self) -> String {
        self.serialize("/", true)
    }

    fn serialize(&self, path: &str, secure: bool) -> String {
        let same_site = match self.same_site {
            SameSite::Strict => "Strict",
            SameSite::Lax => "Lax",
            SameSite::None => "None",
        };
        // Format attributes in a fixed order so tests can match exactly.
        let mut s = format!(
            "{}={}; Path={}; SameSite={}",
            self.name, self.value, path, same_site
        );
        if self.http_only {
            s.push_str("; HttpOnly");
        }
        if secure {
            s.push_str("; Secure");
        }
        if let Some(max) = self.max_age_secs {
            s.push_str(&format!("; Max-Age={}", max));
        }
        s
    }
}

// =========================================================================
// Session cookie (issue #16 B1-05)
// =========================================================================

/// Name of the session (JWT) cookie on a plain-http deployment.
pub const SESSION_COOKIE: &str = "jwt_token";
/// Name of the session cookie behind https. The `__Host-` prefix makes the
/// browser keep the cookie host-only and refuse it unless it carries no
/// `Domain`, `Path=/` and `Secure`.
pub const HOST_SESSION_COOKIE: &str = "__Host-jwt_token";

/// Which name the session cookie uses on this deployment. It follows the
/// server's own `https_frontend` configuration and nothing else — never a
/// request header — so every response of a deployment names the cookie the
/// same way.
pub fn session_cookie_name(https_frontend: bool) -> &'static str {
    if https_frontend {
        HOST_SESSION_COOKIE
    } else {
        SESSION_COOKIE
    }
}

/// `Set-Cookie` value that stores the session JWT.
///
/// Behind https the cookie is `__Host-jwt_token` (issue #16 B1-05). Without
/// the prefix, a page on any sibling subdomain of the registrable domain can
/// send the browser its own `Set-Cookie: jwt_token=…; Domain=<that domain>;
/// Path=<prefix>/`, and the victim then arrives signed in as whoever planted
/// the cookie (session fixation). A browser refuses a `__Host-` cookie that
/// names a `Domain`, so a subdomain can no longer plant one. Two things come
/// with the prefix and were accepted knowingly: every session held before
/// the upgrade is gone once (the name changed), and `Path=/` sends the
/// cookie to every path on the host, other applications on a shared nginx
/// included.
///
/// On a plain-http deployment the browser drops a `__Host-` cookie outright
/// (it requires `Secure`), so nobody could log in with it: the legacy name
/// and the prefix-scoped path stay.
pub fn session_cookie(
    token: &str,
    https_frontend: bool,
    url_prefix: &str,
    max_age_secs: i64,
) -> String {
    let builder = CookieBuilder {
        name: session_cookie_name(https_frontend),
        value: token,
        http_only: true,
        secure: https_frontend,
        same_site: SameSite::Strict,
        max_age_secs: Some(max_age_secs),
    };
    if https_frontend {
        builder.build_host()
    } else {
        builder.build(url_prefix)
    }
}

/// `Set-Cookie` values that delete the session cookie from the browser: the
/// name this deployment sets, plus — behind https — the legacy name a
/// browser may still hold from before the upgrade. Deleting needs the same
/// name, path and (for `__Host-`) `Secure` as the cookie being replaced.
pub fn clear_session_cookies(https_frontend: bool, url_prefix: &str) -> Vec<String> {
    let legacy = CookieBuilder {
        name: SESSION_COOKIE,
        value: "",
        http_only: true,
        secure: https_frontend,
        same_site: SameSite::Strict,
        max_age_secs: Some(0),
    }
    .build(url_prefix);
    if !https_frontend {
        return vec![legacy];
    }
    let host = CookieBuilder {
        name: HOST_SESSION_COOKIE,
        value: "",
        http_only: true,
        secure: true,
        same_site: SameSite::Strict,
        max_age_secs: Some(0),
    }
    .build_host();
    vec![host, legacy]
}

/// Why a request yields no session cookie value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCookieError {
    /// The request names the session cookie more than once.
    Duplicate,
    /// A `Cookie` header field is not text, so whether it names the session
    /// cookie cannot be told.
    Unreadable,
}

/// Read the session cookie out of a `Cookie` header value.
///
/// `Ok(None)` = absent, `Ok(Some(value))` = present exactly once. A second
/// cookie of the same name is an error rather than "first one wins" (issue
/// #16 B1-05): two cookies of one name can only come from different paths
/// or — without the `__Host-` prefix — different subdomains of the
/// registrable domain, and picking one lets whoever planted the other
/// decide, or lock out, the identity.
///
/// For a whole request use [`session_cookie_from_headers`], which counts
/// across every `Cookie` field.
pub fn session_cookie_value<'a>(
    cookie_header: &'a str,
    name: &str,
) -> Result<Option<&'a str>, SessionCookieError> {
    let prefix = format!("{name}=");
    let mut found = None;
    for part in cookie_header.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix(prefix.as_str()) {
            if found.is_some() {
                return Err(SessionCookieError::Duplicate);
            }
            found = Some(value);
        }
    }
    Ok(found)
}

/// Read the session cookie out of a request: every `Cookie` field, counted
/// together.
///
/// A request may carry several `Cookie` fields — a client may split them
/// and nothing in HTTP/1.1 forbids it. Judging each field on its own would
/// miss a second cookie of the name sitting on the next field, or a
/// legitimate one that only arrives on the second. A field that is not
/// text is refused: it cannot be checked for the name.
pub fn session_cookie_from_headers<'a>(
    headers: &'a axum::http::HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, SessionCookieError> {
    let mut found = None;
    for field in headers.get_all(axum::http::header::COOKIE) {
        let field = field
            .to_str()
            .map_err(|_| SessionCookieError::Unreadable)?;
        if let Some(value) = session_cookie_value(field, name)? {
            if found.is_some() {
                return Err(SessionCookieError::Duplicate);
            }
            found = Some(value);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_root_when_prefix_empty() {
        let b = CookieBuilder {
            name: "x",
            value: "y",
            http_only: true,
            secure: true,
            same_site: SameSite::Lax,
            max_age_secs: Some(3600),
        };
        assert_eq!(
            b.build(""),
            "x=y; Path=/; SameSite=Lax; HttpOnly; Secure; Max-Age=3600"
        );
    }

    #[test]
    fn path_prefix_when_set() {
        let b = CookieBuilder {
            name: "jwt_token",
            value: "abc",
            http_only: true,
            secure: true,
            same_site: SameSite::Lax,
            max_age_secs: None,
        };
        assert_eq!(
            b.build("/omt-prod"),
            "jwt_token=abc; Path=/omt-prod/; SameSite=Lax; HttpOnly; Secure"
        );
    }

    #[test]
    fn session_cookie_omits_max_age() {
        let b = CookieBuilder {
            name: "oauth_state",
            value: "abc",
            http_only: true,
            secure: false,
            same_site: SameSite::Strict,
            max_age_secs: None,
        };
        let v = b.build("");
        assert!(!v.contains("Max-Age"), "no Max-Age when None: {}", v);
    }

    #[test]
    fn clear_cookie_has_max_age_zero() {
        let b = CookieBuilder {
            name: "jwt_token",
            value: "",
            http_only: true,
            secure: false,
            same_site: SameSite::Strict,
            max_age_secs: Some(0),
        };
        let v = b.build("/omt-prod");
        assert!(v.contains("Max-Age=0"), "{v}");
        assert!(v.contains("Path=/omt-prod/"), "{v}");
    }

    #[test]
    fn session_cookie_name_follows_https_frontend() {
        assert_eq!(session_cookie_name(false), "jwt_token");
        assert_eq!(session_cookie_name(true), "__Host-jwt_token");
    }

    #[test]
    fn session_cookie_is_host_prefixed_behind_https() {
        // Path=/ and Secure are what the __Host- prefix promises the
        // browser, so url_prefix no longer scopes the cookie.
        for prefix in ["", "/omt-prod"] {
            assert_eq!(
                session_cookie("abc", true, prefix, 3600),
                "__Host-jwt_token=abc; Path=/; SameSite=Strict; HttpOnly; Secure; Max-Age=3600",
                "prefix={prefix:?}"
            );
        }
    }

    #[test]
    fn session_cookie_keeps_legacy_name_on_plain_http() {
        // A browser drops __Host- cookies that are not Secure, so plain http
        // could never log in with one.
        assert_eq!(
            session_cookie("abc", false, "", 3600),
            "jwt_token=abc; Path=/; SameSite=Strict; HttpOnly; Max-Age=3600"
        );
        assert_eq!(
            session_cookie("abc", false, "/omt-prod", 3600),
            "jwt_token=abc; Path=/omt-prod/; SameSite=Strict; HttpOnly; Max-Age=3600"
        );
    }

    #[test]
    fn clearing_covers_every_name_the_browser_may_hold() {
        assert_eq!(
            clear_session_cookies(false, "/omt"),
            vec!["jwt_token=; Path=/omt/; SameSite=Strict; HttpOnly; Max-Age=0".to_string()]
        );
        assert_eq!(
            clear_session_cookies(true, "/omt"),
            vec![
                "__Host-jwt_token=; Path=/; SameSite=Strict; HttpOnly; Secure; Max-Age=0"
                    .to_string(),
                "jwt_token=; Path=/omt/; SameSite=Strict; HttpOnly; Secure; Max-Age=0"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn session_cookie_value_rejects_a_second_cookie_of_the_same_name() {
        assert_eq!(session_cookie_value("", SESSION_COOKIE), Ok(None));
        assert_eq!(
            session_cookie_value("a=1; jwt_token=x; b=2", SESSION_COOKIE),
            Ok(Some("x"))
        );
        // Each name matches only itself.
        assert_eq!(
            session_cookie_value("jwt_token=x", HOST_SESSION_COOKIE),
            Ok(None)
        );
        assert_eq!(
            session_cookie_value("__Host-jwt_token=x", SESSION_COOKIE),
            Ok(None)
        );
        for header in [
            "jwt_token=x; jwt_token=y",
            "jwt_token=x; a=1; jwt_token=y",
            "jwt_token=x;  jwt_token=",
            "__Host-jwt_token=x; __Host-jwt_token=y",
        ] {
            let name = if header.starts_with("__Host-") {
                HOST_SESSION_COOKIE
            } else {
                SESSION_COOKIE
            };
            assert_eq!(
                session_cookie_value(header, name),
                Err(SessionCookieError::Duplicate),
                "{header:?}"
            );
        }
    }

    #[test]
    fn session_cookie_is_counted_across_cookie_fields() {
        use axum::http::{HeaderValue, HeaderMap};

        let headers = |fields: &[&str]| {
            let mut headers = HeaderMap::new();
            for field in fields {
                headers.append("cookie", HeaderValue::from_str(field).expect("cookie field"));
            }
            headers
        };
        assert_eq!(
            session_cookie_from_headers(&headers(&[]), SESSION_COOKIE),
            Ok(None)
        );
        // The session cookie may sit on any field.
        assert_eq!(
            session_cookie_from_headers(
                &headers(&["theme=dark", "jwt_token=x; lang=zh", "a=1"]),
                SESSION_COOKIE
            ),
            Ok(Some("x"))
        );
        assert_eq!(
            session_cookie_from_headers(
                &headers(&["theme=dark", "lang=zh", "jwt_token=x"]),
                SESSION_COOKIE
            ),
            Ok(Some("x"))
        );
        // Twice the name, whichever fields it is spread over.
        for fields in [
            vec!["jwt_token=x", "jwt_token=y"],
            vec!["jwt_token=x; a=1", "theme=dark", "jwt_token=planted"],
        ] {
            assert_eq!(
                session_cookie_from_headers(&headers(&fields), SESSION_COOKIE),
                Err(SessionCookieError::Duplicate),
                "{fields:?}"
            );
        }
        // Each name matches only itself, on every field.
        assert_eq!(
            session_cookie_from_headers(
                &headers(&["jwt_token=legacy", "__Host-jwt_token=host"]),
                HOST_SESSION_COOKIE
            ),
            Ok(Some("host"))
        );
        // A field that is not text cannot be checked for the name.
        let mut odd = HeaderMap::new();
        odd.append("cookie", HeaderValue::from_static("theme=dark"));
        odd.append(
            "cookie",
            HeaderValue::from_bytes(b"lang=\xff").expect("opaque header value"),
        );
        assert_eq!(
            session_cookie_from_headers(&odd, SESSION_COOKIE),
            Err(SessionCookieError::Unreadable)
        );
    }
}

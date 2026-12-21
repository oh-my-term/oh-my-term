//! issue #16 B1-05: behind https the session cookie is `__Host-jwt_token`
//! (a sibling subdomain can no longer plant one), and a request that carries
//! the session cookie name twice is refused instead of "first one wins".

use crate::test_utils::{test_cookie, test_server, test_server_with_flags, TestServer, TestServerFlags};
use reqwest::StatusCode;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn set_cookies(resp: &reqwest::Response) -> Vec<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().expect("ascii set-cookie").to_string())
        .collect()
}

async fn status_of(server: &TestServer, cookie: &str) -> StatusCode {
    client()
        .get(format!("{}/auth/status", server.url()))
        .header("cookie", cookie)
        .send()
        .await
        .expect("status request")
        .status()
}

#[tokio::test]
async fn https_frontend_serves_the_session_as_a_host_cookie() {
    let server = test_server_with_flags(TestServerFlags {
        https_frontend: Some(true),
        ..Default::default()
    })
    .await;

    let resp = client()
        .get(format!("{}/auth/test?token=e2e-test", server.url()))
        .send()
        .await
        .expect("test auth request");
    assert_eq!(resp.status(), StatusCode::FOUND);
    let cookies = set_cookies(&resp);
    let session = cookies
        .iter()
        .find(|cookie| cookie.starts_with("__Host-jwt_token="))
        .unwrap_or_else(|| panic!("no __Host-jwt_token in {cookies:?}"));
    // No Domain, Path=/, Secure, HttpOnly: what the __Host- prefix promises
    // the browser.
    assert!(session.contains("; Path=/;"), "{session}");
    assert!(session.contains("; Secure"), "{session}");
    assert!(session.contains("; HttpOnly"), "{session}");
    assert!(session.contains("SameSite=Strict"), "{session}");
    assert!(session.contains("Max-Age="), "{session}");
    assert!(!session.contains("Domain="), "{session}");
    // The legacy name is never set behind https.
    assert!(
        cookies
            .iter()
            .all(|cookie| !cookie.starts_with("jwt_token=")),
        "{cookies:?}"
    );
    let token = session
        .strip_prefix("__Host-jwt_token=")
        .and_then(|rest| rest.split(';').next())
        .expect("token")
        .to_string();

    // Read under the new name only...
    assert_eq!(
        status_of(&server, &format!("__Host-jwt_token={token}")).await,
        StatusCode::OK
    );
    // ...never under the legacy one: that is the name a sibling subdomain
    // can plant.
    assert_eq!(
        status_of(&server, &format!("jwt_token={token}")).await,
        StatusCode::UNAUTHORIZED
    );
    // Twice the same name, whatever the order and whatever the value.
    for header in [
        format!("__Host-jwt_token=planted; __Host-jwt_token={token}"),
        format!("__Host-jwt_token={token}; __Host-jwt_token=planted"),
        format!("jwt_token=planted; jwt_token={token}"),
    ] {
        assert_eq!(
            status_of(&server, &header).await,
            StatusCode::UNAUTHORIZED,
            "{header}"
        );
    }

    // Logout clears the cookie under both names a browser may hold.
    let resp = client()
        .post(format!("{}/auth/logout", server.url()))
        .header("cookie", format!("__Host-jwt_token={token}"))
        .header("origin", server.url())
        .send()
        .await
        .expect("logout request");
    assert_eq!(resp.status(), StatusCode::OK);
    let cleared = set_cookies(&resp);
    assert!(
        cleared.iter().any(|cookie| {
            cookie.starts_with("__Host-jwt_token=;")
                && cookie.contains("Path=/;")
                && cookie.contains("Secure")
                && cookie.contains("Max-Age=0")
        }),
        "{cleared:?}"
    );
    assert!(
        cleared
            .iter()
            .any(|cookie| cookie.starts_with("jwt_token=;") && cookie.contains("Max-Age=0")),
        "{cleared:?}"
    );
}

#[tokio::test]
async fn duplicate_session_cookies_are_refused_on_plain_http() {
    let server = test_server().await;
    let session = test_cookie(&server).await;
    let token = session
        .strip_prefix("jwt_token=")
        .expect("a plain-http test server sets the legacy name");

    // One session cookie among cookies of other names: fine.
    assert_eq!(
        status_of(&server, &format!("theme=dark; {session}; lang=zh")).await,
        StatusCode::OK
    );
    // The real one first and a planted one second. "First one wins" signs
    // this request in; with the planted one first it locks the user out.
    // Neither is acceptable: refuse.
    for header in [
        format!("{session}; jwt_token=planted"),
        format!("jwt_token=planted; {session}"),
    ] {
        assert_eq!(
            status_of(&server, &header).await,
            StatusCode::UNAUTHORIZED,
            "{header}"
        );
    }
    // A plain-http deployment does not read the https name.
    assert_eq!(
        status_of(&server, &format!("__Host-jwt_token={token}")).await,
        StatusCode::UNAUTHORIZED
    );
}

/// `fields` travel as that many `Cookie` header fields of one request.
async fn status_of_fields(server: &TestServer, fields: &[&str]) -> StatusCode {
    let mut req = client().get(format!("{}/auth/status", server.url()));
    for field in fields {
        req = req.header("cookie", *field);
    }
    req.send().await.expect("status request").status()
}

#[tokio::test]
async fn session_cookie_is_counted_across_cookie_fields() {
    // issue #16 B1-05 (codex p3): the "exactly once" rule looks at the whole
    // request. Reading one `Cookie` field let a second cookie of the name
    // hide on the next field, and lost a session that only arrived there.
    let server = test_server().await;
    let session = test_cookie(&server).await;

    // The session cookie arriving on a later field is still the session.
    assert_eq!(
        status_of_fields(&server, &["theme=dark", &session]).await,
        StatusCode::OK
    );
    assert_eq!(
        status_of_fields(&server, &["theme=dark", "lang=zh", &session]).await,
        StatusCode::OK
    );
    // A second cookie of the name on another field: refused, in either order.
    for fields in [
        vec![session.as_str(), "jwt_token=planted"],
        vec!["jwt_token=planted", session.as_str()],
    ] {
        assert_eq!(
            status_of_fields(&server, &fields).await,
            StatusCode::UNAUTHORIZED,
            "{fields:?}"
        );
    }
    // The https name is not this deployment's, on any field.
    let token = session.strip_prefix("jwt_token=").expect("legacy name");
    assert_eq!(
        status_of_fields(&server, &["theme=dark", &format!("__Host-jwt_token={token}")]).await,
        StatusCode::UNAUTHORIZED
    );
}

//! Cookie writes must carry a trusted Origin, including body-less logout.

use crate::test_utils::{TestServer, test_cookie, test_server};
use reqwest::{RequestBuilder, Response, StatusCode};
use tokio::sync::mpsc::error::TryRecvError;

const FOREIGN: &str = "https://evil.example";
const MIRROR: &str = "https://mirror.example.com";

fn put_pref(server: &TestServer) -> RequestBuilder {
    server
        .no_redirect_client()
        .put(format!(
            "{}/api/v1/user/prefs/origin-gate-probe",
            server.url()
        ))
        .json(&serde_json::json!({ "value": "x" }))
}

async fn send(mut request: RequestBuilder, origin: Option<&str>) -> Response {
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request.send().await.expect("request")
}

#[tokio::test]
async fn cookie_authenticated_write_needs_an_allowed_origin() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    let put = || put_pref(&server).header("cookie", &cookie);
    for origin in [None, Some(FOREIGN), Some("null"), Some(""), Some(MIRROR)] {
        assert_eq!(
            send(put(), origin).await.status(),
            StatusCode::FORBIDDEN,
            "{origin:?}"
        );
    }

    server
        .state
        .store
        .set_config("oauth_allowed_origins", MIRROR)
        .await
        .unwrap();
    assert_eq!(send(put(), Some(MIRROR)).await.status(), StatusCode::FORBIDDEN);
    for origin in [
        server.url().as_str(),
        "tauri://localhost",
        "http://omt-web.localhost",
    ] {
        assert_eq!(
            send(put(), Some(origin)).await.status(),
            StatusCode::OK,
            "{origin}"
        );
    }
    server
        .state
        .store
        .set_config("oauth_allowed_origins", "")
        .await
        .unwrap();
    assert_eq!(
        send(put(), Some(MIRROR)).await.status(),
        StatusCode::FORBIDDEN
    );

    let jwt = cookie.strip_prefix("jwt_token=").unwrap();
    for origin in [None, Some(FOREIGN)] {
        assert_eq!(
            send(put_pref(&server).bearer_auth(jwt), origin)
                .await
                .status(),
            StatusCode::OK
        );
    }
    let read = server
        .no_redirect_client()
        .get(format!("{}/api/v1/user/prefs", server.url()))
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "value": "x" }));
    assert_eq!(send(read, Some(FOREIGN)).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn origin_gate_sees_the_session_cookie_on_any_cookie_field() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    let split = || {
        put_pref(&server)
            .header("cookie", "theme=dark")
            .header("cookie", &cookie)
    };
    for origin in [None, Some(FOREIGN)] {
        assert_eq!(send(split(), origin).await.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        send(split(), Some(&server.url())).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn logout_with_the_session_cookie_needs_an_allowed_origin() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    let (_conn, mut rx) = server
        .state
        .hub
        .register_browser_as_user("sess-gate", "test-admin");
    let post = |cookie: &str| {
        server
            .no_redirect_client()
            .post(format!("{}/auth/logout", server.url()))
            .header("cookie", cookie)
    };

    for (credential, origin) in [
        (cookie.as_str(), None),
        (cookie.as_str(), Some(FOREIGN)),
        ("jwt_token=not-a-real-jwt", None),
    ] {
        let response = send(post(credential), origin).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!response.headers().contains_key(reqwest::header::SET_COOKIE));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }
    let response = send(post(&cookie), Some(&server.url())).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(reqwest::header::SET_COOKIE));
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
}

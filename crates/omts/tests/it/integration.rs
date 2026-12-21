use crate::helpers::*;
use reqwest::Method;
use serde_json::{json, Value};

struct Admin {
    server: TestServer,
    cookie: String,
}

impl Admin {
    async fn login() -> Self {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;
        Self { server, cookie }
    }

    async fn get(&self, path: &str) -> Value {
        let resp = api_get(&self.server, path, &self.cookie).await;
        assert_eq!(resp.status(), 200, "GET {path}");
        resp.json().await.unwrap()
    }

    async fn put(&self, path: &str, body: Value, expected: u16) {
        let resp = api_request(&self.server, Method::PUT, path, &self.cookie, Some(&body)).await;
        assert_eq!(resp.status(), expected, "PUT {path} {body}");
    }

    async fn user(&self) -> Value {
        let users = self.get("/api/v1/admin/users").await;
        let admin = users
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["username"] == "admin")
            .expect("admin in user list");
        assert_eq!(admin["id"], ADMIN_USER_ID);
        admin.clone()
    }
}

#[tokio::test]
async fn test_auth_status_requires_a_valid_session() {
    let server = test_server().await;
    assert_eq!(api_get(&server, "/auth/status", "").await.status(), 401);
    let wrong_token = api_get(&server, "/auth/test?token=wrong-token", "").await;
    assert_eq!(wrong_token.status(), 403);
    assert!(session_cookie(&wrong_token).is_none());

    let cookie = test_cookie(&server).await;
    let resp = api_get(&server, "/auth/status", &cookie).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["username"], "admin");
}

async fn password_login(server: &TestServer, username: &str, password: &str) -> reqwest::Response {
    api_request(
        server,
        Method::POST,
        "/auth/login",
        "",
        Some(&json!({ "username": username, "password": password })),
    )
    .await
}

#[tokio::test]
async fn only_correct_password_grants_a_session() {
    let server = test_server().await;
    let rejected = password_login(&server, "admin", "wrong-password").await;
    assert_eq!(rejected.status(), 401);
    assert!(session_cookie(&rejected).is_none());

    let accepted = password_login(&server, "admin", "admin").await;
    assert_eq!(accepted.status(), 200);
    let cookie = session_cookie(&accepted).expect("admin session");
    assert_eq!(
        api_get(&server, "/auth/status", &cookie).await.status(),
        200
    );
}

async fn create_pending_device(server: &TestServer, cookie: &str, name: &str) -> String {
    let resp = api_request(
        server,
        Method::POST,
        "/api/v1/devices/create",
        cookie,
        Some(&json!({"name": name})),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let device: Value = resp.json().await.unwrap();
    assert!(!device["registration_token"].as_str().unwrap().is_empty());
    let id = device["device_id"].as_str().unwrap();
    assert!(!id.is_empty());
    id.into()
}

#[tokio::test]
async fn test_device_list_after_create() {
    let admin = Admin::login().await;
    let path = "/api/v1/devices";
    assert_eq!(admin.get(path).await["devices"], json!([]));

    let id = create_pending_device(&admin.server, &admin.cookie, "my-device").await;
    let body = admin.get(path).await;
    let devices = body["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["id"], id);
    assert_eq!(devices[0]["name"], "my-device");
}

#[tokio::test]
async fn test_admin_device_list_is_scoped_to_own_devices() {
    let admin = Admin::login().await;
    let server = &admin.server;
    let admin_device_id = create_pending_device(server, &admin.cookie, "admin-device").await;
    let create_user = api_request(
        server,
        Method::POST,
        "/api/v1/admin/users",
        &admin.cookie,
        Some(&json!({
            "username": "other-user",
            "display_name": "Other User",
            "password": "other-password",
            "role": "user"
        })),
    )
    .await;
    assert_eq!(create_user.status(), 200);
    let login = password_login(server, "other-user", "other-password").await;
    assert_eq!(login.status(), 200);
    let other_cookie = session_cookie(&login).expect("other user's session");
    create_pending_device(server, &other_cookie, "other-device").await;

    let body = admin.get("/api/v1/devices").await;
    let devices = body["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "admin device list is user-scoped");
    assert_eq!(devices[0]["id"], admin_device_id);
    assert_eq!(devices[0]["name"], "admin-device");
}

#[tokio::test]
async fn new_account_has_no_terminal_sessions_or_clients() {
    let admin = Admin::login().await;
    for path in ["/api/v1/terminal/sessions", "/api/v1/terminal/clients"] {
        assert_eq!(admin.get(path).await, json!([]), "{path}");
    }
}

#[tokio::test]
async fn test_user_profile() {
    let profile = Admin::login().await.get("/api/v1/user/profile").await;
    assert_eq!(profile["username"], "admin");
    assert_eq!(profile["role"], "admin");
}

#[tokio::test]
async fn test_admin_user_file_relay_roundtrip() {
    let admin = Admin::login().await;
    assert_eq!(
        admin.user().await.get("file_relay_policy"),
        Some(&Value::Null)
    );
    let path = format!("/api/v1/admin/users/{ADMIN_USER_ID}/file-transfer");
    admin
        .put(&path, json!({"policy": "custom", "bps": 262144}), 200)
        .await;
    let me = admin.user().await;
    assert_eq!(me["file_relay_policy"], "custom");
    assert_eq!(me["file_relay_bps"], 262144);

    for body in [
        json!({"policy": "custom"}),
        json!({"policy": "custom", "bps": 0}),
        json!({"policy": "bogus"}),
    ] {
        admin.put(&path, body, 400).await;
    }
    assert_eq!(admin.user().await["file_relay_bps"], 262144);
    admin.put(&path, json!({"policy": "deny"}), 200).await;
    assert_eq!(admin.user().await["file_relay_policy"], "deny");
    admin
        .put(
            "/api/v1/admin/users/no-such-user/file-transfer",
            json!({"policy": "deny"}),
            404,
        )
        .await;
}

#[tokio::test]
async fn test_admin_user_p2p_relay_roundtrip() {
    let admin = Admin::login().await;
    assert_eq!(admin.user().await["p2p_relay_deny"], false);
    let path = format!("/api/v1/admin/users/{ADMIN_USER_ID}/p2p-relay");
    for enabled in [false, true] {
        admin.put(&path, json!({"enabled": enabled}), 200).await;
        assert_eq!(admin.user().await["p2p_relay_deny"], !enabled);
    }
    admin
        .put(
            "/api/v1/admin/users/no-such-user/p2p-relay",
            json!({"enabled": false}),
            404,
        )
        .await;
    admin.put(&path, json!({}), 422).await;
}

#[tokio::test]
async fn test_admin_settings_file_transfer_relay_bps() {
    let admin = Admin::login().await;
    let path = "/api/v1/admin/settings";
    assert!(admin.get(path).await.get("open_registration").is_some());
    for (limit, expected) in [(524288, 200), (2_000_000_000_001_u64, 400)] {
        admin
            .put(path, json!({"file_transfer_relay_bps": limit}), expected)
            .await;
        assert_eq!(admin.get(path).await["file_transfer_relay_bps"], 524288);
    }
}

#[tokio::test]
async fn test_version_endpoint() {
    let server = test_server().await;
    let resp = api_get(&server, "/api/v1/version", "").await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    for key in ["protocol_version", "client_version", "project_version"] {
        assert!(body.get(key).is_some(), "missing {key}");
    }
}

#[tokio::test]
async fn test_diagnostics_endpoint() {
    let body = Admin::login().await.get("/api/v1/diagnostics").await;
    for key in ["server", "devices", "sessions"] {
        assert!(body.get(key).is_some(), "missing {key}");
    }
}

#[tokio::test]
async fn ripped_code_serving_routes_all_404() {
    let server = test_server().await;
    for path in [
        "/dl/omtc-linux-amd64",
        "/terminal",
        "/admin",
        "/settings/trusted-devices",
        "/install.sh",
        "/i/sh",
        "/install.ps1",
        "/i/ps1",
        "/i/v3/sh",
    ] {
        let resp = api_get(&server, path, "").await;
        assert_eq!(resp.status(), 404, "nginx owns {path}");
    }
}

mod url_prefix {
    use crate::helpers::*;
    use reqwest::cookie::{CookieStore, Jar};
    use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
    use std::sync::Arc;

    #[tokio::test]
    async fn reg_code_includes_public_base_url_and_token() {
        for (url, prefix, base) in [
            (
                "https://app.example.com",
                "/omt-prod",
                "https://app.example.com/omt-prod",
            ),
            ("https://x.example", "", "https://x.example"),
            ("https://x.example/", "", "https://x.example/"),
        ] {
            let server = test_server_with_opts(TestServerOpts {
                url_prefix: Some(prefix.into()),
                server_url: Some(url.into()),
            })
            .await;
            let cookie = test_cookie(&server).await;
            let resp = api_request(
                &server,
                reqwest::Method::POST,
                "/api/v1/devices/reg-token",
                &cookie,
                None,
            )
            .await;
            assert_eq!(resp.status(), 200);
            let body: serde_json::Value = resp.json().await.unwrap();
            let token = body["reg_token"].as_str().unwrap();
            assert!(!token.is_empty());
            assert_eq!(body["reg_code"], format!("{base}/{token}"));
        }
    }

    #[tokio::test]
    async fn malformed_prefix_prevents_startup() {
        for (prefix, message) in [
            ("omt-prod", "url_prefix must start with '/'"),
            ("/omt-prod/", "url_prefix must not end with '/'"),
        ] {
            let error = try_test_server_with_opts(TestServerOpts {
                url_prefix: Some(prefix.into()),
                ..Default::default()
            })
            .await
            .err()
            .expect("invalid prefix accepted");
            assert!(error.contains(message), "{error}");
        }
    }

    #[tokio::test]
    async fn login_redirect_and_cookie_scope_match_public_root() {
        for (prefix, root) in [("/omt-prod", "/omt-prod/"), ("", "/")] {
            let server = test_server_with_opts(TestServerOpts {
                url_prefix: Some(prefix.into()),
                ..Default::default()
            })
            .await;
            let jar = Arc::new(Jar::default());
            let client = reqwest::Client::builder()
                .cookie_provider(jar.clone())
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .unwrap();
            let login = client
                .get(format!(
                    "{}/auth/test?token={}",
                    server.url(),
                    crate::spawn_env::TEST_TOKEN
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(login.status(), 302);
            assert_eq!(login.headers()[LOCATION], root);
            assert!(login.headers().contains_key(SET_COOKIE));
            for cookie in login.headers().get_all(SET_COOKIE) {
                let path = cookie
                    .to_str()
                    .unwrap()
                    .split(';')
                    .find_map(|part| part.trim().strip_prefix("Path="));
                assert_eq!(path, Some(root));
            }

            let backend = format!("{}/auth/status", server.url());
            if !prefix.is_empty() {
                assert!(jar.cookies(&backend.parse().unwrap()).is_none());
                let wrong_path = client.get(&backend).send().await.unwrap();
                assert_eq!(wrong_path.status(), 401);
            }

            // nginx strips the public prefix after the browser selects cookies.
            let public = format!("{}{root}auth/status", server.url())
                .parse()
                .unwrap();
            let cookie = jar.cookies(&public).expect("missing session cookie");
            if !prefix.is_empty() {
                let direct = client.get(public).send().await.unwrap();
                assert_eq!(direct.status(), 404, "omts routes have no nginx prefix");
            }
            assert!(cookie.to_str().unwrap().contains("jwt_token="));
            let status = server
                .client
                .get(backend)
                .header(COOKIE, cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(status.status(), 200);
            let body: serde_json::Value = status.json().await.unwrap();
            assert_eq!(body["username"], "admin");
        }
    }
}

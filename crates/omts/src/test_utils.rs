//! Shared test utilities for omts integration tests.
//!
//! Provides `test_server()` to spin up a real axum server on a random port
//! backed by a per-test MySQL database (see `omts_storage::test_support`),
//! and helper functions for making authenticated HTTP requests against it.

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

static ADMIN_PASSWORD_HASH: LazyLock<String> =
    LazyLock::new(|| auth::hash_password("admin").expect("hash_password"));
static TEST_USER_PASSWORD_HASH: LazyLock<String> =
    LazyLock::new(|| auth::hash_password("test-password").expect("hash_password"));

use crate::auth;
use crate::feishu::FeishuConfig;
use crate::jwt::JwtConfig;
use crate::log_ring_buffer::LogRingBuffer;
use crate::login_tickets::LoginTicketStore;
use crate::notify::Notifier;
use crate::oauth_link_state::OAuthLinkStateStore;
use crate::ratelimit::RateLimiter;
use crate::remote_debug::RemoteDebugHub;
use crate::server::{create_router, AppState, ServerConfig};
use crate::ws_relay::RelayHub;

/// A running test server with its per-test MySQL database and state.
pub struct TestServer {
    pub addr: SocketAddr,
    pub db: omts_storage::test_support::TestDb,
    pub state: Arc<AppState>,
    http: OnceLock<reqwest::Client>,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

impl TestServer {
    pub fn no_redirect_client(&self) -> &reqwest::Client {
        self.http.get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap()
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

#[derive(Default)]
pub struct TestServerFlags {
    pub ip_login_limit_allow: Option<i32>,
    pub ip_login_attempt_limit_allow: Option<i32>,
    pub bootstrap_token_limit_allow: Option<i32>,
    pub auth_fail_limit_allow: Option<i32>,
    pub auth_garbage_limit_allow: Option<i32>,
    pub login_budget_capacity: Option<i32>,
    pub legacy_web_ui: Option<bool>,
    pub crypto_secret: Option<String>,
    pub trust_proxy: Option<bool>,
    pub oauth_poll_net_pin: Option<crate::handler_oauth_json::PollNetPin>,
    pub oauth_allow_legacy_system_browser: Option<bool>,
    pub fail_link_ticket_writes: bool,
    pub fail_init_writes: bool,
    pub metrics_allow_cidrs: Option<Vec<String>>,
    pub server_url: Option<String>,
    pub https_frontend: Option<bool>,
}

pub async fn test_server() -> TestServer {
    test_server_with_flags(TestServerFlags::default()).await
}

pub async fn test_server_with_crypto(secret: &str) -> TestServer {
    test_server_with_flags(TestServerFlags {
        crypto_secret: Some(secret.to_owned()),
        ..Default::default()
    })
    .await
}

pub async fn test_server_with_ip_login_limit(allow: i32) -> TestServer {
    test_server_with_flags(TestServerFlags {
        ip_login_limit_allow: Some(allow),
        ..Default::default()
    })
    .await
}

pub async fn test_server_with_flags(flags: TestServerFlags) -> TestServer {
    let (store, db) = omts_storage::test_support::test_store().await;
    let store = Arc::new(store);

    // Create an admin user so auth works (reuse cached Argon2 hash across tests)
    let password_hash = ADMIN_PASSWORD_HASH.clone();
    let now = chrono::Utc::now();
    let admin = omt_common::models::User {
        display_name: "Test Admin".to_string(),
        password_hash,
        role: "admin".to_string(),
        ..omts_storage::test_support::user("test-admin", "admin", now)
    };
    store.create_user(&admin).await.expect("create admin user");

    let legacy_web_ui = flags.legacy_web_ui.unwrap_or(true);
    let crypto = flags
        .crypto_secret
        .map(|s| omt_common::crypto::CryptoService::for_tests(&s));
    let metrics_allow_cidrs = flags
        .metrics_allow_cidrs
        .unwrap_or_default()
        .into_iter()
        .map(|cidr| {
            cidr.parse::<ipnet::IpNet>()
                .expect("test metrics CIDR must parse")
        })
        .collect::<Vec<_>>();

    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        tls: false,
        tls_cert: None,
        tls_key: None,
        server_url: String::new(), // filled after bind
        url_prefix: String::new(),
        // The test transport is plain HTTP; this only selects the cookie
        // shape of an https-fronted deployment.
        https_frontend: flags.https_frontend.unwrap_or(false),
        test_token: "e2e-test".to_string(),
        legacy_web_ui,
        ws_max_frame_size: 1024 * 1024,
        ws_max_message_size: 4 * 1024 * 1024,
        inactivity: crate::inactivity::InactivityConfig {
            enabled: false,
            disable_days: 180,
            delete_days: 90,
            sweep_interval_secs: 3600,
        },
    };

    let hub = RelayHub::new_arc();

    // Use a long window for drained test buckets so scheduler delays cannot refill them.
    let limiter = |name, allowance, window| match allowance {
        Some(n) => RateLimiter::new(name, n, Duration::from_secs(window)),
        None => RateLimiter::new("test", 1000, Duration::from_secs(60)),
    };
    let oauth_state = |kind, seconds| {
        Arc::new(OAuthLinkStateStore::new(
            store.as_ref().clone(),
            kind,
            Duration::from_secs(seconds),
        ))
    };
    let write_kind = |kind, fail| {
        if fail {
            "intentionally-too-long-for-kind-varchar-32"
        } else {
            kind
        }
    };

    // Multi-node: register as node 1 so ownership/heartbeat paths see a
    // live nodes row (single-node shape — the default deployment).
    let boot_epoch = store
        .register_node(1, "test", "127.0.0.1:0", omt_common::version::PROJECT)
        .await
        .expect("register test node");

    let mut state = Arc::new(AppState {
        store: store.clone(),
        config,
        notifier: Notifier::new(""),
        write_limit: RateLimiter::new("write", 1000, Duration::from_secs(60)),
        read_limit: RateLimiter::new("read", 1000, Duration::from_secs(60)),
        device_ws_limit: RateLimiter::new("device-ws", 1000, Duration::from_secs(60)),
        login_budget: crate::server::LoginBudgetConfig {
            capacity: flags.login_budget_capacity.unwrap_or(1000),
            window: Duration::from_secs(900),
        },
        ip_login_limit: limiter("ip-login", flags.ip_login_limit_allow, 900),
        ip_login_attempt_limit: limiter(
            "ip-login-attempt",
            flags.ip_login_attempt_limit_allow,
            900,
        ),
        password_budget: std::sync::Arc::new(tokio::sync::Semaphore::const_new(
            crate::auth::PASSWORD_WORK_CONCURRENCY,
        )),
        oauth_public_limit: RateLimiter::new("oauth-public", 1000, Duration::from_secs(60)),
        oauth_poll_limit: RateLimiter::new("oauth-poll", 1000, Duration::from_secs(60)),
        bootstrap_token_limit: limiter("login", flags.bootstrap_token_limit_allow, 900),
        auth_garbage_limit: limiter("auth-garbage", flags.auth_garbage_limit_allow, 900),
        auth_reject_cache: crate::auth_reject_cache::AuthRejectCache::new(),
        jwt_user_lookups: std::sync::atomic::AtomicU64::new(0),
        auth_fail_limit: limiter("auth-fail", flags.auth_fail_limit_allow, 60),
        hub,
        derp_hub: crate::derp_server::DerpHub::disabled(),
        feishu: FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            redirect_uri: String::new(),
            allowed_user: String::new(),
            base_url: None,
        },
        jwt: JwtConfig {
            secret: b"test-jwt-secret-for-integration-tests".to_vec(),
            ttl: Duration::from_secs(3600),
        },
        crypto,
        start_time: Instant::now(),
        recent_logs: LogRingBuffer::new(100),
        remote_debug: Arc::new(RemoteDebugHub::new(Duration::from_secs(600))),
        e2e_lease: Arc::new(crate::e2e_lease::E2eLeaseStore::new(
            store.as_ref().clone(),
            Duration::from_secs(1800),
        )),
        login_tickets: Arc::new(LoginTicketStore::new(
            store.as_ref().clone(),
            Duration::from_secs(300),
        )),
        oauth_link_state: oauth_state("link", 600),
        oauth_init_state_store: oauth_state(write_kind("init", flags.fail_init_writes), 300),
        oauth_native_app_state: oauth_state("native-app", 300),
        oauth_poll_grant: oauth_state("oauth-poll-jwt", 120),
        oauth_link_ticket_state: oauth_state(
            write_kind("link_ticket", flags.fail_link_ticket_writes),
            600,
        ),
        oauth_reauth_grant_set_password: oauth_state("reauth-grant-set-password", 600),
        oauth_reauth_grant_account_delete: oauth_state("reauth-grant-account-delete", 600),
        account_confirm_budget: crate::handler_account::ConfirmationBudget::new(),
        trust_proxy: flags.trust_proxy.unwrap_or(false),
        oauth_poll_net_pin: flags
            .oauth_poll_net_pin
            .unwrap_or(crate::handler_oauth_json::PollNetPin::Enforce),
        oauth_allow_legacy_system_browser: flags.oauth_allow_legacy_system_browser.unwrap_or(true),
        metrics_allow_cidrs,
        node_id: 1,
        boot_epoch,
        draining: std::sync::atomic::AtomicBool::new(false),
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("failed to bind");
    let addr = listener.local_addr().expect("local_addr");

    // Mirror the production wiring (main.rs): once the real port is known,
    // server_url becomes the externally-visible base so `base_url()` emits
    // absolute URLs (e.g. the resync path re-deriving the server's own
    // OAuth callback) exactly like a deployed instance. Must happen before
    // create_router shares the Arc.
    Arc::get_mut(&mut state)
        .expect("state not shared yet")
        .config
        .server_url = flags
            .server_url
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", addr.port()));

    let app = create_router(state.clone());

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        })
        .await
        .expect("server error");
    });

    TestServer {
        addr,
        db,
        state,
        http: OnceLock::new(),
        _shutdown: shutdown_tx,
    }
}

/// Obtain a JWT cookie string by hitting the `/auth/test` endpoint.
///
/// Returns the raw `jwt_token=<token>` cookie value suitable for passing
/// in a `Cookie` header.
pub async fn test_cookie(server: &TestServer) -> String {
    let client = server.no_redirect_client();

    let resp = client
        .get(format!("{}/auth/test?token=e2e-test", server.url()))
        .send()
        .await
        .expect("test auth request failed");

    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FOUND,
        "expected 302 from /auth/test"
    );

    resp.headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|value| {
            let cookie = value.to_str().ok()?.split(';').next()?;
            cookie.starts_with("jwt_token=").then(|| cookie.to_owned())
        })
        .expect("jwt_token cookie not found in /auth/test response")
}

/// Create a user in the test database and issue a JWT cookie for it.
pub async fn create_user_and_cookie(
    server: &TestServer,
    user_id: &str,
    username: &str,
    role: &str,
) -> String {
    let password_hash = TEST_USER_PASSWORD_HASH.clone();
    let now = chrono::Utc::now();
    server
        .state
        .store
        .create_user(&omt_common::models::User {
            password_hash,
            role: role.to_string(),
            ..omts_storage::test_support::user(user_id, username, now)
        })
        .await
        .expect("create test user");

    let jwt = server
        .state
        .jwt
        .issue(user_id, username, role, 0)
        .expect("issue jwt");
    format!("jwt_token={jwt}")
}

/// An origin to send along with a session cookie on a write (issue #16
/// B1-04). The gate admits any loopback origin, so one constant serves
/// every test server; `api_request` sends the server's own URL instead.
pub const LOOPBACK_ORIGIN: &str = "http://127.0.0.1";

pub async fn api_get(server: &TestServer, path: &str, cookie: &str) -> reqwest::Response {
    api_request(server, reqwest::Method::GET, path, cookie, None).await
}

/// Send an authenticated HTTP request with an optional JSON body.
pub async fn api_request(
    server: &TestServer,
    method: reqwest::Method,
    path: &str,
    cookie: &str,
    body: Option<&serde_json::Value>,
) -> reqwest::Response {
    let client = server.no_redirect_client();

    let url = format!("{}{}", server.url(), path);
    let mut req = client.request(method, &url).header("cookie", cookie);
    // issue #16 B1-04: a write authenticated by the session cookie must
    // carry an Origin. Tests speak as the same-origin page would.
    if !cookie.is_empty() {
        req = req.header("origin", server.url());
    }

    if let Some(json) = body {
        req = req.json(json);
    }

    req.send().await.expect("request failed")
}

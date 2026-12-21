use crate::spawn_env::{self, TEST_TOKEN};
use omts_storage::{
    test_support::{test_store, TestDb},
    Store,
};
use std::io::{Read, Seek};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const ADMIN_USER_ID: &str = "test-admin";

pub struct TestServer {
    addr: SocketAddr,
    child: Child,
    pub client: reqwest::Client,
    pub store: Store,
    _db: TestDb,
}

impl TestServer {
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn seed_device(&self, user_id: &str, id: &str) {
        let now = chrono::Utc::now();
        let device = omt_common::models::Device {
            name: "dev".into(),
            device_token_hash: format!("hash-{id}"),
            registered_ip: "127.0.0.1".into(),
            client_version: "test".into(),
            ..omts_storage::test_support::device(id, user_id, now)
        };
        self.store
            .create_device(&device)
            .await
            .expect("create device");
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub struct TestServerOpts {
    pub url_prefix: Option<String>,
    pub server_url: Option<String>,
}

pub async fn test_server() -> TestServer {
    test_server_with_opts(TestServerOpts::default()).await
}

pub async fn test_server_with_opts(opts: TestServerOpts) -> TestServer {
    try_test_server_with_opts(opts)
        .await
        .unwrap_or_else(|e| panic!("server did not start: {e}"))
}

pub async fn try_test_server_with_opts(opts: TestServerOpts) -> Result<TestServer, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_omts"));
    spawn_env::scrub_deploy_env(&mut cmd);
    cmd.env("OMT_ENV_ROLE", "testing");
    if let Some(prefix) = opts.url_prefix {
        cmd.arg("--url-prefix").arg(prefix);
    }
    if let Some(url) = opts.server_url {
        cmd.arg("--server-url").arg(url);
    }
    start_server(cmd).await
}

pub fn test_user(
    id: &str,
    username: &str,
    display_name: &str,
    role: &str,
) -> omt_common::models::User {
    let now = chrono::Utc::now();
    omt_common::models::User {
        display_name: display_name.into(),
        password_hash: spawn_env::cached_admin_password_hash(),
        role: role.into(),
        ..omts_storage::test_support::user(id, username, now)
    }
}

pub async fn start_server(mut cmd: Command) -> Result<TestServer, String> {
    let (store, db) = test_store().await;
    store
        .create_user(&test_user(ADMIN_USER_ID, "admin", "Test Admin", "admin"))
        .await
        .unwrap();
    let addr = spawn_env::allocate_test_addr();
    let mut stderr = tempfile::tempfile().expect("capture server stderr");
    let child = cmd
        .env("OMT_DB_URL", db.dsn())
        .arg("--listen")
        .arg(addr.to_string())
        .args(["--test-token", TEST_TOKEN, "--enable-test-auth"])
        .stdout(Stdio::null())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .expect("start omts");
    let mut server = TestServer {
        addr,
        child,
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap(),
        store,
        _db: db,
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = server.child.try_wait().expect("poll omts exit") {
            let mut error = String::new();
            stderr.rewind().unwrap();
            stderr.read_to_string(&mut error).unwrap();
            return Err(format!("{status}: {error}"));
        }
        if spawn_env::is_http_ready(addr) {
            return Ok(server);
        }
        if Instant::now() >= deadline {
            return Err("server did not start within 15 seconds".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn test_cookie(server: &TestServer) -> String {
    let resp = server
        .client
        .get(format!("{}/auth/test?token={TEST_TOKEN}", server.url()))
        .send()
        .await
        .expect("GET /auth/test");
    assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
    session_cookie(&resp).expect("missing JWT cookie")
}

pub fn session_cookie(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|header| {
            let cookie = header.to_str().ok()?.split(';').next()?;
            let (name, _) = cookie.split_once('=')?;
            matches!(name, "__Host-jwt_token" | "jwt_token").then(|| cookie.to_string())
        })
}

pub async fn api_get(server: &TestServer, path: &str, cookie: &str) -> reqwest::Response {
    api_request(server, reqwest::Method::GET, path, cookie, None).await
}

pub async fn api_request(
    server: &TestServer,
    method: reqwest::Method,
    path: &str,
    cookie: &str,
    body: Option<&serde_json::Value>,
) -> reqwest::Response {
    let mut req = server
        .client
        .request(method, format!("{}{path}", server.url()));
    if !cookie.is_empty() {
        req = req.header("cookie", cookie).header("origin", server.url());
    }
    if let Some(json) = body {
        req = req.json(json);
    }
    req.send().await.expect("request failed")
}

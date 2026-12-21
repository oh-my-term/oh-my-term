use crate::helpers::*;
use reqwest::Method;
use std::time::{Duration, Instant};

async fn seed_session(
    store: &omts_storage::Store,
    owner: &str,
    session_id: &str,
    device_id: &str,
    status: &str,
) {
    let now = chrono::Utc::now();
    let ts = omt_common::models::TerminalSession {
        name: "legacy-name".to_string(),
        args: String::new(),
        cwd: "/".to_string(),
        env: String::new(),
        pid: 1234,
        status: status.to_string(),
        ..omts_storage::test_support::session(session_id, owner, device_id, now)
    };
    store
        .create_terminal_session(&ts)
        .await
        .expect("create session");
}

async fn seed_signed_session_name(
    store: &omts_storage::Store,
    session_id: &str,
    value: &str,
    rev: u64,
) {
    store
        .signed_meta_upsert_if_newer(&omts_storage::signed_meta::SignedMetaRow {
            scope: "session".into(),
            scope_id: session_id.into(),
            field: "name".into(),
            value: value.as_bytes().to_vec(),
            rev,
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:test-session".into(),
            sig: vec![7u8; 64],
        })
        .await
        .expect("seed signed session name");
}

async fn post_rename(
    server: &TestServer,
    cookie: &str,
    session_id: &str,
    body: serde_json::Value,
) -> reqwest::Response {
    api_request(
        server,
        Method::POST,
        &format!("/api/v1/terminal/sessions/{session_id}/rename"),
        cookie,
        Some(&body),
    )
    .await
}

async fn patch_session(
    server: &TestServer,
    cookie: &str,
    session_id: &str,
    body: serde_json::Value,
) -> reqwest::Response {
    api_request(
        server,
        Method::PATCH,
        &format!("/api/v1/terminal/sessions/{session_id}"),
        cookie,
        Some(&body),
    )
    .await
}

async fn get_sessions(server: &TestServer, cookie: &str) -> reqwest::Response {
    api_get(server, "/api/v1/terminal/sessions", cookie).await
}

#[tokio::test]
async fn rename_returns_400_on_empty_name() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    server.seed_device(ADMIN_USER_ID, "dev-empty").await;
    seed_session(
        &server.store,
        ADMIN_USER_ID,
        "sess-empty",
        "dev-empty",
        "running",
    )
    .await;

    let resp = post_rename(
        &server,
        &cookie,
        "sess-empty",
        serde_json::json!({"name": ""}),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 400);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or("")
            .contains("name is required"),
        "unexpected error body: {body:?}"
    );

    let resp_ws = post_rename(
        &server,
        &cookie,
        "sess-empty",
        serde_json::json!({"name": "   "}),
    )
    .await;
    assert_eq!(resp_ws.status().as_u16(), 400);

    let resp_missing = post_rename(&server, &cookie, "sess-empty", serde_json::json!({})).await;
    assert_eq!(resp_missing.status().as_u16(), 400);
}

#[tokio::test]
async fn list_sessions_includes_signed_name_rev_for_rename_intents() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    server.seed_device(ADMIN_USER_ID, "dev-signed-list").await;
    seed_session(
        &server.store,
        ADMIN_USER_ID,
        "sess-signed-list",
        "dev-signed-list",
        "running",
    )
    .await;
    seed_signed_session_name(&server.store, "sess-signed-list", "signed-old", 4).await;

    let resp = get_sessions(&server, &cookie).await;
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().await.expect("sessions json");
    let session = body
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == "sess-signed-list"))
        .expect("seeded session in list");
    assert_eq!(session["device_name"], "dev");
    assert_eq!(session["signed_name"]["value"], "signed-old");
    assert_eq!(session["signed_name"]["rev"], 4);
    assert_eq!(session["signed_name"]["signer_fp"], "SHA256:test-session");
    assert!(
        session["signed_name"]["sig_b64"]
            .as_str()
            .unwrap_or("")
            .len()
            > 40
    );
}

#[tokio::test]
async fn rename_returns_404_on_unknown_session() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;

    let resp = post_rename(
        &server,
        &cookie,
        "session-that-does-not-exist",
        serde_json::json!({"name": "anything"}),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 404);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"].as_str().unwrap_or("").contains("not found"),
        "unexpected error body: {body:?}"
    );
}

#[tokio::test]
async fn rename_returns_409_when_device_offline() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;

    // Device + session exist in DB but no omtc WS is connected — the offline
    // gate must short-circuit before the 5s ack deadline.
    server.seed_device(ADMIN_USER_ID, "dev-offline").await;
    seed_session(
        &server.store,
        ADMIN_USER_ID,
        "sess-offline",
        "dev-offline",
        "running",
    )
    .await;

    let t0 = Instant::now();
    let resp = post_rename(
        &server,
        &cookie,
        "sess-offline",
        serde_json::json!({"name": "new-name"}),
    )
    .await;
    let elapsed = t0.elapsed();

    assert_eq!(resp.status().as_u16(), 409);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"].as_str().unwrap_or("").contains("offline"),
        "unexpected error body: {body:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "offline gate must short-circuit before 5s ack timeout, took {elapsed:?}"
    );
}

#[tokio::test]
async fn rename_returns_409_when_session_exited() {
    // An exited session has no live PTY holder — rename would produce an
    // unverifiable entry. Must 409, same shape as offline.
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    server.seed_device(ADMIN_USER_ID, "dev-exited").await;
    seed_session(
        &server.store,
        ADMIN_USER_ID,
        "sess-exited",
        "dev-exited",
        "exited",
    )
    .await;

    let resp = post_rename(
        &server,
        &cookie,
        "sess-exited",
        serde_json::json!({"name": "tombstone"}),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 409);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"].as_str().unwrap_or("").contains("exited"),
        "unexpected error body: {body:?}"
    );
}

#[tokio::test]
async fn admin_can_reach_another_users_session() {
    // Regression gate for the admin bypass path: when auth_user.role=="admin"
    // the handler MUST use get_terminal_session_unscoped so support can
    // rename on behalf of another user. We verify this indirectly — a
    // session owned by a different user should be *reachable* (reaches the
    // offline 409 rather than the 404 branch that fires for not-found).
    // If the bypass is accidentally dropped, the test flips 409 → 404.
    let server = test_server().await;
    let cookie = test_cookie(&server).await;

    let other = test_user("other-user", "other", "Other", "user");
    server.store.create_user(&other).await.unwrap();
    server.seed_device(&other.id, "dev-other").await;
    seed_session(
        &server.store,
        &other.id,
        "sess-other",
        "dev-other",
        "running",
    )
    .await;

    let resp = post_rename(
        &server,
        &cookie,
        "sess-other",
        serde_json::json!({"name": "admin-rename"}),
    )
    .await;
    // Admin should reach the offline gate (session exists from admin's POV
    // via unscoped lookup, device not on hub → 409). If the admin bypass
    // regressed we'd see 404 instead.
    assert_eq!(
        resp.status().as_u16(),
        409,
        "admin should reach offline 409, not bypassed via 404"
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"].as_str().unwrap_or("").contains("offline"),
        "unexpected body: {body:?}"
    );
}

#[tokio::test]
async fn patch_name_returns_410() {
    // Regression gate: PATCH /api/v1/terminal/sessions/{id} with a `name`
    // field MUST be rejected so the unsigned write path stays sealed even if
    // a stale client still tries it.
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    server.seed_device(ADMIN_USER_ID, "dev-patch").await;
    seed_session(
        &server.store,
        ADMIN_USER_ID,
        "sess-patch",
        "dev-patch",
        "running",
    )
    .await;

    let resp = patch_session(
        &server,
        &cookie,
        "sess-patch",
        serde_json::json!({"name": "via-legacy-patch"}),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 410);
    let body: serde_json::Value = resp.json().await.expect("json");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or("")
            .contains("POST /api/v1/terminal/sessions"),
        "unexpected error body: {body:?}"
    );

    // group_name PATCH is still allowed.
    let resp_group = patch_session(
        &server,
        &cookie,
        "sess-patch",
        serde_json::json!({"group_name": "team-a"}),
    )
    .await;
    assert_eq!(resp_group.status().as_u16(), 200);
}

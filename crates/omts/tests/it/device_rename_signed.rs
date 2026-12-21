use crate::helpers::*;
use reqwest::Method;
use std::time::{Duration, Instant};

async fn post_rename(
    server: &TestServer,
    cookie: &str,
    device_id: &str,
    body: serde_json::Value,
) -> reqwest::Response {
    api_request(
        server,
        Method::POST,
        &format!("/api/v1/user/devices/{device_id}/rename"),
        cookie,
        Some(&body),
    )
    .await
}

#[tokio::test]
async fn rename_returns_400_on_empty_name() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    // Seed a device so we reach the name-validation branch rather than the
    // device-lookup branch. (Validation runs before lookup, but belt-and-
    // braces pins the intent.)
    server.seed_device(ADMIN_USER_ID, "dev-empty-name").await;

    let resp = post_rename(
        &server,
        &cookie,
        "dev-empty-name",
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

    // Whitespace-only must also 400 — the handler uses `trim().is_empty()`.
    let resp_ws = post_rename(
        &server,
        &cookie,
        "dev-empty-name",
        serde_json::json!({"name": "   "}),
    )
    .await;
    assert_eq!(resp_ws.status().as_u16(), 400);

    // Missing `name` key at all must also 400.
    let resp_missing = post_rename(&server, &cookie, "dev-empty-name", serde_json::json!({})).await;
    assert_eq!(resp_missing.status().as_u16(), 400);
}

#[tokio::test]
async fn rename_returns_404_on_unknown_device() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;

    let resp = post_rename(
        &server,
        &cookie,
        "device-that-does-not-exist",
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

    // Device exists in DB but no omtc WS is connected. The handler should
    // 409 with an "offline" message rather than block on the 5s ack
    // deadline — we assert total response time is well under that ceiling.
    server.seed_device(ADMIN_USER_ID, "dev-offline").await;

    let t0 = Instant::now();
    let resp = post_rename(
        &server,
        &cookie,
        "dev-offline",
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
        "offline gate must short-circuit before the 5s ack timeout, took {elapsed:?}"
    );
}

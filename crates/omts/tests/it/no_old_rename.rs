use crate::helpers::{api_request, test_cookie, test_server};

#[tokio::test]
async fn old_admin_put_rename_gone() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    let resp = api_request(
        &server,
        reqwest::Method::PUT,
        "/api/v1/admin/devices/any-id/rename",
        &cookie,
        Some(&serde_json::json!({"name": "x"})),
    )
    .await;
    assert!(
        matches!(resp.status().as_u16(), 404 | 405),
        "{}",
        resp.status()
    );
}

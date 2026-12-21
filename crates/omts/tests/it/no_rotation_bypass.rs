use crate::helpers::{api_request, test_cookie, test_server};
use reqwest::Method;

#[tokio::test]
async fn rotation_bypass_endpoints_gone() {
    let server = test_server().await;
    let cookie = test_cookie(&server).await;
    for (method, path) in [
        (Method::POST, "/api/v1/admin/device/any-id/allow-rotation"),
        (Method::GET, "/api/v1/admin/device/pending-rotations"),
    ] {
        let status = api_request(&server, method, path, &cookie, None)
            .await
            .status();
        assert!(matches!(status.as_u16(), 404 | 405), "{path}: {status}");
    }
}

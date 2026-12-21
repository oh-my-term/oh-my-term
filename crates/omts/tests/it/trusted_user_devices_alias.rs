use crate::helpers::{api_get, test_cookie, test_server};

#[tokio::test]
async fn trusted_user_devices_alias_requires_auth_and_matches_original() {
    let server = test_server().await;
    let path = "/api/v1/user/trusted-user-devices";
    assert_eq!(api_get(&server, path, "").await.status(), 401);

    let cookie = test_cookie(&server).await;
    let original = api_get(&server, "/api/v1/user/trusted-devices", &cookie).await;
    let alias = api_get(&server, path, &cookie).await;
    assert!(original.status().is_success());
    assert_eq!(alias.status(), original.status());
    assert_eq!(
        alias.bytes().await.unwrap(),
        original.bytes().await.unwrap()
    );
}

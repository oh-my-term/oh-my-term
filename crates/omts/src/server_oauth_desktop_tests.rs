#[cfg(test)]
mod legacy_oauth_desktop_callback_tests {
    use crate::server::build_legacy_oauth_success_response;
    use crate::test_utils::test_server;

    #[tokio::test]
    async fn legacy_oauth_success_redirects_to_tauri_when_desktop_state_matches() {
        let srv = test_server().await;
        let token = srv
            .state
            .jwt
            .issue("test-admin", "admin", "admin", 0)
            .expect("issue jwt");
        srv.state
            .oauth_native_app_state
            .put("desktop-state", "desktop")
            .await;

        let resp = build_legacy_oauth_success_response(
            &srv.state,
            &token,
            "desktop-state",
            &["oauth_state=; Max-Age=0"],
        )
        .await;

        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let set_cookie = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>();

        // The JWT must travel in the URL fragment, not the query string.
        // Fragments are not sent to servers/intermediaries and are not logged
        // as request URLs, so the token cannot leak via Referer / proxy logs /
        // history captures the way a query param would. The WS path already
        // avoids query-param tokens for the same reason (server.rs).
        assert_eq!(
            location,
            format!("https://tauri.localhost/__auth_done#token={token}")
        );
        assert!(
            !location.contains('?'),
            "desktop callback must not place the JWT in the query string"
        );
        assert!(
            !set_cookie.iter().any(|c| c.starts_with("jwt_token=")),
            "desktop callback must hand JWT to Tauri via redirect, not by setting a browser cookie"
        );
    }

    #[tokio::test]
    async fn legacy_oauth_success_redirects_to_local_terminal_when_mobile_state_matches() {
        // Mobile Tauri shell initiates with ?platform=tauri, recorded as the
        // "mobile" platform tag. The callback must return directly to the
        // bundled Tauri terminal so no server-hosted HTML executes after the
        // OAuth provider finishes.
        let srv = test_server().await;
        let token = srv
            .state
            .jwt
            .issue("test-admin", "admin", "admin", 0)
            .expect("issue jwt");
        srv.state
            .oauth_native_app_state
            .put("mobile-state", "mobile")
            .await;

        let resp = build_legacy_oauth_success_response(
            &srv.state,
            &token,
            "mobile-state",
            &["oauth_state=; Max-Age=0"],
        )
        .await;

        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let set_cookie = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>();

        assert_eq!(
            location,
            format!("http://tauri.localhost/terminal.html#token={token}")
        );
        assert!(
            !location.contains('?'),
            "mobile callback must not place the JWT in the query string"
        );
        assert!(
            !set_cookie.iter().any(|c| c.starts_with("jwt_token=")),
            "mobile callback must hand JWT to the shell via redirect, not a browser cookie"
        );
    }

    #[tokio::test]
    async fn legacy_oauth_success_sets_cookie_when_desktop_state_missing() {
        let srv = test_server().await;
        let token = srv
            .state
            .jwt
            .issue("test-admin", "admin", "admin", 0)
            .expect("issue jwt");

        let resp = build_legacy_oauth_success_response(
            &srv.state,
            &token,
            "missing-state",
            &["oauth_state=; Max-Age=0"],
        )
        .await;

        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let set_cookie = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>();

        assert_eq!(location, "/");
        assert!(
            set_cookie.iter().any(|c| c.starts_with("jwt_token=")),
            "non-desktop callback must still set the browser jwt cookie"
        );
    }
}

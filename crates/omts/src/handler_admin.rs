use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::server::AppState;

const ALLOWED_CONFIG_KEYS: &[&str] = &[
    "feishu_webhook_url",
    "feishu_app_id",
    "oauth_redirect_url",
    // P2P relay master switch (§5, runtime-changeable). The legacy
    // p2p_mode/p2p_allowlist pair — and its allowlist successor — gated the
    // relayed fallback globally; the per-user deny now lives on the users
    // row (see p2p_policy), leaving only this emergency off switch.
    crate::p2p_policy::CONFIG_KEY_RELAY_ENABLED,
];

#[derive(Deserialize)]
pub struct SetConfigRequest {
    value: Option<String>,
}

pub async fn handle_set_config(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    Json(req): Json<SetConfigRequest>,
) -> impl IntoResponse {
    if key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "key required"})),
        );
    }

    if !ALLOWED_CONFIG_KEYS.contains(&key.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "config key not allowed: {}",
                    crate::output_safety::safe_json_text(&key)
                )
            })),
        );
    }

    let value = req.value.unwrap_or_default();

    // R12d: reject webhook URLs that would let omts be pointed at internal
    // addresses (SSRF). An empty value stays allowed — it disables the
    // notifier. send() re-validates on every send as the enforcement backstop.
    if key == "feishu_webhook_url" && !value.is_empty() {
        if let Err(err) = crate::net::validate_webhook_target(&value) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": err.to_string()})),
            );
        }
    }

    // Relay master switch §5: canonicalize the value on write so a mis-typed
    // value fails loudly at the API instead of silently degrading at
    // evaluation time.
    let value = if key == crate::p2p_policy::CONFIG_KEY_RELAY_ENABLED {
        match value.trim() {
            "1" | "true" => "1".to_string(),
            "" | "0" | "false" => "0".to_string(),
            other => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": crate::output_safety::safe_json_text(&format!(
                            "invalid p2p_relay_enabled '{}': expected 1 | 0",
                            other
                        ))
                    })),
                );
            }
        }
    } else {
        value
    };

    if state.store.set_config(&key, &value).await.is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "failed to set config"})),
        );
    }

    if key == "feishu_webhook_url" {
        state.notifier.set_webhook_url(&value);
    }

    (StatusCode::OK, Json(serde_json::json!({"status": "ok"})))
}

pub async fn handle_version(
    State(state): State<std::sync::Arc<crate::server::AppState>>,
) -> impl IntoResponse {
    // #28: publish the inactivity policy so clients can explain the
    // account lifecycle BEFORE any credentials are entered (e.g. on the
    // login screen). Read-only numbers — no user data.
    let inactivity = serde_json::json!({
        "enabled": state.config.inactivity.enabled,
        "disable_days": state.config.inactivity.disable_days,
        "delete_days": state.config.inactivity.delete_days,
    });
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "protocol_version": omt_common::version::PROTOCOL,
            "client_version": omt_common::version::CLIENT,
            "project_version": omt_common::version::PROJECT,
            "inactivity_policy": inactivity,
        })),
    )
}

#[cfg(test)]
mod tests {
    use crate::test_utils::{api_request, test_cookie, test_server};
    use reqwest::Method;
    use serde_json::json;

    // R12d: saving the feishu webhook validates the target address.
    #[tokio::test]
    async fn set_webhook_rejects_loopback_and_metadata_targets() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        for bad in [
            "http://127.0.0.1:8080/hook",
            "http://10.0.0.5/hook",
            "http://169.254.169.254/latest/meta-data",
        ] {
            let resp = api_request(
                &srv,
                Method::PUT,
                "/api/v1/admin/config/feishu_webhook_url",
                &cookie,
                Some(&json!({ "value": bad })),
            )
            .await;
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "webhook {bad} must be rejected at save time"
            );
            // The rejected value must not have replaced the stored config.
            assert_ne!(
                srv.state
                    .store
                    .get_config("feishu_webhook_url")
                    .await
                    .unwrap(),
                bad
            );
        }
    }

    #[tokio::test]
    async fn set_webhook_accepts_public_target_and_empty_disable() {
        let srv = test_server().await;
        let cookie = test_cookie(&srv).await;

        let resp = api_request(
            &srv,
            Method::PUT,
            "/api/v1/admin/config/feishu_webhook_url",
            &cookie,
            Some(&json!({ "value": "https://203.0.113.10/hook" })),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let resp = api_request(
            &srv,
            Method::PUT,
            "/api/v1/admin/config/feishu_webhook_url",
            &cookie,
            Some(&json!({ "value": "" })),
        )
        .await;
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "empty value disables the notifier and stays allowed"
        );
    }
}

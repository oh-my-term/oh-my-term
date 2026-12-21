use crate::notify_templates::{RenderError, TemplateError, TemplateRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

/// Process-wide template registry, loaded once at server startup.
/// Initialized via `init_registry()` from `main.rs`; panics on tampered template.
static REGISTRY: OnceLock<Arc<TemplateRegistry>> = OnceLock::new();

pub fn init_registry() -> Result<(), TemplateError> {
    let reg = Arc::new(TemplateRegistry::load_builtin()?);
    REGISTRY
        .set(reg)
        .map_err(|_| TemplateError::Duplicate("registry already initialised".into()))
}

fn registry() -> Arc<TemplateRegistry> {
    REGISTRY.get().cloned().unwrap_or_else(|| {
        // Test convenience: auto-load so `#[tokio::test]` cases work without main().
        let reg = Arc::new(
            TemplateRegistry::load_builtin().expect("builtin templates must load in tests"),
        );
        let _ = REGISTRY.set(reg.clone());
        reg
    })
}

pub struct Notifier {
    webhook_url: RwLock<String>,
}

impl Notifier {
    pub fn new(url: &str) -> Self {
        Self {
            webhook_url: RwLock::new(url.to_string()),
        }
    }

    pub fn set_webhook_url(&self, url: &str) {
        let mut w = self.webhook_url.write().unwrap();
        *w = url.to_string();
    }

    fn get_webhook_url(&self) -> String {
        self.webhook_url.read().unwrap().clone()
    }

    /// Render a signed template and POST it to the configured webhook.
    /// Returns `Err` if template is unknown, params fail validation, the
    /// webhook target is a forbidden (non-public) address, or HTTP fails.
    pub async fn send(
        &self,
        template_id: &str,
        params: &HashMap<String, String>,
    ) -> Result<(), String> {
        let reg = registry();
        let text = reg
            .render(template_id, params)
            .map_err(|e: RenderError| e.to_string())?;

        let url = self.get_webhook_url();
        if url.is_empty() {
            return Ok(());
        }
        // SSRF guard (R12d): validate on every send, not only when the admin
        // saves the config — the URL also arrives via the `--feishu-webhook`
        // flag and the DB config table.
        crate::net::validate_webhook_target(&url).map_err(|e| e.to_string())?;
        let payload = serde_json::json!({
            "msg_type": "text",
            "content": { "text": text },
        });
        self.deliver(&url, &payload).await
    }

    /// POST a rendered payload to the webhook. Only `send` (which validates
    /// the target first) may call this in production; tests use it directly
    /// to capture deliveries against a local server.
    async fn deliver(&self, url: &str, payload: &serde_json::Value) -> Result<(), String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            // Never follow redirects: validate_webhook_target only clears the
            // INITIAL url, and a 302 to e.g. 169.254.169.254 would otherwise
            // walk right past the check (diff-review #178).
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .post(url)
            .json(payload)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        // Fail loud on non-2xx: with Policy::none() a 3xx arrives HERE
        // instead of being followed — report it rather than silently
        // treating the redirect as a delivered notification.
        if !resp.status().is_success() {
            return Err(format!("webhook returned {}", resp.status()));
        }
        Ok(())
    }

    /// Back-compat shim — existing callers still use this name.
    /// Deprecated: use `send("rate_limit", params)` directly.
    pub async fn send_rate_limit_alert(
        &self,
        device_name: &str,
        source_ip: &str,
        action: &str,
        current_rate: i32,
    ) -> Result<(), String> {
        let mut p = HashMap::new();
        p.insert("device_name".into(), device_name.to_string());
        p.insert("source_ip".into(), source_ip.to_string());
        p.insert("action".into(), action.to_string());
        p.insert("current_rate".into(), current_rate.to_string());
        self.send("rate_limit", &p).await
    }

    /// New-device-registered alert. See `templates/feishu/device_registered.json`.
    /// `source_ip` is domain-like — homoglyphs reject at render time.
    pub async fn send_device_registered(
        &self,
        device_name: &str,
        source_ip: &str,
        user_name: &str,
    ) -> Result<(), String> {
        let mut p = HashMap::new();
        p.insert("device_name".into(), device_name.to_string());
        p.insert("source_ip".into(), source_ip.to_string());
        p.insert("user_name".into(), user_name.to_string());
        self.send("device_registered", &p).await
    }

    /// Auth-failure alert. See `templates/feishu/auth_failure.json`.
    pub async fn send_auth_failure(
        &self,
        username: &str,
        source_ip: &str,
        reason: &str,
        attempt_count: u32,
    ) -> Result<(), String> {
        let mut p = HashMap::new();
        p.insert("username".into(), username.to_string());
        p.insert("source_ip".into(), source_ip.to_string());
        p.insert("reason".into(), reason.to_string());
        p.insert("attempt_count".into(), attempt_count.to_string());
        self.send("auth_failure", &p).await
    }

    /// OAuth-account-linked alert. See `templates/feishu/oauth_linked.json`.
    /// `provider` / `source_ip` are domain-like; `user_name` / `external_user_id` are free-text.
    pub async fn send_oauth_linked(
        &self,
        provider: &str,
        user_name: &str,
        external_user_id: &str,
        source_ip: &str,
    ) -> Result<(), String> {
        let mut p = HashMap::new();
        p.insert("provider".into(), provider.to_string());
        p.insert("user_name".into(), user_name.to_string());
        p.insert("external_user_id".into(), external_user_id.to_string());
        p.insert("source_ip".into(), source_ip.to_string());
        self.send("oauth_linked", &p).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifier_new_creates_instance() {
        let _n = Notifier::new("https://example.com/webhook");
    }

    #[test]
    fn notifier_set_webhook_url() {
        let n = Notifier::new("https://old.example.com");
        n.set_webhook_url("https://new.example.com");
    }

    #[tokio::test]
    async fn send_rate_limit_alert_empty_url_noop() {
        let n = Notifier::new("");
        // Should return Ok(()) immediately without making any HTTP request
        let result = n
            .send_rate_limit_alert("device-1", "1.2.3.4", "login", 100)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn send_rejects_unknown_template() {
        let n = Notifier::new("");
        let mut params = HashMap::new();
        params.insert("anything".to_string(), "x".to_string());
        let err = n.send("does_not_exist", &params).await.unwrap_err();
        assert!(err.contains("unknown template"), "got: {err}");
    }

    #[tokio::test]
    async fn send_empty_webhook_is_noop_but_still_validates() {
        // Empty URL — no HTTP call made. But template must still render
        // successfully (fail-loud on bad params even when webhook is disabled).
        let n = Notifier::new("");
        let mut params = HashMap::new();
        params.insert("device_name".into(), "dev".into());
        params.insert("source_ip".into(), "pr\u{03BF}d.example.com".into()); // Greek omicron
        params.insert("action".into(), "login".into());
        params.insert("current_rate".into(), "1".into());
        let err = n.send("rate_limit", &params).await.unwrap_err();
        assert!(
            err.contains("domain"),
            "homoglyph must be rejected even with empty webhook; got: {err}"
        );
    }

    #[tokio::test]
    async fn send_empty_webhook_happy_path_returns_ok() {
        let n = Notifier::new("");
        let mut params = HashMap::new();
        params.insert("device_name".into(), "dev".into());
        params.insert("source_ip".into(), "10.0.0.5".into());
        params.insert("action".into(), "login".into());
        params.insert("current_rate".into(), "1".into());
        assert!(n.send("rate_limit", &params).await.is_ok());
    }

    #[tokio::test]
    async fn send_device_registered_rejects_source_ip_homoglyph() {
        let n = Notifier::new("");
        // Greek omicron — visually identical to ASCII 'o'.
        let err = n
            .send_device_registered("laptop", "pr\u{03BF}d.example.com", "admin")
            .await
            .unwrap_err();
        assert!(
            err.contains("domain"),
            "homoglyph in source_ip must be rejected; got: {err}"
        );
    }

    #[tokio::test]
    async fn send_device_registered_happy_path_empty_webhook_ok() {
        let n = Notifier::new("");
        assert!(n
            .send_device_registered("laptop", "10.0.0.5", "admin")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn send_auth_failure_rejects_source_ip_cyrillic() {
        let n = Notifier::new("");
        // Cyrillic 'а' (U+0430) — domain_like must reject.
        let err = n
            .send_auth_failure("root", "ex\u{0430}mple.com", "bad pw", 3)
            .await
            .unwrap_err();
        assert!(err.contains("domain"), "got: {err}");
    }

    #[tokio::test]
    async fn send_oauth_linked_happy_path_empty_webhook_ok() {
        let n = Notifier::new("");
        assert!(n
            .send_oauth_linked("feishu", "admin", "ou_abc", "10.0.0.5")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn send_oauth_linked_rejects_provider_homoglyph() {
        let n = Notifier::new("");
        // Cyrillic 'а' (U+0430) — provider is domain_like, must be pure ASCII.
        let err = n
            .send_oauth_linked("feish\u{0430}", "admin", "ou_abc", "10.0.0.5")
            .await
            .unwrap_err();
        assert!(err.contains("domain"), "got: {err}");
    }

    // R12d: the send-time SSRF guard rejects loopback / metadata targets
    // even though rendering succeeded.
    #[tokio::test]
    async fn send_rejects_webhook_pointing_at_loopback() {
        let n = Notifier::new("http://127.0.0.1:9/hook");
        let mut params = HashMap::new();
        params.insert("device_name".into(), "dev".into());
        params.insert("source_ip".into(), "10.0.0.5".into());
        params.insert("action".into(), "login".into());
        params.insert("current_rate".into(), "1".into());
        let err = n.send("rate_limit", &params).await.unwrap_err();
        assert!(err.contains("loopback"), "got: {err}");
    }

    #[tokio::test]
    async fn send_rejects_webhook_pointing_at_metadata_service() {
        let n = Notifier::new("http://169.254.169.254/latest/meta-data");
        let mut params = HashMap::new();
        params.insert("device_name".into(), "dev".into());
        params.insert("source_ip".into(), "10.0.0.5".into());
        params.insert("action".into(), "login".into());
        params.insert("current_rate".into(), "1".into());
        let err = n.send("rate_limit", &params).await.unwrap_err();
        assert!(err.contains("link-local"), "got: {err}");
    }

    // Integration test: stand up a tiny axum HTTP server that captures the
    // POST body, then assert the rendered message contains the mandatory
    // spec §6.5 footer and the rendered device name. The capture server is
    // loopback, which the send-time SSRF guard rightly refuses, so this test
    // exercises render + `deliver` directly (delivery itself is unchanged).
    #[tokio::test]
    async fn deliver_does_not_follow_redirects() {
        use axum::{
            http::StatusCode,
            routing::{get, post},
            Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc as StdArc;

        // /hop answers 302 -> /target; /target records that it was reached.
        let target_hits = StdArc::new(AtomicUsize::new(0));
        let target_hits_ref = target_hits.clone();

        let app = Router::new()
            .route(
                "/hop",
                post(|| async { (StatusCode::FOUND, [("location", "/target")]) }),
            )
            .route(
                "/target",
                get(move || {
                    target_hits_ref.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // A redirect response must surface as an error, never as a follow.
        // validate_webhook_target only clears the INITIAL url; a 302 to a
        // metadata/private endpoint would otherwise bypass it (diff-review #178).
        let url = format!("http://{addr}/hop");
        let n = Notifier::new(&url);
        let err = n
            .deliver(&url, &serde_json::json!({"msg_type": "text"}))
            .await
            .expect_err("a 302 answer must surface as a delivery error");
        assert!(
            err.contains("302"),
            "expected a 302 status error, got: {err}"
        );

        server.abort();
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "client must not follow the redirect to /target"
        );
    }

    #[tokio::test]
    async fn deliver_posts_rendered_body_to_webhook() {
        use axum::{routing::post, Json, Router};
        use std::sync::Arc as StdArc;
        use tokio::sync::Mutex as TokioMutex;

        // Shared capture slot for the body the webhook receives.
        let captured: StdArc<TokioMutex<Option<serde_json::Value>>> =
            StdArc::new(TokioMutex::new(None));
        let captured_ref = captured.clone();

        let app = Router::new().route(
            "/hook",
            post(move |Json(body): Json<serde_json::Value>| {
                let slot = captured_ref.clone();
                async move {
                    *slot.lock().await = Some(body);
                    axum::http::StatusCode::OK
                }
            }),
        );

        // Bind to an ephemeral port on localhost.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // Render a rate_limit notification and deliver it to the capture server.
        let url = format!("http://{addr}/hook");
        let n = Notifier::new(&url);
        let mut params = HashMap::new();
        params.insert("device_name".into(), "laptop".into());
        params.insert("source_ip".into(), "10.0.0.5".into());
        params.insert("action".into(), "login".into());
        params.insert("current_rate".into(), "42".into());
        let text = registry()
            .render("rate_limit", &params)
            .expect("render rate_limit");
        let payload = serde_json::json!({
            "msg_type": "text",
            "content": { "text": text },
        });
        n.deliver(&url, &payload).await.expect("deliver ok");

        // Tear down the server.
        server.abort();

        // Assert the webhook received the rendered text with footer + params.
        let body = captured
            .lock()
            .await
            .take()
            .expect("webhook must have received a body");
        let msg_type = body
            .get("msg_type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert_eq!(msg_type, "text");
        let text = body
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or_default();
        assert!(
            text.contains("laptop"),
            "rendered body must include device name; got: {text}"
        );
        assert!(
            text.contains("10.0.0.5"),
            "rendered body must include source_ip; got: {text}"
        );
        assert!(
            text.contains("OMT notifications never ask you to click external links"),
            "rendered body must include spec §6.5 footer; got: {text}"
        );
    }
}

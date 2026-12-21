use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

use crate::e2e_lease::{AcquireLeaseError, E2eLease, ReleaseLeaseError, RenewLeaseError};
use crate::server::AppState;

#[derive(Deserialize)]
pub(crate) struct AcquireLeaseRequest {
    holder: String,
    ttl_seconds: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct LeaseMutationRequest {
    holder: String,
    lease_id: String,
    ttl_seconds: Option<u64>,
}

#[derive(Serialize)]
struct LeaseResponse {
    lease: E2eLease,
}

#[derive(Serialize)]
struct LeaseStatusResponse {
    lease: Option<E2eLease>,
}

#[derive(Serialize)]
struct LeaseConflictResponse {
    error: &'static str,
    lease: Option<E2eLease>,
}

#[derive(Serialize)]
struct ReleaseResponse {
    released: bool,
}

pub async fn handle_get_e2e_lease(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(LeaseStatusResponse {
            lease: state.e2e_lease.current().await,
        }),
    )
}

pub async fn handle_acquire_e2e_lease(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AcquireLeaseRequest>,
) -> impl IntoResponse {
    let holder = match validate_holder(&req.holder) {
        Ok(holder) => holder,
        Err(msg) => return bad_request(msg),
    };
    let ttl = match parse_ttl(req.ttl_seconds) {
        Ok(ttl) => ttl,
        Err(msg) => return bad_request(msg),
    };
    match state.e2e_lease.acquire(holder, ttl).await {
        Ok(lease) => (StatusCode::OK, Json(LeaseResponse { lease })).into_response(),
        Err(AcquireLeaseError::Held(lease)) => (
            StatusCode::CONFLICT,
            Json(LeaseConflictResponse {
                error: "lease_held",
                lease: Some(lease),
            }),
        )
            .into_response(),
        Err(AcquireLeaseError::InvalidTtl) => bad_request("ttl_seconds out of range"),
        Err(AcquireLeaseError::Storage(e)) => storage_error("acquire", e),
    }
}

pub async fn handle_renew_e2e_lease(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LeaseMutationRequest>,
) -> impl IntoResponse {
    let holder = match validate_holder(&req.holder) {
        Ok(holder) => holder,
        Err(msg) => return bad_request(msg),
    };
    let lease_id = match validate_lease_id(&req.lease_id) {
        Ok(lease_id) => lease_id,
        Err(msg) => return bad_request(msg),
    };
    let ttl = match parse_ttl(req.ttl_seconds) {
        Ok(ttl) => ttl,
        Err(msg) => return bad_request(msg),
    };
    match state.e2e_lease.renew(holder, lease_id, ttl).await {
        Ok(lease) => (StatusCode::OK, Json(LeaseResponse { lease })).into_response(),
        Err(RenewLeaseError::Missing) => (
            StatusCode::CONFLICT,
            Json(LeaseConflictResponse {
                error: "lease_missing",
                lease: None,
            }),
        )
            .into_response(),
        Err(RenewLeaseError::Held(lease)) => (
            StatusCode::CONFLICT,
            Json(LeaseConflictResponse {
                error: "lease_mismatch",
                lease: Some(lease),
            }),
        )
            .into_response(),
        Err(RenewLeaseError::InvalidTtl) => bad_request("ttl_seconds out of range"),
        Err(RenewLeaseError::Storage(e)) => storage_error("renew", e),
    }
}

pub async fn handle_release_e2e_lease(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LeaseMutationRequest>,
) -> impl IntoResponse {
    let holder = match validate_holder(&req.holder) {
        Ok(holder) => holder,
        Err(msg) => return bad_request(msg),
    };
    let lease_id = match validate_lease_id(&req.lease_id) {
        Ok(lease_id) => lease_id,
        Err(msg) => return bad_request(msg),
    };
    match state.e2e_lease.release(holder, lease_id).await {
        Ok(()) => (StatusCode::OK, Json(ReleaseResponse { released: true })).into_response(),
        Err(ReleaseLeaseError::Missing) => (
            StatusCode::CONFLICT,
            Json(LeaseConflictResponse {
                error: "lease_missing",
                lease: None,
            }),
        )
            .into_response(),
        Err(ReleaseLeaseError::Held(lease)) => (
            StatusCode::CONFLICT,
            Json(LeaseConflictResponse {
                error: "lease_mismatch",
                lease: Some(lease),
            }),
        )
            .into_response(),
        Err(ReleaseLeaseError::Storage(e)) => storage_error("release", e),
    }
}

/// Shared-storage failure: the lease state is unknown (not "free"), so
/// every mutation answers 503 instead of guessing (#197 §1.3).
fn storage_error(op: &str, e: impl std::fmt::Display) -> axum::response::Response {
    tracing::error!("e2e lease {op}: storage error: {e}");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(LeaseConflictResponse {
            error: "lease_storage_unavailable",
            lease: None,
        }),
    )
        .into_response()
}

/// Upper bound for a caller-supplied lease TTL. A `u64` TTL in seconds can
/// overflow the lease clock (`chrono::DateTime` range), so the handler clamps
/// the range before the store ever sees the value.
const MAX_TTL_SECONDS: u64 = 3600;

fn parse_ttl(ttl_seconds: Option<u64>) -> Result<Option<Duration>, &'static str> {
    match ttl_seconds {
        Some(0) => Err("ttl_seconds must be positive"),
        Some(secs) if secs > MAX_TTL_SECONDS => Err("ttl_seconds must be at most 3600"),
        Some(secs) => Ok(Some(Duration::from_secs(secs))),
        None => Ok(None),
    }
}

fn validate_holder(holder: &str) -> Result<&str, &'static str> {
    let holder = holder.trim();
    if holder.is_empty() {
        return Err("holder is required");
    }
    Ok(holder)
}

fn validate_lease_id(lease_id: &str) -> Result<&str, &'static str> {
    let lease_id = lease_id.trim();
    if lease_id.is_empty() {
        return Err("lease_id is required");
    }
    Ok(lease_id)
}

fn bad_request(message: &'static str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{api_get, api_request, test_cookie, test_server};
    use reqwest::Method;
    use serde_json::json;

    // R12a: TTLs above the 3600s cap (including u64::MAX, which would
    // overflow the lease clock) are rejected before reaching the store.
    #[test]
    fn parse_ttl_bounds() {
        assert_eq!(parse_ttl(None), Ok(None));
        assert_eq!(parse_ttl(Some(1)), Ok(Some(Duration::from_secs(1))));
        assert_eq!(parse_ttl(Some(3600)), Ok(Some(Duration::from_secs(3600))));
        assert_eq!(
            parse_ttl(Some(3601)),
            Err("ttl_seconds must be at most 3600")
        );
        assert_eq!(
            parse_ttl(Some(u64::MAX)),
            Err("ttl_seconds must be at most 3600")
        );
        assert_eq!(parse_ttl(Some(0)), Err("ttl_seconds must be positive"));
    }

    #[tokio::test]
    async fn acquire_rejects_huge_ttl_with_400_not_panic() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "alice", "ttl_seconds": u64::MAX })),
        )
        .await;

        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let body: serde_json::Value = resp.json().await.expect("json body");
        assert_eq!(body["error"], "ttl_seconds must be at most 3600");
    }

    #[tokio::test]
    async fn acquire_returns_lease_snapshot() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "alice" })),
        )
        .await;

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.expect("json body");
        assert_eq!(body["lease"]["holder"], "alice");
        assert!(body["lease"]["lease_id"].as_str().is_some());
    }

    #[tokio::test]
    async fn acquire_conflict_returns_current_lease() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let first = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "alice" })),
        )
        .await;
        assert_eq!(first.status(), reqwest::StatusCode::OK);

        let resp = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "bob" })),
        )
        .await;

        assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
        let body: serde_json::Value = resp.json().await.expect("json body");
        assert_eq!(body["error"], "lease_held");
        assert_eq!(body["lease"]["holder"], "alice");
    }

    #[tokio::test]
    async fn renew_requires_matching_lease_id() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let acquire = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "alice" })),
        )
        .await;
        let body: serde_json::Value = acquire.json().await.expect("json body");
        let lease_id = body["lease"]["lease_id"]
            .as_str()
            .expect("lease id")
            .to_string();

        let renew = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/renew",
            &cookie,
            Some(&json!({ "holder": "alice", "lease_id": lease_id })),
        )
        .await;
        assert_eq!(renew.status(), reqwest::StatusCode::OK);

        let stale = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/renew",
            &cookie,
            Some(&json!({ "holder": "alice", "lease_id": "wrong-id" })),
        )
        .await;
        assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
        let stale_body: serde_json::Value = stale.json().await.expect("json body");
        assert_eq!(stale_body["error"], "lease_mismatch");
    }

    #[tokio::test]
    async fn release_clears_and_get_reports_null() {
        let server = test_server().await;
        let cookie = test_cookie(&server).await;

        let acquire = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/acquire",
            &cookie,
            Some(&json!({ "holder": "alice" })),
        )
        .await;
        let body: serde_json::Value = acquire.json().await.expect("json body");
        let lease_id = body["lease"]["lease_id"]
            .as_str()
            .expect("lease id")
            .to_string();

        let release = api_request(
            &server,
            Method::POST,
            "/api/v1/admin/e2e/lease/release",
            &cookie,
            Some(&json!({ "holder": "alice", "lease_id": lease_id })),
        )
        .await;
        assert_eq!(release.status(), reqwest::StatusCode::OK);

        let current = api_get(&server, "/api/v1/admin/e2e/lease", &cookie).await;
        assert_eq!(current.status(), reqwest::StatusCode::OK);
        let current_body: serde_json::Value = current.json().await.expect("json body");
        assert!(current_body["lease"].is_null());
    }
}

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use totp_rs::{Algorithm, Builder, Secret, Totp};

use crate::AppState;
pub use crate::token::generate_token;
pub use crate::auth_reject_cache::AuthUser;

#[derive(Debug, Clone)]
pub struct AuthDevice {
    pub device_id: String,
    pub user_id: String,
}

/// Outcome of [`authenticate_jwt_detailed`]: whether a rejection is a
/// definitive statement about the token or a failed lookup.
pub(crate) enum JwtAuth {
    User(AuthUser),
    /// Bad signature/expiry, or the DB says the session is gone (user
    /// missing, disabled, role or auth_version changed).
    Revoked,
    /// The DB lookup itself failed — says nothing about the token.
    LookupFailed,
}

impl JwtAuth {
    /// What the reject cache may do with this outcome: only a definitive
    /// rejection is remembered for the TTL. A failed lookup says nothing
    /// about the token — the next request must ask the DB again.
    pub(crate) fn into_token_verdict(self) -> crate::auth_reject_cache::TokenVerdict {
        use crate::auth_reject_cache::TokenReject;
        match self {
            JwtAuth::User(user) => Ok(user),
            JwtAuth::Revoked => Err(TokenReject::Revoked),
            JwtAuth::LookupFailed => Err(TokenReject::LookupFailed),
        }
    }
}

/// pub(crate): also used by the OAuth exchange's optional-identity probe
/// (gitea#24 S1 — the link-ticket gate must see the caller's session).
pub(crate) async fn authenticate_jwt(state: &AppState, token: &str) -> Option<AuthUser> {
    match authenticate_jwt_detailed(state, token).await {
        JwtAuth::User(user) => Some(user),
        _ => None,
    }
}

/// Same check as [`authenticate_jwt`], telling definitive rejections (safe
/// to cache per token, see `auth_reject_cache`) from lookup failures.
pub(crate) async fn authenticate_jwt_detailed(state: &AppState, token: &str) -> JwtAuth {
    let claims = match state.jwt.validate(token) {
        Ok(c) => c,
        Err(e) => {
            // Per-request rejections log at DEBUG — a forged-JWT flood would
            // otherwise grow the log per request; the limiter's aggregate
            // sweep line is the bounded signal (issue #210 S7).
            tracing::debug!(reason = "invalid_token", error = %e, "jwt auth rejected");
            return JwtAuth::Revoked;
        }
    };
    jwt_db_verdict(state, &claims).await
}

/// The DB half of JWT authentication for claims whose signature and expiry
/// were already verified. This is the lookup the reject cache bounds; every
/// run is counted in `AppState::jwt_user_lookups`.
pub(crate) async fn jwt_db_verdict(state: &AppState, claims: &crate::jwt::JwtClaims) -> JwtAuth {
    state
        .jwt_user_lookups
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let user = match state.store.get_user_access(&claims.user_id).await {
        Ok(u) => u,
        Err(omts_storage::StorageError::NotFound) => {
            tracing::debug!(user_id = %claims.user_id, reason = "user_not_found", "jwt auth rejected");
            return JwtAuth::Revoked;
        }
        Err(e) => {
            tracing::warn!(user_id = %claims.user_id, error = %e, "jwt auth: user lookup failed");
            return JwtAuth::LookupFailed;
        }
    };

    if user.status != "active" {
        tracing::debug!(user_id = %claims.user_id, reason = "user_disabled", status = %user.status, "jwt auth rejected");
        return JwtAuth::Revoked;
    }

    if user.role != claims.role {
        tracing::debug!(user_id = %claims.user_id, reason = "role_mismatch", token_role = %claims.role, db_role = %user.role, "jwt auth rejected");
        return JwtAuth::Revoked;
    }

    if user.auth_version != claims.auth_version {
        tracing::debug!(user_id = %claims.user_id, reason = "auth_version_mismatch", token_auth_version = claims.auth_version, db_auth_version = user.auth_version, "jwt auth rejected");
        return JwtAuth::Revoked;
    }

    JwtAuth::User(AuthUser {
        user_id: user.id,
        username: user.username,
        role: user.role,
        auth_version: user.auth_version,
    })
}

pub fn hash_token(token: &str) -> String {
    let hash = Sha256::digest(token.as_bytes());
    // sha2 0.11 dropped LowerHex on the digest output; hex via the helper.
    omt_common::crypto::hex_lower(&hash)
}

pub fn token_prefix(token: &str) -> String {
    if token.len() <= 8 {
        token.to_string()
    } else {
        token[..8].to_string()
    }
}

pub fn secure_compare(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[allow(dead_code)]
pub fn hash_password(password: &str) -> Result<String, String> {
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| format!("password hash failed: {}", e))
}

#[allow(dead_code)]
pub fn verify_password(password: &str, hash: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

// --- Argon2 work budget (issue #210 S7) ------------------------------------
//
// Argon2id (m=19 MiB, t=2) is deliberately expensive, and `verify_password`
// is synchronous CPU+memory work: calling it directly inside an async
// handler stalls the executor and lets an attacker with many IPs run
// unbounded CONCURRENT verifications (per-IP/per-username rate limits do
// not cap global concurrency). Every password verification/hashing goes
// through this budget: at most PASSWORD_WORK_CONCURRENCY verifications run
// at once (each off-thread via spawn_blocking), excess callers queue up to
// PASSWORD_WORK_QUEUE_WAIT and then get a 429 — the expensive work is
// actually bounded, not just answered with a rate-limit status.

pub const PASSWORD_WORK_CONCURRENCY: usize = 2;
pub const PASSWORD_WORK_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Shortest password accepted wherever one is chosen — self-service
/// register / change / first-set and the admin create-user / reset-password
/// paths all read this one floor, so an admin cannot hand an account a
/// 1-character password the self-service door would refuse (issue #16
/// W1-08). Counted in bytes, like every `len()` on the raw input.
pub const MIN_PASSWORD_LEN: usize = 8;

/// Length bounds of a chosen username, counted in characters.
pub const USERNAME_MIN_LEN: usize = 3;
pub const USERNAME_MAX_LEN: usize = 32;

/// Why a chosen username is refused, or `None` when it is acceptable.
///
/// The name may only use ASCII letters, digits, `_ . -` (issue #16 W1-09).
/// The old length-only check let " admin" (leading space), a zero-width or
/// control character, and a look-alike such as Cyrillic "аdmin" become
/// separate accounts that read exactly like an existing one. Applies where
/// a person picks the name — self-service register and admin create-user;
/// names derived from a provider (OAuth auto-create) and existing accounts
/// are not touched.
pub fn username_rejection(username: &str) -> Option<&'static str> {
    let chars = username.chars().count();
    if !(USERNAME_MIN_LEN..=USERNAME_MAX_LEN).contains(&chars) {
        return Some("username must be 3-32 characters");
    }
    if !username
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Some("username may only contain letters, digits, '_', '.' and '-'");
    }
    None
}

/// The budget was saturated for the whole queue-wait window.
#[derive(Debug)]
pub struct PasswordBudgetExceeded;

/// Run one unit of Argon2-class work under the instance's budget (see
/// `AppState::password_budget`): bounded concurrency, off the async
/// executor, fail-closed after the queue wait.
pub async fn run_under_budget<T, F>(
    semaphore: std::sync::Arc<tokio::sync::Semaphore>,
    queue_wait: std::time::Duration,
    work: F,
) -> Result<T, PasswordBudgetExceeded>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = tokio::time::timeout(
        queue_wait,
        tokio::sync::Semaphore::acquire_owned(semaphore.clone()),
    )
    .await
    .map_err(|_| PasswordBudgetExceeded)?
    .map_err(|_| PasswordBudgetExceeded)?; // semaphore closed — never happens
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| PasswordBudgetExceeded)?; // join failure — panic in work
    Ok(outcome)
}

/// Budgeted password verification against `state`'s work budget. Prefer
/// this over `verify_password` in request paths. Authenticated
/// confirm-style endpoints may collapse the budget error into `false`; the
/// UNAUTHENTICATED login path must surface it as a busy response instead.
pub async fn verify_password_bounded(
    state: &AppState,
    password: &str,
    hash: &str,
) -> Result<bool, PasswordBudgetExceeded> {
    let password = password.to_string();
    let hash = hash.to_string();
    let budget = state.password_budget.clone();
    run_under_budget(budget, PASSWORD_WORK_QUEUE_WAIT, move || {
        verify_password(&password, &hash)
    })
    .await
}

/// Budgeted password hashing (register / admin create-user paths). Inner
/// result is `hash_password`'s own error; outer is the budget.
pub async fn hash_password_bounded(
    state: &AppState,
    password: &str,
) -> Result<Result<String, String>, PasswordBudgetExceeded> {
    let password = password.to_string();
    let budget = state.password_budget.clone();
    run_under_budget(budget, PASSWORD_WORK_QUEUE_WAIT, move || {
        hash_password(&password)
    })
    .await
}

#[allow(dead_code)]
pub fn generate_totp_secret() -> String {
    Secret::generate().to_base32()
}

#[allow(dead_code)]
pub fn create_totp(secret: &str, username: &str) -> Result<Totp, String> {
    let secret =
        Secret::try_from_base32(secret).map_err(|e| format!("invalid TOTP secret: {}", e))?;
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret)
        .with_issuer(Some("OhMyTerm"))
        .with_account_name(username)
        .build()
        .map_err(|e| format!("TOTP creation failed: {}", e))
}

#[allow(dead_code)]
pub fn verify_totp(secret: &str, username: &str, code: &str) -> Result<bool, String> {
    Ok(verify_totp_step(secret, username, code)?.is_some())
}

/// Verify a TOTP code and return the matched timestep (step index, u64).
///
/// The login path records the returned step in storage so the SAME code
/// cannot be consumed twice inside the ±skew window (4.2.32 audit F-3);
/// the other verify_totp callers (identity confirm, TOTP enable) keep the
/// bool semantics and do not consume steps.
pub fn verify_totp_step(secret: &str, username: &str, code: &str) -> Result<Option<u64>, String> {
    let totp = create_totp(secret, username)?;
    Ok(totp.check_current(code))
}

#[allow(dead_code)]
pub fn totp_qr_code_data_uri(secret: &str, username: &str) -> Result<String, String> {
    let totp = create_totp(secret, username)?;
    let base64 = totp
        .to_qr_base64()
        .map_err(|e| format!("QR generation failed: {}", e))?;
    Ok(format!("data:image/png;base64,{}", base64))
}

#[allow(dead_code)]
pub fn generate_random_password(len: usize) -> String {
    use rand::RngExt;
    let charset = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    (0..len)
        .map(|_| charset[rng.random_range(0..charset.len())] as char)
        .collect()
}

pub(crate) enum DeviceRequest {
    Http,
    WebSocket,
}

pub(crate) async fn authenticate_device(
    state: &AppState,
    token: &str,
    request: DeviceRequest,
) -> Result<omts_storage::DeviceAccess, Response> {
    use crate::inactivity::{ERR_ACCOUNT_INACTIVE, ERR_DEVICE_INACTIVE};

    let unauthorized = || {
        let message = match request {
            DeviceRequest::Http => "unauthorized",
            DeviceRequest::WebSocket => "invalid device token",
        };
        (StatusCode::UNAUTHORIZED, message).into_response()
    };
    let device = match state.store.device_access_by_token(hash_token(token)).await {
        Ok(device) => device,
        Err(omts_storage::StorageError::NotFound) => return Err(unauthorized()),
        Err(error) => {
            tracing::error!(%error, "device authentication lookup failed");
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "storage unavailable").into_response());
        }
    };
    if device.status != "active" {
        return Err(device_inactive_response(ERR_DEVICE_INACTIVE));
    }
    match device.owner_status.as_deref() {
        Some("active") => Ok(device),
        // HTTP reports a missing account as inactive. WebSocket treats an
        // orphaned credential like an unknown token.
        None if matches!(request, DeviceRequest::WebSocket) => Err(unauthorized()),
        _ => Err(device_inactive_response(ERR_ACCOUNT_INACTIVE)),
    }
}

pub async fn device_token_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let token = req
        .headers()
        .get("X-Device-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if token.is_empty() {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let device = match authenticate_device(&state, token, DeviceRequest::Http).await {
        Ok(device) => device,
        Err(response) => return response,
    };
    req.extensions_mut().insert(AuthDevice {
        device_id: device.id,
        user_id: device.user_id,
    });
    next.run(req).await
}

/// omtc uses the header to distinguish inactivity from a transport failure,
/// even when the WebSocket handshake body has not arrived yet.
fn device_inactive_response(code: &'static str) -> axum::response::Response {
    use axum::http::HeaderValue;
    let mut resp = (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({"error": code})),
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(code) {
        resp.headers_mut()
            .insert(crate::inactivity::ERROR_HEADER, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn password_budget_caps_concurrency() {
        // Issue #210 S7: the budget must actually bound the EXPENSIVE work —
        // at most PASSWORD_WORK_CONCURRENCY closures may run at once, even
        // when far more callers pile on. (Not just a 429 somewhere.)
        let in_flight = std::sync::Arc::new(AtomicUsize::new(0));
        let max_in_flight = std::sync::Arc::new(AtomicUsize::new(0));
        // Private budget so parallel tests holding the process-wide
        // semaphore cannot interfere with the assertion.
        let budget =
            std::sync::Arc::new(tokio::sync::Semaphore::const_new(PASSWORD_WORK_CONCURRENCY));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let inflight = in_flight.clone();
            let max = max_in_flight.clone();
            let budget = budget.clone();
            handles.push(tokio::spawn(async move {
                run_under_budget(budget, PASSWORD_WORK_QUEUE_WAIT, move || {
                    let now = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                    max.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    inflight.fetch_sub(1, Ordering::SeqCst);
                    true
                })
                .await
            }));
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }
        assert!(
            max_in_flight.load(Ordering::SeqCst) <= PASSWORD_WORK_CONCURRENCY,
            "budget exceeded: {} concurrent verifications",
            max_in_flight.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn password_budget_fails_closed_when_saturated() {
        // Holding every permit must make new callers fail after the queue
        // wait, not run the work unbounded. Private budget: the global one
        // is shared with parallel tests. The executed counter proves the
        // expensive work ran ZERO times while saturated, then runs again
        // once a permit is released.
        let budget =
            std::sync::Arc::new(tokio::sync::Semaphore::const_new(PASSWORD_WORK_CONCURRENCY));
        let executed = std::sync::Arc::new(AtomicUsize::new(0));
        let permit_a = budget.acquire().await.unwrap();
        let permit_b = budget.acquire().await.unwrap();
        let started = std::time::Instant::now();
        let counter = executed.clone();
        let result = tokio::time::timeout(
            PASSWORD_WORK_QUEUE_WAIT + std::time::Duration::from_secs(5),
            run_under_budget(budget.clone(), PASSWORD_WORK_QUEUE_WAIT, move || {
                counter.fetch_add(1, Ordering::SeqCst);
                true
            }),
        )
        .await
        .unwrap();
        assert!(result.is_err(), "saturated budget must fail closed");
        assert!(
            started.elapsed() >= PASSWORD_WORK_QUEUE_WAIT,
            "must wait the full queue window before giving up"
        );
        assert_eq!(
            executed.load(Ordering::SeqCst),
            0,
            "the expensive work must not execute while the budget is saturated"
        );
        drop(permit_a);
        drop(permit_b);
        // After release the same caller shape succeeds and executes exactly
        // once.
        let counter2 = executed.clone();
        let r = run_under_budget(budget, PASSWORD_WORK_QUEUE_WAIT, move || {
            counter2.fetch_add(1, Ordering::SeqCst);
            true
        })
        .await;
        assert!(r.unwrap());
        assert_eq!(executed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn bounded_verify_roundtrip() {
        let budget = std::sync::Arc::new(tokio::sync::Semaphore::const_new(1));
        let hash = hash_password("mypassword").unwrap();
        let r = run_under_budget(budget.clone(), PASSWORD_WORK_QUEUE_WAIT, {
            let hash = hash.clone();
            move || verify_password("mypassword", &hash)
        })
        .await
        .unwrap();
        assert!(r);
        let r = run_under_budget(budget, PASSWORD_WORK_QUEUE_WAIT, move || {
            verify_password("wrong", &hash)
        })
        .await
        .unwrap();
        assert!(!r);
    }

    #[test]
    fn hash_password_verify_roundtrip() {
        let hash = hash_password("mypassword").unwrap();
        assert!(verify_password("mypassword", &hash));
    }

    #[test]
    fn verify_password_wrong_fails() {
        let hash = hash_password("mypassword").unwrap();
        assert!(!verify_password("wrongpassword", &hash));
    }

    #[test]
    fn verify_password_empty_hash() {
        assert!(!verify_password("test", ""));
        assert!(!verify_password("test", "not-a-hash"));
    }

    #[test]
    fn hash_token_deterministic() {
        assert_eq!(hash_token("test-token"), hash_token("test-token"));
    }

    #[test]
    fn hash_token_different_inputs() {
        assert_ne!(hash_token("token-a"), hash_token("token-b"));
    }

    #[test]
    fn token_prefix_length() {
        let prefix = token_prefix("abcdefghijklmnop");
        assert_eq!(prefix.len(), 8);
        assert_eq!(prefix, "abcdefgh");
    }

    #[test]
    fn token_prefix_short_input() {
        let prefix = token_prefix("abc");
        assert_eq!(prefix, "abc");
    }

    #[test]
    fn secure_compare_equal() {
        assert!(secure_compare("hello", "hello"));
    }

    #[test]
    fn secure_compare_not_equal() {
        assert!(!secure_compare("hello", "world"));
    }

    #[test]
    fn secure_compare_different_lengths() {
        assert!(!secure_compare("short", "much-longer-string"));
    }

    #[test]
    fn generate_token_unique() {
        assert_ne!(generate_token(), generate_token());
    }

    #[test]
    fn generate_token_format() {
        let token = generate_token();
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(token.len(), 64); // 32 bytes hex-encoded
    }

    #[test]
    fn generate_random_password_length() {
        assert_eq!(generate_random_password(16).len(), 16);
        assert_eq!(generate_random_password(32).len(), 32);
    }

    #[test]
    fn generate_random_password_charset() {
        let pw = generate_random_password(100);
        assert!(pw.chars().any(|c| c.is_ascii_lowercase()));
        assert!(pw.chars().any(|c| c.is_ascii_uppercase()));
        assert!(pw.chars().any(|c| c.is_ascii_digit()));
    }

    #[test]
    fn totp_generate_verify_valid() {
        let secret = generate_totp_secret();
        let totp = create_totp(&secret, "testuser").unwrap();
        let code = totp.generate_current().to_string();
        assert!(verify_totp(&secret, "testuser", &code).unwrap());
    }

    // F-3: the step form reports WHICH timestep matched (0 when invalid) so
    // the login path can consume it once per code.
    #[test]
    fn totp_verify_step_returns_matched_step() {
        let secret = generate_totp_secret();
        let totp = create_totp(&secret, "testuser").unwrap();
        let code = totp.generate_current().to_string();
        let step = verify_totp_step(&secret, "testuser", &code)
            .unwrap()
            .expect("valid code must match a step");
        assert!(step > 0);
        // A code's step is stable within the window — the replay case the
        // storage CAS rejects.
        assert_eq!(
            verify_totp_step(&secret, "testuser", &code).unwrap(),
            Some(step)
        );
        assert_eq!(
            verify_totp_step(&secret, "testuser", "000000").unwrap(),
            None
        );
    }

    #[test]
    fn totp_reject_invalid_code() {
        let secret = generate_totp_secret();
        assert!(!verify_totp(&secret, "testuser", "000000").unwrap());
    }

    #[test]
    fn totp_qr_code_data_uri_format() {
        let secret = generate_totp_secret();
        let uri = totp_qr_code_data_uri(&secret, "testuser").unwrap();
        assert!(uri.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn totp_qr_code_valid_base64() {
        let secret = generate_totp_secret();
        let uri = totp_qr_code_data_uri(&secret, "testuser").unwrap();
        let b64 = &uri["data:image/png;base64,".len()..];
        assert!(base64::engine::general_purpose::STANDARD
            .decode(b64)
            .is_ok());
    }

    #[test]
    fn generate_totp_secret_unique() {
        assert_ne!(generate_totp_secret(), generate_totp_secret());
    }
}

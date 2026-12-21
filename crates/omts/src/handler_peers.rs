//! `/api/v1/peers/*` — deployment trust root, certificate issuance and peer
//! device registration (gitea #19, Phase 1).
//!
//! Trust model: `omts` is the only authority for "this peer public key belongs
//! to this account". It signs a short-lived `PeerAccountCert` with a
//! deployment Ed25519 root whose private key is stored encrypted (CryptoService,
//! `v1:`). Clients fetch the root over their profile's own HTTPS base URL and
//! verify peers offline. No payload data ever transits these endpoints.
//!
//! Every mutating handler writes an audit record carrying only
//! `user_id`/`peer_id` — never the JWT, private keys or transfer content.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use omt_common::models::AuditEntry;
use omt_peer::address_lease;
use omt_peer::cert::sign_cert;
use omt_peer::domains::{DOMAIN_POP, DOMAIN_PEER_ID, DOMAIN_PEER_FP};
use omts_storage::peers::PeerRoot;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::auth::AuthUser;
use crate::server::AppState;

const CERT_TTL_SECS: i64 = 86_400;
const CHALLENGE_TTL_SECS: i64 = 60;
const POP_MAX_SKEW_SECS: i64 = 60;
/// Per-account budgets (design §6.2): a live account may ask for a
/// challenge 30 times and a certificate 20 times per minute. Fixed
/// one-minute buckets; a bounded map is pruned on every new bucket.
const CHALLENGE_RATE_PER_MIN: u32 = 30;
const CERT_RATE_PER_MIN: u32 = 20;

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// In-memory per-node limiter. Phase 1 has one peers-capable node per
/// deployment, so per-process is the per-user budget; the key keeps the
/// bucket separate so challenge spam cannot spend the cert budget.
fn rate_allow(user_id: &str, bucket: &str, limit: u32) -> bool {
    static BUCKETS: OnceLock<Mutex<HashMap<String, (i64, u32)>>> = OnceLock::new();
    let Ok(mut buckets) = BUCKETS.get_or_init(|| Mutex::new(HashMap::new())).lock() else {
        return false;
    };
    let window = now_secs() / 60;
    if buckets.len() > 16_384 {
        buckets.retain(|_, (entry_window, _)| *entry_window == window);
    }
    let entry = buckets
        .entry(format!("{bucket}:{user_id}"))
        .or_insert((window, 0));
    if entry.0 != window {
        *entry = (window, 0);
    }
    if entry.1 >= limit {
        return false;
    }
    entry.1 += 1;
    true
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(serde_json::json!({ "error": code }))).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::warn!(%err, "peer endpoint failed");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

fn decode_fixed<const N: usize>(value: &str) -> Option<[u8; N]> {
    let bytes = URL_SAFE_NO_PAD.decode(value.as_bytes()).ok()?;
    bytes.try_into().ok()
}

async fn ensure_root(state: &AppState) -> Result<(PeerRoot, SigningKey), Response> {
    let crypto = state
        .crypto
        .as_ref()
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured"))?;
    if let Some(root) = state.store.peer_get_root().await.map_err(internal)? {
        let key = decrypt_signing_key(crypto, &root.privkey_enc).map_err(internal)?;
        return Ok((root, key));
    }
    // Scope the !Send thread RNG so it is dropped before any await; holding
    // it across `.await` would make the whole handler future non-Send.
    let (server_id, kid, seed) = {
        let mut rng = rand::rng();
        let mut server_id = [0u8; 16];
        rng.fill_bytes(&mut server_id);
        let mut kid = [0u8; 8];
        rng.fill_bytes(&mut kid);
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        (server_id, kid, seed)
    };
    let signing = SigningKey::from_bytes(&seed);
    let pubkey = signing.verifying_key().to_bytes();
    let encrypted = crypto
        .encrypt(&hex::encode(seed))
        .map_err(|e| internal(format!("root encryption failed: {e}")))?;
    let root = state
        .store
        .peer_ensure_root(&server_id, &kid, &encrypted, &pubkey, now_secs())
        .await
        .map_err(internal)?;
    let key = decrypt_signing_key(crypto, &root.privkey_enc).map_err(internal)?;
    Ok((root, key))
}

fn decrypt_signing_key(
    crypto: &omt_common::crypto::CryptoService,
    encrypted: &str,
) -> Result<SigningKey, String> {
    let plain = crypto
        .decrypt(encrypted)
        .map_err(|e| format!("root decryption failed: {e}"))?;
    let bytes = hex::decode(plain.trim())
        .map_err(|e| format!("root key encoding is corrupt: {e}"))?;
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "root key has the wrong length".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

#[derive(Serialize)]
struct KeyEntry {
    kid: String,
    pubkey: String,
}

/// `GET /api/v1/peers/attestation-key`
pub async fn handle_attestation_key(State(state): State<Arc<AppState>>) -> Response {
    let (root, _) = match ensure_root(&state).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let mut keys = vec![KeyEntry {
        kid: URL_SAFE_NO_PAD.encode(root.kid),
        pubkey: URL_SAFE_NO_PAD.encode(root.pubkey),
    }];
    if let (Some(kid), Some(pubkey)) = (root.prev_kid, root.prev_pubkey) {
        keys.push(KeyEntry {
            kid: URL_SAFE_NO_PAD.encode(kid),
            pubkey: URL_SAFE_NO_PAD.encode(pubkey),
        });
    }
    Json(serde_json::json!({
        "server_id": URL_SAFE_NO_PAD.encode(root.server_id),
        "keys": keys,
    }))
    .into_response()
}

/// `POST /api/v1/peers/challenge`
pub async fn handle_challenge(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    if state.crypto.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured");
    }
    if !rate_allow(&auth.user_id, "challenge", CHALLENGE_RATE_PER_MIN) {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Err(response) = ensure_root(&state).await {
        return response;
    }
    let mut challenge = [0u8; 16];
    rand::rng().fill_bytes(&mut challenge);
    let expires_at = now_secs() + CHALLENGE_TTL_SECS;
    if let Err(err) = state
        .store
        .peer_create_challenge(&challenge, &auth.user_id, expires_at)
        .await
    {
        return internal(err);
    }
    Json(serde_json::json!({
        "challenge": URL_SAFE_NO_PAD.encode(challenge),
        "user_id": auth.user_id,
        "expires_at": expires_at,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct CertRequest {
    pub peer_pubkey: String,
    pub device_name: String,
    pub platform: String,
    pub challenge: String,
    pub user_id: String,
    pub pop_ts: i64,
    pub pop_sig: String,
}

fn pop_message(
    server_id: &[u8; 16],
    user_id: &str,
    peer_pubkey: &[u8; 32],
    challenge: &[u8; 16],
    pop_ts: i64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + user_id.len());
    out.extend_from_slice(DOMAIN_POP);
    out.extend_from_slice(server_id);
    out.extend_from_slice(&(user_id.len() as u16).to_be_bytes());
    out.extend_from_slice(user_id.as_bytes());
    out.extend_from_slice(peer_pubkey);
    out.extend_from_slice(challenge);
    out.extend_from_slice(&pop_ts.to_be_bytes());
    out
}

/// `POST /api/v1/peers/cert`
pub async fn handle_cert(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Json(body): Json<CertRequest>,
) -> Response {
    if body.device_name.len() > 128 || body.platform.len() > 32 || body.user_id.len() > 255 {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    if body.user_id != auth.user_id {
        return error(StatusCode::FORBIDDEN, "account_mismatch");
    }
    if !rate_allow(&auth.user_id, "cert", CERT_RATE_PER_MIN) {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let now = now_secs();
    // `abs_diff` cannot overflow on extreme timestamps (the subtraction
    // `.abs()` can).
    if now.abs_diff(body.pop_ts) > POP_MAX_SKEW_SECS as u64 {
        return error(StatusCode::BAD_REQUEST, "pop_timestamp_invalid");
    }
    let Some(peer_pubkey) = decode_fixed::<32>(&body.peer_pubkey) else {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_pubkey");
    };
    let Some(challenge) = decode_fixed::<16>(&body.challenge) else {
        return error(StatusCode::BAD_REQUEST, "invalid_challenge");
    };
    let Some(signature) = decode_fixed::<64>(&body.pop_sig) else {
        return error(StatusCode::BAD_REQUEST, "invalid_pop_signature");
    };
    let (root, signing) = match ensure_root(&state).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    // Consume the challenge BEFORE verifying the signature: a wrong signature
    // still burns the nonce, so an attacker cannot grind a single challenge.
    match state
        .store
        .peer_consume_challenge(&challenge, &auth.user_id, now)
        .await
    {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::BAD_REQUEST, "challenge_invalid"),
        Err(err) => return internal(err),
    }
    let message = pop_message(&root.server_id, &auth.user_id, &peer_pubkey, &challenge, body.pop_ts);
    let Ok(verifying) = VerifyingKey::from_bytes(&peer_pubkey) else {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_pubkey");
    };
    // Reject small-order keys: for those, a "valid" signature does not prove
    // possession of a normal private key (ed25519-dalek defers this check to
    // `verify_strict`).
    if verifying.is_weak() {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_pubkey");
    }
    if verifying
        .verify_strict(&message, &Signature::from_bytes(&signature))
        .is_err()
    {
        return error(StatusCode::FORBIDDEN, "pop_signature_invalid");
    }

    let peer_id = omt_peer::identity::peer_id_for(&peer_pubkey);
    match state
        .store
        .peer_register_device(
            &auth.user_id,
            &peer_id,
            &peer_pubkey,
            &body.device_name,
            &body.platform,
            now,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            audit(
                &state,
                &auth.user_id,
                "peer_cert_register",
                format!("peer_id={peer_id} result=peer_limit_reached"),
            )
            .await;
            return error(StatusCode::CONFLICT, "peer_limit_reached");
        }
        Err(err) => return internal(err),
    }

    let cert = match sign_cert(
        &signing,
        root.kid,
        root.server_id,
        &auth.user_id,
        peer_pubkey,
        auth.auth_version,
        now,
        now + CERT_TTL_SECS,
    ) {
        Ok(cert) => cert,
        Err(err) => return internal(err),
    };
    let cert_bytes = match cert.encode() {
        Ok(bytes) => bytes,
        Err(err) => return internal(err),
    };
    let mut lan_candidate = [0u8; 32];
    rand::rng().fill_bytes(&mut lan_candidate);
    let (lan_current, lan_previous) = match state
        .store
        .peer_ensure_lan_key(&auth.user_id, &lan_candidate, now)
        .await
    {
        Ok(value) => value,
        Err(err) => return internal(err),
    };
    audit(
        &state,
        &auth.user_id,
        "peer_cert_register",
        format!("peer_id={peer_id} result=ok"),
    )
    .await;
    Json(serde_json::json!({
        "cert": URL_SAFE_NO_PAD.encode(cert_bytes),
        "user_id": auth.user_id,
        "auth_ver": auth.auth_version,
        "lan_current": URL_SAFE_NO_PAD.encode(lan_current),
        "lan_previous": lan_previous.map(|key| URL_SAFE_NO_PAD.encode(key)),
    }))
    .into_response()
}

/// `DELETE /api/v1/peers/{peer_id}`
pub async fn handle_unregister(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(peer_id): Path<String>,
) -> Response {
    // A node that cannot serve peers must not look like it has a working
    // unregister path either (design §6.4: one 503 gate for the family).
    if state.crypto.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured");
    }
    // `peer_id` is the base64url encoding of 16 bytes; anything else is a
    // malformed route, and must never reach storage (or the audit details).
    if decode_fixed::<16>(&peer_id).is_none() {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_id");
    }
    let removed = match state
        .store
        .peer_remove_device(&auth.user_id, &peer_id)
        .await
    {
        Ok(removed) => removed,
        Err(err) => return internal(err),
    };
    audit(
        &state,
        &auth.user_id,
        "peer_unregister",
        format!("peer_id={peer_id} result={}", if removed { "ok" } else { "not_found" }),
    )
    .await;
    if removed {
        StatusCode::NO_CONTENT.into_response()
    } else {
        error(StatusCode::NOT_FOUND, "peer_not_found")
    }
}

#[derive(Deserialize)]
pub struct AddressLeaseBody {
    pubkey: String,
    timestamp: i64,
    addresses: Vec<SocketAddr>,
    signature: String,
}

pub async fn handle_publish_address_lease(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(peer_id): Path<String>,
    Json(body): Json<AddressLeaseBody>,
) -> Response {
    if state.crypto.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured");
    }
    if !rate_allow(&auth.user_id, "peer-address-write", 80) {
        return error(StatusCode::TOO_MANY_REQUESTS, "peer_rate_limited");
    }
    let now = now_secs();
    let Some(pubkey) = decode_fixed::<32>(&body.pubkey) else {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_pubkey");
    };
    if omt_peer::identity::peer_id_for(&pubkey) != peer_id
        || body.addresses.len() > address_lease::MAX_ADDRESSES
        || body.addresses.iter().any(|addr| !address_lease::usable(addr))
        || body.timestamp.abs_diff(now) > POP_MAX_SKEW_SECS as u64
    {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_address_lease");
    }
    let Some(signature) = decode_fixed::<64>(&body.signature) else {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_signature");
    };
    let root = match state.store.peer_get_root().await {
        Ok(Some(root)) => root,
        Ok(None) => return error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured"),
        Err(err) => return internal(err),
    };
    let message = address_lease::signing_bytes(
        &root.server_id, &auth.user_id, &pubkey, auth.auth_version,
        body.timestamp, &body.addresses,
    );
    if !VerifyingKey::from_bytes(&pubkey)
        .is_ok_and(|key| key.verify_strict(&message, &Signature::from_bytes(&signature)).is_ok())
    {
        return error(StatusCode::FORBIDDEN, "invalid_peer_signature");
    }
    let addresses = match serde_json::to_string(&body.addresses) {
        Ok(addresses) => addresses,
        Err(err) => return internal(err),
    };
    let expiry = body.timestamp.min(now) + address_lease::LEASE_SECS;
    match state.store.peer_publish_address_lease(
        &auth.user_id, &peer_id, &pubkey, auth.auth_version, body.timestamp..expiry, &addresses,
    ).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::CONFLICT, "peer_address_lease_not_accepted"),
        Err(err) => return internal(err),
    }
    // Remove expired network metadata once per minute on an active server.
    static LAST_CLEANUP: AtomicI64 = AtomicI64::new(0);
    let previous = LAST_CLEANUP.load(Ordering::Relaxed);
    if now.saturating_sub(previous) >= 60
        && LAST_CLEANUP.compare_exchange(previous, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        if let Err(error) = state.store.peer_clear_expired_address_leases(now).await {
            tracing::warn!(%error, "could not clear expired peer addresses");
        }
    }
    audit(&state, &auth.user_id, "peer_address_lease", format!("peer_id={peer_id}")).await;
    StatusCode::NO_CONTENT.into_response()
}

pub async fn handle_get_address_lease(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(peer_id): Path<String>,
) -> Response {
    if state.crypto.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "peer_attestation_unconfigured");
    }
    if !rate_allow(&auth.user_id, "peer-address-read", 160) {
        return error(StatusCode::TOO_MANY_REQUESTS, "peer_rate_limited");
    }
    if decode_fixed::<16>(&peer_id).is_none() {
        return error(StatusCode::BAD_REQUEST, "invalid_peer_id");
    }
    let addresses = match state.store.peer_address_lease(
        &auth.user_id, &peer_id, auth.auth_version, now_secs(),
    ).await {
        Ok(Some(json)) => match serde_json::from_str::<Vec<SocketAddr>>(&json) {
            Ok(addresses) => addresses,
            Err(err) => return internal(err),
        },
        Ok(None) => Vec::new(),
        Err(err) => return internal(err),
    };
    ([("cache-control", "no-store")], Json(addresses)).into_response()
}

async fn audit(state: &AppState, user_id: &str, action: &str, details: String) {
    if let Err(err) = state
        .store
        .insert_audit(&AuditEntry {
            id: 0,
            user_id: user_id.to_string(),
            device_id: String::new(),
            action: action.to_string(),
            source_ip: String::new(),
            token_prefix: String::new(),
            details,
            created_at: chrono::Utc::now(),
        })
        .await
    {
        tracing::warn!(%err, action, "peer audit write failed");
    }
}

// Keep the domain constants referenced so a future refactor cannot drop them
// silently; `peer_id` and fingerprint derivation are duplicated from the
// shared crate only to make the wire contract explicit in this module.
#[allow(dead_code)]
const _DOMAINS: (&[u8], &[u8]) = (DOMAIN_PEER_ID, DOMAIN_PEER_FP);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_message_layout_is_frozen() {
        let message = pop_message(&[1u8; 16], "u", &[2u8; 32], &[3u8; 16], 42);
        let mut expected = Vec::new();
        expected.extend_from_slice(b"omt-peer-pop-v1\0");
        expected.extend_from_slice(&[1u8; 16]);
        expected.extend_from_slice(&1u16.to_be_bytes());
        expected.extend_from_slice(b"u");
        expected.extend_from_slice(&[2u8; 32]);
        expected.extend_from_slice(&[3u8; 16]);
        expected.extend_from_slice(&42i64.to_be_bytes());
        assert_eq!(message, expected);
    }

    #[tokio::test]
    async fn cert_flow_signs_a_verifiable_certificate() {
        use ed25519_dalek::Signer;
        let server = crate::test_utils::test_server_with_flags(crate::test_utils::TestServerFlags {
            crypto_secret: Some("peer-test-secret".to_string()),
            ..Default::default()
        })
        .await;
        let cookie = crate::test_utils::create_user_and_cookie(&server, "user-1", "u1", "user").await;
        let client = reqwest::Client::new();
        let key: ed25519_dalek::SigningKey = ed25519_dalek::SigningKey::from_bytes(&[5u8; 32]);
        let pubkey = key.verifying_key().to_bytes();

        let key_resp: serde_json::Value = client
            .get(format!("{}/api/v1/peers/attestation-key", server.url()))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let server_id = decode_fixed::<16>(key_resp["server_id"].as_str().unwrap()).unwrap();
        let kid = decode_fixed::<8>(key_resp["keys"][0]["kid"].as_str().unwrap()).unwrap();
        let root_pubkey = decode_fixed::<32>(key_resp["keys"][0]["pubkey"].as_str().unwrap()).unwrap();

        let challenge_resp: serde_json::Value = client
            .post(format!("{}/api/v1/peers/challenge", server.url()))
            .header("cookie", &cookie)
            .header("origin", server.url())
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let challenge_b64 = challenge_resp["challenge"].as_str().unwrap().to_string();
        let challenge = decode_fixed::<16>(&challenge_b64).unwrap();
        let pop_ts = now_secs();
        let signature = key.sign(&pop_message(&server_id, "user-1", &pubkey, &challenge, pop_ts));

        let cert_resp: serde_json::Value = client
            .post(format!("{}/api/v1/peers/cert", server.url()))
            .header("cookie", &cookie)
            .header("origin", server.url())
            .json(&serde_json::json!({
                "peer_pubkey": URL_SAFE_NO_PAD.encode(pubkey),
                "device_name": "device-1",
                "platform": "linux",
                "challenge": challenge_b64,
                "user_id": "user-1",
                "pop_ts": pop_ts,
                "pop_sig": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(cert_resp["cert"].is_string(), "cert response: {cert_resp}");
        let cert_bytes = URL_SAFE_NO_PAD
            .decode(cert_resp["cert"].as_str().unwrap().as_bytes())
            .unwrap();
        let cert = omt_peer::cert::PeerAccountCert::decode(&cert_bytes).unwrap();
        cert.verify_signature(&[(kid, root_pubkey)]).unwrap();
        cert.validate_local_install(&[(kid, root_pubkey)], &server_id, "user-1", &pubkey, 0, now_secs())
            .unwrap();
        assert_eq!(cert.auth_ver, 0);
        assert_eq!(
            decode_fixed::<32>(cert_resp["lan_current"].as_str().unwrap()).unwrap().len(),
            32
        );

        let address_url = format!(
            "{}/api/v1/peers/{}/addresses",
            server.url(), omt_peer::identity::peer_id_for(&pubkey),
        );
        let publish = |timestamp, addresses: &[SocketAddr]| {
            let signature = key.sign(&address_lease::signing_bytes(
                &server_id, "user-1", &pubkey, 0, timestamp, addresses,
            ));
            client.put(&address_url)
                .header("cookie", &cookie)
                .header("origin", server.url())
                .json(&serde_json::json!({
                    "pubkey": URL_SAFE_NO_PAD.encode(pubkey),
                    "timestamp": timestamp,
                    "addresses": addresses,
                    "signature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
                }))
        };
        let old = ["192.168.1.10:8800".parse().unwrap()];
        let current = ["100.72.0.5:9900".parse().unwrap()];
        assert_eq!(publish(pop_ts, &old).send().await.unwrap().status(), reqwest::StatusCode::NO_CONTENT);
        assert_eq!(publish(pop_ts + 1, &current).send().await.unwrap().status(), reqwest::StatusCode::NO_CONTENT);
        let fetch = |cookie: &str| client.get(&address_url).header("cookie", cookie);
        let result: Vec<SocketAddr> = fetch(&cookie).send().await.unwrap().json().await.unwrap();
        assert_eq!(result, current);
        let other = crate::test_utils::create_user_and_cookie(&server, "user-2", "u2", "user").await;
        let result: Vec<SocketAddr> = fetch(&other).send().await.unwrap().json().await.unwrap();
        assert!(result.is_empty(), "addresses must be scoped to the current account");
        let _ = publish(pop_ts, &old).send().await.unwrap();
        let result: Vec<SocketAddr> = fetch(&cookie).send().await.unwrap().json().await.unwrap();
        assert_eq!(result, current, "an older refresh must not replace the latest addresses");
        assert_eq!(publish(pop_ts + 2, &[]).send().await.unwrap().status(), reqwest::StatusCode::NO_CONTENT);
        let result: Vec<SocketAddr> = fetch(&cookie).send().await.unwrap().json().await.unwrap();
        assert!(result.is_empty(), "turning off discovery withdraws the lease");

        // The challenge is single-use: replaying the same PoP must fail.
        let replay = client
            .post(format!("{}/api/v1/peers/cert", server.url()))
            .header("cookie", &cookie)
            .header("origin", server.url())
            .json(&serde_json::json!({
                "peer_pubkey": URL_SAFE_NO_PAD.encode(pubkey),
                "device_name": "device-1",
                "platform": "linux",
                "challenge": challenge_resp["challenge"],
                "user_id": "user-1",
                "pop_ts": pop_ts,
                "pop_sig": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), reqwest::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn base64_fixed_lengths_are_strict() {
        assert_eq!(
            decode_fixed::<4>(&URL_SAFE_NO_PAD.encode([9u8; 4])),
            Some([9u8; 4])
        );
        assert_eq!(decode_fixed::<4>(&URL_SAFE_NO_PAD.encode([9u8; 5])), None);
    }
}

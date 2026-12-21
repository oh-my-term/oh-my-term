use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, TokenData, Validation};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct JwtClaims {
    pub user_id: String,
    pub username: String,
    pub role: String,
    #[serde(default)]
    pub auth_version: u64,
    pub exp: usize,
    pub iat: usize,
}

pub struct JwtConfig {
    pub secret: Vec<u8>,
    pub ttl: Duration,
}

impl JwtConfig {
    pub fn issue(
        &self,
        user_id: &str,
        username: &str,
        role: &str,
        auth_version: u64,
    ) -> Result<String, jsonwebtoken::errors::Error> {
        let now = chrono::Utc::now().timestamp() as usize;
        let claims = JwtClaims {
            user_id: user_id.to_string(),
            username: username.to_string(),
            role: role.to_string(),
            auth_version,
            iat: now,
            exp: now + self.ttl.as_secs() as usize,
        };
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
    }

    pub fn validate(&self, token: &str) -> Result<JwtClaims, jsonwebtoken::errors::Error> {
        let validation = Validation {
            validate_exp: true,
            // Explicit HS256 allowlist (#239 R10): jsonwebtoken's default
            // happens to be HS256 today; pinning it here keeps the
            // "no RSA (or any other) algorithm is reachable" claim in
            // .cargo/audit.toml true even if the crate default changes.
            algorithms: vec![jsonwebtoken::Algorithm::HS256],
            ..Default::default()
        };
        let data: TokenData<JwtClaims> =
            decode(token, &DecodingKey::from_secret(&self.secret), &validation)?;
        Ok(data.claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use std::time::Duration;

    /// #239 R10: a token whose header declares a NON-HS256 algorithm must be
    /// rejected by the algorithm allowlist before any signature work — this
    /// is the regression backing the rsa reachability claim in
    /// `.cargo/audit.toml` (rsa compiles via jsonwebtoken, but no RSA
    /// verification path can ever run).
    #[test]
    fn rejects_non_hs256_algorithm_headers() {
        let jwt = JwtConfig {
            secret: b"test_secret_key_for_unit_tests".to_vec(),
            ttl: Duration::from_secs(60),
        };
        let b64 = |bytes: &[u8]| {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        };
        let header = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = b64(
            br#"{"sub":"u1","exp":9999999999,"iat":1,"username":"u","role":"user","auth_version":1}"#,
        );
        let forged = format!("{header}.{claims}.c2lnbmF0dXJl");
        // Assert the SPECIFIC failure: the whitelist must reject the header
        // before any signature work, not fail later for an unrelated reason
        // (#239 review round 2 — is_err() alone would pass even if the
        // algorithm check were bypassed and only the signature mismatched).
        match jwt.validate(&forged) {
            Err(e) => assert!(
                matches!(e.kind(), jsonwebtoken::errors::ErrorKind::InvalidAlgorithm),
                "RS256 header must be rejected as InvalidAlgorithm, got {e:?}"
            ),
            Ok(_) => panic!("RS256 header must not validate"),
        }

        let none_header = b64(br#"{"alg":"none","typ":"JWT"}"#);
        let unsigned = format!("{none_header}.{claims}.");
        assert!(
            jwt.validate(&unsigned).is_err(),
            "alg=none must be rejected"
        );

        // Same-secret HS384 / HS512 tokens: a properly signed token under a
        // different HMAC algorithm is still rejected — widening the
        // whitelist to other HMACs must fail here too.
        let hs384 = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS384),
            &serde_json::json!({
                "sub": "u1", "exp": 9999999999usize, "iat": 1,
                "username": "u", "role": "user", "auth_version": 1
            }),
            &jsonwebtoken::EncodingKey::from_secret(b"test_secret_key_for_unit_tests"),
        )
        .unwrap();
        assert!(
            jwt.validate(&hs384).is_err(),
            "HS384 must be rejected even with the correct secret"
        );
        let hs512 = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS512),
            &serde_json::json!({
                "sub": "u1", "exp": 9999999999usize, "iat": 1,
                "username": "u", "role": "user", "auth_version": 1
            }),
            &jsonwebtoken::EncodingKey::from_secret(b"test_secret_key_for_unit_tests"),
        )
        .unwrap();
        assert!(
            jwt.validate(&hs512).is_err(),
            "HS512 must be rejected even with the correct secret"
        );
    }

    #[derive(Serialize)]
    struct LegacyJwtClaims<'a> {
        user_id: &'a str,
        username: &'a str,
        role: &'a str,
        exp: usize,
        iat: usize,
    }

    fn create_test_config(ttl_secs: u64) -> JwtConfig {
        JwtConfig {
            secret: b"test_secret_key_for_unit_tests".to_vec(),
            ttl: Duration::from_secs(ttl_secs),
        }
    }

    #[test]
    fn jwt_issue_validate_roundtrip() {
        let config = create_test_config(3600);
        let token = config.issue("user123", "alice", "admin", 7).unwrap();
        let claims = config.validate(&token).unwrap();

        assert_eq!(claims.user_id, "user123");
        assert_eq!(claims.username, "alice");
        assert_eq!(claims.role, "admin");
        assert_eq!(claims.auth_version, 7);
    }

    #[test]
    fn jwt_without_auth_version_defaults_to_zero() {
        let config = create_test_config(3600);
        let now = chrono::Utc::now().timestamp() as usize;
        let token = encode(
            &Header::default(),
            &LegacyJwtClaims {
                user_id: "legacy-user",
                username: "legacy",
                role: "user",
                iat: now,
                exp: now + 3600,
            },
            &EncodingKey::from_secret(&config.secret),
        )
        .unwrap();

        let claims = config.validate(&token).unwrap();
        assert_eq!(claims.auth_version, 0);
    }

    #[test]
    fn jwt_expired_fails() {
        // Create a token that's already expired by manually constructing one
        let config = create_test_config(3600);
        let past_time = (chrono::Utc::now().timestamp() as usize) - 3600; // 1 hour ago

        let expired_claims = JwtClaims {
            user_id: "user123".to_string(),
            username: "alice".to_string(),
            role: "admin".to_string(),
            auth_version: 0,
            iat: past_time,
            exp: past_time, // Already expired
        };

        let token = encode(
            &Header::default(),
            &expired_claims,
            &EncodingKey::from_secret(&config.secret),
        )
        .unwrap();

        let result = config.validate(&token);
        assert!(
            result.is_err(),
            "Expected validation to fail for expired token"
        );
    }

    #[test]
    fn jwt_wrong_secret_fails() {
        let config_issuer = JwtConfig {
            secret: b"secret_1".to_vec(),
            ttl: Duration::from_secs(3600),
        };
        let config_validator = JwtConfig {
            secret: b"secret_2".to_vec(),
            ttl: Duration::from_secs(3600),
        };

        let token = config_issuer.issue("user123", "alice", "admin", 0).unwrap();
        let result = config_validator.validate(&token);

        assert!(
            result.is_err(),
            "Expected validation to fail with wrong secret"
        );
    }

    #[test]
    fn jwt_tampered_payload_fails() {
        let config = create_test_config(3600);
        let token = config.issue("user123", "alice", "admin", 0).unwrap();

        // Tamper with the token by flipping a byte in the middle
        let mut bytes = token.into_bytes();
        if bytes.len() > 20 {
            bytes[10] = bytes[10].wrapping_add(1);
        }
        let token = String::from_utf8(bytes).unwrap();

        let result = config.validate(&token);
        assert!(
            result.is_err(),
            "Expected validation to fail for tampered token"
        );
    }

    #[test]
    fn jwt_different_users_different() {
        let config = create_test_config(3600);
        let token1 = config.issue("user1", "alice", "admin", 0).unwrap();
        let token2 = config.issue("user2", "bob", "user", 0).unwrap();

        assert_ne!(
            token1, token2,
            "Different users should get different tokens"
        );

        let claims1 = config.validate(&token1).unwrap();
        let claims2 = config.validate(&token2).unwrap();

        assert_eq!(claims1.user_id, "user1");
        assert_eq!(claims2.user_id, "user2");
    }

    #[test]
    fn jwt_issued_at_set() {
        let config = create_test_config(3600);
        let token = config.issue("user123", "alice", "admin", 0).unwrap();
        let claims = config.validate(&token).unwrap();

        assert!(
            claims.iat > 0,
            "issued_at should be set to a positive value"
        );
    }

    #[test]
    fn jwt_expiration_in_future() {
        let config = create_test_config(3600);
        let now = chrono::Utc::now().timestamp() as usize;
        let token = config.issue("user123", "alice", "admin", 0).unwrap();
        let claims = config.validate(&token).unwrap();

        assert!(claims.exp > now, "Expiration should be in the future");
    }

    #[test]
    fn jwt_empty_string_fails() {
        let config = create_test_config(3600);
        let result = config.validate("");

        assert!(
            result.is_err(),
            "Expected validation to fail for empty string"
        );
    }

    #[test]
    fn jwt_validate_returns_user_id() {
        let config = create_test_config(3600);
        let token = config.issue("user456", "charlie", "moderator", 0).unwrap();
        let claims = config.validate(&token).unwrap();

        assert_eq!(claims.user_id, "user456");
    }

    #[test]
    fn jwt_role_preserved() {
        let config = create_test_config(3600);
        let token = config.issue("user789", "dave", "superuser", 0).unwrap();
        let claims = config.validate(&token).unwrap();

        assert_eq!(claims.role, "superuser");
    }
}

//! Storage for omtn↔omtn peer transfer (gitea #19, Phase 1).
//!
//! Four tables, all user-scoped except the single deployment trust-root row:
//! - `peer_attestation_keys`: the one active Ed25519 signing root (encrypted
//!   with `CryptoService`).
//! - `user_peers`: registered peer devices (max 32 per account).
//! - `peer_pop_nonces`: single-use certificate-issuance challenges.
//! - `user_peer_lan_keys`: the account's LAN discovery key (`k_lan_disc`).
//!
//! The root row is created with `INSERT IGNORE` inside one transaction and
//! then read back under `FOR UPDATE`, so two nodes booting an empty database
//! converge on the same `server_id` and signing key instead of each minting
//! its own.

use crate::{StorageError, Store};
use sqlx::Row;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_PEERS_PER_USER: i64 = 32;

/// Challenge rows are only useful for a minute; drop long-expired ones
/// occasionally instead of on every insert (design §6.2 nonce GC).
static CHALLENGE_MAINTENANCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRoot {
    pub server_id: [u8; 16],
    pub kid: [u8; 8],
    pub privkey_enc: String,
    pub pubkey: [u8; 32],
    pub prev_kid: Option<[u8; 8]>,
    pub prev_pubkey: Option<[u8; 32]>,
}

fn fixed<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    bytes.try_into().ok()
}

fn map_root(row: &sqlx::mysql::MySqlRow) -> Result<PeerRoot, StorageError> {
    let server_id: Vec<u8> = row.try_get("server_id")?;
    let kid: Vec<u8> = row.try_get("active_kid")?;
    let pubkey: Vec<u8> = row.try_get("active_pubkey")?;
    let prev_kid: Option<Vec<u8>> = row.try_get("prev_kid")?;
    let prev_pubkey: Option<Vec<u8>> = row.try_get("prev_pubkey")?;
    let decoded = (|| {
        Some(PeerRoot {
            server_id: fixed(&server_id)?,
            kid: fixed(&kid)?,
            privkey_enc: row.try_get("active_privkey_enc").ok()?,
            pubkey: fixed(&pubkey)?,
            prev_kid: prev_kid.as_deref().and_then(fixed),
            prev_pubkey: prev_pubkey.as_deref().and_then(fixed),
        })
    })();
    decoded.ok_or_else(|| StorageError::QueryFailed("malformed peer root row".to_string()))
}

impl Store {
    /// True when the root row stores `v1:` ciphertext. Used by the startup
    /// salt-loss probe before any root is created.
    pub async fn peer_root_has_v1_ciphertext(&self) -> Result<bool, StorageError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM peer_attestation_keys              WHERE active_privkey_enc LIKE 'v1:%' \
             OR next_privkey_enc LIKE 'v1:%'",
        )
        .fetch_one(self.pool())
        .await?;
        Ok(count > 0)
    }

    /// Read the deployment root without creating it.
    pub async fn peer_get_root(&self) -> Result<Option<PeerRoot>, StorageError> {
        let row = sqlx::query(
            "SELECT server_id, active_kid, active_privkey_enc, active_pubkey, \
             prev_kid, prev_pubkey FROM peer_attestation_keys WHERE id = 1",
        )
        .fetch_optional(self.pool())
        .await?;
        row.as_ref().map(map_root).transpose()
    }

    /// Insert the candidate root if this is a fresh deployment, then return
    /// whatever row won (which may be another node's).
    pub async fn peer_ensure_root(
        &self,
        server_id: &[u8; 16],
        kid: &[u8; 8],
        privkey_enc: &str,
        pubkey: &[u8; 32],
        now: i64,
    ) -> Result<PeerRoot, StorageError> {
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT IGNORE INTO peer_attestation_keys \
             (id, version, server_id, active_kid, active_privkey_enc, active_pubkey, updated_at) \
             VALUES (1, 0, ?, ?, ?, ?, ?)",
        )
        .bind(server_id.as_slice())
        .bind(kid.as_slice())
        .bind(privkey_enc)
        .bind(pubkey.as_slice())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(
            "SELECT server_id, active_kid, active_privkey_enc, active_pubkey, \
             prev_kid, prev_pubkey FROM peer_attestation_keys WHERE id = 1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        let root = map_root(&row)?;
        tx.commit().await?;
        Ok(root)
    }

    pub async fn peer_create_challenge(
        &self,
        challenge: &[u8; 16],
        user_id: &str,
        expires_at: i64,
    ) -> Result<(), StorageError> {
        if CHALLENGE_MAINTENANCE.fetch_add(1, Ordering::Relaxed).is_multiple_of(64) {
            sqlx::query("DELETE FROM peer_pop_nonces WHERE expires_at < ?")
                .bind(expires_at - 3_600)
                .execute(self.pool())
                .await?;
        }
        sqlx::query(
            "INSERT INTO peer_pop_nonces (challenge, user_id, expires_at, used) VALUES (?, ?, ?, 0)",
        )
        .bind(challenge.as_slice())
        .bind(user_id)
        .bind(expires_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Single-use challenge consumption. Returns true only for a live,
    /// unused challenge bound to this user.
    pub async fn peer_consume_challenge(
        &self,
        challenge: &[u8; 16],
        user_id: &str,
        now: i64,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool().begin().await?;
        let row = sqlx::query(
            "SELECT user_id, expires_at, used FROM peer_pop_nonces WHERE challenge = ? FOR UPDATE",
        )
        .bind(challenge.as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(false);
        };
        let stored_user: String = row.try_get("user_id")?;
        let expires_at: i64 = row.try_get("expires_at")?;
        let used: i8 = row.try_get("used")?;
        if used != 0 || stored_user != user_id || expires_at < now {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query("UPDATE peer_pop_nonces SET used = 1 WHERE challenge = ?")
            .bind(challenge.as_slice())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Register (or refresh) one peer device. Returns false when a NEW device
    /// would exceed [`MAX_PEERS_PER_USER`]. The stable `users` row is locked
    /// first so concurrent registrations serialise on one row instead of
    /// racing a count-then-insert.
    pub async fn peer_register_device(
        &self,
        user_id: &str,
        peer_id: &str,
        peer_pubkey: &[u8; 32],
        device_name: &str,
        platform: &str,
        now: i64,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool().begin().await?;
        let _locked: Option<String> =
            sqlx::query_scalar("SELECT id FROM users WHERE id = ? FOR UPDATE")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM user_peers WHERE user_id = ? AND peer_id = ?")
                .bind(user_id)
                .bind(peer_id)
                .fetch_one(&mut *tx)
                .await?;
        if count == 0 {
            let total: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM user_peers WHERE user_id = ?")
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if total >= MAX_PEERS_PER_USER {
                tx.rollback().await?;
                return Ok(false);
            }
            sqlx::query(
                "INSERT INTO user_peers \
                 (user_id, peer_id, peer_pubkey, device_name, platform, created_at, last_cert_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(peer_id)
            .bind(peer_pubkey.as_slice())
            .bind(device_name)
            .bind(platform)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE user_peers SET device_name = ?, platform = ?, last_cert_at = ? \
                 WHERE user_id = ? AND peer_id = ?",
            )
            .bind(device_name)
            .bind(platform)
            .bind(now)
            .bind(user_id)
            .bind(peer_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Remove a registered peer. Returns whether a row existed.
    pub async fn peer_remove_device(
        &self,
        user_id: &str,
        peer_id: &str,
    ) -> Result<bool, StorageError> {
        let result = sqlx::query("DELETE FROM user_peers WHERE user_id = ? AND peer_id = ?")
            .bind(user_id)
            .bind(peer_id)
            .execute(self.pool())
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn peer_publish_address_lease(
        &self,
        user_id: &str,
        peer_id: &str,
        pubkey: &[u8; 32],
        auth_ver: u64,
        validity: Range<i64>,
        addresses: &str,
    ) -> Result<bool, StorageError> {
        // Select via the registered key in the write so a device removed
        // concurrently cannot add its lease back.
        let result = sqlx::query(
            "INSERT INTO peer_address_leases (user_id, peer_id, auth_ver, published_at, expires_at, addresses)
             SELECT user_id, peer_id, ?, ?, ?, ? FROM user_peers
             WHERE user_id = ? AND peer_id = ? AND peer_pubkey = ?
             ON DUPLICATE KEY UPDATE
                addresses = IF(VALUES(published_at) > peer_address_leases.published_at, VALUES(addresses), peer_address_leases.addresses),
                expires_at = IF(VALUES(published_at) > peer_address_leases.published_at, VALUES(expires_at), peer_address_leases.expires_at),
                auth_ver = IF(VALUES(published_at) > peer_address_leases.published_at, VALUES(auth_ver), peer_address_leases.auth_ver),
                published_at = GREATEST(peer_address_leases.published_at, VALUES(published_at))",
        )
        .bind(auth_ver)
        .bind(validity.start)
        .bind(validity.end)
        .bind(addresses)
        .bind(user_id)
        .bind(peer_id)
        .bind(pubkey.as_slice())
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn peer_address_lease(
        &self,
        user_id: &str,
        peer_id: &str,
        auth_ver: u64,
        now: i64,
    ) -> Result<Option<String>, StorageError> {
        let addresses = sqlx::query_scalar(
            "SELECT addresses FROM peer_address_leases
             WHERE user_id = ? AND peer_id = ? AND auth_ver = ? AND expires_at > ?",
        )
        .bind(user_id)
        .bind(peer_id)
        .bind(auth_ver)
        .bind(now)
        .fetch_optional(self.pool())
        .await?;
        Ok(addresses)
    }

    pub async fn peer_clear_expired_address_leases(&self, now: i64) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM peer_address_leases WHERE expires_at <= ?")
            .bind(now)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Ensure the account has a LAN discovery key, returning
    /// `(current, previous)`.
    pub async fn peer_ensure_lan_key(
        &self,
        user_id: &str,
        candidate: &[u8; 32],
        now: i64,
    ) -> Result<([u8; 32], Option<[u8; 32]>), StorageError> {
        sqlx::query(
            "INSERT IGNORE INTO user_peer_lan_keys (user_id, current_key, previous_key, rotated_at) \
             VALUES (?, ?, NULL, ?)",
        )
        .bind(user_id)
        .bind(candidate.as_slice())
        .bind(now)
        .execute(self.pool())
        .await?;
        let row = sqlx::query(
            "SELECT current_key, previous_key FROM user_peer_lan_keys WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        let current: Vec<u8> = row.try_get("current_key")?;
        let previous: Option<Vec<u8>> = row.try_get("previous_key")?;
        let current = fixed(&current)
            .ok_or_else(|| StorageError::QueryFailed("malformed LAN key".to_string()))?;
        Ok((current, previous.as_deref().and_then(fixed)))
    }
}

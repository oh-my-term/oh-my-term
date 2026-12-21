//! TOFU fingerprint-rotation rate limiting.
//! Spec: (archived specs, see git history) §6.8.
//!
//! Schema: a `pubkey_fp` TEXT column on `devices` plus the
//! `pubkey_fp_change_log` audit table. Enforcement is application-layer (the
//! old SQLite `BEFORE UPDATE` trigger has no MySQL equivalent here): the
//! rule lives in [`Store::update_device_pubkey_fp`], which locks the device
//! row (`SELECT … FOR UPDATE`) so two concurrent rotations of the same device
//! serialize, and rejects when the same `(user_id, device_id)` already has a
//! non-bypass entry in the last 86400 s without an active bypass row. The
//! UPDATE and the change-log INSERT share one transaction, so a rejected
//! rotation leaves the fingerprint unchanged — exactly what the trigger's
//! RAISE(ABORT) used to guarantee.

use crate::{StorageError, Store};
use chrono::Utc;
use sqlx::Row;

/// §6.8 window: at most one fingerprint rotation per (user_id, device_id)
/// per 24 h unless an explicit bypass row exists.
pub const FP_ROTATION_WINDOW_SECS: i64 = 86400;

impl Store {
    /// Record that a fingerprint change was applied (the handler grants a
    /// bypass by writing `allowed_bypass = true` through this method).
    pub async fn log_fp_change(
        &self,
        user_id: &str,
        device_id: &str,
        allowed_bypass: bool,
        now_sec: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO pubkey_fp_change_log (user_id, device_id, changed_at, allowed_bypass) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(now_sec)
        .bind(allowed_bypass)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Count non-bypass fingerprint changes in the last `window_sec` for
    /// `(user_id, device_id)`.
    pub async fn count_fp_changes_since(
        &self,
        user_id: &str,
        device_id: &str,
        since_sec: i64,
    ) -> Result<i64, StorageError> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM pubkey_fp_change_log \
             WHERE user_id = ? AND device_id = ? AND allowed_bypass = 0 AND changed_at >= ?",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(since_sec)
        .fetch_one(&self.pool)
        .await
        .map_err(StorageError::from)
    }

    /// Look up a device's current `pubkey_fp`. Returns an empty string when
    /// the device has never attested (column default). `Err(NotFound)` when
    /// the device id itself doesn't exist.
    pub async fn get_device_pubkey_fp(&self, device_id: &str) -> Result<String, StorageError> {
        let row = sqlx::query("SELECT pubkey_fp FROM devices WHERE id = ?")
            .bind(device_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StorageError::NotFound)?;
        Ok(row.try_get(0)?)
    }

    /// Update a device's `pubkey_fp` under the §6.8 rate limit. On success,
    /// appends a non-bypass row to `pubkey_fp_change_log` so the next
    /// rotation within 24 h will be rejected unless a bypass is granted.
    ///
    /// Semantics preserved from the old SQLite trigger, verbatim:
    /// - the limit only applies when the fingerprint actually *changes*
    ///   (`NEW.pubkey_fp != OLD.pubkey_fp`);
    /// - rejection requires a non-bypass log row for this `(user_id,
    ///   device_id)` within the window AND no bypass row within the window;
    /// - a rejected rotation fails atomically — the fingerprint is unchanged
    ///   and nothing is logged — and maps to `StorageError::RateLimited`
    ///   (HTTP 429 upstream).
    pub async fn update_device_pubkey_fp(
        &self,
        user_id: &str,
        device_id: &str,
        new_fp: &str,
    ) -> Result<(), StorageError> {
        let now = Utc::now().timestamp();
        let mut tx = self.pool.begin().await?;

        // Serialize concurrent rotations of the same device; also verifies
        // ownership (id + user_id) the way the old UPDATE's WHERE clause did.
        let row =
            sqlx::query("SELECT pubkey_fp FROM devices WHERE id = ? AND user_id = ? FOR UPDATE")
                .bind(device_id)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(device_row) = row else {
            return Err(StorageError::NotFound);
        };
        let current_fp: String = device_row.try_get(0)?;

        if current_fp != new_fp {
            let window_start = now - FP_ROTATION_WINDOW_SECS;
            let bypass: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pubkey_fp_change_log \
                 WHERE user_id = ? AND device_id = ? AND allowed_bypass = 1 AND changed_at >= ?",
            )
            .bind(user_id)
            .bind(device_id)
            .bind(window_start)
            .fetch_one(&mut *tx)
            .await?;
            let non_bypass: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pubkey_fp_change_log \
                 WHERE user_id = ? AND device_id = ? AND allowed_bypass = 0 AND changed_at >= ?",
            )
            .bind(user_id)
            .bind(device_id)
            .bind(window_start)
            .fetch_one(&mut *tx)
            .await?;
            if bypass == 0 && non_bypass > 0 {
                // Roll back (tx drops): fingerprint stays unchanged.
                return Err(StorageError::RateLimited);
            }
        }

        let res = sqlx::query("UPDATE devices SET pubkey_fp = ? WHERE id = ? AND user_id = ?")
            .bind(new_fp)
            .bind(device_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        sqlx::query(
            "INSERT INTO pubkey_fp_change_log (user_id, device_id, changed_at, allowed_bypass) \
             VALUES (?, ?, ?, 0)",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    async fn new_store() -> (Store, crate::test_support::TestDb) {
        crate::test_support::test_store().await
    }

    async fn seed_device(store: &Store, id: &str, user_id: &str) {
        let now = Utc::now();
        store
            .create_device(&crate::test_support::device(id, user_id, now))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn schema_has_pubkey_fp_and_change_log() {
        let (store, _db) = new_store().await;
        // The old SQLite trigger is gone; the enforcement moved into
        // update_device_pubkey_fp. What must exist: the column and the table.
        let fp = store.get_device_pubkey_fp("no-such-device").await;
        assert!(matches!(fp, Err(StorageError::NotFound)));
        let _ = store.count_fp_changes_since("u", "d", 0).await.unwrap();
    }

    #[tokio::test]
    async fn first_change_within_window_is_allowed() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        store
            .update_device_pubkey_fp("u1", "d1", "fp_new_1")
            .await
            .unwrap();
        assert_eq!(store.get_device_pubkey_fp("d1").await.unwrap(), "fp_new_1");
    }

    #[tokio::test]
    async fn second_change_within_24h_is_rejected() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        let now = Utc::now().timestamp();
        store
            .log_fp_change("u1", "d1", false, now - 3600)
            .await
            .unwrap();

        let err = store
            .update_device_pubkey_fp("u1", "d1", "fp_new_2")
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::RateLimited),
            "expected RateLimited, got {err:?}"
        );
    }

    #[tokio::test]
    async fn change_after_window_passes_is_allowed() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        let now = Utc::now().timestamp();
        // Prior change is 2 days old — outside the 24h window
        store
            .log_fp_change("u1", "d1", false, now - 172_800)
            .await
            .unwrap();

        store
            .update_device_pubkey_fp("u1", "d1", "fp_new_2")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn bypass_row_grants_rotation_within_window() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        let now = Utc::now().timestamp();
        store
            .log_fp_change("u1", "d1", false, now - 3600)
            .await
            .unwrap();
        store
            .log_fp_change("u1", "d1", true, now - 1800)
            .await
            .unwrap();

        store
            .update_device_pubkey_fp("u1", "d1", "fp_bypassed")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn same_fingerprint_update_is_not_limited() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        let now = Utc::now().timestamp();
        store
            .log_fp_change("u1", "d1", false, now - 3600)
            .await
            .unwrap();

        // Re-attesting the SAME fingerprint: the trigger would not have fired
        // (NEW == OLD), so the plain update must succeed.
        store.update_device_pubkey_fp("u1", "d1", "").await.unwrap();
    }

    #[tokio::test]
    async fn rejection_maps_to_rate_limit_and_leaves_fp_unchanged() {
        let (store, _db) = new_store().await;
        seed_device(&store, "d1", "u1").await;
        let now = Utc::now().timestamp();
        // Non-bypass row within 24h, no active bypass -> must be rejected.
        store
            .log_fp_change("u1", "d1", false, now - 3600)
            .await
            .unwrap();

        let err = store
            .update_device_pubkey_fp("u1", "d1", "fp_blocked")
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::RateLimited),
            "expected RateLimited, got {err:?}"
        );

        // Fingerprint must not have changed.
        assert_eq!(
            store.get_device_pubkey_fp("d1").await.unwrap(),
            "",
            "fingerprint must be unchanged on rejection"
        );
    }

    #[tokio::test]
    async fn missing_device_returns_not_found() {
        let (store, _db) = new_store().await;
        let err = store
            .update_device_pubkey_fp("u_ghost", "d_ghost", "fp_x")
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::NotFound),
            "expected NotFound, got {err:?}"
        );
    }
}

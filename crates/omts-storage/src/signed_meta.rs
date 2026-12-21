//! CRUD for the `signed_meta` MySQL table.
//! Spec: (archived specs, see git history) §6.2.

use crate::{StorageError, Store};
use sqlx::Row;

/// A stored signed-meta row. Column order matches struct field order (project convention).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedMetaRow {
    pub scope: String,
    pub scope_id: String,
    pub field: String,
    pub value: Vec<u8>,
    pub rev: u64,
    pub issued_at: i64,
    pub signer_fp: String,
    pub sig: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpsertOutcome {
    Inserted,
    Updated,
    StaleRev { stored_rev: u64 },
}

impl Store {
    /// Upsert a signed-meta row only if `new.rev > stored.rev`. Returns the outcome;
    /// on `StaleRev`, the caller echoes the stored row so the browser can reconcile.
    ///
    /// Concurrency: the row is locked with `SELECT … FOR UPDATE` inside one
    /// transaction, so the classification below cannot race; the `IF` guards on
    /// the `INSERT … ON DUPLICATE KEY UPDATE` keep the write itself monotonic
    /// even if a concurrent first-insert slips past the lock (a missing row
    /// cannot be locked), in which case rows_affected = 2 (updated) still
    /// classifies it as `Updated`.
    ///
    /// Outcome detection deliberately does NOT rely on ODKU rows_affected
    /// alone: sqlx negotiates `CLIENT_FOUND_ROWS`, under which MySQL reports
    /// matched rows — 1 for a fresh insert AND 1 for a no-op "row set to its
    /// current values" — so the two are indistinguishable from the OK packet.
    /// The locked pre-read of `rev` decides instead.
    pub async fn signed_meta_upsert_if_newer(
        &self,
        row: &SignedMetaRow,
    ) -> Result<UpsertOutcome, StorageError> {
        let mut tx = self.pool.begin().await?;
        let existing_rev: Option<i64> = sqlx::query_scalar(
            "SELECT rev FROM signed_meta WHERE scope = ? AND scope_id = ? AND field = ? FOR UPDATE",
        )
        .bind(&row.scope)
        .bind(&row.scope_id)
        .bind(&row.field)
        .fetch_optional(&mut *tx)
        .await?;
        if existing_rev.is_some_and(|stored| stored >= row.rev as i64) {
            // Nothing to write (older or equal replay) — release the lock.
            tx.rollback().await?;
            return Ok(UpsertOutcome::StaleRev {
                stored_rev: existing_rev.unwrap() as u64,
            });
        }
        // Bare column refs in the update list would be ambiguous against the
        // `new` row alias (MySQL error 1052) — qualify with the table name.
        //
        // ORDER MATTERS: MySQL evaluates ODKU assignments left-to-right and the
        // RHS of each assignment sees values already assigned earlier in the
        // same statement. `rev` therefore MUST be assigned LAST — if it ran
        // first, every later `IF(new.rev > signed_meta.rev, …)` guard would
        // compare against the just-updated rev (`new.rev > new.rev` == false)
        // and issued_at/signer_fp/sig would silently keep their OLD values,
        // freezing a stale signature into the row (browser verification then
        // fails forever; observed in prod 2026-08-31, session 258da2c4).
        let res = sqlx::query(
            "INSERT INTO signed_meta (scope, scope_id, field, value, rev, issued_at, signer_fp, sig) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) AS new \
             ON DUPLICATE KEY UPDATE \
                 value = IF(new.rev > signed_meta.rev, new.value, signed_meta.value), \
                 issued_at = IF(new.rev > signed_meta.rev, new.issued_at, signed_meta.issued_at), \
                 signer_fp = IF(new.rev > signed_meta.rev, new.signer_fp, signed_meta.signer_fp), \
                 sig = IF(new.rev > signed_meta.rev, new.sig, signed_meta.sig), \
                 rev = IF(new.rev > signed_meta.rev, new.rev, signed_meta.rev)",
        )
        .bind(&row.scope)
        .bind(&row.scope_id)
        .bind(&row.field)
        .bind(&row.value)
        .bind(row.rev as i64)
        .bind(row.issued_at)
        .bind(&row.signer_fp)
        .bind(&row.sig)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match existing_rev {
            // The row existed with an older rev and we held its lock.
            Some(_) => UpsertOutcome::Updated,
            // rows_affected = 2 means the INSERT took the duplicate-key path:
            // a concurrent writer won the first insert; ours was an update.
            None if res.rows_affected() == 2 => UpsertOutcome::Updated,
            None => UpsertOutcome::Inserted,
        })
    }

    pub async fn signed_meta_get(
        &self,
        scope: &str,
        scope_id: &str,
        field: &str,
    ) -> Result<Option<SignedMetaRow>, StorageError> {
        let row = sqlx::query(
            "SELECT scope, scope_id, field, value, rev, issued_at, signer_fp, sig \
             FROM signed_meta WHERE scope = ? AND scope_id = ? AND field = ?",
        )
        .bind(scope)
        .bind(scope_id)
        .bind(field)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| map_signed_meta_row(&r))
        .transpose()?;
        Ok(row)
    }

    /// List handlers fetch names for an entire page in bounded batches.
    pub async fn signed_meta_get_many(
        &self,
        scope: &str,
        scope_ids: &[String],
        field: &str,
    ) -> Result<std::collections::HashMap<String, SignedMetaRow>, StorageError> {
        let mut out = std::collections::HashMap::new();
        for ids in scope_ids.chunks(1000) {
            let mut query = sqlx::QueryBuilder::<sqlx::MySql>::new(
                "SELECT scope, scope_id, field, value, rev, issued_at, signer_fp, sig \
                 FROM signed_meta WHERE scope = ",
            );
            query
                .push_bind(scope)
                .push(" AND field = ")
                .push_bind(field)
                .push(" AND scope_id IN (");
            let mut separated = query.separated(", ");
            for id in ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            for row in query.build().fetch_all(&self.pool).await? {
                let row = map_signed_meta_row(&row)?;
                out.insert(row.scope_id.clone(), row);
            }
        }
        Ok(out)
    }

    /// Insert a legacy sentinel row. Marker: `signer_fp = ""` and `sig = []`.
    /// The browser surfaces these as `legacy, unverified` until the first
    /// omtc sweep-sign pass replaces them (rev increments to 1+).
    /// Idempotent — a legacy row that already exists is left alone.
    pub async fn signed_meta_backfill_legacy(
        &self,
        scope: &str,
        scope_id: &str,
        field: &str,
        value: &[u8],
    ) -> Result<(), StorageError> {
        // No `AS new` alias here (nothing references the VALUES row), so the
        // no-op assignment `scope = scope` is unambiguous.
        sqlx::query(
            "INSERT INTO signed_meta (scope, scope_id, field, value, rev, issued_at, signer_fp, sig) \
             VALUES (?, ?, ?, ?, 0, 0, '', ?) \
             ON DUPLICATE KEY UPDATE scope = scope",
        )
        .bind(scope)
        .bind(scope_id)
        .bind(field)
        .bind(value)
        .bind(Vec::<u8>::new())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Return all rows for a scope (optionally filtered by scope_id).
    pub async fn signed_meta_list_scope(
        &self,
        scope: &str,
        scope_id: Option<&str>,
    ) -> Result<Vec<SignedMetaRow>, StorageError> {
        match scope_id {
            Some(sid) => {
                let rows = sqlx::query(
                    "SELECT scope, scope_id, field, value, rev, issued_at, signer_fp, sig \
                     FROM signed_meta WHERE scope = ? AND scope_id = ? ORDER BY scope_id, field",
                )
                .bind(scope)
                .bind(sid)
                .fetch_all(&self.pool)
                .await?;
                rows.iter()
                    .map(map_signed_meta_row)
                    .collect::<sqlx::Result<Vec<_>>>()
                    .map_err(Into::into)
            }
            None => {
                let rows = sqlx::query(
                    "SELECT scope, scope_id, field, value, rev, issued_at, signer_fp, sig \
                     FROM signed_meta WHERE scope = ? ORDER BY scope_id, field",
                )
                .bind(scope)
                .fetch_all(&self.pool)
                .await?;
                rows.iter()
                    .map(map_signed_meta_row)
                    .collect::<sqlx::Result<Vec<_>>>()
                    .map_err(Into::into)
            }
        }
    }

    /// Return signed-meta rows visible to `user_id`.
    ///
    /// `device` rows are scoped through `devices.user_id`; `session` rows are
    /// scoped through `terminal_sessions.user_id`. Unknown scopes have no
    /// owner table and are therefore not user-visible through this helper.
    pub async fn signed_meta_list_scope_for_user(
        &self,
        user_id: &str,
        scope: &str,
        scope_id: Option<&str>,
    ) -> Result<Vec<SignedMetaRow>, StorageError> {
        if !matches!(scope, "device" | "session") {
            return Ok(Vec::new());
        }
        // Two owner tables × (all rows | one scope_id) = four literal queries.
        let (sql, bind_scope_id) = match (scope, scope_id) {
            ("device", Some(_)) => (
                "SELECT sm.scope, sm.scope_id, sm.field, sm.value, sm.rev, sm.issued_at, sm.signer_fp, sm.sig \
                 FROM signed_meta sm JOIN devices d ON d.id = sm.scope_id \
                 WHERE sm.scope = ? AND d.user_id = ? AND sm.scope_id = ? \
                 ORDER BY sm.scope_id, sm.field",
                true,
            ),
            ("device", None) => (
                "SELECT sm.scope, sm.scope_id, sm.field, sm.value, sm.rev, sm.issued_at, sm.signer_fp, sm.sig \
                 FROM signed_meta sm JOIN devices d ON d.id = sm.scope_id \
                 WHERE sm.scope = ? AND d.user_id = ? \
                 ORDER BY sm.scope_id, sm.field",
                false,
            ),
            ("session", Some(_)) => (
                "SELECT sm.scope, sm.scope_id, sm.field, sm.value, sm.rev, sm.issued_at, sm.signer_fp, sm.sig \
                 FROM signed_meta sm JOIN terminal_sessions ts ON ts.id = sm.scope_id \
                 WHERE sm.scope = ? AND ts.user_id = ? AND sm.scope_id = ? \
                 ORDER BY sm.scope_id, sm.field",
                true,
            ),
            ("session", None) => (
                "SELECT sm.scope, sm.scope_id, sm.field, sm.value, sm.rev, sm.issued_at, sm.signer_fp, sm.sig \
                 FROM signed_meta sm JOIN terminal_sessions ts ON ts.id = sm.scope_id \
                 WHERE sm.scope = ? AND ts.user_id = ? \
                 ORDER BY sm.scope_id, sm.field",
                false,
            ),
            _ => unreachable!("scope checked above"),
        };
        let mut q = sqlx::query(sql).bind(scope).bind(user_id);
        if bind_scope_id {
            q = q.bind(scope_id.unwrap());
        }
        let rows = q.fetch_all(&self.pool).await?;
        rows.iter()
            .map(map_signed_meta_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

fn map_signed_meta_row(r: &sqlx::mysql::MySqlRow) -> sqlx::Result<SignedMetaRow> {
    Ok(SignedMetaRow {
        scope: r.try_get(0)?,
        scope_id: r.try_get(1)?,
        field: r.try_get(2)?,
        value: r.try_get(3)?,
        rev: r.try_get::<i64, _>(4)? as u64,
        issued_at: r.try_get(5)?,
        signer_fp: r.try_get(6)?,
        sig: r.try_get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use omt_common::models::Device;

    async fn mk_store() -> (Store, crate::test_support::TestDb) {
        crate::test_support::test_store().await
    }

    fn mk_row(scope_id: &str, field: &str, value: &[u8], rev: u64) -> SignedMetaRow {
        SignedMetaRow {
            scope: "session".into(),
            scope_id: scope_id.into(),
            field: field.into(),
            value: value.to_vec(),
            rev,
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:abcd".into(),
            sig: vec![0u8; 64],
        }
    }

    #[tokio::test]
    async fn issue11_signed_meta_batch_preserves_scope_field_and_missing_rows() {
        let (store, _db) = mk_store().await;
        for row in [
            mk_row("s0", "name", b"one", 1),
            mk_row("s1001", "name", b"two", 2),
            mk_row("s0", "other", b"excluded", 3),
        ] {
            store.signed_meta_upsert_if_newer(&row).await.unwrap();
        }
        let ids = (0..1002).map(|n| format!("s{n}")).collect::<Vec<_>>();
        let names = store
            .signed_meta_get_many("session", &ids, "name")
            .await
            .unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names["s0"], mk_row("s0", "name", b"one", 1));
        assert_eq!(names["s1001"], mk_row("s1001", "name", b"two", 2));
        assert!(store
            .signed_meta_get_many("device", &ids, "name")
            .await
            .unwrap()
            .is_empty());
        assert!(store
            .signed_meta_get_many("session", &[], "name")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn insert_then_get() {
        let (store, _db) = mk_store().await;
        let row = mk_row("s1", "name", b"prod-db", 1);
        assert_eq!(
            store.signed_meta_upsert_if_newer(&row).await.unwrap(),
            UpsertOutcome::Inserted
        );
        let got = store
            .signed_meta_get("session", "s1", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, row);
    }

    #[tokio::test]
    async fn upsert_rejects_stale_rev() {
        let (store, _db) = mk_store().await;
        store
            .signed_meta_upsert_if_newer(&mk_row("s1", "name", b"v1", 5))
            .await
            .unwrap();

        // Attempt to replay an older rev
        let stale = mk_row("s1", "name", b"v0-replay", 4);
        match store.signed_meta_upsert_if_newer(&stale).await.unwrap() {
            UpsertOutcome::StaleRev { stored_rev } => assert_eq!(stored_rev, 5),
            other => panic!("expected StaleRev, got {:?}", other),
        }

        // Stored value unchanged
        let got = store
            .signed_meta_get("session", "s1", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.value, b"v1");
    }

    #[tokio::test]
    async fn upsert_rejects_equal_rev() {
        let (store, _db) = mk_store().await;
        store
            .signed_meta_upsert_if_newer(&mk_row("s1", "name", b"v1", 5))
            .await
            .unwrap();
        let equal = mk_row("s1", "name", b"v2", 5);
        assert!(matches!(
            store.signed_meta_upsert_if_newer(&equal).await.unwrap(),
            UpsertOutcome::StaleRev { stored_rev: 5 }
        ));
    }

    /// Regression gate (prod 2026-08-31, session 258da2c4 "omt-x"): a rev-bump
    /// UPDATE must replace value/issued_at/signer_fp/sig/rev TOGETHER. MySQL
    /// ODKU evaluates assignments left-to-right, so `rev` must be assigned
    /// last — with `rev` first, the later IF() guards compared against the
    /// already-updated rev and the old signature/issued_at were frozen into
    /// the row, making every rename permanently unverifiable in the browser.
    #[tokio::test]
    async fn upsert_update_replaces_all_columns_together() {
        let (store, _db) = mk_store().await;
        let first = SignedMetaRow {
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:old".into(),
            sig: vec![0xAA; 64],
            ..mk_row("s1", "name", b"old-name", 3)
        };
        assert_eq!(
            store.signed_meta_upsert_if_newer(&first).await.unwrap(),
            UpsertOutcome::Inserted
        );

        let second = SignedMetaRow {
            issued_at: 1_700_000_123_456,
            signer_fp: "SHA256:new".into(),
            sig: vec![0xBB; 64],
            ..mk_row("s1", "name", b"new-name", 4)
        };
        assert_eq!(
            store.signed_meta_upsert_if_newer(&second).await.unwrap(),
            UpsertOutcome::Updated
        );

        let got = store
            .signed_meta_get("session", "s1", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.value, b"new-name");
        assert_eq!(got.rev, 4);
        assert_eq!(
            got.issued_at, 1_700_000_123_456,
            "issued_at must follow the new entry"
        );
        assert_eq!(
            got.signer_fp, "SHA256:new",
            "signer_fp must follow the new entry"
        );
        assert_eq!(got.sig, vec![0xBB; 64], "sig must follow the new entry");
    }

    /// Equal-rev rows are rejected before the statement runs; the stored row
    /// must keep ALL its columns, not just value/rev.
    #[tokio::test]
    async fn upsert_equal_rev_leaves_every_column_untouched() {
        let (store, _db) = mk_store().await;
        let first = SignedMetaRow {
            issued_at: 1_700_000_000_000,
            signer_fp: "SHA256:old".into(),
            sig: vec![0xAA; 64],
            ..mk_row("s1", "name", b"old-name", 5)
        };
        store.signed_meta_upsert_if_newer(&first).await.unwrap();

        let equal = SignedMetaRow {
            issued_at: 1_700_000_123_456,
            signer_fp: "SHA256:new".into(),
            sig: vec![0xBB; 64],
            ..mk_row("s1", "name", b"new-name", 5)
        };
        assert!(matches!(
            store.signed_meta_upsert_if_newer(&equal).await.unwrap(),
            UpsertOutcome::StaleRev { stored_rev: 5 }
        ));

        let got = store
            .signed_meta_get("session", "s1", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.value, b"old-name");
        assert_eq!(got.rev, 5);
        assert_eq!(got.issued_at, 1_700_000_000_000);
        assert_eq!(got.signer_fp, "SHA256:old");
        assert_eq!(got.sig, vec![0xAA; 64]);
    }

    #[tokio::test]
    async fn upsert_accepts_newer_rev() {
        let (store, _db) = mk_store().await;
        store
            .signed_meta_upsert_if_newer(&mk_row("s1", "name", b"v1", 1))
            .await
            .unwrap();
        assert_eq!(
            store
                .signed_meta_upsert_if_newer(&mk_row("s1", "name", b"v2", 2))
                .await
                .unwrap(),
            UpsertOutcome::Updated
        );
        let got = store
            .signed_meta_get("session", "s1", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.value, b"v2");
        assert_eq!(got.rev, 2);
    }

    #[tokio::test]
    async fn backfill_inserts_sentinel_rows_with_empty_signer_fp() {
        let (store, _db) = mk_store().await;
        store
            .signed_meta_backfill_legacy("session", "s-old", "name", b"legacy-name")
            .await
            .unwrap();
        let got = store
            .signed_meta_get("session", "s-old", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            got.rev, 0,
            "legacy sentinel MUST use rev=0 so first omtc sign wins"
        );
        assert_eq!(got.signer_fp, "", "empty signer_fp is the legacy marker");
        assert!(got.sig.is_empty(), "empty sig is the legacy marker");

        // Idempotent: second call doesn't overwrite
        store
            .signed_meta_backfill_legacy("session", "s-old", "name", b"different-value")
            .await
            .unwrap();
        let got2 = store
            .signed_meta_get("session", "s-old", "name")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got2.value, b"legacy-name", "backfill must be idempotent");
    }

    #[tokio::test]
    async fn list_scope_returns_all_rows() {
        let (store, _db) = mk_store().await;
        store
            .signed_meta_upsert_if_newer(&mk_row("s1", "name", b"a", 1))
            .await
            .unwrap();
        store
            .signed_meta_upsert_if_newer(&mk_row("s1", "note", b"b", 1))
            .await
            .unwrap();
        store
            .signed_meta_upsert_if_newer(&mk_row("s2", "name", b"c", 1))
            .await
            .unwrap();

        let all = store.signed_meta_list_scope("session", None).await.unwrap();
        assert_eq!(all.len(), 3);
        let only_s1 = store
            .signed_meta_list_scope("session", Some("s1"))
            .await
            .unwrap();
        assert_eq!(only_s1.len(), 2);
    }

    #[tokio::test]
    async fn list_scope_for_user_filters_session_and_device_owners() {
        let (store, _db) = mk_store().await;
        let now = Utc::now();
        for (user_id, device_id, session_id) in
            [("user-a", "dev-a", "sess-a"), ("user-b", "dev-b", "sess-b")]
        {
            store
                .create_device(&Device {
                    registration_token_hash: format!("reg-{device_id}"),
                    device_token_hash: format!("tok-{device_id}"),
                    ..crate::test_support::device(device_id, user_id, now)
                })
                .await
                .unwrap();
            store
                .create_terminal_session(&crate::test_support::session(
                    session_id, user_id, device_id, now,
                ))
                .await
                .unwrap();
        }

        let mut dev_a = mk_row("dev-a", "name", b"device-a", 1);
        dev_a.scope = "device".into();
        let mut dev_b = mk_row("dev-b", "name", b"device-b", 1);
        dev_b.scope = "device".into();
        store.signed_meta_upsert_if_newer(&dev_a).await.unwrap();
        store.signed_meta_upsert_if_newer(&dev_b).await.unwrap();
        store
            .signed_meta_upsert_if_newer(&mk_row("sess-a", "name", b"session-a", 1))
            .await
            .unwrap();
        store
            .signed_meta_upsert_if_newer(&mk_row("sess-b", "name", b"session-b", 1))
            .await
            .unwrap();

        let devices = store
            .signed_meta_list_scope_for_user("user-a", "device", None)
            .await
            .unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].scope_id, "dev-a");

        let sessions = store
            .signed_meta_list_scope_for_user("user-a", "session", None)
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].scope_id, "sess-a");

        let forbidden = store
            .signed_meta_list_scope_for_user("user-a", "session", Some("sess-b"))
            .await
            .unwrap();
        assert!(forbidden.is_empty());
    }
}

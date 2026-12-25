//! MySQL-backed store for omts (sqlx, async pool). Design baseline:
//! `docs/contracts/multi-node.md` §12 (Phase 1); tracking issue #197.
//!
//! All methods are async and run against a shared connection pool;
//! multi-statement sequences that used to rely on the old single-connection
//! SQLite mutex are explicit transactions now. Startup migrations serialize
//! across processes with a per-database lock — the lock MUST be held on
//! the same connection that executes the DDL.
//!
//! Rules for anyone editing this crate:
//! - SQL strings are literals (sqlx 0.9 `SqlSafeStr` discipline — no
//!   `format!`-built SQL); the rare dynamic identifier (test database names)
//!   goes through `AssertSqlSafe` with a justification comment.
//! - Never call a public `Store` method from inside a transaction — the nested
//!   call would take a second pooled connection and break atomicity. Inline
//!   the statements instead.
//! - Column order in SELECT literals must match the `map_*_row` indices
//!   (project convention: column order matches struct field order).

use chrono::{DateTime, NaiveDateTime, Utc};
use omt_common::models::*;
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow};
use sqlx::{Connection, MySql, QueryBuilder, Row};
use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;

/// Issue #182: pending-device registration tokens mint device credentials and
/// must not live forever. Matches the 1h expiry of the registration_tokens
/// table path.
const PENDING_REG_TOKEN_TTL_SECS: i64 = 3600;

pub mod multi_node;
pub mod peers;
pub mod signed_meta;
pub mod test_support;
pub mod tofu_rate_limit;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("mysql error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("not found")]
    NotFound,
    #[error("query failed: {0}")]
    QueryFailed(String),
    #[error("rate limited (§6.8 TOFU fingerprint-rotation)")]
    RateLimited,
    /// The operation would leave the instance without an active admin
    /// (#215-3). Guarded inside the reducing transaction — see
    /// `guard_admin_reduction_tx`.
    #[error("refusing to remove the last active admin")]
    LastActiveAdmin,
    /// Multi-node rolling upgrade gate: at least one live peer node still
    /// runs an older version that does not enforce `catalog_on_device`.
    #[error("cluster rolling upgrade in progress")]
    ClusterUpgradeInProgress,
}

impl StorageError {
    /// True when the error is a UNIQUE-constraint violation. Callers map
    /// this to 409-style "already exists" responses — never match on the
    /// error text: SQLite said "UNIQUE constraint failed" but MySQL says
    /// "Duplicate entry" (review P0-1, #197).
    pub fn is_unique_violation(&self) -> bool {
        match self {
            StorageError::Db(sqlx::Error::Database(db)) => {
                db.kind() == sqlx::error::ErrorKind::UniqueViolation
            }
            _ => false,
        }
    }
}

/// Outcome of [`Store::create_user_oauth_link_if_provider_and_auth_current`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkWriteOutcome {
    /// The binding row was committed.
    Linked,
    /// The provider no longer exists or is disabled.
    ProviderUnavailable,
    /// The user is not active at the expected `auth_version`.
    SessionRevoked,
}

/// Outcome of [`Store::update_account_direct_device`].
#[derive(Debug, Clone)]
pub enum AccountDirectDeviceUpdate {
    Updated(omt_common::models::AccountDirectDevice),
    NotFound,
    Conflict,
}

#[derive(Clone)]
pub struct Store {
    pool: MySqlPool,
    /// Test-only fault injection (armed by
    /// [`test_support::test_store_with_list_by_device_fault`]); `None` in
    /// production. Governs `list_terminal_sessions_by_device` so the omts
    /// reconcile read-failure guard can be exercised end to end.
    list_by_device_fault: Option<std::sync::Arc<test_support::ListByDeviceFault>>,
}

fn to_db(dt: &DateTime<Utc>) -> NaiveDateTime {
    dt.naive_utc()
}

fn from_db(ndt: NaiveDateTime) -> DateTime<Utc> {
    DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc)
}

fn get_dt(row: &MySqlRow, i: usize) -> sqlx::Result<DateTime<Utc>> {
    row.try_get::<NaiveDateTime, _>(i).map(from_db)
}

fn get_opt_dt(row: &MySqlRow, i: usize) -> sqlx::Result<Option<DateTime<Utc>>> {
    Ok(row.try_get::<Option<NaiveDateTime>, _>(i)?.map(from_db))
}

/// A token can identify a device even after its account disappears.
pub struct DeviceAccess {
    pub id: String,
    pub user_id: String,
    pub status: String,
    pub owner_status: Option<String>,
    pub device_token_hash: String,
}

#[derive(serde::Serialize)]
pub struct ListedDevice {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub registered_ip: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub client_version: String,
    pub client_os: String,
    pub catalog_on_device: bool,
}

pub struct ListedSession {
    pub session: TerminalSession,
    /// Absent when the device is missing or belongs to a different account.
    pub device_name: Option<String>,
    pub client_os: String,
}

/// Fields used to revalidate sessions and P2P grants. Credential hashes,
/// TOTP secrets and profile data stay out of these high-frequency reads.
pub struct UserAccess {
    pub id: String,
    pub username: String,
    pub role: String,
    pub status: String,
    pub auth_version: u64,
    pub p2p_relay_deny: bool,
}

impl UserAccess {
    pub fn matches_session(&self, role: &str, auth_version: u64) -> bool {
        self.status == "active" && self.role == role && self.auth_version == auth_version
    }
}

/// Outcome of a completed authentication reaching the login-finish
/// step (#28). `recovered` marks an auto-disabled account that this
/// login just brought back to active.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // two variants; Rejected carries nothing — boxing buys nothing
pub enum CompleteLoginOutcome {
    /// `recovered_disabled_at` is the auto-disable timestamp observed
    /// BEFORE recovery (#28): the recovery-hint snapshot needs it (the
    /// returned user already has the column cleared).
    Allowed {
        user: User,
        recovered: bool,
        recovered_disabled_at: Option<DateTime<Utc>>,
    },
    Rejected,
}

/// Per-table deletions reported in the response and the anonymized audit record.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct DeleteUserStats {
    pub users: u64,
    pub devices: u64,
    pub terminal_sessions: u64,
    pub device_tokens: u64,
    pub signed_meta: u64,
    pub oauth_states: u64,
    pub user_prefs: u64,
    pub user_oauth_links: u64,
    pub trusted_devices: u64,
    pub login_tickets: u64,
    pub registration_tokens: u64,
    pub setup_tokens: u64,
    pub setup_sessions: u64,
    pub pubkey_fp_change_log: u64,
    pub audit_log: u64,
    pub user_peers: u64,
    pub user_peer_lan_keys: u64,
    pub peer_pop_nonces: u64,
}

/// Final-admin guard for any transaction about to reduce the active-admin
/// set (account deletion, demotion, deactivation — #215-3). Locks the
/// active-admin rows FOR UPDATE so concurrent reductions serialize, and
/// refuses when removing `target_user_id` would leave zero active admins.
///
/// Both lock orderings used by the reduction paths are "admin set first,
/// target row second": this guard runs before the target's UPDATE/DELETE in
/// every caller, so InnoDB never needs deadlock-retry roulette between them
/// (codex r2: a delete committed while a demotion waits on its row lock must
/// not let the queued demotion land at zero admins — the demotion's own
/// in-transaction guard recount refuses it instead).
async fn guard_admin_reduction_tx(
    tx: &mut sqlx::Transaction<'_, MySql>,
    target_user_id: &str,
) -> Result<(), StorageError> {
    let active_admins: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM users WHERE role = 'admin' AND status = 'active' FOR UPDATE",
    )
    .fetch_all(&mut **tx)
    .await?;
    let target_is_active_admin = active_admins.iter().any(|id| id == target_user_id);
    if target_is_active_admin && active_admins.len() <= 1 {
        return Err(StorageError::LastActiveAdmin);
    }
    Ok(())
}

impl Store {
    /// Connect to MySQL (dsn like `mysql://user:pass@host:3306/dbname`),
    /// pin the session time zone to UTC, and run migrations.
    pub async fn connect(dsn: &str) -> Result<Self, StorageError> {
        let options = MySqlConnectOptions::from_str(dsn)
            .map_err(|e| StorageError::QueryFailed(format!("invalid db-url: {e}")))?;
        Self::connect_with(options).await
    }

    /// Same as [`Store::connect`] but takes pre-built connect options
    /// (used by the test helper and the importer to avoid string-DSN quoting).
    pub async fn connect_with(mut options: MySqlConnectOptions) -> Result<Self, StorageError> {
        options = options.charset("utf8mb4");
        let pool = Self::connect_pool(&options).await?;
        Self::migrate(&options).await?;
        Ok(Self {
            pool,
            list_by_device_fault: None,
        })
    }

    /// Connect to an already-migrated schema (used by pooled test databases
    /// in `test_support` to avoid re-running full DDL/metadata probes per test).
    pub(crate) async fn connect_without_migrate(
        mut options: MySqlConnectOptions,
    ) -> Result<Self, StorageError> {
        options = options.charset("utf8mb4");
        let pool = Self::connect_pool(&options).await?;
        Ok(Self {
            pool,
            list_by_device_fault: None,
        })
    }

    async fn connect_pool(options: &MySqlConnectOptions) -> Result<MySqlPool, StorageError> {
        MySqlPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::query("SET time_zone = '+00:00'")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options.clone())
            .await
            .map_err(Into::into)
    }

    /// Direct pool access for the one-time importer and admin tooling.
    /// Normal callers should use the `Store` methods.
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    // A cancelled migration must release its per-database lock, never return
    // the lock-owning socket to the pool.
    async fn migrate(options: &MySqlConnectOptions) -> Result<(), StorageError> {
        let mut conn = sqlx::mysql::MySqlConnection::connect_with(options).await?;
        sqlx::query("SET time_zone = '+00:00'")
            .execute(&mut conn)
            .await?;
        let locked: i64 =
            sqlx::query_scalar("SELECT GET_LOCK(CONCAT('omts_schema_', DATABASE()), 60)")
                .fetch_one(&mut conn)
                .await?;
        if locked != 1 {
            return Err(StorageError::QueryFailed(
                "timed out acquiring the schema migration lock".into(),
            ));
        }
        let result = Self::migrate_locked(&mut conn).await;
        // Release even when the migration body failed (dropping the
        // dedicated connection releases the lock too; be explicit anyway).
        let _: Result<i64, _> =
            sqlx::query_scalar("SELECT RELEASE_LOCK(CONCAT('omts_schema_', DATABASE()))")
                .fetch_one(&mut conn)
                .await;
        result
    }

    async fn migrate_locked(conn: &mut sqlx::mysql::MySqlConnection) -> Result<(), StorageError> {
        for &stmt in SCHEMA_STATEMENTS {
            sqlx::raw_sql(stmt).execute(&mut *conn).await?;
        }

        // The schema lock keeps both catalog snapshots valid throughout this migration.
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT table_name, column_name FROM information_schema.columns \
             WHERE table_schema = DATABASE() AND table_name IN \
             ('devices', 'device_connections', 'terminal_sessions', 'users', 'oauth_providers', 'account_direct_devices')",
        )
        .fetch_all(&mut *conn)
        .await?;
        macro_rules! add_column {
            ($table:ident, $column:ident, $definition:literal) => {{
                let missing = !columns.iter().any(|(table, column)| {
                    table == stringify!($table) && column.eq_ignore_ascii_case(stringify!($column))
                });
                if missing {
                    sqlx::query(concat!(
                        "ALTER TABLE ",
                        stringify!($table),
                        " ADD COLUMN ",
                        stringify!($column),
                        " ",
                        $definition
                    ))
                    .execute(&mut *conn)
                    .await?;
                }
                missing
            }};
        }
        add_column!(
            device_connections,
            device_relay,
            "BOOLEAN NOT NULL DEFAULT FALSE"
        );
        add_column!(devices, catalog_on_device, "BOOLEAN NOT NULL DEFAULT FALSE");
        add_column!(devices, connection_epoch, "BIGINT NOT NULL DEFAULT 0");
        // DDL commits independently: replay this step even when a prior
        // process exited after ADD COLUMN but before backfill. Never lower
        // the durable counter, and keep claim's device -> connection order.
        sqlx::query(
            "UPDATE devices d STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
             SET d.connection_epoch = GREATEST(d.connection_epoch, c.conn_epoch) \
             WHERE d.connection_epoch < c.conn_epoch",
        )
        .execute(&mut *conn)
        .await?;
        add_column!(
            terminal_sessions,
            activity_active,
            "BOOLEAN NOT NULL DEFAULT FALSE AFTER exit_code"
        );
        add_column!(
            terminal_sessions,
            activity_updated_at,
            "DATETIME(3) NULL AFTER activity_active"
        );
        // Existing unread activity must survive later restarts.
        if add_column!(
            terminal_sessions,
            activity_acknowledged_at,
            "DATETIME(3) NULL AFTER activity_updated_at"
        ) {
            sqlx::query(
                "UPDATE terminal_sessions SET activity_acknowledged_at = activity_updated_at \
                 WHERE activity_updated_at IS NOT NULL",
            )
            .execute(&mut *conn)
            .await?;
        }
        add_column!(
            terminal_sessions,
            pending,
            "BOOLEAN NOT NULL DEFAULT FALSE AFTER activity_acknowledged_at"
        );
        add_column!(users, totp_last_consumed_step, "BIGINT NULL");
        add_column!(
            oauth_providers,
            native_scope_confirmed,
            "BOOLEAN NOT NULL DEFAULT FALSE AFTER config_json"
        );
        add_column!(
            users,
            file_relay_policy,
            "VARCHAR(16) NULL AFTER updated_at"
        );
        add_column!(users, file_relay_bps, "BIGINT NULL AFTER file_relay_policy");
        add_column!(
            users,
            p2p_relay_deny,
            "BOOLEAN NOT NULL DEFAULT FALSE AFTER file_relay_bps"
        );
        if add_column!(users, last_login_at, "DATETIME NULL AFTER p2p_relay_deny") {
            // Existing users count as active from the upgrade moment.
            sqlx::query("UPDATE users SET last_login_at = NOW() WHERE last_login_at IS NULL")
                .execute(&mut *conn)
                .await?;
        }
        add_column!(users, disabled_at, "DATETIME NULL AFTER last_login_at");
        add_column!(
            users,
            inactivity_exempt,
            "BOOLEAN NOT NULL DEFAULT FALSE AFTER disabled_at"
        );
        add_column!(
            users,
            pending_recovery_hint,
            "TEXT NULL AFTER inactivity_exempt"
        );
        add_column!(
            account_direct_devices,
            tailscale_json,
            "TEXT NULL AFTER fingerprint"
        );

        let indexes: Vec<(String, String)> = sqlx::query_as(
            "SELECT table_name, index_name FROM information_schema.statistics \
             WHERE table_schema = DATABASE() AND seq_in_index = 1",
        )
        .fetch_all(&mut *conn)
        .await?;
        for &(table, name, ddl) in SCHEMA_INDEXES {
            if !indexes
                .iter()
                .any(|(t, i)| t == table && i.eq_ignore_ascii_case(name))
            {
                sqlx::query(ddl).execute(&mut *conn).await?;
            }
        }

        // oauth_providers.redirect_uris_json from the legacy single redirect_uri.
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, redirect_uri FROM oauth_providers \
             WHERE redirect_uri <> '' AND (redirect_uris_json = '' OR redirect_uris_json = '{}')",
        )
        .fetch_all(&mut *conn)
        .await?;
        for (id, redirect_uri) in rows {
            let redirect_uris =
                serde_json::to_string(&OAuthRedirectUris::from_legacy(&redirect_uri))
                    .map_err(|e| StorageError::QueryFailed(format!("redirect_uris_json: {e}")))?;
            sqlx::query("UPDATE oauth_providers SET redirect_uris_json = ? WHERE id = ?")
                .bind(&redirect_uris)
                .bind(&id)
                .execute(&mut *conn)
                .await?;
        }

        // trusted_devices.display_name from the legacy user_agent_summary.
        sqlx::query(
            "UPDATE trusted_devices SET display_name = user_agent_summary WHERE display_name = ''",
        )
        .execute(&mut *conn)
        .await?;

        // device_tokens backfill from devices.device_token_hash (idempotent).
        sqlx::query(
            "INSERT INTO device_tokens (token_hash, device_id, user_id, created_at) \
             SELECT d.device_token_hash, d.id, d.user_id, d.created_at FROM devices d \
             WHERE d.device_token_hash <> '' \
             ON DUPLICATE KEY UPDATE device_id = d.id",
        )
        .execute(&mut *conn)
        .await?;

        Ok(())
    }

    // =========================================================================
    // Named-migration ledger
    // =========================================================================

    /// True if the given migration name has been marked applied.
    pub async fn has_migration(&self, name: &str) -> Result<bool, StorageError> {
        let row = sqlx::query("SELECT name FROM migrations WHERE name = ?")
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// Record a migration as applied (idempotent).
    pub async fn mark_migration(&self, name: &str) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO migrations (name) VALUES (?) \
             ON DUPLICATE KEY UPDATE name = name",
        )
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Rebuild every `redirect_uri` for the given `provider_type` to
    /// `canonical_redirect_uri`. Idempotent (rerunning is a no-op on content)
    /// and leaves other provider_types untouched.
    ///
    /// Returns the number of rows matched by the UPDATE. Note sqlx negotiates
    /// `CLIENT_FOUND_ROWS`, so MySQL reports matched — not changed — rows:
    /// a rerun that sets identical values still counts those rows.
    pub async fn migrate_redirect_uri(
        &self,
        provider_type: &str,
        canonical_redirect_uri: &str,
    ) -> Result<usize, StorageError> {
        let res =
            sqlx::query("UPDATE oauth_providers SET redirect_uri = ? WHERE provider_type = ?")
                .bind(canonical_redirect_uri)
                .bind(provider_type)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() as usize)
    }

    // =========================================================================
    // Device CRUD
    // =========================================================================

    fn map_device_row(row: &MySqlRow) -> sqlx::Result<Device> {
        Ok(Device {
            id: row.try_get(0)?,
            user_id: row.try_get::<Option<String>, _>(1)?.unwrap_or_default(),
            name: row.try_get(2)?,
            registration_token_hash: row.try_get(3)?,
            device_token_hash: row.try_get(4)?,
            registered_ip: row.try_get(5)?,
            status: row.try_get(6)?,
            created_at: get_dt(row, 7)?,
            last_seen_at: get_dt(row, 8)?,
            client_version: row.try_get::<Option<String>, _>(9)?.unwrap_or_default(),
            client_os: row.try_get::<Option<String>, _>(10)?.unwrap_or_default(),
        })
    }

    pub async fn create_device(&self, d: &Device) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO devices (id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&d.id)
        .bind(&d.user_id)
        .bind(&d.name)
        .bind(&d.registration_token_hash)
        .bind(&d.device_token_hash)
        .bind(&d.registered_ip)
        .bind(&d.status)
        .bind(to_db(&d.created_at))
        .bind(to_db(&d.last_seen_at))
        .bind(&d.client_version)
        .bind(&d.client_os)
        .execute(&mut *tx)
        .await?;
        if !d.device_token_hash.is_empty() {
            sqlx::query(
                "INSERT INTO device_tokens (token_hash, device_id, user_id, created_at) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&d.device_token_hash)
            .bind(&d.id)
            .bind(&d.user_id)
            .bind(to_db(&d.created_at))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn device_access_by_token(
        &self,
        token_hash: String,
    ) -> Result<DeviceAccess, StorageError> {
        let row = sqlx::query(
            "SELECT d.id, d.user_id, d.status, u.status FROM devices d \
             LEFT JOIN users u ON u.id = d.user_id WHERE d.device_token_hash = ?",
        )
        .bind(&token_hash)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StorageError::NotFound)?;
        Ok(DeviceAccess {
            id: row.try_get(0)?,
            user_id: row.try_get(1)?,
            status: row.try_get(2)?,
            owner_status: row.try_get(3)?,
            device_token_hash: token_hash,
        })
    }

    pub async fn get_device_by_token_hash(&self, token_hash: &str) -> Result<Device, StorageError> {
        sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices WHERE device_token_hash = ?",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_device_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn get_device_by_id(&self, user_id: &str, id: &str) -> Result<Device, StorageError> {
        sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_device_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn device_catalog_on_device(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<bool, StorageError> {
        sqlx::query_scalar("SELECT catalog_on_device FROM devices WHERE id = ? AND user_id = ?")
            .bind(device_id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StorageError::NotFound)
    }

    /// Get device by ID without user_id scoping (for internal/device-auth context)
    pub async fn get_device_by_id_unscoped(&self, id: &str) -> Result<Device, StorageError> {
        sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_device_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn revoke_device(&self, user_id: &str, id: &str) -> Result<(), StorageError> {
        let res = sqlx::query("UPDATE devices SET status = 'revoked' WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn resume_device(&self, user_id: &str, id: &str) -> Result<(), StorageError> {
        let res = sqlx::query("UPDATE devices SET status = 'active' WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn delete_device(&self, user_id: &str, id: &str) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let exists = sqlx::query("SELECT 1 FROM devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        if exists.is_none() {
            return Err(StorageError::NotFound);
        }
        sqlx::query("DELETE FROM device_tokens WHERE device_id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM terminal_sessions WHERE device_id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn rollback_setup_backed_registration(
        &self,
        user_id: &str,
        id: &str,
        registration_token_hash: &str,
        expires_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM device_tokens WHERE device_id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM terminal_sessions WHERE device_id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM registration_tokens WHERE token_hash = ? AND user_id = ?")
            .bind(registration_token_hash)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO registration_tokens (token_hash, user_id, created_at, expires_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(registration_token_hash)
        .bind(user_id)
        .bind(to_db(&now))
        .bind(to_db(expires_at))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn admin_delete_device(&self, id: &str) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let exists = sqlx::query("SELECT 1 FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        if exists.is_none() {
            return Err(StorageError::NotFound);
        }
        sqlx::query("DELETE FROM device_tokens WHERE device_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM terminal_sessions WHERE device_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM devices WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn admin_revoke_device(&self, id: &str) -> Result<(), StorageError> {
        let res = sqlx::query("UPDATE devices SET status = 'revoked' WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn admin_resume_device(&self, id: &str) -> Result<(), StorageError> {
        let res = sqlx::query("UPDATE devices SET status = 'active' WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn update_device_last_seen(&self, id: &str) -> Result<(), StorageError> {
        sqlx::query("UPDATE devices SET last_seen_at = ? WHERE id = ?")
            .bind(to_db(&Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_device_version(&self, id: &str, version: &str) -> Result<(), StorageError> {
        sqlx::query("UPDATE devices SET client_version = ?, last_seen_at = ? WHERE id = ?")
            .bind(version)
            .bind(to_db(&Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_device_client_metadata(
        &self,
        id: &str,
        version: &str,
        client_os: &str,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE devices \
             SET client_version = ?, \
                 client_os = CASE WHEN ? <> '' THEN ? ELSE client_os END, \
                 last_seen_at = ? \
             WHERE id = ?",
        )
        .bind(version)
        .bind(client_os)
        .bind(client_os)
        .bind(to_db(&Utc::now()))
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_device_name(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        let res = sqlx::query("UPDATE devices SET name = ? WHERE id = ? AND user_id = ?")
            .bind(name)
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn list_devices(&self, user_id: &str) -> Result<Vec<Device>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices WHERE user_id = ? ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_device_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn list_device_summaries(
        &self,
        user_id: &str,
    ) -> Result<Vec<ListedDevice>, StorageError> {
        sqlx::query(
            "SELECT id, user_id, name, registered_ip, status, created_at, last_seen_at, \
                    client_version, client_os, catalog_on_device \
             FROM devices WHERE user_id = ? ORDER BY created_at DESC",
        )
        .bind(user_id)
        .try_map(|row| {
            Ok(ListedDevice {
                id: row.try_get(0)?,
                user_id: row.try_get(1)?,
                name: row.try_get(2)?,
                registered_ip: row.try_get(3)?,
                status: row.try_get(4)?,
                created_at: get_dt(&row, 5)?,
                last_seen_at: get_dt(&row, 6)?,
                client_version: row.try_get::<Option<String>, _>(7)?.unwrap_or_default(),
                client_os: row.try_get::<Option<String>, _>(8)?.unwrap_or_default(),
                catalog_on_device: row.try_get(9)?,
            })
        })
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn admin_list_all_devices(&self) -> Result<Vec<Device>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_device_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    // =========================================================================
    // Audit log
    // =========================================================================

    pub async fn insert_audit(&self, e: &AuditEntry) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO audit_log (user_id, device_id, action, source_ip, token_prefix, details, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&e.user_id)
        .bind(&e.device_id)
        .bind(&e.action)
        .bind(&e.source_ip)
        .bind(&e.token_prefix)
        .bind(&e.details)
        .bind(to_db(&e.created_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    fn map_audit_row(row: &MySqlRow) -> sqlx::Result<AuditEntry> {
        Ok(AuditEntry {
            id: row.try_get(0)?,
            user_id: row.try_get::<Option<String>, _>(1)?.unwrap_or_default(),
            device_id: row.try_get(2)?,
            action: row.try_get(3)?,
            source_ip: row.try_get(4)?,
            token_prefix: row.try_get(5)?,
            details: row.try_get(6)?,
            created_at: get_dt(row, 7)?,
        })
    }

    pub async fn list_audit(
        &self,
        user_id: &str,
        limit: i32,
    ) -> Result<Vec<AuditEntry>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, device_id, action, source_ip, token_prefix, details, created_at \
             FROM audit_log WHERE user_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_audit_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn list_audit_by_device(
        &self,
        device_id: &str,
        limit: i32,
    ) -> Result<Vec<AuditEntry>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, device_id, action, source_ip, token_prefix, details, created_at \
             FROM audit_log WHERE device_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        .bind(device_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_audit_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn admin_list_audit(&self, limit: i32) -> Result<Vec<AuditEntry>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, device_id, action, source_ip, token_prefix, details, created_at \
             FROM audit_log ORDER BY created_at DESC LIMIT ?",
        )
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_audit_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    // =========================================================================
    // Config
    // =========================================================================

    pub async fn set_config(&self, key: &str, value: &str) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO config (`key`, value, updated_at) VALUES (?, ?, ?) AS new \
             ON DUPLICATE KEY UPDATE value = new.value, updated_at = new.updated_at",
        )
        .bind(key)
        .bind(value)
        .bind(to_db(&Utc::now()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_config(&self, key: &str) -> Result<String, StorageError> {
        let row = sqlx::query("SELECT value FROM config WHERE `key` = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| r.try_get::<String, _>(0))
            .transpose()?
            .unwrap_or_default())
    }

    /// Read the requested keys in one snapshot. Missing keys are absent from the map.
    pub async fn get_configs(
        &self,
        keys: &[&str],
    ) -> Result<HashMap<String, String>, StorageError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let mut query =
            QueryBuilder::<MySql>::new("SELECT `key`, value FROM config WHERE `key` IN (");
        let mut params = query.separated(", ");
        for key in keys {
            params.push_bind(*key);
        }
        query.push(")");
        let rows = query
            .build_query_as::<(String, String)>()
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Read both flags from the same database snapshot. A missing flag is off.
    pub async fn config_pair_enabled(&self, first: &str, second: &str) -> Result<bool, StorageError> {
        let values: Vec<String> = sqlx::query_scalar("SELECT value FROM config WHERE `key` IN (?, ?)")
            .bind(first)
            .bind(second)
            .fetch_all(&self.pool)
            .await?;
        Ok(values.len() == 2 && values.iter().all(|value| value == "1"))
    }

    pub async fn set_configs(&self, updates: &[(&str, String)]) -> Result<(), StorageError> {
        if updates.is_empty() {
            return Ok(());
        }
        let now = Utc::now();
        let mut batch = QueryBuilder::<MySql>::new("INSERT INTO config (`key`, value, updated_at) ");
        batch.push_values(updates, |mut row, (key, value)| {
            row.push_bind(*key).push_bind(value).push_bind(to_db(&now));
        });
        batch.push(" AS new ON DUPLICATE KEY UPDATE value = new.value, updated_at = new.updated_at");
        batch.build().execute(&self.pool).await?;
        Ok(())
    }

    // =========================================================================
    // UserPrefs
    // =========================================================================

    pub async fn list_user_prefs(
        &self,
        user_id: &str,
    ) -> Result<Vec<(String, String)>, StorageError> {
        let rows = sqlx::query(
            "SELECT pref_key, value FROM user_prefs WHERE user_id = ? ORDER BY pref_key",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.try_get::<String, _>(0).unwrap_or_default(),
                    r.try_get::<String, _>(1).unwrap_or_default(),
                )
            })
            .collect())
    }

    pub async fn set_user_pref(
        &self,
        user_id: &str,
        key: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO user_prefs (user_id, pref_key, value, updated_at) VALUES (?, ?, ?, ?) AS new \
             ON DUPLICATE KEY UPDATE value = new.value, updated_at = new.updated_at",
        )
        .bind(user_id)
        .bind(key)
        .bind(value)
        .bind(to_db(&Utc::now()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_account_direct_devices(
        &self,
        user_id: &str,
    ) -> Result<Vec<omt_common::models::AccountDirectDevice>, StorageError> {
        let rows: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, name, address, fingerprint, tailscale_json FROM account_direct_devices WHERE user_id = ? ORDER BY name, id",
        ).bind(user_id).fetch_all(&self.pool).await?;
        rows.into_iter().map(|(id, name, address, fingerprint, tailscale_json)| {
            let address = address.parse().map_err(|_| StorageError::QueryFailed("invalid stored direct address".into()))?;
            let tailscale = match tailscale_json {
                Some(raw) if !raw.trim().is_empty() => {
                    Some(serde_json::from_str::<omt_common::models::TailscaleEndpoint>(&raw)
                        .map_err(|_| StorageError::QueryFailed("invalid stored tailscale endpoint".into()))?)
                }
                _ => None,
            };
            Ok(omt_common::models::AccountDirectDevice {
                id, name, direct_endpoint: omt_common::models::DirectDevice { address, fingerprint, tailscale },
            })
        }).collect()
    }

    fn encode_account_direct_tailscale(
        endpoint: &omt_common::models::DirectDevice,
    ) -> Result<Option<String>, StorageError> {
        match &endpoint.tailscale {
            Some(ts) => {
                let encoded = serde_json::to_string(ts)
                    .map_err(|_| StorageError::QueryFailed("serializing tailscale endpoint".into()))?;
                if encoded.len() > 12288 {
                    return Err(StorageError::QueryFailed(
                        "tailscale endpoint payload too large".into(),
                    ));
                }
                Ok(Some(encoded))
            }
            None => Ok(None),
        }
    }

    pub async fn create_account_direct_device(
        &self,
        user_id: &str,
        device: &omt_common::models::AccountDirectDevice,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        let active: Option<String> = sqlx::query_scalar("SELECT status FROM users WHERE id = ? FOR UPDATE")
            .bind(user_id).fetch_optional(&mut *tx).await?;
        if active.as_deref() != Some("active") {
            return Err(StorageError::NotFound);
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM account_direct_devices WHERE user_id = ?")
            .bind(user_id).fetch_one(&mut *tx).await?;
        if count >= 32 {
            return Ok(false);
        }
        let tailscale_json = Self::encode_account_direct_tailscale(&device.direct_endpoint)?;
        sqlx::query("INSERT INTO account_direct_devices (user_id, id, name, address, fingerprint, tailscale_json) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(user_id).bind(&device.id).bind(&device.name)
            .bind(device.direct_endpoint.address.to_string()).bind(&device.direct_endpoint.fingerprint)
            .bind(tailscale_json)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn update_account_direct_device(
        &self,
        user_id: &str,
        id: &str,
        expected: &omt_common::models::DirectDevice,
        endpoint: &omt_common::models::DirectDevice,
    ) -> Result<AccountDirectDeviceUpdate, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(String, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, name, address, fingerprint, tailscale_json FROM account_direct_devices WHERE user_id = ? AND id = ? FOR UPDATE",
        )
        .bind(user_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, name, address, fingerprint, tailscale_json)) = row else {
            return Ok(AccountDirectDeviceUpdate::NotFound);
        };
        let address = address
            .parse()
            .map_err(|_| StorageError::QueryFailed("invalid stored direct address".into()))?;
        let tailscale = match tailscale_json {
            Some(raw) if !raw.trim().is_empty() => Some(
                serde_json::from_str::<omt_common::models::TailscaleEndpoint>(&raw)
                    .map_err(|_| StorageError::QueryFailed("invalid stored tailscale endpoint".into()))?,
            ),
            _ => None,
        };
        let stored = omt_common::models::DirectDevice {
            address,
            fingerprint,
            tailscale,
        };
        if &stored != expected {
            return Ok(AccountDirectDeviceUpdate::Conflict);
        }
        let tailscale_json = Self::encode_account_direct_tailscale(endpoint)?;
        sqlx::query("UPDATE account_direct_devices SET address = ?, fingerprint = ?, tailscale_json = ? WHERE user_id = ? AND id = ?")
            .bind(endpoint.address.to_string())
            .bind(&endpoint.fingerprint)
            .bind(tailscale_json)
            .bind(user_id)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(AccountDirectDeviceUpdate::Updated(
            omt_common::models::AccountDirectDevice {
                id,
                name,
                direct_endpoint: endpoint.clone(),
            },
        ))
    }

    pub async fn delete_account_direct_device(&self, user_id: &str, id: &str) -> Result<bool, StorageError> {
        let affected = sqlx::query("DELETE FROM account_direct_devices WHERE user_id = ? AND id = ?")
            .bind(user_id).bind(id).execute(&self.pool).await?.rows_affected();
        Ok(affected > 0)
    }

    // =========================================================================
    // TerminalSession CRUD
    // =========================================================================

    fn map_session_row(row: &MySqlRow) -> sqlx::Result<TerminalSession> {
        Ok(TerminalSession {
            id: row.try_get(0)?,
            user_id: row.try_get::<Option<String>, _>(1)?.unwrap_or_default(),
            device_id: row.try_get(2)?,
            name: row.try_get(3)?,
            group_name: row.try_get(4)?,
            cmd: row.try_get(5)?,
            args: row.try_get(6)?,
            cwd: row.try_get(7)?,
            env: row.try_get(8)?,
            pid: row.try_get(9)?,
            status: row.try_get(10)?,
            exit_code: row.try_get(11)?,
            activity_active: row.try_get(12)?,
            activity_updated_at: get_opt_dt(row, 13)?,
            activity_acknowledged_at: get_opt_dt(row, 14)?,
            pending: row.try_get(15)?,
            created_at: get_dt(row, 16)?,
            updated_at: get_dt(row, 17)?,
        })
    }

    pub async fn create_terminal_session(&self, ts: &TerminalSession) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let device_owned: Option<bool> = sqlx::query_scalar("SELECT catalog_on_device FROM devices WHERE id = ? FOR UPDATE")
            .bind(&ts.device_id).fetch_optional(&mut *tx).await?;
        if device_owned == Some(true) {
            return Err(StorageError::NotFound);
        }
        sqlx::query(
            "INSERT INTO terminal_sessions (id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, activity_active, activity_updated_at, activity_acknowledged_at, pending, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&ts.id)
        .bind(&ts.user_id)
        .bind(&ts.device_id)
        .bind(&ts.name)
        .bind(&ts.group_name)
        .bind(&ts.cmd)
        .bind(&ts.args)
        .bind(&ts.cwd)
        .bind(&ts.env)
        .bind(ts.pid)
        .bind(&ts.status)
        .bind(ts.exit_code)
        .bind(ts.activity_active)
        .bind(ts.activity_updated_at.as_ref().map(to_db))
        .bind(ts.activity_acknowledged_at.as_ref().map(to_db))
        .bind(ts.pending)
        .bind(to_db(&ts.created_at))
        .bind(to_db(&ts.updated_at))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_terminal_session(
        &self,
        user_id: &str,
        id: &str,
    ) -> Result<TerminalSession, StorageError> {
        sqlx::query(
            "SELECT id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, activity_active, activity_updated_at, activity_acknowledged_at, pending, created_at, updated_at \
             FROM terminal_sessions WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
             SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_session_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    /// Get terminal session without user_id scoping (for device/internal context)
    pub async fn get_terminal_session_unscoped(
        &self,
        id: &str,
    ) -> Result<TerminalSession, StorageError> {
        sqlx::query(
            "SELECT id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, activity_active, activity_updated_at, activity_acknowledged_at, pending, created_at, updated_at \
             FROM terminal_sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_session_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    /// Administrative/internal lifecycle write. Device status frames use the
    /// ownership-conditioned variant below instead.
    pub async fn update_terminal_session_status(
        &self,
        id: &str,
        status: &str,
        exit_code: i32,
    ) -> Result<(), StorageError> {
        let now = to_db(&Utc::now());
        sqlx::query(
            "UPDATE terminal_sessions SET \
             activity_updated_at = IF(? <> 'running' AND activity_active, ?, activity_updated_at), \
             activity_active = IF(? = 'running', activity_active, FALSE), \
             status = ?, exit_code = ?, updated_at = ? WHERE id = ?",
        )
        .bind(status)
        .bind(now)
        .bind(status)
        .bind(status)
        .bind(exit_code)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The ownership comparison and lifecycle write share one database
    /// statement. A claim on another node cannot interleave between them.
    pub async fn update_terminal_status_for_connection(
        &self,
        id: &str,
        device_id: &str,
        conn_epoch: i64,
        status: &str,
        exit_code: i32,
    ) -> Result<bool, StorageError> {
        if conn_epoch <= 0 {
            return Ok(false);
        }
        let now = to_db(&Utc::now());
        let result = sqlx::query(
            "UPDATE devices d \
             STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
             STRAIGHT_JOIN terminal_sessions s ON s.device_id = d.id \
             SET s.activity_updated_at = IF(? <> 'running' AND s.activity_active, ?, s.activity_updated_at), \
                 s.activity_active = IF(? = 'running', s.activity_active, FALSE), \
                 s.status = ?, s.exit_code = ?, s.updated_at = ? \
             WHERE s.id = ? AND d.id = ? AND c.conn_epoch = ? \
                 AND d.connection_epoch = c.conn_epoch AND d.status = 'active'",
        )
        .bind(status).bind(now).bind(status).bind(status).bind(exit_code).bind(now)
        .bind(id).bind(device_id).bind(conn_epoch)
        .execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn mark_terminal_session_pending_close(
        &self,
        user_id: &str,
        id: &str,
    ) -> Result<bool, StorageError> {
        let now = to_db(&Utc::now());
        let res = sqlx::query(
            "UPDATE terminal_sessions SET \
             activity_updated_at = IF(activity_active, ?, activity_updated_at), \
             activity_active = FALSE, status = 'pending_close', updated_at = ? \
             WHERE id = ? AND user_id = ? AND status IN ('running', 'starting', 'offline') \
             AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Update the activity state without changing the session lifecycle
    /// timestamp. Callers only invoke this when the active/idle state flips.
    pub async fn update_terminal_session_activity(
        &self,
        id: &str,
        active: bool,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE terminal_sessions SET activity_active = IF(status = 'running', ?, FALSE), \
             activity_updated_at = ? WHERE id = ? \
             AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(active)
        .bind(to_db(&Utc::now()))
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Mark the latest completed activity transition as read for one user.
    ///
    /// The assignment deliberately copies the current activity timestamp in
    /// the same SQL UPDATE that scopes the row by owner. This makes the
    /// acknowledgement idempotent and prevents a stale value supplied by a
    /// browser from acknowledging a later transition.
    pub async fn acknowledge_terminal_session_activity(
        &self,
        user_id: &str,
        id: &str,
    ) -> Result<(), StorageError> {
        let result = sqlx::query(
            "UPDATE terminal_sessions SET activity_acknowledged_at = activity_updated_at \
             WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
             SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Toggle the user-set to-do flag. Scoped by owner; the flag is
    /// independent of lifecycle and output activity, so no other column
    /// moves with it.
    pub async fn update_terminal_session_pending(
        &self,
        user_id: &str,
        id: &str,
        pending: bool,
    ) -> Result<(), StorageError> {
        let result =
            sqlx::query("UPDATE terminal_sessions SET pending = ? WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
                SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)")
                .bind(pending)
                .bind(id)
                .bind(user_id)
                .execute(&self.pool)
                .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Force-set a session's updated_at (used to age rows past reconcile
    /// grace windows in tests / admin tooling).
    pub async fn set_terminal_session_updated_at(
        &self,
        id: &str,
        at: chrono::DateTime<Utc>,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE terminal_sessions SET updated_at = ? WHERE id = ?")
            .bind(to_db(&at))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Reverse a `lost` marking: a later reconcile reported the session
    /// live again (e.g. the lost marking came from a shadow transport's
    /// stale empty reconcile). Only status + updated_at change.
    pub async fn restore_terminal_session_running(&self, id: &str) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE terminal_sessions SET status = 'running', updated_at = ? \
             WHERE id = ? AND status = 'lost'",
        )
        .bind(to_db(&Utc::now()))
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Issue #11 P0-9 (second half): the connection-fenced variant of
    /// [`Self::restore_terminal_session_running`]. The pre-handoff epoch
    /// check in the reconcile handler spans several awaits — a takeover in
    /// that window used to let the OLD transport's restore land on top of
    /// the new owner's state. The fence re-validates ownership inside the
    /// UPDATE itself (same shape as `update_terminal_status_for_connection`),
    /// so a superseded write matches zero rows.
    pub async fn restore_terminal_session_running_for_connection(
        &self,
        id: &str,
        device_id: &str,
        conn_epoch: i64,
    ) -> Result<bool, StorageError> {
        // <= 0 = no registry epoch (UNBOUND_CONN_EPOCH sentinel from the
        // legacy entry, or an unregistered test path).
        if conn_epoch <= 0 {
            return self.restore_terminal_session_running(id).await;
        }
        // Lock order d → c → s, same as claim_device_connection and the
        // TypeStatus fence — joining sessions-first would take the c/d locks
        // in the OPPOSITE order and can deadlock against a concurrent claim.
        let res = sqlx::query(
            "UPDATE devices d \
             STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
             STRAIGHT_JOIN terminal_sessions s ON s.device_id = d.id \
             SET s.status = 'running', s.updated_at = ? \
             WHERE s.id = ? AND s.device_id = ? AND s.status = 'lost' \
                 AND c.conn_epoch = ? AND d.connection_epoch = c.conn_epoch \
                 AND d.status = 'active'",
        )
        .bind(to_db(&Utc::now()))
        .bind(id)
        .bind(device_id)
        .bind(conn_epoch)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Mark a session as `lost`: its PTY is confirmed gone without a normal
    /// exit (holder restart / device crash discovered via reconcile). The
    /// activity bit is cleared; exit_code keeps its previous value because
    /// there IS no exit code for an unexpectedly vanished process.
    pub async fn mark_terminal_session_lost(&self, id: &str) -> Result<bool, StorageError> {
        let now = to_db(&Utc::now());
        let res = sqlx::query(
            "UPDATE terminal_sessions SET \
             activity_updated_at = IF(activity_active, ?, activity_updated_at), \
             activity_active = FALSE, status = 'lost', updated_at = ? \
             WHERE id = ? AND status IN ('running', 'offline')",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Issue #11 P0-9 (second half): the connection-fenced variant of
    /// [`Self::mark_terminal_session_lost`] — see
    /// [`Self::restore_terminal_session_running_for_connection`]. A stale
    /// reconcile's lost marking must not flip a session the new owner
    /// reports as running.
    pub async fn mark_terminal_session_lost_for_connection(
        &self,
        id: &str,
        device_id: &str,
        conn_epoch: i64,
    ) -> Result<bool, StorageError> {
        // <= 0 = no registry epoch (UNBOUND_CONN_EPOCH sentinel from the
        // legacy entry, or an unregistered test path).
        if conn_epoch <= 0 {
            return self.mark_terminal_session_lost(id).await;
        }
        let now = to_db(&Utc::now());
        // Lock order d → c → s, same as claim_device_connection and the
        // TypeStatus fence (see restore_..._for_connection above).
        let res = sqlx::query(
            "UPDATE devices d \
             STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
             STRAIGHT_JOIN terminal_sessions s ON s.device_id = d.id \
             SET s.activity_updated_at = IF(s.activity_active, ?, s.activity_updated_at), \
                 s.activity_active = FALSE, s.status = 'lost', s.updated_at = ? \
             WHERE s.id = ? AND s.device_id = ? AND s.status IN ('running', 'offline') \
                 AND c.conn_epoch = ? AND d.connection_epoch = c.conn_epoch \
                 AND d.status = 'active'",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .bind(device_id)
        .bind(conn_epoch)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn mark_device_sessions_exited(&self, device_id: &str) -> Result<i64, StorageError> {
        let now = to_db(&Utc::now());
        let res = sqlx::query(
            "UPDATE terminal_sessions SET \
             activity_updated_at = IF(activity_active, ?, activity_updated_at), \
             activity_active = FALSE, status = 'exited', updated_at = ? \
             WHERE device_id = ? AND status IN ('running', 'starting', 'offline') \
             AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(now)
        .bind(now)
        .bind(device_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() as i64)
    }

    /// Legacy disconnect hook retained for older call sites/tests.
    ///
    /// Transport disconnect is not an explicit omtc session-close signal, so it
    /// must not mutate terminal session rows. Session exit is reported through
    /// `update_terminal_session_status(..., "exited", ...)` or
    /// `reconcile_terminal_sessions(..., recently_exited)`.
    ///
    /// Returns `(running_to_offline, starting_to_exited)`.
    pub async fn mark_device_sessions_offline(
        &self,
        device_id: &str,
    ) -> Result<(i32, i32), StorageError> {
        let _ = device_id;
        Ok((0, 0))
    }

    /// Browser-initiated "force exit an offline session" (the only way a user
    /// can close a session whose owning device is offline). Returns `true` iff
    /// the session was in `offline` status and has been moved to `exited`.
    pub async fn force_exit_offline_session(&self, id: &str) -> Result<bool, StorageError> {
        let now = to_db(&Utc::now());
        let res = sqlx::query(
            "UPDATE terminal_sessions SET \
             activity_updated_at = IF(activity_active, ?, activity_updated_at), \
             activity_active = FALSE, status = 'exited', exit_code = -1, updated_at = ? \
             WHERE id = ? AND status = 'offline'",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn update_terminal_session_name(
        &self,
        user_id: &str,
        id: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        let res = sqlx::query(
            "UPDATE terminal_sessions SET name = ?, updated_at = ? WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
             SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(name)
        .bind(to_db(&Utc::now()))
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn update_terminal_session_group(
        &self,
        user_id: &str,
        id: &str,
        group_name: &str,
    ) -> Result<(), StorageError> {
        let res = sqlx::query(
            "UPDATE terminal_sessions SET group_name = ?, updated_at = ? WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
             SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
        .bind(group_name)
        .bind(to_db(&Utc::now()))
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    pub async fn update_terminal_session_pid(
        &self,
        id: &str,
        pid: i32,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE terminal_sessions SET pid = ?, updated_at = ? WHERE id = ?")
            .bind(pid)
            .bind(to_db(&Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Reconcile a device's session table against omtc's view of reality.
    ///
    /// `live_ids`: sessions omtc reports as currently held in pty-holder.
    /// `recently_exited`: explicit exit reports (id + exit_code) from the
    /// holder's recent-exit LRU. Used when omtc-terminal wasn't connected to
    /// receive the live `status: exited` broadcast.
    ///
    /// Per-row outcomes:
    /// - `id ∈ recently_exited` AND status ∈ {running, starting, offline, pending_close}:
    ///   → `exited` with `exit_code = record.exit_code` and activity cleared.
    ///   Recently_exited wins over live to handle the race where a session
    ///   exited mid-snapshot.
    /// - `id ∈ live_ids` AND status ∈ {offline, starting}: → `running`.
    /// - `id ∈ live_ids` AND status = running: unchanged.
    /// - Otherwise (in DB, in neither list): unchanged. A missing row in a
    ///   snapshot is not an explicit close signal.
    /// - `status = exited`: unchanged.
    ///
    /// The whole pass runs in one transaction; the status-set filters keep the
    /// two phases mutually exclusive exactly as before.
    ///
    /// Returns `(reclaimed, tombstoned, offlined)`.
    pub async fn reconcile_terminal_sessions(
        &self,
        device_id: &str,
        live_ids: &[String],
        recently_exited: &[omt_common::reconcile::ExitRecord],
    ) -> Result<(i32, i32, i32), StorageError> {
        self.reconcile_terminal_sessions_inner(device_id, live_ids, recently_exited, None)
            .await
    }

    /// Issue #11 P0-9 (second half): the connection-fenced variant of
    /// [`Self::reconcile_terminal_sessions`]. `conn_epoch` must still be
    /// the device's current registration when EACH write lands (fence
    /// inside the UPDATE, not just the handler's pre-check — that check
    /// spans several awaits and a takeover in the window used to let the
    /// old transport's tombstone/reclaim clobber the new owner's state).
    /// Fence-skipped rows simply don't count: the new owner's view wins.
    pub async fn reconcile_terminal_sessions_for_connection(
        &self,
        device_id: &str,
        live_ids: &[String],
        recently_exited: &[omt_common::reconcile::ExitRecord],
        conn_epoch: i64,
    ) -> Result<(i32, i32, i32), StorageError> {
        // <= 0 = no registry epoch (UNBOUND_CONN_EPOCH sentinel from the
        // legacy entry, or an unregistered test path) — the same bypass
        // the handler-level pre-check applies.
        let conn_epoch = (conn_epoch > 0).then_some(conn_epoch);
        self.reconcile_terminal_sessions_inner(device_id, live_ids, recently_exited, conn_epoch)
            .await
    }

    async fn reconcile_terminal_sessions_inner(
        &self,
        device_id: &str,
        live_ids: &[String],
        recently_exited: &[omt_common::reconcile::ExitRecord],
        conn_epoch: Option<i64>,
    ) -> Result<(i32, i32, i32), StorageError> {
        let now = to_db(&Utc::now());
        let mut tx = self.pool.begin().await?;

        // The epoch fence (issue #11 P0-9 second half): when conn_epoch is
        // given, every write below additionally requires that epoch to still
        // be the device's CURRENT device_connections registration. It is
        // evaluated inside each UPDATE — the handler-level pre-check spans
        // awaits and cannot close the takeover window by itself.
        //
        // 1. recently_exited → exited. Each record has its own exit_code, so loop.
        //    Recently_exited wins over live (defensive: explicit exit signal beats a
        //    possibly-stale live snapshot taken before bash exited).
        let mut tombstoned = 0i32;
        for rec in recently_exited {
            let res = match conn_epoch {
                // Lock order d → c → s, same as claim_device_connection and
                // the TypeStatus fence — joining sessions-first would take the
                // c/d locks in the OPPOSITE order and can deadlock against a
                // concurrent claim. device_connections is 1:1 with devices
                // (device_id PRIMARY KEY), so the join cannot fan out.
                Some(epoch) => sqlx::query(
                    "UPDATE devices d \
                     STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
                     STRAIGHT_JOIN terminal_sessions s ON s.device_id = d.id \
                     SET s.activity_updated_at = IF(s.activity_active, ?, s.activity_updated_at), \
                         s.activity_active = FALSE, s.status = 'exited', s.exit_code = ?, s.updated_at = ? \
                     WHERE s.device_id = ? AND s.id = ? AND s.status IN ('running', 'starting', 'offline', 'pending_close') \
                       AND c.conn_epoch = ? AND d.connection_epoch = c.conn_epoch AND d.status = 'active'",
                )
                .bind(now)
                .bind(rec.exit_code)
                .bind(now)
                .bind(device_id)
                .bind(&rec.id)
                .bind(epoch)
                .execute(&mut *tx)
                .await?,
                None => sqlx::query(
                    "UPDATE terminal_sessions SET \
                     activity_updated_at = IF(activity_active, ?, activity_updated_at), \
                     activity_active = FALSE, status = 'exited', exit_code = ?, updated_at = ? \
                     WHERE device_id = ? AND id = ? AND status IN ('running', 'starting', 'offline', 'pending_close')",
                )
                .bind(now)
                .bind(rec.exit_code)
                .bind(now)
                .bind(device_id)
                .bind(&rec.id)
                .execute(&mut *tx)
                .await?,
            };
            tombstoned += res.rows_affected() as i32;
        }

        // 2. live_ids → running (only those NOT already tombstoned in step 1 —
        //    'exited' is not in the ('offline','starting') filter set).
        let mut reclaimed = 0i32;
        if !live_ids.is_empty() {
            // Same d → c → s join shape as the tombstone branch above; the
            // unfenced (None) branch keeps the original sessions-only UPDATE
            // because legacy callers may run with no device_connections row.
            let mut q = if conn_epoch.is_some() {
                QueryBuilder::<MySql>::new(
                    "UPDATE devices d \
                     STRAIGHT_JOIN device_connections c ON c.device_id = d.id \
                     STRAIGHT_JOIN terminal_sessions s ON s.device_id = d.id \
                     SET s.status = 'running', s.updated_at = ",
                )
            } else {
                QueryBuilder::<MySql>::new(
                    "UPDATE terminal_sessions SET status = 'running', updated_at = ",
                )
            };
            q.push_bind(now);
            if conn_epoch.is_some() {
                q.push(" WHERE d.id = ");
            } else {
                q.push(" WHERE device_id = ");
            }
            q.push_bind(device_id);
            if conn_epoch.is_some() {
                q.push(" AND s.status IN ('offline', 'starting') AND s.id IN (");
            } else {
                q.push(" AND status IN ('offline', 'starting') AND id IN (");
            }
            let mut separated = q.separated(", ");
            for id in live_ids {
                separated.push_bind(id);
            }
            q.push(")");
            if let Some(epoch) = conn_epoch {
                q.push(" AND c.conn_epoch = ");
                q.push_bind(epoch);
                q.push(" AND d.connection_epoch = c.conn_epoch AND d.status = 'active'");
            }
            let res = q.build().execute(&mut *tx).await?;
            reclaimed = res.rows_affected() as i32;
        }

        let offlined = 0;
        tx.commit().await?;
        Ok((reclaimed, tombstoned, offlined))
    }

    pub async fn list_terminal_sessions(
        &self,
        user_id: &str,
    ) -> Result<Vec<TerminalSession>, StorageError> {
        Ok(self
            .list_sessions_with_devices(user_id)
            .await?
            .into_iter()
            .map(|row| row.session)
            .collect())
    }

    pub async fn list_sessions_with_devices(
        &self,
        user_id: &str,
    ) -> Result<Vec<ListedSession>, StorageError> {
        sqlx::query(
            "SELECT s.id, s.user_id, s.device_id, s.name, s.group_name, s.cmd, s.args, s.cwd, s.env, \
                    s.pid, s.status, s.exit_code, s.activity_active, s.activity_updated_at, \
                    s.activity_acknowledged_at, s.pending, s.created_at, s.updated_at, \
                    IF(d.user_id = s.user_id, d.name, NULL), IF(d.user_id = s.user_id, d.client_os, NULL) \
             FROM terminal_sessions s LEFT JOIN devices d ON d.id = s.device_id \
             WHERE s.user_id = ? AND s.status != 'pending_close' AND (d.id IS NULL OR NOT d.catalog_on_device) \
             ORDER BY s.created_at DESC",
        )
        .bind(user_id)
        .try_map(|row| {
            Ok(ListedSession {
                session: Self::map_session_row(&row)?,
                device_name: row.try_get(18)?,
                client_os: row.try_get::<Option<String>, _>(19)?.unwrap_or_default(),
            })
        })
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn admin_list_all_sessions(&self) -> Result<Vec<TerminalSession>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, activity_active, activity_updated_at, activity_acknowledged_at, pending, created_at, updated_at \
             FROM terminal_sessions WHERE NOT EXISTS ( \
             SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device) ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_session_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn list_terminal_sessions_by_device(
        &self,
        device_id: &str,
    ) -> Result<Vec<TerminalSession>, StorageError> {
        // Test-only fault injection (see `test_support`); `None` in
        // production. Used to pin the omts reconcile read-failure guard:
        // a failed read must never be coerced into "no rows".
        if let Some(fault) = &self.list_by_device_fault
            && fault.device_id == device_id
        {
            use std::sync::atomic::Ordering;
            let left = fault.ok_calls_left.load(Ordering::Relaxed);
            if left == 0 {
                return Err(StorageError::QueryFailed(
                    "injected list_terminal_sessions_by_device failure".into(),
                ));
            }
            fault.ok_calls_left.store(left - 1, Ordering::Relaxed);
        }
        let rows = sqlx::query(
            "SELECT id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, activity_active, activity_updated_at, activity_acknowledged_at, pending, created_at, updated_at \
             FROM terminal_sessions WHERE device_id = ? ORDER BY created_at DESC",
        )
        .bind(device_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_session_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn device_catalogs_owned_by(&self, user_id: &str) -> Result<Vec<String>, StorageError> {
        Ok(sqlx::query_scalar("SELECT id FROM devices WHERE user_id = ? AND catalog_on_device")
            .bind(user_id).fetch_all(&self.pool).await?)
    }

    /// Freeze legacy routing, then export metadata for this authenticated device.
    /// Keep the export available for an interrupted import to retry.
    pub async fn handoff_device_catalog(
        &self,
        user_id: &str,
        device_id: &str,
        after: &str,
    ) -> Result<Vec<omt_common::models::LegacySessionMetadata>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT status, catalog_on_device FROM devices WHERE id = ? AND user_id = ? FOR UPDATE",
        )
        .bind(device_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(StorageError::NotFound);
        };
        let status: String = row.try_get(0)?;
        let already_migrated: bool = row.try_get(1)?;
        if status != "active" {
            return Err(StorageError::NotFound);
        }
        if !already_migrated {
            // Two-phase multi-node safety gate: refuse to flip `catalog_on_device`
            // while any active/draining peer node with a fresh heartbeat runs a
            // pre-v5 binary that ignores `catalog_on_device` on reads/writes.
            let peer_versions: Vec<String> = sqlx::query_scalar(
                "SELECT version FROM nodes \
                 WHERE state IN ('active', 'draining') \
                 AND last_heartbeat >= NOW(3) - INTERVAL 90 SECOND",
            )
            .fetch_all(&mut *tx)
            .await?;
            if peer_versions
                .iter()
                .any(|ver| !node_version_supports_device_catalog(ver))
            {
                return Err(StorageError::ClusterUpgradeInProgress);
            }
        }
        sqlx::query("UPDATE devices SET catalog_on_device = TRUE WHERE id = ?")
            .bind(device_id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM device_connections WHERE device_id = ? AND NOT device_relay")
            .bind(device_id).execute(&mut *tx).await?;
        let rows = sqlx::query(
            "SELECT id, name, group_name, status, exit_code, created_at, updated_at, pending, \
                (NOT activity_active AND activity_updated_at IS NOT NULL AND \
                 NOT (activity_updated_at <=> activity_acknowledged_at)) AS activity_completed_unread \
             FROM terminal_sessions \
             WHERE device_id = ? AND user_id = ? AND id > ? ORDER BY id LIMIT 128 FOR UPDATE",
        ).bind(device_id).bind(user_id).bind(after).fetch_all(&mut *tx).await?;
        let metadata: Vec<_> = rows.iter().map(|row| {
            Ok::<_, sqlx::Error>(omt_common::models::LegacySessionMetadata {
                id: row.try_get(0)?, name: row.try_get(1)?, group_name: row.try_get(2)?,
                status: row.try_get(3)?, exit_code: row.try_get(4)?,
                created_at: get_dt(row, 5)?, updated_at: get_dt(row, 6)?,
                pending: row.try_get(7)?, activity_completed_unread: row.try_get(8)?,
            })
        }).collect::<Result<_, _>>()?;
        tx.commit().await?;
        Ok(metadata)
    }

    pub async fn delete_terminal_session(
        &self,
        user_id: &str,
        id: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM terminal_sessions WHERE id = ? AND user_id = ? AND NOT EXISTS ( \
                SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_terminal_session_unscoped(&self, id: &str) -> Result<(), StorageError> {
        sqlx::query(
            "DELETE FROM terminal_sessions WHERE id = ? AND NOT EXISTS ( \
                SELECT 1 FROM devices d WHERE d.id = terminal_sessions.device_id AND d.catalog_on_device)",
        )
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // =========================================================================
    // TrustedDevice CRUD
    // =========================================================================

    fn map_trusted_device_row(row: &MySqlRow) -> sqlx::Result<TrustedDevice> {
        Ok(TrustedDevice {
            id: row.try_get(0)?,
            user_id: row.try_get::<Option<String>, _>(1)?.unwrap_or_default(),
            display_name: row.try_get::<Option<String>, _>(2)?.unwrap_or_default(),
            trust_token_hash: row.try_get(3)?,
            user_agent_summary: row.try_get(4)?,
            ip: row.try_get(5)?,
            expires_at: get_dt(row, 6)?,
            created_at: get_dt(row, 7)?,
            last_used_at: get_dt(row, 8)?,
        })
    }

    pub async fn create_trusted_device(&self, td: &TrustedDevice) -> Result<i64, StorageError> {
        let res = sqlx::query(
            "INSERT INTO trusted_devices (user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at, created_at, last_used_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&td.user_id)
        .bind(&td.display_name)
        .bind(&td.trust_token_hash)
        .bind(&td.user_agent_summary)
        .bind(&td.ip)
        .bind(to_db(&td.expires_at))
        .bind(to_db(&td.created_at))
        .bind(to_db(&td.last_used_at))
        .execute(&self.pool)
        .await?;
        Ok(res.last_insert_id() as i64)
    }

    pub async fn get_trusted_device_by_hash(
        &self,
        hash: &str,
    ) -> Result<TrustedDevice, StorageError> {
        sqlx::query(
            "SELECT id, user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at, created_at, last_used_at \
             FROM trusted_devices WHERE trust_token_hash = ?",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_trusted_device_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn update_trusted_device_last_used(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query("UPDATE trusted_devices SET last_used_at = ? WHERE id = ?")
            .bind(to_db(&Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_trusted_devices(
        &self,
        user_id: &str,
    ) -> Result<Vec<TrustedDevice>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at, created_at, last_used_at \
             FROM trusted_devices WHERE user_id = ? ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_trusted_device_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn rename_trusted_device(
        &self,
        user_id: &str,
        id: i64,
        display_name: &str,
    ) -> Result<Option<(String, String)>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT display_name FROM trusted_devices WHERE id = ? AND user_id = ? FOR UPDATE",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(old_row) = row else {
            return Ok(None);
        };
        let old_name: String = old_row.try_get(0)?;
        sqlx::query("UPDATE trusted_devices SET display_name = ? WHERE id = ? AND user_id = ?")
            .bind(display_name)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some((old_name, display_name.to_string())))
    }

    pub async fn delete_trusted_device(&self, user_id: &str, id: i64) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM trusted_devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn clean_expired_trusted_devices(&self) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM trusted_devices WHERE expires_at < ?")
            .bind(to_db(&Utc::now()))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // =========================================================================
    // Migration helpers
    // =========================================================================

    pub async fn backfill_user_id(&self, user_id: &str) -> Result<(i64, i64, i64), StorageError> {
        let mut tx = self.pool.begin().await?;
        let devices = sqlx::query("UPDATE devices SET user_id = ? WHERE user_id = ''")
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
        let sessions = sqlx::query("UPDATE terminal_sessions SET user_id = ? WHERE user_id = ''")
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
        let audits = sqlx::query("UPDATE audit_log SET user_id = ? WHERE user_id = ''")
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
        tx.commit().await?;
        Ok((devices, sessions, audits))
    }

    // =========================================================================
    // Registration tokens (DB-backed, multi-node safe)
    // =========================================================================

    pub async fn create_registration_token(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO registration_tokens (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(to_db(&Utc::now()))
        .bind(to_db(expires_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_registration_token(
        &self,
        token_hash: &str,
    ) -> Result<(String, DateTime<Utc>), StorageError> {
        let row =
            sqlx::query("SELECT user_id, expires_at FROM registration_tokens WHERE token_hash = ?")
                .bind(token_hash)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(StorageError::NotFound)?;
        Ok((row.try_get(0)?, get_dt(&row, 1)?))
    }

    /// Atomically consume a one-time registration token. SELECT … FOR UPDATE
    /// then DELETE inside one transaction — two concurrent consumers cannot
    /// both win (the second finds no row and gets `NotFound`).
    pub async fn consume_registration_token(
        &self,
        token_hash: &str,
    ) -> Result<(String, DateTime<Utc>), StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT user_id, expires_at FROM registration_tokens WHERE token_hash = ? FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StorageError::NotFound)?;
        let user_id: String = row.try_get(0)?;
        let expires_at = get_dt(&row, 1)?;
        let res = sqlx::query("DELETE FROM registration_tokens WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() != 1 {
            return Err(StorageError::QueryFailed(
                "registration token vanished while consuming it".into(),
            ));
        }
        tx.commit().await?;
        Ok((user_id, expires_at))
    }

    pub async fn delete_registration_token(&self, token_hash: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM registration_tokens WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn cleanup_expired_registration_tokens(&self) -> Result<usize, StorageError> {
        let res = sqlx::query("DELETE FROM registration_tokens WHERE expires_at < ?")
            .bind(to_db(&Utc::now()))
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() as usize)
    }

    // =========================================================================
    // Setup tokens (for v3 CLI helper device deployment)
    // =========================================================================

    pub async fn create_setup_token(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO setup_tokens (token_hash, user_id, public_key, server_url, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind("")
        .bind("")
        .bind(to_db(&Utc::now()))
        .bind(to_db(expires_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_setup_token(
        &self,
        token_hash: &str,
    ) -> Result<(String, DateTime<Utc>), StorageError> {
        let row = sqlx::query("SELECT user_id, expires_at FROM setup_tokens WHERE token_hash = ?")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StorageError::NotFound)?;
        Ok((row.try_get(0)?, get_dt(&row, 1)?))
    }

    /// Atomically consume a one-time setup token (same FOR UPDATE + DELETE
    /// pattern as `consume_registration_token`).
    pub async fn consume_setup_token(
        &self,
        token_hash: &str,
    ) -> Result<(String, DateTime<Utc>), StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT user_id, expires_at FROM setup_tokens WHERE token_hash = ? FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StorageError::NotFound)?;
        let user_id: String = row.try_get(0)?;
        let expires_at = get_dt(&row, 1)?;
        let res = sqlx::query("DELETE FROM setup_tokens WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() != 1 {
            return Err(StorageError::QueryFailed(
                "setup token vanished while consuming it".into(),
            ));
        }
        tx.commit().await?;
        Ok((user_id, expires_at))
    }

    pub async fn delete_setup_token(&self, token_hash: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM setup_tokens WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // =========================================================================
    // Setup sessions (Add Device setup flow)
    // =========================================================================

    // `registration_token_hash` is stored as NULL until consumed: MySQL
    // unique indexes ignore NULLs, which replaces the old SQLite partial
    // index (`WHERE registration_token_hash <> ''`). The Rust model keeps
    // `String`, so NULL ↔ "" translation happens in map/create below.

    fn map_setup_session_row(row: &MySqlRow) -> sqlx::Result<SetupSession> {
        Ok(SetupSession {
            setup_id: row.try_get(0)?,
            setup_token_hash: row.try_get(1)?,
            registration_token_hash: row.try_get::<Option<String>, _>(2)?.unwrap_or_default(),
            user_id: row.try_get(3)?,
            state: row.try_get(4)?,
            device_id: row.try_get(5)?,
            device_name: row.try_get(6)?,
            expires_at: get_dt(row, 7)?,
            consumed_at: get_opt_dt(row, 8)?,
            registered_at: get_opt_dt(row, 9)?,
            online_at: get_opt_dt(row, 10)?,
            created_at: get_dt(row, 11)?,
        })
    }

    pub async fn create_setup_session(
        &self,
        setup_id: &str,
        setup_token_hash: &str,
        user_id: &str,
        expires_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO setup_sessions ( \
                setup_id, setup_token_hash, registration_token_hash, user_id, state, device_id, device_name, \
                expires_at, consumed_at, registered_at, online_at, created_at \
            ) VALUES (?, ?, NULL, ?, 'issued', '', '', ?, NULL, NULL, NULL, ?)",
        )
        .bind(setup_id)
        .bind(setup_token_hash)
        .bind(user_id)
        .bind(to_db(expires_at))
        .bind(to_db(&Utc::now()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_setup_session(
        &self,
        setup_id: &str,
        user_id: &str,
    ) -> Result<SetupSession, StorageError> {
        sqlx::query(
            "SELECT setup_id, setup_token_hash, registration_token_hash, user_id, state, device_id, device_name, expires_at, consumed_at, registered_at, online_at, created_at \
             FROM setup_sessions WHERE setup_id = ? AND user_id = ?",
        )
        .bind(setup_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_setup_session_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn mark_setup_session_consumed(
        &self,
        setup_token_hash: &str,
        registration_token_hash: &str,
        consumed_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        if registration_token_hash.is_empty() {
            return Err(StorageError::QueryFailed(
                "registration_token_hash must not be empty".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE setup_sessions \
             SET registration_token_hash = ?, state = 'consumed', consumed_at = ? \
             WHERE setup_token_hash = ? AND state = 'issued'",
        )
        .bind(registration_token_hash)
        .bind(to_db(consumed_at))
        .bind(setup_token_hash)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            let exists = sqlx::query("SELECT 1 FROM setup_sessions WHERE setup_token_hash = ?")
                .bind(setup_token_hash)
                .fetch_optional(&mut *tx)
                .await?;
            if exists.is_none() {
                return Err(StorageError::NotFound);
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn mark_setup_session_registered(
        &self,
        registration_token_hash: &str,
        device_id: &str,
        device_name: &str,
        registered_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        if registration_token_hash.is_empty() {
            return Err(StorageError::NotFound);
        }
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE setup_sessions \
             SET state = 'registered', device_id = ?, device_name = ?, registered_at = ? \
             WHERE registration_token_hash = ? AND state = 'consumed'",
        )
        .bind(device_id)
        .bind(device_name)
        .bind(to_db(registered_at))
        .bind(registration_token_hash)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            let exists =
                sqlx::query("SELECT 1 FROM setup_sessions WHERE registration_token_hash = ?")
                    .bind(registration_token_hash)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_none() {
                return Err(StorageError::NotFound);
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn mark_setup_session_online(
        &self,
        setup_id: &str,
        user_id: &str,
        online_at: &DateTime<Utc>,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE setup_sessions \
             SET state = CASE WHEN expires_at < ? THEN 'expired' ELSE 'online' END, \
                 online_at = CASE WHEN expires_at < ? THEN online_at ELSE ? END \
             WHERE setup_id = ? AND user_id = ? AND state = 'registered'",
        )
        .bind(to_db(online_at))
        .bind(to_db(online_at))
        .bind(to_db(online_at))
        .bind(setup_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            let exists =
                sqlx::query("SELECT 1 FROM setup_sessions WHERE setup_id = ? AND user_id = ?")
                    .bind(setup_id)
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_none() {
                return Err(StorageError::NotFound);
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn expire_setup_session_if_pending(
        &self,
        setup_id: &str,
        user_id: &str,
        now: &DateTime<Utc>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE setup_sessions SET state = 'expired' \
             WHERE setup_id = ? AND user_id = ? AND expires_at < ? \
               AND state IN ('issued', 'consumed', 'registered')",
        )
        .bind(setup_id)
        .bind(user_id)
        .bind(to_db(now))
        .execute(&mut *tx)
        .await?;
        let changed = res.rows_affected() > 0;
        if res.rows_affected() == 0 {
            let exists =
                sqlx::query("SELECT 1 FROM setup_sessions WHERE setup_id = ? AND user_id = ?")
                    .bind(setup_id)
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_none() {
                return Err(StorageError::NotFound);
            }
        }
        tx.commit().await?;
        Ok(changed)
    }

    // =========================================================================
    // User CRUD
    // =========================================================================

    fn map_user_row(row: &MySqlRow) -> sqlx::Result<User> {
        Ok(User {
            id: row.try_get(0)?,
            username: row.try_get(1)?,
            display_name: row.try_get(2)?,
            email: row.try_get(3)?,
            password_hash: row.try_get(4)?,
            role: row.try_get(5)?,
            totp_secret_encrypted: row.try_get(6)?,
            totp_enabled: row.try_get::<bool, _>(7)?,
            status: row.try_get(8)?,
            auth_version: row.try_get::<i64, _>(9)? as u64,
            created_at: get_dt(row, 10)?,
            updated_at: get_dt(row, 11)?,
            file_relay_policy: row.try_get(12)?,
            file_relay_bps: row.try_get::<Option<i64>, _>(13)?.map(|v| v.max(0) as u64),
            p2p_relay_deny: row.try_get::<bool, _>(14)?,
            last_login_at: row
                .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(15)
                .ok()
                .flatten(),
            disabled_at: row
                .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(16)
                .ok()
                .flatten(),
            inactivity_exempt: row.try_get::<Option<bool>, _>(17)?.unwrap_or(false),
            pending_recovery_hint: row.try_get::<Option<String>, _>(18).ok().flatten(),
        })
    }

    pub async fn create_user(&self, u: &User) -> Result<(), StorageError> {
        Self::insert_new_user(&self.pool, u).await
    }

    async fn insert_new_user<'e>(
        executor: impl sqlx::MySqlExecutor<'e>,
        user: &User,
    ) -> Result<(), StorageError> {
        // Read the relay default in the insert statement. Both sign-up
        // paths then persist the policy in effect when the user is created.
        sqlx::query(
            "INSERT INTO users (id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                     ? OR COALESCE((SELECT value NOT IN ('', '1') FROM config WHERE `key` = 'p2p_relay_enabled'), FALSE), \
                     ?, ?, ?)",
        )
        .bind(&user.id)
        .bind(&user.username)
        .bind(&user.display_name)
        .bind(&user.email)
        .bind(&user.password_hash)
        .bind(&user.role)
        .bind(&user.totp_secret_encrypted)
        .bind(user.totp_enabled)
        .bind(&user.status)
        .bind(user.auth_version as i64)
        .bind(to_db(&user.created_at))
        .bind(to_db(&user.updated_at))
        .bind(user.p2p_relay_deny)
        .bind(user.last_login_at.map(|t| to_db(&t)))
        .bind(user.disabled_at.map(|t| to_db(&t)))
        .bind(user.inactivity_exempt)
        .execute(executor)
        .await?;
        Ok(())
    }

    /// Create a user and its first OAuth link in a single transaction so a
    /// first sign-in never leaves an orphaned account (user created, link
    /// failed) or a link without a user. Both unique constraints
    /// (`users.username`, `user_oauth_links(provider_id, external_user_id)`)
    /// are enforced atomically — any violation rolls back both inserts.
    /// Callers must treat `Err` (e.g. a unique-violation race with a
    /// concurrent first sign-in) by re-reading the authoritative link, never
    /// by logging the user in on the username alone.
    pub async fn create_user_and_oauth_link(
        &self,
        user: &User,
        link: &UserOAuthLink,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        Self::insert_new_user(&mut *tx, user).await?;
        sqlx::query(
            "INSERT INTO user_oauth_links (id, user_id, provider_id, external_user_id, external_username, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&link.id)
        .bind(&link.user_id)
        .bind(&link.provider_id)
        .bind(&link.external_user_id)
        .bind(&link.external_username)
        .bind(to_db(&link.created_at))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_user_access(&self, id: &str) -> Result<UserAccess, StorageError> {
        let row = sqlx::query(
            "SELECT id, username, role, status, auth_version, p2p_relay_deny FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StorageError::NotFound)?;
        Ok(UserAccess {
            id: row.try_get(0)?,
            username: row.try_get(1)?,
            role: row.try_get(2)?,
            status: row.try_get(3)?,
            auth_version: row.try_get::<i64, _>(4)? as u64,
            p2p_relay_deny: row.try_get(5)?,
        })
    }

    pub async fn get_user_by_id(&self, id: &str) -> Result<User, StorageError> {
        sqlx::query(
            "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
             FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_user_row(&r))
        .transpose()?
        .ok_or(StorageError::NotFound)
    }

    pub async fn get_user_by_username(&self, username: &str) -> Result<User, StorageError> {
        sqlx::query(
            "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
             FROM users WHERE username = ?",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_user_row(&r))
        .transpose()?
        .ok_or(StorageError::NotFound)
    }

    pub async fn admin_list_users(&self) -> Result<Vec<User>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
             FROM users ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_user_row)
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(StorageError::from)
    }

    pub async fn update_user_password(
        &self,
        user_id: &str,
        password_hash: &str,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE users SET password_hash = ?, auth_version = auth_version + 1, updated_at = ? WHERE id = ?",
        )
        .bind(password_hash)
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        // Issue #182: a password rotation is the operator's standard response
        // to "credentials may be leaked" — the 2FA-bypass trust_token must
        // not survive it (it used to keep working past the rotation).
        sqlx::query("DELETE FROM trusted_devices WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_user_profile(
        &self,
        user_id: &str,
        display_name: &str,
        email: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE users SET display_name = ?, email = ?, updated_at = ? WHERE id = ?")
            .bind(display_name)
            .bind(email)
            .bind(to_db(&Utc::now()))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Consume a TOTP timestep for login (F-3): true iff this step had not
    /// been consumed before. Monotonic high-water-mark CAS with a DELIBERATE
    /// strictness skew: once step t+1 is consumed, an as-yet-unconsumed
    /// step t inside the ±skew window is ALSO refused. That is safe by
    /// construction (authenticator codes only move forward; refusing an
    /// earlier code after a later one can only cost a retry, never accept
    /// a replay) — do not "fix" this into a per-step consumed-set unless
    /// that UX cost is explicitly accepted.
    /// Enable TOTP while consuming the enabling code's timestep, in ONE
    /// conditional statement (codex r5 P2). The two-step consume-then-
    /// enable raced a concurrent setup/disable: the enable wrote the
    /// STALE secret back with a nulled watermark, re-allowing the code
    /// that was just consumed. This version never rewrites the secret —
    /// it only flips `totp_enabled` and advances the watermark, and both
    /// happen only if the row still carries the exact secret the enabling
    /// code was verified against. Zero rows = already used, rotated away,
    /// or no such user: the caller reports it as a used/invalid code.
    pub async fn enable_user_totp_consuming(
        &self,
        user_id: &str,
        step: u64,
        secret_encrypted: &str,
    ) -> Result<bool, StorageError> {
        let step = step as i64;
        let res = sqlx::query(
            "UPDATE users SET totp_last_consumed_step = ?, totp_enabled = TRUE, updated_at = ? \
             WHERE id = ? AND totp_secret_encrypted = ? \
               AND (totp_last_consumed_step IS NULL OR totp_last_consumed_step < ?)",
        )
        .bind(step)
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .bind(secret_encrypted)
        .bind(step)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Consume TOTP timestep `step` for `user_id` — bound to the exact
    /// secret blob the caller verified against (4.2.32 audit F-3 slow
    /// batch): a concurrent secret change makes the comparison miss, so an
    /// old flow's late consume can neither spend the NEW secret's fresh
    /// ledger nor resurrect the old one.
    pub async fn record_totp_step(
        &self,
        user_id: &str,
        step: u64,
        secret_encrypted: &str,
    ) -> Result<bool, StorageError> {
        let step = step as i64;
        let res = sqlx::query(
            "UPDATE users SET totp_last_consumed_step = ? \
             WHERE id = ? AND totp_secret_encrypted = ? \
               AND (totp_last_consumed_step IS NULL OR totp_last_consumed_step < ?)",
        )
        .bind(step)
        .bind(user_id)
        .bind(secret_encrypted)
        .bind(step)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn revoke_user_sessions(&self, user_id: &str) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE users SET auth_version = auth_version + 1, updated_at = ? WHERE id = ?",
        )
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        // Issue #182: "log out all devices" must also kill the 2FA-bypass
        // trust_tokens, not just the JWTs.
        sqlx::query("DELETE FROM trusted_devices WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(changed)
    }

    pub async fn update_user_status(
        &self,
        user_id: &str,
        status: &str,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        // Deactivating an active admin reduces the active-admin set — the
        // final-admin guard must hold under the same lock as the UPDATE
        // (#215-3; a queued demotion/deletion must not land at zero admins).
        if status != "active" {
            guard_admin_reduction_tx(&mut tx, user_id).await?;
        }
        // #28: every admin transition INTO active is a fresh start for the
        // inactivity clock (also covers the disabled_inactive -> disabled
        // -> active two-hop that would otherwise keep a stale last_login_at
        // and get re-disabled by the next sweep); leaving active clears the
        // auto-disable timestamp so it cannot leak into other semantics.
        let entering_active = status == "active";
        let sql = if entering_active {
            "UPDATE users SET status = ?, auth_version = auth_version + 1, updated_at = ?, \
             last_login_at = ?, disabled_at = NULL WHERE id = ? AND status <> ?"
        } else {
            "UPDATE users SET status = ?, auth_version = auth_version + 1, updated_at = ?, \
             disabled_at = NULL WHERE id = ? AND status <> ?"
        };
        let mut q = sqlx::query(sql).bind(status).bind(to_db(&Utc::now()));
        if entering_active {
            q = q.bind(to_db(&Utc::now()));
        }
        let changed = q
            .bind(user_id)
            .bind(status)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        if changed {
            // Issue #182: disabling (or re-enabling) an account must also kill
            // its 2FA-bypass trust_tokens.
            sqlx::query("DELETE FROM trusted_devices WHERE user_id = ?")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(changed)
    }

    pub async fn update_user_role(&self, user_id: &str, role: &str) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        // Demotion reduces the active-admin set — same final-admin guard as
        // account deletion and deactivation (#215-3).
        if role != "admin" {
            guard_admin_reduction_tx(&mut tx, user_id).await?;
        }
        let changed = sqlx::query(
            "UPDATE users SET role = ?, auth_version = auth_version + 1, updated_at = ? \
             WHERE id = ? AND role <> ?",
        )
        .bind(role)
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .bind(role)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        tx.commit().await?;
        Ok(changed)
    }

    /// Per-user file-transfer relay policy override (see omts::file_relay).
    /// `policy` is one of the USER_POLICY_* strings (or NULL = follow the
    /// global default); `bps` is only Some for the `custom` policy. The
    /// policy is not a credential — auth_version stays untouched. Returns
    /// Ok(false) when the user does not exist.
    pub async fn update_user_file_relay(
        &self,
        user_id: &str,
        policy: Option<&str>,
        bps: Option<u64>,
    ) -> Result<bool, StorageError> {
        let result = sqlx::query(
            "UPDATE users SET file_relay_policy = ?, file_relay_bps = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(policy)
        .bind(bps.map(|v| v as i64))
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        // MySQL reports CHANGED rows by default: an identical write lands as
        // 0 — disambiguate it from a missing user before answering.
        if result.rows_affected() > 0 {
            return Ok(true);
        }
        let exists = sqlx::query("SELECT id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(exists.is_some())
    }

    /// Per-user P2P relay-fallback deny override (see omts::p2p_policy).
    /// `deny = false` allows the fallback (subject to the global
    /// `p2p_relay_enabled` master switch), `true` denies it. Not a
    /// credential — auth_version stays untouched. Returns Ok(false) when
    /// the user does not exist.
    pub async fn update_user_p2p_relay(
        &self,
        user_id: &str,
        deny: bool,
    ) -> Result<bool, StorageError> {
        let result =
            sqlx::query("UPDATE users SET p2p_relay_deny = ?, updated_at = ? WHERE id = ?")
                .bind(deny)
                .bind(to_db(&Utc::now()))
                .bind(user_id)
                .execute(&self.pool)
                .await?;
        // sqlx negotiates CLIENT_FOUND_ROWS, so rows_affected counts MATCHED
        // rows: an identical rewrite still reports 1. Only a 0 can mean a
        // missing user — disambiguate before answering.
        if result.rows_affected() > 0 {
            return Ok(true);
        }
        let exists = sqlx::query("SELECT id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(exists.is_some())
    }

    /// One-time relay-policy migration (named
    /// `p2p_relay_allowlist_to_users`; see docs/contracts/p2p-data-plane.md
    /// §7): backfill the retired global allowlist into the per-user
    /// `p2p_relay_deny` flag. In `allowlist` mode every user whose username
    /// is NOT in the CSV is denied; `all`/unset denies nobody.
    ///
    /// Correctness under concurrency and failure: a named GET_LOCK
    /// serializes concurrent nodes; the ledger check and the legacy-key
    /// reads run on that same locked connection, and the backfill UPDATE
    /// plus the completion mark commit atomically in ONE transaction — a
    /// crash anywhere before the commit leaves the migration unmarked and
    /// the next boot retries. Config read errors propagate (a transient
    /// failure must never be mistaken for "key absent" — that would bake
    /// the wrong policy in). Returns `(already_applied, newly_denied)`.
    pub async fn migrate_p2p_relay_allowlist(&self) -> Result<(bool, u64), StorageError> {
        const LOCK_NAME: &str = "omts_migration_p2p_relay_allowlist_to_users";
        let mut conn = self.pool.acquire().await?;
        let locked: i64 = sqlx::query_scalar("SELECT GET_LOCK(?, 60)")
            .bind(LOCK_NAME)
            .fetch_one(&mut *conn)
            .await?;
        if locked != 1 {
            return Err(StorageError::QueryFailed(format!(
                "timed out acquiring migration lock {LOCK_NAME}"
            )));
        }
        let result = Self::migrate_p2p_relay_allowlist_locked(&mut conn).await;
        // The lock is session-scoped: release it explicitly, because the
        // pooled connection survives this call.
        let _: Result<i64, _> = sqlx::query_scalar("SELECT RELEASE_LOCK(?)")
            .bind(LOCK_NAME)
            .fetch_one(&mut *conn)
            .await;
        result
    }

    async fn migrate_p2p_relay_allowlist_locked(
        conn: &mut sqlx::mysql::MySqlConnection,
    ) -> Result<(bool, u64), StorageError> {
        const MIGRATION_NAME: &str = "p2p_relay_allowlist_to_users";
        // Legacy key names (retired 2026-09-16): read-only, only by this
        // migration. They stay in the config table so a mixed-version
        // window or a rollback keeps old binaries evaluating their
        // previous policy.
        const LEGACY_KEY_RELAY_MODE: &str = "p2p_relay_mode";
        const LEGACY_KEY_RELAY_ALLOWLIST: &str = "p2p_relay_allowlist";

        let applied: Option<String> = sqlx::query("SELECT name FROM migrations WHERE name = ?")
            .bind(MIGRATION_NAME)
            .fetch_optional(&mut *conn)
            .await?
            .map(|row| row.try_get(0))
            .transpose()?;
        if applied.is_some() {
            return Ok((true, 0));
        }

        // get_config semantics: an absent key reads back as an empty
        // string; a DATABASE error is an Err and aborts the migration.
        let mode: Option<String> = sqlx::query("SELECT value FROM config WHERE `key` = ?")
            .bind(LEGACY_KEY_RELAY_MODE)
            .fetch_optional(&mut *conn)
            .await?
            .map(|row| row.try_get(0))
            .transpose()?;

        let mut tx = conn.begin().await?;
        let mut denied = 0u64;
        if mode.as_deref().map(str::trim) == Some("allowlist") {
            let csv: Option<String> = sqlx::query("SELECT value FROM config WHERE `key` = ?")
                .bind(LEGACY_KEY_RELAY_ALLOWLIST)
                .fetch_optional(&mut *tx)
                .await?
                .map(|row| row.try_get(0))
                .transpose()?;
            let csv = csv.unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            let mut keep: Vec<String> = Vec::new();
            for part in csv.split(',') {
                let p = part.trim();
                // Deliberately no validity filtering beyond trim/empty —
                // this mirrors exactly what the old runtime matching saw.
                if !p.is_empty() && seen.insert(p.to_string()) {
                    keep.push(p.to_string());
                }
            }
            let mut qb = sqlx::QueryBuilder::new(
                "UPDATE users SET p2p_relay_deny = 1 WHERE p2p_relay_deny = 0",
            );
            if !keep.is_empty() {
                qb.push(" AND username NOT IN (");
                let mut sep = qb.separated(", ");
                for name in &keep {
                    sep.push_bind(name);
                }
                sep.push_unseparated(")");
            }
            denied = qb.build().execute(&mut *tx).await?.rows_affected();
        }
        sqlx::query(
            "INSERT INTO migrations (name) VALUES (?) \
             ON DUPLICATE KEY UPDATE name = name",
        )
        .bind(MIGRATION_NAME)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((false, denied))
    }

    /// Set the TOTP secret / enabled flag. The consumed-step watermark is
    /// reset ONLY when the secret actually changes: a new secret starts a
    /// fresh replay ledger, while enabling the staged secret PRESERVES the
    /// step the enabling code just consumed (4.2.32 audit F-3 slow batch —
    /// consumption is bound to the secret's lifecycle, not the bare user
    /// id). The enable path itself is one atomic statement
    /// (`enable_user_totp_consuming`); this setter serves setup/disable/
    /// rotation, where there is no step to preserve.
    pub async fn update_user_totp(
        &self,
        user_id: &str,
        secret_encrypted: &str,
        enabled: bool,
    ) -> Result<(), StorageError> {
        sqlx::query(
            // The watermark IF must run BEFORE the secret assignment:
            // MySQL evaluates UPDATE assignments left-to-right and a
            // later assignment sees the NEW value of an earlier column —
            // so a TRAILING comparison would read the already-updated
            // secret, match on every call (old == new), and wrongly
            // PRESERVE the watermark across rotations/disables (codex r6
            // note: the failure mode is retention, not reset).
            "UPDATE users SET \
             totp_last_consumed_step = IF(totp_secret_encrypted = ?, totp_last_consumed_step, NULL), \
             totp_secret_encrypted = ?, totp_enabled = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(secret_encrypted)
        .bind(secret_encrypted)
        .bind(enabled)
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// `setup`'s write (issue #16 W1-07): store a fresh secret with 2FA
    /// off, and only while 2FA is still off. `setup` and `enable` running
    /// side by side — setup reads "off", enable turns it on, setup writes —
    /// would otherwise hand back a fresh secret with the just-enabled second
    /// factor turned off again. `Ok(false)`: nothing was written, 2FA is on
    /// (or there is no such user). The watermark rule is the setter's.
    pub async fn stage_user_totp_secret(
        &self,
        user_id: &str,
        secret_encrypted: &str,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE users SET \
             totp_last_consumed_step = IF(totp_secret_encrypted = ?, totp_last_consumed_step, NULL), \
             totp_secret_encrypted = ?, totp_enabled = FALSE, updated_at = ? \
             WHERE id = ? AND totp_enabled = FALSE",
        )
        .bind(secret_encrypted)
        .bind(secret_encrypted)
        .bind(to_db(&Utc::now()))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    // =========================================================================
    // Inactivity sweep (#28)
    // =========================================================================

    /// Login-finish transaction (#28): called only after the caller's
    /// authentication FULLY succeeded (password+TOTP / trusted device /
    /// OAuth verified). Atomically either
    ///  - recovers a `disabled_inactive` account (status, disabled_at,
    ///    last_login_at, auth_version+1 — the caller MUST sign the JWT
    ///    from the returned snapshot, not from its pre-auth read), or
    ///  - refreshes last_login_at for an active account (skip when the
    ///    stored value is <1h old, to bound write amplification), or
    ///  - rejects (admin-disabled account, or the row changed under us —
    ///    auth_version moved between the caller's credential check and
    ///    this transaction; the DB verdict wins).
    pub async fn complete_login(
        &self,
        user_id: &str,
        auth_version_at_auth: u64,
    ) -> Result<CompleteLoginOutcome, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
             FROM users WHERE id = ? FOR UPDATE",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .map(|r| Self::map_user_row(&r))
        .transpose()?
        .ok_or(StorageError::NotFound)?;

        let now = to_db(&Utc::now());
        // The auth_version check applies to EVERY branch (codex impl
        // review P1-2): a row that changed under the credential check
        // (concurrent password change, logout-all, disable+recovery)
        // must not mint a JWT from stale authentication, active or not.
        if row.auth_version != auth_version_at_auth {
            tx.rollback().await?;
            return Ok(CompleteLoginOutcome::Rejected);
        }
        let prev_disabled_at = row.disabled_at;
        match row.status.as_str() {
            "disabled_inactive" => {
                sqlx::query(
                    "UPDATE users SET status = 'active', disabled_at = NULL, \
                     last_login_at = ?, auth_version = auth_version + 1, updated_at = ? \
                     WHERE id = ? AND status = 'disabled_inactive' AND auth_version = ?",
                )
                .bind(now)
                .bind(now)
                .bind(user_id)
                .bind(auth_version_at_auth as i64)
                .execute(&mut *tx)
                .await?;
                // Same revocation semantics as update_user_status on a
                // status change: the trust tokens died at disable time;
                // re-clearing is idempotent and keeps one rule.
                sqlx::query("DELETE FROM trusted_devices WHERE user_id = ?")
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                let user = sqlx::query(
                    "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
                     FROM users WHERE id = ?",
                )
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
                let user = Self::map_user_row(&user)?;
                tx.commit().await?;
                Ok(CompleteLoginOutcome::Allowed {
                    user,
                    recovered: true,
                    recovered_disabled_at: prev_disabled_at,
                })
            }
            "active" => {
                let fresh = row
                    .last_login_at
                    .map(|t| Utc::now() - t < chrono::Duration::hours(1))
                    .unwrap_or(false);
                if !fresh {
                    sqlx::query("UPDATE users SET last_login_at = ?, updated_at = ? WHERE id = ?")
                        .bind(now)
                        .bind(now)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                }
                if !fresh {
                    // Keep the returned snapshot consistent with the row
                    // we just wrote (the pre-UPDATE `row` still carries
                    // the old last_login_at).
                    let updated = sqlx::query(
                        "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at, file_relay_policy, file_relay_bps, p2p_relay_deny, last_login_at, disabled_at, inactivity_exempt, pending_recovery_hint \
                         FROM users WHERE id = ?",
                    )
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    let updated = Self::map_user_row(&updated)?;
                    tx.commit().await?;
                    return Ok(CompleteLoginOutcome::Allowed {
                        user: updated,
                        recovered: false,
                        recovered_disabled_at: None,
                    });
                }
                tx.commit().await?;
                Ok(CompleteLoginOutcome::Allowed {
                    user: row,
                    recovered: false,
                    recovered_disabled_at: None,
                })
            }
            _ => {
                tx.rollback().await?;
                Ok(CompleteLoginOutcome::Rejected)
            }
        }
    }

    /// Disable pass of the inactivity sweep (#28): every active non-admin
    /// non-exempt user whose COALESCE(last_login_at, created_at) is older
    /// than `cutoff` moves to `disabled_inactive` with disabled_at=NOW()
    /// and auth_version+1 (kicks live sessions via the browser heartbeat
    /// re-check), trusted_devices cleared. The conditional UPDATE makes
    /// concurrent sweeps on other nodes harmless. Returns the ids actually
    /// disabled by THIS call (for metrics/log).
    pub async fn sweep_disable_inactive(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<Vec<String>, StorageError> {
        let mut tx = self.pool.begin().await?;
        // Lock candidates first so the trusted_devices clear and the
        // id list agree with the UPDATE (MySQL has no RETURNING).
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM users WHERE status = 'active' AND role <> 'admin' \
             AND inactivity_exempt = FALSE AND COALESCE(last_login_at, created_at) < ? \
             FOR UPDATE",
        )
        .bind(to_db(&cutoff))
        .fetch_all(&mut *tx)
        .await?;
        if ids.is_empty() {
            tx.commit().await?;
            return Ok(ids);
        }
        let changed = sqlx::query(
            "UPDATE users SET status = 'disabled_inactive', disabled_at = NOW(3), \
             auth_version = auth_version + 1, updated_at = ? \
             WHERE status = 'active' AND role <> 'admin' AND inactivity_exempt = FALSE \
             AND COALESCE(last_login_at, created_at) < ?",
        )
        .bind(to_db(&Utc::now()))
        .bind(to_db(&cutoff))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        debug_assert_eq!(
            changed as usize,
            ids.len(),
            "FOR UPDATE set changed under lock"
        );
        if changed > 0 {
            let mut qb = sqlx::QueryBuilder::new("DELETE FROM trusted_devices WHERE user_id IN (");
            let mut separated = qb.separated(", ");
            for id in &ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            qb.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// Candidate ids for the delete pass (#28) — advisory pre-filter
    /// without locks; `sweep_delete_inactive` re-verifies eligibility
    /// under the row lock in the deletion transaction itself, so a
    /// candidate that recovered in between is simply skipped.
    pub async fn sweep_delete_candidates(
        &self,
        cutoff: DateTime<Utc>,
    ) -> Result<Vec<String>, StorageError> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM users WHERE status = 'disabled_inactive' \
             AND role <> 'admin' AND inactivity_exempt = FALSE AND disabled_at < ?",
        )
        .bind(to_db(&cutoff))
        .fetch_all(&self.pool)
        .await?)
    }

    /// Delete pass of the inactivity sweep (#28): one user, one
    /// transaction — eligibility is re-verified under the row lock
    /// (status still disabled_inactive, disabled_at past `cutoff`,
    /// still not exempt, still not admin), then the shared cascade core
    /// runs in the SAME transaction. No intermediate state is persisted:
    /// a crash rolls back and the next sweep retries.
    pub async fn sweep_delete_inactive(
        &self,
        user_id: &str,
        cutoff: DateTime<Utc>,
    ) -> Result<Option<DeleteUserStats>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let eligible: Option<(String, chrono::NaiveDateTime)> = sqlx::query_as(
            "SELECT id, disabled_at FROM users WHERE id = ? AND status = 'disabled_inactive' \
             AND role <> 'admin' AND inactivity_exempt = FALSE AND disabled_at < ? \
             FOR UPDATE",
        )
        .bind(user_id)
        .bind(to_db(&cutoff))
        .fetch_optional(&mut *tx)
        .await?;
        if eligible.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let stats = Self::delete_user_cascade_core(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(Some(stats))
    }

    /// Park a one-shot recovery hint for the next session to claim (#28).
    pub async fn set_pending_recovery_hint(
        &self,
        user_id: &str,
        hint_json: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE users SET pending_recovery_hint = ? WHERE id = ?")
            .bind(hint_json)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Claim the parked recovery hint (#28): returns and clears it.
    pub async fn take_recovery_hint(&self, user_id: &str) -> Result<Option<String>, StorageError> {
        let mut tx = self.pool.begin().await?;
        // Option<Option<String>>: outer None = user missing, inner None =
        // no parked hint.
        let hint: Option<Option<String>> =
            sqlx::query_scalar("SELECT pending_recovery_hint FROM users WHERE id = ? FOR UPDATE")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let hint = match hint {
            Some(inner) => inner,
            None => {
                tx.rollback().await?;
                return Ok(None);
            }
        };
        if hint.is_some() {
            sqlx::query("UPDATE users SET pending_recovery_hint = NULL WHERE id = ?")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(hint)
    }

    /// Set/clear the inactivity whitelist flag (#28). Idempotent by
    /// existence, not by change: re-setting the same value succeeds —
    /// only a MISSING user reports false (a `<> ?` guard would make
    /// retries after a successful first set look like 404s; codex impl
    /// review P2).
    pub async fn update_user_inactivity_exempt(
        &self,
        user_id: &str,
        exempt: bool,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<String> =
            sqlx::query_scalar("SELECT id FROM users WHERE id = ? FOR UPDATE")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query("UPDATE users SET inactivity_exempt = ?, updated_at = ? WHERE id = ?")
            .bind(exempt)
            .bind(to_db(&Utc::now()))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn count_users(&self) -> Result<i64, StorageError> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?)
    }

    /// Self-service hard account deletion (#215-3). Removes every row keyed
    /// to the user in ONE transaction and leaves a single anonymized audit
    /// row (user_id = '', counts only) as the deletion marker. Any error
    /// rolls the whole cascade back.
    ///
    /// Refuses with [`StorageError::LastActiveAdmin`] when the target is the
    /// last active admin (same in-transaction guard as demotion /
    /// deactivation — all three reduction paths recount under the same lock).
    ///
    /// Residuals (documented in #215): other nodes' live connections are not
    /// kicked from here (callers do it for this node); in-flight requests in
    /// a millisecond window can still write orphan rows keyed to the (random
    /// UUID) deleted ids — inert, and swept by `sweep_orphan_user_data`.
    pub async fn delete_user_cascade(
        &self,
        user_id: &str,
    ) -> Result<DeleteUserStats, StorageError> {
        let mut tx = self.pool.begin().await?;

        // Final-admin guard (no-op unless the target is an active admin).
        guard_admin_reduction_tx(&mut tx, user_id).await?;

        let stats = Self::delete_user_cascade_core(&mut tx, user_id).await?;

        tx.commit().await?;
        Ok(stats)
    }

    /// Pure cascade body shared by the self-service deletion and the
    /// inactivity sweep's delete pass (#28): every row keyed to the user,
    /// minus the caller-specific guards and the transaction lifecycle.
    /// Callers must already hold the target user's row lock (FOR UPDATE):
    /// the sweep re-verifies eligibility under it, the self-service path
    /// holds the admin-reduction guard. Lock-ordering note (#28 codex r2):
    /// this core never touches the admin set, so it cannot deadlock
    /// against admin operations that lock the admin rows first.
    async fn delete_user_cascade_core(
        tx: &mut sqlx::Transaction<'_, MySql>,
        user_id: &str,
    ) -> Result<DeleteUserStats, StorageError> {
        // Parent ids first — signed_meta / device_tokens are keyed by them.
        let session_ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM terminal_sessions WHERE user_id = ?")
                .bind(user_id)
                .fetch_all(&mut **tx)
                .await?;
        let device_ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM devices WHERE user_id = ?")
                .bind(user_id)
                .fetch_all(&mut **tx)
                .await?;

        let mut stats = DeleteUserStats::default();

        // signed_meta: two scopes, each keyed to its own parent table. OR
        // branches are parenthesized (both filter the shared scope_id).
        if !session_ids.is_empty() {
            let mut qb = sqlx::QueryBuilder::new(
                "DELETE FROM signed_meta WHERE (scope = 'session' AND scope_id IN (",
            );
            let mut separated = qb.separated(", ");
            for id in &session_ids {
                separated.push_bind(id);
            }
            separated.push_unseparated("))");
            stats.signed_meta = qb.build().execute(&mut **tx).await?.rows_affected();
        }
        if !device_ids.is_empty() {
            let mut qb = sqlx::QueryBuilder::new(
                "DELETE FROM signed_meta WHERE (scope = 'device' AND scope_id IN (",
            );
            let mut separated = qb.separated(", ");
            for id in &device_ids {
                separated.push_bind(id);
            }
            separated.push_unseparated("))");
            stats.signed_meta += qb.build().execute(&mut **tx).await?.rows_affected();
        }

        // oauth_states: payload is a serde_json document whose user_id (when
        // present) binds the state to an account. Parse precisely — no text
        // matching (codex r1).
        let states: Vec<(String, String)> =
            sqlx::query_as("SELECT state_key, payload FROM oauth_states")
                .fetch_all(&mut **tx)
                .await?;
        let state_keys: Vec<String> = states
            .into_iter()
            .filter(|(_, payload)| {
                serde_json::from_str::<serde_json::Value>(payload)
                    .ok()
                    .and_then(|v| v.get("user_id").and_then(|u| u.as_str()).map(String::from))
                    .as_deref()
                    == Some(user_id)
            })
            .map(|(state_key, _)| state_key)
            .collect();
        if !state_keys.is_empty() {
            let mut qb = sqlx::QueryBuilder::new("DELETE FROM oauth_states WHERE state_key IN (");
            let mut separated = qb.separated(", ");
            for key in &state_keys {
                separated.push_bind(key);
            }
            separated.push_unseparated(")");
            stats.oauth_states = qb.build().execute(&mut **tx).await?.rows_affected();
        }

        stats.user_peers = sqlx::query("DELETE FROM user_peers WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.user_peer_lan_keys =
            sqlx::query("DELETE FROM user_peer_lan_keys WHERE user_id = ?")
                .bind(user_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        stats.peer_pop_nonces = sqlx::query("DELETE FROM peer_pop_nonces WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.user_prefs = sqlx::query("DELETE FROM user_prefs WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.user_oauth_links = sqlx::query("DELETE FROM user_oauth_links WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.trusted_devices = sqlx::query("DELETE FROM trusted_devices WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.login_tickets = sqlx::query("DELETE FROM login_tickets WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.registration_tokens =
            sqlx::query("DELETE FROM registration_tokens WHERE user_id = ?")
                .bind(user_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        stats.setup_tokens = sqlx::query("DELETE FROM setup_tokens WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.setup_sessions = sqlx::query("DELETE FROM setup_sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.pubkey_fp_change_log =
            sqlx::query("DELETE FROM pubkey_fp_change_log WHERE user_id = ?")
                .bind(user_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        stats.audit_log = sqlx::query("DELETE FROM audit_log WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();

        if !device_ids.is_empty() {
            let mut qb = sqlx::QueryBuilder::new("DELETE FROM device_tokens WHERE device_id IN (");
            let mut separated = qb.separated(", ");
            for id in &device_ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            stats.device_tokens = qb.build().execute(&mut **tx).await?.rows_affected();
            // #28: device_connections has no FK to devices (multi-node
            // lease rows are refreshed by whichever node holds the
            // transport) — without this, deleted devices' connection
            // rows linger forever and other nodes' epoch checks never
            // notice the owner is gone.
            let mut qb =
                sqlx::QueryBuilder::new("DELETE FROM device_connections WHERE device_id IN (");
            let mut separated = qb.separated(", ");
            for id in &device_ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            qb.build().execute(&mut **tx).await?;
        }
        stats.terminal_sessions = sqlx::query("DELETE FROM terminal_sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        stats.devices = sqlx::query("DELETE FROM devices WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();

        stats.users = sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user_id)
            .execute(&mut **tx)
            .await?
            .rows_affected();

        // The deletion marker: the user's own audit rows are gone above, so
        // this transactional insert is the only trace. Counts only — never
        // username / device name / IP (codex r2). Failing insert rolls the
        // whole deletion back.
        if stats.users > 0 {
            sqlx::query(
                "INSERT INTO audit_log (user_id, device_id, action, source_ip, token_prefix, details, created_at) \
                 VALUES ('', '', 'account_deleted', '', '', ?, ?)",
            )
            .bind(
                serde_json::json!({
                    "devices": stats.devices,
                    "terminal_sessions": stats.terminal_sessions,
                    "trusted_devices": stats.trusted_devices,
                    "oauth_links": stats.user_oauth_links,
                })
                .to_string(),
            )
            .bind(to_db(&Utc::now()))
            .execute(&mut **tx)
            .await?;
        }
        Ok(stats)
    }

    /// Device ids owned by a user, for connection teardown ahead of/after
    /// `delete_user_cascade` (#215-3).
    pub async fn device_ids_for_user(&self, user_id: &str) -> Result<Vec<String>, StorageError> {
        Ok(
            sqlx::query_scalar("SELECT id FROM devices WHERE user_id = ?")
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Periodic sweep for orphan rows keyed to user ids that no longer exist
    /// (deletion commit + in-flight write race, #215-3). Inert by
    /// construction — random UUIDs never reattach — swept for hygiene.
    pub async fn sweep_orphan_user_data(&self) -> Result<u64, StorageError> {
        const ORPHAN_USER_SWEEPS: &[&str] = &[
            "DELETE FROM user_prefs WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM user_oauth_links WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM trusted_devices WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM login_tickets WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM registration_tokens WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM setup_tokens WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM setup_sessions WHERE user_id NOT IN (SELECT id FROM users)",
            "DELETE FROM pubkey_fp_change_log WHERE user_id NOT IN (SELECT id FROM users)",
        ];
        let mut total = 0u64;
        for sql in ORPHAN_USER_SWEEPS {
            total += sqlx::query(*sql).execute(&self.pool).await?.rows_affected();
        }
        // Orphan audit rows can be recreated after a deletion commit by an
        // in-flight set-password/change request (insert_audit racing the
        // cascade, #215-3 codex impl r1 P1-2). Keep the anonymized markers
        // (user_id = '') — they are the deletion record itself.
        total += sqlx::query(
            "DELETE FROM audit_log WHERE user_id <> '' AND user_id NOT IN (SELECT id FROM users)",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        // signed_meta keyed to vanished parents, per scope.
        total += sqlx::query(
            "DELETE FROM signed_meta WHERE (scope = 'session' AND scope_id NOT IN (SELECT id FROM terminal_sessions)) \
             OR (scope = 'device' AND scope_id NOT IN (SELECT id FROM devices))",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(total)
    }

    // =========================================================================
    // OAuth Provider CRUD
    // =========================================================================

    fn map_oauth_provider_row(row: &MySqlRow) -> sqlx::Result<OAuthProvider> {
        Ok(OAuthProvider {
            id: row.try_get(0)?,
            display_name: row.try_get(1)?,
            provider_type: row.try_get(2)?,
            app_id: row.try_get(3)?,
            app_secret_encrypted: row.try_get(4)?,
            redirect_uri: row.try_get(5)?,
            redirect_uris: serde_json::from_str(
                &row.try_get::<String, _>(6)
                    .unwrap_or_else(|_| "{}".to_string()),
            )
            .unwrap_or_default(),
            native_callback_supported: row.try_get::<bool, _>(7)?,
            native_callback_registered: row.try_get::<bool, _>(8)?,
            enabled: row.try_get::<bool, _>(9)?,
            config_json: row.try_get(10)?,
            // Column may be absent right after migration on first boot of an
            // older layout; default FALSE rather than failing the read.
            native_scope_confirmed: row.try_get(11).unwrap_or(false),
            created_at: get_dt(row, 12)?,
            updated_at: get_dt(row, 13)?,
        })
    }

    pub async fn create_oauth_provider(&self, p: &OAuthProvider) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO oauth_providers (id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, native_scope_confirmed, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&p.id)
        .bind(&p.display_name)
        .bind(&p.provider_type)
        .bind(&p.app_id)
        .bind(&p.app_secret_encrypted)
        .bind(&p.redirect_uri)
        .bind(
            serde_json::to_string(&p.redirect_uris)
                .map_err(|e| StorageError::QueryFailed(format!("redirect_uris_json: {e}")))?,
        )
        .bind(p.native_callback_supported)
        .bind(p.native_callback_registered)
        .bind(p.enabled)
        .bind(&p.config_json)
        .bind(p.native_scope_confirmed)
        .bind(to_db(&p.created_at))
        .bind(to_db(&p.updated_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_oauth_provider(&self, id: &str) -> Result<OAuthProvider, StorageError> {
        sqlx::query(
            "SELECT id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, native_scope_confirmed, created_at, updated_at \
             FROM oauth_providers WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_oauth_provider_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn list_oauth_providers(&self) -> Result<Vec<OAuthProvider>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, native_scope_confirmed, created_at, updated_at \
             FROM oauth_providers ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_oauth_provider_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub async fn list_enabled_oauth_providers(&self) -> Result<Vec<OAuthProvider>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, native_scope_confirmed, created_at, updated_at \
             FROM oauth_providers WHERE enabled = 1 ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_oauth_provider_row)
            .collect::<sqlx::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// The login page needs no credentials, callback URLs or provider configuration.
    pub async fn list_public_oauth_providers(
        &self,
    ) -> Result<Vec<OAuthProviderPublic>, StorageError> {
        sqlx::query(
            "SELECT id, display_name, provider_type, native_callback_supported, native_callback_registered \
             FROM oauth_providers WHERE enabled = 1 ORDER BY created_at ASC",
        )
        .try_map(|row: MySqlRow| Ok(OAuthProviderPublic {
            id: row.try_get(0)?,
            display_name: row.try_get(1)?,
            provider_type: row.try_get(2)?,
            native_callback_supported: row.try_get(3)?,
            native_callback_registered: row.try_get(4)?,
        }))
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn update_oauth_provider(&self, p: &OAuthProvider) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE oauth_providers SET display_name = ?, provider_type = ?, app_id = ?, \
             app_secret_encrypted = ?, redirect_uri = ?, redirect_uris_json = ?, \
             native_callback_supported = ?, native_callback_registered = ?, \
             enabled = ?, config_json = ?, native_scope_confirmed = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&p.display_name)
        .bind(&p.provider_type)
        .bind(&p.app_id)
        .bind(&p.app_secret_encrypted)
        .bind(&p.redirect_uri)
        .bind(
            serde_json::to_string(&p.redirect_uris)
                .map_err(|e| StorageError::QueryFailed(format!("redirect_uris_json: {e}")))?,
        )
        .bind(p.native_callback_supported)
        .bind(p.native_callback_registered)
        .bind(p.enabled)
        .bind(&p.config_json)
        .bind(p.native_scope_confirmed)
        .bind(to_db(&Utc::now()))
        .bind(&p.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_oauth_provider_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE oauth_providers SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(enabled)
            .bind(to_db(&Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_oauth_provider(&self, id: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM oauth_providers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // =========================================================================
    // User OAuth Link CRUD
    // =========================================================================

    fn map_user_oauth_link_row(row: &MySqlRow) -> sqlx::Result<UserOAuthLink> {
        Ok(UserOAuthLink {
            id: row.try_get(0)?,
            user_id: row.try_get(1)?,
            provider_id: row.try_get(2)?,
            external_user_id: row.try_get(3)?,
            external_username: row.try_get(4)?,
            created_at: get_dt(row, 5)?,
        })
    }

    pub async fn create_user_oauth_link(&self, link: &UserOAuthLink) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO user_oauth_links (id, user_id, provider_id, external_user_id, external_username, created_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&link.id)
        .bind(&link.user_id)
        .bind(&link.provider_id)
        .bind(&link.external_user_id)
        .bind(&link.external_username)
        .bind(to_db(&link.created_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_user_oauth_link_if_auth_current(
        &self,
        link: &UserOAuthLink,
        auth_version: u64,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "INSERT INTO user_oauth_links (id, user_id, provider_id, external_user_id, external_username, created_at) \
             SELECT ?, ?, ?, ?, ?, ? FROM users \
             WHERE id = ? AND status = 'active' AND auth_version = ?",
        )
        .bind(&link.id)
        .bind(&link.user_id)
        .bind(&link.provider_id)
        .bind(&link.external_user_id)
        .bind(&link.external_username)
        .bind(to_db(&link.created_at))
        .bind(&link.user_id)
        .bind(auth_version as i64)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Insert a user ↔ provider identity binding only if the provider still
    /// exists and is enabled AND the user is active at `auth_version`. The
    /// provider row is locked (`SELECT … FOR UPDATE`) for the whole
    /// transaction: an admin disabling or deleting the provider either
    /// commits before this write reads it (`ProviderUnavailable`) or waits
    /// for the binding to commit (issue #16 codex r3 — a separate unlocked
    /// read left a window in which a disabled provider still got a live
    /// binding). A unique violation comes back as `StorageError`; the caller
    /// classifies it with `is_unique_violation()`.
    pub async fn create_user_oauth_link_if_provider_and_auth_current(
        &self,
        link: &UserOAuthLink,
        auth_version: u64,
    ) -> Result<LinkWriteOutcome, StorageError> {
        let mut tx = self.pool.begin().await?;
        let enabled = sqlx::query("SELECT enabled FROM oauth_providers WHERE id = ? FOR UPDATE")
            .bind(&link.provider_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| row.try_get::<bool, _>(0))
            .transpose()?
            .unwrap_or(false);
        if !enabled {
            tx.rollback().await?;
            return Ok(LinkWriteOutcome::ProviderUnavailable);
        }
        let written = sqlx::query(
            "INSERT INTO user_oauth_links (id, user_id, provider_id, external_user_id, external_username, created_at) \
             SELECT ?, ?, ?, ?, ?, ? FROM users \
             WHERE id = ? AND status = 'active' AND auth_version = ?",
        )
        .bind(&link.id)
        .bind(&link.user_id)
        .bind(&link.provider_id)
        .bind(&link.external_user_id)
        .bind(&link.external_username)
        .bind(to_db(&link.created_at))
        .bind(&link.user_id)
        .bind(auth_version as i64)
        .execute(&mut *tx)
        .await;
        let outcome = match written {
            Ok(res) if res.rows_affected() == 1 => LinkWriteOutcome::Linked,
            Ok(_) => LinkWriteOutcome::SessionRevoked,
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(StorageError::from(e));
            }
        };
        if outcome == LinkWriteOutcome::Linked {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(outcome)
    }

    pub async fn get_user_by_oauth(
        &self,
        provider_id: &str,
        external_user_id: &str,
    ) -> Result<User, StorageError> {
        sqlx::query(
            "SELECT u.id, u.username, u.display_name, u.email, u.password_hash, u.role, \
                    u.totp_secret_encrypted, u.totp_enabled, u.status, u.auth_version, u.created_at, u.updated_at, \
                    u.file_relay_policy, u.file_relay_bps, u.p2p_relay_deny, \
                    u.last_login_at, u.disabled_at, u.inactivity_exempt, u.pending_recovery_hint \
             FROM users u INNER JOIN user_oauth_links l ON u.id = l.user_id \
             WHERE l.provider_id = ? AND l.external_user_id = ?",
        )
        .bind(provider_id)
        .bind(external_user_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_user_row(&r))
        .transpose()?
        .ok_or(StorageError::NotFound)
    }

    pub async fn list_user_oauth_links(
        &self,
        user_id: &str,
    ) -> Result<Vec<UserOAuthLink>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, user_id, provider_id, external_user_id, external_username, created_at \
             FROM user_oauth_links WHERE user_id = ? ORDER BY created_at ASC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(Self::map_user_oauth_link_row)
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(StorageError::from)
    }

    pub async fn delete_user_oauth_link(
        &self,
        user_id: &str,
        link_id: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM user_oauth_links WHERE user_id = ? AND id = ?")
            .bind(user_id)
            .bind(link_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn count_oauth_links_by_provider(
        &self,
        provider_id: &str,
    ) -> Result<i64, StorageError> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM user_oauth_links WHERE provider_id = ?")
                .bind(provider_id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Issue #182: a pending-device registration token is a bearer secret that
    /// mints device credentials, and it used to live forever. Both the lookup
    /// and the activation enforce the same age bound so the two can never
    /// disagree (they also match the 1h expiry of the registration_tokens
    /// table path).
    pub async fn get_device_by_reg_token_hash(&self, hash: &str) -> Result<Device, StorageError> {
        let cutoff = Utc::now() - chrono::Duration::seconds(PENDING_REG_TOKEN_TTL_SECS);
        sqlx::query(
            "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os \
             FROM devices \
             WHERE registration_token_hash = ? AND status = 'pending' AND created_at >= ?",
        )
        .bind(hash)
        .bind(to_db(&cutoff))
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_device_row(&r))
        .transpose()
        .map_err(StorageError::from)?
        .ok_or(StorageError::NotFound)
    }

    pub async fn activate_pending_device(
        &self,
        device_id: &str,
        device_token_hash: &str,
        ip: &str,
        name: &str,
    ) -> Result<(), StorageError> {
        let now = Utc::now();
        let cutoff = now - chrono::Duration::seconds(PENDING_REG_TOKEN_TTL_SECS);
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE devices SET device_token_hash = ?, status = 'active', registered_ip = ?, name = ?, last_seen_at = ? \
             WHERE id = ? AND status = 'pending' AND created_at >= ?",
        )
        .bind(device_token_hash)
        .bind(ip)
        .bind(name)
        .bind(to_db(&now))
        .bind(device_id)
        .bind(to_db(&cutoff))
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        sqlx::query("DELETE FROM device_tokens WHERE device_id = ?")
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
        if !device_token_hash.is_empty() {
            sqlx::query(
                "INSERT INTO device_tokens (token_hash, device_id, user_id, created_at) \
                 SELECT ?, id, user_id, created_at FROM devices WHERE id = ?",
            )
            .bind(device_token_hash)
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

// =============================================================================
// Schema DDL
// =============================================================================

#[cfg(test)]
mod catalog_gate_tests {
    use super::node_version_supports_device_catalog;

    #[test]
    fn rejects_legacy_4x_nodes_and_accepts_v5_nodes() {
        assert!(!node_version_supports_device_catalog("4.3.58"));
        assert!(!node_version_supports_device_catalog("4.4.12"));
        assert!(!node_version_supports_device_catalog("4.4.13"));
        assert!(!node_version_supports_device_catalog(""));
        assert!(!node_version_supports_device_catalog("test"));
        assert!(node_version_supports_device_catalog("5.0.0"));
        assert!(node_version_supports_device_catalog("5.0.0-alpha-abc"));
    }
}

/// True when a node's reported `PROJECT` version enforces `catalog_on_device`
/// write guards (v5.0.0+). Pre-v5 nodes — including earlier 4.4.13 builds
/// before write guards were added — must finish rolling upgrade before the
/// first handoff flips `catalog_on_device`.
fn node_version_supports_device_catalog(version: &str) -> bool {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = trimmed.split(['.', '-', '+']);
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor, patch) >= (5, 0, 0)
}

// Keep fresh installs and upgrades on the same index definitions.
macro_rules! schema {
    ($($table:ident { $fields:literal $(, $index:ident($($key:ident),+))* $(,)? })+) => {
        const SCHEMA_STATEMENTS: &[&str] = &[$(
            concat!("CREATE TABLE IF NOT EXISTS ", stringify!($table), " (", $fields,
                $(", INDEX ", stringify!($index), " (", stringify!($($key),+), ")",)*
                ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin"),
        )+];
        const SCHEMA_INDEXES: &[(&str, &str, &str)] = &[$($(
            (stringify!($table), stringify!($index),
             concat!("CREATE INDEX ", stringify!($index), " ON ", stringify!($table),
                     " (", stringify!($($key),+), ")")),
        )*)+];
    };
}

schema! {
    // devices (includes the TOFU pubkey_fp column and legacy bootstrap cols)
    devices {
        "id VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL DEFAULT '', \
        name TEXT NOT NULL, \
        registration_token_hash VARCHAR(128) NOT NULL DEFAULT '', \
        device_token_hash VARCHAR(128) NOT NULL DEFAULT '', \
        registered_ip VARCHAR(64) NOT NULL DEFAULT '', \
        status VARCHAR(32) NOT NULL DEFAULT 'active', \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        last_seen_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        client_version VARCHAR(128) NOT NULL DEFAULT '', \
        client_os VARCHAR(128) NOT NULL DEFAULT '', \
        catalog_on_device BOOLEAN NOT NULL DEFAULT FALSE, \
        pubkey_fp TEXT NOT NULL DEFAULT (''), \
        bootstrap_pubkey_b64 MEDIUMTEXT NOT NULL DEFAULT (''), \
        bootstrap_nonce_hex MEDIUMTEXT NOT NULL DEFAULT (''), \
        connection_epoch BIGINT NOT NULL DEFAULT 0",
        idx_devices_token_hash(device_token_hash),
        idx_devices_user(user_id),
    }
    audit_log {
        "id BIGINT AUTO_INCREMENT PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL DEFAULT '', \
        device_id VARCHAR(128) NOT NULL DEFAULT '', \
        action VARCHAR(255) NOT NULL, \
        source_ip VARCHAR(64) NOT NULL DEFAULT '', \
        token_prefix VARCHAR(64) NOT NULL DEFAULT '', \
        details TEXT NOT NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
        idx_audit_device(device_id),
        idx_audit_created(created_at),
        idx_audit_user(user_id),
    }
    // `key` is a MySQL reserved word — always backticked in config SQL.
    config {
        "`key` VARCHAR(128) PRIMARY KEY, \
        value MEDIUMTEXT NOT NULL, \
        updated_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
    }
    // Per-user UI preferences (session sort order, group order, ...).
    // Deliberately a string kv keyed by user: no per-pref columns to migrate,
    // values are client-owned JSON documents; omts never interprets them.
    user_prefs {
        "user_id VARCHAR(128) NOT NULL, \
        pref_key VARCHAR(128) NOT NULL, \
        value MEDIUMTEXT NOT NULL, \
        updated_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        PRIMARY KEY (user_id, pref_key)",
    }
    terminal_sessions {
        "id VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL DEFAULT '', \
        device_id VARCHAR(128) NOT NULL, \
        name TEXT NOT NULL, \
        group_name TEXT NOT NULL, \
        cmd TEXT NOT NULL, \
        args TEXT NOT NULL, \
        cwd TEXT NOT NULL, \
        env TEXT NOT NULL, \
        pid INT NOT NULL DEFAULT 0, \
        status VARCHAR(32) NOT NULL DEFAULT 'starting', \
        exit_code INT NOT NULL DEFAULT 0, \
        activity_active BOOLEAN NOT NULL DEFAULT FALSE, \
        activity_updated_at DATETIME(3) NULL, \
        activity_acknowledged_at DATETIME(3) NULL, \
        pending BOOLEAN NOT NULL DEFAULT FALSE, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        updated_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        CONSTRAINT fk_terminal_sessions_device \
            FOREIGN KEY (device_id) REFERENCES devices(id)",
        idx_sessions_user(user_id),
    }
    trusted_devices {
        "id BIGINT AUTO_INCREMENT PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL DEFAULT '', \
        display_name TEXT NOT NULL, \
        trust_token_hash VARCHAR(128) NOT NULL UNIQUE, \
        user_agent_summary TEXT NOT NULL, \
        ip VARCHAR(64) NOT NULL DEFAULT '', \
        expires_at DATETIME(3) NOT NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        last_used_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
        idx_trusted_devices_user(user_id),
    }
    known_hosts {
        "host VARCHAR(255) PRIMARY KEY, \
        host_key BLOB NOT NULL, \
        first_seen DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        last_seen DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
    }
    signed_meta {
        "scope VARCHAR(64) NOT NULL, \
        scope_id VARCHAR(128) NOT NULL, \
        field VARCHAR(128) NOT NULL, \
        value LONGBLOB NOT NULL, \
        rev BIGINT NOT NULL, \
        issued_at BIGINT NOT NULL, \
        signer_fp VARCHAR(128) NOT NULL, \
        sig BLOB NOT NULL, \
        PRIMARY KEY (scope, scope_id, field)",
        idx_signed_meta_scope_id(scope_id),
    }
    users {
        "id VARCHAR(128) PRIMARY KEY, \
        username VARCHAR(190) NOT NULL UNIQUE, \
        display_name TEXT NOT NULL, \
        email TEXT NOT NULL, \
        password_hash TEXT NOT NULL, \
        role VARCHAR(32) NOT NULL DEFAULT 'user', \
        totp_secret_encrypted TEXT NOT NULL, \
        totp_enabled TINYINT(1) NOT NULL DEFAULT 0, \
        status VARCHAR(32) NOT NULL DEFAULT 'active', \
        auth_version BIGINT NOT NULL DEFAULT 0, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        updated_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        file_relay_policy VARCHAR(16) NULL, \
        file_relay_bps BIGINT NULL, \
        p2p_relay_deny BOOLEAN NOT NULL DEFAULT FALSE, \
        last_login_at DATETIME NULL, \
        disabled_at DATETIME NULL, \
        inactivity_exempt BOOLEAN NOT NULL DEFAULT FALSE, \
        pending_recovery_hint TEXT NULL, \
        totp_last_consumed_step BIGINT NULL",
    }
    account_direct_devices {
        "user_id VARCHAR(128) NOT NULL, \
        id VARCHAR(34) NOT NULL, \
        name VARCHAR(128) NOT NULL, \
        address VARCHAR(80) NOT NULL, \
        fingerprint VARCHAR(128) NOT NULL, \
        tailscale_json TEXT NULL, \
        PRIMARY KEY (user_id, id), \
        CONSTRAINT fk_account_direct_devices_user FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE",
    }
    oauth_providers {
        "id VARCHAR(128) PRIMARY KEY, \
        display_name TEXT NOT NULL, \
        provider_type VARCHAR(64) NOT NULL, \
        app_id VARCHAR(255) NOT NULL, \
        app_secret_encrypted TEXT NOT NULL, \
        redirect_uri TEXT NOT NULL, \
        redirect_uris_json MEDIUMTEXT NOT NULL, \
        native_callback_supported TINYINT(1) NOT NULL DEFAULT 0, \
        native_callback_registered TINYINT(1) NOT NULL DEFAULT 0, \
        enabled TINYINT(1) NOT NULL DEFAULT 1, \
        config_json MEDIUMTEXT NOT NULL, \
        native_scope_confirmed BOOLEAN NOT NULL DEFAULT FALSE, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        updated_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
    }
    user_oauth_links {
        "id VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        provider_id VARCHAR(128) NOT NULL, \
        external_user_id VARCHAR(255) NOT NULL, \
        external_username TEXT NOT NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        UNIQUE KEY uq_user_oauth_provider_external (provider_id, external_user_id)",
        idx_user_oauth_links_user(user_id),
    }
    device_tokens {
        "token_hash VARCHAR(128) PRIMARY KEY, \
        device_id VARCHAR(128) NOT NULL, \
        user_id VARCHAR(128) NOT NULL DEFAULT '', \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        CONSTRAINT fk_device_tokens_device \
            FOREIGN KEY (device_id) REFERENCES devices(id) ON DELETE CASCADE",
        idx_device_tokens_device(device_id),
        idx_device_tokens_user(user_id),
    }
    registration_tokens {
        "token_hash VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        expires_at DATETIME(3) NOT NULL",
        idx_reg_tokens_user(user_id),
    }
    setup_tokens {
        "token_hash VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        public_key MEDIUMTEXT NOT NULL, \
        server_url TEXT NOT NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        expires_at DATETIME(3) NOT NULL",
        idx_setup_tokens_user(user_id),
    }
    // registration_token_hash is NULL until consumed: the UNIQUE key on a
    // nullable column reproduces the old SQLite partial unique index
    // (multiple NULLs are allowed, any non-NULL value must be unique).
    setup_sessions {
        "setup_id VARCHAR(128) PRIMARY KEY, \
        setup_token_hash VARCHAR(128) NOT NULL UNIQUE, \
        registration_token_hash VARCHAR(128) DEFAULT NULL, \
        user_id VARCHAR(128) NOT NULL, \
        state VARCHAR(32) NOT NULL, \
        device_id VARCHAR(128) NOT NULL DEFAULT '', \
        device_name TEXT NOT NULL, \
        expires_at DATETIME(3) NOT NULL, \
        consumed_at DATETIME(3) NULL, \
        registered_at DATETIME(3) NULL, \
        online_at DATETIME(3) NULL, \
        created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        UNIQUE KEY uq_setup_sessions_reg_token (registration_token_hash)",
        idx_setup_sessions_user(user_id),
    }
    pubkey_fp_change_log {
        "id BIGINT AUTO_INCREMENT PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        device_id VARCHAR(128) NOT NULL, \
        changed_at BIGINT NOT NULL, \
        allowed_bypass TINYINT(1) NOT NULL DEFAULT 0",
        idx_fp_log_user_device(user_id, device_id, changed_at),
    }
    // ---- omtn peer transfer (gitea #19) ----
    // Deployment trust root. Single row (id = 1); INSERT IGNORE + read-back
    // converges concurrent first boots on one server_id/root.
    peer_attestation_keys {
        "id TINYINT UNSIGNED PRIMARY KEY, \
        version BIGINT UNSIGNED NOT NULL DEFAULT 0, \
        server_id BINARY(16) NOT NULL, \
        active_kid BINARY(8) NOT NULL, \
        active_privkey_enc TEXT NOT NULL, \
        active_pubkey BINARY(32) NOT NULL, \
        next_kid BINARY(8) NULL, \
        next_privkey_enc TEXT NULL, \
        next_pubkey BINARY(32) NULL, \
        prev_kid BINARY(8) NULL, \
        prev_pubkey BINARY(32) NULL, \
        updated_at BIGINT NOT NULL",
    }
    // Registered peer devices (max 32 per account, enforced transactionally
    // under a users row lock).
    user_peers {
        "user_id VARCHAR(128) NOT NULL, \
        peer_id VARCHAR(32) NOT NULL, \
        peer_pubkey BINARY(32) NOT NULL, \
        device_name VARCHAR(128) NOT NULL DEFAULT '', \
        platform VARCHAR(32) NOT NULL DEFAULT '', \
        created_at BIGINT NOT NULL, \
        last_cert_at BIGINT NOT NULL, \
        PRIMARY KEY (user_id, peer_id), \
        UNIQUE KEY uq_user_peers_pubkey (user_id, peer_pubkey)",
    }
    peer_address_leases {
        "user_id VARCHAR(128) NOT NULL, \
        peer_id VARCHAR(32) NOT NULL, \
        auth_ver BIGINT UNSIGNED NOT NULL, \
        published_at BIGINT NOT NULL, \
        expires_at BIGINT NOT NULL, \
        addresses TEXT NOT NULL, \
        PRIMARY KEY (user_id, peer_id), \
        KEY ix_peer_address_expiry (expires_at), \
        CONSTRAINT fk_peer_address_device FOREIGN KEY (user_id, peer_id) \
            REFERENCES user_peers (user_id, peer_id) ON DELETE CASCADE",
    }
    // Single-use certificate issuance challenges (60 s).
    peer_pop_nonces {
        "challenge BINARY(16) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        expires_at BIGINT NOT NULL, \
        used TINYINT NOT NULL DEFAULT 0",
    }
    // Account LAN discovery key (k_lan_disc); previous kept for rotation.
    user_peer_lan_keys {
        "user_id VARCHAR(128) PRIMARY KEY, \
        current_key BINARY(32) NOT NULL, \
        previous_key BINARY(32) NULL, \
        rotated_at BIGINT NOT NULL",
    }
    migrations {
        "name VARCHAR(128) PRIMARY KEY, \
        applied_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
    }
    // ---- Multi-node Phase 2 (docs/contracts/multi-node-phase2.md §1) ----
    // Node registry. Rows are NEVER deleted: a >60s DB blip must not turn
    // into node suicide via the epoch-guarded heartbeat missing its row;
    // dead nodes are excluded by the heartbeat-freshness join on reads.
    nodes {
        "node_id SMALLINT UNSIGNED PRIMARY KEY, \
        hostname VARCHAR(255) NOT NULL, \
        listen_addr VARCHAR(64) NOT NULL, \
        state VARCHAR(16) NOT NULL DEFAULT 'active', \
        boot_epoch BIGINT NOT NULL DEFAULT 0, \
        version VARCHAR(32) NOT NULL DEFAULT '', \
        started_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        last_heartbeat DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
        idx_nodes_hb(last_heartbeat),
    }
    // Device-granular ownership. The row lives exactly as long as the
    // connection: created on claim (ODKU, epoch+1), deleted on epoch-guarded
    // disconnect. last_seen_at refreshes on ANY inbound frame (Binary or
    // Pong on the 30s ping cadence — there is no dedicated device
    // heartbeat), throttled; online window 75s = two lost pings.
    device_connections {
        "device_id VARCHAR(128) PRIMARY KEY, \
        node_id SMALLINT UNSIGNED NOT NULL, \
        conn_epoch BIGINT NOT NULL, \
        remote_addr VARCHAR(64) NOT NULL DEFAULT '', \
        client_version VARCHAR(128) NOT NULL DEFAULT '', \
        client_os VARCHAR(128) NOT NULL DEFAULT '', \
        connected_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        last_seen_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), \
        device_relay BOOLEAN NOT NULL DEFAULT FALSE",
        idx_dc_node(node_id),
    }
    // One-shot OAuth state tokens (three buckets via `kind`: link / init /
    // native-app). Payload is the old in-memory Entry serialized to JSON.
    oauth_states {
        "state_key VARCHAR(128) PRIMARY KEY, \
        kind VARCHAR(32) NOT NULL, \
        payload MEDIUMTEXT NOT NULL, \
        expires_at DATETIME(3) NOT NULL",
        idx_oauth_states_exp(expires_at),
    }
    // Single-use login tickets; only the SHA-256 of the ticket is stored.
    login_budgets {
        "username VARCHAR(190) NOT NULL PRIMARY KEY, \
        tokens INT NOT NULL, \
        refill_at DATETIME(3) NOT NULL",
    }
    login_tickets {
        "ticket_hash VARCHAR(128) PRIMARY KEY, \
        user_id VARCHAR(128) NOT NULL, \
        role VARCHAR(32) NOT NULL, \
        auth_version BIGINT NOT NULL, \
        expires_at DATETIME(3) NOT NULL, \
        consumed_at DATETIME(3) NULL",
        idx_login_tickets_exp(expires_at),
    }
    // v1 global single lease (scope = 'global').
    e2e_leases {
        "scope VARCHAR(128) PRIMARY KEY, \
        holder VARCHAR(128) NOT NULL, \
        lease_id VARCHAR(64) NOT NULL, \
        issued_at DATETIME(3) NOT NULL, \
        expires_at DATETIME(3) NOT NULL",
    }
}

#[cfg(test)]
mod multi_node_tests;
#[cfg(test)]
mod tests;

//! Per-test MySQL databases for the workspace test suites.
//!
//! Every test gets its own database (`omtest_<pid>_<n>`): full schema via the
//! normal `Store::connect` migration path, dropped asynchronously when the
//! returned guard falls out of scope. A sweep on first use removes leftovers
//! from crashed runs. A connection-scoped advisory lock protects each live
//! database, including long tests and paused debugger sessions.
//!
//! All admin-side statements (sweep / CREATE / DROP) use one-shot
//! [`MySqlConnection`]s instead of a shared static pool: a static sqlx pool
//! gets its connections bound to whichever short-lived tokio runtime created
//! them (test runtimes and the per-drop helper threads come and go), which
//! left poisoned connections behind ("A Tokio 1.x context was found, but it
//! is being shutdown"). One-shot connections die with their own runtime, so
//! no cross-runtime state survives.
//!
//! The sweep runs inline in the first [`test_store`] call and only touches
//! databases whose name embeds a different pid, so it can never race this
//! process's own per-test databases (an earlier version ran the sweep on a
//! background thread, dropped every `omtest_%`, and destroyed live test
//! databases created by concurrent tests).
//!
//! Requires a reachable MySQL. Point `OMT_TEST_MYSQL_URL` at it (server-only
//! DSN, e.g. `mysql://root:pass@127.0.0.1:3306/`); the default matches the
//! disposable container that `scripts/run-r1-tests.sh` starts. The user needs
//! CREATE/DROP DATABASE privileges.

use crate::Store;
use chrono::{DateTime, Utc};
use omt_common::models::{Device, OAuthProvider, OAuthRedirectUris, TerminalSession, User};
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

static COUNTER: AtomicU64 = AtomicU64::new(0);
static IDLE_DBS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SCHEMA_TABLES: OnceLock<Vec<String>> = OnceLock::new();
const MAX_POOLED_DBS: usize = 16;

fn admin_options_dsn() -> String {
    std::env::var("OMT_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://root:omt-test@127.0.0.1:3306/".to_string())
}

fn admin_options() -> MySqlConnectOptions {
    MySqlConnectOptions::from_str(&admin_options_dsn())
        .expect("OMT_TEST_MYSQL_URL must be a valid mysql:// DSN")
}

/// One-shot admin connection on the caller's runtime (see module doc).
async fn admin_conn() -> Result<MySqlConnection, sqlx::Error> {
    let mut conn = <MySqlConnection as sqlx::Connection>::connect_with(&admin_options()).await?;
    sqlx::query("SET time_zone = '+00:00'")
        .execute(&mut conn)
        .await?;
    Ok(conn)
}

const SWEEP_GRACE_SECS: i64 = 10 * 60;

/// Check ages in MySQL. MIN(create_time) is a TIMESTAMP and cannot be
/// decoded as NaiveDateTime (DATETIME). Empty schemas may still be migrating.
async fn stale_test_databases(
    conn: &mut MySqlConnection,
    grace_secs: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT table_schema FROM information_schema.tables \
         WHERE REGEXP_LIKE(table_schema, '^omtest_[0-9]+_[0-9]+$', 'c') \
         GROUP BY table_schema HAVING MIN(create_time) <= UTC_TIMESTAMP() - INTERVAL ? SECOND",
    )
    .bind(grace_secs)
    .fetch_all(conn)
    .await
}

/// Age alone never authorizes a drop. Concurrent test processes keep the
/// advisory lock for the lifetime of each database.
async fn sweep_stale_databases() -> Result<(), sqlx::Error> {
    let own_prefix = format!("omtest_{}_", std::process::id());
    let mut conn = admin_conn().await?;
    for schema in stale_test_databases(&mut conn, SWEEP_GRACE_SECS).await? {
        if !schema.starts_with(&own_prefix) {
            drop_database_if_unleased(&mut conn, &schema).await?;
        }
    }
    Ok(())
}

async fn drop_database_if_unleased(
    conn: &mut MySqlConnection,
    schema: &str,
) -> Result<bool, sqlx::Error> {
    let lease_name = format!("omt-test-db:{schema}");
    let acquired: Option<i32> = sqlx::query_scalar("SELECT GET_LOCK(?, 0)")
        .bind(&lease_name)
        .fetch_one(&mut *conn)
        .await?;
    if acquired != Some(1) {
        return Ok(false);
    }
    // Audited dynamic identifier: a process-generated test database name,
    // or an exact omtest_<pid>_<counter> match from information_schema.
    let sql = format!("DROP DATABASE IF EXISTS `{schema}`");
    let dropped = sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await;
    let released = sqlx::query("SELECT RELEASE_LOCK(?)")
        .bind(&lease_name)
        .execute(&mut *conn)
        .await;
    dropped?;
    released?;
    Ok(true)
}

/// Guard that drops the per-test database when it goes out of scope. Dropping
/// happens on a background OS thread (a test's async runtime may already be
/// gone, and `block_on` inside `Drop` is not allowed) — cleanup is best-effort;
/// the next process's sweep catches whatever it misses.
#[must_use = "keep the guard alive for the whole test, e.g. `let (store, _db) = test_store().await;`"]
pub struct TestDb {
    name: String,
    // A dedicated connection keeps the named lock even while the Store pool
    // is idle. A crashed process closes the socket and releases it in MySQL.
    lease: Option<MySqlConnection>,
    reusable: bool,
}

impl TestDb {
    /// Database name — for building a per-test DSN to hand to subprocesses.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// DSN string for this database, for tests that spawn a subprocess
    /// (`omts --db-url …`) which must connect to the same per-test schema.
    /// Derived from `OMT_TEST_MYSQL_URL` by replacing its path component;
    /// query parameters (if any) are preserved.
    pub fn dsn(&self) -> String {
        let base = std::env::var("OMT_TEST_MYSQL_URL").unwrap_or_else(|_| admin_options_dsn());
        let (before_query, query) = match base.split_once('?') {
            Some((b, q)) => (b.to_string(), format!("?{q}")),
            None => (base.clone(), String::new()),
        };
        let scheme_stripped = before_query
            .strip_prefix("mysql://")
            .unwrap_or(&before_query);
        let authority_end = scheme_stripped
            .find('/')
            .map(|i| before_query.len() - scheme_stripped.len() + i)
            .unwrap_or(before_query.len());
        let prefix = &before_query[..authority_end];
        format!("{prefix}/{}{query}", self.name)
    }

    /// Connect options for this test database, so a test can open a second
    /// [`Store`] on the same database (e.g. to re-run the boot migrations
    /// against seeded legacy rows).
    pub fn connect_options(&self) -> MySqlConnectOptions {
        admin_options().database(&self.name)
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = self.name.clone();
        let mut lease = self.lease.take();
        if self.reusable && lease.is_some() {
            if let Ok(mut pool) = IDLE_DBS.lock()
                && pool.len() < MAX_POOLED_DBS
            {
                // Closing the socket releases MySQL's connection-scoped advisory lock;
                // the next checkout re-acquires `GET_LOCK(..., 2)` before resetting tables.
                drop(lease.take());
                pool.push(name);
                return;
            }
        }
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let _lease = lease;
                let Ok(mut conn) = admin_conn().await else {
                    return;
                };
                // Audited dynamic identifier: process-generated database name.
                let sql = format!("DROP DATABASE IF EXISTS `{name}`");
                let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut conn)
                    .await;
            });
        });
    }
}

/// Test-only: age a node's heartbeat `secs` into the past (simulates the
/// node dying without deleting its registry row — rows are never deleted
/// in production).
pub async fn age_node_heartbeat(store: &Store, node_id: u16, secs: i64) {
    sqlx::query("UPDATE nodes SET last_heartbeat = NOW(3) - INTERVAL ? SECOND WHERE node_id = ?")
        .bind(secs)
        .bind(node_id)
        .execute(store.pool())
        .await
        .expect("age node heartbeat");
}

pub async fn age_device_connection(store: &Store, device_id: &str, secs: i64) {
    sqlx::query("UPDATE device_connections SET last_seen_at = NOW(3) - INTERVAL ? SECOND WHERE device_id = ?")
        .bind(secs)
        .bind(device_id)
        .execute(store.pool())
        .await
        .expect("age device connection");
}

pub fn device(id: &str, user_id: &str, now: DateTime<Utc>) -> Device {
    Device {
        id: id.into(),
        user_id: user_id.into(),
        name: id.into(),
        registration_token_hash: String::new(),
        device_token_hash: String::new(),
        registered_ip: String::new(),
        status: "active".into(),
        created_at: now,
        last_seen_at: now,
        client_version: String::new(),
        client_os: String::new(),
    }
}

pub fn session(id: &str, user_id: &str, device_id: &str, now: DateTime<Utc>) -> TerminalSession {
    TerminalSession {
        id: id.into(),
        user_id: user_id.into(),
        device_id: device_id.into(),
        name: id.into(),
        group_name: String::new(),
        cmd: "bash".into(),
        args: "[]".into(),
        cwd: String::new(),
        env: "{}".into(),
        pid: 0,
        status: "running".into(),
        exit_code: 0,
        activity_active: false,
        activity_updated_at: None,
        activity_acknowledged_at: None,
        pending: false,
        created_at: now,
        updated_at: now,
    }
}

pub fn user(id: &str, username: &str, now: DateTime<Utc>) -> User {
    User {
        id: id.into(),
        username: username.into(),
        display_name: username.into(),
        email: String::new(),
        password_hash: String::new(),
        role: "user".into(),
        status: "active".into(),
        totp_secret_encrypted: String::new(),
        totp_enabled: false,
        auth_version: 0,
        created_at: now,
        updated_at: now,
        file_relay_policy: None,
        file_relay_bps: None,
        p2p_relay_deny: false,
        last_login_at: None,
        disabled_at: None,
        inactivity_exempt: false,
        pending_recovery_hint: None,
    }
}

pub fn provider(
    id: &str,
    provider_type: &str,
    redirect: &str,
    now: DateTime<Utc>,
) -> OAuthProvider {
    OAuthProvider {
        id: id.into(),
        display_name: provider_type.into(),
        provider_type: provider_type.into(),
        app_id: String::new(),
        app_secret_encrypted: String::new(),
        redirect_uri: redirect.into(),
        redirect_uris: OAuthRedirectUris::from_legacy(redirect),
        native_callback_supported: false,
        native_callback_registered: false,
        native_scope_confirmed: false,
        enabled: true,
        config_json: "{}".into(),
        created_at: now,
        updated_at: now,
    }
}

/// Registered-device precondition for ownership tests. Uses the normal
/// insertion path; connection claims still run their actual transaction.
pub async fn create_device_for_test(store: &Store, id: &str, user_id: &str) {
    let now = chrono::Utc::now();
    store
        .create_device(&Device {
            registration_token_hash: format!("registration-{id}"),
            device_token_hash: format!("device-{id}"),
            ..device(id, user_id, now)
        })
        .await
        .expect("create ownership test device");
}

/// Hold a provider row lock across a concurrent OAuth binding attempt.
pub struct AdminTx {
    tx: sqlx::Transaction<'static, sqlx::MySql>,
}

impl AdminTx {
    /// Lock the provider row (`SELECT … FOR UPDATE`) and keep the lock.
    pub async fn lock_oauth_provider(
        store: &Store,
        provider_id: &str,
    ) -> Result<Self, sqlx::Error> {
        let mut tx = store.pool().begin().await?;
        sqlx::query("SELECT enabled FROM oauth_providers WHERE id = ? FOR UPDATE")
            .bind(provider_id)
            .fetch_one(&mut *tx)
            .await?;
        Ok(Self { tx })
    }

    /// Run one statement inside the admin transaction. Test code only —
    /// the statement is always a literal written by the test.
    pub async fn execute(&mut self, sql: &str) -> Result<(), sqlx::Error> {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(&mut *self.tx)
            .await?;
        Ok(())
    }

    /// Commit. Dropping without calling this rolls back.
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        self.tx.commit().await
    }
}

async fn reset_test_database(
    conn: &mut MySqlConnection,
    schema: &str,
    tables: &[String],
) -> Result<(), sqlx::Error> {
    if tables.is_empty() {
        return Ok(());
    }
    // Single round-trip probe to find only tables that actually have rows.
    // Every identifier comes from information_schema (base tables of our own
    // process-generated schema), never user input.
    let probe = tables
        .iter()
        .map(|t| format!("(SELECT '{t}' AS tbl FROM `{schema}`.`{t}` LIMIT 1)"))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let dirty: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(probe))
        .fetch_all(&mut *conn)
        .await?;
    if dirty.is_empty() {
        return Ok(());
    }
    sqlx::query("SET FOREIGN_KEY_CHECKS = 0")
        .execute(&mut *conn)
        .await?;
    let mut first_err = None;
    for table in dirty {
        let sql = format!("TRUNCATE TABLE `{schema}`.`{table}`");
        if let Err(err) = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *conn)
            .await
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    }
    let _ = sqlx::query("SET FOREIGN_KEY_CHECKS = 1")
        .execute(&mut *conn)
        .await;
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

async fn create_migrated_db(reusable: bool) -> (Store, TestDb) {
    static SWEPT: AtomicBool = AtomicBool::new(false);
    if !SWEPT.swap(true, Ordering::SeqCst)
        && let Err(error) = sweep_stale_databases().await
    {
        eprintln!("test database cleanup failed: {error}");
    }

    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("omtest_{}_{n}", std::process::id());

    // Audited dynamic identifier: the database name is process-generated
    // (pid + counter), never user input.
    let create = format!("CREATE DATABASE `{name}` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin");
    let mut conn = admin_conn()
        .await
        .expect("connect for per-test database (is MySQL reachable via OMT_TEST_MYSQL_URL?)");
    let lease: Option<i32> = sqlx::query_scalar("SELECT GET_LOCK(?, 0)")
        .bind(format!("omt-test-db:{name}"))
        .fetch_one(&mut conn)
        .await
        .expect("acquire per-test database lease");
    assert_eq!(lease, Some(1), "test database name already leased");
    sqlx::query(sqlx::AssertSqlSafe(create))
        .execute(&mut conn)
        .await
        .expect("create per-test database");

    // Keep the guard even if migration fails partway through.
    let db = TestDb {
        name: name.clone(),
        lease: Some(conn),
        reusable,
    };
    let store = Store::connect_with(db.connect_options())
        .await
        .expect("migrate per-test database");
    if reusable && SCHEMA_TABLES.get().is_none() {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = ? AND table_type = 'BASE TABLE' \
             ORDER BY table_name",
        )
        .bind(&name)
        .fetch_all(store.pool())
        .await
        .expect("discover migrated test tables");
        let _ = SCHEMA_TABLES.set(tables);
    }
    (store, db)
}

/// Create an isolated, freshly-migrated database that is always dropped on
/// drop (never returned to the reusable test DB pool). Use for tests that
/// mutate schema (DROP COLUMN / DROP INDEX) or test lease/cleanup mechanics.
pub async fn test_store_fresh() -> (Store, TestDb) {
    create_migrated_db(false).await
}

/// Obtain a clean, migrated database for a test. Reuses a pre-migrated
/// schema from this process's idle pool (truncating only dirty tables in one
/// pass) when available, falling back to creating a fresh migrated database.
pub async fn test_store() -> (Store, TestDb) {
    let pooled = IDLE_DBS
        .lock()
        .ok()
        .and_then(|mut pool| pool.pop());
    if let (Some(name), Some(tables)) = (pooled, SCHEMA_TABLES.get())
        && let Ok(mut conn) = admin_conn().await
    {
        let lease: Result<Option<i32>, _> = sqlx::query_scalar("SELECT GET_LOCK(?, 2)")
            .bind(format!("omt-test-db:{name}"))
            .fetch_one(&mut conn)
            .await;
        if matches!(lease, Ok(Some(1)))
            && reset_test_database(&mut conn, &name, tables).await.is_ok()
        {
            let db = TestDb {
                name,
                lease: Some(conn),
                reusable: true,
            };
            if let Ok(store) = Store::connect_without_migrate(db.connect_options()).await {
                return (store, db);
            }
        }
    }
    create_migrated_db(true).await
}

/// Fault injected into [`Store::list_terminal_sessions_by_device`] by
/// [`test_store_with_list_by_device_fault`]. Hidden from docs: production
/// stores never carry one.
#[doc(hidden)]
pub struct ListByDeviceFault {
    pub device_id: String,
    /// Calls for `device_id` allowed to succeed before every subsequent call
    /// returns an injected error.
    pub ok_calls_left: AtomicUsize,
}

/// [`test_store`] with `list_terminal_sessions_by_device(device_id)` failing
/// after `ok_calls` successful calls for that device.
///
/// The omts reconcile handler reads this list twice per frame (pre-reconcile
/// pending_close set, post-reconcile server view). Tests arm the fault to
/// prove that a failed read never degrades into "the device has no rows" —
/// the post-read failure path in particular would otherwise kill every
/// healthily-reported PTY.
pub async fn test_store_with_list_by_device_fault(
    device_id: &str,
    ok_calls: usize,
) -> (Store, TestDb) {
    let (mut store, db) = test_store().await;
    store.list_by_device_fault = Some(std::sync::Arc::new(ListByDeviceFault {
        device_id: device_id.to_string(),
        ok_calls_left: AtomicUsize::new(ok_calls),
    }));
    (store, db)
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn issue11_live_database_lease_blocks_cleanup_even_after_age_gate() {
        let (_store, mut db) = test_store_fresh().await;
        let mut sweeper = admin_conn().await.unwrap();
        let fresh = stale_test_databases(&mut sweeper, SWEEP_GRACE_SECS)
            .await
            .unwrap();
        assert!(!fresh.iter().any(|name| name == db.name()));
        let eligible = stale_test_databases(&mut sweeper, 0).await.unwrap();
        assert!(eligible.iter().any(|name| name == db.name()));
        assert!(!drop_database_if_unleased(&mut sweeper, db.name())
            .await
            .unwrap());
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = ?",
        )
        .bind(db.name())
        .fetch_one(&mut sweeper)
        .await
        .unwrap();
        assert_eq!(exists, 1);
        db.lease.take().unwrap().close().await.unwrap();
        // The client has sent COM_QUIT. MySQL releases the advisory lock
        // when the server finishes closing that connection.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !drop_database_if_unleased(&mut sweeper, db.name()).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("MySQL releases the lease on disconnect");
    }
}

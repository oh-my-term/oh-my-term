//! `omts-sqlite-import` — one-time cutover tool: copy a legacy SQLite store
//! into a fresh MySQL database (Phase 1 of the multi-node plan, issue #197).
//!
//! Usage:
//! ```text
//! omts-sqlite-import --from /path/to/sessions.db --to mysql://user:pass@host:3306/omts
//! ```
//!
//! Safety properties:
//! - The target must be EMPTY (refuses when devices/users/config have rows,
//!   unless `--force`).
//! - Tables are copied in FK-safe order (devices before terminal_sessions /
//!   device_tokens) inside one transaction per table.
//! - `setup_sessions.registration_token_hash` `''` becomes NULL (nullable
//!   unique replaces the old partial index).
//! - Every datetime string is parsed strictly — unparseable values abort the
//!   import instead of silently becoming "now".
//! - After the copy, per-table row counts are verified against the source.
//!
//! The source SQLite file is only ever opened READ-ONLY: the cutover runbook
//! (docs/deploy/) keeps it as the rollback artifact.

use chrono::{DateTime, NaiveDateTime, Utc};
use omts_storage::Store;
use rusqlite::{Connection, OpenFlags, Row};

/// A converted source value, bound positionally against the target columns.
enum V {
    S(String),
    /// NULL-able string (NULL-ness decided by the per-table converter).
    OS(Option<String>),
    D(NaiveDateTime),
    OD(Option<NaiveDateTime>),
    I(i64),
    B(bool),
    L(Vec<u8>),
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    let mut force = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--from" => {
                from = Some(args[i + 1].clone());
                i += 2;
            }
            "--to" => {
                to = Some(args[i + 1].clone());
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            other => {
                eprintln!("unknown argument: {other}");
                eprintln!(
                    "usage: omts-sqlite-import --from <sqlite.db> --to <mysql-dsn> [--force]\n       (--to may come from OMT_DB_URL instead of the command line)"
                );
                std::process::exit(2);
            }
        }
    }
    let Some(from_path) = from else {
        eprintln!("--from <sqlite path> is required");
        std::process::exit(2);
    };
    let Some(to_dsn) = to.or_else(|| std::env::var("OMT_DB_URL").ok()) else {
        eprintln!("--to <mysql dsn> is required (or set OMT_DB_URL)");
        std::process::exit(2);
    };

    if let Err(err) = run(&from_path, &to_dsn, force).await {
        eprintln!("import FAILED: {err}");
        std::process::exit(1);
    }
    println!("import OK");
}

async fn run(from_path: &str, to_dsn: &str, force: bool) -> Result<(), String> {
    // Open MySQL first: Store::connect runs the schema migration, so the
    // tables exist before we copy into them.
    let store = Store::connect(to_dsn)
        .await
        .map_err(|e| format!("connect/migrate target MySQL: {e}"))?;

    if !force {
        let users = store
            .count_users()
            .await
            .map_err(|e| format!("preflight count_users: {e}"))?;
        let devices = store
            .admin_list_all_devices()
            .await
            .map_err(|e| format!("preflight list devices: {e}"))?
            .len();
        let has_config = store
            .get_config("jwt_secret")
            .await
            .map_err(|e| format!("preflight get_config: {e}"))?;
        if users > 0 || devices > 0 || !has_config.is_empty() {
            return Err(
                "target database is not empty. --force only skips THIS check — the \
                 import is plain INSERT, so any existing row with a matching \
                 primary key aborts the run; it does not merge or overwrite"
                    .into(),
            );
        }
    }

    // WAL preflight: omts ran its SQLite in journal_mode=WAL. If the source
    // was not shut down cleanly, committed transactions still live in the
    // -wal sidecar and a read-only open reads a STALE snapshot (or fails on
    // the -shm). Importing that silently loses data — refuse instead.
    let wal_path = format!("{from_path}-wal");
    if let Ok(meta) = std::fs::metadata(&wal_path) {
        if meta.len() > 0 {
            return Err(format!(
                "source {from_path} has a non-empty -wal sidecar ({:?} bytes): \
                 restart the old omts cleanly (or checkpoint the WAL) and re-copy \
                 before importing, or the import would silently miss committed data",
                meta.len()
            ));
        }
    }

    let sqlite = Connection::open_with_flags(from_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("open source SQLite {from_path}: {e}"))?;
    preflight_source_schema(&sqlite)?;

    // FK-safe order: devices before terminal_sessions/device_tokens.
    copy_config(&sqlite, &store).await?;
    copy_user_prefs(&sqlite, &store).await?;
    copy_users(&sqlite, &store).await?;
    copy_oauth_providers(&sqlite, &store).await?;
    copy_user_oauth_links(&sqlite, &store).await?;
    copy_devices(&sqlite, &store).await?;
    copy_device_tokens(&sqlite, &store).await?;
    seed_device_tokens(&store).await?;
    copy_terminal_sessions(&sqlite, &store).await?;
    copy_trusted_devices(&sqlite, &store).await?;
    copy_known_hosts(&sqlite, &store).await?;
    copy_signed_meta(&sqlite, &store).await?;
    copy_audit_log(&sqlite, &store).await?;
    copy_registration_tokens(&sqlite, &store).await?;
    copy_setup_tokens(&sqlite, &store).await?;
    copy_setup_sessions(&sqlite, &store).await?;
    copy_pubkey_fp_change_log(&sqlite, &store).await?;
    backfill_oauth_redirect_uris(&sqlite, &store).await?;
    store
        .mark_migration("sqlite-imported")
        .await
        .map_err(|e| format!("mark import ledger: {e}"))?;

    // Row-count verification for every copied table.
    for table in [
        "config",
        "user_prefs",
        "users",
        "oauth_providers",
        "user_oauth_links",
        "devices",
        "device_tokens",
        "terminal_sessions",
        "trusted_devices",
        "known_hosts",
        "signed_meta",
        "audit_log",
        "registration_tokens",
        "setup_tokens",
        "setup_sessions",
        "pubkey_fp_change_log",
    ] {
        let src: i64 = sqlite
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .map_err(|e| format!("count source {table}: {e}"))?;
        // Audited dynamic identifier: table name comes from our own list above.
        let count_sql = format!("SELECT COUNT(*) FROM {table}");
        let dst: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql))
            .fetch_one(store.pool())
            .await
            .map_err(|e| format!("count target {table}: {e}"))?;
        if src != dst {
            return Err(format!(
                "row count mismatch for {table}: source {src} != target {dst}"
            ));
        }
        println!("{table}: {src} rows verified");
    }
    Ok(())
}

// --- generic two-phase copy --------------------------------------------------

/// Phase 1 (sync): read all source rows and convert them to typed values.
/// Phase 2 (async): insert them in one transaction. Splitting the phases
/// keeps rusqlite's sync row cursors out of the async insert path.
fn collect_rows(
    sqlite: &Connection,
    select: &str,
    conv: impl Fn(&Row) -> Result<Vec<V>, String>,
) -> Result<Vec<Vec<V>>, String> {
    let mut stmt = sqlite.prepare(select).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        out.push(conv(row)?);
    }
    Ok(out)
}

async fn insert_rows(
    store: &Store,
    table: &str,
    columns: &[&str],
    rows: Vec<Vec<V>>,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; columns.len()].join(", ");
    // Audited dynamic identifiers: table and column names come from our own
    // static table specs below, never from source data.
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({placeholders})",
        columns.join(", ")
    );
    let mut tx = store
        .pool()
        .begin()
        .await
        .map_err(|e| format!("begin {table}: {e}"))?;
    for row in rows {
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for value in row {
            q = match value {
                V::S(v) => q.bind(v),
                V::OS(v) => q.bind(v),
                V::D(v) => q.bind(v),
                V::OD(v) => q.bind(v),
                V::I(v) => q.bind(v),
                V::B(v) => q.bind(v),
                V::L(v) => q.bind(v),
            };
        }
        q.execute(&mut *tx)
            .await
            .map_err(|e| format!("insert into {table}: {e}"))?;
    }
    tx.commit()
        .await
        .map_err(|e| format!("commit {table}: {e}"))?;
    Ok(())
}

async fn copy_table(
    sqlite: &Connection,
    store: &Store,
    table: &str,
    columns: &[&str],
    select: &str,
    conv: impl Fn(&Row) -> Result<Vec<V>, String>,
) -> Result<(), String> {
    let rows = collect_rows(sqlite, select, conv)?;
    let n = rows.len();
    insert_rows(store, table, columns, rows).await?;
    println!("{table}: copied {n} rows");
    Ok(())
}

// --- per-table specs ---------------------------------------------------------

async fn copy_config(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "config",
        &["`key`", "value", "updated_at"],
        "SELECT key, value, updated_at FROM config",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::D(dt_col(r, 2)?),
            ])
        },
    )
    .await
}

async fn copy_user_prefs(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "user_prefs",
        &["user_id", "pref_key", "value", "updated_at"],
        "SELECT user_id, pref_key, value, updated_at FROM user_prefs",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::D(dt_col(r, 3)?),
            ])
        },
    )
    .await
}

async fn copy_users(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "users",
        &["id", "username", "display_name", "email", "password_hash", "role", "totp_secret_encrypted", "totp_enabled", "status", "auth_version", "created_at", "updated_at"],
        "SELECT id, username, display_name, email, password_hash, role, totp_secret_encrypted, totp_enabled, status, auth_version, created_at, updated_at FROM users",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::B(bool_col(r, 7)?),
                V::S(str_col(r, 8)?),
                V::I(i64_col(r, 9)?),
                V::D(dt_col(r, 10)?),
                V::D(dt_col(r, 11)?),
            ])
        },
    )
    .await
}

async fn copy_oauth_providers(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "oauth_providers",
        &["id", "display_name", "provider_type", "app_id", "app_secret_encrypted", "redirect_uri", "redirect_uris_json", "native_callback_supported", "native_callback_registered", "enabled", "config_json", "created_at", "updated_at"],
        "SELECT id, display_name, provider_type, app_id, app_secret_encrypted, redirect_uri, redirect_uris_json, native_callback_supported, native_callback_registered, enabled, config_json, created_at, updated_at FROM oauth_providers",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::B(bool_col(r, 7)?),
                V::B(bool_col(r, 8)?),
                V::B(bool_col(r, 9)?),
                V::S(str_col(r, 10)?),
                V::D(dt_col(r, 11)?),
                V::D(dt_col(r, 12)?),
            ])
        },
    )
    .await
}

async fn copy_user_oauth_links(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "user_oauth_links",
        &["id", "user_id", "provider_id", "external_user_id", "external_username", "created_at"],
        "SELECT id, user_id, provider_id, external_user_id, external_username, created_at FROM user_oauth_links",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::D(dt_col(r, 5)?),
            ])
        },
    )
    .await
}

async fn copy_devices(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "devices",
        &["id", "user_id", "name", "registration_token_hash", "device_token_hash", "registered_ip", "status", "created_at", "last_seen_at", "client_version", "client_os", "pubkey_fp", "bootstrap_pubkey_b64", "bootstrap_nonce_hex"],
        "SELECT id, user_id, name, registration_token_hash, device_token_hash, registered_ip, status, created_at, last_seen_at, client_version, client_os, pubkey_fp, bootstrap_pubkey_b64, bootstrap_nonce_hex FROM devices",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::D(dt_col(r, 7)?),
                V::D(dt_col(r, 8)?),
                V::S(str_col(r, 9)?),
                V::S(str_col(r, 10)?),
                V::S(str_col(r, 11)?),
                V::S(str_col(r, 12)?),
                V::S(str_col(r, 13)?),
            ])
        },
    )
    .await
}

async fn copy_device_tokens(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "device_tokens",
        &["token_hash", "device_id", "user_id", "created_at"],
        "SELECT token_hash, device_id, user_id, created_at FROM device_tokens",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::D(dt_col(r, 3)?),
            ])
        },
    )
    .await
}

/// Seed any hash the source kept only in devices.device_token_hash (cold
/// databases never backfilled device_tokens). Idempotent.
async fn seed_device_tokens(store: &Store) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO device_tokens (token_hash, device_id, user_id, created_at) \
         SELECT d.device_token_hash, d.id, d.user_id, d.created_at FROM devices d \
         WHERE d.device_token_hash <> '' \
         ON DUPLICATE KEY UPDATE device_id = d.id",
    )
    .execute(store.pool())
    .await
    .map_err(|e| format!("device_tokens seed: {e}"))?;
    Ok(())
}

async fn copy_terminal_sessions(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "terminal_sessions",
        &["id", "user_id", "device_id", "name", "group_name", "cmd", "args", "cwd", "env", "pid", "status", "exit_code", "created_at", "updated_at"],
        "SELECT id, user_id, device_id, name, group_name, cmd, args, cwd, env, pid, status, exit_code, created_at, updated_at FROM terminal_sessions",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::S(str_col(r, 7)?),
                V::S(str_col(r, 8)?),
                V::I(i64_col(r, 9)?),
                V::S(str_col(r, 10)?),
                V::I(i64_col(r, 11)?),
                V::D(dt_col(r, 12)?),
                V::D(dt_col(r, 13)?),
            ])
        },
    )
    .await
}

async fn copy_trusted_devices(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "trusted_devices",
        &["id", "user_id", "display_name", "trust_token_hash", "user_agent_summary", "ip", "expires_at", "created_at", "last_used_at"],
        "SELECT id, user_id, display_name, trust_token_hash, user_agent_summary, ip, expires_at, created_at, last_used_at FROM trusted_devices",
        |r| {
            Ok(vec![
                V::I(i64_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::D(dt_col(r, 6)?),
                V::D(dt_col(r, 7)?),
                V::D(dt_col(r, 8)?),
            ])
        },
    )
    .await
}

async fn copy_known_hosts(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "known_hosts",
        &["host", "host_key", "first_seen", "last_seen"],
        "SELECT host, host_key, first_seen, last_seen FROM known_hosts",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::L(blob_col(r, 1)?),
                V::D(dt_col(r, 2)?),
                V::D(dt_col(r, 3)?),
            ])
        },
    )
    .await
}

async fn copy_signed_meta(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "signed_meta",
        &[
            "scope",
            "scope_id",
            "field",
            "value",
            "rev",
            "issued_at",
            "signer_fp",
            "sig",
        ],
        "SELECT scope, scope_id, field, value, rev, issued_at, signer_fp, sig FROM signed_meta",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::L(blob_col(r, 3)?),
                V::I(i64_col(r, 4)?),
                V::I(i64_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::L(blob_col(r, 7)?),
            ])
        },
    )
    .await
}

async fn copy_audit_log(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "audit_log",
        &["id", "user_id", "device_id", "action", "source_ip", "token_prefix", "details", "created_at"],
        "SELECT id, user_id, device_id, action, source_ip, token_prefix, details, created_at FROM audit_log",
        |r| {
            Ok(vec![
                V::I(i64_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::D(dt_col(r, 7)?),
            ])
        },
    )
    .await
}

async fn copy_registration_tokens(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "registration_tokens",
        &["token_hash", "user_id", "created_at", "expires_at"],
        "SELECT token_hash, user_id, created_at, expires_at FROM registration_tokens",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::D(dt_col(r, 2)?),
                V::D(dt_col(r, 3)?),
            ])
        },
    )
    .await
}

async fn copy_setup_tokens(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "setup_tokens",
        &["token_hash", "user_id", "public_key", "server_url", "created_at", "expires_at"],
        "SELECT token_hash, user_id, public_key, server_url, created_at, expires_at FROM setup_tokens",
        |r| {
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::S(str_col(r, 3)?),
                V::D(dt_col(r, 4)?),
                V::D(dt_col(r, 5)?),
            ])
        },
    )
    .await
}

async fn copy_setup_sessions(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "setup_sessions",
        &["setup_id", "setup_token_hash", "registration_token_hash", "user_id", "state", "device_id", "device_name", "expires_at", "consumed_at", "registered_at", "online_at", "created_at"],
        "SELECT setup_id, setup_token_hash, registration_token_hash, user_id, state, device_id, device_name, expires_at, consumed_at, registered_at, online_at, created_at FROM setup_sessions",
        |r| {
            // '' → NULL: the nullable-unique column replaces the old partial
            // index (multiple NULLs allowed, non-NULL must be unique).
            let reg = match str_col(r, 2)? {
                s if !s.is_empty() => Some(s),
                _ => None,
            };
            Ok(vec![
                V::S(str_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::OS(reg),
                V::S(str_col(r, 3)?),
                V::S(str_col(r, 4)?),
                V::S(str_col(r, 5)?),
                V::S(str_col(r, 6)?),
                V::D(dt_col(r, 7)?),
                V::OD(opt_dt_col(r, 8)?),
                V::OD(opt_dt_col(r, 9)?),
                V::OD(opt_dt_col(r, 10)?),
                V::D(dt_col(r, 11)?),
            ])
        },
    )
    .await
}

async fn copy_pubkey_fp_change_log(sqlite: &Connection, store: &Store) -> Result<(), String> {
    copy_table(
        sqlite,
        store,
        "pubkey_fp_change_log",
        &["id", "user_id", "device_id", "changed_at", "allowed_bypass"],
        "SELECT id, user_id, device_id, changed_at, allowed_bypass FROM pubkey_fp_change_log",
        |r| {
            Ok(vec![
                V::I(i64_col(r, 0)?),
                V::S(str_col(r, 1)?),
                V::S(str_col(r, 2)?),
                V::I(i64_col(r, 3)?),
                V::B(bool_col(r, 4)?),
            ])
        },
    )
    .await
}

/// Copy the legacy `redirect_uri` → `redirect_uris_json` conversion the
/// migrate path applies to fresh data (the source SQLite may predate it).
async fn backfill_oauth_redirect_uris(sqlite: &Connection, store: &Store) -> Result<(), String> {
    let legacy: Vec<(String, String)> = {
        let mut stmt = sqlite
            .prepare("SELECT id, redirect_uri FROM oauth_providers")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows.into_iter()
            .filter(|(_, uri)| !uri.is_empty())
            .collect()
    };
    for (id, redirect_uri) in legacy {
        let json = serde_json::to_string(&omt_common::models::OAuthRedirectUris::from_legacy(
            &redirect_uri,
        ))
        .map_err(|e| e.to_string())?;
        // Only fill rows the import left at the empty-object default.
        sqlx::query(
            "UPDATE oauth_providers SET redirect_uris_json = ? \
             WHERE id = ? AND (redirect_uris_json = '' OR redirect_uris_json = '{}')",
        )
        .bind(&json)
        .bind(&id)
        .execute(store.pool())
        .await
        .map_err(|e| format!("backfill redirect_uris for {id}: {e}"))?;
    }
    Ok(())
}

// --- source helpers ---------------------------------------------------------

/// The SQLite source must already carry the full current column set (the old
/// omts added every legacy column via ALTER-on-open, so any DB it has opened
/// at least once since is fine). Fail fast with a clear message instead of
/// silently defaulting missing columns.
fn preflight_source_schema(sqlite: &Connection) -> Result<(), String> {
    let expect: &[(&str, &[&str])] = &[
        (
            "devices",
            &[
                "id",
                "user_id",
                "pubkey_fp",
                "bootstrap_pubkey_b64",
                "bootstrap_nonce_hex",
                "client_version",
                "client_os",
            ],
        ),
        ("terminal_sessions", &["id", "user_id", "group_name"]),
        (
            "oauth_providers",
            &[
                "redirect_uris_json",
                "native_callback_supported",
                "native_callback_registered",
            ],
        ),
        ("users", &["auth_version", "totp_enabled"]),
        ("trusted_devices", &["user_id", "display_name"]),
        ("audit_log", &["user_id"]),
        ("setup_sessions", &["registration_token_hash"]),
    ];
    for (table, cols) in expect {
        for col in *cols {
            let present: bool = sqlite
                .query_row(
                    "SELECT COUNT(*) > 0 FROM pragma_table_info(?) WHERE name = ?",
                    rusqlite::params![table, col],
                    |r| r.get(0),
                )
                .map_err(|e| format!("preflight pragma {table}.{col}: {e}"))?;
            if !present {
                return Err(format!(
                    "source SQLite is missing {table}.{col}: open it once with the current omts \
                     (or a copy) so its on-open migrations add legacy columns, then retry"
                ));
            }
        }
    }
    Ok(())
}

fn parse_dt_strict(s: &str) -> Result<NaiveDateTime, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc).naive_utc());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(naive);
        }
    }
    // SQLite CURRENT_TIMESTAMP writes "YYYY-MM-DD HH:MM:SS" (UTC) — covered
    // above. Some legacy rows carry the "T" separator instead of a space.
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .map_err(|_| format!("unparseable datetime value {s:?}"))
}

fn dt_col(row: &Row, idx: usize) -> Result<NaiveDateTime, String> {
    let val: Option<String> = row.get(idx).map_err(|e| e.to_string())?;
    match val {
        Some(s) => parse_dt_strict(&s),
        None => Ok(Utc::now().naive_utc()),
    }
}

fn opt_dt_col(row: &Row, idx: usize) -> Result<Option<NaiveDateTime>, String> {
    let val: Option<String> = row.get(idx).map_err(|e| e.to_string())?;
    match val {
        Some(s) => Ok(Some(parse_dt_strict(&s)?)),
        None => Ok(None),
    }
}

fn str_col(row: &Row, idx: usize) -> Result<String, String> {
    row.get::<_, Option<String>>(idx)
        .map_err(|e| e.to_string())
        .map(|v| v.unwrap_or_default())
}

fn i64_col(row: &Row, idx: usize) -> Result<i64, String> {
    row.get::<_, Option<i64>>(idx)
        .map_err(|e| e.to_string())
        .map(|v| v.unwrap_or(0))
}

fn bool_col(row: &Row, idx: usize) -> Result<bool, String> {
    Ok(i64_col(row, idx)? != 0)
}

fn blob_col(row: &Row, idx: usize) -> Result<Vec<u8>, String> {
    row.get::<_, Option<Vec<u8>>>(idx)
        .map_err(|e| e.to_string())
        .map(|v| v.unwrap_or_default())
}

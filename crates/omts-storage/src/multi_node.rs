//! Multi-node shared state (Phase 2, `docs/contracts/multi-node-phase2.md` §1).
//!
//! Two families of tables live here:
//!
//! - **Ownership**: `nodes` (registry + heartbeat; rows are never deleted —
//!   a >60s DB blip must not escalate into node suicide via the epoch-guarded
//!   heartbeat missing its row) and `device_connections` (device-granular
//!   ownership; the row lives exactly as long as the connection, deleted on
//!   epoch-guarded disconnect — freshness only backstops crashed owners).
//! - **Ephemeral shared state**: `oauth_states` / `login_tickets` /
//!   `e2e_leases` — the Phase-1 in-memory buckets moved to MySQL so any node
//!   can answer. One-shot credentials follow the Phase-1 pattern:
//!   `SELECT … FOR UPDATE` + conditional write + `affected == 1`.
//!
//! Liveness math (design §0.1.2): `last_seen_at` refreshes on ANY inbound
//! frame (Binary or Pong — Pong is answered every 30s ping, so idle devices
//! with zero sessions still tick), the online window is 75s (tolerate two
//! lost pings); node heartbeat 5s / TTL 15s.

use super::*;
use std::collections::HashMap;
use thiserror::Error;

/// Node heartbeat TTL: a row is "alive" iff `last_heartbeat` is fresher.
pub const NODE_TTL_SECS: i64 = 15;
/// Device online window: refresh signal is any inbound frame (incl. Pong on
/// the 30s ping cadence) — 75s tolerates two consecutive lost pings.
pub const DEVICE_ONLINE_WINDOW_SECS: i64 = 75;

/// The fields a connected browser must still match after authentication.
pub struct UserAuthState {
    pub status: String,
    pub role: String,
    pub auth_version: u64,
}

#[derive(Debug, Clone)]
pub struct NodeRow {
    pub node_id: u16,
    pub hostname: String,
    pub listen_addr: String,
    pub state: String,
    pub boot_epoch: i64,
    pub version: String,
    pub started_at: DateTime<Utc>,
    pub last_heartbeat: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct DeviceRoute {
    pub device_id: String,
    pub node_id: u16,
    pub conn_epoch: i64,
    pub remote_addr: String,
    pub client_version: String,
    pub client_os: String,
    pub connected_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub device_relay: bool,
}

/// A live node may still own a device whose last frame is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveDeviceRoute {
    pub node_id: u16,
    pub online: bool,
}

/// Payload of an `oauth_states` row (the old in-memory `Entry` serialized).
/// `user_id` is domain-specific per `kind`: the initiating user for the
/// link/init/native-app buckets, the provider-side `external_user_id` for
/// the `link_ticket` bucket (issued to an unauthenticated visitor whose
/// OAuth identity verified but has no linked account yet).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OAuthStatePayload {
    pub user_id: String,
    pub provider_id: Option<String>,
    pub auth_version: Option<u64>,
    /// Provider-side display name; only set for `link_ticket` rows.
    #[serde(default)]
    pub external_username: Option<String>,
    /// Per-flow browser nonce for `link_ticket` rows (gitea#24 S1): the
    /// SPA mints it before the OAuth redirect, sends it with the exchange
    /// (recorded here) and must present the same value when claiming —
    /// binds "who may claim" to "which browser tab started the flow", so a
    /// ticket phished across tabs cannot be claimed by the victim's main
    /// tab. `None` = ticket minted by a pre-S1 page (claim refused).
    #[serde(default)]
    pub flow_nonce: Option<String>,
}

/// Outcome of one login-budget acquisition (`Store::login_budget_acquire`).
/// `acquired_at` is the DB clock at the moment the token was taken — the
/// refund's staleness bound uses it, so app-clock skew on any node cannot
/// resurrect a stale refund.
#[derive(Debug, Clone, Copy)]
pub struct LoginBudgetState {
    pub allowed: bool,
    pub acquired_at: DateTime<Utc>,
}

pub struct LoginTicketIdentity {
    pub user_id: String,
    pub role: String,
    pub auth_version: u64,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct E2eLease {
    pub lease_id: String,
    pub holder: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Error)]
pub enum AcquireLeaseError {
    #[error("lease held")]
    Held(E2eLease),
    /// The requested TTL overflows the lease clock. The HTTP layer caps TTLs
    /// far below this; this variant is the store's own fail-closed backstop
    /// so a bad value is an error, never a panic.
    #[error("invalid ttl")]
    InvalidTtl,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<sqlx::Error> for AcquireLeaseError {
    fn from(e: sqlx::Error) -> Self {
        StorageError::from(e).into()
    }
}

#[derive(Debug, Error)]
pub enum RenewLeaseError {
    #[error("lease missing")]
    Missing,
    #[error("lease held")]
    Held(E2eLease),
    #[error("invalid ttl")]
    InvalidTtl,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<sqlx::Error> for RenewLeaseError {
    fn from(e: sqlx::Error) -> Self {
        StorageError::from(e).into()
    }
}

#[derive(Debug, Error)]
pub enum ReleaseLeaseError {
    #[error("lease missing")]
    Missing,
    #[error("lease held")]
    Held(E2eLease),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<sqlx::Error> for ReleaseLeaseError {
    fn from(e: sqlx::Error) -> Self {
        StorageError::from(e).into()
    }
}

/// Bounded retries for login-budget row contention (deadlock 1213 /
/// lock-wait 1205). Three attempts is enough for the gap-lock races
/// between concurrent first-sight INSERTs.
const LOGIN_BUDGET_RETRY_ATTEMPTS: usize = 3;
/// Depth bound for the vanish-restart inside one acquire: each restart
/// needs a sweep delete to interleave between two adjacent statements —
/// two consecutive vanishes are already astronomically unlikely.
const LOGIN_BUDGET_RESTART_DEPTH: usize = 2;
/// Sentinel error marking "the budget row vanished mid-acquire (sweep
/// race)" — the wrapper restarts the acquire from the autocommit INSERT.
const LOGIN_BUDGET_VANISHED: &str = "login-budget-row-vanished";

fn is_vanished_marker(e: &StorageError) -> bool {
    matches!(e, StorageError::QueryFailed(msg) if msg == LOGIN_BUDGET_VANISHED)
}

/// MySQL error numbers worth an immediate retry: 1213 deadlock victim,
/// 1205 lock-wait timeout.
fn is_retryable_db_error(e: &StorageError) -> bool {
    let StorageError::Db(sqlx::Error::Database(db)) = e else {
        return false;
    };
    let mysql = db.downcast_ref::<sqlx::mysql::MySqlDatabaseError>();
    matches!(mysql.number(), 1213 | 1205)
}

/// Duplicate-key (1062): the login-budget row already exists — used by the
/// INSERT-first acquire to detect "another request created the bucket".
fn is_duplicate_key(e: &sqlx::Error) -> bool {
    let sqlx::Error::Database(db) = e else {
        return false;
    };
    let mysql = db.downcast_ref::<sqlx::mysql::MySqlDatabaseError>();
    mysql.number() == 1062
}

impl Store {
    // ========================================================================
    // nodes registry
    // ========================================================================

    /// Register this process under `node_id`, bumping `boot_epoch` (ODKU).
    /// The upsert and the epoch read-back run in ONE transaction: the ODKU
    /// takes the row's exclusive lock until commit, so a concurrent
    /// registration of the same node_id queues behind it, bumps again, and
    /// reads its OWN epoch. Reading back outside the transaction let two
    /// registrants interleave (A bumps to 2, B to 3, both read 3) and both
    /// believe they own the node (issue #197 review P1).
    /// Two processes misconfigured onto one node_id: the later registrant
    /// wins (higher epoch), the former's epoch-guarded heartbeat starts
    /// missing and it exits.
    pub async fn register_node(
        &self,
        node_id: u16,
        hostname: &str,
        listen_addr: &str,
        version: &str,
    ) -> Result<i64, StorageError> {
        let now = to_db(&Utc::now());
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, listen_addr, state, boot_epoch, version, started_at, last_heartbeat) \
             VALUES (?, ?, ?, 'active', 0, ?, ?, ?) \
             AS new \
             ON DUPLICATE KEY UPDATE boot_epoch = nodes.boot_epoch + 1, hostname = new.hostname, \
             listen_addr = new.listen_addr, state = 'active', version = new.version, \
             started_at = new.started_at, last_heartbeat = new.last_heartbeat",
        )
        .bind(node_id)
        .bind(hostname)
        .bind(listen_addr)
        .bind(version)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let epoch: i64 = sqlx::query_scalar("SELECT boot_epoch FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(epoch)
    }

    /// 5s heartbeat. `false` means the epoch no longer matches — this
    /// process was replaced (same node_id registered elsewhere) and must
    /// exit. With rows never deleted, the only cause is a real config error.
    pub async fn heartbeat_node(
        &self,
        node_id: u16,
        boot_epoch: i64,
        draining: bool,
        version: &str,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE nodes SET last_heartbeat = NOW(3), state = ?, version = ? \
             WHERE node_id = ? AND boot_epoch = ?",
        )
        .bind(if draining { "draining" } else { "active" })
        .bind(version)
        .bind(node_id)
        .bind(boot_epoch)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_nodes(&self) -> Result<Vec<NodeRow>, StorageError> {
        sqlx::query(
            "SELECT node_id, hostname, listen_addr, state, boot_epoch, version, started_at, last_heartbeat \
             FROM nodes ORDER BY node_id",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(Self::map_node_row)
        .collect::<sqlx::Result<Vec<_>>>()
        .map_err(StorageError::from)
    }

    fn map_node_row(row: &MySqlRow) -> sqlx::Result<NodeRow> {
        Ok(NodeRow {
            node_id: row.try_get::<u16, _>(0)?,
            hostname: row.try_get(1)?,
            listen_addr: row.try_get(2)?,
            state: row.try_get(3)?,
            boot_epoch: row.try_get(4)?,
            version: row.try_get(5)?,
            started_at: get_dt(row, 6)?,
            last_heartbeat: get_dt(row, 7)?,
        })
    }

    /// Drain/handoff target: the freshest active node other than
    /// `exclude_node`. Stale rows linger (they are never deleted) — the
    /// heartbeat window excludes them here.
    pub async fn pick_reconnect_target(
        &self,
        exclude_node: u16,
    ) -> Result<Option<u16>, StorageError> {
        let target: Option<u16> = sqlx::query_scalar(
            "SELECT node_id FROM nodes \
             WHERE node_id <> ? AND state = 'active' \
             AND last_heartbeat > NOW(3) - INTERVAL ? SECOND \
             ORDER BY last_heartbeat DESC LIMIT 1",
        )
        .bind(exclude_node)
        .bind(NODE_TTL_SECS)
        .fetch_optional(&self.pool)
        .await?;
        Ok(target)
    }

    /// Heartbeat-freshness check for one node. Route rows survive their
    /// owner's crash (registry rows are never deleted), so callers must
    /// check this before following a `device_connections.node_id`.
    pub async fn node_is_alive(&self, node_id: u16) -> Result<bool, StorageError> {
        let alive: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM nodes \
             WHERE node_id = ? AND last_heartbeat > NOW(3) - INTERVAL ? SECOND)",
        )
        .bind(node_id)
        .bind(NODE_TTL_SECS)
        .fetch_one(&self.pool)
        .await?;
        Ok(alive != 0)
    }

    // ========================================================================
    // device_connections ownership
    // ========================================================================

    /// Claim device ownership at omtc WS connect (ODKU: a concurrent insert
    /// race resolves through the PRIMARY KEY). Returns THIS connection's
    /// `conn_epoch` — the process-side identity for every epoch guard below.
    /// Lock the persistent device counter before its connection row, then
    /// publish both in ONE transaction. Counters survive disconnects and
    /// concurrent claims each receive their own monotonically increasing
    /// value. Status writes acquire these rows in the same order.
    pub async fn claim_device_connection(
        &self,
        device_id: &str,
        node_id: u16,
        remote_addr: &str,
        client_version: &str,
        client_os: &str,
    ) -> Result<i64, StorageError> {
        self.claim_device_connection_with_relay(device_id, node_id, remote_addr, client_version, client_os, false).await
    }

    pub async fn claim_device_connection_with_relay(
        &self,
        device_id: &str,
        node_id: u16,
        remote_addr: &str,
        client_version: &str,
        client_os: &str,
        device_relay: bool,
    ) -> Result<i64, StorageError> {
        let now = to_db(&Utc::now());
        let mut tx = self.pool.begin().await?;
        // Keep the counter on the device, not the ephemeral connection row:
        // disconnect/reconnect must never reuse an earlier transport epoch.
        let device =
            sqlx::query("SELECT connection_epoch, status, catalog_on_device FROM devices WHERE id = ? FOR UPDATE")
                .bind(device_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StorageError::NotFound)?;
        if device.try_get::<String, _>(1)? != "active" {
            return Err(StorageError::NotFound);
        }
        if device.try_get::<bool, _>(2)? != device_relay {
            return Err(StorageError::NotFound);
        }
        let previous: Option<i64> = sqlx::query_scalar(
            "SELECT conn_epoch FROM device_connections WHERE device_id = ? FOR UPDATE",
        )
        .bind(device_id)
        .fetch_optional(&mut *tx)
        .await?;
        let epoch = device
            .try_get::<i64, _>(0)?
            .max(previous.unwrap_or(0))
            .checked_add(1)
            .ok_or_else(|| StorageError::QueryFailed("connection epoch exhausted".into()))?;
        sqlx::query("UPDATE devices SET connection_epoch = ? WHERE id = ?")
            .bind(epoch)
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO device_connections \
             (device_id, node_id, conn_epoch, remote_addr, client_version, client_os, connected_at, last_seen_at, device_relay) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             AS new \
             ON DUPLICATE KEY UPDATE node_id = new.node_id, conn_epoch = new.conn_epoch, \
             remote_addr = new.remote_addr, client_version = new.client_version, \
             client_os = new.client_os, connected_at = new.connected_at, \
             last_seen_at = new.last_seen_at, device_relay = new.device_relay",
        )
        .bind(device_id)
        .bind(node_id)
        .bind(epoch)
        .bind(remote_addr)
        .bind(client_version)
        .bind(client_os)
        .bind(now)
        .bind(now)
        .bind(device_relay)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(epoch)
    }

    /// Refresh `last_seen_at` (epoch-guarded). `false` = this connection was
    /// replaced; stop refreshing.
    pub async fn refresh_device_last_seen(
        &self,
        device_id: &str,
        conn_epoch: i64,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE device_connections SET last_seen_at = NOW(3) \
             WHERE device_id = ? AND conn_epoch = ?",
        )
        .bind(device_id)
        .bind(conn_epoch)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Delete the ownership row on disconnect (epoch-guarded). `false` = a
    /// newer connection took over — leave the row alone, only clean up local
    /// state.
    pub async fn release_device_connection(
        &self,
        device_id: &str,
        conn_epoch: i64,
    ) -> Result<bool, StorageError> {
        let res =
            sqlx::query("DELETE FROM device_connections WHERE device_id = ? AND conn_epoch = ?")
                .bind(device_id)
                .bind(conn_epoch)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn get_device_route(
        &self,
        device_id: &str,
    ) -> Result<Option<DeviceRoute>, StorageError> {
        sqlx::query(
            "SELECT device_id, node_id, conn_epoch, remote_addr, client_version, client_os, connected_at, last_seen_at, device_relay \
             FROM device_connections WHERE device_id = ?",
        )
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| Self::map_device_route_row(&r))
        .transpose()
        .map_err(StorageError::from)
    }

    fn map_device_route_row(row: &MySqlRow) -> sqlx::Result<DeviceRoute> {
        Ok(DeviceRoute {
            device_id: row.try_get(0)?,
            node_id: row.try_get(1)?,
            conn_epoch: row.try_get(2)?,
            remote_addr: row.try_get(3)?,
            client_version: row.try_get(4)?,
            client_os: row.try_get(5)?,
            connected_at: get_dt(row, 6)?,
            last_seen_at: get_dt(row, 7)?,
            device_relay: row.try_get(8)?,
        })
    }

    /// Read ownership, heartbeat and device freshness in one snapshot so a
    /// concurrent takeover cannot make us redirect to the previous owner.
    /// A draining node owns its connections until it exits.
    pub async fn live_device_route(
        &self,
        device_id: &str,
    ) -> Result<Option<LiveDeviceRoute>, StorageError> {
        let row: Option<(u16, i64)> = sqlx::query_as(
            "SELECT dc.node_id, dc.last_seen_at > NOW(3) - INTERVAL ? SECOND \
             FROM device_connections dc JOIN nodes n ON n.node_id = dc.node_id \
             WHERE dc.device_id = ? AND n.last_heartbeat > NOW(3) - INTERVAL ? SECOND",
        )
        .bind(DEVICE_ONLINE_WINDOW_SECS)
        .bind(device_id)
        .bind(NODE_TTL_SECS)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(node_id, fresh)| LiveDeviceRoute {
            node_id,
            online: fresh != 0,
        }))
    }

    pub async fn device_is_online(&self, device_id: &str) -> Result<bool, StorageError> {
        Ok(self
            .live_device_route(device_id)
            .await?
            .is_some_and(|route| route.online))
    }

    /// Which of `device_ids` are online (presence in the map = online).
    /// One query for the device/session list handlers.
    pub async fn online_devices(
        &self,
        device_ids: &[String],
    ) -> Result<HashMap<String, DeviceRoute>, StorageError> {
        let mut out = HashMap::new();
        if device_ids.is_empty() {
            return Ok(out);
        }
        let mut qb = QueryBuilder::<MySql>::new(
            "SELECT dc.device_id, dc.node_id, dc.conn_epoch, dc.remote_addr, dc.client_version, dc.client_os, dc.connected_at, dc.last_seen_at, dc.device_relay \
             FROM device_connections dc \
             JOIN nodes n ON n.node_id = dc.node_id \
                AND n.last_heartbeat > NOW(3) - INTERVAL ",
        );
        qb.push_bind(NODE_TTL_SECS);
        qb.push(" SECOND WHERE dc.last_seen_at > NOW(3) - INTERVAL ");
        qb.push_bind(DEVICE_ONLINE_WINDOW_SECS);
        qb.push(" SECOND AND dc.device_id IN (");
        let mut separated = qb.separated(", ");
        for id in device_ids {
            separated.push_bind(id);
        }
        separated.push_unseparated(")");
        let rows = qb.build().fetch_all(&self.pool).await?;
        for row in &rows {
            let route = Self::map_device_route_row(row)?;
            out.insert(route.device_id.clone(), route);
        }
        Ok(out)
    }

    /// Recheck device AND owner authorization in one query. Missing devices
    /// and missing owners are denied; a query error remains distinguishable
    /// from revocation so a transient database failure does not kick everyone.
    pub async fn device_auth_states(
        &self,
        device_ids: &[String],
    ) -> Result<HashMap<String, bool>, StorageError> {
        let mut out = HashMap::new();
        for ids in device_ids.chunks(1000) {
            let mut qb = QueryBuilder::<MySql>::new(
                "SELECT d.id, d.status, u.status FROM devices d \
                 LEFT JOIN users u ON u.id = d.user_id WHERE d.id IN (",
            );
            let mut separated = qb.separated(", ");
            for id in ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            for row in qb.build().fetch_all(&self.pool).await? {
                let status: String = row.try_get(1)?;
                let owner_status: Option<String> = row.try_get(2)?;
                out.insert(
                    row.try_get(0)?,
                    status == "active" && owner_status.as_deref() == Some("active"),
                );
            }
        }
        Ok(out)
    }

    pub async fn user_auth_states(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, UserAuthState>, StorageError> {
        let mut out = HashMap::new();
        for ids in user_ids.chunks(1000) {
            let mut qb = QueryBuilder::<MySql>::new(
                "SELECT id, status, role, auth_version FROM users WHERE id IN (",
            );
            let mut separated = qb.separated(", ");
            for id in ids {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            for row in qb.build().fetch_all(&self.pool).await? {
                out.insert(
                    row.try_get(0)?,
                    UserAuthState {
                        status: row.try_get(1)?,
                        role: row.try_get(2)?,
                        auth_version: row.try_get::<i64, _>(3)? as u64,
                    },
                );
            }
        }
        Ok(out)
    }

    /// Epoch self-check input: current epoch per device. A device missing
    /// from the map is "no row" — the caller MUST treat that as a mismatch
    /// too (a zombie is exactly as evicted as an overwritten one).
    pub async fn device_epochs(
        &self,
        device_ids: &[String],
    ) -> Result<HashMap<String, i64>, StorageError> {
        let mut out = HashMap::new();
        if device_ids.is_empty() {
            return Ok(out);
        }
        let mut qb = QueryBuilder::<MySql>::new(
            "SELECT device_id, conn_epoch FROM device_connections WHERE device_id IN (",
        );
        let mut separated = qb.separated(", ");
        for id in device_ids {
            separated.push_bind(id);
        }
        separated.push_unseparated(")");
        for row in qb.build().fetch_all(&self.pool).await? {
            out.insert(row.try_get(0)?, row.try_get(1)?);
        }
        Ok(out)
    }

    // ========================================================================
    // oauth_states (one-shot, three buckets via `kind`)
    // ========================================================================

    pub async fn put_oauth_state(
        &self,
        kind: &str,
        state_key: &str,
        payload: &OAuthStatePayload,
        ttl: Duration,
    ) -> Result<(), StorageError> {
        let payload_json = serde_json::to_string(payload)
            .map_err(|e| StorageError::QueryFailed(format!("oauth state payload: {e}")))?;
        let expires_at = Utc::now()
            + chrono::Duration::from_std(ttl)
                .map_err(|_| StorageError::QueryFailed("ttl out of range".into()))?;
        sqlx::query(
            "INSERT INTO oauth_states (state_key, kind, payload, expires_at) \
             VALUES (?, ?, ?, ?) \
             ON DUPLICATE KEY UPDATE kind = VALUES(kind), payload = VALUES(payload), expires_at = VALUES(expires_at)",
        )
        .bind(state_key)
        .bind(kind)
        .bind(&payload_json)
        .bind(to_db(&expires_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Single-use take (Phase-1 one-shot pattern: FOR UPDATE + DELETE inside
    /// one transaction). `None` for unknown/expired.
    pub async fn take_oauth_state(
        &self,
        kind: &str,
        state_key: &str,
    ) -> Result<Option<OAuthStatePayload>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT payload, expires_at FROM oauth_states WHERE state_key = ? AND kind = ? FOR UPDATE",
        )
        .bind(state_key)
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let expires_at = get_dt(&row, 1)?;
        if expires_at <= Utc::now() {
            sqlx::query("DELETE FROM oauth_states WHERE state_key = ? AND kind = ?")
                .bind(state_key)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(None);
        }
        sqlx::query("DELETE FROM oauth_states WHERE state_key = ? AND kind = ?")
            .bind(state_key)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let payload_json: String = row.try_get(0)?;
        let payload: OAuthStatePayload = serde_json::from_str(&payload_json)
            .map_err(|e| StorageError::QueryFailed(format!("oauth state payload: {e}")))?;
        Ok(Some(payload))
    }

    /// Read a state WITHOUT consuming it; `None` for unknown/expired. For a
    /// caller that must learn what a state is before it is allowed to spend
    /// it (issue #16 W1-01 step 2: the callback page's probe of a
    /// shell-exchange state is refused and the state has to survive for the
    /// shell's own exchange). Expired rows are left for the sweep — this is
    /// a read, not a claim.
    pub async fn peek_oauth_state(
        &self,
        kind: &str,
        state_key: &str,
    ) -> Result<Option<OAuthStatePayload>, StorageError> {
        let row = sqlx::query(
            "SELECT payload, expires_at FROM oauth_states WHERE state_key = ? AND kind = ?",
        )
        .bind(state_key)
        .bind(kind)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if get_dt(&row, 1)? <= Utc::now() {
            return Ok(None);
        }
        let payload_json: String = row.try_get(0)?;
        let payload: OAuthStatePayload = serde_json::from_str(&payload_json)
            .map_err(|e| StorageError::QueryFailed(format!("oauth state payload: {e}")))?;
        Ok(Some(payload))
    }

    pub async fn sweep_expired_oauth_states(&self) -> Result<u64, StorageError> {
        let res = sqlx::query("DELETE FROM oauth_states WHERE expires_at < NOW(3)")
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // ========================================================================
    // login_tickets (one-shot)
    // ========================================================================

    /// Mint a single-use login ticket; returns the raw ticket (only its
    /// SHA-256 is stored).
    pub async fn create_login_ticket(
        &self,
        ticket: &str,
        user_id: &str,
        role: &str,
        auth_version: u64,
        ttl: Duration,
    ) -> Result<(), StorageError> {
        let ticket_hash = omt_common::crypto::sha256_hex(ticket.as_bytes());
        let expires_at = Utc::now()
            + chrono::Duration::from_std(ttl)
                .map_err(|_| StorageError::QueryFailed("ttl out of range".into()))?;
        sqlx::query(
            "INSERT INTO login_tickets (ticket_hash, user_id, role, auth_version, expires_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&ticket_hash)
        .bind(user_id)
        .bind(role)
        .bind(auth_version)
        .bind(to_db(&expires_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn consume_login_ticket(
        &self,
        ticket: &str,
    ) -> Result<Option<LoginTicketIdentity>, StorageError> {
        let ticket_hash = omt_common::crypto::sha256_hex(ticket.as_bytes());
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT user_id, role, auth_version, expires_at FROM login_tickets \
             WHERE ticket_hash = ? AND consumed_at IS NULL FOR UPDATE",
        )
        .bind(&ticket_hash)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let expires_at = get_dt(&row, 3)?;
        if expires_at <= Utc::now() {
            tx.commit().await?;
            return Ok(None);
        }
        let res = sqlx::query(
            "UPDATE login_tickets SET consumed_at = NOW(3) \
             WHERE ticket_hash = ? AND consumed_at IS NULL",
        )
        .bind(&ticket_hash)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if res.rows_affected() != 1 {
            return Ok(None); // lost the consume race
        }
        Ok(Some(LoginTicketIdentity {
            user_id: row.try_get(0)?,
            role: row.try_get(1)?,
            auth_version: row.try_get::<i64, _>(2)? as u64,
        }))
    }

    pub async fn sweep_expired_login_tickets(&self) -> Result<u64, StorageError> {
        let res = sqlx::query("DELETE FROM login_tickets WHERE expires_at < NOW(3)")
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // ========================================================================
    // login_budgets (per-account token bucket, 4.2.32 audit F-3 slow batch)
    // ========================================================================

    /// Shared per-account budget refill: advance the bucket by the whole
    /// tokens the elapsed time earned, cap at capacity, and reset the
    /// anchor to now (same semantics as the in-memory `RateLimiter`:
    /// sub-token remainders are not carried over).
    fn login_budget_refill(
        tokens: i32,
        refill_at: DateTime<Utc>,
        now: DateTime<Utc>,
        capacity: i32,
        window: Duration,
    ) -> (i32, DateTime<Utc>) {
        let elapsed = (now - refill_at).to_std().unwrap_or_default();
        let refill = (capacity as f64 * elapsed.as_secs_f64() / window.as_secs_f64()) as i32;
        if refill > 0 {
            ((tokens + refill).min(capacity), now)
        } else {
            (tokens, refill_at)
        }
    }

    /// Atomically refill and consume one login-attempt token for
    /// `username` (4.2.32 audit F-3 slow batch: the per-account budget
    /// lives in MySQL so every omts node shares it and a restart does not
    /// restore it). Token-bucket semantics: `capacity` tokens refilled
    /// continuously over `window` (production: 5 / 900s, one token per
    /// ~180s). The row lock spans only the read-modify-write — password
    /// verification happens after commit. `NOW(3)` is the clock, so node
    /// clock skew cannot mint or burn budget.
    ///
    /// `Err` means the shared budget could not be consulted — callers must
    /// fail CLOSED (reject the attempt), never fall back to a local
    /// counter.
    pub async fn login_budget_acquire(
        &self,
        username: &str,
        capacity: i32,
        window: Duration,
    ) -> Result<LoginBudgetState, StorageError> {
        let mut restarts = 0usize;
        'acquire: loop {
            for attempt in 1..=LOGIN_BUDGET_RETRY_ATTEMPTS {
                match self
                    .login_budget_acquire_once(username, capacity, window)
                    .await
                {
                    Err(e) if restarts < LOGIN_BUDGET_RESTART_DEPTH && is_vanished_marker(&e) => {
                        restarts += 1;
                        continue 'acquire;
                    }
                    Err(e)
                        if attempt < LOGIN_BUDGET_RETRY_ATTEMPTS && is_retryable_db_error(&e) =>
                    {
                        continue;
                    }
                    r => return r,
                }
            }
            unreachable!("retry loop always returns on the final attempt")
        }
    }

    async fn login_budget_acquire_once(
        &self,
        username: &str,
        capacity: i32,
        window: Duration,
    ) -> Result<LoginBudgetState, StorageError> {
        // First sight goes through a plain INSERT (autocommit, no gap
        // locks): concurrent DISTINCT usernames only take per-key
        // insert-intention locks and cannot deadlock the way a
        // SELECT ... FOR UPDATE over absent rows does (that shape turned
        // password-spray logins into deadlock-1213 500s). A same-username
        // race fails with duplicate-key 1062 and falls through to the
        // existing-row path below, which locks a row that now exists.
        let now_naive: NaiveDateTime = sqlx::query_scalar("SELECT NOW(3)")
            .fetch_one(&self.pool)
            .await?;
        let inserted =
            sqlx::query("INSERT INTO login_budgets (username, tokens, refill_at) VALUES (?, ?, ?)")
                .bind(username)
                .bind((capacity - 1).max(0))
                .bind(now_naive)
                .execute(&self.pool)
                .await;
        match inserted {
            Ok(res) if res.rows_affected() == 1 => {
                // Fresh bucket: full budget, this call consumed one.
                return Ok(LoginBudgetState {
                    allowed: capacity >= 1,
                    acquired_at: from_db(now_naive),
                });
            }
            Err(e) if is_duplicate_key(&e) => { /* row exists — row path */ }
            Err(e) => return Err(e.into()),
            Ok(_) => { /* 0 rows affected: row existed (ODKU-less INSERT raced) */ }
        }

        let mut tx = self.pool.begin().await?;
        // The row exists now (or a sweep removed it between the INSERT
        // failure and here — fetch_optional handles both); an existing-row
        // PK lookup takes a record lock only, no gap lock.
        let row = sqlx::query(
            "SELECT tokens, refill_at, NOW(3) FROM login_budgets WHERE username = ? FOR UPDATE",
        )
        .bind(username)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            // The sweep dropped the idle (i.e. full) row between our
            // duplicate-key failure and the lock. Re-INSERTing INSIDE this
            // transaction would re-acquire an empty-range gap lock (the
            // shape the INSERT-first path exists to avoid) and a concurrent
            // re-creation fails 1062, which the retry set does not cover
            // (codex P2). Commit to release the locks, then restart the
            // whole acquire from the autocommit INSERT via the wrapper's
            // bounded restart loop.
            tx.commit().await?;
            return Err(StorageError::QueryFailed(LOGIN_BUDGET_VANISHED.into()));
        };
        let mut tokens: i32 = r.try_get(0)?;
        let refill_at = get_dt(&r, 1)?;
        let now = get_dt(&r, 2)?;
        let (refilled, refill_at) =
            Self::login_budget_refill(tokens, refill_at, now, capacity, window);
        tokens = refilled;
        let allowed = tokens >= 1;
        if allowed {
            tokens -= 1;
        }
        sqlx::query("UPDATE login_budgets SET tokens = ?, refill_at = ? WHERE username = ?")
            .bind(tokens)
            .bind(to_db(&refill_at))
            .bind(username)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(LoginBudgetState {
            allowed,
            acquired_at: now,
        })
    }

    /// Return one token to `username`'s bucket, bounded at `capacity`.
    /// Mirrors the in-memory refund binding (`ratelimit::RateLimiter::
    /// refund`): once a full `window` has passed since the acquisition,
    /// continuous refill has already restored the borrowed budget, so the
    /// refund is DROPPED — crediting it anyway would let one old
    /// reservation mint a fresh attempt on top of a refilled bucket.
    /// Returns whether the credit landed. A no-op for unknown usernames.
    pub async fn login_budget_refund(
        &self,
        username: &str,
        capacity: i32,
        window: Duration,
        acquired_at: DateTime<Utc>,
    ) -> Result<bool, StorageError> {
        for attempt in 1..=LOGIN_BUDGET_RETRY_ATTEMPTS {
            match self
                .login_budget_refund_once(username, capacity, window, acquired_at)
                .await
            {
                Err(e) if attempt < LOGIN_BUDGET_RETRY_ATTEMPTS && is_retryable_db_error(&e) => {
                    continue;
                }
                r => return r,
            }
        }
        unreachable!("retry loop always returns on the final attempt")
    }

    async fn login_budget_refund_once(
        &self,
        username: &str,
        capacity: i32,
        window: Duration,
        acquired_at: DateTime<Utc>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT tokens, refill_at, NOW(3) FROM login_budgets WHERE username = ? FOR UPDATE",
        )
        .bind(username)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            tx.commit().await?;
            return Ok(false);
        };
        let mut tokens: i32 = r.try_get(0)?;
        let refill_at = get_dt(&r, 1)?;
        let now = get_dt(&r, 2)?;
        if now - acquired_at >= chrono::Duration::from_std(window).unwrap_or_default() {
            tx.commit().await?;
            return Ok(false);
        }
        let (refilled, refill_at) =
            Self::login_budget_refill(tokens, refill_at, now, capacity, window);
        tokens = (refilled + 1).min(capacity);
        sqlx::query("UPDATE login_budgets SET tokens = ?, refill_at = ? WHERE username = ?")
            .bind(tokens)
            .bind(to_db(&refill_at))
            .bind(username)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Drop fully-refilled idle buckets: a row quiet for a full window is
    /// back at capacity, so deleting it changes nothing (a fresh row also
    /// starts full). Bounds table growth under username-spray traffic.
    ///
    /// Deleted in PRIMARY-KEY batches (codex P2): a plain range DELETE
    /// full-scans and, under REPEATABLE READ, row-locks every scanned row
    /// — including unexpired accounts — so the 120s sweep from every node
    /// could block live logins while it churned.
    pub async fn sweep_stale_login_budgets(&self) -> Result<u64, StorageError> {
        let mut total: u64 = 0;
        loop {
            let stale: Vec<String> = sqlx::query_scalar(
                "SELECT username FROM login_budgets \
                 WHERE refill_at < NOW(3) - INTERVAL 900 SECOND LIMIT 512",
            )
            .fetch_all(&self.pool)
            .await?;
            let batch = stale.len();
            for username in &stale {
                let res = sqlx::query(
                    "DELETE FROM login_budgets \
                     WHERE username = ? AND refill_at < NOW(3) - INTERVAL 900 SECOND",
                )
                .bind(username)
                .execute(&self.pool)
                .await?;
                total += res.rows_affected();
            }
            if batch < 512 {
                return Ok(total);
            }
        }
    }

    /// Accounts whose login budget is currently drained (observability:
    /// the in-memory limiter's per-sweep aggregate denial line had no
    /// MySQL-side equivalent). Caller logs one bounded line per sweep.
    pub async fn count_locked_out_login_budgets(&self) -> Result<u64, StorageError> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM login_budgets \
             WHERE tokens <= 0 AND refill_at > NOW(3) - INTERVAL 900 SECOND",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(n.max(0) as u64)
    }

    // ========================================================================
    // e2e_leases (v1: single global lease, scope = 'global')
    // ========================================================================

    const E2E_SCOPE: &'static str = "global";

    fn e2e_add_ttl(now: DateTime<Utc>, ttl: Duration) -> Option<DateTime<Utc>> {
        let delta = chrono::Duration::from_std(ttl).ok()?;
        now.checked_add_signed(delta)
    }

    fn e2e_lease_from_row(row: &MySqlRow) -> Result<E2eLease, StorageError> {
        Ok(E2eLease {
            holder: row.try_get(0)?,
            lease_id: row.try_get(1)?,
            issued_at: get_dt(row, 2)?,
            expires_at: get_dt(row, 3)?,
        })
    }

    pub async fn e2e_current_lease(&self) -> Result<Option<E2eLease>, StorageError> {
        let row = sqlx::query(
            "SELECT holder, lease_id, issued_at, expires_at FROM e2e_leases WHERE scope = ?",
        )
        .bind(Self::E2E_SCOPE)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let expires_at = get_dt(&row, 3)?;
        if expires_at <= Utc::now() {
            // Lazily clear the expired lease (mirrors the in-memory store's
            // clear-on-read semantics).
            sqlx::query("DELETE FROM e2e_leases WHERE scope = ? AND expires_at <= NOW(3)")
                .bind(Self::E2E_SCOPE)
                .execute(&self.pool)
                .await?;
            return Ok(None);
        }
        Self::e2e_lease_from_row(&row).map(Some)
    }

    pub async fn e2e_acquire(
        &self,
        holder: &str,
        ttl: Duration,
    ) -> Result<E2eLease, AcquireLeaseError> {
        // Clear any expired lease first, then INSERT — the PRIMARY KEY on
        // scope serializes concurrent acquires without FOR UPDATE.
        sqlx::query("DELETE FROM e2e_leases WHERE scope = ? AND expires_at <= NOW(3)")
            .bind(Self::E2E_SCOPE)
            .execute(&self.pool)
            .await?;
        let now = Utc::now();
        let lease = E2eLease {
            lease_id: omt_common::crypto::random_hex(16),
            holder: holder.to_string(),
            issued_at: now,
            expires_at: Self::e2e_add_ttl(now, ttl).ok_or(AcquireLeaseError::InvalidTtl)?,
        };
        let inserted = sqlx::query(
            "INSERT INTO e2e_leases (scope, holder, lease_id, issued_at, expires_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(Self::E2E_SCOPE)
        .bind(holder)
        .bind(&lease.lease_id)
        .bind(to_db(&lease.issued_at))
        .bind(to_db(&lease.expires_at))
        .execute(&self.pool)
        .await;
        match inserted {
            Ok(_) => Ok(lease),
            Err(e) => {
                let storage_err = StorageError::from(e);
                if storage_err.is_unique_violation() {
                    // Lost the race — report the current holder.
                    let current = self
                        .e2e_current_lease()
                        .await?
                        .ok_or(AcquireLeaseError::InvalidTtl)?;
                    Err(AcquireLeaseError::Held(current))
                } else {
                    Err(storage_err.into())
                }
            }
        }
    }

    pub async fn e2e_renew(
        &self,
        holder: &str,
        lease_id: &str,
        ttl: Duration,
    ) -> Result<E2eLease, RenewLeaseError> {
        // Read and renew the same locked row. A release and a new acquire
        // must not substitute a different lease in a successful reply.
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT holder, lease_id, issued_at, expires_at FROM e2e_leases WHERE scope = ? FOR UPDATE",
        )
        .bind(Self::E2E_SCOPE)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(RenewLeaseError::Missing);
        };
        let mut lease = Self::e2e_lease_from_row(&row)?;
        // Read the shared clock after getting the row lock. Waiting on the
        // lock may have carried this request past the previous deadline.
        let clock = sqlx::query("SELECT UTC_TIMESTAMP(3)")
            .fetch_one(&mut *tx)
            .await?;
        let now = get_dt(&clock, 0)?;
        if lease.expires_at <= now {
            return Err(RenewLeaseError::Missing);
        }
        if lease.holder != holder || lease.lease_id != lease_id {
            return Err(RenewLeaseError::Held(lease));
        }
        lease.expires_at = Self::e2e_add_ttl(now, ttl).ok_or(RenewLeaseError::InvalidTtl)?;
        sqlx::query("UPDATE e2e_leases SET expires_at = ? WHERE scope = ?")
            .bind(to_db(&lease.expires_at))
            .bind(Self::E2E_SCOPE)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(lease)
    }

    pub async fn e2e_release(&self, holder: &str, lease_id: &str) -> Result<(), ReleaseLeaseError> {
        let res = sqlx::query(
            "DELETE FROM e2e_leases WHERE scope = ? AND holder = ? AND lease_id = ? AND expires_at > NOW(3)",
        )
        .bind(Self::E2E_SCOPE)
        .bind(holder)
        .bind(lease_id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 1 {
            return Ok(());
        }
        match self.e2e_current_lease().await? {
            Some(current) => Err(ReleaseLeaseError::Held(current)),
            None => Err(ReleaseLeaseError::Missing),
        }
    }

    // ========================================================================
    // config version (settings-change anchor for the heartbeat tick)
    // ========================================================================

    pub async fn get_config_version(&self) -> Result<u64, StorageError> {
        let v: Option<String> =
            sqlx::query_scalar("SELECT value FROM config WHERE `key` = 'config_version'")
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.and_then(|s| s.parse().ok()).unwrap_or(0))
    }

    /// Bump the settings version. Called from the admin settings write path;
    /// nodes log the change on their heartbeat tick (v1: no cache to
    /// invalidate yet — this is the Phase-3 reconciliation anchor).
    pub async fn bump_config_version(&self) -> Result<u64, StorageError> {
        sqlx::query(
            "INSERT INTO config (`key`, value) VALUES ('config_version', '1') \
             ON DUPLICATE KEY UPDATE value = CAST(value AS UNSIGNED) + 1",
        )
        .execute(&self.pool)
        .await?;
        self.get_config_version().await
    }
}
